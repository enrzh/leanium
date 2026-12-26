//! Freezing: the page-backed arrays of a document packed into one block, and
//! put back at the same addresses.
//!
//! An owner implements [`Freeze`] by naming its arrays, once, for both
//! directions:
//!
//! ```
//! use lean_sys::{Arena, Freeze, Frozen, PageString, PageVec};
//!
//! struct Doc { nodes: PageVec<[u32; 8]>, text: PageString }
//!
//! impl Freeze for Doc {
//!     fn arenas(&mut self, visit: &mut dyn FnMut(&mut dyn Arena)) {
//!         visit(&mut self.nodes);
//!         visit(&mut self.text);
//!     }
//! }
//!
//! # let mut doc = Doc { nodes: PageVec::new(), text: PageString::new() };
//! # doc.nodes.resize(50_000, [7; 8]);
//! let at = doc.nodes.as_ptr();
//! let frozen = Frozen::new(doc);           // cannot be read or changed now
//! assert!(frozen.bytes() < 100_000);
//! let doc = frozen.thaw().unwrap();
//! assert_eq!(doc.nodes.as_ptr(), at);      // as before, in the same place
//! ```
//!
//! What stays as it is: indices and offsets into the arrays, the address of
//! every array that owns pages (its address range stays reserved), and all the
//! owner has outside of its arrays (maps, boxes, flags), which is not packed.
//! What an owner has to observe: nothing may refer to an element by address
//! *while* it is frozen, which the borrow checker sees to unless `unsafe` code
//! keeps addresses.
//!
//! The arrays are cut into chunks of 64 KB, turned into columns where that
//! helps (see [`Filter`]) and compressed with LZ4. The block never leaves the
//! process, so it has no checksum. For a snapshot that is written to disk see
//! `lean_mem::SnapshotWriter`.

use std::any::TypeId;
use std::fmt;

use crate::{PageString, PageVec};

/// Bytes packed at a time, rounded down to whole records.
const CHUNK: usize = 64 * 1024;
/// Set in the length of a chunk that is stored as it is.
const STORED: u32 = 1 << 31;
/// Arenas from this size on are unpacked by two threads or more.
const PARALLEL: usize = 1 << 20;

mod sealed {
    use std::any::TypeId;

    /// What freezing needs of an array. Not nameable outside of the crate.
    pub trait Raw {
        /// The type of the array: what its bytes mean.
        fn key(&self) -> TypeId;
        /// Size of a record.
        fn stride(&self) -> usize;
        /// Number of records.
        fn records(&self) -> usize;
        fn raw(&mut self) -> &[u8];
        fn empty(&mut self);
        /// # Safety
        /// When `fill` returns true it must have written what [`raw`](Self::raw)
        /// gave for an array of the same [`key`](Self::key) with `n` records.
        unsafe fn put(&mut self, n: usize, fill: &mut dyn FnMut(&mut [u8]) -> bool) -> bool;
    }
}
use sealed::Raw;

/// An array that can be frozen: a [`PageVec`] or a [`PageString`].
pub trait Arena: Raw {}

impl<T: Copy + 'static> Raw for PageVec<T> {
    fn key(&self) -> TypeId {
        TypeId::of::<Self>()
    }
    fn stride(&self) -> usize {
        size_of::<T>()
    }
    fn records(&self) -> usize {
        self.len()
    }
    fn raw(&mut self) -> &[u8] {
        self.raw_bytes()
    }
    fn empty(&mut self) {
        self.vacate()
    }
    unsafe fn put(&mut self, n: usize, fill: &mut dyn FnMut(&mut [u8]) -> bool) -> bool {
        // SAFETY: passed on to the caller.
        unsafe { self.refill(n, fill) }
    }
}
impl<T: Copy + 'static> Arena for PageVec<T> {}

impl Raw for PageString {
    fn key(&self) -> TypeId {
        TypeId::of::<Self>()
    }
    fn stride(&self) -> usize {
        1
    }
    fn records(&self) -> usize {
        self.len()
    }
    fn raw(&mut self) -> &[u8] {
        self.buffer().raw_bytes()
    }
    fn empty(&mut self) {
        self.buffer().vacate()
    }
    unsafe fn put(&mut self, n: usize, fill: &mut dyn FnMut(&mut [u8]) -> bool) -> bool {
        // SAFETY: passed on to the caller; the bytes of a string of this type
        // are UTF-8, which the caller vouches for.
        unsafe { self.buffer().refill(n, fill) }
    }
}
impl Arena for PageString {}

