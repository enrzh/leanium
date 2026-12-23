//! Compaction and compression: how Leanium keeps data that is not needed right
//! now small (ARCHITECTURE.md, memory rule 7).
//!
//! The crate knows nothing about documents, styles or pixels. It provides:
//!
//! - [`CompressedBytes`], [`CompressedStr`]: text held compressed in chunks,
//!   read through a shared, budgeted [`HotBlocks`] cache.
//! - [`BudgetedCache`]: the cache all subsystems use; byte costs, eviction, pinning.
//! - [`PressureController`]: turns memory pressure into short reclaim steps.
//! - [`MemoryAccount`], [`Charge`], [`account`]: memory by tab and by kind.
//! - [`Frozen`]: the arrays of a document packed in place, for frozen tabs.
//! - [`SnapshotWriter`], [`Snapshot`]: a container for snapshots, and
//!   [`tree`], an encoder for trees with names, attributes and text.
//! - [`compact_ids`], [`ChunkedVec`]: closing holes in arenas addressed by `u32`.
//! - [`PageVec`], [`PageString`] (from `lean_sys`): contiguous arrays that own
//!   whole pages and give them back to the OS when dropped or shrunk.
//! - [`StrPool`]: storing repeated strings once, with copy-on-write edits,
//!   dead-byte accounting and compaction.
//!
//! Nothing here panics on damaged input; decoding returns [`MemError`].
//!
//! # Adoption so far
//!
//! - `lean_paint` keeps its glyph cache and decoded images in a
//!   [`BudgetedCache`] and offers `FontReclaim` and `ImageReclaim`, which
//!   implement [`Reclaimable`] for the [`ReclaimStage::TrimCaches`] stage
//!   (register them as [`Visibility::Foreground`]: they run at Critical, or as
//!   background handlers to trim at Moderate). `tests/paint_pressure.rs`
//!   shows the whole round trip.
//! - With the `os-pressure` feature, `lean_sys::OsPressure` is a
//!   [`PressureSource`] (macOS memorystatus level, Linux PSI or
//!   `MemAvailable`, plus footprint thresholds). `lean_sys` does not depend
//!   on this crate; the dependency points from here to there.
//! - Still open: `lean_layout`'s shaped-text cache
//!   (`LayoutResult::purge_caches`), the net cache and a raster tile cache
//!   have no handler yet.
//!
//! # Which arena to use
//!
//! What is freed to macOS' malloc stays in the process: a document of 100k
//! elements held 10 MB and left 12.7 MB behind when it was dropped. With its
//! stores on [`PageVec`] it leaves under 0.5 MB, at the same speed. `lean_dom`,
//! the tables of `lean_style`, the arenas and caches of `lean_layout` and the
//! bodies in `lean_net` use it. How to adopt it elsewhere:
//!
//! - Records without heap data (`T: Copy`), appended while a page loads and
//!   freed together with it: [`PageVec`]. It is a contiguous slice, so reads,
//!   loops and `&v[a..b]` are those of a `Vec`; replace `Vec<T>`, `vec![x]`
//!   (`PageVec::from(&[x][..])`) and `capacity() * size_of::<T>()` in memory
//!   reports ([`PageVec::bytes`]), and drop hand-written growth policies. Text:
//!   [`PageString`] with `u32` spans.
//! - Records that own heap data (`Rc`, `Vec`, `Box`): the array itself may be a
//!   [`ChunkedVec`], but what the records own still goes through malloc. Move
//!   it to a second `PageVec` and keep `(start, len)` in the record.
//! - Slots that must be given back one by one while others stay: [`ChunkedVec`].
//! - Tables that are filled while computing and dropped at the end leave as
//!   much behind as those that stay. A `HashMap` from small numbers to plain
//!   records can be two `PageVec`s (`BoxMap` in `lean_layout`).
//! - Fresh pages cost about 1 µs each when they are first written, which
//!   memory that malloc kept from before does not. Hence no `PageVec` for what
//!   is made again and again.
//! - Not for many small arrays that are alive together: up to 32 KB a
//!   `PageVec` is a heap block, above it is rounded up to pages (16 KB on
//!   macOS) and reserves address space.
//!
//! # Freezing a document in memory
//!
//! [`Freeze`], [`Frozen`] and [`FrozenArenas`] (from `lean_sys`) pack all page-backed
//! arrays of an owner into one block and put them back at the same addresses,
//! so that ids, offsets and spans need no fix-ups. The owner names its arrays:
//!
//! ```ignore
//! // lean_dom, document.rs. `arena()` returns `&mut self.buf` or `&mut self.data`.
//! impl lean_sys::Freeze for Document {
//!     fn arenas(&mut self, visit: &mut dyn FnMut(&mut dyn lean_sys::Arena)) {
//!         visit(&mut self.nodes);
//!         visit(&mut self.elements);
//!         visit(&mut self.free_elements);
//!         visit(self.attrs.arena());     // SlicePool::arena -> &mut PageVec<T>
//!         visit(self.classes.arena());
//!         visit(self.values.arena());    // ValueArena::arena -> &mut PageString
//!         visit(self.text.arena());      // StrArena::arena -> &mut PageString
//!         self.interner.arenas(visit);   // text, ends, table.slots
//!     }
//! }
//! ```
//!
//! `lean_layout`'s `LayoutResult` does the same with the arrays of its `Tree`.
//! `StyleMap` gains next to nothing: its bulk are `Rc`s on the heap.
//!
//! Measured with such a patch (Apple M6, release, medians; `examples/freeze.rs`
//! shows about the same with copies of the stores):
//!
//! | | before | frozen | freeze | thaw |
//! |---|---|---|---|---|
//! | Wikipedia article, 7.7k nodes: document | 0.62 MB | 0.20 MB | 1.1 ms | 0.35 ms |
//! | the same: layout | 0.47 MB | 0.16 MB | 0.9 ms | 0.3 ms (laying out: 40 ms, fonts cold) |
//! | GitHub repository, 3.1k nodes: document | 0.37 MB | 0.13 MB | 0.8 ms | 0.2 ms |
//! | 100k paragraphs, 248k nodes: document | 13.7 MB | 4.0 MB | 15 ms | 3.5 to 4.4 ms |
//! | the same: layout | 23.2 MB | 6.0 MB | 18 ms | 5 ms |
//!
//! While it is frozen a document must not be reached by anything: scripts,
//! timers, the collection of wrappers, hit tests. [`Frozen`] owns it and so
//! guarantees that; if it is shared (`Rc<RefCell<Document>>`), swap in an empty
//! one with `std::mem::take` or use [`FrozenArenas`] in place, where a read
//! finds nothing or panics on an index.
//!
//! For a snapshot that outlives the process, [`SnapshotWriter`] and [`tree`]
//! exist; static atoms and node ids make that a different, slower format.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(feature = "codec-bench")]
use {ruzstd as _, zstd as _}; // used by an example

mod account;
mod cache;
mod chunked;
mod codec;
mod compact;
mod compressed;
mod dedup;
mod error;
mod pressure;
mod snapshot;
pub mod tree;

pub use account::{
    account, memory_by_kind, Charge, EnteredAccount, MemoryAccount, MemoryKind, MemoryUsage,
};
pub use cache::{BudgetedCache, CacheStats};
pub use chunked::ChunkedVec;
pub use codec::{decompress, Codec, Compressor};
pub use compact::{compact_ids, IdRemap};
pub use compressed::{BytesRef, CompressedBytes, CompressedStr, HotBlocks, StrRef, DEFAULT_CHUNK};
pub use dedup::{DedupStats, SpanRemap, StrPool, StrSpan};
pub use error::MemError;
pub use lean_sys::{Arena, Freeze, Frozen, FrozenArenas, PageString, PageVec, ThawError};
pub use pressure::{
    FootprintSource, HandlerId, MemoryPressure, PressureConfig, PressureController, PressureSource,
    ReclaimAction, ReclaimReport, ReclaimStage, Reclaimable, Reclaimed, StepBudget, Visibility,
};
pub use snapshot::{Column, SectionReader, SectionWriter, Snapshot, SnapshotWriter, Tag};
