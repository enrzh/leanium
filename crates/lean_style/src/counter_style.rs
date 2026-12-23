//! `@counter-style` (CSS Counter Styles 3).

use std::rc::Rc;

use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, Parser, ParserState, QualifiedRuleParser,
    RuleBodyItemParser, RuleBodyParser, Token,
};

use crate::parse::{self as p, err, Res};

/// Longer numbers are shown in the fallback style.
const MAX_SYMBOLS: usize = 200;

/// How the symbols of a [`CounterStyle`] make numbers.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum CounterSystem {
    /// One after the other, over and over.
    Cyclic,
    /// Digits; the first one is zero.
    Numeric,
    /// Letters: after the last one there are two.
    Alphabetic,
    /// One after the other, then each of them twice, and so on.
    #[default]
    Symbolic,
    /// Values that add up.
    Additive,
    /// One for each number from this one on, and no more.
    Fixed(i32),
    /// As in the style of this name.
    Extends(Rc<str>),
}

/// An `@counter-style` rule.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CounterStyle {
    /// Its name.
    pub name: Rc<str>,
    /// `system`.
    pub system: CounterSystem,
    /// `symbols`.
    pub symbols: Vec<Rc<str>>,
    /// `additive-symbols`, the largest first.
    pub additive: Vec<(i32, Rc<str>)>,
    /// `negative`: what goes before and after; a minus sign if absent.
    pub negative: Option<(Rc<str>, Rc<str>)>,
    /// `prefix`: what markers begin with.
    pub prefix: Option<Rc<str>>,
    /// `suffix`: what markers end with; `". "` if absent.
    pub suffix: Option<Rc<str>>,
    /// `range`, both ends included. `None` is `auto`.
    pub range: Option<Vec<(i32, i32)>>,
    /// `pad`: the least number of characters, and what fills them up.
    pub pad: Option<(u32, Rc<str>)>,
    /// `fallback`: the style of numbers that this one does not have;
    /// `decimal` if absent.
    pub fallback: Option<Rc<str>>,
}

impl CounterStyle {
    /// Whether numbers below zero get what `negative` says.
    fn has_sign(&self) -> bool {
        !matches!(
            self.system,
            CounterSystem::Cyclic | CounterSystem::Fixed(_) | CounterSystem::Extends(_)
        )
    }

    fn holds(&self, value: i32) -> bool {
        match (&self.range, &self.system) {
            (Some(all), _) => all.iter().any(|r| (r.0..=r.1).contains(&value)),
            (_, CounterSystem::Alphabetic | CounterSystem::Symbolic) => value > 0,
            (_, CounterSystem::Additive) => value >= 0,
            _ => true,
        }
    }

    /// A number in this style without `prefix` and `suffix`, or `None` if it
    /// does not have it. For `extends`, ask with `extended`, which gives
    /// the number, never below zero, in the style of that name.
    pub fn text(
        &self,
        value: i32,
        extended: impl FnOnce(&str, i32) -> Option<String>,
    ) -> Option<String> {
        if !self.holds(value) {
            return None;
        }
        let extends = matches!(self.system, CounterSystem::Extends(_));
        let sign = value < 0 && (self.has_sign() || extends);
        let n = value.unsigned_abs() as usize;
        let len = self.symbols.len();
        let symbol = |i: usize| self.symbols.get(i).map(|s| s.to_string());
        let mut out = match &self.system {
            _ if len == 0 && !extends && self.system != CounterSystem::Additive => return None,
            CounterSystem::Cyclic => {
                let i = (i64::from(value) - 1).rem_euclid(len as i64);
                symbol(i as usize)?
            }
            CounterSystem::Fixed(first) => {
                let i = i64::from(value) - i64::from(*first);
                symbol(usize::try_from(i).ok()?)?
            }
            CounterSystem::Symbolic => {
                let i = n.checked_sub(1)?;
                let times = i / len + 1;
                if times > MAX_SYMBOLS {
                    return None;
                }
                symbol(i % len)?.repeat(times)
            }
            CounterSystem::Numeric | CounterSystem::Alphabetic => {
                let letters = self.system == CounterSystem::Alphabetic;
                if len < 2 || letters && n == 0 {
                    return None;
                }
                let (mut n, mut all) = (n, Vec::new());
                while n > 0 || all.is_empty() {
                    n -= usize::from(letters);
                    all.push(&*self.symbols[n % len]);
                    n /= len;
                }
                all.iter().rev().copied().collect()
            }
            CounterSystem::Additive => {
                let (mut n, mut out, mut count) = (n, String::new(), 0);
                if n == 0 {
                    return self
                        .additive
                        .iter()
                        .find(|a| a.0 == 0)
                        .map(|a| a.1.to_string());
                }
                for (weight, s) in self.additive.iter().filter(|a| a.0 > 0) {
                    let times = n / *weight as usize;
                    count += times;
                    if count > MAX_SYMBOLS {
                        return None;
                    }
                    out.push_str(&s.repeat(times));
                    n %= *weight as usize;
                }
                if n > 0 {
                    return None;
                }
                out
            }
            CounterSystem::Extends(name) => extended(name, value.saturating_abs())?,
        };
        let (before, after) = match &self.negative {
            Some((a, b)) => (&**a, &**b),
            None => ("-", ""),
        };
        let edges = match sign {
            true => before.chars().count() + after.chars().count(),
            false => 0,
        };
        if let Some((least, fill)) = &self.pad {
            let missing = (*least as usize).saturating_sub(out.chars().count() + edges);
            if missing > MAX_SYMBOLS {
                return None;
            }
            out.insert_str(0, &fill.repeat(missing));
        }
        Some(match sign {
            true => format!("{before}{out}{after}"),
            false => out,
        })
    }

