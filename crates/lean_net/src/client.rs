//! The blocking [`Client`].

use lean_mem::{MemoryPressure, PageVec};
use std::collections::HashMap;
use std::io::Read;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use url::Url;

use crate::address::{AddressPolicy, AddressSpace, PolicyGuard, Spaces};
use crate::cache::{policy_with, vary_names, Cache, Lookup, Policy, Validators};
use crate::profile::{ClearWhat, Profile, ProfileError};
use crate::ctl::{CancelHandle, EarlyHints};
use crate::conn::{add, origin_key, Counters, LeanConnector, NetStats, Shared, SharedOpts, TestResolver};
use crate::cookies::{CookieContext, CookiePartition};
use crate::h2conn::{H2Body, H2Outcome, H2Request, H2Response};
use crate::body::{SharedBody, SharedFetched, Stored, CHUNK};
use crate::decode::{read_chunks, read_pages, wrap_decoders, Between, SNIFF};
use crate::mime::{parse_content_type, sniff_mime};
use crate::conn::literal_space;
use crate::doh::{Doh, DohConfig};
use crate::login::{self, Challenge, LoginFor, OwnLogins};
use crate::proxy::ProxyConfig;
use crate::upload::UploadBody;
use crate::timing::{Marks, Recorder, ResourceTiming, Timer};
use crate::NetError;

/// Request header sent when the caller does not set `Accept-Encoding`.
const ACCEPT_ENCODING: &str = "gzip, deflate, br";

/// Maximum number of redirects followed per fetch.
pub const MAX_REDIRECTS: usize = 20;

pub(crate) const ADDRESS_BLOCKED: &str = "the address is on a more private network than the page";

/// Cookie jar hook. The client calls [`CookieJar::cookies_for`] before each HTTP(S) hop
/// (including every redirect hop) and [`CookieJar::store`] with every `Set-Cookie` value of
/// each response, redirects included. [`crate::MemoryCookieJar`] is the implementation that
/// ships; set [`ClientConfig::cookie_jar`] to plug it in.
pub trait CookieJar: Send + Sync {
    /// Value for the `Cookie` request header for `url`, if any.
    fn cookies_for(&self, url: &Url) -> Option<String>;
    /// Called with all `Set-Cookie` header values of a response received from `url`.
    fn store(&self, url: &Url, set_cookie: &[String]);
    /// Like [`cookies_for`](Self::cookies_for) for a request with a known `SameSite` context.
    /// A jar that does not implement it takes part in same-site requests only.
    fn cookies_in(&self, url: &Url, ctx: CookieContext) -> Option<String> {
        (ctx == CookieContext::SameSite).then(|| self.cookies_for(url)).flatten()
    }
    /// Like [`store`](Self::store) for a request with a known `SameSite` context.
    fn store_in(&self, url: &Url, set_cookie: &[String], ctx: CookieContext) {
        if ctx == CookieContext::SameSite {
            self.store(url, set_cookie);
        }
    }
    /// Like [`cookies_in`](Self::cookies_in) on a page whose top-level site is known. A jar that
    /// does not implement it knows no partitions: it has nothing for third parties whose cookies
    /// are partitioned, and answers everybody else as before.
    fn cookies_partitioned(&self, url: &Url, ctx: CookieContext, partition: &CookiePartition) -> Option<String> {
        if partition.is_third_party() { None } else { self.cookies_in(url, ctx) }
    }
    /// Like [`store_in`](Self::store_in) on a page whose top-level site is known.
    fn store_partitioned(&self, url: &Url, set_cookie: &[String], ctx: CookieContext, partition: &CookiePartition) {
        if !partition.is_third_party() {
            self.store_in(url, set_cookie, ctx);
        }
    }
}

/// The cookies of a request, by what it says about its page. Without an explicit partition the
/// top-level site is that of the cache partition; without either the jar is on its own.
pub(crate) struct CookieView<'a> {
    pub mode: RequestCookies,
    pub partition: Option<&'a CookiePartition>,
    pub cache_partition: Option<&'a str>,
}

impl CookieView<'_> {
    fn partition(&self) -> Option<CookiePartition> {
        self.partition.cloned().or_else(|| self.cache_partition.filter(|p| p.starts_with("http")).map(CookiePartition::first_party))
    }

    pub(crate) fn get(&self, jar: &Option<Arc<dyn CookieJar>>, url: &Url) -> Option<String> {
        let (jar, ctx) = (jar.as_ref()?, self.mode.context()?);
        match self.partition() {
            Some(p) => jar.cookies_partitioned(url, ctx, &p),
            None => jar.cookies_in(url, ctx),
        }
    }

    pub(crate) fn store(&self, jar: &Option<Arc<dyn CookieJar>>, url: &Url, set_cookie: &[String]) {
        let (Some(jar), Some(ctx), false) = (jar, self.mode.context(), set_cookie.is_empty()) else { return };
        match self.partition() {
            Some(p) => jar.store_partitioned(url, set_cookie, ctx, &p),
            None => jar.store_in(url, set_cookie, ctx),
        }
    }
}

/// What happens when a server redirects.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RedirectMode {
    /// Follow, up to [`MAX_REDIRECTS`] times.
    #[default]
    Follow,
    /// Return the 3xx response with its `Location`; the caller decides. It also decides by the URL
    /// who may read the answer, so it should ask [`Profile::hsts_upgrade`] first: if the client
    /// has to upgrade such a request itself, no same-site cookies take part, and `final_url` tells.
    Manual,
}

/// How cookies take part in a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestCookies {
    /// Neither sent nor stored.
    Omit,
    /// Sent and stored as this context allows.
    Send(CookieContext),
}

impl RequestCookies {
    pub(crate) fn context(self) -> Option<CookieContext> {
        match self {
            RequestCookies::Omit => None,
            RequestCookies::Send(ctx) => Some(ctx),
        }
    }
}

/// How a request uses the HTTP cache ([`Request::cache_mode`]); the names follow the Fetch
/// standard's `RequestCache`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CacheMode {
    /// Fresh entries answer, stale ones are revalidated, responses are stored.
    #[default]
    Default,
    /// Skip the cache for reading (no entry answers, no validators are sent) but store the response.
    /// Adds `Cache-Control: no-cache` and `Pragma: no-cache` to the request.
    Reload,
    /// Neither read nor store, in memory or on disk. Adds `Cache-Control: no-cache` and
    /// `Pragma: no-cache` to the request.
    NoStore,
    /// Never answer from a fresh entry without asking the server: an entry with validators is
    /// revalidated (`304` serves it), one without is fetched. The response is stored. Entries
    /// marked `immutable` are still served while fresh.
    NoCache,
    /// Any stored entry answers, stale ones too, without contacting the server; no entry means
    /// the network. The response is stored.
    ForceCache,
    /// Any stored entry answers, stale ones too; no entry gives [`NetError::NotCached`] and the
    /// network is never touched.
    OnlyIfCached,
}

impl CacheMode {
    fn reads(self) -> bool {
        !matches!(self, CacheMode::Reload | CacheMode::NoStore)
    }
    fn stores(self) -> bool {
        self != CacheMode::NoStore
    }
}

/// How long a preconnected origin counts against a page's budget.
const PRECONNECT_WINDOW: Duration = Duration::from_secs(30);

/// Most background revalidations at once.
const MAX_SWR_THREADS: usize = 4;

/// Client configuration.
#[derive(Clone)]
pub struct ClientConfig {
    /// Default `User-Agent` header.
    pub user_agent: String,
    /// Default `Accept` header.
    pub accept: String,
    /// The languages of the user, the first one first, like `de-DE`. Requests carry at most
    /// two as `Accept-Language`, see [`Client::languages`]; none (default): no such header.
    pub languages: Vec<String>,
    /// Allow `file:` URLs.
    pub allow_file: bool,
    /// Cache byte budget; `0` disables the cache. Default 16 MB.
    pub cache_budget_bytes: usize,
    /// Timeout used when a request has none. Default 30 s; `None` means no timeout.
    pub default_timeout: Option<Duration>,
    /// Size limit used when a request has none. Default 256 MB.
    pub default_max_response_bytes: usize,
    /// Idle connections kept for reuse (total). Default 16.
    pub max_idle_connections: usize,
    /// Optional cookie jar hook (none by default). With a persistent profile use
    /// `Some(profile.cookie_jar())`.
    pub cookie_jar: Option<Arc<dyn CookieJar>>,
    /// Store responses that carry `Set-Cookie` (the header itself is never stored or replayed; the
    /// cookies went to the jar when the response arrived). Default `false`: such responses are
    /// not cached at all, which is safe but loses most static files of sites that set a tracking
    /// cookie on every response (Wikipedia does). Applies to the memory and the disk tier.
    pub cache_set_cookie_responses: bool,
    /// Persistent state: disk tier of the cache, HSTS, remembered protocols. `None` (default)
    /// gives the client a private in-memory profile, so HSTS still works within its lifetime
    /// and nothing touches the disk.
    pub profile: Option<Profile>,
    /// Limit for establishing a TCP connection (and the TLS handshake). Default 10 s.
    pub connect_timeout: Option<Duration>,
    /// Limit for a single read from a connection (a stalled server). Default 20 s.
    pub read_timeout: Option<Duration>,
    /// How long resolved addresses are reused. Default 30 s; zero disables the DNS cache; at most
    /// 10 minutes (the system resolver does not report the record's own TTL, so this is a guess
    /// that must stay short).
    pub dns_ttl: Duration,
    /// How long a name that does not exist (`NXDOMAIN`; not a timeout or a server failure) is
    /// remembered, so that many references to a dead host cost one lookup. Default 3 s; zero turns
    /// it off; at most 1 minute.
    pub dns_negative_ttl: Duration,
    /// Most distinct origins one page (one [`Request::cache_partition`] value) may have
    /// [`preconnect_for`](Client::preconnect_for) open within 30 s; further origins are refused
    /// and counted in [`NetStats::preconnects_refused`]. Default 6.
    pub max_preconnect_origins: usize,
    /// Delay before the next address is tried in parallel (happy eyeballs). Default 250 ms.
    pub happy_eyeballs_delay: Duration,
    /// Requests in flight to one HTTP/1.1 origin at the same time, and the most connections
    /// (in use, idle and being opened, preconnections included) the client holds to one origin.
    /// A hard invariant: [`NetStats::peak_host_connections`] never exceeds it. Default 6. An
    /// HTTP/2 origin has one connection and uses the peer's stream limit.
    pub max_connections_per_host: usize,
    /// The most connections the client holds in total, HTTP/1.1 and HTTP/2, idle ones included.
    /// A request that needs one more waits (after closing the longest idle connection, if there
    /// is one). A hard invariant: [`NetStats::peak_total_connections`] never exceeds it.
    /// Default 64.
    pub max_connections_total: usize,
    /// An idle HTTP/1.1 connection is closed (its socket and buffers freed) after this long.
    /// Enforced by a timer, not only when the next request comes. Default 30 s.
    pub idle_connection_timeout: Duration,
    /// Offer HTTP/2 (ALPN `h2`) on https connections. Default `true`. With `false` the client
    /// speaks HTTP/1.1 only, exactly as before HTTP/2 existed.
    pub http2: bool,
    /// An HTTP/2 connection without open streams is closed after this long. Default 60 s.
    pub h2_idle_timeout: Duration,
    /// The same for the last few connections that carried a document ([`Priority::Document`]), so
    /// that the next page of a site needs no new one. Default 5 minutes. Each holds about 44 KiB.
    pub h2_site_idle_timeout: Duration,
    /// Use HTTP/3 for origins that announced it with `Alt-Svc`. Default `true`, but it only has an
    /// effect in builds with the `http3` feature, with [`http2`](Self::http2) on (the two share
    /// their thread), without a proxy in between, and more than one connection allowed per host.
    pub http3: bool,
    /// The proxies to use. `None` (default): those of the environment (`http_proxy`, `https_proxy`,
    /// `all_proxy`, `no_proxy`); [`ProxyConfig::direct`]: none. They serve HTTP/1.1, HTTP/2 and
    /// WebSockets. System settings are read by the caller; when they change, make a new client.
    pub proxy: Option<ProxyConfig>,
    /// Resolve names over HTTPS instead of asking the system. Default `None`.
    pub doh: Option<DohConfig>,
    /// Extra trusted root certificates (DER), added to the built-in web roots. For tests that
    /// run their own TLS server; production code leaves this empty.
    pub test_root_certs: Vec<Vec<u8>>,
    /// Tests only: treats these socket addresses as if they were in the given space, so that a
    /// server on 127.0.0.1 can play a public one. Production code leaves this empty.
    pub test_address_spaces: Vec<(SocketAddr, AddressSpace)>,
    /// Tests only: resolves names instead of the system. Not cached. Production code leaves
    /// this empty.
    pub test_resolver: Option<TestResolver>,
    /// Hosts that are here and not in the network, see [`OwnHosts`].
    pub own_hosts: Option<OwnHosts>,
    /// Which other hosts the pages of those may read, see [`OwnReach`].
    pub own_reach: Option<OwnReach>,
    /// Which of their files are for others, see [`OwnLends`].
    pub own_lends: Option<OwnLends>,
    /// What they add to the documents of frames, see [`OwnWorlds`].
    pub own_worlds: Option<OwnWorlds>,
    /// Who is asked for the name and the password that a server wants, see [`OwnLogins`].
    pub own_logins: Option<OwnLogins>,
}

