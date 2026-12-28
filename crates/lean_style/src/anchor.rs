//! Anchor positioning (CSS Anchor Positioning 1): the values. Which box is an
//! anchor, and where it is, only layout knows.

use std::hash::{Hash, Hasher};
use std::mem::size_of;
use std::rc::Rc;

use cssparser::Parser;

use crate::calc::linear;
use crate::cascade::{Computed, With};
use crate::declarations::Block;
use crate::engine::Styler;
use crate::map::StyleMap;
use crate::more::PositionVisibility;
use crate::parse::{err, finite, to_lp, try_ident, try_word, Cx, Res};
use crate::properties::{BoxStyle, ComputedStyle, PropertyId, Value};
use crate::serialize::ident;
use crate::values::{
    Align, AnchorSide, AnchorSize, CalcNode, Direction, Field, LengthOrAuto, LengthPercentage,
    List, PositionTryOrder, Size, SizeBasis, WritingMode,
};

/// Names in one `anchor-name` or `anchor-scope`; nobody has as many.
const MAX_NAMES: usize = 64;
/// Bytes of a name. Layout compares them for each box that has one.
const MAX_NAME: usize = 1024;
/// Parts of a calculation about an anchor: each box works it out for itself.
const MAX_NODES: usize = 1024;

/// A name that begins with two dashes.
pub(crate) fn dashed_name(input: &mut Parser) -> Res<Rc<str>> {
    crate::parse::ident(input, |s| {
        (s.starts_with("--") && s.len() <= MAX_NAME).then(|| s.into())
    })
}

fn dashed_names(input: &mut Parser) -> Res<List<Rc<str>>> {
    let all = input.parse_comma_separated(dashed_name)?;
    match all.len() > MAX_NAMES {
        true => err(),
        false => Ok(all.into()),
    }
}

fn names_text(names: &[Rc<str>]) -> String {
    crate::serialize::all(names, ", ", |n| ident(n))
}

/// `anchor-name`: empty is `none`.
pub(crate) fn anchor_name(input: &mut Parser, _: &Cx) -> Res<List<Rc<str>>> {
    match try_word(input, "none") {
        true => Ok(List::EMPTY),
        false => dashed_names(input),
    }
}

pub(crate) fn anchor_name_text(names: &[Rc<str>]) -> String {
    match names.is_empty() {
        true => "none".into(),
        false => names_text(names),
    }
}

/// `anchor-scope`: which names of anchors in an element mean nothing outside
/// of it, and those outside nothing in it.
#[derive(Clone, Debug, PartialEq)]
pub enum AnchorScope {
    /// `none`.
    None,
    /// `all`.
    All,
    /// Only these.
    Names(List<Rc<str>>),
}

impl AnchorScope {
    /// Whether the name ends at the element.
    pub fn has(&self, name: &str) -> bool {
        match self {
            AnchorScope::None => false,
            AnchorScope::All => true,
            AnchorScope::Names(all) => all.iter().any(|n| **n == *name),
        }
    }

    pub(crate) fn to_css(&self) -> String {
        match self {
            AnchorScope::None => "none".into(),
            AnchorScope::All => "all".into(),
            AnchorScope::Names(all) => names_text(all),
        }
    }
}

impl Field for AnchorScope {
    fn feed<H: Hasher>(&self, h: &mut H) {
        std::mem::discriminant(self).hash(h);
        if let AnchorScope::Names(all) = self {
            all.feed(h);
        }
    }
    fn heap(&self) -> usize {
        match self {
            AnchorScope::Names(all) => all.heap(),
            _ => 0,
        }
    }
}

pub(crate) fn anchor_scope(input: &mut Parser, _: &Cx) -> Res<AnchorScope> {
    Ok(match () {
        _ if try_word(input, "none") => AnchorScope::None,
        _ if try_word(input, "all") => AnchorScope::All,
        _ => AnchorScope::Names(dashed_names(input)?),
    })
}

/// `position-anchor`: the anchor that is meant where none is named.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PositionAnchor {
    /// `normal`: `auto` with a `position-area`, else `none`.
    Normal,
    /// `none`.
    None,
    /// `auto`: the element that the box belongs to in another way, if there is
    /// one; for a pseudo-element that is the one that it is of.
    Auto,
    /// The one with this name.
    Name(Rc<str>),
}

