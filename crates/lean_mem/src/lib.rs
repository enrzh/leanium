//! Compaction and compression: how Leanium keeps data that is not needed right
//! now small (ARCHITECTURE.md, memory rule 7).
//!
//! The crate knows nothing about documents, styles or pixels. It provides:
//!
//! - [`CompressedBytes`], [`CompressedStr`]: text held compressed in chunks,
//!   read through a shared, budgeted [`HotBlocks`] cache.
//! - [`BudgetedCache`]: the cache all subsystems use; byte costs, eviction, pinning.
//! - [`PressureController`]: turns memory pressure into short reclaim steps.
//! - [`SnapshotWriter`], [`Snapshot`]: the container for frozen tabs, and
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
//! # What a crate must expose to be frozen and thawed
//!
//! [`tree`] freezes a document through `lean_dom`'s public API today, but thawing
//! replays every mutation and renumbers nodes. For a thaw that is fast and keeps
//! `NodeId`s valid (JS wrappers, style and layout tables, focus and selection
//! refer to them), `lean_dom` has to write and read its stores directly:
//!
//! | store in `Document` | record | as columns |
//! |---|---|---|
//! | `nodes` | 32 bytes | `parent`, `first`, `last`, `prev`, `next` as [`Column::DeltaPrev`]; `kind`, `ns`, `flags`, `b` as [`Column::Varint`]; `a` as `DeltaPrev` |
//! | `free`, `live` | two `u32` | plain values (or rebuild the free list, as `shrink_to_fit` does) |
//! | `elements`, `free_elements` | 16 and 4 bytes | one column per field |
//! | `attrs`, `classes` (`data` of each `SlicePool`) | 8 and 4 bytes | one column per field |
//! | `attrs.free`, `classes.free` | `u32` lists | one column per capacity class |
//! | `values`, `text` (`buf` and `dead` of the `ValueArena` and the `StrArena`) | bytes | [`SectionWriter::bytes`] and one value |
//! | `interner.text`, `interner.ends` | bytes, `u32` | bytes and `DeltaPrev`; the hash table is rebuilt, because its hasher is keyed per process |
//! | `doctypes`, `templates` | rare maps | key column and values, sorted by key |
//! | `quirks`, `html`, `scripting` | flags | one byte each |
//!
//! Static atoms are indices into a table compiled into `lean_dom`. The section
//! version must change whenever that table does, or a snapshot written by
//! another build would resolve to wrong names. Because a snapshot may be
//! damaged, the reader has to check every index against the length of the store
//! it points into, and spans against UTF-8 boundaries, before building a `Document`.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(feature = "codec-bench")]
use {ruzstd as _, zstd as _}; // used by an example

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

pub use cache::{BudgetedCache, CacheStats};
pub use chunked::ChunkedVec;
pub use codec::{decompress, Codec, Compressor};
pub use compact::{compact_ids, IdRemap};
pub use compressed::{BytesRef, CompressedBytes, CompressedStr, HotBlocks, StrRef, DEFAULT_CHUNK};
pub use dedup::{DedupStats, SpanRemap, StrPool, StrSpan};
pub use error::MemError;
pub use lean_sys::{PageString, PageVec};
pub use pressure::{
    FootprintSource, HandlerId, MemoryPressure, PressureConfig, PressureController, PressureSource,
    ReclaimAction, ReclaimReport, ReclaimStage, Reclaimable, Reclaimed, StepBudget, Visibility,
};
pub use snapshot::{Column, SectionReader, SectionWriter, Snapshot, SnapshotWriter, Tag};
