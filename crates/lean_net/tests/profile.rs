//! Persistent profile: round trips across "restarts" (drop and reopen), damaged files, the lock,
//! partitioning, HSTS over TLS, cookies, eviction, clearing, threads.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{http, serve, TestServer};
use lean_net::{
    AddressPolicy, AddressSpace, CacheOutcome, ClearWhat, Client, ClientConfig, CookieJar, MemoryCookieJar, OnLocked, Profile, ProfileError, ProfileMode,
    ProfileOptions, RedirectMode, Request,
};
use url::Url;

// ------------------------------------------------------------------------ helpers

struct Tmp(PathBuf);

impl Tmp {
    fn new(tag: &str) -> Tmp {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!("lean-net-profile-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&p);
        Tmp(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}


/// Opens read-write, waiting briefly if the lock is still held. Another test of this binary may
/// be spawning a child process: until it execs, the child holds a copy of every open descriptor,
/// including a lock file whose profile was just dropped (an `flock` belongs to the open file, not
/// to the process).
fn reopen(path: impl AsRef<Path>, opts: ProfileOptions) -> Result<Profile, ProfileError> {
    let t0 = Instant::now();
    loop {
        let p = Profile::open_with(path.as_ref(), opts.clone())?;
        if p.mode() == ProfileMode::ReadWrite || t0.elapsed() > Duration::from_secs(5) {
            return Ok(p);
        }
        drop(p);
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn fast() -> ProfileOptions {
    ProfileOptions { debounce: Duration::from_millis(80), ..ProfileOptions::default() }
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else {
                out.push(p);
            }
        }
    }
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    walk(dir, &mut v);
    v.sort();
    v
}

fn entry_files(dir: &Path) -> Vec<PathBuf> {
    files(&dir.join("cache")).into_iter().filter(|p| p.extension().is_some_and(|e| e == "e")).collect()
}

/// `(path, length, modified)` of every file: to see that nothing was written.
fn fingerprint(dir: &Path) -> BTreeMap<PathBuf, (u64, std::time::SystemTime)> {
    files(dir).into_iter().filter_map(|p| fs::metadata(&p).ok().map(|m| (p, (m.len(), m.modified().unwrap())))).collect()
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap().flatten() {
        let (p, q) = (e.path(), to.join(e.file_name()));
        if p.is_dir() {
            copy_dir(&p, &q);
        } else {
            let _ = fs::copy(&p, &q);
        }
    }
}

fn client_with(srv: &TestServer, profile: &Profile, memory_budget: usize) -> Client {
    Client::new(ClientConfig {
        profile: Some(profile.clone()),
        cookie_jar: Some(profile.cookie_jar()),
        cache_budget_bytes: memory_budget,
        test_address_spaces: vec![(srv.addr, AddressSpace::Public)],
        ..ClientConfig::default()
    })
}

fn text_body(n: usize) -> Vec<u8> {
    (0..n).map(|i| b"lorem ipsum dolor sit amet "[i % 27]).collect()
}

/// Incompressible bytes.
fn noise(n: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

/// A server with cacheable `/a`, `/b`, `/n/<k>` and a counter.
fn cache_server() -> TestServer {
    serve(|r| {
        let p = r.path.as_str();
        if p.starts_with("/n/") {
            let k: u64 = p[3..].parse().unwrap_or(0);
            return http(200, &[("content-type", "image/png"), ("cache-control", "max-age=3600")], &noise(7000, k));
        }
        match p {
            "/a" => http(200, &[("content-type", "text/html"), ("cache-control", "max-age=3600")], &text_body(2000)),
            "/b" => http(200, &[("content-type", "text/css"), ("cache-control", "max-age=3600")], &text_body(500)),
            _ => http(404, &[], b"no"),
        }
    })
}

/// Every file below `dir` is 0600 and every directory 0700 (at least `min_files` files exist).
fn check_private(dir: &Path, min_files: usize) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let all = files(dir);
        assert!(all.len() >= min_files, "{all:?}");
        for f in &all {
            // A temporary file of an atomic write may be renamed away meanwhile.
            let Ok(meta) = fs::metadata(f) else { continue };
            assert_eq!(meta.permissions().mode() & 0o777, 0o600, "{f:?}");
        }
        let mut dirs = vec![dir.to_path_buf(), dir.join("cache")];
        dirs.extend(fs::read_dir(dir.join("cache")).unwrap().flatten().map(|e| e.path()).filter(|p| p.is_dir()));
        for d in dirs {
            assert_eq!(fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700, "{d:?}");
        }
    }
    let _ = (dir, min_files);
}

// ------------------------------------------------------------------------ layout, permissions, ephemeral

#[test]
fn creates_a_private_layout_and_ephemeral_touches_nothing() {
    let t = Tmp::new("layout");
    let srv = cache_server();
    {
        let p = reopen(t.path().join("p"), fast()).unwrap();
        assert_eq!(p.mode(), ProfileMode::ReadWrite);
        let c = client_with(&srv, &p, 0);
        c.fetch(&Request::get(srv.url("/a"))).unwrap();
        p.cookie_jar().store(&Url::parse(&srv.url("/")).unwrap(), &["k=v; Max-Age=3600".into()]);
        // While open and busy: the open marker and the entry files exist now, and must be private too.
        let t0 = Instant::now();
        while !t.path().join("p/cache/dirty").exists() && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(t.path().join("p/cache/dirty").exists(), "marker present while entries are unindexed");
        check_private(&t.path().join("p"), 3);
        p.flush();
        assert!(!t.path().join("p/cache/dirty").exists(), "a clean flush removes the marker");
    }
    check_private(&t.path().join("p"), 5);
    // Ephemeral: no directory, nothing stored, but HSTS and cookies work in memory.
    let e = Profile::ephemeral();
    assert_eq!(e.mode(), ProfileMode::Ephemeral);
    assert!(e.path().is_none());
    let c = client_with(&srv, &e, 1 << 20);
    c.fetch(&Request::get(srv.url("/a"))).unwrap();
    e.flush();
    assert_eq!(e.disk_entries(), 0);
    assert_eq!(e.disk_usage().total_bytes(), 0);
    assert!(e.clear(ClearWhat::All, None).is_ok());
}

#[test]
fn newer_layout_is_refused_and_garbage_layout_starts_afresh() {
    let t = Tmp::new("layoutver");
    let dir = t.path().join("p");
    drop(Profile::open(&dir).unwrap());
    fs::write(dir.join("layout"), "leanium-profile 99\nsalt 00\n").unwrap();
    assert!(matches!(Profile::open(&dir), Err(ProfileError::UnsupportedLayout(99))));
    fs::write(dir.join("layout"), [0xff, 0xfe, 0, 1, 2]).unwrap();
    let p = Profile::open(&dir).unwrap();
    assert_eq!(p.mode(), ProfileMode::ReadWrite);
    drop(p);
    assert!(fs::read_to_string(dir.join("layout")).unwrap().starts_with("leanium-profile 1\nsalt "));
}

#[test]
fn damaged_files_of_every_kind_open_as_empty_and_never_panic() {
    let t = Tmp::new("garbage");
    let srv = cache_server();
    let dir = t.path().join("p");
    {
        let p = reopen(&dir, fast()).unwrap();
        let c = client_with(&srv, &p, 0);
        c.fetch(&Request::get(srv.url("/a"))).unwrap();
        p.cookie_jar().store(&Url::parse(&srv.url("/")).unwrap(), &["k=v; Max-Age=3600".into()]);
        p.hsts_note(&Url::parse("https://example.com/").unwrap(), "max-age=100");
        p.flush();
    }
    let originals: Vec<(PathBuf, Vec<u8>)> = files(&dir).into_iter().filter(|f| !f.ends_with("lock") && !f.ends_with("layout")).map(|f| (f.clone(), fs::read(&f).unwrap())).collect();
    assert!(originals.len() >= 4);
    for round in 0..3 {
        for (f, data) in &originals {
            let bad: Vec<u8> = match round {
                0 => noise(data.len().max(10), 5),
                1 => Vec::new(),
                _ => data.iter().map(|b| b ^ 0x5a).collect(),
            };
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, bad).unwrap();
        }
        let p = reopen(&dir, fast()).unwrap();
        let c = client_with(&srv, &p, 0);
        assert_eq!(c.fetch(&Request::get(srv.url("/a"))).unwrap().body, text_body(2000));
        assert!(p.cookie_jar().is_empty());
        assert!(!p.is_hsts_host("example.com"));
        p.flush();
        drop(c);
        drop(p);
        let _ = fs::remove_dir_all(dir.join("cache"));
    }
}

// ------------------------------------------------------------------------ lock

#[test]
fn second_open_in_one_process_is_read_only_or_an_error() {
    let t = Tmp::new("lock1");
    let first = Profile::open(t.path()).unwrap();
    assert_eq!(first.mode(), ProfileMode::ReadWrite);
    let second = Profile::open(t.path()).unwrap();
    assert_eq!(second.mode(), ProfileMode::ReadOnly);
    assert!(matches!(second.clear(ClearWhat::All, None), Err(ProfileError::ReadOnly)));
    assert!(matches!(reopen(t.path(), ProfileOptions { on_locked: OnLocked::Fail, ..ProfileOptions::default() }), Err(ProfileError::Locked)));
    drop(second);
    drop(first);
    assert_eq!(Profile::open(t.path()).unwrap().mode(), ProfileMode::ReadWrite);
}

/// Child side of the two-process tests: does nothing unless started by them.
#[test]
fn child_probe() {
    let Ok(dir) = std::env::var("LEAN_PROFILE_CHILD_DIR") else { return };
    let fail = std::env::var("LEAN_PROFILE_CHILD_FAIL").is_ok();
    let opts = ProfileOptions { on_locked: if fail { OnLocked::Fail } else { OnLocked::ReadOnly }, ..ProfileOptions::default() };
    match reopen(&dir, opts) {
        Ok(p) => {
            println!("CHILD mode={:?}", p.mode());
            if std::env::var("LEAN_PROFILE_CHILD_HOLD").is_ok() {
                // Hold the profile until killed.
                std::io::stdout().flush().unwrap();
                std::thread::sleep(Duration::from_secs(60));
            }
        }
        Err(ProfileError::Locked) => println!("CHILD locked"),
        Err(e) => println!("CHILD error {e}"),
    }
}

fn run_child(dir: &Path, envs: &[(&str, &str)]) -> String {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_probe", "--nocapture", "--test-threads=1"])
        .env("LEAN_PROFILE_CHILD_DIR", dir)
        .envs(envs.iter().copied())
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).lines().find_map(|l| l.find("CHILD").map(|i| l[i..].to_string())).unwrap_or("CHILD none".to_string())
}

