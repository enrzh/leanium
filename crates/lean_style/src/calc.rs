//! Math functions (css-values-4, 10): the grammar once, for two kinds of
//! results. [`eval`] gives a value for layout, and [`text`] the simplified
//! calculation as `element.style` shows it.

use std::rc::Rc;

use cssparser::{Parser, Token};

use crate::anchor::{dashed_name, AnchorFn, AnchorPart};
use crate::parse::{degrees, err, finite, peek, scale, to_lp, try_ident, Anchors, Cx, Res};
use crate::serialize::with_unit;
use crate::values::{AnchorSide, AnchorSize, CalcNode, MathNode};

const MAX_TERMS: usize = 256;
/// Parentheses and functions inside of each other.
const MAX_DEPTH: usize = 64;
/// Levels of a result. More than parentheses: each factor with a percentage is
/// one. What walks through it goes as deep.
const MAX_LEVELS: usize = 256;

/// What a value is of: the exponents of length, angle, time and resolution.
/// Percentages count as what they are percentages of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Kind([i8; 4]);

impl Kind {
    pub const NUMBER: Kind = Kind([0; 4]);
    pub const LENGTH: Kind = Kind([1, 0, 0, 0]);
    pub const ANGLE: Kind = Kind([0, 1, 0, 0]);
    pub const TIME: Kind = Kind([0, 0, 1, 0]);
    pub const RESOLUTION: Kind = Kind([0, 0, 0, 1]);

    fn with(self, other: Kind, sign: i8) -> Kind {
        let mut out = self;
        for (a, b) in out.0.iter_mut().zip(other.0) {
            *a = a.saturating_add(b.saturating_mul(sign));
        }
        out
    }
}

/// The functions besides `calc()`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Func {
    Min,
    Max,
    Clamp,
    Round(Strategy),
    Mod,
    Rem,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Atan2,
    Pow,
    Sqrt,
    Hypot,
    Log,
    Exp,
    Abs,
    Sign,
    /// With whether it is kept between 0 and 1.
    Progress(bool),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Strategy {
    Nearest,
    Up,
    Down,
    ToZero,
}

const FUNCS: &[(&str, Func)] = &[
    ("min", Func::Min),
    ("max", Func::Max),
    ("clamp", Func::Clamp),
    ("round", Func::Round(Strategy::Nearest)),
    ("mod", Func::Mod),
    ("rem", Func::Rem),
    ("sin", Func::Sin),
    ("cos", Func::Cos),
    ("tan", Func::Tan),
    ("asin", Func::Asin),
    ("acos", Func::Acos),
    ("atan", Func::Atan),
    ("atan2", Func::Atan2),
    ("pow", Func::Pow),
    ("sqrt", Func::Sqrt),
    ("hypot", Func::Hypot),
    ("log", Func::Log),
    ("exp", Func::Exp),
    ("abs", Func::Abs),
    ("sign", Func::Sign),
    ("progress", Func::Progress(true)),
];

const STRATEGIES: [(&str, Strategy); 4] = [
    ("nearest", Strategy::Nearest),
    ("up", Strategy::Up),
    ("down", Strategy::Down),
    ("to-zero", Strategy::ToZero),
];

fn is_calc(name: &str) -> bool {
    ["calc", "-webkit-calc", "-moz-calc"]
        .iter()
        .any(|n| name.eq_ignore_ascii_case(n))
}

/// The functions about the place among the siblings, without arguments.
const SIBLINGS: [&str; 2] = ["sibling-index", "sibling-count"];

/// Whether a text may have such a function in it. Nobody writes them in any
/// other case.
pub(crate) fn has_siblings(text: &str) -> bool {
    text.contains("sibling-")
}

/// Those about anchors.
const ANCHORS: [&str; 2] = ["anchor", "anchor-size"];

/// Whether a function is one of these.
pub(crate) fn is_math(name: &str) -> bool {
    is_calc(name)
        || ANCHORS.iter().any(|n| name.eq_ignore_ascii_case(n))
        || name.eq_ignore_ascii_case("calc-mix")
        || SIBLINGS.iter().any(|n| name.eq_ignore_ascii_case(n))
        || FUNCS.iter().any(|f| name.eq_ignore_ascii_case(f.0))
}

// ----- numbers -----

/// The smaller or larger one. A NaN stays, and a negative zero is smaller.
fn extreme(a: f64, b: f64, min: bool) -> f64 {
    match () {
        _ if a.is_nan() || b.is_nan() => f64::NAN,
        _ if a == 0.0 && b == 0.0 => match a.is_sign_negative() == min {
            true => a,
            false => b,
        },
        _ if min => a.min(b),
        _ => a.max(b),
    }
}

fn round(a: f64, step: f64, strategy: Strategy) -> f64 {
    if a.is_nan() || step.is_nan() || step == 0.0 || a.is_infinite() && step.is_infinite() {
        return f64::NAN;
    }
    if a.is_infinite() {
        return a;
    }
    let zero = 0f64.copysign(a);
    if step.is_infinite() {
        return match strategy {
            Strategy::Up if a > 0.0 => f64::INFINITY,
            Strategy::Down if a < 0.0 => f64::NEG_INFINITY,
            _ => zero,
        };
    }
    let step = step.abs();
    let n = a / step;
    // The numbers come with the precision of an f32: 0.3 is 3 times 0.1.
    if (n - n.round()).abs() <= n.abs() * 3e-7 {
        return a;
    }
    let (low, high) = (n.floor() * step, n.ceil() * step);
    // Between two steps, a zero has the sign of the side that it is on.
    let low = if low == 0.0 { 0.0 } else { low };
    let high = if high == 0.0 { -0.0 } else { high };
    match strategy {
        Strategy::Up => high,
        Strategy::Down => low,
        Strategy::ToZero if a < 0.0 => high,
        Strategy::ToZero => low,
        Strategy::Nearest if n - n.floor() < 0.5 => low,
        Strategy::Nearest => high,
    }
}

