//! Frames of another site than the page, each site in a process of its own, see
//! `lean_ipc::far_frame` for what is said and `far_page` for that process. All of
//! it goes through here: neither process knows the other one, and what they say of
//! each other counts only as far as the browser has seen it itself.
//!
//! | said by                | counts because                                      |
//! |------------------------|-----------------------------------------------------|
//! | page: input for a frame| it is among what the browser has just sent the page, and where the frame is |
//! | page: origins around   | that of the page and of far frames are known here; any other has to be of the site of the page |
//! | frame: of a frame in it | as the page of its own, see `nest`                 |
//! | either: a letter       | it is for the origin that the receiver has here, or for a site that its process may have |
//! | either: a frame that there is | it is in the one whose document has asked for it, as the browser noted then |
//! | either: a letter       | the origin is that of the document that the browser gave out under the number |
//! | frame: which document it is that has come, writes or leads | it was given out for that frame, and is under all its sandboxes |
//! | frame: a key unused    | it is one that was sent to it                       |
//! | frame: copied text     | the user has just copied there                      |
//! | frame: list, new tab   | the user has just pressed something in it; a list opens where the frame is seen |
//! | frame: the page is to go elsewhere | its document may, by its sandbox and presses |
//! | frame: anything of a page | never: the process is given up                   |
//!
//! Nothing here waits for a process of frames, not even for its start: that is done
//! on a thread. One that does not read is given up by the connection.
//!
//! Requests, sockets, loudspeakers and bytes that wait are counted for all of the page,
//! and its frames here have at most half of each together, see `lean_shell::far::Share`.
//! What comes in at sockets is counted for all frames together, beside the page. Decoders
//! are counted by the job as ever.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicU32;

use lean_ipc::act::Act;
use lean_ipc::far_frame::{block, Near, Opened, Place, State, Word, MAX_CHUNK, MAX_FRAMES};
use lean_shell::security::{Away, Embedder, Landed};

use super::*;
use crate::far_page::{ground, Under};

mod favors;
mod nest;
mod past;

/// Most processes for frames of one page, and of all pages.
const MAX_SITES: usize = 8;
const MAX_PROCESSES: usize = 24;
/// Most bytes of the pictures of all far frames of a page.
const MAX_PICTURES: usize = 256 << 20;
/// What a document counts at least while it waits, with its headers and its thread.
const LEAST: usize = 256 << 10;
/// Far frames in far frames, as with frames in frames in one process.
const MAX_DEPTH: usize = 4;
/// Time for the page to do something about a frame that it was given.
const CLAIM: Duration = Duration::from_secs(60);
/// A click that the page passes on is not older than this,
const PASSED_ON: Duration = Duration::from_secs(5);
/// and movements of the wheel closer than this belong together.
const GESTURE: Duration = Duration::from_millis(200);
/// The document of the page, see [`Near::id`].
const TOP: u32 = 0;

/// Counts the processes of all pages.
struct Slot;

static PROCESSES: AtomicUsize = AtomicUsize::new(0);

impl Slot {
    fn take() -> Option<Slot> {
        let more = |n: usize| (n < MAX_PROCESSES).then_some(n + 1);
        PROCESSES.fetch_update(Ordering::AcqRel, Ordering::Acquire, more).ok().map(|_| Slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        PROCESSES.fetch_sub(1, Ordering::AcqRel);
    }
}

fn ring(mailbox: &Mailbox) {
    mailbox.lock().news = true;
    mailbox.wake.notify_one();
}

/// Which frame a document is for.
enum To {
    /// A new one with this number, whose stand-in is in the process of that site, or of
    /// the page.
    New(u32, Option<u32>),
    /// One that goes on: its process, and its room there.
    Old(u32, u32),
    /// The one with this number, which goes to an entry of its history.
    Back(u32, usize),
}

/// A document that has come for a frame.
struct Landing {
    to: To,
    away: Away,
    /// The room that it takes until a process has it.
    carried: Option<Taken>,
}

impl To {
    /// Whether it is for the same frame, which shows only the one that comes last.
    fn is_same(&self, other: &To) -> bool {
        match (self, other) {
            (To::New(a, _), To::New(b, _)) | (To::Back(a, _), To::Back(b, _)) => a == b,
            (To::Old(a, b), To::Old(c, d)) => (a, b) == (c, d),
            _ => false,
        }
    }
}

/// Where the threads that fetch documents leave those for far frames. The thread of the
/// page may wait for its process meanwhile and take none of them, so there are no more
/// than the frames can show, and their bytes are counted with the answers for frames.
struct Dock {
    landings: Mutex<Vec<Landing>>,
    /// The last number of a frame or a room. A process may have to do with both.
    last: AtomicU32,
    common: Common,
    mailbox: Arc<Mailbox>,
}

impl Dock {
    fn landings(&self) -> MutexGuard<'_, Vec<Landing>> {
        self.landings.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `site` is the process that has asked, `None` for that of the page.
    fn land(&self, site: Option<u32>, away: Away) -> Option<u32> {
        let (number, to) = match (site, away.from) {
            (Some(site), Some(room)) => (0, To::Old(site, room)),
            (None, Some(_)) => return None,
            (holder, None) => {
                let number = self.number();
                (number, To::New(number, holder))
            }
        };
        self.leave(to, away);
        Some(number)
    }

    fn leave(&self, to: To, mut away: Away) {
        let mut landings = self.landings();
        // Its number is told all the same: the frame is grey then, as one of too many is.
        if !make_room(&mut *landings, |l| &l.to, &to) {
            return;
        }
        let bytes = away.landed.as_ref().ok().map(|landed| landed.whole.bytes.len().max(LEAST));
        let carried = bytes.and_then(|bytes| self.common.carry(bytes));
        if bytes.is_some() && carried.is_none() {
            away.landed = Err("too much is loaded at once".into());
        }
        landings.push(Landing { to, away, carried });
        drop(landings);
        ring(&self.mailbox);
    }

