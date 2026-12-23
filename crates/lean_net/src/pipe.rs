//! A channel from the runtime thread to one waiting caller, with the interface of
//! `std::sync::mpsc` as far as it is used here. The standard one allocates room for 31 messages at
//! once, which is most of what a small response costs.

use std::collections::VecDeque;
use std::sync::mpsc::{RecvTimeoutError, SendError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use crate::conn::lock;

struct State<T> {
    queue: VecDeque<T>,
    senders: usize,
    receiver: bool,
}

struct Pipe<T> {
    state: Mutex<State<T>>,
    changed: Condvar,
}

pub(crate) struct Sender<T>(Arc<Pipe<T>>);
pub(crate) struct Receiver<T>(Arc<Pipe<T>>);

pub(crate) fn channel<T>() -> (Sender<T>, Receiver<T>) {
    let p = Arc::new(Pipe { state: Mutex::new(State { queue: VecDeque::new(), senders: 1, receiver: true }), changed: Condvar::new() });
    (Sender(p.clone()), Receiver(p))
}

impl<T> Sender<T> {
    /// Fails when nobody will receive any more.
    pub(crate) fn send(&self, t: T) -> Result<(), SendError<T>> {
        let mut st = lock(&self.0.state);
        if !st.receiver {
            return Err(SendError(t));
        }
        st.queue.push_back(t);
        drop(st);
        self.0.changed.notify_one();
        Ok(())
    }
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        lock(&self.0.state).senders += 1;
        Sender(self.0.clone())
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        let mut st = lock(&self.0.state);
        st.senders -= 1;
        if st.senders == 0 {
            drop(st);
            self.0.changed.notify_one();
        }
    }
}

impl<T> Receiver<T> {
    /// The next message; waits for it until `limit`. What was sent before the last sender went away
    /// still arrives.
    pub(crate) fn recv(&self, limit: Option<Instant>) -> Result<T, RecvTimeoutError> {
        let mut st = lock(&self.0.state);
        loop {
            if let Some(t) = st.queue.pop_front() {
                return Ok(t);
            }
            if st.senders == 0 {
                return Err(RecvTimeoutError::Disconnected);
            }
            st = match limit.map(|l| l.saturating_duration_since(Instant::now())) {
                None => self.0.changed.wait(st).unwrap_or_else(|e| e.into_inner()),
                Some(d) if d.is_zero() => return Err(RecvTimeoutError::Timeout),
                Some(d) => self.0.changed.wait_timeout(st, d).unwrap_or_else(|e| e.into_inner()).0,
            };
        }
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        let left = {
            let mut st = lock(&self.0.state);
            st.receiver = false;
            std::mem::take(&mut st.queue)
        };
        // Outside the lock: a message can own something that sends.
        drop(left);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn messages_arrive_in_order_and_both_ends_notice_the_other_leaving() {
        let (tx, rx) = channel();
        let tx2 = tx.clone();
        let t = std::thread::spawn(move || (0..1000).for_each(|i| tx2.send(i).unwrap()));
        assert!((0..1000).all(|i| rx.recv(None) == Ok(i)));
        t.join().unwrap();
        assert_eq!(rx.recv(Some(Instant::now() + Duration::from_millis(20))), Err(RecvTimeoutError::Timeout));
        tx.send(7).unwrap();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            drop(tx);
        });
        assert_eq!((rx.recv(None), rx.recv(None)), (Ok(7), Err(RecvTimeoutError::Disconnected)));
        t.join().unwrap();
        let (tx, rx) = channel();
        drop(rx);
        assert!(tx.send(1).is_err());
    }
}
