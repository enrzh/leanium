//! HTTP/3 transport (RFC 9114) on `quinn` and the `h3` crate; feature `http3`.
//!
//! It runs on the `lean-h2` thread and speaks the same messages to the callers as `h2conn.rs`, so
//! everything above it is shared. What is different is when it is used:
//!
//! * An origin is tried over HTTP/3 only after an `Alt-Svc` header said so, on a page of the same
//!   top-level site (the profile remembers it; see `altsvc.rs`). The first visit is never HTTP/3.
//! * A live HTTP/3 connection is used. Failing that, a live HTTP/2 connection is used, and no
//!   second connection is opened beside it.
//! * With neither, the QUIC handshake gets a head start of [`HEAD_START`] over TCP. The request
//!   takes whatever is there then; a QUIC connection that comes later serves later requests.
//! * A handshake that fails, or a connection that times out, marks the origin broken: no attempt
//!   for 5 minutes, doubling with every failure up to a day, until one succeeds. So where UDP is
//!   blocked an origin costs one head start, not one per page.
//! * A request that fails before any byte of the response goes to the TCP side if it is safe to
//!   repeat (never processed, or an idempotent method).
//!
//! Address policy: names are resolved by the shared resolver, addresses the policy forbids are
//! dropped before the first datagram, and each request that wants to use a live connection has the
//! peer checked against its own policy. A connection (attempt) holds a permit like any other; none
//! is waited for, without one the request uses TCP. Early data (0-RTT) is off.
//!
//! Memory: one UDP socket per address family while connections exist, with the receive buffer cut
//! to ordinary datagram sizes; windows as for HTTP/2 (2 MiB per stream, 8 MiB per connection); a
//! body stops being read from the connection while more than `HIGH_WATER` waits for its reader.
//! What a server can make the `h3` crate buffer is limited by `h3guard.rs`.

use std::collections::HashMap;
use std::future::{poll_fn, Future};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::pin::{pin, Pin};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::task::Poll;
use std::time::{Duration, Instant};

use bytes::{Buf, BufMut, Bytes, BytesMut};
use h3::error::{ConnectionError, StreamError};
use ureq::unversioned::resolver::Resolver as _;

use crate::address::AddressPolicy;
use crate::conn::{add, background_timeout, interleave_families, lock, ConnPermit};
use crate::h2conn::{blocked, build_request, header_list, idempotent, unless_cancelled, Env, Head, Msg, ReqCmd, Setup, Target, HIGH_WATER, MAX_HEADER_LIST};
use crate::h3guard::{Bidi, Conn, Open};
use crate::timing::Marks;
use crate::NetError;

/// How long a request waits for the QUIC handshake before TCP is used as well.
const HEAD_START: Duration = Duration::from_millis(300);
/// Longest a handshake may take.
const HANDSHAKE_MAX: Duration = Duration::from_secs(10);
/// First and longest time an origin is left alone after a failure.
const BROKEN_MIN: Duration = Duration::from_secs(5 * 60);
const BROKEN_MAX: Duration = Duration::from_secs(24 * 3600);
/// Origins with something to remember (a connection, an attempt, a failure).
const MAX_ORIGINS: usize = 512;
/// Body bytes gathered into one message for the reader. QUIC delivers a datagram at a time.
const GATHER: usize = 16 * 1024;

type SendReq = h3::client::SendRequest<Open, Bytes>;
type Stream = h3::client::RequestStream<Bidi, Bytes>;

struct Session {
    id: u64,
    send: SendReq,
    peer: SocketAddr,
    setup: Setup,
    active: usize,
    idle_since: Instant,
}

#[derive(Default)]
struct Origin {
    session: Option<Session>,
    connecting: Option<Instant>,
    /// Not to be tried before this, after so many failures in a row.
    broken: Option<(Instant, u32)>,
}

#[derive(Default)]
struct State {
    origins: HashMap<String, Origin>,
    /// The sockets, IPv4 and IPv6, while they are needed.
    endpoints: [Option<quinn::Endpoint>; 2],
    next_id: u64,
}

struct Inner {
    env: Arc<Env>,
    state: Mutex<State>,
    /// An attempt ended.
    changed: Condvar,
    config: OnceLock<Option<quinn::ClientConfig>>,
}

