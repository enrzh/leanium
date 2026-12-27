mod common;

use common::*;
use flate2::write::{DeflateEncoder, GzEncoder, ZlibEncoder};
use flate2::Compression;
use lean_net::{AddressPolicy, Client, ClientConfig, LoginFor, NetError, OwnLogins, Request, RequestCookies};
use std::io::Write;
use std::time::Duration;

fn client() -> Client {
    Client::new(ClientConfig::default())
}

fn redirect(status: u16, to: &str) -> Vec<u8> {
    http(status, &[("Location", to)], b"")
}

#[test]
fn basic_get_headers_and_mime() {
    let srv = serve(|r| {
        let ua = r.header("user-agent").unwrap_or("-").to_string();
        let acc = r.header("accept").unwrap_or("-").to_string();
        let ae = r.header("accept-encoding").unwrap_or("-").to_string();
        let cl = r.header("content-length").unwrap_or("none").to_string();
        let body = format!("{ua}|{acc}|{ae}|{cl}|{}", r.method);
        http(200, &[("Content-Type", "text/Plain; charset=ISO-8859-1"), ("X-A", "b")], body.as_bytes())
    });
    let resp = client().fetch(&Request::get(srv.url("/x"))).unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(resp.mime, "text/plain");
    assert_eq!(resp.charset.as_deref(), Some("iso-8859-1"));
    assert_eq!(resp.header("x-a"), Some("b"));
    assert_eq!(resp.final_url, srv.url("/x"));
    let body = String::from_utf8(resp.body).unwrap();
    let p: Vec<&str> = body.split('|').collect();
    assert!(p[0].contains("Leanium"), "{body}");
    assert!(p[1].contains("text/html"));
    assert_eq!(p[2], "gzip, deflate, br");
    assert_eq!(p[3], "none");
    assert_eq!(p[4], "GET");
}

#[test]
fn sniffs_when_no_content_type() {
    let srv = serve(|r| match r.path.as_str() {
        "/img" => http(200, &[], b"\x89PNG\r\n\x1a\n0000"),
        "/page" => http(200, &[], b"  <!doctype html><p>x"),
        "/s.css" => http(200, &[], b"a{b:c}"),
        _ => http(200, &[], b"\x00\x01"),
    });
    let c = client();
    assert_eq!(c.fetch(&Request::get(srv.url("/img"))).unwrap().mime, "image/png");
    assert_eq!(c.fetch(&Request::get(srv.url("/page"))).unwrap().mime, "text/html");
    assert_eq!(c.fetch(&Request::get(srv.url("/s.css"))).unwrap().mime, "text/css");
    assert_eq!(c.fetch(&Request::get(srv.url("/bin"))).unwrap().mime, "application/octet-stream");
}

#[test]
fn redirect_rules() {
    let srv = serve(|r| match (r.method.as_str(), r.path.as_str()) {
        (_, "/r301") => redirect(301, "/final"),
        (_, "/r302") => redirect(302, "/final"),
        (_, "/r303") => redirect(303, "/final"),
        (_, "/r307") => redirect(307, "/final"),
        (_, "/r308") => redirect(308, "/final"),
        (_, "/rel") => redirect(302, "sub/../final?x=1#frag"),
        (m, "/final") => {
            let ct = r.header("content-type").unwrap_or("-");
            http(200, &[], format!("{m}|{}|{ct}", String::from_utf8_lossy(&r.body)).as_bytes())
        }
        _ => http(404, &[], b"nope"),
    });
    let c = client();
    let post = |path: &str, method: &str| {
        let mut req = Request::get(srv.url(path));
        req.method = method.into();
        req.body = b"data".to_vec();
        req.headers.push(("Content-Type".into(), "text/x".into()));
        String::from_utf8(c.fetch(&req).unwrap().body).unwrap()
    };
    assert_eq!(post("/r301", "POST"), "GET||-");
    assert_eq!(post("/r302", "POST"), "GET||-");
    assert_eq!(post("/r303", "POST"), "GET||-");
    assert_eq!(post("/r303", "PUT"), "GET||-");
    assert_eq!(post("/r301", "PUT"), "PUT|data|text/x");
    assert_eq!(post("/r307", "POST"), "POST|data|text/x");
    assert_eq!(post("/r308", "POST"), "POST|data|text/x");
    let r = c.fetch(&Request::get(srv.url("/rel"))).unwrap();
    assert_eq!(r.final_url, srv.url("/final?x=1#frag"));
    assert_eq!(c.fetch(&Request::get(srv.url("/missing"))).unwrap().status, 404);
}

