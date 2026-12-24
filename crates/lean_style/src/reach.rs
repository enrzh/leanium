//! How far the transforms of an element can move it, whatever its animations
//! are doing: see [`StyleMap::reach`](crate::StyleMap::reach).
//!
//! Places are kept as points whose convex hull has everything in it. What is
//! the same all the time moves the points; what goes from here to there
//! makes them a box around all places in between.

use crate::interpolate::{identity, step, Blend, Op, Parts, Whole};
use crate::values::*;

/// From, to.
type Span = (f64, f64);

/// Where a box can be, in px from the top left corner that it has without
/// transforms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reach {
    /// The left edge.
    pub left: f32,
    /// The top edge.
    pub top: f32,
    /// The right edge.
    pub right: f32,
    /// The bottom edge.
    pub bottom: f32,
}

/// Further than this is not a bound.
const FAR: f64 = 1e7;
/// More points become a box.
const MAX_POINTS: usize = 32;
/// More ways than this are not followed.
pub(crate) const MAX_WAYS: usize = 256;

/// A step of a transform with everything it can be.
#[derive(Clone, Debug)]
enum Moves {
    Shift(Span, Span),
    Scale(Span, Span),
    /// In degrees.
    Turn(Span),
    /// Factors: how much of y goes to x, and of x to y.
    Shear(Span, Span),
    Matrix([f64; 6]),
}

/// The steps of a list of functions.
#[derive(Clone, Debug, Default)]
pub(crate) struct Way(Vec<Moves>);

fn hull(a: f64, b: f64) -> Span {
    (a.min(b), a.max(b))
}

fn join((a, b): Span, (c, d): Span) -> Span {
    (a.min(c), b.max(d))
}

fn add((a, b): Span, (c, d): Span) -> Span {
    (a + c, b + d)
}

fn times((a, b): Span, (c, d): Span) -> Span {
    join(hull(a * c, a * d), hull(b * c, b * d))
}

/// The factors for angles, which have no bound at a right one.
fn tangent((a, b): Span) -> Option<Span> {
    let half = |v: f64| ((v + 90.0) / 180.0).floor();
    let fits = half(a) == half(b) && a.is_finite() && b.is_finite();
    fits.then(|| (a.to_radians().tan(), b.to_radians().tan()))
}

/// One function of which there is only one.
fn fixed(op: &TransformOp, size: (f32, f32)) -> Option<Moves> {
    between(op, op, size)
}

/// All from one function to another of the same kind.
fn between(a: &TransformOp, b: &TransformOp, (w, h): (f32, f32)) -> Option<Moves> {
    use TransformOp::*;
    let span = |a: f32, b: f32| hull(f64::from(a), f64::from(b));
    Some(match (a, b) {
        (Translate(x, y), Translate(u, v)) => Moves::Shift(
            span(x.resolve(w), u.resolve(w)),
            span(y.resolve(h), v.resolve(h)),
        ),
        (Scale(x, y), Scale(u, v)) => Moves::Scale(span(*x, *u), span(*y, *v)),
        (Rotate(a), Rotate(b)) => Moves::Turn(span(*a, *b)),
        (Skew(x, y), Skew(u, v)) => Moves::Shear(tangent(span(*x, *u))?, tangent(span(*y, *v))?),
        (Matrix(a), Matrix(b)) if a == b => Moves::Matrix(a.map(f64::from)),
        _ => return None,
    })
}

impl Way {
    /// A list of functions as it is.
    pub fn at(list: &[TransformOp], size: (f32, f32)) -> Option<Way> {
        let all = list.iter().map(|op| fixed(op, size));
        all.collect::<Option<_>>().map(Way)
    }

    /// Everything between two lists, for a progress between those of `at`.
    /// `Some(None)` if there is nothing in between, so that the value jumps,
    /// and `None` if there is no bound.
    pub fn mix(
        a: &[TransformOp],
        b: &[TransformOp],
        at: Span,
        size: (f32, f32),
    ) -> Option<Option<Way>> {
        let by = |t| Blend {
            op: Op::Mix(t),
            current: Rgba::BLACK,
            oklab: false,
            keywords: false,
        };
        let mut out = Vec::new();
        for i in 0..a.len().max(b.len()) {
            let (x, y) = match (a.get(i), b.get(i)) {
                (Some(a), Some(b)) => (a.clone(), b.clone()),
                (Some(a), None) => (a.clone(), identity(a)),
                (None, Some(b)) => (identity(b), b.clone()),
                (None, None) => break,
            };
            let pair = step(by(0.5), &x, &y).is_some();
            let is_matrix = pair && x != y && matches!(x, TransformOp::Matrix(_));
            if is_matrix || !pair {
                // From the first two that do not fit it is about all the rest.
                let rest = |l: &[TransformOp]| Whole::of(l.get(i..).unwrap_or(&[]));
                let whole = match is_matrix {
                    true => (Whole::of(&[x]), Whole::of(&[y])),
                    false => (rest(a), rest(b)),
                };
                let (Some(x), Some(y)) = whole else {
                    return Some(None);
                };
                if !Way::parts(&x, &y, at, size, &mut out) {
                    return Some(None);
                }
                if is_matrix {
                    continue;
                }
                break;
            }
            let (from, to) = (step(by(at.0), &x, &y)?, step(by(at.1), &x, &y)?);
            out.push(between(&from, &to, size)?);
        }
        Some(Some(Way(out)))
    }

