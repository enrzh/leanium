//! What the browser does for a page in a process of its own that has no network,
//! may start no other process and reaches no device, see `lean_shell::far`:
//! WebSockets, decoders and loudspeakers. All of it is taken in by the thread
//! that reads from the page process, and none of it makes that thread wait.
//!
//! So are the policies that a document sets with `<meta>`: a socket that it opens
//! after that is judged by them, as are the requests that are made after it.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use lean_ipc::still::{Down, Up};
use lean_net::WsBudget;
use lean_shell::far::{Decoders, Speakers};
use lean_shell::security::Documents;

use super::sockets::Sockets;

/// What a page shares with its frames in other processes, so that these get no more
/// for it.
#[derive(Clone, Default)]
pub(super) struct Common {
    /// How many sockets and loudspeakers there are.
    sockets: Arc<AtomicUsize>,
    speakers: Arc<AtomicUsize>,
    /// For what comes in at the sockets.
    budget: Arc<WsBudget>,
    /// Bytes of answers that the process has not taken yet.
    answers: Arc<AtomicUsize>,
}

/// Most of those. All requests at once could have four times as much.
const MAX_ANSWERS: usize = 256 << 20;

/// Counts an answer until it is sent.
pub(super) struct Carried(Arc<AtomicUsize>, usize);

impl Drop for Carried {
    fn drop(&mut self) {
        self.0.fetch_sub(self.1, Ordering::AcqRel);
    }
}

impl Common {
    /// Room for an answer of so many bytes, `None` if too much waits already.
    pub fn carry(&self, bytes: usize) -> Option<Carried> {
        let more = |held: usize| held.checked_add(bytes).filter(|sum| *sum <= MAX_ANSWERS);
        self.answers.fetch_update(Ordering::AcqRel, Ordering::Acquire, more).ok()?;
        Some(Carried(self.answers.clone(), bytes))
    }

    /// For the processes of its frames, all of them of other sites: what comes in
    /// for these takes no room of the page.
    pub fn for_frames(&self) -> Common {
        Common { budget: Arc::new(WsBudget::for_frames()), ..self.clone() }
    }
}

pub(super) struct Help {
    documents: Arc<Documents>,
    sockets: Sockets,
    decoders: Decoders,
    speakers: Speakers,
}

impl Help {
    /// For the page with these documents. `tell` sends to its process and waits for
    /// room; it returns `false` if that is gone.
    pub fn new(documents: Arc<Documents>, common: Common, tell: impl Fn(u64, Down) -> bool + Clone + Send + Sync + 'static) -> Help {
        let sockets = Sockets::new(documents.clone(), common.sockets, common.budget, tell.clone());
        Help { documents, sockets, decoders: Decoders::new(tell.clone()), speakers: Speakers::new(common.speakers, tell) }
    }

    /// Does what is for here; anything else is returned. After an error the page
    /// process is not to be listened to any more.
    pub fn take(&mut self, about: u64, message: Up) -> Result<Option<Up>, String> {
        match message {
            Up::Meta(document, meta) => self.documents.restrict(document, &meta),
            Up::Socket(act) => self.sockets.act(about, act)?,
            Up::Decoder(act) => self.decoders.act(about, act)?,
            Up::Decode(order) => self.decoders.order(about, order)?,
            Up::Speaker(act) => self.speakers.act(about, act)?,
            other => return Ok(Some(other)),
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_wait_for_the_process_only_up_to_a_limit() {
        let page = Common::default();
        let mut held: Vec<Carried> = std::iter::from_fn(|| page.carry(16 << 20)).take(64).collect();
        assert_eq!(held.len(), MAX_ANSWERS / (16 << 20));
        assert!(page.for_frames().carry(1).is_none());
        held.pop();
        assert!(page.carry(1).is_some());
        drop(held);
        assert_eq!(page.answers.load(Ordering::Acquire), 0);
    }

    #[test]
    fn frames_have_room_of_their_own_but_no_more_sockets() {
        let page = Common::default();
        let frames = page.for_frames();
        assert!(!Arc::ptr_eq(&page.budget, &frames.budget));
        assert!(Arc::ptr_eq(&page.sockets, &frames.sockets) && Arc::ptr_eq(&page.speakers, &frames.speakers));
    }
}
