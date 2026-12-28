//! In the process of a page: answers that script reads while they arrive. The browser
//! sends them in pieces, and no more than [`WINDOW`] bytes ahead of what was used here.
//! The other end is in `page::flows`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use lean_ipc::still::Up;
use lean_ipc::want::{Flow, Got, Want, WINDOW};
use lean_net::CancelHandle;
use lean_shell::security::Pieces;

/// Used bytes are told of when there are so many.
const TELL: usize = WINDOW / 4;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What has come of an answer and was not looked at.
#[derive(Default)]
struct State {
    head: Option<Got>,
    pieces: VecDeque<Vec<u8>>,
    end: Option<Result<(), String>>,
}

#[derive(Default)]
struct Stream {
    state: Mutex<State>,
    news: Condvar,
}

impl Stream {
    fn change(&self, change: impl FnOnce(&mut State)) {
        change(&mut lock(&self.state));
        self.news.notify_all();
    }

    fn end(&self, end: Result<(), String>) {
        // The first one counts.
        self.change(|state| {
            if state.end.is_none() {
                state.end = Some(end);
            }
        });
    }
}

/// Those that are under way, by the number of the request; `None` once the browser is
/// gone.
pub struct Streams(Mutex<Option<HashMap<u64, Arc<Stream>>>>);

impl Default for Streams {
    fn default() -> Streams {
        Streams(Mutex::new(Some(HashMap::new())))
    }
}

/// The end of one that is read. Whatever becomes of it, the browser hears when it is
/// dropped.
struct Reading<S: Fn(u64, Up) -> bool> {
    all: Arc<Streams>,
    number: u64,
    stream: Arc<Stream>,
    send: S,
    /// Bytes that were used and not told of.
    used: usize,
    over: bool,
}

impl<S: Fn(u64, Up) -> bool> Reading<S> {
    fn head(&mut self) -> Result<Got, String> {
        let waits = |state: &mut State| state.head.is_none() && state.end.is_none();
        let mut state = self.stream.news.wait_while(lock(&self.stream.state), waits).unwrap_or_else(PoisonError::into_inner);
        match (state.head.take(), &state.end) {
            (Some(head), _) => Ok(head),
            (None, Some(Err(why))) => Err(why.clone()),
            (None, _) => Err("an answer without a head".into()),
        }
    }

    /// The piece before this one is used up by now.
    fn next(&mut self) -> Option<Result<Vec<u8>, String>> {
        if self.used >= TELL {
            let bytes = u32::try_from(std::mem::take(&mut self.used)).unwrap_or(u32::MAX);
            // Without the credit the browser can be waiting for us in wait_for.
            if !(self.send)(self.number, Up::Flow(Flow::Taken(bytes))) {
                return Some(Err("could not acknowledge the stream".into()));
            }
        }
        let waits = |state: &mut State| state.pieces.is_empty() && state.end.is_none();
        let mut state = self.stream.news.wait_while(lock(&self.stream.state), waits).unwrap_or_else(PoisonError::into_inner);
        if let Some(piece) = state.pieces.pop_front() {
            self.used += piece.len();
            return Some(Ok(piece));
        }
        match &state.end {
            Some(Err(why)) => Some(Err(why.clone())),
            _ => {
                self.over = true;
                None
            }
        }
    }
}

impl<S: Fn(u64, Up) -> bool> Drop for Reading<S> {
    fn drop(&mut self) {
        if let Some(all) = lock(&self.all.0).as_mut() {
            all.remove(&self.number);
        }
        if !self.over {
            // It may have ended by itself; then nobody listens.
            (self.send)(self.number, Up::Flow(Flow::Stop));
        }
    }
}

impl Streams {
    /// Asks the browser under this number, and waits for the head of the answer.
    pub fn ask(self: &Arc<Self>, number: u64, want: Want, cancel: &CancelHandle, send: impl Fn(u64, Up) -> bool + Send + 'static) -> Result<(Got, Pieces), String> {
        let stream = Arc::new(Stream::default());
        match lock(&self.0).as_mut() {
            Some(all) => all.insert(number, stream.clone()),
            None => return Err("the browser is gone".into()),
        };
        let ends = Arc::downgrade(&stream);
        let mut reading = Reading { all: self.clone(), number, stream, send, used: 0, over: false };
        if !(reading.send)(number, Up::Want(want)) {
            return Err("the browser is gone".into());
        }
        cancel.on_cancel(move || {
            if let Some(stream) = ends.upgrade() {
                stream.change(|state| {
                    state.pieces.clear();
                    state.end = Some(Err("cancelled".into()));
                });
            }
        });
        let head = reading.head()?;
        Ok((head, Box::new(move || reading.next())))
    }

    fn get(&self, number: u64) -> Option<Arc<Stream>> {
        lock(&self.0).as_ref()?.get(&number).cloned()
    }

    /// The head of an answer. Returns it if it is not of a stream. This and what follows is
    /// for the thread that reads from the browser, and never waits.
    pub fn got(&self, number: u64, got: Got) -> Option<Got> {
        let Some(stream) = self.get(number) else { return Some(got) };
        stream.change(|state| state.head = Some(got));
        None
    }

