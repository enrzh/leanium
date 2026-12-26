//! How a form control for one line is scrolled, whose text is longer than it.
//!
//! It is not among the scrollers of the tree: they are only found again when more than
//! the text of a control changes. The user cannot turn it with the wheel either.

use lean_dom::NodeId;

use crate::boxes::*;
use crate::places::BoxIndex;
use crate::{LayoutResult, Point, Rect};

/// Less is not worth a scroll.
const LEAST: f32 = 0.5;

impl LayoutResult {
    /// How far the text of such a control can be scrolled to the left, as zero or less, and
    /// to the right. `None` for all other boxes, and if the text fits.
    pub(crate) fn field_room(&self, id: u32) -> Option<(f32, f32)> {
        let t = &self.tree;
        let b = t.boxes.get(id as usize).filter(|b| b.kind == Kind::Control)?;
        let line = t.controls.get(b.aux as usize)?.kind == ControlKind::Text;
        if !line || t.turns || b.extra & DEAD != 0 {
            return None;
        }
        let block = t.boxes.get(b.first as usize).filter(|k| k.has(INLINE_KIDS))?;
        let (mut from, mut to) = (0.0f32, block.w);
        for l in t.lines_of(b.first) {
            for f in t.frags_of(l).iter().filter(|f| f.kind == FragKind::Text) {
                (from, to) = (from.min(f.x), to.max(f.x + f.w));
            }
        }
        let (from, to) = (from.max(-1e7), (to - block.w).min(1e7));
        (from < -LEAST || to > LEAST).then_some((from, to))
    }

    /// The box of a control for one line whose text does not fit.
    pub(crate) fn long_field(&self, node: NodeId) -> Option<u32> {
        let index = node.index() as u32;
        let own = |b: &BoxRec| b.node == index && b.kind == Kind::Control && b.extra & DEAD == 0;
        let id = self.tree.boxes.iter().position(own)? as u32;
        self.field_room(id).map(|_| id)
    }

    /// How far the text of a control for one line is scrolled, and how much wider than the
    /// control it is. `None` if it fits, and for all other elements.
    pub fn field_scroll(&self, node: NodeId, index: &mut BoxIndex) -> Option<(f32, f32)> {
        let id = *self.boxes_of(node, index).first()?;
        let (from, to) = self.field_room(id)?;
        Some((self.scroll_of(id).x, to - from))
    }

    /// Where the text of such a control shows, if that is less than the padding box: `x` and
    /// `y` is the corner of the control.
    pub(crate) fn field_cut(&self, id: u32, x: f32, y: f32) -> Option<Rect> {
        self.field_room(id)?;
        let b = self.tree.b(id);
        let k = self.tree.b(b.first);
        Some(Rect::new(x + k.x, y, k.w, b.h))
    }

    /// The offset `want` as far as the text goes.
    pub(crate) fn field_offset(&self, id: u32, want: Point) -> Point {
        let (from, to) = self.field_room(id).unwrap_or_default();
        Point::new(want.x.min(to).max(from), 0.0)
    }
}
