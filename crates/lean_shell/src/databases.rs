//! IndexedDB in the profile.
//!
//! `lean_js` does the transactions, on an ordered store of bytes that the host
//! gives it ([`Databases`]). All documents and tabs of an origin below the same
//! top-level site get the same one from here ([`of`]), others another. In a
//! private window, or if another process holds the profile, they are in memory
//! and last as long as the profile is open.
//!
//! The blobs of the profile do not fit: they are a cache, which forgets what
//! was not used for long and goes with the HTTP cache. So each database is a
//! file of its own that only grows, below `databases/` and the partition:
//!
//! ```text
//! "LEANDB01", number of the file (16 random bytes)
//! batch: "BTCH", bytes that are surely on the disk (8), length of the data (8)
//!        and of the changes (4), the changes, the data: values over 64 bytes
//! batch: …
//! ```
//!
//! A commit appends one batch, in one write. A process that ends in the middle
//! leaves a batch that is too short. After a power failure, a batch may have
//! holes, so those that were not surely on the disk are read as a whole when
//! the file is opened. What does not fit its checksum is cut off, and all after
//! it. When most of a file is of no use any more, what is left is written to a
//! new one, which takes its place.
//!
//! The keys are in memory while a database is open, with short values and the
//! places of the others: about 100 bytes each.
//!
//! In an encrypted profile, the changes and each value are sealed with
//! ChaCha20-Poly1305 and bound to their place in the file; names are only in
//! there, and those of files are keyed hashes. If the key is not known here
//! ([`open_profile`]), databases stay in memory.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Bound::{Excluded, Included};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use lean_js::{DatabaseBackend, DatabaseStore, Databases, StoreChange, StoreError};
use lean_net::{registrable_domain, ClearWhat, Profile, ProfileError, ProfileMode, ProfileOptions};
use ring::rand::{SecureRandom, SystemRandom};
use ring::{aead, digest, hmac};

use crate::open_files::OpenFile;
use crate::web_storage::Area;

/// Bytes on the disk for all databases below one top-level site.
const SITE_QUOTA: u64 = 2 << 30;
const MAGIC: &[u8; 8] = b"LEANDB01";
const START: u64 = 24;
const BATCH: &[u8; 4] = b"BTCH";
const HEAD: usize = 24;
/// Values up to this size are kept in memory.
const SHORT: usize = 64;
/// Files below this size are left as they are.
const SMALL: u64 = 1 << 20;
/// Most databases of a partition.
const MAX_DATABASES: usize = 5000;
/// What an entry costs on top of its bytes, at most.
const ENTRY: u64 = 48;

/// The file with the `localStorage` of a partition. Databases end in `.db`.
const ITEMS: &str = "items.local";
/// The file with its service workers.
const WORKERS: &str = "workers.local";
/// Private files used to share a path with a legal IndexedDB name.
const LEGACY_FILES: &str = "\u{1}files";
const OPFS: &str = "files.local";

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn failed(e: io::Error) -> StoreError {
    match e.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => StoreError::Full,
        _ => StoreError::Failed(e.to_string()),
    }
}

fn damaged() -> StoreError {
    StoreError::Failed("the database is damaged".into())
}

/// How bytes are protected on the disk.
enum Cipher {
    /// By a checksum.
    Plain,
    Key(Box<aead::LessSafeKey>, hmac::Key),
}

impl Cipher {
    fn new(key: Option<&[u8; 32]>) -> Option<Cipher> {
        let Some(key) = key else { return Some(Cipher::Plain) };
        // Not the key of the profile's own files.
        let derive = |what: &[u8]| hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), what);
        let own = aead::UnboundKey::new(&aead::CHACHA20_POLY1305, derive(b"leanium databases").as_ref()).ok()?;
        let names = hmac::Key::new(hmac::HMAC_SHA256, derive(b"leanium database names").as_ref());
        Some(Cipher::Key(Box::new(aead::LessSafeKey::new(own)), names))
    }

    /// Bytes that something gets longer.
    fn extra(&self) -> usize {
        match self {
            Cipher::Plain => 8,
            Cipher::Key(..) => 12 + 16,
        }
    }

    /// Appends `plain` to `out`, bound to `place`.
    fn seal(&self, place: &[u8], plain: &[u8], out: &mut Vec<u8>) -> Result<(), StoreError> {
        match self {
            Cipher::Plain => {
                out.extend_from_slice(plain);
                out.extend_from_slice(&checksum(place, plain));
            }
            Cipher::Key(key, _) => {
                let nonce: [u8; 12] = random()?;
                out.extend_from_slice(&nonce);
                let start = out.len();
                out.extend_from_slice(plain);
                let nonce = aead::Nonce::assume_unique_for_key(nonce);
                let sealed = key.seal_in_place_separate_tag(nonce, aead::Aad::from(place), &mut out[start..]);
                let tag = sealed.map_err(|_| StoreError::Failed("cannot encrypt".into()))?;
                out.extend_from_slice(tag.as_ref());
            }
        }
        Ok(())
    }

    fn open(&self, place: &[u8], mut bytes: Vec<u8>) -> Option<Vec<u8>> {
        let len = bytes.len().checked_sub(self.extra())?;
        match self {
            Cipher::Plain => {
                let good = checksum(place, &bytes[..len]) == bytes[len..];
                bytes.truncate(len);
                good.then_some(bytes)
            }
            Cipher::Key(key, _) => {
                let nonce = aead::Nonce::try_assume_unique_for_key(&bytes[..12]).ok()?;
                key.open_in_place(nonce, aead::Aad::from(place), &mut bytes[12..]).ok()?;
                bytes.drain(..12);
                bytes.truncate(len);
                Some(bytes)
            }
        }
    }

    /// The name of a file or directory.
    fn name(&self, of: &str) -> String {
        let hash = match self {
            Cipher::Plain => digest::digest(&digest::SHA256, of.as_bytes()).as_ref().to_vec(),
            Cipher::Key(_, names) => hmac::sign(names, of.as_bytes()).as_ref().to_vec(),
        };
        hash.iter().take(16).map(|b| format!("{b:02x}")).collect()
    }
}

