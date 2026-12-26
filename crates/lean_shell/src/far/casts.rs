//! In the process of a page: the `BroadcastChannel`s of its documents. Who hears whom is
//! for the browser to say, see `lean_ipc::cast` and, for the other end,
//! [`caster`](super::caster).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lean_ipc::cast::{Cast, Heard, MAX_CAST, MAX_NAME, MAX_PIECE};
use lean_ipc::still::Up;
use lean_js::{BroadcastLine, CastEar};

use super::keep::next_number;
use super::line;

struct Channel {
    ear: Arc<CastEar>,
    /// What has come of the next message.
    coming: Vec<u8>,
}

static CHANNELS: Mutex<BTreeMap<u64, Channel>> = Mutex::new(BTreeMap::new());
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
        if name.len() > MAX_NAME {
            return None;
        }
        let channel = next_number();
        lock(&CHANNELS).insert(channel, Channel { ear: Arc::new(ear), coming: Vec::new() });
        line.send(0, Up::Cast(Cast::Join { channel, document: self.0, name: name.to_owned() }));
        Some(channel)
    }

    fn leave(&self, channel: u64) {
        lock(&CHANNELS).remove(&channel);
        line().is_some_and(|line| line.send(0, Up::Cast(Cast::Leave(channel))));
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
        let Some(channel) = all.get_mut(&channel) else { return };
        channel.coming.extend_from_slice(&heard.bytes);
        heard.last.then(|| (channel.ear.clone(), std::mem::take(&mut channel.coming)))
    };
    if let Some((ear, data)) = told {
        ear(data);
    }
}
