//! Connection layer under `ureq`: DNS cache, happy-eyeballs TCP, one shared TLS
//! configuration with session resumption, a stash of pre-opened connections
//! (`preconnect`), and counters that say where the time goes.
//!
//! Measured before this module existed (stock `ureq` agent): the resolver ran on
//! every request, even for reused connections, and `configure_request` with a timeout
//! made `ureq` build a fresh rustls `ClientConfig` per connection, so TLS session
//! resumption never happened. Both are fixed here by owning the resolver and the
//! TLS connector.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use ureq::config::Config;
use ureq::http::Uri;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout, Transport,
    TransportAdapter,
};
use ureq::Error as UError;

use crate::address::{permitted, use_peer, AddressPolicy, AddressSpace, PolicyGuard, Spaces};
use crate::doh::{Answer, Doh};
use crate::proxy::{ProxyConfig, ProxyServer};
use crate::timing::{note, Span};

/// Counters of the connection layer. All values are totals since the client was created.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NetStats {
    /// HTTP exchanges sent over the wire (every redirect hop counts; cache hits do not).
    pub requests: u64,
    /// DNS lookups that went to the system resolver.
    pub dns_lookups: u64,
    /// Lookups answered from the DNS cache.
    pub dns_cache_hits: u64,
    /// Time spent in system DNS lookups, microseconds.
    pub dns_micros: u64,
    /// New connections established (TCP, plus TLS for https), including preconnects.
    pub connections_opened: u64,
    /// Time spent connecting TCP sockets, microseconds (summed over connections).
    pub tcp_micros: u64,
    /// Time spent in TLS handshakes, microseconds (summed over connections).
    pub tls_micros: u64,
    /// TLS handshakes performed.
    pub tls_handshakes: u64,
    /// Of those, handshakes that resumed an earlier session.
    pub tls_resumed: u64,
    /// `preconnect` connections requested.
    pub preconnects_started: u64,
    /// Preconnections that finished and were parked.
    pub preconnects_ready: u64,
    /// Requests that took a parked preconnection instead of connecting.
    pub preconnect_hits: u64,
    /// [`Client::preconnect_for`](crate::Client::preconnect_for) calls refused because the page
    /// already preconnected to [`ClientConfig::max_preconnect_origins`](crate::ClientConfig::max_preconnect_origins) origins.
    pub preconnects_refused: u64,
    /// Highest number of requests in flight to one host at the same time.
    pub peak_host_concurrency: u64,
    /// Highest number of open connections (in use, idle or being opened) to one origin at
    /// the same time. Never above `max_connections_per_host`.
    pub peak_host_connections: u64,
    /// Highest number of open HTTP/1.1 and HTTP/2 connections in total at the same time.
    /// Never above `max_connections_total`.
    pub peak_total_connections: u64,
    /// Connections open right now (in use, idle or being opened).
    pub live_connections: u64,
    /// Idle connections closed by the idle timeout, by memory trimming or to make room.
    pub connections_evicted: u64,
    /// Response bytes on the wire: head (approximate) plus encoded body, before decoding.
    pub wire_bytes: u64,
    /// Response body bytes after content decoding.
    pub decoded_bytes: u64,
    /// Responses served from the cache without contacting the server.
    pub cache_hits: u64,
    /// Conditional requests answered `304 Not Modified`.
    pub cache_revalidated: u64,
    /// HTTP/2 connections established (each one was also counted in `connections_opened`'s
    /// sense: DNS, TCP and TLS happened, but only here).
    pub h2_connections: u64,
    /// HTTP/2 streams opened (one per request hop sent over h2, retries included).
    pub h2_streams: u64,
    /// Highest number of HTTP/2 streams open at the same time on one connection.
    pub h2_peak_streams: u64,
    /// Streams sent again on another stream or connection after the first attempt failed
    /// before any response arrived (GOAWAY, refused stream, lost connection).
    pub h2_retries: u64,
    /// HTTP/2 connections retired because the server sent GOAWAY (or refused streams).
    pub h2_goaways: u64,
    /// Origins whose ALPN probe ended in `http/1.1` (the server does not speak h2).
    pub alpn_http1: u64,
    /// HTTP/3 connections established (`http3` feature; also counted in `connections_opened`).
    pub h3_connections: u64,
    /// HTTP/3 streams opened (one per request hop sent over h3).
    pub h3_streams: u64,
    /// Requests that waited for or were sent over HTTP/3 and then went over TCP instead.
    pub h3_fallbacks: u64,
}

#[derive(Default, Debug)]
pub(crate) struct Counters {
    pub requests: AtomicU64,
    pub dns_lookups: AtomicU64,
    pub dns_cache_hits: AtomicU64,
    pub dns_micros: AtomicU64,
    pub connections_opened: AtomicU64,
    pub tcp_micros: AtomicU64,
    pub tls_micros: AtomicU64,
    pub tls_handshakes: AtomicU64,
    pub tls_resumed: AtomicU64,
    pub preconnects_started: AtomicU64,
    pub preconnects_ready: AtomicU64,
    pub preconnect_hits: AtomicU64,
    pub preconnects_refused: AtomicU64,
    pub peak_host_concurrency: AtomicU64,
    pub peak_host_connections: AtomicU64,
    pub peak_total_connections: AtomicU64,
    pub live_connections: AtomicU64,
    pub connections_evicted: AtomicU64,
    pub wire_bytes: AtomicU64,
    pub decoded_bytes: AtomicU64,
    pub cache_hits: AtomicU64,
    pub cache_revalidated: AtomicU64,
    pub h2_connections: AtomicU64,
    pub h2_streams: AtomicU64,
    pub h2_peak_streams: AtomicU64,
    pub h2_retries: AtomicU64,
    pub h2_goaways: AtomicU64,
    pub alpn_http1: AtomicU64,
    pub h3_connections: AtomicU64,
    pub h3_streams: AtomicU64,
    pub h3_fallbacks: AtomicU64,
}

pub(crate) fn add(c: &AtomicU64, n: u64) {
    c.fetch_add(n, Ordering::Relaxed);
}

pub(crate) fn micros(d: Duration) -> u64 {
    d.as_micros().min(u64::MAX as u128) as u64
}

impl Counters {
    pub(crate) fn snapshot(&self) -> NetStats {
        let g = |c: &AtomicU64| c.load(Ordering::Relaxed);
        NetStats {
            requests: g(&self.requests),
            dns_lookups: g(&self.dns_lookups),
            dns_cache_hits: g(&self.dns_cache_hits),
            dns_micros: g(&self.dns_micros),
            connections_opened: g(&self.connections_opened),
            tcp_micros: g(&self.tcp_micros),
            tls_micros: g(&self.tls_micros),
            tls_handshakes: g(&self.tls_handshakes),
            tls_resumed: g(&self.tls_resumed),
            preconnects_started: g(&self.preconnects_started),
            preconnects_ready: g(&self.preconnects_ready),
            preconnect_hits: g(&self.preconnect_hits),
            preconnects_refused: g(&self.preconnects_refused),
            peak_host_concurrency: g(&self.peak_host_concurrency),
            peak_host_connections: g(&self.peak_host_connections),
            peak_total_connections: g(&self.peak_total_connections),
            live_connections: g(&self.live_connections),
            connections_evicted: g(&self.connections_evicted),
            wire_bytes: g(&self.wire_bytes),
            decoded_bytes: g(&self.decoded_bytes),
            cache_hits: g(&self.cache_hits),
            cache_revalidated: g(&self.cache_revalidated),
            h2_connections: g(&self.h2_connections),
            h2_streams: g(&self.h2_streams),
            h2_peak_streams: g(&self.h2_peak_streams),
            h2_retries: g(&self.h2_retries),
            h2_goaways: g(&self.h2_goaways),
            alpn_http1: g(&self.alpn_http1),
            h3_connections: g(&self.h3_connections),
            h3_streams: g(&self.h3_streams),
            h3_fallbacks: g(&self.h3_fallbacks),
        }
    }
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------- DNS

const DNS_CACHE_MAX: usize = 256;

/// System resolver with a short-lived cache. `ureq` calls the resolver for every request,
/// also when the connection is reused, and spawns a thread per lookup when a timeout is set.
pub(crate) struct CachingResolver {
    inner: DefaultResolver,
    test: Option<TestResolver>,
    doh: Option<Doh>,
    ttl: Duration,
    /// How long a name that does not exist is remembered (zero: not at all).
    negative_ttl: Duration,
    /// The answers and how long they hold.
    map: Mutex<HashMap<String, (Instant, ResolvedSocketAddrs)>>,
    /// Names the system said do not exist, and when.
    missing: Mutex<HashMap<String, Instant>>,
    counters: Arc<Counters>,
}

/// Longest a resolved address is trusted (the system resolver does not tell the record's TTL).
pub(crate) const DNS_TTL_MAX: Duration = Duration::from_secs(600);
/// Longest a missing name is remembered.
pub(crate) const DNS_NEGATIVE_TTL_MAX: Duration = Duration::from_secs(60);

/// Answers for host and port; `None` asks the system. See [`crate::ClientConfig::test_resolver`].
pub type TestResolver = Arc<dyn Fn(&str, u16) -> Option<Vec<SocketAddr>> + Send + Sync>;

impl std::fmt::Debug for CachingResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachingResolver").field("ttl", &self.ttl).finish()
    }
}

impl CachingResolver {
    /// Forget every cached answer.
    pub(crate) fn clear(&self) {
        lock(&self.map).clear();
        lock(&self.missing).clear();
        if let Some(d) = &self.doh {
            d.trim();
        }
    }

    /// Entries held (tests and diagnostics).
    #[allow(dead_code)]
    pub(crate) fn len(&self) -> usize {
        lock(&self.map).len()
    }

