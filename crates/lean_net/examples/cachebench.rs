//! Cache hit-path latency and memory: 1,000 small entries and one 8 MB body, on both tiers.
//! `cargo run --release -p lean_net --example cachebench`

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Instant;

use lean_net::{CacheOutcome, Client, ClientConfig, Profile, ProfileOptions, Request};

fn footprint_kb() -> i64 {
    let m = lean_sys::memory();
    (m.footprint_bytes.unwrap_or(m.resident_bytes) >> 10) as i64
}

fn server() -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut s = s;
                let mut buf = [0u8; 4096];
                loop {
                    let Ok(n) = s.read(&mut buf) else { return };
                    if n == 0 {
                        return;
                    }
                    let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let big = head.starts_with("GET /big");
                    let len = if big { 8 << 20 } else { 2048 };
                    let body: Vec<u8> = (0..len).map(|i: usize| b"abcdefghij klmnop\n"[i % 18] ^ (i / 5000 % 3) as u8).collect();
                    let h = format!("HTTP/1.1 200 OK\r\nCache-Control: max-age=9999\r\nContent-Type: text/css\r\nContent-Length: {len}\r\n\r\n");
                    if s.write_all(h.as_bytes()).is_err() || s.write_all(&body).is_err() {
                        return;
                    }
                }
            });
        }
    });
    url
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[((v.len() as f64 * p) as usize).min(v.len() - 1)]
}

fn main() {
    let url = server();
    let dir = std::env::temp_dir().join(format!("lean-net-cachebench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let options = ProfileOptions { cache_private_networks: true, max_entry_bytes: 16 << 20, ..Default::default() };
    let profile = Profile::open_with(&dir, options).unwrap();
    let c = Client::new(ClientConfig { cache_budget_bytes: 64 << 20, profile: Some(profile.clone()), ..Default::default() });
    let req = |p: &str| {
        let mut r = Request::get(format!("{url}{p}"));
        r.cache_partition = Some("https://a.example".into());
        r
    };
    let base = footprint_kb();
    let t = Instant::now();
    for i in 0..1000 {
        c.fetch(&req(&format!("/s/{i}"))).unwrap();
    }
    println!("fill 1000 x 2 KiB: {:?}", t.elapsed());
    profile.flush();
    println!("memory tier: {} KiB used by cache, process footprint +{} KiB", c.memory_usage() >> 10, footprint_kb() - base);
    let mut lat = Vec::new();
    for round in 0..5 {
        for i in 0..1000 {
            let r = req(&format!("/s/{i}"));
            let t = Instant::now();
            let f = c.fetch_detailed(&r).unwrap();
            let us = t.elapsed().as_secs_f64() * 1e6;
            assert_eq!(f.cache, CacheOutcome::Hit);
            if round > 0 {
                lat.push(us);
            }
        }
    }
    println!("small hit (memory tier): p50 {:.1} us  p99 {:.1} us", pct(&mut lat.clone(), 0.5), pct(&mut lat, 0.99));
    // Disk tier: a client with no memory budget reads through the profile.
    let c2 = Client::new(ClientConfig { cache_budget_bytes: 0, profile: Some(profile.clone()), ..Default::default() });
    let mut lat = Vec::new();
    for round in 0..3 {
        for i in 0..1000 {
            let r = req(&format!("/s/{i}"));
            let t = Instant::now();
            let f = c2.fetch_detailed(&r).unwrap();
            let us = t.elapsed().as_secs_f64() * 1e6;
            assert_eq!(f.cache, CacheOutcome::Hit, "disk tier");
            if round > 0 {
                lat.push(us);
            }
        }
    }
    println!("small hit (disk tier):   p50 {:.1} us  p99 {:.1} us", pct(&mut lat.clone(), 0.5), pct(&mut lat, 0.99));

    // 8 MB.
    let before = footprint_kb();
    let t = Instant::now();
    let f = c.fetch_detailed(&req("/big")).unwrap();
    println!("8 MB first fetch: {:?} ({:?}), body {} bytes", t.elapsed(), f.cache, f.response.body.len());
    drop(f);
    profile.flush();
    println!("8 MB held: cache {} KiB, footprint +{} KiB", c.memory_usage() >> 10, footprint_kb() - before);
    lean_sys::release_free_memory();
    println!("  after releasing free heap: footprint +{} KiB", footprint_kb() - before);
    let mut lat = Vec::new();
    let mut outcome = CacheOutcome::Network;
    for _ in 0..20 {
        let t = Instant::now();
        let f = c.fetch_detailed(&req("/big")).unwrap();
        outcome = f.cache;
        lat.push(t.elapsed().as_secs_f64() * 1e3);
    }
    println!("8 MB hit via client with memory tier: {:?} p50 {:.2} ms", outcome, pct(&mut lat, 0.5));
    let mut lat = Vec::new();
    let mut o2 = CacheOutcome::Network;
    for _ in 0..20 {
        let t = Instant::now();
        let f = c2.fetch_detailed(&req("/big")).unwrap();
        o2 = f.cache;
        lat.push(t.elapsed().as_secs_f64() * 1e3);
    }
    println!("8 MB hit via disk tier only: {:?} p50 {:.2} ms", o2, pct(&mut lat, 0.5));
    let before = footprint_kb();
    let mut n = 0;
    c2.fetch_streaming(&req("/big"), |_, _| true, |d| { n += d.len(); true }).unwrap();
    println!("8 MB streamed from disk tier: {} bytes, footprint delta after {} KiB", n, footprint_kb() - before);
    drop(c);
    drop(c2);
    drop(profile);
    let _ = std::fs::remove_dir_all(&dir);
}
