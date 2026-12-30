//! Frames of another site than the page, each site in a process of its own, see
//! `lean_ipc::far_frame` for what is said and `far_page` for that process. All of
//! it goes through here: neither process knows the other one, and what they say of
//! each other counts only as far as the browser has seen it itself.
//!
//! | said by                | counts because                                      |
//! |------------------------|-----------------------------------------------------|
//! | page: input for a frame| the browser has just sent it that under this number, and the frame was there |
//! | page: input for none  | the browser has just sent it that. Keys wait until it says so, see `keyboard` |
//! | either: script gives a frame the keyboard | the document around it has that, and has not taken it out of another frame |
//! | page: origins around   | that of the page and of far frames are known here; any other has to be of the site of the page |
//! | frame: of a frame in it | as the page of its own, see `nest`                 |
//! | either: a letter       | it is for the origin that the receiver has here, or for a site that its process may have |
//! | either: a frame that there is | it is in the one whose document has asked for it, as the browser noted then |
//! | either: a letter       | the origin is that of the document that the browser gave out under the number |
//! | frame: which document it is that has come, writes or leads | it was given out for that frame, and is under all its sandboxes |
//! | frame: a key unused    | it is one that was sent to it                       |
//! | frame: copied text     | the user has just copied there                      |
//! | frame: list, new tab   | the user has just pressed something in it; a list opens where the frame is seen |
//! | frame: a drag begins    | the button went down in it and is down; what is over it or dropped there, see `drag` |
//! | frame: what is under the pointer, for the menu | the user has just pressed the other button in it, once for each press; addresses as `menu` has them |
//! | frame: the page is to go elsewhere | its document may, by its sandbox and presses |
//! | either: it fills the screen | see `screen`: a press in it, and the browser has judged all around it |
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
use std::sync::atomic::AtomicU32;

use lean_ipc::act::Act;
use lean_ipc::far_frame::{block, Near, Opened, Place, State, Word, MAX_FRAMES};
use lean_shell::security::{Away, Embedder, Landed};
use lean_shell::session::PageBody;

pub(super) use input::{is_too_much, is_typed, overtakes};

use super::*;
use super::picture::Picture;
use crate::far_page::{ground, Lead, Under};

pub(super) mod asks;
mod drag;
mod favors;
mod finds;
mod input;
mod keyboard;
mod nest;
mod past;
mod print;
mod screen;
mod turns;
mod worlds;

/// Most processes for frames of one page, and of all pages. See `turns` for what is above.
const MAX_SITES: usize = 12;
const MAX_PROCESSES: usize = 24;
/// Most bytes of the pictures of all far frames of a page.
const MAX_PICTURES: usize = 256 << 20;
/// What a document counts until it has ended: what waits of it between the server and the
/// process, its headers and its thread.
const WAITING: usize = (1 << 20) + (256 << 10);
/// Most documents that still arrive for frames which are in the process around them now.
const MAX_HOMES: usize = MAX_FRAMES;
/// Far frames in far frames, as with frames in frames in one process.
const MAX_DEPTH: usize = 4;
/// Time for the page to do something about a frame that it was given.
const CLAIM: Duration = Duration::from_secs(60);
/// A click that the page passes on is not older than this,
const PASSED_ON: Duration = Duration::from_secs(5);
/// movements of the wheel closer than this belong together,
const GESTURE: Duration = Duration::from_millis(200);
/// and keys wait no longer than this until it is known whose they are. Then they are lost.
const DECIDED: Duration = Duration::from_secs(5);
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
/// than the frames can show, and what waits of their bytes is counted with the answers for
/// frames. A server waits as long as nobody reads.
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
        let carried = if away.landed.is_ok() { self.common.carry(WAITING) } else { None };
        if away.landed.is_ok() && carried.is_none() {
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

/// A process for the frames of one site. Those that a sandbox gives an origin like no other
/// are in another one than the rest of the site, but for those in a document of the site
/// itself: they are where that is, as in the process of the page.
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
    /// The bytes of what it shows, as long as they arrive.
    stream: Option<coming::Coming>,
    /// Its process, its number there, and whether that has the document.
    site: Option<u32>,
    room: u32,
    open: bool,
    /// Nothing can be shown.
    failed: bool,
    /// There is no process for it yet, see `turns`.
    waits: bool,
    /// The origin of its document, empty for one like no other, and its number in
    /// the process.
    origin: String,
    document: u32,
    /// Documents that were loaded in other processes before.
    loads: u32,
    /// The page was told that the document has loaded before that came, as there was no process
    /// for it, or before it was fetched again. It does not hear of that twice.
    again: bool,
    state: State,
    size: Option<Window>,
    shown: bool,
    visible: bool,
    covered: bool,
    motion: Option<bool>,
    dark: Option<bool>,
    embedder_dark: bool,
    /// How many pixels its pictures have for one of the screen.
    detail: f32,
    transformed: bool,
    /// Where it is on the page, or in the far frame around it.
    place: Option<Place>,
    /// Width, height and pixels; and those that are on their way. No two pictures of the
    /// page have the same serial number.
    serial: u64,
    picture: Option<Picture>,
    coming: Option<Image>,
    /// One for paper.
    printing: print::Printing,
    /// The documents in it, but for those in far frames; and what the page knows.
    inner: Vec<Near>,
    told_inner: Vec<Near>,
    /// Clicks and movements of the wheel that it was sent.
    recent: VecDeque<input::Given>,
    /// The presses that it was sent and that are not over.
    downs: VecDeque<u64>,
    /// What it was sent of the wheel: the number, the distance, and whether that has notches.
    wheels: VecDeque<(u64, (f32, f32), bool)>,
    /// When the wheel was last over it, and whether that movement is for the frame itself.
    gesture: Option<(Instant, bool)>,
    /// As in [`Remote`], for this frame alone.
    keys: VecDeque<(Key, Mods)>,
    copies: bool,
    pressed: Option<Instant>,
    /// When the user has last pressed or typed something in the document that is there.
    touched: Option<Instant>,
    /// It has had letters with others, who may count on what its script knows.
    wrote: bool,
    /// The secondary button has gone down in it, and it has not said what is there.
    menu: Option<Instant>,
    hover: Option<Update>,
    /// The scrollbars and players in it, relative to it.
    marks: Overlay,
    /// Where it was in other processes than that around it.
    past: past::Past,
}

