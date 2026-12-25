//! `beforeunload`: a page that listens to it is asked before the tab leaves it.
//!
//! The question itself is a dialog as `confirm` is one. The page can not keep
//! the user: it is asked only if it has been used (see `lean_shell`), one that
//! does not answer is left after a moment, and doing the same again leaves it
//! at once.

use std::time::{Duration, Instant};

use lean_shell::session::{Command, Navigation};

use super::{Browser, Kind};
use crate::page::PageId;

/// So long a page has to say whether it minds.
const PATIENCE: Duration = Duration::from_secs(1);

/// What is done once the page is left.
pub(super) enum After {
    Close,
    Load(Box<Navigation>, Kind),
}

pub(super) struct Leaving {
    after: After,
    page: PageId,
    /// Not while the user is asked.
    until: Option<Instant>,
}

impl Browser {
    /// Asks the page of a tab before it is left. True if what was to be done
    /// waits for the answer. `after` is only made then.
    pub(super) fn holds_back(&mut self, index: usize, now: Instant, after: impl FnOnce() -> After) -> bool {
        let Some(t) = self.tabs.get_mut(index) else { return false };
        // The page has agreed, or the user insists.
        if std::mem::take(&mut t.released) || t.leaving.take().is_some() || t.loading.is_some() || t.waits_for_answer() {
            return false;
        }
        let Some(s) = t.shown.as_ref().filter(|s| s.live.listens.unload) else { return false };
        s.page.send(Command::Leave);
        t.leaving = Some(Leaving { after: after(), page: s.page.id, until: Some(now + PATIENCE) });
        true
    }

    /// The page has answered.
    pub(super) fn on_leave(&mut self, index: usize, leave: bool, now: Instant) {
        let Some(t) = self.tabs.get_mut(index) else { return };
        let shown = t.shown.as_ref().map(|s| s.page.id);
        let Some(leaving) = t.leaving.take().filter(|l| shown == Some(l.page)) else { return };
        if leave {
            self.go(index, leaving.after, now);
        } else if index == self.active {
            // What was typed is not where the tab is.
            self.sync_address();
        }
    }

    /// A page that is asked waits for the user now: the user is shown it.
    pub(super) fn leave_waits(&mut self, index: usize, now: Instant) {
        if let Some(l) = self.tabs.get_mut(index).and_then(|t| t.leaving.as_mut()) {
            l.until = None;
            self.select_tab(index, now);
        }
    }

    /// When the patience with a page is over.
    pub(super) fn leave_at(&self) -> Option<Instant> {
        self.tabs.iter().filter_map(|t| t.leaving.as_ref().and_then(|l| l.until)).min()
    }

    /// Leaves the pages that have not answered in time.
    pub(super) fn leave_the_silent(&mut self, now: Instant) {
        let late = |l: &Leaving| l.until.is_some_and(|at| now >= at);
        while let Some(index) = self.tabs.iter().position(|t| t.leaving.as_ref().is_some_and(late)) {
            let Some(leaving) = self.tabs.get_mut(index).and_then(|t| t.leaving.take()) else { break };
            self.go(index, leaving.after, now);
        }
    }

    fn go(&mut self, index: usize, after: After, now: Instant) {
        let Some(t) = self.tabs.get_mut(index) else { return };
        t.released = true;
        match after {
            After::Close => {
                // The window stays: there is no way from here to end it.
                if self.tabs.len() == 1 {
                    self.open_tab("about:newtab", false, now);
                }
                self.close_tab(index, now);
            }
            After::Load(to, kind) => self.load(index, *to, kind, now),
        }
    }
}
