//! HTTP/3 against a local server (`h3_support`); needs `--features http3`.
#![cfg(feature = "http3")]

mod h3_support;
mod proxy_support;

use h3_support::*;
use lean_net::*;
use std::io::Read as _;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn get(c: &Client, url: String) -> Fetched {
    c.fetch_detailed(&Request::get(url)).unwrap()
}

/// A client that knows from an earlier run (`profile`) that the origin speaks HTTP/3.
fn knowing(o: &Origin) -> Client {
    let profile = Profile::ephemeral();
    let first = Client::new(ClientConfig { profile: Some(profile.clone()), ..o.config() });
    assert_ne!(get(&first, o.url("/first")).protocol, NetProtocol::Http3, "nobody knows yet");
    Client::new(ClientConfig { profile: Some(profile), ..o.config() })
}

#[test]
fn learned_from_alt_svc_and_used_for_the_next_connection() {
    let o = start(Opts::default());
    let c = Client::new(o.config());
    assert_eq!(get(&c, o.url("/a")).protocol, NetProtocol::Http2);
    // The open HTTP/2 connection is good enough; no second one next to it.
    assert_eq!(get(&c, o.url("/b")).protocol, NetProtocol::Http2);
    assert_eq!(o.counts.quic.load(SeqCst), 0);
    c.trim_idle(lean_mem::MemoryPressure::Critical);
    let f = get(&c, o.url("/c"));
    assert_eq!((f.protocol, f.protocol.alpn(), &f.response.body[..]), (NetProtocol::Http3, "h3", &b"h3:/c"[..]));
    let t = &f.timing;
    assert!(!t.reused && t.dns.is_some() && t.connect.is_some() && t.tls_start.is_some() && t.response_start >= t.request_sent, "{t:?}");
    assert_eq!(f.address_space, Some(AddressSpace::Loopback));
    let f = get(&c, o.url("/bytes/3000000/0"));
    assert!(f.timing.reused && f.timing.connect.is_none());
    assert_eq!(f.response.body.len(), 3_000_000);
    assert!(f.response.body.iter().enumerate().all(|(i, b)| *b == (i % 251) as u8));
    let s = c.stats();
    assert_eq!((s.h2_connections, s.h3_connections, s.h3_streams, s.h3_fallbacks), (1, 1, 2, 0), "{s:?}");
}

#[test]
fn bodies_statuses_and_many_streams_on_one_connection() {
    let o = start(Opts { h2: false, ..Opts::default() });
    let c = knowing(&o);
    let body: Vec<u8> = (0..400_000).map(|i| (i % 253) as u8).collect();
    let r = c.fetch_detailed(&Request { method: "POST".into(), body: body.clone(), ..Request::get(o.url("/echo")) }).unwrap();
    assert_eq!((r.protocol, r.response.body == body), (NetProtocol::Http3, true));
    assert_eq!(get(&c, o.url("/status/404")).response.status, 404);
    assert_eq!(get(&c, o.url("/status/204")).response.status, 204);
    let reqs: Vec<Request> = (0..150).map(|i| Request::get(o.url(&format!("/bytes/{}/10", i * 100)))).collect();
    let got = c.fetch_many(&reqs, 50);
    for (i, r) in got.iter().enumerate() {
        assert_eq!(r.as_ref().unwrap().body.len(), i * 100);
    }
    assert_eq!((o.counts.quic.load(SeqCst), c.stats().h3_connections), (1, 1));
    assert_eq!(c.live_connections(), 1);
    let e = c.fetch(&Request::get(o.url("/short"))).unwrap_err();
    assert!(matches!(e, NetError::Protocol(_)), "{e:?}");
}

#[test]
fn early_hints_arrive_before_the_response() {
    let o = start(Opts::default());
    let c = knowing(&o);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    let req = Request { early_hints: Some(EarlyHints(Arc::new(move |h: &[(String, String)]| s2.lock().unwrap().extend(h.to_vec())))), ..Request::get(o.url("/hints")) };
    let f = c.fetch_detailed(&req).unwrap();
    assert_eq!((f.protocol, f.response.status), (NetProtocol::Http3, 200));
    assert_eq!(*seen.lock().unwrap(), vec![("link".to_string(), "</a.css>; rel=preload".to_string())]);
}

