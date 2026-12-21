//! Finding devices: on the local network with mDNS (Bonjour), and anywhere else
//! through a server or [`Internet`].

use crate::client::Client;
use crate::config::{Config, Role};
use crate::id::DeviceId;
use crate::internet::Internet;
use crate::wire::Link;
use crate::{DEFAULT_PORT, Result, printable};
use mdns_sd::{IfKind, ResolvedService, ServiceDaemon, ServiceEvent, ServiceInfo};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SERVICE: &str = "_quickfs._tcp.local.";
/// Seconds others keep listing a device that vanished without saying goodbye.
const TTL: u32 = 60;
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

pub struct Network {
    /// `None` when multicast isn't available; saved addresses still work then.
    daemon: Option<ServiceDaemon>,
    peers: Peers,
    joined: Instant,
    pub internet: Internet,
    pub server: Client,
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
        let peers = Peers::default();
        let daemon = Self::browse(peers.clone()).ok();
        let internet = Internet::new(Self::uses_internet(config));
        let server = Client::new(config.clone());
        Self { daemon, peers, joined: Instant::now(), internet, server }
    }

    /// Ignores the local network.
    pub fn only(internet: Internet, config: &Config) -> Self {
        internet.switch(Self::uses_internet(config));
        let server = Client::new(config.clone());
        Self { daemon: None, peers: Peers::default(), joined: Instant::now(), internet, server }
    }

    /// The public servers are only for devices that have no other.
    fn uses_internet(config: &Config) -> bool {
        config.internet && config.role == Role::Client && config.server.is_none()
    }

    /// Follows changed settings.
    pub fn follow(&self, config: &Config) {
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

    fn browse(peers: Peers) -> Result<ServiceDaemon> {
        let daemon = ServiceDaemon::new()?;
        daemon.disable_interface(IfKind::IPv6)?;
        let events = daemon.browse(SERVICE)?;
        std::thread::spawn(move || {
            while let Ok(event) = events.recv() {
                let mut peers = peers.lock().unwrap();
                match event {
                    ServiceEvent::ServiceResolved(service) => {
                        if let Some(peer) = read_peer(&service)
                            && (peers.len() < MAX_PEERS || peers.contains_key(&peer.id))
                        {
                            peers.insert(peer.id, peer);
                        }
                    }
                    ServiceEvent::ServiceRemoved(_, name) => {
                        if let Some(id) = id_of(&name) {
                            peers.remove(&id);
                        }
                    }
                    _ => {}
                }
            }
        });
        Ok(daemon)
    }

    /// Shows this device to others on the network.
    pub fn announce(&self, id: DeviceId, name: &str, port: u16) -> Result<()> {
        let Some(daemon) = &self.daemon else { return Ok(()) };
        let instance = id.to_string();
        let host = format!("{}.local.", instance.to_lowercase());
        let details = [("name", crate::wire::short_name(name))];
        let mut service =
            ServiceInfo::new(SERVICE, &instance, &host, "", port, &details[..])?.enable_addr_auto();
        // The ID is already unique, and must not be renamed.
        service.set_requires_probe(false);
        service.set_host_ttl(TTL)?;
        service.set_other_ttl(TTL)?;
        daemon.register(service)?;
        Ok(())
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
        self.joined.elapsed()
    }

    /// Says goodbye, so other devices see this one leave right away.
    pub fn leave(&self) {
        if let Some(done) = self.daemon.as_ref().and_then(|d| d.shutdown().ok()) {
            let _ = done.recv_timeout(Duration::from_secs(1));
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

fn read_peer(service: &ResolvedService) -> Option<Peer> {
    let id = id_of(service.get_fullname())?;
    let name = printable(service.get_property_val_str("name").unwrap_or_default());
    let port = service.get_port();
    let addresses =
        service.get_addresses_v4().into_iter().map(|ip| SocketAddrV4::new(ip, port).into());
    Some(Peer {
        id,
        name: if name.trim().is_empty() { id.to_string() } else { name },
        addresses: addresses.collect(),
    })
}

fn id_of(service: &str) -> Option<DeviceId> {
    service.split('.').next()?.parse().ok()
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
