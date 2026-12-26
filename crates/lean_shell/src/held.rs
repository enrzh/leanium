//! Memory that many may want: room is taken before the bytes are, and given
//! back when what took it is dropped.

use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug)]
pub(crate) struct Room {
    used: AtomicUsize,
    limit: usize,
}

impl Room {
    pub const fn new(limit: usize) -> Room {
        Room {
            used: AtomicUsize::new(0),
            limit,
        }
    }

    pub fn used(&self) -> usize {
        self.used.load(Ordering::Relaxed)
    }

    /// A share of nothing, which can grow.
    pub fn share(&'static self) -> Held {
        Held {
            room: self,
            bytes: 0,
        }
    }
}

/// A share of a [`Room`]; keep it as long as the bytes.
#[derive(Debug)]
pub(crate) struct Held {
    room: &'static Room,
    bytes: usize,
}

impl Held {
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Gives back a part of the share.
    pub fn give_back(&mut self, bytes: usize) {
        let less = bytes.min(self.bytes);
        self.bytes -= less;
        self.room.used.fetch_sub(less, Ordering::Relaxed);
    }

    /// Makes the share at least `bytes`; `false`, and no change, if there is
    /// not that much room.
    pub fn grow_to(&mut self, bytes: usize) -> bool {
        let more = bytes.saturating_sub(self.bytes);
        let limit = self.room.limit;
        let taken = self
            .room
            .used
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(more).filter(|&all| all <= limit)
            });
        if taken.is_ok() {
            self.bytes += more;
        }
        taken.is_ok()
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.room.used.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_is_taken_before_and_given_back() {
        static ROOM: Room = Room::new(10);
        let (mut a, mut b) = (ROOM.share(), ROOM.share());
        assert!(a.grow_to(6));
        assert!(!b.grow_to(5));
        assert!(b.grow_to(4));
        assert!(a.grow_to(3), "a share does not shrink");
        assert!(!a.grow_to(7));
        drop(b);
        assert!(a.grow_to(10));
        assert!(!a.grow_to(usize::MAX));
        a.give_back(4);
        assert_eq!((a.bytes(), ROOM.used()), (6, 6));
    }
}