#[test]
fn two_processes_one_writer() {
    let t = Tmp::new("lock2");
    let p = Profile::open(t.path()).unwrap();
    assert_eq!(run_child(t.path(), &[]), "CHILD mode=ReadOnly");
    assert_eq!(run_child(t.path(), &[("LEAN_PROFILE_CHILD_FAIL", "1")]), "CHILD locked");
    drop(p);
    assert_eq!(run_child(t.path(), &[]), "CHILD mode=ReadWrite");
}

#[test]
fn a_killed_holder_releases_the_lock() {
    let t = Tmp::new("lock3");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_probe", "--nocapture", "--test-threads=1"])
        .env("LEAN_PROFILE_CHILD_DIR", t.path())
        .env("LEAN_PROFILE_CHILD_HOLD", "1")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // Wait until it has the profile.
    let mut out = child.stdout.take().unwrap();
    let mut seen = Vec::new();
    let t0 = Instant::now();
    while !String::from_utf8_lossy(&seen).contains("CHILD mode=ReadWrite") {
        let mut b = [0u8; 256];
        let n = out.read(&mut b).unwrap();
        assert!(n > 0 && t0.elapsed() < Duration::from_secs(20), "child did not start");
        seen.extend_from_slice(&b[..n]);
    }
    assert_eq!(Profile::open(t.path()).unwrap().mode(), ProfileMode::ReadOnly);
    child.kill().unwrap();
    child.wait().unwrap();
    // The cache was not closed cleanly (marker present): the next open recovers.
    let p = Profile::open(t.path()).unwrap();
    assert_eq!(p.mode(), ProfileMode::ReadWrite);
}

#[test]
fn read_only_profile_reads_and_writes_nothing() {
    let t = Tmp::new("ro");
    let srv = cache_server();
    let dir = t.path().join("p");
    {
        let p = reopen(&dir, fast()).unwrap();
        let c = client_with(&srv, &p, 0);
        c.fetch(&Request::get(srv.url("/a"))).unwrap();
        p.cookie_jar().store(&Url::parse(&srv.url("/")).unwrap(), &["k=v; Max-Age=3600".into()]);
        p.flush();
    }
    let writer = reopen(&dir, fast()).unwrap();
    let ro = Profile::open_with(&dir, fast()).unwrap();
    assert_eq!(ro.mode(), ProfileMode::ReadOnly);
    let before = fingerprint(&dir);
    let hits = srv.hits();
    let c = client_with(&srv, &ro, 0);
    let f = c.fetch_detailed(&Request::get(srv.url("/a"))).unwrap();
    assert_eq!(f.cache, CacheOutcome::Hit, "the read-only profile still serves its cache");
    assert_eq!(srv.hits(), hits);
    c.fetch(&Request::get(srv.url("/b"))).unwrap();
    ro.cookie_jar().store(&Url::parse(&srv.url("/")).unwrap(), &["new=1; Max-Age=3600".into()]);
    assert!(ro.cookie_jar().cookies_for(&Url::parse(&srv.url("/")).unwrap()).unwrap().contains("k=v"));
    ro.hsts_note(&Url::parse("https://example.org/").unwrap(), "max-age=100");
    ro.flush();
    drop(c);
    drop(ro);
    assert_eq!(fingerprint(&dir).keys().collect::<Vec<_>>(), before.keys().collect::<Vec<_>>(), "no file appeared");
    assert_eq!(fingerprint(&dir), before, "no file changed");
    drop(writer);
}

// ------------------------------------------------------------------------ disk cache

#[test]
fn warm_restart_is_served_from_disk_without_the_network() {
    let t = Tmp::new("warm");
    let srv = cache_server();
    let dir = t.path().join("p");
    {
        let p = reopen(&dir, fast()).unwrap();
        let c = client_with(&srv, &p, 1 << 20);
        let f = c.fetch_detailed(&Request::get(srv.url("/a"))).unwrap();
        assert_eq!(f.cache, CacheOutcome::Network);
        c.fetch(&Request::get(srv.url("/b"))).unwrap();
        p.flush();
        let u = p.disk_usage();
        assert_eq!(u.cache_entries, 2);
        assert!(u.cache_bytes < 2000 + 500, "text is stored compressed: {u:?}");
    }
    assert_eq!(srv.hits(), 2);
    let p = reopen(&dir, fast()).unwrap();
    assert_eq!(p.disk_entries(), 2, "the index is loaded without reading bodies");
    let c = client_with(&srv, &p, 1 << 20);
    let f = c.fetch_detailed(&Request::get(srv.url("/a"))).unwrap();
    assert_eq!(f.cache, CacheOutcome::Hit);
    assert_eq!(f.wire_bytes, 0);
    assert_eq!(f.response.body, text_body(2000));
    assert_eq!(f.response.mime, "text/html");
    assert_eq!(f.address_space, Some(AddressSpace::Public));
    assert_eq!(srv.hits(), 2, "nothing went over the network");
    assert_eq!(p.stats().disk_hits, 1);
    // Promoted into memory: the second hit does not touch the disk.
    c.fetch(&Request::get(srv.url("/a"))).unwrap();
    assert_eq!(p.stats().disk_hits, 1);
}

