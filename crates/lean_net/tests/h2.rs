//! HTTP/2 tests against a local TLS server built with the `h2` server API and `tokio-rustls`,
//! using a self-signed certificate generated at test time (trusted through
//! `ClientConfig::test_root_certs` only).

mod proxy_support;

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use lean_net::{Client, ClientConfig, NetError, NetProtocol, Request};
use lean_mem as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    delay: Duration,
}

impl Reply {
    fn ok(body: &[u8]) -> Reply {
        Reply { status: 200, headers: Vec::new(), body: body.to_vec(), delay: Duration::ZERO }
    }
}

struct Seen {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

type Handler = Arc<dyn Fn(&Seen) -> Reply + Send + Sync>;

struct Config {
    alpn: Vec<Vec<u8>>,
    max_streams: Option<u32>,
    /// Send GOAWAY after this many requests on one connection.
    goaway_after: Option<usize>,
    /// Close the TCP connection without GOAWAY after this many requests on it.
    abort_after: Option<usize>,
    /// Drop the connection without answering when the Nth request on it arrives.
    drop_on: Option<usize>,
    /// Refuse (RST_STREAM REFUSED_STREAM) this many requests, server wide, before serving.
    refuse_first: AtomicUsize,
    /// Answers each request that is complete with these bytes, made from its stream id, and closes
    /// unless they are HEADERS.
    raw: Option<fn(u32) -> Vec<u8>>,
    /// How many ms later `raw` answers a ping. Without, it also takes requests without their body.
    pong: Option<u64>,
    handler: Handler,
}

impl Config {
    fn h2(handler: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> Config {
        Config { alpn: vec![b"h2".to_vec(), b"http/1.1".to_vec()], max_streams: None, goaway_after: None, abort_after: None, drop_on: None, refuse_first: AtomicUsize::new(0), raw: None, pong: Some(400), handler: Arc::new(handler) }
    }
    fn h1_only(handler: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> Config {
        Config { alpn: vec![b"http/1.1".to_vec()], max_streams: None, goaway_after: None, abort_after: None, drop_on: None, refuse_first: AtomicUsize::new(0), raw: None, pong: Some(400), handler: Arc::new(handler) }
    }
}

struct Server {
    port: u16,
    cert_der: Vec<u8>,
    /// TCP connections accepted.
    accepted: Arc<AtomicUsize>,
    /// Requests handled.
    #[allow(dead_code)]
    requests: Arc<AtomicUsize>,
    /// Requests being handled at the same time, right now and at most.
    #[allow(dead_code)]
    inflight: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    _stop: tokio::sync::oneshot::Sender<()>,
}

impl Server {
    fn url(&self, path: &str) -> String {
        format!("https://localhost:{}{}", self.port, path)
    }
    fn client(&self) -> Client {
        self.client_with(ClientConfig::default())
    }
    fn client_with(&self, mut cfg: ClientConfig) -> Client {
        cfg.test_root_certs = vec![self.cert_der.clone()];
        cfg.cache_budget_bytes = 0;
        Client::new(cfg)
    }
}

fn start(cfg: Config) -> Server {
    let ck = rcgen::generate_simple_self_signed(["localhost", "a.test", "b.test", "direct.test"].map(String::from).to_vec()).unwrap();
    let cert_der = ck.cert.der().to_vec();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(ck.signing_key.serialize_der()));
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(cert_der.clone())], key)
        .unwrap();
    tls.alpn_protocols = cfg.alpn.clone();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));

    let accepted = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(AtomicUsize::new(0));
    let inflight = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let (port_tx, port_rx) = std::sync::mpsc::channel();
    let (a, r, i, p) = (accepted.clone(), requests.clone(), inflight.clone(), peak.clone());
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build().unwrap();
        rt.block_on(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            port_tx.send(listener.local_addr().unwrap().port()).unwrap();
            let cfg = Arc::new(cfg);
            let accept_loop = async {
                loop {
                    let Ok((sock, _)) = listener.accept().await else { continue };
                    a.fetch_add(1, Ordering::SeqCst);
                    let (acceptor, cfg) = (acceptor.clone(), cfg.clone());
                    let (r, i, p) = (r.clone(), i.clone(), p.clone());
                    tokio::spawn(async move {
                        let Ok(tls) = acceptor.accept(sock).await else { return };
                        let is_h2 = tls.get_ref().1.alpn_protocol() == Some(b"h2".as_slice());
                        if let (true, Some(raw)) = (is_h2, cfg.raw) {
                            serve_raw(tls, raw, cfg.pong, r).await;
                        } else if is_h2 {
                            serve_h2(tls, cfg, r, i, p).await;
                        } else {
                            serve_h1(tls, cfg, r, i, p).await;
                        }
                    });
                }
            };
            run_until_stopped(accept_loop, stop_rx).await;
        });
    });
    let port = port_rx.recv().unwrap();
    Server { port, cert_der, accepted, requests, inflight, peak, _stop: stop_tx }
}

// `tokio::select!` needs the `macros` feature, which is not enabled; a tiny helper instead.
async fn run_until_stopped<F: std::future::Future<Output = ()>>(work: F, stop: tokio::sync::oneshot::Receiver<()>) {
    let mut work = std::pin::pin!(work);
    let mut stop = std::pin::pin!(stop);
    std::future::poll_fn(|cx| {
        if stop.as_mut().poll(cx).is_ready() {
            return std::task::Poll::Ready(());
        }
        let _ = work.as_mut().poll(cx);
        std::task::Poll::Pending
    })
    .await
}

fn track(inflight: &AtomicUsize, peak: &AtomicUsize) {
    let n = inflight.fetch_add(1, Ordering::SeqCst) + 1;
    peak.fetch_max(n, Ordering::SeqCst);
}

async fn serve_h2(
    tls: tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    cfg: Arc<Config>,
    requests: Arc<AtomicUsize>,
    inflight: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
) {
    let mut b = h2::server::Builder::new();
    if let Some(n) = cfg.max_streams {
        b.max_concurrent_streams(n);
    }
    b.initial_window_size(65_535);
    let Ok(mut conn) = b.handshake::<_, Bytes>(tls).await else { return };
    let mut served = 0usize;
    while let Some(next) = conn.accept().await {
        let Ok((req, mut respond)) = next else { break };
        served += 1;
        requests.fetch_add(1, Ordering::SeqCst);
        if cfg.drop_on == Some(served) {
            return;
        }
        let left = cfg.refuse_first.load(Ordering::SeqCst);
        if left > 0 && cfg.refuse_first.compare_exchange(left, left - 1, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            respond.send_reset(h2::Reason::REFUSED_STREAM);
            continue;
        }
        let handler = cfg.handler.clone();
        let (inflight, peak) = (inflight.clone(), peak.clone());
        if cfg.goaway_after == Some(served) {
            conn.graceful_shutdown();
        }
        tokio::spawn(async move {
            let (parts, mut body) = req.into_parts();
            let mut data = Vec::new();
            if parts.uri.path() == "/early" {
                // Refuses without reading, and keeps the stream open for a while.
                let resp = http::Response::builder().status(413).body(()).unwrap();
                if let Ok(mut s) = respond.send_response(resp, false) {
                    let _ = s.send_data(Bytes::from_static(b"too big"), true);
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
                return;
            }
            if parts.uri.path() == "/deaf" {
                tokio::time::sleep(Duration::from_secs(20)).await;
                return;
            }
            while let Some(chunk) = body.data().await {
                let Ok(chunk) = chunk else { return };
                let _ = body.flow_control().release_capacity(chunk.len());
                data.extend_from_slice(&chunk);
            }
            let seen = Seen {
                method: parts.method.to_string(),
                path: parts.uri.path_and_query().map(|p| p.to_string()).unwrap_or_default(),
                headers: parts.headers.iter().map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string())).collect(),
                body: data,
            };
            track(&inflight, &peak);
            let reply = handler(&seen);
            let mut rb = http::Response::builder().status(reply.status);
            for (k, v) in &reply.headers {
                // `x-send-103: <link value>` makes the server send an early hint first.
                if k == "x-send-103" {
                    let info = http::Response::builder().status(103).header("link", v.as_str()).body(()).unwrap();
                    let _ = respond.send_informational(info);
                    continue;
                }
                rb = rb.header(k.as_str(), v.as_str());
            }
            if !reply.delay.is_zero() {
                tokio::time::sleep(reply.delay).await;
            }
            let resp = rb.body(()).unwrap();
            let end = reply.body.is_empty();
            if let Ok(mut send) = respond.send_response(resp, end) {
                if !end {
                    // `/trickle`: half of the body, a pause, the rest.
                    let half = if seen.path == "/trickle" { reply.body.len() / 2 } else { 0 };
                    send_all(&mut send, &reply.body[..half], false).await;
                    if half > 0 {
                        tokio::time::sleep(Duration::from_millis(400)).await;
                    }
                    send_all(&mut send, &reply.body[half..], true).await;
                }
            }
            inflight.fetch_sub(1, Ordering::SeqCst);
        });
        if cfg.abort_after == Some(served) {
            // Keep driving the connection so the response goes out, then drop it abruptly.
            let _ = tokio::time::timeout(Duration::from_millis(60), async { while conn.accept().await.is_some() {} }).await;
            return;
        }
    }
}

fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut f = (payload.len() as u32).to_be_bytes()[1..].to_vec();
    f.extend([kind, flags]);
    f.extend(stream.to_be_bytes());
    f.extend(payload);
    f
}

/// HTTP/2 by hand, for what the `h2` server does not do.
async fn serve_raw(tls: tokio_rustls::server::TlsStream<tokio::net::TcpStream>, answer: fn(u32) -> Vec<u8>, pong: Option<u64>, requests: Arc<AtomicUsize>) {
    let (mut from, to) = tokio::io::split(tls);
    let to = Arc::new(tokio::sync::Mutex::new(to));
    let send = |bytes: Vec<u8>, wait: u64| {
        let to = to.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            let _ = to.lock().await.write_all(&bytes).await;
        })
    };
    let _ = from.read_exact(&mut [0; 24]).await;
    let _ = send(frame(4, 0, 0, &[]), 0).await;
    let mut head = [0; 9];
    while from.read_exact(&mut head).await.is_ok() {
        let mut payload = vec![0; u32::from_be_bytes([0, head[0], head[1], head[2]]) as usize];
        if from.read_exact(&mut payload).await.is_err() {
            return;
        }
        match (head[3], head[4]) {
            (4, 0) => drop(send(frame(4, 1, 0, &[]), 0).await),
            (6, 0) => {
                if let Some(ms) = pong {
                    drop(send(frame(6, 1, 0, &payload), ms));
                }
            }
            // HEADERS or DATA with END_STREAM, or just HEADERS if nobody cares for the body.
            (0 | 1, flags) if flags & 1 != 0 || (head[3] == 1 && pong.is_none()) => {
                requests.fetch_add(1, Ordering::SeqCst);
                let bytes = answer(u32::from_be_bytes([head[5], head[6], head[7], head[8]]));
                let goes_on = bytes.get(3) == Some(&1);
                let _ = send(bytes, 0).await;
                if !goes_on {
                    let _ = to.lock().await.shutdown().await;
                    // Not at once, or the reset of the socket overtakes the bytes.
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    return;
                }
            }
            _ => {}
        }
    }
}

async fn send_all(send: &mut h2::SendStream<Bytes>, body: &[u8], end: bool) {
    let mut sent = 0;
    while sent < body.len() {
        send.reserve_capacity(body.len() - sent);
        let cap = match std::future::poll_fn(|cx| send.poll_capacity(cx)).await {
            Some(Ok(c)) => c,
            _ => return,
        };
        let n = cap.min(body.len() - sent);
        if n == 0 {
            continue;
        }
        if send.send_data(Bytes::copy_from_slice(&body[sent..sent + n]), end && sent + n == body.len()).is_err() {
            return;
        }
        sent += n;
    }
}

/// Minimal HTTP/1.1 over TLS (no keep-alive tricks): for the ALPN fallback test.
async fn serve_h1(
    mut tls: tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    cfg: Arc<Config>,
    requests: Arc<AtomicUsize>,
    inflight: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
) {
    let mut buf = Vec::new();
    loop {
        let end = loop {
            if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break p;
            }
            let mut tmp = [0u8; 4096];
            match tls.read(&mut tmp).await {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
            }
        };
        let head = String::from_utf8_lossy(&buf[..end]).to_string();
        buf.drain(..end + 4);
        let mut lines = head.split("\r\n");
        let first = lines.next().unwrap_or("").to_string();
        let mut parts = first.split(' ');
        let (method, path) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
        let headers = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect();
        requests.fetch_add(1, Ordering::SeqCst);
        track(&inflight, &peak);
        let reply = (cfg.handler)(&Seen { method, path, headers, body: Vec::new() });
        inflight.fetch_sub(1, Ordering::SeqCst);
        let mut out = format!("HTTP/1.1 {} X\r\nContent-Length: {}\r\n", reply.status, reply.body.len());
        for (k, v) in &reply.headers {
            out.push_str(&format!("{k}: {v}\r\n"));
        }
        out.push_str("\r\n");
        let mut bytes = out.into_bytes();
        bytes.extend_from_slice(&reply.body);
        if tls.write_all(&bytes).await.is_err() {
            return;
        }
    }
}

fn pattern(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i % 251) as u8).collect()
}

fn header<'a>(s: &'a Seen, n: &str) -> Option<&'a str> {
    s.headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str())
}

// ------------------------------------------------------------------ tests

#[test]
fn h2_basic_get_reports_protocol_and_counters() {
    let srv = start(Config::h2(|s| {
        let mut r = Reply::ok(format!("hello {}", s.path).as_bytes());
        r.headers.push(("content-type".into(), "text/plain; charset=utf-8".into()));
        r.headers.push(("set-cookie".into(), "a=1".into()));
        r.headers.push(("set-cookie".into(), "b=2".into()));
        r
    }));
    let c = srv.client();
    let f = c.fetch_detailed(&Request::get(srv.url("/x?y=1"))).unwrap();
    assert_eq!(f.protocol, NetProtocol::Http2);
    assert_eq!(f.response.status, 200);
    assert_eq!(f.response.body, b"hello /x?y=1");
    assert_eq!(f.response.mime, "text/plain");
    assert_eq!(f.response.headers.iter().filter(|(k, _)| k == "set-cookie").count(), 2);
    assert!(f.wire_bytes >= 12 && f.decoded_bytes == 12);
    let s = c.stats();
    assert_eq!((s.h2_connections, s.h2_streams, s.tls_handshakes, s.connections_opened), (1, 1, 1, 1));
    assert_eq!(s.requests, 1);
    let t = &f.timing;
    let (dns, connect) = (t.dns.unwrap(), t.connect.unwrap());
    let order = [t.start, t.fetch_start, dns.0, dns.1, connect.0, t.tls_start.unwrap(), connect.1, t.request_start.unwrap(), t.request_sent.unwrap(), t.response_start.unwrap(), t.end];
    assert!(order.windows(2).all(|w| w[0] <= w[1]) && !t.reused, "{t:?}");
    assert_eq!((t.encoded_body_size, t.decoded_body_size), (12, 12));
    assert_eq!(f.protocol.alpn(), "h2");
    // The second request reuses the connection.
    let f = c.fetch_detailed(&Request::get(srv.url("/y"))).unwrap();
    assert_eq!(f.protocol, NetProtocol::Http2);
    assert!(f.timing.reused && f.timing.connect.is_none() && f.timing.request_start.is_some(), "{:?}", f.timing);
    assert_eq!(srv.accepted.load(Ordering::SeqCst), 1);
    assert_eq!(c.stats().h2_streams, 2);
}

#[test]
fn multiplexing_many_requests_one_connection() {
    let srv = start(Config::h2(|s| {
        let mut r = Reply::ok(s.path.as_bytes());
        r.delay = Duration::from_millis(150);
        r
    }));
    let c = srv.client();
    // Learn the protocol first (as a page's document request does).
    assert_eq!(c.fetch(&Request::get(srv.url("/doc"))).unwrap().body, b"/doc");
    let reqs: Vec<Request> = (0..24).map(|i| Request::get(srv.url(&format!("/r{i}")))).collect();
    let t = Instant::now();
    let out = c.fetch_many(&reqs, 24);
    let took = t.elapsed();
    for (i, r) in out.iter().enumerate() {
        assert_eq!(r.as_ref().unwrap().body, format!("/r{i}").as_bytes());
    }
    assert_eq!(srv.accepted.load(Ordering::SeqCst), 1, "all requests share one connection");
    assert!(srv.peak.load(Ordering::SeqCst) >= 20, "server saw {} concurrent streams", srv.peak.load(Ordering::SeqCst));
    assert!(took < Duration::from_millis(1000), "24 x 150 ms sequentially would be 3.6 s; took {took:?}");
    let s = c.stats();
    assert_eq!(s.h2_connections, 1);
    assert!(s.h2_peak_streams >= 20, "{s:?}");
    assert!(s.peak_host_concurrency <= 1, "the per-host gate is for HTTP/1.1 only: {s:?}");
}

#[test]
fn cold_parallel_requests_share_the_first_connection() {
    let srv = start(Config::h2(|s| Reply::ok(s.path.as_bytes())));
    let c = srv.client();
    let reqs: Vec<Request> = (0..8).map(|i| Request::get(srv.url(&format!("/c{i}")))).collect();
    // Nothing is known about the origin: the first request opens the connection, the others wait for it.
    let out = c.fetch_many(&reqs, 8);
    assert!(out.iter().all(|r| r.is_ok()), "{out:?}");
    assert_eq!(srv.accepted.load(Ordering::SeqCst), 1);
    assert_eq!(c.stats().tls_handshakes, 1);
}

