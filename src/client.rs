//! Using another device as a server: staying in touch with it, being connected
//! to other devices through it, and leaving files with it.

use crate::config::{Config, Pending, Role, ServerAddress};
use crate::id::DeviceId;
use crate::letters::{LetterId, State as Letter};
use crate::server::View;
use crate::wire::{Channel, Kind, Link};
use crate::{Result, printable, send};
use std::collections::HashMap;
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LONGEST_PAUSE: Duration = Duration::from_secs(30);
/// When to try a letter again that couldn't be taken, or that nobody answered.
const LETTER_PAUSE: Duration = Duration::from_secs(300);

/// How things are between this device and its server.
#[derive(Clone, PartialEq, Debug)]
pub enum Status {
    /// There is no server, or this program doesn't stay in touch with it.
    Off,
    Connecting,
    /// Someone at the server is asked whether to let this device in.
    Waiting,
    Refused,
    Failed(String),
    /// With the server of this name.
    Connected(String),
}

/// What to do with things that arrive through the server.
pub(crate) struct Listener {
    /// Another device wants to talk.
    pub on_link: Box<dyn Fn(Link) + Send + Sync>,
    /// Someone left files. Returns once that is dealt with.
    pub on_letter: Box<dyn Fn(Channel) + Send + Sync>,
    /// Files left for another device were taken, or refused.
    pub on_settled: Box<dyn Fn(Pending, bool) + Send + Sync>,
}

#[derive(Clone)]
pub struct Client {
    config: Arc<Config>,
    state: Arc<Mutex<State>>,
}

struct State {
    server: Option<ServerAddress>,
    listener: Option<Arc<Listener>>,
    status: Status,
    view: View,
    /// Counts changes of the server. Threads that belong to an old one stop.
    generation: u64,
    /// Doesn't stay in touch for now.
    paused: bool,
    connection: Option<TcpStream>,
    collecting: bool,
    /// Letters that were dealt with, one way or another.
    seen: HashMap<LetterId, Instant>,
}

impl Client {
    pub(crate) fn new(config: Config) -> Self {
        let state = State {
            server: None,
            listener: None,
            status: Status::Off,
            view: View::default(),
            generation: 0,
            paused: false,
            connection: None,
            collecting: false,
            seen: HashMap::new(),
        };
        let client = Self { config: Arc::new(config), state: Arc::new(Mutex::new(state)) };
        client.follow(&client.config);
        client
    }

    /// The server `config` says to use. A server uses itself.
    fn server_of(config: &Config) -> Option<ServerAddress> {
        match config.role {
            Role::Server => Some(ServerAddress {
                id: Some(config.id),
                address: format!("127.0.0.1:{}", config.port),
            }),
            Role::Client if config.internet => config.server.clone(),
            Role::Client => None,
        }
    }

    /// Switches to another server if the settings changed.
    pub(crate) fn follow(&self, config: &Config) {
        let server = Self::server_of(config);
        let mut state = self.state();
        if state.server != server {
            state.server = server;
            self.restart(state);
        }
    }

    /// Stays in touch with the server from now on.
    pub(crate) fn listen(&self, listener: Listener) {
        let mut state = self.state();
        state.listener = Some(Arc::new(listener));
        self.restart(state);
    }

    /// Tries again right now, and asks again if the server said no.
    pub fn retry(&self) {
        self.restart(self.state());
    }

    /// Hangs up until this is called with `false`.
    pub(crate) fn pause(&self, paused: bool) {
        let mut state = self.state();
        state.paused = paused;
        self.restart(state);
    }

    pub fn is_on(&self) -> bool {
        self.state().server.is_some()
    }

    pub fn status(&self) -> Status {
        self.state().status.clone()
    }

    /// Who is registered with the server, as far as this device was told.
    pub fn view(&self) -> View {
        self.state().view.clone()
    }

