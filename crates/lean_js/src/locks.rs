//! `navigator.locks`: who holds which lock of an origin, and who waits for one.
//!
//! A [`LockBook`] knows them for all documents and workers that can hear each other on
//! `BroadcastChannel`s. Each of them has a number there and sends orders as bytes, for which it
//! hears answers as bytes: so the same goes to a book in this process and, for a page with
//! a process of its own, over the way of the channels to that of the browser
//! ([`BroadcastLine::locks`](crate::BroadcastLine::locks)). Who goes away without a word gives
//! back all it holds, as its [`LockClient`] is dropped or, there, the browser closes it.
//!
//! An order is its kind (0 asks, 1 gives back or no longer waits, 2 asks who there is), a number
//! that the asker chose, flags, and the name of the lock. An answer is its kind, that number,
//! and text.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt::Write;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::bindings::{throw_dom, Args, Ret, Scope};
use crate::ffi;
use crate::messages::{self, BroadcastLine, CastEar, Event, Mail};
use crate::strings::{js_str, to_text};

/// Longest name of a lock.
const MAX_NAME: usize = 64 << 10;
/// Most requests, held or waiting, that one document or worker has, and bytes of their names.
const MAX_REQUESTS: usize = 10_000;
const MAX_NAMES: usize = 1 << 20;
const HEAD: usize = 6;

const ASK: u8 = 0;
const GIVE_BACK: u8 = 1;
const LIST: u8 = 2;

const SHARED: u8 = 1;
const IF_FREE: u8 = 2;
const STEAL: u8 = 4;

const GRANTED: u8 = 0;
const TAKEN: u8 = 1;
const STOLEN: u8 = 2;
const LISTED: u8 = 3;
const TOO_MANY: u8 = 4;

struct Request {
    client: u64,
    id: u32,
    shared: bool,
}

impl Request {
    fn is(&self, client: u64, id: u32) -> bool {
        self.client == client && self.id == id
    }
}

/// One lock. There is none without a request.
#[derive(Default)]
struct Lock {
    held: Vec<Request>,
    waiting: VecDeque<Request>,
}

impl Lock {
    fn is_free_for(&self, shared: bool) -> bool {
        self.held.is_empty() || (shared && self.held.iter().all(|r| r.shared))
    }
}

struct Client {
    room: Arc<str>,
    /// What script knows it by.
    name: String,
    ear: CastEar,
    /// The names of what it holds and waits for.
    requests: HashMap<u32, Arc<str>>,
    names: usize,
}

impl Client {
    fn tell(&self, kind: u8, id: u32, text: &str) {
        let mut answer = Vec::with_capacity(HEAD + text.len());
        answer.push(kind);
        answer.extend_from_slice(&id.to_le_bytes());
        answer.extend_from_slice(text.as_bytes());
        (self.ear)(answer);
    }
}

#[derive(Default)]
struct Inner {
    clients: HashMap<u64, Client>,
    rooms: HashMap<Arc<str>, BTreeMap<Arc<str>, Lock>>,
    last: u64,
}

/// All locks of a profile. The ears are called with the book open, so that everybody hears
/// things in their order: they do not wait and do not come back here.
#[derive(Default)]
pub struct LockBook(Mutex<Inner>);

impl std::fmt::Debug for LockBook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LockBook").finish_non_exhaustive()
    }
}

impl LockBook {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A document or worker comes. Those with the same `room`, which is their origin and
    /// partition, share locks. Returns the number for it.
    pub fn open(&self, room: &str, ear: CastEar) -> u64 {
        let mut random = [0_u8; 16];
        // Without randomness, names are only less unique.
        let _ = getrandom::fill(&mut random);
        let n = u128::from_le_bytes(random);
        let name = format!("{:08x}-{:04x}-4{:03x}-a{:03x}-{:012x}", n as u32, (n >> 32) as u16, (n >> 48) & 0xfff, (n >> 60) & 0xfff, (n >> 72) & 0xffff_ffff_ffff);
        let inner = &mut *self.inner();
        inner.last += 1;
        let room = inner.rooms.get_key_value(room).map_or_else(|| room.into(), |(known, _)| known.clone());
        inner.clients.insert(inner.last, Client { room, name, ear, requests: HashMap::new(), names: 0 });
        inner.last
    }

