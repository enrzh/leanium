use std::ops::{Index, IndexMut};

/// Target size of a chunk.
const CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug)]
struct Chunk<T> {
    /// Empty and without capacity once released.
    data: Vec<T>,
    /// Slots in use.
    live: u32,
}

/// A growable array in chunks of about 64 KB, addressed by index.
///
/// Growth never moves existing elements (except inside the first chunk while
/// it is still small, so that short arrays stay cheap) and never holds two
/// copies of the data. Slots can be vacated one by one; a chunk whose last
/// slot is vacated gives its memory back while all other indices stay valid.
///
/// Reads cost one more load than with a `Vec`; for whole-array loops use
/// [`iter`](Self::iter) or [`chunks`](Self::chunks), which do not.
///
/// # When to use it
///
/// Measured with `cargo run --release -p lean_mem --example chunked_bench`
/// (Mac mini, median of 15, ns per element; the machine was busy, so read
/// the ratios, not the digits):
///
/// | elements | random read `Vec` / `ChunkedVec` | `v[i]` in order | push `Vec` / `ChunkedVec` |
/// |---|---|---|---|
/// | 4 B, 1M | 0.7 / 1.6 | 0.04 / 0.5 | 0.4 / 0.9 |
/// | 32 B, 1M | 5.2 / 8.1 | 0.5 / 0.7 | 5.9 / 1.8 |
/// | 32 B, 4M | 8.4 / 11.3 | 0.5 / 0.7 | 4.4 / 2.5 |
/// | 256 B, 500k | 10.9 / 13.5 | 8.0 / 12.7 | 41.9 / 11.5 |
///
/// Random reads cost 25% to 110% more than a `Vec` once the array is out of
/// cache (the loop over a `Vec` of small elements is also better pipelined),
/// and a loop of `v[i]` over small elements loses the `Vec`'s vectorisation.
/// Pushing is 2 to 4 times faster for 32 bytes and up, because nothing is
/// copied on growth, and the peak is the final size instead of up to twice
/// that. So use it for arenas that
///
/// - grow past about 1 MB and are built by appending (nodes, attribute and
///   style records, display-list tables), where the growth spike and copy
///   matter more than 2 ns per access;
/// - are read mostly through [`iter`](Self::iter) or [`chunks`](Self::chunks),
///   or by id with other work per access (hashing, style lookups);
/// - need slots to be vacated to give memory back.
///
/// Keep a `Vec` for tables under 1 MB, for `u32`-sized elements read in
/// tight loops, and for anything read at random as its only job after the
/// build. An arena that stops growing can be copied into a `Vec` once.
///
/// The array does not record which slots are vacant: a vacated slot reads as
/// `T::default()`, and owners keep their own free lists, as arenas do anyway.
#[derive(Clone, Debug)]
pub struct ChunkedVec<T> {
    chunks: Vec<Chunk<T>>,
    len: usize,
}

impl<T> Default for ChunkedVec<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> ChunkedVec<T> {
    const SHIFT: u32 = {
        let size = if size_of::<T>() == 0 {
            1
        } else {
            size_of::<T>()
        };
        let n = CHUNK_BYTES / size;
        // At least 16 elements, however large they are.
        if n < 16 {
            4
        } else {
            n.ilog2()
        }
    };
    /// Elements per chunk, a power of two.
    pub const CHUNK_LEN: usize = 1 << Self::SHIFT;
    const MASK: usize = Self::CHUNK_LEN - 1;

    /// An empty array. Allocates nothing.
    pub fn new() -> Self {
        ChunkedVec {
            chunks: Vec::new(),
            len: 0,
        }
    }

    /// Number of slots, including vacated ones.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether there are no slots.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Appends an element and returns its index.
    #[inline]
    pub fn push(&mut self, value: T) -> usize {
        let i = self.len;
        if i & Self::MASK == 0 {
            // The first chunk grows like a `Vec`, later ones are full size.
            let cap = if i == 0 { 0 } else { Self::CHUNK_LEN };
            self.chunks.push(Chunk {
                data: Vec::with_capacity(cap),
                live: 0,
            });
        }
        let chunk = &mut self.chunks[i >> Self::SHIFT];
        chunk.data.push(value);
        chunk.live += 1;
        self.len += 1;
        i
    }

