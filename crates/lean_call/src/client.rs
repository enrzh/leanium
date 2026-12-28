//! The end of the browser.

use std::collections::HashMap;
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use lean_ipc::call::{Word, BUILD, MAX_CALLS};
use lean_ipc::control::{greet, FromBrowser, FromHelper, Role, Sent, Welcome, PROTOCOL};
use lean_ipc::helper::Helper;
use lean_ipc::{Port, SendError};

use crate::streams::{Allows, Dial, Streams};
use crate::words::{News, Order};
use crate::{names, sdp};

/// The program, next to this one.
const PROGRAM: &str = "leanium-call";
/// Time to put up the fence.
const GREETING: Duration = Duration::from_secs(10);
/// What waits in the socket.
pub(crate) const WIDE: usize = 1 << 20;
/// Processes for calls at once, of all pages.
const MAX_PROCESSES: usize = 16;
/// Orders that wait for the process to begin, and lookups of names for one connection.
const MAX_EARLY: usize = 4096;
const MAX_LOOKUPS: usize = 256;
/// Names of one connection.
const MAX_NAMES: usize = 8;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Who hears what becomes of a connection; called from other threads.
pub type Ear = Arc<dyn Fn(News) + Send + Sync>;

fn program() -> Option<PathBuf> {
    let own = std::env::current_exe().ok()?.canonicalize().ok()?;
    let mut dir = own.parent()?;
    // Where cargo puts tests and examples, as in `lean_decode::client`.
    if dir.ends_with("deps") || dir.ends_with("examples") {
        dir = dir.parent()?;
    } else if let Some(build) = dir.ancestors().nth(3).filter(|build| dir.ends_with("out") && build.ends_with("build")) {
        dir = build.parent()?;
    } else if dir.ends_with("Contents/MacOS") {
        return Some(dir.with_file_name("Helpers").join(PROGRAM));
    }
    Some(dir.join(PROGRAM))
}

/// Counts processes.
struct Seat;

static SEATS: AtomicUsize = AtomicUsize::new(0);

impl Seat {
    fn take() -> Option<Seat> {
        SEATS.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| (n < MAX_PROCESSES).then_some(n + 1)).ok().map(|_| Seat)
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        SEATS.fetch_sub(1, Ordering::Relaxed);
    }
}

enum Way {
    /// It begins.
    Early(Vec<(u64, Word)>),
    Open(Port),
    Gone,
}

/// The process of a document.
struct Process {
    way: Mutex<Way>,
    ears: Mutex<HashMap<u64, (Ear, Vec<String>, Arc<Streams>)>>,
    last: AtomicU32,
    /// Its number, for whoever counts memory; 0 while there is none.
    id: AtomicU32,
}

