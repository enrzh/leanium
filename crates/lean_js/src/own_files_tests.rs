use super::*;
use std::sync::{Arc, Mutex};

type Map = Arc<Mutex<BTreeMap<Vec<u8>, Vec<u8>>>>;

#[derive(Clone, Default)]
struct Store(Map, Arc<std::sync::atomic::AtomicUsize>);

impl DatabaseStore for Store {
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(self.0.lock().unwrap().get(key).cloned())
    }

    fn scan(&mut self, start: &[u8], end: &[u8], _: bool, _: bool, each: &mut dyn FnMut(&[u8], &[u8]) -> bool) -> Result<(), StoreError> {
        for (k, v) in self.0.lock().unwrap().range(start.to_vec()..end.to_vec()) {
            if !each(k, v) {
                break;
            }
        }
        Ok(())
    }

    fn commit(&mut self, changes: Vec<StoreChange>, _: bool) -> Result<(), StoreError> {
        let mut map = self.0.lock().unwrap();
        if map.contains_key(b"fail".as_slice()) {
            return Err(StoreError::Full);
        }
        for change in changes {
            match change {
                StoreChange::Put(k, v) => drop(map.insert(k, v)),
                StoreChange::Delete(k) => drop(map.remove(&k)),
                StoreChange::DeleteRange(a, b) => map.retain(|k, _| *k < a || *k >= b),
            }
        }
        Ok(())
    }
}

const ROOM: u64 = 100 << 20;

fn ask(deed: FileDeed) -> FileAsk {
    FileAsk { deed, handle: 0, at: 0, count: 0, path: String::new(), more: Vec::new() }
}

impl OwnFiles {
    fn make(&mut self, path: &str, is_folder: bool) {
        self.ask(FileAsk { at: is_folder.into(), count: 1, path: path.into(), ..ask(FileDeed::Find) }, ROOM, 0).unwrap();
    }

    fn opened(&mut self, path: &str, how: u64, number: u32) {
        self.ask(FileAsk { at: how, path: path.into(), ..ask(FileDeed::Open) }, ROOM, number).unwrap();
    }

    fn put(&mut self, handle: u32, at: u64, bytes: &[u8]) {
        self.ask(FileAsk { handle, at, more: bytes.to_vec(), ..ask(FileDeed::Write) }, ROOM, 0).unwrap();
    }

    fn does(&mut self, deed: FileDeed, handle: u32, at: u64) {
        self.ask(FileAsk { handle, at, ..ask(deed) }, ROOM, 0).unwrap();
    }

    fn whole(&mut self, path: &str) -> Vec<u8> {
        let more = self.file(path).unwrap().1.version().into_bytes();
        let mut all = Vec::new();
        loop {
            let load = FileAsk { more: more.clone(), at: all.len() as u64, count: u32::MAX, path: path.into(), ..ask(FileDeed::Load) };
            let Ok(FileSaid::Bytes(part)) = self.ask(load, ROOM, 0) else { panic!() };
            if part.is_empty() {
                return all;
            }
            all.extend(part);
        }
    }

    fn name_of(&mut self, what: FileAsk) -> &'static str {
        match self.ask(what, ROOM, 99) {
            Err(Fail::Named(name, _)) => name,
            Err(Fail::Full) => "full",
            Err(_) => "other",
            Ok(_) => "",
        }
    }
}

/// What all counts, from the entries themselves.
fn counted(store: &Store) -> u64 {
    let map = store.0.lock().unwrap();
    let entries = map.iter().filter(|(k, _)| k[0] == b'f');
    entries.map(|(k, v)| ENTRY + k.len() as u64 - 9 + Entry::read(v).counts()).sum()
}

#[test]
fn a_file_is_what_was_written() {
    let store = Store::default();
    let mut files = OwnFiles::read(Box::new(store.clone())).unwrap();
    files.make("a", false);
    files.opened("a", 0, 1);
    // By a simple generator, compared with a plain vector.
    let (mut truth, mut seed) = (Vec::new(), 7u64);
    for round in 0..400u64 {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        let (at, length) = ((seed >> 33) % (9 << 20), (seed >> 20) as usize % 200_000);
        if round % 7 == 3 {
            files.does(FileDeed::Cut, 1, at);
            truth.resize(at as usize, 0);
        } else {
            let bytes = vec![round as u8 | 1; length];
            files.put(1, at, &bytes);
            if !bytes.is_empty() {
                truth.resize(truth.len().max(at as usize + length), 0);
                truth[at as usize..at as usize + length].copy_from_slice(&bytes);
            }
        }
        let read = FileAsk { handle: 1, at: at / 2, count: 300_000, ..ask(FileDeed::Read) };
        let Ok(FileSaid::Bytes(got)) = files.ask(read, ROOM, 0) else { panic!() };
        let from = truth.len().min(at as usize / 2);
        assert!(got == truth[from..truth.len().min(from + 300_000)], "round {round}");
        assert!(files.handles.values().map(|h| h.chunks.len()).sum::<usize>() <= MAX_CHUNKS);
    }
    assert!(files.whole("a") == truth);
    files.does(FileDeed::Close, 1, 0);
    assert_eq!(files.total(), counted(&store));
    let mut files = OwnFiles::read(Box::new(store)).unwrap();
    assert!(files.whole("a") == truth);
}

