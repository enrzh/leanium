//! What the browser does for a page in a process of its own that has no network,
//! may start no other process and reaches no device, see `lean_shell::far`:
//! WebSockets, decoders, loudspeakers, and what documents keep. All of it is taken in
//! by the thread that reads from the page process, and none of it makes that thread wait,
//! except for the process itself, if that does not read answers about storage.
//!
//! So are the policies that a document sets with `<meta>`: a socket that it opens
//! after that is judged by them, as are the requests that are made after it.

use std::sync::Arc;

use lean_ipc::still::{Down, Up};
use lean_net::WsBudget;
use lean_shell::far::{Decoders, Keeper, Share, Speakers, Taken, MAX_SPEAKERS};
use lean_shell::security::Documents;
use lean_shell::TabStorage;

use super::sockets::{Sockets, MAX_SOCKETS};

/// What a page shares with its frames in other processes, so that it gets no more
/// for having them.
#[derive(Clone)]
pub(super) struct Common {
    sockets: Share,
    speakers: Share,
    /// For what comes in at the sockets.
    budget: Arc<WsBudget>,
    /// Bytes of answers, and of documents, that no process has taken yet.
    answers: Share,
    /// The `sessionStorage` of the tab.
    storage: TabStorage,
}

/// Most of those. All requests at once could have four times as much.
const MAX_ANSWERS: usize = 256 << 20;

impl Default for Common {
    fn default() -> Common {
        let (sockets, speakers) = (Share::new(MAX_SOCKETS), Share::new(MAX_SPEAKERS));
        Common { sockets, speakers, budget: Arc::default(), answers: Share::new(MAX_ANSWERS), storage: TabStorage::default() }
    }
}

impl Common {
    /// For a page in the tab with this `sessionStorage`.
    pub fn of_tab(storage: TabStorage) -> Common {
        Common { storage, ..Common::default() }
    }

    /// Room for an answer of so many bytes until it is sent, `None` if too much waits
    /// already.
    pub fn carry(&self, bytes: usize) -> Option<Taken> {
        self.answers.take(bytes)
    }

    /// For the processes of its frames, all of them of other sites and all together: at
    /// most half of everything. What comes in at their sockets takes no room of the page.
    pub fn for_frames(&self) -> Common {
        Common {
            sockets: self.sockets.for_frames(),
            speakers: self.speakers.for_frames(),
            budget: Arc::new(WsBudget::for_frames()),
            answers: self.answers.for_frames(),
            storage: self.storage.clone(),
        }
    }
}

pub(super) struct Help {
    documents: Arc<Documents>,
    sockets: Sockets,
    decoders: Decoders,
    speakers: Speakers,
    keeper: Keeper,
}

impl Help {
    /// For the page with these documents. `tell` sends to its process and waits for
    /// room; it returns `false` if that is gone.
    pub fn new(documents: Arc<Documents>, common: Common, tell: impl Fn(u64, Down) -> bool + Clone + Send + Sync + 'static) -> Help {
        let sockets = Sockets::new(documents.clone(), common.sockets, common.budget, tell.clone());
        let keeper = Keeper::new(documents.clone(), common.storage, tell.clone());
        Help { documents, sockets, decoders: Decoders::new(tell.clone()), speakers: Speakers::new(common.speakers, tell), keeper }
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
            Up::Keep(keep) => self.keeper.take(about, keep)?,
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
        const EACH: usize = 16 << 20;
        let page = Common::default();
        let frames = page.for_frames();
        let theirs: Vec<Taken> = std::iter::from_fn(|| frames.carry(EACH)).take(64).collect();
        assert_eq!(theirs.len(), MAX_ANSWERS / 2 / EACH);
        let mut held: Vec<Taken> = std::iter::from_fn(|| page.carry(EACH)).take(64).collect();
        assert_eq!(held.len() + theirs.len(), MAX_ANSWERS / EACH);
        held.pop();
        assert!(page.carry(1).is_some() && frames.carry(1).is_none());
        drop((held, theirs));
        assert_eq!(page.answers.held(), 0);
    }

    #[test]
    fn frames_have_room_of_their_own_but_no_more_sockets() {
        let page = Common::default();
        let frames = page.for_frames();
        assert!(!Arc::ptr_eq(&page.budget, &frames.budget));
        for (all, part) in [(&page.sockets, &frames.sockets), (&page.speakers, &frames.speakers)] {
            let taken: Vec<Taken> = std::iter::from_fn(|| part.take(1)).take(1000).collect();
            assert_eq!((taken.len(), all.held()), (all.most() / 2, all.most() / 2));
        }
    }
}
