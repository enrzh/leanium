//! Where scrolling ends: scroll snapping, `scroll-margin` and
//! `scroll-padding` (CSS Scroll Snap 1).

use lean_dom::NodeId;
use lean_paint::{Point, Rect};
use lean_style::{ComputedStyle, Direction, Position, SnapAxis, SnapEdge, SnapStop, WritingMode};

use crate::boxes::{Kind, DEAD, NONE};
use crate::finish::transform;
use crate::places::BoxIndex;
use crate::turn::{is_inner, Turn};
use crate::LayoutResult;

/// How far from a place to snap to `proximity` still goes there, as a part of
/// the size of what is seen.
const NEAR: f32 = 1.0 / 3.0;

/// A direction of the page.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Axis {
    X,
    Y,
}

impl Axis {
    /// Start and end of a rectangle.
    fn of(self, r: &Rect) -> (f32, f32) {
        match self {
            Axis::X => (r.x, r.right()),
            Axis::Y => (r.y, r.bottom()),
        }
    }
}

/// What can be snapped to, relative to what is seen of the box when it is not
/// scrolled, with its `scroll-margin`.
struct Area {
    rect: Rect,
    /// Horizontally and vertically, `Start` for left and top.
    edges: (SnapEdge, SnapEdge),
    always: bool,
}

/// What is scrolled, in the directions of the page.
struct Port {
    /// The box, 0 for the page.
    id: u32,
    /// What is seen, without the `scroll-padding`.
    seen: Rect,
    /// The offsets it can have.
    least: Point,
    most: Point,
}

/// The edges on the page for those of the text.
fn edges(st: &ComputedStyle, block: SnapEdge, inline: SnapEdge) -> (SnapEdge, SnapEdge) {
    let turn = |e, back: bool| match e {
        SnapEdge::Start if back => SnapEdge::End,
        SnapEdge::End if back => SnapEdge::Start,
        e => e,
    };
    let rtl = st.text.direction == Direction::Rtl;
    match st.text.writing_mode {
        WritingMode::HorizontalTb => (turn(inline, rtl), block),
        WritingMode::VerticalRl | WritingMode::SidewaysRl => (turn(block, true), turn(inline, rtl)),
        WritingMode::VerticalLr => (block, turn(inline, rtl)),
        WritingMode::SidewaysLr => (block, turn(inline, !rtl)),
    }
}

/// Where scrolling along an axis ends that would go from `from` to `to`.
fn settle(port: &Port, areas: &[Area], axis: Axis, mandatory: bool, from: Point, to: Point) -> f32 {
    let (other, at) = match axis {
        Axis::X => (Axis::Y, to.y),
        Axis::Y => (Axis::X, to.x),
    };
    let on = |p: Point| match axis {
        Axis::X => p.x,
        Axis::Y => p.y,
    };
    let (from, want) = (on(from), on(to));
    let (least, most) = (on(port.least), on(port.most));
    let (start, end) = axis.of(&port.seen);
    let across = other.of(&port.seen);
    let mut best: Option<f32> = None;
    // The first one in the way that must not be passed.
    let mut stop: Option<f32> = None;
    for a in areas {
        let edge = match axis {
            Axis::X => a.edges.0,
            Axis::Y => a.edges.1,
        };
        let (first, last) = axis.of(&a.rect);
        let side = other.of(&a.rect);
        // It must be seen once it is snapped to.
        if edge == SnapEdge::None || side.1 - at <= across.0 || side.0 - at >= across.1 {
            continue;
        }
        let place = match edge {
            SnapEdge::End => last - end,
            SnapEdge::Center => (first + last - start - end) / 2.0,
            _ => first - start,
        };
        if !place.is_finite() {
            continue;
        }
        let place = place.min(most).max(least);
        if a.always {
            let ahead = (place - from) * (want - from).signum();
            let nearer = |s: f32| ahead < (s - from).abs();
            if ahead > 0.5 && ahead < (want - from).abs() && stop.is_none_or(nearer) {
                stop = Some(place);
            }
        }
        // Every place where one that is larger fills what is seen is fine.
        let place = match last - end > first - start {
            true => want.min(last - end).max(first - start),
            false => place,
        };
        if best.is_none_or(|b| (place - want).abs() < (b - want).abs()) {
            best = Some(place);
        }
    }
    let near = |p: &f32| mandatory || (p - want).abs() <= (end - start) * NEAR;
    stop.or(best.filter(near)).unwrap_or(want)
}

