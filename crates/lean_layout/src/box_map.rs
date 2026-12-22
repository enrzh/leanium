//! A map from box numbers to plain records, for the caches of a layout run.
//!
//! These have an entry for a large part of the boxes of some pages. In a
//! `HashMap` they would leave holes of all sizes in the heap; here they are
//! two arrays that own their pages.

use lean_sys::PageVec;

const EMPTY: u32 = u32::MAX;

pub struct BoxMap<V: Copy> {
    /// Open addressing; indices into `entries`. A power of two, or empty.
    slots: PageVec<u32>,
    entries: PageVec<(u32, V)>,
}

impl<V: Copy> Default for BoxMap<V> {
    fn default() -> Self {
        BoxMap {
            slots: PageVec::new(),
            entries: PageVec::new(),
        }
    }
}

impl<V: Copy> BoxMap<V> {
    fn start(&self, key: u32) -> usize {
        // Neighbours stay neighbours in most cases, which suits the order in
        // which boxes are laid out.
        (key ^ (key >> 15)).wrapping_mul(0x9E37_79B1) as usize >> self.shift()
    }

    fn shift(&self) -> u32 {
        32 - self.slots.len().trailing_zeros().min(31)
    }

    fn find(&self, key: u32) -> Option<usize> {
        if self.slots.is_empty() {
            return None;
        }
        let mask = self.slots.len() - 1;
        let mut i = self.start(key);
        loop {
            let e = self.slots[i];
            if e == EMPTY {
                return None;
            }
            if self.entries[e as usize].0 == key {
                return Some(e as usize);
            }
            i = (i + 1) & mask;
        }
    }

    #[inline]
    pub fn get(&self, key: u32) -> Option<&V> {
        self.find(key).map(|i| &self.entries[i].1)
    }

    #[inline]
    pub fn get_mut(&mut self, key: u32) -> Option<&mut V> {
        self.find(key).map(|i| &mut self.entries[i].1)
    }

    pub fn bytes(&self) -> usize {
        self.slots.bytes() + self.entries.bytes()
    }

    /// Adds or replaces an entry.
    pub fn insert(&mut self, key: u32, value: V) {
        if let Some(v) = self.get_mut(key) {
            *v = value;
            return;
        }
        if self.entries.len() * 2 >= self.slots.len() {
            let size = (self.slots.len() * 2).max(64);
            self.slots.clear();
            self.slots.resize(size, EMPTY);
            for n in 0..self.entries.len() {
                self.link(n);
            }
        }
        self.entries.push((key, value));
        self.link(self.entries.len() - 1);
    }

    fn link(&mut self, entry: usize) {
        let mask = self.slots.len() - 1;
        let mut i = self.start(self.entries[entry].0);
        while self.slots[i] != EMPTY {
            i = (i + 1) & mask;
        }
        self.slots[i] = entry as u32;
    }
}

#[cfg(test)]
mod tests {
    use super::BoxMap;
    use std::collections::HashMap;

    #[test]
    fn behaves_like_a_hash_map() {
        let (mut map, mut model) = (BoxMap::default(), HashMap::new());
        assert_eq!(map.get(0), None::<&u32>);
        let mut x = 1u32;
        for i in 0..60_000 {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let key = if i % 3 == 0 { i } else { (x >> 8) % 50_000 };
            map.insert(key, i);
            model.insert(key, i);
        }
        for key in 0..60_100 {
            assert_eq!(map.get(key), model.get(&key));
        }
    }
}