impl PositionAnchor {
    pub(crate) fn to_css(&self) -> String {
        match self {
            PositionAnchor::Normal => "normal".into(),
            PositionAnchor::None => "none".into(),
            PositionAnchor::Auto => "auto".into(),
            PositionAnchor::Name(name) => ident(name),
        }
    }
}

impl Field for PositionAnchor {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.hash(h)
    }
    fn heap(&self) -> usize {
        match self {
            PositionAnchor::Name(name) => name.heap(),
            _ => 0,
        }
    }
}

pub(crate) fn position_anchor(input: &mut Parser, _: &Cx) -> Res<PositionAnchor> {
    Ok(match () {
        _ if try_word(input, "normal") => PositionAnchor::Normal,
        _ if try_word(input, "none") => PositionAnchor::None,
        _ if try_word(input, "auto") => PositionAnchor::Auto,
        _ => PositionAnchor::Name(dashed_name(input)?),
    })
}

// ----- position-area -----

/// Which of the three parts that the edges of an anchor cut an axis into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AreaSpan {
    /// The one before the anchor.
    Start,
    /// The one of the anchor.
    Center,
    /// The one behind it.
    End,
    /// The first two.
    ToStart,
    /// The last two.
    ToEnd,
    /// All of them.
    All,
}

impl AreaSpan {
    /// The same in an axis that runs the other way.
    pub fn flipped(self) -> AreaSpan {
        match self {
            AreaSpan::Start => AreaSpan::End,
            AreaSpan::End => AreaSpan::Start,
            AreaSpan::ToStart => AreaSpan::ToEnd,
            AreaSpan::ToEnd => AreaSpan::ToStart,
            s => s,
        }
    }
}

/// How the lines of an element run, for what is about its axes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lines {
    /// `writing-mode`.
    pub mode: WritingMode,
    /// `direction`.
    pub direction: Direction,
}

impl Lines {
    /// Whether lines go across the screen.
    pub fn is_horizontal(self) -> bool {
        self.mode == WritingMode::HorizontalTb
    }

    /// Whether the start of the horizontal axis of the screen is on the right,
    /// or that of the vertical one at the bottom.
    pub fn is_reversed(self, horizontal: bool) -> bool {
        let rtl = self.direction == Direction::Rtl;
        match self.mode {
            WritingMode::HorizontalTb => horizontal && rtl,
            WritingMode::VerticalRl | WritingMode::SidewaysRl => horizontal || rtl,
            WritingMode::VerticalLr => !horizontal && rtl,
            WritingMode::SidewaysLr => !horizontal && !rtl,
        }
    }
}

/// The axis that a word is about.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Axis {
    Any,
    X,
    Y,
    Block,
    Inline,
    /// The first of two words is about the block axis, the second about the
    /// other one, and one alone about both.
    Either,
}

/// Whose directions a word is about.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Whose {
    Screen,
    Container,
    Own,
}

