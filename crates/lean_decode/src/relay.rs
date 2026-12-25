//! For the browser: the decoders of a page in a process of its own. Each is a
//! process like that of a page here, fenced in the same way and counted for the
//! page that asks. The page process never speaks to it: its orders come through
//! here and are looked at, and so do the answers.
//!
//! The thread that reads from the page must not wait, so each decoder has two
//! of its own, one for each direction.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use lean_ipc::control::{FromBrowser, Sent};
use lean_ipc::devices::{asked, question, DecoderAct, DecoderNews, Refusal};
use lean_ipc::media::{News, Order};
use lean_ipc::still::Down;
use lean_ipc::{Port, SendError};
use lean_sys::video::fits;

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
            Order::Frame(length) => {
                self.owed = *length as usize;
                *length > 0
            }
            Order::Film { width, height, prefix, .. } => fits(*width, *height) && matches!(prefix, 1 | 2 | 4),
            Order::Draw(of) | Order::Forget(of) => *of <= number,
            _ => true,
        }
    }
}

fn weight(order: &Order) -> usize {
    EACH + match order {
        Order::Data(bytes) | Order::Bytes(bytes) | Order::Packets(bytes) | Order::Packet(bytes) => bytes.len(),
        Order::Film { sps, pps, .. } => sps.iter().chain(pps).map(Vec::len).sum(),
        _ => 0,
    }
}

impl Orders {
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
            tell(u64::from(id) << 32, Down::Decoder(DecoderNews::Ended));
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
fn run(id: u32, what: lean_sys::Decodes, orders: &Arc<Orders>, tell: &Tell) {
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
        assert!(!Check::default().allows(1, &Order::Picture { width: u32::MAX, height: u32::MAX, most: 1, length: 1 }));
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
