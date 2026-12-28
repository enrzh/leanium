//! Databases of a page process, which are at the browser: questions and answers of
//! `lean_js::DatabaseAsk` as bytes, for `lean_ipc::store::Query`, and the two ends of
//! the line.
//!
//! The browser believes nothing of a question. Numbers in it are looked up among those of
//! the same [`Desk`](lean_ipc::store::Keep::Desk), keys may be any bytes, and what the
//! browser holds in memory for a process is limited for all its desks together: one
//! question, one answer, the changes of transactions that are not over, [`MAX_WAITING`]
//! requests, connections and transactions, and [`MAX_OPEN`] databases. For questions, answers
//! and changes there is a limit for all processes, too; who finds no room gets the failure of
//! a full disk.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, LazyLock};

use lean_ipc::still::Down;
use lean_ipc::store::{Note, MAX_QUERY};
use lean_ipc::wire::{Fault, Reader, Writer};
use lean_js::{DatabaseAnswer, DatabaseAsk, DatabaseDesk, DatabaseEnd, DatabaseEntry, DatabaseEvent, DatabaseFail, DatabaseLine, DatabaseSaid, Databases, FileAsk, FileDeed, JsLimits, MAX_DESCRIPTION};
use lean_net::Profile;

use super::keep;
use super::keeper::{answer, Tell};
use super::{Share, Taken};

/// Longest name of a database, in bytes. Requests wait with them.
const MAX_NAME: usize = 4 << 10;
/// Longest path of a file that pages keep for themselves, in bytes.
const MAX_PATH: usize = 4 << 10;
/// Object stores of a transaction, or indexes that are cleared at once.
const MAX_STORES: usize = 2000;
/// Entries that a record has in indexes.
const MAX_ENTRIES: usize = 500_000;
/// Records that the process collects before it hands them over, so that not each of many small
/// ones waits for an answer, and how many bytes they have.
const MOST_COLLECTED: usize = 128;
const COLLECTED_BYTES: usize = 256 << 10;
/// Requests, connections and transactions of a process at a time.
const MAX_WAITING: usize = 50_000;
/// Documents and workers of a process that use databases at a time.
const MAX_DESKS: usize = 1024;
/// Databases that a process uses at a time. The keys of each are in memory.
const MAX_OPEN: usize = 64;
/// Orders that wait for the thread of a process. Then the one that reads from the process
/// waits, too, and so does the process.
pub(super) const MAX_ORDERS: usize = 1000;
/// Questions and answers up to this size always find room.
const SMALL: usize = 1 << 20;
/// What a longer question gets at a time, as nobody knows how long it will be.
const STEP: usize = 4 << 20;
/// Bytes of longer ones that all processes may have under way together.
const MAX_LONG: usize = 6 * MAX_QUERY;
/// Bytes of changes that are not made yet, of all processes together. One may have those of
/// one transaction.
const MAX_ALL_HELD: usize = 512 << 20;

static LONG: LazyLock<Share> = LazyLock::new(|| Share::new(MAX_LONG));
static ALL_HELD: AtomicUsize = AtomicUsize::new(0);

/// Gives a question that has got so long the room that it needs besides what it has. `false`
/// if there is none.
pub(super) fn room_for_question(length: usize, has: &mut Vec<Taken>) -> bool {
    grow(&LONG, length, has)
}

fn grow(all: &Share, length: usize, has: &mut Vec<Taken>) -> bool {
    while length > SMALL + has.len() * STEP {
        let Some(more) = all.take(STEP) else { return false };
        has.push(more);
    }
    true
}

// ----- in the page process -----

/// The databases of a document, at the browser. `None` if that does not know it.
pub(crate) fn elsewhere(document: Option<u32>) -> Arc<Databases> {
    Databases::elsewhere(Arc::new(Far(document)))
}

struct Far(Option<u32>);

