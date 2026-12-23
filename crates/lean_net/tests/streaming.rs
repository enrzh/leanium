//! `Client::fetch_streaming` over HTTP/1.1 (HTTP/2 is in `h2.rs`).

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use flate2::{write::GzEncoder, Compression};
use lean_net::{CacheOutcome, Client, ClientConfig, MemoryCookieJar, NetError, Request};

const PAUSE: Duration = Duration::from_millis(400);

/// Serves every connection once: `head`, then the `parts` with a pause between them.
fn trickle(head: &str, parts: Vec<Vec<u8>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let head = format!("HTTP/1.1 200 OK\r\nConnection: close\r\n{head}\r\n");
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let (mut s, head, parts) = (s.unwrap(), head.clone(), parts.clone());
            std::thread::spawn(move || {
                let _ = s.read(&mut [0; 4096]);
                let _ = s.write_all(head.as_bytes());
                for (i, p) in parts.iter().enumerate() {
                    if i > 0 {
                        std::thread::sleep(PAUSE);
                    }
                    if s.write_all(p).is_err() {
                        return;
                    }
                }
            });
        }
    });
    url
}

/// Time of the head, time and content of every piece.
type Arrivals = (Duration, Vec<(Duration, Vec<u8>)>);

fn collect(c: &Client, url: &str) -> Arrivals {
    let began = Instant::now();
    let (mut head, mut data) = (None, Vec::new());
    let f = c
        .fetch_streaming(
            &Request::get(url),
            |r, space| {
                assert!(r.body.is_empty() && space.is_some() && !r.mime.is_empty());
                assert!(head.replace(began.elapsed()).is_none());
                true
            },
            |d| {
                data.push((began.elapsed(), d.to_vec()));
                true
            },
        )
        .unwrap();
    assert!(f.response.body.is_empty());
    assert_eq!(f.decoded_bytes as usize, data.iter().map(|(_, d)| d.len()).sum::<usize>());
    (head.unwrap(), data)
}

#[test]
fn pieces_arrive_before_the_body_ends_in_every_encoding() {
    let texts = ["first piece ".repeat(200), "second piece ".repeat(200)];
    let gzip = {
        let mut w = GzEncoder::new(Vec::new(), Compression::default());
        w.write_all(texts[0].as_bytes()).unwrap();
        w.flush().unwrap();
        let cut = w.get_ref().len();
        w.write_all(texts[1].as_bytes()).unwrap();
        let all = w.finish().unwrap();
        vec![all[..cut].to_vec(), all[cut..].to_vec()]
    };
    let br = {
        let mut w = brotli::CompressorWriter::new(Vec::new(), 4096, 5, 20);
        w.write_all(texts[0].as_bytes()).unwrap();
        w.flush().unwrap();
        let cut = w.get_ref().len();
        w.write_all(texts[1].as_bytes()).unwrap();
        let all = w.into_inner();
        vec![all[..cut].to_vec(), all[cut..].to_vec()]
    };
    let plain = texts.iter().map(|t| t.clone().into_bytes()).collect();
    for (encoding, parts) in [("identity", plain), ("gzip", gzip), ("br", br)] {
        let url = trickle(&format!("Content-Type: text/html\r\nContent-Encoding: {encoding}\r\n"), parts);
        let (head, data) = collect(&Client::new(ClientConfig::default()), &url);
        assert!(head < PAUSE, "{encoding}: head after {head:?}");
        let early: Vec<u8> = data.iter().filter(|(t, _)| *t < PAUSE).flat_map(|(_, d)| d.clone()).collect();
        assert_eq!(String::from_utf8(early).unwrap(), texts[0], "{encoding}");
        let all: Vec<u8> = data.into_iter().flat_map(|(_, d)| d).collect();
        assert_eq!(String::from_utf8(all).unwrap(), texts.concat(), "{encoding}");
    }
}

#[test]
fn the_head_waits_for_the_bytes_its_type_is_taken_from() {
    let c = Client::new(ClientConfig::default());
    let url = trickle("", vec![b"<!doc".to_vec(), b"type html><p>x".to_vec()]);
    let mut mime = String::new();
    let f = c.fetch_streaming(&Request::get(url), |r, _| { mime = r.mime.clone(); true }, |_| true).unwrap();
    assert_eq!((mime.as_str(), f.response.mime.as_str(), f.decoded_bytes), ("text/html", "text/html", 19));
    // An empty body has a head too.
    let srv = serve(|_| http(200, &[], b""));
    let mut heads = 0;
    c.fetch_streaming(&Request::get(srv.url("/")), |_, _| { heads += 1; true }, |_| panic!("no data")).unwrap();
    assert_eq!(heads, 1);
}

