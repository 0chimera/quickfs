//! Two devices on one machine, talking over a real socket.

use iroh::address_lookup::{
    AddressLookup, AddressLookupBuilder, AddressLookupBuilderError, EndpointData, EndpointInfo,
    MemoryLookup,
};
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointId};
use quickfs::config::{Config, Device};
use quickfs::discovery::Network;
use quickfs::internet::Internet;
use quickfs::receive::{self, Event, Wants};
use quickfs::send::{self, Sent, Status};
use quickfs::wire::{Channel, Kind};
use std::fs;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

struct Pair {
    root: PathBuf,
    sender: Config,
    receiver: Config,
    device: Device,
    /// What the sender is on. The receiver has its own.
    network: Network,
    receiving: Network,
    events: Receiver<Event>,
}

/// Stands in for the public servers: a list of who is where.
#[derive(Clone, Default, Debug)]
struct Directory(MemoryLookup);

#[derive(Debug)]
struct Entry(MemoryLookup, EndpointId);

impl AddressLookupBuilder for Directory {
    fn into_address_lookup(
        self,
        endpoint: &Endpoint,
    ) -> Result<impl AddressLookup, AddressLookupBuilderError> {
        Ok(Entry(self.0, endpoint.id()))
    }
}

impl AddressLookup for Entry {
    fn publish(&self, data: &EndpointData) {
        self.0.set_endpoint_info(EndpointInfo::from_parts(self.1, data.clone()));
    }
}

impl Directory {
    fn internet(&self) -> Internet {
        let directory = self.clone();
        Internet::with(true, move || {
            Endpoint::builder(presets::Minimal)
                .address_lookup(directory.0.clone())
                .address_lookup(directory.clone())
        })
    }
}

impl Pair {
    /// Both devices are on the same network.
    fn new(name: &str) -> Self {
        Self::on(name, "off", Network::join)
    }

    /// Both devices only know each other's ID.
    fn apart(name: &str) -> Self {
        let directory = Directory::default();
        let network = |config: &Config| Network::only(directory.internet(), config);
        let mut pair = Self::on(&format!("{name}-apart"), "on", network);
        pair.device.address = None;
        pair.sender.save_device(pair.device.clone()).unwrap();
        while pair.network.internet.reachable([pair.device.id]).is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        pair
    }

    fn both_ways(name: &str) -> [Self; 2] {
        [Self::new(name), Self::apart(name)]
    }