    /// The element at `i`. `None` past the end and in released chunks.
    #[inline]
    pub fn get(&self, i: usize) -> Option<&T> {
        self.chunks.get(i >> Self::SHIFT)?.data.get(i & Self::MASK)
    }

    /// Mutable access to the element at `i`. Do not fill vacated slots this
    /// way; use [`refill`](Self::refill), which keeps count.
    #[inline]
    pub fn get_mut(&mut self, i: usize) -> Option<&mut T> {
        self.chunks
            .get_mut(i >> Self::SHIFT)?
            .data
            .get_mut(i & Self::MASK)
    }

    /// The elements chunk by chunk, with the index of the first one. Released
    /// chunks are left out.
    pub fn chunks(&self) -> impl Iterator<Item = (usize, &[T])> {
        self.chunks
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.data.is_empty())
            .map(|(i, c)| (i << Self::SHIFT, c.data.as_slice()))
    }

    /// All elements in order, without those of released chunks.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.chunks.iter().flat_map(|c| &c.data)
    }

    /// Bytes reserved, without what elements own on the heap.
    pub fn bytes(&self) -> usize {
        let slots: usize = self.chunks.iter().map(|c| c.data.capacity()).sum();
        slots * size_of::<T>() + self.chunks.capacity() * size_of::<Chunk<T>>()
    }

    /// Gives spare capacity of the last chunk back.
    pub fn shrink_to_fit(&mut self) {
        if let Some(c) = self.chunks.last_mut() {
            c.data.shrink_to_fit();
        }
        self.chunks.shrink_to_fit();
    }
}

impl<T: Default> ChunkedVec<T> {
    /// Empties a slot in use and returns its element. If it was the last one
    /// in its chunk, the memory of the chunk is released. The owner must not
    /// vacate a slot twice.
    ///
    /// Returns `T::default()` for a slot that is out of range or released.
    pub fn vacate(&mut self, i: usize) -> T {
        let Some(c) = self.chunks.get_mut(i >> Self::SHIFT) else {
            return T::default();
        };
        let Some(slot) = c.data.get_mut(i & Self::MASK) else {
            return T::default();
        };
        let value = std::mem::take(slot);
        c.live = c.live.saturating_sub(1);
        // The chunk that `push` is filling must stay as it is.
        if c.live == 0 && c.data.len() == Self::CHUNK_LEN {
            c.data = Vec::new();
        }
        value
    }

    /// Puts an element into a vacated slot, bringing its chunk back if that
    /// had been released. Gives the element back if `i` is past the end.
    pub fn refill(&mut self, i: usize, value: T) -> Result<(), T> {
        if i >= self.len {
            return Err(value);
        }
        let c = &mut self.chunks[i >> Self::SHIFT];
        if c.data.is_empty() {
            c.data.reserve_exact(Self::CHUNK_LEN);
            c.data.resize_with(Self::CHUNK_LEN, T::default);
        }
        c.data[i & Self::MASK] = value;
        c.live += 1;
        Ok(())
    }

    /// Moves the element at `from` to `to`, overwriting it. For compaction,
    /// after which `truncate` sets the counts right.
    pub(crate) fn move_slot(&mut self, from: usize, to: usize) {
        // Fill first: both may be in one chunk, which must not be released.
        let value = std::mem::take(&mut self[from]);
        let _ = self.refill(to, value);
        self.vacate(from);
    }

    /// Drops all slots from `len` on. Every slot that stays must be in use.
    pub(crate) fn truncate(&mut self, len: usize) {
        if len >= self.len {
            return;
        }
        self.chunks.truncate(len.div_ceil(Self::CHUNK_LEN));
        for c in &mut self.chunks {
            c.live = c.data.len() as u32;
        }
        if let Some(c) = self.chunks.last_mut() {
            let rest = len - ((len - 1) & !Self::MASK);
            c.data.truncate(rest);
            c.live = rest as u32;
            // `push` relies on capacity only for speed, so a shrunk chunk is fine.
        }
        self.len = len;
    }
}