/// The right to put one stream on a connection.
pub(crate) struct Lease {
    id: u64,
    send: SendReq,
    peer: SocketAddr,
    marks: Marks,
}

pub(crate) struct H3Manager(Arc<Inner>);

impl H3Manager {
    pub(crate) fn new(env: Arc<Env>) -> H3Manager {
        H3Manager(Arc::new(Inner { env, state: Mutex::default(), changed: Condvar::new(), config: OnceLock::new() }))
    }

    /// A connection to send a request to `t` on, by the rules above. `tcp_live`: there is an open
    /// HTTP/2 connection.
    pub(crate) fn lease(&self, rt: &tokio::runtime::Handle, t: &Target, port: u16, policy: AddressPolicy, tcp_live: bool) -> Option<Lease> {
        let me = &self.0;
        let mut waited = false;
        loop {
            let mut st = lock(&me.state);
            let o = st.origins.get_mut(&t.key);
            if let Some(s) = o.as_ref().and_then(|o| o.session.as_ref()) {
                if !policy.allows(me.env.spaces.of(s.peer)) {
                    return None;
                }
                let mut marks = Marks { reused: !waited, ..Marks::default() };
                if waited {
                    (marks.dns, marks.connect, marks.tls_start) = (Some(s.setup.dns), Some(s.setup.connect), Some(s.setup.tls_start));
                }
                let lease = Lease { id: s.id, send: s.send.clone(), peer: s.peer, marks };
                if let Some(s) = o.and_then(|o| o.session.as_mut()) {
                    s.active += 1;
                }
                return Some(lease);
            }
            if tcp_live {
                return None;
            }
            match o.and_then(|o| o.connecting) {
                Some(since) => {
                    let left = HEAD_START.saturating_sub(since.elapsed());
                    if left.is_zero() || crate::ctl::cancelled() {
                        add(&me.env.counters.h3_fallbacks, 1);
                        return None;
                    }
                    waited = true;
                    let _ = me.changed.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner());
                }
                // The attempt this request waited for has failed.
                None if waited => {
                    add(&me.env.counters.h3_fallbacks, 1);
                    return None;
                }
                None => {
                    drop(st);
                    waited = true;
                    if !me.connect(rt, t, port, policy) {
                        return None;
                    }
                }
            }
        }
    }

    /// Opens a connection in the background unless there is one, or the origin is broken. Returns
    /// whether one is (being) opened.
    pub(crate) fn connect(&self, rt: &tokio::runtime::Handle, t: &Target, port: u16, policy: AddressPolicy) -> bool {
        self.0.connect(rt, t, port, policy)
    }

    /// Sends `cmd` on the leased connection; the answer comes through its channel, `Fallback`
    /// meaning that TCP should be tried.
    pub(crate) fn send(&self, rt: &tokio::runtime::Handle, lease: Lease, cmd: ReqCmd) {
        rt.spawn(self.0.clone().run_stream(lease, cmd));
    }

    /// The origin's answer over HTTP/3 was no use (421): leave it alone for a while.
    pub(crate) fn distrust(&self, key: &str) {
        self.0.failed(key);
    }

    /// Closes connections without a stream for at least `min_idle`.
    pub(crate) fn close_idle(&self, min_idle: Duration) -> usize {
        let mut st = lock(&self.0.state);
        let mut n = 0;
        for o in st.origins.values_mut() {
            if o.session.as_ref().is_some_and(|s| s.active == 0 && s.idle_since.elapsed() >= min_idle) {
                o.session = None;
                n += 1;
            }
        }
        st.tidy();
        n
    }
}

impl State {
    /// Forgets origins with nothing to remember, and the sockets when nobody uses them.
    fn tidy(&mut self) {
        let now = Instant::now();
        self.origins.retain(|_, o| o.session.is_some() || o.connecting.is_some() || o.broken.is_some_and(|b| b.0 + BROKEN_MAX > now));
        if self.origins.values().all(|o| o.session.is_none() && o.connecting.is_none()) {
            self.endpoints = [None, None];
        }
    }
}

