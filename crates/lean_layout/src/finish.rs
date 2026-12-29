//! What painting needs beyond positions: stacking contexts, the reach of
//! each box and the page's size and background.

use std::collections::HashMap;
use std::rc::Rc;

use lean_paint::{Affine, Color, Point, Rect};
use lean_style::{BlendMode, ComputedStyle, FilterFunction, Position, TransformOp, ZIndex};
use lean_sys::PageVec;

use crate::boxes::*;
use crate::paint_box::color;
use crate::turn::{is_inner, Turn};
use crate::Size;

/// The background behind the page.
#[derive(Clone, Copy, Debug)]
pub struct Canvas {
    /// The root's used colour scheme.
    pub dark: bool,
    /// Over the base colour for that scheme.
    pub color: Color,
    /// The box whose background covers the canvas instead of itself.
    pub source: u32,
}

/// Whether a box is the root of a stacking context.
pub fn stacks(st: &ComputedStyle, item: bool) -> bool {
    let positioned = st.layout.position != Position::Static;
    st.layout.overlay
        || matches!(st.layout.position, Position::Fixed | Position::Sticky)
        || st.layout.z_index != ZIndex::Auto && (positioned || item)
        || st.is_isolated()
        || st.extra().view_transition_name.is_some()
}

/// The level that a stacking context is painted on. Only positioned boxes and
/// items have a `z-index`; others may be such roots because of other properties.
fn level(st: &ComputedStyle, item: bool) -> i32 {
    match st.layout.z_index {
        ZIndex::Index(z) if item || st.layout.position != Position::Static => z,
        _ => 0,
    }
}

pub fn is_item(t: &Tree, id: u32) -> bool {
    let p = t.b(id).parent;
    p != NONE && matches!(t.b(p).kind, Kind::Flex | Kind::Grid)
}

/// The children of a flex or grid container by their `order`, if any has one.
pub fn in_order(t: &Tree, styles: &[Rc<ComputedStyle>], id: u32) -> Option<Vec<u32>> {
    if !matches!(t.b(id).kind, Kind::Flex | Kind::Grid) {
        return None;
    }
    let order = |k: &u32| match t.b(*k) {
        // Those that are not items are as if they had none.
        b if b.has(ABS) || b.kind == Kind::Text => 0,
        b => styles[b.style as usize].rare.order,
    };
    let mut all: Vec<u32> = t.children(id).collect();
    if all.iter().all(|k| order(k) == 0) {
        return None;
    }
    all.sort_by_key(order);
    Some(all)
}

/// Puts layers of the same level into the order of the boxes, with regard to
/// the `order` of flex and grid items.
fn order_layers(t: &mut Tree, styles: &[Rc<ComputedStyle>]) {
    let mut ranks: HashMap<u32, u32> = t.layers.iter().map(|l| (l.id, 0)).collect();
    let mut open = vec![0];
    let mut n = 0;
    while let Some(id) = open.pop() {
        if let Some(r) = ranks.get_mut(&id) {
            *r = n;
            n += 1;
        }
        if t.b(id).kind == Kind::Text {
            continue;
        }
        let from = open.len();
        match in_order(t, styles, id) {
            Some(all) => open.extend(all),
            None => open.extend(t.children(id)),
        }
        open[from..].reverse();
    }
    let rank = |l: &Layer| ranks.get(&l.id).copied().unwrap_or(0);
    t.layers.sort_by_key(|l| (l.owner, l.z, rank(l)));
}

/// The transform of a box whose border box is `r`.
pub fn transform(st: &ComputedStyle, r: Rect) -> Affine {
    let turn = Turn::around(st);
    if turn == Turn::None || is_inner(st) {
        return page_transform(st, r);
    }
    // It is about the screen, whatever the lines do.
    let own = page_transform(st, turn.page_rect(r));
    turn.back_about(r).concat(&own).concat(&turn.about(r))
}

