//! The files that the pages of an origin keep for themselves (`navigator.storage.getDirectory()`).
//! The user does not see them. They are in a store of their own beside the databases, count
//! with these, and go when these go.
//!
//! Files are known by their paths. Who writes gets a handle, whose number the [`Desk`](crate::desk)
//! of the document or worker looks up among its own. A handle writes either to the file itself, and
//! then it is the only one, or to a copy that takes the place of the file in the end.
//!
//! What handles have read and written lately stays in memory, up to [`MAX_CHUNKS`] for all of them.
//!
//! # Keys of the store
//!
//! | key | value |
//! |---|---|
//! | `f` folder, name | what it is: see [`Entry`] |
//! | `c` file, number | up to [`CHUNK`] bytes of it; those that are missing are 0 |
//! | `t` file | what a copy counts that is not finished |
//! | `s` | what all counts |
//! | `n` | the last number of a file or folder |

use std::collections::{BTreeMap, HashMap};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::databases::{DatabaseStore, Fail, StoreChange, StoreError};

/// The database that they are in. No page can open it.
pub const FILES: &str = "\u{1}files";
const CHUNK: u64 = 64 << 10;
/// Most chunks in memory.
const MAX_CHUNKS: usize = 64;
/// Bytes of a file, with those that are missing.
const MAX_FILE: u64 = 1 << 40;
/// Bytes that one question reads.
const MAX_READ: usize = 4 << 20;
/// Bytes of a path, and the names in it.
const MAX_PATH: usize = 4 << 10;
const MAX_DEPTH: usize = 64;
/// Names that one question gets.
const MAX_NAMES: usize = 256;
/// What a file or folder counts beside its name.
const ENTRY: u64 = 100;
/// The folder above all.
const ROOT: u64 = 0;

/// What there is to do with files, see [`FileAsk`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileDeed {
    /// Is there a file, or with 1 as `at` a folder? With 1 as `count` it is made.
    Find,
    /// Up to 256 names after `more` in a folder, each with 1 if it is a folder itself.
    List,
    /// Removes it, with 1 as `at` also with all that is in it.
    Remove,
    /// To the path in `more`.
    Move,
    /// Size, time and version of a file, separated by spaces.
    Stat,
    /// Bytes from `at` on, not more than `count`. Version from Stat in `more`.
    Load,
    /// A handle that writes to the file itself; with 1 as `at` one that writes to an empty copy,
    /// with 2 to one of what is there.
    Open,
    /// As `Load`, from here on for the handle.
    Read,
    /// Writes `more`.
    Write,
    /// Makes it `at` bytes long.
    Cut,
    /// How long it is.
    Size,
    /// All is on the disk after that.
    Flush,
    /// The handle is done. A copy becomes the file.
    Close,
    /// The same, but a copy is thrown away.
    Drop,
}

impl FileDeed {
    /// All, in the order of their numbers.
    pub const ALL: [FileDeed; 14] = [
        FileDeed::Find,
        FileDeed::List,
        FileDeed::Remove,
        FileDeed::Move,
        FileDeed::Stat,
        FileDeed::Load,
        FileDeed::Open,
        FileDeed::Read,
        FileDeed::Write,
        FileDeed::Cut,
        FileDeed::Size,
        FileDeed::Flush,
        FileDeed::Close,
        FileDeed::Drop,
    ];
}

/// A question about files. What a deed does not need is empty.
#[derive(Clone, Debug, PartialEq)]
pub struct FileAsk {
    /// What to do.
    pub deed: FileDeed,
    /// From [`FileDeed::Open`].
    pub handle: u32,
    /// See [`FileDeed`].
    pub at: u64,
    /// See [`FileDeed`].
    pub count: u32,
    /// Names with `/` between them; empty for the folder above all.
    pub path: String,
    /// See [`FileDeed`].
    pub more: Vec<u8>,
}

