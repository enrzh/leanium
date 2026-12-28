use super::*;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("lean_shell-databases-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }

    fn file(&self) -> PathBuf {
        self.0.join("a.db")
    }

    fn open(&self, key: Option<&[u8; 32]>) -> FileStore {
        FileStore::open(self.file(), "name", Arc::new(Cipher::new(key).unwrap()), Gate::new(Arc::default()), 1 << 30).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

type Map = BTreeMap<Vec<u8>, Vec<u8>>;

fn all(s: &mut FileStore) -> Map {
    let mut out = Map::new();
    s.scan(&[], &[255; 9], false, false, &mut |k, v| out.insert(k.to_vec(), v.to_vec()).is_none()).unwrap();
    out
}

fn put(k: &str, v: &[u8]) -> StoreChange {
    StoreChange::Put(k.into(), v.to_vec())
}

/// Numbers that look random, the same each time.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, below: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize % below
    }
}

#[test]
fn does_what_a_map_does() {
    for key in [None, Some(&[7; 32])] {
        let dir = Dir::new(if key.is_some() { "map-sealed" } else { "map" });
        let (mut s, mut map, mut dice) = (dir.open(key), Map::new(), Dice(1));
        for round in 0..400 {
            let mut changes = Vec::new();
            for _ in 0..dice.roll(6) + 1 {
                let k = |d: &mut Dice| vec![d.roll(40) as u8, d.roll(3) as u8];
                match dice.roll(8) {
                    0 => {
                        let k = k(&mut dice);
                        map.remove(&k);
                        changes.push(StoreChange::Delete(k));
                    }
                    1 => {
                        let (a, b) = (k(&mut dice), vec![dice.roll(40) as u8]);
                        map.retain(|k, _| *k < a || *k >= b);
                        changes.push(StoreChange::DeleteRange(a, b));
                    }
                    _ => {
                        let (k, v) = (k(&mut dice), vec![round as u8; dice.roll(9000)]);
                        map.insert(k.clone(), v.clone());
                        changes.push(StoreChange::Put(k, v));
                    }
                }
            }
            s.commit(changes, round % 50 == 0).unwrap();
            if round % 40 == 0 {
                drop(s);
                s = dir.open(key);
            }
            assert_eq!(all(&mut s), map, "{round}");
        }
        for _ in 0..100 {
            let (a, b) = ([dice.roll(40) as u8], [dice.roll(40) as u8]);
            let mut found = Vec::new();
            s.scan(&a, &b, true, true, &mut |k, _| {
                found.push(k.to_vec());
                found.len() < 5
            })
            .unwrap();
            let real = map.keys().rev().filter(|k| k[..] >= a[..] && k[..] < b[..]).take(5).cloned().collect::<Vec<_>>();
            assert_eq!(found, real);
        }
        // Most of what was written is of no use any more.
        assert!(s.len > SMALL && s.len > 2 * s.live, "{} {}", s.len, s.live);
        let before = s.len;
        drop(s);
        let mut s = dir.open(key);
        assert!(s.len < before / 2 && s.len < 2 * s.live);
        assert_eq!(all(&mut s), map);
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    }
}