#[test]
fn stale_entries_are_revalidated_after_restart_and_the_disk_entry_is_updated() {
    let t = Tmp::new("reval");
    let dir = t.path().join("p");
    let gen = Arc::new(AtomicUsize::new(0));
    let g2 = gen.clone();
    let srv = serve(move |r| {
        let n = g2.load(Ordering::SeqCst);
        if r.header("if-none-match") == Some("\"v1\"") {
            return http(304, &[("etag", "\"v1\""), ("cache-control", "max-age=3600"), ("x-generation", &n.to_string())], b"");
        }
        http(200, &[("content-type", "text/plain"), ("etag", "\"v1\""), ("cache-control", "max-age=0"), ("x-generation", "0")], &text_body(3000))
    });
    {
        let p = reopen(&dir, fast()).unwrap();
        let c = client_with(&srv, &p, 0);
        c.fetch(&Request::get(srv.url("/x"))).unwrap();
    }
    gen.store(7, Ordering::SeqCst);
    {
        let p = reopen(&dir, fast()).unwrap();
        let c = client_with(&srv, &p, 0);
        let f = c.fetch_detailed(&Request::get(srv.url("/x"))).unwrap();
        assert_eq!((f.cache, p.mode()), (CacheOutcome::Revalidated, ProfileMode::ReadWrite));
        assert_eq!(f.response.body, text_body(3000));
        assert_eq!(f.response.header("x-generation"), Some("7"));
        assert!(f.wire_bytes < 300, "only the 304 crossed the wire: {}", f.wire_bytes);
    }
    // The 304 refreshed the stored entry: now fresh for an hour, with the merged header.
    let p = reopen(&dir, fast()).unwrap();
    let c = client_with(&srv, &p, 0);
    let hits = srv.hits();
    let f = c.fetch_detailed(&Request::get(srv.url("/x"))).unwrap();
    assert_eq!(f.cache, CacheOutcome::Hit);
    assert_eq!(f.response.header("x-generation"), Some("7"));
    assert_eq!(srv.hits(), hits);
}

#[test]
fn no_store_set_cookie_and_non_200_never_reach_the_disk_but_private_does() {
    let t = Tmp::new("nostore");
    let dir = t.path().join("p");
    let srv = serve(|r| match r.path.as_str() {
        "/nostore" => http(200, &[("cache-control", "no-store, max-age=3600"), ("content-type", "text/plain")], b"secret-nostore"),
        "/cookie" => http(200, &[("cache-control", "max-age=3600"), ("set-cookie", "a=b"), ("content-type", "text/plain")], b"secret-cookie"),
        "/private" => http(200, &[("cache-control", "private, max-age=3600"), ("content-type", "text/plain")], b"visible-private-body-visible-private-body-visible-private-body-visible-private-body-visible-private-body-visible-private-body"),
        "/nope" => http(404, &[("cache-control", "max-age=3600")], b"secret-404"),
        _ => http(200, &[], b""),
    });
    {
        let p = reopen(&dir, fast()).unwrap();
        let c = client_with(&srv, &p, 0);
        for path in ["/nostore", "/cookie", "/private", "/nope"] {
            c.fetch(&Request::get(srv.url(path))).unwrap();
        }
        p.flush();
        assert_eq!(p.disk_entries(), 1);
    }
    assert_eq!(entry_files(&dir).len(), 1);
    for f in files(&dir) {
        let data = fs::read(&f).unwrap();
        for needle in ["secret-nostore", "secret-cookie", "secret-404"] {
            assert!(!data.windows(needle.len()).any(|w| w == needle.as_bytes()), "{needle} found in {f:?}");
        }
    }
}

#[test]
fn private_network_responses_stay_off_the_disk_unless_asked() {
    let t = Tmp::new("private");
    let srv = cache_server();
    for (allow, expect) in [(false, 0usize), (true, 1usize)] {
        let dir = t.path().join(format!("p{allow}"));
        let p = reopen(&dir, ProfileOptions { cache_private_networks: allow, ..fast() }).unwrap();
        let c = Client::new(ClientConfig {
            profile: Some(p.clone()),
            cache_budget_bytes: 0,
            test_address_spaces: vec![(srv.addr, AddressSpace::Local)],
            ..ClientConfig::default()
        });
        c.fetch(&Request::get(srv.url("/b"))).unwrap();
        p.flush();
        assert_eq!(p.disk_entries(), expect);
        if allow {
            // The address space is stored with the entry: a request that may only reach public
            // addresses does not get it from disk.
            let hits = srv.hits();
            let mut r = Request::get(srv.url("/b"));
            r.addresses = AddressPolicy::AtLeast(AddressSpace::Public);
            assert!(c.fetch(&r).is_err(), "the local address is refused");
            let mut r = Request::get(srv.url("/b"));
            r.addresses = AddressPolicy::Any;
            assert_eq!(c.fetch_detailed(&r).unwrap().address_space, Some(AddressSpace::Local));
            assert_eq!(srv.hits(), hits, "second fetch is a disk hit");
            drop(c);
            drop(p);
            let p = reopen(&dir, ProfileOptions { cache_private_networks: allow, ..fast() }).unwrap();
            let c = Client::new(ClientConfig {
                profile: Some(p.clone()),
                cache_budget_bytes: 0,
                test_address_spaces: vec![(srv.addr, AddressSpace::Local)],
                ..ClientConfig::default()
            });
            let mut r = Request::get(srv.url("/b"));
            r.addresses = AddressPolicy::AtLeast(AddressSpace::Public);
            let hits = srv.hits();
            assert!(c.fetch(&r).is_err(), "a disk entry from a local address must not satisfy a public-only request");
            assert_eq!(srv.hits(), hits);
        }
    }
}

#[test]
fn double_keyed_cache_partitions_do_not_see_each_other() {
    let t = Tmp::new("partition");
    let dir = t.path().join("p");
    let srv = cache_server();
    let req = |site: Option<&str>| {
        let mut r = Request::get(srv.url("/a"));
        r.cache_partition = site.map(str::to_string);
        r
    };
    {
        let p = reopen(&dir, fast()).unwrap();
        let c = client_with(&srv, &p, 0);
        for site in [Some("https://one.example"), Some("https://two.example"), None] {
            assert_eq!(c.fetch_detailed(&req(site)).unwrap().cache, CacheOutcome::Network, "{site:?}");
        }
        p.flush();
        assert_eq!(p.disk_entries(), 3, "same URL, three partitions, three entries");
    }
    assert_eq!(entry_files(&dir).len(), 3);
    let p = reopen(&dir, fast()).unwrap();
    let c = client_with(&srv, &p, 0);
    let hits = srv.hits();
    for site in [Some("https://one.example"), Some("https://two.example"), None] {
        assert_eq!(c.fetch_detailed(&req(site)).unwrap().cache, CacheOutcome::Hit);
    }
    assert_eq!(srv.hits(), hits);
    // A site that never loaded the URL does not find it.
    assert_eq!(c.fetch_detailed(&req(Some("https://three.example"))).unwrap().cache, CacheOutcome::Network);
    // Clearing one site removes its partition only.
    p.flush();
    c.clear_data(ClearWhat::Cache, Some("https://one.example")).unwrap();
    assert_eq!(p.disk_entries(), 3);
    assert_eq!(c.fetch_detailed(&req(Some("https://one.example"))).unwrap().cache, CacheOutcome::Network);
    assert_eq!(c.fetch_detailed(&req(Some("https://two.example"))).unwrap().cache, CacheOutcome::Hit);
}