/// The same as it is on the screen, where the border box is `r`.
pub fn page_transform(st: &ComputedStyle, r: Rect) -> Affine {
    let origin = &st.rare.transform_origin;
    let (ox, oy) = (
        r.x + origin.x.resolve(r.width),
        r.y + origin.y.resolve(r.height),
    );
    let mut m = Affine::translate(ox, oy);
    for op in st.transforms() {
        let next = match op {
            TransformOp::Matrix(v) => Affine::new(v[0], v[1], v[2], v[3], v[4], v[5]),
            TransformOp::Translate(x, y) => {
                Affine::translate(x.resolve(r.width), y.resolve(r.height))
            }
            TransformOp::Scale(x, y) => Affine::scale(*x, *y),
            TransformOp::Rotate(d) => Affine::rotate_degrees(*d),
            TransformOp::Skew(x, y) => Affine::new(
                1.0,
                y.to_radians().tan(),
                x.to_radians().tan(),
                1.0,
                0.0,
                0.0,
            ),
        };
        m = m.concat(&next);
    }
    m.concat(&Affine::translate(-ox, -oy))
}

/// Left, top, right, bottom.
#[derive(Clone, Copy)]
pub struct Reach(pub [f32; 4]);

impl Reach {
    pub(crate) const NONE: Reach = Reach([
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    ]);
    const ALL: Reach = Reach([
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
        f32::INFINITY,
        f32::INFINITY,
    ]);
    /// A 0×0 border box has no scroll extent of its own, even when offset.
    /// Its ink and the overflow of its descendants are independent.
    pub(crate) fn scroll_border(b: &BoxRec) -> Self {
        if b.w > 0.0 || b.h > 0.0 {
            Reach([0.0, 0.0, b.w, b.h])
        } else {
            Reach::NONE
        }
    }
    pub(crate) fn add(&mut self, l: f32, t: f32, r: f32, b: f32) {
        let v = &mut self.0;
        *v = [v[0].min(l), v[1].min(t), v[2].max(r), v[3].max(b)];
    }
    /// What of it is in a box or up to a distance around that.
    fn within(&self, b: &BoxRec, [fx, fy]: [f32; 2]) -> Reach {
        let v = self.0;
        let of = |v: f32, long: f32, far: f32| v.clamp(-far, long.max(0.0) + far);
        let (x, y) = (|v| of(v, b.w, fx), |v| of(v, b.h, fy));
        match v[0] <= v[2] && v[1] <= v[3] {
            true => Reach([x(v[0]), y(v[1]), x(v[2]), y(v[3])]),
            false => Reach::NONE,
        }
    }
    pub(crate) fn merge(&mut self, o: Reach, x: f32, y: f32) {
        if o.0[0] <= o.0[2] {
            self.add(o.0[0] + x, o.0[1] + y, o.0[2] + x, o.0[3] + y);
        }
    }
}

struct Open {
    id: u32,
    /// Next child to visit.
    child: u32,
    /// The stacking context for layers inside.
    context: u32,
    /// What is painted together with the box.
    ink: Reach,
    /// What can be scrolled to.
    scroll: Reach,
    /// The part of `scroll` from absolutely positioned boxes whose
    /// containing block is further out.
    escaped: Reach,
    /// Layers inside that belong to a stacking context further out.
    layers: Reach,
    /// Index of the box in `Tree::layers`.
    layer: u32,
    floats: bool,
    /// Children seen, and the first and the reach of the current chunk.
    kids: u32,
    first: u32,
    chunk: (f32, f32),
    /// Where the finished chunks start.
    chunks: usize,
    /// See `Tree::spread`.
    spread: f32,
}

/// Children in a chunk.
pub const CHUNK: u32 = 64;
/// Chunks and layers reach a bit further than the numbers say: glyphs may
/// stick out of their boxes.
pub const SLACK: f32 = 32.0;

impl Open {
    fn count(&mut self, id: u32, reach: Option<Reach>, done: &mut PageVec<Chunk>) {
        if self.kids.is_multiple_of(CHUNK) {
            if self.kids > 0 {
                done.push(self.current());
            }
            self.first = id;
            self.chunk = (f32::INFINITY, f32::NEG_INFINITY);
        }
        self.kids += 1;
        if let Some(Reach(r)) = reach {
            let c = &mut self.chunk;
            *c = (c.0.min(r[1] - SLACK), c.1.max(r[3] + SLACK));
        }
    }

    fn current(&self) -> Chunk {
        Chunk {
            first: self.first,
            top: self.chunk.0,
            bottom: self.chunk.1,
        }
    }
}

