//! For the browser: the decoders of a page in a process of its own. Each is a
//! process like that of a page here, fenced in the same way and counted for the
//! page that asks. The page process never speaks to it: its orders come through
//! here and are looked at, and so do the answers.
//!
//! The thread that reads from the page must not wait, so each decoder has two
//! of its own, one for each direction.
//!
//! It also sees which of them have nothing to do ([`Work`]), and ends these when
//! another page needs the seat ([`dismiss`]). The page is told so, and asks for
//! a new one when it goes on.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use lean_ipc::control::{FromBrowser, Sent};
use lean_ipc::devices::{asked, question, DecoderAct, DecoderNews, Refusal};
use lean_ipc::media::{News, Order, MAX_SHEET_AREA};
use lean_ipc::still::Down;
use lean_ipc::{Port, SendError};
use lean_sys::video::fits;
use lean_sys::{current_job, Decodes};

use crate::client::{lock, Denied, Live, CROWDED};
use crate::far::KINDS;

/// Threads that start, run or end a decoder of one page, or wait for a seat. How
/// many get one is decided in `seats`. A page process takes a seat there, too,
/// before it asks, so an honest one is far from this.
const THREADS: usize = 128;
/// Most bytes of orders that wait for the decoders of a page. The longest file
/// of a picture fits.
const ROOM: usize = 96 << 20;
/// What each order counts on top.
const EACH: usize = 256;
/// How long a decoder may not take an order.
const PATIENCE: Duration = Duration::from_secs(20);
/// Most pixels of a picture.
const MAX_AREA: u64 = 1 << 28;

/// Sends to the page, and waits for room. `false` if it is gone.
type Tell = Arc<dyn Fn(u64, Down) -> bool + Send + Sync>;

/// The decoders of a page. When this is dropped they end.
pub struct Decoders {
    tell: Tell,
    all: Arc<Mutex<BTreeMap<u32, Arc<Orders>>>>,
    threads: Arc<AtomicUsize>,
}

/// What waits for a decoder.
#[derive(Default)]
struct Orders {
    queue: Mutex<Queue>,
    news: Condvar,
}

#[derive(Default)]
struct Queue {
    orders: VecDeque<(u64, Order)>,
    bytes: usize,
    over: bool,
    /// The connection to the process, once there is one.
    port: Option<Port>,
    check: Check,
    work: Work,
    /// It was ended because it had nothing to do.
    dismissed: bool,
}

/// Whether a decoder has something to do. Only one that can be replaced is ever
/// idle: for pictures, or for a sound or a PDF in a file, which goes on in a new one. A
/// film or a sound in packets would be lost.
#[derive(Default)]
struct Work {
    /// It has opened a file of sound or a PDF file.
    file: bool,
    /// Bytes of the picture or the page that are still to come out.
    left: u64,
    /// Since when it has been idle. Not before its first question.
    idle: Option<Instant>,
}

impl Work {
    /// The page has asked it for something.
    fn asked(&mut self, order: &Order) {
        match order {
            Order::Picture { width, height, .. } => {
                self.left = u64::from(*width).saturating_mul(u64::from(*height)).saturating_mul(4);
            }
            Order::Sheet { size: [width, height], .. } => {
                self.left = u64::from(*width).saturating_mul(u64::from(*height)).saturating_mul(4);
            }
            Order::Sound(_) | Order::Paper(_) => self.file = true,
            Order::Packets(..) | Order::Film { .. } | Order::Coded { .. } => self.file = false,
            _ => {}
        }
        self.idle = None;
    }

    /// It has answered, and the page has been told.
    fn answered(&mut self, news: &News) {
        let done = match news {
            News::Piece(bytes) => {
                let before = self.left;
                self.left = before.saturating_sub(bytes.len() as u64);
                before > 0 && self.left == 0
            }
            News::Nothing if self.left > 0 => {
                self.left = 0;
                true
            }
            News::Nothing | News::Done | News::Opened { .. } | News::Samples(_) | News::Sheets { .. } | News::Revision(_) | News::Fields(..) | News::Words(_) | News::Locked => self.file,
            News::Want { .. } | News::Size(..) => false,
        };
        if done {
            self.idle = Some(Instant::now());
        }
    }
}

