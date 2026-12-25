//! The geometry of canvas paths: arcs, the syntax of SVG paths, and whether a
//! point is inside.

use std::f64::consts::{FRAC_PI_2, PI};

/// A 2D transform as `a b c d e f`: x' = a x + c y + e, y' = b x + d y + f.
pub(crate) type Matrix = [f64; 6];

pub(crate) const IDENTITY: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

type Point = [f64; 2];

pub(crate) fn apply(m: &Matrix, [x, y]: Point) -> Point {
    [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]]
}

/// `None` if the transform flattens everything.
pub(crate) fn invert(m: &Matrix) -> Option<Matrix> {
    let [a, b, c, d, e, f] = *m;
    let det = a * d - b * c;
    let k = 1.0 / det;
    if !k.is_finite() || !det.is_finite() {
        return None;
    }
    Some([
        d * k,
        -b * k,
        -c * k,
        a * k,
        (c * f - d * e) * k,
        (b * e - a * f) * k,
    ])
}

/// How the points of a [`CanvasPath`] belong together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PathVerb {
    /// Starts a part of the path; one point.
    Move,
    /// A line; one point.
    Line,
    /// A quadratic curve; its control point and end.
    Quad,
    /// A cubic curve; two control points and its end.
    Cubic,
    /// A line back to the start of the part; no points.
    Close,
}

/// A path of lines and curves, in the coordinates of the transform that is in
/// force where it is used. All points are finite.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CanvasPath {
    /// What to do in order. Starts with a `Move`, if not empty; after a
    /// `Close`, a new part starts at the same point unless a `Move` follows.
    pub verbs: Vec<PathVerb>,
    /// The points of all verbs, one after the other.
    pub points: Vec<[f32; 2]>,
}

impl CanvasPath {
    pub(crate) fn bytes(&self) -> usize {
        self.verbs.len() + self.points.len() * 8
    }
}

/// A path while it is made, in canvas pixels.
#[derive(Clone, Default)]
pub(crate) struct Outline {
    verbs: Vec<PathVerb>,
    points: Vec<Point>,
    start: Point,
}

/// The operations that make paths, with the numbers of the prelude.
pub(crate) mod op {
    pub const MOVE: u8 = 41;
    pub const LINE: u8 = 42;
    pub const QUAD: u8 = 43;
    pub const CUBIC: u8 = 44;
    pub const CLOSE: u8 = 45;
    pub const RECT: u8 = 46;
    pub const ARC: u8 = 47;
    pub const ELLIPSE: u8 = 48;
    pub const ARC_TO: u8 = 49;
    pub const ROUND_RECT: u8 = 50;
}

/// How many numbers follow an operation on paths.
pub(crate) fn path_arity(code: u8) -> Option<usize> {
    Some(match code {
        op::MOVE | op::LINE => 2,
        op::QUAD | op::RECT => 4,
        op::CUBIC | op::ARC => 6,
        op::CLOSE => 0,
        op::ELLIPSE => 8,
        op::ARC_TO => 5,
        op::ROUND_RECT => 12,
        _ => return None,
    })
}

impl Outline {
    pub fn clear(&mut self) {
        self.verbs.clear();
        self.points.clear();
        // One huge path does not keep its memory.
        self.verbs.shrink_to(1 << 12);
        self.points.shrink_to(1 << 12);
    }

    pub fn len(&self) -> usize {
        self.verbs.len()
    }

    fn last(&self) -> Option<Point> {
        if self.verbs.last() == Some(&PathVerb::Close) {
            return Some(self.start);
        }
        self.points.last().copied()
    }

    fn add(&mut self, verb: PathVerb, points: &[Point]) {
        // What is out of the range of the result is as good as infinite.
        let limit = f64::from(f32::MAX) / 4.0;
        if points.iter().flatten().any(|v| !(v.abs() <= limit)) {
            return;
        }
        let first = points.first().copied();
        if verb == PathVerb::Move {
            self.start = first.unwrap_or_default();
            if self.verbs.last() == Some(&PathVerb::Move) {
                self.points.pop();
                self.verbs.pop();
            }
        } else if self.verbs.is_empty() || self.verbs.last() == Some(&PathVerb::Close) {
            let at = self.last().or(first);
            let Some(at) = at else { return };
            self.start = at;
            self.verbs.push(PathVerb::Move);
            self.points.push(at);
        }
        self.verbs.push(verb);
        self.points.extend_from_slice(points);
    }

