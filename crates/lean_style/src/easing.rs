//! Easing functions (CSS Easing 2).

use std::fmt;
use std::rc::Rc;

use cssparser::{Parser, Token};

use crate::parse::{err, finite, number, Cx, Env, Res};
use crate::values::Field;
use std::hash::Hasher;

/// Points of one `linear()`; more are not needed for anything.
const MAX_POINTS: usize = 4096;

/// How progress runs: `linear`, `ease-in`, `cubic-bezier()`, `steps()` or
/// `linear()`.
#[derive(Clone, Debug, PartialEq)]
pub enum Easing {
    /// `linear`.
    Linear,
    /// `ease`, the initial value.
    Ease,
    /// `ease-in`.
    EaseIn,
    /// `ease-out`.
    EaseOut,
    /// `ease-in-out`.
    EaseInOut,
    /// `cubic-bezier(x1, y1, x2, y2)`.
    CubicBezier([f32; 4]),
    /// `steps()`: how many, and where the jumps are.
    Steps(u32, StepPosition),
    /// `linear()`: input and output of each point; inputs never go down.
    Points(Rc<[(f32, f32)]>),
}

/// Where the jumps of `steps()` are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepPosition {
    /// `jump-start`, `start`.
    Start,
    /// `jump-end`, `end`.
    End,
    /// `jump-none`.
    None,
    /// `jump-both`.
    Both,
}

impl Easing {
    /// Parses an `<easing-function>`, as for `easing` in scripts. `Display`
    /// gives the text back.
    pub fn parse(text: &str) -> Option<Easing> {
        let (env, style) = (Env::default(), Default::default());
        let mut input = Parser::new(text);
        let own = Easing::read(&mut input, &Cx::probe(&env, &style)).ok()?;
        input.expect_exhausted().ok()?;
        Some(own)
    }

    /// The output for an input progress. `before` is whether the animation is
    /// before its active phase, which matters at the jumps of `steps()`.
    pub fn at(&self, x: f64, before: bool) -> f64 {
        if !x.is_finite() {
            return 0.0;
        }
        match self {
            Easing::Linear => x,
            Easing::Ease => bezier([0.25, 0.1, 0.25, 1.0], x),
            Easing::EaseIn => bezier([0.42, 0.0, 1.0, 1.0], x),
            Easing::EaseOut => bezier([0.0, 0.0, 0.58, 1.0], x),
            Easing::EaseInOut => bezier([0.42, 0.0, 0.58, 1.0], x),
            Easing::CubicBezier(p) => bezier(p.map(f64::from), x),
            Easing::Steps(n, at) => {
                let steps = f64::from(*n);
                let mut step = (x * steps).floor();
                if matches!(at, StepPosition::Start | StepPosition::Both) {
                    step += 1.0;
                }
                if before && (x * steps).fract() == 0.0 {
                    step -= 1.0;
                }
                if x >= 0.0 && step < 0.0 {
                    step = 0.0;
                }
                let jumps = self.jumps();
                if x <= 1.0 && step > jumps {
                    step = jumps;
                }
                step / jumps
            }
            Easing::Points(points) => piecewise(points, x),
        }
    }

    /// The least and the largest output for the inputs from `a` to `b`. May be
    /// a bit more than that.
    pub(crate) fn range(&self, a: f64, b: f64) -> (f64, f64) {
        let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
        let mut add = |v: f64| (low, high) = (low.min(v), high.max(v));
        for x in [a, b] {
            add(self.at(x, false));
            add(self.at(x, true));
        }
        let curve = match self {
            Easing::CubicBezier(p) => Some(p.map(f64::from)),
            Easing::Points(all) => {
                all.iter().for_each(|p| add(f64::from(p.1)));
                None
            }
            // These only go up.
            _ => None,
        };
        if let Some([_, y1, _, y2]) = curve {
            // Where the slope of y is 0: at² + bt + c, a third of it.
            let (a, b, c) = (1.0 + 3.0 * (y1 - y2), 2.0 * (y2 - 2.0 * y1), y1);
            let y = |t: f64| {
                let u = 1.0 - t;
                3.0 * u * u * t * y1 + 3.0 * u * t * t * y2 + t * t * t
            };
            let root = (b * b - 4.0 * a * c).sqrt();
            for t in [(-b + root) / (2.0 * a), (-b - root) / (2.0 * a), -c / b] {
                if (0.0..=1.0).contains(&t) {
                    add(y(t));
                }
            }
        }
        (low, high)
    }

