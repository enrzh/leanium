//! The browser's end for the contexts of a page in a process of its own.
//!
//! It passes orders on and news back, on a thread of its own: neither the thread that hears the page nor the
//! one that hears `leanium-gpu` ever waits. A page that breaks the rules loses its contexts.

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use lean_ipc::devices::{asked, question};
use lean_ipc::gl::{News, Order, Reply};

use crate::office::Office;
use crate::own::Own;
use crate::{available, cost, MOST};

/// What may wait for the thread. A page in order has less: 8 contexts with 16 MB, and an answer.
const MOST_WAITING: usize = 224 << 20;
const TOTAL_WAITING: usize = 256 << 20;
static TOTAL: AtomicUsize = AtomicUsize::new(0);

enum Item {
    Order(u64, Order),
    News(u32, u64, News, Option<OwnedFd>),
    Refuse(u64),
    Close(u32),
    Flood,
    End,
}

/// Bytes that news count.
fn weight(news: &News) -> usize {
    1024 + match news {
        News::Piece(bytes) => bytes.len(),
        News::Answer(Reply::Text(s) | Reply::Info(s, _, _)) => s.len(),
        News::Answer(Reply::Numbers(v)) => v.len() * 8,
        _ => 0,
    }
}

/// Sends news to the page, with the file that belongs to some. May wait, and says whether the connection is there.
type Tell = Box<dyn Fn(u64, News, Option<OwnedFd>) -> bool + Send>;

struct Queue {
    to: Sender<(Item, Option<Charge>)>,
    waiting: Arc<AtomicUsize>,
    // Separate from payload accounting so shared pressure cannot cause
    // a local flood. Reserve room for opens even during a stream of data.
    refusals: Arc<AtomicUsize>,
    closes: Arc<AtomicUsize>,
    /// The page has sent too much at once.
    flooded: AtomicBool,
}

/// Held through delivery. A failed send or an abandoned receiver drops the charge too.
struct Charge {
    waiting: Arc<AtomicUsize>,
    bytes: usize,
    shared: bool,
}

fn reserve(counter: &AtomicUsize, bytes: usize, limit: usize) -> bool {
    counter.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(bytes).filter(|&n| n <= limit)).is_ok()
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.waiting.fetch_sub(self.bytes, Ordering::Relaxed);
        if self.shared {
            TOTAL.fetch_sub(self.bytes, Ordering::Relaxed);
        }
    }
}

impl Queue {
    fn new(to: Sender<(Item, Option<Charge>)>) -> Self {
        Self {
            to,
            waiting: Arc::default(),
            refusals: Arc::default(),
            closes: Arc::default(),
            flooded: AtomicBool::new(false),
        }
    }

    fn put(&self, item: Item, bytes: usize) {
        self.put_with_limit(item, bytes, TOTAL_WAITING);
    }

    fn put_with_limit(&self, item: Item, bytes: usize, limit: usize) {
        if !self.flooded.load(Ordering::Relaxed) {
            if reserve(&self.waiting, bytes, MOST_WAITING) {
                if reserve(&TOTAL, bytes, limit) {
                    let charge = Charge { waiting: self.waiting.clone(), bytes, shared: true };
                    let _ = self.to.send((item, Some(charge)));
                    return;
                }
                self.waiting.fetch_sub(bytes, Ordering::Relaxed);
            } else if !self.flooded.swap(true, Ordering::Relaxed) {
                let _ = self.to.send((Item::Flood, None));
            }
        }
        // Never block either reader. Keep a small allowance for refusals even
        // when full. A dropped command or reply invalidates only its context.
        let control = match item {
            Item::Order(about, Order::Open { .. }) => Item::Refuse(about),
            _ if self.flooded.load(Ordering::Relaxed) => return,
            Item::Order(about, _) => Item::Close(asked(about).0),
            Item::News(id, number, News::Opened(_) | News::Refused, _) => Item::News(id, number, News::Refused, None),
            Item::News(id, ..) => Item::Close(id),
            _ => return,
        };
        let (control, counter) = if matches!(control, Item::Refuse(_)) {
            // At most MOST opens can wait in far::Line. Allow one more
            // while the preceding refusal is being delivered.
            if !reserve(&self.refusals, 1, MOST + 1) {
                return;
            }
            (control, &self.refusals)
        } else if reserve(&self.closes, 1, 64) {
            (control, &self.closes)
        } else if reserve(&self.closes, 1, 65) {
            // Coalesce a backlog of dropped commands. New opens still work.
            (Item::Flood, &self.closes)
        } else {
            return;
        };
        let charge = Charge { waiting: counter.clone(), bytes: 1, shared: false };
        let _ = self.to.send((control, Some(charge)));
    }
}

