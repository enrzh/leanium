//! Absolutely positioned boxes (CSS 2.2 sections 10.3.7 and 10.6.4).

use lean_style::{Align, Direction, FlexDirection, LengthOrAuto, Position, Size as Dim};

use lean_paint::{Affine, Rect};

use crate::boxes::*;
use crate::engine::{Cb, Engine};
use crate::finish::page_transform;
use crate::turn::{around_middle, is_inner};

/// A containing block: its corner relative to the border box of the frame of
/// the positioned box, and its size.
pub struct Area {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Engine<'_> {
    /// Places all absolutely positioned boxes. Ancestors come first, so the
    /// containing blocks and static positions are known by then. The first
    /// `from` boxes are left out. Returns how many are placed then, which are
    /// all unless this was interrupted.
    pub fn layout_absolute(&mut self, from: usize) -> usize {
        for i in from..self.t.abs.len() {
            let id = self.t.abs[i].id;
            let b = *self.t.b(id);
            self.t.abs[i] = Abs { id, x: b.x, y: b.y };
            let parent = b.parent;
            if parent == NONE {
                continue;
            }
            let area = self.containing_area(id);
            self.place_absolute(id, &area);
            if self.stopped {
                // Back to where it was before.
                let k = self.t.m(id);
                (k.x, k.y) = (b.x, b.y);
                return i;
            }
        }
        self.t.abs.len()
    }

    pub fn containing_area(&self, id: u32) -> Area {
        let fixed = self.st(id).layout.position == Position::Fixed;
        let frame = self.t.frame_of(id);
        let mut c = self.t.b(id).parent;
        while c != NONE {
            let st = self.st(c);
            let holds = st.holds_fixed() && self.t.b(c).kind != Kind::Inline && !is_inner(st)
                || !fixed && st.layout.position != Position::Static;
            if holds {
                break;
            }
            c = self.t.b(c).parent;
        }
        if self.t.turns {
            return self.turned_area(frame, c);
        }
        if c == NONE {
            let (x, y) = self.t.offset_to(frame, NONE);
            return Area {
                x: -x,
                y: -y,
                w: self.viewport.width,
                h: self.viewport.height,
            };
        }
        let b = self.t.b(c);
        if b.kind == Kind::Inline {
            let (x, y) = self.t.offset_to(frame, self.t.frame_of(c));
            return Area {
                x: b.x - x,
                y: b.y - y,
                w: b.w,
                h: b.h,
            };
        }
        let (x, y) = self.t.offset_to(frame, c);
        let e = self.edges(c, 0.0).border;
        Area {
            x: e[3] - x,
            y: e[0] - y,
            w: (b.w - e[1] - e[3]).max(0.0),
            h: (b.h - e[0] - e[2]).max(0.0),
        }
    }

    /// The containing block `c` as it is among the lines in `frame`.
    fn turned_area(&self, frame: u32, c: u32) -> Area {
        let (outer, mut r) = match c {
            NONE => {
                let v = self.viewport;
                (NONE, Rect::new(0.0, 0.0, v.width, v.height))
            }
            _ if self.t.b(c).kind == Kind::Inline => {
                let b = self.t.b(c);
                (self.t.frame_of(c), Rect::new(b.x, b.y, b.w, b.h))
            }
            _ => {
                let (b, e) = (self.t.b(c), self.edges(c, 0.0).border);
                let (w, h) = (b.w - e[1] - e[3], b.h - e[0] - e[2]);
                (c, Rect::new(e[3], e[0], w.max(0.0), h.max(0.0)))
            }
        };
        let mut path = Vec::new();
        let mut at = frame;
        while at != outer && at != NONE {
            path.push(at);
            at = self.t.frame_of(at);
        }
        for id in path.into_iter().rev() {
            let (b, st) = (self.t.b(id), self.st(id));
            (r.x, r.y) = (r.x - b.x, r.y - b.y);
            if is_inner(st) {
                let m = page_transform(st, Rect::new(0.0, 0.0, b.w, b.h));
                // These only swap and mirror, so the way back is as simple.
                let m = Affine::new(m.a, m.c, m.b, m.d, 0.0, 0.0);
                r = around_middle(m, Rect::new(0.0, 0.0, b.w, b.h)).map_rect(&r);
            }
        }
        Area {
            x: r.x,
            y: r.y,
            w: r.width,
            h: r.height,
        }
    }

