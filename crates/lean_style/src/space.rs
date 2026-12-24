//! Transforms in three dimensions (CSS Transforms 2).
//!
//! Most functions stay in the plane, and those that do not mostly end there:
//! without perspective only x and y are seen. So [`Transforms`] always has
//! what happens in the plane as [`TransformOp`]s, worked out once when the
//! value is computed, and the functions as they were only if there is depth.

use crate::interpolate::{identity, step, Blend, Op};
use crate::parse::{finite, to_lp};
use crate::serialize::{length, number};
use crate::values::*;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::rc::Rc;

/// A matrix by columns, as in `matrix3d()`.
pub type Matrix4 = [f32; 16];

/// A transform function that may leave the plane.
#[derive(Clone, Debug, PartialEq)]
pub enum SpaceOp {
    /// One that does not.
    Flat(TransformOp),
    /// To the right, down and towards the viewer.
    Translate(LengthPercentage, LengthPercentage, f32),
    /// Factors for x, y and z.
    Scale([f32; 3]),
    /// Around an axis, in degrees.
    Rotate([f32; 3], f32),
    /// `perspective()` with the distance in px; `None` is infinitely far.
    Perspective(Option<f32>),
    /// `matrix3d()`.
    Matrix(Rc<Matrix4>),
}

/// The value of `transform`, `translate`, `rotate` or `scale`. Dereferences to
/// what it does in the plane, which is exact unless there is a perspective.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Transforms(Option<Rc<Steps>>);

#[derive(Debug, PartialEq)]
struct Steps {
    flat: Box<[TransformOp]>,
    /// All functions if one of them needs depth, otherwise nothing.
    space: Box<[SpaceOp]>,
}

impl Transforms {
    /// `none`; does not allocate.
    pub const EMPTY: Transforms = Transforms(None);

    /// All functions if one of them leaves the plane, otherwise nothing.
    pub fn space(&self) -> &[SpaceOp] {
        self.0.as_ref().map_or(&[], |s| &s.space)
    }

    /// All functions as CSS.
    pub(crate) fn texts(&self) -> Vec<String> {
        match self.space() {
            [] => self.iter().map(crate::serialize::transform).collect(),
            all => all.iter().map(text).collect(),
        }
    }

    pub(crate) fn all(&self) -> Vec<SpaceOp> {
        match self.space() {
            [] => self.iter().cloned().map(SpaceOp::Flat).collect(),
            all => all.to_vec(),
        }
    }
}

impl Deref for Transforms {
    type Target = [TransformOp];
    fn deref(&self) -> &[TransformOp] {
        self.0.as_ref().map_or(&[], |s| &s.flat)
    }
}

impl From<Vec<TransformOp>> for Transforms {
    fn from(v: Vec<TransformOp>) -> Self {
        Transforms((!v.is_empty()).then(|| {
            Rc::new(Steps {
                flat: v.into(),
                space: Box::default(),
            })
        }))
    }
}

impl From<Vec<SpaceOp>> for Transforms {
    fn from(v: Vec<SpaceOp>) -> Self {
        let v: Vec<SpaceOp> = v.into_iter().map(simple).collect();
        let flat = |op: &SpaceOp| match op {
            SpaceOp::Flat(op) => Some(op.clone()),
            _ => None,
        };
        if let Some(all) = v.iter().map(flat).collect::<Option<Vec<_>>>() {
            return all.into();
        }
        let seen = Sized3::of(&v).and_then(|m| m.flat());
        // Sizes that need each other: what stays in the plane by itself.
        let seen = seen.unwrap_or_else(|| v.iter().filter_map(flat).collect());
        Transforms(Some(Rc::new(Steps {
            flat: match seen.is_empty() {
                // Still a transform, with all that comes with one.
                true => Box::new([TransformOp::Scale(1.0, 1.0)]),
                false => seen.into(),
            },
            space: v.into(),
        })))
    }
}

