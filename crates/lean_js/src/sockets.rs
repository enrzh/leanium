//! `WebSocket`: what happens between script and the host that has the
//! connections.
//!
//! What the host brings waits here, as bytes, until its task runs; the host
//! sees how much that is and can stop reading. What script sends counts until
//! the host says that it is gone (`bufferedAmount`). Workers have no host of
//! their own: the page passes on both directions, and the bytes on the way to
//! a worker count as well.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crate::bindings::{Args, Ret, Scope, Natives};
use crate::event_loop::Call;
use crate::ffi;
use crate::host::FetchWorker;
use crate::state::Shared;
use crate::strings::{js_name, js_str, to_text};
use crate::workers::Order;

/// `new WebSocket()`, for [`JsHost::open_socket`](crate::JsHost::open_socket).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SocketRequest {
    /// Identifies the connection from now on.
    pub id: u32,
    /// The absolute URL, with the scheme `ws` or `wss` and without a fragment.
    pub url: String,
    /// The subprotocols that script speaks, the best first; valid tokens
    /// without repetition. For `Sec-WebSocket-Protocol`.
    pub protocols: Vec<String>,
    /// The worker that asks, or `None` if it is the page itself. Its origin is
    /// the one for the `Origin` header.
    pub worker: Option<FetchWorker>,
}

/// One message on a WebSocket, in either direction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SocketMessage {
    /// A text frame.
    Text(String),
    /// A binary frame.
    Binary(Vec<u8>),
}

impl SocketMessage {
    /// The length of its payload.
    pub fn len(&self) -> usize {
        match self {
            SocketMessage::Text(text) => text.len(),
            SocketMessage::Binary(bytes) => bytes.len(),
        }
    }

    /// What it counts for while it waits for script.
    pub fn cost(&self) -> usize {
        self.len().saturating_add(OVERHEAD)
    }

    /// Whether the payload is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// How a WebSocket was closed, for
/// [`JsRuntime::socket_closed`](crate::JsRuntime::socket_closed).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SocketClose {
    /// The code in the close frame of the server; without one, script sees
    /// 1005.
    pub code: Option<u16>,
    /// The reason in it.
    pub reason: String,
}

/// What the host reports of a connection.
#[derive(Debug)]
pub enum SocketEvent {
    /// It is there.
    Opened {
        /// The subprotocol that the server has chosen.
        protocol: String,
        /// The extensions in use.
        extensions: String,
    },
    /// Something has arrived.
    Message(SocketMessage),
    /// The server has closed it.
    Closed(SocketClose),
    /// It never was there, or broke off.
    Failed(String),
    /// So many messages have left.
    Sent(usize),
}

impl SocketEvent {
    /// Whether nothing can follow.
    pub fn is_last(&self) -> bool {
        matches!(self, SocketEvent::Closed(_) | SocketEvent::Failed(_))
    }
}

/// What a worker wants done.
#[derive(Debug)]
pub enum SocketOrder {
    /// A new connection.
    Open(SocketRequest),
    /// A message on the one with this number.
    Send(u32, SocketMessage),
    /// `close()`, with the code and the reason of script.
    Close(u32, Option<u16>, String),
    /// Nobody wants to hear of it any more.
    Drop(u32),
}

/// Bytes that count as waiting for script while this exists.
#[derive(Debug)]
pub(crate) struct Ticket(Arc<AtomicUsize>, usize);

impl Ticket {
    pub fn new(waiting: &Arc<AtomicUsize>, bytes: usize) -> Ticket {
        waiting.fetch_add(bytes, Ordering::Relaxed);
        Ticket(waiting.clone(), bytes)
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.0.fetch_sub(self.1, Ordering::Relaxed);
    }
}

/// So much counts for a message besides its payload.
const OVERHEAD: usize = 64;
/// Messages that may wait to be sent, of any size.
const MOST_UNSENT: usize = 1 << 18;

/// A connection of the page or worker this runtime runs.
#[derive(Default)]
struct Socket {
    events: VecDeque<(SocketEvent, Option<Ticket>)>,
    waiting: Arc<AtomicUsize>,
    /// The sizes of messages that the host has not sent yet, and their sum.
    unsent: VecDeque<usize>,
    unsent_bytes: usize,
    /// The last event is there, nothing can follow.
    over: bool,
}

/// A connection of a worker.
struct Passed {
    worker: u32,
    /// The worker's number for it.
    own: u32,
    waiting: Arc<AtomicUsize>,
}

