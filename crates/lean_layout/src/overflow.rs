//! The scrollable overflow of a box (CSS Overflow 3): what it can be scrolled
//! to, and what scripts read as `scrollWidth` and `scrollHeight`.
//!
//! That is what is painted in it, and around what is in flow in it, its lines
//! included, the padding of the box at the end.

use std::rc::Rc;

use lean_dom::NodeId;
use lean_style::{ComputedStyle, Direction, FlexDirection, FlexWrap, Position};

use crate::boxes::*;
use crate::build::turned_content;
use crate::finish::{turned, Reach};
use crate::places::BoxIndex;
use crate::turn::{is_inner, Turn};
use crate::{LayoutResult, Size};

/// The margin boxes of what is in flow in a box, and its lines, relative to its
/// corner, where they are without `position: relative`. In boxes that do not
/// scroll, margins only take away.
fn flow(t: &Tree, styles: &[Rc<ComputedStyle>], id: u32, scroller: bool) -> Reach {
    let b = t.b(id);
    let mut out = Reach::NONE;
    if b.has(INLINE_KIDS) {
        for l in t.lines_of(id) {
            if let Some(&(from, to)) = t.cuts.get(&id) {
                out.add(from, l.y, to, l.y + l.h);
            }
            for f in t.frags_of(l) {
                if f.kind != FragKind::Box {
                    out.add(f.x, l.y, f.x + f.w, l.y + l.h);
                }
            }
        }
    }
    let st = &styles[b.style as usize];
    let v = &st.visual;
    let padding = st.layout.padding_left.resolve(0.0) + st.layout.padding_right.resolve(0.0);
    let inside = (b.w - v.border_left_width - v.border_right_width - padding).max(0.0);
    for k in t.children(id) {
        let c = t.b(k);
        if matches!(c.kind, Kind::Text | Kind::Inline) || c.has(ABS) {
            continue;
        }
        let st = &styles[c.style as usize];
        // Where a transform takes a box is in what is painted.
        if st.is_transformed() {
            continue;
        }
        let (mut x, mut y) = (c.x, c.y);
        if st.layout.position == Position::Relative {
            let i = st.inset();
            x -= i
                .left
                .resolve(inside)
                .or_else(|| i.right.resolve(inside).map(|v| -v))
                .unwrap_or(0.0);
            y -= i
                .top
                .resolve(0.0)
                .or_else(|| i.bottom.resolve(0.0).map(|v| -v))
                .unwrap_or(0.0);
        }
        let l = &st.layout;
        let [top, right, bottom, left] = [
            &l.margin_top,
            &l.margin_right,
            &l.margin_bottom,
            &l.margin_left,
        ]
        .map(|m| {
            let m = m.resolve(inside).unwrap_or(0.0);
            if scroller {
                m
            } else {
                m.min(0.0)
            }
        });
        out.add(x - left, y - top, x + c.w + right, y + c.h + bottom);
    }
    out
}

/// Which ends of a box what is in it begins at: whether it goes to the left,
/// and whether it goes up.
fn reversed(b: &BoxRec, st: &ComputedStyle) -> (bool, bool) {
    let rtl = st.text.direction == Direction::Rtl;
    if b.kind != Kind::Flex {
        return (rtl, false);
    }
    let wrap = matches!(
        st.rare.flex_wrap,
        FlexWrap::WrapReverse | FlexWrap::BalanceReverse
    );
    match st.rare.flex_direction {
        FlexDirection::Row => (rtl, wrap),
        FlexDirection::RowReverse => (!rtl, wrap),
        FlexDirection::Column => (rtl ^ wrap, false),
        FlexDirection::ColumnReverse => (rtl ^ wrap, true),
    }
}

