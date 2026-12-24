//! `shape-outside` (CSS Shapes 1): what is next to a float follows a shape in
//! it instead of its margin box.
//!
//! Only lines do; other floats and boxes with a formatting context of their
//! own stay clear of the margin box. A shape becomes a stack of thin slices,
//! each as far from the side of the float as the shape reaches there.

use lean_paint::{Point, Rect};
use lean_style::{ClipPath, FloatBox, FloatShape};

use crate::engine::{finite, Edges, Engine};
use crate::paint_box::{inner_radii, radii, rounded};

/// The largest number of slices of one float; they are at least a pixel high.
const MOST: f32 = 256.0;
/// Corners of a polygon that are looked at.
const MOST_POINTS: usize = 1000;
/// How many places of the edge of `shape-margin` count, up and down.
const STEPS: i32 = 12;

/// From the first to the second place downwards, the shape reaches to the
/// third one.
pub type Slice = (f32, f32, f32);

enum Outline {
    /// Its corners clockwise from the top left.
    Rounded(Rect, [(f32, f32); 4]),
    Polygon(Vec<Point>),
}

impl Outline {
    /// The first and the last place downwards.
    fn range(&self) -> (f32, f32) {
        match self {
            Outline::Rounded(r, _) => (r.y, r.bottom()),
            Outline::Polygon(p) => p
                .iter()
                .fold((f32::INFINITY, f32::NEG_INFINITY), |(a, z), p| {
                    (a.min(p.y), z.max(p.y))
                }),
        }
    }

    /// How far it reaches to the right between two places, or to the left.
    fn reach(&self, from: f32, to: f32, right: bool) -> Option<f32> {
        match self {
            Outline::Rounded(r, corners) => {
                if to < r.y || from > r.bottom() || r.width <= 0.0 || r.height <= 0.0 {
                    return None;
                }
                let (top, low) = match right {
                    true => (corners[1], corners[2]),
                    false => (corners[0], corners[3]),
                };
                // How much is missing at a corner, from the distance to where
                // the round part begins.
                let cut = |c: (f32, f32), d: f32| match c.1 > 0.0 && d > 0.0 {
                    true => c.0 * (1.0 - (1.0 - (d / c.1).min(1.0).powi(2)).sqrt()),
                    false => 0.0,
                };
                let missing = cut(top, r.y + top.1 - to).max(cut(low, from - (r.bottom() - low.1)));
                Some(match right {
                    true => r.right() - missing,
                    false => r.x + missing,
                })
            }
            Outline::Polygon(points) => {
                let mut out: Option<f32> = None;
                let mut add = |x: f32| {
                    out = Some(match (out, right) {
                        (None, _) => x,
                        (Some(v), true) => v.max(x),
                        (Some(v), false) => v.min(x),
                    });
                };
                for (i, a) in points.iter().enumerate() {
                    let b = points[(i + 1) % points.len()];
                    if (from..=to).contains(&a.y) {
                        add(a.x);
                    }
                    for y in [from, to] {
                        if (a.y < y) != (b.y < y) {
                            add(a.x + (b.x - a.x) * ((y - a.y) / (b.y - a.y)));
                        }
                    }
                }
                out
            }
        }
    }

    /// The same with a margin around it.
    fn reach_with(&self, margin: f32, from: f32, to: f32, right: bool) -> Option<f32> {
        if margin <= 0.0 {
            return self.reach(from, to, right);
        }
        let side = if right { 1.0 } else { -1.0 };
        let all = (-STEPS..=STEPS).filter_map(|i| {
            let t = i as f32 / STEPS as f32;
            let out = margin * (1.0 - t * t).max(0.0).sqrt();
            let x = self.reach(from + t * margin, to + t * margin, right)?;
            Some(x + side * out)
        });
        all.reduce(|a, b| if right { a.max(b) } else { a.min(b) })
    }
}

