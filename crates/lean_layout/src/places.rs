//! Where the boxes of elements are, for scripts that ask for many of them.

use std::collections::{HashMap, HashSet};

use lean_dom::{Document, NodeId};
use lean_paint::{Affine, FontContext, Point, Rect};
use lean_style::{AnimatedPart, Display, Float, Position, StyleMap};

use crate::boxes::Tracks;
use crate::boxes::{self, FragKind, Kind, NONE};
use crate::finish::page_transform;
use crate::turn::{is_inner, Turn};
use crate::{paint, LayoutResult, Size, View};

/// So many elements are looked for among all boxes before that is prepared.
const SCANS: u32 = 4;

/// Finds the boxes of elements of one [`LayoutResult`] quickly once there were a
/// few questions. The owner [clears](Self::clear) it when the layout has changed.
#[derive(Default)]
pub struct BoxIndex {
    asked: u32,
    /// Nodes and their boxes, in this order.
    list: Vec<(u32, u32)>,
}

impl BoxIndex {
    /// Forgets everything, as after a change of the layout.
    pub fn clear(&mut self) {
        self.asked = 0;
        // Another layout is likely to need as much, but nobody may ask.
        self.list = Vec::new();
    }

    /// Heap bytes held.
    pub fn memory_usage(&self) -> usize {
        self.list.capacity() * std::mem::size_of::<(u32, u32)>()
    }
}

/// The principal box of an element.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct ElementBox {
    /// Its border box without transforms.
    pub size: Size,
    /// Widths of the border: top, right, bottom, left.
    pub border: [f32; 4],
    /// The same of the padding.
    pub padding: [f32; 4],
    /// It is a piece of a line, as of a `<span>`: without a size of its own.
    pub is_inline: bool,
}

impl LayoutResult {
    /// The boxes of a node in the order of the tree.
    pub(crate) fn boxes_of(&self, node: NodeId, index: &mut BoxIndex) -> Vec<u32> {
        let key = node.index() as u32;
        let all = self.tree.boxes.iter().enumerate();
        let counts =
            |b: &boxes::BoxRec| b.node != 0 && b.extra & boxes::DEAD == 0 && b.kind != Kind::Text;
        if index.asked < SCANS {
            index.asked += 1;
            return all
                .filter(|(_, b)| b.node == key && counts(b))
                .map(|(i, _)| i as u32)
                .collect();
        }
        if index.list.is_empty() {
            index.list = all
                .filter(|(_, b)| counts(b))
                .map(|(i, b)| (b.node, i as u32))
                .collect();
            index.list.sort_unstable();
        }
        let from = index.list.partition_point(|e| e.0 < key);
        index.list[from..]
            .iter()
            .take_while(|e| e.0 == key)
            .map(|e| e.1)
            .collect()
    }

    /// How much larger an element is laid out because of the `zoom` of it and
    /// of everything around it. What scripts ask for in px, like `offsetWidth`
    /// or the used `width`, is the size divided by it.
    pub fn zoom_of(&self, node: NodeId, index: &mut BoxIndex) -> f32 {
        if !self.zoomed {
            return 1.0;
        }
        let own = self.boxes_of(node, index);
        own.first().map_or(1.0, |id| {
            self.styles[self.tree.b(*id).style as usize].extra().zoom
        })
    }

    /// The used value of `grid-template-columns`, or of `grid-template-rows`
    /// if `rows` is set, as `getComputedStyle` gives it: the size of every
    /// track in px, and the names of the lines. `None` if the element has no
    /// grid box; then it is the computed value ([`lean_style::grid_value`]).
    pub fn grid_template(&self, node: NodeId, rows: bool, index: &mut BoxIndex) -> Option<String> {
        let own = self.boxes_of(node, index);
        let mut id = *own.first()?;
        // In other writing modes the grid is a box inside of the element's.
        while self.tree.b(id).kind != Kind::Grid {
            id = self.tree.b(id).first;
            if id == NONE || !is_inner(&self.styles[self.tree.b(id).style as usize]) {
                return None;
            }
        }
        let st = &self.styles[self.tree.b(id).style as usize];
        // The tracks may be from before the style changed.
        if crate::subgrid::asks(st)[rows as usize] {
            let shared = self.tree.shared.get(&id);
            let text = shared.and_then(|s| crate::subgrid::template_text(s, st, rows));
            if text.is_some() {
                return text;
            }
        }
        let (tracks, _) = self.tree.grids.get(&id)?;
        // Scripts see lengths as they are without `zoom`.
        let zoom = st.extra().zoom;
        let text = match (&**tracks, rows) {
            (Tracks::Grid(t), true) => t.grid_template_rows(zoom),
            (Tracks::Grid(t), false) => t.grid_template_columns(zoom),
            (Tracks::Lanes(t), true) => t.grid_template_rows(zoom),
            (Tracks::Lanes(t), false) => t.grid_template_columns(zoom),
        };
        if crate::subgrid::reversed_tracks(st) != Some(rows as usize) {
            return Some(text);
        }
        // Names of one line stay together.
        let mut inside = false;
        let mut parts: Vec<&str> = text
            .split(|c| {
                inside = c == '[' || inside && c != ']';
                c == ' ' && !inside
            })
            .collect();
        parts.reverse();
        Some(parts.join(" "))
    }

