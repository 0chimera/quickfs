//! The window: pick a device, drop files on it.

#![windows_subsystem = "windows"]

use fltk::app;
use fltk::enums::{Color, Cursor, Event as Ui, Font, FrameType, Key};
use fltk::prelude::*;
use fltk::{dialog, draw, frame, input, window};
use quickfs::config::{Config, Device, parse_target};
use quickfs::discovery::Network;
use quickfs::receive::{self, Event};
use quickfs::send::{self, Sent};
use quickfs::{Result, human_bytes};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const WIDTH: i32 = 320;
const HEIGHT: i32 = 460;
const MARGIN: i32 = 14;
const HEADER: i32 = 72;
const ROW: i32 = 36;
const FOOTER: i32 = 38;
/// The drop area never gets smaller than this, however long the list is.
const MIN_DROP: i32 = 150;

const TEXT: Font = Font::Helvetica;
const BOLD: Font = Font::HelveticaBold;
const MONO: Font = Font::Courier;

/// What background threads tell the window.
enum Message {
    Sending {
        file: String,
        done: u64,
        total: u64,
    },
    Sent {
        device: String,
        result: Result<Sent>,
    },
    Incoming(u64, Event),
    /// A device just added answered, or not.
    Checked {
        name: String,
        reachable: bool,
    },
}

struct Job {
    device: Device,
    paths: Vec<PathBuf>,
}

struct Sending {
    device: String,
    file: String,
    done: u64,
    total: u64,
    /// For the speed: when data first moved.
    started: Option<Instant>,
}

/// How the last drop ended, shown in the drop area until the next one.
struct Outcome {
    title: String,
    detail: String,
    kind: OutcomeKind,
}

enum OutcomeKind {
    Sent,
    Cancelled,
    Failed,
}

#[derive(Clone)]
enum Action {
    Reveal(PathBuf),
    Restore(Device),
}

struct Notice {
    text: String,
    failed: bool,
    action: Option<(&'static str, Action)>,
}

struct App {
    config: Config,
    network: Arc<Network>,
    messages: Sender<Message>,
    jobs: Sender<Job>,
    cancel: Arc<AtomicBool>,
    theme: Theme,

    devices: Vec<Device>,
    online: Vec<bool>,
    selected: Option<quickfs::id::DeviceId>,
    first_row: usize,
    /// Row under the pointer.
    hovered: Option<usize>,
    adding: bool,
    dragging: bool,
    copied: Option<Instant>,

    waiting: Vec<String>,
    sending: Option<Sending>,
    outcome: Option<Outcome>,
    incoming: HashMap<u64, (String, u64, u64)>,
    notice: Option<Notice>,
}

#[derive(Clone, Copy)]
struct Area {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Area {
    fn holds(&self, (x, y): (i32, i32)) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    fn inset(&self, by: i32) -> Self {
        Self { x: self.x + by, y: self.y + by, w: self.w - 2 * by, h: self.h - 2 * by }
    }
}

struct Layout {
    header: Area,
    /// Visible rows, starting with `App::first_row`.
    rows: Vec<Area>,
    add: Area,
    drop: Area,
    cancel: Area,
    footer: Area,
}

impl App {
    fn layout(&self, w: i32, h: i32) -> Layout {
        let inner = w - 2 * MARGIN;
        let room = (h - HEADER - ROW - FOOTER - MIN_DROP - 8) / ROW;
        let visible = (self.devices.len() - self.first_row).min(room.max(1) as usize);
        let row = |n: usize| Area { x: MARGIN, y: HEADER + n as i32 * ROW, w: inner, h: ROW };
        let add = row(visible);
        let top = add.y + ROW + 8;
        let drop = Area { x: MARGIN, y: top, w: inner, h: h - FOOTER - top };
        Layout {
            header: Area { x: 0, y: 0, w, h: HEADER - 8 },
            rows: (0..visible).map(row).collect(),
            add,
            drop,
            cancel: Area { x: drop.x + drop.w / 2 - 40, y: drop.y + drop.h - 38, w: 80, h: 26 },
            footer: Area { x: MARGIN, y: h - FOOTER, w: inner, h: FOOTER },
        }
    }

    fn device(&self) -> Option<&Device> {
        self.devices.iter().find(|d| Some(d.id) == self.selected)
    }

