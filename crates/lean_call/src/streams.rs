//! Servers that pass on (TURN) and are reached by TCP or TLS, for networks that let no UDP out. The fenced process may
//! open no such connection, so the browser has them, and passes bytes on without a look: what the server says is
//! read behind the fence. How a connection is made is for whoever has the rest of the network ([`Dial`]).
//!
//! A server is dialled when the first packet for it comes, by a thread of its own, which ends with the connection of the page.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::IpAddr;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use crate::words::{Order, MAX_PART, MAX_SERVERS};

/// Packets that wait for a server. More are lost, as on any network.
const WAITING: usize = 256;
/// Most servers of one connection that are ever dialled.
const MAX_OPEN: usize = 2 * MAX_SERVERS;
/// Reads before anything else has its turn.
const AT_ONCE: usize = 16;
/// How soon it is tried again to send what the server did not take, and how long nothing is waited for at most.
const SOON: Duration = Duration::from_millis(5);
const LONG: Duration = Duration::from_secs(3600);

/// A connection to a server. Nothing here waits.
pub trait Stream: Send {
    /// What has come; empty if nothing has. `None` if it is over.
    fn read(&mut self) -> Option<Vec<u8>>;
    /// Sends this and what waits, as far as that is taken. A packet for which there is no room is left out as a whole. `false` if
    /// it is over.
    fn send(&mut self, bytes: &[u8]) -> bool;
    /// Whether something waits to be sent.
    fn is_waiting(&self) -> bool;
    /// Can be read when something has come.
    fn file(&self) -> BorrowedFd<'_>;
}

/// Connects to a host and port, with TLS or without. May take as long as it takes.
pub type Dial = Arc<dyn Fn(&str, u16, bool) -> Option<Box<dyn Stream>> + Send + Sync>;

/// Whether a page may have something sent to this address.
pub type Allows = Arc<dyn Fn(IpAddr) -> bool + Send + Sync>;

/// Where a server is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    pub host: String,
    pub port: u16,
    pub tls: bool,
}

enum State {
    Named(Place),
    Open(SyncSender<Vec<u8>>, UnixStream),
}

/// Those of one connection of a page.
#[derive(Default)]
pub(crate) struct Streams {
    pub dial: OnceLock<Dial>,
    pub allows: OnceLock<Allows>,
    all: Mutex<(u32, BTreeMap<u32, State>)>,
}

/// Passes something on to the fenced process, and waits for room. `false` if it is gone.
type Back = Box<dyn Fn(Order) -> bool + Send>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Streams {
    /// The address policy of the document, for both servers and peers.
    pub(crate) fn may_reach(&self, ip: IpAddr) -> bool {
        self.allows.get().is_none_or(|allows| allows(ip))
    }

    /// Other servers are named: those that nothing was sent to are forgotten.
    pub fn renew(&self) {
        lock(&self.all).1.retain(|_, state| matches!(state, State::Open(..)));
    }

    /// The number for a server; `None` if it cannot be reached.
    pub fn name(&self, place: Place) -> Option<u32> {
        let (last, all) = &mut *lock(&self.all);
        if self.dial.get().is_none() || all.len() >= MAX_OPEN {
            return None;
        }
        *last = last.checked_add(1)?;
        all.insert(*last, State::Named(place));
        Some(*last)
    }

    /// A packet for a server.
    pub fn send(&self, number: u32, bytes: Vec<u8>, back: impl FnOnce() -> Back) {
        let all = &mut lock(&self.all).1;
        let (Some(state), Some(dial)) = (all.get_mut(&number), self.dial.get()) else { return };
        if let State::Named(place) = state {
            let Ok((wake, bell)) = UnixStream::pair() else { return };
            if wake.set_nonblocking(true).is_err() || bell.set_nonblocking(true).is_err() {
                return;
            }
            let (to, packets) = sync_channel(WAITING);
            let (place, dial, back) = (place.clone(), dial.clone(), back());
            let run = lean_sys::same_job(move || {
                carry(&dial, &place, number, &packets, bell, &back);
                // It may be over because nobody listens any more.
                back(Order::StreamOver(number));
            });
            if std::thread::Builder::new().name("call-stream".into()).stack_size(512 << 10).spawn(run).is_err() {
                return;
            }
            *state = State::Open(to, wake);
        }
        if let State::Open(to, wake) = state {
            if to.try_send(bytes).is_ok() {
                // One byte that is not read yet is as good as two.
                let _ = wake.write(&[1]);
            }
        }
    }
}

/// Carries bytes both ways until one side is gone.
fn carry(dial: &Dial, place: &Place, number: u32, packets: &Receiver<Vec<u8>>, mut bell: UnixStream, back: &Back) -> Option<()> {
    let mut stream = dial(&place.host, place.port, place.tls)?;
    loop {
        loop {
            match packets.try_recv() {
                Ok(bytes) => stream.send(&bytes).then_some(())?,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return None,
            }
        }
        if stream.is_waiting() {
            stream.send(&[]).then_some(())?;
        }
        let patience = if stream.is_waiting() { SOON } else { LONG };
        let ready = lean_sys::wait_readable(&[bell.as_fd(), stream.file()], patience).ok()?;
        if ready.first() == Some(&true) {
            let mut bytes = [0; 256];
            match bell.read(&mut bytes) {
                Ok(0) => return None,
                Err(e) if !matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) => return None,
                _ => {}
            }
        }
        if ready.get(1) == Some(&true) {
            for _ in 0..AT_ONCE {
                let bytes = stream.read()?;
                if bytes.is_empty() {
                    break;
                }
                bytes.chunks(MAX_PART).all(|part| back(Order::Stream(number, part.to_vec()))).then_some(())?;
            }
        }
    }
}
