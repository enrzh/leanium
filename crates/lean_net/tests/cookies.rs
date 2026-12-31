//! Cookie jar integration: Set-Cookie on responses and redirects, Cookie on requests.

mod common;

use common::*;
use lean_net::{Client, ClientConfig, CookieContext, CookieJar, CookiePartition, MemoryCookieJar, Request, RequestCookies};
use std::sync::Arc;

fn client_with_jar() -> (Client, Arc<MemoryCookieJar>) {
    let jar = Arc::new(MemoryCookieJar::new());
    let c = Client::new(ClientConfig { cookie_jar: Some(jar.clone()), ..ClientConfig::default() });
    (c, jar)
}

fn echo_cookie(r: &ReqInfo) -> Vec<u8> {
    http(200, &[], r.header("cookie").unwrap_or("-").as_bytes())
}

#[test]
fn cookie_set_on_a_redirect_is_sent_on_the_next_hop() {
    let srv = serve(|r| match r.path.as_str() {
        "/login" => http(302, &[("Location", "/home"), ("Set-Cookie", "sid=abc; Path=/; HttpOnly")], b""),
        "/home" => echo_cookie(r),
        _ => http(404, &[], b""),
    });
    let (c, jar) = client_with_jar();
    let r = c.fetch(&Request::get(srv.url("/login"))).unwrap();
    assert_eq!(r.body, b"sid=abc");
    assert_eq!(jar.len(), 1);
    // And on later requests.
    assert_eq!(c.fetch(&Request::get(srv.url("/home"))).unwrap().body, b"sid=abc");
}

/// The host is no valid name to IDNA, and ASCII: the redirect, the connection, the `Host`
/// header and the jar have to mean the same one.
#[test]
fn a_host_in_ascii_is_the_same_to_redirects_and_cookies() {
    let srv = serve(|r| match r.path.split('?').next().unwrap_or("") {
        "/set" => http(200, &[("Set-Cookie", "k=v; Path=/; Domain=XN--A.localhost")], b""),
        "/hop" => http(302, &[("Location", &format!("http://XN--A.localhost:{}/echo", r.path.rsplit('?').next().unwrap_or("")))], b""),
        _ => http(200, &[], format!("{}|{}", r.header("host").unwrap_or("-"), r.header("cookie").unwrap_or("-")).as_bytes()),
    });
    let port = srv.addr.port();
    let (c, _jar) = client_with_jar();
    c.fetch(&Request::get(format!("http://xn--a.localhost:{port}/set"))).unwrap();
    let body = |url: String| String::from_utf8(c.fetch(&Request::get(url)).unwrap().body).unwrap();
    assert_eq!(body(srv.url(&format!("/hop?{port}"))), format!("xn--a.localhost:{port}|k=v"));
    assert_eq!(body(format!("http://xn--b.localhost:{port}/")), format!("xn--b.localhost:{port}|-"));
}

#[test]
fn no_cookie_header_without_cookies_and_replacement_works() {
    let srv = serve(|r| match r.path.as_str() {
        "/set" => http(200, &[("Set-Cookie", "a=2; Path=/"), ("Set-Cookie", "b=1; Path=/")], b""),
        "/del" => http(200, &[("Set-Cookie", "a=; Max-Age=0; Path=/")], b""),
        _ => echo_cookie(r),
    });
    let (c, _jar) = client_with_jar();
    assert_eq!(c.fetch(&Request::get(srv.url("/echo"))).unwrap().body, b"-");
    c.fetch(&Request::get(srv.url("/set"))).unwrap();
    assert_eq!(c.fetch(&Request::get(srv.url("/echo"))).unwrap().body, b"a=2; b=1");
    c.fetch(&Request::get(srv.url("/del"))).unwrap();
    assert_eq!(c.fetch(&Request::get(srv.url("/echo"))).unwrap().body, b"b=1");
}

#[test]
fn host_only_cookie_is_not_sent_to_another_host_name() {
    // The same server answers on 127.0.0.1 and on localhost: two different cookie hosts.
    let srv = serve(|r| match r.path.as_str() {
        "/set" => http(200, &[("Set-Cookie", "k=v; Path=/")], b""),
        _ => echo_cookie(r),
    });
    let (c, _jar) = client_with_jar();
    c.fetch(&Request::get(srv.url("/set"))).unwrap();
    let localhost = format!("http://localhost:{}/echo", srv.addr.port());
    assert_eq!(c.fetch(&Request::get(localhost)).unwrap().body, b"-");
    assert_eq!(c.fetch(&Request::get(srv.url("/echo"))).unwrap().body, b"k=v");
}