impl DatabaseLine for Far {
    fn begin(&self, ring: Arc<dyn Fn() + Send + Sync>) -> Option<Box<dyn DatabaseEnd>> {
        let rung = Arc::new(AtomicBool::new(true));
        let bell = rung.clone();
        let ring = Arc::new(move || {
            bell.store(true, Ordering::Release);
            ring();
        });
        Some(Box::new(End { line: Line(keep::begin_desk(self.0?, ring)?), collected: Collected::default(), rung }))
    }
}

struct End {
    line: Line,
    collected: Collected,
    /// Something has happened since it was asked for last. Script looks after each request.
    rung: Arc<AtomicBool>,
}

impl DatabaseEnd for End {
    fn ask(&mut self, ask: DatabaseAsk) -> DatabaseAnswer {
        let is_poll = matches!(ask, DatabaseAsk::Poll);
        // Before it is asked: what comes after that rings again.
        if is_poll && !self.rung.swap(false, Ordering::AcqRel) {
            return Ok(DatabaseSaid::Events(Vec::new()));
        }
        let said = self.collected.ask(ask, &mut |ask| self.line.ask(ask));
        if is_poll && !matches!(&said, Ok(DatabaseSaid::Events(events)) if events.is_empty()) {
            // There may be more than what fits in one answer.
            self.rung.store(true, Ordering::Release);
        }
        said
    }
}

/// Records of one transaction that the browser does not have yet. Only those of which nothing
/// can go wrong but that there is no room: then the transaction ends without a trace, and who
/// asks for more of it, or for its end, hears why.
#[derive(Default)]
pub(super) struct Collected {
    of: u32,
    puts: Vec<DatabaseAsk>,
    bytes: usize,
    failed: HashMap<u32, DatabaseFail>,
}

impl Collected {
    pub(super) fn ask(&mut self, ask: DatabaseAsk, line: &mut dyn FnMut(DatabaseAsk) -> DatabaseAnswer) -> DatabaseAnswer {
        let small = match &ask {
            DatabaseAsk::Put { transaction, key, value, entries, add: false, .. } if !entries.iter().any(|e| e.unique) => {
                Some((*transaction, value.len().saturating_add(size(key, entries)))).filter(|s| s.1 < COLLECTED_BYTES)
            }
            _ => None,
        };
        if small.is_none_or(|(of, _)| of != self.of) {
            self.hand_over(line);
        }
        let of = match &ask {
            DatabaseAsk::Put { transaction, .. }
            | DatabaseAsk::Index { transaction, .. }
            | DatabaseAsk::Delete { transaction, .. }
            | DatabaseAsk::Clear { transaction, .. }
            | DatabaseAsk::DropIndex { transaction, .. }
            | DatabaseAsk::Generator { transaction, .. }
            | DatabaseAsk::Describe { transaction, .. }
            | DatabaseAsk::Scan { transaction, .. }
            | DatabaseAsk::Commit { transaction, .. }
            | DatabaseAsk::Abort(transaction) => Some(*transaction),
            _ => None,
        };
        if let Some((of, why)) = of.and_then(|of| Some((of, self.failed.get(&of)?.clone()))) {
            let is_abort = matches!(ask, DatabaseAsk::Abort(_));
            if is_abort || matches!(ask, DatabaseAsk::Commit { .. }) {
                self.failed.remove(&of);
                let said = line(DatabaseAsk::Abort(of));
                return if is_abort { said } else { Err(why) };
            }
            return Err(why);
        }
        let Some((of, bytes)) = small else { return line(ask) };
        self.of = of;
        self.bytes += bytes;
        self.puts.push(ask);
        if self.puts.len() >= MOST_COLLECTED || self.bytes >= COLLECTED_BYTES {
            self.hand_over(line);
        }
        self.failed.get(&of).map_or(Ok(DatabaseSaid::Nothing), |why| Err(why.clone()))
    }

