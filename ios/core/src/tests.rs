//! Uses QuickFS just like the app does.

use super::*;
use serde_json::{Value, json};
use std::fs;
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct App {
    quickfs: *mut QuickFS,
    root: PathBuf,
    port: u16,
    /// How often there was something new.
    changes: &'static AtomicUsize,
}

fn text(text: &str) -> CString {
    CString::new(text).unwrap()
}

fn take(text: *mut c_char) -> String {
    let copy = unsafe { read(text) }.into_owned();
    unsafe { quickfs_free(text) };
    copy
}

extern "C" fn count(changes: *mut c_void) {
    unsafe { &*changes.cast::<AtomicUsize>() }.fetch_add(1, Ordering::Relaxed);
}

impl App {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("quickfs-app-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("settings")).unwrap();
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let settings = format!("name={name}\nport={port}\ninternet=off\n");
        fs::write(root.join("settings/settings"), settings).unwrap();
        Self::open(root, port, "Unused").unwrap()
    }

    fn open(root: PathBuf, port: u16, name: &str) -> std::result::Result<Self, String> {
        let folder = |name: &str| text(root.join(name).to_str().unwrap());
        let changes: &'static AtomicUsize = Box::leak(Box::default());
        let mut error = std::ptr::null_mut();
        let quickfs = unsafe {
            quickfs_open(
                folder("settings").as_ptr(),
                folder("received").as_ptr(),
                text(name).as_ptr(),
                count,
                std::ptr::from_ref(changes).cast_mut().cast(),
                &mut error,
            )
        };
        if quickfs.is_null() { Err(take(error)) } else { Ok(Self { quickfs, root, port, changes }) }
    }

    fn run(&self, command: Value) -> Value {
        let command = text(&command.to_string());
        serde_json::from_str(&take(unsafe { quickfs_run(self.quickfs, command.as_ptr()) })).unwrap()
    }

    fn state(&self) -> Value {
        self.run(json!({"do": "refresh"}))
    }

