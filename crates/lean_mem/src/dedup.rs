use std::hash::BuildHasher;

use hashbrown::{hash_table::Entry, DefaultHashBuilder, HashTable};

/// A string in a [`StrPool`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct StrSpan {
    /// Byte offset.
    pub off: u32,
    /// Length in bytes.
    pub len: u32,
}

/// What a [`StrPool`] was given and what it kept.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DedupStats {
    /// Strings added.
    pub strings: usize,
    /// Different strings among them.
    pub distinct: usize,
    /// Bytes added.
    pub bytes: usize,
    /// Bytes stored.
    pub kept: usize,
}

/// A distinct string and the number of owners that hold its span.
#[derive(Clone, Copy)]
struct Slot {
    span: StrSpan,
    refs: u32,
}

/// Maps spans of a pool before [`StrPool::compact`] to spans after it.
#[derive(Clone, Debug, Default)]
pub struct SpanRemap {
    /// `(old, new)` sorted by old offset.
    moves: Vec<(StrSpan, StrSpan)>,
}

impl SpanRemap {
    /// The new span of a live string. `None` for a span that was released or
    /// never belonged to the pool; the empty span maps to itself.
    pub fn get(&self, old: StrSpan) -> Option<StrSpan> {
        if old.len == 0 {
            return Some(StrSpan::default());
        }
        let i = self.moves.binary_search_by_key(&old.off, |m| m.0.off).ok()?;
        (self.moves[i].0 == old).then_some(self.moves[i].1)
    }
}

/// Stores equal strings once, back to back in one buffer.
///
/// For rebuilding a string arena, for example after load: feed it every
/// string, store the spans it returns, and keep only
/// [`into_text`](Self::into_text). The hash table (about 14 bytes per
/// distinct string) is temporary there. A pool that stays alive also supports
/// editing:
///
/// - Every [`add`](Self::add) counts as one owner of the span it returns;
///   equal strings share one span and one count.
/// - Text is never modified in place, so a span held by several owners stays
///   valid: that is copy-on-write. An owner that changes its string calls
///   [`replace`](Self::replace), which gives it a span of the new text and
///   drops its share of the old one; the others keep reading the old text.
/// - When the last owner [`release`](Self::release)s a span, its bytes become
///   dead. [`dead_bytes`](Self::dead_bytes) counts them, and
///   [`compact`](Self::compact) squeezes them out and tells the owners where
///   their strings went.
#[derive(Default)]
pub struct StrPool {
    text: String,
    table: HashTable<Slot>,
    hasher: DefaultHashBuilder,
    stats: DedupStats,
    dead: usize,
}

fn slice(text: &str, s: StrSpan) -> &str {
    text.get(s.off as usize..s.off as usize + s.len as usize)
        .unwrap_or("")
}

impl StrPool {
    /// An empty pool.
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores `s` unless an equal string is there already, and counts one more
    /// owner of the span. `None` if the pool would exceed 4 GB, the range of
    /// a span.
    pub fn add(&mut self, s: &str) -> Option<StrSpan> {
        let len = u32::try_from(s.len()).ok()?;
        let off = u32::try_from(self.text.len()).ok()?;
        off.checked_add(len)?;
        self.stats.strings += 1;
        self.stats.bytes += s.len();
        if len == 0 {
            return Some(StrSpan::default());
        }
        let (text, hasher) = (&self.text, &self.hasher);
        let found = self.table.entry(
            hasher.hash_one(s),
            |t| t.span.len == len && slice(text, t.span) == s,
            |t| hasher.hash_one(slice(text, t.span)),
        );
        match found {
            Entry::Occupied(mut e) => {
                let slot = e.get_mut();
                slot.refs = slot.refs.saturating_add(1);
                Some(slot.span)
            }
            Entry::Vacant(e) => {
                let span = StrSpan { off, len };
                e.insert(Slot { span, refs: 1 });
                self.text.push_str(s);
                self.stats.distinct += 1;
                self.stats.kept += s.len();
                Some(span)
            }
        }
    }

    /// The string at a span; empty if the span is not from this pool.
    pub fn get(&self, span: StrSpan) -> &str {
        slice(&self.text, span)
    }

    fn find(&self, span: StrSpan) -> Option<&Slot> {
        let s = slice(&self.text, span);
        if span.len == 0 || s.len() != span.len as usize {
            return None;
        }
        self.table
            .find(self.hasher.hash_one(s), |t| t.span == span)
    }

    /// How many owners hold a span; 0 for one that was released, the empty
    /// span, or one from elsewhere.
    pub fn refs(&self, span: StrSpan) -> u32 {
        self.find(span).map_or(0, |t| t.refs)
    }

    /// One owner gives up a span. When the last one does, the string is gone
    /// from the pool: its bytes count as [`dead`](Self::dead_bytes), and the
    /// same text added again gets a new span. Returns whether that was the
    /// last owner. Spans not in the pool (or already released) change nothing.
    pub fn release(&mut self, span: StrSpan) -> bool {
        let Some(hash) = self.find(span).map(|_| self.hasher.hash_one(slice(&self.text, span)))
        else {
            return false;
        };
        let Ok(mut e) = self.table.find_entry(hash, |t| t.span == span) else {
            return false;
        };
        if e.get().refs > 1 {
            e.get_mut().refs -= 1;
            return false;
        }
        e.remove();
        self.dead += span.len as usize;
        self.stats.distinct -= 1;
        self.stats.kept -= span.len as usize;
        true
    }

