//! `fetch_shared`: the body is one shared buffer from the network to the cache to the caller.

mod common;

use std::io::Write;
use std::path::PathBuf;

use common::*;
use lean_net::{CacheOutcome, Client, ClientConfig, Profile, ProfileOptions, Request, SharedBody};

fn text(n: usize) -> Vec<u8> {
    (0..n).map(|i| b"lorem ipsum dolor sit amet\n"[i % 27] ^ (i / 4000 % 3) as u8 & 1).collect()
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut g = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(6));
    g.write_all(data).unwrap();
    g.finish().unwrap()
}

#[test]
fn network_then_memory_hit_share_one_buffer() {
    let body = text(300_000);
    let (b2, gz) = (body.clone(), gzip(&body));
    let srv = serve(move |r| match r.path.as_str() {
        "/gz" => http(200, &[("Content-Encoding", "gzip"), ("Cache-Control", "max-age=60"), ("Content-Type", "text/plain")], &gz),
        "/lie" => http(200, &[("Cache-Control", "no-store"), ("Content-Type", "text/plain")], b"short"),
        _ => http(200, &[("Cache-Control", "max-age=60"), ("Content-Type", "text/plain")], &b2),
    });
    let c = Client::new(ClientConfig::default());
    for path in ["/plain", "/gz"] {
        let first = c.fetch_shared(&Request::get(srv.url(path))).unwrap();
        assert_eq!(first.cache, CacheOutcome::Network);
        assert_eq!(first.body.as_bytes(), &body[..]);
        assert!(first.response.body.is_empty());
        assert_eq!(first.decoded_bytes, body.len() as u64);
        let second = c.fetch_shared(&Request::get(srv.url(path))).unwrap();
        assert_eq!(second.cache, CacheOutcome::Hit);
        assert!(second.body.ptr_eq(&first.body), "{path}: a hit hands out the cached buffer");
        // The Vec API sees the same bytes.
        assert_eq!(c.fetch(&Request::get(srv.url(path))).unwrap().body, body);
    }
    assert_eq!(srv.hits(), 2);
    // Not cacheable: the caller holds the only reference and can take the pages.
    let f = c.fetch_shared(&Request::get(srv.url("/lie"))).unwrap();
    assert_eq!(f.body.as_str().unwrap(), "short");
    assert_eq!(&f.body.clone().into_page_vec()[..], b"short");
    assert_eq!(f.body.to_str_lossy(), "short");
}

#[test]
fn shared_body_helpers_and_empty_bodies() {
    let srv = serve(|r| match r.path.as_str() {
        "/empty" => http(200, &[("Cache-Control", "max-age=60")], b""),
        "/nul" => http(200, &[], &[0xff, 0xfe, b'a']),
        _ => http(404, &[], b"nope"),
    });
    let c = Client::new(ClientConfig::default());
    let e = c.fetch_shared(&Request::get(srv.url("/empty"))).unwrap();
    assert!(e.body.is_empty() && e.body.as_str() == Ok(""));
    let e = c.fetch_shared(&Request::get(srv.url("/empty"))).unwrap();
    assert_eq!((e.cache, e.body.len()), (CacheOutcome::Hit, 0));
    let n = c.fetch_shared(&Request::get(srv.url("/nul"))).unwrap();
    assert!(n.body.as_str().is_err());
    assert_eq!(n.body.to_str_lossy(), "\u{fffd}\u{fffd}a");
    let n2 = n.body.clone();
    assert!(n2.ptr_eq(&n.body) && n2 == n.body);
    // Two references: taking the pages copies them, and the original stays valid.
    assert_eq!(&n2.into_page_vec()[..], &[0xff, 0xfe, b'a']);
    assert_eq!(n.body.len(), 3);
    assert_eq!(SharedBody::from(&b"ab"[..]).as_bytes(), b"ab");
    let missing = c.fetch_shared(&Request::get(srv.url("/x"))).unwrap();
    assert_eq!((missing.response.status, missing.body.as_bytes()), (404, &b"nope"[..]));
    assert_eq!(missing.into_detailed().response.body, b"nope");
}

