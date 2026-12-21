//! Everything the window knows, and what happens when something changes.

use crate::draw::Theme;
use fltk::app;
use fltk::image::SvgImage;
use quickfs::config::{Config, Device, parse_target};
use quickfs::discovery::Network;
use quickfs::id::DeviceId;
use quickfs::receive::Event;
use quickfs::send::{self, Sent, Status};
use quickfs::{Result, human_bytes};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

/// What background threads tell the window.
pub enum Message {
    /// The device being sent to asks its owner first.
    Waiting,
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
    /// The device being added was reached, and asks its owner.
    AskingOwner {
        name: String,
    },
    Answered {
        device: Device,
        typed_in: bool,
        reply: Reply,
    },
    /// Saved devices that are elsewhere, but online.
    Reachable(HashSet<DeviceId>),
}

/// How asking a device for permission ended.
pub enum Reply {
    Yes,
    No,
    Cancelled,
    Unreachable,
    Failed(String),
}

pub struct Job {
    device: Device,
    paths: Vec<PathBuf>,
}

pub struct Sending {
    pub device: String,
    pub file: String,
    pub done: u64,
    pub total: u64,
    /// For the speed: when data first moved.
    pub started: Option<Instant>,
    /// Someone at the other device has to allow it first.
    pub waiting: bool,
}

/// A device this one is asking for permission.
pub struct Asking {
    pub name: String,
    /// It was reached and is showing the question.
    pub shown: bool,
    pub cancel: Arc<AtomicBool>,
}

/// A device that asks for permission here.
pub struct Question {
    transfer: u64,
    pub id: DeviceId,
    pub name: String,
    answer: Sender<bool>,
}

/// How the last thing ended, shown in the drop area until the next one.
pub struct Outcome {
    pub title: String,
    pub detail: String,
    pub kind: OutcomeKind,
}

#[derive(Clone, Copy, PartialEq)]
pub enum OutcomeKind {
    Sent,
    Cancelled,
    Failed,
}

#[derive(Clone)]
pub enum Action {
    Reveal(PathBuf),
    Restore(Device),
}

pub struct Notice {
    pub text: String,
    pub failed: bool,
    pub action: Option<(&'static str, Action)>,
}

/// How a saved device can be reached.
#[derive(Clone, Copy, PartialEq)]
pub enum Reach {
    Offline,
    Nearby,
    Internet,
}

#[derive(Clone, PartialEq)]
pub enum Row {
    Saved {
        device: Device,
        label: String,
        reach: Reach,
    },
    /// Separates saved devices from the ones below it.
    Heading,
    /// Found on this network, but not saved yet.
    Nearby {
        device: Device,
        label: String,
    },
}

pub struct Incoming {
    pub from: String,
    pub done: u64,
    pub total: u64,
}

pub struct App {
    pub config: Config,
    network: Arc<Network>,
    reachable: HashSet<DeviceId>,
    messages: Sender<Message>,
    jobs: Sender<Job>,
    pub cancel: Arc<AtomicBool>,
    /// Tells [`watch`] that a device may have come or gone.
    recheck: Arc<AtomicBool>,
    pub theme: Theme,
    pub gear: RefCell<Option<SvgImage>>,

    pub rows: Vec<Row>,
    pub selected: Option<DeviceId>,
    pub first_row: usize,
    /// Row under the pointer.
    pub hovered: Option<usize>,
    /// The text field for an ID is open.
    pub adding: bool,
    pub dragging: bool,
    pub copied: Option<Instant>,

    pub settings_open: bool,
    /// Devices that may send files here, for the settings page.
    pub allowed: Vec<(DeviceId, String)>,
    pub first_allowed: usize,

