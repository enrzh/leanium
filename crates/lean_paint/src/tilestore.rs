//! Packed tiles that are shared by content.
//!
//! Pages show the same picture in many tiles: the same background in a row of
//! cells, the same logo on each row of a list, patterns. A window that packs
//! its tiles (see `lean_window::tiles`) can give the packed bytes to a
//! [`TileStore`] instead of keeping them: tiles with equal pixels then share
//! one [`SharedTile`]. On the Wikipedia reference page (1280 x 7918), 53 of
//! 155 tiles are equal to another one and not of one colour.
//!
//! The pixels are not compared, the packed bytes are: LZ4 gives equal output
//! for equal input, so two tiles are equal if their size, codec and packed
//! bytes are. A 64-bit hash of the packed bytes finds the candidates and a
//! comparison of the bytes decides, so a collision costs a comparison and
//! never a wrong picture.
//!
//! ```
//! use lean_mem::{Codec, Compressor};
//! use lean_paint::TileStore;
//!
//! let store = TileStore::new();
//! let mut packer = Compressor::new();
//! let pixels: Vec<u8> = (0..64 * 64 * 4).map(|i| (i / 7) as u8).collect();
//! let a = store.pack(64, 64, &pixels, &mut packer).unwrap();
//! let b = store.pack(64, 64, &pixels, &mut packer).unwrap();
//! assert!(a.is_same(&b));
//! assert_eq!(a.holders(), 2);
//! assert_eq!(store.stats().distinct, 1);
//! let mut out = vec![0; pixels.len()];
//! assert!(a.unpack(&mut out));
//! assert_eq!(out, pixels);
//! drop((a, b));
//! assert_eq!(store.stats().distinct, 0);
//! ```

use lean_mem::{decompress, Codec, Compressor};
use lean_sys::PageVec;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// The 64-bit hash of a byte string: four lanes of multiply and rotate over
/// 32 bytes at a time, then the rest, then the length. About 10 GB/s, 3 to 4
/// times the speed of the LZ4 compression that comes before it.
pub fn content_hash(data: &[u8]) -> u64 {
    const P1: u64 = 0x9e37_79b1_85eb_ca87;
    const P2: u64 = 0xc2b2_ae3d_27d4_eb4f;
    const P3: u64 = 0x1656_67b1_9e37_79f9;
    let round = |acc: u64, word: u64| (acc.wrapping_add(word.wrapping_mul(P2))).rotate_left(31).wrapping_mul(P1);
    let mut lanes = [P1.wrapping_add(P2), P2, 0, P1.wrapping_neg()];
    let (blocks, rest) = data.as_chunks::<32>();
    for block in blocks {
        for (lane, word) in lanes.iter_mut().zip(block.as_chunks::<8>().0) {
            *lane = round(*lane, u64::from_le_bytes(*word));
        }
    }
    let mut h = lanes[0].rotate_left(1) ^ lanes[1].rotate_left(7) ^ lanes[2].rotate_left(12) ^ lanes[3].rotate_left(18);
    let (words, tail) = rest.as_chunks::<8>();
    for word in words {
        h = (h ^ round(0, u64::from_le_bytes(*word))).rotate_left(27).wrapping_mul(P1).wrapping_add(P3);
    }
    for byte in tail {
        h = (h ^ u64::from(*byte).wrapping_mul(P3)).rotate_left(11).wrapping_mul(P1);
    }
    h ^= data.len() as u64;
    h ^= h >> 33;
    h = h.wrapping_mul(P2);
    h ^= h >> 29;
    h = h.wrapping_mul(P3);
    h ^ h >> 32
}

struct Packed {
    width: u32,
    height: u32,
    codec: Codec,
    /// Bytes before packing. Less than `width * height * 4` if rows of one
    /// colour were taken out first; see [`fold`].
    raw: usize,
    hash: u64,
    /// On memory of its own, so that dropping the last holder gives it back.
    data: PageVec<u8>,
    /// How many [`SharedTile`]s have it, changed only under the lock of the
    /// store. The count of the `Arc` cannot tell that: it falls after a drop
    /// has looked, so two that drop at once would both see the other.
    holders: AtomicUsize,
}