#[test]
fn stream_limit_queues_the_rest() {
    let mut cfg = Config::h2(|s| {
        let mut r = Reply::ok(s.path.as_bytes());
        r.delay = Duration::from_millis(80);
        r
    });
    cfg.max_streams = Some(2);
    let srv = start(cfg);
    let c = srv.client();
    c.fetch(&Request::get(srv.url("/warm"))).unwrap();
    let reqs: Vec<Request> = (0..8).map(|i| Request::get(srv.url(&format!("/q{i}")))).collect();
    let t = Instant::now();
    let out = c.fetch_many(&reqs, 8);
    let took = t.elapsed();
    assert!(out.iter().all(|r| r.is_ok()), "{out:?}");
    assert_eq!(srv.accepted.load(Ordering::SeqCst), 1);
    assert!(srv.peak.load(Ordering::SeqCst) <= 2, "server limit exceeded: {}", srv.peak.load(Ordering::SeqCst));
    assert!(took >= Duration::from_millis(300), "8 requests, 2 at a time, 80 ms each: {took:?}");
}

#[test]
fn goaway_retries_on_a_new_connection() {
    let mut cfg = Config::h2(|s| Reply::ok(s.path.as_bytes()));
    cfg.goaway_after = Some(2);
    let srv = start(cfg);
    let c = srv.client();
    for i in 0..6 {
        let r = c.fetch(&Request::get(srv.url(&format!("/g{i}")))).unwrap();
        assert_eq!(r.body, format!("/g{i}").as_bytes());
    }
    // 2 requests per connection: at least 3 connections, and every request succeeded.
    assert!(srv.accepted.load(Ordering::SeqCst) >= 3, "accepted {}", srv.accepted.load(Ordering::SeqCst));
    let s = c.stats();
    assert!(s.h2_connections >= 3, "{s:?}");
}

#[test]
fn goaway_during_a_parallel_batch_loses_nothing() {
    let mut cfg = Config::h2(|s| {
        let mut r = Reply::ok(s.path.as_bytes());
        r.delay = Duration::from_millis(40);
        r
    });
    cfg.goaway_after = Some(5);
    let srv = start(cfg);
    let c = srv.client();
    c.fetch(&Request::get(srv.url("/warm"))).unwrap();
    let reqs: Vec<Request> = (0..30).map(|i| Request::get(srv.url(&format!("/p{i}")))).collect();
    let out = c.fetch_many(&reqs, 16);
    for (i, r) in out.iter().enumerate() {
        assert_eq!(r.as_ref().unwrap_or_else(|e| panic!("request {i}: {e}")).body, format!("/p{i}").as_bytes());
    }
    let s = c.stats();
    assert!(s.h2_connections >= 2, "{s:?}");
}

#[test]
fn large_bodies_cross_flow_control_windows() {
    let big = pattern(6 * 1024 * 1024);
    let expect = big.clone();
    let srv = start(Config::h2(move |s| {
        if s.method == "POST" {
            Reply::ok(&(s.body.len() as u64).to_be_bytes())
        } else {
            Reply::ok(&big)
        }
    }));
    let c = srv.client();
    let r = c.fetch(&Request::get(srv.url("/big"))).unwrap();
    assert_eq!(r.body.len(), expect.len());
    assert!(r.body == expect, "body differs");
    // Upload of 3 MiB: more than the initial window (65535) the test server advertises.
    let mut post = Request::get(srv.url("/up"));
    post.method = "POST".into();
    post.body = pattern(3 * 1024 * 1024);
    let r = c.fetch(&post).unwrap();
    assert_eq!(u64::from_be_bytes(r.body[..8].try_into().unwrap()), 3 * 1024 * 1024);
    // Several large downloads at once.
    let reqs: Vec<Request> = (0..4).map(|i| Request::get(srv.url(&format!("/big{i}")))).collect();
    let t = Instant::now();
    for r in c.fetch_many(&reqs, 4) {
        assert_eq!(r.unwrap().body.len(), expect.len());
    }
    assert!(t.elapsed() < Duration::from_secs(10));
    assert_eq!(srv.accepted.load(Ordering::SeqCst), 1);
}

#[test]
fn size_limit_cancels_the_stream() {
    let srv = start(Config::h2(|_| Reply::ok(&pattern(2_000_000))));
    let c = srv.client();
    let mut req = Request::get(srv.url("/big"));
    req.max_response_bytes = Some(10_000);
    assert_eq!(c.fetch(&req), Err(NetError::TooLarge { limit: 10_000 }));
    // The connection is still good.
    req.max_response_bytes = None;
    assert_eq!(c.fetch(&req).unwrap().body.len(), 2_000_000);
    assert_eq!(srv.accepted.load(Ordering::SeqCst), 1);
}

#[test]
fn alpn_falls_back_to_http1_and_remembers() {
    let srv = start(Config::h1_only(|s| Reply::ok(s.path.as_bytes())));
    let c = srv.client();
    let f = c.fetch_detailed(&Request::get(srv.url("/a"))).unwrap();
    assert_eq!((f.protocol, f.response.body.as_slice()), (NetProtocol::Http1, b"/a".as_slice()));
    // The probe's TLS connection was used for the request: one connection, one handshake.
    assert_eq!(srv.accepted.load(Ordering::SeqCst), 1);
    assert_eq!(c.stats().alpn_http1, 1);
    let f = c.fetch_detailed(&Request::get(srv.url("/b"))).unwrap();
    assert_eq!(f.protocol, NetProtocol::Http1);
    assert_eq!(c.stats().h2_connections, 0);
    // Parallel requests to the HTTP/1.1 origin still work (and use the per-host limit).
    let reqs: Vec<Request> = (0..6).map(|i| Request::get(srv.url(&format!("/m{i}")))).collect();
    assert!(c.fetch_many(&reqs, 6).iter().all(|r| r.is_ok()));
}

#[test]
fn http2_can_be_disabled() {
    let srv = start(Config::h2(|s| Reply::ok(s.path.as_bytes())));
    let c = srv.client_with(ClientConfig { http2: false, ..ClientConfig::default() });
    let f = c.fetch_detailed(&Request::get(srv.url("/a"))).unwrap();
    // The server offers h2, but the client only advertises http/1.1: the server speaks HTTP/1.1 then.
    assert_eq!(f.protocol, NetProtocol::Http1);
    assert_eq!(c.stats().h2_connections, 0);
}

#[test]
fn untrusted_certificate_is_a_tls_error() {
    let srv = start(Config::h2(|_| Reply::ok(b"x")));
    // No test root: the self-signed certificate is rejected.
    let c = Client::new(ClientConfig { cache_budget_bytes: 0, ..ClientConfig::default() });
    assert!(matches!(c.fetch(&Request::get(srv.url("/"))), Err(NetError::Tls(_))), "{:?}", c.fetch(&Request::get(srv.url("/"))));
}

#[test]
fn timeout_on_a_slow_response_and_the_connection_survives() {
    let srv = start(Config::h2(|s| {
        let mut r = Reply::ok(b"late");
        if s.path == "/slow" {
            r.delay = Duration::from_secs(5);
        }
        r
    }));
    let c = srv.client();
    c.fetch(&Request::get(srv.url("/fast"))).unwrap();
    let mut req = Request::get(srv.url("/slow"));
    req.timeout = Some(Duration::from_millis(300));
    let t = Instant::now();
    assert_eq!(c.fetch(&req), Err(NetError::Timeout));
    assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
    // Cancelled stream does not poison the connection.
    assert_eq!(c.fetch(&Request::get(srv.url("/fast"))).unwrap().body, b"late");
    assert_eq!(srv.accepted.load(Ordering::SeqCst), 1);
}

#[test]
fn request_headers_cookies_redirects_and_content_decoding() {
    use std::io::Write;
    let seen: Arc<Mutex<Vec<(String, Option<String>, Option<String>)>>> = Arc::default();
    let seen2 = seen.clone();
    let srv = start(Config::h2(move |s| {
        seen2.lock().unwrap().push((s.path.clone(), header(s, "cookie").map(String::from), header(s, "referer").map(String::from)));
        match s.path.as_str() {
            "/start" => Reply { status: 302, headers: vec![("location".into(), "/gz".into()), ("set-cookie".into(), "k=v; Path=/".into())], body: Vec::new(), delay: Duration::ZERO },
            "/gz" => {
                let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(&vec![b'z'; 50_000]).unwrap();
                let mut r = Reply::ok(&e.finish().unwrap());
                r.headers.push(("content-encoding".into(), "gzip".into()));
                r.headers.push(("content-type".into(), "text/css".into()));
                r
            }
            _ => Reply::ok(b"?"),
        }
    }));
    let jar = Arc::new(lean_net::MemoryCookieJar::new());
    let c = srv.client_with(ClientConfig { cookie_jar: Some(jar), ..ClientConfig::default() });
    let mut req = Request::get(srv.url("/start"));
    req.referrer = Some("https://example.com/page#frag".into());
    let f = c.fetch_detailed(&req).unwrap();
    assert_eq!(f.protocol, NetProtocol::Http2);
    assert_eq!(f.response.body, vec![b'z'; 50_000]);
    assert_eq!(f.response.mime, "text/css");
    assert!(f.response.final_url.ends_with("/gz"));
    assert!(f.wire_bytes < 5_000, "compressed on the wire: {}", f.wire_bytes);
    assert_eq!(f.decoded_bytes, 50_000);
    let log = seen.lock().unwrap();
    assert_eq!(log[0].2.as_deref(), Some("https://example.com/page"));
    assert_eq!(log[1].1.as_deref(), Some("k=v"), "cookie from the redirect hop is sent on the next one: {log:?}");
}

