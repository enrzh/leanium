//! Elements that a window moves by itself.
//!
//! As long as an animation changes nothing but `transform` and `opacity`, the
//! window can show the element from a picture of its own: the page is neither
//! laid out nor painted. The session says which ones that may be, the window
//! which ones it has, and from then on it gets their places instead of a page
//! that has changed.

use std::collections::HashSet;

use lean_dom::{atoms as a, Document, NodeId};
use lean_layout::{Apart, LayoutResult};
use lean_paint::{Affine, Rect};
use lean_style::{AnimatedPart, ComputedStyle, Composited, Content, ContentItem, Position, StyleMap};

use super::moves::Spot;
use super::play::room_around;
use super::view::View;
use super::PageSession;
use crate::shadow::around;

/// An element, or a part of it.
pub type Piece = (NodeId, AnimatedPart);

/// Where such an element is in a new frame, see [`lean_layout::Moving`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Moved {
    /// The element.
    pub piece: Piece,
    /// Its transform, in page coordinates.
    pub matrix: Affine,
    /// Its opacity.
    pub opacity: f32,
}

/// More are not offered at a time.
const MOST: usize = 256;
/// With more inside of it, an element stays on the page.
const MOST_INSIDE: usize = 2000;

#[derive(Default)]
pub(super) struct Layers {
    /// Those that were only moved when they last changed.
    light: HashSet<Piece>,
    /// Those that the window has.
    apart: HashSet<Piece>,
    /// What it has to hear.
    moved: Vec<Moved>,
}

impl Layers {
    /// These have changed in another way.
    pub fn leave(&mut self, node: NodeId) {
        if !self.light.is_empty() {
            self.light.retain(|p| p.0 != node);
        }
    }

    /// Moves an element in the layout. `false` if it has to be painted.
    pub fn follow(&mut self, c: &Composited, layout: Option<&mut LayoutResult>, styles: &StyleMap) -> bool {
        let piece = (c.node, c.part);
        if self.light.len() < 4 * MOST {
            self.light.insert(piece);
        }
        if !self.apart.contains(&piece) {
            return false;
        }
        let place = layout.zip(style_of(styles, piece)).and_then(|(l, s)| l.move_layer(piece.0, piece.1, s));
        let Some((matrix, opacity)) = place else { return false };
        // Only the last place counts.
        self.moved.retain(|m| m.piece != piece);
        self.moved.push(Moved { piece, matrix, opacity });
        true
    }
}

pub(super) fn style_of(styles: &StyleMap, (node, part): Piece) -> Option<&std::rc::Rc<ComputedStyle>> {
    match part {
        AnimatedPart::Element => styles.get(node),
        AnimatedPart::Before => styles.before(node),
        AnimatedPart::After => styles.after(node),
        AnimatedPart::Backdrop => styles.backdrop(node),
        _ => None,
    }
}

impl View {
    /// All that an element may touch while it is animated.
    fn reach_of(&self, doc: &Document, styles: &StyleMap, piece: Piece, spot: Spot) -> Option<Rect> {
        let (node, part) = piece;
        if part != AnimatedPart::Element {
            return self.reach_of_part(styles, piece, spot);
        }
        let rect = Some(spot.rect).filter(|_| spot.node == node)?;
        let own = (rect.width, rect.height);
        let to = styles.reach(node, part, own)?;
        // What is inside may stick out, and shadows do.
        let layout = self.layout.as_ref()?;
        let index = &mut *self.index.borrow_mut();
        let (mut out, mut room) = (0.0_f32, 0.0_f32);
        let base = layout.node_rect_with(node, index)?;
        let mut open = vec![node];
        let mut count = 0;
        while let Some(n) = open.pop() {
            count += 1;
            // What a frame shows changes without the page.
            if count > MOST_INSIDE || matches!(doc.tag(n), Some(a::IFRAME | a::EMBED | a::OBJECT)) {
                return None;
            }
            if let Some(s) = styles.get(n) {
                for s in [Some(s), styles.before(n), styles.after(n)].into_iter().flatten() {
                    room = room.max(room_around(s));
                }
                // Not known how far those reach.
                if n != node && (s.is_transformed() || styles.before(n).is_some() || styles.after(n).is_some()) {
                    room = room.max(own.0.max(own.1));
                }
            }
            if let Some(r) = layout.node_rect_with(n, index) {
                let far = [base.x - r.x, base.y - r.y, r.right() - base.right(), r.bottom() - base.bottom()];
                out = far.into_iter().fold(out, f32::max);
            }
            open.extend(doc.flat_children(n));
        }
        // That turns and grows with it.
        let (w, h) = (to.right - to.left, to.bottom - to.top);
        let grown = (w.hypot(h) / own.0.hypot(own.1).max(1.0)).max(1.0);
        let room = (out + room) * grown * std::f32::consts::SQRT_2;
        // Letters stick out of their lines a little.
        let room = room + 4.0 * grown;
        let all = Rect::new(rect.x + to.left - room, rect.y + to.top - room, w + 2.0 * room, h + 2.0 * room);
        [all.x, all.y, all.width, all.height].iter().all(|v| v.is_finite()).then_some(all)
    }

