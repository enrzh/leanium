//! The connection: a Unix socket without a name.
//!
//! Whoever sends never waits, as in the browser that may be the thread of the
//! window. A message goes into one of two queues, and a thread writes them. One
//! that is urgent passes pieces of files that wait, so at most one piece is
//! before it. If the other end does not read, its queues fill up: then pieces
//! are refused, and once there is no room for urgent messages either, or
//! nothing was read for a while, the connection ends.
//!
//! The receiving end belongs to a thread that does nothing but wait on it.

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::net::Shutdown;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use zeroize::Zeroize;

use crate::frame::{encode, Envelope, Frames, Lane, Message};
use crate::wire::Fault;

/// Time between two looks whether a wait is to go on.
const LOOK: Duration = Duration::from_millis(50);
/// Bytes that may wait, urgent and others.
const ROOM: (usize, usize) = (8 << 20, 4 << 20);
/// What each message counts on top.
const EACH: usize = 64;
/// Bytes read at once.
const READ: usize = 32 << 10;
/// So long after the last message the room for long ones goes: a browser has one of these for
/// each process.
const CALM: Duration = Duration::from_secs(1);
/// Most open files that wait for their messages.
const MAX_WAITING: usize = 2 * lean_sys::MAX_HANDLES;

/// Why a message was not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendError {
    /// The message breaks its own rule.
    Fault(Fault),
    /// Too much is waiting. For an urgent message this ends the connection.
    Full,
    /// The connection is over.
    Closed,
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SendError::Fault(fault) => write!(f, "cannot be sent: {fault}"),
            SendError::Full => f.write_str("the other end does not read"),
            SendError::Closed => f.write_str("the connection is closed"),
        }
    }
}

impl std::error::Error for SendError {}

/// Why there are no more messages.
#[derive(Debug)]
pub enum LinkError {
    /// The other end has sent something wrong.
    Fault(Fault),
    /// The other end is gone.
    Gone,
    /// It took too long.
    Late,
    /// The other end could not begin, and says why.
    Refused(String),
    /// The system has an error.
    Io(io::Error),
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LinkError::Fault(fault) => fault.fmt(f),
            LinkError::Gone => f.write_str("the other end is gone"),
            LinkError::Late => f.write_str("the other end took too long"),
            LinkError::Refused(why) => write!(f, "the other end could not begin: {why}"),
            LinkError::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for LinkError {}

impl LinkError {
    /// The same once more, for whoever asks again.
    fn again(&self) -> LinkError {
        match self {
            LinkError::Fault(fault) => LinkError::Fault(*fault),
            LinkError::Gone => LinkError::Gone,
            LinkError::Late => LinkError::Late,
            LinkError::Refused(why) => LinkError::Refused(why.clone()),
            LinkError::Io(error) => LinkError::Io(error.raw_os_error().map_or(error.kind().into(), io::Error::from_raw_os_error)),
        }
    }
}

impl From<Fault> for LinkError {
    fn from(fault: Fault) -> Self {
        LinkError::Fault(fault)
    }
}

impl From<io::Error> for LinkError {
    fn from(error: io::Error) -> Self {
        LinkError::Io(error)
    }
}

struct Packet {
    bytes: Vec<u8>,
    handles: Vec<OwnedFd>,
    /// What it is about, if only the last such one matters.
    latest: Option<u64>,
    /// There is a password in it.
    secret: bool,
}

impl Drop for Packet {
    fn drop(&mut self) {
        if self.secret {
            self.bytes.zeroize();
        }
    }
}

impl Packet {
    fn cost(&self) -> usize {
        self.bytes.len() + EACH
    }
}

#[derive(Default)]
struct Queue {
    urgent: VecDeque<Packet>,
    bulk: VecDeque<Packet>,
    /// What waits in both.
    waiting: (usize, usize),
    /// A message is being written.
    busy: bool,
    /// Nobody will send any more; what is there still goes out.
    last: bool,
    /// Nothing goes out any more.
    over: bool,
}

struct Shared {
    socket: UnixStream,
    queue: Mutex<Queue>,
    news: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn close(&self) {
        *self.lock() = Queue { over: true, last: true, ..Queue::default() };
        self.news.notify_all();
        // Wakes the thread that reads, and the one at the other end. It fails
        // if that is gone already.
        let _ = self.socket.shutdown(Shutdown::Both);
    }

