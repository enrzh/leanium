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

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::bindings::{throw_dom, Args, Ret, Scope};
use crate::ffi;
use crate::messages::{self, BroadcastLine, CastEar, Event, Family, Mail};
use crate::strings::{js_str, to_text};

/// Longest name of a lock.
const MAX_NAME: usize = 64 << 10;
/// The most that one document or worker has.
const OF_CLIENT: Load = Load { requests: 10_000, text: 2 << 20 };
/// The same for all that come from one page or page process, and for all that share locks: so
/// much is looked through at most when one of them goes, and an answer to `query()` has at most
/// so many bytes.
const OF_OWNER: Load = Load { requests: 20_000, text: 4 << 20 };
const OF_ROOM: Load = Load { requests: 50_000, text: 8 << 20 };
/// Bytes of answers to `query()` that are on their way to one owner.
const MAX_LISTED: usize = 32 << 20;
/// What such an answer has for each request besides the name, and at all.
const EACH: usize = 100;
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

/// Requests, held or waiting, and the bytes that an answer to `query()` needs for them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Load {
    requests: usize,
    text: usize,
}

impl Load {
    fn has_room_for(self, text: usize, most: Load) -> bool {
        self.requests < most.requests && self.text + text <= most.text
    }

    fn more(&mut self, text: usize) {
        self.requests += 1;
        self.text += text;
    }

    fn less(&mut self, text: usize) {
        self.requests = self.requests.saturating_sub(1);
        self.text = self.text.saturating_sub(text);
    }
}

/// What a request for this lock needs.
fn text_of(name: &str) -> usize {
    let bytes = |c: char| match c {
        '"' | '\\' => 2,
        c if c < ' ' => 6,
        c => c.len_utf8(),
    };
    EACH + name.chars().map(bytes).sum::<usize>()
}

/// An answer to `query()` on its way.
struct Listed {
    of_owner: Arc<AtomicUsize>,
    of_client: Arc<AtomicBool>,
    bytes: usize,
}

impl Listed {
    /// `None` if the client has not got the last one yet, or its owner has too many to get.
    fn begin(of_owner: &Arc<AtomicUsize>, of_client: &Arc<AtomicBool>, bytes: usize) -> Option<Listed> {
        if of_client.swap(true, Ordering::AcqRel) {
            return None;
        }
        let mut new = Listed { of_owner: of_owner.clone(), of_client: of_client.clone(), bytes: 0 };
        let more = |all: usize| all.checked_add(bytes).filter(|sum| *sum <= MAX_LISTED);
        of_owner.try_update(Ordering::AcqRel, Ordering::Acquire, more).ok()?;
        new.bytes = bytes;
        Some(new)
    }
}

impl Drop for Listed {
    fn drop(&mut self) {
        self.of_owner.fetch_sub(self.bytes, Ordering::AcqRel);
        self.of_client.store(false, Ordering::Release);
    }
}

/// An answer of a [`LockBook`]. As long as one with a list is there, who asked gets no other:
/// it is to be dropped once it has arrived.
pub struct LockAnswer {
    bytes: Vec<u8>,
    listed: Option<Listed>,
}

impl std::fmt::Debug for LockAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LockAnswer").finish_non_exhaustive()
    }
}

impl LockAnswer {
    /// Takes the bytes out.
    pub fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.bytes)
    }

    /// Whether it is a list of locks, which may be long. All others have a few bytes, and it
    /// matters that they arrive.
    pub fn is_list(&self) -> bool {
        self.listed.is_some()
    }
}

/// What is called with each answer, from any thread and with the book open. It does not wait.
/// Returns whether the answer will arrive.
pub type LockEar = Box<dyn Fn(LockAnswer) -> bool + Send + Sync>;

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

/// All locks of those who share them. There is none without a lock.
#[derive(Default)]
struct Room {
    locks: BTreeMap<Arc<str>, Lock>,
    load: Load,
}

