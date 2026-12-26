//! The menu of a tab: the secondary button on it, or Control and a click on a Mac. It is about
//! that tab, wherever it is by the time that the user chooses.

use std::time::Instant;

use super::super::access::TabNumber;
use super::super::leave::Quit;
use super::super::{Browser, Tab};
use super::{About, Deed, Entry};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TabDeed {
    Reload,
    Duplicate,
    Close,
    CloseOthers,
    CloseRight,
    Reopen,
}

/// What is in the menu of the tab at `at` of `count`.
fn entries(at: usize, count: usize, can_copy: bool, can_reopen: bool) -> Vec<Entry> {
    [
        ("Reload", true, TabDeed::Reload),
        ("Duplicate", can_copy, TabDeed::Duplicate),
        ("Close Tab", true, TabDeed::Close),
        ("Close Other Tabs", count > 1, TabDeed::CloseOthers),
        ("Close Tabs to the Right", at + 1 < count, TabDeed::CloseRight),
        ("Reopen Closed Tab", can_reopen, TabDeed::Reopen),
    ]
    .into_iter()
    .map(|(label, usable, deed)| Entry { label: label.to_owned(), usable, deed: Deed::Tab(deed) })
    .collect()
}

impl Browser {
    /// Opens the menu of a tab where the pointer is.
    pub(in crate::browser) fn open_tab_menu(&mut self, index: usize) {
        if self.dragging.is_going() {
            return;
        }
        let Some(tab) = self.tabs.get(index) else { return };
        let (number, can_copy) = (tab.number, tab.copied().is_some());
        // The keyboard is for the menu now.
        if let Some(f) = &mut self.find {
            self.toolbar_dirty |= std::mem::take(&mut f.focused);
        }
        if std::mem::take(&mut self.focused) {
            self.sync_address();
        }
        let entries = entries(index, self.tabs.len(), can_copy, self.house.has_closed());
        self.show_menu(About::Tab(number), self.pointer, entries);
    }

    /// Where a tab is now.
    pub(super) fn place_of_tab(&self, number: TabNumber) -> Option<usize> {
        self.tabs.iter().position(|t| t.number == number)
    }

    pub(super) fn do_to_tab(&mut self, number: TabNumber, deed: TabDeed, now: Instant) {
        let Some(at) = self.place_of_tab(number) else { return };
        match deed {
            TabDeed::Reload => self.reload_tab(at, false, now),
            TabDeed::Duplicate => self.duplicate_tab(at, now),
            TabDeed::Close => {
                if !self.close_tab(at, now) {
                    self.quit = Quit::Now;
                }
            }
            TabDeed::CloseOthers => self.close_all_but(number, |_| true, now),
            TabDeed::CloseRight => self.close_all_but(number, |i| i > at, now),
            TabDeed::Reopen => self.reopen_tab(now),
        }
    }

    /// Closes the tabs at these places, but never this one, which comes to the front if the one
    /// there is closed. A page that wants to be asked before is asked.
    fn close_all_but(&mut self, number: TabNumber, goes: impl Fn(usize) -> bool, now: Instant) {
        if let Some(at) = self.place_of_tab(number).filter(|_| goes(self.active)) {
            self.select_tab(at, now);
        }
        // From the right, so that each comes back to its place.
        let gone = |(i, t): (usize, &Tab)| (goes(i) && t.number != number).then_some(t.number);
        let all: Vec<TabNumber> = self.tabs.iter().enumerate().filter_map(gone).collect();
        for tab in all.into_iter().rev() {
            if let Some(at) = self.place_of_tab(tab) {
                // Never the last one.
                self.close_tab(at, now);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_can_be_done_can_be_chosen() {
        let usable = |at, count, copy, reopen| -> Vec<bool> { entries(at, count, copy, reopen).iter().map(|e| e.usable).collect() };
        assert_eq!(usable(0, 1, false, false), [true, false, true, false, false, false]);
        assert_eq!(usable(0, 3, true, true), [true; 6]);
        assert_eq!(usable(2, 3, true, false), [true, true, true, true, false, false]);
    }
}