#[test]
fn cancelling_stops_the_transfer_and_frees_the_connection() {
    let url = trickle("Content-Type: text/html\r\nCache-Control: max-age=60\r\n", vec![b"abc".to_vec(); 50]);
    let c = Client::new(ClientConfig { max_connections_per_host: 1, max_connections_total: 1, ..ClientConfig::default() });
    for round in 0..4 {
        let began = Instant::now();
        let e = c.fetch_streaming(&Request::get(&url), |_, _| round % 2 == 0, |d| d.is_empty()).unwrap_err();
        assert_eq!(e, NetError::Cancelled);
        // With one connection allowed, a leaked permit would make the next round wait.
        assert!(began.elapsed() < PAUSE, "round {round} took {:?}", began.elapsed());
        assert_eq!(c.live_connections(), 0);
    }
    assert_eq!(c.memory_usage(), 0);
}

#[test]
fn limits_hold_and_nothing_past_them_is_handed_on() {
    let body = vec![b'x'; 100_000];
    let known = serve(move |_| http(200, &[("Content-Type", "text/plain")], &body));
    let unknown = trickle("Content-Type: text/plain\r\n", vec![vec![b'x'; 100_000]]);
    let mut w = GzEncoder::new(Vec::new(), Compression::best());
    w.write_all(&vec![0; 10_000_000]).unwrap();
    let bomb = w.finish().unwrap();
    let packed = serve(move |_| http(200, &[("Content-Type", "text/plain"), ("Content-Encoding", "gzip")], &bomb));
    let c = Client::new(ClientConfig::default());
    for url in [known.url("/"), unknown, packed.url("/")] {
        let mut req = Request::get(url);
        req.max_response_bytes = Some(50_000);
        let mut got = 0;
        let e = c.fetch_streaming(&req, |_, _| true, |d| { got += d.len(); true }).unwrap_err();
        assert_eq!(e, NetError::TooLarge { limit: 50_000 });
        assert!(got <= 50_000, "{got}");
    }
    // Inside the size limit, a body that expands beyond all measure still ends.
    let mut out = Vec::new();
    let mut w = brotli::CompressorWriter::new(&mut out, 4096, 5, 22);
    for _ in 0..100 {
        w.write_all(&vec![0; 1 << 20]).unwrap();
    }
    drop(w);
    let bomb = serve(move |_| http(200, &[("Content-Type", "text/plain"), ("Content-Encoding", "br")], &out));
    let mut got = 0;
    let e = c.fetch_streaming(&Request::get(bomb.url("/")), |_, _| true, |d| { got += d.len(); true }).unwrap_err();
    assert!(matches!(e, NetError::TooLarge { .. }) && got <= 17 << 20, "{e:?} after {got}");
}

#[test]
fn a_cut_body_is_an_error_and_not_cached() {
    let url = trickle("Content-Type: text/html\r\nContent-Length: 10\r\nCache-Control: max-age=60\r\n", vec![b"abc".to_vec()]);
    let c = Client::new(ClientConfig::default());
    let mut got = Vec::new();
    let e = c.fetch_streaming(&Request::get(url), |_, _| true, |d| { got.extend_from_slice(d); true });
    assert!(e.is_err());
    assert_eq!((got.as_slice(), c.memory_usage()), (&b"abc"[..], 0));
}

#[test]
fn the_cache_is_filled_and_answers_through_the_same_callbacks() {
    let body: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let sent = body.clone();
    let srv = serve(move |r| match (r.path.as_str(), r.header("if-none-match")) {
        ("/tag", Some(_)) => http(304, &[], b""),
        ("/tag", None) => http(200, &[("ETag", "\"1\""), ("Cache-Control", "no-cache"), ("Content-Type", "text/css")], &sent),
        _ => http(200, &[("Cache-Control", "max-age=60"), ("Content-Type", "text/css")], &sent),
    });
    let c = Client::new(ClientConfig::default());
    for (path, second) in [("/", CacheOutcome::Hit), ("/tag", CacheOutcome::Revalidated)] {
        for (i, outcome) in [CacheOutcome::Network, second, second].into_iter().enumerate() {
            let (mut heads, mut got, mut pieces) = (0, Vec::new(), 0);
            let req = Request::get(srv.url(path));
            let on_data = |d: &[u8]| { got.extend_from_slice(d); pieces += 1; true };
            let f = c.fetch_streaming(&req, |r, s| { heads += 1; r.mime == "text/css" && s.is_some() }, on_data).unwrap();
            assert_eq!((f.cache, f.decoded_bytes, heads), (outcome, 300_000, 1), "{path} {i}");
            assert!(pieces > 1 && got == body);
            assert!(f.address_space.is_some() && f.response.body.is_empty());
        }
        assert_eq!(c.fetch(&Request::get(srv.url(path))).unwrap().body, body);
        let e = c.fetch_streaming(&Request::get(srv.url(path)), |_, _| true, |_| false).unwrap_err();
        assert_eq!(e, NetError::Cancelled);
    }
    assert!(c.memory_usage() >= 600_000);
}