    pub questions: VecDeque<Question>,
    pub asking: Option<Asking>,
    pub waiting: VecDeque<String>,
    pub sending: Option<Sending>,
    pub outcome: Option<Outcome>,
    pub incoming: HashMap<u64, Incoming>,
    pub notice: Option<Notice>,
}

impl App {
    pub fn new(
        config: Config,
        network: Arc<Network>,
        messages: Sender<Message>,
        jobs: Sender<Job>,
        cancel: Arc<AtomicBool>,
        recheck: Arc<AtomicBool>,
    ) -> Self {
        let theme = Theme::system();
        let mut app = Self {
            gear: RefCell::new(crate::draw::gear(theme.muted, 18)),
            config,
            network,
            reachable: HashSet::new(),
            messages,
            jobs,
            cancel,
            recheck,
            theme,
            rows: Vec::new(),
            selected: None,
            first_row: 0,
            hovered: None,
            adding: false,
            dragging: false,
            copied: None,
            settings_open: false,
            allowed: Vec::new(),
            first_allowed: 0,
            questions: VecDeque::new(),
            asking: None,
            waiting: VecDeque::new(),
            sending: None,
            outcome: None,
            incoming: HashMap::new(),
            notice: None,
        };
        app.refresh();
        app
    }

    /// The saved device files are sent to.
    pub fn device(&self) -> Option<&Device> {
        self.rows.iter().find_map(|row| match row {
            Row::Saved { device, .. } if Some(device.id) == self.selected => Some(device),
            _ => None,
        })
    }

    pub fn has_nearby(&self) -> bool {
        self.rows.contains(&Row::Heading)
    }

    /// Picks up changes made elsewhere: on the network or the command line.
    pub fn refresh(&mut self) -> bool {
        let rows = self.list_devices();
        let allowed = self.config.allowed().unwrap_or_default();
        let latest = self.config.latest();
        let changed = rows != self.rows
            || allowed != self.allowed
            || latest.downloads != self.config.downloads
            || latest.internet != self.config.internet;
        if rows.len() != self.rows.len() {
            self.hovered = None;
        }
        self.rows = rows;
        self.allowed = allowed;
        self.config.downloads = latest.downloads;
        self.config.internet = latest.internet;
        self.network.internet.switch(latest.internet);
        self.first_row = self.first_row.min(self.rows.len().saturating_sub(1));
        self.first_allowed = self.first_allowed.min(self.allowed.len().saturating_sub(1));
        if self.device().is_none() {
            self.selected = match self.rows.first() {
                Some(Row::Saved { device, .. }) => Some(device.id),
                _ => None,
            };
        }
        changed
    }

    fn list_devices(&self) -> Vec<Row> {
        let saved = self.config.devices().unwrap_or_default();
        let peers = self.network.peers();
        let reach = |id| {
            if peers.iter().any(|peer| peer.id == id) {
                Reach::Nearby
            } else if self.config.internet && self.reachable.contains(&id) {
                Reach::Internet
            } else {
                Reach::Offline
            }
        };
        let nearby: Vec<_> = peers
            .iter()
            .filter(|peer| peer.id != self.config.id && !saved.iter().any(|d| d.id == peer.id))
            .collect();

        // Two devices may go by the same name. Then their ID tells them apart.
        let names: Vec<_> =
            saved.iter().map(|d| &d.name).chain(nearby.iter().map(|p| &p.name)).cloned().collect();
        let label = |name: &String, id: DeviceId| {
            let shared = names.iter().filter(|other| *other == name).count() > 1;
            if shared { format!("{name} ({})", &id.to_string()[..4]) } else { name.clone() }
        };

        let mut rows: Vec<_> = saved
            .iter()
            .map(|device| Row::Saved {
                label: label(&device.name, device.id),
                reach: reach(device.id),
                device: device.clone(),
            })
            .collect();
        if !nearby.is_empty() {
            rows.push(Row::Heading);
        }
        rows.extend(nearby.iter().map(|peer| Row::Nearby {
            label: label(&peer.name, peer.id),
            device: Device { id: peer.id, address: None, name: peer.name.clone() },
        }));
        rows
    }

    /// Selects a saved device.
    pub fn select(&mut self, row: usize) {
        if let Some(Row::Saved { device, .. }) = self.rows.get(row) {
            self.selected = Some(device.id);
            self.outcome = None;
        }
    }

