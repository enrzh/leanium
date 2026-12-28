//! Media queries and `@supports` conditions.

use std::cell::{Cell, RefCell};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use cssparser::{Parser, Token};

use crate::attr;
use crate::calc::{self, Kind};
use crate::containers::{Containers, QuerySize, Questions};
use crate::declarations::Wide;
use crate::parse::Blanks;
use crate::parse::{self as p, err, Cx, Env, Res};
use crate::properties::{ComputedStyle, TextStyle};
use crate::rules::Keyed;
use crate::selector::{supports_strictly, Namespaces};
use crate::typed;
use crate::values::ContainerNames;
use crate::vars::{has_attr, has_substitution, substitute, Values};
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
    /// `style(--name > 3px)`: two texts that are compared as values.
    Compare(Rc<str>, Op, Rc<str>),
    /// Not understood: false, and its negation is false too.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Feature {
    Width,
    Height,
    AspectRatio,
    ScreenWidth,
    ScreenHeight,
    ScreenRatio,
    /// Device pixels per CSS px.
    Resolution,
    /// The same as a number.
    PixelRatio,
    /// Something of the screen that never changes.
    Known(i16),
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
    pub(crate) fn depends_on_size(&self) -> bool {
        fn sized(c: &Condition) -> bool {
            match c {
                Condition::Not(inner) => sized(inner),
                Condition::And(all) | Condition::Or(all) => all.iter().any(sized),
                Condition::Landscape(_) => true,
                Condition::Range(f, ..) | Condition::Length(f, ..) => matches!(
                    f,
                    Feature::Width
                        | Feature::Height
                        | Feature::AspectRatio
                        | Feature::ScreenWidth
                        | Feature::ScreenHeight
                        | Feature::ScreenRatio
                ),
                _ => false,
            }
        }
        self.0
            .iter()
            .any(|q| q.condition.as_ref().is_some_and(sized))
    }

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
                let screen = cx.screen.unwrap_or(cx.viewport);
                let actual = match f {
                    Feature::Width => w,
                    Feature::Height => h,
                    Feature::AspectRatio => w / h.max(f32::MIN_POSITIVE),
                    Feature::ScreenWidth => screen.0,
                    Feature::ScreenHeight => screen.1,
                    Feature::ScreenRatio => screen.0 / screen.1.max(f32::MIN_POSITIVE),
                    Feature::Resolution | Feature::PixelRatio => cx.device_pixel_ratio,
                    Feature::Known(v) => f32::from(*v),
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
    /// The one after a comma: one of them has to hold.
    pub next: Option<Rc<StyleQuery>>,
    name: Option<Rc<str>>,
    condition: Condition,
    /// Whether it asks for a size, and for the height.
    size: bool,
    height: bool,
    /// Whether it asks for custom properties.
    custom: bool,
}

/// Whether a container can have this name.
pub(crate) fn is_container_name(name: &str) -> bool {
    let words = ["none", "and", "or", "not"];
    !words.iter().any(|w| name.eq_ignore_ascii_case(w)) && !p::is_css_wide(name)
}

impl StyleQuery {
    /// Reads all of the prelude. `None` if the rule can never apply.
    pub fn parse(input: &mut Parser, outer: Option<&Rc<StyleQuery>>) -> Res<Option<StyleQuery>> {
        let all = input.parse_comma_separated(StyleQuery::one)?;
        if all.len() > MAX_DEPTH as usize {
            return err();
        }
        let mut first: Option<StyleQuery> = None;
        for mut q in all.into_iter().flatten().rev() {
            q.next = first.map(Rc::new);
            first = Some(q);
        }
        if let Some(q) = &mut first {
            q.outer = outer.cloned();
        }
        Ok(first)
    }

