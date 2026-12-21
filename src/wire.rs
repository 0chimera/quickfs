//! The encrypted channel between two devices.
//!
//! Noise `XX` over TCP, or over iroh for devices elsewhere. Both sides prove their
//! ID during the handshake. What a device may do after that is up to the receiver:
//! see [`crate::receive`].
//!
//! Files for a device that is offline go into a letter, which is a channel in one
//! direction only: see [`crate::letters`].

use crate::config::Config;
use crate::id::DeviceId;
use crate::internet;
use crate::{Result, printable};
use snow::{Builder, HandshakeState, TransportState};
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const PATTERN: &str = "Noise_XX_25519_ChaChaPoly_SHA256";
const PROLOGUE: &[u8] = b"quickfs/2";
/// For letters: encrypted for a device that isn't there to shake hands.
const LETTER_PATTERN: &str = "Noise_X_25519_ChaChaPoly_SHA256";
const LETTER_PROLOGUE: &[u8] = b"quickfs/2 letter";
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
    /// Receiver, over the internet only: how many bytes of data arrived so far.
    Progress = b'P',
    /// Receiver: everything is saved.
    Saved = b'S',
    /// Either side: giving up, with a reason to show the user.
    Abort = b'X',

    // Between a device and its server. The server answers each of the first
    // seven with `Yes`, or with `No` if the device isn't registered.
    /// I'm online, tell me what happens. Body: 1 to ask to be registered.
    Join = b'J',
    /// Just tell me how things are, once. Same body.
    Look = b'Q',
    /// Connect me to the device with this ID.
    Call = b'C',
    /// I'm the one you rang for this call.
    Take = b'T',
    /// Keep a letter for the device with this ID.
    Post = b'M',
    /// Give me the letter with this ID.
    Collect = b'G',
    /// Forget the letter with this ID, which I posted.
    Forget = b'W',
    /// Server: how things are now.
    View = b'V',
    /// Server: someone calls. Answered with `Take` on a new connection.
    Ring = b'R',
    /// Both: still here.
    Ping = b'I',
}

impl Kind {
    fn from_byte(byte: u8) -> Result<Self> {
        use Kind::*;
        let transfer = [Ask, Offer, File, Data, End, Yes, No, Progress, Saved, Abort];
        let server = [Join, Look, Call, Take, Post, Collect, Forget, View, Ring, Ping];
        transfer
            .into_iter()
            .chain(server)
            .find(|kind| *kind as u8 == byte)
            .ok_or_else(|| "The other device sent something this version doesn't understand".into())
    }
}

/// What carries a channel's bytes.
pub enum Link {
    Local(TcpStream),
    /// Through a server that passes everything on.
    Relayed(TcpStream),
    Internet(internet::Stream),
    /// A letter on its way to the server.
    Posting(Box<Envelope>),
    /// A letter coming from the server.
    Opening(Box<Envelope>),
}

/// Carries a letter as the `Data` of a channel to the server.
pub struct Envelope {
    outer: Channel,
    buffer: Vec<u8>,
    /// How much of the buffer was read.
    at: usize,
}

impl Envelope {
    fn new(outer: Channel) -> Box<Self> {
        Box::new(Self { outer, buffer: Vec::new(), at: 0 })
    }

    fn flush(&mut self) -> Result<()> {
        self.outer.send(Kind::Data, &self.buffer)?;
        self.buffer.clear();
        Ok(())
    }

    /// Fetches more to read. False at the end.
    fn refill(&mut self) -> Result<bool> {
        let (kind, body) = self.outer.receive()?;
        self.buffer.clear();
        self.at = 0;
        match kind {
            Kind::Data => self.buffer.extend_from_slice(body),
            Kind::End => return Ok(false),
            Kind::Abort => return Err(printable(&String::from_utf8_lossy(body)).into()),
            _ => return Err("The server sent something unexpected".into()),
        }
        Ok(true)
    }
}

