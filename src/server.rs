//! What a device does when it acts as a server: it connects the devices
//! registered with it, and keeps files for the ones that are offline.
//!
//! It can't read any of that. Two devices that are connected talk through it as
//! if it was a cable, and letters are encrypted for the device they are for.

use crate::Result;
use crate::config::{Config, Member, Role};
use crate::id::DeviceId;
use crate::letters::{LetterId, Letters, State};
use crate::receive::{Answer, Event, Gate, REPORT_BYTES, REPORT_INTERVAL, Wants};
use crate::wire::{ANSWER_TIMEOUT, Channel, Kind, short_name};
use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

/// How often changes are looked for that nothing here told about.
const TICK: Duration = Duration::from_secs(2);
const PING_INTERVAL: Duration = Duration::from_secs(20);
/// A device that is silent for this long counts as offline.
const SILENCE: Duration = Duration::from_secs(60);
/// How long a device has to pick up when another one calls.
const RING_TIMEOUT: Duration = Duration::from_secs(8);
/// Letters one device may have waiting.
const MAX_LETTERS: usize = 500;
/// Devices listed in a [`View`], which has to fit in one message.
const MAX_MEMBERS: usize = 200;

/// What a server tells a device about.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct View {
    /// The server, and the devices registered with it. That includes the one
    /// that is told.
    pub members: Vec<Seen>,
    /// Letters waiting for the device.
    pub inbox: Vec<LetterId>,
    /// Letters from the device.
    pub outbox: Vec<(LetterId, State)>,
}

/// A registered device as others see it.
#[derive(Clone, PartialEq, Debug)]
pub struct Seen {
    pub id: DeviceId,
    pub name: String,
    pub online: bool,
}

impl View {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend((self.members.len() as u16).to_be_bytes());
        for Seen { id, name, online } in &self.members {
            let name = short_name(name);
            out.extend(id.as_bytes());
            out.extend([*online as u8, name.len() as u8]);
            out.extend(name.as_bytes());
        }
        out.extend((self.inbox.len() as u16).to_be_bytes());
        out.extend(self.inbox.iter().flat_map(|id| id.0));
        out.extend((self.outbox.len() as u16).to_be_bytes());
        for (id, state) in &self.outbox {
            out.extend(id.0);
            out.push(*state as u8);
        }
        out
    }

    pub fn decode(mut bytes: &[u8]) -> Option<Self> {
        fn take<'a>(bytes: &mut &'a [u8], len: usize) -> Option<&'a [u8]> {
            let (taken, rest) = bytes.split_at_checked(len)?;
            *bytes = rest;
            Some(taken)
        }
        fn count(bytes: &mut &[u8]) -> Option<usize> {
            Some(u16::from_be_bytes(take(bytes, 2)?.try_into().ok()?) as usize)
        }
        let bytes = &mut bytes;
        let mut view = Self::default();
        for _ in 0..count(bytes)? {
            let id = DeviceId::from_bytes(take(bytes, 12)?)?;
            let online = take(bytes, 1)?[0] != 0;
            let len = take(bytes, 1)?[0];
            let name = String::from_utf8_lossy(take(bytes, len.into())?);
            view.members.push(Seen { id, name: crate::printable(&name), online });
        }
        for _ in 0..count(bytes)? {
            view.inbox.push(LetterId(take(bytes, 16)?.try_into().ok()?));
        }
        for _ in 0..count(bytes)? {
            let id = LetterId(take(bytes, 16)?.try_into().ok()?);
            view.outbox.push((id, State::from_byte(take(bytes, 1)?[0])?));
        }
        Some(view)
    }
}

enum Push {
    /// Something changed, so there may be a new [`View`].
    Changed,
    Ring(u64),
}

struct Session {
    number: u64,
    push: mpsc::Sender<Push>,
}

struct CallWaiting {
    called: DeviceId,
    pick_up: mpsc::Sender<TcpStream>,
}

pub struct Server {
    config: Config,
    letters: Letters,
    gate: Gate,
    online: Mutex<HashMap<DeviceId, Session>>,
    calls: Mutex<HashMap<u64, CallWaiting>>,
}

impl Server {
    pub(crate) fn new(config: Config) -> Self {
        let letters = Letters::new(config.letters.clone());
        letters.clean();
        Self {
            config,
            letters,
            gate: Gate::default(),
            online: Mutex::default(),
            calls: Mutex::default(),
        }
    }