    /// Picks up changes made elsewhere: the command line, or the network.
    fn refresh(&mut self) -> bool {
        let devices = self.config.devices().unwrap_or_else(|_| self.devices.clone());
        let online: Vec<_> =
            devices.iter().map(|d| !self.network.addresses(d.id).is_empty()).collect();
        let changed = devices != self.devices || online != self.online;
        self.devices = devices;
        self.online = online;
        self.first_row = self.first_row.min(self.devices.len().saturating_sub(1));
        if self.device().is_none() {
            self.selected = self.devices.first().map(|d| d.id);
        }
        changed
    }

    fn select(&mut self, index: usize) {
        if let Some(device) = self.devices.get(index) {
            self.selected = Some(device.id);
            self.outcome = None;
        }
    }

    /// Moves the selection, scrolling if needed. `visible` rows fit at once.
    fn select_next(&mut self, step: isize, visible: usize) {
        let current = self.devices.iter().position(|d| Some(d.id) == self.selected);
        let next = current.unwrap_or(0).saturating_add_signed(step);
        let next = next.min(self.devices.len().saturating_sub(1));
        self.select(next);
        self.first_row = self.first_row.clamp((next + 1).saturating_sub(visible), next);
    }

    fn send(&mut self, paths: Vec<PathBuf>) {
        let Some(device) = self.device().cloned() else { return };
        if paths.is_empty() {
            self.fail("Only files and folders can be sent".into());
            return;
        }
        self.outcome = None;
        self.waiting.push(device.name.clone());
        if self.sending.is_none() {
            self.next_job();
        }
        let _ = self.jobs.send(Job { device, paths });
    }

    /// Shows the next waiting job; the worker picks it up by itself.
    fn next_job(&mut self) {
        self.sending = (!self.waiting.is_empty()).then(|| Sending {
            device: self.waiting.remove(0),
            file: String::new(),
            done: 0,
            total: 0,
            started: None,
        });
    }

    fn fail(&mut self, reason: String) {
        self.outcome =
            Some(Outcome { title: "Not sent".into(), detail: reason, kind: OutcomeKind::Failed });
    }

    fn say(&mut self, text: String) {
        self.notice = Some(Notice { text, failed: false, action: None });
    }

    fn warn(&mut self, text: String) {
        self.notice = Some(Notice { text, failed: true, action: None });
    }

    fn add(&mut self, text: &str) -> Result<()> {
        let (id, address) = parse_target(text)?;
        let known = self.devices.iter().find(|d| d.id == id);
        let name = known.map_or_else(|| id.to_string(), |d| d.name.clone());
        let device = Device { id, address, name };
        self.config.save_device(device.clone())?;
        self.adding = false;
        self.refresh();
        self.selected = Some(id);
        self.outcome = None;
        self.say(format!("Looking for {id}"));

        let (config, network, messages) =
            (self.config.clone(), self.network.clone(), self.messages.clone());
        std::thread::spawn(move || {
            let found = send::connect(&config, &network, &device);
            let mut device = device;
            if let Ok(channel) = &found
                && !channel.peer_name.is_empty()
            {
                device.name = channel.peer_name.clone();
                let _ = config.save_device(device.clone());
            }
            post(&messages, Message::Checked { name: device.name, reachable: found.is_ok() });
        });
        Ok(())
    }

    fn remove(&mut self, index: usize) {
        let device = self.devices[index].clone();
        match self.config.remove_device(device.id) {
            Ok(()) => {
                self.notice = Some(Notice {
                    text: format!("Removed {}", device.name),
                    failed: false,
                    action: Some(("Undo", Action::Restore(device))),
                });
            }
            Err(e) => self.warn(e.to_string()),
        }
        self.hovered = None;
        self.refresh();
    }

