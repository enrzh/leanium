//! Per-request control that has to reach the transports: cancelling a blocked read from another
//! thread, and early hints (`103`) that arrive before the final head.
//!
//! A fetch runs on its calling thread from the first byte written to the last byte read, so the
//! request's control state is kept in a thread-local for that time ([`Scope`]); the transports
//! (`conn.rs`) look at it where they block. No `unsafe`, no polling: [`CancelHandle::cancel`]
//! shuts down the sockets the request is using (a blocked `read` returns at once) and wakes the
//! HTTP/2 reader.

use std::cell::RefCell;
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

type Hook = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Hooks {
    list: Vec<Hook>,
    /// The fetch is over; late hooks and a late `cancel` do nothing (the connection may be idle
    /// in the pool by now and must not be touched).
    finished: bool,
}

struct CancelState {
    flag: AtomicBool,
    hooks: Mutex<Hooks>,
}

/// Cancels one fetch from another thread. Put a clone into [`Request::cancel`](crate::Request::cancel),
/// keep one, and call [`cancel`](Self::cancel) when the fetch is no longer wanted.
///
/// The blocked fetch ends within a few milliseconds with [`NetError::Cancelled`](crate::NetError::Cancelled)
/// (also while it waits for the response head or for the next piece of a quiet stream), the
/// connection is closed and its place in the connection limits is free again. Cancelling a fetch that
/// has finished does nothing. A handle serves one fetch; make a new one for the next.
#[derive(Clone)]
pub struct CancelHandle {
    st: Arc<CancelState>,
}

impl std::fmt::Debug for CancelHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CancelHandle({})", self.is_cancelled())
    }
}