struct Connected {
    driver: h3::client::Connection<Conn, Bytes>,
    send: SendReq,
    peer: SocketAddr,
    setup: Setup,
}

impl Inner {
    fn connect(self: &Arc<Self>, rt: &tokio::runtime::Handle, t: &Target, port: u16, policy: AddressPolicy) -> bool {
        {
            let mut st = lock(&self.state);
            if st.origins.len() >= MAX_ORIGINS && !st.origins.contains_key(&t.key) {
                return false;
            }
            let o = st.origins.entry(t.key.clone()).or_default();
            if o.session.is_some() || o.connecting.is_some() {
                return true;
            }
            if o.broken.is_some_and(|b| b.0 > Instant::now()) {
                return false;
            }
            o.connecting = Some(Instant::now());
        }
        // No waiting for a permit: TCP is there.
        let Ok(permit) = self.env.limits.try_reserve(&t.key) else {
            self.connecting_over(&t.key);
            return false;
        };
        let (me, t2, rt2) = (self.clone(), t.clone(), rt.clone());
        let spawned = std::thread::Builder::new().name("lean-h3-dns".into()).stack_size(256 * 1024).spawn(move || {
            let begun = Instant::now();
            let env = &me.env;
            let timeout = env.connect_timeout.unwrap_or(HANDSHAKE_MAX).min(HANDSHAKE_MAX);
            let found = env.resolver.resolve(&t2.uri, &env.ucfg, background_timeout(Some(timeout)));
            let addrs: Vec<SocketAddr> = found.iter().flat_map(|a| a.iter()).filter(|a| policy.allows(env.spaces.of(**a))).map(|a| SocketAddr::new(a.ip(), port)).collect();
            if addrs.is_empty() {
                // Not QUIC's fault: the TCP side reports it.
                return me.connecting_over(&t2.key);
            }
            let dns = (begun, Instant::now());
            rt2.spawn(me.clone().open(t2, addrs, permit, dns, timeout));
        });
        if spawned.is_err() {
            self.connecting_over(&t.key);
        }
        spawned.is_ok()
    }

    fn connecting_over(&self, key: &str) {
        let mut st = lock(&self.state);
        if let Some(o) = st.origins.get_mut(key) {
            o.connecting = None;
        }
        st.tidy();
        drop(st);
        self.changed.notify_all();
    }

    fn failed(&self, key: &str) {
        let mut st = lock(&self.state);
        let o = st.origins.entry(key.to_string()).or_default();
        let n = o.broken.map_or(0, |b| b.1);
        o.broken = Some((Instant::now() + (BROKEN_MIN * 2u32.pow(n.min(16))).min(BROKEN_MAX), n + 1));
        o.session = None;
    }

    async fn open(self: Arc<Self>, t: Target, addrs: Vec<SocketAddr>, permit: ConnPermit, dns: crate::timing::Span, timeout: Duration) {
        let c = match tokio::time::timeout(timeout, self.handshake(&t, &addrs, dns)).await {
            Ok(Ok(c)) => c,
            _ => {
                self.failed(&t.key);
                return self.connecting_over(&t.key);
            }
        };
        add(&self.env.counters.h3_connections, 1);
        add(&self.env.counters.connections_opened, 1);
        let id = {
            let mut st = lock(&self.state);
            st.next_id += 1;
            let id = st.next_id;
            let o = st.origins.entry(t.key.clone()).or_default();
            o.session = Some(Session { id, send: c.send, peer: c.peer, setup: c.setup, active: 0, idle_since: Instant::now() });
            o.connecting = None;
            id
        };
        self.changed.notify_all();
        let (me, key, idle, mut driver) = (self.clone(), t.key.clone(), self.env.idle_timeout, c.driver);
        tokio::spawn(async move {
            let mut closed = pin!(poll_fn(|cx| driver.poll_close(cx)));
            let step = (idle / 2).max(Duration::from_millis(50));
            let end = loop {
                // Whichever comes first: the end of the connection, or time to look for idleness.
                let mut tick = pin!(tokio::time::sleep(step));
                let end = poll_fn(|cx| match closed.as_mut().poll(cx) {
                    Poll::Ready(e) => Poll::Ready(Some(e)),
                    Poll::Pending => tick.as_mut().poll(cx).map(|()| None),
                });
                if let Some(e) = end.await {
                    break e;
                }
                me.drop_session(&key, id, Some(idle));
            };
            drop(permit);
            if matches!(end, ConnectionError::Timeout { .. }) {
                me.failed(&key);
            }
            me.drop_session(&key, id, None);
        });
    }

