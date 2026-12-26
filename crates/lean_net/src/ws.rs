//! WebSocket client: RFC 6455 with `permessage-deflate` (RFC 7692), driven without blocking.
//!
//! ```no_run
//! use lean_net::{Client, ClientConfig, WsEvent, WsRequest};
//! let client = Client::new(ClientConfig::default());
//! let mut req = WsRequest::new("wss://echo.example/chat");
//! req.protocols = vec!["chat".into()];
//! req.origin = Some("https://page.example".into());
//! let woke = std::sync::Arc::new(|| { /* wake the host's event loop */ });
//! let ws = client.websocket(req, Some(woke)).unwrap(); // returns at once; connecting happens in the background
//! while let Some(ev) = ws.recv_timeout(std::time::Duration::from_secs(5)) {
//!     match ev {
//!         WsEvent::Open { .. } => ws.send_text("hello").unwrap(),
//!         WsEvent::Text(t) => println!("{t}"),
//!         WsEvent::Closed { .. } => break,
//!         _ => {}
//!     }
//! }
//! ```
//!
//! # Driving it from a host
//!
//! [`Client::websocket`] validates the request and returns a [`WebSocket`] handle at once. The
//! connection (permit, name resolution, address policy, TCP, TLS, the HTTP/1.1 upgrade) is made
//! by a task on one shared thread named `lean-ws` (started with the first socket; every socket of
//! a client is a task on it, not a thread). Events arrive in a queue: [`WebSocket::try_recv`]
//! never blocks, and the optional wake callback runs on the `lean-ws` thread, with no lock held, when
//! the queue turns from empty to non-empty (so it may call `try_recv`, but must be quick). The
//! event sequence is `Open`, any number of `Text`/`Binary`, at most one `Error`, then exactly one
//! `Closed`; a connection that fails to open gives `Error` and `Closed` without `Open`.
//! Dropping the handle closes the socket without a closing handshake and frees its connection permit.
//!
//! # Back-pressure
//!
//! * Inbound: events wait in a queue of at most [`WsLimits::max_inbound_queue_bytes`]; when it is full
//!   the task stops reading from the socket until the host drains it, so a fast server is slowed
//!   down by TCP, not buffered. (A single message may take the queue over the limit once.)
//! * Outbound: [`WebSocket::send_text`] and [`WebSocket::send_binary`] queue the message and return;
//!   [`WebSocket::buffered_amount`] is what is still queued (the API's `bufferedAmount`); past
//!   [`WsLimits::max_outbound_bytes`] a send fails with [`WsSendError::QueueFull`]. Large messages go
//!   out in fragments of [`WsLimits::fragment_bytes`] so that pongs and the closing frame are not
//!   held up behind them.
//!
//! # Rules this client keeps
//!
//! * Handshake: `Sec-WebSocket-Key` from the OS random source, `Sec-WebSocket-Accept` checked,
//!   status must be 101 (redirects are not followed), `Upgrade`/`Connection` checked, a subprotocol
//!   must be one that was offered, an extension must be `permessage-deflate` and only if offered,
//!   the head is at most 32 KiB, and the whole connect (connection and handshake) has the client's
//!   `connect_timeout`. Bytes that follow the head belong to the first frame.
//! * The connection layer: the address policy of the request is applied to the resolved addresses,
//!   a permit is taken from the same limits as HTTP connections (per host key `ws://host:port` or
//!   `wss://host:port`, so long-lived sockets cannot use up the slots HTTP/1.1 requests to the same
//!   origin need, plus the global limit), `wss` uses the client's TLS configuration (HTTP/1.1 only
//!   ALPN) and trust roots. Cookies of the jar are sent as for the equivalent `http(s)` URL and
//!   `Set-Cookie` of the handshake response is stored; a `ws://` URL whose host is an HSTS host is
//!   upgraded to `wss://`. Through a proxy, a tunnel is opened first
//!   (`proxy.rs`), for `ws://` too.
//! * Frames: client frames are masked with a fresh key from the OS random source each; server frames
//!   must not be masked; RSV bits only for `permessage-deflate` on the first frame of a data message;
//!   control frames at most 125 bytes and never fragmented; non-minimal length encodings, reserved
//!   opcodes, a continuation without a start and a new data frame inside a fragmented message are
//!   protocol errors; text is checked as UTF-8 (also close reasons); close codes are checked.
//! * Limits ([`WsLimits`]): frame size, message size (decompressed for `permessage-deflate`), the
//!   number of fragments of a message, time to finish a frame once it has begun (slow-loris), time to
//!   wait for the server's close frame after ours, time to write. No length taken from the wire is
//!   used to allocate; memory grows with bytes received.
//! * Sockets that belong together can share a budget for what was received ([`WsBudget`]): when it is
//!   half used, those with something to take are not read, and a message without room fails its
//!   connection. After a long compressed message the other sockets have their turn first, as all of
//!   them share one thread.
//! * A protocol violation, an oversized message or invalid UTF-8 fails the connection: a closing frame
//!   with 1002, 1009 or 1007 is sent best-effort, the host sees `Error` then `Closed` with code 1006
//!   (no closing handshake took place, `was_clean` false), as the WebSocket API says.
//! * `permessage-deflate`: offered by default with `client_no_context_takeover` and
//!   `server_no_context_takeover` (no compressor memory between messages on our side); the
//!   server may keep context for its messages (a 32 KiB window is then held per socket).
//!   `client_max_window_bits` is not offered (the Rust inflater/deflater here, `miniz_oxide` through
//!   `flate2`, always uses a 32 KiB window). Messages under 128 bytes and over 1 MiB are sent uncompressed.

use std::collections::VecDeque;
use std::future::{poll_fn, Future};
use std::io;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::task::Poll;
use std::time::{Duration, Instant};

use base64::Engine;
use chacha20poly1305::aead::rand_core::RngCore;
use chacha20poly1305::aead::OsRng;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::Notify;
use tokio::task::AbortHandle;
use url::Url;

use crate::address::AddressPolicy;
use crate::client::{Client, CookieView, RequestCookies};
use crate::cookies::{CookieContext, CookiePartition};
use crate::ws_budget::{Held, WsBudget};
use crate::NetError;

/// Callback that tells the host that [`WebSocket::try_recv`] has something. See the module documentation of `ws.rs`.
pub type WsWake = Arc<dyn Fn() + Send + Sync>;

const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_HEAD: usize = 32 * 1024;
const MAX_HEADERS: usize = 100;
/// Largest read buffer of a socket; it starts at `READ_START` and doubles while reads fill it.
const READ_BUF: usize = 16 * 1024;
const READ_START: usize = 4 * 1024;
const DEFLATE_MIN: usize = 128;
const DEFLATE_MAX: usize = 1 << 20;
const MAX_CONTROL: usize = 125;
/// A message is counted against the budget in parts of this size.
const COUNTED: u64 = 64 << 10;
/// After a compressed message that was longer than this, other sockets have their turn.
const LONG_WORK: usize = 256 << 10;

/// Size caps and timeouts of one WebSocket. See the module documentation of `ws.rs`.
#[derive(Debug, Clone)]
pub struct WsLimits {
    /// Largest message accepted (after decompression). Default 16 MiB.
    pub max_message_bytes: usize,
    /// Largest single frame accepted. Default 16 MiB.
    pub max_frame_bytes: usize,
    /// Most frames of one message. Default 65,536.
    pub max_fragments: usize,
    /// Bytes of received messages waiting for the host before reading stops. Default 8 MiB.
    pub max_inbound_queue_bytes: usize,
    /// Bytes of messages waiting to be sent before `send_*` fails. Default 16 MiB.
    pub max_outbound_bytes: usize,
    /// Time to finish a frame once its first byte has arrived. Default 20 s.
    pub frame_timeout: Duration,
    /// Time to wait for the server's closing frame after ours, and for ours to be written. Default 5 s.
    pub close_timeout: Duration,
    /// Time one write may take. Default 20 s.
    pub write_timeout: Duration,
    /// Largest frame sent. Default 64 KiB.
    pub fragment_bytes: usize,
}

impl Default for WsLimits {
    fn default() -> Self {
        WsLimits {
            max_message_bytes: 16 << 20,
            max_frame_bytes: 16 << 20,
            max_fragments: 65_536,
            max_inbound_queue_bytes: 8 << 20,
            max_outbound_bytes: 16 << 20,
            frame_timeout: Duration::from_secs(20),
            close_timeout: Duration::from_secs(5),
            write_timeout: Duration::from_secs(20),
            fragment_bytes: 64 << 10,
        }
    }
}

