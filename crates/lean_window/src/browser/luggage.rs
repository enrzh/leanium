//! What a window has for a page and not in its tab: files that the user has given it, whether it
//! waits for its place, whether it is being printed, and what it plays outside of the window. It goes along when the tab goes to another
//! window. Without it the page would go on with handles that mean nothing there, and with
//! promises that nobody keeps; and its film would leave the small window, and its song the keys.
//!
//! The rest is in the tab and goes by itself: its questions, its silence, its history. The screen
//! is kept on by a window for the page in front of it, so that ends, and the page is told.

use std::time::Instant;

use super::asks::Which;
use super::handles::Drawer;
use super::permissions::Search;
use super::stage::OnStage;
use super::{Browser, Tab};
use crate::page::PageId;

pub(super) struct Luggage {
    drawer: Option<Drawer>,
    search: Option<Search>,
    capture: Option<super::capture::Allowed>,
    prints: Option<(PageId, Instant, u64, bool)>,
    staged: Option<OnStage>,
}

impl Browser {
    /// The tab at this place is about to leave.
    pub(super) fn pack(&mut self, index: usize) {
        let Some(page) = self.tabs.get(index).and_then(|t| t.shown.as_ref()).map(|s| s.page.id) else { return };
        if self.is_awake_for(page) {
            self.end_awake();
        }
        let luggage = Luggage {
            drawer: self.take_drawer(page),
            search: self.take_search(page),
            capture: self.take_capture(page),
            prints: self.print.take_asked(page),
            staged: self.staged.take(page),
        };
        if let Some(t) = self.tabs.get_mut(index) {
            t.luggage = Some(luggage);
            // A question comes up anew in the other window: nobody has read it there.
            for which in [Which::Address, Which::Password, Which::Permission, Which::Outside] {
                if let Some(since) = t.since(which) {
                    *since = None;
                }
            }
        }
    }

    /// A tab has come from another window, or is about to.
    pub(super) fn unpack(&mut self, tab: &mut Tab) {
        let Some(Luggage { drawer, search, capture, prints, staged }) = tab.luggage.take() else { return };
        if let Some(drawer) = drawer {
            self.put_drawer(drawer);
        }
        if let Some(search) = search {
            self.put_search(search);
        }
        if let Some(capture) = capture {
            self.put_capture(capture);
        }
        if let Some(asked) = prints {
            self.print.put_asked(asked);
        }
        if let Some(staged) = staged {
            self.staged.put(staged);
        }
    }
}