    pub(crate) fn new(ttl: Duration, negative_ttl: Duration, counters: Arc<Counters>, test: Option<TestResolver>, doh: Option<Doh>) -> Self {
        CachingResolver {
            inner: DefaultResolver::default(),
            test,
            doh,
            ttl: ttl.min(DNS_TTL_MAX),
            negative_ttl: negative_ttl.min(DNS_NEGATIVE_TTL_MAX),
            map: Mutex::new(HashMap::new()),
            missing: Mutex::new(HashMap::new()),
            counters,
        }
    }
}

impl Resolver for CachingResolver {
    fn resolve(&self, uri: &Uri, config: &Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, UError> {
        self.resolve_by(uri, config, timeout, self.doh.as_ref())
    }
}

impl CachingResolver {
    /// The answer of the DNS server configured, or `None` to ask the system.
    fn ask(&self, doh: &Doh, uri: &Uri) -> Option<Result<(ResolvedSocketAddrs, Duration), UError>> {
        let host = uri.host()?;
        if !doh.covers(host) {
            return None;
        }
        let port = uri.port_u16().unwrap_or(if uri.scheme_str() == Some("https") { 443 } else { 80 });
        Some(match doh.lookup(host) {
            Answer::Addresses(found, ttl) if !found.is_empty() => {
                let mut addrs = self.empty();
                found.into_iter().take(16).for_each(|a| addrs.push(SocketAddr::new(a, port)));
                Ok((addrs, ttl.clamp(self.ttl, DNS_TTL_MAX)))
            }
            // The name exists, but not with an address.
            Answer::Addresses(..) | Answer::NoSuchName => Err(UError::HostNotFound),
            Answer::Failed(_) if doh.config.fallback_to_system => return None,
            Answer::Failed(e) => Err(UError::Io(io::Error::other(format!("could not resolve {host} over HTTPS: {e}")))),
        })
    }

    fn resolve_by(&self, uri: &Uri, config: &Config, timeout: NextTimeout, doh: Option<&Doh>) -> Result<ResolvedSocketAddrs, UError> {
        let key = format!("{}://{}", uri.scheme_str().unwrap_or(""), uri.authority().map(|a| a.as_str()).unwrap_or(""));
        if let Some(test) = &self.test {
            let port = uri.port_u16().unwrap_or(if uri.scheme_str() == Some("https") { 443 } else { 80 });
            if let Some(found) = test(uri.host().unwrap_or(""), port) {
                let mut addrs = self.empty();
                found.into_iter().take(16).for_each(|a| addrs.push(a));
                return Ok(addrs);
            }
        }
        let now = Instant::now();
        if !self.ttl.is_zero() {
            if let Some((until, addrs)) = lock(&self.map).get(&key) {
                if now < *until {
                    add(&self.counters.dns_cache_hits, 1);
                    return Ok(addrs.clone());
                }
            }
        }
        // A name that was just found not to exist is not asked for again at once: a page with 50
        // references to a dead host would otherwise wait for 50 failing lookups.
        if !self.negative_ttl.is_zero() {
            if let Some(at) = lock(&self.missing).get(&key) {
                if now.duration_since(*at) < self.negative_ttl {
                    add(&self.counters.dns_cache_hits, 1);
                    return Err(UError::Io(io::Error::new(io::ErrorKind::NotFound, "failed to lookup address information: name not known (remembered)")));
                }
            }
        }
        add(&self.counters.dns_lookups, 1);
        let r = match doh.and_then(|d| self.ask(d, uri)) {
            Some(r) => r,
            None => self.inner.resolve(uri, config, timeout).map(|a| (a, self.ttl)),
        };
        add(&self.counters.dns_micros, micros(now.elapsed()));
        if matches!(&r, Err(e) if name_does_not_exist(e)) && !self.negative_ttl.is_zero() {
            let mut missing = lock(&self.missing);
            if missing.len() >= DNS_CACHE_MAX {
                missing.retain(|_, at| now.duration_since(*at) < self.negative_ttl);
                if missing.len() >= DNS_CACHE_MAX {
                    missing.clear();
                }
            }
            missing.insert(key.clone(), now);
        }
        if let (Ok((addrs, ttl)), false) = (&r, self.ttl.is_zero()) {
            let mut map = lock(&self.map);
            if map.len() >= DNS_CACHE_MAX && !map.contains_key(&key) {
                // Full: first drop what expired, then the quarter that ends first. Never everything at once,
                // so a page with many hosts does not lose the entries of the hosts it still uses.
                map.retain(|_, (until, _)| now < *until);
                if map.len() >= DNS_CACHE_MAX {
                    let mut ends: Vec<Instant> = map.values().map(|(until, _)| *until).collect();
                    ends.sort_unstable();
                    let cut = ends[DNS_CACHE_MAX / 4];
                    map.retain(|_, (until, _)| *until > cut);
                }
            }
            map.insert(key, (now + *ttl, addrs.clone()));
        }
        r.map(|(addrs, _)| addrs)
    }
}

/// Whether a failed lookup says the name does not exist (as opposed to a resolver that is down or
/// slow, which may be fine a moment later and must not be remembered).
fn name_does_not_exist(e: &UError) -> bool {
    match e {
        UError::HostNotFound => true,
        UError::Io(io) => {
            let m = io.to_string().to_ascii_lowercase();
            !m.contains("temporary") && (m.contains("not known") || m.contains("nodename nor servname") || m.contains("no address associated") || m.contains("no such host"))
        }
        _ => false,
    }
}

// ---------------------------------------------------------------- TCP

/// Order addresses for connecting: the resolver's first address family first, then
/// alternating families (RFC 8305, section 4).
pub(crate) fn interleave_families(addrs: &[SocketAddr]) -> Vec<SocketAddr> {
    let Some(first) = addrs.first() else { return Vec::new() };
    let first_v6 = first.is_ipv6();
    let (a, b): (Vec<SocketAddr>, Vec<SocketAddr>) = addrs.iter().copied().partition(|x| x.is_ipv6() == first_v6);
    let mut out = Vec::with_capacity(addrs.len());
    let (mut ia, mut ib) = (a.into_iter(), b.into_iter());
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => break,
            (x, y) => {
                out.extend(x);
                out.extend(y);
            }
        }
    }
    out
}

/// Connect to the first address that answers. With one address this is a plain connect.
/// With several, attempts start `delay` apart (or at once when the previous one failed)
/// and the first success wins (happy eyeballs, RFC 8305). Losing attempts finish on
/// their own threads and close their sockets.
pub(crate) fn connect_happy(
    addrs: &[SocketAddr],
    budget: Option<Duration>,
    delay: Duration,
    nodelay: bool,
) -> io::Result<TcpStream> {
    let order = interleave_families(addrs);
    let budget_each = budget.unwrap_or(Duration::from_secs(30));
    let finish = |s: TcpStream| {
        if nodelay {
            let _ = s.set_nodelay(true);
        }
        s
    };
    match order.len() {
        0 => return Err(io::Error::new(io::ErrorKind::NotFound, "no addresses to connect to")),
        1 => return TcpStream::connect_timeout(&order[0], budget_each).map(finish),
        _ => {}
    }
    let started = Instant::now();
    let deadline = started + budget_each;
    let (tx, rx) = mpsc::channel::<io::Result<TcpStream>>();
    let mut launched = 0usize;
    let mut finished = 0usize;
    let mut last_err: Option<io::Error> = None;
    loop {
        if launched < order.len() {
            let addr = order[launched];
            launched += 1;
            let tx = tx.clone();
            let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(10));
            let spawned = thread::Builder::new().name("lean-connect".into()).spawn(move || {
                let _ = tx.send(TcpStream::connect_timeout(&addr, left));
            });
            if let Err(e) = spawned {
                finished += 1;
                last_err = Some(e);
            }
        }
        let wait = if launched < order.len() { delay } else { deadline.saturating_duration_since(Instant::now()) };
        // Wait for the next result, or for the stagger delay to pass.
        match rx.recv_timeout(wait) {
            Ok(Ok(s)) => return Ok(finish(s)),
            Ok(Err(e)) => {
                // A failure lets the next attempt start immediately.
                finished += 1;
                last_err = Some(e);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::ConnectionRefused, "connection failed")))
            }
        }
        if finished >= order.len() {
            return Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::ConnectionRefused, "connection failed")));
        }
        if launched >= order.len() && Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "connect timed out"));
        }
    }
}

/// A TCP socket as a `ureq` transport (the stock one is not constructible from outside).
pub(crate) struct LeanTcpTransport {
    stream: TcpStream,
    peer: Option<SocketAddr>,
    buffers: SlimBuffers,
    timeout_read: Option<Duration>,
    timeout_write: Option<Duration>,
    /// TLS runs on top of this socket. Bytes waiting on an idle TLS socket are then
    /// normal (TLS 1.3 session tickets, sent right after the handshake), not garbage.
    tls_inside: bool,
    /// A request was written on this socket. From then on, waiting bytes mean the server
    /// is closing (TLS `close_notify`) or misbehaving, so the connection is not reusable.
    used: bool,
    /// The fetch (see `ctl.rs`) that can cancel by shutting this socket down.
    watched_by: u64,
    /// `http://host:port`, put before the path of every request: the other end is an HTTP proxy.
    absolute: Option<Box<str>>,
    /// The request line of the current request is out.
    begun: bool,
}

impl std::fmt::Debug for LeanTcpTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LeanTcpTransport").field("peer", &self.stream.peer_addr().ok()).finish()
    }
}