/// `sin`, `cos` or `tan` of degrees; exact for right angles.
fn of_angle(f: Func, degrees: f64) -> f64 {
    if degrees.is_infinite() {
        return f64::NAN;
    }
    let quarter = degrees / 90.0;
    if quarter.fract() == 0.0 {
        let n = quarter.rem_euclid(4.0) as usize;
        let of = |all: [f64; 4]| all[n.min(3)];
        // The zero that a negative one gives is negative.
        let zero = 0f64.copysign(degrees);
        return match f {
            Func::Sin => of([zero, 1.0, zero, -1.0]),
            Func::Cos => of([1.0, 0.0, -1.0, 0.0]),
            _ => of([zero, f64::INFINITY, zero, f64::NEG_INFINITY]),
        };
    }
    let radians = degrees.to_radians();
    match f {
        Func::Sin => radians.sin(),
        Func::Cos => radians.cos(),
        _ => radians.tan(),
    }
}

/// The result of a function; angles are in degrees. The arguments were
/// counted before.
pub(crate) fn apply(f: Func, v: &[f64]) -> f64 {
    let fold = |min: bool| {
        let all = v.iter().copied();
        all.reduce(|a, b| extreme(a, b, min)).unwrap_or(f64::NAN)
    };
    match (f, v) {
        (Func::Min, _) => fold(true),
        (Func::Max, _) => fold(false),
        (Func::Clamp, [low, v, high]) => {
            // The lower bound wins, also as a zero of the other sign.
            let v = extreme(*v, *high, true);
            extreme(*low, v, false)
        }
        (Func::Round(s), [a]) => round(*a, 1.0, s),
        (Func::Round(s), [a, b]) => round(*a, *b, s),
        (Func::Mod | Func::Rem, [a, b]) => match () {
            _ if a.is_infinite() || *b == 0.0 => f64::NAN,
            _ if b.is_infinite() => match f == Func::Mod && a.signum() != b.signum() {
                true => f64::NAN,
                false => *a,
            },
            _ if f == Func::Rem => a % b,
            _ => match a.rem_euclid(b.abs()) {
                r if r == 0.0 || r == b.abs() => 0f64.copysign(*b),
                r if *b < 0.0 => r + b,
                r => r,
            },
        },
        (Func::Sin | Func::Cos | Func::Tan, [a]) => of_angle(f, *a),
        (Func::Asin, [a]) => a.asin().to_degrees(),
        (Func::Acos, [a]) => a.acos().to_degrees(),
        (Func::Atan, [a]) => a.atan().to_degrees(),
        (Func::Atan2, [a, b]) => a.atan2(*b).to_degrees(),
        (Func::Pow, [a, b]) => match a.is_nan() || a.abs() == 1.0 && b.is_infinite() {
            true => f64::NAN,
            false => a.powf(*b),
        },
        (Func::Sqrt, [a]) => a.sqrt(),
        (Func::Hypot, [a]) => a.abs(),
        (Func::Hypot, _) => v.iter().fold(0.0, |sum: f64, a| sum.hypot(*a)),
        (Func::Log, [a]) => a.ln(),
        (Func::Log, [a, b]) => a.ln() / b.ln(),
        (Func::Exp, [a]) => a.exp(),
        (Func::Abs, [a]) => a.abs(),
        (Func::Sign, [a]) => match *a == 0.0 || a.is_nan() {
            true => *a,
            false => a.signum(),
        },
        (Func::Progress(clamped), [v, a, b]) => {
            let at = match a == b {
                // On the one side or the other of where it all happens.
                true if v == a || clamped => 0.0,
                true => (v - a) * f64::INFINITY,
                false => (v - a) / (b - a),
            };
            match clamped {
                true if at.is_nan() => at,
                true => at.clamp(0.0, 1.0),
                false => at,
            }
        }
        _ => f64::NAN,
    }
}

// ----- the grammar -----

/// What the parts of a calculation become.
trait Algebra {
    type Value;
    fn number(&self, v: f64) -> Self::Value;
    fn dimension(&self, v: f64, unit: &str) -> Res<Self::Value>;
    fn percentage(&self, v: f64) -> Self::Value;
    /// A name of the context, such as a channel of a colour.
    fn name(&self, name: &str) -> Res<Self::Value>;
    fn add(&self, a: Self::Value, b: Self::Value) -> Res<Self::Value>;
    fn times(&self, a: Self::Value, b: Self::Value) -> Res<Self::Value>;
    fn over(&self, a: Self::Value, b: Self::Value) -> Res<Self::Value>;
    fn apply(&self, f: Func, args: Vec<Self::Value>) -> Res<Self::Value>;
    /// `sibling-count()` if so, else `sibling-index()`.
    fn sibling(&self, count: bool) -> Res<Self::Value>;
    /// `calc-mix()`: values, some with a share.
    fn mix(&self, all: Vec<(Self::Value, Option<Self::Value>)>) -> Res<Self::Value>;
    /// The same for the percentage that is a side of an anchor.
    fn along(&self) -> Self;
    /// `anchor()` or `anchor-size()`: the name, the side or size, and what
    /// stands in for it.
    fn anchor(
        &self,
        name: Option<Rc<str>>,
        part: Part<Self::Value>,
        fallback: Option<Self::Value>,
    ) -> Res<Self::Value>;
}

/// Which side or size of an anchor.
enum Part<V> {
    Side(AnchorSide),
    /// A percentage, and whether that is calculated.
    Share(V, bool),
    Size(Option<AnchorSize>),
}

