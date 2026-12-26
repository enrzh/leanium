//! Databases of a page process, which are at the browser: questions and answers of
//! `lean_js::DatabaseAsk` as bytes, for `lean_ipc::store::Query`, and the two ends of
//! the line.
//!
//! The browser believes nothing of a question. Numbers in it are looked up among those of
//! the same [`Desk`](lean_ipc::store::Keep::Desk), keys may be any bytes, and what the
//! browser holds in memory for a process is limited for all its desks together: one
//! question, the changes of transactions that are not over, and [`MAX_WAITING`] requests,
//! connections and transactions.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};

use lean_ipc::still::Down;
use lean_ipc::store::{Note, MAX_QUERY};
use lean_ipc::wire::{Fault, Reader, Writer};
use lean_js::{DatabaseAnswer, DatabaseAsk, DatabaseDesk, DatabaseEnd, DatabaseEntry, DatabaseEvent, DatabaseFail, DatabaseLine, DatabaseSaid, Databases, JsLimits};
use lean_net::Profile;

use super::keep;
use super::keeper::{answer, Tell};

/// Longest name of a database, in bytes. Requests wait with them.
const MAX_NAME: usize = 4 << 10;
/// Object stores of a transaction, or indexes that are cleared at once.
const MAX_STORES: usize = 2000;
/// Entries that a record has in indexes.
const MAX_ENTRIES: usize = 500_000;
/// Requests, connections and transactions of a process at a time.
const MAX_WAITING: usize = 50_000;
/// Documents and workers of a process that use databases at a time.
const MAX_DESKS: usize = 1024;

// ----- in the page process -----

/// The databases of a document, at the browser. `None` if that does not know it.
pub(crate) fn elsewhere(document: Option<u32>) -> Arc<Databases> {
    Databases::elsewhere(Arc::new(Far(document)))
}

struct Far(Option<u32>);

impl DatabaseLine for Far {
    fn begin(&self, ring: Arc<dyn Fn() + Send + Sync>) -> Option<Box<dyn DatabaseEnd>> {
        Some(Box::new(End(keep::begin_desk(self.0?, ring)?)))
    }
}

struct End(u64);

impl DatabaseEnd for End {
    fn ask(&mut self, ask: DatabaseAsk) -> DatabaseAnswer {
        let Some(question) = pack(&ask) else { return Err(DatabaseFail::Full) };
        drop(ask);
        let gone = || DatabaseFail::Failed("the databases are gone".to_owned());
        let answer = keep::query(self.0, &question).ok_or_else(gone)?;
        unpack_answer(&answer).unwrap_or_else(|_| Err(gone()))
    }
}

impl Drop for End {
    fn drop(&mut self) {
        keep::end_desk(self.0);
    }
}

// ----- in the browser -----

/// Something for the thread that has the databases.
pub(super) enum Order {
    /// Someone begins: a number, whose databases these are, and the site they are for.
    Begin(u64, Box<(Profile, String, String)>),
    /// The number of a question, of who asks it, and what.
    Ask(u64, u64, DatabaseAsk),
    /// This one is gone.
    Leave(u64),
}

/// The thread. When nothing more can come, it does what has come, and undoes what is not
/// over. `busy` is set for as long as a question is not answered.
pub(super) fn work(orders: &mpsc::Receiver<Order>, busy: &AtomicBool, tell: &Tell) {
    let mut desks: HashMap<u64, (DatabaseDesk, Arc<AtomicBool>)> = HashMap::new();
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
            Order::Ask(about, id, ask) => {
                let said = room_for(&ask, &desks).and_then(|()| {
                    let (desk, rung) = desks.get_mut(&id).ok_or_else(|| DatabaseFail::Failed("there are no databases here".to_owned()))?;
                    if matches!(ask, DatabaseAsk::Poll) {
                        // Before it is looked at: what comes after that rings again.
                        rung.store(false, Ordering::Release);
                    }
                    desk.ask(ask)
                });
                let bytes = pack_answer(&said);
                drop(said);
                busy.store(false, Ordering::Release);
                // If nobody is there any more, what was asked before still counts.
                answer(tell, about, &bytes);
            }
            Order::Leave(id) => {
                desks.remove(&id);
            }
        }
    }
}

/// Whether the process may have more.
fn room_for(ask: &DatabaseAsk, desks: &HashMap<u64, (DatabaseDesk, Arc<AtomicBool>)>) -> Result<(), DatabaseFail> {
    let more = match ask {
        DatabaseAsk::Open { .. } | DatabaseAsk::Begin { .. } => {
            let waiting: usize = desks.values().map(|(desk, _)| desk.waiting()).sum();
            return if waiting < MAX_WAITING { Ok(()) } else { Err(DatabaseFail::TooMany) };
        }
        DatabaseAsk::Put { key, value, entries, .. } => key.len() + value.len() + size(entries),
        DatabaseAsk::Index { key, entries, .. } => key.len() + size(entries),
        DatabaseAsk::Describe { text, .. } => text.len(),
        DatabaseAsk::Generator { .. } => 64,
        // These give room, or need none for long.
        _ => return Ok(()),
    };
    let held: usize = desks.values().map(|(desk, _)| desk.held()).sum();
    if held.saturating_add(more) <= JsLimits::default().transaction { Ok(()) } else { Err(DatabaseFail::Full) }
}

fn size(entries: &[DatabaseEntry]) -> usize {
    entries.iter().map(|e| e.key.len() + 64).sum()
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
        13 => DatabaseAsk::Describe { transaction: id, text: text(from, MAX_QUERY)? },
        14 => DatabaseAsk::Scan { transaction: id, store: from.u32()?, index: from.u32()?, start: bytes(from)?, end: bytes(from)?, flags: from.u32()?, limit: from.u32()? },
        15 => DatabaseAsk::Commit { transaction: id, durable: from.bool()? },
        16 => DatabaseAsk::Abort(id),
        17 => DatabaseAsk::Detach,
        18 => DatabaseAsk::Attach,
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
    };
    to.u8(kind);
    to.text(why);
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
        _ => {
            let why = text(from, MAX_QUERY)?;
            end(from)?;
            return Ok(Err(match kind {
                10 => DatabaseFail::Constraint(why),
                11 => DatabaseFail::Full,
                12 => DatabaseFail::Failed(why),
                13 => DatabaseFail::Gone,
                14 => DatabaseFail::Closed,
                15 => DatabaseFail::TooMany,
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
