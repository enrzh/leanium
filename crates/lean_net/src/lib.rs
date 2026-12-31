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
//! * [`Client::preconnect_for`]: the same with a budget (at most
//!   [`ClientConfig::max_preconnect_origins`] origins per partition per 30 s; the rest are counted in
//!   [`NetStats::preconnects_refused`]), for `<link rel=preconnect>` and navigation start;
//!   [`Client::preconnect_many_for`] warms several connections.
//! * Long-lived streams (EventSource): [`Request::idle_timeout`] ([`IdleTimeout::Never`] keeps the
//!   connect and head timeouts and only lifts the one for quiet reads), [`Request::cancel`] with a
//!   [`CancelHandle`] (`cancel()` from any thread ends a blocked read within a few ms with
//!   [`NetError::Cancelled`] and frees the connection slot).
//! * Early hints: [`Request::early_hints`] gets the `103` headers (at most 8 per request) while the
//!   final head is still on its way, on HTTP/1.1 and HTTP/2.
//! * [`Request::priority`] ([`Priority`]): sent as the RFC 9218 `priority` header on HTTP/2 only
//!   (the `h2` crate cannot send `PRIORITY_UPDATE`, so there is no re-prioritising); requests that
//!   wait for a connection start in urgency order.
//! * DNS: positive answers are cached for [`ClientConfig::dns_ttl`] (at most 10 min), "name does not
//!   exist" for [`ClientConfig::dns_negative_ttl`] (3 s, at most 60 s); other errors never.
//! * TLS 0-RTT (early data) is not used: a replayed request must be safe to repeat, which only the
//!   caller knows, and the saving (one round trip on resumed connections) is covered by
//!   `preconnect`. Session resumption is on.
//! * Hostile servers: header limits, decode-ratio limit with bounded-memory streaming decode,
//!   `h2guard` (flood limits on `SETTINGS`/`PING`/`RST_STREAM`/empty frames and header-block size
//!   below the `h2` crate), redirect-loop guard, per-phase timeouts; see `tests/hostile.rs`.
//! * [`Client::fetch_many`] / [`Client::fetch_many_streaming`]: batch fetching in the
//!   given priority order, `max_parallel` at a time, six per origin.
//! * [`Client::fetch_detailed`]: the response plus bytes on the wire versus decoded bytes
//!   and whether the cache answered. (`Response` itself has no such field because
//!   `lean_shell` builds `Response` values with struct literals.)
//! * [`Client::fetch_streaming`]: hands the decoded body over while it arrives and keeps it
//!   only if the cache wants it, in pages that go back to the system when the entry goes.
//! * [`Fetched::timing`]: the time line of the request (DNS, connect, TLS, request, first byte,
//!   end), its sizes, and whether the connection was reused, for `PerformanceResourceTiming`.
//! * [`MemoryCookieJar`]: RFC 6265bis cookies; plug it in with [`ClientConfig::cookie_jar`].
//!   [`Request::cookie_partition`] says which part of it a request sees (first or third party, under
//!   which top-level site). The cache works with a jar (`Vary: Cookie` is honoured).
//! * Cache: `max-age`/`Expires`, heuristic freshness (10 % of age, at most a day),
//!   `ETag`/`Last-Modified` revalidation, `Vary`, `no-cache`/`must-revalidate`/`no-store`,
//!   `immutable`, and `stale-while-revalidate` (memory tier: the stale entry is served at once and
//!   refreshed by one background thread per key, at most four together; `must-revalidate` and
//!   `no-cache` forbid it). `Age` is subtracted from `Expires` and heuristic freshness too. 206
//!   responses and requests with `Range`, `Authorization` or conditional headers are not cached.
//!   Not done: `stale-if-error`. Per-request control: [`CacheMode`] and [`Request::disk_cache`].
//! * [`WebSocket`] (RFC 6455, `permessage-deflate`): [`Client::websocket`], see the `ws` module
//!   documentation (`src/ws.rs`) for the event model, limits and back-pressure.
//! * [`Profile::blob_put`] and friends: a size-capped, LRU, optionally sealed blob store for the
//!   shell (code caches and the like).
//!
//! # Response bodies: one buffer (`fetch_shared`)
//!
//! [`Client::fetch_shared`] (and [`Client::fetch_many_shared`]) return the body as a [`SharedBody`]: a
//! read-only, reference-counted `PageVec` that derefs to `[u8]`, with [`SharedBody::as_str`] (borrowed
//! text), [`SharedBody::into_page_vec`] (ownership, no copy when nobody else holds it) and
//! [`SharedBody::to_vec`]. It is the buffer the decoder wrote into; when the memory cache takes the
//! response it keeps that very buffer (and the disk writer reads from it), a cache hit hands it out
//! again, and a body read from the disk cache is the buffer the file was read into. The only copy
//! left between the socket and the caller is the decoder's own (its 16 KiB read buffer into the
//! pages), and HTTP/2's frame into that buffer. The pages are sized from `Content-Length` for an
//! uncompressed body (at most the size limit and 64 MiB; reserved, not used) and grow without copying
//! otherwise. [`Client::fetch_detailed`] and [`Client::fetch`] keep their `Vec` body (one copy more,
//! and its growth); [`Client::fetch_streaming`] copies nothing and keeps nothing.
//!
//! Measured on 12 MiB bodies (`examples/bodycopies.rs`; heap = bytes the allocator handed out,
//! peak = process footprint above what it held before, both per MiB of body): network, HTTP/1.1,
//! plain: heap 1.01 -> 0.01, peak 2.01 -> 1.00 (the one copy is the cache's); gzip: 2.68 -> 0.02, peak
//! 2.19 -> 1.02; memory-cache hit: 1.00 -> 0.00 (a reference count, 0.19 ms -> 0.00 ms); disk-cache
//! hit of a stored body: peak 2.01 -> 1.01, 3.7 -> 1.6 ms (it was moved up past its head in the
//! buffer). A cache entry takes 785 bytes beyond its body (a seven-header response; 1568 before;
//! `examples/cacheentries.rs`).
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
//! # For the security model of the embedder
//!
//! The rules of the web (origins, CORS, content policies) live in `lean_shell`; this crate
//! gives it what they need. Per [`Request`]: [`RedirectMode::Manual`] returns every 3xx to the
//! caller, [`RequestCookies`] says whether and in which `SameSite` context cookies take part,
//! [`AddressPolicy`] restricts the addresses contacted (checked after name resolution and
//! again for each reused connection), and `cache_partition` separates cache entries.
//! [`Fetched::address_space`] says where a response came from.
//!
//! # HTTP/2
//!
//! https origins are tried with HTTP/2 first ([`ClientConfig::http2`], default on). The first
//! request to an unknown origin opens a connection whose TLS handshake offers ALPN
//! `h2, http/1.1`. If the server picks `h2`, that connection becomes the origin's single shared
//! connection and every later request is a stream on it, concurrently, up to the server's
//! `MAX_CONCURRENT_STREAMS` (more wait). If it picks `http/1.1`, the finished TLS connection is
//! parked for the `ureq` path (no second handshake), the origin is remembered as HTTP/1.1 for
//! a day, and nothing changes from before. [`Fetched::protocol`] says which one carried a
//! response; [`NetStats`] counts `h2_connections`, `h2_streams`, `h2_peak_streams`, `h2_retries`,
//! `h2_goaways` and `alpn_http1`. `fetch_many` lets all requests to an HTTP/2 origin go at once
//! (as streams of its one connection, up to the server's stream limit).
//!
//! # Connection limits and the idle pool
//!
//! [`ClientConfig::max_connections_per_host`] and [`ClientConfig::max_connections_total`] count
//! every connection and every attempt to make one (requests, `preconnect`, the ALPN probe, an h2
//! connection), each holding a permit from the start of the attempt until the socket is closed. A
//! request to an HTTP/1.1 origin also holds its host slot until its body has been read. So the
//! limits are invariants, not goals ([`NetStats::peak_host_connections`] and
//! `peak_total_connections` record the peaks). Finished HTTP/1.1 connections wait in the client's
//! own idle pool (not in `ureq`'s): closed after [`ClientConfig::idle_connection_timeout`] by a
//! timer thread, closed oldest first when the total limit needs the room, and closed by
//! [`Client::trim_idle`] under memory pressure (call it from the `lean_mem` pressure handler, then
//! `lean_sys::release_free_memory()`). Idle h2 connections are closed by the same paths.
//!
//! # Hardening choices
//!
//! * HSTS is recorded (and removed) only by responses that are first-party for the request's
//!   [`Request::cache_partition`] (the response's site is the partition's site) or when no
//!   partition is given. A third-party subresource cannot plant HSTS state that its embedder or
//!   another site could read back through which `http://` hosts get upgraded. The state is global
//!   because upgrading must also protect the user's later top-level visits.
//! * Cookies: `Set-Cookie` headers over 16 KiB are refused unparsed, name plus value at most 4096
//!   bytes, 50 cookies per cookie domain and 180 per registrable domain, evicted expired first,
//!   then least recently used within the offending scope. `Partitioned` cookies need `Secure`, live
//!   under one top-level site ([`CookiePartition`]; all limits count per partition, and a site gets
//!   10 KiB there), and are refused from cross-site requests that name no top-level site.
//! * Response heads: at most 64 KiB and 128 header lines on HTTP/1.1, 256 KiB on HTTP/2.
//!   Decoded bodies are limited by size and, past 16 MiB, by expansion ratio (1000:1); at most
//!   four stacked `Content-Encoding` layers.
//! * A redirect chain that visits the same URL a third time ends with `TooManyRedirects`.
//! * Timeouts: DNS and connect (with TLS) by `connect_timeout`; request write, response head and
//!   every body read by `read_timeout`; everything by the request's total timeout.
//! * [`Profile::open_with_key`] encrypts the profile's files (see there).
//!
//! Everything above the transport is shared: redirects, cookies, the cache (validation, `Vary`),
//! content decoding, size limits, timeouts and the byte counters are the same code for both
//! protocols (`Client::one_hop` only chooses the transport; the response body is a `Read` in both
//! cases). The transport is in `h2conn.rs`: one thread named `lean-h2` with a `tokio`
//! current-thread runtime, started at the first https request that can use it and stopped with the
//! client. Callers block on channels; dropping a response early (size limit, timeout) cancels its
//! stream. Failures before any response byte are retried transparently (at most twice) when safe:
//! refused streams and GOAWAY for every method, a broken connection for idempotent methods.
//! [`Client::preconnect`] on an HTTP/2 origin opens one connection (more would be wasted).
//!
//! Not done: connection coalescing across hosts, PING keep-alive (idle connections are closed
//! after [`ClientConfig::h2_idle_timeout`] or, if they carried a document,
//! [`ClientConfig::h2_site_idle_timeout`]; one that died silently is found out by a `PING` next to the
//! next request, which then goes to a new one), h2c (prior knowledge over plain http),
//! server push (disabled), trailers (ignored), 0-RTT.
//!
//! ## What it costs and gains (live, 2026-12-22; `examples/h2.txt`, `netprobe pages`)
//!
//! * Hacker News (round trip about 160 ms), document plus its 3 sub-resources, medians of 5 with
//!   a cold client each time: through `fetch_many` 987 ms with HTTP/1.1 (three extra cold
//!   connections) against 668 ms with HTTP/2 (one connection, 3 streams); one after the other
//!   1002 ms against 963 ms (a lone request cannot beat one round trip).
//! * Wikipedia "Web browser" (round trip about 30 ms), document plus 15 style sheets and images on
//!   two hosts: `fetch_many` 232 ms against 188 ms (3 connections instead of 12); sequential 476
//!   against 458 ms.
//! * Binary: the stripped probe grows from 2.91 MB to 3.76 MB (+0.84 MB, `h2`, `tokio`,
//!   `tokio-rustls`, `http`, `bytes`, plus a few KB of new probe code). Memory: the runtime thread
//!   is not measurable at idle (process RSS after one document 14.5 MB either way); during a
//!   parallel load HTTP/2 uses less (Wikipedia, 15 sub-resources: 16.6 MB against 22.5 MB, because
//!   fewer connections hold fewer buffers). Threads: one extra (`lean-h2`) once HTTP/2 was used,
//!   plus short-lived `lean-h2-connect` threads while a connection is being opened.
//!
//! # HTTP/3 (cargo feature `http3`, off by default)
//!
//! With the feature, an https origin that announced HTTP/3 (`Alt-Svc`, remembered in the profile per
//! top-level site) is contacted over QUIC when it has no open connection; TCP follows after a head
//! start of 300 ms, and an origin whose handshake failed is left alone for 5 minutes and longer. The
//! rules, limits and what is shared with HTTP/2 are described in `src/h3conn.rs`; limits against
//! hostile servers in `src/h3guard.rs`; the parser is `src/altsvc.rs`. [`ClientConfig::http3`]
//! switches it off at run time; [`NetStats`] counts `h3_connections`, `h3_streams`, `h3_fallbacks`.
//! Not done: 0-RTT, connection migration to a new socket, alternatives on other hosts, WebSockets.
//!
//! Dependencies (all MIT or Apache-2.0, only with the feature): `quinn`, `quinn-proto`, `quinn-udp`,
//! `h3`, `h3-quinn`, `futures` (with `-channel`, `-executor`, `-io`, `-macro`), `lru-slab`, `rand`,
//! `rand_pcg`, `chacha20` 0.10, `tinyvec`.
//!
//! Measured 2026-12-23 (`examples/h3.txt`): the stripped probe grows by 0.83 MB (4.71 to 5.54 MB).
//! Heap: 43 KiB for the first idle connection with its socket, 37 KiB for each further one (HTTP/2:
//! 44 KiB). A repeat visit of 30 resources with 50 ms round trip took 543 ms against 509 ms for
//! HTTP/2 without loss, 937 against 1077 ms with 1 % loss, 1846 against 1704 ms with 2 % (the loss on
//! the TCP side is a model). With UDP blocked: 313 ms more, once. The saved round trip of the
//! handshake is eaten by the start of the sender's congestion window, the gain under loss is within
//! the spread, and `h3` is at version 0.0.8. So: leave it off until a measurement on real networks
//! says otherwise.
//!
//! # Downloads and uploads
//!
//! [`Client::download`] writes a response to a file with progress and cancelling. When it is cut
//! off, [`DownloadFailed::resume`] says where to go on; the next attempt sends `Range` with
//! `If-Range`, and starts again if the server has another version or its answer does not fit. A
//! navigation decides on the way: [`Client::fetch_streaming_sized`], [`compute_mime`] over the first
//! [`SNIFF_LENGTH`] bytes, [`is_download`], then [`DownloadFile`] for the rest.
//! [`suggested_file_name`] and [`create_unique`] make names that cannot leave their directory.
//! Marking the file as downloaded (quarantine) is left to the caller.
//!
//! [`Request::body_stream`] sends a body from a file or reader without holding it: HTTP/1.1 reads
//! into its output buffer, HTTP/2 and HTTP/3 have at most five pieces of 32 KiB on the way besides
//! the window. [`MultipartForm`] encodes `multipart/form-data` the same way. A body that can be
//! opened again is sent again after 307, 308 and safe retries.
//!
//! # Proxies and DNS
//!
//! [`ClientConfig::proxy`]: HTTP and SOCKS5 proxies with user name and password, per scheme, with a
//! list of exceptions ([`ProxyConfig`]); by default those of the environment. HTTP/2 and WebSockets
//! run through a tunnel (`CONNECT` or SOCKS5), plain `http:` through an HTTP proxy names the whole
//! URL. The proxy resolves the names. A proxy that cannot be used is an error, never a reason to
//! connect directly. Not done: proxies reached over TLS, SOCKS4, configuration scripts (PAC), Digest
//! and NTLM. HTTP/3 is not used through a proxy.
//!
//! [`ClientConfig::doh`]: names are resolved over HTTPS (RFC 8484) by one server ([`DohConfig`]).
//! Such answers are kept for the lifetime of the record, but at least [`ClientConfig::dns_ttl`].
//!
//! # Persistent profile ([`Profile`])
//!
//! [`Profile::open`] (or [`Profile::ephemeral`]) gives a client state that survives restarts:
//! a second, disk tier of the HTTP cache under the memory tier, the cookie jar (cookies with an
//! expiry only), HSTS, and the protocol (h2 or HTTP/1.1) each origin was seen to speak. Pass it as
//! [`ClientConfig::profile`] and plug [`Profile::cookie_jar`] into [`ClientConfig::cookie_jar`];
//! call [`Profile::flush`] before the process exits. Without a profile a client has a private
//! in-memory one (HSTS works within its lifetime, nothing is written). The disk tier is keyed by
//! [`Request::cache_partition`] (the top-level site: a double-keyed cache), stores bodies
//! compressed when they are text, never stores `no-store` responses, responses with `Set-Cookie`
//! (unless [`ClientConfig::cache_set_cookie_responses`], and then without the header) or
//! responses from private-network addresses. HSTS (RFC 6797) upgrades `http` to `https` before
//! any connection, also on redirects. Layout, locking, crash behaviour and limits are described
//! in the `profile` module (`src/profile/mod.rs`, `src/profile/diskcache.rs`).
//!
//! # Limits
//!
//! Partitioned by the top-level site: the response cache (both tiers), cookies, the blob store, HTTP/3 alternatives and HSTS
//! recording (first-party responses only). Not partitioned: HTTP/1.1 and HTTP/2 connections, TLS
//! session tickets and the DNS cache are shared by all partitions, because the connection carries
//! no credentials (cookies and `Authorization` are per request); a partitioned pool would multiply sockets and handshakes for no change in
//! what a server can see in the request. Behind a proxy an [`AddressPolicy`] can only look
//! at the URL, because the proxy resolves the name.

