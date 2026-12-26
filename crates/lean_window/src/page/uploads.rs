//! Bodies of requests that a page process hands over in pieces, as the browser sees them.
//! The thread that makes the request asks for the next piece when the network has taken the
//! last one, so there is never more than one piece of a body here, and a slow server costs
//! nothing. The other end is in `outbox`.
//!
//! A body can be read again from its beginning, as the process keeps all of it until the
//! request has ended: for a redirect, for a service worker that has not answered, and for a
//! connection that is tried again. There is one reader at a time. The thread that makes the
//! request is the only one that reads, and it lets go of a reader before it opens the next,
//! also where the network tries again by itself (`h2conn` of `lean_net`).
//!
//! The process may say anything in a piece, as the body is its own. It may not send one
//! that nobody has asked for, nor another length. One that does not answer is waited for only for a while.

use std::collections::HashMap;
use std::io::{self, Read};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lean_ipc::want::MAX_PART;
use lean_net::CancelHandle;
use lean_shell::security::Upload;

/// How long a process may take for a piece. A thread of its own answers there, so its
/// scripts do not count.
const PATIENCE: Duration = Duration::from_secs(30);
/// How often it is looked whether the request is still wanted.
const LOOK: Duration = Duration::from_millis(100);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct State {
    /// Bytes that were asked for, 0 if none are.
    asked: usize,
    piece: Option<Vec<u8>>,
    /// Nothing more comes, or it is not known any more to what a piece belongs.
    over: bool,
}

#[derive(Default)]
struct OneUpload {
    state: Mutex<State>,
    news: Condvar,
}

/// Those of one process, by the number of the request; `None` once it is gone.
pub(super) struct Uploads(Mutex<Option<HashMap<u64, Arc<OneUpload>>>>);

impl Default for Uploads {
    fn default() -> Uploads {
        Uploads(Mutex::new(Some(HashMap::new())))
    }
}

/// Ends it when it is dropped. What comes later is not looked at.
pub(super) struct Open(Arc<Uploads>, u64);

impl Drop for Open {
    fn drop(&mut self) {
        let one = lock(&self.0 .0).as_mut().and_then(|all| all.remove(&self.1));
        if let Some(one) = one {
            one.end();
        }
    }
}

impl OneUpload {
    fn end(&self) {
        lock(&self.state).over = true;
        self.news.notify_all();
    }

