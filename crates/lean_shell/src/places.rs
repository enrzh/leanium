//! Where elements are in the window, and scrolling them there: what scripts ask
//! the hosts of [`script_host`](crate::script_host) and
//! [`session`](crate::session) for.

use std::cell::RefCell;
use std::collections::HashMap;

use lean_dom::{atoms as a, Document, NodeId};
use lean_js::{ClipArea, ElementLayout, ScrollAlign, ScrollBox, ScrollIntoView};
use lean_layout::{BoxIndex, LayoutResult};
use lean_paint::{FontContext, Point, Rect};
use lean_style::{ComputedStyle, Contain, Display, Float, LengthOrAuto, Overflow, PointerEvents, Position, StyleMap, Visibility};

use crate::computed::Used;
use crate::shadow::around;
use crate::svg_parts;

/// Query data lives only as long as the layout it describes.
#[derive(Default)]
pub(crate) struct Index {
    boxes: RefCell<BoxIndex>,
    pub(crate) foreign: crate::svg::foreign::Blocks,
}

impl Index {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn borrow_mut(&self) -> std::cell::RefMut<'_, BoxIndex> {
        self.boxes.borrow_mut()
    }

    pub fn get_mut(&mut self) -> &mut BoxIndex {
        self.boxes.get_mut()
    }
}

/// A page with its layout at some scroll position.
pub(crate) struct Places<'a> {
    pub doc: &'a Document,
    pub styles: &'a StyleMap,
    pub layout: &'a LayoutResult,
    pub fonts: &'a FontContext,
    pub images: &'a dyn lean_layout::ImageResolver,
    pub index: &'a Index,
    /// How far the page is scrolled, and its elements.
    pub scroll: (f32, f32),
    /// Where the page begins, which is 0 for script.
    pub start: Point,
    pub scrolls: &'a HashMap<NodeId, Point>,
}

/// Calls `f` with the elements that a node moves along with, innermost first,
/// until it returns `false`. Those between an absolutely positioned element and
/// what it is positioned in are not among them. Returns whether the node stays
/// where it is when the page is scrolled; `false` if `f` ended it.
pub(crate) fn carriers(
    doc: &Document,
    styles: &StyleMap,
    node: NodeId,
    mut f: impl FnMut(NodeId, &ComputedStyle) -> bool,
) -> bool {
    let Some(mut position) = styles.get(node).map(|s| s.layout.position) else { return false };
    for n in around(doc, node) {
        let Some(s) = styles.get(n).filter(|s| s.layout.display != Display::Contents) else { continue };
        let holds = match position {
            Position::Fixed => s.holds_fixed(),
            Position::Absolute => s.layout.position != Position::Static || s.holds_fixed(),
            _ => true,
        };
        if holds {
            if !f(n, s) {
                return false;
            }
            position = s.layout.position;
        }
    }
    position == Position::Fixed
}

/// How far a node is moved by what is scrolled around it, the page aside, and
/// whether it stays in place when that is scrolled.
pub(crate) fn shift(doc: &Document, styles: &StyleMap, scrolls: &HashMap<NodeId, Point>, node: NodeId) -> ((f32, f32), bool) {
    let mut by = (0.0, 0.0);
    let fixed = carriers(doc, styles, node, |n, _| {
        if let Some(p) = scrolls.get(&n) {
            by = (by.0 + p.x, by.1 + p.y);
        }
        true
    });
    (by, fixed)
}

/// How far `position: sticky` moves a node in a window that is scrolled to
/// `scroll`: itself, and everything around it.
pub(crate) fn stuck(layout: &LayoutResult, fonts: &FontContext, index: &mut BoxIndex, scroll: (f32, f32), node: NodeId) -> (f32, f32) {
    let size = layout.viewport();
    let by = layout.stuck(fonts, node, Rect::new(scroll.0, scroll.1, size.width, size.height), index);
    (by.x, by.y)
}

/// The offset that brings `from..to` into a window of `size` at `offset`.
fn into_view(how: ScrollAlign, (from, to): (f32, f32), size: f32, offset: f32) -> f32 {
    match how {
        ScrollAlign::Start => from,
        ScrollAlign::Center => (from + to - size) / 2.0,
        ScrollAlign::End => to - size,
        // What is larger than the window goes there with its near end, and
        // stays if it already fills it.
        ScrollAlign::Nearest => match (from < offset, to > offset + size) {
            (true, false) if to - from > size => to - size,
            (true, false) => from,
            (false, true) if to - from > size => from,
            (false, true) => to - size,
            _ => offset,
        },
    }
}