    fn number(&self) -> u32 {
        self.last.fetch_add(1, Ordering::Relaxed)
    }
}

/// Whether there is room among `all` that wait for one more. One for the same frame that
/// has come before goes. Those that are not for new frames are no more than there are
/// frames.
fn make_room<T>(all: &mut Vec<T>, of: impl Fn(&T) -> &To, to: &To) -> bool {
    all.retain(|l| !of(l).is_same(to));
    let new = all.iter().filter(|l| matches!(of(l), To::New(..))).count();
    !matches!(to, To::New(..)) || new < MAX_FRAMES
}

/// A process for the frames of one site.
struct Site {
    number: u32,
    documents: Arc<Documents>,
    /// Once it runs.
    port: Option<Port>,
    /// What it knows of the documents of the page.
    told: Vec<Near>,
    process: Option<Process>,
    /// After the process, which is gone by then.
    _slot: Option<Slot>,
}

/// What has become of starting the process with this number, which takes a place.
type Started<T> = (u32, Result<(T, Slot), String>);

/// Starts a process on a thread. The place is taken from now on until the process is
/// gone, also if nobody waits for it any more: a page may take its frames away
/// faster than their processes start.
fn launch<T: Send + 'static>(
    (number, slot): (u32, Slot),
    to: mpsc::Sender<Started<T>>,
    mailbox: Arc<Mailbox>,
    make: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> std::io::Result<()> {
    let run = move || {
        let _ = to.send((number, make().map(|process| (process, slot))));
        ring(&mailbox);
    };
    let thread = std::thread::Builder::new().name("frame process".into()).stack_size(256 << 10);
    thread.spawn(lean_sys::same_job(run)).map(drop)
}

/// A frame.
struct Frame {
    /// The process with its stand-in, that of the page if `None`; and the far frame that
    /// it is in. Both follow from the document that has asked for it, and stay.
    holder: Option<u32>,
    parent: Option<u32>,
    /// How many documents are around it.
    depth: usize,
    /// What is around it, for where it goes by itself.
    around: Embedder,
    /// Its number among the documents of the page, once there is a stand-in.
    me: Option<u32>,
    born: Instant,
    /// What it is to show next, until the process takes it, and the room for that.
    landed: Option<Landed>,
    carried: Option<Taken>,
    /// Its process, its number there, and whether that has the document.
    site: Option<u32>,
    room: u32,
    open: bool,
    /// Nothing can be shown.
    failed: bool,
    /// The origin of its document, empty for one like no other, and its number in
    /// the process.
    origin: String,
    document: u32,
    /// Documents that were loaded in other processes before.
    loads: u32,
    state: State,
    size: Option<Window>,
    shown: bool,
    visible: bool,
    covered: bool,
    motion: Option<bool>,
    dark: Option<bool>,
    /// Where it is on the page, or in the far frame around it.
    place: Option<Place>,
    /// Width, height and pixels; and those that are on their way.
    picture: Option<Image>,
    coming: Option<Image>,
    /// The documents in it, but for those in far frames; and what the page knows.
    inner: Vec<Near>,
    told_inner: Vec<Near>,
    /// Clicks and movements of the wheel that it was sent, where they were on the page.
    recent: VecDeque<(u64, Instant, Command)>,
    /// As in [`Remote`], for this frame alone.
    keys: VecDeque<(Key, Mods)>,
    copies: bool,
    pressed: Option<Instant>,
    hover: Option<Update>,
    /// The scrollbars and players in it, relative to it.
    marks: Overlay,
    /// Where it was in other processes than that around it.
    past: past::Past,
}

impl Frame {
    fn is_pressed(&self) -> bool {
        self.pressed.is_some_and(|at| at.elapsed() < ACTIVATION)
    }

    /// What the page is told.
    fn sum(&self) -> State {
        let State { settled, busy, editing, loads, .. } = self.state;
        State { settled, busy, editing, loads: self.loads.saturating_add(loads), ..State::default() }
    }
}

/// Width, height and pixels.
type Image = (u32, u32, Vec<u8>);

/// What the pictures of a frame take: the one that is there, and the one that is
/// announced as if it had come.
fn weight(picture: Option<&Image>, coming: Option<&Image>) -> usize {
    let announced = coming.map_or(0, |(width, height, _)| (*width as usize).saturating_mul(*height as usize).saturating_mul(4));
    picture.map_or(0, |p| p.2.len()).saturating_add(announced)
}

/// Whether there is room for a frame with this picture and the next one beside the
/// `others`, and whether it can keep the old one until then.
fn room_for(others: usize, picture: Option<&Image>, coming: Option<&Image>) -> Option<bool> {
    let fits = |own: usize| others.saturating_add(own) <= MAX_PICTURES;
    if fits(weight(picture, coming)) {
        return Some(true);
    }
    fits(weight(None, coming)).then_some(false)
}

/// All far frames of a page.
pub(super) struct Far {
    program: Option<PathBuf>,
    instance: u32,
    mailbox: Arc<Mailbox>,
    dialogs: Dialogs,
    /// The documents in the process of the page, and the way there.
    home: Arc<Documents>,
    page: Port,
    /// What all of them may have of the requests of the page, and of what else there is.
    loading: Share,
    common: Common,
    dark: bool,
    images: bool,
    dock: Arc<Dock>,
    sites: Vec<Site>,
    /// The last number of a process.
    last: u32,
    started: (mpsc::Sender<Started<Process>>, mpsc::Receiver<Started<Process>>),
    frames: BTreeMap<u32, Frame>,
    /// The documents of the page, as that tells.
    spots: Option<Vec<Near>>,
    /// They, or their origins, are others now.
    moved: bool,
    /// Which frame has the keyboard, the pointer, and an open list.
    focus: Option<u32>,
    hovered: Option<u32>,
    list: Option<u32>,
    /// The last look of the pointer that the page wanted.
    hover: Option<Update>,
    /// Clicks and movements of the wheel that the page was sent.
    recent: VecDeque<(u64, Instant, Command)>,
    /// The number of a press beside the frame with the keyboard. Until the page has
    /// dealt with it, nobody knows who gets the next key, but not that frame.
    beside: Option<u64>,
    pointer: ((f32, f32), Mods),
    scroll: (f32, f32),
    /// What the wheel moves, and whether that is the frame itself.
    gesture: Option<(u32, Instant, bool)>,
    /// For the window, and movements of the wheel that no frame wants, with their
    /// numbers.
    out: Vec<Update>,
    unused: Vec<(u64, Update)>,
    /// Frames that look different.
    changed: BTreeSet<u32>,
    /// What is drawn over them is not told yet.
    marked: bool,
    /// The color below all of the page.
    pub(super) ground: [u8; 3],
}

impl Far {
    pub(super) fn new(program: Option<&Path>, instance: u32, dialogs: &Dialogs, process: &Process, dark: bool, images: bool) -> Far {
        let (mailbox, common) = (process.mailbox.clone(), process.common.for_frames());
        let dock = Arc::new(Dock { landings: Mutex::default(), last: AtomicU32::new(1), common: common.clone(), mailbox: mailbox.clone() });
        let to = dock.clone();
        process.documents.give_away(move |away| to.land(None, away));
        Far {
            program: program.map(Path::to_owned),
            instance,
            mailbox,
            dialogs: dialogs.clone(),
            home: process.documents.clone(),
            page: process.port.clone(),
            loading: process.loading.for_frames(),
            common,
            dark,
            images,
            dock,
            sites: Vec::new(),
            last: 0,
            started: mpsc::channel(),
            frames: BTreeMap::new(),
            spots: None,
            moved: false,
            focus: None,
            hovered: None,
            list: None,
            hover: None,
            recent: VecDeque::new(),
            beside: None,
            pointer: ((0.0, 0.0), Mods::default()),
            scroll: (0.0, 0.0),
            gesture: None,
            out: Vec::new(),
            unused: Vec::new(),
            changed: BTreeSet::new(),
            marked: false,
            ground: [255; 3],
        }
    }

