//! Everything a QuickFS app shows, and what happens when something changes. How
//! it looks is up to the app: there is a window for computers, and an iPhone app.

use crate::client;
use crate::config::{Config, Device, Member, Pending, Role, parse_target};
use crate::discovery::{Network, own_address};
use crate::id::DeviceId;
use crate::letters::LetterId;
use crate::receive::{self, Event, Wants};
use crate::send::{self, Sent, Status};
use crate::server::{View, unregister};
use crate::{Result, human_bytes, printable};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What background threads tell the app.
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

/// How asking a device for permission ended.
pub enum Reply {
    Yes,
    No,
    Cancelled,
    Unreachable,
    Failed(String),
}

struct Job {
    device: Device,
    paths: Vec<PathBuf>,
    cancel: Arc<AtomicBool>,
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
    cancel: Arc<AtomicBool>,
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
    /// Opens a page in the browser.
    Browse(&'static str),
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

pub struct Model {
    pub config: Config,
    pub network: Arc<Network>,
    reachable: HashSet<DeviceId>,
    inbox: Receiver<Message>,
    messages: Outbox,
    jobs: Sender<Job>,
    /// Tells [`watch`] that a device may have come or gone.
    recheck: Arc<AtomicBool>,

    pub rows: Vec<Row>,
    pub selected: Option<DeviceId>,
    /// Who may do what here, for the settings page.
    pub entries: Vec<Entry>,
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
    pub sending: Option<Sending>,
    /// What is sent after that: to which device, and how to call it off.
    waiting: VecDeque<(String, Arc<AtomicBool>)>,
    /// How many of these were called off because the app had to pause.
    interrupted: usize,
    pub outcome: Option<Outcome>,
    pub incoming: HashMap<u64, Incoming>,
    pub notice: Option<Notice>,
}

impl Model {
    /// Joins the network, and starts to receive files and to send them in the
    /// background. `awake` is called from any thread when there is a message.
    pub fn start(config: Config, awake: impl Fn() + Send + Sync + 'static) -> Self {
        let network = Arc::new(Network::join(&config));
        let (sender, inbox) = channel();
        let messages = Outbox { sender, awake: Arc::new(awake) };
        let (jobs, queue) = channel();
        let recheck = Arc::new(AtomicBool::new(false));
        {
            let (config, network, messages) = (config.clone(), network.clone(), messages.clone());
            std::thread::spawn(move || work(queue, config, network, messages));
        }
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
                messages.post(Message::Incoming(transfer, event));
            };
            receive::start(config.clone(), &network, Arc::new(handler))
        };

        let mut model = Self {
            config,
            network,
            reachable: HashSet::new(),
            inbox,
            messages,
            jobs,
            recheck,
            rows: Vec::new(),
            selected: None,
            entries: Vec::new(),
            address: Default::default(),
            server: client::Status::Off,
            view: View::default(),
            pending: Vec::new(),
            nodes: Vec::new(),
            questions: VecDeque::new(),
            asking: None,
            sending: None,
            waiting: VecDeque::new(),
            interrupted: 0,
            outcome: None,
            incoming: HashMap::new(),
            notice: None,
        };
        model.refresh();
        if let Err(e) = receiving {
            model.warn(format!("Can't receive: {e}"));
        }
        model
    }

    /// The next thing to [`Self::receive`], if there is any.
    pub fn next(&self) -> Option<Message> {
        self.inbox.try_recv().ok()
    }

    /// Leaves the network for a while, for systems that stop programs in the
    /// background. Nothing can be sent or received until [`Self::resume`].
    pub fn pause(&mut self) {
        self.interrupted = self.jobs_left();
        self.cancel_sending();
        for (_, cancel) in &self.waiting {
            cancel.store(true, Ordering::Relaxed);
        }
        self.cancel_asking();
        self.network.pause();
    }

