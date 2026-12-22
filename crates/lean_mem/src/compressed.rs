use std::fmt;
use std::ops::{Deref, Range};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::{decompress, BudgetedCache, Codec, Compressor, MemError};

/// Default size of the pieces that are compressed separately. Smaller pieces
/// make single reads cheaper and the ratio worse.
pub const DEFAULT_CHUNK: usize = 64 * 1024;

/// Decompressed blocks that were read recently, shared by any number of
/// [`CompressedBytes`] and [`CompressedStr`] values, within one byte budget.
///
/// Can be used from several threads. The lock is not held while decompressing.
pub struct HotBlocks {
    cache: Mutex<BudgetedCache<(u64, u32), Block>>,
}

#[derive(Clone)]
enum Block {
    Bytes(Arc<Vec<u8>>),
    Str(Arc<String>),
}

impl HotBlocks {
    /// Keeps up to `budget` bytes. With 0, every read decompresses.
    pub fn new(budget: usize) -> Self {
        HotBlocks {
            cache: Mutex::new(BudgetedCache::new(budget)),
        }
    }

    fn lock(&self) -> MutexGuard<'_, BudgetedCache<(u64, u32), Block>> {
        // The cache is consistent between calls, so a panic elsewhere is harmless.
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn insert(&self, key: (u64, u32), block: &Block, len: usize) {
        // The two reference counts and the vector header.
        let cost = len + 40;
        // Not storing a block that is over budget is fine; the caller has it.
        let _ = self.lock().insert(key, block.clone(), cost);
    }

    /// Bytes held.
    pub fn bytes(&self) -> usize {
        self.lock().bytes()
    }

    /// Drops least recently used blocks down to `bytes`. Returns the bytes freed.
    pub fn trim_to(&self, bytes: usize) -> usize {
        self.lock().trim_to(bytes)
    }

    /// Drops all blocks. Returns the bytes freed.
    pub fn purge(&self) -> usize {
        self.lock().purge()
    }
}

impl fmt::Debug for HotBlocks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.lock().fmt(f)
    }
}

/// End offsets of a chunk in the original and in the compressed data.
#[derive(Clone, Copy)]
struct Chunk {
    raw_end: usize,
    /// The codec is in the low two bits.
    packed_end: usize,
}

/// What `CompressedBytes` and `CompressedStr` share.
struct Packed {
    /// Unique in the process; the key into `HotBlocks`.
    id: u64,
    data: Box<[u8]>,
    chunks: Box<[Chunk]>,
}