    /// Parses the inside of a rule. `None` if a rule like this is ignored.
    pub(crate) fn parse(name: Rc<str>, input: &mut Parser) -> Option<CounterStyle> {
        let mut out = CounterStyle {
            name,
            ..Default::default()
        };
        for _ in RuleBodyParser::new(input, &mut Descriptors(&mut out)) {}
        let n = out.symbols.len();
        let valid = match out.system {
            CounterSystem::Cyclic | CounterSystem::Symbolic | CounterSystem::Fixed(_) => n > 0,
            CounterSystem::Numeric | CounterSystem::Alphabetic => n > 1,
            CounterSystem::Additive => !out.additive.is_empty(),
            CounterSystem::Extends(_) => n == 0 && out.additive.is_empty(),
        };
        valid.then_some(out)
    }

    /// The name after the at-word. Some names cannot be given.
    pub(crate) fn parse_name(input: &mut Parser) -> Res<Rc<str>> {
        let name = p::custom_ident(input)?;
        let fixed = [
            "none",
            "decimal",
            "disc",
            "square",
            "circle",
            "disclosure-open",
            "disclosure-closed",
        ];
        match fixed.iter().any(|f| name.eq_ignore_ascii_case(f)) {
            true => err(),
            false => Ok(name),
        }
    }
}

struct Descriptors<'a>(&'a mut CounterStyle);

fn symbol(input: &mut Parser) -> Res<Rc<str>> {
    match input.next()? {
        Token::QuotedString(s) | Token::Ident(s) => Ok((&**s).into()),
        // No pictures.
        _ => err(),
    }
}

fn bound(input: &mut Parser, infinite: i32) -> Res<i32> {
    match p::try_word(input, "infinite") {
        true => Ok(infinite),
        false => Ok(input.expect_integer()?),
    }
}

