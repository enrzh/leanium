//! What script of one document or worker has to do with databases, without the script:
//! requests, connections and transactions by number, and all that `idb.rs` asks about them
//! as one kind of question ([`DatabaseAsk`]).
//!
//! A [`Desk`] answers on the spot. If the script runs in another process than the
//! databases, its end of the line is a [`DatabaseEnd`] that the host makes, and the host
//! has a [`DatabaseDesk`] where they are. Whoever asks there may have been taken over, so
//! nothing here relies on what is asked: numbers are looked up, and any bytes may stand
//! for a key.

use std::collections::HashMap;
use std::sync::Arc;

use crate::databases::{next_id, Databases, Detached, Entry, Fail, Handle, Progress, Room, Source, Transaction};
use crate::idb::key_length;
use crate::limits::JsLimits;
use crate::messages::{Mail, Mailbox};
use crate::own_files::{FileAsk, FileDeed, FileSaid, FILES};

/// Goes from the last record to the first one.
const REVERSE: u32 = 1;
/// One entry of an index for each key.
const UNIQUE: u32 = 2;
const VALUES: u32 = 4;
pub(crate) const COUNT: u32 = 8;
const PART: u32 = 16;
/// About what a row takes in memory. Script pays for that itself, but not if it is in
/// another process.
const ROW: usize = 48;
/// Bytes after which a scan with `PART` stops.
const PART_BYTES: usize = 1 << 20;
/// Bytes of events after which the rest waits for the next question.
const POLL_BYTES: usize = 4 << 20;

/// Files that one document or worker has open.
const MAX_FILES: usize = 512;

/// Longest [`DatabaseAsk::Describe`]. Everyone who opens the database gets a copy.
pub const MAX_DESCRIPTION: usize = 1 << 20;

/// A question of script to the databases of its origin. Numbers are those of earlier
/// answers.
#[derive(Clone, Debug, PartialEq)]
pub enum DatabaseAsk {
    /// Asks for a connection, 0 being the current version. Without a version, asks to delete
    /// the database. The answer is the number of the request.
    Open {
        /// Of the database.
        name: String,
        /// See above.
        version: Option<u64>,
    },
    /// What has happened since? The answer is [`DatabaseSaid::Events`].
    Poll,
    /// The event `versionchange` has fired for a connection.
    Acknowledge(u32),
    /// Script has closed a connection. What runs on it goes on to its end.
    Close(u32),
    /// Names and versions of all databases.
    Names,
    /// Bytes used, and how many there may be.
    Usage,
    /// The answer is the number of a transaction that waits for its turn.
    Begin {
        /// On which it is.
        connection: u32,
        /// The object stores.
        stores: Vec<u32>,
        /// Whether it changes them.
        writes: bool,
    },
    /// Stores a record.
    Put {
        /// Where.
        transaction: u32,
        /// The object store.
        store: u32,
        /// See `idb.rs`.
        key: Vec<u8>,
        /// The value.
        value: Vec<u8>,
        /// What it has in indexes.
        entries: Vec<Entry>,
        /// It must not exist.
        add: bool,
    },
    /// Adds a record to an index that is new.
    Index {
        /// Where.
        transaction: u32,
        /// The object store.
        store: u32,
        /// Of the record.
        key: Vec<u8>,
        /// What it has there.
        entries: Vec<Entry>,
    },
    /// Deletes the records from `start` to before `end`.
    Delete {
        /// Where.
        transaction: u32,
        /// The object store.
        store: u32,
        /// See above.
        start: Vec<u8>,
        /// See above.
        end: Vec<u8>,
    },
    /// Deletes all records, or with `forever` the store itself.
    Clear {
        /// Where.
        transaction: u32,
        /// The object store.
        store: u32,
        /// Those it has.
        indexes: Vec<u32>,
        /// See above.
        forever: bool,
    },
    /// Deletes an index.
    DropIndex {
        /// Where.
        transaction: u32,
        /// Which.
        index: u32,
    },
    /// Reads or sets the next number of a key generator.
    Generator {
        /// Where.
        transaction: u32,
        /// The object store.
        store: u32,
        /// To be set.
        next: Option<f64>,
    },
    /// What the next connection gets as a description.
    Describe {
        /// One that changes the version.
        transaction: u32,
        /// Only the prelude knows more of it.
        text: String,
    },
    /// Goes through the records of a store or, unless `index` is 0, the entries of an
    /// index. See `idbScan`.
    Scan {
        /// Where.
        transaction: u32,
        /// The object store.
        store: u32,
        /// See above.
        index: u32,
        /// The first key.
        start: Vec<u8>,
        /// The first one after the last.
        end: Vec<u8>,
        /// See `idbScan`.
        flags: u32,
        /// Most rows.
        limit: u32,
    },
    /// Ends a transaction, whose changes are made then.
    Commit {
        /// Which.
        transaction: u32,
        /// They have to be on the disk.
        durable: bool,
    },
    /// Ends a transaction without a trace.
    Abort(u32),
    /// Several [`DatabaseAsk::Put`], one after the other up to the first that fails.
    Many(Vec<DatabaseAsk>),
    /// The page is frozen: takes the connections out that do nothing.
    Detach,
    /// It goes on: puts them back.
    Attach,
    /// Something about the files that pages keep for themselves.
    File(FileAsk),
}

