//! Messages between a page and its workers.
//!
//! Every runtime has a [`Mailbox`], the only thing about it that other threads
//! can reach. A message port is an [`Endpoint`]: one side of a [`Link`], which
//! keeps the messages on their way to each side. They are in serialised form
//! and owned by the link, so no thread ever sees an object of another one.
//!
//! Ports that stay within one runtime are plain JavaScript objects (see
//! `prelude_work.js`) and have no link.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::Duration;

use crate::databases::Databases;
use crate::event_loop::Activity;
use crate::ffi::{self, MovedStore};
use crate::relay::Line;
use crate::locks::{Asked, LockAnswer, LockBook, LockClient};
use crate::runtime::MemoryPressure;
use crate::strings::js_str;
use crate::workers::{Order, Report};

/// Messages that a runtime may have on the way, and their size for a page and
/// for a worker. Each has its own, so that a worker that floods its page does
/// not keep the page from answering.
const MAX_WAITING: usize = 100_000;
const MAX_WAITING_BYTES: [usize; 2] = [256 << 20, 64 << 20];
/// Ports with a link that a runtime may hold.
const MAX_PORTS: usize = 10_000;
/// What a port in a message counts for: its link, and what is known of that.
const PORT_BYTES: usize = 300;
/// Broadcasts beyond this are not delivered to a receiver that does not run.
const MAX_BROADCAST_BYTES: usize = 64 << 20;

/// What a host gives to be called, from any thread, when something has arrived
/// for a runtime that may be idle.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nothing here panics with a lock held in a state that matters.
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

// ----- mailboxes -----

/// Something for a runtime to look at.
pub(crate) enum Mail {
    /// A system network change, also delivered to sleeping workers.
    Network(bool),
    /// There is a message for this port, or its other end is gone.
    Port(u32),
    /// A message on a broadcast channel.
    Broadcast(u32, Arc<Vec<u8>>),
    /// To the page.
    Report(u32, Report),
    /// An answer about locks, see `locks.rs`.
    Lock(LockAnswer),
    /// Of Web Audio, see `audio`.
    Audio(crate::audio::AudioMail),
    /// Of a connection between pages, see `calls`.
    Call(crate::calls::CallMail),
    /// Of a track, see `capture`.
    Track(crate::capture::TrackMail),
    /// To a worker.
    Order(Order),
    /// To the page: there is something for one of its frames.
    Frame,
    /// Something has happened to a database, or there is a request to answer.
    Database,
    /// What an interrupt has cut off, see `event_loop::put_off`.
    Rest,
    /// V8 has something to do on this thread, see `platform::pump`.
    Platform,
}

#[derive(Default)]
struct Inbox {
    queue: VecDeque<Mail>,
    broadcast_bytes: usize,
    activity: Option<Activity>,
    pressure: Option<MemoryPressure>,
    waker: Option<Waker>,
}

/// Where other threads leave things for a runtime.
#[derive(Default)]
pub(crate) struct Mailbox {
    inbox: Mutex<Inbox>,
    arrived: Condvar,
    /// Whether the queue is not empty, to be read without the lock.
    full: AtomicBool,
    /// Set once a worker has to end.
    stopped: AtomicBool,
}

impl Mailbox {
    /// Retry inbox contention only within the live render deadline.
    pub(crate) fn try_audio(&self, job: crate::audio::AudioMail, until: std::time::Instant) -> bool {
        let mut inbox = loop {
            if let Ok(inbox) = self.inbox.try_lock() {
                break inbox;
            }
            if std::time::Instant::now() >= until {
                return false;
            }
            std::thread::yield_now();
        };
        inbox.queue.push_back(Mail::Audio(job));
        self.full.store(true, Ordering::Release);
        self.arrived.notify_one();
        true
    }

    pub fn push(&self, mail: Mail) {
        let waker = {
            let mut inbox = lock(&self.inbox);
            if let Mail::Broadcast(_, data) = &mail {
                if inbox.broadcast_bytes + data.len() > MAX_BROADCAST_BYTES {
                    return;
                }
                inbox.broadcast_bytes += data.len();
            }
            inbox.queue.push_back(mail);
            self.full.store(true, Ordering::Release);
            inbox.waker.clone()
        };
        self.arrived.notify_all();
        if let Some(wake) = waker {
            wake();
        }
    }

    #[inline]
    pub fn has_mail(&self) -> bool {
        self.full.load(Ordering::Acquire)
    }

    pub fn take(&self) -> Option<Mail> {
        if !self.has_mail() {
            return None;
        }
        let mut inbox = lock(&self.inbox);
        let mail = inbox.queue.pop_front();
        self.full.store(!inbox.queue.is_empty(), Ordering::Release);
        if let Some(Mail::Broadcast(_, data)) = &mail {
            inbox.broadcast_bytes -= data.len();
        }
        mail
    }

    pub fn len(&self) -> usize {
        if self.has_mail() {
            lock(&self.inbox).queue.len()
        } else {
            0
        }
    }

    /// Drops what is there; for a new document.
    pub fn clear(&self) {
        let old = {
            let mut inbox = lock(&self.inbox);
            inbox.broadcast_bytes = 0;
            self.full.store(false, Ordering::Release);
            std::mem::take(&mut inbox.queue)
        };
        drop(old);
    }

    pub fn set_waker(&self, waker: Option<Waker>) {
        lock(&self.inbox).waker = waker;
    }

    /// Leaves a note for the loop of a worker; only the last one counts.
    pub fn set_activity(&self, activity: Activity) {
        lock(&self.inbox).activity = Some(activity);
        self.arrived.notify_all();
    }

