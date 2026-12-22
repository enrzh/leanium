//! Measurements for the persistent profile. One process per measurement.
//!
//!   diskprobe page <profile-dir> <url> [max-subresources]   document + sub-resources through a profile
//!   diskprobe build <profile-dir> <entries> <cookies>        fill a profile through the real write path
//!   diskprobe open <profile-dir>                             time and memory of opening it
//!
//! `page` prints one line: wall time of document + `fetch_many` (8 at a time), requests that went
//! over the wire, bytes on the wire, and how the cache answered. Run it twice on the same directory
//! for cold (empty) and warm (second process, empty memory tier). `build` serves bodies from a
//! local socket, so it measures the disk path only (write throughput, compression).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use lean_net::{AddressSpace, CacheOutcome, Client, ClientConfig, CookieJar, Profile, ProfileOptions, Request};

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn ps(what: &str) -> String {
    let o = std::process::Command::new("ps").args(["-o", what, "-p", &std::process::id().to_string()]).output().expect("ps");
    String::from_utf8_lossy(&o.stdout).lines().nth(1).unwrap_or("").trim().to_string()
}

fn rss_kb() -> u64 {
    ps("rss").parse().unwrap_or(0)
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find(name) {
        let at = from + i;
        let rest = tag[at + name.len()..].trim_start();
        if let Some(v) = rest.strip_prefix('=') {
            let v = v.trim_start();
            let q = v.chars().next()?;
            let (body, quoted) = if q == '"' || q == '\'' { (&v[1..], q) } else { (v, ' ') };
            let end = body.find(|c: char| c == quoted || (quoted == ' ' && c == '>')).unwrap_or(body.len());
            return Some(body[..end].to_string());
        }
        from = at + name.len();
    }
    None
}

/// Style sheets, scripts, then images, in document order, resolved against `base`.
fn subresources(html: &str, base: &url::Url, max: usize) -> Vec<String> {
    let (mut css, mut js, mut img) = (Vec::new(), Vec::new(), Vec::new());
    let lower = html.to_ascii_lowercase();
    let mut pos = 0;
    while let Some(i) = lower[pos..].find('<') {
        let start = pos + i;
        let Some(len) = lower[start..].find('>') else { break };
        let tag = &html[start..start + len + 1];
        let ltag = &lower[start..start + len + 1];
        if ltag.starts_with("<link") && ltag.contains("stylesheet") {
            css.extend(attr(tag, "href"));
        } else if ltag.starts_with("<script") {
            js.extend(attr(tag, "src"));
        } else if ltag.starts_with("<img") {
            img.extend(attr(tag, "src"));
        }
        pos = start + len + 1;
    }
    let mut out: Vec<String> = Vec::new();
    for r in css.into_iter().chain(js).chain(img) {
        if let Ok(u) = base.join(r.replace("&amp;", "&").trim()) {
            if matches!(u.scheme(), "http" | "https") && !out.contains(&u.to_string()) {
                out.push(u.to_string());
            }
        }
    }
    out.truncate(max);
    out
}

fn site_of(u: &url::Url) -> String {
    u.host_str().and_then(lean_net::registrable_domain).map_or_else(|| u.host_str().unwrap_or("").to_string(), str::to_string)
}

