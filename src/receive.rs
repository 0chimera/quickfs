//! Accepting files from other devices.
//!
//! The first time a device wants to send something, someone here has to say
//! yes. Until then nothing it sends is even read.
//!
//! A transfer is written to a hidden folder inside the download folder. Each
//! file or folder moves into place once it is complete, so nothing half
//! finished ever shows up, and existing files are never overwritten.

use crate::client::Listener;
use crate::config::{Config, Pending, Role};
use crate::discovery::Network;
use crate::id::DeviceId;
use crate::send::{EXECUTABLE, FOLDER};
use crate::server::Server;
use crate::wire::{ANSWER_TIMEOUT, Channel, Kind, Link};
use crate::{Result, printable};
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_CONNECTIONS: usize = 256;
/// How often a sender elsewhere hears how much arrived: whatever comes first.
/// It stops to wait for that, so it must hear before it did.
pub(crate) const REPORT_INTERVAL: Duration = Duration::from_millis(200);
pub(crate) const REPORT_BYTES: u64 = 128 << 10;
const TEMPORARY: &str = ".quickfs-";
/// Questions waiting for an answer at once. More are refused, so that nobody
/// can bury this device in them.
const MAX_QUESTIONS: usize = 3;
/// How long a device that got a no is refused without asking again.
const QUIET_TIME: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub enum Event {
    /// May this device do what it wants? Say so through `answer`. A yes is
    /// remembered.
    Asked {
        id: DeviceId,
        name: String,
        wants: Wants,
        answer: mpsc::Sender<bool>,
    },
    /// The device that asked is gone, so the question is moot.
    Withdrawn,
    Started {
        from: String,
        files: u64,
        total: u64,
    },
    Progress {
        done: u64,
    },
    /// Where the received files and folders ended up.
    Finished {
        saved: Vec<PathBuf>,
        bytes: u64,
    },
    Failed {
        reason: String,
    },
    /// Files that waited on the server were taken by the device they were for,
    /// or refused.
    Settled {
        pending: Pending,
        delivered: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Wants {
    /// To send files here.
    Send,
    /// To use this device as its server.
    Server,
}

/// Called with a number identifying the transfer, from any thread.
pub type Handler = Arc<dyn Fn(u64, Event) + Send + Sync>;

/// Starts accepting files in the background and announces this device.
/// Fails if another QuickFS is already doing that.
pub fn start(config: Config, network: &Network, handler: Handler) -> Result<()> {
    let bind = |port| TcpListener::bind((Ipv4Addr::UNSPECIFIED, port));
    let listener = bind(config.port).or_else(|e| {
        // There it's another app, and devices nearby learn the port anyway.
        if cfg!(target_os = "ios") { bind(0) } else { Err(e) }
    });
    let listener = listener.map_err(|e| {
        if e.kind() == ErrorKind::AddrInUse {
            "QuickFS is already running on this device".into()
        } else {
            crate::Error::from(format!("Can't listen on port {}: {e}", config.port))
        }
    })?;
    // Holding the port means no transfer is running, so these are left over
    // from a crash.
    remove_leftovers(&config.latest().downloads);
    let port = listener.local_addr()?.port();
    network.announce(config.id, &config.current_name(), port)?;

    let config = Arc::new(config);
    let id = config.id;
    let open = Arc::new(AtomicUsize::new(0));
    let host = Arc::new(Host {
        server: Server::new((*config).clone()),
        gate: Gate::default(),
        config,
        handler,
    });
    network.server.listen({
        let (host, letters) = (host.clone(), host.clone());
        let settled = host.handler.clone();
        Listener {
            on_link: Box::new(move |link| {
                if let Ok(channel) = Channel::accept(link, &host.config) {
                    host.welcome(channel);
                }
            }),
            on_letter: Box::new(move |channel| letters.welcome(channel)),
            on_settled: Box::new(move |pending, delivered| {
                settled(next_number(), Event::Settled { pending, delivered });
            }),
        }
    });
    let welcome = Arc::new(move |link: Link| {
        if open.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
            return;
        }
        let slot = Slot::take(&open);
        let host = host.clone();
        std::thread::spawn(move || {
            let _slot = slot;
            if let Ok(channel) = Channel::accept(link, &host.config) {
                host.welcome(channel);
            }
        });
    });
    network.internet.listen(id, {
        let welcome = welcome.clone();
        Arc::new(move |stream| welcome(stream.into()))
    });
    let door = Arc::new(Door {
        port,
        state: Mutex::new(DoorState { open: true, listening: true }),
        changed: Condvar::new(),
    });
    network.enter_through(door.clone());
    std::thread::spawn(move || door.listen(listener, |stream| welcome(stream.into())));
    Ok(())
}

/// Where devices on the same network come in. It can be closed for a while.
pub(crate) struct Door {
    port: u16,
    state: Mutex<DoorState>,
    changed: Condvar,
}

struct DoorState {
    open: bool,
    /// Whether the port is taken.
    listening: bool,
}

impl Door {
    pub fn open(&self) {
        self.state.lock().unwrap().open = true;
        self.changed.notify_all();
    }

    /// Returns once the port is free, unless that takes unusually long.
    pub fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.open = false;
        if state.listening {
            // There is no other way to interrupt waiting for a connection.
            let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port));
            let left = |state: &mut DoorState| state.listening;
            drop(self.changed.wait_timeout_while(state, Duration::from_secs(1), left));
        }
    }

    fn is_open(&self) -> bool {
        self.state.lock().unwrap().open
    }

    fn listen(&self, mut listener: TcpListener, welcome: impl Fn(TcpStream)) {
        loop {
            loop {
                let stream = listener.accept();
                if !self.is_open() {
                    break;
                }
                match stream {
                    Ok((stream, _)) => welcome(stream),
                    // Usually out of file descriptors. Don't spin on it.
                    Err(_) => std::thread::sleep(Duration::from_millis(100)),
                }
            }
            drop(listener);
            self.state.lock().unwrap().listening = false;
            self.changed.notify_all();
            listener = self.reopen();
        }
    }

    /// Waits until the door should be open again, and until the port is free.
    fn reopen(&self) -> TcpListener {
        let mut state = self.state.lock().unwrap();
        loop {
            state = self.changed.wait_while(state, |state| !state.open).unwrap();
            match TcpListener::bind((Ipv4Addr::UNSPECIFIED, self.port)) {
                Ok(listener) => {
                    state.listening = true;
                    return listener;
                }
                Err(_) => {
                    state = self.changed.wait_timeout(state, Duration::from_secs(1)).unwrap().0;
                }
            }
        }
    }
}

struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(open: &Arc<AtomicUsize>) -> Self {
        open.fetch_add(1, Ordering::Relaxed);
        Self(open.clone())
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Asks someone here whether a device may do something.
#[derive(Default)]
pub(crate) struct Gate {
    questions: Arc<AtomicUsize>,
    refused: Mutex<HashMap<DeviceId, Instant>>,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Answer {
    Yes,
    No,
    /// Nobody was there, or the device gave up.
    None,
}

impl Gate {
    pub fn ask(
        &self,
        channel: &mut Channel,
        name: &str,
        wants: Wants,
        emit: &dyn Fn(Event),
    ) -> Answer {
        let id = channel.peer;
        {
            let mut refused = self.refused.lock().unwrap();
            refused.retain(|_, since| since.elapsed() < QUIET_TIME);
            if refused.contains_key(&id) {
                return Answer::No;
            }
        }
        if self.questions.load(Ordering::Relaxed) >= MAX_QUESTIONS {
            return Answer::None;
        }
        let _slot = Slot::take(&self.questions);
        let (answer, answered) = mpsc::channel();
        emit(Event::Asked { id, name: name.to_string(), wants, answer });
        let asked = Instant::now();
        loop {
            match answered.recv_timeout(Duration::from_millis(100)) {
                Ok(true) => return Answer::Yes,
                Ok(false) => {
                    self.refused.lock().unwrap().insert(id, Instant::now());
                    return Answer::No;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Answer::None,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            // It has nothing to say before it gets an answer, except goodbye.
            let gone = channel.has_incoming().unwrap_or(true);
            if gone || asked.elapsed() > ANSWER_TIMEOUT {
                emit(Event::Withdrawn);
                return Answer::None;
            }
        }
    }
}

fn next_number() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Everything needed to deal with devices that connect to this one.
struct Host {
    config: Arc<Config>,
    handler: Handler,
    gate: Gate,
    server: Server,
}

impl Host {
    fn welcome(&self, mut channel: Channel) {
        let (kind, body) = match channel.receive() {
            Ok((kind, body)) => (kind, body.to_vec()),
            // Hanging up right after the handshake is how devices check on
            // each other.
            Err(_) => return,
        };
        let number = next_number();
        let emit = |event| (self.handler)(number, event);
        if !Server::understands(kind) || channel.is_letter() {
            self.receive(channel, kind, &body, &emit);
        } else if self.config.latest().role == Role::Server {
            let _ = self.server.serve(channel, kind, &body, &emit);
        } else {
            channel.abort("That device isn't set up as a server");
        }
    }

    fn receive(&self, mut channel: Channel, kind: Kind, body: &[u8], emit: &dyn Fn(Event)) {
        let config = &self.config;
        let offer = match (kind, parse_offer(body)) {
            (Kind::Offer, Some(offer)) => Some(offer),
            (Kind::Ask, _) => None,
            _ => return,
        };
        let known = config.devices().unwrap_or_default();
        let known = known.into_iter().find(|d| d.id == channel.peer);
        let from = match known {
            Some(device) => device.name,
            None if channel.peer_name.trim().is_empty() => channel.peer.to_string(),
            None => channel.peer_name.clone(),
        };

        if !config.is_allowed(channel.peer) {
            match self.gate.ask(&mut channel, &from, Wants::Send, emit) {
                Answer::Yes => drop(config.allow(channel.peer, &from)),
                // It stays on the server until someone is here to answer.
                Answer::None if channel.is_letter() => return,
                _ => return drop(channel.send(Kind::No, &[])),
            }
        }
        if channel.send(Kind::Yes, &[]).is_err() {
            return;
        }
        let Some((files, total)) = offer else { return };
        emit(Event::Started { from, files, total });

        let downloads = config.latest().downloads;
        let mut inbox = match Inbox::create(&downloads) {
            Ok(inbox) => inbox,
            Err(e) => {
                let reason = format!("Can't write to {}: {e}", downloads.display());
                channel.abort(&reason);
                return emit(Event::Failed { reason });
            }
        };
        let mut reported = (Instant::now(), 0);
        loop {
            let (kind, body) = match channel.receive() {
                Ok(message) => message,
                Err(e) => return emit(Event::Failed { reason: e.to_string() }),
            };
            let step = match kind {
                Kind::File => inbox.open(body),
                Kind::Data => inbox.write(body),
                Kind::End => inbox.finish(),
                Kind::Abort => {
                    let reason = printable(&String::from_utf8_lossy(body));
                    return emit(Event::Failed { reason });
                }
                _ => Err("Unexpected message".into()),
            };
            if let Err(e) = step {
                let reason = e.to_string();
                channel.abort(&reason);
                return emit(Event::Failed { reason });
            }
            match kind {
                Kind::Data => {
                    emit(Event::Progress { done: inbox.bytes });
                    // On the local network data arrives as fast as it's sent.
                    let (at, bytes) = reported;
                    let due = at.elapsed() > REPORT_INTERVAL || inbox.bytes >= bytes + REPORT_BYTES;
                    if channel.is_far() && due {
                        reported = (Instant::now(), inbox.bytes);
                        let _ = channel.send(Kind::Progress, &inbox.bytes.to_be_bytes());
                    }
                }
                Kind::End => {
                    let saved = std::mem::take(&mut inbox.saved);
                    let bytes = inbox.bytes;
                    drop(inbox);
                    // It's all saved. If the sender left early that's its problem.
                    let _ = channel.send(Kind::Saved, &[]);
                    return emit(Event::Finished { saved, bytes });
                }
                _ => {}
            }
        }
    }
}

fn parse_offer(body: &[u8]) -> Option<(u64, u64)> {
    let (files, total) = body.split_at_checked(8)?;
    Some((u64::from_be_bytes(files.try_into().ok()?), u64::from_be_bytes(total.try_into().ok()?)))
}

/// One transfer on its way to disk.
struct Inbox {
    downloads: PathBuf,
    temporary: PathBuf,
    current: Option<Incoming>,
    /// Top-level name being received; when it changes the last one is done.
    top: Option<OsString>,
    saved: Vec<PathBuf>,
    bytes: u64,
}

struct Incoming {
    file: File,
    left: u64,
    modified: SystemTime,
}

impl Inbox {
    fn create(downloads: &Path) -> Result<Self> {
        fs::create_dir_all(downloads)?;
        let mut number = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos() as u64;
        loop {
            let temporary = downloads.join(format!("{TEMPORARY}{number:016x}"));
            match fs::create_dir(&temporary) {
                Ok(()) => {
                    return Ok(Self {
                        downloads: downloads.to_path_buf(),
                        temporary,
                        current: None,
                        top: None,
                        saved: Vec::new(),
                        bytes: 0,
                    });
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => number += 1,
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn open(&mut self, header: &[u8]) -> Result<()> {
        self.close()?;
        if header.len() < 17 {
            return Err("Broken file header".into());
        }
        let flags = header[0];
        let size = u64::from_be_bytes(header[1..9].try_into()?);
        let modified = u64::from_be_bytes(header[9..17].try_into()?);
        let path = safe_path(std::str::from_utf8(&header[17..])?)?;

        let top = path.iter().next().unwrap().to_os_string();
        if self.top.as_ref() != Some(&top) {
            self.deliver()?;
            self.top = Some(top);
        }

        let path = self.temporary.join(path);
        if flags & FOLDER != 0 {
            fs::create_dir_all(&path)?;
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        // Names that only differ in case clash on macOS and Windows.
        let mut file = None;
        for path in alternatives(&path) {
            match File::create_new(&path) {
                Ok(created) => {
                    file = Some(created);
                    break;
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(format!("Can't create {}: {e}", file_name(&path)).into()),
            }
        }
        let file = file.ok_or("Too many files with the same name")?;
        if flags & EXECUTABLE != 0 {
            make_executable(&file)?;
        }
        self.current = Some(Incoming {
            file,
            left: size,
            modified: UNIX_EPOCH.checked_add(Duration::from_secs(modified)).unwrap_or(UNIX_EPOCH),
        });
        Ok(())
    }

    fn write(&mut self, data: &[u8]) -> Result<()> {
        let current = self.current.as_mut().ok_or("Data without a file")?;
        let len = data.len() as u64;
        current.left = current.left.checked_sub(len).ok_or("More data than announced")?;
        current.file.write_all(data).map_err(|e| format!("Can't save the file: {e}"))?;
        self.bytes += len;
        Ok(())
    }

    fn close(&mut self) -> Result<()> {
        if let Some(done) = self.current.take() {
            if done.left > 0 {
                return Err("Less data than announced".into());
            }
            if done.modified > UNIX_EPOCH {
                let _ = done.file.set_modified(done.modified);
            }
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        self.close()?;
        self.deliver()
    }

    /// Moves everything complete into the download folder.
    fn deliver(&mut self) -> Result<()> {
        // Two transfers must not settle on the same free name.
        static NAMING: Mutex<()> = Mutex::new(());
        let _naming = NAMING.lock().unwrap_or_else(|e| e.into_inner());

        for entry in fs::read_dir(&self.temporary)? {
            let entry = entry?;
            let target = alternatives(&self.downloads.join(entry.file_name()))
                .find(|path| fs::symlink_metadata(path).is_err())
                .ok_or("Too many files with the same name")?;
            rename(&entry.path(), &target)
                .map_err(|e| format!("Can't save {}: {e}", file_name(&target)))?;
            self.saved.push(target);
        }
        Ok(())
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        // Windows can't delete a file that is still open.
        self.current = None;
        let _ = fs::remove_dir_all(&self.temporary);
    }
}

/// On Windows a virus scanner may briefly hold on to a file just written.
fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tries = if cfg!(windows) { 50 } else { 0 };
    loop {
        match fs::rename(from, to) {
            Err(e) if tries > 0 && e.kind() == ErrorKind::PermissionDenied => {
                tries -= 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            result => return result,
        }
    }
}

/// `photo.jpg`, `photo (1).jpg`, `photo (2).jpg`, ...
fn alternatives(path: &Path) -> impl Iterator<Item = PathBuf> {
    let path = path.to_path_buf();
    let stem = path.file_stem().unwrap_or_default().to_os_string();
    let extension = path.extension().map(|e| e.to_os_string());
    (0..100_000).map(move |n| {
        if n == 0 {
            return path.clone();
        }
        let mut name = stem.clone();
        name.push(format!(" ({n})"));
        if let Some(extension) = &extension {
            name.push(".");
            name.push(extension);
        }
        path.with_file_name(name)
    })
}

fn file_name(path: &Path) -> String {
    printable(&path.file_name().unwrap_or_default().to_string_lossy())
}

/// Turns a path from another device into one that stays inside our folder
/// and that this system can store.
fn safe_path(path: &str) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.contains('\0') {
            return Err("Refusing an unsafe file path".into());
        }
        out.push(if cfg!(windows) { windows_name(part) } else { part.to_string() });
    }
    Ok(out)
}

/// Replaces what Windows doesn't allow in names.
fn windows_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
        .collect();
    let trimmed = name.trim_end_matches(['.', ' ']);
    let stem = trimmed.split('.').next().unwrap_or_default().trim_end().to_uppercase();
    let numbered = |prefix| {
        stem.strip_prefix(prefix)
            .is_some_and(|n: &str| n.chars().count() == 1 && "0123456789¹²³".contains(n))
    };
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || numbered("COM")
        || numbered("LPT");
    if reserved || trimmed.is_empty() { format!("_{trimmed}") } else { trimmed.to_string() }
}

fn remove_leftovers(downloads: &Path) {
    let Ok(entries) = fs::read_dir(downloads) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let number = name.to_str().and_then(|n| n.strip_prefix(TEMPORARY));
        let ours =
            number.is_some_and(|n| n.len() == 16 && n.chars().all(|c| c.is_ascii_hexdigit()));
        if ours && entry.file_type().is_ok_and(|t| t.is_dir()) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(unix)]
fn make_executable(file: &File) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = file.metadata()?.permissions().mode();
    // Executable for whoever may read it, which respects the umask.
    file.set_permissions(fs::Permissions::from_mode(mode | (mode & 0o444) >> 2))
}

#[cfg(not(unix))]
fn make_executable(_: &File) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_cannot_escape() {
        for bad in ["", "/etc/passwd", "../x", "a/../../x", "a//b", "a/.", "a\0b"] {
            assert!(safe_path(bad).is_err(), "{bad}");
        }
        assert_eq!(safe_path("a/b c.txt").unwrap(), Path::new("a").join("b c.txt"));
    }

    #[test]
    fn windows_names_are_made_valid() {
        for (name, expected) in [
            ("fine.txt", "fine.txt"),
            ("a:b\\c?.txt", "a_b_c_.txt"),
            ("dots...", "dots"),
            ("con", "_con"),
            ("NUL.tar.gz", "_NUL.tar.gz"),
            ("com1.txt", "_com1.txt"),
            ("common", "common"),
            ("...", "_"),
        ] {
            assert_eq!(windows_name(name), expected);
        }
    }

    #[test]
    fn taken_names_get_a_number() {
        let names: Vec<_> = alternatives(Path::new("d/a.tar.gz")).take(3).collect();
        assert_eq!(names, ["d/a.tar.gz", "d/a.tar (1).gz", "d/a.tar (2).gz"].map(PathBuf::from));
        assert_eq!(alternatives(Path::new("d/.env")).nth(1).unwrap(), Path::new("d/.env (1)"));
    }
}
