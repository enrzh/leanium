//! What the browser around a page knows about how it is seen. A tab that is
//! in the back is told by [`Command::Visible`](super::Command::Visible); here
//! is what else there is.

use lean_style::ColorScheme;

use super::PageSession;

pub(crate) fn scheme(dark: bool) -> ColorScheme {
    if dark { ColorScheme::Dark } else { ColorScheme::Light }
}

#[derive(Default)]
pub(crate) struct Presence {
    /// The window is minimized, or others cover all of it.
    pub covered: bool,
    /// A layout waits to be painted, with or without content.
    pub unpainted: Option<bool>,
    /// The icon that was sent for last.
    pub icon: Option<String>,
}

impl PageSession<'_> {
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
