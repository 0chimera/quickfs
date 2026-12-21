//! Finding devices: on the local network with mDNS (Bonjour), and anywhere else
//! through a server or [`Internet`].

#[cfg(any(target_os = "ios", all(test, target_vendor = "apple")))]
mod bonjour;
#[cfg(not(target_os = "ios"))]
mod mdns;

use crate::client::Client;
use crate::config::{Config, Role};
use crate::id::DeviceId;
use crate::internet::Internet;
use crate::receive::Door;
use crate::wire::Link;
use crate::{DEFAULT_PORT, Result};
#[cfg(target_os = "ios")]
use bonjour::Search;
#[cfg(not(target_os = "ios"))]
use mdns::Search;
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Anyone can announce devices, so don't let the list grow forever.
const MAX_PEERS: usize = 200;

/// A device on this network that is ready to receive.
#[derive(Clone, PartialEq, Debug)]
pub struct Peer {
    pub id: DeviceId,
    /// What the device calls itself. Not proof of anything: only the ID is.
    pub name: String,
    pub addresses: Vec<SocketAddr>,
}

type Peers = Arc<Mutex<HashMap<DeviceId, Peer>>>;

/// How this device shows up on the network.
#[derive(Clone)]
struct Announcement {
    id: DeviceId,
    name: String,
    port: u16,
}

pub struct Network {
    /// Whether to look for devices on the local network at all.
    local: bool,
    /// `None` when multicast isn't available; saved addresses still work then.
    search: Mutex<Option<Search>>,
    announcement: Mutex<Option<Announcement>>,
    peers: Peers,
    joined: Mutex<Instant>,
    pub internet: Internet,
    pub server: Client,
    door: Mutex<Option<Arc<Door>>>,
    paused: AtomicBool,
}

/// A way to devices that aren't on this network.
pub(crate) enum Far {
    Internet(Internet),
    Server(Client),
}

impl Far {
    pub fn connect(self, id: DeviceId) -> Result<Link> {
        match self {
            Self::Internet(internet) => Ok(internet.connect(id)?.into()),
            Self::Server(server) => server.call(id),
        }
    }
}

impl Network {
    /// Starts looking for devices in the background, and keeps doing so.
    pub fn join(config: &Config) -> Self {
        let network = Self::new(true, Internet::new(Self::uses_internet(config)), config);
        network.search();
        network
    }

    /// Ignores the local network.
    pub fn only(internet: Internet, config: &Config) -> Self {
        internet.switch(Self::uses_internet(config));
        Self::new(false, internet, config)
    }

    fn new(local: bool, internet: Internet, config: &Config) -> Self {
        Self {
            local,
            search: Mutex::default(),
            announcement: Mutex::default(),
            peers: Peers::default(),
            joined: Mutex::new(Instant::now()),
            internet,
            server: Client::new(config.clone()),
            door: Mutex::default(),
            paused: AtomicBool::new(false),
        }
    }

    /// The public servers are only for devices that have no other.
    fn uses_internet(config: &Config) -> bool {
        config.internet && config.role == Role::Client && config.server.is_none()
    }

    /// Follows changed settings.
    pub fn follow(&self, config: &Config) {
        if self.paused.load(Ordering::Relaxed) {
            return;
        }
        self.internet.switch(Self::uses_internet(config));
        self.server.follow(config);
    }

    /// How to get to devices that aren't on this network, if that's possible.
    pub(crate) fn far(&self) -> Option<Far> {
        if self.server.is_on() {
            Some(Far::Server(self.server.clone()))
        } else if self.internet.is_on() {
            Some(Far::Internet(self.internet.clone()))
        } else {
            None
        }
    }

    fn search(&self) {
        if self.local {
            let search = Search::start(self.peers.clone()).ok();
            if let (Some(search), Some(own)) = (&search, &*self.announcement.lock().unwrap()) {
                let _ = search.announce(own);
            }
            *self.search.lock().unwrap() = search;
        }
    }

