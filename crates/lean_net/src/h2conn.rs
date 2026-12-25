//! HTTP/2 transport (RFC 9113) on top of the `h2` crate.
//!
//! One dedicated thread (`lean-h2`) runs a `tokio` current-thread runtime. It is started the
//! first time an https request needs it, and stops when the client is dropped. Callers stay
//! blocking: [`H2Manager::request`] hands the request to the runtime and waits on a channel
//! for the response head; the body then arrives as chunks through the same channel and is
//! read through [`H2Body`], a plain `std::io::Read`, so everything above the transport (content
//! decoding, size limits, redirects, cookies, cache, counters) is shared with the HTTP/1.1 path.
//!
//! Connection handling, per origin (`https://host:port`):
//!
//! * The first request of an unknown origin opens a connection whose TLS handshake offers ALPN
//!   `h2, http/1.1` (the *probe*). If the server picks `h2`, the connection becomes the origin's
//!   one shared HTTP/2 connection. If it picks `http/1.1`, the origin is remembered as such
//!   (for a day), the finished TLS connection is parked in the HTTP/1.1 stash, and the
//!   request is told to fall back to the `ureq` path, which picks the parked connection up.
//! * Requests that arrive while the connection is being set up wait for it (one connection
//!   attempt per origin at a time).
//! * Streams beyond the peer's `MAX_CONCURRENT_STREAMS` wait inside `h2` (`SendRequest::ready`).
//! * A connection that has no stream for `idle_timeout` is closed (the handle is dropped, `h2`
//!   sends GOAWAY and ends). The [`SITES_KEPT`] last ones that carried a document stay for
//!   `site_idle_timeout`: that is how long people read before they follow a link.
//! * A connection may have died in silence while nothing was sent: a router forgot it, or the
//!   machine slept. The first request after half of `idle_timeout` goes out together with a `PING`.
//!   One that must not be sent twice, or has a body, waits for the answer to it. If nothing comes
//!   within [`PONG_TIMEOUT`], the connection ends with all its streams.
//! * A connection that fails or receives GOAWAY is dropped from the table; the next request opens
//!   a new one.
//! * A request that fails before any response byte arrived is sent again (at most twice)
//!   when that is safe: nothing of it was sent, the server says that it did not process it (it
//!   refused the stream or sent a GOAWAY that leaves it out), or the connection broke and the
//!   method is idempotent.
//! * Dropping the reader of a response cancels its stream (`RST_STREAM(CANCEL)`).
//!
//! Flow control: windows are 2 MiB per stream and 8 MiB per connection, so that a high
//! bandwidth-delay path is not window-limited, and capacity is given back to the peer when the
//! reader (`H2Body`) takes a chunk off the channel once more than `HIGH_WATER` is queued for it
//! (before that, on arrival: no cross-thread wake-up per chunk). A slow reader therefore slows
//! the sender down, and the data queued for one response never exceeds `HIGH_WATER` plus its
//! stream window (an over-limit body is cancelled by dropping the reader).

use std::collections::HashMap;
use std::future::{poll_fn, Future};
use std::io::{self, Read};
use std::net::{SocketAddr, TcpStream as StdTcp};
use std::pin::{pin, Pin};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::task::Poll;
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use rustls::pki_types::ServerName;
use rustls::ClientConnection;
use tokio::net::TcpStream;
use tokio::sync::Notify;
use ureq::config::Config;
use ureq::http::Uri;

use crate::address::{AddressPolicy, AddressSpace, Spaces};
use crate::conn::{add, lock, micros, CachingResolver, ConnPermit, Counters, Dialed, LeanTls, Limits};
use crate::pipe;
use crate::timing::{Marks, Span};
use crate::upload::UploadBody;
use crate::NetError;

/// How long an `http/1.1` verdict about an origin is trusted before probing for h2 again.
const H1_VERDICT_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// Connections of documents that are kept longer than others.
const SITES_KEPT: usize = 4;
/// How long a connection that was idle may take for any answer.
const PONG_TIMEOUT: Duration = Duration::from_secs(3);
const PROTO_TABLE_MAX: usize = 512;
/// A request is tried at most this many times (first attempt included).
const MAX_TRIES: u8 = 3;
pub(crate) const STREAM_WINDOW: u32 = 2 * 1024 * 1024;
pub(crate) const CONN_WINDOW: u32 = 8 * 1024 * 1024;
const MAX_FRAME: u32 = 64 * 1024;
pub(crate) const MAX_HEADER_LIST: u32 = 256 * 1024;
/// Requests that may wait for one origin's connection to open.
const MAX_QUEUED: usize = 1024;

/// Called with a finished TLS connection that negotiated `http/1.1`: park it for the `ureq` path.
pub(crate) type ParkFn = Box<dyn Fn(String, StdTcp, ClientConnection, ConnPermit) + Send + Sync>;

/// What an origin speaks, as far as we know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Proto {
    H1,
    H2,
}

/// The origin a request goes to.
#[derive(Debug, Clone)]
pub(crate) struct Target {
    /// `scheme://host:port`, the key of every per-origin table.
    pub key: String,
    /// `https://host:port/`, for the resolver.
    pub uri: Uri,
    /// Host name for SNI and certificate checks (no brackets).
    pub host: String,
}

/// Everything the HTTP/2 side needs from the rest of the connection layer.
pub(crate) struct Env {
    pub resolver: Arc<CachingResolver>,
    pub ucfg: Config,
    pub counters: Arc<Counters>,
    pub tls: LeanTls,
    pub connect_timeout: Option<Duration>,
    pub happy_delay: Duration,
    pub idle_timeout: Duration,
    /// The same for a connection that carried a document.
    pub site_idle_timeout: Duration,
    pub spaces: Spaces,
    pub park: ParkFn,
    /// Connection permits: a connection attempt holds one from before the socket is opened.
    pub limits: Arc<Limits>,
    pub proxy: Arc<crate::proxy::ProxyConfig>,
}

/// A request to send over HTTP/2. Header names are lower-cased here; connection-specific headers
/// are dropped (RFC 9113 section 8.2.2).
pub(crate) struct H2Request {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
    /// Replaces `body`; read on the caller's thread ([`Msg::WantBody`]).
    pub upload: Option<UploadBody>,
    /// Overall deadline of the fetch.
    pub deadline: Option<Instant>,
    /// Longest wait for the next chunk of the response (a stalled server).
    pub read_timeout: Option<Duration>,
    /// Which addresses the request may contact.
    pub policy: AddressPolicy,
    /// RFC 9218 urgency (0 first). Requests waiting for the connection to open go in this order.
    pub urgency: u8,
}