/// `anchor()`, or `anchor-size()` if `sized`, whose token was consumed.
fn anchor<A: Algebra>(a: &A, sized: bool, input: &mut Parser, depth: usize) -> Res<A::Value> {
    if depth > MAX_DEPTH {
        return err();
    }
    input.parse_nested_block(|i| {
        let mut name = None;
        let mut part = None;
        // Both may come first.
        for _ in 0..2 {
            if name.is_none() {
                name = i.try_parse(dashed_name).ok();
                if name.is_some() {
                    continue;
                }
            }
            if part.is_some() {
                continue;
            }
            if sized {
                part = try_ident(i, AnchorSize::from_keyword).map(|s| Part::Size(Some(s)));
                continue;
            }
            part = match try_ident(i, AnchorSide::from_keyword) {
                Some(side) => Some(Part::Side(side)),
                None => match peek(i) {
                    Some(Token::Percentage { .. }) => {
                        Some(Part::Share(value(&a.along(), i, depth + 1)?, false))
                    }
                    Some(Token::Function(_)) => {
                        Some(Part::Share(value(&a.along(), i, depth + 1)?, true))
                    }
                    _ => None,
                },
            };
        }
        let bare = name.is_none() && part.is_none();
        let part = match part {
            Some(part) => part,
            None if sized => Part::Size(None),
            None => return err(),
        };
        let fallback = if i.is_exhausted() {
            None
        } else {
            if !bare {
                i.expect_comma()?;
            }
            Some(match peek(i) {
                Some(Token::Number { value: 0.0, .. }) => {
                    i.next()?;
                    a.dimension(0.0, "px")?
                }
                _ => value(a, i, depth + 1)?,
            })
        };
        a.anchor(name, part, fallback)
    })
}

fn sum<A: Algebra>(a: &A, input: &mut Parser, depth: usize) -> Res<A::Value> {
    if depth > MAX_DEPTH {
        return err();
    }
    let mut out = product(a, input, depth)?;
    let mut terms = 0;
    loop {
        let sign = match input.try_parse(|i| match i.next() {
            Ok(Token::Delim('+')) => Ok(1.0),
            Ok(Token::Delim('-')) => Ok(-1.0),
            _ => Err(()),
        }) {
            Ok(s) => s,
            Err(()) => return Ok(out),
        };
        // Bounds the nesting of the result as well as its size.
        terms += 1;
        if terms > MAX_TERMS {
            return err();
        }
        let mut term = product(a, input, depth)?;
        if sign < 0.0 {
            term = a.times(term, a.number(sign))?;
        }
        out = a.add(out, term)?;
    }
}

fn product<A: Algebra>(a: &A, input: &mut Parser, depth: usize) -> Res<A::Value> {
    let mut out = value(a, input, depth)?;
    let mut factors = 0;
    loop {
        let times = match input.try_parse(|i| match i.next() {
            Ok(Token::Delim('*')) => Ok(true),
            Ok(Token::Delim('/')) => Ok(false),
            _ => Err(()),
        }) {
            Ok(m) => m,
            Err(()) => return Ok(out),
        };
        factors += 1;
        if factors > MAX_TERMS {
            return err();
        }
        let next = value(a, input, depth)?;
        out = match times {
            true => a.times(out, next)?,
            false => a.over(out, next)?,
        };
    }
}

fn value<A: Algebra>(a: &A, input: &mut Parser, depth: usize) -> Res<A::Value> {
    match input.next()?.clone() {
        Token::Number { value, .. } => Ok(a.number(value.into())),
        Token::Percentage { unit_value, .. } => Ok(a.percentage(unit_value.into())),
        Token::Dimension { value, unit, .. } => a.dimension(value.into(), &unit),
        Token::ParenthesisBlock => input.parse_nested_block(|i| sum(a, i, depth + 1)),
        Token::Function(name) => function(a, &name, input, depth),
        Token::Ident(name) => {
            const KNOWN: [(&str, f64); 5] = [
                ("pi", std::f64::consts::PI),
                ("e", std::f64::consts::E),
                ("infinity", f64::INFINITY),
                ("-infinity", f64::NEG_INFINITY),
                ("nan", f64::NAN),
            ];
            match KNOWN.iter().find(|k| name.eq_ignore_ascii_case(k.0)) {
                Some(k) => Ok(a.number(k.1)),
                None => a.name(&name),
            }
        }
        _ => err(),
    }
}

