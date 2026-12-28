//! `leanium-gpu` as the browser sees it: when it starts and ends, what it was asked, and whether its answers can be.

use std::collections::{HashMap, HashSet, VecDeque};
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use lean_ipc::control::{greet, Role, Sent, Welcome, PROTOCOL};
use lean_ipc::devices::{asked, question};
use lean_ipc::gl::{Look, News, Order, Reply, BUILD, MAX_PIECE, MAX_SIDE};
use lean_ipc::helper::Helper;
use lean_ipc::{FromHelper, Port, Receiver};
use lean_sys::Sheet;

use crate::own::Wrong;
use crate::record::{fits, size_of, Shape};
use crate::{cost, lock, push};

/// The program, next to this one.
const PROGRAM: &str = "leanium-gpu";
/// Time to open the graphics processor and to put up the fence.
const GREETING: Duration = Duration::from_secs(10);
/// What waits in the socket.
pub(crate) const WIDE: usize = 1 << 20;

/// So long a context may work without a sign of life. It is more than the graphics processor and the compiler
/// of the system get behind the fence (5 seconds each), where the blame is known better.
pub const SILENCE: Duration = Duration::from_secs(12);
/// So long it may work on one order.
pub const LONGEST: Duration = Duration::from_secs(60);
/// So often the process may crash or hang within ten minutes.
pub const MOST_DEATHS: usize = 3;
const DEATHS_WITHIN: Duration = Duration::from_secs(600);
/// So long it stays after its last context.
const IDLE: Duration = Duration::from_secs(5);
/// Contexts in all.
pub(crate) const MOST_ALL: usize = 32;
/// Sites that are remembered.
const MOST_SITES: usize = 4096;
/// What one context may have under way, see [`cost`]. Who waits as it should stays below.
const MOST_WAITING: usize = 32 << 20;
/// All outstanding work together. One final Close per seat can always follow.
const TOTAL_WAITING: usize = 256 << 20;
/// Memory for the pictures of all contexts.
const MOST_SHEETS: usize = 512 << 20;

/// Who hears what becomes of a context: the number of the order, the news, and the file of memory. It must not wait.
pub(crate) type Tell = Box<dyn Fn(u64, News, Option<OwnedFd>) + Send>;

/// What an order leads to.
#[derive(Debug)]
pub(crate) enum Want {
    Open([u32; 2]),
    Done,
    /// Done, too, but only of interest here.
    Memory(OwnedFd),
    Answer {
        shape: Shape,
        got: usize,
    },
    Show,
    Close,
}

/// How long things take. Tests are in a hurry.
#[derive(Clone, Copy)]
pub(crate) struct Times {
    pub silence: Duration,
    pub longest: Duration,
    pub idle: Duration,
    pub look: Duration,
}

/// The other end, after its greeting.
pub(crate) struct Begun {
    /// Tests have none.
    pub helper: Option<Helper>,
    pub port: Port,
    pub from: Receiver,
}

type Start = Box<dyn Fn() -> Result<Begun, String> + Send + Sync>;

struct Shared {
    start: Start,
    times: Times,
    /// Held while the process starts. The state is not, so that nobody else waits.
    starting: Mutex<()>,
    state: Mutex<State>,
}

/// Clones are the same one.
#[derive(Clone)]
pub(crate) struct Office(Arc<Shared>);

struct Live {
    /// Which process of all that there were.
    instance: u64,
    port: Port,
    helper: Option<Helper>,
}

struct Site {
    number: u64,
    /// It hung the graphics processor, or had it fail, and does so again: until the browser ends it gets no other context.
    blamed: bool,
}

struct Seat {
    site: u64,
    tell: Tell,
    /// What was ordered, the oldest first: its number, what it leads to, and what it costs.
    wants: VecDeque<(u64, Want, usize)>,
    waiting: usize,
    /// Since when the oldest is at work, and the last sign of life.
    begun: Instant,
    heard: Instant,
    lost: bool,
    /// Of the drawing buffer.
    size: [u32; 2],
    /// Bytes of the memory for pictures.
    sheet: usize,
    /// Count both mappings until the helper accepts or refuses the replacement.
    pending: usize,
}

