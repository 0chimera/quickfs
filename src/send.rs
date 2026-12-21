//! Sending files and folders to a saved device.

use crate::config::{Config, Device, Pending};
use crate::discovery::Network;
use crate::internet::WINDOW;
use crate::wire::{Channel, Kind, Link, MAX_DATA};
use crate::{DEFAULT_PORT, Result};
use std::cell::Cell;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(6);

/// Over the internet, at least this much is on the way at once.
const MIN_ON_THE_WAY: u64 = 256 << 10;

/// The error [`send`] ends with when it was asked to stop.
pub const CANCELLED: &str = "Cancelled";

pub const EXECUTABLE: u8 = 1;
pub const FOLDER: u8 = 2;

pub enum Status<'a> {
    /// Someone at the other device is being asked whether to allow this.
    Waiting,
    /// The device is offline, so the files go to the server.
    Posting,
    /// `file` is relative to what was dropped.
    Sending { done: u64, total: u64, file: &'a str },
}

#[derive(Default, Debug)]
pub struct Sent {
    pub files: u64,
    pub bytes: u64,
    /// Things that couldn't be read, or aren't files.
    pub skipped: Vec<PathBuf>,
    /// They wait on the server until the device is online.
    pub pending: bool,
}

struct Item {
    source: PathBuf,
    /// Relative path on the other side, always with `/`.
    path: String,
    size: u64,
    is_folder: bool,
}

/// Sends `paths` and returns once the other device has saved everything.
pub fn send(
    config: &Config,
    network: &Network,
    device: &Device,
    paths: &[PathBuf],
    cancel: &AtomicBool,
    mut status: impl FnMut(Status),
) -> Result<Sent> {
    let mut sent = Sent::default();
    let items = collect(paths, &mut sent.skipped)?;
    let total = items.iter().map(|item| item.size).sum();
    let count = items.iter().filter(|item| !item.is_folder).count() as u64;

    let (letter, mut channel) = match connect(config, network, device, cancel) {
        Ok(channel) => (None, channel),
        Err(error) if !network.server.is_on() || cancel.load(Ordering::Relaxed) => {
            return Err(error);
        }
        Err(_) => {
            status(Status::Posting);
            let posting = network.server.post(device.id);
            let (id, channel) =
                posting.map_err(|e| format!("{} isn't reachable. {e}", device.name))?;
            (Some(id), channel)
        }
    };
    let mut offer = count.to_be_bytes().to_vec();
    offer.extend_from_slice(&u64::to_be_bytes(total));
    channel.send(Kind::Offer, &offer)?;
    // Whoever gets a letter is asked when it arrives.
    let answer = match letter {
        Some(_) => Some(true),
        None => channel.answer(cancel, || status(Status::Waiting))?,
    };
    match answer {
        Some(true) => {}
        Some(false) => {
            return Err(format!("{} didn't allow files from this device", channel.peer_name).into());
        }
        None => return Err(CANCELLED.into()),
    }
    // Devices announce their own name, so a rename there shows up here.
    if device.name == device.id.to_string() && !channel.peer_name.is_empty() {
        let name = channel.peer_name.clone();
        let _ = config.save_device(Device { name, ..device.clone() });
    }

    let mut transfer = Transfer {
        channel,
        cancel,
        status,
        total,
        done: 0,
        sent: 0,
        arrived: 0,
        limit: MIN_ON_THE_WAY,
        measured: (Instant::now(), 0),
        checked: Instant::now(),
    };
    match transfer.run(&items, &mut sent) {
        Ok(()) => {
            if let Some(letter) = letter {
                sent.pending = true;
                let since = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
                let what = summary(paths);
                let bytes = sent.bytes;
                config.add_pending(Pending { letter, to: device.id, since, bytes, what })?;
            }
            Ok(sent)
        }
        Err(Stop::Local(reason)) => {
            transfer.channel.cancel(&reason);
            Err(reason.into())
        }
        Err(Stop::Remote(reason)) => Err(reason.into()),
        Err(Stop::Connection(error)) => {
            // When the receiver gives up it says why. Prefer that over
            // "broken pipe". It may be behind a few progress reports.
            loop {
                match transfer.listen() {
                    Ok(_) => {}
                    Err(Stop::Remote(reason)) => return Err(reason.into()),
                    Err(_) => return Err(error),
                }
            }
        }
    }
}

/// `clip.mov`, or `clip.mov and 2 more`.
fn summary(paths: &[PathBuf]) -> String {
    let name = |path: &PathBuf| match path.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => path.display().to_string(),
    };
    match paths {
        [] => String::new(),
        [one] => name(one),
        [first, rest @ ..] => format!("{} and {} more", name(first), rest.len()),
    }
}