    /// Waits until the app shows something.
    fn see<T>(&self, what: &str, find: impl Fn(&Value) -> Option<T>) -> T {
        let started = Instant::now();
        loop {
            let state = self.state();
            if let Some(found) = find(&state) {
                return found;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "{what} never came: {state:#}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// There may be real devices on this network as well.
fn listed(state: &Value, id: &str) -> Option<Value> {
    state["devices"].as_array().unwrap().iter().find(|device| device["id"] == *id).cloned()
}

fn found(value: &Value) -> Option<Value> {
    Some(value.clone()).filter(|value| !value.is_null())
}

#[test]
fn two_apps_exchange_files() {
    let (phone, computer) = (App::new("Phone"), App::new("Computer"));
    let id = computer.state()["id"].as_str().unwrap().to_string();
    let row = phone.see("the computer", |state| listed(state, &id));
    assert_eq!(row["name"], "Computer");
    assert_eq!(row["section"], "On this network");
    assert_eq!(row["id"], *id);

    let state = phone.run(json!({"do": "addFound", "id": id}));
    assert_eq!(state["asking"]["name"], "Computer");
    let question = computer.see("the question", |state| found(&state["question"]));
    assert_eq!(question["name"], "Phone");
    assert_eq!(question["id"], phone.state()["id"]);
    let state = computer.run(json!({"do": "answer", "yes": true}));
    assert_eq!(state["question"], Value::Null);
    let allowed = computer.see("the permission", |state| found(&state["allowed"][0]));
    assert_eq!(allowed["name"], "Phone");
    let selected = phone.see("the new device", |state| found(&state["selected"]));
    assert_eq!(selected["name"], "Computer");

    let file = phone.root.join("Photo \"1\".jpg");
    fs::write(&file, vec![7; 3 << 20]).unwrap();
    let state = phone.run(json!({"do": "send", "paths": [file]}));
    assert_eq!(state["jobs"], 1);
    let outcome = phone.see("the end", |state| found(&state["outcome"]));
    assert_eq!((&outcome["kind"], &outcome["title"]), (&json!("sent"), &json!("Sent to Computer")));
    assert_eq!(phone.state()["jobs"], 0);
    let path = computer.see("the file", |state| found(&state["notice"]["path"]));
    assert_eq!(fs::metadata(path.as_str().unwrap()).unwrap().len(), 3 << 20);
    assert!(path.as_str().unwrap().ends_with("/received/Photo \"1\".jpg"));
    assert!(phone.changes.load(Ordering::Relaxed) > 0);

    // In the background, it's gone.
    computer.run(json!({"do": "pause"}));
    let is_online = |state: &Value| listed(state, &id).unwrap()["online"] == true;
    phone.see("being offline", |state| (!is_online(state)).then_some(()));
    computer.run(json!({"do": "resume"}));
    phone.see("being online", |state| is_online(state).then_some(()));

    phone.run(json!({"do": "rename", "name": " My\tphone "}));
    assert_eq!(phone.state()["name"], "Myphone");
    let own_id = phone.state()["id"].as_str().unwrap().to_string();
    let is_renamed = |state: &Value| listed(state, &own_id)?["name"].eq("Myphone").then_some(());
    computer.see("the new name", is_renamed);

    let state = phone.run(json!({"do": "remove", "id": id}));
    assert_eq!(state["notice"]["undo"], true);
    assert_eq!(state["selected"], Value::Null);
    let state = phone.run(json!({"do": "undo"}));
    assert_eq!(state["selected"]["id"], *id);
    let state = computer.run(json!({"do": "revoke", "id": own_id}));
    assert_eq!(state["allowed"], json!([]));
}

#[test]
fn leaving_the_app_stops_what_it_was_sending() {
    let app = App::new("Busy");
    let other = "0000-0000-0000@192.0.2.1:9";
    let name = other.split('@').next().unwrap();
    app.run(json!({"do": "add", "id": other}));
    app.run(json!({"do": "cancelAsking"}));
    let folder = app.root.join("settings");
    fs::write(folder.join("devices"), format!("{name}\t192.0.2.1:9\tFar away\n")).unwrap();
    app.see("giving up", |state| state["asking"].is_null().then_some(()));

    let file = app.root.join("a.txt");
    fs::write(&file, "a").unwrap();
    app.run(json!({"do": "send", "paths": [file]}));
    assert_eq!(app.run(json!({"do": "send", "paths": [file]}))["jobs"], 2);
    app.run(json!({"do": "pause"}));
    let title = app
        .see("stopping", |state| (state["jobs"] == 0).then(|| state["outcome"]["detail"].clone()));
    assert_eq!(title, "QuickFS has to stay open until everything is sent");
}

#[test]
fn settings_are_kept_when_the_app_moves() {
    let app = App::new("Moving");
    let state = app.run(json!({"do": "server", "address": "192.0.2.1:9"}));
    assert_eq!((&state["server"], &state["error"]), (&json!("192.0.2.1:9"), &Value::Null));
    let state = app.run(json!({"do": "internet", "on": true}));
    assert_eq!((&state["internet"], &state["serverState"]), (&json!(true), &json!("waiting")));
    app.run(json!({"do": "pause"}));

    let root = app.root.with_extension("moved");
    let _ = fs::remove_dir_all(&root);
    fs::rename(&app.root, &root).unwrap();
    let moved = App::open(root.clone(), app.port, "Unused").unwrap();
    let state = moved.state();
    assert_eq!((&state["id"], &state["name"]), (&app.state()["id"], &json!("Moving")));
    assert_eq!(state["server"], "192.0.2.1:9");
    let settings = fs::read_to_string(root.join("settings/settings")).unwrap();
    assert!(settings.contains(&format!("folder={}", root.join("received").display())));
}

#[test]
fn mistakes_are_explained() {
    let app = App::new("Mistaken");
    let error = |command| app.run(command)["error"].as_str().unwrap().to_string();
    assert!(!error(json!({"do": "add", "id": "nonsense"})).is_empty());
    assert_eq!(
        error(json!({"do": "add", "id": app.state()["id"]})),
        "That is this device's own ID"
    );
    assert_eq!(error(json!({"do": "rename", "name": "  "})), "A device needs a name");
    assert_eq!(error(json!({"do": "addFound", "id": "0000-0000-0000"})), "That device is gone");
    assert!(!error(json!({"do": "server", "address": "not one"})).is_empty());
    assert!(!error(json!({"do": "fly"})).is_empty());

    let file = app.root.join("a file");
    fs::write(&file, "").unwrap();
    let Err(error) = App::open(file, 0, "") else { panic!("this can't work") };
    assert!(!error.is_empty());
}
