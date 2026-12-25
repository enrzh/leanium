//! The WebSockets of a page in a process of its own, see `lean_ipc::socket`.
//! The connections are here, with the origin, the cookies and the policies that
//! the browser knows of the document; the page process has only their numbers.
//!
//! What the page says is taken in by the thread that reads from it, which must
//! not wait. A thread for all sockets of the page sends what comes from the
//! network, begun with the first of them. The page is sent about [`WINDOW`]
//! bytes of a socket that it has not read; then the network has to wait.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use lean_ipc::socket::{SocketAct, SocketNews, EACH, MAX_MESSAGE, MAX_PART, WINDOW};
use lean_ipc::still::Down;
use lean_net::{WebSocket, WsBudget, WsEvent};
use lean_shell::security::Documents;

/// Most sockets of a page at once, with its frames in other processes.
const MOST: usize = 64;
/// Most bytes that all of them keep of what is to be sent.
const TOTAL: usize = 64 << 20;

/// Sends to the page, and waits for room. `false` if it is gone.
type Tell = Box<dyn Fn(u64, Down) -> bool + Send>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Wakes the thread that sends. It has a lock of its own: the network rings it
/// from calls that are made under the other one.
#[derive(Default)]
struct Bell {
    /// It was rung, and all is over.
    rung: Mutex<(bool, bool)>,
    news: Condvar,
}

impl Bell {
    fn ring(&self) {
        lock(&self.rung).0 = true;
        self.news.notify_one();
    }

    fn end(&self) {
        lock(&self.rung).1 = true;
        self.news.notify_one();
    }

    /// Waits until it is rung. `false` if all is over.
    fn wait(&self) -> bool {
        let quiet = |r: &mut (bool, bool)| !r.0 && !r.1;
        let mut rung = self.news.wait_while(lock(&self.rung), quiet).unwrap_or_else(PoisonError::into_inner);
        rung.0 = false;
        !rung.1
    }
}

/// The sockets of a page. When this is dropped they are closed.
pub(super) struct Sockets {
    documents: Arc<Documents>,
    count: Arc<AtomicUsize>,
    bell: Arc<Bell>,
    all: Arc<Mutex<All>>,
    /// For what comes in.
    budget: Arc<WsBudget>,
    /// Until the thread has begun.
    tell: Option<Tell>,
}

type All = BTreeMap<u64, Socket>;

/// Counts a socket as long as it is there.
struct Counted(Arc<AtomicUsize>);

