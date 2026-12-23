//! Heap bytes per in-flight request, idle HTTP/1.1 connection (plain and TLS), HTTP/2 connection
//! (1 and 50 streams) and WebSocket, measured with a counting allocator (this example only).
//! The servers run in child processes (this binary, `serve <kind>`), so only the client is counted.
//!
//!   cargo run --release -p lean_net --example memprobe
//!
//! "live" is bytes allocated and not yet freed by the whole process (all threads); thread stacks
//! are not heap and are listed separately in the table of contents of `lean_net`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use bytes::Bytes;
use lean_net::{Client, ClientConfig, IdleTimeout, Request, WsEvent, WsRequest};

#[cfg(feature = "http3")]
#[path = "../tests/h3_support/mod.rs"]
mod h3_support;

/// HTTP/3: the first connection (socket and configuration included), one more, and streams.
#[cfg(feature = "http3")]
fn http3() {
    let (a, b) = (spawn_server("h3"), spawn_server("h3"));
    let c = Arc::new(Client::new(ClientConfig {
        test_root_certs: vec![a.cert.clone(), b.cert.clone()],
        test_resolver: Some(Arc::new(|_, port| Some(vec![([127, 0, 0, 1], port).into()]))),
        cache_budget_bytes: 0,
        ..ClientConfig::default()
    }));
    let small = |s: &Srv| c.fetch_detailed(&Request::get(s.url(true, "/small"))).unwrap().protocol;
    (small(&a), small(&b));
    c.trim_idle(lean_mem::MemoryPressure::Critical);
    settle();
    let mut last = live();
    let mut step = |label: &str, per: usize| {
        settle();
        report(label, live().saturating_sub(last), per);
        last = live();
    };
    assert_eq!(small(&a), lean_net::NetProtocol::Http3);
    step("HTTP/3: first connection, idle (TLS set-up, socket)", 1);
    small(&b);
    step("HTTP/3: second connection, idle", 1);
    c.trim_idle(lean_mem::MemoryPressure::Critical);
    settle();
    report("HTTP/3: one stream in flight, connection included", in_flight(&c, &a.url(true, "/hang"), 1), 1);
    report("HTTP/3: 50 streams in flight, connection included", in_flight(&c, &a.url(true, "/hang"), 50), 50);
}

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = System.alloc(l);
        if !p.is_null() {
            LIVE.fetch_add(l.size(), Ordering::Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        System.dealloc(p, l);
        LIVE.fetch_sub(l.size(), Ordering::Relaxed);
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = System.alloc_zeroed(l);
        if !p.is_null() {
            LIVE.fetch_add(l.size(), Ordering::Relaxed);
        }
        p
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        let q = System.realloc(p, l, n);
        if !q.is_null() {
            LIVE.fetch_add(n, Ordering::Relaxed);
            LIVE.fetch_sub(l.size(), Ordering::Relaxed);
        }
        q
    }
}

#[global_allocator]
static A: Counting = Counting;

fn live() -> usize {
    LIVE.load(Ordering::Relaxed)
}

fn settle() {
    std::thread::sleep(Duration::from_millis(1800));
}

fn kib(b: usize) -> f64 {
    b as f64 / 1024.0
}

// ------------------------------------------------------------ servers (child processes)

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
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999u32),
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
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