    pub fn resume(&mut self) {
        self.network.resume(&self.config);
        self.recheck.store(true, Ordering::Relaxed);
        self.refresh();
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
        changed |= replace(&mut self.rows, rows)
            | replace(&mut self.entries, entries)
            | replace(&mut self.nodes, nodes);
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
            let device = saved.iter().find(|device| device.id == id);
            // It should be called the same everywhere, unless it only has an ID.
            let own = device.map(|device| &device.name).filter(|name| **name != id.to_string());
            let (name, saved) = (own.map_or(name, String::as_str).into(), device.is_some());
            Node { id: Some(id), name, detail, online, kind, nearby, linked, saved }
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

    /// Chooses which saved device to send files to.
    pub fn select(&mut self, id: DeviceId) {
        self.selected = Some(id);
        self.outcome = None;
    }

    pub fn send(&mut self, paths: Vec<PathBuf>) {
        let Some(device) = self.device().cloned() else { return };
        if paths.is_empty() {
            self.fail("Not sent", "Only files and folders can be sent".into());
            return;
        }
        self.outcome = None;
        let cancel = Arc::new(AtomicBool::new(false));
        self.waiting.push_back((device.name.clone(), cancel.clone()));
        if self.sending.is_none() {
            self.next_job();
        }
        let _ = self.jobs.send(Job { device, paths, cancel });
    }

    /// Shows the next waiting job; the worker picks it up by itself.
    fn next_job(&mut self) {
        self.sending = self.waiting.pop_front().map(|(device, cancel)| Sending {
            device,
            file: String::new(),
            done: 0,
            total: 0,
            started: None,
            waiting: false,
            posting: false,
            cancel,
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
                    match channel.ask(&cancel, || messages.post(Message::AskingOwner { name })) {
                        Ok(Some(true)) => Reply::Yes,
                        Ok(Some(false)) => Reply::No,
                        Ok(None) => Reply::Cancelled,
                        Err(e) => Reply::Failed(e.to_string()),
                    }
                }
                Err(_) if cancel.load(Ordering::Relaxed) => Reply::Cancelled,
                Err(_) => Reply::Unreachable,
            };
            messages.post(Message::Answered { device, typed_in, reply });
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

    /// Forgets a saved device.
    pub fn remove(&mut self, id: DeviceId) {
        let saved = self.config.devices().unwrap_or_default();
        let Some(device) = saved.into_iter().find(|device| device.id == id) else { return };
        match self.config.remove_device(id) {
            Ok(()) => {
                self.notice = Some(Notice {
                    text: format!("Removed {}", device.name),
                    failed: false,
                    action: Some(("Undo", Action::Restore(device))),
                });
            }
            Err(e) => self.warn(e.to_string()),
        }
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
    pub fn revoke(&mut self, entry: &Entry) {
        let (result, text) = match entry {
            Entry::Allowed(id, name) => {
                (self.config.disallow(*id), format!("{name} has to ask again"))
            }
            Entry::Member(id, name) => {
                (unregister(&self.config, *id), format!("{name} can't use this server anymore"))
            }
            Entry::Heading(_) | Entry::Empty(_) => return,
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
        self.refresh();
    }

    /// Uses the server at the address that was typed in. None if it's empty.
    pub fn set_server(&mut self, address: &str) -> Result<()> {
        let before = self.config.server.clone();
        self.config.set("server", address.trim())?;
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
            messages.post(Message::TookBack { what, result });
        });
    }

    /// Selects a device from the picture of the network, or adds it.
    pub fn open(&mut self, node: &Node) {
        match node.id {
            Some(id) if node.saved => self.select(id),
            Some(id) => self.ask(Device { id, address: None, name: node.name.clone() }, false),
            None => {}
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

    /// Changes what other devices see this one as.
    pub fn rename(&mut self, name: &str) -> Result<()> {
        let name = printable(name.trim());
        if name.is_empty() {
            return Err("A device needs a name".into());
        }
        self.config.set("name", &name)?;
        self.network.rename(&name)?;
        self.network.server.retry();
        self.refresh();
        Ok(())
    }

    pub fn cancel_sending(&self) {
        if let Some(sending) = &self.sending {
            sending.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn cancel_asking(&self) {
        if let Some(asking) = &self.asking {
            asking.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn toggle_internet(&mut self) {
        self.switch("internet", !self.config.internet);
    }

    pub fn toggle_tray(&mut self) {
        self.switch("tray", !self.config.tray);
    }

    fn switch(&mut self, key: &str, on: bool) {
        if let Err(e) = self.config.set(key, if on { "on" } else { "off" }) {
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
        let interrupted = self.interrupted > 0;
        self.interrupted = self.interrupted.saturating_sub(1);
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
            Err(_) if interrupted => {
                self.fail("Not sent", "QuickFS has to stay open until everything is sent".into());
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

    /// How many times something is still to be sent, including right now.
    pub fn jobs_left(&self) -> usize {
        self.sending.iter().count() + self.waiting.len()
    }

    pub fn busy(&self) -> bool {
        self.sending.is_some() || !self.incoming.is_empty()
    }

    /// "112 MB/s, 3 min left"
    pub fn pace(&self, sending: &Sending) -> String {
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

    /// What is being received, and how much of it is here. Several transfers at
    /// once count as one.
    pub fn receiving(&self) -> Option<(String, f64)> {
        let first = self.incoming.values().next()?;
        let sum = |of: fn(&Incoming) -> u64| -> u64 {
            self.incoming.values().map(of).fold(0, u64::saturating_add)
        };
        let part = sum(|i| i.done) as f64 / sum(|i| i.total).max(1) as f64;
        let line = match self.incoming.len() {
            1 => format!("Receiving from {}", first.from),
            n => format!("Receiving {n} transfers"),
        };
        Some((line, part.min(1.0)))
    }

    /// How things are with this device's own server, for the settings.
    pub fn server_line(&self) -> String {
        match &self.server {
            _ if self.config.server.is_none() => "Not used".into(),
            client::Status::Off => "Off".into(),
            client::Status::Connecting => "Connecting".into(),
            client::Status::Waiting => "Waiting for a yes there".into(),
            client::Status::Refused => "It said no".into(),
            client::Status::Failed(reason) => reason.clone(),
            client::Status::Connected(name) => format!("Connected to {name}"),
        }
    }

    /// How the devices in the picture of the network are connected.
    pub fn network_line(&self) -> String {
        match &self.server {
            _ if self.nodes.len() == 1 => "Add a device, and it shows up here".into(),
            client::Status::Connected(_) => "Connected through your server".into(),
            client::Status::Off if self.config.internet => {
                "Devices talk directly, without a server".into()
            }
            client::Status::Off => "Only devices on this network can be reached".into(),
            client::Status::Waiting => "Someone at the server has to say yes first".into(),
            client::Status::Refused => "The server said no".into(),
            client::Status::Connecting => "Connecting to the server".into(),
            client::Status::Failed(reason) => reason.clone(),
        }
    }
}

fn files(count: u64) -> String {
    if count == 1 { "1 file".into() } else { format!("{count} files") }
}

/// Where background threads leave messages.
#[derive(Clone)]
struct Outbox {
    sender: Sender<Message>,
    awake: Arc<dyn Fn() + Send + Sync>,
}

impl Outbox {
    fn post(&self, message: Message) {
        let _ = self.sender.send(message);
        (self.awake)();
    }
}

/// Limits how often something happens, so progress doesn't flood the app.
#[derive(Default)]
struct Throttle(Option<Instant>);

impl Throttle {
    fn ready(&mut self) -> bool {
        let ready = self.0.is_none_or(|t| t.elapsed() > Duration::from_millis(50));
        if ready {
            self.0 = Some(Instant::now());
        }
        ready
    }
}

/// Keeps checking which saved devices are online somewhere else.
fn watch(config: Config, network: Arc<Network>, recheck: Arc<AtomicBool>, messages: Outbox) {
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
            messages.post(Message::Reachable(reachable));
        }
    }
}

/// Sends one job after the other.
fn work(jobs: Receiver<Job>, config: Config, network: Arc<Network>, messages: Outbox) {
    for job in jobs {
        let mut throttle = Throttle::default();
        let result =
            send::send(&config, &network, &job.device, &job.paths, &job.cancel, |status| {
                match status {
                    Status::Waiting => messages.post(Message::Waiting),
                    Status::Posting => messages.post(Message::Posting),
                    Status::Sending { done, total, file } => {
                        if throttle.ready() {
                            messages.post(Message::Sending { file: file.to_string(), done, total });
                        }
                    }
                }
            });
        messages.post(Message::Sent { device: job.device.name, result });
    }
}
