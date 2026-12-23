//! Proxies with plain HTTP/1.1; TLS and HTTP/2 through one are in `h2.rs`, WebSockets in `ws.rs`.

mod common;
mod proxy_support;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use common::*;
use lean_net::*;

fn echo() -> TestServer {
    serve(|r| http(200, &[("Content-Type", "text/plain")], format!("{} {} {} {} {}", r.method, r.path, r.header("host").unwrap(), r.header("proxy-authorization").is_some(), r.body.len()).as_bytes()))
}

fn text(c: &Client, url: String) -> Result<String, NetError> {
    c.fetch(&Request::get(url)).map(|r| format!("{} {}", r.status, String::from_utf8_lossy(&r.body)))
}

#[test]
fn plain_requests_name_the_whole_url_and_reuse_the_connection() {
    let (srv, p) = (echo(), proxy_support::start(Some("me:secret")));
    let port = srv.addr.port();
    let c = Client::new(p.client_config("http", "me:secret@"));
    for i in 0..3 {
        assert_eq!(text(&c, format!("http://a.test:{port}/x?{i}")).unwrap(), format!("200 GET /x?{i} a.test:{port} false 0"));
    }
    let mut r = Request::get(format!("http://a.test:{port}/up"));
    r.method = "POST".into();
    r.body_stream = Some(UploadBody::from_reader(Some(200_000), std::io::repeat(b' ')));
    assert_eq!(String::from_utf8(c.fetch(&r).unwrap().body).unwrap(), format!("POST /up a.test:{port} false 200000"));
    assert_eq!(p.log()[..2], [format!("GET http://a.test:{port}/x?0"), format!("GET http://a.test:{port}/x?1")]);
    assert_eq!((p.log().len(), c.stats().connections_opened), (4, 1));

    // Wrong password: the proxy's answer is the response.
    let c = Client::new(p.client_config("http", "me:wrong@"));
    assert_eq!(text(&c, format!("http://a.test:{port}/")).unwrap(), "407 ");
}

#[test]
fn socks_tunnels_plain_requests_with_names_unresolved() {
    let (srv, p) = (echo(), proxy_support::start(Some("me:secret")));
    let port = srv.addr.port();
    let c = Client::new(p.client_config("socks5", "me:secret@"));
    for _ in 0..2 {
        assert_eq!(text(&c, format!("http://a.test:{port}/")).unwrap(), format!("200 GET / a.test:{port} false 0"));
    }
    assert_eq!(p.log(), [format!("SOCKS a.test:{port}")]);
    c.preconnect(&format!("http://b.test:{port}/"));
    let until = Instant::now() + Duration::from_secs(5);
    while c.parked_connections() == 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    text(&c, format!("http://b.test:{port}/")).unwrap();
    assert_eq!((c.stats().preconnect_hits, p.log().len()), (1, 2));

    let e = text(&c, format!("http://refused.test:{port}/")).unwrap_err();
    assert!(matches!(&e, NetError::Connect(m) if m.contains("connection refused")), "{e:?}");
    for who in ["", "me:wrong@"] {
        let e = text(&Client::new(p.client_config("socks5", who)), format!("http://a.test:{port}/")).unwrap_err();
        assert!(e.is_proxy_auth(), "{e:?}");
    }
    assert_eq!(c.live_connections() - c.idle_connections(), 0);
}

#[test]
fn exceptions_go_direct_and_the_rest_never_does() {
    let (srv, p) = (echo(), proxy_support::start(None));
    let port = srv.addr.port();
    let c = Client::new(p.client_config("http", ""));
    text(&c, srv.url("/")).unwrap();
    text(&c, format!("http://localhost:{port}/")).unwrap();
    text(&c, format!("http://direct.test:{port}/")).unwrap();
    assert_eq!(p.log().len(), 0);

    // A dead proxy, or one that is no use, is an error and not a direct connection.
    let hits = srv.hits();
    let dead = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    for var in [format!("http://127.0.0.1:{dead}"), "https://127.0.0.1:1".into(), "nonsense://x".into()] {
        let proxy = ProxyConfig::from_vars(|n| (n == "all_proxy").then(|| var.clone()));
        let c = Client::new(ClientConfig { proxy: Some(proxy), ..p.client_config("http", "") });
        let e = text(&c, format!("http://a.test:{port}/")).unwrap_err();
        assert!(matches!(e, NetError::Connect(_)), "{var}: {e:?}");
    }
    assert_eq!(srv.hits(), hits);
}

#[test]
fn a_page_cannot_name_private_addresses_through_a_proxy() {
    let p = proxy_support::start(None);
    let c = Client::new(p.client_config("http", ""));
    for url in ["http://192.168.0.1:1/", "https://192.168.0.1:1/", "http://10.0.0.1/"] {
        let mut r = Request::get(url);
        r.addresses = AddressPolicy::AtLeast(AddressSpace::Public);
        assert!(matches!(c.fetch(&r), Err(NetError::Blocked(_))), "{url}");
        c.preconnect_within(url, r.addresses);
    }
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(p.log().len(), 0);
}

#[test]
fn hostile_proxies_are_cut_off() {
    for (scheme, answer, slow) in [
        ("http", &b"HTTP/1.1 200 "[..], false),
        ("http", b"SSH-2.0-x\r\n\r\n", false),
        ("http", b"HTTP/1.1 200 X\r\n", true),
        ("socks5", b"\x05\x00\x05\x00\x00\x09", false),
        ("socks5", b"\x04\x00", false),
        ("socks5", b"\x05\x02", false),
        ("socks5", b"\x05\x00\x05", true),
    ] {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let _ = s.read(&mut [0; 1024]);
                let _ = s.write_all(answer);
                if slow {
                    // Endless, a little at a time.
                    while s.write_all(if scheme == "http" { b"X: y\r\n" } else { b"" }).is_ok() {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                } else if scheme == "http" {
                    while !answer.ends_with(b"\r\n\r\n") && s.write_all(&[b'x'; 4096]).is_ok() {}
                } else {
                    let _ = s.read(&mut [0; 1024]);
                }
            }
        });
        let server = ProxyServer::parse(&format!("{scheme}://{addr}")).unwrap();
        let c = Client::new(ClientConfig { proxy: Some(ProxyConfig::new(None, Some(server), "")), connect_timeout: Some(Duration::from_millis(500)), http2: false, ..ClientConfig::default() });
        let began = Instant::now();
        let e = text(&c, "https://a.test/".into()).unwrap_err();
        assert!(matches!(e, NetError::Connect(_) | NetError::Timeout), "{answer:?}: {e:?}");
        assert!(began.elapsed() < Duration::from_secs(3), "{answer:?}");
        assert_eq!(c.live_connections(), 0);
    }
}
