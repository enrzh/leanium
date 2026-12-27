//! What `prelude_idb.js` needs from [`databases`](crate::databases), and the
//! keys of IndexedDB as bytes. What it asks goes to a [`Desk`], here or in another
//! process.
//!
//! A key travels between the prelude and this module as a string of bytes
//! (one-byte characters) whose order is that of the keys:
//!
//! - a number: `0x10`, then its bits so turned that they sort as numbers do
//! - a date: `0x20`, then the same
//! - a string: `0x30`, its UTF-16 units, 0. A unit below 0x7F is one byte, that
//!   plus one; below 0x407F two, from `0x80`; others are `0xC0` and two bytes
//! - bytes: `0x40`, the bytes, 0. Of the bytes, 0 and 1 are `01 01` and `01 02`
//! - an array: `0x50`, its keys, 0
//!
//! No key is the beginning of another one, so two of them can follow each
//! other, as in the entries of an index.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use crate::bindings::{add_native, list_length, throw_dom, throw_type_error, Args, Ret, Scope, Natives};
use crate::databases::{Databases, Entry, ENTRY};
use crate::desk::{DatabaseAnswer, DatabaseAsk, DatabaseEnd, DatabaseEvent, DatabaseFail, DatabaseSaid, Desk, COUNT};
use crate::ffi;
use crate::messages;
use crate::own_files::{FileAsk, FileDeed};
use crate::state::Shared;
use crate::strings::{js_str, to_text};

/// Bytes of one key.
const MAX_KEY: usize = 1 << 20;
/// Arrays within arrays.
const MAX_DEPTH: usize = 256;

/// Who answers.
enum End {
    Here(Desk),
    /// `None` if nobody is there any more.
    Far(Option<Box<dyn DatabaseEnd>>),
}

/// What script of one document has to do with databases.
#[derive(Default)]
pub(crate) struct Idb {
    /// Once there was a question.
    end: Option<End>,
    /// Transactions that wait or run.
    running: HashSet<u32>,
}

impl Idb {
    /// Those are used from now on, if there are none yet.
    fn begin(&mut self, all: Arc<Databases>, shared: &Shared) {
        self.end.get_or_insert_with(|| match all.line() {
            None => End::Here(Desk::new(all.clone(), shared.limits)),
            Some(line) => {
                let mail = Arc::downgrade(&shared.mail);
                End::Far(line.begin(Arc::new(move || {
                    if let Some(mail) = mail.upgrade() {
                        mail.push(messages::Mail::Database);
                    }
                })))
            }
        });
    }

    fn ask(&mut self, mail: &Arc<messages::Mailbox>, ask: DatabaseAsk) -> DatabaseAnswer {
        let over = match &ask {
            DatabaseAsk::Commit { transaction, .. } | DatabaseAsk::Abort(transaction) => Some(*transaction),
            _ => None,
        };
        let begins = matches!(ask, DatabaseAsk::Begin { .. });
        let answer = match &mut self.end {
            Some(End::Here(desk)) => desk.ask(mail, ask),
            Some(End::Far(Some(end))) => end.ask(ask),
            // Nothing is open.
            None | Some(End::Far(None)) => match ask {
                DatabaseAsk::Poll => Ok(DatabaseSaid::Events(Vec::new())),
                DatabaseAsk::Acknowledge(_) | DatabaseAsk::Close(_) | DatabaseAsk::Abort(_) => Ok(DatabaseSaid::Nothing),
                DatabaseAsk::Begin { .. } => Err(DatabaseFail::Closed),
                DatabaseAsk::Open { .. } | DatabaseAsk::Names => Err(DatabaseFail::Failed("the databases are gone".to_owned())),
                _ => Err(DatabaseFail::Gone),
            },
        };
        if let Some(id) = over {
            self.running.remove(&id);
        }
        match &answer {
            Ok(DatabaseSaid::Number(id)) if begins => {
                self.running.insert(*id);
            }
            Ok(DatabaseSaid::Events(events)) => self.running.extend(events.iter().filter_map(|e| match e {
                DatabaseEvent::Opened { upgrade, .. } => upgrade.map(|(_, id)| id),
                _ => None,
            })),
            _ => {}
        }
        answer
    }

    /// The page is frozen and gives up the connections that do nothing, or it goes on.
    pub fn rest(&mut self, frozen: bool, mail: &Arc<messages::Mailbox>) {
        if self.end.is_some() {
            // Nothing can be said against that.
            let _ = self.ask(mail, if frozen { DatabaseAsk::Detach } else { DatabaseAsk::Attach });
        }
    }