type Word = (&'static str, Axis, Whose, AreaSpan);

macro_rules! area_words {
    ($($axis:ident $whose:ident: $start:literal $end:literal $to_start:literal $to_end:literal;)*) => {
        &[
            ("none", Axis::Any, Whose::Screen, AreaSpan::All),
            ("span-all", Axis::Any, Whose::Screen, AreaSpan::All),
            ("center", Axis::Any, Whose::Screen, AreaSpan::Center),
            $(
                ($start, Axis::$axis, Whose::$whose, AreaSpan::Start),
                ($end, Axis::$axis, Whose::$whose, AreaSpan::End),
                ($to_start, Axis::$axis, Whose::$whose, AreaSpan::ToStart),
                ($to_end, Axis::$axis, Whose::$whose, AreaSpan::ToEnd),
            )*
        ]
    };
}

/// The first two have places that are known, [`NONE`] and [`ALL`].
const WORDS: &[Word] = area_words! {
    X Screen: "left" "right" "span-left" "span-right";
    X Container: "x-start" "x-end" "span-x-start" "span-x-end";
    X Own: "self-x-start" "self-x-end" "span-self-x-start" "span-self-x-end";
    Y Screen: "top" "bottom" "span-top" "span-bottom";
    Y Container: "y-start" "y-end" "span-y-start" "span-y-end";
    Y Own: "self-y-start" "self-y-end" "span-self-y-start" "span-self-y-end";
    Block Container: "block-start" "block-end" "span-block-start" "span-block-end";
    Block Own: "self-block-start" "self-block-end" "span-self-block-start" "span-self-block-end";
    Inline Container: "inline-start" "inline-end" "span-inline-start" "span-inline-end";
    Inline Own: "self-inline-start" "self-inline-end" "span-self-inline-start" "span-self-inline-end";
    Either Container: "start" "end" "span-start" "span-end";
    Either Own: "self-start" "self-end" "span-self-start" "span-self-end";
};
const NONE: u8 = 0;
const ALL: u8 = 1;

fn word(i: u8) -> Word {
    WORDS[usize::from(i).min(WORDS.len() - 1)]
}

/// The word that says the same about another axis.
fn about(i: u8, axis: Axis) -> u8 {
    let (_, _, whose, span) = word(i);
    let same = |w: &Word| w.1 == axis && w.2 == whose && w.3 == span;
    WORDS.iter().position(same).map_or(i, |i| i as u8)
}

/// `position-area`: where around its anchor a box goes. Two words, by their
/// places in [`WORDS`]: first the one about the horizontal or the block axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PositionArea(u8, u8);

impl PositionArea {
    /// `none`.
    pub const NONE: PositionArea = PositionArea(NONE, NONE);

    /// Whether this is `none`.
    pub fn is_none(self) -> bool {
        self == PositionArea::NONE
    }

    /// Two words as they were written, or one. `None` if they do not go
    /// together.
    fn of(a: u8, b: Option<u8>) -> Option<PositionArea> {
        let axis = word(a).1;
        let Some(b) = b else {
            return Some(match axis {
                Axis::Y | Axis::Inline => PositionArea(ALL, a),
                Axis::X | Axis::Block => PositionArea(a, ALL),
                Axis::Any | Axis::Either => PositionArea(a, a),
            });
        };
        if a == NONE || b == NONE {
            return None;
        }
        let ((_, x, own, _), (_, y, other, _)) = (word(a), word(b));
        match (x, y) {
            (Axis::Any, Axis::X | Axis::Block) => Some(PositionArea(b, a)),
            (Axis::Any, _) | (Axis::X | Axis::Block | Axis::Either, Axis::Any) => {
                Some(PositionArea(a, b))
            }
            (Axis::Y | Axis::Inline, Axis::Any) => Some(PositionArea(b, a)),
            (Axis::X, Axis::Y) => Some(PositionArea(a, b)),
            (Axis::Y, Axis::X) => Some(PositionArea(b, a)),
            _ if own != other => None,
            (Axis::Block, Axis::Inline) | (Axis::Either, Axis::Either) => Some(PositionArea(a, b)),
            (Axis::Inline, Axis::Block) => Some(PositionArea(b, a)),
            _ => None,
        }
    }

    /// The computed value: words about the block and the inline axis become
    /// those that say it by their place, where there are two, and the other
    /// way round next to `span-all`.
    fn computed(self) -> PositionArea {
        let PositionArea(a, b) = self;
        match (word(a).1, word(b).1) {
            (Axis::Either, Axis::Any) if b == ALL => PositionArea(about(a, Axis::Block), b),
            (Axis::Any, Axis::Either) if a == ALL => PositionArea(a, about(b, Axis::Inline)),
            (Axis::Block, _) if b != ALL => {
                PositionArea(about(a, Axis::Either), about(b, Axis::Either))
            }
            (_, Axis::Inline) if a != ALL => {
                PositionArea(about(a, Axis::Either), about(b, Axis::Either))
            }
            _ => self,
        }
    }

    pub(crate) fn to_css(self) -> String {
        let PositionArea(a, b) = self;
        let definite = |i| !matches!(word(i).1, Axis::Any | Axis::Either);
        match () {
            _ if a == b => word(a).0.into(),
            _ if b == ALL && definite(a) => word(a).0.into(),
            _ if a == ALL && definite(b) => word(b).0.into(),
            _ => format!("{} {}", word(a).0, word(b).0),
        }
    }

    /// The parts of the horizontal and of the vertical axis of the screen,
    /// counted from the left and from the top, for a box in this containing
    /// block with lines of its own. `None` for `none`.
    pub fn spans(self, container: Lines, own: Lines) -> Option<[AreaSpan; 2]> {
        if self.is_none() {
            return None;
        }
        let words = [word(self.0), word(self.1)];
        // Those that are about any axis take the one that is left.
        let whose = match words.iter().any(|w| w.2 == Whose::Own) {
            true => own,
            false => container,
        };
        let physical = words.iter().any(|w| matches!(w.1, Axis::X | Axis::Y));
        // The first word is about the horizontal or the block axis.
        let first_across = physical || !whose.is_horizontal();
        let part = |w: Word, across: bool| {
            let turned = match w.2 {
                Whose::Screen => false,
                Whose::Container => container.is_reversed(across),
                Whose::Own => own.is_reversed(across),
            };
            if turned {
                w.3.flipped()
            } else {
                w.3
            }
        };
        let (a, b) = (part(words[0], first_across), part(words[1], !first_across));
        Some(if first_across { [a, b] } else { [b, a] })
    }
}

impl Field for PositionArea {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.hash(h)
    }
}

