//! Everything the window knows, and what happens when something changes.

use crate::draw::Theme;
use crate::paint::Hit;
use fltk::app;
use fltk::image::SvgImage;
use quickfs::client;
use quickfs::config::{Config, Device, Member, Pending, Role, parse_target};
use quickfs::discovery::{Network, own_address};
use quickfs::id::DeviceId;
use quickfs::letters::LetterId;
use quickfs::receive::{Event, Wants};
use quickfs::send::{self, Sent, Status};
use quickfs::server::{View, unregister};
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
    /// It's offline, so the server takes the files.
    Posting,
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
    /// Files were taken back from the server.
    TookBack {
        what: String,
        result: Result<()>,
    },
}

#[derive(Clone, Copy, PartialEq)]
pub enum Page {
    Devices,
    Settings,
    Network,
}

/// What the text field is for.
#[derive(Clone, Copy, PartialEq)]
pub enum Field {
    DeviceId,
    Server,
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
    /// It goes to the server, for later.
    pub posting: bool,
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
    pub wants: Wants,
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
    Pending,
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
    /// Through this device's own server.
    Server,
}

#[derive(Clone, PartialEq)]
pub enum Row {
    Saved {
        device: Device,
        label: String,
        reach: Reach,
        /// Files wait for it on the server.
        pending: bool,
    },
    /// Separates saved devices from the ones below it.
    Heading(&'static str),
    /// Found on this network or the server, but not saved yet.
    Found { device: Device, label: String },
}

/// A line in the list at the end of the settings.
#[derive(Clone, PartialEq)]
pub enum Entry {
    Heading(&'static str),
    Empty(&'static str),
    /// May send files here.
    Allowed(DeviceId, String),
    /// May use this device as its server.
    Member(DeviceId, String),
}

/// A device in the picture of the network.
#[derive(Clone, PartialEq)]
pub struct Node {
    /// Unknown until the server was reached once.
    pub id: Option<DeviceId>,
    pub name: String,
    pub detail: String,
    pub online: bool,
    pub kind: NodeKind,
    /// On the same network as this device, so they talk directly.
    pub nearby: bool,
    /// Has a line to the middle.
    pub linked: bool,
    pub saved: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub enum NodeKind {
    Me,
    Server,
    Other,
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
    pub graph: RefCell<Option<SvgImage>>,

    pub rows: Vec<Row>,
    pub selected: Option<DeviceId>,
    pub first_row: usize,
    /// Row under the pointer.
    pub hovered: Option<usize>,
    /// The text field is open.
    pub editing: Option<Field>,
    pub dragging: bool,
    /// What was copied, and when.
    pub copied: Option<(Hit, Instant)>,

    pub page: Page,
    /// Who may do what here, for the settings page.
    pub entries: Vec<Entry>,
    pub first_entry: usize,
    /// What others enter to use this device as their server, and whether that
    /// works from anywhere.
    pub address: (String, bool),

    /// How things are with the server, and what it told.
    pub server: client::Status,
    view: View,
    /// Files left on the server.
    pub pending: Vec<Pending>,
    /// The picture of the network, starting with the middle.
    pub nodes: Vec<Node>,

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
            graph: RefCell::new(crate::draw::graph(theme.muted, 18)),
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
            editing: None,
            dragging: false,
            copied: None,
            page: Page::Devices,
            entries: Vec::new(),
            first_entry: 0,
            address: Default::default(),
            server: client::Status::Off,
            view: View::default(),
            pending: Vec::new(),
            nodes: Vec::new(),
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

    pub fn found_any(&self) -> bool {
        self.rows.iter().any(|row| matches!(row, Row::Found { .. }))
    }

    /// What waits on the server for the selected device.
    pub fn pending_here(&self) -> impl Iterator<Item = &Pending> {
        self.pending.iter().filter(|pending| Some(pending.to) == self.selected)
    }

    /// Picks up changes made elsewhere: on the network or the command line.
    pub fn refresh(&mut self) -> bool {
        fn replace<T: PartialEq>(old: &mut T, new: T) -> bool {
            let changed = *old != new;
            *old = new;
            changed
        }
        let latest = self.config.latest();
        let mut changed = replace(&mut self.config.downloads, latest.downloads)
            | replace(&mut self.config.internet, latest.internet)
            | replace(&mut self.config.role, latest.role)
            | replace(&mut self.config.server, latest.server);
        self.network.follow(&self.config);
        changed |= replace(&mut self.server, self.network.server.status())
            | replace(&mut self.view, self.network.server.view())
            | replace(&mut self.pending, self.config.pending().unwrap_or_default());
        if self.config.role == Role::Server {
            changed |= replace(&mut self.address, own_address(&self.config));
        }

        let (rows, entries, nodes) = (self.list_devices(), self.list_entries(), self.list_nodes());
        if rows.len() != self.rows.len() {
            self.hovered = None;
        }
        changed |= replace(&mut self.rows, rows)
            | replace(&mut self.entries, entries)
            | replace(&mut self.nodes, nodes);
        self.first_row = self.first_row.min(self.rows.len().saturating_sub(1));
        self.first_entry = self.first_entry.min(self.entries.len().saturating_sub(1));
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
            } else if self.view.members.iter().any(|m| m.id == id && m.online) {
                Reach::Server
            } else if self.network.internet.is_on() && self.reachable.contains(&id) {
                Reach::Internet
            } else {
                Reach::Offline
            }
        };
        let new = |id| id != self.config.id && !saved.iter().any(|device| device.id == id);
        let device = |id, name: &str| Device { id, address: None, name: name.to_string() };
        let nearby: Vec<_> = peers
            .iter()
            .filter(|peer| new(peer.id))
            .map(|peer| device(peer.id, &peer.name))
            .collect();
        let elsewhere = |id| new(id) && !peers.iter().any(|peer| peer.id == id);
        let mut registered: Vec<_> = self
            .view
            .members
            .iter()
            .filter(|member| member.online && elsewhere(member.id))
            .map(|member| device(member.id, &member.name))
            .collect();

        // Two devices may go by the same name. Then their ID tells them apart.
        let names: Vec<_> =
            saved.iter().chain(&nearby).chain(&registered).map(|d| d.name.clone()).collect();
        let label = |device: &Device| {
            let shared = names.iter().filter(|name| **name == device.name).count() > 1;
            match shared {
                true => format!("{} ({})", device.name, &device.id.to_string()[..4]),
                false => device.name.clone(),
            }
        };

        let mut rows: Vec<_> = saved
            .iter()
            .map(|device| Row::Saved {
                label: label(device),
                reach: reach(device.id),
                pending: self.pending.iter().any(|pending| pending.to == device.id),
                device: device.clone(),
            })
            .collect();
        // Other devices are more interesting than the server itself.
        registered.sort_by_key(|device| self.view.members[0].id == device.id);

        for (heading, found) in [("On this network", nearby), ("On your server", registered)] {
            if !found.is_empty() {
                rows.push(Row::Heading(heading));
            }
            rows.extend(
                found.into_iter().map(|device| Row::Found { label: label(&device), device }),
            );
        }
        rows
    }

    fn list_entries(&self) -> Vec<Entry> {
        let mut entries = vec![Entry::Heading("Can send files here")];
        let allowed = self.config.allowed().unwrap_or_default();
        if allowed.is_empty() {
            entries.push(Entry::Empty("Nobody yet. New devices ask you first."));
        }
        entries.extend(allowed.into_iter().map(|(id, name)| Entry::Allowed(id, name)));
        if self.config.role == Role::Server {
            entries.push(Entry::Heading("Can use this server"));
            let members = self.config.members().unwrap_or_default();
            if members.is_empty() {
                entries.push(Entry::Empty("Nobody yet. They ask you first."));
            }
            let entry = |Member { id, name, .. }| Entry::Member(id, name);
            entries.extend(members.into_iter().map(entry));
        }
        entries
    }

    /// The server in the middle with everything registered there around it, or
    /// this device and the ones it knows.
    fn list_nodes(&self) -> Vec<Node> {
        let saved = self.config.devices().unwrap_or_default();
        let peers = self.network.peers();
        let connected = matches!(self.server, client::Status::Connected(_));
        let me = Node {
            id: Some(self.config.id),
            name: self.config.name.clone(),
            detail: "this device".into(),
            online: true,
            kind: NodeKind::Me,
            nearby: false,
            linked: connected,
            saved: false,
        };
        let other = |id: DeviceId, name: &str, linked: bool, online: bool| {
            let nearby = peers.iter().any(|peer| peer.id == id);
            let internet = self.network.internet.is_on() && self.reachable.contains(&id);
            let waiting = self.pending.iter().filter(|pending| pending.to == id).count();
            let detail = match (waiting, nearby, online, internet) {
                (1.., ..) => format!("{waiting} pending…"),
                (0, true, ..) => "same network".into(),
                (0, _, true, _) => "online".into(),
                (0, _, _, true) => "internet".into(),
                _ => "offline".into(),
            };
            let online = nearby || online || internet;
            let kind = NodeKind::Other;
            let saved = saved.iter().any(|device| device.id == id);
            Node { id: Some(id), name: name.into(), detail, online, kind, nearby, linked, saved }
        };

        if !self.network.server.is_on() {
            let devices = saved.iter().map(|device| other(device.id, &device.name, true, false));
            return std::iter::once(me).chain(devices).collect();
        }
        let mine = self.config.role == Role::Server;
        let middle = if mine {
            Node { detail: "this device, the server".into(), kind: NodeKind::Server, ..me.clone() }
        } else {
            let address = self.config.server.as_ref();
            let id = address.and_then(|server| server.id);
            Node {
                id,
                name: match &self.server {
                    client::Status::Connected(name) => name.clone(),
                    _ => address.map(|server| server.address.clone()).unwrap_or_default(),
                },
                detail: if connected { "server" } else { "server, not connected" }.into(),
                online: connected,
                kind: NodeKind::Server,
                nearby: id.is_some_and(|id| peers.iter().any(|peer| peer.id == id)),
                linked: false,
                saved: id.is_some_and(|id| saved.iter().any(|device| device.id == id)),
            }
        };
        let mut nodes = vec![middle];
        if !mine {
            nodes.push(me);
        }
        let members = self.view.members.iter().map(|m| other(m.id, &m.name, true, m.online));
        let known = saved.iter().map(|device| other(device.id, &device.name, false, false));
        for node in members.chain(known) {
            if !nodes.iter().any(|existing| existing.id == node.id) {
                nodes.push(node);
            }
        }
        if nodes.len() > 8 {
            // There may not be room for all of them.
            nodes[1..].sort_by_key(|node| !node.online);
        }
        nodes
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
            posting: false,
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
        self.editing = None;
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

    /// Answers the question on screen, and the same one from the same device.
    pub fn answer(&mut self, yes: bool) {
        let Some(question) = self.questions.front() else { return };
        let (id, wants) = (question.id, question.wants);
        if yes {
            let what = match wants {
                Wants::Send => "can now send you files",
                Wants::Server => "can now use this server",
            };
            let text = format!("{} {what}", question.name);
            self.say(text);
        }
        self.questions.retain(|question| {
            let same = question.id == id && question.wants == wants;
            if same {
                let _ = question.answer.send(yes);
            }
            !same
        });
    }

    /// Takes back a permission.
    pub fn remove_entry(&mut self, index: usize) {
        let (result, text) = match self.entries.get(index) {
            Some(Entry::Allowed(id, name)) => {
                (self.config.disallow(*id), format!("{name} has to ask again"))
            }
            Some(Entry::Member(id, name)) => {
                (unregister(&self.config, *id), format!("{name} can't use this server anymore"))
            }
            _ => return,
        };
        match result {
            Ok(()) => self.say(text),
            Err(e) => self.warn(e.to_string()),
        }
        self.refresh();
    }

    pub fn set_role(&mut self, role: Role) {
        let role = if role == Role::Server { "server" } else { "client" };
        if let Err(e) = self.config.set("role", role) {
            self.warn(e.to_string());
        }
        self.first_entry = 0;
        self.refresh();
    }

    /// Uses the server at the address that was typed in. None if it's empty.
    pub fn set_server(&mut self, address: &str) -> Result<()> {
        let before = self.config.server.clone();
        self.config.set("server", address.trim())?;
        self.editing = None;
        self.notice = None;
        if before.is_some() && before == self.config.server {
            self.network.server.retry();
        }
        self.refresh();
        Ok(())
    }

    /// Takes files back that are still waiting on the server.
    pub fn take_back(&mut self, letter: LetterId) {
        let Some(pending) = self.pending.iter().find(|p| p.letter == letter) else { return };
        let (what, network) = (pending.what.clone(), self.network.clone());
        let messages = self.messages.clone();
        std::thread::spawn(move || {
            let result = network.server.forget(letter);
            post(&messages, Message::TookBack { what, result });
        });
    }

    /// Goes to a device in the picture of the network, or adds it.
    pub fn open_node(&mut self, index: usize) {
        let Some(node) = self.nodes.get(index).cloned() else { return };
        let Some(id) = node.id else { return };
        self.page = Page::Devices;
        if !node.saved {
            return self.ask(Device { id, address: None, name: node.name }, false);
        }
        let saved = |row: &Row| matches!(row, Row::Saved { device, .. } if device.id == id);
        if let Some(row) = self.rows.iter().position(saved) {
            self.select(row);
            self.first_row = self.first_row.min(row);
        }
    }

    fn name_of(&self, id: DeviceId) -> String {
        let saved = self.config.devices().unwrap_or_default();
        let saved = saved.into_iter().find(|device| device.id == id).map(|device| device.name);
        let seen = || self.view.members.iter().find(|m| m.id == id).map(|m| m.name.clone());
        saved.or_else(seen).unwrap_or_else(|| id.to_string())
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
            Message::Posting => {
                if let Some(sending) = &mut self.sending {
                    sending.posting = true;
                }
            }
            Message::TookBack { what, result } => {
                match result {
                    Ok(()) => self.say(format!("Took back {what}")),
                    Err(e) => self.warn(format!("Can't take it back: {e}")),
                }
                self.outcome = None;
                self.refresh();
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
                self.outcome = Some(if sent.pending && kind == OutcomeKind::Sent {
                    Outcome {
                        title: "Pending…".into(),
                        detail: format!(
                            "{device} is offline. Your server keeps it until that changes."
                        ),
                        kind: OutcomeKind::Pending,
                    }
                } else {
                    let did = if sent.pending { "Pending for" } else { "Sent to" };
                    Outcome { title: format!("{did} {device}"), detail, kind }
                });
                self.refresh();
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
            Event::Asked { id, name, wants, answer } => {
                self.questions.push_back(Question { transfer, id, name, wants, answer });
                self.page = Page::Devices;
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
            Event::Settled { pending, delivered } => {
                let name = self.name_of(pending.to);
                let what = &pending.what;
                match delivered {
                    true => self.say(format!("{name} received {what}")),
                    false => self.warn(format!("{name} refused {what}")),
                }
                // It says "Pending…".
                self.outcome.take_if(|outcome| outcome.kind == OutcomeKind::Pending);
                self.refresh();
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
        // A server tells who is online by itself.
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
                    Status::Posting => post(&messages, Message::Posting),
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