fn checksum(place: &[u8], bytes: &[u8]) -> [u8; 8] {
    let mut hash = digest::Context::new(&digest::SHA256);
    hash.update(place);
    hash.update(bytes);
    let mut out = [0; 8];
    out.copy_from_slice(&hash.finish().as_ref()[..8]);
    out
}

fn random<const N: usize>() -> Result<[u8; N], StoreError> {
    let mut out = [0; N];
    SystemRandom::new().fill(&mut out).map_err(|_| StoreError::Failed("no random numbers".into()))?;
    Ok(out)
}

/// The value of a key.
enum Value {
    Short(Box<[u8]>),
    /// Where it is in the file, with what protects it, and its own length.
    At(u64, u32),
}

impl Value {
    fn len(&self) -> u64 {
        match self {
            Value::Short(v) => v.len() as u64,
            Value::At(_, len) => u64::from(*len),
        }
    }
}

/// One change as it is in a file.
enum Change {
    /// The name of the database. The first of a file.
    Name(String),
    Put(Vec<u8>, Value),
    Delete(Vec<u8>),
    DeleteRange(Vec<u8>, Vec<u8>),
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
}

/// Reads what [`put_bytes`] and others have written.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (now, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(now)
    }

    fn number(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn long(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = self.number()?;
        self.take(n as usize)
    }

    /// The next change. `data` is where the values of the batch begin.
    fn change(&mut self, data: u64) -> Option<Change> {
        Some(match self.take(1)?[0] {
            0 => Change::Name(String::from_utf8(self.bytes()?.to_vec()).ok()?),
            1 => {
                let key = self.bytes()?.to_vec();
                Change::Put(key, Value::Short(self.bytes()?.into()))
            }
            2 => {
                let key = self.bytes()?.to_vec();
                Change::Put(key, Value::At(data.checked_add(self.long()?)?, self.number()?))
            }
            3 => Change::Delete(self.bytes()?.to_vec()),
            4 => Change::DeleteRange(self.bytes()?.to_vec(), self.bytes()?.to_vec()),
            _ => return None,
        })
    }
}

/// What the databases of a partition share.
struct Gate {
    /// The user has removed the data: nothing is written any more.
    gone: Mutex<bool>,
    /// Bytes on the disk below the top-level site, of all partitions.
    used: Arc<AtomicU64>,
}

impl Gate {
    fn new(used: Arc<AtomicU64>) -> Arc<Gate> {
        Arc::new(Gate { gone: Mutex::new(false), used })
    }

    fn reserve(&self, bytes: u64, quota: u64) -> Result<(), StoreError> {
        self.used
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(bytes).filter(|n| *n <= quota)
            })
            .map(|_| ())
            .map_err(|_| StoreError::Full)
    }

    /// Something is not on the disk any more.
    fn forget(&self, bytes: u64) {
        let _ = self.used.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| Some(n.saturating_sub(bytes)));
    }
}

/// A database in a file. There is none before something is written.
struct FileStore {
    path: PathBuf,
    name: String,
    cipher: Arc<Cipher>,
    gate: Arc<Gate>,
    quota: u64,
    file: Option<Arc<OpenFile>>,
    /// The number of the file.
    id: [u8; 16],
    len: u64,
    synced: u64,
    keys: BTreeMap<Vec<u8>, Value>,
    /// Bytes of the entries.
    live: u64,
}

impl FileStore {
    fn new(path: PathBuf, name: &str, cipher: Arc<Cipher>, gate: Arc<Gate>, quota: u64) -> FileStore {
        FileStore {
            path,
            name: name.to_owned(),
            cipher,
            gate,
            quota,
            file: None,
            id: [0; 16],
            len: 0,
            synced: 0,
            keys: BTreeMap::new(),
            live: 0,
        }
    }

