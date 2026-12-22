//! An index over records that are stored elsewhere.

use lean_sys::PageVec;

const EMPTY: u32 = u32::MAX;

/// Finds the numbers of records by the hash of their key. The records stay in
/// their own array, so a key is not stored twice.
#[derive(Default)]
pub(crate) struct Slots {
    /// Part of the hash and the number; open addressing. The length is a
    /// power of two or zero.
    slots: PageVec<(u32, u32)>,
    used: usize,
}

impl Slots {
    /// The record with this hash that `is` the one asked for.
    #[inline]
    pub fn find(&self, hash: u64, mut is: impl FnMut(u32) -> bool) -> Option<u32> {
        if self.slots.is_empty() {
            return None;
        }
        let mask = self.slots.len() - 1;
        let tag = tag(hash);
        let mut i = tag as usize & mask;
        loop {
            match self.slots[i] {
                (_, EMPTY) => return None,
                (t, n) if t == tag && is(n) => return Some(n),
                _ => i = (i + 1) & mask,
            }
        }
    }

    /// Adds a record that is not there yet.
    pub fn insert(&mut self, hash: u64, number: u32) {
        if self.used * 8 >= self.slots.len() * 5 {
            let mut larger = Slots {
                slots: PageVec::new(),
                used: self.used,
            };
            larger
                .slots
                .resize((self.slots.len() * 2).max(16), (0, EMPTY));
            for &(tag, n) in self.slots.iter().filter(|s| s.1 != EMPTY) {
                larger.put(tag, n);
            }
            *self = larger;
        }
        self.put(tag(hash), number);
        self.used += 1;
    }

    fn put(&mut self, tag: u32, number: u32) {
        let mask = self.slots.len() - 1;
        let mut i = tag as usize & mask;
        while self.slots[i].1 != EMPTY {
            i = (i + 1) & mask;
        }
        self.slots[i] = (tag, number);
    }

    pub fn bytes(&self) -> usize {
        self.slots.bytes()
    }
}

fn tag(hash: u64) -> u32 {
    (hash ^ (hash >> 32)) as u32
}

#[cfg(test)]
mod tests {
    use super::Slots;

    #[test]
    fn finds_what_was_added() {
        let mut slots = Slots::default();
        // Hashes with many collisions.
        let hash = |n: u32| u64::from(n % 5000) * 0x1_0001;
        assert_eq!(slots.find(0, |_| true), None);
        for n in 0..20_000 {
            assert_eq!(slots.find(hash(n), |m| m == n), None);
            slots.insert(hash(n), n);
        }
        for n in 0..20_000 {
            assert_eq!(slots.find(hash(n), |m| m == n), Some(n));
        }
        assert_eq!(slots.find(77, |m| m == 20_000), None);
    }
}