/// As it is written, but in the right order.
fn specified_area(input: &mut Parser) -> Res<PositionArea> {
    let one = |s: &str| {
        let at = WORDS.iter().position(|w| s.eq_ignore_ascii_case(w.0))?;
        Some(at as u8)
    };
    let Some(first) = try_ident(input, one) else {
        return err();
    };
    PositionArea::of(first, try_ident(input, one)).map_or_else(err, Ok)
}

pub(crate) fn position_area(input: &mut Parser, _: &Cx) -> Res<PositionArea> {
    specified_area(input).map(PositionArea::computed)
}

/// A valid value of one of the properties here that `element.style` shows in
/// another order than it was written in. `None` for others.
pub(crate) fn specified_text(property: &str, text: &str) -> Option<String> {
    let input = &mut Parser::new(text);
    match property {
        "position-area" => specified_area(input).ok().map(PositionArea::to_css),
        "position-visibility" => {
            // Nothing in it depends on an element.
            let mut all = PositionVisibility::default();
            while all.add(input) {}
            Some(all.to_css())
        }
        "position-try-order" | "position-try-fallbacks" | "position-try" => {
            let order = try_ident(input, PositionTryOrder::from_keyword);
            // It need not be said in the shorthand.
            let order = order
                .filter(|o| property == "position-try-order" || *o != PositionTryOrder::Normal);
            let order = order.map(|o| o.as_str().to_owned());
            let rest = match input.is_exhausted() {
                true => None,
                false => Some(fallbacks_text(&fallbacks(input, specified_area).ok()?)),
            };
            let all: Vec<String> = order.into_iter().chain(rest).collect();
            Some(all.join(" "))
        }
        _ => None,
    }
}

// ----- position-try -----

/// How an option of `position-try-fallbacks` turns the place around.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TryFlip {
    /// `flip-block`: the ends of the block axis.
    Block,
    /// `flip-inline`.
    Inline,
    /// `flip-start`: the two axes.
    Start,
    /// `flip-x`: left and right.
    X,
    /// `flip-y`.
    Y,
}

const FLIPS: [(&str, TryFlip); 5] = [
    ("flip-block", TryFlip::Block),
    ("flip-inline", TryFlip::Inline),
    ("flip-start", TryFlip::Start),
    ("flip-x", TryFlip::X),
    ("flip-y", TryFlip::Y),
];

/// One of `position-try-fallbacks`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TryOption {
    /// Another `position-area`.
    Area(PositionArea),
    /// The `@position-try` rule with a name, turned around, or without one
    /// the style itself. One of the two is there, and no flip is twice.
    Rule(Option<Rc<str>>, Box<[TryFlip]>),
}

impl TryOption {
    fn to_css(&self) -> String {
        match self {
            TryOption::Area(area) => area.to_css(),
            TryOption::Rule(name, flips) => {
                let word = |f: &TryFlip| FLIPS.iter().find(|w| w.1 == *f).map_or("", |w| w.0);
                let name = name.as_deref().map(ident);
                let all = name.into_iter().chain(flips.iter().map(|f| word(f).into()));
                all.collect::<Vec<String>>().join(" ")
            }
        }
    }
}

impl Field for TryOption {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.hash(h)
    }
    fn heap(&self) -> usize {
        match self {
            TryOption::Rule(name, flips) => name.heap() + flips.len(),
            TryOption::Area(_) => 0,
        }
    }
}

pub(crate) fn fallbacks_text(all: &[TryOption]) -> String {
    match all.is_empty() {
        true => "none".into(),
        false => crate::serialize::all(all, ", ", TryOption::to_css),
    }
}

