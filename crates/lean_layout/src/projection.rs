//! Project a flat, solid face in its own coordinate system. The parent
//! perspective acts after the local transform and before the parent transform.
use std::rc::Rc;

use lean_paint::{ClipPath, Point, Rect};
use lean_style::{BlendMode, ComputedStyle, Position, TransformBox, Visibility};

use crate::boxes::{Kind, Tree, MARKER, NONE};
use crate::finish::Reach;
use crate::paint::Painter;
use crate::paint_box::{color, radii};
use crate::turn::{is_inner, Turn};

pub(crate) struct Face {
    points: Vec<Point>,
    pub(crate) bounds: Reach,
}

impl Face {
    pub(crate) fn seen(&self, rect: Rect, outer: lean_paint::Affine) -> Rect {
        let mut bounds = Reach::NONE;
        for p in &self.points {
            let at = outer.apply(Point::new(rect.x + p.x, rect.y + p.y));
            bounds.add(at.x, at.y, at.x, at.y);
        }
        let [x, y, right, bottom] = bounds.0;
        if [x, y, right - x, bottom - y].iter().all(|v| v.is_finite()) {
            Rect::new(x, y, right - x, bottom - y)
        } else {
            Rect::new(0.0, 0.0, 0.0, 0.0)
        }
    }
}

/// Determinant and the cofactor used to test backface visibility.
pub(crate) fn determinant(m: &[f64; 16]) -> (f64, f64) {
    let minor = |a: usize, b: usize, c: usize| {
        m[a] * (m[b + 1] * m[c + 3] - m[b + 3] * m[c + 1])
            - m[b] * (m[a + 1] * m[c + 3] - m[a + 3] * m[c + 1])
            + m[c] * (m[a + 1] * m[b + 3] - m[a + 3] * m[b + 1])
    };
    let z = minor(0, 4, 12);
    let det = m[2] * minor(4, 8, 12) - m[6] * minor(0, 8, 12) + m[10] * z - m[14] * minor(0, 4, 8);
    (det, z)
}

