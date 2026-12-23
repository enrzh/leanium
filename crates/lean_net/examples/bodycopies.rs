//! What does a response body cost on its way from the socket to the caller? One 12 MiB body, plain,
//! gzip and brotli, over HTTP/1.1 and HTTP/2, from the network, the memory cache and the disk
//! cache. Every row runs in a fresh process (so that the peak is the peak of that row alone); the
//! server runs in another one. A counting allocator sees the heap; pages (`PageVec`) are seen
//! through the process footprint, so both are listed.
//!
//!   cargo run --release -p lean_net --example bodycopies [-- rounds [only rows containing this]]
//!
//! Columns, all per MiB of body: `heap` = bytes the heap allocator handed out during the one
//! measured fetch; `heap-peak` = most heap live at once above what was live before; `peak` =
//! highest process footprint reached during it above what the process held before (heap and pages,
//! the cache's own copy included; `nan` when the earlier peak of the process was higher);
//! `ms`, `p25`, `min` = median, lower quartile and fastest of the fetch over `rounds` runs (network rows: a
//! new client each time). Machines that are busy make `ms` noisy; `p25` and `min` less so.
//! `BODYCOPIES_API=detailed` fetches with `fetch_detailed` instead of `fetch_shared`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use lean_net::{Client, ClientConfig, Profile, ProfileOptions, Request};

const BODY: usize = 12 << 20;

struct Counting;
static TOTAL: AtomicUsize = AtomicUsize::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grow(n: usize) {
    TOTAL.fetch_add(n, Ordering::Relaxed);
    let now = LIVE.fetch_add(n, Ordering::Relaxed) + n;
    PEAK.fetch_max(now, Ordering::Relaxed);
}

// SAFETY: forwards to the system allocator and only counts.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = System.alloc(l);
        if !p.is_null() {
            grow(l.size());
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
            grow(l.size());
        }
        p
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        let q = System.realloc(p, l, n);
        if !q.is_null() {
            LIVE.fetch_sub(l.size(), Ordering::Relaxed);
            grow(n);
        }
        q
    }
}

#[global_allocator]
static A: Counting = Counting;

fn footprint() -> u64 {
    let m = lean_sys::memory();
    m.footprint_bytes.unwrap_or(m.resident_bytes)
}

// ------------------------------------------------------------ the server (child process)

fn text(n: usize) -> Vec<u8> {
    let words = ["function", "return", "const", "div.container", "margin:0 auto", "padding", "href=\"/rust-lang/rust/blob/master/", "class=\"Box-row\"", "let", "await", "{", "}", ";"];
    let mut out = Vec::with_capacity(n + 64);
    let mut x = 0x9E37_79B9u32;
    while out.len() < n {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        out.extend_from_slice(words[(x >> 24) as usize % words.len()].as_bytes());
        out.push(if x >> 20 & 15 == 0 { b'\n' } else { b' ' });
        if x >> 12 & 7 == 0 {
            out.extend_from_slice((x >> 8 & 0xfff).to_string().as_bytes());
        }
    }
    out.truncate(n);
    out
}

struct Variants {
    plain: Vec<u8>,
    gzip: Vec<u8>,
    br: Vec<u8>,
}

fn variants() -> Variants {
    let plain = text(BODY);
    let mut g = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(6));
    g.write_all(&plain).unwrap();
    let gzip = g.finish().unwrap();
    let mut br = Vec::new();
    {
        let mut w = brotli::CompressorWriter::new(&mut br, 4096, 5, 22);
        w.write_all(&plain).unwrap();
    }
    Variants { plain, gzip, br }
}

/// Body and `Content-Encoding` for a path.
fn pick<'a>(v: &'a Variants, path: &str) -> (&'a [u8], Option<&'static str>) {
    if path.starts_with("/small") {
        (&v.plain[..2048], None)
    } else if path.starts_with("/gzip") {
        (&v.gzip, Some("gzip"))
    } else if path.starts_with("/br") {
        (&v.br, Some("br"))
    } else {
        (&v.plain, None)
    }
}

/// `/bin` is the plain body as `application/octet-stream`: the disk cache stores it as it is.
fn ctype(path: &str) -> &'static str {
    if path.starts_with("/bin") { "application/octet-stream" } else { "text/plain" }
}

