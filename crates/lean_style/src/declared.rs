//! Declarations as scripts see them in `element.style`: whether a property
//! takes a value, and the text of it (CSSOM, 6.7.2 "serialize a CSS value").
//!
//! Values are kept by the engine in the form that layout needs, so this works
//! on the text, piece by piece.

use std::rc::Rc;

use cssparser::{Parser, Token};

use crate::calc;
use crate::declarations::is_replaced;
use crate::declarations::BlockBuilder;
use crate::media;
use crate::parse::Blanks;
use crate::parse::{self, Cx, Env};
use crate::serialize;
use crate::shorthands::Property;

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
    let Some(property) = property.filter(|p| !is_replaced(*p, value)) else {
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

/// What follows `@media`, `@container` or `@supports` (`rule` without the
/// `@`) as CSSOM shows it, in `conditionText`, `mediaText` and the `media` of
/// `matchMedia()`. Media queries that cannot be parsed become `not all`.
pub fn condition_text(rule: &str, text: &str) -> String {
    let mut input = Parser::new(text);
    let is = |r: &str| rule.eq_ignore_ascii_case(r);
    if is("supports") {
        return supports_text(&mut input, text);
    }
    if !is("media") {
        let mut out = String::new();
        return match condition(&mut input, 0, Asked::Container, &mut out) {
            Some(()) => out,
            None => text.css_trim().into(),
        };
    }
    if input.is_exhausted() {
        return String::new();
    }
    let one = |i: &mut Parser| -> parse::Res<String> {
        let start = i.state();
        let is_fine = media::is_media_query(i);
        while i.next().is_ok() {}
        let whole = i.slice_from(start.position()).css_trim().to_owned();
        i.reset(&start);
        let mut out = String::new();
        let shown = match is_fine {
            true => condition(i, 0, Asked::Media, &mut out).map_or(whole, |()| out),
            false => "not all".into(),
        };
        while i.next().is_ok() {}
        Ok(match shown.strip_prefix("all and ") {
            Some(rest) => rest.into(),
            None => shown,
        })
    };
    let all = input.parse_comma_separated(one);
    all.map_or_else(|_| "not all".into(), |all| all.join(", "))
}

/// Only the space in `at-rule()` is not kept.
fn supports_text(input: &mut Parser, text: &str) -> String {
    let mut out = String::new();
    let mut copied = input.position();
    loop {
        let start = input.position();
        match input.next_including_whitespace_and_comments() {
            Err(_) => break,
            Ok(Token::Function(f)) if f.eq_ignore_ascii_case("at-rule") => {}
            Ok(_) => continue,
        }
        let rule = input.parse_nested_block(|i| -> parse::Res<String> {
            let name = match i.next()? {
                Token::AtKeyword(name) => serialize::ident(name),
                _ => return parse::err(),
            };
            i.expect_exhausted()?;
            Ok(name)
        });
        if let Ok(rule) = rule {
            out.push_str(input.slice(copied..start));
            out.push_str(&format!("at-rule(@{rule})"));
            copied = input.position();
        }
    }
    let rest = text.len() - input.slice_from(copied).len();
    out.push_str(&text[rest..]);
    out.css_trim().into()
}

/// What features are about.
#[derive(Clone, Copy, PartialEq)]
enum Asked {
    Media,
    Container,
    /// `style()`: declarations.
    Style,
}

/// Writes a condition, that is, everything around the features. `None` if it
/// is something else.
fn condition(input: &mut Parser, depth: usize, asked: Asked, out: &mut String) -> Option<()> {
    if depth > MAX_DEPTH {
        return None;
    }
    // Two blocks have a word between them.
    let mut ready = true;
    loop {
        let (is_function, name) = match input.next() {
            Err(_) => return Some(()),
            Ok(Token::Comma) => {
                out.push(',');
                ready = true;
                continue;
            }
            Ok(Token::Ident(word)) => {
                let is_word = ["and", "or", "not", "only"]
                    .iter()
                    .any(|w| word.eq_ignore_ascii_case(w));
                let word = match is_word || asked == Asked::Media && !word.starts_with("--") {
                    true => serialize::ident(&word.to_ascii_lowercase()),
                    false => serialize::ident(word),
                };
                if !out.is_empty() && !out.ends_with('(') {
                    out.push(' ');
                }
                // It says nothing; only old browsers needed it.
                match word == "only" {
                    true => out.truncate(out.trim_end().len()),
                    false => out.push_str(&word),
                }
                ready = true;
                continue;
            }
            Ok(Token::ParenthesisBlock) => (false, String::new()),
            Ok(Token::Function(name)) => (true, serialize::ident(&name.to_ascii_lowercase())),
            Ok(_) => return None,
        };
        if !std::mem::take(&mut ready) {
            return None;
        }
        if !out.is_empty() && !out.ends_with('(') {
            out.push(' ');
        }
        let asked = match is_function && name == "style" {
            true => Asked::Style,
            false => asked,
        };
        let known = !is_function || matches!(&*name, "style" | "scroll-state");
        let inner = input.parse_nested_block(|i| -> parse::Res<String> {
            let state = i.state();
            let mut inner = String::new();
            if known && !i.is_exhausted() && condition_like(i) {
                i.reset(&state);
                if condition(i, depth + 1, asked, &mut inner).is_some() {
                    return Ok(inner);
                }
            }
            i.reset(&state);
            if known {
                if let Some(f) = feature(i, asked == Asked::Style) {
                    return Ok(f);
                }
            }
            i.reset(&state);
            while i.next().is_ok() {}
            Ok(i.slice_from(state.position()).into())
        });
        out.push_str(&format!("{name}({})", inner.ok()?));
    }
}

/// Whether there is no feature right here, only in parentheses.
fn condition_like(input: &mut Parser) -> bool {
    let mut blocks = 0;
    loop {
        match input.next() {
            Err(_) => return blocks > 0,
            Ok(Token::ParenthesisBlock | Token::Function(_)) => blocks += 1,
            Ok(Token::Ident(w))
                if ["and", "or", "not"]
                    .iter()
                    .any(|k| w.eq_ignore_ascii_case(k)) => {}
            Ok(_) => return false,
        }
    }
}

/// Writes a feature: `(name)`, `(name: value)` or `(value < name)`.
fn feature(input: &mut Parser, is_style: bool) -> Option<String> {
    let start = input.state();
    // Which is the name decides how to read the values.
    let mut names = Vec::new();
    while let Ok(t) = input.next() {
        if let Token::Ident(n) = t {
            names.push(n.to_string());
        }
    }
    input.reset(&start);
    let first = names.first()?;
    let leads = input.next().is_ok_and(|t| matches!(t, Token::Ident(_)));
    if leads && input.is_exhausted() && first.starts_with("--") {
        return Some(serialize::ident(first));
    }
    if leads && input.try_parse(|i| i.expect_colon()).is_ok() {
        let value = input.position();
        while input.next().is_ok() {}
        let value = input.slice_from(value).css_trim();
        if first.starts_with("--") {
            return Some(format!("{}: {value}", serialize::ident(first)));
        }
        if is_style {
            return match check_declaration(first, value) {
                DeclarationCheck::Valid(v) => Some(format!("{}: {v}", first.to_ascii_lowercase())),
                _ => None,
            };
        }
    }
    input.reset(&start);
    let name = names
        .iter()
        .map(|n| n.to_ascii_lowercase())
        .find(|n| media::is_range(n))
        .unwrap_or_else(|| match first.starts_with("--") {
            true => first.clone(),
            false => first.to_ascii_lowercase(),
        });
    let mut out = String::new();
    loop {
        // One side, up to an operator.
        let from = input.position();
        let (op, to) = loop {
            // What comes before this token includes the whole of a function.
            let state = input.state();
            let token = input.next_including_whitespace().cloned();
            let to = input.position();
            let op = match token {
                Err(_) => break (None, to),
                Ok(Token::Colon) => ": ",
                Ok(Token::Delim('=')) => " = ",
                Ok(Token::Delim('<')) => " < ",
                Ok(Token::Delim('>')) => " > ",
                Ok(_) => continue,
            };
            break (Some(op), state.position());
        };
        let side = input.slice(from..to).css_trim();
        if side.eq_ignore_ascii_case(&name) {
            out.push_str(&serialize::ident(&name));
        } else {
            out.push_str(&feature_value(&name, side)?);
        }
        let Some(mut op) = op else {
            return Some(out);
        };
        let or_equal = matches!(op, " < " | " > ")
            && input
                .try_parse(|i| match i.next_including_whitespace() {
                    Ok(Token::Delim('=')) => Ok(()),
                    _ => Err(()),
                })
                .is_ok();
        if or_equal {
            op = if op == " < " { " <= " } else { " >= " };
        }
        out.push_str(op);
    }
}

fn feature_value(name: &str, value: &str) -> Option<String> {
    let mut input = Parser::new(value);
    if name.ends_with("resolution") && value.contains('(') {
        let (env, style) = (Env::default(), Default::default());
        let sum = media::resolution(&mut input, &Cx::probe(&env, &style)).ok()?;
        return Some(format!("calc({})", serialize::with_unit(sum, "dppx")));
    }
    let bare = name.trim_start_matches("min-").trim_start_matches("max-");
    let is_length = ["width", "height", "inline-size", "block-size"]
        .iter()
        .any(|n| bare.trim_start_matches("device-") == *n);
    let mut writer = Writer {
        name: if is_length { "width" } else { "" },
        text: value,
        keep_case: false,
        zeros: 0,
        scale: 0,
    };
    let mut parts = Vec::new();
    let fine = writer.parts(&mut input, 0, &mut parts) && !parts.is_empty();
    fine.then(|| join(&parts))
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
        "position-try",
    ];
    // All words of these are of CSS.
    let is_variant = name.starts_with("font-variant") && name != "font-variant-alternates";
    !is_variant && starts.iter().any(|s| name.starts_with(s))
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
                    match int_value {
                        _ if value == 0.0 => self.zero(start, end),
                        // More digits than the other number has.
                        Some(i) if i as f32 == value => i.to_string(),
                        _ => serialize::with_unit(value, ""),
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
                        name if crate::color::is_function(name) => {
                            self.color(start, end).unwrap_or_else(own)
                        }
                        "calc-size" => {
                            let text = self.text.get(start..end).unwrap_or("");
                            let mut again = Parser::new(text);
                            let shown = match again.next().is_ok() {
                                true => calc_size(&mut again),
                                false => None,
                            };
                            shown.unwrap_or_else(own)
                        }
                        name if calc::is_math(name) => {
                            // From the function on: its token has been read.
                            let text = self.text.get(start..end).unwrap_or("");
                            let mut again = Parser::new(text);
                            let shown = match again.next().is_ok() {
                                true => calc::text(name, &mut again, self.name == "opacity"),
                                false => None,
                            };
                            shown.unwrap_or_else(own)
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
        crate::color::specified(self.text.get(start..end)?)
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

/// The order in which the parts of `font-variant` are written.
const VARIANTS: [&str; 37] = [
    "common-ligatures",
    "no-common-ligatures",
    "discretionary-ligatures",
    "no-discretionary-ligatures",
    "historical-ligatures",
    "no-historical-ligatures",
    "contextual",
    "no-contextual",
    "small-caps",
    "all-small-caps",
    "petite-caps",
    "all-petite-caps",
    "unicase",
    "titling-caps",
    "historical-forms",
    "lining-nums",
    "oldstyle-nums",
    "proportional-nums",
    "tabular-nums",
    "diagonal-fractions",
    "stacked-fractions",
    "ordinal",
    "slashed-zero",
    "jis78",
    "jis83",
    "jis90",
    "jis04",
    "simplified",
    "traditional",
    "full-width",
    "proportional-width",
    "ruby",
    "sub",
    "super",
    "text",
    "emoji",
    "unicode",
];

/// Changes what is between the commas.
fn by_layer(parts: Vec<String>, f: impl Fn(Vec<String>) -> Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(parts.len() + 1);
    for (i, one) in parts.split(|p| p == ",").enumerate() {
        if i > 0 {
            out.push(",".into());
        }
        out.extend(f(one.to_vec()));
    }
    out
}

/// A position with both of its axes, x first.
fn both_axes(words: Vec<String>) -> Vec<String> {
    let is_side = |s: &str| matches!(s, "left" | "right" | "top" | "bottom");
    let vertical = |s: &[String]| matches!(s.first().map(|s| &**s), Some("top" | "bottom"));
    if matches!(&*words, [one] if matches!(&**one, "auto" | "normal")) {
        return words;
    }
    // With more than two words, a side may have a distance behind it.
    let has = |i: usize| {
        let next = words.get(i + 1).map(|s| &**s);
        let is_word = |s: &str| s == "center" || is_side(s);
        words.len() > 2 && is_side(&words[i]) && next.is_some_and(|n| !is_word(n))
    };
    let first = match words.len() {
        0 => return words,
        _ if has(0) => 2,
        _ => 1,
    };
    let (a, b) = words.split_at(first);
    let center = ["center".to_owned()];
    let b = if b.is_empty() { &center[..] } else { b };
    let horizontal = |s: &[String]| matches!(s.first().map(|s| &**s), Some("left" | "right"));
    match vertical(a) || horizontal(b) {
        true => [b, a].concat(),
        false => [a, b].concat(),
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

/// Makes one part of `safe` and `unsafe` and the position behind them, and of
/// `last baseline` and `legacy left`.
fn join_positions(parts: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(parts.len());
    let is_side = |p: &str| matches!(p, "left" | "right" | "center");
    for p in parts {
        let others = out.len() > 1;
        match out.last_mut() {
            Some(l) if matches!(&**l, "safe" | "unsafe" | "last") => *l = format!("{l} {p}"),
            // Only what is said of `justify-items`, which is the second.
            Some(l) if l == "legacy" && is_side(&p) => *l = format!("legacy {p}"),
            Some(l) if others && p == "legacy" && is_side(l) => *l = format!("legacy {l}"),
            _ => out.push(p),
        }
    }
    out
}

/// The shortest form of shorthands with sides, and the order of those with
/// parts of different kinds.
fn shorten(name: &str, mut parts: Vec<String>) -> String {
    if name.starts_with("position-") {
        let text = join(&parts);
        return crate::anchor::specified_text(name, &text).unwrap_or(text);
    }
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
            | "border-top-left-radius"
            | "border-top-right-radius"
            | "border-bottom-right-radius"
            | "border-bottom-left-radius"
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
    if name.starts_with("place-") {
        // `first` says nothing that `baseline` does not.
        parts.retain(|p| p != "first");
        parts = join_positions(parts);
        // The other half is not a baseline too, so it is always written.
        if name == "place-content" && parts.len() == 1 && parts[0].ends_with("baseline") {
            parts.push("start".into());
        }
    }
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
    if matches!(
        name,
        "object-position"
            | "background-position"
            | "mask-position"
            | "offset-position"
            | "offset-anchor"
    ) {
        parts = by_layer(parts, both_axes);
    }
    if matches!(name, "background-size" | "mask-size") {
        parts = by_layer(parts, |mut one| {
            match &*one {
                [a, b] if a == "auto" && b == "auto" => one.truncate(1),
                [a] if !matches!(&**a, "auto" | "cover" | "contain") => one.push("auto".into()),
                _ => {}
            }
            one
        });
    }
    if matches!(name, "grid" | "grid-template" | "grid-template-areas") {
        for p in parts.iter_mut().filter(|p| p.starts_with('"')) {
            // One dot is as good as several.
            let cell = |c: &str| match c.bytes().all(|b| b == b'.') {
                true => ".".to_owned(),
                false => c.to_owned(),
            };
            let row = p.trim_matches('"').split_ascii_whitespace();
            *p = format!("\"{}\"", row.map(cell).collect::<Vec<_>>().join(" "));
        }
    }
    if name == "font-feature-settings" {
        parts = by_layer(parts, |mut one| {
            match one.get(1).map(|v| &**v) {
                Some("1" | "on") => one.truncate(1),
                Some("off") => one = vec![one.swap_remove(0), "0".into()],
                _ => {}
            }
            one
        });
    }
    if name.starts_with("font-variant") {
        parts.sort_by_key(|p| VARIANTS.iter().position(|v| v == p));
    }
    if name == "grid-auto-flow" && parts.iter().any(|p| p == "dense") {
        let column = parts.iter().any(|p| p == "column");
        return if column { "column dense" } else { "dense" }.into();
    }
    // Two keywords for a position: x first.
    if name == "transform-origin" {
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

/// The text of a `calc-size()` whose token was consumed. It is valid, so it is
/// not too deep.
fn calc_size(input: &mut Parser) -> Option<String> {
    let inside = |i: &mut Parser| -> Result<String, cssparser::ParseError<()>> {
        let bad = || cssparser::ParseError::custom(());
        let own = |i: &mut Parser| {
            i.expect_function_matching("calc-size")?;
            calc_size(i).ok_or(cssparser::ParseError::<()>::custom(()))
        };
        let basis = if let Ok(s) = i.try_parse(own) {
            s
        } else if let Ok(word) = i.try_parse(|i| i.expect_ident_cloned()) {
            word.to_ascii_lowercase()
        } else {
            calc::bare_text(i).ok_or_else(bad)?
        };
        i.expect_comma()?;
        let value = calc::bare_text(i).ok_or_else(bad)?;
        Ok(format!("calc-size({basis}, {value})"))
    };
    input.parse_nested_block(inside).ok()
}
