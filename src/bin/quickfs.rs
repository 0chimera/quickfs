//! The command line version of QuickFS.

use quickfs::config::{Config, Device, parse_target};
use quickfs::discovery::{Network, Peer};
use quickfs::id::DeviceId;
use quickfs::receive::{self, Event};
use quickfs::send::{self, Status};
use quickfs::{Result, human_bytes, printable};
use std::collections::{HashMap, VecDeque};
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
        ["set", key, value] => {
            // Relative folders would depend on where QuickFS is started.
            let absolute = std::path::absolute(value).unwrap_or_default();
            let value = if *key == "folder" { &absolute.to_string_lossy() } else { *value };
            Config::open()?.set(key, value)?;
            println!("Set {key} to {value}");
        }
        _ => {
            eprintln!("{HELP}");
            return Ok(ExitCode::from(2));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn add(target: &str, name: &str) -> Result<()> {
    let config = Config::open()?;
    let network = Network::join(config.internet);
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
    let peer = nearby(&Network::join(config.internet), config, device)?;
    Ok((peer.id, peer.name))
}

fn list() -> Result<()> {
    let config = Config::open()?;
    let network = Network::join(config.internet);
    std::thread::sleep(Duration::from_millis(1500));
    let saved = config.devices()?;
    let away = saved.iter().map(|d| d.id).filter(|id| network.addresses(*id).is_empty());
    let reachable = network.internet.reachable(away);
    let mut peers = network.peers();
    peers.retain(|peer| peer.id != config.id && !saved.iter().any(|d| d.id == peer.id));
    let allowed = config.allowed()?;

    let saved = saved.into_iter().map(|device| {
        let state = match (&device.address, network.addresses(device.id).is_empty()) {
            (_, false) => "online".to_string(),
            _ if reachable.contains(&device.id) => "online, over the internet".to_string(),
            (Some(address), true) => format!("at {address}"),
            (None, true) => "offline".to_string(),
        };
        (device.name, device.id, state)
    });
    print_section("Saved", saved.collect());
    let peers = peers.into_iter().map(|peer| (peer.name, peer.id, String::new()));
    print_section("Also on this network", peers.collect());
    let allowed = allowed.into_iter().map(|(id, name)| (name, id, String::new()));
    print_section("Allowed to send files here", allowed.collect());
    Ok(())
}

fn print_section(title: &str, rows: Vec<(String, DeviceId, String)>) {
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
    let network = Network::join(config.internet);
    let mut line = StatusLine::new();
    let cancel = AtomicBool::new(false);
    let mut started = None;
    let result = send::send(&config, &network, &device, paths, &cancel, |status| match status {
        Status::Waiting => line.say(&format!("Waiting for a yes on {}", device.name)),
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
    let seconds = started.map_or(0.0, |t| t.elapsed().as_secs_f64()).max(0.001);
    println!(
        "Sent {} ({}) to {} at {}/s",
        files(sent.files),
        human_bytes(sent.bytes),
        device.name,
        human_bytes((sent.bytes as f64 / seconds) as u64)
    );
    Ok(if sent.skipped.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn receive_files(config: Config) -> Result<()> {
    // Better to hear about this now than when the first file arrives.
    std::fs::create_dir_all(&config.downloads)
        .map_err(|e| format!("Can't use {}: {e}", config.downloads.display()))?;
    let (id, name, folder) = (config.id, config.name.clone(), config.downloads.clone());
    let network = Network::join(config.internet);
    let console = Arc::new(Console::new());
    let handler = {
        let console = console.clone();
        move |transfer, event| console.handle(transfer, event)
    };
    receive::start(config.clone(), &network, Arc::new(handler))?;
    println!("Ready to receive into {}", folder.display());
    println!("Other devices see this one as {name}, ID {id}");
    std::thread::spawn(move || console.answer_questions());
    loop {
        std::thread::sleep(Duration::from_secs(2));
        network.internet.switch(config.latest().internet);
    }
}

struct Question {
    transfer: u64,
    name: String,
    id: DeviceId,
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
}

/// What `quickfs receive` shows and asks.
struct Console {
    state: Mutex<ConsoleState>,
    asked: Condvar,
}

impl Console {
    fn new() -> Self {
        let state = ConsoleState {
            line: StatusLine::new(),
            transfers: HashMap::new(),
            questions: VecDeque::new(),
            interactive: stdin().is_terminal(),
        };
        Self { state: Mutex::new(state), asked: Condvar::new() }
    }

    fn handle(&self, transfer: u64, event: Event) {
        let mut state = self.state.lock().unwrap();
        let state = &mut *state;
        match event {
            Event::Asked { id, name, answer } => {
                state.line.clear();
                if !state.interactive {
                    println!("Refused {name}. To let it in, run: quickfs allow {id}");
                    let _ = answer.send(false);
                    return;
                }
                state.questions.push_back(Question { transfer, name, id, answer });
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
        if let Some(Question { name, id, .. }) = self.questions.front() {
            print!("Allow {name} ({id}) to send files to this device? [y/N] ");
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