#[test]
fn vary_values_are_never_written_to_disk_and_still_separate_variants() {
    let t = Tmp::new("vary");
    let dir = t.path().join("p");
    let srv = serve(|r| {
        let tok = r.header("x-token").unwrap_or("none").to_string();
        http(200, &[("content-type", "text/plain"), ("cache-control", "max-age=3600"), ("vary", "X-Token")], format!("for token of {} bytes", tok.len()).as_bytes())
    });
    let with = |tok: &str| {
        let mut r = Request::get(srv.url("/v"));
        r.headers.push(("X-Token".into(), tok.into()));
        r
    };
    {
        let p = reopen(&dir, fast()).unwrap();
        let c = client_with(&srv, &p, 0);
        assert_eq!(c.fetch(&with("SECRET123token")).unwrap().body, b"for token of 14 bytes");
        p.flush();
    }
    for f in files(&dir) {
        let data = fs::read(&f).unwrap();
        assert!(!data.windows(9).any(|w| w == b"SECRET123"), "vary value in {f:?}");
    }
    let p = reopen(&dir, fast()).unwrap();
    let c = client_with(&srv, &p, 0);
    let hits = srv.hits();
    assert_eq!(c.fetch_detailed(&with("SECRET123token")).unwrap().cache, CacheOutcome::Hit);
    assert_eq!(srv.hits(), hits);
    let other = c.fetch_detailed(&with("other")).unwrap();
    assert_eq!(other.cache, CacheOutcome::Network);
    assert_eq!(other.response.body, b"for token of 5 bytes");
}

#[test]
fn lru_eviction_keeps_the_recently_used_and_respects_the_budget() {
    let t = Tmp::new("evict");
    let dir = t.path().join("p");
    let srv = cache_server();
    // An entry is about 7.3 KB: two 4 KiB blocks. Budget: four of them.
    let opts = ProfileOptions { cache_budget_bytes: 4 * 8192, ..fast() };
    let p = reopen(&dir, opts).unwrap();
    let c = client_with(&srv, &p, 0);
    for k in 0..4 {
        c.fetch(&Request::get(srv.url(&format!("/n/{k}")))).unwrap();
        p.flush();
    }
    assert_eq!(p.disk_entries(), 4);
    // Touch 0 (a disk hit), then add 4 and 5: the least recently used (1, 2) go.
    assert_eq!(c.fetch_detailed(&Request::get(srv.url("/n/0"))).unwrap().cache, CacheOutcome::Hit);
    for k in 4..6 {
        c.fetch(&Request::get(srv.url(&format!("/n/{k}")))).unwrap();
        p.flush();
    }
    assert_eq!(p.disk_entries(), 4);
    let u = p.disk_usage();
    assert!(u.cache_allocated_bytes <= 4 * 8192, "{u:?}");
    assert_eq!(p.stats().disk_evictions, 2);
    let hits = srv.hits();
    for (k, kept) in [(0, true), (1, false), (2, false), (3, true), (4, true), (5, true)] {
        let f = c.fetch_detailed(&Request::get(srv.url(&format!("/n/{k}")))).unwrap();
        assert_eq!(f.cache == CacheOutcome::Hit, kept, "entry {k}");
        assert_eq!(f.response.body, noise(7000, k));
        if !kept {
            p.flush(); // re-storing it evicts again; stop checking order after the first miss
            break;
        }
    }
    assert!(srv.hits() > hits);
    assert_eq!(entry_files(&dir).len(), 4);
}

#[test]
fn entries_over_the_size_cap_are_not_stored() {
    let t = Tmp::new("cap");
    let srv = cache_server();
    let p = reopen(t.path().join("p"), ProfileOptions { max_entry_bytes: 1000, ..fast() }).unwrap();
    let c = client_with(&srv, &p, 0);
    c.fetch(&Request::get(srv.url("/a"))).unwrap(); // 2000 bytes decoded
    c.fetch(&Request::get(srv.url("/b"))).unwrap(); // 500
    p.flush();
    assert_eq!(p.disk_entries(), 1);
}

#[test]
fn torn_and_flipped_entry_files_never_give_a_wrong_body() {
    let t = Tmp::new("torn");
    let dir = t.path().join("p");
    let srv = cache_server();
    {
        let p = reopen(&dir, fast()).unwrap();
        let c = client_with(&srv, &p, 0);
        c.fetch(&Request::get(srv.url("/b"))).unwrap();
    }
    let file = entry_files(&dir).pop().unwrap();
    let good = fs::read(&file).unwrap();
    let head_len = u32::from_le_bytes([good[4], good[5], good[6], good[7]]) as usize;
    assert!(good.len() > 12 + head_len, "there is a body");
    // Offset classes: empty, inside magic, inside the prefix, prefix end, inside the head, head end,
    // inside the body, one byte short; every length for a short file would be redundant here, so
    // every single offset is tried.
    let mut stores_before = 0;
    for cut in 0..good.len() {
        fs::write(&file, &good[..cut]).unwrap();
        let p = reopen(&dir, fast()).unwrap();
        let c = client_with(&srv, &p, 0);
        let f = c.fetch_detailed(&Request::get(srv.url("/b"))).unwrap();
        assert_eq!(f.response.body, text_body(500), "cut at {cut}");
        assert_eq!(f.cache, CacheOutcome::Network, "a torn entry is a miss (cut {cut})");
        p.flush();
        stores_before += p.stats().disk_stores;
        // The entry was rewritten whole.
        assert_eq!(fs::read(&entry_files(&dir).pop().unwrap()).unwrap().len(), good.len());
    }
    assert!(stores_before > 0);
    for i in 0..good.len() {
        let mut bad = good.clone();
        bad[i] ^= 0x01 << (i % 8);
        fs::write(&file, &bad).unwrap();
        let p = reopen(&dir, fast()).unwrap();
        let c = client_with(&srv, &p, 0);
        let f = c.fetch_detailed(&Request::get(srv.url("/b"))).unwrap();
        assert_eq!(f.response.body, text_body(500), "flip at {i}");
        if f.cache == CacheOutcome::Hit {
            panic!("a flipped byte at {i} was served as a hit");
        }
        p.flush();
    }
    // Trailing garbage too.
    let mut longer = good.clone();
    longer.extend_from_slice(b"junk");
    fs::write(&file, longer).unwrap();
    let p = reopen(&dir, fast()).unwrap();
    let c = client_with(&srv, &p, 0);
    assert_eq!(c.fetch_detailed(&Request::get(srv.url("/b"))).unwrap().cache, CacheOutcome::Network);
}

#[test]
fn damaged_index_is_rebuilt_from_the_entry_files() {
    let t = Tmp::new("index");
    let dir = t.path().join("p");
    let srv = cache_server();
    {
        let p = reopen(&dir, fast()).unwrap();
        let c = client_with(&srv, &p, 0);
        for k in 0..5 {
            c.fetch(&Request::get(srv.url(&format!("/n/{k}")))).unwrap();
        }
        c.fetch(&Request::get(srv.url("/a"))).unwrap();
    }
    let index = dir.join("cache/index");
    let good = fs::read(&index).unwrap();
    let damages: Vec<(&str, Option<Vec<u8>>)> = vec![
        ("deleted", None),
        ("empty", Some(Vec::new())),
        ("truncated", Some(good[..good.len() / 2].to_vec())),
        ("flipped", Some(good.iter().enumerate().map(|(i, b)| if i == good.len() / 2 { b ^ 0xff } else { *b }).collect())),
        ("garbage", Some(noise(good.len(), 3))),
    ];
    for (name, damage) in damages {
        match damage {
            None => fs::remove_file(&index).unwrap(),
            Some(d) => fs::write(&index, d).unwrap(),
        }
        let p = reopen(&dir, fast()).unwrap();
        assert_eq!(p.disk_entries(), 6, "{name}: rebuilt from heads");
        let c = client_with(&srv, &p, 0);
        let hits = srv.hits();
        for k in 0..5 {
            let f = c.fetch_detailed(&Request::get(srv.url(&format!("/n/{k}")))).unwrap();
            assert_eq!(f.cache, CacheOutcome::Hit, "{name} {k}");
            assert_eq!(f.response.body, noise(7000, k));
        }
        assert_eq!(srv.hits(), hits);
    }
}

