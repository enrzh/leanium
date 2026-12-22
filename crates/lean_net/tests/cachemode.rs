//! `Request::cache_mode` and `Request::disk_cache`.

mod common;

use common::*;
use lean_net::{CacheMode, CacheOutcome, Client, ClientConfig, NetError, Profile, ProfileOptions, Request};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

fn req(srv: &TestServer, path: &str, mode: CacheMode) -> Request {
    let mut r = Request::get(srv.url(path));
    r.cache_mode = mode;
    r
}

/// Counts requests per kind of conditional header; `/etag` is fresh for an hour, `/plain` too but
/// has no validator, `/imm` is immutable.
fn server() -> (TestServer, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let conditional = Arc::new(AtomicUsize::new(0));
    let no_cache_hdr = Arc::new(AtomicUsize::new(0));
    let (c, n) = (conditional.clone(), no_cache_hdr.clone());
    let srv = serve(move |r| {
        if r.header("if-none-match").is_some() {
            c.fetch_add(1, Ordering::SeqCst);
        }
        if r.header("cache-control").is_some() || r.header("pragma").is_some() {
            n.fetch_add(1, Ordering::SeqCst);
        }
        match r.path.as_str() {
            "/etag" if r.header("if-none-match") == Some("\"v1\"") => http(304, &[("ETag", "\"v1\""), ("Cache-Control", "max-age=3600")], b""),
            "/etag" => http(200, &[("ETag", "\"v1\""), ("Cache-Control", "max-age=3600")], b"etag body"),
            "/imm" => http(200, &[("ETag", "\"i\""), ("Cache-Control", "max-age=3600, immutable")], b"imm body"),
            "/stale" => http(200, &[("ETag", "\"s\""), ("Cache-Control", "max-age=0")], b"stale body"),
            _ => http(200, &[("Cache-Control", "max-age=3600")], b"plain body"),
        }
    });
    (srv, conditional, no_cache_hdr)
}

#[test]
fn default_reload_no_store() {
    let (srv, _, headers) = server();
    let c = Client::new(ClientConfig::default());
    assert_eq!(c.fetch_detailed(&req(&srv, "/plain", CacheMode::Default)).unwrap().cache, CacheOutcome::Network);
    assert_eq!(c.fetch_detailed(&req(&srv, "/plain", CacheMode::Default)).unwrap().cache, CacheOutcome::Hit);
    assert_eq!(srv.hits(), 1);
    // Reload skips the entry (and says no-cache upstream) but stores what it gets.
    assert_eq!(c.fetch_detailed(&req(&srv, "/plain", CacheMode::Reload)).unwrap().cache, CacheOutcome::Network);
    assert_eq!((srv.hits(), headers.load(Ordering::SeqCst)), (2, 1));
    assert_eq!(c.fetch_detailed(&req(&srv, "/plain", CacheMode::Default)).unwrap().cache, CacheOutcome::Hit);
    // Reload sends no validators even when the entry has them.
    c.fetch(&req(&srv, "/etag", CacheMode::Default)).unwrap();
    let f = c.fetch_detailed(&req(&srv, "/etag", CacheMode::Reload)).unwrap();
    assert_eq!((f.cache, f.response.status), (CacheOutcome::Network, 200));

    // NoStore neither reads nor stores.
    let before = srv.hits();
    assert_eq!(c.fetch_detailed(&req(&srv, "/plain", CacheMode::NoStore)).unwrap().cache, CacheOutcome::Network);
    assert_eq!(srv.hits(), before + 1);
    let c2 = Client::new(ClientConfig::default());
    c2.fetch(&req(&srv, "/plain", CacheMode::NoStore)).unwrap();
    assert_eq!(c2.memory_usage(), 0, "nothing was stored");
    assert!(matches!(c2.fetch(&req(&srv, "/plain", CacheMode::OnlyIfCached)), Err(NetError::NotCached)));
}

#[test]
fn only_if_cached_never_touches_the_network() {
    let (srv, _, _) = server();
    let c = Client::new(ClientConfig::default());
    assert_eq!(c.fetch(&req(&srv, "/plain", CacheMode::OnlyIfCached)).unwrap_err(), NetError::NotCached);
    assert_eq!(srv.hits(), 0);
    assert_eq!(srv.conns(), 0);
    c.fetch(&req(&srv, "/plain", CacheMode::Default)).unwrap();
    let f = c.fetch_detailed(&req(&srv, "/plain", CacheMode::OnlyIfCached)).unwrap();
    assert_eq!((f.cache, f.response.body.as_slice()), (CacheOutcome::Hit, &b"plain body"[..]));
    // A stale entry answers too.
    c.fetch(&req(&srv, "/stale", CacheMode::Default)).unwrap();
    let hits = srv.hits();
    let f = c.fetch_detailed(&req(&srv, "/stale", CacheMode::OnlyIfCached)).unwrap();
    assert_eq!((f.cache, f.response.body.as_slice()), (CacheOutcome::Hit, &b"stale body"[..]));
    assert_eq!(srv.hits(), hits);
    // Not for a request that cannot be cached at all.
    let mut post = req(&srv, "/plain", CacheMode::OnlyIfCached);
    post.method = "POST".into();
    assert_eq!(c.fetch(&post).unwrap_err(), NetError::NotCached);
    let mut ranged = req(&srv, "/plain", CacheMode::OnlyIfCached);
    ranged.headers.push(("Range".into(), "bytes=0-3".into()));
    assert_eq!(c.fetch(&ranged).unwrap_err(), NetError::NotCached);
    // The partition is part of the key.
    let mut other = req(&srv, "/plain", CacheMode::OnlyIfCached);
    other.cache_partition = Some("https://other.test".into());
    assert_eq!(c.fetch(&other).unwrap_err(), NetError::NotCached);
    assert_eq!(srv.hits(), hits);
}