impl<T> Index<usize> for ChunkedVec<T> {
    type Output = T;

    /// Panics past the end and in released chunks, like a slice.
    #[inline]
    fn index(&self, i: usize) -> &T {
        &self.chunks[i >> Self::SHIFT].data[i & Self::MASK]
    }
}

impl<T> IndexMut<usize> for ChunkedVec<T> {
    #[inline]
    fn index_mut(&mut self, i: usize) -> &mut T {
        &mut self.chunks[i >> Self::SHIFT].data[i & Self::MASK]
    }
}

impl<T> FromIterator<T> for ChunkedVec<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut v = Self::new();
        v.extend(iter);
        v
    }
}

impl<T> Extend<T> for ChunkedVec<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        for value in iter {
            self.push(value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type V = ChunkedVec<u64>;
    const N: usize = V::CHUNK_LEN;

    #[test]
    fn elements_do_not_move() {
        assert_eq!(N, 8192);
        let mut v = V::new();
        for i in 0..N {
            v.push(i as u64);
        }
        let first: *const u64 = &v[0];
        for i in N..10 * N + 3 {
            assert_eq!(v.push(i as u64), i);
        }
        assert_eq!(first, &v[0] as *const u64);
        assert!(v.iter().enumerate().all(|(i, &x)| x == i as u64));
        assert_eq!(v.chunks().map(|(_, c)| c.len()).sum::<usize>(), v.len());
        assert_eq!(
            (v.get(10 * N + 2), v.get(10 * N + 3)),
            (Some(&(10 * N as u64 + 2)), None)
        );
        // Slack is at most one chunk.
        assert!(v.bytes() <= 11 * CHUNK_BYTES + 1024);
    }

    #[test]
    fn small_arrays_are_small() {
        let v: V = (0..10).collect();
        assert!(v.bytes() < 512, "{}", v.bytes());
    }

    #[test]
    fn empty_chunks_are_released_and_come_back() {
        let mut v: V = (0..4 * N as u64).collect();
        let full = v.bytes();
        for i in N..2 * N {
            assert_eq!(v.vacate(i), i as u64);
        }
        assert_eq!(v.bytes(), full - CHUNK_BYTES);
        assert_eq!((v.get(N), v[2 * N], v.len()), (None, 2 * N as u64, 4 * N));
        assert_eq!(v.iter().count(), 3 * N);
        v.refill(N + 5, 77).unwrap();
        assert_eq!((v[N + 5], v[N + 6]), (77, 0));
        assert_eq!(v.vacate(N + 5), 77);
        assert_eq!(v.bytes(), full - CHUNK_BYTES);
        assert_eq!(v.refill(4 * N, 1), Err(1));
        assert_eq!(v.vacate(usize::MAX), 0);
    }

    #[test]
    fn compaction_after_vacating_everything_else() {
        let mut v: V = (0..3 * N as u64).collect();
        let live = |i: u32| i % 1000 == 7;
        for i in (0..3 * N).filter(|&i| !live(i as u32)) {
            v.vacate(i);
        }
        crate::compact_ids(3 * N as u32, live).compact_chunked(&mut v);
        let expected: Vec<u64> = (0..3 * N as u64).filter(|&i| live(i as u32)).collect();
        assert_eq!(v.iter().copied().collect::<Vec<_>>(), expected);
        assert_eq!(v.chunks[0].live as usize, expected.len());
        assert_eq!(v.push(1), expected.len());
    }

    #[test]
    fn the_growing_chunk_is_kept() {
        let mut v: V = (0..5).collect();
        for i in 0..5 {
            v.vacate(i);
        }
        assert_eq!(v.push(9), 5);
        assert_eq!(v[5], 9);
    }
}