    fn around(&self, boxes: impl Iterator<Item = u32>) -> Option<Rect> {
        boxes.map(|id| self.page_rect(id)).reduce(join)
    }

    /// The border box of an element in page coordinates; for an element split
    /// over several boxes or lines, the box around them. `None` if it has no
    /// box. Looks at every box.
    pub fn node_rect(&self, node: NodeId) -> Option<Rect> {
        self.node_rect_with(node, &mut BoxIndex::default())
    }

    /// The same for those who ask often.
    pub fn node_rect_with(&self, node: NodeId, index: &mut BoxIndex) -> Option<Rect> {
        self.around(self.boxes_of(node, index).into_iter())
    }

    /// Where the text of each node is, by the number of the node: the box around its pieces in
    /// all lines, in page coordinates as [`node_rect`](Self::node_rect) has them. One walk over
    /// all lines, without looking at a letter.
    pub fn text_boxes(&self) -> HashMap<u32, Rect> {
        let t = &self.tree;
        let mut all: HashMap<u32, Rect> = HashMap::new();
        let mut seen = HashSet::new();
        for (id, b) in t.boxes.iter().enumerate() {
            if b.kind != Kind::Text || b.node == 0 || b.extra & boxes::DEAD != 0 {
                continue;
            }
            let block = t.frame_of(id as u32);
            if block == NONE || !seen.insert(block) {
                continue;
            }
            let lines = t.boxes.get(block as usize).and_then(|b| {
                let ifc = t.ifcs.get(b.aux as usize)?;
                t.lines.get(ifc.line_start as usize..ifc.line_end as usize)
            });
            // Where the block is has to be asked only once for each node.
            let mut own: HashMap<u32, Rect> = HashMap::new();
            for l in lines.unwrap_or(&[]) {
                for f in t.frags_of(l).iter().filter(|f| f.kind == FragKind::Text) {
                    let Some(b) = t.boxes.get(f.id as usize).filter(|b| b.node != 0) else {
                        continue;
                    };
                    let r = Rect::new(f.x, l.y, f.w, l.h);
                    own.entry(b.node).and_modify(|o| *o = join(*o, r)).or_insert(r);
                }
            }
            for (node, r) in own {
                let r = self.on_page(block, r, false);
                all.entry(node).and_modify(|o| *o = join(*o, r)).or_insert(r);
            }
        }
        all
    }

    /// What [`node_rect`](Self::node_rect) gives, with the blocks inside of an
    /// inline element: they belong to it, as wide as what is around it. For
    /// scripts, which measure components that way.
    pub fn element_rect(
        &self,
        doc: &Document,
        styles: &StyleMap,
        fonts: &FontContext,
        node: NodeId,
        index: &mut BoxIndex,
    ) -> Option<Rect> {
        let own = self.around(self.boxes_of(node, index).into_iter());
        let is_inline = |n: NodeId| {
            styles
                .get(n)
                .is_some_and(|s| s.layout.display == Display::Inline)
        };
        if !is_inline(node) {
            return own;
        }
        let mut blocks = Vec::new();
        let mut open = vec![node];
        while let Some(n) = open.pop() {
            for child in doc.flat_children(n) {
                let Some(l) = styles.get(child).map(|s| &s.layout) else {
                    continue;
                };
                match l.display {
                    Display::None => {}
                    Display::Inline | Display::Contents => open.push(child),
                    d if d.is_inline_level() => {}
                    _ if l.float != Float::None
                        || matches!(l.position, Position::Absolute | Position::Fixed) => {}
                    _ => blocks.push(child),
                }
            }
        }
        if blocks.is_empty() {
            return own;
        }
        let view = View::of(Rect::new(0.0, 0.0, 0.0, 0.0));
        let painter = paint::painter(self, fonts, &view, None);
        let mut out = own;
        for id in blocks.into_iter().flat_map(|n| self.boxes_of(n, index)) {
            let b = self.tree.b(id);
            if b.parent == NONE {
                continue;
            }
            let (_, y) = self.tree.offset_to(id, b.parent);
            let e = painter.edges(b.parent);
            let width = (self.tree.b(b.parent).w - e.x()).max(0.0);
            let r = self.on_page(b.parent, Rect::new(e.left(), y, width, b.h), false);
            out = Some(out.map_or(r, |o| join(o, r)));
        }
        out
    }

