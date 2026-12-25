//! The WebSockets of a page and its workers: `lean_js` on one side, `lean_net`
//! on the other. A child of `scripts`.
//!
//! What a page may connect to is decided in [`crate::security`], for one in a
//! process of its own once more by the browser ([`crate::far`]). The network
//! has one thread for all sockets, which rings the [`Bell`](crate::script_host::Bell)
//! of the page when something has arrived; nobody polls. While script has not
//! dealt with [`ENOUGH`] bytes, the page takes no more, the queue of the network
//! fills up and it stops reading.

use super::streams::{ENOUGH, LULL};
use super::*;
use lean_js::{SocketClose, SocketMessage, SocketRequest};
use lean_net::{WsEvent, WsFlushed};

use crate::far::socket::Wire;

/// A captured page is not finished while a socket connects, or while there is
/// something going on, but no longer than this after it was opened: the same as
/// for a `fetch`.
const PATIENCE: Duration = Duration::from_millis(1500);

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
pub(super) struct Sockets(HashMap<u32, Socket>);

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
        self.0.iter().any(|(id, s)| s.paused && js.socket_backlog(*id) < ENOUGH)
    }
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
        let net = page.socket_request(self.orders.client.profile(), &request.url, request.protocols).map(|mut r| {
            r.on_flushed = Some(WsFlushed(Arc::new(move |_| left())));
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
                s.paused = js.socket_backlog(id) >= ENOUGH;
                if s.paused {
                    return true;
                }
                let Some(event) = s.net.try_recv() else { return true };
                any = true;
                s.active = Some(Instant::now());
                match event {
                    WsEvent::Open { protocol, extensions, .. } => js.socket_opened(id, &protocol, &extensions),
                    WsEvent::Text(text) => drop(js.socket_message(id, SocketMessage::Text(text))),
                    WsEvent::Binary(bytes) => drop(js.socket_message(id, SocketMessage::Binary(bytes))),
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
