//! Files that wait on a server for a device that is offline.
//!
//! The sender encrypts them for the receiver, so a letter is just bytes to the
//! server. Everything it knows is in the file name: who it is for, who it is
//! from, its ID, and what became of it.

use crate::Result;
use crate::config::{hex, read_hex};
use crate::id::DeviceId;
use std::fmt;
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

/// Starts with the time, so letters sort by age.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct LetterId(pub [u8; 16]);

impl LetterId {
    fn new() -> Result<Self> {
        let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
        let mut id = [0; 16];
        id[..8].copy_from_slice(&time.to_be_bytes());
        getrandom::fill(&mut id[8..])?;
        Ok(Self(id))
    }

    /// When it was posted, in seconds of Unix time.
    pub fn time(&self) -> u64 {
        let (time, _) = self.0.split_first_chunk().unwrap();
        u64::from_be_bytes(*time) / 1000
    }
}

impl fmt::Display for LetterId {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&hex(&self.0))
    }
}

impl FromStr for LetterId {
    type Err = crate::Error;

    fn from_str(text: &str) -> Result<Self> {
        read_hex(text).map(Self).ok_or_else(|| "Broken letter ID".into())
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
#[repr(u8)]
pub enum State {
    Pending = 0,
    /// Kept without the content until the sender knows.
    Delivered = 1,
    /// The receiver didn't want it. Also kept until the sender knows.
    Refused = 2,
}

impl State {
    const ALL: [(Self, &str); 3] =
        [(Self::Pending, "letter"), (Self::Delivered, "delivered"), (Self::Refused, "refused")];

    pub fn from_byte(byte: u8) -> Option<Self> {
        Self::ALL.iter().map(|(state, _)| *state).find(|state| *state as u8 == byte)
    }

    fn extension(self) -> &'static str {
        Self::ALL[self as usize].1
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Letter {
    pub id: LetterId,
    pub from: DeviceId,
    pub to: DeviceId,
    pub state: State,
    pub size: u64,
}

/// All letters on this server.
#[derive(Clone)]
pub struct Letters {
    folder: PathBuf,
}

impl Letters {
    pub fn new(folder: PathBuf) -> Self {
        Self { folder }
    }

    /// Oldest first.
    pub fn list(&self) -> Vec<Letter> {
        let entries = fs::read_dir(&self.folder).into_iter().flatten().flatten();
        let mut letters: Vec<_> = entries
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let (name, extension) = name.split_once('.')?;
                let mut parts = name.split('_');
                Some(Letter {
                    to: parts.next()?.parse().ok()?,
                    from: parts.next()?.parse().ok()?,
                    id: parts.next()?.parse().ok()?,
                    state: State::ALL.iter().find(|(_, e)| *e == extension)?.0,
                    size: entry.metadata().ok()?.len(),
                })
            })
            .collect();
        letters.sort_by_key(|letter| letter.id);
        letters
    }

    pub fn find(&self, id: LetterId) -> Option<Letter> {
        self.list().into_iter().find(|letter| letter.id == id)
    }

    pub fn create(&self, from: DeviceId, to: DeviceId) -> Result<Draft> {
        fs::create_dir_all(&self.folder)?;
        let id = LetterId::new()?;
        let letter = Letter { id, from, to, state: State::Pending, size: 0 };
        let path = self.path(&letter);
        let temporary = path.with_extension("part");
        Ok(Draft { id, file: Some(File::create_new(&temporary)?), temporary, path })
    }

    pub fn open(&self, letter: &Letter) -> Result<File> {
        Ok(File::open(self.path(letter))?)
    }

    /// Drops the content, but remembers what became of the letter.
    pub fn settle(&self, letter: &Letter, state: State) -> Result<()> {
        let settled = self.path(&Letter { state, ..letter.clone() });
        fs::rename(self.path(letter), &settled)?;
        File::create(settled)?;
        Ok(())
    }

    pub fn remove(&self, letter: &Letter) -> Result<()> {
        Ok(fs::remove_file(self.path(letter))?)
    }

    /// Removes what a crash left half finished.
    pub fn clean(&self) {
        for entry in fs::read_dir(&self.folder).into_iter().flatten().flatten() {
            if entry.path().extension().is_some_and(|e| e == "part") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    fn path(&self, letter: &Letter) -> PathBuf {
        let Letter { id, from, to, state, .. } = letter;
        self.folder.join(format!("{to}_{from}_{id}.{}", state.extension()))
    }
}

/// A letter that is still arriving. Vanishes unless it's finished.
pub struct Draft {
    pub id: LetterId,
    file: Option<File>,
    temporary: PathBuf,
    path: PathBuf,
}

impl Draft {
    pub fn write(&mut self, data: &[u8]) -> Result<()> {
        Ok(self.file.as_mut().ok_or("Already finished")?.write_all(data)?)
    }

    pub fn finish(mut self) -> Result<()> {
        // The sender may delete its copy as soon as it hears that this worked.
        self.file.take().ok_or("Already finished")?.sync_all()?;
        Ok(fs::rename(&self.temporary, &self.path)?)
    }
}

impl Drop for Draft {
    fn drop(&mut self) {
        // Windows can't delete a file that is still open.
        self.file = None;
        let _ = fs::remove_file(&self.temporary);
    }
}