    /// Shows this device to others on the network.
    pub fn announce(&self, id: DeviceId, name: &str, port: u16) -> Result<()> {
        self.show(Announcement { id, name: name.to_string(), port })
    }

    /// Shows this device under another name, if others can see it at all.
    pub fn rename(&self, name: &str) -> Result<()> {
        let own = self.announcement.lock().unwrap().clone();
        match own {
            Some(own) => self.show(Announcement { name: name.to_string(), ..own }),
            None => Ok(()),
        }
    }

    fn show(&self, own: Announcement) -> Result<()> {
        *self.announcement.lock().unwrap() = Some(own.clone());
        match &*self.search.lock().unwrap() {
            Some(search) => search.announce(&own),
            None => Ok(()),
        }
    }

    pub(crate) fn enter_through(&self, door: Arc<Door>) {
        *self.door.lock().unwrap() = Some(door);
    }

    /// Hangs up and disappears, until [`Self::resume`]. Phones freeze programs
    /// in the background, and nobody should try to reach a frozen one.
    pub fn pause(&self) {
        if self.paused.swap(true, Ordering::Relaxed) {
            return;
        }
        if let Some(search) = self.search.lock().unwrap().take() {
            search.leave();
        }
        self.peers.lock().unwrap().clear();
        if let Some(door) = &*self.door.lock().unwrap() {
            door.close();
        }
        self.internet.switch(false);
        self.server.pause(true);
    }

    pub fn resume(&self, config: &Config) {
        if !self.paused.swap(false, Ordering::Relaxed) {
            return;
        }
        *self.joined.lock().unwrap() = Instant::now();
        self.search();
        if let Some(door) = &*self.door.lock().unwrap() {
            door.open();
        }
        self.server.pause(false);
        self.follow(config);
    }

    /// Whether the user doesn't let this program look for devices.
    pub fn is_denied(&self) -> bool {
        self.search.lock().unwrap().as_ref().is_some_and(Search::is_denied)
    }

    /// Every device around right now, by name. Includes this one if announced.
    pub fn peers(&self) -> Vec<Peer> {
        let mut peers: Vec<_> = self.peers.lock().unwrap().values().cloned().collect();
        peers.sort_by_key(|peer| (peer.name.to_lowercase(), peer.id.to_string()));
        peers
    }

    /// Where a device can be reached. Empty when it isn't around.
    pub fn addresses(&self, id: DeviceId) -> Vec<SocketAddr> {
        self.peers.lock().unwrap().get(&id).map(|peer| peer.addresses.clone()).unwrap_or_default()
    }

    /// How long ago the search started. Devices answer within a second or so.
    pub fn age(&self) -> Duration {
        self.joined.lock().unwrap().elapsed()
    }

    /// Whether every device nearby had enough time to answer.
    pub fn looked_around(&self) -> bool {
        !self.local || self.age() > Duration::from_secs(3)
    }

    /// Says goodbye, so other devices see this one leave right away.
    pub fn leave(&self) {
        if let Some(search) = self.search.lock().unwrap().take() {
            search.leave();
        }
        self.internet.leave();
        self.server.leave();
    }
}

impl Drop for Network {
    fn drop(&mut self) {
        self.leave();
    }
}

/// Where other devices find this one, and whether that works from anywhere. It
/// only does on this device's network if that shares one public address.
pub fn own_address(config: &Config) -> (String, bool) {
    // This doesn't send anything. It only finds out which of this device's
    // addresses leads out of here.
    let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|probe| {
        probe.connect((Ipv4Addr::new(192, 0, 2, 1), 9))?;
        probe.local_addr()
    });
    let ip = match probe {
        Ok(SocketAddr::V4(address)) => *address.ip(),
        _ => Ipv4Addr::LOCALHOST,
    };
    // Providers use 100.64.0.0/10 for customers that share an address.
    let shared = ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64;
    let public = !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || shared);
    match config.port {
        DEFAULT_PORT => (ip.to_string(), public),
        port => (format!("{ip}:{port}"), public),
    }
}