    /// Ends everything, as the document goes away.
    pub fn clear(&mut self) {
        self.end = None;
        self.running.clear();
    }

    /// Transactions that wait or run.
    pub fn transactions(&self) -> usize {
        self.running.len()
    }
}

impl Shared {
    /// The databases of this document or worker, `None` for an opaque origin.
    fn databases(&self) -> Option<Arc<Databases>> {
        crate::frames::set_waker(self);
        let origin = self.origin();
        if origin.text() == "null" {
            return None;
        }
        let ask = || self.host.borrow_mut().databases();
        let family = self.ports.borrow().family.clone();
        Some(family.databases(origin.key(), ask))
    }

    /// Makes sure that workers find the databases of this document.
    pub(crate) fn share_databases(&self) {
        let _ = self.databases();
    }
}

fn throw(scope: &mut v8::PinScope, fail: DatabaseFail) {
    match fail {
        DatabaseFail::Constraint(why) => throw_dom(scope, "ConstraintError", &why),
        DatabaseFail::Full => throw_dom(
            scope,
            "QuotaExceededError",
            "the databases of this origin are too large",
        ),
        DatabaseFail::Failed(why) => throw_dom(scope, "UnknownError", &why),
        DatabaseFail::Gone => throw_dom(scope, "TransactionInactiveError", "the transaction is over"),
        DatabaseFail::Closed => throw_dom(scope, "InvalidStateError", "the connection is closed"),
        DatabaseFail::TooMany => throw_dom(
            scope,
            "QuotaExceededError",
            "too many requests or transactions are waiting",
        ),
        DatabaseFail::Named(name, why) => throw_dom(scope, &name, &why),
    }
}

// ----- keys -----

enum Bad {
    /// The value is no key.
    Invalid,
    /// Script threw meanwhile.
    Thrown,
}

fn put_number(out: &mut Vec<u8>, tag: u8, number: f64) -> Result<(), Bad> {
    if number.is_nan() {
        return Err(Bad::Invalid);
    }
    // There is one zero.
    let bits = (number + 0.0).to_bits();
    let sorted = if bits >> 63 == 0 {
        bits | 1 << 63
    } else {
        !bits
    };
    out.push(tag);
    out.extend_from_slice(&sorted.to_be_bytes());
    Ok(())
}

fn put_string(scope: &v8::PinScope, out: &mut Vec<u8>, s: v8::Local<v8::String>) {
    out.push(0x30);
    let mut units = vec![0u16; s.length()];
    s.write_v2(scope, 0, &mut units, v8::WriteFlags::default());
    out.reserve(units.len() + 1);
    for unit in units {
        match unit {
            0..0x7F => out.push(unit as u8 + 1),
            0x7F..0x407F => {
                let rest = unit - 0x7F;
                out.extend_from_slice(&[0x80 | (rest >> 8) as u8, rest as u8]);
            }
            _ => out.extend_from_slice(&[0xC0, (unit >> 8) as u8, unit as u8]),
        }
    }
    out.push(0);
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.push(0x40);
    for &b in bytes {
        match b {
            0 | 1 => out.extend_from_slice(&[1, b + 1]),
            _ => out.push(b),
        }
    }
    out.push(0);
}

