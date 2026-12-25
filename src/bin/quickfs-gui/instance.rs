//! Opening QuickFS while it already runs brings the running one to the front.
//! That's also the way back to it on desktops without a tray.
//!
//! The first one writes down where it listens, on this computer only, and a
//! secret, so that others who can connect to it can't do anything.

use quickfs::Result;
use quickfs::config::Config;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

const PATIENCE: Duration = Duration::from_secs(1);

fn file(config: &Config) -> PathBuf {
    config.folder().join("window")
}

/// Asks a QuickFS that is already running to come to the front, unless this
/// one was `quiet` itself. False if there is none.
pub fn hand_over(config: &Config, quiet: bool) -> bool {
    let ask = || -> Result<bool> {
        let text = fs::read_to_string(file(config))?;
        let (port, secret) = text.trim().split_once(' ').ok_or("Broken file")?;
        let address = (Ipv4Addr::LOCALHOST, port.parse()?).into();
        let mut stream = TcpStream::connect_timeout(&address, PATIENCE)?;
        stream.set_read_timeout(Some(PATIENCE))?;
        let_forward();
        writeln!(stream, "{secret} {}", if quiet { "quiet" } else { "show" })?;
        let mut answer = String::new();
        stream.take(16).read_to_string(&mut answer)?;
        Ok(answer == "ok\n")
    };
    ask().unwrap_or(false)
}

/// Windows only lets a new window come to the front if the program that is
/// there now agrees.
pub fn let_forward() {
    #[cfg(windows)]
    // SAFETY: this takes any number.
    unsafe {
        AllowSetForegroundWindow(u32::MAX);
    }
}

/// Makes room for another QuickFS that is about to start.
pub fn leave(config: &Config) {
    let _ = fs::remove_file(file(config));
}

/// Calls `show` from another thread whenever someone opens QuickFS again.
pub fn listen(config: &Config, show: impl Fn() + Send + 'static) -> Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let mut secret = [0; 16];
    getrandom::fill(&mut secret)?;
    let secret: String = secret.iter().map(|byte| format!("{byte:02x}")).collect();
    let path = file(config);
    let _ = fs::remove_file(&path);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    writeln!(options.open(path)?, "{} {secret}", listener.local_addr()?.port())?;

    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            };
            let _ = stream.set_read_timeout(Some(PATIENCE));
            let mut line = String::new();
            let _ = BufReader::new((&stream).take(100)).read_line(&mut line);
            if let Some(wish) = line.trim().strip_prefix(&secret) {
                let _ = stream.write_all(b"ok\n");
                if wish == " show" {
                    show();
                }
            }
        }
    });
    Ok(())
}

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn AllowSetForegroundWindow(process: u32) -> i32;
}
