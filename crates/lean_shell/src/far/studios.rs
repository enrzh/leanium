//! In the browser: the tracks and connections of pages in processes of their own, see `lean_ipc::studio`. They are the
//! same [`Tracks`] and [`Calls`] that a page has which is shown in this process, and what the page process says is
//! what script would say to them.
//!
//! Who may use a device is not for the page process to say. Only the document of the tab may, and it is known here
//! which one that is; whether the user has allowed it is known by `lean_sys::capture`, for the page as a whole.

use std::collections::BTreeMap;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lean_ipc::call::Word;
use lean_ipc::studio::{Device, StudioAct, StudioNews, MAX_DEVICES, MAX_SAMPLES, MAX_SIDE, SLOTS};
use lean_js::{CallLimit, CallLine, CallWire, CallWord, TrackDevice, TrackEar, TrackHost, TrackNews, TrackWish};
use lean_sys::capture::{Line, Picture};
use lean_sys::{Sheet, SheetPen};

use super::studio::REASONS;
use crate::calls::{lost, Calls, Host, Line as CallEnd};
use crate::security::Documents;
use crate::tracks::{number, Sink, Tracks};

/// Most documents of a process that have any of it, tracks and connections of one, lists that it waits for, and lines of
/// sound. An honest process does not come near these.
const MAX_STUDIOS: usize = 256;
const MAX_TRACKS: usize = 1024;
const MAX_CALLS: usize = 256;
const MAX_LISTS: usize = 256;
const MAX_LINES: usize = 256;
/// Messages that wait for a page, and how many may before sound and pictures are left out.
const WAITING: usize = 1024;
const BUSY: usize = 128;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sends to the page, and waits for room. `false` if it is gone.
type Tell = Arc<dyn Fn(u64, StudioNews, Option<OwnedFd>) -> bool + Send + Sync>;

/// What is said by devices, which must not wait.
struct Post {
    to: SyncSender<(u64, StudioNews, Option<OwnedFd>)>,
    waiting: Arc<AtomicUsize>,
}

impl Post {
    fn start(tell: Tell) -> Option<Post> {
        let (to, news) = sync_channel::<(u64, StudioNews, Option<OwnedFd>)>(WAITING);
        let waiting = Arc::new(AtomicUsize::new(0));
        let left = waiting.clone();
        let run = move || {
            for (about, news, file) in news {
                left.fetch_sub(1, Ordering::AcqRel);
                if !tell(about, news, file) {
                    break;
                }
            }
        };
        std::thread::Builder::new().name("page-studio".into()).stack_size(256 << 10).spawn(lean_sys::same_job(run)).ok()?;
        Some(Post { to, waiting })
    }

    fn put(&self, about: u64, news: StudioNews, file: Option<OwnedFd>) -> bool {
        self.waiting.fetch_add(1, Ordering::AcqRel);
        let sent = self.to.try_send((about, news, file)).is_ok();
        if !sent {
            self.waiting.fetch_sub(1, Ordering::AcqRel);
        }
        sent
    }

    fn is_busy(&self) -> bool {
        self.waiting.load(Ordering::Acquire) >= BUSY
    }
}

/// The memory for the pictures of a track.
#[derive(Default)]
struct Film {
    pen: Option<SheetPen>,
    /// Bytes of each place.
    each: usize,
    /// The page has not looked at these yet.
    busy: [Option<u64>; SLOTS],
}

impl Film {
    fn taken(&mut self, slot: u8, serial: u64) {
        if let Some(busy) = self.busy.get_mut(usize::from(slot)) {
            if *busy == Some(serial) { *busy = None; }
        }
    }
}

#[test]
fn late_receipt_cannot_free_a_new_picture() {
    let mut film = Film::default();
    film.busy[0] = Some(2);
    film.taken(0, 1);
    assert_eq!(film.busy[0], Some(2));
    film.taken(0, 2);
    assert_eq!(film.busy[0], None);
}

/// Takes what a track carries to its page.
struct ToPage {
    post: Arc<Post>,
    about: u64,
    track: u32,
    film: Mutex<Film>,
}

