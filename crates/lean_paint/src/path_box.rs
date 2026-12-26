//! The box around an SVG path, for scripts that ask for it.

use crate::canvas2d::{CanvasPath, CanvasVerb};
use crate::geometry::Rect;

/// Where a curve between `p[0]` and the last point turns back, in one
/// direction.
fn turns(p: &[f32], mut at: impl FnMut(f32)) {
    let mut add = |t: f32| {
        if t > 0.0 && t < 1.0 {
            at(t);
        }
    };
    match *p {
        [a, b, c] => add((a - b) / (a - 2.0 * b + c)),
        [a, b, c, d] => {
            // The derivative is x t^2 + y t + z.
            let (x, y, z) = (d - a + 3.0 * (b - c), 2.0 * (a - 2.0 * b + c), b - a);
            if x.abs() < 1e-6 {
                add(-z / y);
                return;
            }
            let root = (y * y - 4.0 * x * z).sqrt();
            add((-y + root) / (2.0 * x));
            add((-y - root) / (2.0 * x));
        }
        _ => {}
    }
}

/// The point at `t` of a curve, in one direction.
fn at(p: &[f32], t: f32) -> f32 {
    let u = 1.0 - t;
    match *p {
        [a, b, c] => u * u * a + 2.0 * u * t * b + t * t * c,
        [a, b, c, d] => {
            u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d
        }
        _ => p.last().copied().unwrap_or(0.0),
    }
}

/// The smallest box around the data of an SVG path, without its line. `None`
/// if it has no points.
pub fn svg_path_bounds(data: &str) -> Option<Rect> {
    let (path, _) = CanvasPath::from_svg(data);
    let mut sides = [[f32::INFINITY, f32::NEG_INFINITY]; 2];
    let mut points = path.points.iter().copied();
    let (mut pen, mut start) = ([0.0f32; 2], [0.0f32; 2]);
    for verb in &path.verbs {
        let n = match verb {
            CanvasVerb::Move | CanvasVerb::Line => 1,
            CanvasVerb::Quad => 2,
            CanvasVerb::Cubic => 3,
            _ => 0,
        };
        // The point before it is the first one of the curve.
        let mut own = [pen; 4];
        for p in own.iter_mut().skip(1).take(n) {
            *p = points.next()?;
        }
        if n == 0 {
            pen = start;
            continue;
        }
        pen = own[n];
        if matches!(verb, CanvasVerb::Move) {
            start = pen;
        }
        for (axis, side) in sides.iter_mut().enumerate() {
            let line = own.map(|p| p[axis]);
            let mut add = |v: f32| *side = [side[0].min(v), side[1].max(v)];
            add(line[n]);
            turns(&line[..=n], |t| add(at(&line[..=n], t)));
        }
    }
    let [[l, r], [t, b]] = sides;
    (l <= r && t <= b).then(|| Rect::new(l, t, r - l, b - t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_of_paths() {
        for (data, want) in [
            ("M1 2h10v5z", Some([1.0, 2.0, 10.0, 5.0])),
            ("M0 0C0 30 30 30 30 0", Some([0.0, 0.0, 30.0, 22.5])),
            ("M0 0Q10 20 20 0", Some([0.0, 0.0, 20.0, 10.0])),
            ("M5 5a5 5 0 0 1 10 0", Some([5.0, 0.0, 10.0, 5.0])),
            ("M10 10l-3 -4", Some([7.0, 6.0, 3.0, 4.0])),
            ("", None),
            ("x", None),
        ] {
            let got = svg_path_bounds(data).map(|r| [r.x, r.y, r.width, r.height]);
            let same = match (got, want) {
                (Some(a), Some(b)) => a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.02),
                (a, b) => a.is_none() && b.is_none(),
            };
            assert!(same, "{data}: {got:?}");
        }
    }
}