    /// Matrices change by their parts. False if they have none.
    fn parts(a: &Whole, b: &Whole, at: Span, size: (f32, f32), out: &mut Vec<Moves>) -> bool {
        let (Some(mut m), Some(n)) = (Parts::of(&a.matrix), Parts::of(&b.matrix)) else {
            return false;
        };
        m.near(&n);
        let on = |a: f64, b: f64| hull(a + (b - a) * at.0, a + (b - a) * at.1);
        let px = |a: &LengthPercentage, b: &LengthPercentage, basis: f32| {
            on(f64::from(a.resolve(basis)), f64::from(b.resolve(basis)))
        };
        out.push(Moves::Shift(px(&a.x, &b.x, size.0), px(&a.y, &b.y, size.1)));
        out.push(Moves::Turn(on(m.rotate, n.rotate)));
        out.push(Moves::Shear(on(m.skew, n.skew), (0.0, 0.0)));
        out.push(Moves::Scale(
            on(m.scale.0, n.scale.0),
            on(m.scale.1, n.scale.1),
        ));
        true
    }

    /// This and then another one, which is closer to the box.
    pub fn then(&self, next: &Way) -> Way {
        Way(self.0.iter().chain(&next.0).cloned().collect())
    }
}

/// Points around everywhere a corner can be, and whether that got lost.
#[derive(Clone, Debug)]
pub(crate) struct Points(Vec<(f64, f64)>, bool);

impl Points {
    pub fn of((w, h): (f32, f32)) -> Points {
        let (w, h) = (f64::from(w), f64::from(h));
        Points(vec![(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)], false)
    }

    fn bounds(&self) -> (Span, Span) {
        let none = (f64::INFINITY, f64::NEG_INFINITY);
        let all = self.0.iter();
        all.fold((none, none), |(x, y), p| {
            (join(x, (p.0, p.0)), join(y, (p.1, p.1)))
        })
    }

    fn set(&mut self, x: Span, y: Span) {
        self.0 = vec![(x.0, y.0), (x.1, y.0), (x.1, y.1), (x.0, y.1)];
    }

    fn step(&mut self, by: &Moves) {
        let one = |s: Span| s.0 == s.1;
        let (x, y) = self.bounds();
        let mut each = |f: &dyn Fn(f64, f64) -> (f64, f64)| {
            self.0.iter_mut().for_each(|p| *p = f(p.0, p.1));
        };
        match by {
            Moves::Matrix([a, b, c, d, e, f]) => {
                each(&|x, y| (a * x + c * y + e, b * x + d * y + f));
            }
            Moves::Shift(u, v) if one(*u) && one(*v) => each(&|x, y| (x + u.0, y + v.0)),
            Moves::Shift(u, v) => self.set(add(x, *u), add(y, *v)),
            Moves::Scale(u, v) if one(*u) && one(*v) => each(&|x, y| (x * u.0, y * v.0)),
            Moves::Scale(u, v) => self.set(times(x, *u), times(y, *v)),
            Moves::Shear(u, v) if one(*u) && one(*v) => {
                each(&|x, y| (x + u.0 * y, y + v.0 * x));
            }
            Moves::Shear(u, v) => self.set(add(x, times(y, *u)), add(y, times(x, *v))),
            Moves::Turn(a) if one(*a) => {
                let (sin, cos) = a.0.to_radians().sin_cos();
                each(&|x, y| (x * cos - y * sin, x * sin + y * cos));
            }
            Moves::Turn((from, to)) => {
                let none = (f64::INFINITY, f64::NEG_INFINITY);
                let (mut u, mut v) = (none, none);
                for (x, y) in &self.0 {
                    let (r, own) = (x.hypot(*y), y.atan2(*x).to_degrees());
                    let (a, b) = (own + from, own + to);
                    // Where it starts, where it ends, and every quarter that
                    // it comes by.
                    let quarter = (a / 90.0).ceil();
                    let quarters = (0..4).map(|i| (quarter + f64::from(i)) * 90.0);
                    for at in [a, b].into_iter().chain(quarters.filter(|q| *q <= b)) {
                        let (sin, cos) = at.to_radians().sin_cos();
                        u = join(u, (r * cos, r * cos));
                        v = join(v, (r * sin, r * sin));
                    }
                }
                self.set(u, v);
            }
        }
        // Numbers this large would soon be none.
        let near = |v: f64| v.abs() <= 1e30;
        self.1 |= !self.0.iter().all(|p| near(p.0) && near(p.1));
    }

    /// Everywhere these can get by one of some ways.
    pub fn by(&self, ways: &[Way]) -> Points {
        let mut out = Points(Vec::new(), self.1);
        for way in ways {
            let mut own = self.clone();
            way.0.iter().rev().for_each(|m| own.step(m));
            out.0.append(&mut own.0);
            out.1 |= own.1;
            if out.0.len() > MAX_POINTS {
                let (x, y) = out.bounds();
                out.set(x, y);
            }
        }
        out
    }

    /// Moves everything by a position, or back by it.
    pub fn shift(&mut self, (x, y): (Span, Span), back: bool) {
        let turn = |s: Span| if back { (-s.1, -s.0) } else { s };
        self.step(&Moves::Shift(turn(x), turn(y)));
    }

    pub fn reach(&self) -> Option<Reach> {
        let (x, y) = self.bounds();
        let near = |v: f64| v.abs() <= FAR;
        let all = [x.0, x.1, y.0, y.1].into_iter().all(near) && !self.1;
        all.then_some(Reach {
            left: x.0 as f32,
            top: y.0 as f32,
            right: x.1 as f32,
            bottom: y.1 as f32,
        })
    }
}