/// A type whose bulk is in [`PageVec`]s and [`PageString`]s.
pub trait Freeze {
    /// Calls `visit` with each of the arrays, always the same ones in the same
    /// order. An array that is left out keeps its memory; one that can be
    /// rebuilt more cheaply (a hash table) is better dropped and rebuilt.
    fn arenas(&mut self, visit: &mut dyn FnMut(&mut dyn Arena));
}

/// Why something could not be thawed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThawError {
    /// [`Freeze::arenas`] named other arrays than when it was frozen.
    OtherArenas,
    /// An array got contents in the meantime.
    Changed,
    /// The packed data is damaged. Only broken memory can cause this.
    Damaged,
}

impl fmt::Display for ThawError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ThawError::OtherArenas => "the arrays are not those that were frozen",
            ThawError::Changed => "an array was changed while it was frozen",
            ThawError::Damaged => "the packed data is damaged",
        })
    }
}

impl std::error::Error for ThawError {}

/// How the bytes of a chunk are arranged before they are compressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Filter {
    /// As they are: text, and records whose size is not a multiple of 4.
    Plain,
    /// For records of `u32`-sized fields: the bytes of a field one after the
    /// other, by position in the number. Fields that rarely change, and the
    /// upper bytes of all, become long runs.
    Planes,
    /// Like `Planes`, of the difference to the same field one record before:
    /// for links and offsets, which mostly grow evenly.
    Deltas,
}

struct Part {
    key: TypeId,
    stride: usize,
    records: usize,
    filter: Filter,
    /// Where its chunks start in the block.
    at: usize,
}

impl Part {
    fn chunk(&self) -> usize {
        (CHUNK / self.stride).max(1) * self.stride
    }
}

/// The contents of the arrays of one owner, packed. The owner keeps the empty
/// arrays. [`Frozen`] is the safer form for owners that can be moved.
pub struct FrozenArenas {
    /// Chunks, each after its packed length.
    block: PageVec<u8>,
    parts: Vec<Part>,
    raw: usize,
}

impl FrozenArenas {
    /// Packs the arrays of `owner` and empties them. Array by array, so that
    /// little more memory is needed than before.
    ///
    /// Until [`thaw`](Self::thaw) the owner looks as if it had just been made:
    /// reading it is no error but finds nothing.
    pub fn freeze(owner: &mut dyn Freeze) -> FrozenArenas {
        let mut frozen = FrozenArenas {
            block: PageVec::new(),
            parts: Vec::new(),
            raw: 0,
        };
        let mut work = Work::default();
        owner.arenas(&mut |arena| {
            frozen.pack(arena, &mut work);
            arena.empty();
        });
        frozen.block.shrink_to_fit();
        frozen
    }

    fn pack(&mut self, arena: &mut dyn Arena, work: &mut Work) {
        let mut part = Part {
            key: arena.key(),
            stride: arena.stride(),
            records: arena.records(),
            filter: Filter::Plain,
            at: self.block.len(),
        };
        let raw = arena.raw();
        self.raw += raw.len();
        if part.stride.is_multiple_of(4) {
            // The first chunk decides for all.
            let sample = &raw[..raw.len().min(part.chunk())];
            let size = |filter, work: &mut Work| work.pack(sample, part.stride, filter).len();
            part.filter = [Filter::Plain, Filter::Planes, Filter::Deltas]
                .into_iter()
                .min_by_key(|&f| size(f, work))
                .unwrap_or(Filter::Plain);
        }
        for chunk in raw.chunks(part.chunk()) {
            let packed = work.pack(chunk, part.stride, part.filter);
            let (head, body) = if packed.len() < chunk.len() {
                (packed.len() as u32, packed)
            } else {
                (chunk.len() as u32 | STORED, chunk)
            };
            self.block.extend_from_slice(&head.to_le_bytes());
            self.block.extend_from_slice(body);
        }
        self.parts.push(part);
    }