    /// The size and the edges of the first box of an element. `None` if it has
    /// none.
    pub fn element_box(
        &self,
        fonts: &FontContext,
        node: NodeId,
        index: &mut BoxIndex,
    ) -> Option<ElementBox> {
        Some(self.facts_of(fonts, *self.boxes_of(node, index).first()?))
    }

    /// The box of the `::before` of an element, or of its `::after`; `None` if
    /// that is a part of a line, and for an element without a box. Looks at
    /// every box.
    pub fn generated_box(
        &self,
        fonts: &FontContext,
        node: NodeId,
        after: bool,
        index: &mut BoxIndex,
    ) -> Option<ElementBox> {
        self.boxes_of(node, index).first()?;
        let flag = if after {
            boxes::NO_END
        } else {
            boxes::NO_START
        };
        let part = match after {
            true => AnimatedPart::After,
            false => AnimatedPart::Before,
        };
        let id = (0..self.tree.boxes.len()).find(|i| {
            let b = &self.tree.boxes[*i];
            b.node == 0
                && b.flags & flag != 0
                && b.kind != Kind::Text
                && crate::apart::part_of(&self.tree, *i as u32) == Some((node, part))
        })?;
        Some(self.facts_of(fonts, id as u32))
    }

    fn facts_of(&self, fonts: &FontContext, id: u32) -> ElementBox {
        let view = View::of(Rect::new(0.0, 0.0, 0.0, 0.0));
        let e = paint::painter(self, fonts, &view, None).edges(id);
        let b = self.tree.b(id);
        let turn = Turn::around(&self.styles[b.style as usize]);
        let e = turn.page_edges(&e);
        ElementBox {
            size: match turn {
                Turn::None => Size::new(b.w, b.h),
                _ => Size::new(b.h, b.w),
            },
            border: e.border,
            padding: e.padding,
            is_inline: b.kind == Kind::Inline,
        }
    }

    /// How far `position: sticky` moves an element in a window that shows
    /// `viewport` of the page: its own, and that of everything around it, in
    /// boxes that scroll as well. Add it to what
    /// [`transformed`](Self::transformed) gives; no other place here has it.
    /// Costs next to nothing if nothing on the page is sticky.
    pub fn stuck(
        &self,
        fonts: &FontContext,
        node: NodeId,
        viewport: Rect,
        index: &mut BoxIndex,
    ) -> Point {
        let zero = Point::new(0.0, 0.0);
        if !self.tree.sticky {
            return zero;
        }
        let Some(id) = self.boxes_of(node, index).first().copied() else {
            return zero;
        };
        let view = View {
            viewport,
            clip: Rect::new(0.0, 0.0, 0.0, 0.0),
            fixed: true,
        };
        paint::painter(self, fonts, &view, None).stuck(id)
    }

    /// Where `rect`, which belongs to `node` and is in page coordinates, is seen
    /// with the transforms of the node and of everything around it: the box
    /// around the result.
    pub fn transformed(&self, node: NodeId, rect: Rect, index: &mut BoxIndex) -> Rect {
        let Some(&id) = self.boxes_of(node, index).first() else {
            return rect;
        };
        let b = self.tree.b(id);
        if self.styles[b.style as usize].is_spatial() && rect == self.page_rect(id) {
            if let Some(face) = self.face(id) {
                let outer = self.transform_from(b.parent).unwrap_or(Affine::IDENTITY);
                return face.seen(rect, outer);
            }
        }
        let Some(all) = self.transform_from(id) else {
            return rect;
        };
        let out = all.map_rect(&rect);
        let finite = [out.x, out.y, out.width, out.height]
            .iter()
            .all(|v| v.is_finite());
        if finite {
            out
        } else {
            rect
        }
    }

    /// What the transforms of a node and of everything around it do together to page
    /// coordinates. `None` if there are none.
    pub fn transform_of(&self, node: NodeId, index: &mut BoxIndex) -> Option<Affine> {
        self.transform_from(self.boxes_of(node, index).first().copied()?)
    }

    fn transform_from(&self, mut at: u32) -> Option<Affine> {
        let mut all = Affine::IDENTITY;
        let mut turned = false;
        while at != NONE {
            let b = self.tree.b(at);
            let st = &self.styles[b.style as usize];
            if st.is_transformed() && b.kind != Kind::Inline && !is_inner(st) {
                all = page_transform(st, self.page_rect(at)).concat(&all);
                turned = true;
            }
            at = b.parent;
        }
        turned.then_some(all)
    }
}

/// The box around two others.
fn join(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Rect::new(
        x,
        y,
        a.right().max(b.right()) - x,
        a.bottom().max(b.bottom()) - y,
    )
}