/// Fills `Tree::layers`, sets the flags for painting and returns the size of
/// the page. `again` if the tree has been through this before.
pub fn finish(t: &mut Tree, styles: &[Rc<ComputedStyle>], viewport: Size, again: bool) -> Size {
    let mut walk = start(t, styles, again);
    loop {
        if let Some((_, scroll)) = walk.step(t, styles, u32::MAX) {
            return end(t, styles, viewport, &scroll);
        }
    }
}

/// The first part of [`finish`]; next is the walk that this returns, and then
/// [`end`].
pub fn start(t: &mut Tree, styles: &[Rc<ComputedStyle>], again: bool) -> Walk {
    compact(t);
    if again {
        clear(t);
    }
    // The viewport itself scrolls: nothing is cut off at the root element.
    let root = root_box(t);
    if root != NONE {
        t.m(root).flags &= !CLIP;
    }
    Walk::new(t, styles, 0, true)
}

/// The box of the root element.
pub fn root_box(t: &Tree) -> u32 {
    let first = t.b(0).first;
    // With vertical lines there is a box in between.
    match first != NONE && t.b(0).kind == Kind::Flex {
        true => t.b(first).first,
        false => first,
    }
}

/// The last part of [`finish`]: what can be scrolled to is known.
pub fn end(t: &mut Tree, styles: &[Rc<ComputedStyle>], viewport: Size, scroll: &Reach) -> Size {
    match t.ordered {
        true => order_layers(t, styles),
        false => t.layers.sort_by_key(|l| (l.owner, l.z)),
    }
    t.indexes.sort_unstable_by_key(|i| i.0);
    t.scrollers.sort_unstable_by_key(|s| s.id);
    let clean = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1e7)
        } else {
            0.0
        }
    };
    // Pages whose lines follow each other to the left, or go up, begin at the
    // other end. All of it is moved to where coordinates are positive.
    let first = t.b(0).first;
    let (mut left, mut up) = (0.0, 0.0);
    let mut before = (0.0, 0.0);
    if first != NONE && t.b(0).kind == Kind::Flex {
        let b = *t.b(first);
        let at = ((viewport.width - b.w) / 2.0, (viewport.height - b.h) / 2.0);
        let mode = Turn::inside(&styles[b.style as usize]);
        if mode == Turn::RightLeft {
            left = clean(b.x - at.0 - scroll.0[0]);
        }
        if mode == Turn::Up {
            up = clean(b.y - at.1 - scroll.0[1]);
        }
        // It may have been moved by an earlier call.
        before = (b.x - at.0, b.y - at.1);
        let k = t.m(first);
        (k.x, k.y) = (at.0 + left, at.1 + up);
        // The initial containing block is there, too.
        for i in 0..t.tops.len() {
            let top = t.tops[i];
            for id in [top.behind, top.id].into_iter().filter(|id| *id != NONE) {
                let b = t.m(id);
                if styles[b.style as usize].layout.position == Position::Absolute {
                    (b.x, b.y) = (b.x + left, b.y + up);
                }
            }
        }
        let up = up - before.1;
        if up != 0.0 {
            // These are relative to the first box, but for its own.
            for l in t.layers.iter_mut().filter(|l| l.owner == 0) {
                (l.top, l.bottom) = (l.top + up, l.bottom + up);
            }
        }
    }
    Size::new(
        clean(viewport.width.max(scroll.0[2] - before.0) + left),
        clean(viewport.height.max(scroll.0[3] - before.1) + up),
    )
}

/// Forgets what an earlier run left.
fn clear(t: &mut Tree) {
    for b in &mut t.boxes {
        b.flags &= !(OVERFLOWS | FLOATS_IN);
        b.extra &= !(INDEXED | TALL_LINES | SPILLS);
    }
    t.layers.clear();
    t.chunks.clear();
    t.indexes.clear();
    t.scrollers.clear();
    (t.backdrop, t.blends, t.sticky) = (0.0, false, false);
    t.spread = 0.0;
}

/// Visits everything in a box and returns the reach of what is painted with
/// it and of what can be scrolled to. `record` stores what painting needs.
pub fn walk(t: &mut Tree, styles: &[Rc<ComputedStyle>], root: u32, record: bool) -> (Reach, Reach) {
    let mut walk = Walk::new(t, styles, root, record);
    loop {
        if let Some(out) = walk.step(t, styles, u32::MAX) {
            return out;
        }
    }
}

