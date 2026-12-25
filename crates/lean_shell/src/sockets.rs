//! The WebSockets of a page and its workers: `lean_js` on one side, `lean_net`
//! on the other. A child of `scripts`.
//!
//! What a page may connect to is decided in [`crate::security`], for one in a
//! process of its own once more by the browser ([`crate::far`]). The network
//! has one thread for all sockets, which rings the [`Bell`](crate::script_host::Bell)
//! of the page when something has arrived; nobody polls. While script has not
//! dealt with [`ENOUGH`] bytes, the page takes no more, the queue of the network
//! fills up and it stops reading. All sockets of a page share one
//! [`WsBudget`], those in frames of other sites another one, and at [`ALL`] bytes those that script is behind with wait.

use super::streams::{ENOUGH, LULL};
use super::*;
use lean_js::{SocketClose, SocketMessage, SocketRequest};
use lean_net::{WsBudget, WsEvent, WsFlushed};

use crate::far::socket::Wire;

/// A captured page is not finished while a socket connects, or while there is
/// something going on, but no longer than this after it was opened: the same as
/// for a `fetch`.
const PATIENCE: Duration = Duration::from_millis(1500);

/// When script has not dealt with so much of all sockets of a document, those
/// that it has something of take no more.
const ALL: usize = 8 << 20;

/// What script wants done, in order.
pub(crate) enum SocketOrder {
    Open(SocketRequest),
    Send(u32, SocketMessage),
    Close(u32, Option<u16>, String),
    Drop(u32),
}

struct Socket {
    net: Wire,
    made: Instant,
    /// When something was sent or received last; `None` while connecting.
    active: Option<Instant>,
    /// Sizes of the messages that have not left yet, and their sum.
    unsent: VecDeque<usize>,
    unsent_bytes: usize,
    /// Why it has failed. The end of it is still to come.
    error: Option<String>,
    /// Stopped taking messages because script is behind.
    paused: bool,
}

#[derive(Default)]
pub(super) struct Sockets(HashMap<u32, Socket>, Option<Arc<WsBudget>>);

impl Sockets {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether a captured page is not finished because of a socket.
    pub fn awaited(&self) -> bool {
        self.0.values().any(|s| s.made.elapsed() < PATIENCE && s.active.is_none_or(|at| at.elapsed() < LULL))
    }

    /// Whether script has caught up, so that there is more for it.
    pub fn has_room(&self, js: &Js) -> bool {
        let all = self.backlog(js);
        self.0.iter().any(|(id, s)| s.paused && !is_behind(js.socket_backlog(*id), all))
    }

    /// What script has not dealt with yet, of all sockets.
    fn backlog(&self, js: &Js) -> usize {
        self.0.keys().map(|id| js.socket_backlog(*id)).fold(0, usize::saturating_add)
    }

    /// The room of the page in the network. Its frames share it, but for those of
    /// other sites, which have one for all of them.
    fn budget(&mut self, foreign: bool) -> Arc<WsBudget> {
        let new = || if foreign { WsBudget::of_frames(lean_sys::current_job()) } else { WsBudget::of_page(lean_sys::current_job()) };
        self.1.get_or_insert_with(new).clone()
    }
}

/// Whether script has so much of a socket, or of all of them, that this one has
/// to wait. One that it has nothing of goes on, whatever becomes of the others.
fn is_behind(own: usize, all: usize) -> bool {
    own >= ENOUGH || own > 0 && all >= ALL
}

impl Driver {
    /// Does what script has asked for.
    pub(super) fn obey_sockets(&mut self) {
        let orders = std::mem::take(&mut self.services.borrow_mut().sockets);
        for order in orders {
            match order {
                SocketOrder::Open(request) => self.open_socket(request),
                SocketOrder::Send(id, message) => {
                    let Some(s) = self.sockets.0.get_mut(&id) else { continue };
                    let sent = match &message {
                        SocketMessage::Text(text) => s.net.send_text(text),
                        SocketMessage::Binary(bytes) => s.net.send_binary(bytes),
                    };
                    if sent == Err(lean_net::WsSendError::QueueFull) {
                        self.sockets.0.remove(&id);
                        self.js.socket_failed(id, "more waits to be sent than is allowed");
                        continue;
                    }
                    // Script is not told of what comes after the end.
                    s.unsent.push_back(message.len());
                    s.unsent_bytes += message.len();
                    s.active = Some(Instant::now());
                }
                SocketOrder::Close(id, code, reason) => {
                    if let Some(s) = self.sockets.0.get(&id) {
                        if s.net.close(code, &reason).is_err() {
                            let _ = s.net.close(None, "");
                        }
                    }
                }
                SocketOrder::Drop(id) => drop(self.sockets.0.remove(&id)),
            }
        }
    }