impl Packed {
    fn is(&self, width: u32, height: u32, codec: Codec, raw: usize, bytes: &[u8]) -> bool {
        (self.width, self.height, self.codec, self.raw) == (width, height, codec, raw) && self.data[..] == *bytes
    }
}

#[derive(Default)]
struct State {
    /// By the hash of the packed bytes. Almost always one tile each.
    buckets: HashMap<u64, Vec<Arc<Packed>>>,
    distinct: usize,
    bytes: usize,
    hits: u64,
    misses: u64,
    /// Hits on a hash whose bytes were not equal.
    collisions: u64,
}

struct Inner(Mutex<State>);

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// What a store holds, and how well it has done.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct TileStoreStats {
    /// Different packed tiles that are held.
    pub distinct: usize,
    /// Bytes of them: each counted once, however many tiles share it.
    pub bytes: usize,
    /// Tiles given to the store that were already there.
    pub hits: u64,
    /// Tiles given to the store that were new.
    pub misses: u64,
    /// Equal hashes of different tiles; expected to be 0.
    pub collisions: u64,
}

/// Packed tiles, each once. Cheap to clone; clones are the same store, usable
/// from any thread. Holds a tile only as long as some [`SharedTile`] does.
#[derive(Clone)]
pub struct TileStore(Arc<Inner>);

impl Default for TileStore {
    fn default() -> Self {
        Self::new()
    }
}

/// A packed tile, shared by all that hold it. Clones are the same tile. When
/// the last one is dropped the store forgets the tile and its memory is freed.
pub struct SharedTile {
    packed: Arc<Packed>,
    store: Arc<Inner>,
}

impl TileStore {
    /// An empty store.
    pub fn new() -> Self {
        TileStore(Arc::new(Inner(Mutex::new(State::default()))))
    }

    /// Takes a tile that is packed already: `codec` and `packed` as
    /// [`Compressor::compress`] made them from `width * height` pixels of four
    /// bytes. Returns the tile that is in the store if there is an equal one,
    /// else a new one. The caller can drop its bytes.
    pub fn intern(&self, width: u32, height: u32, codec: Codec, packed: &[u8]) -> SharedTile {
        self.take(width, height, codec, width as usize * height as usize * 4, packed)
    }

    fn take(&self, width: u32, height: u32, codec: Codec, raw: usize, packed: &[u8]) -> SharedTile {
        let hash = content_hash(packed);
        let mut state = self.0.lock();
        let bucket = state.buckets.entry(hash).or_default();
        let mut found = bucket.iter().find(|p| p.is(width, height, codec, raw, packed)).cloned();
        let other = found.is_none() && !bucket.is_empty();
        if found.is_none() {
            let new = Arc::new(Packed { width, height, codec, raw, hash, data: PageVec::from(packed), holders: AtomicUsize::new(0) });
            bucket.push(new.clone());
            found = Some(new);
        }
        let packed = found.expect("set above");
        // Holders before this one mean it was there.
        if packed.holders.fetch_add(1, Ordering::Relaxed) > 0 {
            state.hits += 1;
        } else {
            state.misses += 1;
            state.distinct += 1;
            state.bytes += packed.data.len();
            if other {
                state.collisions += 1;
            }
        }
        drop(state);
        SharedTile { packed, store: self.0.clone() }
    }

    /// Packs `width * height` premultiplied RGBA pixels with LZ4 and interns
    /// them. `None` if that saves less than half, so the caller should keep
    /// the pixels as they are. The LZ4 work is done before the store is
    /// locked and again for equal tiles; the hash costs less than a tenth of it.
    ///
    /// Rows of one colour are taken out first (see [`fold`]), which makes the
    /// result 5 to 10 % smaller on pages of text. Tiles made this way must be
    /// unpacked with [`SharedTile::unpack`].
    pub fn pack(&self, width: u32, height: u32, rgba: &[u8], packer: &mut Compressor) -> Option<SharedTile> {
        if rgba.len() != width as usize * height as usize * 4 {
            return None;
        }
        let folded = fold(rgba, width as usize);
        let from = folded.as_deref().unwrap_or(rgba);
        let mut out = Vec::new();
        let codec = packer.compress(Codec::Fast, from, &mut out);
        (out.len() <= rgba.len() / 2).then(|| self.take(width, height, codec, from.len(), &out))
    }