impl From<TcpStream> for Link {
    fn from(stream: TcpStream) -> Self {
        Self::Local(stream)
    }
}

impl From<internet::Stream> for Link {
    fn from(stream: internet::Stream) -> Self {
        Self::Internet(stream)
    }
}

impl Link {
    fn set_timeout(&mut self, timeout: Duration) -> std::io::Result<()> {
        match self {
            Self::Local(stream) | Self::Relayed(stream) => {
                stream.set_read_timeout(Some(timeout))?;
                stream.set_write_timeout(Some(timeout))
            }
            Self::Internet(stream) => {
                stream.set_timeout(timeout);
                Ok(())
            }
            Self::Posting(letter) | Self::Opening(letter) => letter.outer.link.set_timeout(timeout),
        }
    }

    fn has_incoming(&mut self) -> std::io::Result<bool> {
        match self {
            Self::Local(stream) | Self::Relayed(stream) => {
                stream.set_nonblocking(true)?;
                let peeked = stream.peek(&mut [0]);
                stream.set_nonblocking(false)?;
                Ok(!matches!(peeked, Err(e) if e.kind() == ErrorKind::WouldBlock))
            }
            Self::Internet(stream) => Ok(stream.has_incoming()),
            Self::Posting(letter) | Self::Opening(letter) => letter.outer.link.has_incoming(),
        }
    }

    /// Nothing more will be written.
    fn finish(&mut self) {
        match self {
            Self::Local(stream) | Self::Relayed(stream) => drop(stream.shutdown(Shutdown::Write)),
            Self::Internet(stream) => stream.finish(),
            Self::Posting(letter) | Self::Opening(letter) => letter.outer.link.finish(),
        }
    }
}

impl Read for Link {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Local(stream) | Self::Relayed(stream) => stream.read(buffer),
            Self::Internet(stream) => stream.read(buffer),
            Self::Posting(_) => Err(ErrorKind::Unsupported.into()),
            Self::Opening(letter) => {
                while letter.at == letter.buffer.len() {
                    if !letter.refill().map_err(std::io::Error::other)? {
                        return Ok(0);
                    }
                }
                let read = (&letter.buffer[letter.at..]).read(buffer)?;
                letter.at += read;
                Ok(read)
            }
        }
    }
}

impl Write for Link {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Local(stream) | Self::Relayed(stream) => stream.write(buffer),
            Self::Internet(stream) => stream.write(buffer),
            Self::Posting(letter) => {
                let part = buffer.len().min(MAX_DATA - letter.buffer.len());
                letter.buffer.extend_from_slice(&buffer[..part]);
                if letter.buffer.len() == MAX_DATA {
                    letter.flush().map_err(std::io::Error::other)?;
                }
                Ok(part)
            }
            Self::Opening(_) => Err(ErrorKind::Unsupported.into()),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub struct Channel {
    link: Link,
    noise: TransportState,
    /// Plaintext being sent or received; byte 0 is the [`Kind`].
    message: Vec<u8>,
    /// The same thing encrypted, with its length in front.
    frame: Vec<u8>,
    pub peer: DeviceId,
    pub peer_key: [u8; 32],
    pub peer_name: String,
}

impl Channel {
    /// Opens a channel as the sending side. Fails unless the other end proves
    /// it is `target`, if there is one.
    pub fn connect(
        link: impl Into<Link>,
        me: &Config,
        target: impl Into<Option<DeviceId>>,
    ) -> Result<Self> {
        let mut link = prepare(link.into())?;
        let mut noise = builder(me)?.build_initiator()?;
        write_handshake(&mut link, &mut noise, b"")?;
        let peer_name = read_handshake(&mut link, &mut noise)?;
        // Check before the last step, which tells the other side who we are.
        let found = DeviceId::from_public_key(&remote_key(&noise)?);
        if target.into().is_some_and(|target| target != found) {
            return Err("A different device answered".into());
        }
        write_handshake(&mut link, &mut noise, short_name(&me.current_name()).as_bytes())?;
        Self::finish(link, noise, peer_name)
    }