fn set_timeout(
    stream: &TcpStream,
    cached: &mut Option<Duration>,
    wanted: Option<Duration>,
    set: fn(&TcpStream, Option<Duration>) -> io::Result<()>,
) -> io::Result<()> {
    if *cached != wanted {
        match set(stream, wanted) {
            Ok(()) => *cached = wanted,
            // macOS rejects timeout changes on a socket the peer already reset; the I/O reports it.
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn check_timeout(t: NextTimeout) -> Result<NextTimeout, UError> {
    if t.after.is_zero() {
        Err(UError::Timeout(t.reason))
    } else {
        Ok(t)
    }
}

/// What a read that was cancelled returns; `Client` turns any failure of a cancelled fetch into
/// `NetError::Cancelled`.
fn cancelled_io() -> UError {
    UError::Io(io::Error::new(io::ErrorKind::ConnectionAborted, "cancelled"))
}

fn timed_out(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock)
}

impl Transport for LeanTcpTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), UError> {
        let timeout = check_timeout(timeout.for_write())?;
        set_timeout(&self.stream, &mut self.timeout_write, timeout.not_zero().map(|d| *d), TcpStream::set_write_timeout)?;
        // On a TLS connection the handshake writes too; whether a request was sent is known to
        // the TLS layer (`LeanTlsTransport::used`), which says so through `strict_idle`.
        self.used |= !self.tls_inside;
        if crate::ctl::active() {
            // A big body can block here for as long as a response can.
            crate::ctl::watch_socket(&self.stream, &mut self.watched_by);
            if crate::ctl::cancelled() {
                return Err(cancelled_io());
            }
        }
        let output = &self.buffers.output()[..amount];
        let begins = !std::mem::replace(&mut self.begun, true);
        let sent = match (&self.absolute, output.iter().position(|b| *b == b' ')) {
            (Some(origin), Some(method)) if begins => (&self.stream).write_all(&[&output[..=method], origin.as_bytes(), &output[method + 1..]].concat()),
            _ => (&self.stream).write_all(output),
        };
        match sent {
            Ok(()) => Ok(()),
            Err(e) if timed_out(&e) => Err(UError::Timeout(timeout.reason)),
            Err(e) => Err(e.into()),
        }
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, UError> {
        let timeout = check_timeout(timeout.for_read())?;
        if crate::ctl::active() {
            // Registered before the flag is looked at: a `cancel()` in between still shuts us down.
            crate::ctl::watch_socket(&self.stream, &mut self.watched_by);
            if crate::ctl::cancelled() {
                return Err(cancelled_io());
            }
        }
        set_timeout(&self.stream, &mut self.timeout_read, timeout.not_zero().map(|d| *d), TcpStream::set_read_timeout)?;
        self.buffers.drop_output();
        let input = self.buffers.input_append_buf();
        let amount = loop {
            match (&self.stream).read(input) {
                Ok(n) => break n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted && timeout.not_zero().is_none() => return Err(e.into()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if timed_out(&e) => return Err(UError::Timeout(timeout.reason)),
                Err(e) => return Err(e.into()),
            }
        };
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        // Asked before each reuse, so this is where a pooled connection meets the policy of
        // the request that wants it.
        if !use_peer(self.peer) {
            return false;
        }
        self.begun = false;
        if self.stream.set_nonblocking(true).is_err() {
            return false;
        }
        let mut b = [0u8];
        // Peek, so nothing is consumed: no data means open; zero bytes means the peer closed.
        let open = match self.stream.peek(&mut b) {
            Err(e) => e.kind() == io::ErrorKind::WouldBlock,
            Ok(0) => false,
            Ok(_) => self.tls_inside && !self.used && !strict_idle(),
        };
        let open = open && self.stream.set_nonblocking(false).is_ok();
        if open && release_requested() {
            self.buffers.release();
        }
        open
    }
}

#[derive(Debug)]
pub(crate) struct HappyTcp {
    delay: Duration,
    counters: Arc<Counters>,
    proxy: Arc<ProxyConfig>,
}

/// A failure of `dial` or a proxy on the way through `ureq`; `client::map_ureq_error` takes it out.
fn through_ureq(e: crate::NetError) -> UError {
    match e {
        crate::NetError::Timeout => UError::Timeout(ureq::Timeout::Connect),
        e => UError::Io(io::Error::other(e)),
    }
}

impl<In: Transport> Connector<In> for HappyTcp {
    type Out = Either<In, LeanTcpTransport>;

    fn connect(&self, details: &ConnectionDetails, chained: Option<In>) -> Result<Option<Self::Out>, UError> {
        if chained.is_some() {
            return Ok(chained.map(Either::A));
        }
        let t = Instant::now();
        let budget = details.timeout.not_zero().map(|d| *d);
        let stream = connect_happy(&details.addrs, budget, self.delay, details.config.no_delay()).map_err(|e| {
            if e.kind() == io::ErrorKind::TimedOut {
                UError::Timeout(ureq::Timeout::Connect)
            } else {
                UError::Io(e)
            }
        })?;
        add(&self.counters.tcp_micros, micros(t.elapsed()));
        let peer = stream.peer_addr().ok();
        if !use_peer(peer) {
            return Err(refused());
        }
        let mut absolute = None;
        if let Some(p) = self.proxy.route(details.uri).map_err(through_ureq)? {
            if p.forwards(details.uri) {
                let host = details.uri.authority().map_or("", |a| a.as_str());
                absolute = Some(format!("http://{}", host.rsplit('@').next().unwrap_or(host)).into());
            } else {
                p.tunnel(&stream, details.uri, budget.map(|b| b.saturating_sub(t.elapsed()))).map_err(through_ureq)?;
            }
        }
        let buffers = SlimBuffers::new(details.config.input_buffer_size(), details.config.output_buffer_size());
        Ok(Some(Either::B(LeanTcpTransport { stream, peer, buffers, timeout_read: None, timeout_write: None, tls_inside: details.needs_tls(), used: false, watched_by: 0, absolute, begun: false })))
    }
}

/// What [`dial`] needs: the permits, the resolver and the timeouts of the connection layer.
pub(crate) struct DialEnv<'a> {
    pub limits: &'a Arc<Limits>,
    pub resolver: &'a CachingResolver,
    pub ucfg: &'a Config,
    pub spaces: &'a Spaces,
    pub counters: &'a Counters,
    pub connect_timeout: Option<Duration>,
    pub happy_delay: Duration,
    pub proxy: &'a ProxyConfig,
}

/// A TCP connection from [`dial`], with when it was made.
pub(crate) struct Dialed {
    pub stream: TcpStream,
    pub permit: ConnPermit,
    pub dns: Span,
    pub tcp: Span,
}

/// Opens a TCP connection to the host of `uri` for the permit key `key`: takes a permit (waiting
/// for one up to the connect timeout), resolves the name through the shared cache, drops the
/// addresses `policy` does not allow, and connects (happy eyeballs). The permit comes first and
/// lives as long as the returned socket should. Through a proxy, `policy` can only look at a host
/// that is an address, and the socket is an open tunnel to the host. Blocking: call it off the async threads.
pub(crate) fn dial(env: &DialEnv<'_>, key: &str, uri: &Uri, policy: AddressPolicy) -> Result<Dialed, crate::NetError> {
    use crate::NetError;
    let via = env.proxy.route(uri)?;
    if via.is_some() && !literal_space(uri.host().unwrap_or("")).is_none_or(|s| policy.allows(s)) {
        return Err(NetError::Blocked(crate::client::ADDRESS_BLOCKED.into()));
    }
    let permit = env.limits.reserve_wait(key, env.connect_timeout.unwrap_or(Duration::from_secs(30))).ok_or(NetError::Timeout)?;
    let looked_up = Instant::now();
    let addrs = resolve_route(env.resolver, uri, via.map(|p| &**p), env.ucfg, background_timeout(env.connect_timeout)).map_err(|e| crate::client::map_ureq_error(&e))?;
    let allowed: Vec<SocketAddr> = addrs.iter().copied().filter(|a| via.is_some() || policy.allows(env.spaces.of(*a))).collect();
    if allowed.is_empty() && !addrs.is_empty() {
        return Err(NetError::Blocked(crate::client::ADDRESS_BLOCKED.into()));
    }
    let started = Instant::now();
    let stream = connect_happy(&allowed, env.connect_timeout, env.happy_delay, true).map_err(|e| {
        if e.kind() == io::ErrorKind::TimedOut {
            NetError::Timeout
        } else {
            NetError::Connect(e.to_string())
        }
    })?;
    if let Some(p) = via {
        p.tunnel(&stream, uri, env.connect_timeout.map(|b| b.saturating_sub(started.elapsed())))?;
    }
    let done = Instant::now();
    add(&env.counters.tcp_micros, micros(done - started));
    Ok(Dialed { stream, permit, dns: (looked_up, started), tcp: (started, done) })
}

/// The addresses to connect to for `uri`: those of the proxy, if one is in between. Its name is a
/// matter of this network and always asked of the system.
fn resolve_route(resolver: &CachingResolver, uri: &Uri, via: Option<&ProxyServer>, config: &Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, UError> {
    match via {
        None => resolver.resolve(uri, config, timeout),
        Some(p) => {
            let uri = p.uri().ok_or_else(|| UError::BadUri("proxy address".into()))?;
            resolver.resolve_by(&uri, config, timeout, None)
        }
    }
}

/// The space of a host that is an address (or `localhost`), without a lookup.
pub(crate) fn literal_space(host: &str) -> Option<AddressSpace> {
    let host = host.trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return Some(AddressSpace::Loopback);
    }
    host.parse().ok().map(AddressSpace::of)
}

// ---------------------------------------------------------------- TLS

/// The rustls configurations of the whole client: webpki roots (plus optional extra roots
/// for tests), TLS session resumption (in-memory session store and tickets). The HTTP/1.1
/// configuration advertises ALPN `http/1.1` only; the HTTP/2 one advertises `h2, http/1.1`
/// and shares the session store with it. Cheap to clone (shared state).
#[derive(Debug, Clone)]
pub(crate) struct LeanTls {
    inner: Arc<TlsInner>,
}

#[derive(Debug)]
struct TlsInner {
    config: OnceLock<Result<Arc<ClientConfig>, String>>,
    config_h2: OnceLock<Result<Arc<ClientConfig>, String>>,
    extra_roots: Vec<Vec<u8>>,
    counters: Arc<Counters>,
}

impl LeanTls {
    #[cfg(test)]
    pub(crate) fn new(counters: Arc<Counters>) -> Self {
        Self::with_roots(counters, Vec::new())
    }

    pub(crate) fn with_roots(counters: Arc<Counters>, extra_roots: Vec<Vec<u8>>) -> Self {
        LeanTls { inner: Arc::new(TlsInner { config: OnceLock::new(), config_h2: OnceLock::new(), extra_roots, counters }) }
    }

    fn build(&self) -> Result<ClientConfig, String> {
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        for der in &self.inner.extra_roots {
            roots.add(rustls::pki_types::CertificateDer::from(der.clone())).map_err(|e| e.to_string())?;
        }
        let builder = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?;
        let mut cfg = builder.with_root_certificates(roots).with_no_client_auth();
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        cfg.resumption = rustls::client::Resumption::in_memory_sessions(256);
        Ok(cfg)
    }

    pub(crate) fn config(&self) -> Result<Arc<ClientConfig>, UError> {
        match self.inner.config.get_or_init(|| self.build().map(Arc::new)) {
            Ok(c) => Ok(c.clone()),
            Err(_) => Err(UError::Tls("TLS configuration failed")),
        }
    }

    /// Configuration with ALPN `h2, http/1.1`, sharing the session store of [`Self::config`].
    pub(crate) fn config_h2(&self) -> Result<Arc<ClientConfig>, String> {
        let r = self.inner.config_h2.get_or_init(|| {
            let base = self.config().map_err(|e| e.to_string())?;
            let mut cfg = (*base).clone();
            cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
            Ok(Arc::new(cfg))
        });
        r.clone()
    }

    /// Configuration for QUIC (used once: the transport keeps what it makes of it). It has a session
    /// store of its own, because tickets for TCP connections say nothing about QUIC.
    #[cfg(feature = "http3")]
    pub(crate) fn config_h3(&self) -> Result<ClientConfig, String> {
        let mut cfg = (*self.config().map_err(|e| e.to_string())?).clone();
        cfg.alpn_protocols = vec![b"h3".to_vec()];
        cfg.resumption = rustls::client::Resumption::in_memory_sessions(64);
        cfg.enable_early_data = false;
        Ok(cfg)
    }

    pub(crate) fn counters(&self) -> &Arc<Counters> {
        &self.inner.counters
    }
}

pub(crate) struct LeanTlsTransport {
    /// A request was written (not only the handshake).
    used: bool,
    buffers: SlimBuffers,
    stream: StreamOwned<ClientConnection, TransportAdapter>,
}

impl std::fmt::Debug for LeanTlsTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LeanTlsTransport").finish()
    }
}