    fn close(&mut self) {
        if !matches!(self.verbs.last(), None | Some(PathVerb::Close)) {
            self.verbs.push(PathVerb::Close);
        }
    }

    /// Goes to a point: with a line, or starting there if there is no path.
    fn reach(&mut self, m: &Matrix, p: Point) {
        let p = apply(m, p);
        let verb = if self.verbs.is_empty() {
            PathVerb::Move
        } else {
            PathVerb::Line
        };
        self.add(verb, &[p]);
    }

    /// One operation; `n` are its numbers, which are finite.
    pub fn op(&mut self, m: &Matrix, code: u8, n: &[f64]) {
        let at = |i: usize| apply(m, [n[i], n[i + 1]]);
        match code {
            op::MOVE => self.add(PathVerb::Move, &[at(0)]),
            op::LINE => self.reach(m, [n[0], n[1]]),
            op::QUAD => self.add(PathVerb::Quad, &[at(0), at(2)]),
            op::CUBIC => self.add(PathVerb::Cubic, &[at(0), at(2), at(4)]),
            op::CLOSE => self.close(),
            op::RECT => {
                let (x, y, w, h) = (n[0], n[1], n[2], n[3]);
                self.add(PathVerb::Move, &[apply(m, [x, y])]);
                for p in [[x + w, y], [x + w, y + h], [x, y + h]] {
                    self.add(PathVerb::Line, &[apply(m, p)]);
                }
                self.close();
            }
            op::ARC => self.arc(
                m,
                [n[0], n[1]],
                [n[2], n[2]],
                0.0,
                (n[3], n[4]),
                n[5] != 0.0,
            ),
            op::ELLIPSE => self.arc(
                m,
                [n[0], n[1]],
                [n[2], n[3]],
                n[4],
                (n[5], n[6]),
                n[7] != 0.0,
            ),
            op::ARC_TO => self.arc_to(m, [n[0], n[1]], [n[2], n[3]], n[4]),
            op::ROUND_RECT => self.round_rect(m, n),
            _ => {}
        }
    }

    /// A list of operations, up to `max` parts; what cannot be read is left
    /// out.
    pub fn ops(&mut self, m: &Matrix, mut list: &[f64], max: usize) {
        while let Some((&code, rest)) = list.split_first().filter(|_| self.verbs.len() <= max) {
            let code = code as u8;
            let Some(count) = path_arity(code).filter(|&c| c <= rest.len()) else {
                return;
            };
            let (numbers, rest) = rest.split_at(count);
            if numbers.iter().all(|v| v.is_finite()) {
                self.op(m, code, numbers);
            }
            list = rest;
        }
    }

    fn arc(
        &mut self,
        m: &Matrix,
        center: Point,
        radii: [f64; 2],
        turn: f64,
        (from, to): (f64, f64),
        backwards: bool,
    ) {
        let full = 2.0 * PI;
        let mut sweep = if backwards { from - to } else { to - from };
        sweep = if sweep >= full {
            full
        } else {
            sweep.rem_euclid(full)
        };
        if backwards {
            sweep = -sweep;
        }
        let (sin, cos) = turn.sin_cos();
        let place = |x: f64, y: f64| {
            let (x, y) = (x * radii[0], y * radii[1]);
            [center[0] + x * cos - y * sin, center[1] + x * sin + y * cos]
        };
        // Large angles have lost what matters here already.
        let from = from.rem_euclid(full);
        let start = place(from.cos(), from.sin());
        let seen = apply(m, start);
        // A line that only makes up for rounding would spoil the joins.
        let near = |a: f64, b: f64| (a - b).abs() <= 1e-9 * (1.0 + a.abs());
        let there = self
            .last()
            .is_some_and(|l| near(l[0], seen[0]) && near(l[1], seen[1]));
        if !there || self.verbs.last() == Some(&PathVerb::Close) {
            self.reach(m, start);
        }
        let pieces = (sweep.abs() / FRAC_PI_2 - 1e-9).ceil().clamp(0.0, 4.0);
        if pieces == 0.0 {
            return;
        }
        let step = sweep / pieces;
        let k = 4.0 / 3.0 * (step / 4.0).tan();
        for i in 0..pieces as usize {
            let (s0, c0) = (from + step * i as f64).sin_cos();
            let (s1, c1) = (from + step * (i + 1) as f64).sin_cos();
            let points = [
                place(c0 - k * s0, s0 + k * c0),
                place(c1 + k * s1, s1 - k * c1),
                place(c1, s1),
            ];
            self.add(PathVerb::Cubic, &points.map(|p| apply(m, p)));
        }
    }