fn serve() {
    let v = Arc::new(variants());
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let h1 = l.local_addr().unwrap().port();
    let v1 = v.clone();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let v = v1.clone();
            std::thread::spawn(move || {
                let mut s = s;
                let mut buf = [0u8; 4096];
                loop {
                    let Ok(n) = s.read(&mut buf) else { return };
                    if n == 0 {
                        return;
                    }
                    let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let path = head.split(' ').nth(1).unwrap_or("/").to_string();
                    let (body, enc) = pick(&v, &path);
                    let enc = enc.map(|e| format!("Content-Encoding: {e}\r\n")).unwrap_or_default();
                    let h = format!("HTTP/1.1 200 OK\r\nCache-Control: max-age=9999\r\nContent-Type: {}\r\n{enc}Content-Length: {}\r\n\r\n", ctype(&path), body.len());
                    if s.write_all(h.as_bytes()).is_err() || s.write_all(body).is_err() {
                        return;
                    }
                }
            });
        }
    });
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
        tls.alpn_protocols = vec![b"h2".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hex: String = der.iter().map(|b| format!("{b:02x}")).collect();
        println!("{h1} {} {hex}", l.local_addr().unwrap().port());
        loop {
            let Ok((sock, _)) = l.accept().await else { continue };
            let (acceptor, v) = (acceptor.clone(), v.clone());
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(sock).await else { return };
                let mut b = h2::server::Builder::new();
                b.initial_window_size(1 << 20);
                let Ok(mut conn) = b.handshake::<_, Bytes>(tls).await else { return };
                while let Some(Ok((req, mut respond))) = conn.accept().await {
                    let v = v.clone();
                    tokio::spawn(async move {
                        let (body, enc) = pick(&v, req.uri().path());
                        let mut r = http::Response::builder().status(200).header("content-type", ctype(req.uri().path())).header("cache-control", "max-age=9999").header("content-length", body.len());
                        if let Some(e) = enc {
                            r = r.header("content-encoding", e);
                        }
                        let Ok(mut send) = respond.send_response(r.body(()).unwrap(), false) else { return };
                        let mut at = 0;
                        while at < body.len() {
                            let want = (body.len() - at).min(1 << 16);
                            send.reserve_capacity(want);
                            let Some(Ok(got)) = std::future::poll_fn(|cx| send.poll_capacity(cx)).await else { return };
                            let n = got.min(want);
                            if n == 0 {
                                continue;
                            }
                            if send.send_data(Bytes::copy_from_slice(&body[at..at + n]), at + n == body.len()).is_err() {
                                return;
                            }
                            at += n;
                        }
                    });
                }
            });
        }
    });
}

// ------------------------------------------------------------ one row (child process)

struct Ports {
    h1: u16,
    h2: u16,
    cert: Vec<u8>,
}

fn client(p: &Ports, profile: Option<Profile>, cache: usize) -> Client {
    Client::new(ClientConfig { test_root_certs: vec![p.cert.clone()], cache_budget_bytes: cache, profile, ..ClientConfig::default() })
}

fn url(p: &Ports, proto: &str, path: &str) -> String {
    match proto {
        "h1" => format!("http://127.0.0.1:{}/{path}", p.h1),
        _ => format!("https://localhost:{}/{path}", p.h2),
    }
}

fn request(u: String) -> Request {
    let mut r = Request::get(u);
    r.cache_partition = Some("https://bench.example".into());
    r
}

// The one place that asks for a whole body; the old tree has only `fetch_detailed` (and
// `BODYCOPIES_API=detailed` asks the new one for it too, to compare like with like).
fn fetch_body(c: &Client, r: &Request) -> usize {
    if std::env::var_os("BODYCOPIES_API").is_some_and(|v| v == "detailed") {
        let f = c.fetch_detailed(r).unwrap();
        assert!(f.response.body.len() == BODY, "{}", f.response.body.len());
        return f.response.body.len();
    }
    let f = c.fetch_shared(r).unwrap();
    assert!(f.body.len() == BODY, "{}", f.body.len());
    f.body.len()
}
// END fetch_body

fn options() -> ProfileOptions {
    ProfileOptions { cache_private_networks: true, max_entry_bytes: 32 << 20, cache_budget_bytes: 256 << 20, ..Default::default() }
}