    /// Drops the session `id`, with `idle` only if it was without a stream for that long.
    fn drop_session(&self, key: &str, id: u64, idle: Option<Duration>) {
        let mut st = lock(&self.state);
        if let Some(o) = st.origins.get_mut(key) {
            if o.session.as_ref().is_some_and(|s| s.id == id && idle.is_none_or(|d| s.active == 0 && s.idle_since.elapsed() >= d)) {
                o.session = None;
            }
        }
        st.tidy();
    }

    fn config(&self) -> Option<quinn::ClientConfig> {
        let make = || {
            let tls = self.env.tls.config_h3().ok()?;
            let mut c = quinn::ClientConfig::new(Arc::new(quinn::crypto::rustls::QuicClientConfig::try_from(tls).ok()?));
            let mut tr = quinn::TransportConfig::default();
            tr.stream_receive_window(crate::h2conn::STREAM_WINDOW.into())
                .receive_window(crate::h2conn::CONN_WINDOW.into())
                .send_window(2 * 1024 * 1024)
                // The server opens three (control and the two of QPACK); room for unknown ones.
                .max_concurrent_uni_streams(8u32.into())
                .max_concurrent_bidi_streams(0u32.into())
                .datagram_receive_buffer_size(None)
                // Notices a dead path under a waiting request within the idle timeout, and keeps
                // the way through address translators open.
                .keep_alive_interval(Some(Duration::from_secs(10)))
                .max_idle_timeout(Some(quinn::IdleTimeout::try_from(Duration::from_secs(30)).ok()?));
            c.transport_config(Arc::new(tr));
            Some(c)
        };
        self.config.get_or_init(make).clone()
    }

    fn endpoint(&self, v6: bool) -> Option<quinn::Endpoint> {
        let mut st = lock(&self.state);
        let slot = &mut st.endpoints[usize::from(v6)];
        if slot.is_none() {
            let any: SocketAddr = if v6 { (Ipv6Addr::UNSPECIFIED, 0).into() } else { (Ipv4Addr::UNSPECIFIED, 0).into() };
            let mut cfg = quinn::EndpointConfig::default();
            // The receive buffer is 32 of these.
            cfg.max_udp_payload_size(1472).ok()?;
            *slot = quinn::Endpoint::new(cfg, None, UdpSocket::bind(any).ok()?, Arc::new(quinn::TokioRuntime)).ok();
        }
        slot.clone()
    }

    async fn dial(&self, host: &str, addr: SocketAddr) -> Option<quinn::Connection> {
        let c = self.endpoint(addr.is_ipv6())?.connect_with(self.config()?, addr, host).ok()?.await.ok()?;
        let data = c.handshake_data()?.downcast::<quinn::crypto::rustls::HandshakeData>().ok()?;
        (data.protocol.as_deref() == Some(b"h3")).then_some(c)
    }