#[test]
fn a_commit_is_whole_or_not_there() {
    for key in [None, Some(&[7; 32])] {
        let dir = Dir::new(if key.is_some() { "torn-sealed" } else { "torn" });
        let mut s = dir.open(key);
        s.commit(vec![put("a", b"1"), put("b", &[2; 100])], false).unwrap();
        let first = all(&mut s);
        let begin = s.len as usize;
        s.commit(vec![put("a", b"3"), StoreChange::Delete("b".into()), put("c", &[4; 300]), put("d", b"5")], false).unwrap();
        let second = all(&mut s);
        drop(s);
        let bytes = fs::read(dir.file()).unwrap();
        // The process ends in the middle of the write.
        for end in begin..bytes.len() {
            fs::write(dir.file(), &bytes[..end]).unwrap();
            let mut s = dir.open(key);
            assert_eq!(all(&mut s), first, "{end}");
            s.commit(vec![put("e", &[6; 70])], false).unwrap();
            drop(s);
            assert_eq!(all(&mut dir.open(key)).len(), 3);
        }
        // The power fails: some of it never came to the disk.
        for hole in (begin..bytes.len()).step_by(7) {
            let mut torn = bytes.clone();
            torn[hole] ^= 0xff;
            fs::write(dir.file(), &torn).unwrap();
            let found = all(&mut dir.open(key));
            // What is safe is only a hint; the checksums cover it all the same.
            assert_eq!(found, first, "{hole}");
        }
        fs::write(dir.file(), &bytes).unwrap();
        assert_eq!(all(&mut dir.open(key)), second);
        // A file of nothing is an empty database, which works.
        fs::write(dir.file(), b"LEANDB01 what is this").unwrap();
        let mut s = dir.open(key);
        assert!(all(&mut s).is_empty());
        s.commit(vec![put("x", b"y")], true).unwrap();
        drop(s);
        assert_eq!(all(&mut dir.open(key)).len(), 1);
    }
}

