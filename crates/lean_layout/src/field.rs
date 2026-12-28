//! How a form control is scrolled whose text is longer than it: one for a line sideways, a
//! text area up and down, and sideways too if its lines do not wrap.
//!
//! They are not among the scrollers of the tree: those are only found again when more than
//! the text of a control changes. The user can move text areas and lists with the wheel, see
//! [`area_box`](LayoutResult::area_box).

use lean_dom::NodeId;
use lean_style::{Direction, Overflow, WhiteSpace};

use crate::boxes::*;
use crate::build::turned_content;
use crate::places::BoxIndex;
use crate::turn::Turn;
use crate::{LayoutResult, Point, Rect, ScrollBox, Size};

/// Less is not worth a scroll.
const LEAST: f32 = 0.5;

/// How far the text of a control goes beyond what is seen of it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Room {
    /// To the left, as zero or less.
    pub left: f32,
    pub right: f32,
    pub down: f32,
}

impl LayoutResult {
    /// How far the text of a control can be scrolled. `None` for all other boxes, and if
    /// the text fits.
    pub(crate) fn field_room(&self, id: u32) -> Option<Room> {
        let t = &self.tree;
        let b = t.boxes.get(id as usize).filter(|b| b.kind == Kind::Control)?;
        let area = match t.controls.get(b.aux as usize)?.kind {
            ControlKind::Text | ControlKind::Date => false,
            ControlKind::TextArea | ControlKind::List => true,
            _ => return None,
        };
        // Other boxes with vertical lines do not matter, so `Tree::turns` says too much.
        let turned = |id: u32| t.boxes.get(id as usize).is_some_and(|b| turned_content(b, &self.styles));
        let around = Turn::around(self.styles.get(b.style as usize)?);
        if around != Turn::None || turned(id) || turned(b.first) || b.extra & DEAD != 0 {
            return None;
        }
        let block = t.boxes.get(b.first as usize).filter(|k| k.has(INLINE_KIDS))?;
        let style = self.styles.get(b.style as usize)?;
        let (mut from, mut to) = (0.0f32, block.w);
        // Where lines wrap, only spaces go beyond the end.
        if !area || matches!(style.text.white_space, WhiteSpace::Pre | WhiteSpace::Nowrap) {
            for l in t.lines_of(b.first) {
                for f in t.frags_of(l).iter().filter(|f| f.kind == FragKind::Text) {
                    (from, to) = (from.min(f.x), to.max(f.x + f.w));
                }
            }
        }
        let mut room = Room { left: from.max(-1e7), right: (to - block.w).min(1e7), down: 0.0 };
        // What sticks out where the control begins is nowhere to scroll to, as in a box.
        if style.text.direction == Direction::Rtl {
            room.right = 0.0;
        } else {
            room.left = 0.0;
        }
        if area {
            let mut end = block.h;
            // The caret can be on a line that the text only begins.
            let text = t.boxes.get(block.first as usize).filter(|k| k.kind == Kind::Text);
            let range = text.and_then(|_| self.text_range(block.first));
            if range.and_then(|(from, to)| t.text.get(from..to)).is_some_and(|s| s.ends_with('\n')) {
                end += t.lines_of(b.first).last().map_or(0.0, |l| l.h);
            }
            let below = style.layout.padding_bottom.resolve(b.w) + style.visual.border_bottom_width;
            room.down = (block.y + end + below - b.h).clamp(0.0, 1e7);
        }
        (room.left < -LEAST || room.right > LEAST || room.down > LEAST).then_some(room)
    }

    /// The box of a control whose text does not fit.
    pub(crate) fn long_field(&self, node: NodeId) -> Option<u32> {
        let index = node.index() as u32;
        let own = |b: &BoxRec| b.node == index && b.kind == Kind::Control && b.extra & DEAD == 0;
        let id = self.tree.boxes.iter().position(own)? as u32;
        self.field_room(id).map(|_| id)
    }