/// A WebSocket to open: [`Client::websocket`].
#[derive(Debug, Clone)]
pub struct WsRequest {
    /// `ws://` or `wss://` (`http://` and `https://` are taken as those). No fragment.
    pub url: String,
    /// Subprotocols to offer, in order of preference.
    pub protocols: Vec<String>,
    /// Value of the `Origin` header (serialized origin of the page); omitted if `None`.
    pub origin: Option<String>,
    /// Extra request headers. `Host`, `Upgrade`, `Connection`, `Sec-WebSocket-*`, `Cookie`, `Content-Length` are refused.
    pub headers: Vec<(String, String)>,
    /// Whether and in which context cookies take part, as for [`Request::cookies`](crate::Request::cookies).
    pub cookies: RequestCookies,
    /// The page the socket belongs to, as for [`Request::cookie_partition`](crate::Request::cookie_partition).
    pub cookie_partition: Option<CookiePartition>,
    /// The value of the `Cookie` header, for callers with cookies of their own; the jar is then not
    /// asked (`Some("")`: no header). Cookies of the response still go to the jar as `cookies`
    /// says. Default `None`: the jar decides.
    pub cookie_header: Option<String>,
    /// Addresses the socket may contact.
    pub addresses: AddressPolicy,
    /// Top-level site; HSTS is only recorded from first-party responses, as for fetches.
    pub cache_partition: Option<String>,
    /// Offer `permessage-deflate`. Default `true`.
    pub deflate: bool,
    /// Size caps and timeouts.
    pub limits: WsLimits,
    /// Room for received messages that this socket shares with others. Default `None`: only
    /// `limits` count.
    pub budget: Option<Arc<WsBudget>>,
    /// Called on the `lean-ws` thread, with no lock held, each time a queued message has been
    /// completely written (and flushed) to the connection. It gets what is still queued, so a
    /// host can lower `bufferedAmount` and fire `bufferedamountlow` without polling. Keep it
    /// quick. Default: none.
    pub on_flushed: Option<WsFlushed>,
    /// Idle ping: after this long without receiving anything the client sends a ping, and if
    /// nothing at all arrives within [`ping_timeout`](Self::ping_timeout) after it, the connection
    /// fails (`Error` then `Closed` 1006). Receiving any byte resets it. `None` (default): no
    /// pings, a silent connection stays open for ever.
    pub ping_interval: Option<Duration>,
    /// How long to wait for any sign of life after an idle ping. Default 20 s.
    pub ping_timeout: Duration,
}

/// Callback for [`WsRequest::on_flushed`]; the argument is [`WebSocket::buffered_amount`] after the write.
#[derive(Clone)]
pub struct WsFlushed(pub Arc<dyn Fn(usize) + Send + Sync>);

impl std::fmt::Debug for WsFlushed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WsFlushed")
    }
}

impl WsRequest {
    /// A request for `url` with defaults.
    pub fn new(url: impl Into<String>) -> WsRequest {
        WsRequest {
            url: url.into(),
            protocols: Vec::new(),
            origin: None,
            headers: Vec::new(),
            cookies: RequestCookies::Send(CookieContext::SameSite),
            cookie_partition: None,
            cookie_header: None,
            addresses: AddressPolicy::Any,
            cache_partition: None,
            deflate: true,
            limits: WsLimits::default(),
            budget: None,
            on_flushed: None,
            ping_interval: None,
            ping_timeout: Duration::from_secs(20),
        }
    }
}

/// Something that happened to a [`WebSocket`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsEvent {
    /// The handshake succeeded.
    Open {
        /// The subprotocol the server chose (empty if none).
        protocol: String,
        /// The negotiated extensions (`permessage-deflate` or empty).
        extensions: String,
        /// The URL actually connected to (after an HSTS upgrade).
        url: String,
    },
    /// A text message.
    Text(String),
    /// A binary message.
    Binary(Vec<u8>),
    /// The connection failed or was broken; `Closed` follows.
    Error(NetError),
    /// The connection is over; the last event.
    Closed {
        /// The server's close code; 1005 if its closing frame had none; 1006 if there was no closing handshake.
        code: u16,
        /// The server's reason.
        reason: String,
        /// Whether both sides exchanged closing frames.
        was_clean: bool,
    },
}

impl WsEvent {
    fn size(&self) -> usize {
        64 + match self {
            WsEvent::Text(t) => t.len(),
            WsEvent::Binary(b) => b.len(),
            WsEvent::Closed { reason, .. } => reason.len(),
            _ => 0,
        }
    }
}

/// The state of a [`WebSocket`] (the API's `readyState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsState {
    /// Not open yet.
    Connecting,
    /// Messages can be sent.
    Open,
    /// A closing frame was sent or received.
    Closing,
    /// Over.
    Closed,
}

/// Why a message was not queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsSendError {
    /// The socket is still connecting (the API throws `InvalidStateError`).
    NotOpen,
    /// A closing frame was sent or received, or the socket is closed (the API discards the message).
    Closed,
    /// [`WsLimits::max_outbound_bytes`] would be exceeded.
    QueueFull,
}

/// Why [`WebSocket::close`] refused its arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsCloseError {
    /// The code is neither 1000 nor in 3000..=4999 (`InvalidAccessError`).
    BadCode,
    /// The reason is longer than 123 bytes (`SyntaxError`).
    ReasonTooLong,
}

const S_CONNECTING: u8 = 0;
const S_OPEN: u8 = 1;
const S_CLOSING: u8 = 2;
const S_CLOSED: u8 = 3;

struct OutMsg {
    binary: bool,
    data: Vec<u8>,
}

#[derive(Default)]
struct Out {
    msgs: VecDeque<OutMsg>,
    pong: Option<Vec<u8>>,
    /// Code, reason, and whether it goes before queued messages (a failure) or after them.
    close: Option<(u16, Vec<u8>, bool)>,
    close_written: bool,
    /// An idle ping is to be sent.
    ping: bool,
}

#[derive(Default)]
struct Inbox {
    q: VecDeque<(WsEvent, usize, Held)>,
    bytes: usize,
}

struct Inner {
    limits: WsLimits,
    budget: Option<Arc<WsBudget>>,
    /// The reader waits, or is about to, until the host has taken what is in the inbox.
    waits: AtomicBool,
    state: AtomicU8,
    out: Mutex<Out>,
    out_bytes: AtomicUsize,
    /// Wakes the writer.
    poke_w: Notify,
    /// Wakes the reader (host drained the queue, our closing frame was written).
    poke_r: Notify,
    inbox: Mutex<Inbox>,
    inbox_cv: Condvar,
    wake: Option<WsWake>,
    finished: AtomicBool,
    /// When our closing frame was written (the server's has to come within `close_timeout`).
    close_deadline: Mutex<Option<tokio::time::Instant>>,
    url: Mutex<String>,
    on_flushed: Option<WsFlushed>,
    ping: Option<(Duration, Duration)>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Inner {
    fn push(&self, ev: WsEvent) {
        self.push_held(ev, Held::new(self.budget.clone()));
    }

    /// `held` is what is counted for the event so far.
    fn push_held(&self, ev: WsEvent, mut held: Held) {
        let size = ev.size();
        held.set(size);
        let was_empty = {
            let mut i = lock(&self.inbox);
            let e = i.q.is_empty();
            i.bytes += size;
            i.q.push_back((ev, size, held));
            e
        };
        self.inbox_cv.notify_all();
        if was_empty {
            if let Some(w) = &self.wake {
                w();
            }
        }
    }

    /// Whether the socket is not to be read: the host has too much to take, or something while
    /// the budget is short. If so, [`WebSocket::try_recv`] pokes the reader in time.
    fn is_full(&self) -> bool {
        // Before the look at the inbox, so that a host that empties it afterwards sees it.
        self.waits.store(true, Ordering::SeqCst);
        let bytes = lock(&self.inbox).bytes;
        let full = bytes > self.limits.max_inbound_queue_bytes || (bytes > 0 && self.budget.as_ref().is_some_and(|b| b.is_short()));
        if !full {
            self.waits.store(false, Ordering::SeqCst);
        }
        full
    }

    /// Ends the socket's life with `Closed`, once.
    fn finish(&self, code: u16, reason: String, clean: bool) {
        if self.finished.swap(true, Ordering::SeqCst) {
            return;
        }
        self.state.store(S_CLOSED, Ordering::SeqCst);
        self.push(WsEvent::Closed { code, reason, was_clean: clean });
    }
}

/// The runtime thread shared by the sockets of one client.
pub(crate) struct WsRuntime {
    handle: tokio::runtime::Handle,
    stop: Arc<Notify>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl WsRuntime {
    fn start() -> Result<Arc<WsRuntime>, NetError> {
        let (tx, rx) = std::sync::mpsc::channel();
        let stop = Arc::new(Notify::new());
        let s2 = stop.clone();
        let th = std::thread::Builder::new()
            .name("lean-ws".into())
            .stack_size(512 * 1024)
            .spawn(move || match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => {
                    let _ = tx.send(Some(rt.handle().clone()));
                    rt.block_on(async move { s2.notified().await });
                }
                Err(_) => {
                    let _ = tx.send(None);
                }
            })
            .map_err(|e| NetError::Connect(format!("could not start the WebSocket thread: {e}")))?;
        match rx.recv() {
            Ok(Some(handle)) => Ok(Arc::new(WsRuntime { handle, stop, thread: Mutex::new(Some(th)) })),
            _ => Err(NetError::Connect("could not start the WebSocket runtime".into())),
        }
    }
}

impl Drop for WsRuntime {
    fn drop(&mut self) {
        self.stop.notify_one();
        if let Some(t) = lock(&self.thread).take() {
            if t.thread().id() != std::thread::current().id() {
                let _ = t.join();
            }
        }
    }
}

/// A WebSocket connection. See the module documentation of `ws.rs`. Dropping it closes the connection.
pub struct WebSocket {
    inner: Arc<Inner>,
    task: AbortHandle,
    _rt: Arc<WsRuntime>,
}

impl std::fmt::Debug for WebSocket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebSocket").field("state", &self.ready_state()).field("url", &*lock(&self.inner.url)).finish()
    }
}

impl Drop for WebSocket {
    fn drop(&mut self) {
        self.task.abort();
        self.inner.state.store(S_CLOSED, Ordering::SeqCst);
    }
}

