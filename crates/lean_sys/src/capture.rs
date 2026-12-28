//! Cameras, microphones and what is shared of the screen, and whose they are. As with [`sound`](crate::sound), what is on belongs to
//! the job of the thread that has turned it on (see [`current_job`]), and so to a page: the browser
//! knows which page sees or hears the user by what runs here, not by what the page says.
//!
//! Nothing can be turned on for a job before the browser has said so with [`allow`], and [`end`] turns
//! all of a job off. Each device has one thread while it is on, whoever listens to it; there is none, and no
//! framework is loaded, before the first one. The system asks the user for the program as a whole
//! the first time.
//!
//! [`make_up`] puts made-up devices in the place of the real ones, for tests.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::current_job;

#[cfg(target_os = "macos")]
mod camera;
mod line;
mod made_up;
#[cfg(target_os = "macos")]
mod screen;
#[cfg(target_os = "macos")]
mod voice;

pub use line::Line;

/// Samples of a [`Caught::Sound`] in a second.
pub const RATE: u32 = 48_000;
/// Listeners of one job, and of all.
const MAX_OF_JOB: usize = 16;
const MAX_OF_ALL: usize = 64;
/// Pieces that wait for the thread of a device; later ones are lost.
const WAITING: usize = 32;
/// A device that says nothing for so long is gone.
const SILENCE: Duration = Duration::from_secs(8);
/// A screen often stands still: its last picture is given again after so long, for those who came later.
const STILL: Duration = Duration::from_secs(1);

/// What is turned on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Pictures of a camera.
    Camera,
    /// Sound of a microphone.
    Microphone,
    /// What the user chooses of the screen, each time anew: a [`Wish::device`] is only a name for it.
    Screen,
}

/// One that can be turned on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// What it is for.
    pub kind: Kind,
    /// Stays the same as long as it is there, and says which one it is: not for pages.
    pub id: String,
    /// Its name for people.
    pub label: String,
}

/// What is asked of a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wish {
    /// What it is for.
    pub kind: Kind,
    /// By its [`Device::id`]; else the one that the system prefers.
    pub device: Option<String>,
    /// Width and height that pictures shall have, about. Whoever is first decides.
    pub size: (u32, u32),
    /// Sound without the echo of what this program plays, and without noise.
    pub clean: bool,
}

/// A picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    /// In pixels.
    pub width: u32,
    /// In pixels.
    pub height: u32,
    /// Opaque RGBA, rows from the top.
    pub pixels: Vec<u8>,
}

/// What a device gives.
#[derive(Clone, Debug)]
pub enum Caught {
    /// The next picture.
    Picture(Arc<Picture>),
    /// The next samples of one channel, [`RATE`] a second.
    Sound(Arc<[f32]>),
    /// Nothing more comes: it was unplugged, or the user has turned it off.
    Ended,
}

/// Why a device is not on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// The user, or the system, does not allow it.
    Denied,
    /// There is none.
    Missing,
    /// It cannot be turned on now.
    Busy,
}

/// Who listens; called by the thread of the device, so it must not wait.
pub type Ear = Box<dyn Fn(Caught) + Send + Sync>;

/// What is on for a job.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Live {
    /// A camera.
    pub camera: bool,
    /// A microphone.
    pub microphone: bool,
    /// Something of the screen. Allowed for one time.
    pub screen: bool,
}

impl Live {
    /// Whether anything is.
    pub fn any(self) -> bool {
        self.camera || self.microphone || self.screen
    }

    fn add(&mut self, kind: Kind) {
        match kind {
            Kind::Camera => self.camera = true,
            Kind::Microphone => self.microphone = true,
            Kind::Screen => self.screen = true,
        }
    }