    fn on(name: &str, internet: &str, join: impl Fn(&Config) -> Network) -> Self {
        let root = std::env::temp_dir().join(format!("quickfs-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mut sender = Config::open_in(root.join("sender")).unwrap();
        sender.set("name", "Sender").unwrap();
        sender.set("internet", internet).unwrap();
        let mut receiver = Config::open_in(root.join("receiver")).unwrap();
        receiver.set("name", "Receiver").unwrap();
        receiver.set("internet", internet).unwrap();
        receiver.set("folder", root.join("downloads").to_str().unwrap()).unwrap();
        receiver.allow(sender.id, "Sender").unwrap();
        receiver.port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();

        let device = Device {
            id: receiver.id,
            address: Some(format!("127.0.0.1:{}", receiver.port)),
            name: receiver.id.to_string(),
        };
        sender.save_device(device.clone()).unwrap();
        let (network, receiving) = (join(&sender), join(&receiver));
        let (tx, events) = channel();
        let tx = std::sync::Mutex::new(tx);
        let handler = move |_, event| {
            let _ = tx.lock().unwrap().send(event);
        };
        receive::start(receiver.clone(), &receiving, std::sync::Arc::new(handler)).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        Self { root, sender, receiver, device, network, receiving, events }
    }

    fn file(&self, name: &str, content: &[u8]) -> PathBuf {
        let path = self.root.join("src").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }

    fn send(&self, paths: &[PathBuf]) -> quickfs::Result<Sent> {
        let cancel = AtomicBool::new(false);
        send::send(&self.sender, &self.network, &self.device, paths, &cancel, |_| {})
    }

    fn outcome(&self) -> Event {
        loop {
            match self.events.recv_timeout(Duration::from_secs(20)).unwrap() {
                Event::Started { .. } | Event::Progress { .. } => {}
                end => return end,
            }
        }
    }

    fn received(&self, name: &str) -> PathBuf {
        self.root.join("downloads").join(name)
    }

    fn downloads(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(self.root.join("downloads"))
            .into_iter()
            .flatten()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Bytes that don't repeat in step with the message size.
fn noise(len: usize) -> Vec<u8> {
    let mut state = 1u32;
    let next = || {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        (state >> 24) as u8
    };
    std::iter::repeat_with(next).take(len).collect()
}

#[test]
fn files_and_folders_arrive_intact() {
    for pair in Pair::both_ways("intact") {
        // Around the edges of one and two messages.
        let sizes = [0, 1, 65517, 65518, 65519, 131036, 3_000_000];
        let mut paths = Vec::new();
        for size in sizes {
            paths.push(pair.file(&format!("{size}.bin"), &noise(size)));
        }
        pair.file("album/one.txt", b"one");
        pair.file("album/deep/er/two é.txt", b"two");
        fs::create_dir_all(pair.root.join("src/album/empty")).unwrap();
        paths.push(pair.root.join("src/album"));

        let sent = pair.send(&paths).unwrap();
        assert_eq!(sent.files, 9);
        assert!(sent.skipped.is_empty());
        let Event::Finished { saved, bytes } = pair.outcome() else { panic!() };
        assert_eq!(saved.len(), 8);
        assert_eq!(bytes, sizes.iter().sum::<usize>() as u64 + 6);
        assert_eq!(bytes, sent.bytes);
        for size in sizes {
            assert!(fs::read(pair.received(&format!("{size}.bin"))).unwrap() == noise(size));
        }
        assert_eq!(fs::read(pair.received("album/deep/er/two é.txt")).unwrap(), b"two");
        assert!(pair.received("album/empty").is_dir());
        assert!(!pair.downloads().iter().any(|n| n.starts_with(".quickfs-")));
        // The name the other device goes by was picked up on the way.
        assert_eq!(pair.sender.devices().unwrap()[0].name, "Receiver");
    }
}

#[test]
fn existing_files_are_kept() {
    let pair = Pair::new("existing");
    let path = pair.file("note.txt", b"first");
    pair.send(std::slice::from_ref(&path)).unwrap();
    fs::write(&path, b"second").unwrap();
    pair.send(&[path]).unwrap();
    assert_eq!(pair.downloads(), ["note (1).txt", "note.txt"]);
    assert_eq!(fs::read(pair.received("note.txt")).unwrap(), b"first");
    assert_eq!(fs::read(pair.received("note (1).txt")).unwrap(), b"second");
}

#[test]
fn same_name_from_two_folders() {
    let pair = Pair::new("same");
    let paths = [pair.file("a/x.txt", b"a"), pair.file("b/x.txt", b"b")];
    pair.send(&paths).unwrap();
    assert_eq!(pair.downloads(), ["x (1).txt", "x.txt"]);
}

#[test]
fn metadata_is_kept() {
    let pair = Pair::new("metadata");
    let path = pair.file("tool", b"#!/bin/sh\n");
    let time = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    pair.send(&[path]).unwrap();
    let meta = fs::metadata(pair.received("tool")).unwrap();
    assert_eq!(meta.modified().unwrap(), time);
    #[cfg(unix)]
    assert_ne!(std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o100, 0);
}

#[test]
fn cancelling_leaves_nothing_behind() {
    for pair in Pair::both_ways("cancel") {
        let path = pair.file("big.bin", &noise(20_000_000));
        let cancel = AtomicBool::new(false);
        let result =
            send::send(&pair.sender, &pair.network, &pair.device, &[path], &cancel, |status| {
                if let Status::Sending { done, .. } = status {
                    cancel.store(done > 5_000_000, Ordering::Relaxed);
                }
            });
        assert_eq!(result.unwrap_err().to_string(), "Cancelled");
        let Event::Failed { reason } = pair.outcome() else { panic!() };
        assert_eq!(reason, "Cancelled");
        std::thread::sleep(Duration::from_millis(200));
        assert!(pair.downloads().is_empty());
    }
}

#[test]
fn the_sender_learns_why_the_receiver_stopped() {
    for pair in Pair::both_ways("refused") {
        let downloads = pair.root.join("downloads");
        fs::write(&downloads, b"not a folder").unwrap();
        // Whether that happens mid-file or when everything has already been sent.
        for size in [20_000_000, 10] {
            let path = pair.file("file.bin", &noise(size));
            let error = pair.send(&[path]).unwrap_err().to_string();
            assert!(error.contains("The other device stopped: Can't write to"), "{error}");
        }
    }
}

#[test]
fn a_wrong_id_gets_nowhere() {
    let mut pair = Pair::new("wrong");
    pair.device.id = pair.sender.id;
    let path = pair.file("secret.txt", b"secret");
    let error = pair.send(&[path]).unwrap_err().to_string();
    assert!(error.contains("doesn't have the ID"), "{error}");
    assert!(pair.events.try_recv().is_err());
}

/// Runs `act` while answering the question it should lead to.
fn asked<T: Send>(pair: &Pair, reply: bool, act: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        let running = scope.spawn(act);
        let event = pair.events.recv_timeout(Duration::from_secs(20)).unwrap();
        let Event::Asked { id, name, answer, wants: Wants::Send } = event else {
            panic!("{event:?}")
        };
        assert_eq!((id, name.as_str()), (pair.sender.id, "Sender"));
        assert!(pair.downloads().is_empty());
        answer.send(reply).unwrap();
        running.join().unwrap()
    })
}

impl Pair {
    fn ask(&self) -> quickfs::Result<Option<bool>> {
        let cancel = AtomicBool::new(false);
        send::connect(&self.sender, &self.network, &self.device, &cancel)?.ask(&cancel, || {})
    }

    /// Everything but the events, which can't be shared between threads.
    fn sending(&self, path: PathBuf) -> impl FnOnce() -> quickfs::Result<Sent> + Send {
        let (sender, device, network) = (&self.sender, &self.device, &self.network);
        move || {
            let cancel = AtomicBool::new(false);
            send::send(sender, network, device, &[path], &cancel, |_| {})
        }
    }
}

#[test]
fn strangers_need_a_yes_which_is_remembered() {
    for pair in Pair::both_ways("yes") {
        pair.receiver.disallow(pair.sender.id).unwrap();
        let path = pair.file("hello.txt", b"hello");
        asked(&pair, true, pair.sending(path.clone())).unwrap();
        assert_eq!(pair.downloads(), ["hello.txt"]);
        assert!(matches!(pair.outcome(), Event::Finished { .. }));
        // No more questions from here on.
        pair.send(&[path]).unwrap();
        assert!(matches!(pair.outcome(), Event::Finished { .. }));
        assert_eq!(pair.ask().unwrap(), Some(true));
    }
}

#[test]
fn a_no_keeps_everything_out() {
    let pair = Pair::new("no");
    pair.receiver.disallow(pair.sender.id).unwrap();
    let path = pair.file("hello.txt", b"hello");
    let error = asked(&pair, false, pair.sending(path)).unwrap_err().to_string();
    assert_eq!(error, "Receiver didn't allow files from this device");
    assert!(pair.downloads().is_empty());
    // Asking again right away is refused without bothering anyone.
    assert_eq!(pair.ask().unwrap(), Some(false));
    assert!(pair.events.try_recv().is_err());
    assert!(!pair.receiver.is_allowed(pair.sender.id));
}

#[test]
fn a_question_goes_away_with_the_device_that_asked() {
    for pair in Pair::both_ways("withdrawn") {
        pair.receiver.disallow(pair.sender.id).unwrap();
        let cancel = AtomicBool::new(false);
        let mut channel =
            send::connect(&pair.sender, &pair.network, &pair.device, &cancel).unwrap();
        // Gives up as soon as it learns that someone has to be asked.
        let answer = channel.ask(&cancel, || cancel.store(true, Ordering::Relaxed));
        assert_eq!(answer.unwrap(), None);
        drop(channel);
        let next = || pair.events.recv_timeout(Duration::from_secs(20)).unwrap();
        // Held on to, because dropping a question counts as a no.
        let question = next();
        assert!(matches!(question, Event::Asked { .. }));
        assert!(matches!(next(), Event::Withdrawn));
    }
}

#[test]
fn the_folder_can_change_while_running() {
    let pair = Pair::new("folder");
    let elsewhere = pair.root.join("elsewhere");
    let mut other = Config::open_in(pair.root.join("receiver")).unwrap();
    other.set("folder", elsewhere.to_str().unwrap()).unwrap();
    pair.send(&[pair.file("a.txt", b"a")]).unwrap();
    assert_eq!(fs::read(elsewhere.join("a.txt")).unwrap(), b"a");
}

#[test]
fn being_reachable_from_elsewhere_can_be_switched_off() {
    let pair = Pair::apart("off");
    let path = pair.file("a.txt", b"a");
    pair.receiving.internet.switch(false);
    while !pair.network.internet.reachable([pair.device.id]).is_empty() {}
    let error = pair.send(std::slice::from_ref(&path)).unwrap_err().to_string();
    assert!(error.contains("Can't reach"), "{error}");
    pair.receiving.internet.switch(true);
    while pair.network.internet.reachable([pair.device.id]).is_empty() {}
    pair.send(&[path]).unwrap();
    assert_eq!(pair.downloads(), ["a.txt"]);

    pair.network.internet.switch(false);
    assert!(pair.network.internet.connect(pair.device.id).is_err());
}

/// Phones freeze programs in the background, so those leave the network first.
#[test]
fn a_paused_device_is_gone_until_it_resumes() {
    for pair in Pair::both_ways("paused") {
        let nearby = pair.device.address.is_some();
        let is_found = || !pair.network.addresses(pair.device.id).is_empty();
        let connects = || TcpStream::connect(("127.0.0.1", pair.receiver.port)).is_ok();
        let file = pair.file("a.txt", b"hello");
        while nearby && !is_found() {
            std::thread::sleep(Duration::from_millis(20));
        }

        pair.receiving.pause();
        assert!(!connects());
        assert!(pair.receiving.peers().is_empty());
        while is_found() || !pair.network.internet.reachable([pair.device.id]).is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        // This must not wake it up.
        pair.receiving.follow(&pair.receiver);
        assert!(pair.send(std::slice::from_ref(&file)).is_err());

        for _ in 0..3 {
            pair.receiving.resume(&pair.receiver);
            pair.receiving.pause();
        }
        pair.receiving.resume(&pair.receiver);
        let is_back = || match nearby {
            true => is_found() && connects(),
            false => !pair.network.internet.reachable([pair.device.id]).is_empty(),
        };
        while !is_back() {
            std::thread::sleep(Duration::from_millis(20));
        }
        pair.send(&[file]).unwrap();
        assert_eq!(fs::read(pair.received("a.txt")).unwrap(), b"hello");
    }
}

/// Devices nearby need no server, so it doesn't matter if it's down.
#[test]
fn an_unreachable_server_is_no_obstacle_nearby() {
    let mut pair = Pair::new("no-server");
    pair.receiving.pause();
    pair.sender.set("server", "127.0.0.1:1").unwrap();
    pair.sender.set("internet", "on").unwrap();
    pair.network = Network::join(&pair.sender);
    pair.device.address = None;
    let file = pair.file("a.txt", b"hello");
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(1500));
            pair.receiving.resume(&pair.receiver);
        });
        pair.send(&[file]).unwrap();
    });
    assert_eq!(fs::read(pair.received("a.txt")).unwrap(), b"hello");
}

