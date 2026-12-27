//! Declarations and declaration blocks.

use std::rc::Rc;

use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, Parser, ParserState, QualifiedRuleParser,
    RuleBodyItemParser, RuleBodyParser, Token,
};

use crate::calc::has_siblings;
use crate::media::StyleQuery;
use crate::parse::Blanks;
use crate::parse::{err, Cx, Env, Res};
use crate::properties::{PropertyId, TextStyle, Value};
use crate::rules::{FastMap, PageSet};
use crate::shorthands::{parse_property, Property};
use crate::vars::{has_attr, has_substitution, is_own, is_well_formed, only_attr, CustomValue};

/// The CSS-wide keywords.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wide {
    Initial,
    Inherit,
    Unset,
    Revert,
    RevertLayer,
    RevertRule,
}

impl Wide {
    pub fn from_keyword(s: &str) -> Option<Wide> {
        Some(match () {
            _ if s.eq_ignore_ascii_case("initial") => Wide::Initial,
            _ if s.eq_ignore_ascii_case("inherit") => Wide::Inherit,
            _ if s.eq_ignore_ascii_case("unset") => Wide::Unset,
            _ if s.eq_ignore_ascii_case("revert") => Wide::Revert,
            _ if s.eq_ignore_ascii_case("revert-layer") => Wide::RevertLayer,
            _ if s.eq_ignore_ascii_case("revert-rule") => Wide::RevertRule,
            _ => return None,
        })
    }
}

/// A declaration whose value depends on the element: it uses `var()` or a
/// relative unit. Kept as text and parsed for each distinct style.
#[derive(Debug)]
pub(crate) struct Late {
    pub property: Property,
    pub text: Rc<str>,
    pub has_var: bool,
    /// It is a logical property.
    pub logical: bool,
    pub env: Rc<Env>,
}

#[derive(Clone, Debug)]
pub(crate) enum Decl {
    Value(Value),
    /// The value of a logical property, under the name it has in horizontal
    /// text from left to right. See [`crate::shorthands::Flow`].
    Logical(Value),
    /// With whether the property is a logical one.
    Wide(PropertyId, Wide, bool),
    Late(PropertyId, Rc<Late>),
    Custom(Rc<Custom>),
}

/// A custom property by its name.
pub(crate) type Custom = (Rc<str>, CustomValue);

/// The declarations of one rule or `style` attribute.
#[derive(Debug, Default)]
pub(crate) struct Block {
    decls: Box<[Decl]>,
    /// `decls[..normal]` are normal, the rest is `!important`.
    normal: usize,
    /// What the parent has to be like.
    pub query: Option<Rc<StyleQuery>>,
    /// It is in `@starting-style`.
    pub starting: bool,
    /// There is an `attr()` in it.
    pub attr: bool,
    /// There is a `sibling-index()` or `sibling-count()` in it.
    pub siblings: bool,
}

impl Block {
    /// Approximate bytes, without what the values point to except the text of
    /// custom properties and of those that are resolved later.
    pub fn bytes(&self) -> usize {
        // A sheet has the same names, values and declarations again and again.
        fn part<T: ?Sized>(of: &Rc<T>, bytes: usize) -> usize {
            (16 + bytes) / Rc::strong_count(of)
        }
        let text = |d: &Decl| match d {
            Decl::Custom(c) => {
                let value = match &c.1 {
                    CustomValue::Text(t) | CustomValue::Own(t) => part(t, t.len()),
                    _ => 0,
                };
                part(c, size_of::<Custom>() + part(&c.0, c.0.len()) + value)
            }
            Decl::Late(_, l) => part(l, size_of::<Late>() + part(&l.text, l.text.len())),
            _ => 0,
        };
        size_of::<Block>()
            + self.decls.len() * size_of::<Decl>()
            + self.decls.iter().map(text).sum::<usize>()
    }