#[test]
fn blocked_udp_costs_one_bounded_head_start() {
    let o = start(Opts { udp: Udp::Silent, ..Opts::default() });
    let c = knowing(&o);
    let t = Instant::now();
    // All of them wait for the same attempt.
    let reqs: Vec<Request> = (0..6).map(|i| Request::get(o.url(&format!("/{i}")))).collect();
    assert!(c.fetch_many(&reqs, 6).iter().all(|r| r.as_ref().unwrap().body.starts_with(b"h2:")));
    let took = t.elapsed();
    assert!(took >= Duration::from_millis(290) && took < Duration::from_millis(900), "{took:?}");
    assert!(o.counts.datagrams.load(SeqCst) > 0);
    // The attempt still running costs nobody anything more, with or without a live connection.
    c.trim_idle(lean_mem::MemoryPressure::Critical);
    let t = Instant::now();
    assert_eq!(get(&c, o.url("/again")).protocol, NetProtocol::Http2);
    assert!(t.elapsed() < Duration::from_millis(250), "{:?}", t.elapsed());
}

#[test]
fn a_failed_attempt_marks_the_origin_broken() {
    let o = start(Opts::default());
    o.counts.closed.store(true, SeqCst);
    let c = knowing(&o);
    let t = Instant::now();
    assert_eq!(get(&c, o.url("/a")).protocol, NetProtocol::Http2);
    assert!(t.elapsed() < Duration::from_millis(280), "a refusal is known at once: {:?}", t.elapsed());
    assert_eq!(o.counts.quic.load(SeqCst), 1);
    o.counts.closed.store(false, SeqCst);
    c.trim_idle(lean_mem::MemoryPressure::Critical);
    assert_eq!(get(&c, o.url("/b")).protocol, NetProtocol::Http2);
    assert_eq!(o.counts.quic.load(SeqCst), 1, "not tried again for minutes");
    assert_eq!(c.stats().h3_fallbacks, 1);
}

#[test]
fn failures_before_the_response_go_to_tcp_when_safe() {
    let o = start(Opts::default());
    let c = knowing(&o);
    // Rejected: never processed, any method may go again.
    let post = |path: &str| Request { method: "POST".into(), body: b"x".to_vec(), ..Request::get(o.url(path)) };
    let f = c.fetch_detailed(&post("/reject")).unwrap();
    assert_eq!((f.protocol, &f.response.body[..]), (NetProtocol::Http2, &b"h2:/reject"[..]));
    // The connection breaks: safe for GET only.
    let c = knowing(&o);
    assert!(c.fetch(&post("/die")).is_err());
    let c = knowing(&o);
    let f = get(&c, o.url("/die"));
    assert_eq!((f.protocol, &f.response.body[..]), (NetProtocol::Http2, &b"h2:/die"[..]));
    // 421: this server does not want to be asked over HTTP/3.
    let c = knowing(&o);
    assert_eq!(get(&c, o.url("/status/421")).protocol, NetProtocol::Http2);
    assert_eq!(get(&c, o.url("/x")).protocol, NetProtocol::Http2);
}

