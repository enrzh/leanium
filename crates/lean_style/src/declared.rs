//! Declarations as scripts see them in `element.style`: whether a property
//! takes a value, and the text of it (CSSOM, 6.7.2 "serialize a CSS value").
//!
//! Values are kept by the engine in the form that layout needs, so this works
//! on the text, piece by piece.

use std::rc::Rc;

use cssparser::{Parser, Token};

use crate::declarations::BlockBuilder;
use crate::parse::{self, Cx, Env};
use crate::serialize;
use crate::shorthands::Property;
use crate::values::Color;
use crate::vars::has_substitution;

/// What [`check_declaration`] says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeclarationCheck {
    /// The engine does not know the property, and nothing about the value.
    Unchecked,
    /// The property does not take the value.
    Invalid,
    /// The value as CSSOM shows it.
    Valid(String),
}

/// Functions inside of each other; beyond that the text stays as it is.
const MAX_DEPTH: usize = 16;
/// Zeros without a unit that are looked at.
const MAX_ZEROS: usize = 16;

/// Checks a declaration, of a longhand, a shorthand or a custom property, as
/// for `element.style`: `value` comes without `!important`.
pub fn check_declaration(name: &str, value: &str) -> DeclarationCheck {
    let value = value.trim_matches(|c: char| c.is_ascii_whitespace());
    let property = Property::from_name(name);
    let custom = name.starts_with("--");
    if property.is_none() && !custom {
        return DeclarationCheck::Unchecked;
    }
    let mut builder = BlockBuilder::new(Rc::default());
    if !builder.add(name, value) || builder.is_important() {
        return DeclarationCheck::Invalid;
    }
    let Some(property) = property.filter(|_| !has_substitution(value)) else {
        return DeclarationCheck::Valid(value.into());
    };
    if parse::is_css_wide(value) {
        return DeclarationCheck::Valid(value.to_ascii_lowercase());
    }
    let mut lead = name;
    if let Property::Long(id) = property {
        lead = id.name();
    }
    let mut writer = Writer {
        name: lead,
        text: value,
        keep_case: has_names(lead),
        zeros: 0,
        scale: 0,
    };
    let mut parts = Vec::new();
    let mut input = Parser::new(value);
    if !writer.parts(&mut input, 0, &mut parts) {
        return DeclarationCheck::Valid(value.into());
    }
    DeclarationCheck::Valid(shorten(lead, parts))
}

/// Whether identifiers in the value can be names that authors make up.
fn has_names(name: &str) -> bool {
    let starts = [
        "font",
        "animation",
        "counter",
        "container",
        "grid",
        "list-style",
        "content",
        "quotes",
        "view-transition",
        "will-change",
        "anchor",
        "position-anchor",
    ];
    starts.iter().any(|s| name.starts_with(s))
}

struct Writer<'a> {
    name: &'a str,
    text: &'a str,
    keep_case: bool,
    zeros: usize,
    /// In a function whose percentages are numbers.
    scale: usize,
}

