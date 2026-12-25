//! Values of registered custom properties, between two others.

use std::rc::Rc;

use cssparser::{Parser, Token};

use crate::declarations::Wide;
use crate::interpolate::{Blend, Op};
use crate::motion::{time, Time};
use crate::parse::Blanks;
use crate::parse::{self, err, Cx, Env, Res};
use crate::properties::Value;
use crate::serialize;
use crate::space::Transforms;
use crate::values::*;

/// Values in a list; longer ones just flip.
const MAX_VALUES: usize = 1024;
/// Types in a syntax.
const MAX_TYPES: usize = 64;

/// A type of values.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Type {
    Length,
    Percentage,
    LengthPercentage,
    Number,
    Integer,
    Angle,
    Time,
    Resolution,
    Color,
    TransformFunction,
    TransformList,
    Image,
    Url,
    CustomIdent,
    String,
    /// This word.
    Word(Rc<str>),
}

/// How often a value may come.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Times {
    Once,
    /// `+`
    Spaces,
    /// `#`
    Commas,
}

/// The `syntax` of a registered property.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Syntax(Rc<[(Type, Times)]>);

impl Syntax {
    /// `*`: anything.
    pub fn any() -> Self {
        Syntax(Rc::new([]))
    }

    pub fn is_any(&self) -> bool {
        self.0.is_empty()
    }

    /// `None` if it is not a syntax.
    pub fn parse(text: &str) -> Option<Self> {
        let blank = |c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c');
        if text.trim_matches(blank) == "*" {
            return Some(Self::any());
        }
        let parts: Vec<&str> = text.split('|').take(MAX_TYPES + 1).collect();
        if parts.len() > MAX_TYPES {
            return None;
        }
        let parts = parts.iter().map(|p| Self::one(p.trim_matches(blank)));
        parts.collect::<Option<Vec<_>>>().map(|p| Syntax(p.into()))
    }

    fn one(text: &str) -> Option<(Type, Times)> {
        let times = |s: &str| match s {
            "" => Some(Times::Once),
            "+" => Some(Times::Spaces),
            "#" => Some(Times::Commas),
            _ => None,
        };
        if let Some((name, rest)) = text.strip_prefix('<').and_then(|t| t.split_once('>')) {
            let kind = match name {
                "length" => Type::Length,
                "percentage" => Type::Percentage,
                "length-percentage" => Type::LengthPercentage,
                "number" => Type::Number,
                "integer" => Type::Integer,
                "angle" => Type::Angle,
                "time" => Type::Time,
                "resolution" => Type::Resolution,
                "color" => Type::Color,
                "transform-function" => Type::TransformFunction,
                "transform-list" => Type::TransformList,
                "image" => Type::Image,
                "url" => Type::Url,
                "custom-ident" => Type::CustomIdent,
                "string" => Type::String,
                _ => return None,
            };
            let times = times(rest)?;
            // It is a list already.
            let fits = kind != Type::TransformList || times == Times::Once;
            return fits.then_some((kind, times));
        }
        let mut input = Parser::new(text);
        let word = parse::custom_ident(&mut input).ok()?;
        let rest = input.position();
        while input.next_including_whitespace_and_comments().is_ok() {}
        Some((Type::Word(word), times(input.slice_from(rest))?))
    }
}

