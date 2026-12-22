//! Cache rules: stale-while-revalidate, must-revalidate, Expires/Age, partial content, partitions.

mod common;

use common::*;
use lean_net::{CacheOutcome, Client, ClientConfig, Request};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn stale_while_revalidate_answers_at_once_and_refreshes_behind() {
    let version = Arc::new(AtomicUsize::new(1));
    let cond = Arc::new(AtomicUsize::new(0));
    let (v, c2) = (version.clone(), cond.clone());
    let srv = serve(move |r| {
        let n = v.load(Ordering::SeqCst);
        let tag = format!("\"v{n}\"");
        if r.header("if-none-match") == Some(tag.as_str()) {
            c2.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(150)); // a slow revalidation must not delay the page
            return http(304, &[("ETag", &tag), ("Cache-Control", "max-age=1, stale-while-revalidate=600")], b"");
        }
        std::thread::sleep(Duration::from_millis(150));
        http(200, &[("ETag", &tag), ("Cache-Control", "max-age=1, stale-while-revalidate=600")], format!("body {n}").as_bytes())
    });
    let c = Client::new(ClientConfig::default());
    let url = srv.url("/swr");
    assert_eq!(c.fetch(&Request::get(&url)).unwrap().body, b"body 1");
    std::thread::sleep(Duration::from_millis(1100)); // now stale, inside the window
    version.store(2, Ordering::SeqCst);
    let t = Instant::now();
    let f = c.fetch_detailed(&Request::get(&url)).unwrap();
    assert_eq!((f.cache, f.response.body.as_slice()), (CacheOutcome::Hit, &b"body 1"[..]));
    assert!(t.elapsed() < Duration::from_millis(100), "served from memory without waiting: {:?}", t.elapsed());
    // The refresh arrives: a conditional request that finds a new version (200).
    wait_for("the background refresh", || srv.hits() >= 2);
    wait_for("the new body", || c.fetch(&Request::get(&url)).is_ok_and(|r| r.body == b"body 2"));
}

#[test]
fn background_revalidation_is_deduplicated() {
    let srv = serve(|r| {
        std::thread::sleep(Duration::from_millis(300));
        if r.header("if-none-match").is_some() {
            return http(304, &[("ETag", "\"a\""), ("Cache-Control", "max-age=1, stale-while-revalidate=600")], b"");
        }
        http(200, &[("ETag", "\"a\""), ("Cache-Control", "max-age=1, stale-while-revalidate=600")], b"x")
    });
    let c = Client::new(ClientConfig::default());
    let url = srv.url("/a");
    c.fetch(&Request::get(&url)).unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    for _ in 0..20 {
        assert_eq!(c.fetch_detailed(&Request::get(&url)).unwrap().cache, CacheOutcome::Hit);
    }
    wait_for("one revalidation", || srv.hits() >= 2);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(srv.hits(), 2, "twenty requests, one revalidation");
}

#[test]
fn must_revalidate_and_no_cache_forbid_serving_stale() {
    for cc in ["max-age=1, stale-while-revalidate=600, must-revalidate", "max-age=1, stale-while-revalidate=600, no-cache"] {
        let srv = serve(move |r| {
            if r.header("if-none-match").is_some() {
                return http(304, &[("ETag", "\"a\""), ("Cache-Control", cc)], b"");
            }
            http(200, &[("ETag", "\"a\""), ("Cache-Control", cc)], b"x")
        });
        let c = Client::new(ClientConfig::default());
        c.fetch(&Request::get(srv.url("/m"))).unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        let f = c.fetch_detailed(&Request::get(srv.url("/m"))).unwrap();
        assert_eq!(f.cache, CacheOutcome::Revalidated, "{cc}");
        assert_eq!(srv.hits(), 2, "{cc}");
    }
}