#[test]
fn h2_redirect_only_sends_host_cookies_with_a_path_attribute() {
    let srv = start(Config::h2(|s| match s.path.as_str() {
        "/start" => Reply {
            status: 302,
            headers: vec![
                ("location".into(), "/next".into()),
                ("set-cookie".into(), "__Host-bad=1; Secure".into()),
                ("set-cookie".into(), "__Host-ok=1; Secure; Path=/".into()),
                ("set-cookie".into(), "plain=1; Secure".into()),
            ],
            ..Reply::ok(b"")
        },
        "/next" => {
            let cookies: Vec<_> = s.headers.iter().filter(|(k, _)| k == "cookie").map(|(_, v)| v.as_str()).collect();
            Reply::ok(cookies.join("; ").as_bytes())
        }
        _ => Reply::ok(b"unexpected path"),
    }));
    let jar = Arc::new(lean_net::MemoryCookieJar::new());
    let c = srv.client_with(ClientConfig { cookie_jar: Some(jar), ..ClientConfig::default() });
    let f = c.fetch_detailed(&Request::get(srv.url("/start"))).unwrap();
    assert_eq!(f.protocol, NetProtocol::Http2);
    assert_eq!(f.response.final_url, srv.url("/next"));
    assert_eq!(String::from_utf8_lossy(&f.response.body), "__Host-ok=1; plain=1");
}

#[test]
fn cache_validation_works_over_h2() {
    let calls = Arc::new(AtomicUsize::new(0));
    let c2 = calls.clone();
    let srv = start(Config::h2(move |s| {
        c2.fetch_add(1, Ordering::SeqCst);
        if header(s, "if-none-match") == Some("\"v1\"") {
            return Reply { status: 304, headers: vec![("etag".into(), "\"v1\"".into())], body: Vec::new(), delay: Duration::ZERO };
        }
        let mut r = Reply::ok(b"cached body");
        r.headers.push(("etag".into(), "\"v1\"".into()));
        r.headers.push(("cache-control".into(), "no-cache".into()));
        r
    }));
    let c = srv.client_with(ClientConfig { cache_budget_bytes: 1 << 20, ..ClientConfig::default() });
    // `client_with` resets the budget; set it again through a direct client.
    let mut cfg = ClientConfig { cache_budget_bytes: 1 << 20, ..ClientConfig::default() };
    cfg.test_root_certs = vec![srv.cert_der.clone()];
    drop(c);
    let c = Client::new(cfg);
    let a = c.fetch_detailed(&Request::get(srv.url("/r"))).unwrap();
    assert_eq!(a.cache, lean_net::CacheOutcome::Network);
    let b = c.fetch_detailed(&Request::get(srv.url("/r"))).unwrap();
    assert_eq!(b.cache, lean_net::CacheOutcome::Revalidated);
    assert_eq!(b.response.body, b"cached body");
    assert_eq!(b.protocol, NetProtocol::Http2);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn connection_loss_is_retried_for_idempotent_requests() {
    let mut cfg = Config::h2(|s| Reply::ok(s.path.as_bytes()));
    cfg.abort_after = Some(1);
    let srv = start(cfg);
    let c = srv.client();
    // Every connection dies after its first request; the next request must find that out and
    // go to a new connection without the caller seeing an error.
    for i in 0..5 {
        assert_eq!(c.fetch(&Request::get(srv.url(&format!("/l{i}")))).unwrap().body, format!("/l{i}").as_bytes());
        // The server drops the connection about 60 ms after the response.
        std::thread::sleep(Duration::from_millis(if i % 2 == 0 { 150 } else { 70 }));
    }
    assert!(srv.accepted.load(Ordering::SeqCst) >= 5);
}

#[test]
fn post_with_a_body_is_sent_once() {
    // A POST with a body goes out as one stream with a content-length.
    let hits = Arc::new(AtomicUsize::new(0));
    let h2c = hits.clone();
    let srv = start(Config::h2(move |s| {
        if s.method == "POST" {
            h2c.fetch_add(1, Ordering::SeqCst);
        }
        let mut r = Reply::ok(b"ok");
        if s.method == "POST" {
            r.delay = Duration::from_millis(300);
        }
        r
    }));
    let c = srv.client();
    let mut post = Request::get(srv.url("/post"));
    post.method = "POST".into();
    post.body = b"data".to_vec();
    // Plain case: works and is sent once.
    assert_eq!(c.fetch(&post).unwrap().body, b"ok");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[test]
fn idle_connection_is_closed_and_reopened() {
    let srv = start(Config::h2(|s| Reply::ok(s.path.as_bytes())));
    let c = srv.client_with(ClientConfig { h2_idle_timeout: Duration::from_millis(200), ..ClientConfig::default() });
    c.fetch(&Request::get(srv.url("/a"))).unwrap();
    // The HTTP/2 connection counts against the connection limits while it lives ...
    assert_eq!(c.live_connections(), 1);
    std::thread::sleep(Duration::from_millis(700));
    // ... and its permit is gone when it was closed.
    assert_eq!(c.live_connections(), 0);
    c.fetch(&Request::get(srv.url("/b"))).unwrap();
    assert_eq!(srv.accepted.load(Ordering::SeqCst), 2);
    assert_eq!(c.stats().h2_connections, 2);
    assert!(c.stats().peak_total_connections <= 1);
}

/// Passes connections on to `port`. Those that were open when `frozen` was counted up go silent, as
/// if a router had forgotten them.
fn relay(port: u16) -> (u16, Arc<AtomicUsize>) {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let (own, frozen) = (l.local_addr().unwrap().port(), Arc::new(AtomicUsize::new(0)));
    let f = frozen.clone();
    std::thread::spawn(move || {
        for near in l.incoming().flatten() {
            let far = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let age = f.load(Ordering::SeqCst);
            for (mut from, mut to) in [(near.try_clone().unwrap(), far.try_clone().unwrap()), (far, near)] {
                let f = f.clone();
                std::thread::spawn(move || {
                    let mut b = [0; 4096];
                    while let Ok(n) = from.read(&mut b) {
                        if n == 0 {
                            break;
                        }
                        if f.load(Ordering::SeqCst) == age && to.write_all(&b[..n]).is_err() {
                            break;
                        }
                    }
                    if f.load(Ordering::SeqCst) == age {
                        let _ = to.shutdown(std::net::Shutdown::Both);
                    }
                });
            }
        }
    });
    (own, frozen)
}

#[test]
fn a_connection_that_died_in_silence_is_replaced() {
    let s = start(Config::h2(|r| Reply { delay: Duration::from_millis(if r.path == "/slow" { 900 } else { 0 }), ..Reply::ok(b"x") }));
    let (port, frozen) = relay(s.port);
    let c = s.client_with(ClientConfig { h2_idle_timeout: Duration::from_millis(400), h2_site_idle_timeout: Duration::from_secs(60), connect_timeout: Some(Duration::from_millis(500)), ..ClientConfig::default() });
    let get = |path: &str| {
        let mut r = Request::get(format!("https://localhost:{port}{path}"));
        r.priority = lean_net::Priority::Document;
        let start = Instant::now();
        (c.fetch(&r).map(|r| r.status), start.elapsed())
    };
    assert_eq!(get("/").0.unwrap(), 200);
    std::thread::sleep(Duration::from_millis(300));
    // Slower than the limit for an answer, but the connection works.
    assert_eq!(get("/slow").0.unwrap(), 200);
    assert_eq!(s.accepted.load(Ordering::SeqCst), 1);
    std::thread::sleep(Duration::from_millis(300));
    frozen.fetch_add(1, Ordering::SeqCst);
    let (status, took) = get("/");
    assert_eq!(status.unwrap(), 200);
    assert!(took < Duration::from_secs(2), "{took:?}");
    assert_eq!(s.accepted.load(Ordering::SeqCst), 2);
    // What may have an effect waits until the connection has shown that it works, so it is not
    // lost with a dead one, and does not go out twice.
    std::thread::sleep(Duration::from_millis(300));
    frozen.fetch_add(1, Ordering::SeqCst);
    let post = |body| {
        let mut r = upload(format!("https://localhost:{port}/"), body);
        r.timeout = Some(Duration::from_secs(5));
        r
    };
    let big = || lean_net::UploadBody::from_opener(Some(300_000), || Ok(Box::new(std::io::Cursor::new(pattern(300_000)))));
    let start = Instant::now();
    std::thread::scope(|scope| {
        for r in [post(big()), post(lean_net::UploadBody::from_reader(None, &b"a=1"[..])), Request::get(format!("https://localhost:{port}/"))] {
            let c = &c;
            scope.spawn(move || assert_eq!(c.fetch(&r).unwrap().status, 200));
        }
    });
    assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
    assert_eq!((s.requests.load(Ordering::SeqCst), s.accepted.load(Ordering::SeqCst)), (6, 3));
    // The dead ones are gone, with their place in the limits.
    assert_eq!(c.live_connections(), 1);
}

#[test]
fn a_late_answer_to_a_ping_does_not_cost_the_connection() {
    // HEADERS with `:status: 200` and END_STREAM.
    let s = start(Config { raw: Some(|id| frame(1, 5, id, &[0x88])), ..Config::h2(|_| Reply::ok(b"")) });
    let c = s.client_with(ClientConfig { h2_idle_timeout: Duration::from_millis(400), h2_site_idle_timeout: Duration::from_secs(60), connect_timeout: Some(Duration::from_millis(250)), ..ClientConfig::default() });
    let mut r = Request::get(s.url("/"));
    r.priority = lean_net::Priority::Document;
    for _ in 0..5 {
        assert_eq!(c.fetch(&r).unwrap().status, 200);
        std::thread::sleep(Duration::from_millis(270));
    }
    assert_eq!((s.accepted.load(Ordering::SeqCst), c.stats().h2_retries), (1, 0));
}

#[test]
fn a_server_that_never_answers_pings_keeps_its_connection() {
    let s = start(Config { raw: Some(|id| frame(1, 5, id, &[0x88])), pong: None, ..Config::h2(|_| Reply::ok(b"")) });
    let c = s.client_with(ClientConfig { h2_idle_timeout: Duration::from_millis(400), h2_site_idle_timeout: Duration::from_secs(60), connect_timeout: Some(Duration::from_millis(250)), ..ClientConfig::default() });
    let mut r = Request::get(s.url("/"));
    r.priority = lean_net::Priority::Document;
    for i in 0..6 {
        if i == 4 {
            (r.method, r.body) = ("POST".into(), b"a=1".to_vec());
        }
        assert_eq!(c.fetch(&r).unwrap().status, 200, "{i}");
        std::thread::sleep(Duration::from_millis(270));
    }
    // The wait of a check is over by now, and nothing ended the connection.
    assert_eq!((s.accepted.load(Ordering::SeqCst), c.stats().h2_retries), (1, 0));
}

/// The stream or the connection ends while the next piece of a body is awaited. That piece is the
/// last one that is read.
#[test]
fn a_failure_ends_an_upload_that_waits_for_its_body() {
    struct Slow(Arc<AtomicUsize>);
    impl std::io::Read for Slow {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            if self.0.fetch_add(1, Ordering::SeqCst) > 0 {
                std::thread::sleep(Duration::from_millis(700));
            }
            b.fill(1);
            Ok(b.len())
        }
    }
    // A reset, a GOAWAY that leaves the request out, just the end, and an answer that is followed
    // by the reset.
    let cases: [fn(u32) -> Vec<u8>; 4] = [
        |id| frame(3, 0, id, &2u32.to_be_bytes()),
        |_| frame(7, 0, 0, &[0; 8]),
        |_| Vec::new(),
        |id| [frame(1, 4, id, &[0x88]), frame(3, 0, id, &2u32.to_be_bytes())].concat(),
    ];
    for (i, raw) in cases.into_iter().enumerate() {
        let s = start(Config { raw: Some(raw), pong: None, ..Config::h2(|_| Reply::ok(b"")) });
        let reads = Arc::new(AtomicUsize::new(0));
        let e = s.client().fetch(&upload(s.url("/"), lean_net::UploadBody::from_reader(None, Slow(reads.clone()))));
        assert!(e.is_err() && reads.load(Ordering::SeqCst) <= 2, "case {i}: {:?} after {reads:?}", e.map(|r| r.status));
    }
}

#[test]
fn only_what_the_server_did_not_process_is_sent_again() {
    // A frame on stream 0 that must not be there, a GOAWAY that counts the request in, one that
    // leaves it out, and just the end.
    let cases: [(fn(u32) -> Vec<u8>, usize); 4] = [
        (|_| frame(0, 0, 0, b"x"), 1),
        (|id| frame(7, 0, 0, &[id.to_be_bytes(), [0; 4]].concat()), 1),
        (|_| frame(7, 0, 0, &[0; 8]), 3),
        (|_| Vec::new(), 1),
    ];
    for (i, (raw, times)) in cases.into_iter().enumerate() {
        let s = start(Config { raw: Some(raw), ..Config::h2(|_| Reply::ok(b"")) });
        let c = s.client();
        let mut post = Request::get(s.url("/"));
        (post.method, post.body) = ("POST".into(), b"a=1".to_vec());
        assert!(c.fetch(&post).is_err());
        assert_eq!(s.requests.load(Ordering::SeqCst), times, "case {i}");
        // Without an effect, one may try again.
        assert!(c.fetch(&Request::get(s.url("/"))).is_err());
        assert_eq!(s.requests.load(Ordering::SeqCst), times + 3, "case {i}");
    }
}

#[test]
fn http1_never_repeats_what_may_have_been_processed() {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let (port, posts) = (l.local_addr().unwrap().port(), Arc::new(AtomicUsize::new(0)));
    let p = posts.clone();
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let p = p.clone();
            std::thread::spawn(move || {
                let mut b = [0; 4096];
                while let Ok(n @ 1..) = s.read(&mut b) {
                    if b[..n].starts_with(b"POST") {
                        // Processed, and then the connection breaks.
                        p.fetch_add(1, Ordering::SeqCst);
                        return;
                    }
                    s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx").unwrap();
                }
            });
        }
    });
    let c = Client::new(ClientConfig { cache_budget_bytes: 0, ..ClientConfig::default() });
    let url = format!("http://127.0.0.1:{port}/");
    assert_eq!(c.fetch(&Request::get(url.clone())).unwrap().body, b"x");
    let mut post = Request::get(url);
    (post.method, post.body) = ("POST".into(), b"a=1".to_vec());
    assert!(c.fetch(&post).is_err());
    assert_eq!((posts.load(Ordering::SeqCst), c.stats().connections_opened), (1, 1));
}

