//! The containing block that an inline box makes for absolutely positioned
//! ones: from where its first piece begins to where its last one ends (CSS
//! Position 3 section 2.1), be these in several lines or around blocks.

use lean_paint::Rect;
use lean_style::Direction;

use crate::boxes::*;
use crate::engine::Engine;

/// How much is looked at to find a piece. Beyond that, the box around all
/// pieces has to do.
const MAX_LOOK: usize = 4096;

/// One end of an inline box.
#[derive(Clone, Copy)]
struct End {
    area: Rect,
    /// Whether the edges on the left and on the right are here.
    edges: (bool, bool),
}

impl Engine<'_> {
    /// The padding box of an inline box, relative to its frame.
    pub fn inline_area(&self, id: u32) -> Rect {
        let rtl = self.st(id).text.direction == Direction::Rtl;
        let (first, last) = match self.t.b(id).has(NO_START | NO_END) {
            true => (self.outer_end(id, false), self.outer_end(id, true)),
            false => (self.end_of(id, false), self.end_of(id, true)),
        };
        let e = self.edges(id, 0.0).border;
        let (left, right) = if rtl { (last, first) } else { (first, last) };
        let x = left.area.x + if left.edges.0 { e[3] } else { 0.0 };
        let end = right.area.right() - if right.edges.1 { e[1] } else { 0.0 };
        let y = first.area.y + e[0];
        let bottom = last.area.bottom() - e[2];
        Rect::new(x, y, (end - x).max(0.0), (bottom - y).max(0.0))
    }

    /// The first or last piece of a box on the lines of its frame.
    fn end_of(&self, id: u32, last: bool) -> End {
        let t = &*self.t;
        let b = t.b(id);
        let whole = End {
            area: Rect::new(b.x, b.y, b.w, b.h),
            edges: (true, true),
        };
        let frame = t.frame_of(id);
        if frame == NONE {
            return whole;
        }
        let is = |f: &&Frag| f.id == id && f.kind == FragKind::Box;
        let frags = t.lines_of(frame).iter().map(|l| t.frags_of(l));
        let found = match last {
            false => frags.flatten().take(MAX_LOOK).find(is),
            true => frags.rev().flat_map(|f| f.iter().rev()).take(MAX_LOOK).find(is),
        };
        found.map_or(whole, |f| End {
            area: Rect::new(f.x, f.y, f.w, f.h),
            edges: (f.b & u32::from(NO_START) == 0, f.b & u32::from(NO_END) == 0),
        })
    }

    /// The same for a box with blocks in it, which stand between its pieces.
    fn outer_end(&self, id: u32, last: bool) -> End {
        let t = &*self.t;
        let own = self.end_of(id, last);
        let home = t.frame_of(id);
        let open = |id: u32| t.b(id).has(if last { NO_END } else { NO_START });
        if home == NONE || t.b(home).node != 0 || t.b(home).parent == NONE || !open(id) {
            return own;
        }
        let mut row = Vec::new();
        let mut at = t.b(t.b(home).parent).first;
        while at != NONE && row.len() < MAX_LOOK {
            if t.b(at).in_flow() {
                row.push(at);
            }
            at = t.b(at).next;
        }
        let Some(place) = row.iter().position(|k| *k == home) else {
            return own;
        };
        let next: Box<dyn Iterator<Item = &u32>> = match last {
            true => Box::new(row[place + 1..].iter()),
            false => Box::new(row[..place].iter().rev()),
        };
        let (from, node) = (t.b(home), t.b(id).node);
        let mut end = own;
        for &k in next {
            let b = t.b(k);
            let (dx, dy) = (b.x - from.x, b.y - from.y);
            if b.node != 0 {
                if !b.has(NO_START) {
                    break;
                }
                // As wide as the lines would be.
                end = End {
                    area: Rect::new(0.0, dy, from.w, b.h),
                    edges: (false, false),
                };
                continue;
            }
            let Some(piece) = self.piece_in(k, node) else {
                break;
            };
            let a = self.end_of(piece, last);
            end = End {
                area: Rect::new(a.area.x + dx, a.area.y + dy, a.area.width, a.area.height),
                edges: a.edges,
            };
            if !open(piece) {
                break;
            }
        }
        end
    }

    /// The piece of the inline box of a node in an anonymous block.
    fn piece_in(&self, block: u32, node: u32) -> Option<u32> {
        let t = &*self.t;
        let mut open = vec![t.b(block).first];
        let mut looked = 0;
        while let Some(at) = open.last_mut() {
            if *at == NONE || looked > MAX_LOOK {
                open.pop();
                continue;
            }
            looked += 1;
            let b = t.b(*at);
            if b.kind != Kind::Inline {
                *at = b.next;
                continue;
            }
            if b.node == node {
                return Some(*at);
            }
            let first = b.first;
            *at = b.next;
            open.push(first);
        }
        None
    }
}