/// The type and the bytes of what is at an address of an own host, and its policies if they are
/// others than [`OWN_POLICY`]; `None` if there is nothing.
pub type OwnAnswer = Option<(String, Vec<u8>, Option<String>)>;

/// Answers requests for hosts that are here, for the pages of extensions. `None` for all other
/// addresses. Only pages of the same host can use what is there, or have it in a frame.
#[derive(Clone)]
pub struct OwnHosts(pub Arc<dyn Fn(&str) -> Option<OwnAnswer> + Send + Sync>);

/// Whether pages of an own host, given its origin, may read what is at an address of the web as
/// if it was their own. The user has allowed it, so the server is not asked.
#[derive(Clone)]
pub struct OwnReach(pub Arc<dyn Fn(&str, &str) -> bool + Send + Sync>);

/// Whether a page of the web, given its origin, may have what is at an address of an own host: load
/// it, read it and show it in a frame.
#[derive(Clone)]
pub struct OwnLends(pub Arc<dyn Fn(&str, &str) -> bool + Send + Sync>);

/// What there is for the document of a frame at this address, or, if the second is true, for one
/// that the document at this address has made itself: whether it is a page of an own host, and a
/// text for its scripts. The network has nothing to do with it; it is here as all frames have
/// the client.
#[derive(Clone)]
#[allow(clippy::type_complexity)]
pub struct OwnWorlds(pub Arc<dyn Fn(&str, bool) -> Option<(bool, String)> + Send + Sync>);

/// The policy for the pages of own hosts: scripts of their own only.
pub const OWN_POLICY: &str = "script-src 'self' 'wasm-unsafe-eval'; object-src 'self'; base-uri 'self'; frame-ancestors 'self'";

impl Default for ClientConfig {
    fn default() -> Self {
        ClientConfig {
            user_agent: crate::agent::user_agent(),
            accept: "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8".to_string(),
            languages: Vec::new(),
            allow_file: true,
            cache_budget_bytes: 16 * 1024 * 1024,
            default_timeout: Some(Duration::from_secs(30)),
            default_max_response_bytes: 256 * 1024 * 1024,
            max_idle_connections: 16,
            cookie_jar: None,
            profile: None,
            cache_set_cookie_responses: false,
            connect_timeout: Some(Duration::from_secs(10)),
            read_timeout: Some(Duration::from_secs(20)),
            dns_ttl: Duration::from_secs(30),
            dns_negative_ttl: Duration::from_secs(3),
            max_preconnect_origins: 6,
            happy_eyeballs_delay: Duration::from_millis(250),
            max_connections_per_host: 6,
            max_connections_total: 64,
            idle_connection_timeout: Duration::from_secs(30),
            http2: true,
            h2_idle_timeout: Duration::from_secs(60),
            h2_site_idle_timeout: Duration::from_secs(300),
            http3: true,
            proxy: None,
            doh: None,
            test_root_certs: Vec::new(),
            test_address_spaces: Vec::new(),
            test_resolver: None,
            own_hosts: None,
            own_reach: None,
            own_lends: None,
            own_worlds: None,
            own_logins: None,
        }
    }
}

/// A fetch request.
#[derive(Debug, Clone)]
pub struct Request {
    /// Absolute URL.
    pub url: String,
    /// HTTP method, upper case (`GET`, `POST`, ...).
    pub method: String,
    /// Extra request headers (names are case-insensitive).
    pub headers: Vec<(String, String)>,
    /// Request body.
    pub body: Vec<u8>,
    /// Overall deadline including redirects and body; `None` uses the client default.
    pub timeout: Option<Duration>,
    /// Maximum decoded body size; `None` uses the client default.
    pub max_response_bytes: Option<usize>,
    /// Referring URL; sent as `Referer` (without fragment and credentials, never on https to http).
    pub referrer: Option<String>,
    /// What to do with redirects. Default: follow.
    pub redirects: RedirectMode,
    /// Whether and in which context cookies are used. Default: a same-site request.
    pub cookies: RequestCookies,
    /// Addresses the request may contact. Default: all. A response that is refused for this
    /// is a [`NetError::Blocked`], and the address was not contacted.
    pub addresses: AddressPolicy,
    /// A request body that is read while it is sent, for uploads that should not be held in memory;
    /// it replaces `body`. The total timeout covers the sending too, so give a large upload an
    /// [`idle_timeout`](Self::idle_timeout) (then there is no total one).
    pub body_stream: Option<UploadBody>,
    /// The page the request belongs to, for the cookie jar. Default (`None`): ordinary cookies as
    /// ever, and `Partitioned` ones under the top-level site that `cache_partition` begins with.
    /// Use [`CookiePartition::top_level`] to navigate the page itself and
    /// [`CookiePartition::third_party`] for frames whose cookies must stay on this page's site.
    pub cookie_partition: Option<CookiePartition>,
    /// Only cache entries stored with the same value answer this request.
    pub cache_partition: Option<String>,
    /// How the request uses the cache. Default: [`CacheMode::Default`].
    pub cache_mode: CacheMode,
    /// Whether the profile's disk tier may take part (read and write). Default `true`. Set it to
    /// `false` for one-off partitions (a private context, an opaque origin) whose entries could
    /// never be hit again after a restart anyway; the in-memory cache still works.
    pub disk_cache: bool,
    /// How long a quiet connection may stay silent while the response arrives. Default: the
    /// client's [`ClientConfig::read_timeout`]. Anything else makes the request a *stream* (server
    /// events, long polling): the overall [`timeout`](Self::timeout) then ends when the response
    /// head has arrived (name resolution, connect, TLS and the wait for the head keep their
    /// limits), and the body is only limited by this setting.
    pub idle_timeout: IdleTimeout,
    /// Lets another thread cancel this fetch. See [`CancelHandle`].
    pub cancel: Option<CancelHandle>,
    /// Told about `103 Early Hints` while the final response is still being prepared. See [`EarlyHints`].
    pub early_hints: Option<EarlyHints>,
    /// The server may be told a name and a password, if [`ClientConfig::own_logins`] knows them.
    pub login: Option<LoginFor>,
    /// What the request is for; sent as an RFC 9218 `priority` header on HTTP/2. Default: nothing sent.
    pub priority: Priority,
}

/// How long a connection may be silent while a response body is read. See [`Request::idle_timeout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IdleTimeout {
    /// The client's [`ClientConfig::read_timeout`], and the request's total timeout covers the body.
    #[default]
    Default,
    /// A stream that may be quiet for ever (an `EventSource` between events).
    Never,
    /// A stream that is cut when nothing arrives for this long.
    After(Duration),
}

/// What a request is for. Mapped to an RFC 9218 urgency (`u=0` most urgent, 7 least; `i` = may be
/// interleaved with others) in a `priority` header of HTTP/2 requests, and used to order requests
/// that wait for an HTTP/2 connection to open. HTTP/1.1 requests carry nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Priority {
    /// Not stated: no header (the server's default, `u=3`).
    #[default]
    Default,
    /// The page itself: `u=0`.
    Document,
    /// A style sheet: `u=1`.
    Style,
    /// A web font: `u=1`.
    Font,
    /// A script: `u=2`.
    Script,
    /// An image: `u=4, i`.
    Image,
    /// Prefetches, beacons, analytics: `u=6, i`.
    Low,
}

impl Priority {
    /// The value of the `priority` header, `None` for [`Priority::Default`].
    pub fn header_value(self) -> Option<&'static str> {
        match self {
            Priority::Default => None,
            Priority::Document => Some("u=0"),
            Priority::Style | Priority::Font => Some("u=1"),
            Priority::Script => Some("u=2"),
            Priority::Image => Some("u=4, i"),
            Priority::Low => Some("u=6, i"),
        }
    }

    /// Urgency used to order waiting requests (lower first); `Default` is 3 as in RFC 9218.
    pub(crate) fn urgency(self) -> u8 {
        match self {
            Priority::Default => 3,
            Priority::Document => 0,
            Priority::Style | Priority::Font => 1,
            Priority::Script => 2,
            Priority::Image => 4,
            Priority::Low => 6,
        }
    }
}

impl Request {
    /// A GET request for `url` with defaults.
    pub fn get(url: impl Into<String>) -> Self {
        Request {
            url: url.into(),
            method: "GET".into(),
            headers: Vec::new(),
            body: Vec::new(),
            timeout: None,
            max_response_bytes: None,
            referrer: None,
            redirects: RedirectMode::Follow,
            cookies: RequestCookies::Send(CookieContext::SameSite),
            addresses: AddressPolicy::Any,
            body_stream: None,
            cookie_partition: None,
            cache_partition: None,
            cache_mode: CacheMode::Default,
            disk_cache: true,
            idle_timeout: IdleTimeout::Default,
            cancel: None,
            early_hints: None,
            login: None,
            priority: Priority::Default,
        }
    }
}

/// A completed response. Bodies are already content-decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// HTTP status (200 for `file:`, `data:`, `about:`).
    pub status: u16,
    /// Header names (lower case) and values. `content-encoding` and `content-length` are removed.
    pub headers: Vec<(String, String)>,
    /// Decoded body.
    pub body: Vec<u8>,
    /// URL after redirects.
    pub final_url: String,
    /// MIME essence, lower case; from `Content-Type` or sniffed.
    pub mime: String,
    /// Charset label from `Content-Type`, lower case.
    pub charset: Option<String>,
}

impl Response {
    /// First header value with this (case-insensitive) name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// How the cache took part in a fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheOutcome {
    /// Not served from the cache (fetched from the network, or not cacheable).
    Network,
    /// Served from the cache; the server was not contacted.
    Hit,
    /// A stale entry was revalidated; the server answered `304 Not Modified`.
    Revalidated,
}

/// Protocol that carried a response. See [`Fetched::protocol`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetProtocol {
    /// No HTTP exchange: cache hit, `file:`, `data:` or `about:`.
    None,
    /// HTTP/1.1 (over TCP or TLS).
    Http1,
    /// HTTP/2 (over TLS, negotiated with ALPN).
    Http2,
    /// HTTP/3 (over QUIC); only in builds with the `http3` feature.
    Http3,
}

impl NetProtocol {
    /// The ALPN identifier, which is what `PerformanceResourceTiming.nextHopProtocol` shows;
    /// empty for [`NetProtocol::None`].
    pub fn alpn(self) -> &'static str {
        match self {
            NetProtocol::None => "",
            NetProtocol::Http1 => "http/1.1",
            NetProtocol::Http2 => "h2",
            NetProtocol::Http3 => "h3",
        }
    }
}

/// A response plus how it was obtained. See [`Client::fetch_detailed`].
#[derive(Debug, Clone)]
pub struct Fetched {
    /// The response, as returned by [`Client::fetch`].
    pub response: Response,
    /// Bytes received for this fetch, all redirect hops included: response heads
    /// (reconstructed from the parsed headers, so approximate) plus the encoded body
    /// before content decoding. Zero for cache hits and local schemes. TLS and TCP
    /// framing overhead is not counted.
    pub wire_bytes: u64,
    /// Body size after content decoding.
    pub decoded_bytes: u64,
    /// Whether the cache was involved.
    pub cache: CacheOutcome,
    /// Protocol of the last network hop (the one that produced `response`); `None` when
    /// nothing went over the network. A revalidated entry reports the protocol of the 304.
    pub protocol: NetProtocol,
    /// Where the server of the final response is; `None` for local schemes, and for
    /// names (not addresses) behind a proxy.
    /// Cache hits report where the stored response came from.
    pub address_space: Option<AddressSpace>,
    /// When each phase happened, sizes, and whether the connection was reused.
    pub timing: ResourceTiming,
}

/// Largest response head accepted on HTTP/1.1 (status line and all header lines). HTTP/2 has its
/// own, in `h2conn::MAX_HEADER_LIST`. At most 128 header lines are parsed (`ureq-proto`).
const MAX_RESPONSE_HEAD: usize = 64 * 1024;
/// Most space reserved for a body from its announced length (address space, not memory).
const MAX_PRESIZE: usize = 64 << 20;
/// Bodies announced smaller than this (or compressed ones whose wire size is) are not read into pages
/// of their own: a heap block does as well, and a mapping costs a system call.
const DIRECT_MIN: usize = 32 * 1024;
/// Compressed bodies: the region reserved is this many times the wire size (it costs nothing until
/// written; a body that expands more makes the region grow).
const EXPECTED_EXPANSION: usize = 24;
/// The pages a body is read into, from what is known of its size; `None` for the buffered path.
fn pages_for(announced: usize, wire_len: usize, keep_up_to: usize, first: usize) -> Option<PageVec<u8>> {
    if keep_up_to == 0 || keep_up_to < first {
        return None;
    }
    let expect = if announced > 0 {
        announced
    } else if wire_len >= 8 * 1024 {
        wire_len.saturating_mul(EXPECTED_EXPANSION).max(256 * 1024)
    } else {
        0
    };
    (expect >= DIRECT_MIN).then(|| PageVec::<u8>::zeroed(expect.min(keep_up_to).min(MAX_PRESIZE)))
}
const INPUT_BUFFER: usize = 32 * 1024;
const OUTPUT_BUFFER: usize = 16 * 1024;