    fn arc_to(&mut self, m: &Matrix, p1: Point, p2: Point, r: f64) {
        let Some(last) = self.last() else {
            return self.reach(m, p1);
        };
        let Some(p0) = invert(m).map(|i| apply(&i, last)) else {
            return;
        };
        let unit = |a: Point, b: Point| {
            let d = [b[0] - a[0], b[1] - a[1]];
            let len = d[0].hypot(d[1]);
            (len > 0.0 && len.is_finite()).then(|| [d[0] / len, d[1] / len])
        };
        let (Some(u), Some(v)) = (unit(p1, p0), unit(p1, p2)) else {
            return self.reach(m, p1);
        };
        let cos = (u[0] * v[0] + u[1] * v[1]).clamp(-1.0, 1.0);
        let cross = u[0] * v[1] - u[1] * v[0];
        if r == 0.0 || cross.abs() < 1e-12 {
            return self.reach(m, p1);
        }
        let half = cos.acos() / 2.0;
        let (along, away) = (r / half.tan(), r / half.sin());
        let start = [p1[0] + u[0] * along, p1[1] + u[1] * along];
        let end = [p1[0] + v[0] * along, p1[1] + v[1] * along];
        let middle = unit([0.0, 0.0], [u[0] + v[0], u[1] + v[1]]);
        let Some(middle) = middle else {
            return self.reach(m, p1);
        };
        let center = [p1[0] + middle[0] * away, p1[1] + middle[1] * away];
        let angle = |p: Point| (p[1] - center[1]).atan2(p[0] - center[0]);
        self.arc(
            m,
            center,
            [r, r],
            0.0,
            (angle(start), angle(end)),
            cross > 0.0,
        );
    }

    /// x, y, width, height and the radii of the corners from the top left one
    /// clockwise, x and y of each.
    fn round_rect(&mut self, m: &Matrix, n: &[f64]) {
        let (x, y, w, h) = (n[0], n[1], n[2], n[3]);
        let mut r: Vec<Point> = n[4..12].chunks_exact(2).map(|c| [c[0], c[1]]).collect();
        // With a negative size, the corners change places.
        if w < 0.0 {
            r = vec![r[1], r[0], r[3], r[2]];
        }
        if h < 0.0 {
            r = vec![r[3], r[2], r[1], r[0]];
        }
        let (x, y, w, h) = (x + w.min(0.0), y + h.min(0.0), w.abs(), h.abs());
        let sums = [
            (w, r[0][0] + r[1][0]),
            (h, r[1][1] + r[2][1]),
            (w, r[2][0] + r[3][0]),
            (h, r[3][1] + r[0][1]),
        ];
        let fit = sums
            .iter()
            .filter(|s| s.1 > s.0)
            .fold(1.0f64, |fit, s| fit.min(s.0 / s.1));
        for r in r.iter_mut().flatten() {
            *r *= fit;
        }
        let k = 1.0 - 0.552_284_749_830_793_6;
        // Each corner with the directions in which the outline comes and goes.
        let corners = [
            ([x + w, y], [-1.0, 0.0], [0.0, 1.0], r[1]),
            ([x + w, y + h], [0.0, -1.0], [-1.0, 0.0], r[2]),
            ([x, y + h], [1.0, 0.0], [0.0, -1.0], r[3]),
            ([x, y], [0.0, 1.0], [1.0, 0.0], r[0]),
        ];
        self.add(PathVerb::Move, &[apply(m, [x + r[0][0], y])]);
        for (at, before, after, radii) in corners {
            let off = |d: Point, k: f64| {
                apply(
                    m,
                    [at[0] + d[0] * radii[0] * k, at[1] + d[1] * radii[1] * k],
                )
            };
            self.add(PathVerb::Line, &[off(before, 1.0)]);
            if radii[0] > 0.0 && radii[1] > 0.0 {
                self.add(
                    PathVerb::Cubic,
                    &[off(before, k), off(after, k), off(after, 1.0)],
                );
            }
        }
        self.close();
        self.add(PathVerb::Move, &[apply(m, [x, y])]);
    }

