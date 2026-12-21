//! The command line version of QuickFS.

use quickfs::client;
use quickfs::config::{Config, Device, Member, Pending, Role, parse_target};
use quickfs::discovery::{Network, Peer, own_address};
use quickfs::id::DeviceId;
use quickfs::receive::{self, Event, Wants};
use quickfs::send::{self, Status};
use quickfs::server::unregister;
use quickfs::{Result, human_bytes, printable};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{IsTerminal, Write, stderr, stdin};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

const HELP: &str = "\
QuickFS sends files of any size straight to another device.

  quickfs list                     Show saved devices and the ones nearby
  quickfs add <device> [name]      Save a device and ask it for permission
  quickfs send <device> <path>...  Send files or folders to a saved device
  quickfs remove <device>          Forget a saved device

  quickfs receive                  Accept files until you press Ctrl+C
  quickfs allow <device>           Let a device send files here without asking
  quickfs disallow <device>        Take that back
  quickfs set <setting> <value>    Change name, folder (for received files), port
                                   or internet (on or off)
  quickfs id                       Show this device's ID

A server of your own connects devices on different networks, and keeps files for
the ones that are offline:

  quickfs set role server          Make this device the server (or client again)
  quickfs set server <address>     Use a server on this device (none to stop)
  quickfs cancel <device>          Take back files that are pending on the server
  quickfs register <device>        On the server: let a device use it
  quickfs unregister <device>      On the server: take that back

<device> is a name or an ID. Devices on this network go by either. To add one that
is somewhere else, use its ID.

