//! Declarations and declaration blocks.

use std::rc::Rc;

use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, Parser, ParserState, QualifiedRuleParser,
    RuleBodyItemParser, RuleBodyParser, Token,
};

use crate::media::StyleQuery;
use crate::parse::{err, Cx, Env, Res};
use crate::properties::{PropertyId, TextStyle, Value};
use crate::shorthands::{parse_property, Property};
use crate::vars::{has_substitution, CustomValue};

/// The CSS-wide keywords.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wide {
    Initial,
    Inherit,
    Unset,
    Revert,
    RevertLayer,
}

impl Wide {
    pub fn from_keyword(s: &str) -> Option<Wide> {
        Some(match () {
            _ if s.eq_ignore_ascii_case("initial") => Wide::Initial,
            _ if s.eq_ignore_ascii_case("inherit") => Wide::Inherit,
            _ if s.eq_ignore_ascii_case("unset") => Wide::Unset,
            _ if s.eq_ignore_ascii_case("revert") => Wide::Revert,
            _ if s.eq_ignore_ascii_case("revert-layer") => Wide::RevertLayer,
            _ => return None,
        })
    }
}

/// A declaration whose value depends on the element: it uses `var()` or a
/// relative unit. Kept as text and parsed for each distinct style.
#[derive(Debug)]
pub(crate) struct Late {
    pub property: Property,
    pub text: Box<str>,
    pub has_var: bool,
    pub env: Rc<Env>,
}

#[derive(Clone, Debug)]
pub(crate) enum Decl {
    Value(Value),
    Wide(PropertyId, Wide),
    Late(PropertyId, Rc<Late>),
    Custom(Rc<(Box<str>, CustomValue)>),
    /// A logical property: what it means in left-to-right and in
    /// right-to-left text.
    Flow(Rc<(Decl, Decl)>),
}

/// The declarations of one rule or `style` attribute.
#[derive(Debug, Default)]
pub(crate) struct Block {
    decls: Box<[Decl]>,
    /// `decls[..normal]` are normal, the rest is `!important`.
    normal: usize,
    /// What the parent has to be like.
    pub query: Option<Rc<StyleQuery>>,
}

impl Block {
    /// Approximate bytes, without what the values point to except the text of
    /// custom properties and of those that are resolved later.
    pub fn bytes(&self) -> usize {
        let text = |d: &Decl| match d {
            Decl::Custom(c) => {
                let value = match &c.1 {
                    CustomValue::Text(t) => t.len(),
                    _ => 0,
                };
                size_of::<(Box<str>, CustomValue)>() + c.0.len() + value
            }
            // One text for all longhands of a shorthand.
            Decl::Late(_, l) => {
                (size_of::<Late>() + l.text.len()) / Rc::strong_count(l).max(1)
            }
            _ => 0,
        };
        size_of::<Block>()
            + self.decls.len() * size_of::<Decl>()
            + self.decls.iter().map(text).sum::<usize>()
    }

    pub fn normal(&self) -> &[Decl] {
        &self.decls[..self.normal]
    }
    pub fn important(&self) -> &[Decl] {
        &self.decls[self.normal..]
    }
    pub fn is_empty(&self) -> bool {
        self.decls.is_empty()
    }
}

/// Collects declarations into a [`Block`].
pub(crate) struct BlockBuilder {
    pub env: Rc<Env>,
    normal: Vec<Decl>,
    important: Vec<Decl>,
    values: Vec<Value>,
    initial: TextStyle,
    /// Whether to fill `dropped`.
    pub collect_dropped: bool,
    /// Declarations that are not understood: whether the name is known, name
    /// and value.
    pub dropped: Vec<(bool, Box<str>, Box<str>)>,
}

impl BlockBuilder {
    pub fn new(env: Rc<Env>) -> Self {
        BlockBuilder {
            env,
            normal: vec![],
            important: vec![],
            values: vec![],
            initial: TextStyle::default(),
            collect_dropped: false,
            dropped: vec![],
        }
    }

    pub fn push(&mut self, value: Value) {
        self.normal.push(Decl::Value(value));
    }

    pub fn is_empty(&self) -> bool {
        self.normal.is_empty() && self.important.is_empty()
    }

    /// Takes the declarations collected so far; the builder can be reused.
    pub fn finish(&mut self) -> Block {
        let normal = self.normal.len();
        self.normal.append(&mut self.important);
        Block {
            decls: self.normal.drain(..).collect(),
            normal,
            query: None,
        }
    }

