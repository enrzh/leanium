//! Media queries and `@supports` conditions.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cssparser::{Parser, Token};

use crate::containers::{Containers, QuerySize, Questions};
use crate::parse::{self as p, err, Cx, Env, Res};
use crate::properties::{ComputedStyle, TextStyle};
use crate::values::ContainerNames;
use crate::{ColorScheme, MediaType, StyleContext};

/// Deepest nesting of parentheses in a condition.
const MAX_DEPTH: u32 = 32;

/// A comma-separated media query list. Empty matches everything.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaQueryList(Vec<Query>);

#[derive(Clone, Debug, PartialEq)]
struct Query {
    negated: bool,
    /// `None` is `all`.
    media: Option<Media>,
    condition: Option<Condition>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Media {
    Screen,
    Print,
    /// Never matches.
    Other,
}

#[derive(Clone, Debug, PartialEq)]
enum Condition {
    Not(Box<Condition>),
    And(Vec<Condition>),
    Or(Vec<Condition>),
    /// A range test: feature value (op) constant.
    Range(Feature, Op, f32),
    /// The same with a length, for the size of a container.
    Length(Feature, Op, Amount),
    /// A test whose outcome is known, such as `(hover: hover)`.
    Fixed(bool),
    /// `(prefers-color-scheme: dark)` when true.
    Dark(bool),
    /// `(prefers-reduced-motion: reduce)` when true.
    ReducedMotion(bool),
    /// `(orientation: landscape)` when true.
    Landscape(bool),
    /// `style(--name: value)` or `style(--name)` in a container query.
    Custom(Rc<str>, Option<Rc<str>>),
    /// Not understood: false, and its negation is false too.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Feature {
    Width,
    Height,
    AspectRatio,
    /// Device pixels per CSS px.
    Resolution,
}

/// A length whose font sizes are not known yet: parts in px, em and rem.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Amount {
    px: f32,
    em: f32,
    rem: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Eq,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Op {
    fn holds(self, actual: f32, v: f32) -> bool {
        match self {
            Op::Eq => (actual - v).abs() < 1e-4,
            Op::Lt => actual < v,
            Op::Le => actual <= v,
            Op::Gt => actual > v,
            Op::Ge => actual >= v,
        }
    }
}

impl MediaQueryList {
    /// Parses a list, such as the value of a `media` attribute. Queries that
    /// cannot be parsed match nothing.
    pub fn parse(text: &str) -> MediaQueryList {
        parse_list(&mut Parser::new(text))
    }

    /// Whether the list matches everything because nothing is in it.
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether the list matches.
    pub fn matches(&self, cx: &StyleContext) -> bool {
        self.0.is_empty() || self.0.iter().any(|q| q.matches(cx))
    }
}

impl Query {
    fn matches(&self, cx: &StyleContext) -> bool {
        let media = match self.media {
            None => true,
            Some(Media::Screen) => cx.media == MediaType::Screen,
            Some(Media::Print) => cx.media == MediaType::Print,
            Some(Media::Other) => false,
        };
        let condition = self.condition.as_ref().map_or(Some(true), |c| c.eval(cx));
        match condition {
            Some(c) => (media && c) != self.negated,
            None => false,
        }
    }
}

impl Condition {
    /// Three-valued: `None` is unknown.
    fn eval(&self, cx: &StyleContext) -> Option<bool> {
        self.walk(&|c| c.test(cx))
    }

    /// Combines what `leaf` says about the parts.
    fn walk(&self, leaf: &dyn Fn(&Condition) -> Option<bool>) -> Option<bool> {
        match self {
            Condition::Not(c) => c.walk(leaf).map(|b| !b),
            Condition::And(v) => {
                let r: Vec<_> = v.iter().map(|c| c.walk(leaf)).collect();
                if r.contains(&Some(false)) {
                    Some(false)
                } else if r.contains(&None) {
                    None
                } else {
                    Some(true)
                }
            }
            Condition::Or(v) => {
                let r: Vec<_> = v.iter().map(|c| c.walk(leaf)).collect();
                if r.contains(&Some(true)) {
                    Some(true)
                } else if r.contains(&None) {
                    None
                } else {
                    Some(false)
                }
            }
            c => leaf(c),
        }
    }