impl ToPage {
    fn show(&self, picture: &Picture) -> Option<()> {
        let film = &mut *lock(&self.film);
        let len = picture.pixels.len();
        let fits = picture.width.max(picture.height) <= MAX_SIDE && len == picture.width as usize * picture.height as usize * 4;
        if !fits || len == 0 || self.post.is_busy() {
            return None;
        }
        if len > film.each {
            // Places of the old one do not matter any more, as messages stay in order.
            let (_, writes, reads) = Sheet::new(len.checked_mul(SLOTS)?).ok()?;
            let pen = SheetPen::new(&writes, len * SLOTS).ok()?;
            if !self.post.put(self.about, StudioNews::Sheet(self.track, u32::try_from(len).ok()?), Some(reads)) {
                return None;
            }
            *film = Film { pen: Some(pen), each: len, busy: film.busy };
        }
        // Else it is left out: the page is slower than the pictures.
        let slot = film.busy.iter().position(Option::is_none)?;
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let serial = NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1)).ok()?;
        if !film.pen.as_ref()?.write(slot * film.each, &picture.pixels) {
            return None;
        }
        film.busy[slot] = self.post.put(self.about, StudioNews::Picture(self.track, slot as u8, picture.width, picture.height, serial), None).then_some(serial);
        Some(())
    }
}

impl Sink for ToPage {
    fn sound(&self, _: u64, samples: &Arc<[f32]>) {
        for part in samples.chunks(MAX_SAMPLES).filter(|_| !self.post.is_busy()) {
            self.post.put(self.about, StudioNews::Sound(self.track, part.to_vec()), None);
        }
    }

    fn picture(&self, _: u64, picture: &Arc<Picture>) {
        self.show(picture);
    }
}

fn known(device: TrackDevice) -> Device {
    let TrackDevice { sound, id, label, group } = device;
    Device { sound, id, label, group }
}

/// What script would hear of a track.
fn ear(post: &Arc<Post>, about: u64, track: u32) -> TrackEar {
    let post = post.clone();
    Box::new(move |news| {
        let news = match news {
            TrackNews::Open(device) => StudioNews::Open(track, known(device)),
            TrackNews::Failed(why) => StudioNews::Failed(track, REASONS.iter().position(|r| *r == why).unwrap_or(0) as u8),
            TrackNews::Ended => StudioNews::Ended(track),
            TrackNews::Muted(on) => StudioNews::Muted(track, on),
            TrackNews::Size(width, height) => StudioNews::Size(track, width, height),
        };
        post.put(about, news, None);
    })
}

/// What a document has.
struct Studio {
    /// It may use devices, if the user lets it.
    may: bool,
    host: Host,
    calls: BTreeMap<u32, CallEnd>,
    /// Tracks that the page wants to have, with the numbers under which they are listened to.
    wanted: BTreeMap<u32, (u64, Arc<ToPage>)>,
    lists: Arc<AtomicUsize>,
}

/// A line of sound. Opening and closing it may wait for the system, so other threads do that.
#[derive(Default)]
struct Slot(Mutex<(Option<Line>, bool)>);

fn aside(work: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name("page-line".into()).stack_size(512 << 10).spawn(lean_sys::same_job(work));
}

impl Slot {
    fn open() -> Arc<Slot> {
        let slot = Arc::<Slot>::default();
        let new = slot.clone();
        aside(move || {
            let line = Line::open();
            let mut state = lock(&new.0);
            let late = if state.1 { Some(line) } else { state.0.replace(line) };
            drop(state);
            drop(late);
        });
        slot
    }

    fn close(&self) {
        let line = {
            let mut state = lock(&self.0);
            state.1 = true;
            state.0.take()
        };
        if let Some(line) = line {
            aside(move || drop(line));
        }
    }
}

/// All that the documents of a page process have.
pub struct Studios {
    documents: Arc<Documents>,
    is_frame: bool,
    tell: Tell,
    /// Begun with the first one.
    post: Option<Arc<Post>>,
    all: BTreeMap<u64, Studio>,
    lines: BTreeMap<u64, Arc<Slot>>,
}

