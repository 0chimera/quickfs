//! The window: pick a device, drop files on it.

#![windows_subsystem = "windows"]

mod draw;
mod paint;
mod state;

use draw::{BOLD, MONO, TEXT, baseline, text};
use fltk::app;
use fltk::enums::{Cursor, Event as Ui, Font, FrameType, Key};
use fltk::prelude::*;
use fltk::{dialog, frame, input, window};
use paint::{HEIGHT, Hit, WIDTH};
use quickfs::config::Config;
use quickfs::discovery::Network;
use quickfs::receive::{self, Event};
use quickfs::send;
use state::{Action, App, Message, Row, Throttle, post, watch, work};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Instant;

fn main() {
    let app = app::App::default();
    if cfg!(windows) {
        Font::set_font(TEXT, "Segoe UI");
        Font::set_font(BOLD, "BSegoe UI");
        Font::set_font(MONO, "Consolas");
    } else if cfg!(target_os = "macos") {
        Font::set_font(MONO, "Menlo");
    }
    let config = match Config::open() {
        Ok(config) => config,
        Err(e) => {
            dialog::alert_default(&format!("QuickFS can't start: {e}"));
            return;
        }
    };

    let network = Arc::new(Network::join(config.internet));
    let (messages, inbox) = channel();
    let (jobs, queue) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let (config, network) = (config.clone(), network.clone());
        let (cancel, messages) = (cancel.clone(), messages.clone());
        std::thread::spawn(move || work(queue, config, network, cancel, messages));
    }
    let recheck = Arc::new(AtomicBool::new(false));
    {
        let (config, network) = (config.clone(), network.clone());
        let (recheck, messages) = (recheck.clone(), messages.clone());
        std::thread::spawn(move || watch(config, network, recheck, messages));
    }
    let receiving = {
        let messages = messages.clone();
        let throttle = Mutex::new(Throttle::default());
        let handler = move |transfer, event| {
            if matches!(event, Event::Progress { .. }) && !throttle.lock().unwrap().ready() {
                return;
            }
            post(&messages, Message::Incoming(transfer, event));
        };
        receive::start(config.clone(), &network, Arc::new(handler))
    };

    let mut state = App::new(config, network.clone(), messages, jobs, cancel, recheck);
    if let Err(e) = receiving {
        state.warn(format!("Can't receive: {e}"));
    }
    let state = Rc::new(RefCell::new(state));

    let mut window = window::Window::default().with_size(WIDTH, HEIGHT).with_label("QuickFS");
    window.set_xclass("quickfs");
    // macOS takes the icon from the app bundle.
    #[cfg(not(target_os = "macos"))]
    window.set_icon(
        fltk::image::PngImage::from_data(include_bytes!("../../../assets/icon-64.png")).ok(),
    );
    let mut canvas = frame::Frame::default().with_size(WIDTH, HEIGHT);
    let mut entry = input::Input::default();
    style_entry(&mut entry, &state);
    window.end();
    window.resizable(&canvas);
    window.size_range(280, 400, 0, 0);
    window.set_callback({
        let state = state.clone();
        move |window| {
            let question = "A transfer is still running. Quit and stop it?";
            let busy = state.borrow().busy();
            if !busy || dialog::choice2_default(question, "Keep going", "Quit", "") == Some(1) {
                window.hide();
            }
        }
    });

    canvas.draw({
        let state = state.clone();
        move |canvas| state.borrow().paint(canvas.w(), canvas.h())
    });
    canvas.handle({
        let state = state.clone();
        let mut entry = entry.clone();
        move |canvas, event| handle(canvas, event, &state, &mut entry)
    });
    window.show();
    let _ = canvas.take_focus();

    app::add_timeout3(1.0, {
        let (state, canvas) = (state.clone(), canvas.clone());
        move |handle| {
            if state.borrow_mut().refresh() {
                repaint(&canvas);
            }
            app::repeat_timeout3(1.0, handle);
        }
    });

    while app.wait() {
        let mut changed = false;
        while let Ok(message) = inbox.try_recv() {
            let question = matches!(message, Message::Incoming(_, Event::Asked { .. }));
            state.borrow_mut().receive(message);
            changed = true;
            if question {
                // Someone is waiting for an answer, so come to the front.
                entry.hide();
                state.borrow_mut().adding = false;
                window.show();
            }
        }
        if changed {
            repaint(&canvas);
        }
    }
    // Worker threads still hold on to the network, so say goodbye explicitly.
    network.leave();
}

