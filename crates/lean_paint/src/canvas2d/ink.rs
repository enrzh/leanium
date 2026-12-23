//! What a canvas paints with: colours, gradients and patterns.

use super::types::{CanvasGradient, CanvasGradientKind};
use crate::canvas::{Pixel, Shade};
use crate::geometry::{Affine, Color};
use crate::images::Pixels;
use crate::shade::{Axis, ImageShade, Map, Period};
use std::rc::Rc;
use std::sync::Arc;

/// A resolved fill or stroke style.
#[derive(Clone)]
pub(super) enum Ink {
    Nothing,
    Solid(Color),
    Gradient(Rc<Gradient>),
    Pattern(Rc<Pattern>),
}

/// The nearest 8-bit colour.
pub(super) fn color(c: [f32; 4]) -> Color {
    // NaN becomes 0.
    let [r, g, b, a] = c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
    Color { r, g, b, a }
}

pub(super) struct Gradient {
    kind: CanvasGradientKind,
    stops: Vec<Stop>,
}

struct Stop {
    at: f32,
    /// 0 to 255, not premultiplied.
    color: [f32; 4],
    /// Change per unit up to the next stop.
    slope: [f32; 4],
}

pub(super) struct Pattern {
    pub pixels: Arc<Pixels>,
    pub repeat: [bool; 2],
    pub transform: Affine,
}

impl Gradient {
    /// `None` if it paints nothing.
    pub fn new(g: &CanvasGradient) -> Option<Self> {
        let (numbers, same) = match g.kind {
            CanvasGradientKind::Linear { from, to } => ([from, to].concat(), from == to),
            CanvasGradientKind::Radial { from, to } => ([from, to].concat(), from == to),
            CanvasGradientKind::Conic { angle, center } => {
                (vec![angle, center[0], center[1]], false)
            }
        };
        if same || g.stops.is_empty() || !numbers.iter().all(|n| n.is_finite()) {
            return None;
        }
        let mut stops: Vec<Stop> = Vec::with_capacity(g.stops.len());
        let mut last = 0.0f32;
        for (at, color) in &g.stops {
            last = last.max(if at.is_finite() { *at } else { 0.0 });
            stops.push(Stop {
                at: last,
                color: color.map(|v| v.max(0.0).min(1.0) * 255.0),
                slope: [0.0; 4],
            });
        }
        for i in 1..stops.len() {
            let width = stops[i].at - stops[i - 1].at;
            if width > 0.0 {
                let next = stops[i].color;
                let s = &mut stops[i - 1];
                s.slope = std::array::from_fn(|c| (next[c] - s.color[c]) / width);
            }
        }
        Some(Self {
            kind: g.kind,
            stops,
        })
    }
}

/// How the position along a gradient follows from the pixel.
enum Field {
    /// `t = x * a + y * b + c` over pixel centres.
    Linear(f64, f64, f64),
    Radial {
        map: Map,
        from: [f64; 3],
        /// Change from the first to the second circle.
        d: [f64; 3],
    },
    Conic {
        map: Map,
        center: [f64; 2],
        /// As a fraction of a turn.
        start: f64,
    },
}

/// Ink ready to fill pixels.
pub(super) enum InkShade<'a> {
    Solid(Pixel),
    Gradient(GradientShade<'a>),
    Pattern(ImageShade<'a>, u8),
}

pub(super) struct GradientShade<'a> {
    stops: &'a [Stop],
    field: Field,
    alpha: f32,
    /// The last stop used; a hint only.
    near: usize,
}

impl Ink {
    /// The ink under a transform, for pixels of the columns `l..r`. `None` if
    /// it paints nothing.
    pub fn shade(
        &self,
        ts: &Affine,
        alpha: f32,
        smooth: bool,
        (l, r): (i32, i32),
    ) -> Option<InkShade<'_>> {
        match self {
            Ink::Nothing => None,
            Ink::Solid(c) => {
                let c = c.fade(alpha);
                (c.a > 0).then(|| InkShade::Solid(c.premultiplied()))
            }
            Ink::Gradient(g) => {
                let map = Map::inverse(ts)?;
                let field = match g.kind {
                    CanvasGradientKind::Linear { from, to } => {
                        let [x, y] = from.map(f64::from);
                        let (dx, dy) = (f64::from(to[0]) - x, f64::from(to[1]) - y);
                        let len = dx * dx + dy * dy;
                        let (dx, dy) = (dx / len, dy / len);
                        let (a, b, c) = map.linear(dx, dy, -(x * dx + y * dy));
                        Field::Linear(a, b, c)
                    }
                    CanvasGradientKind::Radial { from, to } => {
                        let from = from.map(f64::from);
                        let d = std::array::from_fn(|i| f64::from(to[i]) - from[i]);
                        Field::Radial { map, from, d }
                    }
                    CanvasGradientKind::Conic { angle, center } => Field::Conic {
                        map,
                        center: center.map(f64::from),
                        start: f64::from(angle) / std::f64::consts::TAU,
                    },
                };
                Some(InkShade::Gradient(GradientShade {
                    stops: &g.stops,
                    field,
                    alpha,
                    near: 0,
                }))
            }
            Ink::Pattern(p) => {
                let ts = ts.concat(&p.transform);
                let alpha = (alpha * 255.0).round() as u8;
                let shade = pattern_shade(&p.pixels, p.repeat, &ts, smooth, (l, r))?;
                (alpha > 0).then_some(InkShade::Pattern(shade, alpha))
            }
        }
    }
}

