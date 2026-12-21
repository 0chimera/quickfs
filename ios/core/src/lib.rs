//! Lets the iPhone app, which is written in Swift, use QuickFS.
//!
//! There are only a few functions, described in `quickfs.h`. Commands go in and
//! what to show comes out, both as JSON.

mod state;

use quickfs::config::Config;
use quickfs::letters::LetterId;
use quickfs::model::{Action, Model, Row};
use quickfs::{Result, config};
use serde::Deserialize;
use state::State;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct QuickFS(Mutex<Model>);

/// Everything the app can do.
#[derive(Deserialize)]
#[serde(tag = "do", rename_all = "camelCase")]
enum Command {
    /// Only looks for changes made elsewhere.
    Refresh,
    Select {
        id: String,
    },
    Send {
        paths: Vec<PathBuf>,
    },
    CancelSending,
    /// Takes files back that are still waiting on the server.
    TakeBack {
        letter: String,
    },
    /// Adds the device whose ID was typed in.
    Add {
        id: String,
    },
    /// Adds a device that was found.
    AddFound {
        id: String,
    },
    CancelAsking,
    Remove {
        id: String,
    },
    Answer {
        yes: bool,
    },
    /// Takes back the permission to send files here.
    Revoke {
        id: String,
    },
    /// Does what the notice offers, if that is something to undo.
    Undo,
    Dismiss,
    Rename {
        name: String,
    },
    Internet {
        on: bool,
    },
    Server {
        address: String,
    },
    Pause,
    Resume,
}

fn open(
    folder: &Path,
    received: &Path,
    name: &str,
    changed: impl Fn() + Send + Sync + 'static,
) -> Result<Model> {
    let first_time = !folder.join("settings").exists();
    let mut config = Config::open_in(folder.to_owned())?;
    if first_time && !name.trim().is_empty() {
        config.set("name", name)?;
    }
    // The system moves apps around when it updates them.
    if config.downloads != received {
        config.set("folder", received.to_str().ok_or("Can't use this folder")?)?;
    }
    Ok(Model::start(config, changed))
}

fn run(model: &mut Model, command: &str) -> Result<()> {
    match serde_json::from_str(command)? {
        Command::Refresh => drop(model.refresh()),
        Command::Select { id } => model.select(id.parse()?),
        Command::Send { paths } => model.send(paths),
        Command::CancelSending => model.cancel_sending(),
        Command::TakeBack { letter } => {
            model.take_back(LetterId(config::read_hex(&letter).ok_or("Broken number")?));
        }
        Command::Add { id } => model.add_typed(&id)?,
        Command::AddFound { id } => {
            let id = id.parse()?;
            let row = model.rows.iter().find_map(|row| match row {
                Row::Found { device, .. } if device.id == id => Some(device.clone()),
                _ => None,
            });
            let node = model.nodes.iter().find(|node| node.id == Some(id)).cloned();
            match (row, node) {
                (Some(device), _) => model.ask(device, false),
                (None, Some(node)) => model.open(&node),
                (None, None) => return Err("That device is gone".into()),
            }
        }
        Command::CancelAsking => model.cancel_asking(),
        Command::Remove { id } => model.remove(id.parse()?),
        Command::Answer { yes } => model.answer(yes),
        Command::Revoke { id } => {
            let id = id.parse()?;
            let entry = state::allowed(model).find(|(allowed, _)| *allowed == id);
            if let Some(entry) = entry.map(|(_, entry)| entry.clone()) {
                model.revoke(&entry);
            }
        }
        Command::Undo => {
            let notice = model.notice.take();
            if let Some((_, Action::Restore(device))) = notice.and_then(|notice| notice.action) {
                model.restore(device);
            }
        }
        Command::Dismiss => model.notice = None,
        Command::Rename { name } => model.rename(&name)?,
        Command::Internet { on } => {
            if model.config.internet != on {
                model.toggle_internet();
            }
        }
        Command::Server { address } => model.set_server(&address)?,
        Command::Pause => model.pause(),
        Command::Resume => model.resume(),
    }
    Ok(())
}

/// Handles what happened in the meantime, runs a command, and tells what to
/// show then.
fn update(model: &mut Model, command: &str) -> String {
    let catch_up = |model: &mut Model| {
        while let Some(message) = model.next() {
            model.receive(message);
        }
    };
    catch_up(model);
    let error = run(model, command).err().map(|error| error.to_string());
    catch_up(model);
    serde_json::to_string(&State::of(model, error)).expect("this can always be written")
}

/// # Safety
/// `text` has to be a C string.
unsafe fn read<'a>(text: *const c_char) -> std::borrow::Cow<'a, str> {
    unsafe { CStr::from_ptr(text) }.to_string_lossy()
}

fn hand_over(text: String) -> *mut c_char {
    // JSON never contains a zero, and errors shouldn't.
    CString::new(text.replace('\0', "")).expect("there are no zeros left").into_raw()
}

/// # Safety
/// See `quickfs.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn quickfs_open(
    folder: *const c_char,
    received: *const c_char,
    name: *const c_char,
    changed: extern "C" fn(*mut c_void),
    context: *mut c_void,
    error: *mut *mut c_char,
) -> *mut QuickFS {
    let (folder, received, name) = unsafe { (read(folder), read(received), read(name)) };
    // Pointers can't go to other threads, as nobody knows if that's fine. Here
    // the app promises that it is.
    let context = context as usize;
    let changed = move || changed(context as *mut c_void);
    match open(Path::new(&*folder), Path::new(&*received), &name, changed) {
        Ok(model) => Box::into_raw(Box::new(QuickFS(Mutex::new(model)))),
        Err(e) => {
            unsafe { *error = hand_over(e.to_string()) };
            std::ptr::null_mut()
        }
    }
}

/// # Safety
/// See `quickfs.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn quickfs_run(
    quickfs: *const QuickFS,
    command: *const c_char,
) -> *mut c_char {
    let (quickfs, command) = unsafe { (&*quickfs, read(command)) };
    hand_over(update(&mut quickfs.0.lock().unwrap(), &command))
}

/// # Safety
/// See `quickfs.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn quickfs_free(text: *mut c_char) {
    if !text.is_null() {
        drop(unsafe { CString::from_raw(text) });
    }
}

#[cfg(test)]
mod tests;
