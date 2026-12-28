//! What is behind IndexedDB: transactions over an ordered store of bytes that
//! the host provides. Nothing here knows JavaScript; see `desk.rs` for what one
//! document does with them, `idb.rs` for the functions of the prelude and `prelude_idb.js` for the interfaces.
//!
//! All pages and workers of an origin share one [`Databases`]. A
//! [`Database`] that someone has open knows all connections, waiting requests
//! and transactions, on whatever thread they are. Nobody ever blocks for
//! another one: whoever may go on finds a note in its mailbox and asks again.
//!
//! The changes of a transaction stay in memory until it commits, in one batch.
//! Large values are the exception. They go to the store at once, in pieces,
//! under a number that only the committed record gives a meaning.
//!
//! # Keys of the store
//!
//! | key | value |
//! |---|---|
//! | `m` | version (8 bytes), then the description of the prelude |
//! | `z` store | bytes in this object store |
//! | `g` store | the next number of its key generator, as `f64` |
//! | `r` store, key | the record: its index entries and the value |
//! | `i` index, index key, key | nothing |
//! | `v` store, number, piece | a piece of a large value |
//! | `p` store, number | a large value that no committed record has yet |
//! | `b` | the last number of a large value |
//!
//! Numbers are big-endian; those of stores, indexes and pieces have four bytes,
//! those of values eight.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ops::Bound::{Excluded, Included};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::desk::DatabaseLine;
use crate::messages::{Mail, Mailbox};
use crate::own_files::{FileAsk, FileSaid, OwnFiles};

/// Values from this size on are kept in pieces.
const LARGE: usize = 64 << 10;
const PIECE: usize = 256 << 10;
/// Entries read from the store at a time.
const BATCH: usize = 256;
const BATCH_BYTES: usize = 1 << 20;
/// What an entry costs on top of its bytes, in memory and for the quota.
pub(crate) const ENTRY: usize = 32;

/// Why a store could not do something.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreError {
    /// There is no space left. Script gets a `QuotaExceededError`.
    Full,
    /// Anything else. Script gets an `UnknownError` with this text.
    Failed(String),
}

/// A change to a [`DatabaseStore`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreChange {
    /// Sets the value of a key.
    Put(Vec<u8>, Vec<u8>),
    /// Removes a key, which may not exist.
    Delete(Vec<u8>),
    /// Removes all keys from the first one on and before the second one.
    DeleteRange(Vec<u8>, Vec<u8>),
}

/// One database of script, as the host keeps it: an ordered map from bytes to
/// bytes. Keys are up to a megabyte long, values up to 256 KB.
///
/// It is called on the thread of the page or worker that needs something, and
/// that waits meanwhile, so reading has to be quick.
pub trait DatabaseStore: Send {
    /// The value of a key.
    ///
    /// # Errors
    ///
    /// If it could not be read.
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError>;

    /// Calls `each` with the entries whose keys are at least `start` and less
    /// than `end`, in the order of the bytes or the other way round, until it
    /// returns `false`. With `keys_only`, the values may be left empty.
    ///
    /// # Errors
    ///
    /// If something could not be read.
    fn scan(
        &mut self,
        start: &[u8],
        end: &[u8],
        reverse: bool,
        keys_only: bool,
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<(), StoreError>;

    /// Makes changes in their order, either all or none, also if the process
    /// ends in the middle. If `durable`, they have to be on the disk when this
    /// returns; else that may happen later, in the same order.
    ///
    /// # Errors
    ///
    /// If none of them was made.
    fn commit(&mut self, changes: Vec<StoreChange>, durable: bool) -> Result<(), StoreError>;
}

/// All databases of one storage partition, as the host keeps them.
pub trait DatabaseBackend: Send {
    /// Opens the private file store outside IndexedDB. Without creation, a missing
    /// store returns `None` so estimating usage does not consume a database slot.
    ///
    /// # Errors
    ///
    /// If the store cannot be opened.
    fn files(&mut self, create: bool) -> Result<Option<Box<dyn DatabaseStore>>, StoreError> {
        if create {
            Err(StoreError::Failed("private files unavailable".into()))
        } else {
            Ok(None)
        }
    }

    /// The names of those that have something in them.
    ///
    /// # Errors
    ///
    /// If that is not known.
    fn names(&mut self) -> Result<Vec<String>, StoreError>;

    /// Opens one, which is empty if it did not exist. Not called for one that
    /// is open.
    ///
    /// # Errors
    ///
    /// If that is not possible.
    fn open(&mut self, name: &str) -> Result<Box<dyn DatabaseStore>, StoreError>;

    /// Removes one that is not open any more. It may not exist.
    ///
    /// # Errors
    ///
    /// If it is still there.
    fn delete(&mut self, name: &str) -> Result<(), StoreError>;
}

type Map = BTreeMap<Vec<u8>, Vec<u8>>;

/// Most databases of an origin that are kept in memory.
const MAX_DATABASES: usize = 5000;

/// Keeps databases in memory.
#[derive(Default)]
struct Memory(HashMap<String, Arc<Mutex<Map>>>, Option<Arc<Mutex<Map>>>);

struct MemoryStore(Arc<Mutex<Map>>);

impl DatabaseBackend for Memory {
    fn files(&mut self, create: bool) -> Result<Option<Box<dyn DatabaseStore>>, StoreError> {
        if create && self.1.is_none() {
            if self.0.len() >= MAX_DATABASES {
                return Err(StoreError::Full);
            }
            self.1 = Some(Arc::default());
        }
        Ok(self
            .1
            .as_ref()
            .map(|map| Box::new(MemoryStore(map.clone())) as Box<dyn DatabaseStore>))
    }

    fn names(&mut self) -> Result<Vec<String>, StoreError> {
        Ok(self.0.keys().cloned().collect())
    }

    fn open(&mut self, name: &str) -> Result<Box<dyn DatabaseStore>, StoreError> {
        if self.0.len() + usize::from(self.1.is_some()) >= MAX_DATABASES
            && !self.0.contains_key(name)
        {
            return Err(StoreError::Full);
        }
        let map = self.0.entry(name.to_owned()).or_default();
        Ok(Box::new(MemoryStore(map.clone())))
    }

    fn delete(&mut self, name: &str) -> Result<(), StoreError> {
        self.0.remove(name);
        Ok(())
    }
}

impl DatabaseStore for MemoryStore {
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(lock(&self.0).get(key).cloned())
    }