/// A decoder of any page, for [`dismiss`].
struct Known {
    orders: Weak<Orders>,
    what: Decodes,
    job: u64,
}

static KNOWN: Mutex<Vec<Known>> = Mutex::new(Vec::new());

/// Ends what has been idle for so long, so that one of this kind can start: of
/// one page, or of all.
pub(crate) fn dismiss(what: Decodes, job: Option<u64>, after: Duration) {
    let alike = |k: &Known| (k.what == Decodes::Pictures) == (what == Decodes::Pictures) && job.is_none_or(|job| k.job == job);
    let all: Vec<Arc<Orders>> = lock(&KNOWN).iter().filter(|k| alike(k)).filter_map(|k| k.orders.upgrade()).collect();
    // The thread of each gives the seat back when its process has ended.
    all.iter().filter(|orders| orders.dismiss(after)).for_each(|orders| orders.end());
}

/// What was asked for so far.
#[derive(Default)]
struct Check {
    number: u64,
    /// Bytes that were announced and have not come.
    owed: usize,
}

impl Check {
    /// Whether an honest page sends this now. The process looks at the kind of
    /// order once more, and at what is in it.
    fn allows(&mut self, number: u64, order: &Order) -> bool {
        // Bytes belong to the last question, everything else is a new one.
        let follows = match order {
            Order::Data(bytes) => {
                let Some(owed) = self.owed.checked_sub(bytes.len()) else { return false };
                self.owed = owed;
                return !bytes.is_empty() && number == self.number;
            }
            Order::Bytes(_) => number == self.number,
            // It has the number of the question before it.
            Order::Forget(_) => number >= self.number,
            _ => number > self.number,
        };
        if !follows || self.owed > 0 {
            return false;
        }
        self.number = number;
        match order {
            Order::Picture { width, height, most, length } => {
                self.owed = *length as usize;
                let area = u64::from(*width).saturating_mul(u64::from(*height));
                (1..=MAX_AREA).contains(&area) && *most <= MAX_AREA && *length > 0
            }
            Order::Frame(length) | Order::Paper(length) => {
                self.owed = *length as usize;
                *length > 0
            }
            Order::Film { width, height, prefix, .. } => fits(*width, *height) && matches!(prefix, 1 | 2 | 4),
            Order::Coded { width, height, .. } => fits(*width, *height),
            Order::Sheet { size: [width, height], .. } => {
                (1..=MAX_SHEET_AREA).contains(&u64::from(*width).saturating_mul(u64::from(*height)))
            }
            Order::Draw(of) | Order::Forget(of) => *of <= number,
            _ => true,
        }
    }
}

fn weight(order: &Order) -> usize {
    EACH + match order {
        Order::Data(bytes) | Order::Bytes(bytes) | Order::Packets(_, bytes) | Order::Packet(bytes) => bytes.len(),
        Order::Fill(values) => values.iter().map(|s| s.len() + 24).sum(),
        Order::Coded { config, .. } => config.len(),
        Order::Film { sps, pps, .. } => sps.iter().chain(pps).map(Vec::len).sum(),
        _ => 0,
    }
}

impl Orders {
    /// Takes no more orders if it has been idle for so long. The caller then has
    /// to [`end`](Self::end) it.
    fn dismiss(&self, after: Duration) -> bool {
        let mut q = lock(&self.queue);
        let idle = !q.over && q.work.idle.is_some_and(|since| since.elapsed() >= after);
        if idle {
            (q.over, q.dismissed) = (true, true);
        }
        idle
    }

    /// No more: the process ends, and with it who waits for it.
    fn end(&self) {
        let port = {
            let mut q = lock(&self.queue);
            q.over = true;
            (q.orders, q.bytes) = (VecDeque::new(), 0);
            q.port.take()
        };
        self.news.notify_all();
        if let Some(port) = port {
            port.close();
        }
    }

