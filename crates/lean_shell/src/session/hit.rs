//! What is under the pointer, where elements are, and what scrolls: boxes
//! inside the page, elements into view, and selected text.

use std::time::{Duration, Instant};

use lean_dom::{atoms as a, Document, NodeId};
use lean_js::{ScrollAlign, ScrollIntoView};
use lean_layout::{HitResult, ScrollBox, TextPosition};
use lean_paint::{FontContext, Point, Rect};
use lean_style::{Display, UserSelect, Visibility};

use super::glide::REST;
use super::{around, connected, walk_shown, Key, Mods, MouseKind, PageSession, Update};
use crate::bars::{Bar, Bars, Scrolled};
use crate::frames::LINE;
use crate::places::{shift, Scrolls};

/// Wheel events closer together than this belong to one movement.
pub(super) const GESTURE: Duration = Duration::from_millis(200);
/// What is less wide is not worth to be magnified by itself (CSS px).
const LEAST_BLOCK: f32 = 80.0;

fn is_in_line(display: Display) -> bool {
    display.is_inline_level() || display == Display::Contents
}

/// What follows is in a line of its own, if there is something to be apart from.
fn end_line(out: &mut String, ends: bool) {
    if ends && !out.is_empty() && !out.ends_with('\n') {
        out.truncate(out.trim_end_matches(' ').len());
        out.push('\n');
    }
}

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

