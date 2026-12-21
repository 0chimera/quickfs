//! Reaching devices that are on another network, using iroh.
//!
//! iroh looks up where a device is with public servers, connects through both
//! sides' routers, and falls back to a public relay when that can't be done.
//! It only carries bytes: who is at the other end, and that nobody can listen
//! in, is up to [`crate::wire`] just like on the local network.

use crate::Result;
use crate::id::DeviceId;
use iroh::endpoint::{
    Builder, Connection, ConnectionError, QuicTransportConfig, ReadError, RecvStream, SendStream,
    VarInt, WriteError, presets,
};
use iroh::{Endpoint, SecretKey};
use std::collections::HashSet;
use std::io::{self, ErrorKind, Read, Write};
use std::pin::pin;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::Duration;
use tokio::runtime::Runtime;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::timeout;

const PROTOCOL: &[u8] = b"quickfs/2";
/// Finding a device and getting through to it takes a while on bad networks.
const DIAL_TIMEOUT: Duration = Duration::from_secs(10);
const CHECK_TIMEOUT: Duration = Duration::from_secs(5);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the last bytes get to arrive after a stream was closed.
const LINGER: Duration = Duration::from_secs(10);
const MAX_HANDSHAKES: usize = 64;
/// Most that can be on the way at once. This much per round trip is the top
/// speed, and it's also how much memory a transfer takes.
pub const WINDOW: u32 = 8 << 20;
/// Tells the other side that a transfer was called off, not cut off.
const CANCELLED: VarInt = VarInt::from_u32(1);

static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("internet")
        .enable_all()
        .build()
        .expect("can't start a thread")
});

type OnStream = Arc<dyn Fn(Stream) + Send + Sync>;

/// This device's place on the internet. Nothing is contacted before it is
/// needed, or at all while it's switched off.
#[derive(Clone)]
pub struct Internet(Arc<Mutex<State>>);

struct State {
    on: bool,
    setup: Box<dyn Fn() -> Builder + Send>,
    endpoint: Option<Endpoint>,
    /// Set when others can send files here: under which ID, and what to do.
    listener: Option<(DeviceId, OnStream)>,
}

impl State {
    fn close(&mut self) {
        if let Some(endpoint) = self.endpoint.take() {
            RUNTIME.spawn(async move { endpoint.close().await });
        }
    }
}

impl Internet {
    /// Uses iroh's public servers.
    pub fn new(on: bool) -> Self {
        Self::with(on, || Endpoint::builder(presets::N0))
    }

    /// Uses the servers `setup` configures.
    pub fn with(on: bool, setup: impl Fn() -> Builder + Send + 'static) -> Self {
        let state = State { on, setup: Box::new(setup), endpoint: None, listener: None };
        Self(Arc::new(Mutex::new(state)))
    }

    pub fn is_on(&self) -> bool {
        self.state().on
    }

    /// Switching off hangs up on everyone. Takes effect in the background.
    pub fn switch(&self, on: bool) {
        let mut state = self.state();
        state.on = on;
        if !on {
            state.close();
        } else if state.listener.is_some() && state.endpoint.is_none() {
            let internet = self.clone();
            std::thread::spawn(move || internet.endpoint());
        }
    }

    /// Lets others reach this device by its ID, for as long as it's switched on.
    pub fn listen(&self, id: DeviceId, on_stream: OnStream) {
        let mut state = self.state();
        state.close();
        state.listener = Some((id, on_stream));
        let on = state.on;
        drop(state);
        self.switch(on);
    }

    /// Opens a stream to a device, wherever it is.
    pub fn connect(&self, id: DeviceId) -> Result<Stream> {
        let endpoint = self.endpoint()?;
        RUNTIME.block_on(async {
            let dial = async {
                let connection = endpoint.connect(secret_key(id).public(), PROTOCOL).await?;
                let (send, receive) = connection.open_bi().await?;
                Ok(Stream::new(connection, send, receive))
            };
            timeout(DIAL_TIMEOUT, dial).await?
        })
    }

    /// Which of these devices can be reached right now.
    pub fn reachable(&self, ids: impl IntoIterator<Item = DeviceId>) -> HashSet<DeviceId> {
        let ids: Vec<_> = ids.into_iter().collect();
        let Some(endpoint) = (!ids.is_empty()).then(|| self.endpoint().ok()).flatten() else {
            return HashSet::new();
        };
        RUNTIME.block_on(async {
            let mut checks = JoinSet::new();
            for id in ids {
                let endpoint = endpoint.clone();
                checks.spawn(async move {
                    let dial = endpoint.connect(secret_key(id).public(), PROTOCOL);
                    let connection = timeout(CHECK_TIMEOUT, dial).await.ok()?.ok()?;
                    connection.close(VarInt::from_u32(0), b"");
                    Some(id)
                });
            }
            checks.join_all().await.into_iter().flatten().collect()
        })
    }

