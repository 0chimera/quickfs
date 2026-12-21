//! The command line version of QuickFS.

use quickfs::config::{Config, Device, parse_target};
use quickfs::discovery::Network;
use quickfs::receive::{self, Event};
use quickfs::{Result, human_bytes, printable, send};
use std::io::{IsTerminal, Write, stderr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const HELP: &str = "\
QuickFS sends files of any size straight to another device on your network.

  quickfs id                       Show this device's ID
  quickfs receive                  Accept files until you press Ctrl+C
  quickfs add <ID> [name]          Save a device
  quickfs send <device> <path>...  Send files or folders to a saved device
  quickfs list                     Show saved devices
  quickfs remove <device>          Forget a device
  quickfs set <setting> <value>    Change name, folder (for received files) or port

<device> is a saved name or ID. If a device can't be found on its own, for
example over a VPN, add its address to the ID: quickfs add <ID>@192.168.1.20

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
    let (id, address) = parse_target(target)?;
    let named = !name.is_empty();
    let name = if named { name.to_string() } else { id.to_string() };
    let mut device = Device { id, address, name };
    config.save_device(device.clone())?;

    match send::connect(&config, &Network::join(), &device) {
        Ok(channel) => {
            if !named && !channel.peer_name.is_empty() {
                device.name = channel.peer_name.clone();
                config.save_device(device.clone())?;
            }
            println!("Saved {}", device.name);
        }
        Err(_) => println!(
            "Saved {}, but it isn't reachable right now. Double-check the ID if it should be",
            device.name
        ),
    }
    Ok(())
}

fn list() -> Result<()> {
    let devices = Config::open()?.devices()?;
    if devices.is_empty() {
        println!("No saved devices yet. Add one with: quickfs add <ID>");
        return Ok(());
    }
    let network = Network::join();
    std::thread::sleep(Duration::from_millis(1500));
    let width = devices.iter().map(|d| d.name.chars().count()).max().unwrap_or(0);
    for device in devices {
        let state = match (&device.address, network.addresses(device.id).is_empty()) {
            (_, false) => "online".to_string(),
            (Some(address), true) => format!("at {address}"),
            (None, true) => "offline".to_string(),
        };
        println!("{:width$}  {}  {state}", device.name, device.id);
    }
    Ok(())
}

fn send_files(device: &str, paths: &[PathBuf]) -> Result<ExitCode> {
    let config = Config::open()?;
    let device = config.find_device(device)?;
    let mut line = StatusLine::new();
    let cancel = AtomicBool::new(false);
    let mut started = None;
    let result = send::send(&config, &Network::join(), &device, paths, &cancel, |p| {
        started.get_or_insert_with(Instant::now);
        line.progress(p.done, p.total, p.file);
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
    let network = Network::join();
    let active = Mutex::new((StatusLine::new(), std::collections::HashMap::new()));
    let handler = move |transfer, event| {
        let mut active = active.lock().unwrap();
        let (line, transfers) = &mut *active;
        match event {
            Event::Started { from, total, .. } => {
                transfers.insert(transfer, (from, total));
            }
            Event::Progress { done } => {
                if let Some((from, total)) = transfers.get(&transfer) {
                    line.progress(done, *total, &format!("from {from}"));
                }
            }
            Event::Finished { saved, bytes } => {
                line.clear();
                let (from, _) = transfers.remove(&transfer).unwrap_or_default();
                for path in saved {
                    println!("{}", printable(&path.display().to_string()));
                }
                println!("Received {} from {from}", human_bytes(bytes));
            }
            Event::Failed { reason } => {
                line.clear();
                let (from, _) = transfers.remove(&transfer).unwrap_or_default();
                eprintln!("Transfer from {from} stopped: {reason}");
            }
        }
    };
    let (id, folder) = (config.id, config.downloads.clone());
    receive::start(config, &network, Arc::new(handler))?;
    println!("Ready to receive into {}", folder.display());
    println!("This device's ID is {id}");
    loop {
        std::thread::park();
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
        Self { enabled: stderr().is_terminal(), drawn: None }
    }

    fn progress(&mut self, done: u64, total: u64, what: &str) {
        let recent = self.drawn.is_some_and(|t| t.elapsed() < Duration::from_millis(100));
        if !self.enabled || recent {
            return;
        }
        self.drawn = Some(Instant::now());
        let percent = (done as f64 / total.max(1) as f64 * 100.0) as u32;
        // Keep to one line on a standard width terminal.
        let what: String = printable(what).chars().take(40).collect();
        eprint!("\r\x1b[K{percent:3}%  {} of {}  {what}", human_bytes(done), human_bytes(total));
        let _ = stderr().flush();
    }

    fn clear(&mut self) {
        if self.drawn.take().is_some() {
            eprint!("\r\x1b[K");
        }
    }
}
