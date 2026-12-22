//! The cache index journal and the bounded flush.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::{http, serve, TestServer};
use lean_net::{CacheOutcome, Client, ClientConfig, Profile, ProfileMode, ProfileOptions, Request};

struct Tmp(PathBuf);

impl Tmp {
    fn new(tag: &str) -> Tmp {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!("lean-net-journal-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&p);
        Tmp(p)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn opts() -> ProfileOptions {
    ProfileOptions { cache_private_networks: true, debounce: Duration::from_secs(3600), ..ProfileOptions::default() }
}

fn open(dir: &Path, key: Option<[u8; 32]>) -> Profile {
    let t0 = Instant::now();
    loop {
        let p = match key {
            Some(k) => Profile::open_with_key(dir, opts(), k).unwrap(),
            None => Profile::open_with(dir, opts()).unwrap(),
        };
        if p.mode() == ProfileMode::ReadWrite || t0.elapsed() > Duration::from_secs(5) {
            return p;
        }
        drop(p);
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn server() -> TestServer {
    serve(|r| http(200, &[("Cache-Control", "max-age=3600"), ("Content-Type", "text/plain")], format!("body of {}", r.path).as_bytes()))
}

fn client(p: &Profile) -> Client {
    Client::new(ClientConfig { profile: Some(p.clone()), cache_budget_bytes: 0, ..ClientConfig::default() })
}

fn get(c: &Client, srv: &TestServer, range: std::ops::Range<usize>) {
    for i in range {
        let mut r = Request::get(srv.url(&format!("/secret-path-{i}")));
        r.cache_partition = Some("https://top.test".into());
        c.fetch(&r).unwrap();
    }
}

fn entry_files(dir: &Path) -> usize {
    fn walk(d: &Path, n: &mut usize) {
        for e in fs::read_dir(d).into_iter().flatten().flatten() {
            if e.path().is_dir() {
                walk(&e.path(), n);
            } else if e.path().extension().is_some_and(|x| x == "e") {
                *n += 1;
            }
        }
    }
    let mut n = 0;
    walk(&dir.join("cache"), &mut n);
    n
}

fn hits(c: &Client, srv: &TestServer, range: std::ops::Range<usize>) -> usize {
    range
        .filter(|i| {
            let mut r = Request::get(srv.url(&format!("/secret-path-{i}")));
            r.cache_partition = Some("https://top.test".into());
            c.fetch_detailed(&r).unwrap().cache == CacheOutcome::Hit
        })
        .count()
}

#[test]
fn a_flush_appends_to_the_journal_and_leaves_the_snapshot_alone() {
    let t = Tmp::new("append");
    let srv = server();
    let p = open(&t.0, None);
    let c = client(&p);
    get(&c, &srv, 0..50);
    p.flush();
    let index = t.0.join("cache/index");
    let journal = t.0.join("cache/journal");
    assert!(index.exists() && journal.exists());
    assert!(!t.0.join("cache/dirty").exists(), "a flush leaves no open marker");
    let (snap, j1) = (fs::read(&index).unwrap(), fs::metadata(&journal).unwrap().len());
    get(&c, &srv, 50..80);
    p.flush();
    let j2 = fs::metadata(&journal).unwrap().len();
    assert!(j2 > j1, "the journal grew: {j1} -> {j2}");
    assert!(j2 - j1 < 30 * 120, "about 100 bytes per entry, not a snapshot: {}", j2 - j1);
    assert_eq!(fs::read(&index).unwrap(), snap, "the snapshot was not rewritten");
    // Nothing changed: nothing is written.
    p.flush();
    assert_eq!(fs::metadata(&journal).unwrap().len(), j2);
    // The next process finds all 80 without scanning (no marker) and without a snapshot rewrite.
    drop((c, p));
    let p = open(&t.0, None);
    assert_eq!(p.disk_entries(), 80);
    assert_eq!(hits(&client(&p), &srv, 0..80), 80);
    assert_eq!(entry_files(&t.0), 80);
}

#[test]
fn removals_and_evictions_are_journaled_too() {
    let t = Tmp::new("remove");
    let srv = server();
    let small = ProfileOptions { cache_budget_bytes: 40 * 4096, ..opts() };
    {
        let p = Profile::open_with(&t.0, small.clone()).unwrap();
        let c = client(&p);
        get(&c, &srv, 0..30);
        p.flush();
        get(&c, &srv, 30..90); // evicts the oldest
        p.flush();
        assert!(p.disk_entries() <= 40);
        c.clear_data(lean_net::ClearWhat::Cache, Some("https://top.test")).unwrap();
        get(&c, &srv, 100..110);
        p.flush();
        assert_eq!(p.disk_entries(), 10);
    }
    let p = Profile::open_with(&t.0, small).unwrap();
    assert_eq!(p.disk_entries(), 10);
    assert_eq!(entry_files(&t.0), 10);
    assert_eq!(hits(&client(&p), &srv, 100..110), 10);
}

#[test]
fn a_torn_or_flipped_journal_costs_at_most_a_rescan() {
    let t = Tmp::new("torn");
    let srv = server();
    {
        let p = open(&t.0, None);
        let c = client(&p);
        get(&c, &srv, 0..20);
        p.flush();
        get(&c, &srv, 20..40);
        p.flush();
        get(&c, &srv, 40..60);
        p.flush();
    }
    let journal = t.0.join("cache/journal");
    let good = fs::read(&journal).unwrap();
    let snapshot_at_start = fs::read(t.0.join("cache/index")).unwrap();
    let mut cases: Vec<Vec<u8>> = Vec::new();
    for cut in (0..good.len()).step_by(13) {
        cases.push(good[..cut].to_vec());
    }
    for i in (0..good.len()).step_by(9) {
        let mut bad = good.clone();
        bad[i] ^= 0x10;
        cases.push(bad);
    }
    cases.push([&good[..], &[1, 2, 3]].concat()); // junk after the last record
    cases.push(vec![0xff; 500]);
    cases.push(Vec::new());
    for (n, bad) in cases.iter().enumerate() {
        fs::write(&journal, bad).unwrap();
        fs::write(t.0.join("cache/index"), &snapshot_at_start).unwrap();
        {
            let p = open(&t.0, None);
            // Whatever the journal said, the index agrees with the files in the end.
            assert_eq!(p.disk_entries(), entry_files(&t.0), "case {n}");
            assert_eq!(p.disk_entries(), 60, "case {n}: no entry is lost, the files are adopted");
        }
    }
    // A journal of another snapshot is ignored (here: junk header with a valid-looking length).
    fs::write(&journal, [&good[..4], &[0u8; 40]].concat()).unwrap();
    assert_eq!(open(&t.0, None).disk_entries(), 60);
}

#[test]
fn a_crash_after_a_journaled_flush_needs_no_rescan_and_one_before_it_is_repaired() {
    let t = Tmp::new("crash");
    let srv = server();
    let p = open(&t.0, None);
    let c = client(&p);
    get(&c, &srv, 0..10);
    p.flush();
    get(&c, &srv, 10..25);
    p.flush();
    // Copy the directory while the process is "alive" (no shutdown flush): a crash image.
    let image = Tmp::new("crash-image");
    copy_dir(&t.0, &image.0);
    assert!(!image.0.join("cache/dirty").exists());
    let q = open(&image.0, None);
    assert_eq!(q.disk_entries(), 25);
    drop(q);
    // More entries written after the last flush: the marker is there, the files are adopted.
    get(&c, &srv, 25..35);
    p.flush_within(Duration::from_secs(5));
    get(&c, &srv, 35..45);
    // The writer may or may not have stored them yet; wait for the files.
    let t0 = Instant::now();
    while entry_files(&t.0) < 45 && t0.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let image2 = Tmp::new("crash-image2");
    copy_dir(&t.0, &image2.0);
    let q = open(&image2.0, None);
    assert_eq!(q.disk_entries(), entry_files(&image2.0));
    assert!(q.disk_entries() >= 35);
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap().flatten() {
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if src.is_dir() {
            copy_dir(&src, &dst);
        } else if e.file_name() != "lock" {
            let _ = fs::copy(&src, &dst);
        }
    }
}

#[test]
fn an_encrypted_journal_hides_urls_and_does_not_open_with_the_wrong_key() {
    let t = Tmp::new("enc");
    let srv = server();
    let key = [3u8; 32];
    {
        let p = open(&t.0, Some(key));
        let c = client(&p);
        get(&c, &srv, 0..10);
        p.flush();
        get(&c, &srv, 10..20);
        p.flush();
    }
    let j = fs::read(t.0.join("cache/journal")).unwrap();
    assert!(j.len() > 28 + 20);
    for needle in [&b"top.test"[..], b"127.0.0.1", b"localhost"] {
        assert!(!j.windows(needle.len()).any(|w| w == needle), "{:?} in the journal", String::from_utf8_lossy(needle));
    }
    {
        let p = open(&t.0, Some(key));
        assert_eq!(p.disk_entries(), 20);
    }
    // A wrong key reads nothing and does not crash; the files are not served.
    let p = open(&t.0, Some([4u8; 32]));
    assert_eq!(hits(&client(&p), &srv, 0..20), 0);
}

#[test]
fn bounded_flush_returns_in_time_and_every_queued_store_is_written_or_counted() {
    let t = Tmp::new("bounded");
    let srv = server();
    let p = open(&t.0, None);
    let c = client(&p);
    get(&c, &srv, 0..300);
    let started = Instant::now();
    let all = p.flush_within(Duration::ZERO);
    let took = started.elapsed();
    assert!(took < Duration::from_secs(2), "{took:?}");
    p.flush();
    let s = p.stats();
    assert_eq!(s.disk_stores + s.dropped_writes + s.disk_rejected, 300, "{s:?} (flush_within said {all})");
    assert_eq!(p.disk_entries() as u64, s.disk_stores);
    // The flush that was cut short leaves a valid profile.
    drop((c, p));
    let p = open(&t.0, None);
    assert_eq!(p.disk_entries(), entry_files(&t.0));
    // With time to spare nothing is dropped.
    let c = client(&p);
    get(&c, &srv, 300..320);
    assert!(p.flush_within(Duration::from_secs(10)));
    assert_eq!(p.stats().dropped_writes, 0);
    p.flush_durable();
}