#[test]
fn cross_host_redirect_does_not_carry_the_cookie() {
    // Server B (reached as localhost) redirects to server A (reached as 127.0.0.1) and the
    // reverse; cookies are host-only, so each name sees only its own.
    let a = serve(|r| match r.path.as_str() {
        "/set" => http(200, &[("Set-Cookie", "k=v; Path=/")], b""),
        _ => echo_cookie(r),
    });
    let a_port = a.addr.port();
    let b = serve(move |r| match r.path.as_str() {
        "/hop" => http(302, &[("Location", &format!("http://127.0.0.1:{a_port}/echo"))], b""),
        _ => echo_cookie(r),
    });
    let (c, _jar) = client_with_jar();
    // Cookie for host "localhost" only.
    c.fetch(&Request::get(format!("http://localhost:{a_port}/set"))).unwrap();
    // Redirect from localhost:B to 127.0.0.1:A: the target is another host, no cookie.
    let r = c.fetch(&Request::get(format!("http://localhost:{}/hop", b.addr.port()))).unwrap();
    assert_eq!(r.body, b"-");
    // The cookie is there for localhost (any port), though.
    assert_eq!(c.fetch(&Request::get(format!("http://localhost:{}/echo", b.addr.port()))).unwrap().body, b"k=v");
}

#[test]
fn explicit_cookie_header_wins_and_secure_cookies_need_https() {
    let srv = serve(|r| match r.path.as_str() {
        "/set" => http(200, &[("Set-Cookie", "plain=1; Path=/"), ("Set-Cookie", "sec=1; Secure; Path=/")], b""),
        _ => echo_cookie(r),
    });
    let (c, jar) = client_with_jar();
    c.fetch(&Request::get(srv.url("/set"))).unwrap();
    assert_eq!(jar.len(), 1, "Secure cookie from a plain http origin is refused");
    let mut req = Request::get(srv.url("/echo"));
    req.headers.push(("Cookie".into(), "mine=1".into()));
    assert_eq!(c.fetch(&req).unwrap().body, b"mine=1");
}

#[test]
fn jar_trait_hook_sees_every_hop() {
    use std::sync::Mutex;
    use url::Url;
    #[derive(Default)]
    struct Spy(Mutex<Vec<String>>);
    impl CookieJar for Spy {
        fn cookies_for(&self, url: &Url) -> Option<String> {
            self.0.lock().unwrap().push(format!("get {}", url.path()));
            None
        }
        fn store(&self, url: &Url, sc: &[String]) {
            self.0.lock().unwrap().push(format!("store {} {}", url.path(), sc.join("|")));
        }
    }
    let srv = serve(|r| match r.path.as_str() {
        "/a" => http(302, &[("Location", "/b"), ("Set-Cookie", "x=1")], b""),
        _ => http(200, &[], b""),
    });
    let spy = Arc::new(Spy::default());
    let c = Client::new(ClientConfig { cookie_jar: Some(spy.clone()), ..ClientConfig::default() });
    c.fetch(&Request::get(srv.url("/a"))).unwrap();
    assert_eq!(*spy.0.lock().unwrap(), vec!["get /a", "store /a x=1", "get /b"]);
}

#[test]
fn frames_on_two_sites_do_not_share_partitioned_cookies() {
    let srv = serve(|r| match r.path.as_str() {
        "/set" => http(200, &[("Set-Cookie", "k=v; Path=/")], b""),
        _ => echo_cookie(r),
    });
    let (c, jar) = client_with_jar();
    let get = |path: &str, partition: CookiePartition| {
        let req = Request { cookie_partition: Some(partition), cookies: RequestCookies::Send(CookieContext::SameSite), ..Request::get(srv.url(path)) };
        c.fetch(&req).unwrap().body
    };
    let on = |site: &str| CookiePartition::third_party(site);
    get("/set", on("https://a.example"));
    assert_eq!(get("/echo", on("https://www.a.example")), b"k=v");
    assert_eq!(get("/echo", on("https://b.example")), b"-");
    assert_eq!(get("/echo", CookiePartition::first_party("https://a.example")), b"k=v", "the same partition of the jar");
    assert_eq!(get("/echo", CookiePartition::top_level()), b"-");
    assert_eq!(c.fetch(&Request::get(srv.url("/echo"))).unwrap().body, b"-");
    assert_eq!(jar.snapshot()[0].partition.as_deref(), Some("https://a.example"));
}

#[test]
fn cross_site_navigation_uses_the_method_of_each_hop_only_for_sending() {
    let srv = serve(|r| match r.path.as_str() {
        "/seed" => http(200, &[("Set-Cookie", "old=1")], b""),
        "/post" if r.method == "POST" && r.header("cookie").is_none() => http(302, &[
            ("Location", "/done"), ("Set-Cookie", "d=1"), ("Set-Cookie", "l=1; SameSite=Lax"),
            ("Set-Cookie", "s=1; SameSite=Strict"),
        ], b""),
        "/done" if r.method == "GET" => echo_cookie(r),
        _ => http(400, &[], b"unexpected method or cookie"),
    });
    let (client, jar) = client_with_jar();
    client.fetch(&Request::get(srv.url("/seed"))).unwrap();
    let mut post = Request::get(srv.url("/post"));
    post.method = "POST".into();
    post.cookies = RequestCookies::Send(CookieContext::CrossSiteNavigation);
    post.cookie_partition = Some(CookiePartition::top_level());
    assert_eq!(client.fetch(&post).unwrap().body, b"old=1; d=1; l=1");
    assert_eq!(jar.len(), 4);
    assert_eq!(client.fetch(&Request::get(srv.url("/done"))).unwrap().body, b"old=1; d=1; l=1; s=1");
}