impl Transport for LeanTlsTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), UError> {
        self.used = true;
        self.stream.sock.set_timeout(timeout);
        let output = &self.buffers.output()[..amount];
        self.stream.write_all(output)?;
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, UError> {
        self.stream.sock.set_timeout(timeout);
        self.buffers.drop_output();
        let input = self.buffers.input_append_buf();
        let amount = self.stream.read(input)?;
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        if release_requested() {
            self.buffers.release();
        }
        STRICT.with(|r| r.set(self.used));
        let open = self.stream.sock.get_mut().is_open();
        STRICT.with(|r| r.set(false));
        open
    }

    fn is_tls(&self) -> bool {
        true
    }
}

impl<In: Transport> Connector<In> for LeanTls {
    type Out = Either<In, LeanTlsTransport>;

    fn connect(&self, details: &ConnectionDetails, chained: Option<In>) -> Result<Option<Self::Out>, UError> {
        let Some(transport) = chained else {
            return Err(UError::ConnectionFailed);
        };
        if !details.needs_tls() || transport.is_tls() {
            return Ok(Some(Either::A(transport)));
        }
        let cfg = self.config()?;
        let host = details.uri.host().unwrap_or("");
        let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
        let name = ServerName::try_from(host.to_string()).map_err(|_| UError::Tls("invalid DNS name"))?;
        let t = Instant::now();
        note(|m| m.tls_start = Some(t));
        let mut conn = ClientConnection::new(cfg, name)?;
        let mut sock = TransportAdapter::new(transport.boxed(), details.current_time.clone());
        sock.set_timeout(details.timeout);
        conn.complete_io(&mut sock)?;
        add(&self.counters().tls_micros, micros(t.elapsed()));
        add(&self.counters().tls_handshakes, 1);
        if matches!(conn.handshake_kind(), Some(rustls::HandshakeKind::Resumed)) {
            add(&self.counters().tls_resumed, 1);
        }
        let buffers = SlimBuffers::new(details.config.input_buffer_size(), details.config.output_buffer_size());
        Ok(Some(Either::B(LeanTlsTransport { used: false, buffers, stream: StreamOwned { conn, sock } })))
    }
}

// ---------------------------------------------------------------- limits, idle pool and connector
//
// Every HTTP/1.1 connection (TCP, and TLS for https) is owned by exactly one of three places:
// a request in flight (a `Tracked` transport inside `ureq`), the idle pool (`Stash::ready`),
// or an attempt to open one (a preconnection, or the connector). All three hold a `ConnPermit`
// from `Limits` for as long as the connection or the attempt lives, so
//
//   live connections per origin <= max_connections_per_host   (hard invariant)
//   live connections in total   <= max_connections_total      (hard invariant)
//
// whatever the interleaving: a permit is taken before a socket is opened and released only when
// the socket is closed (`Drop`). Idle connections are not kept in `ureq`'s pool (it is
// configured to keep none, and returns every connection by dropping it): `Tracked::drop` hands a
// finished, reusable connection to our own idle pool, which can be swept on a timer and trimmed
// under memory pressure, which `ureq`'s lazily purged pool cannot.

/// Preconnected connections that nobody took are dropped after this long.
const FRESH_MAX_AGE: Duration = Duration::from_secs(8);
const STASH_MAX_TOTAL: usize = 16;
const STASH_PER_HOST: usize = 6;

type Boxed = Box<dyn Transport>;

/// The read and write buffers of a connection, in place of `ureq`'s `LazyBuffers`, which allocate
/// 32 KiB + 16 KiB on first use and never give them back (twice that with TLS, where the socket
/// has its own pair). These
///
/// * start the input at 8 KiB and double it up to the configured size only while reads fill it
///   completely (a big body), so a small response never pays for a big buffer;
/// * drop the output buffer once a request is written and the connection waits for the response
///   (`ureq` asks for it again for the next request);
/// * are freed when the connection sits idle in the pool ([`StashCell::release_buffers`], through
///   `is_open`, see [`release_requested`]).
#[derive(Debug)]
pub(crate) struct SlimBuffers {
    in_max: usize,
    out_size: usize,
    input: Vec<u8>,
    filled: usize,
    consumed: usize,
    /// The last read filled the whole free space: grow before the next one.
    full: bool,
    output: Vec<u8>,
    progress: bool,
}

const INPUT_START: usize = 8 * 1024;
const MIN_TMP_SIZE: usize = 10 * 1024;

impl SlimBuffers {
    pub(crate) fn new(input: usize, output: usize) -> Self {
        SlimBuffers { in_max: input.max(1), out_size: output.max(1), input: Vec::new(), filled: 0, consumed: 0, full: false, output: Vec::new(), progress: false }
    }

    /// Frees both buffers if nothing is waiting in the input.
    fn release(&mut self) {
        if self.filled == self.consumed {
            self.input = Vec::new();
            self.filled = 0;
            self.consumed = 0;
            self.output = Vec::new();
            self.full = false;
        }
    }

    /// The request is written: its buffer is not needed until the next one.
    fn drop_output(&mut self) {
        self.output = Vec::new();
    }

    fn ensure_output(&mut self) {
        if self.output.len() < self.out_size {
            self.output.resize(self.out_size, 0);
        }
    }

    fn shift(&mut self) {
        if self.consumed == 0 {
            return;
        }
        if self.consumed == self.filled {
            self.consumed = 0;
            self.filled = 0;
        } else if self.filled > self.input.len() / 2 {
            self.input.copy_within(self.consumed..self.filled, 0);
            self.filled -= self.consumed;
            self.consumed = 0;
        }
    }

    fn ensure_input(&mut self) {
        if self.input.is_empty() {
            self.input.resize(INPUT_START.min(self.in_max), 0);
        } else if self.full && self.input.len() < self.in_max {
            let n = (self.input.len() * 2).min(self.in_max);
            self.input.resize(n, 0);
        }
        self.full = false;
    }
}

impl Buffers for SlimBuffers {
    fn output(&mut self) -> &mut [u8] {
        self.ensure_output();
        &mut self.output
    }

    fn input(&self) -> &[u8] {
        &self.input[self.consumed..self.filled]
    }

    fn input_append_buf(&mut self) -> &mut [u8] {
        self.ensure_input();
        self.shift();
        &mut self.input[self.filled..]
    }

    fn tmp_and_output(&mut self) -> (&mut [u8], &mut [u8]) {
        self.ensure_output();
        self.ensure_input();
        self.shift();
        let free = self.input.len() - self.filled;
        if free < MIN_TMP_SIZE {
            // Space to read the request body into (the same rule as `ureq`'s own buffers).
            let grown = self.input.len() + (MIN_TMP_SIZE - free);
            self.input.resize(grown, 0);
        }
        (&mut self.input[self.filled..], &mut self.output)
    }

    fn input_appended(&mut self, amount: usize) {
        self.full = amount > 0 && amount == self.input.len() - self.filled;
        self.filled += amount;
        assert!(self.filled <= self.input.len());
    }

    fn input_consume(&mut self, amount: usize) {
        self.progress = amount > 0;
        self.consumed += amount;
        assert!(self.consumed <= self.filled);
    }

    fn can_use_input(&self) -> bool {
        self.filled > self.consumed && self.progress
    }
}