/// What a box with `inside` in it can be scrolled over: how far that reaches
/// right and down from the corner of its padding box, at least to the other
/// side of it, and how far left and up, as zero or less. `bars` is the room for
/// scrollbars. Returns width, height, x and y as in [`Scroller`].
pub(crate) fn extent(
    t: &Tree,
    styles: &[Rc<ComputedStyle>],
    id: u32,
    inside: &Reach,
    bars: [f32; 4],
    scroller: bool,
) -> [f32; 4] {
    let b = t.b(id);
    let st = &styles[b.style as usize];
    let (v, l) = (&st.visual, &st.layout);
    let turn = turned_content(b, styles)
        .then(|| Turn::around(st).back().concat(&Turn::inside(st).matrix()));
    let (flow, back) = if let Some(m) = turn.filter(|_| scroller && b.first != NONE) {
        // The anonymous box changes coordinates. Measure the direct flow
        // there (including percentage margins), then map it like finish::walk.
        let inner = t.b(b.first);
        let style = &styles[inner.style as usize];
        let mut mapped = Reach::NONE;
        if is_inner(style) {
            let local = flow(t, styles, b.first, true);
            if local.0[0] <= local.0[2] && local.0[1] <= local.0[3] {
                mapped.merge(turned(local, style, inner), inner.x, inner.y);
            }
        }
        let (x, y) = reversed(inner, style);
        let sign = |back| if back { -1.0 } else { 1.0 };
        let end = m.apply(lean_paint::Point::new(sign(x), sign(y)));
        (mapped, (end.x < 0.0, end.y < 0.0))
    } else {
        let back = if turn.is_some() {
            (false, false)
        } else {
            reversed(b, st)
        };
        (flow(t, styles, id, scroller), back)
    };
    // Returns where it ends and where it begins.
    let along = |size: f32,
                 edges: [f32; 2],
                 padding: [f32; 2],
                 reach: [f32; 2],
                 flow: [f32; 2],
                 back: bool| {
        let port = (size - edges[0] - edges[1]).max(0.0);
        let any = flow[0] <= flow[1];
        // Turned boxes already account for painted overflow towards the
        // start below. Only the flow's end edge contributes its margin.
        let mut from = if back && turn.is_none() {
            reach[0] - edges[0]
        } else {
            0.0
        };
        let mut to = if !back || turn.is_some() {
            reach[1] - edges[0]
        } else {
            port
        };
        if any && back {
            from = from.min(flow[0] - padding[0] - edges[0]);
        } else if any {
            to = to.max(flow[1] + padding[1] - edges[0]);
        }
        (
            if to > port + 0.5 { to.min(1e7) } else { port },
            if from < -0.5 { from.max(-1e7) } else { 0.0 },
        )
    };
    let (r, f) = (inside.0, flow.0);
    let (w, mut x) = along(
        b.w,
        [
            v.border_left_width + bars[3],
            v.border_right_width + bars[1],
        ],
        [l.padding_left.resolve(0.0), l.padding_right.resolve(0.0)],
        [r[0], r[2]],
        [f[0], f[2]],
        back.0,
    );
    let (h, mut y) = along(
        b.h,
        [
            v.border_top_width + bars[0],
            v.border_bottom_width + bars[2],
        ],
        [l.padding_top.resolve(0.0), l.padding_bottom.resolve(0.0)],
        [r[1], r[3]],
        [f[1], f[3]],
        back.1,
    );
    // Lines that follow each other to the left, or go up.
    if let Some(m) = turn {
        let start = |reach: f32, edge: f32, padding: f32| match reach < edge - 0.5 {
            true => (reach - edge).max(-1e7) - padding,
            false => 0.0,
        };
        if b.w > 0.0 && m.a.min(m.c) < 0.0 {
            x = x.min(start(r[0], v.border_left_width, l.padding_left.resolve(0.0)));
        }
        if b.h > 0.0 && m.b.min(m.d) < 0.0 {
            y = y.min(start(r[1], v.border_top_width, l.padding_top.resolve(0.0)));
        }
    }
    [w, h, x, y]
}

/// A box on the way through what is in another one.
struct Open {
    id: u32,
    child: u32,
    reach: Reach,
    /// From absolutely positioned boxes whose containing block is further out.
    escaped: Reach,
}

fn positions(st: &ComputedStyle) -> bool {
    st.layout.position != Position::Static || st.holds_fixed()
}