impl Field for Transforms {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.len().hash(h);
        self.iter().for_each(|v| v.feed(h));
        self.space().len().hash(h);
    }
    fn heap(&self) -> usize {
        match &self.0 {
            None => 0,
            Some(s) => 16 + size_of::<Steps>() + size_of_val(&*s.flat) + size_of_val(&*s.space),
        }
    }
}

/// The same without depth if it has none.
fn simple(op: SpaceOp) -> SpaceOp {
    use SpaceOp::*;
    match op {
        Translate(x, y, 0.0) => Flat(TransformOp::Translate(x, y)),
        Scale([x, y, 1.0]) => Flat(TransformOp::Scale(x, y)),
        Rotate([0.0, 0.0, z], a) if z > 0.0 => Flat(TransformOp::Rotate(a)),
        Rotate([0.0, 0.0, z], a) if z < 0.0 => Flat(TransformOp::Rotate(-a)),
        // No axis, no turn.
        Rotate([0.0, 0.0, _], _) => Flat(TransformOp::Rotate(0.0)),
        Matrix(m) => match in_plane(&m) {
            Some(m) => Flat(TransformOp::Matrix(m)),
            None => Matrix(m),
        },
        op => op,
    }
}

/// The six numbers of a matrix that leaves out z.
fn in_plane(m: &Matrix4) -> Option<[f32; 6]> {
    let rest = [2, 3, 6, 7, 8, 9, 11, 14];
    (rest.iter().all(|i| m[*i] == 0.0) && m[10] == 1.0 && m[15] == 1.0)
        .then(|| [m[0], m[1], m[4], m[5], m[12], m[13]])
}

/// One function as CSS.
fn text(op: &SpaceOp) -> String {
    let list = |v: &[f32]| v.iter().map(|v| number(*v)).collect::<Vec<_>>().join(", ");
    match op {
        SpaceOp::Flat(op) => crate::serialize::transform(op),
        SpaceOp::Translate(x, y, z) => {
            format!(
                "translate3d({}, {}, {}px)",
                length(x),
                length(y),
                number(*z)
            )
        }
        SpaceOp::Scale(v) => format!("scale3d({})", list(v)),
        SpaceOp::Rotate(v, a) => format!("rotate3d({}, {}deg)", list(v), number(*a)),
        SpaceOp::Perspective(None) => "perspective(none)".into(),
        SpaceOp::Perspective(Some(d)) => format!("perspective({}px)", number(*d)),
        SpaceOp::Matrix(m) => format!("matrix3d({})", list(&**m)),
    }
}

/// `translate`, `rotate` and `scale` as CSS, without their names.
pub(crate) fn plain_text(op: &SpaceOp) -> String {
    match op {
        SpaceOp::Translate(x, y, z) => {
            format!("{} {} {}px", length(x), length(y), number(*z))
        }
        SpaceOp::Scale([x, y, z]) => format!("{} {} {}", number(*x), number(*y), number(*z)),
        SpaceOp::Rotate(v, a) => {
            let axis = match v {
                [x, 0.0, 0.0] if *x > 0.0 => "x".into(),
                [0.0, y, 0.0] if *y > 0.0 => "y".into(),
                _ => v.map(number).join(" "),
            };
            format!("{axis} {}deg", number(*a))
        }
        op => text(op),
    }
}

// ----- matrices -----

type M = [f64; 16];
const ONE: M = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
];
const NIL: M = [0.0; 16];

fn times(a: &M, b: &M) -> M {
    std::array::from_fn(|i| (0..4).map(|k| a[k * 4 + i % 4] * b[i / 4 * 4 + k]).sum())
}

fn plus(a: &M, b: &M) -> M {
    std::array::from_fn(|i| a[i] + b[i])
}

fn moved(x: f64, y: f64, z: f64) -> M {
    let mut m = ONE;
    (m[12], m[13], m[14]) = (x, y, z);
    m
}

fn turned(q: [f64; 4]) -> M {
    let [x, y, z, w] = q;
    let mut m = ONE;
    m[0] = 1.0 - 2.0 * (y * y + z * z);
    m[1] = 2.0 * (x * y + z * w);
    m[2] = 2.0 * (x * z - y * w);
    m[4] = 2.0 * (x * y - z * w);
    m[5] = 1.0 - 2.0 * (x * x + z * z);
    m[6] = 2.0 * (y * z + x * w);
    m[8] = 2.0 * (x * z + y * w);
    m[9] = 2.0 * (y * z - x * w);
    m[10] = 1.0 - 2.0 * (x * x + y * y);
    m
}