    fn open(path: PathBuf, name: &str, cipher: Arc<Cipher>, gate: Arc<Gate>, quota: u64) -> Result<FileStore, StoreError> {
        let mut s = FileStore::new(path, name, cipher, gate, quota);
        match OpenOptions::new().read(true).write(true).open(&s.path) {
            Ok(file) => s.read(file)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(failed(e)),
        }
        if s.len > SMALL && s.len > 2 * s.live {
            // As good as before if that fails.
            let _ = s.compact();
        }
        Ok(s)
    }

    /// Reads the batches of a file, as far as they are whole.
    fn read(&mut self, file: File) -> Result<(), StoreError> {
        let end = file.metadata().map_err(failed)?.len();
        self.file = Some(OpenFile::new(&self.path, file));
        let mut head = [0; START as usize];
        if end < START || self.read_at(0, &mut head).is_err() || &head[..8] != MAGIC {
            return self.begin_again(end);
        }
        self.id.copy_from_slice(&head[8..]);
        self.len = START;
        // Batches that a later one does not call safe are read as a whole.
        let mut doubtful = Vec::new();
        while let Some((next, synced, changes)) = self.batch(self.len, end)? {
            doubtful.push((self.len, changes.iter().filter_map(place_of).collect::<Vec<_>>()));
            doubtful.retain(|(start, _)| *start >= synced);
            if self.len == START && !matches!(changes.first(), Some(Change::Name(n)) if *n == self.name) {
                return self.begin_again(end);
            }
            self.synced = synced;
            self.len = next;
            changes.into_iter().for_each(|c| self.apply(c));
        }
        if self.len == START {
            return self.begin_again(end);
        }
        let mut bad = None;
        for (start, places) in &doubtful {
            for &(at, len) in places {
                if self.value(at, len).is_err() {
                    bad.get_or_insert(*start);
                }
            }
        }
        if let Some(bad) = bad {
            // Once more, up to there.
            self.keys.clear();
            self.live = 0;
            self.len = START;
            while self.len < bad {
                let Some((next, _, changes)) = self.batch(self.len, bad)? else { break };
                self.len = next;
                changes.into_iter().for_each(|c| self.apply(c));
            }
        }
        if self.len < end {
            self.cut(end)?;
        }
        Ok(())
    }

    /// Removes what is in the file after its good part, which was `end` long.
    fn cut(&mut self, end: u64) -> Result<(), StoreError> {
        if let Some(file) = &self.file {
            file.with(|f| f.set_len(self.len)).map_err(failed)?;
        }
        self.gate.forget(end - self.len);
        self.synced = self.synced.min(self.len);
        Ok(())
    }

    /// Takes a file that says nothing for an empty one. The first change
    /// replaces it.
    fn begin_again(&mut self, end: u64) -> Result<(), StoreError> {
        self.gate.forget(end);
        self.file = None;
        Ok(())
    }

    /// The batch at `at`: where the next one is, what is safe, and its changes.
    /// `None` if there is none that is whole.
    #[allow(clippy::type_complexity)]
    fn batch(&mut self, at: u64, end: u64) -> Result<Option<(u64, u64, Vec<Change>)>, StoreError> {
        let mut head = [0; HEAD];
        if end.saturating_sub(at) < HEAD as u64 {
            return Ok(None);
        }
        self.read_at(at, &mut head).map_err(failed)?;
        let mut r = Reader(&head);
        let (Some(magic), Some(synced), Some(data), Some(changes)) = (r.take(4), r.long(), r.long(), r.number()) else {
            return Ok(None);
        };
        let start = at + HEAD as u64;
        let next = start.checked_add(u64::from(changes)).and_then(|n| n.checked_add(data));
        let Some(next) = next.filter(|n| *n <= end && magic == BATCH) else { return Ok(None) };
        let mut bytes = vec![0; changes as usize];
        self.read_at(start, &mut bytes).map_err(failed)?;
        let Some(bytes) = self.cipher.open(&place(&self.id, at, &head), bytes) else { return Ok(None) };
        let mut r = Reader(&bytes);
        let mut all = Vec::new();
        while !r.0.is_empty() {
            let Some(change) = r.change(next - data) else { return Ok(None) };
            all.push(change);
        }
        Ok(Some((next, synced, all)))
    }

    fn apply(&mut self, change: Change) {
        let cost = |k: &[u8], v: &Value| k.len() as u64 + v.len() + ENTRY;
        match change {
            Change::Name(_) => {}
            Change::Put(k, v) => {
                self.live += cost(&k, &v);
                let key_len = k.len() as u64;
                if let Some(old) = self.keys.insert(k, v) {
                    self.live -= key_len + old.len() + ENTRY;
                }
            }
            Change::Delete(k) => {
                if let Some(old) = self.keys.remove(&k) {
                    self.live -= cost(&k, &old);
                }
            }
            Change::DeleteRange(start, end) => {
                if start >= end {
                    return;
                }
                let mut rest = self.keys.split_off(&start);
                let mut after = rest.split_off(&end);
                self.live -= rest.iter().map(|(k, v)| cost(k, v)).sum::<u64>();
                self.keys.append(&mut after);
            }
        }
    }