fn encode<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    value: v8::Local<'s, v8::Value>,
    out: &mut Vec<u8>,
    around: &mut Vec<v8::Local<'s, v8::Array>>,
) -> Result<(), Bad> {
    if let Ok(number) = v8::Local::<v8::Number>::try_from(value) {
        put_number(out, 0x10, number.value())?;
    } else if let Ok(s) = v8::Local::<v8::String>::try_from(value) {
        if s.length() > MAX_KEY {
            return Err(Bad::Invalid);
        }
        put_string(scope, out, s);
    } else if let Ok(date) = v8::Local::<v8::Date>::try_from(value) {
        put_number(out, 0x20, date.value_of())?;
    } else if let Ok(array) = v8::Local::<v8::Array>::try_from(value) {
        if around.len() >= MAX_DEPTH || around.contains(&array) {
            return Err(Bad::Invalid);
        }
        around.push(array);
        out.push(0x50);
        for i in 0..array.length() {
            let index = v8::Integer::new_from_unsigned(scope, i).into();
            let index: v8::Local<v8::Value> = index;
            let index = index.to_string(scope).ok_or(Bad::Thrown)?;
            let there = array.has_own_property(scope, index.into());
            if !there.ok_or(Bad::Thrown)? {
                return Err(Bad::Invalid);
            }
            let item = array.get_index(scope, i).ok_or(Bad::Thrown)?;
            encode(scope, item, out, around)?;
        }
        around.pop();
        out.push(0);
    } else {
        let view = match v8::Local::<v8::ArrayBuffer>::try_from(value) {
            Ok(b) if b.was_detached() => return Err(Bad::Invalid),
            Ok(b) => v8::Uint8Array::new(scope, b, 0, b.byte_length()).map(Into::into),
            Err(_) => v8::Local::<v8::ArrayBufferView>::try_from(value).ok(),
        };
        let view: v8::Local<v8::ArrayBufferView> = view.ok_or(Bad::Invalid)?;
        let detached = view.buffer(scope).is_none_or(|b| b.was_detached());
        if detached || view.byte_length() > MAX_KEY {
            return Err(Bad::Invalid);
        }
        let mut bytes = vec![0; view.byte_length()];
        view.copy_contents(&mut bytes);
        put_bytes(out, &bytes);
    }
    if out.len() > MAX_KEY {
        return Err(Bad::Invalid);
    }
    Ok(())
}

/// The length of the key at the beginning, 0 if there is none. Script can change
/// what the prelude holds a key in, so any bytes may come here: arrays are not
/// deeper than `encode` makes them, and `decode` relies on that.
pub(crate) fn key_length(bytes: &[u8]) -> usize {
    let mut depth = 0;
    let mut at = 0;
    loop {
        let end = |at: usize| {
            let rest = bytes.get(at..)?;
            Some(at + rest.iter().position(|&b| b == 0)? + 1)
        };
        let next = match bytes.get(at) {
            Some(0x10 | 0x20) => Some(at + 9),
            // A two-byte unit may contain a zero.
            Some(0x30) => {
                let mut i = at + 1;
                loop {
                    match bytes.get(i) {
                        Some(0) => break Some(i + 1),
                        Some(1..=0x7F) => i += 1,
                        Some(0x80..=0xBF) => i += 2,
                        Some(_) => i += 3,
                        None => break None,
                    }
                }
            }
            Some(0x40) => end(at),
            Some(0x50) if depth < MAX_DEPTH => {
                depth += 1;
                Some(at + 1)
            }
            Some(0) if depth > 0 => {
                depth -= 1;
                Some(at + 1)
            }
            _ => None,
        };
        match next.filter(|&n| n <= bytes.len()) {
            Some(n) => at = n,
            None => return 0,
        }
        if depth == 0 {
            return at;
        }
    }
}

fn number_at(bytes: &[u8]) -> f64 {
    let mut all = [0; 8];
    if let Some(b) = bytes.get(1..9) {
        all.copy_from_slice(b);
    }
    let sorted = u64::from_be_bytes(all);
    f64::from_bits(if sorted >> 63 == 1 {
        sorted & !(1 << 63)
    } else {
        !sorted
    })
}

/// The value of a key that [`encode`] has made.
fn decode<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    bytes: &mut &[u8],
) -> Option<v8::Local<'s, v8::Value>> {
    let own = &bytes[..key_length(bytes)];
    let value: v8::Local<v8::Value> = match own.first()? {
        0x10 => v8::Number::new(scope, number_at(own)).into(),
        0x20 => v8::Date::new(scope, number_at(own))?.into(),
        0x30 => {
            let mut units = Vec::with_capacity(own.len());
            let mut rest = &own[1..own.len() - 1];
            loop {
                rest = match rest {
                    [] => break,
                    [a @ 1..=0x7F, rest @ ..] => {
                        units.push(u16::from(*a) - 1);
                        rest
                    }
                    [a @ 0x80..=0xBF, b, rest @ ..] => {
                        units.push((u16::from(a & 0x3F) << 8 | u16::from(*b)) + 0x7F);
                        rest
                    }
                    [_, a, b, rest @ ..] => {
                        units.push(u16::from(*a) << 8 | u16::from(*b));
                        rest
                    }
                    _ => return None,
                };
            }
            v8::String::new_from_two_byte(scope, &units, v8::NewStringType::Normal)?.into()
        }
        0x40 => {
            let mut plain = Vec::with_capacity(own.len());
            let mut escaped = false;
            for &b in &own[1..own.len() - 1] {
                if escaped {
                    plain.push(b.saturating_sub(1));
                    escaped = false;
                } else if b == 1 {
                    escaped = true;
                } else {
                    plain.push(b);
                }
            }
            let store = v8::ArrayBuffer::new_backing_store_from_vec(plain).make_shared();
            v8::ArrayBuffer::with_backing_store(scope, &store).into()
        }
        _ => {
            // Not deeper than `key_length` allows.
            let mut items = Vec::new();
            let mut rest = &own[1..];
            while rest.first().is_some_and(|&b| b != 0) {
                items.push(decode(scope, &mut rest)?);
            }
            v8::Array::new_with_elements(scope, &items).into()
        }
    };
    *bytes = &bytes[own.len()..];
    Some(value)
}

