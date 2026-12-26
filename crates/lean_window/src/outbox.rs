//! In the process of a page: bodies of requests that are too long for one message. They
//! stay here until the request has ended, and the browser asks for them piece by piece as
//! the server takes them. The other end is in `page::uploads`.

use std::collections::HashMap;
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};

use lean_ipc::still::Up;
use lean_ipc::want::{Want, MAX_PART, MAX_SENT};

/// A piece that the browser wants: of which request, of what, and which bytes.
type Order = (u64, Arc<Vec<u8>>, std::ops::Range<usize>);

/// By the number of the request.
#[derive(Default)]
pub struct Outbox {
    held: Mutex<HashMap<u64, Arc<Vec<u8>>>>,
    /// To the thread that sends, once there is one. It may have to wait for the browser to
    /// read, which the thread that reads from the browser must not.
    line: Mutex<Option<mpsc::Sender<Order>>>,
}

/// One of the bodies is wanted for as long as this is there.
pub struct Held(Arc<Outbox>, u64);

impl Drop for Held {
    fn drop(&mut self) {
        lock(&self.0.held).remove(&self.1);
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Outbox {
    /// Takes the body out of a request with this number if it is too long to go along.
    pub fn hold(self: &Arc<Self>, number: u64, want: &mut Want) -> Option<Held> {
        if want.body.len() <= MAX_SENT {
            return None;
        }
        // Whoever makes the request has looked at the limit.
        want.length = u32::try_from(want.body.len()).unwrap_or(u32::MAX);
        lock(&self.held).insert(number, Arc::new(std::mem::take(&mut want.body)));
        Some(Held(self.clone(), number))
    }

    /// The browser wants a piece. Does not wait. What it wants of a request that has ended
    /// it has given up itself.
    pub fn asked(&self, number: u64, from: u32, length: u32, send: impl Fn(u64, Up) -> bool + Send + 'static) {
        let Some(body) = lock(&self.held).get(&number).cloned() else { return };
        let from = from as usize;
        let range = from..from.saturating_add((length as usize).min(MAX_PART));
        if range.end > body.len() {
            return;
        }
        let mut line = lock(&self.line);
        if line.is_none() {
            let (to, orders) = mpsc::channel::<Order>();
            let run = move || {
                for (number, body, range) in orders {
                    let Some(piece) = body.get(range) else { continue };
                    if !send(number, Up::Part(piece.to_vec())) {
                        break;
                    }
                }
            };
            // Without it the browser gives up after a while.
            *line = std::thread::Builder::new().name("page uploads".into()).stack_size(128 << 10).spawn(run).ok().map(|_| to);
        }
        if let Some(line) = line.as_ref() {
            let _ = line.send((number, body, range));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_long_body_waits_until_it_is_asked_for() {
        let outbox = Arc::new(Outbox::default());
        let mut short = Want { body: vec![1; MAX_SENT], ..Want::default() };
        assert!(outbox.hold(1, &mut short).is_none() && short.length == 0 && short.body.len() == MAX_SENT);
        let bytes: Vec<u8> = (0..=MAX_SENT).map(|i| i as u8).collect();
        let mut long = Want { body: bytes.clone(), ..Want::default() };
        let held = outbox.hold(2, &mut long);
        assert!(held.is_some() && long.body.is_empty() && long.length as usize == bytes.len());

        let (says, said) = mpsc::channel();
        let ask = |number, from: usize, length: usize| {
            let says = says.clone();
            outbox.asked(number, from as u32, length as u32, move |about, up| says.send((about, up)).is_ok());
        };
        // There is no such request, nor so many bytes.
        ask(1, 0, 1);
        ask(2, bytes.len(), 1);
        ask(2, 7, 5);
        ask(2, bytes.len() - 1, 1);
        let next = || match said.recv_timeout(Duration::from_secs(10)) {
            Ok((2, Up::Part(piece))) => piece,
            other => panic!("{other:?}"),
        };
        assert_eq!((next(), next()), (bytes[7..12].to_vec(), bytes[bytes.len() - 1..].to_vec()));
        drop(held);
        ask(2, 0, 1);
        assert!(said.recv_timeout(Duration::from_millis(50)).is_err());
    }
}
