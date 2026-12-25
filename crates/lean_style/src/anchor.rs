//! Anchor positioning (CSS Anchor Positioning 1): the values. Which box is an
//! anchor, and where it is, only layout knows.

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use cssparser::Parser;

use crate::parse::{err, try_ident, try_word, Cx, Res};
use crate::serialize::ident;
use crate::values::{Direction, Field, List, WritingMode};

/// Names in one `anchor-name` or `anchor-scope`; nobody has as many.
const MAX_NAMES: usize = 64;

/// A name that begins with two dashes.
pub(crate) fn dashed_name(input: &mut Parser) -> Res<Rc<str>> {
    crate::parse::ident(input, |s| s.starts_with("--").then(|| s.into()))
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
    fn flipped(self) -> AreaSpan {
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

/// A valid `position-area` as `element.style` shows it.
pub(crate) fn area_text(text: &str) -> Option<String> {
    let area = specified_area(&mut Parser::new(text)).ok()?;
    Some(area.to_css())
}