    // ----- saying -----

    fn site(&self, number: Option<u32>) -> Option<&Site> {
        self.sites.iter().find(|s| Some(s.number) == number)
    }

    /// To the process of a frame that has its document.
    fn say(&self, frame: &Frame, word: Word) {
        let port = self.site(frame.site).and_then(|s| s.port.as_ref());
        if let Some(port) = port.filter(|_| frame.open) {
            let message: FromBrowser<Down> = Sent::Own(Down::Far(word));
            let _ = port.send(frame.room.into(), &message);
        }
    }

    fn say_to(&self, number: u32, word: Word) {
        if let Some(frame) = self.frames.get(&number) {
            self.say(frame, word);
        }
    }

    // ----- frames and their processes -----

    /// Takes in the documents that have come.
    fn arrive(&mut self) {
        let landings = std::mem::take(&mut *self.dock.landings());
        for Landing { to, away, carried } in landings {
            match to {
                To::New(number, holder) => self.begin(number, holder, away, carried),
                To::Old(site, room) => self.go_on(site, room, away, carried),
                To::Back(number, at) => self.come_back(number, at, away, carried),
            }
        }
    }

    /// A new frame.
    fn begin(&mut self, number: u32, holder: Option<u32>, away: Away, carried: Option<Taken>) {
        if self.frames.len() >= MAX_FRAMES {
            // Without a record it is grey, and counts as loaded once it is claimed.
            eprintln!("leanium-window: a frame stays empty: the page has too many of other sites");
            return;
        }
        // The frame that it is in may be gone, or show something else by now.
        let parent = holder.map(|site| away.room.and_then(|room| self.find(site, room)));
        if parent == Some(None) {
            return;
        }
        let depth = away.around.depth();
        let frame = Frame {
            holder,
            parent: parent.flatten(),
            depth,
            around: away.around,
            me: None,
            born: Instant::now(),
            landed: None,
            carried: None,
            site: None,
            room: 0,
            open: false,
            failed: false,
            origin: away.origin,
            document: 0,
            loads: 0,
            state: State { busy: true, ..State::default() },
            size: None,
            shown: true,
            visible: true,
            covered: false,
            motion: None,
            dark: None,
            place: None,
            picture: None,
            coming: None,
            inner: Vec::new(),
            told_inner: Vec::new(),
            marks: Overlay::default(),
            past: past::Past::default(),
            recent: VecDeque::new(),
            keys: VecDeque::new(),
            copies: false,
            pressed: None,
            hover: None,
        };
        self.frames.insert(number, frame);
        match away.landed {
            Ok(_) if depth > MAX_DEPTH => self.fail(number, "it is too deep inside of others"),
            Ok(landed) => {
                self.remember(number, None, &landed);
                self.settle(number, landed, carried);
            }
            Err(why) => self.fail(number, &why),
        }
    }

    /// A frame has led itself to another site.
    fn go_on(&mut self, site: u32, room: u32, away: Away, carried: Option<Taken>) {
        let Some(number) = self.find(site, room) else { return };
        if let Ok(landed) = &away.landed {
            self.remember(number, None, landed);
        }
        self.show_next(number, away, carried);
    }

    /// Shows another document in a frame.
    fn show_next(&mut self, number: u32, away: Away, carried: Option<Taken>) {
        self.close(number);
        let around = self.holder_of(number).map(|h| h.0);
        let home = |landed: &Landed| around.as_ref().is_some_and(|a| a.is_of_home(&landed.judge));
        match away.landed {
            Ok(landed) if home(&landed) => self.send_home(number, landed, carried),
            landed => {
                self.quit(number);
                if let Some(frame) = self.frames.get_mut(&number) {
                    frame.loads = frame.loads.saturating_add(frame.state.loads);
                    frame.state = State { busy: true, ..State::default() };
                    (frame.open, frame.site, frame.origin) = (false, None, away.origin);
                    (frame.pressed, frame.copies, frame.hover) = (None, false, None);
                    frame.keys.clear();
                    self.moved = true;
                    let origin = Some(frame.origin.clone()).filter(|o| !o.is_empty());
                    self.say_up(number, Word::Origin(origin));
                }
                match landed {
                    Ok(landed) => self.settle(number, landed, carried),
                    Err(why) => self.fail(number, &why),
                }
            }
        }
    }

    /// The document of a frame is of the site of the page, or of the far frame, around
    /// it: the process of that gets it, and the frame is one of its own from now on.
    fn send_home(&mut self, number: u32, landed: Landed, carried: Option<Taken>) {
        let Some((around, port)) = self.holder_of(number) else { return };
        let room = self.frames.get(&number).and_then(|f| f.parent).and_then(|p| self.frames.get(&p)).map(|p| p.room);
        let Some(document) = around.add(room, landed.judge.clone()) else { return self.fail(number, "too many documents") };
        let (got, bytes) = landed.into_got(document);
        self.quit(number);
        self.frames.remove(&number);
        self.moved = true;
        let run = move || {
            // Until all of it is sent.
            let _carried = carried;
            let about = u64::from(number);
            // A page that is gone hears nothing of it.
            let _ = send(&port, about, Down::Far(Word::Home(Box::new(got))))
                .and_then(|()| bytes.chunks(MAX_CHUNK).try_for_each(|b| send(&port, about, Down::Far(Word::Bytes(b.to_vec())))));
        };
        let _ = std::thread::Builder::new().name("frame document".into()).stack_size(128 << 10).spawn(run);
    }