#[test]
fn connections_of_documents_stay_longer() {
    let s = start(Config::h2(|_| Reply::ok(b"x")));
    let cfg = ClientConfig { h2_idle_timeout: Duration::from_millis(100), h2_site_idle_timeout: Duration::from_millis(1500), ..ClientConfig::default() };
    let (page, file) = (s.client_with(cfg.clone()), s.client_with(cfg));
    let mut r = Request::get(s.url("/"));
    file.fetch(&r).unwrap();
    r.priority = lean_net::Priority::Document;
    page.fetch(&r).unwrap();
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!((page.live_connections(), file.live_connections()), (1, 0));
    page.fetch(&r).unwrap();
    assert_eq!(page.stats().h2_connections, 1);
    std::thread::sleep(Duration::from_millis(2200));
    assert_eq!(page.live_connections(), 0);
}

#[test]
fn trimming_closes_an_idle_h2_connection_but_never_one_with_a_stream() {
    let srv = start(Config::h2(|s| {
        let mut r = Reply::ok(s.path.as_bytes());
        if s.path == "/slow" {
            r.delay = Duration::from_millis(600);
        }
        r
    }));
    let c = std::sync::Arc::new(srv.client());
    c.fetch(&Request::get(srv.url("/a"))).unwrap();
    let busy = {
        let (c, u) = (c.clone(), srv.url("/slow"));
        std::thread::spawn(move || c.fetch(&Request::get(u)).map(|r| r.body))
    };
    std::thread::sleep(Duration::from_millis(150));
    // A stream is open: even Critical leaves the connection alone.
    assert_eq!(c.trim_idle(lean_mem::MemoryPressure::Critical), 0);
    assert_eq!(busy.join().unwrap().unwrap(), b"/slow");
    assert_eq!(c.trim_idle(lean_mem::MemoryPressure::Critical), 1);
    // The connection winds down on the runtime thread (GOAWAY, close); its permit goes with it.
    let t = Instant::now();
    while c.live_connections() > 0 {
        assert!(t.elapsed() < Duration::from_secs(3), "connection still counted");
        std::thread::sleep(Duration::from_millis(5));
    }
    // The next request opens a new connection.
    c.fetch(&Request::get(srv.url("/b"))).unwrap();
    assert_eq!(c.stats().h2_connections, 2);
}

