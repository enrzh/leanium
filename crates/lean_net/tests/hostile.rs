//! Hostile servers: decompression bombs, slow heads and bodies, redirect games, and HTTP/2 floods
//! (raw frames over TLS). Nothing here may panic or hang, and memory stays bounded: the tests
//! run one at a time and watch the resident size of the process while the attack is under way.

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;
use lean_net::{Client, ClientConfig, EarlyHints, NetError, Request};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Runs `f` and returns its result and how far the resident size of the process rose above its
/// starting point at the highest, sampled every 5 ms.
fn watched<R>(f: impl FnOnce() -> R) -> (R, u64) {
    let base = lean_sys::memory().resident_bytes;
    let stop = Arc::new(AtomicBool::new(false));
    let peak = Arc::new(std::sync::atomic::AtomicU64::new(base));
    let (s2, p2) = (stop.clone(), peak.clone());
    let sampler = std::thread::spawn(move || {
        while !s2.load(Ordering::Relaxed) {
            p2.fetch_max(lean_sys::memory().resident_bytes, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let r = f();
    stop.store(true, Ordering::Relaxed);
    sampler.join().unwrap();
    (r, peak.load(Ordering::Relaxed).saturating_sub(base))
}

const MIB: u64 = 1 << 20;

fn config() -> ClientConfig {
    ClientConfig { cache_budget_bytes: 0, read_timeout: Some(Duration::from_secs(5)), default_timeout: Some(Duration::from_secs(20)), ..ClientConfig::default() }
}

fn still_works(c: &Client) {
    let ok = serve(|_| http(200, &[], b"fine"));
    assert_eq!(c.fetch(&Request::get(ok.url("/"))).unwrap().body, b"fine");
}

/// A server that answers every request with `head` and then whatever `body` writes.
fn raw_server(body: impl Fn(&mut std::net::TcpStream) + Send + Sync + 'static) -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    let body = Arc::new(body);
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let body = body.clone();
            std::thread::spawn(move || {
                let mut s = s;
                s.set_write_timeout(Some(Duration::from_secs(20))).ok();
                let _ = s.read(&mut [0; 8192]);
                body(&mut s);
            });
        }
    });
    url
}

// ---------------------------------------------------------------- decompression

fn zeros_brotli(n: usize) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut w = brotli::CompressorWriter::new(&mut out, 64 * 1024, 1, 22);
        let chunk = vec![0u8; 1 << 20];
        for _ in 0..n / chunk.len() {
            w.write_all(&chunk).unwrap();
        }
    }
    out
}

fn zeros_gzip(n: usize, layers: usize) -> Vec<u8> {
    let mut data = Vec::new();
    {
        let mut w = flate2::write::GzEncoder::new(&mut data, flate2::Compression::fast());
        let chunk = vec![0u8; 1 << 20];
        for _ in 0..n / chunk.len() {
            w.write_all(&chunk).unwrap();
        }
    }
    for _ in 1..layers {
        let mut next = Vec::new();
        let mut w = flate2::write::GzEncoder::new(&mut next, flate2::Compression::fast());
        w.write_all(&data).unwrap();
        w.finish().unwrap();
        data = next;
    }
    data
}

#[test]
fn compression_bombs_are_stopped_with_bounded_memory() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let bombs: Vec<(&str, &str, Vec<u8>)> = vec![
        ("brotli 400 MiB of zeros", "br", zeros_brotli(400 << 20)),
        ("gzip 400 MiB of zeros", "gzip", zeros_gzip(400 << 20, 1)),
        ("gzip inside gzip (2 layers)", "gzip, gzip", zeros_gzip(400 << 20, 2)),
    ];
    for (name, enc, body) in bombs {
        let srv = serve({
            let (enc, body) = (enc.to_string(), body.clone());
            move |_| http(200, &[("Content-Encoding", &enc), ("Content-Type", "text/plain")], &body)
        });
        let c = Client::new(config());
        // Streaming, so that the size of the answer is not what the memory is made of.
        let t = Instant::now();
        let (r, rise) = watched(|| {
            let mut seen = 0usize;
            let r = c.fetch_streaming(&Request::get(srv.url("/")), |_, _| true, |d| {
                seen += d.len();
                true
            });
            (r, seen)
        });
        let ((r, seen), took) = (r, t.elapsed());
        assert!(r.is_err(), "{name}: {} bytes came through", seen);
        assert!(seen < 300 << 20, "{name}: {seen} bytes were handed on");
        assert!(rise < 96 * MIB, "{name}: resident size rose by {} MiB", rise / MIB);
        assert!(took < Duration::from_secs(10), "{name}: {took:?}");
        still_works(&c);
    }
}

