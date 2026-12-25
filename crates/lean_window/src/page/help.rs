//! What the browser does for a page in a process of its own that has no network,
//! may start no other process and reaches no device, see `lean_shell::far`:
//! WebSockets, decoders and loudspeakers. All of it is taken in by the thread
//! that reads from the page process, and none of it makes that thread wait.
//!
//! So are the policies that a document sets with `<meta>`: a socket that it opens
//! after that is judged by them, as are the requests that are made after it.

use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

use lean_ipc::still::{Down, Up};
use lean_shell::far::{Decoders, Speakers};
use lean_shell::security::Documents;

use super::sockets::Sockets;

pub(super) struct Help {
    documents: Arc<Documents>,
    sockets: Sockets,
    decoders: Decoders,
    speakers: Speakers,
}

impl Help {
    /// For the page with these documents. `tell` sends to its process and waits for
    /// room; it returns `false` if that is gone. `sockets` counts those of the page and
    /// of its frames in other processes.
    pub fn new(documents: Arc<Documents>, sockets: Arc<AtomicUsize>, tell: impl Fn(u64, Down) -> bool + Clone + Send + Sync + 'static) -> Help {
        let sockets = Sockets::new(documents.clone(), sockets, tell.clone());
        Help { documents, sockets, decoders: Decoders::new(tell.clone()), speakers: Speakers::new(tell) }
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