    fn receive(&mut self, message: Message) {
        match message {
            Message::Sending { file, done, total } => {
                if let Some(sending) = &mut self.sending {
                    if done > 0 {
                        sending.started.get_or_insert_with(Instant::now);
                    }
                    sending.file = file;
                    sending.done = done;
                    sending.total = total;
                }
            }
            Message::Sent { device, result } => {
                match result {
                    Ok(sent) => {
                        let mut detail =
                            format!("{}, {}", files(sent.files), human_bytes(sent.bytes));
                        if !sent.skipped.is_empty() {
                            detail +=
                                &format!(". {} couldn't be read", files(sent.skipped.len() as u64));
                        }
                        let kind = if sent.skipped.is_empty() {
                            OutcomeKind::Sent
                        } else {
                            OutcomeKind::Failed
                        };
                        self.outcome =
                            Some(Outcome { title: format!("Sent to {device}"), detail, kind });
                    }
                    Err(e) if e.to_string() == send::CANCELLED => {
                        self.outcome = Some(Outcome {
                            title: send::CANCELLED.into(),
                            detail: "Drop files to send something else".into(),
                            kind: OutcomeKind::Cancelled,
                        });
                    }
                    Err(e) => self.fail(e.to_string()),
                }
                self.next_job();
            }
            Message::Checked { name, reachable } => {
                self.refresh();
                if reachable {
                    self.say(format!("Added {name}"));
                } else {
                    self.warn("Added, but it's offline or the ID is wrong".into());
                }
            }
            Message::Incoming(id, event) => match event {
                Event::Started { from, total, .. } => {
                    self.incoming.insert(id, (from, 0, total));
                }
                Event::Progress { done } => {
                    if let Some(transfer) = self.incoming.get_mut(&id) {
                        transfer.1 = done;
                    }
                }
                Event::Finished { saved, .. } => {
                    let (from, ..) = self.incoming.remove(&id).unwrap_or_default();
                    let what = match saved.as_slice() {
                        [one] => one.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                        many => format!("{} items", many.len()),
                    };
                    let action = saved.last().map(|path| ("Show", Action::Reveal(path.clone())));
                    let text = format!("{what} from {from}");
                    self.notice = Some(Notice { text, failed: false, action });
                }
                Event::Failed { reason } => {
                    let (from, ..) = self.incoming.remove(&id).unwrap_or_default();
                    self.warn(format!("From {from}: {reason}"));
                }
            },
        }
    }

    fn busy(&self) -> bool {
        self.sending.is_some() || !self.incoming.is_empty()
    }

    fn paint(&self, w: i32, h: i32) {
        let theme = &self.theme;
        let layout = self.layout(w, h);
        fill(Area { x: 0, y: 0, w, h }, theme.back);

        text("This device's ID", TEXT, 12, theme.muted, MARGIN, 26);
        text(&self.config.id.to_string(), MONO, 20, theme.ink, MARGIN, 50);
        let copied = self.copied.is_some_and(|t| t.elapsed() < Duration::from_millis(1500));
        let label = if copied { "Copied" } else { "Copy" };
        text_right(label, TEXT, 12, theme.muted, w - MARGIN, 49);

        for (n, row) in layout.rows.iter().enumerate() {
            self.paint_row(self.first_row + n, row);
        }
        if self.adding {
            // The text field itself sits on top of this.
            let field = Area { h: layout.add.h - 4, ..layout.add };
            rounded(field, theme.muted, 8);
            rounded(field.inset(1), theme.surface, 7);
        } else {
            text(
                "+  Add device",
                TEXT,
                14,
                theme.ink,
                layout.add.x + 10,
                baseline(&layout.add, 14),
            );
        }
        self.paint_drop_area(&layout);
        self.paint_footer(&layout.footer);
    }

    fn paint_row(&self, index: usize, row: &Area) {
        let theme = &self.theme;
        let device = &self.devices[index];
        let selected = Some(device.id) == self.selected;
        let hovered = self.hovered == Some(index);
        let box_ = Area { h: row.h - 4, ..*row };
        if selected {
            rounded(box_, theme.ink, 8);
        } else if hovered {
            rounded(box_, theme.line, 8);
        }
        let (ink, back) = if selected {
            (theme.back, theme.ink)
        } else {
            (theme.ink, if hovered { theme.line } else { theme.back })
        };

        let middle = box_.y + box_.h / 2;
        // Filled when online, a ring when not.
        draw::draw_circle_fill(
            row.x + 11,
            middle - 4,
            9,
            if self.online[index] { theme.good } else { theme.muted },
        );
        if !self.online[index] {
            draw::draw_circle_fill(row.x + 13, middle - 2, 5, back);
        }
        let mut right = row.x + row.w - 12;
        if hovered {
            draw::set_draw_color(ink);
            draw::set_line_style(draw::LineStyle::Solid, 1);
            draw::draw_line(right - 8, middle - 4, right, middle + 4);
            draw::draw_line(right - 8, middle + 4, right, middle - 4);
            right -= 18;
        }
        let left = row.x + 30;
        let name = fit(&device.name, TEXT, 14, right - left);
        text(&name, TEXT, 14, ink, left, baseline(&box_, 14));
    }