#[test]
fn swr_needs_a_validator_and_ends_with_its_window() {
    let srv = serve(|r| {
        if r.path == "/nov" {
            return http(200, &[("Cache-Control", "max-age=1, stale-while-revalidate=600")], b"n");
        }
        if r.header("if-none-match").is_some() {
            return http(304, &[("ETag", "\"a\""), ("Cache-Control", "max-age=1, stale-while-revalidate=1")], b"");
        }
        http(200, &[("ETag", "\"a\""), ("Cache-Control", "max-age=1, stale-while-revalidate=1")], b"x")
    });
    let c = Client::new(ClientConfig::default());
    c.fetch(&Request::get(srv.url("/nov"))).unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    assert_eq!(c.fetch_detailed(&Request::get(srv.url("/nov"))).unwrap().cache, CacheOutcome::Network);
    c.fetch(&Request::get(srv.url("/w"))).unwrap();
    std::thread::sleep(Duration::from_millis(2300)); // past max-age + window
    assert_eq!(c.fetch_detailed(&Request::get(srv.url("/w"))).unwrap().cache, CacheOutcome::Revalidated);
}

#[test]
fn partial_content_and_ranged_requests_are_not_cached() {
    let srv = serve(|r| {
        if r.header("range").is_some() {
            return http(206, &[("Cache-Control", "max-age=3600"), ("ETag", "\"p\""), ("Content-Range", "bytes 0-3/10")], b"0123");
        }
        http(206, &[("Cache-Control", "max-age=3600"), ("ETag", "\"p\""), ("Content-Range", "bytes 4-9/10")], b"456789")
    });
    let c = Client::new(ClientConfig::default());
    let mut ranged = Request::get(srv.url("/r"));
    ranged.headers.push(("Range".into(), "bytes=0-3".into()));
    assert_eq!(c.fetch(&ranged).unwrap().status, 206);
    assert_eq!(c.fetch(&ranged).unwrap().status, 206);
    assert_eq!(srv.hits(), 2);
    // A 206 answer to a plain request is not kept either.
    assert_eq!(c.fetch(&Request::get(srv.url("/r2"))).unwrap().status, 206);
    assert_eq!(c.fetch(&Request::get(srv.url("/r2"))).unwrap().status, 206);
    assert_eq!(srv.hits(), 4);
    assert_eq!(c.memory_usage(), 0);
}

#[test]
fn expires_and_heuristic_freshness_count_the_age() {
    // Expires one minute after Date, but the response is already 100 s old: stale at once.
    let srv = serve(|r| {
        let date = "Sun, 06 Nov 2033 08:49:37 GMT";
        match r.path.as_str() {
            "/exp" => http(200, &[("Date", date), ("Expires", "Sun, 06 Nov 2033 08:50:37 GMT"), ("Age", "100")], b"e"),
            _ => http(200, &[("Date", date), ("Last-Modified", "Sun, 06 Nov 2033 07:49:37 GMT"), ("Age", "400")], b"h"), // 360 s heuristic - 400 s
        }
    });
    let c = Client::new(ClientConfig::default());
    for p in ["/exp", "/heur"] {
        c.fetch(&Request::get(srv.url(p))).unwrap();
        assert_eq!(c.fetch_detailed(&Request::get(srv.url(p))).unwrap().cache, CacheOutcome::Network, "{p}");
    }
}

#[test]
fn partitions_do_not_share_entries() {
    let srv = serve(|_| http(200, &[("Cache-Control", "max-age=3600")], b"x"));
    let c = Client::new(ClientConfig::default());
    let mut a = Request::get(srv.url("/p"));
    a.cache_partition = Some("a.example".into());
    let mut b = a.clone();
    b.cache_partition = Some("b.example".into());
    c.fetch(&a).unwrap();
    assert_eq!(c.fetch_detailed(&a).unwrap().cache, CacheOutcome::Hit);
    assert_eq!(c.fetch_detailed(&b).unwrap().cache, CacheOutcome::Network);
    assert_eq!(c.fetch_detailed(&Request::get(srv.url("/p"))).unwrap().cache, CacheOutcome::Network);
}