#[test]
fn redirect_limit() {
    let srv = serve(|r| {
        let n: usize = r.path.trim_start_matches("/h").trim_start_matches("/ok").parse().unwrap_or(0);
        if n >= 20 && r.path.starts_with("/ok") {
            return http(200, &[], b"done");
        }
        if r.path.starts_with("/ok") {
            return redirect(302, &format!("/ok{}", n + 1));
        }
        redirect(302, &format!("/h{}", n + 1))
    });
    let c = client();
    // Twenty redirects are fine ...
    let r = c.fetch(&Request::get(srv.url("/ok0"))).unwrap();
    assert_eq!(r.body, b"done");
    // ... an endless chain is cut off.
    assert_eq!(c.fetch(&Request::get(srv.url("/h0"))), Err(NetError::TooManyRedirects));
    // Redirect without Location is returned as-is.
    let s2 = serve(|_| http(302, &[], b"body"));
    assert_eq!(c.fetch(&Request::get(s2.url("/"))).unwrap().status, 302);
}

#[test]
fn redirect_bad_targets() {
    let srv = serve(|r| match r.path.as_str() {
        "/ftp" => redirect(302, "ftp://example.com/x"),
        "/file" => redirect(302, "file:///etc/passwd"),
        _ => redirect(302, "http://[bad"),
    });
    let c = client();
    assert!(matches!(c.fetch(&Request::get(srv.url("/ftp"))), Err(NetError::UnsupportedScheme(_))));
    assert!(matches!(c.fetch(&Request::get(srv.url("/file"))), Err(NetError::UnsupportedScheme(_))));
    assert!(matches!(c.fetch(&Request::get(srv.url("/bad"))), Err(NetError::InvalidUrl(_))));
}

/// The URL standard strips C0 controls and the ASCII space around an address, and no other
/// white space.
#[test]
fn only_controls_and_spaces_around_an_address_are_dropped() {
    let srv = serve(|r| match r.path.strip_prefix("/to?") {
        Some(n) => {
            let (before, scheme) = AROUND[n.parse::<usize>().unwrap()];
            redirect(302, &format!("{before}{scheme}{before}"))
        }
        None => http(200, &[], r.path.as_bytes()),
    });
    const AROUND: [(&str, &str); 8] = [
        ("\u{a0}", "javascript:1"),
        ("\u{2003}", "javascript:1"),
        ("\u{feff}", "javascript:1"),
        ("\u{85}", "javascript:1"),
        ("\u{a0}", "/x"),
        ("\u{2003}", "/x"),
        (" \t ", "/x"),
        (" \t ", "javascript:1"),
    ];
    let c = client();
    let get = |url: String| c.fetch(&Request::get(url)).map(|r| String::from_utf8(r.body).unwrap());
    let to = |n: usize| get(srv.url(&format!("/to?{n}")));
    assert_eq!(to(0).unwrap(), "/%C2%A0javascript:1%C2%A0");
    assert_eq!(to(1).unwrap(), "/%E2%80%83javascript:1%E2%80%83");
    assert_eq!(to(2).unwrap(), "/%EF%BB%BFjavascript:1%EF%BB%BF");
    assert_eq!(to(3).unwrap(), "/%C2%85javascript:1%C2%85");
    assert_eq!(to(4).unwrap(), "/%C2%A0/x%C2%A0");
    assert_eq!(to(5).unwrap(), "/%E2%80%83/x%E2%80%83");
    assert_eq!(to(6).unwrap(), "/x");
    assert!(matches!(to(7), Err(NetError::UnsupportedScheme(_))));
    let x = srv.url("/x");
    for ok in ["\0", "\x01", "\x1f \t\r\n", "\x0c\x0b"] {
        assert_eq!(get(format!("{ok}{x}{ok}")).unwrap(), "/x", "{ok:?}");
        assert!(c.preconnect_for(&format!("{ok}{x}{ok}"), None, AddressPolicy::default()), "{ok:?}");
    }
    for bad in ["\u{a0}", "\u{2003}", "\u{feff}", "\u{85}", "\u{2028}"] {
        assert!(matches!(get(format!("{bad}{x}")), Err(NetError::InvalidUrl(_))), "{bad:?}");
        assert!(!c.preconnect_for(&format!("{bad}{x}"), None, AddressPolicy::default()), "{bad:?}");
        let ws = lean_net::WsRequest::new(format!("{bad}ws://127.0.0.1:1/"));
        assert!(matches!(c.websocket(ws, None), Err(NetError::InvalidUrl(_))), "{bad:?}");
    }
}