/// What comes of it.
#[derive(Debug, PartialEq)]
pub(crate) enum FileSaid {
    Nothing,
    Handle(u32),
    Size(u64),
    Names(Vec<(String, u64)>),
    Bytes(Vec<u8>),
}

fn missing() -> Fail {
    Fail::Named("NotFoundError", "there is no such file or folder")
}

fn other_kind() -> Fail {
    Fail::Named("TypeMismatchError", "a file is not a folder")
}

fn in_use() -> Fail {
    Fail::Named("NoModificationAllowedError", "the file is open")
}

fn cannot_change(why: &'static str) -> Fail {
    Fail::Named("InvalidModificationError", why)
}

fn closed() -> Fail {
    Fail::Named("InvalidStateError", "the file is closed")
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    let part = bytes.get(at..at + 8).and_then(|b| b.try_into().ok());
    part.map_or(0, u64::from_be_bytes)
}

fn key(kind: u8, id: u64, rest: &[u8]) -> Vec<u8> {
    [&[kind][..], &id.to_be_bytes(), rest].concat()
}

fn chunk_key(file: u64, number: u64) -> Vec<u8> {
    key(b'c', file, &(number.min(u64::from(u32::MAX)) as u32).to_be_bytes())
}

/// The chunks of a file from this one on.
fn chunks_from(file: u64, number: u64) -> (Vec<u8>, Vec<u8>) {
    (chunk_key(file, number), key(b'c', file.saturating_add(1), b""))
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_millis() as u64)
}

/// A file or a folder.
#[derive(Clone, Copy)]
struct Entry {
    is_folder: bool,
    id: u64,
    size: u64,
    /// When it was changed, in milliseconds.
    time: u64,
    revision: u64,
    /// Chunks that there are.
    chunks: u64,
}

impl Entry {
    fn read(bytes: &[u8]) -> Entry {
        Entry {
            is_folder: bytes.first() == Some(&1),
            id: u64_at(bytes, 1),
            size: u64_at(bytes, 9),
            time: u64_at(bytes, 17),
            chunks: u64_at(bytes, 25),
            revision: u64_at(bytes, 33),
        }
    }

    fn write(&self) -> Vec<u8> {
        let numbers =
            [self.id, self.size, self.time, self.chunks, self.revision].map(u64::to_be_bytes);
        [&[u8::from(self.is_folder)][..], &numbers.concat()].concat()
    }

    fn version(&self) -> String {
        format!("{}:{}", self.id, self.revision)
    }

    /// What its bytes count.
    fn counts(&self) -> u64 {
        self.chunks.saturating_mul(CHUNK).min(self.size)
    }
}

#[derive(Default)]
struct Chunk {
    data: Vec<u8>,
    /// The store has it, too, if maybe an older one.
    stored: bool,
    changed: bool,
}

/// Someone who writes.
struct Handle {
    /// The key of the entry of the file. That stays as long as the handle is there.
    place: Vec<u8>,
    /// What it writes to.
    file: Entry,
    is_copy: bool,
    abandoned: bool,
    changed: bool,
    /// What the store knows that it counts.
    counted: u64,
    chunks: BTreeMap<u64, Chunk>,
}

impl Handle {
    fn pending(&self) -> Entry {
        let new = self
            .chunks
            .values()
            .filter(|c| c.changed && !c.stored)
            .count() as u64;
        Entry {
            chunks: self.file.chunks.saturating_add(new),
            ..self.file
        }
    }

    fn reserved(&self) -> u64 {
        self.pending().counts().saturating_sub(self.counted)
    }
}

pub(crate) struct OwnFiles {
    store: Box<dyn DatabaseStore>,
    /// What all counts.
    total: u64,
    last: u64,
    handles: HashMap<u32, Handle>,
    /// What there may be in addition, during a question.
    left: u64,
}

type Changes = Vec<StoreChange>;

