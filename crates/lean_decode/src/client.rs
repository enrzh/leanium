//! The process at the other end, as this one sees it, and when it ends.

use std::os::fd::AsFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use lean_ipc::control::{greet, Role, Welcome, PROTOCOL};
use lean_ipc::helper::Helper;
use lean_ipc::media::{News, Order, BUILD, MAX_DATA};
use lean_ipc::Port;
use lean_sys::Decodes;

use crate::far::{is_connected, End, Far};
use crate::relay;
use crate::seats::{Listed, Seat};

/// The program, next to this one.
const PROGRAM: &str = "leanium-decode";
/// Time to load the frameworks and to put up the fence.
const GREETING: Duration = Duration::from_secs(10);
/// What waits in the socket: a few pieces.
pub(crate) const WIDE: usize = 1 << 20;
/// So long nobody has asked it for anything before it ends.
const IDLE: Duration = Duration::from_secs(10);
/// The same for a sound when there are too many.
const UNUSED: Duration = Duration::from_secs(1);
/// So long a film or a sound waits for a process of the page to end.
pub(crate) const CROWDED: Duration = Duration::from_secs(3);
/// How often the thread looks that ends them.
const LOOK: Duration = Duration::from_secs(5);
/// Processes for pictures that wait for the next one of the same site, and how
/// many pictures each gets: one that was taken over sees no more than these.
const SPARE: usize = 4;
const PICTURES: u32 = 16;

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Why something is not decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denied {
    /// It is of a kind that is not decoded, or damaged.
    Unfit,
    /// The page has as many processes as it may have, or there are too many.
    Busy,
    /// The process has crashed, was killed for what it did, or did not start. That
    /// says nothing about what it was to decode.
    Lost,
}

/// A process that is ready. Dropping it kills it.
pub(crate) struct Live {
    // Before the process, whose number may be given to another one afterwards.
    _listed: Listed,
    end: End,
    /// The question under way.
    number: u64,
    /// Pictures that it has drawn.
    drawn: u32,
    /// Whose they are. Without one it gets a single picture.
    site: Option<String>,
    // After the process.
    seat: Seat,
}

fn program() -> Option<PathBuf> {
    let own = std::env::current_exe().ok()?.canonicalize().ok()?;
    let mut dir = own.parent()?;
    // Where cargo puts tests and examples: in `deps`, in `examples`, or since
    // its new layout in `build/PACKAGE/HASH/out`.
    if dir.ends_with("deps") || dir.ends_with("examples") {
        dir = dir.parent()?;
    } else if let Some(build) = dir.ancestors().nth(3).filter(|build| dir.ends_with("out") && build.ends_with("build")) {
        dir = build.parent()?;
    } else if dir.ends_with("Contents/MacOS") {
        // In an app it has a folder of its own. In that of the browser the system takes it for
        // the app itself, and PDFKit registers that with a service which the fence keeps away.
        return Some(dir.with_file_name("Helpers").join(PROGRAM));
    }
    Some(dir.join(PROGRAM))
}

/// The argument that tells the process what it is for.
pub(crate) fn name(what: Decodes) -> &'static str {
    match what {
        Decodes::Pictures => "pictures",
        Decodes::Films => "film",
        Decodes::Sound => "sound",
        Decodes::Papers => "papers",
    }
}