#[test]
fn knowledge_is_partitioned_persistent_and_can_be_withdrawn() {
    let o = start(Opts { h2: false, ..Opts::default() });
    let dir = std::env::temp_dir().join(format!("lean-h3-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let on = |site: &str, path: &str| Request { cache_partition: Some(site.into()), ..Request::get(o.url(path)) };
    {
        let p = Profile::open(&dir).unwrap();
        let c = Client::new(ClientConfig { profile: Some(p.clone()), ..o.config() });
        c.fetch(&on("https://a.example|x", "/1")).unwrap();
        p.flush();
    }
    let p = Profile::open(&dir).unwrap();
    let fresh = || Client::new(ClientConfig { profile: Some(p.clone()), ..o.config() });
    assert_eq!(fresh().fetch_detailed(&on("https://b.example", "/2")).unwrap().protocol, NetProtocol::Http1, "b.example cannot tell that a.example was there");
    assert_eq!(fresh().fetch_detailed(&on("https://www.a.example", "/3")).unwrap().protocol, NetProtocol::Http3);
    // Not for requests that may not reach this address, not when switched off.
    let public = Request { addresses: AddressPolicy::AtLeast(AddressSpace::Public), ..on("https://a.example", "/4") };
    let before = o.counts.quic.load(SeqCst);
    let c = fresh();
    assert!(matches!(c.fetch(&public), Err(NetError::Blocked(_))));
    assert_eq!(o.counts.quic.load(SeqCst), before, "no datagram went out");
    // Nor on a connection somebody else opened.
    assert_eq!(c.fetch_detailed(&on("https://a.example", "/5")).unwrap().protocol, NetProtocol::Http3);
    assert!(matches!(c.fetch(&public), Err(NetError::Blocked(_))));
    let off = Client::new(ClientConfig { profile: Some(p.clone()), http3: false, ..o.config() });
    assert_eq!(off.fetch_detailed(&on("https://a.example", "/6")).unwrap().protocol, NetProtocol::Http1);
    p.clear(ClearWhat::All, Some("a.example")).unwrap();
    assert_eq!(fresh().fetch_detailed(&on("https://a.example", "/7")).unwrap().protocol, NetProtocol::Http1);
    p.clear(ClearWhat::All, None).unwrap();
    drop(p);
    let _ = std::fs::remove_dir_all(&dir);

    let o = start(Opts { alt_svc: "clear".into(), ..Opts::default() });
    assert_ne!(get(&knowing(&o), o.url("/")).protocol, NetProtocol::Http3);
}

#[test]
fn preconnect_opens_quic_and_idle_connections_close() {
    let o = start(Opts::default());
    let mut cfg = o.config();
    let profile = Profile::ephemeral();
    get(&Client::new(ClientConfig { profile: Some(profile.clone()), ..o.config() }), o.url("/"));
    (cfg.profile, cfg.h2_idle_timeout) = (Some(profile), Duration::from_millis(300));
    let c = Client::new(cfg);
    let tcp = o.counts.tcp.load(SeqCst);
    c.preconnect(&o.url("/"));
    let until = |what: &str, f: &dyn Fn() -> bool| {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed() < Duration::from_secs(5), "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    until("connected", &|| c.stats().h3_connections == 1);
    let f = get(&c, o.url("/x"));
    assert!(f.protocol == NetProtocol::Http3 && f.timing.reused);
    assert_eq!(o.counts.tcp.load(SeqCst), tcp);
    until("closed when idle", &|| c.live_connections() == 0);
    // It is fine to come back.
    assert_eq!(get(&c, o.url("/y")).protocol, NetProtocol::Http3);
    assert_eq!(c.trim_idle(lean_mem::MemoryPressure::Critical), 1);
    until("trimmed", &|| c.live_connections() == 0);
}

#[test]
fn a_slow_reader_stalls_the_server_and_cancelling_stops_it() {
    let o = start(Opts::default());
    let c = knowing(&o);
    // 40 MB that nobody reads after the first bytes: far less than that may be on its way.
    let mut n = 0usize;
    let r = c.fetch_streaming(&Request::get(o.url("/bytes/40000000/0")), |_, _| true, |d| {
        n += d.len();
        std::thread::sleep(Duration::from_millis(300));
        n < 100_000
    });
    assert!(matches!(r, Err(NetError::Cancelled)), "{:?}", r.map(|_| ()));
    let t = Instant::now();
    while o.counts.aborted.load(SeqCst) == 0 {
        assert!(t.elapsed() < Duration::from_secs(5), "the server never noticed");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(c.stats().wire_bytes < 10_000_000);
    // From another thread, while the body hangs.
    let cancel = CancelHandle::new();
    let req = Request { cancel: Some(cancel.clone()), ..Request::get(o.url("/hang")) };
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(150));
            cancel.cancel();
        });
        let t = Instant::now();
        assert!(matches!(c.fetch(&req), Err(NetError::Cancelled)));
        assert!(t.elapsed() < Duration::from_millis(400));
    });
    // The connection is still good.
    assert_eq!(get(&c, o.url("/z")).protocol, NetProtocol::Http3);
    assert_eq!(c.stats().h3_connections, 1);
}