/// A function whose token was consumed.
fn function<A: Algebra>(a: &A, name: &str, input: &mut Parser, depth: usize) -> Res<A::Value> {
    if is_calc(name) {
        return input.parse_nested_block(|i| sum(a, i, depth + 1));
    }
    if name.eq_ignore_ascii_case("calc-mix") {
        return input.parse_nested_block(|i| {
            let all = i.parse_comma_separated(|i| {
                let v = sum(a, i, depth + 1)?;
                let share = match i.is_exhausted() {
                    true => None,
                    false => Some(value(a, i, depth + 1)?),
                };
                Ok((v, share))
            })?;
            match all.len() > MAX_TERMS {
                true => err(),
                false => a.mix(all),
            }
        });
    }
    if let Some(count) = SIBLINGS.iter().position(|n| name.eq_ignore_ascii_case(n)) {
        input.parse_nested_block(|i| i.expect_exhausted().map_err(Into::into))?;
        return a.sibling(count == 1);
    }
    if let Some(which) = ANCHORS.iter().position(|n| name.eq_ignore_ascii_case(n)) {
        return anchor(a, which == 1, input, depth);
    }
    let Some((_, func)) = FUNCS.iter().find(|f| name.eq_ignore_ascii_case(f.0)) else {
        return err();
    };
    let mut func = *func;
    input.parse_nested_block(|i| {
        if let Func::Round(s) = &mut func {
            let word = |i: &mut Parser| -> Res<Strategy> {
                let word = i.expect_ident_cloned()?;
                i.expect_comma()?;
                let known = STRATEGIES.iter().find(|s| word.eq_ignore_ascii_case(s.0));
                known.map_or_else(err, |s| Ok(s.1))
            };
            if let Ok(word) = i.try_parse(word) {
                *s = word;
            }
        }
        if let Func::Progress(clamped) = &mut func {
            *clamped = i
                .try_parse(|i| i.expect_ident_matching("no-clamp"))
                .is_err();
        }
        let mut open = [false; 3];
        let mut n = 0;
        let mut args = i.parse_comma_separated(|i| {
            let at = n;
            n += 1;
            if func == Func::Clamp
                && at != 1
                && i.try_parse(|i| i.expect_ident_matching("none")).is_ok()
            {
                if let Some(o) = open.get_mut(at) {
                    *o = true;
                }
                return Ok(a.number(0.0));
            }
            sum(a, i, depth + 1)
        })?;
        let fits = match func {
            Func::Min | Func::Max | Func::Hypot => (1..=MAX_TERMS).contains(&args.len()),
            Func::Clamp | Func::Progress(_) => args.len() == 3,
            Func::Round(_) | Func::Log => matches!(args.len(), 1 | 2),
            Func::Mod | Func::Rem | Func::Atan2 | Func::Pow => args.len() == 2,
            _ => args.len() == 1,
        };
        if !fits {
            return err();
        }
        match open {
            [false, _, false] => a.apply(func, args),
            [low, _, high] => {
                // Without one of the bounds it is a simpler function.
                if high {
                    args.pop();
                }
                if low {
                    args.remove(0);
                }
                match (low, high) {
                    (true, true) => args.pop().map_or_else(err, Ok),
                    (true, _) => a.apply(Func::Min, args),
                    _ => a.apply(Func::Max, args),
                }
            }
        }
    })
}

// ----- values -----

/// The result of a calculation.
pub(crate) struct Calc {
    pub kind: Kind,
    val: Val,
}

enum Val {
    /// In px, degrees, seconds or dppx.
    Plain(f64),
    /// It has percentages; with how many levels there are.
    Node(CalcNode, usize),
}

impl Calc {
    /// The value, if it does not depend on what percentages are of.
    pub fn plain(&self) -> Option<f64> {
        match &self.val {
            Val::Plain(v) => Some(*v),
            Val::Node(..) => None,
        }
    }

    /// The number that percentages over percentages are.
    pub fn ratio(&self) -> Option<f64> {
        match &self.val {
            Val::Node(n, _) if self.kind == Kind::NUMBER && n.is_relative() => Some(n.of(1.0)),
            _ => self.plain(),
        }
    }

    /// What percentages with nothing else come to.
    pub fn share(&self) -> Option<f64> {
        match &self.val {
            Val::Node(n, _) if self.kind == Kind::LENGTH && n.is_relative() => Some(n.of(1.0)),
            _ => None,
        }
    }

    pub fn into_node(self) -> CalcNode {
        match self.val {
            Val::Plain(v) => linear(settle(v), 0.0),
            Val::Node(n, _) => n,
        }
    }

    fn levels(&self) -> usize {
        match self.val {
            Val::Plain(_) => 1,
            Val::Node(_, levels) => levels,
        }
    }
}

/// What layout gets: a NaN is 0, and nothing is infinite.
pub(crate) fn settle(v: f64) -> f32 {
    finite(v as f32)
}

pub(crate) fn linear(px: f32, percent: f32) -> CalcNode {
    CalcNode::Linear { px, percent }
}

struct Values<'a, 'c>(&'a Cx<'c>);

/// Reads a calculation without a function around it, in which `size` is the
/// basis of a `calc-size()` if `sized`.
pub(crate) fn bare(input: &mut Parser, cx: &Cx, sized: bool) -> Res<Calc> {
    let before = cx.sized.replace(sized);
    let out = sum(&Values(cx), input, 0);
    cx.sized.set(before);
    out
}

/// Calculates a function whose token was consumed.
pub(crate) fn eval(name: &str, input: &mut Parser, cx: &Cx) -> Res<Calc> {
    function(&Values(cx), name, input, 0)
}

/// Reads one value: a number, a dimension or a function.
pub(crate) fn one(input: &mut Parser, cx: &Cx) -> Res<Calc> {
    value(&Values(cx), input, 0)
}

fn plain(kind: Kind, v: f64) -> Calc {
    let val = Val::Plain(v);
    Calc { kind, val }
}

/// A result with percentages, unless it is too deep.
fn node(kind: Kind, node: CalcNode, levels: usize) -> Res<Calc> {
    if levels > MAX_LEVELS {
        return err();
    }
    let val = Val::Node(node, levels);
    Ok(Calc { kind, val })
}

/// Some levels times a number.
fn scaled(kind: Kind, n: CalcNode, v: f64, levels: usize) -> Res<Calc> {
    let more = !matches!(n, CalcNode::Linear { .. } | CalcNode::Scale(..));
    node(kind, scale(n, settle(v)), levels + usize::from(more))
}

impl Algebra for Values<'_, '_> {
    type Value = Calc;

    fn number(&self, v: f64) -> Calc {
        plain(Kind::NUMBER, v)
    }

    fn dimension(&self, v: f64, unit: &str) -> Res<Calc> {
        if let Some((v, unit)) = absolute(v, unit) {
            let kind = match unit {
                "px" => Kind::LENGTH,
                "deg" => Kind::ANGLE,
                "s" => Kind::TIME,
                "dppx" => Kind::RESOLUTION,
                _ => return err(),
            };
            return Ok(plain(kind, v));
        }
        match self.0.unit(unit) {
            Some(px) => Ok(plain(Kind::LENGTH, v * f64::from(px))),
            None => err(),
        }
    }

    fn percentage(&self, v: f64) -> Calc {
        Calc {
            kind: match self.0.angles.get() {
                true => Kind::ANGLE,
                false => Kind::LENGTH,
            },
            val: Val::Node(linear(0.0, finite(v as f32)), 1),
        }
    }

