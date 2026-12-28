//! Session history of one tab.

use lean_shell::security::Initiator;

/// Most entries kept per tab.
const MAX_ENTRIES: usize = 200;

/// One visited page.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// The URL after redirects, with its fragment.
    pub url: String,
    /// The page title, for display.
    pub title: String,
    /// Scroll offset in CSS px when the page was left.
    pub scroll: (f32, f32),
    /// Which loaded document this entry belongs to. Entries that differ only
    /// in the fragment share it, so moving between them needs no load.
    pub document: u64,
    /// The number the page knows the entry by; it belongs to `document`.
    pub state: u32,
    /// The page that led here. Going back does not turn the visit into one
    /// that the user asked for.
    pub initiator: Option<Initiator>,
    /// POST responses must not be reconstructed as ordinary visits.
    pub posted: bool,
    /// Bounded text entered in this document, for encrypted session recovery.
    pub drafts: std::sync::Arc<[u8]>,
}

/// A list of entries and the current position in it.
#[derive(Clone, Debug, Default)]
pub struct History {
    // When each entry was added, for the shared recovery cutoff.
    entries: Vec<(Entry, std::time::Instant)>,
    at: usize,
}

impl History {
    /// The current entry; `None` before the first page.
    pub fn current(&self) -> Option<&Entry> {
        self.get(self.at)
    }

    /// The current entry, for updating title and scroll offset.
    pub fn current_mut(&mut self) -> Option<&mut Entry> {
        self.entries.get_mut(self.at).map(|(entry, _)| entry)
    }

    /// Position of the current entry.
    pub fn position(&self) -> usize {
        self.at
    }

    /// The entry at a position.
    pub fn get(&self, index: usize) -> Option<&Entry> {
        self.entries.get(index).map(|(entry, _)| entry)
    }

    pub(crate) fn recoverable(
        &self,
        index: usize,
        cleared: Option<std::time::Instant>,
    ) -> Option<&Entry> {
        let (entry, added) = self.entries.get(index)?;
        cleared.is_none_or(|t| *added > t).then_some(entry)
    }

    /// Only a new entry for the same document and URL can reuse its draft.
    pub(crate) fn same_draft(
        &self,
        document: u64,
        url: &str,
        cleared: Option<std::time::Instant>,
    ) -> std::sync::Arc<[u8]> {
        self.recoverable(self.at, cleared)
            .filter(|e| e.document == document && e.url == url)
            .map(|e| e.drafts.clone())
            .unwrap_or_default()
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True before the first page.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Adds an entry after the current one and drops everything beyond it.
    pub fn push(&mut self, entry: Entry) {
        if !self.entries.is_empty() {
            self.entries.truncate(self.at + 1);
        }
        self.entries.push((entry, std::time::Instant::now()));
        if self.entries.len() > MAX_ENTRIES {
            self.entries.remove(0);
        }
        self.at = self.entries.len() - 1;
    }

    /// Makes the entry at `index` current.
    pub fn go_to(&mut self, index: usize) -> Option<&Entry> {
        if index < self.entries.len() {
            self.at = index;
        }
        self.get(index)
    }

    /// Whether there is an entry `delta` steps from `from`.
    pub fn offset(&self, from: usize, delta: isize) -> Option<usize> {
        from.checked_add_signed(delta)
            .filter(|&i| i < self.entries.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(url: &str) -> Entry {
        Entry {
            url: url.into(),
            title: String::new(),
            scroll: (0.0, 0.0),
            document: 0,
            state: 0,
            initiator: None,
            posted: false,
            drafts: Default::default(),
        }
    }

    #[test]
    fn replacing_state_keeps_only_the_matching_draft() {
        let mut h = History::default();
        let mut e = entry("https://example.test/a");
        e.document = 7;
        e.drafts = b"hello".as_slice().into();
        h.push(e);
        assert_eq!(&*h.same_draft(7, "https://example.test/a", None), b"hello");
        assert!(h.same_draft(7, "https://example.test/b", None).is_empty());
        assert!(h.same_draft(8, "https://example.test/a", None).is_empty());
    }

    #[test]
    fn push_drops_forward_entries() {
        let mut h = History::default();
        assert!(h.current().is_none());
        assert_eq!(h.offset(0, -1), None);
        for u in ["a", "b", "c"] {
            h.push(entry(u));
        }
        assert_eq!(h.offset(h.position(), 1), None);
        let back = h.offset(h.position(), -1).unwrap();
        assert_eq!(h.go_to(back).unwrap().url, "b");
        h.push(entry("d"));
        assert_eq!(h.len(), 3);
        assert_eq!(h.current().unwrap().url, "d");
        assert_eq!(h.get(1).unwrap().url, "b");
    }

    #[test]
    fn scroll_is_kept_per_entry() {
        let mut h = History::default();
        h.push(entry("a"));
        h.current_mut().unwrap().scroll = (0.0, 420.0);
        h.push(entry("b"));
        assert_eq!(h.go_to(0).unwrap().scroll, (0.0, 420.0));
    }

    #[test]
    fn length_is_bounded() {
        let mut h = History::default();
        for i in 0..500 {
            h.push(entry(&i.to_string()));
        }
        assert_eq!(h.len(), MAX_ENTRIES);
        assert_eq!(h.current().unwrap().url, "499");
        assert!(h.go_to(1000).is_none());
        assert_eq!(h.current().unwrap().url, "499");
    }
}