thread_local! {
    static RELEASE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the `is_open` call being made is the idle pool's health check that also wants the
/// buffers freed (the transports are behind `dyn Transport`, whose methods are all there is to
/// call; a thread-local carries the extra argument).
fn release_requested() -> bool {
    RELEASE.with(|r| r.get())
}

thread_local! {
    static STRICT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A TLS connection that has carried a request is being checked: bytes waiting on its socket are
/// a closing `close_notify` or garbage, no longer the session tickets that follow a handshake.
fn strict_idle() -> bool {
    STRICT.with(|r| r.get())
}

/// Idle connections that have been parked this long give their buffers back.
const BUFFER_RELEASE_AFTER: Duration = Duration::from_millis(500);

#[derive(Default)]
struct LimState {
    per_host: HashMap<Arc<str>, usize>,
    total: usize,
}

/// Why no permit was available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Full {
    Host,
    Total,
}

/// Counts live connections per origin and in total.
pub(crate) struct Limits {
    per_host: usize,
    total: usize,
    m: Mutex<LimState>,
    freed: Condvar,
    counters: Arc<Counters>,
    /// Closes the longest idle connection to make room when the global limit is full; says
    /// whether it closed one. Set once by `Shared::new`.
    evict: std::sync::OnceLock<Box<dyn Fn() -> bool + Send + Sync>>,
}

/// The right to have one connection (or connection attempt) to an origin. Released on drop.
pub(crate) struct ConnPermit {
    limits: Arc<Limits>,
    key: Arc<str>,
}

impl std::fmt::Debug for ConnPermit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnPermit").field("key", &self.key).finish()
    }
}

impl Limits {
    pub(crate) fn new(per_host: usize, total: usize, counters: Arc<Counters>) -> Arc<Limits> {
        Arc::new(Limits { per_host: per_host.max(1), total: total.max(1), m: Mutex::new(LimState::default()), freed: Condvar::new(), counters, evict: std::sync::OnceLock::new() })
    }

    pub(crate) fn try_reserve(self: &Arc<Self>, key: &str) -> Result<ConnPermit, Full> {
        let mut st = lock(&self.m);
        if st.total >= self.total {
            return Err(Full::Total);
        }
        let (key, n): (Arc<str>, usize) = match st.per_host.get_key_value(key) {
            Some((k, n)) => (k.clone(), *n),
            None => (Arc::from(key), 0),
        };
        if n >= self.per_host {
            return Err(Full::Host);
        }
        st.per_host.insert(key.clone(), n + 1);
        st.total += 1;
        self.counters.peak_host_connections.fetch_max(n as u64 + 1, Ordering::Relaxed);
        self.counters.peak_total_connections.fetch_max(st.total as u64, Ordering::Relaxed);
        self.counters.live_connections.store(st.total as u64, Ordering::Relaxed);
        drop(st);
        Ok(ConnPermit { limits: self.clone(), key })
    }

    /// Waits up to `patience` for a permit (another connection closing).
    pub(crate) fn reserve_wait(self: &Arc<Self>, key: &str, patience: Duration) -> Option<ConnPermit> {
        let give_up = Instant::now() + patience;
        loop {
            match self.try_reserve(key) {
                Ok(p) => return Some(p),
                Err(Full::Total) if self.evict.get().is_some_and(|f| f()) => continue,
                Err(_) => {}
            }
            let now = Instant::now();
            if now >= give_up {
                return None;
            }
            self.wait((give_up - now).min(Duration::from_millis(10)));
        }
    }

    fn wait(&self, d: Duration) {
        let g = lock(&self.m);
        let _ = self.freed.wait_timeout(g, d).unwrap_or_else(|e| e.into_inner());
    }

    pub(crate) fn live(&self) -> usize {
        lock(&self.m).total
    }

}

impl Drop for ConnPermit {
    fn drop(&mut self) {
        let mut st = lock(&self.limits.m);
        if let Some(n) = st.per_host.get_mut(&*self.key) {
            *n -= 1;
            if *n == 0 {
                st.per_host.remove(&*self.key);
            }
        }
        st.total = st.total.saturating_sub(1);
        self.limits.counters.live_connections.store(st.total as u64, Ordering::Relaxed);
        drop(st);
        self.limits.freed.notify_all();
    }
}

/// An idle connection waiting for its next request.
struct Idle {
    key: Arc<str>,
    /// When it was parked (or last used).
    at: Instant,
    /// Opened by a preconnection and never used.
    fresh: bool,
    /// Its buffers were given back already.
    slim: bool,
    transport: Boxed,
    permit: ConnPermit,
}

#[derive(Default)]
struct Stash {
    ready: Vec<Idle>,
    /// Preconnections being opened, per key.
    pending: HashMap<String, usize>,
    /// Requests currently waiting for one of those, per key.
    waiting: HashMap<String, usize>,
}

/// The idle pool and the condition variable that announces changes to it.
pub(crate) struct StashCell {
    m: Mutex<Stash>,
    /// Signalled when a preconnection finishes (parked or failed).
    changed: Condvar,
    /// Used idle connections kept at most (total).
    max_idle: usize,
    /// Used idle connections kept at most per origin.
    max_idle_per_host: usize,
    /// Used idle connections are dropped after this long.
    idle_timeout: Duration,
    counters: Arc<Counters>,
    /// The timer thread's stop flag and condition variable, once it runs (see `client::Reaper`).
    pub(crate) wake: OnceLock<Arc<(Mutex<bool>, Condvar)>>,
    /// The timer thread sleeps long; a connection that goes idle wakes it once (so that buffers
    /// are given back soon after, not after the long sleep).
    pub(crate) sleeping: AtomicBool,
}

impl StashCell {
    /// Park a finished connection. Returns what had to make room (drop it outside any lock).
    fn park(&self, idle: Idle) -> Vec<Idle> {
        let mut st = lock(&self.m);
        let key = idle.key.clone();
        let fresh = idle.fresh;
        st.ready.push(idle);
        let mut out = Vec::new();
        let mut take_oldest = |st: &mut Stash, pred: &dyn Fn(&Idle) -> bool| -> bool {
            match st.ready.iter().position(pred) {
                Some(i) => {
                    out.push(st.ready.remove(i));
                    true
                }
                None => false,
            }
        };
        if !fresh {
            while st.ready.iter().filter(|p| p.key == key && !p.fresh).count() > self.max_idle_per_host {
                if !take_oldest(&mut st, &|p| p.key == key && !p.fresh) {
                    break;
                }
            }
            while st.ready.iter().filter(|p| !p.fresh).count() > self.max_idle {
                if !take_oldest(&mut st, &|p| !p.fresh) {
                    break;
                }
            }
        }
        drop(st);
        add(&self.counters.connections_evicted, out.len() as u64);
        self.changed.notify_all();
        if self.sleeping.swap(false, Ordering::AcqRel) {
            if let Some(w) = self.wake.get() {
                // Takes the lock so that the notification cannot slip between the timer's check and its wait.
                let _g = lock(&w.0);
                w.1.notify_all();
            }
        }
        out
    }

    /// Remove connections older than their maximum age, and (with `min_idle`) every idle
    /// connection that has been idle at least that long. Returns them for dropping.
    fn drain_older_than(&self, now: Instant, min_idle: Option<Duration>) -> Vec<Idle> {
        let mut st = lock(&self.m);
        let (keep, gone): (Vec<Idle>, Vec<Idle>) = std::mem::take(&mut st.ready).into_iter().partition(|p| {
            let age = now.saturating_duration_since(p.at);
            let max = if p.fresh { FRESH_MAX_AGE.min(self.idle_timeout) } else { self.idle_timeout };
            age < max && min_idle.is_none_or(|m| age < m)
        });
        st.ready = keep;
        drop(st);
        add(&self.counters.connections_evicted, gone.len() as u64);
        gone
    }

    /// Remove the longest idle connection, whatever origin. For when the global limit is full.
    fn evict_oldest(&self) -> Option<Idle> {
        let mut st = lock(&self.m);
        let i = st.ready.iter().enumerate().min_by_key(|(_, p)| p.at).map(|(i, _)| i)?;
        let p = st.ready.remove(i);
        drop(st);
        add(&self.counters.connections_evicted, 1);
        Some(p)
    }

    /// Idle connections parked for `BUFFER_RELEASE_AFTER` free their buffers; one found closed on
    /// the way is dropped. Returns how many connections still wait for that (so the timer knows
    /// whether to come back soon).
    fn release_buffers(&self, now: Instant) -> usize {
        let mut dead = Vec::new();
        let waiting;
        {
            let mut st = lock(&self.m);
            let mut i = 0;
            while i < st.ready.len() {
                let p = &mut st.ready[i];
                if !p.slim && now.saturating_duration_since(p.at) >= BUFFER_RELEASE_AFTER {
                    RELEASE.with(|r| r.set(true));
                    let open = p.transport.is_open();
                    RELEASE.with(|r| r.set(false));
                    p.slim = true;
                    if !open {
                        dead.push(st.ready.remove(i));
                        continue;
                    }
                }
                i += 1;
            }
            waiting = st.ready.iter().filter(|p| !p.slim).count();
        }
        add(&self.counters.connections_evicted, dead.len() as u64);
        drop(dead);
        waiting
    }

    fn idle_count(&self) -> usize {
        lock(&self.m).ready.len()
    }
}

/// Stand-in for the real transport after it was handed to the idle pool.
struct Dead(LazyBuffers);

impl std::fmt::Debug for Dead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Dead")
    }
}

impl Transport for Dead {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.0
    }
    fn transmit_output(&mut self, _: usize, _: NextTimeout) -> Result<(), UError> {
        Err(UError::Io(io::Error::from(io::ErrorKind::BrokenPipe)))
    }
    fn await_input(&mut self, _: NextTimeout) -> Result<bool, UError> {
        Ok(false)
    }
    fn is_open(&mut self) -> bool {
        false
    }
}

