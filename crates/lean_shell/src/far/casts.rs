//! In the process of a page: the `BroadcastChannel`s of its documents, and their locks. Who hears whom is
//! for the browser to say, see `lean_ipc::cast` and, for the other end,
//! [`caster`](super::caster).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lean_ipc::cast::{Cast, Heard, MAX_CAST, MAX_CHANNELS, MAX_NAME, MAX_NAMES, MAX_PIECE};
use lean_ipc::still::Up;
use lean_js::{BroadcastLine, CastEar};

use super::keep::next_number;
use super::line;

struct Channel {
    ear: Arc<CastEar>,
    /// What has come of the next message.
    coming: Vec<u8>,
    /// The length of its name.
    name: usize,
}

/// Those that are open. The browser counts them, too, and hears no more of a process that has
/// more than it may, so one counts here from before the browser hears of it until after.
struct Channels {
    open: BTreeMap<u64, Channel>,
    /// Bytes of their names.
    names: usize,
}

impl Channels {
    fn add(&mut self, channel: u64, name: usize, ear: CastEar) -> bool {
        let fits = name <= MAX_NAME && self.open.len() < MAX_CHANNELS && self.names + name <= MAX_NAMES;
        if fits {
            self.names += name;
            self.open.insert(channel, Channel { ear: Arc::new(ear), coming: Vec::new(), name });
        }
        fits
    }

    fn remove(&mut self, channel: u64) -> Option<Channel> {
        let gone = self.open.remove(&channel)?;
        self.names -= gone.name;
        Some(gone)
    }
}

static CHANNELS: Mutex<Channels> = Mutex::new(Channels { open: BTreeMap::new(), names: 0 });
/// Whoever says something has the way for himself until all of it is said.
static SAYS: Mutex<()> = Mutex::new(());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The way out for a document with this number.
pub(crate) struct Casts(pub u32);

impl BroadcastLine for Casts {
    fn join(&self, name: &str, ear: CastEar) -> Option<u64> {
        let line = line()?;
        let channel = next_number();
        if !lock(&CHANNELS).add(channel, name.len(), ear) {
            return None;
        }
        line.send(0, Up::Cast(Cast::Join { channel, document: self.0, name: name.to_owned() }));
        Some(channel)
    }

    fn locks(&self, ear: CastEar) -> Option<u64> {
        let line = line()?;
        let channel = next_number();
        if !lock(&CHANNELS).add(channel, 0, ear) {
            return None;
        }
        line.send(0, Up::Cast(Cast::Locks { channel, document: self.0 }));
        Some(channel)
    }

    fn leave(&self, channel: u64) {
        let _ = line().is_some_and(|line| line.send(0, Up::Cast(Cast::Leave(channel))));
        let gone = lock(&CHANNELS).remove(channel);
        drop(gone);
    }

    fn send(&self, channel: u64, data: &[u8]) {
        let Some(line) = line().filter(|_| !data.is_empty() && data.len() <= MAX_CAST) else { return };
        let _alone = lock(&SAYS);
        let mut pieces = data.chunks(MAX_PIECE).peekable();
        while let Some(piece) = pieces.next() {
            if !line.send(0, Up::Cast(Cast::Say { channel, bytes: piece.to_vec(), last: pieces.peek().is_none() })) {
                return;
            }
        }
    }
}

/// Takes what the browser says. Never waits.
pub(super) fn hear(channel: u64, heard: Heard) {
    let told = {
        let mut all = lock(&CHANNELS);
        let Some(channel) = all.open.get_mut(&channel) else { return };
        channel.coming.extend_from_slice(&heard.bytes);
        heard.last.then(|| (channel.ear.clone(), std::mem::take(&mut channel.coming)))
    };
    if let Some((ear, data)) = told {
        ear(data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_opens_no_more_than_the_browser_takes() {
        let mut all = Channels { open: BTreeMap::new(), names: 0 };
        let ear = || -> CastEar { Box::new(|_| ()) };
        assert!(!all.add(0, MAX_NAME + 1, ear()));
        let long = MAX_NAMES / MAX_NAME;
        assert!((0..long as u64).all(|i| all.add(i, MAX_NAME, ear())));
        assert!(!all.add(100, 1, ear()) && all.add(100, 0, ear()));
        assert!(all.remove(3).is_some() && all.remove(3).is_none());
        assert!(all.add(101, 1, ear()) && !all.add(102, MAX_NAME, ear()));
        let mut all = Channels { open: BTreeMap::new(), names: 0 };
        assert_eq!((0..2 * MAX_CHANNELS as u64).filter(|i| all.add(*i, 1, ear())).count(), MAX_CHANNELS);
    }
}
