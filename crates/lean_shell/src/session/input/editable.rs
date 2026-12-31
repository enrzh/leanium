//! Where a page can be edited: `contenteditable` and `designMode`. What a key does to the
//! document is in `lean_dom::editing`; this has the events, the caret, and what takes a
//! layout.
//!
//! The selection of the document is the only truth about the caret. What the pointer
//! selects goes there at once, and what is drawn and copied is read from there. Script runs in
//! every event and may change all of it, so nothing is carried over one but the host, and
//! that is asked for again.
//!
//! SEAM: dragged text only leaves its place if it stays in the same host.

use lean_dom::{Boundary, EditCommand, EditStep, Edited, Editing, EditingHost, Seen, StaticRange};
use lean_layout::TextPosition;
use lean_paint::FontContext;
use lean_style::{UserSelect, Visibility};

use super::*;
use crate::places::Scrolls;

/// The part of a mark inside a clip, including a partially visible line.
pub(super) fn clipped(r: Rect, clip: Rect) -> Rect {
    let (x, y) = (r.x.max(clip.x), r.y.max(clip.y));
    Rect::new(x, y, (r.right().min(clip.right()) - x).max(0.0), (r.bottom().min(clip.bottom()) - y).max(0.0))
}

/// Keep the visible fragments without moving hidden lines onto the edges.
pub(super) fn clip_marks(marks: &mut Vec<Rect>, clip: Rect) {
    marks.retain_mut(|r| {
        *r = clipped(*r, clip);
        r.width > 0.0 && r.height > 0.0
    });
}

/// So many steps are taken at most to find the next line where no point leads to it.
const MOST_STEPS: usize = 1500;
/// Children of a host that are looked at for the one beside a point.
const MOST_CHILDREN: usize = 2000;

/// What the browser knows of it.
#[derive(Default)]
pub(in crate::session) struct Hosted {
    /// For pages without scripts: what can be taken back. Else it is where the scripts are.
    still: Editing,
    /// Where the caret goes with Up and Down, from the left of the viewport.
    goal: Option<f32>,
    /// What an input method works on: the text, and where it is in that, in UTF-16.
    composing: Option<(NodeId, usize, usize)>,
    /// What was there when it had last sent something.
    composed: String,
    /// An input method works, also while there is nothing of it.
    composes: bool,
    /// Markup from the clipboard, while the key that pastes is handled.
    html: Option<String>,
    pub(in crate::session) files: Vec<lean_ipc::act::PastedFile>,
}

impl Hosted {
    /// The keyboard is elsewhere. What can be taken back stays.
    pub(super) fn leave(&mut self) {
        (self.goal, self.composing, self.composes) = (None, None, false);
    }

    pub(in crate::session) fn hold_html(&mut self, html: Option<String>) {
        self.html = html;
    }

    pub(in crate::session) fn take_html(&mut self) -> Option<String> {
        self.html.take()
    }
}

fn collapsed(at: Boundary) -> (Boundary, Boundary) {
    (at, at)
}

/// The first text from a place on, or with `back` the last one before it.
fn text_beside(d: &Document, at: Boundary, host: NodeId, back: bool) -> Option<TextPosition> {
    if let Some(t) = d.text(at.node).filter(|_| d.is_text(at.node)) {
        return Some(TextPosition { node: at.node, offset: from_utf16(t, at.offset) });
    }
    let end = |n: NodeId| Some(TextPosition { node: n, offset: if back { d.text(n)?.len() } else { 0 } });
    let find = |n: NodeId| {
        let mut all = std::iter::once(n).chain(d.descendants(n)).filter(|&n| d.is_text(n));
        if back { all.last() } else { all.next() }
    };
    let mut beside = match back {
        true => at.offset.checked_sub(1).and_then(|i| d.children(at.node).nth(i)),
        false => d.children(at.node).nth(at.offset),
    };
    let mut parent = at.node;
    loop {
        while let Some(n) = beside {
            if let Some(text) = find(n) {
                return end(text);
            }
            beside = if back { d.prev_sibling(n) } else { d.next_sibling(n) };
        }
        if parent == host {
            return None;
        }
        beside = if back { d.prev_sibling(parent) } else { d.next_sibling(parent) };
        parent = d.parent(parent)?;
    }
}

/// Selects in a page without scripts, where nobody holds what was selected before.
fn select_still(d: &mut Document, at: (Boundary, Boundary)) {
    let old = d.selection().map(|s| s.range);
    if let (Ok(Some(_)), Some(old)) = (d.select(at.0, at.1), old) {
        d.drop_range(old);
    }
}

fn boundary_of(d: &Document, at: TextPosition) -> Boundary {
    Boundary::new(at.node, d.text(at.node).map_or(0, |t| to_utf16(t, at.offset)))
}