    /// Fills the arrays of `owner` again, which must be the one that was
    /// frozen, or another with the same arrays, all empty. After an error the
    /// arrays are empty and the packed data is still there.
    pub fn thaw(&self, owner: &mut dyn Freeze) -> Result<(), ThawError> {
        let mut parts = self.parts.iter();
        let mut result = Ok(());
        owner.arenas(&mut |arena| {
            let fits = parts.next().is_some_and(|p| p.key == arena.key());
            if !fits {
                result = Err(ThawError::OtherArenas);
            } else if arena.records() != 0 && result.is_ok() {
                result = Err(ThawError::Changed);
            }
        });
        if parts.next().is_some() {
            result = Err(ThawError::OtherArenas);
        }
        result?;
        let mut parts = self.parts.iter();
        owner.arenas(&mut |arena| {
            // Checked again: `arenas` might answer differently this time.
            let part = parts.next().filter(|p| p.key == arena.key());
            let Some(part) = part.filter(|_| result.is_ok()) else {
                result = result.and(Err(ThawError::OtherArenas));
                return;
            };
            // SAFETY: the array has the type that `part` was packed from.
            // `unpack` reverses `pack`, and the block cannot have changed: it
            // is private and nothing writes to it after `freeze`.
            if !unsafe { arena.put(part.records, &mut |out| self.unpack(part, out)) } {
                result = Err(ThawError::Damaged);
            }
        });
        if parts.next().is_some() {
            result = result.and(Err(ThawError::OtherArenas));
        }
        if result.is_err() {
            owner.arenas(&mut |arena| arena.empty());
        }
        result
    }

    fn unpack(&self, part: &Part, out: &mut [u8]) -> bool {
        let mut rest = &self.block[part.at..];
        let mut jobs = Vec::with_capacity(out.len() / part.chunk() + 1);
        let parallel = out.len() >= PARALLEL;
        for to in out.chunks_mut(part.chunk()) {
            let Some((head, after)) = rest.split_first_chunk::<4>() else {
                return false;
            };
            let head = u32::from_le_bytes(*head);
            let Some((from, after)) = after.split_at_checked((head & !STORED) as usize) else {
                return false;
            };
            jobs.push((head & STORED != 0, from, to));
            rest = after;
        }
        let run = |jobs: &mut [(bool, &[u8], &mut [u8])]| {
            let mut work = Work::default();
            jobs.iter_mut().all(|(stored, from, to)| {
                if *stored {
                    from.len() == to.len() && {
                        to.copy_from_slice(from);
                        true
                    }
                } else {
                    work.unpack(from, part.stride, part.filter, to)
                }
            })
        };
        let threads = if parallel { crate::available_parallelism().min(4) } else { 1 };
        if threads == 1 {
            return run(&mut jobs);
        }
        let share = jobs.len().div_ceil(threads);
        let shares = std::sync::Mutex::new(jobs.chunks_mut(share));
        // Whoever is free takes the next share, so that it also works if the
        // system has no thread left.
        let work = || {
            let mut ok = true;
            loop {
                let next = shares.lock().map(|mut s| s.next());
                match next {
                    Ok(Some(jobs)) => ok &= run(jobs),
                    Ok(None) => return ok,
                    Err(_) => return false,
                }
            }
        };
        std::thread::scope(|s| {
            let start = |_| std::thread::Builder::new().spawn_scoped(s, crate::same_job(work)).ok();
            let others: Vec<_> = (1..threads).filter_map(start).collect();
            let mut ok = work();
            for other in others {
                ok &= other.join().unwrap_or(false);
            }
            ok
        })
    }

    /// Bytes of memory held.
    pub fn bytes(&self) -> usize {
        self.block.bytes() + self.parts.capacity() * size_of::<Part>()
    }

    /// Bytes of the elements that were packed.
    pub fn raw_bytes(&self) -> usize {
        self.raw
    }

    /// See [`PageVec::page_out`]: on Linux the packed data can go to swap.
    pub fn page_out(&self) -> bool {
        self.block.page_out()
    }
}

impl fmt::Debug for FrozenArenas {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrozenArenas")
            .field("arenas", &self.parts.len())
            .field("bytes", &self.bytes())
            .field("raw_bytes", &self.raw)
            .finish()
    }
}

/// An owner with its arrays packed. Nobody can use it before it is thawed.
#[derive(Debug)]
pub struct Frozen<T> {
    owner: T,
    arenas: FrozenArenas,
}

impl<T: Freeze> Frozen<T> {
    /// Packs the arrays of `owner`.
    pub fn new(mut owner: T) -> Self {
        let arenas = FrozenArenas::freeze(&mut owner);
        Frozen { owner, arenas }
    }

