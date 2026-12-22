//! Declarations and declaration blocks.

use std::rc::Rc;

use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, Parser, ParserState, QualifiedRuleParser,
    RuleBodyItemParser, RuleBodyParser, Token,
};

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
}

/// The declarations of one rule or `style` attribute.
#[derive(Debug, Default)]
pub(crate) struct Block {
    decls: Box<[Decl]>,
    /// `decls[..normal]` are normal, the rest is `!important`.
    normal: usize,
}

impl Block {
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
}

impl BlockBuilder {
    pub fn new(env: Rc<Env>) -> Self {
        BlockBuilder {
            env,
            normal: vec![],
            important: vec![],
            values: vec![],
            initial: TextStyle::default(),
        }
    }

    pub fn push(&mut self, value: Value) {
        self.normal.push(Decl::Value(value));
    }

    /// Takes the declarations collected so far; the builder can be reused.
    pub fn finish(&mut self) -> Block {
        let normal = self.normal.len();
        self.normal.append(&mut self.important);
        Block {
            decls: self.normal.drain(..).collect(),
            normal,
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
        if property.is_none() && !custom {
            return false;
        }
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

/// Splits a trailing `!important` off and trims. `None` if the value contains
/// something no declaration may contain.
fn split_important(text: &str) -> Option<(&str, bool)> {
    let mut input = Parser::new(text);
    let mut bang = None;
    loop {
        let before = input.position();
        match input.next_including_whitespace_and_comments() {
            Err(_) => break,
            Ok(Token::Delim('!')) => {
                if bang.is_some() {
                    return None;
                }
                bang = Some(before);
            }
            Ok(t) if t.is_parse_error() || matches!(t, Token::Semicolon) => return None,
            Ok(_) => {}
        }
    }
    let Some(at) = bang else {
        return Some((text.trim(), false));
    };
    let tail = input.slice_from(at);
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
        let start = input.position();
        while input.next_including_whitespace_and_comments().is_ok() {}
        if self.0.add(&name, input.slice_from(start)) {
            Ok(())
        } else {
            err()
        }
    }
}

impl<'i> AtRuleParser<'i> for BodyParser<'_> {
    type Prelude = ();
    type AtRule = ();
    type Error = ();
}

/// Nested style rules are recognised and skipped.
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
    BlockBuilder::new(Rc::default()).add(name, value)
}