    fn scan(
        &mut self,
        start: &[u8],
        end: &[u8],
        reverse: bool,
        _keys_only: bool,
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<(), StoreError> {
        if start < end {
            let map = lock(&self.0);
            let mut range = map.range::<[u8], _>((Included(start), Excluded(end)));
            let mut next = || {
                if reverse {
                    range.next_back()
                } else {
                    range.next()
                }
            };
            while let Some((k, v)) = next() {
                if !each(k, v) {
                    break;
                }
            }
        }
        Ok(())
    }

    fn commit(&mut self, changes: Vec<StoreChange>, _durable: bool) -> Result<(), StoreError> {
        let mut map = lock(&self.0);
        for change in changes {
            match change {
                StoreChange::Put(k, v) => {
                    map.insert(k, v);
                }
                StoreChange::Delete(k) => {
                    map.remove(&k);
                }
                StoreChange::DeleteRange(start, end) => {
                    let range = map.range(start..end);
                    let keys: Vec<_> = range.map(|(k, _)| k.clone()).collect();
                    for k in keys {
                        map.remove(&k);
                    }
                }
            }
        }
        Ok(())
    }
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Why a request of script fails.
#[derive(Debug)]
pub(crate) enum Fail {
    Constraint(&'static str),
    Full,
    Failed(String),
    /// The transaction is over.
    Gone,
    /// A `DOMException` with this name and text.
    Named(&'static str, &'static str),
}

impl From<StoreError> for Fail {
    fn from(e: StoreError) -> Fail {
        match e {
            StoreError::Full => Fail::Full,
            StoreError::Failed(why) => Fail::Failed(why),
        }
    }
}

/// The databases of one origin, below one top-level site: a storage partition.
/// A host makes one of these for each and gives it to all pages and workers it
/// is for, see [`JsHost::databases`](crate::JsHost::databases).
///
/// Only one may exist at a time for what is on the disk. It writes nothing
/// after the last page that uses it is gone.
pub struct Databases {
    backend: Mutex<Box<dyn DatabaseBackend>>,
    /// Those that are open, and how many share each.
    open: Mutex<HashMap<String, (Arc<Database>, usize)>>,
    /// The files that pages keep for themselves, once someone has asked for them.
    files: Mutex<Option<OwnFiles>>,
    retry: std::sync::Weak<Mutex<Option<Arc<Databases>>>>,
    /// Bytes in all of them; `None` until someone has to know.
    used: Mutex<Option<u64>>,
    in_memory: bool,
    /// Another process has them, and all this is empty.
    line: Option<Arc<dyn DatabaseLine>>,
}

impl std::fmt::Debug for Databases {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Databases").finish_non_exhaustive()
    }
}

impl Databases {
    /// Those of a backend.
    pub fn new(backend: Box<dyn DatabaseBackend>) -> Arc<Databases> {
        Databases::make(backend, false, None)
    }

    /// Keeps this partition in a profile-owned slot while a file needs a retry.
    pub fn with_retry(
        backend: Box<dyn DatabaseBackend>,
        slot: &Arc<Mutex<Option<Arc<Self>>>>,
    ) -> Arc<Self> {
        let mut db = Self::new(backend);
        if let Some(inner) = Arc::get_mut(&mut db) {
            inner.retry = Arc::downgrade(slot);
        }
        db
    }

    fn keep_pending(self: &Arc<Self>, files: &OwnFiles) {
        if let Some(slot) = self.retry.upgrade() {
            *lock(&slot) = files.needs_retry().then(|| self.clone());
        }
    }

    /// Databases that another process has. Nothing but this may be used for them here.
    pub fn elsewhere(line: Arc<dyn DatabaseLine>) -> Arc<Databases> {
        Databases::make(Box::new(Memory::default()), true, Some(line))
    }

    pub(crate) fn line(&self) -> Option<&dyn DatabaseLine> {
        self.line.as_deref()
    }

    /// Databases that are gone with the last one who uses them, such as those
    /// of a private window. They get the lower
    /// [limit](crate::JsLimits::databases_in_memory).
    pub fn in_memory() -> Arc<Databases> {
        Databases::make(Box::new(Memory::default()), true, None)
    }

    fn make(
        backend: Box<dyn DatabaseBackend>,
        in_memory: bool,
        line: Option<Arc<dyn DatabaseLine>>,
    ) -> Arc<Databases> {
        Arc::new(Databases {
            backend: Mutex::new(backend),
            open: Mutex::default(),
            files: Mutex::default(),
            retry: Default::default(),
            used: Mutex::new(None),
            in_memory,
            line,
        })
    }

    pub(crate) fn is_in_memory(&self) -> bool {
        self.in_memory
    }

    /// Bytes in all databases, for the usage a browser shows. Reads what it
    /// needs once.
    pub fn usage(self: &Arc<Self>) -> u64 {
        self.checked_usage().unwrap_or(u64::MAX)
    }

    pub(crate) fn checked_usage(self: &Arc<Self>) -> Result<u64, Fail> {
        if let Some(used) = *lock(&self.used) {
            return Ok(used);
        }
        // Never cache a partial estimate if either store could not be opened.
        let names = lock(&self.backend).names()?;
        let mut sum = 0u64;
        for name in names {
            let database = self.database(&name)?;
            for size in lock(&database.inner).sizes.values() {
                sum = sum.saturating_add(*size);
            }
        }
        let mut files = lock(&self.files);
        if files.is_none() {
            *files = lock(&self.backend)
                .files(false)?
                .map(OwnFiles::read)
                .transpose()?;
        }
        sum = sum.saturating_add(files.as_ref().map_or(0, OwnFiles::total));
        drop(files);
        Ok(*lock(&self.used).get_or_insert(sum))
    }

    fn with_files<R>(&self, f: impl FnOnce(&mut OwnFiles) -> Result<R, Fail>) -> Result<R, Fail> {
        let files = &mut *lock(&self.files);
        if files.is_none() {
            *files = Some(OwnFiles::read(
                lock(&self.backend).files(true)?.ok_or(Fail::Gone)?,
            )?);
        }
        files.as_mut().map_or(Err(Fail::Gone), f)
    }

    /// Does something with the files of the origin, which with all databases count up to
    /// `total`. See [`OwnFiles::ask`].
    pub(crate) fn ask_files(self: &Arc<Self>, ask: FileAsk, total: u64, number: u32) -> Result<FileSaid, Fail> {
        // Initialise before locking. The initial scan itself takes database and file locks.
        self.checked_usage()?;
        let mut usage = lock(&self.used);
        let used = usage.as_mut().ok_or(Fail::Gone)?;
        let left = total.saturating_sub(*used);
        let (said, grown) = self.with_files(|files| {
            let before = files.total();
            let said = files.ask(ask, left, number);
            self.keep_pending(files);
            Ok((said, (files.total() as i64).saturating_sub(before as i64)))
        })?;
        *used = used.saturating_add_signed(grown);
        said
    }

    /// Whoever had this handle for a file is gone.
    pub(crate) fn drop_file(self: &Arc<Self>, number: u32) {
        let mut usage = lock(&self.used);
        let grown = self.with_files(|files| {
            let before = files.total();
            files.drop_handle(number);
            self.keep_pending(files);
            Ok((files.total() as i64).saturating_sub(before as i64))
        });
        if let Some(used) = usage.as_mut() {
            *used = used.saturating_add_signed(grown.unwrap_or(0));
        }
    }

    fn grow(&self, by: i64) {
        if let Some(used) = &mut *lock(&self.used) {
            *used = used.saturating_add_signed(by);
        }
    }

    /// Names and versions.
    pub(crate) fn list(self: &Arc<Self>) -> Result<Vec<(String, u64)>, Fail> {
        let mut names = lock(&self.backend).names()?;
        names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        let mut found = Vec::new();
        for name in names {
            let version = lock(&self.database(&name)?.inner).version;
            if version > 0 {
                found.push((name, version));
            }
        }
        Ok(found)
    }

    pub(crate) fn database(self: &Arc<Self>, name: &str) -> Result<Handle, Fail> {
        let mut open = lock(&self.open);
        if let Some((found, shares)) = open.get_mut(name) {
            *shares += 1;
            return Ok(Handle(found.clone()));
        }
        let store = lock(&self.backend).open(name)?;
        let database = Arc::new(Database {
            name: name.into(),
            all: self.clone(),
            inner: Mutex::new(Inner::read(store)?),
        });
        open.insert(name.to_owned(), (database.clone(), 1));
        Ok(Handle(database))
    }
}

/// Someone's share in a database. It closes with the last one.
pub(crate) struct Handle(Arc<Database>);

impl Clone for Handle {
    fn clone(&self) -> Handle {
        if let Some((_, shares)) = lock(&self.0.all.open).get_mut(&*self.0.name) {
            *shares += 1;
        }
        Handle(self.0.clone())
    }
}

impl std::ops::Deref for Handle {
    type Target = Database;

    fn deref(&self) -> &Database {
        &self.0
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let mut open = lock(&self.0.all.open);
        if let Some((_, shares)) = open.get_mut(&*self.0.name) {
            *shares -= 1;
            if *shares > 0 {
                return;
            }
        }
        open.remove(&*self.0.name);
        let inner = &mut *lock(&self.0.inner);
        inner.store = Box::new(MemoryStore(Arc::default()));
        if inner.version == 0 {
            // It never came to be, or was deleted.
            let _ = lock(&self.0.all.backend).delete(&self.0.name);
        }
    }
}

/// What a connection was to, while its page is frozen. The database is not kept
/// open for it.
pub(crate) struct Detached {
    all: Arc<Databases>,
    name: Arc<str>,
    version: u64,
    description: Arc<str>,
}

impl Detached {
    /// See [`Handle::place`].
    pub fn place(&self) -> (usize, &str) {
        (Arc::as_ptr(&self.all) as usize, &self.name)
    }

    /// The database again, if it is still the same one.
    pub fn attach(&self, connection: u32, mail: &Arc<Mailbox>) -> Option<Handle> {
        let database = self.all.database(&self.name).ok()?;
        database.attach(connection, self, mail).then_some(database)
    }
}

/// A database that someone uses, or waits for.
pub(crate) struct Database {
    name: Arc<str>,
    all: Arc<Databases>,
    inner: Mutex<Inner>,
}

struct Inner {
    store: Box<dyn DatabaseStore>,
    /// 0 if the database does not exist.
    version: u64,
    description: Arc<str>,
    sizes: HashMap<u32, u64>,
    last_large: u64,
    connections: Vec<Connection>,
    requests: VecDeque<Request>,
    /// Those that are not over, in the order they were made.
    transactions: Vec<Running>,
}

struct Connection {
    id: u32,
    mail: Arc<Mailbox>,
    /// Script has closed it, but its transactions still run.
    closing: bool,
    /// The `versionchange` event it is to get: the old version and the new
    /// one, which is 0 for a deletion.
    notice: Option<(u64, u64)>,
    /// It still has to answer that the event has fired.
    asked: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Waiting,
    /// The connections have been told.
    Noticed,
    /// The request has been told that they do not close.
    Blocked,
    /// It is done, save for the transaction that changes the version.
    Upgrading,
}

struct Request {
    id: u32,
    mail: Arc<Mailbox>,
    /// The version to open, 0 for the current one; `None` to delete.
    version: Option<u64>,
    stage: Stage,
}

struct Running {
    id: u32,
    connection: u32,
    mail: Arc<Mailbox>,
    writes: bool,
    /// The object stores, or `None` for the whole database.
    scope: Option<Vec<u32>>,
}

/// How a request goes on.
pub(crate) enum Progress {
    Wait,
    /// Others do not close their connections to this version.
    Blocked(u64),
    /// The version asked for is lower than this one.
    TooLow(u64),
    Failed(Fail),
    Deleted(u64),
    Open(Opened),
}

pub(crate) struct Opened {
    pub connection: u32,
    pub version: u64,
    pub description: Arc<str>,
    /// The old version, and the transaction that changes it to the new one.
    pub upgrade: Option<(u64, Box<Transaction>)>,
}

pub(crate) fn next_id() -> u32 {
    static LAST: AtomicU32 = AtomicU32::new(1);
    LAST.fetch_add(1, Ordering::Relaxed)
}

fn key(kind: u8, store: u32, rest: &[u8]) -> Vec<u8> {
    let mut key = Vec::with_capacity(5 + rest.len());
    key.push(kind);
    key.extend_from_slice(&store.to_be_bytes());
    key.extend_from_slice(rest);
    key
}

/// The first key after all that begin with this one. None of ours ends with
/// this byte.
fn after(mut prefix: Vec<u8>) -> Vec<u8> {
    // The number of a store or a value may consist of it.
    while prefix.last() == Some(&0xFF) {
        prefix.pop();
    }
    if let Some(last) = prefix.last_mut() {
        *last += 1;
    }
    prefix
}

fn u64_of(bytes: &[u8]) -> u64 {
    let mut all = [0; 8];
    let n = bytes.len().min(8);
    all[..n].copy_from_slice(&bytes[..n]);
    u64::from_be_bytes(all)
}

fn u32_of(bytes: &[u8]) -> u32 {
    (u64_of(bytes) >> 32) as u32
}

impl Inner {
    fn read(mut store: Box<dyn DatabaseStore>) -> Result<Inner, StoreError> {
        let (mut version, mut description) = (0, Arc::from(""));
        if let Some(meta) = store.get(b"m")?.filter(|m| m.len() >= 8) {
            version = u64_of(&meta);
            description = String::from_utf8_lossy(&meta[8..]).into();
        }
        let mut sizes = HashMap::new();
        store.scan(b"z", b"{", false, false, &mut |k, v| {
            if k.len() == 5 {
                sizes.insert(u32_of(&k[1..]), u64_of(v));
            }
            true
        })?;
        // Pieces of values whose transaction never came to its end.
        let mut lost = Vec::new();
        store.scan(b"p", b"q", false, true, &mut |k, _| {
            lost.push(k[1..].to_vec());
            true
        })?;
        let last_large = store.get(b"b")?.map_or(0, |b| u64_of(&b));
        let mut inner = Inner {
            store,
            version,
            description,
            sizes,
            last_large,
            connections: Vec::new(),
            requests: VecDeque::new(),
            transactions: Vec::new(),
        };
        inner.drop_large(&lost)?;
        Ok(inner)
    }

    fn drop_large(&mut self, ids: &[Vec<u8>]) -> Result<(), StoreError> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut changes = Vec::new();
        for id in ids {
            drop_pieces(&mut changes, id);
            changes.push(StoreChange::Delete([b"p", &id[..]].concat()));
        }
        self.store.commit(changes, false)
    }

    /// Tells all that wait to ask again.
    fn poke(&self) {
        let mut told: Vec<&Arc<Mailbox>> = Vec::new();
        let head = self.requests.front().map(|r| &r.mail);
        let noticed = self.connections.iter().filter(|c| c.notice.is_some());
        let startable = (0..self.transactions.len()).filter(|&i| self.may_start(i));
        let all = head
            .into_iter()
            .chain(noticed.map(|c| &c.mail))
            .chain(startable.map(|i| &self.transactions[i].mail));
        for mail in all {
            if !told.iter().any(|t| Arc::ptr_eq(t, mail)) {
                told.push(mail);
                mail.push(Mail::Database);
            }
        }
    }

    /// Whether no earlier transaction is in the way.
    fn may_start(&self, index: usize) -> bool {
        let this = &self.transactions[index];
        !self.transactions[..index].iter().any(|other| {
            (this.writes || other.writes)
                && match (&this.scope, &other.scope) {
                    (Some(a), Some(b)) => a.iter().any(|s| b.contains(s)),
                    _ => true,
                }
        })
    }

    /// Drops connections that are closed and have nothing left to do.
    fn sweep(&mut self) {
        let transactions = &self.transactions;
        self.connections
            .retain(|c| !c.closing || transactions.iter().any(|t| t.connection == c.id));
    }
}

fn drop_pieces(changes: &mut Vec<StoreChange>, id: &[u8]) {
    let start = [b"v", id].concat();
    changes.push(StoreChange::DeleteRange(start.clone(), after(start)));
}

impl Handle {
    /// Whose database this is, as a number, and its name.
    pub fn place(&self) -> (usize, &str) {
        (Arc::as_ptr(&self.all) as usize, &self.name)
    }