    fn test(&self, cx: &StyleContext) -> Option<bool> {
        let (w, h) = cx.viewport;
        match self {
            Condition::Range(f, op, v) => {
                let actual = match f {
                    Feature::Width => w,
                    Feature::Height => h,
                    Feature::AspectRatio => w / h.max(f32::MIN_POSITIVE),
                    Feature::Resolution => cx.device_pixel_ratio,
                };
                Some(op.holds(actual, *v))
            }
            Condition::Fixed(b) => Some(*b),
            Condition::ReducedMotion(r) => Some(cx.reduced_motion == *r),
            Condition::Dark(d) => Some((cx.color_scheme == ColorScheme::Dark) == *d),
            Condition::Landscape(l) => Some((w > h) == *l),
            _ => None,
        }
    }

    /// The number of parts that [`walk`](Self::walk) asks for.
    fn count(&self) -> usize {
        match self {
            Condition::Not(c) => c.count(),
            Condition::And(v) | Condition::Or(v) => v.iter().map(Condition::count).sum(),
            _ => 1,
        }
    }

    fn any(&self, test: &dyn Fn(&Condition) -> bool) -> bool {
        match self {
            Condition::Not(c) => c.any(test),
            Condition::And(v) | Condition::Or(v) => v.iter().any(|c| c.any(test)),
            c => test(c),
        }
    }
}

/// The condition of an `@container` rule, and those it is in. For custom
/// properties every element is a container, so the parent answers; the size
/// is that of the nearest container that has one.
#[derive(Debug)]
pub(crate) struct StyleQuery {
    pub outer: Option<Rc<StyleQuery>>,
    name: Option<Rc<str>>,
    condition: Condition,
    /// Whether it asks for a size, and for the height.
    size: bool,
    height: bool,
    /// Whether it asks for custom properties.
    custom: bool,
}

impl StyleQuery {
    /// Reads all of the prelude. `None` if the rule can never apply.
    pub fn parse(input: &mut Parser, outer: Option<&Rc<StyleQuery>>) -> Option<StyleQuery> {
        let name = input.try_parse(|i| -> Res<Rc<str>> {
            let name = i.expect_ident_cloned()?;
            match ["none", "and", "or", "not"]
                .iter()
                .any(|w| name.eq_ignore_ascii_case(w))
            {
                true => err(),
                false => Ok((&*name).into()),
            }
        });
        let condition = input
            .try_parse(|i| -> Res<Condition> {
                let c = condition(i, 0, &container_feature)?;
                i.expect_exhausted()?;
                Ok(c)
            })
            .ok();
        while input.next().is_ok() {}
        let condition = condition?;
        let size = condition.any(&|c| {
            matches!(
                c,
                Condition::Range(..) | Condition::Length(..) | Condition::Landscape(_)
            )
        });
        let height = condition.any(&|c| match c {
            Condition::Length(f, ..) => *f == Feature::Height,
            c => matches!(c, Condition::Range(..) | Condition::Landscape(_)),
        });
        let custom = condition.any(&|c| matches!(c, Condition::Custom(..)));
        // The names of elements without a size are not kept.
        (size || custom && name.is_err()).then(|| StyleQuery {
            outer: outer.cloned(),
            name: name.ok(),
            condition,
            size,
            height,
            custom,
        })
    }

    /// Calls `f` with the custom properties it or those around it ask for.
    pub fn names(&self, f: &mut dyn FnMut(&str)) {
        if self.custom {
            let f = RefCell::new(&mut *f);
            self.condition.any(&|c| {
                if let Condition::Custom(name, _) = c {
                    (f.borrow_mut())(name);
                }
                false
            });
        }
        if let Some(o) = &self.outer {
            o.names(f);
        }
    }

