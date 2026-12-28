//! Orders waiting for one connection. The IPC reader must never wait for a slow peer.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

use lean_ipc::call::Word;

use crate::words::Order;

const MAX_ORDERS: usize = 1024;
const MAX_BYTES: usize = 8 << 20;

/// Charge the IPC payload before decoding moves its strings and bytes into the order.
/// The count limit also bounds the fixed storage and the per-order lists.
pub(crate) fn weight(word: &Word) -> usize {
    word.bytes.len()
        + std::mem::size_of_val(word.numbers.as_slice())
        + std::mem::size_of_val(word.texts.as_slice())
        + word.texts.iter().map(String::len).sum::<usize>()
}

#[derive(Default)]
struct Queue {
    orders: VecDeque<(Order, usize)>,
    bytes: usize,
    failed: bool,
}

#[derive(Default)]
pub(crate) struct Inbox(Mutex<Queue>);

impl Inbox {
    /// Wake the peer on the first overflow too, so it can report failure and shut down.
    pub(crate) fn push(&self, order: Order, bytes: usize) -> bool {
        let mut queue = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if queue.failed {
            return false;
        }
        if queue.orders.len() >= MAX_ORDERS || bytes > MAX_BYTES.saturating_sub(queue.bytes) {
            *queue = Queue {
                failed: true,
                ..Queue::default()
            };
        } else {
            queue.bytes += bytes;
            queue.orders.push_back((order, bytes));
        }
        true
    }

    pub(crate) fn pop(&self) -> Result<Option<Order>, ()> {
        let mut queue = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if queue.failed {
            return Err(());
        }
        Ok(queue.orders.pop_front().map(|(order, bytes)| {
            queue.bytes -= bytes;
            order
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overload_discards_the_backlog_and_stays_failed() {
        let inbox = Inbox::default();
        for _ in 0..MAX_ORDERS {
            assert!(inbox.push(Order::Stats, 0));
        }
        assert_eq!(inbox.pop(), Ok(Some(Order::Stats)));
        assert!(inbox.push(Order::Stats, 0));
        assert!(inbox.push(Order::Stats, 0));
        assert_eq!(inbox.pop(), Err(()));
        assert!(!inbox.push(Order::Stats, 0));
    }

    #[test]
    fn text_and_binary_share_a_budget_released_on_pop() {
        let inbox = Inbox::default();
        let text = Order::Candidate("peer".into());
        let bytes = weight(&text.clone().word());
        assert!(bytes >= 4);
        let chunk = Order::Stream(1, vec![0; 1024]);
        let size = weight(&chunk.clone().word());
        assert!(size >= 1024);
        assert!(inbox.push(text.clone(), bytes));
        assert_eq!(inbox.pop(), Ok(Some(text.clone())));
        assert!(inbox.push(chunk.clone(), size));
        assert!(inbox.push(Order::Stats, MAX_BYTES - size));
        assert_eq!(inbox.pop(), Ok(Some(chunk.clone())));
        assert!(inbox.push(chunk, size));
        assert!(inbox.push(text, bytes));
        assert_eq!(inbox.pop(), Err(()));
    }
}