    /// Queues a request; [`Database::go_on`] tells how it goes.
    pub fn request(&self, version: Option<u64>, mail: &Arc<Mailbox>) -> u32 {
        let id = next_id();
        let inner = &mut *lock(&self.inner);
        inner.requests.push_back(Request {
            id,
            mail: mail.clone(),
            version,
            stage: Stage::Waiting,
        });
        inner.poke();
        id
    }

    pub fn go_on(&self, id: u32) -> Progress {
        let inner = &mut *lock(&self.inner);
        let Some(head) = inner.requests.front_mut().filter(|r| r.id == id) else {
            return Progress::Wait;
        };
        let current = inner.version;
        let wanted = match head.version {
            // The first one is 1.
            Some(0) => current.max(1),
            Some(v) => v,
            None => 0,
        };
        let progress = match head.stage {
            Stage::Upgrading => return Progress::Wait,
            _ if head.version.is_some() && wanted < current => Progress::TooLow(current),
            _ if head.version.is_some() && wanted == current => self.connect(inner, None),
            stage => {
                // All others have to go.
                if stage == Stage::Waiting {
                    head.stage = Stage::Noticed;
                    // Those that are closing get no event.
                    for c in inner.connections.iter_mut().filter(|c| !c.closing) {
                        c.notice = Some((current, wanted));
                        c.asked = true;
                    }
                    if inner.connections.iter().any(|c| c.asked) {
                        inner.poke();
                        return Progress::Wait;
                    }
                }
                if !inner.connections.is_empty() {
                    let waits = inner.connections.iter().any(|c| c.asked);
                    if waits || stage == Stage::Blocked {
                        return Progress::Wait;
                    }
                    if inner.connections.iter().all(|c| c.closing) {
                        return Progress::Wait;
                    }
                    if let Some(head) = inner.requests.front_mut() {
                        head.stage = Stage::Blocked;
                    }
                    return Progress::Blocked(current);
                }
                if wanted == 0 {
                    self.delete(inner, current)
                } else {
                    let progress = self.connect(inner, Some(wanted));
                    if let Some(head) = inner.requests.front_mut() {
                        head.stage = Stage::Upgrading;
                    }
                    return progress;
                }
            }
        };
        inner.requests.pop_front();
        inner.poke();
        progress
    }