    /// QUIC and HTTP/3 set-up with the first address of each family, the second a little later.
    async fn handshake(&self, t: &Target, addrs: &[SocketAddr], dns: crate::timing::Span) -> Result<Connected, ()> {
        let begun = Instant::now();
        let order = interleave_families(addrs);
        let first = *order.first().ok_or(())?;
        let second = order.get(1).copied().filter(|a| a.is_ipv6() != first.is_ipv6());
        let mut a = pin!(self.dial(&t.host, first));
        let mut b: Pin<Box<dyn Future<Output = Option<quinn::Connection>> + Send + '_>> = Box::pin(async {
            tokio::time::sleep(self.env.happy_delay).await;
            self.dial(&t.host, second?).await
        });
        let (mut a_over, mut b_over) = (false, false);
        let conn = poll_fn(|cx| {
            for (fut, over) in [(a.as_mut() as Pin<&mut (dyn Future<Output = _> + Send)>, &mut a_over), (b.as_mut(), &mut b_over)] {
                if !*over {
                    if let Poll::Ready(r) = fut.poll(cx) {
                        *over = true;
                        if r.is_some() {
                            return Poll::Ready(r);
                        }
                    }
                }
            }
            if a_over && b_over { Poll::Ready(None) } else { Poll::Pending }
        });
        let conn = conn.await.ok_or(())?;
        let peer = conn.remote_address();
        let (driver, send) = h3::client::builder()
            .max_field_section_size(u64::from(MAX_HEADER_LIST))
            .send_grease(false)
            .build::<_, _, Bytes>(Conn(h3_quinn::Connection::new(conn)))
            .await
            .map_err(|_| ())?;
        Ok(Connected { driver, send, peer, setup: Setup { dns, connect: (begun, Instant::now()), tls_start: begun } })
    }

    async fn run_stream(self: Arc<Self>, lease: Lease, cmd: ReqCmd) {
        add(&self.env.counters.h3_streams, 1);
        let (id, cancel) = (lease.id, cmd.cancel.clone());
        let outcome = unless_cancelled(&cancel, self.stream(lease, &cmd)).await;
        {
            let mut st = lock(&self.state);
            if let Some(s) = st.origins.get_mut(&cmd.target.key).and_then(|o| o.session.as_mut()).filter(|s| s.id == id) {
                s.active = s.active.saturating_sub(1);
                s.idle_since = Instant::now();
            }
        }
        if let Some(Err(f)) = outcome {
            if f.lost {
                self.drop_session(&cmd.target.key, id, None);
            }
            let ours = matches!(f.err, NetError::Io(_));
            let again = (f.unprocessed || idempotent(&cmd.req.method)) && !ours && cmd.repeatable();
            if again {
                add(&self.env.counters.h3_fallbacks, 1);
            }
            let _ = cmd.tx.send(if again { Msg::Fallback } else { Msg::Fail(f.err) });
        }
    }

    /// Like `stream_inner` in `h2conn.rs`: `Err` only while the caller has seen nothing.
    async fn stream(&self, lease: Lease, cmd: &ReqCmd) -> Result<(), Fail> {
        let Lease { mut send, peer, mut marks, .. } = lease;
        if !cmd.req.policy.allows(self.env.spaces.of(peer)) {
            return Err(Fail { err: blocked(), unprocessed: true, lost: false });
        }
        let req = build_request(&cmd.req).map_err(|err| Fail { err, unprocessed: true, lost: false })?;
        marks.request_start = Some(Instant::now());
        let mut s = Sending { s: send.send_request(req).await.map_err(|e| Fail::new(e, true))?, finished: false };
        // A server may answer without reading the body; then its answer counts.
        let mut wanted = true;
        let mut feed = cmd.feed();
        let mut body = cmd.req.body.clone();
        while wanted {
            let piece = match &mut feed {
                Some(f) => match f.recv().await {
                    Some(Ok(p)) => p,
                    Some(Err(err)) => return Err(Fail { err, unprocessed: false, lost: false }),
                    None => break,
                },
                None if body.is_empty() => break,
                None => body.split_to(body.len().min(GATHER)),
            };
            // The transport holds what has not been acknowledged (at most its send window).
            let patience = cmd.req.read_timeout.unwrap_or(Duration::from_secs(3600));
            match tokio::time::timeout(patience, s.s.send_data(piece)).await {
                Ok(Ok(())) => {}
                Ok(Err(StreamError::RemoteTerminate { .. })) => wanted = false,
                Ok(Err(e)) => return Err(Fail::new(e, false)),
                Err(_) => return Err(Fail { err: NetError::Timeout, unprocessed: false, lost: false }),
            }
        }
        drop(feed);
        if wanted {
            match s.s.finish().await {
                Ok(()) => s.finished = true,
                Err(StreamError::RemoteTerminate { .. }) => {}
                Err(e) => return Err(Fail::new(e, false)),
            }
        }
        marks.request_sent = Some(Instant::now());
        let mut hinted = 0u8;
        let resp = loop {
            let r = s.s.recv_response().await.map_err(|e| Fail::new(e, false))?;
            if !r.status().is_informational() {
                break r;
            }
            hinted += 1;
            if hinted > 32 {
                return Err(Fail { err: NetError::Protocol("HTTP/3: too many interim responses".into()), unprocessed: false, lost: false });
            }
            if let (Some(h), 103, true) = (&cmd.hints, r.status().as_u16(), hinted <= 8) {
                (h.0)(&header_list(r.headers(), 64));
            }
        };
        marks.first_byte = Some(Instant::now());
        let length = resp.headers().get(http::header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok());
        let status = resp.status().as_u16();
        let head = Head { status, peer, headers: header_list(resp.headers(), usize::MAX), marks, flow: None };
        if cmd.tx.send(Msg::Head(Box::new(head))).is_err() {
            return Ok(());
        }
        let mut total = 0u64;
        let end = loop {
            while cmd.cancel.queued.load(Ordering::Acquire) > HIGH_WATER {
                cmd.cancel.drained.notified().await;
            }
            let (chunk, end) = poll_fn(|cx| gather(&mut s.s, cx)).await;
            if !chunk.is_empty() {
                total += chunk.len() as u64;
                cmd.cancel.queued.fetch_add(chunk.len(), Ordering::AcqRel);
                if cmd.tx.send(Msg::Data(chunk, true)).is_err() {
                    return Ok(());
                }
            }
            if let Some(end) = end {
                break end;
            }
        };
        let short = cmd.req.method != "HEAD" && status != 304 && length.is_some_and(|l| l != total);
        let _ = cmd.tx.send(match end {
            Ok(()) if short => Msg::Fail(NetError::Protocol("HTTP/3: the body does not have the announced length".into())),
            Ok(()) => Msg::Done,
            Err(e) => Msg::Fail(map_error(&e)),
        });
        Ok(())
    }
}

