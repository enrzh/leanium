//! Heap bytes per memory-cache entry beyond the body: 1,000 small responses (2 KiB, a typical set of
//! headers) are fetched, then the live heap is compared with the bodies alone. The server runs in a
//! child process so that only the client is counted.
//!
//!   cargo run --release -p lean_net --example cacheentries

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use lean_net::{Client, ClientConfig, Request};

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards to the system allocator and only counts.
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

fn serve() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    println!("{}", l.local_addr().unwrap().port());
    for s in l.incoming().flatten() {
        std::thread::spawn(move || {
            let mut s = s;
            let mut buf = [0u8; 4096];
            loop {
                let Ok(n) = s.read(&mut buf) else { return };
                if n == 0 {
                    return;
                }
                let body = vec![b'x'; 2048];
                let h = "HTTP/1.1 200 OK\r\nDate: Wed, 23 Dec 2026 10:00:00 GMT\r\nServer: nginx\r\nCache-Control: public, max-age=31536000, immutable\r\nContent-Type: text/css; charset=utf-8\r\nETag: \"5f3a-1c2b3d4e5f\"\r\nLast-Modified: Tue, 01 Dec 2026 08:00:00 GMT\r\nVary: Accept-Encoding\r\nContent-Length: 2048\r\n\r\n";
                if s.write_all(h.as_bytes()).is_err() || s.write_all(&body).is_err() {
                    return;
                }
            }
        });
    }
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("serve") {
        return serve();
    }
    let mut srv = Command::new(std::env::current_exe().unwrap()).arg("serve").stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(srv.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let port: u16 = line.trim().parse().unwrap();
    let c = Client::new(ClientConfig { cache_budget_bytes: 64 << 20, ..ClientConfig::default() });
    let req = |i: usize| {
        let mut r = Request::get(format!("http://127.0.0.1:{port}/static/css/app-{i}.css"));
        r.cache_partition = Some("https://example.com".into());
        r
    };
    c.fetch(&req(100_000)).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    let before = LIVE.load(Ordering::Relaxed);
    for i in 0..1000 {
        c.fetch(&req(i)).unwrap();
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    let after = LIVE.load(Ordering::Relaxed);
    let used = after.saturating_sub(before);
    println!("1000 entries of 2048 B body: heap +{} KiB; bookkeeping {} B per entry (heap beyond the body); cache counts {} B per entry", used >> 10, used / 1000 - 2048, c.memory_usage() / 1000);
    let _ = srv.kill();
    let _ = srv.wait();
}