    fn hand_over(&mut self, line: &mut dyn FnMut(DatabaseAsk) -> DatabaseAnswer) {
        self.bytes = 0;
        let mut puts = std::mem::take(&mut self.puts);
        let ask = if puts.len() > 1 { DatabaseAsk::Many(puts) } else { let Some(one) = puts.pop() else { return }; one };
        if let Err(why) = line(ask) {
            self.failed.insert(self.of, why);
        }
    }
}

struct Line(u64);

impl Line {
    fn ask(&mut self, ask: DatabaseAsk) -> DatabaseAnswer {
        let Some(question) = pack(&ask) else { return Err(DatabaseFail::Full) };
        drop(ask);
        let gone = || DatabaseFail::Failed("the databases are gone".to_owned());
        let answer = keep::query(self.0, &question).ok_or_else(gone)?;
        unpack_answer(&answer).unwrap_or_else(|_| Err(gone()))
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        keep::end_desk(self.0);
    }
}

// ----- in the browser -----

/// Something for the thread that has the databases.
pub(super) enum Order {
    /// Someone begins: a number, whose databases these are, and the site they are for.
    Begin(u64, Box<(Profile, String, String)>),
    /// The number of a question, of who asks it, and what: `None` if there was no room for
    /// it. Then the room that it has.
    Ask(u64, u64, Option<DatabaseAsk>, Vec<Taken>),
    /// This one is gone.
    Leave(u64),
}

/// Bytes of changes of one process, as they count for all.
struct Held {
    all: &'static AtomicUsize,
    own: usize,
}

impl Held {
    /// Whether there may be so many more, which count from now on.
    fn reserve(&mut self, more: usize) -> bool {
        let sum = |all: usize| all.checked_add(more).filter(|sum| *sum <= MAX_ALL_HELD);
        let fits = self.all.fetch_update(Ordering::AcqRel, Ordering::Acquire, sum).is_ok();
        if fits {
            self.own += more;
        }
        fits
    }

    /// There are so many.
    fn set(&mut self, now: usize) {
        if now > self.own {
            self.all.fetch_add(now - self.own, Ordering::AcqRel);
        } else {
            self.all.fetch_sub(self.own - now, Ordering::AcqRel);
        }
        self.own = now;
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.set(0);
    }
}

type Desks = HashMap<u64, (DatabaseDesk, Arc<AtomicBool>)>;

/// The thread. When nothing more can come, it does what has come, and undoes what is not
/// over. `busy` is set for as long as a question is not answered.
pub(super) fn work(orders: &mpsc::Receiver<Order>, busy: &AtomicBool, tell: &Tell) {
    let mut desks = Desks::new();
    let mut held = Held { all: &ALL_HELD, own: 0 };
    while let Ok(order) = orders.recv() {
        match order {
            Order::Begin(id, whose) => {
                if desks.len() >= MAX_DESKS || desks.contains_key(&id) {
                    continue;
                }
                let (profile, origin, site) = *whose;
                let rung = Arc::new(AtomicBool::new(false));
                let (tell, bell) = (tell.clone(), rung.clone());
                // Urgent, so this does not wait; and only once until there is a poll.
                let ring = move || {
                    if !bell.swap(true, Ordering::AcqRel) {
                        tell(id, Down::Note(Note::Poll));
                    }
                };
                let all = crate::databases::of(&profile, &origin, &site);
                desks.insert(id, (DatabaseDesk::new(&all, JsLimits::default(), ring), rung));
            }
            Order::Ask(about, id, ask, taken) => {
                // What has happened is said only once, so that has to get there. It is short.
                let is_poll = matches!(ask, Some(DatabaseAsk::Poll));
                let said = ask.ok_or(DatabaseFail::Full).and_then(|ask| {
                    room_for(id, &ask, &desks, &mut held)?;
                    let (desk, rung) = desks.get_mut(&id).ok_or_else(|| DatabaseFail::Failed("there are no databases here".to_owned()))?;
                    if matches!(ask, DatabaseAsk::Poll) {
                        // Before it is looked at: what comes after that rings again.
                        rung.store(false, Ordering::Release);
                    }
                    desk.ask(ask)
                });
                drop(taken);
                held.set(desks.values().map(|(desk, _)| desk.held()).sum());
                let mut bytes = pack_answer(&said);
                drop(said);
                // Until the process has taken it.
                let carried = LONG.take(bytes.len());
                if carried.is_none() && bytes.len() > SMALL && !is_poll {
                    bytes = pack_answer(&Err(DatabaseFail::Full));
                }
                busy.store(false, Ordering::Release);
                // If nobody is there any more, what was asked before still counts.
                answer(tell, about, &bytes);
            }
            Order::Leave(id) => {
                desks.remove(&id);
                held.set(desks.values().map(|(desk, _)| desk.held()).sum());
            }
        }
    }
}