/// The connections of a document.
#[derive(Default)]
pub(crate) struct Sockets {
    own: HashMap<u32, Socket>,
    passed: HashMap<u32, Passed>,
    last: u32,
}

impl Sockets {
    pub fn len(&self) -> usize {
        self.own.len() + self.passed.len()
    }

    fn next(&mut self) -> u32 {
        self.last = self.last % (u32::MAX - 1) + 1;
        self.last
    }

    /// Bytes that wait for script to take them.
    pub fn waiting(&self, id: u32) -> usize {
        let waiting = match self.passed.get(&id) {
            Some(passed) => Some(&passed.waiting),
            None => self.own.get(&id).map(|socket| &socket.waiting),
        };
        waiting.map_or(0, |bytes| bytes.load(Ordering::Relaxed))
    }
}

// ----- from the host -----

/// Takes what the host says. Unknown numbers are ignored.
pub(crate) fn on_event(shared: &Shared, id: u32, mut event: SocketEvent) {
    let limits = &shared.limits;
    let mut ticket = None;
    if let SocketEvent::Message(message) = &event {
        let sockets = shared.sockets.borrow();
        let waiting = match (sockets.passed.get(&id), sockets.own.get(&id)) {
            (Some(passed), _) => passed.waiting.clone(),
            (None, Some(socket)) if !socket.over => socket.waiting.clone(),
            _ => return,
        };
        let size = message.len() + OVERHEAD;
        let before = waiting.load(Ordering::Relaxed);
        ticket = Some(Ticket::new(&waiting, size));
        let refused = if message.len() > limits.socket_message {
            Some("a message is too long")
        } else if before > 0 && before.saturating_add(size) > limits.socket_queue {
            Some("too many messages wait for script")
        } else {
            None
        };
        drop(sockets);
        if let Some(why) = refused {
            ticket = None;
            event = SocketEvent::Failed(why.to_owned());
            shared.host.borrow_mut().drop_socket(id);
        }
    }
    let to_worker = {
        let sockets = &mut *shared.sockets.borrow_mut();
        let to = sockets.passed.get(&id).map(|p| (p.worker, p.own));
        if event.is_last() {
            sockets.passed.remove(&id);
        }
        to
    };
    match to_worker {
        Some((worker, own)) => {
            let order = Order::Socket(own, event, ticket);
            shared.workers.borrow().send(worker, order);
        }
        None => accept(shared, id, event, ticket),
    }
}

/// Queues an event for the script of this runtime.
pub(crate) fn accept(shared: &Shared, id: u32, event: SocketEvent, ticket: Option<Ticket>) {
    {
        let sockets = &mut *shared.sockets.borrow_mut();
        let Some(socket) = sockets.own.get_mut(&id).filter(|socket| !socket.over) else {
            return;
        };
        if let SocketEvent::Sent(count) = event {
            for _ in 0..count.min(socket.unsent.len()) {
                socket.unsent_bytes -= socket.unsent.pop_front().unwrap_or(0);
            }
            return;
        }
        socket.over = event.is_last();
        socket.events.push_back((event, ticket));
    }
    let hook = shared.state.borrow().hooks.socket.clone();
    if let Some(function) = hook {
        let args = Vec::new();
        let queues = &mut *shared.queues.borrow_mut();
        queues.tasks.push_back(Call { function, args, from: None });
        queues.sockets.push_back(id);
    }
}

// ----- from workers -----