    pub fn has(self, kind: Kind) -> bool {
        match kind {
            Kind::Camera => self.camera,
            Kind::Microphone => self.microphone,
            Kind::Screen => self.screen,
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// To the thread of a device.
enum Word {
    Piece(Caught),
    Stop,
}

/// What a device gives its pieces to.
#[derive(Clone)]
struct Tell(SyncSender<Word>, Arc<AtomicBool>);

impl Tell {
    fn tell(&self, piece: Caught) {
        // Whoever is too slow loses some.
        let _ = self.0.try_send(Word::Piece(piece));
    }

    /// Nothing more comes.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn end(&self) {
        // Wake a sleeping receiver. A full queue already guarantees a wakeup.
        self.1.store(true, Ordering::Release);
        self.tell(Caught::Ended);
    }
}

struct Entry {
    number: u64,
    job: u64,
    ear: Arc<Ear>,
}

#[derive(Clone, Copy, PartialEq)]
enum Start {
    Coming,
    /// The system has nothing against it any more, and it is turned on, or on already.
    On,
    Failed(Fault),
}

/// A device that is on, or about to be.
struct Hub {
    number: u64,
    wish: Wish,
    entries: Mutex<Vec<Entry>>,
    start: Mutex<Start>,
    started: Condvar,
    /// It is, or may be, on.
    lit: AtomicBool,
    stop: AtomicBool,
    /// Its thread has nothing more to do. Changed with the state locked.
    over: AtomicBool,
    words: SyncSender<Word>,
}

impl Hub {
    fn deliver(&self, piece: &Caught) {
        // Not under the lock: an ear may end what it listens to.
        let ears: Vec<Arc<Ear>> = lock(&self.entries).iter().map(|e| e.ear.clone()).collect();
        ears.iter().for_each(|ear| ear(piece.clone()));
    }

    fn set(&self, start: Start) {
        *lock(&self.start) = start;
        self.started.notify_all();
    }

    fn wait(&self) -> Result<(), Fault> {
        let mut start = lock(&self.start);
        while *start == Start::Coming {
            start = self.started.wait(start).unwrap_or_else(PoisonError::into_inner);
        }
        match *start {
            Start::Failed(fault) => Err(fault),
            _ => Ok(()),
        }
    }
}

#[derive(Default)]
struct State {
    allowed: BTreeMap<u64, Live>,
    hubs: Vec<Arc<Hub>>,
    /// Those that nobody listens to any more, until they are off, and whose they were.
    stopping: Vec<(Arc<Hub>, u64)>,
}

static STATE: Mutex<State> = Mutex::new(State { allowed: BTreeMap::new(), hubs: Vec::new(), stopping: Vec::new() });
static NUMBER: AtomicU64 = AtomicU64::new(1);
static MADE_UP: AtomicBool = AtomicBool::new(false);

type Wake = Arc<dyn Fn() + Send + Sync>;
static WAKE: Mutex<Option<Wake>> = Mutex::new(None);

fn changed() {
    let wake = lock(&WAKE).clone();
    if let Some(wake) = wake {
        wake();
    }
}

/// Calls this whenever something was turned on or off, on any thread. The last one counts.
pub fn watch(wake: Arc<dyn Fn() + Send + Sync>) {
    *lock(&WAKE) = Some(wake);
}

/// From now on there are made-up devices, and the real ones are not touched. For tests.
pub fn make_up() {
    MADE_UP.store(true, Ordering::Relaxed);
}

/// Whether the devices are made up.
pub fn is_made_up() -> bool {
    MADE_UP.load(Ordering::Relaxed)
}

/// Lets a job turn on what is named here, as well as what it might before.
pub fn allow(job: u64, what: Live) {
    let mut state = lock(&STATE);
    let allowed = state.allowed.entry(job).or_default();
    allowed.camera |= what.camera;
    allowed.microphone |= what.microphone;
    allowed.screen |= what.screen;
}

/// What a job may turn on.
pub fn allowed(job: u64) -> Live {
    lock(&STATE).allowed.get(&job).copied().unwrap_or_default()
}

/// What is on for a job.
pub fn live(job: u64) -> Live {
    let state = lock(&STATE);
    let mut live = Live::default();
    for hub in state.hubs.iter().filter(|h| h.lit.load(Ordering::Acquire)) {
        if lock(&hub.entries).iter().any(|e| e.job == job) {
            live.add(hub.wish.kind);
        }
    }
    state.stopping.iter().filter(|s| s.1 == job && s.0.lit.load(Ordering::Acquire)).for_each(|s| live.add(s.0.wish.kind));
    live
}

/// Turns off all that a job has on, and lets it turn on nothing more. Does not wait.
pub fn end(job: u64) {
    let hubs = {
        let mut state = lock(&STATE);
        state.allowed.remove(&job);
        state.hubs.clone()
    };
    for hub in hubs {
        let gone: Vec<(u64, Arc<Ear>)> = lock(&hub.entries).iter().filter(|e| e.job == job).map(|e| (e.number, e.ear.clone())).collect();
        for (number, ear) in gone {
            leave(&hub, number);
            ear(Caught::Ended);
        }
    }
}

/// The devices there are, the one that the system prefers first of its kind.
pub fn devices() -> Vec<Device> {
    if is_made_up() {
        return made_up::devices();
    }
    #[cfg(target_os = "macos")]
    {
        let mut all = voice::devices();
        all.extend(camera::devices());
        all
    }
    #[cfg(not(target_os = "macos"))]
    Vec::new()
}

/// One listener. The device goes off with the last one.
pub struct Running {
    hub: Arc<Hub>,
    number: u64,
}

impl Drop for Running {
    fn drop(&mut self) {
        leave(&self.hub, self.number);
    }
}

fn leave(hub: &Arc<Hub>, number: u64) {
    let is_last = {
        let mut state = lock(&STATE);
        let mut entries = lock(&hub.entries);
        let Some(at) = entries.iter().position(|e| e.number == number) else { return };
        let gone = entries.remove(at);
        let is_last = entries.is_empty();
        drop(entries);
        if is_last && state.hubs.iter().any(|h| Arc::ptr_eq(h, hub)) {
            state.hubs.retain(|h| !Arc::ptr_eq(h, hub));
            if !hub.over.load(Ordering::Acquire) {
                state.stopping.push((hub.clone(), gone.job));
            }
        }
        is_last
    };
    if is_last {
        hub.stop.store(true, Ordering::Release);
        // If it is full, the thread has something to do, and looks at the flag after that.
        let _ = hub.words.try_send(Word::Stop);
    }
    changed();
}

/// Turns a device on for the job of this thread. Waits until it is, and for the user if the system asks
/// him: not for a thread that has anything else to do.
pub fn open(wish: &Wish, ear: Ear) -> Result<Running, Fault> {
    let job = current_job();
    let entry = Entry { number: NUMBER.fetch_add(1, Ordering::Relaxed), job, ear: Arc::new(ear) };
    let number = entry.number;
    let (hub, words) = {
        let mut state = lock(&STATE);
        // More of what a job sees already needs no other answer.
        let has = wish.kind == Kind::Screen
            && state.hubs.iter().any(|h| (h.wish.kind, &h.wish.device) == (wish.kind, &wish.device) && lock(&h.entries).iter().any(|e| e.job == job));
        if !has {
            let Some(allowed) = state.allowed.get_mut(&job).filter(|a| a.has(wish.kind)) else { return Err(Fault::Denied) };
            allowed.screen &= wish.kind != Kind::Screen;
        }
        let counts: Vec<usize> = state.hubs.iter().map(|h| lock(&h.entries).iter().filter(|e| e.job == job).count()).collect();
        let all: usize = state.hubs.iter().map(|h| lock(&h.entries).len()).sum();
        if counts.iter().sum::<usize>() >= MAX_OF_JOB || all >= MAX_OF_ALL {
            return Err(Fault::Busy);
        }
        let same = |h: &&Arc<Hub>| {
            (h.wish.kind, &h.wish.device) == (wish.kind, &wish.device) && (wish.kind != Kind::Microphone || h.wish.clean == wish.clean)
        };
        match state.hubs.iter().find(same).cloned() {
            Some(hub) => {
                lock(&hub.entries).push(entry);
                (hub, None)
            }
            None => {
                let (to, words) = sync_channel(WAITING);
                let hub = Arc::new(Hub {
                    number,
                    wish: wish.clone(),
                    entries: Mutex::new(vec![entry]),
                    start: Mutex::new(Start::Coming),
                    started: Condvar::new(),
                    lit: AtomicBool::new(false),
                    stop: AtomicBool::new(false),
                    over: AtomicBool::new(false),
                    words: to,
                });
                state.hubs.push(hub.clone());
                (hub, Some(words))
            }
        }
    };
    if let Some(words) = words {
        let own = hub.clone();
        let run = crate::same_job(move || run(&own, &words));
        if std::thread::Builder::new().name("capture".into()).stack_size(512 << 10).spawn(run).is_err() {
            hub.over.store(true, Ordering::Release);
            hub.set(Start::Failed(Fault::Busy));
        }
    }
    // Leaves when this goes, whatever comes.
    let running = Running { hub, number };
    running.hub.wait()?;
    changed();
    Ok(running)
}

/// The thread of a device: it turns it on, hands on what comes, and turns it off.
fn run(hub: &Arc<Hub>, words: &Receiver<Word>) {
    let ended = Arc::new(AtomicBool::new(false));
    let machine = may(hub).and_then(|chosen| {
        // The sign is there before the device is on.
        hub.lit.store(true, Ordering::Release);
        changed();
        if hub.stop.load(Ordering::Acquire) { Err(Fault::Denied) } else { Machine::start(&hub.wish, chosen, Tell(hub.words.clone(), ended.clone())) }
    });
    hub.set(match &machine {
        Ok(_) => Start::On,
        Err(fault) => Start::Failed(*fault),
    });
    if machine.is_ok() {
        line::settle();
        let is_screen = hub.wish.kind == Kind::Screen;
        let mut last: Option<Caught> = None;
        while !hub.stop.load(Ordering::Acquire) {
            let word = words.recv_timeout(if is_screen { STILL } else { SILENCE });
            match if ended.load(Ordering::Acquire) { Ok(Word::Piece(Caught::Ended)) } else { word } {
                Ok(Word::Stop) => break,
                Err(RecvTimeoutError::Timeout) if is_screen => last.iter().for_each(|piece| hub.deliver(piece)),
                Ok(Word::Piece(piece)) if !matches!(piece, Caught::Ended) => {
                    hub.deliver(&piece);
                    last = is_screen.then_some(piece);
                }
                Ok(Word::Piece(_)) | Err(_) => {
                    let gone: Vec<(u64, Arc<Ear>)> = lock(&hub.entries).iter().map(|e| (e.number, e.ear.clone())).collect();
                    for (number, ear) in gone {
                        leave(hub, number);
                        ear(Caught::Ended);
                    }
                    break;
                }
            }
        }
    }
    // Off, and only then the sign goes.
    drop(machine);
    line::settle();
    hub.lit.store(false, Ordering::Release);
    {
        let mut state = lock(&STATE);
        hub.over.store(true, Ordering::Release);
        state.stopping.retain(|s| s.0.number != hub.number);
        // Nobody else shall find one that has failed.
        state.hubs.retain(|h| h.number != hub.number);
    }
    changed();
}

/// What the user has chosen of the screen.
#[cfg(target_os = "macos")]
type Chosen = Option<screen::Filter>;
#[cfg(not(target_os = "macos"))]
type Chosen = ();

/// Whether the system lets this program have such a device. Asks the user the first time, and what of the
/// screen he wants to share each time.
fn may(hub: &Hub) -> Result<Chosen, Fault> {
    if is_made_up() {
        return Ok(Chosen::default());
    }
    #[cfg(target_os = "macos")]
    return match hub.wish.kind {
        Kind::Screen => screen::choose(&hub.stop).map(Some),
        kind => camera::may(kind).map(|()| None),
    };
    #[cfg(not(target_os = "macos"))]
    {
        let _ = hub;
        Err(Fault::Missing)
    }
}

/// What gives the pieces, as long as it lives.
#[allow(dead_code)] // Only dropped.
enum Machine {
    MadeUp(made_up::Device),
    #[cfg(target_os = "macos")]
    Camera(camera::Camera),
    #[cfg(target_os = "macos")]
    Voice(voice::Unit),
    #[cfg(target_os = "macos")]
    Screen(screen::Screen),
}

impl Machine {
    fn start(wish: &Wish, chosen: Chosen, tell: Tell) -> Result<Machine, Fault> {
        if is_made_up() {
            return made_up::Device::start(wish, tell).map(Machine::MadeUp);
        }
        #[cfg(target_os = "macos")]
        return match wish.kind {
            Kind::Camera => camera::Camera::start(wish, tell).map(Machine::Camera),
            Kind::Microphone => voice::Unit::start(wish, tell).map(Machine::Voice),
            Kind::Screen => screen::Screen::start(wish, &chosen.ok_or(Fault::Denied)?, tell).map(Machine::Screen),
        };
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (chosen, tell);
            Err(Fault::Missing)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Job;
    use std::sync::mpsc::channel;

    #[test]
    fn ending_does_not_wait_for_queue_space() {
        let (send, _recv) = sync_channel(1);
        send.try_send(Word::Stop).ok().unwrap();
        let tell = Tell(send, Arc::new(AtomicBool::new(false)));
        tell.end();
        assert!(tell.1.load(Ordering::Acquire));
    }

    fn wish(kind: Kind) -> Wish {
        Wish { kind, device: None, size: (320, 240), clean: true }
    }

    // One test, as all of this is of the process.
    #[test]
    fn a_device_is_on_only_for_whom_it_is_allowed_and_goes_off() {
        make_up();
        const JOB: u64 = 0xfeed_1001;
        let _job = Job::begin(JOB);
        assert_eq!(devices().iter().filter(|d| d.kind == Kind::Camera).count(), 1);
        assert_eq!(open(&wish(Kind::Camera), Box::new(|_| {})).err(), Some(Fault::Denied));
        allow(JOB, Live { camera: true, ..Live::default() });
        assert_eq!(open(&wish(Kind::Microphone), Box::new(|_| {})).err(), Some(Fault::Denied));
        let (tell, told) = channel();
        let camera = open(&wish(Kind::Camera), Box::new(move |c| drop(tell.send(c)))).unwrap();
        assert_eq!(live(JOB), Live { camera: true, ..Live::default() });
        assert!(!live(JOB + 1).any() && !live(0).any());
        let Caught::Picture(picture) = told.recv_timeout(Duration::from_secs(5)).unwrap() else { panic!("no picture") };
        assert_eq!((picture.width, picture.height, picture.pixels.len()), (320, 240, 320 * 240 * 4));
        // Another listener of the same device.
        let second = open(&wish(Kind::Camera), Box::new(|_| {})).unwrap();
        drop(camera);
        assert!(live(JOB).camera);
        let off = || {
            for _ in 0..500 {
                if !live(JOB).any() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            false
        };
        drop(second);
        assert!(off());
        // The user turns it off.
        allow(JOB, Live { microphone: true, ..Live::default() });
        let (tell, told) = channel();
        let sound = open(&wish(Kind::Microphone), Box::new(move |c| drop(tell.send(c)))).unwrap();
        assert!(matches!(told.recv_timeout(Duration::from_secs(5)), Ok(Caught::Sound(s)) if !s.is_empty()));
        end(JOB);
        assert!(told.iter().any(|c| matches!(c, Caught::Ended)));
        assert!(off() && !allowed(JOB).any());
        drop(sound);
        assert!(open(&wish(Kind::Microphone), Box::new(|_| {})).is_err());
        // The screen is for one time, but for more of the same.
        allow(JOB, Live { screen: true, ..Live::default() });
        let named = |name: &str| Wish { device: Some(name.into()), size: (0, 0), ..wish(Kind::Screen) };
        let first = open(&named("1"), Box::new(|_| {})).unwrap();
        assert_eq!(open(&named("2"), Box::new(|_| {})).err(), Some(Fault::Denied));
        let same = open(&named("1"), Box::new(|_| {})).unwrap();
        drop(first);
        assert!(live(JOB).screen);
        drop(same);
        assert!(off());
        assert_eq!(open(&named("1"), Box::new(|_| {})).err(), Some(Fault::Denied));
    }
}