/// An axis of length 1; `None` if it has no direction.
fn unit(v: [f32; 3]) -> Option<[f64; 3]> {
    let v = v.map(f64::from);
    let n = v[0].hypot(v[1]).hypot(v[2]);
    (n > 0.0 && n.is_finite()).then(|| v.map(|c| c / n))
}

/// The axis with a length of 1, as it is in what lies between two rotations.
fn even(v: [f32; 3]) -> [f32; 3] {
    unit(v).map_or(v, |u| u.map(|c| c as f32))
}

fn quaternion(axis: [f32; 3], degrees: f32) -> [f64; 4] {
    let Some([x, y, z]) = unit(axis) else {
        return [0.0, 0.0, 0.0, 1.0];
    };
    let (sin, cos) = (f64::from(degrees).to_radians() / 2.0).sin_cos();
    [x * sin, y * sin, z * sin, cos]
}

/// A matrix with what a percentage of the width and one of the height add.
pub(crate) struct Sized3 {
    px: M,
    w: M,
    h: M,
}

impl Sized3 {
    /// `None` for calculations with `min()` and the like, and where the
    /// sizes would have to be multiplied.
    pub fn of(list: &[SpaceOp]) -> Option<Sized3> {
        let mut all = Sized3 {
            px: ONE,
            w: NIL,
            h: NIL,
        };
        for op in list {
            let mut next = ONE;
            let (mut w, mut h) = (0.0, 0.0);
            match op {
                SpaceOp::Translate(x, y, z) => {
                    let (x, y) = (split(x)?, split(y)?);
                    next = moved(x.0, y.0, f64::from(*z));
                    (w, h) = (x.1, y.1);
                }
                SpaceOp::Flat(TransformOp::Translate(x, y)) => {
                    let (x, y) = (split(x)?, split(y)?);
                    next = moved(x.0, y.0, 0.0);
                    (w, h) = (x.1, y.1);
                }
                SpaceOp::Flat(op) => {
                    let [a, b, c, d, e, f] = plane(op);
                    (next[0], next[1], next[4], next[5]) = (a, b, c, d);
                    (next[12], next[13]) = (e, f);
                }
                SpaceOp::Scale(v) => {
                    let v = v.map(f64::from);
                    (next[0], next[5], next[10]) = (v[0], v[1], v[2]);
                }
                SpaceOp::Rotate(v, a) => next = turned(quaternion(*v, *a)),
                SpaceOp::Perspective(d) => {
                    // Closer than 1px counts as 1px.
                    next[11] = d.map_or(0.0, |d| -1.0 / f64::from(d.max(1.0)));
                }
                SpaceOp::Matrix(m) => next = m.map(f64::from),
            }
            let is_nil = |m: &M| m.iter().all(|v| *v == 0.0);
            let sized = |m: &M, at: usize, by: f64| {
                let mut own = NIL;
                own[at] = by;
                times(m, &own)
            };
            if w != 0.0 || h != 0.0 {
                let twice = [&all.w, &all.h]
                    .iter()
                    .any(|m| !is_nil(&sized(m, 12, w)) || !is_nil(&sized(m, 13, h)));
                if twice {
                    return None;
                }
            }
            all = Sized3 {
                w: plus(&times(&all.w, &next), &sized(&all.px, 12, w)),
                h: plus(&times(&all.h, &next), &sized(&all.px, 13, h)),
                px: times(&all.px, &next),
            };
        }
        let fine = |m: &M| m.iter().all(|v| v.is_finite());
        (fine(&all.px) && fine(&all.w) && fine(&all.h)).then_some(all)
    }

    /// The matrix for a box of this size.
    fn at(&self, w: f64, h: f64) -> M {
        std::array::from_fn(|i| self.px[i] + self.w[i] * w + self.h[i] * h)
    }