struct State {
    live: Option<Live>,
    seats: HashMap<u32, Seat>,
    sheet_limit: usize,
    queue_limit: usize,
    sites: HashMap<String, Site>,
    /// Numbers that were given: to processes, contexts and sites.
    instances: u64,
    contexts: u32,
    numbers: u64,
    deaths: Vec<Instant>,
    /// Since when there is no context.
    idle: Instant,
    /// The thread that looks after the process is there.
    minded: bool,
}

fn program() -> Option<PathBuf> {
    let own = std::env::current_exe().ok()?.canonicalize().ok()?;
    let mut dir = own.parent()?;
    // Where cargo puts tests and examples, see `lean_decode`.
    if dir.ends_with("deps") || dir.ends_with("examples") {
        dir = dir.parent()?;
    } else if let Some(build) = dir.ancestors().nth(3).filter(|build| dir.ends_with("out") && build.ends_with("build")) {
        dir = build.parent()?;
    }
    Some(dir.join(PROGRAM))
}

fn start() -> Result<Begun, String> {
    let program = program().ok_or("its place is not known")?;
    let (helper, socket) = Helper::start::<&str>(&program, &[], None).map_err(|e| e.to_string())?;
    lean_sys::widen_socket(socket.as_fd(), WIDE);
    // A thread of the process does nothing but read, so it is never late with that.
    let (port, mut from) = lean_ipc::connect(socket, SILENCE).map_err(|e| e.to_string())?;
    let welcome = Welcome { protocol: PROTOCOL, build: BUILD, role: Role::Gpu, instance: 1 };
    greet(&port, &mut from, &welcome, GREETING).map_err(|e| e.to_string())?;
    Ok(Begun { helper: Some(helper), port, from })
}

impl Office {
    /// That of this process.
    pub fn get() -> Office {
        static OFFICE: OnceLock<Office> = OnceLock::new();
        let times = Times { silence: SILENCE, longest: LONGEST, idle: IDLE, look: Duration::from_secs(1) };
        OFFICE.get_or_init(|| Office::new(Box::new(start), times)).clone()
    }

    pub fn new(start: Start, times: Times) -> Office {
        let state = State {
            live: None,
            seats: HashMap::new(),
            sheet_limit: MOST_SHEETS,
            queue_limit: TOTAL_WAITING,
            sites: HashMap::new(),
            instances: 0,
            contexts: 0,
            numbers: 0,
            deaths: Vec::new(),
            idle: Instant::now(),
            minded: false,
        };
        Office(Arc::new(Shared { start, times, starting: Mutex::default(), state: Mutex::new(state) }))
    }

    /// The number of the process, if one runs.
    pub fn process(&self) -> Option<u32> {
        lock(&self.0.state).live.as_ref()?.helper.as_ref().map(Helper::id)
    }

    /// Whether a process runs.
    #[cfg(test)]
    pub fn runs(&self) -> bool {
        lock(&self.0.state).live.is_some()
    }

    /// The number of a context that was ordered.
    pub fn open(&self, size: [u32; 2], look: Look, site: &str, number: u64, tell: Tell) -> Option<u32> {
        if !self.ready(site) {
            return None;
        }
        let (id, port, order) = {
            let mut state = lock(&self.0.state);
            let port = state.live.as_ref()?.port.clone();
            if state.seats.len() >= MOST_ALL {
                return None;
            }
            let site = state.site(site)?;
            state.contexts = state.contexts.checked_add(1)?;
            let id = state.contexts;
            let now = Instant::now();
            let order = Order::Open { size, look, site };
            if state.waiting() + cost(&order) > state.queue_limit {
                return None;
            }
            let mut seat = Seat { site, tell, wants: VecDeque::new(), waiting: 0, begun: now, heard: now, lost: false, size: [1, 1], sheet: 0, pending: 0 };
            seat.want(number, Want::Open(size.map(|v| v.clamp(1, MAX_SIDE))), cost(&order));
            state.seats.insert(id, seat);
            (id, port, order)
        };
        if !push(&port, question(id, number)?, &order, None) {
            lock(&self.0.state).seats.remove(&id);
            return None;
        }
        Some(id)
    }

