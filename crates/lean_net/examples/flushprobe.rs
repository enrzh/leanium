//! Cost of `Profile::flush` at exit, with a profile that holds many cache entries, with and without a
//! writer hammering the same volume.
//!
//!   cargo run --release -p lean_net --example flushprobe -- [entries] [rounds]
//!
//! Each round: a little more traffic (20 entries, a cookie, an HSTS header), then `flush()` timed.
//! Scratch directory: `$TMPDIR/leanium-flushprobe-<pid>`.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::{Client, ClientConfig, MemoryCookieJar, Profile, ProfileOptions, Request};

fn serve() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut s = s;
                let mut buf = Vec::new();
                loop {
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        let mut t = [0u8; 4096];
                        match s.read(&mut t) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&t[..n]),
                        }
                    }
                    let end = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                    buf.drain(..end);
                    let body = vec![b'x'; 2048];
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nCache-Control: max-age=3600\r\nContent-Length: {}\r\nSet-Cookie: k=v; Max-Age=86400; Path=/\r\n\r\n", body.len());
                    if s.write_all(head.as_bytes()).is_err() || s.write_all(&body).is_err() {
                        return;
                    }
                }
            });
        }
    });
    port
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let entries: usize = a.first().and_then(|v| v.parse().ok()).unwrap_or(20_000);
    let rounds: usize = a.get(1).and_then(|v| v.parse().ok()).unwrap_or(5);
    let dir = std::env::temp_dir().join(format!("leanium-flushprobe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let port = serve();
    let opts = ProfileOptions { cache_budget_bytes: 4 << 30, debounce: Duration::from_secs(3600), ..ProfileOptions::default() };
    let profile = Profile::open_with(&dir, opts).unwrap();
    let jar: Arc<MemoryCookieJar> = profile.cookie_jar();
    let client = Client::new(ClientConfig { profile: Some(profile.clone()), cookie_jar: Some(jar), cache_budget_bytes: 0, cache_set_cookie_responses: true, test_address_spaces: vec![(format!("127.0.0.1:{port}").parse().unwrap(), lean_net::AddressSpace::Public)], ..ClientConfig::default() });
    let get = |i: usize| {
        let mut r = Request::get(format!("http://127.0.0.1:{port}/e/{i}"));
        r.cache_partition = Some("https://a.test".into());
        client.fetch(&r).unwrap();
    };
    let t = Instant::now();
    for i in 0..entries {
        get(i);
    }
    profile.flush();
    println!("populate {entries} entries: {:.1} s, disk entries {}", t.elapsed().as_secs_f64(), profile.disk_entries());
    let stop = Arc::new(AtomicBool::new(false));
    for load in [false, true] {
        let mut hammer = Vec::new();
        if load {
            for n in 0..3 {
                let (d, stop) = (dir.clone(), stop.clone());
                hammer.push(std::thread::spawn(move || {
                    let chunk = vec![7u8; 4 << 20];
                    let mut i = 0u64;
                    while !stop.load(Ordering::Relaxed) {
                        let p = d.join(format!("hammer-{n}-{}", i % 4));
                        if let Ok(mut f) = std::fs::File::create(&p) {
                            let _ = f.write_all(&chunk);
                            let _ = f.sync_all();
                        }
                        i += 1;
                    }
                }));
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        let mut ms = Vec::new();
        let mut ms_within = Vec::new();
        let mut ms_durable = Vec::new();
        for r in 0..rounds * 3 {
            for i in 0..20 {
                get(entries + r * 20 + i + if load { 1_000_000 } else { 0 });
            }
            profile.hsts_note(&url::Url::parse(&format!("https://h{r}{load}.example/")).unwrap(), "max-age=3600");
            let t = Instant::now();
            match r % 3 {
                0 => profile.flush(),
                1 => {
                    profile.flush_within(Duration::from_millis(50));
                }
                _ => profile.flush_durable(),
            }
            let m = t.elapsed().as_secs_f64() * 1000.0;
            [&mut ms, &mut ms_within, &mut ms_durable][r % 3].push(m);
        }
        stop.store(true, Ordering::Relaxed);
        for h in hammer {
            let _ = h.join();
        }
        stop.store(false, Ordering::Relaxed);
        for (name, ms) in [("flush()         ", &mut ms), ("flush_within(50)", &mut ms_within), ("flush_durable() ", &mut ms_durable)] {
            ms.sort_by(|x, y| x.partial_cmp(y).unwrap());
            println!("{name} under {} (entries {}): min {:.1} median {:.1} max {:.1} ms", if load { "disk load" } else { "no load  " }, profile.disk_entries(), ms[0], ms[ms.len() / 2], ms[ms.len() - 1]);
        }
    }
    let t = Instant::now();
    drop(client);
    drop(profile);
    println!("drop (shutdown flush) {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
    for f in std::fs::read_dir(&dir).unwrap().flatten() {
        if f.file_name().to_string_lossy().starts_with("hammer") {
            let _ = std::fs::remove_file(f.path());
        }
    }
    let size = |p: &str| std::fs::metadata(dir.join(p)).map_or(0, |m| m.len());
    println!("index {} B, cookies {} B, hsts {} B", size("cache/index"), size("cookies"), size("hsts"));
    let _ = std::fs::remove_dir_all(&dir);
}