    fn delete(&self, inner: &mut Inner, current: u64) -> Progress {
        // The store itself goes when the last one who holds it is gone. Its
        // content has to go now, as others may wait to open it.
        let everything = StoreChange::DeleteRange(Vec::new(), vec![0xFF]);
        if let Err(e) = inner.store.commit(vec![everything], true) {
            return Progress::Failed(e.into());
        }
        self.all.grow(-(inner.sizes.values().sum::<u64>() as i64));
        inner.sizes.clear();
        (inner.version, inner.description) = (0, Arc::from(""));
        Progress::Deleted(current)
    }

    fn connect(&self, inner: &mut Inner, upgrade: Option<u64>) -> Progress {
        let Some(mail) = inner.requests.front().map(|r| r.mail.clone()) else {
            return Progress::Wait;
        };
        let connection = next_id();
        inner.connections.push(Connection {
            id: connection,
            mail: mail.clone(),
            closing: false,
            notice: None,
            asked: false,
        });
        let old = inner.version;
        let upgrade = upgrade.map(|version| {
            let id = next_id();
            inner.transactions.push(Running {
                id,
                connection,
                mail,
                writes: true,
                scope: None,
            });
            let mut t = Transaction::new(self.clone(), id, true);
            t.started = true;
            t.meta = Some((version, inner.description.to_string()));
            (old, Box::new(t))
        });
        Progress::Open(Opened {
            connection,
            version: upgrade
                .as_ref()
                .and_then(|(_, t)| Some(t.meta.as_ref()?.0))
                .unwrap_or(old),
            description: inner.description.clone(),
            upgrade,
        })
    }

    /// Gives up a request that is not done.
    pub fn withdraw(&self, id: u32) {
        let inner = &mut *lock(&self.inner);
        inner.requests.retain(|r| r.id != id);
        inner.poke();
    }

    /// The `versionchange` event for a connection, once.
    pub fn take_notice(&self, connection: u32) -> Option<(u64, u64)> {
        let inner = &mut *lock(&self.inner);
        let mut all = inner.connections.iter_mut();
        all.find(|c| c.id == connection)?.notice.take()
    }