/// A plain connection: HTTP/1.1 (`/small` answers 2 KiB, `/hold` sends a head and one byte and
/// then nothing) or, if the request is an upgrade, a WebSocket that stays quiet.
fn plain_conn(mut s: TcpStream) {
    let mut buf = Vec::new();
    loop {
        let end = loop {
            if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break p;
            }
            let mut tmp = [0u8; 4096];
            match s.read(&mut tmp) {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
            }
        };
        let head = String::from_utf8_lossy(&buf[..end]).to_string();
        buf.drain(..end + 4);
        if let Some(k) = head.lines().find_map(|l| l.strip_prefix("Sec-WebSocket-Key: ")) {
            let acc = base64::engine::general_purpose::STANDARD.encode(sha1(format!("{k}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes()));
            let _ = write!(s, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {acc}\r\n\r\n");
            let _ = s.read(&mut [0u8; 16]); // quiet until the client goes
            return;
        }
        let path = head.split(' ').nth(1).unwrap_or("/").to_string();
        if path.starts_with("/hold") {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 100000\r\n\r\nx");
            std::thread::sleep(Duration::from_secs(3600));
            return;
        }
        let mut out = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2048\r\n\r\n".to_vec();
        out.extend_from_slice(&[b'a'; 2048]);
        if s.write_all(&out).is_err() {
            return;
        }
    }
}

fn serve_plain() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    println!("{} -", l.local_addr().unwrap().port());
    for s in l.incoming().flatten() {
        std::thread::spawn(move || plain_conn(s));
    }
}

fn serve_tls(h2only: bool) {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let ck = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
        let der = ck.cert.der().to_vec();
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(ck.signing_key.serialize_der()));
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![rustls::pki_types::CertificateDer::from(der.clone())], key)
            .unwrap();
        tls.alpn_protocols = if h2only { vec![b"h2".to_vec(), b"http/1.1".to_vec()] } else { vec![b"http/1.1".to_vec()] };
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hex: String = der.iter().map(|b| format!("{b:02x}")).collect();
        println!("{} {}", l.local_addr().unwrap().port(), hex);
        loop {
            let Ok((sock, _)) = l.accept().await else { continue };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let Ok(mut tls) = acceptor.accept(sock).await else { return };
                if tls.get_ref().1.alpn_protocol() != Some(b"h2".as_slice()) {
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
                        let hold = head.split(' ').nth(1).unwrap_or("/").starts_with("/hold");
                        let mut out = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2048\r\n\r\n".to_vec();
                        if hold {
                            out = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 100000\r\n\r\nx".to_vec();
                        } else {
                            out.extend_from_slice(&[b'a'; 2048]);
                        }
                        if tls.write_all(&out).await.is_err() {
                            return;
                        }
                        if hold {
                            tokio::time::sleep(Duration::from_secs(3600)).await;
                            return;
                        }
                    }
                }
                let mut b = h2::server::Builder::new();
                b.initial_window_size(1 << 20);
                let Ok(mut conn) = b.handshake::<_, Bytes>(tls).await else { return };
                while let Some(Ok((req, mut respond))) = conn.accept().await {
                    tokio::spawn(async move {
                        let hold = req.uri().path().starts_with("/hold");
                        let resp = http::Response::builder().status(200).header("content-type", "text/plain").body(()).unwrap();
                        let Ok(mut send) = respond.send_response(resp, false) else { return };
                        if hold {
                            let _ = send.send_data(Bytes::from_static(b"x"), false);
                            tokio::time::sleep(Duration::from_secs(3600)).await;
                        } else {
                            let _ = send.send_data(Bytes::from(vec![b'a'; 2048]), true);
                        }
                    });
                }
            });
        }
    });
}

struct Srv {
    child: Child,
    port: u16,
    cert: Vec<u8>,
}