/// A value of a type from a `syntax`.
#[derive(Clone, Debug)]
enum Item {
    /// Lengths and percentages.
    Length(LengthPercentage),
    /// A number, with its unit.
    Number(f32, &'static str),
    Integer(i32),
    /// With whether it changes through Oklab.
    Color(Color, Option<crate::color::Exact>),
    /// With the text, as other functions can stand for the same.
    Transforms(Transforms, String),
    /// With nothing in between; as text.
    Other(String),
}

impl Item {
    fn text(&self, current: Rgba) -> String {
        match self {
            Item::Length(l) => serialize::length_text(l),
            Item::Number(v, unit) => serialize::with_unit(*v, unit),
            Item::Integer(v) => v.to_string(),
            // It is that of those who use it.
            Item::Color(Color::Current, _) => "currentcolor".into(),
            Item::Color(_, Some(exact)) => exact.text(),
            Item::Color(c, _) => serialize::color(c.resolve(current)),
            Item::Transforms(_, text) => text.clone(),
            Item::Other(text) => text.clone(),
        }
    }
}

/// Functions of transforms with computed arguments.
fn functions(text: &str, cx: &Cx) -> Res<String> {
    let mut input = Parser::new(text);
    let mut out: Vec<String> = Vec::new();
    while !input.is_exhausted() {
        let name = input.expect_function()?.to_string();
        let is = |s: &str| {
            name.get(..s.len())
                .is_some_and(|n| n.eq_ignore_ascii_case(s))
        };
        let (angles, lengths) = (
            is("rotate") || is("skew"),
            is("translate") || is("perspective"),
        );
        let axis = name.eq_ignore_ascii_case("rotate3d");
        let all = input.parse_nested_block(|i| {
            let mut n = 0;
            i.parse_comma_separated(|i| {
                n += 1;
                Ok(if angles && (!axis || n == 4) {
                    serialize::with_unit(parse::angle(i, cx)?, "deg")
                } else if lengths && parse::try_word(i, "none") {
                    "none".into()
                } else if lengths {
                    serialize::length_text(&parse::length_percentage(i, cx)?)
                } else if let Ok(p) = i.try_parse(|i| i.expect_percentage()) {
                    serialize::with_unit(p, "")
                } else {
                    serialize::with_unit(parse::number(i, cx)?, "")
                })
            })
        })?;
        out.push(format!("{name}({})", all.join(", ")));
    }
    Ok(out.join(" "))
}

fn parse_item(kind: &Type, input: &mut Parser, cx: &Cx) -> Res<Item> {
    // A bare 0 is a length, but none of the others.
    let start = input.state();
    let bare = matches!(input.next(), Ok(Token::Number { .. }));
    input.reset(&start);
    if bare && matches!(kind, Type::Percentage | Type::Angle) {
        return err();
    }
    Ok(match kind {
        Type::Length | Type::Percentage | Type::LengthPercentage => {
            let l = parse::length_percentage(input, cx)?;
            let fits = match kind {
                Type::Length => matches!(l, LengthPercentage::Px(_)),
                Type::Percentage => matches!(l, LengthPercentage::Percent(_)),
                _ => true,
            };
            match fits {
                true => Item::Length(l),
                false => return err(),
            }
        }
        Type::Number => Item::Number(parse::number(input, cx)?, ""),
        Type::Integer => Item::Integer(parse::integer(input, cx)?),
        Type::Angle => Item::Number(parse::angle(input, cx)?, "deg"),
        Type::Time => {
            let Time(ms) = time(input)?;
            Item::Number((ms / 1000.0) as f32, "s")
        }
        Type::Resolution => match crate::media::resolution(input, cx)? {
            v if v >= 0.0 && v.is_finite() => Item::Number(v, "dppx"),
            _ => return err(),
        },
        Type::Color => {
            cx.modern.set(false);
            cx.exact.take();
            let color = parse::color(input, cx)?;
            let exact = cx.exact.take().pop();
            cx.modern.set(false);
            Item::Color(color, exact)
        }
        Type::TransformFunction => {
            let start = input.position();
            input.expect_function()?;
            input.parse_nested_block(|i| -> Res<()> {
                while i.next().is_ok() {}
                Ok(())
            })?;
            let text = input.slice_from(start);
            let all = parse::transform(&mut Parser::new(text), cx)?;
            Item::Transforms(all, functions(text, cx)?)
        }
        Type::TransformList => {
            let start = input.position();
            let all = parse::transform(input, cx)?;
            if all.is_empty() {
                return err();
            }
            Item::Transforms(all, functions(input.slice_from(start), cx)?)
        }
        Type::Image => match parse::image(input, cx)? {
            BackgroundImage::None | BackgroundImage::Unsupported => return err(),
            i => Item::Other(serialize::image(&i, cx.parent.color)),
        },
        Type::Url => {
            let url = cx.url(&input.expect_url()?);
            Item::Other(format!("url({})", serialize::string(&url)))
        }
        Type::CustomIdent => Item::Other(serialize::ident(&parse::custom_ident(input)?)),
        Type::String => Item::Other(serialize::string(&input.expect_string()?)),
        Type::Word(word) => match input.expect_ident()? {
            w if **w == **word => Item::Other(serialize::ident(word)),
            _ => return err(),
        },
    })
}

/// The values in a text, for one of the types in `syntax`: the number of the
/// type, and the separator.
fn parse_all(syntax: &Syntax, text: &str, cx: &Cx) -> Option<(usize, &'static str, Vec<Item>)> {
    let mut parts = syntax.0.iter().enumerate();
    parts.find_map(|(n, (kind, times))| {
        let sep = match times {
            Times::Commas => ", ",
            _ => " ",
        };
        let kind = match (kind, times) {
            // They are not told apart.
            (Type::TransformFunction, Times::Spaces) => &Type::TransformList,
            (kind, _) => kind,
        };
        let mut input = Parser::new(text);
        let mut out = vec![parse_item(kind, &mut input, cx).ok()?];
        while !input.is_exhausted() {
            if *times == Times::Once || out.len() >= MAX_VALUES {
                return None;
            }
            if *times == Times::Commas {
                input.expect_comma().ok()?;
            }
            out.push(parse_item(kind, &mut input, cx).ok()?);
        }
        Some((n, sep, out))
    })
}

/// The computed value of a registered property as text. `None` if the text is
/// not a value of the syntax.
pub(crate) fn compute(syntax: &Syntax, text: &str, cx: &Cx) -> Option<String> {
    let (_, sep, all) = parse_all(syntax, text, cx)?;
    let all: Vec<String> = all.iter().map(|i| i.text(cx.parent.color)).collect();
    Some(all.join(sep))
}

/// Whether the text can be an initial value: one that is the same everywhere.
pub(crate) fn is_initial(syntax: &Syntax, text: &str) -> bool {
    if crate::vars::has_substitution(text) {
        return false;
    }
    if syntax.is_any() {
        let mut input = Parser::new(text);
        while let Ok(t) = input.next() {
            if matches!(t, Token::Semicolon | Token::Delim('!')) {
                return false;
            }
        }
        return Wide::from_keyword(text.css_trim()).is_none() && crate::vars::is_well_formed(text);
    }
    let (env, style) = Default::default();
    let cx = Cx::probe(&env, &style);
    let fits = parse_all(syntax, text, &cx).is_some();
    let relative = [&cx.size_relative, &cx.uses_rem, &cx.measures];
    fits && !relative.iter().any(|r| r.get())
}

/// The combination of two values of a registered property as text. `None` if
/// there is nothing in between.
pub(crate) fn combine(
    syntax: &Syntax,
    a: &str,
    b: &str,
    op: Op,
    current: Rgba,
    em: f32,
) -> Option<String> {
    let env = Env {
        base: None,
        quirks: false,
        ua: false,
    };
    let text = Default::default();
    let cx = Cx::probe(&env, &text).with_em(em);
    let (n, sep, x) = parse_all(syntax, a, &cx)?;
    let (m, _, y) = parse_all(syntax, b, &cx)?;
    if n != m || x.len() != y.len() {
        return None;
    }
    let by = |oklab| Blend {
        op,
        current,
        oklab,
        keywords: false,
    };
    let plain = by(false);
    let one = |(a, b): (&Item, &Item)| {
        Some(match (a, b) {
            (Item::Length(a), Item::Length(b)) => serialize::length_text(&plain.length(a, b)?),
            (Item::Number(a, unit), Item::Number(b, _)) => {
                serialize::with_unit(plain.num(*a, *b), unit)
            }
            (Item::Integer(a), Item::Integer(b)) => {
                plain.whole(i64::from(*a), i64::from(*b)).to_string()
            }
            (Item::Color(a, x), Item::Color(b, y)) => {
                let mixed =
                    by(x.is_some() || y.is_some()).rgba(a.resolve(current), b.resolve(current));
                serialize::color(mixed)
            }
            (Item::Transforms(a, _), Item::Transforms(b, _)) => {
                let (a, b) = (Value::Transform(a.clone()), Value::Transform(b.clone()));
                let Value::Transform(all) = plain.value(&a, &b)? else {
                    return None;
                };
                all.texts().join(" ")
            }
            _ => return None,
        })
    };
    let all: Option<Vec<String>> = x.iter().zip(&y).map(one).collect();
    Some(all?.join(sep))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syntaxes() {
        for (s, value) in [
            ("*", ":> hello"),
            (" * ", "([ brackets ]) { yay (??)}"),
            ("--foo | <color>", "--foo"),
            (" <length>+ | <color>#", "red, blue"),
            ("\t<color>\n|   foo", "foo"),
            ("<length>", "10vmin"),
            ("<percentage> | <length>+", "calc(100vh - 10px) 30px"),
            ("<integer>", "calc(3.1415 + 3.1415)"),
            ("<resolution>", "3dPpX"),
            ("<transform-function>#", "scale(2), rotate(90deg)"),
            ("<transform-function>+", "scale(2) rotate(90deg)"),
            ("<string>+", "'foo' 'bar'"),
            ("<image>", "linear-gradient(yellow, blue)"),
            ("banan\\61", "banana"),
            ("foo+|bar", "foo foo foo"),
        ] {
            let syntax = Syntax::parse(s).unwrap_or_else(|| panic!("{s}"));
            assert!(is_initial(&syntax, value), "{s}: {value}");
        }
        for s in [
            "",
            "|",
            "banana,nya",
            "<\\6c ength>",
            "<banana>",
            "<length",
            "< length>",
            "<LENGTH>",
            "<length> +",
            "<transform-list>+",
            "<length>++",
            "<length> | *",
            "*+",
            "foo bar",
            "foo+bar",
            "foo+#",
            "<length> <number>",
            "initial",
            "<length>|INHERIT",
            "Default",
        ] {
            assert_eq!(Syntax::parse(s), None, "{s}");
        }
        for (s, value) in [
            ("*", "initial"),
            ("*", "whee!"),
            ("*", ")"),
            ("*", "semi;colon"),
            ("*", "var(--foo)"),
            ("banana", "bAnAnA"),
            ("<length>", "10"),
            ("<length>", "calc(4px + 3em)"),
            ("<length>", "1rem"),
            ("<length>", "1cqw"),
            ("<length>", "calc(5px + 10%)"),
            ("<length>+", ""),
            ("<percentage>", "0"),
            ("<angle>", "0"),
            ("<integer>", "1.0"),
            ("<resolution>", "-5.3dpcm"),
            ("<image>", "none"),
            ("<string>", "'foo' 2px"),
            ("<custom-ident>+", "foo unset bar"),
            ("<integer>+ | <percentage>+", "1 1%"),
        ] {
            assert!(
                !is_initial(&Syntax::parse(s).unwrap(), value),
                "{s}: {value}"
            );
        }
    }

    #[test]
    fn registered_values() {
        let mix = |s, a, b| {
            combine(
                &Syntax::parse(s).unwrap(),
                a,
                b,
                Op::Mix(0.5),
                Rgba::BLACK,
                10.0,
            )
        };
        let is = |s, a, b, want: &str| assert_eq!(mix(s, a, b).as_deref(), Some(want), "{s}");
        is("<length>", "1em", "20px", "15px");
        is("<length-percentage>", "10px", "50%", "calc(25% + 5px)");
        is("<number>#", "1, 2", "3, 4", "2, 3");
        is(
            "<color>",
            "rgb(0, 0, 0)",
            "rgb(200, 100, 50)",
            "rgb(100, 50, 25)",
        );
        is("<angle>", "0deg", "1turn", "180deg");
        is("<time>", "1s", "2s", "1.5s");
        is(
            "<transform-list>",
            "rotate(0deg)",
            "rotate(90deg)",
            "rotate(45deg)",
        );
        is("<length> | <number>", "1", "2", "1.5");
        for (s, a, b) in [
            ("<length> | <number>", "1", "2px"),
            ("*", "1px", "2px"),
            ("<length>+", "1px", "2px 3px"),
            ("<length>", "", "1px"),
        ] {
            assert_eq!(mix(s, a, b), None, "{s}");
        }
    }
}