/// An answer to a [`DatabaseAsk`].
#[derive(Clone, Debug, PartialEq)]
pub enum DatabaseSaid {
    /// It is done.
    Nothing,
    /// The number of a request or a transaction.
    Number(u32),
    /// The next number of a generator, or how many records there are.
    Amount(f64),
    /// See [`DatabaseAsk::Names`].
    Names(Vec<(String, u64)>),
    /// See [`DatabaseAsk::Usage`].
    Usage(u64, u64),
    /// Keys, those of an index entry followed by the primary one, and values.
    Rows(Vec<(Vec<u8>, Option<Vec<u8>>)>),
    /// See [`DatabaseAsk::Poll`].
    Events(Vec<DatabaseEvent>),
    /// Of a file.
    Bytes(Vec<u8>),
}

/// Something that has happened to a request, a connection or a transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DatabaseEvent {
    /// Others do not close their connections to this version.
    Blocked {
        /// The request.
        request: u32,
        /// See above.
        version: u64,
    },
    /// A request has failed.
    Failed {
        /// The request.
        request: u32,
        /// Of the `DOMException`.
        name: String,
        /// For the developer.
        why: String,
    },
    /// The database is deleted.
    Deleted {
        /// The request.
        request: u32,
        /// It had this one.
        version: u64,
    },
    /// There is a connection.
    Opened {
        /// The request.
        request: u32,
        /// Its number.
        connection: u32,
        /// Of the database.
        version: u64,
        /// See [`DatabaseAsk::Describe`].
        description: String,
        /// The old version, and the transaction that changes it.
        upgrade: Option<(u64, u32)>,
    },
    /// The event `versionchange`.
    Change {
        /// The connection.
        connection: u32,
        /// The version it has.
        old: u64,
        /// The one that it is to have, 0 if it is to be deleted.
        new: u64,
    },
    /// This transaction may start.
    Start(u32),
    /// This connection could not be put back.
    Lost(u32),
}

/// Why something could not be done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DatabaseFail {
    /// Another record is in the way.
    Constraint(String),
    /// There is no more space.
    Full,
    /// Anything else.
    Failed(String),
    /// The transaction is over.
    Gone,
    /// The connection is closed.
    Closed,
    /// Too many requests and transactions wait.
    TooMany,
    /// A `DOMException` with this name and text.
    Named(String, String),
}

impl From<Fail> for DatabaseFail {
    fn from(fail: Fail) -> DatabaseFail {
        match fail {
            Fail::Constraint(why) => DatabaseFail::Constraint(why.to_owned()),
            Fail::Full => DatabaseFail::Full,
            Fail::Failed(why) => DatabaseFail::Failed(why),
            Fail::Gone => DatabaseFail::Gone,
            Fail::Named(name, why) => DatabaseFail::Named(name.to_owned(), why.to_owned()),
        }
    }
}

/// What comes of a question.
pub type DatabaseAnswer = Result<DatabaseSaid, DatabaseFail>;

/// The way to databases that another process has, see [`Databases::elsewhere`].
pub trait DatabaseLine: Send + Sync {
    /// Someone begins to use them. `ring` is to be called, on any thread, when it is time for
    /// a [`DatabaseAsk::Poll`]: once at least after something has happened.
    fn begin(&self, ring: Arc<dyn Fn() + Send + Sync>) -> Option<Box<dyn DatabaseEnd>>;
}