fn open(t: &Tree, styles: &[Rc<ComputedStyle>], id: u32, own: bool) -> Open {
    let b = t.b(id);
    // The box and its lines; the children follow.
    let mut reach = if own { Reach::scroll_border(b) } else { Reach::NONE };
    if b.has(INLINE_KIDS) {
        for l in t.lines_of(id) {
            for f in t.frags_of(l) {
                if f.kind == FragKind::Text {
                    let st = &styles[t.b(f.id).style as usize];
                    if st.text.visibility == lean_style::Visibility::Visible {
                        reach.add(f.x, l.y, f.x + f.w, l.y + l.h);
                    }
                }
            }
        }
    }
    Open {
        id,
        child: b.first,
        reach,
        escaped: Reach::NONE,
    }
}

/// How far what is in a box reaches, relative to its corner: what
/// [`finish::walk`](crate::finish::walk) knows as what can be scrolled to,
/// found without changing anything. Boxes that nothing sticks out of are not
/// entered, so this mostly looks at the children only.
fn reach(t: &Tree, styles: &[Rc<ComputedStyle>], root: u32) -> Reach {
    let holds = positions(&styles[t.b(root).style as usize]);
    // Placed boxes further in may stick out of this one only.
    let all = holds && t.b(root).extra & SPILLS != 0;
    let mut stack = vec![open(t, styles, root, false)];
    while let Some(top) = stack.last_mut() {
        if top.child != NONE {
            let id = top.child;
            let b = t.b(id);
            top.child = b.next;
            if b.kind == Kind::Text {
                continue;
            }
            let inline = b.kind == Kind::Inline;
            let mut next = open(t, styles, id, !inline);
            if !(inline || all || b.extra & SPILLS != 0) {
                next.child = NONE;
            }
            stack.push(next);
            continue;
        }
        let Some(mut done) = stack.pop() else { break };
        let b = t.b(done.id);
        let st = &styles[b.style as usize];
        if stack.is_empty() {
            if holds {
                done.reach.merge(done.escaped, 0.0, 0.0);
            }
            return done.reach;
        }
        if positions(st) {
            done.reach
                .merge(std::mem::replace(&mut done.escaped, Reach::NONE), 0.0, 0.0);
        }
        // What is cut off does not count.
        if b.has(CLIP) || b.kind == Kind::Control {
            done.reach = Reach::scroll_border(b);
        }
        if st.is_transformed() && done.reach.0[0] <= done.reach.0[2] {
            done.reach = turned(done.reach, st, b);
            if st.is_spatial() {
                let origin = lean_paint::Point::new(0.0, 0.0);
                if let Some(face) = crate::projection::project(t, styles, done.id, origin) {
                    done.reach.merge(face.bounds, 0.0, 0.0);
                }
            }
        }
        let (x, y) = if b.kind == Kind::Inline {
            (0.0, 0.0)
        } else {
            (b.x, b.y)
        };
        let Some(parent) = stack.last_mut() else {
            break;
        };
        match st.layout.position {
            Position::Fixed => {}
            Position::Absolute => parent.escaped.merge(done.reach, x, y),
            _ => parent.reach.merge(done.reach, x, y),
        }
        parent.escaped.merge(done.escaped, x, y);
    }
    Reach::NONE
}

impl LayoutResult {
    /// `scrollWidth` and `scrollHeight` of an element that does not scroll, at
    /// least the size of its padding box. `None` if it has no box that can have
    /// anything stick out of it. For those that scroll, see
    /// [`scroll_boxes`](Self::scroll_boxes).
    pub fn overflow_size(&self, node: NodeId, index: &mut BoxIndex) -> Option<Size> {
        let id = *self.boxes_of(node, index).first()?;
        let b = self.tree.b(id);
        if matches!(b.kind, Kind::Inline | Kind::Control | Kind::Replaced) {
            return None;
        }
        let inside = reach(&self.tree, &self.styles, id);
        let [w, h, x, y] = extent(&self.tree, &self.styles, id, &inside, [0.0; 4], false);
        Some(match Turn::around(&self.styles[b.style as usize]) {
            Turn::None => Size::new(w - x, h - y),
            _ => Size::new(h - y, w - x),
        })
    }
}