/// Opens a channel to a device, trying every way to get there.
pub fn connect(
    config: &Config,
    network: &Network,
    device: &Device,
    cancel: &AtomicBool,
) -> Result<Channel> {
    let started = Instant::now();
    let (results, incoming) = mpsc::channel();
    // Attempts still running.
    let running = Cell::new(0);
    let attempt = |from: Way, open: Box<dyn FnOnce() -> Result<Link> + Send>| {
        running.set(running.get() + 1);
        let (config, results, id) = (config.clone(), results.clone(), device.id);
        std::thread::spawn(move || {
            let channel = open().map(|link| Channel::connect(link, &config, id).ok());
            let _ = results.send((from, channel));
        });
    };
    let mut tried = HashSet::new();
    let mut wrong_device = false;
    let mut far_away = None;

    if let Some(address) = device.address.clone() {
        attempt(Way::Address, Box::new(move || Ok(dial(&resolve(&address))?.into())));
    }
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        for address in network.addresses(device.id) {
            if tried.insert(address) {
                attempt(Way::Nearby, Box::new(move || Ok(dial(&[address])?.into())));
            }
        }
        // The local network is faster, so it goes first if there is a chance
        // that the device is there.
        let elsewhere = if tried.is_empty() && device.address.is_none() {
            network.age() > Duration::from_secs(1)
        } else {
            running.get() == 0 || started.elapsed() > Duration::from_secs(2)
        };
        if elsewhere
            && far_away.is_none()
            && let Some(far) = network.far()
        {
            far_away = Some(true);
            let id = device.id;
            attempt(Way::Far, Box::new(move || far.connect(id)));
        }
        if let Ok((way, result)) = incoming.recv_timeout(Duration::from_millis(50)) {
            running.set(running.get() - 1);
            match (way, result) {
                (_, Ok(Some(channel))) => return Ok(channel),
                (Way::Address, Ok(None)) => wrong_device = true,
                (Way::Far, _) => far_away = Some(false),
                _ => {}
            }
        }
        // A server knows who is online, so there's only the local network left to
        // wait for. Devices there may be unknown to the server, or it's down.
        if far_away == Some(false)
            && running.get() == 0
            && network.server.is_on()
            && network.looked_around()
        {
            break;
        }
        if started.elapsed() > CONNECT_TIMEOUT && far_away != Some(true) {
            break;
        }
    }
    let address = device.address.as_deref().unwrap_or_default();
    Err(if wrong_device {
        format!("{address} answered, but it doesn't have the ID {}", device.id)
    } else if network.server.is_on() {
        format!("Can't reach {}. Check that it's online and uses the same server", device.name)
    } else if network.internet.is_on() {
        format!("Can't reach {}. Check that QuickFS is open there and it's online", device.name)
    } else {
        format!(
            "Can't reach {}. Check that QuickFS is open there and both devices are on the same network",
            device.name
        )
    }
    .into())
}

#[derive(Clone, Copy)]
enum Way {
    /// Where the user says it is.
    Address,
    Nearby,
    /// Over the internet, or through a server.
    Far,
}

pub(crate) fn dial(addresses: &[SocketAddr]) -> Result<TcpStream> {
    let mut result = Err("Unknown address".into());
    for address in addresses {
        match TcpStream::connect_timeout(address, CONNECT_TIMEOUT) {
            Ok(stream) => return Ok(stream),
            Err(e) => result = Err(e.into()),
        }
    }
    result
}

pub(crate) fn resolve(address: &str) -> Vec<SocketAddr> {
    let found = address.to_socket_addrs().or_else(|_| (address, DEFAULT_PORT).to_socket_addrs());
    let found: Vec<_> = found.map(Iterator::collect).unwrap_or_default();
    #[cfg(target_vendor = "apple")]
    let found = [found.clone(), found.into_iter().filter_map(translated).collect()].concat();
    found
}

/// How to reach a public IPv4 address from a mobile network that only has IPv6.
/// `None` in all other networks. For names, the system does this by itself.
#[cfg(target_vendor = "apple")]
fn translated(address: SocketAddr) -> Option<SocketAddr> {
    use std::net::Ipv6Addr;
    let SocketAddr::V4(v4) = address else { return None };
    let host = std::ffi::CString::new(v4.ip().to_string()).ok()?;
    // SAFETY: all zeros is how these start out.
    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    hints.ai_family = libc::AF_UNSPEC;
    hints.ai_socktype = libc::SOCK_STREAM;
    let mut first = std::ptr::null_mut();
    // SAFETY: the list is only read before it is freed, and an address of that
    // family is a `sockaddr_in6`.
    unsafe {
        if libc::getaddrinfo(host.as_ptr(), std::ptr::null(), &hints, &mut first) != 0 {
            return None;
        }
        let mut found = None;
        let mut entry = first;
        while let Some(info) = entry.as_ref() {
            if info.ai_family == libc::AF_INET6 && !info.ai_addr.is_null() {
                let address = info.ai_addr.cast::<libc::sockaddr_in6>().read_unaligned();
                let ip = Ipv6Addr::from(address.sin6_addr.s6_addr);
                found = found.or(Some(SocketAddr::from((ip, v4.port()))));
            }
            entry = info.ai_next;
        }
        libc::freeaddrinfo(first);
        found
    }
}