/// A connection in use by `ureq`. `ureq` calls `is_open` exactly once when it is done with a
/// connection that it might reuse; when it then drops the connection (our `ureq` pool holds
/// none), a still open one goes to the idle pool, together with its permit.
pub(crate) struct Tracked {
    inner: Boxed,
    permit: Option<ConnPermit>,
    returning: bool,
    stash: Arc<StashCell>,
}

impl std::fmt::Debug for Tracked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tracked").finish()
    }
}

impl Transport for Tracked {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), UError> {
        let begun = Instant::now();
        let r = self.inner.transmit_output(amount, timeout);
        if r.is_ok() {
            note(|m| {
                m.request_start.get_or_insert(begun);
                m.request_sent = Some(Instant::now());
            });
            crate::ctl::request_written();
        }
        r
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, UError> {
        let first = |r: &Result<bool, UError>| {
            if matches!(r, Ok(true)) {
                note(|m| {
                    m.first_byte.get_or_insert_with(Instant::now);
                });
            }
        };
        if !crate::ctl::active() {
            let r = self.inner.await_input(timeout);
            first(&r);
            return r;
        }
        if crate::ctl::cancelled() {
            return Err(cancelled_io());
        }
        let before = self.inner.buffers().input().len();
        let r = self.inner.await_input(timeout);
        first(&r);
        if let Ok(true) = r {
            let b = self.inner.buffers().input();
            if b.len() > before {
                crate::ctl::response_bytes(&b[before..]);
            }
        }
        r
    }

    fn is_open(&mut self) -> bool {
        let open = self.inner.is_open();
        self.returning = open;
        open
    }

    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        if !self.returning {
            return; // closed: the socket and the permit go now
        }
        let Some(permit) = self.permit.take() else { return };
        let transport = std::mem::replace(&mut self.inner, Box::new(Dead(LazyBuffers::new(1, 1))));
        let evicted = self.stash.park(Idle { key: permit.key.clone(), at: Instant::now(), fresh: false, slim: false, transport, permit });
        drop(evicted);
    }
}

/// What the connector got for a request.
enum Acquired {
    /// An idle connection (and whether a preconnection made it).
    Idle(Boxed, ConnPermit, bool),
    /// Permission to open one.
    Open(ConnPermit),
}

/// Everything the connector, the resolver and `Client::preconnect` share.
pub(crate) struct Shared {
    inner: Box<dyn Connector<(), Out = Boxed>>,
    pub(crate) stash: Arc<StashCell>,
    pub(crate) limits: Arc<Limits>,
    pub(crate) counters: Arc<Counters>,
    pub(crate) resolver: Arc<CachingResolver>,
    config: Config,
    connect_timeout: Option<Duration>,
    pub(crate) happy_delay: Duration,
    pub(crate) tls: LeanTls,
    pub(crate) spaces: Spaces,
    proxy: Arc<ProxyConfig>,
    /// The HTTP/2 transport, when enabled (`ClientConfig::http2`).
    pub(crate) h2: Option<crate::h2conn::H2Manager>,
    /// The HTTP/3 transport; it runs on the thread of the HTTP/2 one.
    #[cfg(feature = "http3")]
    pub(crate) h3: Option<crate::h3conn::H3Manager>,
}

/// Timeout descriptor for connection work done outside a `ureq` request.
pub(crate) fn background_timeout(connect_timeout: Option<Duration>) -> NextTimeout {
    use ureq::unversioned::transport::time::Duration as UDuration;
    let after = match connect_timeout {
        Some(d) => UDuration::Exact(d),
        None => UDuration::from_secs(30),
    };
    NextTimeout { after, reason: ureq::Timeout::Connect, per_read: None, per_write: None }
}

/// A TLS connection that finished its handshake outside `ureq` (the ALPN probe of the HTTP/2
/// path found `http/1.1`) as a `ureq` transport, ready to be parked and reused.
pub(crate) fn tls_h1_transport(stream: TcpStream, conn: ClientConnection, config: &Config) -> Boxed {
    use ureq::unversioned::transport::time::Instant as UInstant;
    let buffers = SlimBuffers::new(config.input_buffer_size(), config.output_buffer_size());
    let tcp = LeanTcpTransport {
        peer: stream.peer_addr().ok(),
        stream,
        buffers: SlimBuffers::new(config.input_buffer_size(), config.output_buffer_size()),
        timeout_read: None,
        timeout_write: None,
        tls_inside: true,
        used: false,
        watched_by: 0,
        absolute: None,
        begun: false,
    };
    let sock = TransportAdapter::new(Box::new(tcp) as Boxed, Arc::new(UInstant::now));
    Box::new(LeanTlsTransport { used: false, buffers, stream: StreamOwned { conn, sock } })
}

/// Options of [`Shared::new`] beyond the `ureq` configuration.
pub(crate) struct SharedOpts {
    pub dns_ttl: Duration,
    pub dns_negative_ttl: Duration,
    pub connect_timeout: Option<Duration>,
    pub happy_delay: Duration,
    pub http2: bool,
    #[cfg_attr(not(feature = "http3"), allow(dead_code))]
    pub http3: bool,
    pub h2_idle_timeout: Duration,
    pub h2_site_idle_timeout: Duration,
    pub extra_roots: Vec<Vec<u8>>,
    pub spaces: Spaces,
    pub test_resolver: Option<TestResolver>,
    pub proxy: Arc<ProxyConfig>,
    pub doh: Option<Doh>,
    pub max_per_host: usize,
    pub max_total: usize,
    pub max_idle: usize,
    pub idle_timeout: Duration,
}

/// The error for an address the request may not contact. Callers recognise it by
/// `PolicyGuard::blocked`.
fn refused() -> UError {
    UError::Io(io::Error::new(io::ErrorKind::PermissionDenied, "address not allowed"))
}

#[derive(Debug)]
struct Boxing<C>(C);

impl<C: Connector<()>> Connector<()> for Boxing<C> {
    type Out = Boxed;
    fn connect(&self, d: &ConnectionDetails, c: Option<()>) -> Result<Option<Boxed>, UError> {
        Ok(self.0.connect(d, c)?.map(|t| Box::new(t) as Boxed))
    }
}

/// Key of the stash and of the per-host limit: `scheme://host:port`.
pub(crate) fn origin_key(uri: &Uri) -> String {
    let scheme = uri.scheme_str().unwrap_or("http");
    let port = uri.port_u16().unwrap_or(if scheme == "https" { 443 } else { 80 });
    format!("{scheme}://{}:{port}", uri.host().unwrap_or("").to_ascii_lowercase())
}

impl Shared {
    pub(crate) fn new(config: Config, counters: Arc<Counters>, o: SharedOpts) -> Arc<Shared> {
        let tcp = HappyTcp { delay: o.happy_delay, counters: counters.clone(), proxy: o.proxy.clone() };
        let tls = LeanTls::with_roots(counters.clone(), o.extra_roots);
        let chain = ().chain(tcp).chain(tls.clone());
        let resolver = Arc::new(CachingResolver::new(o.dns_ttl, o.dns_negative_ttl, counters.clone(), o.test_resolver, o.doh));
        let limits = Limits::new(o.max_per_host, o.max_total, counters.clone());
        let stash = Arc::new(StashCell {
            m: Mutex::new(Stash::default()),
            changed: Condvar::new(),
            max_idle: o.max_idle,
            max_idle_per_host: o.max_idle.min(o.max_per_host.max(1)),
            idle_timeout: o.idle_timeout,
            counters: counters.clone(),
            wake: OnceLock::new(),
            sleeping: AtomicBool::new(false),
        });
        let weak = Arc::downgrade(&stash);
        let _ = limits.evict.set(Box::new(move || weak.upgrade().and_then(|s| s.evict_oldest()).is_some()));
        let h2 = if o.http2 {
            let (park_stash, park_config) = (stash.clone(), config.clone());
            let park: crate::h2conn::ParkFn = Box::new(move |key, stream, conn, permit| {
                let transport = tls_h1_transport(stream, conn, &park_config);
                let evicted = park_stash.park(Idle { key: Arc::from(key), at: Instant::now(), fresh: true, slim: false, transport, permit });
                drop(evicted);
            });
            Some(crate::h2conn::H2Manager::new(crate::h2conn::Env {
                resolver: resolver.clone(),
                ucfg: config.clone(),
                counters: counters.clone(),
                tls: tls.clone(),
                connect_timeout: o.connect_timeout,
                happy_delay: o.happy_delay,
                idle_timeout: o.h2_idle_timeout,
                site_idle_timeout: o.h2_site_idle_timeout,
                spaces: o.spaces.clone(),
                park,
                limits: limits.clone(),
                proxy: o.proxy.clone(),
            }))
        } else {
            None
        };
        Arc::new(Shared {
            inner: Box::new(Boxing(chain)),
            stash,
            limits,
            resolver,
            counters,
            config,
            connect_timeout: o.connect_timeout,
            happy_delay: o.happy_delay,
            tls,
            spaces: o.spaces,
            proxy: o.proxy,
            // With one connection per host there is none to spare for a race.
            #[cfg(feature = "http3")]
            h3: h2.as_ref().filter(|_| o.http3 && o.max_per_host > 1).map(|h| crate::h3conn::H3Manager::new(h.env())),
            h2,
        })
    }