#[test]
fn six_stacked_content_encodings_are_refused() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let body = zeros_gzip(1 << 20, 6);
    let srv = serve(move |_| http(200, &[("Content-Encoding", "gzip, gzip, gzip, gzip, gzip, gzip")], &body));
    let c = Client::new(config());
    assert!(c.fetch(&Request::get(srv.url("/"))).is_err());
    still_works(&c);
    // A lying Content-Encoding on plain bytes, and a truncated stream, are errors, not hangs.
    let srv = serve(|_| http(200, &[("Content-Encoding", "gzip")], b"this is not gzip"));
    assert!(c.fetch(&Request::get(srv.url("/"))).is_err());
    let mut cut = zeros_gzip(1 << 20, 1);
    cut.truncate(cut.len() / 2);
    let srv = serve(move |_| http(200, &[("Content-Encoding", "gzip")], &cut));
    assert!(c.fetch(&Request::get(srv.url("/"))).is_err());
    let srv = serve(|_| http(200, &[("Content-Encoding", "zstd")], b"\x28\xb5\x2f\xfd"));
    // Not offered in Accept-Encoding, so not decoded: an unknown encoding is an error, never raw bytes.
    assert!(c.fetch(&Request::get(srv.url("/"))).is_err());
    still_works(&c);
}

// ---------------------------------------------------------------- slow servers

#[test]
fn slow_heads_and_slow_bodies_end_by_their_timeouts() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    // A head that is never finished: one byte every 80 ms.
    let url = raw_server(|s| {
        for b in b"HTTP/1.1 200 OK\r\nX-Slow: ".iter().chain(std::iter::repeat(&b'a').take(10_000)) {
            if s.write_all(&[*b]).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    });
    let c = Client::new(ClientConfig { read_timeout: Some(Duration::from_millis(500)), ..config() });
    let t = Instant::now();
    let r = c.fetch(&Request::get(&url));
    assert!(matches!(r, Err(NetError::Timeout)), "{r:?}");
    assert!(t.elapsed() < Duration::from_secs(3), "slow head took {:?}", t.elapsed());

    // A body that drips: faster than the idle limit, slower than the whole.
    let url = raw_server(|s| {
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100000\r\n\r\n");
        for _ in 0..100_000 {
            if s.write_all(b"x").is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(60));
        }
    });
    let mut req = Request::get(&url);
    req.timeout = Some(Duration::from_millis(700));
    let t = Instant::now();
    let r = c.fetch(&req);
    assert!(matches!(r, Err(NetError::Timeout)), "{r:?}");
    assert!(t.elapsed() < Duration::from_secs(3), "slow body took {:?}", t.elapsed());
    still_works(&c);
}

// ---------------------------------------------------------------- redirects and interim heads

#[test]
fn redirect_games_end_in_errors() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let c = Client::new(config());
    let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    // A fresh URL every time: only the hop limit can stop it.
    let n2 = counter.clone();
    let srv = serve(move |r| {
        let n = n2.fetch_add(1, Ordering::SeqCst);
        let _ = &r.path;
        http(302, &[("Location", &format!("/next?{n}"))], b"")
    });
    let r = c.fetch(&Request::get(srv.url("/")));
    assert!(matches!(r, Err(NetError::TooManyRedirects)), "{r:?}");
    assert!(counter.load(Ordering::SeqCst) <= 21, "{} hops", counter.load(Ordering::SeqCst));
    // Itself, and two that point at each other.
    let srv = serve(|_| http(301, &[("Location", "/")], b""));
    assert!(matches!(c.fetch(&Request::get(srv.url("/"))), Err(NetError::TooManyRedirects)));
    let srv = serve(|r| http(302, &[("Location", if r.path == "/a" { "/b" } else { "/a" })], b""));
    assert!(matches!(c.fetch(&Request::get(srv.url("/a"))), Err(NetError::TooManyRedirects)));
    // A 100 KB Location, a location with another scheme, one that is not a URL at all.
    let long = format!("/{}", "a".repeat(100_000));
    let srv = serve(move |_| http(302, &[("Location", &long)], b""));
    assert!(c.fetch(&Request::get(srv.url("/"))).is_err());
    for loc in ["javascript:alert(1)", "file:///etc/passwd", "http://[::1", "ftp://x/"] {
        let srv = serve(move |_| http(302, &[("Location", loc)], b""));
        assert!(c.fetch(&Request::get(srv.url("/"))).is_err(), "{loc}");
    }
    still_works(&c);
}