fn bytes_to_js<'s>(scope: &v8::PinScope<'s, '_>, bytes: &[u8]) -> v8::Local<'s, v8::Value> {
    let made = v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Normal);
    made.unwrap_or_else(|| v8::String::empty(scope)).into()
}

fn bytes_from_js(scope: &v8::PinScope, value: v8::Local<v8::Value>) -> Vec<u8> {
    let Ok(s) = v8::Local::<v8::String>::try_from(value) else {
        return Vec::new();
    };
    let mut bytes = vec![0; s.length()];
    s.write_one_byte_v2(scope, 0, &mut bytes, v8::WriteFlags::default());
    bytes
}

/// `idbKey(0, value, multi)`: the key of a value; `undefined` if it is none. If
/// `multi` and the value is an array, a list of the keys in it, each once. They
/// are all to be stored in one transaction, so there are not more than fit.
fn key<'s>(scope: Scope<'_, 's, '_>, args: Args<'s>, mut rv: Ret) {
    let value = args.get(1);
    let mut out = Vec::new();
    let array = v8::Local::<v8::Array>::try_from(value);
    if let Some(array) = array.ok().filter(|_| args.get(2).is_true()) {
        let mut all = BTreeSet::new();
        let mut room = ffi::shared(scope).limits.transaction;
        for i in 0..array.length() {
            // It may have billions of holes.
            v8::scope!(let scope, scope);
            if scope.is_execution_terminating() {
                return;
            }
            let Some(item) = array.get_index(scope, i) else {
                return;
            };
            out.clear();
            match encode(scope, item, &mut out, &mut Vec::new()) {
                Ok(()) if all.contains(&out) => {}
                Ok(()) => {
                    let Some(left) = room.checked_sub(out.len() + ENTRY) else {
                        return throw(scope, DatabaseFail::Full);
                    };
                    room = left;
                    all.insert(out.clone());
                }
                Err(Bad::Thrown) => return,
                Err(Bad::Invalid) => {}
            }
        }
        let all: Vec<_> = all.iter().map(|k| bytes_to_js(scope, k)).collect();
        return rv.set(v8::Array::new_with_elements(scope, &all).into());
    }
    if encode(scope, value, &mut out, &mut Vec::new()).is_ok() {
        rv.set(bytes_to_js(scope, &out));
    }
}

/// `idbValue(0, key)`: undoes `idbKey`.
fn value(scope: Scope, args: Args, mut rv: Ret) {
    let bytes = bytes_from_js(scope, args.get(1));
    if bytes.len() > MAX_KEY {
        return;
    }
    if let Some(value) = decode(scope, &mut &bytes[..]) {
        rv.set(value);
    }
}

// ----- databases -----

/// Whether there are databases to ask. If not, it has thrown.
fn has_databases(scope: &mut v8::PinScope) -> bool {
    let shared = ffi::shared(scope);
    match shared.databases() {
        Some(all) => {
            shared.idb.borrow_mut().begin(all, shared);
            true
        }
        None => {
            throw_dom(
                scope,
                "SecurityError",
                "a document with an opaque origin has no databases",
            );
            false
        }
    }
}

/// The answer to a question, or `None` after throwing what goes wrong.
fn ask(scope: &mut v8::PinScope, ask: DatabaseAsk) -> Option<DatabaseSaid> {
    let shared = ffi::shared(scope);
    let answer = shared.idb.borrow_mut().ask(&shared.mail, ask);
    match answer {
        Ok(said) => Some(said),
        Err(fail) => {
            throw(scope, fail);
            None
        }
    }
}