#[test]
fn progress_counts_what_arrived() {
    let pair = Pair::apart("progress");
    let path = pair.file("big.bin", &noise(60_000_000));
    let (cancel, mut last) = (AtomicBool::new(false), 0);
    send::send(&pair.sender, &pair.network, &pair.device, &[path], &cancel, |status| {
        if let Status::Sending { done, total, .. } = status {
            assert!(done >= last && done <= total);
            last = done;
        }
    })
    .unwrap();
    let Event::Finished { bytes, .. } = pair.outcome() else { panic!() };
    assert_eq!(bytes, 60_000_000);
}

/// Speaks the protocol directly, to do things the real sender never would.
fn misbehave(pair: &Pair, steps: impl FnOnce(&mut Channel)) -> String {
    let stream = TcpStream::connect(pair.device.address.as_ref().unwrap()).unwrap();
    let mut channel = Channel::connect(stream, &pair.sender, pair.device.id).unwrap();
    channel.send(Kind::Offer, &[0; 16]).unwrap();
    assert_eq!(channel.receive().unwrap().0, Kind::Yes);
    steps(&mut channel);
    match channel.receive().unwrap() {
        (Kind::Abort, reason) => String::from_utf8_lossy(reason).into_owned(),
        (other, _) => panic!("{other:?}"),
    }
}

