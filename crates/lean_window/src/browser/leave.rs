//! `beforeunload`: a page that listens to it is asked before the tab leaves it.
//!
//! The question itself is a dialog as `confirm` is one. The page can not keep
//! the user: it is asked only if it has been used (see `lean_shell`), one that
//! does not answer is left after a moment, and doing the same again leaves it
//! at once. Closing the window asks the tabs that listen one after the other.

use std::time::{Duration, Instant};

use lean_shell::session::{Command, Navigation};

use super::{Browser, Kind};
use crate::page::PageId;

/// So long a page has to say whether it minds.
const PATIENCE: Duration = Duration::from_secs(1);

/// What is done once the page is left.
pub(super) enum After {
    Close,
    Load(Box<Navigation>, Kind, super::services::Reply),
    /// The window is closed.
    Quit,
}

/// Whether the window is to be closed.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Quit {
    #[default]
    No,
    /// Pages are asked.
    Asking,
    Now,
}

pub(super) struct Leaving {
    after: After,
    page: PageId,
    /// Not while the user is asked.
    until: Option<Instant>,
}

impl Leaving {
    /// Whether this page is asked.
    pub(super) fn is_about(&self, page: PageId) -> bool {
        self.page == page
    }
}

impl Browser {
    /// The user closes the window. True if it can close at once; else pages
    /// are asked, and [`wants_quit`](Self::wants_quit) tells when all have
    /// agreed. Closing it again does not wait for them.
    pub fn may_close(&mut self, now: Instant) -> bool {
        self.may_go(false, now)
    }

    /// The same if all windows are to be closed.
    pub fn may_quit(&mut self, now: Instant) -> bool {
        self.may_go(true, now)
    }

    fn may_go(&mut self, all: bool, now: Instant) -> bool {
        if self.quit != Quit::No {
            return true;
        }
        if self.holds_files(all, now) {
            return false;
        }
        self.quit = Quit::Asking;
        self.ask_the_next(now);
        self.quit == Quit::Now
    }

    /// Whether its pages are still being asked.
    pub fn is_asking(&self) -> bool {
        self.quit == Quit::Asking
    }

    /// The window stays after all, as another one does.
    pub fn stay_open(&mut self) {
        if self.quit != Quit::No {
            self.stay();
        }
    }

    /// Whether the window should not just close: files are arriving, or a page wants to be asked
    /// before, and may be. One that the user has not used does not hold up the end of his session.
    pub fn minds_quitting(&self) -> bool {
        self.quit != Quit::Now && (self.downloads.running() > 0 || self.tabs.iter().any(|t| t.shown.as_ref().is_some_and(|s| s.used && s.live.listens.unload)))
    }

    /// Whether the window is to be closed now.
    pub fn wants_quit(&self) -> bool {
        self.quit == Quit::Now
    }

    fn ask_the_next(&mut self, now: Instant) {
        for index in 0..self.tabs.len() {
            let asked = self.tabs.get_mut(index).map(|t| std::mem::replace(&mut t.agreed, true));
            if asked == Some(false) && self.holds_back(index, now, || After::Quit) {
                return;
            }
        }
        self.quit = Quit::Now;
    }

    /// A page has kept the window.
    fn stay(&mut self) {
        self.quit = Quit::No;
        self.tabs.iter_mut().for_each(|t| t.agreed = false);
    }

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
            return self.go(index, leaving.after, now);
        }
        if matches!(leaving.after, After::Quit) {
            self.stay();
        }
        if index == self.active {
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
        t.released = !matches!(after, After::Quit);
        match after {
            After::Close => {
                // Closing the last tab closes the window. A new tab takes its
                // place until then.
                if self.tabs.len() == 1 {
                    self.open_tab("about:newtab", false, now);
                    self.quit = Quit::Now;
                }
                self.close_tab(index, now);
            }
            After::Quit => {
                if self.quit == Quit::Asking {
                    self.ask_the_next(now);
                }
            }
            After::Load(to, kind, reply) => self.load_for_service(index, *to, kind, now, reply),
        }
    }
}