    /// True for messages that only a server understands.
    pub(crate) fn understands(kind: Kind) -> bool {
        use Kind::*;
        matches!(kind, Join | Look | Call | Take | Post | Collect | Forget)
    }

    /// Does what a device asked for with its first message.
    pub(crate) fn serve(
        &self,
        mut channel: Channel,
        kind: Kind,
        body: &[u8],
        emit: &dyn Fn(Event),
    ) -> Result<()> {
        let ask = matches!(kind, Kind::Join | Kind::Look) && body == [1];
        if !self.admits(&mut channel, ask, emit)? {
            return channel.send(Kind::No, &[]);
        }
        let device = || DeviceId::from_bytes(body).ok_or("Broken device ID");
        let letter = || Ok::<_, crate::Error>(LetterId(body.try_into()?));
        match kind {
            Kind::Join => {
                channel.send(Kind::Yes, &[])?;
                self.keep_informed(channel)
            }
            Kind::Look => {
                channel.send(Kind::Yes, &[])?;
                channel.send(Kind::View, &self.view(channel.peer).encode())
            }
            Kind::Call => self.call(channel, device()?),
            Kind::Take => self.take(channel, u64::from_be_bytes(body.try_into()?)),
            Kind::Post => self.post(channel, device()?),
            Kind::Collect => self.collect(channel, letter()?),
            Kind::Forget => self.forget(channel, letter()?),
            _ => Err("Not for a server".into()),
        }
    }

    fn admits(&self, channel: &mut Channel, ask: bool, emit: &dyn Fn(Event)) -> Result<bool> {
        let id = channel.peer;
        // The server uses itself like any other device does.
        if id == self.config.id {
            return Ok(true);
        }
        let known = self.config.members()?.into_iter().any(|member| member.id == id);
        let name = match channel.peer_name.trim() {
            "" => id.to_string(),
            name => name.to_string(),
        };
        if !known {
            if !ask {
                return Ok(false);
            }
            match self.gate.ask(channel, &name, Wants::Server, emit) {
                Answer::Yes => {}
                Answer::No => return Ok(false),
                Answer::None => return Err("Nobody answered".into()),
            }
        }
        self.config.save_member(Member { id, key: Some(channel.peer_key), name })?;
        Ok(true)
    }