    /// The next bytes, the same way.
    pub fn piece(&self, number: u64, bytes: Vec<u8>) -> Option<Vec<u8>> {
        let Some(stream) = self.get(number) else { return Some(bytes) };
        stream.change(|state| {
            if state.end.is_none() {
                state.pieces.push_back(bytes);
            }
        });
        None
    }

    /// That was all, or it has broken off. Returns the reason if it is not of a stream.
    pub fn end(&self, number: u64, end: Result<(), String>) -> Option<String> {
        let Some(stream) = self.get(number) else { return end.err() };
        stream.end(end);
        None
    }

    /// The browser is gone, and so is what has not come yet.
    pub fn close(&self) {
        let all = lock(&self.0).take();
        all.into_iter().flatten().for_each(|(_, stream)| stream.end(Err("the browser is gone".into())));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver};
    use std::time::Duration;

    use super::*;

    /// Asks for something on another thread, which hands over what it reads.
    fn reader(streams: &Arc<Streams>, cancel: &CancelHandle) -> (Receiver<(u64, Up)>, Receiver<Result<Vec<u8>, String>>) {
        let ((says, said), (gives, given)) = (mpsc::channel(), mpsc::sync_channel(0));
        let (streams, cancel) = (streams.clone(), cancel.clone());
        std::thread::spawn(move || {
            let send = move |about, up| says.send((about, up)).is_ok();
            match streams.ask(1, Want { stream: true, ..Want::default() }, &cancel, send) {
                Ok((got, mut next)) => {
                    let _ = gives.send(Ok(got.status.to_string().into()));
                    while let Some(piece) = next() {
                        let broken = piece.is_err();
                        if gives.send(piece).is_err() || broken {
                            break;
                        }
                    }
                }
                Err(why) => drop(gives.send(Err(why))),
            }
        });
        assert!(matches!(wait(&said), Some((1, Up::Want(_)))));
        (said, given)
    }

    fn wait<T>(from: &Receiver<T>) -> Option<T> {
        from.recv_timeout(Duration::from_secs(10)).ok()
    }

    #[test]
    fn a_failed_acknowledgement_does_not_wait_for_more_bytes() {
        let streams = Arc::new(Streams::default());
        let browser = streams.clone();
        let send = move |number, up| match up {
            Up::Want(_) => {
                browser.got(number, Got::default());
                browser.piece(number, vec![0; TELL]);
                true
            }
            Up::Flow(Flow::Taken(_)) => {
                // Even if another piece is queued, this transfer cannot finish.
                browser.piece(number, vec![1]);
                false
            }
            _ => true,
        };
        let want = Want { stream: true, ..Want::default() };
        let (_, mut next) = streams.ask(1, want, &CancelHandle::new(), send).unwrap();
        assert_eq!(next().unwrap().unwrap().len(), TELL);
        assert!(matches!(next(), Some(Err(_))));
        drop(next);
        assert!(streams.get(1).is_none());
    }

    #[test]
    fn pieces_are_there_as_they_come() {
        let streams = Arc::new(Streams::default());
        let (said, given) = reader(&streams, &CancelHandle::new());
        assert!(streams.got(1, Got { status: 200, ..Got::default() }).is_none());
        assert_eq!(wait(&given), Some(Ok(b"200".to_vec())));
        for piece in [&b"a"[..], b"b"] {
            assert!(streams.piece(1, piece.to_vec()).is_none());
            assert_eq!(wait(&given), Some(Ok(piece.to_vec())));
        }
        // Few bytes are not worth a word.
        assert!(said.try_recv().is_err());
        streams.piece(1, vec![0; TELL]);
        assert!(wait(&given).is_some());
        assert!(matches!(wait(&said), Some((1, Up::Flow(Flow::Taken(n)))) if n as usize == TELL + 2));
        assert!(streams.end(1, Ok(())).is_none());
        assert_eq!((wait(&given), wait(&said).is_none()), (None, true));
        // Another request has an owner of its own.
        assert_eq!(streams.piece(2, vec![1]), Some(vec![1]));
        assert_eq!(streams.end(2, Err("why".into())), Some("why".into()));
    }

    #[test]
    fn who_reads_no_more_says_so() {
        let streams = Arc::new(Streams::default());
        let cancel = CancelHandle::new();
        // Before there is a head, and after it.
        for head in [false, true] {
            let cancel = if head { CancelHandle::new() } else { cancel.clone() };
            let (said, given) = reader(&streams, &cancel);
            if head {
                streams.got(1, Got::default());
                assert!(wait(&given).is_some());
            }
            cancel.cancel();
            assert_eq!(wait(&given), Some(Err("cancelled".into())));
            assert!(matches!(wait(&said), Some((1, Up::Flow(Flow::Stop)))));
        }
    }

    #[test]
    fn nobody_waits_for_a_browser_that_is_gone() {
        let streams = Arc::new(Streams::default());
        let (_said, given) = reader(&streams, &CancelHandle::new());
        streams.close();
        assert_eq!(wait(&given), Some(Err("the browser is gone".into())));
        assert!(streams.ask(2, Want::default(), &CancelHandle::new(), |_, _| true).is_err());
    }
}