    fn read_at(&mut self, at: u64, into: &mut [u8]) -> io::Result<()> {
        let file = self.file.as_ref().ok_or(io::ErrorKind::NotFound)?;
        file.with(|f| {
            f.seek(SeekFrom::Start(at))?;
            f.read_exact(into)
        })
    }

    fn value(&mut self, at: u64, len: u32) -> Result<Vec<u8>, StoreError> {
        let mut bytes = vec![0; len as usize + self.cipher.extra()];
        self.read_at(at, &mut bytes).map_err(failed)?;
        self.cipher.open(&place(&self.id, at, &[]), bytes).ok_or_else(damaged)
    }

    /// The bytes of a batch that comes to `at`, and its changes with their
    /// places.
    fn encode(&self, changes: Vec<StoreChange>, at: u64, first: bool) -> Result<(Vec<u8>, Vec<Change>), StoreError> {
        let (mut text, mut data, mut kept) = (Vec::new(), Vec::new(), Vec::new());
        let extra = self.cipher.extra();
        let mut data_len = 0;
        if first {
            text.push(0);
            put_bytes(&mut text, self.name.as_bytes());
        }
        for change in changes {
            match change {
                StoreChange::Put(k, v) if v.len() <= SHORT => {
                    text.push(1);
                    put_bytes(&mut text, &k);
                    put_bytes(&mut text, &v);
                    kept.push(Change::Put(k, Value::Short(v.into())));
                }
                StoreChange::Put(k, v) => {
                    text.push(2);
                    put_bytes(&mut text, &k);
                    let len = u32::try_from(v.len()).map_err(|_| StoreError::Full)?;
                    let start = data_len as u64;
                    data_len += v.len() + extra;
                    text.extend_from_slice(&start.to_le_bytes());
                    text.extend_from_slice(&len.to_le_bytes());
                    kept.push(Change::Put(k, Value::At(start, len)));
                    data.push(v);
                }
                StoreChange::Delete(k) => {
                    text.push(3);
                    put_bytes(&mut text, &k);
                    kept.push(Change::Delete(k));
                }
                StoreChange::DeleteRange(a, b) => {
                    text.push(4);
                    put_bytes(&mut text, &a);
                    put_bytes(&mut text, &b);
                    kept.push(Change::DeleteRange(a, b));
                }
            }
        }
        let text_len = u32::try_from(text.len() + extra).map_err(|_| StoreError::Full)?;
        let mut out = Vec::with_capacity(HEAD + text_len as usize + data_len);
        out.extend_from_slice(BATCH);
        out.extend_from_slice(&self.synced.to_le_bytes());
        out.extend_from_slice(&(data_len as u64).to_le_bytes());
        out.extend_from_slice(&text_len.to_le_bytes());
        let head = place(&self.id, at, &out);
        self.cipher.seal(&head, &text, &mut out)?;
        let begin = at + out.len() as u64;
        for d in data {
            let here = at + out.len() as u64;
            self.cipher.seal(&place(&self.id, here, &[]), &d, &mut out)?;
        }
        for change in &mut kept {
            if let Change::Put(_, Value::At(at, _)) = change {
                *at += begin;
            }
        }
        Ok((out, kept))
    }

    /// Makes the file.
    fn create(&mut self, path: &Path) -> Result<File, StoreError> {
        self.id = random()?;
        let mut file = private(path).map_err(failed)?;
        file.write_all(&[&MAGIC[..], &self.id].concat()).map_err(failed)?;
        self.len = START;
        self.synced = 0;
        Ok(file)
    }

    fn append(&mut self, changes: Vec<StoreChange>, durable: bool) -> Result<(), StoreError> {
        let gate = self.gate.clone();
        let gone = lock(&gate.gone);
        if *gone {
            return Err(StoreError::Failed("the user has removed the data of the site".into()));
        }
        let new = self.file.is_none();
        if new {
            let path = self.path.clone();
            gate.reserve(START, self.quota)?;
            let file = self.create(&path).inspect_err(|_| gate.forget(START))?;
            self.file = Some(OpenFile::new(&path, file));
        }
        let written = self.write(changes, durable, new);
        if written.is_err() {
            // Whatever is there of it goes again, or would be cut off later.
            let len = self.len;
            let cut = self.file.as_ref().is_none_or(|f| f.with(|f| f.set_len(len)).is_ok());
            if new || !cut {
                self.file = None;
            }
            if new {
                let _ = fs::remove_file(&self.path);
                gate.forget(START);
            }
        }
        written
    }

    fn write(&mut self, changes: Vec<StoreChange>, durable: bool, first: bool) -> Result<(), StoreError> {
        let (bytes, kept) = self.encode(changes, self.len, first)?;
        let size = bytes.len() as u64;
        let at = self.len;
        let file = self.file.as_ref().ok_or_else(damaged)?;
        self.gate.reserve(size, self.quota)?;
        let written = file.with(|f| {
            f.seek(SeekFrom::Start(at))?;
            f.write_all(&bytes)?;
            if durable { f.sync_data() } else { Ok(()) }
        });
        written
            .inspect_err(|_| self.gate.forget(size))
            .map_err(failed)?;
        if durable {
            if first {
                sync_dir(self.path.parent());
            }
            self.synced = at + size;
        }
        self.len = at + size;
        kept.into_iter().for_each(|c| self.apply(c));
        Ok(())
    }

