//! The way of a page process to the browser, which knows more: the other end is [`relay`](crate::relay).

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use lean_ipc::devices::{asked, question};
use lean_ipc::gl::{Look, News, Order};

use crate::context::Told;
use crate::lock;

type Talk = Arc<dyn Fn(u64, Order) -> bool + Send + Sync>;

struct Connection {
    send: Talk,
    list: HashMap<u32, Sender<Told>>,
    /// Number of the last context.
    last: u32,
}

static CONNECTION: Mutex<Option<Connection>> = Mutex::new(None);

impl Connection {
    fn register(&mut self, tell: Sender<Told>) -> Option<u32> {
        // Count pending opens too. Workers and frames share the page's
        // allowance, and the relay reserves a refusal for every opener.
        if self.list.len() >= crate::MOST {
            return None;
        }
        self.last = self.last.checked_add(1)?;
        self.list.insert(self.last, tell);
        Some(self.last)
    }

    fn deliver(&mut self, id: u32, told: Told) {
        let closed = matches!(told.1, News::Closed(_) | News::Refused);
        if let Some(tell) = self.list.get(&id) {
            let _ = tell.send(told);
        }
        if closed {
            self.list.remove(&id);
        }
    }
}

/// From now on contexts of this process are with the browser. `send` waits for room, and says whether the connection is there.
pub fn connect(send: impl Fn(u64, Order) -> bool + Send + Sync + 'static) {
    *lock(&CONNECTION) = Some(Connection { send: Arc::new(send), list: HashMap::new(), last: 0 });
}

pub(crate) fn is_connected() -> bool {
    lock(&CONNECTION).is_some()
}

/// News from the browser, with the file that came with them.
pub fn hear(about: u64, news: News, file: Option<OwnedFd>) {
    let (id, number) = asked(about);
    if let Some(connection) = lock(&CONNECTION).as_mut() {
        connection.deliver(id, (number, news, file));
    }
}

/// The browser is gone, and all contexts with it.
pub fn close() {
    if let Some(connection) = &mut *lock(&CONNECTION) {
        connection.list.clear();
        connection.send = Arc::new(|_, _| false);
    }
}

/// A context.
pub(crate) struct Line(u32);

impl Line {
    pub fn open(size: [u32; 2], look: Look, number: u64, tell: Sender<Told>) -> Option<Line> {
        let line = Line(lock(&CONNECTION).as_mut()?.register(tell)?);
        // The browser puts in the site.
        line.send(number, Order::Open { size, look, site: 0 }).then_some(line)
    }

    pub fn send(&self, number: u64, order: Order) -> bool {
        let Some(about) = question(self.0, number) else { return false };
        let Some(send) = lock(&CONNECTION).as_ref().map(|c| c.send.clone()) else { return false };
        send(about, order)
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        // It needs no number: nothing comes after it.
        self.send(u32::MAX.into(), Order::Close);
        if let Some(connection) = &mut *lock(&CONNECTION) {
            connection.list.remove(&self.0);
        }
    }
}

#[test]
fn pending_opens_fit_the_refusal_queue_and_return_their_slots() {
    let mut c = Connection { send: Arc::new(|_, _| true), list: HashMap::new(), last: 0 };
    let (to, from) = std::sync::mpsc::channel();
    for _ in 0..crate::MOST {
        assert!(c.register(to.clone()).is_some());
    }
    for (id, news) in [(1, News::Refused), (2, News::Closed(false))] {
        assert!(c.register(to.clone()).is_none());
        c.deliver(id, (1, news.clone(), None));
        assert_eq!(from.try_recv().unwrap().1, news);
        assert!(c.register(to.clone()).is_some());
    }
}