/// The contexts of one page. Dropping it closes them.
pub struct Relay {
    site: String,
    /// Until the first context.
    tell: Option<Tell>,
    queue: Option<Arc<Queue>>,
    office: Option<Office>,
}

impl Relay {
    /// For a page of this site, whatever it says itself. Costs nothing until it wants a context.
    pub fn new(site: String, tell: impl Fn(u64, News, Option<OwnedFd>) -> bool + Send + 'static) -> Relay {
        Relay { site, tell: Some(Box::new(tell)), queue: None, office: None }
    }

    #[cfg(test)]
    pub(crate) fn within(mut self, office: Office) -> Relay {
        self.office = Some(office);
        self
    }

    /// An order from the page. Never waits.
    pub fn hear(&mut self, about: u64, order: Order) {
        if self.queue.is_none() {
            // The page did not ask whether it may, or it has asked before.
            if !available() && self.office.is_none() {
                return;
            }
            let Some(tell) = self.tell.take() else { return };
            let (to, items) = mpsc::channel();
            let queue = Arc::new(Queue::new(to));
            let (site, shared) = (self.site.clone(), queue.clone());
            let office = self.office.clone().unwrap_or_else(Office::get);
            let run = move || Desk { office, site, tell, list: HashMap::new(), queue: shared }.run(&items);
            if std::thread::Builder::new().name("webgl page".into()).stack_size(512 << 10).spawn(run).is_err() {
                return;
            }
            self.queue = Some(queue);
        }
        if let Some(queue) = &self.queue {
            let bytes = cost(&order);
            queue.put(Item::Order(about, order), bytes);
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        if let Some(queue) = &self.queue {
            let _ = queue.to.send((Item::End, None));
        }
    }
}

struct Desk {
    office: Office,
    site: String,
    tell: Tell,
    /// By the numbers of the page.
    list: HashMap<u32, Own>,
    queue: Arc<Queue>,
}

impl Desk {
    fn run(mut self, items: &Receiver<(Item, Option<Charge>)>) {
        while let Ok((item, _charge)) = items.recv() {
            let there = match item {
                Item::Refuse(about) => (self.tell)(about, News::Refused, None),
                Item::Close(id) => self.list.remove(&id).is_none() || self.say(id, 0, News::Closed(false), None),
                Item::Flood => {
                    let all = std::mem::take(&mut self.list);
                    for id in all.into_keys() {
                        self.say(id, 0, News::Closed(false), None);
                    }
                    true
                }
                Item::End => return,
                Item::Order(about, Order::Open { .. }) if self.queue.flooded.load(Ordering::Relaxed) => {
                    (self.tell)(about, News::Refused, None)
                }
                _ if self.queue.flooded.load(Ordering::Relaxed) => continue,
                Item::Order(about, order) => self.order(about, order),
                Item::News(id, number, news, file) => {
                    if !self.list.contains_key(&id) {
                        // The last words of one that the page has closed, or lost.
                        continue;
                    }
                    if matches!(news, News::Refused | News::Closed(_)) {
                        self.list.remove(&id);
                    }
                    self.say(id, number, news, file)
                }
            };
            if !there {
                return;
            }
        }
    }

    fn say(&self, id: u32, number: u64, news: News, file: Option<OwnedFd>) -> bool {
        question(id, number).is_some_and(|about| (self.tell)(about, news, file))
    }

