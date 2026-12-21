//! Sending files and folders to a saved device.

use crate::config::{Config, Device};
use crate::discovery::Network;
use crate::wire::{Channel, Kind, MAX_DATA};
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

    let mut done = 0;
    for item in &items {
        let start = done;
        status(Status::Sending { done, total, file: &item.path });
        let result = send_item(&mut channel, item, cancel, |n| {
            done += n;
            // The file may have grown since it was counted.
            let done = done.min(total);
            status(Status::Sending { done, total, file: &item.path });
        });
        match result {
            Ok(true) if item.is_folder => {}
            Ok(true) => {
                sent.files += 1;
                sent.bytes += done - start;
            }
            Ok(false) => sent.skipped.push(item.source.clone()),
            Err(Stop::Local(reason)) => {
                channel.abort(&reason);
                return Err(reason.into());
            }
            Err(Stop::Connection(error)) => return Err(remote_reason(&mut channel, error)),
        }
        done = start + item.size;
    }

    if let Err(error) = channel.send(Kind::End, &[]) {
        return Err(remote_reason(&mut channel, error));
    }
    match channel.receive()? {
        (Kind::Saved, _) => Ok(sent),
        (Kind::Abort, reason) => Err(aborted(reason)),
        _ => Err("The other device sent something unexpected".into()),
    }
}

/// Opens a channel to a device, trying every address it might be at.
pub fn connect(
    config: &Config,
    network: &Network,
    device: &Device,
    cancel: &AtomicBool,
) -> Result<Channel> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let (results, incoming) = mpsc::channel();
    let mut tried = HashSet::new();
    let mut wrong_device = false;

    if let Some(address) = device.address.clone() {
        let (config, results, id) = (config.clone(), results.clone(), device.id);
        std::thread::spawn(move || {
            for address in resolve(&address) {
                let _ = results.send((true, attempt(address, &config, id)));
            }
        });
    }
    while Instant::now() < deadline {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        for address in network.addresses(device.id) {
            if tried.insert(address) {
                let (config, results, id) = (config.clone(), results.clone(), device.id);
                std::thread::spawn(move || {
                    let _ = results.send((false, attempt(address, &config, id)));
                });
            }
        }
        match incoming.recv_timeout(Duration::from_millis(50)) {
            Ok((_, Ok(Some(channel)))) => return Ok(channel),
            Ok((typed_in, Ok(None))) => wrong_device |= typed_in,
            _ => {}
        }
    }
    let address = device.address.as_deref().unwrap_or_default();
    Err(if wrong_device {
        format!("{address} answered, but it doesn't have the ID {}", device.id)
    } else {
        format!(
            "Can't reach {}. Check that QuickFS is open there and both devices are on the same network",
            device.name
        )
    }
    .into())
}

/// `Ok(None)` means something answered, but not the device we want.
fn attempt(
    address: SocketAddr,
    config: &Config,
    id: crate::id::DeviceId,
) -> Result<Option<Channel>> {
    let stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)?;
    Ok(Channel::connect(stream, config, id).ok())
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
    Connection(crate::Error),
}

impl From<crate::Error> for Stop {
    fn from(error: crate::Error) -> Self {
        Self::Connection(error)
    }
}

/// Sends one file or folder. `Ok(false)` if it can't be opened.
fn send_item(
    channel: &mut Channel,
    item: &Item,
    cancel: &AtomicBool,
    mut sent: impl FnMut(u64),
) -> std::result::Result<bool, Stop> {
    if item.is_folder {
        channel.send(Kind::File, &header(FOLDER, 0, 0, &item.path))?;
        return Ok(true);
    }
    let opened = File::open(&item.source).and_then(|file| Ok((file.metadata()?, file)));
    let Ok((meta, mut file)) = opened else { return Ok(false) };

    let modified = meta.modified().ok();
    let modified = modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok());
    let flags = if is_executable(&meta) { EXECUTABLE } else { 0 };
    let seconds = modified.map_or(0, |t| t.as_secs());
    channel.send(Kind::File, &header(flags, meta.len(), seconds, &item.path))?;

    let mut left = meta.len();
    let mut until_check = 0;
    while left > 0 {
        if cancel.load(Ordering::Relaxed) {
            return Err(Stop::Local(CANCELLED.into()));
        }
        // The receiver only speaks up mid-transfer when it has a problem.
        if until_check == 0 {
            if channel.has_incoming()? {
                return Err(Stop::Connection("The connection was lost".into()));
            }
            until_check = 64;
        }
        until_check -= 1;

        let want = left.min(MAX_DATA as u64) as usize;
        let got = match file.read(&mut channel.data_buffer()[..want]) {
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
        channel.send_data(got)?;
        left -= got as u64;
        sent(got as u64);
    }
    Ok(true)
}

fn header(flags: u8, size: u64, modified: u64, path: &str) -> Vec<u8> {
    let mut out = vec![flags];
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(&modified.to_be_bytes());
    out.extend_from_slice(path.as_bytes());
    out
}

/// When the receiver gives up it says why. Prefer that over "broken pipe".
fn remote_reason(channel: &mut Channel, error: crate::Error) -> crate::Error {
    match channel.receive() {
        Ok((Kind::Abort, reason)) => aborted(reason),
        _ => error,
    }
}

fn aborted(reason: &[u8]) -> crate::Error {
    format!("The other device stopped: {}", crate::printable(&String::from_utf8_lossy(reason)))
        .into()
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