impl Writer<'_> {
    /// Splits a value at its spaces and writes each part; `false` if it has
    /// to stay as it is. Commas and slashes are parts of their own.
    fn parts(&mut self, input: &mut Parser, depth: usize, out: &mut Vec<String>) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        // Whether the next token belongs to the last part.
        let mut joined = false;
        loop {
            let start = input.position().byte_index();
            let token = match input.next_including_whitespace() {
                Ok(t) => t.clone(),
                Err(_) => return true,
            };
            let text = match token {
                Token::WhiteSpace(_) => {
                    joined = false;
                    continue;
                }
                Token::Comma => ",".into(),
                Token::Ident(ref name) => {
                    let lower = !self.keep_case
                        || name.eq_ignore_ascii_case("none")
                        || name.eq_ignore_ascii_case("auto");
                    match lower {
                        true => serialize::ident(&name.to_ascii_lowercase()),
                        false => serialize::ident(name),
                    }
                }
                Token::QuotedString(ref s) => quoted(s),
                Token::UnquotedUrl(ref s) => format!("url({})", quoted(s)),
                Token::Hash(_) | Token::IDHash(_) => {
                    let end = input.position().byte_index();
                    match self.color(start, end) {
                        Some(c) => c,
                        None => return false,
                    }
                }
                Token::Number {
                    value, int_value, ..
                } => {
                    let end = input.position().byte_index();
                    match int_value == Some(0) || value == 0.0 {
                        true => self.zero(start, end),
                        false => serialize::with_unit(value, ""),
                    }
                }
                Token::Percentage { unit_value, .. }
                    if self.scale > 0 || matches!(self.name, "opacity" | "scale") =>
                {
                    serialize::with_unit(unit_value, "")
                }
                Token::Percentage { unit_value, .. } => {
                    serialize::with_unit((f64::from(unit_value) * 100.0) as f32, "%")
                }
                Token::Dimension {
                    value, ref unit, ..
                } => serialize::with_unit(value, &unit.to_ascii_lowercase()),
                Token::Function(ref name) => {
                    let name = name.to_ascii_lowercase();
                    let mut inner = Vec::new();
                    let scale =
                        matches!(&*name, "scale" | "scalex" | "scaley" | "scalez" | "scale3d");
                    self.scale += usize::from(scale);
                    let fine =
                        input.parse_nested_block(|i| match self.parts(i, depth + 1, &mut inner) {
                            true => Ok(()),
                            false => Err(cssparser::ParseError::<()>::custom(())),
                        });
                    self.scale -= usize::from(scale);
                    if fine.is_err() {
                        return false;
                    }
                    let end = input.position().byte_index();
                    if name == "drop-shadow" {
                        by_kind(&mut inner);
                    }
                    let shown = match name.strip_suffix(['x', 'y', 'z']) {
                        Some(n) if matches!(n, "translate" | "scale" | "rotate" | "skew") => {
                            format!("{n}{}", name[n.len()..].to_ascii_uppercase())
                        }
                        _ => name.clone(),
                    };
                    let own = || format!("{shown}({})", join(&inner));
                    match &*name {
                        "rgb" | "rgba" | "hsl" | "hsla" | "hwb" => {
                            self.color(start, end).unwrap_or_else(own)
                        }
                        "calc" | "min" | "max" | "clamp" | "round" | "mod" | "rem" | "abs"
                        | "sign" | "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "atan2"
                        | "pow" | "sqrt" | "hypot" | "log" | "exp" => {
                            self.sum(start, end).unwrap_or_else(own)
                        }
                        _ => own(),
                    }
                }
                Token::ParenthesisBlock | Token::SquareBracketBlock => {
                    let (open, close) = match token {
                        Token::ParenthesisBlock => ('(', ')'),
                        _ => ('[', ']'),
                    };
                    let mut inner = Vec::new();
                    let fine =
                        input.parse_nested_block(|i| match self.parts(i, depth + 1, &mut inner) {
                            true => Ok(()),
                            false => Err(cssparser::ParseError::<()>::custom(())),
                        });
                    if fine.is_err() {
                        return false;
                    }
                    format!("{open}{}{close}", join(&inner))
                }
                Token::Delim(c) => c.to_string(),
                Token::Comment(_) => continue,
                _ => return false,
            };
            let apart = matches!(token, Token::Comma | Token::Delim(_));
            match out.last_mut() {
                Some(last) if joined && !apart => last.push_str(&text),
                _ => out.push(text),
            }
            joined = !apart;
        }
    }

    fn color(&self, start: usize, end: usize) -> Option<String> {
        let text = self.text.get(start..end)?;
        let (env, style) = (Env::default(), Default::default());
        let cx = Cx::probe(&env, &style);
        match parse::color(&mut Parser::new(text), &cx).ok()? {
            Color::Rgba(c) if !cx.dependent.get() => Some(serialize::color(c)),
            _ => None,
        }
    }

    /// The result of a calculation, if it needs nothing of the element.
    fn sum(&self, start: usize, end: usize) -> Option<String> {
        let text = self.text.get(start..end)?;
        let (env, style) = (Env::default(), Default::default());
        let cx = Cx::probe(&env, &style);
        let number = parse::number(&mut Parser::new(text), &cx).ok();
        let number = number.map(|n| serialize::with_unit(n, ""));
        let length = || {
            let l = parse::length_percentage(&mut Parser::new(text), &cx).ok()?;
            Some(serialize::length_text(&l))
        };
        let angle = || {
            let a = parse::angle(&mut Parser::new(text), &cx).ok()?;
            Some(serialize::with_unit(a, "deg"))
        };
        let own = number.or_else(length).or_else(angle)?;
        if cx.dependent.get() {
            return None;
        }
        Some(match own.ends_with(')') {
            true => own,
            false => format!("calc({own})"),
        })
    }

    /// A zero gets a unit where it stands for a length or an angle.
    fn zero(&mut self, start: usize, end: usize) -> String {
        self.zeros += 1;
        if self.zeros > MAX_ZEROS {
            return "0".into();
        }
        let takes = |other: &str| {
            let text = [&self.text[..start], other, &self.text[end..]].concat();
            BlockBuilder::new(Rc::default()).add(self.name, &text)
        };
        let units = ["1", "1px", "1deg"];
        let unit = units.into_iter().find(|u| takes(u)).unwrap_or("1");
        format!("0{}", &unit[1..])
    }
}