    /// Opens a channel as the receiving side.
    pub fn accept(link: impl Into<Link>, me: &Config) -> Result<Self> {
        let mut link = prepare(link.into())?;
        let mut noise = builder(me)?.build_responder()?;
        read_handshake(&mut link, &mut noise)?;
        write_handshake(&mut link, &mut noise, short_name(&me.current_name()).as_bytes())?;
        let peer_name = read_handshake(&mut link, &mut noise)?;
        Self::finish(link, noise, peer_name)
    }

    /// Starts a letter to the device with this key, who may be offline. `outer`
    /// is the channel to the server that keeps it.
    pub fn post(outer: Self, me: &Config, to: &[u8; 32]) -> Result<Self> {
        let noise = Builder::new(LETTER_PATTERN.parse()?).local_private_key(&me.key.private)?;
        let noise = noise.remote_public_key(to)?.prologue(LETTER_PROLOGUE)?;
        let mut noise = noise.build_initiator()?;
        let mut link = Link::Posting(Envelope::new(outer));
        write_handshake(&mut link, &mut noise, short_name(&me.current_name()).as_bytes())?;
        Self::finish(link, noise, String::new())
    }

    /// Opens a letter the server sends through `outer`. This side answers like
    /// always, which goes to the server.
    pub fn open(outer: Self, me: &Config) -> Result<Self> {
        let noise = Builder::new(LETTER_PATTERN.parse()?).local_private_key(&me.key.private)?;
        let mut noise = noise.prologue(LETTER_PROLOGUE)?.build_responder()?;
        let mut link = Link::Opening(Envelope::new(outer));
        let peer_name = read_handshake(&mut link, &mut noise)?;
        Self::finish(link, noise, peer_name)
    }