fn page(dir: &str, url: &str, max: usize) {
    let t_open = Instant::now();
    let profile = Profile::open(dir).expect("profile");
    let open_ms = ms(t_open.elapsed());
    let client = Client::new(ClientConfig { profile: Some(profile.clone()), cookie_jar: Some(profile.cookie_jar()), cache_budget_bytes: 16 << 20, cache_set_cookie_responses: std::env::var("DISKPROBE_SETCOOKIE").is_ok(), ..ClientConfig::default() });
    let base = url::Url::parse(url).expect("url");
    let partition = format!("https://{}", site_of(&base));
    let mk = |u: &str| {
        let mut r = Request::get(u);
        r.cache_partition = Some(partition.clone());
        r.referrer = Some(url.to_string());
        r
    };
    let t = Instant::now();
    let doc = client.fetch_detailed(&mk(url)).expect("document");
    let t_doc = ms(t.elapsed());
    let subs = subresources(&String::from_utf8_lossy(&doc.response.body), &base, max);
    let reqs: Vec<Request> = subs.iter().map(|u| mk(u)).collect();
    // `fetch_many` returns `Response`s; for per-resource outcomes use `fetch_detailed` in the same
    // eight-wide shape through scoped threads.
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if i >= reqs.len() {
                    return;
                }
                let r = client.fetch_detailed(&reqs[i]);
                results.lock().unwrap().push((i, r));
            });
        }
    });
    let total = ms(t.elapsed());
    let results = results.into_inner().unwrap();
    let (mut net, mut reval, mut hit, mut err, mut wire) = (0, 0, 0, 0, doc.wire_bytes);
    let mut count = |o: CacheOutcome| match o {
        CacheOutcome::Network => net += 1,
        CacheOutcome::Revalidated => reval += 1,
        CacheOutcome::Hit => hit += 1,
    };
    count(doc.cache);
    let mut uncached = Vec::new();
    for (i, r) in &results {
        match r {
            Ok(f) => {
                wire += f.wire_bytes;
                count(f.cache);
                if f.cache != CacheOutcome::Hit {
                    uncached.push(format!("{:?} {} {}B", f.cache, subs[*i].rsplit('/').next().unwrap_or(""), f.wire_bytes));
                }
            }
            Err(_) => err += 1,
        }
    }
    let t_flush = Instant::now();
    profile.flush();
    let st = profile.stats();
    println!(
        "page total_ms={total:.0} doc_ms={t_doc:.0} open_ms={open_ms:.1} resources={} (doc {:?}): wire_requests={} (network {} + revalidated {}) memory_or_disk_hits={} errors={err} wire_bytes={wire} disk_hits={} disk_stores={} flush_ms={:.0}",
        subs.len() + 1,
        doc.cache,
        net + reval,
        net,
        reval,
        hit,
        st.disk_hits,
        st.disk_stores,
        ms(t_flush.elapsed()),
    );
    if std::env::var("DISKPROBE_LIST").is_ok() {
        for u in &uncached {
            println!("   not from cache: {u}");
        }
    }
}

/// A server of `/n/<k>` bodies: text (HTML-like) for most, noise for every tenth (an image).
fn local_server() -> std::net::SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut s = s;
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
                    let k: usize = head.split(' ').nth(1).and_then(|p| p.strip_prefix("/n/")).and_then(|n| n.parse().ok()).unwrap_or(0);
                    let image = k % 10 == 0;
                    let size = 500 + (k * 7919) % 30_000;
                    let body: Vec<u8> = if image {
                        let mut x = (k as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
                        (0..size)
                            .map(|_| {
                                x ^= x << 13;
                                x ^= x >> 7;
                                x ^= x << 17;
                                (x >> 24) as u8
                            })
                            .collect()
                    } else {
                        // Words from a fixed vocabulary in pseudo-random order, some markup: compresses
                        // about as well as ordinary HTML or JavaScript (2.5 to 3.5 times).
                        let mut x = (k as u64 + 7).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
                        let mut out = Vec::with_capacity(size + 16);
                        while out.len() < size {
                            x ^= x << 13;
                            x ^= x >> 7;
                            x ^= x << 17;
                            let w = (x >> 20) as usize % 1024;
                            let len = 3 + w % 7;
                            let mut y = (w as u64 + 1).wrapping_mul(0x2545_f491_4f6c_dd1d);
                            for _ in 0..len {
                                y ^= y << 13;
                                y ^= y >> 7;
                                y ^= y << 17;
                                out.push(b'a' + (y % 26) as u8);
                            }
                            out.extend_from_slice(match x % 7 {
                                0 => b"</div>\n<div class=\"x\">",
                                1 => b"; ",
                                _ => b" ",
                            });
                        }
                        out.truncate(size);
                        out
                    };
                    let ct = if image { "image/png" } else { "text/html" };
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nCache-Control: max-age=86400\r\nContent-Length: {}\r\n\r\n", body.len());
                    if s.write_all(head.as_bytes()).is_err() || s.write_all(&body).is_err() {
                        return;
                    }
                }
            });
        }
    });
    addr
}