/// Lists everything to send. Folders come before what's in them.
fn collect(paths: &[PathBuf], skipped: &mut Vec<PathBuf>) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    for path in paths {
        let path = std::path::absolute(path)?;
        let meta =
            fs::metadata(&path).map_err(|e| format!("Can't open {}: {e}", path.display()))?;
        // `..` and `.` have no name of their own until resolved.
        let named = if path.file_name().is_some() { path.clone() } else { path.canonicalize()? };
        let name = named
            .file_name()
            .ok_or_else(|| format!("{} can't be sent as a whole", path.display()))?
            .to_string_lossy()
            .into_owned();
        add(&mut items, skipped, path, name, meta);
    }
    if items.is_empty() {
        return Err("Nothing here can be sent".into());
    }
    Ok(items)
}

fn add(
    items: &mut Vec<Item>,
    skipped: &mut Vec<PathBuf>,
    source: PathBuf,
    path: String,
    meta: fs::Metadata,
) {
    if meta.is_file() {
        items.push(Item { source, path, size: meta.len(), is_folder: false });
    } else if meta.is_dir() {
        items.push(Item { source: source.clone(), path: path.clone(), size: 0, is_folder: true });
        let Ok(entries) = fs::read_dir(&source) else {
            skipped.push(source);
            return;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let source = entry.path();
            let is_link = entry.file_type().is_ok_and(|t| t.is_symlink());
            match fs::metadata(&source) {
                // Links to folders could go round in circles.
                Ok(meta) if !(is_link && meta.is_dir()) => {
                    let path = format!("{path}/{}", entry.file_name().to_string_lossy());
                    add(items, skipped, source, path, meta);
                }
                _ => skipped.push(source),
            }
        }
    } else {
        skipped.push(source);
    }
}

enum Stop {
    /// Something went wrong here; the other device should be told.
    Local(String),
    /// The other device gave up.
    Remote(String),
    Connection(crate::Error),
}

impl From<crate::Error> for Stop {
    fn from(error: crate::Error) -> Self {
        Self::Connection(error)
    }
}

/// A transfer the other device agreed to.
struct Transfer<'a, S> {
    channel: Channel,
    cancel: &'a AtomicBool,
    status: S,
    total: u64,
    /// Bytes dealt with, including files that turned out to be unreadable.
    done: u64,
    /// Bytes handed to the connection, and how many of those have arrived.
    sent: u64,
    arrived: u64,
    /// How many may be on the way: about two seconds' worth. With more, slow
    /// connections would take forever to notice that a transfer was cancelled.
    limit: u64,
    /// When the speed was last measured, and what had arrived by then.
    measured: (Instant, u64),
    checked: Instant,
}

