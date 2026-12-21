//! The local network on iPhones, where the system speaks mDNS for programs.
//!
//! It asks the user first. Until they agree every search fails, so this keeps
//! trying.

use super::{Announcement, MAX_PEERS, Peer, Peers};
use crate::id::DeviceId;
use crate::{Result, printable, wire};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

const SERVICE: &CStr = c"_quickfs._tcp";
/// Milliseconds until trying again.
const PAUSE: c_int = 2000;
/// What the system answers if the user doesn't allow it.
const DENIED: i32 = -65570;

/// From Apple's `dns_sd.h`, which describes all of this.
mod system {
    use super::*;

    pub type Ref = *mut c_void;
    pub const ADD: u32 = 0x2;
    pub const NO_AUTO_RENAME: u32 = 0x8;
    pub const SHARE_CONNECTION: u32 = 0x4000;
    pub const IPV4: u32 = 0x1;

    pub type OnRegister =
        extern "C" fn(Ref, u32, i32, *const c_char, *const c_char, *const c_char, *mut c_void);
    pub type OnBrowse =
        extern "C" fn(Ref, u32, u32, i32, *const c_char, *const c_char, *const c_char, *mut c_void);
    pub type OnResolve = extern "C" fn(
        Ref,
        u32,
        u32,
        i32,
        *const c_char,
        *const c_char,
        u16,
        u16,
        *const u8,
        *mut c_void,
    );
    pub type OnAddress =
        extern "C" fn(Ref, u32, u32, i32, *const c_char, *const libc::sockaddr, u32, *mut c_void);

    unsafe extern "C" {
        pub fn DNSServiceCreateConnection(connection: *mut Ref) -> i32;
        pub fn DNSServiceRefSockFD(connection: Ref) -> c_int;
        pub fn DNSServiceProcessResult(connection: Ref) -> i32;
        pub fn DNSServiceRefDeallocate(operation: Ref);
        pub fn DNSServiceRegister(
            operation: *mut Ref,
            flags: u32,
            interface: u32,
            name: *const c_char,
            service: *const c_char,
            domain: *const c_char,
            host: *const c_char,
            port: u16,
            details_len: u16,
            details: *const c_void,
            reply: OnRegister,
            context: *mut c_void,
        ) -> i32;
        pub fn DNSServiceBrowse(
            operation: *mut Ref,
            flags: u32,
            interface: u32,
            service: *const c_char,
            domain: *const c_char,
            reply: OnBrowse,
            context: *mut c_void,
        ) -> i32;
        pub fn DNSServiceResolve(
            operation: *mut Ref,
            flags: u32,
            interface: u32,
            name: *const c_char,
            service: *const c_char,
            domain: *const c_char,
            reply: OnResolve,
            context: *mut c_void,
        ) -> i32;
        pub fn DNSServiceGetAddrInfo(
            operation: *mut Ref,
            flags: u32,
            interface: u32,
            protocol: u32,
            host: *const c_char,
            reply: OnAddress,
            context: *mut c_void,
        ) -> i32;
    }
}
use system::*;

pub struct Search {
    wishes: Arc<Mutex<Wishes>>,
    /// Interrupts the thread when these change.
    wake: UnixStream,
    denied: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

#[derive(Default)]
struct Wishes {
    own: Option<Announcement>,
    /// `own` is not the one others see yet.
    changed: bool,
    stop: bool,
}

impl Search {
    /// Keeps `peers` up to date from now on.
    pub fn start(peers: Peers) -> Result<Self> {
        let wishes = Arc::new(Mutex::new(Wishes::default()));
        let (wake, woken) = UnixStream::pair()?;
        woken.set_nonblocking(true)?;
        let denied = Arc::new(AtomicBool::new(false));
        let thread = std::thread::spawn({
            let (wishes, denied) = (wishes.clone(), denied.clone());
            move || {
                loop {
                    let ended = Session::open().and_then(|session| {
                        wishes.lock().unwrap().changed = true;
                        session.run(&wishes, &woken, &peers, &denied)
                    });
                    peers.lock().unwrap().clear();
                    if let Err(error) = ended {
                        let failure = error.downcast_ref::<Failure>();
                        let is_denied = failure.is_some_and(|failure| failure.0 == DENIED);
                        denied.store(is_denied, Ordering::Relaxed);
                        wait(&[woken.as_raw_fd()], PAUSE);
                    }
                    if wishes.lock().unwrap().stop {
                        return;
                    }
                }
            }
        });
        Ok(Self { wishes, wake, denied, thread })
    }