    /// The path in the coordinates of `m`; `None` if there are none, or if it
    /// is empty.
    pub fn seen_from(&self, m: &Matrix) -> Option<CanvasPath> {
        if self.verbs.is_empty() {
            return None;
        }
        let convert = |p: Point| [p[0] as f32, p[1] as f32];
        let points: Vec<[f32; 2]> = if *m == IDENTITY {
            self.points.iter().map(|&p| convert(p)).collect()
        } else {
            let back = invert(m)?;
            self.points
                .iter()
                .map(|&p| convert(apply(&back, p)))
                .collect()
        };
        let finite = points.iter().flatten().all(|v| v.is_finite());
        finite.then(|| CanvasPath {
            verbs: self.verbs.clone(),
            points,
        })
    }

    /// The path as a list of operations.
    pub fn to_ops(&self) -> Vec<f64> {
        let mut out = Vec::with_capacity(self.verbs.len() + self.points.len() * 2);
        let mut points = self.points.iter();
        for verb in &self.verbs {
            let (code, count) = match verb {
                PathVerb::Move => (op::MOVE, 1),
                PathVerb::Line => (op::LINE, 1),
                PathVerb::Quad => (op::QUAD, 2),
                PathVerb::Cubic => (op::CUBIC, 3),
                PathVerb::Close => (op::CLOSE, 0),
            };
            out.push(code.into());
            out.extend(points.by_ref().take(count).flatten());
        }
        out
    }

    /// Calls `f` with the lines the path comes close to, and whether each only
    /// closes a part that script left open.
    fn lines(&self, m: Option<&Matrix>, mut f: impl FnMut(Point, Point, bool)) {
        let mut points = self.points.iter().map(|&p| m.map_or(p, |m| apply(m, p)));
        let mut next = || points.next().unwrap_or_default();
        let (mut start, mut at) = ([0.0; 2], [0.0; 2]);
        for verb in &self.verbs {
            let (from, curve) = match verb {
                PathVerb::Move => {
                    if at != start {
                        f(at, start, true);
                    }
                    start = next();
                    at = start;
                    continue;
                }
                PathVerb::Close => {
                    f(at, start, false);
                    at = start;
                    continue;
                }
                PathVerb::Line => {
                    let to = next();
                    f(at, to, false);
                    at = to;
                    continue;
                }
                PathVerb::Quad => {
                    let (c, to) = (next(), next());
                    let mix = |a: Point, b: Point| {
                        [
                            a[0] + (b[0] - a[0]) * 2.0 / 3.0,
                            a[1] + (b[1] - a[1]) * 2.0 / 3.0,
                        ]
                    };
                    (at, [mix(at, c), mix(to, c), to])
                }
                PathVerb::Cubic => (at, [next(), next(), next()]),
            };
            const STEPS: usize = 24;
            for i in 1..=STEPS {
                let t = i as f64 / STEPS as f64;
                let s = 1.0 - t;
                let (a, b, c, d) = (s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t);
                let on =
                    |k: usize| from[k] * a + curve[0][k] * b + curve[1][k] * c + curve[2][k] * d;
                let to = [on(0), on(1)];
                f(at, to, false);
                at = to;
            }
        }
        if at != start {
            f(at, start, true);
        }
    }