fn pattern_shade<'a>(
    pixels: &'a Pixels,
    repeat: [bool; 2],
    ts: &Affine,
    smooth: bool,
    (l, r): (i32, i32),
) -> Option<ImageShade<'a>> {
    let view = pixels.view()?;
    let upright = ts.is_scale_translate();
    let axis = |have: u32, origin: f32, scale: f32, repeat: bool| {
        let (origin, scale) = match upright {
            true => (f64::from(origin), f64::from(scale)),
            false => (0.0, 1.0),
        };
        let size = f64::from(have) * scale;
        Axis {
            period: Period {
                origin,
                size,
                step: repeat.then_some(size),
            },
            start: 0.0,
            scale: 1.0 / scale,
            low: 0,
            high: have.max(1) - 1,
            smooth,
        }
    };
    let x = axis(pixels.width, ts.e, ts.a, repeat[0]);
    let y = axis(pixels.height, ts.f, ts.d, repeat[1]);
    if upright {
        return Some(ImageShade::upright(view, x, y, l, r));
    }
    Some(ImageShade::mapped(view, x, y, Map::inverse(ts)?))
}

impl GradientShade<'_> {
    fn color(&mut self, t: f64) -> Pixel {
        let t = t as f32;
        if t.is_nan() {
            return [0; 4];
        }
        let n = self.stops.len();
        // The last stop at or before `t`.
        let mut i = self.near;
        while i + 1 < n && self.stops[i + 1].at <= t {
            i += 1;
        }
        while i > 0 && self.stops[i].at > t {
            i -= 1;
        }
        self.near = i;
        let s = &self.stops[i];
        let d = if i + 1 == n { 0.0 } else { (t - s.at).max(0.0) };
        let c: [f32; 4] = std::array::from_fn(|c| s.color[c] + s.slope[c] * d);
        let a = c[3] * self.alpha;
        let part = |v: f32| (v * a * (1.0 / 255.0) + 0.5) as u8;
        [part(c[0]), part(c[1]), part(c[2]), (a + 0.5) as u8]
    }

    fn position(&self, x: i32, y: i32) -> f64 {
        match &self.field {
            Field::Linear(a, b, c) => (f64::from(x) + 0.5) * a + ((f64::from(y) + 0.5) * b + c),
            Field::Radial { map, from, d } => {
                // The largest t whose circle, with a radius not below zero,
                // goes through the point.
                let p = map.pixel(x, y);
                let (px, py) = (p.0 - from[0], p.1 - from[1]);
                let a = d[0] * d[0] + d[1] * d[1] - d[2] * d[2];
                let b = px * d[0] + py * d[1] + from[2] * d[2];
                let c = px * px + py * py - from[2] * from[2];
                let good = |t: f64| from[2] + t * d[2] >= 0.0;
                if a.abs() < 1e-9 {
                    let t = c / (2.0 * b);
                    return if t.is_finite() && good(t) {
                        t
                    } else {
                        f64::NAN
                    };
                }
                let root = (b * b - a * c).sqrt();
                let (t, u) = ((b + root) / a, (b - root) / a);
                let (high, low) = (t.max(u), t.min(u));
                match () {
                    _ if root.is_nan() => f64::NAN,
                    _ if good(high) => high,
                    _ if good(low) => low,
                    _ => f64::NAN,
                }
            }
            Field::Conic { map, center, start } => {
                let p = map.pixel(x, y);
                let turn = (p.1 - center[1]).atan2(p.0 - center[0]) / std::f64::consts::TAU;
                (turn - start).rem_euclid(1.0)
            }
        }
    }
}

impl Shade for InkShade<'_> {
    fn row(&mut self, x: i32, y: i32, out: &mut [Pixel]) {
        match self {
            InkShade::Solid(c) => out.fill(*c),
            InkShade::Gradient(g) => {
                if let Field::Linear(a, _, _) = g.field {
                    if a == 0.0 {
                        let c = g.color(g.position(x, y));
                        return out.fill(c);
                    }
                }
                for (x, px) in (x..).zip(out) {
                    *px = g.color(g.position(x, y));
                }
            }
            InkShade::Pattern(p, alpha) => {
                p.row(x, y, out);
                if *alpha < 255 {
                    for px in out {
                        *px = px.map(|v| crate::scan::mul(v, *alpha));
                    }
                }
            }
        }
    }

    fn solid(&self, _: i32) -> Option<Pixel> {
        match self {
            InkShade::Solid(c) => Some(*c),
            _ => None,
        }
    }
}