impl Default for CancelHandle {
    fn default() -> Self {
        Self::new()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl CancelHandle {
    /// A fresh handle.
    pub fn new() -> CancelHandle {
        CancelHandle { st: Arc::new(CancelState { flag: AtomicBool::new(false), hooks: Mutex::new(Hooks::default()) }) }
    }

    /// Cancels the fetch this handle was given to. Returns at once; may be called from any thread,
    /// any number of times.
    pub fn cancel(&self) {
        self.st.flag.store(true, Ordering::SeqCst);
        let hooks = std::mem::take(&mut lock(&self.st.hooks).list);
        for h in hooks {
            h();
        }
    }

    /// Has `then` called when this is cancelled, at once if it is already: for who waits for
    /// something else than the network. Not after the fetch has ended.
    pub fn on_cancel(&self, then: impl FnOnce() + Send + 'static) {
        self.st.on_cancel(Box::new(then));
    }

    /// Whether [`cancel`](Self::cancel) was called.
    pub fn is_cancelled(&self) -> bool {
        self.st.flag.load(Ordering::SeqCst)
    }
}

impl CancelState {
    /// Runs `h` when the fetch is cancelled (at once if it already was).
    fn on_cancel(&self, h: Hook) {
        let mut g = lock(&self.hooks);
        if g.finished {
            return;
        }
        if self.flag.load(Ordering::SeqCst) {
            drop(g);
            h();
        } else {
            g.list.push(h);
        }
    }
}

/// Called with the header fields of each `103 Early Hints` response (names lower case), on the
/// thread that carries the fetch (HTTP/1.1: the caller's thread; HTTP/2: the `lean-h2` thread).
/// Keep it quick; it must not call back into the same client's fetch on that thread.
#[derive(Clone)]
pub struct EarlyHints(pub Arc<dyn Fn(&[(String, String)]) + Send + Sync>);

impl std::fmt::Debug for EarlyHints {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EarlyHints")
    }
}

/// Where we are in the response of the HTTP/1.1 request in flight.
#[derive(PartialEq)]
enum Scan {
    /// No request written yet, or the final head has begun.
    Off,
    Heads,
}

struct Ctl {
    id: u64,
    cancel: Option<Arc<CancelState>>,
    hints: Option<EarlyHints>,
    scan: Scan,
    acc: Vec<u8>,
    /// `103` heads reported for this fetch (a server that sends thousands is not listened to).
    reported: u8,
}

thread_local! {
    static CTL: RefCell<Option<Ctl>> = const { RefCell::new(None) };
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Keeps the request's control state in place for the current thread; restores the previous one
/// (fetches can nest, a callback may fetch) and ends the cancel registration when dropped.
pub(crate) struct Scope {
    prev: Option<Ctl>,
    cancel: Option<Arc<CancelState>>,
}

impl Scope {
    pub(crate) fn enter(cancel: Option<&CancelHandle>, hints: Option<&EarlyHints>) -> Option<Scope> {
        if cancel.is_none() && hints.is_none() {
            return None;
        }
        let st = cancel.map(|c| c.st.clone());
        let ctl = Ctl { id: NEXT_ID.fetch_add(1, Ordering::Relaxed), cancel: st.clone(), hints: hints.cloned(), scan: Scan::Off, acc: Vec::new(), reported: 0 };
        let prev = CTL.with(|c| c.borrow_mut().replace(ctl));
        Some(Scope { prev, cancel: st })
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        if let Some(st) = &self.cancel {
            let mut g = lock(&st.hooks);
            g.finished = true;
            g.list.clear();
        }
        let prev = self.prev.take();
        CTL.with(|c| *c.borrow_mut() = prev);
    }
}

/// Whether the current thread's fetch was cancelled.
pub(crate) fn cancelled() -> bool {
    CTL.with(|c| c.borrow().as_ref().and_then(|x| x.cancel.as_ref()).is_some_and(|s| s.flag.load(Ordering::SeqCst)))
}

/// Whether anything is registered for this thread (a cheap test for the transports).
pub(crate) fn active() -> bool {
    CTL.with(|c| c.borrow().is_some())
}

/// Called by the socket transport before it blocks: makes sure `cancel()` will shut this socket
/// down. `seen` remembers the registration (one per socket and fetch).
pub(crate) fn watch_socket(stream: &TcpStream, seen: &mut u64) {
    let reg = CTL.with(|c| {
        let c = c.borrow();
        let x = c.as_ref()?;
        if x.id == *seen {
            return None;
        }
        *seen = x.id;
        x.cancel.clone()
    });
    if let Some(st) = reg {
        if let Ok(s) = stream.try_clone() {
            st.on_cancel(Box::new(move || {
                let _ = s.shutdown(Shutdown::Both);
            }));
        }
    }
}

/// The cancel state of this thread's fetch as a hook registrar for the HTTP/2 side.
pub(crate) fn on_cancel(h: impl FnOnce() + Send + 'static) {
    let st = CTL.with(|c| c.borrow().as_ref().and_then(|x| x.cancel.clone()));
    if let Some(st) = st {
        st.on_cancel(Box::new(h));
    }
}

/// The early-hints callback of this thread's fetch.
pub(crate) fn hints() -> Option<EarlyHints> {
    CTL.with(|c| c.borrow().as_ref().and_then(|x| x.hints.clone()))
}

/// A request was written on an HTTP/1.1 connection: its response starts with the next bytes read.
pub(crate) fn request_written() {
    CTL.with(|c| {
        if let Some(x) = c.borrow_mut().as_mut().filter(|x| x.hints.is_some()) {
            x.scan = Scan::Heads;
            x.acc.clear();
            x.reported = 0;
        }
    });
}

const SCAN_MAX: usize = 16 * 1024;
/// `103` responses reported per request; the rest are skipped.
const MAX_HINTS: u8 = 8;

/// Plain bytes of the response, as they arrive. Looks for `1xx` heads in front of the final one
/// and tells the callback about each `103`.
pub(crate) fn response_bytes(new: &[u8]) {
    let (hints, found) = CTL.with(|c| {
        let mut c = c.borrow_mut();
        let Some(x) = c.as_mut().filter(|x| x.scan == Scan::Heads) else { return (None, Vec::new()) };
        x.acc.extend_from_slice(new);
        let mut found: Vec<Vec<(String, String)>> = Vec::new();
        loop {
            if x.acc.len() < 12 {
                break;
            }
            if !x.acc.starts_with(b"HTTP/1.") {
                x.scan = Scan::Off;
                break;
            }
            let status = std::str::from_utf8(&x.acc[9..12]).ok().and_then(|s| s.parse::<u16>().ok()).unwrap_or(0);
            if !(100..200).contains(&status) || status == 101 {
                x.scan = Scan::Off; // the final head (or an upgrade): nothing more to find
                break;
            }
            let Some(end) = x.acc.windows(4).position(|w| w == b"\r\n\r\n") else {
                if x.acc.len() > SCAN_MAX {
                    x.scan = Scan::Off;
                }
                break;
            };
            if status == 103 {
                let text = String::from_utf8_lossy(&x.acc[..end]).into_owned();
                let headers = text
                    .split("\r\n")
                    .skip(1)
                    .filter_map(|l| l.split_once(':'))
                    .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
                    .take(64)
                    .collect();
                x.reported = x.reported.saturating_add(1);
                if x.reported <= MAX_HINTS {
                    found.push(headers);
                }
            }
            x.acc.drain(..end + 4);
            if x.reported == u8::MAX {
                x.scan = Scan::Off;
                break;
            }
        }
        if x.scan == Scan::Off {
            x.acc = Vec::new();
        }
        (x.hints.clone(), found)
    });
    if let Some(h) = hints {
        for f in &found {
            (h.0)(f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interim_heads_are_found_across_chunks_and_the_final_head_stops_the_scan() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        let hints = EarlyHints(Arc::new(move |h: &[(String, String)]| s2.lock().unwrap().push(h.to_vec())));
        let _scope = Scope::enter(None, Some(&hints)).unwrap();
        request_written();
        let wire = b"HTTP/1.1 103 Early Hints\r\nLink: </a.css>; rel=preload; as=style\r\n\r\nHTTP/1.1 103 Early Hints\r\nLink: </b.js>; rel=preload\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
        for c in wire.chunks(7) {
            response_bytes(c);
        }
        let got = seen.lock().unwrap().clone();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], vec![("link".to_string(), "</a.css>; rel=preload; as=style".to_string())]);
        // After the final head nothing is scanned: a body that looks like a 103 is only a body.
        request_written();
        response_bytes(b"HTTP/1.1 200 OK\r\n\r\nHTTP/1.1 103 X\r\nLink: </c>\r\n\r\n");
        assert_eq!(seen.lock().unwrap().len(), 2);
    }
}