    /// Whether only the last column has sizes in it.
    fn sizes_only_move(&self) -> bool {
        let fixed = |m: &M| (0..16).all(|i| (12..15).contains(&i) || m[i] == 0.0);
        fixed(&self.w) && fixed(&self.h)
    }

    /// What is seen of the plane z = 0, leaving out any perspective.
    fn flat(&self) -> Option<Vec<TransformOp>> {
        let m = &self.px;
        let far = match m[15] {
            w if w.abs() > 1e-9 => w,
            _ => return None,
        };
        let v = |v: f64| finite((clean(v) / far) as f32);
        let mut out = Vec::new();
        let zero = LengthPercentage::ZERO;
        let on = |px: f64, percent: f64| {
            let (px, percent) = (v(px), v(percent));
            to_lp(CalcNode::Linear { px, percent })
        };
        let (x, y) = (on(m[12], self.w[12]), on(m[13], self.h[13]));
        if x != zero || y != zero {
            out.push(TransformOp::Translate(x, y));
        }
        // Percentages of the height that move to the side, and the other way
        // round, count along the other axis.
        let (x, y) = (on(0.0, self.w[13]), on(0.0, -self.h[12]));
        if x != zero || y != zero {
            out.push(TransformOp::Rotate(90.0));
            out.push(TransformOp::Translate(x, y));
            out.push(TransformOp::Rotate(-90.0));
        }
        let own = [v(m[0]), v(m[1]), v(m[4]), v(m[5]), 0.0, 0.0];
        match own {
            [1.0, 0.0, 0.0, 1.0, ..] => {}
            [x, 0.0, 0.0, y, ..] => out.push(TransformOp::Scale(x, y)),
            _ => out.push(TransformOp::Matrix(own)),
        }
        Some(out)
    }
}

/// Without the rests that sines and cosines leave.
fn clean(v: f64) -> f64 {
    match v.abs() < 1e-7 {
        true => 0.0,
        false => v,
    }
}

/// The length and the percentage of a sum of both.
pub(crate) fn split(l: &LengthPercentage) -> Option<(f64, f64)> {
    match l {
        LengthPercentage::Px(v) => Some((f64::from(*v), 0.0)),
        LengthPercentage::Percent(v) => Some((0.0, f64::from(*v))),
        LengthPercentage::Calc(n) => match **n {
            CalcNode::Linear { px, percent } => Some((f64::from(px), f64::from(percent))),
            _ => None,
        },
    }
}

/// The matrix of a function that is not a translation.
fn plane(op: &TransformOp) -> [f64; 6] {
    match op {
        TransformOp::Matrix(m) => m.map(f64::from),
        TransformOp::Translate(..) => [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        TransformOp::Scale(x, y) => [f64::from(*x), 0.0, 0.0, f64::from(*y), 0.0, 0.0],
        TransformOp::Rotate(a) => {
            let (sin, cos) = f64::from(*a).to_radians().sin_cos();
            [cos, sin, -sin, cos, 0.0, 0.0]
        }
        TransformOp::Skew(x, y) => {
            let tan = |v: f32| f64::from(v).to_radians().tan();
            [1.0, tan(*y), tan(*x), 1.0, 0.0, 0.0]
        }
    }
}

/// All transforms of a style together, for a box of this size, without the
/// origin.
pub(crate) fn matrix<'a>(all: impl Iterator<Item = &'a Transforms>, w: f32, h: f32) -> Matrix4 {
    let (w, h) = (f64::from(w), f64::from(h));
    let px = |l: &LengthPercentage, basis: f64| LengthPercentage::Px(l.resolve(basis as f32));
    let mut m = ONE;
    for op in all.flat_map(|t| t.all()) {
        let op = match &op {
            SpaceOp::Translate(x, y, z) => SpaceOp::Translate(px(x, w), px(y, h), *z),
            SpaceOp::Flat(TransformOp::Translate(x, y)) => {
                SpaceOp::Flat(TransformOp::Translate(px(x, w), px(y, h)))
            }
            _ => op,
        };
        if let Some(next) = Sized3::of(&[op]) {
            m = times(&m, &next.at(w, h));
        }
    }
    m.map(|v| finite(clean(v) as f32))
}