#[test]
fn a_copy_takes_the_place_in_the_end() {
    let store = Store::default();
    let mut files = OwnFiles::read(Box::new(store.clone())).unwrap();
    files.make("a", false);
    files.opened("a", 1, 1);
    files.put(1, 0, &[1; 3 << 20]);
    assert_eq!(files.whole("a"), []);
    files.does(FileDeed::Close, 1, 0);
    assert!(files.whole("a") == [1; 3 << 20]);
    files.opened("a", 2, 2);
    files.opened("a", 1, 3);
    files.put(2, 1, &[2]);
    files.put(3, 0, &[3]);
    files.does(FileDeed::Drop, 3, 0);
    // Only one may write to the file itself.
    assert_eq!(files.name_of(FileAsk { path: "a".into(), ..ask(FileDeed::Open) }), "NoModificationAllowedError");
    files.does(FileDeed::Close, 2, 0);
    let whole = files.whole("a");
    assert_eq!((whole.len(), &whole[..3]), (3 << 20, &[1, 2, 1][..]));
    assert_eq!(files.total(), counted(&store));
    // The browser ends in the middle.
    files.opened("a", 2, 4);
    drop(files);
    assert!(store.0.lock().unwrap().keys().any(|k| k[0] == b't'));
    let files = OwnFiles::read(Box::new(store.clone())).unwrap();
    assert_eq!(files.total(), counted(&store));
    let chunks = store.0.lock().unwrap().keys().filter(|k| k[0] == b'c').count();
    assert_eq!(chunks, 48);
}

#[test]
fn folders_and_names() {
    let store = Store::default();
    let mut files = OwnFiles::read(Box::new(store.clone())).unwrap();
    let at = |deed, path: &str, at, more: &str| FileAsk { at, path: path.into(), more: more.into(), ..ask(deed) };
    files.make("d", true);
    files.make("d/e", true);
    files.make("d/e/f", false);
    for i in 0..300 {
        files.make(&format!("d/{i:03}"), false);
    }
    let Ok(FileSaid::Names(some)) = files.ask(at(FileDeed::List, "d", 0, ""), ROOM, 0) else { panic!() };
    let last = some.last().unwrap().0.clone();
    let Ok(FileSaid::Names(rest)) = files.ask(at(FileDeed::List, "d", 0, &last), ROOM, 0) else { panic!() };
    assert_eq!((some.len(), rest.len(), rest.last()), (256, 45, Some(&("e".to_owned(), 1))));
    for (what, name) in [
        (at(FileDeed::Find, "d/x", 0, ""), "NotFoundError"),
        (at(FileDeed::Find, "x/y", 0, ""), "NotFoundError"),
        (at(FileDeed::Find, "d", 0, ""), "TypeMismatchError"),
        (at(FileDeed::Find, "d/e/f/g", 0, ""), "TypeMismatchError"),
        (at(FileDeed::Find, "d/../d", 1, ""), "NotFoundError"),
        (at(FileDeed::Find, &"a/".repeat(99), 1, ""), "NotFoundError"),
        (at(FileDeed::Remove, "d", 0, ""), "InvalidModificationError"),
        (at(FileDeed::Remove, "", 1, ""), "InvalidModificationError"),
        (at(FileDeed::Move, "d", 0, "d/e/d"), "InvalidModificationError"),
        (at(FileDeed::Move, "d/000", 0, "d/e"), "InvalidModificationError"),
        (at(FileDeed::Read, "", 0, ""), "InvalidStateError"),
        (at(FileDeed::Cut, "", u64::MAX, ""), "full"),
        (at(FileDeed::Write, "", u64::MAX, "x"), "InvalidStateError"),
    ] {
        assert_eq!(files.name_of(what.clone()), name, "{what:?}");
    }
    files.opened("d/e/f", 0, 1);
    files.put(1, 0, b"text");
    assert_eq!(files.name_of(FileAsk { handle: 1, at: u64::MAX, more: vec![1], ..ask(FileDeed::Write) }), "full");
    assert_eq!(files.name_of(at(FileDeed::Remove, "d", 1, "")), "NoModificationAllowedError");
    files.does(FileDeed::Close, 1, 0);
    assert_eq!(files.name_of(at(FileDeed::Move, "d/e/f", 0, "d/000")), "");
    assert_eq!(files.name_of(at(FileDeed::Move, "d", 0, "longer")), "");
    assert_eq!(files.whole("longer/000"), b"text");
    assert_eq!(files.total(), counted(&store));
    assert_eq!(files.name_of(at(FileDeed::Remove, "longer", 1, "")), "");
    assert_eq!((files.total(), counted(&store)), (0, 0));
}

