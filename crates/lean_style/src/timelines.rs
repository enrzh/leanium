//! What animations go along with instead of the clock: how far something is
//! scrolled (Scroll-driven Animations 1).
//!
//! Here are the values. Where a timeline is, only those know who lay out: they
//! say so with [`StyleMap::drive`](crate::StyleMap::drive).

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use cssparser::Parser;

use crate::motion::{list, set, AnimationName, RangeEdge};
use crate::parse::{err, ident, length_percentage, try_word, Cx, Res};
use crate::properties::Value;
use crate::values::*;

keywords! {
    /// The way that a timeline goes: `scroll-timeline-axis` and the like.
    LineAxis { Block = "block", Inline = "inline", X = "x", Y = "y", }
    /// Whose scrolling `scroll()` is about.
    LineScroller { Nearest = "nearest", Root = "root", Own = "self", }
}

/// How much less of the scroller counts at its start and its end; an entry of
/// `view-timeline-inset`.
#[derive(Clone, Debug, PartialEq)]
pub struct LineInset(pub LengthOrAuto, pub LengthOrAuto);

impl LineInset {
    pub(crate) const AUTO: LineInset = LineInset(LengthOrAuto::Auto, LengthOrAuto::Auto);
}

impl Field for LineInset {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.0.feed(h);
        self.1.feed(h);
    }
}

/// An entry of `animation-timeline`.
#[derive(Clone, Debug, PartialEq)]
pub enum Timeline {
    /// The clock.
    Auto,
    /// Nothing: such an animation has no effect.
    None,
    /// The one that an element around it, or itself, gives this name.
    Named(Rc<str>),
    /// How far something is scrolled.
    Scroll(LineScroller, LineAxis),
    /// The way of the element through what scrolls it.
    View(LineAxis, LineInset),
}

impl Field for Timeline {
    fn feed<H: Hasher>(&self, h: &mut H) {
        std::mem::discriminant(self).hash(h);
        match self {
            Timeline::Auto | Timeline::None => {}
            Timeline::Named(name) => name.hash(h),
            Timeline::Scroll(of, axis) => (of, axis).hash(h),
            Timeline::View(axis, inset) => {
                axis.hash(h);
                inset.feed(h);
            }
        }
    }
}

/// What an animation goes along with, and between which places of that.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// Not [`Timeline::Auto`].
    pub timeline: Timeline,
    /// `animation-range-start`.
    pub start: RangeEdge,
    /// `animation-range-end`.
    pub end: RangeEdge,
}

impl Line {
    /// An anonymous timeline supplied by a script, with the normal range.
    pub fn anonymous(text: &str) -> Option<Self> {
        let (env, style) = (crate::parse::Env::default(), Default::default());
        let mut input = Parser::new(text);
        let timeline = timeline(&mut input, &Cx::probe(&env, &style)).ok()?;
        input.expect_exhausted().ok()?;
        matches!(timeline, Timeline::Scroll(..) | Timeline::View(..)).then_some(Self {
            timeline,
            start: RangeEdge::Normal,
            end: RangeEdge::Normal,
        })
    }
}

fn dashed(i: &mut Parser) -> Res<Rc<str>> {
    ident(i, |s| (s.len() > 2 && s.starts_with("--")).then(|| s.into()))
}

fn axis(i: &mut Parser) -> Res<LineAxis> {
    ident(i, LineAxis::from_keyword)
}

fn inset(i: &mut Parser, cx: &Cx) -> Res<LineInset> {
    let one = |i: &mut Parser| match try_word(i, "auto") {
        true => Ok(LengthOrAuto::Auto),
        false => length_percentage(i, cx).map(LengthOrAuto::Length),
    };
    let start = one(i)?;
    let end = i.try_parse(one).unwrap_or_else(|_: cssparser::ParseError<()>| start.clone());
    Ok(LineInset(start, end))
}

fn timeline(i: &mut Parser, cx: &Cx) -> Res<Timeline> {
    if try_word(i, "auto") {
        return Ok(Timeline::Auto);
    }
    if try_word(i, "none") {
        return Ok(Timeline::None);
    }
    if let Ok(name) = i.try_parse(dashed) {
        return Ok(Timeline::Named(name));
    }
    let name = i.expect_function()?.to_ascii_lowercase();
    i.parse_nested_block(|i| {
        let (mut along, mut of, mut less) = (None, None, None);
        match &*name {
            "scroll" => {
                while set(&mut along, i, axis)
                    || set(&mut of, i, |i| ident(i, LineScroller::from_keyword))
                {}
                let of = of.unwrap_or(LineScroller::Nearest);
                Ok(Timeline::Scroll(of, along.unwrap_or(LineAxis::Block)))
            }
            "view" => {
                while set(&mut along, i, axis) || set(&mut less, i, |i| inset(i, cx)) {}
                let less = less.unwrap_or(LineInset::AUTO);
                Ok(Timeline::View(along.unwrap_or(LineAxis::Block), less))
            }
            _ => err(),
        }
    })
}