/// The end of someone who uses them. When it is dropped, what is not over is undone.
pub trait DatabaseEnd: Send {
    /// Asks, and waits for the answer.
    fn ask(&mut self, ask: DatabaseAsk) -> DatabaseAnswer;
}

/// See the module.
pub(crate) struct Desk {
    all: Arc<Databases>,
    limits: JsLimits,
    /// What a row of an answer counts, beside its bytes.
    row: usize,
    requests: Vec<(u32, Handle)>,
    connections: HashMap<u32, Handle>,
    transactions: HashMap<u32, Transaction>,
    /// The sum of what those hold.
    held: usize,
    /// Connections that are taken out while the page is frozen.
    detached: HashMap<u32, Detached>,
    /// Those that could not come back, until script is told.
    lost: Vec<u32>,
    /// Files that it has open.
    files: Vec<u32>,
    /// It has asked for some.
    uses_files: bool,
}

impl Desk {
    pub fn new(all: Arc<Databases>, limits: JsLimits) -> Desk {
        Desk {
            all,
            limits,
            row: 0,
            requests: Vec::new(),
            connections: HashMap::new(),
            transactions: HashMap::new(),
            held: 0,
            detached: HashMap::new(),
            lost: Vec::new(),
            files: Vec::new(),
            uses_files: false,
        }
    }

    /// Does what is asked. `mail` hears when something has happened.
    pub fn ask(&mut self, mail: &Arc<Mailbox>, ask: DatabaseAsk) -> DatabaseAnswer {
        let done = |()| DatabaseSaid::Nothing;
        Ok(match ask {
            DatabaseAsk::Open { name, version } => {
                self.has_place()?;
                if name == FILES {
                    return Err(DatabaseFail::Failed("there can be no database with this name".to_owned()));
                }
                let database = self.all.database(&name)?;
                let id = database.request(version, mail);
                self.requests.push((id, database));
                DatabaseSaid::Number(id)
            }
            DatabaseAsk::Poll => DatabaseSaid::Events(self.poll(mail)),
            DatabaseAsk::Acknowledge(id) => {
                if let Some(database) = self.connections.get(&id) {
                    database.acknowledge(id);
                }
                DatabaseSaid::Nothing
            }
            DatabaseAsk::Close(id) => {
                self.detached.remove(&id);
                if let Some(database) = self.connections.remove(&id) {
                    database.close(id);
                }
                DatabaseSaid::Nothing
            }
            DatabaseAsk::Names => DatabaseSaid::Names(self.all.list()?),
            DatabaseAsk::Usage => DatabaseSaid::Usage(self.all.usage(), self.room().total),
            DatabaseAsk::Begin { connection, stores, writes } => {
                self.has_place()?;
                if self.detached.contains_key(&connection) {
                    // The host runs script of a frozen page.
                    self.attach(mail);
                }
                let database = self.connections.get(&connection).ok_or(DatabaseFail::Closed)?;
                let t = database.begin(connection, stores, writes, mail);
                let id = t.id();
                self.held += t.held();
                self.transactions.insert(id, t);
                DatabaseSaid::Number(id)
            }
            DatabaseAsk::Put { transaction, store, key, value, entries, add } => {
                if value.len() > self.limits.database_value {
                    return Err(DatabaseFail::Full);
                }
                self.with(transaction, |t, room| t.put(store, &key, value, &entries, add, room)).map(done)?
            }
            DatabaseAsk::Index { transaction, store, key, entries } => {
                self.with(transaction, |t, room| t.add_entries(store, &key, &entries, room)).map(done)?
            }
            DatabaseAsk::Delete { transaction, store, start, end } => {
                self.with(transaction, |t, room| t.delete(store, (&start, &end), room)).map(done)?
            }
            DatabaseAsk::Clear { transaction, store, indexes, forever } => {
                let clear = |t: &mut Transaction, _| if forever { t.drop_store(store, &indexes) } else { t.clear(store, &indexes) };
                self.with(transaction, clear).map(done)?
            }
            DatabaseAsk::DropIndex { transaction, index } => self.with(transaction, |t, _| t.drop_index(index)).map(done)?,
            DatabaseAsk::Generator { transaction, store, next } => {
                DatabaseSaid::Amount(self.with(transaction, |t, room| t.generator(store, next, room))?)
            }
            DatabaseAsk::Describe { transaction, text } => {
                if text.len() > MAX_DESCRIPTION {
                    return Err(DatabaseFail::Full);
                }
                let describe = |t: &mut Transaction, _| {
                    if let Some((_, description)) = &mut t.meta {
                        *description = text;
                    }
                    Ok(())
                };
                self.with(transaction, describe).map(done)?
            }
            DatabaseAsk::Scan { transaction, store, index, start, end, flags, limit } => {
                let (most, row) = (self.limits.string.max(1 << 20), self.row);
                self.with(transaction, |t, _| scan(t, (store, index), (start, end), flags, limit as usize, (most, row)))?
            }
            DatabaseAsk::Commit { transaction, durable } => {
                let result = self.with(transaction, |t, _| t.commit(durable));
                self.end(transaction);
                result.map(done)?
            }
            DatabaseAsk::Abort(id) => {
                self.end(id);
                DatabaseSaid::Nothing
            }
            DatabaseAsk::Many(all) => {
                for ask in all {
                    self.ask(mail, ask)?;
                }
                DatabaseSaid::Nothing
            }
            DatabaseAsk::Detach => {
                self.detach();
                DatabaseSaid::Nothing
            }
            DatabaseAsk::Attach => {
                self.attach(mail);
                DatabaseSaid::Nothing
            }
            DatabaseAsk::File(ask) => self.file(ask)?,
        })
    }