    /// The process is there. `false` if nobody wants it any more.
    fn begin(&self, port: &Port) -> bool {
        let mut q = lock(&self.queue);
        if !q.over {
            q.port = Some(port.clone());
        }
        !q.over
    }

    /// Passes the orders on, until there will be no more.
    fn forward(&self, port: &Port) {
        loop {
            let next = {
                let quiet = |q: &mut Queue| !q.over && q.orders.is_empty();
                let mut q = self.news.wait_while(lock(&self.queue), quiet).unwrap_or_else(PoisonError::into_inner);
                let next = q.orders.pop_front();
                if let Some((_, order)) = &next {
                    q.bytes = q.bytes.saturating_sub(weight(order));
                }
                next
            };
            let Some((number, order)) = next else { return };
            let message: FromBrowser<Order> = Sent::Own(order);
            loop {
                match port.send(number, &message) {
                    Ok(()) => break,
                    Err(SendError::Full) if port.flush(PATIENCE) => {}
                    Err(_) => return self.end(),
                }
            }
        }
    }
}

impl Decoders {
    /// For one page. `tell` sends to its process and waits for room; it returns
    /// `false` if that is gone.
    pub fn new(tell: impl Fn(u64, Down) -> bool + Send + Sync + 'static) -> Decoders {
        Decoders { tell: Arc::new(tell), all: Arc::default(), threads: Arc::default() }
    }

    /// Starts or ends one. The thread that calls this has the job of the page. An
    /// error is one that an honest page process does not make.
    pub fn act(&mut self, about: u64, act: DecoderAct) -> Result<(), String> {
        let (id, _) = asked(about);
        let what = match act {
            DecoderAct::End => {
                let gone = lock(&self.all).remove(&id);
                if let Some(orders) = gone {
                    orders.end();
                }
                return Ok(());
            }
            DecoderAct::Start(kind) => KINDS.get(usize::from(kind)).copied().ok_or("a decoder of no kind")?,
        };
        if self.threads.load(Ordering::Acquire) >= THREADS {
            return Err("too many decoders are started".into());
        }
        let orders = Arc::new(Orders::default());
        {
            let mut all = lock(&self.all);
            if all.contains_key(&id) {
                return Err("a decoder that there is already".into());
            }
            all.insert(id, orders.clone());
        }
        {
            let mut known = lock(&KNOWN);
            known.retain(|k| k.orders.strong_count() > 0);
            known.push(Known { orders: Arc::downgrade(&orders), what, job: current_job() });
        }
        let (tell, all, threads) = (self.tell.clone(), self.all.clone(), self.threads.clone());
        threads.fetch_add(1, Ordering::AcqRel);
        let work = move || {
            run(id, what, &orders, &tell);
            orders.end();
            {
                let mut all = lock(&all);
                if all.get(&id).is_some_and(|now| Arc::ptr_eq(now, &orders)) {
                    all.remove(&id);
                }
            }
            let news = if lock(&orders.queue).dismissed { DecoderNews::Dismissed } else { DecoderNews::Ended };
            tell(u64::from(id) << 32, Down::Decoder(news));
            threads.fetch_sub(1, Ordering::AcqRel);
        };
        let thread = std::thread::Builder::new().name("page-decoder".into()).stack_size(128 << 10);
        thread.spawn(lean_sys::same_job(work)).map(drop).map_err(|e| e.to_string())
    }

    /// Takes an order for one.
    pub fn order(&mut self, about: u64, order: Order) -> Result<(), String> {
        let (id, number) = asked(about);
        let all = lock(&self.all);
        // It may have ended while this was on its way.
        let Some(orders) = all.get(&id) else { return Ok(()) };
        let mut q = lock(&orders.queue);
        if q.over {
            return Ok(());
        }
        if q.port.is_none() || !q.check.allows(number, &order) {
            return Err("an order that a decoder does not take now".into());
        }
        q.work.asked(&order);
        q.bytes = q.bytes.saturating_add(weight(&order));
        q.orders.push_back((number, order));
        drop(q);
        // One question of each is under way in an honest page, so this is far
        // from what it needs.
        let waiting = all.values().map(|o| lock(&o.queue).bytes).fold(0, usize::saturating_add);
        if waiting > ROOM {
            return Err("too much waits for the decoders".into());
        }
        orders.news.notify_all();
        Ok(())
    }
}

