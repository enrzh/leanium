//! WebSockets, here or at the browser: [`Wire`] is used like the
//! [`WebSocket`] of `lean_net`.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lean_ipc::socket::{SocketAct, SocketNews, EACH, MAX_MESSAGE, MAX_PART, MAX_PROTOCOL, MAX_PROTOCOLS};
use lean_ipc::still::Up;
use lean_ipc::want::MAX_URL;
use lean_net::{Client, NetError, WebSocket, WsCloseError, WsEvent, WsRequest, WsSendError, WsWake};

use super::Line;
use crate::security::{document_of, PageSecurity};

/// A connection of a page.
pub(crate) enum Wire {
    Own(WebSocket),
    Far(FarSocket),
}

impl Wire {
    /// Connects, as `page` has allowed it. `wake` is called when something has
    /// arrived.
    pub fn open(client: &Client, page: &PageSecurity, request: WsRequest, wake: WsWake) -> Result<Wire, String> {
        match super::line() {
            Some(line) => FarSocket::open(line, page, request, wake).map(Wire::Far),
            None => client.websocket(request, Some(wake)).map(Wire::Own).map_err(|e| e.to_string()),
        }
    }

    pub fn send_text(&self, text: &str) -> Result<(), WsSendError> {
        match self {
            Wire::Own(s) => s.send_text(text),
            Wire::Far(s) => s.send(false, text.as_bytes()),
        }
    }

    pub fn send_binary(&self, data: &[u8]) -> Result<(), WsSendError> {
        match self {
            Wire::Own(s) => s.send_binary(data),
            Wire::Far(s) => s.send(true, data),
        }
    }

    pub fn close(&self, code: Option<u16>, reason: &str) -> Result<(), WsCloseError> {
        match self {
            Wire::Own(s) => s.close(code, reason),
            Wire::Far(s) => {
                s.say(SocketAct::Close { code, reason: reason.to_owned() });
                Ok(())
            }
        }
    }

    /// Bytes that have not left yet.
    pub fn buffered_amount(&self) -> usize {
        match self {
            Wire::Own(s) => s.buffered_amount(),
            Wire::Far(s) => lock(&s.inner.state).buffered(),
        }
    }

