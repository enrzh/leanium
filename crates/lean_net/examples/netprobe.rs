//! Network timing probe. Usage:
//!   cargo run --release -p lean_net --example netprobe -- phases <host>
//!   cargo run --release -p lean_net --example netprobe -- seq <url> <n>
//!   cargo run --release -p lean_net --example netprobe -- hosts <url> <url> ...
//!   cargo run --release -p lean_net --example netprobe -- hn
//!   cargo run --release -p lean_net --example netprobe -- hnwave [none|doc|doc1|start]
//!   cargo run --release -p lean_net --example netprobe -- ureq   (stock agent counters, "before")
//!
//! `phases` times DNS, TCP connect, TLS handshake, time-to-first-byte and body by
//! hand (std + rustls) for one cold connection. The other modes time `lean_net::Client`.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::{Client, ClientConfig, Request};

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn phases(host: &str) {
    let t0 = Instant::now();
    let addrs: Vec<_> = (host, 443).to_socket_addrs().expect("dns").collect();
    let t_dns = t0.elapsed();
    let t1 = Instant::now();
    let mut last = None;
    let mut stream = None;
    for a in &addrs {
        match TcpStream::connect_timeout(a, Duration::from_secs(10)) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last = Some(e),
        }
    }
    let stream = stream.unwrap_or_else(|| panic!("connect: {last:?}"));
    let t_tcp = t1.elapsed();
    stream.set_nodelay(true).ok();
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let cfg = Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    let name = rustls::pki_types::ServerName::try_from(host.to_string()).unwrap();
    let mut conn = rustls::ClientConnection::new(cfg, name).unwrap();
    let mut stream = stream;
    let t2 = Instant::now();
    while conn.is_handshaking() {
        conn.complete_io(&mut stream).expect("tls");
    }
    let t_tls = t2.elapsed();
    let ver = conn.protocol_version();
    let mut tls = rustls::Stream::new(&mut conn, &mut stream);
    let t3 = Instant::now();
    write!(tls, "GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nAccept-Encoding: identity\r\n\r\n").unwrap();
    let mut first = [0u8; 1];
    tls.read_exact(&mut first).ok();
    let t_ttfb = t3.elapsed();
    let t4 = Instant::now();
    let mut rest = Vec::new();
    let _ = tls.read_to_end(&mut rest);
    let t_body = t4.elapsed();
    println!(
        "{host}: addrs={} dns={:.1} tcp={:.1} tls={:.1} ({ver:?}) ttfb={:.1} body={:.1} bytes={} total={:.1} ms",
        addrs.len(),
        ms(t_dns),
        ms(t_tcp),
        ms(t_tls),
        ms(t_ttfb),
        ms(t_body),
        rest.len() + 1,
        ms(t0.elapsed())
    );
}

fn stats_line(c: &Client) -> String {
    let s = c.stats();
    format!(
        "reqs={} conns={} dns={}+{}hit tls={} resumed={} pre={}/{} hits={} peak={} tcp={}ms tls={}ms wire={}B decoded={}B",
        s.requests, s.connections_opened, s.dns_lookups, s.dns_cache_hits, s.tls_handshakes, s.tls_resumed,
        s.preconnects_ready, s.preconnects_started, s.preconnect_hits, s.peak_host_concurrency,
        s.tcp_micros / 1000, s.tls_micros / 1000, s.wire_bytes, s.decoded_bytes
    )
}

fn client() -> Client {
    Client::new(ClientConfig { cache_budget_bytes: 0, ..ClientConfig::default() })
}

fn one(c: &Client, url: &str) -> (f64, String) {
    let t = Instant::now();
    let r = c.fetch(&Request::get(url));
    let d = ms(t.elapsed());
    match r {
        Ok(r) => (d, format!("{} {}B", r.status, r.body.len())),
        Err(e) => (d, format!("ERR {e}")),
    }
}

fn seq(url: &str, n: usize) {
    let c = client();
    let t = Instant::now();
    let mut each = Vec::new();
    for _ in 0..n {
        let (d, s) = one(&c, url);
        each.push(format!("{d:.0}({s})"));
    }
    println!("seq x{n} {url}: total {:.0} ms\n  {}\n  {}", ms(t.elapsed()), each.join(" "), stats_line(&c));
}

fn hosts(urls: &[String]) {
    let c = client();
    for round in 0..2 {
        let t = Instant::now();
        let mut each = Vec::new();
        for u in urls {
            let (d, _) = one(&c, u);
            each.push(format!("{d:.0}"));
        }
        println!("hosts round {round}: total {:.0} ms  [{}] | {}", ms(t.elapsed()), each.join(" "), stats_line(&c));
    }
}