pub(crate) struct H2Response {
    pub status: u16,
    /// The other end of the connection and where that is.
    pub peer: (SocketAddr, AddressSpace),
    /// Header names are lower case; duplicates (`set-cookie`) are separate entries.
    pub headers: Vec<(String, String)>,
    pub marks: Marks,
    pub body: H2Body,
}

pub(crate) enum H2Outcome {
    Response(H2Response),
    /// The origin speaks HTTP/1.1 only: use the `ureq` path (a connection is parked for it).
    Fallback,
}

// ---------------------------------------------------------------- messages and cancellation

pub(crate) struct Head {
    pub status: u16,
    pub peer: SocketAddr,
    pub headers: Vec<(String, String)>,
    pub marks: Marks,
    /// HTTP/2 only: gives window back (see [`Cancel::drained`] for HTTP/3).
    pub flow: Option<h2::FlowControl>,
}

/// The pieces of a streamed request body on their way to the runtime thread.
pub(crate) type BodyFeed = tokio::sync::mpsc::Receiver<Result<Bytes, NetError>>;

pub(crate) enum Msg {
    /// The request is out; send its body here.
    WantBody(tokio::sync::mpsc::Sender<Result<Bytes, NetError>>),
    /// Boxed: a channel allocates room for 31 messages at a time, and there is one head.
    Head(Box<Head>),
    /// A chunk, and whether its window was already given back (see `HIGH_WATER`).
    Data(Bytes, bool),
    Done,
    Fail(NetError),
    Fallback,
}

/// Set by the caller when it no longer wants the response (drop, timeout, size limit).
pub(crate) struct Cancel {
    flag: AtomicBool,
    notify: Notify,
    /// Body bytes sent to the caller and not yet read by it.
    pub queued: AtomicUsize,
    /// HTTP/3: `queued` has fallen to [`HIGH_WATER`] again, read on.
    pub drained: Notify,
}

/// While no more than this is queued for the reader, the window of a chunk goes back to the peer
/// at once, on the runtime thread (cheap: no cross-thread wake-up per chunk). Beyond it the window
/// is returned only when the reader takes the chunk, so a slow reader stalls the sender after at
/// most `HIGH_WATER` plus one stream window of queued data.
pub(crate) const HIGH_WATER: usize = 256 * 1024;

impl Cancel {
    fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_one();
    }
    fn is_set(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
}

