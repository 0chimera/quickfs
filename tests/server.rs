//! Devices that only know each other through a server of their own.

use quickfs::client::Status;
use quickfs::config::{Config, Device, Member, Pending, Role};
use quickfs::discovery::Network;
use quickfs::internet::Internet;
use quickfs::letters::LetterId;
use quickfs::receive::{self, Event, Wants};
use quickfs::send::{self, Sent};
use quickfs::wire::{Channel, Kind};
use std::fs;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A folder with devices in it, one of which is a server.
struct World {
    root: PathBuf,
    server: Config,
}

/// A device that is online.
struct Node {
    config: Config,
    network: Network,
    events: Receiver<Event>,
}

impl World {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("quickfs-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut server = configure(&root, "Server");
        server.set("role", "server").unwrap();
        server.set("port", &port.to_string()).unwrap();
        Self { root, server }
    }

    fn address(&self) -> String {
        format!("{}@127.0.0.1:{}", self.server.id, self.server.port)
    }

    /// A device that knows the server, but not the other way around.
    fn stranger(&self, name: &str) -> Config {
        let mut config = configure(&self.root, name);
        config.set("server", &self.address()).unwrap();
        config
    }

    /// A device that is registered with the server, but offline.
    fn device(&self, name: &str) -> Config {
        let config = self.stranger(name);
        let (id, key) = (config.id, Some(config.key.public));
        self.server.save_member(Member { id, key, name: name.into() }).unwrap();
        config
    }

    /// What the server keeps for others, by the endings of the file names.
    fn kept(&self) -> Vec<String> {
        let files = fs::read_dir(&self.server.letters).into_iter().flatten().flatten();
        let path = |file: fs::DirEntry| file.path().extension().unwrap().to_str().unwrap().into();
        files.map(path).collect()
    }