/// Whether the process may have more, for the desk with this number.
fn room_for(id: u64, ask: &DatabaseAsk, desks: &Desks, all: &mut Held) -> Result<(), DatabaseFail> {
    if matches!(ask, DatabaseAsk::Open { .. } | DatabaseAsk::Begin { .. } | DatabaseAsk::File(FileAsk { deed: FileDeed::Open, .. })) {
        let waiting: usize = desks.values().map(|(desk, _)| desk.waiting()).sum();
        if waiting >= MAX_WAITING {
            return Err(DatabaseFail::TooMany);
        }
    }
    let opens = match ask {
        DatabaseAsk::Open { name, .. } => Some(Some(name.as_str())),
        // They are in one of their own.
        DatabaseAsk::File(_) if desks.get(&id).is_some_and(|(desk, _)| !desk.has_files()) => {
            Some(None)
        }
        _ => None,
    };
    let record = |ask: &DatabaseAsk| match ask {
        DatabaseAsk::Put { key, value, entries, .. } => value.len().saturating_add(size(key, entries)),
        _ => 0,
    };
    let more = match ask {
        DatabaseAsk::Many(all) => all.iter().map(record).fold(0, usize::saturating_add),
        _ if opens.is_some() => {
            let open: HashSet<(usize, Option<&str>)> = desks.values().flat_map(|(desk, _)| desk.databases()).collect();
            let is_open = desks.get(&id).is_some_and(|(desk, _)| open.contains(&(desk.whose(), opens.unwrap_or_default())));
            return if is_open || open.len() < MAX_OPEN { Ok(()) } else { Err(DatabaseFail::TooMany) };
        }
        DatabaseAsk::Begin { stores, .. } => 4 * stores.len(),
        DatabaseAsk::Put { .. } => record(ask),
        DatabaseAsk::Index { key, entries, .. } => size(key, entries),
        DatabaseAsk::Describe { text, .. } => text.len(),
        DatabaseAsk::Generator { .. } => 64,
        // These give room, or need none for long.
        _ => return Ok(()),
    };
    let held: usize = desks.values().map(|(desk, _)| desk.held()).sum();
    let fits = held.saturating_add(more) <= JsLimits::default().transaction && all.reserve(more);
    if fits { Ok(()) } else { Err(DatabaseFail::Full) }
}

/// What a record holds aside from its value. Its key is in each of its entries again.
fn size(key: &[u8], entries: &[DatabaseEntry]) -> usize {
    let own: usize = entries.iter().map(|e| e.key.len() + 64).sum();
    own.saturating_add(key.len().saturating_mul(entries.len() + 1))
}

// ----- questions -----

fn numbers(to: &mut Writer, all: &[u32]) {
    to.list(all, |to, n| to.u32(*n));
}

fn write_entries(to: &mut Writer, all: &[DatabaseEntry]) {
    to.list(all, |to, e| {
        to.u32(e.index);
        to.bool(e.unique);
        to.bytes(&e.key);
    });
}