#[test]
fn redirects_and_cookies_come_before_the_head() {
    let srv = serve(|r| match r.path.as_str() {
        "/a" => http(302, &[("Location", "/b"), ("Set-Cookie", "a=1")], b"moved"),
        _ => http(200, &[("Content-Type", "text/html"), ("Set-Cookie", "b=2")], b"here"),
    });
    let jar = Arc::new(MemoryCookieJar::new());
    let c = Client::new(ClientConfig { cookie_jar: Some(jar.clone()), ..ClientConfig::default() });
    let mut heads = Vec::new();
    c.fetch_streaming(
        &Request::get(srv.url("/a")),
        |r, _| {
            use lean_net::CookieJar;
            let url = url::Url::parse(&r.final_url).unwrap();
            heads.push((r.status, url.path().to_string(), jar.cookies_for(&url).unwrap()));
            true
        },
        |d| d == b"here",
    )
    .unwrap();
    assert_eq!(heads, [(200, "/b".to_string(), "a=1; b=2".to_string())]);
}

#[test]
fn local_schemes_use_the_callbacks_too() {
    let c = Client::new(ClientConfig::default());
    let path = std::env::temp_dir().join(format!("lean-net-stream-{}.html", std::process::id()));
    std::fs::write(&path, "<p>".repeat(50_000)).unwrap();
    let file = url::Url::from_file_path(&path).unwrap().to_string();
    for (url, mime, size) in [(file.as_str(), "text/html", 150_000), ("data:text/css,a", "text/css", 1), ("about:blank", "text/html", 0)] {
        let (mut seen, mut got) = (String::new(), 0);
        let f = c.fetch_streaming(&Request::get(url), |r, _| { seen = r.mime.clone(); true }, |d| { got += d.len(); true }).unwrap();
        assert_eq!((seen.as_str(), got, f.decoded_bytes as usize), (mime, size, size), "{url}");
        assert_eq!(c.fetch(&Request::get(url)).unwrap().body.len(), size);
    }
    std::fs::remove_file(path).unwrap();
}

// ---------------------------------------------------------------- idle timeout, cancel, early hints

fn quiet_config() -> ClientConfig {
    ClientConfig { read_timeout: Some(Duration::from_millis(150)), default_timeout: Some(Duration::from_millis(600)), cache_budget_bytes: 0, ..ClientConfig::default() }
}

#[test]
fn idle_timeout_never_lets_a_quiet_stream_live_and_after_cuts_it() {
    use lean_net::IdleTimeout;
    // 400 ms between the pieces; the default read timeout is 150 ms and the total 600 ms.
    let url = trickle("Content-Type: text/event-stream\r\n", vec![b"data: 1\n\n".to_vec(), b"data: 2\n\n".to_vec(), b"data: 3\n\n".to_vec()]);
    let c = Client::new(quiet_config());
    let mut body = Vec::new();
    let r = c.fetch_streaming(&Request::get(&url), |_, _| true, |d| { body.extend_from_slice(d); true });
    assert!(matches!(r, Err(NetError::Timeout)), "default limits cut a quiet stream: {r:?}");

    let mut req = Request::get(&url);
    req.idle_timeout = IdleTimeout::Never;
    let began = Instant::now();
    let mut body = Vec::new();
    c.fetch_streaming(&req, |_, _| true, |d| { body.extend_from_slice(d); true }).unwrap();
    assert_eq!(body, b"data: 1\n\ndata: 2\n\ndata: 3\n\n");
    assert!(began.elapsed() > Duration::from_millis(750), "the stream lasted past the 600 ms total timeout");

    req.idle_timeout = IdleTimeout::After(Duration::from_millis(200));
    let r = c.fetch_streaming(&req, |_, _| true, |_| true);
    assert!(matches!(r, Err(NetError::Timeout)), "{r:?}");
    req.idle_timeout = IdleTimeout::After(Duration::from_millis(900));
    c.fetch_streaming(&req, |_, _| true, |_| true).unwrap();
}