impl WebSocket {
    /// Where the socket is in its life.
    pub fn ready_state(&self) -> WsState {
        match self.inner.state.load(Ordering::SeqCst) {
            S_CONNECTING => WsState::Connecting,
            S_OPEN => WsState::Open,
            S_CLOSING => WsState::Closing,
            _ => WsState::Closed,
        }
    }

    /// The URL, after an HSTS upgrade.
    pub fn url(&self) -> String {
        lock(&self.inner.url).clone()
    }

    /// The next event, if there is one. Never blocks.
    pub fn try_recv(&self) -> Option<WsEvent> {
        let (ev, poke) = {
            let mut i = lock(&self.inner.inbox);
            let (ev, size, _held) = i.q.pop_front()?;
            let half = self.inner.limits.max_inbound_queue_bytes / 2;
            let before = i.bytes;
            i.bytes -= size;
            (ev, (before > half && i.bytes <= half) || (i.q.is_empty() && self.inner.waits.load(Ordering::SeqCst)))
        };
        if poke {
            self.inner.poke_r.notify_one();
        }
        Some(ev)
    }

    /// The next event, waiting up to `timeout` for one.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<WsEvent> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(e) = self.try_recv() {
                return Some(e);
            }
            let g = lock(&self.inner.inbox);
            if !g.q.is_empty() {
                continue;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            let _ = self.inner.inbox_cv.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Bytes of messages queued and not yet written (the API's `bufferedAmount`).
    pub fn buffered_amount(&self) -> usize {
        self.inner.out_bytes.load(Ordering::SeqCst)
    }

    /// Queues a text message.
    ///
    /// # Errors
    ///
    /// See [`WsSendError`].
    pub fn send_text(&self, text: &str) -> Result<(), WsSendError> {
        self.send(false, text.as_bytes())
    }

    /// Queues a binary message.
    ///
    /// # Errors
    ///
    /// See [`WsSendError`].
    pub fn send_binary(&self, data: &[u8]) -> Result<(), WsSendError> {
        self.send(true, data)
    }

    fn send(&self, binary: bool, data: &[u8]) -> Result<(), WsSendError> {
        match self.inner.state.load(Ordering::SeqCst) {
            S_CONNECTING => return Err(WsSendError::NotOpen),
            S_OPEN => {}
            _ => return Err(WsSendError::Closed),
        }
        let max = self.inner.limits.max_outbound_bytes;
        let queued = self.inner.out_bytes.fetch_add(data.len(), Ordering::SeqCst);
        if queued + data.len() > max && queued > 0 || data.len() > max {
            self.inner.out_bytes.fetch_sub(data.len(), Ordering::SeqCst);
            return Err(WsSendError::QueueFull);
        }
        {
            let mut o = lock(&self.inner.out);
            if o.close.is_some() {
                self.inner.out_bytes.fetch_sub(data.len(), Ordering::SeqCst);
                return Err(WsSendError::Closed);
            }
            o.msgs.push_back(OutMsg { binary, data: data.to_vec() });
        }
        self.inner.poke_w.notify_one();
        Ok(())
    }

    /// Starts the closing handshake with `code` (1000 or 3000..=4999; `None` sends no code) and
    /// `reason` (at most 123 bytes). While still connecting, the connection is failed instead.
    /// Messages queued before are sent first. The `Closed` event comes when the server has answered
    /// (or after [`WsLimits::close_timeout`]).
    ///
    /// # Errors
    ///
    /// See [`WsCloseError`].
    pub fn close(&self, code: Option<u16>, reason: &str) -> Result<(), WsCloseError> {
        if let Some(c) = code {
            if c != 1000 && !(3000..=4999).contains(&c) {
                return Err(WsCloseError::BadCode);
            }
        }
        if reason.len() > 123 {
            return Err(WsCloseError::ReasonTooLong);
        }
        match self.inner.state.load(Ordering::SeqCst) {
            S_CONNECTING => {
                self.task.abort();
                self.inner.push(WsEvent::Error(NetError::Cancelled));
                self.inner.finish(1006, String::new(), false);
            }
            S_OPEN => {
                self.inner.state.store(S_CLOSING, Ordering::SeqCst);
                request_close(&self.inner, code.unwrap_or(1005), reason.as_bytes().to_vec(), false);
            }
            _ => {}
        }
        Ok(())
    }
}

/// Asks the writer to send a closing frame (once). Code 1005 means "no code".
fn request_close(inner: &Inner, code: u16, reason: Vec<u8>, urgent: bool) {
    {
        let mut o = lock(&inner.out);
        match &mut o.close {
            None => o.close = Some((code, reason, urgent)),
            Some(c) => c.2 |= urgent,
        }
    }
    inner.poke_w.notify_one();
}

// ------------------------------------------------------------------------------------ Client

impl Client {
    /// Opens a WebSocket. Returns at once; connecting happens in the background and shows up as
    /// events (see `ws.rs`). `wake` is called when the event queue becomes non-empty.
    ///
    /// # Errors
    ///
    /// [`NetError::InvalidUrl`] for a bad URL, a fragment, bad protocol names or headers;
    /// [`NetError::UnsupportedScheme`] for other schemes; [`NetError::Connect`] if the WebSocket
    /// thread cannot start. Everything that goes wrong on the network is an event, not an error here.
    pub fn websocket(&self, req: WsRequest, wake: Option<WsWake>) -> Result<WebSocket, NetError> {
        let plan = self.ws_plan(&req)?;
        let rt = match self.ws_runtime.get() {
            Some(r) => r.clone(),
            None => {
                let r = WsRuntime::start()?;
                self.ws_runtime.get_or_init(|| r).clone()
            }
        };
        let inner = Arc::new(Inner {
            limits: req.limits.clone(),
            budget: req.budget.clone(),
            waits: AtomicBool::new(false),
            state: AtomicU8::new(S_CONNECTING),
            out: Mutex::new(Out::default()),
            out_bytes: AtomicUsize::new(0),
            poke_w: Notify::new(),
            poke_r: Notify::new(),
            inbox: Mutex::new(Inbox::default()),
            inbox_cv: Condvar::new(),
            wake,
            finished: AtomicBool::new(false),
            close_deadline: Mutex::new(None),
            url: Mutex::new(plan.display_url.clone()),
            on_flushed: req.on_flushed.clone(),
            ping: req.ping_interval.filter(|d| !d.is_zero()).map(|d| (d, req.ping_timeout.max(Duration::from_millis(1)))),
        });
        let env = WsEnv {
            net: self.net.clone(),
            jar: self.config.cookie_jar.clone(),
            profile: self.profile.clone(),
            connect_timeout: self.config.connect_timeout.unwrap_or(Duration::from_secs(30)),
        };
        let i2 = inner.clone();
        let task = rt.handle.spawn(async move {
            let outcome = serve(&i2, plan, env).await;
            match outcome {
                Ok(f) => i2.finish(f.code, f.reason, f.clean),
                Err(e) => {
                    i2.push(WsEvent::Error(e));
                    i2.finish(1006, String::new(), false);
                }
            }
        });
        Ok(WebSocket { inner, task: task.abort_handle(), _rt: rt })
    }

    fn ws_plan(&self, req: &WsRequest) -> Result<Plan, NetError> {
        let mut url = Url::parse(&req.url).map_err(|e| NetError::InvalidUrl(format!("{}: {e}", req.url)))?;
        let scheme = match url.scheme() {
            "ws" | "http" => "ws",
            "wss" | "https" => "wss",
            other => return Err(NetError::UnsupportedScheme(other.to_string())),
        };
        if url.fragment().is_some() {
            return Err(NetError::InvalidUrl("a WebSocket URL has no fragment".into()));
        }
        if url.host().is_none() {
            return Err(NetError::InvalidUrl("no host".into()));
        }
        // The equivalent http(s) URL is what cookies and HSTS know.
        let mut http_url = url.clone();
        let _ = http_url.set_scheme(if scheme == "wss" { "https" } else { "http" });
        let mut secure = scheme == "wss";
        let mut cookies = req.cookies;
        if let Some(up) = self.profile.hsts_upgrade(&http_url) {
            http_url = up;
            secure = true;
            // Who asked for `ws` was judged as of the insecure site, which is another one.
            if cookies != RequestCookies::Omit {
                cookies = RequestCookies::Send(CookieContext::CrossSiteSubresource);
            }
        }
        let _ = url.set_scheme(if secure { "wss" } else { "ws" });
        for p in &req.protocols {
            if p.is_empty() || !p.bytes().all(is_token_char) {
                return Err(NetError::InvalidUrl(format!("bad subprotocol name {p:?}")));
            }
        }
        let mut seen = std::collections::HashSet::new();
        if !req.protocols.iter().all(|p| seen.insert(p.as_str())) {
            return Err(NetError::InvalidUrl("duplicate subprotocol".into()));
        }
        let bad = |s: &str| s.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0);
        if let Some(o) = &req.origin {
            if bad(o) {
                return Err(NetError::InvalidUrl("bad Origin".into()));
            }
        }
        if req.cookie_header.as_deref().is_some_and(bad) {
            return Err(NetError::InvalidUrl("bad Cookie".into()));
        }
        for (k, v) in &req.headers {
            let l = k.to_ascii_lowercase();
            let forbidden = l == "host" || l == "upgrade" || l == "connection" || l.starts_with("sec-websocket-") || l == "cookie" || l == "content-length" || l == "transfer-encoding" || l == "origin";
            if k.is_empty() || !k.bytes().all(is_token_char) || bad(v) || forbidden {
                return Err(NetError::InvalidUrl(format!("header {k:?} is not allowed")));
            }
        }
        let host = url.host_str().unwrap_or("").to_ascii_lowercase();
        let port = url.port_or_known_default().unwrap_or(if secure { 443 } else { 80 });
        let default_port = if secure { 443 } else { 80 };
        let host_header = if port == default_port { host.clone() } else { format!("{host}:{port}") };
        let mut target = url.path().to_string();
        if target.is_empty() {
            target.push('/');
        }
        if let Some(q) = url.query() {
            target.push('?');
            target.push_str(q);
        }
        Ok(Plan {
            display_url: url.to_string(),
            http_url,
            secure,
            host: host.trim_start_matches('[').trim_end_matches(']').to_string(),
            host_header,
            key: format!("{}://{host}:{port}", if secure { "wss" } else { "ws" }),
            target,
            protocols: req.protocols.clone(),
            origin: req.origin.clone(),
            headers: req.headers.clone(),
            cookies,
            cookie_partition: req.cookie_partition.clone(),
            cookie_header: req.cookie_header.clone(),
            addresses: req.addresses,
            partition: req.cache_partition.clone(),
            deflate: req.deflate,
            user_agent: self.config.user_agent.clone(),
            languages: crate::languages::header(&self.config.languages),
        })
    }
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

/// What [`Client::websocket`] worked out.
struct Plan {
    display_url: String,
    http_url: Url,
    secure: bool,
    host: String,
    host_header: String,
    /// Permit key.
    key: String,
    target: String,
    protocols: Vec<String>,
    origin: Option<String>,
    headers: Vec<(String, String)>,
    cookies: RequestCookies,
    cookie_partition: Option<CookiePartition>,
    cookie_header: Option<String>,
    addresses: AddressPolicy,
    partition: Option<String>,
    deflate: bool,
    user_agent: String,
    /// The value of `Accept-Language`.
    languages: Option<String>,
}

struct WsEnv {
    net: Arc<crate::conn::Shared>,
    jar: Option<Arc<dyn crate::client::CookieJar>>,
    profile: crate::Profile,
    connect_timeout: Duration,
}

pub(crate) type WsRuntimeCell = OnceLock<Arc<WsRuntime>>;

// ------------------------------------------------------------------------------------ handshake

/// SHA-1 (FIPS 180-4), for `Sec-WebSocket-Accept` only (RFC 6455 requires it; it protects nothing).
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, b) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