/// A question as bytes, `None` if it is larger than the browser takes.
pub(super) fn pack(ask: &DatabaseAsk) -> Option<Vec<u8>> {
    let fits = match ask {
        DatabaseAsk::Open { name, .. } => name.len() <= MAX_NAME,
        DatabaseAsk::Begin { stores: all, .. } | DatabaseAsk::Clear { indexes: all, .. } => all.len() <= MAX_STORES,
        DatabaseAsk::Put { value, entries, .. } => value.len() < MAX_QUERY && entries.len() <= MAX_ENTRIES,
        DatabaseAsk::Index { entries, .. } => entries.len() <= MAX_ENTRIES,
        DatabaseAsk::Describe { text, .. } => text.len() <= MAX_DESCRIPTION,
        DatabaseAsk::File(ask) => ask.path.len() <= MAX_PATH && ask.more.len() < MAX_QUERY,
        _ => true,
    };
    if !fits {
        return None;
    }
    let mut to = Writer::default();
    let (kind, number) = match ask {
        DatabaseAsk::Open { .. } => (0, 0),
        DatabaseAsk::Poll => (1, 0),
        DatabaseAsk::Acknowledge(id) => (2, *id),
        DatabaseAsk::Close(id) => (3, *id),
        DatabaseAsk::Names => (4, 0),
        DatabaseAsk::Usage => (5, 0),
        DatabaseAsk::Begin { connection, .. } => (6, *connection),
        DatabaseAsk::Put { transaction, .. } => (7, *transaction),
        DatabaseAsk::Index { transaction, .. } => (8, *transaction),
        DatabaseAsk::Delete { transaction, .. } => (9, *transaction),
        DatabaseAsk::Clear { transaction, .. } => (10, *transaction),
        DatabaseAsk::DropIndex { transaction, .. } => (11, *transaction),
        DatabaseAsk::Generator { transaction, .. } => (12, *transaction),
        DatabaseAsk::Describe { transaction, .. } => (13, *transaction),
        DatabaseAsk::Scan { transaction, .. } => (14, *transaction),
        DatabaseAsk::Commit { transaction, .. } => (15, *transaction),
        DatabaseAsk::Abort(id) => (16, *id),
        DatabaseAsk::Detach => (17, 0),
        DatabaseAsk::Attach => (18, 0),
        DatabaseAsk::File(ask) => (20, ask.handle),
        DatabaseAsk::Many(_) => (19, 0),
    };
    to.u8(kind);
    to.u32(number);
    match ask {
        DatabaseAsk::Open { name, version } => {
            to.text(name);
            to.option(*version, Writer::u64);
        }
        DatabaseAsk::Begin { stores, writes, .. } => {
            numbers(&mut to, stores);
            to.bool(*writes);
        }
        DatabaseAsk::Put { store, key, value, entries, add, .. } => {
            to.u32(*store);
            to.bytes(key);
            to.bytes(value);
            write_entries(&mut to, entries);
            to.bool(*add);
        }
        DatabaseAsk::Index { store, key, entries, .. } => {
            to.u32(*store);
            to.bytes(key);
            write_entries(&mut to, entries);
        }
        DatabaseAsk::Delete { store, start, end, .. } => {
            to.u32(*store);
            to.bytes(start);
            to.bytes(end);
        }
        DatabaseAsk::Clear { store, indexes, forever, .. } => {
            to.u32(*store);
            numbers(&mut to, indexes);
            to.bool(*forever);
        }
        DatabaseAsk::DropIndex { index, .. } => to.u32(*index),
        DatabaseAsk::Generator { store, next, .. } => {
            to.u32(*store);
            to.option(*next, |to, n| to.u64(n.to_bits()));
        }
        DatabaseAsk::Describe { text, .. } => to.text(text),
        DatabaseAsk::Scan { store, index, start, end, flags, limit, .. } => {
            to.u32(*store);
            to.u32(*index);
            to.bytes(start);
            to.bytes(end);
            to.u32(*flags);
            to.u32(*limit);
        }
        DatabaseAsk::Commit { durable, .. } => to.bool(*durable),
        DatabaseAsk::File(ask) => {
            to.u8(FileDeed::ALL.iter().position(|d| *d == ask.deed).unwrap_or(0) as u8);
            to.u64(ask.at);
            to.u32(ask.count);
            to.text(&ask.path);
            to.bytes(&ask.more);
        }
        DatabaseAsk::Many(all) => {
            let all: Vec<Vec<u8>> = all.iter().map(pack).collect::<Option<_>>()?;
            to.list(&all, |to, ask| to.bytes(ask));
        }
        DatabaseAsk::Poll
        | DatabaseAsk::Acknowledge(_)
        | DatabaseAsk::Close(_)
        | DatabaseAsk::Names
        | DatabaseAsk::Usage
        | DatabaseAsk::Abort(_)
        | DatabaseAsk::Detach
        | DatabaseAsk::Attach => {}
    }
    Some(to.finish()).filter(|bytes| bytes.len() <= MAX_QUERY)
}