    /// Takes out what refers to attributes of the container, which nobody can
    /// tell from its style. Custom properties with the returned names and
    /// texts, set for all elements, stand for it.
    pub fn take_attributes(&mut self) -> Vec<(String, Rc<str>)> {
        fn visit(c: &mut Condition, f: &mut dyn FnMut(&mut Rc<str>)) {
            match c {
                Condition::Not(c) => visit(c, f),
                Condition::And(v) | Condition::Or(v) => v.iter_mut().for_each(|c| visit(c, f)),
                Condition::Custom(_, Some(v)) => f(v),
                Condition::Compare(a, _, b) => [a, b].into_iter().for_each(f),
                _ => {}
            }
        }
        let mut out = Vec::new();
        let mut at = Some(self);
        while let Some(q) = at {
            visit(&mut q.condition, &mut |text| {
                if has_attr(text) {
                    // Equal ones may share it.
                    let mut h = Keyed::default();
                    text.hash(&mut h);
                    let name = format!("--\u{e000}{:x}", h.finish());
                    let instead = format!("var({name})").into();
                    out.push((name, std::mem::replace(text, instead)));
                }
            });
            at = q.next.as_mut().and_then(Rc::get_mut);
        }
        out
    }

    fn one(input: &mut Parser) -> Res<Option<StyleQuery>> {
        let name = input.try_parse(|i| -> Res<Rc<str>> {
            let name = i.expect_ident_cloned()?;
            match is_container_name(&name) {
                true => Ok((&*name).into()),
                false => err(),
            }
        });
        let name = name.ok();
        // The names of elements without a size are not kept.
        if name.is_some() && input.is_exhausted() {
            return Ok(None);
        }
        let condition = condition(input, 0, &container_feature)?;
        input.expect_exhausted()?;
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
        let custom =
            condition.any(&|c| matches!(c, Condition::Custom(..) | Condition::Compare(..)));
        // No container is one for a query with something unknown in it.
        let fine = !condition.any(&|c| *c == Condition::Unknown);
        let fine = fine && (size || custom && name.is_none());
        Ok(fine.then_some(StyleQuery {
            outer: None,
            next: None,
            name,
            condition,
            size,
            height,
            custom,
        }))
    }