fn header(size: u64, path: &str) -> Vec<u8> {
    let mut out = vec![0];
    out.extend(size.to_be_bytes());
    out.extend([0; 8]);
    out.extend(path.as_bytes());
    out
}

#[test]
fn hostile_senders_are_stopped() {
    let pair = Pair::new("hostile");
    for path in ["../evil", "/tmp/evil", "a/../../evil", ""] {
        let reason = misbehave(&pair, |c| c.send(Kind::File, &header(0, path)).unwrap());
        assert_eq!(reason, "Refusing an unsafe file path");
    }
    let reason = misbehave(&pair, |c| {
        c.send(Kind::File, &header(3, "x")).unwrap();
        c.send(Kind::Data, b"four").unwrap();
    });
    assert_eq!(reason, "More data than announced");
    let reason = misbehave(&pair, |c| {
        c.send(Kind::File, &header(3, "x")).unwrap();
        c.send(Kind::End, b"").unwrap();
    });
    assert_eq!(reason, "Less data than announced");
    assert_eq!(misbehave(&pair, |c| c.send(Kind::Data, b"x").unwrap()), "Data without a file");
    std::thread::sleep(Duration::from_millis(200));
    assert!(pair.downloads().is_empty());
    assert!(!Path::new(&pair.root.join("evil")).exists());
}