#[test]
fn cross_origin_redirect_drops_credentials() {
    let b = serve(|r| http(200, &[], r.header("authorization").unwrap_or("none").as_bytes()));
    let target = b.url("/");
    let a = serve(move |_| redirect(302, &target));
    let mut req = Request::get(a.url("/"));
    req.headers.push(("Authorization".into(), "Bearer t".into()));
    let r = client().fetch(&req).unwrap();
    assert_eq!(r.body, b"none");
}

#[test]
fn referrer_header() {
    let srv = serve(|r| http(200, &[], r.header("referer").unwrap_or("none").as_bytes()));
    let mut req = Request::get(srv.url("/"));
    req.referrer = Some("http://user:pw@ref.example/p?q=1#frag".into());
    assert_eq!(client().fetch(&req).unwrap().body, b"http://ref.example/p?q=1");
    req.referrer = None;
    assert_eq!(client().fetch(&req).unwrap().body, b"none");
}

#[test]
fn content_encodings() {
    let text = b"hello hello hello hello hello".to_vec();
    let gz = {
        let mut e = GzEncoder::new(Vec::new(), Compression::default());
        e.write_all(&text).unwrap();
        e.finish().unwrap()
    };
    let zl = {
        let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
        e.write_all(&text).unwrap();
        e.finish().unwrap()
    };
    let raw = {
        let mut e = DeflateEncoder::new(Vec::new(), Compression::default());
        e.write_all(&text).unwrap();
        e.finish().unwrap()
    };
    let br = {
        let mut out = Vec::new();
        {
            let mut w = brotli::CompressorWriter::new(&mut out, 4096, 5, 20);
            w.write_all(&text).unwrap();
        }
        out
    };
    let srv = serve(move |r| match r.path.as_str() {
        "/gz" => http(200, &[("Content-Encoding", "gzip")], &gz),
        "/zl" => http(200, &[("Content-Encoding", "deflate")], &zl),
        "/raw" => http(200, &[("Content-Encoding", "deflate")], &raw),
        "/br" => http(200, &[("Content-Encoding", "br")], &br),
        _ => http(200, &[("Content-Encoding", "zstd")], b"x"),
    });
    let c = client();
    for p in ["/gz", "/zl", "/raw", "/br"] {
        let r = c.fetch(&Request::get(srv.url(p))).unwrap();
        assert_eq!(r.body, text, "{p}");
        assert!(r.header("content-encoding").is_none());
    }
    assert!(matches!(c.fetch(&Request::get(srv.url("/zstd"))), Err(NetError::Protocol(_))));
}