/// Closes idle connections on a timer, so a quiet client holds no sockets (and no buffers)
/// longer than [`ClientConfig::idle_connection_timeout`]. One thread per client, started
/// with it, asleep almost always; it ends when the client is dropped.
struct Reaper {
    stop: Arc<(Mutex<bool>, Condvar)>,
}

impl Reaper {
    fn start(net: &Arc<Shared>, idle_timeout: Duration) -> Reaper {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let (weak, s2) = (Arc::downgrade(net), stop.clone());
        let every = (idle_timeout / 4).clamp(Duration::from_millis(20), Duration::from_secs(5));
        let _ = net.stash.wake.set(stop.clone());
        let _ = std::thread::Builder::new().name("lean-net-reaper".into()).stack_size(128 * 1024).spawn(move || {
            // Quick ticks while an idle connection still holds its buffers; otherwise a long sleep
            // that a connection going idle cuts short.
            let mut wait = every;
            loop {
                {
                    let (m, cv) = &*s2;
                    let g = m.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(net) = weak.upgrade() {
                        net.stash.sleeping.store(wait >= Duration::from_secs(1), Ordering::Release);
                    }
                    let (g, _) = cv.wait_timeout(g, wait).unwrap_or_else(|e| e.into_inner());
                    if *g {
                        return;
                    }
                }
                match weak.upgrade() {
                    Some(net) => {
                        net.sweep();
                        wait = if net.release_idle_buffers() { every.min(Duration::from_millis(250)) } else { every };
                    }
                    None => return,
                }
            }
        });
        Reaper { stop }
    }
}

impl Drop for Reaper {
    fn drop(&mut self) {
        *self.stop.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.stop.1.notify_all();
    }
}

/// Limits requests in flight per origin (scheme, host, port). Of those that wait, the most
/// urgent goes first, and of these the one that came first.
struct HostGate {
    limit: usize,
    state: Mutex<HashMap<String, Turns>>,
    freed: Condvar,
}

#[derive(Default)]
struct Turns {
    running: usize,
    /// Urgency and number.
    waiting: std::collections::BTreeSet<(u8, u64)>,
    last: u64,
}

/// Whoever has waited this long is not overtaken any more.
const OVERTAKEN: Duration = Duration::from_secs(5);

struct GateGuard<'a> {
    gate: &'a HostGate,
    key: String,
}

impl HostGate {
    fn acquire(&self, key: &str, urgency: u8, deadline: Option<Instant>, counters: &Counters) -> Result<GateGuard<'_>, NetError> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let turns = st.entry(key.to_string()).or_default();
        turns.last += 1;
        let mut own = (urgency, turns.last);
        turns.waiting.insert(own);
        let came = Instant::now();
        loop {
            let now = Instant::now();
            // It is there for as long as something runs or waits.
            let turns = st.entry(key.to_string()).or_default();
            if own.0 != 0 && now.saturating_duration_since(came) >= OVERTAKEN {
                turns.waiting.remove(&own);
                own.0 = 0;
                turns.waiting.insert(own);
            }
            if turns.running < self.limit.max(1) && turns.waiting.first().is_none_or(|w| *w == own) {
                turns.waiting.remove(&own);
                turns.running += 1;
                counters.peak_host_concurrency.fetch_max(turns.running as u64, Ordering::Relaxed);
                let more = turns.running < self.limit.max(1) && !turns.waiting.is_empty();
                drop(st);
                if more {
                    self.freed.notify_all();
                }
                return Ok(GateGuard { gate: self, key: key.to_string() });
            }
            if deadline.is_some_and(|d| now >= d) {
                turns.waiting.remove(&own);
                if turns.running == 0 && turns.waiting.is_empty() {
                    st.remove(key);
                }
                drop(st);
                // Another may be the first now.
                self.freed.notify_all();
                return Err(NetError::Timeout);
            }
            let most = deadline.map_or(OVERTAKEN, |d| (d - now).min(OVERTAKEN));
            st = self.freed.wait_timeout(st, most).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

impl Drop for GateGuard<'_> {
    fn drop(&mut self) {
        let mut st = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(turns) = st.get_mut(&self.key) {
            turns.running = turns.running.saturating_sub(1);
            if turns.running == 0 && turns.waiting.is_empty() {
                st.remove(&self.key);
            }
        }
        drop(st);
        self.gate.freed.notify_all();
    }
}

/// Counts bytes read from the wrapped reader.
struct CountingReader<R> {
    inner: R,
    count: Arc<AtomicU64>,
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.count.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// A response whose body has not been read.
struct Hop<'a> {
    /// Without a body. `mime` is empty if the server did not say; see [`Hop::sniffed`].
    head: Response,
    set_cookies: Vec<String>,
    wire_bytes: u64,
    protocol: NetProtocol,
    marks: Marks,
    space: Option<AddressSpace>,
    /// The decoded body; `None` if there is none to read.
    body: Option<Box<dyn Read>>,
    /// Encoded body bytes read so far.
    counted: Arc<AtomicU64>,
    /// Size of the body as announced, 0 if unknown.
    announced: usize,
    /// `Content-Length` of the body on the wire (encoded), 0 if unknown.
    wire_len: usize,
    /// The per-origin slot is held until the response body has been read to its end (and the
    /// connection is back in the idle pool) or dropped. Last, so that it is released after
    /// everything that owns the connection.
    slot: Option<GateGuard<'a>>,
}

impl Hop<'_> {
    /// Settles the MIME type from the first bytes of the body.
    fn sniffed(&mut self, first: &[u8], path: &str) {
        if self.head.mime.is_empty() {
            self.head.mime = resolve_mime(None, first, path).0;
        }
    }
}

/// Where a response goes: the head once, then the body in pieces. `false` ends the request.
struct Sink<'a> {
    /// Gets the size of the body too, 0 if unknown.
    head: &'a mut dyn FnMut(&Response, Option<AddressSpace>, usize) -> bool,
    data: &'a mut dyn FnMut(&[u8]) -> bool,
    /// The body is collected (`body`, and the same buffer the cache holds) and `data` is not called.
    keep: bool,
    /// File transfers must checkpoint even a prefix shorter than the sniff buffer.
    download: bool,
    body: Option<Arc<PageVec<u8>>>,
    /// Where a local body is built in `keep` mode.
    scratch: PageVec<u8>,
}

fn go_on(wanted: bool) -> Result<(), NetError> {
    if wanted { Ok(()) } else { Err(NetError::Cancelled) }
}

impl<'a> Sink<'a> {
    fn new(head: &'a mut dyn FnMut(&Response, Option<AddressSpace>, usize) -> bool, data: &'a mut dyn FnMut(&[u8]) -> bool) -> Self {
        Sink { head, data, keep: false, download: false, body: None, scratch: PageVec::new() }
    }

    /// Hands over a response that is there in full.
    fn whole(&mut self, head: &Response, space: Option<AddressSpace>, body: &[u8]) -> Result<(), NetError> {
        go_on((self.head)(head, space, body.len()))?;
        if self.keep {
            self.body = Some(Arc::new(PageVec::from(body)));
            return Ok(());
        }
        body.chunks(CHUNK).try_for_each(|d| go_on((self.data)(d)))
    }

    /// Hands over a response from a cache: in `keep` mode the buffer itself, without a copy.
    fn whole_shared(&mut self, head: &Response, space: Option<AddressSpace>, body: &Arc<PageVec<u8>>) -> Result<(), NetError> {
        go_on((self.head)(head, space, body.len()))?;
        if self.keep {
            self.body = Some(body.clone());
            return Ok(());
        }
        body.chunks(CHUNK).try_for_each(|d| go_on((self.data)(d)))
    }

    /// A piece of a local body (a file) as it is read.
    fn piece(&mut self, d: &[u8]) -> Result<(), NetError> {
        if self.keep {
            self.scratch.extend_from_slice(d);
            Ok(())
        } else {
            go_on((self.data)(d))
        }
    }

    /// The end of a local body.
    fn seal(&mut self) {
        if self.keep && self.body.is_none() {
            let mut b = std::mem::take(&mut self.scratch);
            b.shrink_to_fit();
            self.body = Some(Arc::new(b));
        }
    }
}

/// An origin that offers HTTP/3, and what is needed to use it.
#[cfg(feature = "http3")]
struct H3Route<'a> {
    h3: &'a crate::h3conn::H3Manager,
    h2: &'a crate::h2conn::H2Manager,
    rt: &'a tokio::runtime::Handle,
    target: crate::h2conn::Target,
    port: u16,
}

/// Status, headers, body and protocol of a response, from either transport.
type WireHead = (u16, Vec<(String, String)>, WireBody, NetProtocol);