    pub fn set_pressure(&self, pressure: MemoryPressure) {
        lock(&self.inbox).pressure = Some(pressure);
        self.arrived.notify_all();
    }

    pub fn take_notes(&self) -> (Option<Activity>, Option<MemoryPressure>) {
        let mut inbox = lock(&self.inbox);
        (inbox.activity.take(), inbox.pressure.take())
    }

    /// Tells a worker to end; what it waits for ends too.
    pub fn stop(&self) {
        let guard = lock(&self.inbox);
        self.stopped.store(true, Ordering::Release);
        drop(guard);
        self.arrived.notify_all();
    }

    #[inline]
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// Sleeps until there is a note, the runtime has to stop or, if `mail`, there is
    /// mail; at most for `time`.
    pub fn wait(&self, mail: bool, time: Option<Duration>) {
        let inbox = lock(&self.inbox);
        let idle = |inbox: &mut Inbox| {
            !((mail && !inbox.queue.is_empty())
                || inbox.activity.is_some()
                || inbox.pressure.is_some()
                || self.is_stopped())
        };
        match time {
            Some(time) => drop(self.arrived.wait_timeout_while(inbox, time, idle)),
            None => drop(self.arrived.wait_while(inbox, idle)),
        }
    }

    /// Sleeps until mail has come for which `take` returns something, and
    /// removes that; the rest stays. `None` if the runtime has to stop.
    pub fn wait_for<T>(&self, pick: impl FnMut(&mut Mail) -> Option<T>) -> Option<T> {
        self.wait_until(None, pick)
    }

    /// As above, with an absolute deadline shared by all parts of an answer.
    pub fn wait_until<T>(&self, until: Option<std::time::Instant>, mut pick: impl FnMut(&mut Mail) -> Option<T>) -> Option<T> {
        let mut inbox = lock(&self.inbox);
        let mut seen = 0;
        loop {
            if self.is_stopped() || until.is_some_and(|end| std::time::Instant::now() >= end) {
                return None;
            }
            while seen < inbox.queue.len() {
                if let Some(found) = pick(&mut inbox.queue[seen]) {
                    inbox.queue.remove(seen);
                    self.full.store(!inbox.queue.is_empty(), Ordering::Release);
                    return Some(found);
                }
                seen += 1;
            }
            inbox = if let Some(end) = until {
                let left = end.checked_duration_since(std::time::Instant::now())?;
                self.arrived.wait_timeout(inbox, left).unwrap_or_else(std::sync::PoisonError::into_inner).0
            } else {
                self.arrived.wait(inbox).unwrap_or_else(std::sync::PoisonError::into_inner)
            };
        }
    }
}

// ----- links -----

/// What a runtime has sent and nobody has received.
#[derive(Default)]
pub(crate) struct OnTheWay {
    waiting: AtomicUsize,
    bytes: AtomicUsize,
}

#[cfg(test)]
impl OnTheWay {
    pub fn bytes(&self) -> usize {
        self.bytes.load(Ordering::Relaxed)
    }
}

/// What the links of a page and its workers have in common.
#[derive(Default)]
pub(crate) struct Family {
    number: std::sync::OnceLock<usize>,
    links: Mutex<Vec<Weak<Link>>>,
    /// By origin.
    databases: Mutex<HashMap<String, Arc<Databases>>>,
    /// Bytes that Web Audio holds, see `audio::nodes::Held`.
    pub sounds: Arc<AtomicUsize>,
    /// The same for files that are to be decoded.
    pub sound_files: Arc<AtomicUsize>,
    /// Locks that are held or waited for, see `locks::Asked`.
    pub locks: AtomicUsize,
}

impl Family {
    // Same-origin frames share the page family. Dedicated workers inherit
    // their creator's key, including for opaque URLs.
    fn cluster(&self, origin: &str) -> String {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let id = self.number.get_or_init(|| NEXT.fetch_add(1, Ordering::Relaxed));
        format!("MSH:{}:{id}:{origin}\0", std::process::id())
    }

    /// The databases of an origin; `ask` is for those of the host.
    pub fn databases(
        &self,
        origin: &str,
        ask: impl FnOnce() -> Option<Arc<Databases>>,
    ) -> Arc<Databases> {
        let mut all = lock(&self.databases);
        if let Some(found) = all.get(origin) {
            return found.clone();
        }
        let found = ask().unwrap_or_else(Databases::in_memory);
        all.insert(origin.to_owned(), found.clone());
        found
    }

    /// Drops all messages on their way. A port in a message that waits at a
    /// port in a message can keep itself alive; this ends that.
    pub fn end(&self) {
        lock(&self.databases).clear();
        let links = std::mem::take(&mut *lock(&self.links));
        for link in links.iter().filter_map(Weak::upgrade) {
            for side in &link.sides {
                let old = std::mem::take(&mut lock(side).queue);
                discard(old.into());
            }
        }
    }
}

pub(crate) fn cluster(shared: &crate::state::Shared) -> String {
    if let Some(key) = shared.inside.as_ref().and_then(|i| i.cluster.as_ref()) {
        return key.clone();
    }
    shared.ports.borrow().family.cluster(shared.origin().key())
}

/// A message in transit.
pub(crate) struct Packet {
    data: Vec<u8>,
    buffers: Vec<MovedStore>,
    ports: Vec<Endpoint>,
    count: Arc<OnTheWay>,
    bytes: usize,
}

impl Packet {
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn ports(&self) -> usize {
        self.ports.len()
    }

