//! Selecting goes on while the pointer rests past the edge of what it selects in: the text
//! of a field, a box that can be scrolled, or the page. That is scrolled bit by bit, the
//! faster the further the pointer is away, and the selection follows.

use lean_layout::ScrollBox;

use super::*;
use crate::places::Scrolls;

/// Between two steps.
const TICK: Duration = Duration::from_millis(20);
/// So close to the edge of the page is past it: the window may end with the screen.
const EDGE: f32 = 2.0;
/// The shortest and the longest step, and how it grows with the distance.
const LEAST: f32 = 3.0;
const MOST: f32 = 40.0;
const GROWS: f32 = 0.15;

/// Where the pointer rests, and when the next step is due.
#[derive(Clone, Copy)]
pub(super) struct Pull {
    point: (f32, f32),
    due: Instant,
}

/// The step for a pointer at `at` when `from..to` is seen.
fn step(at: f32, (from, to): (f32, f32)) -> f32 {
    let far = if at < from { at - from } else { (at - to).max(0.0) };
    if far == 0.0 || !far.is_finite() {
        return 0.0;
    }
    (LEAST + far.abs() * GROWS).min(MOST) * far.signum()
}

fn steps(point: (f32, f32), seen: &Rect) -> (f32, f32) {
    (step(point.0, (seen.x, seen.right())), step(point.1, (seen.y, seen.bottom())))
}

fn within(point: (f32, f32), seen: &Rect) -> (f32, f32) {
    let one = |v: f32, from: f32, size: f32| v.min(from + size - 1.0).max(from);
    (one(point.0, seen.x, seen.width), one(point.1, seen.y, seen.height))
}

