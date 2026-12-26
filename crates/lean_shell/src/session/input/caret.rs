//! A field is scrolled so that the caret is seen in it, and the page so that the caret of
//! what the user types in is.
//!
//! In an element with `contenteditable` script may change text and caret after what the
//! browser does: what is followed is the end of the selection, once that has moved after
//! the user has done something.

use lean_dom::Boundary;
use lean_js::{ScrollAlign, ScrollBehavior, ScrollIntoView};
use lean_layout::{Point, TextPosition};

use super::*;
use crate::places::Scrolls;

/// So long after a key script may move the caret for it.
const LATE: Duration = Duration::from_millis(300);
/// More of a text is not looked at to find a line that has a place.
const MAX_BACK: usize = 4096;

/// Where the caret of a script was when the user did something.
#[derive(Clone, Copy)]
pub(in crate::session) struct Awaited {
    host: NodeId,
    old: Option<Boundary>,
    until: Instant,
}

/// How far to go so that `from..to` is within `first..last`; its start counts more.
fn away((from, to): (f32, f32), (first, last): (f32, f32)) -> f32 {
    if from < first || to - from > last - first {
        from - first
    } else {
        (to - last).max(0.0)
    }
}

impl PageSession<'_> {
    /// Scrolls the edited field to the caret, if that has moved and there is a layout with
    /// the text as it is now, and then the page if the user has moved it. Returns whether
    /// the page looks different.
    pub(in crate::session) fn seek_caret(&mut self) -> bool {
        let wanted = self.input.seeks_caret || self.input.follows_caret || self.input.awaited.is_some();
        if !wanted || self.is_dirty() {
            return false;
        }
        let before = self.generation();
        self.sync_edit();
        if std::mem::take(&mut self.input.seeks_caret) {
            // Where a line has its letters is only known once it is seen.
            if self.seek_in_field() {
                self.seek_in_field();
            }
        }
        if std::mem::take(&mut self.input.follows_caret) {
            if let Some((node, part)) = self.caret_part() {
                self.show_caret(node, Some(part));
            }
        }
        self.follow_host();
        self.generation() != before
    }

    /// One step of that in the field. Returns whether it has moved.
    fn seek_in_field(&mut self) -> bool {
        let Some(e) = &self.input.edit else { return false };
        let (node, area) = (e.node, e.kind == TextKind::Area);
        let caret = e.text.text()[..e.text.caret()].chars().count();
        let room = {
            let v = &*self.view.borrow();
            v.layout.as_ref().and_then(|l| l.field_scroll(node, &mut v.index.borrow_mut()))
        };
        // Its text may all be seen.
        let Some((offset, more)) = room else { return false };
        let Some((stops, content)) = self.stops() else { return false };
        let (Some(first), Some(last)) = (stops.first(), stops.last()) else { return false };
        let at = stops.get(caret).unwrap_or(last);
        let x = if more.width > 0.0 { away((at.x, at.x), (content.x, content.right())) } else { 0.0 };
        let y = match () {
            _ if !area => 0.0,
            // A line can be higher than the caret in it.
            _ if at.top == first.top => -offset.y,
            _ if at.top == last.top && at.top + at.height > content.bottom() => more.height - offset.y,
            _ => away((at.top, at.top + at.height), (content.y, content.bottom())),
        };
        if x == 0.0 && y == 0.0 {
            return false;
        }
        let before = self.generation();
        self.scroll_inside(node, Point::new(offset.x + x, offset.y + y));
        self.generation() != before
    }

    /// Where the caret is, from the corner of its field.
    fn caret_part(&self) -> Option<(NodeId, Rect)> {
        let e = self.input.edit.as_ref()?;
        let (field, _) = self.rect_of(e.node)?;
        // Of a field for one line all is to be seen.
        let whole = Rect::new(0.0, 0.0, 1.0, field.height);
        let (stops, _) = self.stops()?;
        let at = stops.get(e.text.text()[..e.text.caret()].chars().count()).or(stops.last())?;
        let x = (at.x - field.x).clamp(0.0, (field.width - 1.0).max(0.0));
        Some((e.node, match e.kind {
            TextKind::Area => {
                let height = at.height.min(field.height);
                Rect::new(x, (at.top - field.y).clamp(0.0, (field.height - height).max(0.0)), 1.0, height)
            }
            _ => Rect { x, ..whole },
        }))
    }

    /// Scrolls what is around, and the page.
    fn show_caret(&mut self, node: NodeId, part: Option<Rect>) {
        let how = ScrollIntoView { block: ScrollAlign::Nearest, inline: ScrollAlign::Nearest, behavior: ScrollBehavior::Instant };
        self.engine.doc(|doc| self.view.borrow_mut().scroll_how(doc, how.behavior, |v| v.show_part(doc, node, part, how)));
        self.page_moved();
    }

    // ----- where script edits -----

    /// The element with `contenteditable` that has the focus.
    fn host(&self) -> Option<NodeId> {
        if let Some(host) = self.host_now() {
            return Some(host.node);
        }
        let focus = self.input.focus.filter(|_| self.input.edit.is_none())?;
        self.engine.doc(|d| std::iter::once(focus).chain(around(d, focus)).find(|n| forms::is_editable(d, *n)))
    }

    fn host_caret(&self, host: NodeId) -> Option<Boundary> {
        self.engine.doc(|d| {
            let at = d.selection()?.focus;
            std::iter::once(at.node).chain(around(d, at.node)).any(|n| n == host).then_some(at)
        })
    }

    /// The user does something that script may move its caret for.
    pub(super) fn await_caret(&mut self) {
        let host = self.host();
        self.input.awaited = host.map(|host| Awaited { host, old: self.host_caret(host), until: Instant::now() + LATE });
    }

    fn follow_host(&mut self) {
        let Some(Awaited { host, old, until }) = self.input.awaited else { return };
        if Instant::now() > until || self.host() != Some(host) {
            self.input.awaited = None;
            return;
        }
        let Some(at) = self.host_caret(host).filter(|at| Some(*at) != old) else { return };
        // One key can move it in more than one step.
        self.input.awaited = Some(Awaited { host, old: Some(at), until });
        match self.place_in_host(at) {
            Some((node, Some(part))) => self.show_caret(node, Some(part)),
            // An empty line, or beside a picture.
            other => match (self.caret_rect(host, at), self.rect_of(host)) {
                (Some(r), Some((corner, _))) => {
                    self.show_caret(host, Some(Rect::new(r.x - corner.x, r.y - corner.y, r.width, r.height)));
                }
                _ => {
                    if let Some((node, part)) = other {
                        self.show_caret(node, part);
                    }
                }
            },
        }
    }

    /// The browser has moved the caret of what it edits: it is to be seen with the next layout.
    pub(super) fn show_host_caret(&mut self) {
        let host = self.host_now().map(|h| h.node);
        self.input.awaited = host.map(|host| Awaited { host, old: None, until: Instant::now() + LATE });
    }

    /// The element that a caret is in, and where in that it is, if that is known.
    pub(super) fn place_in_host(&self, at: Boundary) -> Option<(NodeId, Option<Rect>)> {
        let (node, offset) = self.engine.doc(|d| {
            if d.is_text(at.node) {
                return Some((at.node, d.text(at.node).map_or(0, |t| from_utf16(t, at.offset))));
            }
            // In front of a child, or behind the last one.
            match d.children(at.node).nth(at.offset) {
                Some(next) => Some((next, 0)),
                None => {
                    let last = d.children(at.node).last().unwrap_or(at.node);
                    Some((last, d.text(last).map_or(0, str::len)))
                }
            }
        })?;
        if !self.engine.doc(|d| d.is_text(node)) {
            return Some((node, None));
        }
        let parent = self.engine.doc(|d| around(d, node).find(|n| d.is_element(*n)))?;
        let (corner, _) = self.rect_of(parent)?;
        let v = &*self.view.borrow();
        let (layout, fonts) = (v.layout.as_ref()?, v.fonts.as_ref()?);
        let found = self.engine.doc(|d| {
            let text = d.text(node)?;
            let place = |offset| TextPosition { node, offset };
            let look = |from: usize, to: usize| layout.selection_rects(d, fonts, place(from), place(to));
            // Behind the letter in front of it, or in front of the one behind it.
            let (before, after) = (text.get(..offset)?, text.get(offset..)?);
            if let Some(c) = before.chars().next_back().filter(|c| *c != '\n') {
                let from = offset - c.len_utf8();
                if let Some(r) = look(from, offset).last() {
                    let x = if layout.goes_left(d, place(from)) { r.x } else { r.right() };
                    return Some(Rect::new(x, r.y, 1.0, r.height));
                }
            }
            if let Some(c) = after.chars().next().filter(|c| *c != '\n') {
                if let Some(r) = look(offset, offset + c.len_utf8()).first() {
                    let x = if layout.goes_left(d, place(offset)) { r.right() } else { r.x };
                    return Some(Rect::new(x, r.y, 1.0, r.height));
                }
            }
            // On an empty line: so many below the last one that has something.
            let from = text.floor_char_boundary(offset.saturating_sub(MAX_BACK));
            let r = *look(from, offset).last()?;
            let empty = before.bytes().rev().take_while(|b| *b == b'\n').count().min(MAX_BACK);
            Some(Rect::new(corner.x, r.y + empty as f32 * r.height, 1.0, r.height))
        });
        Some((parent, found.map(|r| Rect::new(r.x - corner.x, r.y - corner.y, r.width, r.height))))
    }

    // ----- by the page -----

    /// Moves the caret of a text area by what is seen of it.
    pub(super) fn page_in_area(&mut self, down: bool, extend: bool) {
        if self.is_dirty() {
            self.refresh();
        }
        self.sync_edit();
        let Some((stops, content)) = self.stops() else { return };
        let Some(e) = &self.input.edit else { return };
        let node = e.node;
        let caret = e.text.text()[..e.text.caret()].chars().count().min(stops.len().saturating_sub(1));
        let Some(at) = stops.get(caret).copied() else { return };
        let way = (content.height - at.height).max(at.height) * if down { 1.0 } else { -1.0 };
        let offset = |s: &Self| s.scroll_box_of(node).map_or(Point::default(), |b| b.offset);
        let old = offset(self);
        self.scroll_inside(node, Point::new(old.x, old.y + way));
        let moved = offset(self).y - old.y;
        let Some((stops, _)) = self.stops() else { return };
        let to = closest(&stops, at.x, at.top + at.height / 2.0 + way - moved);
        // There is no line further that way.
        let end = to.and_then(|to| stops.get(to)).is_none_or(|s| (s.top + moved - at.top) * way <= 0.0);
        self.input.follows_caret = true;
        self.edit_caret(|t| match to {
            Some(to) if !end => {
                let offset = t.text().char_indices().nth(to).map_or(t.text().len(), |(i, _)| i);
                t.place(offset, extend);
            }
            _ => t.move_caret(if down { Motion::Bottom } else { Motion::Top }, extend),
        });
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