impl Places<'_> {
    /// The border box in the window, with transforms.
    fn rect(&self, node: NodeId) -> Option<Rect> {
        self.rect_with(node, true)
    }

    /// See [`JsHost::flat_rect`](lean_js::JsHost::flat_rect).
    pub fn flat(&self, node: NodeId) -> Option<[f64; 4]> {
        let r = self.rect_with(node, false)?;
        Some([r.x, r.y, r.width, r.height].map(f64::from))
    }

    fn rect_with(&self, node: NodeId, turned: bool) -> Option<Rect> {
        let index = &mut *self.index.borrow_mut();
        let r = self.layout.element_rect(self.doc, self.styles, self.fonts, node, index)?;
        let r = if turned { self.layout.transformed(node, r, index) } else { r };
        let (mut dx, mut dy) = (0.0, 0.0);
        let fixed = carriers(self.doc, self.styles, node, |n, _| {
            if let Some(p) = self.scrolls.get(&n) {
                if !turned {
                    (dx, dy) = (dx + p.x, dy + p.y);
                    return true;
                }
                // What is scrolled in a box is moved the way that the box is turned.
                let mut at = |x, y| self.layout.transformed(n, Rect::new(x, y, 0.0, 0.0), index);
                let (from, to) = (at(p.x, p.y), at(0.0, 0.0));
                (dx, dy) = (dx + from.x - to.x, dy + from.y - to.y);
            }
            true
        });
        let (sx, sy) = stuck(self.layout, self.fonts, index, self.scroll, node);
        let (x, y) = if fixed { (0.0, 0.0) } else { self.scroll };
        Some(Rect::new(r.x - x - dx + sx, r.y - y - dy + sy, r.width, r.height))
    }

    /// See [`JsHost::layout_rect`](lean_js::JsHost::layout_rect).
    pub fn bounds(&self, node: NodeId) -> Option<[f64; 4]> {
        let part = || {
            svg_parts::seen(
                &self.index.foreign,
                self.images,
                Some(self.fonts),
                self.doc,
                self.styles,
                node,
                |svg| self.drawing(svg),
            )
        };
        let r = self.rect(node).or_else(part)?;
        Some([r.x, r.y, r.width, r.height].map(f64::from))
    }

    /// The parts of a drawing at a point of the window, what is on top last.
    /// Nothing for other elements.
    pub fn svg_hits(&self, node: NodeId, point: (f32, f32), all: bool) -> Vec<NodeId> {
        if self.doc.tag(node) != Some(a::SVG) {
            return Vec::new();
        }
        let Some(place) = self.drawing(node) else { return Vec::new() };
        svg_parts::hits(&self.index.foreign, self.doc, self.styles, self.images, self.fonts, node, place, point, all)
    }

    /// See [`svg_parts::query`].
    pub fn svg_query(&self, node: NodeId, property: &str) -> Option<String> {
        svg_parts::query(Some(self.fonts), self.doc, self.styles, node, property, |svg| self.drawing(svg))
    }

    /// Where the content box of an `<svg>` begins in the window, how much larger
    /// it is shown than it is, and its size.
    fn drawing(&self, svg: NodeId) -> Option<([f32; 4], (f32, f32))> {
        let r = self.rect(svg)?;
        let Some(b) = self.layout.element_box(self.fonts, svg, &mut self.index.borrow_mut()) else {
            return Some(([r.x, r.y, 1.0, 1.0], (r.width, r.height)));
        };
        let edge = |i: usize| b.border[i] + b.padding[i];
        let larger = |seen: f32, own: f32| if own > 0.0 { seen / own } else { 1.0 };
        let (sx, sy) = (larger(r.width, b.size.width), larger(r.height, b.size.height));
        let size = ((b.size.width - edge(1) - edge(3)).max(0.0), (b.size.height - edge(0) - edge(2)).max(0.0));
        Some(([r.x + edge(3) * sx, r.y + edge(0) * sy, sx, sy], size))
    }

    /// The size of the border box without transforms, for `width` and `height`
    /// of the computed style.
    pub fn size(&self, node: NodeId) -> Option<(f32, f32)> {
        let index = &mut *self.index.borrow_mut();
        self.layout.element_rect(self.doc, self.styles, self.fonts, node, index).map(|r| (r.width, r.height))
    }

    /// What layout has made of an element, for `getComputedStyle`.
    pub fn used(&self, node: NodeId) -> Used {
        let size = self.size(node);
        let own = self.layout.element_box(self.fonts, node, &mut self.index.borrow_mut());
        let around = size.and_then(|_| self.around(node));
        Used { size, padding: own.map(|b| b.padding), around: around.map(|a| a.0), place: around.and_then(|a| self.place_in(node, a.1)), flows: self.flows(node) }
    }

    /// See [`Used::flows`].
    fn flows(&self, node: NodeId) -> bool {
        let Some(l) = self.styles.get(node).map(|s| &s.layout) else { return false };
        if l.float != Float::None || l.display.is_inline_level() || matches!(l.position, Position::Absolute | Position::Fixed) {
            return false;
        }
        let mut next = self.doc.flat_parent_element(node);
        while let Some(n) = next {
            match self.styles.get(n).map(|s| s.layout.display) {
                Some(Display::Contents) => next = self.doc.flat_parent_element(n),
                Some(Display::Block | Display::InlineBlock | Display::FlowRoot | Display::ListItem | Display::TableCell) => return true,
                _ => return false,
            }
        }
        true
    }

    /// See [`Used::place`]. `by` is what [`around_in`](Self::around_in) says of that.
    fn place_in(&self, node: NodeId, by: Option<(NodeId, [f32; 2])>) -> Option<(f32, f32)> {
        let l = &self.styles.get(node)?.layout;
        let nowhere = |one: &LengthOrAuto, other: &LengthOrAuto| (one, other) == (&LengthOrAuto::Auto, &LengthOrAuto::Auto);
        if !matches!(l.position, Position::Absolute | Position::Fixed) || !nowhere(&l.top, &l.bottom) && !nowhere(&l.left, &l.right) {
            return None;
        }
        let index = &mut *self.index.borrow_mut();
        let own = self.layout.node_rect_with(node, index)?;
        let (x, y) = match by {
            Some((outer, [left, top])) => self.layout.node_rect_with(outer, index).map(|r| (r.x + left, r.y + top))?,
            None => (0.0, 0.0),
        };
        Some((own.x - x, own.y - y))
    }

    /// The same of its `::before`, or its `::after`.
    pub fn used_beside(&self, node: NodeId, after: bool, style: &ComputedStyle) -> Used {
        let own = self.layout.generated_box(self.fonts, node, after, &mut self.index.borrow_mut());
        Used {
            size: own.map(|b| (b.size.width, b.size.height)),
            padding: own.map(|b| b.padding),
            around: own.and_then(|_| self.around_in(style.layout.position, Some(node))).map(|a| a.0),
            place: None,
            flows: false,
        }
    }

    /// The size of what the percentages of a box refer to: the content of the
    /// box that it is in, or for one that is taken out of the flow, all but
    /// the borders of the one that it is positioned in. `None` in a grid, where
    /// it is an area that only layout knows, and in a table.
    fn around(&self, node: NodeId) -> Option<((f32, f32), Option<(NodeId, [f32; 2])>)> {
        self.around_in(self.styles.get(node)?.layout.position, self.doc.flat_parent_element(node))
    }

    /// The same for one with this `position` in the element `next`. Also which element that is,
    /// with its borders on the left and at the top, unless it is the window.
    fn around_in(&self, position: Position, mut next: Option<NodeId>) -> Option<((f32, f32), Option<(NodeId, [f32; 2])>)> {
        let view = self.layout.viewport();
        let (fixed, out) = (position == Position::Fixed, matches!(position, Position::Absolute | Position::Fixed));
        while let Some(n) = next {
            next = self.doc.flat_parent_element(n);
            let s = self.styles.get(n)?;
            let holds = s.is_transformed() || !fixed && s.layout.position != Position::Static;
            if matches!(s.layout.display, Display::Inline | Display::Contents) {
                // Of those that are positioned in a line, layout knows more.
                if out && holds && s.layout.display == Display::Inline {
                    return None;
                }
                continue;
            }
            if out && !holds {
                continue;
            }
            if !matches!(s.layout.display, Display::Block | Display::InlineBlock | Display::Flex | Display::InlineFlex | Display::FlowRoot | Display::ListItem | Display::TableCell) {
                return None;
            }
            let b = self.layout.element_box(self.fonts, n, &mut self.index.borrow_mut())?;
            let edge = |i: usize| b.border[i] + if out { 0.0 } else { b.padding[i] };
            let size = ((b.size.width - edge(1) - edge(3)).max(0.0), (b.size.height - edge(0) - edge(2)).max(0.0));
            return Some((size, Some((n, [b.border[3], b.border[0]]))));
        }
        Some(((view.width, view.height), None))
    }

    /// See [`JsHost::zoom`](lean_js::JsHost::zoom). Never nothing.
    pub fn zoom(&self, node: NodeId) -> f64 {
        let zoom = f64::from(self.layout.zoom_of(node, &mut self.index.borrow_mut()));
        if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 }
    }

    /// See [`JsHost::element_layout`](lean_js::JsHost::element_layout).
    pub fn layout_of(&self, node: NodeId) -> Option<ElementLayout> {
        let bounds = self.bounds(node)?;
        let b = self.layout.element_box(self.fonts, node, &mut self.index.borrow_mut()).filter(|b| !b.is_inline);
        let Some(b) = b else { return Some(ElementLayout { bounds, ..ElementLayout::default() }) };
        let edge = |i: usize| b.border[i] + b.padding[i];
        let inner = |size: f32, one: usize, other: usize| (size - edge(one) - edge(other)).max(0.0);
        Some(ElementLayout {
            bounds,
            border_size: [b.size.width, b.size.height].map(f64::from),
            content: [b.padding[3], b.padding[0], inner(b.size.width, 1, 3), inner(b.size.height, 0, 2)].map(f64::from),
            vertical: false,
        })
    }

    /// Whether the window has taken the `overflow` of an element.
    pub fn gives_overflow_away(&self, node: NodeId) -> bool {
        let root = self.doc.document_element();
        let shows = |s: &ComputedStyle| [s.layout.overflow_x, s.layout.overflow_y] == [Overflow::Visible; 2];
        root == Some(node)
            || self.doc.tag(node) == Some(a::BODY)
                && self.doc.parent(node) == root
                && root.and_then(|r| self.styles.get(r)).is_none_or(|s| shows(s))
    }

    pub fn clips(&self, node: NodeId, s: &ComputedStyle) -> bool {
        let cut = [s.layout.overflow_x, s.layout.overflow_y] != [Overflow::Visible; 2] && !self.gives_overflow_away(node);
        s.layout.display != Display::Inline && (cut || s.rare.clip_path.is_some() || s.contains().has(Contain::PAINT))
    }

    /// See [`JsHost::clipping_ancestor`](lean_js::JsHost::clipping_ancestor).
    pub fn clipping_ancestor(&self, node: NodeId) -> Option<NodeId> {
        let mut found = None;
        carriers(self.doc, self.styles, node, |n, s| {
            found = self.clips(n, s).then_some(n);
            found.is_none()
        });
        found
    }

    /// See [`JsHost::clip_area`](lean_js::JsHost::clip_area).
    pub fn clip_area(&self, node: NodeId) -> Option<ClipArea> {
        let area = self.clipped_to(node)?;
        let area = [area.x, area.y, area.width, area.height].map(f64::from);
        Some(ClipArea { area, scrolls: self.scroller(node).is_some() })
    }

    /// The padding box of a clipping element in viewport coordinates.
    pub(crate) fn clipped_to(&self, node: NodeId) -> Option<Rect> {
        self.styles.get(node).filter(|s| self.clips(node, s))?;
        let (r, border) = (self.rect(node)?, self.border(node));
        Some(Rect::new(r.x + border[3], r.y + border[0], r.width - border[1] - border[3], r.height - border[0] - border[2]))
    }

    /// Whether an element is so close to what is seen that a picture in it has to
    /// be there soon: at most `margin` windows from the window, and as far from
    /// each box around it that cuts off or scrolls what is in it. Above the
    /// window, any distance counts as close. One without a box is where the
    /// closest around it is; without any, it could appear anywhere.
    pub fn is_near(&self, node: NodeId, margin: f32) -> bool {
        let size = self.layout.viewport();
        let (dx, dy) = (size.width * margin, size.height * margin);
        let mut all = std::iter::once(node).chain(around(self.doc, node));
        let Some((of, r)) = all.find_map(|n| Some((n, self.rect(n)?))) else { return true };
        if r.y > size.height + dy || r.x > size.width + dx || r.right() < -dx {
            return false;
        }
        let mut next = self.clipping_ancestor(of);
        while let Some(by) = next {
            if let Some(a) = self.clipped_to(by) {
                if r.x > a.right() + dx || r.right() < a.x - dx || r.y > a.bottom() + dy || r.bottom() < a.y - dy {
                    return false;
                }
            }
            next = self.clipping_ancestor(by);
        }
        true
    }

    /// The one on top at a point of the window as for the pointer of the user.
    fn top_at(&self, x: f32, y: f32) -> Option<NodeId> {
        let size = self.layout.viewport();
        let visible = Rect::new(self.scroll.0, self.scroll.1, size.width, size.height);
        self.layout.hit_test(self.doc, self.fonts, visible, Point::new(x, y)).map(|h| h.node)
    }

    /// The first of [`elements_at`](Self::elements_at), without a look at the others.
    pub fn element_at(&self, x: f64, y: f64) -> Option<NodeId> {
        let (x, y) = (x as f32, y as f32);
        let top = self.top_at(x, y)?;
        if Some(top) == self.doc.document_element() {
            return Some(top);
        }
        Some(self.svg_hits(top, (x, y), true).last().copied().unwrap_or(top))
    }

    /// See [`JsHost::elements_at`](lean_js::JsHost::elements_at): the one on
    /// top as for the pointer of the user, and what else is there in the order
    /// of the document, the last one first.
    pub fn elements_at(&self, x: f64, y: f64) -> Vec<NodeId> {
        let (px, py) = (x as f32, y as f32);
        let Some(top) = self.top_at(px, py) else { return Vec::new() };
        let root = self.doc.document_element();
        // Nothing is on the page there: what has a place is cut off.
        if Some(top) == root {
            return vec![top];
        }
        let within = |r: Rect| px >= r.x && py >= r.y && px < r.right() && py < r.bottom();
        // Whether a box lets what is in it be seen there.
        let mut lets = std::collections::HashMap::new();
        let mut is_seen = |of: NodeId| {
            let boxes = std::iter::successors(self.clipping_ancestor(of), |by| self.clipping_ancestor(*by));
            boxes.into_iter().all(|by| *lets.entry(by).or_insert_with(|| self.clipped_to(by).is_none_or(within)))
        };
        let is_there = |n: &NodeId| {
            let shown = self.styles.get(*n).is_some_and(|s| s.text.visibility == Visibility::Visible && s.text.pointer_events != PointerEvents::None);
            shown && (Some(*n) == root || self.rect(*n).is_some_and(within) && is_seen(*n))
        };
        let mut rest: Vec<NodeId> = self.doc.descendants(self.doc.root()).filter(|n| *n != top && self.doc.is_element(*n)).filter(is_there).collect();
        rest.push(top);
        // Inside of it, so on top of it.
        rest.extend(self.svg_hits(top, (px, py), true));
        rest.reverse();
        rest
    }

    fn border(&self, node: NodeId) -> [f32; 4] {
        let b = self.layout.element_box(self.fonts, node, &mut self.index.borrow_mut());
        b.map_or([0.0; 4], |b| b.border)
    }

    fn scroller(&self, node: NodeId) -> Option<lean_layout::ScrollBox> {
        let own = self.layout.scroll_boxes().into_iter().find(|b| b.node == node);
        own.or_else(|| self.layout.area_box(node, &mut self.index.borrow_mut()))
    }

    /// See [`JsHost::scroll_box`](lean_js::JsHost::scroll_box).
    pub fn scroll_box(&self, node: Option<NodeId>) -> Option<ScrollBox> {
        self.scrolling(node, true)
    }

    /// See [`JsHost::scroll_frame`](lean_js::JsHost::scroll_frame).
    pub fn scroll_frame(&self, node: Option<NodeId>) -> Option<ScrollBox> {
        self.scrolling(node, false)
    }

    /// The content of what does not scroll is only measured with `measure`.
    fn scrolling(&self, node: Option<NodeId>, measure: bool) -> Option<ScrollBox> {
        let Some(node) = node else {
            let (view, content) = (self.layout.viewport(), self.layout.content_size());
            return Some(ScrollBox {
                offset: [self.scroll.0 - self.start.x, self.scroll.1 - self.start.y].map(f64::from),
                content: [content.width.max(view.width), content.height.max(view.height)].map(f64::from),
                client: [0.0, 0.0, view.width, view.height].map(f64::from),
            });
        };
        let b = self.layout.element_box(self.fonts, node, &mut self.index.borrow_mut())?;
        if b.is_inline {
            return Some(ScrollBox::default());
        }
        let (w, h) = (b.size.width - b.border[1] - b.border[3], b.size.height - b.border[0] - b.border[2]);
        let client = [b.border[3], b.border[0], w.max(0.0), h.max(0.0)].map(f64::from);
        let (offset, content) = match self.scroller(node) {
            Some(s) => ([s.offset.x, s.offset.y].map(f64::from), [s.content.width, s.content.height].map(f64::from)),
            // What sticks out of it counts here, too.
            None => {
                let index = &mut *self.index.borrow_mut();
                let all = if measure { self.layout.overflow_size(node, index) } else { None };
                let all = all.map_or([0.0; 2], |s| [s.width, s.height].map(f64::from));
                let (at, more) = self.layout.field_scroll(node, index).unwrap_or_default();
                let more = [more.width, more.height].map(f64::from);
                ([at.x, at.y].map(f64::from), [client[2].max(all[0]) + more[0], client[3].max(all[1]) + more[1]])
            }
        };
        Some(ScrollBox { offset, content, client })
    }

    /// Limits an offset of the page to what there is.
    pub fn limit(&self, (x, y): (f32, f32)) -> (f32, f32) {
        let (view, content) = (self.layout.viewport(), self.layout.content_size());
        let one = |v: f32, max: f32| v.min(max).max(0.0);
        (one(x, content.width - view.width), one(y, content.height - view.height))
    }

    /// What has to be seen of an element that is scrolled to, in the window,
    /// with the space that is to be left around it in what scrolls it.
    fn target(&self, node: NodeId, part: Option<Rect>, around: Option<NodeId>, size: (f32, f32)) -> Option<Rect> {
        let mut r = self.rect(node)?;
        if let Some(part) = part {
            r = Rect::new(r.x + part.x, r.y + part.y, part.width, part.height);
        }
        let index = &mut *self.index.borrow_mut();
        let mut add = |[top, right, bottom, left]: [f32; 4]| {
            r = Rect::new(r.x - left, r.y - top, r.width + left + right, r.height + top + bottom);
        };
        if let (None, Some(own), Some(all)) = (part, self.layout.node_rect_with(node, index), self.layout.scroll_target(node, index)) {
            add([own.y - all.y, all.right() - own.right(), all.bottom() - own.bottom(), own.x - all.x]);
        }
        if let Some(s) = around.or_else(|| self.doc.document_element()).and_then(|n| self.styles.get(n)) {
            let s = s.scroll();
            let pad = |l: &lean_style::LengthOrAuto, size: f32| l.resolve(size).filter(|v| *v > 0.0).map_or(0.0, |v| v.min(size));
            add([
                pad(&s.scroll_padding_top, size.1),
                pad(&s.scroll_padding_right, size.0),
                pad(&s.scroll_padding_bottom, size.1),
                pad(&s.scroll_padding_left, size.0),
            ]);
        }
        Some(r)
    }

    /// What can be scrolled around a node, innermost first.
    fn scrollers(&self, node: NodeId) -> Vec<NodeId> {
        let all = self.layout.scroll_boxes();
        let mut out = Vec::new();
        if !all.is_empty() {
            carriers(self.doc, self.styles, node, |n, _| {
                out.extend(all.iter().any(|b| b.node == n).then_some(n));
                true
            });
        }
        out
    }
}