#[test]
fn an_http1_origin_found_by_the_probe_counts_as_one_connection() {
    let srv = start(Config::h1_only(|s| Reply::ok(s.path.as_bytes())));
    let c = srv.client_with(ClientConfig { max_connections_per_host: 1, ..ClientConfig::default() });
    c.preconnect(&srv.url("/"));
    let t = Instant::now();
    while c.stats().alpn_http1 == 0 {
        assert!(t.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!((c.live_connections(), c.parked_connections()), (1, 1));
    // The parked probe connection is the one the request takes: nothing else is opened.
    let reqs: Vec<Request> = (0..4).map(|i| Request::get(srv.url(&format!("/m{i}")))).collect();
    assert!(c.fetch_many(&reqs, 4).iter().all(|r| r.is_ok()));
    assert_eq!(srv.accepted.load(Ordering::SeqCst), 1);
    assert!(c.stats().peak_host_connections <= 1);
}

#[test]
fn preconnect_opens_one_h2_connection() {
    let srv = start(Config::h2(|s| Reply::ok(s.path.as_bytes())));
    let c = srv.client();
    c.preconnect_many(&srv.url("/"), 4);
    let t = Instant::now();
    while c.stats().h2_connections == 0 && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(c.stats().h2_connections, 1);
    let reqs: Vec<Request> = (0..6).map(|i| Request::get(srv.url(&format!("/p{i}")))).collect();
    assert!(c.fetch_many(&reqs, 6).iter().all(|r| r.is_ok()));
    assert_eq!(srv.accepted.load(Ordering::SeqCst), 1);
}

#[test]
fn server_errors_status_and_head() {
    let srv = start(Config::h2(|s| match s.path.as_str() {
        "/404" => Reply { status: 404, headers: vec![], body: b"nope".to_vec(), delay: Duration::ZERO },
        _ => Reply::ok(b"body"),
    }));
    let c = srv.client();
    let r = c.fetch(&Request::get(srv.url("/404"))).unwrap();
    assert_eq!((r.status, r.body.as_slice()), (404, b"nope".as_slice()));
    let mut head = Request::get(srv.url("/h"));
    head.method = "HEAD".into();
    let r = c.fetch(&head).unwrap();
    assert!(r.body.is_empty());
}

#[test]
fn refused_streams_are_retried() {
    let mut cfg = Config::h2(|s| Reply::ok(s.path.as_bytes()));
    cfg.refuse_first = AtomicUsize::new(2);
    let srv = start(cfg);
    let c = srv.client();
    // Even a POST: a refused stream was never processed, so sending it again is safe.
    let mut post = Request::get(srv.url("/refused"));
    post.method = "POST".into();
    post.body = b"x".to_vec();
    assert_eq!(c.fetch(&post).unwrap().body, b"/refused");
    assert_eq!(c.stats().h2_retries, 2);
    assert_eq!(srv.accepted.load(Ordering::SeqCst), 1);
}

#[test]
fn lost_connection_retries_get_but_not_post() {
    let mut cfg = Config::h2(|s| Reply::ok(s.path.as_bytes()));
    cfg.drop_on = Some(2);
    let srv = start(cfg);
    let c = srv.client();
    assert_eq!(c.fetch(&Request::get(srv.url("/a"))).unwrap().body, b"/a");
    // Second request on the connection: the server drops the connection. GET goes again.
    assert_eq!(c.fetch(&Request::get(srv.url("/b"))).unwrap().body, b"/b");
    assert_eq!(c.stats().h2_retries, 1);
    assert_eq!(srv.accepted.load(Ordering::SeqCst), 2);
    // The next one is again the second request on a connection (the retry was the first on
    // the new one, /c is its second): a POST must not be replayed.
    let mut post = Request::get(srv.url("/c"));
    post.method = "POST".into();
    post.body = b"x".to_vec();
    assert!(c.fetch(&post).is_err());
    assert_eq!(c.stats().h2_retries, 1);
    // And the client recovers on a fresh connection.
    assert_eq!(c.fetch(&Request::get(srv.url("/d"))).unwrap().body, b"/d");
}

#[test]
fn address_policy_applies_to_shared_connections() {
    use lean_net::{AddressPolicy, AddressSpace};
    let srv = start(Config::h2(|_| Reply::ok(b"x")));
    let c = srv.client();
    let strict = |path: &str| Request { addresses: AddressPolicy::AtLeast(AddressSpace::Public), ..Request::get(srv.url(path)) };
    // No connection yet: none is made.
    assert!(matches!(c.fetch(&strict("/a")), Err(NetError::Blocked(_))));
    assert_eq!(srv.accepted.load(Ordering::SeqCst), 0);
    // A live connection that somebody else opened is not used either.
    let f = c.fetch_detailed(&Request::get(srv.url("/b"))).unwrap();
    assert_eq!((f.protocol, f.address_space), (NetProtocol::Http2, Some(AddressSpace::Loopback)));
    assert!(matches!(c.fetch(&strict("/c")), Err(NetError::Blocked(_))));
    assert_eq!(srv.requests.load(Ordering::SeqCst), 1);
    // Both kinds at once: the refusal of one must not reach the other.
    let c = srv.client();
    std::thread::scope(|s| {
        for i in 0..16 {
            let (c, srv, strict) = (&c, &srv, &strict);
            s.spawn(move || {
                if i % 2 == 0 {
                    assert!(matches!(c.fetch(&strict("/d")), Err(NetError::Blocked(_))));
                } else {
                    assert_eq!(c.fetch(&Request::get(srv.url("/e"))).unwrap().status, 200);
                }
            });
        }
    });
    assert_eq!(srv.requests.load(Ordering::SeqCst), 9);
}

#[test]
fn oversized_h2_response_headers_are_an_error_and_the_connection_survives() {
    let srv = start(Config::h2(|s| {
        let mut r = Reply::ok(b"ok");
        if s.path == "/huge" {
            // 40 headers of 16 KiB: 640 KiB of header list, far above the 256 KiB the client accepts.
            for i in 0..40 {
                r.headers.push((format!("x-pad-{i}"), "a".repeat(16 * 1024)));
            }
        }
        r
    }));
    let c = srv.client();
    let t = Instant::now();
    assert!(c.fetch(&Request::get(srv.url("/huge"))).is_err());
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    // A fresh request works (on the same or a new connection).
    assert_eq!(c.fetch(&Request::get(srv.url("/fine"))).unwrap().body, b"ok");
}

#[test]
fn h2_streams_a_body_and_cancels_it() {
    let srv = start(Config::h2(|_| Reply::ok(&pattern(400_000))));
    let c = srv.client();
    let began = Instant::now();
    let (mut first, mut got) = (None, Vec::new());
    let f = c
        .fetch_streaming(&Request::get(srv.url("/trickle")), |r, _| r.status == 200, |d| {
            first.get_or_insert(began.elapsed());
            got.extend_from_slice(d);
            true
        })
        .unwrap();
    assert_eq!((f.protocol, f.decoded_bytes, f.response.body.len()), (NetProtocol::Http2, 400_000, 0));
    assert_eq!(got, pattern(400_000));
    assert!(began.elapsed() - first.unwrap() > Duration::from_millis(300));

    let began = Instant::now();
    let e = c.fetch_streaming(&Request::get(srv.url("/trickle")), |_, _| true, |_| false).unwrap_err();
    assert_eq!(e, NetError::Cancelled);
    assert!(began.elapsed() < Duration::from_millis(300));
    // Only the stream ended; its connection serves the next request.
    assert_eq!(c.fetch(&Request::get(srv.url("/x"))).unwrap().body.len(), 400_000);
    assert_eq!(c.stats().h2_connections, 1);
}

// ---------------------------------------------------------------- stream control (idle timeout, cancel, early hints)

#[test]
fn h2_early_hints_arrive_before_the_final_head_and_priority_is_sent() {
    let srv = start(Config::h2(|seen| {
        let mut r = Reply::ok(seen.headers.iter().find(|(k, _)| k == "priority").map(|(_, v)| v.as_str()).unwrap_or("none").as_bytes());
        r.headers.push(("x-send-103".into(), "</app.css>; rel=preload; as=style".into()));
        r.delay = Duration::from_millis(300);
        r
    }));
    let c = srv.client();
    let hints = Arc::new(Mutex::new(Vec::<(Instant, Vec<(String, String)>)>::new()));
    let h2c = hints.clone();
    let mut req = Request::get(srv.url("/doc"));
    req.priority = lean_net::Priority::Style;
    req.early_hints = Some(lean_net::EarlyHints(Arc::new(move |h| h2c.lock().unwrap().push((Instant::now(), h.to_vec())))));
    let began = Instant::now();
    let mut head_at = None;
    let mut body = Vec::new();
    let f = c.fetch_streaming(&req, |_, _| { head_at = Some(Instant::now()); true }, |d| { body.extend_from_slice(d); true }).unwrap();
    assert_eq!(f.protocol, NetProtocol::Http2);
    let got = hints.lock().unwrap().clone();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].1, vec![("link".to_string(), "</app.css>; rel=preload; as=style".to_string())]);
    assert!(got[0].0 - began < Duration::from_millis(250), "hint came late: {:?}", got[0].0 - began);
    assert!(head_at.unwrap() - got[0].0 > Duration::from_millis(150), "the final head came right after the hint");
    assert_eq!(body, b"u=1", "the priority header names the urgency");
}