fn fallbacks(
    input: &mut Parser,
    area: impl Fn(&mut Parser) -> Res<PositionArea>,
) -> Res<List<TryOption>> {
    if try_word(input, "none") {
        return Ok(List::EMPTY);
    }
    let all = input.parse_comma_separated(|i| {
        let (mut name, mut flips) = (None, Vec::<TryFlip>::new());
        loop {
            if name.is_none() {
                name = i.try_parse(dashed_name).ok();
                if name.is_some() {
                    continue;
                }
            }
            let flip = |s: &str| FLIPS.iter().find(|f| s.eq_ignore_ascii_case(f.0));
            match try_ident(i, flip) {
                Some((_, f)) if flips.contains(f) => return err(),
                Some((_, f)) => flips.push(*f),
                None => break,
            }
        }
        if name.is_some() || !flips.is_empty() {
            return Ok(TryOption::Rule(name, flips.into()));
        }
        match area(i)? {
            PositionArea::NONE => err(),
            area => Ok(TryOption::Area(area)),
        }
    })?;
    match all.len() > MAX_NAMES {
        true => err(),
        false => Ok(all.into()),
    }
}

pub(crate) fn position_try_fallbacks(input: &mut Parser, cx: &Cx) -> Res<List<TryOption>> {
    fallbacks(input, |i| position_area(i, cx))
}

pub(crate) fn position_try_order(input: &mut Parser, _: &Cx) -> Res<PositionTryOrder> {
    crate::parse::ident(input, PositionTryOrder::from_keyword)
}

/// What a `@position-try` rule makes of a style: as if its declarations were
/// among those of the element, above all others.
#[derive(Clone, Debug, PartialEq)]
pub struct TryPlace {
    /// Which of `position-try-fallbacks` names the rule.
    pub option: u8,
    /// Only insets, margins and sizes in it can be different from those of the
    /// style.
    pub layout: Rc<BoxStyle>,
    /// `justify-self`.
    pub justify_self: Align,
    /// `align-self`.
    pub align_self: Align,
    /// `position-anchor`.
    pub position_anchor: PositionAnchor,
    /// `position-area`.
    pub position_area: PositionArea,
}

impl Field for TryPlace {
    fn feed<H: Hasher>(&self, h: &mut H) {
        (self.option, self.justify_self, self.align_self).hash(h);
        self.layout.feed(h);
        (&self.position_anchor, self.position_area).hash(h);
    }
    fn heap(&self) -> usize {
        16 + size_of::<BoxStyle>() + self.layout.heap() + self.position_anchor.heap()
    }
}

/// So many of `position-try-fallbacks` are looked at.
pub const MAX_TRY_PLACES: usize = 64;

/// What may be in a `@position-try` rule.
const IN_RULES: &[PropertyId] = &[
    PropertyId::Top,
    PropertyId::Right,
    PropertyId::Bottom,
    PropertyId::Left,
    PropertyId::MarginTop,
    PropertyId::MarginRight,
    PropertyId::MarginBottom,
    PropertyId::MarginLeft,
    PropertyId::Width,
    PropertyId::Height,
    PropertyId::MinWidth,
    PropertyId::MinHeight,
    PropertyId::MaxWidth,
    PropertyId::MaxHeight,
    PropertyId::JustifySelf,
    PropertyId::AlignSelf,
    PropertyId::PositionAnchor,
    PropertyId::PositionArea,
];

impl Styler {
    /// Finds out what the rules in `position-try-fallbacks` make of a style
    /// that was just computed from the same.
    pub(crate) fn find_places(&self, key: [u32; 4], list: &[u32], c: &mut Computed) {
        if self.position_tries.is_empty() || c.style.rare.extra.is_none() {
            return;
        }
        let options = c.style.extra().position_try_fallbacks.clone();
        let mut places = Vec::new();
        for (k, option) in options.iter().enumerate().take(MAX_TRY_PLACES) {
            let TryOption::Rule(Some(name), _) = option else {
                continue;
            };
            let Some(rule) = self.position_tries.get(name) else {
                continue;
            };
            let own = self.compute(key, list, With::Block(&rule.block));
            // It depends on all that the style depends on, and maybe more.
            c.sees_viewport |= own.sees_viewport;
            c.names.add_all(&own.names);
            if own.asks.len() > c.asks.len() {
                c.asks = own.asks;
            }
            let x = own.style.extra();
            places.push(TryPlace {
                option: k as u8,
                layout: own.style.layout.clone(),
                justify_self: own.style.rare.justify_self,
                align_self: own.style.rare.align_self,
                position_anchor: x.position_anchor.clone(),
                position_area: x.position_area,
            });
        }
        if !places.is_empty() {
            c.style.set(&Value::TryPlaces(places.into()));
        }
    }
}

