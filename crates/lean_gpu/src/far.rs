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
    if let Some(tell) = lock(&CONNECTION).as_ref().and_then(|c| c.list.get(&id)) {
        let _ = tell.send((number, news, file));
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
        let line = {
            let mut connection = lock(&CONNECTION);
            let connection = connection.as_mut()?;
            connection.last = connection.last.checked_add(1)?;
            connection.list.insert(connection.last, tell);
            Line(connection.last)
        };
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