    fn file(&mut self, ask: FileAsk) -> DatabaseAnswer {
        self.uses_files = true;
        let (deed, handle) = (ask.deed, ask.handle);
        let mut number = 0;
        match deed {
            FileDeed::Open if self.files.len() >= MAX_FILES => return Err(DatabaseFail::TooMany),
            FileDeed::Open => number = next_id(),
            // The numbers of others are there, too.
            _ if handle != 0 && !self.files.contains(&handle) => return Err(Fail::Named("InvalidStateError", "the file is closed").into()),
            _ => {}
        }
        let said = self.all.ask_files(ask, self.room().total, number);
        if matches!(deed, FileDeed::Close | FileDeed::Drop) {
            self.files.retain(|own| *own != handle);
        }
        Ok(match said? {
            FileSaid::Nothing => DatabaseSaid::Nothing,
            FileSaid::Handle(number) => {
                self.files.push(number);
                DatabaseSaid::Number(number)
            }
            FileSaid::Size(size) => DatabaseSaid::Amount(size as f64),
            FileSaid::Names(names) => DatabaseSaid::Names(names),
            FileSaid::Stat(size, time) => DatabaseSaid::Usage(size, time),
            FileSaid::Bytes(bytes) => DatabaseSaid::Bytes(bytes),
        })
    }

    fn has_place(&self) -> Result<(), DatabaseFail> {
        let is_full = self.requests.len() + self.transactions.len() >= self.limits.timers || self.connections.len() >= self.limits.timers;
        if is_full { Err(DatabaseFail::TooMany) } else { Ok(()) }
    }

    fn room(&self) -> Room {
        let total = if self.all.is_in_memory() { self.limits.databases_in_memory } else { self.limits.databases };
        Room { total: total as u64, changes: self.limits.transaction }
    }

    fn with<R>(&mut self, id: u32, f: impl FnOnce(&mut Transaction, Room) -> Result<R, Fail>) -> Result<R, Fail> {
        let room = self.room();
        let t = self.transactions.get_mut(&id).ok_or(Fail::Gone)?;
        let before = t.held();
        let done = f(t, room);
        self.held = (self.held + t.held()).saturating_sub(before);
        done
    }

    /// Forgets a transaction, which ends it.
    fn end(&mut self, id: u32) {
        if let Some(t) = self.transactions.remove(&id) {
            self.held = self.held.saturating_sub(t.held());
        }
    }