#[test]
fn crash_image_adopts_entries_written_after_the_last_index_and_drops_leftovers() {
    let t = Tmp::new("crash");
    let dir = t.path().join("p");
    let image = t.path().join("image");
    let srv = cache_server();
    {
        // Index writes are an hour away: only the entry files are on disk when the image is taken.
        let p = reopen(&dir, ProfileOptions { debounce: Duration::from_secs(720), ..ProfileOptions::default() }).unwrap();
        let c = client_with(&srv, &p, 0);
        for k in 0..3 {
            c.fetch(&Request::get(srv.url(&format!("/n/{k}")))).unwrap();
        }
        let t0 = Instant::now();
        while entry_files(&dir).len() < 3 {
            assert!(t0.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!dir.join("cache/index").exists());
        assert!(dir.join("cache/dirty").exists());
        copy_dir(&dir, &image); // what a crash would leave
        // And a torn temporary file and a stray file.
        let shard = entry_files(&image)[0].parent().unwrap().to_path_buf();
        fs::write(shard.join(".tmp-999-1"), b"half").unwrap();
        fs::write(shard.join("0123456789abcdef.e"), b"not an entry").unwrap();
    }
    let _ = fs::remove_file(image.join("lock"));
    let p = reopen(&image, fast()).unwrap();
    assert_eq!(p.disk_entries(), 3);
    assert!(!files(&image).iter().any(|f| f.file_name().is_some_and(|n| n.to_string_lossy().starts_with(".tmp-"))));
    assert_eq!(entry_files(&image).len(), 3, "the stray file was removed");
    let c = client_with(&srv, &p, 0);
    let hits = srv.hits();
    for k in 0..3 {
        assert_eq!(c.fetch_detailed(&Request::get(srv.url(&format!("/n/{k}")))).unwrap().cache, CacheOutcome::Hit);
    }
    assert_eq!(srv.hits(), hits);
}

#[test]
fn an_entry_file_deleted_behind_the_cache_is_just_a_miss() {
    let t = Tmp::new("deleted");
    let dir = t.path().join("p");
    let srv = cache_server();
    {
        let p = reopen(&dir, fast()).unwrap();
        client_with(&srv, &p, 0).fetch(&Request::get(srv.url("/a"))).unwrap();
    }
    for f in entry_files(&dir) {
        fs::remove_file(f).unwrap();
    }
    let p = reopen(&dir, fast()).unwrap();
    assert_eq!(p.disk_entries(), 1);
    let c = client_with(&srv, &p, 0);
    assert_eq!(c.fetch_detailed(&Request::get(srv.url("/a"))).unwrap().cache, CacheOutcome::Network);
    p.flush();
    assert_eq!(p.disk_entries(), 1);
}

#[test]
fn threads_share_one_profile() {
    let t = Tmp::new("threads");
    let dir = t.path().join("p");
    let srv = serve(|r| {
        let k: u64 = r.path.trim_start_matches("/n/").parse().unwrap_or(0);
        http(200, &[("content-type", "text/plain"), ("cache-control", "max-age=3600")], &text_body(1000 + k as usize))
    });
    let p = reopen(&dir, fast()).unwrap();
    let c = Arc::new(client_with(&srv, &p, 0));
    let jar = p.cookie_jar();
    std::thread::scope(|s| {
        for th in 0..8u64 {
            let (c, jar, url) = (c.clone(), jar.clone(), srv.url(""));
            s.spawn(move || {
                for round in 0..3 {
                    for k in 0..40u64 {
                        let r = c.fetch(&Request::get(format!("{url}/n/{}", (k + th * 5) % 60))).unwrap();
                        assert_eq!(r.body, text_body(1000 + ((k + th * 5) % 60) as usize));
                    }
                    jar.store(&Url::parse(&url).unwrap(), &[format!("t{th}r{round}=1; Max-Age=3600")]);
                    if th == 0 && round == 1 {
                        c.profile().flush();
                    }
                    if th == 1 && round == 2 {
                        let _ = c.clear_data(ClearWhat::Cache, Some("nobody.example"));
                    }
                }
            });
        }
    });
    p.flush();
    assert_eq!(p.disk_entries(), 60);
    assert_eq!(jar.len(), 24);
    drop(c);
    drop(p);
    let p = reopen(&dir, fast()).unwrap();
    assert_eq!(p.cookie_jar().len(), 24);
    assert_eq!(p.disk_entries(), 60);
}

// ------------------------------------------------------------------------ cookies

fn site() -> Url {
    Url::parse("https://www.example.com/app/").unwrap()
}

#[test]
fn only_cookies_with_an_expiry_survive_a_restart() {
    let t = Tmp::new("cookies");
    let dir = t.path().join("p");
    {
        let p = reopen(&dir, fast()).unwrap();
        let jar = p.cookie_jar();
        jar.store(&site(), &["sid=PERSISTENT; Max-Age=3600; Secure; HttpOnly; SameSite=Lax; Path=/app".into()]);
        jar.store(&site(), &["tmp=SESSIONONLY; Path=/".into()]);
        jar.store(&site(), &["dom=D; Domain=example.com; Expires=Fri, 01 Jan 2100 00:00:00 GMT".into()]);
        assert_eq!(jar.len(), 3);
        p.flush();
    }
    let raw = fs::read(dir.join("cookies")).unwrap();
    assert!(!raw.windows(11).any(|w| w == b"SESSIONONLY"), "session cookie on disk");
    assert!(raw.windows(10).any(|w| w == b"PERSISTENT"), "documented: stored in the clear");
    let p = reopen(&dir, fast()).unwrap();
    let jar = p.cookie_jar();
    assert_eq!(jar.len(), 2);
    assert_eq!(jar.cookies_for(&site()).as_deref(), Some("sid=PERSISTENT; dom=D"));
    let snap = jar.snapshot();
    let sid = snap.iter().find(|c| c.name == "sid").unwrap();
    assert!(sid.secure && sid.http_only && sid.host_only && sid.path == "/app");
    assert_eq!(jar.cookies_for_script(&site()).as_deref(), Some("dom=D"), "HttpOnly survives as HttpOnly");
    assert!(jar.cookies_for(&Url::parse("http://www.example.com/app/").unwrap()).is_some_and(|c| !c.contains("sid")), "Secure survives");
}

#[test]
fn expired_cookies_are_dropped_at_load_and_deletions_persist() {
    let t = Tmp::new("cookie-exp");
    let dir = t.path().join("p");
    {
        let p = reopen(&dir, fast()).unwrap();
        let jar = p.cookie_jar();
        jar.store(&site(), &["short=1; Max-Age=1".into(), "keep=1; Max-Age=3600".into(), "gone=1; Max-Age=3600".into()]);
        p.flush();
        jar.store(&site(), &["gone=; Max-Age=0".into()]);
        p.flush();
    }
    std::thread::sleep(Duration::from_millis(2100));
    let p = reopen(&dir, fast()).unwrap();
    let jar = p.cookie_jar();
    assert_eq!(jar.cookies_for(&site()).as_deref(), Some("keep=1"));
    assert_eq!(jar.len(), 1, "expired and deleted cookies are not even loaded");
}

#[test]
fn cookie_limits_per_domain_and_total_hold_after_a_restart() {
    let t = Tmp::new("cookie-limit");
    let dir = t.path().join("p");
    let opts = ProfileOptions { max_cookies: 100, ..fast() };
    {
        let p = reopen(&dir, opts.clone()).unwrap();
        let jar = p.cookie_jar();
        // One domain: at most 50.
        let one = Url::parse("https://one.example.com/").unwrap();
        for i in 0..80 {
            jar.store(&one, &[format!("c{i}=1; Max-Age=3600")]);
        }
        assert_eq!(jar.len(), 50);
        // Many domains: at most 100 in total.
        for d in 0..20 {
            let u = Url::parse(&format!("https://d{d}.example.org/")).unwrap();
            for i in 0..20 {
                jar.store(&u, &[format!("c{i}=1; Max-Age=3600")]);
            }
        }
        assert_eq!(jar.len(), 100);
        p.flush();
    }
    let p = reopen(&dir, opts).unwrap();
    assert_eq!(p.cookie_jar().len(), 100);
}

#[test]
fn cookie_writes_are_debounced_and_arrive() {
    let t = Tmp::new("cookie-debounce");
    let dir = t.path().join("p");
    let p = reopen(&dir, ProfileOptions { debounce: Duration::from_millis(400), ..ProfileOptions::default() }).unwrap();
    let jar = p.cookie_jar();
    jar.store(&site(), &["a=1; Max-Age=3600".into()]);
    assert!(!dir.join("cookies").exists(), "not written at once");
    let t0 = Instant::now();
    while !dir.join("cookies").exists() {
        assert!(t0.elapsed() < Duration::from_secs(5), "never written");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(t0.elapsed() >= Duration::from_millis(300), "waited for the batch");
}

#[test]
fn memory_cookie_jar_is_unchanged_by_the_hooks() {
    // The plain jar has no hook and no count limit.
    let jar = MemoryCookieJar::new();
    for i in 0..60 {
        let u = Url::parse(&format!("https://d{i}.example.net/")).unwrap();
        jar.store(&u, &["a=1; Max-Age=3600".to_string()]);
    }
    assert_eq!(jar.len(), 60);
}

// ------------------------------------------------------------------------ HSTS

#[test]
fn hsts_upgrade_rules() {
    let p = Profile::ephemeral();
    let u = |s: &str| Url::parse(s).unwrap();
    p.hsts_note(&u("http://plain.example/"), "max-age=1000");
    assert!(p.hsts_upgrade(&u("http://plain.example/")).is_none(), "a header over http counts for nothing");
    p.hsts_note(&u("https://secure.example/"), "max-age=1000; includeSubDomains");
    assert_eq!(p.hsts_upgrade(&u("http://secure.example/x?y#z")).unwrap().as_str(), "https://secure.example/x?y#z");
    assert_eq!(p.hsts_upgrade(&u("http://secure.example:80/")).unwrap().as_str(), "https://secure.example/", "port 80 becomes 443");
    assert_eq!(p.hsts_upgrade(&u("http://secure.example:8080/")).unwrap().as_str(), "https://secure.example:8080/");
    assert_eq!(p.hsts_upgrade(&u("http://a.b.secure.example/")).unwrap().as_str(), "https://a.b.secure.example/");
    assert!(p.hsts_upgrade(&u("https://secure.example/")).is_none());
    assert_eq!(p.hsts_upgrade(&u("ws://secure.example/s")).unwrap().as_str(), "wss://secure.example/s");
    assert!(p.hsts_upgrade(&u("wss://secure.example/")).is_none());
    assert!(p.hsts_upgrade(&u("ws://insecure.example/")).is_none());
    assert!(p.hsts_upgrade(&u("http://insecure.example/")).is_none());
    assert!(p.hsts_upgrade(&u("http://notsecure.example/")).is_none());
    p.hsts_note(&u("https://127.0.0.1/"), "max-age=1000");
    p.hsts_note(&u("https://[::1]/"), "max-age=1000");
    assert!(p.hsts_upgrade(&u("http://127.0.0.1/")).is_none(), "never for IP addresses");
    p.hsts_note(&u("https://co.uk/"), "max-age=1000; includeSubDomains");
    assert!(p.hsts_upgrade(&u("http://foo.co.uk/")).is_none(), "never for a public suffix");
    p.hsts_note(&u("https://secure.example/"), "max-age=0");
    assert!(p.hsts_upgrade(&u("http://secure.example/")).is_none(), "max-age=0 forgets");
    p.hsts_note(&u("https://bad.example/"), "includeSubDomains");
    p.hsts_note(&u("https://bad.example/"), "max-age=5; max-age=6");
    assert!(!p.is_hsts_host("bad.example"));
    assert_eq!(p.stats().hsts_upgrades, 5);
}

#[test]
fn hsts_expires() {
    let p = Profile::ephemeral();
    p.hsts_note(&Url::parse("https://short.example/").unwrap(), "max-age=1");
    assert!(p.is_hsts_host("short.example"));
    std::thread::sleep(Duration::from_millis(2100));
    assert!(!p.is_hsts_host("short.example"));
}

/// A blocking HTTPS/1.1 server for names under `hsts.test`.
fn tls_server(handler: impl Fn(&str, &str) -> (u16, Vec<(String, String)>, Vec<u8>) + Send + Sync + 'static) -> (SocketAddr, Vec<u8>, Arc<AtomicUsize>) {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let ck = rcgen::generate_simple_self_signed(vec!["hsts.test".to_string(), "sub.hsts.test".to_string()]).unwrap();
    let cert_der = ck.cert.der().to_vec();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(ck.signing_key.serialize_der()));
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(cert_der.clone())], key)
        .unwrap();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    let cfg = Arc::new(cfg);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let handler = Arc::new(handler);
    let h2 = hits.clone();
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let (cfg, handler, hits) = (cfg.clone(), handler.clone(), h2.clone());
            std::thread::spawn(move || {
                let Ok(conn) = rustls::ServerConnection::new(cfg) else { return };
                let mut tls = rustls::StreamOwned::new(conn, s);
                let mut buf = Vec::new();
                loop {
                    let end = loop {
                        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break p;
                        }
                        let mut tmp = [0u8; 2048];
                        match tls.read(&mut tmp) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&tmp[..n]),
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..end]).to_string();
                    buf.drain(..end + 4);
                    hits.fetch_add(1, Ordering::SeqCst);
                    let path = head.split(' ').nth(1).unwrap_or("/").to_string();
                    let host = head.lines().find_map(|l| l.strip_prefix("Host: ").or_else(|| l.strip_prefix("host: "))).unwrap_or("").to_string();
                    let (status, headers, body) = handler(&path, &host);
                    let mut out = format!("HTTP/1.1 {status} X\r\n");
                    for (k, v) in headers {
                        out.push_str(&format!("{k}: {v}\r\n"));
                    }
                    out.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
                    let mut bytes = out.into_bytes();
                    bytes.extend_from_slice(&body);
                    if tls.write_all(&bytes).is_err() || tls.flush().is_err() {
                        return;
                    }
                }
            });
        }
    });
    (addr, cert_der, hits)
}

