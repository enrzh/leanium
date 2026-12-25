//! Absolutely positioned boxes (CSS 2.2 sections 10.3.7 and 10.6.4).

use std::rc::Rc;

use lean_style::{
    Align, AreaSpan, ComputedStyle, Direction, FlexDirection, FlexWrap, GridLine, LengthOrAuto,
    Position,
};

use lean_paint::{Affine, Rect};

use crate::boxes::*;
use crate::engine::{finite, rare, Cb, Engine};
use crate::finish::page_transform;
use crate::sized::is_auto;
use crate::turn::{around_middle, is_inner};

/// A containing block: its corner relative to the border box of the frame of
/// the positioned box, and its size.
#[derive(Clone)]
pub struct Area {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    /// Its lines begin on the right.
    rtl: bool,
    /// The grid container it belongs to, or [`NONE`].
    grid: u32,
    /// The box is a child of that grid.
    child: bool,
    /// Where the grid container is, relative to the frame.
    origin: (f32, f32),
    /// Where the containing block begins and ends, relative to this, if this
    /// is only the part of it for a `position-area`: left, right, top, bottom.
    whole: Option<[f32; 4]>,
}

impl Area {
    pub fn room(&self) -> Rect {
        Rect::new(self.x, self.y, self.w, self.h)
    }

    /// Whether `start` is on the right in it.
    pub fn is_rtl(&self) -> bool {
        self.rtl
    }

    /// Leaves the parts of both axes that `spans` stands for, with an anchor at
    /// `r`. If that is not in there, there is more of it.
    pub fn narrow(&mut self, r: &Rect, spans: [AreaSpan; 2]) {
        let cut = |at: f32, size: f32, from: f32, all: f32, span: AreaSpan| {
            let (low, high) = (at - from, at - from + size);
            let edges = [low.min(0.0), low, high, high.max(all)];
            let (a, z) = match span {
                AreaSpan::Start => (0, 1),
                AreaSpan::Center => (1, 2),
                AreaSpan::End => (2, 3),
                AreaSpan::ToStart => (0, 2),
                AreaSpan::ToEnd => (1, 3),
                AreaSpan::All => (0, 3),
            };
            (edges[a], edges[z])
        };
        let (left, right) = cut(r.x, r.width, self.x, self.w, spans[0]);
        let (top, bottom) = cut(r.y, r.height, self.y, self.h, spans[1]);
        self.whole = Some([-left, self.w - left, -top, self.h - top]);
        (self.x, self.y) = (self.x + left, self.y + top);
        (self.w, self.h) = ((right - left).max(0.0), (bottom - top).max(0.0));
        (self.grid, self.child) = (NONE, false);
    }
}

/// See [`share`].
#[derive(Clone, Copy)]
struct Share {
    part: f32,
    /// The same if the box is larger than the room.
    spill: f32,
}

impl Share {
    /// What is in front of a box if this much is free around it.
    fn of(self, free: f32) -> f32 {
        free * if free < 0.0 { self.spill } else { self.part }
    }
}

/// How far to the right or down a box goes in the free room: 0 is the start
/// of it, 1 the end. The other arguments are the same for `start`,
/// `flex-start` and `self-start`; `left` and `right` have a meaning only along
/// horizontal axes.
fn share(a: Align, start: f32, flex: f32, own: f32, across: bool) -> Share {
    let (a, safe) = a.safety();
    let part = match a {
        Align::Center | Align::SpaceAround | Align::SpaceEvenly => 0.5,
        Align::Start | Align::Baseline => start,
        Align::End | Align::LastBaseline => 1.0 - start,
        Align::FlexEnd => 1.0 - flex,
        Align::SelfStart => own,
        Align::SelfEnd => 1.0 - own,
        Align::Left if across => 0.0,
        Align::Right if across => 1.0,
        Align::Left | Align::Right => start,
        _ => flex,
    };
    let spill = if safe { start } else { part };
    Share { part, spill }
}