    /// Finds a process for what a frame is to show, or starts one.
    fn settle(&mut self, number: u32, landed: Landed, carried: Option<Taken>) {
        let known = self.sites.iter().find(|s| s.documents.is_of_home(&landed.judge)).map(|s| s.number);
        let site = match known {
            Some(site) => Ok(site),
            None => self.start(landed.judge.clone()),
        };
        match site {
            Ok(site) => {
                if let Some(frame) = self.frames.get_mut(&number) {
                    (frame.site, frame.landed, frame.carried, frame.failed) = (Some(site), Some(landed), carried, false);
                }
            }
            Err(why) => self.fail(number, &why),
        }
    }

    fn start(&mut self, judge: Judge) -> Result<u32, String> {
        let slot = Slot::take().filter(|_| self.sites.len() < MAX_SITES).ok_or("too many processes for frames")?;
        self.last = self.last.saturating_add(1);
        let number = self.last;
        let documents = Arc::new(Documents::new(judge));
        let dock = self.dock.clone();
        documents.give_away(move |away| dock.land(Some(number), away));
        let (program, instance, mailbox, dialogs) = (self.program.clone(), self.instance, self.mailbox.clone(), self.dialogs.clone());
        let (theirs, common, to) = (documents.clone(), self.common.clone(), self.started.0.clone());
        let bell = mailbox.clone();
        launch((number, slot), to, bell, move || Process::start(program.as_deref(), instance, &mailbox, &dialogs, theirs, common)).map_err(told)?;
        self.sites.push(Site { number, documents, port: None, told: Vec::new(), process: None, _slot: None });
        Ok(number)
    }

    fn find(&self, site: u32, room: u32) -> Option<u32> {
        self.frames.iter().find(|(_, f)| f.open && (f.site, f.room) == (Some(site), room)).map(|(n, _)| *n)
    }

    /// A frame has nothing to do with the user any more.
    fn quit(&mut self, number: u32) {
        self.focus.take_if(|n| *n == number);
        if self.hovered.take_if(|n| *n == number).is_some() {
            self.out.extend(self.hover.clone());
        }
        if self.list.take_if(|n| *n == number).is_some() {
            self.out.push(Update::Popup(None));
        }
    }

    /// Nothing can be shown in a frame. The page lives on, and hears that it has
    /// loaded: no more is for it to know.
    fn fail(&mut self, number: u32, why: &str) {
        self.quit(number);
        if !self.frames.contains_key(&number) {
            return;
        }
        eprintln!("leanium-window: a frame shows nothing: {why}");
        self.close(number);
        if let Some(frame) = self.frames.get_mut(&number) {
            frame.loads = frame.loads.saturating_add(frame.state.loads).max(1);
            frame.state = State { settled: true, ..State::default() };
            (frame.failed, frame.open, frame.site) = (true, false, None);
            (frame.landed, frame.carried, frame.picture, frame.coming) = (None, None, None, None);
            self.changed.insert(number);
            let state = frame.sum();
            self.say_up(number, Word::State(state));
        }
    }

    fn give_up(&mut self, site: u32, why: &str) {
        eprintln!("leanium-window: a process of frames is given up: {why}");
        // Killed with this.
        self.sites.retain(|s| s.number != site);
        let lost: Vec<u32> = self.frames.iter().filter(|(_, f)| f.site == Some(site)).map(|(n, _)| *n).collect();
        lost.into_iter().for_each(|n| self.fail(n, "its process has ended"));
    }

    /// Gives the documents that wait to the processes that are there.
    fn open_ready(&mut self) {
        let ready = |f: &Frame| f.landed.is_some() && f.me.is_some() && f.size.is_some() && self.site(f.site).is_some_and(|s| s.port.is_some());
        let ready: Vec<u32> = self.frames.iter().filter(|(_, f)| self.spots.is_some() && ready(f)).map(|(n, _)| *n).collect();
        for number in ready {
            if let Err(why) = self.open(number) {
                self.fail(number, &why);
            }
        }
    }

    fn open(&mut self, number: u32) -> Result<(), String> {
        let room = self.dock.number();
        if block(room).is_none() {
            return Err("too many frames so far".into());
        }
        // Before the first word about the frame.
        let (site, around) = (self.frames.get(&number).and_then(|f| f.site), self.around());
        self.tell_site(site, &around);
        let frame = self.frames.get_mut(&number).ok_or("a frame that is gone")?;
        let site = self.sites.iter().find(|s| Some(s.number) == frame.site).ok_or("a process that is gone")?;
        let (Some(landed), Some(window), Some(me), Some(port)) = (frame.landed.take(), frame.size, frame.me, site.port.clone()) else {
            return Err("a frame that is not ready".into());
        };
        let Landed { judge, whole, sandbox, referrer } = landed;
        let document = site.documents.add(Some(room), judge).ok_or("too many documents")?;
        site.documents.embed(room, frame.around.clone());
        (frame.room, frame.document, frame.open) = (room, document, true);
        let carried = frame.carried.take();
        let opened = Opened {
            document,
            url: whole.url,
            kind: whole.kind,
            charset: whole.charset,
            headers: whole.headers,
            sandbox,
            referrer,
            me,
            depth: u8::try_from(frame.depth).unwrap_or(u8::MAX),
            around: Vec::new(),
            window,
            dark: frame.dark.unwrap_or(self.dark),
            images: self.images,
            length: u32::try_from(whole.bytes.len()).map_err(told)?,
        };
        let motion = frame.motion.map(Word::Motion);
        let first = [Word::Open(Box::new(opened)), Word::Shown(frame.shown), Word::Visible(frame.visible), Word::Covered(frame.covered)];
        for word in first.into_iter().chain(motion) {
            self.say_to(number, word);
        }
        let bytes = whole.bytes;
        let run = move || {
            let _carried = carried;
            let mut pieces = bytes.chunks(MAX_CHUNK);
            let _ = pieces.try_for_each(|b| send(&port, room.into(), Down::Far(Word::Bytes(b.to_vec()))));
        };
        std::thread::Builder::new().name("frame document".into()).stack_size(128 << 10).spawn(run).map(drop).map_err(told)
    }