pub(crate) fn project(
    tree: &Tree,
    styles: &[Rc<ComputedStyle>],
    id: u32,
    scroll: Point,
) -> Option<Face> {
    let b = tree.b(id);
    let st = &styles[b.style as usize];
    let v = &st.visual;
    let r = &st.rare;
    if b.first != NONE
        || b.kind != Kind::Block
        || b.has(MARKER)
        || !st.is_spatial()
        || Turn::around(st) != Turn::None
        || is_inner(st)
        || matches!(st.layout.position, Position::Fixed | Position::Sticky)
        || matches!(
            st.extra().transform_box,
            TransformBox::ContentBox | TransformBox::FillBox
        )
        || !v.background_image.is_empty()
        || v.background_clip
            .iter()
            .any(|clip| *clip != lean_style::BackgroundBox::BorderBox)
        || crate::border_image::has(st)
        || !r.box_shadow.is_empty()
        || r.clip_path.is_some()
        || !r.mask_image.is_empty()
        || !r.filter.is_empty()
        || !r.backdrop_filter.is_empty()
        || r.mix_blend_mode != BlendMode::Normal
        || r.outline_width > 0.0 && r.outline_style != lean_style::BorderStyle::None
        || [
            v.border_top_width,
            v.border_bottom_width,
            v.border_left_width,
            v.border_right_width,
        ]
        .iter()
        .any(|w| *w > 0.0)
        || !radii(st, Rect::new(0.0, 0.0, b.w, b.h)).is_zero()
    {
        return None;
    }
    let m = st.matrix(b.w, b.h).map(f64::from);
    // None would fall back to affine painting and hit testing.
    let (det, _) = determinant(&m);
    if !det.is_finite() || det == 0.0 {
        return Some(Face {
            points: Vec::new(),
            bounds: Reach::NONE,
        });
    }
    let eye = (b.parent != NONE).then(|| tree.b(b.parent)).and_then(|p| {
        let s = &styles[p.style as usize];
        let d = s.extra().perspective?;
        let o = &s.extra().perspective_origin;
        Some((
            f64::from(o.x.resolve(p.w) - b.x + scroll.x),
            f64::from(o.y.resolve(p.h) - b.y + scroll.y),
            f64::from(d.max(1.0)),
        ))
    });
    // A flat affine matrix already paints this exactly.
    if eye.is_none() && m[3] == 0.0 && m[7] == 0.0 && m[15] == 1.0 && r.transform_origin.z == 0.0 {
        return None;
    }
    let o = &r.transform_origin;
    let (ox, oy, oz) = (
        f64::from(o.x.resolve(b.w)),
        f64::from(o.y.resolve(b.h)),
        f64::from(o.z),
    );
    let corner = |x: f32, y: f32| {
        let row = |i: usize| {
            m[i] * (f64::from(x) - ox) + m[i + 4] * (f64::from(y) - oy) - m[i + 8] * oz + m[i + 12]
        };
        let w = row(3);
        let (x, y) = (row(0) + ox * w, row(1) + oy * w);
        if let Some((ex, ey, d)) = eye {
            let by = (row(2) + oz * w) / d;
            [x - ex * by, y - ey * by, w - by]
        } else {
            [x, y, w]
        }
    };
    // Clip in homogeneous coordinates before dividing. A quad becomes at
    // most five vertices when one corner is behind the viewer.
    const NEAR: f64 = 1e-5;
    let mut points = Vec::with_capacity(5);
    let mut bounds = Reach::NONE;
    let mut add = |[x, y, w]: [f64; 3]| {
        let bounded = |v: f64| (v / w).clamp(-1e7, 1e7) as f32;
        let (x, y) = (bounded(x), bounded(y));
        if x.is_finite() && y.is_finite() {
            bounds.add(x, y, x, y);
            points.push(Point::new(x, y));
        }
    };
    let mut a = corner(0.0, b.h);
    for c in [corner(0.0, 0.0), corner(b.w, 0.0), corner(b.w, b.h), a] {
        if (a[2] >= NEAR) != (c[2] >= NEAR) {
            let t = (NEAR - a[2]) / (c[2] - a[2]);
            add([a[0] + t * (c[0] - a[0]), a[1] + t * (c[1] - a[1]), NEAR]);
        }
        if c[2] >= NEAR {
            add(c);
        }
        a = c;
    }
    Some(Face { points, bounds })
}

impl crate::LayoutResult {
    pub(crate) fn face(&self, id: u32) -> Option<Face> {
        let b = self.tree.b(id);
        let scroll = if b.parent != NONE && !self.scrolled.is_empty() {
            self.scroll_of(b.parent)
        } else {
            Point::new(0.0, 0.0)
        };
        project(&self.tree, &self.styles, id, scroll)
    }
}

impl Painter<'_> {
    pub(crate) fn projected(&mut self, id: u32, r: Rect) -> bool {
        let st = self.st(id);
        let Some(mut face) = self.r.face(id) else {
            return false;
        };
        if face.points.len() < 3 || st.text.visibility != Visibility::Visible {
            return true;
        }
        let [l, t, right, bottom] = face.bounds.0;
        let area = Rect::new(r.x + l, r.y + t, right - l, bottom - t);
        for p in &mut face.points {
            p.x += r.x;
            p.y += r.y;
        }
        let path = ClipPath::polygon(&face.points, false);
        if let Some(probe) = &self.probe {
            if path.contains(probe.point) {
                self.touch(id, area, None);
            }
        } else if id != self.r.canvas.source {
            let mut ink = color(st.visual.background_color, st);
            ink.a = (f32::from(ink.a) * st.rare.opacity).round() as u8;
            if ink.a > 0 {
                self.mark_layer(id, true);
                self.list.push_clip_path(path);
                self.list.fill_rect(area, ink);
                self.list.pop_clip();
                self.mark_layer(id, false);
            }
        }
        true
    }
}