/// Something with a layout that can be scrolled.
pub(crate) trait Scrolls {
    /// Calls `f`, if there is a layout.
    fn look<R>(&self, doc: &Document, f: impl FnOnce(&Places) -> R) -> Option<R>;
    /// Scrolls an element, as far as that goes.
    fn scroll_element(&mut self, node: NodeId, to: Point);
    /// Scrolls the page to an offset that exists.
    fn scroll_page(&mut self, to: (f32, f32));

    /// See [`JsHost::scroll_to`](lean_js::JsHost::scroll_to).
    fn scroll(&mut self, doc: &Document, node: Option<NodeId>, to: [f64; 2]) {
        let to = to.map(|v| v as f32);
        match node {
            Some(node) => self.scroll_element(node, Point::new(to[0], to[1])),
            None => {
                if let Some(to) = self.look(doc, |p| p.limit((to[0] + p.start.x, to[1] + p.start.y))) {
                    self.scroll_page(to);
                }
            }
        }
    }

    /// Scrolls so that an element is in view: first the elements around it,
    /// then the page.
    fn show(&mut self, doc: &Document, node: NodeId, how: ScrollIntoView) {
        self.show_part(doc, node, None, how);
    }

    /// The same for a `part` of it, from its corner. That can be scrolled in it.
    fn show_part(&mut self, doc: &Document, node: NodeId, mut part: Option<Rect>, how: ScrollIntoView) {
        let place = |r: Rect, (x, y): (f32, f32), size: (f32, f32)| {
            let to_x = into_view(how.inline, (r.x + x, r.right() + x), size.0, x);
            (to_x, into_view(how.block, (r.y + y, r.bottom() + y), size.1, y))
        };
        let own = |p: &Places| Some((p.border(node), p.scroller(node)?));
        if let (Some(r), Some((border, b))) = (part, self.look(doc, own).flatten()) {
            let offset = (b.offset.x, b.offset.y);
            let inside = Rect::new(r.x - border[3], r.y - border[0], r.width, r.height);
            let (x, y) = place(inside, offset, (b.rect.width, b.rect.height));
            if (x, y) != offset {
                self.scroll_element(node, Point::new(x, y));
                let now = self.look(doc, |p| p.scroller(node)).flatten().map_or(b.offset, |b| b.offset);
                part = Some(Rect::new(r.x + offset.0 - now.x, r.y + offset.1 - now.y, r.width, r.height));
            }
        }
        for around in self.look(doc, |p| p.scrollers(node)).unwrap_or_default() {
            let to = self.look(doc, |p| {
                let (outer, border, b) = (p.rect(around)?, p.border(around), p.scroller(around)?);
                let r = p.target(node, part, Some(around), (b.rect.width, b.rect.height))?;
                let inside = Rect::new(r.x - outer.x - border[3], r.y - outer.y - border[0], r.width, r.height);
                Some(place(inside, (b.offset.x, b.offset.y), (b.rect.width, b.rect.height)))
            });
            if let Some((x, y)) = to.flatten() {
                self.scroll_element(around, Point::new(x, y));
            }
        }
        let to = self.look(doc, |p| {
            if carriers(p.doc, p.styles, node, |_, _| true) {
                return None;
            }
            let view = p.layout.viewport();
            let size = (view.width, view.height);
            let now = p.target(node, part, None, size)?;
            // To go to what sticks is to go where it belongs: it is in view
            // anyway. Only who wants no more than that can stay.
            let (dx, dy) = stuck(p.layout, p.fonts, &mut p.index.borrow_mut(), p.scroll, node);
            let stays = |how| matches!(how, ScrollAlign::Nearest);
            let x = if stays(how.inline) { now.x } else { now.x - dx };
            let y = if stays(how.block) { now.y } else { now.y - dy };
            Some(p.limit(place(Rect::new(x, y, now.width, now.height), p.scroll, size)))
        });
        if let Some(to) = to.flatten() {
            self.scroll_page(to);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_of_scroll_into_view() {
        use ScrollAlign::*;
        let at = |how, from, to| into_view(how, (from, to), 100.0, 50.0);
        assert_eq!(at(Start, 300.0, 320.0), 300.0);
        assert_eq!(at(End, 300.0, 320.0), 220.0);
        assert_eq!(at(Center, 300.0, 320.0), 260.0);
        assert_eq!(at(Nearest, 60.0, 80.0), 50.0, "in view already");
        assert_eq!(at(Nearest, 20.0, 40.0), 20.0);
        assert_eq!(at(Nearest, 300.0, 320.0), 220.0);
        assert_eq!(at(Nearest, 300.0, 520.0), 300.0, "too tall");
        assert_eq!(at(Nearest, 0.0, 120.0), 20.0, "too tall, from above");
        assert_eq!(at(Nearest, 0.0, 500.0), 50.0, "fills the window already");
    }
}