    fn poll(&mut self, mail: &Arc<Mailbox>) -> Vec<DatabaseEvent> {
        let mut events = Vec::new();
        let requests = std::mem::take(&mut self.requests);
        let (mut bytes, mut rest) = (0, false);
        for (request, database) in requests {
            if bytes > POLL_BYTES {
                self.requests.push((request, database));
                rest = true;
                continue;
            }
            events.push(match database.go_on(request) {
                Progress::Wait => {
                    self.requests.push((request, database));
                    continue;
                }
                Progress::Blocked(version) => {
                    self.requests.push((request, database));
                    DatabaseEvent::Blocked { request, version }
                }
                Progress::TooLow(version) => {
                    let why = format!("the database has version {version} already");
                    DatabaseEvent::Failed { request, name: "VersionError".into(), why }
                }
                Progress::Failed(fail) => {
                    let (name, why) = match fail {
                        Fail::Full => ("QuotaExceededError", "there is no space left".to_owned()),
                        Fail::Failed(why) => ("UnknownError", why),
                        _ => ("UnknownError", "the database cannot be opened".to_owned()),
                    };
                    DatabaseEvent::Failed { request, name: name.into(), why }
                }
                Progress::Deleted(version) => DatabaseEvent::Deleted { request, version },
                Progress::Open(opened) => {
                    self.connections.insert(opened.connection, database);
                    let upgrade = opened.upgrade.map(|(old, transaction)| {
                        let id = transaction.id();
                        self.held += transaction.held();
                        self.transactions.insert(id, *transaction);
                        (old, id)
                    });
                    bytes += opened.description.len();
                    DatabaseEvent::Opened {
                        request,
                        connection: opened.connection,
                        version: opened.version,
                        description: opened.description.to_string(),
                        upgrade,
                    }
                }
            });
        }
        if rest {
            mail.push(Mail::Database);
        }
        events.extend(self.lost.drain(..).map(DatabaseEvent::Lost));
        let mut connections: Vec<_> = self.connections.iter().collect();
        connections.sort_unstable_by_key(|(id, _)| **id);
        for (&connection, database) in connections {
            if let Some((old, new)) = database.take_notice(connection) {
                events.push(DatabaseEvent::Change { connection, old, new });
            }
        }
        let mut waiting: Vec<_> = self.transactions.values_mut().filter(|t| t.may_go()).collect();
        waiting.sort_unstable_by_key(|t| t.id());
        for t in waiting {
            t.started = true;
            events.push(DatabaseEvent::Start(t.id()));
        }
        events
    }

    /// Takes the connections out that do nothing, as script cannot answer a
    /// `versionchange` event for now and would keep others waiting.
    fn detach(&mut self) {
        let detached = &mut self.detached;
        self.connections.retain(|&id, database| {
            let gone = database.detach(id);
            let stays = gone.is_none();
            detached.extend(gone.map(|gone| (id, gone)));
            stays
        });
    }

    /// Puts them back. Script gets the event `close` for each that is lost, as
    /// the database was changed or deleted meanwhile.
    fn attach(&mut self, mail: &Arc<Mailbox>) {
        for (id, gone) in std::mem::take(&mut self.detached) {
            match gone.attach(id, mail) {
                Some(database) => {
                    self.connections.insert(id, database);
                }
                None => self.lost.push(id),
            }
        }
        if !self.lost.is_empty() {
            mail.push(Mail::Database);
        }
    }
}

impl Drop for Desk {
    /// Ends everything, as the document goes away.
    fn drop(&mut self) {
        // Aborted before anyone hears that the connection is gone.
        self.transactions.clear();
        for (id, database) in self.connections.drain() {
            database.close(id);
        }
        for (id, database) in self.requests.drain(..) {
            database.withdraw(id);
        }
        for number in self.files.drain(..) {
            self.all.drop_file(number);
        }
    }
}