#[test]
fn h2_interim_heads_are_limited() {
    let srv = start(Config::h2(|seen| {
        let n: usize = seen.path[1..].parse().unwrap();
        let mut r = Reply::ok(b"x");
        r.headers = vec![("x-send-103".into(), "</a.css>".into()); n];
        r
    }));
    let c = srv.client();
    for hints in [None, Some(lean_net::EarlyHints(Arc::new(|_: &[(String, String)]| ())))] {
        let get = |n: usize| c.fetch(&Request { early_hints: hints.clone(), ..Request::get(srv.url(&format!("/{n}"))) });
        assert_eq!(get(32).unwrap().body, b"x");
        assert!(matches!(get(33), Err(NetError::Protocol(_))));
        // Only that stream is over.
        assert_eq!(get(1).unwrap().body, b"x");
    }
    assert_eq!(srv.accepted.load(Ordering::SeqCst), 1);
}

#[test]
fn h2_cancel_returns_quickly_while_waiting_for_the_head_and_in_a_quiet_body() {
    let srv = start(Config::h2(|seen| {
        let mut r = Reply::ok(&vec![7u8; 2000]);
        if seen.path == "/stall" {
            r.delay = Duration::from_secs(30);
        }
        r
    }));
    let c = srv.client();
    for path in ["/stall", "/trickle"] {
        let cancel = lean_net::CancelHandle::new();
        let mut req = Request::get(srv.url(path));
        req.cancel = Some(cancel.clone());
        req.idle_timeout = lean_net::IdleTimeout::Never;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|sc| {
            let h = sc.spawn(|| {
                let started = Instant::now();
                let r = c.fetch_streaming(&req, |_, _| true, |_| { let _ = tx.send(()); true });
                (r, started.elapsed())
            });
            if path == "/trickle" {
                rx.recv_timeout(Duration::from_secs(5)).expect("first piece");
            } else {
                std::thread::sleep(Duration::from_millis(100));
            }
            let t = Instant::now();
            cancel.cancel();
            let (r, _) = h.join().unwrap();
            let took = t.elapsed();
            assert!(matches!(r, Err(NetError::Cancelled)), "{path}: {r:?}");
            assert!(took < Duration::from_millis(100), "{path}: cancel took {took:?}");
        });
    }
    // The connection and the client are fine afterwards.
    assert_eq!(c.fetch(&Request::get(srv.url("/after"))).unwrap().body.len(), 2000);
}

#[test]
fn a_preconnected_tls_http1_connection_survives_the_session_tickets_that_follow_the_handshake() {
    // Used to be discarded as "closed by the server" because tickets were waiting on the socket,
    // so every preconnect to an https HTTP/1.1 origin opened a second connection.
    let srv = start(Config::h1_only(|_| Reply::ok(b"hello")));
    let c = srv.client_with(ClientConfig { http2: false, ..ClientConfig::default() });
    c.preconnect_many(&srv.url("/"), 2);
    let t = Instant::now();
    while c.parked_connections() < 2 && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(c.parked_connections(), 2);
    std::thread::sleep(Duration::from_millis(50)); // the tickets are certainly there
    assert_eq!(c.fetch(&Request::get(srv.url("/"))).unwrap().body, b"hello");
    assert_eq!(c.stats().preconnect_hits, 1, "{:?}", c.stats());
    assert_eq!(srv.accepted.load(Ordering::SeqCst), 2, "no third connection");
    // A used connection that the server closed is still found out.
    assert_eq!(c.fetch(&Request::get(srv.url("/"))).unwrap().body, b"hello");
    assert_eq!(srv.accepted.load(Ordering::SeqCst), 2);
}

fn upload(url: String, body: lean_net::UploadBody) -> Request {
    let mut r = Request::get(url);
    r.method = "POST".into();
    r.body_stream = Some(body);
    r
}

#[test]
fn h2_uploads_are_streamed_repeated_and_cut_short() {
    use lean_net::UploadBody;
    let mut cfg = Config::h2(|s| Reply::ok(format!("{} {:?} {}", s.body.len(), header(s, "content-length"), s.body == pattern(s.body.len())).as_bytes()));
    cfg.refuse_first = AtomicUsize::new(1);
    let srv = start(cfg);
    let c = srv.client();
    let opens = Arc::new(AtomicUsize::new(0));
    let o2 = opens.clone();
    let body = UploadBody::from_opener(Some(3_000_000), move || {
        o2.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(std::io::Cursor::new(pattern(3_000_000))))
    });
    let text = |r: &Request| String::from_utf8(c.fetch(r).unwrap().body).unwrap();
    // The first stream is refused; the body is read again for the second.
    assert_eq!(text(&upload(srv.url("/a"), body)), "3000000 Some(\"3000000\") true");
    assert_eq!(opens.load(Ordering::SeqCst), 2);
    assert_eq!(text(&upload(srv.url("/a"), UploadBody::from_reader(None, std::io::Cursor::new(pattern(100_000))))), "100000 None true");
    assert_eq!(text(&upload(srv.url("/a"), UploadBody::from_reader(None, std::io::empty()))), "0 None true");

    // An early refusal ends an endless upload; its body is still read.
    let began = Instant::now();
    let r = c.fetch(&upload(srv.url("/early"), UploadBody::from_reader(None, std::io::repeat(1)))).unwrap();
    assert_eq!((r.status, r.body.as_slice()), (413, &b"too big"[..]));
    assert!(began.elapsed() < Duration::from_secs(2), "{:?}", began.elapsed());
    let e = c.fetch(&upload(srv.url("/a"), UploadBody::from_reader(Some(500_000), &b"short"[..]))).unwrap_err();
    assert!(matches!(&e, NetError::Io(m) if m.contains("shorter")), "{e:?}");
    // None of that hurt the connection.
    assert_eq!(srv.accepted.load(Ordering::SeqCst), 1);
}

#[test]
fn h2_uploads_wait_for_the_server_with_bounded_memory_and_can_be_cancelled() {
    use lean_net::{CancelHandle, UploadBody};
    let srv = start(Config::h2(|_| Reply::ok(b"")));
    let c = srv.client_with(ClientConfig { read_timeout: Some(Duration::from_millis(600)), ..ClientConfig::default() });
    let read = Arc::new(AtomicUsize::new(0));
    let endless = || {
        let read = read.clone();
        UploadBody::from_reader(None, std::io::repeat(1)).on_progress(move |n, _| read.store(n as usize, Ordering::SeqCst))
    };
    let began = Instant::now();
    assert_eq!(c.fetch(&upload(srv.url("/deaf"), endless())).unwrap_err(), NetError::Timeout);
    assert!(began.elapsed() < Duration::from_secs(3), "{:?}", began.elapsed());
    // The window (64 KiB) and a few pieces on the way.
    assert!(read.load(Ordering::SeqCst) <= 65_535 + 5 * 32 * 1024, "{}", read.load(Ordering::SeqCst));

    let c = srv.client();
    let handle = CancelHandle::new();
    let mut r = upload(srv.url("/deaf"), endless());
    r.cancel = Some(handle.clone());
    let t = std::thread::spawn(move || (c.fetch(&r).unwrap_err(), Instant::now()));
    std::thread::sleep(Duration::from_millis(300));
    let at = Instant::now();
    handle.cancel();
    let (e, ended) = t.join().unwrap();
    assert_eq!(e, NetError::Cancelled);
    assert!(ended - at < Duration::from_millis(500));
}

#[test]
fn h2_downloads_notice_a_short_body_and_resume() {
    use lean_net::{Download, NetError};
    let srv = start(Config::h2(|s| {
        let body = pattern(300_000);
        let h = |k: &str, v: String| (k.to_string(), v);
        match header(s, "range") {
            Some(r) => {
                let from: usize = r["bytes=".len()..r.len() - 1].parse().unwrap();
                Reply { status: 206, headers: vec![h("content-range", format!("bytes {from}-299999/300000")), h("etag", "\"a\"".into())], body: body[from..].to_vec(), delay: Duration::ZERO }
            }
            // Announces more than it sends.
            None => Reply { status: 200, headers: vec![h("content-length", "300000".into()), h("etag", "\"a\"".into())], body: body[..100_000].to_vec(), delay: Duration::ZERO },
        }
    }));
    let c = srv.client();
    let path = std::env::temp_dir().join(format!("lean-h2-download-{}", std::process::id()));
    let mut d = Download { request: Request::get(srv.url("/f")), path: path.clone(), resume: None };
    let e = c.download(&d, |_| true).unwrap_err();
    assert_ne!(e.error, NetError::Cancelled);
    let at = e.resume.unwrap();
    assert!(at.received > 0 && at.received <= 100_000);
    d.resume = Some(at);
    let done = c.download(&d, |_| true).unwrap();
    assert!(done.resumed && done.bytes == 300_000);
    assert_eq!(std::fs::read(&path).unwrap(), pattern(300_000));
    std::fs::remove_file(path).unwrap();
}