impl<S: FnMut(Status)> Transfer<'_, S> {
    fn run(&mut self, items: &[Item], sent: &mut Sent) -> std::result::Result<(), Stop> {
        for item in items {
            let (before, done) = (self.sent, self.done);
            self.report(&item.path);
            if !self.send(item)? {
                sent.skipped.push(item.source.clone());
            } else if !item.is_folder {
                sent.files += 1;
                sent.bytes += self.sent - before;
            }
            // The file may have changed since it was counted.
            self.done = done + item.size;
        }
        self.channel.send(Kind::End, &[])?;
        let last = items.last().map_or("", |item| &item.path);
        loop {
            // What is still on the way can take a while to arrive.
            while self.on_the_way() > 0 && !self.channel.has_incoming()? {
                self.check_cancel()?;
                std::thread::sleep(Duration::from_millis(5));
            }
            if self.listen()? {
                return Ok(());
            }
            self.report(last);
        }
    }

    /// Sends one file or folder. `Ok(false)` if it can't be opened.
    fn send(&mut self, item: &Item) -> std::result::Result<bool, Stop> {
        if item.is_folder {
            self.channel.send(Kind::File, &header(FOLDER, 0, 0, &item.path))?;
            return Ok(true);
        }
        let opened = File::open(&item.source).and_then(|file| Ok((file.metadata()?, file)));
        let Ok((meta, mut file)) = opened else { return Ok(false) };

        let modified = meta.modified().ok();
        let modified = modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok());
        let flags = if is_executable(&meta) { EXECUTABLE } else { 0 };
        let seconds = modified.map_or(0, |t| t.as_secs());
        self.channel.send(Kind::File, &header(flags, meta.len(), seconds, &item.path))?;

        let mut left = meta.len();
        while left > 0 {
            self.catch_up(&item.path)?;
            let want = left.min(MAX_DATA as u64) as usize;
            let got = match file.read(&mut self.channel.data_buffer()[..want]) {
                Ok(0) => {
                    return Err(Stop::Local(format!(
                        "{} got shorter while it was being sent",
                        item.path
                    )));
                }
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(Stop::Local(format!("Can't read {}: {e}", item.path))),
            };
            self.channel.send_data(got)?;
            left -= got as u64;
            self.sent += got as u64;
            self.done += got as u64;
            self.report(&item.path);
        }
        Ok(true)
    }

    /// Hears what the receiver has to say, and waits if too much is on the way.
    fn catch_up(&mut self, file: &str) -> std::result::Result<(), Stop> {
        loop {
            self.check_cancel()?;
            let full = self.on_the_way() >= self.limit;
            if full || self.checked.elapsed() > Duration::from_millis(50) {
                self.checked = Instant::now();
                while self.channel.has_incoming()? {
                    self.listen()?;
                }
            }
            if self.on_the_way() < self.limit {
                return Ok(());
            }
            self.report(file);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn check_cancel(&self) -> std::result::Result<(), Stop> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Stop::Local(CANCELLED.into()));
        }
        Ok(())
    }

    /// Bytes that left but may not have arrived. Megabytes over the internet,
    /// but too little to matter on the local network.
    fn on_the_way(&self) -> u64 {
        if self.channel.is_far() { self.sent - self.arrived } else { 0 }
    }

    fn report(&mut self, file: &str) {
        let done = self.done.saturating_sub(self.on_the_way()).min(self.total);
        (self.status)(Status::Sending { done, total: self.total, file });
    }

    /// Waits for the receiver to say something. True once it saved everything.
    fn listen(&mut self) -> std::result::Result<bool, Stop> {
        let unexpected = || Stop::Remote("The other device sent something unexpected".into());
        match self.channel.receive()? {
            (Kind::Progress, body) => {
                let arrived = body.try_into().map(u64::from_be_bytes).map_err(|_| unexpected())?;
                self.arrived = arrived.clamp(self.arrived, self.sent);
                let (since, before) = self.measured;
                if since.elapsed() > Duration::from_millis(200) {
                    let speed = (self.arrived - before) as f64 / since.elapsed().as_secs_f64();
                    self.limit = ((speed * 2.0) as u64).clamp(MIN_ON_THE_WAY, WINDOW.into());
                    self.measured = (Instant::now(), self.arrived);
                }
                Ok(false)
            }
            (Kind::Saved, _) => Ok(true),
            (Kind::Abort, reason) => Err(Stop::Remote(format!(
                "The other device stopped: {}",
                crate::printable(&String::from_utf8_lossy(reason))
            ))),
            _ => Err(unexpected()),
        }
    }
}

fn header(flags: u8, size: u64, modified: u64, path: &str) -> Vec<u8> {
    let mut out = vec![flags];
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(&modified.to_be_bytes());
    out.extend_from_slice(path.as_bytes());
    out
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o100 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &fs::Metadata) -> bool {
    false
}

/// Turns what a drag-and-drop delivers into paths. Linux desktops send
/// percent-encoded `file://` URLs, the others plain paths.
pub fn dropped_paths(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(|line| line.trim_end_matches(['\r', '\0']))
        .filter(|line| !line.is_empty())
        .filter_map(|line| match line.strip_prefix("file://") {
            Some(rest) => {
                let path = &rest[rest.find('/')?..];
                Some(PathBuf::from(percent_decode(path)))
            }
            None => Some(PathBuf::from(line)),
        })
        .filter(|path| Path::is_absolute(path))
        .collect()
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
        match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(byte) if bytes[i] == b'%' => {
                out.push(byte);
                i += 3;
            }
            _ => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn drops_are_understood() {
        let text = "file:///home/me/a%20b%25.txt\r\nfile://host/tmp/%C3%A9\r\n/plain/100% sure.txt\nhttps://x.y/z\n";
        assert_eq!(
            dropped_paths(text),
            ["/home/me/a b%.txt", "/tmp/é", "/plain/100% sure.txt"].map(PathBuf::from)
        );
    }
}
