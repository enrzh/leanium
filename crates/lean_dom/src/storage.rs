//! Backing stores: the shared string arena and the slice pool, on
//! [`PageVec`]s so that a dropped document leaves nothing behind.

use lean_sys::{PageString, PageVec};

/// Dead bytes tolerated before a string arena is worth compacting.
const MIN_DEAD: usize = 64 * 1024;

/// A piece of a [`StrArena`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Span {
    pub off: u32,
    pub len: u32,
}

impl Span {
    fn end(self) -> usize {
        self.off as usize + self.len as usize
    }
}

/// Append-only text storage with dead-byte accounting.
///
/// Holds at most `u32::MAX - 1` bytes. Text that no longer fits is dropped
/// (stored as the empty string) instead of panicking.
#[derive(Debug, Default)]
pub(crate) struct StrArena {
    buf: PageString,
    dead: usize,
}

impl StrArena {
    pub fn with_capacity(bytes: usize) -> Self {
        StrArena {
            buf: PageString::with_capacity(bytes),
            dead: 0,
        }
    }

    fn fits(&self, extra: usize) -> bool {
        self.buf.len() as u64 + (extra as u64) < u32::MAX as u64
    }

    pub fn get(&self, s: Span) -> &str {
        self.buf.get(s.off as usize..s.end()).unwrap_or("")
    }

    pub fn push(&mut self, s: &str) -> Span {
        if s.is_empty() || !self.fits(s.len()) {
            return Span::default();
        }
        let off = self.buf.len() as u32;
        self.buf.push_str(s);
        Span {
            off,
            len: s.len() as u32,
        }
    }

    /// Bytes occupied by a span; padded spans own a power-of-two block.
    fn footprint(span: Span, padded: bool) -> usize {
        if padded {
            (span.len as usize).next_power_of_two()
        } else {
            span.len as usize
        }
    }

    pub fn release(&mut self, span: Span, padded: bool) {
        if span.len == 0 {
            return;
        }
        let size = Self::footprint(span, padded);
        if span.off as usize + size == self.buf.len() {
            self.buf.truncate(span.off as usize);
        } else {
            self.dead += size;
        }
    }

    /// Appends `s` to the text at `span` in amortised O(`s.len()`).
    ///
    /// Text at the end of the arena is extended in place. Other text moves to
    /// a block padded to the next power of two (returned flag `true`), so that
    /// repeated appends to several interleaved nodes stay linear.
    pub fn append(&mut self, span: Span, padded: bool, s: &str) -> (Span, bool) {
        if s.is_empty() {
            return (span, padded);
        }
        if span.len == 0 {
            return (self.push(s), false);
        }
        let new_len = span.len as usize + s.len();
        if padded && new_len <= Self::footprint(span, true) {
            self.buf.overwrite(span.end(), s);
            return (
                Span {
                    off: span.off,
                    len: new_len as u32,
                },
                true,
            );
        }
        if !padded && span.end() == self.buf.len() {
            if !self.fits(s.len()) {
                return (span, padded);
            }
            self.buf.push_str(s);
            return (
                Span {
                    off: span.off,
                    len: new_len as u32,
                },
                false,
            );
        }
        let block = new_len.next_power_of_two();
        if !self.fits(block) {
            return (span, padded);
        }
        let off = self.buf.len() as u32;
        self.buf.extend_from_within(span.off as usize..span.end());
        self.buf.push_str(s);
        self.buf.pad(block - new_len);
        self.dead += Self::footprint(span, padded);
        (
            Span {
                off,
                len: new_len as u32,
            },
            true,
        )
    }

    /// True when compacting (which costs O(`records` + live bytes)) is paid
    /// for by the bytes that died since the last compaction.
    pub fn wants_compaction(&self, records: usize) -> bool {
        self.dead >= MIN_DEAD && self.dead >= self.live() && self.dead >= records
    }

    pub fn dead(&self) -> usize {
        self.dead
    }

    pub fn live(&self) -> usize {
        self.buf.len() - self.dead
    }

    pub fn capacity(&self) -> usize {
        self.buf.bytes_held()
    }

    pub fn shrink(&mut self) {
        self.buf.shrink_to_fit();
    }

    /// The array, for [`lean_sys::Freeze`].
    pub fn arena(&mut self) -> &mut PageString {
        &mut self.buf
    }
}

/// Append-only storage of attribute values, addressed by one `u32` each: the
/// length is stored in front of the text, in ASCII so that the whole arena
/// stays a string. A digit holds 6 bits, lowest first; `MORE` marks all but
/// the last.
///
/// Holds at most 2 GB; the high bit of an address is free for the owner.
#[derive(Debug, Default)]
pub(crate) struct ValueArena {
    buf: PageString,
    dead: usize,
}

