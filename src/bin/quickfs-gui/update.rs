//! Replacing QuickFS with a newer version.
//!
//! Every release on GitHub has a file that says which version it is, and what
//! the SHA-256 of each download is. Everything goes through HTTPS, and nothing
//! is replaced before the new program was checked and has run once.

use quickfs::Result;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const RELEASES: &str = "https://github.com/0chimera/quickfs/releases";
/// Where people can get it themselves.
pub const PAGE: &str = "https://github.com/0chimera/quickfs/releases/latest";

/// Tells the new QuickFS that the old one may not be gone yet.
pub const RESTARTED: &str = "--restarted";
pub const IN_FRONT: &str = "--in-front";

/// What the download for this system is called. Others have to update by hand.
const DOWNLOAD: Option<&str> = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some("QuickFS-linux-x86_64.tar.gz")
} else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
    Some("QuickFS-linux-arm64.tar.gz")
} else if cfg!(target_os = "macos") {
    Some("QuickFS-macos.tar.gz")
} else if cfg!(all(windows, target_arch = "x86_64")) {
    Some("QuickFS-windows-x86_64.zip")
} else {
    None
};
const MAX_SIZE: u64 = 500 << 20;
/// Next to the program, so that moving files from there can't fail halfway.
const WORKPLACE: &str = ".quickfs-new-";
const EXE: &str = std::env::consts::EXE_SUFFIX;

#[derive(Clone, PartialEq, Debug)]
pub struct Release {
    pub version: String,
    url: String,
    sha256: String,
}

/// What happens on the way to the new version.
#[derive(Debug)]
pub enum News {
    Found(Release),
    /// In percent.
    Progress(u64),
    /// The program that is new now.
    Installed(PathBuf),
    /// Why, and what to try again.
    Failed(String, Release),
}

/// Looks for a version newer than this one.
pub fn check() -> Result<Option<Release>> {
    let Some(download) = DOWNLOAD else { return Ok(None) };
    let releases = releases();
    let mut text = String::new();
    get(&format!("{releases}/latest/download/update.txt"))?
        .take(1 << 16)
        .read_to_string(&mut text)?;
    let current = env!("CARGO_PKG_VERSION");
    Ok(newer(&text, download, current).map(|(version, sha256)| Release {
        url: format!("{releases}/download/v{version}/{download}"),
        version,
        sha256,
    }))
}

/// Tests can bring their own releases.
fn releases() -> String {
    std::env::var("QUICKFS_RELEASES").unwrap_or_else(|_| RELEASES.into())
}

/// The version `update.txt` is about and the hash of a download, if it's newer.
fn newer(text: &str, download: &str, current: &str) -> Option<(String, String)> {
    let mut version = None;
    let mut hash = None;
    for line in text.lines() {
        match line.split_whitespace().collect::<Vec<_>>()[..] {
            ["version", what] => version = Some(what),
            [sha256, file] if file == download => hash = Some(sha256.to_lowercase()),
            _ => {}
        }
    }
    let version = version?;
    (numbers(version)? > numbers(current)?).then(|| Some((version.into(), hash?))).flatten()
}

fn numbers(version: &str) -> Option<[u32; 3]> {
    let parts: Option<Vec<u32>> = version.split('.').map(|part| part.parse().ok()).collect();
    parts?.try_into().ok()
}

fn get(url: &str) -> Result<reqwest::blocking::Response> {
    // Only fails if there is one already.
    #[allow(deprecated, reason = "iroh uses it too, and a second one would be big")]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = reqwest::blocking::Client::builder()
        .user_agent("QuickFS")
        .https_only(!url.starts_with("http://127.0.0.1:"))
        // For each step, not for the whole download.
        .timeout(Duration::from_secs(30))
        .build()?;
    Ok(client.get(url).send()?.error_for_status()?)
}