    /// Does what there is to do, and hears the processes of the frames.
    fn step(&mut self) {
        self.arrive();
        while let Ok((number, process)) = self.started.1.try_recv() {
            match process {
                Ok((mut process, slot)) => {
                    process.loading = self.loading.clone();
                    // One that does not read must not hold the page up.
                    process.patience = Duration::ZERO;
                    process.desk.is_strict = true;
                    // Else nobody needs it any more.
                    if let Some(site) = self.sites.iter_mut().find(|s| s.number == number) {
                        site.port = Some(process.port.clone());
                        (site.process, site._slot) = (Some(process), Some(slot));
                    }
                }
                Err(why) => self.give_up(number, &why),
            }
        }
        self.open_ready();
        let numbers: Vec<u32> = self.sites.iter().map(|s| s.number).collect();
        for number in numbers {
            let Some(mut process) = self.sites.iter_mut().find(|s| s.number == number).and_then(|s| s.process.take()) else { continue };
            let heard = self.listen(number, &mut process);
            self.out.extend(process.saved_there().into_iter().map(Update::Save));
            if let Some(site) = self.sites.iter_mut().find(|s| s.number == number) {
                site.process = Some(process);
            }
            if let Err(why) = heard {
                self.give_up(number, &why);
            }
        }
        // What the page has not taken it does not want any more.
        self.frames.retain(|_, f| f.me.is_some() || f.born.elapsed() < CLAIM);
        self.sites.retain(|s| self.frames.values().any(|f| f.site == Some(s.number)));
        if std::mem::take(&mut self.moved) {
            self.tell_around();
        }
    }

    fn listen(&mut self, site: u32, process: &mut Process) -> Result<(), String> {
        for _ in 0..QUEUE {
            match process.take()? {
                Some((about, Up::Far(word))) => {
                    let Ok(about) = u32::try_from(about) else { continue };
                    match self.find(site, about) {
                        Some(number) => self.from_frame(number, word)?,
                        // Of a frame in one of its own. One that is closed may still
                        // have something to say.
                        None => self.from_around(Some(site), about, word),
                    }
                }
                Some((about, message)) => self.favor(site, process, about, message)?,
                None => return Ok(()),
            }
        }
        // The page has its turn.
        ring(&self.mailbox);
        Ok(())
    }

    // ----- what the page says -----

    /// Takes in what the page says of a frame.
    pub(super) fn from_page(&mut self, about: u64, word: Word) {
        match word {
            Word::Places(places) => {
                self.arrive();
                self.places(None, places);
            }
            Word::Around(spots) => self.page_has(spots),
            word => {
                if let Ok(number) = u32::try_from(about) {
                    self.from_around(None, number, word);
                }
            }
        }
    }

    /// Takes in what the process with the stand-in of a frame says of that.
    fn from_around(&mut self, holder: Option<u32>, number: u32, word: Word) {
        // It may be of one that has just come.
        self.arrive();
        if let Word::Claim(me) = word {
            let claimed = self.claim(holder, number, me);
            let state = self.frames.get(&number).filter(|_| claimed).map(Frame::sum);
            self.moved |= claimed;
            let state = state.unwrap_or(State { loads: 1, settled: true, ..State::default() });
            return self.say_holder(holder, number, Word::State(state));
        }
        if self.frames.get(&number).is_none_or(|f| f.holder != holder) {
            return;
        }
        match word {
            Word::Act(act) => return self.input(number, act),
            Word::Letter(letter) => {
                let parent = self.frames.get(&number).and_then(|f| f.parent);
                // Only that of the page is around no frame.
                if parent.is_some() == holder.is_some() {
                    self.write(parent, *letter);
                }
            }
            Word::Close => {
                self.quit(number);
                self.close(number);
                self.frames.remove(&number);
            }
            order => self.order(number, order),
        }
    }

    /// Passes on what the page tells a frame. What came before the frame has its
    /// document is told with that.
    fn order(&mut self, number: u32, word: Word) {
        // The keyboard is only for those who have it to pass on.
        let within = |outer| self.focus.is_some_and(|f| self.is_within(f, outer));
        let has_focus = within(number);
        let may_focus = self.frames.get(&number).and_then(|f| f.parent).is_none_or(within);
        let Some(frame) = self.frames.get_mut(&number) else { return };
        match &word {
            Word::Size(window) => frame.size = Some(*window),
            Word::Shown(on) => frame.shown = *on,
            Word::Visible(on) => frame.visible = *on,
            Word::Covered(on) => frame.covered = *on,
            Word::Dark(on) => frame.dark = Some(*on),
            Word::Motion(on) => frame.motion = Some(*on),
            Word::Freeze => {}
            Word::Focus(_) if may_focus => self.focus = Some(number),
            Word::Focus(_) => return,
            Word::Blur => {
                self.focus.take_if(|_| has_focus);
            }
            // Nobody says these here.
            _ => return,
        }
        self.say_to(number, word);
    }

    /// Notes what the page is sent of the user.
    pub(super) fn note(&mut self, number: u64, command: &Command) {
        match command {
            Command::Mouse { kind, point, mods } => {
                self.pointer = (*point, *mods);
                if !matches!(kind, MouseKind::Down(_) | MouseKind::Up(_)) {
                    return;
                }
                let at = (point.0 + self.scroll.0, point.1 + self.scroll.1);
                let is_in = |n| self.whole(n).is_some_and(|w| w.place(at).1);
                if matches!(kind, MouseKind::Down(_)) && self.focus.is_some_and(|n| !is_in(n)) {
                    self.beside = Some(number);
                }
            }
            Command::Wheel { point, mods, .. } => self.pointer = (*point, *mods),
            Command::Scroll(x, y) => return self.scroll = (*x, *y),
            _ => return,
        }
        if self.recent.len() >= RECENT {
            self.recent.pop_front();
        }
        self.recent.push_back((number, Instant::now(), command.clone()));
    }