    /// The connection target for an https `uri`.
    pub(crate) fn https_target(&self, uri: &Uri) -> Option<crate::h2conn::Target> {
        if uri.scheme_str() != Some("https") {
            return None;
        }
        let key = origin_key(uri);
        let host = uri.host()?;
        let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host).to_string();
        let uri: Uri = format!("{key}/").parse().ok()?;
        Some(crate::h2conn::Target { key, uri, host })
    }

    /// The HTTP/2 target for `uri` if requests to it should try HTTP/2 first: https, h2 enabled,
    /// and the origin is not already known to speak only HTTP/1.1.
    pub(crate) fn h2_target(&self, uri: &Uri) -> Option<crate::h2conn::Target> {
        let h2 = self.h2.as_ref()?;
        self.https_target(uri).filter(|t| h2.eligible(&t.key))
    }

    /// The environment for [`dial`].
    pub(crate) fn dial_env(&self) -> DialEnv<'_> {
        DialEnv { limits: &self.limits, resolver: &self.resolver, ucfg: &self.config, spaces: &self.spaces, counters: &self.counters, connect_timeout: self.connect_timeout, happy_delay: self.happy_delay, proxy: &self.proxy }
    }

    /// The proxy requests to `uri` go through; it then resolves names and connects.
    pub(crate) fn route(&self, uri: &Uri) -> Result<Option<&Arc<ProxyServer>>, crate::NetError> {
        self.proxy.route(uri)
    }

    /// Whether the origin is known to speak HTTP/2 (then the per-host connection limit does
    /// not apply: the peer's stream limit does).
    pub(crate) fn is_h2_origin(&self, key: &str) -> bool {
        self.h2.as_ref().is_some_and(|h| h.proto(key) == Some(crate::h2conn::Proto::H2))
    }

    /// Connect, timing the whole setup; counts the connection. The caller holds the permit.
    fn open_raw(&self, details: &ConnectionDetails) -> Result<Boxed, UError> {
        let out = self.inner.connect(details, None)?.ok_or(UError::ConnectionFailed);
        if out.is_ok() {
            add(&self.counters.connections_opened, 1);
        }
        out
    }

    /// An idle connection for `key`, or a permit to open one. If a preconnection is still being
    /// opened, wait for it (it started earlier than a connection opened now would) for up to
    /// `patience`. When the limits are full, waits for a connection to close (and closes the
    /// longest idle one of any origin if the global limit is what is full).
    fn acquire(&self, key: &str, patience: Duration) -> Result<Acquired, UError> {
        let give_up = Instant::now() + patience;
        loop {
            let mut trash: Vec<Idle> = Vec::new();
            let mut found = None;
            let now = Instant::now();
            {
                let mut st = lock(&self.stash.m);
                // Age out first (no allocation unless something expired).
                let expired = |p: &Idle| {
                    let max = if p.fresh { FRESH_MAX_AGE.min(self.stash.idle_timeout) } else { self.stash.idle_timeout };
                    now.saturating_duration_since(p.at) >= max
                };
                if st.ready.iter().any(expired) {
                    let (keep, gone): (Vec<Idle>, Vec<Idle>) = std::mem::take(&mut st.ready).into_iter().partition(|p| !expired(p));
                    st.ready = keep;
                    trash.extend(gone);
                }
                while let Some(i) = st.ready.iter().rposition(|p| *p.key == *key) {
                    let mut p = st.ready.remove(i);
                    // is_open does a non-blocking peek; a server that already closed is skipped.
                    if p.transport.is_open() {
                        found = Some(p);
                        break;
                    }
                    trash.push(p);
                }
                if found.is_none() {
                    // Wait only while more connections are being opened than requests are waiting
                    // for them; the surplus requests connect themselves right away.
                    let pending = st.pending.get(key).copied().unwrap_or(0);
                    let waiting = st.waiting.get(key).copied().unwrap_or(0);
                    if pending > waiting && now < give_up {
                        *st.waiting.entry(key.to_string()).or_insert(0) += 1;
                        st = self.stash.changed.wait_timeout(st, give_up - now).unwrap_or_else(|e| e.into_inner()).0;
                        if let Some(w) = st.waiting.get_mut(key) {
                            *w -= 1;
                            if *w == 0 {
                                st.waiting.remove(key);
                            }
                        }
                        drop(st);
                        drop(trash);
                        continue;
                    }
                }
            }
            drop(trash);
            if let Some(p) = found {
                return Ok(Acquired::Idle(p.transport, p.permit, p.fresh));
            }
            match self.limits.try_reserve(key) {
                Ok(permit) => return Ok(Acquired::Open(permit)),
                Err(full) => {
                    if full == Full::Total {
                        if let Some(victim) = self.stash.evict_oldest() {
                            drop(victim);
                            continue;
                        }
                    }
                    let now = Instant::now();
                    if now >= give_up {
                        return Err(UError::Timeout(ureq::Timeout::Connect));
                    }
                    self.limits.wait((give_up - now).min(Duration::from_millis(10)));
                }
            }
        }
    }

    fn track(&self, inner: Boxed, permit: ConnPermit) -> Boxed {
        Box::new(Tracked { inner, permit: Some(permit), returning: false, stash: self.stash.clone() })
    }

    /// Open up to `count` connections to `uri` in the background, to addresses `policy`
    /// allows, and park them. Connections that the limits do not allow are not opened.
    pub(crate) fn preconnect(self: &Arc<Self>, uri: Uri, count: usize, policy: AddressPolicy) {
        let policy = match self.route(&uri) {
            Err(_) => return,
            Ok(None) => policy,
            // The address contacted is the proxy's; `dial` and requests look at the host themselves.
            Ok(Some(_)) if literal_space(uri.host().unwrap_or("")).is_none_or(|s| policy.allows(s)) => AddressPolicy::Any,
            Ok(Some(_)) => return,
        };
        // One HTTP/2 connection serves every stream; an unknown origin gets one ALPN probe, whose
        // connection is parked if the server turns out to speak HTTP/1.1 only.
        if let Some(t) = self.h2_target(&uri) {
            if let Some(h2) = &self.h2 {
                h2.preconnect(t, policy);
                return;
            }
        }
        let key = origin_key(&uri);
        let want = count.min(STASH_PER_HOST);
        let n = {
            let st = lock(&self.stash.m);
            let have = st.ready.iter().filter(|p| *p.key == *key).count() + st.pending.get(&key).copied().unwrap_or(0);
            let total = st.ready.len() + st.pending.values().sum::<usize>();
            want.saturating_sub(have).min(STASH_MAX_TOTAL.saturating_sub(total))
        };
        // The permits are the invariant; they are taken before anything is opened.
        let mut permits = Vec::new();
        for _ in 0..n {
            match self.limits.try_reserve(&key) {
                Ok(p) => permits.push(p),
                Err(_) => break,
            }
        }
        let n = permits.len();
        if n == 0 {
            return;
        }
        *lock(&self.stash.m).pending.entry(key.clone()).or_insert(0) += n;
        for _ in 0..n {
            add(&self.counters.preconnects_started, 1);
        }
        let me = self.clone();
        let key_for_error = key.clone();
        let spawned = thread::Builder::new().name("lean-preconnect".into()).spawn(move || {
            // One lookup for all connections; the others then hit the DNS cache.
            let _ = me.resolve_for(&uri);
            let mut handles = Vec::new();
            let mut last = None;
            for (i, permit) in permits.into_iter().enumerate() {
                let (me, uri, key) = (me.clone(), uri.clone(), key.clone());
                let job = move || {
                    let guard = PolicyGuard::new(policy, &me.spaces);
                    let r = me.connect_in_background(&uri);
                    drop(guard);
                    let mut parked = None;
                    match r {
                        Ok(transport) => parked = Some(Idle { key: Arc::from(key.as_str()), at: Instant::now(), fresh: true, slim: false, transport, permit }),
                        Err(_) => drop(permit),
                    }
                    let mut st = lock(&me.stash.m);
                    if let Some(p) = st.pending.get_mut(&key) {
                        *p = p.saturating_sub(1);
                        if *p == 0 {
                            st.pending.remove(&key);
                        }
                    }
                    if let Some(p) = parked {
                        st.ready.push(p);
                        add(&me.counters.preconnects_ready, 1);
                    }
                    drop(st);
                    me.stash.changed.notify_all();
                };
                if i + 1 == n {
                    last = Some(job);
                } else if let Ok(h) = thread::Builder::new().name("lean-preconnect".into()).spawn(job) {
                    handles.push(h);
                }
            }
            if let Some(job) = last {
                job();
            }
            for h in handles {
                let _ = h.join();
            }
        });
        if spawned.is_err() {
            let mut st = lock(&self.stash.m);
            st.pending.remove(&key_for_error);
            drop(st);
            self.stash.changed.notify_all();
        }
    }

    fn background_timeout(&self) -> NextTimeout {
        background_timeout(self.connect_timeout)
    }

    pub(crate) fn prefetch_dns(self: &Arc<Self>, uri: Uri) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static BUSY: AtomicUsize = AtomicUsize::new(0);
        if BUSY.fetch_add(1, Ordering::Relaxed) >= 6 {
            BUSY.fetch_sub(1, Ordering::Relaxed);
            return;
        }
        let net = self.clone();
        let work = lean_sys::same_job(move || {
            let _ = net.resolve_for(&uri);
            BUSY.fetch_sub(1, Ordering::Relaxed);
        });
        if thread::Builder::new().name("lean-dns-hint".into()).spawn(work).is_err() {
            BUSY.fetch_sub(1, Ordering::Relaxed);
        }
    }

    fn resolve_for(&self, uri: &Uri) -> Result<ResolvedSocketAddrs, UError> {
        let via = self.route(uri).map_err(through_ureq)?;
        resolve_route(&self.resolver, uri, via.map(|p| &**p), &self.config, self.background_timeout())
    }

    fn connect_in_background(&self, uri: &Uri) -> Result<Boxed, UError> {
        use ureq::unversioned::transport::time::Instant as UInstant;
        let timeout = self.background_timeout();
        let all = self.resolve_for(uri)?;
        let mut addrs = self.resolver.empty();
        all.iter().filter(|a| permitted(**a)).for_each(|a| addrs.push(*a));
        if addrs.is_empty() {
            return Err(refused());
        }
        let details = ConnectionDetails {
            uri,
            addrs,
            config: &self.config,
            request_level: false,
            resolver: &*self.resolver,
            now: UInstant::now(),
            timeout,
            current_time: Arc::new(UInstant::now),
            run_connector: Arc::new(|_d: &ConnectionDetails| Err(UError::ConnectionFailed)),
            register_shutdown: Arc::new(|_h| Ok(())),
        };
        self.open_raw(&details)
    }

    /// Number of preconnected connections currently parked and not yet used (diagnostics).
    pub(crate) fn parked(&self) -> usize {
        lock(&self.stash.m).ready.iter().filter(|p| p.fresh).count()
    }

    /// Number of idle connections (used or preconnected) in the pool.
    pub(crate) fn idle_connections(&self) -> usize {
        self.stash.idle_count()
    }

    /// Closes idle connections that outlived their time (the timer calls this).
    pub(crate) fn sweep(&self) -> usize {
        let gone = self.stash.drain_older_than(Instant::now(), None);
        gone.len()
    }

    /// The idle pool's buffer release (see [`SlimBuffers`]). Returns whether connections are still
    /// waiting for their turn.
    pub(crate) fn release_idle_buffers(&self) -> bool {
        self.stash.release_buffers(Instant::now()) > 0
    }

    /// Closes every idle connection that has been idle at least `min_idle`, and idle HTTP/2
    /// connections that have been unused that long. Returns the number closed. Connections
    /// in use are never touched.
    pub(crate) fn trim_idle(&self, min_idle: Duration) -> usize {
        let gone = self.stash.drain_older_than(Instant::now(), Some(min_idle));
        let mut n = gone.len();
        drop(gone);
        if let Some(h2) = &self.h2 {
            n += h2.close_idle(min_idle);
        }
        #[cfg(feature = "http3")]
        if let Some(h3) = &self.h3 {
            n += h3.close_idle(min_idle);
        }
        n
    }
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared").finish()
    }
}