    fn name(&self, name: &str) -> Res<Calc> {
        if self.0.sized.get() && name.eq_ignore_ascii_case(SIZE) {
            let (kind, val) = (Kind::LENGTH, Val::Node(CalcNode::Basis, 1));
            return Ok(Calc { kind, val });
        }
        match self.0.channel(name) {
            Some(v) => Ok(self.number(v.into())),
            None => err(),
        }
    }

    fn add(&self, a: Calc, b: Calc) -> Res<Calc> {
        if a.kind != b.kind {
            return err();
        }
        let kind = a.kind;
        if let (Val::Plain(a), Val::Plain(b)) = (&a.val, &b.val) {
            return Ok(plain(kind, a + b));
        }
        let levels = a.levels().max(b.levels() + 1);
        let (sum, levels) = match (a.into_node(), b.into_node()) {
            (
                CalcNode::Linear { px, percent },
                CalcNode::Linear {
                    px: p2,
                    percent: q2,
                },
            ) => (linear(finite(px + p2), finite(percent + q2)), 1),
            (CalcNode::Sum(mut v), b) if v.len() < MAX_TERMS => {
                v.push(b);
                (CalcNode::Sum(v), levels)
            }
            (a, b) => (CalcNode::Sum(vec![a, b]), levels + 1),
        };
        node(kind, sum, levels)
    }

    fn times(&self, a: Calc, b: Calc) -> Res<Calc> {
        let kind = a.kind.with(b.kind, 1);
        match (a.val, b.val) {
            (Val::Plain(a), Val::Plain(b)) => Ok(plain(kind, a * b)),
            (Val::Node(n, l), Val::Plain(v)) | (Val::Plain(v), Val::Node(n, l)) => {
                scaled(kind, n, v, l)
            }
            (Val::Node(a, l), Val::Node(b, m)) => node(kind, MathNode::times(a, b), l.max(m) + 1),
        }
    }

    fn over(&self, a: Calc, b: Calc) -> Res<Calc> {
        let kind = a.kind.with(b.kind, -1);
        let levels = a.levels().max(b.levels()) + 1;
        match (a.val, b.val) {
            (Val::Plain(a), Val::Plain(b)) => Ok(plain(kind, a / b)),
            (Val::Node(n, l), Val::Plain(v)) => scaled(kind, n, 1.0 / v, l),
            (Val::Plain(v), Val::Node(b, _)) => {
                node(kind, MathNode::over(linear(settle(v), 0.0), b), levels)
            }
            (Val::Node(a, _), Val::Node(b, _)) => node(kind, MathNode::over(a, b), levels),
        }
    }

    fn apply(&self, f: Func, mut args: Vec<Calc>) -> Res<Calc> {
        let first = args[0].kind;
        let kind = match f {
            Func::Sin | Func::Cos | Func::Tan => {
                // Numbers are radians.
                if first == Kind::NUMBER {
                    let Some(v) = args[0].plain() else {
                        return err();
                    };
                    args = vec![plain(Kind::ANGLE, v.to_degrees())];
                } else if first != Kind::ANGLE {
                    return err();
                }
                Kind::NUMBER
            }
            _ if args.iter().any(|a| a.kind != first) => return err(),
            Func::Asin | Func::Acos | Func::Atan if first == Kind::NUMBER => Kind::ANGLE,
            Func::Atan2 => Kind::ANGLE,
            Func::Sign | Func::Progress(_) => Kind::NUMBER,
            Func::Asin | Func::Acos | Func::Atan => return err(),
            Func::Pow | Func::Sqrt | Func::Log | Func::Exp if first != Kind::NUMBER => {
                return err()
            }
            Func::Round(_) if args.len() == 1 && first != Kind::NUMBER => return err(),
            _ => first,
        };
        let known: Option<Vec<f64>> = args
            .iter()
            .map(|a| match a.val {
                Val::Plain(v) => Some(v),
                Val::Node(..) => None,
            })
            .collect();
        if let Some(v) = known {
            return Ok(plain(kind, apply(f, &v)));
        }
        let levels = args.iter().map(Calc::levels).max().unwrap_or(0);
        let mut nodes: Vec<CalcNode> = args.into_iter().map(Calc::into_node).collect();
        let result = match f {
            Func::Min => CalcNode::Min(nodes),
            Func::Max => CalcNode::Max(nodes),
            Func::Clamp => {
                let inner = CalcNode::Min(nodes.split_off(1));
                nodes.push(inner);
                CalcNode::Max(nodes)
            }
            _ => MathNode::function(f, nodes),
        };
        // `clamp()` makes two.
        node(kind, result, levels + 2)
    }

    fn sibling(&self, count: bool) -> Res<Calc> {
        let Some((index, all)) = self.0.siblings else {
            return err();
        };
        self.0.dependent.set(true);
        self.0.sees_siblings.set(true);
        Ok(self.number(if count { all } else { index }.into()))
    }

    fn mix(&self, all: Vec<(Calc, Option<Calc>)>) -> Res<Calc> {
        let mut shares = Vec::with_capacity(all.len());
        for (_, share) in &all {
            shares.push(match share {
                None => None,
                Some(Calc {
                    val: Val::Node(CalcNode::Linear { px: 0.0, percent }, _),
                    ..
                }) => Some(f64::from(*percent).clamp(0.0, 1.0)),
                Some(_) => return err(),
            });
        }
        // Those without one get what is left.
        let given: f64 = shares.iter().flatten().sum();
        let open = shares.iter().filter(|s| s.is_none()).count();
        let rest = (1.0 - given).max(0.0) / open.max(1) as f64;
        let total = given.max(1.0);
        let mut out = None;
        for ((v, _), share) in all.into_iter().zip(shares) {
            let part = self.times(v, self.number(share.unwrap_or(rest) / total))?;
            out = Some(match out {
                None => part,
                Some(sum) => self.add(sum, part)?,
            });
        }
        out.map_or_else(err, Ok)
    }