fn bytes(from: &mut Reader<'_>) -> Result<Vec<u8>, Fault> {
    from.bytes(MAX_QUERY, "bytes for a database").map(<[u8]>::to_vec)
}

fn text(from: &mut Reader<'_>, most: usize) -> Result<String, Fault> {
    from.text(most, "text for a database").map(str::to_owned)
}

fn stores(from: &mut Reader<'_>) -> Result<Vec<u32>, Fault> {
    from.list(MAX_STORES, "stores", Reader::u32)
}

fn entries(from: &mut Reader<'_>) -> Result<Vec<DatabaseEntry>, Fault> {
    from.list(MAX_ENTRIES, "entries", |from| Ok(DatabaseEntry { index: from.u32()?, unique: from.bool()?, key: bytes(from)? }))
}

/// Undoes [`pack`]. The process of a page may have written anything.
pub(super) fn unpack(question: &[u8]) -> Result<DatabaseAsk, Fault> {
    let from = &mut Reader::new(question);
    let kind = from.u8()?;
    let id = from.u32()?;
    let ask = match kind {
        0 => DatabaseAsk::Open { name: text(from, MAX_NAME)?, version: from.option(Reader::u64)? },
        1 => DatabaseAsk::Poll,
        2 => DatabaseAsk::Acknowledge(id),
        3 => DatabaseAsk::Close(id),
        4 => DatabaseAsk::Names,
        5 => DatabaseAsk::Usage,
        6 => DatabaseAsk::Begin { connection: id, stores: stores(from)?, writes: from.bool()? },
        7 => DatabaseAsk::Put { transaction: id, store: from.u32()?, key: bytes(from)?, value: bytes(from)?, entries: entries(from)?, add: from.bool()? },
        8 => DatabaseAsk::Index { transaction: id, store: from.u32()?, key: bytes(from)?, entries: entries(from)? },
        9 => DatabaseAsk::Delete { transaction: id, store: from.u32()?, start: bytes(from)?, end: bytes(from)? },
        10 => DatabaseAsk::Clear { transaction: id, store: from.u32()?, indexes: stores(from)?, forever: from.bool()? },
        11 => DatabaseAsk::DropIndex { transaction: id, index: from.u32()? },
        12 => DatabaseAsk::Generator { transaction: id, store: from.u32()?, next: from.option(|from| from.u64().map(f64::from_bits))? },
        13 => DatabaseAsk::Describe { transaction: id, text: text(from, MAX_DESCRIPTION)? },
        14 => DatabaseAsk::Scan { transaction: id, store: from.u32()?, index: from.u32()?, start: bytes(from)?, end: bytes(from)?, flags: from.u32()?, limit: from.u32()? },
        15 => DatabaseAsk::Commit { transaction: id, durable: from.bool()? },
        16 => DatabaseAsk::Abort(id),
        17 => DatabaseAsk::Detach,
        18 => DatabaseAsk::Attach,
        19 => DatabaseAsk::Many(from.list(MOST_COLLECTED, "records", |from| {
            let one = from.bytes(MAX_QUERY, "a record")?;
            // Nothing else, and so none in one another.
            if one.first() == Some(&7) { unpack(one) } else { Err(Fault::Value("question to a database")) }
        })?),
        20 => {
            let deed = *FileDeed::ALL.get(usize::from(from.u8()?)).ok_or(Fault::Value("deed with a file"))?;
            DatabaseAsk::File(FileAsk { deed, handle: id, at: from.u64()?, count: from.u32()?, path: text(from, MAX_PATH)?, more: bytes(from)? })
        }
        _ => return Err(Fault::Value("question to a database")),
    };
    end(from)?;
    Ok(ask)
}