impl LayoutResult {
    /// The style that says how the page or a box is scrolled.
    fn scroll_style(&self, id: u32) -> &ComputedStyle {
        let id = match id {
            0 => self.root.0,
            id => id,
        };
        &self.styles[self.tree.b(id).style as usize]
    }

    fn scroller_of(&self, node: Option<NodeId>) -> Option<u32> {
        let Some(node) = node else {
            return (self.root.0 != NONE).then_some(0);
        };
        let mut all = self.tree.scrollers.iter().map(|s| s.id);
        all.find(|id| self.tree.b(*id).node == node.index() as u32)
    }

    fn scroll_port(&self, id: u32) -> Port {
        let (mut seen, least, most) = match id {
            0 => {
                let (c, v) = (self.content, self.viewport);
                let most = Point::new((c.width - v.width).max(0.0), (c.height - v.height).max(0.0));
                let seen = Rect::new(0.0, 0.0, v.width, v.height);
                (seen, Point::new(0.0, 0.0), most)
            }
            _ => {
                let turn = Turn::around(self.scroll_style(id)).matrix();
                let port = self.port(id);
                let (a, b) = match self.scroller(id) {
                    Some(s) => (
                        Point::new(s.x, s.y),
                        Point::new(s.w - port.width, s.h - port.height),
                    ),
                    None => Default::default(),
                };
                let (a, b) = (turn.apply(a), turn.apply(b));
                (
                    turn.map_rect(&port),
                    Point::new(a.x.min(b.x), a.y.min(b.y)),
                    Point::new(a.x.max(b.x), a.y.max(b.y)),
                )
            }
        };
        let s = self.scroll_style(id).scroll();
        let pad = |l: &lean_style::LengthOrAuto, size: f32| match l.resolve(size) {
            Some(v) if v > 0.0 => v.min(size),
            _ => 0.0,
        };
        let (w, h) = (seen.width, seen.height);
        let (top, left) = (
            pad(&s.scroll_padding_top, h),
            pad(&s.scroll_padding_left, w),
        );
        let bottom = pad(&s.scroll_padding_bottom, h);
        let right = pad(&s.scroll_padding_right, w);
        seen = Rect::new(
            seen.x + left,
            seen.y + top,
            (w - left - right).max(0.0),
            (h - top - bottom).max(0.0),
        );
        Port {
            id,
            seen,
            least,
            most,
        }
    }

    /// Where a box is in the space of `port` with all transforms; `None` if
    /// another box scrolls it, or none.
    fn in_port(&self, id: u32, port: u32) -> Option<Rect> {
        let t = &self.tree;
        let own = t.b(id);
        let mut r = Rect::new(0.0, 0.0, own.w, own.h);
        let mut at = id;
        loop {
            let b = t.b(at);
            let st = &self.styles[b.style as usize];
            if at != id && self.scroller(at).is_some() || st.layout.position == Position::Fixed {
                return None;
            }
            if is_inner(st) || st.is_transformed() && b.kind != Kind::Inline {
                r = transform(st, Rect::new(0.0, 0.0, b.w, b.h)).map_rect(&r);
            }
            (r.x, r.y) = (r.x + b.x, r.y + b.y);
            at = t.frame_of(at);
            if at == port || at == NONE {
                break;
            }
        }
        if port != 0 && at != port {
            return None;
        }
        Some(match port {
            0 => r,
            _ => Turn::around(self.scroll_style(port)).matrix().map_rect(&r),
        })
    }

    /// All boxes that scrolling `port` can snap to. Looks at every box.
    fn snap_areas(&self, port: &Port) -> Vec<Area> {
        let none = |s: &std::rc::Rc<ComputedStyle>| {
            let a = s.scroll().scroll_snap_align;
            a.block == SnapEdge::None && a.inline == SnapEdge::None
        };
        // By style, since there are few of them.
        let snaps: Vec<bool> = self.styles.iter().map(|s| !none(s)).collect();
        if !snaps.contains(&true) {
            return Vec::new();
        }
        let own = self.scroll_style(port.id);
        let mut out = Vec::new();
        for (id, b) in self.tree.boxes.iter().enumerate().skip(1) {
            let id = id as u32;
            // Boxes without an element have the values of nobody.
            if !snaps[b.style as usize] || b.node == 0 || b.extra & DEAD != 0 || id == port.id {
                continue;
            }
            let Some(r) = self.in_port(id, port.id) else {
                continue;
            };
            let s = self.styles[b.style as usize].scroll();
            let align = s.scroll_snap_align;
            out.push(Area {
                rect: Rect::new(
                    r.x - s.scroll_margin_left,
                    r.y - s.scroll_margin_top,
                    r.width + s.scroll_margin_left + s.scroll_margin_right,
                    r.height + s.scroll_margin_top + s.scroll_margin_bottom,
                ),
                edges: edges(own, align.block, align.inline),
                always: s.scroll_snap_stop == SnapStop::Always,
            });
        }
        out
    }

