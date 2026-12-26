//! In the browser: the `BroadcastChannel`s of the documents of one page process, see
//! `lean_ipc::cast` and, for the other end, [`casts`](super::casts).
//!
//! | said by the process      | counts because                                      |
//! |--------------------------|-----------------------------------------------------|
//! | the number of a document | the browser has given it to this process; origin and top-level site are those of the browser's record, and one with an origin like no other has no channels here |
//! | the number of a channel  | it names nothing but what this process has opened   |
//! | an order about locks     | the book of locks checks it, and knows the asker by the browser's record; its answers go only to this process and to those it robs, which any script of the origin may do |
//! | a message                | it is bytes for script of the same origin, which reads them as it would read those of its own |
//!
//! A process that does not read what it hears holds up nobody: it has a thread here, and
//! what waits for that has a limit.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};

use lean_ipc::cast::{Cast, Heard, MAX_CAST, MAX_CHANNELS, MAX_NAMES, MAX_PIECE};
use lean_ipc::still::Down;
use lean_js::{LockAnswer, LockBook};

use super::keeper::Tell;
use crate::security::{Documents, Judge};

/// What a message counts besides its bytes while it waits.
const EACH: usize = 128;
/// So much more may wait if it is short answers about locks: whoever does not hear that he has
/// one would keep it from all others.
const FOR_LOCKS: usize = 8 << 20;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The way to one process.
struct Outbox {
    to: mpsc::Sender<(u64, Arc<Vec<u8>>, Option<LockAnswer>)>,
    /// Bytes that wait.
    waiting: Arc<AtomicUsize>,
}

impl Outbox {
    /// With the `answer` that the bytes are from, if they are about locks. Returns whether they are on their way.
    fn push(&self, channel: u64, data: &Arc<Vec<u8>>, answer: Option<LockAnswer>) -> bool {
        let size = data.len() + EACH;
        let most = MAX_CAST + EACH + if answer.as_ref().is_some_and(|a| !a.is_list()) { FOR_LOCKS } else { 0 };
        let more = |held: usize| held.checked_add(size).filter(|sum| *sum <= most);
        self.waiting.fetch_update(Ordering::AcqRel, Ordering::Acquire, more).is_ok() && self.to.send((channel, data.clone(), answer)).is_ok()
    }
}

/// Who may hear each other: origin, top-level site, and name.
type Room = (String, String, String);

struct Member {
    process: u64,
    channel: u64,
    to: Arc<Outbox>,
}

/// All of them, for each profile. There is no room without members.
#[derive(Default)]
struct Air(Mutex<HashMap<Arc<Room>, Vec<Member>>>, Arc<LockBook>);

impl Air {
    /// Keeps only those members of a room.
    fn retain(&self, room: &Room, keep: impl FnMut(&Member) -> bool) {
        let mut rooms = lock(&self.0);
        let Some(members) = rooms.get_mut(room) else { return };
        members.retain(keep);
        if members.is_empty() {
            rooms.remove(room);
        }
    }
}

/// Those of one page process.
pub struct Caster {
    documents: Arc<Documents>,
    tell: Tell,
    process: u64,
    channels: BTreeMap<u64, Arc<Room>>,
    /// Those for locks, and their numbers in the book.
    locks: BTreeMap<u64, u64>,
    /// Bytes of their names.
    names: usize,
    /// With the first one. A process belongs to one profile.
    air: Option<(Arc<Air>, Arc<Outbox>)>,
    /// Who says something, and the pieces that have come.
    coming: (u64, Vec<u8>),
}

impl Caster {
    /// For the process with these documents. `tell` sends to it and waits for room; it
    /// returns `false` if the process is gone.
    pub fn new(documents: Arc<Documents>, tell: impl Fn(u64, Down) -> bool + Send + Sync + 'static) -> Caster {
        static LAST: AtomicU64 = AtomicU64::new(0);
        let process = LAST.fetch_add(1, Ordering::Relaxed);
        Caster { documents, tell: Arc::new(tell), process, channels: BTreeMap::new(), locks: BTreeMap::new(), names: 0, air: None, coming: (0, Vec::new()) }
    }

