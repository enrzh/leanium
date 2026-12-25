//! `attr()`: the attributes of an element for its declarations, and which
//! parts of a text come from them. Those may not become part of a URL, or a
//! sheet could send what is in the page elsewhere.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cssparser::{ParseError, Parser, Token};

use crate::parse::Blanks;
use crate::parse::Res;
use crate::typed::{self, Syntax};
use crate::vars::{self, Level, Values};

/// Around what comes from an attribute; comments, so that parsers skip them.
const BEGIN: &str = "/*\u{fdd1}*/";
const END: &str = "/*\u{fdd2}*/";
/// Between a value as scripts see it and the same with marks.
const SPLIT: char = '\u{fdd0}';

/// How much text of attributes one element may parse for its style.
const MAX_WORK: usize = 1 << 22;

/// The attributes that the declarations of an element ask for.
#[derive(Debug, Default)]
pub(crate) struct Attributes {
    /// Names are lower case then.
    pub html: bool,
    pub values: Vec<(Rc<str>, Option<Rc<str>>)>,
    /// Those whose text is being replaced, each inside of the one before, and
    /// whether it leads back to itself.
    busy: RefCell<Vec<(Rc<str>, bool)>>,
    /// Where those of the present property start in `busy`.
    start: Cell<usize>,
    work: Cell<usize>,
    /// The place among the siblings and how many there are, if asked for.
    siblings: Option<(u32, u32)>,
}

impl Attributes {
    pub fn new(
        html: bool,
        values: Vec<(Rc<str>, Option<Rc<str>>)>,
        siblings: Option<(u32, u32)>,
    ) -> Self {
        Attributes {
            html,
            values,
            siblings,
            ..Default::default()
        }
    }

    pub fn siblings(&self) -> (u32, u32) {
        self.siblings.unwrap_or((1, 1))
    }

    /// Another style is computed.
    pub fn restart(&self) {
        self.work.set(0);
        self.start.set(0);
        self.busy.borrow_mut().clear();
    }

    /// Another property begins; returns what [`leave`](Self::leave) needs.
    pub fn enter(&self) -> usize {
        self.start.replace(self.busy.borrow().len())
    }

    pub fn leave(&self, start: usize) {
        self.start.set(start);
    }

    /// The name as it is in the page, and the text without what only this
    /// file may write.
    fn get(&self, name: &str) -> (Rc<str>, Option<Rc<str>>) {
        let name: Rc<str> = match self.html {
            true => name.to_ascii_lowercase().into(),
            false => name.into(),
        };
        let found = self.values.iter().find(|(n, _)| *n == name);
        let text = found.and_then(|(_, v)| v.clone());
        let own = |c: char| matches!(c, SPLIT | '\u{fdd1}' | '\u{fdd2}');
        let text = text.map(|t| match t.contains(own) {
            true => t.replace(own, "\u{fffd}").into(),
            false => t,
        });
        (name, text)
    }

    /// Whether the attribute is being replaced already. If so, it and all
    /// that lead to it have no value.
    fn is_busy(&self, name: &str) -> bool {
        let mut busy = self.busy.borrow_mut();
        let own = &mut busy[self.start.get()..];
        let at = own.iter().position(|b| *b.0 == *name);
        at.inspect(|i| own[*i..].iter_mut().for_each(|b| b.1 = true))
            .is_some()
    }

    /// The text of an attribute with everything replaced.
    fn replaced(&self, name: Rc<str>, text: &str, values: &mut dyn Values) -> Option<String> {
        self.busy.borrow_mut().push((name, false));
        let out = vars::substitute(text, values);
        let (_, looped) = self.busy.borrow_mut().pop()?;
        out.filter(|_| !looped).map(|s| strip(&s))
    }

    fn spend(&self, text: &str) -> bool {
        self.work.set(self.work.get() + 64 + text.len());
        self.work.get() <= MAX_WORK
    }
}

// ----- which attributes -----

/// Adds the names of the attributes that a text asks for. `false` if they do
/// not show, as they come from elsewhere.
pub(crate) fn names_in(text: &str, names: &mut Vec<Rc<str>>) -> bool {
    collect(&mut Parser::new(text), names).is_ok()
}