    /// Moves the selection, scrolling if needed. `visible` rows fit at once.
    pub fn select_next(&mut self, step: isize, visible: usize) {
        let saved = self.rows.iter().filter(|row| matches!(row, Row::Saved { .. })).count();
        let current = self.rows.iter().position(
            |row| matches!(row, Row::Saved { device, .. } if Some(device.id) == self.selected),
        );
        let next = current.unwrap_or(0).saturating_add_signed(step);
        let next = next.min(saved.saturating_sub(1));
        self.select(next);
        self.first_row = self.first_row.clamp((next + 1).saturating_sub(visible), next);
    }

    pub fn send(&mut self, paths: Vec<PathBuf>) {
        let Some(device) = self.device().cloned() else { return };
        if paths.is_empty() {
            self.fail("Not sent", "Only files and folders can be sent".into());
            return;
        }
        self.outcome = None;
        self.waiting.push_back(device.name.clone());
        if self.sending.is_none() {
            self.next_job();
        }
        let _ = self.jobs.send(Job { device, paths });
    }

    /// Shows the next waiting job; the worker picks it up by itself.
    fn next_job(&mut self) {
        self.sending = self.waiting.pop_front().map(|device| Sending {
            device,
            file: String::new(),
            done: 0,
            total: 0,
            started: None,
            waiting: false,
        });
    }

    fn fail(&mut self, title: &str, detail: String) {
        self.outcome = Some(Outcome { title: title.into(), detail, kind: OutcomeKind::Failed });
    }

    pub fn say(&mut self, text: String) {
        self.notice = Some(Notice { text, failed: false, action: None });
    }

    pub fn warn(&mut self, text: String) {
        self.notice = Some(Notice { text, failed: true, action: None });
    }

    /// Adds the device whose ID was typed in.
    pub fn add_typed(&mut self, text: &str) -> Result<()> {
        let (id, address) = parse_target(text)?;
        if id == self.config.id {
            return Err("That is this device's own ID".into());
        }
        self.adding = false;
        self.ask(Device { id, address, name: id.to_string() }, true);
        Ok(())
    }

    /// Asks a device for permission to send files to it. It's saved once
    /// someone there says yes.
    pub fn ask(&mut self, device: Device, typed_in: bool) {
        if self.asking.is_some() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let name = device.name.clone();
        self.asking = Some(Asking { name, shown: false, cancel: cancel.clone() });
        self.outcome = None;
        self.notice = None;

        let (config, network, messages) =
            (self.config.clone(), self.network.clone(), self.messages.clone());
        std::thread::spawn(move || {
            let mut device = device;
            let reply = match send::connect(&config, &network, &device, &cancel) {
                Ok(mut channel) => {
                    if !channel.peer_name.is_empty() {
                        device.name = channel.peer_name.clone();
                    }
                    let name = device.name.clone();
                    match channel.ask(&cancel, || post(&messages, Message::AskingOwner { name })) {
                        Ok(Some(true)) => Reply::Yes,
                        Ok(Some(false)) => Reply::No,
                        Ok(None) => Reply::Cancelled,
                        Err(e) => Reply::Failed(e.to_string()),
                    }
                }
                Err(_) if cancel.load(Ordering::Relaxed) => Reply::Cancelled,
                Err(_) => Reply::Unreachable,
            };
            post(&messages, Message::Answered { device, typed_in, reply });
        });
    }