    /// Whether filling the path would cover a point in canvas pixels. Points on
    /// the outline are inside.
    pub fn covers(&self, p: Point, even_odd: bool) -> bool {
        let (mut winding, mut edge) = (0i64, false);
        self.lines(None, |a, b, _| {
            edge |= distance(p, a, b) < 1e-6;
            if (a[1] <= p[1]) != (b[1] <= p[1]) {
                let x = a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
                if x > p[0] {
                    winding += if b[1] > a[1] { 1 } else { -1 };
                }
            }
        });
        edge || if even_odd {
            winding % 2 != 0
        } else {
            winding != 0
        }
    }

    /// Whether stroking it with a round pen of this width would.
    pub fn stroke_covers(&self, m: &Matrix, p: Point, width: f64) -> bool {
        let Some(back) = invert(m) else { return false };
        let p = apply(&back, p);
        let mut hit = false;
        self.lines(Some(&back), |a, b, implied| {
            hit |= !implied && distance(p, a, b) <= width / 2.0;
        });
        hit
    }
}

/// From a point to a line between two others.
fn distance(p: Point, a: Point, b: Point) -> f64 {
    let d = [b[0] - a[0], b[1] - a[1]];
    let len = d[0] * d[0] + d[1] * d[1];
    let t = if len > 0.0 {
        (((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1]) / len).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (a[0] + t * d[0] - p[0]).hypot(a[1] + t * d[1] - p[1])
}

// ----- the syntax of SVG paths -----

struct Numbers<'a> {
    text: &'a [u8],
    at: usize,
}

impl Numbers<'_> {
    fn space(&mut self) {
        while self
            .text
            .get(self.at)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b',')
        {
            self.at += 1;
        }
    }

    fn digits(&mut self) -> bool {
        let start = self.at;
        while self.text.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
        self.at > start
    }

    fn number(&mut self) -> Option<f64> {
        self.space();
        let start = self.at;
        if matches!(self.text.get(self.at), Some(b'+' | b'-')) {
            self.at += 1;
        }
        let mut any = self.digits();
        if self.text.get(self.at) == Some(&b'.') {
            self.at += 1;
            any |= self.digits();
        }
        if !any {
            self.at = start;
            return None;
        }
        if matches!(self.text.get(self.at), Some(b'e' | b'E')) {
            let before = self.at;
            self.at += 1;
            if matches!(self.text.get(self.at), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if !self.digits() {
                self.at = before;
            }
        }
        let text = std::str::from_utf8(&self.text[start..self.at]).ok()?;
        text.parse().ok().filter(|v: &f64| v.is_finite())
    }

    /// The flags of an arc need no space after them.
    fn flag(&mut self) -> Option<f64> {
        self.space();
        let flag = match self.text.get(self.at)? {
            b'0' => 0.0,
            b'1' => 1.0,
            _ => return None,
        };
        self.at += 1;
        Some(flag)
    }
}

/// Parts of an SVG path that are read; as many as a canvas takes by default.
const MAX_PARTS: usize = 1 << 20;