/// The value of `transform` as a matrix, as scripts see it.
pub(crate) fn matrix_text(t: &Transforms, w: f32, h: f32) -> String {
    if t.is_empty() {
        return "none".into();
    }
    let m = matrix(std::iter::once(t), w, h);
    let list = |v: &[f32]| v.iter().map(|v| number(*v)).collect::<Vec<_>>().join(", ");
    match in_plane(&m) {
        Some(m) => format!("matrix({})", list(&m)),
        None => format!("matrix3d({})", list(&m)),
    }
}

// ----- interpolation -----

fn nothing(like: &SpaceOp) -> SpaceOp {
    match like {
        SpaceOp::Flat(op) => SpaceOp::Flat(identity(op)),
        SpaceOp::Translate(..) => {
            SpaceOp::Translate(LengthPercentage::ZERO, LengthPercentage::ZERO, 0.0)
        }
        SpaceOp::Scale(_) => SpaceOp::Scale([1.0; 3]),
        SpaceOp::Rotate(axis, _) => SpaceOp::Rotate(*axis, 0.0),
        SpaceOp::Perspective(_) => SpaceOp::Perspective(None),
        SpaceOp::Matrix(_) => SpaceOp::Matrix(Rc::new(ONE.map(|v| v as f32))),
    }
}

/// The same function as the more general one of its kind.
fn deep(op: &SpaceOp) -> SpaceOp {
    match op {
        SpaceOp::Flat(TransformOp::Translate(x, y)) => {
            SpaceOp::Translate(x.clone(), y.clone(), 0.0)
        }
        SpaceOp::Flat(TransformOp::Scale(x, y)) => SpaceOp::Scale([*x, *y, 1.0]),
        SpaceOp::Flat(TransformOp::Rotate(a)) => SpaceOp::Rotate([0.0, 0.0, 1.0], *a),
        SpaceOp::Flat(TransformOp::Matrix(m)) => {
            let [a, b, c, d, e, f] = *m;
            let mut m = ONE.map(|v| v as f32);
            (m[0], m[1], m[4], m[5], m[12], m[13]) = (a, b, c, d, e, f);
            SpaceOp::Matrix(Rc::new(m))
        }
        op => op.clone(),
    }
}

/// Two functions of the same kind.
fn pair(by: Blend, a: &SpaceOp, b: &SpaceOp) -> Option<SpaceOp> {
    use SpaceOp::*;
    if let (Flat(a), Flat(b)) = (a, b) {
        return step(by, a, b).map(Flat);
    }
    Some(match (deep(a), deep(b)) {
        (Translate(x, y, z), Translate(u, v, w)) => {
            Translate(by.length(&x, &u)?, by.length(&y, &v)?, by.num(z, w))
        }
        (Scale(a), Scale(b)) => Scale(std::array::from_fn(|i| by.factor(a[i], b[i]))),
        (Rotate(v, a), Rotate(w, b)) => {
            // Without an angle, the axis does not matter.
            let axis = match (unit(v), unit(w)) {
                _ if b == 0.0 => Some(v),
                _ if a == 0.0 => Some(w),
                (Some(x), Some(y)) => {
                    let same = (0..3).all(|i| (x[i] - y[i]).abs() < 1e-6);
                    same.then_some(v)
                }
                _ => None,
            };
            match axis {
                Some(axis) => Rotate(even(axis), by.num(a, b)),
                // Whole turns do not matter to another axis.
                None if a % 360.0 == 0.0 => Rotate(even(w), by.num(0.0, b)),
                None if b % 360.0 == 0.0 => Rotate(even(v), by.num(a, 0.0)),
                None => {
                    let (a, b) = (quaternion(v, a), quaternion(w, b));
                    let [x, y, z, w] = blend_turns(by, a, b);
                    let sin = x.hypot(y).hypot(z);
                    let degrees = (2.0 * sin.atan2(w)).to_degrees();
                    match sin > 1e-9 {
                        true => Rotate([x, y, z].map(|c| (c / sin) as f32), degrees as f32),
                        false => Rotate([0.0, 0.0, 1.0], 0.0),
                    }
                }
            }
        }
        (Perspective(a), Perspective(b)) => {
            let near = |d: Option<f32>| d.map_or(0.0, |d| 1.0 / d.max(1.0));
            let v = by.num(near(a), near(b));
            Perspective((v > 0.0).then(|| finite(1.0 / v)))
        }
        (Matrix(a), Matrix(b)) => {
            let own = blend_matrices(by, &a.map(f64::from), &b.map(f64::from))?;
            Matrix(Rc::new(own.map(|v| finite(v as f32))))
        }
        _ => return None,
    })
}