/// Downloads a release and puts it where this program is, which goes on running.
/// Returns what to start instead of it.
pub fn install(release: &Release, progress: impl FnMut(u64)) -> Result<PathBuf> {
    let program = std::env::current_exe()?;
    if program.to_string_lossy().contains("/AppTranslocation/") {
        return Err("Move QuickFS into your Applications folder first".into());
    }
    let (folder, app) = home_of(&program);
    let workplace = folder.join(format!("{WORKPLACE}{}", std::process::id()));
    let _ = fs::remove_dir_all(&workplace);
    fs::create_dir(&workplace)
        .map_err(|_| format!("QuickFS may not change {}", folder.display()))?;
    let done = download(release, &workplace, progress)
        .and_then(|archive| unpack(&archive, &workplace))
        .and_then(|new| {
            try_out(&new, &release.version)?;
            replace(&new, &folder, &workplace.join("old"))
        });
    if let Err(e) = done {
        let _ = fs::remove_dir_all(&workplace);
        return Err(e);
    }
    // What's left goes away with the next start: Windows doesn't delete
    // programs that are running.
    Ok(app.unwrap_or(program))
}

/// The folder QuickFS is in, and the app if that's what is running on a Mac.
fn home_of(program: &Path) -> (PathBuf, Option<PathBuf>) {
    let bundle = program.ancestors().nth(3);
    let app = bundle.filter(|path| path.extension().is_some_and(|end| end == "app"));
    let inside = app.unwrap_or(program);
    (inside.parent().unwrap_or(Path::new(".")).into(), app.map(Path::to_path_buf))
}

fn download(release: &Release, to: &Path, mut progress: impl FnMut(u64)) -> Result<PathBuf> {
    let mut response = get(&release.url)?;
    let total = response.content_length().unwrap_or(0).max(1);
    let path = to.join("download");
    let mut file = File::create(&path)?;
    let (mut hash, mut buffer) = (Sha256::new(), vec![0; 1 << 16]);
    let (mut done, mut shown) = (0, None);
    loop {
        let n = response.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        done += n as u64;
        if done > MAX_SIZE {
            return Err("The new version is suspiciously big".into());
        }
        hash.update(&buffer[..n]);
        file.write_all(&buffer[..n])?;
        let percent = (done * 100 / total).min(100);
        if shown.replace(percent) != Some(percent) {
            progress(percent);
        }
    }
    file.sync_all()?;
    let sha256: String = hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    if sha256 != release.sha256 {
        return Err("The new version arrived broken".into());
    }
    Ok(path)
}

/// Returns the folder everything in the archive is in.
fn unpack(archive: &Path, to: &Path) -> Result<PathBuf> {
    let to = to.join("new");
    fs::create_dir(&to)?;
    // Windows has one as well, which also knows zip files. Others in the path
    // may not.
    let tar = match std::env::var_os("SystemRoot") {
        Some(windows) if cfg!(windows) => PathBuf::from(windows).join("System32").join("tar.exe"),
        _ => "tar".into(),
    };
    let mut command = Command::new(tar);
    // For the administrator, it would keep the owner from where it was packed.
    command.args(cfg!(target_os = "linux").then_some("--no-same-owner"));
    let output = quietly(command.arg("-xf").arg(archive).arg("-C").arg(&to))?;
    if !output.status.success() {
        return Err("Can't unpack the new version".into());
    }
    let folder = fs::read_dir(&to)?.next().ok_or("The new version is empty")??;
    Ok(folder.path())
}

/// Not every system can run every program, and better to find out now.
fn try_out(new: &Path, version: &str) -> Result<()> {
    let output = quietly(Command::new(new.join(format!("quickfs{EXE}"))).arg("--version"));
    match output {
        Ok(output) if output.stdout.trim_ascii() == format!("quickfs {version}").as_bytes() => {
            Ok(())
        }
        _ => Err("The new version doesn't run on this system".into()),
    }
}

fn quietly(command: &mut Command) -> std::io::Result<std::process::Output> {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(command, CREATE_NO_WINDOW);
    }
    command.stdin(std::process::Stdio::null()).output()
}