    /// One that has come from another process as bytes, to be given so many `ports`. `None`
    /// if too much of that is still on its way, as `count` says.
    pub fn of_bytes(count: &Arc<OnTheWay>, data: Vec<u8>, buffers: Vec<Vec<u8>>, ports: usize) -> Option<Packet> {
        let bytes = data.len() + 256 + ports.saturating_mul(PORT_BYTES) + buffers.iter().map(|b| b.len() + 64).sum::<usize>();
        let waiting = count.waiting.fetch_add(1, Ordering::Relaxed);
        let total = count.bytes.fetch_add(bytes, Ordering::Relaxed).saturating_add(bytes);
        // From here on, dropping it takes back what was counted.
        let buffers = buffers.into_iter().map(MovedStore::of).collect();
        let packet = Packet { data, buffers, ports: Vec::new(), count: count.clone(), bytes };
        (waiting < MAX_WAITING && total <= MAX_WAITING_BYTES[1]).then_some(packet)
    }

    /// Takes it apart. It is not on its way any more.
    pub fn into_parts(mut self) -> (Vec<u8>, Vec<Vec<u8>>, Vec<Endpoint>) {
        let buffers = std::mem::take(&mut self.buffers).into_iter().map(MovedStore::into_bytes).collect();
        (std::mem::take(&mut self.data), buffers, std::mem::take(&mut self.ports))
    }

    pub fn set_ports(&mut self, ports: Vec<Endpoint>) {
        self.ports = ports;
    }
}

impl Drop for Packet {
    fn drop(&mut self) {
        self.count.waiting.fetch_sub(1, Ordering::Relaxed);
        self.count.bytes.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct Side {
    queue: VecDeque<Packet>,
    /// Who receives, once the port has been started.
    home: Option<Home>,
    closed: bool,
}

struct Link {
    sides: [Mutex<Side>; 2],
}

/// Who receives what comes to a port, and under which number.
#[derive(Clone)]
pub(crate) enum Home {
    Runtime(Arc<Mailbox>, u32),
    /// Another process.
    Line(Weak<Line>, u32),
}

impl Home {
    /// There is a message, or the other end is gone.
    fn ring(self) {
        match self {
            Home::Runtime(mailbox, id) => mailbox.push(Mail::Port(id)),
            Home::Line(line, number) => {
                if let Some(line) = line.upgrade() {
                    line.ring(number);
                }
            }
        }
    }
}

/// One of the two ends of a link. Dropping it closes the link.
pub(crate) struct Endpoint {
    link: Arc<Link>,
    side: usize,
}

impl Endpoint {
    pub fn pair(family: &Family) -> (Endpoint, Endpoint) {
        let link = Arc::new(Link {
            sides: Default::default(),
        });
        let mut links = lock(&family.links);
        if links.len() >= 64 && links.len().is_power_of_two() {
            links.retain(|l| l.strong_count() > 0);
        }
        links.push(Arc::downgrade(&link));
        let end = |side| Endpoint {
            link: link.clone(),
            side,
        };
        (end(0), end(1))
    }

    pub fn send(&self, packet: Packet) {
        // Through itself a port cannot arrive anywhere.
        let lost = packet
            .ports
            .iter()
            .any(|p| Arc::ptr_eq(&p.link, &self.link));
        let home = {
            let mut to = lock(&self.link.sides[1 - self.side]);
            if to.closed || lost {
                drop(to);
                return discard(vec![packet]);
            }
            to.queue.push_back(packet);
            to.home.clone()
        };
        if let Some(home) = home {
            home.ring();
        }
    }

    /// Lets messages come to `home` from now on, with those that wait.
    pub fn start_at(&self, home: Home) {
        let waiting = {
            let mut own = lock(&self.link.sides[self.side]);
            if own.home.is_some() {
                return;
            }
            own.home = Some(home.clone());
            own.queue.len()
        };
        // One more if the other end is gone already.
        let gone = usize::from(lock(&self.link.sides[1 - self.side]).closed);
        for _ in 0..waiting + gone {
            home.clone().ring();
        }
    }

    /// The next message, or whether the other end is gone.
    pub fn receive(&self) -> Result<Packet, bool> {
        let packet = lock(&self.link.sides[self.side]).queue.pop_front();
        packet.ok_or_else(|| lock(&self.link.sides[1 - self.side]).closed)
    }

    /// Stops receiving, to be given away.
    fn leave(&self) {
        lock(&self.link.sides[self.side]).home = None;
    }

    /// Closes this end and returns what waited for it.
    fn shut(&self) -> VecDeque<Packet> {
        let queue = {
            let mut own = lock(&self.link.sides[self.side]);
            if own.closed {
                return VecDeque::new();
            }
            own.closed = true;
            own.home = None;
            std::mem::take(&mut own.queue)
        };
        let home = lock(&self.link.sides[1 - self.side]).home.clone();
        if let Some(home) = home {
            home.ring();
        }
        queue
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        let left = self.shut();
        if !left.is_empty() {
            discard(left.into());
        }
    }
}

/// Drops messages, with the ports in them and the messages that wait there,
/// without recursion: script decides how deep that goes.
fn discard(mut packets: Vec<Packet>) {
    while let Some(mut packet) = packets.pop() {
        for port in std::mem::take(&mut packet.ports) {
            packets.extend(port.shut());
        }
    }
}

// ----- broadcast channels -----

struct Member {
    origin: String,
    name: String,
    mailbox: Weak<Mailbox>,
    id: u32,
    /// Its messages go this way, and come from there.
    far: Option<Far>,
}

/// What is called with each message for a channel, from any thread. It does not wait.
pub type CastEar = Box<dyn Fn(Vec<u8>) + Send + Sync>;

/// The way to whoever knows all channels of an origin, where the pages of that have
/// processes of their own. See [`BroadcastGroup::through`].
pub trait BroadcastLine: Send + Sync {
    /// A channel with this name is opened. Returns a number for it, `None` if it cannot be.
    fn join(&self, name: &str, ear: CastEar) -> Option<u64>;
    /// It is closed.
    fn leave(&self, channel: u64);
    /// Says something to all others.
    fn send(&self, channel: u64, data: &[u8]);
    /// Opens the way to the locks of the origin, see [`LockBook`]: a channel for the orders and
    /// answers of one document or worker, with `leave` and `send` as for the others.
    fn locks(&self, ear: CastEar) -> Option<u64> {
        let _ = ear;
        None
    }
}

/// A channel that is open there.
struct Far {
    line: Arc<dyn BroadcastLine>,
    channel: u64,
}

impl Drop for Far {
    fn drop(&mut self) {
        self.line.leave(self.channel);
    }
}

/// Pages that hear each other on `BroadcastChannel`s, as far as they have the
/// same origin. A host that shows several gives all of them the same group,
/// see [`JsHost::broadcast_group`](crate::JsHost::broadcast_group).
#[derive(Clone, Default)]
pub struct BroadcastGroup(Arc<Mutex<Vec<Member>>>, Option<Arc<dyn BroadcastLine>>, Arc<LockBook>);

impl std::fmt::Debug for BroadcastGroup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BroadcastGroup").finish_non_exhaustive()
    }
}