#[test]
fn a_stream_still_has_a_head_timeout() {
    use lean_net::IdleTimeout;
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for s in l.incoming().flatten() {
            held.push(s); // accepts, never answers
        }
    });
    let c = Client::new(quiet_config());
    let mut req = Request::get(&url);
    req.idle_timeout = IdleTimeout::Never;
    let began = Instant::now();
    let r = c.fetch_streaming(&req, |_, _| true, |_| true);
    assert!(matches!(r, Err(NetError::Timeout)), "{r:?}");
    assert!(began.elapsed() < Duration::from_millis(1000), "{:?}", began.elapsed());
}

/// Head and one piece, then silence for 30 s.
fn stalling_server() -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut s = s;
                let _ = s.read(&mut [0; 4096]);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: hi\n\n");
                std::thread::sleep(Duration::from_secs(30));
            });
        }
    });
    url
}

#[test]
fn cancel_from_another_thread_ends_a_blocked_read_at_once_and_frees_the_slot() {
    use lean_net::{CancelHandle, IdleTimeout};
    let url = stalling_server();
    let c = Client::new(ClientConfig { max_connections_per_host: 1, cache_budget_bytes: 0, ..ClientConfig::default() });
    let mut best = Duration::MAX;
    for _ in 0..5 {
        let cancel = CancelHandle::new();
        let mut req = Request::get(&url);
        req.idle_timeout = IdleTimeout::Never;
        req.cancel = Some(cancel.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        let took = std::thread::scope(|sc| {
            let h = sc.spawn(|| c.fetch_streaming(&req, |_, _| true, |_| { let _ = tx.send(()); true }));
            rx.recv_timeout(Duration::from_secs(5)).expect("the first piece");
            std::thread::sleep(Duration::from_millis(50)); // now it sits in a read
            let t = Instant::now();
            cancel.cancel();
            let r = h.join().unwrap();
            assert!(matches!(r, Err(NetError::Cancelled)), "{r:?}");
            t.elapsed()
        });
        assert!(took < Duration::from_millis(500), "{took:?}");
        best = best.min(took);
        // The only slot of the origin is free at once (a second fetch would wait for it).
        assert_eq!(c.live_connections(), 0, "the connection is closed");
    }
    assert!(best <= Duration::from_millis(50), "best of 5: {best:?}");
}

#[test]
fn cancel_before_and_after_a_fetch_is_harmless() {
    use lean_net::CancelHandle;
    let srv = serve(|_| http(200, &[("Content-Type", "text/plain")], b"ok"));
    let c = Client::new(ClientConfig::default());
    let cancel = CancelHandle::new();
    let mut req = Request::get(srv.url("/"));
    req.cancel = Some(cancel.clone());
    assert_eq!(c.fetch(&req).unwrap().body, b"ok");
    cancel.cancel(); // after: nothing to cancel, and the pooled connection is not touched
    assert_eq!(c.fetch(&Request::get(srv.url("/"))).unwrap().body, b"ok");
    assert_eq!(srv.conns(), 1, "the idle connection survived a late cancel");
    assert!(matches!(c.fetch(&req), Err(NetError::Cancelled)), "a cancelled handle fails at once");
}

#[test]
fn early_hints_reach_the_caller_before_the_final_head_on_http1() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut s = s;
                let _ = s.read(&mut [0; 4096]);
                let _ = s.write_all(b"HTTP/1.1 103 Early Hints\r\nLink: </a.css>; rel=preload; as=style\r\n\r\n");
                std::thread::sleep(Duration::from_millis(300));
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 2\r\n\r\nhi");
            });
        }
    });
    let c = Client::new(ClientConfig { cache_budget_bytes: 0, ..ClientConfig::default() });
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let s2 = seen.clone();
    let mut req = Request::get(&url);
    req.early_hints = Some(lean_net::EarlyHints(Arc::new(move |h| s2.lock().unwrap().push((Instant::now(), h.to_vec())))));
    let began = Instant::now();
    let mut head_at = None;
    let r = c.fetch_streaming(&req, |r, _| { assert_eq!(r.status, 200); head_at = Some(Instant::now()); true }, |_| true).unwrap();
    assert_eq!(r.response.status, 200);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].1, vec![("link".to_string(), "</a.css>; rel=preload; as=style".to_string())]);
    assert!(seen[0].0 - began < Duration::from_millis(200));
    assert!(head_at.unwrap() - seen[0].0 > Duration::from_millis(200));
}
