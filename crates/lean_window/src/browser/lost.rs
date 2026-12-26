//! A page whose process has ended, by a fault of its own or because it said something
//! that no page says. The tab stays, says so, and loads the page again: once by itself,
//! then only when the user wants it.

use std::time::Instant;

use super::leave::{Leaving, Quit};
use super::{Browser, Tab};
use crate::lifecycle::Rest;
use crate::page::{PageId, PageMemory};
use crate::recover::Wake;

/// What a tab says that does not load by itself after a crash.
const ENDED: &str = "This page ended Leanium. Click to load it again.";
const ASKS: &str = "Click to load this page again.";
/// The same for one that cannot come back, see [`Tab::save`].
const ENDED_LOST: &str = "This page ended Leanium. It cannot be opened again.";
const LOST: &str = "This page cannot be opened again after a crash.";
/// Only the page has ended.
const STOPPED: &str = "This page has stopped working. Click to reload it.";

/// How often the process of the page of a tab has ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Stops {
    #[default]
    None,
    /// Once, and it was loaded again, or will be when the tab is shown.
    Once,
    /// It is not loaded again without the user.
    Stays,
}

impl Tab {
    /// What is written in a tab that [waits](Tab::waits).
    pub(super) fn note(&self) -> &'static str {
        match (self.wake == Wake::Guilty, self.url().is_empty()) {
            (false, false) if self.stops == Stops::Stays => STOPPED,
            (true, false) => ENDED,
            (false, false) => ASKS,
            (true, true) => ENDED_LOST,
            (false, true) => LOST,
        }
    }
}

impl Browser {
    /// The process of this page is gone.
    pub(super) fn on_lost(&mut self, index: usize, page: PageId, now: Instant) {
        let Some(t) = self.tabs.get(index) else { return };
        if t.loading.as_ref().is_some_and(|l| l.page.id == page && l.info.is_some()) {
            // What is known of it by now is enough for a place in the history.
            self.commit(index, now);
        }
        // Nothing keeps the user on it.
        let asked = |l: &Leaving| l.is_about(page);
        if self.tabs.get(index).is_some_and(|t| t.leaving.as_ref().is_some_and(asked)) {
            self.on_leave(index, true, now);
        }
        let Some(index) = self.tabs.iter().position(|t| t.shown.as_ref().is_some_and(|s| s.page.id == page)) else { return };
        let active = index == self.active;
        if active {
            self.leave_fullscreen();
            self.tiles.clear();
        }
        let quits = !matches!(self.quit, Quit::No);
        let Some(t) = self.tabs.get_mut(index) else { return };
        t.save_scroll();
        let Some(s) = t.shown.take() else { return };
        t.rest = Some(Rest { url: s.info.url.clone(), title: s.info.title.clone(), forms: Vec::new() });
        t.frozen = false;
        t.set_memory(PageMemory::default());
        // Nobody sends a form twice without having been asked.
        let again = t.stops == Stops::None && !s.posted && !quits && t.loading.is_none();
        t.stops = if again { Stops::Once } else { Stops::Stays };
        // This also counts if another page is on its way and does not come.
        t.wake = if again { Wake::Shown } else { Wake::Asked };
        if active && again {
            self.wake(now);
        }
        self.sync_address();
        (self.dirty, self.toolbar_dirty) = (true, true);
        self.refresh_tiles();
    }
}