impl Counted {
    fn new(count: &Arc<AtomicUsize>) -> Counted {
        count.fetch_add(1, Ordering::AcqRel);
        Counted(count.clone())
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct Socket {
    /// `None` for one that is over.
    _counted: Option<Counted>,
    /// Or why there is none.
    net: Result<WebSocket, String>,
    /// The message that the page has not sent in full.
    part: Vec<u8>,
    binary: bool,
    /// Bytes that may be sent to the page.
    room: usize,
    /// Bytes for the server that have come, and how many of them the page knows
    /// to have left.
    sent: u64,
    told: u64,
    /// The last error of the connection.
    error: String,
}

/// What goes to the page.
enum Out {
    News(SocketNews),
    Message(bool, Vec<u8>),
}

impl Socket {
    fn new(net: Result<WebSocket, String>) -> Socket {
        Socket { _counted: None, net, part: Vec::new(), binary: false, room: WINDOW, sent: 0, told: 0, error: String::new() }
    }

    /// Bytes that are kept for the server.
    fn kept(&self) -> usize {
        self.part.len().saturating_add(self.net.as_ref().map_or(0, WebSocket::buffered_amount))
    }

    /// The next thing to say, and whether it is the last.
    fn next(&mut self) -> Option<(Out, bool)> {
        let net = match &self.net {
            Ok(net) => net,
            Err(why) => return Some((Out::News(SocketNews::Failed(why.clone())), true)),
        };
        // Before a message that may be the answer to what has left.
        let left = self.sent.saturating_sub(self.kept() as u64);
        if left > self.told {
            self.told = left;
            return Some((Out::News(SocketNews::Left(left)), false));
        }
        while self.room > 0 {
            let Some(event) = net.try_recv() else { break };
            let (binary, bytes) = match event {
                WsEvent::Open { protocol, extensions, .. } => {
                    return Some((Out::News(SocketNews::Opened { protocol, extensions }), false));
                }
                WsEvent::Text(text) => (false, text.into_bytes()),
                WsEvent::Binary(bytes) => (true, bytes),
                WsEvent::Error(why) => {
                    self.error = why.to_string();
                    continue;
                }
                WsEvent::Closed { code, reason, was_clean: true } => {
                    return Some((Out::News(SocketNews::Closed { code, reason }), true));
                }
                WsEvent::Closed { .. } => {
                    return Some((Out::News(SocketNews::Failed(std::mem::take(&mut self.error))), true));
                }
            };
            self.room = self.room.saturating_sub(bytes.len().saturating_add(EACH));
            return Some((Out::Message(binary, bytes), false));
        }
        None
    }

    /// Takes a part of a message for the server. An error is one that an honest
    /// page process does not make.
    fn part(&mut self, binary: bool, last: bool, bytes: &[u8]) -> Result<(), &'static str> {
        if !self.part.is_empty() && self.binary != binary {
            return Err("a message of two kinds");
        }
        if self.part.len().saturating_add(bytes.len()) > MAX_MESSAGE {
            return Err("a message that is too long");
        }
        self.binary = binary;
        self.part.extend_from_slice(bytes);
        self.sent = self.sent.saturating_add(bytes.len() as u64);
        if !last {
            return Ok(());
        }
        let whole = std::mem::take(&mut self.part);
        let Ok(net) = &self.net else { return Ok(()) };
        // One that is closed says so by itself, and has nothing left to send.
        let _ = if binary {
            net.send_binary(&whole)
        } else {
            net.send_text(std::str::from_utf8(&whole).map_err(|_| "a text that is none")?)
        };
        Ok(())
    }
}

impl Sockets {
    /// `count` is of all sockets of the page, and `budget` for all of them.
    pub fn new(documents: Arc<Documents>, count: Arc<AtomicUsize>, budget: Arc<WsBudget>, tell: impl Fn(u64, Down) -> bool + Send + 'static) -> Sockets {
        Sockets { documents, count, bell: Arc::default(), all: Arc::default(), budget, tell: Some(Box::new(tell)) }
    }

    /// Does what the page wants. After an error the page process is not to be
    /// listened to any more.
    pub fn act(&mut self, id: u64, act: SocketAct) -> Result<(), String> {
        if let SocketAct::Open { url, protocols, document } = act {
            return self.open(id, &url, protocols, document);
        }
        let mut all = lock(&self.all);
        let others: usize = all.iter().filter(|(&other, _)| other != id).map(|(_, s)| s.kept()).sum();
        // It may have ended while this was on its way.
        let Some(socket) = all.get_mut(&id) else { return Ok(()) };
        match act {
            SocketAct::Open { .. } => {}
            SocketAct::Part { binary, last, bytes } => {
                if others.saturating_add(socket.kept()).saturating_add(bytes.len()) > TOTAL {
                    *socket = Socket::new(Err("more waits to be sent than is allowed".into()));
                } else {
                    socket.part(binary, last, &bytes)?;
                }
            }
            SocketAct::Read(bytes) => socket.room = socket.room.saturating_add(bytes as usize).min(WINDOW),
            SocketAct::Close { code, reason } => {
                if let Ok(net) = &socket.net {
                    if net.close(code, &reason).is_err() {
                        let _ = net.close(None, "");
                    }
                }
            }
            SocketAct::Drop => drop(all.remove(&id)),
        }
        drop(all);
        self.bell.ring();
        Ok(())
    }