    fn along(&self) -> Self {
        Values(self.0)
    }

    fn anchor(&self, name: Option<Rc<str>>, part: Part<Calc>, fallback: Option<Calc>) -> Res<Calc> {
        let (part, least) = match part {
            Part::Side(side) => (AnchorPart::Side(side), Anchors::All),
            Part::Share(v, _) => match v.share() {
                Some(v) => (AnchorPart::Share(settle(v)), Anchors::All),
                None => return err(),
            },
            Part::Size(size) => (AnchorPart::Size(size), Anchors::Size),
        };
        let allowed = self.0.anchors.get();
        if allowed != Anchors::All && allowed != least {
            return err();
        }
        let levels = fallback.as_ref().map_or(0, Calc::levels) + 1;
        let fallback = match fallback {
            Some(v) if v.kind != Kind::LENGTH => return err(),
            v => v.map(|v| to_lp(v.into_node())),
        };
        let new = AnchorFn {
            name,
            part,
            fallback,
        };
        node(Kind::LENGTH, CalcNode::Anchor(Box::new(new)), levels)
    }
}

/// A dimension that means the same everywhere, in the unit of its kind.
fn absolute(v: f64, unit: &str) -> Option<(f64, &'static str)> {
    const UNITS: [(&str, f64, &str); 16] = [
        ("px", 1.0, "px"),
        ("pt", 96.0 / 72.0, "px"),
        ("pc", 16.0, "px"),
        ("in", 96.0, "px"),
        ("cm", 96.0 / 2.54, "px"),
        ("mm", 96.0 / 25.4, "px"),
        ("q", 96.0 / 101.6, "px"),
        ("s", 1.0, "s"),
        ("ms", 1e-3, "s"),
        ("hz", 1.0, "hz"),
        ("khz", 1e3, "hz"),
        ("dppx", 1.0, "dppx"),
        ("x", 1.0, "dppx"),
        ("dpi", 1.0 / 96.0, "dppx"),
        ("dpcm", 2.54 / 96.0, "dppx"),
        ("deg", 1.0, "deg"),
    ];
    if let Some(u) = UNITS.iter().find(|u| unit.eq_ignore_ascii_case(u.0)) {
        return Some((v * u.1, u.2));
    }
    degrees(v, unit).map(|v| (v, "deg"))
}

// ----- text -----

/// A function with the text of its arguments.
pub(crate) fn function_text(f: Func, args: &str) -> String {
    let is = |k: &Func| std::mem::discriminant(k) == std::mem::discriminant(&f);
    let name = FUNCS.iter().find(|k| is(&k.1)).map_or("", |k| k.0);
    let word = match f {
        Func::Round(s) if s != Strategy::Nearest => {
            let word = STRATEGIES.iter().find(|k| k.1 == s);
            word.map_or(String::new(), |k| format!("{}, ", k.0))
        }
        Func::Progress(false) => "no-clamp ".into(),
        _ => String::new(),
    };
    format!("{name}({word}{args})")
}

/// A simplified calculation (css-values-4, 10.10).
#[derive(Clone, Debug)]
enum Tree {
    /// With the unit, which is empty for numbers.
    Leaf(f64, Box<str>),
    Sum(Vec<Tree>),
    /// The first may be a number.
    Product(Vec<Tree>),
    Invert(Box<Tree>),
    Function(Func, Vec<Tree>),
    /// See [`Algebra::sibling`].
    Sibling(bool),
    /// A channel of a colour.
    Channel(&'static str),
    /// The text of [`Algebra::anchor`].
    Anchor(String),
}

struct Texts {
    /// Inside of a `calc-size()`.
    sized: bool,
    /// Percentages are of 1, so that they can be compared.
    shares: bool,
}

/// What relative colours call their channels.
const CHANNELS: [&str; 13] = [
    "r", "g", "b", "h", "s", "l", "w", "a", "c", "x", "y", "z", "alpha",
];

/// The basis of a `calc-size()`, which is a unit in a [`Tree`].
const SIZE: &str = "size";

/// The text of a calculation in a `calc-size()`.
pub(crate) fn bare_text(input: &mut Parser) -> Option<String> {
    let tree = sum(
        &Texts {
            sized: true,
            shares: false,
        },
        input,
        0,
    )
    .ok()?;
    let mut out = String::new();
    tree.write(&mut out, true);
    Some(out)
}

/// The text of a calculation, given with its function.
pub(crate) fn text(name: &str, input: &mut Parser, shares: bool) -> Option<String> {
    let sized = false;
    let tree = function(&Texts { sized, shares }, name, input, 0).ok()?;
    Some(tree.alone())
}

fn number_tree(v: f64) -> Tree {
    Tree::Leaf(v, "".into())
}

impl Tree {
    fn as_number(&self) -> Option<f64> {
        match self {
            Tree::Leaf(v, unit) if unit.is_empty() => Some(*v),
            _ => None,
        }
    }

    /// The value if it can be compared with others of the same unit; whether
    /// percentages can depends on what they are of.
    fn known(&self, shares: bool) -> Option<(f64, &str)> {
        match self {
            Tree::Leaf(v, unit) if shares && &**unit == "%" => Some((*v, "%")),
            Tree::Leaf(v, unit) if matches!(&**unit, "" | "px" | "deg" | "s" | "hz" | "dppx") => {
                Some((*v, &**unit))
            }
            _ => None,
        }
    }

    fn terms(self) -> Vec<Tree> {
        match self {
            Tree::Sum(v) => v,
            t => vec![t],
        }
    }

    fn factors(self) -> Vec<Tree> {
        match self {
            Tree::Product(v) => v,
            t => vec![t],
        }
    }