    fn paint_drop_area(&self, layout: &Layout) {
        let theme = &self.theme;
        let area = layout.drop;
        let dragging = self.dragging && self.selected.is_some();
        rounded(area, if dragging { theme.ink } else { theme.line }, 12);
        rounded(area.inset(if dragging { 2 } else { 1 }), theme.surface, 11);

        let center = area.y + area.h / 2;
        let width = area.w - 32;
        if dragging && let Some(device) = self.device() {
            let title = fit(&format!("Send to {}", device.name), BOLD, 17, width);
            centered(&title, BOLD, 17, theme.ink, &area, center + 6);
        } else if let Some(sending) = &self.sending {
            self.paint_sending(sending, layout);
        } else if let Some(outcome) = &self.outcome {
            let color = match outcome.kind {
                OutcomeKind::Sent => theme.good_text,
                OutcomeKind::Cancelled => theme.ink,
                OutcomeKind::Failed => theme.bad,
            };
            let title = fit(&outcome.title, BOLD, 17, width);
            let lines = wrap(&outcome.detail, TEXT, 13, width);
            let top = center - lines.len() as i32 * 9;
            centered(&title, BOLD, 17, color, &area, top);
            for (n, line) in lines.iter().enumerate() {
                centered(line, TEXT, 13, theme.ink, &area, top + 24 + n as i32 * 18);
            }
        } else if let Some(device) = self.device() {
            centered("Drop files here", BOLD, 17, theme.ink, &area, center - 4);
            let line = fit(&format!("to send them to {}", device.name), TEXT, 13, width);
            centered(&line, TEXT, 13, theme.muted, &area, center + 18);
            centered("or click to choose", TEXT, 13, theme.muted, &area, center + 36);
        } else {
            centered("Add a device first", BOLD, 17, theme.ink, &area, center - 4);
            centered("Its ID is at the top of", TEXT, 13, theme.muted, &area, center + 18);
            centered("its own QuickFS window", TEXT, 13, theme.muted, &area, center + 36);
        }
    }

    fn paint_sending(&self, sending: &Sending, layout: &Layout) {
        let theme = &self.theme;
        let area = layout.drop;
        let center = area.y + area.h / 2 - 14;
        let width = area.w - 32;
        let part = sending.done as f64 / sending.total.max(1) as f64;
        // The area itself fills up as the transfer goes on.
        draw::push_clip(area.x, area.y, (area.w as f64 * part) as i32, area.h);
        rounded(area.inset(1), theme.progress, 11);
        draw::pop_clip();

        if sending.started.is_none() {
            let line = fit(&format!("Connecting to {}", sending.device), BOLD, 17, width);
            centered(&line, BOLD, 17, theme.ink, &area, center + 6);
        } else {
            let percent = format!("{}%", (part * 100.0) as u32);
            centered(&percent, BOLD, 32, theme.ink, &area, center - 4);
            let name = sending.file.rsplit('/').next().unwrap_or_default();
            let device = fit(&format!(" to {}", sending.device), TEXT, 13, width / 2);
            let name = fit(name, TEXT, 13, width - draw::width(&device) as i32);
            let line = name + &device;
            centered(&line, TEXT, 13, theme.ink, &area, center + 20);
            centered(&self.pace(sending), TEXT, 13, theme.ink, &area, center + 38);
        }
        let button = layout.cancel;
        rounded(button, theme.line, 7);
        rounded(button.inset(1), theme.surface, 6);
        centered("Cancel", TEXT, 13, theme.ink, &button, baseline(&button, 13));
    }

    /// "112 MB/s, 3 min left"
    fn pace(&self, sending: &Sending) -> String {
        let seconds = sending.started.map_or(0.0, |t| t.elapsed().as_secs_f64());
        if seconds < 1.0 {
            return format!("{} of {}", human_bytes(sending.done), human_bytes(sending.total));
        }
        let speed = sending.done as f64 / seconds;
        let left = ((sending.total - sending.done) as f64 / speed.max(1.0)) as u64;
        let left = match left {
            0..60 => format!("{left} sec left"),
            60..3600 => format!("{} min left", left.div_ceil(60)),
            _ => format!("{:.1} h left", left as f64 / 3600.0),
        };
        let more = match self.waiting.len() {
            0 => String::new(),
            n => format!(", {n} waiting"),
        };
        format!("{}/s, {left}{more}", human_bytes(speed as u64))
    }