/// Reads the `d` of an SVG path, up to the first error or [`MAX_PARTS`]: a part
/// takes many times the memory of its text.
pub(crate) fn from_svg(text: &str) -> Outline {
    let mut out = Outline::default();
    let mut n = Numbers {
        text: text.as_bytes(),
        at: 0,
    };
    let (mut at, mut start): (Point, Point) = ([0.0; 2], [0.0; 2]);
    // The last control point, for the smooth curves, by kind of curve.
    let (mut cubic, mut quad): (Option<Point>, Option<Point>) = (None, None);
    let mut command = 0u8;
    loop {
        n.space();
        if out.verbs.len() > MAX_PARTS {
            break;
        }
        let Some(&b) = n.text.get(n.at) else { break };
        let fresh = b.is_ascii_alphabetic();
        if fresh {
            command = b;
            n.at += 1;
        } else {
            // Further numbers repeat the command; those of a move draw lines.
            command = match command {
                b'M' => b'L',
                b'm' => b'l',
                0 | b'Z' | b'z' => break,
                other => other,
            };
        }
        let kind = command.to_ascii_uppercase();
        if out.verbs.is_empty() && kind != b'M' {
            break;
        }
        let count = match kind {
            b'M' | b'L' | b'T' => 2,
            b'H' | b'V' => 1,
            b'C' => 6,
            b'S' | b'Q' => 4,
            b'A' => 7,
            b'Z' => 0,
            _ => break,
        };
        let mut v = [0.0; 7];
        let complete = (0..count).all(|i| {
            let value = if kind == b'A' && (i == 3 || i == 4) {
                n.flag()
            } else {
                n.number()
            };
            v[i] = value.unwrap_or(0.0);
            value.is_some()
        });
        if !complete {
            break;
        }
        let base = if command.is_ascii_lowercase() {
            at
        } else {
            [0.0; 2]
        };
        let p = |i: usize| [v[i] + base[0], v[i + 1] + base[1]];
        let (was_cubic, was_quad) = (cubic.take(), quad.take());
        let mirror = |c: Option<Point>| c.map_or(at, |c| [2.0 * at[0] - c[0], 2.0 * at[1] - c[1]]);
        let before = at;
        match kind {
            b'M' => {
                at = p(0);
                start = at;
                out.add(PathVerb::Move, &[at]);
            }
            b'L' => at = p(0),
            b'H' => at[0] = v[0] + base[0],
            b'V' => at[1] = v[0] + base[1],
            b'C' => {
                at = p(4);
                cubic = Some(p(2));
                out.add(PathVerb::Cubic, &[p(0), p(2), at]);
            }
            b'S' => {
                let first = mirror(was_cubic);
                at = p(2);
                cubic = Some(p(0));
                out.add(PathVerb::Cubic, &[first, p(0), at]);
            }
            b'Q' => {
                at = p(2);
                quad = Some(p(0));
                out.add(PathVerb::Quad, &[p(0), at]);
            }
            b'T' => {
                let control = mirror(was_quad);
                at = p(0);
                quad = Some(control);
                out.add(PathVerb::Quad, &[control, at]);
            }
            b'A' => {
                at = p(5);
                svg_arc(&mut out, before, &v, at);
            }
            _ => {
                out.close();
                at = start;
            }
        }
        if matches!(kind, b'L' | b'H' | b'V') {
            out.add(PathVerb::Line, &[at]);
        }
    }
    out
}