    /// Asks for bytes and waits for them.
    fn fetch(&self, length: usize, ask: impl FnOnce() -> bool, cancel: &CancelHandle) -> io::Result<Vec<u8>> {
        let gone = || io::Error::new(io::ErrorKind::ConnectionAborted, "the page has not sent it");
        {
            let mut state = lock(&self.state);
            if state.over || state.asked > 0 {
                return Err(gone());
            }
            state.asked = length;
        }
        let end = Instant::now() + PATIENCE;
        let sent = ask();
        let mut state = lock(&self.state);
        loop {
            if let Some(piece) = state.piece.take() {
                return Ok(piece);
            }
            if !sent || state.over || cancel.is_cancelled() || Instant::now() >= end {
                // The piece may still come, and would be taken for the next one.
                state.over = true;
                return Err(gone());
            }
            state = self.news.wait_timeout(state, LOOK).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

impl Uploads {
    /// A body of `length` bytes comes with this request. `ask` tells the process which bytes
    /// are wanted, from where and how many; it returns `false` if that is gone. `None` if the
    /// process is, or uses the number twice.
    pub fn open(self: &Arc<Self>, number: u64, length: u32, cancel: &CancelHandle, ask: impl Fn(u32, u32) -> bool + Send + Sync + 'static) -> Option<(Upload, Open)> {
        let one = Arc::<OneUpload>::default();
        match lock(&self.0).as_mut() {
            Some(all) if !all.contains_key(&number) => all.insert(number, one.clone()),
            _ => return None,
        };
        let (ask, cancel) = (Arc::new(ask), cancel.clone());
        let upload = Upload::new(length, move || {
            let from = Pieces { one: one.clone(), ask: ask.clone(), cancel: cancel.clone(), next: 0, length, piece: io::Cursor::default() };
            Ok(Box::new(from))
        });
        Some((upload, Open(self.clone(), number)))
    }

    /// Takes in a piece. Never waits.
    ///
    /// # Errors
    ///
    /// If it was not asked for. The process is not to be listened to any more.
    pub fn hear(&self, number: u64, piece: Vec<u8>) -> Result<(), String> {
        let one = lock(&self.0).as_ref().and_then(|all| all.get(&number).cloned());
        // The request has ended meanwhile.
        let Some(one) = one else { return Ok(()) };
        let mut state = lock(&one.state);
        if state.over {
            return Ok(());
        }
        if state.asked == 0 || state.asked != piece.len() {
            return Err("a piece of a body that nobody asked for".into());
        }
        (state.asked, state.piece) = (0, Some(piece));
        drop(state);
        one.news.notify_all();
        Ok(())
    }

    /// Ends all, and there are no more.
    pub fn close(&self) {
        let all = lock(&self.0).take();
        all.into_iter().flatten().for_each(|(_, one)| one.end());
    }
}

/// Reads a body from its beginning.
struct Pieces<A> {
    one: Arc<OneUpload>,
    ask: Arc<A>,
    cancel: CancelHandle,
    next: u32,
    length: u32,
    piece: io::Cursor<Vec<u8>>,
}

impl<A: Fn(u32, u32) -> bool> Read for Pieces<A> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let read = self.piece.read(buf)?;
        let left = self.length.saturating_sub(self.next).min(MAX_PART as u32);
        if read > 0 || left == 0 {
            return Ok(read);
        }
        self.piece = io::Cursor::default();
        let from = self.next;
        self.piece = io::Cursor::new(self.one.fetch(left as usize, || (self.ask)(from, left), &self.cancel)?);
        self.next = from.saturating_add(left);
        self.piece.read(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LENGTH: u32 = MAX_PART as u32 * 2 + 5;

    fn byte(i: u32) -> u8 {
        (i % 251) as u8
    }

    /// Reads a body from a process that does as `answer` says.
    fn read(cancel: &CancelHandle, answer: impl Fn(&Uploads, u32, u32) -> bool + Send + Sync + 'static) -> io::Result<Vec<u8>> {
        let uploads = Arc::new(Uploads::default());
        let theirs = uploads.clone();
        let (upload, _open) = uploads.open(1, LENGTH, cancel, move |from, length| answer(&theirs, from, length)).unwrap();
        assert!(uploads.open(1, LENGTH, cancel, |_, _| true).is_none());
        upload.whole().map_err(io::Error::other)
    }

    fn piece(from: u32, length: u32) -> Vec<u8> {
        (from..from + length).map(byte).collect()
    }

    #[test]
    fn a_body_comes_in_the_pieces_that_are_asked_for() {
        let whole = read(&CancelHandle::new(), |uploads, from, length| {
            assert!(length as usize <= MAX_PART);
            uploads.hear(1, piece(from, length)).unwrap();
            // Of a request that there is not.
            uploads.hear(2, vec![1]).unwrap();
            true
        });
        assert!(whole.unwrap() == piece(0, LENGTH));
    }

    /// As when a connection is lost in the middle and the request goes over another one.
    #[test]
    fn it_begins_anew_after_a_reader_that_has_stopped() {
        let uploads = Arc::new(Uploads::default());
        let (theirs, asked) = (uploads.clone(), Arc::new(Mutex::new(Vec::new())));
        let notes = asked.clone();
        let ask = move |from, length| {
            lock(&notes).push(from);
            theirs.hear(1, piece(from, length)).is_ok()
        };
        let cancel = CancelHandle::new();
        let (upload, _open) = uploads.open(1, LENGTH, &cancel, ask.clone()).unwrap();
        let one = lock(&uploads.0).as_ref().unwrap()[&1].clone();
        // Within the first piece, at its end, and within the second.
        for stops in [10, MAX_PART, MAX_PART + 10] {
            let mut first = Pieces { one: one.clone(), ask: Arc::new(ask.clone()), cancel: cancel.clone(), next: 0, length: LENGTH, piece: io::Cursor::default() };
            let mut bytes = vec![0; stops];
            first.read_exact(&mut bytes).unwrap();
            assert!(bytes == piece(0, stops as u32));
            drop(first);
            lock(&asked).clear();
            assert!(upload.whole().unwrap() == piece(0, LENGTH));
            assert_eq!(*lock(&asked), [0, MAX_PART as u32, MAX_PART as u32 * 2]);
        }
    }

    #[test]
    fn only_what_was_asked_for_is_taken() {
        let read = read(&CancelHandle::new(), |uploads, from, length| {
            assert!(uploads.hear(1, piece(from, length - 1)).is_err());
            assert!(uploads.hear(1, piece(from, length + 1)).is_err());
            uploads.hear(1, piece(from, length)).unwrap();
            // Once.
            assert!(uploads.hear(1, piece(from, length)).is_err());
            uploads.close();
            false
        });
        assert!(read.is_err());
    }

    #[test]
    fn nobody_waits_for_a_body_that_is_not_wanted() {
        let start = Instant::now();
        let cancel = CancelHandle::new();
        let stop = cancel.clone();
        assert!(read(&cancel, move |_, _, _| {
            stop.cancel();
            true
        })
        .is_err());
        assert!(read(&CancelHandle::new(), |uploads, _, _| {
            uploads.close();
            true
        })
        .is_err());
        assert!(start.elapsed() < PATIENCE);
    }
}