    pub fn try_recv(&self) -> Option<WsEvent> {
        match self {
            Wire::Own(s) => s.try_recv(),
            Wire::Far(s) => s.try_recv(),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A connection that the browser has.
pub(crate) struct FarSocket {
    line: &'static Line,
    id: u64,
    inner: Arc<Inner>,
}

struct Inner {
    state: Mutex<State>,
    wake: WsWake,
}

#[derive(Default)]
struct State {
    events: VecDeque<WsEvent>,
    /// The message that has not arrived in full.
    part: Vec<u8>,
    open: bool,
    over: bool,
    /// Bytes that were sent, and how many of them have left the browser.
    sent: u64,
    left: u64,
}

impl State {
    fn buffered(&self) -> usize {
        usize::try_from(self.sent.saturating_sub(self.left)).unwrap_or(usize::MAX)
    }
}

/// Those that are open, by the number that the browser knows them by.
static ALL: Mutex<BTreeMap<u64, Arc<Inner>>> = Mutex::new(BTreeMap::new());

impl FarSocket {
    fn open(line: &'static Line, page: &PageSecurity, request: WsRequest, wake: WsWake) -> Result<FarSocket, String> {
        static LAST: AtomicU64 = AtomicU64::new(0);
        let document = document_of(page).ok_or("documents of another origin cannot connect yet")?;
        // The browser ends the connection for what is longer than it takes.
        let long = request.protocols.len() > MAX_PROTOCOLS || request.protocols.iter().any(|p| p.len() > MAX_PROTOCOL);
        if long || request.url.len() > MAX_URL {
            return Err("the request is too large to be sent from here".into());
        }
        let id = LAST.fetch_add(1, Ordering::Relaxed) + 1;
        let inner = Arc::new(Inner { state: Mutex::default(), wake });
        // Before the answer can come.
        lock(&ALL).insert(id, inner.clone());
        let socket = FarSocket { line, id, inner };
        let open = SocketAct::Open { url: request.url, protocols: request.protocols, document };
        if !socket.say(open) {
            return Err("the browser is gone".into());
        }
        Ok(socket)
    }

    fn say(&self, act: SocketAct) -> bool {
        self.line.send(self.id, Up::Socket(act))
    }

    fn send(&self, binary: bool, data: &[u8]) -> Result<(), WsSendError> {
        {
            let mut state = lock(&self.inner.state);
            if state.over {
                return Err(WsSendError::Closed);
            }
            if !state.open {
                return Err(WsSendError::NotOpen);
            }
            if state.buffered().saturating_add(data.len()) > MAX_MESSAGE {
                return Err(WsSendError::QueueFull);
            }
            state.sent += data.len() as u64;
        }
        // Not under the lock: this may wait, and the thread that reads takes it.
        if data.is_empty() {
            self.say(SocketAct::Part { binary, last: true, bytes: Vec::new() });
        }
        let mut parts = data.chunks(MAX_PART).peekable();
        while let Some(part) = parts.next() {
            let last = parts.peek().is_none();
            if !self.say(SocketAct::Part { binary, last, bytes: part.to_vec() }) {
                return Err(WsSendError::Closed);
            }
        }
        Ok(())
    }

    fn try_recv(&self) -> Option<WsEvent> {
        let event = lock(&self.inner.state).events.pop_front()?;
        let size = match &event {
            WsEvent::Text(text) => text.len(),
            WsEvent::Binary(bytes) => bytes.len(),
            _ => return Some(event),
        };
        self.say(SocketAct::Read(u32::try_from(size.saturating_add(EACH)).unwrap_or(u32::MAX)));
        Some(event)
    }
}

impl Drop for FarSocket {
    fn drop(&mut self) {
        // The browser has forgotten one that is over.
        if lock(&ALL).remove(&self.id).is_some() {
            self.say(SocketAct::Drop);
        }
    }
}

/// Takes what the browser says about a socket.
pub(super) fn hear(id: u64, news: SocketNews) {
    let over = matches!(news, SocketNews::Failed(_) | SocketNews::Closed { .. });
    let inner = {
        let mut all = lock(&ALL);
        if over { all.remove(&id) } else { all.get(&id).cloned() }
    };
    // Script may have let go of it.
    let Some(inner) = inner else { return };
    let mut state = lock(&inner.state);
    state.over |= over;
    match news {
        SocketNews::Opened { protocol, extensions } => {
            state.open = true;
            state.events.push_back(WsEvent::Open { protocol, extensions, url: String::new() });
        }
        SocketNews::Part { binary, last, bytes } => {
            state.part.extend_from_slice(&bytes);
            if !last {
                return;
            }
            let whole = std::mem::take(&mut state.part);
            state.events.push_back(match binary {
                true => WsEvent::Binary(whole),
                false => WsEvent::Text(String::from_utf8_lossy(&whole).into_owned()),
            });
        }
        // Whoever has sent something looks how much is left.
        SocketNews::Left(left) => state.left = state.left.max(left),
        SocketNews::Failed(why) => {
            state.events.push_back(WsEvent::Error(NetError::Connect(why)));
            state.events.push_back(WsEvent::Closed { code: 1006, reason: String::new(), was_clean: false });
        }
        SocketNews::Closed { code, reason } => {
            state.events.push_back(WsEvent::Closed { code, reason, was_clean: true });
        }
    }
    drop(state);
    (inner.wake)();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_browser_says_arrives_in_order() {
        let rung = Arc::new(AtomicU64::new(0));
        let bell = rung.clone();
        let wake: WsWake = Arc::new(move || {
            bell.fetch_add(1, Ordering::Relaxed);
        });
        let inner = Arc::new(Inner { state: Mutex::default(), wake });
        let id = u64::MAX;
        lock(&ALL).insert(id, inner.clone());
        hear(id, SocketNews::Opened { protocol: "p".into(), extensions: String::new() });
        // A letter of three bytes, cut in the middle.
        hear(id, SocketNews::Part { binary: false, last: false, bytes: vec![0xe2, 0x82] });
        assert_eq!(rung.load(Ordering::Relaxed), 1);
        hear(id, SocketNews::Part { binary: false, last: true, bytes: vec![0xac] });
        hear(id, SocketNews::Closed { code: 1000, reason: "r".into() });
        // Nobody is there any more.
        hear(id, SocketNews::Failed("late".into()));
        assert_eq!(rung.load(Ordering::Relaxed), 3);
        let state = lock(&inner.state);
        assert!(state.open && state.over);
        assert_eq!(state.events, [
            WsEvent::Open { protocol: "p".into(), extensions: String::new(), url: String::new() },
            WsEvent::Text("€".into()),
            WsEvent::Closed { code: 1000, reason: "r".into(), was_clean: true },
        ]);
    }
}