impl Process {
    fn start() -> Option<Arc<Process>> {
        let seat = Seat::take()?;
        let process = Arc::new(Process { way: Mutex::new(Way::Early(Vec::new())), ears: Mutex::default(), last: AtomicU32::new(0), id: AtomicU32::new(0) });
        let weak = Arc::downgrade(&process);
        // Starting takes some milliseconds, and script shall not wait for them.
        let run = lean_sys::same_job(move || {
            if let Err(why) = Process::run(&weak) {
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Ordering::Relaxed) {
                    eprintln!("leanium: {PROGRAM} has ended: {why}");
                }
            }
            if let Some(process) = weak.upgrade() {
                process.over();
            }
            drop(seat);
        });
        std::thread::Builder::new().name("calls".into()).stack_size(256 << 10).spawn(run).ok()?;
        Some(process)
    }

    fn run(process: &Weak<Process>) -> Result<(), String> {
        fn told<E: std::fmt::Display>(error: E) -> String {
            error.to_string()
        }
        static NUMBER: AtomicU32 = AtomicU32::new(1);
        let program = program().ok_or("its place is not known")?;
        let (helper, socket) = Helper::start::<&str>(&program, &[], None).map_err(told)?;
        lean_sys::widen_socket(socket.as_fd(), WIDE);
        let (port, mut from) = lean_ipc::connect(socket, GREETING).map_err(told)?;
        let instance = NUMBER.fetch_add(1, Ordering::Relaxed);
        greet(&port, &mut from, &Welcome { protocol: PROTOCOL, build: BUILD, role: Role::Call, instance }, GREETING).map_err(told)?;
        {
            let Some(process) = process.upgrade() else { return Ok(()) };
            process.id.store(helper.id(), Ordering::Relaxed);
            let mut way = lock(&process.way);
            if let Way::Early(words) = std::mem::replace(&mut *way, Way::Open(port)) {
                if let Way::Open(port) = &*way {
                    for (about, word) in words {
                        // If it is gone already, the end below says so.
                        let _ = port.send(about, &(Sent::Own(word) as FromBrowser<Word>));
                    }
                }
            }
        }
        // Until the last connection is gone, which drops the port, or the process says something wrong.
        while let Some(message) = from.next::<FromHelper<Word>>().map_err(told)? {
            let Sent::Own(word) = message.message else { continue };
            let news = News::of(word).ok_or("it has said something wrong")?;
            let Some(process) = process.upgrade() else { return Ok(()) };
            process.hear(message.about, news);
        }
        // Kills it, if it has not ended.
        drop(helper);
        Ok(())
    }

    fn hear(self: &Arc<Self>, about: u64, news: News) {
        let ear = {
            let mut ears = lock(&self.ears);
            // It may speak of one that has just been closed.
            let Some((ear, kept, streams)) = ears.get_mut(&about) else { return };
            match news {
                News::Stream(number, bytes) => {
                    let process = Arc::downgrade(self);
                    let back = || Box::new(move |order| process.upgrade().is_some_and(|p| p.send_patiently(about, order))) as Box<dyn Fn(Order) -> bool + Send>;
                    return streams.send(number, bytes, back);
                }
                News::Name(name, at) => {
                    if kept.len() < MAX_NAMES && names::keep(&name, at.ip()) {
                        kept.push(name);
                    }
                    return;
                }
                News::Lost => return,
                news => (ear.clone(), news),
            }
        };
        (ear.0)(ear.1);
    }

    fn send(&self, about: u64, order: Order) -> bool {
        let word = order.word();
        match &mut *lock(&self.way) {
            Way::Early(words) => {
                let fits = words.len() < MAX_EARLY;
                if fits {
                    words.push((about, word));
                }
                fits
            }
            Way::Open(port) => port.send(about, &(Sent::Own(word) as FromBrowser<Word>)).is_ok(),
            Way::Gone => false,
        }
    }

    /// The same, and waits for room.
    fn send_patiently(&self, about: u64, order: Order) -> bool {
        let port = match &*lock(&self.way) {
            Way::Open(port) => port.clone(),
            _ => return false,
        };
        let word: FromBrowser<Word> = Sent::Own(order.word());
        loop {
            match port.send(about, &word) {
                Err(SendError::Full) if port.flush(GREETING) => {}
                sent => return sent.is_ok(),
            }
        }
    }

    fn over(&self) {
        *lock(&self.way) = Way::Gone;
        let ears = std::mem::take(&mut *lock(&self.ears));
        for (ear, kept, _) in ears.into_values() {
            names::forget(&kept);
            ear(News::Lost);
        }
    }

    fn is_gone(&self) -> bool {
        matches!(*lock(&self.way), Way::Gone)
    }
}

/// The connections of a document. All are over when this is dropped and the last [`Call`], too.
#[derive(Default)]
pub struct Calls {
    process: Mutex<Weak<Process>>,
    dial: OnceLock<Dial>,
    allows: OnceLock<Allows>,
}

struct End {
    process: Arc<Process>,
    about: u64,
}

impl End {
    fn send(&self, order: Order) -> bool {
        self.process.send(self.about, order)
    }
}

impl Drop for End {
    fn drop(&mut self) {
        self.send(Order::Close);
        let ear = lock(&self.process.ears).remove(&self.about);
        if let Some((_, kept, _)) = ear {
            names::forget(&kept);
        }
    }
}

/// One connection. It ends when this is dropped.
pub struct Call {
    end: Arc<End>,
    /// Lookups under way.
    lookups: Arc<AtomicUsize>,
    streams: Arc<Streams>,
}