/// A visit to everything in a box that can be left and continued.
pub struct Walk {
    stack: Vec<Open>,
    chunks: PageVec<Chunk>,
    record: bool,
}

impl Walk {
    fn new(t: &Tree, styles: &[Rc<ComputedStyle>], root: u32, record: bool) -> Self {
        Walk {
            stack: vec![open(t, styles, root, root)],
            chunks: PageVec::new(),
            record,
        }
    }

    /// Goes on for some boxes. Returns the result of [`walk`] at the end.
    pub fn step(
        &mut self,
        t: &mut Tree,
        styles: &[Rc<ComputedStyle>],
        mut boxes: u32,
    ) -> Option<(Reach, Reach)> {
        let record = self.record;
        let Walk { stack, chunks, .. } = self;
        while let Some(top) = stack.last_mut() {
            if boxes == 0 {
                return None;
            }
            boxes -= 1;
            if top.child != NONE {
                let id = top.child;
                let context = top.context;
                let b = *t.b(id);
                top.child = b.next;
                if b.kind == Kind::Text {
                    top.count(id, None, chunks);
                    continue;
                }
                let st = &styles[b.style as usize];
                let mut inner = context;
                let mut layer = NONE;
                if b.has(LAYER) && record {
                    t.blends |= st.rare.mix_blend_mode != BlendMode::Normal;
                    t.sticky |= st.layout.position == Position::Sticky;
                    t.backdrop = t.backdrop.max(reach(&st.rare.backdrop_filter));
                    // The top layer; the order in the tree does the rest.
                    let z = match st.layout.overlay && context == 0 {
                        true => i32::MAX,
                        false => level(st, is_item(t, id)),
                    };
                    layer = push(
                        &mut t.layers,
                        Layer {
                            owner: context,
                            z,
                            id,
                            top: f32::NEG_INFINITY,
                            bottom: f32::INFINITY,
                        },
                    );
                    if stacks(st, is_item(t, id)) {
                        inner = id;
                    }
                }
                let mut next = open(t, styles, id, inner);
                (next.layer, next.chunks) = (layer, chunks.len());
                stack.push(next);
                continue;
            }
            let done = stack.pop()?;
            t.spread = t.spread.max(done.spread);
            if record && done.kids > CHUNK && !t.b(done.id).has(INLINE_KIDS) {
                let start = t.chunks.len() as u32;
                t.chunks.extend_from_slice(&chunks[done.chunks..]);
                push(&mut t.chunks, done.current());
                let end = t.chunks.len() as u32;
                t.indexes.push((done.id, start, end));
                t.m(done.id).extra |= INDEXED;
            }
            chunks.truncate(done.chunks);
            let b = *t.b(done.id);
            let st = &styles[b.style as usize];
            let (mut ink, mut scroll, mut escaped) = (done.ink, done.scroll, done.escaped);
            let holds = st.layout.position != Position::Static || st.holds_fixed();
            if holds || stack.is_empty() {
                scroll.merge(std::mem::replace(&mut escaped, Reach::NONE), 0.0, 0.0);
            }
            // The text in fields is always cut off.
            if b.has(CLIP) || b.kind == Kind::Control {
                if record && scrolls(st) && b.kind != Kind::Control {
                    let id = done.id;
                    let bars = gutter(t, id, st);
                    let [w, h, x, y] = crate::overflow::extent(t, styles, id, &scroll, bars, true);
                    t.scrollers.push(Scroller { id, w, h, x, y });
                }
                let (own, plain) = own_reach(&b, st);
                let inside = std::mem::replace(&mut ink, own);
                let around = std::mem::replace(&mut scroll, plain);
                if let Some(m) = crate::looks::shown(st) {
                    ink.merge(inside.within(&b, m.more), 0.0, 0.0);
                    if m.is_open() {
                        scroll.merge(around.within(&b, m.more), 0.0, 0.0);
                    }
                }
            }
            let i = ink.0;
            if !record {
                // Only looking.
            } else if i[0] < -0.5 || i[1] < -0.5 || i[2] > b.w + 0.5 || i[3] > b.h + 0.5 {
                t.m(done.id).flags |= OVERFLOWS;
            }
            let s = scroll.0;
            if record && (s[0] < -0.5 || s[1] < -0.5 || s[2] > b.w + 0.5 || s[3] > b.h + 0.5) {
                t.m(done.id).extra |= SPILLS;
            }
            if done.floats && record {
                t.m(done.id).flags |= FLOATS_IN;
            }
            let projected = if b.has(LAYER) && st.is_spatial() {
                crate::projection::project(t, styles, done.id, Point::new(0.0, 0.0))
                    .map(|f| f.bounds)
            } else {
                None
            };
            let mut layers = done.layers;
            if b.has(LAYER) && done.layer != NONE {
                let context = done.context == done.id;
                let mut all = ink;
                if context {
                    if !b.has(CLIP) {
                        all.merge(layers, 0.0, 0.0);
                    } else if let Some(m) = crate::looks::shown(st) {
                        all.merge(layers.within(&b, m.more), 0.0, 0.0);
                    }
                    layers = Reach::NONE;
                }
                if !st.rare.filter.is_empty() && all.0[0] <= all.0[2] {
                    let by = reach(&st.rare.filter);
                    let Reach(r) = all;
                    all.add(r[0] - by, r[1] - by, r[2] + by, r[3] + by);
                }
                if st.is_transformed() {
                    all = projected.unwrap_or_else(|| turned(all, st, &b));
                }
                // Those with anchors move without a layout, too.
                let owner = t.layers[done.layer as usize].owner;
                // So do the layers in them.
                let movers = &t.ties.movers;
                let mut at = done.id;
                let mut moves = false;
                while !movers.is_empty() && !moves && at != NONE && at != owner {
                    moves = movers.binary_search(&at).is_ok();
                    at = t.b(at).parent;
                }
                // Parent scrolling changes the perspective origin relative to the face.
                // Keep the finite projection above for computing scroll extents.
                let moving_eye = projected.is_some() && b.parent != NONE && {
                    let p = &styles[t.b(b.parent).style as usize];
                    scrolls(p) && p.extra().perspective.is_some()
                };
                if st.layout.position == Position::Fixed || moves || moving_eye {
                    all = Reach::ALL;
                }
                let (_, y) = t.offset_to(done.id, owner);
                let l = &mut t.layers[done.layer as usize];
                (l.top, l.bottom) = (all.0[1] + y - SLACK, all.0[3] + y + SLACK);
                if st.layout.position == Position::Sticky {
                    // Moves with the viewport.
                    all = Reach::ALL;
                }
                layers.merge(all, 0.0, 0.0);
            }
            if record && b.has(ATOMIC) && !b.has(LAYER) && t.b(done.id).has(OVERFLOWS | FLOATS_IN) {
                let block = t.frame_of(done.id);
                if block != NONE {
                    t.m(block).extra |= TALL_LINES;
                }
            }
            let Some(parent) = stack.last_mut() else {
                return Some((ink, scroll));
            };
            let alone = b.has(FLOAT | ATOMIC | CLIP | LAYER);
            parent.floats |= b.has(FLOAT) && !b.has(LAYER) || done.floats && !alone;
            let (x, y) = if b.kind == Kind::Inline {
                (0.0, 0.0)
            } else {
                (b.x, b.y)
            };
            parent.layers.merge(layers, x, y);
            let mut own = Reach::NONE;
            if !b.has(LAYER) {
                own.merge(ink, x, y);
                parent.ink.merge(own, 0.0, 0.0);
            }
            parent.count(done.id, Some(own), chunks);
            if st.is_transformed() && scroll.0[0] <= scroll.0[2] {
                scroll = turned(scroll, st, &b);
                if let Some(face) = projected {
                    scroll.merge(face, 0.0, 0.0);
                }
            }
            match st.layout.position {
                Position::Fixed => {}
                Position::Absolute => parent.escaped.merge(scroll, x, y),
                _ => parent.scroll.merge(scroll, x, y),
            }
            parent.escaped.merge(escaped, x, y);
        }
        Some((Reach::NONE, Reach::NONE))
    }
}

