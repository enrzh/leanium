//! Local, internet-free benchmark of the request path. The server runs in a child process
//! (this binary with `serve-h1` / `serve-h2`) so the client's RSS is its own.
//!
//!   cargo run --release -p lean_net --example localbench            (all modes, a few seconds)
//!   cargo run --release -p lean_net --example localbench -- warm h1|h2
//!   cargo run --release -p lean_net --example localbench -- par50 h1|h2
//!   cargo run --release -p lean_net --example localbench -- idle     (RSS with 6 idle hosts)
//!   cargo run --release -p lean_net --example localbench -- inflight (RSS per in-flight request)
//!
//! `/small` answers 1 KiB, `/med` 64 KiB, `/big` 4 MiB, `/slow` 256 B per 20 ms for 2 s.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use lean_net::{Client, ClientConfig, Request};

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn rss_kb() -> u64 {
    let out = Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap_or(0)
}

/// Physical footprint in KB (`footprint`): unlike RSS it does not count pages that were freed
/// but are still resident (macOS keeps those until the system wants them back).
fn footprint_kb() -> u64 {
    let out = Command::new("footprint").args(["-p", &std::process::id().to_string()]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let Some(i) = text.find("Footprint: ") else { return 0 };
    let mut it = text[i + 11..].split_whitespace();
    let n: f64 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
    match it.next() {
        Some("GB") => (n * 1024.0 * 1024.0) as u64,
        Some("MB") => (n * 1024.0) as u64,
        _ => n as u64,
    }
}

/// TCP sockets this process has open (`lsof`), servers excluded (they are other processes).
fn open_sockets() -> usize {
    let out = Command::new("lsof").args(["-a", "-p", &std::process::id().to_string(), "-iTCP", "-n", "-P"]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).lines().skip(1).count()
}

// ------------------------------------------------------------ servers

fn body_for(path: &str) -> Vec<u8> {
    if path.starts_with("/big") {
        vec![b'x'; 4 << 20]
    } else if path.starts_with("/med") {
        vec![b'm'; 64 << 10]
    } else {
        vec![b'a'; 1024]
    }
}

fn serve_h1() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    println!("{} -", l.local_addr().unwrap().port());
    for s in l.incoming().flatten() {
        std::thread::spawn(move || h1_conn(s));
    }
}

fn h1_conn(mut s: TcpStream) {
    s.set_nodelay(true).ok();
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
        let path = head.split(' ').nth(1).unwrap_or("/").to_string();
        if path == "/slow" {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 25600\r\n\r\n");
            for _ in 0..100 {
                std::thread::sleep(Duration::from_millis(20));
                if s.write_all(&[b's'; 256]).is_err() {
                    return;
                }
            }
            continue;
        }
        let body = body_for(&path);
        let mut out = format!("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
        out.extend_from_slice(&body);
        if s.write_all(&out).is_err() {
            return;
        }
    }
}