    /// What the values point to.
    pub fn heap(&self) -> usize {
        let of = |d: &Decl| match d {
            Decl::Value(v) => v.heap(),
            _ => 0,
        };
        self.decls.iter().map(of).sum()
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

    /// A block of an animation.
    pub fn of(decls: Vec<Decl>) -> Block {
        Block {
            normal: decls.len(),
            decls: decls.into(),
            ..Default::default()
        }
    }

    /// The values of transitions, which hold above important rules, and those of animations.
    pub fn moving(animations: Vec<Decl>, transitions: Vec<Decl>) -> Block {
        let normal = animations.len();
        let mut decls = animations;
        decls.extend(transitions);
        Block { normal, ..Block::of(decls) }
    }

    /// Without the declarations that do not set one of these properties. For
    /// a logical one that is about its name in horizontal text.
    pub fn only(self, wanted: &[PropertyId]) -> Block {
        let is = |d: &Decl| match d {
            Decl::Value(v) | Decl::Logical(v) => wanted.contains(&v.id()),
            Decl::Wide(id, ..) | Decl::Late(id, _) => wanted.contains(id),
            Decl::Custom(_) => false,
        };
        let normal = self.normal().iter().filter(|d| is(d)).count();
        Block {
            decls: self.decls.iter().filter(|d| is(d)).cloned().collect(),
            normal,
            ..self
        }
    }

    /// The texts in which something is replaced.
    pub fn replaced(&self) -> impl Iterator<Item = &str> {
        self.decls.iter().filter_map(|d| match d {
            Decl::Custom(c) => match &c.1 {
                CustomValue::Own(t) => Some(&**t),
                _ => None,
            },
            Decl::Late(_, l) => Some(&*l.text),
            _ => None,
        })
    }

    /// The custom properties among the normal declarations.
    pub fn customs(&self) -> impl Iterator<Item = &Rc<str>> {
        self.normal().iter().filter_map(|d| match d {
            Decl::Custom(c) => Some(&c.0),
            _ => None,
        })
    }
}

/// The texts and declarations of a sheet so far. Those with the same text are
/// kept once.
#[derive(Default)]
struct Shared {
    texts: PageSet<Rc<str>>,
    /// By the addresses of name and text. 0 is `initial`, 1 `inherit`.
    customs: FastMap<(usize, usize), Rc<Custom>>,
    lates: FastMap<(Property, bool, usize), Rc<Late>>,
}

impl Shared {
    fn text(&mut self, text: &str) -> Rc<str> {
        if let Some(known) = self.texts.get(text) {
            return known.clone();
        }
        let new: Rc<str> = text.into();
        self.texts.insert(new.clone());
        new
    }

    /// Whether the text can be the value of a custom property or have
    /// references. One that is known was looked at before.
    fn is_fine(&self, text: &str) -> bool {
        // Without these there is nothing that could be wrong.
        let suspicious = |b: u8| matches!(b, b'(' | b'"' | b'\'' | b'[' | b'{');
        !text.bytes().any(suspicious) || self.texts.contains(text) || is_well_formed(text)
    }

    fn custom(&mut self, name: &str, value: Option<Wide>, text: &str) -> Rc<Custom> {
        let name = self.text(name);
        let (value, key) = match value {
            Some(Wide::Initial) => (CustomValue::Initial, 0),
            Some(Wide::Inherit) => (CustomValue::Inherit, 1),
            Some(Wide::Unset) => (CustomValue::Unset, 2),
            Some(w) => (CustomValue::Back(w), 3 + w as usize),
            None => {
                let text = self.text(text);
                let key = Rc::as_ptr(&text).addr();
                (CustomValue::Text(text), key)
            }
        };
        let key = (Rc::as_ptr(&name).addr(), key);
        let new = || {
            let value = match value {
                CustomValue::Text(t) if is_own(&t) => CustomValue::Own(t),
                v => v,
            };
            Rc::new((name, value))
        };
        self.customs.entry(key).or_insert_with(new).clone()
    }
}

/// Collects declarations into a [`Block`].
pub(crate) struct BlockBuilder {
    pub env: Rc<Env>,
    normal: Vec<Decl>,
    important: Vec<Decl>,
    values: Vec<Value>,
    initial: TextStyle,
    /// For a sheet: what may come again.
    shared: Shared,
    /// There is an `attr()` in one of them.
    attr: bool,
    siblings: bool,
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
            shared: Shared::default(),
            attr: false,
            siblings: false,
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

    /// Whether something was added with `!important`.
    pub fn is_important(&self) -> bool {
        !self.important.is_empty()
    }

    /// Takes the declarations collected so far; the builder can be reused.
    pub fn finish(&mut self) -> Block {
        let normal = self.normal.len();
        self.normal.append(&mut self.important);
        Block {
            decls: self.normal.drain(..).collect(),
            normal,
            query: None,
            starting: false,
            attr: std::mem::take(&mut self.attr),
            siblings: std::mem::take(&mut self.siblings),
        }
    }