    /// How many jumps `steps()` has.
    fn jumps(&self) -> f64 {
        match self {
            Easing::Steps(n, StepPosition::None) => f64::from(n - 1),
            Easing::Steps(n, StepPosition::Both) => f64::from(n + 1),
            Easing::Steps(n, _) => f64::from(*n),
            _ => 0.0,
        }
    }

    /// For `steps()`, the next input after `x` at which the output jumps;
    /// `up` is which way the input goes. `None` if it changes all the time.
    pub(crate) fn next_step(&self, x: f64, up: bool) -> Option<f64> {
        let Easing::Steps(n, _) = self else {
            return None;
        };
        let steps = f64::from(*n);
        // A little slack, as the input is not exact.
        Some(match up {
            true => ((x * steps + 1e-7).floor() + 1.0) / steps,
            false => ((x * steps - 1e-7).ceil() - 1.0) / steps,
        })
    }

    pub(crate) fn read(input: &mut Parser, cx: &Cx) -> Res<Easing> {
        let name = match input.next()?.clone() {
            Token::Ident(name) => {
                let is = |s: &str| name.eq_ignore_ascii_case(s);
                return Ok(match () {
                    _ if is("linear") => Easing::Linear,
                    _ if is("ease") => Easing::Ease,
                    _ if is("ease-in") => Easing::EaseIn,
                    _ if is("ease-out") => Easing::EaseOut,
                    _ if is("ease-in-out") => Easing::EaseInOut,
                    _ if is("step-start") => Easing::Steps(1, StepPosition::Start),
                    _ if is("step-end") => Easing::Steps(1, StepPosition::End),
                    _ => return err(),
                });
            }
            Token::Function(name) => name,
            _ => return err(),
        };
        let is = |s: &str| name.eq_ignore_ascii_case(s);
        input.parse_nested_block(|i| match () {
            _ if is("cubic-bezier") => {
                let v = i.parse_comma_separated(|i| number(i, cx))?;
                match v[..] {
                    [a, b, c, d] if (0.0..=1.0).contains(&a) && (0.0..=1.0).contains(&c) => {
                        Ok(Easing::CubicBezier([a, b, c, d]))
                    }
                    _ => err(),
                }
            }
            _ if is("steps") => {
                let n = crate::parse::integer(i, cx)?;
                let mut at = StepPosition::End;
                if i.try_parse(|i| i.expect_comma()).is_ok() {
                    at = crate::parse::ident(i, |s| {
                        let is = |k: &str| s.eq_ignore_ascii_case(k);
                        Some(match () {
                            _ if is("start") || is("jump-start") => StepPosition::Start,
                            _ if is("end") || is("jump-end") => StepPosition::End,
                            _ if is("jump-none") => StepPosition::None,
                            _ if is("jump-both") => StepPosition::Both,
                            _ => return None,
                        })
                    })?;
                }
                let least = 1 + (at == StepPosition::None) as i32;
                match n >= least {
                    true => Ok(Easing::Steps(n.min(1_000_000) as u32, at)),
                    false => err(),
                }
            }
            _ if is("linear") => linear(i, cx),
            _ => err(),
        })
    }
}

impl Field for Easing {
    fn feed<H: Hasher>(&self, h: &mut H) {
        std::hash::Hash::hash(&std::mem::discriminant(self), h)
    }
    fn heap(&self) -> usize {
        match self {
            Easing::Points(p) => 16 + p.len() * 8,
            _ => 0,
        }
    }
}

impl fmt::Display for Easing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Easing::Linear => f.write_str("linear"),
            Easing::Ease => f.write_str("ease"),
            Easing::EaseIn => f.write_str("ease-in"),
            Easing::EaseOut => f.write_str("ease-out"),
            Easing::EaseInOut => f.write_str("ease-in-out"),
            Easing::CubicBezier([a, b, c, d]) => write!(f, "cubic-bezier({a}, {b}, {c}, {d})"),
            Easing::Steps(n, at) => match at {
                StepPosition::Start => write!(f, "steps({n}, start)"),
                StepPosition::End => write!(f, "steps({n})"),
                StepPosition::None => write!(f, "steps({n}, jump-none)"),
                StepPosition::Both => write!(f, "steps({n}, jump-both)"),
            },
            Easing::Points(p) => {
                f.write_str("linear(")?;
                for (i, (x, y)) in p.iter().enumerate() {
                    let comma = if i == 0 { "" } else { ", " };
                    write!(f, "{comma}{y} {}%", x * 100.0)?;
                }
                f.write_str(")")
            }
        }
    }
}