    /// Calls `f` with the custom properties it or those around it ask for.
    pub fn names(&self, f: &mut dyn FnMut(&str)) {
        if self.custom {
            let f = RefCell::new(&mut *f);
            self.condition.any(&|c| {
                let add = |text: &str| dashed(&mut Parser::new(text), 0, &mut **f.borrow_mut());
                match c {
                    Condition::Custom(name, value) => {
                        add(name);
                        value.iter().for_each(|v| add(v));
                    }
                    Condition::Compare(a, _, b) => [a, b].into_iter().for_each(|t| add(t)),
                    _ => {}
                }
                false
            });
        }
        if let Some(n) = &self.next {
            n.names(f);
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
        let mut all = std::iter::successors(Some(self), |q| q.next.as_deref());
        all.any(|q| q.holds(parent, containers, questions))
            && self
                .outer
                .as_ref()
                .is_none_or(|o| o.matches(parent, containers, questions))
    }

    fn holds(
        &self,
        parent: &ComputedStyle,
        containers: &Containers,
        questions: &Questions,
    ) -> bool {
        let answer = match self.size {
            true => containers.answer(questions, parent.text.container, self),
            false => &[],
        };
        if self.custom {
            let get = |name: &str| parent.custom.as_ref().and_then(|c| c.get(name)).cloned();
            let env = Env::default();
            let cx = Cx {
                em: parent.text.font_size,
                ..Cx::probe(&env, &parent.text)
            };
            let side = |text: &str| quantity(&amount(text, &mut { get }, &Cell::new(false))?, &cx);
            let part = Cell::new(0);
            let leaf = |c: &Condition| {
                let given = answer.get(part.replace(part.get() + 1));
                if let Condition::Compare(a, op, b) = c {
                    return compare(side(a)?, *op, side(b)?);
                }
                if let Condition::Custom(name, want) = c {
                    let has = get(name);
                    let has = has.as_deref().map(attr::plain);
                    let want = match want {
                        Some(v) if has_substitution(v) => {
                            // Without a value it is like `initial`.
                            let v = substitute(v, &mut { get });
                            Some(v.map_or_else(|| "initial".into(), |v| attr::strip(&v).into()))
                        }
                        want => want.clone(),
                    };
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
        }
    }
}

/// Calls `f` with everything that may be the name of a custom property.
fn dashed(input: &mut Parser, depth: u32, f: &mut dyn FnMut(&str)) {
    while let Ok(token) = input.next() {
        match token {
            Token::Ident(name) if name.starts_with("--") => f(name),
            Token::Function(_)
            | Token::ParenthesisBlock
            | Token::SquareBracketBlock
            | Token::CurlyBracketBlock
                if depth < MAX_DEPTH =>
            {
                // What is inside cannot fail.
                let _ = input.parse_nested_block(|i| -> Res<()> {
                    dashed(i, depth + 1, f);
                    Ok(())
                });
            }
            _ => {}
        }
    }
}

/// A side of a comparison: its value, and of what; `None` is a percentage.
type Quantity = (Option<Kind>, f64);

/// The text of a side of a comparison, which may be the name of a property.
/// `marked` becomes true if it comes from an attribute.
fn amount(text: &str, values: &mut dyn Values, marked: &Cell<bool>) -> Option<Rc<str>> {
    let new = match () {
        _ if text.starts_with("--") => values.var(text)?,
        _ if has_substitution(text) => substitute(text, values)?.into(),
        _ => return Some(text.into()),
    };
    if !attr::is_marked(&new) {
        return Some(new);
    }
    marked.set(true);
    Some(attr::strip(attr::plain(&new)).into())
}

fn quantity(text: &str, cx: &Cx) -> Option<Quantity> {
    let mut input = Parser::new(text);
    let start = input.state();
    let percentage = match input.next().ok()? {
        Token::Percentage { unit_value, .. } => Some(f64::from(*unit_value)),
        Token::Number { .. } | Token::Dimension { .. } | Token::Function(_) => None,
        _ => return None,
    };
    let out = match percentage {
        Some(v) => (None, v),
        None => {
            input.reset(&start);
            let c = calc::one(&mut input, cx).ok()?;
            (Some(c.kind), c.plain()?)
        }
    };
    input.is_exhausted().then_some(out)
}

/// Whether the condition of a branch in `if()` holds. One that is not
/// understood does not. `marked` becomes true if an attribute decides about it.
pub(crate) fn holds_for(text: &str, values: &mut dyn Values, marked: &Cell<bool>) -> bool {
    let mut input = Parser::new(text);
    if p::try_word(&mut input, "else") && input.is_exhausted() {
        return true;
    }
    let asked = &*values;
    let leaf = |i: &mut Parser, function: Option<&str>| {
        let is = |s: &str| function.is_some_and(|f| f.eq_ignore_ascii_case(s));
        let known = match () {
            _ if is("style") => return container_feature(i, function),
            _ if is("media") => ask_media(i, asked),
            _ if is("supports") => {
                let start = i.position();
                while i.next().is_ok() {}
                Some(supports_condition(i.slice_from(start).css_trim()))
            }
            _ => None,
        };
        while i.next().is_ok() {}
        known.map_or(Condition::Unknown, Condition::Fixed)
    };
    let mut input = Parser::new(text);
    let Ok(c) = condition(&mut input, 0, &leaf) else {
        return false;
    };
    let values = RefCell::new(values);
    let leaf = |c: &Condition| {
        let values = &mut **values.borrow_mut();
        match c {
            Condition::Fixed(b) => Some(*b),
            Condition::Custom(name, want) => Some(is_value(name, want.as_deref(), values, marked)),
            Condition::Compare(a, op, b) => {
                let (a, b) = (amount(a, values, marked), amount(b, values, marked));
                let cx = values.asked()?.cx;
                compare(quantity(&a?, cx)?, *op, quantity(&b?, cx)?)
            }
            _ => None,
        }
    };
    input.is_exhausted() && c.walk(&leaf) == Some(true)
}

/// What is in `media()`: a feature, a condition or a query.
fn ask_media(input: &mut Parser, values: &dyn Values) -> Option<bool> {
    let one = |i: &mut Parser| -> Res<Query> {
        let c = feature(i, None);
        match c == Condition::Unknown || !i.is_exhausted() {
            true => err(),
            false => Ok(Query {
                negated: false,
                media: None,
                condition: Some(c),
            }),
        }
    };
    let q = input.try_parse(one).or_else(|_| parse_query(input)).ok()?;
    let asked = values.asked().filter(|_| input.is_exhausted())?;
    let of_size = |c: &Condition| matches!(c, Condition::Range(..) | Condition::Landscape(_));
    if q.condition.as_ref().is_some_and(|c| c.any(&of_size)) {
        asked.cx.sees_viewport.set(true);
    }
    let mut known = true;
    let holds = asked.styler.is_met(|cx| {
        let c = q.condition.as_ref();
        known = c.is_none_or(|c| c.eval(cx).is_some());
        q.matches(cx)
    });
    known.then_some(holds)
}

/// Whether a custom property is set, or has the value `want`.
fn is_value(name: &str, want: Option<&str>, values: &mut dyn Values, marked: &Cell<bool>) -> bool {
    let has = values.var(name);
    let has = has.as_deref();
    let note = |text: &str| marked.set(marked.get() || attr::is_marked(text));
    has.into_iter().for_each(note);
    let has = has.map(attr::plain);
    let Some(want) = want else {
        return has.is_some();
    };
    let replaced;
    let want = match has_substitution(want) {
        false => want,
        true => match substitute(want, values) {
            Some(s) => {
                note(&s);
                replaced = attr::strip(&s);
                replaced.css_trim()
            }
            None => return false,
        },
    };
    let Some(asked) = values.asked() else {
        return false;
    };
    let registry = &asked.styler.registry;
    if let Some(w) = Wide::from_keyword(want) {
        let rule = registry.get(name);
        let from_parent = match w {
            Wide::Initial => false,
            Wide::Inherit => true,
            Wide::Unset => rule.is_none_or(|r| r.inherits),
            Wide::Revert | Wide::RevertLayer | Wide::RevertRule => return false,
        };
        let other = match from_parent {
            true => asked.inherited.and_then(|c| c.get(name)),
            false => rule.and_then(|r| r.initial.as_ref()),
        };
        other.into_iter().for_each(|v| note(v));
        return has == other.map(|v| attr::plain(v));
    }
    let Some(has) = has else { return false };
    match registry.typed(name) {
        Some(rule) => typed::compute(&rule.syntax, want, asked.cx).is_some_and(|v| v == has),
        None => has.split_whitespace().eq(want.split_whitespace()),
    }
}

/// `None` if the two cannot be compared.
fn compare(a: Quantity, op: Op, b: Quantity) -> Option<bool> {
    let is_zero = |q: Quantity| q == (Some(Kind::NUMBER), 0.0);
    let is_length = |q: Quantity| q.0 == Some(Kind::LENGTH);
    let fits = a.0 == b.0 || is_zero(a) && is_length(b) || is_length(a) && is_zero(b);
    fits.then(|| op.holds(a.1 as f32, b.1 as f32))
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
    match input.try_parse(style_feature) {
        Ok(c) => c,
        Err(_) => condition(input, 1, &|i, function| match function {
            None => i.try_parse(style_feature).unwrap_or(Condition::Unknown),
            Some(_) => Condition::Unknown,
        })
        .unwrap_or(Condition::Unknown),
    }
}

fn style_feature(input: &mut Parser) -> Res<Condition> {
    let one = input.try_parse(custom_feature);
    one.or_else(|_| style_range(input))
}

/// `3px < --name <= 5px`.
fn style_range(input: &mut Parser) -> Res<Condition> {
    let (mut sides, mut ops) = (Vec::<Rc<str>>::new(), Vec::new());
    loop {
        let start = input.position();
        let op = loop {
            let before = input.state();
            let is_block = match input.next() {
                Err(_) => break None,
                Ok(Token::Delim('<' | '>' | '=')) => {
                    input.reset(&before);
                    break Some(());
                }
                Ok(Token::Colon | Token::Semicolon) => return err(),
                Ok(Token::Function(_) | Token::ParenthesisBlock) => true,
                Ok(_) => false,
            };
            if is_block {
                input.parse_nested_block(|i| -> Res<()> {
                    while i.next().is_ok() {}
                    Ok(())
                })?;
            }
        };
        let side = input.slice_from(start).css_trim();
        if side.is_empty() || ops.len() > 2 {
            return err();
        }
        sides.push(side.into());
        match op {
            Some(()) => ops.push(operator(input)?),
            None => break,
        }
    }
    let up = |op: Op| matches!(op, Op::Lt | Op::Le);
    match (&sides[..], &ops[..]) {
        ([a, b], [op]) => Ok(Condition::Compare(a.clone(), *op, b.clone())),
        // Both have to point the same way.
        ([a, b, c], [x, y]) if *x != Op::Eq && *y != Op::Eq && up(*x) == up(*y) => {
            Ok(Condition::And(vec![
                Condition::Compare(a.clone(), *x, b.clone()),
                Condition::Compare(b.clone(), *y, c.clone()),
            ]))
        }
        _ => err(),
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
    let value = input.slice_from(start).css_trim();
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
        if parts.is_empty() && p::try_word(input, "not") {
            let c = in_parens(input, 0, &feature)?;
            parts.push(Condition::Not(Box::new(c)));
            break;
        }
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

/// Whether a feature has values that can be compared.
pub(crate) fn is_range(name: &str) -> bool {
    range_name(name, true).is_some() || range_name(name, false).is_some()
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
        _ if is("width") => Feature::Width,
        _ if is("height") => Feature::Height,
        _ if is("aspect-ratio") => Feature::AspectRatio,
        _ if is("device-width") => Feature::ScreenWidth,
        _ if is("device-height") => Feature::ScreenHeight,
        _ if is("device-aspect-ratio") => Feature::ScreenRatio,
        _ if is("resolution") => Feature::Resolution,
        _ if is("-webkit-device-pixel-ratio") => Feature::PixelRatio,
        _ if is("color") => Feature::Known(8),
        _ if is("color-index") || is("monochrome") => Feature::Known(0),
        _ if is("horizontal-viewport-segments") || is("vertical-viewport-segments") => {
            Feature::Known(1)
        }
        _ => return None,
    })
}

/// A length in px, a ratio or a resolution in dppx.
fn feature_value(input: &mut Parser, f: Feature) -> Res<f32> {
    let env = Env::default();
    let text = TextStyle::default();
    // Relative lengths in queries refer to the initial font size.
    let cx = Cx {
        siblings: None,
        ..Cx::probe(&env, &text)
    };
    match f {
        Feature::Width | Feature::Height | Feature::ScreenWidth | Feature::ScreenHeight => {
            p::length(input, &cx)
        }
        Feature::AspectRatio | Feature::ScreenRatio => {
            let a = p::positive_number(input, &cx)?;
            let b = if input.try_parse(|i| i.expect_delim('/')).is_ok() {
                p::positive_number(input, &cx)?
            } else {
                1.0
            };
            // Nothing divided by nothing is also as wide as can be.
            Ok(if b > 0.0 { a / b } else { f32::INFINITY })
        }
        Feature::PixelRatio => p::number(input, &cx),
        Feature::Known(_) => Ok(p::integer(input, &cx)? as f32),
        Feature::Resolution => resolution(input, &cx),
    }
}

/// How many dppx one of a unit is.
fn dots(unit: &str) -> Option<f32> {
    let is = |s: &str| unit.eq_ignore_ascii_case(s);
    match () {
        _ if is("dppx") || is("x") => Some(1.0),
        _ if is("dpi") => Some(1.0 / 96.0),
        _ if is("dpcm") => Some(2.54 / 96.0),
        _ => None,
    }
}

/// A resolution in dppx.
pub(crate) fn resolution(input: &mut Parser, cx: &Cx) -> Res<f32> {
    match input.next()?.clone() {
        Token::Ident(w) if w.eq_ignore_ascii_case("infinite") => Ok(f32::INFINITY),
        Token::Dimension { value, unit, .. } => match dots(&unit) {
            Some(d) if value >= 0.0 => Ok(value * d),
            _ => err(),
        },
        Token::Function(name) => {
            p::calculated(&name, Kind::RESOLUTION, input, cx).map(calc::settle)
        }
        _ => err(),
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
            siblings: None,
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
    if boolean && KEYWORDS.iter().any(|k| k.0 == name && k.2 == ANY) {
        return Ok(Condition::Fixed(true));
    }
    if boolean && name == "prefers-reduced-motion" {
        return Ok(Condition::ReducedMotion(true));
    }
    if matches!(name.as_str(), "grid" | "-webkit-transform-3d") {
        let own = i32::from(name != "grid");
        if boolean {
            return Ok(Condition::Fixed(own == 1));
        }
        return match input.expect_integer()? {
            v @ (0 | 1) => Ok(Condition::Fixed(v == own)),
            _ => err(),
        };
    }
    let Some((_, values, current)) = KEYWORDS.iter().find(|k| k.0 == name) else {
        return Ok(consume_unknown(input));
    };
    if boolean {
        return Ok(Condition::Fixed(!matches!(
            *current,
            "none" | "no-preference"
        )));
    }
    let word = input.expect_ident()?.to_ascii_lowercase();
    if !values.split(' ').any(|v| v == word) {
        return err();
    }
    Ok(match (name.as_str(), word.as_str()) {
        ("orientation", w) => Condition::Landscape(w == "landscape"),
        ("prefers-color-scheme", w) => Condition::Dark(w == "dark"),
        ("prefers-reduced-motion", w) => Condition::ReducedMotion(w == "reduce"),
        (_, w) => Condition::Fixed(w == *current),
    })
}

/// Of a feature that depends on the context.
const ANY: &str = "";

/// Features with keywords: the values they can have, and the one that they
/// have here.
const KEYWORDS: &[(&str, &str, &str)] = &[
    ("orientation", "portrait landscape", ANY),
    ("prefers-color-scheme", "light dark", ANY),
    (
        "prefers-reduced-motion",
        "no-preference reduce",
        "no-preference",
    ),
    (
        "prefers-reduced-transparency",
        "no-preference reduce",
        "no-preference",
    ),
    (
        "prefers-reduced-data",
        "no-preference reduce",
        "no-preference",
    ),
    (
        "prefers-contrast",
        "no-preference more less custom",
        "no-preference",
    ),
    ("hover", "none hover", "hover"),
    ("any-hover", "none hover", "hover"),
    ("pointer", "none coarse fine", "fine"),
    ("any-pointer", "none coarse fine", "fine"),
    ("forced-colors", "none active", "none"),
    ("inverted-colors", "none inverted", "none"),
    ("scripting", "none initial-only enabled", "enabled"),
    ("color-gamut", "srgb p3 rec2020", "srgb"),
    ("dynamic-range", "standard high", "standard"),
    ("video-dynamic-range", "standard high", "standard"),
    ("update", "none slow fast", "fast"),
    (
        "display-mode",
        "fullscreen standalone minimal-ui browser picture-in-picture window-controls-overlay application unframed",
        "browser",
    ),
    ("overflow-block", "none scroll paged", "scroll"),
    ("overflow-inline", "none scroll", "scroll"),
    // Only of what a television shows.
    ("scan", "interlace progressive", "none"),
    ("prefers-bold-text", "no-preference bold", "no-preference"),
    ("display-state", "fullscreen maximized minimized normal", "normal"),
    ("resizable", "false true", "true"),
    ("navigation-controls", "none back-button", "back-button"),
];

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
    // Both have to point the same way.
    let up = |op: Op| matches!(op, Op::Lt | Op::Le);
    if op == Op::Eq || turned == Op::Eq || up(op) == up(turned) {
        return err();
    }
    Ok(Condition::And(vec![first, range(input, f, op, container)?]))
}

/// Whether a media query can be parsed.
pub(crate) fn is_media_query(input: &mut Parser) -> bool {
    parse_query(input).is_ok() && input.is_exhausted()
}

/// Evaluates the condition of an `@supports` rule, as `CSS.supports(text)`
/// does. That one also takes a declaration without parentheses.
pub fn supports_condition(text: &str) -> bool {
    let whole = |text: &str| {
        let none = Namespaces::default();
        supports_prelude(&mut Parser::new(text), &none).unwrap_or(false)
    };
    whole(text) || whole(&format!("({text})"))
}

/// The at-rules that this crate knows, for `at-rule()` in `@supports`.
const AT_RULES: &[&str] = &[
    "container",
    "counter-style",
    "font-face",
    "import",
    "keyframes",
    "layer",
    "media",
    "namespace",
    "position-try",
    "property",
    "scope",
    "starting-style",
    "supports",
    "-webkit-keyframes",
];
/// For `font-format()` and `font-tech()`: what the fonts of pages can be.
const FONT_FORMATS: &[&str] = &["collection", "opentype", "truetype", "woff", "woff2"];
const FONT_TECHS: &[&str] = &[
    "color-colrv0",
    "color-colrv1",
    "color-sbix",
    "features-opentype",
    "variations",
];

/// Evaluates an `@supports` prelude.
pub(crate) fn supports_prelude(input: &mut Parser, namespaces: &Namespaces) -> Res<bool> {
    let c = condition(input, 0, &|i, function| {
        let start = i.position();
        // What is not understood is not supported; the opposite is true then.
        Condition::Fixed(match function {
            Some(f) => {
                let is = |s: &str| f.eq_ignore_ascii_case(s);
                let one_of = |i: &mut Parser, all: &[&str]| {
                    i.expect_ident_cloned()
                        .is_ok_and(|w| all.iter().any(|a| w.eq_ignore_ascii_case(a)))
                        && i.is_exhausted()
                };
                let known = match () {
                    _ if is("selector") => supports_strictly(i, namespaces),
                    _ if is("font-format") => one_of(i, FONT_FORMATS),
                    _ if is("font-tech") => one_of(i, FONT_TECHS),
                    _ if is("at-rule") => {
                        let word = match i.next() {
                            Ok(Token::AtKeyword(w)) => Some(w.clone()),
                            _ => None,
                        };
                        word.is_some_and(|w| AT_RULES.iter().any(|a| w.eq_ignore_ascii_case(a)))
                            && i.is_exhausted()
                    }
                    _ => false,
                };
                while i.next().is_ok() {}
                known
            }
            None => {
                let name = i.try_parse(|i| -> Res<_> {
                    let n = i.expect_ident_cloned()?;
                    i.expect_colon()?;
                    Ok(n)
                });
                while i.next().is_ok() {}
                let text = i.slice_from(start);
                let value = text.split_once(':').map_or("", |v| v.1);
                name.is_ok_and(|n| crate::declarations::supports_property(&n, value))
            }
        })
    })?;
    input.expect_exhausted()?;
    // Nothing in here depends on the context.
    Ok(c.eval(&StyleContext::new(0.0, 0.0)) == Some(true))
}