impl BroadcastGroup {
    /// The same for a document whose channels are known elsewhere: all that has the origin
    /// of the document goes through `line`, and nothing of that is delivered here.
    #[must_use]
    pub fn through(&self, line: Arc<dyn BroadcastLine>) -> BroadcastGroup {
        BroadcastGroup(self.0.clone(), Some(line), self.2.clone())
    }

    /// The locks of the same documents, and the way to them if they are kept elsewhere.
    pub(crate) fn locks(&self) -> (&Arc<LockBook>, Option<&Arc<dyn BroadcastLine>>) {
        (&self.2, self.1.as_ref())
    }

    /// `shared` is false if nobody but this page can have the origin. Returns whether the
    /// channel is open.
    fn join(&self, origin: String, shared: bool, name: String, mailbox: &Arc<Mailbox>, id: u32) -> bool {
        let far = match self.1.as_ref().filter(|_| shared) {
            None => None,
            Some(line) => {
                let to = Arc::downgrade(mailbox);
                let ear = move |data| {
                    if let Some(mailbox) = to.upgrade() {
                        mailbox.push(Mail::Broadcast(id, Arc::new(data)));
                    }
                };
                let Some(channel) = line.join(&name, Box::new(ear)) else { return false };
                Some(Far { channel, line: line.clone() })
            }
        };
        let gone: Vec<Member> = {
            let mut members = lock(&self.0);
            let (gone, mut open): (Vec<_>, Vec<_>) = members.drain(..).partition(|m| m.mailbox.strong_count() == 0);
            open.push(Member { origin, name, mailbox: Arc::downgrade(mailbox), id, far });
            *members = open;
            gone
        };
        // Not with the lock: it may take a moment to say so.
        drop(gone);
        true
    }

    fn leave(&self, mailbox: &Arc<Mailbox>, id: Option<u32>) {
        let own = Arc::as_ptr(mailbox);
        let gone: Vec<Member> = {
            let mut members = lock(&self.0);
            let (open, gone) = members.drain(..).partition(|m| m.mailbox.as_ptr() != own || id.is_some_and(|id| id != m.id));
            *members = open;
            gone
        };
        drop(gone);
    }

    /// Sends to all other members of the channel.
    fn send(&self, mailbox: &Arc<Mailbox>, id: u32, data: Vec<u8>) {
        let own = Arc::as_ptr(mailbox);
        let to: Vec<_> = {
            let members = lock(&self.0);
            let is_self = |m: &&Member| m.mailbox.as_ptr() == own && m.id == id;
            let Some(from) = members.iter().find(is_self) else {
                return;
            };
            if let Some(far) = &from.far {
                let (line, channel) = (far.line.clone(), far.channel);
                drop(members);
                return line.send(channel, &data);
            }
            members
                .iter()
                .filter(|m| m.name == from.name && m.origin == from.origin && !is_self(m))
                .filter_map(|m| Some((m.mailbox.upgrade()?, m.id)))
                .collect()
        };
        let data = Arc::new(data);
        for (mailbox, id) in to {
            mailbox.push(Mail::Broadcast(id, data.clone()));
        }
    }
}

// ----- the ports of a runtime -----

/// The ports with a link that script of this runtime holds.
#[derive(Default)]
pub(crate) struct Ports {
    open: HashMap<u32, Endpoint>,
    last: u32,
    sent: Arc<OnTheWay>,
    pub family: Arc<Family>,
    pub group: Option<BroadcastGroup>,
    /// With the first word about a lock.
    pub locks: Option<(LockClient, Asked)>,
}

impl Ports {
    pub fn new(family: Arc<Family>) -> Ports {
        Ports {
            family,
            ..Ports::default()
        }
    }

    fn fits(&self, count: usize) -> bool {
        count <= MAX_PORTS.saturating_sub(self.open.len()) && count <= (u32::MAX - self.last) as usize
    }

