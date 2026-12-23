//! What is under the pointer, where elements are, and what scrolls: boxes
//! inside the page, elements into view, and selected text.

use std::time::{Duration, Instant};

use lean_dom::{atoms as a, Document, NodeId};
use lean_layout::{HitResult, ScrollBox, TextPosition};
use lean_paint::{FontContext, Point, Rect};
use lean_style::{Display, UserSelect};

use super::{around, connected, walk_shown, PageSession, Update};

/// Wheel events closer together than this belong to one movement.
const GESTURE: Duration = Duration::from_millis(200);

/// Text that the user has selected on the page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Selection {
    /// Where the pointer went down.
    pub from: TextPosition,
    /// Where it is now.
    pub to: TextPosition,
}

/// What the wheel moves at the moment, and since when.
pub(super) type Gesture = Option<(Option<NodeId>, Instant)>;

/// The offset that brings `from..to` into a window of `size` at `offset`.
fn into_view(block: &str, (from, to): (f32, f32), size: f32, offset: f32) -> f32 {
    match block {
        "center" => (from + to - size) / 2.0,
        "end" => to - size,
        "nearest" if from < offset => from,
        "nearest" if to > offset + size => (to - size).min(from),
        "nearest" => offset,
        _ => from,
    }
}

impl PageSession<'_> {
    /// What is at a point of the viewport.
    pub(super) fn hit(&self, point: (f32, f32)) -> Option<HitResult> {
        let v = &mut *self.view.borrow_mut();
        let size = v.viewport();
        let fonts = v.fonts.get_or_insert_with(FontContext::new);
        let layout = v.layout.as_ref()?;
        let visible = Rect::new(v.scroll.0, v.scroll.1, size.width, size.height);
        self.engine.doc(|doc| layout.hit_test(doc, fonts, visible, Point::new(point.0, point.1)))
    }

    /// The box of an element, and whether it is relative to the viewport.
    pub(super) fn rect_of(&self, node: NodeId) -> Option<(Rect, bool)> {
        let v = self.view.borrow();
        let layout = v.layout.as_ref()?;
        let rect = {
            // Looking for it takes a look at every box.
            let (generation, known) = &mut *self.rects.borrow_mut();
            if *generation != v.generation {
                *generation = v.generation;
                known.clear();
            }
            (*known.entry(node).or_insert_with(|| layout.node_rect(node)))?
        };
        self.engine.doc(|doc| {
            let (dx, dy) = v.shift(doc, node);
            Some((Rect::new(rect.x - dx, rect.y - dy, rect.width, rect.height), v.is_fixed(doc, node)))
        })
    }

    // ----- scrolling -----

    /// The elements around `node`, itself included, that can be scrolled,
    /// innermost first.
    fn scrollers(&self, node: NodeId) -> Vec<ScrollBox> {
        let v = self.view.borrow();
        let Some(layout) = &v.layout else { return Vec::new() };
        let all = layout.scroll_boxes();
        if all.is_empty() {
            return Vec::new();
        }
        self.engine.doc(|doc| {
            let around = std::iter::once(node).chain(around(doc, node));
            around.filter_map(|n| all.iter().find(|b| b.node == n).copied()).collect()
        })
    }

    /// Scrolls the innermost element around `node` that can move that way.
    /// Returns false if it is up to the page.
    pub(super) fn wheel_inside(&mut self, node: NodeId, delta: (f32, f32), now: Instant) -> bool {
        let user: Vec<ScrollBox> = self.scrollers(node).into_iter().filter(|b| b.scroll_x || b.scroll_y).collect();
        let moves = |b: &ScrollBox| {
            let one = |on: bool, d: f32, at: f32, max: f32| on && (d < 0.0 && at > 0.0 || d > 0.0 && at < max - 0.5);
            one(b.scroll_x, delta.0, b.offset.x, b.content.width - b.rect.width)
                || one(b.scroll_y, delta.1, b.offset.y, b.content.height - b.rect.height)
        };
        // One movement stays with what it began to scroll, also at its end.
        let held = self.input.gesture.filter(|g| now.saturating_duration_since(g.1) < GESTURE).map(|g| g.0);
        let target = match held {
            Some(None) => None,
            Some(Some(n)) if user.iter().any(|b| b.node == n) => user.iter().find(|b| b.node == n),
            _ => user.iter().find(|b| moves(b)),
        };
        self.input.gesture = Some((target.map(|b| b.node), now));
        let Some(b) = target.copied() else { return false };
        let step = |on: bool, d: f32| if on { d } else { 0.0 };
        let to = Point::new(b.offset.x + step(b.scroll_x, delta.0), b.offset.y + step(b.scroll_y, delta.1));
        self.scroll_inside(b.node, to);
        true
    }

    /// Scrolls the content of an element and tells its scripts.
    fn scroll_inside(&mut self, node: NodeId, to: Point) {
        let old = self.view.borrow().generation;
        self.view.borrow_mut().scroll_box(node, to);
        if self.view.borrow().generation != old {
            self.was_scrolled(node);
        }
    }

    /// The content of an element has moved.
    pub(super) fn was_scrolled(&mut self, node: NodeId) {
        if self.known.contains("scroll") {
            self.fire_plain(node, "scroll", false);
        }
    }

    /// Scrolls so that an element is in view: first the elements around it,
    /// then the page.
    pub(super) fn scroll_into_view(&mut self, node: NodeId, block: &str) {
        for b in self.scrollers(node).into_iter().filter(|b| b.node != node) {
            // Both are where they would be without the offsets further out.
            let (Some((rect, _)), Some((port, _))) = (self.rect_of(node), self.rect_of(b.node)) else { return };
            let (dx, dy) = (b.offset.x - port.x - (b.rect.width - port.width) / 2.0, b.offset.y - port.y);
            let (top, left) = (rect.y + dy, rect.x + dx);
            let y = into_view(block, (top, top + rect.height), b.rect.height, b.offset.y);
            let x = into_view("nearest", (left, left + rect.width), b.rect.width, b.offset.x);
            self.scroll_inside(b.node, Point::new(x, y));
        }
        let Some((rect, false)) = self.rect_of(node) else { return };
        let (view, (x, y)) = {
            let v = self.view.borrow();
            (v.viewport(), v.scroll)
        };
        let to = into_view(block, (rect.y, rect.bottom()), view.height, y).clamp(0.0, self.limits().1);
        if to != y {
            self.updates.push(Update::ScrollTo(x, to));
        }
    }

    // ----- selected text -----

    /// The place in the text at a point of the viewport, or close to it on the
    /// same line.
    pub(super) fn text_at(&self, point: (f32, f32)) -> Option<TextPosition> {
        let at = |dx: f32| self.hit((point.0 + dx, point.1))?.text_offset;
        if let Some(here) = at(0.0) {
            return Some(here);
        }
        let mut miss = [0.0, 0.0];
        let width = self.view.borrow().viewport().width;
        for reach in [12.0f32].into_iter().chain((1..32).map(|i| i as f32 * 48.0)) {
            for (side, sign) in [-1.0, 1.0].into_iter().enumerate() {
                if !(0.0..width).contains(&(point.0 + sign * reach)) {
                    continue;
                }
                let Some(mut best) = at(sign * reach) else {
                    miss[side] = reach;
                    continue;
                };
                // Text is that far away: go back to where it ends.
                let (mut near, mut far) = (miss[side], reach);
                while far - near > 1.0 {
                    let mid = (near + far) / 2.0;
                    match at(sign * mid) {
                        Some(closer) => (best, far) = (closer, mid),
                        None => near = mid,
                    }
                }
                return Some(best);
            }
        }
        None
    }

    /// Starts to select text with the pointer. Returns whether there is any.
    pub(super) fn select_from(&mut self, at: Option<TextPosition>, extend: bool) {
        let old = self.input.selection.filter(|_| extend);
        self.input.selection = at.map(|to| Selection { from: old.map_or(to, |s| s.from), to });
        self.input.selecting_page = at.is_some();
        self.update_listens();
    }

    /// Selects the word there, or with `whole` all of its text.
    pub(super) fn select_around(&mut self, at: TextPosition, whole: bool) {
        let range = self.engine.doc(|d| {
            let text = d.text(at.node)?;
            if whole {
                return Some((0, text.len()));
            }
            let word = |c: &char| c.is_alphanumeric() || *c == '_';
            let (before, after) = (text.get(..at.offset)?, text.get(at.offset..)?);
            let left: usize = before.chars().rev().take_while(word).map(char::len_utf8).sum();
            let right: usize = after.chars().take_while(word).map(char::len_utf8).sum();
            Some((at.offset - left, at.offset + right))
        });
        if let Some((from, to)) = range {
            let place = |offset| TextPosition { node: at.node, offset };
            self.input.selection = Some(Selection { from: place(from), to: place(to) });
            self.input.selecting_page = false;
        }
    }

    /// The pointer moved while text is being selected.
    pub(super) fn select_to(&mut self, point: (f32, f32)) {
        if let Some(to) = self.text_at(point) {
            if let Some(s) = &mut self.input.selection {
                s.to = to;
            }
        }
    }

    /// The selection, unless it is empty or its text is gone.
    pub(super) fn selection(&self) -> Option<Selection> {
        let s = self.input.selection.filter(|s| s.from != s.to)?;
        let holds = |d: &Document, p: TextPosition| {
            connected(d, p.node) && d.text(p.node).is_some_and(|t| t.is_char_boundary(p.offset))
        };
        self.engine.doc(|d| holds(d, s.from) && holds(d, s.to)).then_some(s)
    }

    /// Its rectangles, in page coordinates.
    pub(super) fn selection_marks(&mut self) -> Vec<Rect> {
        let Some(s) = self.selection() else { return Vec::new() };
        let generation = self.generation();
        if let Some((of, at, rects)) = &self.input.marks {
            if (*of, *at) == (s, generation) {
                return rects.clone();
            }
        }
        let rects = {
            let v = &mut *self.view.borrow_mut();
            let fonts = v.fonts.get_or_insert_with(FontContext::new);
            let Some(layout) = &v.layout else { return Vec::new() };
            self.engine.doc(|doc| layout.selection_rects(doc, fonts, s.from, s.to))
        };
        self.input.marks = Some((s, generation, rects.clone()));
        rects
    }

    /// The selected text, with a line for every block.
    pub(super) fn selected_text(&self) -> Option<String> {
        let s = self.selection()?;
        let v = self.view.borrow();
        let styles = v.styles.as_ref()?;
        self.engine.doc(|doc| {
            let mut out = String::new();
            // What came first is known when the walk meets it.
            let mut open: Option<TextPosition> = None;
            let mut gap = false;
            let mut done = false;
            walk_shown(doc, doc.root(), |n| {
                if done {
                    return false;
                }
                let Some(text) = doc.text(n).filter(|_| doc.is_text(n)) else {
                    let Some(style) = styles.get(n) else { return true };
                    if style.layout.display == Display::None {
                        return false;
                    }
                    if !matches!(style.layout.display, Display::Inline | Display::Contents) || doc.tag(n) == Some(a::BR) {
                        gap = true;
                    }
                    return true;
                };
                let (mut start, mut end) = (0, text.len());
                let mut last = false;
                if open.is_none() {
                    let first = [s.from, s.to].into_iter().filter(|p| p.node == n);
                    let Some(p) = first.min_by_key(|p| p.offset) else { return true };
                    start = p.offset;
                    open = Some(if p == s.from { s.to } else { s.from });
                }
                if let Some(p) = open.filter(|p| p.node == n) {
                    (end, last) = (p.offset, true);
                }
                let style = doc.flat_parent(n).and_then(|p| styles.get(p));
                if style.is_none_or(|s| s.text.user_select != UserSelect::None) {
                    if std::mem::take(&mut gap) && !out.is_empty() && !out.ends_with('\n') {
                        out.truncate(out.trim_end_matches(' ').len());
                        out.push('\n');
                    }
                    let folds = style.is_none_or(|s| {
                        matches!(s.text.white_space, lean_style::WhiteSpace::Normal | lean_style::WhiteSpace::Nowrap)
                    });
                    for c in text.get(start..end).unwrap_or("").chars() {
                        if !(folds && c.is_ascii_whitespace()) {
                            out.push(c);
                        } else if !out.is_empty() && !out.ends_with([' ', '\n']) {
                            out.push(' ');
                        }
                    }
                }
                done = last;
                true
            });
            Some(out)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_of_scroll_into_view() {
        assert_eq!(into_view("start", (500.0, 520.0), 100.0, 0.0), 500.0);
        assert_eq!(into_view("end", (500.0, 520.0), 100.0, 0.0), 420.0);
        assert_eq!(into_view("center", (500.0, 520.0), 100.0, 0.0), 460.0);
        assert_eq!(into_view("nearest", (500.0, 520.0), 100.0, 0.0), 420.0);
        assert_eq!(into_view("nearest", (500.0, 520.0), 100.0, 450.0), 450.0);
        assert_eq!(into_view("nearest", (500.0, 520.0), 100.0, 600.0), 500.0);
        // Higher than the window: its beginning.
        assert_eq!(into_view("nearest", (500.0, 900.0), 100.0, 0.0), 500.0);
    }
}
