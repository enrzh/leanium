//! The values of the `animation-*` and `transition-*` properties.

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use cssparser::{Parser, Token};

use crate::easing::Easing;
use crate::parse::{err, finite, ident, number, Cx, Res};
use crate::properties::{PropertyId, Value};
use crate::shorthands::{Flow, Property};
use crate::values::*;

/// Entries of a list; more animations on one element serve no purpose.
const MAX_ITEMS: usize = 512;
/// A thousand years in ms: longer times are as good as endless.
pub(crate) const MAX_TIME: f64 = 3.2e13;

keywords! {
    /// `animation-direction`.
    AnimationDirection {
        Normal = "normal", Reverse = "reverse", Alternate = "alternate",
        AlternateReverse = "alternate-reverse",
    }
    /// `animation-fill-mode`.
    AnimationFill { None = "none", Forwards = "forwards", Backwards = "backwards", Both = "both", }
    /// `animation-play-state`.
    AnimationPlayState { Running = "running", Paused = "paused", }
    /// `animation-composition`: what a value does to the one below it.
    Composite { Replace = "replace", Add = "add", Accumulate = "accumulate", }
    /// `transition-behavior`.
    TransitionBehavior { Normal = "normal", AllowDiscrete = "allow-discrete", }
}

/// A time in ms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Time(pub f64);

impl Field for Time {
    fn feed<H: Hasher>(&self, h: &mut H) {
        (self.0 + 0.0).to_bits().hash(h)
    }
}

/// An entry of `animation-name`; `None` is `none`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AnimationName(pub Option<Rc<str>>);

impl Field for AnimationName {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.hash(h)
    }
}

/// An entry of `transition-property`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TransitionProperty {
    /// `none`; the only entry then.
    None,
    /// `all`.
    All,
    /// A longhand, a shorthand or a custom property, or something unknown.
    Named(Rc<str>),
}

impl TransitionProperty {
    /// Whether it stands for this longhand.
    pub(crate) fn covers(&self, id: PropertyId, flow: Flow) -> bool {
        match self {
            TransitionProperty::None => false,
            TransitionProperty::All => true,
            TransitionProperty::Named(name) => {
                let Some((property, logical)) = Property::look_up(name) else {
                    return false;
                };
                let mut found = false;
                property.for_each_longhand(|own| {
                    let own = if logical { flow.physical(own) } else { own };
                    found |= own == id;
                });
                found
            }
        }
    }
}

impl Field for TransitionProperty {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.hash(h)
    }
}

/// The entry of a list that repeats to match a longer one.
pub(crate) fn nth<T: Clone>(list: &List<T>, i: usize, initial: T) -> T {
    match list.len() {
        0 => initial,
        n => list[i % n].clone(),
    }
}

fn list<T>(input: &mut Parser, one: impl FnMut(&mut Parser) -> Res<T>) -> Res<List<T>> {
    let v = input.parse_comma_separated(one)?;
    match v.len() <= MAX_ITEMS {
        true => Ok(v.into()),
        false => err(),
    }
}