#[test]
fn hsts_end_to_end_over_tls_persisted_and_applied_to_redirects() {
    let t = Tmp::new("hsts-e2e");
    let dir = t.path().join("p");
    let (addr, cert, hits) = tls_server(|path, host| {
        let port = host.rsplit(':').next().unwrap_or("");
        match path {
            "/sts" => (200, vec![("Strict-Transport-Security".into(), "max-age=3600; includeSubDomains".into())], b"secure".to_vec()),
            "/sts0" => (200, vec![("Strict-Transport-Security".into(), "max-age=0".into())], b"cleared".to_vec()),
            "/redir" => (302, vec![("Location".into(), format!("http://hsts.test:{port}/final"))], Vec::new()),
            "/final" => (200, vec![], b"final".to_vec()),
            _ => (200, vec![], b"plain".to_vec()),
        }
    });
    let port = addr.port();
    let mk = |p: &Profile| {
        Client::new(ClientConfig {
            profile: Some(p.clone()),
            test_root_certs: vec![cert.clone()],
            test_resolver: Some(Arc::new(move |h: &str, _| (h.ends_with("hsts.test")).then(|| vec![addr]))),
            cache_budget_bytes: 0,
            ..ClientConfig::default()
        })
    };
    {
        let p = reopen(&dir, fast()).unwrap();
        let c = mk(&p);
        // Before any header: http is not upgraded (and the TLS-only server cannot answer it).
        assert!(c.fetch(&Request::get(format!("http://hsts.test:{port}/x"))).is_err());
        assert_eq!(c.fetch(&Request::get(format!("https://hsts.test:{port}/sts"))).unwrap().body, b"secure");
        // Now the plain-http URL is upgraded before connecting, also for subdomains.
        let r = c.fetch(&Request::get(format!("http://hsts.test:{port}/x"))).unwrap();
        assert_eq!(r.body, b"plain");
        assert_eq!(r.final_url, format!("https://hsts.test:{port}/x"));
        let r = c.fetch(&Request::get(format!("http://sub.hsts.test:{port}/x"))).unwrap();
        assert_eq!(r.final_url, format!("https://sub.hsts.test:{port}/x"));
        // A redirect to http is upgraded at the hop.
        let r = c.fetch(&Request::get(format!("https://hsts.test:{port}/redir"))).unwrap();
        assert_eq!(r.body, b"final");
        assert_eq!(r.final_url, format!("https://hsts.test:{port}/final"));
        p.flush();
        assert!(dir.join("hsts").exists());
        assert!(dir.join("protocols").exists(), "the origin's protocol verdict is remembered");
        assert_eq!(c.stats().alpn_http1, 2);
    }
    let before = hits.load(Ordering::SeqCst);
    {
        // A new process: HSTS and the HTTP/1.1 verdict come from disk.
        let p = reopen(&dir, fast()).unwrap();
        assert!(p.is_hsts_host("sub.hsts.test"));
        let c = mk(&p);
        let r = c.fetch(&Request::get(format!("http://hsts.test:{port}/y"))).unwrap();
        assert_eq!(r.final_url, format!("https://hsts.test:{port}/y"));
        assert_eq!(c.stats().alpn_http1, 0, "no ALPN probe: the protocol was remembered");
        assert!(hits.load(Ordering::SeqCst) > before);
        // max-age=0 over https forgets the host.
        c.fetch(&Request::get(format!("https://hsts.test:{port}/sts0"))).unwrap();
        assert!(!p.is_hsts_host("hsts.test"));
        assert!(c.fetch(&Request::get(format!("http://hsts.test:{port}/z"))).is_err());
    }
    let p = reopen(&dir, fast()).unwrap();
    assert!(!p.is_hsts_host("hsts.test"), "the deletion was persisted");
}