    /// Stays connected with a device for as long as it's online.
    fn keep_informed(&self, mut channel: Channel) -> Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);

        let (push, pushes) = mpsc::channel();
        let (id, number) = (channel.peer, NEXT.fetch_add(1, Ordering::Relaxed));
        // Replaces a connection that died without telling.
        self.online.lock().unwrap().insert(id, Session { number, push });
        self.changed();
        let result = self.inform(&mut channel, &pushes);
        {
            let mut online = self.online.lock().unwrap();
            if online.get(&id).is_some_and(|session| session.number == number) {
                online.remove(&id);
            }
        }
        self.changed();
        result
    }

    fn inform(&self, channel: &mut Channel, pushes: &mpsc::Receiver<Push>) -> Result<()> {
        let mut last = None;
        let (mut heard, mut pinged) = (Instant::now(), Instant::now());
        loop {
            let view = self.view(channel.peer);
            if last.as_ref() != Some(&view) {
                channel.send(Kind::View, &view.encode())?;
                last = Some(view);
            }
            match pushes.recv_timeout(TICK) {
                Ok(Push::Ring(call)) => channel.send(Kind::Ring, &call.to_be_bytes())?,
                Ok(Push::Changed) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            }
            while channel.has_incoming()? {
                match channel.receive()? {
                    (Kind::Ping, _) => heard = Instant::now(),
                    _ => return Err("Unexpected message".into()),
                }
            }
            if heard.elapsed() > SILENCE {
                return Err("It went silent".into());
            }
            if pinged.elapsed() > PING_INTERVAL {
                channel.send(Kind::Ping, &[])?;
                pinged = Instant::now();
            }
            let id = channel.peer;
            if id != self.config.id && !self.config.members()?.iter().any(|m| m.id == id) {
                return Err("It isn't registered anymore".into());
            }
            if self.config.latest().role != Role::Server {
                return Err("This isn't a server anymore".into());
            }
        }
    }

    /// Makes sure every device hears about a change.
    fn changed(&self) {
        for session in self.online.lock().unwrap().values() {
            let _ = session.push.send(Push::Changed);
        }
    }

    fn view(&self, id: DeviceId) -> View {
        let mut members = self.config.members().unwrap_or_default();
        members.truncate(MAX_MEMBERS);
        let members = {
            let online = self.online.lock().unwrap();
            let seen =
                |m: Member| Seen { online: online.contains_key(&m.id), id: m.id, name: m.name };
            let me = Seen { id: self.config.id, name: self.config.current_name(), online: true };
            std::iter::once(me).chain(members.into_iter().map(seen)).collect()
        };
        let letters = self.letters.list();
        let waiting = letters.iter().filter(|l| l.to == id && l.state == State::Pending);
        View {
            members,
            inbox: waiting.map(|l| l.id).take(MAX_LETTERS).collect(),
            outbox: letters
                .iter()
                .filter(|l| l.from == id)
                .map(|l| (l.id, l.state))
                .take(MAX_LETTERS)
                .collect(),
        }
    }

    /// Connects two devices, and passes everything on until one hangs up.
    fn call(&self, mut channel: Channel, called: DeviceId) -> Result<()> {
        let Some(other) = self.ring(called)? else {
            channel.abort("That device is offline");
            return Ok(());
        };
        channel.send(Kind::Yes, &[])?;
        splice(&channel.into_stream()?, &other)
    }

    /// Asks a device to connect to a caller. `None` if it's offline.
    fn ring(&self, called: DeviceId) -> Result<Option<TcpStream>> {
        let mut call = [0; 8];
        getrandom::fill(&mut call)?;
        let call = u64::from_be_bytes(call);
        let (pick_up, picked_up) = mpsc::channel();
        self.calls.lock().unwrap().insert(call, CallWaiting { called, pick_up });
        let rung = match self.online.lock().unwrap().get(&called) {
            Some(session) => session.push.send(Push::Ring(call)).is_ok(),
            None => false,
        };
        let stream = if rung { picked_up.recv_timeout(RING_TIMEOUT).ok() } else { None };
        self.calls.lock().unwrap().remove(&call);
        Ok(stream)
    }

    fn take(&self, mut channel: Channel, call: u64) -> Result<()> {
        let waiting = {
            let mut calls = self.calls.lock().unwrap();
            let mine = calls.get(&call).is_some_and(|call| call.called == channel.peer);
            if mine { calls.remove(&call) } else { None }
        };
        let waiting = waiting.ok_or("Nobody is calling")?;
        channel.send(Kind::Yes, &[])?;
        waiting.pick_up.send(channel.into_stream()?).map_err(|_| "The caller hung up".into())
    }

    /// Takes a letter for a device that is offline.
    fn post(&self, mut channel: Channel, to: DeviceId) -> Result<()> {
        let member = self.config.members()?.into_iter().find(|member| member.id == to);
        let Some(key) = member.and_then(|member| member.key) else {
            channel
                .abort("That device never connected to this server, so it can't keep files for it");
            return Ok(());
        };
        let from = channel.peer;
        if self.letters.list().iter().filter(|letter| letter.from == from).count() >= MAX_LETTERS {
            channel.abort("Too much is already waiting on the server");
            return Ok(());
        }
        let mut draft = match self.letters.create(from, to) {
            Ok(draft) => draft,
            Err(e) => {
                channel.abort(&format!("The server can't store files: {e}"));
                return Ok(());
            }
        };
        channel.send(Kind::Yes, &[&key[..], &draft.id.0].concat())?;

        let mut arrived = 0u64;
        let mut reported = (Instant::now(), 0);
        loop {
            let stored = match channel.receive()? {
                (Kind::Data, data) => {
                    arrived += data.len() as u64;
                    draft.write(data)
                }
                (Kind::End, _) => break,
                // The sender changed its mind.
                (Kind::Abort, _) => return Ok(()),
                _ => Err("Unexpected message".into()),
            };
            if let Err(e) = stored {
                channel.abort(&format!("The server can't store files: {e}"));
                return Ok(());
            }
            if reported.0.elapsed() > REPORT_INTERVAL || arrived >= reported.1 + REPORT_BYTES {
                reported = (Instant::now(), arrived);
                channel.send(Kind::Progress, &arrived.to_be_bytes())?;
            }
        }
        if let Err(e) = draft.finish() {
            channel.abort(&format!("The server can't store files: {e}"));
            return Ok(());
        }
        let result = channel.send(Kind::Saved, &[]);
        self.changed();
        result
    }

    /// Hands a letter to the device it's for.
    fn collect(&self, mut channel: Channel, id: LetterId) -> Result<()> {
        let letter = self.letters.find(id).filter(|l| l.to == channel.peer);
        let Some(letter) = letter.filter(|l| l.state == State::Pending) else {
            channel.abort("That's not on the server anymore");
            return Ok(());
        };
        let mut file = self.letters.open(&letter)?;
        // The beginning says who it's from. The rest follows once someone there
        // agreed to have it.
        let head = file.read(&mut channel.data_buffer()[..4096])?;
        channel.send_data(head)?;
        match channel.answer(&AtomicBool::new(false), || {})? {
            Some(true) => {}
            _ => {
                self.letters.settle(&letter, State::Refused)?;
                self.changed();
                return Ok(());
            }
        }
        let mut checked = Instant::now();
        loop {
            let read = match file.read(channel.data_buffer()) {
                Ok(0) => break,
                Ok(read) => read,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => {
                    channel.abort(&format!("The server can't read its files: {e}"));
                    return Ok(());
                }
            };
            channel.send_data(read)?;
            // It only speaks up when something is wrong. Then the letter stays.
            if checked.elapsed() > Duration::from_millis(50) {
                checked = Instant::now();
                if channel.has_incoming()? {
                    return Err("It didn't take the letter".into());
                }
            }
        }
        channel.send(Kind::End, &[])?;
        if let (Kind::Saved, _) = channel.receive()? {
            self.letters.settle(&letter, State::Delivered)?;
            self.changed();
        }
        Ok(())
    }

    fn forget(&self, mut channel: Channel, id: LetterId) -> Result<()> {
        if let Some(letter) = self.letters.find(id).filter(|l| l.from == channel.peer) {
            self.letters.remove(&letter)?;
        }
        channel.send(Kind::Yes, &[])?;
        self.changed();
        Ok(())
    }
}

