//! What a window has for a page and not in its tab: files that the user has given it, and
//! whether it is being printed. It goes along when the tab goes to another
//! window. Without it the page would go on with handles that mean nothing there, and with
//! promises that nobody keeps.
//!
//! The rest is in the tab and goes by itself: its questions, its silence, its history.

use std::time::Instant;

use super::asks::Which;
use super::handles::Drawer;
use super::{Browser, Tab};
use crate::page::PageId;

pub(super) struct Luggage {
    drawer: Option<Drawer>,
    prints: Option<(PageId, Instant)>,
}

impl Browser {
    /// The tab at this place is about to leave.
    pub(super) fn pack(&mut self, index: usize) {
        let Some(page) = self.tabs.get(index).and_then(|t| t.shown.as_ref()).map(|s| s.page.id) else { return };
        let luggage = Luggage { drawer: self.take_drawer(page), prints: self.print.take_asked(page) };
        if let Some(t) = self.tabs.get_mut(index) {
            t.luggage = Some(luggage);
            // A question comes up anew in the other window: nobody has read it there.
            for which in [Which::Password, Which::Permission, Which::Outside] {
                if let Some(since) = t.since(which) {
                    *since = None;
                }
            }
        }
    }

    /// A tab has come from another window, or is about to.
    pub(super) fn unpack(&mut self, tab: &mut Tab) {
        let Some(Luggage { drawer, prints }) = tab.luggage.take() else { return };
        if let Some(drawer) = drawer {
            self.put_drawer(drawer);
        }
        if let Some(asked) = prints {
            self.print.put_asked(asked);
        }
    }
}
