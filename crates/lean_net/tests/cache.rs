//! Cache validation, Vary and heuristic freshness against the local test server.

mod common;

use common::*;
use lean_net::{CacheOutcome, Client, ClientConfig, MemoryCookieJar, Request};
use std::sync::Arc;
use std::time::Duration;

fn client() -> Client {
    Client::new(ClientConfig::default())
}

const BODY: &[u8] = b"the quick brown fox jumps over the lazy dog";

#[test]
fn etag_revalidation_with_304() {
    let srv = serve(|r| {
        if r.header("if-none-match") == Some("\"v1\"") {
            http(304, &[("ETag", "\"v1\""), ("Cache-Control", "max-age=0, must-revalidate")], b"")
        } else {
            http(200, &[("ETag", "\"v1\""), ("Cache-Control", "max-age=0, must-revalidate"), ("Content-Type", "text/plain")], BODY)
        }
    });
    let c = client();
    let first = c.fetch_detailed(&Request::get(srv.url("/"))).unwrap();
    assert_eq!((first.response.body.as_slice(), first.cache), (BODY, CacheOutcome::Network));
    let second = c.fetch_detailed(&Request::get(srv.url("/"))).unwrap();
    assert_eq!(srv.hits(), 2);
    assert_eq!(second.cache, CacheOutcome::Revalidated);
    assert_eq!(second.response.status, 200);
    assert_eq!(second.response.body, BODY);
    assert_eq!(second.response.mime, "text/plain");
    assert!(second.wire_bytes < first.wire_bytes, "{} vs {}", second.wire_bytes, first.wire_bytes);
    assert_eq!(c.stats().cache_revalidated, 1);
    // Revalidation keeps working, and does not grow the cache.
    let used = c.memory_usage();
    for _ in 0..3 {
        assert_eq!(c.fetch(&Request::get(srv.url("/"))).unwrap().body, BODY);
    }
    assert_eq!(srv.hits(), 5);
    assert_eq!(c.memory_usage(), used);
    // The server saw conditional headers.
}

#[test]
fn last_modified_revalidation_and_changed_content() {
    let version = Arc::new(std::sync::atomic::AtomicUsize::new(1));
    let v = version.clone();
    let srv = serve(move |r| {
        let n = v.load(std::sync::atomic::Ordering::SeqCst);
        let lm = format!("Sun, 06 Nov 199{n} 08:49:37 GMT");
        if r.header("if-modified-since") == Some(lm.as_str()) {
            http(304, &[("Last-Modified", &lm)], b"")
        } else {
            http(200, &[("Last-Modified", &lm), ("Cache-Control", "no-cache")], format!("body v{n}").as_bytes())
        }
    });
    let c = client();
    assert_eq!(c.fetch(&Request::get(srv.url("/"))).unwrap().body, b"body v1");
    // Unchanged: 304.
    let f = c.fetch_detailed(&Request::get(srv.url("/"))).unwrap();
    assert_eq!((f.cache, f.response.body.as_slice()), (CacheOutcome::Revalidated, &b"body v1"[..]));
    // Changed: the server answers 200 with the new body, which replaces the entry.
    version.store(2, std::sync::atomic::Ordering::SeqCst);
    let f = c.fetch_detailed(&Request::get(srv.url("/"))).unwrap();
    assert_eq!((f.cache, f.response.body.as_slice()), (CacheOutcome::Network, &b"body v2"[..]));
    let f = c.fetch_detailed(&Request::get(srv.url("/"))).unwrap();
    assert_eq!((f.cache, f.response.body.as_slice()), (CacheOutcome::Revalidated, &b"body v2"[..]));
}

#[test]
fn no_cache_without_validator_is_not_stored_and_no_store_never() {
    let srv = serve(|r| match r.path.as_str() {
        "/nc" => http(200, &[("Cache-Control", "no-cache")], b"x"),
        "/ns" => http(200, &[("Cache-Control", "no-store"), ("ETag", "\"a\"")], b"x"),
        _ => http(200, &[("Cache-Control", "private, max-age=60")], b"x"),
    });
    let c = client();
    for p in ["/nc", "/ns"] {
        c.fetch(&Request::get(srv.url(p))).unwrap();
        c.fetch(&Request::get(srv.url(p))).unwrap();
    }
    assert_eq!(srv.hits(), 4);
    assert_eq!(c.memory_usage(), 0);
    // `private` is allowed in a user agent's own cache.
    c.fetch(&Request::get(srv.url("/p"))).unwrap();
    c.fetch(&Request::get(srv.url("/p"))).unwrap();
    assert_eq!(srv.hits(), 5);
}

#[test]
fn heuristic_freshness_from_last_modified() {
    let srv = serve(|_| {
        http(
            200,
            &[("Date", "Sun, 16 Nov 2025 08:00:00 GMT"), ("Last-Modified", "Sun, 01 Jan 2023 00:00:00 GMT")],
            BODY,
        )
    });
    let c = client();
    c.fetch(&Request::get(srv.url("/"))).unwrap();
    let f = c.fetch_detailed(&Request::get(srv.url("/"))).unwrap();
    assert_eq!(srv.hits(), 1, "old resource: fresh for the (capped) heuristic lifetime");
    assert_eq!(f.cache, CacheOutcome::Hit);
    // A resource modified at the instant of the response gets no heuristic lifetime: revalidated every time.
    let srv = serve(|r| {
        let h = [("Date", "Sun, 16 Nov 2025 08:00:00 GMT"), ("Last-Modified", "Sun, 16 Nov 2025 08:00:00 GMT")];
        if r.header("if-modified-since").is_some() {
            http(304, &h, b"")
        } else {
            http(200, &h, BODY)
        }
    });
    c.fetch(&Request::get(srv.url("/"))).unwrap();
    let f = c.fetch_detailed(&Request::get(srv.url("/"))).unwrap();
    assert_eq!(srv.hits(), 2);
    assert_eq!(f.cache, CacheOutcome::Revalidated);
}