    /// Writes what is of use to a new file.
    fn compact(&mut self) -> Result<(), StoreError> {
        let gate = self.gate.clone();
        let gone = lock(&gate.gone);
        if *gone {
            return Ok(());
        }
        let path = self.path.with_extension("tmp");
        let mut new = FileStore::new(path.clone(), &self.name, self.cipher.clone(), Gate::new(Arc::default()), self.len);
        let copied = self.copy_to(&mut new).and_then(|()| fs::rename(&path, &self.path).map_err(failed));
        if let Err(e) = copied {
            let _ = fs::remove_file(&path);
            return Err(e);
        }
        if let Some(file) = &new.file {
            file.moved(&self.path);
        }
        gate.forget(self.len.saturating_sub(new.len));
        (self.file, self.id, self.keys) = (new.file, new.id, new.keys);
        (self.len, self.synced, self.live) = (new.len, new.synced, new.live);
        Ok(())
    }

    fn copy_to(&mut self, new: &mut FileStore) -> Result<(), StoreError> {
        let _ = fs::remove_file(&new.path);
        let places: Vec<(Vec<u8>, Option<(u64, u32)>)> = self
            .keys
            .iter()
            .map(|(k, v)| (k.clone(), if let Value::At(at, len) = v { Some((*at, *len)) } else { None }))
            .collect();
        let (mut batch, mut size) = (Vec::new(), 0);
        for (key, at) in places {
            let value = match (at, self.keys.get(&key)) {
                (Some((at, len)), _) => self.value(at, len)?,
                (None, Some(Value::Short(v))) => v.to_vec(),
                _ => continue,
            };
            size += key.len() + value.len();
            batch.push(StoreChange::Put(key, value));
            if size > 4 << 20 {
                new.append(std::mem::take(&mut batch), false)?;
                size = 0;
            }
        }
        new.append(batch, true)
    }
}

/// Where a value is.
fn place_of(change: &Change) -> Option<(u64, u32)> {
    match change {
        Change::Put(_, Value::At(at, len)) => Some((*at, *len)),
        _ => None,
    }
}

/// What bytes are bound to.
fn place(id: &[u8; 16], at: u64, head: &[u8]) -> Vec<u8> {
    [&id[..], &at.to_le_bytes(), head].concat()
}

/// A new file that only the user may read.
fn private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

fn private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

fn sync_dir(path: Option<&Path>) {
    if let Some(dir) = path.and_then(|p| File::open(p).ok()) {
        let _ = dir.sync_all();
    }
}

impl DatabaseStore for FileStore {
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        match self.keys.get(key) {
            None => Ok(None),
            Some(Value::Short(v)) => Ok(Some(v.to_vec())),
            Some(&Value::At(at, len)) => self.value(at, len).map(Some),
        }
    }

    fn scan(
        &mut self,
        start: &[u8],
        end: &[u8],
        reverse: bool,
        keys_only: bool,
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<(), StoreError> {
        if start >= end {
            return Ok(());
        }
        // Reading needs the file, so the keys leave for that long.
        let keys = std::mem::take(&mut self.keys);
        let mut range = keys.range::<[u8], _>((Included(start), Excluded(end)));
        let mut done = Ok(());
        while let Some((k, v)) = if reverse { range.next_back() } else { range.next() } {
            let more = match v {
                Value::Short(v) => each(k, v),
                Value::At(..) if keys_only => each(k, &[]),
                Value::At(at, len) => match self.value(*at, *len) {
                    Ok(v) => each(k, &v),
                    Err(e) => {
                        done = Err(e);
                        false
                    }
                },
            };
            if !more {
                break;
            }
        }
        self.keys = keys;
        done
    }

    fn commit(&mut self, changes: Vec<StoreChange>, durable: bool) -> Result<(), StoreError> {
        if changes.is_empty() && self.file.is_none() {
            return Ok(());
        }
        self.append(changes, durable)?;
        if self.len > 16 * SMALL && self.len > 4 * self.live {
            let _ = self.compact();
        }
        Ok(())
    }
}

/// The directory of a partition.
struct Files {
    legacy: legacy::State,
    dir: PathBuf,
    /// The text that tells whose it is, for `about`.
    about: String,
    cipher: Arc<Cipher>,
    gate: Arc<Gate>,
    quota: u64,
}