fn accept_for(key: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(sha1(format!("{key}{GUID}").as_bytes()))
}

struct Accepted {
    protocol: String,
    deflate: Option<DeflateParams>,
    set_cookies: Vec<String>,
    hsts: Option<String>,
}

#[derive(Clone, Copy)]
struct DeflateParams {
    /// The server resets its compressor for each message (we need no history).
    server_no_context_takeover: bool,
}

fn proto(msg: impl Into<String>) -> NetError {
    NetError::Protocol(format!("WebSocket: {}", msg.into()))
}

/// Parses the extensions the server accepted; only `permessage-deflate`, only if offered.
fn parse_extensions(values: &[String], offered: bool) -> Result<Option<DeflateParams>, NetError> {
    let mut found: Option<DeflateParams> = None;
    for v in values {
        for ext in v.split(',') {
            let mut parts = ext.split(';').map(str::trim);
            let name = parts.next().unwrap_or("");
            if name.is_empty() {
                continue;
            }
            if !name.eq_ignore_ascii_case("permessage-deflate") || !offered || found.is_some() {
                return Err(proto(format!("unexpected extension {name:?}")));
            }
            let mut p = DeflateParams { server_no_context_takeover: false };
            let mut seen = Vec::new();
            for param in parts {
                let (k, val) = param.split_once('=').map_or((param, None), |(k, v)| (k.trim(), Some(v.trim().trim_matches('"'))));
                let k = k.to_ascii_lowercase();
                if seen.contains(&k) {
                    return Err(proto("repeated extension parameter"));
                }
                match (k.as_str(), val) {
                    ("server_no_context_takeover", None) => p.server_no_context_takeover = true,
                    ("client_no_context_takeover", None) => {}
                    // A smaller window than ours: our inflater has the full 32 KiB and reads such streams.
                    ("server_max_window_bits", Some(n)) if n.parse::<u8>().is_ok_and(|n| (8..=15).contains(&n)) => {}
                    _ => return Err(proto(format!("bad extension parameter {param:?}"))),
                }
                seen.push(k);
            }
            found = Some(p);
        }
    }
    Ok(found)
}

fn parse_head(head: &[u8], key: &str, offered: &[String], deflate_offered: bool) -> Result<Accepted, NetError> {
    let text = std::str::from_utf8(head).map_err(|_| proto("response head is not text"))?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let mut sp = status_line.splitn(3, ' ');
    let version = sp.next().unwrap_or("");
    let status: u16 = sp.next().and_then(|s| s.parse().ok()).ok_or_else(|| proto("bad status line"))?;
    if !version.starts_with("HTTP/1.") {
        return Err(proto("not an HTTP/1.1 response"));
    }
    if status != 101 {
        return Err(proto(format!("the server answered {status}, not 101 (redirects are not followed)")));
    }
    let (mut upgrade, mut connection, mut accept, mut protocol): (Option<String>, Option<String>, Option<String>, Option<String>) = (None, None, None, None);
    let mut extensions = Vec::new();
    let mut set_cookies = Vec::new();
    let mut hsts = None;
    let mut n = 0;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        n += 1;
        if n > MAX_HEADERS {
            return Err(proto("too many header lines"));
        }
        let (name, value) = line.split_once(':').ok_or_else(|| proto("bad header line"))?;
        let (name, value) = (name.trim().to_ascii_lowercase(), value.trim().to_string());
        let once = |slot: &mut Option<String>, v: String| -> Result<(), NetError> {
            if slot.replace(v).is_some() {
                Err(proto(format!("repeated {name} header")))
            } else {
                Ok(())
            }
        };
        match name.as_str() {
            "upgrade" => once(&mut upgrade, value)?,
            "connection" => connection = Some(connection.map_or(value.clone(), |c| format!("{c},{value}"))),
            "sec-websocket-accept" => once(&mut accept, value)?,
            "sec-websocket-protocol" => once(&mut protocol, value)?,
            "sec-websocket-extensions" => extensions.push(value),
            "set-cookie" => set_cookies.push(value),
            "strict-transport-security" => hsts = Some(value),
            _ => {}
        }
    }
    if !upgrade.is_some_and(|u| u.split(',').any(|t| t.trim().eq_ignore_ascii_case("websocket"))) {
        return Err(proto("missing Upgrade: websocket"));
    }
    if !connection.is_some_and(|c| c.split(',').any(|t| t.trim().eq_ignore_ascii_case("upgrade"))) {
        return Err(proto("missing Connection: Upgrade"));
    }
    if accept.as_deref() != Some(accept_for(key).as_str()) {
        return Err(proto("Sec-WebSocket-Accept does not match the key"));
    }
    let protocol = match protocol {
        None => String::new(),
        Some(p) if offered.iter().any(|o| *o == p) => p,
        Some(p) => return Err(proto(format!("the server chose subprotocol {p:?}, which was not offered"))),
    };
    let deflate = parse_extensions(&extensions, deflate_offered)?;
    Ok(Accepted { protocol, deflate, set_cookies, hsts })
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

struct Finish {
    code: u16,
    reason: String,
    clean: bool,
}