/// The body of a request.
#[derive(Clone, Copy)]
enum HopBody<'a> {
    Bytes(&'a [u8]),
    Stream(&'a UploadBody),
}

/// The body of a response before decoding, from either transport.
enum WireBody {
    Ureq(ureq::Body),
    H2(H2Body),
}

/// Blocking HTTP client. `Send + Sync`; share it through an `Arc` or a reference.
///
/// One client owns one connection pool, one DNS cache, one TLS session store and one
/// response cache, all shared by every thread that calls it.
pub struct Client {
    _reaper: Arc<Reaper>,
    agent: ureq::Agent,
    pub(crate) config: ClientConfig,
    cache: Arc<Mutex<Cache>>,
    pub(crate) profile: Profile,
    pub(crate) net: Arc<Shared>,
    gate: Arc<HostGate>,
    spaces: Spaces,
    /// Keys of the background revalidations (`stale-while-revalidate`) under way.
    swr_running: Arc<Mutex<std::collections::HashSet<String>>>,
    /// Origins each page (partition) asked to preconnect to lately; see `preconnect_for`.
    preconnected: Arc<Mutex<HashMap<String, Vec<(String, Instant)>>>>,
    /// For the developer tools.
    pub(crate) watching: Arc<crate::watch::Watching>,
    /// The thread of the WebSockets, started with the first one.
    pub(crate) ws_runtime: crate::ws::WsRuntimeCell,
}

impl Client {
    /// Create a client.
    pub fn new(mut config: ClientConfig) -> Client {
        config.languages = crate::languages::pick(&config.languages);
        let counters = Arc::new(Counters::default());
        let ucfg = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            // Every phase has a limit: name resolution and connecting (TLS included) share
            // `connect_timeout`; sending the request, the wait for the response head and every read
            // in between are bounded by `read_timeout`; the whole request, redirects and body
            // included, by `Request::timeout` / `default_timeout` (`timeout_global`, per request).
            // Proxies are the connection layer's business (`proxy.rs`).
            .proxy(None)
            .timeout_resolve(config.connect_timeout)
            .timeout_connect(config.connect_timeout)
            .timeout_send_request(config.read_timeout)
            .timeout_recv_response(config.read_timeout)
            .timeout_per_read(config.read_timeout)
            .timeout_per_write(config.read_timeout)
            .max_response_header_size(MAX_RESPONSE_HEAD)
            // `ureq` keeps no idle connections: it drops every connection it is done with, and
            // `conn::Tracked` hands the reusable ones to the client's own idle pool (counted
            // against the connection limits, swept on a timer, trimmed under memory pressure).
            .max_idle_connections(0)
            .max_idle_connections_per_host(0)
            // `ureq` allocates 128 KiB + 128 KiB per connection (twice for https: the socket has
            // its own pair) the first time it is used and never shrinks them. Requests are a few
            // hundred bytes and a larger read buffer only saves system calls on big bodies.
            .input_buffer_size(INPUT_BUFFER)
            .output_buffer_size(OUTPUT_BUFFER)
            .build();
        let proxy = Arc::new(config.proxy.clone().unwrap_or_else(|| ProxyConfig::from_vars(|n| std::env::var(n).ok())));
        let spaces = Spaces(config.test_address_spaces.clone());
        let net = Shared::new(
            ucfg.clone(),
            counters,
            SharedOpts {
                dns_ttl: config.dns_ttl,
                dns_negative_ttl: config.dns_negative_ttl,
                connect_timeout: config.connect_timeout,
                happy_delay: config.happy_eyeballs_delay,
                http2: config.http2,
                http3: config.http3,
                h2_idle_timeout: config.h2_idle_timeout,
                h2_site_idle_timeout: config.h2_site_idle_timeout,
                extra_roots: config.test_root_certs.clone(),
                spaces: spaces.clone(),
                test_resolver: config.test_resolver.clone(),
                doh: config.doh.clone().map(|d| Doh::new(d, &config, &proxy)),
                proxy,
                max_per_host: config.max_connections_per_host.max(1),
                max_total: config.max_connections_total.max(1),
                max_idle: config.max_idle_connections,
                idle_timeout: config.idle_connection_timeout,
            },
        );
        let agent = ureq::Agent::with_parts(ucfg, LeanConnector(net.clone()), crate::conn::SharedResolver(net.clone()));
        let cache = Arc::new(Mutex::new(Cache::new(config.cache_budget_bytes)));
        let gate = Arc::new(HostGate { limit: config.max_connections_per_host, state: Mutex::new(HashMap::new()), freed: Condvar::new() });
        let profile = config.profile.clone().unwrap_or_else(Profile::ephemeral);
        if let Some(h2) = &net.h2 {
            use crate::h2conn::Proto;
            use crate::profile::ProtocolKind;
            for (origin, kind, left) in profile.protocols() {
                h2.import(&origin, if kind == ProtocolKind::H2 { Proto::H2 } else { Proto::H1 }, left);
            }
            let weak = profile.downgrade();
            h2.on_verdict(Box::new(move |origin, proto| {
                if let Some(p) = weak.upgrade() {
                    p.protocol_note(origin, if proto == Proto::H2 { ProtocolKind::H2 } else { ProtocolKind::H1 });
                }
            }));
        }
        let reaper = Reaper::start(&net, config.idle_connection_timeout);
        Client { _reaper: Arc::new(reaper), agent, config, cache, profile, net, gate, spaces, swr_running: Arc::default(), preconnected: Arc::default(), watching: Default::default(), ws_runtime: crate::ws::WsRuntimeCell::new() }
    }

    /// The identity sent to servers and exposed to scripts.
    pub fn user_agent(&self) -> &str {
        &self.config.user_agent
    }

    /// The languages that requests name, at most two of [`ClientConfig::languages`]. What a page
    /// can ask for is to be the same.
    pub fn languages(&self) -> &[String] {
        &self.config.languages
    }

    /// The profile this client uses (a private in-memory one unless
    /// [`ClientConfig::profile`] was set).
    pub fn profile(&self) -> &Profile {
        &self.profile
    }

    /// Removes data of one site or everything, from both the in-memory response cache and the
    /// profile ([`Profile::clear`]). Fails with [`ProfileError::ReadOnly`] if another process
    /// holds the profile (the memory cache is cleared anyway).
    pub fn clear_data(&self, what: ClearWhat, site: Option<&str>) -> Result<(), ProfileError> {
        if matches!(what, ClearWhat::Cache | ClearWhat::All) {
            match site {
                Some(s) => self.cache().clear_site(s),
                None => self.cache().clear(),
            }
        }
        self.profile.clear(what, site)
    }

    /// Bytes currently held by the response cache.
    pub fn memory_usage(&self) -> usize {
        self.cache().used()
    }

    /// Drop every cached response.
    pub fn clear_cache(&self) {
        self.cache().clear();
    }

    /// Counters of the connection layer: DNS lookups and cache hits, connections opened,
    /// TLS handshakes and resumptions, time per phase, bytes on the wire.
    pub fn stats(&self) -> NetStats {
        self.net.counters.snapshot()
    }

    /// Start opening a connection to the origin of `url` (DNS, TCP and, for `https`, TLS)
    /// on a background thread and park it for the next request to that origin. Returns
    /// at once. Meant for hosts the shell finds while parsing, before it needs them.
    /// Ignored for other schemes and invalid URLs.
    pub fn preconnect(&self, url: &str) {
        self.preconnect_many(url, 1);
    }

    /// Like [`preconnect`](Self::preconnect), but only to an address that `addresses`
    /// allows. For connections that a page asks for: its host names can lead anywhere.
    pub fn preconnect_within(&self, url: &str, addresses: AddressPolicy) {
        self.warm(url, 1, None, addresses);
    }

    /// Whether speculative link requests are enabled for this client.
    pub fn allows_hints(&self) -> bool {
        self.config.max_preconnect_origins != 0
    }

    /// Preconnects for a page: like [`preconnect_within`](Self::preconnect_within), with a budget.
    /// `partition` is the page's [`Request::cache_partition`] (`None`: one shared budget); one page
    /// may have at most [`ClientConfig::max_preconnect_origins`] distinct origins preconnected
    /// within 30 s, so that a page (`<link rel=preconnect>` hints, a hostile one included) cannot
    /// make the browser open connections to arbitrary numbers of hosts. Asking again for an origin
    /// already in the budget is free. Over the budget the call does nothing and is counted in
    /// [`NetStats::preconnects_refused`]. The connection limits apply as for `preconnect`; the
    /// connections themselves are not partitioned (see the crate documentation). Returns whether
    /// the origin was accepted.
    pub fn preconnect_for(&self, url: &str, partition: Option<&str>, addresses: AddressPolicy) -> bool {
        self.preconnect_many_for(url, 1, partition, addresses)
    }

    /// [`preconnect_for`](Self::preconnect_for) that keeps up to `connections` connections warm,
    /// as [`preconnect_many`](Self::preconnect_many) does. Zero requests DNS only. The budget counts origins, and the
    /// connections to one origin are limited by [`ClientConfig::max_connections_per_host`].
    pub fn preconnect_many_for(&self, url: &str, connections: usize, partition: Option<&str>, addresses: AddressPolicy) -> bool {
        let Ok(u) = Url::parse(url) else { return false };
        let u = self.profile.hsts_upgrade(&u).unwrap_or(u);
        if !matches!(u.scheme(), "http" | "https") || u.host().is_none() {
            return false;
        }
        let origin = u.origin().ascii_serialization();
        let now = Instant::now();
        {
            let mut all = self.preconnected.lock().unwrap_or_else(|e| e.into_inner());
            if all.len() >= 64 && !all.contains_key(partition.unwrap_or("")) {
                all.retain(|_, v| v.iter().any(|(_, at)| now.duration_since(*at) < PRECONNECT_WINDOW));
                if all.len() >= 64 {
                    all.clear();
                }
            }
            let list = all.entry(partition.unwrap_or("").to_string()).or_default();
            list.retain(|(_, at)| now.duration_since(*at) < PRECONNECT_WINDOW);
            if let Some(e) = list.iter_mut().find(|(o, _)| *o == origin) {
                e.1 = now;
            } else if list.len() >= self.config.max_preconnect_origins {
                add(&self.net.counters.preconnects_refused, 1);
                return false;
            } else {
                list.push((origin, now));
            }
        }
        if connections == 0 {
            if let Ok(uri) = u.origin().ascii_serialization().parse() {
                self.net.prefetch_dns(uri);
            }
        } else {
            self.warm(url, connections, partition, addresses);
        }
        true
    }

    /// Like [`preconnect`](Self::preconnect), but keep up to `connections` (at most
    /// [`ClientConfig::max_connections_per_host`]) connections warm, for a burst of
    /// parallel sub-resource requests to the same origin.
    pub fn preconnect_many(&self, url: &str, connections: usize) {
        self.warm(url, connections, None, AddressPolicy::Any);
    }

    /// Where the origin offers HTTP/3 according to what pages of this site have learned.
    #[cfg(feature = "http3")]
    fn h3_route(&self, uri: Option<&ureq::http::Uri>, partition: Option<&str>) -> Option<H3Route<'_>> {
        let (h3, rt) = (self.net.h3.as_ref()?, self.net.h2.as_ref()?);
        let uri = uri?;
        if !matches!(self.net.route(uri), Ok(None)) {
            return None;
        }
        let target = self.net.https_target(uri)?;
        let port = self.profile.alt_port(partition, &target.key)?;
        Some(H3Route { h3, h2: rt, rt: rt.runtime()?, target, port })
    }

    #[cfg_attr(not(feature = "http3"), allow(unused_variables))]
    fn warm(&self, url: &str, connections: usize, partition: Option<&str>, addresses: AddressPolicy) {
        let Ok(u) = Url::parse(url) else { return };
        let u = self.profile.hsts_upgrade(&u).unwrap_or(u);
        if !matches!(u.scheme(), "http" | "https") || u.host().is_none() {
            return;
        }
        let mut origin = u.clone();
        origin.set_path("/");
        origin.set_query(None);
        origin.set_fragment(None);
        let Ok(uri) = origin.as_str().parse::<ureq::http::Uri>() else { return };
        #[cfg(feature = "http3")]
        if let Some(r) = self.h3_route(Some(&uri), partition) {
            if !r.h2.live(&r.target.key) && r.h3.connect(r.rt, &r.target, r.port, addresses) {
                return;
            }
        }
        self.net.preconnect(uri, connections.clamp(1, self.config.max_connections_per_host.max(1)), addresses);
    }

    /// Closes idle connections to give memory back. Call it from the memory pressure handler
    /// (`lean_mem::PressureController`): at [`MemoryPressure::Moderate`] connections that have been
    /// idle for 2 s or more go (HTTP/1.1 sockets with their buffers, HTTP/2 connections without
    /// streams), at [`MemoryPressure::Critical`] all idle ones, and the DNS cache is emptied.
    /// Connections that carry a request are never touched. Returns how many were closed.
    pub fn trim_idle(&self, pressure: MemoryPressure) -> usize {
        match pressure {
            MemoryPressure::None => 0,
            MemoryPressure::Moderate => self.net.trim_idle(Duration::from_secs(2)),
            MemoryPressure::Critical => {
                self.net.resolver.clear();
                self.net.trim_idle(Duration::ZERO)
            }
        }
    }

    /// Idle connections held right now (diagnostics).
    pub fn idle_connections(&self) -> usize {
        self.net.idle_connections()
    }

    /// Connections open right now: in use, idle and being opened, HTTP/1.1 and HTTP/2.
    pub fn live_connections(&self) -> usize {
        self.net.limits.live()
    }

    /// Number of preconnected connections currently parked (diagnostics).
    pub fn parked_connections(&self) -> usize {
        self.net.parked()
    }

    /// A second handle on the same pools, caches and profile, for background work.
    fn shadow(&self) -> Client {
        Client {
            _reaper: self._reaper.clone(),
            agent: self.agent.clone(),
            config: self.config.clone(),
            cache: self.cache.clone(),
            profile: self.profile.clone(),
            net: self.net.clone(),
            gate: self.gate.clone(),
            spaces: self.spaces.clone(),
            swr_running: self.swr_running.clone(),
            preconnected: self.preconnected.clone(),
            watching: self.watching.clone(),
            ws_runtime: crate::ws::WsRuntimeCell::new(),
        }
    }

    /// Refreshes `req` in the background (`stale-while-revalidate`): one revalidation per cache key
    /// at a time and at most [`MAX_SWR_THREADS`] together; otherwise the stale entry is simply
    /// served again and the next request tries.
    fn revalidate_in_background(&self, req: &Request, key: &str) {
        {
            let mut r = self.swr_running.lock().unwrap_or_else(|e| e.into_inner());
            if r.len() >= MAX_SWR_THREADS || !r.insert(key.to_string()) {
                return;
            }
        }
        let (shadow, mut bg, key) = (self.shadow(), req.clone(), key.to_string());
        bg.cache_mode = CacheMode::NoCache;
        bg.cancel = None;
        bg.early_hints = None;
        bg.timeout = Some(bg.timeout.unwrap_or(Duration::from_secs(30)).min(Duration::from_secs(30)));
        let started = std::thread::Builder::new().name("lean-net-swr".into()).stack_size(256 * 1024).spawn({
            let key = key.clone();
            move || {
                let _ = shadow.fetch(&bg);
                shadow.swr_running.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
            }
        });
        if started.is_err() {
            self.swr_running.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
        }
    }

    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Fetch a resource.
    pub fn fetch(&self, req: &Request) -> Result<Response, NetError> {
        self.fetch_detailed(req).map(|f| f.response)
    }

    /// Fetch a resource and report how it was obtained: bytes on the wire versus decoded
    /// bytes, and whether the cache answered.
    pub fn fetch_detailed(&self, req: &Request) -> Result<Fetched, NetError> {
        let body = std::cell::RefCell::new(Vec::new());
        let mut fetched = self.fetch_into(req, &mut Sink::new(
            &mut |_, _, size| {
                body.borrow_mut().reserve_exact(size.min(MAX_PRESIZE));
                true
            },
            &mut |d| {
                body.borrow_mut().extend_from_slice(d);
                true
            },
        ))?;
        fetched.response.body = body.into_inner();
        Ok(fetched)
    }

    /// [`fetch_detailed`](Self::fetch_detailed) with the body in one shared, read-only buffer of
    /// pages instead of a `Vec` copied out of the cache. The buffer is the one the decoder wrote
    /// into and, when the response is cacheable, the one the memory cache keeps and the disk
    /// cache was told to write; a cache hit hands the cached buffer over (a reference count, no
    /// copy), and a body read from the disk cache is the buffer the file was read into. Nothing
    /// in `lean_net` copies the body between the socket and this call except decoding it.
    ///
    /// `fetched.response.body` is empty; the body is [`SharedFetched::body`]. Everything else
    /// (limits, redirects, timeouts, cookies, caching, errors) is as for `fetch_detailed`. The
    /// space a body takes while it arrives is sized from `Content-Length` when the body is not
    /// compressed (bounded by the size limit, and the pages are only used as they are written, so
    /// a server that lies costs nothing); compressed bodies grow in pages without copying.
    pub fn fetch_shared(&self, req: &Request) -> Result<SharedFetched, NetError> {
        let mut head = |_: &Response, _: Option<AddressSpace>, _: usize| true;
        let mut data = |_: &[u8]| true;
        let mut sink = Sink::new(&mut head, &mut data);
        sink.keep = true;
        let fetched = self.fetch_into(req, &mut sink)?;
        let body = sink.body.take().map_or_else(SharedBody::new, SharedBody::from_arc);
        Ok(SharedFetched { fetched, body })
    }

    /// [`fetch_many`](Self::fetch_many) with shared bodies ([`fetch_shared`](Self::fetch_shared)).
    pub fn fetch_many_shared(&self, requests: &[Request], max_parallel: usize) -> Vec<Result<SharedFetched, NetError>> {
        let mut out: Vec<Option<Result<SharedFetched, NetError>>> = (0..requests.len()).map(|_| None).collect();
        self.run_many(requests, max_parallel, |r| self.fetch_shared(r), |i, r| out[i] = Some(r));
        out.into_iter()
            .map(|r| r.unwrap_or_else(|| Err(NetError::Protocol("fetch worker failed".into()))))
            .collect()
    }

    /// Fetch a resource and hand its decoded body over while it arrives.
    ///
    /// `on_head` is called once, with the final response (redirects are followed as `req` says)
    /// without its body, and with where it came from ([`Fetched::address_space`]); its cookies are
    /// in the jar by then. `on_data` follows with every piece of the body. Both run on the calling
    /// thread. The result is that of [`fetch_detailed`](Self::fetch_detailed), except that
    /// `response.body` stays empty: only the cache may keep a copy.
    ///
    /// If either callback returns `false`, the request ends with [`NetError::Cancelled`]: the
    /// transfer stops, the connection and its place in the limits are free again, and nothing is
    /// cached. Other errors can also come after `on_data` was called: the body was cut off, took
    /// too long, or is larger than allowed.
    ///
    /// A response without a `Content-Type` is announced after its first 512 bytes, which its
    /// type is taken from. The connection waits while a callback runs, and that time counts
    /// towards the timeout of the request.
    pub fn fetch_streaming(
        &self,
        req: &Request,
        mut on_head: impl FnMut(&Response, Option<AddressSpace>) -> bool,
        mut on_data: impl FnMut(&[u8]) -> bool,
    ) -> Result<Fetched, NetError> {
        self.fetch_into(req, &mut Sink::new(&mut |r, space, _| on_head(r, space), &mut on_data))
    }

    /// [`fetch_streaming`](Self::fetch_streaming) that also tells `on_head` how long the body will
    /// be, if the server said so and it is not compressed (for a progress display).
    pub fn fetch_streaming_sized(
        &self,
        req: &Request,
        mut on_head: impl FnMut(&Response, Option<AddressSpace>, Option<u64>) -> bool,
        mut on_data: impl FnMut(&[u8]) -> bool,
    ) -> Result<Fetched, NetError> {
        self.fetch_into(req, &mut Sink::new(&mut |r, space, n| on_head(r, space, (n > 0).then_some(n as u64)), &mut on_data))
    }

    pub(crate) fn stream_download(
        &self,
        req: &Request,
        mut on_head: impl FnMut(&Response, Option<u64>) -> bool,
        mut on_data: impl FnMut(&[u8]) -> bool,
    ) -> Result<Fetched, NetError> {
        let mut head = |r: &Response, _: Option<AddressSpace>, n: usize| on_head(r, (n > 0).then_some(n as u64));
        let mut sink = Sink::new(&mut head, &mut on_data);
        sink.download = true;
        self.fetch_into(req, &mut sink)
    }

    pub(crate) fn read_timeout(&self) -> Option<Duration> {
        self.config.read_timeout
    }

    fn fetch_into(&self, req: &Request, sink: &mut Sink<'_>) -> Result<Fetched, NetError> {
        if req.cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
            return Err(NetError::Cancelled);
        }
        let _scope = crate::ctl::Scope::enter(req.cancel.as_ref(), req.early_hints.as_ref());
        let r = self.fetch_scoped(req, sink);
        self.watching.note(req, &r);
        // A read that was cut by `cancel()` fails in whatever way its transport reports it.
        match r {
            Err(_) if req.cancel.as_ref().is_some_and(|c| c.is_cancelled()) => Err(NetError::Cancelled),
            r => r,
        }
    }

    /// See [`OwnReach`]. The answer holds for this one request.
    pub fn reaches(&self, origin: &str, url: &str) -> bool {
        self.config.own_reach.as_ref().is_some_and(|r| (r.0)(origin, url))
    }

    /// See [`OwnLends`].
    pub fn lends(&self, origin: &str, url: &str) -> bool {
        self.config.own_lends.as_ref().is_some_and(|l| (l.0)(origin, url))
    }

    /// See [`OwnWorlds`].
    pub fn world_of(&self, url: &str, inline: bool) -> Option<(bool, String)> {
        self.config.own_worlds.as_ref().and_then(|w| (w.0)(url, inline))
    }

    fn fetch_scoped(&self, req: &Request, sink: &mut Sink<'_>) -> Result<Fetched, NetError> {
        let url = Url::parse(&req.url)
            .map_err(|e| NetError::InvalidUrl(format!("{}: {e}", req.url)))?;
        let limit = req.max_response_bytes.unwrap_or(self.config.default_max_response_bytes);
        let mut timer = Timer::new();
        let own = if matches!(url.scheme(), "http" | "https") {
            match self.config.own_hosts.as_ref().and_then(|o| (o.0)(url.as_str())) {
                Some(answer) => Some(answer),
                None => return self.fetch_http(req, url, limit, sink, &mut timer),
            }
        } else {
            None
        };
        let local = |(response, size): (Response, usize)| Fetched {
            decoded_bytes: size as u64,
            response,
            wire_bytes: 0,
            cache: CacheOutcome::Network,
            protocol: NetProtocol::None,
            address_space: None,
            timing: timer.finish((0, size as u64, size as u64)),
        };
        if let Some(answer) = own {
            let status = if answer.is_some() { 200 } else { 404 };
            let (kind, mut body, policy) = answer.unwrap_or_else(|| ("text/plain".into(), Vec::new(), None));
            if req.method == "HEAD" { body.clear(); }
            if body.len() > limit {
                return Err(NetError::TooLarge { limit });
            }
            let (mime, charset) = kind.split_once("; charset=").map_or((kind.as_str(), None), |(m, c)| (m, Some(c.to_owned())));
            let header = |name: &str, value: &str| (name.to_owned(), value.to_owned());
            let r = Response {
                status,
                headers: vec![
                    header("content-type", &kind),
                    header("content-security-policy", policy.as_deref().unwrap_or(OWN_POLICY)),
                    header("cross-origin-resource-policy", "same-origin"),
                    header("x-content-type-options", "nosniff"),
                    header("cache-control", "no-store"),
                ],
                body: Vec::new(),
                final_url: url.to_string(),
                mime: mime.to_owned(),
                charset,
            };
            sink.whole(&r, None, &body)?;
            return Ok(local((r, body.len())));
        }
        match url.scheme() {
            "data" => {
                let mut r = self.fetch_data(&url, limit)?;
                let body = std::mem::take(&mut r.body);
                sink.whole(&r, None, &body)?;
                Ok(local((r, body.len())))
            }
            "about" => {
                if url.path() == "blank" {
                    let r = Response {
                        status: 200,
                        headers: vec![("content-type".into(), "text/html;charset=utf-8".into())],
                        body: Vec::new(),
                        final_url: "about:blank".into(),
                        mime: "text/html".into(),
                        charset: Some("utf-8".into()),
                    };
                    sink.whole(&r, None, &[])?;
                    Ok(local((r, 0)))
                } else {
                    Err(NetError::UnsupportedScheme(format!("about:{}", url.path())))
                }
            }
            "file" => self.fetch_file(&url, limit, sink).map(local),
            other => Err(NetError::UnsupportedScheme(other.to_string())),
        }
    }

    /// Fetch many resources, up to `max_parallel` at a time, and return the results in
    /// the order of `requests`. Requests start in the order given (earlier ones have
    /// priority) except that no origin gets more than
    /// [`ClientConfig::max_connections_per_host`] requests at once; a request blocked by
    /// that limit does not hold back later requests to other origins. All requests share
    /// this client's connection pool, DNS cache and response cache.
    pub fn fetch_many(&self, requests: &[Request], max_parallel: usize) -> Vec<Result<Response, NetError>> {
        let mut out: Vec<Option<Result<Response, NetError>>> = (0..requests.len()).map(|_| None).collect();
        self.fetch_many_streaming(requests, max_parallel, |i, r| out[i] = Some(r));
        out.into_iter()
            .map(|r| r.unwrap_or_else(|| Err(NetError::Protocol("fetch worker failed".into()))))
            .collect()
    }

    /// Like [`fetch_many`](Self::fetch_many), but calls `on_done(index, result)` on the
    /// calling thread as each request finishes, so the caller can start parsing early.
    pub fn fetch_many_streaming<F>(&self, requests: &[Request], max_parallel: usize, on_done: F)
    where
        F: FnMut(usize, Result<Response, NetError>),
    {
        self.run_many(requests, max_parallel, |r| self.fetch(r), on_done);
    }

    /// The scheduler of the `fetch_many` family: `fetch` runs on worker threads, `on_done` on the caller's.
    fn run_many<T: Send>(
        &self,
        requests: &[Request],
        max_parallel: usize,
        fetch: impl Fn(&Request) -> Result<T, NetError> + Sync,
        mut on_done: impl FnMut(usize, Result<T, NetError>),
    ) {
        let n = requests.len();
        if n == 0 {
            return;
        }
        struct Sched {
            pending: Vec<usize>,
            inflight: HashMap<String, usize>,
        }
        let keys: Vec<String> = requests
            .iter()
            .map(|r| {
                Url::parse(&r.url)
                    .ok()
                    .filter(|u| matches!(u.scheme(), "http" | "https"))
                    .and_then(|u| u.as_str().parse::<ureq::http::Uri>().ok())
                    .map(|u| origin_key(&u))
                    .unwrap_or_default()
            })
            .collect();
        let limit = self.config.max_connections_per_host.max(1);
        let sched = Mutex::new(Sched { pending: (0..n).collect(), inflight: HashMap::new() });
        let wake = Condvar::new();
        let (tx, rx) = mpsc::channel::<(usize, Result<T, NetError>)>();
        let workers = max_parallel.clamp(1, 64).min(n);
        // Alone it never waits, as then nothing else is under way.
        let work = |tx: mpsc::Sender<(usize, Result<T, NetError>)>| loop {
            // Take the first pending request whose origin has a free slot.
            let idx = {
                let mut s = sched.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if s.pending.is_empty() {
                        return;
                    }
                    let pick = s.pending.iter().position(|&i| {
                        keys[i].is_empty() || self.net.is_h2_origin(&keys[i]) || s.inflight.get(&keys[i]).copied().unwrap_or(0) < limit
                    });
                    if let Some(p) = pick {
                        let i = s.pending.remove(p);
                        if !keys[i].is_empty() {
                            *s.inflight.entry(keys[i].clone()).or_insert(0) += 1;
                        }
                        break i;
                    }
                    s = wake.wait(s).unwrap_or_else(|e| e.into_inner());
                }
            };
            let result = fetch(&requests[idx]);
            {
                let mut s = sched.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(c) = s.inflight.get_mut(&keys[idx]) {
                    *c -= 1;
                    if *c == 0 {
                        s.inflight.remove(&keys[idx]);
                    }
                }
            }
            wake.notify_all();
            if tx.send((idx, result)).is_err() {
                return;
            }
        };
        std::thread::scope(|scope| {
            let mut started = false;
            for _ in 0..workers {
                let (tx, work) = (tx.clone(), &work);
                let thread = std::thread::Builder::new().name("lean-net-many".into());
                started |= thread.spawn_scoped(scope, move || work(tx)).is_ok();
            }
            if started {
                drop(tx);
            } else {
                // There is no thread to be had, so this one does it.
                work(tx);
            }
            for (i, r) in rx {
                on_done(i, r);
            }
        });
    }

    fn fetch_data(&self, url: &Url, limit: usize) -> Result<Response, NetError> {
        match crate::data::decode_data_url(url.as_str(), limit) {
            Ok(Some(d)) => Ok(Response {
                status: 200,
                headers: vec![(
                    "content-type".into(),
                    match &d.charset {
                        Some(c) => format!("{};charset={c}", d.mime),
                        None => d.mime.clone(),
                    },
                )],
                body: d.body,
                final_url: url.to_string(),
                mime: d.mime,
                charset: d.charset,
            }),
            Ok(None) => Err(NetError::InvalidUrl("malformed data: URL".into())),
            Err(limit) => Err(NetError::TooLarge { limit }),
        }
    }

    fn fetch_file(&self, url: &Url, limit: usize, sink: &mut Sink<'_>) -> Result<(Response, usize), NetError> {
        if !self.config.allow_file {
            return Err(NetError::UnsupportedScheme("file (disabled)".into()));
        }
        let path = url
            .to_file_path()
            .map_err(|_| NetError::InvalidUrl(format!("not a local file path: {url}")))?;
        let mut f = std::fs::File::open(&path).map_err(|e| NetError::Io(format!("{}: {e}", path.display())))?;
        let meta = f.metadata().map_err(|e| NetError::Io(e.to_string()))?;
        if meta.is_dir() {
            return Err(NetError::Io(format!("{} is a directory", path.display())));
        }
        if meta.len() > limit as u64 {
            return Err(NetError::TooLarge { limit });
        }
        let mut head = None;
        let mut begin = |first: &[u8], sink: &mut Sink<'_>| {
            let (mime, charset) = resolve_mime(None, first, url.path());
            let r = head.insert(Response { status: 200, headers: Vec::new(), body: Vec::new(), final_url: url.to_string(), mime, charset });
            if sink.keep {
                sink.scratch.reserve(meta.len() as usize);
            }
            go_on((sink.head)(r, None, meta.len() as usize))
        };
        let mut begun = false;
        let size = read_chunks(&mut f, limit, None, SNIFF, &mut |d| {
            if !std::mem::replace(&mut begun, true) {
                begin(d, sink)?;
            }
            sink.piece(d)
        })
        .map_err(|e| if let NetError::Protocol(m) = e { NetError::Io(m) } else { e })?;
        if !begun {
            begin(&[], sink)?;
        }
        sink.seal();
        head.map(|r| (r, size)).ok_or_else(|| NetError::Io("no response".into()))
    }

    /// Answers from a stored response.
    fn serve_cached(&self, sink: &mut Sink<'_>, mut r: Stored, start: &Url, space: Option<AddressSpace>, timer: &Timer) -> Result<Fetched, NetError> {
        r.head.final_url = with_fragment_of(&r.head.final_url, start);
        add(&self.net.counters.cache_hits, 1);
        sink.whole_shared(&r.head, space, &r.body)?;
        let size = r.body.len() as u64;
        Ok(Fetched { decoded_bytes: size, response: r.head, wire_bytes: 0, cache: CacheOutcome::Hit, protocol: NetProtocol::None, address_space: space, timing: timer.finish((0, size, size)) })
    }

    /// Value of request header `name` as this client would send it (for `Vary` matching).
    fn request_value(&self, name: &str, req: &Request, url: &Url) -> Option<String> {
        if let Some((_, v)) = req.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)) {
            return Some(v.clone());
        }
        match name {
            "accept" => Some(self.config.accept.clone()),
            "accept-encoding" => Some(ACCEPT_ENCODING.to_string()),
            "accept-language" => crate::languages::header(&self.config.languages),
            "user-agent" => Some(self.config.user_agent.clone()),
            "sec-ch-ua" | "sec-ch-ua-mobile" | "sec-ch-ua-platform" => {
                let hints = self.client_hints(&req.headers, &req.method, url)?;
                hints.into_iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v)
            }
            "cookie" => self.cookies(req, url, &req.method),
            "referer" => req.referrer.as_deref().and_then(|r| referrer_header(r, url)),
            _ => None,
        }
    }

    /// The client hints that go with the `User-Agent` of a request, be it that of this client or
    /// one among `headers`. Only what nobody on the way can read or change gets them, and no
    /// preflight does.
    fn client_hints(&self, headers: &[(String, String)], method: &str, url: &Url) -> Option<[(&'static str, String); 3]> {
        let of = |name: &str| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str());
        let safe = url.scheme() == "https" || is_this_machine(url);
        let preflight = method == "OPTIONS" && of("access-control-request-method").is_some();
        if !safe || preflight {
            return None;
        }
        crate::agent::client_hints(of("user-agent").unwrap_or(&self.config.user_agent))
    }

    fn cookies(&self, req: &Request, url: &Url, method: &str) -> Option<String> {
        let mut view = cookie_view(req);
        // RFC6265bis: only retrieval depends on the safety of this hop's
        // method. The response still belongs to a top-level navigation.
        if view.mode == RequestCookies::Send(CookieContext::CrossSiteNavigation)
            && !matches!(method, "GET" | "HEAD" | "OPTIONS" | "TRACE")
        {
            view.mode = RequestCookies::Send(CookieContext::CrossSiteSubresource);
        }
        view.get(&self.config.cookie_jar, url)
    }

    /// What `Authorization` has to say for a server that has refused a request without it, if
    /// somebody here knows that. Waits for the answer, but not until it is too late to use it.
    #[allow(clippy::too_many_arguments)]
    fn login_for(&self, req: &Request, url: &Url, method: &str, body: HopBody<'_>, head: &Response, refused: u32, deadline: Option<Instant>) -> Option<String> {
        let (request, asked) = (req.login.as_ref()?, self.config.own_logins.as_ref()?);
        // Not what a proxy wants (407), and nothing for a request that has its own, or that is to
        // go without all that says who the user is. What was streamed cannot be sent again.
        let own = refused == 0 && req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization"));
        if head.status != 401 || own || refused >= login::MAX_TRIES || req.cookies == RequestCookies::Omit || matches!(body, HopBody::Stream(_)) {
            return None;
        }
        let realm = login::basic_realm(head)?;
        let left = deadline.map_or(login::MAX_WAIT, |d| d.saturating_duration_since(Instant::now()).saturating_sub(Duration::from_secs(1)));
        let mut at = url.clone();
        at.set_fragment(None);
        let (_, _) = (at.set_username(""), at.set_password(None));
        let challenge = Challenge { request: request.clone(), url: at.into(), method: method.to_owned(), realm, refused };
        let came = (asked.0)(&challenge, left.min(login::MAX_WAIT), &crate::ctl::cancelled)?;
        login::authorization(&came)
    }

    fn fetch_http(&self, req: &Request, start: Url, limit: usize, sink: &mut Sink<'_>, timer: &mut Timer) -> Result<Fetched, NetError> {
        // HSTS: a known host is never contacted over plain http (also the cache key is the https one).
        let upgraded = self.profile.hsts_upgrade(&start);
        let mut narrowed = None;
        if upgraded.is_some() && req.redirects == RedirectMode::Manual && req.cookies == RequestCookies::Send(CookieContext::SameSite) {
            // Judged as a request to the insecure origin, which is another site.
            narrowed = Some(Request { cookies: RequestCookies::Send(CookieContext::CrossSiteSubresource), ..req.clone() });
        }
        let req = narrowed.as_ref().unwrap_or(req);
        let start = upgraded.unwrap_or(start);
        let method = req.method.to_ascii_uppercase();
        let cacheable_req = method == "GET"
            && req.body.is_empty()
            && req.body_stream.is_none()
            && !req.headers.iter().any(|(k, _)| {
                ["authorization", "range", "cookie", "if-none-match", "if-modified-since", "if-match", "if-unmodified-since", "if-range"]
                    .iter()
                    .any(|n| k.eq_ignore_ascii_case(n))
            });
        let plain_url = {
            let mut u = start.clone();
            u.set_fragment(None);
            u.to_string()
        };
        // No URL contains a space, so partitions cannot collide with each other.
        let cache_key = match &req.cache_partition {
            Some(p) => format!("{p} {plain_url}"),
            None => plain_url.clone(),
        };
        let mode = req.cache_mode;
        let mut stale: Option<Validators> = None;
        if cacheable_req && mode.reads() {
            let cur = |n: &str| self.request_value(n, req, &start);
            let mut cache = self.cache();
            let mut space = cache.space(&cache_key);
            // A response from an address this request may not contact is not there for it.
            let usable = space.map_or(req.addresses == AddressPolicy::Any, |s| req.addresses.allows(s));
            let mut found = if usable { cache.lookup(&cache_key, &cur, Instant::now()) } else { Lookup::Miss };
            drop(cache);
            // Second tier: the profile's disk cache. No lock is held while it reads.
            if matches!(found, Lookup::Miss) && req.disk_cache {
                if let Some(d) = self.profile.disk_lookup(req.cache_partition.as_deref(), &plain_url, &cur) {
                    let allowed = d.space.map_or(req.addresses == AddressPolicy::Any, |s| req.addresses.allows(s));
                    let validators = Validators::from_headers(&d.response.head.headers);
                    if allowed && (!d.fresh_for.is_zero() || !validators.is_empty()) {
                        space = d.space;
                        if self.config.cache_budget_bytes > 0 {
                            let mut cache = self.cache();
                            cache.insert(&cache_key, d.response.clone(), Policy { fresh_for: d.fresh_for, swr: Duration::ZERO }, d.vary.clone(), Instant::now());
                            cache.set_space(&cache_key, d.space);
                        }
                        found = if d.fresh_for.is_zero() { Lookup::Stale { response: d.response, validators, swr_ok: false } } else { Lookup::Fresh(d.response) };
                    }
                }
            }
            // `no-cache` asks the server even about a fresh entry, unless it is immutable.
            if mode == CacheMode::NoCache {
                let again = match &found {
                    Lookup::Fresh(r) if !crate::cache::is_immutable(&r.head.headers) => {
                        let validators = Validators::from_headers(&r.head.headers);
                        Some(if validators.is_empty() { Lookup::Miss } else { Lookup::Stale { response: r.clone(), validators, swr_ok: false } })
                    }
                    _ => None,
                };
                if let Some(a) = again {
                    found = a;
                }
            }
            let serve_stale = matches!(mode, CacheMode::ForceCache | CacheMode::OnlyIfCached);
            match found {
                Lookup::Fresh(r) if r.body.len() <= limit => return self.serve_cached(sink, r, &start, space, timer),
                Lookup::Stale { response, .. } if serve_stale && response.body.len() <= limit => return self.serve_cached(sink, response, &start, space, timer),
                // Only an entry stored for exactly this URL can be revalidated here: validators
                // belong to the final URL of a redirect chain, not to its first hop.
                // Within `stale-while-revalidate`: answer now from memory, refresh behind the scenes.
                Lookup::Stale { response, swr_ok: true, .. } if mode == CacheMode::Default && response.head.final_url == plain_url && response.body.len() <= limit => {
                    self.revalidate_in_background(req, &cache_key);
                    return self.serve_cached(sink, response, &start, space, timer);
                }
                Lookup::Stale { response, validators, .. } if response.head.final_url == plain_url => stale = Some(validators),
                _ => {}
            }
        }
        if mode == CacheMode::OnlyIfCached {
            return Err(NetError::NotCached);
        }

        let timeout = req.timeout.or(self.config.default_timeout);
        let deadline = timeout.map(|t| Instant::now() + t);

        let mut url = start.clone();
        let mut method = method;
        let mut body = match &req.body_stream {
            Some(u) => HopBody::Stream(u),
            None => HopBody::Bytes(&req.body),
        };
        let mut headers: Vec<(String, String)> = req.headers.clone();
        let mut redirects = 0usize;
        // A URL that comes up a third time in a chain is a loop; the plain count (20) would take 20
        // round trips to say so.
        let mut visited: HashMap<String, u8> = HashMap::new();
        let mut wire_bytes = 0u64;
        let mut protocol;
        // How often a name and a password were sent.
        let mut logins = 0;

        loop {
            let hop_timeout = match deadline {
                Some(d) => {
                    let now = Instant::now();
                    if now >= d {
                        return Err(NetError::Timeout);
                    }
                    Some(d - now)
                }
                None => None,
            };
            let mut hop_headers = headers.clone();
            let conditional = redirects == 0 && stale.is_some();
            if let (true, Some(v)) = (conditional, &stale) {
                hop_headers.extend(v.request_headers());
            }
            let mut hop = self.open_hop(req, &url, &method, &hop_headers, body, hop_timeout, deadline, limit)?;
            wire_bytes += hop.wire_bytes;
            protocol = hop.protocol;
            timer.hop(hop.marks);
            cookie_view(req).store(&self.config.cookie_jar, &url, &hop.set_cookies);
            // HSTS is recorded (and deleted) by first-party responses only: a response whose host
            // is not the site of the request's partition (a third party embedded in a page) may not
            // plant state that another site can later read back by watching which `http://` hosts
            // get upgraded (the HSTS super-cookie). The state itself is global: upgrading is a
            // security feature that must also apply to the user's later top-level visits.
            if url.scheme() == "https" && first_party(req.cache_partition.as_deref(), &url) {
                if let Some(v) = hop.head.header("strict-transport-security") {
                    self.profile.hsts_note(&url, v);
                }
            }
            #[cfg(feature = "http3")]
            if let (Some(v), true, "https") = (hop.head.header("alt-svc"), self.net.h3.is_some(), url.scheme()) {
                if let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) {
                    let origin = format!("https://{host}:{port}");
                    self.profile.alt_note(req.cache_partition.as_deref(), &origin, crate::altsvc::h3_alternative(v, host, port));
                }
            }
            let status = hop.head.status;
            if let (true, 304, Some(asked)) = (conditional, status, &stale) {
                let merged = self.cache().refresh(&cache_key, &hop.head.headers, SystemTime::now(), Instant::now());
                let merged = match merged {
                    Some(m) => {
                        if req.disk_cache {
                            self.profile.disk_refresh_async(req.cache_partition.as_deref(), &plain_url, asked, &hop.head.headers);
                        }
                        Some(m)
                    }
                    None if req.disk_cache => self.profile.disk_refresh_now(req.cache_partition.as_deref(), &plain_url, asked, &hop.head.headers),
                    None => None,
                };
                if let Some(mut r) = merged {
                    if r.body.len() > limit {
                        return Err(NetError::TooLarge { limit });
                    }
                    r.head.final_url = with_fragment_of(&r.head.final_url, &start);
                    add(&self.net.counters.cache_revalidated, 1);
                    let (space, head_bytes, size) = (hop.space, hop.wire_bytes, r.body.len() as u64);
                    drop(hop);
                    sink.whole_shared(&r.head, space, &r.body)?;
                    let timing = timer.finish((head_bytes, size, size));
                    return Ok(Fetched { decoded_bytes: size, response: r.head, wire_bytes, cache: CacheOutcome::Revalidated, protocol, address_space: space, timing });
                }
                // The entry vanished meanwhile (evicted): fetch again without validators.
                stale = None;
                continue;
            }
            if matches!(status, 301 | 302 | 303 | 307 | 308) && req.redirects == RedirectMode::Follow {
                if let Some(loc) = hop.head.header("location").map(str::to_owned) {
                    redirects += 1;
                    if redirects > MAX_REDIRECTS {
                        return Err(NetError::TooManyRedirects);
                    }
                    let next = url
                        .join(&loc)
                        .map_err(|e| NetError::InvalidUrl(format!("redirect target {loc:?}: {e}")))?;
                    if !matches!(next.scheme(), "http" | "https") {
                        return Err(NetError::UnsupportedScheme(next.scheme().to_string()));
                    }
                    // Method rewrite (Fetch standard, HTTP redirect fetch).
                    let to_get = (status == 303 && method != "GET" && method != "HEAD")
                        || (matches!(status, 301 | 302) && method == "POST");
                    if to_get {
                        method = "GET".into();
                        body = HopBody::Bytes(&[]);
                        headers.retain(|(k, _)| {
                            !(k.eq_ignore_ascii_case("content-type")
                                || k.eq_ignore_ascii_case("content-length")
                                || k.eq_ignore_ascii_case("content-encoding")
                                || k.eq_ignore_ascii_case("content-language")
                                || k.eq_ignore_ascii_case("content-location"))
                        });
                    }
                    if next.origin() != url.origin() {
                        headers.retain(|(k, _)| {
                            !(k.eq_ignore_ascii_case("authorization")
                                || k.eq_ignore_ascii_case("cookie")
                                || k.eq_ignore_ascii_case("proxy-authorization"))
                        });
                    }
                    url = self.profile.hsts_upgrade(&next).unwrap_or(next);
                    let seen = visited.entry(url.as_str().to_string()).or_insert(0);
                    *seen += 1;
                    if *seen > 2 {
                        return Err(NetError::TooManyRedirects);
                    }
                    timer.redirected();
                    continue;
                }
            }
            if let Some(value) = self.login_for(req, &url, &method, body, &hop.head, logins, deadline) {
                logins += 1;
                // It goes no further than to this origin, see above.
                headers.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
                headers.push(("Authorization".into(), value));
                stale = None;
                continue;
            }
            // Final response. What the caches may take is decided by its head.
            let allow_sc = self.config.cache_set_cookie_responses;
            let policy = if cacheable_req && logins == 0 && mode.stores() && status == 200 { policy_with(&hop.head.headers, SystemTime::now(), allow_sc) } else { None };
            let room = policy.map_or(0, |_| (if req.disk_cache { self.profile.disk_limit(hop.space) } else { 0 }).max(self.config.cache_budget_bytes / 2));
            // The body is kept for the cache (what fits `room`) and for the caller when it wants the
            // pages (`sink.keep`). It is sized from `Content-Length` (only for a body that is not
            // compressed), never beyond the size limit or `MAX_PRESIZE`: pages that are never written cost
            // nothing, and a body that turns out shorter gives its tail back at the end.
            let want = sink.keep;
            let keep_up_to = if want { limit } else { room };
            let sniff = hop.head.mime.is_empty();
            let first = if sniff && !sink.download { SNIFF } else { 0 };
            // A body whose size can be told is read straight into pages of that size (`read_pages`);
            // a small or unknowable one goes through a buffer into pages that grow.
            let mut pages = if hop.body.is_some() { pages_for(hop.announced, hop.wire_len, keep_up_to, first) } else { None };
            let mut kept = (pages.is_none() && keep_up_to > 0).then(|| PageVec::<u8>::with_capacity(hop.announced.min(keep_up_to).min(MAX_PRESIZE)));
            // A download can select its file from the status and validator
            // immediately. Sniff its returned MIME type alongside the writes.
            let mut begun = !sniff || sink.download;
            if begun {
                go_on((sink.head)(&hop.head, hop.space, hop.announced))?;
            }
            let (mut size, mut encoded) = (0, 0);
            let mut prefix = Vec::new();
            if let Some(mut body) = hop.body.take() {
                let counted = hop.counted.clone();
                let mut deliver = |d: &[u8]| {
                    if sink.download && sniff && prefix.len() < SNIFF {
                        prefix.extend_from_slice(&d[..d.len().min(SNIFF - prefix.len())]);
                    }
                    if !std::mem::replace(&mut begun, true) {
                        hop.sniffed(d, url.path());
                        go_on((sink.head)(&hop.head, hop.space, hop.announced))?;
                    }
                    match &mut kept {
                        Some(k) if d.len() <= keep_up_to - k.len() => k.extend_from_slice(d),
                        k => *k = None,
                    }
                    if want { Ok(()) } else { go_on((sink.data)(d)) }
                };
                let read = read_pages(&mut *body, limit, Some(&counted), first, &mut pages, keep_up_to, &mut deliver);
                encoded = counted.load(Ordering::Relaxed);
                wire_bytes += encoded;
                add(&self.net.counters.wire_bytes, encoded);
                size = read?;
                // A body that ends because `cancel()` shut the socket down looks complete when it
                // is close-delimited: never hand it on as a whole or put it in a cache.
                if crate::ctl::cancelled() {
                    return Err(NetError::Cancelled);
                }
                add(&self.net.counters.decoded_bytes, size as u64);
            }
            drop(hop.slot.take());
            hop.sniffed(&prefix, url.path());
            if !begun {
                go_on((sink.head)(&hop.head, hop.space, 0))?;
            }
            let timing = timer.finish((hop.wire_bytes + encoded, encoded, size as u64));
            let (resp, space) = (hop.head, hop.space);
            let body = pages.or(kept).map(|mut k| {
                k.shrink_to_fit();
                Arc::new(k)
            });
            if let (Some(p), Some(body)) = (policy, body.as_ref().filter(|b| b.len() <= room)) {
                let mut stored = Stored { head: resp.clone(), body: body.clone() };
                // What is stored never carries `Set-Cookie`.
                stored.head.headers.retain(|(k, _)| k != "set-cookie");
                let vary: Vec<(String, Option<String>)> = vary_names(&resp.headers)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|n| {
                        let v = self.request_value(&n, req, &start);
                        (n, v)
                    })
                    .collect();
                if req.disk_cache {
                    self.profile.disk_store(req.cache_partition.as_deref(), &plain_url, &stored, p.fresh_for, &vary, space);
                }
                let mut cache = self.cache();
                cache.insert(&cache_key, stored, p, vary, Instant::now());
                cache.set_space(&cache_key, space);
            }
            if want {
                sink.body = Some(body.unwrap_or_default());
            }
            return Ok(Fetched { decoded_bytes: size as u64, response: resp, wire_bytes, cache: CacheOutcome::Network, protocol, address_space: space, timing });
        }
    }

    /// Sends one request and returns once the head of the response is there.
    #[allow(clippy::too_many_arguments)]
    fn open_hop(
        &self,
        fetch: &Request,
        url: &Url,
        method: &str,
        extra: &[(String, String)],
        body: HopBody<'_>,
        timeout: Option<Duration>,
        deadline: Option<Instant>,
        limit: usize,
    ) -> Result<Hop<'_>, NetError> {
        let uri = url.as_str().parse::<ureq::http::Uri>().ok();
        let origin = uri.as_ref().map(origin_key).unwrap_or_else(|| url.origin().ascii_serialization());

        // Request headers, shared by both transports.
        let has = |name: &str| extra.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
        let mut all: Vec<(String, String)> = extra.to_vec();
        if matches!(body, HopBody::Stream(_)) {
            all.retain(|(k, _)| !k.eq_ignore_ascii_case("content-length") && !k.eq_ignore_ascii_case("transfer-encoding"));
        }
        if !has("user-agent") {
            all.push(("User-Agent".into(), self.config.user_agent.clone()));
        }
        for (name, value) in self.client_hints(extra, method, url).into_iter().flatten() {
            if !has(name) {
                all.push((name.into(), value));
            }
        }
        if !has("accept") {
            all.push(("Accept".into(), self.config.accept.clone()));
        }
        if !has("accept-encoding") {
            all.push(("Accept-Encoding".into(), ACCEPT_ENCODING.into()));
        }
        if !has("accept-language") {
            all.extend(crate::languages::header(&self.config.languages).map(|v| ("Accept-Language".into(), v)));
        }
        match fetch.cache_mode {
            CacheMode::Reload | CacheMode::NoStore => {
                if !has("cache-control") {
                    all.push(("Cache-Control".into(), "no-cache".into()));
                }
                if !has("pragma") {
                    all.push(("Pragma".into(), "no-cache".into()));
                }
            }
            CacheMode::NoCache if !has("cache-control") => all.push(("Cache-Control".into(), "max-age=0".into())),
            _ => {}
        }
        if let Some(r) = fetch.referrer.as_deref().and_then(|r| referrer_header(r, url)) {
            if !has("referer") {
                all.push(("Referer".into(), r));
            }
        }
        if !has("cookie") {
            if let Some(c) = self.cookies(fetch, url, method) {
                all.push(("Cookie".into(), c));
            }
        }
        let via = match &uri {
            Some(u) => self.net.route(u)?,
            None => None,
        };
        // Behind a proxy the address is unknown unless the URL names it.
        let proxied = via.is_some();
        let named = literal_space(url.host_str().unwrap_or(""));
        if proxied && !named.is_none_or(|s| fetch.addresses.allows(s)) {
            return Err(NetError::Blocked(ADDRESS_BLOCKED.into()));
        }
        // The proxy is where the user put it; only its targets are restricted, above.
        let policy = if proxied { AddressPolicy::Any } else { fetch.addresses };
        // Never for the site: a tunnel gets its own, plain requests carry it here.
        all.retain(|(k, _)| !k.eq_ignore_ascii_case("proxy-authorization"));
        if let (Some(a), "http") = (via.and_then(|p| p.authorization()), url.scheme()) {
            all.push(("Proxy-Authorization".into(), a));
        }

        // HTTP/2 first when the origin may speak it: no per-host connection limit there, the
        // peer's stream limit applies. `Fallback` means the server chose HTTP/1.1.
        let stream_mode = fetch.idle_timeout != IdleTimeout::Default;
        let mut wire: Option<WireHead> = None;
        let mut space = None;
        let mut marks = Marks::default();
        // Declared before everything that owns the connection, so that on every path it is
        // released after all of them.
        let mut slot: Option<GateGuard<'_>> = None;
        let h2_request = || {
            let mut h2_headers = all.clone();
            if let (Some(p), false) = (fetch.priority.header_value(), has("priority")) {
                h2_headers.push(("priority".into(), p.into()));
            }
            H2Request {
                method: method.to_string(),
                url: url.as_str().to_string(),
                headers: h2_headers,
                urgency: fetch.priority.urgency(),
                body: match body {
                    HopBody::Bytes(b) => bytes::Bytes::copy_from_slice(b),
                    HopBody::Stream(_) => bytes::Bytes::new(),
                },
                upload: match body {
                    HopBody::Bytes(_) => None,
                    HopBody::Stream(u) => Some(u.clone()),
                },
                deadline: deadline.or_else(|| timeout.map(|t| Instant::now() + t)),
                read_timeout: self.config.read_timeout,
                policy,
            }
        };
        let mut accept = |mut r: H2Response, protocol: NetProtocol| {
            add(&self.net.counters.requests, 1);
            if stream_mode {
                r.body.relax(match fetch.idle_timeout {
                    IdleTimeout::After(d) => Some(d),
                    _ => None,
                });
            }
            space = if proxied { named } else { Some(r.peer.1) };
            marks = r.marks;
            (r.status, r.headers, WireBody::H2(r.body), protocol)
        };
        #[cfg(feature = "http3")]
        if let Some(r) = self.h3_route(uri.as_ref(), fetch.cache_partition.as_deref()) {
            if let Some(lease) = r.h3.lease(r.rt, &r.target, r.port, fetch.addresses, r.h2.live(&r.target.key)) {
                match r.h2.exchange(&r.target, h2_request(), |cmd| r.h3.send(r.rt, lease, cmd))? {
                    // Misdirected: ask where the origin itself lives (RFC 7838 section 6).
                    H2Outcome::Response(a) if a.status == 421 => r.h3.distrust(&r.target.key),
                    H2Outcome::Response(a) => wire = Some(accept(a, NetProtocol::Http3)),
                    H2Outcome::Fallback => {}
                }
            }
        }
        if let Some(target) = uri.as_ref().filter(|_| wire.is_none()).and_then(|u| self.net.h2_target(u)) {
            let h2 = self.net.h2.as_ref().ok_or_else(|| NetError::Protocol("h2 transport missing".into()))?;
            match h2.request(&target, h2_request())? {
                H2Outcome::Response(r) => wire = Some(accept(r, NetProtocol::Http2)),
                H2Outcome::Fallback => {}
            }
        }
        let (status, mut headers, wire_body, protocol) = match wire {
            Some(w) => w,
            None => {
                // At most `max_connections_per_host` requests per origin at a time.
                slot = Some(self.gate.acquire(&origin, fetch.priority.urgency(), deadline, &self.net.counters)?);
                let timeout = match deadline {
                    Some(d) => Some(d.saturating_duration_since(Instant::now()).max(Duration::from_millis(1))),
                    None => timeout,
                };
                add(&self.net.counters.requests, 1);
                let guard = PolicyGuard::new(policy, &self.spaces);
                let recorder = Recorder::start();
                let mut b = ureq::http::Request::builder().method(method).uri(url.as_str());
                for (k, v) in &all {
                    b = b.header(k.as_str(), v.as_str());
                }
                // Bodiless methods send no body headers; POST/PUT/PATCH always send a sized body.
                let bodiless = matches!(body, HopBody::Bytes([])) && matches!(method, "GET" | "HEAD" | "DELETE" | "OPTIONS");
                // A stream has no total deadline once its head is there: the wait for the head is
                // bounded by `recv_response`, the body by the idle limit (per read).
                let head_wait = match (self.config.read_timeout, timeout) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                let idle = match fetch.idle_timeout {
                    IdleTimeout::After(d) => Some(d),
                    IdleTimeout::Never => None,
                    IdleTimeout::Default => self.config.read_timeout,
                };
                let bad = |e: ureq::http::Error| NetError::InvalidUrl(format!("bad request: {e}"));
                macro_rules! run {
                    ($body:expr) => {{
                        let cfg = self.agent.configure_request(b.body($body).map_err(bad)?);
                        let request = if stream_mode {
                            cfg.timeout_global(None).timeout_recv_response(head_wait).timeout_per_read(idle).build()
                        } else {
                            cfg.timeout_global(timeout).build()
                        };
                        self.agent.run(request)
                    }};
                }
                let response = match body {
                    HopBody::Bytes(_) if bodiless => run!(()),
                    HopBody::Bytes(bytes) => run!(bytes),
                    HopBody::Stream(u) => {
                        let mut reader = u.open()?;
                        if let Some(n) = u.len() {
                            b = b.header("Content-Length", n);
                        }
                        let r = run!(ureq::SendBody::from_reader(&mut reader));
                        if let (Err(_), Some(why)) = (&r, reader.failed) {
                            return Err(NetError::Io(format!("request body: {why}")));
                        }
                        r
                    }
                }
                .map_err(|e| if guard.blocked() { NetError::Blocked(ADDRESS_BLOCKED.into()) } else { map_ureq_error(&e) })?;
                space = if proxied { named } else { guard.peer().map(|p| self.spaces.of(p)) };
                marks = recorder.marks();
                let (parts, ubody) = response.into_parts();
                let hs = parts
                    .headers
                    .iter()
                    .map(|(n, v)| (n.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned()))
                    .collect();
                (parts.status.as_u16(), hs, WireBody::Ureq(ubody), NetProtocol::Http1)
            }
        };

        let mut set_cookies = Vec::new();
        let mut wire_bytes = 17u64; // status line and the final CRLF, roughly
        for (name, value) in &headers {
            wire_bytes += (name.len() + value.len() + 4) as u64;
            if name == "set-cookie" {
                set_cookies.push(value.clone());
            }
        }
        let get = |n: &str| headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
        let encoding = get("content-encoding").unwrap_or_default();
        let identity = encoding.trim().is_empty() || encoding.trim().eq_ignore_ascii_case("identity");
        let wire_len = get("content-length").and_then(|l| l.trim().parse::<usize>().ok()).unwrap_or(0);
        let mut announced = 0;
        if identity {
            if let Some(len) = get("content-length").and_then(|l| l.trim().parse::<u64>().ok()) {
                if len > limit as u64 {
                    return Err(NetError::TooLarge { limit });
                }
                announced = len as usize;
            }
        }
        let is_redirect = matches!(status, 301 | 302 | 303 | 307 | 308) && get("location").is_some();
        let counted = Arc::new(AtomicU64::new(0));
        let mut decoded = None;
        if method != "HEAD" && !is_redirect && status != 204 && status != 304 {
            let raw: Box<dyn Read> = match wire_body {
                WireBody::Ureq(b) => Box::new(b.into_with_config().limit(u64::MAX).reader()),
                WireBody::H2(b) => Box::new(b),
            };
            let raw = CountingReader { inner: raw, count: counted.clone() };
            // A stream has no deadline once its head is there.
            let bounds = Between { limit, raw: Some(counted.clone()), deadline: deadline.filter(|_| !stream_mode) };
            decoded = Some(wrap_decoders(Box::new(raw), &encoding, &bounds)?);
        } else if is_redirect && method != "HEAD" {
            // A small redirect body is read (and thrown away) so the connection can be reused for
            // the next hop; a large one is not worth it, the connection is closed with it.
            if let WireBody::Ureq(b) = wire_body {
                let mut r = b.into_with_config().limit(16 * 1024).reader();
                let _ = std::io::copy(&mut r, &mut std::io::sink());
            }
        }
        let content_type = get("content-type");
        headers.retain(|(k, _)| k != "content-encoding" && k != "content-length");
        let (mime, charset) = content_type.as_deref().map(parse_content_type).unwrap_or((None, None));
        add(&self.net.counters.wire_bytes, wire_bytes);
        Ok(Hop {
            head: Response { status, headers, body: Vec::new(), final_url: url.to_string(), mime: mime.unwrap_or_default(), charset },
            set_cookies,
            wire_bytes,
            protocol,
            marks,
            space,
            announced: if decoded.is_some() { announced } else { 0 },
            wire_len,
            body: decoded,
            counted,
            slot,
        })
    }
}