/// A page or page process.
#[derive(Default)]
struct Owner {
    clients: usize,
    load: Load,
    listed: Arc<AtomicUsize>,
}

struct Client {
    owner: u64,
    room: Arc<str>,
    /// What script knows it by.
    name: String,
    ear: LockEar,
    /// The names of what it holds and waits for.
    requests: HashMap<u32, Arc<str>>,
    load: Load,
    listed: Arc<AtomicBool>,
}

impl Client {
    fn tell(&self, kind: u8, id: u32) -> bool {
        self.say(kind, id, "", None)
    }

    fn say(&self, kind: u8, id: u32, text: &str, listed: Option<Listed>) -> bool {
        let mut bytes = Vec::with_capacity(HEAD + text.len());
        bytes.push(kind);
        bytes.extend_from_slice(&id.to_le_bytes());
        bytes.extend_from_slice(text.as_bytes());
        (self.ear)(LockAnswer { bytes, listed })
    }
}

#[derive(Default)]
struct Inner {
    clients: HashMap<u64, Client>,
    owners: HashMap<u64, Owner>,
    rooms: HashMap<Arc<str>, Room>,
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
    /// partition, share locks. `owner` is the same for all of one page or page process, which
    /// have limits together. Returns the number for it.
    pub fn open(&self, room: &str, owner: u64, ear: LockEar) -> u64 {
        let mut random = [0_u8; 16];
        // Without randomness, names are only less unique.
        let _ = getrandom::fill(&mut random);
        let n = u128::from_le_bytes(random);
        let name = format!("{:08x}-{:04x}-4{:03x}-a{:03x}-{:012x}", n as u32, (n >> 32) as u16, (n >> 48) & 0xfff, (n >> 60) & 0xfff, (n >> 72) & 0xffff_ffff_ffff);
        let inner = &mut *self.inner();
        inner.last += 1;
        let room = inner.rooms.get_key_value(room).map_or_else(|| room.into(), |(known, _)| known.clone());
        inner.owners.entry(owner).or_default().clients += 1;
        let client = Client { owner, room, name, ear, requests: HashMap::new(), load: Load::default(), listed: Arc::default() };
        inner.clients.insert(inner.last, client);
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
        self.inner().close(&[client]);
    }

    /// The same for all of an owner.
    pub fn close_all(&self, owner: u64) {
        let inner = &mut *self.inner();
        let gone: Vec<u64> = inner.clients.iter().filter(|(_, c)| c.owner == owner).map(|(id, _)| *id).collect();
        inner.close(&gone);
    }
}

impl Inner {
    fn close(&mut self, gone: &[u64]) {
        let mut places = BTreeSet::new();
        for client in gone {
            let Some(from) = self.clients.get(client) else { continue };
            let (owner, ids) = (from.owner, from.requests.keys().copied().collect::<Vec<u32>>());
            places.extend(ids.into_iter().filter_map(|id| self.forget(*client, id)));
            self.clients.remove(client);
            if let Some(from) = self.owners.get_mut(&owner) {
                from.clients -= 1;
                if from.clients == 0 {
                    self.owners.remove(&owner);
                }
            }
        }
        // Each lock is looked through once, however many had to do with it.
        let gone: HashSet<u64> = gone.iter().copied().collect();
        for (room, name) in places {
            self.remove(&room, &name, |r| gone.contains(&r.client));
        }
    }

    /// Takes a request from its client and from all counts. Returns the room and the name.
    fn forget(&mut self, client: u64, id: u32) -> Option<(Arc<str>, Arc<str>)> {
        let from = self.clients.get_mut(&client)?;
        let name = from.requests.remove(&id)?;
        let text = text_of(&name);
        from.load.less(text);
        if let Some(owner) = self.owners.get_mut(&from.owner) {
            owner.load.less(text);
        }
        if let Some(room) = self.rooms.get_mut(&from.room) {
            room.load.less(text);
        }
        Some((from.room.clone(), name))
    }