#[test]
fn size_limit_content_length_and_streaming() {
    let big = vec![b'a'; 3_000_000];
    let big2 = big.clone();
    let gz = {
        let mut e = GzEncoder::new(Vec::new(), Compression::best());
        e.write_all(&big).unwrap();
        e.finish().unwrap()
    };
    let srv = serve(move |r| match r.path.as_str() {
        "/cl" => Reply::from(http(200, &[], &big2)),
        "/stream" => {
            // No Content-Length, close-delimited.
            let mut v = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
            v.extend_from_slice(&big2);
            Reply { bytes: v, close: true, delay: Duration::ZERO }
        }
        "/gz" => Reply::from(http(200, &[("Content-Encoding", "gzip")], &gz)),
        _ => Reply::from(http(200, &[], b"small")),
    });
    let c = client();
    let mut req = Request::get(srv.url("/cl"));
    req.max_response_bytes = Some(1000);
    assert_eq!(c.fetch(&req), Err(NetError::TooLarge { limit: 1000 }));
    req.url = srv.url("/stream");
    assert_eq!(c.fetch(&req), Err(NetError::TooLarge { limit: 1000 }));
    req.url = srv.url("/gz");
    assert_eq!(c.fetch(&req), Err(NetError::TooLarge { limit: 1000 }));
    req.url = srv.url("/ok");
    req.max_response_bytes = Some(5);
    assert_eq!(c.fetch(&req).unwrap().body, b"small");
    req.max_response_bytes = Some(4);
    assert_eq!(c.fetch(&req), Err(NetError::TooLarge { limit: 4 }));
    // Under the limit is fine.
    req.url = srv.url("/stream");
    req.max_response_bytes = Some(3_000_000);
    assert_eq!(c.fetch(&req).unwrap().body.len(), 3_000_000);
}

#[test]
fn timeout_fires() {
    let srv = serve(|_| Reply { bytes: http(200, &[], b"late"), close: false, delay: Duration::from_millis(1500) });
    let mut req = Request::get(srv.url("/"));
    req.timeout = Some(Duration::from_millis(200));
    let t = std::time::Instant::now();
    assert_eq!(client().fetch(&req), Err(NetError::Timeout));
    assert!(t.elapsed() < Duration::from_millis(1400));
}

#[test]
fn connection_reuse() {
    let srv = serve(|_| http(200, &[], b"ok"));
    let c = client();
    for _ in 0..5 {
        assert_eq!(c.fetch(&Request::get(srv.url("/"))).unwrap().body, b"ok");
    }
    assert_eq!(srv.hits(), 5);
    assert_eq!(srv.conns(), 1);
}

#[test]
fn post_body_is_sent_with_length() {
    let srv = serve(|r| {
        http(200, &[], format!("{}|{}|{}", r.method, r.header("content-length").unwrap_or("-"), String::from_utf8_lossy(&r.body)).as_bytes())
    });
    let mut req = Request::get(srv.url("/"));
    req.method = "POST".into();
    req.body = b"abc=1".to_vec();
    assert_eq!(client().fetch(&req).unwrap().body, b"POST|5|abc=1");
}

#[test]
fn cache_honours_headers_and_budget() {
    let srv = serve(|r| match r.path.as_str() {
        "/fresh" => http(200, &[("Cache-Control", "max-age=60")], &[b'x'; 1000]),
        "/nostore" => http(200, &[("Cache-Control", "no-store, max-age=60")], b"n"),
        "/none" => http(200, &[], b"n"),
        "/zero" => http(200, &[("Cache-Control", "max-age=0")], b"n"),
        p => http(200, &[("Cache-Control", "max-age=60")], format!("{p}{}", "y".repeat(3000)).as_bytes()),
    });
    let c = client();
    assert_eq!(c.memory_usage(), 0);
    for _ in 0..3 {
        c.fetch(&Request::get(srv.url("/fresh"))).unwrap();
    }
    assert_eq!(srv.hits(), 1);
    let used = c.memory_usage();
    assert!(used >= 1000 && used < 3000, "{used}");
    for p in ["/nostore", "/none", "/zero"] {
        c.fetch(&Request::get(srv.url(p))).unwrap();
        c.fetch(&Request::get(srv.url(p))).unwrap();
    }
    assert_eq!(srv.hits(), 1 + 6);
    assert_eq!(c.memory_usage(), used);
    // POST is never cached or served from cache.
    let mut post = Request::get(srv.url("/fresh"));
    post.method = "POST".into();
    c.fetch(&post).unwrap();
    assert_eq!(srv.hits(), 8);
    c.clear_cache();
    assert_eq!(c.memory_usage(), 0);
}