/// `translate`, `rotate` or `scale`: at most one function.
pub(crate) fn single(by: Blend, a: &Transforms, b: &Transforms) -> Option<Transforms> {
    if a.space().is_empty() && b.space().is_empty() {
        let (a, b) = match (a.first(), b.first()) {
            (None, None) => return Some(Transforms::EMPTY),
            (Some(a), None) => (a.clone(), identity(a)),
            (None, Some(b)) => (identity(b), b.clone()),
            (Some(a), Some(b)) => (a.clone(), b.clone()),
        };
        return Some(vec![step(by, &a, &b)?].into());
    }
    let (x, y) = (a.all(), b.all());
    let (a, b) = match (x.first(), y.first()) {
        (None, None) => return Some(Transforms::EMPTY),
        (Some(a), None) => (a.clone(), nothing(a)),
        (None, Some(b)) => (nothing(b), b.clone()),
        (Some(a), Some(b)) => (a.clone(), b.clone()),
    };
    Some(vec![pair(by, &a, &b)?].into())
}

/// Lists of which at least one leaves the plane.
pub(crate) fn lists(by: Blend, a: &Transforms, b: &Transforms) -> Option<Transforms> {
    let (a, b) = (a.all(), b.all());
    if by.op == Op::Add {
        return Some([a, b].concat().into());
    }
    let mut out = Vec::new();
    for i in 0..a.len().max(b.len()) {
        let one = match (a.get(i), b.get(i)) {
            (Some(a), Some(b)) => pair(by, a, b),
            (Some(a), None) => pair(by, a, &nothing(a)),
            (None, Some(b)) => pair(by, &nothing(b), b),
            (None, None) => None,
        };
        let Some(op) = one else {
            let rest = |l: &[SpaceOp]| Sized3::of(l.get(i..).unwrap_or(&[]));
            out.extend(wholes(by, &rest(&a)?, &rest(&b)?)?);
            break;
        };
        out.push(op);
    }
    Some(out.into())
}

/// Two lists by what they do as a whole.
fn wholes(by: Blend, a: &Sized3, b: &Sized3) -> Option<Vec<SpaceOp>> {
    let matrix = |m: M| SpaceOp::Matrix(Rc::new(m.map(|v| finite(clean(v) as f32))));
    let is_nil = |m: &M| m.iter().all(|v| *v == 0.0);
    if [a, b].iter().all(|m| is_nil(&m.w) && is_nil(&m.h)) {
        return Some(vec![matrix(blend_matrices(by, &a.px, &b.px)?)]);
    }
    // The sizes have to stay in a translation of their own.
    let far = |m: &Sized3| m.px[3] != 0.0 || m.px[7] != 0.0 || m.px[11] != 0.0 || m.px[15] != 1.0;
    if far(a) || far(b) || !a.sizes_only_move() || !b.sizes_only_move() {
        return None;
    }
    let part = |m: &Sized3| {
        let small = |v: f64| v.abs() < 1e-6;
        let own = |px, percent| {
            let (px, percent) = (finite(px as f32), finite(percent as f32));
            to_lp(CalcNode::Linear { px, percent })
        };
        let fits = [m.w[13], m.w[14], m.h[12], m.h[14]].into_iter().all(small);
        let x = own(clean(m.px[12]), m.w[12]);
        let y = own(clean(m.px[13]), m.h[13]);
        let mut rest = m.px;
        (rest[12], rest[13], rest[14]) = (0.0, 0.0, 0.0);
        fits.then_some((x, y, m.px[14] as f32, rest))
    };
    let ((x, y, z, m), (u, v, w, n)) = (part(a)?, part(b)?);
    Some(vec![
        SpaceOp::Translate(by.length(&x, &u)?, by.length(&y, &v)?, by.num(z, w)),
        matrix(blend_matrices(by, &m, &n)?),
    ])
}