/// `animation-timeline`.
pub(crate) fn timelines(i: &mut Parser, cx: &Cx) -> Res<List<Timeline>> {
    list(i, |i| timeline(i, cx))
}

fn name(i: &mut Parser) -> Res<AnimationName> {
    match try_word(i, "none") {
        true => Ok(AnimationName(None)),
        false => dashed(i).map(|n| AnimationName(Some(n))),
    }
}

/// `scroll-timeline-name` and `view-timeline-name`.
pub(crate) fn names(i: &mut Parser, _: &Cx) -> Res<List<AnimationName>> {
    list(i, name)
}

/// `scroll-timeline-axis` and `view-timeline-axis`.
pub(crate) fn axes(i: &mut Parser, _: &Cx) -> Res<List<LineAxis>> {
    list(i, axis)
}

/// `view-timeline-inset`.
pub(crate) fn insets(i: &mut Parser, cx: &Cx) -> Res<List<LineInset>> {
    list(i, |i| inset(i, cx))
}

/// `timeline-scope`. `all` is kept as a name: others begin with dashes.
pub(crate) fn scope(i: &mut Parser, _: &Cx) -> Res<List<AnimationName>> {
    if try_word(i, "none") {
        return Ok(List::EMPTY);
    }
    if try_word(i, "all") {
        return Ok(vec![AnimationName(Some("all".into()))].into());
    }
    list(i, |i| dashed(i).map(|n| AnimationName(Some(n))))
}

/// The shorthands `scroll-timeline`, and with `view`, `view-timeline`.
pub(crate) fn declared(i: &mut Parser, cx: &Cx, view: bool, out: &mut Vec<Value>) -> Res<()> {
    let all = list(i, |i| {
        let name = name(i)?;
        let (mut along, mut less) = (None, None);
        while set(&mut along, i, axis) || view && set(&mut less, i, |i| inset(i, cx)) {}
        let less = less.unwrap_or(LineInset::AUTO);
        Ok((name, along.unwrap_or(LineAxis::Block), less))
    })?;
    let names: List<_> = all.iter().map(|e| e.0.clone()).collect::<Vec<_>>().into();
    let axes: List<_> = all.iter().map(|e| e.1).collect::<Vec<_>>().into();
    if !view {
        out.extend([Value::ScrollTimelineName(names), Value::ScrollTimelineAxis(axes)]);
        return Ok(());
    }
    let insets: List<_> = all.iter().map(|e| e.2.clone()).collect::<Vec<_>>().into();
    out.extend([
        Value::ViewTimelineName(names),
        Value::ViewTimelineAxis(axes),
        Value::ViewTimelineInset(insets),
    ]);
    Ok(())
}

fn inset_text(v: &LineInset) -> String {
    let one = |v: &LengthOrAuto| match v {
        LengthOrAuto::Auto => "auto".into(),
        LengthOrAuto::Length(l) => crate::serialize::length(l),
    };
    match v.0 == v.1 {
        true => one(&v.0),
        false => format!("{} {}", one(&v.0), one(&v.1)),
    }
}

pub(crate) fn insets_text(list: &[LineInset]) -> String {
    match list {
        [] => "auto".into(),
        v => crate::serialize::all(v, ", ", inset_text),
    }
}

pub(crate) fn names_text(list: &[AnimationName]) -> String {
    match list {
        [] => "none".into(),
        v => crate::serialize::all(v, ", ", |n| match n.0.as_deref() {
            None => "none".into(),
            Some(n) => crate::serialize::ident(n),
        }),
    }
}

pub(crate) fn timelines_text(list: &[Timeline]) -> String {
    let axis = |a: &LineAxis| match a {
        LineAxis::Block => None,
        a => Some(a.as_str().to_owned()),
    };
    let join = |parts: Vec<String>| parts.join(" ");
    match list {
        [] => "auto".into(),
        v => crate::serialize::all(v, ", ", |t| match t {
            Timeline::Auto => "auto".into(),
            Timeline::None => "none".into(),
            Timeline::Named(n) => crate::serialize::ident(n),
            Timeline::Scroll(of, a) => {
                let of = match of {
                    LineScroller::Nearest => None,
                    of => Some(of.as_str().to_owned()),
                };
                format!("scroll({})", join(of.into_iter().chain(axis(a)).collect()))
            }
            Timeline::View(a, less) => {
                let less = (*less != LineInset::AUTO).then(|| inset_text(less));
                format!("view({})", join(axis(a).into_iter().chain(less).collect()))
            }
        }),
    }
}

#[test]
fn anonymous_script_timelines() {
    assert!(matches!(
        Line::anonymous("scroll(self inline)").unwrap().timeline,
        Timeline::Scroll(LineScroller::Own, LineAxis::Inline)
    ));
    assert!(matches!(
        Line::anonymous("view(y 5% 10px)").unwrap().timeline,
        Timeline::View(LineAxis::Y, _)
    ));
    assert!(Line::anonymous("view(y) garbage").is_none());
    assert!(Line::anonymous("--named").is_none());
}