/// The whole life of a socket on the runtime thread.
async fn serve(inner: &Arc<Inner>, plan: Plan, env: WsEnv) -> Result<Finish, NetError> {
    use tokio::time::{timeout_at, Instant as TInstant};
    let deadline = TInstant::now() + env.connect_timeout;
    // Connection: blocking work (permit, DNS, TCP) off the runtime thread.
    let uri: ureq::http::Uri = format!("{}://{}:{}/", if plan.secure { "https" } else { "http" }, bracket(&plan.host), plan.http_url.port_or_known_default().unwrap_or(if plan.secure { 443 } else { 80 }))
        .parse()
        .map_err(|_| NetError::InvalidUrl("bad host".into()))?;
    let (key, policy, net) = (plan.key.clone(), plan.addresses, env.net.clone());
    // Not with `spawn_blocking`, which panics if the system has no thread left.
    let (done, dial) = tokio::sync::oneshot::channel();
    let dialer = std::thread::Builder::new().name("lean-ws-connect".into()).spawn(move || {
        // Dropped if nobody waits any more, and the permit with it.
        drop(done.send(crate::conn::dial(&net.dial_env(), &key, &uri, policy)));
    });
    dialer.map_err(|e| NetError::Connect(format!("no thread for the connection: {e}")))?;
    let dialed = match timeout_at(deadline, dial).await {
        Err(_) => return Err(NetError::Timeout),
        Ok(Err(_)) => return Err(NetError::Connect("the connection was given up".into())),
        Ok(Ok(r)) => r?,
    };
    // The permit lives as long as this future: until the socket is closed or the handle dropped.
    let (std_tcp, _permit) = (dialed.stream, dialed.permit);
    std_tcp.set_nonblocking(true).map_err(|e| NetError::Connect(e.to_string()))?;
    let tcp = tokio::net::TcpStream::from_std(std_tcp).map_err(|e| NetError::Connect(e.to_string()))?;
    let mut stream: Box<dyn Stream> = if plan.secure {
        let cfg = env.net.tls.config().map_err(|e| NetError::Tls(e.to_string()))?;
        let name = ServerName::try_from(plan.host.clone()).map_err(|_| NetError::InvalidUrl("bad host name".into()))?;
        let connector = tokio_rustls::TlsConnector::from(cfg);
        match timeout_at(deadline, connector.connect(name, tcp)).await {
            Err(_) => return Err(NetError::Timeout),
            Ok(Err(e)) => return Err(NetError::Tls(e.to_string())),
            Ok(Ok(s)) => Box::new(s),
        }
    } else {
        Box::new(tcp)
    };

    // Handshake.
    let mut key_bytes = [0u8; 16];
    OsRng.fill_bytes(&mut key_bytes);
    let key = base64::engine::general_purpose::STANDARD.encode(key_bytes);
    let deflate_offer = plan.deflate;
    let cookies = CookieView { mode: plan.cookies, partition: plan.cookie_partition.as_ref(), cache_partition: plan.partition.as_deref() };
    let cookie = match &plan.cookie_header {
        Some(c) => Some(c.clone()).filter(|c| !c.is_empty()),
        None => cookies.get(&env.jar, &plan.http_url),
    };
    let mut req = format!("GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n", plan.target, plan.host_header);
    if !plan.protocols.is_empty() {
        req.push_str(&format!("Sec-WebSocket-Protocol: {}\r\n", plan.protocols.join(", ")));
    }
    if deflate_offer {
        req.push_str("Sec-WebSocket-Extensions: permessage-deflate; client_no_context_takeover; server_no_context_takeover\r\n");
    }
    if let Some(o) = &plan.origin {
        req.push_str(&format!("Origin: {o}\r\n"));
    }
    if let Some(c) = cookie {
        if !c.bytes().any(|b| b == b'\r' || b == b'\n') {
            req.push_str(&format!("Cookie: {c}\r\n"));
        }
    }
    let (mut has_ua, mut has_language) = (false, false);
    for (k, v) in &plan.headers {
        has_ua |= k.eq_ignore_ascii_case("user-agent");
        has_language |= k.eq_ignore_ascii_case("accept-language");
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !has_ua {
        req.push_str(&format!("User-Agent: {}\r\n", plan.user_agent.replace(['\r', '\n'], " ")));
    }
    if let Some(languages) = plan.languages.as_ref().filter(|_| !has_language) {
        req.push_str(&format!("Accept-Language: {languages}\r\n"));
    }
    req.push_str("\r\n");
    match timeout_at(deadline, stream.write_all(req.as_bytes())).await {
        Err(_) => return Err(NetError::Timeout),
        Ok(Err(e)) => return Err(NetError::Connect(e.to_string())),
        Ok(Ok(())) => {}
    }
    let mut head = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    let mut searched = 0;
    let end = loop {
        if let Some(p) = head[searched..].windows(4).position(|w| w == b"\r\n\r\n") {
            break searched + p;
        }
        searched = head.len().saturating_sub(3);
        if head.len() > MAX_HEAD {
            return Err(proto("response head is too large"));
        }
        match timeout_at(deadline, stream.read(&mut chunk)).await {
            Err(_) => return Err(NetError::Timeout),
            Ok(Err(e)) => return Err(NetError::Connect(e.to_string())),
            Ok(Ok(0)) => return Err(proto("the server closed the connection during the handshake")),
            Ok(Ok(n)) => head.extend_from_slice(&chunk[..n]),
        }
    };
    if end + 4 > MAX_HEAD {
        return Err(proto("response head is too large"));
    }
    let leftover = head[end + 4..].to_vec();
    let accepted = parse_head(&head[..end], &key, &plan.protocols, deflate_offer)?;
    cookies.store(&env.jar, &plan.http_url, &accepted.set_cookies);
    if plan.secure && crate::client::first_party(plan.partition.as_deref(), &plan.http_url) {
        if let Some(v) = &accepted.hsts {
            env.profile.hsts_note(&plan.http_url, v);
        }
    }

    // Open.
    inner.state.store(S_OPEN, Ordering::SeqCst);
    let extensions = if accepted.deflate.is_some() { "permessage-deflate".to_string() } else { String::new() };
    inner.push(WsEvent::Open { protocol: accepted.protocol.clone(), extensions, url: plan.display_url.clone() });
    let (rd, wr) = tokio::io::split(stream);
    let writer = tokio::spawn(write_loop(inner.clone(), wr, accepted.deflate.is_some()));
    let _abort_writer = AbortOnDrop(writer.abort_handle());
    read_loop(inner, rd, leftover, accepted.deflate).await
}

fn bracket(host: &str) -> String {
    if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

// ------------------------------------------------------------------------------------ frames

/// XORs `data` with the four-byte `mask`, starting at mask offset 0.
fn apply_mask(data: &mut [u8], mask: [u8; 4]) {
    let m8 = u64::from_ne_bytes([mask[0], mask[1], mask[2], mask[3], mask[0], mask[1], mask[2], mask[3]]);
    let mut chunks = data.chunks_exact_mut(8);
    for c in &mut chunks {
        let v = u64::from_ne_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]) ^ m8;
        c.copy_from_slice(&v.to_ne_bytes());
    }
    for (i, b) in chunks.into_remainder().iter_mut().enumerate() {
        *b ^= mask[i % 4];
    }
}

/// Appends a masked client frame to `out`.
fn encode_frame(out: &mut Vec<u8>, fin: bool, rsv1: bool, opcode: u8, payload: &[u8]) {
    out.push(u8::from(fin) << 7 | u8::from(rsv1) << 6 | opcode);
    match payload.len() {
        0..=125 => out.push(0x80 | payload.len() as u8),
        126..=65_535 => {
            out.push(0x80 | 126);
            out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        n => {
            out.push(0x80 | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    let mut mask = [0u8; 4];
    OsRng.fill_bytes(&mut mask);
    out.extend_from_slice(&mask);
    let start = out.len();
    out.extend_from_slice(payload);
    apply_mask(&mut out[start..], mask);
}

/// Close codes a peer may put in a closing frame.
fn valid_close_code(c: u16) -> bool {
    matches!(c, 1000..=1003 | 1007..=1014 | 3000..=4999)
}

fn close_payload(code: u16, reason: &[u8]) -> Vec<u8> {
    if code == 1005 {
        return Vec::new();
    }
    let mut v = code.to_be_bytes().to_vec();
    v.extend_from_slice(&reason[..reason.len().min(123)]);
    v
}

/// What a frame header says.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct FrameHead {
    fin: bool,
    rsv1: bool,
    opcode: u8,
    len: u64,
    header_len: usize,
}

/// Parses a server frame header from the start of `b`. `Ok(None)`: more bytes are needed.
/// `Err`: a protocol violation, with the text for the host.
pub(crate) fn parse_frame_head(b: &[u8], deflate: bool) -> Result<Option<FrameHead>, &'static str> {
    if b.len() < 2 {
        return Ok(None);
    }
    let (b0, b1) = (b[0], b[1]);
    let (fin, rsv1, rsv23, opcode) = (b0 & 0x80 != 0, b0 & 0x40 != 0, b0 & 0x30 != 0, b0 & 0x0f);
    if rsv23 {
        return Err("reserved bits set");
    }
    if rsv1 && (!deflate || opcode >= 8 || opcode == 0) {
        return Err("reserved bit set without a negotiated extension");
    }
    if b1 & 0x80 != 0 {
        return Err("a server frame is masked");
    }
    if !matches!(opcode, 0..=2 | 8..=10) {
        return Err("reserved opcode");
    }
    let (len, header_len) = match b1 & 0x7f {
        n @ 0..=125 => (u64::from(n), 2),
        126 => {
            if b.len() < 4 {
                return Ok(None);
            }
            let n = u64::from(u16::from_be_bytes([b[2], b[3]]));
            if n < 126 {
                return Err("length not minimally encoded");
            }
            (n, 4)
        }
        _ => {
            if b.len() < 10 {
                return Ok(None);
            }
            let n = u64::from_be_bytes([b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9]]);
            if n >> 63 != 0 {
                return Err("length has the top bit set");
            }
            if n < 65_536 {
                return Err("length not minimally encoded");
            }
            (n, 10)
        }
    };
    if opcode >= 8 && (!fin || len > MAX_CONTROL as u64) {
        return Err("control frame is fragmented or too long");
    }
    Ok(Some(FrameHead { fin, rsv1, opcode, len, header_len }))
}

// ------------------------------------------------------------------------------------ deflate

struct Inflater {
    /// Created at the first compressed message (about 40 KiB) and, without context takeover,
    /// dropped after each one: a quiet socket holds no inflater.
    d: Option<flate2::Decompress>,
    context_takeover: bool,
}

enum InflateError {
    TooBig,
    Corrupt,
}

impl Inflater {
    fn new(context_takeover: bool) -> Inflater {
        Inflater { d: None, context_takeover }
    }

    /// Inflates one message (RFC 7692 7.2.2); the output is at most `max` bytes.
    fn inflate(&mut self, input: &[u8], max: usize) -> Result<Vec<u8>, InflateError> {
        let mut data = Vec::with_capacity(input.len() + 4);
        data.extend_from_slice(input);
        data.extend_from_slice(&[0, 0, 0xff, 0xff]);
        let mut out: Vec<u8> = Vec::with_capacity((input.len() * 3).clamp(256, 64 * 1024).min(max + 1));
        let mut rest = &data[..];
        let d = self.d.get_or_insert_with(|| flate2::Decompress::new(false));
        loop {
            if out.len() > max {
                return Err(InflateError::TooBig);
            }
            if out.capacity() - out.len() < 1024 {
                // Doubled, so that the copying stays in proportion to the message.
                out.reserve_exact((max + 1 - out.len()).clamp(1024, out.len().max(64 * 1024)));
            }
            let (before_in, before_out) = (d.total_in(), d.total_out());
            let room = out.capacity() - out.len();
            match d.decompress_vec(rest, &mut out, flate2::FlushDecompress::Sync) {
                Ok(flate2::Status::StreamEnd) => {
                    // The sender made this block the last one of its stream (RFC 7692 7.2.3.5).
                    // Used again, the inflater would find nothing in all later messages.
                    self.d = None;
                    break;
                }
                Ok(_) => {}
                Err(_) => return Err(InflateError::Corrupt),
            }
            let used = (d.total_in() - before_in) as usize;
            let made = (d.total_out() - before_out) as usize;
            rest = &rest[used..];
            if rest.is_empty() && made < room {
                break;
            }
            if used == 0 && made == 0 {
                return Err(InflateError::Corrupt);
            }
        }
        if out.len() > max {
            return Err(InflateError::TooBig);
        }
        if !self.context_takeover {
            self.d = None;
        }
        Ok(out)
    }
}

/// Compresses one message without context takeover; `None` if that fails.
fn deflate_message(data: &[u8]) -> Option<Vec<u8>> {
    let mut c = flate2::Compress::new(flate2::Compression::fast(), false);
    let mut out: Vec<u8> = Vec::with_capacity(data.len() / 2 + 64);
    let mut rest = data;
    loop {
        if out.capacity() - out.len() < 64 {
            out.reserve_exact(data.len() / 4 + 256);
        }
        let (before_in, room) = (c.total_in(), out.capacity() - out.len());
        let before_out = c.total_out();
        let flush = flate2::FlushCompress::Sync;
        c.compress_vec(rest, &mut out, flush).ok()?;
        rest = &rest[(c.total_in() - before_in) as usize..];
        let made = (c.total_out() - before_out) as usize;
        if rest.is_empty() && made < room {
            break;
        }
    }
    if out.ends_with(&[0, 0, 0xff, 0xff]) {
        out.truncate(out.len() - 4);
        Some(out)
    } else {
        None
    }
}

// ------------------------------------------------------------------------------------ writer

async fn write_all_timeout<W: AsyncWrite + Unpin>(w: &mut W, data: &[u8], limit: Duration) -> io::Result<()> {
    match tokio::time::timeout(limit, async {
        w.write_all(data).await?;
        w.flush().await
    })
    .await
    {
        Ok(r) => r,
        Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "write timed out")),
    }
}