impl Files {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(self.cipher.name(name)).with_extension("db")
    }

    /// Makes the directory if it is not there.
    fn prepare(&self) -> Result<(), StoreError> {
        let gone = lock(&self.gate.gone);
        let about = self.dir.join("about");
        if !*gone && !about.exists() {
            private_dir(&self.dir).map_err(failed)?;
            let mut text = Vec::new();
            self.cipher.seal(b"about", self.about.as_bytes(), &mut text)?;
            private(&about).and_then(|mut f| f.write_all(&text)).map_err(failed)?;
        }
        Ok(())
    }

    /// The name of the database in a file.
    fn name_of(&self, path: &Path) -> Option<String> {
        let file = File::open(path).ok()?;
        let end = file.metadata().ok()?.len();
        let mut s = FileStore::new(PathBuf::new(), "", self.cipher.clone(), Gate::new(Arc::default()), 0);
        s.file = Some(OpenFile::for_now(file));
        let mut head = [0; START as usize];
        s.read_at(0, &mut head).ok().filter(|()| &head[..8] == MAGIC)?;
        s.id.copy_from_slice(&head[8..]);
        match s.batch(START, end).ok()??.2.into_iter().next()? {
            Change::Name(name) => Some(name),
            _ => None,
        }
    }
}

impl Files {
    /// The files of the databases.
    fn all(&self) -> Result<Vec<PathBuf>, StoreError> {
        let all = match fs::read_dir(&self.dir) {
            Ok(all) => all,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(failed(e)),
        };
        Ok(all.flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "db")).collect())
    }
}

#[path = "database_legacy.rs"]
mod legacy;

impl Files {
    fn room(&mut self) -> Result<(), StoreError> {
        self.check_legacy()?;
        let private = self.dir.join(OPFS).try_exists().map_err(failed)?
            || (matches!(self.legacy, legacy::State::Mixed(_)) && self.legacy.has_database());
        if self.all()?.len() + usize::from(private) >= MAX_DATABASES {
            return Err(StoreError::Full);
        }
        Ok(())
    }
}

impl DatabaseBackend for Files {
    fn files(&mut self, create: bool) -> Result<Option<Box<dyn DatabaseStore>>, StoreError> {
        if let Some(store) = self.legacy_store(true)? {
            return Ok(Some(store));
        }
        let path = self.dir.join(OPFS);
        if !path.try_exists().map_err(failed)? {
            if !create {
                return Ok(None);
            }
            self.room()?;
            self.prepare()?;
        }
        let store = FileStore::open(
            path,
            LEGACY_FILES,
            self.cipher.clone(),
            self.gate.clone(),
            self.quota,
        )?;
        Ok(Some(Box::new(store)))
    }

    fn names(&mut self) -> Result<Vec<String>, StoreError> {
        self.check_legacy()?;
        let visible = self.legacy.has_database();
        Ok(self
            .all()?
            .iter()
            .filter_map(|p| self.name_of(p))
            .filter(|n| visible || n != LEGACY_FILES)
            .collect())
    }

    fn open(&mut self, name: &str) -> Result<Box<dyn DatabaseStore>, StoreError> {
        if name == LEGACY_FILES {
            if let Some(store) = self.legacy_store(false)? {
                if !self.legacy.has_database() {
                    self.room()?;
                }
                return Ok(store);
            }
        }
        self.prepare()?;
        let path = self.path(name);
        if !path.exists() {
            self.room()?;
        }
        let store = FileStore::open(path, name, self.cipher.clone(), self.gate.clone(), self.quota)?;
        Ok(Box::new(store))
    }

    fn delete(&mut self, name: &str) -> Result<(), StoreError> {
        if name == LEGACY_FILES {
            if let Some(mut store) = self.legacy_store(false)? {
                if self.legacy.has_database() {
                    store.commit(vec![StoreChange::DeleteRange(vec![], vec![255])], true)?;
                }
                return Ok(());
            }
        }
        let gone = lock(&self.gate.gone);
        if *gone {
            return Ok(());
        }
        let path = self.path(name);
        let len = fs::metadata(&path).map_or(0, |m| m.len());
        match fs::remove_file(&path) {
            Ok(()) => {
                self.gate.forget(len);
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(failed(e)),
        }
    }
}

/// The `localStorage` of a partition. Most pages only look whether something is
/// there, so nothing is made before they write.
struct Items {
    files: Files,
    store: FileStore,
}

impl DatabaseStore for Items {
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        self.store.get(key)
    }

    fn scan(
        &mut self,
        start: &[u8],
        end: &[u8],
        reverse: bool,
        keys_only: bool,
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<(), StoreError> {
        self.store.scan(start, end, reverse, keys_only, each)
    }

    fn commit(&mut self, changes: Vec<StoreChange>, durable: bool) -> Result<(), StoreError> {
        if self.store.file.is_none() {
            self.files.prepare()?;
        }
        self.store.commit(changes, durable)
    }
}

/// The databases of one origin below one top-level site.
struct Part {
    origin: String,
    /// The top-level site.
    top: String,
    dir: PathBuf,
    gate: Arc<Gate>,
    open: Weak<Databases>,
    retry: Arc<Mutex<Option<Arc<Databases>>>>,
    items: Weak<Area>,
}

/// The databases of a profile.
struct Storage {
    /// `None` if they are in memory.
    files: Option<(PathBuf, Arc<Cipher>)>,
    quota: u64,
    parts: Mutex<Parts>,
}

#[derive(Default)]
struct Parts {
    /// Those on the disk have been looked for.
    known: bool,
    all: HashMap<String, Part>,
    /// Those in memory stay as long as the profile.
    held: HashMap<String, (String, Arc<Databases>)>,
    items: HashMap<String, Arc<Area>>,
}

impl Storage {
    fn new(profile: &Profile, key: Option<&[u8; 32]>) -> Storage {
        let keeps = profile.mode() == ProfileMode::ReadWrite && (!profile.is_encrypted() || key.is_some());
        let dir = profile.path().filter(|_| keeps).map(|p| p.join("databases"));
        let files = dir.and_then(|dir| Some((dir, Arc::new(Cipher::new(key.filter(|_| profile.is_encrypted()))?))));
        Storage { files, quota: SITE_QUOTA, parts: Mutex::default() }
    }