#[test]
fn an_endless_run_of_early_hints_is_bounded() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let url = raw_server(|s| {
        let hint = b"HTTP/1.1 103 Early Hints\r\nLink: </x.css>; rel=preload\r\n\r\n";
        for _ in 0..20_000 {
            if s.write_all(hint).is_err() {
                return;
            }
        }
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
    });
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c2 = calls.clone();
    let mut req = Request::get(&url);
    req.early_hints = Some(EarlyHints(Arc::new(move |_| {
        c2.fetch_add(1, Ordering::SeqCst);
    })));
    let c = Client::new(config());
    let (r, rise) = watched(|| c.fetch(&req));
    // Whether ureq finishes or refuses is its business; the callback was not flooded and memory stayed small.
    let _ = r;
    assert!(calls.load(Ordering::SeqCst) <= 8, "{} callbacks", calls.load(Ordering::SeqCst));
    assert!(rise < 64 * MIB, "{} MiB", rise / MIB);
    still_works(&c);
}

// ---------------------------------------------------------------- HTTP/2 floods

fn frame(ty: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut v = vec![(payload.len() >> 16) as u8, (payload.len() >> 8) as u8, payload.len() as u8, ty, flags];
    v.extend_from_slice(&stream.to_be_bytes());
    v.extend_from_slice(payload);
    v
}

#[derive(Clone, Copy, Debug)]
enum Attack {
    /// A valid answer (control: the server itself works).
    Fine,
    SettingsFlood,
    PingFlood,
    RstFlood,
    WindowUpdateFlood,
    EmptyDataFlood,
    ContinuationFlood,
    /// A header block of tiny CONTINUATION frames that never ends.
    TinyContinuationFlood,
    HugeFrame,
    /// Valid head, then the connection goes silent (the request timeout has to end it).
    Silence,
}

/// An HTTP/2 server speaking raw frames. Returns the origin and the certificate.
fn h2_attacker(attack: Attack) -> (String, Vec<u8>) {
    let ck = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let cert = ck.cert.der().to_vec();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(ck.signing_key.serialize_der()));
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(cert.clone())], key)
        .unwrap();
    tls.alpn_protocols = vec![b"h2".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(l.local_addr().unwrap().port()).unwrap();
            loop {
                let Ok((sock, _)) = l.accept().await else { continue };
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(sock).await else { return };
                    let _ = tokio::time::timeout(Duration::from_secs(25), serve_attack(&mut tls, attack)).await;
                });
            }
        });
    });
    let port = rx.recv().unwrap();
    (format!("https://localhost:{port}"), cert)
}