    fn open(&mut self, id: u64, url: &str, protocols: Vec<String>, document: u32) -> Result<(), String> {
        if lock(&self.all).contains_key(&id) {
            return Err("a socket that there is already".into());
        }
        if let Some(tell) = self.tell.take() {
            let (all, bell) = (self.all.clone(), self.bell.clone());
            let thread = std::thread::Builder::new().name("page-sockets".into()).stack_size(128 << 10);
            thread.spawn(move || pump(&all, &bell, &tell)).map_err(|e| e.to_string())?;
        }
        let bell = self.bell.clone();
        let net = match self.documents.get(document) {
            // The numbers of those that are over still count for this process.
            _ if self.count.load(Ordering::Acquire).max(lock(&self.all).len()) >= MOST => Err("too many sockets at once".into()),
            None => Err("the document is gone".into()),
            Some(judge) => judge.socket(url, protocols, self.budget.clone(), Arc::new(move || bell.ring())),
        };
        let counted = Some(Counted::new(&self.count));
        lock(&self.all).insert(id, Socket { _counted: counted, ..Socket::new(net) });
        self.bell.ring();
        Ok(())
    }
}

impl Drop for Sockets {
    fn drop(&mut self) {
        lock(&self.all).clear();
        self.bell.end();
    }
}

/// The next thing to say about a socket, beginning after `last`, so that each
/// has its turn.
fn next(all: &mut All, last: u64) -> Option<(u64, Out)> {
    let after: Vec<u64> = all.range(last.saturating_add(1)..).map(|(&id, _)| id).collect();
    let before: Vec<u64> = all.range(..=last).map(|(&id, _)| id).collect();
    for id in after.into_iter().chain(before) {
        if let Some((out, over)) = all.get_mut(&id).and_then(Socket::next) {
            if over {
                all.remove(&id);
            }
            return Some((id, out));
        }
    }
    None
}

/// Sends what there is, until all is over or the page is gone.
fn pump(all: &Mutex<All>, bell: &Bell, tell: &Tell) {
    let mut last = 0;
    while bell.wait() {
        loop {
            // Not under the lock: `tell` waits for the page.
            let Some((id, out)) = next(&mut lock(all), last) else { break };
            last = id;
            if !say(id, out, tell) {
                return;
            }
        }
    }
}

fn say(id: u64, out: Out, tell: &Tell) -> bool {
    let (binary, bytes) = match out {
        Out::News(news) => return tell(id, Down::Socket(news)),
        Out::Message(binary, bytes) => (binary, bytes),
    };
    let part = |last, bytes: &[u8]| tell(id, Down::Socket(SocketNews::Part { binary, last, bytes: bytes.to_vec() }));
    if bytes.is_empty() {
        return part(true, &[]);
    }
    let count = bytes.len().div_ceil(MAX_PART);
    bytes.chunks(MAX_PART).enumerate().all(|(i, piece)| part(i + 1 == count, piece))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none() -> Socket {
        Socket::new(Err("no".into()))
    }

    #[test]
    fn a_message_ends_where_it_must() {
        let mut s = none();
        assert!(s.part(true, false, &[1]).is_ok());
        assert!(s.part(false, true, b"a").is_err());
        let mut s = none();
        let piece = vec![0; MAX_MESSAGE];
        assert!(s.part(true, false, &piece).is_ok());
        assert!(s.part(true, true, &[1]).is_err());
    }

    #[test]
    fn each_socket_has_its_turn() {
        let mut all: All = (1..4).map(|id| (id, none())).collect();
        let mut order = Vec::new();
        let mut last = 1;
        while let Some((id, out)) = next(&mut all, last) {
            assert!(matches!(out, Out::News(SocketNews::Failed(_))));
            order.push(id);
            last = id;
        }
        assert_eq!(order, [2, 3, 1]);
        assert!(all.is_empty());
    }

    #[test]
    fn long_messages_go_out_in_parts() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let to = sent.clone();
        let tell: Tell = Box::new(move |_, down| {
            if let Down::Socket(SocketNews::Part { last, bytes, .. }) = down {
                lock(&to).push((last, bytes.len()));
            }
            true
        });
        assert!(say(1, Out::Message(true, vec![0; MAX_PART + 1]), &tell));
        assert!(say(1, Out::Message(true, Vec::new()), &tell));
        assert_eq!(*lock(&sent), [(false, MAX_PART), (true, 1), (true, 0)]);
    }
}