async fn write_loop<W: AsyncWrite + Unpin>(inner: Arc<Inner>, mut w: W, deflate: bool) {
    enum Act {
        Close(u16, Vec<u8>),
        Pong(Vec<u8>),
        Ping,
        Data,
        Idle,
    }
    struct Cur {
        data: Vec<u8>,
        off: usize,
        binary: bool,
        compressed: bool,
        started: bool,
        accounted: usize,
    }
    let mut cur: Option<Cur> = None;
    let mut frame: Vec<u8> = Vec::new();
    let limit = inner.limits.write_timeout;
    let frag = inner.limits.fragment_bytes.max(1024);
    loop {
        let act = {
            let mut o = lock(&inner.out);
            let closing_now = !o.close_written && o.close.as_ref().is_some_and(|c| c.2 || (o.msgs.is_empty() && cur.is_none()));
            if o.close_written {
                Act::Idle
            } else if closing_now {
                let (c, r, _) = o.close.take().unwrap_or((1000, Vec::new(), true));
                Act::Close(c, r)
            } else if let Some(p) = o.pong.take() {
                Act::Pong(p)
            } else if std::mem::take(&mut o.ping) {
                Act::Ping
            } else if cur.is_some() {
                Act::Data
            } else if let Some(m) = o.msgs.pop_front() {
                let accounted = m.data.len();
                let (data, compressed) = if deflate && (DEFLATE_MIN..=DEFLATE_MAX).contains(&m.data.len()) {
                    match deflate_message(&m.data) {
                        Some(c) if c.len() < m.data.len() => (c, true),
                        _ => (m.data, false),
                    }
                } else {
                    (m.data, false)
                };
                cur = Some(Cur { data, off: 0, binary: m.binary, compressed, started: false, accounted });
                Act::Data
            } else {
                Act::Idle
            }
        };
        let result = match act {
            Act::Idle => {
                inner.poke_w.notified().await;
                continue;
            }
            Act::Close(code, reason) => {
                frame.clear();
                encode_frame(&mut frame, true, false, 8, &close_payload(code, &reason));
                let r = write_all_timeout(&mut w, &frame, limit).await;
                lock(&inner.out).close_written = true;
                *lock(&inner.close_deadline) = Some(tokio::time::Instant::now() + inner.limits.close_timeout);
                inner.poke_r.notify_one();
                r
            }
            Act::Pong(p) => {
                frame.clear();
                encode_frame(&mut frame, true, false, 10, &p);
                write_all_timeout(&mut w, &frame, limit).await
            }
            Act::Ping => {
                frame.clear();
                encode_frame(&mut frame, true, false, 9, b"lean");
                write_all_timeout(&mut w, &frame, limit).await
            }
            Act::Data => {
                let Some(c) = cur.as_mut() else { continue };
                let end = (c.off + frag).min(c.data.len());
                let fin = end == c.data.len();
                let opcode = if c.started { 0 } else if c.binary { 2 } else { 1 };
                frame.clear();
                encode_frame(&mut frame, fin, c.compressed && !c.started, opcode, &c.data[c.off..end]);
                c.started = true;
                c.off = end;
                let done = fin;
                let accounted = c.accounted;
                if done {
                    cur = None;
                }
                let r = write_all_timeout(&mut w, &frame, limit).await;
                if done {
                    let left = inner.out_bytes.fetch_sub(accounted, Ordering::SeqCst) - accounted;
                    if r.is_ok() {
                        if let Some(f) = &inner.on_flushed {
                            (f.0)(left);
                        }
                    }
                }
                r
            }
        };
        if result.is_err() {
            // The reader notices the broken connection by itself; stop writing.
            inner.poke_r.notify_one();
            let _ = w.shutdown().await;
            return;
        }
    }
}

// ------------------------------------------------------------------------------------ reader

enum Wake {
    Data(usize),
    Eof,
    Poked,
    Timeout,
}

/// Waits for the socket to have bytes, for a poke, or for the deadline.
async fn wait_read<R: AsyncRead + Unpin>(r: &mut R, buf: &mut [u8], poke: &Notify, deadline: Option<tokio::time::Instant>) -> io::Result<Wake> {
    let mut rd = pin!(r.read(buf));
    let mut pk = pin!(poke.notified());
    let mut sl = pin!(match deadline {
        Some(d) => tokio::time::sleep_until(d),
        None => tokio::time::sleep(Duration::from_secs(60 * 60 * 24 * 365)),
    });
    poll_fn(|cx| {
        if let Poll::Ready(r) = rd.as_mut().poll(cx) {
            return Poll::Ready(r.map(|n| if n == 0 { Wake::Eof } else { Wake::Data(n) }));
        }
        if pk.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Ok(Wake::Poked));
        }
        if deadline.is_some() && sl.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Ok(Wake::Timeout));
        }
        Poll::Pending
    })
    .await
}

/// Why the read loop ended other than by a closing handshake.
enum Fail {
    /// Protocol violation: close code for the closing frame, text for the host.
    Proto(u16, String),
    Eof,
    Io(io::Error),
    Timeout,
}

struct Rx<R> {
    r: R,
    buf: Vec<u8>,
    pos: usize,
    end: usize,
    /// When something last arrived, and whether an idle ping is out since then.
    last_rx: tokio::time::Instant,
    ping_out: bool,
}

impl<R: AsyncRead + Unpin> Rx<R> {
    fn avail(&self) -> usize {
        self.end - self.pos
    }

