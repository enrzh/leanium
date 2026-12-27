//! The profile's blob store: round trips, caps and eviction, damage, encryption, clearing.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lean_net::{BlobLimits, ClearWhat, Profile, ProfileError, ProfileMode, ProfileOptions};

struct Tmp(PathBuf);

impl Tmp {
    fn new(tag: &str) -> Tmp {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!("lean-net-blobs-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&p);
        Tmp(p)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn reopen(path: &Path, key: Option<[u8; 32]>) -> Profile {
    let t0 = Instant::now();
    loop {
        let p = match key {
            Some(k) => Profile::open_with_key(path, ProfileOptions::default(), k),
            None => Profile::open(path),
        }
        .unwrap();
        if p.mode() == ProfileMode::ReadWrite || t0.elapsed() > Duration::from_secs(5) {
            return p;
        }
        drop(p);
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.path().is_dir() {
                out.extend(walk(&e.path()));
            } else {
                out.push(e.path());
            }
        }
    }
    out
}

fn blob_files(dir: &Path) -> Vec<PathBuf> {
    walk(&dir.join("blobs"))
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn noise(n: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

#[test]
fn round_trip_replace_remove_and_survive_a_restart() {
    let t = Tmp::new("rt");
    let a = noise(10_000, 1);
    {
        let p = reopen(&t.0, None);
        assert!(p.blob_get("code", "https://a.test", "k1").is_none());
        p.blob_put("code", "https://a.test", "k1", &a).unwrap();
        p.blob_put("code", "https://a.test", "k2", b"two").unwrap();
        p.blob_put("code", "", "k1", b"no site").unwrap();
        p.blob_put("other", "https://a.test", "k1", b"other ns").unwrap();
        assert_eq!(p.blob_get("code", "https://a.test", "k1").unwrap(), a);
        p.blob_put("code", "https://a.test", "k2", b"three").unwrap();
        assert_eq!(p.blob_get("code", "https://a.test", "k2").unwrap(), b"three");
        // The same key in another partition or namespace is another blob.
        assert_eq!(p.blob_get("code", "", "k1").unwrap(), b"no site");
        assert_eq!(p.blob_get("other", "https://a.test", "k1").unwrap(), b"other ns");
        assert!(p.blob_get("code", "https://b.test", "k1").is_none());
        // An empty body is a valid blob.
        p.blob_put("code", "https://a.test", "empty", b"").unwrap();
        assert_eq!(p.blob_get("code", "https://a.test", "empty").unwrap(), b"");
        let u = p.blob_usage(Some("code"));
        assert_eq!(u.blobs, 4);
        assert_eq!(p.blob_usage(None).blobs, 5);
        assert_eq!(u.allocated_bytes % 4096, 0);
        assert_eq!(p.disk_usage().blob_entries, 5);
        assert!(p.disk_usage().blob_bytes >= a.len() as u64);
    }
    let p = reopen(&t.0, None);
    assert_eq!(p.blob_get("code", "https://a.test", "k1").unwrap(), a);
    assert_eq!(p.blob_usage(None).blobs, 5, "the index is rebuilt from the files");
    assert!(p.blob_remove("code", "https://a.test", "k1"));
    assert!(!p.blob_remove("code", "https://a.test", "k1"));
    assert!(p.blob_get("code", "https://a.test", "k1").is_none());
    assert_eq!(p.blob_remove_partition("code", "https://a.test"), 2);
    assert_eq!(p.blob_usage(None).blobs, 2);
}

#[test]
fn files_are_private_atomic_and_hide_every_name() {
    let t = Tmp::new("priv");
    let p = reopen(&t.0, None);
    p.blob_put("secret-namespace", "https://secret-partition.test", "secret-key", b"payload").unwrap();
    let files = blob_files(&t.0);
    assert_eq!(files.len(), 1, "no temporary file is left: {files:?}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&files[0]).unwrap().permissions().mode() & 0o777, 0o600);
        for d in [t.0.join("blobs"), files[0].parent().unwrap().to_path_buf()] {
            assert_eq!(fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
        }
    }
    let path = files[0].to_string_lossy().into_owned();
    for name in ["secret-namespace", "secret-partition", "secret-key"] {
        assert!(!path.contains(name), "{name} is in a path");
    }
}

#[test]
fn caps_evict_the_least_recently_used_in_the_partition_and_the_namespace() {
    let t = Tmp::new("caps");
    let p = reopen(&t.0, None);
    // 4 KiB blocks: a 1000-byte blob takes one.
    p.blob_set_limits("c", BlobLimits { max_blob_bytes: 20_000, max_partition_bytes: 3 * 4096, max_namespace_bytes: 5 * 4096 });
    let small = noise(1000, 3);
    for k in ["a", "b", "c"] {
        p.blob_put("c", "https://p1.test", k, &small).unwrap();
        std::thread::sleep(Duration::from_millis(2));
    }
    // Reading "a" makes "b" the oldest of the partition.
    assert!(p.blob_get("c", "https://p1.test", "a").is_some());
    p.blob_put("c", "https://p1.test", "d", &small).unwrap();
    assert!(p.blob_get("c", "https://p1.test", "b").is_none(), "least recently used of the partition goes");
    for k in ["a", "c", "d"] {
        assert!(p.blob_get("c", "https://p1.test", k).is_some(), "{k}");
    }
    // The namespace cap (5 blocks) counts across partitions: two more blobs elsewhere leave room for 5.
    p.blob_put("c", "https://p2.test", "x", &small).unwrap();
    p.blob_put("c", "https://p2.test", "y", &small).unwrap();
    assert_eq!(p.blob_usage(Some("c")).blobs, 5);
    p.blob_put("c", "https://p2.test", "z", &small).unwrap();
    assert_eq!(p.blob_usage(Some("c")).blobs, 5, "the namespace cap holds");
    assert!(p.blob_get("c", "https://p2.test", "z").is_some(), "the blob just written stays");
    assert!(p.blob_usage(Some("c")).allocated_bytes <= 5 * 4096);
    // Another namespace has its own (default) caps.
    p.blob_put("d", "https://p1.test", "a", &small).unwrap();
    assert_eq!(p.blob_usage(Some("d")).blobs, 1);
    // Single-blob cap and names.
    assert!(matches!(p.blob_put("c", "https://p1.test", "big", &noise(20_001, 4)), Err(ProfileError::TooLarge)));
    assert!(p.blob_put("c", "https://p1.test", "ok", &noise(20_000, 4)).is_ok());
    assert!(matches!(p.blob_put("", "x", "k", b"v"), Err(ProfileError::BadName)));
    assert!(matches!(p.blob_put("c", "x", "", b"v"), Err(ProfileError::BadName)));
    assert!(matches!(p.blob_put("c", "x", &"k".repeat(5000), b"v"), Err(ProfileError::BadName)));
    assert!(p.blob_get("c", "x", &"k".repeat(5000)).is_none());
}

#[test]
fn recency_survives_a_restart_approximately() {
    let t = Tmp::new("lru");
    let small = noise(1000, 5);
    {
        let p = reopen(&t.0, None);
        for k in ["old", "mid", "new"] {
            p.blob_put("c", "https://p.test", k, &small).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let p = reopen(&t.0, None);
    p.blob_set_limits("c", BlobLimits { max_blob_bytes: 1 << 20, max_partition_bytes: 3 * 4096, max_namespace_bytes: 1 << 20 });
    p.blob_put("c", "https://p.test", "newest", &small).unwrap();
    assert!(p.blob_get("c", "https://p.test", "old").is_none());
    assert!(p.blob_get("c", "https://p.test", "mid").is_some());
}

#[test]
fn ephemeral_keeps_nothing_and_read_only_reads_but_does_not_write() {
    let e = Profile::ephemeral();
    assert!(matches!(e.blob_put("c", "p", "k", b"v"), Err(ProfileError::ReadOnly)));
    assert!(e.blob_get("c", "p", "k").is_none());
    assert_eq!(e.blob_usage(None).blobs, 0);
    assert!(!e.blob_remove("c", "p", "k"));
    assert!(!e.is_encrypted());

    let t = Tmp::new("ro");
    let w = Profile::open(&t.0).unwrap();
    assert_eq!(w.mode(), ProfileMode::ReadWrite);
    w.blob_put("c", "https://a.test", "k", b"v").unwrap();
    let r = Profile::open(&t.0).unwrap();
    assert_eq!(r.mode(), ProfileMode::ReadOnly);
    assert_eq!(r.blob_get("c", "https://a.test", "k").unwrap(), b"v");
    assert!(matches!(r.blob_put("c", "https://a.test", "k2", b"v"), Err(ProfileError::ReadOnly)));
    assert!(!r.blob_remove("c", "https://a.test", "k"));
    assert!(matches!(r.clear(ClearWhat::Cache, None), Err(ProfileError::ReadOnly)));
    assert_eq!(w.blob_get("c", "https://a.test", "k").unwrap(), b"v");
}

#[test]
fn damaged_files_are_misses_and_are_removed() {
    let t = Tmp::new("dmg");
    let p = reopen(&t.0, None);
    let body = noise(5000, 7);
    p.blob_put("c", "https://a.test", "k", &body).unwrap();
    let file = blob_files(&t.0).remove(0);
    let good = fs::read(&file).unwrap();
    // Every truncation and a bit flip at every 7th position (a few hundred bytes of head, then body).
    let mut cases: Vec<Vec<u8>> = (0..good.len()).step_by(11).map(|n| good[..n].to_vec()).collect();
    for i in (0..good.len()).step_by(7) {
        let mut bad = good.clone();
        bad[i] ^= 0x40;
        cases.push(bad);
    }
    cases.push(Vec::new());
    cases.push(b"LNB1\xff\xff\xff\xff\0\0\0\0".to_vec());
    cases.push(vec![0xff; 100]);
    for (n, bad) in cases.iter().enumerate() {
        fs::write(&file, bad).unwrap();
        // A fresh profile value has no index yet; the get must not trust the file.
        let got = p.blob_get("c", "https://a.test", "k");
        assert!(got.is_none() || got.as_deref() == Some(&body[..]), "case {n} gave wrong bytes");
        if got.is_none() {
            assert!(!file.exists(), "case {n}: a damaged file is removed");
        }
        // The next put brings it back.
        p.blob_put("c", "https://a.test", "k", &body).unwrap();
        assert_eq!(p.blob_get("c", "https://a.test", "k").unwrap(), body);
    }
    // Junk in the directory does not stop the index from building, and leftovers of crashes go.
    drop(p);
    let shard = file.parent().unwrap();
    fs::write(shard.join("garbage.b"), b"nope").unwrap();
    fs::write(shard.join("0123456789abcdef.b"), b"LNB1 not a real blob").unwrap();
    fs::write(shard.join(".tmp-1-1"), b"half").unwrap();
    fs::create_dir_all(t.0.join("blobs").join("zz")).unwrap();
    fs::write(t.0.join("blobs").join("zz").join("x.b"), b"?").unwrap();
    let p = reopen(&t.0, None);
    assert_eq!(p.blob_usage(None).blobs, 1);
    assert!(!shard.join("garbage.b").exists() && !shard.join(".tmp-1-1").exists());
}

#[test]
fn a_renamed_file_is_not_served_for_another_name() {
    let t = Tmp::new("swap");
    let p = reopen(&t.0, None);
    p.blob_put("c", "https://a.test", "one", b"first").unwrap();
    p.blob_put("c", "https://a.test", "two", b"second").unwrap();
    let mut files = blob_files(&t.0);
    files.sort();
    let (a, b) = (fs::read(&files[0]).unwrap(), fs::read(&files[1]).unwrap());
    fs::write(&files[0], &b).unwrap();
    fs::write(&files[1], &a).unwrap();
    // Whatever each name now finds, it is never the other one's bytes.
    for (k, other) in [("one", &b"second"[..]), ("two", &b"first"[..])] {
        assert_ne!(p.blob_get("c", "https://a.test", k).as_deref(), Some(other));
    }
}

#[test]
fn encrypted_profile_keeps_names_and_bytes_out_of_the_files() {
    let t = Tmp::new("enc");
    let key = [9u8; 32];
    let body = b"very-recognisable-code-cache-bytes".repeat(20);
    {
        let p = reopen(&t.0, Some(key));
        assert!(p.is_encrypted());
        p.blob_put("code-ns", "https://partition.example", "key-name-42", &body).unwrap();
        assert_eq!(p.blob_get("code-ns", "https://partition.example", "key-name-42").unwrap(), body);
    }
    for f in blob_files(&t.0) {
        let bytes = fs::read(&f).unwrap();
        for needle in [&b"very-recognisable"[..], b"code-ns", b"partition.example", b"key-name-42"] {
            assert!(!contains(&bytes, needle), "plaintext {:?} in {f:?}", String::from_utf8_lossy(needle));
        }
    }
    let p = reopen(&t.0, Some(key));
    assert_eq!(p.blob_get("code-ns", "https://partition.example", "key-name-42").unwrap(), body);
    assert_eq!(p.blob_usage(None).blobs, 1);
    drop(p);
    // A wrong key and a missing key read nothing and do not crash.
    let p = reopen(&t.0, Some([1u8; 32]));
    assert!(p.blob_get("code-ns", "https://partition.example", "key-name-42").is_none());
    drop(p);
    let p = reopen(&t.0, None);
    assert!(p.blob_get("code-ns", "https://partition.example", "key-name-42").is_none());
    assert!(!p.is_encrypted());
    // A plaintext blob is not read by a keyed profile either.
    let t2 = Tmp::new("enc2");
    {
        let p = reopen(&t2.0, None);
        p.blob_put("c", "p", "k", b"plain").unwrap();
    }
    let p = reopen(&t2.0, Some(key));
    assert!(p.blob_get("c", "p", "k").is_none());
}

#[test]
fn clear_removes_blobs_and_the_legacy_code_directory() {
    let t = Tmp::new("clear");
    let p = reopen(&t.0, None);
    let legacy = t.0.join("code").join("abc");
    fs::create_dir_all(&legacy).unwrap();
    fs::write(legacy.join("script"), b"old v8 cache").unwrap();
    p.blob_put("code", "https://www.a.test", "k", b"a").unwrap();
    p.blob_put("code", "https://b.test", "k", b"b").unwrap();
    p.blob_put("code", "", "k", b"nosite").unwrap();

    // Cookies and HSTS are not caches.
    p.clear(ClearWhat::Cookies, None).unwrap();
    p.clear(ClearWhat::Hsts, None).unwrap();
    assert_eq!(p.blob_usage(None).blobs, 3);
    assert!(legacy.exists());

    // One site: its blobs go (the partition is reduced to its registrable domain), the others stay.
    p.clear(ClearWhat::Cache, Some("https://sub.a.test/path")).unwrap();
    assert!(p.blob_get("code", "https://www.a.test", "k").is_none());
    assert_eq!(p.blob_get("code", "https://b.test", "k").unwrap(), b"b");
    assert_eq!(p.blob_get("code", "", "k").unwrap(), b"nosite");
    // The legacy directory cannot be matched to a site: a clear of one site leaves it to the shell,
    // a clear of everything removes it.
    assert!(legacy.exists());
    p.clear(ClearWhat::Cache, None).unwrap();
    assert!(!t.0.join("code").exists());
    p.blob_put("code", "https://b.test", "k", b"b").unwrap();

    fs::create_dir_all(&legacy).unwrap();
    p.clear(ClearWhat::All, None).unwrap();
    assert_eq!(p.blob_usage(None).blobs, 0);
    assert!(blob_files(&t.0).is_empty());
    assert!(!t.0.join("code").exists());
    // The store works after a clear.
    p.blob_put("code", "https://b.test", "k", b"again").unwrap();
    assert_eq!(p.blob_get("code", "https://b.test", "k").unwrap(), b"again");
    p.clear(ClearWhat::Cache, None).unwrap();
    assert!(p.blob_get("code", "https://b.test", "k").is_none());
}

#[test]
fn many_blobs_from_threads() {
    let t = Tmp::new("thr");
    let p = reopen(&t.0, None);
    p.blob_set_limits("c", BlobLimits { max_blob_bytes: 1 << 20, max_partition_bytes: 1 << 20, max_namespace_bytes: 8 * 4096 });
    std::thread::scope(|s| {
        for th in 0..4 {
            let p = p.clone();
            s.spawn(move || {
                for i in 0..60 {
                    let part = format!("https://p{}.test", i % 3);
                    p.blob_put("c", &part, &format!("k{th}-{i}"), &noise(300 + i, i as u64)).unwrap();
                    let _ = p.blob_get("c", &part, &format!("k{th}-{}", i / 2));
                }
            });
        }
    });
    let u = p.blob_usage(Some("c"));
    assert!(u.allocated_bytes <= 8 * 4096, "{u:?}");
    assert_eq!(blob_files(&t.0).len(), u.blobs, "files and index agree");
}

#[test]
fn retired_blobs_are_removed_once_on_the_writer() {
    let dir = Tmp::new("retired");
    let p = reopen(&dir.0, None);
    p.blob_put("old", "a", "one", b"one").unwrap();
    p.blob_put("new", "a", "two", b"two").unwrap();
    p.retire_blob_namespace("old");
    p.flush();
    assert_eq!(p.blob_usage(Some("old")).blobs, 0);
    assert_eq!(p.blob_usage(Some("new")).blobs, 1);
    p.blob_put("old", "b", "later", b"later").unwrap();
    p.retire_blob_namespace("old");
    p.flush();
    assert_eq!(p.blob_usage(Some("old")).blobs, 1);
}
