//! Geometry descriptors of an anonymous CSS page.
use crate::parse::{self as p, Res};
use crate::LengthPercentage;
use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, Parser, ParserState, QualifiedRuleParser,
    RuleBodyItemParser,
};

#[derive(Clone, Default)]
pub(crate) struct Rule {
    size: Option<Size>,
    margins: [Option<LengthPercentage>; 4],
}

#[derive(Clone)]
enum Size {
    Exact(f32, f32),
    Default(Option<bool>),
}

fn orient((w, h): (f32, f32), landscape: Option<bool>) -> (f32, f32) {
    if landscape.is_some_and(|wide| wide != (w > h)) {
        (h, w)
    } else {
        (w, h)
    }
}

impl Rule {
    pub fn merge(&mut self, rule: &Rule, allow_size: bool) {
        if allow_size && rule.size.is_some() {
            self.size = rule.size.clone();
        }
        for (m, value) in self.margins.iter_mut().zip(&rule.margins) {
            if value.is_some() {
                *m = value.clone();
            }
        }
    }

    pub fn apply(&self, paper: &mut (f32, f32), margins: &mut [f32; 4]) {
        match self.size {
            Some(Size::Exact(w, h)) => *paper = (w, h),
            Some(Size::Default(wide)) => *paper = orient(*paper, wide),
            None => {}
        }
        let (w, h) = *paper;
        for ((m, value), basis) in margins.iter_mut().zip(&self.margins).zip([h, w, h, w]) {
            if let Some(length) = value {
                *m = length.resolve(basis).max(0.);
            }
        }
    }
}

fn size(input: &mut Parser, cx: &p::Cx) -> Res<Size> {
    if let Ok(w) = input.try_parse(|i| p::positive_length(i, cx)) {
        let h = input.try_parse(|i| p::positive_length(i, cx)).unwrap_or(w);
        return if w > 0.0 && h > 0.0 {
            Ok(Size::Exact(w, h))
        } else {
            p::err()
        };
    }
    if p::try_word(input, "auto") {
        return Ok(Size::Default(None));
    }
    let (mut paper, mut wide) = (None, None);
    for _ in 0..2 {
        let Ok(name) = input.try_parse(|i| i.expect_ident_cloned()) else {
            break;
        };
        let name = name.to_ascii_lowercase();
        if matches!(name.as_str(), "portrait" | "landscape") && wide.is_none() {
            wide = Some(name == "landscape");
        } else if paper.is_none() {
            let mm = 96.0 / 25.4;
            paper = Some(match name.as_str() {
                "a3" => (297.0 * mm, 420.0 * mm),
                "a4" => (210.0 * mm, 297.0 * mm),
                "a5" => (148.0 * mm, 210.0 * mm),
                "letter" => (816.0, 1056.0),
                "legal" => (816.0, 1344.0),
                _ => return p::err(),
            });
        } else {
            return p::err();
        }
    }
    if let Some(pair) = paper {
        let (w, h) = orient(pair, wide);
        Ok(Size::Exact(w, h))
    } else if wide.is_some() {
        Ok(Size::Default(wide))
    } else {
        p::err()
    }
}

impl<'i> DeclarationParser<'i> for Rule {
    type Declaration = ();
    type Error = ();
    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _: &ParserState,
    ) -> Res<()> {
        let env = Default::default();
        let text = Default::default();
        let cx = p::Cx::probe(&env, &text);
        let name = name.to_ascii_lowercase();
        if name == "size" {
            let value = size(input, &cx)?;
            input.expect_exhausted()?;
            self.size = Some(value);
        } else if name == "margin" {
            let mut next = || input.try_parse(|i| p::positive(i, &cx)).ok();
            let Some(t) = next() else { return p::err() };
            let r = next().unwrap_or_else(|| t.clone());
            let b = next().unwrap_or_else(|| t.clone());
            let l = next().unwrap_or_else(|| r.clone());
            input.expect_exhausted()?;
            self.margins = [t, r, b, l].map(Some);
        } else {
            let sides = ["margin-top", "margin-right", "margin-bottom", "margin-left"];
            let Some(side) = sides.iter().position(|&s| s == name) else {
                return p::err();
            };
            let value = p::positive(input, &cx)?;
            input.expect_exhausted()?;
            self.margins[side] = Some(value);
        }
        Ok(())
    }
}
impl AtRuleParser<'_> for Rule {
    type Prelude = ();
    type AtRule = ();
    type Error = ();
}
impl QualifiedRuleParser<'_> for Rule {
    type Prelude = ();
    type QualifiedRule = ();
    type Error = ();
}
impl RuleBodyItemParser<'_, (), ()> for Rule {
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        false
    }
}

#[test]
fn print_geometry_uses_matching_rules() {
    let doc=lean_dom::parse_html(b"<style>@page{size:5in 7in;margin:1in 25% 0}@media print{@page{size:letter landscape;margin-left:12pt}}@media screen{@page{margin:0}}</style>",None);
    let mut cx = crate::StyleContext::new(800., 600.);
    cx.media = crate::MediaType::Print;
    let (mut size, mut margins) = ((1., 1.), [1.; 4]);
    crate::collect_sheets(&doc, &cx).page_geometry(&cx, &mut size, &mut margins);
    assert_eq!(size, (1056., 816.));
    assert_eq!(margins, [96., 264., 0., 16.]);
}

#[test]
fn print_size_ignores_nested_size_queries_but_keeps_margins() {
    let doc=lean_dom::parse_html(b"<style>@page{size:5in 7in}@media (orientation:landscape){@media print{@page{size:letter;margin:2px}}}</style><style media='(min-width:1px)'>@page{size:A4}</style>",None);
    let mut cx = crate::StyleContext::new(800., 600.);
    cx.media = crate::MediaType::Print;
    let (mut size, mut margins) = ((1., 1.), [1.; 4]);
    crate::collect_sheets(&doc, &cx).page_geometry(&cx, &mut size, &mut margins);
    assert_eq!(size, (480., 672.));
    assert_eq!(margins, [2.; 4]);
}