    /// The same without what is important, for keyframes.
    pub fn finish_frame(&mut self) -> Block {
        self.important.clear();
        self.finish()
    }

    /// Adds `name: text`; `text` may end in `!important`. Returns false, and
    /// adds nothing, if the declaration is invalid.
    pub fn add(&mut self, name: &str, text: &str) -> bool {
        let Some((text, important)) = split_important(text) else {
            return false;
        };
        let custom = name.starts_with("--");
        let (property, logical) = match Property::look_up(name) {
            Some((p, logical)) => (Some(p), logical),
            None => (None, false),
        };
        if property.is_none() && !custom {
            if let Some(key) = crate::geometry::key(name) {
                return crate::geometry::fits(key, text)
                    && self.add_property(None, key, text, important, false);
            }
            // Only in sheets: a drawing has its own attributes at hand.
            let paint = paint_property(name).filter(|_| self.collect_dropped && !text.is_empty());
            return paint.is_some_and(|p| self.add_property(None, p, text, important, false));
        }
        // It is kept as `white-space`, but does not take all of its values.
        if name.eq_ignore_ascii_case("white-space-collapse") {
            let not_its = [
                "normal",
                "nowrap",
                "pre",
                "pre-wrap",
                "-moz-pre-wrap",
                "pre-line",
            ];
            if not_its.iter().any(|w| text.eq_ignore_ascii_case(w)) {
                return false;
            }
        }
        let text = if name.eq_ignore_ascii_case("-webkit-box-pack")
            && text.eq_ignore_ascii_case("justify")
        {
            "space-between"
        } else {
            text
        };
        self.add_property(property, name, text, important, logical)
    }

    fn add_property(
        &mut self,
        property: Option<Property>,
        name: &str,
        text: &str,
        important: bool,
        logical: bool,
    ) -> bool {
        let out = if important {
            &mut self.important
        } else {
            &mut self.normal
        };
        let wide = Wide::from_keyword(text);
        let Some(property) = property else {
            if name.len() == 2 || wide.is_none() && !self.shared.is_fine(text) {
                return false;
            }
            let custom = self.shared.custom(name, wide, text);
            if let CustomValue::Own(t) = &custom.1 {
                self.attr |= has_attr(t);
            }
            self.siblings |= wide.is_none() && has_siblings(text);
            out.push(Decl::Custom(custom));
            return true;
        };
        if text.is_empty() {
            return false;
        }
        if let Some(w) = wide {
            property.for_each_declared(|id| out.push(Decl::Wide(id, w, logical)));
            return true;
        }
        let has_var = is_replaced(property, text);
        if has_var && !self.shared.is_fine(text) {
            return false;
        }
        if !has_var {
            let cx = Cx::probe(&self.env, &self.initial);
            self.values.clear();
            if parse_property(property, text, &cx, &mut self.values).is_err() {
                return false;
            }
            self.siblings |= cx.sees_siblings.get();
            if !cx.dependent.get() && !cx.modern.get() {
                out.extend(self.values.drain(..).map(
                    match logical || is_flow_side(property, text) {
                        true => Decl::Logical,
                        false => Decl::Value,
                    },
                ));
                return true;
            }
        }
        self.attr |= has_var && has_attr(text);
        self.siblings |= has_var && has_siblings(text);
        let text = self.shared.text(text);
        let key = (property, logical, Rc::as_ptr(&text).addr());
        let late = self.shared.lates.entry(key).or_insert_with(|| {
            Rc::new(Late {
                property,
                text,
                has_var,
                logical,
                env: self.env.clone(),
            })
        });
        property.for_each_declared(|id| out.push(Decl::Late(id, late.clone())));
        true
    }
}

/// Whether a value of `float` or `clear` is a side of the text.
fn is_flow_side(property: Property, text: &str) -> bool {
    use PropertyId::{Clear, Float};
    matches!(property, Property::Long(Float | Clear))
        && Parser::new(text).expect_ident().is_ok_and(|word| {
            word.eq_ignore_ascii_case("inline-start") || word.eq_ignore_ascii_case("inline-end")
        })
}

/// Whether something in the value has to be replaced before it is parsed.
pub(crate) fn is_replaced(property: Property, text: &str) -> bool {
    // The boxes ask for a plain `attr(name)` themselves, so that styles are
    // the same whatever it is.
    let is_plain = || {
        let (env, style) = Default::default();
        let is_content = matches!(property, Property::Long(PropertyId::Content));
        is_content
            && only_attr(text)
            && parse_property(property, text, &Cx::probe(&env, &style), &mut Vec::new()).is_ok()
    };
    has_substitution(text) && !is_plain()
}

/// The paint properties of SVG. This crate does not interpret them, but in a
/// style sheet they count as custom properties with a name from here, so that
/// they cascade, inherit and resolve `var()`.
///
/// Those of gradient stops are not inherited, but they only matter on elements
/// without children.
pub const PAINT_PROPERTIES: [(&str, &str); 19] = [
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
    ("marker-end", "--lean-marker-end"),
    ("marker-mid", "--lean-marker-mid"),
    ("marker-start", "--lean-marker-start"),
];

fn paint_property(name: &str) -> Option<&'static str> {
    if !matches!(
        name.as_bytes().first(),
        Some(b'c' | b'd' | b'f' | b'm' | b's' | b't' | b'C' | b'D' | b'F' | b'M' | b'S' | b'T')
    ) {
        return None;
    }
    let known = PAINT_PROPERTIES.iter();
    known
        .into_iter()
        .find(|p| p.0.eq_ignore_ascii_case(name))
        .map(|p| p.1)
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
        return Some((text.css_trim(), false));
    };
    let tail = text.get(text.len() - input.slice_from(at).len() - 1..)?;
    let mut check = Parser::new(tail);
    cssparser::parse_important(&mut check).ok()?;
    check.expect_exhausted().ok()?;
    Some((text[..text.len() - tail.len()].css_trim(), true))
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
    let text = text.css_trim_start();
    let starts = |s: &str| {
        text.get(..s.len())
            .is_some_and(|t| t.eq_ignore_ascii_case(s))
    };
    starts("none")
}

