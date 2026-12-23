//! Values of registered custom properties, between two others.

use std::rc::Rc;

use cssparser::{Parser, Token};

use crate::interpolate::{Blend, Op};
use crate::motion::{time, Time};
use crate::parse::{self, err, Cx, Env, Res};
use crate::properties::Value;
use crate::serialize;
use crate::values::*;

/// Values in a list; longer ones just flip.
const MAX_VALUES: usize = 1024;

/// A value of a type from a `syntax`.
#[derive(Clone, Debug)]
enum Item {
    /// Lengths and percentages.
    Length(LengthPercentage),
    /// A number, with its unit.
    Number(f32, &'static str),
    Integer(i32),
    /// With whether it changes through Oklab.
    Color(Color, bool),
    Transforms(List<TransformOp>),
}

/// The types a component can have. Those that cannot be interpolated count as
/// unknown.
fn parse_item(kind: &str, input: &mut Parser, cx: &Cx) -> Res<Item> {
    Ok(match kind {
        "<length>" | "<percentage>" | "<length-percentage>" => {
            let l = parse::length_percentage(input, cx)?;
            let fits = match kind {
                "<length>" => matches!(l, LengthPercentage::Px(_)),
                "<percentage>" => matches!(l, LengthPercentage::Percent(_)),
                _ => true,
            };
            match fits || l == LengthPercentage::ZERO {
                true => Item::Length(l),
                false => return err(),
            }
        }
        "<number>" => Item::Number(parse::number(input, cx)?, ""),
        "<integer>" => Item::Integer(parse::integer(input, cx)?),
        "<angle>" => Item::Number(parse::angle(input, cx)?, "deg"),
        "<time>" => {
            let Time(ms) = time(input)?;
            Item::Number((ms / 1000.0) as f32, "s")
        }
        "<resolution>" => match input.next()?.clone() {
            Token::Dimension { value, unit, .. } => match () {
                _ if unit.eq_ignore_ascii_case("dppx") || unit.eq_ignore_ascii_case("x") => {
                    Item::Number(value, "dppx")
                }
                _ if unit.eq_ignore_ascii_case("dpi") => Item::Number(value / 96.0, "dppx"),
                _ if unit.eq_ignore_ascii_case("dpcm") => Item::Number(value * 2.54 / 96.0, "dppx"),
                _ => return err(),
            },
            _ => return err(),
        },
        "<color>" => {
            cx.modern.set(false);
            let color = parse::color(input, cx)?;
            Item::Color(color, cx.modern.replace(false))
        }
        "<transform-function>" | "<transform-list>" => {
            let all = parse::transform(input, cx)?;
            if all.is_empty() || kind == "<transform-function>" && all.len() > 1 {
                return err();
            }
            Item::Transforms(all)
        }
        _ => return err(),
    })
}

/// The values in a text, for one of the types in `syntax`: the number of the
/// type, and the separator.
fn parse_all(syntax: &str, text: &str, cx: &Cx) -> Option<(usize, &'static str, Vec<Item>)> {
    syntax
        .split('|')
        .enumerate()
        .take(64)
        .find_map(|(n, part)| {
            let part = part.trim();
            let (kind, sep) = match part.strip_suffix('#') {
                Some(kind) => (kind, ", "),
                None => (part.strip_suffix('+').unwrap_or(part), " "),
            };
            let many = kind != part;
            let kind = match kind {
                "<transform-function>" if many => "<transform-list>",
                kind => kind,
            };
            let mut input = Parser::new(text);
            let mut out = vec![parse_item(kind, &mut input, cx).ok()?];
            while !input.is_exhausted() {
                if !many || out.len() >= MAX_VALUES {
                    return None;
                }
                if sep == ", " {
                    input.expect_comma().ok()?;
                }
                out.push(parse_item(kind, &mut input, cx).ok()?);
            }
            Some((n, sep, out))
        })
}

/// The combination of two values of a registered property as text. `None` if
/// there is nothing in between.
pub(crate) fn combine(
    syntax: &str,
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
    let by = |oklab| Blend { op, current, oklab };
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
                let mixed = by(*x || *y).rgba(a.resolve(current), b.resolve(current));
                serialize::color(mixed)
            }
            (Item::Transforms(a), Item::Transforms(b)) => {
                let (a, b) = (Value::Transform(a.clone()), Value::Transform(b.clone()));
                let Value::Transform(all) = plain.value(&a, &b)? else {
                    return None;
                };
                let all: Rc<[String]> = all.iter().map(serialize::transform).collect();
                all.join(" ")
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
    fn registered_values() {
        let mix = |s, a, b| combine(s, a, b, Op::Mix(0.5), Rgba::BLACK, 10.0);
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