    pub(crate) fn leave(&self) {
        let mut state = self.state();
        state.server = None;
        state.listener = None;
        self.restart(state);
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn restart(&self, mut state: MutexGuard<'_, State>) {
        state.generation += 1;
        state.view = View::default();
        state.status = Status::Off;
        if let Some(connection) = state.connection.take() {
            let _ = connection.shutdown(Shutdown::Both);
        }
        if state.server.is_some()
            && !state.paused
            && let Some(listener) = state.listener.clone()
        {
            state.status = Status::Connecting;
            let (client, generation) = (self.clone(), state.generation);
            std::thread::spawn(move || client.stay_connected(&listener, generation));
        }
    }

    /// Runs `change` unless the server was replaced in the meantime.
    fn update(&self, generation: u64, change: impl FnOnce(&mut State)) -> bool {
        let mut state = self.state();
        let current = state.generation == generation;
        if current {
            change(&mut state);
        }
        current
    }

    fn stay_connected(&self, listener: &Arc<Listener>, generation: u64) {
        let mut ask = true;
        let mut pause = Duration::from_secs(1);
        loop {
            let started = Instant::now();
            let status = match self.session(listener, generation, ask) {
                Ok(()) => return,
                Err(Ended::Refused) => {
                    // Whoever said no doesn't want to hear it again. They can
                    // still let this device in.
                    ask = false;
                    Status::Refused
                }
                Err(Ended::Lost(error)) => Status::Failed(error.to_string()),
            };
            let ended = |state: &mut State| {
                state.status = status;
                state.view = View::default();
                state.connection = None;
            };
            if !self.update(generation, ended) {
                return;
            }
            // Servers restart and networks change, so be quick the first time.
            let lasted = started.elapsed() > LONGEST_PAUSE;
            pause = if lasted { Duration::from_secs(1) } else { (pause * 2).min(LONGEST_PAUSE) };
            let until = Instant::now() + pause;
            while Instant::now() < until {
                std::thread::sleep(Duration::from_millis(200));
                if !self.update(generation, |_| {}) {
                    return;
                }
            }
        }
    }

    /// One connection to the server, for as long as it lasts. `Ok` if it isn't
    /// wanted anymore.
    fn session(
        &self,
        listener: &Arc<Listener>,
        generation: u64,
        ask: bool,
    ) -> std::result::Result<(), Ended> {
        let mut channel = self.dial()?;
        let connection = channel.handle();
        if !self.update(generation, |state| state.connection = connection) {
            return Ok(());
        }
        channel.send(Kind::Join, &[ask as u8])?;
        let waiting = || {
            self.update(generation, |state| state.status = Status::Waiting);
        };
        if channel.answer(&AtomicBool::new(false), waiting)? != Some(true) {
            return Err(Ended::Refused);
        }
        let name = channel.peer_name.clone();
        self.update(generation, |state| state.status = Status::Connected(name));
        loop {
            match channel.receive()? {
                (Kind::Ping, _) => channel.send(Kind::Ping, &[])?,
                (Kind::View, body) => {
                    let view = View::decode(body).ok_or("The server sent something unexpected")?;
                    if !self.update(generation, |state| state.view = view.clone()) {
                        return Ok(());
                    }
                    for (pending, delivered) in self.settled(&view) {
                        (listener.on_settled)(pending, delivered);
                    }
                }
                (Kind::Ring, call) => {
                    let (client, listener) = (self.clone(), listener.clone());
                    let call = call.to_vec();
                    std::thread::spawn(move || {
                        if let Ok(stream) = client.request(Kind::Take, &call) {
                            (listener.on_link)(Link::Relayed(stream));
                        }
                    });
                }
                _ => {}
            }
            self.collect(listener, generation);
        }
    }

    /// Fetches the letters waiting for this device, one after the other.
    fn collect(&self, listener: &Arc<Listener>, generation: u64) {
        let next = move |state: &mut State| {
            state.seen.retain(|_, at| at.elapsed() < LETTER_PAUSE);
            let letter = state.view.inbox.iter().find(|id| !state.seen.contains_key(id)).copied();
            if let Some(letter) = letter {
                state.seen.insert(letter, Instant::now());
            }
            letter
        };
        let mut state = self.state();
        if state.collecting || state.generation != generation {
            return;
        }
        let Some(mut letter) = next(&mut state) else { return };
        state.collecting = true;
        drop(state);
        let (client, listener) = (self.clone(), listener.clone());
        std::thread::spawn(move || {
            loop {
                if let Ok(channel) = client.fetch(letter) {
                    (listener.on_letter)(channel);
                }
                let mut state = client.state();
                match next(&mut state) {
                    Some(another) => letter = another,
                    None => {
                        state.collecting = false;
                        return;
                    }
                }
            }
        });
    }

    fn fetch(&self, letter: LetterId) -> Result<Channel> {
        let mut outer = self.dial()?;
        outer.send(Kind::Collect, &letter.0)?;
        Channel::open(outer, &self.config)
    }

    /// Which of the files this device left on the server were delivered, or
    /// refused. Tells about each of them once.
    pub fn settled(&self, view: &View) -> Vec<(Pending, bool)> {
        let pending = self.config.pending().unwrap_or_default();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let outbox = &view.outbox;
        let (mut settled, mut done) = (Vec::new(), Vec::new());
        for (id, state) in outbox.iter().filter(|(_, state)| *state != Letter::Pending) {
            if let Some(pending) = pending.iter().find(|p| p.letter == *id) {
                let _ = self.config.remove_pending(*id);
                settled.push((pending.clone(), *state == Letter::Delivered));
            } else if id.time() + 60 > now {
                // Still being written down.
                continue;
            }
            done.push(*id);
        }
        if !done.is_empty() {
            let client = self.clone();
            std::thread::spawn(move || done.into_iter().try_for_each(|id| client.forget(id)));
        }
        // The server may have lost some. Not the newest ones though: it may
        // just not have told about them yet.
        for old in pending.iter().filter(|p| p.since + 60 < now) {
            if !outbox.iter().any(|(id, _)| *id == old.letter) {
                let _ = self.config.remove_pending(old.letter);
            }
        }
        settled
    }

    /// Takes files back that are still waiting on the server.
    pub fn forget(&self, letter: LetterId) -> Result<()> {
        self.request(Kind::Forget, &letter.0)?;
        self.config.remove_pending(letter)
    }

    /// Asks the server how things are, without staying in touch. Registers this
    /// device if someone there agrees. `None` if not.
    pub fn look(
        &self,
        ask: bool,
        cancel: &AtomicBool,
        waiting: impl FnOnce(),
    ) -> Result<Option<(String, View)>> {
        let mut channel = self.dial()?;
        channel.send(Kind::Look, &[ask as u8])?;
        if channel.answer(cancel, waiting)? != Some(true) {
            return Ok(None);
        }
        let name = channel.peer_name.clone();
        match channel.receive()? {
            (Kind::View, body) => {
                let view = View::decode(body).ok_or("The server sent something unexpected")?;
                Ok(Some((name, view)))
            }
            _ => Err("The server sent something unexpected".into()),
        }
    }

    /// Connects to another device through the server. Fails if it's offline.
    pub(crate) fn call(&self, id: DeviceId) -> Result<Link> {
        Ok(Link::Relayed(self.request(Kind::Call, id.as_bytes())?))
    }

    /// Starts a letter to a device that is offline.
    pub(crate) fn post(&self, to: DeviceId) -> Result<(LetterId, Channel)> {
        let mut outer = self.dial()?;
        outer.send(Kind::Post, to.as_bytes())?;
        let (key, id) = match outer.receive()? {
            (Kind::Yes, body) => {
                let (key, id) = body.split_first_chunk::<32>().ok_or("Broken answer")?;
                (*key, LetterId(id.try_into()?))
            }
            (kind, body) => return Err(refusal(kind, body)),
        };
        if DeviceId::from_public_key(&key) != to {
            return Err("The server gave out a wrong key".into());
        }
        Ok((id, Channel::post(outer, &self.config, &key)?))
    }

    /// Asks the server for something that ends with a plain connection.
    fn request(&self, kind: Kind, body: &[u8]) -> Result<TcpStream> {
        let mut channel = self.dial()?;
        channel.send(kind, body)?;
        match channel.receive()? {
            (Kind::Yes, _) => channel.into_stream(),
            (kind, body) => Err(refusal(kind, body)),
        }
    }

    /// Opens a channel to the server itself.
    fn dial(&self) -> Result<Channel> {
        let server = self.state().server.clone().ok_or("No server is set")?;
        let addresses = send::resolve(&server.address);
        if addresses.is_empty() {
            return Err(format!("Can't find {}", server.address).into());
        }
        let link = send::dial(&addresses).map_err(|_| "Can't reach the server")?;
        let channel = Channel::connect(link, &self.config, server.id)?;
        if server.id.is_none() {
            // From now on, only this device will do.
            let known = ServerAddress { id: Some(channel.peer), ..server.clone() };
            let mut state = self.state();
            if state.server.as_ref() == Some(&server) {
                Config::clone(&self.config).set("server", &known.to_string())?;
                state.server = Some(known);
            }
        }
        Ok(channel)
    }
}

enum Ended {
    Refused,
    Lost(crate::Error),
}

impl<E: Into<crate::Error>> From<E> for Ended {
    fn from(error: E) -> Self {
        Self::Lost(error.into())
    }
}

fn refusal(kind: Kind, reason: &[u8]) -> crate::Error {
    match kind {
        Kind::No => "The server doesn't know this device yet".into(),
        Kind::Abort => printable(&String::from_utf8_lossy(reason)).into(),
        _ => "The server sent something unexpected".into(),
    }
}