    /// Adds `name: text`; `text` may end in `!important`. Returns false, and
    /// adds nothing, if the declaration is invalid.
    pub fn add(&mut self, name: &str, text: &str) -> bool {
        let Some((text, important)) = split_important(text) else {
            return false;
        };
        let custom = name.starts_with("--");
        let property = Property::from_name(name);
        if let Some(rtl) = property.and_then(|_| Property::rtl_twin(name)) {
            return self.add_flow(property, rtl, text, important);
        }
        if property.is_none() && !custom {
            // Only in sheets: a drawing has its own attributes at hand.
            let paint = paint_property(name).filter(|_| self.collect_dropped && !text.is_empty());
            return paint.is_some_and(|p| self.add_property(None, p, text, important));
        }
        self.add_property(property, name, text, important)
    }

    /// Adds a property whose sides depend on the direction.
    fn add_flow(
        &mut self,
        ltr: Option<Property>,
        rtl: Property,
        text: &str,
        important: bool,
    ) -> bool {
        let list = |b: &mut Self| match important {
            true => b.important.len(),
            false => b.normal.len(),
        };
        let start = list(self);
        if !self.add_property(ltr, "", text, important) {
            return false;
        }
        let middle = list(self);
        if !self.add_property(Some(rtl), "", text, important) {
            return false;
        }
        let out = match important {
            true => &mut self.important,
            false => &mut self.normal,
        };
        let second = out.split_off(middle);
        let first = out.split_off(start);
        // `margin-inline: 0` and the like mean the same either way.
        let value = |d: &Decl| match d {
            Decl::Value(v) => Some(v.clone()),
            _ => None,
        };
        let same = |d: &Decl| match value(d) {
            Some(v) => second.iter().any(|o| value(o).as_ref() == Some(&v)),
            None => false,
        };
        if first.iter().all(same) {
            out.extend(first);
        } else {
            let pairs = first.into_iter().zip(second);
            out.extend(pairs.map(|p| Decl::Flow(Rc::new(p))));
        }
        true
    }

    fn add_property(
        &mut self,
        property: Option<Property>,
        name: &str,
        text: &str,
        important: bool,
    ) -> bool {
        let out = if important {
            &mut self.important
        } else {
            &mut self.normal
        };
        let wide = Wide::from_keyword(text);
        let Some(property) = property else {
            if name.len() == 2 {
                return false;
            }
            let value = match wide {
                Some(Wide::Initial) => CustomValue::Initial,
                Some(_) => CustomValue::Inherit,
                None => CustomValue::Text(text.into()),
            };
            out.push(Decl::Custom(Rc::new((name.into(), value))));
            return true;
        };
        if text.is_empty() {
            return false;
        }
        if let Some(w) = wide {
            property.for_each_longhand(|id| out.push(Decl::Wide(id, w)));
            return true;
        }
        let has_var = has_substitution(text);
        if !has_var {
            let cx = Cx::probe(&self.env, &self.initial);
            self.values.clear();
            if parse_property(property, text, &cx, &mut self.values).is_err() {
                return false;
            }
            if !cx.dependent.get() {
                out.extend(self.values.drain(..).map(Decl::Value));
                return true;
            }
        }
        let late = Rc::new(Late {
            property,
            text: text.into(),
            has_var,
            env: self.env.clone(),
        });
        property.for_each_longhand(|id| out.push(Decl::Late(id, late.clone())));
        true
    }
}

/// The paint properties of SVG. This crate does not interpret them, but in a
/// style sheet they count as custom properties with a name from here, so that
/// they cascade, inherit and resolve `var()`.
///
/// The last four are not inherited, but those only matter on elements without
/// children.
pub const PAINT_PROPERTIES: [(&str, &str); 16] = [
    ("clip-rule", "--lean-clip-rule"),
    ("dominant-baseline", "--lean-dominant-baseline"),
    ("fill", "--lean-fill"),
    ("fill-opacity", "--lean-fill-opacity"),
    ("fill-rule", "--lean-fill-rule"),
    ("stroke", "--lean-stroke"),
    ("stroke-dasharray", "--lean-stroke-dasharray"),
    ("stroke-linecap", "--lean-stroke-linecap"),
    ("stroke-linejoin", "--lean-stroke-linejoin"),
    ("stroke-opacity", "--lean-stroke-opacity"),
    ("stroke-width", "--lean-stroke-width"),
    ("stroke-dashoffset", "--lean-stroke-dashoffset"),
    ("stroke-miterlimit", "--lean-stroke-miterlimit"),
    ("stop-color", "--lean-stop-color"),
    ("stop-opacity", "--lean-stop-opacity"),
    ("text-anchor", "--lean-text-anchor"),
];

fn paint_property(name: &str) -> Option<&'static str> {
    if !matches!(name.as_bytes().first(), Some(b'c' | b'd' | b'f' | b's' | b't' | b'C' | b'D' | b'F' | b'S' | b'T')) {
        return None;
    }
    let known = PAINT_PROPERTIES.iter();
    known.into_iter().find(|p| p.0.eq_ignore_ascii_case(name)).map(|p| p.1)
}