/// Redraws everything: the text field sits on top of the canvas, so redrawing
/// just that would paint over the field.
fn repaint(canvas: &frame::Frame) {
    if let Some(mut window) = canvas.window() {
        window.redraw();
    }
}

fn style_entry(entry: &mut input::Input, state: &Rc<RefCell<App>>) {
    let muted = {
        let app = state.borrow();
        entry.set_frame(FrameType::FlatBox);
        entry.set_color(app.theme.surface);
        entry.set_text_color(app.theme.ink);
        entry.set_cursor_color(app.theme.ink);
        entry.set_selection_color(app.theme.line);
        entry.set_text_font(MONO);
        entry.set_text_size(14);
        entry.hide();
        app.theme.muted
    };
    entry.draw(move |entry| {
        if entry.value().is_empty() {
            let area = draw::Area { x: entry.x(), y: entry.y(), w: entry.w(), h: entry.h() };
            text("Enter its ID", TEXT, 14, muted, area.x + 4, baseline(&area, 14));
        }
    });
    let state = state.clone();
    entry.handle(move |entry, event| {
        let key = app::event_key();
        if event != Ui::KeyDown || !matches!(key, Key::Enter | Key::KPEnter | Key::Escape) {
            return false;
        }
        let mut app = state.borrow_mut();
        if key == Key::Escape || entry.value().trim().is_empty() {
            app.adding = false;
        } else if let Err(e) = app.add_typed(&entry.value()) {
            app.warn(e.to_string());
        }
        let done = !app.adding;
        // Hiding moves the focus, which calls `handle` below.
        drop(app);
        if done {
            entry.hide();
        }
        if let Some(mut window) = entry.window() {
            window.redraw();
        }
        true
    });
}

fn handle(
    canvas: &mut frame::Frame,
    event: Ui,
    state: &Rc<RefCell<App>>,
    entry: &mut input::Input,
) -> bool {
    // These can arrive in the middle of handling another event, whenever that
    // moves the focus, so they must not touch the state.
    if matches!(event, Ui::Focus | Ui::Unfocus | Ui::Enter) {
        return true;
    }
    if event == Ui::Push {
        let _ = canvas.take_focus();
    }
    let mut app = state.borrow_mut();
    let layout = app.layout(canvas.w(), canvas.h());
    let hit = app.hit(&layout, app::event_coords());
    let row = match hit {
        Hit::Row(row) | Hit::RemoveRow(row) => Some(row),
        _ => None,
    };
    match event {
        Ui::Move => {
            let clickable = hit != Hit::Nothing;
            fltk::draw::set_cursor(if clickable { Cursor::Hand } else { Cursor::Default });
            if app.hovered != row {
                app.hovered = row;
                repaint(canvas);
            }
            true
        }
        Ui::Leave => {
            fltk::draw::set_cursor(Cursor::Default);
            app.hovered = None;
            repaint(canvas);
            true
        }
        Ui::Push => {
            repaint(canvas);
            // Whatever is clicked, the text field is done.
            app.adding = hit == Hit::AddById;
            drop(app);
            entry.hide();
            click(canvas, hit, state, entry);
            true
        }
        Ui::MouseWheel => {
            let step = app::event_dy_value().signum() as isize;
            if app.settings_open {
                let last = app.allowed.len() - layout.allowed.len();
                app.first_allowed = app.first_allowed.saturating_add_signed(step).min(last);
            } else {
                let last = app.rows.len() - layout.rows.len();
                app.first_row = app.first_row.saturating_add_signed(step).min(last);
            }
            repaint(canvas);
            true
        }
        Ui::KeyDown => {
            match app::event_key() {
                Key::Escape if app.settings_open => app.settings_open = false,
                Key::Up => app.select_next(-1, layout.rows.len()),
                Key::Down => app.select_next(1, layout.rows.len()),
                Key::Enter if app.device().is_some() && app.sending.is_none() => {
                    drop(app);
                    click(canvas, Hit::Drop, state, entry);
                }
                _ => return false,
            }
            repaint(canvas);
            true
        }
        Ui::DndEnter | Ui::DndDrag => {
            app.dragging = true;
            app.settings_open = false;
            // Dropping straight onto a device works too.
            if let Some(row) = row {
                app.select(row);
            }
            repaint(canvas);
            app.device().is_some()
        }
        Ui::DndLeave => {
            app.dragging = false;
            repaint(canvas);
            true
        }
        Ui::DndRelease => app.device().is_some(),
        Ui::Paste => {
            app.dragging = false;
            app.send(send::dropped_paths(&app::event_text()));
            repaint(canvas);
            true
        }
        _ => false,
    }
}