    fn ask(&mut self, client: u64, id: u32, flags: u8, name: &str) {
        let Some(asker) = self.clients.get_mut(&client) else { return };
        let Some(owner) = self.owners.get_mut(&asker.owner) else { return };
        let known = self.rooms.get(&asker.room);
        let text = text_of(name);
        let fits = asker.load.has_room_for(text, OF_CLIENT)
            && owner.load.has_room_for(text, OF_OWNER)
            && known.map_or(Load::default(), |r| r.load).has_room_for(text, OF_ROOM);
        if !fits || asker.requests.contains_key(&id) {
            asker.tell(TOO_MANY, id);
            return;
        }
        let known = known.and_then(|r| r.locks.get_key_value(name));
        let shared = flags & SHARED != 0;
        if flags & IF_FREE != 0 && known.is_some_and(|(_, l)| !l.waiting.is_empty() || !l.is_free_for(shared)) {
            asker.tell(TAKEN, id);
            return;
        }
        let name: Arc<str> = known.map_or_else(|| name.into(), |(known, _)| known.clone());
        asker.requests.insert(id, name.clone());
        asker.load.more(text);
        owner.load.more(text);
        let place = asker.room.clone();
        let room = self.rooms.entry(place.clone()).or_default();
        room.load.more(text);
        let lock = room.locks.entry(name.clone()).or_default();
        let request = Request { client, id, shared };
        if flags & STEAL != 0 {
            lock.waiting.push_front(request);
            for old in std::mem::take(&mut lock.held) {
                self.forget(old.client, old.id);
                if let Some(robbed) = self.clients.get(&old.client) {
                    robbed.tell(STOLEN, old.id);
                }
            }
        } else {
            lock.waiting.push_back(request);
        }
        self.go_on(&place, &name);
    }

    /// Gives a lock to all that can have it now, in their order.
    fn go_on(&mut self, room: &str, name: &str) {
        let Some(here) = self.rooms.get_mut(room) else { return };
        // Those who will not hear of it: nobody would ever give it back.
        let mut deaf = Vec::new();
        if let Some(lock) = here.locks.get_mut(name) {
            while let Some(next) = lock.waiting.pop_front() {
                // Of those held, one says for all whether they are shared.
                if lock.held.first().is_some_and(|r| !(r.shared && next.shared)) {
                    lock.waiting.push_front(next);
                    break;
                }
                if self.clients.get(&next.client).is_some_and(|c| c.tell(GRANTED, next.id)) {
                    lock.held.push(next);
                } else {
                    deaf.push(next);
                }
            }
            if lock.held.is_empty() {
                here.locks.remove(name);
            }
        }
        if here.locks.is_empty() {
            self.rooms.remove(room);
        }
        for r in deaf {
            self.forget(r.client, r.id);
        }
    }

    fn remove(&mut self, room: &str, name: &str, is_gone: impl Fn(&Request) -> bool) {
        if let Some(lock) = self.rooms.get_mut(room).and_then(|r| r.locks.get_mut(name)) {
            lock.held.retain(|r| !is_gone(r));
            lock.waiting.retain(|r| !is_gone(r));
            self.go_on(room, name);
        }
    }

    fn give_back(&mut self, client: u64, id: u32) {
        // It may have been stolen.
        let Some((room, name)) = self.forget(client, id) else { return };
        self.remove(&room, &name, |r| r.is(client, id));
    }