#[test]
fn cache_byte_budget_evicts_lru() {
    let srv = serve(|r| http(200, &[("Cache-Control", "max-age=60")], format!("{}{}", r.path, "y".repeat(3000)).as_bytes()));
    let c = Client::new(ClientConfig { cache_budget_bytes: 12_000, ..ClientConfig::default() });
    for i in 0..20 {
        c.fetch(&Request::get(srv.url(&format!("/p{i}")))).unwrap();
        assert!(c.memory_usage() <= 12_000, "{}", c.memory_usage());
    }
    let hits = srv.hits();
    // The most recent page is still cached, the oldest is not.
    c.fetch(&Request::get(srv.url("/p19"))).unwrap();
    assert_eq!(srv.hits(), hits);
    c.fetch(&Request::get(srv.url("/p0"))).unwrap();
    assert_eq!(srv.hits(), hits + 1);
    // Disabled cache.
    let off = Client::new(ClientConfig { cache_budget_bytes: 0, ..ClientConfig::default() });
    off.fetch(&Request::get(srv.url("/q"))).unwrap();
    assert_eq!(off.memory_usage(), 0);
}

#[test]
fn cached_response_respects_size_limit() {
    let srv = serve(|_| http(200, &[("Cache-Control", "max-age=60")], &[b'z'; 2000]));
    let c = client();
    c.fetch(&Request::get(srv.url("/"))).unwrap();
    let mut req = Request::get(srv.url("/"));
    req.max_response_bytes = Some(100);
    assert_eq!(c.fetch(&req), Err(NetError::TooLarge { limit: 100 }));
}

#[test]
fn local_schemes() {
    let c = client();
    let r = c.fetch(&Request::get("data:text/html;base64,PGI+aGk8L2I+")).unwrap();
    assert_eq!((r.status, r.mime.as_str(), r.body.as_slice()), (200, "text/html", &b"<b>hi</b>"[..]));
    let r = c.fetch(&Request::get("data:,a%20b")).unwrap();
    assert_eq!(r.body, b"a b");
    let r = c.fetch(&Request::get("about:blank")).unwrap();
    assert_eq!((r.mime.as_str(), r.body.len(), r.final_url.as_str()), ("text/html", 0, "about:blank"));
    assert!(matches!(c.fetch(&Request::get("about:config")), Err(NetError::UnsupportedScheme(_))));
    assert!(matches!(c.fetch(&Request::get("ftp://example.com/")), Err(NetError::UnsupportedScheme(_))));
    assert!(matches!(c.fetch(&Request::get("javascript:1")), Err(NetError::UnsupportedScheme(_))));
    assert!(matches!(c.fetch(&Request::get("not a url")), Err(NetError::InvalidUrl(_))));
    assert!(matches!(c.fetch(&Request::get("data:nocomma")), Err(NetError::InvalidUrl(_))));
    assert!(matches!(c.fetch(&Request::get("")), Err(NetError::InvalidUrl(_))));
    let mut req = Request::get("data:,0123456789");
    req.max_response_bytes = Some(3);
    assert_eq!(c.fetch(&req), Err(NetError::TooLarge { limit: 3 }));
}