fn cookie_view(req: &Request) -> CookieView<'_> {
    CookieView { mode: req.cookies, partition: req.cookie_partition.as_ref(), cache_partition: req.cache_partition.as_deref() }
}

/// Whether a response from `url` is first-party for the request partition `partition` (the
/// top-level site, see [`Request::cache_partition`]). No partition: the caller did not say, so
/// the request counts as first-party (as before partitions existed).
pub(crate) fn first_party(partition: Option<&str>, url: &Url) -> bool {
    partition.is_none_or(|p| crate::profile::site_of_key(p) == crate::profile::site_of_url(url.as_str()))
}

/// The space of a URL that names an address directly.
fn with_fragment_of(final_url: &str, start: &Url) -> String {
    match (start.fragment(), Url::parse(final_url)) {
        (Some(f), Ok(mut u)) if u.fragment().is_none() => {
            u.set_fragment(Some(f));
            u.to_string()
        }
        _ => final_url.to_string(),
    }
}

/// Referer value: URL without fragment and credentials; omitted on https -> http.
fn referrer_header(referrer: &str, target: &Url) -> Option<String> {
    let mut r = Url::parse(referrer).ok()?;
    if !matches!(r.scheme(), "http" | "https") {
        return None;
    }
    if r.scheme() == "https" && target.scheme() == "http" {
        return None;
    }
    r.set_fragment(None);
    let _ = r.set_username("");
    let _ = r.set_password(None);
    Some(r.to_string())
}