    /// What is around a frame says that input was for that. It is taken from what the
    /// browser has sent there, at the place where the browser has the frame.
    fn input(&mut self, number: u32, act: Act) {
        let Some(whole) = self.whole(number) else { return };
        let Some((parent, state)) = self.frames.get(&number).filter(|f| f.open).map(|f| (f.parent, f.state)) else { return };
        let on_page = |p: (f32, f32), scroll: (f32, f32)| (p.0 + scroll.0, p.1 + scroll.1);
        let pointer = on_page(self.pointer.0, self.scroll);
        // What frames were sent is noted by its place on the page.
        let scroll = if parent.is_none() { self.scroll } else { (0.0, 0.0) };
        let wanted = hand::command(act);
        let command = match wanted {
            Command::Mouse { kind: MouseKind::Move, .. } => {
                let deeper = |n: u32| self.is_within(n, number) && self.whole(n).is_some_and(|w| w.place(pointer).1);
                if !self.hovered.is_some_and(deeper) {
                    self.hovered = Some(number);
                    let hover = self.frames.get(&number).and_then(|f| f.hover.clone());
                    self.out.extend(hover);
                }
                Command::Mouse { kind: MouseKind::Move, point: whole.place(pointer).0, mods: self.pointer.1 }
            }
            Command::Mouse { kind: MouseKind::Leave, .. } => {
                if self.hovered.is_some_and(|h| self.is_within(h, number)) {
                    self.hovered = parent;
                    let hover = match parent.and_then(|p| self.frames.get(&p)) {
                        Some(frame) => frame.hover.clone(),
                        None => self.hover.clone(),
                    };
                    self.out.extend(hover);
                }
                Command::Mouse { kind: MouseKind::Leave, point: (-1.0, -1.0), mods: self.pointer.1 }
            }
            Command::Mouse { .. } | Command::Wheel { .. } => {
                let presses = matches!(wanted, Command::Mouse { kind: MouseKind::Down(_), .. });
                let releases = matches!(wanted, Command::Mouse { kind: MouseKind::Up(_), .. });
                let same = |(_, at, c): &(u64, Instant, Command)| {
                    let point = match (c, &wanted) {
                        (Command::Mouse { kind, point, .. }, Command::Mouse { kind: wanted, .. }) if kind == wanted => point,
                        (Command::Wheel { point, .. }, Command::Wheel { .. }) => point,
                        _ => return false,
                    };
                    at.elapsed() < PASSED_ON && (releases || whole.place(on_page(*point, scroll)).1)
                };
                let sent = match parent {
                    None => &mut self.recent,
                    Some(parent) => match self.frames.get_mut(&parent) {
                        Some(frame) => &mut frame.recent,
                        None => return,
                    },
                };
                let Some(at) = sent.iter().position(same) else { return };
                let Some((turn, when, mut command)) = sent.remove(at) else { return };
                if presses {
                    // What was before that was not for the frame.
                    sent.drain(..at);
                }
                let (Command::Mouse { point, .. } | Command::Wheel { point, .. }) = &mut command else { return };
                let there = on_page(*point, scroll);
                *point = there;
                let noted = command.clone();
                if let Command::Wheel { delta, notched, .. } = command {
                    let moves = |d: f32, at: f32, most: f32| d < 0.0 && at > 0.0 || d > 0.0 && at < most - 0.5;
                    let able = moves(delta.0, state.scroll.0, state.most.0) || moves(delta.1, state.scroll.1, state.most.1);
                    // One in it may want that.
                    let inner = |(n, f): (&u32, &Frame)| f.parent == Some(number) && self.whole(*n).is_some_and(|w| w.place(there).1);
                    let deeper = self.frames.iter().any(inner);
                    // One movement stays with what it began to scroll.
                    let going = self.gesture.filter(|(n, at, _)| *n == number && at.elapsed() < GESTURE).map(|g| g.2);
                    let inside = going.unwrap_or(able || state.wheel || deeper);
                    self.gesture = Some((number, Instant::now(), inside));
                    if !inside {
                        return self.unused.push((turn | LATE, Update::WheelDefault { delta, notched }));
                    }
                }
                if presses {
                    self.focus = Some(number);
                }
                if let Some(frame) = self.frames.get_mut(&number) {
                    if presses {
                        frame.pressed = Some(Instant::now());
                    }
                    if frame.recent.len() >= RECENT {
                        frame.recent.pop_front();
                    }
                    frame.recent.push_back((turn, when, noted));
                }
                if let Command::Mouse { point, .. } | Command::Wheel { point, .. } = &mut command {
                    *point = whole.place(there).0;
                }
                command
            }
            // Keys do not go through the page.
            _ => return,
        };
        self.pass(number, &command);
    }

    /// Sends input to a frame, which is at rest again when it says so.
    fn pass(&mut self, number: u32, command: &Command) {
        let (Some(act), Some(frame)) = (hand::act(command), self.frames.get_mut(&number)) else { return };
        frame.state.busy = true;
        self.say_to(number, Word::Act(act));
    }

    /// Takes what is for a frame and not for the page: the keyboard, if a frame has
    /// it, and what the user has chosen in its list. Returns whether it was.
    pub(super) fn takes(&mut self, command: &Command) -> bool {
        if let Command::Choose(entry) = command {
            let Some(number) = self.list.take() else { return false };
            self.out.push(Update::Popup(None));
            self.say_to(number, Word::Choose(entry.and_then(|e| u32::try_from(e).ok())));
            return true;
        }
        if let Command::Files { ask, paths } = command {
            return self.hand(*ask, paths);
        }
        let Some(number) = self.focus else { return false };
        if self.beside.is_some_and(|press| self.mailbox.lock().done < press) {
            return false;
        }
        let Some(frame) = self.frames.get_mut(&number).filter(|f| f.open) else { return false };
        match command {
            Command::Key { key, mods, down, .. } => {
                if *down {
                    if *key != Key::Escape && !key.is_modifier() {
                        frame.pressed = Some(Instant::now());
                    }
                    if is_copy(key, *mods) {
                        frame.copies = true;
                    }
                    if frame.keys.len() >= RECENT {
                        frame.keys.pop_front();
                    }
                    frame.keys.push_back((key.clone(), *mods));
                }
            }
            Command::Compose { acts, .. } => {
                if *acts {
                    frame.pressed = Some(Instant::now());
                }
            }
            _ => return false,
        }
        self.pass(number, command);
        true
    }

    /// The page wants the pointer to look like this. Returns whether it does: not
    /// while it is over a frame.
    pub(super) fn hover(&mut self, hover: &Update) -> bool {
        self.hover = Some(hover.clone());
        self.hovered.is_none()
    }

    // ----- what frames say -----