/// A `@position-try` rule: declarations for a place to try.
#[derive(Debug)]
pub struct PositionTry {
    /// What `position-try-fallbacks` calls it.
    pub name: Rc<str>,
    /// What is valid in it. Anything but [`IN_RULES`] is not.
    pub(crate) block: Block,
}

impl PositionTry {
    pub(crate) fn new(name: Rc<str>, block: Block) -> PositionTry {
        PositionTry {
            name,
            block: block.only(IN_RULES),
        }
    }

    /// Whether it has no declarations.
    pub fn is_empty(&self) -> bool {
        self.block.is_empty()
    }

    pub(crate) fn bytes(&self) -> usize {
        size_of::<PositionTry>() + self.name.len() + self.block.bytes()
    }
}

// ----- the functions -----

/// `anchor()` or `anchor-size()`.
#[derive(Clone, Debug, PartialEq)]
pub struct AnchorFn {
    /// The anchor, if it is not the one of `position-anchor`.
    pub name: Option<Rc<str>>,
    /// What of it is asked for.
    pub part: AnchorPart,
    /// What it is without that anchor, or where there is no answer.
    pub(crate) fallback: Option<LengthPercentage>,
}

/// What an [`AnchorFn`] asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnchorPart {
    /// `anchor()` with a word.
    Side(AnchorSide),
    /// `anchor()` with a percentage as a fraction, from the start on.
    Share(f32),
    /// `anchor-size()`. Without a word it is the size in the axis of the
    /// property.
    Size(Option<AnchorSize>),
}

impl AnchorFn {
    pub(crate) fn to_css(&self) -> String {
        let (function, part) = match self.part {
            AnchorPart::Side(side) => ("anchor", Some(side.as_str().to_owned())),
            AnchorPart::Share(v) => {
                let part = crate::serialize::length(&LengthPercentage::Percent(v));
                ("anchor", Some(part))
            }
            AnchorPart::Size(size) => ("anchor-size", size.map(|s| s.as_str().to_owned())),
        };
        let fallback = self.fallback.as_ref().map(crate::serialize::length);
        function_text(function, self.name.as_deref(), part, fallback)
    }
}

/// A function with the texts of what is in it.
pub(crate) fn function_text(
    function: &str,
    name: Option<&str>,
    part: Option<String>,
    fallback: Option<String>,
) -> String {
    let first: Vec<String> = name.map(ident).into_iter().chain(part).collect();
    let mut all = Vec::new();
    if !first.is_empty() {
        all.push(first.join(" "));
    }
    all.extend(fallback);
    format!("{function}({})", all.join(", "))
}

/// Whether there is such a function anywhere in it.
fn asks(n: &CalcNode) -> bool {
    match n {
        CalcNode::Anchor(_) => true,
        CalcNode::Linear { .. } | CalcNode::Basis => false,
        CalcNode::Sum(v) | CalcNode::Min(v) | CalcNode::Max(v) => v.iter().any(asks),
        CalcNode::Scale(_, n) => asks(n),
        CalcNode::Math(m) => m.parts().into_iter().any(asks),
        CalcNode::Within(_, l) => length_asks(l),
        CalcNode::Sized(c) => {
            let (basis, value) = c.parts();
            asks(value) || matches!(basis, SizeBasis::Size(s) if size_asks(s))
        }
    }
}

#[inline]
fn length_asks(l: &LengthPercentage) -> bool {
    matches!(l, LengthPercentage::Calc(n) if asks(n))
}

#[inline]
fn size_asks(s: &Size) -> bool {
    matches!(s, Size::Length(l) if length_asks(l))
}

#[inline]
fn side_asks(l: &LengthOrAuto) -> bool {
    matches!(l, LengthOrAuto::Length(l) if length_asks(l))
}

