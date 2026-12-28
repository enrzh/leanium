//! What is under the pointer in a drawing. Layout knows it as one picture.
//!
//! SEAM: percentages in an inner `<svg>` refer to the outer one, and clips from
//! external sheets and masks let everything through.

use lean_dom::{Document, NodeId};
use lean_paint::{Affine, FontContext, Point, Rect};
use lean_style::{Display, Overflow, PointerEvents as P, StyleMap, Visibility};

use super::{is_store, is_svg, paint_value, parts, view, Parts, MAX_DEPTH};

type Pair = (f32, f32);

/// The point that is moved to `at`.
fn undo(m: &Affine, at: Pair) -> Option<Pair> {
    let det = m.a * m.d - m.b * m.c;
    let (x, y) = (at.0 - m.e, at.1 - m.f);
    let p = ((m.d * x - m.c * y) / det, (m.a * y - m.b * x) / det);
    (det != 0.0 && p.0.is_finite() && p.1.is_finite()).then_some(p)
}

fn holds(r: &Rect, more: f32, p: Pair) -> bool {
    p.0 >= r.x - more && p.0 <= r.right() + more && p.1 >= r.y - more && p.1 <= r.bottom() + more
}

/// The elements at a point of the window, what is on top last, or only that one. `place` is as
/// for [`seen`](super::seen). In a drawing with too many parts those below are missing.
pub(crate) fn hits(
    blocks: &crate::svg::foreign::Blocks,
    doc: &Document,
    styles: &StyleMap,
    images: &dyn lean_layout::ImageResolver,
    fonts: &FontContext,
    svg: NodeId,
    ([x, y, sx, sy], size): ([f32; 4], (f32, f32)),
    point: Pair,
    all: bool,
) -> Vec<NodeId> {
    let mut p = parts(doc, styles, svg, size);
    p.fonts = Some(fonts);
    p.images = images;
    p.blocks = Some(blocks);
    let m = Affine::new(sx, 0.0, 0.0, sy, x, y).concat(&view(doc, svg, size));
    let mut found = Vec::new();
    for n in downwards(doc, svg) {
        p.probe(n, &m, point, 1, all, &mut found);
    }
    found.reverse();
    found
}

/// The children of a node, what is on top first.
fn downwards(doc: &Document, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    std::iter::successors(doc.last_child(node), |&n| doc.prev_sibling(n))
}