/// Nothing here may hold on to the state while it opens a dialog or moves the
/// focus: both make fltk call [`handle`] or paint the window.
fn click(canvas: &frame::Frame, hit: Hit, state: &Rc<RefCell<App>>, entry: &mut input::Input) {
    match hit {
        Hit::Nothing => {}
        Hit::Settings => {
            let mut app = state.borrow_mut();
            app.settings_open = !app.settings_open;
        }
        Hit::CopyId => {
            let mut app = state.borrow_mut();
            app::copy(&app.config.id.to_string());
            app.copied = Some(Instant::now());
            let canvas = canvas.clone();
            app::add_timeout3(1.6, move |_| repaint(&canvas));
        }
        Hit::Row(row) => {
            let mut app = state.borrow_mut();
            match app.rows[row].clone() {
                Row::Nearby { device, .. } => app.ask(device, false),
                _ => app.select(row),
            }
        }
        Hit::RemoveRow(row) => state.borrow_mut().remove(row),
        Hit::AddById => {
            let area = {
                let app = state.borrow();
                app.layout(canvas.w(), canvas.h()).add
            };
            entry.resize(area.x + 7, area.y + 4, area.w - 14, area.h - 12);
            entry.set_value("");
            entry.show();
            let _ = entry.take_focus();
        }
        Hit::Drop => {
            let paths = choose(dialog::NativeFileChooserType::BrowseMultiFile, None);
            if !paths.is_empty() {
                state.borrow_mut().send(paths);
            }
        }
        Hit::CancelSending => state.borrow().cancel.store(true, Ordering::Relaxed),
        Hit::CancelAsking => {
            if let Some(asking) = &state.borrow().asking {
                asking.cancel.store(true, Ordering::Relaxed);
            }
        }
        Hit::Yes => state.borrow_mut().answer(true),
        Hit::No => state.borrow_mut().answer(false),
        Hit::Notice => {
            let action = state.borrow_mut().notice.take().and_then(|notice| notice.action);
            match action {
                Some((_, Action::Reveal(path))) => reveal(path),
                Some((_, Action::Restore(device))) => state.borrow_mut().restore(device),
                None => {}
            }
        }
        Hit::Folder => {
            let current = state.borrow().config.downloads.clone();
            let kind = dialog::NativeFileChooserType::BrowseSaveDir;
            if let Some(folder) = choose(kind, Some(&current)).first() {
                state.borrow_mut().set_folder(folder);
            }
        }
        Hit::Internet => state.borrow_mut().toggle_internet(),
        Hit::Disallow(index) => state.borrow_mut().disallow(index),
    }
    repaint(canvas);
}

/// Opens the system's dialog for choosing files or a folder.
fn choose(kind: dialog::NativeFileChooserType, start: Option<&Path>) -> Vec<PathBuf> {
    let mut chooser = dialog::NativeFileChooser::new(kind);
    chooser.set_title(match start {
        Some(_) => "Choose where received files go",
        None => "Choose files to send",
    });
    if let Some(start) = start {
        let _ = chooser.set_directory(&start);
    }
    chooser.show();
    chooser.filenames().into_iter().filter(|path| !path.as_os_str().is_empty()).collect()
}

/// Shows a file in the system's file manager.
fn reveal(path: PathBuf) {
    std::thread::spawn(move || {
        let folder = path.parent().unwrap_or(Path::new("/"));
        let mut command = if cfg!(target_os = "macos") {
            let mut command = Command::new("open");
            command.arg("-R").arg(&path);
            command
        } else if cfg!(windows) {
            let mut command = Command::new("explorer");
            command.arg(folder);
            command
        } else {
            let mut command = Command::new("xdg-open");
            command.arg(folder);
            command
        };
        let _ = command.status();
    });
}