    /// The event has fired.
    pub fn acknowledge(&self, connection: u32) {
        let inner = &mut *lock(&self.inner);
        let mut all = inner.connections.iter_mut();
        if let Some(c) = all.find(|c| c.id == connection) {
            c.asked = false;
        }
        inner.poke();
    }

    pub fn close(&self, connection: u32) {
        let inner = &mut *lock(&self.inner);
        let mut all = inner.connections.iter_mut();
        if let Some(c) = all.find(|c| c.id == connection) {
            c.closing = true;
            c.asked = false;
            c.notice = None;
        }
        inner.sweep();
        inner.poke();
    }

    /// Takes a connection out for a while, so that others can change or delete
    /// the database without it. Returns what [`Handle::attach`] needs; `None`
    /// if the connection still has something to do.
    pub fn detach(&self, connection: u32) -> Option<Detached> {
        let inner = &mut *lock(&self.inner);
        if inner.transactions.iter().any(|t| t.connection == connection) {
            return None;
        }
        let at = inner.connections.iter().position(|c| c.id == connection)?;
        inner.connections.remove(at);
        inner.poke();
        Some(Detached {
            all: self.all.clone(),
            name: self.name.clone(),
            version: inner.version,
            description: inner.description.clone(),
        })
    }

    /// Whether the connection is there again: not if the database is another
    /// one by now.
    fn attach(&self, connection: u32, was: &Detached, mail: &Arc<Mailbox>) -> bool {
        let inner = &mut *lock(&self.inner);
        let head = inner.requests.front();
        let stage = head.map_or(Stage::Waiting, |r| r.stage);
        if inner.version != was.version
            || inner.description != was.description
            || stage == Stage::Upgrading
        {
            return false;
        }
        // The others have been told already.
        let told = stage != Stage::Waiting;
        let wanted = head.and_then(|r| r.version).unwrap_or(0);
        inner.connections.push(Connection {
            id: connection,
            mail: mail.clone(),
            closing: false,
            notice: told.then_some((was.version, wanted)),
            asked: told,
        });
        if told {
            inner.poke();
        }
        true
    }

    pub fn begin(
        &self,
        connection: u32,
        stores: Vec<u32>,
        writes: bool,
        mail: &Arc<Mailbox>,
    ) -> Transaction {
        let id = next_id();
        let scope = stores.len() * std::mem::size_of::<u32>();
        let inner = &mut *lock(&self.inner);
        inner.transactions.push(Running {
            id,
            connection,
            mail: mail.clone(),
            writes,
            scope: Some(stores),
        });
        if inner.may_start(inner.transactions.len() - 1) {
            mail.push(Mail::Database);
        }
        let mut transaction = Transaction::new(self.clone(), id, writes);
        transaction.scope = scope;
        transaction
    }

    fn may_go(&self, transaction: u32) -> bool {
        let inner = lock(&self.inner);
        let at = inner.transactions.iter().position(|t| t.id == transaction);
        at.is_some_and(|i| inner.may_start(i))
    }
}

/// A value too large for its record.
struct Large {
    /// Store and number.
    id: Vec<u8>,
    dropped: bool,
}

/// A transaction. Dropping it aborts it.
pub(crate) struct Transaction {
    database: Handle,
    id: u32,
    writes: bool,
    pub started: bool,
    over: bool,
    /// What it has changed; `None` for what is gone.
    changes: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    /// Beginnings of keys, of five bytes, of which all are gone that the store
    /// has.
    cleared: Vec<Vec<u8>>,
    /// Object stores without the large values up to this number.
    cleared_large: Vec<(u32, u64)>,
    bytes: usize,
    /// Bytes of the list of its object stores.
    scope: usize,
    grown: HashMap<u32, i64>,
    quota: u64,
    staged: Vec<Large>,
    /// Large values of records that are gone.
    dead: Vec<Vec<u8>>,
    /// The version and the description, if this changes them.
    pub meta: Option<(u64, String)>,
}

/// What a transaction may use.
#[derive(Clone, Copy)]
pub(crate) struct Room {
    /// Bytes of all databases of the origin.
    pub total: u64,
    /// Bytes of changes in memory.
    pub changes: usize,
}

/// An entry that a record has in an index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The index.
    pub index: u32,
    /// Its key there.
    pub key: Vec<u8>,
    /// No other record may have that.
    pub unique: bool,
}

/// What [`Transaction::scan`] goes through.
#[derive(Clone, Copy)]
pub(crate) enum Source {
    Store(u32),
    Index(u32),
}

impl Source {
    fn key(self, rest: &[u8]) -> Vec<u8> {
        match self {
            Source::Store(id) => key(b'r', id, rest),
            Source::Index(id) => key(b'i', id, rest),
        }
    }
}

/// The parts of a record.
struct Record<'a> {
    entries: Vec<(u32, &'a [u8])>,
    value: Value<'a>,
}

enum Value<'a> {
    Inline(&'a [u8]),
    /// Number and length.
    Large(u64, u64),
}

impl Record<'_> {
    fn parse(data: &[u8]) -> Option<Record<'_>> {
        let mut at = data;
        let mut take = |n: usize| {
            let (part, rest) = at.split_at_checked(n)?;
            at = rest;
            Some(part)
        };
        let count = u32_of(take(4)?);
        let mut entries = Vec::new();
        for _ in 0..count {
            let index = u32_of(take(4)?);
            let length = u32_of(take(4)?) as usize;
            entries.push((index, take(length)?));
        }
        let value = match take(1)? {
            [0] => Value::Inline(at),
            [1] => Value::Large(u64_of(take(8)?), u64_of(take(8)?)),
            _ => return None,
        };
        Some(Record { entries, value })
    }

    fn write(entries: &[(u32, &[u8])], value: &Value) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        for (index, key) in entries {
            out.extend_from_slice(&index.to_be_bytes());
            out.extend_from_slice(&(key.len() as u32).to_be_bytes());
            out.extend_from_slice(key);
        }
        match value {
            Value::Inline(data) => {
                out.push(0);
                out.extend_from_slice(data);
            }
            Value::Large(id, length) => {
                out.push(1);
                out.extend_from_slice(&id.to_be_bytes());
                out.extend_from_slice(&length.to_be_bytes());
            }
        }
        out
    }

    /// What the record counts for the quota.
    fn size(&self, key: &[u8], data: &[u8]) -> i64 {
        let entries = self.entries.iter();
        let entries: usize = entries.map(|(_, k)| k.len() + key.len() + ENTRY).sum();
        let large = match self.value {
            Value::Inline(_) => 0,
            Value::Large(_, length) => length as i64,
        };
        (key.len() + data.len() + ENTRY + entries) as i64 + large
    }
}

