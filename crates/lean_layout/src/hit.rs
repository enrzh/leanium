//! What is at a point, scrolling inside the page and the geometry of
//! selected text.
//!
//! Hit testing runs the painter without recording: what is painted last at
//! the point is what one sees and points at. Clips, transforms, scroll
//! offsets, stacking and `pointer-events` need no second implementation, and
//! only the boxes around the point are looked at.

use std::collections::HashMap;

use lean_dom::{atoms, Document, NodeId};
use lean_paint::{Affine, CornerRadii, FontContext, Point, Rect};
use lean_style::{ComputedStyle, Cursor, Overflow, PointerEvents, TextTransform, UserSelect};

use crate::boxes::*;
use crate::build::collapses;
use crate::finish::scrolls;
use crate::nodes::Nodes;
use crate::paint::{run, Painter};
use crate::paint_box::radii;
use crate::turn::{is_inner, Turn};
use crate::{LayoutResult, Size, View};

/// What [`LayoutResult::hit_test`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct HitResult {
    /// The innermost element at the point; the parent for text and for
    /// generated content.
    pub node: NodeId,
    /// The link (`<a>` or `<area>` with `href`) the element is in.
    pub link_href_node: Option<NodeId>,
    /// The cursor to show. `auto` is already resolved to
    /// [`Cursor::Text`] over text and [`Cursor::Default`] elsewhere.
    pub cursor: Cursor,
    /// Over text: the closest place for a caret.
    pub text_offset: Option<TextPosition>,
    /// The innermost element around the point that has more content than it
    /// shows and that a wheel can scroll. `None`: the page itself scrolls.
    pub scroll_node: Option<NodeId>,
}

/// A place in the text of the document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextPosition {
    /// A text node.
    pub node: NodeId,
    /// Bytes in the node's text, at a character boundary.
    pub offset: usize,
}

/// A text box, and where a part of it begins and ends in the text of the tree.
pub(crate) type Part = (u32, usize, usize);

/// An element whose content can be scrolled, by the user or a script.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct ScrollBox {
    /// The element.
    pub node: NodeId,
    /// Its padding box in page coordinates, where it is with nothing
    /// scrolled.
    pub rect: Rect,
    /// Size of the content, at least that of `rect`.
    pub content: Size,
    /// The current offset.
    /// Where lines follow each other to the left (`vertical-rl`), what is seen
    /// first is on the right, and `x` goes from there to negative values; the
    /// same for `y` where they go up.
    pub offset: Point,
    /// The user can scroll sideways and there is something to scroll to.
    pub scroll_x: bool,
    /// The same for up and down.
    pub scroll_y: bool,
    /// The least offset: zero, or less if what is in it begins at the right or
    /// at the bottom.
    pub start: Point,
}

/// The state of looking for what is at a point.
pub struct Probe {
    pub point: Point,
    /// For every open clip: whether the point is outside.
    clips: Vec<bool>,
    /// The box, and for text the piece with its left edge.
    hit: Option<(u32, Option<(Frag, f32)>)>,
    /// `point` at the time of the hit, inside of transforms.
    at: Point,
    /// Where the box that was hit begins.
    corner: Point,
}

impl Probe {
    pub fn new(point: Point) -> Self {
        Probe {
            point,
            clips: Vec::new(),
            hit: None,
            at: point,
            corner: Point::new(0.0, 0.0),
        }
    }

    pub fn enter(&mut self, area: Rect) {
        self.clips.push(!holds(area, self.point));
    }

    pub fn enter_path(&mut self, path: &lean_paint::ClipPath) {
        self.clips.push(!path.contains(self.point));
    }

    pub fn enter_round(&mut self, area: Rect, round: &CornerRadii) {
        self.clips.push(!holds(area, self.point) || in_corner(area, round, self.point));
    }

    pub fn leave(&mut self) {
        self.clips.pop();
    }
}

/// A piece of a line in a form control.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldLine {
    /// Top of the line relative to the field, including scrolling.
    pub top: f32,
    /// Where its baseline is.
    pub baseline: f32,
    /// How high the line is.
    pub height: f32,
    /// Where characters begin, in bytes of the text and in px, and the end of the last.
    /// In the order of the text.
    pub edges: Vec<(usize, f32)>,
}

/// An `<a>` or `<area>` with `href`.
fn is_link(doc: &Document, n: NodeId) -> bool {
    matches!(doc.tag(n), Some(atoms::A | atoms::AREA)) && doc.attr(n, atoms::HREF).is_some()
}

fn holds(r: Rect, p: Point) -> bool {
    p.x >= r.x && p.y >= r.y && p.x < r.right() && p.y < r.bottom()
}

/// Whether a point of a rectangle is cut off by one of its round corners.
fn in_corner(r: Rect, round: &CornerRadii, p: Point) -> bool {
    let beyond = |(rx, ry): (f32, f32), x: f32, y: f32| {
        // How far from the corner, in parts of the radius.
        let (x, y) = (1.0 - x / rx, 1.0 - y / ry);
        rx > 0.0 && ry > 0.0 && x > 0.0 && y > 0.0 && x * x + y * y > 1.0
    };
    let (left, top, right, bottom) = (p.x - r.x, p.y - r.y, r.right() - p.x, r.bottom() - p.y);
    beyond(round.top_left, left, top)
        || beyond(round.top_right, right, top)
        || beyond(round.bottom_right, right, bottom)
        || beyond(round.bottom_left, left, bottom)
}