impl Calls {
    /// Servers that are reached by TCP or TLS are dialled with this, those of connections that are opened from now on. Without it
    /// there are none.
    pub fn dial_with(&self, dial: Dial) {
        let _ = self.dial.set(dial);
    }

    /// Restricts UDP servers and remote ICE candidates to allowed addresses. By default all are allowed.
    pub fn allow_only(&self, allows: Allows) {
        let _ = self.allows.set(allows);
    }

    /// Opens a connection. `None` if there are too many, or no process.
    pub fn open(&self, relayed: bool, shown: bool, ear: Ear) -> Option<Call> {
        let mut slot = lock(&self.process);
        let process = match slot.upgrade().filter(|p| !p.is_gone()) {
            Some(process) => process,
            None => {
                let process = Process::start()?;
                *slot = Arc::downgrade(&process);
                process
            }
        };
        drop(slot);
        let streams = Arc::<Streams>::default();
        if let Some(dial) = self.dial.get() {
            let _ = streams.dial.set(dial.clone());
        }
        if let Some(allows) = self.allows.get() {
            let _ = streams.allows.set(allows.clone());
        }
        let about = u64::from(process.last.fetch_add(1, Ordering::Relaxed)) + 1;
        {
            let mut ears = lock(&process.ears);
            if ears.len() >= MAX_CALLS {
                return None;
            }
            ears.insert(about, (ear, Vec::new(), streams.clone()));
        }
        let end = End { process, about };
        let call = Call { end: Arc::new(end), lookups: Arc::default(), streams };
        call.end.send(Order::Open { relayed, shown }).then_some(call)
    }

    /// The number of its process, if it has one.
    pub fn process(&self) -> Option<u32> {
        lock(&self.process).upgrade().map(|p| p.id.load(Ordering::Relaxed)).filter(|id| *id != 0)
    }
}

impl Call {
    /// Passes an order on. Names of hosts in it are looked up first, on a thread of their own.
    /// `false` if that cannot be: too much waits, or the process is gone.
    pub fn send(&self, order: Order) -> bool {
        match order {
            Order::Named(all) if all.is_empty() => self.end.send(Order::Servers(Vec::new())),
            Order::Named(all) => {
                let streams = self.streams.clone();
                self.later(move |end| {
                    streams.renew();
                    end.send(Order::Servers(names::servers(all, |place| streams.name(place), |ip| streams.may_reach(ip))));
                })
            }
            Order::Candidate(text) => self.candidates(vec![text]),
            Order::Remote { is_offer, text } => {
                let (text, ways) = sdp::without_candidates(&text);
                self.end.send(Order::Remote { is_offer, text }) && self.candidates(ways)
            }
            order => self.end.send(order),
        }
    }

    fn candidates(&self, mut ways: Vec<String>) -> bool {
        let streams = self.streams.clone();
        // Most have an address, and nothing to look up.
        ways.retain(|way| {
            let is_name = way.split_ascii_whitespace().nth(4).is_some_and(|w| w.parse::<std::net::IpAddr>().is_err());
            if !is_name {
                if let Some(way) = names::candidate(way, |ip| streams.may_reach(ip)) {
                    self.end.send(Order::Candidate(way));
                }
            }
            is_name
        });
        ways.is_empty()
            || self.later(move |end| {
                for way in ways {
                    if let Some(way) = names::candidate(&way, |ip| streams.may_reach(ip)) {
                        end.send(Order::Candidate(way));
                    }
                }
            })
    }

    fn later(&self, work: impl FnOnce(&End) + Send + 'static) -> bool {
        if self.lookups.fetch_add(1, Ordering::AcqRel) >= MAX_LOOKUPS {
            self.lookups.fetch_sub(1, Ordering::AcqRel);
            // It is as if nobody knew the name.
            return true;
        }
        // The connection may end meanwhile.
        let (end, lookups) = (Arc::downgrade(&self.end), self.lookups.clone());
        let run = lean_sys::same_job(move || {
            if let Some(end) = end.upgrade() {
                work(&end);
            }
            lookups.fetch_sub(1, Ordering::AcqRel);
        });
        std::thread::Builder::new().name("call-names".into()).stack_size(256 << 10).spawn(run).is_ok()
    }
}