async fn serve_attack(tls: &mut tokio_rustls::server::TlsStream<tokio::net::TcpStream>, attack: Attack) {
    // Our SETTINGS first, then wait for the request (HEADERS on stream 1).
    if tls.write_all(&frame(4, 0, 0, &[])).await.is_err() {
        return;
    }
    let mut preface = [0u8; 24];
    if tls.read_exact(&mut preface).await.is_err() {
        return;
    }
    loop {
        let mut h = [0u8; 9];
        if tls.read_exact(&mut h).await.is_err() {
            return;
        }
        let len = (usize::from(h[0]) << 16) | (usize::from(h[1]) << 8) | usize::from(h[2]);
        let mut payload = vec![0u8; len];
        if tls.read_exact(&mut payload).await.is_err() {
            return;
        }
        match h[3] {
            4 if h[4] & 1 == 0 => {
                let _ = tls.write_all(&frame(4, 1, 0, &[])).await;
            }
            1 => break,
            _ => {}
        }
    }
    let status_ok = [0x88u8]; // :status 200 (static table index 8)
    let mut out: Vec<u8> = Vec::new();
    match attack {
        Attack::Fine => {
            out.extend(frame(1, 4, 1, &status_ok));
            out.extend(frame(0, 1, 1, b"fine"));
        }
        Attack::SettingsFlood => (0..300_000).for_each(|_| out.extend(frame(4, 0, 0, &[]))),
        Attack::PingFlood => (0..300_000).for_each(|_| out.extend(frame(6, 0, 0, &[0; 8]))),
        Attack::RstFlood => (0..300_000).for_each(|_| out.extend(frame(3, 0, 1, &8u32.to_be_bytes()))),
        Attack::WindowUpdateFlood => (0..300_000).for_each(|_| out.extend(frame(8, 0, 0, &1u32.to_be_bytes()))),
        Attack::EmptyDataFlood => {
            out.extend(frame(1, 4, 1, &status_ok));
            (0..1_000_000).for_each(|_| out.extend(frame(0, 0, 1, &[])));
        }
        Attack::ContinuationFlood => {
            out.extend(frame(1, 0, 1, &status_ok));
            // Streamed (the server lives in this process; its own buffer must not count as the client's memory).
            let _ = tls.write_all(&out).await;
            out.clear();
            let big = frame(9, 0, 1, &vec![0u8; 16_384]);
            for _ in 0..4_000 {
                if tls.write_all(&big).await.is_err() {
                    break;
                }
            }
        }
        Attack::TinyContinuationFlood => {
            out.extend(frame(1, 0, 1, &status_ok));
            (0..200_000).for_each(|_| out.extend(frame(9, 0, 1, &[0])));
        }
        Attack::HugeFrame => out.extend(frame_header_only(0, 0, 1, 16_000_000)),
        Attack::Silence => out.extend(frame(1, 4, 1, &status_ok)),
    }
    // Written in pieces so that a client that hangs up does not leave this task stuck for long.
    for chunk in out.chunks(256 * 1024) {
        if tls.write_all(chunk).await.is_err() {
            return;
        }
    }
    let _ = tls.flush().await;
    // Keep the connection open and read until the client leaves.
    let mut sink = [0u8; 4096];
    while let Ok(n) = tls.read(&mut sink).await {
        if n == 0 {
            break;
        }
    }
}

fn frame_header_only(ty: u8, flags: u8, stream: u32, len: usize) -> Vec<u8> {
    let mut v = vec![(len >> 16) as u8, (len >> 8) as u8, len as u8, ty, flags];
    v.extend_from_slice(&stream.to_be_bytes());
    v
}

fn h2_client(cert: &[u8]) -> Client {
    Client::new(ClientConfig { test_root_certs: vec![cert.to_vec()], read_timeout: Some(Duration::from_secs(3)), default_timeout: Some(Duration::from_secs(8)), ..config() })
}

#[test]
fn http2_floods_end_the_connection_without_panic_hang_or_memory() {
    let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    // Control: the raw server really can answer.
    let (origin, cert) = h2_attacker(Attack::Fine);
    let c = h2_client(&cert);
    let r = c.fetch(&Request::get(format!("{origin}/"))).unwrap();
    assert_eq!((r.status, r.body.as_slice()), (200, b"fine".as_slice()));

    for attack in [
        Attack::SettingsFlood,
        Attack::PingFlood,
        Attack::RstFlood,
        Attack::WindowUpdateFlood,
        Attack::EmptyDataFlood,
        Attack::ContinuationFlood,
        Attack::TinyContinuationFlood,
        Attack::HugeFrame,
        Attack::Silence,
    ] {
        let (origin, cert) = h2_attacker(attack);
        let c = h2_client(&cert);
        let t = Instant::now();
        let (r, rise) = watched(|| c.fetch(&Request::get(format!("{origin}/"))));
        let took = t.elapsed();
        assert!(r.is_err(), "{attack:?}: {r:?}");
        assert!(took < Duration::from_secs(10), "{attack:?}: {took:?}");
        assert!(rise < 64 * MIB, "{attack:?}: resident size rose by {} MiB", rise / MIB);
        // The client carries on: a new request on a new connection to a good server.
        let (good, gcert) = h2_attacker(Attack::Fine);
        let c2 = Client::new(ClientConfig { test_root_certs: vec![cert.clone(), gcert], ..config() });
        assert_eq!(c2.fetch(&Request::get(format!("{good}/"))).unwrap().body, b"fine", "{attack:?}");
        still_works(&c);
    }
}
