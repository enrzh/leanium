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

/// Stores equal strings once, back to back in one buffer.
///
/// Meant for rebuilding a string arena, for example after load: feed it every
/// string, store the spans it returns, and keep only
/// [`into_text`](Self::into_text). The hash table (about 10 bytes per distinct
/// string) is temporary.
///
/// Spans of equal strings are equal afterwards. An owner that edits text in
/// place or counts dead bytes must know that a span can have several users.
#[derive(Default)]
pub struct StrPool {
    text: String,
    table: HashTable<StrSpan>,
    hasher: DefaultHashBuilder,
    stats: DedupStats,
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

    /// Stores `s` unless an equal string is there already. `None` if the pool
    /// would exceed 4 GB, the range of a span.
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
            |&t| t.len == len && slice(text, t) == s,
            |&t| hasher.hash_one(slice(text, t)),
        );
        match found {
            Entry::Occupied(e) => Some(*e.get()),
            Entry::Vacant(e) => {
                let span = StrSpan { off, len };
                e.insert(span);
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

    /// What was added and what was kept.
    pub fn stats(&self) -> DedupStats {
        self.stats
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
}