impl Packed {
    fn new<'a>(codec: Codec, total: usize, pieces: impl Iterator<Item = &'a [u8]>) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let mut compressor = Compressor::new();
        let (mut data, mut chunks, mut out) = (Vec::new(), Vec::new(), Vec::new());
        let mut raw_end = 0;
        for piece in pieces {
            let used = compressor.compress(codec, piece, &mut out);
            if data.capacity() - data.len() < out.len() {
                // Guess the final size from the ratio so far, so that growth
                // does not copy often or leave much slack.
                let done = data.len() + out.len();
                let rest = (total - raw_end - piece.len()) as f64;
                let guess = done as f64 / (raw_end + piece.len()) as f64 * rest * 1.05;
                data.reserve_exact(out.len() + guess as usize);
            }
            data.extend_from_slice(&out);
            raw_end += piece.len();
            chunks.push(Chunk {
                raw_end,
                packed_end: data.len() << 2 | used as usize,
            });
        }
        Packed {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            data: data.into_boxed_slice(),
            chunks: chunks.into_boxed_slice(),
        }
    }

    fn len(&self) -> usize {
        self.chunks.last().map_or(0, |c| c.raw_end)
    }

    fn compressed_bytes(&self) -> usize {
        self.data.len() + self.chunks.len() * size_of::<Chunk>()
    }

    /// Position of chunk `i` in the original.
    fn raw_range(&self, i: usize) -> Range<usize> {
        let start = i.checked_sub(1).map_or(0, |p| self.chunks[p].raw_end);
        start..self.chunks[i].raw_end
    }

    /// Decompresses chunk `i` into `out`, which has the length of the chunk.
    fn unpack(&self, i: usize, out: &mut [u8]) -> Result<(), MemError> {
        let start = i
            .checked_sub(1)
            .map_or(0, |p| self.chunks[p].packed_end >> 2);
        let end = self.chunks[i].packed_end;
        let codec = Codec::from_u8(end as u8 & 3).ok_or(MemError::Corrupt("unknown codec"))?;
        let data = self.data.get(start..end >> 2).ok_or(MemError::Truncated)?;
        decompress(codec, data, out)
    }

    fn unpack_vec(&self, i: usize) -> Result<Vec<u8>, MemError> {
        let mut out = vec![0; self.raw_range(i).len()];
        self.unpack(i, &mut out)?;
        Ok(out)
    }

    fn unpack_all(&self) -> Result<Vec<u8>, MemError> {
        let mut out = vec![0; self.len()];
        for i in 0..self.chunks.len() {
            self.unpack(i, &mut out[self.raw_range(i)])?;
        }
        Ok(out)
    }

    /// The chunks that `range` touches. For an empty range, one that contains
    /// or borders it, if there are any chunks.
    fn covering(&self, range: &Range<usize>) -> Result<Range<usize>, MemError> {
        if range.start > range.end || range.end > self.len() {
            return Err(MemError::OutOfRange);
        }
        if self.chunks.is_empty() {
            return Ok(0..0);
        }
        let first = self.chunks.partition_point(|c| c.raw_end <= range.start);
        let first = first.min(self.chunks.len() - 1);
        let mut last = first;
        while self.chunks[last].raw_end < range.end {
            last += 1;
        }
        Ok(first..last + 1)
    }

    /// Chunk `i`, from the cache or decompressed by `make`.
    fn block(
        &self,
        hot: &HotBlocks,
        i: usize,
        make: impl FnOnce(Vec<u8>) -> Result<Block, MemError>,
    ) -> Result<Block, MemError> {
        let key = (self.id, i as u32);
        if let Some(block) = hot.lock().get(&key) {
            return Ok(block.clone());
        }
        let block = make(self.unpack_vec(i)?)?;
        hot.insert(key, &block, self.raw_range(i).len());
        Ok(block)
    }
}

/// Immutable bytes held compressed.
///
/// ```
/// use lean_mem::{Codec, CompressedBytes, HotBlocks};
/// let hot = HotBlocks::new(256 * 1024);
/// let packed = CompressedBytes::new(Codec::Fast, &vec![7; 200_000]);
/// assert_eq!(&*packed.get(&hot, 150_000..150_003)?, &[7, 7, 7]);
/// assert!(packed.compressed_bytes() < 2_000);
/// # Ok::<(), lean_mem::MemError>(())
/// ```
pub struct CompressedBytes(Packed);

/// Part of a [`CompressedBytes`], decompressed. Keeps its block alive.
pub struct BytesRef {
    data: Arc<Vec<u8>>,
    range: Range<usize>,
}

impl Deref for BytesRef {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.data[self.range.clone()]
    }
}

impl CompressedBytes {
    /// Compresses `data` in pieces of [`DEFAULT_CHUNK`] bytes.
    pub fn new(codec: Codec, data: &[u8]) -> Self {
        Self::with_chunk(codec, data, DEFAULT_CHUNK)
    }

    /// Compresses `data` in pieces of `chunk` bytes (at least 256).
    pub fn with_chunk(codec: Codec, data: &[u8], chunk: usize) -> Self {
        CompressedBytes(Packed::new(codec, data.len(), data.chunks(chunk.max(256))))
    }

    /// Length of the original.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the original is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Bytes held now.
    pub fn compressed_bytes(&self) -> usize {
        self.0.compressed_bytes()
    }

