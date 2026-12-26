//! A field for one line is scrolled so that the caret is seen in it.

use lean_layout::Point;

use super::*;
use crate::places::Scrolls;

impl PageSession<'_> {
    /// Scrolls the edited field to the caret, if that has moved and there is a layout with
    /// the text as it is now. Returns whether the page looks different.
    pub(in crate::session) fn seek_caret(&mut self) -> bool {
        if !self.input.seeks_caret || self.is_dirty() {
            return false;
        }
        self.input.seeks_caret = false;
        self.sync_edit();
        let Some(e) = self.input.edit.as_ref().filter(|e| e.kind != TextKind::Area) else { return false };
        let (node, caret) = (e.node, e.text.text()[..e.text.caret()].chars().count());
        let offset = {
            let v = &*self.view.borrow();
            v.layout.as_ref().and_then(|l| l.field_scroll(node, &mut v.index.borrow_mut()))
        };
        // Its text may all be seen.
        let Some((offset, _)) = offset else { return false };
        let Some((stops, content)) = self.stops() else { return false };
        let Some(at) = stops.get(caret).or(stops.last()).map(|s| s.x) else { return false };
        let by = if at < content.x {
            at - content.x
        } else if at > content.right() {
            at - content.right()
        } else {
            return false;
        };
        let before = self.generation();
        self.scroll_inside(node, Point::new(offset + by, 0.0));
        self.generation() != before
    }

    /// Selects all of the edited text and leaves it where it is.
    pub(super) fn select_field(&mut self) {
        self.sync_edit();
        if let Some(e) = &mut self.input.edit {
            e.text.select_all();
            self.input.seeks_caret = false;
            self.tell_caret();
        }
    }

    /// The field that was edited shows the start of its text again.
    pub(super) fn rewind_field(&mut self) {
        self.input.seeks_caret = false;
        let Some(e) = self.input.edit.as_ref().filter(|e| e.kind != TextKind::Area) else { return };
        let v = &mut *self.view.borrow_mut();
        if v.scrolls.get(&e.node).is_some_and(|p| p.x != 0.0) {
            v.scroll_element(e.node, Point::new(0.0, 0.0));
        }
    }
}