    /// Does what it says.
    ///
    /// # Errors
    /// Those are no orders of [`lean_js`](crate): whoever sends them is not to be heard any more.
    pub fn take(&self, client: u64, order: &[u8]) -> Result<(), String> {
        let bad = || "an order about locks that makes no sense".to_owned();
        let (head, name) = order.split_at_checked(HEAD).ok_or_else(bad)?;
        let (kind, flags) = (head[0], head[5]);
        let id = u32::from_le_bytes([head[1], head[2], head[3], head[4]]);
        let name = std::str::from_utf8(name).ok().filter(|name| name.len() <= MAX_NAME).ok_or_else(bad)?;
        let inner = &mut *self.inner();
        match kind {
            ASK if matches!(flags, 0 | SHARED | IF_FREE | STEAL) || flags == SHARED | IF_FREE => {
                inner.ask(client, id, flags, name);
            }
            GIVE_BACK => inner.give_back(client, id),
            LIST => inner.list(client, id),
            _ => return Err(bad()),
        }
        Ok(())
    }

    /// It is gone, and holds nothing any more.
    pub fn close(&self, client: u64) {
        let inner = &mut *self.inner();
        let Some(gone) = inner.clients.remove(&client) else { return };
        let mut names: Vec<Arc<str>> = gone.requests.into_values().collect();
        names.sort_unstable();
        names.dedup();
        for name in names {
            inner.remove(&gone.room, &name, |r| r.client == client);
        }
    }
}

impl Inner {
    fn ask(&mut self, client: u64, id: u32, flags: u8, name: &str) {
        let Some(asker) = self.clients.get_mut(&client) else { return };
        if asker.requests.len() >= MAX_REQUESTS || asker.names + name.len() > MAX_NAMES || asker.requests.contains_key(&id) {
            return asker.tell(TOO_MANY, id, "");
        }
        let locks = self.rooms.entry(asker.room.clone()).or_default();
        let name: Arc<str> = locks.get_key_value(name).map_or_else(|| name.into(), |(known, _)| known.clone());
        let shared = flags & SHARED != 0;
        if flags & IF_FREE != 0 {
            let is_free = locks.get(&name).is_none_or(|l| l.waiting.is_empty() && l.is_free_for(shared));
            if !is_free {
                return asker.tell(TAKEN, id, "");
            }
        }
        asker.names += name.len();
        asker.requests.insert(id, name.clone());
        let room = asker.room.clone();
        let lock = locks.entry(name.clone()).or_default();
        let request = Request { client, id, shared };
        if flags & STEAL != 0 {
            lock.waiting.push_front(request);
            for old in std::mem::take(&mut lock.held) {
                if let Some(robbed) = self.clients.get_mut(&old.client) {
                    robbed.requests.remove(&old.id);
                    robbed.names = robbed.names.saturating_sub(name.len());
                    robbed.tell(STOLEN, old.id, "");
                }
            }
        } else {
            lock.waiting.push_back(request);
        }
        self.go_on(&room, &name);
    }

    /// Gives a lock to all that can have it now, in their order.
    fn go_on(&mut self, room: &str, name: &str) {
        let Some(locks) = self.rooms.get_mut(room) else { return };
        if let Some(lock) = locks.get_mut(name) {
            while let Some(next) = lock.waiting.pop_front() {
                // Of those held, one says for all whether they are shared.
                if lock.held.first().is_some_and(|r| !(r.shared && next.shared)) {
                    lock.waiting.push_front(next);
                    break;
                }
                if let Some(client) = self.clients.get(&next.client) {
                    client.tell(GRANTED, next.id, "");
                }
                lock.held.push(next);
            }
            if lock.held.is_empty() {
                locks.remove(name);
            }
        }
        if locks.is_empty() {
            self.rooms.remove(room);
        }
    }

    fn remove(&mut self, room: &str, name: &str, is_gone: impl Fn(&Request) -> bool) {
        if let Some(lock) = self.rooms.get_mut(room).and_then(|locks| locks.get_mut(name)) {
            lock.held.retain(|r| !is_gone(r));
            lock.waiting.retain(|r| !is_gone(r));
            self.go_on(room, name);
        }
    }

    fn give_back(&mut self, client: u64, id: u32) {
        let Some(from) = self.clients.get_mut(&client) else { return };
        // It may have been stolen.
        let Some(name) = from.requests.remove(&id) else { return };
        from.names = from.names.saturating_sub(name.len());
        let room = from.room.clone();
        self.remove(&room, &name, |r| r.is(client, id));
    }