fn serve_h2() {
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
        tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hex: String = der.iter().map(|b| format!("{b:02x}")).collect();
        println!("{} {}", l.local_addr().unwrap().port(), hex);
        loop {
            let Ok((sock, _)) = l.accept().await else { continue };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(sock).await else { return };
                let mut b = h2::server::Builder::new();
                b.initial_window_size(1 << 20);
                let Ok(mut conn) = b.handshake::<_, Bytes>(tls).await else { return };
                while let Some(Ok((req, mut respond))) = conn.accept().await {
                    tokio::spawn(async move {
                        let path = req.uri().path().to_string();
                        let resp = http::Response::builder().status(200).header("content-type", "text/plain").body(()).unwrap();
                        let Ok(mut send) = respond.send_response(resp, false) else { return };
                        let (body, slow) = if path == "/slow" { (vec![b's'; 256], true) } else { (body_for(&path), false) };
                        let rounds = if slow { 100 } else { 1 };
                        for r in 0..rounds {
                            if slow {
                                tokio::time::sleep(Duration::from_millis(20)).await;
                            }
                            let mut sent = 0;
                            while sent < body.len() {
                                send.reserve_capacity(body.len() - sent);
                                let cap = match std::future::poll_fn(|cx| send.poll_capacity(cx)).await {
                                    Some(Ok(c)) => c,
                                    _ => return,
                                };
                                let n = cap.min(body.len() - sent);
                                let last = r + 1 == rounds && sent + n == body.len();
                                if send.send_data(Bytes::copy_from_slice(&body[sent..sent + n]), last).is_err() {
                                    return;
                                }
                                sent += n;
                            }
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

fn spawn_server(h2: bool) -> Srv {
    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe).arg(if h2 { "serve-h2" } else { "serve-h1" }).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let mut it = line.trim().split(' ');
    let port = it.next().unwrap().parse().unwrap();
    let hex = it.next().unwrap_or("-");
    let cert = if hex == "-" { Vec::new() } else { (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect() };
    Srv { child, port, cert }
}

impl Srv {
    fn url(&self, h2: bool, path: &str) -> String {
        if h2 {
            format!("https://localhost:{}{path}", self.port)
        } else {
            format!("http://127.0.0.1:{}{path}", self.port)
        }
    }
    fn client(&self) -> Client {
        Client::new(ClientConfig { test_root_certs: vec![self.cert.clone()], cache_budget_bytes: 0, ..ClientConfig::default() })
    }
}

// ------------------------------------------------------------ modes

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

fn warm(h2: bool) {
    let srv = spawn_server(h2);
    let c = srv.client();
    let url = srv.url(h2, "/small");
    for _ in 0..200 {
        c.fetch(&Request::get(url.clone())).unwrap();
    }
    let mut lat = Vec::new();
    for _ in 0..3000 {
        let t = Instant::now();
        c.fetch(&Request::get(url.clone())).unwrap();
        lat.push(ms(t.elapsed()) * 1000.0);
    }
    let mean = lat.iter().sum::<f64>() / lat.len() as f64;
    let med = median(&mut lat);
    let p95 = lat[lat.len() * 95 / 100];
    println!("warm {}: median {med:.0} us, mean {mean:.0} us, p95 {p95:.0} us (1 KiB body, {} conns)", if h2 { "h2" } else { "h1" }, c.stats().connections_opened);
}

fn big(h2: bool) {
    let srv = spawn_server(h2);
    let c = srv.client();
    let url = srv.url(h2, "/big");
    for _ in 0..3 {
        c.fetch(&Request::get(url.clone())).unwrap();
    }
    let mut t = Vec::new();
    for _ in 0..25 {
        let s = Instant::now();
        let r = c.fetch(&Request::get(url.clone())).unwrap();
        assert_eq!(r.body.len(), 4 << 20);
        t.push(ms(s.elapsed()));
    }
    let med = median(&mut t);
    println!("big {}: median {med:.2} ms for 4 MiB ({:.0} MB/s)", if h2 { "h2" } else { "h1" }, 4.0 / (med / 1000.0));
}

fn par50(h2: bool) {
    let srv = spawn_server(h2);
    let c = srv.client();
    let reqs: Vec<Request> = (0..50).map(|i| Request::get(srv.url(h2, &format!("/small?{i}")))).collect();
    for _ in 0..5 {
        c.fetch_many(&reqs, 50);
    }
    let mut t = Vec::new();
    for _ in 0..60 {
        let s = Instant::now();
        let out = c.fetch_many(&reqs, 50);
        assert!(out.iter().all(|r| r.is_ok()));
        t.push(ms(s.elapsed()));
    }
    let med = median(&mut t);
    println!("par50 {}: median {med:.2} ms, best {:.2} ms ({} conns opened)", if h2 { "h2" } else { "h1" }, t[0], c.stats().connections_opened);
}

fn inflight() {
    for h2 in [false, true] {
        let srv = spawn_server(h2);
        let c = Arc::new(srv.client());
        // Warm up allocator and TLS.
        c.fetch(&Request::get(srv.url(h2, "/small"))).unwrap();
        let before = rss_kb();
        let n = 6;
        let hs: Vec<_> = (0..n)
            .map(|_| {
                let (c, u) = (c.clone(), srv.url(h2, "/slow"));
                std::thread::spawn(move || c.fetch(&Request::get(u)).map(|r| r.body.len()))
            })
            .collect();
        std::thread::sleep(Duration::from_millis(800));
        let during = rss_kb();
        for h in hs {
            let _ = h.join();
        }
        println!(
            "inflight {}: RSS {before} KB -> {during} KB with {n} slow requests in flight ({} KB per request, thread stacks included)",
            if h2 { "h2" } else { "h1" },
            during.saturating_sub(before) / n
        );
    }
}

fn idle() {
    let hosts: usize = std::env::var("IDLE_HOSTS").ok().and_then(|v| v.parse().ok()).unwrap_or(6);
    let per: usize = std::env::var("IDLE_PER").ok().and_then(|v| v.parse().ok()).unwrap_or(2);
    let servers: Vec<Srv> = (0..hosts).map(|_| spawn_server(false)).collect();
    let c = Client::new(ClientConfig { cache_budget_bytes: 0, ..ClientConfig::default() });
    let before = rss_kb();
    let fp0 = footprint_kb();
    for s in &servers {
        // Two parallel requests per host so the pool holds two idle sockets each.
        let reqs: Vec<Request> = (0..per).map(|i| Request::get(s.url(false, &format!("/med?{i}")))).collect();
        c.fetch_many(&reqs, per);
    }
    println!("idle: footprint {fp0} KB at start, {} KB after {hosts} hosts x {per} connections ({} opened, {} sockets open); RSS {before} -> {} KB", footprint_kb(), c.stats().connections_opened, open_sockets(), rss_kb());
    let wait: u64 = std::env::var("IDLE_WAIT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    if wait > 0 {
        std::thread::sleep(Duration::from_millis(wait));
        lean_sys::release_free_memory();
        println!("idle: footprint {} KB, RSS {} KB after waiting {wait} ms (and release_free_memory), {} sockets open", footprint_kb(), rss_kb(), open_sockets());
    }
    trim_hook(&c);
    lean_sys::release_free_memory();
    verbose_footprint("after trim");
    println!("idle: footprint {} KB, RSS {} KB after trim (and release_free_memory), {} sockets open", footprint_kb(), rss_kb(), open_sockets());
}

fn verbose_footprint(tag: &str) {
    if std::env::var("IDLE_VERBOSE").is_ok() {
        let out = Command::new("footprint").args(["-p", &std::process::id().to_string()]).output().unwrap();
        println!("--- footprint {tag}\n{}", String::from_utf8_lossy(&out.stdout).lines().take(16).collect::<Vec<_>>().join("\n"));
    }
}

fn trim_hook(c: &Client) {
    verbose_footprint("before trim");
    let n = c.trim_idle(lean_mem::MemoryPressure::Critical);
    println!("idle: trim_idle(Critical) closed {n} connections");
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let mode = a.first().map(String::as_str).unwrap_or("all");
    let h2 = a.get(1).map(String::as_str) == Some("h2");
    match mode {
        "serve-h1" => serve_h1(),
        "serve-h2" => serve_h2(),
        "warm" => warm(h2),
        "par50" => par50(h2),
        "big" => big(h2),
        "idle" => idle(),
        "inflight" => inflight(),
        _ => {
            warm(false);
            warm(true);
            par50(false);
            par50(true);
            big(false);
            big(true);
            inflight();
            idle();
        }
    }
}