/// How far filters spread paint, in all directions.
pub fn reach(filters: &[FilterFunction]) -> f32 {
    // A little more than the painter does.
    let blur = |s: f32| if s > 0.0 { s * 3.0 + 3.0 } else { 0.0 };
    let one = |f: &FilterFunction| match *f {
        FilterFunction::Blur(s) => blur(s),
        FilterFunction::DropShadow { x, y, blur: s, .. } => blur(s) + x.abs().max(y.abs()),
        _ => 0.0,
    };
    filters.iter().map(one).sum::<f32>().min(5000.0)
}

/// Whether the content of a clipping box can be moved.
pub fn scrolls(st: &ComputedStyle) -> bool {
    use lean_style::Overflow::{Auto, Hidden, Scroll};
    let moves = |o| matches!(o, Auto | Hidden | Scroll);
    moves(st.layout.overflow_x) || moves(st.layout.overflow_y)
}

/// The room for the scrollbars of a box, between its border and its padding:
/// top, right, bottom, left.
#[inline]
pub fn gutter(t: &Tree, id: u32, st: &ComputedStyle) -> [f32; 4] {
    if t.bars == 0.0 {
        return [0.0; 4];
    }
    room_for_bars(t, id, st)
}

#[cold]
fn room_for_bars(t: &Tree, id: u32, st: &ComputedStyle) -> [f32; 4] {
    use lean_style::{Overflow, ScrollbarGutter, ScrollbarWidth};
    let mut out = [0.0; 4];
    let s = st.scroll();
    let bar = match s.scrollbar_width {
        ScrollbarWidth::Auto => t.bars,
        ScrollbarWidth::Thin => (t.bars / 2.0).round(),
        ScrollbarWidth::None => 0.0,
    };
    let b = t.b(id);
    // Vertical lines get none.
    let turned = Turn::around(st) != Turn::None || Turn::inside(st) != Turn::None;
    let blocks = matches!(b.kind, Kind::Block | Kind::Flex | Kind::Cell);
    if bar == 0.0 || !b.has(CLIP) || !scrolls(st) || turned || !blocks {
        return out;
    }
    if st.layout.overflow_y == Overflow::Scroll || s.scrollbar_gutter != ScrollbarGutter::Auto {
        out[1] = bar;
    }
    if s.scrollbar_gutter == ScrollbarGutter::BothEdges {
        out[3] = bar;
    }
    if st.layout.overflow_x == Overflow::Scroll {
        out[2] = bar;
    }
    out
}