    /// The answer to `query()`, as JSON.
    fn list(&self, client: u64, id: u32) {
        let Some(asker) = self.clients.get(&client) else { return };
        let Some(owner) = self.owners.get(&asker.owner) else { return };
        let room = self.rooms.get(&asker.room);
        let size = EACH + room.map_or(0, |r| r.load.text);
        let Some(listed) = Listed::begin(&owner.listed, &asker.listed, size) else {
            asker.tell(TOO_MANY, id);
            return;
        };
        let mut text = String::with_capacity(size);
        for (is_waiting, title) in [(false, "{\"held\":["), (true, "],\"pending\":[")] {
            text.push_str(title);
            let mut is_first = true;
            for (name, lock) in room.into_iter().flat_map(|r| &r.locks) {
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
        if !asker.say(LISTED, id, &text, Some(listed)) {
            asker.tell(TOO_MANY, id);
        }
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

/// What it holds and waits for by its own account, which the page has together with its workers
/// and frames: while there is something, others may wait for them.
pub(crate) struct Asked(HashSet<u32>, Arc<Family>);

impl Asked {
    fn add(&mut self, id: u32) {
        if self.0.insert(id) {
            self.1.locks.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn remove(&mut self, id: u32) {
        if self.0.remove(&id) {
            self.1.locks.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        self.1.locks.fetch_sub(self.0.len(), Ordering::Relaxed);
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
        let hear: LockEar = Box::new(move |answer| to.upgrade().map(|mail| mail.push(Mail::Lock(answer))).is_some());
        let client = match group.locks() {
            (_, Some(line)) => {
                let ear: CastEar = Box::new(move |bytes| {
                    hear(LockAnswer { bytes, listed: None });
                });
                line.locks(ear).map(|channel| LockClient::Far(line.clone(), channel))
            }
            // A page and its workers and frames have this in common for as long as they are there.
            (book, None) => Some(LockClient::Here(book.clone(), book.open(origin.key(), Arc::as_ptr(&ports.family) as u64, hear))),
        };
        ports.locks = client.map(|client| (client, Asked(HashSet::new(), ports.family.clone())));
    }
    let Some((client, asked)) = &mut ports.locks else { return rv.set_bool(false) };
    match kind as u8 {
        ASK => asked.add(id),
        GIVE_BACK => asked.remove(id),
        _ => {}
    }
    let mut order = Vec::with_capacity(HEAD + name.len());
    order.push(kind as u8);
    order.extend_from_slice(&id.to_le_bytes());
    order.push(flags as u8);
    order.extend_from_slice(name.as_bytes());
    client.order(&order);
    rv.set_bool(true);
}

/// Hands an answer to script.
pub(crate) fn deliver(scope: &mut v8::PinScope, mut answer: LockAnswer) {
    let bytes = answer.take();
    // Script may ask for the next one at once.
    drop(answer);
    let Some((&[kind, a, b, c, d], text)) = bytes.split_first_chunk::<5>() else { return };
    let id = u32::from_le_bytes([a, b, c, d]);
    if let Some((_, asked)) = ffi::shared(scope).ports.borrow_mut().locks.as_mut().filter(|_| matches!(kind, TAKEN | STOLEN | TOO_MANY)) {
        asked.remove(id);
    }
    let text = js_str(scope, &String::from_utf8_lossy(text));
    let kind = v8::Integer::new(scope, i32::from(kind));
    messages::tell(scope, Event::Lock, id, &[kind.into(), text.into()]);
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    struct Seat {
        book: Arc<LockBook>,
        client: u64,
        heard: mpsc::Receiver<LockAnswer>,
    }

    impl Seat {
        fn new(book: &Arc<LockBook>, room: &str) -> Seat {
            Seat::of(book, room, 1)
        }

        fn of(book: &Arc<LockBook>, room: &str, owner: u64) -> Seat {
            let (to, heard) = mpsc::channel();
            let to = Mutex::new(to);
            let ear: LockEar = Box::new(move |a| to.lock().unwrap().send(a).is_ok());
            Seat { book: book.clone(), client: book.open(room, owner, ear), heard }
        }

        fn say(&self, kind: u8, id: u8, flags: u8, name: &str) {
            let mut order = vec![kind, id, 0, 0, 0, flags];
            order.extend_from_slice(name.as_bytes());
            self.book.take(self.client, &order).unwrap();
        }

        /// Kinds and numbers of what has come.
        fn hears(&self) -> Vec<(u8, u8)> {
            self.heard.try_iter().map(|mut a| a.take()).map(|a| (a[0], a[1])).collect()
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
        let answer = b.heard.try_recv().unwrap().take();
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
        let most = (OF_CLIENT.text / text_of(&long)) as u8;
        (0..=most).for_each(|i| a.say(ASK, i, SHARED, &long));
        let heard = a.hears();
        assert_eq!((heard[most as usize - 1], heard[most as usize]), ((GRANTED, most - 1), (TOO_MANY, most)));
        a.say(ASK, 0, SHARED, "x");
        assert_eq!(a.hears(), [(TOO_MANY, 0)]);
    }

    #[test]
    fn owners_and_rooms_have_limits_of_their_own() {
        let book = Arc::<LockBook>::default();
        // Each of these characters becomes six.
        let long = "\u{1}".repeat(MAX_NAME);
        let ask = |owner: u64, room: &str| {
            let seat = Seat::of(&book, room, owner);
            (0..5).for_each(|i| seat.say(ASK, i, SHARED, &long));
            let granted = seat.hears().iter().filter(|a| a.0 == GRANTED).count();
            (seat, granted)
        };
        let count = |from: &[(Seat, usize)]| from.iter().map(|s| s.1).sum::<usize>();
        let one: Vec<_> = (0..4).map(|_| ask(1, "a")).collect();
        assert_eq!(count(&one), OF_OWNER.text / text_of(&long));
        let others: Vec<_> = (2..5).flat_map(|owner| [ask(owner, "a"), ask(owner, "a")]).collect();
        assert_eq!(count(&one) + count(&others), OF_ROOM.text / text_of(&long));
        assert_eq!(ask(9, "b").1, 5);
        // All of an owner goes at once.
        book.close_all(1);
        assert_eq!(book.inner().rooms["a"].load.requests, count(&others));
        assert!(!book.inner().owners.contains_key(&1));
        assert_eq!(ask(9, "a").1, 5);
        (2..10).for_each(|owner| book.close_all(owner));
        let inner = book.inner();
        assert!(inner.rooms.is_empty() && inner.owners.is_empty() && inner.clients.is_empty());
    }

    #[test]
    fn a_list_is_there_once_for_each_who_asks() {
        let book = Arc::<LockBook>::default();
        let (a, b) = (Seat::new(&book, "a"), Seat::new(&book, "a"));
        a.say(ASK, 1, 0, "\u{1}\"x");
        a.say(ASK, 2, 0, "\u{1}\"x");
        a.hears();
        a.say(LIST, 3, 0, "");
        let mut first = a.heard.try_recv().unwrap();
        assert!(first.is_list() && first.take().len() <= HEAD + 2 * text_of("\u{1}\"x") + EACH);
        // Taking the bytes is not all of it.
        a.say(LIST, 4, 0, "");
        b.say(LIST, 1, 0, "");
        assert_eq!((a.hears(), b.hears()), (vec![(TOO_MANY, 4)], vec![(LISTED, 1)]));
        drop(first);
        a.say(LIST, 5, 0, "");
        assert_eq!(a.hears(), [(LISTED, 5)]);
        assert_eq!(book.inner().owners[&1].listed.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_lock_does_not_go_to_who_cannot_hear_of_it() {
        let book = Arc::<LockBook>::default();
        let (a, mut b, c) = (Seat::new(&book, "a"), Seat::new(&book, "a"), Seat::new(&book, "a"));
        for seat in [&a, &b, &c] {
            seat.say(ASK, 1, 0, "x");
        }
        b.heard = mpsc::channel().1;
        a.say(GIVE_BACK, 1, 0, "");
        assert_eq!(c.hears(), [(GRANTED, 1)]);
        assert!(book.inner().clients[&b.client].requests.is_empty());
        assert_eq!(book.inner().owners[&1].load.requests, 1);
    }
}