// ------------------------------------------------------------------ proxies, DNS over HTTPS

#[test]
fn https_goes_through_proxies_as_h2_and_as_http1() {
    for scheme in ["http", "socks5"] {
        let p = proxy_support::start(Some("me:secret"));
        let (two, one) = (start(Config::h2(|_| Reply::ok(b"two"))), start(Config::h1_only(|_| Reply::ok(b"one"))));
        let c = two.client_with(p.client_config(scheme, "me:secret@"));
        let url = |s: &Server, host: &str| format!("https://{host}:{}/", s.port);
        for _ in 0..3 {
            let f = c.fetch_detailed(&Request::get(url(&two, "a.test"))).unwrap();
            assert_eq!((f.protocol, f.response.body.as_slice(), f.address_space), (NetProtocol::Http2, &b"two"[..], None));
        }
        let word = if scheme == "http" { "CONNECT" } else { "SOCKS" };
        assert_eq!(p.log(), [format!("{word} a.test:{}", two.port)], "one tunnel for all");
        // A page may not go to private addresses, but the proxy itself may be on one.
        let mut r = Request::get(url(&two, "a.test"));
        r.addresses = lean_net::AddressPolicy::AtLeast(lean_net::AddressSpace::Public);
        assert_eq!(c.fetch(&r).unwrap().status, 200);
        c.fetch(&Request::get(url(&two, "direct.test"))).unwrap();
        assert_eq!(p.log().len(), 1);
        let e = c.fetch(&Request::get(url(&two, "refused.test"))).unwrap_err();
        assert!(matches!(&e, NetError::Connect(m) if m.starts_with("proxy ")), "{e:?}");

        let c = one.client_with(p.client_config(scheme, "me:secret@"));
        for _ in 0..2 {
            assert_eq!(c.fetch_detailed(&Request::get(url(&one, "b.test"))).unwrap().protocol, NetProtocol::Http1);
        }
        assert_eq!((c.stats().alpn_http1, p.log().len()), (1, 3));
        // Without HTTP/2 the tunnel is made by the other path.
        let c = one.client_with(ClientConfig { http2: false, ..p.client_config(scheme, "me:secret@") });
        assert_eq!(c.fetch(&Request::get(url(&one, "b.test"))).unwrap().body, b"one");
        for http2 in [true, false] {
            let c = one.client_with(ClientConfig { http2, ..p.client_config(scheme, "me:wrong@") });
            assert!(c.fetch(&Request::get(url(&one, "b.test"))).unwrap_err().is_proxy_auth());
            assert_eq!(c.live_connections(), 0);
        }
    }
}

/// Answers `<name>.test` with 127.0.0.1 (A) and nothing (AAAA); `none.test` does not exist,
/// `broken.test` fails.
fn dns(s: &Seen) -> Reply {
    assert_eq!((s.method.as_str(), header(s, "content-type"), header(s, "cookie")), ("POST", Some("application/dns-message"), None));
    let q = &s.body;
    assert_eq!(q.len() % 128, 0);
    let end = 12 + q[12..].iter().position(|b| *b == 0).unwrap() + 5;
    let is_a = q[end - 3] == 1;
    let has = |n: &[u8]| q.windows(n.len()).any(|w| w == n);
    let mut m = q[..end].to_vec();
    m[2..12].copy_from_slice(&[0x81, 0x80, 0, 1, 0, 0, 0, 0, 0, 0]);
    if has(b"none") {
        m[3] = 0x83;
    } else if has(b"broken") {
        m[3] = 0x82;
    } else if is_a {
        m[7] = 1;
        m.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 1, 0, 0, 4, 127, 0, 0, 1]);
    }
    Reply { headers: vec![("content-type".into(), "application/dns-message".into())], ..Reply::ok(&m) }
}

#[test]
fn names_are_resolved_over_https_when_asked_to() {
    use lean_net::{AddressPolicy, AddressSpace, DohConfig};
    let (web, server) = (start(Config::h2(|_| Reply::ok(b"hi"))), start(Config::h2(dns)));
    let doh = |url: String, fallback_to_system| {
        Some(DohConfig { bootstrap: vec!["127.0.0.1".parse().unwrap()], fallback_to_system, timeout: Duration::from_secs(2), ..DohConfig::new(url) })
    };
    let config = |doh| ClientConfig { test_root_certs: vec![web.cert_der.clone(), server.cert_der.clone()], cache_budget_bytes: 0, doh, ..ClientConfig::default() };
    let c = Client::new(config(doh(server.url("/dns-query"), false)));
    let get = |c: &Client, host: &str| c.fetch(&Request::get(format!("https://{host}:{}/", web.port)));
    for _ in 0..2 {
        assert_eq!(get(&c, "a.test").unwrap().body, b"hi");
    }
    assert_eq!(server.requests.load(Ordering::SeqCst), 2, "A and AAAA, once");
    get(&c, "b.test").unwrap();
    assert_eq!((server.requests.load(Ordering::SeqCst), server.accepted.load(Ordering::SeqCst)), (4, 1));

    // The address it names is subject to the same rules as any other.
    let mut r = Request::get(format!("https://direct.test:{}/", web.port));
    r.addresses = AddressPolicy::AtLeast(AddressSpace::Public);
    assert!(matches!(c.fetch(&r), Err(NetError::Blocked(_))));

    let asked = server.requests.load(Ordering::SeqCst);
    for _ in 0..3 {
        assert!(matches!(get(&c, "none.test"), Err(NetError::Dns(_))));
    }
    assert!(server.requests.load(Ordering::SeqCst) <= asked + 2, "a missing name is remembered");
    let e = get(&c, "broken.test").unwrap_err();
    assert!(matches!(&e, NetError::Dns(m) if m.contains("DNS error 2")), "{e:?}");
    // Not for the DNS server: this machine.
    let asked = server.requests.load(Ordering::SeqCst);
    get(&c, "localhost").unwrap();
    assert_eq!(server.requests.load(Ordering::SeqCst), asked);

    // A server that is not there: an error, or the system if allowed (which knows that `.invalid` does not exist).
    let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let e = get(&Client::new(config(doh(format!("https://localhost:{dead}/"), false))), "a.test").unwrap_err();
    assert!(matches!(&e, NetError::Dns(m) if m.contains("over HTTPS")), "{e:?}");
    let e = get(&Client::new(config(doh(format!("https://localhost:{dead}/"), true))), "a.invalid").unwrap_err();
    assert!(matches!(&e, NetError::Dns(m) if !m.contains("over HTTPS")), "{e:?}");
}

#[test]
fn h2_sends_the_selected_user_agent() {
    let srv = start(Config::h2(|s| Reply::ok(header(s, "user-agent").unwrap_or_default().as_bytes())));
    let agent = lean_net::UserAgent::Safari.header();
    let client = srv.client_with(ClientConfig { user_agent: agent.clone(), ..ClientConfig::default() });
    let fetched = client.fetch_detailed(&Request::get(srv.url("/"))).unwrap();
    assert_eq!(fetched.protocol, NetProtocol::Http2);
    assert_eq!(fetched.response.body, agent.as_bytes());
}

#[test]
fn only_the_chrome_identity_sends_client_hints() {
    let srv = start(Config::h2(|s| {
        let of = |n| header(s, n).unwrap_or("-").to_owned();
        Reply::ok([of("sec-ch-ua"), of("sec-ch-ua-mobile"), of("sec-ch-ua-platform")].join("|").as_bytes())
    }));
    let brands = "\"Chromium\";v=\"160\", \"Google Chrome\";v=\"160\", \"Not)A;Brand\";v=\"99\"|?0|\"macOS\"";
    for (agent, sent) in [(lean_net::UserAgent::Chrome, brands), (lean_net::UserAgent::Safari, "-|-|-"), (lean_net::UserAgent::Leanium, "-|-|-")] {
        let client = srv.client_with(ClientConfig { user_agent: agent.header(), ..ClientConfig::default() });
        let text = |request: Request| String::from_utf8(client.fetch(&request).unwrap().body).unwrap();
        assert_eq!(text(Request::get(srv.url("/"))), sent, "{agent:?}");
        // The hints follow the header that is sent, and no preflight has them.
        let mut other = Request::get(srv.url("/other"));
        other.headers.push(("User-Agent".into(), "Other/1".into()));
        assert_eq!(text(other), "-|-|-");
        let mut preflight = Request::get(srv.url("/preflight"));
        preflight.method = "OPTIONS".into();
        preflight.headers.push(("Access-Control-Request-Method".into(), "PUT".into()));
        assert_eq!(text(preflight), "-|-|-");
    }
}