/// Does what a worker wants.
pub(crate) fn on_order(shared: &Shared, worker: u32, order: SocketOrder) {
    let find = |own: u32| {
        let sockets = shared.sockets.borrow();
        let mut all = sockets.passed.iter();
        all.find(|(_, p)| p.worker == worker && p.own == own)
            .map(|(&id, _)| id)
    };
    match order {
        SocketOrder::Open(mut request) => {
            let own = request.id;
            let opaque = request.worker.as_ref().is_some_and(FetchWorker::is_opaque);
            let answer = if shared.sockets.borrow().len() >= shared.limits.sockets {
                Err(TOO_MANY.to_owned())
            } else if opaque && !shared.host.borrow_mut().knows_worker_origins() {
                // It would connect with the origin and the cookies of the page.
                Err("not allowed for a worker without an origin".to_owned())
            } else {
                {
                    let sockets = &mut *shared.sockets.borrow_mut();
                    request.id = sockets.next();
                    let waiting = Arc::default();
                    let passed = Passed {
                        worker,
                        own,
                        waiting,
                    };
                    sockets.passed.insert(request.id, passed);
                }
                let id = request.id;
                let answer = shared.host.borrow_mut().open_socket(request);
                if answer.is_err() {
                    shared.sockets.borrow_mut().passed.remove(&id);
                }
                answer
            };
            if let Err(why) = answer {
                let order = Order::Socket(own, SocketEvent::Failed(why), None);
                shared.workers.borrow().send(worker, order);
            }
        }
        SocketOrder::Send(own, message) => {
            if let Some(id) = find(own) {
                shared.host.borrow_mut().send_socket(id, message);
            }
        }
        SocketOrder::Close(own, code, reason) => {
            if let Some(id) = find(own) {
                shared.host.borrow_mut().close_socket(id, code, &reason);
            }
        }
        SocketOrder::Drop(own) => {
            if let Some(id) = find(own) {
                shared.sockets.borrow_mut().passed.remove(&id);
                shared.host.borrow_mut().drop_socket(id);
            }
        }
    }
}

const TOO_MANY: &str = "the page has too many connections";

/// Drops the connections of a worker that has ended.
pub(crate) fn worker_ended(shared: &Shared, worker: u32) {
    let mut ids = Vec::new();
    shared.sockets.borrow_mut().passed.retain(|&id, passed| {
        let keep = passed.worker != worker;
        if !keep {
            ids.push(id);
        }
        keep
    });
    for id in ids {
        shared.host.borrow_mut().drop_socket(id);
    }
}

/// Drops all connections, as the document goes away.
pub(crate) fn end_all(shared: &Shared) {
    let ids: Vec<u32> = {
        let sockets = &mut *shared.sockets.borrow_mut();
        let own = sockets.own.drain().filter(|(_, socket)| !socket.over);
        let own: Vec<u32> = own.map(|(id, _)| id).collect();
        own.into_iter()
            .chain(sockets.passed.drain().map(|(id, _)| id))
            .collect()
    };
    for id in ids {
        shared.host.borrow_mut().drop_socket(id);
    }
}

// ----- natives -----

/// Adds the functions of this module to the object only the prelude sees.
pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    macro_rules! add {
        ($($name:literal: $f:expr,)*) => {$(crate::bindings::add_native(s, natives, $name, $f);)*};
    }
    add! {
        "openSocket": open,
        "sendSocket": send,
        "closeSocket": close,
        "socketEvent": next_event,
        "unsent": unsent,
    }
}

fn id_arg(scope: &v8::PinScope, args: &Args) -> u32 {
    args.get(0).uint32_value(scope).unwrap_or(0)
}

/// `openSocket(url, protocols)`: a number, or a string that says why not.
fn open(scope: Scope, args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    let Some(url) = to_text(scope, args.get(0)) else {
        return;
    };
    let mut protocols = Vec::new();
    if let Ok(list) = v8::Local::<v8::Array>::try_from(args.get(1)) {
        for i in 0..crate::bindings::list_length(list) {
            let item = list.get_index(scope, i);
            protocols.extend(item.and_then(|item| to_text(scope, item)));
        }
    }
    let id = {
        let sockets = &mut *shared.sockets.borrow_mut();
        if sockets.len() >= shared.limits.sockets {
            return rv.set(js_name(scope, TOO_MANY).into());
        }
        let id = sockets.next();
        sockets.own.insert(id, Socket::default());
        id
    };
    let request = SocketRequest {
        id,
        url,
        protocols,
        worker: None,
    };
    let answer = shared.host.borrow_mut().open_socket(request);
    match answer {
        Ok(()) => rv.set_uint32(id),
        Err(why) => {
            shared.sockets.borrow_mut().own.remove(&id);
            rv.set(js_str(scope, &why).into());
        }
    }
}

