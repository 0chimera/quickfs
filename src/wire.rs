//! The encrypted channel between two devices.
//!
//! Noise `XX` over TCP. Both sides prove their ID during the handshake. What a
//! device may do after that is up to the receiver: see [`crate::receive`].

use crate::config::Config;
use crate::id::DeviceId;
use crate::{Result, printable};
use snow::{Builder, HandshakeState, TransportState};
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const PATTERN: &str = "Noise_XX_25519_ChaChaPoly_SHA256";
const PROLOGUE: &[u8] = b"quickfs/2";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a transfer may stall before it counts as dead.
const STALL_TIMEOUT: Duration = Duration::from_secs(60);
/// How long someone has to answer when a device asks for permission.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(120);

/// Largest message Noise allows, and what fits in it next to the 16 byte tag.
const MAX_FRAME: usize = 65535;
const MAX_MESSAGE: usize = MAX_FRAME - 16;
/// Most file content one [`Kind::Data`] message carries.
pub const MAX_DATA: usize = MAX_MESSAGE - 1;

#[derive(Clone)]
pub struct Keypair {
    pub private: [u8; 32],
    pub public: [u8; 32],
}

impl Keypair {
    pub fn generate() -> Result<Self> {
        let pair = Builder::new(PATTERN.parse()?).generate_keypair()?;
        Ok(Self {
            private: pair.private.as_slice().try_into()?,
            public: pair.public.as_slice().try_into()?,
        })
    }
}

/// First byte of every message after the handshake.
#[derive(Clone, Copy, PartialEq, Debug)]
#[repr(u8)]
pub enum Kind {
    /// Sender: may I send you files? Answered with `Yes` or `No`.
    Ask = b'A',
    /// Sender: file count and total bytes about to be sent. Also answered.
    Offer = b'O',
    /// Sender: a file or folder; its content follows as `Data`.
    File = b'F',
    /// Sender: a piece of the current file.
    Data = b'D',
    /// Sender: that was everything.
    End = b'E',
    /// Receiver: go ahead.
    Yes = b'Y',
    /// Receiver: this device isn't allowed to send files here.
    No = b'N',
    /// Receiver: everything is saved.
    Saved = b'S',
    /// Either side: giving up, with a reason to show the user.
    Abort = b'X',
}

impl Kind {
    fn from_byte(byte: u8) -> Result<Self> {
        use Kind::*;
        [Ask, Offer, File, Data, End, Yes, No, Saved, Abort]
            .into_iter()
            .find(|kind| *kind as u8 == byte)
            .ok_or_else(|| "The other device sent something this version doesn't understand".into())
    }
}

pub struct Channel {
    stream: TcpStream,
    noise: TransportState,
    /// Plaintext being sent or received; byte 0 is the [`Kind`].
    message: Vec<u8>,
    /// The same thing encrypted, with its length in front.
    frame: Vec<u8>,
    pub peer: DeviceId,
    pub peer_name: String,
}

impl Channel {
    /// Opens a channel as the sending side. Fails unless the other end proves
    /// it is `target`.
    pub fn connect(mut stream: TcpStream, me: &Config, target: DeviceId) -> Result<Self> {
        prepare(&stream)?;
        let mut noise = builder(me)?.build_initiator()?;
        write_handshake(&mut stream, &mut noise, b"")?;
        let peer_name = read_handshake(&mut stream, &mut noise)?;
        // Check before the last step, which tells the other side who we are.
        if remote_id(&noise)? != target {
            return Err("A different device answered".into());
        }
        write_handshake(&mut stream, &mut noise, short_name(&me.name).as_bytes())?;
        Self::finish(stream, noise, peer_name)
    }

    /// Opens a channel as the receiving side.
    pub fn accept(mut stream: TcpStream, me: &Config) -> Result<Self> {
        prepare(&stream)?;
        let mut noise = builder(me)?.build_responder()?;
        read_handshake(&mut stream, &mut noise)?;
        write_handshake(&mut stream, &mut noise, short_name(&me.name).as_bytes())?;
        let peer_name = read_handshake(&mut stream, &mut noise)?;
        Self::finish(stream, noise, peer_name)
    }

    fn finish(stream: TcpStream, noise: HandshakeState, peer_name: String) -> Result<Self> {
        stream.set_read_timeout(Some(STALL_TIMEOUT))?;
        stream.set_write_timeout(Some(STALL_TIMEOUT))?;
        Ok(Self {
            peer: remote_id(&noise)?,
            peer_name,
            stream,
            noise: noise.into_transport_mode()?,
            message: vec![0; MAX_MESSAGE],
            frame: vec![0; 2 + MAX_FRAME],
        })
    }

    /// Space for up to [`MAX_DATA`] bytes, sent by [`Self::send_data`].
    pub fn data_buffer(&mut self) -> &mut [u8] {
        &mut self.message[1..]
    }

    pub fn send_data(&mut self, len: usize) -> Result<()> {
        self.message[0] = Kind::Data as u8;
        self.send_message(1 + len)
    }

    pub fn send(&mut self, kind: Kind, body: &[u8]) -> Result<()> {
        if body.len() > MAX_DATA {
            return Err("Message is too long".into());
        }
        self.message[0] = kind as u8;
        self.message[1..=body.len()].copy_from_slice(body);
        self.send_message(1 + body.len())
    }

