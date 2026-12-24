//! The history of a document that no window shows. Other documents are not in
//! it: a page that is only captured stays where it is.

use std::collections::VecDeque;

/// So many entries of one document are kept, as in other browsers about.
const MOST: usize = 100;

/// An entry: its URL, and what script has written into it.
pub(crate) type Entry = (String, Option<Vec<u8>>);

#[derive(Default)]
pub(crate) struct Past {
    entries: Vec<Entry>,
    /// Where the document is, or will be when all that is due is done.
    at: usize,
    due: VecDeque<Entry>,
}

impl Past {
    /// `first` is the URL that the document came with.
    pub fn push(&mut self, first: &str, url: &str, replace: bool, state: &[u8]) {
        if self.entries.is_empty() {
            self.entries.push((first.to_owned(), None));
        }
        let entry = (url.to_owned(), Some(state.to_owned()));
        if replace {
            self.entries[self.at] = entry;
            return;
        }
        self.entries.truncate(self.at + 1);
        self.entries.push(entry);
        if self.entries.len() > MOST {
            self.entries.remove(0);
        }
        self.at = self.entries.len() - 1;
    }

    pub fn go(&mut self, delta: i32) {
        let to = i64::try_from(self.at).ok().map(|at| at + i64::from(delta)).and_then(|to| usize::try_from(to).ok());
        let Some((to, entry)) = to.and_then(|to| Some((to, self.entries.get(to)?))) else { return };
        if self.due.len() < MOST {
            self.at = to;
            self.due.push_back(entry.clone());
        }
    }

    /// The next entry to go to, as a task of its own.
    pub fn take_due(&mut self) -> Option<Entry> {
        self.due.pop_front()
    }
}
