//! The process at the other end, as this one sees it, and when it ends.

use std::os::fd::AsFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use lean_ipc::control::{greet, FromBrowser, FromHelper, Role, Sent, Welcome, PROTOCOL};
use lean_ipc::helper::Helper;
use lean_ipc::media::{News, Order, BUILD, MAX_DATA};
use lean_ipc::{Port, Receiver, SendError};
use lean_sys::{current_job, Decodes};

/// The program, next to this one.
const PROGRAM: &str = "leanium-decode";
/// Time to load the frameworks and to put up the fence.
const GREETING: Duration = Duration::from_secs(10);
/// What waits in the socket: a few pieces.
pub(crate) const WIDE: usize = 1 << 20;
/// Processes at once, of all media together.
const MAX_PROCESSES: usize = 48;
/// So long nobody has asked it for anything before it ends.
const IDLE: Duration = Duration::from_secs(10);
/// The same when there are too many.
const CROWDED: Duration = Duration::from_secs(1);
/// How often the thread looks that ends them.
const LOOK: Duration = Duration::from_secs(5);
/// Processes for pictures that wait for the next one of the same site, and how
/// many pictures each gets: one that was taken over sees no more than these.
const SPARE: usize = 4;
const PICTURES: u32 = 16;

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One of [`MAX_PROCESSES`].
struct Seat;

static TAKEN: AtomicUsize = AtomicUsize::new(0);

impl Seat {
    fn take() -> Option<Seat> {
        let more = |n| (n < MAX_PROCESSES).then_some(n + 1);
        let took = || TAKEN.fetch_update(Ordering::AcqRel, Ordering::Acquire, more).is_ok();
        if !took() {
            end_after(CROWDED);
            if !took() {
                return None;
            }
        }
        Some(Seat)
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        TAKEN.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The processes that are there, each with the job ([`lean_sys::Job`]) that it
/// works for.
static WORK: Mutex<Vec<(u32, u64)>> = Mutex::new(Vec::new());

/// An entry in [`WORK`].
struct Listed(u32);

impl Listed {
    fn new(process: u32) -> Listed {
        lock(&WORK).push((process, current_job()));
        Listed(process)
    }

    /// It works for the current job from now on.
    fn take_over(&self) {
        let job = current_job();
        lock(&WORK).iter_mut().filter(|w| w.0 == self.0).for_each(|w| w.1 = job);
    }
}

impl Drop for Listed {
    fn drop(&mut self) {
        lock(&WORK).retain(|w| w.0 != self.0);
    }
}

/// Bytes that the processes hold which work for the job of the current thread,
/// that is, for one page. What the services of the system hold for them is not
/// known.
pub fn memory() -> usize {
    let job = current_job();
    let own: Vec<u32> = lock(&WORK).iter().filter(|w| w.1 == job).map(|w| w.0).collect();
    let bytes: u64 = own.into_iter().filter_map(lean_sys::footprint_of).fold(0, u64::saturating_add);
    usize::try_from(bytes).unwrap_or(usize::MAX)
}

/// A process that is ready. Dropping it kills it.
pub(crate) struct Live {
    // Before the process, whose number may be given to another one afterwards.
    listed: Listed,
    helper: Helper,
    port: Port,
    from: Receiver,
    /// The question under way.
    number: u64,
    /// Pictures that it has drawn.
    drawn: u32,
    /// Whose they are. Without one it gets a single picture.
    site: Option<String>,
    // After the process.
    _seat: Seat,
}

fn program() -> Option<PathBuf> {
    let own = std::env::current_exe().ok()?.canonicalize().ok()?;
    let mut dir = own.parent()?;
    // Where cargo puts tests and examples.
    if dir.ends_with("deps") || dir.ends_with("examples") {
        dir = dir.parent()?;
    }
    Some(dir.join(PROGRAM))
}

/// The argument that tells the process what it is for.
pub(crate) fn name(what: Decodes) -> &'static str {
    match what {
        Decodes::Pictures => "pictures",
        Decodes::Films => "film",
        Decodes::Sound => "sound",
    }
}

impl Live {
    /// Starts one and waits until its fence is up. There is no other way to get
    /// anything decoded.
    pub fn start(what: Decodes) -> Option<Live> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        let seat = Seat::take()?;
        match Live::begin(what, seat) {
            Ok(live) => Some(live),
            Err(why) => {
                // Something is wrong with the installation or the system, not
                // with the page. Once is enough.
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Ordering::Relaxed) {
                    eprintln!("leanium: {PROGRAM} does not work, so there is no AVIF, sound or film: {why}");
                }
                None
            }
        }
    }

    fn begin(what: Decodes, seat: Seat) -> Result<Live, String> {
        static NUMBER: AtomicU32 = AtomicU32::new(1);
        let program = program().ok_or("its place is not known")?;
        let (helper, socket) = Helper::start(&program, &[name(what)], None).map_err(|e| e.to_string())?;
        lean_sys::widen_socket(socket.as_fd(), WIDE);
        let (port, mut from) = lean_ipc::connect(socket, GREETING).map_err(|e| e.to_string())?;
        let instance = NUMBER.fetch_add(1, Ordering::Relaxed);
        let welcome = Welcome { protocol: PROTOCOL, build: BUILD, role: Role::Media, instance };
        greet(&port, &mut from, &welcome, GREETING).map_err(|e| e.to_string())?;
        Ok(Live { listed: Listed::new(helper.id()), helper, port, from, number: 0, drawn: 0, site: None, _seat: seat })
    }

    /// For the pictures of a site.
    pub fn of_site(self, site: Option<&str>) -> Live {
        Live { site: site.map(str::to_owned), ..self }
    }

    pub fn id(&self) -> u32 {
        self.helper.id()
    }

    /// The number of the next question.
    pub fn ask(&mut self) -> u64 {
        self.number += 1;
        self.number
    }

    /// Sends, and waits for room until `end`. After `None` this must go.
    pub fn send(&self, end: Instant, order: Order) -> Option<()> {
        let message: FromBrowser<Order> = Sent::Own(order);
        loop {
            match self.port.send(self.number, &message) {
                Ok(()) => return Some(()),
                Err(SendError::Full) => {
                    let left = end.saturating_duration_since(Instant::now());
                    if left.is_zero() || !self.port.flush(left) {
                        return None;
                    }
                }
                Err(_) => return None,
            }
        }
    }

    /// Sends bytes whose number was told before.
    pub fn data(&self, end: Instant, bytes: &[u8]) -> Option<()> {
        bytes.chunks(MAX_DATA).try_for_each(|piece| self.send(end, Order::Data(piece.to_vec())))
    }

    /// The next message about the question. After `None` this must go: it is too
    /// late, the process has ended, or it has said something wrong.
    pub fn next(&mut self, end: Instant) -> Option<News> {
        let message = self.from.next_until::<FromHelper<News>>(Some(end)).ok()??;
        match message.message {
            Sent::Own(news) if message.about == self.number => Some(news),
            _ => None,
        }
    }

    /// Fills `into` with the pieces that come. `Some(false)` if there is nothing
    /// instead.
    pub fn pieces(&mut self, end: Instant, into: &mut [u8]) -> Option<bool> {
        let mut rest = into;
        let mut begun = false;
        while !rest.is_empty() {
            match self.next(end)? {
                News::Piece(bytes) => {
                    let (now, later) = std::mem::take(&mut rest).split_at_mut_checked(bytes.len())?;
                    now.copy_from_slice(&bytes);
                    rest = later;
                    begun = true;
                }
                News::Nothing if !begun => return Some(false),
                _ => return None,
            }
        }
        Some(true)
    }
}