    pub fn adopt(&mut self, end: Endpoint) -> Option<u32> {
        if !self.fits(1) {
            return None;
        }
        self.last += 1;
        self.open.insert(self.last, end);
        Some(self.last)
    }

    /// Two ports that belong together.
    pub fn pair(&mut self) -> Option<(u32, u32)> {
        if !self.fits(2) {
            return None;
        }
        let (a, b) = Endpoint::pair(&self.family);
        Some((self.adopt(a)?, self.adopt(b)?))
    }

    pub fn start(&self, id: u32, mailbox: &Arc<Mailbox>) {
        if let Some(end) = self.open.get(&id) {
            end.start_at(Home::Runtime(mailbox.clone(), id));
        }
    }

    pub fn close(&mut self, id: u32) {
        self.open.remove(&id);
    }

    /// Closes everything.
    pub fn clear(&mut self, mailbox: &Arc<Mailbox>) {
        self.open.clear();
        self.locks = None;
        if let Some(group) = self.group.take() {
            group.leave(mailbox, None);
        }
    }
}

// ----- serialising -----

struct Refuse;

impl v8::ValueSerializerImpl for Refuse {
    fn throw_data_clone_error<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        message: v8::Local<'s, v8::String>,
    ) {
        let message = message.to_rust_string_lossy(scope);
        crate::bindings::throw_dom(scope, "DataCloneError", &message);
    }

    fn get_wasm_module_transfer_id(
        &self,
        scope: &mut v8::PinScope<'_, '_>,
        _module: v8::Local<v8::WasmModuleObject>,
    ) -> Option<u32> {
        crate::bindings::throw_dom(scope, "DataCloneError", "a module cannot be cloned");
        None
    }
}

impl v8::ValueDeserializerImpl for Refuse {}

type Buffers<'s> = Vec<v8::Local<'s, v8::ArrayBuffer>>;

/// Serialises a value that `prelude_work.js` has made, which consists of plain
/// data only. The buffers are not in the bytes.
pub(crate) fn write(scope: &v8::PinScope, value: v8::Local<v8::Value>, buffers: &Buffers) -> Option<Vec<u8>> {
    use v8::ValueSerializerHelper;
    let serializer = v8::ValueSerializer::new(scope, Box::new(Refuse));
    serializer.write_header();
    for (i, &buffer) in buffers.iter().enumerate() {
        serializer.transfer_array_buffer(i as u32, buffer);
    }
    let written = serializer.write_value(scope.get_current_context(), value);
    let mut data = serializer.release();
    data.shrink_to_fit();
    written.filter(|&w| w).map(|_| data)
}

/// Undoes [`write`]. The bytes never come from outside the process.
pub(crate) fn read<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: &[u8],
    stores: Vec<MovedStore>,
) -> Option<v8::Local<'s, v8::Value>> {
    use v8::ValueDeserializerHelper;
    let deserializer = v8::ValueDeserializer::new(scope, Box::new(Refuse), data);
    let context = scope.get_current_context();
    deserializer.read_header(context)?;
    for (i, store) in stores.into_iter().enumerate() {
        let buffer = v8::ArrayBuffer::with_backing_store(scope, &store.into_inner());
        deserializer.transfer_array_buffer(i as u32, buffer);
    }
    deserializer.read_value(context)
}

/// The array buffers in a list, or `None` after throwing.
fn buffers_in<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    list: v8::Local<v8::Value>,
) -> Option<Buffers<'s>> {
    let mut found = Vec::new();
    let Ok(list) = v8::Local::<v8::Array>::try_from(list) else {
        return Some(found);
    };
    for i in 0..crate::bindings::list_length(list) {
        let item = list.get_index(scope, i)?;
        let buffer = v8::Local::<v8::ArrayBuffer>::try_from(item).ok();
        match buffer.filter(|b| b.is_detachable() && !b.was_detached()) {
            Some(buffer) => found.push(buffer),
            None => {
                let message = "an ArrayBuffer is detached and could not be cloned";
                crate::bindings::throw_dom(scope, "DataCloneError", message);
                return None;
            }
        }
    }
    Some(found)
}

/// `clone(value, buffers)`: copies a value and moves the buffers.
pub(crate) fn clone<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    value: v8::Local<v8::Value>,
    buffers: v8::Local<v8::Value>,
) -> Option<v8::Local<'s, v8::Value>> {
    let buffers = buffers_in(scope, buffers)?;
    let data = write(scope, value, &buffers)?;
    let stores = buffers.into_iter().map(MovedStore::take).collect();
    read(scope, &data, stores)
}

/// `send(port, value, buffers, ports)`. Throws if that is not possible, and
/// then nothing has happened.
pub(crate) fn send(
    scope: &mut v8::PinScope,
    port: u32,
    value: v8::Local<v8::Value>,
    buffers: v8::Local<v8::Value>,
    ports: v8::Local<v8::Value>,
    restricted: bool,
) -> Option<()> {
    let packet = prepare(scope, value, buffers, ports, restricted)?.finish();
    let shared = ffi::shared(scope);
    match shared.ports.borrow().open.get(&port) {
        Some(end) => end.send(packet),
        None => discard(vec![packet]),
    }
    Some(())
}

