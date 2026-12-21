//! The local network on computers: this program speaks mDNS itself.

use super::{Announcement, MAX_PEERS, Peer, Peers};
use crate::id::DeviceId;
use crate::{Result, printable, wire};
use mdns_sd::{IfKind, ResolvedService, ServiceDaemon, ServiceEvent, ServiceInfo};
use std::net::SocketAddrV4;
use std::time::Duration;

const SERVICE: &str = "_quickfs._tcp.local.";
/// Seconds others keep listing a device that vanished without saying goodbye.
const TTL: u32 = 60;

pub struct Search(ServiceDaemon);

impl Search {
    /// Keeps `peers` up to date from now on.
    pub fn start(peers: Peers) -> Result<Self> {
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
        Ok(Self(daemon))
    }

    pub fn announce(&self, own: &Announcement) -> Result<()> {
        let instance = own.id.to_string();
        let host = format!("{}.local.", instance.to_lowercase());
        let details = [("name", wire::short_name(&own.name))];
        let mut service = ServiceInfo::new(SERVICE, &instance, &host, "", own.port, &details[..])?
            .enable_addr_auto();
        // The ID is already unique, and must not be renamed.
        service.set_requires_probe(false);
        service.set_host_ttl(TTL)?;
        service.set_other_ttl(TTL)?;
        self.0.register(service)?;
        Ok(())
    }

    /// Other systems don't ask, or block it without telling.
    pub fn is_denied(&self) -> bool {
        false
    }

    /// Says goodbye, so other devices see this one leave right away.
    pub fn leave(self) {
        if let Ok(done) = self.0.shutdown() {
            let _ = done.recv_timeout(Duration::from_secs(1));
        }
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