#[test]
fn hostile_servers_are_cut_off() {
    // Headers that never end, header sections beyond the limit, floods of small frames, garbage.
    let mut endless = vec![1, 0xbf, 0xff, 0xff, 0xff];
    endless.resize(60_000, 0);
    let mut big = vec![1, 0x80, 0, 0xff, 0];
    big.resize(5 + 0xff00, 0xc0 | 25); // 65 thousand times `:status: 200`
    let flood: Vec<u8> = [0x21, 0x00].repeat(10_000);
    let cases: Vec<(&str, Vec<u8>, bool)> =
        vec![("endless", endless, true), ("big", big, false), ("flood", flood, true), ("garbage", vec![0xff; 5000], false), ("data first", vec![0, 1, 9], false), ("nothing", vec![], false)];
    for (name, bytes, forever) in cases {
        let o = start(Opts { udp: Udp::Raw(bytes, forever), ..Opts::default() });
        let c = knowing(&o);
        let t = Instant::now();
        let f = get(&c, o.url("/x"));
        assert_eq!((f.protocol, &f.response.body[..]), (NetProtocol::Http2, &b"h2:/x"[..]), "{name}");
        assert!(t.elapsed() < Duration::from_secs(3), "{name}: {:?}", t.elapsed());
        assert_eq!(c.stats().h3_fallbacks, 1, "{name}");
    }
}

#[test]
fn dropping_the_client_with_open_connections_is_clean() {
    let o = start(Opts::default());
    for _ in 0..5 {
        let c = knowing(&o);
        assert_eq!(get(&c, o.url("/a")).protocol, NetProtocol::Http3);
    }
    let mut s = std::net::TcpStream::connect(("127.0.0.1", o.port)).unwrap();
    s.set_read_timeout(Some(Duration::from_millis(10))).unwrap();
    let _ = s.read(&mut [0]);
}

#[test]
fn uploads_are_streamed_and_fall_back_only_when_repeatable() {
    let o = start(Opts::default());
    let c = knowing(&o);
    let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 253) as u8).collect();
    let post = |path: &str, body| {
        let mut r = Request::get(o.url(path));
        r.method = "PUT".into();
        r.body_stream = Some(body);
        r
    };
    let d2 = data.clone();
    let again = lean_net::UploadBody::from_opener(Some(3_000_000), move || Ok(Box::new(std::io::Cursor::new(d2.clone()))));
    let f = c.fetch_detailed(&post("/echo", again.clone())).unwrap();
    assert_eq!(f.protocol, NetProtocol::Http3);
    assert!(f.response.body == data);
    // The server gives the request back unprocessed: TCP gets the whole body.
    let f = c.fetch_detailed(&post("/reject", again)).unwrap();
    assert_ne!(f.protocol, NetProtocol::Http3);
    let once = lean_net::UploadBody::from_reader(None, std::io::Cursor::new(data));
    assert!(c.fetch(&post("/reject", once)).is_err());
    let e = c.fetch(&post("/echo", lean_net::UploadBody::from_reader(Some(500_000), &b"short"[..]))).unwrap_err();
    assert!(matches!(e, lean_net::NetError::Io(_)), "{e:?}");
}

#[test]
fn a_proxy_is_never_gone_around_over_udp() {
    let (o, p) = (start(Opts::default()), proxy_support::start(None));
    let profile = lean_net::Profile::ephemeral();
    let url = format!("https://a.test:{}/x", o.port);
    let visit = |proxy| {
        let config = lean_net::ClientConfig { profile: Some(profile.clone()), proxy, ..o.config() };
        Client::new(config).fetch_detailed(&Request::get(&url)).unwrap().protocol
    };
    for _ in 0..3 {
        assert_eq!(visit(Some(p.config("http", ""))), NetProtocol::Http2);
    }
    assert_eq!((o.counts.quic.load(std::sync::atomic::Ordering::SeqCst), p.log().len()), (0, 3));
    assert_eq!(visit(None), NetProtocol::Http3, "it was known all along");
}