impl Drop for Decoders {
    fn drop(&mut self) {
        let all = std::mem::take(&mut *lock(&self.all));
        all.values().for_each(|orders| orders.end());
    }
}

/// Starts the process and passes on what it says, until it ends or is ended.
fn run(id: u32, what: Decodes, orders: &Arc<Orders>, tell: &Tell) {
    // Counted for the page, whose job this thread has.
    let mut live = match Live::start(what, CROWDED) {
        Ok(live) => live,
        Err(why) => {
            let why = match why {
                Denied::Unfit => Refusal::Unfit,
                Denied::Busy => Refusal::Busy,
                Denied::Lost => Refusal::Lost,
            };
            tell(u64::from(id) << 32, Down::Decoder(DecoderNews::Refused(why)));
            return;
        }
    };
    let Some(port) = live.port() else { return };
    if !orders.begin(&port) || !tell(u64::from(id) << 32, Down::Decoder(DecoderNews::Started)) {
        return;
    }
    let theirs = orders.clone();
    let thread = std::thread::Builder::new().name("page-orders".into()).stack_size(128 << 10);
    if thread.spawn(move || theirs.forward(&port)).is_err() {
        return;
    }
    // The page has its own patience, and ends what takes too long.
    while let Some((number, news)) = live.hear() {
        if !allows(&news) {
            return;
        }
        let Some(about) = question(id, number) else { return };
        // Said before the page can ask the next question.
        lock(&orders.queue).work.answered(&news);
        if !tell(about, Down::Decoded(news)) {
            return;
        }
    }
}