/// Reserves the sender's budget without taking anything from script.
pub(crate) fn prepare<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    value: v8::Local<v8::Value>,
    buffers: v8::Local<v8::Value>,
    ports: v8::Local<v8::Value>,
    restricted: bool,
) -> Option<Prepared<'s>> {
    let shared = ffi::shared(scope);
    let buffers = buffers_in(scope, buffers)?;
    let mut ids = Vec::new();
    if let Ok(list) = v8::Local::<v8::Array>::try_from(ports) {
        for i in 0..crate::bindings::list_length(list) {
            ids.push(list.get_index(scope, i)?.uint32_value(scope)?);
        }
    }
    let mut data = write(scope, value, &buffers)?;
    // A V8 header begins with 0xff. The prefix travels through IPC too.
    if restricted {
        let mut tagged = cluster(shared).into_bytes();
        tagged.append(&mut data);
        data = tagged;
    }
    let count = shared.ports.borrow().sent.clone();
    let bytes = data.len() + 256 + ids.len() * PORT_BYTES;
    let waiting = count.waiting.fetch_add(1, Ordering::Relaxed);
    let total = count.bytes.fetch_add(bytes, Ordering::Relaxed) + bytes;
    // From here on, dropping it takes back what was counted.
    let packet = Packet {
        data,
        buffers: Vec::new(),
        ports: Vec::new(),
        count,
        bytes,
    };
    if waiting >= MAX_WAITING || total > MAX_WAITING_BYTES[usize::from(shared.inside.is_some())] {
        let message = "too many messages wait to be received";
        crate::bindings::throw_dom(scope, "QuotaExceededError", message);
        return None;
    }
    Some(Prepared {
        shared,
        packet,
        buffers,
        ids,
    })
}

pub(crate) struct Prepared<'s> {
    shared: &'s crate::state::Shared,
    packet: Packet,
    buffers: Buffers<'s>,
    ids: Vec<u32>,
}

impl Prepared<'_> {
    pub fn lengths(&self) -> (usize, usize, usize) {
        let bytes = self.buffers.iter().fold(self.packet.data.len(), |n, b| n.saturating_add(b.byte_length()));
        (bytes, self.buffers.len(), self.ids.len())
    }

    pub fn finish(self) -> Packet {
        let Self {
            shared,
            mut packet,
            buffers,
            ids,
        } = self;
        packet.buffers = buffers.into_iter().map(MovedStore::take).collect();
        let table = &mut *shared.ports.borrow_mut();
        for id in ids {
            if let Some(end) = table.open.remove(&id) {
                end.leave();
                packet.ports.push(end);
            }
        }
        packet
    }
}

/// Undoes [`Prepared::finish`], in the runtime that receives it: the value and the numbers
/// of the ports.
pub(crate) fn unpack<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    mut packet: Packet,
) -> Option<(v8::Local<'s, v8::Value>, v8::Local<'s, v8::Value>)> {
    let shared = ffi::shared(scope);
    let data = if packet.data.starts_with(b"MSH:") {
        packet.data.strip_prefix(cluster(shared).as_bytes())?
    } else {
        &packet.data
    };
    if !shared.ports.borrow().fits(packet.ports.len()) {
        return None;
    }
    let value = read(scope, data, std::mem::take(&mut packet.buffers))?;
    Some((value, take_ports(scope, &mut packet)?))
}

fn take_ports<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    packet: &mut Packet,
) -> Option<v8::Local<'s, v8::Value>> {
    let shared = ffi::shared(scope);
    let ports: Vec<v8::Local<v8::Value>> = std::mem::take(&mut packet.ports)
        .into_iter()
        .map(|end| {
            let id = shared.ports.borrow_mut().adopt(end)?;
            Some(v8::Integer::new_from_unsigned(scope, id).into())
        })
        .collect::<Option<_>>()?;
    Some(v8::Array::new_with_elements(scope, &ports).into())
}

/// What happens at the hook `receive` of the prelude.
#[derive(Clone, Copy)]
pub(crate) enum Event {
    Message = 0,
    Malformed = 1,
    Closed = 2,
    Broadcast = 3,
    WorkerError = 4,
    WorkerEnded = 5,
    /// From another window: it has to be asked for with `native.posted`.
    Window = 6,
    /// Back to an entry of the session history.
    History = 7,
    /// See `idb.rs`: there is something to do, and the microtasks are done.
    Database = 8,
    Settled = 9,
    /// See `locks.rs`.
    Lock = 10,
    /// See `audio`.
    Audio = 11,
    /// See `calls`.
    Call = 12,
    /// See `capture`.
    Track = 13,
}

/// Calls the hook `receive`; returns whether it answered `true`.
pub(crate) fn tell<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    event: Event,
    id: u32,
    more: &[v8::Local<'s, v8::Value>],
) -> bool {
    let Some(hook) = ffi::shared(scope).state.borrow().hooks.receive.clone() else {
        return false;
    };
    let mut args = vec![
        v8::Integer::new(scope, event as i32).into(),
        v8::Integer::new_from_unsigned(scope, id).into(),
    ];
    args.extend_from_slice(more);
    crate::event_loop::ask_or_report(scope, &hook, &args)
}

/// Delivers the next message of a port to script.
pub(crate) fn deliver(scope: &mut v8::PinScope, id: u32) {
    let shared = ffi::shared(scope);
    let received = match shared.ports.borrow().open.get(&id) {
        Some(end) => end.receive(),
        // It was closed or given away meanwhile.
        None => return,
    };
    let packet = match received {
        Ok(packet) => packet,
        Err(false) => return,
        Err(true) => {
            shared.ports.borrow_mut().close(id);
            tell(scope, Event::Closed, id, &[]);
            return;
        }
    };
    let message = {
        v8::tc_scope!(let tc, scope);
        let message = unpack(tc, packet);
        if message.is_none() {
            let _ = crate::event_loop::caught(tc);
        }
        message
    };
    match message {
        Some((value, ports)) => tell(scope, Event::Message, id, &[value, ports]),
        None => tell(scope, Event::Malformed, id, &[]),
    };
}

