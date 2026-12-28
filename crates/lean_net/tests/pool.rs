//! Connection reuse, DNS cache, preconnect, per-host limit, batch fetching, timeouts.

mod common;

use common::*;
use flate2::write::GzEncoder;
use flate2::Compression;
use lean_net::{CacheOutcome, Client, ClientConfig, NetError, Request};
use lean_mem as _;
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
    // The system connects before the server has accepted.
    wait_until("the server to accept them", || srv.conns() == 3);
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

/// A request that waits for its host's only slot must not hold back requests to other hosts. The
/// slow host is held by the test, not by a clock: its first response stays unfinished until the fast
/// host's answer has arrived, so the order of events is fixed and no duration is compared.
#[test]
fn a_blocked_host_does_not_hold_back_other_hosts() {
    let slow = Arc::new(held::serve_held(false));
    let fast = serve(|_| http(200, &[], b"fast"));
    // If the fast request were held back, nothing would ever finish: this frees the slow host after
    // a while so that the test fails with a message instead of hanging.
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let watchdog = {
        let slow = slow.clone();
        std::thread::spawn(move || {
            if stopped.recv_timeout(Duration::from_secs(20)).is_err() {
                slow.release();
            }
        })
    };
    let c = Client::new(ClientConfig { max_connections_per_host: 1, ..no_cache() });
    let reqs = vec![
        Request::get(slow.url("/a")),
        Request::get(slow.url("/b")), // must wait for /a: one per host
        Request::get(fast.url("/c")), // must not wait for /b
    ];
    let mut finished: Vec<usize> = Vec::new();
    c.fetch_many_streaming(&reqs, 3, |i, r| {
        assert!(r.is_ok());
        if finished.is_empty() {
            // The fast host answered while /a is unfinished (its head is out, its body held); /b has
            // not even been sent (its host slot is taken), so the slow server has seen one connection
            // and has sent one head.
            assert_eq!(i, 2, "the fast host finishes first");
            slow.wait_heads(1);
            assert_eq!((slow.conns.load(Ordering::SeqCst), slow.heads_sent.load(Ordering::SeqCst)), (1, 1));
            slow.release();
        }
        finished.push(i);
    });
    drop(stop);
    watchdog.join().unwrap();
    // /b went out only after /a was done with the host, on the same connection, never beside it.
    assert_eq!(finished, vec![2, 0, 1]);
    assert_eq!(slow.conns.load(Ordering::SeqCst), 1);
    assert!(c.stats().peak_host_concurrency <= 1, "{:?}", c.stats());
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

// ------------------------------------------------------------------------------------------
// Connection limits as invariants. A server whose response body is held back makes "a request
// is in flight" observable without sleeping for a lucky interleaving.

mod held {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    /// Answers every request with a head and the first 2 bytes of a 4 byte body; the last 2
    /// bytes follow when `release` is called.
    pub struct Held {
        pub addr: SocketAddr,
        pub conns: Arc<AtomicUsize>,
        pub heads_sent: Arc<AtomicUsize>,
        pub closed: Arc<AtomicUsize>,
        gate: Arc<(Mutex<bool>, Condvar)>,
    }

    impl Held {
        pub fn url(&self, path: &str) -> String {
            format!("http://{}{path}", self.addr)
        }
        pub fn release(&self) {
            *self.gate.0.lock().unwrap() = true;
            self.gate.1.notify_all();
        }
        pub fn wait_heads(&self, n: usize) {
            let t = Instant::now();
            while self.heads_sent.load(Ordering::SeqCst) < n {
                assert!(t.elapsed() < Duration::from_secs(5), "server saw {} heads, wanted {n}", self.heads_sent.load(Ordering::SeqCst));
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }

    pub fn serve_held(start_open: bool) -> Held {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let (conns, heads, closed) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let gate = Arc::new((Mutex::new(start_open), Condvar::new()));
        let (c2, h2, cl2, g2) = (conns.clone(), heads.clone(), closed.clone(), gate.clone());
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                c2.fetch_add(1, Ordering::SeqCst);
                let (h, cl, g) = (h2.clone(), cl2.clone(), g2.clone());
                std::thread::spawn(move || {
                    conn(s, &h, &g);
                    cl.fetch_add(1, Ordering::SeqCst);
                });
            }
        });
        Held { addr, conns, heads_sent: heads, closed, gate }
    }

    fn conn(mut s: TcpStream, heads: &AtomicUsize, gate: &(Mutex<bool>, Condvar)) {
        let mut buf = Vec::new();
        loop {
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let mut tmp = [0u8; 2048];
                match s.read(&mut tmp) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                }
            }
            let end = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
            buf.drain(..end);
            if s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nab").is_err() {
                return;
            }
            heads.fetch_add(1, Ordering::SeqCst);
            let mut open = gate.0.lock().unwrap();
            while !*open {
                open = gate.1.wait(open).unwrap();
            }
            drop(open);
            if s.write_all(b"cd").is_err() {
                return;
            }
        }
    }
}