/// Where a box goes along one axis without insets.
#[derive(Clone, Copy)]
struct Static {
    share: Share,
    /// The room it is aligned in begins this far from the static position.
    from: f32,
    size: f32,
}

impl Static {
    /// The room for a box that may be as large as the containing block allows,
    /// if the static position is at `at` in one of the size `w`.
    fn room(&self, at: f32, w: f32) -> f32 {
        let edge = at + self.from + self.share.part * self.size;
        match self.share.part {
            0.0 => w - edge,
            1.0 => edge,
            _ => 2.0 * edge.min(w - edge),
        }
    }
}

/// Moves a box of the size `size` at `at`, which does not fit into the room
/// `lo..hi` between its insets, as far into that and the containing block `all`
/// together as it gets. If it does not fit there either, it begins where that
/// begins, `back` at the other end. That has no end if it `scrolls`.
fn keep_within(
    at: f32,
    size: f32,
    (lo, hi): (f32, f32),
    (all, scrolls): ((f32, f32), bool),
    back: bool,
) -> f32 {
    if size <= hi - lo {
        return at;
    }
    let (lo, hi) = (lo.min(all.0), hi.max(all.1));
    match back {
        false if scrolls => at.max(lo),
        true if scrolls => at.min(hi - size),
        false => at.min(hi - size).max(lo),
        true => at.max(lo).min(hi - size),
    }
}

/// Whether an alignment moves boxes instead of making them larger.
fn given(a: Align) -> bool {
    !matches!(a, Align::Auto | Align::Normal | Align::Stretch)
}

/// See [`Engine::block_side`].
#[cold]
pub fn side_of(t: &Tree, styles: &[Rc<ComputedStyle>], id: u32) -> Option<Align> {
    let b = t.b(id);
    if b.parent == NONE {
        return None;
    }
    let p = t.b(b.parent);
    let a = match styles[b.style as usize].rare.justify_self {
        // `justify-items` means nothing to an inline box.
        Align::Auto if b.has(NO_START) => return None,
        Align::Auto => styles[p.style as usize].rare.justify_items,
        a => a,
    };
    let can = b.node != 0
        && !b.has(ABS | FLOAT | ATOMIC)
        && !p.has(INLINE_KIDS)
        && matches!(p.kind, Kind::Block | Kind::Cell);
    (can && given(a)).then_some(a)
}