/// Who judges every hop has judged the `http` URL: what the client upgrades is of another site.
#[test]
fn an_upgrade_by_the_client_widens_nothing() {
    let (addr, cert, _) = tls_server(|_, _| {
        let set = |v: &str| ("Set-Cookie".to_string(), v.to_string());
        (200, vec![set("strict=1; SameSite=Strict; Secure"), set("none=1; SameSite=None; Secure")], b"x".to_vec())
    });
    let port = addr.port();
    for (scheme, redirects, want) in [
        ("http", RedirectMode::Manual, "none=1"),
        ("https", RedirectMode::Manual, "strict=1; none=1"),
        ("http", RedirectMode::Follow, "strict=1; none=1"),
    ] {
        let p = Profile::ephemeral();
        p.hsts_note(&Url::parse("https://hsts.test/").unwrap(), "max-age=100");
        let c = Client::new(ClientConfig {
            profile: Some(p.clone()),
            cookie_jar: Some(p.cookie_jar()),
            test_root_certs: vec![cert.clone()],
            test_resolver: Some(Arc::new(move |_: &str, _| Some(vec![addr]))),
            ..ClientConfig::default()
        });
        let r = c.fetch(&Request { redirects, ..Request::get(format!("{scheme}://hsts.test:{port}/")) }).unwrap();
        assert_eq!(r.final_url, format!("https://hsts.test:{port}/"));
        let kept = p.cookie_jar().cookies_for(&Url::parse("https://hsts.test/").unwrap());
        assert_eq!(kept.as_deref(), Some(want), "{scheme} {redirects:?}");
    }
}

#[test]
fn clearing_hsts_cookies_and_everything() {
    let t = Tmp::new("clear");
    let dir = t.path().join("p");
    let srv = cache_server();
    let p = reopen(&dir, fast()).unwrap();
    let c = client_with(&srv, &p, 1 << 20);
    c.fetch(&Request::get(srv.url("/a"))).unwrap();
    let jar = p.cookie_jar();
    jar.store(&Url::parse("https://www.example.com/").unwrap(), &["a=1; Max-Age=3600".into(), "s=1".into()]);
    jar.store(&Url::parse("https://other.org/").unwrap(), &["b=1; Max-Age=3600".into()]);
    p.hsts_note(&Url::parse("https://www.example.com/").unwrap(), "max-age=100; includeSubDomains");
    p.hsts_note(&Url::parse("https://other.org/").unwrap(), "max-age=100");
    p.flush();
    let u = p.disk_usage();
    assert_eq!(u.cache_entries, 1);
    assert!(u.cookies_bytes > 0 && u.hsts_bytes > 0 && u.total_bytes() > 0);
    assert!(p.memory_usage() > 0);

    c.clear_data(ClearWhat::Cookies, Some("https://sub.example.com/page")).unwrap();
    assert_eq!(jar.len(), 1, "site clear removes the site's cookies, session ones too");
    assert!(p.is_hsts_host("www.example.com"));
    c.clear_data(ClearWhat::Hsts, Some("example.com")).unwrap();
    assert!(!p.is_hsts_host("www.example.com") && p.is_hsts_host("other.org"));
    c.clear_data(ClearWhat::Cache, None).unwrap();
    assert_eq!(p.disk_entries(), 0);
    assert!(entry_files(&dir).is_empty());
    assert_eq!(c.fetch_detailed(&Request::get(srv.url("/a"))).unwrap().cache, CacheOutcome::Network, "memory tier cleared too");
    c.clear_data(ClearWhat::All, None).unwrap();
    assert_eq!(jar.len(), 0);
    assert!(!p.is_hsts_host("other.org"));
    assert_eq!(p.disk_usage().cache_entries, 0);
    drop(c);
    drop(p);
    let p = reopen(&dir, fast()).unwrap();
    assert_eq!(p.cookie_jar().len(), 0);
    assert!(!p.is_hsts_host("other.org"));
}

#[test]
fn set_cookie_responses_are_cached_only_on_request_and_never_with_the_header() {
    let t = Tmp::new("setcookie");
    let srv = serve(|_| http(200, &[("content-type", "text/css"), ("cache-control", "max-age=3600"), ("set-cookie", "track=UNIQUETRACKER; Max-Age=3600")], &text_body(400)));
    for (allow, expect_hit) in [(false, false), (true, true)] {
        let dir = t.path().join(format!("p{allow}"));
        let url = srv.url(&format!("/{allow}"));
        {
            let p = reopen(&dir, fast()).unwrap();
            let c = Client::new(ClientConfig {
                profile: Some(p.clone()),
                cookie_jar: Some(p.cookie_jar()),
                cache_budget_bytes: 1 << 20,
                cache_set_cookie_responses: allow,
                test_address_spaces: vec![(srv.addr, AddressSpace::Public)],
                ..ClientConfig::default()
            });
            let r = c.fetch(&Request::get(&url)).unwrap();
            assert!(r.header("set-cookie").is_some(), "the caller still sees it on the live response");
            let again = c.fetch_detailed(&Request::get(&url)).unwrap();
            assert_eq!(again.cache == CacheOutcome::Hit, expect_hit);
            assert!(again.response.header("set-cookie").is_none() || !expect_hit, "never replayed from a cache");
            assert_eq!(p.cookie_jar().len(), 1, "the cookie reached the jar");
            p.flush();
        }
        let p = reopen(&dir, fast()).unwrap();
        assert_eq!(p.disk_entries(), usize::from(expect_hit));
        for f in files(&dir).into_iter().filter(|f| !f.ends_with("cookies")) {
            let data = fs::read(&f).unwrap();
            assert!(!data.windows(13).any(|w| w == b"UNIQUETRACKER"), "{f:?}");
        }
    }
}