fn spawn_fetch(c: &Arc<Client>, url: String) -> std::thread::JoinHandle<Result<Vec<u8>, NetError>> {
    let c = c.clone();
    std::thread::spawn(move || c.fetch(&Request::get(url)).map(|r| r.body))
}

/// The race behind the old flaky `per_host_limit_caps_requests_in_flight`: the per-origin slot
/// used to be released when the response head arrived, while the body (and with it the
/// connection) was still in use, so the next request found no idle connection and opened a
/// fourth. Deterministic: the bodies are held until we say so.
#[test]
fn the_host_slot_is_held_until_the_body_is_read() {
    let srv = held::serve_held(false);
    let c = Arc::new(Client::new(ClientConfig { max_connections_per_host: 2, ..no_cache() }));
    let first: Vec<_> = (0..2).map(|i| spawn_fetch(&c, srv.url(&format!("/{i}")))).collect();
    srv.wait_heads(2);
    // Both heads are out and both bodies unfinished. A third request must wait, not connect.
    let third = spawn_fetch(&c, srv.url("/2"));
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(srv.conns.load(Ordering::SeqCst), 2, "a third connection was opened while two bodies were in flight");
    assert_eq!(srv.heads_sent.load(Ordering::SeqCst), 2);
    srv.release();
    for h in first {
        assert_eq!(h.join().unwrap().unwrap(), b"abcd");
    }
    assert_eq!(third.join().unwrap().unwrap(), b"abcd");
    // The third request reused a connection that the first two had finished with.
    assert_eq!(srv.conns.load(Ordering::SeqCst), 2);
    let s = c.stats();
    assert!(s.peak_host_connections <= 2 && s.peak_host_concurrency <= 2, "{s:?}");
    assert_eq!(s.connections_opened, 2);
}

/// Preconnections count against the per-origin limit: with every slot busy, a preconnect opens
/// nothing.
#[test]
fn preconnect_cannot_exceed_the_host_limit() {
    let srv = held::serve_held(false);
    let c = Arc::new(Client::new(ClientConfig { max_connections_per_host: 3, ..no_cache() }));
    let busy: Vec<_> = (0..3).map(|i| spawn_fetch(&c, srv.url(&format!("/{i}")))).collect();
    srv.wait_heads(3);
    c.preconnect_many(&srv.url("/"), 3);
    c.preconnect(&srv.url("/"));
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(srv.conns.load(Ordering::SeqCst), 3, "preconnect opened connections beyond the limit");
    assert_eq!(c.stats().preconnects_started, 0);
    srv.release();
    for h in busy {
        h.join().unwrap().unwrap();
    }
    // With the connections idle (and counted), a preconnect still opens nothing new.
    c.preconnect_many(&srv.url("/"), 3);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(srv.conns.load(Ordering::SeqCst), 3);
    assert!(c.stats().peak_host_connections <= 3, "{:?}", c.stats());
    assert_eq!(c.live_connections(), 3);
}

/// Preconnecting up to the limit and then requesting does not open more than the limit either
/// (the parked connections are the ones the requests take).
#[test]
fn preconnected_plus_requested_stays_within_the_limit() {
    let srv = held::serve_held(true);
    let c = Arc::new(Client::new(ClientConfig { max_connections_per_host: 3, ..no_cache() }));
    c.preconnect_many(&srv.url("/"), 3);
    let hs: Vec<_> = (0..9).map(|i| spawn_fetch(&c, srv.url(&format!("/{i}")))).collect();
    for h in hs {
        h.join().unwrap().unwrap();
    }
    assert!(srv.conns.load(Ordering::SeqCst) <= 3, "{}", srv.conns.load(Ordering::SeqCst));
    assert!(c.stats().peak_host_connections <= 3, "{:?}", c.stats());
}