    /// How far the text of a control is scrolled, and how much wider and higher than the
    /// control it is. `None` if it fits, and for all other elements.
    pub fn field_scroll(&self, node: NodeId, index: &mut BoxIndex) -> Option<(Point, Size)> {
        let id = *self.boxes_of(node, index).first()?;
        let room = self.field_room(id)?;
        Some((self.scroll_of(id), Size::new(room.right - room.left, room.down)))
    }

    pub(crate) fn selected_line(&self, id: u32) -> Option<&Line> {
        let b = self.tree.b(id);
        if b.kind != Kind::Control || b.first == NONE {
            return None;
        }
        let c = self.tree.controls.get(b.aux as usize)?;
        if c.kind != ControlKind::List || c.value < 1.0 {
            return None;
        }
        self.tree.lines_of(b.first).get(c.value as usize - 1)
    }

    /// The option row relative to the list box, including its current scroll.
    pub fn list_row(&self, node: NodeId, row: usize, index: &mut BoxIndex) -> Option<Rect> {
        let id = *self.boxes_of(node, index).first()?;
        let b = self.tree.b(id);
        if b.kind != Kind::Control
            || b.first == NONE
            || self.tree.controls.get(b.aux as usize)?.kind != ControlKind::List
        {
            return None;
        }
        let block = self.tree.b(b.first);
        let line = self.tree.lines_of(b.first).get(row)?;
        Some(Rect::new(
            block.x,
            block.y + line.y - self.scroll_of(id).y,
            block.w,
            line.h,
        ))
    }

    /// A list or text area whose text does not fit, as something that the user can scroll.
    pub fn area_box(&self, node: NodeId, index: &mut BoxIndex) -> Option<ScrollBox> {
        self.area_of(*self.boxes_of(node, index).first()?)
    }

    pub(crate) fn area_of(&self, id: u32) -> Option<ScrollBox> {
        let t = &self.tree;
        let b = t.boxes.get(id as usize).filter(|b| b.kind == Kind::Control)?;
        if !matches!(t.controls.get(b.aux as usize)?.kind, ControlKind::TextArea | ControlKind::List) {
            return None;
        }
        let room = self.field_room(id)?;
        let node = NodeId::from_index(b.node as usize).filter(|_| b.node != 0)?;
        let style = self.styles.get(b.style as usize)?;
        let v = &style.visual;
        let (w, h) = (b.w - v.border_left_width - v.border_right_width, b.h - v.border_top_width - v.border_bottom_width);
        let port = Rect::new(v.border_left_width, v.border_top_width, w.max(0.0), h.max(0.0));
        let user = |o: Overflow| !matches!(o, Overflow::Hidden | Overflow::Clip);
        Some(ScrollBox {
            node,
            rect: self.on_page(id, port, false),
            content: Size::new(port.width + room.right - room.left, port.height + room.down),
            offset: self.scroll_of(id),
            start: Point::new(room.left, 0.0),
            scroll_x: user(style.layout.overflow_x) && room.right - room.left > LEAST,
            scroll_y: user(style.layout.overflow_y) && room.down > LEAST,
        })
    }

    /// Where the text of a control for one line shows, if that is less than the padding
    /// box: `x` and `y` is the corner of the control.
    pub(crate) fn field_cut(&self, id: u32, x: f32, y: f32) -> Option<Rect> {
        self.field_room(id)?;
        let b = self.tree.b(id);
        if !matches!(
            self.tree.controls.get(b.aux as usize)?.kind,
            ControlKind::Text | ControlKind::Date
        ) {
            return None;
        }
        let k = self.tree.b(b.first);
        Some(Rect::new(x + k.x, y, k.w, b.h))
    }

    /// The offset `want` as far as the text goes.
    pub(crate) fn field_offset(&self, id: u32, want: Point) -> Point {
        let room = self.field_room(id).unwrap_or_default();
        Point::new(want.x.min(room.right).max(room.left), want.y.min(room.down).max(0.0))
    }
}