fn collect(input: &mut Parser, names: &mut Vec<Rc<str>>) -> Res<()> {
    let Some(_level) = Level::enter() else {
        return Err(ParseError::custom(()));
    };
    while let Ok(t) = input.next() {
        let is_attr = match t {
            Token::Function(name) => name.eq_ignore_ascii_case("attr"),
            Token::ParenthesisBlock | Token::SquareBracketBlock | Token::CurlyBracketBlock => false,
            _ => continue,
        };
        input.parse_nested_block(|i| {
            if is_attr {
                names.push((&**i.expect_ident()?).into());
            }
            collect(i, names)
        })?;
    }
    Ok(())
}

// ----- the value -----

/// What the first argument of an `attr()` gives.
pub(crate) enum Read {
    Value(String),
    /// There is no such attribute, and no type was asked for.
    Missing,
    Invalid,
}

enum Kind {
    /// The text as a string.
    Raw,
    /// A number, with a unit.
    Number(String),
    Type(Syntax),
}

/// Reads an attribute; `text` is its name and type.
pub(crate) fn read(text: &str, values: &mut dyn Values) -> Read {
    let mut input = Parser::new(text);
    let Ok((name, kind)) = parts(&mut input) else {
        return Read::Invalid;
    };
    let Some(all) = values.attributes() else {
        return Read::Invalid;
    };
    let (name, value) = all.get(&name);
    let Some(value) = value.filter(|v| all.spend(v)) else {
        return match kind {
            None => Read::Missing,
            Some(_) => Read::Invalid,
        };
    };
    let busy = all.is_busy(&name);
    let out = match kind.unwrap_or(Kind::Raw) {
        Kind::Raw => {
            let mut s = String::with_capacity(value.len() + 2);
            let _ = cssparser::serialize_string(&value, &mut s);
            Some(s)
        }
        _ if busy => None,
        Kind::Number(unit) => {
            let mut i = Parser::new(&value);
            let fits = matches!(i.next(), Ok(Token::Number { .. })) && i.is_exhausted();
            // Without comments around it.
            let plain = value.css_trim();
            let digits = !plain.contains('/');
            (fits && digits).then(|| format!("{plain}{unit}"))
        }
        Kind::Type(syntax) => typed_value(&syntax, name, &value, &all, values),
    };
    out.map_or(Read::Invalid, Read::Value)
}

fn typed_value(
    syntax: &Syntax,
    name: Rc<str>,
    text: &str,
    all: &Attributes,
    values: &mut dyn Values,
) -> Option<String> {
    let replaced;
    let mut text = text;
    if vars::has_substitution(text) {
        replaced = all.replaced(name, text, values)?;
        text = &replaced;
    }
    let text = text.css_trim();
    if !is_whole(text) {
        return None;
    }
    if syntax.is_any() {
        return Some(text.into());
    }
    let cx = values.asked()?.cx;
    typed::compute(syntax, text, &cx.with_em(cx.em))?;
    if !allows(&format!("{BEGIN}{text}{END}")) {
        return None;
    }
    let mut input = Parser::new(text);
    let is_dimension = matches!(input.next(), Ok(Token::Dimension { .. }));
    Some(match is_dimension && input.is_exhausted() {
        true => text.to_ascii_lowercase(),
        false => text.into(),
    })
}

/// Whether a text ends where it seems to, whatever follows, and is a value.
fn is_whole(text: &str) -> bool {
    let more = format!("{text};");
    let mut input = Parser::new(&more);
    let mut ended = false;
    while let Ok(t) = input.next_including_whitespace_and_comments() {
        if ended || matches!(t, Token::Delim('!')) {
            return false;
        }
        ended = matches!(t, Token::Semicolon);
    }
    ended && vars::is_well_formed(text)
}

fn parts(input: &mut Parser) -> Res<(Rc<str>, Option<Kind>)> {
    let bad = || Err(ParseError::custom(()));
    // As `|name` it says that there is no namespace; there are no names for
    // others here.
    if input.try_parse(|i| i.expect_delim('|')).is_ok() {
        let start = input.position();
        let is_name = matches!(
            input.next_including_whitespace_and_comments(),
            Ok(Token::Ident(_))
        );
        if !is_name {
            return bad();
        }
        let name = Parser::new(input.slice_from(start))
            .expect_ident_cloned()?
            .to_string();
        return Ok((name.into(), kind(input)?));
    }
    let name: Rc<str> = (&**input.expect_ident()?).into();
    Ok((name, kind(input)?))
}