impl Frame {
    /// For the page it has loaded, although there is nothing.
    fn rest(&mut self) {
        self.loads = self.loads.saturating_add(self.own_loads()).max(1);
        self.state = State { settled: true, ..State::default() };
        self.again = true;
    }

    /// The documents that its process has loaded, but for one that the page knows of.
    fn own_loads(&self) -> u32 {
        own_loads(self.state, self.again)
    }

    /// Whether it is close to what the user sees.
    fn is_seen(&self) -> bool {
        self.shown && self.visible
    }

    /// Its picture is only here as long as it is close to what the user sees. The rows that
    /// it is in stay as they are.
    fn forget(&mut self) {
        if !self.is_seen() {
            self.picture = None;
        }
    }

    fn is_pressed(&self) -> bool {
        self.pressed.is_some_and(|at| at.elapsed() < ACTIVATION)
    }

    /// What the page is told.
    fn sum(&self) -> State {
        told_of(self.state, self.loads, self.again)
    }
}

fn own_loads(state: State, again: bool) -> u32 {
    state.loads.saturating_sub(u32::from(again))
}

/// What the page is told of a frame with this state after so many `loads`. `again`: that it has
/// loaded the document it is told already.
fn told_of(state: State, loads: u32, again: bool) -> State {
    let is_known = again && state.loads == 0;
    State {
        settled: state.settled || is_known,
        busy: state.busy && !is_known,
        editing: state.editing,
        loads: loads.saturating_add(own_loads(state, again)),
        ..State::default()
    }
}

/// A document on its way to a frame that is not far any more.
struct Home {
    /// The process, that of the page if `None`, and the number that the frame had.
    holder: Option<u32>,
    number: u32,
    way: Arc<coming::Way>,
    /// Ends it when this is dropped. The process hears of it.
    _coming: coming::Coming,
}

/// Width, height and pixels.
type Image = (u32, u32, Vec<u8>);

/// What the pictures of a frame take: the one that is there, and the one that is
/// announced as if it had come.
fn weight(picture: Option<&Picture>, coming: Option<&Image>) -> usize {
    let announced = coming.map_or(0, |(width, height, _)| (*width as usize).saturating_mul(*height as usize).saturating_mul(4));
    picture.map_or(0, Picture::bytes).saturating_add(announced)
}

/// Whether there is room for a frame with this picture and the next one beside the
/// `others`, and whether it can keep the old one until then.
fn room_for(others: usize, picture: Option<&Picture>, coming: Option<&Image>) -> Option<bool> {
    let fits = |own: usize| others.saturating_add(own) <= MAX_PICTURES;
    if fits(weight(picture, coming)) {
        return Some(true);
    }
    fits(weight(None, coming)).then_some(false)
}

/// What a far frame shows.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shows {
    /// The picture with this serial number.
    Picture(u64),
    /// None yet, or none any more: whether it has failed.
    Nothing(bool),
}