#[test]
fn file_urls() {
    let dir = std::env::temp_dir().join(format!("lean_net_test_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let html = dir.join("a b.html");
    std::fs::write(&html, b"<p>hi").unwrap();
    let css = dir.join("s.css");
    std::fs::write(&css, b"a{}").unwrap();
    let url = |p: &std::path::Path| url::Url::from_file_path(p).unwrap().to_string();
    let c = client();
    let r = c.fetch(&Request::get(url(&html))).unwrap();
    assert_eq!((r.mime.as_str(), r.body.as_slice()), ("text/html", &b"<p>hi"[..]));
    assert_eq!(c.fetch(&Request::get(url(&css))).unwrap().mime, "text/css");
    let mut req = Request::get(url(&html));
    req.max_response_bytes = Some(2);
    assert_eq!(c.fetch(&req), Err(NetError::TooLarge { limit: 2 }));
    assert!(matches!(c.fetch(&Request::get(url(&dir.join("missing")))), Err(NetError::Io(_))));
    assert!(matches!(c.fetch(&Request::get(url(&dir))), Err(NetError::Io(_))));
    assert!(matches!(c.fetch(&Request::get("file://remote-host/etc/hosts")), Err(NetError::InvalidUrl(_))));
    let off = Client::new(ClientConfig { allow_file: false, ..ClientConfig::default() });
    assert!(matches!(off.fetch(&Request::get(url(&html))), Err(NetError::UnsupportedScheme(_))));
    // data: still works with file disabled.
    assert!(off.fetch(&Request::get("data:,x")).is_ok());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn connect_refused_and_dns() {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let c = client();
    assert!(matches!(c.fetch(&Request::get(format!("http://127.0.0.1:{port}/"))), Err(NetError::Connect(_))));
    let e = c.fetch(&Request::get("http://does-not-exist.invalid/")).unwrap_err();
    assert!(matches!(e, NetError::Dns(_)), "{e:?}");
}

#[test]
fn https_to_plain_server_is_an_error_not_a_hang() {
    // A server that answers the TLS handshake with plain text and closes.
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = l.accept() {
            let mut b = [0u8; 512];
            let _ = std::io::Read::read(&mut s, &mut b);
            let _ = s.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n");
        }
    });
    let mut req = Request::get(format!("https://{addr}/"));
    req.timeout = Some(Duration::from_secs(5));
    let e = client().fetch(&req).unwrap_err();
    assert!(matches!(e, NetError::Tls(_) | NetError::Protocol(_) | NetError::Connect(_)), "{e:?}");
}

#[test]
fn malformed_responses_do_not_panic() {
    let srv = serve(|r| match r.path.as_str() {
        "/trunc" => Reply { bytes: b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nshort".to_vec(), close: true, delay: Duration::ZERO },
        "/garbage" => Reply { bytes: b"\x00\x01garbage\r\n\r\n".to_vec(), close: true, delay: Duration::ZERO },
        _ => Reply { bytes: Vec::new(), close: true, delay: Duration::ZERO },
    });
    let c = client();
    for p in ["/trunc", "/garbage", "/empty"] {
        assert!(c.fetch(&Request::get(srv.url(p))).is_err(), "{p}");
    }
}

#[test]
fn client_works_from_threads() {
    let srv = serve(|r| http(200, &[], r.path.as_bytes()));
    let c = std::sync::Arc::new(client());
    let hs: Vec<_> = (0..8)
        .map(|i| {
            let c = c.clone();
            let u = srv.url(&format!("/t{i}"));
            std::thread::spawn(move || c.fetch(&Request::get(u)).unwrap().body)
        })
        .collect();
    for (i, h) in hs.into_iter().enumerate() {
        assert_eq!(h.join().unwrap(), format!("/t{i}").into_bytes());
    }
}

/// Proves TLS with certificate verification against the webpki roots. Needs internet.
#[test]
#[ignore]
fn live_https_example_com() {
    let r = client().fetch(&Request::get("https://example.com/")).unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(r.mime, "text/html");
    let body = String::from_utf8_lossy(&r.body);
    assert!(body.contains("Example Domain"));
    println!("live: status={} mime={} bytes={} final={}", r.status, r.mime, r.body.len(), r.final_url);
}

/// A wrong host name must fail certificate verification. Needs internet.
#[test]
#[ignore]
fn live_https_bad_certificate_rejected() {
    let e = client().fetch(&Request::get("https://wrong.host.badssl.com/")).unwrap_err();
    assert!(matches!(e, NetError::Tls(_)), "{e:?}");
}

#[test]
fn hostile_response_heads_are_errors_not_hangs_or_memory() {
    let big_header = {
        let mut v = b"HTTP/1.1 200 OK\r\nX-Big: ".to_vec();
        v.extend(std::iter::repeat_n(b'a', 200 * 1024));
        v.extend_from_slice(b"\r\nContent-Length: 0\r\n\r\n");
        v
    };
    let many_headers = {
        let mut v = b"HTTP/1.1 200 OK\r\n".to_vec();
        for i in 0..400 {
            v.extend_from_slice(format!("X-{i}: v\r\n").as_bytes());
        }
        v.extend_from_slice(b"Content-Length: 0\r\n\r\n");
        v
    };
    // Never ends: 24 MiB of header bytes, then the connection closes.
    let endless = {
        let mut v = b"HTTP/1.1 200 OK\r\nX-Endless: ".to_vec();
        v.extend(std::iter::repeat_n(b'z', 24 << 20));
        v
    };
    let long_status_line = {
        let mut v = b"HTTP/1.1 200 ".to_vec();
        v.extend(std::iter::repeat_n(b'x', 1 << 20));
        v.extend_from_slice(b"\r\n\r\n");
        v
    };
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("one 200 KB header", big_header),
        ("400 headers", many_headers),
        ("endless header", endless),
        ("1 MB status line", long_status_line),
        ("NUL in a header", b"HTTP/1.1 200 OK\r\nX-A: a\0b\r\nContent-Length: 0\r\n\r\n".to_vec()),
        ("bare LF line ends", b"HTTP/1.1 200 OK\nX-A: b\nContent-Length: 0\n\n".to_vec()),
        ("conflicting lengths", b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab".to_vec()),
        ("huge length, short body", b"HTTP/1.1 200 OK\r\nContent-Length: 99999999999999999999\r\n\r\nab".to_vec()),
        ("negative length", b"HTTP/1.1 200 OK\r\nContent-Length: -5\r\n\r\nab".to_vec()),
        ("chunk size overflow", b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nFFFFFFFFFFFFFFFFFF\r\nab".to_vec()),
    ];
    for (name, bytes) in cases {
        let b = bytes.clone();
        let srv = serve(move |_| Reply { bytes: b.clone(), close: true, delay: std::time::Duration::ZERO });
        let c = Client::new(ClientConfig { cache_budget_bytes: 0, read_timeout: Some(std::time::Duration::from_secs(3)), ..ClientConfig::default() });
        let t = std::time::Instant::now();
        let r = c.fetch(&Request::get(srv.url("/")));
        assert!(t.elapsed() < std::time::Duration::from_secs(5), "{name}: took {:?}", t.elapsed());
        match name {
            // Lenient, harmless: a header with a NUL byte or bare LFs may be read as such.
            "NUL in a header" | "bare LF line ends" => {
                let _ = r;
            }
            _ => assert!(r.is_err(), "{name}: {r:?}"),
        }
        // The client is still usable afterwards.
        let ok = serve(|_| http(200, &[], b"fine"));
        assert_eq!(c.fetch(&Request::get(ok.url("/"))).unwrap().body, b"fine", "{name}");
    }
}

#[test]
fn a_redirect_loop_is_cut_after_the_third_visit_but_a_login_bounce_is_fine() {
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let h = hits.clone();
    let srv = serve(move |r| {
        h.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match r.path.as_str() {
            "/a" => redirect(302, "/b"),
            "/b" => redirect(302, "/a"),
            "/self" => redirect(302, "/self"),
            "/login-start" if r.header("cookie").is_none() => http(302, &[("Location", "/login"), ("Set-Cookie", "s=1; Path=/")], b""),
            "/login-start" => http(200, &[], b"in"),
            "/login" => redirect(302, "/login-start"),
            _ => http(200, &[], b"x"),
        }
    });
    let jar = std::sync::Arc::new(lean_net::MemoryCookieJar::new());
    let c = Client::new(ClientConfig { cache_budget_bytes: 0, cookie_jar: Some(jar), ..ClientConfig::default() });
    assert_eq!(c.fetch(&Request::get(srv.url("/a"))), Err(NetError::TooManyRedirects));
    assert!(hits.load(std::sync::atomic::Ordering::SeqCst) <= 6, "{}", hits.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(c.fetch(&Request::get(srv.url("/self"))), Err(NetError::TooManyRedirects));
    // /login-start is visited twice (before and after the cookie): not a loop.
    assert_eq!(c.fetch(&Request::get(srv.url("/login-start"))).unwrap().body, b"in");
}

/// A server is told a name and a password if somebody here knows them, a proxy never.
#[test]
fn a_server_that_wants_a_name() {
    let srv = serve(|r| match (r.path.as_str(), r.header("authorization")) {
        ("/proxy", _) => http(407, &[("Proxy-Authenticate", "Basic realm=p"), ("WWW-Authenticate", "Basic realm=p")], b"p"),
        // bob:yes
        (_, Some("Basic Ym9iOnllcw==")) => http(200, &[("Cache-Control", "max-age=1000")], b"in"),
        ("/digest", _) => http(401, &[("WWW-Authenticate", "Digest realm=d")], b"no"),
        _ => http(401, &[("WWW-Authenticate", "Negotiate, Basic realm=\"a, b\"")], b"no"),
    });
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let own = asked.clone();
    let knows = OwnLogins(std::sync::Arc::new(move |c, left, over| {
        assert!(!over() && left > Duration::from_secs(1) && c.request.number == 7);
        own.lock().unwrap().push((c.realm.clone(), c.refused));
        // Wrong the first time, and always for one address.
        let right = c.refused > 0 && !c.url.ends_with("/never");
        Some(("bob".into(), if right { "yes".into() } else { "no".into() }))
    }));
    let c = Client::new(ClientConfig { own_logins: Some(knows), ..ClientConfig::default() });
    let get = |path: &str| Request { login: Some(LoginFor { number: 7, page: 1, by: String::new(), kind: "document" }), ..Request::get(srv.url(path)) };
    let done = c.fetch(&get("/x")).unwrap();
    assert_eq!((done.status, &done.body[..]), (200, &b"in"[..]));
    assert_eq!(std::mem::take(&mut *asked.lock().unwrap()), [("a, b".to_owned(), 0), ("a, b".to_owned(), 1)]);
    // Nothing of that is kept for one who does not say so.
    assert_eq!(c.fetch(&Request::get(srv.url("/x"))).unwrap().status, 401);
    assert_eq!(c.fetch(&Request { cookies: RequestCookies::Omit, ..get("/x") }).unwrap().status, 401);
    assert_eq!(c.fetch(&Request { headers: vec![("Authorization".into(), "Bearer x".into())], ..get("/x") }).unwrap().status, 401);
    assert_eq!(c.fetch(&get("/proxy")).unwrap().status, 407);
    assert_eq!(c.fetch(&get("/digest")).unwrap().status, 401);
    assert!(asked.lock().unwrap().is_empty());
    assert_eq!(c.fetch(&get("/never")).unwrap().status, 401);
    assert_eq!(asked.lock().unwrap().len(), 3);
}