#[test]
fn size_limit_and_local_schemes() {
    let big = text(100_000);
    let srv = serve(move |_| http(200, &[("Cache-Control", "max-age=60")], &big));
    let c = Client::new(ClientConfig::default());
    let mut r = Request::get(srv.url("/"));
    r.max_response_bytes = Some(1000);
    assert!(matches!(c.fetch_shared(&r), Err(lean_net::NetError::TooLarge { .. })));
    // data: and file:
    let d = c.fetch_shared(&Request::get("data:text/plain;base64,aGVsbG8=")).unwrap();
    assert_eq!(d.body.as_str().unwrap(), "hello");
    let dir = std::env::temp_dir().join(format!("lean-net-shared-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a.txt");
    let content = text(200_000);
    std::fs::write(&file, &content).unwrap();
    let f = c.fetch_shared(&Request::get(url::Url::from_file_path(&file).unwrap().to_string())).unwrap();
    assert_eq!(f.body.as_bytes(), &content[..]);
    assert_eq!(f.cache, CacheOutcome::Network);
    let a = c.fetch_shared(&Request::get("about:blank")).unwrap();
    assert!(a.body.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn many_shared_keeps_order() {
    let srv = serve(|r| http(200, &[("Cache-Control", "max-age=60")], r.path.as_bytes()));
    let c = Client::new(ClientConfig::default());
    let reqs: Vec<Request> = (0..20).map(|i| Request::get(srv.url(&format!("/{i}")))).collect();
    let out = c.fetch_many_shared(&reqs, 4);
    for (i, r) in out.into_iter().enumerate() {
        assert_eq!(r.unwrap().body.as_str().unwrap(), format!("/{i}"));
    }
}

fn scratch(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("lean-net-shared-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    p
}

#[test]
fn disk_hit_is_one_buffer_and_survives_the_memory_tier() {
    let body = text(400_000);
    let b2 = body.clone();
    let srv = serve(move |r| match r.path.as_str() {
        "/bin" => http(200, &[("Cache-Control", "max-age=600"), ("Content-Type", "application/octet-stream")], &b2[..250_000]),
        _ => http(200, &[("Cache-Control", "max-age=600"), ("Content-Type", "text/plain")], &b2),
    });
    let dir = scratch("disk");
    let opts = ProfileOptions { cache_private_networks: true, ..Default::default() };
    {
        let p = Profile::open_with(&dir, opts.clone()).unwrap();
        let c = Client::new(ClientConfig { cache_budget_bytes: 0, profile: Some(p.clone()), ..Default::default() });
        for path in ["/text", "/bin"] {
            assert_eq!(c.fetch_shared(&Request::get(srv.url(path))).unwrap().cache, CacheOutcome::Network);
        }
        p.flush();
    }
    let p = Profile::open_with(&dir, opts).unwrap();
    // A new client with a memory tier: the first read comes from the disk and is then shared.
    let c = Client::new(ClientConfig { profile: Some(p), ..Default::default() });
    for (path, want) in [("/text", &body[..]), ("/bin", &body[..250_000])] {
        let a = c.fetch_shared(&Request::get(srv.url(path))).unwrap();
        assert_eq!((a.cache, a.body.as_bytes()), (CacheOutcome::Hit, want), "{path}");
        let b = c.fetch_shared(&Request::get(srv.url(path))).unwrap();
        assert!(b.body.ptr_eq(&a.body), "{path}: the disk hit went into the memory tier as it is");
    }
    assert_eq!(srv.hits(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Bodies large enough to be read straight into pages: identity (sized by `Content-Length`), and
/// compressed ones that expand far beyond the first estimate; kept for the cache or not, handed to a
/// stream or to the caller, and a body too large for the cache is streamed whole and not cached.
#[test]
fn large_bodies_through_the_pages_path() {
    // 12 KiB of noise repeated: compresses to about 12 KiB, expands 400 times.
    let mut x = 0x1234_5678u32;
    let block: Vec<u8> = (0..12 * 1024)
        .map(|_| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (x >> 24) as u8
        })
        .collect();
    let big: Vec<u8> = block.iter().cycle().take(block.len() * 400).copied().collect();
    let gz = gzip(&big);
    assert!(gz.len() > 8 * 1024 && gz.len() < big.len() / 50, "{}", gz.len());
    let plain = text(700_000);
    let (b2, p2) = (big.clone(), plain.clone());
    let srv = serve(move |r| match r.path.as_str() {
        "/gz" => http(200, &[("Content-Encoding", "gzip"), ("Cache-Control", "max-age=60"), ("Content-Type", "text/plain")], &gz),
        "/gz-nostore" => http(200, &[("Content-Encoding", "gzip"), ("Cache-Control", "no-store"), ("Content-Type", "text/plain")], &gz),
        "/plain" => http(200, &[("Cache-Control", "max-age=60"), ("Content-Type", "text/plain")], &p2),
        "/plain-nostore" => http(200, &[("Cache-Control", "no-store"), ("Content-Type", "text/plain")], &p2),
        _ => http(404, &[], &b2[..10]),
    });
    let c = Client::new(ClientConfig::default());
    for (path, want) in [("/gz", &big), ("/gz-nostore", &big), ("/plain", &plain), ("/plain-nostore", &plain)] {
        // Streamed (nobody keeps pages but the cache) and shared agree with each other and the Vec API.
        let mut streamed = Vec::new();
        c.clear_cache();
        c.fetch_streaming(&Request::get(srv.url(path)), |_, _| true, |d| {
            streamed.extend_from_slice(d);
            true
        })
        .unwrap();
        assert!(streamed == *want, "{path} streamed");
        c.clear_cache();
        let s = c.fetch_shared(&Request::get(srv.url(path))).unwrap();
        assert!(s.body.as_bytes() == &want[..], "{path} shared");
        assert_eq!(s.decoded_bytes, want.len() as u64);
        c.clear_cache();
        assert!(c.fetch(&Request::get(srv.url(path))).unwrap().body == *want, "{path} fetch");
    }
    // A cache too small for the body: all of it arrives, nothing is kept.
    let small = Client::new(ClientConfig { cache_budget_bytes: 100_000, ..ClientConfig::default() });
    let mut got = 0;
    small
        .fetch_streaming(&Request::get(srv.url("/plain")), |_, _| true, |d| {
            got += d.len();
            true
        })
        .unwrap();
    assert_eq!((got, small.memory_usage()), (plain.len(), 0));
    let again = small.fetch_shared(&Request::get(srv.url("/gz"))).unwrap();
    assert_eq!((again.cache, again.body.len(), small.memory_usage()), (CacheOutcome::Network, big.len(), 0));
    // The size limit holds on this path too.
    let mut r = Request::get(srv.url("/plain-nostore"));
    r.max_response_bytes = Some(300_000);
    assert!(matches!(c.fetch_shared(&r), Err(lean_net::NetError::TooLarge { .. })));
    let mut r = Request::get(srv.url("/gz-nostore"));
    r.max_response_bytes = Some(1_000_000);
    assert!(matches!(c.fetch_shared(&r), Err(lean_net::NetError::TooLarge { .. })));
}