    /// The owner as it was. An error means that its [`Freeze`] names other
    /// arrays now than it did before.
    pub fn thaw(mut self) -> Result<T, ThawError> {
        self.arenas.thaw(&mut self.owner)?;
        Ok(self.owner)
    }

    /// Bytes the packed arrays hold. What the owner has besides is not in it.
    pub fn bytes(&self) -> usize {
        self.arenas.bytes()
    }

    /// Bytes of the elements that were packed.
    pub fn raw_bytes(&self) -> usize {
        self.arenas.raw_bytes()
    }

    /// See [`PageVec::page_out`].
    pub fn page_out(&self) -> bool {
        self.arenas.page_out()
    }
}

/// Buffers for one thread.
#[derive(Default)]
struct Work {
    turned: Vec<u8>,
    packed: Vec<u8>,
}

impl Work {
    fn pack(&mut self, raw: &[u8], stride: usize, filter: Filter) -> &[u8] {
        self.packed.resize(lz4_flex::block::get_maximum_output_size(raw.len()), 0);
        let from = match filter {
            Filter::Plain => raw,
            _ => {
                self.turned.resize(raw.len(), 0);
                to_planes(raw, stride, filter == Filter::Deltas, &mut self.turned);
                &self.turned
            }
        };
        // Cannot fail with that much room; if it did, the chunk is stored.
        let n = lz4_flex::block::compress_into(from, &mut self.packed).unwrap_or(self.packed.len());
        &self.packed[..n]
    }

    fn unpack(&mut self, from: &[u8], stride: usize, filter: Filter, out: &mut [u8]) -> bool {
        if filter == Filter::Plain {
            return lz4_flex::block::decompress_into(from, out).is_ok_and(|n| n == out.len());
        }
        self.turned.resize(out.len(), 0);
        let whole = lz4_flex::block::decompress_into(from, &mut self.turned).is_ok_and(|n| n == out.len());
        if whole {
            from_planes(&self.turned, stride, filter == Filter::Deltas, out);
        }
        whole
    }
}

/// `raw` is whole records of `stride` bytes, a multiple of 4.
fn to_planes(raw: &[u8], stride: usize, deltas: bool, out: &mut [u8]) {
    let n = raw.len() / stride;
    if n == 0 {
        return;
    }
    for (field, out) in out.chunks_exact_mut(4 * n).enumerate() {
        let (a, rest) = out.split_at_mut(n);
        let (b, rest) = rest.split_at_mut(n);
        let (c, d) = rest.split_at_mut(n);
        let mut before = 0u32;
        for (i, record) in raw.chunks_exact(stride).enumerate() {
            let v = word(&record[4 * field..]);
            let [w, x, y, z] = v.wrapping_sub(if deltas { before } else { 0 }).to_le_bytes();
            (a[i], b[i], c[i], d[i]) = (w, x, y, z);
            before = v;
        }
    }
}

fn from_planes(planes: &[u8], stride: usize, deltas: bool, out: &mut [u8]) {
    let n = out.len() / stride;
    if n == 0 {
        return;
    }
    for (field, planes) in planes.chunks_exact(4 * n).enumerate() {
        let (a, rest) = planes.split_at(n);
        let (b, rest) = rest.split_at(n);
        let (c, d) = rest.split_at(n);
        let mut before = 0u32;
        let bytes = a.iter().zip(b).zip(c).zip(d);
        for (record, (((&w, &x), &y), &z)) in out.chunks_exact_mut(stride).zip(bytes) {
            let mut v = u32::from_le_bytes([w, x, y, z]);
            if deltas {
                v = v.wrapping_add(before);
                before = v;
            }
            record[4 * field..4 * field + 4].copy_from_slice(&v.to_le_bytes());
        }
    }
}