    /// Whether it asks for a size.
    pub fn asks_size(&self) -> bool {
        self.size
    }

    /// Whether a container with these names can answer.
    pub fn is_for(&self, names: &ContainerNames, has_height: bool) -> bool {
        self.name.as_ref().is_none_or(|n| names.has(n)) && (has_height || !self.height)
    }

    /// How many bytes an answer takes: one if it only depends on the
    /// container, otherwise one for each part.
    pub fn answer_len(&self) -> usize {
        match self.custom {
            false => 1,
            true => self.condition.count(),
        }
    }

    /// Appends the answer of a container.
    pub fn ask(&self, size: Option<&QuerySize>, rem: f32, out: &mut Vec<u8>) {
        let Some(s) = size else {
            let len = out.len() + self.answer_len();
            return out.resize(len, NOBODY);
        };
        let leaf = |c: &Condition| match c {
            Condition::Length(f, op, v) => {
                let actual = match f {
                    Feature::Width => s.width,
                    _ => s.height?,
                };
                Some(op.holds(actual, v.px + v.em * s.em + v.rem * rem))
            }
            Condition::Range(Feature::AspectRatio, op, v) => {
                Some(op.holds(s.width / s.height?.max(f32::MIN_POSITIVE), *v))
            }
            Condition::Landscape(l) => Some((s.width > s.height?) == *l),
            Condition::Fixed(b) => Some(*b),
            _ => None,
        };
        if !self.custom {
            // Unlike the parts, all of it is just true or not.
            return out.push(match self.condition.walk(&leaf) {
                Some(true) => YES,
                _ => NOBODY,
            });
        }
        let parts = RefCell::new(out);
        self.condition.walk(&|c| {
            let answer = leaf(c);
            parts.borrow_mut().push(match answer {
                None => UNKNOWN,
                Some(false) => NO,
                Some(true) => YES,
            });
            answer
        });
    }