fn build(dir: &str, entries: usize, cookies: usize) {
    let addr = local_server();
    let profile = Profile::open_with(dir, ProfileOptions { cache_budget_bytes: 4 << 30, max_pending_bytes: 1 << 30, ..ProfileOptions::default() }).expect("profile");
    let client = Client::new(ClientConfig {
        profile: Some(profile.clone()),
        cookie_jar: Some(profile.cookie_jar()),
        cache_budget_bytes: 0,
        test_address_spaces: vec![(addr, AddressSpace::Public)],
        ..ClientConfig::default()
    });
    let t = Instant::now();
    let mut decoded = 0u64;
    let next = std::sync::atomic::AtomicUsize::new(0);
    let sum = std::sync::atomic::AtomicU64::new(0);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| loop {
                let k = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if k >= entries {
                    return;
                }
                let r = client.fetch(&Request::get(format!("http://{addr}/n/{k}"))).expect("fetch");
                sum.fetch_add(r.body.len() as u64, std::sync::atomic::Ordering::Relaxed);
            });
        }
    });
    decoded += sum.load(std::sync::atomic::Ordering::Relaxed);
    let t_fetch = t.elapsed();
    profile.flush();
    let t_all = t.elapsed();
    let jar = profile.cookie_jar();
    for i in 0..cookies {
        let u = url::Url::parse(&format!("https://site{}.example.com/", i % 120)).unwrap();
        jar.store(&u, &[format!("c{i}=v{i}abcdefghijklmnopqrstuvwxyz0123456789; Max-Age=86400; Path=/; Secure; HttpOnly")]);
    }
    let t_c = Instant::now();
    profile.flush();
    let u = profile.disk_usage();
    println!(
        "build entries={} decoded_MB={:.1} fetch+queue_ms={:.0} until_on_disk_ms={:.0} => {:.0} entries/s, {:.1} MB/s decoded; file bytes={:.1} MB, allocated (4K blocks)={:.1} MB, ratio decoded/file={:.2}, decoded/allocated={:.2}; cookies={} cookie_flush_ms={:.1} cookie_file={} B; writes dropped={}",
        u.cache_entries,
        decoded as f64 / 1e6,
        ms(t_fetch),
        ms(t_all),
        entries as f64 / t_all.as_secs_f64(),
        decoded as f64 / 1e6 / t_all.as_secs_f64(),
        u.cache_bytes as f64 / 1e6,
        u.cache_allocated_bytes as f64 / 1e6,
        decoded as f64 / u.cache_bytes.max(1) as f64,
        decoded as f64 / u.cache_allocated_bytes.max(1) as f64,
        jar.len(),
        ms(t_c.elapsed()),
        u.cookies_bytes,
        profile.stats().dropped_writes,
    );
}

fn open(dir: &str) {
    let r0 = rss_kb();
    let t = Instant::now();
    let p = Profile::open(dir).expect("profile");
    let t_open = t.elapsed();
    let r1 = rss_kb();
    let jar = p.cookie_jar();
    println!(
        "open {:.2} ms (cache entries {}, cookies {}); rss KB before {r0}, after {r1} (+{}); profile.memory_usage={} KB; threads={}",
        ms(t_open),
        p.disk_entries(),
        jar.len(),
        r1 as i64 - r0 as i64,
        p.memory_usage() / 1024,
        std::process::Command::new("ps").args(["-M", "-p", &std::process::id().to_string()]).output().map(|o| String::from_utf8_lossy(&o.stdout).lines().count().saturating_sub(1)).unwrap_or(0),
    );
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a.first().map(String::as_str) {
        Some("page") => page(&a[1], &a[2], a.get(3).and_then(|n| n.parse().ok()).unwrap_or(40)),
        Some("build") => build(&a[1], a[2].parse().unwrap(), a[3].parse().unwrap()),
        Some("open") => open(&a[1]),
        _ => eprintln!("usage: diskprobe page|build|open ..."),
    }
}