    /// The next message to write; `None` at the end.
    fn next(&self) -> Option<Packet> {
        let mut q = self.lock();
        if std::mem::take(&mut q.busy) {
            // For `flush`.
            self.news.notify_all();
        }
        loop {
            if let Some(p) = q.urgent.pop_front() {
                q.waiting.0 -= p.cost();
                q.busy = true;
                return Some(p);
            }
            if let Some(p) = q.bulk.pop_front() {
                q.waiting.1 -= p.cost();
                q.busy = true;
                return Some(p);
            }
            if q.last {
                return None;
            }
            q = self.news.wait(q).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn write(&self) {
        while let Some(p) = self.next() {
            let (mut bytes, mut handles) = (&p.bytes[..], &p.handles[..]);
            while !bytes.is_empty() {
                match lean_sys::send_with_handles(self.socket.as_fd(), bytes, handles) {
                    Ok(n) if n > 0 => {
                        bytes = bytes.get(n..).unwrap_or_default();
                        handles = &[];
                    }
                    // Also if nothing was read for too long.
                    _ => return self.close(),
                }
            }
        }
        let _ = self.socket.shutdown(Shutdown::Write);
    }
}

/// Tells the writing thread that the last [`Port`] is gone.
struct Alive(Arc<Shared>);

impl Drop for Alive {
    fn drop(&mut self) {
        self.0.lock().last = true;
        self.0.news.notify_all();
    }
}

/// The sending end. When the last copy is dropped, what waits is still sent, and
/// then the other end hears that there is no more.
#[derive(Clone)]
pub struct Port(Arc<Alive>);

impl fmt::Debug for Port {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Port")
    }
}

impl Port {
    /// Sends a message about something. Never waits.
    pub fn send<M: Message>(&self, about: u64, message: &M) -> Result<(), SendError> {
        self.send_with(about, message, Vec::new())
    }

    /// The same with open files, as many as the rule of the message says.
    pub fn send_with<M: Message>(&self, about: u64, message: &M, handles: Vec<OwnedFd>) -> Result<(), SendError> {
        self.put(about, message, handles, None)
    }

    /// The same for something of which only the last word matters, all of it in each
    /// message: if one about the same that was sent like this still waits, this one
    /// takes its place. So they do not pile up however often they change. It has to be
    /// one kind of message, and an urgent one.
    pub fn send_latest<M: Message>(&self, about: u64, message: &M) -> Result<(), SendError> {
        self.put(about, message, Vec::new(), Some(about))
    }

    fn put<M: Message>(&self, about: u64, message: &M, handles: Vec<OwnedFd>, latest: Option<u64>) -> Result<(), SendError> {
        let (bytes, lane) = encode(about, message, handles.len()).map_err(SendError::Fault)?;
        let shared = &self.0 .0;
        let packet = Packet { bytes, handles, latest, secret: message.is_secret() };
        let cost = packet.cost();
        let mut q = shared.lock();
        if q.over {
            return Err(SendError::Closed);
        }
        let before = latest.and_then(|_| q.urgent.iter().position(|p| p.latest == latest));
        let old = before.and_then(|at| q.urgent.get(at)).map_or(0, Packet::cost);
        match lane {
            Lane::Urgent if q.waiting.0 - old + cost > ROOM.0 => {
                drop(q);
                shared.close();
                return Err(SendError::Full);
            }
            Lane::Bulk if q.waiting.1 + cost > ROOM.1 => return Err(SendError::Full),
            Lane::Urgent => {
                q.waiting.0 = q.waiting.0 - old + cost;
                match before.and_then(|at| q.urgent.get_mut(at)) {
                    Some(place) => *place = packet,
                    None => q.urgent.push_back(packet),
                }
            }
            Lane::Bulk => {
                q.waiting.1 += cost;
                q.bulk.push_back(packet);
            }
        }
        drop(q);
        shared.news.notify_all();
        Ok(())
    }

    /// Waits until everything is written, for a helper that is about to end.
    /// Returns whether it was.
    pub fn flush(&self, patience: Duration) -> bool {
        let shared = &self.0 .0;
        let waits = |q: &mut Queue| !q.over && (q.busy || !q.urgent.is_empty() || !q.bulk.is_empty());
        let wait = shared.news.wait_timeout_while(shared.lock(), patience, waits);
        let (q, late) = wait.unwrap_or_else(PoisonError::into_inner);
        !late.timed_out() && !q.over
    }

