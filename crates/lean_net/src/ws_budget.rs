//! What all WebSockets of a page keep of what they have received: a limit that
//! they share, so that a page with many of them does not get as many times the
//! limits of one. See [`WsBudget`].

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

/// Bytes that a page may have in its sockets if nothing else is said.
const DEFAULT: usize = 64 << 20;

/// The budgets of pages that have some, by the name of the page and whether it is
/// that for the frames of other sites.
static PAGES: Mutex<Vec<((u64, bool), Weak<WsBudget>)>> = Mutex::new(Vec::new());

/// Room for received messages that several sockets share, see
/// [`WsRequest::budget`](crate::WsRequest::budget). It counts the messages that
/// the host has not taken yet and those that have come in part.
///
/// Once half of it is used, a socket whose host has something to take does not
/// read on, so its server has to wait. One whose host has taken everything
/// always reads, otherwise the unfinished messages of the others could stop it
/// for good. If a message finds no room at all, its connection fails.
#[derive(Debug)]
pub struct WsBudget {
    used: AtomicUsize,
    max: usize,
}

impl Default for WsBudget {
    fn default() -> WsBudget {
        WsBudget::new(DEFAULT)
    }
}

impl WsBudget {
    /// Room for `max` bytes. Less than twice the longest message leaves no
    /// room for one beside what waits.
    pub fn new(max: usize) -> WsBudget {
        WsBudget { used: AtomicUsize::new(0), max }
    }

    /// The budget of the page of this name; without a name (0) a new one.
    pub fn of_page(name: u64) -> Arc<WsBudget> {
        WsBudget::named(name, false)
    }

    /// The one that all frames of other sites in that page share. It is their own, so
    /// that they cannot take the room of the page, whose connections would fail.
    pub fn of_frames(name: u64) -> Arc<WsBudget> {
        WsBudget::named(name, true)
    }

    /// See [`of_frames`](Self::of_frames), for a page without a name.
    pub fn for_frames() -> WsBudget {
        WsBudget::new(DEFAULT / 2)
    }

    fn named(name: u64, frames: bool) -> Arc<WsBudget> {
        let new = || Arc::new(if frames { WsBudget::for_frames() } else { WsBudget::default() });
        if name == 0 {
            return new();
        }
        let mut pages = PAGES.lock().unwrap_or_else(PoisonError::into_inner);
        pages.retain(|p| p.1.strong_count() > 0);
        if let Some(own) = pages.iter().find(|p| p.0 == (name, frames)).and_then(|p| p.1.upgrade()) {
            return own;
        }
        let new = new();
        pages.push(((name, frames), Arc::downgrade(&new)));
        new
    }

    /// Bytes in use.
    pub fn used(&self) -> usize {
        self.used.load(Ordering::SeqCst)
    }

    /// Whether sockets with something to take are to wait.
    pub(crate) fn is_short(&self) -> bool {
        self.used() > self.max / 2
    }

    fn left(&self) -> usize {
        self.max.saturating_sub(self.used())
    }
}

/// A part of a budget, given back when this is dropped.
#[derive(Debug, Default)]
pub(crate) struct Held {
    of: Option<Arc<WsBudget>>,
    bytes: usize,
}

impl Held {
    /// Nothing yet, of a budget or of none.
    pub fn new(of: Option<Arc<WsBudget>>) -> Held {
        Held { of, bytes: 0 }
    }

    /// Takes more. `false` if there is not so much left; then nothing is taken.
    pub fn grow(&mut self, by: usize) -> bool {
        if let Some(of) = &self.of {
            let more = |used: usize| used.checked_add(by).filter(|sum| *sum <= of.max);
            if of.used.fetch_update(Ordering::SeqCst, Ordering::SeqCst, more).is_err() {
                return false;
            }
            self.bytes += by;
        }
        true
    }

    /// Holds just so much, also if that is too much.
    pub fn set(&mut self, bytes: usize) {
        if let Some(of) = &self.of {
            of.used.fetch_add(bytes, Ordering::SeqCst);
            of.used.fetch_sub(std::mem::replace(&mut self.bytes, bytes), Ordering::SeqCst);
        }
    }

    /// Bytes that could still be taken.
    pub fn left(&self) -> usize {
        self.of.as_ref().map_or(usize::MAX, |of| of.left())
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.set(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_held_comes_back() {
        let budget = Arc::new(WsBudget::new(100));
        let mut a = Held::new(Some(budget.clone()));
        let mut b = Held::new(Some(budget.clone()));
        assert!(a.grow(40) && !budget.is_short());
        assert!(b.grow(60) && budget.is_short());
        assert!(!a.grow(1) && budget.used() == 100 && a.left() == 0);
        assert!(!a.grow(usize::MAX));
        // What is there already counts in any case.
        a.set(70);
        assert_eq!((budget.used(), a.left()), (130, 0));
        drop(a);
        assert_eq!((budget.used(), b.left()), (60, 40));
        drop(b);
        assert_eq!(budget.used(), 0);
        let mut free = Held::new(None);
        assert!(free.grow(usize::MAX) && free.left() == usize::MAX);
    }

    #[test]
    fn a_page_has_one() {
        let one = WsBudget::of_page(0xfeed);
        assert!(Arc::ptr_eq(&one, &WsBudget::of_page(0xfeed)));
        assert!(!Arc::ptr_eq(&one, &WsBudget::of_page(0xbeef)));
        assert!(!Arc::ptr_eq(&WsBudget::of_page(0), &WsBudget::of_page(0)));
    }

    #[test]
    fn frames_of_others_do_not_take_the_room_of_the_page() {
        let (page, frames) = (WsBudget::of_page(0xf00d), WsBudget::of_frames(0xf00d));
        assert!(Arc::ptr_eq(&frames, &WsBudget::of_frames(0xf00d)));
        let mut theirs = Held::new(Some(frames));
        while theirs.grow(1 << 20) {}
        assert_eq!((theirs.bytes, page.used()), (DEFAULT / 2, 0));
        assert!(Held::new(Some(page)).grow(DEFAULT));
    }
}