impl OwnFiles {
    pub fn read(mut store: Box<dyn DatabaseStore>) -> Result<OwnFiles, StoreError> {
        let mut number = |key: &[u8]| Ok::<u64, StoreError>(store.get(key)?.map_or(0, |v| u64_at(&v, 0)));
        let (total, last) = (number(b"s")?, number(b"n")?);
        let mut files = OwnFiles { store, total, last, handles: HashMap::new(), left: 0 };
        // Copies whose writers have never come to an end.
        let (mut changes, mut less) = (Vec::new(), 0u64);
        files.store.scan(b"t", b"u", false, false, &mut |k, v| {
            let (from, to) = chunks_from(u64_at(k, 1), 0);
            changes.extend([StoreChange::DeleteRange(from, to), StoreChange::Delete(k.to_vec())]);
            less = less.saturating_add(u64_at(v, 0));
            true
        })?;
        if !changes.is_empty() {
            // If there is no room for that, it is done the next time.
            let _ = files.commit(changes, 0, less, false);
        }
        Ok(files)
    }

    /// What all counts.
    pub fn total(&self) -> u64 {
        self.total.saturating_add(self.reserved())
    }

    /// Whether a departed writer still has data to save.
    pub fn needs_retry(&self) -> bool {
        self.handles.values().any(|h| h.abandoned)
    }

    fn reserved(&self) -> u64 {
        self.handles.values().map(Handle::reserved).sum()
    }

    /// Does what is asked. `left` bytes may come in addition, and a new handle gets this number.
    pub fn ask(&mut self, ask: FileAsk, left: u64, number: u32) -> Result<FileSaid, Fail> {
        // Include dirty bytes in the budget. A save removes its handle while
        // committing, so only that handle can spend its reservation.
        self.left = left.saturating_add(self.reserved());
        if let Some((&id, _)) = self.handles.iter().find(|(_, h)| h.abandoned) {
            self.drop_handle(id);
            self.left = left.saturating_add(self.reserved());
        }
        let FileAsk { deed, handle, at, count, path, more } = ask;
        let said = match deed {
            FileDeed::Find => return self.find(&path, at == 1, count == 1).map(|()| FileSaid::Nothing),
            FileDeed::List => return self.list(&path, &more).map(FileSaid::Names),
            FileDeed::Remove => self.remove(&path, at == 1)?,
            FileDeed::Move => self.rename(&path, std::str::from_utf8(&more).map_err(|_| missing())?)?,
            FileDeed::Stat => {
                let file = self.file(&path)?.1;
                return Ok(FileSaid::Bytes(
                    format!("{} {} {}", file.size, file.time, file.version()).into_bytes(),
                ));
            }
            FileDeed::Load => return self.load(&path, at, count, &more).map(FileSaid::Bytes),
            FileDeed::Open => return self.open(&path, at, number).map(|()| FileSaid::Handle(number)),
            FileDeed::Read => return self.read_at(handle, at, count).map(FileSaid::Bytes),
            FileDeed::Write => self.write_at(handle, at, &more)?,
            FileDeed::Cut => self.cut(handle, at)?,
            FileDeed::Size => return self.handles.get(&handle).map(|h| FileSaid::Size(h.file.size)).ok_or_else(closed),
            FileDeed::Flush => {
                if !self.handles.contains_key(&handle) {
                    return Err(closed());
                }
                self.save(handle, Vec::new(), true)?;
            }
            FileDeed::Close => self.close(handle)?,
            FileDeed::Drop => self.drop_handle(handle),
        };
        Ok(FileSaid::from(said))
    }

    /// Makes changes after which all counts so much more and so much less.
    fn commit(&mut self, mut changes: Changes, more: u64, less: u64, durable: bool) -> Result<(), Fail> {
        if more > less && more - less > self.left.saturating_sub(self.reserved()) {
            return Err(Fail::Full);
        }
        let total = self.total.saturating_add(more).saturating_sub(less);
        if total != self.total {
            changes.push(StoreChange::Put(b"s".to_vec(), total.to_be_bytes().to_vec()));
        }
        self.store.commit(changes, durable)?;
        self.left = self.left.saturating_add(less).saturating_sub(more);
        self.total = total;
        Ok(())
    }