impl Drop for Srv {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_server(kind: &str) -> Srv {
    let mut child = Command::new(std::env::current_exe().unwrap()).args(["serve", kind]).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let mut it = line.trim().split(' ');
    let port = it.next().unwrap().parse().unwrap();
    let hex = it.next().unwrap_or("-");
    let cert = if hex == "-" { Vec::new() } else { (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect() };
    Srv { child, port, cert }
}

impl Srv {
    fn client(&self) -> Arc<Client> {
        Arc::new(Client::new(ClientConfig {
            test_root_certs: vec![self.cert.clone()],
            cache_budget_bytes: 0,
            max_connections_per_host: 64,
            ..ClientConfig::default()
        }))
    }
    fn url(&self, tls: bool, path: &str) -> String {
        if tls {
            format!("https://localhost:{}{path}", self.port)
        } else {
            format!("http://127.0.0.1:{}{path}", self.port)
        }
    }
}

// ------------------------------------------------------------ measurements

/// `n` requests to `/hold` in flight (each blocked in a read); returns heap bytes held by them.
fn in_flight(c: &Arc<Client>, url: &str, n: usize) -> usize {
    // One finished request first: the shared parts (runtime thread, TLS config, resolver) exist.
    c.fetch(&Request::get(url.replace("/hold", "/small").replace("/hang", "/small"))).unwrap();
    c.trim_idle(lean_mem::MemoryPressure::Critical);
    settle();
    let before = live();
    let (tx, rx) = std::sync::mpsc::channel();
    let cancels: Vec<_> = (0..n).map(|_| lean_net::CancelHandle::new()).collect();
    let hs: Vec<_> = cancels
        .iter()
        .enumerate()
        .map(|(i, cancel)| {
            let (c, u, tx, cancel) = (c.clone(), format!("{url}?{i}"), tx.clone(), cancel.clone());
            std::thread::spawn(move || {
                let mut req = Request::get(u);
                req.idle_timeout = IdleTimeout::Never;
                req.cancel = Some(cancel);
                let mut first = true;
                let _ = c.fetch_streaming(&req, |_, _| true, |_| {
                    if std::mem::take(&mut first) {
                        let _ = tx.send(());
                    }
                    true
                });
            })
        })
        .collect();
    for _ in 0..n {
        rx.recv_timeout(Duration::from_secs(20)).expect("response started");
    }
    settle();
    let during = live();
    for c in &cancels {
        c.cancel();
    }
    for h in hs {
        h.join().unwrap();
    }
    during.saturating_sub(before)
}

fn idle_conn(c: &Arc<Client>, url: &str, conns: usize) -> usize {
    let warm = Request::get(url.to_string());
    c.fetch(&warm).unwrap();
    c.trim_idle(lean_mem::MemoryPressure::Critical);
    settle();
    let before = live();
    // `conns` parallel requests leave `conns` idle connections behind (HTTP/1.1).
    let reqs: Vec<Request> = (0..conns).map(|i| Request::get(format!("{url}?{i}"))).collect();
    let _ = c.fetch_many(&reqs, conns);
    settle();
    live().saturating_sub(before)
}

fn report(label: &str, bytes: usize, per: usize) {
    println!("{label:<52} {:>9.1} KiB   ({:.1} KiB each)", kib(bytes), kib(bytes / per.max(1)));
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.first().map(String::as_str) == Some("serve") {
        match a.get(1).map(String::as_str) {
            Some("plain") => serve_plain(),
            Some("tls1") => serve_tls(false),
            #[cfg(feature = "http3")]
            Some("h3") => {
                let o = h3_support::start(h3_support::Opts::default());
                println!("{} {}", o.port, o.cert.iter().map(|b| format!("{b:02x}")).collect::<String>());
                std::thread::sleep(Duration::from_secs(3600));
            }
            _ => serve_tls(true),
        }
        return;
    }
    println!("heap bytes held by the client (counting allocator), measured after 1.8 s of quiet");
    let plain = spawn_server("plain");
    let tls1 = spawn_server("tls1");
    let tls2 = spawn_server("tls2");

    let before = live();
    let c = plain.client();
    report("Client::new (no connection)", live() - before, 1);
    drop(c);

    let c = plain.client();
    report("HTTP/1.1 plain: one request in flight (body read blocked)", in_flight(&c, &plain.url(false, "/hold"), 1), 1);
    let c = plain.client();
    report("HTTP/1.1 plain: 20 requests in flight", in_flight(&c, &plain.url(false, "/hold"), 20), 20);
    let c = plain.client();
    report("HTTP/1.1 plain: one idle connection", idle_conn(&c, &plain.url(false, "/small"), 1), 1);
    let c = plain.client();
    report("HTTP/1.1 plain: 6 idle connections", idle_conn(&c, &plain.url(false, "/small"), 6), 6);

    report("HTTP/1.1 TLS: one request in flight", in_flight(&tls1.client(), &tls1.url(true, "/hold"), 1), 1);
    report("HTTP/1.1 TLS: 20 requests in flight", in_flight(&tls1.client(), &tls1.url(true, "/hold"), 20), 20);
    report("HTTP/1.1 TLS: one idle connection", idle_conn(&tls1.client(), &tls1.url(true, "/small"), 1), 1);
    report("HTTP/1.1 TLS: 6 idle connections", idle_conn(&tls1.client(), &tls1.url(true, "/small"), 6), 6);

    // HTTP/2: the connection itself is what `h2 idle` shows; streams are on top of it.
    {
        let c = tls2.client();
        c.fetch(&Request::get(tls2.url(true, "/small"))).unwrap();
        c.trim_idle(lean_mem::MemoryPressure::Critical);
        settle();
        let b0 = live();
        c.fetch(&Request::get(tls2.url(true, "/small"))).unwrap();
        settle();
        report("HTTP/2: one idle connection (after 1 request)", live().saturating_sub(b0), 1);
    }
    report("HTTP/2: one stream in flight (connection existing)", in_flight(&tls2.client(), &tls2.url(true, "/hold"), 1), 1);
    report("HTTP/2: 50 streams in flight (connection existing)", in_flight(&tls2.client(), &tls2.url(true, "/hold"), 50), 50);

    #[cfg(feature = "http3")]
    http3();

    // WebSocket.
    {
        let c = plain.client();
        c.fetch(&Request::get(plain.url(false, "/small"))).unwrap();
        settle();
        let before = live();
        let mut r = WsRequest::new(format!("ws://127.0.0.1:{}/", plain.port));
        r.deflate = true;
        let ws = c.websocket(r, None).unwrap();
        loop {
            match ws.recv_timeout(Duration::from_secs(5)) {
                Some(WsEvent::Open { .. }) => break,
                Some(_) => {}
                None => panic!("no open"),
            }
        }
        settle();
        report("WebSocket: one idle open socket (runtime thread included)", live().saturating_sub(before), 1);
        let before = live();
        let more: Vec<_> = (0..10)
            .map(|_| {
                let w = c.websocket(WsRequest::new(format!("ws://127.0.0.1:{}/", plain.port)), None).unwrap();
                loop {
                    if let Some(WsEvent::Open { .. }) = w.recv_timeout(Duration::from_secs(5)) {
                        break;
                    }
                }
                w
            })
            .collect();
        settle();
        report("WebSocket: 10 more idle open sockets", live().saturating_sub(before), 10);
        drop(more);
        drop(ws);
    }
}