/// Puts everything new in the place of what is in `folder` already, and that
/// into `old`. Either all of it, or nothing.
fn replace(new: &Path, folder: &Path, old: &Path) -> Result<()> {
    fs::create_dir_all(old)?;
    let mut moved = Vec::new();
    let mut step = |from: PathBuf, to: PathBuf| {
        let result = fs::rename(&from, &to);
        if result.is_ok() {
            moved.push((from, to));
        }
        result
    };
    let mut all = || -> Result<()> {
        for entry in fs::read_dir(new)? {
            let entry = entry?;
            let place = folder.join(entry.file_name());
            // People may have kept only some of it, or put the rest elsewhere.
            if place.exists() {
                step(place.clone(), old.join(entry.file_name()))?;
                step(entry.path(), place)?;
            }
        }
        Ok(())
    };
    let result = all();
    if result.is_err() {
        for (from, to) in moved.iter().rev() {
            let _ = fs::rename(to, from);
        }
    }
    result
}

/// Removes what an update left behind.
pub fn tidy() {
    let Ok(program) = std::env::current_exe() else { return };
    let files = fs::read_dir(home_of(&program).0).into_iter().flatten().flatten();
    for file in files.filter(|file| file.file_name().to_string_lossy().starts_with(WORKPLACE)) {
        let _ = fs::remove_dir_all(file.path());
    }
}

/// Starts the new version. This one has to end right after.
/// `in_front` says whether its window belongs there, if it isn't `hidden`.
pub fn start(program: &Path, hidden: bool, in_front: bool) -> Result<()> {
    let mut command;
    if program.is_dir() {
        // An app, which should start like any other.
        command = Command::new("/usr/bin/open");
        command.arg("-n").args(hidden.then_some("-g")).arg(program).arg("--args");
    } else {
        command = Command::new(program);
    }
    command.arg(RESTARTED).args(hidden.then_some(crate::startup::QUIET));
    command.args(in_front.then_some(IN_FRONT));
    command.spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_newer_versions_count() {
        let text = "version 0.10.0\nAB12  a.zip\ncd34  b.zip\n";
        let found = |current| newer(text, "a.zip", current);
        assert_eq!(found("0.9.3"), Some(("0.10.0".into(), "ab12".into())));
        assert_eq!(found("0.10.0"), None);
        assert_eq!(found("1.0.0"), None);
        assert_eq!(newer(text, "c.zip", "0.9.3"), None);
        assert_eq!(newer("version ../../x\nab a.zip", "a.zip", "0.9.3"), None);
        assert_eq!(newer("<html>", "a.zip", "0.9.3"), None);
    }

    #[test]
    fn everything_is_replaced_or_nothing() {
        let root = std::env::temp_dir().join(format!("quickfs-replace-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (new, folder) = (root.join("new"), root.join("folder"));
        for path in [&new, &folder] {
            fs::create_dir_all(path.join("QuickFS.app")).unwrap();
        }
        for name in ["quickfs", "quickfs-gui", "QuickFS.app/part", "extra"] {
            fs::write(new.join(name), "new").unwrap();
        }
        for name in ["quickfs", "quickfs-gui", "QuickFS.app/part", "mine"] {
            fs::write(folder.join(name), "old").unwrap();
        }
        let read = |name| fs::read_to_string(folder.join(name)).unwrap();

        // There's no room for the old app, whatever was moved before it.
        let old = root.join("old");
        fs::create_dir_all(old.join("QuickFS.app/taken")).unwrap();
        assert!(replace(&new, &folder, &old).is_err());
        for name in ["quickfs", "quickfs-gui", "QuickFS.app/part"] {
            assert_eq!(read(name), "old");
        }
        assert!(new.join("quickfs").exists() && new.join("quickfs-gui").exists());
        fs::remove_dir_all(&old).unwrap();

        replace(&new, &folder, &old).unwrap();
        for name in ["quickfs", "quickfs-gui", "QuickFS.app/part"] {
            assert_eq!(read(name), "new");
        }
        assert_eq!(read("mine"), "old");
        assert!(!folder.join("extra").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn apps_are_replaced_as_a_whole() {
        let home = |path: &str| home_of(Path::new(path));
        assert_eq!(home("/opt/QuickFS/quickfs-gui"), ("/opt/QuickFS".into(), None));
        assert_eq!(
            home("/Applications/QuickFS.app/Contents/MacOS/quickfs-gui"),
            ("/Applications".into(), Some("/Applications/QuickFS.app".into()))
        );
    }
}