    /// Does what the process wants. After an error it is not to be listened to any more.
    pub fn take(&mut self, cast: Cast) -> Result<(), String> {
        match cast {
            Cast::Join { channel, document, name } => {
                if self.names + name.len() > MAX_NAMES || !self.has_room_for(channel) {
                    return Err("a channel too many".into());
                }
                let Some(judge) = self.documents.get(document).filter(|judge| !judge.security.origin().is_opaque()) else { return Ok(()) };
                let (air, to) = self.air(&judge)?;
                self.names += name.len();
                let room = Arc::new((judge.security.origin().to_string(), judge.security.cache_site(), name));
                self.channels.insert(channel, room.clone());
                lock(&air.0).entry(room).or_default().push(Member { process: self.process, channel, to });
            }
            Cast::Locks { channel, document } => {
                if !self.has_room_for(channel) {
                    return Err("a channel too many".into());
                }
                let Some(judge) = self.documents.get(document).filter(|judge| !judge.security.origin().is_opaque()) else { return Ok(()) };
                let (air, to) = self.air(&judge)?;
                let room = format!("{} {}", judge.security.origin(), judge.security.cache_site());
                let hear = move |mut answer: LockAnswer| {
                    let data = Arc::new(answer.take());
                    to.push(channel, &data, Some(answer))
                };
                let client = air.1.open(&room, self.process, Box::new(hear));
                self.locks.insert(channel, client);
            }
            Cast::Leave(channel) => {
                if let (Some(client), Some((air, _))) = (self.locks.remove(&channel), &self.air) {
                    air.1.close(client);
                }
                if let (Some(room), Some((air, _))) = (self.channels.remove(&channel), &self.air) {
                    self.names -= room.2.len();
                    air.retain(&room, |m| (m.process, m.channel) != (self.process, channel));
                }
            }
            Cast::Say { channel, bytes, last } => {
                let (says, coming) = &mut self.coming;
                if coming.is_empty() {
                    *says = channel;
                }
                if *says != channel || bytes.is_empty() {
                    return Err("messages for channels that are mixed up".into());
                }
                if coming.len() + bytes.len() > MAX_CAST {
                    return Err("too long a message for a channel".into());
                }
                coming.extend_from_slice(&bytes);
                if last {
                    let data = Arc::new(std::mem::take(coming));
                    if let (Some(client), Some((air, _))) = (self.locks.get(&channel), &self.air) {
                        return air.1.take(*client, &data);
                    }
                    self.say(channel, &data);
                }
            }
        }
        Ok(())
    }

    fn has_room_for(&self, channel: u64) -> bool {
        self.channels.len() + self.locks.len() < MAX_CHANNELS && !self.channels.contains_key(&channel) && !self.locks.contains_key(&channel)
    }

    /// That of the profile, and the way to this process.
    fn air(&mut self, judge: &Judge) -> Result<(Arc<Air>, Arc<Outbox>), String> {
        if self.air.is_none() {
            self.air = Some((judge.client.profile().companion(Air::default), Arc::new(self.outbox()?)));
        }
        self.air.clone().ok_or_else(|| "no way out".into())
    }

    /// To all others in the room of this one.
    fn say(&self, channel: u64, data: &Arc<Vec<u8>>) {
        // One that has no document, or was closed, reaches nobody.
        let (Some((air, _)), Some(room)) = (&self.air, self.channels.get(&channel)) else { return };
        let rooms = lock(&air.0);
        let others = rooms.get(room).into_iter().flatten().filter(|m| (m.process, m.channel) != (self.process, channel));
        // In one go, so that all hear everything in the same order. None of this waits.
        others.for_each(|m| {
            m.to.push(m.channel, data, None);
        });
    }

    fn outbox(&self) -> Result<Outbox, String> {
        let (to, from) = mpsc::channel::<(u64, Arc<Vec<u8>>, Option<LockAnswer>)>();
        let waiting = Arc::new(AtomicUsize::new(0));
        let (tell, less) = (self.tell.clone(), waiting.clone());
        let run = move || {
            while let Ok((channel, data, mut answer)) = from.recv() {
                let mut pieces = data.chunks(MAX_PIECE).peekable();
                while let Some(piece) = pieces.next() {
                    let last = pieces.peek().is_none();
                    if last {
                        // Script may ask for the next list as soon as it has this one.
                        drop(answer.take());
                    }
                    if !tell(channel, Down::Cast(Heard { bytes: piece.to_vec(), last })) {
                        return;
                    }
                }
                less.fetch_sub(data.len() + EACH, Ordering::AcqRel);
            }
        };
        let thread = std::thread::Builder::new().name("page-channels".into()).stack_size(128 << 10);
        thread.spawn(lean_sys::same_job(run)).map_err(|e| e.to_string())?;
        Ok(Outbox { to, waiting })
    }
}