    fn from_frame(&mut self, number: u32, word: Word) -> Result<(), String> {
        let place = if matches!(word, Word::List(_)) { self.whole(number) } else { None };
        let Some(frame) = self.frames.get_mut(&number) else { return Ok(()) };
        let documents = self.sites.iter().find(|s| Some(s.number) == frame.site).map(|s| s.documents.clone());
        let Some(documents) = documents else { return Ok(()) };
        match word {
            Word::State(state) => {
                let mut entered = None;
                if state.document != frame.document {
                    if let Some(judge) = documents.get_in(frame.room, state.document) {
                        frame.document = state.document;
                        let origin = Some(judge.origin()).filter(|o| o != "null").unwrap_or_default();
                        if origin != frame.origin {
                            frame.origin = origin.clone();
                            self.moved = true;
                            entered = Some(Some(origin).filter(|o| !o.is_empty()));
                        }
                    }
                }
                let before = frame.sum();
                frame.state = state;
                let now = frame.sum();
                if let Some(origin) = entered {
                    self.say_up(number, Word::Origin(origin));
                }
                if before != now {
                    self.say_up(number, Word::State(now));
                }
            }
            Word::Around(spots) => self.frame_has(number, spots),
            Word::Places(places) => {
                self.arrive();
                self.places(Some(number), places);
            }
            Word::Travel(by) => self.travel(number, by),
            Word::Out(back) => {
                if self.focus == Some(number) {
                    self.focus = frame.parent;
                    self.say_up(number, Word::Out(back));
                }
            }
            Word::Act(act) => {
                let Command::Key { key, mods, .. } = hand::command(act) else { return Ok(()) };
                if let Some(at) = frame.keys.iter().position(|k| *k == (key.clone(), mods)) {
                    frame.keys.remove(at);
                    self.out.push(Update::KeyDefault(key, mods));
                }
            }
            Word::Tell(tell) => {
                let update = self.weigh(number, &documents, tell);
                self.out.extend(update);
            }
            Word::List(None) => {
                if self.list.take_if(|n| *n == number).is_some() {
                    self.out.push(Update::Popup(None));
                }
            }
            Word::List(Some(mut list)) => match place.filter(|_| frame.is_pressed()).and_then(|whole| whole.keep(list.area)) {
                Some(area) => {
                    (list.area, list.fixed) = (area, false);
                    self.list = Some(number);
                    self.out.push(Update::Popup(Some(desk::popup(list))));
                }
                None => self.say_to(number, Word::Choose(None)),
            },
            Word::Picture(width, height) => {
                frame.coming = Some((width, height, Vec::new()));
                // What the others have announced comes, too.
                let others = self.frames.iter().filter(|(n, _)| **n != number);
                let others = others.map(|(_, f)| weight(f.picture.as_ref(), f.coming.as_ref())).fold(0, usize::saturating_add);
                let Some(frame) = self.frames.get_mut(&number) else { return Ok(()) };
                match room_for(others, frame.picture.as_ref(), frame.coming.as_ref()) {
                    Some(true) => {}
                    // If it has to be put together meanwhile, it is seen through.
                    Some(false) => frame.picture = None,
                    None => self.fail(number, "the pictures of all frames are too large"),
                }
            }
            Word::Pixels(bytes) => {
                let (width, height, mut all) = frame.coming.take().ok_or("pixels of no picture")?;
                let length = width as usize * height as usize * 4;
                if bytes.is_empty() || all.len() + bytes.len() > length {
                    return Err("more pixels than it said".into());
                }
                all.extend(bytes);
                if all.len() < length {
                    frame.coming = Some((width, height, all));
                } else {
                    frame.picture = Some((width, height, all));
                    self.changed.insert(number);
                    self.say_to(number, Word::Taken);
                }
            }
            Word::Letter(letter) => self.write(Some(number), *letter),
            _ => return Err("what only others say of a frame".into()),
        }
        Ok(())
    }

    /// What of this the browser is to do.
    fn weigh(&mut self, number: u32, documents: &Documents, tell: Tell) -> Option<Update> {
        let frame = self.frames.get_mut(&number)?;
        Some(match tell {
            Tell::Hover { cursor, link } => {
                let hover = Update::Hover { cursor: hand::cursor(cursor), link };
                frame.hover = Some(hover.clone());
                (self.hovered == Some(number)).then_some(hover)?
            }
            Tell::Clipboard(text) => std::mem::take(&mut frame.copies).then_some(Update::Clipboard(text))?,
            Tell::Navigate { url, post, form, new_tab, replace, by, .. } => {
                let judge = documents.get_in(frame.room, by)?;
                let pressed = frame.is_pressed();
                let may = if new_tab { pressed && judge.may_open_tabs() } else { judge.may_leave_page(pressed) };
                let mut to = Some(()).filter(|()| may).and_then(|()| documents.navigation(by, &url, post, form, new_tab))?;
                to.touched = frame.pressed.take().filter(|_| pressed);
                Update::Navigate { to, new_tab, replace }
            }
            // Of a page, not of a frame.
            _ => return None,
        })
    }

    // ----- for the page -----

    /// Whether nothing is about to change.
    pub(super) fn is_quiet(&self) -> bool {
        // One that nobody has claimed the page is still busy with, or never was.
        self.dock.landings().is_empty() && self.frames.values().all(|f| f.me.is_none() || !f.state.busy)
    }

    /// What is below a part of the page, in the pixels of that. `part` is where it
    /// is: left, top, width and height.
    fn under(&self, part: [i64; 4], scale: f32) -> Vec<Under<'_>> {
        let [left, top, width, height] = part;
        let px = |v: f32| (v * scale).round() as i64;
        let rect = |[x, y, w, h]: [f32; 4]| [px(x).saturating_sub(left), px(y).saturating_sub(top), px(w), px(h)];
        let seen = |at: i64, size: i64, room: i64| at < room && at.saturating_add(size) > 0;
        // One that is in another lies below that, which has a hole there.
        let mut all: Vec<(&Frame, nest::Whole)> = self.frames.iter().filter_map(|(n, f)| Some((f, self.whole(*n)?))).collect();
        all.sort_by_key(|(f, _)| f.depth);
        all.into_iter().filter_map(|(f, whole)| {
            let (area, clip) = (rect(whole.area), rect(whole.clip));
            if !seen(clip[0], clip[2], width) || !seen(clip[1], clip[3], height) {
                return None;
            }
            // What is not there yet is seen through, what will not come is grey.
            let picture = f.picture.as_ref().map(|(w, h, p)| (*w, *h, p.as_slice()));
            Some(Under { area, clip, picture: picture.or((!f.failed).then_some((0, 0, &[][..]))) })
        })
        .collect()
    }
}