/// The point that `m` moves to `p`.
pub fn undo(m: &Affine, p: Point) -> Option<Point> {
    let det = m.a * m.d - m.b * m.c;
    let (x, y) = (p.x - m.e, p.y - m.f);
    let out = Point::new((m.d * x - m.c * y) / det, (m.a * y - m.b * x) / det);
    (det != 0.0 && out.x.is_finite() && out.y.is_finite()).then_some(out)
}

impl Painter<'_> {
    /// Something is painted at `r`; takes note if the point is in it.
    pub fn touch(&mut self, id: u32, r: Rect, text: Option<(Frag, f32)>) {
        let st = self.st(id);
        let Some(p) = &mut self.probe else { return };
        let seen = holds(r, p.point) && !p.clips.contains(&true);
        if seen && st.text.pointer_events != PointerEvents::None {
            p.hit = Some((id, text));
            p.at = p.point;
            p.corner = Point::new(r.x, r.y);
        }
    }

    /// The same for a box, whose round corners are not a part of it.
    pub fn touch_box(&mut self, id: u32, r: Rect) {
        let Some(p) = &self.probe else { return };
        if holds(r, p.point) && !in_corner(r, &radii(self.st(id), r), p.point) {
            self.touch(id, r, None);
        }
    }

    /// The boundary between characters of a piece of text that is closest to
    /// `x`, in bytes from its start.
    fn caret(&mut self, f: &Frag, left: f32, x: f32) -> usize {
        let mut best = (f32::INFINITY, 0);
        for (at, edge) in self.edges_of(f) {
            let d = (left + edge - x).abs();
            if d < best.0 {
                best = (d, at);
            }
        }
        best.1
    }

    /// The same in the order of the text, which is not that of the distances
    /// where it goes to the left.
    pub(crate) fn ordered_edges(&mut self, f: &Frag) -> Vec<(usize, f32)> {
        let mut all = self.edges_of(f);
        all.sort_by_key(|e| e.0);
        all
    }

    /// The character boundaries of a piece of text and their distances from
    /// its left edge.
    fn edges_of(&mut self, f: &Frag) -> Vec<(usize, f32)> {
        let t = self.t;
        let Some(text) = t.text.get(f.a as usize..(f.a + f.b) as usize) else {
            return Vec::new();
        };
        let runs = self.shape(self.t.b(f.id).style, f.rtl, text);
        Self::run_edges(f, text, &runs)
    }

    pub(crate) fn run_edges(
        f: &Frag,
        text: &str,
        runs: &[lean_paint::ShapedRun],
    ) -> Vec<(usize, f32)> {
        let mut glyphs: Vec<(usize, f32)> = Vec::new();
        let order: Vec<_> = match f.rtl {
            true => runs.iter().rev().collect(),
            false => runs.iter().collect(),
        };
        for g in order.iter().flat_map(|r| &r.glyphs) {
            let at = (g.cluster as usize).min(text.len());
            let w = g.x_advance;
            match glyphs.last_mut() {
                Some(l) if l.0 == at => l.1 += w,
                _ => glyphs.push((at, w)),
            }
        }
        let mut starts: Vec<usize> = glyphs.iter().map(|g| g.0).collect();
        starts.push(text.len());
        starts.sort_unstable();
        let mut out = Vec::with_capacity(text.len() + 1);
        let mut x = 0.0;
        for (at, w) in glyphs {
            let end = starts[starts.partition_point(|s| *s <= at).min(starts.len() - 1)];
            let w = match f.h == 0.0 {
                true => w,
                false => w + crate::words::gaps(text, at, end) as f32 * f.h,
            };
            // Several characters may share a glyph.
            let inside = text.get(at..end).unwrap_or("");
            let n = inside.chars().count().max(1) as f32;
            for (i, (k, _)) in inside.char_indices().enumerate() {
                let part = w * i as f32 / n;
                out.push((at + k, if f.rtl { x + w - part } else { x + part }));
            }
            x += w;
        }
        out.push((text.len(), if f.rtl { 0.0 } else { x }));
        out
    }
}

/// Pairs of offsets, in rendered text and in the text node it comes from,
/// for every rendered character and the end.
pub(crate) fn pairs(shown: &str, source: &str, st: &ComputedStyle) -> Vec<(usize, usize)> {
    let space = |c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0C');
    let folds = collapses(st.text.white_space);
    let mut out = Vec::with_capacity(shown.len() + 1);
    let mut rest = source;
    // Characters still to come from one that became several.
    let mut more = 0;
    for (i, c) in shown.char_indices() {
        let at = |rest: &str| source.len() - rest.len();
        if more > 0 {
            more -= 1;
            out.push((i, at(rest)));
            continue;
        }
        if space(c) {
            out.push((i, at(rest)));
            let kept = rest.trim_start_matches(space);
            rest = if folds && kept.len() < rest.len() {
                kept
            } else {
                rest.get(1..).unwrap_or("")
            };
            continue;
        }
        if folds {
            rest = rest.trim_start_matches(space);
        }
        out.push((i, at(rest)));
        let mut chars = rest.chars();
        if let Some(s) = chars.next() {
            if s != c && crate::shown_case(st) != TextTransform::None {
                more = s.to_uppercase().count() - 1;
            }
        }
        rest = chars.as_str();
    }
    let end = match folds {
        true => source.trim_end_matches(space).len(),
        false => source.len(),
    };
    out.push((shown.len(), end.max(source.len() - rest.len())));
    out
}