/// `idbOpen(version, name)`: asks for a connection; without a version, for the
/// current one. With -1, asks to delete the database. Returns a number.
fn open(scope: Scope, args: Args, mut rv: Ret) {
    if !has_databases(scope) {
        return;
    }
    let Some(name) = to_text(scope, args.get(1)) else {
        return;
    };
    let version = args.get(0).number_value(scope).unwrap_or(0.0);
    let version = (version >= 0.0).then_some(version as u64);
    if let Some(DatabaseSaid::Number(id)) = ask(scope, DatabaseAsk::Open { name, version }) {
        rv.set_uint32(id);
    }
}

/// `idbPoll(0)`: what has happened since: a list of lists that begin with a
/// number.
///
/// - 0, request: blocked by connections to version (3)
/// - 1, request, name and message of an error
/// - 2, request, old version: deleted
/// - 3, request, connection, version, description, and for an upgrade the old
///   version and the transaction
/// - 4, connection, old version, new version: `versionchange`
/// - 5, transaction: may start
/// - 6, connection: lost
fn poll(scope: Scope, _args: Args, mut rv: Ret) {
    let Some(DatabaseSaid::Events(events)) = ask(scope, DatabaseAsk::Poll) else { return };
    let mut all: Vec<v8::Local<v8::Value>> = Vec::with_capacity(events.len());
    for event in events {
        let kind = |n: i32| v8::Integer::new(scope, n).into();
        let id = |id: u32| v8::Integer::new_from_unsigned(scope, id).into();
        let number = |n: u64| v8::Number::new(scope, n as f64).into();
        let list: Vec<v8::Local<v8::Value>> = match event {
            DatabaseEvent::Blocked { request, version } => vec![kind(0), id(request), number(version)],
            DatabaseEvent::Failed { request, name, why } => {
                vec![kind(1), id(request), js_str(scope, &name).into(), js_str(scope, &why).into()]
            }
            DatabaseEvent::Deleted { request, version } => vec![kind(2), id(request), number(version)],
            DatabaseEvent::Opened { request, connection, version, description, upgrade } => {
                let description = js_str(scope, &description).into();
                let mut list = vec![kind(3), id(request), id(connection), number(version), description];
                if let Some((old, transaction)) = upgrade {
                    list.extend([number(old), id(transaction)]);
                }
                list
            }
            DatabaseEvent::Change { connection, old, new } => vec![kind(4), id(connection), number(old), number(new)],
            DatabaseEvent::Start(transaction) => vec![kind(5), id(transaction)],
            DatabaseEvent::Lost(connection) => vec![kind(6), id(connection)],
        };
        all.push(v8::Array::new_with_elements(scope, &list).into());
    }
    rv.set(v8::Array::new_with_elements(scope, &all).into());
}

fn id(scope: &v8::PinScope, args: &Args) -> u32 {
    args.get(0).uint32_value(scope).unwrap_or(0)
}

/// `idbAcknowledge(connection)`: the event `versionchange` has fired.
fn acknowledge(scope: Scope, args: Args, _rv: Ret) {
    let id = id(scope, &args);
    ask(scope, DatabaseAsk::Acknowledge(id));
}

/// `idbClose(connection)`. What runs on it goes on to its end.
fn close(scope: Scope, args: Args, _rv: Ret) {
    let id = id(scope, &args);
    ask(scope, DatabaseAsk::Close(id));
}

/// `idbNames(0)`: names and versions of all databases, one after the other.
fn names(scope: Scope, _args: Args, mut rv: Ret) {
    if !has_databases(scope) {
        return;
    }
    let Some(DatabaseSaid::Names(list)) = ask(scope, DatabaseAsk::Names) else { return };
    let mut out = Vec::new();
    for (name, version) in list {
        out.push(js_str(scope, &name).into());
        out.push(v8::Number::new(scope, version as f64).into());
    }
    rv.set(v8::Array::new_with_elements(scope, &out).into());
}

/// `idbUsage(0)`: bytes used, how many there may be, and 1 if they stay until the user removes
/// them.
fn usage(scope: Scope, _args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    let mut found = (0, 0);
    if let Some(all) = shared.databases() {
        let idb = &mut *shared.idb.borrow_mut();
        idb.begin(all, shared);
        if let Ok(DatabaseSaid::Usage(used, total)) = idb.ask(&shared.mail, DatabaseAsk::Usage) {
            found = (used, total);
        }
    }
    let (used, total) = found;
    let stays = total > 0 && total >= shared.limits.databases as u64;
    let out = [used, total, u64::from(stays)].map(|n| v8::Number::new(scope, n as f64).into());
    rv.set(v8::Array::new_with_elements(scope, &out).into());
}

