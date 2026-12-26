//! In the browser: what the documents of one page process have to do with service workers,
//! see `lean_ipc::serve` and, for the other end, [`guests`](super::guests).
//!
//! | said by the process      | counts because                                      |
//! |--------------------------|-----------------------------------------------------|
//! | the number of a document | the browser has given it to this process, and has made the document known to `service` itself when it arrived. Origin, partition and controller are those of that record; a document without one has no workers |
//! | what script wants        | it is judged as in one process: script and scope have to be of the origin of the record, and numbers of workers are looked up in its partition |
//! | a message                | it is bytes for script of the same origin, which the worker reads in a process of its own |
//!
//! What there is for a document is sent by a thread, so a process that does not read holds
//! up nobody; what waits for it has the limits that it has in one process.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};

use lean_ipc::serve::Serve;
use lean_ipc::still::Down;
use lean_ipc::store::Kept;
use lean_js::{ParcelRoom, ServiceNote};

use super::keeper::{answer, Tell};
use super::notes::{in_pieces, is_brief, pack, unpack, Coming};
use crate::script_host::Bell;
use crate::security::Documents;
use crate::service::Guest;

/// Most documents of a process that hear something. The browser knows no more of them.
const MAX_GUESTS: usize = 1024;

type Guests = Arc<Mutex<BTreeMap<u32, (Arc<Guest>, ParcelRoom)>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The way to the thread that sends what there is. Documents ring for each note, and the
/// thread may wait for the process meanwhile: one that has rung does not wait there twice.
#[derive(Clone)]
struct News {
    to: mpsc::Sender<u32>,
    rung: Arc<Mutex<BTreeSet<u32>>>,
}

impl News {
    fn new() -> (News, mpsc::Receiver<u32>) {
        let (to, from) = mpsc::channel();
        (News { to, rung: Arc::default() }, from)
    }

    /// There is something for the document. Never waits.
    fn ring(&self, document: u32) {
        if lock(&self.rung).insert(document) {
            let _ = self.to.send(document);
        }
    }
}

/// Those of one page process.
pub struct Attendant {
    documents: Arc<Documents>,
    tell: Tell,
    guests: Guests,
    /// To the thread, once there is one.
    news: Option<News>,
    /// For which document something is coming.
    coming: (u32, Coming),
    /// Counts what has come for all of them.
    room: ParcelRoom,
}

impl Attendant {
    /// For the process with these documents. `tell` sends to it and waits for room; it
    /// returns `false` if the process is gone.
    pub fn new(documents: Arc<Documents>, tell: impl Fn(u64, Down) -> bool + Send + Sync + 'static) -> Attendant {
        Attendant { documents, tell: Arc::new(tell), guests: Guests::default(), news: None, coming: (0, Coming::default()), room: ParcelRoom::default() }
    }

    /// Does what the process wants. After an error it is not to be listened to any more.
    pub fn take(&mut self, about: u64, serve: Serve) -> Result<(), String> {
        match serve {
            Serve::Listen(document) => {
                let Some(guest) = self.guest(document) else { return Ok(()) };
                if lock(&self.guests).contains_key(&document) {
                    return Ok(());
                }
                if lock(&self.guests).len() >= MAX_GUESTS {
                    return Err("too many documents".into());
                }
                let news = self.news()?;
                // Its ports speak through what waits for it. They do not have the guest: whoever
                // uses a port may be the last to have its line, anywhere, and the end of a guest
                // is for the hub to hear of.
                let post = guest.post();
                let room = self.room.with_ports(false, move |_, note| post.send(note));
                lock(&self.guests).insert(document, (guest.clone(), room));
                let first = news.clone();
                // It rings while others wait, so it only says where to look.
                guest.listen(Bell::of(Arc::new(move || news.ring(document))), None);
                first.ring(document);
            }
            Serve::Controller(document) => {
                let told = self.told(document, ServiceNote::new("controller", 0, Vec::new()));
                match told {
                    Some(text) => answer(&self.tell, about, text.as_bytes()),
                    None => (self.tell)(about, Down::Kept(Kept::No)),
                };
            }
            Serve::Say(document, piece) => {
                let (whose, coming) = &mut self.coming;
                if !coming.has_begun() {
                    *whose = document;
                }
                if *whose != document || piece.bytes.is_empty() {
                    return Err("notes of documents that are mixed up".into());
                }
                let Some(bytes) = coming.take(piece).map_err(|e| e.to_string())? else { return Ok(()) };
                let room = lock(&self.guests).get(&document).map_or_else(|| self.room.clone(), |(_, room)| room.clone());
                let note = unpack(&bytes, &room).map_err(|e| e.to_string())?;
                // Without a room for a message it is lost.
                let Some(note) = note.filter(is_brief) else { return Ok(()) };
                let id = note.id;
                if self.told(document, note).is_none() && id != 0 {
                    // Script waits for a word, and nobody else has one.
                    let why = vec!["NotSupportedError".to_owned(), "there are no service workers here".to_owned()];
                    let Some((bytes, _)) = pack(ServiceNote::new("fail", id, why), &room) else { return Ok(()) };
                    in_pieces(&bytes, |piece| (self.tell)(document.into(), Down::Serve(piece)));
                }
            }
            Serve::Gone(document) => {
                let gone = lock(&self.guests).remove(&document);
                drop(gone);
                if let Some(judge) = self.documents.get(document) {
                    judge.security.leave_services();
                }
            }
        }
        Ok(())
    }

