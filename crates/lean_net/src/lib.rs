//! `lean_net`: Leanium's blocking network layer.
//!
//! Schemes: `http`, `https` (rustls, webpki roots), `file`, `data:`, `about:blank`.
//! Redirects (limit 20), gzip/deflate/brotli decoding, timeouts, a streaming size
//! limit, MIME sniffing, a validating HTTP cache, a cookie jar, and a shared
//! connection layer.
//!
//! ```no_run
//! use lean_net::{Client, ClientConfig, Request};
//! let client = Client::new(ClientConfig::default());
//! let resp = client.fetch(&Request::get("https://example.com/")).unwrap();
//! assert_eq!(resp.status, 200);
//! ```
//!
//! # What a [`Client`] shares between threads
//!
//! One keep-alive connection pool (idle connections are reused by whichever thread asks
//! next), one DNS cache ([`ClientConfig::dns_ttl`], default 30 s), one TLS configuration
//! with session resumption, one response cache, and a per-origin limit of
//! [`ClientConfig::max_connections_per_host`] (6) requests in flight. [`Client::stats`]
//! reports counters and time per phase (DNS, TCP, TLS) so a slow load can be explained.
//!
//! * [`Client::preconnect`] / [`Client::preconnect_many`]: open connections in the
//!   background while the shell parses; a later request to that origin takes one, and
//!   waits for one still being set up rather than opening its own.
//! * [`Client::fetch_many`] / [`Client::fetch_many_streaming`]: batch fetching in the
//!   given priority order, `max_parallel` at a time, six per origin.
//! * [`Client::fetch_detailed`]: the response plus bytes on the wire versus decoded bytes
//!   and whether the cache answered. (`Response` itself has no such field because
//!   `lean_shell` builds `Response` values with struct literals.)
//! * [`MemoryCookieJar`]: RFC 6265bis cookies; plug it in with
//!   [`ClientConfig::cookie_jar`]. The cache works with a jar (`Vary: Cookie` is honoured).
//! * Cache: `max-age`/`Expires`, heuristic freshness (10 % of age, at most a day),
//!   `ETag`/`Last-Modified` revalidation, `Vary`, `no-cache`/`no-store`. Not done:
//!   `stale-while-revalidate` and `stale-if-error`.
//!
//! # Where the time went (measured on Hacker News, round trip about 160 ms)
//!
//! A cold HTTPS document costs DNS + TCP (1 RTT) + TLS 1.3 (1 RTT) + request (1 RTT) = about
//! 500 ms; a request on a warm connection costs 1 RTT. Before this work:
//!
//! * the resolver ran on every request, also on reused connections, and spawned a thread per
//!   lookup (`ureq` calls it before looking in its pool);
//! * `ureq` built a fresh rustls config for every connection as soon as a per-request timeout was
//!   set, so TLS resumption never happened and the root store was rebuilt each time;
//! * sequential requests already reused one connection across threads, but a wave of parallel
//!   same-host requests (the shell's image wave: `y18.svg`, `s.gif`, ...) opened one cold
//!   connection per extra request, about 500 ms each, in parallel. This is the "530 ms image".
//!
//! After: one lookup per host per 30 s (10 lookups for 10 requests became 1), one TLS config
//! (later handshakes resume; read from the `ureq` source, and `NetStats::tls_resumed`
//! now shows it happening). Sequential patterns did not get faster, because they were already at
//! the round-trip floor: 10 sequential requests 1947 -> 1916 ms, document + style sheet + image
//! 832 -> 810 ms. The gain is in the concurrent image wave and only when the caller warms
//! connections: `preconnect_many(url, 3)` after the document arrived brings the wave from about
//! 490 to about 330 ms; called before the document request (the shell knows the URL then) it
//! brings it to about 165 ms. Raw numbers: `examples/baseline.txt` and `examples/after.txt`;
//! reproduce with `examples/netprobe.rs` and `tests/live.rs`. `lean_shell` does not call
//! `preconnect_many` yet; the place is the start of `PageLoader::load`. A single sequential
//! request cannot get below 1 RTT without HTTP/2 or QUIC.
//!
//! # HTTP/2: not implemented, plan
//!
//! `ureq` speaks HTTP/1.1 only, and the TLS connector here advertises ALPN `http/1.1`. The
//! win of HTTP/2 for Leanium is exactly the case above: many small same-host sub-resources
//! on one connection instead of up to six extra connections (each 2 RTT to set up and each a
//! separate slow-start). Measured on a spike (release, thin LTO, stripped, one request): the `lean_net` client alone is
//! 2.47 MB and 14.4 MB peak RSS; the same binary with an `h2` client linked in as well
//! (`h2`, `tokio` current-thread with `rt`/`net`/`time`, `tokio-rustls`, one extra HTTPS
//! request over h2) is 3.24 MB and 15.2 MB, so about +0.8 MB of code and +0.8 MB of memory.
//! The cost is mostly engineering and tests:
//!
//! 1. A dedicated `lean-h2` thread running a `tokio` current-thread runtime and
//!    `h2::client`, one `SendRequest` per origin, behind the same blocking `Client` API
//!    (`fetch` sends a command through a channel and blocks on a reply channel; bodies
//!    arrive as `Bytes` and go through the existing decoder chain, so `wire_bytes` works).
//! 2. TLS ALPN `["h2", "http/1.1"]`; the connector must hand an `h2` connection to the h2
//!    thread and an `http/1.1` one to `ureq`. The origin table remembers which protocol
//!    an origin spoke so `preconnect` opens the right kind and the per-host limit becomes
//!    "one connection, up to the server's `MAX_CONCURRENT_STREAMS`".
//! 3. Cookies, cache validation, redirects, DNS cache and stats stay in `Client` and need no
//!    change; only `one_hop` branches on the protocol.
//! 4. Tests need a local TLS server with ALPN `h2` (self-signed certificate plus an
//!    opt-in test root) or h2c with prior knowledge; the std-only HTTP/1.1 test server cannot
//!    serve either. That harness is the main missing piece and why this is not in this change.
//!
//! # Limits
//!
//! Proxies other than environment CONNECT proxies, WebSocket, HTTP/3, a full public suffix
//! list for cookies, and cookie partitioning are out of scope here.

mod cache;
mod client;
mod conn;
mod cookies;
mod data;
mod decode;
mod error;
mod h2conn;
mod mime;

pub use client::{CacheOutcome, Client, ClientConfig, CookieJar, Fetched, NetProtocol, Request, Response, MAX_REDIRECTS};
pub use conn::NetStats;
pub use cookies::{CookieContext, CookieInfo, MemoryCookieJar, SameSite};
pub use error::NetError;
pub use mime::{parse_content_type, sniff_mime};