/// Resets the request if it is given up before it was sent in full: dropping the stream alone
/// would end it properly.
struct Sending {
    s: Stream,
    finished: bool,
}

impl Drop for Sending {
    fn drop(&mut self) {
        if !self.finished {
            self.s.stop_stream(h3::error::Code::H3_REQUEST_CANCELLED);
        }
    }
}

/// What has arrived of the body, up to about [`GATHER`], and how it ended if it did.
fn gather(s: &mut Stream, cx: &mut std::task::Context<'_>) -> Poll<(Bytes, Option<Result<(), StreamError>>)> {
    let mut one = Bytes::new();
    let mut many = BytesMut::new();
    loop {
        let end = match s.poll_recv_data(cx) {
            Poll::Pending if one.is_empty() && many.is_empty() => return Poll::Pending,
            Poll::Pending => None,
            Poll::Ready(Ok(Some(mut b))) => {
                if one.is_empty() && many.is_empty() {
                    one = b.copy_to_bytes(b.remaining());
                } else {
                    if many.is_empty() {
                        many.reserve(GATHER);
                        many.put(std::mem::take(&mut one));
                    }
                    many.put(b);
                }
                if one.len() + many.len() < GATHER - 1500 {
                    continue;
                }
                None
            }
            Poll::Ready(Ok(None)) => Some(Ok(())),
            Poll::Ready(Err(e)) => Some(Err(e)),
        };
        return Poll::Ready((if many.is_empty() { one } else { many.freeze() }, end));
    }
}

struct Fail {
    err: NetError,
    /// The server has not acted on the request.
    unprocessed: bool,
    /// The connection is of no further use.
    lost: bool,
}

impl Fail {
    fn new(e: StreamError, before_sending: bool) -> Fail {
        let rejected = matches!(&e, StreamError::RemoteTerminate { code, .. } if *code == h3::error::Code::H3_REQUEST_REJECTED);
        let lost = matches!(e, StreamError::ConnectionError { .. } | StreamError::RemoteClosing { .. });
        Fail { err: map_error(&e), unprocessed: before_sending || rejected, lost }
    }
}

fn map_error(e: &StreamError) -> NetError {
    match e {
        StreamError::ConnectionError { 0: ConnectionError::Timeout { .. }, .. } => NetError::Timeout,
        StreamError::ConnectionError { 0: c, .. } => NetError::Connect(format!("HTTP/3 connection lost: {c}")),
        e => NetError::Protocol(format!("HTTP/3: {e}")),
    }
}