/// Whether this is the start of a shape that `clip-path` can cut out.
fn is_shape(text: &str) -> bool {
    let name = text.css_trim_start().split('(').next().unwrap_or("");
    let shapes = [
        "none", "inset", "circle", "ellipse", "polygon", "path", "rect", "xywh",
    ];
    shapes.iter().any(|s| name.eq_ignore_ascii_case(s))
}

/// Properties that scripts can read and animate, but that nobody lays out or
/// paints yet. A page that asks first gets to know, so that it can do without.
const AWAITED: &[&str] = &[
    "corner-shape",
    "font-palette",
    "font-size-adjust",
    "hanging-punctuation",
    "mask-border",
    "offset",
    "shape-image-threshold",
    "text-decoration-inset",
    "text-emphasis",
    "view-transition-name",
];

/// Whether a property, or the shorthand that it belongs to, is one of these.
fn is_awaited(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let name = name.strip_prefix("-webkit-").unwrap_or(&name);
    let part = |a: &&str| {
        name.strip_prefix(*a)
            .is_some_and(|r| r.is_empty() || r.starts_with('-'))
    };
    AWAITED.iter().any(|a| part(a))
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
            let dropped = (true, name.into(), text.css_trim().into());
            builder.dropped.push(dropped);
        }
        return Ok(());
    }
    // With a block this is a nested rule such as `a:hover { }`.
    if builder.collect_dropped && !text.contains('{') {
        let known = Property::from_name(name).is_some() || name.starts_with("--");
        let dropped = (known, name.into(), text.css_trim().into());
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

/// Parses the inside of a keyframe.
pub(crate) fn parse_frame(input: &mut Parser, builder: &mut BlockBuilder) -> Block {
    for _ in RuleBodyParser::new(input, &mut BodyParser(builder)) {}
    builder.finish_frame()
}

/// Parses the declarations of keyframes that a script made.
pub(crate) fn parse_frames_text<'t>(
    frames: impl Iterator<Item = &'t str>,
    cx: &crate::StyleContext,
) -> Vec<Block> {
    let env = Rc::new(Env {
        base: cx.base_url.as_ref().map(|u| Rc::new(u.clone())),
        quirks: false,
        ua: false,
    });
    let mut builder = BlockBuilder::new(env);
    let mut one = |css| parse_frame(&mut Parser::new(css), &mut builder);
    frames.map(&mut one).collect()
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

/// Whether `name: value` is supported, for `@supports` and
/// `CSS.supports(name, value)`.
pub fn supports_property(name: &str, value: &str) -> bool {
    // Pages have to know that these are not painted.
    !is_awaited(name)
        && !only_stacks(name, value)
        && BlockBuilder::new(Rc::default()).add(name, value)
}