    fn paint_footer(&self, area: &Area) {
        let theme = &self.theme;
        let y = baseline(area, 13);
        if let Some((from, done, total)) = self.incoming.values().next() {
            let percent = (*done as f64 / (*total).max(1) as f64 * 100.0) as u32;
            let line = match self.incoming.len() {
                1 => format!("Receiving from {from}, {percent}%"),
                n => format!("Receiving {n} transfers"),
            };
            text(&fit(&line, TEXT, 13, area.w), TEXT, 13, theme.ink, area.x, y);
        } else if let Some(notice) = &self.notice {
            let mut width = area.w;
            if let Some((label, _)) = &notice.action {
                width -= text_right(label, BOLD, 13, theme.ink, area.x + area.w, y) + 12;
            }
            let color = if notice.failed { theme.bad } else { theme.muted };
            text(&fit(&notice.text, TEXT, 13, width), TEXT, 13, color, area.x, y);
        }
    }
}

struct Theme {
    back: Color,
    surface: Color,
    ink: Color,
    muted: Color,
    line: Color,
    progress: Color,
    good: Color,
    good_text: Color,
    bad: Color,
}

impl Theme {
    fn system() -> Self {
        let color = Color::from_hex;
        if prefers_dark() {
            Self {
                back: color(0x16181C),
                surface: color(0x1F2227),
                ink: color(0xECEEF1),
                muted: color(0x9AA1AC),
                line: color(0x363B44),
                progress: color(0x1F4A35),
                good: color(0x3DBB78),
                good_text: color(0x5CD394),
                bad: color(0xFF7A66),
            }
        } else {
            Self {
                back: color(0xF3F4F6),
                surface: color(0xFFFFFF),
                ink: color(0x16181D),
                muted: color(0x656B76),
                line: color(0xD8DBE1),
                progress: color(0xC9EBD7),
                good: color(0x1E9E5A),
                good_text: color(0x147A44),
                bad: color(0xBE2F1C),
            }
        }
    }
}

fn prefers_dark() -> bool {
    let output = |program: &str, args: &[&str]| {
        let mut command = Command::new(program);
        // Without this a console window flashes up.
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
        let output = command.args(args).output().map(|o| o.stdout).unwrap_or_default();
        String::from_utf8_lossy(&output).into_owned()
    };
    if cfg!(target_os = "macos") {
        output("defaults", &["read", "-g", "AppleInterfaceStyle"]).contains("Dark")
    } else if cfg!(windows) {
        let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
        output("reg", &["query", key, "/v", "AppsUseLightTheme"]).trim_end().ends_with("0x0")
    } else {
        output("gsettings", &["get", "org.gnome.desktop.interface", "color-scheme"])
            .contains("dark")
    }
}

fn fill(area: Area, color: Color) {
    draw::draw_rect_fill(area.x, area.y, area.w, area.h, color);
}

fn rounded(area: Area, color: Color, radius: i32) {
    draw::set_draw_color(color);
    draw::draw_rounded_rectf(area.x, area.y, area.w, area.h, radius);
}

fn baseline(area: &Area, size: i32) -> i32 {
    area.y + (area.h + size * 7 / 10) / 2
}

fn text(what: &str, font: Font, size: i32, color: Color, x: i32, y: i32) {
    draw::set_font(font, size);
    draw::set_draw_color(color);
    draw::draw_text(what, x, y);
}

/// Returns how wide the text is.
fn text_right(what: &str, font: Font, size: i32, color: Color, right: i32, y: i32) -> i32 {
    draw::set_font(font, size);
    let width = draw::width(what) as i32;
    text(what, font, size, color, right - width, y);
    width
}

fn centered(what: &str, font: Font, size: i32, color: Color, area: &Area, y: i32) {
    draw::set_font(font, size);
    let width = draw::width(what) as i32;
    text(what, font, size, color, area.x + (area.w - width) / 2, y);
}

/// Cuts the middle out of text that is too wide, keeping file extensions.
fn fit(what: &str, font: Font, size: i32, width: i32) -> String {
    draw::set_font(font, size);
    if draw::width(what) as i32 <= width {
        return what.to_string();
    }
    let chars: Vec<char> = what.chars().collect();
    let mut keep = chars.len() - 1;
    loop {
        let tail = keep / 3;
        let head = keep - tail;
        let short: String =
            chars[..head].iter().chain(&['…']).chain(&chars[chars.len() - tail..]).collect();
        if keep == 0 || draw::width(&short) as i32 <= width {
            return short;
        }
        keep -= 1;
    }
}

fn wrap(what: &str, font: Font, size: i32, width: i32) -> Vec<String> {
    draw::set_font(font, size);
    let mut lines = vec![String::new()];
    for word in what.split(' ') {
        let last = lines.last_mut().unwrap();
        let longer = if last.is_empty() { word.to_string() } else { format!("{last} {word}") };
        if last.is_empty() || draw::width(&longer) as i32 <= width {
            *last = longer;
        } else {
            lines.push(word.to_string());
        }
    }
    lines.truncate(5);
    lines.iter().map(|line| fit(line, font, size, width)).collect()
}

fn files(count: u64) -> String {
    if count == 1 { "1 file".into() } else { format!("{count} files") }
}

fn post(messages: &Sender<Message>, message: Message) {
    let _ = messages.send(message);
    app::awake();
}

/// Limits how often something happens, so progress doesn't flood the window.
struct Throttle(Option<Instant>);

impl Throttle {
    fn ready(&mut self) -> bool {
        let ready = self.0.is_none_or(|t| t.elapsed() > Duration::from_millis(80));
        if ready {
            self.0 = Some(Instant::now());
        }
        ready
    }
}

/// Sends one job after the other.
fn work(
    jobs: Receiver<Job>,
    config: Config,
    network: Arc<Network>,
    cancel: Arc<AtomicBool>,
    messages: Sender<Message>,
) {
    for job in jobs {
        cancel.store(false, Ordering::Relaxed);
        let mut throttle = Throttle(None);
        let result = send::send(&config, &network, &job.device, &job.paths, &cancel, |p| {
            if throttle.ready() {
                let file = p.file.to_string();
                post(&messages, Message::Sending { file, done: p.done, total: p.total });
            }
        });
        post(&messages, Message::Sent { device: job.device.name, result });
    }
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

fn choose_files() -> Vec<PathBuf> {
    let mut chooser =
        dialog::NativeFileChooser::new(dialog::NativeFileChooserType::BrowseMultiFile);
    chooser.set_title("Choose files to send");
    chooser.show();
    chooser.filenames().into_iter().filter(|p| !p.as_os_str().is_empty()).collect()
}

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

    let network = Arc::new(Network::join());
    let (messages, inbox) = channel();
    let (jobs, queue) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let (config, network) = (config.clone(), network.clone());
        let (cancel, messages) = (cancel.clone(), messages.clone());
        std::thread::spawn(move || work(queue, config, network, cancel, messages));
    }
    let receiving = {
        let messages = messages.clone();
        let throttle = Mutex::new(Throttle(None));
        let handler = move |id, event| {
            if matches!(event, Event::Progress { .. }) && !throttle.lock().unwrap().ready() {
                return;
            }
            post(&messages, Message::Incoming(id, event));
        };
        receive::start(config.clone(), &network, Arc::new(handler))
    };