    /// Ends the connection in both directions. What waits is lost, and the
    /// [`Receiver`]s of both ends hear of it.
    pub fn close(&self) {
        self.0 .0.close();
    }
}

/// The receiving end.
#[derive(Debug)]
pub struct Receiver {
    socket: UnixStream,
    frames: Frames,
    buffer: Box<[u8]>,
    /// There is a time limit on the socket.
    limited: bool,
    /// It is only [`CALM`], after which nothing is late.
    calms: bool,
    /// What has ended it.
    failed: Option<LinkError>,
}

/// Makes a connection of one end of a pair of sockets. If the other end reads
/// nothing for `patience` while there is something to send, it ends.
pub fn connect(socket: UnixStream, patience: Duration) -> io::Result<(Port, Receiver)> {
    socket.set_nonblocking(false)?;
    unless_gone(socket.set_write_timeout(Some(patience)))?;
    let receiver = Receiver {
        socket: socket.try_clone()?,
        frames: Frames::default(),
        buffer: vec![0; READ].into(),
        limited: true,
        calms: false,
        failed: None,
    };
    let shared = Arc::new(Shared { socket, queue: Mutex::default(), news: Condvar::new() });
    let port = Port(Arc::new(Alive(shared.clone())));
    let thread = std::thread::Builder::new().name("ipc".into()).stack_size(64 << 10);
    thread.spawn(move || shared.write())?;
    Ok((port, receiver))
}

/// macOS refuses to change a socket whose other end is closed. Nothing waits on
/// such a one, and what was sent before can still be read.
fn unless_gone(set: io::Result<()>) -> io::Result<()> {
    set.or_else(|e| if e.kind() == io::ErrorKind::InvalidInput { Ok(()) } else { Err(e) })
}

impl Receiver {
    /// Waits for the next message. `None` if the other end has closed the
    /// connection properly, between two messages. Any error closes the
    /// connection, also for the [`Port`], and from then on only that error comes.
    pub fn next<M: Message>(&mut self) -> Result<Option<Envelope<M>>, LinkError> {
        self.next_until(None)
    }

    /// The same, but [`LinkError::Late`] if there is none by then, however busy
    /// the other end looks. That is an error like any other: this is for a
    /// greeting, not for looking whether something is there.
    pub fn next_until<M: Message>(&mut self, end: Option<Instant>) -> Result<Option<Envelope<M>>, LinkError> {
        if let Some(error) = &self.failed {
            return Err(error.again());
        }
        let next = self.read(end);
        if let Err(error) = &next {
            self.failed = Some(error.again());
            // Open files that have come go with these.
            self.frames = Frames::default();
            // Fails if the other end is gone.
            let _ = self.socket.shutdown(Shutdown::Both);
        }
        next
    }

    /// The same as [`next_until`](Self::next_until), but `go_on` is asked
    /// every now and then, and once it says no, this is late too.
    pub fn next_while<M: Message>(&mut self, end: Instant, mut go_on: impl FnMut() -> bool) -> Result<Option<Envelope<M>>, LinkError> {
        loop {
            let now = Instant::now();
            if self.failed.is_some() || now >= end || !go_on() {
                // As the end of time, which ends the connection.
                return self.next_until(Some(now));
            }
            // A wait that is late leaves what has come of a message in place.
            match self.read(Some(end.min(now + LOOK))) {
                Err(LinkError::Late) => {}
                Err(error) => {
                    self.failed = Some(error.again());
                    self.frames = Frames::default();
                    let _ = self.socket.shutdown(Shutdown::Both);
                    return Err(error);
                }
                message => return message,
            }
        }
    }

    fn read<M: Message>(&mut self, end: Option<Instant>) -> Result<Option<Envelope<M>>, LinkError> {
        loop {
            if let Some(message) = self.frames.next::<M>()? {
                if message.message.is_secret() {
                    self.buffer.zeroize();
                }
                return Ok(Some(message));
            }
            if end.is_some() || self.limited || self.frames.is_large() {
                let left = end.map(|end| end.saturating_duration_since(Instant::now()));
                if left.is_some_and(|left| left.is_zero()) {
                    return Err(LinkError::Late);
                }
                // Asked for once, not with each message: `calms` stays until it is over.
                let calms = left.is_none() && self.frames.is_large();
                if !(calms && self.calms) {
                    unless_gone(self.socket.set_read_timeout(left.or(calms.then_some(CALM))))?;
                }
                (self.limited, self.calms) = (left.is_some() || calms, calms);
            }
            let mut handles = Vec::new();
            let read = match lean_sys::receive_with_handles(self.socket.as_fd(), &mut self.buffer, &mut handles) {
                Ok(read) => read,
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                    if self.calms && self.frames.shrink() {
                        continue;
                    }
                    return Err(LinkError::Late);
                }
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => 0,
                Err(e) => return Err(e.into()),
            };
            if read == 0 {
                return if self.frames.is_empty() { Ok(None) } else { Err(Fault::Short.into()) };
            }
            if self.frames.waiting_handles() + handles.len() > MAX_WAITING {
                return Err(Fault::Handles.into());
            }
            self.frames.push(self.buffer.get(..read).unwrap_or_default(), &mut handles);
        }
    }
}