/// Shadows: the colour, the lengths, `inset`.
fn by_kind(shadow: &mut [String]) {
    shadow.sort_by_key(|p| match p.as_bytes().first() {
        _ if p == "inset" => 2,
        _ if p.starts_with("calc(") => 1,
        Some(b'0'..=b'9' | b'-' | b'+' | b'.') => 1,
        _ => 0,
    });
}

fn quoted(s: &str) -> String {
    let mut out = String::new();
    // Writing to a string does not fail.
    let _ = cssparser::serialize_string(s, &mut out);
    out
}

fn join(parts: &[String]) -> String {
    let mut out = String::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 && p != "," {
            out.push(' ');
        }
        out.push_str(p);
    }
    out
}

/// The shortest form of shorthands with sides, and the order of those with
/// parts of different kinds.
fn shorten(name: &str, mut parts: Vec<String>) -> String {
    let plain = !parts.iter().any(|p| p == "," || p == "/");
    let sides = matches!(
        name,
        "margin"
            | "padding"
            | "inset"
            | "border-width"
            | "border-style"
            | "border-color"
            | "border-radius"
            | "border-image-width"
            | "border-image-outset"
            | "scroll-margin"
            | "scroll-padding"
    );
    let pair = matches!(
        name,
        "gap"
            | "overflow"
            | "overscroll-behavior"
            | "border-spacing"
            | "grid-gap"
            | "scale"
            | "place-content"
            | "place-items"
            | "place-self"
            | "background-repeat"
            | "mask-repeat"
            | "border-block-width"
            | "border-block-style"
            | "border-block-color"
            | "border-inline-width"
            | "border-inline-style"
            | "border-inline-color"
            | "margin-block"
            | "margin-inline"
            | "padding-block"
            | "padding-inline"
            | "inset-block"
            | "inset-inline"
            | "scroll-margin-block"
            | "scroll-margin-inline"
            | "scroll-padding-block"
            | "scroll-padding-inline"
    );
    if plain && (sides || pair) {
        if parts.len() == 4 && parts[3] == parts[1] {
            parts.pop();
        }
        if parts.len() == 3 && parts[2] == parts[0] {
            parts.pop();
        }
        if parts.len() == 2 && parts[1] == parts[0] {
            parts.pop();
        }
        return join(&parts);
    }
    let takes = |name: &str, p: &str| BlockBuilder::new(Rc::default()).add(name, p);
    let line = name == "outline"
        || name == "column-rule"
        || name.strip_prefix("border").is_some_and(|side| {
            let side = side.trim_end_matches("-start").trim_end_matches("-end");
            matches!(
                side,
                "" | "-top" | "-right" | "-bottom" | "-left" | "-block" | "-inline"
            )
        });
    if line && plain {
        // Width, style and colour, without the initial ones.
        let first = parts.first().cloned().unwrap_or_default();
        let kind = |p: &String| match () {
            _ if takes("border-top-width", p) => 0,
            _ if takes("border-top-style", p) => 1,
            _ => 2,
        };
        parts.sort_by_key(kind);
        parts.retain(|p| !matches!(&**p, "medium" | "none" | "currentcolor"));
        if parts.is_empty() {
            return first;
        }
    }
    if matches!(name, "box-shadow" | "text-shadow") {
        parts.split_mut(|p| p == ",").for_each(by_kind);
    }
    if name == "text-decoration" && plain {
        let kind = |p: &String| match () {
            _ if takes("text-decoration-line", p) => 0,
            _ if takes("text-decoration-thickness", p) => 1,
            _ if takes("text-decoration-style", p) => 2,
            _ => 3,
        };
        parts.sort_by_key(kind);
    }
    // Two keywords for a position: x first.
    if matches!(
        name,
        "object-position" | "background-position" | "mask-position"
    ) || name == "transform-origin"
    {
        for one in parts.split_mut(|p| p == ",") {
            if let [a, b] = one {
                let vertical = |s: &str| matches!(s, "top" | "bottom");
                if vertical(a) || matches!(b.as_str(), "left" | "right") {
                    std::mem::swap(a, b);
                }
            }
        }
    }
    if name == "flex" && plain {
        match &*parts {
            [one] if one == "none" => return "0 0 auto".into(),
            [one] if one == "auto" => return "1 1 auto".into(),
            _ => {}
        }
        let is_number = |p: &String| takes("flex-grow", p);
        let basis = parts.iter().position(|p| !is_number(p));
        let basis = basis.map(|i| parts.remove(i));
        let grow = parts.first().map_or("1", |p| p);
        let shrink = parts.get(1).map_or("1", |p| p);
        let basis = basis.as_deref().unwrap_or("0%");
        return format!("{grow} {shrink} {basis}");
    }
    join(&parts)
}