/// A number in some unit, also as a calculation. The flag is whether it has
/// the unit; a plain number has not.
fn quantity(
    input: &mut Parser,
    unit: &dyn Fn(f32, &str) -> Option<f64>,
    depth: usize,
) -> Res<(f64, bool)> {
    match input.next()?.clone() {
        Token::Number { value, .. } => Ok((f64::from(value), false)),
        Token::Dimension {
            value, unit: name, ..
        } => match unit(value, &name) {
            Some(v) => Ok((v, true)),
            None => err(),
        },
        Token::Ident(name) if depth > 0 => match () {
            _ if name.eq_ignore_ascii_case("infinity") => Ok((f64::INFINITY, false)),
            _ if name.eq_ignore_ascii_case("-infinity") => Ok((f64::NEG_INFINITY, false)),
            _ if name.eq_ignore_ascii_case("nan") => Ok((f64::NAN, false)),
            _ if name.eq_ignore_ascii_case("pi") => Ok((std::f64::consts::PI, false)),
            _ => err(),
        },
        Token::Function(name) if depth < 32 => {
            let is = |s: &str| name.eq_ignore_ascii_case(s);
            if is("calc") || is("-webkit-calc") {
                return input.parse_nested_block(|i| sum(i, unit, depth + 1));
            }
            if !(is("min") || is("max") || is("clamp")) {
                return err();
            }
            let v = input
                .parse_nested_block(|i| i.parse_comma_separated(|i| sum(i, unit, depth + 1)))?;
            if v.iter().any(|x| x.1 != v[0].1) {
                return err();
            }
            let all = v.iter().map(|x| x.0);
            let out = match () {
                _ if is("min") => all.fold(f64::INFINITY, f64::min),
                _ if is("max") => all.fold(f64::NEG_INFINITY, f64::max),
                _ if v.len() == 3 => v[1].0.min(v[2].0).max(v[0].0),
                _ => return err(),
            };
            Ok((out, v[0].1))
        }
        Token::ParenthesisBlock if depth > 0 && depth < 32 => {
            input.parse_nested_block(|i| sum(i, unit, depth + 1))
        }
        _ => err(),
    }
}

fn sum(
    input: &mut Parser,
    unit: &dyn Fn(f32, &str) -> Option<f64>,
    depth: usize,
) -> Res<(f64, bool)> {
    let op = |i: &mut Parser, a: char, b: char| {
        i.try_parse(|i| match i.next() {
            Ok(Token::Delim(c)) if *c == a || *c == b => Ok(*c),
            _ => Err(()),
        })
        .ok()
    };
    let product = |i: &mut Parser| -> Res<(f64, bool)> {
        let mut acc = quantity(i, unit, depth)?;
        while let Some(c) = op(i, '*', '/') {
            let v = quantity(i, unit, depth)?;
            acc = match (acc, v, c) {
                ((a, x), (b, y), '*') if !(x && y) => (a * b, x || y),
                ((a, x), (b, false), '/') => (a / b, x),
                _ => return err(),
            };
        }
        Ok(acc)
    };
    let mut acc = product(input)?;
    while let Some(c) = op(input, '+', '-') {
        let v = product(input)?;
        if v.1 != acc.1 {
            return err();
        }
        acc.0 += if c == '+' { v.0 } else { -v.0 };
    }
    Ok(acc)
}

/// A `<time>`, in ms.
pub(crate) fn time(input: &mut Parser) -> Res<Time> {
    let unit = |v: f32, name: &str| match () {
        _ if name.eq_ignore_ascii_case("s") => Some(f64::from(v) * 1000.0),
        _ if name.eq_ignore_ascii_case("ms") => Some(f64::from(v)),
        _ => None,
    };
    match quantity(input, &unit, 0)? {
        (v, true) if v.is_nan() => Ok(Time(0.0)),
        // Without the noise of numbers with less precision.
        (v, true) => Ok(Time(((v * 1e4).round() / 1e4).clamp(-MAX_TIME, MAX_TIME))),
        _ => err(),
    }
}

fn duration(input: &mut Parser) -> Res<Time> {
    let calculated = matches!(
        input.try_parse(|i| match i.next() {
            Ok(Token::Function(_)) => Err(true),
            _ => Err(false),
        }),
        Err::<(), bool>(true)
    );
    match time(input)? {
        t if t.0 >= 0.0 => Ok(t),
        _ if calculated => Ok(Time(0.0)),
        _ => err(),
    }
}

fn name(input: &mut Parser) -> Res<AnimationName> {
    if let Ok(s) = input.try_parse(|i| i.expect_string_cloned()) {
        return match s.is_empty() {
            true => crate::parse::err(),
            false => Ok(AnimationName(Some((&*s).into()))),
        };
    }
    ident(input, |s| {
        if s.eq_ignore_ascii_case("none") {
            return Some(AnimationName(None));
        }
        let reserved = crate::parse::is_css_wide(s) || s.eq_ignore_ascii_case("default");
        (!reserved).then(|| AnimationName(Some(s.into())))
    })
}