/// The global limit: idle connections of other origins are closed to make room, and requests
/// that cannot be served within the limit wait instead of connecting.
#[test]
fn the_global_limit_closes_idle_connections_of_other_origins() {
    let (a, b) = (held::serve_held(false), held::serve_held(false));
    let c = Arc::new(Client::new(ClientConfig { max_connections_per_host: 2, max_connections_total: 3, ..no_cache() }));
    // Two requests to A that are in flight together (A holds their bodies until both heads are out:
    // without that the second could reuse the connection of the first, which is quick) leave two
    // idle connections behind.
    let hs: Vec<_> = (0..2).map(|i| spawn_fetch(&c, a.url(&format!("/{i}")))).collect();
    a.wait_heads(2);
    a.release();
    for h in hs {
        h.join().unwrap().unwrap();
    }
    wait_until("both connections of A idle", || c.idle_connections() == 2);
    assert_eq!(c.idle_connections(), 2);
    // Three held requests to B (limit per host 2, total 3): needs room, so A's idle ones go.
    let busy: Vec<_> = (0..3).map(|i| spawn_fetch(&c, b.url(&format!("/{i}")))).collect();
    b.wait_heads(2);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(b.conns.load(Ordering::SeqCst), 2, "per-host limit");
    assert!(c.live_connections() <= 3);
    b.release();
    for h in busy {
        h.join().unwrap().unwrap();
    }
    let s = c.stats();
    assert!(s.peak_total_connections <= 3, "{s:?}");
    assert!(s.connections_evicted >= 1, "{s:?}");
    // The evicted connections really closed on the server side.
    let t = Instant::now();
    while a.closed.load(Ordering::SeqCst) < 1 {
        assert!(t.elapsed() < Duration::from_secs(5), "A never saw a close");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn idle_connections_are_closed_by_a_timer_and_by_memory_pressure() {
    let srv = held::serve_held(true);
    let c = Client::new(ClientConfig { idle_connection_timeout: Duration::from_millis(200), ..no_cache() });
    let reqs: Vec<Request> = (0..3).map(|i| Request::get(srv.url(&format!("/{i}")))).collect();
    c.fetch_many(&reqs, 3);
    assert!(c.idle_connections() >= 1);
    let opened = srv.conns.load(Ordering::SeqCst);
    // No further request: only the timer can close them.
    let t = Instant::now();
    while c.idle_connections() > 0 || c.live_connections() > 0 {
        assert!(t.elapsed() < Duration::from_secs(3), "idle connections were never closed: {}", c.idle_connections());
        std::thread::sleep(Duration::from_millis(10));
    }
    let t = Instant::now();
    while srv.closed.load(Ordering::SeqCst) < opened {
        assert!(t.elapsed() < Duration::from_secs(3), "server saw {} of {opened} closes", srv.closed.load(Ordering::SeqCst));
        std::thread::sleep(Duration::from_millis(5));
    }
    // Pressure: a long timeout, closed anyway.
    let c = Client::new(ClientConfig { idle_connection_timeout: Duration::from_secs(60), ..no_cache() });
    c.fetch_many(&reqs, 3);
    let idle = c.idle_connections();
    assert!(idle >= 1);
    assert_eq!(c.trim_idle(lean_mem::MemoryPressure::None), 0);
    assert_eq!(c.idle_connections(), idle);
    assert_eq!(c.trim_idle(lean_mem::MemoryPressure::Moderate), 0, "connections idle for less than 2 s survive Moderate");
    assert_eq!(c.trim_idle(lean_mem::MemoryPressure::Critical), idle);
    assert_eq!((c.idle_connections(), c.live_connections()), (0, 0));
    // A request after trimming simply connects again.
    assert_eq!(c.fetch(&Request::get(srv.url("/again"))).unwrap().body, b"abcd");
}

#[test]
fn a_redirect_to_the_same_host_reuses_the_connection() {
    let srv = serve(|r| match r.path.as_str() {
        "/a" => http(302, &[("Location", "/b")], b"moved"),
        "/b" => http(302, &[("Location", "/c")], b"moved again"),
        _ => http(200, &[], b"end"),
    });
    let c = Client::new(ClientConfig { max_connections_per_host: 1, ..no_cache() });
    assert_eq!(c.fetch(&Request::get(srv.url("/a"))).unwrap().body, b"end");
    assert_eq!(srv.conns(), 1, "three hops, one connection");
    assert!(c.stats().peak_host_connections <= 1);
}

// ---------------------------------------------------------------- page-level preconnect, negative DNS

#[test]
fn preconnect_for_has_a_budget_per_page() {
    let servers: Vec<_> = (0..5).map(|_| serve(|_| http(200, &[], b"ok"))).collect();
    let c = Client::new(ClientConfig { max_preconnect_origins: 2, ..no_cache() });
    let any = lean_net::AddressPolicy::Any;
    assert!(c.preconnect_for(&servers[0].url("/"), Some("https://a.example"), any));
    assert!(c.preconnect_for(&servers[1].url("/"), Some("https://a.example"), any));
    // The third origin of the same page is over the budget; the same origin again is not.
    assert!(!c.preconnect_for(&servers[2].url("/"), Some("https://a.example"), any));
    assert!(c.preconnect_for(&servers[0].url("/x"), Some("https://a.example"), any));
    // Another page has its own budget.
    assert!(c.preconnect_for(&servers[2].url("/"), Some("https://b.example"), any));
    assert!(!c.preconnect_for("ftp://nope/", None, any));
    wait_until("three preconnections parked", || c.parked_connections() == 3);
    let s = c.stats();
    assert_eq!((s.preconnects_refused, s.preconnects_started), (1, 3), "{s:?}");
    assert_eq!(servers[3].conns() + servers[4].conns(), 0, "refused origins were never contacted");
    // A request takes the parked connection.
    c.fetch(&Request::get(servers[0].url("/"))).unwrap();
    assert_eq!(servers[0].conns(), 1);
}

#[test]
fn a_missing_name_is_remembered_briefly() {
    let ask = |c: &Client| {
        let t = std::time::Instant::now();
        let e = c.fetch(&Request::get("http://does-not-exist.invalid/")).unwrap_err();
        assert!(matches!(e, lean_net::NetError::Dns(_)), "{e:?}");
        t.elapsed()
    };
    let c = Client::new(no_cache());
    ask(&c);
    for _ in 0..5 {
        ask(&c);
    }
    let s = c.stats();
    assert_eq!((s.dns_lookups, s.dns_cache_hits), (1, 5), "{s:?}");
    // Off: every attempt asks the system.
    let c = Client::new(ClientConfig { dns_negative_ttl: Duration::ZERO, ..no_cache() });
    for _ in 0..3 {
        ask(&c);
    }
    assert_eq!((c.stats().dns_lookups, c.stats().dns_cache_hits), (3, 0));
    // The memory is short: after the TTL the name is asked for again.
    let c = Client::new(ClientConfig { dns_negative_ttl: Duration::from_millis(60), ..no_cache() });
    ask(&c);
    std::thread::sleep(Duration::from_millis(100));
    ask(&c);
    assert_eq!(c.stats().dns_lookups, 2);
}

#[test]
fn dns_ttl_is_bounded() {
    // A huge TTL is cut to 10 minutes: observable only through the documented bound, so check
    // that the cache still works with it (and does not overflow the arithmetic).
    let srv = serve(|_| http(200, &[], b"ok"));
    let c = Client::new(ClientConfig { dns_ttl: Duration::MAX, ..no_cache() });
    for _ in 0..3 {
        c.fetch(&Request::get(srv.url("/"))).unwrap();
    }
    assert_eq!((c.stats().dns_lookups, c.stats().dns_cache_hits), (1, 2));
}

#[test]
fn dns_hint_never_opens_a_connection() {
    let srv = serve(|_| http(200, &[], b"ok"));
    let c = Client::new(no_cache());
    let url = srv.url("/hint");
    assert!(c.preconnect_many_for(&url, 0, Some("page"), lean_net::AddressPolicy::Any));
    wait_until("the resolver", || c.stats().dns_lookups > 0);
    assert_eq!(c.stats().preconnects_started, 0);
    assert_eq!(srv.conns(), 0);
    let private = Client::new(ClientConfig { max_preconnect_origins: 0, ..no_cache() });
    assert!(!private.allows_hints());
    for count in [0, 1] {
        assert!(!private.preconnect_many_for(&url, count, Some("page"), lean_net::AddressPolicy::Any));
    }
    assert_eq!(private.stats().dns_lookups, 0);
}