    fn place_absolute(&mut self, id: u32, area: &Area) {
        let st = self.st(id);
        let b = *self.t.b(id);
        let i = st.inset();
        let (l, r) = (i.left.resolve(area.w), i.right.resolve(area.w));
        let (t, bottom) = (i.top.resolve(area.h), i.bottom.resolve(area.h));
        let m = self.margins(id, area.w);
        let e = self.edges(id, area.w);
        // Boxes in the top layer were in no flow.
        let overlay = st.layout.overlay && b.parent == 0;
        let (static_x, static_y) = match overlay {
            true => (0.0, 0.0),
            false => (b.x - area.x, b.y - area.y),
        };
        let cb = Cb {
            w: area.w,
            h: Some(area.h),
        };
        let own_size =
            matches!(b.kind, Kind::Replaced | Kind::Control | Kind::Table) || b.has(BUTTON);

        let auto_h = st.layout.height == Dim::Auto;
        let mut fixed = match (t, bottom) {
            (Some(t), Some(q)) if auto_h && !own_size => {
                let h = (area.h - t - q - m[0] - m[2]).max(0.0);
                let (_, min, max) = self.heights(id, Some(area.h), &e);
                Some(h.min(max).max(min))
            }
            _ => None,
        };
        // With an `aspect-ratio`, a width decides about the height, even one
        // that comes from the insets. Otherwise the height decides.
        let mut known = None;
        if st.rare.aspect_ratio.ratio.is_some() {
            if st.layout.width != Dim::Auto || auto_h && l.is_some() && r.is_some() {
                fixed = None;
            } else {
                known = fixed.or(self.heights(id, Some(area.h), &e).0);
            }
        }
        let by_ratio = known.and_then(|h| self.ratio_width(id, h, area.w, area.w, &e));

        let w = match (l, r) {
            _ if by_ratio.is_some() => by_ratio.unwrap_or(0.0),
            (Some(l), Some(r)) if st.layout.width == Dim::Auto && !own_size => {
                let w = area.w - l - r - m[1] - m[3];
                self.clamp_width(id, w.max(0.0), Some(area.w), w, &e)
            }
            _ => {
                let used = match (l, r) {
                    (None, None) => static_x,
                    (l, r) => l.unwrap_or(0.0) + r.unwrap_or(0.0),
                };
                let avail = (area.w - used - m[1] - m[3]).max(0.0);
                if b.kind == Kind::Replaced {
                    self.replaced_size(id, Some(area.w), Some(area.h), avail).0
                } else {
                    let turned = match self.crosses(id) {
                        true => self.turned_width(id, Some(area.h), fixed, &e),
                        false => None,
                    };
                    match turned {
                        Some(w) => self.clamp_width(id, w, Some(area.w), avail, &e),
                        None => self.fit_width(id, area.w, avail, &e),
                    }
                }
            }
        };
        let auto = |v: &LengthOrAuto| *v == LengthOrAuto::Auto;
        let h = self.layout_root(id, w, fixed, cb, true).h;

        let (jx, jy) = match overlay {
            true => (None, None),
            false => self.static_alignment(id),
        };
        let g = st.margin();
        let x = match (l, r) {
            (Some(l), Some(r)) => {
                let slack = area.w - l - r - w - m[1] - m[3];
                l + m[3]
                    + match (auto(g.left), auto(g.right)) {
                        (true, true) => (slack / 2.0).max(0.0),
                        (true, false) => slack,
                        _ => 0.0,
                    }
            }
            (Some(l), None) => l + m[3],
            (None, Some(r)) => area.w - r - m[1] - w,
            (None, None) => static_x + m[3] + jx.map_or(0.0, |(k, s)| k * (s - w - m[1] - m[3])),
        };
        let y = match (t, bottom) {
            (Some(t), Some(q)) => {
                let slack = area.h - t - q - h - m[0] - m[2];
                t + m[0]
                    + match (auto(g.top), auto(g.bottom)) {
                        (true, true) => slack / 2.0,
                        (true, false) => slack,
                        _ => 0.0,
                    }
            }
            (Some(t), None) => t + m[0],
            (None, Some(q)) => area.h - q - m[2] - h,
            (None, None) => static_y + m[0] + jy.map_or(0.0, |(k, s)| k * (s - h - m[0] - m[2])),
        };
        let k = self.t.m(id);
        (k.x, k.y) = (area.x + x, area.y + y);
    }

    /// In a flex or grid container the static position follows the alignment
    /// properties: a factor for the free space, and the container's size.
    #[allow(clippy::type_complexity)]
    fn static_alignment(&self, id: u32) -> (Option<(f32, f32)>, Option<(f32, f32)>) {
        let p = self.t.frame_of(id);
        let b = self.t.b(p);
        if !matches!(b.kind, Kind::Flex | Kind::Grid) {
            // It ends there where lines begin on the right.
            let rtl = self.st(p).text.direction == Direction::Rtl;
            return (rtl.then_some((1.0, 0.0)), None);
        }
        let e = self.edges(p, 0.0);
        let (w, h) = (b.w - e.x(), b.h - e.y());
        let factor = |a: Align| match a {
            Align::Center | Align::SpaceAround | Align::SpaceEvenly => 0.5,
            Align::End | Align::FlexEnd | Align::SelfEnd | Align::Right => 1.0,
            _ => 0.0,
        };
        let (c, own) = (&self.st(p).rare, &self.st(id).rare);
        let or = |a: Align, b: Align| if a == Align::Auto { b } else { a };
        let cross = factor(or(own.align_self, c.align_items));
        if b.kind == Kind::Grid {
            let main = factor(or(own.justify_self, c.justify_items));
            return (Some((main, w)), Some((cross, h)));
        }
        let main = factor(c.justify_content);
        match c.flex_direction {
            FlexDirection::Row => (Some((main, w)), Some((cross, h))),
            FlexDirection::RowReverse => (Some((1.0 - main, w)), Some((cross, h))),
            FlexDirection::Column => (Some((cross, w)), Some((main, h))),
            FlexDirection::ColumnReverse => (Some((cross, w)), Some((1.0 - main, h))),
        }
    }
}