    /// Whether the user doesn't let this program look for devices.
    pub fn is_denied(&self) -> bool {
        self.denied.load(Ordering::Relaxed)
    }

    pub fn announce(&self, own: &Announcement) -> Result<()> {
        let mut wishes = self.wishes.lock().unwrap();
        wishes.own = Some(own.clone());
        wishes.changed = true;
        (&self.wake).write_all(&[0])?;
        Ok(())
    }

    /// The system says goodbye for this device.
    pub fn leave(self) {
        self.wishes.lock().unwrap().stop = true;
        if (&self.wake).write_all(&[0]).is_ok() {
            let _ = self.thread.join();
        }
    }
}

/// Waits until one of these has something to read.
fn wait(sockets: &[c_int], timeout: c_int) {
    let mut sockets: Vec<_> = sockets
        .iter()
        .map(|fd| libc::pollfd { fd: *fd, events: libc::POLLIN, revents: 0 })
        .collect();
    // SAFETY: the pointer and the length belong together.
    unsafe { libc::poll(sockets.as_mut_ptr(), sockets.len() as _, timeout) };
}

/// A device can be found in several networks at once.
type Key = (DeviceId, u32);

enum Event {
    Appeared(Key, CString),
    Vanished(Key),
    Resolved { key: Key, host: CString, port: u16, name: String },
    Address { key: Key, address: Ipv4Addr, there: bool },
    Failed(i32),
}

/// What replies are told about what they reply to.
struct Context {
    key: Option<Key>,
    events: Rc<RefCell<Vec<Event>>>,
}

/// Something the system keeps doing until this is dropped.
struct Operation {
    reference: Ref,
    context: *mut Context,
}

impl Drop for Operation {
    fn drop(&mut self) {
        // SAFETY: both were made in `Session::begin`, and replies only come
        // while results are processed, which is not now.
        unsafe {
            DNSServiceRefDeallocate(self.reference);
            drop(Box::from_raw(self.context));
        }
    }
}

struct Connection(Ref);

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: made in `Session::open`, and everything using it is gone.
        unsafe { DNSServiceRefDeallocate(self.0) }
    }
}

struct Found {
    /// First finds out where the device is called, then its addresses.
    _operation: Operation,
    name: String,
    port: u16,
    addresses: Vec<Ipv4Addr>,
}

/// One connection to the system's mDNS service. The order matters: operations
/// have to end before the connection they share.
struct Session {
    found: HashMap<Key, Found>,
    own: Option<Operation>,
    browsing: Option<Operation>,
    events: Rc<RefCell<Vec<Event>>>,
    connection: Connection,
}

impl Session {
    fn open() -> Result<Self> {
        let mut connection = null_mut();
        // SAFETY: only writes the connection.
        check(unsafe { DNSServiceCreateConnection(&mut connection) })?;
        let mut session = Self {
            found: HashMap::new(),
            own: None,
            browsing: None,
            events: Rc::default(),
            connection: Connection(connection),
        };
        session.browsing = Some(session.begin(None, |operation, context| unsafe {
            DNSServiceBrowse(
                operation,
                SHARE_CONNECTION,
                0,
                SERVICE.as_ptr(),
                null(),
                on_browse,
                context,
            )
        })?);
        Ok(session)
    }

    /// Starts an operation on the shared connection.
    fn begin(
        &self,
        key: Option<Key>,
        start: impl FnOnce(*mut Ref, *mut c_void) -> i32,
    ) -> Result<Operation> {
        let context = Box::into_raw(Box::new(Context { key, events: self.events.clone() }));
        // Sharing works by handing over a copy of the connection.
        let mut reference = self.connection.0;
        match check(start(&mut reference, context.cast())) {
            Ok(()) => Ok(Operation { reference, context }),
            Err(error) => {
                // SAFETY: nothing was started that could still use it.
                drop(unsafe { Box::from_raw(context) });
                Err(error)
            }
        }
    }