#[test]
fn no_cache_revalidates_fresh_entries_and_spares_immutable_ones() {
    let (srv, conditional, headers) = server();
    let c = Client::new(ClientConfig::default());
    for p in ["/etag", "/imm", "/plain"] {
        c.fetch(&req(&srv, p, CacheMode::Default)).unwrap();
    }
    assert_eq!(srv.hits(), 3);
    let f = c.fetch_detailed(&req(&srv, "/etag", CacheMode::NoCache)).unwrap();
    assert_eq!((f.cache, f.response.body.as_slice()), (CacheOutcome::Revalidated, &b"etag body"[..]));
    assert_eq!(conditional.load(Ordering::SeqCst), 1);
    assert_eq!(headers.load(Ordering::SeqCst), 1, "max-age=0 goes upstream");
    // Immutable: served from the cache.
    assert_eq!(c.fetch_detailed(&req(&srv, "/imm", CacheMode::NoCache)).unwrap().cache, CacheOutcome::Hit);
    // Without a validator there is nothing to revalidate with: fetched again.
    assert_eq!(c.fetch_detailed(&req(&srv, "/plain", CacheMode::NoCache)).unwrap().cache, CacheOutcome::Network);
    assert_eq!(srv.hits(), 5);
}

#[test]
fn force_cache_serves_stale_entries_and_fetches_what_is_missing() {
    let (srv, conditional, _) = server();
    let c = Client::new(ClientConfig::default());
    assert_eq!(c.fetch_detailed(&req(&srv, "/stale", CacheMode::ForceCache)).unwrap().cache, CacheOutcome::Network);
    let f = c.fetch_detailed(&req(&srv, "/stale", CacheMode::ForceCache)).unwrap();
    assert_eq!((f.cache, srv.hits(), conditional.load(Ordering::SeqCst)), (CacheOutcome::Hit, 1, 0));
    // The default mode revalidates the same entry.
    let f = c.fetch_detailed(&req(&srv, "/stale", CacheMode::Default)).unwrap();
    assert_eq!(f.cache, CacheOutcome::Network);
    assert_eq!(conditional.load(Ordering::SeqCst), 1);
}

#[test]
fn disk_cache_off_keeps_a_request_away_from_the_disk_tier() {
    let (srv, _, _) = server();
    let dir = std::env::temp_dir().join(format!("lean-net-cachemode-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let profile = Profile::open_with(&dir, ProfileOptions { cache_private_networks: true, ..ProfileOptions::default() }).unwrap();
    let c = Client::new(ClientConfig { profile: Some(profile.clone()), ..ClientConfig::default() });
    let mut one_off = req(&srv, "/plain", CacheMode::Default);
    one_off.disk_cache = false;
    one_off.cache_partition = Some("https://oneoff.test".into());
    c.fetch(&one_off).unwrap();
    profile.flush();
    assert_eq!(profile.disk_entries(), 0, "nothing reached the disk");
    // The memory tier still serves it.
    assert_eq!(c.fetch_detailed(&one_off).unwrap().cache, CacheOutcome::Hit);
    // The same request with the disk allowed is stored, and a client without memory finds it only
    // when the disk may be read.
    let mut normal = req(&srv, "/plain", CacheMode::Default);
    normal.cache_partition = Some("https://normal.test".into());
    c.fetch(&normal).unwrap();
    profile.flush();
    assert_eq!(profile.disk_entries(), 1);
    let c2 = Client::new(ClientConfig { profile: Some(profile.clone()), cache_budget_bytes: 0, ..ClientConfig::default() });
    assert_eq!(c2.fetch_detailed(&normal).unwrap().cache, CacheOutcome::Hit);
    let mut no_disk = normal.clone();
    no_disk.disk_cache = false;
    assert_eq!(c2.fetch_detailed(&no_disk).unwrap().cache, CacheOutcome::Network);
    // OnlyIfCached with the disk off does not see the disk entry either.
    no_disk.cache_mode = CacheMode::OnlyIfCached;
    assert_eq!(c2.fetch(&no_disk).unwrap_err(), NetError::NotCached);
    let mut disk = normal.clone();
    disk.cache_mode = CacheMode::OnlyIfCached;
    assert!(c2.fetch(&disk).is_ok());
    // NoStore does not write to the disk either.
    let mut ns = req(&srv, "/etag", CacheMode::NoStore);
    ns.cache_partition = Some("https://normal.test".into());
    c2.fetch(&ns).unwrap();
    profile.flush();
    assert_eq!(profile.disk_entries(), 1);
    drop((c, c2, profile));
    let _ = std::fs::remove_dir_all(&dir);
}