impl LayoutResult {
    /// What is at a point of the window: `visible` is what is passed to
    /// [`display_list`](Self::display_list) and `point` is relative to its
    /// corner. `None` outside of everything. `doc` is the document as of the
    /// last layout or update.
    pub fn hit_test(
        &self,
        doc: &Document,
        fonts: &FontContext,
        visible: Rect,
        point: Point,
    ) -> Option<HitResult> {
        if !(point.x.is_finite() && point.y.is_finite()) {
            return None;
        }
        let mut p = run(self, fonts, &View::of(visible), Some(point));
        let probe = p.probe.take()?;
        let (id, text) = probe.hit?;
        let t = &self.tree;
        // Generated and anonymous boxes stand for their parents; the
        // viewport for the root element.
        let mut at = id;
        let node = loop {
            if at == NONE || at == 0 {
                break doc.document_element()?;
            }
            if let Some(top) = t.tops.iter().find(|t| t.behind == at) {
                break top.node;
            }
            let b = t.b(at);
            let n = NodeId::from_index(b.node as usize).filter(|_| b.node != 0);
            if let Some(n) = n.filter(|n| doc.is_element(*n)) {
                break n;
            }
            at = b.parent;
        };
        let nodes = Nodes {
            doc,
            flat: self.flat,
        };
        let inside = Point::new(probe.at.x - probe.corner.x, probe.at.y - probe.corner.y);
        let node = match at == id && text.is_none() {
            true => self.inline_beside(&nodes, id, node, inside).unwrap_or(node),
            false => node,
        };
        let own = std::iter::once(node).chain(nodes.ancestors(node));
        let st = p.st(id);
        let selectable = st.text.user_select != UserSelect::None;
        let cursor = match st.text.cursor {
            Cursor::Auto if text.is_some() && selectable => Cursor::Text,
            Cursor::Auto => Cursor::Default,
            c => c,
        };
        let text_offset = text.and_then(|(f, x)| {
            let at = p.caret(&f, x, probe.at.x);
            self.position(doc, f.id, f.a as usize + at)
        });
        let mut at = id;
        let scroll_node = loop {
            if at == NONE {
                break None;
            }
            let own = self.scroll_box(at).or_else(|| self.area_of(at));
            if let Some(s) = own.filter(|s| s.scroll_x || s.scroll_y) {
                break Some(s.node);
            }
            at = t.b(at).parent;
        };
        Some(HitResult {
            node,
            link_href_node: own.into_iter().find(|n| is_link(doc, *n)),
            cursor,
            text_offset,
            scroll_node,
        })
    }

    /// The inline element around a block next to which a point is, in the box
    /// `id` of `node`: all of the room beside the block belongs to it.
    fn inline_beside(&self, nodes: &Nodes, id: u32, node: NodeId, p: Point) -> Option<NodeId> {
        let t = &self.tree;
        if t.b(id).kind != Kind::Block || t.b(id).has(INLINE_KIDS) {
            return None;
        }
        let y = p.y + self.scroll_of(id).y;
        // Not next to it in the padding of the box.
        let (st, w) = (&self.styles[t.b(id).style as usize], t.b(id).w);
        let left = st.visual.border_left_width + st.padding().left.resolve(w);
        let right = st.visual.border_right_width + st.padding().right.resolve(w);
        if p.x < left || p.x >= w - right {
            return None;
        }
        let mut c = t.b(id).first;
        while c != NONE {
            let b = t.b(c);
            let own = NodeId::from_index(b.node as usize).filter(|_| b.node != 0);
            c = b.next;
            let Some(own) = own.filter(|_| b.in_flow() && b.kind != Kind::Inline) else {
                continue;
            };
            let m = self.styles[b.style as usize].margin();
            let of = |v: &lean_style::LengthOrAuto| v.resolve(t.b(id).w).unwrap_or(0.0).max(0.0);
            if y < b.y - of(m.top) || y >= b.y + b.h + of(m.bottom) {
                continue;
            }
            // Links with nothing but the block in them have no box, but not
            // everything without a box is inline.
            let inline = |n: &NodeId| {
                let of = |b: &BoxRec| {
                    let live = b.extra & crate::boxes::DEAD == 0;
                    live && b.kind == Kind::Inline && b.node as usize == n.index()
                };
                is_link(nodes.doc, *n) || t.boxes.iter().any(of)
            };
            let mut around = nodes.ancestors(own).take_while(|n| *n != node);
            if let Some(n) = around.find(inline) {
                return Some(n);
            }
        }
        None
    }

    /// The place in the document of an offset in `Tree::text`.
    fn position(&self, doc: &Document, id: u32, at: usize) -> Option<TextPosition> {
        let b = self.tree.b(id);
        let node = NodeId::from_index(b.node as usize).filter(|_| b.node != 0)?;
        let source = doc.text(node)?;
        let (start, end) = self.text_range(id)?;
        let shown = self.tree.text.get(start..end)?;
        let (from, piece) = self.piece(id, source);
        let all = pairs(shown, piece, &self.styles[b.style as usize]);
        let i = all.partition_point(|p| p.0 < at.saturating_sub(start));
        let mut offset = (from + all.get(i).or(all.last())?.1).min(source.len());
        while !source.is_char_boundary(offset) {
            offset -= 1;
        }
        Some(TextPosition { node, offset })
    }