    /// Returns when it's time to stop, or with an error if something broke.
    fn run(
        mut self,
        wishes: &Mutex<Wishes>,
        woken: &UnixStream,
        peers: &Peers,
        denied: &AtomicBool,
    ) -> Result<()> {
        // SAFETY: the connection is open.
        let socket = unsafe { DNSServiceRefSockFD(self.connection.0) };
        loop {
            {
                let mut wishes = wishes.lock().unwrap();
                if wishes.stop {
                    return Ok(());
                }
                if std::mem::take(&mut wishes.changed) {
                    // The old one has to go first, as both have the same name.
                    self.own = None;
                    self.own = wishes.own.as_ref().map(|own| self.register(own)).transpose()?;
                }
            }
            let mut ready = [libc::pollfd { fd: socket, events: libc::POLLIN, revents: 0 }];
            wait(&[socket, woken.as_raw_fd()], -1);
            while matches!((&*woken).read(&mut [0; 16]), Ok(1..)) {}
            // Processing results would wait for some if there are none.
            // SAFETY: there is one entry.
            if unsafe { libc::poll(ready.as_mut_ptr(), 1, 0) } > 0 {
                // SAFETY: the connection is open.
                check(unsafe { DNSServiceProcessResult(self.connection.0) })?;
                let events = self.events.take();
                if !events.is_empty() {
                    events.into_iter().try_for_each(|event| self.handle(event))?;
                    *peers.lock().unwrap() = self.peers();
                    denied.store(false, Ordering::Relaxed);
                }
            }
        }
    }

    fn handle(&mut self, event: Event) -> Result<()> {
        match event {
            Event::Appeared(key, domain) if self.found.len() < MAX_PEERS => {
                let name = CString::new(key.0.to_string())?;
                let operation = self.begin(Some(key), |operation, context| unsafe {
                    DNSServiceResolve(
                        operation,
                        SHARE_CONNECTION,
                        key.1,
                        name.as_ptr(),
                        SERVICE.as_ptr(),
                        domain.as_ptr(),
                        on_resolve,
                        context,
                    )
                })?;
                let (name, addresses) = (String::new(), Vec::new());
                self.found.insert(key, Found { _operation: operation, name, port: 0, addresses });
            }
            Event::Appeared(..) => {}
            Event::Vanished(key) => {
                self.found.remove(&key);
            }
            Event::Resolved { key, host, port, name } if self.found.contains_key(&key) => {
                let operation = self.begin(Some(key), |operation, context| unsafe {
                    DNSServiceGetAddrInfo(
                        operation,
                        SHARE_CONNECTION,
                        key.1,
                        IPV4,
                        host.as_ptr(),
                        on_address,
                        context,
                    )
                })?;
                let addresses = Vec::new();
                self.found.insert(key, Found { _operation: operation, name, port, addresses });
            }
            Event::Resolved { .. } => {}
            Event::Address { key, address, there } => {
                if let Some(found) = self.found.get_mut(&key) {
                    found.addresses.retain(|known| *known != address);
                    if there {
                        found.addresses.push(address);
                    }
                }
            }
            Event::Failed(code) => check(code)?,
        }
        Ok(())
    }

    fn register(&self, own: &Announcement) -> Result<Operation> {
        let name = CString::new(own.id.to_string())?;
        let details = format!("name={}", wire::short_name(&own.name));
        let details = [&[details.len() as u8], details.as_bytes()].concat();
        self.begin(None, |operation, context| unsafe {
            DNSServiceRegister(
                operation,
                SHARE_CONNECTION | NO_AUTO_RENAME,
                0,
                name.as_ptr(),
                SERVICE.as_ptr(),
                null(),
                null(),
                own.port.to_be(),
                details.len() as u16,
                details.as_ptr().cast(),
                on_register,
                context,
            )
        })
    }

    fn peers(&self) -> HashMap<DeviceId, Peer> {
        let mut peers = HashMap::new();
        for ((id, _), found) in self.found.iter().filter(|(_, found)| !found.addresses.is_empty()) {
            let peer = peers.entry(*id).or_insert_with(|| Peer {
                id: *id,
                name: found.name.clone(),
                addresses: Vec::new(),
            });
            for ip in &found.addresses {
                let address = SocketAddr::from((*ip, found.port));
                if !peer.addresses.contains(&address) {
                    peer.addresses.push(address);
                }
            }
        }
        peers
    }
}

#[derive(Debug)]
struct Failure(i32);

impl std::error::Error for Failure {}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "The system's mDNS service answered {}", self.0)
    }
}

fn check(code: i32) -> Result<()> {
    if code == 0 { Ok(()) } else { Err(Failure(code).into()) }
}

/// Leaves an event for [`Session::handle`]: operations shouldn't start or end
/// while the system is in the middle of one.
///
/// SAFETY: `context` has to be the one from [`Session::begin`].
unsafe fn tell(context: *mut c_void, event: impl FnOnce(Option<Key>) -> Option<Event>) {
    let context = unsafe { &*context.cast::<Context>() };
    if let Some(event) = event(context.key) {
        context.events.borrow_mut().push(event);
    }
}