// ----- files -----

/// `idbFile(deed, handle, at, count, path, more)`: see [`FileDeed`], whose number the deed is.
/// Returns nothing, a number, bytes, size and time, or names, each followed by whether it is a
/// folder.
fn file(scope: Scope, args: Args, mut rv: Ret) {
    let Some(&deed) = FileDeed::ALL.get(id(scope, &args) as usize) else { return };
    if !has_databases(scope) {
        return;
    }
    let handle = args.get(1).uint32_value(scope).unwrap_or(0);
    let at = args.get(2).number_value(scope).unwrap_or(0.0) as u64;
    let count = args.get(3).uint32_value(scope).unwrap_or(0);
    let Some(path) = to_text(scope, args.get(4)) else { return };
    let more = args.get(5);
    let more = if more.is_string() { to_text(scope, more).map(String::into_bytes) } else { crate::web::bytes_of(more) };
    let ask_file = FileAsk { deed, handle, at, count, path, more: more.unwrap_or_default() };
    match ask(scope, DatabaseAsk::File(ask_file)) {
        Some(DatabaseSaid::Number(n)) => rv.set_uint32(n),
        Some(DatabaseSaid::Amount(n)) => rv.set_double(n),
        Some(DatabaseSaid::Bytes(bytes)) => {
            if let Some(array) = crate::web::byte_array(scope, bytes) {
                rv.set(array.into());
            }
        }
        Some(DatabaseSaid::Usage(size, time)) => {
            let out = [size, time].map(|n| v8::Number::new(scope, n as f64).into());
            rv.set(v8::Array::new_with_elements(scope, &out).into());
        }
        Some(DatabaseSaid::Names(names)) => {
            let mut out = Vec::with_capacity(names.len() * 2);
            for (name, is_folder) in names {
                out.push(js_str(scope, &name).into());
                out.push(v8::Boolean::new(scope, is_folder == 1).into());
            }
            rv.set(v8::Array::new_with_elements(scope, &out).into());
        }
        _ => {}
    }
}

// ----- transactions -----

pub(crate) fn numbers(scope: &mut v8::PinScope, value: v8::Local<v8::Value>) -> Vec<u32> {
    let Ok(list) = v8::Local::<v8::Array>::try_from(value) else {
        return Vec::new();
    };
    (0..list_length(list))
        .filter_map(|i| list.get_index(scope, i)?.uint32_value(scope))
        .collect()
}

/// `idbBegin(connection, stores, writes)`: returns the number of a transaction
/// that waits for its turn.
fn begin(scope: Scope, args: Args, mut rv: Ret) {
    let connection = id(scope, &args);
    let stores = numbers(scope, args.get(1));
    let writes = args.get(2).is_true();
    if let Some(DatabaseSaid::Number(id)) = ask(scope, DatabaseAsk::Begin { connection, stores, writes }) {
        rv.set_uint32(id);
    }
}

/// `[index, unique, key, …]`, or `None` after throwing. Script can change how
/// the prelude makes that list, so no more is read than fits in a transaction.
fn entries(scope: &mut v8::PinScope, value: v8::Local<v8::Value>) -> Option<Vec<Entry>> {
    let Ok(list) = v8::Local::<v8::Array>::try_from(value) else {
        return Some(Vec::new());
    };
    let mut room = ffi::shared(scope).limits.transaction;
    let mut found = Vec::new();
    for i in 0..list.length() / 3 {
        let part = |j| list.get_index(scope, i * 3 + j);
        let (Some(index), Some(unique), Some(key)) = (part(0), part(1), part(2)) else {
            break;
        };
        let key = bytes_from_js(scope, key);
        let Some(left) = room.checked_sub(key.len() + ENTRY) else {
            throw(scope, DatabaseFail::Full);
            return None;
        };
        room = left;
        found.push(Entry {
            index: index.uint32_value(scope).unwrap_or(0),
            unique: unique.is_true(),
            key,
        });
    }
    Some(found)
}

/// `idbPack(0, plain)`: the bytes of a value, see `pack` in `prelude_work.js`.
fn pack(scope: Scope, args: Args, mut rv: Ret) {
    let Some(data) = messages::write(scope, args.get(1), &Vec::new()) else {
        return;
    };
    let shared = ffi::shared(scope);
    if data.len() > shared.limits.database_value {
        return throw_dom(scope, "DataCloneError", "the value is too large");
    }
    let store = v8::ArrayBuffer::new_backing_store_from_vec(data).make_shared();
    rv.set(v8::ArrayBuffer::with_backing_store(scope, &store).into());
}