    /// Copy-on-write: an owner of `old` changes its string to `new`. It gets a
    /// span of the new text (shared with equal strings) and gives up `old`;
    /// other owners of `old` still read the old text. `None`, with `old`
    /// untouched, if the pool is full.
    pub fn replace(&mut self, old: StrSpan, new: &str) -> Option<StrSpan> {
        let span = self.add(new)?;
        // If the text is unchanged, `add` returned `old` with one more owner,
        // and this gives that one back.
        self.release(old);
        Some(span)
    }

    /// Bytes of live distinct strings.
    pub fn live_bytes(&self) -> usize {
        self.stats.kept
    }

    /// Bytes of strings that every owner has released. They stay in the
    /// buffer until [`compact`](Self::compact).
    pub fn dead_bytes(&self) -> usize {
        self.dead
    }

    /// What was added and what is live (`distinct`, `kept`).
    pub fn stats(&self) -> DedupStats {
        self.stats
    }

    /// Rewrites the buffer without dead bytes and shrinks it. Every span the
    /// owners hold must be mapped through the result. Live strings keep their
    /// order.
    pub fn compact(&mut self) -> SpanRemap {
        let mut live: Vec<Slot> = self.table.iter().copied().collect();
        live.sort_unstable_by_key(|t| t.span.off);
        let mut text = String::with_capacity(self.stats.kept);
        let mut moves = Vec::with_capacity(live.len());
        let mut table: HashTable<Slot> = HashTable::with_capacity(live.len());
        let hasher = &self.hasher;
        for slot in live {
            let old = slice(&self.text, slot.span);
            let new = StrSpan {
                off: text.len() as u32,
                len: slot.span.len,
            };
            text.push_str(old);
            let t = &text;
            table.insert_unique(hasher.hash_one(old), Slot { span: new, refs: slot.refs }, |s| {
                hasher.hash_one(slice(t, s.span))
            });
            moves.push((slot.span, new));
        }
        self.text = text;
        self.table = table;
        self.dead = 0;
        SpanRemap { moves }
    }

    /// The buffer the spans point into. Drops the hash table.
    pub fn into_text(mut self) -> String {
        self.text.shrink_to_fit();
        self.text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_strings_share_a_span() {
        let mut p = StrPool::new();
        let strings: Vec<String> = (0..10_000).map(|i| format!("välue-{}", i % 700)).collect();
        let spans: Vec<StrSpan> = strings.iter().map(|s| p.add(s).unwrap()).collect();
        assert_eq!(spans[3], spans[703]);
        assert_eq!(p.add(""), Some(StrSpan::default()));
        let stats = p.stats();
        assert_eq!((stats.strings, stats.distinct), (10_001, 700));
        assert_eq!(
            p.get(StrSpan {
                off: 5,
                len: u32::MAX
            }),
            ""
        );
        let text = p.into_text();
        assert_eq!(text.len(), stats.kept);
        assert!(spans
            .iter()
            .zip(&strings)
            .all(|(&s, t)| slice(&text, s) == t));
    }

    #[test]
    fn shared_spans_are_copy_on_write() {
        let mut p = StrPool::new();
        let a = p.add("class-one").unwrap();
        let b = p.add("class-one").unwrap();
        assert_eq!((a, p.refs(a)), (b, 2));
        // One owner edits: it moves, the other keeps the old text.
        let c = p.replace(b, "class-two").unwrap();
        assert_ne!(c, a);
        assert_eq!((p.get(a), p.get(c)), ("class-one", "class-two"));
        assert_eq!((p.refs(a), p.refs(c)), (1, 1));
        assert_eq!(p.dead_bytes(), 0);
        // Same text: nothing changes.
        assert_eq!(p.replace(a, "class-one"), Some(a));
        assert_eq!(p.refs(a), 1);
    }

    #[test]
    fn dead_bytes_are_counted_and_compacted() {
        let mut p = StrPool::new();
        let spans: Vec<StrSpan> = (0..100)
            .map(|i| p.add(&format!("string-number-{i}")).unwrap())
            .collect();
        let empty = p.add("").unwrap();
        let again = p.add("string-number-7").unwrap();
        assert_eq!(again, spans[7]);
        let total = p.live_bytes();
        // Releasing a doubly held span frees nothing; the second release does.
        assert!(!p.release(spans[7]));
        assert_eq!(p.dead_bytes(), 0);
        assert!(p.release(spans[7]));
        assert!(!p.release(spans[7]), "already released");
        assert!(!p.release(StrSpan { off: 3, len: 4 }), "not a span of the pool");
        let seven = spans[7].len as usize;
        assert_eq!((p.dead_bytes(), p.live_bytes()), (seven, total - seven));
        // The same text again gets a fresh span.
        let fresh = p.add("string-number-7").unwrap();
        assert_ne!(fresh, spans[7]);
        for (i, &s) in spans.iter().enumerate().filter(|(i, _)| i % 2 == 0 && *i != 7) {
            assert!(p.release(s), "{i}");
        }
        let live = p.live_bytes();
        let remap = p.compact();
        assert_eq!(p.dead_bytes(), 0);
        assert_eq!(p.stats().kept, live);
        assert_eq!(remap.get(spans[7]), None);
        assert_eq!(remap.get(empty), Some(StrSpan::default()));
        assert_eq!(p.get(remap.get(fresh).unwrap()), "string-number-7");
        for (i, &s) in spans.iter().enumerate().filter(|(i, _)| i % 2 == 1 && *i != 7) {
            assert_eq!(p.get(remap.get(s).unwrap()), format!("string-number-{i}"));
            assert_eq!(p.refs(remap.get(s).unwrap()), 1);
        }
        assert_eq!(remap.get(spans[2]), None);
        // The rebuilt table still dedups.
        let n = remap.get(spans[3]).unwrap();
        assert_eq!(p.add("string-number-3"), Some(n));
        assert_eq!(p.into_text().len(), live);
    }
}