const MORE: u8 = 0x40;

impl ValueArena {
    pub fn with_capacity(bytes: usize) -> Self {
        ValueArena {
            buf: PageString::with_capacity(bytes),
            dead: 0,
        }
    }

    /// Where the text at address `at` starts and ends.
    #[inline]
    fn bounds(&self, at: u32) -> (usize, usize) {
        let bytes = self.buf.as_bytes();
        let (mut i, mut len, mut shift) = (at as usize, 0usize, 0);
        while let Some(&digit) = bytes.get(i) {
            i += 1;
            len |= ((digit & (MORE - 1)) as usize) << shift;
            shift += 6;
            if digit & MORE == 0 || shift > 30 {
                break;
            }
        }
        (i, i + len)
    }

    #[inline]
    pub fn get(&self, at: u32) -> &str {
        let (start, end) = self.bounds(at);
        self.buf.get(start..end).unwrap_or("")
    }

    /// Stores a value. `None` if there is no room.
    pub fn push(&mut self, s: &str) -> Option<u32> {
        let at = self.buf.len();
        if at + s.len() + 6 >= 1 << 31 {
            return None;
        }
        let (mut digits, mut n, mut rest) = ([0u8; 6], 0, s.len());
        while rest >= MORE as usize {
            digits[n] = (rest % MORE as usize) as u8 | MORE;
            rest /= MORE as usize;
            n += 1;
        }
        digits[n] = rest as u8;
        // Cannot fail: all digits are ASCII.
        self.buf.push_str(std::str::from_utf8(&digits[..=n]).ok()?);
        self.buf.push_str(s);
        Some(at as u32)
    }

    pub fn release(&mut self, at: u32) {
        let (_, end) = self.bounds(at);
        if end == self.buf.len() {
            self.buf.truncate(at as usize);
        } else {
            self.dead += end - at as usize;
        }
    }

    /// See [`StrArena::wants_compaction`].
    pub fn wants_compaction(&self, records: usize) -> bool {
        self.dead >= MIN_DEAD && self.dead >= self.live() && self.dead >= records
    }

    pub fn dead(&self) -> usize {
        self.dead
    }

    pub fn live(&self) -> usize {
        self.buf.len() - self.dead
    }

    pub fn capacity(&self) -> usize {
        self.buf.bytes_held()
    }

    pub fn shrink(&mut self) {
        self.buf.shrink_to_fit();
    }

    /// The array, for [`lean_sys::Freeze`].
    pub fn arena(&mut self) -> &mut PageString {
        &mut self.buf
    }
}

/// Stores many short slices in one vector. A slice's capacity is a function of
/// its length (exact up to 8, then powers of two), so callers keep only
/// `(start, len)`. Freed blocks are reused through one free list per capacity.
#[derive(Debug, Default)]
pub(crate) struct SlicePool<T: Copy> {
    data: PageVec<T>,
    /// Indexed by capacity class: 1..=8 exact, then 9 => 16, 10 => 32, ...
    free: Vec<Vec<u32>>,
}

fn block(len: usize) -> usize {
    if len <= 8 {
        len
    } else {
        len.next_power_of_two()
    }
}

fn class(block: usize) -> usize {
    if block <= 8 {
        block
    } else {
        block.trailing_zeros() as usize + 5
    }
}

impl<T: Copy + Default> SlicePool<T> {
    pub fn get(&self, start: u32, len: u16) -> &[T] {
        &self.data[start as usize..start as usize + len as usize]
    }

    pub fn get_mut(&mut self, start: u32, len: u16) -> &mut [T] {
        &mut self.data[start as usize..start as usize + len as usize]
    }

    /// Stores a copy of `items` (at most `u16::MAX`) and returns its start.
    pub fn insert(&mut self, items: &[T]) -> u32 {
        let start = self.alloc(items.len());
        self.data[start as usize..start as usize + items.len()].copy_from_slice(items);
        start
    }

    /// Reserves a slice of `len` items (at most `u16::MAX`) with unspecified
    /// contents and returns its start.
    pub fn alloc(&mut self, len: usize) -> u32 {
        let size = block(len);
        if size == 0 {
            return 0;
        }
        if let Some(start) = self.free.get_mut(class(size)).and_then(Vec::pop) {
            return start;
        }
        let start = self.data.len();
        self.data.resize(start + size, T::default());
        start as u32
    }