/// Splits a trailing `!important` off and trims. `None` if the value contains
/// something no declaration may contain.
fn split_important(text: &str) -> Option<(&str, bool)> {
    let mut input = Parser::new(text);
    let mut bang = None;
    loop {
        match input.next_including_whitespace_and_comments() {
            Err(_) => break,
            Ok(Token::Delim('!')) => {
                if bang.is_some() {
                    return None;
                }
                // The position before the token can be inside of a function
                // that ends there.
                bang = Some(input.position());
            }
            Ok(t) if t.is_parse_error() || matches!(t, Token::Semicolon) => return None,
            Ok(_) => {}
        }
    }
    let Some(at) = bang else {
        return Some((text.trim(), false));
    };
    let tail = text.get(text.len() - input.slice_from(at).len() - 1..)?;
    let mut check = Parser::new(tail);
    cssparser::parse_important(&mut check).ok()?;
    check.expect_exhausted().ok()?;
    Some((text[..text.len() - tail.len()].trim(), true))
}

struct BodyParser<'a>(&'a mut BlockBuilder);

impl<'i> DeclarationParser<'i> for BodyParser<'_> {
    type Declaration = ();
    type Error = ();

    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _: &ParserState,
    ) -> Res<()> {
        parse_declaration(&name, input, self.0)
    }
}

/// Whether a value of these properties is nothing that would be missed.
fn is_done(text: &str) -> bool {
    let text = text.trim_start();
    let starts = |s: &str| {
        text.get(..s.len())
            .is_some_and(|t| t.eq_ignore_ascii_case(s))
    };
    starts("none")
}

/// Whether this is the start of a shape that `clip-path` can cut out.
fn is_shape(text: &str) -> bool {
    let name = text.trim_start().split('(').next().unwrap_or("");
    let shapes = ["none", "inset", "circle", "ellipse", "polygon", "path", "rect", "xywh"];
    shapes.iter().any(|s| name.eq_ignore_ascii_case(s))
}

/// Shapes and filters that are not painted; they only change the order of
/// layers and where fixed boxes belong.
fn only_stacks(name: &str, text: &str) -> bool {
    let name = match name.get(..8) {
        Some(p) if p.eq_ignore_ascii_case("-webkit-") => &name[8..],
        _ => name,
    };
    let is = |n: &str| name.eq_ignore_ascii_case(n);
    is("clip-path") && !is_shape(text)
        || (is("filter") || is("backdrop-filter")) && text.contains("url(")
}

/// Adds a declaration whose value is the rest of the input.
pub(crate) fn parse_declaration(
    name: &str,
    input: &mut Parser,
    builder: &mut BlockBuilder,
) -> Res<()> {
    let start = input.position();
    while input.next_including_whitespace_and_comments().is_ok() {}
    let text = input.slice_from(start);
    if builder.add(name, text) {
        if builder.collect_dropped && only_stacks(name, text) && !is_done(text) {
            let dropped = (true, name.into(), text.trim().into());
            builder.dropped.push(dropped);
        }
        return Ok(());
    }
    // With a block this is a nested rule such as `a:hover { }`.
    if builder.collect_dropped && !text.contains('{') {
        let known = Property::from_name(name).is_some() || name.starts_with("--");
        let dropped = (known, name.into(), text.trim().into());
        builder.dropped.push(dropped);
    }
    err()
}

impl<'i> AtRuleParser<'i> for BodyParser<'_> {
    type Prelude = ();
    type AtRule = ();
    type Error = ();
}

/// Style attributes and keyframes: nested rules are recognised and skipped.
impl<'i> QualifiedRuleParser<'i> for BodyParser<'_> {
    type Prelude = ();
    type QualifiedRule = ();
    type Error = ();

    fn parse_prelude(&mut self, input: &mut Parser<'i>) -> Res<()> {
        while input.next().is_ok() {}
        Ok(())
    }

    fn parse_block(&mut self, _: (), _: &ParserState, input: &mut Parser<'i>) -> Res<()> {
        while input.next().is_ok() {}
        Ok(())
    }
}

impl RuleBodyItemParser<'_, (), ()> for BodyParser<'_> {
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        true
    }
}

/// Parses the inside of a `{}` block.
pub(crate) fn parse_body(input: &mut Parser, builder: &mut BlockBuilder) -> Block {
    for _ in RuleBodyParser::new(input, &mut BodyParser(builder)) {}
    builder.finish()
}

/// Parses a `style` attribute.
pub(crate) fn parse_style_attribute(text: &str, env: &Rc<Env>) -> Block {
    parse_body(&mut Parser::new(text), &mut BlockBuilder::new(env.clone()))
}

/// Whether `name: value` is supported, for `@supports`.
pub(crate) fn supports(name: &str, value: &str) -> bool {
    // Pages have to know that these are not painted.
    !only_stacks(name, value) && BlockBuilder::new(Rc::default()).add(name, value)
}