/// See [`DatabaseAsk::Scan`]. An answer has at most about `most` bytes, where each row
/// counts `row` more than it has.
fn scan(
    t: &mut Transaction,
    (store, index): (u32, u32),
    (start, end): (Vec<u8>, Vec<u8>),
    flags: u32,
    limit: usize,
    (most, row): (usize, usize),
) -> Result<DatabaseSaid, Fail> {
    let (reverse, unique) = (flags & REVERSE != 0, flags & UNIQUE != 0 && index != 0);
    let (values, count, part) = (flags & VALUES != 0, flags & COUNT != 0, flags & PART != 0);
    let source = if index == 0 { Source::Store(store) } else { Source::Index(index) };
    let mut rows: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
    let mut number = 0;
    let mut bytes = 0;
    if unique {
        // One entry for each key: the first, in both directions.
        let (mut start, mut end) = (start, end);
        while rows.len() < limit {
            let mut key: Option<Vec<u8>> = None;
            t.scan(source, (&start, &end), reverse, false, true, &mut |k, _| {
                key = Some(k.to_vec());
                Ok(false)
            })?;
            let Some(mut entry) = key else { break };
            let length = key_length(&entry);
            let past = [&entry[..length], &[0xFF]].concat();
            if reverse {
                let own = entry[..length].to_vec();
                t.scan(source, (&own, &past), false, false, true, &mut |k, _| {
                    entry = k.to_vec();
                    Ok(false)
                })?;
                end = own;
            } else {
                start = past;
            }
            bytes += entry.len() + row;
            rows.push((entry, None));
            if bytes > most {
                return Err(Fail::Full);
            }
        }
    } else {
        let own_values = values && index == 0;
        let few = limit <= 2;
        t.scan(source, (&start, &end), reverse, own_values, few, &mut |k, v| {
            number += 1;
            if !count {
                bytes += k.len() + v.as_ref().map_or(0, Vec::len) + row;
                rows.push((k.to_vec(), v));
                // As many as the page can take, in any case.
                if bytes > most {
                    return Err(Fail::Full);
                }
            }
            Ok(number < limit && !(part && bytes > PART_BYTES))
        })?;
    }
    if count {
        return Ok(DatabaseSaid::Amount(number as f64));
    }
    if values && index != 0 {
        for (k, v) in &mut rows {
            *v = t.get(store, &k[key_length(k)..])?;
            bytes += v.as_ref().map_or(0, Vec::len);
            if bytes > most {
                return Err(Fail::Full);
            }
        }
    }
    Ok(DatabaseSaid::Rows(rows))
}

/// For a host whose script runs in another process: one that uses databases there. When
/// it is dropped, what is not over is undone.
pub struct DatabaseDesk {
    desk: Desk,
    mail: Arc<Mailbox>,
}

impl std::fmt::Debug for DatabaseDesk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DatabaseDesk").finish_non_exhaustive()
    }
}

impl DatabaseDesk {
    /// `ring` is called when something has happened for which there should be a
    /// [`DatabaseAsk::Poll`]: often, on any thread, and with a lock held, so it must not come
    /// back here or wait.
    pub fn new(all: &Arc<Databases>, limits: JsLimits, ring: impl Fn() + Send + Sync + 'static) -> DatabaseDesk {
        let mail = Arc::new(Mailbox::default());
        let notes = Arc::downgrade(&mail);
        mail.set_waker(Some(Arc::new(move || {
            // Nobody reads them: that there was one is all.
            if let Some(mail) = notes.upgrade() {
                mail.clear();
            }
            ring();
        })));
        let mut desk = Desk::new(all.clone(), limits);
        desk.row = ROW;
        DatabaseDesk { desk, mail }
    }

    /// Does what is asked.
    pub fn ask(&mut self, ask: DatabaseAsk) -> DatabaseAnswer {
        self.desk.ask(&self.mail, ask)
    }

    /// Requests, connections and transactions that are there.
    pub fn waiting(&self) -> usize {
        self.desk.requests.len() + self.desk.connections.len() + self.desk.detached.len() + self.desk.transactions.len() + self.desk.files.len()
    }

    /// Bytes of changes that wait in memory for the end of their transactions.
    pub fn held(&self) -> usize {
        self.desk.held
    }

    /// Whether it uses files that pages keep for themselves. They count as one of its
    /// [`databases`](Self::databases).
    pub fn has_files(&self) -> bool {
        self.desk.uses_files
    }

    /// Whose databases it uses, as a number: another desk with the same one has the same.
    pub fn whose(&self) -> usize {
        Arc::as_ptr(&self.desk.all) as usize
    }

    /// The databases that it keeps open or may open again, with that number; some more than
    /// once.
    pub fn databases(&self) -> impl Iterator<Item = (usize, &str)> {
        let desk = &self.desk;
        let open = desk.requests.iter().map(|(_, d)| d).chain(desk.connections.values());
        open.map(Handle::place).chain(desk.detached.values().map(Detached::place)).chain(desk.transactions.values().map(Transaction::place)).chain(desk.uses_files.then(|| (self.whose(), FILES)))
    }
}
