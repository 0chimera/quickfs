//! Starting QuickFS when the user logs in. The system keeps track of whether it
//! does, and people can change that there as well, so there's no setting.

use quickfs::Result;
use std::path::PathBuf;

/// Tells QuickFS to start without its window.
pub const QUIET: &str = "--background";

/// QuickFS may have been moved since this was switched on.
pub fn refresh() {
    if system::is_on() {
        let _ = system::switch_on();
    }
}

pub fn is_on() -> bool {
    system::is_on()
}

pub fn switch(on: bool) -> Result<()> {
    if on { system::switch_on() } else { system::switch_off() }
}

/// Leaves a file alone that is right already: macOS tells the user about changes.
#[cfg(unix)]
fn write(file: &std::path::Path, text: &str) -> Result<()> {
    if std::fs::read_to_string(file).is_ok_and(|old| old == text) {
        return Ok(());
    }
    std::fs::create_dir_all(file.parent().unwrap())?;
    Ok(std::fs::write(file, text)?)
}

/// This program, as text that can go into a file.
fn program() -> Result<String> {
    let path: PathBuf = std::env::current_exe()?;
    // Linux still knows a program by its old name after it was replaced.
    if !path.exists() {
        return Err("QuickFS was moved. Start it again first".into());
    }
    Ok(path
        .into_os_string()
        .into_string()
        .map_err(|_| "QuickFS is in a folder with a broken name")?)
}

#[cfg(target_os = "linux")]
mod system {
    use super::*;
    use std::fs;

    fn file() -> Result<PathBuf> {
        let folder = dirs::config_dir().ok_or("Can't find your config folder")?;
        Ok(folder.join("autostart").join("quickfs.desktop"))
    }

    pub fn is_on() -> bool {
        let text = file().and_then(|file| Ok(fs::read_to_string(file)?));
        // Desktops switch it off like this.
        let off =
            |line: &str| matches!(line.trim(), "Hidden=true" | "X-GNOME-Autostart-enabled=false");
        text.is_ok_and(|text| !text.lines().any(off))
    }

    pub fn switch_on() -> Result<()> {
        let program = quoted(&program()?);
        write(
            &file()?,
            &format!(
                "[Desktop Entry]\nType=Application\nName=QuickFS\n\
                 Comment=Receive files from your other devices\n\
                 Exec={program} {QUIET}\nIcon=quickfs\nTerminal=false\n"
            ),
        )
    }

    pub fn switch_off() -> Result<()> {
        Ok(fs::remove_file(file()?)?)
    }

    /// As the Desktop Entry Specification wants it: quoted once for the command
    /// line, and once more for the file.
    fn quoted(path: &str) -> String {
        let mut text = String::from("\"");
        for c in path.chars() {
            match c {
                '"' | '`' | '$' => text.extend(["\\\\", &c.to_string()]),
                '\\' => text.push_str("\\\\\\\\"),
                '%' => text.push_str("%%"),
                _ => text.push(c),
            }
        }
        text + "\""
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn odd_paths_are_quoted() {
            assert_eq!(super::quoted("/opt/Quick FS/quickfs-gui"), "\"/opt/Quick FS/quickfs-gui\"");
            assert_eq!(super::quoted(r#"/a"b$c\d%e"#), r#""/a\\"b\\$c\\\\d%%e""#);
        }
    }
}

#[cfg(target_os = "macos")]
mod system {
    use super::*;
    use std::fs;

    const NAME: &str = "app.quickfs.desktop";

    fn file() -> Result<PathBuf> {
        let home = dirs::home_dir().ok_or("Can't find your home folder")?;
        Ok(home.join("Library/LaunchAgents").join(format!("{NAME}.plist")))
    }

    pub fn is_on() -> bool {
        file().is_ok_and(|file| file.exists())
    }

    pub fn switch_on() -> Result<()> {
        let program = program()?;
        // Programs that were just downloaded run from a copy that goes away.
        if program.contains("/AppTranslocation/") {
            return Err("Move QuickFS into your Applications folder first".into());
        }
        // Opening the app like the Finder does makes it the same app for macOS.
        let command = match program.split_once(".app/Contents/") {
            Some((app, _)) => {
                vec!["/usr/bin/open".into(), "-g".into(), format!("{app}.app"), "--args".into()]
            }
            None => vec![program],
        };
        let words: String = command
            .iter()
            .map(String::as_str)
            .chain([QUIET])
            .map(|word| format!("<string>{}</string>", escaped(word)))
            .collect();
        write(
            &file()?,
            &format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
                 \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                 <plist version=\"1.0\"><dict>\n\
                 <key>Label</key><string>{NAME}</string>\n\
                 <key>AssociatedBundleIdentifiers</key><string>{NAME}</string>\n\
                 <key>ProgramArguments</key><array>{words}</array>\n\
                 <key>RunAtLoad</key><true/>\n\
                 </dict></plist>\n"
            ),
        )
    }

    pub fn switch_off() -> Result<()> {
        Ok(fs::remove_file(file()?)?)
    }

    fn escaped(text: &str) -> String {
        text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    }
}

#[cfg(windows)]
mod system {
    use super::*;
    use windows_registry::CURRENT_USER;

    const NAME: &str = "QuickFS";
    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    /// Where the Task Manager remembers what was switched off there.
    const APPROVED: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

    pub fn is_on() -> bool {
        let approved = CURRENT_USER.open(APPROVED).and_then(|key| key.get_bytes(NAME));
        let off = approved.is_ok_and(|bytes| bytes.first().is_some_and(|first| first % 2 == 1));
        !off && CURRENT_USER.open(RUN).and_then(|key| key.get_string(NAME)).is_ok()
    }

    pub fn switch_on() -> Result<()> {
        let command = format!("\"{}\" {QUIET}", program()?);
        CURRENT_USER.create(RUN)?.set_string(NAME, command)?;
        if let Ok(key) = CURRENT_USER.options().write().open(APPROVED) {
            // Usually it isn't there.
            let _ = key.remove_value(NAME);
        }
        Ok(())
    }

    pub fn switch_off() -> Result<()> {
        Ok(CURRENT_USER.create(RUN)?.remove_value(NAME)?)
    }
}

#[cfg(test)]
mod tests {
    /// Uses the real place, so this is only for computers nobody uses.
    #[test]
    #[ignore = "changes what starts with this computer"]
    fn it_can_be_switched_on_and_off() {
        assert!(!super::is_on());
        super::switch(true).unwrap();
        assert!(super::is_on());
        super::refresh();
        assert!(super::is_on());
        super::switch(false).unwrap();
        assert!(!super::is_on());
    }
}