fn row(scenario: &str, p: &Ports, dir: &str, rounds: usize) {
    let mut it = scenario.split('-');
    let (kind, proto, enc) = (it.next().unwrap(), it.next().unwrap(), it.next().unwrap());
    let r = request(url(p, proto, enc));
    let rounds = if kind == "store" { 1 } else { rounds };
    let store = (kind == "store").then(|| Profile::open_with(format!("{dir}-store"), options()).unwrap());
    let (c, fill) = match kind {
        // The body also goes to the disk cache (written on its own thread; the row waits for it).
        "store" => (client(p, store.clone(), 64 << 20), false),
        // A new client, nothing cached: the body comes off the socket.
        "net" => (client(p, None, 64 << 20), false),
        // The cache has it.
        "mem" => (client(p, None, 64 << 20), true),
        // Only the disk has it (the fill ran in an earlier process).
        _ => (client(p, Some(Profile::open_with(dir, options()).unwrap()), 0), false),
    };
    if fill {
        c.fetch_streaming(&r, |_, _| true, |_| true).unwrap();
    }
    // One small request first (connection, TLS configuration), then the measured fetch.
    let _ = c.fetch(&request(url(p, proto, "small")));
    std::thread::sleep(Duration::from_millis(300));
    let base = footprint();
    let peak0 = lean_sys::peak_footprint_bytes().unwrap_or(0);
    let (t0, l0) = (TOTAL.load(Ordering::Relaxed), LIVE.load(Ordering::Relaxed));
    PEAK.store(l0, Ordering::Relaxed);
    let t = Instant::now();
    fetch_body(&c, &r);
    let first = t.elapsed();
    if let Some(profile) = &store {
        profile.flush();
        std::thread::sleep(Duration::from_millis(200));
    }
    let heap = TOTAL.load(Ordering::Relaxed) - t0;
    let heap_peak = PEAK.load(Ordering::Relaxed).saturating_sub(l0);
    let peak1 = lean_sys::peak_footprint_bytes().unwrap_or(0);
    let peak = if peak1 > peak0 { peak1.saturating_sub(base) as f64 } else { f64::NAN };
    let mut times = vec![first.as_secs_f64() * 1e3];
    for _ in 1..rounds {
        let fresh;
        let c = if kind == "net" || kind == "store" {
            fresh = client(p, None, 64 << 20);
            &fresh
        } else {
            &c
        };
        let t = Instant::now();
        fetch_body(c, &r);
        times.push(t.elapsed().as_secs_f64() * 1e3);
    }
    times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let per = |b: f64| b / BODY as f64;
    println!("{scenario:<14} heap {:>5.2}  heap-peak {:>5.2}  peak {:>5.2}  ms {:>7.2}  p25 {:>7.2}  min {:>7.2}", per(heap as f64), per(heap_peak as f64), per(peak), times[times.len() / 2], times[times.len() / 4], times[0]);
}

/// Fills the disk cache (an earlier process than the row that reads it).
fn fill_disk(p: &Ports, dir: &str) {
    let profile = Profile::open_with(dir, options()).unwrap();
    let c = client(p, Some(profile.clone()), 0);
    for enc in ["plain", "gzip", "bin"] {
        c.fetch_streaming(&request(url(p, "h1", enc)), |_, _| true, |_| true).unwrap();
    }
    profile.flush();
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let parse = |a: &[String]| Ports { h1: a[0].parse().unwrap(), h2: a[1].parse().unwrap(), cert: (0..a[2].len() / 2).map(|i| u8::from_str_radix(&a[2][2 * i..2 * i + 2], 16).unwrap()).collect() };
    match args.get(1).map(String::as_str) {
        Some("serve") => return serve(),
        // row <scenario> <dir> <rounds> <h1> <h2> <cert>
        Some("row") => return row(&args[2], &parse(&args[5..8]), &args[3], args[4].parse().unwrap()),
        // fill <dir> <h1> <h2> <cert>
        Some("fill") => return fill_disk(&parse(&args[3..6]), &args[2]),
        _ => {}
    }
    let rounds = args.get(1).and_then(|a| a.parse().ok()).unwrap_or(7usize).to_string();
    let exe = std::env::current_exe().unwrap();
    let mut srv = Command::new(&exe).arg("serve").stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(srv.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ports: Vec<String> = line.split_whitespace().map(str::to_string).collect();
    let dir = std::env::temp_dir().join(format!("lean-net-bodycopies-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let dir = dir.to_string_lossy().into_owned();
    let only = args.get(2).cloned().unwrap_or_default();
    let run_row = |scenario: &str| {
        if !scenario.contains(&only) {
            return;
        }
        let out = Command::new(&exe).args(["row", scenario, &dir, &rounds, &ports[0], &ports[1], &ports[2]]).output().unwrap();
        print!("{}", String::from_utf8_lossy(&out.stdout));
        if !out.status.success() {
            eprintln!("{scenario}: {}", String::from_utf8_lossy(&out.stderr));
        }
    };
    println!("body {} MiB, {rounds} rounds; heap, heap-peak and peak in MiB per MiB of body", BODY >> 20);
    for proto in ["h1", "h2"] {
        for enc in ["plain", "gzip", "br"] {
            run_row(&format!("net-{proto}-{enc}"));
        }
    }
    run_row("store-h1-plain");
    run_row("store-h1-gzip");
    run_row("store-h1-bin");
    run_row("mem-h1-plain");
    run_row("mem-h1-gzip");
    Command::new(&exe).args(["fill", &dir, &ports[0], &ports[1], &ports[2]]).status().unwrap();
    run_row("disk-h1-plain");
    run_row("disk-h1-gzip");
    run_row("disk-h1-bin");
    let _ = srv.kill();
    let _ = srv.wait();
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(format!("{dir}-store"));
}