/// Between two turns along the great circle, or one after the other.
fn blend_turns(by: Blend, a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    let Op::Mix(t) = by.op else {
        let ([x, y, z, w], [u, v, s, r]) = (a, b);
        return [
            w * u + x * r + y * s - z * v,
            w * v - x * s + y * r + z * u,
            w * s + x * v - y * u + z * r,
            w * r - x * u - y * v - z * s,
        ];
    };
    let dot: f64 = (0..4).map(|i| a[i] * b[i]).sum();
    let dot = dot.clamp(-1.0, 1.0);
    if 1.0 - dot.abs() < 1e-12 {
        return a;
    }
    let angle = dot.acos();
    let w = (t * angle).sin() / (1.0 - dot * dot).sqrt();
    let v = (t * angle).cos() - dot * w;
    std::array::from_fn(|i| a[i] * v + b[i] * w)
}

/// A matrix taken apart.
#[derive(Clone, Copy)]
struct Parts3 {
    perspective: [f64; 4],
    translate: [f64; 3],
    turn: [f64; 4],
    /// xy, xz and yz.
    skew: [f64; 3],
    scale: [f64; 3],
}

fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

impl Parts3 {
    /// `None` if it squeezes space into a plane.
    fn of(m: &M) -> Option<Parts3> {
        if m[15].abs() < 1e-12 {
            return None;
        }
        let m = m.map(|v| v / m[15]);
        let column = |i: usize| [m[i * 4], m[i * 4 + 1], m[i * 4 + 2]];
        let mut c = [column(0), column(1), column(2)];
        let at = column(3);
        let det = dot3(c[0], cross(c[1], c[2]));
        if det.abs() < 1e-12 || !det.is_finite() {
            return None;
        }
        // The last row is the perspective times all that is linear.
        let rows = [cross(c[1], c[2]), cross(c[2], c[0]), cross(c[0], c[1])];
        let last = [m[3], m[7], m[11]];
        let p: [f64; 3] =
            std::array::from_fn(|i| (0..3).map(|k| last[k] * rows[k][i]).sum::<f64>() / det);
        let perspective = [p[0], p[1], p[2], 1.0 - dot3(p, at)];

        let less = |a: [f64; 3], b: [f64; 3], by: f64| [0, 1, 2].map(|i| a[i] - b[i] * by);
        let size = |v: [f64; 3]| dot3(v, v).sqrt();
        let mut scale = [size(c[0]), 0.0, 0.0];
        c[0] = c[0].map(|v| v / scale[0]);
        let mut xy = dot3(c[0], c[1]);
        c[1] = less(c[1], c[0], xy);
        scale[1] = size(c[1]);
        c[1] = c[1].map(|v| v / scale[1]);
        xy /= scale[1];
        let mut xz = dot3(c[0], c[2]);
        c[2] = less(c[2], c[0], xz);
        let mut yz = dot3(c[1], c[2]);
        c[2] = less(c[2], c[1], yz);
        scale[2] = size(c[2]);
        c[2] = c[2].map(|v| v / scale[2]);
        xz /= scale[2];
        yz /= scale[2];
        if dot3(c[0], cross(c[1], c[2])) < 0.0 {
            scale = scale.map(|v| -v);
            c = c.map(|v| v.map(|v| -v));
        }
        let [x, y, z] = c;
        let half = |v: f64| 0.5 * v.max(0.0).sqrt();
        let sign = |v: f64, by: f64| if by < 0.0 { -v } else { v };
        let mut turn = [
            sign(half(1.0 + x[0] - y[1] - z[2]), y[2] - z[1]),
            sign(half(1.0 - x[0] + y[1] - z[2]), z[0] - x[2]),
            sign(half(1.0 - x[0] - y[1] + z[2]), x[1] - y[0]),
            half(1.0 + x[0] + y[1] + z[2]),
        ];
        if turn[3] < 1e-7 {
            // Half a turn: the signs come from the axis itself.
            let (a, b) = match () {
                _ if turn[0].abs() > 1e-7 => (x[1], x[2]),
                _ => (1.0, y[2]),
            };
            turn = [
                turn[0].abs(),
                sign(turn[1].abs(), a),
                sign(turn[2].abs(), b),
                0.0,
            ];
        }
        let all = Parts3 {
            perspective,
            translate: at,
            turn,
            skew: [xy, xz, yz],
            scale,
        };
        let fine = all.scale.iter().chain(&all.skew).chain(&all.turn);
        fine.chain(&perspective)
            .all(|v| v.is_finite())
            .then_some(all)
    }