    fn inverted(self) -> Tree {
        match self {
            Tree::Leaf(v, unit) if unit.is_empty() => number_tree(1.0 / v),
            Tree::Invert(t) => *t,
            Tree::Product(v) => Tree::Product(v.into_iter().map(Tree::inverted).collect()),
            t => Tree::Invert(Box::new(t)),
        }
    }

    /// Whether it starts with a minus, and the rest.
    fn split_sign(&self) -> (bool, Tree) {
        match self {
            Tree::Leaf(v, unit) if *v < 0.0 => (true, Tree::Leaf(-v, unit.clone())),
            Tree::Product(v) => match v.first().and_then(Tree::as_number) {
                Some(n) if n < 0.0 => {
                    let mut v = v.clone();
                    v[0] = number_tree(-n);
                    if n == -1.0 && !matches!(v.get(1), Some(Tree::Invert(_))) {
                        v.remove(0);
                    }
                    (true, one_or(v, Tree::Product))
                }
                _ => (false, self.clone()),
            },
            _ => (false, self.clone()),
        }
    }

    /// The text where it is not in a function.
    fn alone(&self) -> String {
        let mut out = String::new();
        match self {
            Tree::Function(..) | Tree::Sibling(_) | Tree::Anchor(_) => self.write(&mut out, false),
            tree => {
                out.push_str("calc(");
                tree.write(&mut out, true);
                out.push(')');
            }
        }
        out
    }

    // CSS Values: numbers, percentages, dimensions by unit, then
    // everything else in its original order, for sums and products.
    fn ordered(terms: &[Tree]) -> Vec<&Tree> {
        let mut terms: Vec<_> = terms.iter().collect();
        terms.sort_by_key(|t| match t {
            // The calc-size() keyword shares the leaf representation but is not a unit.
            Tree::Leaf(_, u) if &**u != SIZE => (usize::from(!u.is_empty() && &**u != "%"), u.as_ref()),
            _ => (2, ""),
        });
        terms
    }

    /// `bare` is for what is in parentheses already.
    fn write(&self, out: &mut String, bare: bool) {
        match self {
            Tree::Leaf(v, unit) if &**unit == SIZE && *v == 1.0 => out.push_str(SIZE),
            Tree::Leaf(v, unit) if &**unit == SIZE && !bare => {
                out.push('(');
                self.write(out, true);
                out.push(')');
            }
            Tree::Leaf(v, unit) if &**unit == SIZE => {
                number_tree(*v).write(out, true);
                out.push_str(" * ");
                out.push_str(SIZE);
            }
            Tree::Leaf(v, unit) if v.is_finite() => out.push_str(&with_unit(*v as f32, unit)),
            Tree::Leaf(v, unit) => {
                out.push_str(match () {
                    _ if v.is_nan() => "NaN",
                    _ if *v > 0.0 => "infinity",
                    _ => "-infinity",
                });
                if !unit.is_empty() {
                    out.push_str(" * 1");
                    out.push_str(unit);
                }
            }
            Tree::Sum(v) => {
                if !bare {
                    out.push('(');
                }
                for (i, t) in Self::ordered(v).into_iter().enumerate() {
                    if i == 0 {
                        t.write(out, false);
                        continue;
                    }
                    let (minus, t) = t.split_sign();
                    out.push_str(if minus { " - " } else { " + " });
                    t.write(out, false);
                }
                if !bare {
                    out.push(')');
                }
            }
            Tree::Product(v) => {
                if !bare {
                    out.push('(');
                }
                for (i, t) in Self::ordered(v).into_iter().enumerate() {
                    match t {
                        Tree::Invert(t) => {
                            out.push_str(if i == 0 { "1 / " } else { " / " });
                            t.write(out, false);
                        }
                        t => {
                            if i > 0 {
                                out.push_str(" * ");
                            }
                            t.write(out, false);
                        }
                    }
                }
                if !bare {
                    out.push(')');
                }
            }
            Tree::Invert(t) => {
                out.push_str("1 / ");
                t.write(out, false);
            }
            Tree::Channel(name) => out.push_str(name),
            Tree::Anchor(text) => out.push_str(text),
            Tree::Sibling(count) => {
                out.push_str(SIBLINGS[usize::from(*count)]);
                out.push_str("()");
            }
            Tree::Function(f, args) => {
                let mut inner = String::new();
                for (i, t) in args.iter().enumerate() {
                    if i > 0 {
                        inner.push_str(", ");
                    }
                    t.write(&mut inner, true);
                }
                out.push_str(&function_text(*f, &inner));
            }
        }
    }
}

fn one_or(mut v: Vec<Tree>, many: fn(Vec<Tree>) -> Tree) -> Tree {
    match v.len() {
        1 => v.remove(0),
        _ => many(v),
    }
}

impl Algebra for Texts {
    type Value = Tree;

    fn number(&self, v: f64) -> Tree {
        number_tree(v)
    }

    fn dimension(&self, v: f64, unit: &str) -> Res<Tree> {
        Ok(match absolute(v, unit) {
            Some((v, unit)) => Tree::Leaf(v, unit.into()),
            None => Tree::Leaf(v, unit.to_ascii_lowercase().into()),
        })
    }

    fn percentage(&self, v: f64) -> Tree {
        Tree::Leaf(v * 100.0, "%".into())
    }

    fn name(&self, name: &str) -> Res<Tree> {
        if self.sized {
            return match name.eq_ignore_ascii_case(SIZE) {
                true => Ok(Tree::Leaf(1.0, SIZE.into())),
                false => err(),
            };
        }
        let known = CHANNELS.iter().find(|c| name.eq_ignore_ascii_case(c));
        known.map_or_else(err, |c| Ok(Tree::Channel(c)))
    }

