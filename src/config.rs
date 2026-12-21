//! What QuickFS keeps on disk: this device's key, its settings, the devices you
//! saved and the ones allowed to send files here. Small text files in the
//! user's config folder.

use crate::id::DeviceId;
use crate::{DEFAULT_PORT, Result, printable, wire};
use std::fs;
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
        let folder = match std::env::var_os("QUICKFS_CONFIG") {
            Some(folder) => PathBuf::from(folder),
            None => dirs::config_dir().ok_or("Can't find your config folder")?.join("quickfs"),
        };
        Self::open_in(folder)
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
            "internet" => {
                self.internet = match value {
                    "on" => true,
                    "off" => false,
                    _ => return Err("internet can be on or off".into()),
                }
            }
            _ => return Err(format!("Unknown setting: {key}={value}").into()),
        }
        Ok(())
    }

    /// Changes and saves a setting: `name`, `port`, `folder` or `internet`.
    pub fn set(&mut self, key: &str, value: &str) -> Result<()> {
        if value.contains('\n') {
            return Err("Settings can't contain line breaks".into());
        }
        self.apply(key, value)?;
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
        let mut allowed = self.allowed()?;
        allowed.retain(|(other, _)| *other != id);
        allowed.push((id, name.to_string()));
        self.write_allowed(&allowed)
    }

    pub fn disallow(&self, id: DeviceId) -> Result<()> {
        let mut allowed = self.allowed()?;
        allowed.retain(|(other, _)| *other != id);
        self.write_allowed(&allowed)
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

    /// Replaces the file in one step, so a crash never leaves half of it.
    fn write(&self, file: &str, text: &str) -> Result<()> {
        let temporary = self.folder.join(format!("{file}.{}", std::process::id()));
        fs::write(&temporary, text)?;
        fs::rename(&temporary, self.folder.join(file))?;
        Ok(())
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