impl Parts<'_> {
    /// Adds what is at a point of the window in an element, whose parent has
    /// these units, what is on top first. Unless `all` is wanted one is enough.
    fn probe(&mut self, node: NodeId, outer: &Affine, at: Pair, depth: usize, all: bool, found: &mut Vec<NodeId>) {
        if self.left == 0 || !all && !found.is_empty() || depth > MAX_DEPTH {
            return;
        }
        self.left -= 1;
        let (doc, styles) = (self.doc, self.styles);
        let Some(tag) = doc.tag_name(node).filter(|_| is_svg(doc, node)) else { return };
        let Some(style) = styles.get(node).filter(|s| s.layout.display != Display::None) else { return };
        let m = outer.concat(&self.placed(node));
        let Some(p) = undo(&m, at) else { return };
        if self.is_cut_off(node, p) {
            return;
        }
        match tag {
            "g" | "a" | "switch" | "svg" => {
                if tag == "svg" && style.layout.overflow_x != Overflow::Visible {
                    let size = |name, whole| self.length(node, name, whole).unwrap_or(whole);
                    let (w, h) = (size("width", self.around.0), size("height", self.around.1));
                    let area = Rect::new(self.across(node, "x"), self.down(node, "y"), w, h);
                    if undo(outer, at).is_none_or(|p| !holds(&area, 0.0, p)) {
                        return;
                    }
                }
                for n in downwards(doc, node) {
                    self.probe(n, &m, at, depth + 1, all, found);
                }
            }
            "use" => {
                let Some(r) = self.referred(node).filter(|r| !self.refs.contains(&r.target)) else { return };
                let (m, around) = (m.concat(&r.step), self.around);
                let mut inside = Vec::new();
                self.refs.push(r.target);
                if let Some(size) = r.around {
                    self.around = size;
                    for n in downwards(doc, r.target) {
                        self.probe(n, &m, at, depth + 1, false, &mut inside);
                    }
                } else {
                    self.probe(r.target, &m, at, depth + 1, false, &mut inside);
                }
                self.refs.pop();
                self.around = around;
                // For the page there is only this element.
                if !inside.is_empty() && style.text.pointer_events != P::None {
                    found.push(node);
                }
            }
            "text" => {
                if let Some(n) = self.text(node).and_then(|t| t.hit(p.0, p.1)) {
                    if self.takes(n) != (false, false) {
                        found.push(n);
                    }
                }
            }
            "foreignObject" => {
                let Some(r) = self.own(node, depth) else {
                    return;
                };
                let inside = holds(&r, 0.0, p);
                if !inside
                    && style.layout.overflow_x != Overflow::Visible
                    && style.layout.overflow_y != Overflow::Visible
                {
                    return;
                }
                if self.blocks_left == 0 {
                    return;
                }
                self.blocks_left -= 1;
                let Some(fonts) = self.fonts else { return };
                let Some(blocks) = self.blocks else { return };
                let Some(measured) = blocks.get(node, r, || crate::svg::foreign::block(
                    doc,
                    styles,
                    fonts,
                    self.images,
                    node,
                    r,
                    &mut self.left,
                )) else {
                    return;
                };
                let local = (p.0 - r.x, p.1 - r.y);
                let block = &measured.block;
                let area = block.area;
                if !holds(&area, 0.0, local) {
                    return;
                }
                let point = Point::new(local.0 - area.x, local.1 - area.y);
                if let Some(hit) = block.layout.hit_test(doc, fonts, area, point) {
                    if hit.node != node && doc.ancestors(hit.node).any(|n| n == node) {
                        found.push(hit.node);
                    }
                }
                if inside && self.takes_boxes(node) && (all || found.is_empty()) {
                    found.push(node);
                }
            }
            "image" => {
                if self.takes_boxes(node) && self.own(node, depth).is_some_and(|r| holds(&r, 0.0, p)) {
                    found.push(node);
                }
            }
            "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" => {
                let (fill, stroke) = self.takes(node);
                if !fill && !stroke {
                    return;
                }
                // A miter is at most this much longer, unless the page says so.
                let more = if stroke { self.half_stroke(node) * 4.0 } else { 0.0 };
                if self.own(node, depth).is_none_or(|r| !holds(&r, more, p)) {
                    return;
                }
                let point = [f64::from(p.0), f64::from(p.1)];
                if self.trace(node, point, 0.0).is_some_and(|t| fill && t.in_fill() || stroke && t.in_stroke()) {
                    found.push(node);
                }
            }
            _ => {}
        }
    }

    /// Whether the pointer hits the area and the line of a shape.
    fn takes(&self, node: NodeId) -> (bool, bool) {
        let Some(style) = self.styles.get(node) else { return (false, false) };
        let seen = style.text.visibility == Visibility::Visible;
        let drawn = |property| paint_value(self.doc, self.styles, node, property).is_some_and(|v| v != "none");
        match style.text.pointer_events {
            P::Auto | P::VisiblePainted if seen => (drawn("fill"), drawn("stroke")),
            P::VisibleFill if seen => (true, false),
            P::VisibleStroke if seen => (false, true),
            P::Visible if seen => (true, true),
            P::Painted => (drawn("fill"), drawn("stroke")),
            P::Fill => (true, false),
            P::Stroke => (false, true),
            P::All | P::BoundingBox => (true, true),
            _ => (false, false),
        }
    }

    /// Whether the pointer hits a picture.
    fn takes_boxes(&self, node: NodeId) -> bool {
        self.styles.get(node).is_some_and(|s| match s.text.pointer_events {
            P::None => false,
            P::Painted | P::Fill | P::Stroke | P::All | P::BoundingBox => true,
            _ => s.text.visibility == Visibility::Visible,
        })
    }

    /// Whether the `clip-path` of an element hides a point in its own units.
    fn is_cut_off(&mut self, node: NodeId, p: Pair) -> bool {
        let doc = self.doc;
        let inline = doc.attr_by_name(node, "style").and_then(|style| {
            style
                .split(';')
                .filter_map(|s| s.split_once(':'))
                .rfind(|(k, _)| k.trim().eq_ignore_ascii_case("clip-path"))
        });
        let path = self
            .styles
            .get(node)
            .and_then(|s| s.rare.clip_path.as_deref());
        let link = match path {
            Some(lean_style::ClipPath::Fragment(url)) => &**url,
            _ => {
                let value = inline
                    .map(|(_, v)| v)
                    .or_else(|| doc.attr_by_name(node, "clip-path"));
                let link = value.and_then(|v| v.trim().strip_prefix("url("));
                let Some(link) = link.and_then(|v| v.strip_suffix(')')) else {
                    return false;
                };
                link
            }
        };
        let id = link.trim().trim_matches(['"', '\'']).strip_prefix('#');
        let Some(clip) = id.and_then(|id| self.find(node, id)) else { return false };
        if doc.tag_name(clip) != Some("clipPath") {
            return false;
        }
        let mut p = p;
        if doc.attr_by_name(clip, "clipPathUnits") == Some("objectBoundingBox") {
            let Some(r) = self.own(node, 0).filter(|r| r.width > 0.0 && r.height > 0.0) else { return true };
            p = ((p.0 - r.x) / r.width, (p.1 - r.y) / r.height);
        }
        let m = self.placed(clip);
        for n in doc.children(clip).filter(|n| doc.is_element(*n)) {
            let Some(left) = self.left.checked_sub(1) else { return true };
            self.left = left;
            // Too much to look at in detail.
            if matches!(doc.tag_name(n), Some("text" | "use")) {
                return false;
            }
            let Some(own) = undo(&m.concat(&self.placed(n)), p) else { continue };
            if self.trace(n, [f64::from(own.0), f64::from(own.1)], 0.0).is_some_and(|t| t.in_fill()) {
                return false;
            }
        }
        true
    }

    /// The element with an id in the tree of another one.
    pub(super) fn find(&mut self, from: NodeId, id: &str) -> Option<NodeId> {
        let doc = self.doc;
        let ids = self.ids.get_or_insert_with(|| {
            let mut ids = std::collections::HashMap::new();
            for n in doc.descendants(doc.containing_shadow_root(from).unwrap_or(doc.root())) {
                if let Some(id) = doc.id(n) {
                    ids.entry(doc.atom_str(id)).or_insert(n);
                }
            }
            ids
        });
        ids.get(id).copied()
    }

    /// What a `<use>` shows. `None` if that is not in this document.
    pub(super) fn referred(&mut self, node: NodeId) -> Option<Referred> {
        let doc = self.doc;
        let link = doc.attr_by_name(node, "href");
        let link = link.or_else(|| doc.attr_ns(node, lean_dom::Namespace::XLink, lean_dom::atoms::HREF))?;
        let target = self.find(node, link.trim().strip_prefix('#')?)?;
        let mut step = Affine::translate(self.across(node, "x"), self.down(node, "y"));
        let mut around = None;
        if matches!(doc.tag_name(target), Some("symbol" | "svg")) {
            let size = |name, whole| {
                let own = self.length(node, name, whole).or_else(|| self.length(target, name, whole));
                own.unwrap_or(whole)
            };
            let size = (size("width", self.around.0), size("height", self.around.1));
            step = step.concat(&view(doc, target, size));
            around = Some(super::view_box(doc, target).map_or(size, |v| (v[2], v[3])));
        } else if doc.tag_name(target).is_none_or(is_store) {
            return None;
        }
        Some(Referred { target, step, around })
    }

    /// The box of what a `<use>` shows, in its units.
    pub(super) fn instance(&mut self, node: NodeId, depth: usize) -> Option<Rect> {
        let r = self.referred(node).filter(|r| !self.refs.contains(&r.target))?;
        let outer = self.around;
        let step = match r.around {
            Some(size) => {
                self.around = size;
                r.step
            }
            None => r.step.concat(&self.placed(r.target)),
        };
        self.refs.push(r.target);
        let own = self.own(r.target, depth + 1);
        self.refs.pop();
        self.around = outer;
        own.map(|own| step.map_rect(&own))
    }
}

/// What a `<use>` shows.
pub(super) struct Referred {
    pub target: NodeId,
    /// From the units that the parent of the target counts as having, or for
    /// one with a `viewBox`, from those inside of it.
    pub step: Affine,
    /// What percentages refer to in one with a size of its own.
    pub around: Option<(f32, f32)>,
}