/// Content-Type first, sniffing otherwise.
pub(crate) fn resolve_mime(content_type: Option<&str>, body: &[u8], path: &str) -> (String, Option<String>) {
    let (mime, charset) = content_type.map(parse_content_type).unwrap_or((None, None));
    match mime {
        Some(m) => (m, charset),
        None => (
            sniff_mime(body, path).unwrap_or("application/octet-stream").to_string(),
            charset,
        ),
    }
}

pub(crate) fn map_ureq_error(e: &ureq::Error) -> NetError {
    use ureq::Error as E;
    match e {
        E::Timeout(_) => NetError::Timeout,
        E::HostNotFound => NetError::Dns(e.to_string()),
        E::ConnectionFailed => NetError::Connect(e.to_string()),
        E::TooManyRedirects => NetError::TooManyRedirects,
        E::BadUri(s) => NetError::InvalidUrl(s.clone()),
        E::Tls(_) => NetError::Tls(e.to_string()),
        E::Io(io) => {
            use std::io::ErrorKind as K;
            // One of ours that only passed through (a proxy that refuses).
            if let Some(e) = io.get_ref().and_then(|e| e.downcast_ref::<NetError>()) {
                return e.clone();
            }
            let lower = io.to_string().to_ascii_lowercase();
            match io.kind() {
                K::TimedOut | K::WouldBlock => NetError::Timeout,
                _ if lower.contains("certificate") || lower.contains("handshake") => NetError::Tls(io.to_string()),
                K::InvalidData | K::UnexpectedEof => NetError::Protocol(io.to_string()),
                _ => {
                    let msg = io.to_string();
                    let l = msg.to_ascii_lowercase();
                    if l.contains("certificate") {
                        NetError::Tls(msg)
                    } else if l.contains("lookup address") || l.contains("not known") || l.contains("resolve") {
                        NetError::Dns(msg)
                    } else {
                        NetError::Connect(msg)
                    }
                }
            }
        }
        other => {
            let msg = other.to_string();
            let l = msg.to_ascii_lowercase();
            if l.contains("certificate") || l.contains("tls") || l.contains("pki") || l.contains("rustls") || l.contains("handshake") {
                NetError::Tls(msg)
            } else {
                NetError::Protocol(msg)
            }
        }
    }
}

