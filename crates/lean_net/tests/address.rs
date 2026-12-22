//! Address policies, manual redirects, cookie contexts and cache partitions.

mod common;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use common::{http, serve, TestServer};
use lean_net::{
    AddressPolicy, AddressSpace, CacheOutcome, Client, ClientConfig, CookieContext, MemoryCookieJar, NetError,
    RedirectMode, Request, RequestCookies,
};

const PUBLIC_ONLY: AddressPolicy = AddressPolicy::AtLeast(AddressSpace::Public);

fn strict(url: String) -> Request {
    Request { addresses: PUBLIC_ONLY, ..Request::get(url) }
}

fn blocked<T: std::fmt::Debug>(r: Result<T, NetError>) {
    assert!(matches!(r, Err(NetError::Blocked(_))), "{r:?}");
}

fn plain() -> TestServer {
    serve(|_| http(200, &[("Cache-Control", "max-age=60")], b"ok"))
}

#[test]
fn private_addresses_are_not_contacted() {
    let s = plain();
    let c = Client::new(ClientConfig::default());
    blocked(c.fetch(&strict(s.url("/"))));
    blocked(c.fetch(&strict(format!("http://localhost:{}/", s.addr.port()))));
    blocked(c.fetch(&strict(format!("http://[::ffff:127.0.0.1]:{}/", s.addr.port()))));
    blocked(c.fetch(&strict(format!("http://0x7f.1:{}/", s.addr.port()))));
    assert_eq!(s.conns(), 0, "not even a connection may be made");

    let local = Request { addresses: AddressPolicy::AtLeast(AddressSpace::Loopback), ..Request::get(s.url("/")) };
    let f = c.fetch_detailed(&local).unwrap();
    assert_eq!(f.address_space, Some(AddressSpace::Loopback));
}

#[test]
fn preconnects_keep_to_the_addresses_allowed() {
    let s = plain();
    let c = Client::new(ClientConfig::default());
    let https = s.url("/").replace("http:", "https:");
    let wait = || std::thread::sleep(std::time::Duration::from_millis(150));
    c.preconnect_within(&s.url("/"), PUBLIC_ONLY);
    c.preconnect_within(&https, PUBLIC_ONLY);
    wait();
    assert_eq!(s.conns(), 0);
    c.preconnect_within(&s.url("/"), AddressPolicy::AtLeast(AddressSpace::Loopback));
    wait();
    assert_eq!(s.conns(), 1);
}

#[test]
fn pooled_connections_and_cached_responses_are_checked_again() {
    let s = plain();
    let c = Client::new(ClientConfig::default());
    // Opened by a request that may go anywhere, and kept alive.
    c.fetch(&Request::get(s.url("/a"))).unwrap();
    assert_eq!(s.conns(), 1);
    blocked(c.fetch(&strict(s.url("/b"))));
    blocked(c.fetch(&strict(s.url("/a"))));
    // Parked by a preconnect.
    c.preconnect(&s.url("/"));
    std::thread::sleep(std::time::Duration::from_millis(100));
    blocked(c.fetch(&strict(s.url("/c"))));
    assert_eq!(s.hits(), 1);
    // The cache still works for those who may see the entry.
    let again = c.fetch_detailed(&Request::get(s.url("/a"))).unwrap();
    assert_eq!((again.cache, again.address_space), (CacheOutcome::Hit, Some(AddressSpace::Loopback)));
}

#[test]
fn a_name_that_changes_its_address() {
    let (public, private) = (plain(), plain());
    let target = Arc::new(Mutex::new(vec![public.addr]));
    let answers = target.clone();
    let c = Client::new(ClientConfig {
        test_address_spaces: vec![(public.addr, AddressSpace::Public)],
        test_resolver: Some(Arc::new(move |host, _| (host == "rebind.test").then(|| answers.lock().unwrap().clone()))),
        ..ClientConfig::default()
    });
    let url = "http://rebind.test/";
    let f = c.fetch_detailed(&strict(format!("{url}1"))).unwrap();
    assert_eq!(f.address_space, Some(AddressSpace::Public));
    // The attacker's name server now answers with an address inside.
    *target.lock().unwrap() = vec![private.addr];
    blocked(c.fetch(&strict(format!("{url}2"))));
    // With both kinds of addresses only the public one is used.
    *target.lock().unwrap() = vec![private.addr, public.addr];
    c.fetch(&strict(format!("{url}3"))).unwrap();
    assert_eq!((private.conns(), public.hits()), (0, 2));
}

#[test]
fn redirects_into_the_private_network() {
    let inside = plain();
    let to = inside.url("/secret");
    let outside = serve(move |_| http(302, &[("Location", &to)], b""));
    let c = Client::new(ClientConfig {
        test_address_spaces: vec![(outside.addr, AddressSpace::Public)],
        ..ClientConfig::default()
    });
    blocked(c.fetch(&strict(outside.url("/"))));
    assert_eq!((outside.hits(), inside.conns()), (1, 0));
    let manual = Request { redirects: RedirectMode::Manual, ..strict(outside.url("/")) };
    let r = c.fetch(&manual).unwrap();
    assert_eq!((r.status, r.header("location")), (302, Some(inside.url("/secret").as_str())));
}

#[test]
fn cookie_contexts_and_partitions() {
    let s = serve(|r| {
        let cookies = r.header("cookie").unwrap_or("-").to_owned();
        http(200, &[("Cache-Control", "max-age=60"), ("X", &r.path)], cookies.as_bytes())
    });
    let addr: SocketAddr = s.addr;
    let jar = Arc::new(MemoryCookieJar::new());
    let c = Client::new(ClientConfig {
        cookie_jar: Some(jar.clone()),
        test_resolver: Some(Arc::new(move |_, _| Some(vec![addr]))),
        ..ClientConfig::default()
    });
    let url = url::Url::parse("http://a.test/").unwrap();
    assert!(jar.set_from_script(&url, "strict=1; SameSite=Strict") && jar.set_from_script(&url, "lax=1"));
    let get = |cookies, partition: &str| {
        let r = Request { cookies, cache_partition: Some(partition.into()), ..Request::get("http://a.test/") };
        let f = c.fetch_detailed(&r).unwrap();
        (String::from_utf8(f.response.body).unwrap(), f.cache == CacheOutcome::Hit)
    };
    let send = RequestCookies::Send;
    assert_eq!(get(send(CookieContext::SameSite), "1"), ("strict=1; lax=1".into(), false));
    assert_eq!(get(send(CookieContext::CrossSiteNavigation), "2"), ("lax=1".into(), false));
    assert_eq!(get(send(CookieContext::CrossSiteSubresource), "3"), ("-".into(), false));
    assert_eq!(get(RequestCookies::Omit, "4"), ("-".into(), false));
    // The partition decides, not what the request would have sent.
    assert_eq!(get(RequestCookies::Omit, "1"), ("strict=1; lax=1".into(), true));
}