    /// Those of an origin, for documents whose site is `site`: the top-level
    /// one, and their own after a `|` if it is another.
    fn databases(&self, origin: &str, site: &str) -> Arc<Databases> {
        let about = format!("{origin}\n{site}");
        let parts = &mut *lock(&self.parts);
        let Some((root, cipher)) = &self.files else {
            let new = || (about.clone(), Databases::in_memory());
            return parts.held.entry(about.clone()).or_insert_with(new).1.clone();
        };
        self.look(parts, root, cipher);
        if let Some(open) = parts.all.get(&about).and_then(|p| p.open.upgrade()) {
            return open;
        }
        let part = part(&about, root.join(cipher.name(&about)), &parts.all);
        let part = parts.all.entry(about.clone()).or_insert(part);
        let files =
            Files { legacy: Default::default(), dir: part.dir.clone(), about, cipher: cipher.clone(), gate: part.gate.clone(), quota: self.quota };
        let open = Databases::with_retry(Box::new(files), &part.retry);
        part.open = Arc::downgrade(&open);
        open
    }

    /// The `localStorage` of an origin; `site` as in [`databases`](Self::databases).
    fn area(&self, origin: &str, site: &str) -> Arc<Area> {
        let about = format!("{origin}\n{site}");
        let parts = &mut *lock(&self.parts);
        let Some((root, cipher)) = &self.files else {
            return parts.items.entry(about).or_insert_with(|| Area::new(None)).clone();
        };
        self.look(parts, root, cipher);
        if let Some(open) = parts.all.get(&about).and_then(|p| p.items.upgrade()) {
            return open;
        }
        let part = part(&about, root.join(cipher.name(&about)), &parts.all);
        let part = parts.all.entry(about.clone()).or_insert(part);
        let (dir, gate) = (part.dir.clone(), part.gate.clone());
        let path = dir.join(ITEMS);
        let store = FileStore::open(path, "localStorage", cipher.clone(), gate.clone(), self.quota);
        let files = Files { legacy: Default::default(), dir, about, cipher: cipher.clone(), gate, quota: self.quota };
        // One that cannot be read is as if there were none, until the browser ends.
        let area = Area::new(store.ok().map(|store| Box::new(Items { files, store }) as Box<dyn DatabaseStore>));
        part.items = Arc::downgrade(&area);
        area
    }

    /// What is kept of the service workers of an origin, in a file of its own.
    fn workers(&self, origin: &str, site: &str) -> Option<Box<dyn DatabaseStore>> {
        let about = format!("{origin}\n{site}");
        let parts = &mut *lock(&self.parts);
        let (root, cipher) = self.files.as_ref()?;
        self.look(parts, root, cipher);
        let part = part(&about, root.join(cipher.name(&about)), &parts.all);
        let part = parts.all.entry(about.clone()).or_insert(part);
        let (dir, gate) = (part.dir.clone(), part.gate.clone());
        let store = FileStore::open(dir.join(WORKERS), "workers", cipher.clone(), gate.clone(), self.quota).ok()?;
        let files = Files { legacy: Default::default(), dir, about, cipher: cipher.clone(), gate, quota: self.quota };
        Some(Box::new(Items { files, store }))
    }

    /// Finds the partitions on the disk, and how large they are.
    fn look(&self, parts: &mut Parts, root: &Path, cipher: &Cipher) {
        if std::mem::replace(&mut parts.known, true) {
            return;
        }
        for dir in fs::read_dir(root).into_iter().flatten().flatten().map(|d| d.path()) {
            let about = fs::read(dir.join("about")).ok().and_then(|b| cipher.open(b"about", b));
            let Some(about) = about.and_then(|b| String::from_utf8(b).ok()) else { continue };
            let new = part(&about, dir.clone(), &parts.all);
            let mut bytes = 0;
            for f in fs::read_dir(&dir).into_iter().flatten().flatten() {
                if f.path().extension().is_some_and(|e| e == "tmp") {
                    let _ = fs::remove_file(f.path());
                } else {
                    bytes += f.metadata().map_or(0, |m| m.len());
                }
            }
            new.gate.used.fetch_add(bytes, Ordering::Relaxed);
            parts.all.insert(about, new);
        }
    }