    /// False once nobody hears the answers.
    fn order(&mut self, about: u64, order: Order) -> bool {
        let (id, number) = asked(about);
        match order {
            Order::Close => {
                self.list.remove(&id);
                true
            }
            Order::Open { size, look, .. } => {
                if self.list.len() >= MOST || self.list.contains_key(&id) {
                    return self.say(id, number, News::Refused, None);
                }
                let queue = self.queue.clone();
                let tell = Box::new(move |number, news, file| {
                    let bytes = weight(&news);
                    queue.put(Item::News(id, number, news, file), bytes);
                });
                match Own::open(self.office.clone(), size, look, &self.site, number, tell) {
                    Some(own) => {
                        self.list.insert(id, own);
                        true
                    }
                    None => self.say(id, number, News::Refused, None),
                }
            }
            order => match self.list.get_mut(&id).map(|own| own.send(number, order)) {
                Some(Err(_)) => {
                    self.list.remove(&id);
                    self.say(id, number, News::Closed(false), None)
                }
                // One that is gone: the page hears of that.
                Some(Ok(())) | None => true,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_count_the_payload_and_abandoned_items_return_space() {
        let (to, items) = mpsc::channel();
        let queue = Queue::new(to);
        for (reply, size) in [(Reply::Numbers(vec![1.0; 17]), 17 * 8), (Reply::Text("text".into()), 4), (Reply::Info("name".into(), 1, 0), 4)] {
            let news = News::Answer(reply);
            assert_eq!(weight(&news), 1024 + size);
            queue.put(Item::News(1, 2, news, None), 1024 + size);
        }
        assert!(queue.waiting.load(Ordering::Relaxed) > 3072);
        drop(items);
        queue.put(Item::Order(1, Order::Show), 1024);
        assert_eq!(queue.waiting.load(Ordering::Relaxed), 0);
        queue.put(Item::Order(1, Order::Show), MOST_WAITING + 1);
        assert!(queue.flooded.load(Ordering::Relaxed));
        assert_eq!(queue.waiting.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn shared_pressure_refuses_opens_without_disabling_the_page() {
        let (to, items) = mpsc::channel();
        let queue = Queue::new(to);
        let open = || Item::Order(7, Order::Open { size: [1, 1], look: Default::default(), site: 0 });
        for _ in 0..100 {
            queue.put_with_limit(Item::Order(7, Order::Show), 1024, 0);
        }
        for _ in 0..MOST {
            queue.put_with_limit(open(), 1024, 0);
        }
        assert_eq!(queue.closes.load(Ordering::Relaxed), 65);
        for _ in 0..65 {
            drop(items.try_recv().unwrap());
        }
        for _ in 0..MOST {
            assert!(matches!(items.try_recv(), Ok((Item::Refuse(7), _))));
        }
        assert!(!queue.flooded.load(Ordering::Relaxed));
        queue.put(open(), 1024);
        assert!(matches!(items.try_recv(), Ok((Item::Order(7, Order::Open { .. }), _))));
        queue.put_with_limit(open(), 1024, 0);
        queue.put(open(), MOST_WAITING + 1);
        queue.put(open(), 1024);
        queue.to.send((Item::End, None)).unwrap();
        let (send, replies) = mpsc::channel();
        let tell: Tell = Box::new(move |about, news, _| send.send((about, news)).is_ok());
        let desk = Desk { office: Office::get(), site: String::new(), tell, list: HashMap::new(), queue: Arc::new(queue) };
        desk.run(&items);
        assert_eq!(replies.try_iter().collect::<Vec<_>>(), vec![(7, News::Refused); 3]);
    }

    #[test]
    fn a_full_shared_queue_cannot_wrap_or_take_another_charge() {
        let used = AtomicUsize::new(TOTAL_WAITING - 1);
        assert!(reserve(&used, 1, TOTAL_WAITING));
        assert!(!reserve(&used, 1, TOTAL_WAITING));
        assert!(!reserve(&used, usize::MAX, TOTAL_WAITING));
        assert_eq!(used.load(Ordering::Relaxed), TOTAL_WAITING);
    }
}