/// How many parts a calculation has, all that is inside included.
fn nodes(n: &CalcNode) -> usize {
    let all = |v: &[CalcNode]| v.iter().map(nodes).sum::<usize>();
    1 + match n {
        CalcNode::Linear { .. } | CalcNode::Basis => 0,
        CalcNode::Sum(v) | CalcNode::Min(v) | CalcNode::Max(v) => all(v),
        CalcNode::Scale(_, n) => nodes(n),
        CalcNode::Math(m) => m.parts().into_iter().map(nodes).sum(),
        CalcNode::Within(_, l) => length_nodes(l),
        CalcNode::Anchor(f) => f.fallback.as_ref().map_or(0, length_nodes),
        CalcNode::Sized(c) => {
            let (basis, value) = c.parts();
            nodes(value)
                + match basis {
                    SizeBasis::Size(Size::Length(l)) => length_nodes(l),
                    _ => 0,
                }
        }
    }
}

fn length_nodes(l: &LengthPercentage) -> usize {
    match l {
        LengthPercentage::Calc(n) => nodes(n),
        _ => 1,
    }
}

/// Whether a value that was just parsed may be used: one about anchors has to
/// be of a size that each box can have for itself.
pub(crate) fn is_small(l: &LengthPercentage) -> bool {
    !length_asks(l) || length_nodes(l) <= MAX_NODES
}

/// The answers to the functions in one property.
struct Answers<'a> {
    find: &'a mut dyn FnMut(&AnchorFn) -> Option<f32>,
    /// What percentages are of. Without it they stay.
    basis: Option<f32>,
    /// How many parts may still be looked at.
    left: &'a mut usize,
}

impl Answers<'_> {
    /// Puts the answers in, or what stands in for them. False if there is a
    /// function with neither: then the whole value is that of no declaration.
    fn put(&mut self, n: &mut CalcNode) -> bool {
        let new = match n {
            CalcNode::Linear { .. } | CalcNode::Basis => return true,
            CalcNode::Sum(v) | CalcNode::Min(v) | CalcNode::Max(v) => {
                return v.iter_mut().all(|n| self.put(n));
            }
            CalcNode::Scale(_, n) => return self.put(n),
            CalcNode::Math(m) => return m.parts_mut().into_iter().all(|n| self.put(n)),
            CalcNode::Within(_, l) => return self.put_length(l),
            CalcNode::Sized(c) => {
                let (basis, value) = c.parts_mut();
                return self.put(value)
                    && match basis {
                        SizeBasis::Size(Size::Length(l)) => self.put_length(l),
                        _ => true,
                    };
            }
            CalcNode::Anchor(f) => match (self.find)(f) {
                Some(v) => linear(finite(v), 0.0),
                None => {
                    let Some(l) = &mut f.fallback else {
                        return false;
                    };
                    if !self.put_length(l) {
                        return false;
                    }
                    l.node()
                }
            },
        };
        *n = new;
        true
    }

    fn put_length(&mut self, l: &mut LengthPercentage) -> bool {
        let LengthPercentage::Calc(n) = l else {
            return true;
        };
        if !asks(n) {
            return true;
        }
        let Some(left) = self.left.checked_sub(nodes(n)) else {
            *self.left = 0;
            return false;
        };
        *self.left = left;
        let mut own = (**n).clone();
        if !self.put(&mut own) {
            return false;
        }
        // Nearly always it is a plain length then, and the copy goes away.
        *l = match self.basis {
            Some(basis) if is_known(&own, true) => LengthPercentage::Px(finite(own.resolve(basis))),
            None if is_known(&own, false) => LengthPercentage::Px(finite(own.resolve(0.0))),
            _ => to_lp(own),
        };
        true
    }
}

/// Whether nothing but what percentages are of is needed to work it out, or
/// not even that.
fn is_known(n: &CalcNode, basis: bool) -> bool {
    match n {
        CalcNode::Linear { percent, .. } => basis || *percent == 0.0,
        CalcNode::Sum(v) | CalcNode::Min(v) | CalcNode::Max(v) => {
            v.iter().all(|n| is_known(n, basis))
        }
        CalcNode::Scale(_, n) => is_known(n, basis),
        CalcNode::Math(m) => m.parts().into_iter().all(|n| is_known(n, basis)),
        CalcNode::Basis | CalcNode::Within(..) | CalcNode::Sized(_) | CalcNode::Anchor(_) => false,
    }
}

/// What percentages are of, for [`ComputedStyle::with_anchors`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnchorRoom {
    /// The width of the containing block, for insets and sizes.
    pub width: f32,
    /// Its height.
    pub height: f32,
    /// For all margins.
    pub margin: f32,
}