mod address;
#[cfg(feature = "http3")]
mod altsvc;
mod body;
mod cache;
mod client;
mod conn;
mod ctl;
mod cookies;
mod data;
mod decode;
mod doh;
mod download;
mod error;
mod filename;
mod h2conn;
mod h2guard;
#[cfg(feature = "http3")]
mod h3conn;
#[cfg(feature = "http3")]
mod h3guard;
mod agent;
mod languages;
mod login;
mod mime;
mod pipe;
mod profile;
mod proxy;
#[cfg(test)]
mod random;
mod sniff;
mod stream;
mod timing;
mod watch;
mod upload;
mod ws;
mod ws_budget;

pub use agent::{user_agent, UserAgent};
pub use body::{SharedBody, SharedFetched};
pub use address::{AddressPolicy, AddressSpace};
pub use client::{IdleTimeout, Priority, CacheMode, CacheOutcome, Client, ClientConfig, CookieJar, Fetched, NetProtocol, OwnAnswer, OwnHosts, OwnLends, OwnReach, OwnWorlds, OWN_POLICY, RedirectMode, Request, RequestCookies, Response, MAX_REDIRECTS};
pub use conn::{NetStats, TestResolver};
pub use ctl::{CancelHandle, EarlyHints};
pub use cookies::{is_public_suffix, registrable_domain, CookieContext, CookieInfo, CookiePartition, CookieWatch, MemoryCookieJar, SameSite};
pub use doh::DohConfig;
pub use download::{Download, DownloadFailed, DownloadFile, DownloadProgress, Downloaded, ResumePoint};
pub use error::NetError;
pub use filename::{create_unique, parse_content_disposition, safe_file_name, suggested_file_name, with_unique_name, ContentDisposition};
pub use login::{Challenge, LoginFor, OwnLogins};
pub use mime::{parse_content_type, sniff_mime};
pub use proxy::{ProxyConfig, ProxyServer};
pub use stream::ByteStream;
pub use sniff::{compute_mime, is_download, SNIFF_LENGTH};
pub use timing::{ResourceTiming, Span};
pub use watch::Watched;
pub use upload::{MultipartForm, UploadBody};
pub use ws::{WebSocket, WsCloseError, WsEvent, WsFlushed, WsLimits, WsRequest, WsSendError, WsState, WsWake};
pub use ws_budget::WsBudget;
pub use data::{decode_data_url, DataUrl};
pub use profile::{BlobLimits, BlobUsage, ClearWhat, DiskUsage, OnLocked, Profile, ProfileError, ProfileMode, ProfileOptions, ProfileStats};