/// Sizes are judged by the page, which knows what it has asked for. Nothing in
/// the browser is made after them.
fn allows(news: &News) -> bool {
    match news {
        News::Size(width, height) => fits(*width, *height),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_orders_in_their_order() {
        let frame = |c: &mut Check, number, length| c.allows(number, &Order::Frame(length));
        let data = |c: &mut Check, number, length| c.allows(number, &Order::Data(vec![0; length]));
        let mut c = Check::default();
        assert!(c.allows(1, &Order::Film { sps: vec![vec![1]], pps: vec![vec![1]], prefix: 4, width: 64, height: 32 }));
        assert!(frame(&mut c, 2, 5) && data(&mut c, 2, 3) && data(&mut c, 2, 2));
        assert!(c.allows(3, &Order::Draw(2)) && c.allows(3, &Order::Forget(2)) && frame(&mut c, 4, 1));
        // Something else before all bytes are there, more of them, another number.
        assert!(!c.allows(5, &Order::Draw(2)));
        let mut c = Check::default();
        assert!(frame(&mut c, 1, 2) && !data(&mut c, 1, 3));
        let mut c = Check::default();
        assert!(frame(&mut c, 2, 2) && !data(&mut c, 3, 1));
        // A number once more, a picture that is not there yet, impossible sizes.
        let mut c = Check::default();
        assert!(c.allows(2, &Order::Read(1)) && !c.allows(2, &Order::Read(1)));
        assert!(!Check::default().allows(1, &Order::Draw(9)));
        assert!(!Check::default().allows(1, &Order::Film { sps: vec![], pps: vec![], prefix: 4, width: 1 << 20, height: 1 }));
        assert!(!Check::default().allows(1, &Order::Coded { codec: lean_ipc::media::FilmCodec::Av1, config: vec![], width: 0, height: 64 }));
        assert!(!Check::default().allows(1, &Order::Picture { width: u32::MAX, height: u32::MAX, most: 1, length: 1 }));
        let sheet = |side| Order::Sheet { number: 0, page: [0; 2], corner: [0; 2], size: [side; 2] };
        let mut c = Check::default();
        assert!(c.allows(1, &Order::Paper(2)) && !c.allows(2, &sheet(4)), "the file comes first");
        assert!(data(&mut c, 1, 2) && c.allows(2, &sheet(4)) && !c.allows(3, &sheet(0)));
        assert!(!Check::default().allows(1, &sheet(1 << 20)));
    }

    #[test]
    fn only_what_has_nothing_to_do_is_idle() {
        let picture = Order::Picture { width: 4, height: 2, most: 8, length: 1 };
        let mut w = Work::default();
        assert!(w.idle.is_none());
        w.asked(&picture);
        w.asked(&Order::Data(vec![1]));
        w.answered(&News::Piece(vec![0; 20]));
        assert!(w.idle.is_none(), "12 bytes are to come");
        w.answered(&News::Piece(vec![0; 12]));
        assert!(w.idle.is_some());
        w.asked(&picture);
        assert!(w.idle.is_none());
        w.answered(&News::Nothing);
        assert!(w.idle.is_some());
        // A sound asks for its file, which is no end.
        let mut w = Work::default();
        w.asked(&Order::Sound(100));
        w.answered(&News::Want { at: 0, length: 4 });
        w.asked(&Order::Bytes(vec![0; 4]));
        assert!(w.idle.is_none());
        w.answered(&News::Opened { rate: 8000.0, channels: 1, frames: 9 });
        assert!(w.idle.is_some());
        w.asked(&Order::Read(1));
        assert!(w.idle.is_none());
        w.answered(&News::Samples(vec![0; 2]));
        assert!(w.idle.is_some());
        // A PDF file has pages to draw.
        let mut w = Work::default();
        w.asked(&Order::Paper(1));
        w.asked(&Order::Data(vec![1]));
        assert!(w.idle.is_none());
        w.answered(&News::Sheets { all: 1, sizes: vec![(1.0, 1.0)], form: false });
        assert!(w.idle.is_some());
        w.asked(&Order::Sheet { number: 0, page: [0; 2], corner: [0; 2], size: [2, 1] });
        assert!(w.idle.is_none());
        w.answered(&News::Piece(vec![0; 8]));
        assert!(w.idle.is_some());
        // What cannot begin again is never idle.
        let mut w = Work::default();
        w.asked(&Order::Packets(0, vec![1]));
        w.answered(&News::Done);
        w.asked(&Order::Packet(vec![1]));
        w.answered(&News::Samples(vec![0; 2]));
        w.asked(&Order::Frame(1));
        w.answered(&News::Done);
        assert!(w.idle.is_none());
    }

    #[test]
    fn idle_ones_are_dismissed() {
        let known = |what, job, idle| {
            let orders = Arc::new(Orders::default());
            lock(&orders.queue).work.idle = idle;
            lock(&KNOWN).push(Known { orders: Arc::downgrade(&orders), what, job });
            orders
        };
        let gone = |o: &Orders| {
            let q = lock(&o.queue);
            (q.over, q.dismissed)
        };
        let now = Some(Instant::now());
        // Jobs that no other test has.
        let picture = known(Decodes::Pictures, 901, now);
        let sound = known(Decodes::Sound, 901, now);
        let busy = known(Decodes::Sound, 901, None);
        let other = known(Decodes::Sound, 902, now);
        dismiss(Decodes::Films, Some(901), Duration::from_secs(60));
        assert_eq!(gone(&sound), (false, false), "not idle for long enough");
        dismiss(Decodes::Films, Some(901), Duration::ZERO);
        assert_eq!([&picture, &sound, &busy, &other].map(|o| gone(o)), [(false, false), (true, true), (false, false), (false, false)]);
        dismiss(Decodes::Pictures, Some(901), Duration::ZERO);
        assert_eq!(gone(&picture), (true, true));
    }

    #[test]
    fn only_kinds_that_there_are() {
        let mut all = Decoders::new(|_, _| true);
        // As if it had just ended.
        assert!(all.order(1 << 32 | 1, Order::Read(1)).is_ok());
        assert!(all.act(1 << 32, DecoderAct::Start(9)).is_err());
        assert!(all.act(7 << 32, DecoderAct::End).is_ok());
    }
}