/// What of a frame is below a part of the page. If it is the same, so are the pixels.
#[derive(Debug, PartialEq)]
pub(super) struct Below {
    shows: Shows,
    area: [i64; 4],
    clip: [i64; 4],
    lead: Lead,
}

impl Below {
    /// With the picture that is there: width, height and pixels.
    fn under<'a>(&self, picture: Option<(u32, u32, &'a [u8])>) -> Under<'a> {
        Under { area: self.area, clip: self.clip, lead: self.lead, picture }
    }
}

/// All far frames of a page.
pub(super) struct Far {
    program: PageProgram,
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
    less_motion: bool,
    images: bool,
    dock: Arc<Dock>,
    sites: Vec<Site>,
    /// The last number of a process.
    last: u32,
    started: (mpsc::Sender<Started<Process>>, mpsc::Receiver<Started<Process>>),
    frames: BTreeMap<u32, Frame>,
    /// Documents on their way to frames that are not far any more.
    homes: Vec<Home>,
    /// The documents of the page, as that tells.
    spots: Option<Vec<Near>>,
    /// They, or their origins, are others now.
    moved: bool,
    /// Which frame has the keyboard, the pointer, and an open list.
    keyboard: keyboard::Keyboard,
    hovered: Option<u32>,
    list: Option<u32>,
    screens: screen::Screens,
    asks: asks::Asks,
    finds: finds::Finds,
    drags: drag::Drags,
    /// The last look of the pointer that the page wanted.
    hover: Option<Update>,
    /// Clicks and movements of the wheel that the page was sent.
    recent: VecDeque<input::Given>,
    /// The buttons that are down, and the numbers of these presses.
    downs: Vec<(u8, u64)>,
    pointer: ((f32, f32), Mods),
    scroll: (f32, f32),
    /// For the window.
    out: Vec<Update>,
    /// The height of the window, whether it shows this page, and when a process had to go for
    /// another one.
    pub(super) tall: f32,
    pub(super) in_view: bool,
    parted: Option<Instant>,
    /// The number of the last picture.
    serial: u64,
    /// What is printed; and the file, or none, for the page.
    job: Option<print::Job>,
    /// The number of the last one.
    jobs: u32,
    pub(super) file: Option<(u64, String, Option<Vec<u8>>)>,
    /// Frames may need larger or smaller pictures.
    closer: bool,
    /// Frames that look different.
    changed: BTreeSet<u32>,
    /// What is drawn over them is not told yet.
    marked: bool,
    /// The color below all of the page.
    pub(super) ground: [u8; 3],
}

impl Far {
    pub(super) fn new(program: &PageProgram, instance: u32, dialogs: &Dialogs, process: &Process, (dark, less_motion): (bool, bool), images: bool) -> Far {
        let (mailbox, common) = (process.mailbox.clone(), process.common.for_frames());
        let dock = Arc::new(Dock { landings: Mutex::default(), last: AtomicU32::new(1), common: common.clone(), mailbox: mailbox.clone() });
        let to = dock.clone();
        process.documents.give_away(move |away| to.land(None, away));
        turns::note(&mailbox);
        Far {
            program: program.clone(),
            instance,
            mailbox,
            dialogs: dialogs.clone(),
            home: process.documents.clone(),
            page: process.port.clone(),
            loading: process.loading.for_frames(),
            common,
            dark,
            less_motion,
            images,
            dock,
            sites: Vec::new(),
            last: 0,
            started: mpsc::channel(),
            frames: BTreeMap::new(),
            homes: Vec::new(),
            spots: None,
            moved: false,
            keyboard: keyboard::Keyboard::default(),
            hovered: None,
            list: None,
            screens: screen::Screens::default(),
            asks: asks::Asks::default(),
            finds: finds::Finds::default(),
            drags: drag::Drags::default(),
            hover: None,
            recent: VecDeque::new(),
            downs: Vec::new(),
            pointer: ((0.0, 0.0), Mods::default()),
            scroll: (0.0, 0.0),
            out: Vec::new(),
            tall: 0.0,
            in_view: false,
            parted: None,
            serial: 0,
            job: None,
            jobs: 0,
            file: None,
            closer: false,
            changed: BTreeSet::new(),
            marked: false,
            ground: [255; 3],
        }
    }

    /// What the processes of its frames hold.
    pub(super) fn bytes(&self) -> usize {
        self.sites.iter().filter_map(|s| s.process.as_ref()).map(Process::bytes).fold(0, usize::saturating_add)
    }