    /// Starts the process if there is none and there may be one for this site.
    fn ready(&self, site: &str) -> bool {
        let _starting = lock(&self.0.starting);
        {
            let mut state = lock(&self.0.state);
            state.deaths.retain(|at| at.elapsed() < DEATHS_WITHIN);
            if state.deaths.len() >= MOST_DEATHS || state.sites.get(site).is_some_and(|s| s.blamed) {
                return false;
            }
            if state.live.is_some() {
                // It does not end just now.
                state.idle = Instant::now();
                return true;
            }
        }
        let begun = match (self.0.start)() {
            Ok(begun) => begun,
            Err(why) => {
                lock(&self.0.state).deaths.push(Instant::now());
                eprintln!("leanium: {PROGRAM} does not work, so there is no WebGL: {why}");
                return false;
            }
        };
        let Begun { helper, port, from } = begun;
        let mut state = lock(&self.0.state);
        state.instances += 1;
        let instance = state.instances;
        let office = self.clone();
        let reader = std::thread::Builder::new().name("webgl".into()).stack_size(256 << 10).spawn(move || office.read(instance, from));
        if reader.is_err() {
            return false;
        }
        state.live = Some(Live { instance, port, helper });
        state.idle = Instant::now();
        if !state.minded {
            let office = self.clone();
            // Without it nobody would end what hangs.
            state.minded = std::thread::Builder::new().name("webgl mind".into()).stack_size(256 << 10).spawn(move || office.mind()).is_ok();
            if !state.minded {
                let live = state.live.take();
                drop(state);
                drop(live);
                return false;
            }
        }
        true
    }

    /// Sends an order that was looked at. It is an error to have too much under way. Once the process is gone, or the
    /// context, nothing happens: that was told.
    pub fn send(&self, id: u32, number: u64, want: Want, order: &Order) -> Result<(), Wrong> {
        self.order(id, number, want, order, None)
    }

    fn order(&self, id: u32, number: u64, want: Want, order: &Order, file: Option<&OwnedFd>) -> Result<(), Wrong> {
        let about = question(id, number).ok_or(Wrong)?;
        let port = {
            let mut state = lock(&self.0.state);
            let room = state.queue_limit.saturating_sub(state.waiting());
            let State { live: Some(live), seats, .. } = &mut *state else { return Ok(()) };
            let Some(seat) = seats.get_mut(&id) else { return Ok(()) };
            let cost = cost(order);
            if (seat.waiting + cost > MOST_WAITING || cost > room) && !matches!(want, Want::Close) {
                return Err(Wrong);
            }
            seat.want(number, want, cost);
            live.port.clone()
        };
        if !push(&port, about, order, file) {
            if matches!(order, Order::Close) {
                port.close();
                return Err(Wrong);
            }
            // Own serializes sends for this seat. No answer will come for the unsent order.
            let mut state = lock(&self.0.state);
            if let Some(seat) = state.seats.get_mut(&id) {
                if seat.wants.back().is_some_and(|w| w.0 == number) {
                    if let Some((_, _, cost)) = seat.wants.pop_back() {
                        seat.waiting = seat.waiting.saturating_sub(cost);
                    }
                }
            }
            return Err(Wrong);
        }
        Ok(())
    }

    /// Sees to it that the picture of a context has a place.
    pub fn make_room(&self, id: u32, number: u64) {
        let Some(length) = lock(&self.0.state).reserve(id) else { return };
        // Do not hold the office lock during allocation or socket backpressure.
        if let Ok((sheet, writes, reads)) = Sheet::new(length) {
            let order = Order::Memory(length as u32);
            if sheet.len() == length && self.order(id, number, Want::Memory(reads), &order, Some(&writes)).is_ok() {
                return;
            }
        }
        if let Some(seat) = lock(&self.0.state).seats.get_mut(&id) {
            seat.pending = 0;
        }
    }

