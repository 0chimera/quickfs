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
        // Windows only lets the program in front hand that over.
        #[cfg(windows)]
        // SAFETY: this takes any number.
        unsafe {
            AllowSetForegroundWindow(u32::MAX);
        }
        writeln!(stream, "{secret} {}", if quiet { "quiet" } else { "show" })?;
        let mut answer = String::new();
        stream.take(16).read_to_string(&mut answer)?;
        Ok(answer == "ok\n")
    };
    ask().unwrap_or(false)
}

/// Puts the window above all others, for when someone just asked for it.
/// Elsewhere, showing it does that already.
#[cfg_attr(not(windows), expect(unused_variables))]
pub fn to_front(window: &fltk::window::Window) {
    #[cfg(windows)]
    {
        use fltk::prelude::WindowExt;
        let handle = window.raw_handle().cast();
        // Not moved, not resized, not activated.
        const AS_IT_IS: u32 = 0x13;
        // SAFETY: the window is this thread's own and has been shown.
        unsafe {
            // Windows may refuse this one, even without saying so.
            SetForegroundWindow(handle);
            for above in [TOPMOST, NOT_TOPMOST] {
                SetWindowPos(handle, above, 0, 0, 0, 0, AS_IT_IS);
            }
        }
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
    fn SetForegroundWindow(window: *mut std::ffi::c_void) -> i32;
    fn SetWindowPos(
        window: *mut std::ffi::c_void,
        above: isize,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        flags: u32,
    ) -> i32;
}

#[cfg(windows)]
const TOPMOST: isize = -1;
#[cfg(windows)]
const NOT_TOPMOST: isize = -2;
