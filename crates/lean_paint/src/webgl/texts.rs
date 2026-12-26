//! How much memory the sources of shaders and what is made of them may have: per context, and in the whole process.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Bytes for one context and for all.
pub const MOST: usize = 32 << 20;
const MOST_ALL: usize = 128 << 20;

static ALL: AtomicUsize = AtomicUsize::new(0);

/// The bytes of one context.
#[derive(Clone)]
pub struct Texts {
    own: Rc<Cell<usize>>,
    /// Those of the process.
    all: &'static AtomicUsize,
}

impl Default for Texts {
    fn default() -> Texts {
        Texts { own: Rc::default(), all: &ALL }
    }
}

impl Texts {
    /// Counts so many bytes for as long as the result lives. `None` if there is no room.
    pub fn count(&self, bytes: usize) -> Option<Share> {
        let own = self.own.get().checked_add(bytes).filter(|n| *n <= MOST)?;
        if self.all.fetch_add(bytes, Ordering::Relaxed).saturating_add(bytes) > MOST_ALL {
            self.all.fetch_sub(bytes, Ordering::Relaxed);
            return None;
        }
        self.own.set(own);
        Some(Share { bytes, of: self.clone() })
    }

    pub fn bytes(&self) -> usize {
        self.own.get()
    }
}

/// Bytes that count.
pub struct Share {
    bytes: usize,
    of: Texts,
}

impl Drop for Share {
    fn drop(&mut self) {
        self.of.own.set(self.of.own.get().saturating_sub(self.bytes));
        self.of.all.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_count_while_they_live() {
        // Not that of the process, which other tests use.
        static HERE: AtomicUsize = AtomicUsize::new(0);
        let new = || Texts { own: Rc::default(), all: &HERE };
        let one = new();
        let half = one.count(MOST / 2).unwrap();
        assert!(one.count(MOST / 2 + 1).is_none());
        assert_eq!(one.bytes(), MOST / 2);
        assert!(one.count(usize::MAX).is_none());
        drop(half);
        assert_eq!(one.bytes(), 0);
        let many: Vec<Texts> = (0..MOST_ALL / MOST + 1).map(|_| new()).collect();
        let shares: Vec<Option<Share>> = many.iter().map(|t| t.count(MOST)).collect();
        assert!(shares.iter().any(Option::is_none), "all of the process");
        drop(shares);
        assert!(many.iter().all(|t| t.bytes() == 0) && one.count(MOST).is_some());
    }
}
