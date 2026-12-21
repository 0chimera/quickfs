//! Finding devices on the local network with mDNS (Bonjour).

use crate::Result;
use crate::id::DeviceId;
use mdns_sd::{IfKind, ServiceDaemon, ServiceEvent, ServiceInfo};
use std::collections::HashMap;
use std::net::{SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SERVICE: &str = "_quickfs._tcp.local.";
/// Seconds others keep listing a device that vanished without saying goodbye.
const TTL: u32 = 60;

pub struct Network {
    /// `None` when multicast isn't available; saved addresses still work then.
    daemon: Option<ServiceDaemon>,
    /// Where each announced [`DeviceId::tag`] can be reached.
    found: Arc<Mutex<HashMap<String, Vec<SocketAddr>>>>,
}

impl Network {
    /// Starts listening for devices in the background.
    pub fn join() -> Self {
        let found = Arc::new(Mutex::new(HashMap::new()));
        let daemon = Self::browse(found.clone()).ok();
        Self { daemon, found }
    }

    fn browse(found: Arc<Mutex<HashMap<String, Vec<SocketAddr>>>>) -> Result<ServiceDaemon> {
        let daemon = ServiceDaemon::new()?;
        daemon.disable_interface(IfKind::IPv6)?;
        let events = daemon.browse(SERVICE)?;
        std::thread::spawn(move || {
            while let Ok(event) = events.recv() {
                match event {
                    ServiceEvent::ServiceResolved(service) => {
                        let port = service.get_port();
                        let addresses = service
                            .get_addresses_v4()
                            .into_iter()
                            .map(|ip| SocketAddrV4::new(ip, port).into())
                            .collect();
                        let tag = tag_of(service.get_fullname());
                        found.lock().unwrap().insert(tag, addresses);
                    }
                    ServiceEvent::ServiceRemoved(_, name) => {
                        found.lock().unwrap().remove(&tag_of(&name));
                    }
                    _ => {}
                }
            }
        });
        Ok(daemon)
    }

    /// Lets devices that know `id` find this one.
    pub fn announce(&self, id: DeviceId, port: u16) -> Result<()> {
        let Some(daemon) = &self.daemon else { return Ok(()) };
        let tag = id.tag();
        let host = format!("{tag}.local.");
        let mut service =
            ServiceInfo::new(SERVICE, &tag, &host, "", port, None)?.enable_addr_auto();
        // The tag is already unique, and must not be renamed.
        service.set_requires_probe(false);
        service.set_host_ttl(TTL)?;
        service.set_other_ttl(TTL)?;
        daemon.register(service)?;
        Ok(())
    }

    /// Where a device was last seen. Empty when it isn't around.
    pub fn addresses(&self, id: DeviceId) -> Vec<SocketAddr> {
        let found = self.found.lock().unwrap();
        found.get(&id.tag()).cloned().unwrap_or_default()
    }

    /// Says goodbye, so other devices see this one leave right away.
    pub fn leave(&self) {
        if let Some(done) = self.daemon.as_ref().and_then(|d| d.shutdown().ok()) {
            let _ = done.recv_timeout(Duration::from_secs(1));
        }
    }
}

impl Drop for Network {
    fn drop(&mut self) {
        self.leave();
    }
}

fn tag_of(name: &str) -> String {
    name.split('.').next().unwrap_or_default().to_lowercase()
}