impl Drop for Caster {
    fn drop(&mut self) {
        let Some((air, _)) = &self.air else { return };
        air.1.close_all(self.process);
        // Each once, however many channels are in it.
        let rooms: BTreeSet<&Arc<Room>> = self.channels.values().collect();
        rooms.into_iter().for_each(|room| air.retain(room, |m| m.process != self.process));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use lean_net::{Client, ClientConfig};
    use lean_style::Url;

    use super::*;
    use crate::security::PageSecurity;

    type Said = mpsc::Receiver<(u64, Vec<u8>)>;

    fn process(client: &Arc<Client>, url: &str, headers: &[(String, String)]) -> (Caster, Said) {
        let judge = Judge { security: PageSecurity::new(&Url::parse(url).unwrap(), headers, None), client: client.clone() };
        let (to, said) = mpsc::channel();
        let to = Mutex::new((to, Vec::new()));
        let caster = Caster::new(Arc::new(Documents::new(judge)), move |channel, down| {
            let Down::Cast(Heard { bytes, last }) = down else { panic!("{down:?}") };
            let (to, whole) = &mut *lock(&to);
            whole.extend(bytes);
            !last || to.send((channel, std::mem::take(whole))).is_ok()
        });
        (caster, said)
    }

    fn join(caster: &mut Caster, channel: u64, name: &str) {
        caster.take(Cast::Join { channel, document: lean_ipc::frame_want::FIRST, name: name.into() }).unwrap();
    }

    fn say(caster: &mut Caster, channel: u64, bytes: &[u8]) {
        caster.take(Cast::Say { channel, bytes: bytes.to_vec(), last: true }).unwrap();
    }

    fn hears(said: &Said) -> Option<(u64, Vec<u8>)> {
        said.recv_timeout(Duration::from_millis(500)).ok()
    }

    #[test]
    fn only_the_same_origin_and_name_hear_each_other() {
        let client = Arc::new(Client::new(ClientConfig::default()));
        let (mut one, heard_one) = process(&client, "https://a.test/1", &[]);
        let (mut two, heard_two) = process(&client, "https://a.test/2", &[]);
        let (mut other, heard_other) = process(&client, "https://b.test/", &[]);
        let sandbox = [("content-security-policy".to_owned(), "sandbox allow-scripts".to_owned())];
        let (mut boxed, heard_boxed) = process(&client, "https://a.test/3", &sandbox);
        for caster in [&mut one, &mut two, &mut other, &mut boxed] {
            join(caster, 1, "news");
            join(caster, 2, "else");
        }
        // Two of one process hear each other, too, but none itself.
        join(&mut one, 3, "news");
        say(&mut one, 1, b"hello");
        assert_eq!(hears(&heard_two), Some((1, b"hello".to_vec())));
        assert_eq!(hears(&heard_one), Some((3, b"hello".to_vec())));
        say(&mut boxed, 1, b"boxed");
        say(&mut other, 1, b"other");
        for heard in [&heard_one, &heard_two, &heard_other, &heard_boxed] {
            assert_eq!(hears(heard), None);
        }
        // Long ones come whole.
        let long: Vec<u8> = (0..3 * MAX_PIECE + 5).map(|i| i as u8).collect();
        for (piece, last) in long.chunks(MAX_PIECE).zip([false, false, false, true]) {
            two.take(Cast::Say { channel: 1, bytes: piece.to_vec(), last }).unwrap();
        }
        assert_eq!(hears(&heard_one).map(|h| h.1), Some(long));
        two.take(Cast::Leave(1)).unwrap();
        say(&mut two, 1, b"gone");
        drop(one);
        say(&mut two, 2, b"alone");
        assert_eq!(hears(&heard_two), None);
    }

    #[test]
    fn locks_are_shared_by_the_processes_of_an_origin() {
        let client = Arc::new(Client::new(ClientConfig::default()));
        let (mut one, heard_one) = process(&client, "https://a.test/1", &[]);
        let (mut two, heard_two) = process(&client, "https://a.test/2", &[]);
        let (mut other, heard_other) = process(&client, "https://b.test/", &[]);
        for caster in [&mut one, &mut two, &mut other] {
            caster.take(Cast::Locks { channel: 1, document: lean_ipc::frame_want::FIRST }).unwrap();
            say(caster, 1, &[0, 7, 0, 0, 0, 0, b'x']);
        }
        let granted = Some((1, vec![0, 7, 0, 0, 0]));
        assert_eq!((hears(&heard_one), hears(&heard_other)), (granted.clone(), granted.clone()));
        assert_eq!(hears(&heard_two), None);
        // The end of a process frees what it held.
        drop(one);
        assert_eq!(hears(&heard_two), granted);
        assert!(two.take(Cast::Say { channel: 1, bytes: vec![9], last: true }).is_err());
    }

    #[test]
    fn a_grant_arrives_though_too_much_waits() {
        let client = Arc::new(Client::new(ClientConfig::default()));
        let (mut one, _heard) = process(&client, "https://a.test/1", &[]);
        let judge = Judge { security: PageSecurity::new(&Url::parse("https://a.test/2").unwrap(), &[], None), client: client.clone() };
        let ((to, said), gate) = (mpsc::channel(), Arc::new(Mutex::new(())));
        let (to, opens) = (Mutex::new(to), gate.clone());
        // It does not read for now.
        let mut two = Caster::new(Arc::new(Documents::new(judge)), move |channel, down| {
            drop(lock(&opens));
            let Down::Cast(Heard { bytes, last }) = down else { panic!("{down:?}") };
            !last || lock(&to).send((channel, bytes.len())).is_ok()
        });
        let closed = lock(&gate);
        for caster in [&mut one, &mut two] {
            join(caster, 1, "news");
            caster.take(Cast::Locks { channel: 2, document: lean_ipc::frame_want::FIRST }).unwrap();
            say(caster, 2, &[0, 7, 0, 0, 0, 0, b'x']);
        }
        say(&mut one, 1, &vec![0; MAX_CAST]);
        say(&mut one, 1, b"this one is lost");
        say(&mut one, 2, &[1, 7, 0, 0, 0, 0]);
        drop(closed);
        let heard: Vec<(u64, usize)> = std::iter::from_fn(|| said.recv_timeout(Duration::from_millis(500)).ok()).collect();
        assert_eq!(heard, [(1, MAX_PIECE), (2, 5)]);
    }

    #[test]
    fn a_process_has_no_more_locks_however_many_ask() {
        let client = Arc::new(Client::new(ClientConfig::default()));
        let (mut one, heard) = process(&client, "https://a.test/1", &[]);
        let mut order = vec![0, 0, 0, 0, 0, 1];
        order.resize(6 + MAX_PIECE / 2, b'x');
        for channel in 0..300 {
            one.take(Cast::Locks { channel, document: lean_ipc::frame_want::FIRST }).unwrap();
            say(&mut one, channel, &order);
        }
        let kinds: Vec<u8> = (0..300).map(|_| hears(&heard).unwrap().1[0]).collect();
        let granted = kinds.iter().filter(|kind| **kind == 0).count();
        assert!((100..150).contains(&granted) && kinds.iter().all(|kind| [0, 4].contains(kind)), "{granted}");
        // Its end leaves room for others.
        drop(one);
        let (mut two, heard) = process(&client, "https://a.test/2", &[]);
        two.take(Cast::Locks { channel: 0, document: lean_ipc::frame_want::FIRST }).unwrap();
        order[5] = 0;
        say(&mut two, 0, &order);
        assert_eq!(hears(&heard).map(|h| h.1[0]), Some(0));
    }

    #[test]
    fn names_have_a_limit_and_leave_nothing_behind() {
        let client = Arc::new(Client::new(ClientConfig::default()));
        let (mut one, _heard) = process(&client, "https://a.test/1", &[]);
        let long = |i: u64| format!("{i:02}{}", "x".repeat(MAX_NAMES / 16 - 2));
        (0..16).for_each(|i| join(&mut one, i, &long(i)));
        let more = |one: &mut Caster, channel: u64| one.take(Cast::Join { channel, document: lean_ipc::frame_want::FIRST, name: "x".into() });
        assert!(more(&mut one, 16).is_err());
        one.take(Cast::Leave(0)).unwrap();
        more(&mut one, 16).unwrap();
        // Two in one room.
        more(&mut one, 17).unwrap();
        let air = client.profile().companion(Air::default);
        assert_eq!(lock(&air.0).len(), 16);
        one.take(Cast::Leave(16)).unwrap();
        assert_eq!(lock(&air.0).len(), 16);
        drop(one);
        assert!(lock(&air.0).is_empty());
    }

    #[test]
    fn a_process_that_mixes_messages_is_not_heard_any_more() {
        let client = Arc::new(Client::new(ClientConfig::default()));
        let (mut one, _heard) = process(&client, "https://a.test/1", &[]);
        join(&mut one, 1, "x");
        join(&mut one, 2, "x");
        assert!(one.take(Cast::Join { channel: 1, document: 0, name: String::new() }).is_err());
        one.take(Cast::Say { channel: 1, bytes: vec![1], last: false }).unwrap();
        assert!(one.take(Cast::Say { channel: 2, bytes: vec![1], last: true }).is_err());
    }
}