pub(crate) fn deliver_broadcast(scope: &mut v8::PinScope, id: u32, data: &[u8]) {
    let none = v8::undefined(scope).into();
    hand_over(scope, Event::Broadcast, id, data, Vec::new(), none);
}

fn hand_over<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    event: Event,
    id: u32,
    data: &[u8],
    buffers: Vec<MovedStore>,
    ports: v8::Local<'s, v8::Value>,
) {
    let value = {
        v8::tc_scope!(let tc, scope);
        let value = read(tc, data, buffers);
        // It can only fail for lack of memory.
        if value.is_none() {
            let _ = crate::event_loop::caught(tc);
        }
        value
    };
    match value {
        Some(value) => tell(scope, event, id, &[value, ports]),
        None => tell(scope, Event::Malformed, id, &[]),
    };
}

// ----- broadcast channels of a runtime -----

/// Asks once for the group that the document is in.
pub(crate) fn find_group(shared: &crate::state::Shared, ports: &mut Ports) {
    if ports.group.is_none() {
        let given = shared.host.borrow_mut().broadcast_group();
        // Frames of the page hear each other in any case.
        let page = || {
            let main = shared.place.main()?;
            let group = &mut main.ports.borrow_mut().group;
            Some(group.get_or_insert_default().clone())
        };
        ports.group = Some(given.or_else(page).unwrap_or_default());
        crate::frames::set_waker(shared);
    }
}

/// `join(name)`: a number for a new `BroadcastChannel`.
pub(crate) fn join(scope: &mut v8::PinScope, name: String) -> Option<u32> {
    let shared = ffi::shared(scope);
    let ports = &mut *shared.ports.borrow_mut();
    find_group(shared, ports);
    let group = ports.group.as_ref()?;
    if lock(&group.0).len() >= MAX_PORTS {
        return None;
    }
    ports.last = ports.last.checked_add(1)?;
    // Those of the page's workers follow its origin. Opaque ones are equal to
    // none, not even to themselves in other pages.
    let origin = shared.origin();
    let of_page = |main: std::rc::Rc<crate::state::Shared>| main.origin() == origin;
    let known = origin.text() != "null";
    let origin = if !known && shared.place.main().is_none_or(of_page) {
        format!("opaque {:p}", Arc::as_ptr(&ports.family))
    } else {
        origin.key().to_owned()
    };
    group.join(origin, known, name, &shared.mail, ports.last).then_some(ports.last)
}

pub(crate) fn leave(scope: &v8::Isolate, id: u32) {
    let shared = ffi::shared(scope);
    if let Some(group) = &shared.ports.borrow().group {
        group.leave(&shared.mail, Some(id));
    }
}

/// `broadcast(channel, value)`
pub(crate) fn broadcast(scope: &mut v8::PinScope, id: u32, value: v8::Local<v8::Value>) {
    let Some(data) = write(scope, value, &Vec::new()) else {
        return;
    };
    let shared = ffi::shared(scope);
    if let Some(group) = &shared.ports.borrow().group {
        group.send(&shared.mail, id, data);
    }
}