    /// Removes the databases of a site, in its own pages and as a third party,
    /// and those of others below it; or all.
    fn clear(&self, site: Option<&str>) -> io::Result<()> {
        let parts = &mut *lock(&self.parts);
        let site = site.map(domain);
        let is_of = |origin: &str, top: &str| site.as_ref().is_none_or(|s| *s == domain(origin) || *s == domain(top));
        parts.held.retain(|about, _| !about.split_once('\n').is_some_and(|(o, t)| is_of(o, t)));
        parts.items.retain(|about, _| !about.split_once('\n').is_some_and(|(o, t)| is_of(o, t)));
        let Some((root, cipher)) = &self.files else { return Ok(()) };
        self.look(parts, root, cipher);
        let mut done = Ok(());
        parts.all.retain(|_, p| {
            if !is_of(&p.origin, &p.top) {
                return true;
            }
            *lock(&p.gate.gone) = true;
            match fs::remove_dir_all(&p.dir) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => done = Err(e),
                _ => {}
            }
            false
        });
        if site.is_none() {
            // Also what could not be read.
            match fs::remove_dir_all(root) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => done = Err(e),
                _ => {}
            }
        }
        // A recount must not overwrite an in-flight reservation in a surviving partition.
        let _writers: Vec<_> = parts.all.values().map(|p| lock(&p.gate.gone)).collect();
        let mut sums: HashMap<String, u64> = HashMap::new();
        for p in parts.all.values() {
            let files = fs::read_dir(&p.dir).into_iter().flatten().flatten();
            let bytes = files.filter_map(|f| f.metadata().ok()).map(|m| m.len()).sum::<u64>();
            *sums.entry(p.top.clone()).or_default() += bytes;
        }
        for p in parts.all.values() {
            p.gate.used.store(sums.get(&p.top).copied().unwrap_or(0), Ordering::Relaxed);
        }
        done
    }
}

fn part(about: &str, dir: PathBuf, all: &HashMap<String, Part>) -> Part {
    let (origin, site) = about.split_once('\n').unwrap_or((about, ""));
    let top = site.split('|').next().unwrap_or_default().to_owned();
    let used = all.values().find(|p| p.top == top).map(|p| p.gate.used.clone()).unwrap_or_default();
    let gate = Gate::new(used);
    Part {
        origin: origin.to_owned(),
        top,
        dir,
        gate,
        open: Weak::new(),
        retry: Arc::default(),
        items: Weak::new(),
    }
}

/// The registrable domain of an origin, a site or a host.
fn domain(of: &str) -> String {
    let host = of.split_once("://").map_or(of, |(_, rest)| rest).split('|').next().unwrap_or_default();
    let host = if host.starts_with('[') { host } else { host.split(':').next().unwrap_or_default() };
    let host = host.trim_matches('.').to_ascii_lowercase();
    registrable_domain(&host).map_or(host.clone(), str::to_owned)
}

fn storage(profile: &Profile, key: Option<&[u8; 32]>) -> Arc<Storage> {
    // It ends with the profile: one of a private window leaves nothing.
    profile.companion(|| Storage::new(profile, key))
}

/// Opens a profile, encrypted if there is a key, and with it the databases of
/// pages: [`Profile::open_with_key`] alone does not know those.
///
/// # Errors
///
/// Those of [`Profile::open`].
pub fn open_profile(path: &Path, key: Option<[u8; 32]>) -> Result<Profile, ProfileError> {
    let options = ProfileOptions::default();
    let profile = match key {
        Some(key) => Profile::open_with_key(path, options, key)?,
        None => Profile::open_with(path, options)?,
    };
    storage(&profile, key.as_ref());
    Ok(profile)
}

/// A key for [`open_profile`], from the random numbers of the system. `None` if
/// there are none.
pub fn new_key() -> Option<[u8; 32]> {
    random().ok()
}

/// The databases of an origin, for documents whose cache is that of `site`.
pub(crate) fn of(profile: &Profile, origin: &str, site: &str) -> Arc<Databases> {
    storage(profile, None).databases(origin, site)
}

/// The `localStorage` of an origin, for documents whose cache is that of `site`.
pub(crate) fn area(profile: &Profile, origin: &str, site: &str) -> Arc<Area> {
    storage(profile, None).area(origin, site)
}

/// What is kept of the service workers of an origin, as above. `None` if that
/// is in memory.
pub(crate) fn workers(profile: &Profile, origin: &str, site: &str) -> Option<Box<dyn DatabaseStore>> {
    storage(profile, None).workers(origin, site)
}

/// They count as [`ClearWhat::Cookies`].
pub(crate) fn clear(profile: &Profile, what: ClearWhat, site: Option<&str>) -> io::Result<()> {
    if matches!(what, ClearWhat::Cookies | ClearWhat::All) {
        // First those that run, as they would write again.
        let of = site.map(domain);
        let is_of = |origin: &str, top: &str| of.as_ref().is_none_or(|s| *s == domain(origin) || *s == domain(top));
        crate::service::clear(profile, &is_of);
        let done = storage(profile, None).clear(site);
        // And those that a page has found on the disk just before that.
        crate::service::clear(profile, &is_of);
        return done;
    }
    Ok(())
}

#[cfg(test)]
#[path = "databases_tests.rs"]
mod tests;