/// Where the process of a sound is, if it has one.
pub(crate) struct Slot {
    pub live: Option<Live>,
    pub used: Option<Instant>,
}

/// What may end when it is idle.
struct Idle {
    sounds: Vec<Weak<Mutex<Slot>>>,
    pictures: Vec<(Live, Instant)>,
    /// The thread that looks after them is there.
    minded: bool,
}

static ALL: Mutex<Idle> = Mutex::new(Idle { sounds: Vec::new(), pictures: Vec::new(), minded: false });

impl Idle {
    /// Takes out what nobody has used for so long. Who is at work holds the lock
    /// of its slot, and is left alone.
    fn take(&mut self, after: Duration) -> Vec<Live> {
        let mut out = Vec::new();
        self.sounds.retain(|sound| {
            let Some(sound) = sound.upgrade() else { return false };
            let Ok(mut slot) = sound.try_lock() else { return true };
            if slot.used.is_none_or(|used| used.elapsed() >= after) {
                out.extend(slot.live.take());
            }
            slot.live.is_some()
        });
        for (live, used) in std::mem::take(&mut self.pictures) {
            if used.elapsed() >= after {
                out.push(live);
            } else {
                self.pictures.push((live, used));
            }
        }
        out
    }

    /// Has a thread look after them. It is only there while there is something.
    fn mind(&mut self) {
        if self.minded {
            return;
        }
        let thread = std::thread::Builder::new().name("decoders".into()).stack_size(64 << 10);
        let spawned = thread.spawn(|| loop {
            std::thread::sleep(LOOK);
            let mut all = lock(&ALL);
            let gone = all.take(IDLE);
            all.minded = !(all.sounds.is_empty() && all.pictures.is_empty());
            let done = !all.minded;
            drop(all);
            // Waits for the ends of the processes.
            drop(gone);
            if done {
                return;
            }
        });
        // Else they stay until their medium goes.
        self.minded = spawned.is_ok();
    }
}

fn end_after(time: Duration) {
    let gone = lock(&ALL).take(time);
    drop(gone);
}

/// Ends all processes that are not at work now, except those of films. A sound
/// goes on in a new one when it is read again.
pub fn end_idle() {
    end_after(Duration::ZERO);
}

/// The process in this slot may end when nobody uses it.
pub(crate) fn mind(slot: &Arc<Mutex<Slot>>) {
    let mut all = lock(&ALL);
    let new = Arc::downgrade(slot);
    if !all.sounds.iter().any(|other| other.ptr_eq(&new)) {
        all.sounds.push(new);
    }
    all.mind();
}

/// A process that waits for a picture of this site, if there is one.
pub(crate) fn spare(site: &str) -> Option<Live> {
    let live = {
        let mut all = lock(&ALL);
        let at = all.pictures.iter().position(|(live, _)| live.site.as_deref() == Some(site))?;
        all.pictures.remove(at).0
    };
    live.listed.take_over();
    Some(live)
}

/// Keeps it for the next picture of its site. Only for one that has done what it
/// should.
pub(crate) fn keep(mut live: Live) {
    live.drawn += 1;
    if live.drawn >= PICTURES || live.site.is_none() {
        return;
    }
    let mut all = lock(&ALL);
    // The one that has waited longest makes room: its page may be gone.
    let old = (all.pictures.len() >= SPARE).then(|| all.pictures.remove(0));
    all.pictures.push((live, Instant::now()));
    all.mind();
    drop(all);
    // Waits for the end of the process.
    drop(old);
}