    /// The answer to `query()`, as JSON.
    fn list(&self, client: u64, id: u32) {
        let Some(asker) = self.clients.get(&client) else { return };
        let mut text = String::new();
        for (is_waiting, title) in [(false, "{\"held\":["), (true, "],\"pending\":[")] {
            text.push_str(title);
            let mut is_first = true;
            for (name, lock) in self.rooms.get(&asker.room).into_iter().flatten() {
                let (held, waiting) = if is_waiting { (&[][..], Some(&lock.waiting)) } else { (&lock.held[..], None) };
                for r in held.iter().chain(waiting.into_iter().flatten()) {
                    text.push_str(if is_first { "{\"name\":" } else { ",{\"name\":" });
                    is_first = false;
                    quote(name, &mut text);
                    let mode = if r.shared { "shared" } else { "exclusive" };
                    let who = self.clients.get(&r.client).map_or("", |c| c.name.as_str());
                    let _ = write!(text, ",\"mode\":\"{mode}\",\"clientId\":\"{who}\"}}");
                }
            }
        }
        text.push_str("]}");
        asker.tell(LISTED, id, &text);
    }
}

/// Text as JSON has it.
fn quote(text: &str, to: &mut String) {
    to.push('"');
    for c in text.chars() {
        match c {
            '"' | '\\' => to.extend(['\\', c]),
            c if c < ' ' => {
                let _ = write!(to, "\\u{:04x}", c as u32);
            }
            c => to.push(c),
        }
    }
    to.push('"');
}

/// A document or worker that has asked for a lock. All it has is given back with this.
pub(crate) enum LockClient {
    Here(Arc<LockBook>, u64),
    Far(Arc<dyn BroadcastLine>, u64),
}

impl LockClient {
    fn order(&self, order: &[u8]) {
        match self {
            // What this process writes makes sense.
            LockClient::Here(book, client) => drop(book.take(*client, order)),
            LockClient::Far(line, channel) => line.send(*channel, order),
        }
    }
}

impl Drop for LockClient {
    fn drop(&mut self) {
        match self {
            LockClient::Here(book, client) => book.close(*client),
            LockClient::Far(line, channel) => line.leave(*channel),
        }
    }
}

/// `lockOrder(kind, number, flags, name)`: whether there will be an answer. A document
/// without an origin of its own has no locks.
pub(crate) fn order(scope: Scope, args: Args, mut rv: Ret) {
    let number = |i| args.get(i).uint32_value(scope).unwrap_or(0);
    let (kind, id, flags) = (number(0), number(1), number(2));
    let Some(name) = to_text(scope, args.get(3)) else { return };
    if name.len() > MAX_NAME {
        return throw_dom(scope, "QuotaExceededError", "the name of the lock is too long");
    }
    let shared = ffi::shared(scope);
    let ports = &mut *shared.ports.borrow_mut();
    if ports.locks.is_none() {
        let origin = shared.origin();
        if origin.text() == "null" {
            return rv.set_bool(false);
        }
        messages::find_group(shared, ports);
        let Some(group) = &ports.group else { return };
        let to = Arc::downgrade(&shared.mail);
        let ear: CastEar = Box::new(move |answer| {
            if let Some(mail) = to.upgrade() {
                mail.push(Mail::Lock(answer));
            }
        });
        ports.locks = match group.locks() {
            (_, Some(line)) => line.locks(ear).map(|channel| LockClient::Far(line.clone(), channel)),
            (book, None) => Some(LockClient::Here(book.clone(), book.open(origin.key(), ear))),
        };
    }
    let Some(client) = &ports.locks else { return rv.set_bool(false) };
    let mut order = Vec::with_capacity(HEAD + name.len());
    order.push(kind as u8);
    order.extend_from_slice(&id.to_le_bytes());
    order.push(flags as u8);
    order.extend_from_slice(name.as_bytes());
    client.order(&order);
    rv.set_bool(true);
}

