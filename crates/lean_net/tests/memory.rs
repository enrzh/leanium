//! Bodies give their memory back. Alone in its process, because it looks at the whole of it.

use std::io::{Read, Write};
use std::net::TcpListener;

use lean_net::{Client, ClientConfig, Profile, ProfileOptions, Request};

const LINES: usize = 200_000;

/// Serves 8 MB that differ by path and never need to be asked for again.
fn server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let mut s = s.unwrap();
            let mut head = [0; 4096];
            let n = s.read(&mut head).unwrap_or(0);
            let head = String::from_utf8_lossy(&head[..n]).into_owned();
            let path: usize = head.split(['/', ' ']).nth(2).and_then(|p| p.parse().ok()).unwrap_or(0);
            // Every other body is stored as it is.
            let mime = if path % 2 == 0 { "text/css" } else { "image/png" };
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nCache-Control: max-age=9999\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n\r\n",
                LINES * 40
            );
            let mut out = std::io::BufWriter::new(s);
            for i in 0..LINES {
                if writeln!(out, "{:<39}", i.wrapping_mul(0x9E37_79B9) ^ path).is_err() {
                    break;
                }
            }
        }
    });
    url
}

fn footprint() -> i64 {
    let m = lean_sys::memory();
    m.footprint_bytes.unwrap_or(m.resident_bytes) as i64 >> 10
}

#[test]
fn bodies_are_returned_when_they_are_dropped() {
    let url = server();
    let dir = std::env::temp_dir().join(format!("lean-net-memory-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for key in [None, Some([7u8; 32])] {
        let dir = dir.join(if key.is_some() { "sealed" } else { "plain" });
        let options = ProfileOptions { cache_private_networks: true, max_entry_bytes: 16 << 20, max_pending_bytes: 64 << 20, ..Default::default() };
        let round = |paths: std::ops::Range<usize>, stored: bool| {
            let profile = match key {
                Some(k) => Profile::open_with_key(&dir, options.clone(), k).unwrap(),
                None => Profile::open_with(&dir, options.clone()).unwrap(),
            };
            let c = Client::new(ClientConfig { cache_budget_bytes: 64 << 20, profile: Some(profile.clone()), ..Default::default() });
            for p in paths {
                let mut bytes = 0;
                let mut req = Request::get(format!("{url}/{p}"));
                req.cache_partition = Some("https://a.example".into());
                let f = c.fetch_streaming(&req, |_, _| true, |d| { bytes += d.len(); true }).unwrap();
                assert_eq!(bytes, LINES * 40);
                assert_eq!(f.cache == lean_net::CacheOutcome::Hit, stored, "{:?}", f.cache);
            }
            profile.flush();
        };
        round(0..2, false);
        let base = footprint();
        for i in 1..4 {
            round(0..2 * i, true);
            round(2 * i..2 * i + 2, false);
            println!("{i}: {:+} KB", footprint() - base);
        }
        if cfg!(target_os = "macos") {
            assert!(footprint() - base < 3 << 10, "grew by {} KB", footprint() - base);
        }
    }
    println!("peak {} KB", lean_sys::peak_footprint_bytes().unwrap_or(0) >> 10);
    let _ = std::fs::remove_dir_all(&dir);
}