    fn finish(mut link: Link, noise: HandshakeState, peer_name: String) -> Result<Self> {
        link.set_timeout(STALL_TIMEOUT)?;
        let peer_key = remote_key(&noise)?;
        Ok(Self {
            peer: DeviceId::from_public_key(&peer_key),
            peer_key,
            peer_name,
            link,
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
        if let Link::Opening(letter) = &mut self.link {
            // Closing a connection with something unread could cost the server
            // this message.
            while kind == Kind::Saved && letter.refill()? {}
            return letter.outer.send(kind, body);
        }
        self.message[0] = kind as u8;
        self.message[1..=body.len()].copy_from_slice(body);
        self.send_message(1 + body.len())?;
        if let (Link::Posting(letter), Kind::End) = (&mut self.link, kind) {
            letter.flush()?;
            letter.outer.send(Kind::End, &[])?;
        }
        Ok(())
    }

    fn send_message(&mut self, len: usize) -> Result<()> {
        let sealed = self.noise.write_message(&self.message[..len], &mut self.frame[2..])?;
        self.frame[..2].copy_from_slice(&(sealed as u16).to_be_bytes());
        self.link.write_all(&self.frame[..2 + sealed]).map_err(lost)?;
        Ok(())
    }

    /// Waits for the next message.
    pub fn receive(&mut self) -> Result<(Kind, &[u8])> {
        // A letter can't answer, but the server that takes it does.
        if let Link::Posting(ref mut letter) = self.link {
            return letter.outer.receive();
        }
        let frame = read_frame(&mut self.link, &mut self.frame).map_err(lost)?;
        let len = self.noise.read_message(frame, &mut self.message)?;
        let (kind, body) = self.message[..len].split_first().ok_or("Empty message")?;
        Ok((Kind::from_byte(*kind)?, body))
    }

    /// True if the other side sent something, or hung up. Never waits.
    pub fn has_incoming(&mut self) -> Result<bool> {
        Ok(self.link.has_incoming()?)
    }

    /// Whether a lot can be on the way at once, so that the receiver has to say
    /// how much arrived.
    pub fn is_far(&self) -> bool {
        matches!(self.link, Link::Internet(_) | Link::Relayed(_) | Link::Posting(_))
    }

    pub fn is_letter(&self) -> bool {
        matches!(self.link, Link::Posting(_) | Link::Opening(_))
    }

    /// The plain connection, for whoever it's passed on to.
    pub fn into_stream(self) -> Result<TcpStream> {
        match self.link {
            Link::Local(stream) | Link::Relayed(stream) => Ok(stream),
            _ => Err("Not a plain connection".into()),
        }
    }

    /// Something to cut the connection off with, from any thread.
    pub fn handle(&self) -> Option<TcpStream> {
        match &self.link {
            Link::Local(stream) | Link::Relayed(stream) => stream.try_clone().ok(),
            _ => None,
        }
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

    /// Calls off a transfer from the sending side.
    pub fn cancel(self, reason: &str) {
        match self.link {
            // A reason would have to wait behind megabytes still on the way.
            Link::Internet(stream) => stream.cancel(),
            _ => self.abort(reason),
        }
    }

    /// Tells the other side why we're giving up, then makes sure it had a
    /// chance to read that: closing with unread data would discard it.
    pub fn abort(mut self, reason: &str) {
        if let Link::Posting(letter) | Link::Opening(letter) = self.link {
            return letter.outer.abort(reason);
        }
        let reason = &reason[..reason.floor_char_boundary(1000)];
        if self.send(Kind::Abort, reason.as_bytes()).is_err() {
            return;
        }
        self.link.finish();
        let _ = self.link.set_timeout(Duration::from_secs(2));
        let give_up = Instant::now() + Duration::from_secs(10);
        while Instant::now() < give_up {
            if !matches!(self.link.read(&mut self.frame), Ok(1..)) {
                break;
            }
        }
    }
}

fn prepare(mut link: Link) -> Result<Link> {
    if let Link::Local(stream) | Link::Relayed(stream) = &link {
        stream.set_nonblocking(false)?;
        stream.set_nodelay(true)?;
    }
    link.set_timeout(HANDSHAKE_TIMEOUT)?;
    Ok(link)
}

fn builder(me: &Config) -> Result<Builder<'_>> {
    Ok(Builder::new(PATTERN.parse()?).local_private_key(&me.key.private)?.prologue(PROLOGUE)?)
}

fn write_handshake(link: &mut Link, noise: &mut HandshakeState, body: &[u8]) -> Result<()> {
    let mut frame = [0; 1024];
    let len = noise.write_message(body, &mut frame[2..])?;
    frame[..2].copy_from_slice(&(len as u16).to_be_bytes());
    link.write_all(&frame[..2 + len]).map_err(lost)?;
    Ok(())
}

fn read_handshake(link: &mut Link, noise: &mut HandshakeState) -> Result<String> {
    let mut frame = [0; 1024];
    let mut body = [0; 1024];
    let frame = read_frame(link, &mut frame).map_err(lost)?;
    let len = noise.read_message(frame, &mut body)?;
    Ok(printable(&String::from_utf8_lossy(&body[..len])))
}

fn read_frame<'a>(link: &mut Link, buffer: &'a mut [u8]) -> std::io::Result<&'a [u8]> {
    let mut len = [0; 2];
    link.read_exact(&mut len)?;
    let len = u16::from_be_bytes(len) as usize;
    if len > buffer.len() {
        return Err(ErrorKind::InvalidData.into());
    }
    link.read_exact(&mut buffer[..len])?;
    Ok(&buffer[..len])
}

fn remote_key(noise: &HandshakeState) -> Result<[u8; 32]> {
    Ok(noise.get_remote_static().ok_or("The other device has no key")?.try_into()?)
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