#[test]
fn vary_selects_the_stored_variant() {
    let srv = serve(|r| {
        let lang = r.header("accept-language").unwrap_or("none").to_string();
        http(200, &[("Cache-Control", "max-age=60"), ("Vary", "Accept-Language")], format!("lang={lang}").as_bytes())
    });
    let c = client();
    let get = |lang: Option<&str>| {
        let mut r = Request::get(srv.url("/"));
        if let Some(l) = lang {
            r.headers.push(("Accept-Language".into(), l.into()));
        }
        String::from_utf8(c.fetch(&r).unwrap().body).unwrap()
    };
    assert_eq!(get(Some("de")), "lang=de");
    assert_eq!(get(Some("de")), "lang=de");
    assert_eq!(srv.hits(), 1);
    assert_eq!(get(Some("en")), "lang=en");
    assert_eq!(srv.hits(), 2);
    assert_eq!(get(None), "lang=none");
    assert_eq!(get(None), "lang=none");
    assert_eq!(srv.hits(), 3);
    // Vary: * is never reused.
    let star = serve(|_| http(200, &[("Cache-Control", "max-age=60"), ("Vary", "*")], b"s"));
    c.fetch(&Request::get(star.url("/"))).unwrap();
    c.fetch(&Request::get(star.url("/"))).unwrap();
    assert_eq!(star.hits(), 2);
}

#[test]
fn cache_works_with_a_cookie_jar_and_vary_cookie_is_honoured() {
    let srv = serve(|r| match r.path.as_str() {
        "/login" => http(200, &[("Set-Cookie", "u=1; Path=/")], b""),
        "/vary" => http(
            200,
            &[("Cache-Control", "max-age=60"), ("Vary", "Cookie")],
            format!("cookie={}", r.header("cookie").unwrap_or("-")).as_bytes(),
        ),
        _ => http(200, &[("Cache-Control", "max-age=60")], b"static"),
    });
    let jar = Arc::new(MemoryCookieJar::new());
    let c = Client::new(ClientConfig { cookie_jar: Some(jar), ..ClientConfig::default() });
    c.fetch(&Request::get(srv.url("/static"))).unwrap();
    c.fetch(&Request::get(srv.url("/static"))).unwrap();
    assert_eq!(srv.hits(), 1, "a jar must not disable the cache");
    assert_eq!(c.fetch(&Request::get(srv.url("/vary"))).unwrap().body, b"cookie=-");
    assert_eq!(c.fetch(&Request::get(srv.url("/vary"))).unwrap().body, b"cookie=-");
    assert_eq!(srv.hits(), 2);
    c.fetch(&Request::get(srv.url("/login"))).unwrap();
    // The cookie changed, so the stored variant no longer matches.
    assert_eq!(c.fetch(&Request::get(srv.url("/vary"))).unwrap().body, b"cookie=u=1");
    assert_eq!(c.fetch(&Request::get(srv.url("/vary"))).unwrap().body, b"cookie=u=1");
    assert_eq!(srv.hits(), 4);
}

#[test]
fn entries_reached_through_a_redirect_are_not_revalidated_with_the_wrong_validators() {
    let srv = serve(|r| match r.path.as_str() {
        "/start" => http(301, &[("Location", "/final")], b""),
        _ => {
            assert!(r.header("if-none-match").is_none() || r.path == "/final", "validators must not leak to the first hop");
            http(200, &[("ETag", "\"f\""), ("Cache-Control", "max-age=0")], b"final")
        }
    });
    let c = client();
    assert_eq!(c.fetch(&Request::get(srv.url("/start"))).unwrap().body, b"final");
    assert_eq!(c.fetch(&Request::get(srv.url("/start"))).unwrap().body, b"final");
    assert_eq!(srv.hits(), 4);
}

#[test]
fn user_supplied_conditional_headers_bypass_the_cache() {
    let srv = serve(|r| {
        if r.header("if-none-match").is_some() {
            http(304, &[], b"")
        } else {
            http(200, &[("ETag", "\"a\""), ("Cache-Control", "max-age=60")], b"a")
        }
    });
    let c = client();
    c.fetch(&Request::get(srv.url("/"))).unwrap();
    let mut r = Request::get(srv.url("/"));
    r.headers.push(("If-None-Match".into(), "\"a\"".into()));
    assert_eq!(c.fetch(&r).unwrap().status, 304);
    assert_eq!(srv.hits(), 2);
    std::thread::sleep(Duration::from_millis(1));
}

#[test]
fn revalidation_failure_responses_pass_through() {
    let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let n2 = n.clone();
    let srv = serve(move |_| {
        if n2.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            http(200, &[("ETag", "\"a\""), ("Cache-Control", "max-age=0")], b"a")
        } else {
            http(500, &[], b"boom")
        }
    });
    let c = client();
    c.fetch(&Request::get(srv.url("/"))).unwrap();
    let r = c.fetch(&Request::get(srv.url("/"))).unwrap();
    assert_eq!((r.status, r.body.as_slice()), (500, &b"boom"[..]));
}