/// `sendSocket(id, data)`: the size of a string or of an array of bytes, which
/// is sent if the connection exists.
fn send(scope: Scope, args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    let id = id_arg(scope, &args);
    let data = args.get(1);
    let message = match v8::Local::<v8::ArrayBufferView>::try_from(data) {
        Ok(view) => {
            let mut bytes = vec![0; view.byte_length()];
            view.copy_contents(&mut bytes);
            SocketMessage::Binary(bytes)
        }
        Err(_) => match to_text(scope, data) {
            Some(text) => SocketMessage::Text(text),
            None => return,
        },
    };
    let size = message.len();
    rv.set_double(size as f64);
    let fits = {
        let sockets = &mut *shared.sockets.borrow_mut();
        let Some(socket) = sockets.own.get_mut(&id).filter(|socket| !socket.over) else {
            return;
        };
        let fits = size <= shared.limits.socket_message
            && socket.unsent.len() < MOST_UNSENT
            && (socket.unsent_bytes == 0
                || socket.unsent_bytes.saturating_add(size) <= shared.limits.socket_queue);
        socket.unsent.push_back(size);
        socket.unsent_bytes += size;
        fits
    };
    if fits {
        shared.host.borrow_mut().send_socket(id, message);
    } else {
        // As the standard has it: what does not fit ends the connection.
        shared.host.borrow_mut().drop_socket(id);
        let why = "too much data waits to be sent".to_owned();
        accept(shared, id, SocketEvent::Failed(why), None);
    }
}

/// `closeSocket(id, opened, code, reason)`
fn close(scope: Scope, args: Args, _rv: Ret) {
    let shared = ffi::shared(scope);
    let id = id_arg(scope, &args);
    let known = shared.sockets.borrow().own.get(&id).map(|s| s.over);
    if known != Some(false) {
        return;
    }
    if !args.get(1).is_true() {
        shared.host.borrow_mut().drop_socket(id);
        let why = "it was closed before it was established".to_owned();
        return accept(shared, id, SocketEvent::Failed(why), None);
    }
    let code = Some(args.get(2)).filter(|code| code.is_number());
    let code = code.and_then(|code| code.uint32_value(scope));
    let code = code.and_then(|code| u16::try_from(code).ok());
    let reason = to_text(scope, args.get(3)).unwrap_or_default();
    shared.host.borrow_mut().close_socket(id, code, &reason);
}

/// `unsent(id)`: the bytes that wait to be sent.
fn unsent(scope: Scope, args: Args, mut rv: Ret) {
    let id = id_arg(scope, &args);
    let sockets = ffi::shared(scope).sockets.borrow();
    let bytes = sockets.own.get(&id).map_or(0, |s| s.unsent_bytes);
    rv.set_double(bytes as f64);
}

/// `socketEvent()`: what the task that runs is about, as
/// `[id, kind, ...]`: 0 opened, with protocol and extensions; 1 a message; 2
/// closed, with unsent bytes, code and reason; 3 failed, with unsent bytes and
/// why.
fn next_event(scope: Scope, _args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    let Some(id) = shared.queues.borrow_mut().sockets.pop_front() else {
        return;
    };
    let (event, unsent) = {
        let sockets = &mut *shared.sockets.borrow_mut();
        let Some(socket) = sockets.own.get_mut(&id) else {
            return;
        };
        let Some((event, _ticket)) = socket.events.pop_front() else {
            return;
        };
        let unsent = socket.unsent_bytes as f64;
        if event.is_last() {
            sockets.own.remove(&id);
        }
        (event, unsent)
    };
    let kind = |n| v8::Integer::new(scope, n).into();
    let mut list: Vec<v8::Local<v8::Value>> =
        vec![v8::Integer::new_from_unsigned(scope, id).into()];
    match event {
        SocketEvent::Opened {
            protocol,
            extensions,
        } => list.extend([
            kind(0),
            js_str(scope, &protocol).into(),
            js_str(scope, &extensions).into(),
        ]),
        SocketEvent::Message(message) => {
            list.push(kind(1));
            list.push(match message {
                SocketMessage::Text(text) => js_str(scope, &text).into(),
                SocketMessage::Binary(bytes) => match crate::web::byte_array(scope, bytes) {
                    Some(bytes) => bytes.into(),
                    None => return,
                },
            });
        }
        SocketEvent::Closed(SocketClose { code, reason }) => list.extend([
            kind(2),
            v8::Number::new(scope, unsent).into(),
            v8::Integer::new(scope, code.unwrap_or(1005).into()).into(),
            js_str(scope, &reason).into(),
        ]),
        SocketEvent::Failed(why) => list.extend([
            kind(3),
            v8::Number::new(scope, unsent).into(),
            js_str(scope, &why).into(),
        ]),
        SocketEvent::Sent(_) => return,
    }
    rv.set(v8::Array::new_with_elements(scope, &list).into());
}
