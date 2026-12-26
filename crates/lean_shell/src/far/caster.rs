//! In the browser: the `BroadcastChannel`s of the documents of one page process, see
//! `lean_ipc::cast` and, for the other end, [`casts`](super::casts).
//!
//! | said by the process      | counts because                                      |
//! |--------------------------|-----------------------------------------------------|
//! | the number of a document | the browser has given it to this process; origin and top-level site are those of the browser's record, and one with an origin like no other has no channels here |
//! | the number of a channel  | it names nothing but what this process has opened   |
//! | a message                | it is bytes for script of the same origin, which reads them as it would read those of its own |
//!
//! A process that does not read what it hears holds up nobody: it has a thread here, and
//! what waits for that has a limit.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};

use lean_ipc::cast::{Cast, Heard, MAX_CAST, MAX_PIECE};
use lean_ipc::still::Down;

use super::keeper::Tell;
use crate::security::Documents;

/// Most channels of one process, as `lean_js` has it for one page.
const MAX_CHANNELS: usize = 10_000;
/// What a message counts besides its bytes while it waits.
const EACH: usize = 128;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The way to one process.
struct Outbox {
    to: mpsc::Sender<(u64, Arc<Vec<u8>>)>,
    /// Bytes that wait.
    waiting: Arc<AtomicUsize>,
}

impl Outbox {
    fn push(&self, channel: u64, data: &Arc<Vec<u8>>) {
        let size = data.len() + EACH;
        let more = |held: usize| held.checked_add(size).filter(|sum| *sum <= MAX_CAST + EACH);
        if self.waiting.fetch_update(Ordering::AcqRel, Ordering::Acquire, more).is_ok() {
            let _ = self.to.send((channel, data.clone()));
        }
    }
}

/// Who may hear each other: origin, top-level site, and name.
type Room = (String, String, String);

struct Member {
    room: Room,
    process: u64,
    channel: u64,
    to: Arc<Outbox>,
}

/// All of them, for each profile.
#[derive(Default)]
struct Air(Mutex<Vec<Member>>);

/// Those of one page process.
pub struct Caster {
    documents: Arc<Documents>,
    tell: Tell,
    process: u64,
    channels: BTreeSet<u64>,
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
        Caster { documents, tell: Arc::new(tell), process, channels: BTreeSet::new(), air: None, coming: (0, Vec::new()) }
    }

    /// Does what the process wants. After an error it is not to be listened to any more.
    pub fn take(&mut self, cast: Cast) -> Result<(), String> {
        match cast {
            Cast::Join { channel, document, name } => {
                if self.channels.len() >= MAX_CHANNELS || self.channels.contains(&channel) {
                    return Err("a channel too many".into());
                }
                let Some(judge) = self.documents.get(document).filter(|judge| !judge.security.origin().is_opaque()) else { return Ok(()) };
                let (air, to) = match &self.air {
                    Some(known) => known.clone(),
                    None => {
                        let made = (judge.client.profile().companion(Air::default), Arc::new(self.outbox()?));
                        self.air.insert(made).clone()
                    }
                };
                let room = (judge.security.origin().to_string(), judge.security.cache_site(), name);
                self.channels.insert(channel);
                lock(&air.0).push(Member { room, process: self.process, channel, to });
            }
            Cast::Leave(channel) => {
                if let Some((air, _)) = self.air.as_ref().filter(|_| self.channels.remove(&channel)) {
                    lock(&air.0).retain(|m| (m.process, m.channel) != (self.process, channel));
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
                    self.say(channel, &data);
                }
            }
        }
        Ok(())
    }

    /// To all others in the room of this one.
    fn say(&self, channel: u64, data: &Arc<Vec<u8>>) {
        let Some((air, _)) = &self.air else { return };
        let all = lock(&air.0);
        let is_self = |m: &&Member| (m.process, m.channel) == (self.process, channel);
        // One that has no document, or was closed, reaches nobody.
        let Some(from) = all.iter().find(is_self) else { return };
        // In one go, so that all hear everything in the same order. None of this waits.
        all.iter().filter(|m| m.room == from.room && !is_self(m)).for_each(|m| m.to.push(m.channel, data));
    }

    fn outbox(&self) -> Result<Outbox, String> {
        let (to, from) = mpsc::channel::<(u64, Arc<Vec<u8>>)>();
        let waiting = Arc::new(AtomicUsize::new(0));
        let (tell, less) = (self.tell.clone(), waiting.clone());
        let run = move || {
            while let Ok((channel, data)) = from.recv() {
                let mut pieces = data.chunks(MAX_PIECE).peekable();
                while let Some(piece) = pieces.next() {
                    if !tell(channel, Down::Cast(Heard { bytes: piece.to_vec(), last: pieces.peek().is_none() })) {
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
        if let Some((air, _)) = &self.air {
            lock(&air.0).retain(|m| m.process != self.process);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use lean_net::{Client, ClientConfig};
    use lean_style::Url;

    use super::*;
    use crate::security::{Judge, PageSecurity};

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