    #[cfg(test)]
    pub(crate) fn limits(&self, pictures: usize, queue: usize) {
        let mut state = lock(&self.0.state);
        state.sheet_limit = pictures;
        state.queue_limit = queue;
    }

    #[cfg(test)]
    pub(crate) fn pictures(&self) -> usize {
        lock(&self.0.state).pictures()
    }

    /// Closes a context. Its seat is free once it is gone.
    pub fn close(&self, id: u32, number: u64) {
        let _ = self.order(id, number, Want::Close, &Order::Close, None);
    }

    /// Hears the process until it ends.
    fn read(&self, instance: u64, mut from: Receiver) {
        while let Ok(Some(envelope)) = from.next::<FromHelper<News>>() {
            if let Sent::Own(news) = envelope.message {
                if !self.heard(instance, envelope.about, news) {
                    break;
                }
            }
        }
        self.fell(instance, None);
    }

    /// False if this cannot be.
    fn heard(&self, instance: u64, about: u64, news: News) -> bool {
        let state = &mut *lock(&self.0.state);
        if state.live.as_ref().is_none_or(|live| live.instance != instance) {
            return false;
        }
        let (id, number) = asked(about);
        let Some(seat) = state.seats.get_mut(&id) else { return false };
        let site = seat.site;
        let now = Instant::now();
        let Some((expected, want, _)) = seat.wants.front_mut() else { return false };
        if *expected != number {
            return false;
        }
        if let News::Lost(trouble) = news {
            // Once, whenever it is found out.
            if std::mem::replace(&mut seat.lost, true) {
                return false;
            }
            seat.heard = now;
            (seat.tell)(number, news, None);
            if trouble {
                state.blame(site);
            }
            return true;
        }
        match (&mut *want, &news) {
            (_, News::Busy) => {
                seat.heard = now;
                return true;
            }
            (Want::Answer { shape: Shape::Bytes(bytes), got }, News::Piece(piece)) => {
                // serve::reply sends full pieces followed by at most one short tail.
                if piece.is_empty() || piece.len() != bytes.saturating_sub(*got).min(MAX_PIECE) {
                    return false;
                }
                *got += piece.len();
                seat.heard = now;
                (seat.tell)(number, news, None);
                return true;
            }
            (Want::Answer { shape, got }, News::Answer(reply)) if fits(*shape, reply, *got) => {
                if let (Shape::Size(_), Reply::Numbers(numbers)) = (*shape, reply) {
                    seat.size = size_of(numbers).unwrap_or(seat.size);
                }
            }
            (Want::Open(expected), News::Opened(size)) if *expected == *size => seat.size = *size,
            (Want::Show, News::Shown { size: [w, h], .. })
                if [*w, *h] == seat.size && (*w as usize).saturating_mul(*h as usize).saturating_mul(4) <= seat.sheet => {}
            (Want::Memory(_), News::Done(_) | News::Nothing)
            | (Want::Open(_), News::Refused)
            | (Want::Done, News::Done(_))
            | (Want::Show, News::Nothing | News::Retry)
            | (Want::Close, News::Closed(_)) => {}
            _ => return false,
        }
        let Some((_, want, cost)) = seat.wants.pop_front() else { return false };
        seat.waiting = seat.waiting.saturating_sub(cost);
        (seat.begun, seat.heard) = (now, now);
        let trouble = matches!(news, News::Closed(true));
        let gone = matches!(news, News::Refused | News::Closed(_));
        if let Want::Memory(reads) = want {
            let length = std::mem::take(&mut seat.pending);
            if matches!(news, News::Done(_)) {
                seat.sheet = length;
                (seat.tell)(number, News::Memory(length as u32), Some(reads));
            }
        } else {
            (seat.tell)(number, news, None);
        }
        if gone {
            state.seats.remove(&id);
            state.idle = now;
        }
        if trouble {
            state.blame(site);
        }
        true
    }