    fn send_message(&mut self, len: usize) -> Result<()> {
        let sealed = self.noise.write_message(&self.message[..len], &mut self.frame[2..])?;
        self.frame[..2].copy_from_slice(&(sealed as u16).to_be_bytes());
        self.stream.write_all(&self.frame[..2 + sealed]).map_err(lost)?;
        Ok(())
    }

    /// Waits for the next message.
    pub fn receive(&mut self) -> Result<(Kind, &[u8])> {
        let frame = read_frame(&mut self.stream, &mut self.frame).map_err(lost)?;
        let len = self.noise.read_message(frame, &mut self.message)?;
        let (kind, body) = self.message[..len].split_first().ok_or("Empty message")?;
        Ok((Kind::from_byte(*kind)?, body))
    }

    /// True if the other side sent something, or hung up. Never waits.
    pub fn has_incoming(&self) -> Result<bool> {
        self.stream.set_nonblocking(true)?;
        let peeked = self.stream.peek(&mut [0]);
        self.stream.set_nonblocking(false)?;
        Ok(!matches!(peeked, Err(e) if e.kind() == ErrorKind::WouldBlock))
    }

    /// Asks for permission to send files, now and in the future.
    pub fn ask(&mut self, cancel: &AtomicBool, waiting: impl FnOnce()) -> Result<Option<bool>> {
        self.send(Kind::Ask, &[])?;
        self.answer(cancel, waiting)
    }

    /// Waits until a person on the other side said yes or no. `waiting` is
    /// called if that takes more than a moment. `None` if `cancel` was set.
    pub fn answer(&mut self, cancel: &AtomicBool, waiting: impl FnOnce()) -> Result<Option<bool>> {
        let asked = Instant::now();
        let mut waiting = Some(waiting);
        while !self.has_incoming()? {
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            if asked.elapsed() > ANSWER_TIMEOUT {
                return Err(format!("{} didn't answer", self.peer_name).into());
            }
            if asked.elapsed() > Duration::from_millis(300)
                && let Some(waiting) = waiting.take()
            {
                waiting();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        match self.receive()? {
            (Kind::Yes, _) => Ok(Some(true)),
            (Kind::No, _) => Ok(Some(false)),
            (Kind::Abort, reason) => Err(format!(
                "The other device stopped: {}",
                printable(&String::from_utf8_lossy(reason))
            )
            .into()),
            _ => Err("The other device sent something unexpected".into()),
        }
    }

    /// Tells the other side why we're giving up, then makes sure it had a
    /// chance to read that: closing with unread data would discard it.
    pub fn abort(mut self, reason: &str) {
        let reason = &reason[..reason.floor_char_boundary(1000)];
        if self.send(Kind::Abort, reason.as_bytes()).is_err() {
            return;
        }
        let _ = self.stream.shutdown(std::net::Shutdown::Write);
        let _ = self.stream.set_read_timeout(Some(Duration::from_secs(2)));
        let give_up = Instant::now() + Duration::from_secs(10);
        while Instant::now() < give_up {
            if !matches!(self.stream.read(&mut self.frame), Ok(1..)) {
                break;
            }
        }
    }
}

fn prepare(stream: &TcpStream) -> Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    Ok(())
}

fn builder(me: &Config) -> Result<Builder<'_>> {
    Ok(Builder::new(PATTERN.parse()?).local_private_key(&me.key.private)?.prologue(PROLOGUE)?)
}

fn write_handshake(stream: &mut TcpStream, noise: &mut HandshakeState, body: &[u8]) -> Result<()> {
    let mut frame = [0; 1024];
    let len = noise.write_message(body, &mut frame[2..])?;
    frame[..2].copy_from_slice(&(len as u16).to_be_bytes());
    stream.write_all(&frame[..2 + len]).map_err(lost)?;
    Ok(())
}

fn read_handshake(stream: &mut TcpStream, noise: &mut HandshakeState) -> Result<String> {
    let mut frame = [0; 1024];
    let mut body = [0; 1024];
    let frame = read_frame(stream, &mut frame).map_err(lost)?;
    let len = noise.read_message(frame, &mut body)?;
    Ok(printable(&String::from_utf8_lossy(&body[..len])))
}

fn read_frame<'a>(stream: &mut TcpStream, buffer: &'a mut [u8]) -> std::io::Result<&'a [u8]> {
    let mut len = [0; 2];
    stream.read_exact(&mut len)?;
    let len = u16::from_be_bytes(len) as usize;
    if len > buffer.len() {
        return Err(ErrorKind::InvalidData.into());
    }
    stream.read_exact(&mut buffer[..len])?;
    Ok(&buffer[..len])
}

fn remote_id(noise: &HandshakeState) -> Result<DeviceId> {
    let key = noise.get_remote_static().ok_or("The other device has no key")?;
    Ok(DeviceId::from_public_key(key))
}

/// Device names have to fit in a handshake message and in an announcement.
pub fn short_name(name: &str) -> &str {
    &name[..name.floor_char_boundary(200)]
}

fn lost(error: std::io::Error) -> crate::Error {
    match error.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => "The other device stopped responding".into(),
        ErrorKind::UnexpectedEof
        | ErrorKind::BrokenPipe
        | ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted => "The connection was lost".into(),
        _ => error.into(),
    }
}