    /// Makes `n` bytes available. Idle (nothing buffered and `idle`) it also returns `Ok(false)`
    /// when poked, so that the caller can look at the state. Once a byte of a frame is there it waits
    /// at most `frame_timeout` for the rest (and never past the closing deadline).
    async fn need(&mut self, n: usize, inner: &Inner, idle: bool, frame_deadline: Option<tokio::time::Instant>) -> Result<bool, Fail> {
        let mut frame_deadline = frame_deadline;
        while self.avail() < n {
            if self.pos == self.end {
                self.pos = 0;
                self.end = 0;
            } else if self.end == self.buf.len() {
                self.buf.copy_within(self.pos..self.end, 0);
                self.end -= self.pos;
                self.pos = 0;
            }
            if frame_deadline.is_none() && self.avail() > 0 {
                frame_deadline = Some(tokio::time::Instant::now() + inner.limits.frame_timeout);
            }
            let close_deadline = *lock(&inner.close_deadline);
            let mut deadline = match (close_deadline, frame_deadline) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            // Idle pings: only between frames and not while closing.
            let pinging = match inner.ping {
                Some((every, wait)) if idle && deadline.is_none() && self.avail() == 0 => {
                    let at = self.last_rx + if self.ping_out { every + wait } else { every };
                    deadline = Some(at);
                    true
                }
                _ => false,
            };
            let (end, cap) = (self.end, self.buf.len());
            let w = wait_read(&mut self.r, &mut self.buf[end..cap], &inner.poke_r, deadline).await.map_err(Fail::Io)?;
            match w {
                Wake::Data(k) => {
                    self.end += k;
                    if self.end == self.buf.len() && self.buf.len() < READ_BUF {
                        let n = (self.buf.len() * 2).min(READ_BUF);
                        self.buf.resize(n, 0);
                    }
                    self.last_rx = tokio::time::Instant::now();
                    self.ping_out = false;
                }
                Wake::Eof => return Err(Fail::Eof),
                Wake::Poked => {
                    if self.avail() == 0 && idle {
                        return Ok(false);
                    }
                }
                Wake::Timeout if pinging && !self.ping_out => {
                    self.ping_out = true;
                    lock(&inner.out).ping = true;
                    inner.poke_w.notify_one();
                }
                Wake::Timeout => return Err(Fail::Timeout),
            }
        }
        Ok(true)
    }

    /// Appends `n` payload bytes to `dst` (bytes come from the buffer first); memory grows with what arrives.
    async fn take_into(&mut self, dst: &mut Vec<u8>, mut n: u64, inner: &Inner, frame_deadline: tokio::time::Instant) -> Result<(), Fail> {
        while n > 0 {
            if self.avail() == 0 {
                self.need(1, inner, false, Some(frame_deadline)).await?;
            }
            let k = (self.avail() as u64).min(n) as usize;
            dst.extend_from_slice(&self.buf[self.pos..self.pos + k]);
            self.pos += k;
            n -= k as u64;
        }
        Ok(())
    }
}

struct Assembly {
    binary: bool,
    buf: Vec<u8>,
    frames: usize,
    compressed: bool,
    held: Held,
}

async fn read_loop(inner: &Arc<Inner>, rd: tokio::io::ReadHalf<Box<dyn Stream>>, leftover: Vec<u8>, deflate: Option<DeflateParams>) -> Result<Finish, NetError> {
    let mut rx = Rx { r: rd, buf: vec![0u8; READ_START.max(leftover.len())], pos: 0, end: leftover.len(), last_rx: tokio::time::Instant::now(), ping_out: false };
    rx.buf[..leftover.len()].copy_from_slice(&leftover);
    drop(leftover);
    let mut inflater: Option<Inflater> = deflate.map(|p| Inflater::new(!p.server_no_context_takeover));
    let res = frames(inner, &mut rx, &mut inflater, deflate.is_some()).await;
    match res {
        Ok(f) => Ok(f),
        Err(Fail::Proto(code, text)) => {
            // Best effort: tell the server why, then drop the connection. The host sees a failure.
            request_close(inner, code, Vec::new(), true);
            let started = tokio::time::Instant::now();
            while !lock(&inner.out).close_written && started.elapsed() < Duration::from_secs(1) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(NetError::Protocol(format!("WebSocket: {text}")))
        }
        Err(Fail::Eof) => {
            if inner.state.load(Ordering::SeqCst) == S_CLOSING {
                Ok(Finish { code: 1006, reason: String::new(), clean: false })
            } else {
                Ok(Finish { code: 1006, reason: String::new(), clean: false })
            }
        }
        Err(Fail::Io(e)) => Err(NetError::Io(e.to_string())),
        Err(Fail::Timeout) => {
            if lock(&inner.close_deadline).is_some() {
                // The server did not answer our closing frame in time.
                Ok(Finish { code: 1006, reason: String::new(), clean: false })
            } else {
                Err(NetError::Timeout)
            }
        }
    }
}

async fn frames<R: AsyncRead + Unpin>(inner: &Arc<Inner>, rx: &mut Rx<R>, inflater: &mut Option<Inflater>, deflate: bool) -> Result<Finish, Fail> {
    let lim = inner.limits.clone();
    let mut asm: Option<Assembly> = None;
    let mut ctrl: Vec<u8> = Vec::with_capacity(MAX_CONTROL);
    loop {
        // Back-pressure: while the host has a full queue, the socket is not read.
        while inner.is_full() {
            let dl = *lock(&inner.close_deadline);
            let n = inner.poke_r.notified();
            match dl {
                Some(d) => {
                    if tokio::time::timeout_at(d, n).await.is_err() {
                        return Err(Fail::Timeout);
                    }
                }
                None => n.await,
            }
        }
        if !rx.need(2, inner, true, None).await? {
            continue;
        }
        // `need` does not look at the time if the server never pauses.
        if lock(&inner.close_deadline).is_some_and(|d| tokio::time::Instant::now() >= d) {
            return Err(Fail::Timeout);
        }
        let frame_deadline = tokio::time::Instant::now() + lim.frame_timeout;
        // The header: at most 14 bytes; ask for more as the first two say.
        let head = loop {
            match parse_frame_head(&rx.buf[rx.pos..rx.end], deflate) {
                Ok(Some(h)) => break h,
                Ok(None) => {
                    let want = rx.avail() + 1;
                    rx.need(want, inner, false, Some(frame_deadline)).await?;
                }
                Err(e) => return Err(Fail::Proto(1002, e.to_string())),
            }
        };
        rx.pos += head.header_len;
        if head.len > lim.max_frame_bytes as u64 {
            return Err(Fail::Proto(1009, format!("frame of {} bytes is over the limit", head.len)));
        }
        match head.opcode {
            8..=10 => {
                ctrl.clear();
                rx.take_into(&mut ctrl, head.len, inner, frame_deadline).await?;
                match head.opcode {
                    9 => {
                        // Answer the latest ping only; older unanswered ones are dropped.
                        if inner.state.load(Ordering::SeqCst) != S_CLOSING {
                            lock(&inner.out).pong = Some(ctrl.clone());
                            inner.poke_w.notify_one();
                        }
                    }
                    10 => {}
                    _ => return close_frame(inner, &ctrl).await,
                }
            }
            op => {
                let continuation = op == 0;
                let a = match (&mut asm, continuation) {
                    (None, true) => return Err(Fail::Proto(1002, "continuation without a message".into())),
                    (Some(_), false) => return Err(Fail::Proto(1002, "new message inside a fragmented one".into())),
                    (None, false) => asm.insert(Assembly { binary: op == 2, buf: Vec::new(), frames: 0, compressed: head.rsv1, held: Held::new(inner.budget.clone()) }),
                    (Some(a), true) => a,
                };
                a.frames += 1;
                if a.frames > lim.max_fragments {
                    return Err(Fail::Proto(1009, "too many fragments".into()));
                }
                if (a.buf.len() as u64).saturating_add(head.len) > lim.max_message_bytes as u64 {
                    return Err(Fail::Proto(1009, "message is over the limit".into()));
                }
                let mut rest = head.len;
                while rest > 0 {
                    let part = rest.min(COUNTED);
                    if !a.held.grow(part as usize) {
                        return Err(Fail::Proto(1009, "the sockets of the page hold too much".into()));
                    }
                    rx.take_into(&mut a.buf, part, inner, frame_deadline).await?;
                    rest -= part;
                }
                if head.fin {
                    let Some(a) = asm.take() else { continue };
                    let data = if a.compressed {
                        match inflater.as_mut().map(|i| i.inflate(&a.buf, lim.max_message_bytes.min(a.held.left()))) {
                            Some(Ok(d)) => d,
                            Some(Err(InflateError::TooBig)) => return Err(Fail::Proto(1009, "decompressed message is over the limit".into())),
                            _ => return Err(Fail::Proto(1007, "damaged compressed message".into())),
                        }
                    } else {
                        a.buf
                    };
                    let worked = a.compressed && data.len() > LONG_WORK;
                    if inner.state.load(Ordering::SeqCst) == S_CLOSING {
                        continue; // after our closing frame messages are not delivered
                    }
                    if a.binary {
                        inner.push_held(WsEvent::Binary(data), a.held);
                    } else {
                        match String::from_utf8(data) {
                            Ok(t) => inner.push_held(WsEvent::Text(t), a.held),
                            Err(_) => return Err(Fail::Proto(1007, "text message is not valid UTF-8".into())),
                        }
                    }
                    if worked {
                        tokio::task::yield_now().await;
                    }
                }
            }
        }
    }
}