/// The content of a buffer that `idbPack` has made.
fn taken(scope: &v8::PinScope, value: v8::Local<v8::Value>) -> Vec<u8> {
    let view = v8::Local::<v8::ArrayBuffer>::try_from(value)
        .ok()
        .and_then(|b| v8::Uint8Array::new(scope, b, 0, b.byte_length()));
    let Some(view) = view else {
        return Vec::new();
    };
    let mut bytes = vec![0; view.byte_length()];
    view.copy_contents(&mut bytes);
    bytes
}

/// `idbUnpack(0, bytes)`: undoes `idbPack`.
fn unpack(scope: Scope, args: Args, mut rv: Ret) {
    let data = taken(scope, args.get(1));
    if let Some(value) = messages::read(scope, &data, Vec::new()) {
        rv.set(value);
    }
}

/// `idbPut(transaction, store, key, bytes, entries, add)`
fn put(scope: Scope, args: Args, _rv: Ret) {
    let transaction = id(scope, &args);
    let store = args.get(1).uint32_value(scope).unwrap_or(0);
    let key = bytes_from_js(scope, args.get(2));
    let value = taken(scope, args.get(3));
    let Some(entries) = entries(scope, args.get(4)) else {
        return;
    };
    let add = args.get(5).is_true();
    ask(scope, DatabaseAsk::Put { transaction, store, key, value, entries, add });
}

/// `idbIndex(transaction, store, key, entries)`: adds a record to an index that
/// is new.
fn index(scope: Scope, args: Args, _rv: Ret) {
    let transaction = id(scope, &args);
    let store = args.get(1).uint32_value(scope).unwrap_or(0);
    let key = bytes_from_js(scope, args.get(2));
    let Some(entries) = entries(scope, args.get(3)) else {
        return;
    };
    ask(scope, DatabaseAsk::Index { transaction, store, key, entries });
}

/// `idbDelete(transaction, store, start, end)`
fn delete(scope: Scope, args: Args, _rv: Ret) {
    let transaction = id(scope, &args);
    let store = args.get(1).uint32_value(scope).unwrap_or(0);
    let start = bytes_from_js(scope, args.get(2));
    let end = bytes_from_js(scope, args.get(3));
    ask(scope, DatabaseAsk::Delete { transaction, store, start, end });
}

/// `idbClear(transaction, store, indexes, forever)`
fn clear(scope: Scope, args: Args, _rv: Ret) {
    let transaction = id(scope, &args);
    let store = args.get(1).uint32_value(scope).unwrap_or(0);
    let indexes = numbers(scope, args.get(2));
    let forever = args.get(3).is_true();
    ask(scope, DatabaseAsk::Clear { transaction, store, indexes, forever });
}

/// `idbDropIndex(transaction, index)`
fn drop_index(scope: Scope, args: Args, _rv: Ret) {
    let transaction = id(scope, &args);
    let index = args.get(1).uint32_value(scope).unwrap_or(0);
    ask(scope, DatabaseAsk::DropIndex { transaction, index });
}

/// `idbGenerator(transaction, store, next)`: reads or sets the next number.
fn generator(scope: Scope, args: Args, mut rv: Ret) {
    let transaction = id(scope, &args);
    let store = args.get(1).uint32_value(scope).unwrap_or(0);
    let next = args.get(2);
    let next = next.is_number().then(|| next.number_value(scope)).flatten();
    if let Some(DatabaseSaid::Amount(n)) = ask(scope, DatabaseAsk::Generator { transaction, store, next }) {
        rv.set_double(n);
    }
}

/// `idbDescribe(transaction, description)`: what the next connection gets.
fn describe(scope: Scope, args: Args, _rv: Ret) {
    let transaction = id(scope, &args);
    let Some(text) = to_text(scope, args.get(1)) else {
        return;
    };
    ask(scope, DatabaseAsk::Describe { transaction, text });
}

