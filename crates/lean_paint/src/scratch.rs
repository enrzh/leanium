//! Memory that painting needs again and again, kept per thread.
//!
//! A tile takes some hundred kilobytes for its pixels, and the same for each
//! layer, mask and shadow. Up to [`MAX_KEPT`] bytes of that stay for the next
//! picture. They go with the thread, or with [`release_scratch`].

use crate::scan::{Scanner, Span};
use std::cell::RefCell;

/// Bytes that a thread keeps while it paints nothing.
const MAX_KEPT: usize = 1 << 20;
/// Pieces of memory among them.
const MAX_PIECES: usize = 6;
/// Smaller ones are not worth the search.
const MIN_PIECE: usize = 512;
/// Clips that are kept, and the numbers of rows and spans of one.
const MAX_CLIPS: usize = 8;
pub(crate) const MAX_SPANS: usize = 1024;

/// The memory of a clip: the starts of the rows, and the spans.
type Spans = (Vec<u32>, Vec<Span>);

struct Scratch {
    /// The last one was used last.
    pieces: Vec<Vec<u8>>,
    scanner: Option<Scanner>,
    clips: Vec<Spans>,
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = const {
        RefCell::new(Scratch { pieces: Vec::new(), scanner: None, clips: Vec::new() })
    };
}

/// Runs `f` with the memory of this thread, if there still is one.
fn with<T>(f: impl FnOnce(&mut Scratch) -> T) -> Option<T> {
    SCRATCH.try_with(|s| s.try_borrow_mut().ok().map(|mut s| f(&mut s))).ok().flatten()
}

/// So many zeros. Give them back with [`put`].
pub(crate) fn zeros(len: usize) -> Vec<u8> {
    take(len, usize::MAX)
}

/// The same for something that may be kept for long: at most four times as
/// much memory as it needs.
pub(crate) fn zeros_to_keep(len: usize) -> Vec<u8> {
    take(len, len.saturating_mul(4))
}

fn take(len: usize, most: usize) -> Vec<u8> {
    let fits = |v: &Vec<u8>| (len..=most).contains(&v.capacity());
    let found = if len < MIN_PIECE {
        None
    } else {
        with(|s| {
            let found = s.pieces.iter().enumerate().filter(|p| fits(p.1));
            let best = found.min_by_key(|p| p.1.capacity())?.0;
            Some(s.pieces.remove(best))
        })
        .flatten()
    };
    let Some(mut v) = found else {
        return vec![0; len];
    };
    v.clear();
    v.resize(len, 0);
    v
}

/// Takes memory for later.
pub(crate) fn put(v: Vec<u8>) {
    if !(MIN_PIECE..=MAX_KEPT).contains(&v.capacity()) {
        return;
    }
    with(|s| {
        s.pieces.push(v);
        while s.pieces.len() > MAX_PIECES || s.pieces.iter().map(Vec::capacity).sum::<usize>() > MAX_KEPT {
            s.pieces.remove(0);
        }
    });
}

pub(crate) fn scanner() -> Scanner {
    with(|s| s.scanner.take()).flatten().unwrap_or_default()
}

pub(crate) fn put_scanner(mut scanner: Scanner) {
    scanner.shrink();
    with(|s| s.scanner = Some(scanner));
}

pub(crate) fn spans() -> Spans {
    with(|s| s.clips.pop()).flatten().unwrap_or_default()
}

pub(crate) fn put_spans(mut rows: Vec<u32>, mut spans: Vec<Span>) {
    if rows.capacity() > MAX_SPANS || spans.capacity() > MAX_SPANS {
        return;
    }
    rows.clear();
    spans.clear();
    with(|s| {
        if s.clips.len() < MAX_CLIPS {
            s.clips.push((rows, spans));
        }
    });
}

/// Frees the memory that painting keeps on this thread, up to about 1.8 MB,
/// and returns how much it was. The next picture takes a little longer.
/// Threads that end free it by themselves.
pub fn release_scratch() -> usize {
    with(|s| {
        let pieces = std::mem::take(&mut s.pieces);
        let scanner = s.scanner.take();
        let clips = std::mem::take(&mut s.clips);
        let clips = clips.iter().map(|c| c.0.capacity() * size_of::<u32>() + c.1.capacity() * size_of::<Span>());
        pieces.iter().map(Vec::capacity).sum::<usize>() + scanner.map_or(0, |s| s.bytes()) + clips.sum::<usize>()
    })
    .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_comes_back_empty_and_limited() {
        release_scratch();
        put(vec![7; 1000]);
        put(vec![7; 5000]);
        assert!(zeros_to_keep(600).iter().all(|v| *v == 0));
        // That was the smaller one; the other is too large to keep.
        assert_eq!(zeros_to_keep(1000).capacity(), 1000);
        let v = zeros(1000);
        assert_eq!((v.len(), v.capacity(), v.iter().max()), (1000, 5000, Some(&0)));
        put(v);
        put(vec![0; MAX_KEPT]);
        put(vec![0; MAX_KEPT + 1]);
        assert_eq!(release_scratch(), MAX_KEPT);
        for _ in 0..9 {
            put(vec![0; 1000]);
        }
        assert_eq!(release_scratch(), 1000 * MAX_PIECES);
        assert_eq!(release_scratch(), 0);
    }
}