    let state = Rc::new(RefCell::new(App {
        config,
        network: network.clone(),
        messages,
        jobs,
        cancel,
        theme: Theme::system(),
        devices: Vec::new(),
        online: Vec::new(),
        selected: None,
        first_row: 0,
        hovered: None,
        adding: false,
        dragging: false,
        copied: None,
        waiting: Vec::new(),
        sending: None,
        outcome: None,
        incoming: HashMap::new(),
        notice: receiving.err().map(|e| Notice {
            text: format!("Can't receive: {e}"),
            failed: true,
            action: None,
        }),
    }));
    state.borrow_mut().refresh();

    let mut window = window::Window::default().with_size(WIDTH, HEIGHT).with_label("QuickFS");
    window.set_xclass("quickfs");
    // macOS takes the icon from the app bundle.
    #[cfg(not(target_os = "macos"))]
    window.set_icon(
        fltk::image::PngImage::from_data(include_bytes!("../../assets/icon-64.png")).ok(),
    );
    let mut canvas = frame::Frame::default().with_size(WIDTH, HEIGHT);
    let mut entry = input::Input::default();
    style_entry(&mut entry, &state);
    window.end();
    window.resizable(&canvas);
    window.size_range(260, 360, 0, 0);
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
            state.borrow_mut().receive(message);
            changed = true;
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
    {
        let app = state.borrow();
        entry.set_frame(FrameType::FlatBox);
        entry.set_color(app.theme.surface);
        entry.set_text_color(app.theme.ink);
        entry.set_cursor_color(app.theme.ink);
        entry.set_selection_color(app.theme.progress);
        entry.set_text_font(MONO);
        entry.set_text_size(14);
        entry.hide();
    }
    let muted = state.borrow().theme.muted;
    entry.draw(move |entry| {
        if entry.value().is_empty() {
            let area = Area { x: entry.x(), y: entry.y(), w: entry.w(), h: entry.h() };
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
        } else if let Err(e) = app.add(&entry.value()) {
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
    let point = app::event_coords();
    let row = layout.rows.iter().position(|r| r.holds(point)).map(|n| n + app.first_row);
    match event {
        Ui::Move => {
            let over_drop = layout.drop.holds(point) && app.selected.is_some();
            let clickable =
                row.is_some() || over_drop || layout.header.holds(point) || layout.add.holds(point);
            draw::set_cursor(if clickable { Cursor::Hand } else { Cursor::Default });
            if app.hovered != row {
                app.hovered = row;
                repaint(canvas);
            }
            true
        }
        Ui::Leave => {
            draw::set_cursor(Cursor::Default);
            app.hovered = None;
            repaint(canvas);
            true
        }
        Ui::Push => {
            repaint(canvas);
            if layout.header.holds(point) {
                app::copy(&app.config.id.to_string());
                app.copied = Some(Instant::now());
                let canvas = canvas.clone();
                app::add_timeout3(1.6, move |_| repaint(&canvas));
            } else if let Some(row) = row {
                if point.0 > canvas.w() - MARGIN - 30 {
                    app.remove(row);
                } else {
                    app.select(row);
                }
            } else if layout.add.holds(point) {
                app.adding = true;
                drop(app);
                let area = layout.add;
                entry.resize(area.x + 7, area.y + 4, area.w - 14, area.h - 12);
                entry.set_value("");
                entry.show();
                let _ = entry.take_focus();
            } else if layout.footer.holds(point) {
                match app.notice.take().and_then(|n| n.action) {
                    Some((_, Action::Reveal(path))) => reveal(path),
                    Some((_, Action::Restore(device))) => {
                        if let Err(e) = app.config.save_device(device) {
                            app.warn(e.to_string());
                        }
                        app.refresh();
                    }
                    None => {}
                }
            } else if layout.drop.holds(point) {
                if app.sending.is_some() {
                    if layout.cancel.holds(point) {
                        app.cancel.store(true, Ordering::Relaxed);
                    }
                } else if app.selected.is_some() {
                    // The dialog runs its own event loop, which paints us.
                    drop(app);
                    let paths = choose_files();
                    if !paths.is_empty() {
                        state.borrow_mut().send(paths);
                    }
                    repaint(canvas);
                }
            }
            true
        }
        Ui::MouseWheel => {
            let last = app.devices.len().saturating_sub(layout.rows.len());
            let step = app::event_dy_value().signum() as isize;
            app.first_row = app.first_row.saturating_add_signed(step).min(last);
            repaint(canvas);
            true
        }
        Ui::KeyDown => {
            match app::event_key() {
                Key::Up => app.select_next(-1, layout.rows.len()),
                Key::Down => app.select_next(1, layout.rows.len()),
                Key::Enter if app.selected.is_some() && app.sending.is_none() => {
                    drop(app);
                    let paths = choose_files();
                    if !paths.is_empty() {
                        state.borrow_mut().send(paths);
                    }
                }
                _ => return false,
            }
            repaint(canvas);
            true
        }
        Ui::DndEnter | Ui::DndDrag => {
            app.dragging = true;
            // Dropping straight onto a device works too.
            if let Some(row) = row {
                app.select(row);
            }
            repaint(canvas);
            app.selected.is_some()
        }
        Ui::DndLeave => {
            app.dragging = false;
            repaint(canvas);
            true
        }
        Ui::DndRelease => app.selected.is_some(),
        Ui::Paste => {
            app.dragging = false;
            app.send(send::dropped_paths(&app::event_text()));
            repaint(canvas);
            true
        }
        _ => false,
    }
}
