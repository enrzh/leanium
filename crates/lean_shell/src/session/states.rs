//! What `history.pushState` has written into the entries of a document.

use std::collections::BTreeMap;

/// All of them together are not larger than that: a page can go on for ever.
const MOST: usize = 16 << 20;
const MOST_ENTRIES: usize = 1000;

#[derive(Default)]
pub(super) struct States {
    /// By the number of the entry, which grows from the oldest to the newest.
    known: BTreeMap<u32, Box<[u8]>>,
    bytes: usize,
}

impl States {
    pub fn get(&self, entry: u32) -> Option<&[u8]> {
        self.known.get(&entry).map(|s| &**s)
    }

    /// The entry `now` is followed by `next`, or is the same and has another
    /// state. What came after it is gone if a new one follows.
    pub fn put(&mut self, now: u32, next: u32, state: Vec<u8>) {
        if next != now {
            let gone = self.known.split_off(&now.saturating_add(1));
            self.bytes -= gone.values().map(|s| s.len()).sum::<usize>();
        }
        self.bytes += state.len();
        let old = self.known.insert(next, state.into());
        self.bytes -= old.map_or(0, |s| s.len());
        while self.bytes > MOST || self.known.len() > MOST_ENTRIES {
            // The oldest is the one that is missed least.
            let Some((_, state)) = self.known.pop_first() else { break };
            self.bytes -= state.len();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_entry_ends_what_came_after() {
        let mut s = States::default();
        (1..=4).for_each(|i| s.put(i - 1, i, vec![i as u8]));
        s.put(2, 5, vec![5]);
        assert_eq!(s.known.keys().copied().collect::<Vec<_>>(), [1, 2, 5]);
        s.put(5, 5, vec![6, 6]);
        assert_eq!((s.get(5), s.bytes), (Some(&[6, 6][..]), 4));
    }

    #[test]
    fn a_page_cannot_fill_the_memory() {
        let mut s = States::default();
        (1..=10_000).for_each(|i| s.put(i - 1, i, vec![0; 100_000]));
        assert!(s.bytes <= MOST && s.known.len() <= MOST_ENTRIES);
        assert!(s.get(10_000).is_some() && s.get(1).is_none());
        s.put(0, 10_001, vec![0; MOST + 1]);
        assert_eq!(s.bytes, 0);
    }
}