    fn answered(&mut self, device: Device, typed_in: bool, reply: Reply) {
        self.asking = None;
        let name = device.name.clone();
        let save = match reply {
            Reply::Yes => {
                self.reachable.insert(device.id);
                self.say(format!("Added {name}"));
                true
            }
            Reply::No => {
                self.fail(
                    &format!("{name} said no"),
                    "It won't take files from this device".into(),
                );
                false
            }
            // Worth keeping: it may just be switched off, and will be asked
            // when the first file is sent.
            Reply::Unreachable if typed_in => {
                self.warn("Added, but it's offline or the ID is wrong".into());
                true
            }
            Reply::Unreachable => {
                self.fail(&format!("Can't reach {name}"), "Is QuickFS still open there?".into());
                false
            }
            Reply::Failed(reason) => {
                self.fail("Not added", reason);
                false
            }
            Reply::Cancelled => false,
        };
        if save {
            let id = device.id;
            match self.config.save_device(device) {
                Ok(()) => {
                    self.refresh();
                    self.selected = Some(id);
                }
                Err(e) => self.warn(e.to_string()),
            }
        }
    }

    pub fn remove(&mut self, row: usize) {
        let Some(Row::Saved { device, .. }) = self.rows.get(row).cloned() else { return };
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

    pub fn restore(&mut self, device: Device) {
        if let Err(e) = self.config.save_device(device) {
            self.warn(e.to_string());
        }
        self.refresh();
    }

    /// Answers the question on screen, and others from the same device.
    pub fn answer(&mut self, yes: bool) {
        let Some(question) = self.questions.front() else { return };
        let id = question.id;
        if yes {
            let text = format!("{} can now send you files", question.name);
            self.say(text);
        }
        self.questions.retain(|question| {
            if question.id == id {
                let _ = question.answer.send(yes);
            }
            question.id != id
        });
    }

    /// Takes back the permission to send files here.
    pub fn disallow(&mut self, index: usize) {
        let Some((id, name)) = self.allowed.get(index).cloned() else { return };
        match self.config.disallow(id) {
            Ok(()) => self.say(format!("{name} has to ask again")),
            Err(e) => self.warn(e.to_string()),
        }
        self.refresh();
    }

    pub fn set_folder(&mut self, folder: &Path) {
        let result = match folder.to_str() {
            Some(folder) => self.config.set("folder", folder),
            None => Err("That folder's name can't be saved".into()),
        };
        match result {
            Ok(()) => self.say("Folder changed".into()),
            Err(e) => self.warn(e.to_string()),
        }
    }

    pub fn toggle_internet(&mut self) {
        let on = !self.config.internet;
        if let Err(e) = self.config.set("internet", if on { "on" } else { "off" }) {
            self.warn(e.to_string());
        }
        self.refresh();
    }

    pub fn receive(&mut self, message: Message) {
        match message {
            Message::Waiting => {
                if let Some(sending) = &mut self.sending {
                    sending.waiting = true;
                }
            }
            Message::Sending { file, done, total } => {
                if let Some(sending) = &mut self.sending {
                    sending.waiting = false;
                    sending.started.get_or_insert_with(Instant::now);
                    sending.file = file;
                    sending.done = done;
                    sending.total = total;
                }
            }
            Message::Sent { device, result } => self.sent(device, result),
            Message::AskingOwner { name } => {
                if let Some(asking) = &mut self.asking {
                    asking.name = name;
                    asking.shown = true;
                }
            }
            Message::Answered { device, typed_in, reply } => self.answered(device, typed_in, reply),
            Message::Reachable(devices) => {
                self.reachable = devices;
                self.refresh();
            }
            Message::Incoming(transfer, event) => self.incoming(transfer, event),
        }
    }

    fn sent(&mut self, device: String, result: Result<Sent>) {
        match result {
            Ok(sent) => {
                let mut detail = format!("{}, {}", files(sent.files), human_bytes(sent.bytes));
                let kind = if sent.skipped.is_empty() {
                    OutcomeKind::Sent
                } else {
                    let skipped = files(sent.skipped.len() as u64);
                    detail += &format!(". {skipped} couldn't be read");
                    OutcomeKind::Failed
                };
                self.outcome = Some(Outcome { title: format!("Sent to {device}"), detail, kind });
            }
            Err(e) if e.to_string() == send::CANCELLED => {
                self.outcome = Some(Outcome {
                    title: send::CANCELLED.into(),
                    detail: "Drop files to send something else".into(),
                    kind: OutcomeKind::Cancelled,
                });
            }
            Err(e) => {
                self.fail("Not sent", e.to_string());
                self.recheck.store(true, Ordering::Relaxed);
            }
        }
        self.next_job();
    }

    fn incoming(&mut self, transfer: u64, event: Event) {
        match event {
            Event::Asked { id, name, answer } => {
                self.questions.push_back(Question { transfer, id, name, answer });
                self.settings_open = false;
            }
            Event::Withdrawn => self.questions.retain(|q| q.transfer != transfer),
            Event::Started { from, total, .. } => {
                self.incoming.insert(transfer, Incoming { from, done: 0, total });
            }
            Event::Progress { done } => {
                if let Some(incoming) = self.incoming.get_mut(&transfer) {
                    incoming.done = done;
                }
            }
            Event::Finished { saved, .. } => {
                let from = self.incoming.remove(&transfer).map(|i| i.from).unwrap_or_default();
                let what = match saved.as_slice() {
                    [one] => one.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                    many => format!("{} items", many.len()),
                };
                let action = saved.last().map(|path| ("Show", Action::Reveal(path.clone())));
                let text = format!("{what} from {from}");
                self.notice = Some(Notice { text, failed: false, action });
            }
            Event::Failed { reason } => {
                let from = self.incoming.remove(&transfer).map(|i| i.from).unwrap_or_default();
                self.warn(format!("From {from}: {reason}"));
            }
        }
    }

    pub fn busy(&self) -> bool {
        self.sending.is_some() || !self.incoming.is_empty()
    }
}

fn files(count: u64) -> String {
    if count == 1 { "1 file".into() } else { format!("{count} files") }
}

pub fn post(messages: &Sender<Message>, message: Message) {
    let _ = messages.send(message);
    app::awake();
}

/// Limits how often something happens, so progress doesn't flood the window.
#[derive(Default)]
pub struct Throttle(Option<Instant>);

impl Throttle {
    pub fn ready(&mut self) -> bool {
        let ready = self.0.is_none_or(|t| t.elapsed() > Duration::from_millis(50));
        if ready {
            self.0 = Some(Instant::now());
        }
        ready
    }
}

/// Keeps checking which saved devices are online somewhere else.
pub fn watch(
    config: Config,
    network: Arc<Network>,
    recheck: Arc<AtomicBool>,
    messages: Sender<Message>,
) {
    const INTERVAL: Duration = Duration::from_secs(60);
    let mut last: Option<(Vec<DeviceId>, Instant)> = None;
    loop {
        // Gives devices on this network the time to show up first.
        std::thread::sleep(Duration::from_secs(2));
        let mut away: Vec<_> =
            config.devices().unwrap_or_default().into_iter().map(|device| device.id).collect();
        away.retain(|id| network.internet.is_on() && network.addresses(*id).is_empty());
        if recheck.swap(false, Ordering::Relaxed)
            || last.as_ref().is_none_or(|(ids, at)| *ids != away || at.elapsed() > INTERVAL)
        {
            let reachable = network.internet.reachable(away.iter().copied());
            last = Some((away, Instant::now()));
            post(&messages, Message::Reachable(reachable));
        }
    }
}

/// Sends one job after the other.
pub fn work(
    jobs: Receiver<Job>,
    config: Config,
    network: Arc<Network>,
    cancel: Arc<AtomicBool>,
    messages: Sender<Message>,
) {
    for job in jobs {
        cancel.store(false, Ordering::Relaxed);
        let mut throttle = Throttle::default();
        let result =
            send::send(
                &config,
                &network,
                &job.device,
                &job.paths,
                &cancel,
                |status| match status {
                    Status::Waiting => post(&messages, Message::Waiting),
                    Status::Sending { done, total, file } => {
                        if throttle.ready() {
                            post(
                                &messages,
                                Message::Sending { file: file.to_string(), done, total },
                            );
                        }
                    }
                },
            );
        post(&messages, Message::Sent { device: job.device.name, result });
    }
}