/// The reach of a box after its transform.
pub(crate) fn turned(r: Reach, st: &ComputedStyle, b: &BoxRec) -> Reach {
    let v = r.0;
    if !v.iter().all(|v| v.is_finite()) {
        return if v[0] <= v[2] { Reach::ALL } else { r };
    }
    let m = transform(st, Rect::new(0.0, 0.0, b.w, b.h));
    let mut out = Reach::NONE;
    for (px, py) in [(v[0], v[1]), (v[2], v[1]), (v[0], v[3]), (v[2], v[3])] {
        let p = m.apply(Point::new(px, py));
        out.add(p.x, p.y, p.x, p.y);
    }
    out
}

/// Drops the lines of earlier attempts: flex and grid items and some table
/// cells are laid out more than once.
pub fn compact(t: &mut Tree) {
    let used: usize = t
        .ifcs
        .iter()
        .map(|i| (i.line_end - i.line_start) as usize)
        .sum();
    if used + used / 4 >= t.lines.len() {
        return;
    }
    let (mut lines, mut frags) = (PageVec::with_capacity(used), PageVec::new());
    for i in &mut t.ifcs {
        let old = i.line_start as usize..i.line_end as usize;
        i.line_start = lines.len() as u32;
        for l in t.lines.get(old).unwrap_or(&[]) {
            let start = frags.len() as u32;
            let old = l.frag_start as usize..l.frag_end as usize;
            frags.extend_from_slice(t.frags.get(old).unwrap_or(&[]));
            lines.push(Line {
                frag_start: start,
                frag_end: frags.len() as u32,
                ..*l
            });
        }
        i.line_end = lines.len() as u32;
    }
    (t.lines, t.frags) = (lines, frags);
}