    // ----- paths -----

    fn entry(&mut self, place: &[u8]) -> Result<Option<Entry>, Fail> {
        Ok(self.store.get(place)?.map(|v| Entry::read(&v)))
    }

    /// The key of the entry that something with this path has or would have, and its name.
    fn place<'p>(&mut self, path: &'p str) -> Result<(Vec<u8>, &'p str), Fail> {
        let names = path.split('/').count();
        let is_name = |n: &str| !matches!(n, "" | "." | "..") && !n.contains('\0');
        if path.len() > MAX_PATH || names > MAX_DEPTH || !path.split('/').all(is_name) {
            return Err(missing());
        }
        let mut folder = ROOT;
        for (i, name) in path.split('/').enumerate() {
            let place = key(b'f', folder, name.as_bytes());
            if i + 1 == names {
                return Ok((place, name));
            }
            let entry = self.entry(&place)?.ok_or_else(missing)?;
            if !entry.is_folder {
                return Err(other_kind());
            }
            folder = entry.id;
        }
        Err(missing())
    }

    fn folder(&mut self, path: &str) -> Result<u64, Fail> {
        if path.is_empty() {
            return Ok(ROOT);
        }
        let place = self.place(path)?.0;
        let entry = self.entry(&place)?.ok_or_else(missing)?;
        if entry.is_folder { Ok(entry.id) } else { Err(other_kind()) }
    }

    /// A file as it is now, with what is still in memory.
    fn file(&mut self, path: &str) -> Result<(Vec<u8>, Entry), Fail> {
        let place = self.place(path)?.0;
        let writer = self.handles.iter().find(|(_, h)| !h.is_copy && h.place == place);
        if let Some((&number, _)) = writer {
            self.save(number, Vec::new(), false)?;
        }
        let entry = self.entry(&place)?.ok_or_else(missing)?;
        if entry.is_folder { Err(other_kind()) } else { Ok((place, entry)) }
    }

    fn is_open(&self, place: &[u8]) -> bool {
        self.handles.values().any(|h| h.place == place)
    }

    fn find(&mut self, path: &str, is_folder: bool, make: bool) -> Result<(), Fail> {
        if path.is_empty() {
            return if is_folder { Ok(()) } else { Err(other_kind()) };
        }
        let (place, name) = self.place(path)?;
        if let Some(entry) = self.entry(&place)? {
            return if entry.is_folder == is_folder { Ok(()) } else { Err(other_kind()) };
        }
        if !make {
            return Err(missing());
        }
        let (id, number) = self.next_id();
        let entry = Entry { is_folder, id, size: 0, time: now(), revision: 0, chunks: 0 };
        self.commit(vec![number, StoreChange::Put(place, entry.write())], ENTRY + name.len() as u64, 0, false)
    }

    fn next_id(&mut self) -> (u64, StoreChange) {
        self.last = self.last.saturating_add(1);
        (self.last, StoreChange::Put(b"n".to_vec(), self.last.to_be_bytes().to_vec()))
    }

    fn list(&mut self, path: &str, after: &[u8]) -> Result<Vec<(String, u64)>, Fail> {
        let folder = self.folder(path)?;
        // The next one in the order of the bytes.
        let start = if after.is_empty() { key(b'f', folder, b"") } else { key(b'f', folder, &[after, &[0]].concat()) };
        let mut names = Vec::new();
        self.store.scan(&start, &key(b'f', folder.saturating_add(1), b""), false, false, &mut |k, v| {
            let name = String::from_utf8_lossy(k.get(9..).unwrap_or_default()).into_owned();
            names.push((name, u64::from(Entry::read(v).is_folder)));
            names.len() < MAX_NAMES
        })?;
        Ok(names)
    }

    fn remove(&mut self, path: &str, with_all: bool) -> Result<(), Fail> {
        if path.is_empty() {
            return Err(cannot_change("the folder above all stays"));
        }
        let (place, _) = self.place(path)?;
        let entry = self.entry(&place)?.ok_or_else(missing)?;
        let mut found = vec![(place, entry)];
        let mut seen = 0;
        while let Some((_, entry)) = found.get(seen).filter(|_| seen == 0 || with_all) {
            seen += 1;
            if !entry.is_folder {
                continue;
            }
            let (start, end) = (key(b'f', entry.id, b""), key(b'f', entry.id.saturating_add(1), b""));
            let before = found.len();
            self.store.scan(&start, &end, false, false, &mut |k, v| {
                found.push((k.to_vec(), Entry::read(v)));
                with_all
            })?;
            if !with_all && found.len() > before {
                return Err(cannot_change("the folder is not empty"));
            }
        }
        if found.iter().any(|(place, _)| self.is_open(place)) {
            return Err(in_use());
        }
        let (mut changes, mut less) = (Vec::new(), 0u64);
        for (place, entry) in found {
            less = less.saturating_add(ENTRY + place.len().saturating_sub(9) as u64 + entry.counts());
            if entry.chunks > 0 {
                let (from, to) = chunks_from(entry.id, 0);
                changes.push(StoreChange::DeleteRange(from, to));
            }
            changes.push(StoreChange::Delete(place));
        }
        self.commit(changes, 0, less, false)
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<(), Fail> {
        if from.is_empty() || to.is_empty() {
            return Err(cannot_change("the folder above all stays"));
        }
        let (old, old_name) = self.place(from)?;
        let entry = self.entry(&old)?.ok_or_else(missing)?;
        if from == to {
            return Ok(());
        }
        if to.strip_prefix(from).is_some_and(|rest| rest.starts_with('/')) {
            return Err(cannot_change("a folder cannot be in itself"));
        }
        let (new, new_name) = self.place(to)?;
        if self.is_open(&old) || self.is_open(&new) {
            return Err(in_use());
        }
        let mut changes = vec![StoreChange::Delete(old)];
        let mut less = old_name.len() as u64;
        if let Some(there) = self.entry(&new)? {
            if entry.is_folder || there.is_folder {
                return Err(cannot_change("there is something with this name"));
            }
            let (from, to) = chunks_from(there.id, 0);
            changes.push(StoreChange::DeleteRange(from, to));
            less = less.saturating_add(ENTRY + new_name.len() as u64 + there.counts());
        }
        changes.push(StoreChange::Put(new, entry.write()));
        self.commit(changes, new_name.len() as u64, less, false)
    }

    /// Bytes of a file that nobody has to have open.
    fn load(&mut self, path: &str, at: u64, count: u32, version: &[u8]) -> Result<Vec<u8>, Fail> {
        let changed = || Fail::Named("NotReadableError", "the file changed while reading");
        let file = self.file(path).map_err(|_| changed())?.1;
        if file.version().as_bytes() != version {
            return Err(changed());
        }
        let store = &mut self.store;
        gather(file.size, at, count, |number, take| {
            take(&store.get(&chunk_key(file.id, number))?.unwrap_or_default());
            Ok(())
        })
    }

    // ----- handles -----

    fn open(&mut self, path: &str, how: u64, number: u32) -> Result<(), Fail> {
        let (place, entry) = self.file(path)?;
        let taken = |h: &Handle| h.place == place && (how == 0 || !h.is_copy);
        if self.handles.values().any(taken) {
            return Err(in_use());
        }
        let mut handle = Handle {
            place,
            file: entry,
            is_copy: how != 0,
            abandoned: false,
            changed: false,
            counted: entry.counts(),
            chunks: BTreeMap::new(),
        };
        if how != 0 {
            let (id, last) = self.next_id();
            handle.file = Entry { id, size: 0, chunks: 0, ..entry };
            handle.counted = 0;
            let mark = StoreChange::Put(key(b't', id, b""), vec![0; 8]);
            self.commit(vec![last, mark], 0, 0, false)?;
        }
        if how == 2 {
            if let Err(fail) = self.copy(&entry, &mut handle) {
                self.forget(&handle);
                return Err(fail);
            }
        }
        self.handles.insert(number, handle);
        Ok(())
    }

    fn copy(&mut self, from: &Entry, to: &mut Handle) -> Result<(), Fail> {
        let (mut start, end) = chunks_from(from.id, 0);
        loop {
            let mut changes = Vec::new();
            let first = std::mem::take(&mut start);
            self.store.scan(&first, &end, false, false, &mut |k, v| {
                changes.push(StoreChange::Put([&key(b'c', to.file.id, b"")[..], k.get(9..).unwrap_or_default()].concat(), v.to_vec()));
                start = [k, &[0]].concat();
                changes.len() < 32
            })?;
            let more = changes.len() as u64;
            to.file.chunks += more;
            to.file.size = if more < 32 { from.size } else { to.file.chunks.saturating_mul(CHUNK).min(from.size) };
            let counts = to.file.counts();
            changes.push(StoreChange::Put(key(b't', to.file.id, b""), counts.to_be_bytes().to_vec()));
            self.commit(changes, counts, to.counted, false)?;
            to.counted = counts;
            if more < 32 {
                return Ok(());
            }
        }
    }

    /// Makes the changes of a handle, and these.
    fn save(&mut self, number: u32, mut changes: Changes, durable: bool) -> Result<(), Fail> {
        let Some(mut handle) = self.handles.remove(&number) else { return Ok(()) };
        let done = if handle.changed || durable || !changes.is_empty() { self.save_all(&mut handle, &mut changes, durable) } else { Ok(()) };
        self.handles.insert(number, handle);
        done
    }

    fn save_all(&mut self, handle: &mut Handle, changes: &mut Changes, durable: bool) -> Result<(), Fail> {
        let mut file = handle.file;
        for (number, chunk) in handle.chunks.iter().filter(|(_, c)| c.changed) {
            file.chunks += u64::from(!chunk.stored);
            changes.push(StoreChange::Put(chunk_key(file.id, *number), chunk.data.clone()));
        }
        if handle.changed {
            file.time = now();
            file.revision = file.revision.checked_add(1).ok_or(Fail::Full)?;
        }
        changes.push(if handle.is_copy {
            StoreChange::Put(key(b't', file.id, b""), file.counts().to_be_bytes().to_vec())
        } else {
            StoreChange::Put(handle.place.clone(), file.write())
        });
        self.commit(std::mem::take(changes), file.counts(), handle.counted, durable)?;
        handle.file = file;
        handle.counted = file.counts();
        handle.changed = false;
        for chunk in handle.chunks.values_mut() {
            chunk.stored |= chunk.changed;
            chunk.changed = false;
        }
        Ok(())
    }

    /// Makes room in memory if there is none.
    fn spill(&mut self) -> Result<(), Fail> {
        if self.handles.values().map(|h| h.chunks.len()).sum::<usize>() < MAX_CHUNKS {
            return Ok(());
        }
        let numbers: Vec<u32> = self.handles.keys().copied().collect();
        for number in numbers {
            self.save(number, Vec::new(), false)?;
            if let Some(handle) = self.handles.get_mut(&number) {
                handle.chunks.clear();
            }
        }
        Ok(())
    }

    /// A chunk of the file of a handle, in memory.
    fn chunk(&mut self, handle: u32, number: u64) -> Result<&mut Chunk, Fail> {
        let is_here = self.handles.get(&handle).ok_or_else(closed)?.chunks.contains_key(&number);
        if !is_here {
            self.spill()?;
        }
        let handle = self.handles.get_mut(&handle).ok_or_else(closed)?;
        if !is_here {
            let found = self.store.get(&chunk_key(handle.file.id, number))?;
            let stored = found.is_some();
            handle.chunks.insert(number, Chunk { data: found.unwrap_or_default(), stored, changed: false });
        }
        handle.chunks.get_mut(&number).ok_or_else(closed)
    }

    fn read_at(&mut self, handle: u32, at: u64, count: u32) -> Result<Vec<u8>, Fail> {
        let size = self.handles.get(&handle).ok_or_else(closed)?.file.size;
        gather(size, at, count, |number, take| {
            take(&self.chunk(handle, number)?.data);
            Ok(())
        })
    }

    fn write_at(&mut self, number: u32, at: u64, bytes: &[u8]) -> Result<(), Fail> {
        let handle = self.handles.get(&number).ok_or_else(closed)?;
        let end = at.checked_add(bytes.len() as u64).filter(|end| *end <= MAX_FILE).ok_or(Fail::Full)?;
        if bytes.is_empty() {
            return Ok(());
        }
        let mut after = handle.pending();
        let before = after.counts().max(handle.counted);
        after.size = after.size.max(end);
        for index in at / CHUNK..=(end - 1) / CHUNK {
            let present = match handle.chunks.get(&index) {
                Some(chunk) => chunk.changed || chunk.stored,
                None => {
                    let key = chunk_key(after.id, index);
                    let mut end = key.clone();
                    end.push(0);
                    let mut found = false;
                    self.store.scan(&key, &end, false, true, &mut |_, _| {
                        found = true;
                        false
                    })?;
                    found
                }
            };
            after.chunks = after.chunks.saturating_add(u64::from(!present));
        }
        if after.counts().saturating_sub(before) > self.left.saturating_sub(self.reserved()) {
            return Err(Fail::Full);
        }
        let (mut at, mut rest) = (at, bytes);
        while !rest.is_empty() {
            let from = (at % CHUNK) as usize;
            let (now, later) = rest.split_at(rest.len().min(CHUNK as usize - from));
            let chunk = self.chunk(number, at / CHUNK)?;
            if chunk.data.len() < from + now.len() {
                chunk.data.resize(from + now.len(), 0);
            }
            if let Some(to) = chunk.data.get_mut(from..from + now.len()) {
                to.copy_from_slice(now);
            }
            chunk.changed = true;
            at += now.len() as u64;
            rest = later;
            // For each, as making room in memory saves what is there.
            if let Some(handle) = self.handles.get_mut(&number) {
                handle.changed = true;
                handle.file.size = handle.file.size.max(at);
            }
        }
        debug_assert_eq!(at, end);
        Ok(())
    }

    fn cut(&mut self, number: u32, size: u64) -> Result<(), Fail> {
        if size > MAX_FILE {
            return Err(Fail::Full);
        }
        let free = self.left.saturating_sub(self.reserved());
        let handle = self.handles.get_mut(&number).ok_or_else(closed)?;
        if size >= handle.file.size {
            let before = handle.pending();
            let after = Entry { size, ..before };
            if after
                .counts()
                .saturating_sub(before.counts().max(handle.counted))
                > free
            {
                return Err(Fail::Full);
            }
            handle.changed |= size > handle.file.size;
            handle.file.size = size;
            return Ok(());
        }
        // What is left of the last one, so that there are zeros if it grows again.
        let keep = (size % CHUNK) as usize;
        if keep > 0 {
            self.chunk(number, size / CHUNK)?;
        }
        let handle = self.handles.get_mut(&number).ok_or_else(closed)?;
        let first = size.div_ceil(CHUNK);
        let (from, to) = chunks_from(handle.file.id, first);
        let mut gone = 0;
        self.store.scan(&from, &to, false, true, &mut |_, _| {
            gone += 1;
            true
        })?;
        // Keep the removed bytes until the range deletion has committed.
        let old = (handle.file, handle.changed);
        let mut removed = handle.chunks.split_off(&first);
        let partial = handle
            .chunks
            .get_mut(&(size / CHUNK))
            .filter(|chunk| keep > 0 && chunk.data.len() > keep)
            .map(|chunk| {
                let tail = (chunk.data.split_off(keep), chunk.changed);
                chunk.changed = true;
                tail
            });
        handle.file.size = size;
        handle.changed = true;
        if gone == 0 {
            return Ok(());
        }
        handle.file.chunks = handle.file.chunks.saturating_sub(gone);
        let result = self.save(number, vec![StoreChange::DeleteRange(from, to)], false);
        if result.is_err() {
            let handle = self.handles.get_mut(&number).ok_or_else(closed)?;
            (handle.file, handle.changed) = old;
            handle.chunks.append(&mut removed);
            if let Some((mut bytes, changed)) = partial {
                let chunk = handle.chunks.get_mut(&(size / CHUNK)).ok_or_else(closed)?;
                chunk.data.append(&mut bytes);
                chunk.changed = changed;
            }
        }
        result
    }

    fn close(&mut self, number: u32) -> Result<(), Fail> {
        self.save(number, Vec::new(), false)?;
        let Some(handle) = self.handles.remove(&number) else { return Ok(()) };
        if !handle.is_copy {
            return Ok(());
        }
        let done = self.put_in_place(&handle);
        if done.is_err() {
            self.forget(&handle);
        }
        done
    }

    fn put_in_place(&mut self, handle: &Handle) -> Result<(), Fail> {
        // It cannot go as long as it is open.
        let old = self.entry(&handle.place)?.ok_or_else(missing)?;
        let (from, to) = chunks_from(old.id, 0);
        let new = Entry { time: now(), ..handle.file };
        let changes = vec![
            StoreChange::Put(handle.place.clone(), new.write()),
            StoreChange::Delete(key(b't', new.id, b"")),
            StoreChange::DeleteRange(from, to),
        ];
        self.commit(changes, 0, old.counts(), false)
    }

    /// Throws a copy away.
    fn forget(&mut self, handle: &Handle) {
        let (from, to) = chunks_from(handle.file.id, 0);
        let changes = vec![StoreChange::DeleteRange(from, to), StoreChange::Delete(key(b't', handle.file.id, b""))];
        // If that fails, it is done the next time.
        let _ = self.commit(changes, 0, handle.counted, false);
    }

    /// Whoever had it is gone, or does not want what it has written to a copy.
    pub fn drop_handle(&mut self, number: u32) {
        if self.handles.get(&number).is_some_and(|h| !h.is_copy) {
            self.left = self.reserved();
            if self.save(number, Vec::new(), false).is_err() {
                if let Some(handle) = self.handles.get_mut(&number) {
                    handle.abandoned = true;
                }
                return;
            }
        }
        if let Some(handle) = self.handles.remove(&number).filter(|h| h.is_copy) {
            self.forget(&handle);
        }
    }
}

impl From<()> for FileSaid {
    fn from((): ()) -> FileSaid {
        FileSaid::Nothing
    }
}

/// Bytes of a file of this size. `chunk` calls what it is given with those that there are of the
/// chunk with this number; all others are 0.
fn gather(
    size: u64,
    at: u64,
    count: u32,
    mut chunk: impl FnMut(u64, &mut dyn FnMut(&[u8])) -> Result<(), Fail>,
) -> Result<Vec<u8>, Fail> {
    let end = at.saturating_add(u64::from(count).min(MAX_READ as u64)).min(size);
    let mut out = Vec::with_capacity(end.saturating_sub(at) as usize);
    let mut at = at;
    while at < end {
        let from = (at % CHUNK) as usize;
        let length = (CHUNK - at % CHUNK).min(end - at) as usize;
        let before = out.len();
        chunk(at / CHUNK, &mut |data| {
            let there = data.get(from..).unwrap_or_default();
            out.extend_from_slice(&there[..there.len().min(length)]);
        })?;
        out.resize(before + length, 0);
        at += length as u64;
    }
    Ok(out)
}

#[cfg(test)]
#[path = "own_files_tests.rs"]
mod tests;