#[test]
fn there_is_an_end_to_the_room() {
    let mut files = OwnFiles::read(Box::<Store>::default()).unwrap();
    files.make("a", false);
    files.opened("a", 0, 1);
    let write = |at: u64| FileAsk { handle: 1, at, more: vec![1; 60_000], ..ask(FileDeed::Write) };
    // Also as long as nothing is saved yet.
    let fits = (0..100)
        .take_while(|i| {
            files
                .ask(write(i * 60_000), (1 << 20) - files.reserved(), 0)
                .is_ok()
        })
        .count();
    assert!((16..=17).contains(&fits), "{fits}");
}

#[test]
fn a_read_rejects_an_overwrite_and_a_replacement() {
    let mut files = OwnFiles::read(Box::<Store>::default()).unwrap();
    files.make("a", false);
    files.opened("a", 0, 1);
    files.put(1, 0, b"ab");
    let version = |files: &mut OwnFiles| {
        let stat = FileAsk {
            path: "a".into(),
            ..ask(FileDeed::Stat)
        };
        let Ok(FileSaid::Bytes(bytes)) = files.ask(stat, ROOM, 0) else {
            panic!()
        };
        bytes.rsplit(|b| *b == b' ').next().unwrap().to_vec()
    };
    let mut load = FileAsk {
        path: "a".into(),
        count: 1,
        more: version(&mut files),
        ..ask(FileDeed::Load)
    };
    assert_eq!(
        files.ask(load.clone(), ROOM, 0).unwrap(),
        FileSaid::Bytes(vec![b'a'])
    );
    files.put(1, 1, b"x");
    load.at = 1;
    assert_eq!(files.name_of(load.clone()), "NotReadableError");
    load.more = version(&mut files);
    files.does(FileDeed::Close, 1, 0);
    files.opened("a", 1, 2);
    files.does(FileDeed::Close, 2, 0);
    assert_eq!(files.name_of(load), "NotReadableError");
}

#[test]
fn sparse_writes_reserve_chunks_and_failed_saves_can_be_retried() {
    let store = Store::default();
    let mut files = OwnFiles::read(Box::new(store.clone())).unwrap();
    files.make("a", false);
    files.opened("a", 0, 1);
    let write = FileAsk {
        handle: 1,
        at: CHUNK - 1,
        more: vec![7],
        ..ask(FileDeed::Write)
    };
    assert!(matches!(files.ask(write.clone(), 1024, 0), Err(Fail::Full)));
    assert_eq!(files.total(), ENTRY + 1);
    files.ask(write.clone(), CHUNK, 0).unwrap();
    files.ask(write, 0, 0).unwrap();
    assert_eq!(files.total(), ENTRY + 1 + CHUNK);
    store.0.lock().unwrap().insert(b"fail".to_vec(), vec![]);
    let close = FileAsk {
        handle: 1,
        ..ask(FileDeed::Close)
    };
    assert!(matches!(files.ask(close, 0, 0), Err(Fail::Full)));
    assert_eq!(files.read_at(1, CHUNK - 1, 1).unwrap(), [7]);
    files.drop_handle(1);
    assert!(files.handles.contains_key(&1));
    store.0.lock().unwrap().remove(b"fail".as_slice());
    files
        .ask(
            FileAsk {
                path: "a".into(),
                ..ask(FileDeed::Stat)
            },
            0,
            0,
        )
        .unwrap();
    assert!(files.handles.is_empty());
    assert_eq!(files.whole("a").last(), Some(&7));
}

#[test]
fn failed_cut_restores_partial_and_dirty_chunks() {
    let store = Store::default();
    let mut files = OwnFiles::read(Box::new(store.clone())).unwrap();
    files.make("a", false);
    files.opened("a", 0, 1);
    files.put(1, 0, b"abc");
    files.put(1, CHUNK, b"x");
    files.does(FileDeed::Flush, 1, 0);
    files.put(1, CHUNK, b"y");
    let total = files.total();
    store.0.lock().unwrap().insert(b"fail".to_vec(), vec![]);
    assert!(matches!(files.cut(1, 1), Err(Fail::Full)));
    assert_eq!(files.total(), total);
    assert_eq!(files.read_at(1, 0, 3).unwrap(), b"abc");
    assert_eq!(files.read_at(1, CHUNK, 1).unwrap(), b"y");
    store.0.lock().unwrap().remove(b"fail".as_slice());
    files.does(FileDeed::Cut, 1, 1);
    files.does(FileDeed::Cut, 1, CHUNK + 1);
    files.does(FileDeed::Close, 1, 0);
    let bytes = files.whole("a");
    assert_eq!(bytes.len(), CHUNK as usize + 1);
    assert!(bytes[1..].iter().all(|b| *b == 0));
}

#[test]
fn overwriting_an_uncached_chunk_reads_it_once() {
    use std::sync::atomic::Ordering::Relaxed;
    let store = Store::default();
    let mut files = OwnFiles::read(Box::new(store.clone())).unwrap();
    files.make("a", false);
    files.opened("a", 0, 1);
    files.put(1, 0, b"abc");
    files.does(FileDeed::Close, 1, 0);
    files.opened("a", 0, 2);
    store.1.store(0, Relaxed);
    files.put(2, 1, b"x");
    assert_eq!(store.1.load(Relaxed), 1);
    assert_eq!(files.read_at(2, 0, 3).unwrap(), b"axc");
}