    fn guest(&self, document: u32) -> Option<Arc<Guest>> {
        self.documents.get(document)?.security.guest()
    }

    fn told(&self, document: u32, note: ServiceNote) -> Option<String> {
        let judge = self.documents.get(document)?;
        judge.security.guest()?.told(note, &judge.security).ok()
    }

    /// The way to the thread that sends what there is.
    fn news(&mut self) -> Result<News, String> {
        if let Some(news) = &self.news {
            return Ok(news.clone());
        }
        let (to, from) = News::new();
        let rung = to.rung.clone();
        let (guests, tell) = (self.guests.clone(), self.tell.clone());
        let run = move || {
            while let Ok(document) = from.recv() {
                // Before it looks: what comes from now on rings again.
                lock(&rung).remove(&document);
                let Some((guest, room)) = lock(&guests).get(&document).cloned() else { continue };
                for note in guest.news() {
                    // Dropped at the end of the round, when all of the note is sent.
                    let Some((bytes, _given)) = pack(note, &room) else { continue };
                    if !in_pieces(&bytes, |piece| tell(document.into(), Down::Serve(piece))) {
                        return;
                    }
                }
            }
        };
        let thread = std::thread::Builder::new().name("page-services".into()).stack_size(256 << 10);
        thread.spawn(lean_sys::same_job(run)).map_err(|e| e.to_string())?;
        self.news = Some(to.clone());
        Ok(to)
    }
}