    /// Bytes and counters.
    pub fn stats(&self) -> TileStoreStats {
        let s = self.0.lock();
        TileStoreStats { distinct: s.distinct, bytes: s.bytes, hits: s.hits, misses: s.misses, collisions: s.collisions }
    }
}

impl SharedTile {
    /// Width in pixels.
    pub fn width(&self) -> u32 {
        self.packed.width
    }

    /// Height in pixels.
    pub fn height(&self) -> u32 {
        self.packed.height
    }

    /// The packed bytes. For tiles from [`TileStore::pack`] they are not the
    /// pixels packed as they are: use [`unpack`](Self::unpack).
    pub fn bytes(&self) -> &[u8] {
        &self.packed.data
    }

    /// How the bytes are packed.
    pub fn codec(&self) -> Codec {
        self.packed.codec
    }

    /// How many tiles hold this one, this included.
    pub fn holders(&self) -> usize {
        self.packed.holders.load(Ordering::Relaxed)
    }

    /// Whether both are the one tile in the store.
    pub fn is_same(&self, other: &SharedTile) -> bool {
        Arc::ptr_eq(&self.packed, &other.packed)
    }

    /// Unpacks into `out`, which must have `width * height * 4` bytes. Returns
    /// whether that worked.
    pub fn unpack(&self, out: &mut [u8]) -> bool {
        let want = self.packed.width as usize * self.packed.height as usize * 4;
        if out.len() != want {
            return false;
        }
        if self.packed.raw == want {
            return decompress(self.packed.codec, &self.packed.data, out).is_ok();
        }
        FOLDED.with(|scratch| {
            let mut scratch = scratch.borrow_mut();
            scratch.resize(self.packed.raw, 0);
            decompress(self.packed.codec, &self.packed.data, &mut scratch).is_ok()
                && unfold(&scratch, self.packed.width as usize, out)
        })
    }
}