/// How far a box itself reaches, with what is painted around it and without.
#[inline(always)]
fn own_reach(b: &BoxRec, st: &ComputedStyle) -> (Reach, Reach) {
    let mut r = Reach::NONE;
    if b.kind == Kind::Inline {
        return (r, r);
    }
    r.add(0.0, 0.0, b.w, b.h);
    let plain = Reach::scroll_border(b);
    for s in st.rare.box_shadow.iter().filter(|s| !s.inset) {
        let d = s.blur + s.spread.max(0.0);
        r.add(s.x - d, s.y - d, b.w + s.x + d, b.h + s.y + d);
    }
    if crate::border_image::has(st) {
        let o = crate::border_image::outset(st);
        r.add(-o[3], -o[0], b.w + o[1], b.h + o[2]);
    }
    let o = st.rare.outline_width + st.rare.outline_offset.max(0.0);
    if st.rare.outline_width > 0.0 {
        r.add(-o, -o, b.w + o, b.h + o);
    }
    if b.has(MARKER) {
        let size = st.text.font_size;
        // The first line may be flat, with the marker above the item.
        r.add(-4.0 * size, -size, b.w + 4.0 * size, b.h.max(size * 1.5));
    }
    (r, plain)
}

fn open(t: &Tree, styles: &[Rc<ComputedStyle>], id: u32, context: u32) -> Open {
    let b = t.b(id);
    let st = &styles[b.style as usize];
    let (mut ink, plain) = own_reach(b, st);
    // What a clipping box scrolls is its content only.
    let mut scroll = match b.has(CLIP) {
        true => Reach::NONE,
        false => plain,
    };
    let (mut spread, mut more, mut known) = (0.0f32, 0.0, (NONE, NONE));
    if b.has(INLINE_KIDS) {
        let cut = match t.cuts.is_empty() {
            true => None,
            false => t.cuts.get(&id).copied(),
        };
        for l in t.lines_of(id) {
            if let Some((from, to)) = cut {
                scroll.add(from, l.y, to, l.y + l.h);
            }
            for f in t.frags_of(l) {
                let k = t.b(f.id);
                let size = styles[k.style as usize].text.font_size;
                match f.kind {
                    FragKind::Text => {
                        let below = if t.turns { size } else { size * 0.4 };
                        // Most text of a box looks the same.
                        if (k.style, k.deco()) != known {
                            known = (k.style, k.deco());
                            more = crate::looks::reach(t, styles, k);
                            spread = spread.max(more);
                        }
                        let (left, right) = (f.x - more, f.x + f.w + more);
                        ink.add(left, f.y - size - more, right, f.y + below + more);
                        scroll.add(f.x, l.y, f.x + f.w, l.y + l.h);
                    }
                    FragKind::Box => {
                        let mut o = [0.0; 4];
                        let st = &styles[k.style as usize];
                        if crate::border_image::has(st) {
                            o = crate::border_image::outset(st);
                        }
                        ink.add(f.x - o[3], f.y - o[0], f.x + f.w + o[1], f.y + f.h + o[2]);
                    }
                    FragKind::Atom => {}
                }
            }
        }
    }
    Open {
        id,
        child: b.first,
        context,
        ink,
        scroll,
        escaped: Reach::NONE,
        layers: Reach::NONE,
        layer: NONE,
        floats: false,
        kids: 0,
        first: NONE,
        chunk: (f32::INFINITY, f32::NEG_INFINITY),
        chunks: 0,
        spread,
    }
}

/// Finds the background of the canvas: the root element's, or else the body's.
pub fn canvas(t: &mut Tree, styles: &[Rc<ComputedStyle>], root: u32, body: u32) -> Canvas {
    let dark = root != NONE
        && styles[t.b(root).style as usize]
            .fine()
            .color_scheme
            .used_dark();
    let base = if dark { 18 } else { 255 };
    for id in [root, body] {
        if id == NONE {
            continue;
        }
        let st = &styles[t.b(id).style as usize];
        let v = &st.visual;
        let c = color(v.background_color, st);
        if c.a > 0 || !v.background_image.is_empty() {
            let over = |v: u8| {
                let a = u32::from(c.a);
                ((u32::from(v) * a + u32::from(base) * (255 - a) + 127) / 255) as u8
            };
            return Canvas {
                dark,
                color: Color::rgb(over(c.r), over(c.g), over(c.b)),
                source: id,
            };
        }
    }
    Canvas {
        dark,
        color: Color::rgb(base, base, base),
        source: NONE,
    }
}