    fn file(&self, name: &str, content: &[u8]) -> PathBuf {
        let path = self.root.join(name);
        fs::write(&path, content).unwrap();
        path
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn configure(root: &Path, name: &str) -> Config {
    let mut config = Config::open_in(root.join(name)).unwrap();
    // Never used, but nothing should go anywhere else before the right one is set.
    config.set("server", "127.0.0.1:1").unwrap();
    config.set("name", name).unwrap();
    config.set("folder", root.join(name).join("downloads").to_str().unwrap()).unwrap();
    // Only servers listen where others expect it.
    config.port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    config
}

fn network(config: &Config) -> Network {
    Network::only(Internet::new(true), config)
}

fn online(config: &Config) -> Node {
    let mut config = config.clone();
    let network = network(&config);
    let (tx, events) = channel();
    let tx = Mutex::new(tx);
    let handler: receive::Handler = Arc::new(move |_, event| drop(tx.lock().unwrap().send(event)));
    // Another test may have taken the port in the meantime. Others only need to
    // know where the server is.
    while let Err(e) = receive::start(config.clone(), &network, handler.clone()) {
        assert!(config.role != Role::Server, "{e}");
        config.port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    }
    Node { config, network, events }
}

impl Node {
    /// The same, once the server knows.
    fn connected(self) -> Self {
        wait("connecting", || matches!(self.network.server.status(), Status::Connected(_)));
        self
    }

    /// The next thing that is more than progress.
    fn event(&self) -> Event {
        loop {
            match self.events.recv_timeout(Duration::from_secs(20)).expect("nothing happened") {
                Event::Started { .. } | Event::Progress { .. } => {}
                event => return event,
            }
        }
    }

    fn received(&self) -> Vec<u8> {
        match self.event() {
            Event::Finished { saved, .. } => fs::read(&saved[0]).unwrap(),
            other => panic!("{other:?}"),
        }
    }

    fn settled(&self) -> (Pending, bool) {
        match self.event() {
            Event::Settled { pending, delivered } => (pending, delivered),
            other => panic!("{other:?}"),
        }
    }

    fn answer(&self, expected: Wants, reply: Option<bool>) -> String {
        match self.event() {
            Event::Asked { name, wants, answer, .. } if wants == expected => {
                // Not answering is what happens when nobody is there.
                let _ = reply.map(|reply| answer.send(reply));
                name
            }
            other => panic!("{other:?}"),
        }
    }
}

fn send(from: &Config, to: &Config, file: &Path) -> quickfs::Result<Sent> {
    let device = Device { id: to.id, address: None, name: to.name.clone() };
    let cancel = AtomicBool::new(false);
    send::send(from, &network(from), &device, &[file.into()], &cancel, |_| {})
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(20), "{what} takes too long");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn noise(len: usize) -> Vec<u8> {
    let mut state = 1u64;
    let next = |_| {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (state >> 56) as u8
    };
    (0..len).map(next).collect()
}

#[test]
fn online_devices_talk_through_the_server() {
    let world = World::new("relayed");
    let (one, two) = (world.device("One"), world.device("Two"));
    two.allow(one.id, "One").unwrap();
    let _server = online(&world.server);
    let two = online(&two).connected();

    let content = noise(20 << 20);
    let sent = send(&one, &two.config, &world.file("a.bin", &content)).unwrap();
    assert!(!sent.pending);
    assert!(two.received() == content);
    assert!(world.kept().is_empty());

    // The first question goes through as well.
    let three = world.device("Three");
    let file = world.file("b.txt", b"b");
    std::thread::scope(|scope| {
        let sending = scope.spawn(|| send(&three, &two.config, &file));
        assert_eq!(two.answer(Wants::Send, Some(false)), "Three");
        let error = sending.join().unwrap().err().unwrap().to_string();
        assert_eq!(error, "Two didn't allow files from this device");
    });

    let view = two.network.server.view();
    let seen: Vec<_> = view.members.iter().map(|m| (m.name.as_str(), m.online)).collect();
    assert_eq!(seen, [("Server", true), ("One", false), ("Two", true), ("Three", false)]);
}

/// The command line program, which stops when it goes out of scope.
struct Program(Child);

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn serve(world: &World) -> Program {
    let folder = world.server.letters.parent().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_quickfs"));
    command.arg("receive").env("QUICKFS_CONFIG", folder);
    let program = command.stdin(Stdio::null()).stdout(Stdio::null()).spawn().unwrap();
    let address = ("127.0.0.1", world.server.port);
    wait("starting the server", || TcpStream::connect(address).is_ok());
    Program(program)
}

#[test]
fn files_wait_for_offline_devices() {
    let world = World::new("pending");
    let (one, two) = (world.device("Device One"), world.device("Two"));
    two.allow(one.id, "Device One").unwrap();
    let server = serve(&world);

    let mut content = noise(5 << 20);
    let secret = b"nobody else can read this";
    content.extend(secret);
    let sent = send(&one, &two, &world.file("video.bin", &content)).unwrap();
    assert!(sent.pending);
    assert_eq!((sent.files, sent.bytes), (1, content.len() as u64));
    let pending = one.pending().unwrap();
    assert_eq!((pending.len(), pending[0].what.as_str()), (1, "video.bin"));
    assert_eq!(pending[0].to, two.id);

    // It's all there, but the server can't make sense of it.
    assert_eq!(world.kept(), ["letter"]);
    let letter = fs::read_dir(&world.server.letters).unwrap().next().unwrap().unwrap().path();
    let letter = fs::read(letter).unwrap();
    assert!(letter.len() > content.len());
    let contains = |text: &[u8]| letter.windows(text.len()).any(|part| part == text);
    // Anything shorter would show up by chance.
    for readable in [&secret[..], b"video.bin", b"Device One"] {
        assert!(!contains(readable));
    }

    // Nothing gets lost when the server restarts.
    drop(server);
    let _server = serve(&world);
    let one = online(&one).connected();
    assert_eq!(world.kept(), ["letter"]);
    let two = online(&two);
    assert!(two.received() == content);

    // The sender is told once, and then the server forgets about it.
    assert_eq!(one.settled(), (pending[0].clone(), true));
    assert!(one.config.pending().unwrap().is_empty());
    wait("forgetting", || world.kept().is_empty());
    assert!(one.events.try_recv().is_err());
}

/// Like a phone does when its app isn't open.
#[test]
fn files_wait_for_paused_devices() {
    let world = World::new("asleep");
    let (one, two) = (world.device("One"), world.device("Two"));
    two.allow(one.id, "One").unwrap();
    let _server = online(&world.server);
    let (one, phone) = (online(&one).connected(), online(&two).connected());

    phone.network.pause();
    phone.network.follow(&two);
    let is_online = |id| one.network.server.view().members.iter().any(|m| m.id == id && m.online);
    wait("leaving", || !is_online(two.id));
    let sent = send(&one.config, &two, &world.file("a.txt", b"later")).unwrap();
    assert!(sent.pending);
    assert!(phone.events.try_recv().is_err());

    phone.network.resume(&two);
    assert_eq!(phone.received(), b"later");
    assert!(one.settled().1);
}

#[test]
fn letters_need_a_yes_as_well() {
    let world = World::new("letters");
    let (one, two) = (world.device("One"), world.device("Two"));
    let _server = online(&world.server);
    let one = online(&one).connected();
    let file = world.file("a.txt", b"a");
    send(&one.config, &two, &file).unwrap();

    // Without an answer they stay.
    let node = online(&two);
    assert_eq!(node.answer(Wants::Send, None), "One");
    wait("letting go", || node.events.try_recv().is_err());
    assert_eq!(world.kept(), ["letter"]);
    drop(node.network);

    // A no is final.
    let mut two = two;
    two.port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let node = online(&two);
    node.answer(Wants::Send, Some(false));
    let (pending, delivered) = one.settled();
    assert_eq!((pending.what.as_str(), delivered), ("a.txt", false));
    wait("forgetting", || world.kept().is_empty());
}

#[test]
fn letters_can_be_taken_back() {
    let world = World::new("withdrawn");
    let (one, two) = (world.device("One"), world.device("Two"));
    two.allow(one.id, "One").unwrap();
    let _server = online(&world.server);
    let file = world.file("a.txt", b"a");
    send(&one, &two, &file).unwrap();
    let letter = one.pending().unwrap()[0].letter;

    // Not by anyone else though.
    network(&two).server.forget(letter).unwrap();
    assert_eq!(world.kept(), ["letter"]);
    network(&one).server.forget(letter).unwrap();
    assert!(world.kept().is_empty());
    assert!(one.pending().unwrap().is_empty());

    let two = online(&two).connected();
    std::thread::sleep(Duration::from_millis(300));
    assert!(two.events.try_recv().is_err());
}

#[test]
fn cancelling_leaves_nothing_on_the_server() {
    let world = World::new("cancelled");
    let (one, two) = (world.device("One"), world.device("Two"));
    let _server = online(&world.server);
    let file = world.file("a.bin", &noise(30 << 20));
    let device = Device { id: two.id, address: None, name: "Two".into() };
    let cancel = AtomicBool::new(false);
    let result = send::send(&one, &network(&one), &device, &[file], &cancel, |status| {
        if let send::Status::Sending { done, .. } = status {
            cancel.store(done > 1 << 20, Ordering::Relaxed);
        }
    });
    assert_eq!(result.err().unwrap().to_string(), send::CANCELLED);
    wait("cleaning up", || world.kept().is_empty());
    assert!(one.pending().unwrap().is_empty());
}

#[test]
fn servers_only_take_who_they_know() {
    let world = World::new("registering");
    let two = world.device("Two");
    let server = online(&world.server).connected();
    let _two = online(&two).connected();
    let one = world.stranger("One");
    let file = world.file("a.txt", b"a");
    let refused = |error: quickfs::Error| {
        assert!(error.to_string().ends_with("The server doesn't know this device yet"), "{error}");
    };
    refused(send(&one, &two, &file).err().unwrap());

    // It isn't told anything either.
    let look = |ask| network(&one).server.look(ask, &AtomicBool::new(false), || {});
    assert!(look(false).unwrap().is_none());

    std::thread::scope(|scope| {
        let looking = scope.spawn(|| look(true));
        assert_eq!(server.answer(Wants::Server, Some(false)), "One");
        assert!(looking.join().unwrap().unwrap().is_none());
    });
    refused(send(&one, &two, &file).err().unwrap());
    let known = || world.server.members().unwrap().into_iter().any(|m| m.id == one.id);
    assert!(!known());

    // A device that got a no comes in as soon as someone there registers it.
    let node = online(&one);
    wait("being refused", || node.network.server.status() == Status::Refused);
    world.server.save_member(Member { id: one.id, key: None, name: "?".into() }).unwrap();
    let node = node.connected();
    let member = world.server.members().unwrap().into_iter().find(|m| m.id == one.id).unwrap();
    assert_eq!((member.key, member.name.as_str()), (Some(one.key.public), "One"));

    quickfs::server::unregister(&world.server, one.id).unwrap();
    wait("leaving", || !matches!(node.network.server.status(), Status::Connected(_)));
}

#[test]
fn a_yes_registers_a_device() {
    let world = World::new("welcome");
    let server = online(&world.server).connected();
    let one = online(&world.stranger("One"));
    wait("asking", || one.network.server.status() == Status::Waiting);
    server.answer(Wants::Server, Some(true));
    let one = one.connected();
    assert_eq!(one.network.server.status(), Status::Connected("Server".into()));
    // Being registered doesn't mean being allowed to send files.
    assert!(!world.server.is_allowed(one.config.id));

    // Everyone notices when it stops being a server.
    world.server.clone().set("role", "client").unwrap();
    wait("leaving", || !matches!(one.network.server.status(), Status::Connected(_)));
}

#[test]
fn the_server_is_a_device_too() {
    let world = World::new("itself");
    let (one, two) = (world.device("One"), world.device("Two"));
    two.allow(world.server.id, "Server").unwrap();
    world.server.allow(one.id, "One").unwrap();
    let server = online(&world.server).connected();

    let file = world.file("a.txt", b"from one");
    assert!(!send(&one, &server.config, &file).unwrap().pending);
    assert_eq!(server.received(), b"from one");

    let file = world.file("a.txt", b"from the server");
    assert!(send(&server.config, &two, &file).unwrap().pending);
    let two = online(&two);
    assert_eq!(two.received(), b"from the server");
    assert!(server.settled().1);
}

#[test]
fn a_server_is_recognized() {
    let world = World::new("pinned");
    let two = world.device("Two");
    let _server = online(&world.server);

    // The first one that answers is remembered.
    let mut one = world.device("One");
    one.set("server", &format!("127.0.0.1:{}", world.server.port)).unwrap();
    let node = online(&one).connected();
    // It replaces the public servers.
    assert!(!node.network.internet.is_on());
    assert_eq!(node.config.latest().server.unwrap().to_string(), world.address());

    // Another one at the same address isn't good enough.
    let mut one = world.device("One");
    one.set("server", &format!("{}@127.0.0.1:{}", two.id, world.server.port)).unwrap();
    let error = network(&one).server.look(true, &AtomicBool::new(false), || {});
    assert_eq!(error.err().unwrap().to_string(), "A different device answered");
}

#[test]
fn prying_devices_get_nothing() {
    let world = World::new("prying");
    let (one, two, pry) = (world.device("One"), world.device("Two"), world.device("Pry"));
    let _server = online(&world.server);
    send(&one, &two, &world.file("a.txt", b"a")).unwrap();
    let LetterId(letter) = one.pending().unwrap()[0].letter;

    let ask = |me: &Config, kind, body: &[u8]| {
        let link = TcpStream::connect(("127.0.0.1", world.server.port)).unwrap();
        let mut channel = Channel::connect(link, me, world.server.id).unwrap();
        channel.send(kind, body).unwrap();
        let answer = channel.receive().map(|(kind, _)| kind);
        answer.ok()
    };
    let abort = Some(Kind::Abort);
    assert_eq!(ask(&pry, Kind::Collect, &letter), abort);
    assert_eq!(ask(&world.stranger("Else"), Kind::Collect, &letter), Some(Kind::No));
    assert_eq!(ask(&pry, Kind::Take, &[0; 8]), None);
    for kind in [Kind::Call, Kind::Take, Kind::Post, Kind::Collect, Kind::Forget] {
        assert_eq!(ask(&pry, kind, b"nonsense, but not very short"), None);
    }
    assert_eq!(world.kept(), ["letter"]);

    // Devices that aren't servers don't act as one.
    let link = |config: &Config| TcpStream::connect(("127.0.0.1", config.port)).unwrap();
    let _two = online(&two);
    let mut channel = Channel::connect(link(&two), &pry, two.id).unwrap();
    channel.send(Kind::Join, &[1]).unwrap();
    assert_eq!(channel.receive().unwrap().0, Kind::Abort);
}