/// Hands an answer to script.
pub(crate) fn deliver(scope: &mut v8::PinScope, answer: &[u8]) {
    let Some((&[kind, a, b, c, d], text)) = answer.split_first_chunk::<5>() else { return };
    let text = js_str(scope, &String::from_utf8_lossy(text));
    let kind = v8::Integer::new(scope, i32::from(kind));
    messages::tell(scope, Event::Lock, u32::from_le_bytes([a, b, c, d]), &[kind.into(), text.into()]);
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    struct Seat {
        book: Arc<LockBook>,
        client: u64,
        heard: mpsc::Receiver<Vec<u8>>,
    }

    impl Seat {
        fn new(book: &Arc<LockBook>, room: &str) -> Seat {
            let (to, heard) = mpsc::channel();
            let to = Mutex::new(to);
            let ear: CastEar = Box::new(move |a| drop(to.lock().unwrap().send(a)));
            Seat { book: book.clone(), client: book.open(room, ear), heard }
        }

        fn say(&self, kind: u8, id: u8, flags: u8, name: &str) {
            let mut order = vec![kind, id, 0, 0, 0, flags];
            order.extend_from_slice(name.as_bytes());
            self.book.take(self.client, &order).unwrap();
        }

        /// Kinds and numbers of what has come.
        fn hears(&self) -> Vec<(u8, u8)> {
            self.heard.try_iter().map(|a| (a[0], a[1])).collect()
        }
    }

    #[test]
    fn locks_go_to_those_who_wait_in_their_order() {
        let book = Arc::<LockBook>::default();
        let (a, b, other) = (Seat::new(&book, "a"), Seat::new(&book, "a"), Seat::new(&book, "b"));
        a.say(ASK, 1, 0, "x");
        b.say(ASK, 1, 0, "x");
        b.say(ASK, 2, IF_FREE, "x");
        b.say(ASK, 3, SHARED, "x");
        a.say(ASK, 2, SHARED, "x");
        a.say(ASK, 3, 0, "x");
        other.say(ASK, 1, 0, "x");
        assert_eq!((a.hears(), b.hears(), other.hears()), (vec![(GRANTED, 1)], vec![(TAKEN, 2)], vec![(GRANTED, 1)]));
        a.say(GIVE_BACK, 1, 0, "");
        assert_eq!(b.hears(), [(GRANTED, 1)]);
        b.say(GIVE_BACK, 1, 0, "");
        assert_eq!((a.hears(), b.hears()), (vec![(GRANTED, 2)], vec![(GRANTED, 3)]));
        // One who goes gives back what he has and wants.
        a.book.close(a.client);
        b.say(ASK, 4, 0, "x");
        b.say(GIVE_BACK, 3, 0, "");
        assert_eq!(b.hears(), [(GRANTED, 4)]);
        b.say(GIVE_BACK, 4, 0, "");
        other.book.close(other.client);
        assert!(book.inner().rooms.is_empty());
    }

    #[test]
    fn a_lock_can_be_stolen_and_listed() {
        let book = Arc::<LockBook>::default();
        let (a, b) = (Seat::new(&book, "a"), Seat::new(&book, "a"));
        a.say(ASK, 1, 0, "x\"\n");
        a.say(ASK, 2, SHARED, "x\"\n");
        b.say(ASK, 1, STEAL, "x\"\n");
        assert_eq!((a.hears(), b.hears()), (vec![(GRANTED, 1), (STOLEN, 1)], vec![(GRANTED, 1)]));
        // Nothing of the thief goes with it.
        a.say(GIVE_BACK, 1, 0, "");
        b.say(LIST, 9, 0, "");
        let answer = b.heard.try_recv().unwrap();
        let text = String::from_utf8(answer[5..].to_vec()).unwrap();
        let ids: Vec<String> = [b.client, a.client].map(|c| book.inner().clients[&c].name.clone()).into();
        assert_eq!(text, format!(
            r#"{{"held":[{{"name":"x\"\u000a","mode":"exclusive","clientId":"{}"}}],"pending":[{{"name":"x\"\u000a","mode":"shared","clientId":"{}"}}]}}"#,
            ids[0], ids[1],
        ));
    }

    #[test]
    fn what_is_said_is_checked() {
        let book = Arc::<LockBook>::default();
        let a = Seat::new(&book, "a");
        for bad in [&[][..], &[0; 5], &[3, 0, 0, 0, 0, 0], &[0, 0, 0, 0, 0, 5], &[0, 0, 0, 0, 0, 8], &[0, 0, 0, 0, 0, 0, 0xff]] {
            assert!(book.take(a.client, bad).is_err(), "{bad:?}");
        }
        assert!(book.take(a.client, &[0; HEAD + MAX_NAME + 1]).is_err());
        let long = "x".repeat(MAX_NAME);
        (0..=(MAX_NAMES / MAX_NAME) as u8).for_each(|i| a.say(ASK, i, SHARED, &long));
        assert_eq!(a.hears().last(), Some(&(TOO_MANY, (MAX_NAMES / MAX_NAME) as u8)));
        a.say(ASK, 0, SHARED, "x");
        assert_eq!(a.hears(), [(TOO_MANY, 0)]);
    }
}
