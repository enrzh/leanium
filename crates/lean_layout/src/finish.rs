//! What painting needs beyond positions: stacking contexts, the reach of
//! each box and the page's size and background.

use std::rc::Rc;

use lean_paint::{Affine, Color, Point, Rect};
use lean_style::{ComputedStyle, Position, TransformOp, ZIndex};

use crate::boxes::*;
use crate::paint_box::color;
use crate::Size;

/// The background behind the page.
#[derive(Clone, Copy, Debug)]
pub struct Canvas {
    /// Over white.
    pub color: Color,
    /// The box whose background covers the canvas instead of itself.
    pub source: u32,
}

/// Whether a box is the root of a stacking context.
pub fn stacks(st: &ComputedStyle, item: bool) -> bool {
    let positioned = st.layout.position != Position::Static;
    matches!(st.layout.position, Position::Fixed | Position::Sticky)
        || st.layout.z_index != ZIndex::Auto && (positioned || item)
        || st.rare.opacity < 1.0
        || !st.rare.transform.is_empty()
}

pub fn is_item(t: &Tree, id: u32) -> bool {
    let p = t.b(id).parent;
    p != NONE && matches!(t.b(p).kind, Kind::Flex | Kind::Grid)
}

/// The transform of a box whose border box is `r`.
pub fn transform(st: &ComputedStyle, r: Rect) -> Affine {
    let origin = &st.rare.transform_origin;
    let (ox, oy) = (
        r.x + origin.x.resolve(r.width),
        r.y + origin.y.resolve(r.height),
    );
    let mut m = Affine::translate(ox, oy);
    for op in st.rare.transform.iter() {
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
struct Reach([f32; 4]);

impl Reach {
    const NONE: Reach = Reach([
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    ]);
    fn add(&mut self, l: f32, t: f32, r: f32, b: f32) {
        let v = &mut self.0;
        *v = [v[0].min(l), v[1].min(t), v[2].max(r), v[3].max(b)];
    }
    fn merge(&mut self, o: Reach, x: f32, y: f32) {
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
    floats: bool,
}

/// Fills `Tree::layers`, sets the flags for painting and returns the size of
/// the page.
pub fn finish(t: &mut Tree, styles: &[Rc<ComputedStyle>], viewport: Size) -> Size {
    compact(t);
    // The viewport itself scrolls: nothing is cut off at the root element.
    let root = t.b(0).first;
    if root != NONE {
        t.m(root).flags &= !CLIP;
    }
    let mut stack = vec![open(t, styles, 0, 0)];
    let mut size = viewport;
    while let Some(top) = stack.last_mut() {
        if top.child != NONE {
            let id = top.child;
            let context = top.context;
            let b = *t.b(id);
            top.child = b.next;
            if b.kind == Kind::Text {
                continue;
            }
            let st = &styles[b.style as usize];
            let mut inner = context;
            if b.has(LAYER) {
                let z = match st.layout.z_index {
                    ZIndex::Index(z) if stacks(st, is_item(t, id)) => z,
                    _ => 0,
                };
                push(
                    &mut t.layers,
                    Layer {
                        owner: context,
                        z,
                        id,
                    },
                );
                if stacks(st, is_item(t, id)) {
                    inner = id;
                }
            }
            stack.push(open(t, styles, id, inner));
            continue;
        }
        let Some(done) = stack.pop() else { break };
        let b = *t.b(done.id);
        let st = &styles[b.style as usize];
        let (mut ink, mut scroll) = (done.ink, done.scroll);
        if b.has(CLIP) {
            ink = own_reach(&b, st, true);
            scroll = own_reach(&b, st, false);
        }
        let i = ink.0;
        if i[0] < -0.5 || i[1] < -0.5 || i[2] > b.w + 0.5 || i[3] > b.h + 0.5 {
            t.m(done.id).flags |= OVERFLOWS;
        }
        if done.floats {
            t.m(done.id).flags |= FLOATS_IN;
        }
        let Some(parent) = stack.last_mut() else {
            size.width = size.width.max(scroll.0[2]);
            size.height = size.height.max(scroll.0[3]);
            break;
        };
        let alone = b.has(FLOAT | ATOMIC | CLIP | LAYER);
        parent.floats |= b.has(FLOAT) && !b.has(LAYER) || done.floats && !alone;
        let (x, y) = if b.kind == Kind::Inline {
            (0.0, 0.0)
        } else {
            (b.x, b.y)
        };
        if !b.has(LAYER) {
            parent.ink.merge(ink, x, y);
        }
        if !st.rare.transform.is_empty() && scroll.0[0] <= scroll.0[2] {
            let v = scroll.0;
            let m = transform(st, Rect::new(0.0, 0.0, b.w, b.h));
            let mut out = Reach::NONE;
            for (px, py) in [(v[0], v[1]), (v[2], v[1]), (v[0], v[3]), (v[2], v[3])] {
                let p = m.apply(Point::new(px, py));
                out.add(p.x, p.y, p.x, p.y);
            }
            scroll = out;
        }
        if st.layout.position != Position::Fixed {
            parent.scroll.merge(scroll, x, y);
        }
    }
    t.layers.sort_by_key(|l| (l.owner, l.z));
    let clean = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1e7)
        } else {
            0.0
        }
    };
    Size::new(clean(size.width), clean(size.height))
}

