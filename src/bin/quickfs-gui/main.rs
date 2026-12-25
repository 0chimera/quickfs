//! The window: pick a device, drop files on it.

#![windows_subsystem = "windows"]

mod draw;
mod instance;
#[cfg(target_os = "macos")]
mod mac;
mod paint;
mod startup;
mod state;
mod tray;
mod update;

use draw::{BOLD, MONO, TEXT, baseline, text};
use fltk::app;
use fltk::enums::{Cursor, Event as Ui, Font, FrameType, Key};
use fltk::prelude::*;
use fltk::{dialog, frame, input, window};
use paint::{HEIGHT, Hit, WIDTH};
use quickfs::config::{Config, Role};
use quickfs::model::{Action, Model, Row};
use quickfs::send;
use state::{App, Field, Page, Update};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tray::{Tray, Wish};
use update::News;

fn main() {
    app::App::default();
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

    let told = |what| std::env::args().any(|arg| arg == what);
    let quiet = told(startup::QUIET);
    if told(update::RESTARTED) {
        wait_for_port(config.port);
    }
    if instance::hand_over(&config, quiet) {
        return;
    }
    // Things happen on other threads, but only this one may touch the window.
    let (wishes, wished) = mpsc::channel();
    let wish = move |wish| {
        let _ = wishes.send(wish);
        app::awake();
    };
    let show = wish.clone();
    // Without this, opening QuickFS again would just start another one.
    let _ = instance::listen(&config, move || show(Wish::Open));
    startup::refresh();
    update::tidy();
    let (reporter, news) = mpsc::channel();
    let report = move |news| {
        let _ = reporter.send(news);
        app::awake();
    };
    std::thread::spawn({
        let (config, report) = (config.clone(), report.clone());
        move || look_for_updates(&config, &report)
    });

    let model = Model::start(config, app::awake);
    let network = model.network.clone();
    let state = Rc::new(RefCell::new(App::new(model)));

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
    let tray: Rc<RefCell<Option<Tray>>> = Rc::default();
    let running = Rc::new(Cell::new(true));
    window.set_callback({
        let (state, tray, running) = (state.clone(), tray.clone(), running.clone());
        move |window| {
            let stays = state.borrow().config.tray;
            if stays {
                put_away(window, tray.borrow().as_ref());
            } else if may_quit(window, &state) {
                running.set(false);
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
        move |canvas, event| {
            if event == Ui::Push && start_update(canvas, &state, &report) {
                return true;
            }
            handle(canvas, event, &state, &mut entry)
        }
    });
    // SAFETY: this is the thread that uses the display from now on.
    unsafe { app::open_display() };
    #[cfg(target_os = "macos")]
    mac::on_reopen({
        let wish = wish.clone();
        move || wish(Wish::Open)
    });
    let follow_tray = {
        let (state, tray, before) = (state.clone(), tray.clone(), Cell::new(false));
        move || {
            let wanted = state.borrow().config.tray;
            if before.replace(wanted) != wanted {
                *tray.borrow_mut() = wanted.then(|| Tray::new(wish.clone())).flatten();
            }
        }
    };
    follow_tray();
    if quiet && state.borrow().config.tray {
        #[cfg(target_os = "macos")]
        mac::show_in_dock(false);
        // The desktop may still be starting too, but should have a tray soon.
        let (mut window, tray) = (window.clone(), tray.clone());
        app::add_timeout3(20.0, move |_| {
            let hidden = tray.borrow().as_ref().is_some_and(Tray::is_visible);
            if !hidden && !window.shown() {
                window.show();
                window.iconize();
            }
        });
    } else {
        window.show();
        let _ = canvas.take_focus();
        if told(update::IN_FRONT) {
            instance::to_front(&window);
        }
    }

    app::add_timeout3(1.0, {
        let (state, canvas) = (state.clone(), canvas.clone());
        move |handle| {
            if state.borrow_mut().change(Model::refresh) {
                repaint(&canvas);
            }
            app::repeat_timeout3(1.0, handle);
        }
    });

    // What to start once this has ended, and whether without its window or in
    // front of all others.
    let mut next = None;
    while running.get() {
        // Unlike `app.wait`, this goes on without a window.
        let _ = app::wait_for(60.0);
        while let Ok(wish) = wished.try_recv() {
            match wish {
                Wish::Open => {
                    bring_back(&mut window);
                    instance::to_front(&window);
                }
                Wish::Quit => running.set(!may_quit(&mut window, &state)),
            }
        }
        // From the menu of a Mac, which closed the window before.
        if app::should_program_quit() {
            app::program_should_quit(false);
            running.set(!may_quit(&mut window, &state));
        }
        follow_tray();
        let mut changed = false;
        while let Ok(news) = news.try_recv() {
            changed = true;
            state.borrow_mut().hear(news);
        }
        if let Update::Ready(program) = &state.borrow().update
            && !state.borrow().busy()
        {
            next = Some((program.clone(), !window.shown(), app::focus().is_some()));
            running.set(false);
        }
        loop {
            let Some(message) = state.borrow().next() else { break };
            changed = true;
            if state.borrow_mut().receive(message) {
                // Someone is waiting for an answer, so come to the front.
                entry.hide();
                bring_back(&mut window);
            }
        }
        if changed {
            repaint(&canvas);
        }
    }
    window.hide();
    *tray.borrow_mut() = None;
    // Worker threads still hold on to the network, so say goodbye explicitly.
    network.leave();
    if let Some((program, hidden, in_front)) = next {
        instance::leave(&state.borrow().config);
        if let Err(e) = update::start(&program, hidden, in_front) {
            dialog::alert_default(&format!("QuickFS was updated. Please start it again: {e}"));
        }
    }
}

/// The QuickFS that started this one needs a moment to end.
fn wait_for_port(port: u16) {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(10)
        && std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, port)).is_err()
    {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Now, and then every few hours, as QuickFS may run for weeks.
fn look_for_updates(config: &Config, report: &impl Fn(News)) {
    loop {
        // Whoever keeps to their own network means it.
        let hours = match config.latest().internet.then(update::check) {
            Some(Ok(found)) => {
                found.into_iter().for_each(|release| report(News::Found(release)));
                6
            }
            // Probably offline.
            _ => 1,
        };
        std::thread::sleep(Duration::from_secs(hours * 60 * 60));
    }
}

/// Installs the new version if that's what was clicked.
fn start_update(
    canvas: &frame::Frame,
    state: &Rc<RefCell<App>>,
    report: &(impl Fn(News) + Clone + Send + 'static),
) -> bool {
    let mut app = state.borrow_mut();
    let hit = app.hit(&app.layout(canvas.w(), canvas.h()), app::event_coords());
    let release = match &app.update {
        Update::Available(release) if hit == Hit::Update => release.clone(),
        _ => return false,
    };
    app.update = Update::Coming(0);
    repaint(canvas);
    let report = report.clone();
    std::thread::spawn(move || {
        let done = update::install(&release, |percent| report(News::Progress(percent)));
        report(match done {
            Ok(program) => News::Installed(program),
            Err(e) => News::Failed(e.to_string(), release),
        });
    });
    true
}

/// Closes the window, but nothing else.
fn put_away(window: &mut window::Window, tray: Option<&Tray>) {
    if tray.is_some_and(Tray::is_visible) {
        window.hide();
        #[cfg(target_os = "macos")]
        mac::show_in_dock(false);
    } else {
        // There would be nothing left to click on.
        window.iconize();
    }
}

fn bring_back(window: &mut window::Window) {
    #[cfg(target_os = "macos")]
    mac::show_in_dock(true);
    window.show();
}

/// Asks first if someone would miss QuickFS.
fn may_quit(window: &mut window::Window, state: &Rc<RefCell<App>>) -> bool {
    let question = {
        let app = state.borrow();
        let members = || app.config.members().is_ok_and(|members| !members.is_empty());
        if app.busy() {
            "A transfer is still running. Quit and stop it?"
        } else if app.config.role == Role::Server && members() {
            "Other devices use this one as their server. Quit anyway?"
        } else {
            return true;
        }
    };
    bring_back(window);
    dialog::choice2_default(question, "Keep going", "Quit", "") == Some(1)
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
    entry.draw({
        let state = state.clone();
        move |entry| {
            if entry.value().is_empty() {
                let area = draw::Area { x: entry.x(), y: entry.y(), w: entry.w(), h: entry.h() };
                let hint = match state.borrow().editing {
                    Some(Field::Server) => "Its address, or empty for none",
                    _ => "Enter its ID",
                };
                text(hint, TEXT, 14, muted, area.x + 4, baseline(&area, 14));
            }
        }
    });
    let state = state.clone();
    entry.handle(move |entry, event| {
        let key = app::event_key();
        if event != Ui::KeyDown || !matches!(key, Key::Enter | Key::KPEnter | Key::Escape) {
            return false;
        }
        let mut app = state.borrow_mut();
        let typed = entry.value();
        let result = match app.editing {
            Some(Field::Server) if key != Key::Escape => {
                app.change(|model| model.set_server(&typed))
            }
            Some(Field::DeviceId) if key != Key::Escape && !typed.trim().is_empty() => {
                app.change(|model| model.add_typed(&typed))
            }
            _ => Ok(()),
        };
        let done = result.is_ok();
        match result {
            Ok(()) => app.editing = None,
            Err(e) => app.change(|model| model.warn(e.to_string())),
        }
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
            app.editing = match hit {
                Hit::AddById => Some(Field::DeviceId),
                Hit::Server if app.config.role == Role::Client => Some(Field::Server),
                _ => None,
            };
            drop(app);
            entry.hide();
            click(canvas, hit, state, entry);
            true
        }
        Ui::MouseWheel => {
            let step = app::event_dy_value().signum() as isize;
            match app.page {
                Page::Devices => {
                    let last = app.rows.len() - layout.rows.len();
                    app.first_row = app.first_row.saturating_add_signed(step).min(last);
                }
                Page::Settings => {
                    let last = app.lines() - layout.lines.len();
                    app.first_line = app.first_line.saturating_add_signed(step).min(last);
                }
                Page::Network => {}
            }
            repaint(canvas);
            true
        }
        Ui::KeyDown => {
            match app::event_key() {
                Key::Escape if app.page != Page::Devices => app.page = Page::Devices,
                _ if app.page != Page::Devices => return false,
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
            app.page = Page::Devices;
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
            let paths = send::dropped_paths(&app::event_text());
            app.change(|model| model.send(paths));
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
        // Clicks on updates end up elsewhere.
        Hit::Nothing | Hit::Update => {}
        Hit::Settings => {
            let mut app = state.borrow_mut();
            match app.page {
                Page::Devices => app.open_settings(),
                _ => app.page = Page::Devices,
            }
        }
        Hit::Network => state.borrow_mut().page = Page::Network,
        Hit::Node(index) => state.borrow_mut().open_node(index),
        Hit::CopyId => copy(canvas, hit, state),
        Hit::Row(row) => {
            let mut app = state.borrow_mut();
            match app.rows[row].clone() {
                Row::Found { device, .. } => app.change(|model| model.ask(device, false)),
                _ => app.select(row),
            }
        }
        Hit::RemoveRow(row) => state.borrow_mut().remove(row),
        Hit::AddById => {
            let area = state.borrow().layout(canvas.w(), canvas.h()).add;
            edit(entry, draw::Area { h: area.h - 4, ..area }, "");
        }
        Hit::Server => {
            let (role, area, server) = {
                let app = state.borrow();
                let area = app.layout(canvas.w(), canvas.h()).server;
                (app.config.role, area, app.config.server.clone())
            };
            match role {
                Role::Server => copy(canvas, hit, state),
                Role::Client => {
                    edit(entry, area, &server.map(|s| s.to_string()).unwrap_or_default());
                }
            }
        }
        Hit::Role(role) => state.borrow_mut().change(|model| model.set_role(role)),
        Hit::TakeBack(letter) => state.borrow_mut().change(|model| model.take_back(letter)),
        Hit::Drop => {
            let paths = choose(dialog::NativeFileChooserType::BrowseMultiFile, None);
            if !paths.is_empty() {
                state.borrow_mut().change(|model| model.send(paths));
            }
        }
        Hit::CancelSending => state.borrow().cancel_sending(),
        Hit::CancelAsking => state.borrow().cancel_asking(),
        Hit::Yes => state.borrow_mut().change(|model| model.answer(true)),
        Hit::No => state.borrow_mut().change(|model| model.answer(false)),
        Hit::Notice => {
            let notice = state.borrow_mut().change(|model| model.notice.take());
            let action = notice.and_then(|notice| notice.action);
            match action {
                Some((_, Action::Reveal(path))) => reveal(path),
                Some((_, Action::Browse(page))) => browse(page),
                Some((_, Action::Restore(device))) => {
                    state.borrow_mut().change(|model| model.restore(device));
                }
                None => {}
            }
        }
        Hit::Folder => {
            let current = state.borrow().config.downloads.clone();
            let kind = dialog::NativeFileChooserType::BrowseSaveDir;
            if let Some(folder) = choose(kind, Some(&current)).first() {
                state.borrow_mut().change(|model| model.set_folder(folder));
            }
        }
        Hit::Internet => state.borrow_mut().change(Model::toggle_internet),
        Hit::Startup => state.borrow_mut().toggle_startup(),
        Hit::Tray => state.borrow_mut().change(Model::toggle_tray),
        Hit::RemoveEntry(index) => state.borrow_mut().revoke(index),
    }
    repaint(canvas);
}

/// Puts the text field into a box.
fn edit(entry: &mut input::Input, area: draw::Area, value: &str) {
    entry.resize(area.x + 7, area.y + 4, area.w - 14, area.h - 8);
    entry.set_value(value);
    entry.show();
    let _ = entry.take_focus();
    let _ = entry.set_position(value.len() as i32);
    let _ = entry.set_mark(0);
}

/// Copies this device's ID, or its address as a server, and says so for a while.
fn copy(canvas: &frame::Frame, hit: Hit, state: &Rc<RefCell<App>>) {
    let mut app = state.borrow_mut();
    match hit {
        Hit::Server => app::copy(&format!("{}@{}", app.config.id, app.address.0)),
        _ => app::copy(&app.config.id.to_string()),
    }
    app.copied = Some((hit, Instant::now()));
    let canvas = canvas.clone();
    app::add_timeout3(1.6, move |_| repaint(&canvas));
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

fn browse(page: &'static str) {
    let program = match std::env::consts::OS {
        "macos" => "open",
        "windows" => "explorer",
        _ => "xdg-open",
    };
    std::thread::spawn(move || Command::new(program).arg(page).status());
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