    pub fn release(&mut self, start: u32, len: u16) {
        let size = block(len as usize);
        if size == 0 {
            return;
        }
        if start as usize + size == self.data.len() {
            self.data.truncate(start as usize);
            return;
        }
        let c = class(size);
        if self.free.len() <= c {
            self.free.resize_with(c + 1, Vec::new);
        }
        self.free[c].push(start);
    }

    /// Appends one item, moving the slice only when its block is full.
    pub fn push(&mut self, start: u32, len: u16, item: T) -> u32 {
        let n = len as usize;
        let mut at = start;
        if block(n + 1) != block(n) {
            at = self.alloc(n + 1);
            self.data
                .copy_within(start as usize..start as usize + n, at as usize);
            self.release(start, len);
        }
        self.data[at as usize + n] = item;
        at
    }

    /// Removes the item at `index`, keeping order.
    pub fn remove(&mut self, start: u32, len: u16, index: usize) -> u32 {
        let (s, n) = (start as usize, len as usize);
        self.data.copy_within(s + index + 1..s + n, s + index);
        if block(n - 1) == block(n) {
            return start;
        }
        let at = self.alloc(n - 1);
        self.data.copy_within(s..s + n - 1, at as usize);
        self.release(start, len);
        at
    }

    pub fn bytes(&self) -> usize {
        self.data.bytes()
            + self.free.capacity() * std::mem::size_of::<Vec<u32>>()
            + self.free.iter().map(|f| f.capacity() * 4).sum::<usize>()
    }

    pub fn shrink(&mut self) {
        self.data.shrink_to_fit();
        self.free.iter_mut().for_each(Vec::shrink_to_fit);
    }

    /// The array, for [`lean_sys::Freeze`].
    pub fn arena(&mut self) -> &mut PageVec<T> {
        &mut self.data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arena_append_modes() {
        let mut a = StrArena::default();
        let x = a.push("abc");
        let (x, p) = a.append(x, false, "dé");
        assert_eq!((a.get(x), p), ("abcdé", false));
        let y = a.push("y");
        let (x, p) = a.append(x, p, "f");
        assert_eq!((a.get(x), p), ("abcdéf", true));
        assert_eq!(a.dead(), 6);
        let before = a.capacity().max(a.live() + a.dead());
        let (x, p) = a.append(x, p, "g");
        assert_eq!((a.get(x), p, a.get(y)), ("abcdéfg", true, "y"));
        assert!(a.live() + a.dead() <= before);
        let (x, _) = a.append(x, p, "hi");
        assert_eq!(a.get(x), "abcdéfghi");
    }

    #[test]
    fn values_of_all_lengths() {
        let mut a = ValueArena::default();
        let texts: Vec<String> = [0, 1, 63, 64, 65, 4095, 4096, 4097, 300_000]
            .iter()
            .map(|&n| "é".repeat(n / 2) + &"x".repeat(n % 2))
            .collect();
        let at: Vec<u32> = texts.iter().map(|t| a.push(t).unwrap()).collect();
        for (t, &at) in texts.iter().zip(&at) {
            assert_eq!(a.get(at), t);
        }
        let all = a.live();
        a.release(at[3]);
        assert_eq!((a.dead(), a.live()), (66, all - 66));
        a.release(at[8]);
        assert_eq!((a.dead(), a.get(at[7]).len()), (66, 4097));
        assert_eq!(a.get(u32::MAX), "");
    }

    #[test]
    fn interleaved_appends_are_linear_in_space() {
        let mut a = StrArena::default();
        let mut s = [(a.push("a"), false), (a.push("b"), false)];
        for i in 0..200_000 {
            let (span, p) = s[i % 2];
            s[i % 2] = a.append(span, p, "x");
        }
        assert_eq!(s[0].0.len, 100_001);
        assert!(a.live() + a.dead() < 1_000_000);
    }

    #[test]
    fn pool_reuses_blocks() {
        let mut p: SlicePool<u32> = SlicePool::default();
        let a = p.insert(&[1, 2, 3]);
        let b = p.insert(&[4]);
        p.release(a, 3);
        assert_eq!(p.insert(&[7, 8, 9]), a);
        let (mut start, mut len) = (b, 1u16);
        for i in 0..40 {
            start = p.push(start, len, i);
            len += 1;
        }
        assert_eq!(p.get(start, len)[..3], [4, 0, 1]);
        while len > 1 {
            start = p.remove(start, len, 0);
            len -= 1;
        }
        assert_eq!(p.get(start, 1), &[39]);
        assert_eq!(p.get(a, 3), &[7, 8, 9]);
    }
}