    /// Where scrolling has to end by `scroll-snap-type`: the offset to use in
    /// place of `to`, where the user or a script would leave an element that
    /// was at `from` before. For the page, without a `node`, the offsets are
    /// those of the window; for an element those of
    /// [`scroll_to`](Self::scroll_to). It is `to`, at once, without snapping.
    ///
    /// After a new layout or another size of the window, ask with the current
    /// offset for both: `mandatory` boxes stay at their places.
    pub fn snap(&self, node: Option<NodeId>, from: Point, to: Point) -> Point {
        let Some(id) = self.scroller_of(node) else {
            return to;
        };
        let st = self.scroll_style(id);
        let kind = st.scroll().scroll_snap_type;
        let vertical = st.text.writing_mode != WritingMode::HorizontalTb;
        let (x, y) = match kind.axis {
            SnapAxis::None => return to,
            SnapAxis::X => (true, false),
            SnapAxis::Y => (false, true),
            SnapAxis::Both => (true, true),
            SnapAxis::Block => (vertical, !vertical),
            SnapAxis::Inline => (!vertical, vertical),
        };
        let port = self.scroll_port(id);
        let areas = self.snap_areas(&port);
        let mut out = Point::new(
            to.x.min(port.most.x).max(port.least.x),
            to.y.min(port.most.y).max(port.least.y),
        );
        if areas.is_empty() || ![from.x, from.y].iter().all(|v| v.is_finite()) {
            return out;
        }
        if x {
            out.x = settle(&port, &areas, Axis::X, kind.mandatory, from, out);
        }
        if y {
            out.y = settle(&port, &areas, Axis::Y, kind.mandatory, from, out);
        }
        out
    }

    /// The border box of an element in page coordinates with its
    /// `scroll-margin`: what has to be seen when it is scrolled to. `None` if
    /// it has no box.
    pub fn scroll_target(&self, node: NodeId, index: &mut BoxIndex) -> Option<Rect> {
        let r = self.node_rect_with(node, index)?;
        let id = *self.boxes_of(node, index).first()?;
        let s = self.styles[self.tree.b(id).style as usize].scroll();
        Some(Rect::new(
            r.x - s.scroll_margin_left,
            r.y - s.scroll_margin_top,
            r.width + s.scroll_margin_left + s.scroll_margin_right,
            r.height + s.scroll_margin_top + s.scroll_margin_bottom,
        ))
    }

    /// How much at the top, right, bottom and left of what is seen of the page
    /// or, with a `node`, of an element that scrolls does not count by its
    /// `scroll-padding`.
    pub fn scroll_padding(&self, node: Option<NodeId>) -> [f32; 4] {
        let Some(id) = self.scroller_of(node) else {
            return [0.0; 4];
        };
        let whole = match id {
            0 => Rect::new(0.0, 0.0, self.viewport.width, self.viewport.height),
            _ => {
                let turn = Turn::around(self.scroll_style(id)).matrix();
                turn.map_rect(&self.port(id))
            }
        };
        let seen = self.scroll_port(id).seen;
        [
            seen.y - whole.y,
            whole.right() - seen.right(),
            whole.bottom() - seen.bottom(),
            seen.x - whole.x,
        ]
    }

    /// The style of the scrolled page or element, for `overscroll-behavior`,
    /// `scroll-behavior`, `scrollbar-width` and `scrollbar-color`: that of the
    /// root element for the page. `None` for elements that do not scroll.
    pub fn scrolled_style(&self, node: Option<NodeId>) -> Option<&ComputedStyle> {
        self.scroller_of(node).map(|id| self.scroll_style(id))
    }
}