impl ComputedStyle {
    /// Whether a size, a margin or an inset has `anchor()` or `anchor-size()`
    /// in it.
    pub fn has_anchor_functions(&self) -> bool {
        let b = &*self.layout;
        [&b.top, &b.right, &b.bottom, &b.left]
            .into_iter()
            .any(side_asks)
            || [&b.width, &b.height, &b.min_width, &b.min_height]
                .into_iter()
                .any(size_asks)
            || [&b.max_width, &b.max_height].into_iter().any(size_asks)
            || [
                &b.margin_top,
                &b.margin_right,
                &b.margin_bottom,
                &b.margin_left,
            ]
            .into_iter()
            .any(side_asks)
    }

    /// The style with a length in the place of each such function. `find`
    /// gives it in px, or `None` if there is no such anchor or it has no such
    /// side; then it is what stands in for it. Without that the property has
    /// its initial value. With a `room`, percentages next to them become
    /// lengths, too.
    ///
    /// `left` says how many parts of calculations may be looked at, and is as
    /// many less afterwards; without any left there are no answers.
    pub fn with_anchors(
        &self,
        room: Option<AnchorRoom>,
        left: &mut usize,
        find: &mut dyn FnMut(PropertyId, &AnchorFn) -> Option<f32>,
    ) -> ComputedStyle {
        let mut out = self.clone();
        if !self.has_anchor_functions() {
            return out;
        }
        let mut put = |l: &mut LengthPercentage, id, basis: fn(AnchorRoom) -> f32| {
            let mut answers = Answers {
                find: &mut |f| find(id, f),
                basis: room.map(basis),
                left: &mut *left,
            };
            answers.put_length(l)
        };
        let (across, down): (fn(AnchorRoom) -> f32, fn(AnchorRoom) -> f32) =
            (|r| r.width, |r| r.height);
        let b = Rc::make_mut(&mut out.layout);
        for (l, id, basis) in [
            (&mut b.top, PropertyId::Top, down),
            (&mut b.right, PropertyId::Right, across),
            (&mut b.bottom, PropertyId::Bottom, down),
            (&mut b.left, PropertyId::Left, across),
        ] {
            if let LengthOrAuto::Length(v) = l {
                if !put(v, id, basis) {
                    *l = LengthOrAuto::Auto;
                }
            }
        }
        for (l, id) in [
            (&mut b.margin_top, PropertyId::MarginTop),
            (&mut b.margin_right, PropertyId::MarginRight),
            (&mut b.margin_bottom, PropertyId::MarginBottom),
            (&mut b.margin_left, PropertyId::MarginLeft),
        ] {
            if let LengthOrAuto::Length(v) = l {
                if !put(v, id, |r| r.margin) {
                    *v = LengthPercentage::ZERO;
                }
            }
        }
        for (s, id, basis, initial) in [
            (&mut b.width, PropertyId::Width, across, Size::Auto),
            (&mut b.height, PropertyId::Height, down, Size::Auto),
            (&mut b.min_width, PropertyId::MinWidth, across, Size::Auto),
            (&mut b.min_height, PropertyId::MinHeight, down, Size::Auto),
            (&mut b.max_width, PropertyId::MaxWidth, across, Size::None),
            (&mut b.max_height, PropertyId::MaxHeight, down, Size::None),
        ] {
            if let Size::Length(v) = s {
                if !put(v, id, basis) {
                    *s = initial;
                } else if let LengthPercentage::Px(v) = v {
                    *v = v.max(0.0);
                }
            }
        }
        out
    }
}

impl StyleMap {
    /// Whether any box may be placed or sized by another one that is its
    /// anchor. Styles that no element has anymore are kept for a while; they
    /// do not count, which is looked into only if any style asks.
    pub fn has_anchors(&self) -> bool {
        let asks = |i: &u32| {
            let style = self.styles.get(*i as usize);
            style.is_some_and(|s| s.asks_anchors())
        };
        self.styles().iter().any(|s| s.asks_anchors())
            && (self.index.iter().any(asks)
                || self.pseudo.iter().any(|p| p.styles.iter().any(asks)))
    }
}

impl ComputedStyle {
    /// Whether anything in the style is about an anchor of the box itself, or
    /// about whether it fits where it is.
    pub fn asks_anchors(&self) -> bool {
        let (r, x) = (&*self.rare, self.extra());
        r.justify_self == Align::AnchorCenter
            || r.align_self == Align::AnchorCenter
            || !x.position_area.is_none()
            || !x.position_try_fallbacks.is_empty()
            || x.position_visibility.needs_room()
            || self.has_anchor_functions()
    }
}