impl PageSession<'_> {
    /// Whether the pointer selects something.
    fn is_selecting(&self) -> bool {
        self.input.selecting || self.input.buttons & 1 != 0 && (self.input.selecting_page || self.is_choosing_paper())
    }

    /// The pointer has moved while something may be selected with it.
    pub(super) fn select_on(&mut self, point: (f32, f32), now: Instant) {
        if !self.is_selecting() {
            self.input.pull = None;
            return;
        }
        self.select_at(point);
        let pulls = self.pulls(point).is_some();
        let due = self.input.pull.map_or(now, |p| p.due);
        self.input.pull = pulls.then_some(Pull { point, due });
    }

    /// Selects up to a point, or what is seen closest to it.
    fn select_at(&mut self, point: (f32, f32)) {
        if self.input.selecting {
            let area = self.input.edit.as_ref().filter(|e| e.kind == TextKind::Area).map(|e| e.node);
            // Of lines that are not seen it is not known where their letters are.
            let seen = area.and_then(|n| self.seen_of(n));
            return self.place_caret(seen.map_or(point, |seen| within(point, &seen)), true);
        }
        let view = self.view.borrow().viewport();
        let mut point = within(point, &Rect::new(0.0, 0.0, view.width, view.height));
        if self.input.selecting_page {
            // Beside a box there may be nothing to select; then it goes on in there.
            if self.text_at(point).is_none() {
                for b in self.boxes_around_selection() {
                    if let Some(seen) = self.seen_of(b.node) {
                        point = within(point, &seen);
                    }
                }
            }
            self.select_to(point);
        } else {
            self.choose_to(point);
        }
    }

    /// Those around the text where the selection began that the user can scroll,
    /// innermost first.
    fn boxes_around_selection(&self) -> Vec<ScrollBox> {
        let Some(s) = self.input.selection.filter(|_| self.input.selecting_page) else { return Vec::new() };
        self.scrollers(s.from.node).into_iter().filter(|b| b.scroll_x || b.scroll_y).collect()
    }

    /// Where something that is scrolled is in the viewport.
    pub(super) fn seen_of(&self, node: NodeId) -> Option<Rect> {
        self.rect_of(node)?;
        self.scrolled_now(Some(node)).map(|s| s.area)
    }

    /// What is to be scrolled for a pointer at this point, and how far: an element, or the
    /// page. `None` if nothing can move that way.
    fn pulls(&self, point: (f32, f32)) -> Option<(Option<NodeId>, (f32, f32))> {
        let able = |by: f32, at: f32, most: f32| if by < 0.0 && at > 0.0 || by > 0.0 && at < most - 0.5 { by } else { 0.0 };
        let some = |by: &(f32, f32)| *by != (0.0, 0.0);
        if let Some(e) = self.input.edit.as_ref().filter(|_| self.input.selecting) {
            if let Some(by) = self.pulls_field(e.node, e.kind == TextKind::Area, point).filter(some) {
                return Some((Some(e.node), by));
            }
        }
        for b in self.boxes_around_selection() {
            let Some(seen) = self.seen_of(b.node) else { continue };
            let by = steps(point, &seen);
            let x = if b.scroll_x { able(by.0, b.offset.x - b.start.x, b.content.width - b.rect.width) } else { 0.0 };
            let y = if b.scroll_y { able(by.1, b.offset.y - b.start.y, b.content.height - b.rect.height) } else { 0.0 };
            if some(&(x, y)) {
                return Some((Some(b.node), (x, y)));
            }
        }
        let view = self.view.borrow().viewport();
        let seen = Rect::new(EDGE, EDGE, (view.width - 2.0 * EDGE).max(0.0), (view.height - 2.0 * EDGE).max(0.0));
        let (by, at, most) = (steps(point, &seen), self.scroll(), self.limits());
        Some((None, (able(by.0, at.0, most.0), able(by.1, at.1, most.1)))).filter(|(_, by)| some(by))
    }

    fn pulls_field(&self, node: NodeId, area: bool, point: (f32, f32)) -> Option<(f32, f32)> {
        let by = steps(point, &self.text_box(node)?);
        let v = self.view.borrow();
        let (offset, more) = v.layout.as_ref()?.field_scroll(node, &mut v.index.borrow_mut())?;
        // Text can go to the left, so its ends are found by going there.
        let x = if more.width > 0.0 { by.0 } else { 0.0 };
        let able = by.1 < 0.0 && offset.y > 0.0 || by.1 > 0.0 && offset.y < more.height - 0.5;
        Some((x, if area && able { by.1 } else { 0.0 }))
    }

    /// Where the text of a field is seen in the viewport.
    fn text_box(&self, node: NodeId) -> Option<Rect> {
        let (r, fixed) = self.rect_of(node)?;
        let v = self.view.borrow();
        let scroll = if fixed { (0.0, 0.0) } else { v.scroll };
        let content = content_box(r, v.styles.as_ref()?.get(node)?);
        Some(Rect::new(content.x - scroll.0, content.y - scroll.1, content.width, content.height))
    }

    /// When the next step is due.
    pub(in crate::session) fn pull_at(&self) -> Option<Instant> {
        self.input.pull.map(|p| p.due).filter(|_| self.visible)
    }

    /// Does it, if it is.
    pub(in crate::session) fn pull(&mut self, now: Instant) {
        let Some(Pull { point, .. }) = self.input.pull.filter(|p| p.due <= now) else { return };
        if self.is_dirty() {
            self.refresh();
        }
        let way = self.pulls(point).filter(|_| self.is_selecting());
        let Some((node, by)) = way else {
            self.input.pull = None;
            return;
        };
        let before = (self.generation(), self.scroll());
        match node {
            Some(node) => {
                let old = self.view.borrow().scrolls.get(&node).copied().unwrap_or_default();
                self.scroll_inside(node, Point::new(old.x + by.0, old.y + by.1));
            }
            None => {
                let (at, most) = (self.scroll(), self.limits());
                let to = ((at.0 + by.0).min(most.0).max(0.0), (at.1 + by.1).min(most.1).max(0.0));
                self.view.borrow_mut().scroll_page(to);
                self.page_moved();
            }
        }
        // At its end it waits for the pointer.
        let moved = before != (self.generation(), self.scroll());
        self.input.pull = moved.then_some(Pull { point, due: now + TICK });
        // Not at once to the letter that is below the pointer, far outside of the field.
        let seen = node.filter(|_| self.input.selecting && moved).and_then(|n| self.text_box(n));
        self.select_at(seen.map_or(point, |seen| within(point, &seen.inflate(1.0))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_further_the_faster() {
        let seen = (10.0, 100.0);
        assert_eq!((step(10.0, seen), step(100.0, seen), step(50.0, seen)), (0.0, 0.0, 0.0));
        assert!(step(5.0, seen) < -LEAST && step(5.0, seen) > step(0.0, seen));
        assert!(step(110.0, seen) > LEAST && step(130.0, seen) > step(110.0, seen));
        assert_eq!((step(1e9, seen), step(f32::NAN, seen), step(f32::INFINITY, seen)), (MOST, 0.0, 0.0));
        let r = Rect::new(10.0, 10.0, 20.0, 0.0);
        assert_eq!(within((0.0, 99.0), &r), (10.0, 10.0));
    }
}