/// Resolver handed to `ureq`; shares the cache with `preconnect`.
#[derive(Debug)]
pub(crate) struct SharedResolver(pub(crate) Arc<Shared>);

impl Resolver for SharedResolver {
    fn resolve(&self, uri: &Uri, config: &Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, UError> {
        let started = Instant::now();
        let via = self.0.route(uri).map_err(through_ureq)?;
        let all = resolve_route(&self.0.resolver, uri, via.map(|p| &**p), config, timeout)?;
        note(|m| m.dns = Some((started, Instant::now())));
        let mut allowed = self.empty();
        all.iter().filter(|a| permitted(**a)).for_each(|a| allowed.push(*a));
        if allowed.is_empty() && !all.is_empty() {
            return Err(refused());
        }
        Ok(allowed)
    }
}

/// The connector handed to `ureq`: an idle connection first, else open a new one.
#[derive(Debug)]
pub(crate) struct LeanConnector(pub(crate) Arc<Shared>);

impl Connector<()> for LeanConnector {
    type Out = Boxed;

    fn connect(&self, details: &ConnectionDetails, _chained: Option<()>) -> Result<Option<Boxed>, UError> {
        let key = origin_key(details.uri);
        let patience = details.timeout.not_zero().map(|d| *d).unwrap_or(Duration::from_secs(30));
        match self.0.acquire(&key, patience)? {
            Acquired::Idle(t, permit, fresh) => {
                if fresh {
                    add(&self.0.counters.preconnect_hits, 1);
                }
                note(|m| {
                    m.dns = None;
                    m.reused = true;
                });
                Ok(Some(self.0.track(t, permit)))
            }
            Acquired::Open(permit) => {
                let started = Instant::now();
                let raw = self.0.open_raw(details)?;
                note(|m| m.connect = Some((started, Instant::now())));
                Ok(Some(self.0.track(raw, permit)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    #[test]
    fn interleave_alternates_families_starting_with_the_first() {
        let v = interleave_families(&[a("[::1]:1"), a("[::2]:1"), a("1.1.1.1:1"), a("2.2.2.2:1")]);
        assert_eq!(v, vec![a("[::1]:1"), a("1.1.1.1:1"), a("[::2]:1"), a("2.2.2.2:1")]);
        let v = interleave_families(&[a("1.1.1.1:1"), a("[::1]:1"), a("2.2.2.2:1")]);
        assert_eq!(v, vec![a("1.1.1.1:1"), a("[::1]:1"), a("2.2.2.2:1")]);
        assert!(interleave_families(&[]).is_empty());
    }

    #[test]
    fn happy_connect_skips_a_dead_first_address() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let good = l.local_addr().unwrap();
        // A port nobody listens on: refused at once.
        let dead = {
            let t = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            t.local_addr().unwrap()
        };
        let t = Instant::now();
        let s = connect_happy(&[dead, good], Some(Duration::from_secs(5)), Duration::from_millis(250), true).unwrap();
        assert_eq!(s.peer_addr().unwrap(), good);
        assert!(t.elapsed() < Duration::from_millis(200), "{:?}", t.elapsed());
        // All dead: an error, quickly.
        assert!(connect_happy(&[dead, dead], Some(Duration::from_secs(5)), Duration::from_millis(250), true).is_err());
        assert!(connect_happy(&[], None, Duration::from_millis(250), true).is_err());
    }

    #[test]
    fn happy_connect_starts_second_attempt_after_the_delay() {
        // 192.0.2.1 is TEST-NET-1: packets are dropped or rejected, never answered.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let good = l.local_addr().unwrap();
        let t = Instant::now();
        let s = connect_happy(&[a("192.0.2.1:9"), good], Some(Duration::from_secs(5)), Duration::from_millis(100), false).unwrap();
        assert_eq!(s.peer_addr().unwrap(), good);
        assert!(t.elapsed() < Duration::from_millis(1500), "{:?}", t.elapsed());
    }

    fn transport_pair(tls_inside: bool) -> (LeanTcpTransport, TcpStream) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (server, _) = l.accept().unwrap();
        let t = LeanTcpTransport {
            peer: client.peer_addr().ok(),
            stream: client,
            buffers: SlimBuffers::new(1024, 1024),
            timeout_read: None,
            timeout_write: None,
            tls_inside,
            used: false,
            watched_by: 0,
            absolute: None,
            begun: false,
        };
        (t, server)
    }

    #[test]
    fn is_open_tolerates_waiting_bytes_only_on_a_fresh_tls_socket() {
        // Plain socket: waiting bytes are garbage.
        let (mut t, mut peer) = transport_pair(false);
        assert!(t.is_open());
        peer.write_all(b"x").unwrap();
        std::thread::sleep(Duration::from_millis(30));
        assert!(!t.is_open());
        // TLS socket, never used: waiting bytes are session tickets, not consumed by the check.
        let (mut t, mut peer) = transport_pair(true);
        peer.write_all(b"ticket").unwrap();
        std::thread::sleep(Duration::from_millis(30));
        assert!(t.is_open());
        assert!(t.is_open(), "peek must not consume");
        // After a request went out, waiting bytes (close_notify) mean: do not reuse.
        t.used = true;
        assert!(!t.is_open());
        // A used TLS socket whose peer wrote and closed is dead; an idle one with nothing waiting is fine.
        let (mut t, peer) = transport_pair(true);
        t.used = true;
        assert!(t.is_open());
        drop(peer);
        std::thread::sleep(Duration::from_millis(30));
        assert!(!t.is_open());
    }

    #[test]
    fn dns_cache_is_bounded_and_drops_the_oldest_not_everything() {
        let counters = Arc::new(Counters::default());
        let r = CachingResolver::new(Duration::from_secs(60), Duration::from_secs(3), counters.clone(), None, None);
        let cfg = ureq::Agent::config_builder().build();
        let uri = |i: u32| -> Uri { format!("http://10.{}.{}.1:80/", i / 250, i % 250).parse().unwrap() };
        for i in 0..700 {
            r.resolve(&uri(i), &cfg, background_timeout(None)).unwrap();
            assert!(r.len() <= DNS_CACHE_MAX, "{} entries after {i} lookups", r.len());
        }
        // The recent hosts are still cached (a flush of everything would have lost them) ...
        let before = counters.dns_cache_hits.load(Ordering::Relaxed);
        for i in 690..700 {
            r.resolve(&uri(i), &cfg, background_timeout(None)).unwrap();
        }
        assert_eq!(counters.dns_cache_hits.load(Ordering::Relaxed) - before, 10);
        // ... the old ones are gone, and the cache can be emptied on demand.
        let before = counters.dns_lookups.load(Ordering::Relaxed);
        r.resolve(&uri(0), &cfg, background_timeout(None)).unwrap();
        assert_eq!(counters.dns_lookups.load(Ordering::Relaxed) - before, 1);
        r.clear();
        assert_eq!(r.len(), 0);
    }

    #[test]
    fn permits_enforce_both_limits_and_release_on_drop() {
        let l = Limits::new(2, 3, Arc::new(Counters::default()));
        let a1 = l.try_reserve("a").unwrap();
        let _a2 = l.try_reserve("a").unwrap();
        assert_eq!(l.try_reserve("a").err(), Some(Full::Host));
        let _b1 = l.try_reserve("b").unwrap();
        assert_eq!(l.try_reserve("b").err(), Some(Full::Total));
        assert_eq!(l.live(), 3);
        drop(a1);
        let _b2 = l.try_reserve("b").unwrap();
        assert!(l.reserve_wait("c", Duration::from_millis(30)).is_none());
        // A waiter is woken by a release on another thread.
        let l2 = l.clone();
        let h = thread::spawn(move || l2.reserve_wait("c", Duration::from_secs(5)).is_some());
        thread::sleep(Duration::from_millis(30));
        drop(_a2);
        assert!(h.join().unwrap());
    }

    #[test]
    fn tls_config_builds_with_resumption_and_alpn() {
        let tls = LeanTls::new(Arc::new(Counters::default()));
        let cfg = tls.config().unwrap();
        assert_eq!(cfg.alpn_protocols, vec![b"http/1.1".to_vec()]);
    }
}