    /// Reads a range. Only the chunks it touches are decompressed. A range
    /// inside one chunk is not copied; a longer one is assembled.
    pub fn get(&self, hot: &HotBlocks, range: Range<usize>) -> Result<BytesRef, MemError> {
        let chunks = self.0.covering(&range)?;
        let block = |i| match self.0.block(hot, i, |v| Ok(Block::Bytes(Arc::new(v))))? {
            Block::Bytes(b) => Ok(b),
            Block::Str(_) => Err(MemError::Corrupt("block of another kind")),
        };
        if chunks.len() == 1 {
            let start = self.0.raw_range(chunks.start).start;
            return Ok(BytesRef {
                data: block(chunks.start)?,
                range: range.start - start..range.end - start,
            });
        }
        let mut out = Vec::with_capacity(range.len());
        for i in chunks {
            let at = self.0.raw_range(i);
            let part = range.start.max(at.start) - at.start..range.end.min(at.end) - at.start;
            out.extend_from_slice(&block(i)?[part]);
        }
        let range = 0..out.len();
        Ok(BytesRef {
            data: Arc::new(out),
            range,
        })
    }

    /// Decompresses everything, without touching a cache.
    pub fn to_vec(&self) -> Result<Vec<u8>, MemError> {
        self.0.unpack_all()
    }
}

impl fmt::Debug for CompressedBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "CompressedBytes({} -> {} bytes)",
            self.len(),
            self.compressed_bytes()
        )
    }
}

/// Immutable text held compressed. Like [`CompressedBytes`], but chunks end at
/// character boundaries, so reads give `str` without checking UTF-8 again.
pub struct CompressedStr(Packed);

/// Part of a [`CompressedStr`], decompressed. Keeps its block alive.
pub struct StrRef {
    data: Arc<String>,
    range: Range<usize>,
}

impl Deref for StrRef {
    type Target = str;

    fn deref(&self) -> &str {
        &self.data[self.range.clone()]
    }
}

impl CompressedStr {
    /// Compresses `text` in pieces of about [`DEFAULT_CHUNK`] bytes.
    pub fn new(codec: Codec, text: &str) -> Self {
        Self::with_chunk(codec, text, DEFAULT_CHUNK)
    }

    /// Compresses `text` in pieces of about `chunk` bytes (at least 256).
    pub fn with_chunk(codec: Codec, text: &str, chunk: usize) -> Self {
        let mut rest = text;
        let pieces = std::iter::from_fn(|| {
            let mut at = chunk.max(256).min(rest.len());
            while !rest.is_char_boundary(at) {
                at -= 1;
            }
            let (piece, tail) = rest.split_at(at);
            rest = tail;
            (!piece.is_empty()).then_some(piece.as_bytes())
        });
        CompressedStr(Packed::new(codec, text.len(), pieces))
    }

    /// Length of the original in bytes.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the original is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Bytes held now.
    pub fn compressed_bytes(&self) -> usize {
        self.0.compressed_bytes()
    }

    /// Reads a range of bytes, which must start and end between characters.
    /// See [`CompressedBytes::get`].
    pub fn get(&self, hot: &HotBlocks, range: Range<usize>) -> Result<StrRef, MemError> {
        let chunks = self.0.covering(&range)?;
        let block = |i| match self
            .0
            .block(hot, i, |v| Ok(Block::Str(Arc::new(text(v)?))))?
        {
            Block::Str(s) => Ok(s),
            Block::Bytes(_) => Err(MemError::Corrupt("block of another kind")),
        };
        if chunks.len() == 1 {
            let start = self.0.raw_range(chunks.start).start;
            let data = block(chunks.start)?;
            let range = range.start - start..range.end - start;
            data.get(range.clone()).ok_or(MemError::OutOfRange)?;
            return Ok(StrRef { data, range });
        }
        let mut out = String::with_capacity(range.len());
        for i in chunks {
            let at = self.0.raw_range(i);
            let part = range.start.max(at.start) - at.start..range.end.min(at.end) - at.start;
            out.push_str(block(i)?.get(part).ok_or(MemError::OutOfRange)?);
        }
        let range = 0..out.len();
        Ok(StrRef {
            data: Arc::new(out),
            range,
        })
    }

    /// Decompresses everything, without touching a cache.
    pub fn to_text(&self) -> Result<String, MemError> {
        text(self.0.unpack_all()?)
    }
}

fn text(bytes: Vec<u8>) -> Result<String, MemError> {
    String::from_utf8(bytes).map_err(|_| MemError::Corrupt("text is not UTF-8"))
}