/// Whether a URL names this machine itself: `localhost`, names below it, 127.0.0.0/8 and `::1`.
/// The same as `isLoopback` of `lean_js/src/prelude_end.js`. [`AddressSpace::Loopback`] has more,
/// since it is there to keep requests away, and this is there to trust a host.
fn is_this_machine(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(name)) => {
            let name = name.strip_suffix('.').unwrap_or(name);
            name == "localhost" || name.strip_suffix(".localhost").is_some_and(|below| !below.is_empty())
        }
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_is_send_sync() {
        fn is<T: Send + Sync>() {}
        is::<Client>();
    }

    #[test]
    fn origins_that_cannot_be_reached_are_forgotten() {
        let c = Client::new(ClientConfig::default());
        for _ in 0..3 {
            // Nobody listens there any more.
            let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            assert!(c.fetch(&Request::get(format!("https://localhost:{port}/"))).is_err());
        }
        assert_eq!(c.net.h2.as_ref().unwrap().origins(), Some(0));
    }

    #[test]
    fn client_hints_go_to_safe_hosts_only() {
        let c = Client::new(ClientConfig { user_agent: crate::UserAgent::Chrome.header(), ..ClientConfig::default() });
        let sent = |url: &str| c.client_hints(&[], "GET", &Url::parse(url).unwrap()).is_some();
        for url in [
            "https://a.test/", "https://0.1.2.3/", "http://localhost/", "http://LOCALHOST.:81/", "http://a.localhost/", "http://a.b.localhost./",
            "http://127.0.0.1/", "http://127.9.9.9:81/", "http://127.1/", "http://[::1]:81/",
        ] {
            assert!(sent(url), "{url}");
        }
        // As with `isSecureContext` (`isLoopback` in prelude_end.js): less than the address policy counts as this machine.
        for url in [
            "http://0.1.2.3/", "http://0.0.0.0/", "http://[::]/", "http://[64:ff9b::7f00:1]/", "http://[2002:7f00:1::1]/", "http://[::ffff:127.0.0.1]/",
            "http://[::127.0.0.1]/", "http://[::2]/", "http://128.0.0.1/", "http://192.168.1.7/", "http://a.test/", "http://notlocalhost/",
            "http://.localhost/", "http://localhost.test/", "http://127.0.0.1.test/",
        ] {
            assert!(!sent(url), "{url}");
        }
    }

    #[test]
    fn referrer_rules() {
        let t = Url::parse("http://b/").unwrap();
        assert_eq!(referrer_header("http://u:p@a/x?y#f", &t).as_deref(), Some("http://a/x?y"));
        assert_eq!(referrer_header("https://a/", &t), None);
        assert_eq!(referrer_header("data:,x", &t), None);
    }

    #[test]
    fn mime_resolution() {
        assert_eq!(resolve_mime(Some("text/html; charset=GBK"), b"", "/").0, "text/html");
        assert_eq!(resolve_mime(Some("bogus"), b"<html>", "/").0, "text/html");
        assert_eq!(resolve_mime(None, b"zz", "/a.css").0, "text/css");
        assert_eq!(resolve_mime(None, b"\x00\x01", "/a").0, "application/octet-stream");
    }
}