    /// The process has crashed, or was found to hang or to lie: all that it had is lost. `late` are the sites whose work
    /// takes too long.
    fn fell(&self, instance: u64, late: Option<HashSet<u64>>) {
        let mut state = lock(&self.0.state);
        if state.live.as_ref().is_none_or(|live| live.instance != instance) {
            return;
        }
        let live = state.live.take();
        let seats = std::mem::take(&mut state.seats);
        // With work of two sites under way nobody knows whose it was.
        let sites = late.unwrap_or_else(|| seats.values().filter(|s| !s.wants.is_empty()).map(|s| s.site).collect());
        let blamed = if sites.len() == 1 { sites.into_iter().next() } else { None };
        if let Some(site) = blamed {
            state.blame(site);
        }
        let now = Instant::now();
        state.deaths.push(now);
        state.idle = now;
        drop(state);
        for seat in seats.values() {
            (seat.tell)(0, News::Closed(blamed == Some(seat.site)), None);
        }
        eprintln!("leanium: {PROGRAM} has ended, and with it the WebGL contexts of all pages");
        if let Some(live) = live {
            live.port.close();
            // Kills it, and waits for its end.
            drop(live);
        }
    }

    /// Ends the process when it hangs, and when nobody needs it.
    fn mind(&self) {
        let times = self.0.times;
        loop {
            std::thread::sleep(times.look);
            let mut state = lock(&self.0.state);
            let Some(instance) = state.live.as_ref().map(|live| live.instance) else {
                state.minded = false;
                return;
            };
            if state.seats.is_empty() {
                if state.idle.elapsed() >= times.idle {
                    let live = state.live.take();
                    drop(state);
                    drop(live);
                }
                continue;
            }
            let is_late = |s: &&Seat| !s.wants.is_empty() && (s.heard.elapsed() >= times.silence || s.begun.elapsed() >= times.longest);
            let late: HashSet<u64> = state.seats.values().filter(is_late).map(|s| s.site).collect();
            drop(state);
            if !late.is_empty() {
                self.fell(instance, Some(late));
            }
        }
    }
}

impl Seat {
    fn want(&mut self, number: u64, want: Want, cost: usize) {
        if self.wants.is_empty() {
            let now = Instant::now();
            (self.begun, self.heard) = (now, now);
        }
        self.wants.push_back((number, want, cost));
        self.waiting += cost;
    }
}

impl State {
    fn waiting(&self) -> usize {
        self.seats.values().map(|s| s.waiting).sum()
    }

    fn pictures(&self) -> usize {
        self.seats.values().map(|s| s.sheet + s.pending).sum()
    }

    fn reserve(&mut self, id: u32) -> Option<usize> {
        let used = self.pictures();
        let seat = self.seats.get_mut(&id)?;
        let [w, h] = seat.size.map(|v| v as usize);
        // Sheet::new rounds to 16 KiB. Check the actual length before handing it on.
        let need = (w * h * 4).next_multiple_of(16 << 10);
        if seat.pending != 0 || need <= seat.sheet || used + need > self.sheet_limit {
            return None;
        }
        seat.pending = need;
        Some(need)
    }

    /// The number of a site. All documents with an opaque origin are one, "". `None` if it gets no context, or there is no room for more sites.
    fn site(&mut self, name: &str) -> Option<u64> {
        if let Some(site) = self.sites.get(name) {
            return (!site.blamed).then_some(site.number);
        }
        if self.sites.len() >= MOST_SITES {
            // Those that have no context any more, and never had trouble.
            let seats = &self.seats;
            self.sites.retain(|_, site| site.blamed || seats.values().any(|s| s.site == site.number));
            if self.sites.len() >= MOST_SITES {
                return None;
            }
        }
        self.numbers += 1;
        self.sites.insert(name.to_owned(), Site { number: self.numbers, blamed: false });
        Some(self.numbers)
    }

    fn blame(&mut self, number: u64) {
        self.sites.values_mut().filter(|s| s.number == number).for_each(|s| s.blamed = true);
    }
}