/// The shell's pattern: document, then the style sheet wave, then the image wave,
/// each wave on scoped threads sharing one client.
fn hn() {
    let c = client();
    let t = Instant::now();
    let (d0, s0) = one(&c, "https://news.ycombinator.com/");
    let t1 = Instant::now();
    let css = std::thread::scope(|s| s.spawn(|| one(&c, "https://news.ycombinator.com/news.css")).join().unwrap());
    let d1 = ms(t1.elapsed());
    let t2 = Instant::now();
    let img = std::thread::scope(|s| s.spawn(|| one(&c, "https://news.ycombinator.com/y18.svg")).join().unwrap());
    let d2 = ms(t2.elapsed());
    println!(
        "hn: document {d0:.0} ms ({s0}), css {d1:.0} ms ({}), svg {d2:.0} ms ({}), total {:.0} ms | {}",
        css.1,
        img.1,
        ms(t.elapsed()),
        stats_line(&c)
    );
}

/// The wave pattern of the shell: document, style sheet, then the images fetched
/// concurrently on one thread each (the shell uses up to 8 workers per wave).
fn hnwave(mode: &str) {
    let c = client();
    let t = Instant::now();
    // `start`: warm 3 connections before the document request; `doc`: after the
    // document arrived (while the style sheet is fetched); `none`: no preconnect.
    if mode == "start" {
        c.preconnect_many("https://news.ycombinator.com/", 3);
    }
    let (d0, _) = one(&c, "https://news.ycombinator.com/");
    if mode == "doc" {
        c.preconnect_many("https://news.ycombinator.com/", 3);
    }
    if mode == "doc1" {
        c.preconnect_many("https://news.ycombinator.com/", 1);
    }
    let (d1, _) = one(&c, "https://news.ycombinator.com/news.css");
    let t2 = Instant::now();
    let urls = ["y18.svg", "s.gif", "grayarrow.gif"];
    let each: Vec<f64> = std::thread::scope(|s| {
        let hs: Vec<_> = urls
            .iter()
            .map(|u| {
                let c = &c;
                s.spawn(move || one(c, &format!("https://news.ycombinator.com/{u}")).0)
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    println!(
        "hnwave[{mode}]: document {d0:.0} css {d1:.0} images wave {:.0} ms (each {:?}) total {:.0} ms | {}",
        ms(t2.elapsed()),
        each.iter().map(|d| d.round() as u64).collect::<Vec<_>>(),
        ms(t.elapsed()),
        stats_line(&c)
    );
}

/// What the stock ureq agent does: counts resolver and connector calls.
fn ureq_counts() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
    use ureq::unversioned::transport::{Connector, DefaultConnector, NextTimeout, Transport};
    static RESOLVES: AtomicUsize = AtomicUsize::new(0);
    static CONNECTS: AtomicUsize = AtomicUsize::new(0);
    #[derive(Debug)]
    struct R(DefaultResolver);
    impl Resolver for R {
        fn resolve(&self, u: &ureq::http::Uri, c: &ureq::config::Config, t: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
            RESOLVES.fetch_add(1, Ordering::SeqCst);
            self.0.resolve(u, c, t)
        }
    }
    #[derive(Debug)]
    struct C(DefaultConnector);
    impl Connector<()> for C {
        type Out = Box<dyn Transport>;
        fn connect(&self, d: &ureq::unversioned::transport::ConnectionDetails, c: Option<()>) -> Result<Option<Self::Out>, ureq::Error> {
            CONNECTS.fetch_add(1, Ordering::SeqCst);
            self.0.connect(d, c)
        }
    }
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .unversioned_rustls_crypto_provider(provider)
        .root_certs(ureq::tls::RootCerts::WebPki)
        .build();
    let cfg = ureq::Agent::config_builder().http_status_as_error(false).max_redirects(0).tls_config(tls).build();
    let agent = ureq::Agent::with_parts(cfg, C(DefaultConnector::new()), R(DefaultResolver::default()));
    let t = Instant::now();
    for _ in 0..10 {
        let req = ureq::http::Request::builder().uri("https://news.ycombinator.com/news.css").body(()).unwrap();
        let req = agent.configure_request(req).timeout_global(Some(Duration::from_secs(30))).build();
        let r = agent.run(req).unwrap();
        let _ = r.into_body().read_to_vec();
    }
    println!(
        "stock ureq agent, 10 requests: resolver calls={} connector calls={} total {:.0} ms",
        RESOLVES.load(Ordering::SeqCst),
        CONNECTS.load(Ordering::SeqCst),
        ms(t.elapsed())
    );
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a.first().map(String::as_str) {
        Some("phases") => phases(a.get(1).map(String::as_str).unwrap_or("news.ycombinator.com")),
        Some("seq") => seq(&a[1], a.get(2).and_then(|n| n.parse().ok()).unwrap_or(10)),
        Some("hosts") => hosts(&a[1..]),
        Some("hn") => hn(),
        Some("hnwave") => hnwave(a.get(1).map(String::as_str).unwrap_or("none")),
        Some("ureq") => ureq_counts(),
        _ => eprintln!("usage: phases <host> | seq <url> <n> | hosts <url>... | hn"),
    }
}