impl Transaction {
    fn new(database: Handle, id: u32, writes: bool) -> Transaction {
        Transaction {
            database,
            id,
            writes,
            started: false,
            over: false,
            changes: BTreeMap::new(),
            cleared: Vec::new(),
            cleared_large: Vec::new(),
            bytes: 0,
            scope: 0,
            grown: HashMap::new(),
            quota: u64::MAX,
            staged: Vec::new(),
            dead: Vec::new(),
            meta: None,
        }
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    /// Whose database it is in.
    pub fn place(&self) -> (usize, &str) {
        self.database.place()
    }

    /// Bytes of its changes, in memory.
    pub fn held(&self) -> usize {
        self.bytes + self.scope + self.meta.as_ref().map_or(0, |(_, description)| description.len())
    }

    fn is_upgrade(&self) -> bool {
        self.meta.is_some()
    }

    /// Whether it may begin now, having not begun before.
    pub fn may_go(&self) -> bool {
        !self.started && self.database.may_go(self.id)
    }

    fn check(&self, writes: bool) -> Result<(), Fail> {
        if self.over || !self.started || (writes && !self.writes) {
            Err(Fail::Gone)
        } else {
            Ok(())
        }
    }

    fn is_cleared(&self, key: &[u8]) -> bool {
        self.cleared.iter().any(|c| key.starts_with(c))
    }

    fn get_raw(&self, key: &[u8]) -> Result<Option<Vec<u8>>, Fail> {
        if let Some(changed) = self.changes.get(key) {
            return Ok(changed.clone());
        }
        if self.is_cleared(key) {
            return Ok(None);
        }
        Ok(lock(&self.database.inner).store.get(key)?)
    }

    fn set_raw(&mut self, key: Vec<u8>, value: Option<Vec<u8>>, room: Room) -> Result<(), Fail> {
        let size = |k: &[u8], v: &Option<Vec<u8>>| k.len() + v.as_ref().map_or(0, Vec::len) + ENTRY;
        let new = size(&key, &value);
        // What only deletes may always go on: it is how space gets free.
        if value.is_some() && self.bytes + new > room.changes {
            return Err(Fail::Full);
        }
        self.bytes += new;
        let old = self.changes.insert(key.clone(), value);
        if let Some(old) = old {
            self.bytes -= size(&key, &old);
        }
        Ok(())
    }

    /// Calls `each` for the entries from `start` to before `end`, as changed by
    /// this transaction, until it returns `false`. All of them begin with the
    /// same five bytes.
    fn scan_raw(
        &self,
        start: &[u8],
        end: &[u8],
        reverse: bool,
        keys_only: bool,
        few: bool,
        each: &mut dyn FnMut(&[u8], &[u8]) -> Result<bool, Fail>,
    ) -> Result<(), Fail> {
        let cleared = self.is_cleared(start);
        let (mut start, mut end) = (start.to_vec(), end.to_vec());
        let mut limit = if few { 2 } else { BATCH };
        while start < end {
            let mut found: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
            let mut full = false;
            if !cleared {
                let mut bytes = 0;
                let store = &mut lock(&self.database.inner).store;
                store.scan(&start, &end, reverse, keys_only, &mut |k, v| {
                    bytes += k.len() + v.len();
                    found.push((k.to_vec(), v.to_vec()));
                    full = found.len() >= limit || bytes >= BATCH_BYTES;
                    !full
                })?;
            }
            limit = BATCH;
            // The part that is now known completely.
            let last = found.last().filter(|_| full).map(|(k, _)| k.clone());
            let (from, to) = match (&last, reverse) {
                (Some(k), false) => (start.clone(), [k.as_slice(), &[0]].concat()),
                (Some(k), true) => (k.clone(), end.clone()),
                (None, _) => (start.clone(), end.clone()),
            };
            let mut own = self
                .changes
                .range::<[u8], _>((Included(&from[..]), Excluded(&to[..])));
            let mut next_own = || {
                if reverse {
                    own.next_back()
                } else {
                    own.next()
                }
            };
            let mut mine = next_own();
            let mut theirs = found.iter().peekable();
            loop {
                let first_is_mine = match (&mine, theirs.peek()) {
                    (None, None) => break,
                    (Some(_), None) => true,
                    (None, Some(_)) => false,
                    (Some((a, _)), Some((b, _))) => {
                        if a.as_slice() == b.as_slice() {
                            theirs.next();
                            true
                        } else {
                            (a.as_slice() < b.as_slice()) != reverse
                        }
                    }
                };
                let go = if first_is_mine {
                    let Some((k, v)) = mine else { break };
                    mine = next_own();
                    match v {
                        Some(v) => each(k, v)?,
                        None => true,
                    }
                } else {
                    let Some((k, v)) = theirs.next() else { break };
                    each(k, v)?
                };
                if !go {
                    return Ok(());
                }
            }
            match last {
                None => break,
                Some(_) if reverse => end = from,
                Some(_) => start = to,
            }
        }
        Ok(())
    }

    fn read_value(&self, store: u32, value: &Value) -> Result<Vec<u8>, Fail> {
        match *value {
            Value::Inline(data) => Ok(data.to_vec()),
            Value::Large(id, length) => {
                let start = key(b'v', store, &id.to_be_bytes());
                // The length is as trustworthy as the store.
                let mut all = Vec::with_capacity((length as usize).min(64 << 20));
                let host = &mut lock(&self.database.inner).store;
                host.scan(&start, &after(start.clone()), false, false, &mut |_, v| {
                    all.extend_from_slice(v);
                    true
                })?;
                if all.len() as u64 == length {
                    Ok(all)
                } else {
                    Err(Fail::Failed("a part of the value is missing".to_owned()))
                }
            }
        }
    }

    /// The value of a record.
    pub fn get(&self, store: u32, primary: &[u8]) -> Result<Option<Vec<u8>>, Fail> {
        self.check(false)?;
        match self.get_raw(&key(b'r', store, primary))? {
            Some(data) => self.value_of(store, &data).map(Some),
            None => Ok(None),
        }
    }

    fn value_of(&self, store: u32, data: &[u8]) -> Result<Vec<u8>, Fail> {
        let record = Record::parse(data).ok_or_else(damaged)?;
        self.read_value(store, &record.value)
    }

    /// Calls `each` with the keys of a store or an index, without what tells
    /// them apart from others, and for a store the values.
    pub fn scan(
        &self,
        source: Source,
        (start, end): (&[u8], &[u8]),
        reverse: bool,
        values: bool,
        few: bool,
        each: &mut dyn FnMut(&[u8], Option<Vec<u8>>) -> Result<bool, Fail>,
    ) -> Result<(), Fail> {
        self.check(false)?;
        let (start, end) = (source.key(start), source.key(end));
        let keys_only = !values;
        self.scan_raw(&start, &end, reverse, keys_only, few, &mut |k, v| {
            let value = match source {
                Source::Store(store) if values => Some(self.value_of(store, v)?),
                _ => None,
            };
            each(&k[5..], value)
        })
    }

    fn room_for(&mut self, bytes: usize, room: Room) -> Result<(), Fail> {
        self.quota = room.total;
        let grown = self.grown.values().sum::<i64>().max(0) as u64;
        let total = self
            .database
            .all
            .checked_usage()?
            .saturating_add(grown)
            .saturating_add(bytes as u64);
        // A single value counts before it is in the sum.
        if total > room.total {
            Err(Fail::Full)
        } else {
            Ok(())
        }
    }

    /// Whether another record has this entry in a unique index.
    fn is_taken(&self, entry: &Entry, primary: &[u8]) -> Result<bool, Fail> {
        let start = key(b'i', entry.index, &entry.key);
        let end = [&start[..], &[0xFF]].concat();
        let mut taken = false;
        self.scan_raw(&start, &end, false, true, true, &mut |k, _| {
            taken = k[start.len()..] != *primary;
            Ok(!taken)
        })?;
        Ok(taken)
    }

    /// Stores a record, in place of one with the same key unless `add`.
    pub fn put(
        &mut self,
        store: u32,
        primary: &[u8],
        value: Vec<u8>,
        entries: &[Entry],
        add: bool,
        room: Room,
    ) -> Result<(), Fail> {
        self.check(true)?;
        let place = key(b'r', store, primary);
        let old = self.get_raw(&place)?;
        if add && old.is_some() {
            return Err(Fail::Constraint("a record with this key exists already"));
        }
        for entry in entries.iter().filter(|e| e.unique) {
            if self.is_taken(entry, primary)? {
                return Err(Fail::Constraint(
                    "another record has this key in a unique index",
                ));
            }
        }
        self.room_for(value.len(), room)?;
        let large = value.len() >= LARGE;
        let value_bytes = value;
        let stored = if large {
            let id = self.stage(store, &value_bytes)?;
            Value::Large(id, value_bytes.len() as u64)
        } else {
            Value::Inline(&value_bytes)
        };
        if let Some(old) = old {
            self.forget(store, primary, &old, room)?;
        }
        let list: Vec<(u32, &[u8])> = entries.iter().map(|e| (e.index, &e.key[..])).collect();
        let data = Record::write(&list, &stored);
        let record = Record {
            entries: list,
            value: stored,
        };
        *self.grown.entry(store).or_default() += record.size(primary, &data);
        for entry in entries {
            let k = key(b'i', entry.index, &[&entry.key[..], primary].concat());
            self.set_raw(k, Some(Vec::new()), room)?;
        }
        self.set_raw(place, Some(data), room)
    }

    /// Writes a large value to the store, which nothing refers to yet.
    fn stage(&mut self, store: u32, value: &[u8]) -> Result<u64, Fail> {
        let inner = &mut *lock(&self.database.inner);
        inner.last_large += 1;
        let number = inner.last_large;
        let id = key(b'v', store, &number.to_be_bytes())[1..].to_vec();
        self.staged.push(Large {
            id: id.clone(),
            dropped: false,
        });
        let mut changes = vec![
            StoreChange::Put(b"b".to_vec(), number.to_be_bytes().to_vec()),
            StoreChange::Put([b"p", &id[..]].concat(), Vec::new()),
        ];
        for (i, piece) in value.chunks(PIECE).enumerate() {
            let k = [b"v", &id[..], &(i as u32).to_be_bytes()].concat();
            changes.push(StoreChange::Put(k, piece.to_vec()));
            inner.store.commit(std::mem::take(&mut changes), false)?;
        }
        Ok(number)
    }

    /// Removes the entries and the value of a record that is replaced.
    fn forget(&mut self, store: u32, primary: &[u8], old: &[u8], room: Room) -> Result<(), Fail> {
        let record = Record::parse(old).ok_or_else(damaged)?;
        *self.grown.entry(store).or_default() -= record.size(primary, old);
        for (index, k) in &record.entries {
            self.set_raw(key(b'i', *index, &[k, primary].concat()), None, room)?;
        }
        if let Value::Large(number, _) = record.value {
            let id = key(b'v', store, &number.to_be_bytes())[1..].to_vec();
            match self.staged.iter_mut().find(|s| s.id == id) {
                Some(staged) => staged.dropped = true,
                None => self.dead.push(id),
            }
        }
        Ok(())
    }

    /// Removes the records with keys in a range.
    pub fn delete(
        &mut self,
        store: u32,
        (start, end): (&[u8], &[u8]),
        room: Room,
    ) -> Result<(), Fail> {
        self.check(true)?;
        let (mut start, end) = (key(b'r', store, start), key(b'r', store, end));
        loop {
            let mut found = Vec::new();
            let mut bytes = 0;
            self.scan_raw(&start, &end, false, false, false, &mut |k, v| {
                bytes += v.len();
                found.push((k.to_vec(), v.to_vec()));
                Ok(found.len() < BATCH && bytes < BATCH_BYTES)
            })?;
            let Some((last, _)) = found.last() else {
                return Ok(());
            };
            start = [last, &[0][..]].concat();
            for (k, old) in &found {
                self.forget(store, &k[5..], old, room)?;
                self.set_raw(k.clone(), None, room)?;
            }
        }
    }

    fn clear_prefix(&mut self, prefix: Vec<u8>) {
        let end = after(prefix.clone());
        let range = self.changes.range(prefix.clone()..end);
        let keys: Vec<_> = range.map(|(k, _)| k.clone()).collect();
        for k in keys {
            if let Some(v) = self.changes.remove(&k) {
                self.bytes -= k.len() + v.map_or(0, |v| v.len()) + ENTRY;
            }
        }
        if !self.cleared.contains(&prefix) {
            self.cleared.push(prefix);
        }
    }

    /// Removes all records of a store that has these indexes.
    pub fn clear(&mut self, store: u32, indexes: &[u32]) -> Result<(), Fail> {
        self.check(true)?;
        for &index in indexes {
            self.clear_prefix(key(b'i', index, b""));
        }
        self.clear_prefix(key(b'r', store, b""));
        let inner = lock(&self.database.inner);
        let size = inner.sizes.get(&store).copied().unwrap_or(0);
        self.grown.insert(store, -(size as i64));
        self.cleared_large.retain(|(s, _)| *s != store);
        self.cleared_large.push((store, inner.last_large));
        let own = store.to_be_bytes();
        for staged in &mut self.staged {
            staged.dropped |= staged.id.starts_with(&own);
        }
        self.dead.retain(|id| !id.starts_with(&own));
        Ok(())
    }

    /// Removes a store with its indexes, for good.
    pub fn drop_store(&mut self, store: u32, indexes: &[u32]) -> Result<(), Fail> {
        self.clear(store, indexes)?;
        self.clear_prefix(key(b'g', store, b""));
        Ok(())
    }

    pub fn drop_index(&mut self, index: u32) -> Result<(), Fail> {
        self.check(true)?;
        self.clear_prefix(key(b'i', index, b""));
        Ok(())
    }

    /// Adds entries in a new index to a record that exists.
    pub fn add_entries(
        &mut self,
        store: u32,
        primary: &[u8],
        entries: &[Entry],
        room: Room,
    ) -> Result<(), Fail> {
        self.check(true)?;
        let place = key(b'r', store, primary);
        let Some(old) = self.get_raw(&place)?.filter(|_| !entries.is_empty()) else {
            return Ok(());
        };
        for entry in entries.iter().filter(|e| e.unique) {
            if self.is_taken(entry, primary)? {
                return Err(Fail::Constraint(
                    "two records have the same key in a unique index",
                ));
            }
        }
        let mut record = Record::parse(&old).ok_or_else(damaged)?;
        let before = record.size(primary, &old);
        record
            .entries
            .extend(entries.iter().map(|e| (e.index, &e.key[..])));
        let data = Record::write(&record.entries, &record.value);
        *self.grown.entry(store).or_default() += record.size(primary, &data) - before;
        self.room_for(0, room)?;
        for entry in entries {
            let k = key(b'i', entry.index, &[&entry.key[..], primary].concat());
            self.set_raw(k, Some(Vec::new()), room)?;
        }
        self.set_raw(place, Some(data), room)
    }

    /// The next number of the key generator of a store. Sets it if given.
    pub fn generator(&mut self, store: u32, next: Option<f64>, room: Room) -> Result<f64, Fail> {
        self.check(true)?;
        let place = key(b'g', store, b"");
        if let Some(next) = next {
            self.set_raw(place, Some(next.to_be_bytes().to_vec()), room)?;
            return Ok(next);
        }
        let stored = self.get_raw(&place)?.map(|b| f64::from_bits(u64_of(&b)));
        Ok(stored.filter(|n| *n >= 1.0).unwrap_or(1.0))
    }

    /// Writes everything. If that fails, the transaction is aborted.
    pub fn commit(&mut self, durable: bool) -> Result<(), Fail> {
        self.check(false)?;
        let written = self.write_all(durable);
        self.end(written.is_ok());
        written
    }

    fn write_all(&mut self, durable: bool) -> Result<(), Fail> {
        let inner = &mut *lock(&self.database.inner);
        let mut changes = Vec::new();
        for prefix in std::mem::take(&mut self.cleared) {
            let end = after(prefix.clone());
            changes.push(StoreChange::DeleteRange(prefix, end));
        }
        for (store, last) in std::mem::take(&mut self.cleared_large) {
            let end = key(b'v', store, &(last + 1).to_be_bytes());
            changes.push(StoreChange::DeleteRange(key(b'v', store, b""), end));
        }
        for id in std::mem::take(&mut self.dead) {
            drop_pieces(&mut changes, &id);
        }
        for staged in &self.staged {
            if staged.dropped {
                drop_pieces(&mut changes, &staged.id);
            }
            changes.push(StoreChange::Delete([b"p", &staged.id[..]].concat()));
        }
        for (k, v) in std::mem::take(&mut self.changes) {
            changes.push(match v {
                Some(v) => StoreChange::Put(k, v),
                None => StoreChange::Delete(k),
            });
        }
        let mut sizes = inner.sizes.clone();
        let mut sum = 0;
        for (&store, &grown) in self.grown.iter().filter(|(_, g)| **g != 0) {
            let size = sizes.entry(store).or_default();
            sum += grown;
            *size = size.saturating_add_signed(grown);
            let k = key(b'z', store, b"");
            if *size == 0 {
                sizes.remove(&store);
                changes.push(StoreChange::Delete(k));
            } else {
                changes.push(StoreChange::Put(k, size.to_be_bytes().to_vec()));
            }
        }
        if let Some((version, description)) = &self.meta {
            let data = [&version.to_be_bytes()[..], description.as_bytes()].concat();
            changes.push(StoreChange::Put(b"m".to_vec(), data));
        }
        // Other transactions and OPFS may have spent the room since put().
        // Charge the final record and index sizes only if the commit succeeds.
        if !changes.is_empty() {
            let mut usage = lock(&self.database.all.used);
            if sum > 0 && sum as u64 > self.quota.saturating_sub((*usage).unwrap_or_default()) {
                return Err(Fail::Full);
            }
            inner.store.commit(changes, durable)?;
            if let Some(used) = usage.as_mut() {
                *used = used.saturating_add_signed(sum);
            }
        }
        self.staged.clear();
        inner.sizes = sizes;
        if let Some((version, description)) = &self.meta {
            (inner.version, inner.description) = (*version, description.as_str().into());
        }
        Ok(())
    }

    /// Undoes everything.
    pub fn abort(&mut self) {
        if !self.over {
            self.end(false);
        }
    }

    fn end(&mut self, committed: bool) {
        self.over = true;
        self.changes = BTreeMap::new();
        let inner = &mut *lock(&self.database.inner);
        if !committed {
            let ids: Vec<_> = self.staged.drain(..).map(|s| s.id).collect();
            // If it fails, they go when the database is opened again.
            let _ = inner.drop_large(&ids);
        }
        inner.transactions.retain(|t| t.id != self.id);
        if self.is_upgrade() {
            // The request that has led to it is done as well.
            inner.requests.retain(|r| r.stage != Stage::Upgrading);
        }
        inner.sweep();
        inner.poke();
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        self.abort();
    }
}

fn damaged() -> Fail {
    Fail::Failed("a record is damaged".to_owned())
}

#[test]
fn a_transaction_cannot_spend_space_reserved_by_a_file() {
    use crate::own_files::FileDeed;

    let all = Databases::in_memory();
    let room = Room {
        total: 1024,
        changes: 4096,
    };
    let mut tx = Transaction::new(all.database("db").unwrap(), 1, true);
    tx.started = true;
    tx.put(1, b"a", vec![1; 600], &[], false, room).unwrap();
    let file = |deed, count, more| {
        let ask = FileAsk {
            deed,
            handle: 2,
            at: 0,
            count,
            path: "a".into(),
            more,
        };
        all.ask_files(ask, room.total, 2)
    };
    file(FileDeed::Find, 1, vec![]).unwrap();
    file(FileDeed::Open, 0, vec![]).unwrap();
    file(FileDeed::Write, 0, vec![2; 600]).unwrap();
    assert!(matches!(tx.commit(false), Err(Fail::Full)));
    let reserved = all.usage();
    file(FileDeed::Close, 0, vec![]).unwrap();
    assert_eq!(all.usage(), reserved);
}