#[cfg(test)]
mod gate_tests {
    use super::*;

    #[test]
    fn the_most_urgent_goes_first() {
        let gate = HostGate { limit: 1, state: Mutex::default(), freed: Condvar::new() };
        let counters = Counters::default();
        let order = Mutex::new(Vec::new());
        let first = gate.acquire("a", 3, None, &counters).unwrap();
        std::thread::scope(|s| {
            for (i, urgency) in [4, 2, 1, 2].into_iter().enumerate() {
                let (gate, counters, order) = (&gate, &counters, &order);
                s.spawn(move || {
                    let _slot = gate.acquire("a", urgency, None, counters).unwrap();
                    order.lock().unwrap().push(i);
                });
                while gate.state.lock().unwrap()["a"].waiting.len() <= i {
                    std::thread::yield_now();
                }
            }
            // One that gives up is in nobody's way, and other hosts do not wait.
            let past = Some(Instant::now());
            assert!(gate.acquire("a", 0, past, &counters).is_err());
            assert!(gate.acquire("b", 6, past, &counters).is_ok());
            drop(first);
        });
        assert_eq!(*order.lock().unwrap(), [2, 1, 3, 0]);
        assert!(gate.state.lock().unwrap().is_empty());
    }
}

#[test]
fn local_head_keeps_headers_without_charging_the_body() {
    let own = OwnHosts(Arc::new(|_| Some(Some(("text/plain".into(), vec![1; 16], None)))));
    let client = Client::new(ClientConfig { own_hosts: Some(own), ..Default::default() });
    let mut request = Request::get("https://extension.invalid/test");
    let get = client.fetch(&request).unwrap();
    request.method = "HEAD".into();
    request.max_response_bytes = Some(0);
    let head = client.fetch(&request).unwrap();
    assert_eq!(head.headers, get.headers);
    assert!(head.body.is_empty());
}