impl PageSession<'_> {
    /// What is at a point of the viewport.
    pub(super) fn hit(&self, point: (f32, f32)) -> Option<HitResult> {
        let v = &mut *self.view.borrow_mut();
        if v.transition.as_ref().is_some_and(|t| t.suppressed) {
            return None;
        }
        let size = v.viewport();
        let fonts = v.fonts.get_or_insert_with(FontContext::new);
        let layout = v.layout.as_ref()?;
        let visible = Rect::new(v.scroll.0, v.scroll.1, size.width, size.height);
        let mut hit = self.engine.doc(|doc| layout.hit_test(doc, fonts, visible, Point::new(point.0, point.1)))?;
        self.engine.doc(|doc| {
            // Layout knows a drawing as one picture.
            if doc.tag(hit.node) != Some(a::SVG) {
                return;
            }
            if let Some(node) = v.look(doc, |p| p.svg_hits(hit.node, point, false).pop()).flatten() {
                let is_link = |n: &NodeId| doc.tag(*n) == Some(a::A) && doc.attr(*n, a::HREF).is_some();
                hit.node = node;
                hit.link_href_node = std::iter::once(node).chain(doc.ancestors(node)).find(is_link).or(hit.link_href_node);
            }
        });
        Some(hit)
    }

    /// The box of an element, and whether it is relative to the viewport.
    pub(super) fn rect_of(&self, node: NodeId) -> Option<(Rect, bool)> {
        let v = self.view.borrow();
        let layout = v.layout.as_ref()?;
        let rect = layout.node_rect_with(node, &mut v.index.borrow_mut())?;
        let styles = v.styles.as_ref()?;
        self.engine.doc(|doc| {
            let ((dx, dy), fixed) = shift(doc, styles, &v.scrolls, node);
            let (sx, sy) = v.stuck(node);
            Some((Rect::new(rect.x - dx + sx, rect.y - dy + sy, rect.width, rect.height), fixed))
        })
    }

    // ----- scrolling -----

    /// The elements around `node`, itself included, that can be scrolled,
    /// innermost first.
    pub(super) fn scrollers(&self, node: NodeId) -> Vec<ScrollBox> {
        let v = self.view.borrow();
        let Some(layout) = &v.layout else { return Vec::new() };
        let all = layout.scroll_boxes();
        self.engine.doc(|doc| {
            // Text areas and lists have their own scrollable content.
            let area = matches!(doc.tag(node), Some(a::TEXTAREA | a::SELECT))
                .then(|| layout.area_box(node, &mut v.index.borrow_mut()))
                .flatten();
            if all.is_empty() {
                return area.into_iter().collect();
            }
            let around = around(doc, node).filter_map(|n| all.iter().find(|b| b.node == n).copied());
            let own = all.iter().find(|b| b.node == node).copied();
            area.or(own).into_iter().chain(around).collect()
        })
    }

    /// Something that can be scrolled, a text area too.
    pub(super) fn scroll_box_of(&self, node: NodeId) -> Option<ScrollBox> {
        let v = self.view.borrow();
        let layout = v.layout.as_ref()?;
        let own = layout.scroll_boxes().into_iter().find(|b| b.node == node);
        own.or_else(|| layout.area_box(node, &mut v.index.borrow_mut()))
    }

    /// Scrolls the innermost element around `node` that can move that way.
    /// Returns false if it is up to the page.
    pub(super) fn wheel_inside(&mut self, node: NodeId, delta: (f32, f32), now: Instant) -> bool {
        let user: Vec<ScrollBox> = self.scrollers(node).into_iter().filter(|b| b.scroll_x || b.scroll_y).collect();
        let moves = |b: &ScrollBox| {
            let one = |on: bool, d: f32, at: f32, max: f32| on && (d < 0.0 && at > 0.0 || d > 0.0 && at < max - 0.5);
            one(b.scroll_x, delta.0, b.offset.x - b.start.x, b.content.width - b.rect.width)
                || one(b.scroll_y, delta.1, b.offset.y - b.start.y, b.content.height - b.rect.height)
        };
        // One movement stays with what it began to scroll, also at its end.
        let held = self.input.gesture.filter(|g| now.saturating_duration_since(g.1) < GESTURE).map(|g| g.0);
        let target = match held {
            Some(None) => None,
            Some(Some(n)) if user.iter().any(|b| b.node == n) => user.iter().find(|b| b.node == n),
            _ => {
                // Some keep what they cannot use themselves.
                let keeps = |b: &ScrollBox| {
                    let v = self.view.borrow();
                    v.styles.as_ref().and_then(|s| s.get(b.node)).is_some_and(|s| {
                        let (x, y) = (s.scroll().overscroll_behavior_x, s.scroll().overscroll_behavior_y);
                        let free = lean_style::OverscrollBehavior::Auto;
                        delta.0 != 0.0 && x != free || delta.1 != 0.0 && y != free
                    })
                };
                user.iter().find(|b| moves(b) || keeps(b))
            }
        };
        self.input.gesture = Some((target.map(|b| b.node), now));
        let Some(b) = target.copied() else { return false };
        let step = |on: bool, d: f32| if on { d } else { 0.0 };
        let to = Point::new(b.offset.x + step(b.scroll_x, delta.0), b.offset.y + step(b.scroll_y, delta.1));
        self.input.bars.show(Some(b.node), (b.scroll_x && delta.0 != 0.0, b.scroll_y && delta.1 != 0.0), now);
        self.scroll_inside(b.node, to);
        true
    }

    /// Whether `touch-action` of an element and those around it lets two fingers magnify the
    /// page.
    pub(super) fn may_pinch(&self, node: NodeId) -> bool {
        let v = self.view.borrow();
        let Some(styles) = &v.styles else { return true };
        self.engine.doc(|d| {
            let mut all = std::iter::once(node).chain(around(d, node)).filter_map(|n| styles.get(n));
            all.all(|s| {
                let action = s.extra().touch_action;
                action.is_initial() || action.has("manipulation") || action.has("pinch-zoom")
            })
        })
    }

    /// Whether the page keeps what it cannot scroll to the side, and does not follow beyond
    /// its top and bottom: `overscroll-behavior` of the root, or else of the body.
    pub(super) fn beyond(&self) -> (bool, bool) {
        let v = self.view.borrow();
        let Some(styles) = &v.styles else { return (false, false) };
        let free = lean_style::OverscrollBehavior::Auto;
        let of = |n: NodeId| {
            let s = styles.get(n)?;
            Some((s.scroll().overscroll_behavior_x, s.scroll().overscroll_behavior_y)).filter(|b| *b != (free, free))
        };
        let both = self.engine.doc(|d| {
            let root = d.document_element()?;
            of(root).or_else(|| of(d.children(root).find(|&n| d.is_html_element(n) && d.tag(n) == Some(a::BODY))?))
        });
        both.map_or((false, false), |(x, y)| (x != free, y == lean_style::OverscrollBehavior::None))
    }

    /// The block at a point of the window that a double tap with two fingers is meant for,
    /// also relative to the window: the innermost one that is not just a word or a button.
    pub(super) fn block_at(&mut self, point: (f32, f32)) -> Option<Rect> {
        if !self.is_laid() {
            self.refresh_now();
        }
        let node = self.hit(point)?.node;
        let all: Vec<NodeId> = self.engine.doc(|d| std::iter::once(node).chain(around(d, node)).collect());
        let is_block = |n: NodeId| {
            let v = self.view.borrow();
            let replaced = self.engine.doc(|d| matches!(d.tag(n), Some(a::IMG | a::VIDEO | a::CANVAS)));
            replaced || v.styles.as_ref().and_then(|s| s.get(n)).is_some_and(|s| !s.layout.display.is_inline_level())
        };
        let (dx, dy) = self.view.borrow().scroll;
        let boxes = all.into_iter().filter(|&n| is_block(n)).filter_map(|n| self.rect_of(n));
        let mut boxes = boxes.map(|(r, fixed)| if fixed { r } else { Rect::new(r.x - dx, r.y - dy, r.width, r.height) });
        boxes.find(|r| r.width >= LEAST_BLOCK && r.height > 0.0)
    }

    /// Scrolls the innermost element around `node` that a key can move. Returns
    /// false if it is up to the page.
    pub(super) fn key_inside(&mut self, node: NodeId, key: &Key, mods: Mods, now: Instant) -> bool {
        if mods.primary() || mods.ctrl || mods.alt {
            return false;
        }
        let far = f32::MAX;
        let (ways, pages) = match key {
            Key::Up => ((0.0, -LINE), 0.0),
            Key::Down => ((0.0, LINE), 0.0),
            Key::Left => ((-LINE, 0.0), 0.0),
            Key::Right => ((LINE, 0.0), 0.0),
            Key::PageUp => ((0.0, 0.0), -0.875),
            Key::PageDown => ((0.0, 0.0), 0.875),
            Key::Home => ((0.0, -far), 0.0),
            Key::End => ((0.0, far), 0.0),
            Key::Text(t) if t == " " => ((0.0, 0.0), if mods.shift { -0.875 } else { 0.875 }),
            _ => return false,
        };
        for b in self.scrollers(node) {
            let most = (b.content.width - b.rect.width, b.content.height - b.rect.height);
            let by = (if b.scroll_x { ways.0 } else { 0.0 }, if b.scroll_y { ways.1 + pages * b.rect.height } else { 0.0 });
            let left = |d: f32, at: f32, most: f32| d < 0.0 && at > 0.0 || d > 0.0 && at < most - 0.5;
            if !left(by.0, b.offset.x - b.start.x, most.0) && !left(by.1, b.offset.y - b.start.y, most.1) {
                continue;
            }
            self.input.bars.show(Some(b.node), (by.0 != 0.0, by.1 != 0.0), now);
            self.scroll_inside(b.node, Point::new(b.offset.x + by.0, b.offset.y + by.1));
            return true;
        }
        false
    }

    // ----- scrollbars -----

    /// The user scrolls the document, which is in a frame.
    pub(crate) fn show_bars(&mut self, ways: (bool, bool), now: Instant) {
        self.input.bars.show(None, ways, now);
    }

    /// CSS of the viewport scrollbars drawn by the window.
    pub fn viewport_bars(&self) -> lean_ipc::favor::BarStyle {
        self.scrolled_now(None).map(|s| s.style).unwrap_or_default()
    }

    /// What is scrolled, in coordinates of the viewport.
    pub(super) fn scrolled_now(&self, node: Option<NodeId>) -> Option<Scrolled> {
        let v = self.view.borrow();
        let (layout, styles) = (v.layout.as_ref()?, v.styles.as_ref()?);
        let style = |id: Option<NodeId>, body| {
            layout
                .scrolled_style(node)
                .zip(id)
                .map(|(s, n)| crate::bars::bar_style(s, styles, n, body))
                .unwrap_or_default()
        };
        let bright = |n: NodeId| {
            let c = styles.get(n)?.text.color;
            // Bright text is on something dark.
            Some(u32::from(c.r) * 3 + u32::from(c.g) * 6 + u32::from(c.b) > 1400)
        };
        let Some(node) = node else {
            let (size, content) = (v.viewport(), layout.content_size());
            let (root, body) = self.engine.doc(|d| {
                let root = d.document_element();
                let body = root.and_then(|r| d.children(r).find(|&n| d.tag(n) == Some(a::BODY)));
                (root, body)
            });
            return Some(Scrolled {
                area: Rect::new(0.0, 0.0, size.width, size.height),
                content: (content.width, content.height),
                offset: v.scroll,
                ways: (true, true),
                style: style(root, body),
                dark: root.and_then(bright).unwrap_or(false),
            });
        };
        let b = self.scroll_box_of(node)?;
        let ((dx, dy), fixed) = self.engine.doc(|d| connected(d, node).then(|| shift(d, styles, &v.scrolls, node)))?;
        let (sx, sy) = if fixed { (0.0, 0.0) } else { v.scroll };
        let (tx, ty) = v.stuck(node);
        Some(Scrolled {
            area: Rect::new(b.rect.x - dx - sx + tx, b.rect.y - dy - sy + ty, b.rect.width, b.rect.height),
            content: (b.content.width, b.content.height),
            // From right to left and in reversed columns, offsets go from 0
            // to negative values; bars count from the top left end.
            offset: (b.offset.x - b.start.x, b.offset.y - b.start.y),
            ways: (b.scroll_x, b.scroll_y),
            style: style(Some(node), None),
            dark: bright(node).unwrap_or(false),
        })
    }

    fn is_fixed(&self, node: NodeId) -> bool {
        self.rect_of(node).is_some_and(|r| r.1)
    }

    /// The bars that are seen, those of frames included.
    pub(super) fn bars(&mut self, now: Instant) -> Vec<Bar> {
        let mut out = Vec::new();
        let scroll = self.view.borrow().scroll;
        // Relative to the page, they stay at their place until the next time.
        let place = |bar: Bar, fixed: bool| match fixed {
            true => Bar { fixed, ..bar },
            false => bar.moved(scroll.0, scroll.1),
        };
        if !self.input.bars.is_empty() {
            let mut bars = std::mem::take(&mut self.input.bars);
            let all = bars.all(now, |n| self.scrolled_now(n));
            self.input.bars = bars;
            for (of, bar) in all {
                let Some(node) = of else {
                    out.push(Bar { fixed: true, ..bar });
                    continue;
                };
                let outer = self.scrollers(node).into_iter().skip(1);
                let clip = outer.filter_map(|b| self.scrolled_now(Some(b.node))).fold(bar, |b, s| b.clipped(&s.area));
                out.push(place(clip, self.is_fixed(node)));
            }
        }
        for (node, bars) in self.frame_bars() {
            let Some(area) = self.frame_area(node) else { continue };
            let fixed = self.is_fixed(node);
            out.extend(bars.into_iter().map(|b| place(Bar { fixed: false, ..b }.moved(area.x, area.y).clipped(&area), fixed)));
        }
        out
    }

    /// Gives the pointer to the scrollbars first. Returns whether one of them
    /// has it.
    pub(super) fn point_at_bars(&mut self, kind: MouseKind, now: Instant) -> bool {
        if self.input.bars.is_empty() && !self.input.on_bar {
            return false;
        }
        let at = Point::new(self.input.point.0, self.input.point.1);
        let mut bars = std::mem::take(&mut self.input.bars);
        let dragging = bars.is_dragging();
        let find = |n| self.scrolled_now(n);
        let (to, taken) = match kind {
            MouseKind::Leave if dragging => (None, true),
            MouseKind::Leave => (bars.point(None, now, find), false),
            MouseKind::Move => {
                // A box can be behind another one.
                let free = dragging || self.bar_is_free(&mut bars, at, now);
                (bars.point(free.then_some(at), now, find), dragging)
            }
            MouseKind::Down(0) if self.bar_is_free(&mut bars, at, now) => {
                let pressed = bars.press(at, now, find);
                (pressed.flatten(), pressed.is_some())
            }
            MouseKind::Up(0) if dragging => {
                bars.release(now);
                (None, true)
            }
            _ => (None, false),
        };
        self.input.bars = bars;
        self.input.on_bar = match kind {
            MouseKind::Down(0) => taken,
            MouseKind::Up(0) if std::mem::take(&mut self.input.on_bar) => return true,
            _ => self.input.on_bar,
        };
        match to {
            Some((None, (x, y))) => self.updates.push(Update::ScrollTo(x, y)),
            Some((Some(node), (x, y))) => {
                let start = self.scroll_box_of(node).map_or(Point::new(0.0, 0.0), |b| b.start);
                self.scroll_inside(node, Point::new(x + start.x, y + start.y));
            }
            None => {}
        }
        taken || self.input.on_bar
    }

    /// Whether what is under the pointer belongs to what a bar there scrolls.
    fn bar_is_free(&self, bars: &mut Bars<Option<NodeId>>, at: Point, now: Instant) -> bool {
        let on = |b: &Bar| {
            let t = b.shape.track();
            at.x >= t.x && at.y >= t.y && at.x < t.right() + 2.0 && at.y < t.bottom() + 2.0
        };
        let all = bars.all(now, |n| self.scrolled_now(n));
        let Some((of, _)) = all.into_iter().rev().find(|b| on(&b.1)) else { return true };
        let Some(node) = of else { return true };
        let Some(hit) = self.hit((at.x, at.y)) else { return false };
        self.engine.doc(|d| std::iter::once(hit.node).chain(around(d, hit.node)).any(|n| n == node))
    }

    /// Scrolls the content of an element and tells its scripts.
    pub(super) fn scroll_inside(&mut self, node: NodeId, to: Point) {
        let moved = {
            let v = &mut *self.view.borrow_mut();
            let old = v.box_offset(node);
            let moved = v.scroll_box(node, to) != old;
            if moved {
                v.glides.moved(Some(node), old, Instant::now() + REST);
            }
            moved
        };
        if moved {
            self.was_scrolled(node);
        }
    }

    /// The content of an element has moved.
    pub(super) fn was_scrolled(&mut self, node: NodeId) {
        self.load_near();
        if self.heard(&["scroll"]) {
            self.fire_plain(node, "scroll", false);
        }
    }

    /// Scrolls so that an element is in view: first the elements around it,
    /// then the page. The layout must be up to date.
    pub(super) fn scroll_into_view(&mut self, node: NodeId, block: ScrollAlign) {
        let how = ScrollIntoView { block, inline: ScrollAlign::Nearest, ..ScrollIntoView::default() };
        self.engine.doc(|doc| self.view.borrow_mut().scroll_how(doc, how.behavior, |v| v.show(doc, node, how)));
        self.page_moved();
    }

    /// Tells the browser if a script has scrolled the page.
    pub(super) fn page_moved(&mut self) {
        let moved = {
            let mut v = self.view.borrow_mut();
            std::mem::take(&mut v.page_moved).then_some(v.scroll)
        };
        if let Some((x, y)) = moved {
            self.updates.push(Update::ScrollTo(x, y));
            self.load_near();
        }
    }

    /// Fires `scroll` for what scripts have scrolled since the last frame.
    pub(super) fn tell_scrolled(&mut self, now: Instant) {
        let all = std::mem::take(&mut self.view.borrow_mut().scrolled);
        if all.iter().any(Option::is_some) {
            self.load_near();
        }
        self.tell_moved("scroll", all);
        // Listeners may have moved it on.
        let ended = self.view.borrow_mut().ended(now);
        self.tell_moved("scrollend", ended);
    }

    fn tell_moved(&mut self, name: &str, all: Vec<Option<NodeId>>) {
        if all.is_empty() || !self.heard(&[name]) {
            return;
        }
        for node in all {
            // That of the page bubbles from the document to the window.
            let target = node.unwrap_or_else(|| self.engine.doc(|d| d.root()));
            if self.engine.doc(|d| node.is_none() || connected(d, target)) {
                self.fire_plain(target, name, node.is_none());
            }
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
        // In small steps, so that a short line is not stepped over.
        for reach in (1..=20).map(|i| i as f32 * 12.0).chain((11..=62).map(|i| i as f32 * 24.0)) {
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

    /// The text of the block around a place, up to the next block or line break in it.
    fn block_around(&self, at: TextPosition) -> Option<Selection> {
        let host = self.host_now().map(|h| h.node);
        let v = self.view.borrow();
        let styles = v.styles.as_ref()?;
        self.engine.doc(|d| {
            let display = |n: NodeId| styles.get(n).map_or(Display::Contents, |s| s.layout.display);
            let mut block = d.flat_parent(at.node)?;
            while matches!(display(block), Display::Inline | Display::Contents) && Some(block) != host {
                let Some(up) = d.flat_parent(block) else { break };
                block = up;
            }
            let mut ends: Option<(NodeId, NodeId)> = None;
            let (mut found, mut over) = (false, false);
            walk_shown(d, block, |n| {
                if over {
                    return false;
                }
                if let Some(text) = d.text(n).filter(|_| d.is_text(n)) {
                    if n == at.node || !text.trim().is_empty() {
                        ends = Some((ends.map_or(n, |e| e.0), n));
                    }
                    found |= n == at.node;
                    return false;
                }
                let own = display(n);
                if n == block || own == Display::None {
                    return n == block;
                }
                if d.tag(n) != Some(a::BR) && (own == Display::Contents || own.is_inline_level()) {
                    return true;
                }
                // Another line, or another block.
                over = found;
                if !found {
                    ends = None;
                }
                false
            });
            let (first, last) = ends.filter(|_| found)?;
            let end = d.text(last)?.len();
            Some(Selection { from: TextPosition { node: first, offset: 0 }, to: TextPosition { node: last, offset: end } })
        })
    }

    /// Selects the word there, or with `whole` all of its block.
    pub(super) fn select_around(&mut self, at: TextPosition, whole: bool) {
        if let Some(block) = whole.then(|| self.block_around(at)).flatten() {
            self.input.selection = Some(block);
            self.input.selecting_page = false;
            return;
        }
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
        if let Some(to) = self.text_at(point).filter(|to| !self.is_beside_host(to.node)) {
            let old = self.input.selection.map(|s| s.to);
            if let Some(s) = &mut self.input.selection {
                s.to = to;
            }
            if old.is_some_and(|old| old != to) {
                self.tell_host_selection();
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
        if self.has_chosen() {
            return self.chosen_marks();
        }
        self.follow_selection();
        self.input.marks.all.clone()
    }

    /// The selected text, with a line for every block.
    pub(super) fn selected_text(&self) -> Option<String> {
        self.selected_up_to(usize::MAX)
    }

    pub(super) fn selected_up_to(&self, limit: usize) -> Option<String> {
        if self.has_chosen() {
            return self.chosen_text();
        }
        let s = self.selection()?;
        let v = self.view.borrow();
        let styles = v.styles.as_ref()?;
        self.engine.doc(|doc| {
            let mut out = String::new();
            // What came first is known when the walk meets it.
            let mut open: Option<TextPosition> = None;
            let mut gap = false;
            // What the last text is a line of.
            let mut line = None;
            let mut done = false;
            walk_shown(doc, doc.root(), |n| {
                if done || out.len() > limit {
                    return false;
                }
                let Some(text) = doc.text(n).filter(|_| doc.is_text(n)) else {
                    let Some(style) = styles.get(n) else { return true };
                    if style.layout.display == Display::None {
                        return false;
                    }
                    let is_seen = style.text.user_select != UserSelect::None && style.text.visibility == Visibility::Visible;
                    if doc.tag(n) == Some(a::BR) {
                        // One in front of what is selected is not.
                        if open.is_some() && is_seen {
                            end_line(&mut out, std::mem::take(&mut gap));
                            out.push('\n');
                        }
                    } else if !is_in_line(style.layout.display) {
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
                if style.is_none_or(|s| s.text.user_select != UserSelect::None && s.text.visibility == Visibility::Visible) {
                    // Another block may have begun, or that of the last one ended.
                    let own = |n: &NodeId| styles.get(*n).is_some_and(|s| !is_in_line(s.layout.display));
                    let block = std::iter::successors(doc.flat_parent(n), |&n| doc.flat_parent(n)).find(own);
                    gap |= std::mem::replace(&mut line, block) != block;
                    let folds = style.is_none_or(|s| {
                        matches!(s.text.white_space, lean_style::WhiteSpace::Normal | lean_style::WhiteSpace::Nowrap)
                    });
                    for c in text.get(start..end).unwrap_or("").chars() {
                        if out.len() > limit {
                            break;
                        }
                        if !(folds && c.is_ascii_whitespace()) {
                            end_line(&mut out, std::mem::take(&mut gap));
                            out.push(c);
                        } else if !gap && !out.is_empty() && !out.ends_with([' ', '\n']) {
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