    fn matrix(&self) -> M {
        let mut m = ONE;
        for (i, v) in self.perspective.iter().enumerate() {
            m[i * 4 + 3] = *v;
        }
        let [x, y, z] = self.translate;
        m = times(&times(&m, &moved(x, y, z)), &turned(self.turn));
        let [xy, xz, yz] = self.skew;
        for (at, by) in [(9, yz), (8, xz), (4, xy)] {
            let mut skew = ONE;
            skew[at] = by;
            m = times(&m, &skew);
        }
        let mut scale = ONE;
        (scale[0], scale[5], scale[10]) = (self.scale[0], self.scale[1], self.scale[2]);
        times(&m, &scale)
    }
}

fn blend_matrices(by: Blend, a: &M, b: &M) -> Option<M> {
    let (x, y) = (Parts3::of(a)?, Parts3::of(b)?);
    if a == b && by.is_mix() {
        return Some(*a);
    }
    let (t, less) = match by.op {
        Op::Mix(t) => (Some(t), 0.0),
        _ => (None, 1.0),
    };
    let num = |a: f64, b: f64| t.map_or(a + b, |t| a + (b - a) * t);
    let one = |a: f64, b: f64| num(a, b) - less;
    let (p, q) = (x.perspective, y.perspective);
    let own = Parts3 {
        perspective: [
            num(p[0], q[0]),
            num(p[1], q[1]),
            num(p[2], q[2]),
            one(p[3], q[3]),
        ],
        translate: std::array::from_fn(|i| num(x.translate[i], y.translate[i])),
        turn: blend_turns(by, x.turn, y.turn),
        skew: std::array::from_fn(|i| num(x.skew[i], y.skew[i])),
        scale: std::array::from_fn(|i| one(x.scale[i], y.scale[i])),
    };
    let m = own.matrix();
    m.iter().all(|v| v.is_finite()).then_some(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrices_come_apart_and_together() {
        let ops = [
            SpaceOp::Perspective(Some(300.0)),
            SpaceOp::Rotate([1.0, 2.0, -0.5], 70.0),
            SpaceOp::Scale([-2.0, 0.5, 3.0]),
            SpaceOp::Flat(TransformOp::Skew(20.0, 0.0)),
            SpaceOp::Translate(LengthPercentage::Px(5.0), LengthPercentage::ZERO, 7.0),
            SpaceOp::Rotate([0.0, 1.0, 0.0], 180.0),
            SpaceOp::Rotate([0.0, 1.0, 1.0], 180.0),
        ];
        for n in 0..ops.len() {
            for list in [&ops[..=n], &ops[n..], &ops[n..=n]] {
                let m = Sized3::of(list).unwrap().px;
                let m = m.map(|v| v / m[15]);
                let back = Parts3::of(&m).unwrap().matrix();
                let near = m.iter().zip(back).all(|(a, b)| (a - b).abs() < 1e-6);
                assert!(near, "{list:?}\n{m:?}\n{back:?}");
            }
        }
        assert!(Parts3::of(&NIL).is_none());
    }
}