thread_local! {
    static FOLDED: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Takes the rows of one colour out of a tile: a bit for each row (set for
/// those), the colours of those rows, then the other rows. `None` if no row has
/// one colour or the result would not be shorter. LZ4 already packs such a row
/// to a few bytes, but still reads and writes it; this makes the packed tile 5
/// to 10 % smaller on pages of text (`examples/tilebench.rs`) for about 10 us
/// on each pack and each unpack.
fn fold(rgba: &[u8], width: usize) -> Option<Vec<u8>> {
    let stride = width * 4;
    if stride == 0 || rgba.len() % stride != 0 {
        return None;
    }
    let rows = rgba.len() / stride;
    let one = |row: &[u8]| row.as_chunks::<4>().0.iter().all(|p| *p == row[..4]);
    let solid = rgba.chunks_exact(stride).filter(|r| one(r)).count();
    let head = rows.div_ceil(8);
    if solid == 0 || head + solid * 4 >= solid * stride {
        return None;
    }
    let mut out = vec![0u8; head];
    out.reserve(rgba.len() - solid * (stride - 4));
    for (i, row) in rgba.chunks_exact(stride).enumerate() {
        if one(row) {
            out[i / 8] |= 1 << (i % 8);
            out.extend_from_slice(&row[..4]);
        }
    }
    for (i, row) in rgba.chunks_exact(stride).enumerate() {
        if out[i / 8] >> (i % 8) & 1 == 0 {
            out.extend_from_slice(row);
        }
    }
    Some(out)
}

/// The reverse of [`fold`]; `false` if `folded` does not fit `out`.
fn unfold(folded: &[u8], width: usize, out: &mut [u8]) -> bool {
    let stride = width * 4;
    if stride == 0 || out.len() % stride != 0 {
        return false;
    }
    let rows = out.len() / stride;
    let Some((head, rest)) = folded.split_at_checked(rows.div_ceil(8)) else { return false };
    let solid = head.iter().map(|b| b.count_ones() as usize).sum::<usize>();
    let Some((colours, mut plain)) = rest.split_at_checked(solid * 4) else { return false };
    if plain.len() != (rows - solid.min(rows)) * stride {
        return false;
    }
    let mut colours = colours.as_chunks::<4>().0.iter();
    for (i, row) in out.chunks_exact_mut(stride).enumerate() {
        if head[i / 8] >> (i % 8) & 1 == 1 {
            let Some(c) = colours.next() else { return false };
            row.as_chunks_mut::<4>().0.fill(*c);
        } else {
            let (now, later) = plain.split_at(stride);
            row.copy_from_slice(now);
            plain = later;
        }
    }
    true
}

impl Clone for SharedTile {
    fn clone(&self) -> Self {
        // Under the lock, so that a drop that is removing the tile sees it.
        let _state = self.store.lock();
        self.packed.holders.fetch_add(1, Ordering::Relaxed);
        SharedTile { packed: self.packed.clone(), store: self.store.clone() }
    }
}

impl Drop for SharedTile {
    fn drop(&mut self) {
        let mut state = self.store.lock();
        if self.packed.holders.fetch_sub(1, Ordering::Relaxed) != 1 {
            return;
        }
        let hash = self.packed.hash;
        if let Some(bucket) = state.buckets.get_mut(&hash) {
            bucket.retain(|p| !Arc::ptr_eq(p, &self.packed));
            if bucket.is_empty() {
                state.buckets.remove(&hash);
            }
            state.distinct -= 1;
            state.bytes -= self.packed.data.len();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixels(w: u32, h: u32, seed: u32) -> Vec<u8> {
        (0..w * h * 4).map(|i| ((i / 5).wrapping_mul(seed | 1) >> 3) as u8).collect()
    }

    #[test]
    fn equal_tiles_are_one() {
        let store = TileStore::new();
        let mut packer = Compressor::new();
        let a = store.pack(32, 32, &pixels(32, 32, 1), &mut packer).unwrap();
        let b = store.pack(32, 32, &pixels(32, 32, 1), &mut packer).unwrap();
        let c = store.pack(32, 32, &pixels(32, 32, 2), &mut packer).unwrap();
        assert!(a.is_same(&b) && !a.is_same(&c));
        assert_eq!((a.holders(), c.holders()), (2, 1));
        let s = store.stats();
        assert_eq!((s.distinct, s.hits, s.misses, s.collisions), (2, 1, 2, 0));
        assert_eq!(s.bytes, a.bytes().len() + c.bytes().len());
        let d = a.clone();
        assert_eq!(d.holders(), 3);
        drop((a, b));
        assert_eq!(store.stats().distinct, 2);
        drop(d);
        assert_eq!(store.stats().distinct, 1);
        drop(c);
        assert_eq!(store.stats(), TileStoreStats { hits: 1, misses: 2, ..Default::default() });
    }

    #[test]
    fn same_bytes_of_another_size_are_another_tile() {
        let store = TileStore::new();
        let mut packer = Compressor::new();
        let data = pixels(32, 32, 3);
        let a = store.pack(32, 32, &data, &mut packer).unwrap();
        // Pixels that pack to the same bytes cannot differ in length, but the
        // size is part of the identity all the same.
        let b = store.intern(16, 64, a.codec(), a.bytes());
        assert!(!a.is_same(&b));
        let mut out = vec![0; data.len()];
        assert!(b.unpack(&mut out) && out == data);
        assert_eq!(store.stats().collisions, 1);
    }

    #[test]
    fn a_hash_collision_is_told_apart_by_the_bytes() {
        // Two tiles in one bucket, as if their hashes were equal.
        let store = TileStore::new();
        let mut packer = Compressor::new();
        let smooth = |seed: u32| -> Vec<u8> { (0..64 * 64 * 4).map(|i: u32| ((i / 16) ^ seed) as u8).collect() };
        let (a, b) = (smooth(5), smooth(9));
        let ta = store.pack(64, 64, &a, &mut packer).unwrap();
        let tb = store.pack(64, 64, &b, &mut packer).unwrap();
        {
            let mut state = store.0.lock();
            // a first, so that taking the first of the bucket would be wrong.
            state.buckets.insert(tb.packed.hash, vec![ta.packed.clone(), tb.packed.clone()]);
        }
        // Looking up b finds a bucket with a and b, compares, and takes b.
        let again = store.pack(64, 64, &b, &mut packer).unwrap();
        assert!(again.is_same(&tb) && !again.is_same(&ta));
        let mut out = vec![0; b.len()];
        assert!(again.unpack(&mut out) && out == b);
        // A third, unseen tile in the same bucket is added, not confused.
        let c = smooth(11);
        let tc = store.pack(64, 64, &c, &mut packer).unwrap();
        assert!(!tc.is_same(&ta) && !tc.is_same(&tb));
        assert_eq!(store.stats().distinct, 3);
    }

    #[test]
    fn dense_tiles_are_not_taken() {
        let store = TileStore::new();
        let mut noise = 12345u32;
        let data: Vec<u8> = (0..64 * 64 * 4)
            .map(|_| {
                noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (noise >> 24) as u8
            })
            .collect();
        assert!(store.pack(64, 64, &data, &mut Compressor::new()).is_none());
        assert_eq!(store.stats(), TileStoreStats::default());
    }

    #[test]
    fn threads_share_and_release() {
        let store = TileStore::new();
        let data = pixels(64, 64, 7);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let mut packer = Compressor::new();
                    let mut held = Vec::new();
                    for i in 0..200 {
                        let tile = store.pack(64, 64, &data, &mut packer).unwrap();
                        let other = store.pack(64, 64, &pixels(64, 64, 100 + i % 5), &mut packer).unwrap();
                        held.push(tile);
                        if i % 3 == 0 {
                            held.clear();
                        }
                        drop(other);
                    }
                });
            }
        });
        assert_eq!(store.stats().distinct, 0);
        assert_eq!(store.stats().bytes, 0);
        assert_eq!(store.stats().collisions, 0);
    }

    #[test]
    fn rows_of_one_colour_come_back() {
        let mut r = 1u32;
        let mut next = move || {
            r = r.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (r >> 24) as u8
        };
        for (w, h) in [(1usize, 9usize), (2, 5), (7, 16), (64, 33), (256, 256)] {
            for pattern in 0..4 {
                let mut tile = Vec::new();
                for y in 0..h {
                    let solid = match pattern {
                        0 => false,
                        1 => true,
                        2 => y % 3 == 0,
                        _ => y < h / 2,
                    };
                    let c = [next(), next(), next(), 255];
                    for x in 0..w {
                        tile.extend_from_slice(&if solid || x == 0 { c } else { [next() % 4, 0, 0, 255] });
                    }
                }
                let mut folded = fold(&tile, w);
                if let Some(f) = &folded {
                    assert!(f.len() < tile.len());
                    let mut out = vec![0; tile.len()];
                    assert!(unfold(f, w, &mut out));
                    assert_eq!(out, tile, "{w}x{h} pattern {pattern}");
                    // Cut or longer: refused, never a panic.
                    assert!(!unfold(&f[..f.len() - 1], w, &mut out));
                    folded.as_mut().unwrap().push(0);
                    assert!(!unfold(folded.as_ref().unwrap(), w, &mut out));
                }
                // The way through the store.
                let store = TileStore::new();
                if let Some(t) = store.pack(w as u32, h as u32, &tile, &mut Compressor::new()) {
                    let mut out = vec![0; tile.len()];
                    assert!(t.unpack(&mut out));
                    assert_eq!(out, tile, "{w}x{h} pattern {pattern} through the store");
                }
            }
        }
        // Damage: never a panic.
        for len in 0..40 {
            let junk: Vec<u8> = (0..len).map(|i| (i * 37) as u8).collect();
            unfold(&junk, 3, &mut [0; 48]);
            unfold(&junk, 0, &mut [0; 48]);
        }
    }

    #[test]
    fn the_hash_sees_every_byte_and_the_length() {
        let base: Vec<u8> = (0..300u32).map(|i| (i * 7) as u8).collect();
        let h = content_hash(&base);
        for i in 0..base.len() {
            let mut b = base.clone();
            b[i] ^= 1;
            assert_ne!(content_hash(&b), h, "byte {i}");
        }
        for n in 0..base.len() {
            assert_ne!(content_hash(&base[..n]), h);
        }
        assert_ne!(content_hash(&[0; 32]), content_hash(&[0; 33]));
    }
}