/// The error a message about a worker carries, as arguments for [`tell`].
pub(crate) fn error_args<'s>(
    scope: &v8::PinScope<'s, '_>,
    error: &crate::error::JsError,
) -> [v8::Local<'s, v8::Value>; 4] {
    [
        js_str(scope, &error.message).into(),
        js_str(scope, &error.url).into(),
        v8::Integer::new_from_unsigned(scope, error.line).into(),
        v8::Integer::new_from_unsigned(scope, error.column).into(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(count: &Arc<OnTheWay>, ports: Vec<Endpoint>) -> Packet {
        count.waiting.fetch_add(1, Ordering::Relaxed);
        Packet {
            data: Vec::new(),
            buffers: Vec::new(),
            ports,
            count: count.clone(),
            bytes: 0,
        }
    }

    struct MediaHost;

    impl crate::JsHost for MediaHost {
        fn trusted_types(&mut self) -> crate::TrustedTypes { crate::TrustedTypes::Free }
        fn allows_trusted_policy(&mut self, _: &str, _: bool) -> bool { true }
        fn trusted_types_violated(&mut self, _: &str, _: &str) {}
        fn worker_trusted_types(&mut self, _: u32, _: &str) -> Option<crate::TrustedTypes> { None }
        fn worker_types_violated(&mut self, _: u32, _: &str, _: &str) {}
        fn worker_allows_policy(&mut self, _: u32, _: &str, _: bool) -> bool { true }
        fn log(&mut self, _: crate::LogLevel, _: &str) {}
        fn media_source_supports(&mut self, _: &str) -> bool { true }
        fn worker_script(&mut self, r: &crate::WorkerRequest) -> Result<(), String> {
            assert!(r.known);
            Ok(())
        }
    }

    fn media_page() -> crate::JsRuntime {
        let doc = lean_dom::parse_html(b"<p>", None);
        let mut js = crate::JsRuntime::new(Default::default(), Box::new(MediaHost), doc, "https://a.test/").unwrap();
        js.eval(r#"
            var h, result = '', w = new Worker(URL.createObjectURL(new Blob([`
                const handle = new MediaSource().handle;
                onmessage = e => postMessage(e.data instanceof MediaSourceHandle);
                postMessage(handle, [handle]);
            `], {type:'text/javascript'})));
            w.onmessageerror = () => result = 'error';
            w.onmessage = e => {
                if (e.data === true) result = 'returned';
                else { h = e.data; result = 'received'; }
            };
        "#, "test.js").unwrap();
        js
    }

    fn wait_for(js: &mut crate::JsRuntime, condition: &str) {
        let start = std::time::Instant::now();
        while js.eval(condition, "test.js").unwrap() != crate::JsValue::Bool(true) {
            assert!(start.elapsed() < Duration::from_secs(10));
            js.run_until_idle(Duration::from_millis(20));
            js.wait_for_messages(Duration::from_millis(2));
        }
    }

    #[test]
    fn quota_failure_leaves_handle_transferable() {
        let mut js = media_page();
        wait_for(&mut js, "result === 'received'");
        let sent = js.with_scope(|s| ffi::shared(s).ports.borrow().sent.clone());
        sent.waiting.store(MAX_WAITING, Ordering::Relaxed);
        let error = js.eval("try { w.postMessage(h,[h]) } catch(e) { e.name }", "test.js").unwrap();
        assert_eq!(error.to_string(), "QuotaExceededError");
        sent.waiting.store(0, Ordering::Relaxed);
        js.eval("w.postMessage(h,[h])", "test.js").unwrap();
        wait_for(&mut js, "result === 'returned'");
    }

    #[test]
    fn closing_sender_releases_unattached_handle() {
        let mut js = media_page();
        wait_for(&mut js, "result === 'received'");
        js.eval("w.terminate()", "test.js").unwrap();
        let start = std::time::Instant::now();
        while js.with_scope(|s| !ffi::shared(s).ports.borrow().open.is_empty()) {
            assert!(start.elapsed() < Duration::from_secs(10));
            js.run_until_idle(Duration::from_millis(20));
            js.wait_for_messages(Duration::from_millis(2));
        }
    }

    #[test]
    fn foreign_cluster_gets_messageerror_without_adopting_the_handle() {
        let mut js = media_page();
        // Keep the worker's original family alive while simulating a different receiver.
        let _original = js.with_scope(|s| std::mem::take(&mut ffi::shared(s).ports.borrow_mut().family));
        wait_for(&mut js, "result === 'error'");
        assert_eq!(js.with_scope(|s| ffi::shared(s).ports.borrow().open.len()), 1);
    }

    #[test]
    fn media_handle_cluster_keys_separate_pages_and_origins() {
        let family = Family::default();
        let key = family.cluster("https://a.test");
        assert_eq!(key, family.cluster("https://a.test"));
        assert_ne!(key, family.cluster("https://b.test"));
        assert_ne!(key, Family::default().cluster("https://a.test"));
    }

    #[test]
    fn received_ports_share_the_limit_and_close_releases_room() {
        let mut ports = Ports::default();
        for _ in 0..MAX_PORTS / 2 {
            ports.pair().unwrap();
        }
        let (a, b) = Endpoint::pair(&ports.family);
        assert!(ports.adopt(a).is_none());
        ports.close(1);
        assert!(ports.adopt(b).is_some());
    }

    #[test]
    fn deep_nesting_is_dropped_without_recursion() {
        let (family, count) = (Family::default(), Arc::<OnTheWay>::default());
        let (first, mut inner) = Endpoint::pair(&family);
        for _ in 0..200_000 {
            let (a, b) = Endpoint::pair(&family);
            // Waits at `b`, which goes on into the next one.
            a.send(packet(&count, vec![inner]));
            inner = b;
        }
        assert_eq!(count.waiting.load(Ordering::Relaxed), 200_000);
        drop(inner);
        assert_eq!(count.waiting.load(Ordering::Relaxed), 0);
        assert!(lock(&first.link.sides[1]).closed);
    }

    #[test]
    fn a_channel_that_there_is_no_room_for_is_not_open() {
        struct Narrow;
        impl BroadcastLine for Narrow {
            fn join(&self, name: &str, _ear: CastEar) -> Option<u64> {
                (name.len() < 5).then_some(1)
            }
            fn leave(&self, _channel: u64) {}
            fn send(&self, _channel: u64, _data: &[u8]) {}
        }
        let (group, mailbox) = (BroadcastGroup::default().through(Arc::new(Narrow)), Arc::<Mailbox>::default());
        let join = |name: &str, shared: bool| group.join("https://a.test".into(), shared, name.into(), &mailbox, 1);
        assert!(join("news", true) && !join("newspaper", true));
        // One that nobody else can hear does not go there.
        assert!(join("newspaper", false));
        assert_eq!(lock(&group.0).len(), 2);
    }

    #[test]
    fn rings_of_ports_end_with_the_family() {
        let (family, count) = (Family::default(), Arc::<OnTheWay>::default());
        let (a1, a2) = Endpoint::pair(&family);
        let (b1, b2) = Endpoint::pair(&family);
        a1.send(packet(&count, vec![b2]));
        b1.send(packet(&count, vec![a2]));
        drop((a1, b1));
        assert_eq!(count.waiting.load(Ordering::Relaxed), 2);
        family.end();
        assert_eq!(count.waiting.load(Ordering::Relaxed), 0);
        // Through itself, a port goes nowhere.
        let (a, b) = Endpoint::pair(&family);
        a.send(packet(&count, vec![b]));
        assert_eq!(a.receive().err(), Some(true));
        assert_eq!(count.waiting.load(Ordering::Relaxed), 0);
    }
}