fn count(input: &mut Parser, cx: &Cx) -> Res<f32> {
    if crate::parse::try_word(input, "infinite") {
        return Ok(f32::INFINITY);
    }
    match number(input, cx)? {
        n if n >= 0.0 => Ok(n),
        _ => err(),
    }
}

pub(crate) fn animation_name(i: &mut Parser, _: &Cx) -> Res<List<AnimationName>> {
    list(i, name)
}
pub(crate) fn animation_duration(i: &mut Parser, _: &Cx) -> Res<List<Time>> {
    list(i, |i| match crate::parse::try_word(i, "auto") {
        true => Ok(Time(0.0)),
        false => duration(i),
    })
}
pub(crate) fn durations(i: &mut Parser, _: &Cx) -> Res<List<Time>> {
    list(i, duration)
}
pub(crate) fn delays(i: &mut Parser, _: &Cx) -> Res<List<Time>> {
    list(i, time)
}
pub(crate) fn easings(i: &mut Parser, cx: &Cx) -> Res<List<Easing>> {
    list(i, |i| Easing::read(i, cx))
}
pub(crate) fn counts(i: &mut Parser, cx: &Cx) -> Res<List<f32>> {
    list(i, |i| count(i, cx))
}
pub(crate) fn directions(i: &mut Parser, _: &Cx) -> Res<List<AnimationDirection>> {
    list(i, |i| ident(i, AnimationDirection::from_keyword))
}
pub(crate) fn fills(i: &mut Parser, _: &Cx) -> Res<List<AnimationFill>> {
    list(i, |i| ident(i, AnimationFill::from_keyword))
}
pub(crate) fn play_states(i: &mut Parser, _: &Cx) -> Res<List<AnimationPlayState>> {
    list(i, |i| ident(i, AnimationPlayState::from_keyword))
}
pub(crate) fn composites(i: &mut Parser, _: &Cx) -> Res<List<Composite>> {
    list(i, |i| ident(i, Composite::from_keyword))
}
pub(crate) fn behaviors(i: &mut Parser, _: &Cx) -> Res<List<TransitionBehavior>> {
    list(i, |i| ident(i, TransitionBehavior::from_keyword))
}

fn transition_target(s: &str) -> Option<TransitionProperty> {
    if s.eq_ignore_ascii_case("all") {
        return Some(TransitionProperty::All);
    }
    if crate::parse::is_css_wide(s) || s.eq_ignore_ascii_case("default") {
        return None;
    }
    let name = match s.starts_with("--") {
        true => s.into(),
        false => s.to_ascii_lowercase().into(),
    };
    Some(TransitionProperty::Named(name))
}

pub(crate) fn transition_property(i: &mut Parser, _: &Cx) -> Res<List<TransitionProperty>> {
    if crate::parse::try_word(i, "none") {
        return Ok(vec![TransitionProperty::None].into());
    }
    list(i, |i| {
        ident(i, |s| match s.eq_ignore_ascii_case("none") {
            true => None,
            false => transition_target(s),
        })
    })
}

fn set<T>(to: &mut Option<T>, i: &mut Parser, f: impl FnMut(&mut Parser) -> Res<T>) -> bool {
    if to.is_none() {
        *to = i.try_parse(f).ok();
        return to.is_some();
    }
    false
}