    fn open_socket(&mut self, request: SocketRequest) {
        let page = self.rules_of(request.worker.as_ref());
        let bell = self.services.borrow().bell.clone();
        let wake = Arc::new(move || bell.ring());
        // `bufferedAmount` falls when something has left.
        let left = wake.clone();
        let budget = self.sockets.budget(self.security.is_third_party());
        let net = page.socket_request(self.orders.client.profile(), &request.url, request.protocols).map(|mut r| {
            r.on_flushed = Some(WsFlushed(Arc::new(move |_| left())));
            r.budget = Some(budget);
            r
        });
        let net = net.and_then(|r| Wire::open(&self.orders.client, &page, r, wake));
        match net {
            Ok(net) => {
                let (unsent, unsent_bytes) = (VecDeque::new(), 0);
                let new = Socket { net, made: Instant::now(), active: None, unsent, unsent_bytes, error: None, paused: false };
                self.sockets.0.insert(request.id, new);
            }
            Err(why) => self.js.socket_failed(request.id, &why),
        }
    }

    /// Tells script what has arrived. That only queues tasks. Returns whether
    /// there was anything.
    pub(super) fn read_sockets(&mut self) -> bool {
        let mut any = false;
        let js = &mut self.js;
        let mut all = self.sockets.backlog(js);
        self.sockets.0.retain(|&id, s| {
            let left = s.net.buffered_amount();
            let mut sent = 0;
            while s.unsent.front().is_some_and(|first| s.unsent_bytes - first >= left) {
                s.unsent_bytes -= s.unsent.pop_front().unwrap_or(0);
                sent += 1;
            }
            if sent > 0 {
                js.socket_sent(id, sent);
            }
            loop {
                let own = js.socket_backlog(id);
                s.paused = is_behind(own, all);
                if s.paused {
                    return true;
                }
                let Some(event) = s.net.try_recv() else { return true };
                any = true;
                s.active = Some(Instant::now());
                match event {
                    WsEvent::Open { protocol, extensions, .. } => js.socket_opened(id, &protocol, &extensions),
                    WsEvent::Text(text) => {
                        let now = js.socket_message(id, SocketMessage::Text(text));
                        all = all.saturating_add(now.saturating_sub(own));
                    }
                    WsEvent::Binary(bytes) => {
                        let now = js.socket_message(id, SocketMessage::Binary(bytes));
                        all = all.saturating_add(now.saturating_sub(own));
                    }
                    WsEvent::Error(e) => s.error = Some(e.to_string()),
                    WsEvent::Closed { code, reason, was_clean } => {
                        match s.error.take() {
                            Some(why) => js.socket_failed(id, &why),
                            None if !was_clean => js.socket_failed(id, "the connection was lost"),
                            None => js.socket_closed(id, SocketClose { code: Some(code).filter(|c| *c != 1005), reason }),
                        }
                        return false;
                    }
                }
            }
        });
        any
    }

    /// Ends all connections of a page that is frozen. Script hears of it when
    /// the page goes on.
    pub(super) fn end_sockets(&mut self) {
        for (id, _) in self.sockets.0.drain() {
            self.js.socket_failed(id, "the page was frozen");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_socket_waits_for_script_but_not_for_the_others() {
        assert!(!is_behind(ENOUGH - 1, ENOUGH) && is_behind(ENOUGH, ENOUGH));
        assert!(is_behind(1, ALL) && !is_behind(0, ALL) && !is_behind(1, ALL - 1));
    }
}