fn end(from: &mut Reader<'_>) -> Result<(), Fault> {
    std::mem::replace(from, Reader::new(&[])).finish()
}

// ----- answers -----

/// An answer as bytes. One that is too long becomes the failure that a page gets which reads
/// more than it can take.
fn pack_answer(answer: &DatabaseAnswer) -> Vec<u8> {
    let mut to = Writer::default();
    match answer {
        Ok(said) => write_said(&mut to, said),
        Err(fail) => write_fail(&mut to, fail),
    }
    let bytes = to.finish();
    if bytes.len() <= MAX_QUERY {
        return bytes;
    }
    let mut to = Writer::default();
    write_fail(&mut to, &DatabaseFail::Full);
    to.finish()
}

fn write_said(to: &mut Writer, said: &DatabaseSaid) {
    match said {
        DatabaseSaid::Nothing => to.u8(0),
        DatabaseSaid::Number(n) => {
            to.u8(1);
            to.u32(*n);
        }
        DatabaseSaid::Amount(n) => {
            to.u8(2);
            to.u64(n.to_bits());
        }
        DatabaseSaid::Names(all) => {
            to.u8(3);
            to.list(all, |to, (name, version)| {
                to.text(name);
                to.u64(*version);
            });
        }
        DatabaseSaid::Usage(used, total) => {
            to.u8(4);
            to.u64(*used);
            to.u64(*total);
        }
        DatabaseSaid::Rows(all) => {
            to.u8(5);
            to.list(all, |to, (key, value)| {
                to.bytes(key);
                to.option(value.as_deref(), Writer::bytes);
            });
        }
        DatabaseSaid::Events(all) => {
            to.u8(6);
            to.list(all, write_event);
        }
        DatabaseSaid::Bytes(all) => {
            to.u8(7);
            to.bytes(all);
        }
    }
}

fn write_fail(to: &mut Writer, fail: &DatabaseFail) {
    let (kind, why) = match fail {
        DatabaseFail::Constraint(why) => (10, why.as_str()),
        DatabaseFail::Full => (11, ""),
        DatabaseFail::Failed(why) => (12, why.as_str()),
        DatabaseFail::Gone => (13, ""),
        DatabaseFail::Closed => (14, ""),
        DatabaseFail::TooMany => (15, ""),
        DatabaseFail::Named(_, why) => (16, why.as_str()),
    };
    to.u8(kind);
    to.text(why);
    if let DatabaseFail::Named(name, _) = fail {
        to.text(name);
    }
}