/// Drops the lines of earlier attempts: flex and grid items and some table
/// cells are laid out more than once.
fn compact(t: &mut Tree) {
    let used: usize = t
        .ifcs
        .iter()
        .map(|i| (i.line_end - i.line_start) as usize)
        .sum();
    if used + used / 4 >= t.lines.len() {
        return;
    }
    let (mut lines, mut frags) = (Vec::with_capacity(used), Vec::new());
    for i in &mut t.ifcs {
        let old = i.line_start as usize..i.line_end as usize;
        i.line_start = lines.len() as u32;
        for l in &t.lines[old] {
            let start = frags.len() as u32;
            frags.extend_from_slice(&t.frags[l.frag_start as usize..l.frag_end as usize]);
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

fn own_reach(b: &BoxRec, st: &ComputedStyle, ink: bool) -> Reach {
    let mut r = Reach::NONE;
    if b.kind == Kind::Inline {
        return r;
    }
    r.add(0.0, 0.0, b.w, b.h);
    if ink {
        for s in st.rare.box_shadow.iter().filter(|s| !s.inset) {
            let d = s.blur + s.spread.max(0.0);
            r.add(s.x - d, s.y - d, b.w + s.x + d, b.h + s.y + d);
        }
        let o = st.rare.outline_width + st.rare.outline_offset.max(0.0);
        if st.rare.outline_width > 0.0 {
            r.add(-o, -o, b.w + o, b.h + o);
        }
        if b.has(MARKER) {
            let size = st.text.font_size;
            r.add(-4.0 * size, 0.0, b.w, b.h.max(size * 1.5));
        }
    }
    r
}

fn open(t: &Tree, styles: &[Rc<ComputedStyle>], id: u32, context: u32) -> Open {
    let b = t.b(id);
    let st = &styles[b.style as usize];
    let mut ink = own_reach(b, st, true);
    let mut scroll = own_reach(b, st, false);
    if b.has(INLINE_KIDS) {
        if let Some(ifc) = t.ifcs.get(b.aux as usize) {
            for l in &t.lines[ifc.line_start as usize..ifc.line_end as usize] {
                for f in &t.frags[l.frag_start as usize..l.frag_end as usize] {
                    let size = styles[t.b(f.id).style as usize].text.font_size;
                    match f.kind {
                        FragKind::Text => {
                            ink.add(f.x, f.y - size, f.x + f.w, f.y + size * 0.4);
                            scroll.add(f.x, l.y, f.x + f.w, l.y + l.h);
                        }
                        FragKind::Box => ink.add(f.x, f.y, f.x + f.w, f.y + f.h),
                        FragKind::Atom => {}
                    }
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
        floats: false,
    }
}

/// Finds the background of the canvas: the root element's, or else the body's.
pub fn canvas(t: &mut Tree, styles: &[Rc<ComputedStyle>], root: u32, body: u32) -> Canvas {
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
                ((u32::from(v) * a + 255 * (255 - a) + 127) / 255) as u8
            };
            return Canvas {
                color: Color::rgb(over(c.r), over(c.g), over(c.b)),
                source: id,
            };
        }
    }
    Canvas {
        color: Color::WHITE,
        source: NONE,
    }
}