    fn add(&self, a: Tree, b: Tree) -> Res<Tree> {
        let mut out = a.terms();
        for t in b.terms() {
            if let Tree::Leaf(v, unit) = &t {
                let same = out.iter_mut().find_map(|o| match o {
                    Tree::Leaf(o, u) if u == unit => Some(o),
                    _ => None,
                });
                if let Some(o) = same {
                    *o += v;
                    continue;
                }
            }
            if out.len() > MAX_TERMS {
                return err();
            }
            out.push(t);
        }
        Ok(one_or(out, Tree::Sum))
    }

    fn times(&self, a: Tree, b: Tree) -> Res<Tree> {
        let mut factor = 1.0;
        let mut rest: Vec<Tree> = Vec::new();
        for t in a.factors().into_iter().chain(b.factors()) {
            if let Some(n) = t.as_number() {
                factor *= n;
                continue;
            }
            // Something over the same thing is a number.
            let ratio = |x: &Tree| match (x, &t) {
                (Tree::Leaf(a, u), Tree::Invert(i)) => match &**i {
                    Tree::Leaf(b, w) if u == w => Some(a / b),
                    _ => None,
                },
                (Tree::Invert(i), Tree::Leaf(a, u)) => match &**i {
                    Tree::Leaf(b, w) if u == w => Some(a / b),
                    _ => None,
                },
                _ => None,
            };
            if let Some((i, n)) = rest
                .iter()
                .enumerate()
                .find_map(|(i, x)| Some((i, ratio(x)?)))
            {
                factor *= n;
                rest.remove(i);
                continue;
            }
            if rest.len() > MAX_TERMS {
                return err();
            }
            rest.push(t);
        }
        // Those without a value yet come last.
        rest.sort_by_key(|t| matches!(t, Tree::Sibling(_)));
        if let [Tree::Leaf(v, _), Tree::Sibling(_), ..] = &mut rest[..] {
            *v *= std::mem::replace(&mut factor, 1.0);
        }
        // A number goes into what it can be multiplied with.
        match &mut rest[..] {
            [] => return Ok(number_tree(factor)),
            [Tree::Leaf(v, _)] => {
                *v *= factor;
                return Ok(rest.remove(0));
            }
            [Tree::Sum(v)] if v.iter().all(|t| matches!(t, Tree::Leaf(..))) => {
                for t in v {
                    if let Tree::Leaf(v, _) = t {
                        *v *= factor;
                    }
                }
                return Ok(rest.remove(0));
            }
            _ => {}
        }
        if factor != 1.0 {
            rest.insert(0, number_tree(factor));
        }
        Ok(one_or(rest, Tree::Product))
    }

    fn over(&self, a: Tree, b: Tree) -> Res<Tree> {
        self.times(a, b.inverted())
    }

    fn apply(&self, f: Func, mut args: Vec<Tree>) -> Res<Tree> {
        if matches!(f, Func::Min | Func::Max) {
            // Those that can be compared become one.
            let mut out: Vec<Tree> = Vec::new();
            for t in args {
                let same = t.known(self.shares).and_then(|(v, unit)| {
                    let i = out
                        .iter()
                        .position(|o| o.known(self.shares).is_some_and(|k| k.1 == unit))?;
                    Some((i, v))
                });
                match same {
                    Some((i, v)) => {
                        if let Tree::Leaf(o, _) = &mut out[i] {
                            *o = extreme(*o, v, f == Func::Min);
                        }
                    }
                    None => out.push(t),
                }
            }
            return Ok(match out.len() {
                1 => out.remove(0),
                _ => Tree::Function(f, out),
            });
        }
        let first = args[0].known(self.shares).map(|k| k.1.to_owned());
        let known: Option<Vec<f64>> = args
            .iter()
            .map(|a| {
                a.known(self.shares)
                    .filter(|k| Some(k.1) == first.as_deref())
                    .map(|k| k.0)
            })
            .collect();
        let (Some(mut v), Some(unit)) = (known, first) else {
            if f == Func::Hypot && args.len() == 1 {
                return Ok(Tree::Function(Func::Abs, vec![args.remove(0)]));
            }
            return Ok(Tree::Function(f, args));
        };
        let turns = matches!(f, Func::Sin | Func::Cos | Func::Tan);
        if turns && unit.is_empty() {
            v[0] = v[0].to_degrees();
        }
        let unit = match f {
            Func::Asin | Func::Acos | Func::Atan | Func::Atan2 => "deg",
            Func::Sign | Func::Progress(_) => "",
            _ if turns => "",
            _ => &*unit,
        };
        Ok(Tree::Leaf(apply(f, &v), unit.into()))
    }

    fn sibling(&self, count: bool) -> Res<Tree> {
        Ok(Tree::Sibling(count))
    }

    fn mix(&self, _: Vec<(Tree, Option<Tree>)>) -> Res<Tree> {
        err()
    }

    fn along(&self) -> Self {
        Texts {
            sized: false,
            shares: true,
        }
    }

    fn anchor(&self, name: Option<Rc<str>>, part: Part<Tree>, fallback: Option<Tree>) -> Res<Tree> {
        let (function, part) = match part {
            Part::Side(side) => (ANCHORS[0], Some(side.as_str().to_owned())),
            Part::Share(Tree::Leaf(v, unit), false) => {
                (ANCHORS[0], Some(with_unit(v as f32, &unit)))
            }
            Part::Share(v, _) => (ANCHORS[0], Some(v.alone())),
            Part::Size(size) => (ANCHORS[1], size.map(|s| s.as_str().to_owned())),
        };
        let fallback = fallback.map(|f| match f {
            Tree::Leaf(v, unit) if v.is_finite() && !unit.is_empty() && &*unit != SIZE => {
                with_unit(v as f32, &unit)
            }
            f => f.alone(),
        });
        let text = crate::anchor::function_text(function, name.as_deref(), part, fallback);
        Ok(Tree::Anchor(text))
    }
}