impl Engine<'_> {
    /// The side a block goes to in the room its container has for it, if
    /// `justify-self` says so. Then it is only as wide as its content.
    #[inline(always)]
    pub fn block_side(&self, id: u32) -> Option<Align> {
        let p = self.t.b(id).parent;
        // Hardly any page asks for that.
        if p == NONE || (self.rare(id) | self.rare(p)) & rare::SIDES == 0 {
            return None;
        }
        side_of(self.t, self.styles, id)
    }

    /// How far a block moves to the right for that, with so much room left.
    pub fn block_shift(&self, id: u32, a: Align, slack: f32, rtl: bool) -> f32 {
        let start = f32::from(rtl);
        let own = f32::from(!self.starts_first(id, 0));
        share(a, start, start, own, true).of(slack)
    }

    /// Places all absolutely positioned boxes. Ancestors come first, so the
    /// containing blocks and static positions are known by then. The first
    /// `from` boxes are left out. Returns how many are placed then, which are
    /// all unless this was interrupted.
    pub fn layout_absolute(&mut self, from: usize) -> usize {
        for i in from..self.t.abs.len() {
            if !self.layout_out(i) {
                return i;
            }
        }
        self.t.abs.len()
    }

    /// Places one of them; false if that was interrupted.
    pub fn layout_out(&mut self, i: usize) -> bool {
        let id = self.t.abs[i].id;
        let b = *self.t.b(id);
        self.t.abs[i] = Abs { id, x: b.x, y: b.y };
        let parent = b.parent;
        if parent == NONE || self.is_hidden(id) {
            return true;
        }
        let narrow = match self.areas.is_empty() {
            true => None,
            false => self.areas.remove(&id),
        };
        let area = narrow.unwrap_or_else(|| self.area_of(id));
        self.place_absolute(id, &area);
        if self.stopped {
            // Back to where it was before.
            let k = self.t.m(id);
            (k.x, k.y) = (b.x, b.y);
        }
        !self.stopped
    }

    /// What the insets of an absolutely positioned box are about.
    pub fn area_of(&self, id: u32) -> Area {
        let mut area = self.containing_area(id);
        self.grid_area(id, &mut area);
        area
    }

    /// The box whose area an absolutely positioned one goes by, or `NONE`.
    pub fn holder(&self, id: u32) -> u32 {
        let fixed = self.st(id).layout.position == Position::Fixed;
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
        c
    }

    pub fn containing_area(&self, id: u32) -> Area {
        let frame = self.t.frame_of(id);
        let c = self.holder(id);
        let mut rtl = c != NONE && self.st(c).text.direction == Direction::Rtl;
        let mut grid = match c != NONE && self.t.b(c).kind == Kind::Grid {
            true => c,
            false => NONE,
        };
        let origin = (0.0, 0.0);
        if self.t.turns {
            let inner = if c == NONE { NONE } else { self.t.b(c).first };
            if inner != NONE && is_inner(self.st(inner)) {
                // The grid is a box of its own inside.
                rtl = self.st(inner).text.direction == Direction::Rtl;
                grid = match self.t.b(inner).kind {
                    Kind::Grid => inner,
                    _ => NONE,
                };
            }
            // Lines of boxes between them may run in another direction.
            let mut at = frame;
            while grid != NONE && at != grid {
                if at == NONE || is_inner(self.st(at)) {
                    grid = NONE;
                } else {
                    at = self.t.frame_of(at);
                }
            }
            let (x, y) = match grid {
                NONE => (0.0, 0.0),
                _ => self.t.offset_to(frame, grid),
            };
            return Area {
                rtl,
                grid,
                child: grid != NONE && self.t.b(id).parent == grid,
                origin: (-x, -y),
                ..self.turned_area(frame, c)
            };
        }
        let child = grid != NONE && self.t.b(id).parent == grid;
        if c == NONE {
            let (x, y) = self.t.offset_to(frame, NONE);
            return Area {
                x: -x,
                y: -y,
                w: self.viewport.width,
                h: self.viewport.height,
                rtl,
                grid,
                child,
                origin,
                whole: None,
            };
        }
        let b = self.t.b(c);
        if b.kind == Kind::Inline {
            let (x, y) = self.t.offset_to(frame, self.t.frame_of(c));
            // The padding box of it, as for blocks.
            let e = self.edges(c, 0.0).border;
            return Area {
                x: b.x + e[3] - x,
                y: b.y + e[0] - y,
                w: (b.w - e[1] - e[3]).max(0.0),
                h: (b.h - e[0] - e[2]).max(0.0),
                rtl,
                grid,
                child,
                origin,
                whole: None,
            };
        }
        let (x, y) = self.t.offset_to(frame, c);
        let e = self.edges(c, 0.0).border;
        Area {
            x: e[3] - x,
            y: e[0] - y,
            w: (b.w - e[1] - e[3]).max(0.0),
            h: (b.h - e[0] - e[2]).max(0.0),
            rtl,
            grid,
            child,
            origin: (-x, -y),
            whole: None,
        }
    }

    /// In a grid container the containing block is the area that the
    /// placement of the box stands for (CSS Grid 2 section 9.1).
    fn grid_area(&self, id: u32, area: &mut Area) {
        let r = &self.st(id).rare;
        let lines = [
            &r.grid_row_start,
            &r.grid_row_end,
            &r.grid_column_start,
            &r.grid_column_end,
        ];
        if area.grid == NONE || lines.iter().all(|l| **l == GridLine::Auto) {
            return;
        }
        let Some((tracks, _)) = self.t.grids.get(&area.grid) else {
            return;
        };
        let [top, bottom, left, right] = lines.map(crate::flex::placement);
        let direction = match self.st(area.grid).text.direction {
            Direction::Ltr => taffy::Direction::Ltr,
            Direction::Rtl => taffy::Direction::Rtl,
        };
        let (x, y) = area.origin;
        let around = taffy::Rect {
            left: area.x - x,
            right: area.x - x + area.w,
            top: area.y - y,
            bottom: area.y - y + area.h,
        };
        // The lines are where they were before that.
        let [mx, my] = crate::subgrid::mirrored(self.st(area.grid));
        let (w, h) = (self.t.b(area.grid).w, self.t.b(area.grid).h);
        let turn = |r: taffy::Rect<f32>| {
            let (left, right) = if mx {
                (w - r.right, w - r.left)
            } else {
                (r.left, r.right)
            };
            let (top, bottom) = if my {
                (h - r.bottom, h - r.top)
            } else {
                (r.top, r.bottom)
            };
            taffy::Rect {
                left,
                right,
                top,
                bottom,
            }
        };
        let around = turn(around);
        let line = |start, end| taffy::Line { start, end };
        let (mut rows, mut columns) = (line(top, bottom), line(left, right));
        match crate::subgrid::reversed_tracks(self.st(area.grid)) {
            Some(0) => columns = crate::subgrid::reverse_lines(columns),
            Some(_) => rows = crate::subgrid::reverse_lines(rows),
            None => {}
        }
        let a = match &**tracks {
            Tracks::Grid(t) => t.resolve_absolute_grid_area(rows, columns, direction, around),
            Tracks::Lanes(t) => t.resolve_absolute_grid_area(rows, columns, direction, around),
        };
        let a = turn(a);
        (area.x, area.y) = (x + finite(a.left), y + finite(a.top));
        area.w = finite(a.right - a.left).max(0.0);
        area.h = finite(a.bottom - a.top).max(0.0);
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
        r = self.into_frame(frame, outer, r);
        Area {
            x: r.x,
            y: r.y,
            w: r.width,
            h: r.height,
            rtl: false,
            grid: NONE,
            child: false,
            origin: (0.0, 0.0),
            whole: None,
        }
    }

    /// A rectangle in the box `outer`, or on the page, as it is in `frame`,
    /// which is inside of that.
    fn into_frame(&self, frame: u32, outer: u32, mut r: Rect) -> Rect {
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
        r
    }

    /// Where the border box of `id` is in `frame`. Both are inside of
    /// `holder`, or on the page.
    pub fn in_frame(&self, id: u32, frame: u32, holder: u32) -> Rect {
        let outer = match holder != NONE && self.t.b(holder).kind == Kind::Inline {
            true => self.t.frame_of(holder),
            false => holder,
        };
        let b = self.t.b(id);
        let mut r = Rect::new(b.x, b.y, b.w, b.h);
        let mut at = self.t.frame_of(id);
        if !self.t.turns {
            let (x, y) = self.t.offset_to(at, outer);
            let (fx, fy) = self.t.offset_to(frame, outer);
            (r.x, r.y) = (r.x + x - fx, r.y + y - fy);
            return r;
        }
        while at != outer && at != NONE {
            let (b, st) = (self.t.b(at), self.st(at));
            if is_inner(st) {
                r = page_transform(st, Rect::new(0.0, 0.0, b.w, b.h)).map_rect(&r);
            }
            (r.x, r.y) = (r.x + b.x, r.y + b.y);
            at = self.t.frame_of(at);
        }
        self.into_frame(frame, outer, r)
    }

    fn place_absolute(&mut self, id: u32, area: &Area) {
        let st = self.st(id);
        let b = *self.t.b(id);
        let i = st.inset();
        let (mut l, mut r) = (i.left.resolve(area.w), i.right.resolve(area.w));
        let (t, mut bottom) = (i.top.resolve(area.h), i.bottom.resolve(area.h));
        // Insets leave no less than nothing between them: the one at the end
        // gives way (CSS Position 3 section 3.5.1).
        if let (Some(a), Some(z)) = (l, r) {
            if a + z > area.w {
                match area.rtl {
                    true => l = Some(area.w - z),
                    false => r = Some(area.w - a),
                }
            }
        }
        if let (Some(a), Some(z)) = (t, bottom) {
            if a + z > area.h {
                bottom = Some(area.h - a);
            }
        }
        let m = self.margins(id, area.w);
        let e = self.edges(id, area.w);
        // Boxes in the top layer were in no flow.
        let overlay = st.layout.overlay && b.parent == 0;
        let (static_x, static_y) = match overlay {
            true => (0.0, 0.0),
            false if area.child => (0.0, 0.0),
            false => (b.x - area.x, b.y - area.y),
        };
        let cb = Cb {
            w: area.w,
            h: Some(area.h),
        };
        let own_size =
            matches!(b.kind, Kind::Replaced | Kind::Control | Kind::Table) || b.has(BUTTON);

        // Between two insets it is aligned if it does not fill the room.
        let own_x = f32::from(!self.starts_first(id, 0));
        let own_y = f32::from(!self.starts_first(id, 1));
        let from = f32::from(area.rtl);
        let (jself, aself) = (st.rare.justify_self, st.rare.align_self);
        let between_x = given(jself).then(|| share(jself, from, from, own_x, true));
        let between_y = given(aself).then(|| share(aself, 0.0, 0.0, own_y, false));
        let fills_x = between_x.is_none() && (!own_size || jself == Align::Stretch);
        let fills_y = between_y.is_none() && (!own_size || aself == Align::Stretch);
        let (jx, jy) = self.static_alignment(id, area, overlay);

        let auto_h = is_auto(&st.layout.height);
        let mut fixed = match (t, bottom) {
            (Some(t), Some(q)) if auto_h && fills_y => {
                let h = (area.h - t - q - m[0] - m[2]).max(0.0);
                let (_, min, max) = self.heights(id, Some(area.h), &e);
                let h = self.sized(id, &st.layout.height, h, Some(area.h), &e, 1);
                Some(h.min(max).max(min))
            }
            _ => None,
        };
        // With an `aspect-ratio`, a width decides about the height, even one
        // that comes from the insets. Otherwise the height decides.
        let mut known = None;
        if st.rare.aspect_ratio.ratio.is_some() {
            if !is_auto(&st.layout.width) || auto_h && l.is_some() && r.is_some() {
                fixed = None;
            } else {
                known = fixed.or(self.heights(id, Some(area.h), &e).0);
            }
        }
        let by_ratio = known.and_then(|h| self.ratio_width(id, h, area.w, area.w, &e));

        let w = match (l, r) {
            _ if by_ratio.is_some() => by_ratio.unwrap_or(0.0),
            (Some(l), Some(r)) if is_auto(&st.layout.width) && fills_x => {
                let mut w = area.w - l - r - m[1] - m[3];
                if b.kind == Kind::Table {
                    w = w.max(self.content_sizes_in(id, &e).0);
                }
                let used = self.sized(id, &st.layout.width, w.max(0.0), Some(area.w), &e, 0);
                self.clamp_width(id, used, Some(area.w), w, &e)
            }
            _ => {
                let room = match (l, r) {
                    (None, None) => jx.map_or(area.w - static_x, |j| j.room(static_x, area.w)),
                    (l, r) => area.w - l.unwrap_or(0.0) - r.unwrap_or(0.0),
                };
                let avail = (room - m[1] - m[3]).max(0.0);
                if b.kind == Kind::Replaced {
                    self.replaced_size(id, Some(area.w), Some(area.h), avail).0
                } else {
                    let turned = match self.crosses(id) {
                        true => self.turned_width(id, Some(area.h), fixed, &e),
                        false => None,
                    };
                    match turned {
                        Some(w) => self.clamp_width(id, w, Some(area.w), avail, &e),
                        None => {
                            if b.has(PCT_H) {
                                self.memory.forget_tall();
                                match fixed.or(self.heights(id, Some(area.h), &e).0) {
                                    Some(h) => self.memory.given.insert(id, h),
                                    None => self.memory.given.remove(&id),
                                };
                            }
                            self.fit_width(id, area.w, avail, &e)
                        }
                    }
                }
            }
        };
        let auto = |v: &LengthOrAuto| *v == LengthOrAuto::Auto;
        let h = self.layout_root(id, w, fixed, cb, true).h;
        let g = st.margin();
        let holder = match between_x.is_some() || between_y.is_some() {
            true => self.holder(id),
            false => NONE,
        };
        let scrolls = holder != NONE && crate::finish::scrolls(self.st(holder));
        let [left, right, top, end] = area.whole.unwrap_or([0.0, area.w, 0.0, area.h]);
        let (across, down) = ((left, right), (top, end));
        let x = match (l, r) {
            (Some(l), Some(r)) => {
                let size = w + m[1] + m[3];
                let slack = area.w - l - r - size;
                let moved = match (auto(g.left), auto(g.right)) {
                    (true, true) if slack < 0.0 => slack * from,
                    (true, true) => slack / 2.0,
                    (true, false) => slack,
                    (false, true) => 0.0,
                    _ => between_x.map_or(slack * from, |s| s.of(slack)),
                };
                let at = match between_x {
                    Some(_) if !jself.is_unsafe() => {
                        let room = (l, area.w - r);
                        keep_within(l + moved, size, room, (across, scrolls), area.rtl)
                    }
                    _ => l + moved,
                };
                at + m[3]
            }
            (Some(l), None) => l + m[3],
            (None, Some(r)) => area.w - r - m[1] - w,
            (None, None) => {
                static_x + m[3] + jx.map_or(0.0, |j| j.from + j.share.of(j.size - w - m[1] - m[3]))
            }
        };
        let y = match (t, bottom) {
            (Some(t), Some(q)) => {
                let size = h + m[0] + m[2];
                let slack = area.h - t - q - size;
                let moved = match (auto(g.top), auto(g.bottom)) {
                    (true, true) => slack / 2.0,
                    (true, false) => slack,
                    (false, true) => 0.0,
                    _ => between_y.map_or(0.0, |s| s.of(slack)),
                };
                let at = match between_y {
                    Some(_) if !aself.is_unsafe() => {
                        keep_within(t + moved, size, (t, area.h - q), (down, scrolls), false)
                    }
                    _ => t + moved,
                };
                at + m[0]
            }
            (Some(t), None) => t + m[0],
            (None, Some(q)) => area.h - q - m[2] - h,
            (None, None) => {
                static_y + m[0] + jy.map_or(0.0, |j| j.from + j.share.of(j.size - h - m[0] - m[2]))
            }
        };
        let k = self.t.m(id);
        (k.x, k.y) = (area.x + x, area.y + y);
    }

    /// The line of a block container that goes through `y`.
    fn line_at(&self, id: u32, y: f32) -> Option<Line> {
        let ifc = self.t.ifcs.get(self.t.b(id).aux as usize)?;
        let lines = self
            .t
            .lines
            .get(ifc.line_start as usize..ifc.line_end as usize)?;
        let at = lines.partition_point(|l| l.y <= y + 0.01).checked_sub(1)?;
        lines.get(at).copied().filter(|l| y + 0.01 < l.y + l.h)
    }

    /// In a flex or grid container the static position follows the alignment
    /// properties, as if the box were the only item. In others the room for it
    /// is as wide as the content of the parent, or nothing in a line, and has no
    /// height.
    fn static_alignment(
        &self,
        id: u32,
        area: &Area,
        overlay: bool,
    ) -> (Option<Static>, Option<Static>) {
        let whole = |(share, size)| Static {
            share,
            from: 0.0,
            size,
        };
        let whole = |x, y| (Some(whole(x)), Some(whole(y)));
        let own = &self.st(id).rare;
        let p = self.t.frame_of(id);
        if overlay || p == NONE {
            let start = f32::from(area.rtl);
            let own_start = f32::from(!self.starts_first(id, 0));
            let x = given(own.justify_self).then(|| Static {
                share: share(own.justify_self, start, start, own_start, true),
                from: 0.0,
                size: area.w,
            });
            return (x, None);
        }
        let b = self.t.b(p);
        let start = f32::from(self.st(p).text.direction == Direction::Rtl);
        if !matches!(b.kind, Kind::Flex | Kind::Grid) {
            let line = b.has(INLINE_KIDS);
            let side = match own.justify_self {
                Align::Auto => self.st(p).rare.justify_items,
                a => a,
            };
            let x = match given(side) {
                true => {
                    let own_start = f32::from(!self.starts_first(id, 0));
                    let size = if line {
                        0.0
                    } else {
                        b.w - self.edges(p, 0.0).x()
                    };
                    Some(Static {
                        share: share(side, start, start, own_start, true),
                        from: -size * start,
                        size,
                    })
                }
                // It ends there where lines begin on the right.
                false => (start > 0.0).then_some(Static {
                    share: Share {
                        part: 1.0,
                        spill: 1.0,
                    },
                    from: 0.0,
                    size: 0.0,
                }),
            };
            let y = given(own.align_self).then(|| {
                let own_top = f32::from(!self.starts_first(id, 1));
                let line = if line {
                    self.line_at(p, self.t.b(id).y)
                } else {
                    None
                };
                Static {
                    share: share(own.align_self, 0.0, 0.0, own_top, false),
                    from: line.map_or(0.0, |l| l.y - self.t.b(id).y),
                    size: line.map_or(0.0, |l| l.h),
                }
            });
            return (x, y);
        }
        let e = self.edges(p, 0.0);
        let (w, h) = match area.child {
            true => (area.w, area.h),
            false => (b.w - e.x(), b.h - e.y()),
        };
        let own_start = f32::from(!self.starts_first(id, 0));
        let own_top = f32::from(!self.starts_first(id, 1));
        let c = &self.st(p).rare;
        let or = |a: Align, b: Align| if a == Align::Auto { b } else { a };
        let cross = or(own.align_self, c.align_items);
        if b.kind == Kind::Grid {
            let main = or(own.justify_self, c.justify_items);
            let [mx, my] = crate::subgrid::mirrored(self.st(p));
            let from = if mx { 1.0 - start } else { start };
            return whole(
                (share(main, start, from, own_start, true), w),
                (share(cross, 0.0, f32::from(my), own_top, false), h),
            );
        }
        let main = c.justify_content;
        let turn = |v: f32, turned: bool| if turned { 1.0 - v } else { v };
        let back = matches!(
            c.flex_wrap,
            FlexWrap::WrapReverse | FlexWrap::BalanceReverse
        );
        let row = |reverse| {
            whole(
                (share(main, start, turn(start, reverse), start, true), w),
                (share(cross, 0.0, turn(0.0, back), own_top, false), h),
            )
        };
        let column = |reverse| {
            whole(
                (share(cross, start, turn(start, back), own_start, true), w),
                (share(main, 0.0, turn(0.0, reverse), 0.0, false), h),
            )
        };
        match c.flex_direction {
            FlexDirection::Row => row(false),
            FlexDirection::RowReverse => row(true),
            FlexDirection::Column => column(false),
            FlexDirection::ColumnReverse => column(true),
        }
    }
}