fn kind(input: &mut Parser) -> Res<Option<Kind>> {
    let bad = || Err(ParseError::custom(()));
    if input.is_exhausted() {
        return Ok(None);
    }
    let is_type = match input.next()? {
        Token::Delim('%') => Err("%".to_owned()),
        Token::Ident(name) => Err(name.to_ascii_lowercase()),
        Token::Function(name) if name.eq_ignore_ascii_case("type") => Ok(()),
        _ => return bad(),
    };
    let kind = match is_type {
        Ok(()) => input.parse_nested_block(|i| {
            let start = i.position();
            while i.next().is_ok() {}
            Syntax::parse(i.slice_from(start))
                .map(Kind::Type)
                .ok_or(ParseError::custom(()))
        })?,
        Err(name) => match &*name {
            "raw-string" => Kind::Raw,
            "number" => Kind::Number(String::new()),
            unit if unit == "%" || is_unit(unit) => Kind::Number(name),
            _ => return bad(),
        },
    };
    input.expect_exhausted()?;
    Ok(Some(kind))
}

fn is_unit(name: &str) -> bool {
    const UNITS: &[&str] = &[
        "px", "em", "rem", "ex", "rex", "cap", "rcap", "ch", "rch", "ic", "ric", "lh", "rlh",
        "cqw", "cqh", "cqi", "cqb", "cqmin", "cqmax", "cm", "mm", "q", "in", "pt", "pc", "deg",
        "grad", "rad", "turn", "s", "ms", "hz", "khz", "dpi", "dpcm", "dppx", "x", "fr",
    ];
    let of_viewport = |n: &str| matches!(n, "vw" | "vh" | "vi" | "vb" | "vmin" | "vmax");
    let sized = name.strip_prefix(['s', 'l', 'd']).is_some_and(of_viewport);
    UNITS.contains(&name) || of_viewport(name) || sized
}

// ----- where a text comes from -----

/// Marks a text as one that comes from an attribute.
pub(crate) fn mark(text: &str) -> String {
    format!("{BEGIN}{text}{END}")
}

/// Whether a part of the text comes from an attribute.
pub(crate) fn is_marked(text: &str) -> bool {
    text.contains('\u{fdd1}')
}

/// The text without marks.
pub(crate) fn strip(text: &str) -> String {
    if !is_marked(text) {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    for part in text.split(BEGIN).flat_map(|p| p.split(END)) {
        // It is shorter than what was allowed before.
        let _ = vars::push(&mut out, part);
    }
    out
}

/// A text with marks as the value of a custom property: first as scripts see
/// it.
pub(crate) fn seal(text: &str) -> String {
    format!("{}{SPLIT}{text}", strip(text).css_trim())
}

/// The value of a custom property as scripts see it.
pub(crate) fn plain(value: &str) -> &str {
    value.split_once(SPLIT).map_or(value, |v| v.0)
}

/// The value of a custom property with marks, if it has some.
pub(crate) fn marked(value: &str) -> &str {
    value.split_once(SPLIT).map_or(value, |v| v.1)
}

/// Whether no URL is made of what comes from an attribute.
pub(crate) fn allows(text: &str) -> bool {
    free(&mut Parser::new(text), &mut 0, false).is_ok()
}

/// `count` is the number of marks that are open; `urls` whether strings are
/// URLs here.
fn free(input: &mut Parser, count: &mut usize, urls: bool) -> Res<()> {
    let bad = || Err(ParseError::custom(()));
    let Some(_level) = Level::enter() else {
        return bad();
    };
    loop {
        let urls = match input.next_including_whitespace_and_comments() {
            Err(_) => return Ok(()),
            Ok(Token::Comment("\u{fdd1}")) => {
                *count += 1;
                continue;
            }
            Ok(Token::Comment("\u{fdd2}")) => {
                *count = count.saturating_sub(1);
                continue;
            }
            Ok(Token::Comment(_) | Token::WhiteSpace(_)) => continue,
            Ok(Token::UnquotedUrl(_)) if *count > 0 => return bad(),
            Ok(_) if *count > 0 && urls => return bad(),
            Ok(Token::Function(name)) => {
                let name = name.to_ascii_lowercase();
                match &*name {
                    "url" | "src" if *count > 0 => return bad(),
                    "url" | "src" | "image-set" | "-webkit-image-set" => true,
                    // What is in there says nothing about a URL.
                    n if n.ends_with("-gradient") => false,
                    _ => urls,
                }
            }
            Ok(Token::ParenthesisBlock | Token::SquareBracketBlock | Token::CurlyBracketBlock) => {
                urls
            }
            Ok(_) => continue,
        };
        input.parse_nested_block(|i| free(i, count, urls))?;
    }
}
