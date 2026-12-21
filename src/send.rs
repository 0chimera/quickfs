//! Sending files and folders to a saved device.

use crate::config::{Config, Device};
use crate::discovery::Network;
use crate::internet::WINDOW;
use crate::wire::{Channel, Kind, Link, MAX_DATA};
use crate::{DEFAULT_PORT, Result};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, UNIX_EPOCH};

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
    /// `file` is relative to what was dropped.
    Sending { done: u64, total: u64, file: &'a str },
}

#[derive(Default, Debug)]
pub struct Sent {
    pub files: u64,
    pub bytes: u64,
    /// Things that couldn't be read, or aren't files.
    pub skipped: Vec<PathBuf>,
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

    let mut channel = connect(config, network, device, cancel)?;
    let mut offer = count.to_be_bytes().to_vec();
    offer.extend_from_slice(&u64::to_be_bytes(total));
    channel.send(Kind::Offer, &offer)?;
    match channel.answer(cancel, || status(Status::Waiting))? {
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
        Ok(()) => Ok(sent),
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

/// Opens a channel to a device, trying every way to get there.
pub fn connect(
    config: &Config,
    network: &Network,
    device: &Device,
    cancel: &AtomicBool,
) -> Result<Channel> {
    let started = Instant::now();
    let (results, incoming) = mpsc::channel();
    let attempt = |from: Way, open: Box<dyn FnOnce() -> Result<Link> + Send>| {
        let (config, results, id) = (config.clone(), results.clone(), device.id);
        std::thread::spawn(move || {
            let channel = open().map(|link| Channel::connect(link, &config, id).ok());
            let _ = results.send((from, channel));
        });
    };
    let mut tried = HashSet::new();
    let mut wrong_device = false;
    let mut internet = None;

    if let Some(address) = device.address.clone() {
        attempt(Way::Address, Box::new(move || dial(&resolve(&address))));
    }
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        for address in network.addresses(device.id) {
            if tried.insert(address) {
                attempt(Way::Nearby, Box::new(move || dial(&[address])));
            }
        }
        // The local network is faster, so it goes first if there is a chance
        // that the device is there.
        let elsewhere = if tried.is_empty() && device.address.is_none() {
            network.age() > Duration::from_secs(1)
        } else {
            started.elapsed() > Duration::from_secs(2)
        };
        if elsewhere && internet.is_none() && network.internet.is_on() {
            internet = Some(true);
            let (over, id) = (network.internet.clone(), device.id);
            attempt(Way::Internet, Box::new(move || Ok(over.connect(id)?.into())));
        }
        match incoming.recv_timeout(Duration::from_millis(50)) {
            Ok((_, Ok(Some(channel)))) => return Ok(channel),
            Ok((Way::Address, Ok(None))) => wrong_device = true,
            Ok((Way::Internet, _)) => internet = Some(false),
            _ => {}
        }
        if started.elapsed() > CONNECT_TIMEOUT && internet != Some(true) {
            break;
        }
    }
    let address = device.address.as_deref().unwrap_or_default();
    Err(if wrong_device {
        format!("{address} answered, but it doesn't have the ID {}", device.id)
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
    Internet,
}

fn dial(addresses: &[SocketAddr]) -> Result<Link> {
    let mut result = Err("Unknown address".into());
    for address in addresses {
        match TcpStream::connect_timeout(address, CONNECT_TIMEOUT) {
            Ok(stream) => return Ok(stream.into()),
            Err(e) => result = Err(e.into()),
        }
    }
    result
}

fn resolve(address: &str) -> Vec<SocketAddr> {
    let found = address.to_socket_addrs().or_else(|_| (address, DEFAULT_PORT).to_socket_addrs());
    found.map(Iterator::collect).unwrap_or_default()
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
        if self.channel.is_over_internet() { self.sent - self.arrived } else { 0 }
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
