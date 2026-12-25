//! What `prelude_idb.js` needs from [`databases`](crate::databases), and the
//! keys of IndexedDB as bytes.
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

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use crate::bindings::{add_native, list_length, throw_dom, throw_type_error, Args, Ret, Scope, Natives};
use crate::databases::{Databases, Detached, Entry, Fail, Handle, Progress, Room, Source, Transaction, ENTRY};
use crate::ffi;
use crate::messages;
use crate::state::Shared;
use crate::strings::{js_str, to_text};

/// Bytes of one key.
const MAX_KEY: usize = 1 << 20;
/// Arrays within arrays.
const MAX_DEPTH: usize = 256;

/// What script of one document has to do with databases.
#[derive(Default)]
pub(crate) struct Idb {
    requests: Vec<(u32, Handle)>,
    connections: HashMap<u32, Handle>,
    transactions: HashMap<u32, Transaction>,
    /// Connections that are taken out while the page is frozen.
    detached: HashMap<u32, Detached>,
    /// Those that could not come back, until script is told.
    lost: Vec<u32>,
}

impl Idb {
    /// Takes the connections out that do nothing, as script cannot answer a
    /// `versionchange` event for now and would keep others waiting.
    pub fn detach(&mut self) {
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
    pub fn attach(&mut self, mail: &Arc<messages::Mailbox>) {
        for (id, gone) in std::mem::take(&mut self.detached) {
            match gone.attach(id, mail) {
                Some(database) => {
                    self.connections.insert(id, database);
                }
                None => self.lost.push(id),
            }
        }
        if !self.lost.is_empty() {
            mail.push(messages::Mail::Database);
        }
    }

    /// Ends everything, as the document goes away.
    pub fn clear(&mut self) {
        // Aborted before anyone hears that the connection is gone.
        self.transactions.clear();
        self.detached.clear();
        self.lost.clear();
        for (id, database) in self.connections.drain() {
            database.close(id);
        }
        for (id, database) in self.requests.drain(..) {
            database.withdraw(id);
        }
    }

    /// Transactions that wait or run.
    pub fn transactions(&self) -> usize {
        self.transactions.len()
    }

    fn len(&self) -> usize {
        self.requests.len() + self.transactions.len()
    }
}

impl Drop for Idb {
    fn drop(&mut self) {
        self.clear();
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

    fn room(&self, all: &Databases) -> Room {
        Room {
            total: if all.is_in_memory() {
                self.limits.databases_in_memory as u64
            } else {
                self.limits.databases as u64
            },
            changes: self.limits.transaction,
        }
    }
}

fn throw(scope: &mut v8::PinScope, fail: Fail) {
    match fail {
        Fail::Constraint(why) => throw_dom(scope, "ConstraintError", why),
        Fail::Full => throw_dom(
            scope,
            "QuotaExceededError",
            "the databases of this origin are too large",
        ),
        Fail::Failed(why) => throw_dom(scope, "UnknownError", &why),
        Fail::Gone => throw_dom(scope, "TransactionInactiveError", "the transaction is over"),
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
fn key_length(bytes: &[u8]) -> usize {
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
                        return throw(scope, Fail::Full);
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

/// The databases, or `None` after throwing.
fn databases(scope: &mut v8::PinScope) -> Option<Arc<Databases>> {
    let found = ffi::shared(scope).databases();
    if found.is_none() {
        throw_dom(
            scope,
            "SecurityError",
            "a document with an opaque origin has no databases",
        );
    }
    found
}

/// `idbOpen(version, name)`: asks for a connection; without a version, for the
/// current one. With -1, asks to delete the database. Returns a number.
fn open(scope: Scope, args: Args, mut rv: Ret) {
    let Some(all) = databases(scope) else { return };
    let Some(name) = to_text(scope, args.get(1)) else {
        return;
    };
    let version = args.get(0).number_value(scope).unwrap_or(0.0);
    let version = (version >= 0.0).then_some(version as u64);
    let shared = ffi::shared(scope);
    if shared.idb.borrow().len() >= shared.limits.timers {
        return throw_dom(scope, "QuotaExceededError", "too many requests are waiting");
    }
    match all.database(&name) {
        Ok(database) => {
            let id = database.request(version, &shared.mail);
            shared.idb.borrow_mut().requests.push((id, database));
            rv.set_uint32(id);
        }
        Err(fail) => throw(scope, fail),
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
    let shared = ffi::shared(scope);
    let mut events: Vec<v8::Local<v8::Value>> = Vec::new();
    let requests: Vec<_> = shared.idb.borrow().requests.clone();
    for (id, database) in requests {
        let progress = database.go_on(id);
        let done = !matches!(progress, Progress::Wait | Progress::Blocked(_));
        let id_value = v8::Integer::new_from_unsigned(scope, id).into();
        let list: Vec<v8::Local<v8::Value>> = match progress {
            Progress::Wait => continue,
            Progress::Blocked(version) => vec![
                v8::Integer::new(scope, 0).into(),
                id_value,
                v8::Number::new(scope, version as f64).into(),
            ],
            Progress::TooLow(version) => {
                let why = format!("the database has version {version} already");
                vec![
                    v8::Integer::new(scope, 1).into(),
                    id_value,
                    js_str(scope, "VersionError").into(),
                    js_str(scope, &why).into(),
                ]
            }
            Progress::Failed(fail) => {
                let (name, why) = match fail {
                    Fail::Full => ("QuotaExceededError", "there is no space left".to_owned()),
                    Fail::Failed(why) => ("UnknownError", why),
                    _ => ("UnknownError", "the database cannot be opened".to_owned()),
                };
                vec![
                    v8::Integer::new(scope, 1).into(),
                    id_value,
                    js_str(scope, name).into(),
                    js_str(scope, &why).into(),
                ]
            }
            Progress::Deleted(version) => vec![
                v8::Integer::new(scope, 2).into(),
                id_value,
                v8::Number::new(scope, version as f64).into(),
            ],
            Progress::Open(opened) => {
                let idb = &mut *shared.idb.borrow_mut();
                idb.connections.insert(opened.connection, database.clone());
                let mut list = vec![
                    v8::Integer::new(scope, 3).into(),
                    id_value,
                    v8::Integer::new_from_unsigned(scope, opened.connection).into(),
                    v8::Number::new(scope, opened.version as f64).into(),
                    js_str(scope, &opened.description).into(),
                ];
                if let Some((old, transaction)) = opened.upgrade {
                    list.push(v8::Number::new(scope, old as f64).into());
                    list.push(v8::Integer::new_from_unsigned(scope, transaction.id()).into());
                    idb.transactions.insert(transaction.id(), *transaction);
                }
                list
            }
        };
        if done {
            shared.idb.borrow_mut().requests.retain(|(r, _)| *r != id);
        }
        events.push(v8::Array::new_with_elements(scope, &list).into());
    }
    let idb = &mut *shared.idb.borrow_mut();
    for id in idb.lost.drain(..) {
        let list = [
            v8::Integer::new(scope, 6).into(),
            v8::Integer::new_from_unsigned(scope, id).into(),
        ];
        events.push(v8::Array::new_with_elements(scope, &list).into());
    }
    let mut connections: Vec<_> = idb.connections.iter().collect();
    connections.sort_unstable_by_key(|(id, _)| **id);
    for (&id, database) in connections {
        if let Some((old, new)) = database.take_notice(id) {
            let list = [
                v8::Integer::new(scope, 4).into(),
                v8::Integer::new_from_unsigned(scope, id).into(),
                v8::Number::new(scope, old as f64).into(),
                v8::Number::new(scope, new as f64).into(),
            ];
            events.push(v8::Array::new_with_elements(scope, &list).into());
        }
    }
    let mut waiting: Vec<_> = idb
        .transactions
        .values_mut()
        .filter(|t| t.may_go())
        .collect();
    waiting.sort_unstable_by_key(|t| t.id());
    for t in waiting {
        t.started = true;
        let list = [
            v8::Integer::new(scope, 5).into(),
            v8::Integer::new_from_unsigned(scope, t.id()).into(),
        ];
        events.push(v8::Array::new_with_elements(scope, &list).into());
    }
    rv.set(v8::Array::new_with_elements(scope, &events).into());
}

fn id(scope: &v8::PinScope, args: &Args) -> u32 {
    args.get(0).uint32_value(scope).unwrap_or(0)
}

/// `idbAcknowledge(connection)`: the event `versionchange` has fired.
fn acknowledge(scope: Scope, args: Args, _rv: Ret) {
    let id = id(scope, &args);
    let database = ffi::shared(scope)
        .idb
        .borrow()
        .connections
        .get(&id)
        .cloned();
    if let Some(database) = database {
        database.acknowledge(id);
    }
}

/// `idbClose(connection)`. What runs on it goes on to its end.
fn close(scope: Scope, args: Args, _rv: Ret) {
    let id = id(scope, &args);
    let idb = &mut *ffi::shared(scope).idb.borrow_mut();
    idb.detached.remove(&id);
    if let Some(database) = idb.connections.remove(&id) {
        database.close(id);
    }
}

/// `idbNames(0)`: names and versions of all databases, one after the other.
fn names(scope: Scope, _args: Args, mut rv: Ret) {
    let Some(all) = databases(scope) else { return };
    let list = match all.list() {
        Ok(list) => list,
        Err(fail) => return throw(scope, fail),
    };
    let mut out = Vec::new();
    for (name, version) in list {
        out.push(js_str(scope, &name).into());
        out.push(v8::Number::new(scope, version as f64).into());
    }
    rv.set(v8::Array::new_with_elements(scope, &out).into());
}

/// `idbUsage(0)`: bytes used, and how many there may be.
fn usage(scope: Scope, _args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    let (used, total) = match shared.databases() {
        Some(all) => (all.usage(), shared.room(&all).total),
        None => (0, 0),
    };
    let out = [used, total].map(|n| v8::Number::new(scope, n as f64).into());
    rv.set(v8::Array::new_with_elements(scope, &out).into());
}

// ----- transactions -----

fn numbers(scope: &mut v8::PinScope, value: v8::Local<v8::Value>) -> Vec<u32> {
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
    let id = id(scope, &args);
    let stores = numbers(scope, args.get(1));
    let shared = ffi::shared(scope);
    let idb = &mut *shared.idb.borrow_mut();
    if idb.len() >= shared.limits.timers {
        return throw_dom(
            scope,
            "QuotaExceededError",
            "too many transactions are waiting",
        );
    }
    if idb.detached.contains_key(&id) {
        // The host runs script of a frozen page.
        idb.attach(&shared.mail);
    }
    if let Some(database) = idb.connections.get(&id) {
        let t = database.begin(id, stores, args.get(2).is_true(), &shared.mail);
        rv.set_uint32(t.id());
        idb.transactions.insert(t.id(), t);
    } else {
        throw_dom(scope, "InvalidStateError", "the connection is closed");
    }
}

/// Runs `f` with a transaction, and throws what goes wrong.
fn with<R>(
    scope: &mut v8::PinScope,
    args: &Args,
    f: impl FnOnce(&mut Transaction, Room) -> Result<R, Fail>,
) -> Option<R> {
    let id = id(scope, args);
    let shared = ffi::shared(scope);
    let result = {
        let idb = &mut *shared.idb.borrow_mut();
        match idb.transactions.get_mut(&id) {
            Some(t) => {
                let room = shared.room(t.databases());
                f(t, room)
            }
            None => Err(Fail::Gone),
        }
    };
    match result {
        Ok(r) => Some(r),
        Err(fail) => {
            throw(scope, fail);
            None
        }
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
            throw(scope, Fail::Full);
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
    let store = args.get(1).uint32_value(scope).unwrap_or(0);
    let key = bytes_from_js(scope, args.get(2));
    let data = taken(scope, args.get(3));
    let Some(entries) = entries(scope, args.get(4)) else {
        return;
    };
    let add = args.get(5).is_true();
    with(scope, &args, |t, room| {
        t.put(store, &key, data, &entries, add, room)
    });
}

/// `idbIndex(transaction, store, key, entries)`: adds a record to an index that
/// is new.
fn index(scope: Scope, args: Args, _rv: Ret) {
    let store = args.get(1).uint32_value(scope).unwrap_or(0);
    let key = bytes_from_js(scope, args.get(2));
    let Some(entries) = entries(scope, args.get(3)) else {
        return;
    };
    with(scope, &args, |t, room| {
        t.add_entries(store, &key, &entries, room)
    });
}

/// `idbDelete(transaction, store, start, end)`
fn delete(scope: Scope, args: Args, _rv: Ret) {
    let store = args.get(1).uint32_value(scope).unwrap_or(0);
    let start = bytes_from_js(scope, args.get(2));
    let end = bytes_from_js(scope, args.get(3));
    with(scope, &args, |t, room| {
        t.delete(store, (&start, &end), room)
    });
}

/// `idbClear(transaction, store, indexes, forever)`
fn clear(scope: Scope, args: Args, _rv: Ret) {
    let store = args.get(1).uint32_value(scope).unwrap_or(0);
    let indexes = numbers(scope, args.get(2));
    let forever = args.get(3).is_true();
    with(scope, &args, |t, _| {
        if forever {
            t.drop_store(store, &indexes)
        } else {
            t.clear(store, &indexes)
        }
    });
}

/// `idbDropIndex(transaction, index)`
fn drop_index(scope: Scope, args: Args, _rv: Ret) {
    let index = args.get(1).uint32_value(scope).unwrap_or(0);
    with(scope, &args, |t, _| t.drop_index(index));
}

/// `idbGenerator(transaction, store, next)`: reads or sets the next number.
fn generator(scope: Scope, args: Args, mut rv: Ret) {
    let store = args.get(1).uint32_value(scope).unwrap_or(0);
    let next = args.get(2);
    let next = next.is_number().then(|| next.number_value(scope)).flatten();
    if let Some(n) = with(scope, &args, |t, room| t.generator(store, next, room)) {
        rv.set_double(n);
    }
}

/// `idbDescribe(transaction, description)`: what the next connection gets.
fn describe(scope: Scope, args: Args, _rv: Ret) {
    let Some(text) = to_text(scope, args.get(1)) else {
        return;
    };
    with(scope, &args, |t, _| {
        if let Some((_, description)) = &mut t.meta {
            *description = text;
        }
        Ok(())
    });
}

const REVERSE: u32 = 1;
const UNIQUE: u32 = 2;
const VALUES: u32 = 4;
const COUNT: u32 = 8;
const PART: u32 = 16;
/// Bytes after which a scan with `PART` stops.
const PART_BYTES: usize = 1 << 20;

/// `idbScan(transaction, store, index, start, end, flags, limit)`: goes through
/// the records of a store or, unless `index` is 0, the entries of an index, from
/// `start` to before `end`. Returns `[key, primary key, value, …]`, where the
/// value is `undefined` unless asked for, or with `COUNT` a number. With `PART`,
/// there may be more even if there are fewer than `limit`, but not if there are
/// none.
fn scan(scope: Scope, args: Args, mut rv: Ret) {
    let store = args.get(1).uint32_value(scope).unwrap_or(0);
    let index = args.get(2).uint32_value(scope).unwrap_or(0);
    let start = bytes_from_js(scope, args.get(3));
    let end = bytes_from_js(scope, args.get(4));
    let flags = args.get(5).uint32_value(scope).unwrap_or(0);
    let limit = args.get(6).uint32_value(scope).unwrap_or(0) as usize;
    let max_string = ffi::shared(scope).limits.string.max(1 << 20);
    let (reverse, unique) = (flags & REVERSE != 0, flags & UNIQUE != 0 && index != 0);
    let (values, count) = (flags & VALUES != 0, flags & COUNT != 0);
    let part = flags & PART != 0;
    let source = if index == 0 {
        Source::Store(store)
    } else {
        Source::Index(index)
    };
    type Row = (Vec<u8>, Option<Vec<u8>>);
    let found = with(scope, &args, |t, _| {
        let mut rows: Vec<Row> = Vec::new();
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
                bytes += entry.len();
                rows.push((entry, None));
                if bytes > max_string {
                    return Err(Fail::Full);
                }
            }
        } else {
            let own_values = values && index == 0;
            let few = limit <= 2;
            t.scan(
                source,
                (&start, &end),
                reverse,
                own_values,
                few,
                &mut |k, v| {
                    number += 1;
                    if !count {
                        bytes += k.len() + v.as_ref().map_or(0, Vec::len);
                        rows.push((k.to_vec(), v));
                        // As many as the page can take, in any case.
                        if bytes > max_string {
                            return Err(Fail::Full);
                        }
                    }
                    Ok(number < limit && !(part && bytes > PART_BYTES))
                },
            )?;
        }
        if values && index != 0 {
            for (k, v) in &mut rows {
                *v = t.get(store, &k[key_length(k)..])?;
                bytes += v.as_ref().map_or(0, Vec::len);
                if bytes > max_string {
                    return Err(Fail::Full);
                }
            }
        }
        Ok((rows, number))
    });
    let Some((rows, number)) = found else { return };
    if count {
        return rv.set_double(number as f64);
    }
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
    let durable = args.get(1).is_true();
    with(scope, &args, |t, _| t.commit(durable));
    let id = id(scope, &args);
    let gone = ffi::shared(scope).idb.borrow_mut().transactions.remove(&id);
    drop(gone);
}

/// `idbAbort(transaction)`
fn abort(scope: Scope, args: Args, _rv: Ret) {
    let id = id(scope, &args);
    let gone = ffi::shared(scope).idb.borrow_mut().transactions.remove(&id);
    drop(gone);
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
