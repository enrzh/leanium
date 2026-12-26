//! How much of something a page may have in the browser, with its frames in other
//! processes. These frames have half of it at most, all of them together, so that some
//! is always left for the page itself, whatever they do.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// A part of what there is. Clones are the same one.
#[derive(Clone, Debug)]
pub struct Share {
    held: Arc<AtomicUsize>,
    most: usize,
    /// What it is a part of.
    whole: Option<Box<Share>>,
}

/// Something that is taken, until this is dropped.
#[derive(Debug)]
#[must_use]
pub struct Taken {
    held: Arc<AtomicUsize>,
    count: usize,
    _whole: Option<Box<Taken>>,
}

impl Share {
    /// Of a page, with all its frames.
    pub fn new(most: usize) -> Share {
        Share { held: Arc::default(), most, whole: None }
    }

    /// The part for its frames in other processes, all of them together: this is asked
    /// for once for each page.
    #[must_use]
    pub fn for_frames(&self) -> Share {
        self.part(self.most / 2)
    }

    /// A part with a limit of its own.
    #[must_use]
    pub fn part(&self, most: usize) -> Share {
        Share { held: Arc::default(), most, whole: Some(Box::new(self.clone())) }
    }

    /// Takes so much, unless that is more than is left.
    pub fn take(&self, count: usize) -> Option<Taken> {
        let more = |held: usize| held.checked_add(count).filter(|sum| *sum <= self.most);
        self.held.fetch_update(Ordering::AcqRel, Ordering::Acquire, more).ok()?;
        let mut taken = Taken { held: self.held.clone(), count, _whole: None };
        if let Some(whole) = &self.whole {
            // Without that, this part is given back.
            taken._whole = Some(Box::new(whole.take(count)?));
        }
        Some(taken)
    }

    /// What is taken of this part.
    pub fn held(&self) -> usize {
        self.held.load(Ordering::Acquire)
    }

    /// The most that can be.
    pub fn most(&self) -> usize {
        self.most
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        self.held.fetch_sub(self.count, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_leave_half_to_the_page() {
        let page = Share::new(64);
        let frames = page.for_frames();
        let same = frames.clone();
        let mut theirs: Vec<Taken> = std::iter::from_fn(|| frames.take(1)).take(100).collect();
        assert_eq!((theirs.len(), page.held()), (32, 32));
        assert!(same.take(1).is_none());
        let own: Vec<Taken> = std::iter::from_fn(|| page.take(1)).take(100).collect();
        assert_eq!(own.len(), 32);
        // There is room in their part, but none in all.
        theirs.pop();
        let last = page.take(1);
        assert!(last.is_some() && frames.take(1).is_none());
        assert_eq!((frames.held(), page.held()), (31, 64));
        drop((last, own, theirs));
        assert_eq!((frames.held(), page.held()), (0, 0));
    }

    #[test]
    fn a_page_without_frames_has_all() {
        let page = Share::new(10);
        assert!(page.for_frames().take(6).is_none());
        let all = page.take(10);
        assert!(all.is_some() && page.take(1).is_none() && page.take(usize::MAX).is_none());
        // Nothing needs no room.
        assert!(page.take(0).is_some());
    }
}