extern "C" fn on_register(
    _: Ref,
    _: u32,
    error: i32,
    _: *const c_char,
    _: *const c_char,
    _: *const c_char,
    context: *mut c_void,
) {
    unsafe { tell(context, |_| (error != 0).then_some(Event::Failed(error))) }
}

extern "C" fn on_browse(
    _: Ref,
    flags: u32,
    interface: u32,
    error: i32,
    name: *const c_char,
    _: *const c_char,
    domain: *const c_char,
    context: *mut c_void,
) {
    let event = |_| {
        if error != 0 {
            return Some(Event::Failed(error));
        }
        let name = unsafe { CStr::from_ptr(name) };
        let key = (name.to_str().ok()?.parse().ok()?, interface);
        Some(match flags & ADD {
            0 => Event::Vanished(key),
            _ => Event::Appeared(key, unsafe { CStr::from_ptr(domain) }.to_owned()),
        })
    };
    unsafe { tell(context, event) }
}

extern "C" fn on_resolve(
    _: Ref,
    _: u32,
    _: u32,
    error: i32,
    _: *const c_char,
    host: *const c_char,
    port: u16,
    details_len: u16,
    details: *const u8,
    context: *mut c_void,
) {
    let event = |key: Option<Key>| {
        let key = key.filter(|_| error == 0)?;
        let host = unsafe { CStr::from_ptr(host) }.to_owned();
        let details = match details_len {
            0 => &[],
            _ => unsafe { std::slice::from_raw_parts(details, details_len.into()) },
        };
        let name = name_in(details).unwrap_or_else(|| key.0.to_string());
        Some(Event::Resolved { key, host, port: u16::from_be(port), name })
    };
    unsafe { tell(context, event) }
}

extern "C" fn on_address(
    _: Ref,
    flags: u32,
    _: u32,
    error: i32,
    _: *const c_char,
    address: *const libc::sockaddr,
    _: u32,
    context: *mut c_void,
) {
    let event = |key: Option<Key>| {
        let key = key.filter(|_| error == 0 && !address.is_null())?;
        if unsafe { (*address).sa_family } as c_int != libc::AF_INET {
            return None;
        }
        let address = unsafe { address.cast::<libc::sockaddr_in>().read_unaligned() };
        let address = Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr));
        Some(Event::Address { key, address, there: flags & ADD != 0 })
    };
    unsafe { tell(context, event) }
}

/// The device's name: details are `key=value`, each with its length in front.
fn name_in(mut details: &[u8]) -> Option<String> {
    while let Some((len, rest)) = details.split_first() {
        let (detail, rest) = rest.split_at_checked(*len as usize)?;
        if let Some(name) = detail.strip_prefix(b"name=") {
            let name = printable(&String::from_utf8_lossy(name));
            return Some(name).filter(|name| !name.trim().is_empty());
        }
        details = rest;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::mdns;
    use std::time::{Duration, Instant};

    fn wait_for(what: &str, done: impl Fn() -> bool) {
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed() < Duration::from_secs(20), "{what} took too long");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn phones_and_computers_find_each_other() {
        let device = |n: u8, name: &str| Announcement {
            id: DeviceId::from_public_key(&[n; 32]),
            name: name.into(),
            port: 40000 + n as u16,
        };
        let (phone, computer) = (device(201, "Phone"), device(202, "Computer"));
        let (seen_by_phone, seen_by_computer) = (Peers::default(), Peers::default());
        let on_phone = Search::start(seen_by_phone.clone()).unwrap();
        let on_computer = mdns::Search::start(seen_by_computer.clone()).unwrap();
        on_phone.announce(&phone).unwrap();
        on_computer.announce(&computer).unwrap();

        let sees = |peers: &Peers, device: &Announcement| {
            peers.lock().unwrap().get(&device.id).is_some_and(|peer| {
                let port = |address: &SocketAddr| address.port() == device.port;
                peer.name == device.name
                    && !peer.addresses.is_empty()
                    && peer.addresses.iter().all(port)
            })
        };
        wait_for("the phone finding the computer", || sees(&seen_by_phone, &computer));
        wait_for("the computer finding the phone", || sees(&seen_by_computer, &phone));
        // Only iOS asks the user.
        assert!(!on_phone.is_denied());

        let renamed = Announcement { name: "Another name".into(), ..phone.clone() };
        on_phone.announce(&renamed).unwrap();
        wait_for("the new name showing up", || sees(&seen_by_computer, &renamed));

        on_phone.leave();
        let gone = || !seen_by_computer.lock().unwrap().contains_key(&phone.id);
        wait_for("the phone leaving", gone);
        assert!(seen_by_phone.lock().unwrap().is_empty());
        on_computer.leave();
    }
}