#[inline]
fn word(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Default)]
    #[repr(C)]
    struct Padded {
        kind: u8,
        link: u32,
        flag: bool,
        name: Option<&'static str>,
    }

    #[derive(Default)]
    struct Owner {
        links: PageVec<[u32; 5]>,
        odd: PageVec<[u8; 3]>,
        text: PageString,
        small: PageVec<u16>,
        none: PageVec<u64>,
        padded: PageVec<Padded>,
        fewer: bool,
    }

    impl Freeze for Owner {
        fn arenas(&mut self, visit: &mut dyn FnMut(&mut dyn Arena)) {
            visit(&mut self.links);
            visit(&mut self.odd);
            visit(&mut self.text);
            visit(&mut self.small);
            if !self.fewer {
                visit(&mut self.none);
            }
            #[cfg(not(miri))]
            visit(&mut self.padded);
        }
    }

    /// Fewer records under Miri, but still more than a chunk.
    const N: u32 = if cfg!(miri) { 4_000 } else { 200_000 };

    fn owner() -> Owner {
        let mut o = Owner::default();
        let mut noise = 1u32;
        for i in 0..N {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            o.links.push([i, i + 1, i / 7, 0, noise]);
            o.odd.push([(noise >> 24) as u8, (noise >> 16) as u8, 5]);
            o.padded.push(Padded {
                kind: i as u8,
                link: i * 3,
                flag: i % 3 == 0,
                name: (i % 5 == 0).then_some("five"),
            });
        }
        while o.text.len() < N as usize * 10 {
            o.text.push_str("äöü some words and some more ");
        }
        o.small.extend(0..100);
        o
    }

    #[test]
    fn everything_comes_back_in_its_place() {
        let (o, same) = (owner(), owner());
        let at = (o.links.as_ptr(), o.odd.as_ptr(), o.text.as_ptr(), o.padded.as_ptr());
        let frozen = Frozen::new(o);
        assert!(frozen.bytes() < frozen.raw_bytes() * 2 / 3, "{frozen:?}", frozen = frozen.arenas);
        assert_eq!(frozen.owner.links.bytes() + frozen.owner.text.bytes_held(), 0);
        assert!(frozen.owner.links.is_empty() && frozen.owner.text.is_empty());
        let mut o = frozen.thaw().unwrap();
        assert!(*o.links == *same.links && *o.odd == *same.odd && *o.text == *same.text);
        assert!(*o.small == *same.small && *o.padded == *same.padded && o.none.is_empty());
        assert_eq!((o.links.as_ptr(), o.odd.as_ptr(), o.text.as_ptr(), o.padded.as_ptr()), at);
        // The arrays go on as ordinary ones.
        o.links.push([1; 5]);
        o.links.truncate(3);
        o.links.shrink_to_fit();
        assert_eq!(*o.links, same.links[..3]);
        let o = Frozen::new(o).thaw().unwrap();
        assert!(*o.links == same.links[..3] && *o.text == *same.text);
    }

    #[test]
    fn what_does_not_fit_is_refused() {
        let mut o = owner();
        let frozen = FrozenArenas::freeze(&mut o);
        o.small.push(1);
        assert_eq!(frozen.thaw(&mut o), Err(ThawError::Changed));
        o.small.clear();
        o.fewer = true;
        assert_eq!(frozen.thaw(&mut o), Err(ThawError::OtherArenas));
        o.fewer = false;
        assert!(o.links.is_empty() && o.text.is_empty());
        assert_eq!(frozen.thaw(&mut o), Ok(()));
        // Another owner with the same arrays may take the contents too.
        let mut other = Owner::default();
        assert_eq!(frozen.thaw(&mut other), Ok(()));
        assert!(*other.links == *o.links && *other.text == *o.text);
    }

    /// Names other arrays each time it is asked.
    struct Shifty(PageVec<u32>, PageVec<bool>, u32);
    impl Freeze for Shifty {
        fn arenas(&mut self, visit: &mut dyn FnMut(&mut dyn Arena)) {
            self.2 += 1;
            if self.2 == 3 {
                visit(&mut self.1);
            } else {
                visit(&mut self.0);
            }
        }
    }

    #[test]
    fn an_owner_that_changes_its_mind_gets_nothing() {
        let mut o = Shifty((0..100).collect(), PageVec::new(), 0);
        let frozen = FrozenArenas::freeze(&mut o);
        assert_eq!(frozen.thaw(&mut o), Err(ThawError::OtherArenas));
        assert!(o.0.is_empty() && o.1.is_empty());
    }

    #[test]
    fn planes_are_reversible() {
        let raw: Vec<u8> = (0..12 * 77u32).map(|i| (i * i % 251) as u8).collect();
        for stride in [4, 12, 44] {
            for deltas in [false, true] {
                let (mut there, mut back) = (vec![0; raw.len()], vec![0; raw.len()]);
                to_planes(&raw, stride, deltas, &mut there);
                from_planes(&there, stride, deltas, &mut back);
                assert_eq!(back, raw);
            }
        }
    }
}
