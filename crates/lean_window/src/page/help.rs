//! What the browser does for a page in a process of its own that has no network,
//! may start no other process and reaches no device, see `lean_shell::far`:
//! WebSockets, decoders, loudspeakers, cameras, microphones and calls, WebGL, what documents keep, their channels and their
//! service workers. All of it is taken in by the thread that reads from the page process, and none of it makes that thread wait,
//! except for the process itself, if that does not read answers about storage.
//!
//! So are the policies that a document sets with `<meta>`: a socket that it opens
//! after that is judged by them, as are the requests that are made after it.

use std::os::fd::OwnedFd;
use std::sync::Arc;

use lean_ipc::still::{Down, Up};
use lean_ipc::want::{Got, MAX_PIECE};
use lean_net::WsBudget;
use lean_shell::far::{Attendant, Caster, Decoders, Heard, Keeper, Painters, Share, Speakers, Studios, Taken, MAX_SPEAKERS};
use lean_shell::security::Documents;
use lean_shell::TabStorage;

use super::flows::Flows;
use super::sockets::{Sockets, MAX_SOCKETS};
use super::uploads::Uploads;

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
    /// Answers that arrive bit by bit.
    streams: Share,
    /// The `sessionStorage` of the tab.
    storage: TabStorage,
    /// It is for frames.
    is_frame: bool,
}

/// Most answers of a page that go on arriving after their heads. Those beyond that count as
/// requests under way for as long as they last.
const MAX_STREAMS: usize = 64;
/// Most of those. All requests at once could have four times as much.
const MAX_ANSWERS: usize = 256 << 20;

impl Default for Common {
    fn default() -> Common {
        let (sockets, speakers) = (Share::new(MAX_SOCKETS), Share::new(MAX_SPEAKERS));
        Common { sockets, speakers, budget: Arc::default(), answers: Share::new(MAX_ANSWERS), streams: Share::new(MAX_STREAMS), storage: TabStorage::default(), is_frame: false }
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

    /// A place for an answer that goes on arriving.
    pub fn flows(&self) -> Option<Taken> {
        self.streams.take(1)
    }

    /// For the processes of its frames, all of them of other sites and all together: at
    /// most half of everything. What comes in at their sockets takes no room of the page.
    pub fn for_frames(&self) -> Common {
        Common {
            sockets: self.sockets.for_frames(),
            speakers: self.speakers.for_frames(),
            budget: Arc::new(WsBudget::for_frames()),
            answers: self.answers.for_frames(),
            streams: self.streams.for_frames(),
            storage: self.storage.clone(),
            is_frame: true,
        }
    }
}

pub(super) struct Help {
    documents: Arc<Documents>,
    sockets: Sockets,
    decoders: Decoders,
    speakers: Speakers,
    studios: Studios,
    keeper: Keeper,
    caster: Caster,
    attendant: Attendant,
    flows: Arc<Flows>,
    uploads: Arc<Uploads>,
    painters: Painters,
    tell: Box<dyn Fn(u64, Down) -> bool + Send + Sync>,
}

impl Help {
    /// For the page with these documents. `flows` hears of its streams, and `uploads`
    /// gets the bodies of its requests. `tell` sends to its process and waits for
    /// room; it returns `false` if that is gone. So does `draw`, with an open file.
    pub fn new(documents: Arc<Documents>, common: Common, flows: Arc<Flows>, uploads: Arc<Uploads>, tell: impl Fn(u64, Down) -> bool + Clone + Send + Sync + 'static, draw: impl Fn(u64, Down, Option<OwnedFd>) -> bool + Clone + Send + Sync + 'static) -> Help {
        let shows = draw.clone();
        let studios = Studios::new(documents.clone(), common.is_frame, move |about, news, file| shows(about, Down::Studio(news), file));
        let sockets = Sockets::new(documents.clone(), common.sockets, common.budget, tell.clone());
        let keeper = Keeper::new(documents.clone(), common.storage, tell.clone());
        let caster = Caster::new(documents.clone(), tell.clone());
        let attendant = Attendant::new(documents.clone(), tell.clone());
        let painters = Painters::new(documents.site_of_home(), move |about, news, file| draw(about, Down::Gl(news), file));
        Help { painters, documents, sockets, decoders: Decoders::new(tell.clone()), speakers: Speakers::new(common.speakers, tell.clone()), studios, keeper, caster, attendant, flows, uploads, tell: Box::new(tell) }
    }

    /// When the page was heard last.
    pub fn heard(&self) -> Heard {
        self.speakers.heard()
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
            Up::Studio(act) => self.studios.act(about, act)?,
            Up::Gl(order) => self.painters.hear(about, order),
            Up::Keep(keep) => self.keeper.take(about, keep)?,
            Up::Query(query) => self.keeper.query(about, query)?,
            Up::Cast(cast) => self.caster.take(cast)?,
            Up::Serve(serve) => self.attendant.take(about, serve)?,
            Up::Flow(word) => self.flows.hear(about, word),
            Up::Part(piece) => self.uploads.hear(about, piece)?,
            Up::Want(want) => {
                // Styles wait for it, so it does not wait behind requests.
                if let Some(answer) = self.documents.hiding(&want).or_else(|| self.documents.world(&want)) {
                    let head = Got { length: answer.len() as u32, ..Got::default() };
                    let _ = (self.tell)(about, Down::Got(head)) && answer.chunks(MAX_PIECE).all(|piece| (self.tell)(about, Down::Piece(piece.to_vec())));
                    return Ok(None);
                }
                // Before anything that is said of it.
                if want.stream {
                    self.flows.begin(about);
                }
                return Ok(Some(Up::Want(want)));
            }
            other => return Ok(Some(other)),
        }
        Ok(None)
    }
}

impl Drop for Help {
    /// The process is gone. Nobody wants its streams, and the rest of its bodies will not come.
    fn drop(&mut self) {
        self.flows.close();
        self.uploads.close();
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
