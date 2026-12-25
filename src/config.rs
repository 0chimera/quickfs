//! What QuickFS keeps on disk: this device's key, its settings, the devices you
//! saved and the ones allowed to send files here. Small text files in the
//! user's config folder.

use crate::id::DeviceId;
use crate::letters::LetterId;
use crate::{DEFAULT_PORT, Result, printable, wire};
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct Config {
    folder: PathBuf,
    pub key: wire::Keypair,
    pub id: DeviceId,
    /// What other devices see this one as.
    pub name: String,
    pub port: u16,
    /// Where received files land.
    pub downloads: PathBuf,
    /// Whether devices on other networks can be reached, and reach this one.
    pub internet: bool,
    pub role: Role,
    /// Connects this device to others instead of the public servers.
    pub server: Option<ServerAddress>,
    /// Where a server keeps files for devices that are offline.
    pub letters: PathBuf,
    /// Whether closing the window leaves QuickFS running.
    pub tray: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Role {
    Client,
    /// Connects the devices registered with it, and keeps files for them.
    Server,
}

/// Where a server is. The ID is missing until it was reached once.
#[derive(Clone, PartialEq, Debug)]
pub struct ServerAddress {
    pub id: Option<DeviceId>,
    /// `host` or `host:port`.
    pub address: String,
}

/// A device that may use this one as its server.
#[derive(Clone, PartialEq, Debug)]
pub struct Member {
    pub id: DeviceId,
    /// Others need it to leave files for this device. Missing until the device
    /// connected once.
    pub key: Option<[u8; 32]>,
    pub name: String,
}

/// Files this device left on its server for another one.
#[derive(Clone, PartialEq, Debug)]
pub struct Pending {
    pub letter: LetterId,
    pub to: DeviceId,
    /// Unix time in seconds.
    pub since: u64,
    pub bytes: u64,
    /// The server doesn't know what's in there, so remember it here.
    pub what: String,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Device {
    pub id: DeviceId,
    /// `host` or `host:port`, for devices that can't be found automatically.
    pub address: Option<String>,
    pub name: String,
}

impl Config {
    /// Opens the user's config folder, creating this device's ID on first run.
    pub fn open() -> Result<Self> {
        if let Some(folder) = std::env::var_os("QUICKFS_CONFIG") {
            return Self::open_in(PathBuf::from(folder));
        }
        let folder = dirs::config_dir().ok_or("Can't find your config folder")?.join("quickfs");
        let mut config = Self::open_in(folder)?;
        // Windows may copy the config folder to other computers, which is no
        // place for big files.
        if let Some(local) = dirs::data_local_dir() {
            config.letters = local.join("quickfs").join("letters");
        }
        Ok(config)
    }

    /// Where all of this is stored.
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    pub fn open_in(folder: PathBuf) -> Result<Self> {
        fs::create_dir_all(&folder)?;
        let key = load_or_create_key(&folder.join("key"))?;
        let mut config = Self {
            id: DeviceId::from_public_key(&key.public),
            key,
            name: default_name(),
            port: DEFAULT_PORT,
            downloads: dirs::download_dir()
                .or_else(|| dirs::home_dir().map(|home| home.join("Downloads")))
                .unwrap_or_else(|| PathBuf::from(".")),
            internet: true,
            role: Role::Client,
            server: None,
            letters: folder.join("letters"),
            tray: true,
            folder,
        };
        config.load_settings()?;
        Ok(config)
    }

    fn load_settings(&mut self) -> Result<()> {
        for line in self.read("settings")?.lines() {
            if let Some((key, value)) = line.split_once('=') {
                self.apply(key.trim(), value.trim())?;
            }
        }
        Ok(())
    }

    /// The same, with settings that another QuickFS program changed since this
    /// one started.
    pub fn latest(&self) -> Self {
        let mut latest = self.clone();
        match latest.load_settings() {
            Ok(()) => latest,
            Err(_) => self.clone(),
        }
    }

    /// What other devices see this one as. That may have changed since this
    /// program started.
    pub fn current_name(&self) -> String {
        self.latest().name
    }

    fn apply(&mut self, key: &str, value: &str) -> Result<()> {
        match key {
            "name" if !value.is_empty() => self.name = printable(value),
            "port" => {
                self.port = match value.parse() {
                    Ok(port) if port > 0 => port,
                    _ => return Err(format!("\"{value}\" is not a port number").into()),
                }
            }
            "folder" if !value.is_empty() => self.downloads = PathBuf::from(value),
            "internet" => self.internet = switch(key, value)?,
            "tray" => self.tray = switch(key, value)?,
            "role" => {
                self.role = match value {
                    "client" => Role::Client,
                    "server" => Role::Server,
                    _ => return Err("role can be client or server".into()),
                }
            }
            "server" => {
                self.server = match value {
                    "" | "none" => None,
                    _ => Some(value.parse()?),
                }
            }
            _ => return Err(format!("Unknown setting: {key}={value}").into()),
        }
        Ok(())
    }

    /// Changes and saves a setting: `name`, `port`, `folder`, `internet`,
    /// `role` or `server`.
    pub fn set(&mut self, key: &str, value: &str) -> Result<()> {
        if value.contains('\n') {
            return Err("Settings can't contain line breaks".into());
        }
        self.apply(key, value)?;
        let _lock = self.lock();
        let prefix = format!("{key}=");
        let settings = self.read("settings")?;
        let mut lines: Vec<_> = settings.lines().filter(|l| !l.starts_with(&prefix)).collect();
        let line = prefix.clone() + value;
        lines.push(&line);
        self.write("settings", &(lines.join("\n") + "\n"))
    }

    pub fn devices(&self) -> Result<Vec<Device>> {
        Ok(self
            .read("devices")?
            .lines()
            .filter_map(|line| {
                let mut fields = line.splitn(3, '\t');
                Some(Device {
                    id: fields.next()?.parse().ok()?,
                    address: Some(fields.next()?.to_string()).filter(|a| a != "-"),
                    name: fields.next()?.to_string(),
                })
            })
            .collect())
    }

    /// Saves a device, replacing the entry with the same ID if there is one.
    pub fn save_device(&self, device: Device) -> Result<()> {
        let _lock = self.lock();
        if device.id == self.id {
            return Err("That is this device's own ID".into());
        }
        let mut devices = self.devices()?;
        match devices.iter_mut().find(|d| d.id == device.id) {
            Some(existing) => *existing = device,
            None => devices.push(device),
        }
        self.write_devices(&devices)
    }

    pub fn remove_device(&self, id: DeviceId) -> Result<()> {
        let _lock = self.lock();
        let mut devices = self.devices()?;
        devices.retain(|d| d.id != id);
        self.write_devices(&devices)
    }

    /// Finds a saved device by name (any case) or ID.
    pub fn find_device(&self, query: &str) -> Result<Device> {
        let devices = self.devices()?;
        if let Ok(id) = query.parse::<DeviceId>()
            && let Some(device) = devices.iter().find(|d| d.id == id)
        {
            return Ok(device.clone());
        }
        let query = query.to_lowercase();
        let mut matches = devices.iter().filter(|d| d.name.to_lowercase() == query);
        match (matches.next(), matches.next()) {
            (Some(device), None) => Ok(device.clone()),
            (Some(_), Some(_)) => {
                Err(format!("More than one device is called \"{query}\", use its ID instead")
                    .into())
            }
            _ => Err(format!("No saved device is called \"{query}\"").into()),
        }
    }

    /// Devices that may send files here.
    pub fn allowed(&self) -> Result<Vec<(DeviceId, String)>> {
        Ok(self
            .read("allowed")?
            .lines()
            .filter_map(|line| {
                let (id, name) = line.split_once('\t')?;
                Some((id.parse().ok()?, name.to_string()))
            })
            .collect())
    }

    pub fn is_allowed(&self, id: DeviceId) -> bool {
        self.allowed().is_ok_and(|allowed| allowed.iter().any(|(other, _)| *other == id))
    }

    pub fn allow(&self, id: DeviceId, name: &str) -> Result<()> {
        let _lock = self.lock();
        let mut allowed = self.allowed()?;
        allowed.retain(|(other, _)| *other != id);
        allowed.push((id, name.to_string()));
        self.write_allowed(&allowed)
    }

    pub fn disallow(&self, id: DeviceId) -> Result<()> {
        let _lock = self.lock();
        let mut allowed = self.allowed()?;
        allowed.retain(|(other, _)| *other != id);
        self.write_allowed(&allowed)
    }

    /// Devices registered with this server.
    pub fn members(&self) -> Result<Vec<Member>> {
        Ok(self
            .read("members")?
            .lines()
            .filter_map(|line| {
                let mut fields = line.splitn(3, '\t');
                Some(Member {
                    id: fields.next()?.parse().ok()?,
                    key: read_hex(fields.next()?),
                    name: fields.next()?.to_string(),
                })
            })
            .collect())
    }

    /// Registers a device, or updates what is known about it.
    pub fn save_member(&self, member: Member) -> Result<()> {
        let _lock = self.lock();
        let mut members = self.members()?;
        match members.iter_mut().find(|m| m.id == member.id) {
            Some(existing) if *existing == member => return Ok(()),
            Some(existing) => *existing = member,
            None => members.push(member),
        }
        self.write_members(&members)
    }

    pub fn remove_member(&self, id: DeviceId) -> Result<()> {
        let _lock = self.lock();
        let mut members = self.members()?;
        members.retain(|m| m.id != id);
        self.write_members(&members)
    }

    fn write_members(&self, members: &[Member]) -> Result<()> {
        let text: String = members
            .iter()
            .map(|m| {
                let key = m.key.map_or("-".into(), |key| hex(&key));
                format!("{}\t{key}\t{}\n", m.id, printable(&m.name))
            })
            .collect();
        self.write("members", &text)
    }

    /// What this device left on its server, oldest first.
    pub fn pending(&self) -> Result<Vec<Pending>> {
        Ok(self
            .read("pending")?
            .lines()
            .filter_map(|line| {
                let mut fields = line.splitn(5, '\t');
                Some(Pending {
                    letter: fields.next()?.parse().ok()?,
                    to: fields.next()?.parse().ok()?,
                    since: fields.next()?.parse().ok()?,
                    bytes: fields.next()?.parse().ok()?,
                    what: fields.next()?.to_string(),
                })
            })
            .collect())
    }

    pub fn add_pending(&self, pending: Pending) -> Result<()> {
        let _lock = self.lock();
        let mut all = self.pending()?;
        all.push(pending);
        self.write_pending(&all)
    }

    pub fn remove_pending(&self, letter: LetterId) -> Result<()> {
        let _lock = self.lock();
        let mut all = self.pending()?;
        all.retain(|p| p.letter != letter);
        self.write_pending(&all)
    }

    fn write_pending(&self, all: &[Pending]) -> Result<()> {
        let text: String = all
            .iter()
            .map(|p| {
                let what = printable(&p.what);
                format!("{}\t{}\t{}\t{}\t{what}\n", p.letter, p.to, p.since, p.bytes)
            })
            .collect();
        self.write("pending", &text)
    }

    fn write_allowed(&self, allowed: &[(DeviceId, String)]) -> Result<()> {
        let text: String =
            allowed.iter().map(|(id, name)| format!("{id}\t{}\n", printable(name))).collect();
        self.write("allowed", &text)
    }

    fn write_devices(&self, devices: &[Device]) -> Result<()> {
        let text: String = devices
            .iter()
            .map(|d| {
                let address = d.address.as_deref().unwrap_or("-");
                format!("{}\t{}\t{}\n", d.id, printable(address), printable(&d.name))
            })
            .collect();
        self.write("devices", &text)
    }

    fn read(&self, file: &str) -> Result<String> {
        match fs::read_to_string(self.folder.join(file)) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
            other => Ok(other?),
        }
    }

    /// Keeps other threads and programs from changing anything until it's dropped.
    fn lock(&self) -> Option<File> {
        let file = File::create(self.folder.join("lock")).ok()?;
        // Some network drives can't do this. Then it has to go without.
        file.lock().ok()?;
        Some(file)
    }

    /// Replaces the file in one step, so a crash never leaves half of it.
    fn write(&self, file: &str, text: &str) -> Result<()> {
        let temporary = self.folder.join(format!("{file}.{}", std::process::id()));
        fs::write(&temporary, text)?;
        fs::rename(&temporary, self.folder.join(file))?;
        Ok(())
    }
}

fn switch(key: &str, value: &str) -> Result<bool> {
    match value {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err(format!("{key} can be on or off").into()),
    }
}

/// Splits what the user typed into an ID and an optional `@address`.
pub fn parse_target(text: &str) -> Result<(DeviceId, Option<String>)> {
    let (id, address) = match text.trim().split_once('@') {
        Some((id, address)) => (id, Some(address.trim())),
        None => (text.trim(), None),
    };
    if address.is_some_and(|a| a.is_empty() || a.contains(char::is_whitespace)) {
        return Err("The address after @ should look like 192.168.1.20 or host:port".into());
    }
    Ok((id.parse()?, address.map(str::to_string)))
}

impl std::str::FromStr for ServerAddress {
    type Err = crate::Error;

    fn from_str(text: &str) -> Result<Self> {
        let example = "The server's address should look like 203.0.113.7 or home.example.org";
        let (id, address) = match text.trim().split_once('@') {
            Some((id, address)) => (Some(id.parse()?), address.trim()),
            None => (None, text.trim()),
        };
        let looks_like_id = address.parse::<DeviceId>().is_ok_and(|id| id.to_string() == address);
        if address.is_empty() || address.contains(char::is_whitespace) || looks_like_id {
            return Err(example.into());
        }
        Ok(Self { id, address: address.to_string() })
    }
}

impl std::fmt::Display for ServerAddress {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self.id {
            Some(id) => write!(f, "{id}@{}", self.address),
            None => write!(f, "{}", self.address),
        }
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn read_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let mut out = [0; N];
    if text.len() != 2 * N || !text.is_ascii() {
        return None;
    }
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

fn default_name() -> String {
    let host = gethostname::gethostname();
    let host = printable(&host.to_string_lossy());
    let host = host.strip_suffix(".local").unwrap_or(&host);
    if host.is_empty() { "Unnamed device".into() } else { host.into() }
}

fn load_or_create_key(path: &Path) -> Result<wire::Keypair> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);

    match options.open(path) {
        Ok(mut file) => {
            let key = wire::Keypair::generate()?;
            file.write_all(&key.private)?;
            file.write_all(&key.public)?;
            file.sync_all()?;
            Ok(key)
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            let bytes = fs::read(path)?;
            if bytes.len() != 64 {
                return Err(format!(
                    "{} is damaged. Delete it to get a new device ID",
                    path.display()
                )
                .into());
            }
            Ok(wire::Keypair { private: bytes[..32].try_into()?, public: bytes[32..].try_into()? })
        }
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("quickfs-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        folder
    }

    #[test]
    fn identity_settings_and_devices_survive_a_restart() {
        let folder = temporary("config");
        let mut config = Config::open_in(folder.clone()).unwrap();
        config.set("name", "Desk = PC").unwrap();
        config.set("port", "5000").unwrap();
        assert!(config.set("port", "0").is_err());
        assert!(config.set("colour", "red").is_err());
        let device = Device {
            id: DeviceId::from_public_key(&[1; 32]),
            address: Some("10.0.0.2:99".into()),
            name: "Lap top".into(),
        };
        config.save_device(device.clone()).unwrap();
        config.save_device(Device { name: "Laptop".into(), ..device.clone() }).unwrap();

        let again = Config::open_in(folder.clone()).unwrap();
        assert_eq!(again.id, config.id);
        assert_eq!((again.name.as_str(), again.port), ("Desk = PC", 5000));
        assert_eq!(again.devices().unwrap().len(), 1);
        assert_eq!(again.find_device("LAPTOP").unwrap().address, device.address);
        assert_eq!(again.find_device(&device.id.to_string()).unwrap().name, "Laptop");
        assert!(again.save_device(Device { id: again.id, ..device.clone() }).is_err());

        assert!(!again.is_allowed(device.id));
        config.allow(device.id, "Laptop").unwrap();
        config.allow(device.id, "Laptop 2").unwrap();
        assert!(again.is_allowed(device.id));
        assert_eq!(again.allowed().unwrap(), [(device.id, "Laptop 2".to_string())]);
        again.disallow(device.id).unwrap();
        assert!(!config.is_allowed(device.id));

        config.set("folder", "/somewhere/else").unwrap();
        assert_eq!(again.latest().downloads, Path::new("/somewhere/else"));
        assert_ne!(again.downloads, Path::new("/somewhere/else"));
        assert!(again.latest().internet);
        config.set("internet", "off").unwrap();
        assert!(!again.latest().internet);
        assert!(config.set("internet", "maybe").is_err());

        again.remove_device(device.id).unwrap();
        assert!(again.find_device("laptop").is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn changes_at_the_same_time_all_count() {
        let folder = std::env::temp_dir().join(format!("quickfs-lock-{}", std::process::id()));
        let config = Config::open_in(folder.clone()).unwrap();
        std::thread::scope(|scope| {
            for thread in 0..8 {
                let config = &config;
                scope.spawn(move || {
                    for n in 0..10 {
                        config.allow(DeviceId::from_public_key(&[thread, n]), "Someone").unwrap();
                    }
                });
            }
        });
        assert_eq!(config.allowed().unwrap().len(), 80);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn servers_are_understood() {
        let read = |text: &str| text.parse::<ServerAddress>().map(|server| server.to_string());
        let id = DeviceId::from_public_key(&[1]);
        for good in ["203.0.113.7", "home.example.org:1234", &format!("{id}@nas")] {
            assert_eq!(read(good).unwrap(), good);
        }
        for bad in ["@nas", "nonsense@nas", "two words", &format!("{id}@")] {
            assert!(read(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn targets_can_carry_an_address() {
        let id = "0123-4567-89AB";
        assert_eq!(parse_target(id).unwrap().1, None);
        assert_eq!(
            parse_target(" 0123-4567-89AB@10.0.0.5:80 ").unwrap(),
            (id.parse().unwrap(), Some("10.0.0.5:80".into()))
        );
        assert!(parse_target("0123-4567-89AB@").is_err());
    }
}
