//! In the process of a page: what its documents have to do with service workers. The
//! browser has all of those; here is who asks for a document, and what has come for it.
//! See `lean_ipc::serve` and, for the other end, [`attendant`](super::attendant).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use lean_ipc::serve::{Piece, Serve};
use lean_ipc::still::Up;
use lean_js::{ParcelRoom, ServiceNote};

use super::notes::{in_pieces, pack, unpack, Coming};
use super::{keep, line};
use crate::script_host::Bell;
use crate::security::{document_of, PageSecurity};
use crate::service::{may_share, Post};

struct Letters {
    post: Weak<Post>,
    room: ParcelRoom,
    coming: Coming,
}

static LETTERS: Mutex<BTreeMap<u32, Letters>> = Mutex::new(BTreeMap::new());
/// Whoever says something has the way for himself until all of it is said.
static SAYS: Mutex<()> = Mutex::new(());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A document that may have service workers or shared ones. Dropping it says that it is gone.
pub(crate) struct FarGuest {
    document: u32,
    post: Arc<Post>,
    /// The ports that it has with its workers.
    room: ParcelRoom,
}

impl std::fmt::Debug for FarGuest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FarGuest").field("document", &self.document).finish_non_exhaustive()
    }
}

/// That of a document, from the first call on. `None` if it has none, or if this is not
/// the process of a page.
pub(crate) fn guest_of(page: &PageSecurity) -> Option<Arc<FarGuest>> {
    if let Some(guest) = page.far_guest() {
        return Some(guest);
    }
    let line = line()?;
    let document = document_of(page).filter(|_| may_share(page))?;
    let post = Arc::<Post>::default();
    let room = ParcelRoom::default().with_ports(true, move |room, note| {
        say(document, note, room);
    });
    lock(&LETTERS).insert(document, Letters { post: Arc::downgrade(&post), room: room.clone(), coming: Coming::default() });
    let guest = Arc::new(FarGuest { document, post, room });
    page.set_far_guest(guest.clone());
    line.send(0, Up::Serve(Serve::Listen(document))).then_some(guest)
}

/// Takes what the browser says for a document. Never waits.
pub(super) fn hear(about: u64, piece: Piece) {
    let Ok(document) = u32::try_from(about) else { return };
    let told = {
        let mut all = lock(&LETTERS);
        let Some(letters) = all.get_mut(&document) else { return };
        // The browser sends nothing that is too long.
        letters.coming.take(piece).ok().flatten().and_then(|bytes| Some((letters.post.upgrade()?, letters.room.clone(), bytes)))
    };
    if let Some((post, room, bytes)) = told {
        if let Ok(Some(note)) = unpack(&bytes, &room) {
            post.send(note);
        }
    }
}

impl FarGuest {
    /// Who hears when there is something for the document.
    pub fn listen(&self, bell: Bell) {
        self.post.listen(bell.clone());
        if self.post.has_news() {
            bell.ring();
        }
    }

    pub fn post(&self) -> &Post {
        &self.post
    }

    pub(crate) fn transfer(
        &self,
        mut note: ServiceNote,
        transfer: lean_js::ServiceTransfer<'_>,
    ) -> Result<String, String> {
        if line().is_none() || !super::notes::fits(&note, &transfer) {
            return Err("the browser cannot take this service message".into());
        }
        note.parcel = Some(transfer.accept());
        // The size and port limits were checked before taking ownership.
        let _ = say(self.document, note, &self.room);
        Ok(String::new())
    }

    /// What script of the document wants, as `Guest::told` in the browser. What there is
    /// to say to that comes later, but for the one that controls the document.
    pub fn told(&self, note: ServiceNote) -> Result<String, String> {
        let line = line().ok_or("the browser is gone")?;
        if note.what == "controller" {
            let answer = keep::ask(|number| line.send(number, Up::Serve(Serve::Controller(self.document))));
            return Ok(answer.and_then(|bytes| String::from_utf8(bytes).ok()).unwrap_or_default());
        }
        say(self.document, note, &self.room).ok_or("that is too long for a service worker")?;
        Ok(String::new())
    }
}

/// Says something for a document. `None` if it is too long.
fn say(document: u32, note: ServiceNote, room: &ParcelRoom) -> Option<()> {
    let line = line()?;
    let (bytes, given) = pack(note, room)?;
    {
        let _alone = lock(&SAYS);
        in_pieces(&bytes, |piece| line.send(0, Up::Serve(Serve::Say(document, piece))));
    }
    // What waits in its ports follows.
    drop(given);
    Some(())
}

impl Drop for FarGuest {
    fn drop(&mut self) {
        let gone = lock(&LETTERS).remove(&self.document);
        drop(gone);
        let _ = line().is_some_and(|line| line.send(0, Up::Serve(Serve::Gone(self.document))));
    }
}