/// `idbScan(transaction, store, index, start, end, flags, limit)`: goes through
/// the records of a store or, unless `index` is 0, the entries of an index, from
/// `start` to before `end`. Returns `[key, primary key, value, …]`, where the
/// value is `undefined` unless asked for, or with `COUNT` a number. With `PART`,
/// there may be more even if there are fewer than `limit`, but not if there are
/// none.
fn scan(scope: Scope, args: Args, mut rv: Ret) {
    let transaction = id(scope, &args);
    let store = args.get(1).uint32_value(scope).unwrap_or(0);
    let index = args.get(2).uint32_value(scope).unwrap_or(0);
    let start = bytes_from_js(scope, args.get(3));
    let end = bytes_from_js(scope, args.get(4));
    let flags = args.get(5).uint32_value(scope).unwrap_or(0);
    let limit = args.get(6).uint32_value(scope).unwrap_or(0);
    let rows = match ask(scope, DatabaseAsk::Scan { transaction, store, index, start, end, flags, limit }) {
        Some(DatabaseSaid::Rows(rows)) => rows,
        Some(DatabaseSaid::Amount(number)) if flags & COUNT != 0 => return rv.set_double(number),
        _ => return,
    };
    let mut out = Vec::with_capacity(rows.len() * 3);
    for (k, v) in rows {
        let (first, primary) = if index == 0 {
            (&k[..], &k[..])
        } else {
            k.split_at(key_length(&k))
        };
        out.push(bytes_to_js(scope, first));
        out.push(bytes_to_js(scope, primary));
        out.push(match v {
            Some(v) => match messages::read(scope, &v, Vec::new()) {
                Some(v) => v,
                None => return throw_type_error(scope, "the value cannot be read"),
            },
            None => v8::undefined(scope).into(),
        });
    }
    rv.set(v8::Array::new_with_elements(scope, &out).into());
}

/// `idbCommit(transaction, durable)`
fn commit(scope: Scope, args: Args, _rv: Ret) {
    let transaction = id(scope, &args);
    let durable = args.get(1).is_true();
    ask(scope, DatabaseAsk::Commit { transaction, durable });
}

/// `idbAbort(transaction)`
fn abort(scope: Scope, args: Args, _rv: Ret) {
    let transaction = id(scope, &args);
    ask(scope, DatabaseAsk::Abort(transaction));
}

/// `idbPoke(0)`: has the prelude called in a task of its own.
fn poke(scope: Scope, _args: Args, _rv: Ret) {
    ffi::shared(scope).mail.push(messages::Mail::Database);
}

/// Lets the prelude do what there is to do, one thing in a task.
pub(crate) fn run(scope: &mut v8::PinScope) {
    // Those that go on at once need no turn of the loop of the host.
    let shared = ffi::shared(scope);
    let end = shared.now() + 4.0;
    let batch = crate::event_loop::Batch::begin(scope);
    loop {
        v8::scope!(let scope, scope);
        if !messages::tell(scope, messages::Event::Database, 0, &[]) {
            return;
        }
        if shared.ended() || shared.now() >= end || batch.is_cut(scope) {
            break;
        }
        crate::event_loop::checkpoint(scope);
    }
    shared.mail.push(messages::Mail::Database);
}

/// `idbSettle(0)`: has the prelude called when the microtasks are done, which
/// is when transactions end that have nothing to do.
fn settle(scope: Scope, _args: Args, _rv: Ret) {
    ffi::shared(scope).settle.set(true);
}

pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    add_native(s, natives, "idbKey", key);
    add_native(s, natives, "idbValue", value);
    add_native(s, natives, "idbOpen", open);
    add_native(s, natives, "idbPoll", poll);
    add_native(s, natives, "idbAcknowledge", acknowledge);
    add_native(s, natives, "idbClose", close);
    add_native(s, natives, "idbNames", names);
    add_native(s, natives, "idbUsage", usage);
    add_native(s, natives, "idbFile", file);
    add_native(s, natives, "idbBegin", begin);
    add_native(s, natives, "idbPack", pack);
    add_native(s, natives, "idbUnpack", unpack);
    add_native(s, natives, "idbPut", put);
    add_native(s, natives, "idbIndex", index);
    add_native(s, natives, "idbDelete", delete);
    add_native(s, natives, "idbClear", clear);
    add_native(s, natives, "idbDropIndex", drop_index);
    add_native(s, natives, "idbGenerator", generator);
    add_native(s, natives, "idbDescribe", describe);
    add_native(s, natives, "idbScan", scan);
    add_native(s, natives, "idbCommit", commit);
    add_native(s, natives, "idbAbort", abort);
    add_native(s, natives, "idbPoke", poke);
    add_native(s, natives, "idbSettle", settle);
}