    /// Whether the rule applies to children of an element with this style.
    pub fn matches(
        &self,
        parent: &ComputedStyle,
        containers: &Containers,
        questions: &Questions,
    ) -> bool {
        let answer = match self.size {
            true => containers.answer(questions, parent.text.container, self),
            false => &[],
        };
        let own = if self.custom {
            let part = Cell::new(0);
            let leaf = |c: &Condition| {
                let given = answer.get(part.replace(part.get() + 1));
                if let Condition::Custom(name, want) = c {
                    let has = parent.custom.as_ref().and_then(|c| c.get(name));
                    return Some(match want {
                        None => has.is_some(),
                        Some(v) if v.eq_ignore_ascii_case("initial") => has.is_none(),
                        Some(v) => {
                            has.is_some_and(|h| h.split_whitespace().eq(v.split_whitespace()))
                        }
                    });
                }
                match *given? {
                    YES => Some(true),
                    NO => Some(false),
                    _ => None,
                }
            };
            !(self.size && matches!(answer.first(), None | Some(&NOBODY)))
                && self.condition.walk(&leaf) == Some(true)
        } else {
            answer.first() == Some(&YES)
        };
        own && self
            .outer
            .as_ref()
            .is_none_or(|o| o.matches(parent, containers, questions))
    }
}

/// Parts of an answer; the last one if there is no container to answer.
const UNKNOWN: u8 = 0;
const NO: u8 = 1;
const YES: u8 = 2;
const NOBODY: u8 = 3;

/// What is in one pair of parentheses of a container query.
fn container_feature(input: &mut Parser, function: Option<&str>) -> Condition {
    let Some(f) = function else {
        return match input.try_parse(|i| plain_feature(i, true)) {
            Ok(c) => c,
            Err(_) => input
                .try_parse(|i| range_feature(i, true))
                .unwrap_or(Condition::Unknown),
        };
    };
    if !f.eq_ignore_ascii_case("style") {
        return consume_unknown(input);
    }
    match input.try_parse(custom_feature) {
        Ok(c) => c,
        Err(_) => condition(input, 1, &|i, function| match function {
            None => i.try_parse(custom_feature).unwrap_or(Condition::Unknown),
            Some(_) => Condition::Unknown,
        })
        .unwrap_or(Condition::Unknown),
    }
}

fn custom_feature(input: &mut Parser) -> Res<Condition> {
    let name = input.expect_ident_cloned()?;
    if !name.starts_with("--") {
        return err();
    }
    let name = (&*name).into();
    if input.is_exhausted() {
        return Ok(Condition::Custom(name, None));
    }
    input.expect_colon()?;
    let start = input.position();
    while input.next().is_ok() {}
    let value = input.slice_from(start).trim();
    // References would have to be resolved on the container.
    if crate::vars::has_substitution(value) {
        return Ok(Condition::Unknown);
    }
    Ok(Condition::Custom(name, Some(value.into())))
}

pub(crate) fn parse_list(input: &mut Parser) -> MediaQueryList {
    if input.is_exhausted() {
        return MediaQueryList::default();
    }
    let never = Query {
        negated: false,
        media: Some(Media::Other),
        condition: None,
    };
    let list = input.parse_comma_separated(|i| -> Res<Query> {
        let q = i.try_parse(parse_query);
        Ok(match q {
            Ok(q) if i.is_exhausted() => q,
            _ => {
                while i.next().is_ok() {}
                never.clone()
            }
        })
    });
    MediaQueryList(list.unwrap_or_else(|_| vec![never]))
}

fn parse_query(input: &mut Parser) -> Res<Query> {
    let typed = input.try_parse(|i| -> Res<(bool, Option<Media>)> {
        let mut word = i.expect_ident_cloned()?;
        let negated = word.eq_ignore_ascii_case("not");
        if negated || word.eq_ignore_ascii_case("only") {
            word = i.expect_ident_cloned()?;
        }
        let is = |s: &str| word.eq_ignore_ascii_case(s);
        if is("and") || is("or") || is("not") || is("only") || is("layer") {
            return err();
        }
        let media = match () {
            _ if is("all") => None,
            _ if is("screen") => Some(Media::Screen),
            _ if is("print") => Some(Media::Print),
            _ => Some(Media::Other),
        };
        Ok((negated, media))
    });
    let Ok((negated, media)) = typed else {
        return Ok(Query {
            negated: false,
            media: None,
            condition: Some(condition(input, 0, &feature)?),
        });
    };
    let mut parts = Vec::new();
    while p::try_word(input, "and") {
        parts.push(in_parens(input, 0, &feature)?);
    }
    let condition = (!parts.is_empty()).then_some(Condition::And(parts));
    Ok(Query {
        negated,
        media,
        condition,
    })
}

type Leaf<'f> = &'f dyn Fn(&mut Parser, Option<&str>) -> Condition;

/// `not X`, `X and Y and ...`, `X or Y or ...`.
fn condition(input: &mut Parser, depth: u32, leaf: Leaf) -> Res<Condition> {
    if depth > MAX_DEPTH {
        return err();
    }
    if p::try_word(input, "not") {
        return Ok(Condition::Not(Box::new(in_parens(input, depth, leaf)?)));
    }
    let first = in_parens(input, depth, leaf)?;
    for (word, all) in [("and", true), ("or", false)] {
        if p::try_word(input, word) {
            let mut v = vec![first, in_parens(input, depth, leaf)?];
            while p::try_word(input, word) {
                v.push(in_parens(input, depth, leaf)?);
            }
            return Ok(if all {
                Condition::And(v)
            } else {
                Condition::Or(v)
            });
        }
    }
    Ok(first)
}

fn in_parens(input: &mut Parser, depth: u32, leaf: Leaf) -> Res<Condition> {
    let function = match input.next()?.clone() {
        Token::ParenthesisBlock => None,
        Token::Function(name) => Some(name),
        _ => return err(),
    };
    input.parse_nested_block(|i| {
        if function.is_none() {
            let nested = i.try_parse(|i| -> Res<Condition> {
                let c = condition(i, depth + 1, leaf)?;
                i.expect_exhausted()?;
                Ok(c)
            });
            if nested.is_ok() {
                return nested;
            }
        }
        let c = leaf(i, function.as_deref());
        if i.is_exhausted() {
            return Ok(c);
        }
        while i.next().is_ok() {}
        Ok(Condition::Unknown)
    })
}

fn feature(input: &mut Parser, function: Option<&str>) -> Condition {
    if function.is_some() {
        while input.next().is_ok() {}
        return Condition::Unknown;
    }
    match input.try_parse(|i| plain_feature(i, false)) {
        Ok(c) => c,
        Err(_) => input
            .try_parse(|i| range_feature(i, false))
            .unwrap_or(Condition::Unknown),
    }
}

fn range_name(name: &str, container: bool) -> Option<Feature> {
    let is = |s: &str| name.eq_ignore_ascii_case(s);
    if container {
        return Some(match () {
            _ if is("width") || is("inline-size") => Feature::Width,
            _ if is("height") || is("block-size") => Feature::Height,
            _ if is("aspect-ratio") => Feature::AspectRatio,
            _ => return None,
        });
    }
    Some(match () {
        _ if is("width") || is("device-width") => Feature::Width,
        _ if is("height") || is("device-height") => Feature::Height,
        _ if is("aspect-ratio") || is("device-aspect-ratio") => Feature::AspectRatio,
        _ if is("resolution") || is("-webkit-device-pixel-ratio") || is("device-pixel-ratio") => {
            Feature::Resolution
        }
        _ => return None,
    })
}

/// A length in px, a ratio or a resolution in dppx.
fn feature_value(input: &mut Parser, f: Feature) -> Res<f32> {
    let env = Env::default();
    let text = TextStyle::default();
    // Relative lengths in queries refer to the initial font size.
    let cx = Cx::probe(&env, &text);
    match f {
        Feature::Width | Feature::Height => p::length(input, &cx),
        Feature::AspectRatio => {
            let a = p::positive_number(input, &cx)?;
            let b = if input.try_parse(|i| i.expect_delim('/')).is_ok() {
                p::positive_number(input, &cx)?
            } else {
                1.0
            };
            Ok(a / b.max(f32::MIN_POSITIVE))
        }
        Feature::Resolution => match input.next()? {
            Token::Number { value, .. } => Ok(*value),
            Token::Dimension { value, unit, .. } => match () {
                _ if unit.eq_ignore_ascii_case("dppx") || unit.eq_ignore_ascii_case("x") => {
                    Ok(*value)
                }
                _ if unit.eq_ignore_ascii_case("dpi") => Ok(*value / 96.0),
                _ if unit.eq_ignore_ascii_case("dpcm") => Ok(*value * 2.54 / 96.0),
                _ => err(),
            },
            _ => err(),
        },
    }
}

/// Reads a value and tests a feature with it.
fn range(input: &mut Parser, f: Feature, op: Op, container: bool) -> Res<Condition> {
    if !container || !matches!(f, Feature::Width | Feature::Height) {
        return Ok(Condition::Range(f, op, feature_value(input, f)?));
    }
    // Font sizes are those of the container, so take the value apart.
    let env = Env::default();
    let text = TextStyle::default();
    let state = input.state();
    let mut read = |em: f32, rem: f32| {
        input.reset(&state);
        let cx = Cx {
            em,
            rem,
            ..Cx::probe(&env, &text)
        };
        p::length(input, &cx)
    };
    let (px, rem, em) = (read(0.0, 0.0)?, read(0.0, 1.0)?, read(1.0, 0.0)?);
    let amount = Amount {
        px,
        em: em - px,
        rem: rem - px,
    };
    Ok(Condition::Length(f, op, amount))
}

/// `(name)` or `(name: value)`.
fn plain_feature(input: &mut Parser, container: bool) -> Res<Condition> {
    let name = input.expect_ident()?.to_ascii_lowercase();
    let boolean = input.is_exhausted();
    if !boolean {
        input.expect_colon()?;
    }
    // `min-` / `max-`, also behind a `-webkit-` prefix.
    let (vendor, rest) = match name.strip_prefix("-webkit-") {
        Some(r) => ("-webkit-", r),
        None => ("", name.as_str()),
    };
    let (op, bare) = if let Some(b) = rest.strip_prefix("min-") {
        (Op::Ge, b)
    } else if let Some(b) = rest.strip_prefix("max-") {
        (Op::Le, b)
    } else {
        (Op::Eq, rest)
    };
    if let Some(f) = range_name(&format!("{vendor}{bare}"), container) {
        if boolean {
            let zero = Amount {
                px: 0.0,
                em: 0.0,
                rem: 0.0,
            };
            return match op {
                Op::Eq if container && f != Feature::AspectRatio => {
                    Ok(Condition::Length(f, Op::Gt, zero))
                }
                Op::Eq => Ok(Condition::Range(f, Op::Gt, 0.0)),
                _ => err(),
            };
        }
        let c = range(input, f, op, container)?;
        input.expect_exhausted()?;
        return Ok(c);
    }
    if container && name != "orientation" {
        return err();
    }
    // Discrete features: the value that is true here, and whether the bare
    // feature name is true.
    let (current, truthy) = match name.as_str() {
        "orientation" => {
            if boolean {
                return Ok(Condition::Fixed(true));
            }
            let v = input.expect_ident_cloned()?;
            return Ok(Condition::Landscape(v.eq_ignore_ascii_case("landscape")));
        }
        "prefers-color-scheme" => {
            if boolean {
                return Ok(Condition::Fixed(true));
            }
            let v = input.expect_ident_cloned()?;
            return match () {
                _ if v.eq_ignore_ascii_case("dark") => Ok(Condition::Dark(true)),
                _ if v.eq_ignore_ascii_case("light") => Ok(Condition::Dark(false)),
                _ => err(),
            };
        }
        "hover" | "any-hover" => ("hover", true),
        "pointer" | "any-pointer" => ("fine", true),
        "prefers-reduced-motion" => {
            if boolean {
                return Ok(Condition::ReducedMotion(true));
            }
            let v = input.expect_ident_cloned()?;
            return match () {
                _ if v.eq_ignore_ascii_case("reduce") => Ok(Condition::ReducedMotion(true)),
                _ if v.eq_ignore_ascii_case("no-preference") => Ok(Condition::ReducedMotion(false)),
                _ => err(),
            };
        }
        "prefers-reduced-transparency" | "prefers-reduced-data" | "prefers-contrast" => {
            ("no-preference", false)
        }
        "forced-colors" | "inverted-colors" | "scripting" => ("none", false),
        "color-gamut" => ("srgb", true),
        "dynamic-range" | "video-dynamic-range" => ("standard", true),
        "update" => ("fast", true),
        "display-mode" => ("browser", true),
        "overflow-block" | "overflow-inline" => ("scroll", true),
        "scan" => ("progressive", true),
        "color" | "min-color" => ("", true),
        "color-index" | "monochrome" | "grid" | "-ms-high-contrast" => ("0", false),
        _ => return Ok(consume_unknown(input)),
    };
    if boolean {
        return Ok(Condition::Fixed(truthy));
    }
    let hit = match input.next()?.clone() {
        Token::Ident(v) => v.eq_ignore_ascii_case(current),
        Token::Number { value, .. } => match name.as_str() {
            "color" => value == 8.0,
            "min-color" => value <= 8.0,
            _ => value == 0.0,
        },
        _ => false,
    };
    Ok(Condition::Fixed(hit))
}

fn consume_unknown(input: &mut Parser) -> Condition {
    while input.next().is_ok() {}
    Condition::Unknown
}

fn operator(input: &mut Parser) -> Res<Op> {
    let op = match input.next()? {
        Token::Delim('=') => return Ok(Op::Eq),
        Token::Delim('<') => (Op::Lt, Op::Le),
        Token::Delim('>') => (Op::Gt, Op::Ge),
        _ => return err(),
    };
    let or_equal = input
        .try_parse(|i| match i.next_including_whitespace() {
            Ok(Token::Delim('=')) => Ok(()),
            _ => Err(()),
        })
        .is_ok();
    Ok(if or_equal { op.1 } else { op.0 })
}

fn flip(op: Op) -> Op {
    match op {
        Op::Eq => Op::Eq,
        Op::Lt => Op::Gt,
        Op::Le => Op::Ge,
        Op::Gt => Op::Lt,
        Op::Ge => Op::Le,
    }
}

/// `(width >= 600px)`, `(600px <= width)`, `(400px <= width <= 700px)`.
fn range_feature(input: &mut Parser, container: bool) -> Res<Condition> {
    let range_name = |n: &str| range_name(n, container);
    if let Some(f) = p::try_ident(input, range_name) {
        let op = operator(input)?;
        return range(input, f, op, container);
    }
    // The value comes first; find the feature name to know how to read it.
    let state = input.state();
    let f = loop {
        match input.next()? {
            Token::Ident(name) => match range_name(name) {
                Some(f) => break f,
                None => return err(),
            },
            _ => continue,
        }
    };
    input.reset(&state);
    // The operator is on the other side of it.
    let mut first = range(input, f, Op::Eq, container)?;
    let turned = flip(operator(input)?);
    if let Condition::Range(_, op, _) | Condition::Length(_, op, _) = &mut first {
        *op = turned;
    }
    input.expect_ident()?;
    if input.is_exhausted() {
        return Ok(first);
    }
    let op = operator(input)?;
    Ok(Condition::And(vec![first, range(input, f, op, container)?]))
}

/// Evaluates the condition of an `@supports` rule, as `CSS.supports(text)`
/// does. That one also takes a declaration without parentheses.
pub fn supports_condition(text: &str) -> bool {
    let whole = |text: &str| supports_prelude(&mut Parser::new(text)).unwrap_or(false);
    whole(text) || whole(&format!("({text})"))
}

/// Evaluates an `@supports` prelude.
pub(crate) fn supports_prelude(input: &mut Parser) -> Res<bool> {
    let c = condition(input, 0, &|i, function| {
        let start = i.position();
        match function {
            Some(f) if f.eq_ignore_ascii_case("selector") => {
                Condition::Fixed(i.try_parse(crate::selector::parse_selectors).is_ok())
            }
            Some(_) => {
                while i.next().is_ok() {}
                Condition::Fixed(false)
            }
            None => {
                let Ok(name) = i.try_parse(|i| -> Res<_> {
                    let n = i.expect_ident_cloned()?;
                    i.expect_colon()?;
                    Ok(n)
                }) else {
                    return Condition::Unknown;
                };
                while i.next().is_ok() {}
                let text = i.slice_from(start);
                let value = text.split_once(':').map_or("", |v| v.1);
                Condition::Fixed(crate::declarations::supports_property(&name, value))
            }
        }
    })?;
    input.expect_exhausted()?;
    // Nothing in here depends on the context.
    Ok(c.eval(&StyleContext::new(0.0, 0.0)) == Some(true))
}