impl Studios {
    /// For the process with these documents. `is_frame`: it shows frames of a page that has another process. `tell`
    /// sends to it with an open file, and waits for room.
    pub fn new(documents: Arc<Documents>, is_frame: bool, tell: impl Fn(u64, StudioNews, Option<OwnedFd>) -> bool + Send + Sync + 'static) -> Studios {
        Studios { documents, is_frame, tell: Arc::new(tell), post: None, all: BTreeMap::new(), lines: BTreeMap::new() }
    }

    /// Does what the page wants, on the thread that reads from it: nothing here waits. After an error the page process is
    /// not to be listened to any more.
    pub fn act(&mut self, about: u64, act: StudioAct) -> Result<(), String> {
        match act {
            StudioAct::Begin { document } => return self.begin(about, document),
            StudioAct::End => {
                self.all.remove(&about);
            }
            StudioAct::Line => {
                if self.lines.len() >= MAX_LINES || self.lines.contains_key(&about) {
                    return Err("too many lines of sound".into());
                }
                self.lines.insert(about, Slot::open());
            }
            StudioAct::Sound(volume, samples) => {
                if let Some(line) = self.lines.get(&about).and_then(|slot| lock(&slot.0).0.as_ref().map(|line| line.put(&samples, volume))) {
                    return Ok(line);
                }
            }
            StudioAct::Hush => {
                if let Some(slot) = self.lines.remove(&about) {
                    slot.close();
                }
            }
            act => {
                let (Some(studio), Some(post)) = (self.all.get_mut(&about), &self.post) else { return Ok(()) };
                return studio.act(about, act, post, &self.tell);
            }
        }
        Ok(())
    }

    fn begin(&mut self, about: u64, document: u32) -> Result<(), String> {
        if self.all.len() >= MAX_STUDIOS || self.all.contains_key(&about) {
            return Err("too many documents with tracks".into());
        }
        if self.post.is_none() {
            self.post = Post::start(self.tell.clone()).map(Arc::new);
        }
        // One that is gone can have connections still, as it could a moment ago.
        let may = !self.is_frame && self.documents.is_first(document);
        let judge = self.documents.get(document);
        let origin = judge.as_ref().map(|judge| judge.origin()).unwrap_or_default();
        let tracks = Arc::<Tracks>::default();
        tracks.settle_for(&origin, if may { lean_sys::current_job() } else { 0 });
        let calls = Arc::<Calls>::default();
        if let Some(judge) = judge {
            calls.reach(&judge.client, judge.space());
        }
        let host = Host { calls, tracks };
        self.all.insert(about, Studio { may, host, calls: BTreeMap::new(), wanted: BTreeMap::new(), lists: Arc::default() });
        Ok(())
    }
}

impl Drop for Studios {
    fn drop(&mut self) {
        self.lines.values().for_each(|slot| slot.close());
    }
}

