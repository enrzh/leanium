//! Network timing probe. Usage:
//!   cargo run --release -p lean_net --example netprobe -- phases <host>
//!   cargo run --release -p lean_net --example netprobe -- seq <url> <n>
//!   cargo run --release -p lean_net --example netprobe -- hosts <url> <url> ...
//!   cargo run --release -p lean_net --example netprobe -- hn
//!   cargo run --release -p lean_net --example netprobe -- hnwave [none|doc|doc1|start]
//!   cargo run --release -p lean_net --example netprobe -- ureq   (stock agent counters, "before")
//!   cargo run --release -p lean_net --example netprobe -- pages <url> [reps] [max-subresources]   (HTTP/1.1 vs HTTP/2, medians)
//!   cargo run --release -p lean_net --example netprobe -- mem <url> <h1|h2> [max]   (RSS and threads after a load)
//!
//! `phases` times DNS, TCP connect, TLS handshake, time-to-first-byte and body by
//! hand (std + rustls) for one cold connection. The other modes time `lean_net::Client`.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::{Client, ClientConfig, NetProtocol, Request};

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
    ) + &format!(" h2: conns={} streams={} peak={} retries={} alpn_h1={}", s.h2_connections, s.h2_streams, s.h2_peak_streams, s.h2_retries, s.alpn_http1)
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

/// Attribute value of `name` inside one tag's text (naive but enough for the probe).
fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find(name) {
        let at = from + i;
        let before_ok = at == 0 || lower.as_bytes()[at - 1].is_ascii_whitespace();
        let rest = tag[at + name.len()..].trim_start();
        if before_ok && rest.starts_with('=') {
            let v = rest[1..].trim_start();
            let (q, body) = match v.chars().next()? {
                c @ ('"' | '\'') => (c, &v[1..]),
                _ => (' ', v),
            };
            let end = body.find(|c: char| c == q || (q == ' ' && c == '>')).unwrap_or(body.len());
            return Some(body[..end].to_string());
        }
        from = at + name.len();
    }
    None
}

/// Style sheets first, then images, in document order, resolved against `base`, without duplicates.
fn subresources(html: &str, base: &url::Url, max: usize) -> Vec<String> {
    let mut css = Vec::new();
    let mut img = Vec::new();
    let lower = html.to_ascii_lowercase();
    let mut pos = 0;
    while let Some(i) = lower[pos..].find('<') {
        let start = pos + i;
        let Some(len) = lower[start..].find('>') else { break };
        let tag = &html[start..start + len + 1];
        let ltag = &lower[start..start + len + 1];
        if ltag.starts_with("<link") && ltag.contains("stylesheet") {
            if let Some(h) = attr(tag, "href") {
                css.push(h);
            }
        } else if ltag.starts_with("<img") {
            if let Some(h) = attr(tag, "src") {
                img.push(h);
            }
        }
        pos = start + len + 1;
    }
    let mut out: Vec<String> = Vec::new();
    for r in css.into_iter().chain(img) {
        let r = r.replace("&amp;", "&");
        if let Ok(u) = base.join(r.trim()) {
            if matches!(u.scheme(), "http" | "https") && !out.contains(&u.to_string()) {
                out.push(u.to_string());
            }
        }
    }
    out.truncate(max);
    out
}