struct CancelOnDrop(Arc<Cancel>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Run `fut` unless `cancel` fires first (then `None`). `tokio::select!` needs the `macros`
/// feature, which this crate does not enable.
pub(crate) async fn unless_cancelled<F: Future>(cancel: &Cancel, fut: F) -> Option<F::Output> {
    let mut fut = pin!(fut);
    let mut notified = pin!(cancel.notify.notified());
    poll_fn(|cx| {
        if cancel.is_set() || notified.as_mut().poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        match fut.as_mut().poll(cx) {
            Poll::Ready(v) => Poll::Ready(Some(v)),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

pub(crate) struct ReqCmd {
    /// Told about `103` responses, on the runtime thread.
    pub hints: Option<crate::ctl::EarlyHints>,
    pub req: H2Request,
    pub target: Target,
    pub tx: pipe::Sender<Msg>,
    pub cancel: Arc<Cancel>,
    tries: u8,
    /// The request waited for the connection to open.
    waited: bool,
}

impl ReqCmd {
    /// Asks the caller for the body, if there is one to be streamed.
    pub(crate) fn feed(&self) -> Option<BodyFeed> {
        self.req.upload.as_ref()?;
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        let _ = self.tx.send(Msg::WantBody(tx));
        Some(rx)
    }

    /// Whether the body is there for another attempt.
    pub(crate) fn repeatable(&self) -> bool {
        self.req.upload.as_ref().is_none_or(UploadBody::available)
    }

    fn dead(&self) -> bool {
        self.cancel.is_set() || self.req.deadline.is_some_and(|d| Instant::now() >= d)
    }
}

// ---------------------------------------------------------------- the response body reader

/// The body of an HTTP/2 (or HTTP/3) response as a blocking reader. Dropping it cancels the stream.
pub(crate) struct H2Body {
    rx: pipe::Receiver<Msg>,
    cur: Bytes,
    done: bool,
    deadline: Option<Instant>,
    read_timeout: Option<Duration>,
    /// Window is given back to the peer as the reader takes chunks, so a slow reader slows the
    /// sender down (bounded memory: at most one stream window is ever queued).
    flow: Option<h2::FlowControl>,
    /// Bytes handed to the caller whose window has not been given back yet (batched: every
    /// release locks the connection and may wake its task).
    unreleased: usize,
    _cancel: CancelOnDrop,
}

/// Window given back to the peer in steps of at least this much (and at the end of the body).
const RELEASE_STEP: usize = 32 * 1024;

impl H2Body {
    /// The response is a stream: no overall deadline from here on, and `idle` as the longest quiet
    /// time (`None`: for ever).
    pub(crate) fn relax(&mut self, idle: Option<Duration>) {
        self.deadline = None;
        self.read_timeout = idle;
    }

    fn release(&mut self) {
        if self.unreleased > 0 {
            let n = std::mem::take(&mut self.unreleased);
            let _ = self.flow.as_mut().map(|f| f.release_capacity(n));
        }
    }
}

impl Drop for H2Body {
    fn drop(&mut self) {
        self.release();
    }
}

fn earliest(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

impl Read for H2Body {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.cur.is_empty() {
            if self.done {
                return Ok(0);
            }
            let limit = earliest(self.deadline, self.read_timeout.map(|d| Instant::now() + d));
            match self.rx.recv(limit) {
                Ok(Msg::Data(b, released)) => {
                    let before = self._cancel.0.queued.fetch_sub(b.len(), Ordering::AcqRel);
                    if before > HIGH_WATER && before - b.len() <= HIGH_WATER && self.flow.is_none() {
                        self._cancel.0.drained.notify_one();
                    }
                    if !released {
                        self.unreleased += b.len();
                        if self.unreleased >= RELEASE_STEP {
                            self.release();
                        }
                    }
                    self.cur = b;
                }
                Ok(Msg::Done) => {
                    self.done = true;
                    self.release();
                    return Ok(0);
                }
                Ok(Msg::Fail(e)) => {
                    self.done = true;
                    return Err(io::Error::other(e));
                }
                Ok(Msg::Head(_) | Msg::Fallback | Msg::WantBody(_)) => {
                    self.done = true;
                    return Err(io::Error::other(NetError::Protocol("unexpected message in h2 body".into())));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => return Err(io::ErrorKind::TimedOut.into()),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.done = true;
                    return Err(io::Error::other(NetError::Connect("HTTP transport stopped".into())));
                }
            }
        }
        let n = buf.len().min(self.cur.len());
        buf[..n].copy_from_slice(&self.cur[..n]);
        self.cur = self.cur.slice(n..);
        Ok(n)
    }
}

// ---------------------------------------------------------------- protocol table

/// Called with an origin and what it was found to speak.
pub(crate) type VerdictHook = Box<dyn Fn(&str, Proto) + Send + Sync>;

#[derive(Default)]
struct Protos {
    map: Mutex<HashMap<String, (Proto, Instant)>>,
    /// Told about every verdict (the profile remembers them across restarts).
    hook: OnceLock<VerdictHook>,
}

impl Protos {
    fn get(&self, key: &str) -> Option<Proto> {
        let mut m = lock(&self.map);
        match m.get(key) {
            Some((Proto::H1, at)) if at.elapsed() > H1_VERDICT_TTL => {
                m.remove(key);
                None
            }
            Some((p, _)) => Some(*p),
            None => None,
        }
    }

    fn insert(&self, key: &str, p: Proto, age: Duration) {
        let mut m = lock(&self.map);
        if m.len() >= PROTO_TABLE_MAX && !m.contains_key(key) {
            m.clear();
        }
        let now = Instant::now();
        m.insert(key.to_string(), (p, now.checked_sub(age).unwrap_or(now)));
    }

    fn set(&self, key: &str, p: Proto) {
        self.insert(key, p, Duration::ZERO);
        if let Some(h) = self.hook.get() {
            h(key, p);
        }
    }
}

// ---------------------------------------------------------------- manager

/// Front of the HTTP/2 transport: protocol memory per origin, and the runtime thread (lazy).
pub(crate) struct H2Manager {
    env: Arc<Env>,
    protos: Arc<Protos>,
    inner: OnceLock<Option<Arc<Inner>>>,
    /// Dropping it ends the runtime thread.
    _shutdown: OnceLock<tokio::sync::oneshot::Sender<()>>,
}

impl H2Manager {
    pub(crate) fn new(env: Env) -> H2Manager {
        H2Manager { env: Arc::new(env), protos: Arc::new(Protos::default()), inner: OnceLock::new(), _shutdown: OnceLock::new() }
    }

    /// Worth trying h2 on this origin (it is not known to be HTTP/1.1 only).
    pub(crate) fn eligible(&self, key: &str) -> bool {
        self.protos.get(key) != Some(Proto::H1)
    }

    pub(crate) fn proto(&self, key: &str) -> Option<Proto> {
        self.protos.get(key)
    }

    /// Calls `f` with every protocol verdict from now on. Set once; later calls are ignored.
    pub(crate) fn on_verdict(&self, f: VerdictHook) {
        let _ = self.protos.hook.set(f);
    }

    /// Takes over a verdict remembered by an earlier run. An HTTP/1.1 verdict keeps its own
    /// clock: `secs_left` of the usual day remain.
    pub(crate) fn import(&self, key: &str, p: Proto, secs_left: u64) {
        let age = match p {
            Proto::H1 => H1_VERDICT_TTL.saturating_sub(Duration::from_secs(secs_left)),
            Proto::H2 => Duration::ZERO,
        };
        self.protos.insert(key, p, age);
    }

    fn inner(&self) -> Option<&Arc<Inner>> {
        self.inner
            .get_or_init(|| {
                let (htx, hrx) = mpsc::channel::<tokio::runtime::Handle>();
                let (sd_tx, sd_rx) = tokio::sync::oneshot::channel::<()>();
                thread_start(htx, sd_rx)?;
                let handle = hrx.recv().ok()?;
                let _ = self._shutdown.set(sd_tx);
                Some(Arc::new(Inner {
                    env: self.env.clone(),
                    protos: self.protos.clone(),
                    handle,
                    state: Mutex::new(State::default()),
                }))
            })
            .as_ref()
    }

    /// Send `req` over the origin's HTTP/2 connection (opening it if needed) and wait for the
    /// response head. The body is read through the returned [`H2Body`].
    pub(crate) fn request(&self, target: &Target, req: H2Request) -> Result<H2Outcome, NetError> {
        let Some(inner) = self.inner() else { return Ok(H2Outcome::Fallback) };
        self.exchange(target, req, |cmd| inner.submit(cmd))
    }

    /// The runtime, for the HTTP/3 side.
    #[cfg(feature = "http3")]
    pub(crate) fn runtime(&self) -> Option<&tokio::runtime::Handle> {
        self.inner().map(|i| &i.handle)
    }

    #[cfg(feature = "http3")]
    pub(crate) fn env(&self) -> Arc<Env> {
        self.env.clone()
    }

    /// How many origins the table has; `None`: it was never needed.
    #[cfg(test)]
    pub(crate) fn origins(&self) -> Option<usize> {
        self.inner.get()?.as_ref().map(|i| lock(&i.state).origins.len())
    }

    /// Whether the origin has an open connection.
    #[cfg(feature = "http3")]
    pub(crate) fn live(&self, key: &str) -> bool {
        matches!(self.inner.get(), Some(Some(i)) if lock(&i.state).origins.get(key).is_some_and(|o| o.session.is_some()))
    }

    /// Gives a request to a transport on the runtime thread and waits for the response head.
    pub(crate) fn exchange(&self, target: &Target, req: H2Request, submit: impl FnOnce(ReqCmd)) -> Result<H2Outcome, NetError> {
        let (tx, rx) = pipe::channel();
        let cancel = Arc::new(Cancel { flag: AtomicBool::new(false), notify: Notify::new(), queued: AtomicUsize::new(0), drained: Notify::new() });
        let guard = CancelOnDrop(cancel.clone());
        let (deadline, read_timeout) = (req.deadline, req.read_timeout);
        // Connect, handshake and the server's think time all happen before the head arrives.
        let think = read_timeout.unwrap_or(Duration::from_secs(60 * 60));
        let mut head_limit = earliest(deadline, Some(Instant::now() + self.env.connect_timeout.unwrap_or(Duration::from_secs(30)) + think));
        let upload = req.upload.clone();
        let (cancel2, tx2) = (guard.0.clone(), tx.clone());
        crate::ctl::on_cancel(move || {
            // Stops the stream on the runtime, and wakes a reader blocked on the channel.
            cancel2.cancel();
            let _ = tx2.send(Msg::Fail(NetError::Cancelled));
        });
        let cmd = ReqCmd { hints: crate::ctl::hints(), req, target: target.clone(), tx, cancel, tries: 0, waited: false };
        submit(cmd);
        let msg = loop {
            match (rx.recv(head_limit), &upload) {
                (Ok(Msg::WantBody(tx)), Some(u)) => {
                    let mut body = u.open()?;
                    // Ends early if the runtime no longer wants it; the next message says why.
                    while let Some(piece) = body.piece().transpose() {
                        let failed = piece.is_err();
                        if tx.blocking_send(piece).is_err() || failed {
                            break;
                        }
                        // One piece waits no longer than `patience`; many could.
                        if deadline.is_some_and(|d| Instant::now() >= d) {
                            return Err(NetError::Timeout);
                        }
                    }
                    drop(tx);
                    head_limit = earliest(deadline, Some(Instant::now() + think));
                }
                (m, _) => break m,
            }
        };
        match msg {
            Ok(Msg::Head(h)) => Ok(H2Outcome::Response(H2Response {
                status: h.status,
                peer: (h.peer, self.env.spaces.of(h.peer)),
                headers: h.headers,
                marks: h.marks,
                body: H2Body { rx, cur: Bytes::new(), done: false, deadline, read_timeout, flow: h.flow, unreleased: 0, _cancel: guard },
            })),
            Ok(Msg::Fallback) => Ok(H2Outcome::Fallback),
            Ok(Msg::Fail(e)) => Err(e),
            Ok(Msg::Data(..) | Msg::Done | Msg::WantBody(_)) => Err(NetError::Protocol("h2 body before head".into())),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(NetError::Timeout),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(NetError::Connect("HTTP transport stopped".into())),
        }
    }

    /// Close HTTP/2 connections that have been without a stream for at least `min_idle`.
    pub(crate) fn close_idle(&self, min_idle: Duration) -> usize {
        match self.inner.get() {
            Some(Some(inner)) => inner.close_idle(min_idle),
            _ => 0,
        }
    }

    /// Open (or keep) the origin's connection in the background. For an unknown origin this is
    /// the ALPN probe; if the origin turns out to be HTTP/1.1 only, the connection is parked.
    pub(crate) fn preconnect(&self, target: Target, policy: AddressPolicy) {
        if let Some(inner) = self.inner() {
            inner.ensure_connecting(&target, policy);
        }
    }
}

fn thread_start(htx: mpsc::Sender<tokio::runtime::Handle>, sd_rx: tokio::sync::oneshot::Receiver<()>) -> Option<()> {
    std::thread::Builder::new()
        .name("lean-h2".into())
        .stack_size(1024 * 1024)
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build() else {
                return;
            };
            if htx.send(rt.handle().clone()).is_err() {
                return;
            }
            rt.block_on(async {
                let _ = sd_rx.await;
            });
        })
        .ok()
        .map(|_| ())
}

// ---------------------------------------------------------------- runtime side

type SendReq = h2::client::SendRequest<Bytes>;

/// When a connection was set up.
#[derive(Clone, Copy)]
pub(crate) struct Setup {
    pub dns: Span,
    pub connect: Span,
    pub tls_start: Instant,
}

struct Session {
    id: u64,
    send: SendReq,
    peer: SocketAddr,
    setup: Setup,
    active: usize,
    idle_since: Option<Moment>,
    /// It carried a document.
    site: bool,
    ping: Option<Arc<tokio::sync::Mutex<h2::PingPong>>>,
    life: Arc<Life>,
    /// The last time it was asked whether it still works.
    check: Option<Arc<Check>>,
}

/// A point in time that also counts while the machine sleeps, unlike [`Instant`].
#[derive(Clone, Copy)]
struct Moment(Instant, SystemTime);

impl Moment {
    fn now() -> Moment {
        Moment(Instant::now(), SystemTime::now())
    }

    fn elapsed(&self) -> Duration {
        self.0.elapsed().max(self.1.elapsed().unwrap_or_default())
    }
}

/// What is known about a connection besides its streams.
struct Life {
    /// Counts reads that brought something.
    heard: Arc<AtomicU64>,
    /// Closed to end the connection with all its streams.
    dead: tokio::sync::Semaphore,
}

/// Whether a connection that was idle still works.
struct Check {
    /// Closed once that is known.
    over: tokio::sync::Semaphore,
    dead: AtomicBool,
}

impl Check {
    /// Waits for the result. `false`: the connection is dead.
    async fn passed(&self) -> bool {
        let _ = self.over.acquire().await;
        !self.dead.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
struct Origin {
    session: Option<Session>,
    connecting: bool,
    queue: Vec<ReqCmd>,
}

#[derive(Default)]
struct State {
    origins: HashMap<String, Origin>,
    next_id: u64,
}

struct Inner {
    env: Arc<Env>,
    protos: Arc<Protos>,
    handle: tokio::runtime::Handle,
    state: Mutex<State>,
}

enum Connected {
    /// The last part counts the reads that brought something.
    H2(SendReq, Pin<Box<h2::client::Connection<crate::h2guard::Guard<tokio_rustls::client::TlsStream<TcpStream>>, Bytes>>>, Arc<AtomicU64>),
    H1(tokio_rustls::client::TlsStream<TcpStream>),
}

/// Why a stream attempt failed before the caller saw a response head.
struct Fail {
    err: NetError,
    /// Safe to send again on another connection: the request was never processed.
    retry_always: bool,
    /// Safe to send again if the method is idempotent (the connection broke).
    retry_idempotent: bool,
    /// The connection is unusable; drop it from the table.
    kill: bool,
    goaway: bool,
}

/// Heads of a response before the final one, such as `103 Early Hints`.
const MAX_INTERIM: u8 = 32;

/// Forget an origin that has nothing in it (no session, no attempt, nobody waiting), so the table
/// does not grow with every origin ever visited.
fn prune(st: &mut State, key: &str) {
    if st.origins.get(key).is_some_and(|o| o.session.is_none() && !o.connecting && o.queue.is_empty()) {
        st.origins.remove(key);
    }
}

pub(crate) fn blocked() -> NetError {
    NetError::Blocked(crate::client::ADDRESS_BLOCKED.into())
}

pub(crate) fn idempotent(method: &str) -> bool {
    matches!(method, "GET" | "HEAD" | "OPTIONS" | "PUT" | "DELETE" | "TRACE")
}

fn map_h2_error(e: &h2::Error) -> NetError {
    if let Some(io) = e.get_io() {
        return match io.kind() {
            io::ErrorKind::TimedOut => NetError::Timeout,
            _ => NetError::Connect(format!("HTTP/2 connection lost: {io}")),
        };
    }
    if e.is_go_away() {
        return NetError::Connect(format!("HTTP/2 connection closed by the server (GOAWAY): {e}"));
    }
    if e.is_reset() {
        return NetError::Protocol(format!("HTTP/2 stream reset: {e}"));
    }
    NetError::Protocol(format!("HTTP/2 error: {e}"))
}

impl Fail {
    /// An error while getting a stream slot or sending headers: nothing reached the server
    /// unless the headers went out.
    fn before_send(e: &h2::Error) -> Fail {
        Fail { err: map_h2_error(e), retry_always: true, retry_idempotent: true, kill: true, goaway: e.is_go_away() }
    }

    fn at_send(e: &h2::Error) -> Fail {
        let conn = e.is_go_away() || e.is_io() || e.is_remote();
        let refused = e.is_reset() && e.reason() == Some(h2::Reason::REFUSED_STREAM);
        Fail { err: map_h2_error(e), retry_always: conn || refused, retry_idempotent: conn || refused, kill: conn, goaway: e.is_go_away() }
    }

    /// An error after the request went out and before the response head.
    fn after_send(e: &h2::Error) -> Fail {
        // The server says that it did nothing: a GOAWAY only ends streams above the last one it
        // took. One that `h2` makes itself, when the server breaks the protocol, says nothing.
        let unprocessed = e.is_remote() && (e.is_go_away() || (e.is_reset() && e.reason() == Some(h2::Reason::REFUSED_STREAM)));
        let lost = e.is_io() || e.is_go_away() || (e.is_reset() && e.is_remote() && e.reason() == Some(h2::Reason::NO_ERROR));
        Fail {
            err: map_h2_error(e),
            retry_always: unprocessed,
            retry_idempotent: lost,
            kill: e.is_go_away() || e.is_io(),
            goaway: e.is_go_away(),
        }
    }

    fn never(err: NetError) -> Fail {
        Fail { err, retry_always: false, retry_idempotent: false, kill: false, goaway: false }
    }
}

pub(crate) fn build_request(r: &H2Request) -> Result<http::Request<()>, NetError> {
    let bad = |what: &str| NetError::InvalidUrl(format!("bad request ({what})"));
    let method = http::Method::from_bytes(r.method.as_bytes()).map_err(|_| bad("method"))?;
    let mut b = http::Request::builder().method(method).uri(r.url.as_str()).version(http::Version::HTTP_2);
    for (k, v) in &r.headers {
        let lk = k.to_ascii_lowercase();
        // RFC 9113 section 8.2.2: connection-specific fields are not sent; `host` becomes
        // `:authority`; the length is set from the body below.
        if matches!(lk.as_str(), "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "upgrade" | "host" | "content-length") {
            continue;
        }
        if lk == "te" && !v.trim().eq_ignore_ascii_case("trailers") {
            continue;
        }
        let name = http::HeaderName::from_bytes(lk.as_bytes()).map_err(|_| bad("header name"))?;
        let value = http::HeaderValue::from_bytes(v.as_bytes()).map_err(|_| bad("header value"))?;
        b = b.header(name, value);
    }
    let len = match &r.upload {
        Some(u) => u.len(),
        None => (!r.body.is_empty() || matches!(r.method.as_str(), "POST" | "PUT" | "PATCH")).then_some(r.body.len() as u64),
    };
    if let Some(n) = len {
        b = b.header(http::header::CONTENT_LENGTH, n);
    }
    b.body(()).map_err(|_| bad("request"))
}

/// The first `max` header fields as text.
pub(crate) fn header_list(h: &http::HeaderMap, max: usize) -> Vec<(String, String)> {
    h.iter().take(max).map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned())).collect()
}

impl Inner {
    /// Hand a request to its origin: send it on the live connection, or queue it and make sure
    /// one is being opened. Callable from any thread.
    fn submit(self: &Arc<Self>, mut cmd: ReqCmd) {
        if cmd.dead() {
            return;
        }
        let key = cmd.target.key.clone();
        let mut st = lock(&self.state);
        let o = st.origins.entry(key).or_default();
        if let Some(s) = o.session.as_mut() {
            // The connection may be somebody else's, to an address this request must not use.
            if !cmd.req.policy.allows(self.env.spaces.of(s.peer)) {
                let _ = cmd.tx.send(Msg::Fail(blocked()));
                return;
            }
            s.active += 1;
            s.site |= cmd.req.urgency == 0;
            let quiet = s.idle_since.take().map_or(Duration::ZERO, |t| t.elapsed());
            // `h2` takes no other ping before the last one is answered. What still waits for that has
            // had data instead, so this server is slow with pings, or ignores them.
            let ping = s.ping.as_ref().filter(|_| quiet >= self.env.idle_timeout / 2);
            if let Some(ping) = ping.and_then(|p| p.clone().try_lock_owned().ok()) {
                let check = Arc::new(Check { over: tokio::sync::Semaphore::new(0), dead: AtomicBool::new(false) });
                s.check = Some(check.clone());
                self.handle.spawn(self.clone().ask(cmd.target.key.clone(), s.id, ping, s.life.clone(), check));
            }
            // What must not be sent twice waits for the result, so that nothing of it is lost with
            // the connection. A body could also keep the line busy, and the ping would come late.
            let simple = idempotent(&cmd.req.method) && cmd.req.body.is_empty() && cmd.req.upload.is_none();
            let check = s.check.clone().filter(|c| !simple && !c.over.is_closed());
            self.env.counters.h2_peak_streams.fetch_max(s.active as u64, Ordering::Relaxed);
            let mut marks = Marks { reused: !cmd.waited, ..Marks::default() };
            if cmd.waited {
                (marks.dns, marks.connect, marks.tls_start) = (Some(s.setup.dns), Some(s.setup.connect), Some(s.setup.tls_start));
            }
            let (id, send, peer) = (s.id, s.send.clone(), s.peer);
            drop(st);
            self.spawn_stream(id, send, peer, (marks, check), cmd);
            return;
        }
        if o.queue.len() >= MAX_QUEUED {
            let _ = cmd.tx.send(Msg::Fail(NetError::Connect("too many requests waiting for the HTTP/2 connection".into())));
            return;
        }
        let (target, policy) = (cmd.target.clone(), cmd.req.policy);
        cmd.waited = true;
        o.queue.push(cmd);
        drop(st);
        self.ensure_connecting(&target, policy);
    }

    /// Finds out whether a connection still works, and ends it with all its streams if not.
    async fn ask(self: Arc<Self>, key: String, id: u64, mut ping: tokio::sync::OwnedMutexGuard<h2::PingPong>, life: Arc<Life>, check: Arc<Check>) {
        let limit = self.env.connect_timeout.map_or(PONG_TIMEOUT, |t| t.min(PONG_TIMEOUT));
        let before = life.heard.load(Ordering::SeqCst);
        let mut pong = pin!(ping.ping(h2::Ping::opaque()));
        let answered = tokio::time::timeout(limit, pong.as_mut()).await;
        // The answer to a ping can be far behind that to a request.
        let alive = matches!(answered, Ok(Ok(_))) || (answered.is_err() && life.heard.load(Ordering::SeqCst) != before);
        if !alive {
            self.kill_session(&key, id, false);
            check.dead.store(true, Ordering::SeqCst);
            life.dead.close();
        }
        check.over.close();
        if alive && answered.is_err() {
            // Until then there is no other check. Ends with the connection at the latest.
            let _ = pong.await;
        }
    }

    fn spawn_stream(self: &Arc<Self>, id: u64, send: SendReq, peer: SocketAddr, marks: (Marks, Option<Arc<Check>>), cmd: ReqCmd) {
        let me = self.clone();
        self.handle.spawn(async move { me.run_stream(id, send, peer, marks, cmd).await });
    }

    /// Start a connection attempt for the origin, to an address `policy` allows, unless a
    /// connection exists or is under way.
    fn ensure_connecting(self: &Arc<Self>, target: &Target, policy: AddressPolicy) {
        {
            let mut st = lock(&self.state);
            let o = st.origins.entry(target.key.clone()).or_default();
            if o.session.is_some() || o.connecting {
                return;
            }
            o.connecting = true;
        }
        let (me, t) = (self.clone(), target.clone());
        let spawned = std::thread::Builder::new().name("lean-h2-connect".into()).spawn(move || {
            let dialed = me.dial(&t, policy);
            let m2 = me.clone();
            me.handle.spawn(async move { m2.on_connected(t, dialed).await });
        });
        if spawned.is_err() {
            self.connection_failed(&target.key, NetError::Connect("could not start a connect thread".into()));
        }
    }

    /// DNS (shared cache) and TCP (happy eyeballs) on the connecting thread.
    fn dial(&self, t: &Target, policy: AddressPolicy) -> Result<Dialed, NetError> {
        let env = &self.env;
        let d = crate::conn::DialEnv {
            limits: &env.limits,
            resolver: &env.resolver,
            ucfg: &env.ucfg,
            spaces: &env.spaces,
            counters: &env.counters,
            connect_timeout: env.connect_timeout,
            happy_delay: env.happy_delay,
            proxy: &env.proxy,
        };
        crate::conn::dial(&d, &t.key, &t.uri, policy)
    }

    /// An attempt has ended without a session: who waited for it.
    fn give_up(&self, key: &str) -> Vec<ReqCmd> {
        let mut st = lock(&self.state);
        let Some(o) = st.origins.get_mut(key) else { return Vec::new() };
        o.connecting = false;
        let queue = std::mem::take(&mut o.queue);
        prune(&mut st, key);
        queue
    }

    fn connection_failed(self: &Arc<Self>, key: &str, err: NetError) {
        for c in self.give_up(key) {
            // Refused for the request that started the attempt, not for one that may go anywhere.
            if matches!(err, NetError::Blocked(_)) && c.req.policy == AddressPolicy::Any {
                self.submit(c);
            } else {
                let _ = c.tx.send(Msg::Fail(err.clone()));
            }
        }
    }

    async fn on_connected(self: Arc<Self>, t: Target, dialed: Result<Dialed, NetError>) {
        let result = match dialed {
            Ok(d) => match d.stream.peer_addr() {
                Ok(peer) => {
                    let (permit, dns, begun, tls_start) = (d.permit, d.dns, d.tcp.0, Instant::now());
                    let r = self.handshake(&t, d.stream).await;
                    let setup = Setup { dns, connect: (begun, Instant::now()), tls_start };
                    r.map(|c| (c, peer, permit, setup))
                }
                Err(e) => Err(NetError::Connect(e.to_string())),
            },
            Err(e) => Err(e),
        };
        match result {
            Err(e) => self.connection_failed(&t.key, e),
            Ok((Connected::H1(tls), _, permit, _)) => {
                self.protos.set(&t.key, Proto::H1);
                add(&self.env.counters.alpn_http1, 1);
                let (tcp, conn) = tls.into_inner();
                if let Ok(std) = tcp.into_std() {
                    if std.set_nonblocking(false).is_ok() {
                        (self.env.park)(t.key.clone(), std, conn, permit);
                    }
                }
                for c in self.give_up(&t.key) {
                    let _ = c.tx.send(Msg::Fallback);
                }
            }
            Ok((Connected::H2(send, mut conn, heard), peer, permit, setup)) => {
                let life = Arc::new(Life { heard, dead: tokio::sync::Semaphore::new(0) });
                self.protos.set(&t.key, Proto::H2);
                add(&self.env.counters.h2_connections, 1);
                let ping = conn.ping_pong().map(|p| Arc::new(tokio::sync::Mutex::new(p)));
                let (id, queue) = {
                    let mut st = lock(&self.state);
                    st.next_id += 1;
                    let id = st.next_id;
                    let o = st.origins.entry(t.key.clone()).or_default();
                    o.session = Some(Session { id, send, peer, setup, active: 0, idle_since: Some(Moment::now()), site: false, ping, life: life.clone(), check: None });
                    o.connecting = false;
                    (id, std::mem::take(&mut o.queue))
                };
                let (me, key) = (self.clone(), t.key.clone());
                tokio::spawn(async move {
                    {
                        let mut dead = pin!(life.dead.acquire());
                        poll_fn(|cx| match dead.as_mut().poll(cx) {
                            Poll::Ready(_) => Poll::Ready(()),
                            Poll::Pending => conn.as_mut().poll(cx).map(drop),
                        })
                        .await;
                    }
                    // Its streams end with it.
                    drop(conn);
                    // The socket is closed now; the permit goes with it.
                    drop(permit);
                    me.kill_session(&key, id, false);
                });
                let (me, key) = (self.clone(), t.key.clone());
                tokio::spawn(async move { me.reap_when_idle(key, id).await });
                // Requests that waited for the connection go out most urgent first (stable: equal
                // urgency keeps the order they were made in).
                let mut queue = queue;
                queue.sort_by_key(|c| c.req.urgency);
                for c in queue {
                    self.submit(c);
                }
            }
        }
    }

    /// TLS (ALPN `h2, http/1.1`) and, if the server chose h2, the HTTP/2 handshake.
    async fn handshake(&self, t: &Target, std: StdTcp) -> Result<Connected, NetError> {
        let io_err = |e: io::Error| NetError::Connect(e.to_string());
        std.set_nonblocking(true).map_err(io_err)?;
        let tcp = TcpStream::from_std(std).map_err(io_err)?;
        let cfg = self.env.tls.config_h2().map_err(NetError::Tls)?;
        let name = ServerName::try_from(t.host.clone()).map_err(|_| NetError::Tls("invalid DNS name".into()))?;
        let connector = tokio_rustls::TlsConnector::from(cfg);
        let counters = self.env.counters.clone();
        let work = async move {
            let started = Instant::now();
            let tls = connector.connect(name, tcp).await.map_err(|e| {
                let msg = e.to_string();
                let l = msg.to_ascii_lowercase();
                if e.kind() == io::ErrorKind::TimedOut {
                    NetError::Timeout
                } else if e.get_ref().is_some() || l.contains("certificate") || l.contains("handshake") || l.contains("alert") || l.contains("tls") {
                    NetError::Tls(msg)
                } else {
                    NetError::Connect(msg)
                }
            })?;
            add(&counters.tls_micros, micros(started.elapsed()));
            add(&counters.tls_handshakes, 1);
            add(&counters.connections_opened, 1);
            let (_, conn) = tls.get_ref();
            if matches!(conn.handshake_kind(), Some(rustls::HandshakeKind::Resumed)) {
                add(&counters.tls_resumed, 1);
            }
            if conn.alpn_protocol() != Some(b"h2".as_slice()) {
                return Ok(Connected::H1(tls));
            }
            let guard = crate::h2guard::Guard::new(tls);
            let heard = guard.heard.clone();
            let (send, connection) = h2::client::Builder::new()
                .initial_window_size(STREAM_WINDOW)
                .initial_connection_window_size(CONN_WINDOW)
                .max_frame_size(MAX_FRAME)
                .max_header_list_size(MAX_HEADER_LIST)
                .enable_push(false)
                .handshake::<_, Bytes>(guard)
                .await
                .map_err(|e| map_h2_error(&e))?;
            Ok(Connected::H2(send, Box::pin(connection), heard))
        };
        match self.env.connect_timeout {
            Some(d) => tokio::time::timeout(d, work).await.map_err(|_| NetError::Timeout)?,
            None => work.await,
        }
    }

    /// Drop the session when nothing used it for `idle_timeout`, or `site_idle_timeout` if it is one
    /// of the last that carried a document; the connection then ends.
    async fn reap_when_idle(self: Arc<Self>, key: String, id: u64) {
        let (idle, site_idle) = (self.env.idle_timeout, self.env.site_idle_timeout.max(self.env.idle_timeout));
        let mut wait = idle;
        loop {
            // Not for all of a long time: a sleep of the machine does not count for the timer.
            tokio::time::sleep(wait.clamp(Duration::from_millis(50), idle.max(Duration::from_millis(50)))).await;
            let mut st = lock(&self.state);
            let Some(s) = st.origins.get(&key).and_then(|o| o.session.as_ref()).filter(|s| s.id == id) else { return };
            wait = idle;
            let Some(quiet) = s.idle_since.filter(|_| s.active == 0).map(|t| t.elapsed()) else { continue };
            let sites = st.origins.values().filter_map(|o| o.session.as_ref()).filter(|o| o.site);
            let later = sites.filter(|o| o.id != id && o.idle_since.is_none_or(|t| t.elapsed() < quiet)).count();
            let limit = if s.site && later < SITES_KEPT { site_idle } else { idle };
            if quiet >= limit {
                if let Some(o) = st.origins.get_mut(&key) {
                    o.session = None;
                }
                prune(&mut st, &key);
                return;
            }
            wait = limit - quiet;
        }
    }

    /// Forget the session `id` of `key` (it failed, ended or got GOAWAY).
    fn kill_session(&self, key: &str, id: u64, goaway: bool) {
        let mut st = lock(&self.state);
        if let Some(o) = st.origins.get_mut(key) {
            if o.session.as_ref().is_some_and(|s| s.id == id) {
                o.session = None;
                if goaway {
                    add(&self.env.counters.h2_goaways, 1);
                }
                prune(&mut st, key);
            }
        }
    }

    /// Close sessions that have had no stream for `min_idle`. Returns how many.
    fn close_idle(&self, min_idle: Duration) -> usize {
        let mut st = lock(&self.state);
        let keys: Vec<String> = st
            .origins
            .iter()
            .filter(|(_, o)| o.session.as_ref().is_some_and(|s| s.active == 0 && s.idle_since.is_some_and(|t| t.elapsed() >= min_idle)))
            .map(|(k, _)| k.clone())
            .collect();
        for k in &keys {
            if let Some(o) = st.origins.get_mut(k) {
                o.session = None;
            }
            prune(&mut st, k);
        }
        keys.len()
    }

    fn stream_done(&self, key: &str, id: u64) {
        let mut st = lock(&self.state);
        if let Some(s) = st.origins.get_mut(key).and_then(|o| o.session.as_mut()) {
            if s.id == id {
                s.active = s.active.saturating_sub(1);
                if s.active == 0 {
                    s.idle_since = Some(Moment::now());
                }
            }
        }
    }

    async fn run_stream(self: Arc<Self>, id: u64, send: SendReq, peer: SocketAddr, (marks, check): (Marks, Option<Arc<Check>>), mut cmd: ReqCmd) {
        add(&self.env.counters.h2_streams, 1);
        let cancel = cmd.cancel.clone();
        let outcome = {
            let work = async {
                if let Some(c) = &check {
                    if !c.passed().await {
                        // Nothing of it was sent.
                        let err = NetError::Connect("the connection no longer answers".into());
                        return Err(Fail { err, retry_always: true, retry_idempotent: true, kill: true, goaway: false });
                    }
                }
                self.stream_inner(id, send, peer, marks, &cmd).await
            };
            unless_cancelled(&cancel, work).await
        };
        self.stream_done(&cmd.target.key, id);
        let Some(Err(f)) = outcome else { return };
        if f.kill {
            self.kill_session(&cmd.target.key, id, f.goaway);
        }
        let again = (f.retry_always || (f.retry_idempotent && idempotent(&cmd.req.method))) && cmd.tries + 1 < MAX_TRIES && cmd.repeatable();
        if again {
            cmd.tries += 1;
            add(&self.env.counters.h2_retries, 1);
            self.submit(cmd);
        } else {
            let _ = cmd.tx.send(Msg::Fail(f.err));
        }
    }

    /// One attempt. `Err` means nothing was handed to the caller yet; once the head went out,
    /// later failures are reported through the channel and this returns `Ok`.
    async fn stream_inner(&self, id: u64, send: SendReq, peer: SocketAddr, mut marks: Marks, cmd: &ReqCmd) -> Result<(), Fail> {
        let send = send.ready().await;
        let mut send = send.map_err(|e| Fail::before_send(&e))?;
        let req = build_request(&cmd.req).map_err(Fail::never)?;
        let has_body = !cmd.req.body.is_empty() || cmd.req.upload.is_some();
        marks.request_start = Some(Instant::now());
        let (mut resp, mut out) = send.send_request(req, !has_body).map_err(|e| Fail::at_send(&e))?;
        let mut hinted = 0u8;
        let mut poll_head = |cx: &mut std::task::Context<'_>| {
            // `103 Early Hints` (and other interim heads) come before the final one.
            while let Poll::Ready(Some(Ok(info))) = resp.poll_informational(cx) {
                hinted += 1;
                if hinted > MAX_INTERIM {
                    return Poll::Ready(Err(Fail::never(NetError::Protocol("HTTP/2: too many interim responses".into()))));
                }
                if let (Some(h), 103, true) = (&cmd.hints, info.status().as_u16(), hinted <= 8) {
                    (h.0)(&header_list(info.headers(), 64));
                }
            }
            std::pin::Pin::new(&mut resp).poll(cx).map_err(|e| Fail::after_send(&e))
        };
        let mut early = None;
        if has_body {
            // Boxed, so that the many streams without a body do not keep room for this.
            let mut sending = Box::pin(async {
                match cmd.feed() {
                    Some(feed) => send_feed(&mut out, feed, cmd.req.read_timeout).await,
                    None => send_body(&mut out, &cmd.req.body, true).await.map(drop).map_err(|e| Fail::after_send(&e)),
                }
            });
            let sent = poll_fn(|cx| {
                if early.is_none() {
                    if let Poll::Ready(r) = poll_head(cx) {
                        early = Some(r);
                    }
                }
                // A refusal needs no more of the body. Any other early answer may go with a server
                // that is still reading. A failure ends it all, also if the next piece of the body
                // is not there yet.
                if early.as_ref().is_some_and(|r| r.as_ref().map_or(true, |r| r.status().as_u16() >= 400)) {
                    return Poll::Ready(Ok(()));
                }
                sending.as_mut().poll(cx)
            })
            .await;
            match (sent, &early) {
                (Err(_), Some(Ok(_))) | (Ok(()), _) => {}
                (Err(f), _) => return Err(f),
            }
        }
        marks.request_sent = Some(Instant::now());
        let resp = match early {
            Some(r) => r,
            None => poll_fn(poll_head).await,
        };
        let resp = resp?;
        // Kept open for as long as the response is read: dropping it earlier would reset the
        // stream if the body was not sent in full.
        let _out = out;
        marks.first_byte = Some(Instant::now());
        let (parts, mut recv) = resp.into_parts();
        let headers = header_list(&parts.headers, usize::MAX);
        let mut flow = recv.flow_control().clone();
        if cmd.tx.send(Msg::Head(Box::new(Head { status: parts.status.as_u16(), peer, headers, marks, flow: Some(flow.clone()) }))).is_err() {
            return Ok(());
        }
        loop {
            match poll_fn(|cx| recv.poll_data(cx)).await {
                None => break,
                Some(Ok(chunk)) => {
                    // Give the window back now unless the reader is behind (`HIGH_WATER`); then
                    // the reader gives it back as it takes the chunk.
                    let n = chunk.len();
                    let queued = cmd.cancel.queued.fetch_add(n, Ordering::AcqRel) + n;
                    let released = queued <= HIGH_WATER;
                    if released {
                        let _ = flow.release_capacity(n);
                    }
                    if cmd.tx.send(Msg::Data(chunk, released)).is_err() {
                        return Ok(());
                    }
                }
                Some(Err(e)) => {
                    if e.is_go_away() || e.is_io() {
                        self.kill_session(&cmd.target.key, id, e.is_go_away());
                    }
                    let _ = cmd.tx.send(Msg::Fail(map_h2_error(&e)));
                    return Ok(());
                }
            }
        }
        let _ = cmd.tx.send(Msg::Done);
        Ok(())
    }
}

/// Send a request body with flow control: wait for window, send what fits. `false`: the server
/// wants no more of it.
async fn send_body(out: &mut h2::SendStream<Bytes>, body: &Bytes, end: bool) -> Result<bool, h2::Error> {
    let mut sent = 0;
    while sent < body.len() {
        out.reserve_capacity(body.len() - sent);
        let cap = match poll_fn(|cx| out.poll_capacity(cx)).await {
            Some(Ok(c)) => c,
            Some(Err(e)) => return Err(e),
            // The server ended the stream. Why, and whether it has answered (RFC 9113 section 8.1
            // allows that before the body is complete), comes out of the response.
            None => return Ok(false),
        };
        if cap == 0 {
            continue;
        }
        let n = cap.min(body.len() - sent);
        let last = end && sent + n == body.len();
        out.send_data(body.slice(sent..sent + n), last)?;
        sent += n;
    }
    Ok(true)
}

/// Sends a streamed body as its pieces come. `patience`: longest wait for the server to take one.
async fn send_feed(out: &mut h2::SendStream<Bytes>, mut feed: BodyFeed, patience: Option<Duration>) -> Result<(), Fail> {
    loop {
        let next = {
            let mut next = pin!(feed.recv());
            poll_fn(|cx| match out.poll_reset(cx) {
                // Why comes out of the response.
                Poll::Ready(_) => Poll::Ready(None),
                Poll::Pending => next.as_mut().poll(cx).map(Some),
            })
            .await
        };
        let Some(piece) = next else { return Ok(()) };
        let Some(piece) = piece else { break };
        let piece = match piece {
            Ok(p) => p,
            Err(e) => {
                out.send_reset(h2::Reason::CANCEL);
                return Err(Fail::never(e));
            }
        };
        let sent = match patience {
            Some(d) => tokio::time::timeout(d, send_body(out, &piece, false)).await.map_err(|_| Fail::never(NetError::Timeout))?,
            None => send_body(out, &piece, false).await,
        };
        if !sent.map_err(|e| Fail::after_send(&e))? {
            return Ok(());
        }
    }
    out.send_data(Bytes::new(), true).map_err(|e| Fail::after_send(&e))
}