    /// The processes of its frames.
    pub(super) fn processes(&mut self) -> impl Iterator<Item = &mut Process> {
        self.sites.iter_mut().filter_map(|s| s.process.as_mut())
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
            stream: None,
            site: None,
            room: 0,
            open: false,
            failed: false,
            waits: false,
            origin: away.origin,
            document: 0,
            loads: 0,
            again: false,
            state: State { busy: true, ..State::default() },
            size: None,
            shown: true,
            visible: true,
            covered: false,
            motion: None,
            dark: None,
            embedder_dark: false,
            detail: 1.0,
            transformed: false,
            place: None,
            serial: 0,
            picture: None,
            coming: None,
            printing: print::Printing::default(),
            inner: Vec::new(),
            told_inner: Vec::new(),
            marks: Overlay::default(),
            past: past::Past::default(),
            recent: VecDeque::new(),
            downs: VecDeque::new(),
            wheels: VecDeque::new(),
            gesture: None,
            keys: VecDeque::new(),
            copies: false,
            pressed: None,
            touched: None,
            wrote: false,
            menu: None,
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
            let at = if away.replace { self.replacement(number) } else { None };
            self.remember(number, at, landed);
        }
        self.show_next(number, away, carried);
    }

    /// Shows another document in a frame.
    fn show_next(&mut self, number: u32, away: Away, carried: Option<Taken>) {
        // What was typed so far was for the old document.
        self.leave(number, Some(number));
        self.close(number);
        let around = self.holder_of(number).map(|h| h.0);
        let home = |landed: &Landed| around.as_ref().is_some_and(|a| a.is_of_home(&landed.judge));
        match away.landed {
            Ok(landed) if home(&landed) => self.send_home(number, landed, away.replace, carried),
            landed => {
                self.quit(number);
                if let Some(frame) = self.frames.get_mut(&number) {
                    frame.loads = frame.loads.saturating_add(frame.own_loads());
                    // Only what it has waited for.
                    frame.again &= frame.waits;
                    frame.state = State { busy: true, ..State::default() };
                    (frame.open, frame.site, frame.origin) = (false, None, away.origin);
                    (frame.pressed, frame.touched, frame.menu, frame.copies, frame.hover) = (None, None, None, false, None);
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
    fn send_home(&mut self, number: u32, landed: Landed, replace: bool, carried: Option<Taken>) {
        let Some((around, port)) = self.holder_of(number) else { return };
        let room = self.frames.get(&number).and_then(|f| f.parent).and_then(|p| self.frames.get(&p)).map(|p| p.room);
        let Some(document) = around.add(room, landed.judge.clone()) else { return self.fail(number, "too many documents") };
        let (got, body) = landed.into_got(document);
        let holder = self.frames.get(&number).and_then(|f| f.holder);
        self.leave(number, self.parent(number));
        self.quit(number);
        self.frames.remove(&number);
        self.moved = true;
        self.homes.retain(|home| home.way.is_going());
        if self.homes.len() >= MAX_HOMES {
            // The oldest has had its time.
            self.homes.remove(0);
        }
        let way = Arc::new(coming::Way::default());
        // A page that is gone hears nothing of it.
        if let Ok(coming) = self.stream(Some(Word::Home(Box::new(got), replace)), body, port, number, way.clone(), carried) {
            self.homes.push(Home { holder, number, way, _coming: coming });
        }
    }

    /// Hands a document to the process that shows it, as it comes from the server.
    fn stream(&self, first: Option<Word>, body: PageBody, port: Port, about: u32, way: Arc<coming::Way>, carried: Option<Taken>) -> Result<coming::Coming, String> {
        let about = u64::from(about);
        // Nobody closes a frame that has come home, so that has to hear of the end.
        let always = first.is_some();
        coming::Coming::start(first.map(|word| (about, Down::Far(word))), body, port, way, self.mailbox.clone(), always, move |part| {
            // Until all of it is sent.
            let _ = &carried;
            let word = match part {
                coming::Part::Bytes(bytes) => Word::Bytes(bytes),
                coming::Part::End(why) => Word::All(why),
            };
            (about, Down::Far(word))
        })
    }

    /// Starts a process, and returns its number. `None` if there are too many.
    fn start(&mut self, judge: Judge) -> Result<Option<u32>, String> {
        let slot = if self.sites.len() < MAX_SITES { Slot::take() } else { None };
        let Some(slot) = slot else { return Ok(None) };
        self.last = self.last.saturating_add(1);
        let number = self.last;
        let documents = Arc::new(Documents::new(judge));
        let dock = self.dock.clone();
        documents.give_away(move |away| dock.land(Some(number), away));
        let (program, instance, mailbox, dialogs) = (self.program.clone(), self.instance, self.mailbox.clone(), self.dialogs.clone());
        let (theirs, common, to) = (documents.clone(), self.common.clone(), self.started.0.clone());
        let bell = mailbox.clone();
        launch((number, slot), to, bell, move || {
            let begun = start_program(&program, instance, || !mailbox.lock().quit)?;
            Process::start(begun, &mailbox, &dialogs, theirs, common)
        })
        .map_err(told)?;
        self.sites.push(Site { number, documents, port: None, told: Vec::new(), process: None, _slot: None });
        Ok(Some(number))
    }

    fn find(&self, site: u32, room: u32) -> Option<u32> {
        self.frames.iter().find(|(_, f)| f.open && (f.site, f.room) == (Some(site), room)).map(|(n, _)| *n)
    }

    /// A frame has nothing to do with the user any more. The keyboard is up to
    /// [`leave`](Self::leave).
    fn quit(&mut self, number: u32) {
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
        if !self.frames.contains_key(&number) {
            return self.quit(number);
        }
        eprintln!("leanium-window: a frame shows nothing: {why}");
        if let Some(frame) = self.frames.get_mut(&number) {
            (frame.failed, frame.waits) = (true, false);
        }
        self.empty(number);
    }

    /// Takes a frame out of its process.
    fn empty(&mut self, number: u32) {
        self.quit(number);
        // Nobody gets what is still typed into it.
        self.leave(number, Some(number));
        self.close(number);
        if let Some(frame) = self.frames.get_mut(&number) {
            frame.rest();
            (frame.open, frame.site, frame.wrote) = (false, None, false);
            (frame.landed, frame.carried, frame.picture, frame.coming) = (None, None, None, None);
            frame.stream = None;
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
        let Landed { judge, whole, body, sandbox, referrer, posted } = landed;
        let hides = judge.hides();
        let document = site.documents.add(Some(room), judge).ok_or("too many documents")?;
        site.documents.embed(room, frame.around.clone(), posted);
        (frame.room, frame.document, frame.open) = (room, document, true);
        let carried = frame.carried.take();
        let opened = Opened {
            document,
            url: whole.url,
            kind: whole.kind,
            charset: whole.charset,
            headers: whole.headers,
            sandbox,
            lent: frame.around.lent(),
            referrer,
            me,
            depth: u8::try_from(frame.depth).unwrap_or(u8::MAX),
            safe: frame.around.is_safe(),
            around: Vec::new(),
            window,
            dark: frame.dark.unwrap_or(self.dark),
            less_motion: frame.motion.unwrap_or(self.less_motion),
            images: self.images,
            hides,
        };
        let first = [Word::Open(Box::new(opened)), Word::EmbedderDark(frame.embedder_dark), Word::Shown(frame.shown), Word::Visible(frame.visible), Word::Covered(frame.covered), Word::Detail(frame.detail, frame.transformed)];
        for word in first {
            self.say_to(number, word);
        }
        self.seek_in(number);
        let stream = self.stream(None, body, port, room, Arc::default(), carried)?;
        if let Some(frame) = self.frames.get_mut(&number) {
            frame.stream = Some(stream);
        }
        Ok(())
    }

    /// Does what there is to do, and hears the processes of the frames.
    fn step(&mut self) {
        self.follow_screen();
        self.follow_asks();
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
        if std::mem::take(&mut self.closer) {
            self.look_closer();
        }
        self.take_turns();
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
        let (used, unused) = std::mem::take(&mut self.sites).into_iter().partition(|s| self.frames.values().any(|f| f.site == Some(s.number)));
        self.sites = used;
        let unused: Vec<Site> = unused;
        for (process, slot) in unused.into_iter().filter_map(|s| Some((s.process?, s._slot))) {
            bye::see_off_later(process, slot);
        }
        if std::mem::take(&mut self.moved) {
            self.tell_around();
        }
        self.step_print();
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
            Word::Sheet(None) | Word::Picture(..) | Word::Pixels(_) if about == 0 => self.sheet(word),
            Word::Kept(turn, stays) => self.kept(None, turn, stays),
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
        if matches!(word, Word::Close) {
            // Also of one that has come home: nobody wants its document any more.
            self.homes.retain(|home| (home.holder, home.number) != (holder, number));
        }
        if self.frames.get(&number).is_none_or(|f| f.holder != holder) {
            return;
        }
        match word {
            Word::Act(turn, act) => return self.input(number, turn, act),
            Word::Letter(letter) => {
                let parent = self.frames.get(&number).and_then(|f| f.parent);
                // Only that of the page is around no frame.
                if parent.is_some() == holder.is_some() {
                    self.write(parent, *letter);
                }
            }
            Word::Screen(said) => self.screen_around(number, said),
            Word::Close => {
                self.leave(number, self.parent(number));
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
        let word = match word {
            Word::Focus(turn, back) => match self.enter(number, turn) {
                Some(turn) => Word::Focus(turn, back),
                None => return,
            },
            Word::Take(turn) => match self.take(number, turn) {
                Some(turn) => Word::Take(turn),
                None => return,
            },
            other => other,
        };
        let Some(frame) = self.frames.get_mut(&number) else { return };
        match &word {
            Word::Size(window) => {
                // How large its pictures are depends on that, too.
                self.closer |= frame.size != Some(*window);
                frame.size = Some(*window);
            }
            Word::Shown(on) => {
                frame.shown = *on;
                frame.forget();
            }
            Word::Visible(on) => {
                frame.visible = *on;
                if *on {
                    frame.state.frozen = false;
                }
                frame.forget();
            }
            Word::Covered(on) => frame.covered = *on,
            Word::Dark(on) => frame.dark = Some(*on),
            Word::EmbedderDark(on) => frame.embedder_dark = *on,
            Word::Motion(on) => frame.motion = Some(*on),
            Word::Freeze => {}
            Word::Focus(..) | Word::Take(_) => {}
            Word::Blur => self.blur(number),
            // Nobody says these here.
            _ => return,
        }
        self.say_to(number, word);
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
                        (frame.document, frame.touched) = (state.document, None);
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
            Word::Out(turn, back) => self.go_out(number, turn, back),
            Word::Kept(turn, stays) => self.kept(Some(number), turn, stays),
            Word::Unused(turn) => {
                if let Some(at) = frame.wheels.iter().position(|w| w.0 == turn) {
                    if let Some((_, delta, notched)) = frame.wheels.remove(at) {
                        self.say_up(number, Word::Wheel(turn, delta, notched));
                    }
                }
            }
            Word::Act(_, act) => {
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
            Word::Printed(job, width, height) => self.printed(number, job, (width, height))?,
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
                let Some(bytes) = self.print_pixels(number, bytes)? else { return Ok(()) };
                let Some(frame) = self.frames.get_mut(&number) else { return Ok(()) };
                let (width, height, mut all) = frame.coming.take().ok_or("pixels of no picture")?;
                let length = width as usize * height as usize * 4;
                if bytes.is_empty() || all.len() + bytes.len() > length {
                    return Err("more pixels than it said".into());
                }
                if all.is_empty() {
                    // As it grows, it would have up to twice as much. What is not written takes none.
                    all.reserve_exact(length);
                }
                all.extend(bytes);
                if all.len() < length {
                    frame.coming = Some((width, height, all));
                } else {
                    // Its process has it, and says it again once it is needed.
                    if frame.is_seen() {
                        self.serial += 1;
                        (frame.picture, frame.serial) = (Some(Picture::new((width, height), all)), self.serial);
                        self.changed.insert(number);
                    }
                    self.say_to(number, Word::Taken);
                }
            }
            Word::Letter(letter) => self.write(Some(number), *letter),
            Word::Screen(said) => self.screen(Some(number), said, &mut None),
            _ => return Err("what only others say of a frame".into()),
        }
        Ok(())
    }

    /// What of this the browser is to do.
    fn weigh(&mut self, number: u32, documents: &Documents, tell: Tell) -> Option<Update> {
        match tell {
            // Only with the button down that went down in it.
            Tell::Drag(start) => return self.drag_begins(Some(number)).then(|| Update::Drag(Box::new(start))),
            Tell::Permission { number: asked, what, title, body } => return self.wish(number, documents, asked, hand::asked(what, title, body)),
            Tell::ExtensionIn { frame, parent, document, gone, text } => return self.world_said(number, documents, FrameSaid { frame, parent, document, gone, url: String::new(), text }),
            Tell::DragTold { effect, dropped } => return self.drag_told(Some(number), dropped).then_some(Update::DragTold { effect, dropped }),
            _ => {}
        }
        let frame = self.frames.get_mut(&number)?;
        Some(match tell {
            Tell::Hover { cursor, link } => {
                let hover = Update::Hover { cursor: hand::cursor(cursor), link };
                frame.hover = Some(hover.clone());
                (self.hovered == Some(number)).then_some(hover)?
            }
            Tell::Clipboard(text) => std::mem::take(&mut frame.copies).then_some(Update::Clipboard(text))?,
            Tell::Copied { text, html } => std::mem::take(&mut frame.copies).then(|| Update::Copied(Box::new((text, html))))?,
            Tell::Navigate { url, post, form, new_tab, replace, by, no_referrer, .. } => {
                let judge = documents.get_in(frame.room, by)?;
                let pressed = frame.is_pressed();
                let may = if new_tab { pressed && judge.may_open_tabs() } else { judge.may_leave_page(pressed) };
                let mut to = Some(()).filter(|()| may).and_then(|()| documents.navigation(by, &url, post, form, new_tab))?;
                hand::restrict_referrer(&mut to, new_tab && no_referrer);
                to.touched = frame.pressed.take().filter(|_| pressed);
                Update::Navigate { to, new_tab, replace }
            }
            Tell::Menu {
                link,
                image,
                video: _,
                selected,
                field,
                by,
            } => {
                frame.menu.take().filter(|at| at.elapsed() < ACTIVATION)?;
                // A text belongs to no document that is named.
                if link.is_some() || image.is_some() {
                    documents.get_in(frame.room, by)?;
                }
                Update::Menu(Box::new(menu::judged(
                    documents, by, link, image, None, selected, field,
                )))
            }
            Tell::Outside { url, by } => {
                let judge = documents.get_in(frame.room, by).filter(|j| j.may_open_tabs())?;
                frame.pressed.take().filter(|at| at.elapsed() < ACTIVATION)?;
                Update::Outside { to: Box::new(Navigation::to(url)), origin: judge.origin() }
            }
            // Of a page, not of a frame.
            _ => return None,
        })
    }

    // ----- for the page -----

    /// Whether nothing is about to change.
    pub(super) fn is_quiet(&self) -> bool {
        // One that nobody has claimed the page is still busy with, or never was.
        self.job.is_none() && self.file.is_none() && !self.holds_drop() && self.dock.landings().is_empty() && self.frames.values().all(|f| f.me.is_none() || !f.state.busy)
    }

    /// What is below a part of the page, in the pixels of that. `part` is where it
    /// is: left, top, width and height.
    /// `fixed`: the part is one of the window, and only frames that do not scroll count;
    /// else one of the page, with the others.
    pub(super) fn under(&self, part: [i64; 4], scale: f32, fixed: bool) -> Vec<(Below, Under<'_>)> {
        let all = self.shown_below(part, scale, fixed).into_iter();
        all.map(|(what, frame)| {
            // What is not there yet is seen through, what will not come is grey.
            let picture = frame.picture.as_ref().map(|p| (p.size().0, p.size().1, p.pixels()));
            let under = what.under(picture.or((!frame.failed).then_some((0, 0, &[][..]))));
            (what, under)
        })
        .collect()
    }

    /// The same without touching their pictures.
    fn shown_below(&self, part: [i64; 4], scale: f32, fixed: bool) -> Vec<(Below, &Frame)> {
        self.below(part, scale, |number, frame| {
            if self.is_fixed(number) != fixed {
                return None;
            }
            let shows = if frame.picture.is_some() { Shows::Picture(frame.serial) } else { Shows::Nothing(frame.failed) };
            Some((shows, self.whole_at(number, (0.0, 0.0))?, frame.size.unwrap_or(Window { width: 0.0, height: 0.0, scale: 1.0 }), frame))
        })
    }

    /// See [`Picture::rest`].
    pub(super) fn rest_pictures(&mut self, now: Instant) -> Option<Instant> {
        self.frames.values_mut().filter_map(|f| f.picture.as_mut()?.rest(now)).min()
    }

    /// Has all processes of frames give back what they can make again.
    pub(super) fn relieve(&self, critical: bool) {
        for frame in self.frames.values() {
            self.say(frame, Word::Relieve(critical));
        }
    }

    /// The same for frames of which `of` says where they are, how large by themselves, and
    /// what they show.
    fn below<'a, P>(&'a self, part: [i64; 4], scale: f32, of: impl Fn(u32, &'a Frame) -> Option<(Shows, nest::Whole, Window, P)>) -> Vec<(Below, P)> {
        let [left, top, width, height] = part;
        let px = |v: f32| (v * scale).round() as i64;
        let rect = |[x, y, w, h]: [f32; 4]| [px(x).saturating_sub(left), px(y).saturating_sub(top), px(w), px(h)];
        let seen = |at: i64, size: i64, room: i64| at < room && at.saturating_add(size) > 0;
        // One that is in another lies below that, which has a hole there.
        let mut all: Vec<_> = self.frames.iter().filter_map(|(n, f)| Some((f.depth, of(*n, f)?))).collect();
        all.sort_by_key(|(depth, _)| *depth);
        all.into_iter().filter_map(|(_, (shows, whole, size, picture))| {
            let (area, clip) = (rect(whole.area), rect(whole.clip));
            if !seen(clip[0], clip[2], width) || !seen(clip[1], clip[3], height) {
                return None;
            }
            // Its picture is as large as the frame knows it is.
            let size = [size.width * scale, size.height * scale];
            let lead = Lead::of(whole.turn, [whole.area[0] * scale - left as f32, whole.area[1] * scale - top as f32], size);
            Some((Below { shows, area, clip, lead }, picture))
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
        // Not what the page says of that.
        (self.far.tall, self.far.in_view) = (self.viewport.height, self.rest.is_seen());
        self.far.step();
        self.far.follow_found((self.viewport.width, self.viewport.height));
        // If it cannot be sent, the page is about to end anyway.
        if self.drag_on(self.passed).unwrap_or(false) {
            self.idle = false;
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
        if let Some((job, name, file)) = self.far.file.take() {
            self.process.desk.printed(job, name, file);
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
        if changed.is_empty() {
            return false;
        }
        let mut any = changed.iter().any(|n| self.far.is_fixed(*n)) && self.compose_pads();
        let g = self.scene.geometry();
        let areas: Vec<[f32; 4]> = changed.iter().filter(|n| !self.far.is_fixed(**n)).filter_map(|n| Some(self.far.whole(*n)?.clip)).collect();
        let (scene, view) = (self.scene.clone(), view_rows(self.viewport, self.scroll.1));
        let rows: Vec<(u32, bool)> = self.rows.0.iter().filter(|(_, p)| p.holes).map(|(row, p)| (*row, p.raw.is_some())).collect();
        // The others are asked for anyway.
        for (row, is_here) in rows.into_iter().filter(|r| scene.is_current(r.0)) {
            let (top, bottom) = ((row * TILE) as f32 / g.scale, (row.saturating_add(1).saturating_mul(TILE)) as f32 / g.scale);
            if !areas.iter().any(|a| a[1] < bottom && a[1] + a[3] > top) {
                continue;
            }
            if self.is_below(&scene, row) {
                continue;
            }
            let bytes = g.content.0 as usize * TILE as usize * 4;
            if is_here && scene.make_room(row, bytes, ROOM, &view) {
                any |= self.compose(&scene, row).is_ok();
            } else {
                scene.forget(row);
                any = true;
            }
        }
        any
    }

    /// Whether what is below a row is what was put there last.
    pub(super) fn is_below(&self, scene: &Scene, row: u32) -> bool {
        let Some((last, ground)) = self.rows.0.get(&row).and_then(|p| p.below.as_ref()) else { return false };
        let g = scene.geometry();
        let height = g.content.1.saturating_sub(row.saturating_mul(TILE)).min(TILE);
        let now = self.far.shown_below([0, i64::from(row) * i64::from(TILE), g.content.0.into(), height.into()], g.scale, false);
        *ground == self.far.ground && now.iter().map(|(what, _)| what).eq(last)
    }

    /// Makes a row of what the page has painted and the far frames below that.
    pub(super) fn compose(&mut self, scene: &Scene, row: u32) -> Result<(), String> {
        let Some(painted) = self.rows.0.get(&row) else { return Ok(()) };
        let Some(mut rgba) = painted.raw.as_ref().map(packed::Packed::open) else { return Ok(()) };
        let length = if painted.layered { rgba.len() / 2 } else { rgba.len() };
        let (front, behind) = rgba.split_at_mut(length);
        let g = scene.geometry();
        let width = g.content.0;
        let height = length as i64 / (i64::from(width) * 4).max(1);
        let mut below = Vec::new();
        for (what, under) in self.far.under([0, i64::from(row) * i64::from(TILE), width.into(), height], g.scale, false) {
            under.lay(front, width);
            below.push(what);
        }
        if behind.is_empty() {
            ground(front, self.far.ground);
        } else {
            for (to, back) in front.chunks_exact_mut(4).zip(behind.chunks_exact(4)) {
                if to[3] < 255 {
                    ground(to, [back[0], back[1], back[2]]);
                }
            }
        }
        if length < rgba.len() {
            rgba.truncate(length);
            rgba.shrink_to_fit();
        }
        let looks = scene::looks(&rgba, width);
        self.put(scene, row, rgba, looks)?;
        // Only now: one that could not be put in is made again.
        if let Some(painted) = self.rows.0.get_mut(&row) {
            painted.below = Some((below, self.far.ground));
        }
        Ok(())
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
        let (old, new) = (Some(Picture::new((10, 10), vec![0; 400])), Some((10, 10, Vec::new())));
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

    #[test]
    fn a_page_hears_once_that_a_frame_has_loaded() {
        let told = |loads, busy| {
            let state = told_of(State { loads, busy, settled: !busy, ..State::default() }, 1, true);
            (state.loads, state.busy, state.settled)
        };
        // There was no process for it, or it had to go. It comes after all, which is not for the
        // page to know; but where it goes then is.
        assert_eq!((told(0, true), told(1, false)), ((1, false, true), (1, false, true)));
        assert_eq!((told(1, true), told(2, false)), ((1, true, false), (2, false, true)));
        // As ever for the first document.
        let first = told_of(State { loads: 1, busy: true, ..State::default() }, 0, false);
        assert_eq!((first.loads, first.busy), (1, true));
    }
}
