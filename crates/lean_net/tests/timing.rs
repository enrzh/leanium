//! The time line of a request (`Fetched::timing`), over HTTP/1.1. HTTP/2 is in `h2.rs`.

mod common;

use common::*;
use lean_net::{AddressPolicy, AddressSpace, CacheOutcome, Client, ClientConfig, NetProtocol, Request, ResourceTiming};
use std::time::{Duration, Instant};

fn in_order(t: &ResourceTiming) {
    let dns = t.dns.map_or(vec![], |s| vec![s.0, s.1]);
    let connect = t.connect.map_or(vec![], |s| vec![s.0, s.1]);
    let mut all = vec![t.start];
    all.extend(t.redirect.map(|r| r.1));
    all.push(t.fetch_start);
    all.extend(dns);
    all.extend(connect);
    all.extend([t.request_start, t.request_sent, t.response_start].into_iter().flatten());
    all.push(t.end);
    assert!(all.windows(2).all(|w| w[0] <= w[1]), "{t:?}");
}

#[test]
fn phases_of_a_new_and_a_reused_connection() {
    let srv = serve(|r| {
        if r.path == "/slow" {
            std::thread::sleep(Duration::from_millis(60));
        }
        http(200, &[], &[b'x'; 5000])
    });
    let c = Client::new(ClientConfig { cache_budget_bytes: 0, ..ClientConfig::default() });
    let f = c.fetch_detailed(&Request::get(srv.url("/slow"))).unwrap();
    let t = &f.timing;
    in_order(t);
    assert!(t.dns.is_some() && t.connect.is_some() && t.tls_start.is_none() && !t.reused && t.redirect.is_none());
    assert!(t.response_start.unwrap() - t.request_sent.unwrap() >= Duration::from_millis(50), "{t:?}");
    assert_eq!((t.encoded_body_size, t.decoded_body_size), (5000, 5000));
    assert!(t.transfer_size > 5000 && t.transfer_size < 5400, "{}", t.transfer_size);
    assert_eq!(f.protocol, NetProtocol::Http1);
    assert_eq!(f.protocol.alpn(), "http/1.1");

    let f = c.fetch_detailed(&Request::get(srv.url("/two"))).unwrap();
    in_order(&f.timing);
    assert!(f.timing.reused && f.timing.connect.is_none() && f.timing.dns.is_none() && f.timing.request_start.is_some());
}

#[test]
fn redirects_cache_and_local_schemes() {
    let srv = serve(|r| match r.path.as_str() {
        "/a" => {
            std::thread::sleep(Duration::from_millis(30));
            http(302, &[("Location", "/b")], b"")
        }
        _ => http(200, &[("Cache-Control", "max-age=60")], b"0123456789"),
    });
    let c = Client::new(ClientConfig::default());
    let t = c.fetch_detailed(&Request::get(srv.url("/a"))).unwrap().timing;
    in_order(&t);
    assert_eq!(t.redirects, 1);
    assert!(t.redirect.unwrap().1 - t.redirect.unwrap().0 >= Duration::from_millis(30));
    assert!(t.reused, "the redirect left its connection open");

    c.fetch(&Request::get(srv.url("/b"))).unwrap();
    let f = c.fetch_detailed(&Request::get(srv.url("/b"))).unwrap();
    assert_eq!(f.cache, CacheOutcome::Hit);
    let t = &f.timing;
    assert!(t.request_start.is_none() && t.connect.is_none() && !t.reused);
    assert_eq!((t.transfer_size, t.encoded_body_size, t.decoded_body_size), (0, 10, 10));

    let t = c.fetch_detailed(&Request::get("data:,abc")).unwrap().timing;
    assert_eq!((t.transfer_size, t.decoded_body_size, t.response_start), (0, 3, None));
}

#[test]
fn several_connections_warmed_for_a_page_are_reused() {
    let srv = serve(|_| http(200, &[], b"ok"));
    let c = Client::new(ClientConfig { cache_budget_bytes: 0, ..ClientConfig::default() });
    assert!(!c.preconnect_many_for("data:,x", 3, None, AddressPolicy::Any));
    assert!(c.preconnect_many_for(&srv.url("/"), 3, Some("https://page.example"), AddressPolicy::Any));
    let t = Instant::now();
    while c.stats().connections_opened < 3 {
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", c.stats());
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(30));
    let f = c.fetch_detailed(&Request::get(srv.url("/"))).unwrap();
    assert!(f.timing.reused);
    assert_eq!(c.stats().connections_opened, 3);
    // The address policy counts for warming as for requests.
    let other = serve(|_| http(200, &[], b"ok"));
    c.preconnect_many_for(&other.url("/"), 2, None, AddressPolicy::AtLeast(AddressSpace::Public));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(c.stats().connections_opened, 3);
}