    /// Hangs up, and gives others a moment to notice.
    pub fn leave(&self) {
        let endpoint = {
            let mut state = self.state();
            state.on = false;
            state.endpoint.take()
        };
        if let Some(endpoint) = endpoint {
            let _ =
                RUNTIME.block_on(async { timeout(Duration::from_secs(3), endpoint.close()).await });
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    fn endpoint(&self) -> Result<Endpoint> {
        let mut state = self.state();
        if !state.on {
            return Err("Reaching devices over the internet is switched off".into());
        }
        if let Some(endpoint) = &state.endpoint {
            return Ok(endpoint.clone());
        }
        let window = VarInt::from_u32(WINDOW);
        let transport = QuicTransportConfig::builder()
            .stream_receive_window(window)
            .receive_window(window)
            .send_window(WINDOW.into())
            .build();
        let mut builder = (state.setup)().transport_config(transport);
        if let Some((id, _)) = &state.listener {
            builder = builder.secret_key(secret_key(*id)).alpns(vec![PROTOCOL.to_vec()]);
        }
        let endpoint = RUNTIME.block_on(builder.bind())?;
        if let Some((_, on_stream)) = &state.listener {
            RUNTIME.spawn(accept(endpoint.clone(), on_stream.clone()));
        }
        state.endpoint = Some(endpoint.clone());
        Ok(endpoint)
    }
}

/// Where a device is found follows from its ID, so an ID is all anyone needs
/// to connect. That also means this key proves nothing about who has it.
fn secret_key(id: DeviceId) -> SecretKey {
    SecretKey::from_bytes(&id.derive("quickfs/2 internet"))
}

async fn accept(endpoint: Endpoint, on_stream: OnStream) {
    let room = Arc::new(Semaphore::new(MAX_HANDSHAKES));
    while let Some(incoming) = endpoint.accept().await {
        let Ok(slot) = room.clone().try_acquire_owned() else { continue };
        let on_stream = on_stream.clone();
        RUNTIME.spawn(async move {
            let _slot = slot;
            let opened = timeout(HANDSHAKE_TIMEOUT, async {
                let connection = incoming.await.ok()?;
                let (send, receive) = connection.accept_bi().await.ok()?;
                Some(Stream::new(connection, send, receive))
            });
            if let Ok(Some(stream)) = opened.await {
                on_stream(stream);
            }
        });
    }
}

/// A connection to another device that reads and writes like a `TcpStream`.
pub struct Stream {
    connection: Connection,
    send: SendStream,
    receive: RecvStream,
    /// A byte that was only read to see if there is one.
    peeked: Option<u8>,
    timeout: Duration,
}

impl Stream {
    fn new(connection: Connection, send: SendStream, receive: RecvStream) -> Self {
        Self { connection, send, receive, peeked: None, timeout: HANDSHAKE_TIMEOUT }
    }

    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    /// True if there is something to read, or the other side hung up.
    pub fn has_incoming(&mut self) -> bool {
        if self.peeked.is_some() {
            return true;
        }
        let mut byte = [0];
        let read = pin!(self.receive.read(&mut byte)).poll(&mut Context::from_waker(Waker::noop()));
        if let Poll::Ready(Ok(Some(1))) = read {
            self.peeked = Some(byte[0]);
        }
        read.is_ready()
    }

    /// Nothing more will be written.
    pub fn finish(&mut self) {
        let _ = self.send.finish();
    }

    /// Hangs up at once. What didn't arrive yet never will.
    pub fn cancel(self) {
        self.connection.close(CANCELLED, b"");
    }
}

impl Read for Stream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if let (Some(first), Some(byte)) = (buffer.first_mut(), self.peeked) {
            *first = byte;
            self.peeked = None;
            return Ok(1);
        }
        let read = self.receive.read(buffer);
        match RUNTIME.block_on(async { timeout(self.timeout, read).await })? {
            Ok(read) => Ok(read.unwrap_or(0)),
            Err(ReadError::ConnectionLost(reason)) => Err(lost(&reason)),
            Err(_) => Err(ErrorKind::ConnectionReset.into()),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let write = self.send.write(buffer);
        match RUNTIME.block_on(async { timeout(self.timeout, write).await })? {
            Ok(written) => Ok(written),
            Err(WriteError::ConnectionLost(reason)) => Err(lost(&reason)),
            Err(_) => Err(ErrorKind::ConnectionReset.into()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // Closing a connection throws away what is still on the way.
        self.finish();
        let arrived = self.send.stopped();
        let connection = self.connection.clone();
        RUNTIME.spawn(async move {
            let _ = timeout(LINGER, arrived).await;
            connection.close(VarInt::from_u32(0), b"");
        });
    }
}

fn lost(reason: &ConnectionError) -> io::Error {
    match reason {
        ConnectionError::ApplicationClosed(close) if close.error_code == CANCELLED => {
            io::Error::other(crate::send::CANCELLED)
        }
        _ => ErrorKind::ConnectionReset.into(),
    }
}