/// The server's closing frame arrived.
async fn close_frame(inner: &Arc<Inner>, payload: &[u8]) -> Result<Finish, Fail> {
    let (code, reason) = match payload.len() {
        0 => (1005, String::new()),
        1 => return Err(Fail::Proto(1002, "closing frame with a one-byte payload".into())),
        _ => {
            let code = u16::from_be_bytes([payload[0], payload[1]]);
            if !valid_close_code(code) {
                return Err(Fail::Proto(1002, format!("invalid close code {code}")));
            }
            match std::str::from_utf8(&payload[2..]) {
                Ok(r) => (code, r.to_string()),
                Err(_) => return Err(Fail::Proto(1007, "close reason is not valid UTF-8".into())),
            }
        }
    };
    let already = lock(&inner.out).close.is_some() || lock(&inner.out).close_written;
    inner.state.store(S_CLOSING, Ordering::SeqCst);
    if !already {
        // Answer with the same code, and give the writer a moment to send it.
        request_close(inner, code, Vec::new(), true);
        let limit = tokio::time::Instant::now() + inner.limits.close_timeout;
        while !lock(&inner.out).close_written && tokio::time::Instant::now() < limit {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
    Ok(Finish { code, reason, clean: true })
}

// ------------------------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn sha1_known_answers_and_the_rfc_6455_accept_value() {
        assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(hex(&sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(hex(&sha1(&[b'a'; 1_000])), "291e9a6c66994949b57ba5e650361e98fc36b1ba");
        for n in 50..70 {
            // Padding boundaries do not panic.
            let _ = sha1(&vec![7u8; n]);
        }
        assert_eq!(accept_for("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[test]
    fn an_upgraded_socket_is_of_another_site() {
        let profile = crate::Profile::ephemeral();
        profile.hsts_note(&Url::parse("https://a.test/").unwrap(), "max-age=100");
        let c = Client::new(crate::ClientConfig { profile: Some(profile), ..crate::ClientConfig::default() });
        let plan = |url: &str, cookies| c.ws_plan(&WsRequest { cookies, ..WsRequest::new(url) }).map(|p| (p.display_url, p.cookies)).unwrap();
        let (same, cross) = (RequestCookies::Send(CookieContext::SameSite), RequestCookies::Send(CookieContext::CrossSiteSubresource));
        assert_eq!(plan("ws://a.test/x", same), ("wss://a.test/x".to_string(), cross));
        assert_eq!(plan("ws://a.test/x", RequestCookies::Omit).1, RequestCookies::Omit);
        assert_eq!(plan("wss://a.test/x", same).1, same);
        assert_eq!(plan("ws://b.test/x", same), ("ws://b.test/x".to_string(), same));
    }

    #[test]
    fn masking_is_its_own_inverse_for_every_length() {
        for n in 0..70 {
            let orig: Vec<u8> = (0..n as u8).collect();
            let mut v = orig.clone();
            apply_mask(&mut v, [1, 2, 3, 0xff]);
            if n > 0 {
                assert_ne!(v, orig);
            }
            apply_mask(&mut v, [1, 2, 3, 0xff]);
            assert_eq!(v, orig);
        }
    }

    #[test]
    fn frame_head_rules() {
        let ok = |b: &[u8]| parse_frame_head(b, true);
        assert_eq!(ok(&[0x81, 5]).unwrap().unwrap(), FrameHead { fin: true, rsv1: false, opcode: 1, len: 5, header_len: 2 });
        assert_eq!(ok(&[0x81]).unwrap(), None);
        assert_eq!(ok(&[0x82, 126, 1]).unwrap(), None);
        assert_eq!(ok(&[0x82, 126, 1, 0]).unwrap().unwrap().len, 256);
        assert!(ok(&[0x82, 126, 0, 5]).is_err(), "non-minimal");
        assert!(ok(&[0x82, 127, 0, 0, 0, 0, 0, 0, 1, 0]).is_err(), "non-minimal");
        assert!(ok(&[0x82, 127, 0x80, 0, 0, 0, 0, 0, 0, 0]).is_err(), "top bit");
        assert_eq!(ok(&[0x82, 127, 0, 0, 0, 0, 0, 1, 0, 0]).unwrap().unwrap().len, 65_536);
        assert!(ok(&[0x81, 0x85]).is_err(), "masked");
        assert!(ok(&[0xa1, 0]).is_err(), "rsv2");
        assert!(ok(&[0x91, 0]).is_err(), "rsv3");
        assert!(ok(&[0xc1, 0]).is_ok(), "rsv1 with deflate");
        assert!(parse_frame_head(&[0xc1, 0], false).is_err(), "rsv1 without");
        assert!(ok(&[0xc0, 0]).is_err(), "rsv1 on a continuation");
        assert!(ok(&[0xc9, 0]).is_err(), "rsv1 on a control frame");
        for op in [3u8, 4, 5, 6, 7, 11, 12, 13, 14, 15] {
            assert!(ok(&[0x80 | op, 0]).is_err(), "opcode {op}");
        }
        assert!(ok(&[0x09, 0]).is_err(), "fragmented ping");
        assert!(ok(&[0x89, 126, 0, 200]).is_err(), "long ping");
        assert!(ok(&[0x88, 125]).is_ok());
    }

    #[test]
    fn close_codes() {
        for c in [1000, 1001, 1002, 1003, 1007, 1008, 1009, 1010, 1011, 1012, 3000, 4999] {
            assert!(valid_close_code(c), "{c}");
        }
        for c in [0, 999, 1004, 1005, 1006, 1015, 1016, 1100, 2000, 2999, 5000] {
            assert!(!valid_close_code(c), "{c}");
        }
        assert_eq!(close_payload(1005, b"x"), Vec::<u8>::new());
        assert_eq!(close_payload(1000, b"bye"), [&[3u8, 0xe8][..], b"bye"].concat());
    }

    #[test]
    fn extension_negotiation() {
        let p = |v: &str, offered| parse_extensions(&[v.to_string()], offered);
        assert!(p("permessage-deflate", true).unwrap().is_some());
        assert!(p("permessage-deflate; server_no_context_takeover; client_no_context_takeover; server_max_window_bits=10", true).unwrap().unwrap().server_no_context_takeover);
        assert!(p("permessage-deflate", false).is_err(), "not offered");
        assert!(p("x-webkit-deflate-frame", true).is_err());
        assert!(p("permessage-deflate; client_max_window_bits=10", true).is_err(), "not offered by us");
        assert!(p("permessage-deflate; server_max_window_bits=7", true).is_err());
        assert!(p("permessage-deflate; server_max_window_bits", true).is_err());
        assert!(p("permessage-deflate; bogus", true).is_err());
        assert!(p("permessage-deflate; server_no_context_takeover; server_no_context_takeover", true).is_err());
        assert!(p("permessage-deflate, permessage-deflate", true).is_err());
        assert!(parse_extensions(&[], true).unwrap().is_none());
    }

    #[test]
    fn deflate_round_trip_and_bomb_limit() {
        let data: Vec<u8> = b"hello hello hello hello ".iter().cycle().take(50_000).copied().collect();
        let c = deflate_message(&data).unwrap();
        assert!(c.len() < data.len() / 4);
        let mut i = Inflater::new(false);
        assert_eq!(i.inflate(&c, 1 << 20).ok().unwrap(), data);
        assert_eq!(i.inflate(&c, 1 << 20).ok().unwrap(), data, "reusable without context");
        assert!(matches!(i.inflate(&c, 49_999), Err(InflateError::TooBig)));
        let mut i = Inflater::new(false);
        assert!(matches!(i.inflate(&[0xff, 0xff, 0xff, 0xff, 0x12, 0x34], 1000), Err(InflateError::Corrupt)));
        // A megabyte of zeros is tiny and must stop at the cap without growing past it much.
        let zeros = vec![0u8; 8 << 20];
        let c = deflate_message(&zeros).unwrap();
        let mut i = Inflater::new(false);
        assert!(matches!(i.inflate(&c, 1 << 20), Err(InflateError::TooBig)));
        // With context takeover a second message may refer to the first.
        let mut i = Inflater::new(true);
        assert_eq!(i.inflate(&deflate_message(b"abcabcabcabc").unwrap(), 100).ok().unwrap(), b"abcabcabcabc");
        // A last block in one message is not the end of the next ones.
        let hello = [0xf3, 0x48, 0xcd, 0xc9, 0xc9, 0x07, 0x00, 0x00];
        for _ in 0..3 {
            assert_eq!(i.inflate(&hello, 100).ok().unwrap(), b"Hello");
        }
    }

    #[test]
    fn handshake_response_checks() {
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        let good = |extra: &str| format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n{extra}");
        let offered = vec!["chat".to_string(), "v2".to_string()];
        let parse = |h: String| parse_head(h.trim_end_matches("\r\n").as_bytes(), key, &offered, true);
        assert!(parse(good("")).is_ok());
        assert_eq!(parse(good("Sec-WebSocket-Protocol: v2\r\n")).ok().unwrap().protocol, "v2");
        assert!(parse(good("Sec-WebSocket-Protocol: other\r\n")).is_err());
        assert!(parse(good("Sec-WebSocket-Protocol: chat\r\nSec-WebSocket-Protocol: chat\r\n")).is_err());
        assert!(parse(good("Sec-WebSocket-Extensions: foo\r\n")).is_err());
        assert!(parse(good("Sec-WebSocket-Accept: x\r\n")).is_err(), "twice");
        assert!(parse(good("").replace("101 Switching", "200 OK")).is_err());
        assert!(parse(good("").replace("101 Switching", "301 Moved")).is_err());
        assert!(parse(good("").replace("s3pPLMBiTxaQ9kYGzzhZRbK+xOo=", "s3pPLMBiTxaQ9kYGzzhZRbK+xOp=")).is_err());
        assert!(parse(good("").replace("Upgrade: websocket", "Upgrade: h2c")).is_err());
        assert!(parse(good("").replace("Connection: Upgrade", "Connection: close")).is_err());
        assert!(parse(good("").replace("Connection: Upgrade", "connection: keep-alive, upgrade").to_string()).is_ok());
        assert!(parse("HTTP/2 101\r\n".into()).is_err());
        assert!(parse("garbage".into()).is_err());
        assert!(parse(format!("{}{}", good(""), "X: y\r\n".repeat(200))).is_err());
    }
}