/// Takes a device off the list. What was waiting for it goes back to being just
/// the sender's.
pub fn unregister(config: &Config, id: DeviceId) -> Result<()> {
    config.remove_member(id)?;
    let letters = Letters::new(config.letters.clone());
    for letter in letters.list() {
        match letter.state {
            State::Pending if letter.to == id => letters.settle(&letter, State::Refused)?,
            // Nobody is left to tell.
            State::Delivered | State::Refused if letter.from == id => letters.remove(&letter)?,
            _ => {}
        }
    }
    Ok(())
}

/// Passes bytes on in both directions.
fn splice(one: &TcpStream, other: &TcpStream) -> Result<()> {
    for stream in [one, other] {
        // Nobody says anything while someone is being asked for permission.
        stream.set_read_timeout(Some(ANSWER_TIMEOUT + Duration::from_secs(30)))?;
        stream.set_write_timeout(Some(Duration::from_secs(60)))?;
    }
    std::thread::scope(|scope| {
        scope.spawn(|| pass_on(one, other));
        pass_on(other, one);
    });
    Ok(())
}

fn pass_on(mut from: &TcpStream, mut to: &TcpStream) {
    let mut buffer = vec![0; 128 << 10];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => {
                let _ = to.shutdown(Shutdown::Write);
                return;
            }
            Ok(read) if to.write_all(&buffer[..read]).is_ok() => {}
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            _ => break,
        }
    }
    let _ = from.shutdown(Shutdown::Both);
    let _ = to.shutdown(Shutdown::Both);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_survive_the_trip() {
        let id = |n: u8| DeviceId::from_public_key(&[n]);
        let view = View {
            members: vec![
                Seen { id: id(1), name: "Désk PC".into(), online: true },
                Seen { id: id(2), name: String::new(), online: false },
            ],
            inbox: vec![LetterId([7; 16])],
            outbox: vec![(LetterId([8; 16]), State::Pending), (LetterId([9; 16]), State::Refused)],
        };
        let bytes = view.encode();
        assert_eq!(View::decode(&bytes), Some(view));
        assert_eq!(View::decode(&bytes[..bytes.len() - 1]), None);
        assert_eq!(View::decode(&View::default().encode()), Some(View::default()));

        let name = "x".repeat(300);
        let member = |n| Seen { id: id(n), name: name.clone(), online: true };
        let full = View {
            members: (0..MAX_MEMBERS).map(|n| member(n as u8)).collect(),
            inbox: vec![LetterId([7; 16]); MAX_LETTERS],
            outbox: vec![(LetterId([7; 16]), State::Pending); MAX_LETTERS],
        };
        assert!(full.encode().len() <= crate::wire::MAX_DATA);
    }
}