fn client_for(h2: bool) -> Client {
    Client::new(ClientConfig { cache_budget_bytes: 0, http2: h2, ..ClientConfig::default() })
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

/// Document, then its sub-resources one after the other; and document, then the same
/// sub-resources through `fetch_many` (8 at a time, like the shell's waves). Fresh client
/// (cold DNS, TCP and TLS) for each measurement; HTTP/1.1 and HTTP/2 alternate.
fn pages(url: &str, reps: usize, max: usize) {
    let base = url::Url::parse(url).expect("url");
    let probe = client_for(true);
    let doc = probe.fetch(&Request::get(url)).expect("document");
    let html = String::from_utf8_lossy(&doc.body).to_string();
    let subs = subresources(&html, &base, max);
    let mut hosts: Vec<String> = subs.iter().filter_map(|u| url::Url::parse(u).ok()?.host_str().map(String::from)).collect();
    hosts.sort();
    hosts.dedup();
    println!("{url}: document {} B, {} sub-resources on hosts {:?}", doc.body.len(), subs.len(), hosts);
    let reqs: Vec<Request> = subs.iter().map(|u| {
        let mut r = Request::get(u.clone());
        r.referrer = Some(url.to_string());
        r
    }).collect();
    let mut res: [(Vec<f64>, Vec<f64>, Vec<f64>, String, String); 2] = Default::default();
    for _ in 0..reps {
        for (k, h2) in [false, true].into_iter().enumerate() {
            let c = client_for(h2);
            let t = Instant::now();
            let d = c.fetch(&Request::get(url)).map(|r| r.body.len()).unwrap_or(0);
            let t_doc = ms(t.elapsed());
            let mut ok = 0;
            for r in &reqs {
                ok += c.fetch(r).is_ok() as usize;
            }
            let t_seq = ms(t.elapsed());
            res[k].0.push(t_doc);
            res[k].1.push(t_seq);
            let seq_stats = stats_line(&c);
            let c = client_for(h2);
            let t = Instant::now();
            let _ = c.fetch(&Request::get(url));
            let out = c.fetch_many(&reqs, 8);
            let t_many = ms(t.elapsed());
            let ok2 = out.iter().filter(|r| r.is_ok()).count();
            res[k].2.push(t_many);
            let s = c.stats();
            res[k].3 = format!("seq: ok {ok}/{d}B conns={} h2conns={} streams={} | {}", c.stats().connections_opened, s.h2_connections, s.h2_streams, seq_stats);
            res[k].4 = format!("many: ok {ok2}/{} conns={} h2conns={} streams={} peak={} retries={}", reqs.len(), s.connections_opened, s.h2_connections, s.h2_streams, s.h2_peak_streams, s.h2_retries);
        }
    }
    let _ = NetProtocol::Http2;
    for (k, name) in ["http/1.1", "http/2  "].iter().enumerate() {
        let (mut a, mut b, mut c) = (res[k].0.clone(), res[k].1.clone(), res[k].2.clone());
        println!(
            "  {name}: median over {reps}: document {:.0} ms | doc+{} seq {:.0} ms | doc+fetch_many {:.0} ms",
            median(&mut a), reqs.len(), median(&mut b), median(&mut c)
        );
        println!("      {}\n      {}", res[k].3, res[k].4);
    }
}

fn ps(pid: u32, what: &str) -> String {
    let o = std::process::Command::new("ps").args(["-o", what, "-p", &pid.to_string()]).output().expect("ps");
    String::from_utf8_lossy(&o.stdout).lines().nth(1).unwrap_or("").trim().to_string()
}

fn threads(pid: u32) -> usize {
    let o = std::process::Command::new("ps").args(["-M", "-p", &pid.to_string()]).output().expect("ps");
    String::from_utf8_lossy(&o.stdout).lines().count().saturating_sub(1)
}

/// Resident memory and thread count: before the client exists, after the document and the
/// sub-resources, and after one idle second. One process per measurement, so run it per protocol.
fn mem(url: &str, h2: bool, max: usize) {
    let pid = std::process::id();
    let rss = || ps(pid, "rss").parse::<u64>().unwrap_or(0);
    let r0 = rss();
    let t0 = threads(pid);
    let c = client_for(h2);
    let base = url::Url::parse(url).unwrap();
    let doc = c.fetch(&Request::get(url)).unwrap();
    let r1 = rss();
    let subs = subresources(&String::from_utf8_lossy(&doc.body), &base, max);
    let reqs: Vec<Request> = subs.iter().map(|u| Request::get(u.clone())).collect();
    let out = c.fetch_many(&reqs, 8);
    let ok = out.iter().filter(|r| r.is_ok()).count();
    let r2 = rss();
    let t2 = threads(pid);
    std::thread::sleep(Duration::from_millis(1500));
    let r3 = rss();
    let t3 = threads(pid);
    println!(
        "{} {url}: rss KB start {r0} | after document {r1} | after {ok}/{} sub-resources {r2} | idle {r3}; threads start {t0}, after load {t2}, idle {t3}; {}",
        if h2 { "h2" } else { "h1" },
        reqs.len(),
        stats_line(&c)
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
        Some("pages") => pages(&a[1], a.get(2).and_then(|n| n.parse().ok()).unwrap_or(5), a.get(3).and_then(|n| n.parse().ok()).unwrap_or(40)),
        Some("mem") => mem(&a[1], a.get(2).map(String::as_str) == Some("h2"), a.get(3).and_then(|n| n.parse().ok()).unwrap_or(40)),
        _ => eprintln!("usage: phases <host> | seq <url> <n> | hosts <url>... | hn"),
    }
}