impl<'i> DeclarationParser<'i> for Descriptors<'_> {
    type Declaration = ();
    type Error = ();

    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _: &ParserState,
    ) -> Res<()> {
        let is = |s: &str| name.eq_ignore_ascii_case(s);
        let own = &mut *self.0;
        if is("system") {
            let word = input.expect_ident_cloned()?;
            let is = |s: &str| word.eq_ignore_ascii_case(s);
            let system = match () {
                _ if is("cyclic") => CounterSystem::Cyclic,
                _ if is("numeric") => CounterSystem::Numeric,
                _ if is("alphabetic") => CounterSystem::Alphabetic,
                _ if is("symbolic") => CounterSystem::Symbolic,
                _ if is("additive") => CounterSystem::Additive,
                _ if is("fixed") => {
                    CounterSystem::Fixed(input.try_parse(|i| i.expect_integer()).unwrap_or(1))
                }
                _ if is("extends") => CounterSystem::Extends(p::custom_ident(input)?),
                _ => return err(),
            };
            input.expect_exhausted()?;
            own.system = system;
        } else if is("symbols") {
            let mut all = vec![symbol(input)?];
            while !input.is_exhausted() {
                all.push(symbol(input)?);
            }
            own.symbols = all;
        } else if is("additive-symbols") {
            let all = input.parse_comma_separated(|i| -> Res<(i32, Rc<str>)> {
                if let Ok(n) = i.try_parse(|i| i.expect_integer()) {
                    return Ok((n, symbol(i)?));
                }
                let s = symbol(i)?;
                Ok((i.expect_integer()?, s))
            })?;
            let falls = all.windows(2).all(|w| w[0].0 > w[1].0);
            if !falls || all.iter().any(|a| a.0 < 0) {
                return err();
            }
            own.additive = all;
        } else if is("negative") {
            let before = symbol(input)?;
            let after = input.try_parse(symbol).unwrap_or_else(|_| "".into());
            input.expect_exhausted()?;
            own.negative = Some((before, after));
        } else if is("prefix") {
            own.prefix = Some(symbol(input)?);
        } else if is("suffix") {
            own.suffix = Some(symbol(input)?);
        } else if is("range") {
            if p::try_word(input, "auto") {
                own.range = None;
                return Ok(());
            }
            let all = input.parse_comma_separated(|i| -> Res<(i32, i32)> {
                let (a, b) = (bound(i, i32::MIN)?, bound(i, i32::MAX)?);
                if a > b {
                    return err();
                }
                Ok((a, b))
            })?;
            own.range = Some(all);
        } else if is("pad") {
            let n = input.try_parse(|i| i.expect_integer());
            let s = symbol(input)?;
            let n = match n {
                Ok(n) => n,
                Err(_) => input.expect_integer()?,
            };
            own.pad = Some((u32::try_from(n).or(err())?, s));
        } else if is("fallback") {
            own.fallback = Some(p::custom_ident(input)?);
        } else if !is("speak-as") {
            return err();
        } else {
            while input.next().is_ok() {}
        }
        Ok(())
    }
}

impl<'i> AtRuleParser<'i> for Descriptors<'_> {
    type Prelude = ();
    type AtRule = ();
    type Error = ();
}
impl<'i> QualifiedRuleParser<'i> for Descriptors<'_> {
    type Prelude = ();
    type QualifiedRule = ();
    type Error = ();
}
impl RuleBodyItemParser<'_, (), ()> for Descriptors<'_> {
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    fn text(css: &str, value: i32) -> Option<String> {
        let sheet =
            crate::Stylesheet::parse(&format!("@counter-style x {{{css}}}"), &Default::default());
        let style = &sheet.counter_styles.first()?.1;
        style.text(value, |name, n| Some(format!("{name}{n}")))
    }

    #[test]
    fn systems() {
        for (css, value, want) in [
            ("system:cyclic;symbols:a b", 4, Some("b")),
            ("system:cyclic;symbols:a b", -1, Some("a")),
            ("system:numeric;symbols:'0' '1'", 6, Some("110")),
            ("system:numeric;symbols:'0' '1'", 0, Some("0")),
            (
                "system:numeric;symbols:'0' '1';pad:5 '0'",
                -2,
                Some("-0010"),
            ),
            ("system:alphabetic;symbols:a b", 5, Some("ba")),
            ("system:alphabetic;symbols:a b", 0, None),
            ("symbols:'*' '+'", 4, Some("++")),
            ("symbols:'*'", i32::MAX, None),
            ("system:fixed 3;symbols:a b", 4, Some("b")),
            ("system:fixed;symbols:a b", 3, None),
            ("system:additive;additive-symbols:5 V, I 1", 7, Some("VII")),
            ("system:additive;additive-symbols:V 5, 2 II", 6, None),
            ("system:additive;additive-symbols:0 z", 0, Some("z")),
            ("system:additive;additive-symbols:1 a, 5 b", 1, None),
            ("symbols:a;negative:'(' ')';range:-9 9", -2, Some("(aa)")),
            ("symbols:a;range:2 infinite, 0 0", 1, None),
            ("system:extends decimal;pad:3 '_'", -7, Some("-decimal7")),
            ("system:numeric;symbols:a", 1, None),
            ("symbols:", 1, None),
            ("system:cyclic;symbols:a", i32::MIN, Some("a")),
        ] {
            assert_eq!(text(css, value).as_deref(), want, "{css} {value}");
        }
    }
}