    /// What a text box shows of the text of its node, and where that starts.
    pub(crate) fn piece<'s>(&self, id: u32, source: &'s str) -> (usize, &'s str) {
        let all = (0, source);
        let Some(&(a, b)) = self.tree.pieces.get(&id) else {
            return all;
        };
        let part = source.get(a as usize..b as usize);
        part.map_or(all, |p| (a as usize, p))
    }

    /// The rectangles that show a selection from one place to another, one or
    /// more per line, in page coordinates with elements scrolled as they are.
    /// The places may be in any order. Text that cannot be selected is left
    /// out.
    pub fn selection_rects(
        &self,
        doc: &Document,
        fonts: &FontContext,
        from: TextPosition,
        to: TextPosition,
    ) -> Vec<Rect> {
        self.part_rects(fonts, &self.selected_parts(doc, from, to))
    }

    /// The same for parts of text boxes.
    pub(crate) fn part_rects(&self, fonts: &FontContext, parts: &[Part]) -> Vec<Rect> {
        let mut p = run(self, fonts, &View::of(Rect::new(0.0, 0.0, 0.0, 0.0)), None);
        let mut out = Vec::new();
        for part in parts {
            self.push_part_rects(&mut p, *part, &mut out);
        }
        out
    }

    /// The text boxes from one place to another with what is selected of
    /// each, in document order.
    pub(crate) fn selected_parts(
        &self,
        doc: &Document,
        from: TextPosition,
        to: TextPosition,
    ) -> Vec<Part> {
        let mut out = Vec::new();
        let ends = [from.node.index() as u32, to.node.index() as u32];
        let ordered = from.node == to.node && from.offset > to.offset;
        let (mut from, mut to) = if ordered { (to, from) } else { (from, to) };
        let mut inside = false;
        // The node where it ends; that may have several boxes, one after
        // another.
        let mut last = None;
        let mut look = |id: u32| {
            let node = self.tree.b(id).node;
            if last.is_some_and(|l| l != node) {
                return true;
            }
            if ends.contains(&node) {
                if !inside && node != from.node.index() as u32 {
                    std::mem::swap(&mut from, &mut to);
                }
                inside = true;
                if node == to.node.index() as u32 {
                    last = Some(node);
                }
            }
            if inside {
                out.extend(self.selected(doc, id, &from, &to));
            }
            false
        };
        if self.tree.tops.is_empty() {
            self.texts_until(look);
            return out;
        }
        // The boxes of the top layer are not where their nodes are.
        let mut texts: HashMap<u32, Vec<u32>> = HashMap::new();
        self.texts_until(|id| {
            texts.entry(self.tree.b(id).node).or_default().push(id);
            false
        });
        for n in self.nodes(doc).descendants(doc.root()) {
            let own = texts.get(&(n.index() as u32));
            if own.into_iter().flatten().any(|id| look(*id)) {
                break;
            }
        }
        out
    }

    /// The rectangles that show each of many pieces of text, such as what a
    /// search has found: like [`selection_rects`](Self::selection_rects) for
    /// each, but all of them in one walk through the boxes. Text that cannot
    /// be selected counts as well.
    ///
    /// A piece goes from its first place to a later one. With `within`, in
    /// page coordinates, only the rectangles that touch it are returned, and
    /// what is above or below costs next to nothing.
    pub fn text_rects(
        &self,
        doc: &Document,
        fonts: &FontContext,
        pieces: &[(TextPosition, TextPosition)],
        within: Option<Rect>,
    ) -> Vec<Vec<Rect>> {
        self.piece_rects(doc, fonts, pieces, within, false, |r, _| r)
    }

    /// Unscrolled rectangles like text_boxes, with the direction of each shaped fragment.
    pub fn character_rects(
        &self,
        doc: &Document,
        fonts: &FontContext,
        pieces: &[(TextPosition, TextPosition)],
    ) -> Vec<Vec<(Rect, bool)>> {
        self.piece_rects(doc, fonts, pieces, None, true, |r, rtl| (r, rtl))
    }

    fn piece_rects<T: Clone>(
        &self,
        doc: &Document,
        fonts: &FontContext,
        pieces: &[(TextPosition, TextPosition)],
        within: Option<Rect>,
        unscrolled: bool,
        make: impl Fn(Rect, bool) -> T,
    ) -> Vec<Vec<T>> {
        let mut out = vec![Vec::new(); pieces.len()];
        let index = |p: &TextPosition| p.node.index() as u32;
        // By the node that they start in, and where those end that go on.
        let mut starts: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut ends: HashMap<u32, bool> = HashMap::new();
        for (i, (from, to)) in pieces.iter().enumerate() {
            starts.entry(index(from)).or_default().push(i as u32);
            if from.node != to.node {
                ends.insert(index(to), false);
            }
        }
        if !ends.is_empty() {
            self.texts_until(|id| {
                if let Some(there) = ends.get_mut(&self.tree.b(id).node) {
                    *there = true;
                }
                false
            });
        }
        let mut open: Vec<(u32, bool)> = Vec::new();
        let mut before = 0;
        // The text boxes with a part of any piece.
        let mut found: Vec<(u32, Vec<u32>)> = Vec::new();
        let mut look = |id: u32| {
            let node = self.tree.b(id).node;
            if node != before {
                before = node;
                open.retain(|(_, ended)| !ended);
                let new = starts.remove(&node).unwrap_or_default();
                open.extend(new.into_iter().map(|i| (i, false)));
                for (i, ended) in &mut open {
                    let (from, to) = &pieces[*i as usize];
                    // Without a box there, or with one before, only the start
                    // is shown.
                    let last = index(to);
                    let ahead = last != index(from) && ends.get(&last) == Some(&true);
                    *ended |= last == node || !ahead;
                }
                if let Some(there) = ends.get_mut(&node) {
                    *there = false;
                }
            }
            if !open.is_empty() && self.may_touch(id, within) {
                found.push((id, open.iter().map(|o| o.0).collect()));
            }
            open.is_empty() && starts.is_empty()
        };
        if self.tree.tops.is_empty() {
            self.texts_until(look);
        } else {
            let mut texts: HashMap<u32, Vec<u32>> = HashMap::new();
            self.texts_until(|id| {
                texts.entry(self.tree.b(id).node).or_default().push(id);
                false
            });
            for n in self.nodes(doc).descendants(doc.root()) {
                let own = texts.get(&(n.index() as u32));
                if own.into_iter().flatten().any(|id| look(*id)) {
                    break;
                }
            }
        }
        if found.is_empty() {
            return out;
        }
        let mut p = run(self, fonts, &View::of(Rect::new(0.0, 0.0, 0.0, 0.0)), None);
        // All that are in the lines of one block at once.
        let mut rest = &found[..];
        while let Some((id, _)) = rest.first() {
            let block = self.tree.frame_of(*id);
            let same = |f: &&(u32, Vec<u32>)| self.tree.frame_of(f.0) == block;
            let (now, later) = rest.split_at(rest.iter().take_while(same).count());
            rest = later;
            self.rects_in(
                &mut p, doc, block, now, pieces, within, &mut out, unscrolled, &make,
            );
        }
        out
    }

    /// Whether the lines that a text box is in can touch `within`.
    fn may_touch(&self, id: u32, within: Option<Rect>) -> bool {
        let t = &self.tree;
        let Some(within) = within.filter(|_| !t.turns) else {
            return true;
        };
        let block = t.frame_of(id);
        let lines = t.boxes.get(block as usize).and_then(|b| {
            let ifc = t.ifcs.get(b.aux as usize)?;
            t.lines.get(ifc.line_start as usize..ifc.line_end as usize)
        });
        let Some([first, .., last] | [first @ last]) = lines else {
            return false;
        };
        let own = Rect::new(0.0, first.y, 0.0, last.y + last.h - first.y);
        let r = self.line_on_page(block, own);
        r.bottom() >= within.y && r.y <= within.bottom()
    }

    /// Adds the parts of `pieces` that are in some text boxes of one block.
    #[allow(clippy::too_many_arguments)]
    fn rects_in<T>(
        &self,
        p: &mut Painter,
        doc: &Document,
        block: u32,
        texts: &[(u32, Vec<u32>)],
        pieces: &[(TextPosition, TextPosition)],
        within: Option<Rect>,
        out: &mut [Vec<T>],
        unscrolled: bool,
        make: &impl Fn(Rect, bool) -> T,
    ) {
        let t = &self.tree;
        let ifc = t.boxes.get(block as usize);
        let Some(ifc) = ifc.and_then(|b| t.ifcs.get(b.aux as usize)) else {
            return;
        };
        // What they are in the text that is shown: start, end, piece.
        let mut parts = HashMap::new();
        for (id, all) in texts {
            let b = t.b(*id);
            let st = &self.styles[b.style as usize];
            if st.text.visibility != lean_style::Visibility::Visible {
                continue;
            }
            let Some((start, stop)) = self.text_range(*id) else {
                continue;
            };
            let node = NodeId::from_index(b.node as usize).and_then(|n| doc.text(n));
            let Some((source, shown)) = node.zip(t.text.get(start..stop)) else {
                continue;
            };
            let (skipped, piece) = self.piece(*id, source);
            let map = pairs(shown, piece, st);
            let at = |place: &TextPosition| {
                let i = map.partition_point(|p| skipped + p.1 < place.offset);
                start + map.get(i).map_or(shown.len(), |p| p.0)
            };
            let own = |i: &u32| {
                let (from, to) = pieces.get(*i as usize)?;
                let here = |p: &TextPosition| p.node.index() as u32 == b.node;
                let first = if here(from) { at(from) } else { start };
                let end = if here(to) { at(to) } else { stop };
                (first < end).then_some((first, end, *i))
            };
            let mut own: Vec<_> = all.iter().filter_map(own).collect();
            own.sort_unstable();
            if !own.is_empty() {
                // Check once per text box, even when it wraps after every character.
                let ordered = own.windows(2).all(|w| w[0].1 <= w[1].1);
                parts.insert(*id, (own, ordered));
            }
        }
        if parts.is_empty() {
            return;
        }
        let lines = t.lines.get(ifc.line_start as usize..ifc.line_end as usize);
        let top = self.line_on_page(block, Rect::new(0.0, 0.0, 0.0, 0.0)).y;
        for l in lines.unwrap_or(&[]) {
            let seen = |w: Rect| t.turns || top + l.y + l.h >= w.y && top + l.y <= w.bottom();
            if !within.is_none_or(seen) {
                continue;
            }
            for f in t.frags_of(l).iter().filter(|f| f.kind == FragKind::Text) {
                let Some((own, ordered)) = parts.get(&f.id) else {
                    continue;
                };
                let (a, z) = (f.a as usize, (f.a + f.b) as usize);
                // Pieces that overlap may end later than those after them.
                let skip = match *ordered {
                    true => own.partition_point(|o| o.1 <= a),
                    false => 0,
                };
                let own = own[skip..].iter().take_while(|o| o.0 < z);
                let mut edges: Option<Vec<(usize, f32)>> = None;
                for &(first, end, i) in own.filter(|o| o.1 > a) {
                    let edges = edges.get_or_insert_with(|| p.ordered_edges(f));
                    let side = |at: usize| {
                        let at = at.clamp(a, z) - a;
                        let i = edges.partition_point(|e| e.0 < at);
                        edges.get(i).map_or(0.0, |e| e.1)
                    };
                    let (x, y) = (side(first), side(end));
                    let (left, right) = (x.min(y), x.max(y));
                    let r = Rect::new(f.x + left, l.y, right - left, l.h);
                    let r = if unscrolled {
                        self.on_page(block, r, false)
                    } else {
                        self.line_on_page(block, r)
                    };
                    let touches = |w: Rect| {
                        r.right() >= w.x
                            && r.x <= w.right()
                            && r.bottom() >= w.y
                            && r.y <= w.bottom()
                    };
                    if within.is_none_or(touches) {
                        out[i as usize].push(make(r, f.rtl));
                    }
                }
            }
        }
    }

    /// Visits the text boxes of nodes in the order of the boxes until
    /// `visit` returns true.
    pub(crate) fn texts_until(&self, mut visit: impl FnMut(u32) -> bool) {
        let t = &self.tree;
        let mut at = 0;
        while at != NONE {
            let b = *t.b(at);
            if b.kind == Kind::Text && b.node != 0 && visit(at) {
                break;
            }
            // The next box in document order.
            if b.kind != Kind::Text && b.first != NONE {
                at = b.first;
                continue;
            }
            while at != NONE && t.b(at).next == NONE {
                at = t.b(at).parent;
            }
            if at != NONE {
                at = t.b(at).next;
            }
        }
    }

    /// The text that a form control shows, and where the characters of its lines are, from
    /// the top left corner of the control, scrolled as it is. `None` if it shows none, or if lines go down.
    /// Of the lines above and below what is seen there are only the start and the end, and
    /// how high they are: a text can be long.
    pub fn field_lines(&self, fonts: &FontContext, node: NodeId) -> Option<(&str, Vec<FieldLine>)> {
        self.field_lines_with_limit(fonts, node, 0)
    }

    /// Include offscreen character edges for values up to the supplied byte limit.
    pub fn field_lines_with_limit(
        &self,
        fonts: &FontContext,
        node: NodeId,
        limit: usize,
    ) -> Option<(&str, Vec<FieldLine>)> {
        let t = &self.tree;
        let own = |b: &BoxRec| {
            b.kind == Kind::Control && b.node as usize == node.index() && b.extra & crate::boxes::DEAD == 0
        };
        let control = t.boxes.iter().find(|b| own(b)).filter(|_| !t.turns)?;
        let block = t.boxes.get(control.first as usize)?;
        let text = t.boxes.get(block.first as usize).filter(|b| b.kind == Kind::Text)?;
        let (start, stop) = self.text_range(block.first).filter(|_| text.next == NONE)?;
        let ifc = t.ifcs.get(block.aux as usize)?;
        let id = t.boxes.iter().position(|b| own(b))? as u32;
        let scroll = self.scroll_of(id);
        let (left, top) = (block.x - scroll.x, block.y - scroll.y);
        let mut p = run(self, fonts, &View::of(Rect::new(0.0, 0.0, 0.0, 0.0)), None);
        let mut out = Vec::new();
        for l in t.lines.get(ifc.line_start as usize..ifc.line_end as usize)? {
            for f in t.frags_of(l).iter().filter(|f| f.kind == FragKind::Text && f.id == block.first) {
                let from = (f.a as usize).checked_sub(start)?;
                let edges = match stop.saturating_sub(start) > limit
                    && (top + l.y + l.h < 0.0 || top + l.y > control.h)
                {
                    true => {
                        let (start, end) = if f.rtl { (f.w, 0.0) } else { (0.0, f.w) };
                        vec![(from, left + f.x + start), (from + f.b as usize, left + f.x + end)]
                    }
                    false => {
                        let edges = p.ordered_edges(f).into_iter();
                        edges.map(|(at, x)| (from + at, left + f.x + x)).collect()
                    }
                };
                out.push(FieldLine {
                    top: top + l.y,
                    baseline: top + f.y,
                    height: l.h,
                    edges,
                });
            }
        }
        // Pieces of a line that goes both ways are in the order in which they are seen.
        out.sort_by_key(|l| l.edges.first().map_or(0, |e| e.0));
        Some((t.text.get(start..stop)?, out))
    }

    /// Whether the character at a place in a text is one of a piece that goes to the left.
    pub fn goes_left(&self, doc: &Document, at: TextPosition) -> bool {
        let t = &self.tree;
        let mut left = false;
        self.texts_until(|id| {
            let b = *t.b(id);
            if b.node != at.node.index() as u32 {
                return false;
            }
            let found = (|| {
                let (start, stop) = self.text_range(id)?;
                let shown = t.text.get(start..stop)?;
                let (from, piece) = self.piece(id, doc.text(at.node)?);
                let all = pairs(shown, piece, &self.styles[b.style as usize]);
                let i = all.partition_point(|p| from + p.1 <= at.offset).checked_sub(1)?;
                let place = start + all.get(i)?.0;
                let ifc = t.ifcs.get(t.boxes.get(t.frame_of(id) as usize)?.aux as usize)?;
                let lines = t.lines.get(ifc.line_start as usize..ifc.line_end as usize)?;
                let is_it = |f: &&crate::boxes::Frag| f.kind == FragKind::Text && f.id == id && (f.a as usize..(f.a + f.b) as usize).contains(&place);
                lines.iter().flat_map(|l| t.frags_of(l)).find(is_it).map(|f| f.rtl)
            })();
            left = found == Some(true);
            found.is_some()
        });
        left
    }

    /// The text of a text box in `Tree::text`.
    pub(crate) fn text_range(&self, id: u32) -> Option<(usize, usize)> {
        let t = &self.tree;
        let block = t.frame_of(id);
        let ifc = t.ifcs.get(t.boxes.get(block as usize)?.aux as usize)?;
        let start = (ifc.text + t.b(id).first) as usize;
        Some((start, start + t.b(id).aux as usize))
    }

    /// What is selected of one text box.
    fn selected(
        &self,
        doc: &Document,
        id: u32,
        from: &TextPosition,
        to: &TextPosition,
    ) -> Option<Part> {
        let t = &self.tree;
        let b = *t.b(id);
        let st = &self.styles[b.style as usize];
        if st.text.user_select == UserSelect::None
            || st.text.visibility != lean_style::Visibility::Visible
        {
            return None;
        }
        let (start, stop) = self.text_range(id)?;
        let (mut first, mut end) = (start, stop);
        for (place, is_start) in [(from, true), (to, false)] {
            if place.node.index() as u32 != b.node {
                continue;
            }
            let text = doc.text(place.node).zip(t.text.get(start..stop));
            let (source, shown) = text?;
            let (from, piece) = self.piece(id, source);
            let all = pairs(shown, piece, st);
            let i = all.partition_point(|p| from + p.1 < place.offset);
            let at = start + all.get(i).map_or(shown.len(), |p| p.0);
            if is_start {
                first = at;
            } else {
                end = at;
            }
        }
        (first < end).then_some((id, first, end))
    }

    /// Adds where a part of a text box is.
    fn push_part_rects(&self, p: &mut Painter, (id, first, end): Part, out: &mut Vec<Rect>) {
        let t = &self.tree;
        let block = t.frame_of(id);
        if block == NONE {
            return;
        }
        let Some(ifc) = t.ifcs.get(t.b(block).aux as usize) else {
            return;
        };
        for l in t
            .lines
            .get(ifc.line_start as usize..ifc.line_end as usize)
            .unwrap_or(&[])
        {
            for f in t.frags_of(l) {
                let (a, z) = (f.a as usize, (f.a + f.b) as usize);
                if f.kind != FragKind::Text || f.id != id || z <= first || a >= end {
                    continue;
                }
                let edges = p.ordered_edges(f);
                let side = |at: usize| {
                    let at = at.clamp(a, z) - a;
                    edges.iter().find(|e| e.0 >= at).map_or(0.0, |e| e.1)
                };
                let (x, y) = (side(first), side(end));
                let (left, right) = (x.min(y), x.max(y));
                let own = Rect::new(f.x + left, l.y, right - left, l.h);
                out.push(self.line_on_page(block, own));
            }
        }
    }

    // ----- scrolling -----

    pub(crate) fn scroller(&self, id: u32) -> Option<&Scroller> {
        let all = &self.tree.scrollers;
        let i = all.binary_search_by_key(&id, |s| s.id).ok()?;
        all.get(i)
    }

    /// The padding box of a scroller without the room for scrollbars,
    /// relative to its corner.
    pub(crate) fn port(&self, id: u32) -> Rect {
        let b = self.tree.b(id);
        let v = &self.styles[b.style as usize].visual;
        let bars = crate::finish::gutter(&self.tree, id, &self.styles[b.style as usize]);
        let (x, y) = (v.border_left_width + bars[3], v.border_top_width + bars[0]);
        Rect::new(
            x,
            y,
            (b.w - x - v.border_right_width - bars[1]).max(0.0),
            (b.h - y - v.border_bottom_width - bars[2]).max(0.0),
        )
    }

    /// How far a box is scrolled, within what it has, along and across the
    /// lines around it.
    pub(crate) fn scroll_of(&self, id: u32) -> Point {
        let node = self.tree.b(id).node;
        let none = Point::new(0.0, 0.0);
        let Some(want) = self.scrolled.get(&node).filter(|_| node != 0) else {
            if let Some(line) = self.selected_line(id) {
                let b = self.tree.b(id);
                let visible = b.h
                    - self.tree.b(b.first).y
                    - self.styles[b.style as usize].visual.border_bottom_width;
                return self.field_offset(id, Point::new(0.0, line.y + line.h - visible));
            }
            return none;
        };
        let Some(s) = self.scroller(id) else {
            return self.field_offset(id, *want);
        };
        let port = self.port(id);
        let want = self.turn_around(id).back().apply(*want);
        Point::new(
            want.x.min(s.w - port.width).max(s.x),
            want.y.min(s.h - port.height).max(s.y),
        )
    }

    pub(crate) fn turn_around(&self, id: u32) -> Turn {
        Turn::around(&self.styles[self.tree.b(id).style as usize])
    }

    /// Where a part of a box is in the page: `r` is relative to its corner.
    /// Only the transforms that vertical lines are made of count. With
    /// `scrolled`, everything around the box is scrolled as it is.
    pub(crate) fn on_page(&self, id: u32, r: Rect, scrolled: bool) -> Rect {
        let t = &self.tree;
        let scrolled = scrolled && !self.scrolled.is_empty();
        if !t.turns && !scrolled {
            let (x, y) = t.offset_to(id, NONE);
            return Rect::new(r.x + x, r.y + y, r.width, r.height);
        }
        let (mut r, mut at) = (r, id);
        while at != NONE {
            let b = t.b(at);
            let st = &self.styles[b.style as usize];
            if is_inner(st) {
                let own = Rect::new(0.0, 0.0, b.w, b.h);
                r = crate::finish::page_transform(st, own).map_rect(&r);
            }
            (r.x, r.y) = (r.x + b.x, r.y + b.y);
            at = t.frame_of(at);
            if scrolled && at != NONE {
                let s = self.scroll_of(at);
                (r.x, r.y) = (r.x - s.x, r.y - s.y);
            }
        }
        r
    }

    /// The same for a part of a line in a block, with all scrolled as it is. The block may
    /// itself be what scrolls its lines.
    fn line_on_page(&self, block: u32, r: Rect) -> Rect {
        let s = self.scroll_of(block);
        self.on_page(block, Rect::new(r.x - s.x, r.y - s.y, r.width, r.height), true)
    }

    /// Where a box is in the page, see [`on_page`](Self::on_page).
    pub(crate) fn page_rect(&self, id: u32) -> Rect {
        let b = self.tree.b(id);
        self.on_page(id, Rect::new(0.0, 0.0, b.w, b.h), false)
    }

    fn scroll_box(&self, id: u32) -> Option<ScrollBox> {
        let s = self.scroller(id)?;
        let b = self.tree.b(id);
        let node = NodeId::from_index(b.node as usize).filter(|_| b.node != 0)?;
        let st = &self.styles[b.style as usize];
        let port = self.port(id);
        // One visible side of two becomes `auto`.
        let user = |o: Overflow| scrolls(st) && !matches!(o, Overflow::Hidden | Overflow::Clip);
        let (w, h) = (s.w - s.x, s.h - s.y);
        let mut content = Size::new(w, h);
        let mut moves = (
            user(st.layout.overflow_x) && w > port.width + 0.5,
            user(st.layout.overflow_y) && h > port.height + 0.5,
        );
        let turn = self.turn_around(id);
        let first = turn.matrix().apply(Point::new(s.x, s.y));
        let last = Point::new(s.w - port.width, s.h - port.height);
        let last = turn.matrix().apply(last);
        if turn != Turn::None {
            content = Size::new(h, w);
            moves = (moves.1, moves.0);
        }
        Some(ScrollBox {
            node,
            rect: self.on_page(id, port, false),
            content,
            offset: turn.matrix().apply(self.scroll_of(id)),
            start: Point::new(first.x.min(last.x).min(0.0), first.y.min(last.y).min(0.0)),
            scroll_x: moves.0,
            scroll_y: moves.1,
        })
    }

    /// All elements with `overflow: auto`, `scroll` or `hidden`, outer ones
    /// first unless the page was updated.
    pub fn scroll_boxes(&self) -> Vec<ScrollBox> {
        let all = self.tree.scrollers.iter();
        all.filter_map(|s| self.scroll_box(s.id)).collect()
    }

    /// Scrolls the content of an element and returns the offset it really
    /// has now, limited by its content; zero for elements that do not
    /// scroll. Needs no layout: the next display list shows it. Kept by
    /// [`update`](Self::update), but not by a new layout.
    ///
    /// Boxes with an anchor in there move with it. Where they do not fit
    /// anymore, [`wants_update`](Self::wants_update) says so.
    pub fn scroll_to(&mut self, node: NodeId, offset: Point) -> Point {
        let all = &self.tree.scrollers;
        let index = node.index() as u32;
        let id = all.iter().map(|s| s.id);
        let id = id.into_iter().find(|id| self.tree.b(*id).node == index);
        let Some(id) = id.or_else(|| self.long_field(node)) else {
            return Point::new(0.0, 0.0);
        };
        self.scrolled.insert(index, offset);
        let now = self.turn_around(id).matrix().apply(self.scroll_of(id));
        if now == Point::new(0.0, 0.0) && self.selected_line(id).is_none() {
            self.scrolled.remove(&index);
        } else {
            self.scrolled.insert(index, now);
        }
        if let Some(p) = &mut self.pending {
            // The next version of the page keeps those that both know.
            p.scrolled().insert(index, now);
        }
        self.follow(true);
        now
    }
}