/// Whether this key copies or cuts.
pub(super) fn is_copy(key: &Key, mods: Mods) -> bool {
    mods.primary() && matches!(key, Key::Text(t) if t.eq_ignore_ascii_case("c") || t.eq_ignore_ascii_case("x"))
}

impl Remote<'_> {
    /// Looks after the far frames of the page.
    pub(super) fn attend(&mut self, post: &Post) {
        self.far.step();
        for (about, update) in std::mem::take(&mut self.far.unused) {
            post.send(PageEvent::Update(about, update));
        }
        if !self.far.out.is_empty() {
            // The keyboard goes past the page, so its last number is too old.
            let about = self.process.mailbox.lock().done.max(self.passed);
            for update in std::mem::take(&mut self.far.out) {
                post.send(PageEvent::Update(about, update));
            }
        }
        if std::mem::take(&mut self.far.marked) {
            post.send(PageEvent::Overlay(self.marks()));
        }
        if self.compose_again() {
            // Nothing else has the window draw once the new tiles are there.
            self.scene.fall_behind();
            self.scene.announce();
            (post.waker)();
        }
    }

    /// What is drawn over the page and its frames.
    pub(super) fn marks(&self) -> Overlay {
        let mut all = self.overlay.clone();
        self.far.mark(&mut all);
        all
    }

    /// Puts the frames that look different into the rows that show them.
    fn compose_again(&mut self) -> bool {
        let changed = std::mem::take(&mut self.far.changed);
        if changed.is_empty() || self.raw.is_empty() {
            return false;
        }
        let g = self.scene.geometry();
        let areas: Vec<[f32; 4]> = changed.iter().filter_map(|n| Some(self.far.whole(*n)?.clip)).collect();
        let (scene, mut any) = (self.scene.clone(), false);
        let rows: Vec<u32> = self.raw.keys().copied().collect();
        for row in rows {
            let (top, bottom) = ((row * TILE) as f32 / g.scale, (row.saturating_add(1).saturating_mul(TILE)) as f32 / g.scale);
            if areas.iter().any(|a| a[1] < bottom && a[1] + a[3] > top) {
                any |= self.compose(&scene, row).is_ok();
            }
        }
        any
    }

    /// Makes a row of what the page has painted and the far frames below that.
    pub(super) fn compose(&mut self, scene: &Scene, row: u32) -> Result<(), String> {
        let Some(mut rgba) = self.raw.get(&row).cloned() else { return Ok(()) };
        let g = scene.geometry();
        let width = g.content.0;
        let height = rgba.len() as i64 / (i64::from(width) * 4).max(1);
        for under in self.far.under([0, i64::from(row) * i64::from(TILE), width.into(), height], g.scale) {
            under.lay(&mut rgba, width);
        }
        // What else is behind a frame that is seen through is not known here.
        ground(&mut rgba, self.far.ground);
        self.put(scene, row, rgba)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_are_only_so_many_processes() {
        let mut all: Vec<Slot> = std::iter::from_fn(Slot::take).take(2 * MAX_PROCESSES).collect();
        assert_eq!(all.len(), MAX_PROCESSES);
        all.pop();
        // One that starts has its place, whether or not its frame is still there.
        let ((to, from), (go, wait)) = (mpsc::channel(), mpsc::channel::<()>());
        launch((1, Slot::take().unwrap()), to, Arc::default(), move || wait.recv().map_err(told)).unwrap();
        drop(from);
        assert!(Slot::take().is_none());
        go.send(()).unwrap();
        let start = Instant::now();
        while Slot::take().is_none() {
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::yield_now();
        }
    }

    /// Nobody takes them while the thread of the page waits for a layout.
    #[test]
    fn documents_that_wait_do_not_pile_up() {
        let mut all: Vec<To> = Vec::new();
        let mut leave = |to: To| {
            let fits = make_room(&mut all, |l| l, &to);
            if fits {
                all.push(to);
            }
            (fits, all.len())
        };
        for n in 0..100 {
            assert_eq!(leave(To::New(n, None)).0, (n as usize) < MAX_FRAMES);
        }
        // A frame that goes on shows the last one only, and none is kept from that.
        for _ in 0..100 {
            assert_eq!(leave(To::Old(1, 7)), (true, MAX_FRAMES + 1));
        }
        assert_eq!(leave(To::Old(2, 7)), (true, MAX_FRAMES + 2));
        assert_eq!((leave(To::Back(7, 1)), leave(To::Back(7, 2))), ((true, MAX_FRAMES + 3), (true, MAX_FRAMES + 3)));
        assert!(!leave(To::New(100, Some(1))).0);
    }

    #[test]
    fn announced_pictures_take_room() {
        // First all are announced, then all come.
        const SIDE: u32 = 4096;
        let mut coming: Vec<Option<Image>> = Vec::new();
        for _ in 0..MAX_FRAMES {
            let others = coming.iter().map(|c| weight(None, c.as_ref())).sum();
            let next = Some((SIDE, SIDE, Vec::new()));
            if room_for(others, None, next.as_ref()).is_some() {
                coming.push(next);
            }
        }
        assert_eq!(coming.len(), MAX_PICTURES / (SIDE as usize * SIDE as usize * 4));
        // The old picture goes if there is no room for both.
        let (old, new) = (Some((10, 10, vec![0; 400])), Some((10, 10, Vec::new())));
        assert_eq!(room_for(MAX_PICTURES - 800, old.as_ref(), new.as_ref()), Some(true));
        assert_eq!(room_for(MAX_PICTURES - 799, old.as_ref(), new.as_ref()), Some(false));
        assert_eq!(room_for(MAX_PICTURES - 399, old.as_ref(), new.as_ref()), None);
    }

    #[test]
    fn copying_is_a_key() {
        let primary = Mods { meta: true, ctrl: true, ..Mods::default() };
        assert!(is_copy(&Key::Text("C".into()), primary) && is_copy(&Key::Text("x".into()), primary));
        assert!(!is_copy(&Key::Text("c".into()), Mods::default()) && !is_copy(&Key::Enter, primary));
    }
}
