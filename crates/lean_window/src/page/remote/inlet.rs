//! What a page process has said and nobody has looked at yet. It is counted in
//! messages and in bytes: one message may have 2 MB. While there is too much, the
//! process is not read any more, so that it has to wait. That is no fault: the
//! picture of one frame can be more than fits.

use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// What is on its way.
#[derive(Default)]
struct Load {
    messages: usize,
    bytes: usize,
    /// Nobody takes them any more.
    over: bool,
}

#[derive(Default)]
struct Scale {
    load: Mutex<Load>,
    less: Condvar,
}

impl Scale {
    fn lock(&self) -> MutexGuard<'_, Load> {
        self.load.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Where the messages come in. It is the end of them when this is dropped.
pub(super) struct Outlet<T> {
    /// Without a limit of its own: a channel with one takes its room at once, 80 KB here for
    /// each process.
    to: mpsc::Sender<(usize, T)>,
    scale: Arc<Scale>,
    /// Messages and bytes.
    most: (usize, usize),
}

/// Where they are taken out.
pub(super) struct Inlet<T> {
    from: mpsc::Receiver<(usize, T)>,
    scale: Arc<Scale>,
}

/// For so many messages, and so many bytes of all of them. A message that is longer
/// than that by itself goes through alone.
pub(super) fn pipe<T>(messages: usize, bytes: usize) -> (Outlet<T>, Inlet<T>) {
    let ((to, from), scale) = (mpsc::channel(), Arc::new(Scale::default()));
    (Outlet { to, scale: scale.clone(), most: (messages.max(1), bytes) }, Inlet { from, scale })
}

impl<T> Outlet<T> {
    /// Waits for room. `false` if nobody takes messages any more.
    pub fn send(&self, size: usize, message: T) -> bool {
        let full = |load: &mut Load| {
            !load.over && load.messages > 0 && (load.messages >= self.most.0 || load.bytes.saturating_add(size) > self.most.1)
        };
        let mut load = self.scale.less.wait_while(self.scale.lock(), full).unwrap_or_else(PoisonError::into_inner);
        if load.over {
            return false;
        }
        load.messages += 1;
        load.bytes = load.bytes.saturating_add(size);
        drop(load);
        self.to.send((size, message)).is_ok()
    }
}

impl<T> Inlet<T> {
    fn taken(&self, (size, message): (usize, T)) -> (usize, T) {
        let mut load = self.scale.lock();
        load.messages = load.messages.saturating_sub(1);
        load.bytes = load.bytes.saturating_sub(size);
        drop(load);
        self.scale.less.notify_one();
        (size, message)
    }

    /// The next message, and how long it was.
    pub fn recv_timeout(&self, patience: Duration) -> Result<(usize, T), RecvTimeoutError> {
        self.from.recv_timeout(patience).map(|m| self.taken(m))
    }

    /// The same without waiting.
    pub fn try_recv(&self) -> Result<(usize, T), TryRecvError> {
        self.from.try_recv().map(|m| self.taken(m))
    }
}

impl<T> Drop for Inlet<T> {
    fn drop(&mut self) {
        self.scale.lock().over = true;
        self.scale.less.notify_one();
    }
}

/// Messages that are kept because something else is waited for. As that is not read
/// on demand, too much of it is a fault, or refused.
pub(super) struct Backlog<T> {
    all: std::collections::VecDeque<(usize, T)>,
    bytes: usize,
    most: (usize, usize),
}

impl<T> Backlog<T> {
    /// For so many messages, and so many bytes.
    pub fn new(messages: usize, bytes: usize) -> Backlog<T> {
        Backlog { all: Default::default(), bytes: 0, most: (messages, bytes) }
    }

    /// `false` if that is too much.
    pub fn push(&mut self, (size, message): (usize, T)) -> bool {
        let bytes = self.bytes.saturating_add(size);
        if self.all.len() >= self.most.0 || bytes > self.most.1 {
            return false;
        }
        self.bytes = bytes;
        self.all.push_back((size, message));
        true
    }

    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    pub fn pop(&mut self) -> Option<T> {
        let (size, message) = self.all.pop_front()?;
        self.bytes = self.bytes.saturating_sub(size);
        Some(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_waits_is_weighed() {
        let (to, from) = pipe::<u32>(100, 1000);
        let sender = std::thread::spawn(move || {
            // The third has to wait, and one that is too long until it is alone.
            [(500, 1), (500, 2), (1, 3), (5000, 4), (1, 5)].map(|(size, n)| to.send(size, n))
        });
        let start = std::time::Instant::now();
        while from.scale.lock().bytes < 1000 {
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(from.scale.lock().bytes, 1000);
        let got: Vec<u32> = std::iter::from_fn(|| from.recv_timeout(Duration::from_secs(20)).ok()).map(|m| m.1).collect();
        assert_eq!(got, [1, 2, 3, 4, 5]);
        assert_eq!(sender.join().unwrap(), [true; 5]);
        let left = from.scale.lock();
        assert_eq!((left.bytes, left.messages), (0, 0));
    }

    #[test]
    fn small_messages_have_a_limit_too() {
        let (to, from) = pipe::<u32>(3, 1000);
        let sender = std::thread::spawn(move || (0..10).all(|n| to.send(0, n)));
        let start = std::time::Instant::now();
        while from.scale.lock().messages < 3 {
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(from.scale.lock().messages, 3);
        let got: Vec<u32> = std::iter::from_fn(|| from.recv_timeout(Duration::from_secs(20)).ok()).map(|m| m.1).collect();
        assert!(got == (0..10).collect::<Vec<_>>() && sender.join().unwrap());
    }

    #[test]
    fn who_waits_for_room_hears_of_the_end() {
        let (to, from) = pipe::<u32>(100, 10);
        assert!(to.send(10, 1));
        let sender = std::thread::spawn(move || to.send(1, 2));
        std::thread::sleep(Duration::from_millis(20));
        drop(from);
        assert!(!sender.join().unwrap());
    }

    #[test]
    fn too_much_is_not_kept() {
        let mut kept = Backlog::new(3, 100);
        assert!(kept.push((60, 'a')) && !kept.push((41, 'b')) && kept.push((40, 'c')));
        assert_eq!(kept.pop(), Some('a'));
        assert!(kept.push((60, 'd')) && kept.push((0, 'e')) && !kept.push((0, 'f')));
        assert_eq!([kept.pop(), kept.pop(), kept.pop(), kept.pop()], [Some('c'), Some('d'), Some('e'), None]);
        assert!(kept.bytes == 0 && kept.is_empty());
    }
}