    /// Where the box of a `::before` or `::after` is, as [`Spot`] has it.
    pub(super) fn part_spot(&self, styles: &StyleMap, (node, part): Piece, spot: Spot) -> Option<Rect> {
        if spot.node != node || !matches!(part, AnimatedPart::Before | AnimatedPart::After) {
            return None;
        }
        let own = styles.get(node)?;
        let layout = self.layout.as_ref()?;
        let base = layout.node_rect_with(node, &mut self.index.borrow_mut())?;
        let (mut dx, mut dy) = (spot.rect.x - base.x, spot.rect.y - base.y);
        match style_of(styles, (node, part))?.layout.position {
            Position::Fixed => return None,
            // It belongs to something further out, and may not scroll with the element.
            Position::Absolute if own.layout.position == Position::Static && !own.holds_fixed() => {
                if (dx, dy) != (0.0, 0.0) {
                    return None;
                }
            }
            _ => {
                if let Some(p) = self.scrolls.get(&node) {
                    (dx, dy) = (dx - p.x, dy - p.y);
                }
            }
        }
        let r = layout.part_rect(node, part)?;
        Some(Rect::new(r.x + dx, r.y + dy, r.width, r.height))
    }

    /// The same for one of those.
    pub(super) fn reach_of_part(&self, styles: &StyleMap, piece: Piece, spot: Spot) -> Option<Rect> {
        let rect = self.part_spot(styles, piece, spot)?;
        let own = (rect.width, rect.height);
        let to = styles.reach(piece.0, piece.1, own)?;
        let style = style_of(styles, piece)?;
        // Words may be longer than the box. How long others are is not known.
        let mut letters = 0;
        if let Content::Items(items) = &style.rare.content {
            for i in items.iter() {
                match i {
                    ContentItem::String(s) => letters += s.chars().count(),
                    _ => return None,
                }
            }
        }
        let out = room_around(style) + letters as f32 * 2.0 * style.text.font_size;
        let (w, h) = (to.right - to.left, to.bottom - to.top);
        let grown = (w.hypot(h) / own.0.hypot(own.1).max(1.0)).max(1.0);
        let room = out * grown * std::f32::consts::SQRT_2 + 4.0 * grown;
        let all = Rect::new(rect.x + to.left - room, rect.y + to.top - room, w + 2.0 * room, h + 2.0 * room);
        [all.x, all.y, all.width, all.height].iter().all(|v| v.is_finite()).then_some(all)
    }

    fn may_be_apart(&mut self, doc: &Document) -> Vec<Apart> {
        let mut light = std::mem::take(&mut self.moves.layers.light);
        let mut out = Vec::new();
        if let Some(styles) = self.styles.as_ref() {
            // The style says whether something of that kind still goes on.
            light.retain(|p| doc.is_connected(p.0) && style_of(styles, *p).is_some_and(|s| s.rare.moving != 0));
            for piece in light.iter().take(MOST) {
                // The page would have to be moved within what is around it, or
                // with what sticks.
                let carries = |s: &std::rc::Rc<ComputedStyle>| s.is_transformed() || s.layout.position == Position::Sticky;
                let own = (piece.1 != AnimatedPart::Element).then_some(piece.0);
                if own.into_iter().chain(around(doc, piece.0)).filter_map(|n| styles.get(n)).any(carries) {
                    continue;
                }
                let Some(spot) = self.spot_of(doc, styles, piece.0) else { continue };
                if let Some(reach) = self.reach_of(doc, styles, *piece, spot) {
                    out.push(Apart { node: piece.0, part: piece.1, sticky: false, reach });
                }
            }
        }
        self.moves.layers.light = light;
        out
    }
}

impl PageSession<'_> {
    /// Elements that need nothing but to be moved and faded for now, with all
    /// that they may touch, for [`LayoutResult::split`]. The layout has to be
    /// up to date.
    pub fn may_be_apart(&self) -> Vec<Apart> {
        if self.view.borrow().transition.is_some()
            || self.view.borrow().moves.layers.light.is_empty()
        {
            return Vec::new();
        }
        self.engine.doc(|doc| self.view.borrow_mut().may_be_apart(doc))
    }

    /// The window has pictures of these: from now on it hears where they are,
    /// see [`take_moved`](Self::take_moved), and the page is not painted again
    /// when they move.
    pub fn set_apart(&self, pieces: impl IntoIterator<Item = Piece>) {
        let layers = &mut self.view.borrow_mut().moves.layers;
        layers.apart = pieces.into_iter().collect();
        layers.moved.clear();
    }

    /// Where elements of the window are now, once for each that has moved.
    pub fn take_moved(&self) -> Vec<Moved> {
        std::mem::take(&mut self.view.borrow_mut().moves.layers.moved)
    }
}