fn write_event(to: &mut Writer, event: &DatabaseEvent) {
    match event {
        DatabaseEvent::Blocked { request, version } => {
            to.u8(0);
            to.u32(*request);
            to.u64(*version);
        }
        DatabaseEvent::Failed { request, name, why } => {
            to.u8(1);
            to.u32(*request);
            to.text(name);
            to.text(why);
        }
        DatabaseEvent::Deleted { request, version } => {
            to.u8(2);
            to.u32(*request);
            to.u64(*version);
        }
        DatabaseEvent::Opened { request, connection, version, description, upgrade } => {
            to.u8(3);
            to.u32(*request);
            to.u32(*connection);
            to.u64(*version);
            to.text(description);
            to.option(*upgrade, |to, (old, transaction)| {
                to.u64(old);
                to.u32(transaction);
            });
        }
        DatabaseEvent::Change { connection, old, new } => {
            to.u8(4);
            to.u32(*connection);
            to.u64(*old);
            to.u64(*new);
        }
        DatabaseEvent::Start(transaction) => {
            to.u8(5);
            to.u32(*transaction);
        }
        DatabaseEvent::Lost(connection) => {
            to.u8(6);
            to.u32(*connection);
        }
    }
}

/// Values with their number. The browser has written them, and there may be more than
/// [`Reader::list`] allows.
fn many<T>(from: &mut Reader<'_>, mut read: impl FnMut(&mut Reader<'_>) -> Result<T, Fault>) -> Result<Vec<T>, Fault> {
    (0..from.u32()?).map(|_| read(from)).collect()
}

/// Undoes [`pack_answer`].
pub(super) fn unpack_answer(answer: &[u8]) -> Result<DatabaseAnswer, Fault> {
    let from = &mut Reader::new(answer);
    let kind = from.u8()?;
    let said = Ok(match kind {
        0 => DatabaseSaid::Nothing,
        1 => DatabaseSaid::Number(from.u32()?),
        2 => DatabaseSaid::Amount(f64::from_bits(from.u64()?)),
        3 => DatabaseSaid::Names(many(from, |from| Ok((text(from, MAX_QUERY)?, from.u64()?)))?),
        4 => DatabaseSaid::Usage(from.u64()?, from.u64()?),
        5 => DatabaseSaid::Rows(many(from, |from| Ok((bytes(from)?, from.option(bytes)?)))?),
        6 => DatabaseSaid::Events(many(from, read_event)?),
        7 => DatabaseSaid::Bytes(bytes(from)?),
        _ => {
            let why = text(from, MAX_QUERY)?;
            let name = if kind == 16 { text(from, 100)? } else { String::new() };
            end(from)?;
            return Ok(Err(match kind {
                10 => DatabaseFail::Constraint(why),
                11 => DatabaseFail::Full,
                12 => DatabaseFail::Failed(why),
                13 => DatabaseFail::Gone,
                14 => DatabaseFail::Closed,
                15 => DatabaseFail::TooMany,
                16 => DatabaseFail::Named(name, why),
                _ => return Err(Fault::Value("answer of a database")),
            }));
        }
    });
    end(from)?;
    Ok(said)
}

fn read_event(from: &mut Reader<'_>) -> Result<DatabaseEvent, Fault> {
    let kind = from.u8()?;
    let id = from.u32()?;
    Ok(match kind {
        0 => DatabaseEvent::Blocked { request: id, version: from.u64()? },
        1 => DatabaseEvent::Failed { request: id, name: text(from, MAX_QUERY)?, why: text(from, MAX_QUERY)? },
        2 => DatabaseEvent::Deleted { request: id, version: from.u64()? },
        3 => DatabaseEvent::Opened {
            request: id,
            connection: from.u32()?,
            version: from.u64()?,
            description: text(from, MAX_QUERY)?,
            upgrade: from.option(|from| Ok((from.u64()?, from.u32()?)))?,
        },
        4 => DatabaseEvent::Change { connection: id, old: from.u64()?, new: from.u64()? },
        5 => DatabaseEvent::Start(id),
        6 => DatabaseEvent::Lost(id),
        _ => return Err(Fault::Value("event of a database")),
    })
}

#[cfg(test)]
#[path = "databases_tests.rs"]
mod tests;