impl fmt::Debug for CompressedStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "CompressedStr({} -> {} bytes)",
            self.len(),
            self.compressed_bytes()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> String {
        (0..3000)
            .map(|i| format!("Zeile {i} mit Übergrößen, "))
            .collect()
    }

    #[test]
    fn every_range_reads_like_the_original() {
        let text = sample();
        let hot = HotBlocks::new(3000);
        for codec in [Codec::Stored, Codec::Fast, Codec::Dense] {
            let s = CompressedStr::with_chunk(codec, &text, 1001);
            let b = CompressedBytes::with_chunk(codec, text.as_bytes(), 1001);
            assert_eq!(s.to_text().unwrap(), text);
            assert_eq!(b.to_vec().unwrap(), text.as_bytes());
            for start in (0..text.len()).step_by(487) {
                for len in [0, 1, 7, 999, 1001, 5000] {
                    let end = (start + len).min(text.len());
                    let range = start..end;
                    assert_eq!(
                        &*b.get(&hot, range.clone()).unwrap(),
                        &text.as_bytes()[range.clone()]
                    );
                    match text.get(range.clone()) {
                        Some(t) => assert_eq!(&*s.get(&hot, range).unwrap(), t),
                        None => assert!(matches!(s.get(&hot, range), Err(MemError::OutOfRange))),
                    }
                }
            }
            assert!(hot.bytes() <= 3000);
            assert_eq!(&*s.get(&hot, text.len()..text.len()).unwrap(), "");
            assert!(s.get(&hot, 0..text.len() + 1).is_err());
        }
    }

    #[test]
    fn hot_blocks_are_reused() {
        let text = sample();
        let s = CompressedStr::new(Codec::Fast, &text);
        assert!(s.compressed_bytes() * 3 < text.len());
        let hot = HotBlocks::new(1 << 20);
        let a = s.get(&hot, 0..7).unwrap();
        let b = s.get(&hot, 1..5).unwrap();
        assert!(Arc::ptr_eq(&a.data, &b.data));
        assert!(hot.purge() > 60_000);
        assert_eq!(&*a, &text[0..7]);
    }

    #[test]
    fn empty_input() {
        let hot = HotBlocks::new(100);
        let s = CompressedStr::new(Codec::Dense, "");
        assert!(s.is_empty() && s.to_text().unwrap().is_empty());
        assert_eq!(&*s.get(&hot, 0..0).unwrap(), "");
        assert_eq!(
            &*CompressedBytes::new(Codec::Fast, b"")
                .get(&hot, 0..0)
                .unwrap(),
            b""
        );
    }

    #[test]
    fn damage_is_an_error_or_wrong_data_but_no_panic() {
        let text = sample();
        let hot = HotBlocks::new(0);
        for codec in [Codec::Fast, Codec::Dense] {
            let mut s = CompressedStr::with_chunk(codec, &text[..4000], 1000);
            for i in 0..s.0.data.len() {
                s.0.data[i] ^= 0x55;
                let _ = s.to_text();
                let _ = s.get(&hot, 900..2100);
                s.0.data[i] ^= 0x55;
            }
            let full = std::mem::take(&mut s.0.data);
            s.0.data = full[..full.len() / 2].into();
            assert!(s.to_text().is_err());
        }
    }

    #[test]
    fn shared_between_threads() {
        let text = sample();
        let s = CompressedStr::with_chunk(Codec::Fast, &text, 4096);
        let hot = HotBlocks::new(20_000);
        std::thread::scope(|scope| {
            for t in 0..4 {
                let (s, hot, text) = (&s, &hot, &text);
                scope.spawn(move || {
                    let b = CompressedBytes::new(Codec::Fast, text.as_bytes());
                    for i in 0..500 {
                        let at = (i * 131 + t * 977) % (text.len() - 50);
                        assert_eq!(
                            &*b.get(hot, at..at + 50).unwrap(),
                            &text.as_bytes()[at..at + 50]
                        );
                        if let Some(t) = text.get(at..at + 50) {
                            assert_eq!(&*s.get(hot, at..at + 50).unwrap(), t);
                        }
                    }
                });
            }
        });
    }
}