For the window, run quickfs-gui.";

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match run(&args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("quickfs: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[std::ffi::OsString]) -> Result<ExitCode> {
    // Only paths may be something other than text, and only `send` has those.
    let text: Vec<_> = args.iter().map(|arg| arg.to_string_lossy()).collect();
    let text: Vec<_> = text.iter().map(|arg| arg.as_ref()).collect();
    match text.as_slice() {
        [] | ["help" | "-h" | "--help", ..] => println!("{HELP}"),
        ["version" | "-V" | "--version"] => println!("quickfs {}", env!("CARGO_PKG_VERSION")),
        ["id"] => println!("{}", Config::open()?.id),
        ["receive"] => receive_files(Config::open()?)?,
        ["add", target, name @ ..] => add(target, &name.join(" "))?,
        ["send", device, _, ..] => {
            let paths: Vec<_> = args[2..].iter().map(PathBuf::from).collect();
            return send_files(device, &paths);
        }
        ["list"] => list()?,
        ["remove", device @ ..] if !device.is_empty() => {
            let config = Config::open()?;
            let device = config.find_device(&device.join(" "))?;
            config.remove_device(device.id)?;
            println!("Removed {}", device.name);
        }
        ["allow", device] => {
            let config = Config::open()?;
            let (id, name) = identify(&config, device)?;
            config.allow(id, &name)?;
            println!("{name} can now send files to this device");
        }
        ["disallow", device] => {
            let config = Config::open()?;
            let id = device.parse::<DeviceId>().ok();
            let allowed = config.allowed()?;
            let found = allowed.iter().find(|(other, name)| {
                Some(*other) == id || name.to_lowercase() == device.to_lowercase()
            });
            let (id, name) = found.ok_or_else(|| format!("\"{device}\" isn't on the list"))?;
            config.disallow(*id)?;
            println!("{name} has to ask again before it can send files to this device");
        }
        ["cancel", device] => cancel_pending(device)?,
        ["register", device] => {
            let config = Config::open()?;
            let (id, name) = identify(&config, device)?;
            config.save_member(Member { id, key: None, name: name.clone() })?;
            println!("{name} can now use this device as its server");
        }
        ["unregister", device] => {
            let config = Config::open()?;
            let id = device.parse::<DeviceId>().ok();
            let members = config.members()?;
            let found = members
                .iter()
                .find(|m| Some(m.id) == id || m.name.to_lowercase() == device.to_lowercase());
            let member = found.ok_or_else(|| format!("\"{device}\" isn't registered"))?;
            unregister(&config, member.id)?;
            println!("{} can't use this device as its server anymore", member.name);
        }
        ["set", key, value] => {
            // Relative folders would depend on where QuickFS is started.
            let absolute = std::path::absolute(value).unwrap_or_default();
            let value = if *key == "folder" { &absolute.to_string_lossy() } else { *value };
            Config::open()?.set(key, value)?;
            println!("Set {key} to {value}");
            if matches!(*key, "role" | "server") {
                show_server()?;
            }
        }
        _ => {
            eprintln!("{HELP}");
            return Ok(ExitCode::from(2));
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Says what the settings about servers mean, and registers with a new one.
fn show_server() -> Result<()> {
    let config = Config::open()?;
    if config.role == Role::Server {
        println!("Keep \"quickfs receive\" or the window running here. On the other devices, run:");
        let (address, public) = own_address(&config);
        println!("  quickfs set server {}@{address}", config.id);
        let port = config.port;
        if public {
            println!("If there is a firewall, let TCP port {port} through");
        } else {
            println!(
                "From other networks, use this network's public address or a domain name instead,\n\
                 and forward TCP port {port} to this device"
            );
        }
        return Ok(());
    }
    if config.server.is_none() {
        return Ok(());
    }
    if !config.internet {
        println!("It isn't used while internet is off");
        return Ok(());
    }
    let network = Network::join(&config);
    let waiting = || println!("Waiting for a yes on the server");
    match network.server.look(true, &AtomicBool::new(false), waiting) {
        Ok(Some((name, _))) => println!("Connected to {name}"),
        Ok(None) => println!(
            "The server said no. To let this device in, run there: quickfs register {}",
            config.id
        ),
        Err(e) => println!("It doesn't work yet: {e}"),
    }
    Ok(())
}

/// Takes back everything that waits on the server for a device.
fn cancel_pending(device: &str) -> Result<()> {
    let config = Config::open()?;
    let id = match config.find_device(device) {
        Ok(device) => device.id,
        Err(e) => device.parse().map_err(|_| e)?,
    };
    let network = Network::join(&config);
    let pending: Vec<_> = config.pending()?.into_iter().filter(|p| p.to == id).collect();
    if pending.is_empty() {
        return Err(format!("Nothing is pending for {device}").into());
    }
    for Pending { letter, what, .. } in pending {
        network.server.forget(letter)?;
        println!("Took back {what}");
    }
    Ok(())
}

fn add(target: &str, name: &str) -> Result<()> {
    let config = Config::open()?;
    let network = Network::join(&config);
    let (id, address, found) = match parse_target(target) {
        Ok((id, address)) => (id, address, None),
        Err(_) => {
            let peer = nearby(&network, &config, target)?;
            (peer.id, None, Some(peer.name))
        }
    };
    let named = !name.is_empty();
    let name = if named { name.to_string() } else { found.unwrap_or_else(|| id.to_string()) };
    let mut device = Device { id, address, name };

    let cancel = AtomicBool::new(false);
    let mut channel = match send::connect(&config, &network, &device, &cancel) {
        Ok(channel) => channel,
        Err(_) => {
            config.save_device(device.clone())?;
            println!(
                "Saved {}, but it isn't reachable right now. Double-check the ID if it should be",
                device.name
            );
            return Ok(());
        }
    };
    if !named && !channel.peer_name.is_empty() {
        device.name = channel.peer_name.clone();
    }
    let name = device.name.clone();
    match channel.ask(&cancel, || println!("Waiting for a yes on {name}"))? {
        Some(true) => {
            config.save_device(device)?;
            println!("Saved {name}. You can send files to it now");
            Ok(())
        }
        _ => Err(format!("{name} said no").into()),
    }
}

/// Finds a device on this network by name.
fn nearby(network: &Network, config: &Config, name: &str) -> Result<Peer> {
    let deadline = Instant::now() + Duration::from_secs(3);
    let name = name.to_lowercase();
    loop {
        let mut found = network.peers();
        found.retain(|peer| peer.id != config.id && peer.name.to_lowercase() == name);
        match found.len() {
            0 if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            0 => {
                return Err(format!("\"{name}\" isn't an ID or the name of a device nearby").into());
            }
            1 => return Ok(found.remove(0)),
            _ => {
                return Err(format!(
                    "More than one device nearby is called \"{name}\", use its ID instead"
                )
                .into());
            }
        }
    }
}

/// Turns an ID, or the name of a saved or nearby device, into both.
fn identify(config: &Config, device: &str) -> Result<(DeviceId, String)> {
    if let Ok(saved) = config.find_device(device) {
        return Ok((saved.id, saved.name));
    }
    if let Ok(id) = device.parse::<DeviceId>() {
        return Ok((id, id.to_string()));
    }
    let peer = nearby(&Network::join(config), config, device)?;
    Ok((peer.id, peer.name))
}

fn list() -> Result<()> {
    let config = Config::open()?;
    let network = Network::join(&config);
    let started = Instant::now();
    let server = network.server.is_on().then(|| {
        let looked = network.server.look(false, &AtomicBool::new(false), || {});
        looked.map_err(|e| e.to_string())
    });
    let view = match &server {
        Some(Ok(Some((_, view)))) => view.clone(),
        _ => Default::default(),
    };
    // This tells the server that it can forget about them, which takes a moment.
    let settled = network.server.settled(&view);
    std::thread::sleep(Duration::from_millis(1500).saturating_sub(started.elapsed()));
    let saved = config.devices()?;
    let away = saved.iter().map(|d| d.id).filter(|id| network.addresses(*id).is_empty());
    let reachable = network.internet.reachable(away);
    let mut peers = network.peers();
    peers.retain(|peer| peer.id != config.id && !saved.iter().any(|d| d.id == peer.id));
    let name = |id: DeviceId| {
        let saved = saved.iter().find(|d| d.id == id).map(|d| d.name.clone());
        saved.unwrap_or_else(|| id.to_string())
    };
    let pending = config.pending()?;
    let pending = pending
        .into_iter()
        .map(|p| (p.what, name(p.to), format!("pending...  {}", human_bytes(p.bytes))));
    let settled = settled.into_iter().map(|(p, delivered)| {
        (p.what, name(p.to), if delivered { "delivered".into() } else { "refused".into() })
    });
    let waiting: Vec<_> = pending.chain(settled).collect();

    let rows = saved.iter().map(|device| {
        let state = match (&device.address, network.addresses(device.id).is_empty()) {
            (_, false) => "online".to_string(),
            _ if reachable.contains(&device.id) => "online, over the internet".to_string(),
            _ if view.members.iter().any(|m| m.id == device.id && m.online) => {
                "online, through the server".to_string()
            }
            (Some(address), true) => format!("at {address}"),
            (None, true) => "offline".to_string(),
        };
        (device.name.clone(), device.id, state)
    });
    print_section("Saved", rows.collect());
    let peers = peers.into_iter().map(|peer| (peer.name, peer.id, String::new()));
    print_section("Also on this network", peers.collect());
    let allowed = config.allowed()?.into_iter();
    let allowed = allowed.map(|(id, name)| (name, id, String::new()));
    print_section("Allowed to send files here", allowed.collect());

    match server {
        None => {}
        Some(Err(e)) => println!("Server:\n  {e}"),
        Some(Ok(None)) => println!(
            "Server:\n  It doesn't know this device yet. Run there: quickfs register {}",
            config.id
        ),
        Some(Ok(Some((server, _)))) => {
            let others = view.members.iter().filter(|m| m.id != config.id);
            let rows = others.map(|m| {
                let state = if m.online { "online" } else { "offline" };
                (m.name.clone(), m.id, state.to_string())
            });
            print_section(&format!("Devices on the server {server}"), rows.collect());
        }
    }
    if !waiting.is_empty() {
        print_section("Left on the server", waiting);
    }
    Ok(())
}

fn print_section(title: &str, rows: Vec<(String, impl std::fmt::Display, String)>) {
    println!("{title}:");
    let width = rows.iter().map(|(name, ..)| name.chars().count()).max().unwrap_or(0);
    for (name, id, state) in &rows {
        println!("{}", format!("  {name:width$}  {id}  {state}").trim_end());
    }
    if rows.is_empty() {
        println!("  none");
    }
}

fn send_files(device: &str, paths: &[PathBuf]) -> Result<ExitCode> {
    let config = Config::open()?;
    let device = config.find_device(device)?;
    let network = Network::join(&config);
    let mut line = StatusLine::new();
    let cancel = AtomicBool::new(false);
    let mut started = None;
    let result = send::send(&config, &network, &device, paths, &cancel, |status| match status {
        Status::Waiting => line.say(&format!("Waiting for a yes on {}", device.name)),
        Status::Posting => {
            line.say(&format!("{} is offline. Asking the server to keep the files", device.name))
        }
        Status::Sending { done, total, file } => {
            started.get_or_insert_with(Instant::now);
            line.progress(done, total, file);
        }
    });
    line.clear();
    let sent = result?;

    for path in &sent.skipped {
        eprintln!("Skipped {}", printable(&path.display().to_string()));
    }
    let done = if sent.skipped.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    if sent.pending {
        println!(
            "{} is offline. {} ({}) {} pending on the server until that changes",
            device.name,
            files(sent.files),
            human_bytes(sent.bytes),
            if sent.files == 1 { "is" } else { "are" },
        );
        return Ok(done);
    }
    let seconds = started.map_or(0.0, |t| t.elapsed().as_secs_f64()).max(0.001);
    println!(
        "Sent {} ({}) to {} at {}/s",
        files(sent.files),
        human_bytes(sent.bytes),
        device.name,
        human_bytes((sent.bytes as f64 / seconds) as u64)
    );
    Ok(done)
}

fn receive_files(config: Config) -> Result<()> {
    // Better to hear about this now than when the first file arrives.
    std::fs::create_dir_all(&config.downloads)
        .map_err(|e| format!("Can't use {}: {e}", config.downloads.display()))?;
    let (id, name, folder) = (config.id, config.name.clone(), config.downloads.clone());
    let network = Network::join(&config);
    let console = Arc::new(Console::new(config.clone()));
    let handler = {
        let console = console.clone();
        move |transfer, event| console.handle(transfer, event)
    };
    receive::start(config.clone(), &network, Arc::new(handler))?;
    println!("Ready to receive into {}", folder.display());
    println!("Other devices see this one as {name}, ID {id}");
    if config.role == Role::Server {
        println!(
            "It's a server. Others can use it with the address {id}@{}",
            own_address(&config).0
        );
    }
    std::thread::spawn({
        let console = console.clone();
        move || console.answer_questions()
    });
    let mut shown = client::Status::Off;
    loop {
        network.follow(&config.latest());
        let status = network.server.status();
        if status != shown && config.latest().role == Role::Client {
            let text = match &status {
                client::Status::Connected(name) => Some(format!("Connected to the server {name}")),
                client::Status::Waiting => Some("Waiting for a yes on the server".into()),
                client::Status::Refused => {
                    Some(format!("The server said no. Run there: quickfs register {id}"))
                }
                client::Status::Failed(e) => Some(format!("Not connected to the server: {e}")),
                client::Status::Off | client::Status::Connecting => None,
            };
            if let Some(text) = text {
                console.say(&text);
                shown = status;
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

struct Question {
    transfer: u64,
    name: String,
    id: DeviceId,
    wants: Wants,
    answer: mpsc::Sender<bool>,
}

struct ConsoleState {
    line: StatusLine,
    /// Who is sending, and how much.
    transfers: HashMap<u64, (String, u64)>,
    /// The first one is on screen.
    questions: VecDeque<Question>,
    /// False if there is nobody to answer questions.
    interactive: bool,
    /// Who was turned away because of that.
    turned_away: HashSet<DeviceId>,
}

/// What `quickfs receive` shows and asks.
struct Console {
    config: Config,
    state: Mutex<ConsoleState>,
    asked: Condvar,
}

impl Console {
    fn new(config: Config) -> Self {
        let state = ConsoleState {
            line: StatusLine::new(),
            transfers: HashMap::new(),
            questions: VecDeque::new(),
            interactive: stdin().is_terminal(),
            turned_away: HashSet::new(),
        };
        Self { config, state: Mutex::new(state), asked: Condvar::new() }
    }

    fn say(&self, what: &str) {
        let mut state = self.state.lock().unwrap();
        state.line.clear();
        println!("{what}");
        state.ask();
    }

    fn handle(&self, transfer: u64, event: Event) {
        let mut state = self.state.lock().unwrap();
        let state = &mut *state;
        match event {
            Event::Asked { id, name, wants, answer } => {
                state.line.clear();
                if !state.interactive {
                    if state.turned_away.insert(id) {
                        let command = match wants {
                            Wants::Send => "allow",
                            Wants::Server => "register",
                        };
                        println!("Refused {name}. To let it in, run: quickfs {command} {id}");
                    }
                    // Files that wait on the server stay there without an answer.
                    if wants == Wants::Server {
                        let _ = answer.send(false);
                    }
                    return;
                }
                state.questions.push_back(Question { transfer, name, id, wants, answer });
                if state.questions.len() == 1 {
                    state.ask();
                }
                self.asked.notify_all();
            }
            Event::Withdrawn => {
                let shown = state.questions.front().is_some_and(|q| q.transfer == transfer);
                state.questions.retain(|q| q.transfer != transfer);
                if shown {
                    println!("\nNever mind, it gave up");
                    state.ask();
                }
            }
            Event::Started { from, total, .. } => {
                state.transfers.insert(transfer, (from, total));
            }
            Event::Progress { done } => {
                if let Some((from, total)) = state.transfers.get(&transfer)
                    && state.questions.is_empty()
                {
                    state.line.progress(done, *total, &format!("from {from}"));
                }
            }
            Event::Finished { saved, bytes } => {
                state.line.clear();
                let (from, _) = state.transfers.remove(&transfer).unwrap_or_default();
                for path in saved {
                    println!("{}", printable(&path.display().to_string()));
                }
                println!("Received {} from {from}", human_bytes(bytes));
            }
            Event::Failed { reason } => {
                state.line.clear();
                let (from, _) = state.transfers.remove(&transfer).unwrap_or_default();
                eprintln!("Transfer from {from} stopped: {reason}");
            }
            Event::Settled { pending, delivered } => {
                state.line.clear();
                let name = match self.config.find_device(&pending.to.to_string()) {
                    Ok(device) => device.name,
                    Err(_) => pending.to.to_string(),
                };
                let did = if delivered { "received" } else { "refused" };
                println!("{name} {did} {}", pending.what);
                state.ask();
            }
        }
    }

    /// Reads answers for as long as there is someone typing them. Only reads
    /// while there is a question, so that `quickfs receive &` keeps running.
    fn answer_questions(&self) {
        loop {
            let state = self.state.lock().unwrap();
            let state = self.asked.wait_while(state, |s| s.questions.is_empty()).unwrap();
            drop(state);

            let mut line = String::new();
            let read = stdin().read_line(&mut line).unwrap_or(0);
            let yes = matches!(line.trim().to_lowercase().as_str(), "y" | "yes");
            let mut state = self.state.lock().unwrap();
            state.interactive = read > 0;
            if read == 0 {
                // Dropping the questions refuses them.
                state.questions.clear();
                return;
            }
            // Gone if the device gave up while the answer was being typed.
            if let Some(question) = state.questions.pop_front() {
                let _ = question.answer.send(yes);
            }
            state.ask();
        }
    }
}

impl ConsoleState {
    fn ask(&self) {
        if let Some(Question { name, id, wants, .. }) = self.questions.front() {
            let what = match wants {
                Wants::Send => "send files to this device",
                Wants::Server => "use this device as its server",
            };
            print!("Allow {name} ({id}) to {what}? [y/N] ");
            let _ = std::io::stdout().flush();
        }
    }
}

fn files(count: u64) -> String {
    if count == 1 { "1 file".into() } else { format!("{count} files") }
}

/// One line that keeps being redrawn, if there is a terminal to draw on.
struct StatusLine {
    enabled: bool,
    drawn: Option<Instant>,
}

impl StatusLine {
    fn new() -> Self {
        Self { enabled: stderr().is_terminal() && understands_escapes(), drawn: None }
    }

    fn say(&mut self, what: &str) {
        if self.enabled {
            self.drawn = Some(Instant::now());
            eprint!("\r\x1b[K{what}");
            let _ = stderr().flush();
        }
    }

    fn progress(&mut self, done: u64, total: u64, what: &str) {
        const BAR: usize = 24;
        if self.drawn.is_some_and(|t| t.elapsed() < Duration::from_millis(100)) {
            return;
        }
        let part = done as f64 / total.max(1) as f64;
        let filled = (part * BAR as f64) as usize;
        // Green for what's done, grey for the rest.
        let bar =
            format!("\x1b[32m{}\x1b[90m{}\x1b[0m", "━".repeat(filled), "━".repeat(BAR - filled));
        // Keep to one line on a standard width terminal.
        let what: String = printable(what).chars().take(30).collect();
        let percent = (part * 100.0) as u32;
        self.say(&format!("{bar} {percent:3}% of {}  {what}", human_bytes(total)));
    }

    fn clear(&mut self) {
        if self.drawn.take().is_some() {
            eprint!("\r\x1b[K");
        }
    }
}

#[cfg(not(windows))]
fn understands_escapes() -> bool {
    true
}

/// Older Windows consoles only understand colors and such when told to.
#[cfg(windows)]
fn understands_escapes() -> bool {
    use std::os::windows::io::AsRawHandle;
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 4;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleMode(console: *mut std::ffi::c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(console: *mut std::ffi::c_void, mode: u32) -> i32;
    }
    let console = stderr().as_raw_handle();
    let mut mode = 0;
    // SAFETY: the handle is open for as long as the program runs, and `mode`
    // outlives the call that writes to it.
    unsafe {
        GetConsoleMode(console, &mut mode) != 0
            && SetConsoleMode(console, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0
    }
}