#[test]
fn hsts_is_recorded_by_first_party_responses_only() {
    let (addr, cert, _) = tls_server(|path, _| match path {
        "/sts" => (200, vec![("Strict-Transport-Security".into(), "max-age=3600".into())], b"s".to_vec()),
        "/sts0" => (200, vec![("Strict-Transport-Security".into(), "max-age=0".into())], b"s".to_vec()),
        _ => (200, vec![], b"p".to_vec()),
    });
    let port = addr.port();
    let p = Profile::ephemeral();
    let c = Client::new(ClientConfig {
        profile: Some(p.clone()),
        test_root_certs: vec![cert],
        test_resolver: Some(Arc::new(move |h: &str, _| h.ends_with("hsts.test").then(|| vec![addr]))),
        cache_budget_bytes: 0,
        ..ClientConfig::default()
    });
    let get = |path: &str, partition: Option<&str>| {
        let mut r = Request::get(format!("https://hsts.test:{port}{path}"));
        r.cache_partition = partition.map(str::to_string);
        c.fetch(&r).unwrap();
    };
    // Embedded in another site's page (partition: that site): the header is ignored, so one
    // site cannot encode bits in HSTS state of hosts that others can then probe.
    get("/sts", Some("https://tracker.test"));
    get("/sts", Some("https://tracker.test|private"));
    assert!(!p.is_hsts_host("hsts.test"));
    // The host's own site, as top-level or embedded in itself, records it ...
    get("/sts", Some("https://www.hsts.test"));
    assert!(p.is_hsts_host("hsts.test"));
    // ... a third party cannot remove it ...
    get("/sts0", Some("https://tracker.test"));
    assert!(p.is_hsts_host("hsts.test"));
    // ... the first party can, and a caller that gives no partition counts as first-party.
    get("/sts0", None);
    assert!(!p.is_hsts_host("hsts.test"));
    get("/sts", None);
    assert!(p.is_hsts_host("hsts.test"));
}

// ------------------------------------------------------------------------ encryption hook

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn a_keyed_profile_keeps_nothing_readable_and_reopens_with_the_key_only() {
    let t = Tmp::new("keyed");
    let dir = t.path().join("p");
    let key = [42u8; 32];
    let srv = cache_server();
    {
        let p = Profile::open_with_key(&dir, fast(), key).unwrap();
        let c = client_with(&srv, &p, 1 << 20);
        c.fetch(&Request::get(srv.url("/a"))).unwrap();
        p.cookie_jar().store(&site(), &["sid=PERSISTENT; Max-Age=3600; Path=/".into()]);
        p.hsts_note(&Url::parse("https://example.com/").unwrap(), "max-age=3600");
        assert!(p.is_hsts_host("example.com"));
        p.flush();
    }
    // Nothing of the content, the cookie, or the site names is readable in any file.
    let all = files(&dir);
    assert!(all.len() >= 4, "{all:?}");
    for f in &all {
        let raw = fs::read(f).unwrap();
        assert!(!contains(&raw, b"PERSISTENT") && !contains(&raw, b"lorem ipsum") && !contains(&raw, b"127.0.0.1") && !contains(&raw, b"example.com"), "{f:?}");
    }
    check_private(&dir, 4);
    {
        let p = Profile::open_with_key(&dir, fast(), key).unwrap();
        assert_eq!(p.disk_entries(), 1);
        assert_eq!(p.cookie_jar().cookies_for(&site()).as_deref(), Some("sid=PERSISTENT"));
        let c = client_with(&srv, &p, 1 << 20);
        let hits = srv.hits();
        let f = c.fetch_detailed(&Request::get(srv.url("/a"))).unwrap();
        assert_eq!(f.cache, CacheOutcome::Hit);
        assert_eq!(f.response.body, text_body(2000));
        assert_eq!(srv.hits(), hits);
    }
    // The wrong key, and no key: the contents read as empty, nothing panics, and the profile
    // works (and is replaced) afterwards.
    for k in [Some([43u8; 32]), None] {
        let copy = t.path().join("copy");
        let _ = fs::remove_dir_all(&copy);
        copy_dir(&dir, &copy);
        let p = match k {
            Some(k) => Profile::open_with_key(&copy, fast(), k).unwrap(),
            None => reopen(&copy, fast()).unwrap(),
        };
        assert_eq!(p.disk_entries(), 0);
        assert_eq!(p.cookie_jar().len(), 0);
        let c = client_with(&srv, &p, 1 << 20);
        assert_eq!(c.fetch_detailed(&Request::get(srv.url("/a"))).unwrap().cache, CacheOutcome::Network);
    }
}

#[test]
fn keyed_files_are_authenticated_a_flipped_byte_is_a_miss_and_swapped_files_do_not_open() {
    let t = Tmp::new("keyed-tamper");
    let dir = t.path().join("p");
    let key = [9u8; 32];
    let srv = cache_server();
    {
        let p = Profile::open_with_key(&dir, fast(), key).unwrap();
        let c = client_with(&srv, &p, 1 << 20);
        c.fetch(&Request::get(srv.url("/a"))).unwrap();
        c.fetch(&Request::get(srv.url("/b"))).unwrap();
        p.cookie_jar().store(&site(), &["sid=1; Max-Age=3600; Path=/".into()]);
        p.hsts_note(&Url::parse("https://example.com/").unwrap(), "max-age=3600");
        p.flush();
    }
    // One cache entry with a flipped byte: that entry misses, the other is served.
    let entries = entry_files(&dir);
    assert_eq!(entries.len(), 2);
    let mut raw = fs::read(&entries[0]).unwrap();
    let mid = raw.len() / 2;
    raw[mid] ^= 0x40;
    fs::write(&entries[0], raw).unwrap();
    // The cookie file, sealed for its own role, put in place of the HSTS file: not accepted.
    fs::copy(dir.join("cookies"), dir.join("hsts")).unwrap();
    let p = Profile::open_with_key(&dir, fast(), key).unwrap();
    assert_eq!(p.cookie_jar().len(), 1);
    assert!(!p.is_hsts_host("example.com"), "a file sealed for another role does not open");
    let c = client_with(&srv, &p, 1 << 20);
    let mut outcomes = [srv.url("/a"), srv.url("/b")].map(|u| c.fetch_detailed(&Request::get(u)).unwrap());
    outcomes.sort_by_key(|f| format!("{:?}", f.cache));
    let hits = outcomes.iter().filter(|f| f.cache == CacheOutcome::Hit).count();
    assert_eq!(hits, 1, "the damaged entry is a miss, never wrong data: {:?}", outcomes.iter().map(|f| f.cache.clone()).collect::<Vec<_>>());
    for f in &outcomes {
        assert!(f.response.body == text_body(2000) || f.response.body == text_body(500));
    }
}

#[test]
fn a_keyed_cache_is_rebuilt_after_a_crash_from_its_sealed_entries() {
    let t = Tmp::new("keyed-crash");
    let dir = t.path().join("p");
    let key = [5u8; 32];
    let srv = cache_server();
    {
        let p = Profile::open_with_key(&dir, fast(), key).unwrap();
        let c = client_with(&srv, &p, 1 << 20);
        c.fetch(&Request::get(srv.url("/a"))).unwrap();
        c.fetch(&Request::get(srv.url("/b"))).unwrap();
        p.flush();
    }
    // The index is lost: entries are adopted again from their own heads (read and opened whole).
    fs::remove_file(dir.join("cache").join("index")).unwrap();
    let p = Profile::open_with_key(&dir, fast(), key).unwrap();
    assert_eq!(p.disk_entries(), 2);
    let c = client_with(&srv, &p, 1 << 20);
    assert_eq!(c.fetch_detailed(&Request::get(srv.url("/b"))).unwrap().cache, CacheOutcome::Hit);
}