/// The radius of a corner at the edge of the margin. A sharp one stays that,
/// and nearly sharp ones nearly.
fn grown(r: f32, by: f32) -> f32 {
    if r <= 0.0 {
        return 0.0;
    }
    if by <= 0.0 || r >= by {
        return (r + by).max(0.0);
    }
    r + by * (1.0 + (r / by - 1.0).powi(3))
}

impl Engine<'_> {
    /// The slices of the shape of a float whose margin box is `area`. `None`
    /// if all of that counts.
    pub fn float_shape(
        &self,
        id: u32,
        area: Rect,
        margin: [f32; 4],
        e: &Edges,
        left: bool,
    ) -> Option<Vec<Slice>> {
        let st = self.st(id);
        let shape = st.extra().shape_outside.as_deref()?;
        // Margins that are negative can take all of its place away, and more.
        if !(area.width > 0.0 && area.height > 0.0) {
            return None;
        }
        let border = Rect::new(
            area.x + margin[3],
            area.y + margin[0],
            (area.width - margin[1] - margin[3]).max(0.0),
            (area.height - margin[0] - margin[2]).max(0.0),
        );
        let inside = |by: [f32; 4]| {
            Rect::new(
                border.x + by[3],
                border.y + by[0],
                (border.width - by[1] - by[3]).max(0.0),
                (border.height - by[0] - by[2]).max(0.0),
            )
        };
        let content: [f32; 4] = std::array::from_fn(|i| e.border[i] + e.padding[i]);
        let place = |b: FloatBox| match b {
            FloatBox::MarginBox => (area, [0.0; 4]),
            FloatBox::BorderBox => (border, [0.0; 4]),
            FloatBox::PaddingBox => (inside(e.border), e.border),
            FloatBox::ContentBox => (inside(content), content),
        };
        let corners =
            |c: lean_paint::CornerRadii| [c.top_left, c.top_right, c.bottom_right, c.bottom_left];
        let outline = match shape {
            FloatShape::Box(b) => {
                let (r, by) = place(*b);
                let mut round = corners(inner_radii(radii(st, border), by));
                if *b == FloatBox::MarginBox {
                    // The sides to the left or right of each corner, and above
                    // or below.
                    let sides = [(3, 0), (1, 0), (1, 2), (3, 2)];
                    for (c, (x, y)) in round.iter_mut().zip(sides) {
                        *c = (grown(c.0, margin[x]), grown(c.1, margin[y]));
                    }
                }
                Outline::Rounded(r, round)
            }
            FloatShape::Shape(ClipPath::Polygon(points, _), b) => {
                let r = place(*b).0;
                let points = points.iter().take(MOST_POINTS).map(|(x, y)| {
                    let (x, y) = (finite(x.resolve(r.width)), finite(y.resolve(r.height)));
                    Point::new(r.x + x, r.y + y)
                });
                Outline::Polygon(points.collect())
            }
            FloatShape::Shape(s, b) => {
                let (area, round) = rounded(s, place(*b).0)?;
                Outline::Rounded(area, corners(round))
            }
            FloatShape::Image(_) => return None,
        };
        let margin = finite(st.extra().shape_margin.resolve(e.basis)).max(0.0);
        let (from, to) = outline.range();
        let (from, to) = (
            (from - margin).max(area.y),
            (to + margin).min(area.bottom()),
        );
        if !(to > from) {
            return Some(Vec::new());
        }
        let n = (to - from).ceil().clamp(1.0, MOST);
        let step = (to - from) / n;
        let mut out: Vec<Slice> = Vec::new();
        for i in 0..n as u32 {
            let a = from + i as f32 * step;
            let z = if i + 1 == n as u32 { to } else { a + step };
            let Some(x) = outline.reach_with(margin, a, z, left) else {
                continue;
            };
            let x = x.clamp(area.x, area.right());
            // Nothing of it is at the side of the float here.
            if x == if left { area.x } else { area.right() } {
                continue;
            }
            match out.last_mut() {
                Some(l) if l.1 == a && (l.2 - x).abs() < 0.01 => l.1 = z,
                _ => out.push((a, z, x)),
            }
        }
        Some(out)
    }
}