impl Live {
    /// Starts one and waits until its fence is up. There is no other way to get
    /// anything decoded. If the page has too many, it waits up to `patience` for
    /// one of them to end. In the process of a page the browser starts it, and
    /// waits as well; the seat here keeps the page from asking for more than it
    /// gets.
    pub fn start(what: Decodes, patience: Duration) -> Result<Live, Denied> {
        if !cfg!(target_os = "macos") {
            return Err(Denied::Unfit);
        }
        let seat = Seat::take(what, patience).ok_or(Denied::Busy)?;
        if is_connected() {
            return Far::start(what).map(|far| Live::with(End::Far(far), seat));
        }
        match Live::begin(what, seat) {
            Ok(live) => Ok(live),
            Err(why) => {
                // Something is wrong with the installation or the system, not
                // with the page. Once is enough.
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Ordering::Relaxed) {
                    eprintln!("leanium: {PROGRAM} does not work, so there is no AVIF, PDF, sound or film: {why}");
                }
                Err(Denied::Lost)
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
        Ok(Live::with(End::Own { helper, port, from }, seat))
    }

    fn with(end: End, seat: Seat) -> Live {
        Live { _listed: seat.list(end.id()), end, number: 0, drawn: 0, site: None, seat }
    }

    /// For the pictures of a site.
    pub fn of_site(self, site: Option<&str>) -> Live {
        Live { site: site.map(str::to_owned), ..self }
    }

    pub fn id(&self) -> u32 {
        self.end.id()
    }

    /// The number of the next question.
    pub fn ask(&mut self) -> u64 {
        self.number += 1;
        self.number
    }

    /// Sends, and waits for room until `end`. After `None` this must go.
    pub fn send(&self, end: Instant, order: Order) -> Option<()> {
        self.end.send(end, self.number, order)
    }

    /// Sends bytes whose number was told before.
    pub fn data(&self, end: Instant, bytes: &[u8]) -> Option<()> {
        bytes.chunks(MAX_DATA).try_for_each(|piece| self.send(end, Order::Data(piece.to_vec())))
    }

    /// The next message about the question. After `None` this must go: it is too
    /// late, the process has ended, or it has said something wrong.
    pub fn next(&mut self, end: Instant) -> Option<News> {
        self.end.next(Some(end)).filter(|(number, _)| *number == self.number).map(|(_, news)| news)
    }

    /// The same about any question and whenever it comes, for who passes it on.
    pub fn hear(&mut self) -> Option<(u64, News)> {
        self.end.next(None)
    }

    /// Whether the browser has ended it for lack of work: nothing is wrong with
    /// what it was asked last.
    pub fn is_dismissed(&self) -> bool {
        matches!(&self.end, End::Far(far) if far.is_dismissed())
    }

    /// Whether the browser has ended it while nobody has asked it for anything.
    fn is_gone(&mut self) -> bool {
        match &mut self.end {
            End::Own { .. } => false,
            End::Far(far) => far.is_gone(),
        }
    }

    /// The way to a process of this one.
    pub fn port(&self) -> Option<Port> {
        match &self.end {
            End::Own { port, .. } => Some(port.clone()),
            End::Far(_) => None,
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

/// Where the process of a sound or a PDF file is, if it has one.
pub(crate) struct Slot {
    pub live: Option<Live>,
    pub used: Option<Instant>,
}

/// What may end when it is idle.
struct Idle {
    /// And PDF files.
    sounds: Vec<Weak<Mutex<Slot>>>,
    pictures: Vec<(Live, Instant)>,
    /// The thread that looks after them is there.
    minded: bool,
}

static ALL: Mutex<Idle> = Mutex::new(Idle { sounds: Vec::new(), pictures: Vec::new(), minded: false });

impl Idle {
    /// Takes out what nobody has used for so long: sounds, pictures, or `None` for
    /// none of these. With `job` only what works for that page. Who is at work
    /// holds the lock of its slot, and is left alone.
    fn take(&mut self, sounds: Option<Duration>, pictures: Option<Duration>, job: Option<u64>) -> Vec<Live> {
        let mut out = Vec::new();
        let wanted = |live: &Live, used: Option<Instant>, after: Option<Duration>| {
            after.is_some_and(|after| used.is_none_or(|used| used.elapsed() >= after)) && job.is_none_or(|job| live.seat.is_of(job))
        };
        self.sounds.retain(|sound| {
            let Some(sound) = sound.upgrade() else { return false };
            let Ok(mut slot) = sound.try_lock() else { return true };
            let used = slot.used;
            if slot.live.as_ref().is_some_and(|live| wanted(live, used, sounds)) {
                out.extend(slot.live.take());
            }
            slot.live.is_some()
        });
        for (live, used) in std::mem::take(&mut self.pictures) {
            if wanted(&live, Some(used), pictures) {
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
            let gone = all.take(Some(IDLE), Some(IDLE), None);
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

/// Ends processes that are idle, so that one of this kind can start: of one page,
/// or of all.
pub(crate) fn make_room(what: Decodes, job: Option<u64>) {
    let gone = match what {
        Decodes::Pictures => lock(&ALL).take(None, Some(Duration::ZERO), job),
        Decodes::Films | Decodes::Sound | Decodes::Papers => lock(&ALL).take(Some(UNUSED), None, job),
    };
    // Waits for their ends, without the lock.
    drop(gone);
    // Those of pages in processes of their own.
    relay::dismiss(what, job, if what == Decodes::Pictures { Duration::ZERO } else { UNUSED });
}

/// Ends all processes that are not at work now, except those of films. A sound or a
/// PDF file goes on in a new one when it is wanted again.
pub fn end_idle() {
    let gone = lock(&ALL).take(Some(Duration::ZERO), Some(Duration::ZERO), None);
    drop(gone);
    relay::dismiss(Decodes::Pictures, None, Duration::ZERO);
    relay::dismiss(Decodes::Sound, None, Duration::ZERO);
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
        all.pictures.retain_mut(|(live, _)| !live.is_gone());
        let at = all.pictures.iter().position(|(live, _)| live.site.as_deref() == Some(site))?;
        all.pictures.remove(at).0
    };
    live.seat.take_over();
    Some(live)
}

/// Keeps it for the next picture of its site. Only for one that has done what it
/// should. In the process of a page, too: the browser ends it when another page
/// needs the seat.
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