/// The `animation` shorthand.
pub(crate) fn animation(input: &mut Parser, cx: &Cx, out: &mut Vec<Value>) -> Res<()> {
    #[derive(Default)]
    struct One {
        name: Option<AnimationName>,
        duration: Option<Time>,
        delay: Option<Time>,
        easing: Option<Easing>,
        count: Option<f32>,
        direction: Option<AnimationDirection>,
        fill: Option<AnimationFill>,
        state: Option<AnimationPlayState>,
    }
    let all = list(input, |i| {
        let mut o = One::default();
        let mut any = false;
        loop {
            // A word goes to the first property that knows it, the name last.
            let more = set(&mut o.duration, i, |i| {
                match crate::parse::try_word(i, "auto") {
                    true => Ok(Time(0.0)),
                    false => duration(i),
                }
            }) || o.duration.is_some() && set(&mut o.delay, i, time)
                || set(&mut o.easing, i, |i| Easing::read(i, cx))
                || set(&mut o.count, i, |i| count(i, cx))
                || set(&mut o.direction, i, |i| {
                    ident(i, AnimationDirection::from_keyword)
                })
                || set(&mut o.fill, i, |i| ident(i, AnimationFill::from_keyword))
                || set(&mut o.state, i, |i| {
                    ident(i, AnimationPlayState::from_keyword)
                })
                || set(&mut o.name, i, name);
            if !more {
                break;
            }
            any = true;
        }
        match any {
            true => Ok(o),
            false => err(),
        }
    })?;
    macro_rules! part {
        ($f:ident, $default:expr) => {
            all.iter()
                .map(|o| o.$f.clone().unwrap_or($default))
                .collect::<Vec<_>>()
                .into()
        };
    }
    out.extend([
        Value::AnimationName(part!(name, AnimationName(None))),
        Value::AnimationDuration(part!(duration, Time(0.0))),
        Value::AnimationTimingFunction(part!(easing, Easing::Ease)),
        Value::AnimationDelay(part!(delay, Time(0.0))),
        Value::AnimationIterationCount(part!(count, 1.0)),
        Value::AnimationDirection(part!(direction, AnimationDirection::Normal)),
        Value::AnimationFillMode(part!(fill, AnimationFill::None)),
        Value::AnimationPlayState(part!(state, AnimationPlayState::Running)),
        Value::AnimationComposition(List::EMPTY),
    ]);
    Ok(())
}

/// The `transition` shorthand.
pub(crate) fn transition(input: &mut Parser, cx: &Cx, out: &mut Vec<Value>) -> Res<()> {
    #[derive(Default)]
    struct One {
        property: Option<TransitionProperty>,
        duration: Option<Time>,
        delay: Option<Time>,
        easing: Option<Easing>,
        behavior: Option<TransitionBehavior>,
    }
    let all = list(input, |i| {
        let mut o = One::default();
        let mut any = false;
        while set(&mut o.duration, i, duration)
            || o.duration.is_some() && set(&mut o.delay, i, time)
            || set(&mut o.easing, i, |i| Easing::read(i, cx))
            || set(&mut o.behavior, i, |i| {
                ident(i, TransitionBehavior::from_keyword)
            })
            || set(&mut o.property, i, |i| {
                ident(i, |s| match s.eq_ignore_ascii_case("none") {
                    true => Some(TransitionProperty::None),
                    false => transition_target(s),
                })
            })
        {
            any = true;
        }
        match any {
            true => Ok(o),
            false => err(),
        }
    })?;
    if all.len() > 1
        && all
            .iter()
            .any(|o| o.property == Some(TransitionProperty::None))
    {
        return err();
    }
    macro_rules! part {
        ($f:ident, $default:expr) => {
            all.iter()
                .map(|o| o.$f.clone().unwrap_or($default))
                .collect::<Vec<_>>()
                .into()
        };
    }
    out.extend([
        Value::TransitionProperty(part!(property, TransitionProperty::All)),
        Value::TransitionDuration(part!(duration, Time(0.0))),
        Value::TransitionTimingFunction(part!(easing, Easing::Ease)),
        Value::TransitionDelay(part!(delay, Time(0.0))),
        Value::TransitionBehavior(part!(behavior, TransitionBehavior::Normal)),
    ]);
    Ok(())
}

/// Bounded to what computing with it needs.
pub(crate) fn finite_time(v: f64) -> f64 {
    match v.is_nan() {
        true => 0.0,
        false => v.clamp(-MAX_TIME, MAX_TIME),
    }
}

/// An iteration count that can be computed with; infinity stays.
pub(crate) fn finite_count(v: f64) -> f64 {
    match v {
        v if v.is_nan() || v < 0.0 => 0.0,
        v if v.is_infinite() => v,
        v => v.min(f64::from(finite(f32::MAX)) * 100.0),
    }
}