impl Studio {
    fn act(&mut self, about: u64, act: StudioAct, post: &Arc<Post>, tell: &Tell) -> Result<(), String> {
        let tracks = &self.host.tracks;
        let is_new = |id| tracks.count() < MAX_TRACKS && tracks.get(id).is_none();
        let again = || Err("a track that there is already, or too many".into());
        match act {
            StudioAct::Devices(number) => {
                if self.lists.fetch_add(1, Ordering::AcqRel) >= MAX_LISTS {
                    return Err("too many lists of devices".into());
                }
                let (post, lists) = (post.clone(), self.lists.clone());
                tracks.devices(Box::new(move |all| {
                    lists.fetch_sub(1, Ordering::AcqRel);
                    post.put(about, StudioNews::Devices(number, all.into_iter().take(MAX_DEVICES).map(known).collect()), None);
                }));
            }
            StudioAct::Open { track, sound, screen, device, exact, shape, clean } => {
                if !is_new(track) {
                    return again();
                }
                let shape = (shape.0, shape.1, f64::from(shape.2));
                let wish = TrackWish { sound, screen, device, is_exact: exact, shape, clean };
                if !self.may || !tracks.open(track, wish, ear(post, about, track)) {
                    post.put(about, StudioNews::Failed(track, 0), None);
                }
            }
            StudioAct::Copy { from, to } => {
                if !is_new(to) {
                    return again();
                }
                if !tracks.copy(from, to, ear(post, about, to)) {
                    post.put(about, StudioNews::Ended(to), None);
                }
            }
            StudioAct::Enable(track, on) => tracks.enable(track, on),
            StudioAct::Shape(track, shape) => tracks.shape(track, (shape.0, shape.1, f64::from(shape.2))),
            StudioAct::Stop(track) => {
                self.wanted.remove(&track);
                tracks.stop(track);
            }
            StudioAct::Want(id, on) => {
                let track = tracks.get(id);
                if let (Some((key, _)), Some(track)) = (self.wanted.remove(&id), &track) {
                    track.detach(key);
                }
                if let Some(track) = track.filter(|_| on) {
                    let sink = Arc::new(ToPage { post: post.clone(), about, track: id, film: Mutex::default() });
                    let key = number();
                    track.attach(key, sink.clone());
                    self.wanted.insert(id, (key, sink));
                }
            }
            StudioAct::Taken(track, slot, serial) => {
                if let Some((_, sink)) = self.wanted.get(&track) {
                    lock(&sink.film).taken(slot, serial);
                }
            }
            StudioAct::Call { call, relayed } => {
                if self.calls.len() >= MAX_CALLS || self.calls.contains_key(&call) {
                    return Err("a connection that there is already, or too many".into());
                }
                let said = tell.clone();
                // This may wait, as the thread of the connections is its own, and so data does not pile up here.
                let ear = Box::new(move |word: CallWord| {
                    let CallWord { what, numbers, texts, bytes } = word;
                    said(about, StudioNews::Said(call, Word { what, numbers, texts, bytes }), None);
                });
                match self.host.connect(relayed, ear) {
                    Some(end) => drop(self.calls.insert(call, end)),
                    None => {
                        let CallWord { what, numbers, texts, bytes } = lost();
                        post.put(about, StudioNews::Said(call, Word { what, numbers, texts, bytes }), None);
                    }
                }
            }
            StudioAct::Say(call, word) => {
                let Word { what, numbers, texts, bytes } = word;
                if let Some(end) = self.calls.get(&call) {
                    end.send(CallWord { what, numbers, texts, bytes });
                }
            }
            StudioAct::Receive { call, line, sound, track } => {
                if !is_new(track) {
                    return again();
                }
                let made = self.calls.get(&call).is_some_and(|end| end.receive(line, sound, track, ear(post, about, track)));
                if !made {
                    post.put(about, StudioNews::Ended(track), None);
                }
            }
            StudioAct::Wire { call, line, mid, track, receives, limits } => {
                let limits = limits.into_iter().map(|l| CallLimit { name: l.name, active: l.active, bits: l.bits, scale: l.scale.into(), rate: l.rate.into() });
                if let Some(end) = self.calls.get(&call) {
                    end.wire(CallWire { line, mid, track, receives, limits: limits.collect() });
                }
            }
            StudioAct::Close(call) => drop(self.calls.remove(&call)),
            // Of the process, not of a document.
            StudioAct::Begin { .. } | StudioAct::End | StudioAct::Line | StudioAct::Sound(..) | StudioAct::Hush => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::Judge;
    use lean_ipc::frame_want::FIRST;
    use std::sync::mpsc::{channel, Receiver};
    use std::time::Duration;

    type Said = Receiver<(u64, StudioNews, Option<OwnedFd>)>;

    fn studios(is_frame: bool) -> (Studios, Said) {
        let client = Arc::new(lean_net::Client::new(lean_net::ClientConfig::default()));
        let documents = Arc::new(Documents::new(Judge::of_nobody(&client).unwrap()));
        let (to, said) = channel();
        let to = Mutex::new(to);
        (Studios::new(documents, is_frame, move |about, news, file| lock(&to).send((about, news, file)).is_ok()), said)
    }

    fn open(track: u32) -> StudioAct {
        StudioAct::Open { track, sound: false, screen: false, device: String::new(), exact: false, shape: (0, 0, 0.0), clean: false }
    }

    fn next(said: &Said) -> StudioNews {
        said.recv_timeout(Duration::from_secs(5)).unwrap().1
    }

    #[test]
    fn only_the_document_of_the_tab_may_use_devices() {
        lean_sys::capture::make_up();
        const JOB: u64 = 7_710_001;
        let _job = lean_sys::Job::begin(JOB);
        lean_sys::capture::allow(JOB, lean_sys::capture::Live { camera: true, ..Default::default() });
        for (is_frame, document) in [(true, FIRST), (false, FIRST + 1)] {
            let (mut all, said) = studios(is_frame);
            all.act(1, StudioAct::Begin { document }).unwrap();
            all.act(1, open(1)).unwrap();
            assert_eq!(next(&said), StudioNews::Failed(1, 0));
            // Not even names.
            all.act(1, StudioAct::Devices(4)).unwrap();
            assert!(matches!(next(&said), StudioNews::Devices(4, all) if all.iter().all(|d| d.label.is_empty() && d.id.is_empty())));
        }
        let (mut all, said) = studios(false);
        all.act(1, StudioAct::Begin { document: FIRST }).unwrap();
        all.act(1, open(1)).unwrap();
        all.act(1, StudioAct::Want(1, true)).unwrap();
        let (mut sheet, mut opened) = (None, false);
        loop {
            match said.recv_timeout(Duration::from_secs(5)).unwrap() {
                (1, StudioNews::Open(1, device), None) => opened = !device.label.is_empty(),
                (1, StudioNews::Sheet(1, each), Some(file)) => sheet = Some(Sheet::open(&file, each as usize * SLOTS).unwrap()),
                (1, StudioNews::Picture(1, slot, width, height, _), None) => {
                    let mut pixel = [0; 4];
                    let at = usize::from(slot) * (width * height * 4) as usize;
                    assert!(sheet.as_ref().unwrap().read(at, &mut pixel) && pixel[3] == 255);
                    break;
                }
                _ => {}
            }
        }
        assert!(opened && lean_sys::capture::live(JOB).camera);
        drop(all);
        // Its light goes out when the thread of the camera has stopped it.
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while lean_sys::capture::live(JOB).camera {
            assert!(std::time::Instant::now() < end);
            std::thread::sleep(Duration::from_millis(5));
        }
        lean_sys::capture::end(JOB);
    }

    #[test]
    fn a_page_process_that_lies_gets_nothing() {
        let (mut all, said) = studios(false);
        // Of something that there is not.
        for act in [open(1), StudioAct::End, StudioAct::Hush, StudioAct::Sound(1.0, vec![0.5]), StudioAct::Close(3)] {
            assert_eq!(all.act(9, act), Ok(()));
        }
        all.act(1, StudioAct::Begin { document: 99 }).unwrap();
        assert!(all.act(1, StudioAct::Begin { document: 99 }).is_err());
        let wire = StudioAct::Wire { call: 5, line: 1, mid: "0".into(), track: 1, receives: true, limits: Vec::new() };
        for act in [StudioAct::Copy { from: 1, to: 1 }, StudioAct::Taken(1, 200, 1), StudioAct::Want(8, true), StudioAct::Shape(8, (1, 1, 1.0)), StudioAct::Say(5, Word::default()), wire] {
            assert_eq!(all.act(1, act), Ok(()));
        }
        assert_eq!(next(&said), StudioNews::Ended(1));
        all.act(1, StudioAct::Receive { call: 5, line: 1, sound: true, track: 2 }).unwrap();
        assert_eq!(next(&said), StudioNews::Ended(2));
        let refused = (10..10 + 2 * MAX_STUDIOS as u64).filter(|n| all.act(*n, StudioAct::Begin { document: FIRST }).is_err()).count();
        assert_eq!(refused, MAX_STUDIOS + 1);
    }
}
