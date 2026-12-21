//! Finding devices: on the local network with mDNS (Bonjour), and anywhere else
//! through [`Internet`].

use crate::id::DeviceId;
use crate::internet::Internet;
use crate::{Result, printable};
use mdns_sd::{IfKind, ResolvedService, ServiceDaemon, ServiceEvent, ServiceInfo};
use std::collections::HashMap;
use std::net::{SocketAddr, SocketAddrV4};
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
}

impl Network {
    /// Starts looking for devices in the background, and keeps doing so.
    pub fn join(internet: bool) -> Self {
        let peers = Peers::default();
        let daemon = Self::browse(peers.clone()).ok();
        Self { daemon, peers, joined: Instant::now(), internet: Internet::new(internet) }
    }

    /// Ignores the local network.
    pub fn only(internet: Internet) -> Self {
        Self { daemon: None, peers: Peers::default(), joined: Instant::now(), internet }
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