/// The inside of `linear()`.
fn linear(input: &mut Parser, cx: &Cx) -> Res<Easing> {
    // Outputs with inputs, which may be left out.
    let mut points: Vec<(Option<f32>, f32)> = Vec::new();
    input.parse_comma_separated(|i| -> Res<()> {
        let percent = |i: &mut Parser| i.try_parse(|i| i.expect_percentage()).ok().map(finite);
        let mut at = percent(i);
        let y = number(i, cx)?;
        let mut second = None;
        if at.is_none() {
            at = percent(i);
        }
        if at.is_some() {
            second = percent(i);
        }
        if points.len() + 2 > MAX_POINTS {
            return err();
        }
        points.push((at, y));
        if second.is_some() {
            points.push((second, y));
        }
        Ok(())
    })?;
    let n = points.len();
    if n == 0 {
        return err();
    }
    if n == 1 {
        return Ok(Easing::Points([(0.0, points[0].1)].into()));
    }
    points[0].0.get_or_insert(0.0);
    points[n - 1].0.get_or_insert(1.0);
    let mut largest = f32::NEG_INFINITY;
    for x in points.iter_mut().filter_map(|p| p.0.as_mut()) {
        largest = largest.max(*x);
        *x = largest;
    }
    let mut out: Vec<(f32, f32)> = Vec::with_capacity(n);
    let mut i = 0;
    while i < n {
        if let Some(x) = points[i].0 {
            out.push((x, points[i].1));
            i += 1;
            continue;
        }
        // The first and last one have an input.
        let from = out.last().map_or(0.0, |p| p.0);
        let end = (i..n).find(|&j| points[j].0.is_some()).unwrap_or(n - 1);
        let to = points[end].0.unwrap_or(1.0);
        let gaps = (end - i + 1) as f32;
        for (k, p) in points[i..end].iter().enumerate() {
            out.push((from + (to - from) * (k + 1) as f32 / gaps, p.1));
        }
        i = end;
    }
    Ok(Easing::Points(out.into()))
}

fn piecewise(points: &[(f32, f32)], x: f64) -> f64 {
    let get = |i: usize| (f64::from(points[i].0), f64::from(points[i].1));
    let n = points.len();
    if n == 0 {
        return x;
    }
    if n == 1 {
        return get(0).1;
    }
    // The last point that is not beyond, but never the last of all.
    let mut a = points.partition_point(|p| f64::from(p.0) <= x);
    a = a.saturating_sub(1).min(n - 2);
    let ((x0, y0), (x1, y1)) = (get(a), get(a + 1));
    if x0 == x1 {
        return if x < x0 { y0 } else { y1 };
    }
    y0 + (y1 - y0) * (x - x0) / (x1 - x0)
}

/// `cubic-bezier()`; beyond the ends it goes on in a straight line.
fn bezier([x1, y1, x2, y2]: [f64; 4], x: f64) -> f64 {
    if x <= 0.0 {
        let slope = match () {
            _ if x1 > 0.0 => y1 / x1,
            _ if y1 == 0.0 && x2 > 0.0 => y2 / x2,
            _ if y1 == 0.0 && y2 == 0.0 => 1.0,
            _ => 0.0,
        };
        return slope * x;
    }
    if x >= 1.0 {
        let slope = match () {
            _ if x2 < 1.0 => (y2 - 1.0) / (x2 - 1.0),
            _ if y2 == 1.0 && x1 < 1.0 => (y1 - 1.0) / (x1 - 1.0),
            _ if y2 == 1.0 && y1 == 1.0 => 1.0,
            _ => 0.0,
        };
        return 1.0 + slope * (x - 1.0);
    }
    let curve = |a: f64, b: f64, t: f64| {
        let (c, d) = (3.0 * a, 3.0 * (b - a));
        (((1.0 - d) * t + (d - c)) * t + c) * t
    };
    let slope = |a: f64, b: f64, t: f64| {
        let (c, d) = (3.0 * a, 3.0 * (b - a));
        (3.0 * (1.0 - d) * t + 2.0 * (d - c)) * t + c
    };
    // Newton's method, then halving where that does not get anywhere.
    let mut t = x;
    for _ in 0..8 {
        let error = curve(x1, x2, t) - x;
        if error.abs() < 1e-7 {
            return curve(y1, y2, t);
        }
        let d = slope(x1, x2, t);
        if d.abs() < 1e-6 {
            break;
        }
        t -= error / d;
    }
    let (mut low, mut high) = (0.0, 1.0);
    t = x;
    for _ in 0..60 {
        let at = curve(x1, x2, t);
        if (at - x).abs() < 1e-7 {
            break;
        }
        if at < x {
            low = t;
        } else {
            high = t;
        }
        t = (low + high) / 2.0;
    }
    curve(y1, y2, t)
}
