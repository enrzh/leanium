//! What the browser around a page knows about how it is seen. A tab that is
//! in the back is told by [`Command::Visible`](super::Command::Visible); here
//! is what else there is.

use std::time::Instant;

use lean_style::ColorScheme;

use super::{Engine, PageSession};
use crate::script_host::too_deep;

pub(crate) fn scheme(dark: bool) -> ColorScheme {
    if dark { ColorScheme::Dark } else { ColorScheme::Light }
}

#[derive(Default)]
pub(crate) struct Presence {
    /// The window is minimized, or others cover all of it.
    pub covered: bool,
    /// A layout waits to be painted, with or without content.
    /// and since when: scripts may have changed the document of a layout that is on the screen already.
    pub unpainted: Option<(bool, Instant)>,
    /// The icon that was sent for last.
    pub icon: Option<String>,
    /// The version of the document in which that was looked up.
    pub icon_at: Option<u64>,
    /// The version of a document that is known not to be too deep.
    pub shallow_at: Option<u64>,
}

impl PageSession<'_> {
    /// A number that grows with every change of the document. `None` while
    /// others than scripts may change it.
    pub(super) fn known_version(&self) -> Option<u64> {
        match &self.engine {
            Engine::Live(l) if !self.is_parsing() => l.js().with_view(|dom| dom.version),
            _ => None,
        }
    }

    /// Whether the document is too deep to be laid out. Looks at all of it, but
    /// only once for each version.
    pub(super) fn is_too_deep(&self) -> bool {
        let at = self.known_version();
        if at.is_some() && self.view.borrow().presence.shallow_at == at {
            return false;
        }
        let deep = self.engine.doc(too_deep);
        if !deep {
            self.view.borrow_mut().presence.shallow_at = at;
        }
        deep
    }

    pub(crate) fn is_covered(&self) -> bool {
        self.view.borrow().presence.covered
    }

    /// A covered page is hidden for its scripts and gets no animation frames,
    /// but keeps all it has: it may be uncovered at any moment.
    pub(crate) fn cover(&mut self, on: bool) {
        if std::mem::replace(&mut self.view.borrow_mut().presence.covered, on) == on {
            return;
        }
        self.services.borrow_mut().frames.cover(on);
        if self.visible {
            self.tell_seen(!on);
        }
    }

    /// The system has changed between light and dark.
    pub(crate) fn dark_mode(&mut self, on: bool) {
        if std::mem::replace(&mut self.view.borrow_mut().cx.color_scheme, scheme(on)) == scheme(on) {
            return;
        }
        self.services.borrow_mut().frames.dark_mode(on);
        // Colours can depend on it without any media query.
        self.pending.all = true;
        self.pending.sheets = true;
        self.pending.size = true;
        self.assets.sheets.check = true;
        self.restate();
        if !self.frozen {
            self.call("asked()");
        }
    }

    /// Tells scripts that the document is visible or not any more.
    pub(crate) fn tell_seen(&mut self, seen: bool) {
        self.call(&format!("seen({seen})"));
        let root = self.engine.doc(|d| d.root());
        self.fire_plain(root, "visibilitychange", true);
    }
}