impl Drop for Attendant {
    /// The process is gone, and with it all its documents.
    fn drop(&mut self) {
        let gone = std::mem::take(&mut *lock(&self.guests));
        drop(gone);
        self.documents.leave_services();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use lean_ipc::frame_want::FIRST;
    use lean_ipc::serve::Piece;
    use lean_net::{Client, ClientConfig};
    use lean_style::Url;

    use super::*;
    use crate::security::{Judge, PageSecurity};

    type Said = mpsc::Receiver<(u64, Down)>;

    fn process(client: &Arc<Client>, url: &str) -> (Attendant, Said) {
        let security = PageSecurity::new(&Url::parse(url).unwrap(), &[], None);
        crate::service::welcome(client, &security, false);
        let (to, said) = mpsc::channel();
        let to = Mutex::new(to);
        let documents = Arc::new(Documents::new(Judge { security, client: client.clone() }));
        (Attendant::new(documents, move |about, down| lock(&to).send((about, down)).is_ok()), said)
    }

    fn say(all: &mut Attendant, document: u32, what: &str, texts: &[&str]) {
        let (bytes, _) = pack(ServiceNote::new(what, 5, texts.iter().map(|t| (*t).to_owned()).collect()), &ParcelRoom::default()).unwrap();
        in_pieces(&bytes, |piece| all.take(0, Serve::Say(document, piece)).is_ok());
    }

    /// The next note for the document.
    fn hears(said: &Said) -> Option<(String, Vec<String>)> {
        match said.recv_timeout(Duration::from_secs(2)).ok()? {
            (about, Down::Serve(Piece { bytes, last: true })) if about == u64::from(FIRST) => {
                let note = unpack(&bytes, &ParcelRoom::default()).unwrap().unwrap();
                Some((note.what, note.texts))
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_document_has_workers_by_the_record_of_the_browser_only() {
        let client = Arc::new(Client::new(ClientConfig::default()));
        let (mut page, said) = process(&client, "https://a.test/dir/");
        page.take(0, Serve::Listen(FIRST)).unwrap();
        say(&mut page, FIRST, "list", &[]);
        assert_eq!(hears(&said), Some(("done".into(), Vec::new())));
        // Scripts and scopes of others.
        for (script, scope) in [("https://b.test/sw.js", ""), ("https://a.test/sw.js", "https://b.test/")] {
            say(&mut page, FIRST, "register", &[script, scope, "classic", "imports"]);
            let (what, why) = hears(&said).unwrap();
            assert_eq!((what.as_str(), why[0].as_str()), ("fail", "SecurityError"));
        }
        page.take(9, Serve::Controller(FIRST)).unwrap();
        assert!(matches!(said.recv_timeout(Duration::from_secs(2)), Ok((9, Down::Kept(Kept::Part { bytes, last: true }))) if bytes.is_empty()));
        // Of a document that was never there, or is not any more.
        page.take(9, Serve::Controller(77)).unwrap();
        assert!(matches!(said.recv_timeout(Duration::from_secs(2)), Ok((9, Down::Kept(Kept::No)))));
        page.take(0, Serve::Gone(FIRST)).unwrap();
        let refused = Some(("fail".to_owned(), vec!["NotSupportedError".to_owned(), "there are no service workers here".to_owned()]));
        say(&mut page, FIRST, "list", &[]);
        assert_eq!(hears(&said), refused);
        // One that is not trustworthy has none from the beginning.
        let (mut plain, said) = process(&client, "http://a.test/");
        plain.take(0, Serve::Listen(FIRST)).unwrap();
        say(&mut plain, FIRST, "list", &[]);
        assert_eq!(hears(&said), refused);
    }

    #[test]
    fn who_rings_often_waits_once() {
        let (news, from) = News::new();
        for _ in 0..1000 {
            news.ring(1);
            news.ring(2);
        }
        assert_eq!(from.try_iter().collect::<Vec<_>>(), [1, 2]);
        // The thread has looked at one of them.
        lock(&news.rung).remove(&1);
        news.ring(1);
        news.ring(2);
        assert_eq!(from.try_iter().collect::<Vec<_>>(), [1]);
    }

    /// The process does not read at first: nothing gets lost, and it all comes in order.
    #[test]
    fn a_slow_process_hears_everything() {
        let client = Arc::new(Client::new(ClientConfig::default()));
        let security = PageSecurity::new(&Url::parse("https://a.test/").unwrap(), &[], None);
        crate::service::welcome(&client, &security, false);
        let documents = Arc::new(Documents::new(Judge { security, client: client.clone() }));
        let (to, said) = mpsc::sync_channel(0);
        let mut page = Attendant::new(documents, move |about, down| to.send((about, down)).is_ok());
        page.take(0, Serve::Listen(FIRST)).unwrap();
        let post = page.guest(FIRST).unwrap().post();
        for id in 1..=500 {
            post.send(ServiceNote::new("done", id, Vec::new()));
        }
        assert!(lock(&page.news.as_ref().unwrap().rung).len() <= 1);
        for id in 1..=500 {
            let Ok((_, Down::Serve(Piece { bytes, last: true }))) = said.recv_timeout(Duration::from_secs(5)) else { panic!("no note {id}") };
            assert_eq!(unpack(&bytes, &ParcelRoom::default()).unwrap().unwrap().id, id);
        }
    }

    /// Whoever has the ports last must not end the guest, as that locks the hub.
    #[test]
    fn the_ports_of_a_document_do_not_keep_its_guest() {
        let client = Arc::new(Client::new(ClientConfig::default()));
        let (mut page, _said) = process(&client, "https://a.test/");
        page.take(0, Serve::Listen(FIRST)).unwrap();
        let guest = Arc::downgrade(&page.guest(FIRST).unwrap());
        let room = lock(&page.guests).get(&FIRST).unwrap().1.clone();
        page.take(0, Serve::Gone(FIRST)).unwrap();
        // The thread that sends may have it for a moment.
        let end = std::time::Instant::now() + Duration::from_secs(10);
        while guest.upgrade().is_some() {
            assert!(std::time::Instant::now() < end, "the guest is still there");
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(room);
    }

    #[test]
    fn a_process_that_mixes_notes_is_not_heard_any_more() {
        let client = Arc::new(Client::new(ClientConfig::default()));
        let (mut page, _said) = process(&client, "https://a.test/");
        let piece = |last| Piece { bytes: vec![0; 3], last };
        page.take(0, Serve::Say(FIRST, piece(false))).unwrap();
        assert!(page.take(0, Serve::Say(1, piece(true))).is_err());
        let (mut page, _said) = process(&client, "https://a.test/");
        assert!(page.take(0, Serve::Say(FIRST, piece(true))).is_err());
    }
}
