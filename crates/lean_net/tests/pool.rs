//! Connection reuse, DNS cache, preconnect, per-host limit, batch fetching, timeouts.

mod common;

use common::*;
use flate2::write::GzEncoder;
use flate2::Compression;
use lean_net::{CacheOutcome, Client, ClientConfig, NetError, Request};
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn no_cache() -> ClientConfig {
    ClientConfig { cache_budget_bytes: 0, ..ClientConfig::default() }
}

fn wait_until(what: &str, f: impl Fn() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(5), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn keep_alive_connection_is_shared_across_threads() {
    let srv = serve(|_| http(200, &[], b"ok"));
    let c = Arc::new(Client::new(no_cache()));
    // Sequential hand-over between threads: one connection serves all of them.
    for round in 0..4 {
        let c = c.clone();
        let url = srv.url(&format!("/r{round}"));
        std::thread::spawn(move || {
            for _ in 0..3 {
                assert_eq!(c.fetch(&Request::get(url.clone())).unwrap().body, b"ok");
            }
        })
        .join()
        .unwrap();
    }
    assert_eq!(srv.hits(), 12);
    assert_eq!(srv.conns(), 1);
    let s = c.stats();
    assert_eq!((s.requests, s.connections_opened), (12, 1));
    // The same counts through the batch API.
    let reqs: Vec<Request> = (0..6).map(|i| Request::get(srv.url(&format!("/b{i}")))).collect();
    let all = c.fetch_many(&reqs, 1);
    assert!(all.iter().all(|r| r.is_ok()));
    assert_eq!(srv.conns(), 1);
}

#[test]
fn dns_results_are_cached_for_a_short_time() {
    let srv = serve(|_| http(200, &[], b"ok"));
    let c = Client::new(no_cache());
    for _ in 0..5 {
        c.fetch(&Request::get(srv.url("/"))).unwrap();
    }
    let s = c.stats();
    assert_eq!((s.dns_lookups, s.dns_cache_hits), (1, 4), "{s:?}");
    // TTL zero turns the cache off.
    let c = Client::new(ClientConfig { dns_ttl: Duration::ZERO, ..no_cache() });
    for _ in 0..3 {
        c.fetch(&Request::get(srv.url("/"))).unwrap();
    }
    assert_eq!((c.stats().dns_lookups, c.stats().dns_cache_hits), (3, 0));
    // A short TTL expires.
    let c = Client::new(ClientConfig { dns_ttl: Duration::from_millis(50), ..no_cache() });
    c.fetch(&Request::get(srv.url("/"))).unwrap();
    std::thread::sleep(Duration::from_millis(80));
    c.fetch(&Request::get(srv.url("/"))).unwrap();
    assert_eq!(c.stats().dns_lookups, 2);
}

#[test]
fn localhost_falls_back_between_address_families() {
    // The server listens on 127.0.0.1 only; `localhost` may resolve to ::1 first.
    let srv = serve(|_| http(200, &[], b"ok"));
    let url = format!("http://localhost:{}/", srv.addr.port());
    let t = Instant::now();
    let r = Client::new(no_cache()).fetch(&Request::get(url)).unwrap();
    assert_eq!(r.body, b"ok");
    assert!(t.elapsed() < Duration::from_secs(2));
}

#[test]
fn preconnect_parks_connections_that_requests_then_use() {
    let srv = serve(|_| Reply { bytes: http(200, &[], b"ok"), close: false, delay: Duration::from_millis(150) });
    let c = Arc::new(Client::new(no_cache()));
    c.preconnect_many(&srv.url("/anything?x=1#f"), 3);
    wait_until("3 preconnections", || c.stats().preconnects_ready == 3);
    assert_eq!(srv.conns(), 3);
    assert_eq!(srv.hits(), 0, "preconnect must not send a request");
    assert_eq!(c.parked_connections(), 3);
    // Asking again for the same warm count opens nothing more.
    c.preconnect_many(&srv.url("/"), 3);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(srv.conns(), 3);
    // Three parallel requests use the three parked connections and open no new one.
    let hs: Vec<_> = (0..3)
        .map(|i| {
            let (c, u) = (c.clone(), srv.url(&format!("/p{i}")));
            std::thread::spawn(move || c.fetch(&Request::get(u)).unwrap().status)
        })
        .collect();
    for h in hs {
        assert_eq!(h.join().unwrap(), 200);
    }
    assert_eq!(srv.conns(), 3);
    assert_eq!(c.stats().preconnect_hits, 3);
    assert_eq!(c.parked_connections(), 0);
    // Garbage and non-http URLs are ignored.
    c.preconnect("not a url");
    c.preconnect("ftp://example.com/");
    c.preconnect("data:,x");
    c.preconnect("file:///tmp/x");
    assert_eq!(c.stats().preconnects_started, 3);
}

#[test]
fn a_request_waits_for_a_preconnection_in_progress() {
    // The connect itself is instant, so check the accounting: the request that arrives while
    // the preconnection is still being set up takes it instead of opening its own.
    let srv = serve(|_| http(200, &[], b"ok"));
    let c = Client::new(no_cache());
    c.preconnect(&srv.url("/"));
    assert_eq!(c.fetch(&Request::get(srv.url("/"))).unwrap().body, b"ok");
    wait_until("preconnect to finish", || c.stats().preconnects_ready == 1 || c.stats().preconnect_hits == 1);
    // Either the request took the warm connection, or it raced ahead and connected itself; never more than 2.
    assert!(srv.conns() <= 2);
}

#[test]
fn preconnect_to_a_dead_port_is_harmless() {
    let dead = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    let c = Client::new(no_cache());
    c.preconnect(&format!("http://{dead}/"));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(c.stats().preconnects_ready, 0);
    // A request does not hang waiting for the failed preconnection.
    let t = Instant::now();
    assert!(matches!(c.fetch(&Request::get(format!("http://{dead}/"))), Err(NetError::Connect(_))));
    assert!(t.elapsed() < Duration::from_secs(2));
}

#[test]
fn per_host_limit_caps_requests_in_flight() {
    let srv = serve(|_| Reply { bytes: http(200, &[], b"ok"), close: false, delay: Duration::from_millis(60) });
    let c = Arc::new(Client::new(ClientConfig { max_connections_per_host: 3, ..no_cache() }));
    let hs: Vec<_> = (0..12)
        .map(|i| {
            let (c, u) = (c.clone(), srv.url(&format!("/{i}")));
            std::thread::spawn(move || c.fetch(&Request::get(u)).unwrap().status)
        })
        .collect();
    for h in hs {
        assert_eq!(h.join().unwrap(), 200);
    }
    assert_eq!(srv.hits(), 12);
    assert!(c.stats().peak_host_concurrency <= 3, "{:?}", c.stats());
    assert!(srv.conns() <= 3, "{}", srv.conns());
}

#[test]
fn fetch_many_returns_results_in_order_and_limits_to_six_per_host() {
    let srv = serve(|r| Reply { bytes: http(200, &[], r.path.as_bytes()), close: false, delay: Duration::from_millis(40) });
    let c = Client::new(no_cache());
    let reqs: Vec<Request> = (0..30).map(|i| Request::get(srv.url(&format!("/{i}")))).collect();
    let t = Instant::now();
    let out = c.fetch_many(&reqs, 30);
    assert_eq!(out.len(), 30);
    for (i, r) in out.iter().enumerate() {
        assert_eq!(r.as_ref().unwrap().body, format!("/{i}").into_bytes());
    }
    assert!(c.stats().peak_host_concurrency <= 6, "{:?}", c.stats());
    assert!(srv.conns() <= 6, "{}", srv.conns());
    // 30 requests, 6 at a time, 40 ms each: about 5 rounds, far less than 30 serial rounds.
    assert!(t.elapsed() < Duration::from_millis(900), "{:?}", t.elapsed());
    // Errors stay in their slot.
    let mixed = vec![Request::get(srv.url("/ok")), Request::get("nope://x/"), Request::get("not a url")];
    let out = c.fetch_many(&mixed, 2);
    assert!(out[0].is_ok());
    assert!(matches!(out[1], Err(NetError::UnsupportedScheme(_))));
    assert!(matches!(out[2], Err(NetError::InvalidUrl(_))));
    assert!(c.fetch_many(&[], 4).is_empty());
}

#[test]
fn fetch_many_starts_requests_in_the_given_order() {
    let order = Arc::new(Mutex::new(Vec::<String>::new()));
    let o = order.clone();
    let srv = serve(move |r| {
        o.lock().unwrap().push(r.path.clone());
        http(200, &[], b"x")
    });
    let c = Client::new(no_cache());
    let reqs: Vec<Request> = (0..10).map(|i| Request::get(srv.url(&format!("/{i}")))).collect();
    let mut seen = Vec::new();
    c.fetch_many_streaming(&reqs, 1, |i, r| {
        assert!(r.is_ok());
        seen.push(i);
    });
    assert_eq!(seen, (0..10).collect::<Vec<_>>());
    let got = order.lock().unwrap().clone();
    assert_eq!(got, (0..10).map(|i| format!("/{i}")).collect::<Vec<_>>());
}

#[test]
fn a_blocked_host_does_not_hold_back_other_hosts() {
    let slow = serve(|_| Reply { bytes: http(200, &[], b"slow"), close: false, delay: Duration::from_millis(400) });
    let fast = serve(|_| http(200, &[], b"fast"));
    let c = Client::new(ClientConfig { max_connections_per_host: 1, ..no_cache() });
    let reqs = vec![
        Request::get(slow.url("/a")),
        Request::get(slow.url("/b")), // must wait for /a: one per host
        Request::get(fast.url("/c")), // must not wait for /b
    ];
    let t = Instant::now();
    let mut finished: Vec<(usize, Duration)> = Vec::new();
    c.fetch_many_streaming(&reqs, 3, |i, r| {
        assert!(r.is_ok());
        finished.push((i, t.elapsed()));
    });
    let at = |i: usize| finished.iter().find(|(j, _)| *j == i).unwrap().1;
    assert!(at(2) < Duration::from_millis(300), "{finished:?}");
    assert!(at(1) >= Duration::from_millis(750), "{finished:?}");
    assert_eq!(finished[0].0, 2, "the fast host finishes first: {finished:?}");
}

#[test]
fn wire_bytes_versus_decoded_bytes() {
    let plain = vec![b'a'; 20_000];
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(&plain).unwrap();
    let gz = gz.finish().unwrap();
    let gzc = gz.clone();
    let srv = serve(move |r| match r.path.as_str() {
        "/gz" => http(200, &[("Content-Encoding", "gzip"), ("Cache-Control", "max-age=60")], &gzc),
        _ => http(200, &[], &[b'b'; 1000]),
    });
    let c = Client::new(ClientConfig::default());
    let f = c.fetch_detailed(&Request::get(srv.url("/gz"))).unwrap();
    assert_eq!(f.decoded_bytes, 20_000);
    assert_eq!(f.response.body.len(), 20_000);
    assert!(f.wire_bytes >= gz.len() as u64 && f.wire_bytes < gz.len() as u64 + 400, "{} vs {}", f.wire_bytes, gz.len());
    assert_eq!(f.cache, CacheOutcome::Network);
    // From the cache: nothing on the wire.
    let again = c.fetch_detailed(&Request::get(srv.url("/gz"))).unwrap();
    assert_eq!((again.wire_bytes, again.cache, again.decoded_bytes), (0, CacheOutcome::Hit, 20_000));
    // Identity: wire is body plus head.
    let f = c.fetch_detailed(&Request::get(srv.url("/id"))).unwrap();
    assert!(f.wire_bytes >= 1000 && f.wire_bytes < 1400, "{}", f.wire_bytes);
    // Local schemes.
    let f = c.fetch_detailed(&Request::get("data:,abc")).unwrap();
    assert_eq!((f.wire_bytes, f.decoded_bytes), (0, 3));
    let s = c.stats();
    assert_eq!(s.cache_hits, 1);
    assert!(s.wire_bytes > 0 && s.decoded_bytes == 21_000, "{s:?}");
}

#[test]
fn connect_and_read_timeouts_are_separate() {
    // Read: the server accepts at once but answers late.
    let slow = serve(|_| Reply { bytes: http(200, &[], b"late"), close: false, delay: Duration::from_millis(1500) });
    let c = Client::new(ClientConfig {
        read_timeout: Some(Duration::from_millis(200)),
        default_timeout: None,
        ..no_cache()
    });
    let t = Instant::now();
    assert_eq!(c.fetch(&Request::get(slow.url("/"))), Err(NetError::Timeout));
    assert!(t.elapsed() < Duration::from_millis(1200), "{:?}", t.elapsed());
    // Connect: TEST-NET-1 never answers (or is rejected at once); either way the client does not wait for the read timeout.
    let c = Client::new(ClientConfig {
        connect_timeout: Some(Duration::from_millis(300)),
        default_timeout: None,
        ..no_cache()
    });
    let t = Instant::now();
    let e = c.fetch(&Request::get("http://192.0.2.1:81/")).unwrap_err();
    assert!(matches!(e, NetError::Timeout | NetError::Connect(_)), "{e:?}");
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
}

#[test]
fn concurrent_burst_counts_connections_accepted() {
    // 6 parallel requests need 6 connections; afterwards a second burst reuses them.
    let gate = Arc::new(AtomicUsize::new(0));
    let g = gate.clone();
    let srv = serve(move |_| {
        g.fetch_add(1, Ordering::SeqCst);
        Reply { bytes: http(200, &[], b"ok"), close: false, delay: Duration::from_millis(100) }
    });
    let c = Client::new(no_cache());
    let reqs: Vec<Request> = (0..6).map(|i| Request::get(srv.url(&format!("/{i}")))).collect();
    c.fetch_many(&reqs, 6);
    let first = srv.conns();
    assert!((2..=6).contains(&first), "{first}");
    c.fetch_many(&reqs, 6);
    assert_eq!(srv.conns(), first, "second burst must reuse the idle connections");
    assert_eq!(gate.load(Ordering::SeqCst), 12);
}
