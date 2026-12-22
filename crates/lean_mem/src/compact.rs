use crate::ChunkedVec;

/// Where the live records of an arena go when its holes are closed.
///
/// Live records keep their order, so moving them is one forward pass. The map
/// is a bitmap with running counts: 12 bytes for every 64 ids, instead of the
/// 256 a table of new ids would take.
#[derive(Clone, Debug)]
pub struct IdRemap {
    /// Liveness of 64 ids, and the number of live ids before them.
    words: Vec<u64>,
    before: Vec<u32>,
    old_len: u32,
    new_len: u32,
}

/// Plans the compaction of an arena with ids `0..len`. `live` is asked once
/// per id, in order. Reserved slots, such as an unused slot 0, must be
/// reported as live to stay in place.
///
/// Then move the records with [`IdRemap::compact_vec`] and rewrite every
/// stored id with [`IdRemap::rewrite`]: in the records themselves, in side
/// tables, and in every other owner of ids.
///
/// ```
/// let mut arena = vec!["root", "gone", "leaf"];
/// let map = lean_mem::compact_ids(3, |id| arena[id as usize] != "gone");
/// map.compact_vec(&mut arena);
/// let mut link = 2;
/// assert!(map.rewrite(&mut link));
/// assert_eq!((arena[link as usize], map.get(1)), ("leaf", None));
/// ```
pub fn compact_ids(len: u32, mut live: impl FnMut(u32) -> bool) -> IdRemap {
    let count = len.div_ceil(64) as usize;
    let (mut words, mut before) = (Vec::with_capacity(count), Vec::with_capacity(count));
    let mut new_len = 0;
    for w in 0..count as u32 {
        let base = w * 64;
        let mut bits = 0u64;
        for i in 0..64.min(len - base) {
            bits |= u64::from(live(base + i)) << i;
        }
        before.push(new_len);
        words.push(bits);
        new_len += bits.count_ones();
    }
    IdRemap {
        words,
        before,
        old_len: len,
        new_len,
    }
}

impl IdRemap {
    /// The new id, or `None` if the old one is dead or out of range.
    #[inline]
    pub fn get(&self, old: u32) -> Option<u32> {
        let w = (old / 64) as usize;
        let (bits, bit) = (*self.words.get(w)?, 1u64 << (old % 64));
        (bits & bit != 0).then(|| self.before[w] + (bits & (bit - 1)).count_ones())
    }

    /// Replaces an old id by the new one. Leaves a dead id alone and returns
    /// false, so that the owner can clear the reference.
    #[inline]
    pub fn rewrite(&self, id: &mut u32) -> bool {
        match self.get(*id) {
            Some(new) => {
                *id = new;
                true
            }
            None => false,
        }
    }

    /// Number of ids before compaction.
    pub fn old_len(&self) -> u32 {
        self.old_len
    }

    /// Number of ids after compaction.
    pub fn new_len(&self) -> u32 {
        self.new_len
    }

    /// Whether nothing is dead, so there is nothing to do.
    pub fn is_identity(&self) -> bool {
        self.old_len == self.new_len
    }

    /// Closes the holes in an arena and gives the spare capacity back. Also for
    /// tables that run parallel to it. Records past [`old_len`](Self::old_len) are dropped.
    pub fn compact_vec<T>(&self, records: &mut Vec<T>) {
        if !self.is_identity() || records.len() > self.old_len as usize {
            let mut id = 0;
            records.retain(|_| {
                id += 1;
                self.get(id - 1).is_some()
            });
        }
        records.shrink_to_fit();
    }

    /// Like [`compact_vec`](Self::compact_vec) for chunked storage. Works chunk
    /// by chunk; chunks at the end are released as they empty.
    pub fn compact_chunked<T: Default>(&self, records: &mut ChunkedVec<T>) {
        let (mut from, mut to) = (0u32, 0usize);
        while (from as usize) < records.len() {
            if self.get(from).is_some() {
                if from as usize != to {
                    records.move_slot(from as usize, to);
                }
                to += 1;
            }
            from += 1;
        }
        records.truncate(to);
        records.shrink_to_fit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_and_moves() {
        for len in [0u32, 1, 63, 64, 65, 1000] {
            let live = |id: u32| id == 0 || id % 3 == 1 || (200..300).contains(&id);
            let map = compact_ids(len, live);
            let expected: Vec<u32> = (0..len).filter(|&i| live(i)).collect();
            assert_eq!(map.new_len() as usize, expected.len());
            for id in 0..len + 70 {
                let new = expected.iter().position(|&e| e == id).map(|p| p as u32);
                assert_eq!(map.get(id), new);
            }
            let mut v: Vec<u32> = (0..len).collect();
            map.compact_vec(&mut v);
            assert_eq!(v, expected);
            let mut c: ChunkedVec<u32> = (0..len).collect();
            map.compact_chunked(&mut c);
            assert_eq!(c.iter().copied().collect::<Vec<_>>(), expected);
        }
        assert!(compact_ids(100, |_| true).is_identity());
    }

    #[test]
    fn chunked_compaction_releases_memory() {
        let mut c: ChunkedVec<[u32; 8]> = (0..100_000).map(|i| [i; 8]).collect();
        let before = c.bytes();
        let map = compact_ids(100_000, |i| i % 10 == 0);
        map.compact_chunked(&mut c);
        assert_eq!((c.len(), c[9_999][0]), (10_000, 99_990));
        assert!(c.bytes() * 9 < before, "{} {before}", c.bytes());
    }
}