impl PageSession<'_> {
    pub(in crate::session) fn is_design(&self) -> bool {
        matches!(&self.engine, Engine::Live(l) if l.js().is_design_mode())
    }

    /// Where a node can be edited.
    pub(in crate::session) fn host_of(&self, node: NodeId) -> Option<EditingHost> {
        let design = self.is_design();
        self.engine.doc(|d| lean_dom::editing_host(d, node, design))
    }

    /// What the keyboard edits, if it is a part of the page and no control.
    pub(in crate::session) fn host_now(&self) -> Option<EditingHost> {
        if self.input.edit.is_some() {
            return None;
        }
        let node = match self.input.focus {
            Some(n) => n,
            None if self.is_design() => self.key_target()?,
            None => return None,
        };
        let control = self.engine.doc(|d| matches!(d.tag(node), Some(a::BUTTON | a::INPUT | a::SELECT | a::TEXTAREA | a::IFRAME)));
        self.host_of(node).filter(|_| !control)
    }

    /// Whether white space is shown as it is there.
    fn keeps_space(&self, host: NodeId) -> bool {
        use lean_style::WhiteSpace as W;
        let v = self.view.borrow();
        v.styles.as_ref().and_then(|s| s.get(host)).is_some_and(|s| matches!(s.text.white_space, W::Pre | W::PreWrap | W::BreakSpaces))
    }

    /// What is selected in a host, from where that began to the caret.
    fn chosen_in(&self, host: NodeId) -> Option<(Boundary, Boundary)> {
        let at = self.engine.doc(|d| d.selection().map(|s| (s.anchor, s.focus)))?;
        let inside = |b: Boundary| self.host_of(b.node).is_some_and(|h| h.node == host);
        (inside(at.0) && inside(at.1)).then_some(at)
    }

    /// Selects in the document, and tells script if that is something else than before.
    fn choose_in_page(&mut self, to: (Boundary, Boundary)) {
        let old = self.engine.doc(|d| d.selection().map(|s| (s.anchor, s.focus)));
        if old == Some(to) {
            return;
        }
        if let Engine::Still(d) = &mut self.engine {
            select_still(d, to);
            return;
        }
        self.stir(|js| js.select(Some(to)));
    }

    /// Before a key: the caret is at the start of a host that has got the focus by script or Tab.
    pub(super) fn enter_host(&mut self) {
        let Some(host) = self.host_now().map(|h| h.node) else { return };
        if self.chosen_in(host).is_none() {
            let keeps = self.keeps_space(host);
            let start = self.engine.doc(|d| lean_dom::all_of(d, host, keeps).0);
            self.choose_in_page(collapsed(start));
        }
    }

    /// What is selected in a host is what is drawn and copied.
    pub(super) fn mirror_host(&mut self) {
        // While the pointer selects, it goes the other way.
        if self.input.selecting_page {
            return;
        }
        let Some(host) = self.host_now().map(|h| h.node) else { return };
        let at = self.chosen_in(host).filter(|at| at.0 != at.1);
        self.input.selection = at.and_then(|(from, to)| {
            self.engine.doc(|d| {
                let back = d.compare_boundaries(from, to) == Some(std::cmp::Ordering::Greater);
                Some(Selection { from: text_beside(d, from, host, back)?, to: text_beside(d, to, host, !back)? })
            })
        });
    }

    /// The pointer has selected something in a host: script hears of it.
    pub(in crate::session) fn tell_host_selection(&mut self) {
        let (Some(host), Some(s)) = (self.host_now().map(|h| h.node), self.input.selection) else { return };
        let at = self.engine.doc(|d| (d.is_text(s.from.node) && d.is_text(s.to.node)).then(|| (boundary_of(d, s.from), boundary_of(d, s.to))));
        let Some(at) = at else { return };
        let inside = |b: Boundary| self.host_of(b.node).is_some_and(|h| h.node == host);
        if inside(at.0) && inside(at.1) {
            self.choose_in_page(at);
        }
    }

    // ----- the pointer -----

    /// What gets the focus with a press where the page can be edited: all of that, not a link
    /// in it.
    pub(super) fn focus_to_edit(&self, target: NodeId, to: Option<NodeId>) -> Option<NodeId> {
        let host = self.host_of(target).map(|h| h.node);
        self.engine.doc(|d| {
            let control = to.is_some_and(|n| matches!(d.tag(n), Some(a::BUTTON | a::INPUT | a::SELECT | a::TEXTAREA | a::IFRAME)));
            host.filter(|h| !control && forms::is_editable(d, *h)).or(to)
        })
    }

    /// Whether a selection that began in the host with the keyboard would leave it here.
    pub(in crate::session) fn is_beside_host(&self, node: NodeId) -> bool {
        self.host_now().is_some_and(|host| self.host_of(node).is_none_or(|h| h.node != host.node))
    }

    /// The secondary button leaves what is selected below it, and else puts the caret there.
    pub(super) fn menu_in_host(&mut self, target: NodeId, point: (f32, f32)) {
        let to = self.focus_to_edit(target, None);
        if to.is_none() && !self.is_pressed_to_edit(target) {
            return;
        }
        if to.is_some() {
            self.input.by_key = false;
            self.set_focus(to);
            self.led_to(to);
        }
        self.mirror_host();
        if self.selected_at(point).is_none() {
            let at = self.hit(point).and_then(|h| h.text_offset);
            self.input.clicks = 1;
            self.press_in_host(target, at, point, false);
            self.input.selecting_page = false;
        }
    }

    /// Whether a press on this is for editing, not for a link or the like.
    pub(super) fn is_pressed_to_edit(&self, target: NodeId) -> bool {
        let host = self.host_now().map(|h| h.node);
        host.is_some() && self.host_of(target).map(|h| h.node) == host
    }

    /// The button went down in a host that has the focus by now. `at` is the text there.
    pub(super) fn press_in_host(&mut self, target: NodeId, at: Option<TextPosition>, point: (f32, f32), extend: bool) {
        let Some(host) = self.host_now().map(|h| h.node) else { return };
        if !self.engine.doc(|d| connected(d, target) && std::iter::once(target).chain(around(d, target)).any(|n| n == host)) {
            return;
        }
        self.input.hosted.goal = None;
        self.end_host_composition();
        self.pause_undo(host);
        if self.input.clicks > 1 && at.is_some() {
            return self.tell_host_selection();
        }
        let old = self.chosen_in(host).map(|s| s.0);
        let Some(to) = self.place_at(host, target, at, point) else { return };
        let from = old.filter(|_| extend).unwrap_or(to);
        self.choose_in_page((from, to));
        // From here it is dragged on.
        let both = self.engine.doc(|d| Some((text_beside(d, from, host, false)?, text_beside(d, to, host, false)?)));
        self.input.selection = both.map(|(from, to)| Selection { from, to });
        self.input.selecting_page = both.is_some();
        self.update_listens();
    }

    /// The place for the caret that is closest to a point of the viewport.
    fn place_at(&self, host: NodeId, target: NodeId, at: Option<TextPosition>, point: (f32, f32)) -> Option<Boundary> {
        let keeps = self.keeps_space(host);
        let inside = |n: NodeId| self.host_of(n).is_some_and(|h| h.node == host);
        let found = at.filter(|t| inside(t.node)).map(|t| self.engine.doc(|d| boundary_of(d, t)));
        let blank = |n: NodeId| self.engine.doc(|d| d.is_element(n) && !matches!(d.tag(n), Some(a::IMG | a::HR | a::BR)) && d.text_content(n).trim().is_empty());
        let found = found.or_else(|| {
            if target == host {
                return None;
            }
            if inside(target) {
                return blank(target).then(|| Boundary::new(target, 0));
            }
            // Something in it that cannot be edited: beside that.
            let (parent, node) = self.engine.doc(|d| {
                std::iter::once(target).chain(around(d, target)).find_map(|n| d.parent(n).filter(|p| inside(*p)).map(|p| (p, n)))
            })?;
            let (r, fixed) = self.rect_of(node)?;
            let x = point.0 + if fixed { 0.0 } else { self.scroll().0 };
            let after = usize::from(x > r.x + r.width / 2.0);
            Some(Boundary::new(parent, self.engine.doc(|d| d.node_index(node)) + after))
        });
        // Beside an empty line.
        let found = found.or_else(|| {
            let children: Vec<NodeId> = self.engine.doc(|d| d.children(host).filter(|&n| d.is_element(n)).take(MOST_CHILDREN).collect());
            let line = children.into_iter().filter(|&n| blank(n)).find(|&n| {
                self.rect_of(n).is_some_and(|(r, fixed)| {
                    let y = point.1 + if fixed { 0.0 } else { self.scroll().1 };
                    r.height > 0.0 && y >= r.y && y < r.bottom()
                })
            })?;
            Some(Boundary::new(line, 0))
        });
        let found = found.or_else(|| self.text_at(point).filter(|t| inside(t.node)).map(|t| self.engine.doc(|d| boundary_of(d, t))));
        let found = found.unwrap_or_else(|| {
            // Above everything or below it.
            let (start, end) = self.engine.doc(|d| lean_dom::all_of(d, host, keeps));
            let above = self.caret_rect(host, start).is_some_and(|r| point.1 + self.scroll_for(host).1 < r.y);
            if above { start } else { end }
        });
        let design = self.is_design();
        self.engine.doc(|d| lean_dom::caret_near(d, found, design, keeps))
    }

    /// What is between places in the viewport and those of a host.
    fn scroll_for(&self, host: NodeId) -> (f32, f32) {
        if self.rect_of(host).is_some_and(|r| r.1) {
            (0.0, 0.0)
        } else {
            self.scroll()
        }
    }

    // ----- the caret -----

    /// Where the caret is drawn for a place in a host.
    pub(super) fn caret_rect(&self, host: NodeId, at: Boundary) -> Option<Rect> {
        if let Some((node, Some(part))) = self.place_in_host(at) {
            let (corner, _) = self.rect_of(node)?;
            return Some(Rect::new(corner.x + part.x, corner.y + part.y, 1.0, part.height));
        }
        // Without a letter: in an empty line, or beside a picture.
        let (element, before, breaks) = self.engine.doc(|d| {
            let text = d.is_text(at.node);
            let element = if text { d.parent(at.node)? } else { at.node };
            let mut n = match at.offset {
                _ if text => d.prev_sibling(at.node),
                0 => None,
                i => d.children(at.node).nth(i - 1),
            };
            let mut breaks = 0usize;
            while let Some(b) = n {
                let blank = d.is_text(b) && d.text(b).is_some_and(|t| t.trim().is_empty());
                if d.tag(b) == Some(a::BR) {
                    breaks += 1;
                } else if !blank {
                    break;
                }
                n = d.prev_sibling(b);
            }
            Some((element, n, breaks))
        })?;
        let (around, _) = self.rect_of(element).or_else(|| self.rect_of(host))?;
        let (inner, height) = {
            let v = self.view.borrow();
            let style = v.styles.as_ref()?.get(element)?;
            (content_box(around, style), (style.text.font_size * 1.25).clamp(1.0, 1000.0))
        };
        // Where an empty line begins.
        let side = {
            let v = self.view.borrow();
            let text = v.styles.as_ref().and_then(|s| s.get(element)).map(|s| (s.text.text_align, s.text.direction == Direction::Rtl));
            match text {
                Some((TextAlign::Center, _)) => inner.width / 2.0,
                Some((TextAlign::Right, _) | (TextAlign::Start, true) | (TextAlign::End, false)) => inner.width - 1.0,
                _ => 0.0,
            }
        };
        if let Some(b) = before {
            let last = self.engine.doc(|d| {
                let place = text_beside(d, Boundary::new(d.parent(b)?, d.node_index(b) + 1), d.parent(b)?, true)?;
                std::iter::once(place.node).chain(around_of(d, place.node)).any(|n| n == b).then(|| boundary_of(d, place))
            });
            let last = last.filter(|l| *l != at).and_then(|l| self.place_in_host(l)).and_then(|(n, part)| {
                let ((corner, _), part) = (self.rect_of(n)?, part?);
                Some(Rect::new(corner.x + part.x, corner.y + part.y, 1.0, part.height))
            });
            let last = last.or_else(|| {
                let (r, _) = self.rect_of(b)?;
                Some(Rect::new(r.right(), (r.bottom() - height).max(r.y), 1.0, height.min(r.height.max(1.0))))
            });
            if let Some(r) = last {
                return Some(match breaks {
                    0 => r,
                    n => Rect::new(inner.x + side, r.y + n.min(4096) as f32 * r.height, 1.0, r.height),
                });
            }
        }
        // The first thing in it may be a picture.
        Some(Rect::new(inner.x + side, inner.y + breaks.min(4096) as f32 * height, 1.0, height))
    }

    /// Layout has already moved the lines by each inner scroll offset. Only
    /// the clips need converting from viewport to page coordinates, and only
    /// for hosts that move with the document. Visible overflow stays visible.
    pub(super) fn host_clip(&self, host: NodeId, fixed: bool) -> Option<Rect> {
        let v = self.view.borrow();
        self.engine.doc(|d| v.look(d, |p| {
            let mut clip = p.clipped_to(host);
            let mut next = p.clipping_ancestor(host);
            while let Some(node) = next {
                if let Some(area) = p.clipped_to(node) {
                    clip = Some(clip.map_or(area, |r| clipped(r, area)));
                }
                next = p.clipping_ancestor(node);
            }
            let mut r = clip?;
            if !fixed {
                r.x += p.scroll.0;
                r.y += p.scroll.1;
            }
            Some(r)
        }))?
    }

    /// The caret of a host, and the lines below what is composed.
    pub(super) fn host_marks(&self, host: NodeId, clip: Option<Rect>) -> (Option<Rect>, Vec<Rect>) {
        let Some(at) = self.chosen_in(host) else {
            let keeps = self.keeps_space(host);
            let start = self.engine.doc(|d| lean_dom::all_of(d, host, keeps).0);
            return (self.caret_seen(host, start, clip), Vec::new());
        };
        let mut lines = Vec::new();
        if let Some((node, from, to)) = self.input.hosted.composing {
            let v = &mut *self.view.borrow_mut();
            let fonts = v.fonts.get_or_insert_with(FontContext::new);
            if let Some(layout) = &v.layout {
                lines = self.engine.doc(|d| {
                    let Some(text) = d.text(node).filter(|_| connected(d, node)) else { return Vec::new() };
                    let place = |at: usize| TextPosition { node, offset: from_utf16(text, at) };
                    layout.selection_rects(d, fonts, place(from), place(to))
                });
            }
        }
        for r in &mut lines {
            (r.y, r.height) = (r.y + r.height - 1.0, 1.0);
        }
        if let Some(area) = clip {
            clip_marks(&mut lines, area);
        }
        (self.caret_seen(host, at.1, clip), lines)
    }

    /// The caret, unless what is scrolled hides it.
    fn caret_seen(&self, host: NodeId, at: Boundary, clip: Option<Rect>) -> Option<Rect> {
        let r = self.caret_rect(host, at)?;
        let Some(outer) = clip else { return Some(r) };
        let (top, bottom) = (r.y.max(outer.y), r.bottom().min(outer.bottom()));
        (bottom - top > 1.0 && r.x >= outer.x - 1.0 && r.x <= outer.right()).then(|| Rect::new(r.x, top, r.width, bottom - top))
    }

    /// The byte in its text where the caret is, for those who look for the word there.
    pub(super) fn host_text_caret(&self) -> Option<TextPosition> {
        let host = self.host_now()?.node;
        let at = self.chosen_in(host)?.1;
        self.engine.doc(|d| text_beside(d, at, host, true))
    }

    /// The end of the line that is seen, or with `back` its start.
    fn line_end(&self, host: NodeId, at: Boundary, back: bool) -> Option<Boundary> {
        let (design, keeps) = (self.is_design(), self.keeps_space(host));
        let whole = self.engine.doc(|d| lean_dom::step(d, at, EditStep::Line, back, design, keeps))?;
        let (from, to) = (self.caret_rect(host, at)?, self.caret_rect(host, whole)?);
        if (from.y - to.y).abs() < from.height / 2.0 {
            return Some(whole);
        }
        // It is wrapped: the edge of the block shows where.
        let (dx, dy) = self.scroll_for(host);
        let (r, _) = self.rect_of(host)?;
        let left = back != self.way_in_host(host, at).unwrap_or(false);
        let x = if left { r.x + 1.0 } else { r.right() - 2.0 } - dx;
        let there = self.text_at((x, from.y + from.height / 2.0 - dy))?;
        let there = self.engine.doc(|d| boundary_of(d, there));
        self.host_of(there.node).filter(|h| h.node == host)?;
        Some(there)
    }

    /// A line up or down, as close to `goal` as it gets. `None` if there is no other line.
    fn line_beside(&self, host: NodeId, at: Boundary, goal: f32, back: bool) -> Option<Boundary> {
        let here = self.caret_rect(host, at)?;
        let (dx, dy) = self.scroll_for(host);
        let other = |r: &Rect| if back { r.y < here.y - here.height / 2.0 } else { r.y > here.y + here.height / 2.0 };
        let view = self.view.borrow().viewport();
        let middle = here.y + here.height / 2.0 - dy;
        for i in 1..24 {
            let way = (i as f32 * 0.5 + 0.5) * here.height.max(4.0);
            let y = if back { middle - way } else { middle + way };
            if y < 0.0 || y >= view.height {
                break;
            }
            let point = (goal.clamp(1.0, (view.width - 1.0).max(1.0)), y);
            let Some(hit) = self.hit(point) else { continue };
            if self.host_of(hit.node).is_none_or(|h| h.node != host) {
                continue;
            }
            let Some(to) = self.place_at(host, hit.node, hit.text_offset, point) else { continue };
            if self.caret_rect(host, to).is_some_and(|r| other(&r)) {
                return Some(to);
            }
        }
        // Step by step, for what is not in the window.
        let (design, keeps) = (self.is_design(), self.keeps_space(host));
        let mut best: Option<(f32, Boundary, f32)> = None;
        let mut now = at;
        for _ in 0..MOST_STEPS {
            let next = self.engine.doc(|d| lean_dom::step(d, now, EditStep::Char, back, design, keeps));
            let Some(next) = next.filter(|n| *n != now) else { break };
            now = next;
            let Some(r) = self.caret_rect(host, now) else { continue };
            if !other(&r) {
                continue;
            }
            if best.is_some_and(|b| (b.2 - r.y).abs() > r.height / 2.0) {
                break;
            }
            let far = (r.x - dx - goal).abs();
            if best.is_none_or(|b| far < b.0) {
                best = Some((far, now, r.y));
            }
        }
        best.map(|b| b.1)
    }

    /// Moves the caret, or with Shift the end of the selection. Returns whether the key is one
    /// for that.
    fn move_in_host(&mut self, host: NodeId, key: &Key, mods: Mods) -> bool {
        let line = cfg!(target_os = "macos") && mods.meta;
        let (back, step) = match key {
            Key::Left | Key::Right if line => (*key == Key::Left, Some(EditStep::Line)),
            Key::Left | Key::Right if mods.word() => (*key == Key::Left, Some(EditStep::Word)),
            Key::Left | Key::Right => (*key == Key::Left, Some(EditStep::Char)),
            Key::Home | Key::End if mods.primary() => (*key == Key::Home, Some(EditStep::All)),
            Key::Home | Key::End => (*key == Key::Home, Some(EditStep::Line)),
            Key::Up | Key::Down if line => (*key == Key::Up, Some(EditStep::All)),
            Key::Up | Key::Down => (*key == Key::Up, None),
            _ => return false,
        };
        if self.is_dirty() {
            self.refresh();
        }
        let Some((anchor, focus)) = self.chosen_in(host) else { return true };
        let (design, keeps) = (self.is_design(), self.keeps_space(host));
        let goal = self.input.hosted.goal.take();
        // The arrows go by sight where some of it goes to the left.
        let left = *key == Key::Left;
        let way = Some(()).filter(|()| matches!(key, Key::Left | Key::Right)).and_then(|()| self.way_in_host(host, focus));
        let letter = |s: &Self, at: Boundary, back: bool| s.engine.doc(|d| lean_dom::step(d, at, EditStep::Char, back, design, keeps));
        let back = match (way, step) {
            (Some(_), Some(EditStep::Word)) => left != self.runs_left(host, focus, |at, back| letter(self, at, back)),
            (Some(reads_left), _) => left != reads_left,
            (None, _) => back,
        };
        let to = match step {
            // Without Shift, the selection is left at the end that the key is for.
            Some(EditStep::Char) if anchor != focus && !mods.shift => {
                let first = self.engine.doc(|d| d.compare_boundaries(anchor, focus)) != Some(std::cmp::Ordering::Greater);
                let seen = way.and_then(|_| {
                    let (a, b) = (self.caret_rect(host, anchor)?, self.caret_rect(host, focus)?);
                    ((a.y - b.y).abs() < a.height / 2.0).then_some((a.x < b.x) == left)
                });
                Some(if seen.unwrap_or(first == back) { anchor } else { focus })
            }
            Some(EditStep::Char) if way.is_some() => {
                let to = self.place_beside(host, focus, left, way == Some(true), |at, back| letter(self, at, back));
                to.or_else(|| letter(self, focus, back))
            }
            Some(EditStep::Line) => self.line_end(host, focus, back).or_else(|| self.engine.doc(|d| lean_dom::step(d, focus, EditStep::Line, back, design, keeps))),
            Some(step) => self.engine.doc(|d| lean_dom::step(d, focus, step, back, design, keeps)),
            None => {
                let goal = goal.or_else(|| Some(self.caret_rect(host, focus)?.x - self.scroll_for(host).0));
                self.input.hosted.goal = goal;
                let to = goal.and_then(|x| self.line_beside(host, focus, x, back));
                to.or_else(|| self.engine.doc(|d| lean_dom::step(d, focus, EditStep::All, back, design, keeps)))
            }
        };
        self.pause_undo(host);
        if let Some(to) = to {
            self.choose_in_page((if mods.shift { anchor } else { to }, to));
        }
        self.show_host_caret();
        true
    }

    // ----- changes -----

    fn pause_undo(&mut self, host: NodeId) {
        match &mut self.engine {
            Engine::Live(l) => l.js().edit_pause(host),
            Engine::Still(_) => self.input.hosted.still.pause(host),
        }
    }

    /// Changes the document where the selection is.
    fn edit_page(
        &mut self,
        live: impl FnOnce(&mut JsRuntime) -> Option<Edited>,
        still: impl FnOnce(&mut Editing, &mut Document, (Boundary, Boundary), bool) -> Option<Edited>,
    ) -> Option<Edited> {
        if matches!(self.engine, Engine::Live(_)) {
            return self.stir(live).flatten();
        }
        let host = self.host_now()?.node;
        let (at, keeps) = (self.chosen_in(host)?, self.keeps_space(host));
        let Engine::Still(d) = &mut self.engine else { return None };
        let Some(done) = still(&mut self.input.hosted.still, &mut **d, at, keeps) else {
            // What it had done has been taken back, but the selection went along with that.
            if d.selection().map(|s| (s.anchor, s.focus)) != Some(at) {
                select_still(d, at);
            }
            return None;
        };
        select_still(d, done.selected);
        // Nobody has written down what is different.
        (self.pending.all, self.pending.layout) = (true, true);
        Some(done)
    }

    fn edit_with(&mut self, command: &EditCommand) -> Option<Edited> {
        self.edit_page(|js| js.edit(command), |editing, d, at, keeps| editing.run(d, at, command, keeps))
    }

    /// What a key that deletes is about to take out.
    fn reach_in(&self, host: NodeId, step: EditStep, back: bool) -> Option<(Boundary, Boundary)> {
        let (design, keeps) = (self.is_design(), self.keeps_space(host));
        let (anchor, focus) = self.chosen_in(host)?;
        if anchor != focus {
            return Some((anchor, focus));
        }
        if step == EditStep::Line {
            let end = self.line_end(host, focus, back).filter(|e| *e != focus);
            if let Some(end) = end {
                return Some(if back { (end, focus) } else { (focus, end) });
            }
        }
        self.engine.doc(|d| lean_dom::reach(d, focus, step, back, design, keeps))
    }

    /// Does something as the user, with the events for it.
    fn change_host(&mut self, kind: &str, data: Option<&str>, transfer: Option<Transfer>, command: &EditCommand) -> Option<Edited> {
        self.checked_change(kind, data, transfer, command, None)
    }

    pub(super) fn replace_service(&mut self, old: &lean_ipc::favor::ServiceText, word: &str) {
        let transfer = Transfer {
            items: vec![("text/plain".to_owned(), word.to_owned())],
            ..Transfer::default()
        };
        self.checked_change(
            "insertReplacementText",
            None,
            Some(transfer),
            &EditCommand::Text(word.to_owned()),
            Some(old),
        );
    }

    fn checked_change(
        &mut self,
        kind: &str,
        data: Option<&str>,
        transfer: Option<Transfer>,
        command: &EditCommand,
        service: Option<&lean_ipc::favor::ServiceText>,
    ) -> Option<Edited> {
        let host = self.host_now()?.node;
        let original = service.and_then(|_| self.chosen_in(host));
        if self.is_dirty() && matches!(command, EditCommand::Delete { step: EditStep::Line, .. }) {
            self.refresh();
        }
        let composing = self.input.hosted.composes;
        let deletes = match command {
            EditCommand::Delete { step, back } => Some((*step, *back)),
            _ => None,
        };
        let about = |s: &Self| match deletes {
            Some((step, back)) => s.reach_in(host, step, back),
            None => s.chosen_in(host),
        };
        let ranges = if self.heard(&["beforeinput"]) { about(self) } else { None };
        let ranges = ranges.map(|(from, to)| {
            let turned = self.engine.doc(|d| d.compare_boundaries(from, to)) == Some(std::cmp::Ordering::Greater);
            let (start, end) = if turned { (to, from) } else { (from, to) };
            StaticRange { start, end }
        });
        let fields = |transfer: Option<Transfer>, ranges: Vec<StaticRange>| EventData::Edit {
            input_type: kind.to_owned(),
            data: data.map(str::to_owned),
            is_composing: composing,
            transfer,
            ranges,
        };
        let go = self.fire(host, "beforeinput", fields(transfer.clone(), ranges.into_iter().collect()));
        if !go && !composing {
            // Script does it, or nobody.
            self.show_host_caret();
            return None;
        }
        if composing {
            self.fire(host, "compositionupdate", EventData::Composition { data: data.unwrap_or_default().to_owned() });
        }
        // It may have changed everything.
        if self.host_now().map(|h| h.node) != Some(host) {
            return None;
        }
        let was = self.chosen_in(host)?;
        if let Some(old) = service {
            self.mirror_host();
            if Some(was) != original || self.service_text(false).as_ref() != Some(old) {
                return None;
            }
        }
        if kind == "deleteByCut" && was.0 == was.1 {
            // Not the letter in front of it.
            return None;
        }
        if let Some((step, back)) = deletes.filter(|d| was.0 == was.1 && d.0 == EditStep::Line) {
            let part = self.reach_in(host, step, back)?;
            if let Engine::Still(d) = &mut self.engine {
                select_still(d, part);
            } else {
                self.stir(|js| js.select_quietly(Some(part)));
            }
        }
        let done = self.edit_with(command)?;
        self.after_edit(host, kind, done, fields(transfer, Vec::new()));
        Some(done)
    }

    fn after_edit(&mut self, host: NodeId, kind: &str, done: Edited, event: EventData) {
        self.input.hosted.goal = None;
        self.show_host_caret();
        if done.changed && !kind.is_empty() {
            self.fire(host, "input", event);
        }
        if !matches!(self.engine, Engine::Still(_)) {
            self.stir(|js| js.selection_changed());
        }
        self.words_typed();
    }

    /// Undo, redo, bold and the like: `beforeinput` first, then a command by its name.
    fn command_host(&mut self, host: NodeId, name: &str, kind: &str) {
        let fields = || EventData::Edit { input_type: kind.to_owned(), data: None, is_composing: false, transfer: None, ranges: Vec::new() };
        if !self.fire(host, "beforeinput", fields()) || self.host_now().map(|h| h.node) != Some(host) {
            return;
        }
        let done = self.edit_page(
            |js| js.edit_by_name(name).map(|d| d.0),
            |editing, d, at, keeps| editing.exec(d, at, name, "", keeps).map(|d| d.0),
        );
        if let Some(done) = done {
            self.after_edit(host, kind, done, fields());
        }
    }

    // ----- keys -----

    /// What a key does in a host. Returns whether it did anything.
    pub(super) fn host_key(&mut self, key: &Key, mods: Mods) -> bool {
        let Some(host) = self.host_now() else { return false };
        self.enter_host();
        let (plain, host) = (host.plain, host.node);
        let line = cfg!(target_os = "macos") && mods.meta;
        match key {
            Key::Text(t) if mods.primary() && !mods.alt => match t.to_lowercase().as_str() {
                "a" => {
                    let keeps = self.keeps_space(host);
                    let all = self.engine.doc(|d| lean_dom::all_of(d, host, keeps));
                    self.choose_in_page(all);
                }
                "c" => self.copy_host(host, false),
                "x" => self.copy_host(host, true),
                "z" if mods.shift => self.command_host(host, "redo", "historyRedo"),
                "z" => self.command_host(host, "undo", "historyUndo"),
                "y" if !cfg!(target_os = "macos") => self.command_host(host, "redo", "historyRedo"),
                "b" if !plain => self.command_host(host, "bold", "formatBold"),
                "i" if !plain => self.command_host(host, "italic", "formatItalic"),
                "u" if !plain => self.command_host(host, "underline", "formatUnderline"),
                _ => return false,
            },
            Key::Text(t) if !mods.ctrl && !mods.meta => {
                self.change_host("insertText", Some(t), None, &EditCommand::Text(t.clone()));
            }
            Key::Enter if mods.shift || plain => {
                self.change_host("insertLineBreak", None, None, &EditCommand::Break);
            }
            Key::Enter => {
                self.change_host("insertParagraph", None, None, &EditCommand::Paragraph);
            }
            Key::Backspace | Key::Delete => {
                let back = *key == Key::Backspace;
                let selected = self.chosen_in(host).is_some_and(|s| s.0 != s.1);
                let (step, name) = match () {
                    _ if selected => (EditStep::Char, "Content"),
                    _ if line => (EditStep::Line, "SoftLine"),
                    _ if mods.word() => (EditStep::Word, "Word"),
                    _ => (EditStep::Char, "Content"),
                };
                let kind = format!("delete{name}{}", if back { "Backward" } else { "Forward" });
                self.change_host(&kind, None, None, &EditCommand::Delete { step, back });
            }
            _ => return self.move_in_host(host, key, mods),
        }
        true
    }

    // ----- the clipboard -----

    /// The markup of what is selected on the page.
    pub(super) fn marked_html(&self) -> String {
        if self.has_chosen() {
            return String::new();
        }
        self.selection().map_or_else(String::new, |s| {
            let (from, to) = self.engine.doc(|d| (boundary_of(d, s.from), boundary_of(d, s.to)));
            self.html_of(from, to)
        })
    }

    /// The markup from one place to another, with whole addresses and nothing that does harm.
    fn html_of(&self, from: Boundary, to: Boundary) -> String {
        let html = {
            let v = self.view.borrow();
            let Some(styles) = &v.styles else { return String::new() };
            // As for the text in `selected_text`.
            let seen = |n: NodeId| match styles.get(n) {
                None => Seen::Nothing,
                Some(s) if s.layout.display == Display::None => Seen::Nothing,
                Some(s) if s.text.user_select == UserSelect::None || s.text.visibility != Visibility::Visible => Seen::Below,
                Some(_) => Seen::All,
            };
            self.engine.doc(|d| lean_dom::copy_html(d, from, to, &seen))
        };
        let encoding = self.services.borrow().encoding;
        lean_dom::clean_html(&html, &|link| resolve_link_in(&self.page_url, &self.base, link, encoding).map(|u| u.to_string()))
    }

    fn copy_host(&mut self, host: NodeId, cuts: bool) {
        if !self.clipboard_event(host, if cuts { "cut" } else { "copy" }) {
            return;
        }
        // Script may have selected something else for it. That is copied, as it is also what
        // is cut.
        let Some(host) = self.host_now().map(|h| h.node) else { return };
        if self.is_dirty() {
            self.refresh();
        }
        self.mirror_host();
        let text = self.selected_text().unwrap_or_default();
        let html = self.chosen_in(host).map_or_else(String::new, |at| self.html_of(at.0, at.1));
        if text.is_empty() && html.is_empty() {
            return;
        }
        self.put_in_clipboard(text, html);
        if cuts && self.chosen_in(host).is_some_and(|s| s.0 != s.1) {
            self.change_host("deleteByCut", None, None, &EditCommand::Delete { step: EditStep::Char, back: true });
        }
    }

    /// What does not fit goes without markup.
    pub(super) fn put_in_clipboard(&mut self, text: String, html: String) {
        // Without an element it says no more than the text.
        let fits = html.contains('<')
            && html.len() <= lean_ipc::act::MAX_PASTE
            && text.len() <= lean_ipc::act::MAX_PASTE;
        if fits {
            self.updates.push(Update::Copied(Box::new((text, html))));
        } else if !text.is_empty() {
            // With neither, what is in the clipboard stays.
            self.updates.push(Update::Clipboard(text));
        }
    }

    pub(super) fn paste_at(&mut self, target: NodeId, text: String, html: Option<String>) {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        self.enter_host();
        let files = std::mem::take(&mut self.input.hosted.files);
        let mut transfer = Transfer::default();
        for (name, bytes) in files {
            let mime = crate::session::forms::known_type(&name).unwrap_or_default();
            transfer.pasted.push((name, mime.to_owned(), bytes));
        }
        if !text.is_empty() || (transfer.pasted.is_empty() && html.is_none()) {
            transfer.items.push(("text/plain".into(), text.clone()));
        }
        transfer
            .items
            .extend(html.clone().map(|h| ("text/html".into(), h)));
        if self.heard(&["paste"]) {
            let event = TrustedEvent::new(
                "paste",
                EventData::Clipboard(transfer.clone(), TransferAccess::Read),
            );
            let out = self
                .stir(|js| js.dispatch(target.into(), &event))
                .unwrap_or_default();
            if out.default_prevented {
                if self.host_now().is_some() {
                    self.show_host_caret();
                }
                return;
            }
        }
        // A listener can move the focus. Only a rich editor can take a picture.
        let Some(host) = self.host_now() else {
            if !text.is_empty() {
                self.change_text("insertFromPaste", Some(&text), |t| t.insert(&text));
            }
            return;
        };
        let (host, plain) = (host.node, host.plain);
        let command = put_in(text, html.filter(|_| !plain)).or_else(|| {
            if plain {
                return None;
            }
            let (_, mime, bytes) = transfer.pasted.first()?;
            if !matches!(
                mime.as_str(),
                "image/png" | "image/jpeg" | "image/gif" | "image/webp"
            ) {
                return None;
            }
            Some(EditCommand::Html(format!(
                r#"<img src="data:{mime};base64,{}">"#,
                STANDARD.encode(bytes)
            )))
        });
        let Some(command) = command else { return };
        self.pause_undo(host);
        self.change_host("insertFromPaste", None, Some(transfer), &command);
        self.pause_undo(host);
    }

    /// Puts what is dropped at a point there. With `moves` it is what is selected in the same
    /// host, and is taken away where it was. Returns whether anything is different.
    pub(super) fn drop_in_host(&mut self, target: NodeId, point: (f32, f32), text: String, transfer: Transfer, moves: bool) -> bool {
        let to = self.focus_to_edit(target, None);
        if to.is_some() {
            self.input.by_key = false;
            self.set_focus(to);
            self.led_to(to);
        }
        let Some(EditingHost { node: host, plain, .. }) = self.host_now() else { return false };
        // Script has heard of the focus, and may have led it elsewhere.
        if !self.engine.doc(|d| connected(d, target) && std::iter::once(target).chain(around(d, target)).any(|n| n == host)) {
            return false;
        }
        let at = self.hit(point).and_then(|h| h.text_offset);
        let Some(mut to) = self.place_at(host, target, at, point) else { return false };
        let html = transfer.items.iter().find(|i| i.0 == "text/html" && !plain).map(|i| i.1.clone());
        let Some(command) = put_in(text, html) else { return false };
        self.end_host_composition();
        self.pause_undo(host);
        if let Some((from, till)) = self.chosen_in(host).filter(|s| moves && s.0 != s.1) {
            let order = |a, b| self.engine.doc(|d| d.compare_boundaries(a, b)).unwrap_or(std::cmp::Ordering::Equal);
            let (from, till) = if order(from, till).is_gt() { (till, from) } else { (from, till) };
            if order(from, to).is_le() && order(to, till).is_le() {
                // Where it is already.
                return false;
            }
            let mark = self.in_document(|d| {
                let range = d.create_range();
                let _ = d.set_range_start(range, to).and_then(|()| d.set_range_end(range, to));
                range
            });
            self.change_host("deleteByDrag", None, None, &EditCommand::Delete { step: EditStep::Char, back: true });
            let now = mark.and_then(|range| {
                self.in_document(|d| {
                    let now = d.range(range);
                    d.drop_range(range);
                    now
                })
            });
            let Some(now) = now.flatten().map(|r| r.start).filter(|b| self.host_of(b.node).is_some_and(|h| h.node == host)) else { return true };
            to = now;
        }
        self.choose_in_page(collapsed(to));
        self.change_host("insertFromDrop", None, Some(transfer), &command);
        self.pause_undo(host);
        true
    }

    /// Does something with the document that script does not hear of.
    fn in_document<R>(&mut self, f: impl FnOnce(&mut Document) -> R) -> Option<R> {
        match &mut self.engine {
            Engine::Still(d) => Some(f(&mut **d)),
            Engine::Live(_) => self.stir(|js| js.with_document_mut(f)),
        }
    }

    // ----- an input method -----

    /// Text that it works on, in place of what it has sent before.
    pub(super) fn compose_in_host(&mut self, text: &str, caret: Option<usize>, done: bool) {
        self.enter_host();
        let Some(host) = self.host_now().map(|h| h.node) else { return };
        if !self.input.hosted.composes {
            if done {
                // Nothing was seen of it before.
                if !text.is_empty() {
                    self.change_host("insertText", Some(text), None, &EditCommand::Text(text.to_owned()));
                }
                return;
            }
            self.mirror_host();
            let selected = self.selected_text().unwrap_or_default();
            self.input.hosted.composes = true;
            self.fire(host, "compositionstart", EventData::Composition { data: selected });
        }
        // Script may have moved the focus, or have changed the text.
        if self.host_now().map(|h| h.node) != Some(host) || !self.input.hosted.composes {
            return;
        }
        // Without what was sent before it goes where the caret is.
        let old = self.input.hosted.composing.take().filter(|&(node, from, to)| {
            // The node may be gone, and its number that of another one.
            let sent = &self.input.hosted.composed;
            self.host_of(node).is_some_and(|h| h.node == host)
                && self.engine.doc(|d| connected(d, node) && d.substring_data(node, from, to.saturating_sub(from)).is_ok_and(|t| t == *sent))
        });
        if let Some((node, from, to)) = old {
            let part = (Boundary::new(node, from), Boundary::new(node, to));
            if let Engine::Still(d) = &mut self.engine {
                select_still(d, part);
            } else {
                self.stir(|js| js.select_quietly(Some(part)));
            }
        }
        let end = self.change_host("insertCompositionText", Some(text), None, &EditCommand::Compose(text.to_owned()));
        // Only if script has left it there.
        let end = end.map(|d| d.selected.1).filter(|e| self.chosen_in(host).is_some_and(|s| s.1 == *e));
        // An `input` listener may have ended it.
        if let Some(end) = end.filter(|_| !done && self.input.hosted.composes) {
            let length = to_utf16(text, text.len());
            // With a line break in it, it is in more than one text.
            let from = end.offset.checked_sub(length).filter(|_| length > 0 && !text.contains(['\n', '\r']));
            let sent = from.and_then(|from| self.engine.doc(|d| d.substring_data(end.node, from, length).ok()));
            if let (Some(from), Some(sent)) = (from, sent) {
                self.input.hosted.composing = Some((end.node, from, end.offset));
                self.input.hosted.composed = sent;
                if let Some(caret) = caret.filter(|c| *c < text.len()) {
                    self.choose_in_page(collapsed(Boundary::new(end.node, from + to_utf16(text, caret))));
                }
            }
        }
        if done {
            self.input.hosted.composes = false;
            self.input.hosted.composing = None;
            self.fire(host, "compositionend", EventData::Composition { data: text.to_owned() });
            self.pause_undo(host);
        }
    }

    /// The input method is interrupted: what it has sent stays.
    pub(super) fn end_host_composition(&mut self) {
        if !std::mem::take(&mut self.input.hosted.composes) {
            return;
        }
        let part = self.input.hosted.composing.take();
        let text = part.and_then(|(node, from, to)| self.engine.doc(|d| d.substring_data(node, from, to.saturating_sub(from)).ok()));
        if let Some(focus) = self.key_target() {
            self.fire(focus, "compositionend", EventData::Composition { data: text.unwrap_or_default() });
        }
    }

    /// Whether an input method works in a host.
    pub(super) fn host_composes(&self) -> bool {
        self.input.hosted.composes
    }

    /// Another text for all that is in it.
    pub(super) fn replace_host(&mut self, host: EditingHost, text: &str) {
        self.mirror_host();
        self.enter_host();
        let keeps = self.keeps_space(host.node);
        let all = self.engine.doc(|d| lean_dom::all_of(d, host.node, keeps));
        self.choose_in_page(all);
        self.replace_in_host(None, text);
    }

    /// Another word for a part of a text.
    pub(super) fn replace_in_host(&mut self, part: Option<(TextPosition, TextPosition)>, word: &str) {
        if let Some((from, to)) = part {
            let at = self.engine.doc(|d| (boundary_of(d, from), boundary_of(d, to)));
            self.choose_in_page(at);
        }
        let transfer = Transfer { items: vec![("text/plain".to_owned(), word.to_owned())], ..Transfer::default() };
        self.change_host("insertReplacementText", None, Some(transfer), &EditCommand::Text(word.to_owned()));
    }
}

/// What puts text from elsewhere into a host: its markup, if there is any that does no harm.
fn put_in(text: String, html: Option<String>) -> Option<EditCommand> {
    let clean = html.map(|h| lean_dom::clean_html(&h, &|link| Url::parse(link).ok().map(|u| u.to_string())));
    match clean.filter(|h| !h.trim().is_empty()) {
        Some(html) => Some(EditCommand::Html(html)),
        None => Some(text).filter(|t| !t.is_empty()).map(EditCommand::Text),
    }
}

fn around_of(d: &Document, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    d.ancestors(node)
}