/// The file may be closed at any time to make room for others.
#[test]
fn a_file_that_was_closed_is_opened_again() {
    let dir = Dir::new("closed");
    let mut s = dir.open(Some(&[7; 32]));
    let close = |s: &FileStore| s.file.as_ref().unwrap().close();
    for round in 0..50u8 {
        s.commit(vec![put("a", &[round; 500]), put(&round.to_string(), &[round; 100])], round % 7 == 0).unwrap();
        close(&s);
        assert_eq!(s.get(b"a").unwrap().unwrap(), [round; 500]);
        close(&s);
    }
    // Also one that has taken the place of another.
    let map = all(&mut s);
    let before = s.len;
    s.compact().unwrap();
    close(&s);
    assert!(s.len < before && all(&mut s) == map);
    close(&s);
    s.commit(vec![put("b", &[1; 100])], false).unwrap();
    drop(s);
    assert_eq!(all(&mut dir.open(Some(&[7; 32]))).len(), map.len() + 1);
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[test]
fn only_the_key_opens_it() {
    let dir = Dir::new("key");
    let key = [9; 32];
    let mut s = dir.open(Some(&key));
    s.commit(vec![put("a secret key", b"a short secret"), put("b", &b"a long secret ".repeat(20))], true).unwrap();
    drop(s);
    let bytes = fs::read(dir.file()).unwrap();
    assert!(!bytes.windows(6).any(|w| w == b"secret") && !bytes.windows(4).any(|w| w == b"name"));
    assert!(all(&mut dir.open(Some(&[8; 32]))).is_empty());
    assert!(all(&mut dir.open(None)).is_empty());
    assert_eq!(all(&mut dir.open(Some(&key))).len(), 2, "looking does no harm");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(dir.file()).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn there_is_an_end_to_it() {
    let dir = Dir::new("quota");
    let mut s = FileStore::open(dir.file(), "n", Arc::new(Cipher::Plain), Gate::new(Arc::default()), 10_000).unwrap();
    s.commit(vec![put("a", &[1; 6000])], false).unwrap();
    assert_eq!(s.commit(vec![put("b", &[1; 6000])], false), Err(StoreError::Full));
    s.commit(vec![put("b", b"1")], false).unwrap();
    assert_eq!(all(&mut s).len(), 2);
    // The user removes the data while a page still works with it.
    let gate = s.gate.clone();
    *lock(&gate.gone) = true;
    fs::remove_file(dir.file()).unwrap();
    assert!(s.commit(vec![put("c", b"1")], false).is_err());
    assert!(!dir.file().exists() && all(&mut s).len() == 2);
}

#[test]
fn partitions() {
    let dir = Dir::new("partitions");
    let write = |s: &Storage, origin: &str, site: &str, name: &str| {
        let part = part_of(s, origin, site);
        let mut files = Files { legacy: Default::default(), dir: part.0, about: part.1, cipher: s.files.as_ref().unwrap().1.clone(), gate: part.2, quota: 1 << 30 };
        files.open(name).unwrap().commit(vec![put("k", &[1; 100])], false).unwrap();
        files.names().unwrap().len()
    };
    fn part_of(s: &Storage, origin: &str, site: &str) -> (PathBuf, String, Arc<Gate>) {
        let _keep = s.databases(origin, site);
        let about = format!("{origin}\n{site}");
        let parts = lock(&s.parts);
        let p = &parts.all[&about];
        (p.dir.clone(), about, p.gate.clone())
    }
    let key = [3; 32];
    let profile = Profile::open_with_key(&dir.0, ProfileOptions::default(), key).unwrap();
    // Without the key they cannot be kept safe, so they are not kept.
    assert!(Storage::new(&profile, None).files.is_none());
    let s = Storage::new(&profile, Some(&key));
    assert_eq!(write(&s, "https://a.test", "https://a.test", "one"), 1);
    assert_eq!(write(&s, "https://a.test", "https://a.test", "two"), 2);
    assert_eq!(write(&s, "https://a.test", "https://b.test|https://a.test", "one"), 1);
    assert_eq!(write(&s, "https://w.b.test", "https://b.test", "one"), 1);
    assert_eq!(write(&s, "https://c.test:8443", "https://c.test", "one"), 1);
    let (a, again) = (s.databases("https://a.test", "https://a.test"), s.databases("https://a.test", "https://a.test"));
    assert!(Arc::ptr_eq(&a, &again));
    assert!(!Arc::ptr_eq(&a, &s.databases("https://a.test", "https://b.test|https://a.test")));
    let count = || fs::read_dir(dir.0.join("databases")).unwrap().count();
    assert_eq!(count(), 4);
    // The next session finds them.
    let s = Storage::new(&profile, Some(&key));
    let used = part_of(&s, "https://c.test:8443", "https://c.test").2.used.load(Ordering::Relaxed);
    assert!(used > 100, "{used}");
    s.clear(Some("b.test")).unwrap();
    assert_eq!(count(), 2, "its own, and those of others below it");
    s.clear(Some("https://c.test")).unwrap();
    assert_eq!(count(), 1);
    s.clear(None).unwrap();
    assert!(!dir.0.join("databases").exists());
}

#[test]
fn origins_reserve_from_one_site_budget() {
    let used = Arc::new(AtomicU64::new(0));
    let a = Gate::new(used.clone());
    let b = Gate::new(used.clone());
    a.reserve(7, 10).unwrap();
    assert_eq!(b.reserve(4, 10), Err(StoreError::Full));
    a.forget(7);
    b.reserve(10, 10).unwrap();
    assert_eq!(used.load(Ordering::Relaxed), 10);

    let dir = Dir::new("reserve");
    let mut store = dir.open(None);
    store.quota = START;
    assert_eq!(
        store.commit(vec![put("a", b"x")], false),
        Err(StoreError::Full)
    );
    assert_eq!(store.gate.used.load(Ordering::Relaxed), 0);

    store.quota = 10_000;
    store.commit(vec![put("a", b"x")], false).unwrap();
    let before = store.gate.used.load(Ordering::Relaxed);
    store.file = Some(OpenFile::for_now(File::open(dir.file()).unwrap()));
    assert!(store.write(vec![put("b", b"y")], false, false).is_err());
    assert_eq!(store.gate.used.load(Ordering::Relaxed), before);
}

#[test]
fn failed_worker_save_survives_the_last_document() {
    use lean_js::{DatabaseAsk, DatabaseDesk, DatabaseSaid, FileAsk, FileDeed};
    let dir = Dir::new("retry");
    let profile = Profile::open(&dir.0).unwrap();
    let storage = Storage::new(&profile, None);
    let site = "https://a.test";
    let db = storage.databases(site, site);
    let weak = Arc::downgrade(&db);
    let mut desk = DatabaseDesk::new(&db, Default::default(), || {});
    let ask = |deed, handle, more| DatabaseAsk::File(FileAsk {
        deed, handle, more, path: "a".into(), at: 0, count: 1,
    });
    desk.ask(ask(FileDeed::Find, 0, vec![])).unwrap();
    let DatabaseSaid::Number(id) = desk.ask(ask(FileDeed::Open, 0, vec![])).unwrap() else {
        panic!()
    };
    desk.ask(ask(FileDeed::Write, id, vec![7])).unwrap();
    let gate = lock(&storage.parts).all[&format!("{site}\n{site}")]
        .gate
        .clone();
    let before = gate.used.swap(u64::MAX, Ordering::Relaxed);
    drop(desk);
    drop(db);
    assert!(weak.upgrade().is_some());
    gate.used.store(before, Ordering::Relaxed);
    let mut next = DatabaseDesk::new(&storage.databases(site, site), Default::default(), || {});
    let DatabaseSaid::Number(id) = next.ask(ask(FileDeed::Open, 0, vec![])).unwrap() else {
        panic!()
    };
    assert_eq!(
        next.ask(ask(FileDeed::Read, id, vec![])).unwrap(),
        DatabaseSaid::Bytes(vec![7])
    );
    drop(next);
    assert!(weak.upgrade().is_none());
}

#[test]
fn legacy_files_and_indexed_db_remain_reachable() {
    for (idb, opfs) in [(true, false), (false, true), (true, true)] {
        let dir = Dir::new("legacy-files");
        let mut files = Files {
            legacy: Default::default(),
            dir: dir.0.clone(),
            about: "https://a.test\nhttps://a.test".into(),
            cipher: Arc::new(Cipher::new(Some(&[7; 32])).unwrap()),
            gate: Gate::new(Arc::default()),
            quota: 1 << 30,
        };
        files.prepare().unwrap();
        let path = files.path(LEGACY_FILES);
        let mut old = FileStore::open(
            path,
            LEGACY_FILES,
            files.cipher.clone(),
            files.gate.clone(),
            files.quota,
        )
        .unwrap();
        let mut changes = Vec::new();
        if idb {
            changes.extend([put("m", &3u64.to_be_bytes()), put("record", &[9; 100])]);
        }
        if opfs {
            changes.extend([put("n", &1u64.to_be_bytes()), put("chunk", &[7; 100])]);
        }
        old.commit(changes, true).unwrap();
        drop(old);

        let expected = if idb { vec![LEGACY_FILES] } else { vec![] };
        assert_eq!(files.names().unwrap(), expected);
        let mut public = files.open(LEGACY_FILES).unwrap();
        assert_eq!(public.get(b"record").unwrap(), idb.then(|| vec![9; 100]));
        assert_eq!(public.get(b"chunk").unwrap(), None);
        let mut private = files.files(true).unwrap().unwrap();
        assert_eq!(private.get(b"record").unwrap(), None);
        assert_eq!(private.get(b"chunk").unwrap(), opfs.then(|| vec![7; 100]));
        private.commit(vec![put("chunk", &[8; 100])], true).unwrap();
        public
            .commit(vec![put("m", &4u64.to_be_bytes())], true)
            .unwrap();
        public
            .commit(vec![StoreChange::DeleteRange(vec![], vec![255])], true)
            .unwrap();
        assert_eq!(private.get(b"chunk").unwrap(), Some(vec![8; 100]));
        assert_eq!(public.get(b"record").unwrap(), None);
        drop(public);
        drop(private);
        files.delete(LEGACY_FILES).unwrap();
        files.legacy = Default::default();
        assert!(files.names().unwrap().is_empty());
        assert_eq!(
            files.files(false).unwrap().unwrap().get(b"chunk").unwrap(),
            Some(vec![8; 100])
        );
    }
}