/// An arc given by its end points; SVG 2, "elliptical arc implementation
/// notes".
fn svg_arc(out: &mut Outline, from: Point, v: &[f64; 7], to: Point) {
    let (mut rx, mut ry) = (v[0].abs(), v[1].abs());
    if from == to {
        return;
    }
    if rx == 0.0 || ry == 0.0 {
        return out.add(PathVerb::Line, &[to]);
    }
    let turn = v[2].to_radians();
    let (sin, cos) = turn.sin_cos();
    let (dx, dy) = ((from[0] - to[0]) / 2.0, (from[1] - to[1]) / 2.0);
    let (x, y) = (cos * dx + sin * dy, cos * dy - sin * dx);
    let size = (x / rx).powi(2) + (y / ry).powi(2);
    if size > 1.0 {
        rx *= size.sqrt();
        ry *= size.sqrt();
    }
    let rest = (rx * y).powi(2) + (ry * x).powi(2);
    let mut k = (((rx * ry).powi(2) - rest).max(0.0) / rest).sqrt();
    if v[3] == v[4] {
        k = -k;
    }
    let (cx, cy) = (k * rx * y / ry, -k * ry * x / rx);
    let center = [
        cos * cx - sin * cy + (from[0] + to[0]) / 2.0,
        sin * cx + cos * cy + (from[1] + to[1]) / 2.0,
    ];
    let angle = |x: f64, y: f64| (y / ry).atan2(x / rx);
    let angles = (angle(x - cx, y - cy), angle(-x - cx, -y - cy));
    if center.iter().all(|c| c.is_finite()) {
        out.arc(&IDENTITY, center, [rx, ry], turn, angles, v[4] == 0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Point, b: Point) -> bool {
        (a[0] - b[0]).hypot(a[1] - b[1]) < 1e-6
    }

    #[test]
    fn arcs_go_where_they_should() {
        let mut o = Outline::default();
        o.op(&IDENTITY, op::ARC, &[0.0, 0.0, 10.0, 0.0, PI, 0.0]);
        assert_eq!(o.verbs, [PathVerb::Move, PathVerb::Cubic, PathVerb::Cubic]);
        assert!(close(o.points[0], [10.0, 0.0]) && close(o.points[3], [0.0, 10.0]));
        assert!(close(o.points[6], [-10.0, 0.0]));
        o.clear();
        o.op(&IDENTITY, op::ARC, &[0.0, 0.0, 10.0, 0.0, PI / 2.0, 1.0]);
        assert_eq!(o.verbs.len(), 4, "the long way round");
        o.clear();
        // A corner of 10 by 10 cut round.
        o.op(&IDENTITY, op::MOVE, &[0.0, 0.0]);
        o.op(&IDENTITY, op::ARC_TO, &[10.0, 0.0, 10.0, 10.0, 4.0]);
        assert!(close(o.points[1], [6.0, 0.0]), "{:?}", o.points);
        assert!(close(o.last().unwrap(), [10.0, 4.0]), "{:?}", o.points);
        assert_eq!(o.verbs.len(), 3);
        o.clear();
        o.op(&IDENTITY, op::ARC, &[0.0, 0.0, 10.0, 0.0, 1e300, 0.0]);
        assert_eq!(o.verbs.len(), 5);
    }

    #[test]
    fn points_in_paths() {
        let mut o = Outline::default();
        o.op(&IDENTITY, op::ARC, &[50.0, 50.0, 40.0, 0.0, 7.0, 0.0]);
        o.op(&IDENTITY, op::RECT, &[40.0, 40.0, 20.0, 20.0]);
        assert!(o.covers([50.0, 50.0], false) && !o.covers([50.0, 50.0], true));
        assert!(o.covers([50.0, 11.0], true) && !o.covers([12.0, 12.0], false));
        assert!(o.covers([40.0, 45.0], true), "on the edge");
        assert!(o.stroke_covers(&IDENTITY, [90.4, 50.0], 1.0));
        assert!(!o.stroke_covers(&IDENTITY, [92.0, 50.0], 1.0));
        assert!(o.stroke_covers(&[4.0, 0.0, 0.0, 4.0, 0.0, 0.0], [91.0, 50.0], 1.0));
    }

    #[test]
    fn svg_paths() {
        let ops = |d| from_svg(d).to_ops();
        assert_eq!(
            ops("M1 2l3-1.5.5.5zH9V0"),
            [
                41.0, 1.0, 2.0, 42.0, 4.0, 0.5, 42.0, 4.5, 1.0, 45.0, 41.0, 1.0, 2.0, 42.0, 9.0,
                2.0, 42.0, 9.0, 0.0
            ]
        );
        assert_eq!(ops("m1,1 2,2"), [41.0, 1.0, 1.0, 42.0, 3.0, 3.0]);
        assert_eq!(ops("L1 1"), [0.0; 0]);
        assert_eq!(ops("M0 0 L5"), ops("M0 0"));
        let long = from_svg(&format!("M0 0{}", "h1".repeat(MAX_PARTS + 100)));
        assert_eq!(long.verbs.len(), MAX_PARTS + 1);
        let arc = from_svg("M0 0a5 5 0 0110 0");
        assert!(close(arc.last().unwrap(), [10.0, 0.0]));
        assert!(close(arc.points[3], [5.0, -5.0]), "{:?}", arc.points);
        let smooth = from_svg("M0 0C0 1 1 2 2 2S4 3 4 4Q5 5 6 4T8 4");
        assert_eq!(smooth.points[4], [3.0, 2.0]);
        assert_eq!(smooth.points[9], [7.0, 3.0]);
        for bad in [
            "",
            "M",
            "Mx",
            "M1e999 0",
            "M0 0A1 1 0 2 0 5 5",
            "\u{e9}",
            "M0 0 X",
        ] {
            from_svg(bad);
        }
    }
}
