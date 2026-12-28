//! Parsers for value types. Every parser produces computed values directly,
//! using the lengths in [`Cx`]. A value that read something element-specific
//! (font size, viewport, inherited weight, ...) marks the context as
//! `dependent`; such declarations are kept as text and parsed again for each
//! distinct style (see `declarations::Late`).

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use cssparser::{ParseError, Parser, Token};
use url::Url;

use crate::calc::{self, linear, Kind};
pub(crate) use crate::color::{color, from_oklab, to_oklab};
use crate::color::{with_exact, Channels, Exact, Road};
use crate::properties::TextStyle;
use crate::space::{SpaceOp, Transforms};
use crate::values::*;

pub(crate) type Res<T> = Result<T, ParseError<()>>;

pub(crate) fn err<T>() -> Res<T> {
    Err(ParseError::custom(()))
}

/// Facts about where a declaration was written.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Env {
    pub base: Option<Rc<Url>>,
    pub quirks: bool,
    /// The user-agent sheet may use `-lean-*` keywords.
    pub ua: bool,
}

/// Everything a value may depend on.
pub(crate) struct Cx<'a> {
    pub env: &'a Env,
    pub em: f32,
    /// Advance of the digit zero and height of an x in em, for `ch` and `ex`.
    pub zero: (f32, f32),
    pub rem: f32,
    /// The height of a line in px: of the parent, or of the element once known,
    /// and of the root element, unless this is it.
    pub line: (f32, Option<f32>),
    pub viewport: (f32, f32),
    /// What `cqw` and `cqh` are a hundredth of.
    pub container: (f32, f32),
    /// The `medium` font size.
    pub medium: f32,
    pub parent: &'a TextStyle,
    pub dark: bool,
    pub current: Rgba,
    pub pixel_ratio: f32,
    /// See `Styler::body_color`.
    pub body_color: Option<Rgba>,
    pub dependent: Cell<bool>,
    /// A length refers to `container`.
    pub measures: Cell<bool>,
    /// A length refers to `viewport`.
    pub sees_viewport: Cell<bool>,
    /// The font size derives from a keyword / from the parent's size.
    /// Lines run from top to bottom, or the other way: `vi` is about the height.
    pub vertical: bool,
    pub size_keyword: Cell<bool>,
    pub size_relative: Cell<bool>,
    /// A length refers to `line`.
    pub uses_line: Cell<bool>,
    /// A colour calculation read the current colour.
    pub uses_current: Cell<bool>,
    /// In the calculation of a `calc-size()`, where `size` is a length.
    pub sized: Cell<bool>,
    /// The place of the element among its siblings, from 1, and how many
    /// there are, if this is about an element.
    pub siblings: Option<(u32, u32)>,
    /// `sibling-index()` or `sibling-count()` was used.
    pub sees_siblings: Cell<bool>,
    /// A length refers to the font size of the root.
    pub uses_rem: Cell<bool>,
    /// What the names in a relative colour stand for.
    pub channels: Cell<Option<Channels>>,
    /// A colour was written in another way than those of old, so that it
    /// changes through Oklab.
    pub modern: Cell<bool>,
    /// Those colours, a few of them.
    pub exact: Cell<Vec<Exact>>,
    /// Quirk: unitless numbers are px for the property being parsed.
    pub unitless: Cell<bool>,
    /// In calculations, percentages are of angles.
    pub angles: Cell<bool>,
    /// The functions about anchors that the property takes.
    pub anchors: Cell<Anchors>,
}

/// See [`Cx::anchors`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Anchors {
    None,
    /// `anchor-size()`.
    Size,
    /// That and `anchor()`.
    All,
}

/// The line height of a text in px.
pub(crate) fn line_of(height: LineHeight, em: f32) -> f32 {
    finite(height.px(em))
}

/// Lengths beyond this are clamped; keeps layout arithmetic finite.
const MAX_LENGTH: f32 = 1e7;

pub(crate) fn finite(v: f32) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(-MAX_LENGTH, MAX_LENGTH)
    }
}

impl<'a> Cx<'a> {
    /// The number a channel name stands for.
    pub fn channel(&self, name: &str) -> Option<f32> {
        self.channels.get()?.get(name).map(finite)
    }

    /// A context for validating declarations before any element is known.
    pub fn probe(env: &'a Env, parent: &'a TextStyle) -> Self {
        Cx {
            env,
            em: 16.0,
            zero: (0.5, 0.5),
            rem: 16.0,
            line: (19.2, Some(19.2)),
            viewport: (1280.0, 720.0),
            container: (1280.0, 720.0),
            medium: 16.0,
            parent,
            dark: false,
            current: parent.color,
            pixel_ratio: 1.0,
            body_color: None,
            vertical: false,
            dependent: Cell::new(false),
            measures: Cell::new(false),
            sees_viewport: Cell::new(false),
            size_keyword: Cell::new(false),
            size_relative: Cell::new(false),
            uses_line: Cell::new(false),
            uses_current: Cell::new(false),
            sized: Cell::new(false),
            siblings: Some((1, 1)),
            sees_siblings: Cell::new(false),
            uses_rem: Cell::new(false),
            channels: Cell::new(None),
            modern: Cell::new(false),
            exact: Cell::default(),
            unitless: Cell::new(false),
            angles: Cell::new(false),
            anchors: Cell::new(Anchors::None),
        }
    }

    /// The same context with another font size and fresh flags.
    pub fn with_em(&self, em: f32) -> Cx<'a> {
        Cx {
            em,
            zero: self.zero,
            rem: self.rem,
            line: self.line,
            viewport: self.viewport,
            container: self.container,
            medium: self.medium,
            dark: self.dark,
            current: self.current,
            pixel_ratio: self.pixel_ratio,
            body_color: self.body_color,
            vertical: self.vertical,
            siblings: self.siblings,
            ..Cx::probe(self.env, self.parent)
        }
    }

    pub fn em(&self) -> f32 {
        self.dependent.set(true);
        self.size_relative.set(true);
        self.em
    }

    /// One of a relative unit in px.
    pub fn unit(&self, unit: &str) -> Option<f32> {
        self.length(1.0, unit)
    }

    pub fn length(&self, v: f32, unit: &str) -> Option<f32> {
        let (mut vw, mut vh) = self.viewport;
        let dep = |x: f32| {
            self.dependent.set(true);
            x
        };
        let rem = || {
            self.uses_rem.set(true);
            dep(self.rem)
        };
        let u = |s: &str| unit.eq_ignore_ascii_case(s);
        let factor = if u("px") {
            1.0
        } else if u("em") {
            self.em()
        } else if u("rem") {
            rem()
        } else if u("pt") {
            96.0 / 72.0
        } else if u("pc") {
            16.0
        } else if u("in") {
            96.0
        } else if u("cm") {
            96.0 / 2.54
        } else if u("mm") {
            96.0 / 25.4
        } else if u("q") {
            96.0 / 101.6
        } else if u("ex") {
            self.em() * self.zero.1
        } else if u("ch") {
            self.em() * self.zero.0
        } else if u("cap") {
            self.em() * 0.7
        } else if u("ic") {
            self.em()
        } else if u("lh") {
            self.em();
            self.uses_line.set(true);
            self.line.0
        } else if u("rex") || u("rch") {
            rem() * 0.5
        } else if u("rcap") {
            rem() * 0.7
        } else if u("ric") {
            rem()
        } else if u("rlh") {
            rem();
            match self.line.1 {
                Some(line) => line,
                None => {
                    self.uses_line.set(true);
                    self.line.0
                }
            }
        } else {
            // Viewport units with optional s/l/d prefix, and container units.
            let b = unit.as_bytes();
            let axis = match b {
                [p, a, c @ ..]
                    if p.eq_ignore_ascii_case(&b'c') && a.eq_ignore_ascii_case(&b'q') =>
                {
                    (vw, vh) = self.container;
                    self.measures.set(true);
                    c
                }
                [p, a, c @ ..]
                    if matches!(p.to_ascii_lowercase(), b's' | b'l' | b'd')
                        && a.eq_ignore_ascii_case(&b'v') =>
                {
                    c
                }
                [a, c @ ..] if a.eq_ignore_ascii_case(&b'v') => c,
                _ => return None,
            };
            let a = |s: &str| axis.eq_ignore_ascii_case(s.as_bytes());
            let base = if a("w") || a(["i", "b"][self.vertical as usize]) {
                vw
            } else if a("h") || a(["b", "i"][self.vertical as usize]) {
                vh
            } else if a("min") {
                vw.min(vh)
            } else if a("max") {
                vw.max(vh)
            } else {
                return None;
            };
            // Without a container, its units are those of the viewport.
            self.sees_viewport.set(true);
            dep(base) / 100.0
        };
        Some(finite(v * factor))
    }

    /// An absolute URL string for a reference in the sheet.
    pub fn url(&self, s: &str) -> Rc<str> {
        let data = s.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:"));
        if data && s.contains(['\t', '\n', '\r']) {
            // A URL parser would drop these, and with them the only space
            // between two attributes of a picture.
            let kept = s.replace('\t', "%09").replace('\n', "%0A");
            return kept.replace('\r', "%0D").into();
        }
        let absolute = data || s.starts_with('#') || s.is_empty();
        match &self.env.base {
            Some(base) if !absolute => base
                .join(s)
                .map_or_else(|_| s.into(), |u| u.as_str().into()),
            _ => s.into(),
        }
    }
}

// ----- keywords -----

pub(crate) fn ident<T>(input: &mut Parser, f: impl FnOnce(&str) -> Option<T>) -> Res<T> {
    match f(input.expect_ident()?) {
        Some(v) => Ok(v),
        None => err(),
    }
}

/// Tries `ident`, restoring the input on failure.
pub(crate) fn try_ident<T>(input: &mut Parser, f: impl FnOnce(&str) -> Option<T>) -> Option<T> {
    input.try_parse(|i| ident(i, f)).ok()
}

pub(crate) fn try_word(input: &mut Parser, word: &str) -> bool {
    input.try_parse(|i| i.expect_ident_matching(word)).is_ok()
}

macro_rules! keyword_parsers {
    ($($f:ident: $t:ident),* $(,)?) => {$(
        pub(crate) fn $f(input: &mut Parser, _: &Cx) -> Res<$t> { ident(input, $t::from_keyword) }
    )*};
}
keyword_parsers! {
    skip_ink: SkipInk, text_align_last: TextAlignLast, text_justify: TextJustify, text_rendering: TextRendering,
    line_break: LineBreak, font_kerning: FontKerning, optical_sizing: OpticalSizing,
    font_variant_alternates: FontVariantAlternates,
    font_variant_position: FontVariantPosition, font_variant_emoji: FontVariantEmoji, font_smoothing: FontSmoothing,
    text_security: TextSecurity,
    print_color_adjust: PrintColorAdjust, forced_color_adjust: ForcedColorAdjust, interpolate_size: InterpolateSize,
    text_box_trim: TextBoxTrim, resize: Resize, overflow_anchor: OverflowAnchor, field_sizing: FieldSizing,
    backface_visibility: BackfaceVisibility, transform_style: TransformStyle, transform_box: TransformBox,
    box_decoration_break: BoxDecorationBreak, vector_effect: VectorEffect, mask_type: MaskType,
    mask_border_mode: MaskBorderMode, baseline_source: BaselineSource,
    position: Position, float: Float, clear: Clear, box_sizing: BoxSizing, overflow: Overflow,
    scroll_behavior: ScrollBehavior, overscroll_behavior: OverscrollBehavior, snap_stop: SnapStop,
    snap_axis: SnapAxis, snap_edge: SnapEdge, scrollbar_width: ScrollbarWidth,
    table_layout: TableLayout, border_style: BorderStyle, font_variant_caps: FontVariantCaps,
       white_space: WhiteSpace, word_break: WordBreak,
    overflow_wrap: OverflowWrap, hyphens: Hyphens, list_style_position: ListStylePosition,
    image_rendering: ImageRendering, pointer_events: PointerEvents, user_select: UserSelect,
    unicode_bidi: UnicodeBidi, column_span: ColumnSpan, column_fill: ColumnFill, container_type: ContainerType,
    break_inside: BreakInside, writing_mode: WritingMode, text_wrap_mode: TextWrapMode,
    text_wrap_style: TextWrapStyle, font_synthesis: FontSynthesis,
    content_visibility: ContentVisibility, text_orientation: TextOrientation, text_combine_upright: TextCombineUpright, blend_mode: BlendMode, mask_composite: MaskComposite,
    border_collapse: BorderCollapse, caption_side: CaptionSide, empty_cells: EmptyCells,
    visibility: Visibility, direction: Direction, text_decoration_style: TextDecorationStyle,
    continue_: Continue, box_orient: BoxOrient, box_pack: BoxPack, box_align: BoxAlign,
    flex_direction: FlexDirection, grid_lanes_pack: GridLanesPack,
    appearance: Appearance, object_fit: ObjectFit, repeat_mode: RepeatMode,
    background_attachment: BackgroundAttachment, background_box: BackgroundBox,
}

pub(crate) fn display(input: &mut Parser, _: &Cx) -> Res<Display> {
    let first = input.expect_ident_cloned()?;
    if input.is_exhausted() {
        return match Display::from_keyword(&first) {
            Some(d) => Ok(d),
            None if first.eq_ignore_ascii_case("flow") => Ok(Display::Block),
            None => err(),
        };
    }
    // `<outside> || <inside> || list-item` in any order.
    const INSIDE: [(&str, [Display; 2]); 6] = [
        ("flow", [Display::Block, Display::Inline]),
        ("flow-root", [Display::FlowRoot, Display::InlineBlock]),
        ("flex", [Display::Flex, Display::InlineFlex]),
        ("grid-lanes", [Display::GridLanes, Display::InlineGridLanes]),
        ("grid", [Display::Grid, Display::InlineGrid]),
        ("table", [Display::Table, Display::InlineTable]),
    ];
    let (mut inline, mut inside, mut item) = (None, None, false);
    let mut word = Some(first);
    while let Some(w) = word {
        let is = |k: &str| w.eq_ignore_ascii_case(k);
        let known = match () {
            _ if is("block") || is("inline") => inline.replace(is("inline")).is_none(),
            _ if is("list-item") => !std::mem::replace(&mut item, true),
            _ => match INSIDE.iter().position(|k| is(k.0)) {
                Some(n) => inside.replace(n).is_none(),
                None => false,
            },
        };
        if !known {
            return err();
        }
        word = input.try_parse(|i| i.expect_ident_cloned()).ok();
    }
    match (item, inside, inline) {
        (true, None | Some(0 | 1), _) => Ok(Display::ListItem),
        (false, Some(n), Some(inline)) => Ok(INSIDE[n].1[usize::from(inline)]),
        _ => err(),
    }
}

pub(crate) fn cursor(input: &mut Parser, cx: &Cx) -> Res<Cursor> {
    loop {
        if let Some(c) = try_ident(input, Cursor::from_keyword) {
            return Ok(c);
        }
        // An image with an optional hot spot, then the next choice.
        if input.try_parse(|i| i.expect_url()).is_err()
            && matches!(image(input, cx)?, BackgroundImage::None)
        {
            return err();
        }
        if input.try_parse(|i| number(i, cx)).is_ok() {
            number(input, cx)?;
        }
        input.expect_comma()?;
    }
}

// ----- numbers and calc() -----

pub(crate) fn scale(n: CalcNode, f: f32) -> CalcNode {
    match n {
        CalcNode::Linear { px, percent } => linear(finite(px * f), finite(percent * f)),
        CalcNode::Scale(g, inner) => CalcNode::Scale(finite(f * g), inner),
        n => CalcNode::Scale(f, Box::new(n)),
    }
}

pub(crate) fn to_lp(n: CalcNode) -> LengthPercentage {
    match n {
        CalcNode::Linear { px, percent: 0.0 } => LengthPercentage::Px(px),
        CalcNode::Linear { px: 0.0, percent } => LengthPercentage::Percent(percent),
        n => LengthPercentage::Calc(Rc::new(n)),
    }
}

pub(crate) fn length_percentage(input: &mut Parser, cx: &Cx) -> Res<LengthPercentage> {
    match input.next()?.clone() {
        Token::Dimension { value, unit, .. } => match cx.length(value, &unit) {
            Some(px) => Ok(LengthPercentage::Px(px)),
            None => err(),
        },
        Token::Percentage { unit_value, .. } => Ok(LengthPercentage::Percent(finite(unit_value))),
        Token::Number { value, .. } if value == 0.0 || cx.unitless.get() => {
            Ok(LengthPercentage::Px(finite(value)))
        }
        Token::Function(name) => {
            let c = calc::eval(&name, input, cx)?;
            match c.kind == Kind::LENGTH {
                true => Ok(to_lp(c.into_node())),
                false => err(),
            }
        }
        _ => err(),
    }
}

/// A length percentage that must not be negative.
pub(crate) fn positive(input: &mut Parser, cx: &Cx) -> Res<LengthPercentage> {
    let calc = matches!(peek(input), Some(Token::Function(_)));
    match length_percentage(input, cx)? {
        LengthPercentage::Px(v) | LengthPercentage::Percent(v) if v < 0.0 && !calc => err(),
        LengthPercentage::Px(v) => Ok(LengthPercentage::Px(v.max(0.0))),
        LengthPercentage::Percent(v) => Ok(LengthPercentage::Percent(v.max(0.0))),
        l => Ok(l),
    }
}

pub(crate) fn peek<'i>(input: &mut Parser<'i>) -> Option<Token<'i>> {
    let state = input.state();
    let t = input.next().ok().cloned();
    input.reset(&state);
    t
}

/// A length without percentages.
pub(crate) fn length(input: &mut Parser, cx: &Cx) -> Res<f32> {
    match length_percentage(input, cx)? {
        LengthPercentage::Px(v) => Ok(v),
        _ => err(),
    }
}

/// A length that is not negative; calculations stop at 0.
pub(crate) fn positive_length(input: &mut Parser, cx: &Cx) -> Res<f32> {
    match positive(input, cx)? {
        LengthPercentage::Px(v) => Ok(v),
        _ => err(),
    }
}

/// The result of a math function whose token was consumed.
pub(crate) fn calculated(name: &str, kind: Kind, input: &mut Parser, cx: &Cx) -> Res<f64> {
    let c = calc::eval(name, input, cx)?;
    match c.plain() {
        Some(v) if c.kind == kind => Ok(v),
        _ => err(),
    }
}

pub(crate) fn number(input: &mut Parser, cx: &Cx) -> Res<f32> {
    match input.next()?.clone() {
        Token::Ident(name) => cx.channel(&name).ok_or_else(|| ParseError::custom(())),
        Token::Number { value, .. } => Ok(finite(value)),
        Token::Function(name) => {
            let c = calc::eval(&name, input, cx)?;
            match c.ratio() {
                Some(v) if c.kind == Kind::NUMBER => Ok(calc::settle(v)),
                _ => err(),
            }
        }
        _ => err(),
    }
}

pub(crate) fn positive_number(input: &mut Parser, cx: &Cx) -> Res<f32> {
    let calculated = matches!(peek(input), Some(Token::Function(_)));
    match number(input, cx)? {
        n if n >= 0.0 => Ok(n),
        _ if calculated => Ok(0.0),
        _ => err(),
    }
}

pub(crate) fn integer(input: &mut Parser, cx: &Cx) -> Res<i32> {
    if let Ok(i) = input.try_parse(|i| i.expect_integer()) {
        return Ok(i);
    }
    match input.next()?.clone() {
        Token::Function(name) => {
            // A cast makes 0 of a NaN and stops at the ends. Halves go up.
            let n = calculated(&name, Kind::NUMBER, input, cx)?;
            Ok((n + 0.5).floor() as i32)
        }
        _ => err(),
    }
}

/// A number or percentage as a fraction.
fn fraction(input: &mut Parser, cx: &Cx) -> Res<f32> {
    if let Ok(p) = input.try_parse(|i| i.expect_percentage()) {
        return Ok(finite(p));
    }
    if !matches!(peek(input), Some(Token::Function(_))) {
        return number(input, cx);
    }
    input
        .try_parse(|i| number(i, cx))
        .or_else(|_| percentage(input, cx))
}

pub(crate) fn opacity(input: &mut Parser, cx: &Cx) -> Res<f32> {
    Ok(fraction(input, cx)?.clamp(0.0, 1.0))
}

/// A percentage as a fraction.
pub(crate) fn percentage(input: &mut Parser, cx: &Cx) -> Res<f32> {
    match input.next()?.clone() {
        Token::Percentage { unit_value, .. } => Ok(finite(unit_value)),
        Token::Function(name) => match calc::eval(&name, input, cx)?.share() {
            Some(v) => Ok(calc::settle(v)),
            None => err(),
        },
        _ => err(),
    }
}

/// An angle in degrees.
pub(crate) fn angle(input: &mut Parser, cx: &Cx) -> Res<f32> {
    match input.next()?.clone() {
        Token::Number { value, .. } if value == 0.0 => Ok(0.0),
        Token::Dimension { value, unit, .. } => match degrees(value.into(), &unit) {
            Some(v) => Ok(calc::settle(v)),
            None => err(),
        },
        Token::Function(name) => {
            let run = || calculated(&name, Kind::ANGLE, input, cx);
            with_angles(cx, true, run).map(calc::settle)
        }
        _ => err(),
    }
}

pub(crate) fn degrees(value: f64, unit: &str) -> Option<f64> {
    Some(match () {
        _ if unit.eq_ignore_ascii_case("deg") => value,
        _ if unit.eq_ignore_ascii_case("grad") => value * 0.9,
        _ if unit.eq_ignore_ascii_case("rad") => value.to_degrees(),
        _ if unit.eq_ignore_ascii_case("turn") => value * 360.0,
        _ => return None,
    })
}

/// Runs something with percentages in calculations being of angles or lengths.
fn with_angles<T>(cx: &Cx, on: bool, run: impl FnOnce() -> T) -> T {
    let before = cx.angles.replace(on);
    let out = run();
    cx.angles.set(before);
    out
}

// ----- box values -----

pub(crate) fn length_or_auto(input: &mut Parser, cx: &Cx) -> Res<LengthOrAuto> {
    if try_word(input, "auto") {
        return Ok(LengthOrAuto::Auto);
    }
    length_percentage(input, cx).map(LengthOrAuto::Length)
}

/// Runs something in which there may be functions about anchors.
fn with_anchors<T>(cx: &Cx, which: Anchors, run: impl FnOnce() -> T) -> T {
    let before = cx.anchors.replace(which);
    let out = run();
    cx.anchors.set(before);
    out
}

/// The same for a margin or an inset.
fn side(input: &mut Parser, cx: &Cx, which: Anchors) -> Res<LengthOrAuto> {
    match with_anchors(cx, which, || length_or_auto(input, cx))? {
        LengthOrAuto::Length(l) if !crate::anchor::is_small(&l) => err(),
        v => Ok(v),
    }
}

/// The same for a width or a height.
fn size_with_anchors(input: &mut Parser, cx: &Cx, kind: SizeKind) -> Res<Size> {
    match with_anchors(cx, Anchors::Size, || length_size(input, cx, kind))? {
        Size::Length(l) if !crate::anchor::is_small(&l) => err(),
        v => Ok(v),
    }
}

pub(crate) fn margin(input: &mut Parser, cx: &Cx) -> Res<LengthOrAuto> {
    side(input, cx, Anchors::Size)
}

pub(crate) fn inset(input: &mut Parser, cx: &Cx) -> Res<LengthOrAuto> {
    side(input, cx, Anchors::All)
}

fn intrinsic(s: &str) -> Option<Size> {
    let s = match s.eq_ignore_ascii_case("-moz-available") {
        true => "stretch",
        false => s.trim_start_matches("-webkit-").trim_start_matches("-moz-"),
    };
    let is = |k: &str| s.eq_ignore_ascii_case(k);
    Some(match () {
        _ if is("min-content") => Size::MinContent,
        _ if is("max-content") || is("intrinsic") => Size::MaxContent,
        _ if is("fit-content") => Size::FitContent,
        _ if is("stretch") || is("fill-available") => Size::Stretch,
        _ => return None,
    })
}

/// Whether the layout asks [`Size::calc_size`]. Until it does, `calc-size()`
/// and `interpolate-size` are not known: declarations with them are dropped,
/// and `@supports` says no. Otherwise such a size would be 0.
pub const CALC_SIZE: bool = true;

/// Which keyword a size may have besides those that all have.
#[derive(Clone, Copy, PartialEq)]
enum SizeKind {
    Plain,
    Max,
    Flex,
}

/// The inside of a `calc-size()` whose token was consumed.
fn calc_size(input: &mut Parser, cx: &Cx, kind: SizeKind, depth: usize) -> Res<Size> {
    /// How many can be inside of each other.
    const MAX_NESTED: usize = 32;
    if depth > MAX_NESTED {
        return err();
    }
    input.parse_nested_block(|i| {
        let word = |s: &str| match () {
            _ if s.eq_ignore_ascii_case("any") => Some(SizeBasis::Any),
            _ if s.eq_ignore_ascii_case("content") && kind == SizeKind::Flex => {
                Some(SizeBasis::Content)
            }
            _ if s.eq_ignore_ascii_case("auto") && kind != SizeKind::Max => {
                Some(SizeBasis::Size(Size::Auto))
            }
            _ => intrinsic(s).map(SizeBasis::Size),
        };
        let length = |i: &mut Parser, sized: bool| -> Res<CalcNode> {
            let c = calc::bare(i, cx, sized)?;
            match c.kind == Kind::LENGTH {
                true => Ok(c.into_node()),
                false => err(),
            }
        };
        let basis = if let Some(b) = try_ident(i, word) {
            b
        } else if i
            .try_parse(|i| i.expect_function_matching("calc-size"))
            .is_ok()
        {
            SizeBasis::Size(calc_size(i, cx, kind, depth + 1)?)
        } else {
            SizeBasis::Size(Size::Length(to_lp(length(i, false)?)))
        };
        i.expect_comma()?;
        let value = length(i, basis != SizeBasis::Any)?;
        let node = CalcNode::Sized(Box::new(CalcSize::new(basis, value)));
        Ok(Size::Length(LengthPercentage::Calc(Rc::new(node))))
    })
}

/// A length, or `fit-content()`, `stretch()` or `calc-size()`.
fn length_size(input: &mut Parser, cx: &Cx, kind: SizeKind) -> Res<Size> {
    // `None` is `calc-size()`.
    let function = |i: &mut Parser| -> Res<Option<Within>> {
        let name = i.expect_function()?;
        match () {
            _ if name.eq_ignore_ascii_case("fit-content") => Ok(Some(Within::FitContent)),
            _ if name.eq_ignore_ascii_case("stretch") => Ok(Some(Within::Stretch)),
            _ if CALC_SIZE && name.eq_ignore_ascii_case("calc-size") => Ok(None),
            _ => err(),
        }
    };
    if let Ok(f) = input.try_parse(function) {
        let Some(f) = f else {
            return calc_size(input, cx, kind, 0);
        };
        let l = input.parse_nested_block(|i| positive(i, cx))?;
        return Ok(Size::Length(LengthPercentage::Calc(Rc::new(
            CalcNode::Within(f, l),
        ))));
    }
    positive(input, cx).map(Size::Length)
}

pub(crate) fn size(input: &mut Parser, cx: &Cx) -> Res<Size> {
    if let Some(s) = try_ident(input, |s| {
        if s.eq_ignore_ascii_case("auto") {
            Some(Size::Auto)
        } else {
            intrinsic(s)
        }
    }) {
        return Ok(s);
    }
    size_with_anchors(input, cx, SizeKind::Plain)
}

pub(crate) fn max_size(input: &mut Parser, cx: &Cx) -> Res<Size> {
    if let Some(s) = try_ident(input, |s| {
        if s.eq_ignore_ascii_case("none") {
            Some(Size::None)
        } else {
            intrinsic(s)
        }
    }) {
        return Ok(s);
    }
    size_with_anchors(input, cx, SizeKind::Max)
}

pub(crate) fn flex_basis(input: &mut Parser, cx: &Cx) -> Res<FlexBasis> {
    if let Some(b) = try_ident(input, |s| match () {
        _ if s.eq_ignore_ascii_case("auto") => Some(FlexBasis::Auto),
        _ if s.eq_ignore_ascii_case("content") => Some(FlexBasis::Content),
        _ => intrinsic(s).map(|s| FlexBasis::Size(Rc::new(s))),
    }) {
        return Ok(b);
    }
    Ok(match length_size(input, cx, SizeKind::Flex)? {
        s if s.within().is_some() || s.calc_size().is_some() => FlexBasis::Size(Rc::new(s)),
        Size::Length(l) => FlexBasis::Length(l),
        s => FlexBasis::Size(Rc::new(s)),
    })
}

/// `flex-line-count`: a positive number.
pub(crate) fn line_count(input: &mut Parser, cx: &Cx) -> Res<u16> {
    match integer(input, cx)? {
        n if n > 0 => Ok(n.min(1000) as u16),
        _ => err(),
    }
}

pub(crate) fn z_index(input: &mut Parser, cx: &Cx) -> Res<ZIndex> {
    if try_word(input, "auto") {
        return Ok(ZIndex::Auto);
    }
    integer(input, cx).map(ZIndex::Index)
}

pub(crate) fn vertical_align(input: &mut Parser, cx: &Cx) -> Res<VerticalAlign> {
    if let Some(v) = try_ident(input, |s| {
        let is = |k: &str| s.eq_ignore_ascii_case(k);
        Some(match () {
            _ if is("baseline") => VerticalAlign::Baseline,
            _ if is("sub") => VerticalAlign::Sub,
            _ if is("super") => VerticalAlign::Super,
            _ if is("top") => VerticalAlign::Top,
            _ if is("text-top") => VerticalAlign::TextTop,
            _ if is("middle") || is("-webkit-baseline-middle") => VerticalAlign::Middle,
            _ if is("bottom") => VerticalAlign::Bottom,
            _ if is("text-bottom") => VerticalAlign::TextBottom,
            _ => return None,
        })
    }) {
        return Ok(v);
    }
    length_percentage(input, cx).map(VerticalAlign::Length)
}

pub(crate) fn baseline_shift(input: &mut Parser, cx: &Cx) -> Res<VerticalAlign> {
    match vertical_align(input, cx)? {
        v if v.is_shift() => Ok(v),
        _ => err(),
    }
}

/// `thin`, `medium`, `thick` or a length.
pub(crate) fn line_width(input: &mut Parser, cx: &Cx) -> Res<f32> {
    if let Some(w) = try_ident(input, |s| match () {
        _ if s.eq_ignore_ascii_case("thin") => Some(1.0),
        _ if s.eq_ignore_ascii_case("medium") => Some(3.0),
        _ if s.eq_ignore_ascii_case("thick") => Some(5.0),
        _ => None,
    }) {
        return Ok(w);
    }
    match positive(input, cx)? {
        LengthPercentage::Px(v) => Ok(v),
        _ => err(),
    }
}

pub(crate) fn corner_radius(input: &mut Parser, cx: &Cx) -> Res<CornerRadius> {
    let x = positive(input, cx)?;
    let y = input
        .try_parse(|i| positive(i, cx))
        .unwrap_or_else(|_| x.clone());
    Ok(CornerRadius { x, y })
}

pub(crate) fn clip_rect(input: &mut Parser, cx: &Cx) -> Res<Option<Rc<ClipRect>>> {
    if try_word(input, "auto") {
        return Ok(None);
    }
    input.expect_function_matching("rect")?;
    input.parse_nested_block(|i| {
        let mut commas = false;
        let mut side = |n: usize| -> Res<LengthOrAuto> {
            // Commas are between all of them or none.
            let comma = n > 0 && i.try_parse(|i| i.expect_comma()).is_ok();
            if n == 1 {
                commas = comma;
            } else if n > 1 && comma != commas {
                return err();
            }
            match length_or_auto(i, cx)? {
                LengthOrAuto::Length(l) if l.has_percent() => err(),
                v => Ok(v),
            }
        };
        Ok(Some(Rc::new(ClipRect {
            top: side(0)?,
            right: side(1)?,
            bottom: side(2)?,
            left: side(3)?,
        })))
    })
}

pub(crate) fn aspect_ratio(input: &mut Parser, cx: &Cx) -> Res<AspectRatio> {
    let mut auto = try_word(input, "auto");
    let ratio = input
        .try_parse(|i| -> Res<f32> {
            let w = positive_number(i, cx)?;
            let h = if i.try_parse(|i| i.expect_delim('/')).is_ok() {
                positive_number(i, cx)?
            } else {
                1.0
            };
            Ok(w / h)
        })
        .ok();
    if !auto {
        if ratio.is_none() {
            return err();
        }
        auto = try_word(input, "auto");
    }
    // Degenerate ratios behave as `auto`.
    let usable = ratio.filter(|r| r.is_finite() && *r > 0.0);
    Ok(AspectRatio {
        auto: auto || usable.is_none(),
        ratio: usable,
    })
}

// ----- text -----

pub(crate) fn text_color(input: &mut Parser, cx: &Cx) -> Res<Rgba> {
    if cx.env.ua && try_word(input, "-lean-body-color") {
        cx.dependent.set(true);
        return Ok(cx.body_color.unwrap_or(cx.parent.color));
    }
    match color(input, cx)? {
        Color::Rgba(c) => Ok(c),
        Color::Current => {
            cx.dependent.set(true);
            cx.uses_current.set(true);
            Ok(cx.current)
        }
    }
}

pub(crate) fn font_family(input: &mut Parser, _: &Cx) -> Res<List<FontFamily>> {
    let list = input.parse_comma_separated(|i| -> Res<FontFamily> {
        if let Ok(s) = i.try_parse(|i| i.expect_string_cloned()) {
            return Ok(FontFamily::Named((&*s).into()));
        }
        let mut name = i.expect_ident()?.to_string();
        let mut single = true;
        while let Ok(more) = i.try_parse(|i| i.expect_ident_cloned()) {
            name.push(' ');
            name.push_str(&more);
            single = false;
        }
        let is = |k: &str| single && name.eq_ignore_ascii_case(k);
        if single && is_css_wide(&name) {
            return err();
        }
        Ok(match () {
            _ if is("serif") || is("ui-serif") => FontFamily::Serif,
            _ if is("sans-serif") => FontFamily::SansSerif,
            _ if is("monospace") || is("ui-monospace") || is("-webkit-monospace") => {
                FontFamily::Monospace
            }
            _ if is("cursive") => FontFamily::Cursive,
            _ if is("fantasy") => FontFamily::Fantasy,
            _ if is("system-ui")
                || is("ui-sans-serif")
                || is("-apple-system")
                || is("blinkmacsystemfont") =>
            {
                FontFamily::SystemUi
            }
            _ if is("emoji") => FontFamily::Emoji,
            _ if is("math") => FontFamily::Math,
            _ => FontFamily::Named(name.as_str().into()),
        })
    })?;
    Ok(list.into())
}

/// How wide a zero and how high an x is in the first family of a list that is
/// known, in em. Styles are computed without fonts; half an em is what the
/// specification falls back to.
pub(crate) fn font_units(list: &[FontFamily]) -> (f32, f32) {
    const SANS: (f32, f32) = (0.556, 0.523);
    const MONO: (f32, f32) = (0.602, 0.547);
    const SYSTEM: (f32, f32) = (0.62, 0.508);
    const SERIF: (f32, f32) = (0.5, 0.454);
    const KNOWN: [(&str, (f32, f32)); 20] = [
        ("arial", (0.556, 0.519)),
        ("helvetica", SANS),
        ("helvetica neue", (0.556, 0.517)),
        ("liberation sans", (0.556, 0.519)),
        ("-apple-system", SYSTEM),
        ("blinkmacsystemfont", SYSTEM),
        ("inter", (0.62, 0.546)),
        ("georgia", (0.614, 0.481)),
        ("verdana", (0.636, 0.545)),
        ("tahoma", (0.546, 0.545)),
        ("menlo", MONO),
        ("monaco", (0.6, 0.545)),
        ("sfmono-regular", (0.602, 0.526)),
        ("consolas", (0.55, 0.49)),
        ("courier new", (0.6, 0.423)),
        ("times new roman", (0.5, 0.447)),
        ("times", SERIF),
        ("palatino", (0.5, 0.471)),
        // All of its letters are squares.
        ("ahem", (1.0, 0.8)),
        ("geneva", (0.6, 0.545)),
    ];
    let one = |f: &FontFamily| match f {
        FontFamily::Named(n) => KNOWN
            .iter()
            .find(|k| n.eq_ignore_ascii_case(k.0))
            .map(|k| k.1),
        FontFamily::SansSerif => Some(SANS),
        FontFamily::Monospace => Some(MONO),
        FontFamily::SystemUi => Some(SYSTEM),
        FontFamily::Serif => Some(SERIF),
        _ => Some((0.5, 0.5)),
    };
    list.iter().find_map(one).unwrap_or((0.5, 0.5))
}

pub(crate) fn is_monospace(list: &[FontFamily]) -> bool {
    matches!(list, [FontFamily::Monospace])
}

/// The keyword font sizes as multiples of `medium`.
fn size_keyword(s: &str) -> Option<f32> {
    const SIZES: [(&str, f32); 8] = [
        ("xx-small", 9.0 / 16.0),
        ("x-small", 10.0 / 16.0),
        ("small", 13.0 / 16.0),
        ("medium", 1.0),
        ("large", 18.0 / 16.0),
        ("x-large", 1.5),
        ("xx-large", 2.0),
        ("xxx-large", 3.0),
    ];
    SIZES
        .iter()
        .find(|(k, _)| s.eq_ignore_ascii_case(k))
        .map(|k| k.1)
}

pub(crate) fn font_size(input: &mut Parser, cx: &Cx) -> Res<f32> {
    if let Some(f) = try_ident(input, size_keyword) {
        cx.dependent.set(true);
        cx.size_keyword.set(true);
        return Ok(cx.medium * f);
    }
    if let Some(f) = try_ident(input, |s| match () {
        _ if s.eq_ignore_ascii_case("larger") => Some(1.2),
        _ if s.eq_ignore_ascii_case("smaller") => Some(1.0 / 1.2),
        _ => None,
    }) {
        return Ok(finite(cx.em() * f));
    }
    let v = positive(input, cx)?;
    Ok(if v.has_percent() {
        finite(v.resolve(cx.em())).max(0.0)
    } else {
        v.resolve(0.0)
    })
}

pub(crate) fn font_weight(input: &mut Parser, cx: &Cx) -> Res<u16> {
    if let Some(bolder) = try_ident(input, |s| match () {
        _ if s.eq_ignore_ascii_case("bolder") => Some(true),
        _ if s.eq_ignore_ascii_case("lighter") => Some(false),
        _ => None,
    }) {
        cx.dependent.set(true);
        return Ok(match (cx.parent.font_weight, bolder) {
            (0..=349, true) => 400,
            (350..=549, true) => 700,
            (w, true) => w.max(900),
            (w @ 0..=99, false) => w,
            (100..=549, false) => 100,
            (550..=749, false) => 400,
            (_, false) => 700,
        });
    }
    if let Some(w) = try_ident(input, |s| match () {
        _ if s.eq_ignore_ascii_case("normal") => Some(400),
        _ if s.eq_ignore_ascii_case("bold") => Some(700),
        _ => None,
    }) {
        return Ok(w);
    }
    let calc = matches!(peek(input), Some(Token::Function(_)));
    let n = number(input, cx)?;
    let n = if calc { n.clamp(1.0, 1000.0) } else { n };
    if (1.0..=1000.0).contains(&n) {
        Ok(n as u16)
    } else {
        err()
    }
}

pub(crate) fn font_style(input: &mut Parser, cx: &Cx) -> Res<FontStyle> {
    let s = ident(input, FontStyle::from_keyword)?;
    if s == FontStyle::Oblique {
        let _ = input.try_parse(|i| angle(i, cx));
    }
    Ok(s)
}

pub(crate) fn font_stretch_keyword(s: &str) -> Option<f32> {
    const WIDTHS: [(&str, f32); 9] = [
        ("ultra-condensed", 0.5),
        ("extra-condensed", 0.625),
        ("condensed", 0.75),
        ("semi-condensed", 0.875),
        ("normal", 1.0),
        ("semi-expanded", 1.125),
        ("expanded", 1.25),
        ("extra-expanded", 1.5),
        ("ultra-expanded", 2.0),
    ];
    WIDTHS
        .iter()
        .find(|(k, _)| s.eq_ignore_ascii_case(k))
        .map(|k| k.1)
}

pub(crate) fn font_stretch(input: &mut Parser, _: &Cx) -> Res<f32> {
    if let Some(w) = try_ident(input, font_stretch_keyword) {
        return Ok(w);
    }
    match input.expect_percentage()? {
        p if p >= 0.0 => Ok(finite(p)),
        _ => err(),
    }
}

pub(crate) fn line_height(input: &mut Parser, cx: &Cx) -> Res<LineHeight> {
    if try_word(input, "normal") {
        return Ok(LineHeight::Normal);
    }
    if let Ok(n) = input.try_parse(|i| positive_number(i, cx)) {
        return Ok(LineHeight::Number(n));
    }
    let v = positive(input, cx)?;
    let px = if v.has_percent() {
        v.resolve(cx.em())
    } else {
        v.resolve(0.0)
    };
    Ok(LineHeight::Px(finite(px).max(0.0)))
}

/// `letter-spacing`, `word-spacing`.
pub(crate) fn spacing(input: &mut Parser, cx: &Cx) -> Res<f32> {
    if try_word(input, "normal") {
        return Ok(0.0);
    }
    let v = length_percentage(input, cx)?;
    Ok(if v.has_percent() {
        finite(v.resolve(cx.em()))
    } else {
        v.resolve(0.0)
    })
}

pub(crate) fn text_overflow(input: &mut Parser, _: &Cx) -> Res<TextOverflow> {
    let one = |i: &mut Parser| -> Res<TextOverflow> {
        if try_word(i, "clip") {
            Ok(TextOverflow::Clip)
        } else if try_word(i, "ellipsis") {
            Ok(TextOverflow::Ellipsis)
        } else {
            Ok(TextOverflow::String(i.expect_string()?.as_ref().into()))
        }
    };
    // With two values the second one is for the end.
    let first = one(input)?;
    Ok(input.try_parse(one).unwrap_or(first))
}

/// The text of `auto` is an ellipsis; `None` is `no-ellipsis`.
pub(crate) fn block_ellipsis(input: &mut Parser, _: &Cx) -> Res<Option<ThinStr>> {
    if try_word(input, "no-ellipsis") {
        return Ok(None);
    }
    if try_word(input, "ellipsis") {
        return Ok(Some("\u{2026}".into()));
    }
    Ok(Some(input.expect_string()?.as_ref().into()))
}

/// `max-lines`.
pub(crate) fn max_lines(input: &mut Parser, cx: &Cx) -> Res<MaxLines> {
    let early = try_word(input, "auto");
    let count = |i: &mut Parser| match integer(i, cx)? {
        n if n > 0 => Ok(n as u32),
        _ => err(),
    };
    let n = match early {
        true => match input.try_parse(count) {
            Ok(n) => n,
            Err(_) => return Ok(MaxLines::Auto),
        },
        false => count(input)?,
    };
    Ok(match early || try_word(input, "auto") {
        true => MaxLines::CountOrAuto(n),
        false => MaxLines::Count(n),
    })
}

pub(crate) fn text_align(input: &mut Parser, cx: &Cx) -> Res<TextAlign> {
    use TextAlign::*;
    if let Some(a) = try_ident(input, TextAlign::from_keyword) {
        return Ok(a);
    }
    let parent = cx.parent.text_align;
    let rule = input.expect_ident_cloned()?;
    cx.dependent.set(true);
    match &*rule {
        // Header cells are centred unless an ancestor asked for something.
        "-lean-th" if cx.env.ua => Ok(if parent == Start { Center } else { parent }),
        // Tables do not pass the legacy block alignment on to their cells.
        "-lean-table" if cx.env.ua => Ok(match parent {
            LegacyLeft | LegacyCenter | LegacyRight => Start,
            p => p,
        }),
        s if s.eq_ignore_ascii_case("match-parent")
            || s.eq_ignore_ascii_case("-webkit-match-parent") =>
        {
            Ok(match (parent, cx.parent.direction) {
                (Start, Direction::Ltr) | (End, Direction::Rtl) => Left,
                (Start, Direction::Rtl) | (End, Direction::Ltr) => Right,
                (p, _) => p,
            })
        }
        _ => err(),
    }
}

pub(crate) fn text_indent(input: &mut Parser, cx: &Cx) -> Res<LengthPercentage> {
    let v = length_percentage(input, cx)?;
    while try_ident(input, |s| {
        (s.eq_ignore_ascii_case("hanging") || s.eq_ignore_ascii_case("each-line")).then_some(())
    })
    .is_some()
    {}
    Ok(v)
}

/// A length is stored as a negative number.
pub(crate) fn tab_size(input: &mut Parser, cx: &Cx) -> Res<f32> {
    if let Ok(n) = input.try_parse(|i| positive_number(i, cx)) {
        return Ok(n);
    }
    match positive(input, cx)? {
        LengthPercentage::Px(v) => Ok(if v > 0.0 { -v } else { 0.0 }),
        _ => err(),
    }
}

pub(crate) fn text_transform(input: &mut Parser, _: &Cx) -> Res<TextTransform> {
    let one = input.try_parse(|i| {
        let t = ident(i, TextTransform::from_keyword)?;
        i.expect_exhausted().map(|_| t).or_else(|_| err())
    });
    if one.is_ok() {
        return one;
    }
    let (mut case, mut wide, mut kana) = (0, false, false);
    while !input.is_exhausted() {
        let word = input.expect_ident_cloned()?;
        let is = |s: &str| word.eq_ignore_ascii_case(s);
        match () {
            _ if case == 0 && is("uppercase") => case = 1,
            _ if case == 0 && is("lowercase") => case = 2,
            _ if case == 0 && is("capitalize") => case = 3,
            _ if !wide && is("full-width") => wide = true,
            _ if !kana && is("full-size-kana") => kana = true,
            _ => return err(),
        }
    }
    match (case, wide, kana) {
        (0, false, false) => err(),
        _ => Ok(TextTransform::from_parts(case, wide, kana)),
    }
}

pub(crate) fn border_spacing(input: &mut Parser, cx: &Cx) -> Res<BorderSpacing> {
    let one = |i: &mut Parser| match positive(i, cx) {
        Ok(LengthPercentage::Px(v)) => Ok(v),
        _ => err(),
    };
    let x = one(input)?;
    let y = input.try_parse(one).unwrap_or(x);
    Ok(BorderSpacing { x, y })
}

pub(crate) fn custom_ident(input: &mut Parser) -> Res<Rc<str>> {
    ident(input, |s| (!is_css_wide(s)).then(|| s.into()))
}

pub(crate) fn is_css_wide(s: &str) -> bool {
    [
        "initial",
        "inherit",
        "unset",
        "revert",
        "revert-layer",
        "revert-rule",
        "default",
    ]
    .iter()
    .any(|k| s.eq_ignore_ascii_case(k))
}

impl ListStyleType {
    /// The style of this name.
    pub fn from_name(name: &str) -> ListStyleType {
        counter_style(name).unwrap_or(ListStyleType::Decimal)
    }
}

fn counter_style(s: &str) -> Option<ListStyleType> {
    if is_css_wide(s) {
        return None;
    }
    let is = |k: &str| s.eq_ignore_ascii_case(k);
    use ListStyleType::{
        Circle, Decimal, DecimalLeadingZero, Disc, DisclosureClosed, DisclosureOpen, LowerAlpha,
        LowerGreek, LowerRoman, Named, Square, UpperAlpha, UpperRoman,
    };
    Some(match () {
        _ if is("none") => ListStyleType::None,
        _ if is("disc") => Disc,
        _ if is("circle") => Circle,
        _ if is("square") => Square,
        _ if is("decimal") => Decimal,
        _ if is("decimal-leading-zero") => DecimalLeadingZero,
        _ if is("lower-alpha") || is("lower-latin") => LowerAlpha,
        _ if is("upper-alpha") || is("upper-latin") => UpperAlpha,
        _ if is("lower-roman") => LowerRoman,
        _ if is("upper-roman") => UpperRoman,
        _ if is("lower-greek") => LowerGreek,
        _ if is("disclosure-open") => DisclosureOpen,
        _ if is("disclosure-closed") => DisclosureClosed,
        _ => Named(s.into()),
    })
}

pub(crate) fn list_style_type(input: &mut Parser, _: &Cx) -> Res<ListStyleType> {
    if let Ok(s) = input.try_parse(|i| i.expect_string_cloned()) {
        return Ok(ListStyleType::String((&*s).into()));
    }
    ident(input, counter_style)
}

pub(crate) fn url_or_none(input: &mut Parser, cx: &Cx) -> Res<Option<Rc<str>>> {
    if try_word(input, "none") {
        return Ok(None);
    }
    match image(input, cx)? {
        BackgroundImage::Url(u, _) => Ok(Some(u)),
        _ => Ok(None),
    }
}

pub(crate) fn list_image(input: &mut Parser, cx: &Cx) -> Res<Option<ListImage>> {
    Ok(match image(input, cx)? {
        BackgroundImage::Url(u, d) => Some(ListImage::new(u, d)),
        _ => None,
    })
}

pub(crate) fn text_decoration_line(input: &mut Parser, _: &Cx) -> Res<TextDecorationLine> {
    let mut line = TextDecorationLine::default();
    if try_word(input, "none") {
        return Ok(line);
    }
    let (mut any, mut blink) = (false, false);
    while try_ident(input, |s| {
        let flag = match () {
            _ if s.eq_ignore_ascii_case("underline") => &mut line.underline,
            _ if s.eq_ignore_ascii_case("overline") => &mut line.overline,
            _ if s.eq_ignore_ascii_case("line-through") => &mut line.line_through,
            _ if s.eq_ignore_ascii_case("blink") => &mut blink,
            _ => return None,
        };
        (!std::mem::replace(flag, true)).then_some(())
    })
    .is_some()
    {
        any = true;
    }
    if any {
        Ok(line)
    } else {
        err()
    }
}

/// `text-decoration-thickness`; `None` is `auto` / `from-font`.
pub(crate) fn thickness(input: &mut Parser, cx: &Cx) -> Res<Option<f32>> {
    if try_word(input, "auto") || try_word(input, "from-font") {
        return Ok(None);
    }
    let v = positive(input, cx)?;
    Ok(Some(if v.has_percent() {
        finite(v.resolve(cx.em()))
    } else {
        v.resolve(0.0)
    }))
}

// ----- images, positions, shadows, transforms -----

pub(crate) fn image(input: &mut Parser, cx: &Cx) -> Res<BackgroundImage> {
    parse_image(input, cx, true)
}

fn parse_image(input: &mut Parser, cx: &Cx, allow_set: bool) -> Res<BackgroundImage> {
    if try_word(input, "none") {
        return Ok(BackgroundImage::None);
    }
    if let Ok(u) = input.try_parse(|i| i.expect_url()) {
        return Ok(BackgroundImage::Url(cx.url(&u), 1.0));
    }
    let name = input.expect_function()?.clone();
    let name = name.to_ascii_lowercase();
    let bare = name.strip_prefix("-webkit-").unwrap_or(&name);
    input.parse_nested_block(|i| match bare {
        "linear-gradient" | "repeating-linear-gradient" => {
            let mut g = linear_gradient(i, cx, name.starts_with('-'))?;
            g.repeating = bare.starts_with('r');
            Ok(BackgroundImage::LinearGradient(Rc::new(g)))
        }
        "radial-gradient" | "repeating-radial-gradient" => {
            let old = name.starts_with('-');
            let center = if old {
                i.try_parse(|i| -> Res<_> {
                    let position = position_2d(i, cx)?;
                    i.expect_comma()?;
                    Ok(position)
                })
                .ok()
            } else {
                None
            };
            let mut g = radial_gradient(i, cx, old)?;
            if let Some(position) = center {
                g.position = position;
            }
            g.repeating = bare.starts_with("rep");
            Ok(BackgroundImage::RadialGradient(Rc::new(g)))
        }
        "conic-gradient" | "repeating-conic-gradient" if !name.starts_with('-') => {
            let mut g = conic_gradient(i, cx)?;
            g.repeating = bare.starts_with('r');
            Ok(BackgroundImage::ConicGradient(Rc::new(g)))
        }
        "gradient" if name == "-webkit-gradient" => old_linear(i, cx),
        "image-set" if allow_set => image_set(i, cx),
        _ => err(),
    })
}

// The common edge-to-edge linear form of -webkit-gradient().
fn old_linear(i: &mut Parser, cx: &Cx) -> Res<BackgroundImage> {
    i.expect_ident_matching("linear")?;
    i.expect_comma()?;
    let mut a = position_2d(i, cx)?;
    i.expect_comma()?;
    let mut b = position_2d(i, cx)?;
    let start = LengthPercentage::Percent(0.0);
    for edge in [&mut a.x, &mut a.y, &mut b.x, &mut b.y] {
        if *edge == LengthPercentage::Px(0.0) {
            *edge = start.clone();
        }
    }
    let end = LengthPercentage::Percent(1.0);
    let angle = match () {
        _ if a.y == b.y && a.x == start && b.x == end => 90.0,
        _ if a.y == b.y && a.x == end && b.x == start => 270.0,
        _ if a.x == b.x && a.y == start && b.y == end => 180.0,
        _ if a.x == b.x && a.y == end && b.y == start => 0.0,
        _ => return err(),
    };
    let mut stops = Vec::new();
    while !i.is_exhausted() {
        if stops.len() >= 4096 {
            return err();
        }
        i.expect_comma()?;
        let name = i.expect_function()?.to_ascii_lowercase();
        let stop = i.parse_nested_block(|i| -> Res<_> {
            let at = match name.as_str() {
                "from" => 0.0,
                "to" => 1.0,
                "color-stop" => {
                    let v = i
                        .try_parse(|i| percentage(i, cx))
                        .or_else(|_| number(i, cx))?;
                    i.expect_comma()?;
                    v
                }
                _ => return err(),
            };
            let position = Some(LengthPercentage::Percent(at));
            Ok((
                at,
                ColorStop {
                    color: color(i, cx)?,
                    position,
                    blend: None,
                },
            ))
        })?;
        stops.push(stop);
    }
    if stops.len() < 2 {
        return err();
    }
    stops.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok(BackgroundImage::LinearGradient(Rc::new(LinearGradient {
        direction: GradientDirection::Angle(angle),
        stops: stops.into_iter().map(|(_, stop)| stop).collect(),
        repeating: false,
    })))
}

// Prefer the least density at or above the device's, else the largest below.
fn image_set(i: &mut Parser, cx: &Cx) -> Res<BackgroundImage> {
    cx.dependent.set(true);
    let mut best = BackgroundImage::Unsupported;
    let mut density = -1.0;
    loop {
        let candidate = match i.try_parse(|i| i.expect_url_or_string()) {
            Ok(u) => BackgroundImage::Url(cx.url(&u), 1.0),
            Err(_) => parse_image(i, cx, false)?,
        };
        if matches!(candidate, BackgroundImage::None) {
            return err();
        }
        let mut supported = None;
        let mut resolution = None;
        loop {
            if supported.is_none() && i.try_parse(|i| i.expect_function_matching("type")).is_ok() {
                supported = Some(i.parse_nested_block(|i| -> Res<bool> {
                    let mime = i.expect_string()?.to_ascii_lowercase();
                    let kind = mime.split(';').next().unwrap_or("").trim();
                    Ok(matches!(
                        kind,
                        "image/png"
                            | "image/apng"
                            | "image/jpeg"
                            | "image/jpg"
                            | "image/pjpeg"
                            | "image/gif"
                            | "image/webp"
                            | "image/svg+xml"
                    ) || kind == "image/avif" && lean_sys::reads_avif())
                })?);
            } else if resolution.is_none() {
                let Ok(r) = i.try_parse(|i| crate::media::resolution(i, cx)) else {
                    break;
                };
                resolution = Some(r);
            } else {
                break;
            }
        }
        let r = resolution.unwrap_or(1.0);
        let better = if density < cx.pixel_ratio {
            r > density
        } else {
            r >= cx.pixel_ratio && r < density
        };
        if supported != Some(false) && better {
            best = match candidate {
                BackgroundImage::Url(url, _) if r.is_finite() && r > 0.0 => {
                    BackgroundImage::Url(url, r)
                }
                other => other,
            };
            density = r;
        }
        if i.is_exhausted() {
            return Ok(best);
        }
        i.expect_comma()?;
    }
}

/// `old`: with `-webkit-` before it, where the side is that of the start and
/// angles count from the right, against the clock.
fn linear_gradient(input: &mut Parser, cx: &Cx, old: bool) -> Res<LinearGradient> {
    let mut road = Road::default();
    let direction = input.try_parse(|i| -> Res<GradientDirection> {
        if !old {
            road = i.try_parse(Road::parse).unwrap_or_default();
        }
        let given = road != Road::default();
        let d = if let Ok(a) = i.try_parse(|i| angle(i, cx)) {
            GradientDirection::Angle(if old { 90.0 - a } else { a })
        } else if given && i.try_parse(|i| i.expect_comma()).is_ok() {
            return Ok(GradientDirection::Angle(180.0));
        } else {
            if !old {
                i.expect_ident_matching("to")?;
            }
            let (mut x, mut y) = (None, None);
            while let Some((horizontal, far)) = try_ident(i, |s| match () {
                _ if s.eq_ignore_ascii_case("left") => Some((true, false)),
                _ if s.eq_ignore_ascii_case("right") => Some((true, true)),
                _ if s.eq_ignore_ascii_case("top") => Some((false, false)),
                _ if s.eq_ignore_ascii_case("bottom") => Some((false, true)),
                _ => None,
            }) {
                let slot = if horizontal { &mut x } else { &mut y };
                if slot.replace(far != old).is_some() {
                    return err();
                }
            }
            match (x, y) {
                (Some(x), Some(y)) => GradientDirection::Corner(x, y),
                (Some(right), None) => GradientDirection::Angle(if right { 90.0 } else { 270.0 }),
                (None, Some(bottom)) => GradientDirection::Angle(if bottom { 180.0 } else { 0.0 }),
                (None, None) => return err(),
            }
        };
        if !old && !given {
            road = i.try_parse(Road::parse).unwrap_or_default();
        }
        i.expect_comma()?;
        Ok(d)
    });
    if direction.is_err() {
        road = Road::default();
    }
    Ok(LinearGradient {
        direction: direction.unwrap_or(GradientDirection::Angle(180.0)),
        stops: color_stops(input, cx, road, length_percentage)?,
        repeating: false,
    })
}

/// Reads `in <color space> [<hue method> hue]` unless there was one, and tells
/// whether it did.
fn color_space(input: &mut Parser, road: &mut Road) -> bool {
    if *road != Road::default() {
        return false;
    }
    let read = input.try_parse(Road::parse);
    let any = read.is_ok();
    *road = read.unwrap_or_default();
    any
}

fn radial_gradient(input: &mut Parser, cx: &Cx, old: bool) -> Res<RadialGradient> {
    let mut shape: Option<bool> = None;
    let mut size = None;
    let mut position = None;
    let mut lone = false;
    let mut road = Road::default();
    let head = input.try_parse(|i| -> Res<()> {
        let mut any = false;
        loop {
            if shape.is_none() {
                shape = try_ident(i, |s| match () {
                    _ if s.eq_ignore_ascii_case("circle") => Some(true),
                    _ if s.eq_ignore_ascii_case("ellipse") => Some(false),
                    _ => None,
                });
                if shape.is_some() {
                    any = true;
                    continue;
                }
            }
            if size.is_none() {
                size = try_ident(i, |s| match () {
                    _ if old && s.eq_ignore_ascii_case("contain") => Some(RadialSize::ClosestSide),
                    _ if old && s.eq_ignore_ascii_case("cover") => Some(RadialSize::FarthestCorner),
                    _ if s.eq_ignore_ascii_case("closest-side") => Some(RadialSize::ClosestSide),
                    _ if s.eq_ignore_ascii_case("closest-corner") => {
                        Some(RadialSize::ClosestCorner)
                    }
                    _ if s.eq_ignore_ascii_case("farthest-side") => Some(RadialSize::FarthestSide),
                    _ if s.eq_ignore_ascii_case("farthest-corner") => {
                        Some(RadialSize::FarthestCorner)
                    }
                    _ => None,
                });
                if size.is_none() {
                    if let Ok(x) = i.try_parse(|i| positive(i, cx)) {
                        let y = i.try_parse(|i| positive(i, cx)).ok();
                        if y.is_none() {
                            // One radius makes a circle.
                            if x.has_percent() || shape == Some(false) {
                                return err();
                            }
                            lone = true;
                        }
                        size = Some(RadialSize::Radii(x.clone(), y.unwrap_or(x)));
                    }
                }
                if size.is_some() {
                    any = true;
                    continue;
                }
            }
            if color_space(i, &mut road) {
                any = true;
                continue;
            }
            break;
        }
        if try_word(i, "at") {
            position = Some(position_2d(i, cx)?);
            any = true;
            color_space(i, &mut road);
        }
        if !any {
            return err();
        }
        Ok(i.expect_comma()?)
    });
    if head.is_err() {
        (shape, size, position, lone) = (None, None, None, false);
        road = Road::default();
    }
    if lone && shape == Some(false) {
        return err();
    }
    if !lone && shape == Some(true) && matches!(size, Some(RadialSize::Radii(..))) {
        return err();
    }
    Ok(RadialGradient {
        circle: lone || shape == Some(true),
        size: size.unwrap_or(RadialSize::FarthestCorner),
        position: position.unwrap_or(CENTER),
        stops: color_stops(input, cx, road, length_percentage)?,
        repeating: false,
    })
}

const CENTER: Position2D = Position2D {
    x: LengthPercentage::Percent(0.5),
    y: LengthPercentage::Percent(0.5),
};

fn conic_gradient(input: &mut Parser, cx: &Cx) -> Res<ConicGradient> {
    let (mut from, mut position) = (0.0, None);
    let mut road = Road::default();
    let head = input.try_parse(|i| -> Res<()> {
        let mut any = color_space(i, &mut road);
        if try_word(i, "from") {
            from = angle(i, cx)?;
            any = true;
        }
        if try_word(i, "at") {
            position = Some(position_2d(i, cx)?);
            any = true;
        }
        if !(color_space(i, &mut road) || any) {
            return err();
        }
        Ok(i.expect_comma()?)
    });
    if head.is_err() {
        (from, position) = (0.0, None);
        road = Road::default();
    }
    let turn = |i: &mut Parser, _: &Cx| -> Res<LengthPercentage> {
        if let Ok(a) = i.try_parse(|i| angle(i, cx)) {
            return Ok(LengthPercentage::Percent(a / 360.0));
        }
        Ok(LengthPercentage::Percent(finite(i.expect_percentage()?)))
    };
    Ok(ConicGradient {
        from,
        position: position.unwrap_or(CENTER),
        stops: color_stops(input, cx, road, turn)?,
        repeating: false,
    })
}

/// The rest of a gradient: colours with positions read by `place`.
fn color_stops(
    input: &mut Parser,
    cx: &Cx,
    road: Road,
    place: impl Fn(&mut Parser, &Cx) -> Res<LengthPercentage>,
) -> Res<Vec<ColorStop>> {
    let mut stops = Vec::new();
    // The same colours with all that is known of them, and what is given for the
    // middle of the way to the next one.
    let (mut exact, mut hints) = (Vec::new(), Vec::new());
    loop {
        let before = input.try_parse(|i| place(i, cx)).ok();
        let second = before.as_ref().and_then(|_| input.try_parse(|i| place(i, cx)).ok());
        if let Ok((color, known)) = input.try_parse(|i| with_exact(i, cx)) {
            let (position, second) = match before {
                Some(_) => (before, second),
                None => {
                    let first = input.try_parse(|i| place(i, cx)).ok();
                    (first, input.try_parse(|i| place(i, cx)).ok())
                }
            };
            let twice = second.is_some();
            for position in [Some(position), twice.then_some(second)].into_iter().flatten() {
                stops.push(ColorStop { color, position, blend: None });
                exact.push(known);
                hints.push(None);
            }
        } else {
            // One between two colours.
            match hints.last_mut() {
                Some(h) if h.is_none() && before.is_some() && second.is_none() => *h = before,
                _ => return err(),
            }
        }
        if input.is_exhausted() {
            break;
        }
        input.expect_comma()?;
    }
    if stops.len() < 2 || matches!(hints.last(), Some(Some(_))) {
        return err();
    }
    let text = road.text();
    let road = road.settled(&exact);
    let count = stops.len();
    let mut next = false;
    for (i, stop) in stops.iter_mut().enumerate().rev() {
        let hint = hints.get_mut(i).and_then(Option::take);
        let ends = (exact.get(i).copied().flatten(), exact.get(i + 1).copied().flatten());
        let colors = road.between(ends.0, ends.1, hint.is_some(), count);
        let space = if i == 0 { text.as_str() } else { "" };
        let current = stop.color == Color::Current;
        let dependent = (i + 1 < count && (current || next) && road.samples(hint.is_some(), count))
            .then(|| {
                Rc::new(crate::values::CurrentBlend {
                    current: cx.current,
                    road: road.clone(),
                    ends: [ends.0.filter(|_| !current), ends.1.filter(|_| !next)],
                })
            });
        next = current;
        if dependent.is_some() || hint.is_some() || !colors.is_empty() || !space.is_empty() {
            stop.blend = Some(Rc::new(Blend {
                dependent,
                colors,
                hint,
                space: space.into(),
            }));
        }
    }
    Ok(stops)
}

/// `mask-origin` and `mask-clip`; the boxes of SVG content count as the
/// border box.
pub(crate) fn mask_box(input: &mut Parser, _: &Cx) -> Res<BackgroundBox> {
    ident(input, |s| {
        const SVG: [&str; 4] = ["fill-box", "stroke-box", "view-box", "no-clip"];
        if SVG.iter().any(|k| s.eq_ignore_ascii_case(k)) {
            return Some(BackgroundBox::BorderBox);
        }
        BackgroundBox::from_keyword(s).filter(|b| *b != BackgroundBox::Text)
    })
}

pub(crate) fn auto_color(input: &mut Parser, cx: &Cx) -> Res<Option<Color>> {
    if try_word(input, "auto") {
        return Ok(None);
    }
    color(input, cx).map(Some)
}

pub(crate) fn scrollbar_color(input: &mut Parser, cx: &Cx) -> Res<Option<Rc<[Color; 2]>>> {
    if try_word(input, "auto") {
        return Ok(None);
    }
    Ok(Some(Rc::new([color(input, cx)?, color(input, cx)?])))
}

pub(crate) fn scrollbar_gutter(input: &mut Parser, _: &Cx) -> Res<ScrollbarGutter> {
    let before = try_word(input, "both-edges");
    let v = ident(input, ScrollbarGutter::from_keyword)?;
    match before || v != ScrollbarGutter::Auto && try_word(input, "both-edges") {
        true if v == ScrollbarGutter::Auto => err(),
        true => Ok(ScrollbarGutter::BothEdges),
        false => Ok(v),
    }
}

/// `auto | [ from-font | under ] || [ left | right ]`.
pub(crate) fn underline_position(input: &mut Parser, _: &Cx) -> Res<UnderlinePosition> {
    use UnderlinePosition::*;
    let (mut place, mut side) = (None, None);
    for _ in 0..2 {
        match try_ident(input, UnderlinePosition::from_keyword) {
            Some(Auto) if place.is_none() && side.is_none() => return Ok(Auto),
            Some(v @ (FromFont | Under)) if place.is_none() => place = Some(v),
            Some(v @ (Left | Right)) if side.is_none() => side = Some(v),
            None if place.is_some() || side.is_some() => break,
            _ => return err(),
        }
    }
    Ok(match (place, side) {
        (Some(Under), Some(Left)) => UnderLeft,
        (Some(Under), Some(_)) => UnderRight,
        (Some(_), Some(Left)) => FromFontLeft,
        (Some(_), Some(_)) => FromFontRight,
        (v, None) | (None, v) => v.unwrap_or(Auto),
    })
}

pub(crate) fn scroll_padding(input: &mut Parser, cx: &Cx) -> Res<LengthOrAuto> {
    if try_word(input, "auto") {
        return Ok(LengthOrAuto::Auto);
    }
    positive(input, cx).map(LengthOrAuto::Length)
}

pub(crate) fn snap_type(input: &mut Parser, cx: &Cx) -> Res<SnapType> {
    let axis = snap_axis(input, cx)?;
    let mandatory = axis != SnapAxis::None && try_word(input, "mandatory");
    if axis != SnapAxis::None && !mandatory {
        try_word(input, "proximity");
    }
    Ok(SnapType { axis, mandatory })
}

pub(crate) fn snap_align(input: &mut Parser, cx: &Cx) -> Res<SnapAlign> {
    let block = snap_edge(input, cx)?;
    let inline = input.try_parse(|i| snap_edge(i, cx)).unwrap_or(block);
    Ok(SnapAlign { block, inline })
}

/// `none` or names; stops in front of anything else.
pub(crate) fn container_name(input: &mut Parser, _: &Cx) -> Res<ContainerNames> {
    if try_word(input, "none") {
        return Ok(ContainerNames(None));
    }
    let mut names: Vec<Rc<str>> = Vec::new();
    while let Ok(name) = input.try_parse(|i| i.expect_ident_cloned()) {
        if !crate::media::is_container_name(&name) {
            return err();
        }
        names.push((&*name).into());
    }
    match names.is_empty() {
        true => err(),
        false => Ok(ContainerNames(Some(Rc::new(names)))),
    }
}

pub(crate) fn quotes(input: &mut Parser, _: &Cx) -> Res<Quotes> {
    if try_word(input, "auto") {
        return Ok(Quotes::Auto);
    }
    if try_word(input, "none") {
        return Ok(Quotes::None);
    }
    let mut pairs: Vec<(Rc<str>, Rc<str>)> = Vec::new();
    while !input.is_exhausted() {
        let open = input.expect_string_cloned()?;
        let close = input.expect_string_cloned()?;
        pairs.push(((&*open).into(), (&*close).into()));
    }
    match pairs.is_empty() {
        true => err(),
        false => Ok(Quotes::Pairs(Rc::new(pairs.into()))),
    }
}

/// A comma-separated list with one value per background layer.
pub(crate) fn layers<T>(
    input: &mut Parser,
    cx: &Cx,
    f: impl Fn(&mut Parser, &Cx) -> Res<T>,
) -> Res<List<T>> {
    input.parse_comma_separated(|i| f(i, cx)).map(Into::into)
}

pub(crate) fn background_image(input: &mut Parser, cx: &Cx) -> Res<List<BackgroundImage>> {
    let v = input.parse_comma_separated(|i| image(i, cx))?;
    // A single `none` is the initial value, which allocates nothing.
    Ok(if matches!(v[..], [BackgroundImage::None]) {
        List::EMPTY
    } else {
        v.into()
    })
}

pub(crate) fn background_repeat(input: &mut Parser, cx: &Cx) -> Res<BackgroundRepeat> {
    use RepeatMode::*;
    if try_word(input, "repeat-x") {
        return Ok(BackgroundRepeat {
            x: Repeat,
            y: NoRepeat,
        });
    }
    if try_word(input, "repeat-y") {
        return Ok(BackgroundRepeat {
            x: NoRepeat,
            y: Repeat,
        });
    }
    let x = repeat_mode(input, cx)?;
    let y = input.try_parse(|i| repeat_mode(i, cx)).unwrap_or(x);
    Ok(BackgroundRepeat { x, y })
}

pub(crate) fn background_size(input: &mut Parser, cx: &Cx) -> Res<BackgroundSize> {
    if try_word(input, "cover") {
        return Ok(BackgroundSize::Cover);
    }
    if try_word(input, "contain") {
        return Ok(BackgroundSize::Contain);
    }
    let one = |i: &mut Parser| -> Res<LengthOrAuto> {
        if try_word(i, "auto") {
            return Ok(LengthOrAuto::Auto);
        }
        positive(i, cx).map(LengthOrAuto::Length)
    };
    let x = one(input)?;
    let y = input.try_parse(one).unwrap_or(LengthOrAuto::Auto);
    Ok(BackgroundSize::Size(x, y))
}

/// `far - offset`, for offsets from the right or bottom edge.
fn from_far_edge(offset: LengthPercentage) -> LengthPercentage {
    let node = match offset {
        LengthPercentage::Px(v) => linear(-v, 1.0),
        LengthPercentage::Percent(p) => linear(0.0, 1.0 - p),
        LengthPercentage::Calc(n) => {
            CalcNode::Sum(vec![linear(0.0, 1.0), scale((*n).clone(), -1.0)])
        }
    };
    to_lp(node)
}

/// `background-position-x`.
pub(crate) fn position_x(input: &mut Parser, cx: &Cx) -> Res<LengthPercentage> {
    position_axis(input, cx, "left", "right")
}

/// `background-position-y`.
pub(crate) fn position_y(input: &mut Parser, cx: &Cx) -> Res<LengthPercentage> {
    position_axis(input, cx, "top", "bottom")
}

fn position_axis(input: &mut Parser, cx: &Cx, near: &str, far: &str) -> Res<LengthPercentage> {
    let side = try_ident(input, |s| match () {
        _ if s.eq_ignore_ascii_case(near) => Some(0.0),
        _ if s.eq_ignore_ascii_case("center") => Some(0.5),
        _ if s.eq_ignore_ascii_case(far) => Some(1.0),
        _ => None,
    });
    let Some(side) = side else {
        return length_percentage(input, cx);
    };
    if side != 0.5 {
        if let Ok(offset) = input.try_parse(|i| length_percentage(i, cx)) {
            return Ok(if side == 1.0 {
                from_far_edge(offset)
            } else {
                offset
            });
        }
    }
    Ok(LengthPercentage::Percent(side))
}

/// `<position>`, for all properties but the ones of backgrounds and masks.
pub(crate) fn position_2d(input: &mut Parser, cx: &Cx) -> Res<Position2D> {
    any_position(input, cx, &[1, 2, 4])
}

/// `background-position`, where one of two sides may be without an offset.
pub(crate) fn layer_position(input: &mut Parser, cx: &Cx) -> Res<Position2D> {
    any_position(input, cx, &[1, 2, 3, 4])
}

fn any_position(input: &mut Parser, cx: &Cx, counts: &[usize]) -> Res<Position2D> {
    enum Part {
        /// Keyword: axis (`None` = either) and fraction.
        Side(Option<bool>, f32),
        Offset(LengthPercentage),
    }
    let mut parts = Vec::new();
    while parts.len() < 4 {
        let side = try_ident(input, |s| {
            let is = |k: &str| s.eq_ignore_ascii_case(k);
            Some(match () {
                _ if is("left") => Part::Side(Some(true), 0.0),
                _ if is("right") => Part::Side(Some(true), 1.0),
                _ if is("top") => Part::Side(Some(false), 0.0),
                _ if is("bottom") => Part::Side(Some(false), 1.0),
                _ if is("center") => Part::Side(None, 0.5),
                _ => return None,
            })
        });
        match side {
            Some(s) => parts.push(s),
            None => match input.try_parse(|i| length_percentage(i, cx)) {
                Ok(l) => parts.push(Part::Offset(l)),
                Err(_) => break,
            },
        }
    }
    if !counts.contains(&parts.len()) {
        return err();
    }
    let center = LengthPercentage::Percent(0.5);
    let (mut x, mut y) = (None, None);
    if parts.len() <= 2 {
        // One or two values: x then y, unless keywords say otherwise.
        let swapped = matches!(parts.first(), Some(Part::Side(Some(false), _)))
            || matches!(parts.get(1), Some(Part::Side(Some(true), _)));
        for (n, part) in parts.into_iter().enumerate() {
            let horizontal = (n == 0) != swapped;
            let value = match part {
                Part::Side(axis, f) => {
                    if axis.is_some_and(|a| a != horizontal) {
                        return err();
                    }
                    LengthPercentage::Percent(f)
                }
                Part::Offset(_) if swapped => return err(),
                Part::Offset(l) => l,
            };
            *(if horizontal { &mut x } else { &mut y }) = Some(value);
        }
        if x.is_none() && y.is_none() {
            return err();
        }
    } else {
        // Keywords, each optionally followed by an offset from that edge.
        let mut parts = parts.into_iter().peekable();
        while let Some(part) = parts.next() {
            let Part::Side(axis, f) = part else {
                return err();
            };
            let offset = match parts.peek() {
                Some(Part::Offset(l)) if axis.is_some() => Some(l.clone()),
                _ => None,
            };
            if offset.is_some() {
                parts.next();
            }
            let value = match offset {
                Some(o) if f == 1.0 => from_far_edge(o),
                Some(o) => o,
                None => LengthPercentage::Percent(f),
            };
            let horizontal = axis
                .unwrap_or(x.is_none() && !matches!(parts.peek(), Some(Part::Side(Some(true), _))));
            let slot = if horizontal { &mut x } else { &mut y };
            if slot.replace(value).is_some() {
                return err();
            }
        }
    }
    Ok(Position2D {
        x: x.unwrap_or_else(|| center.clone()),
        y: y.unwrap_or(center),
    })
}

pub(crate) fn transform_origin(input: &mut Parser, cx: &Cx) -> Res<Position3D> {
    // A third value (z) would be read as a third position part, so look for
    // that first.
    let with_z = |input: &mut Parser| -> Res<Position3D> {
        let one = |i: &mut Parser| -> Res<(Option<bool>, LengthPercentage)> {
            let side = try_ident(i, |s| match () {
                _ if s.eq_ignore_ascii_case("left") => Some((Some(true), 0.0)),
                _ if s.eq_ignore_ascii_case("right") => Some((Some(true), 1.0)),
                _ if s.eq_ignore_ascii_case("top") => Some((Some(false), 0.0)),
                _ if s.eq_ignore_ascii_case("bottom") => Some((Some(false), 1.0)),
                _ if s.eq_ignore_ascii_case("center") => Some((None, 0.5)),
                _ => None,
            });
            match side {
                Some((axis, f)) => Ok((axis, LengthPercentage::Percent(f))),
                None => Ok((None, length_percentage(i, cx)?)),
            }
        };
        let (a, b) = (one(input)?, one(input)?);
        let z = length(input, cx)?;
        input.expect_exhausted()?;
        match (a.0, b.0) {
            (Some(false), Some(false)) | (Some(true), Some(true)) => err(),
            (Some(false), _) | (_, Some(true)) => Ok(Position3D { x: b.1, y: a.1, z }),
            _ => Ok(Position3D { x: a.1, y: b.1, z }),
        }
    };
    if let Ok(p) = input.try_parse(with_z) {
        return Ok(p);
    }
    let Position2D { x, y } = any_position(input, cx, &[1, 2])?;
    Ok(Position3D { x, y, z: 0.0 })
}

fn shadow(input: &mut Parser, cx: &Cx, is_box: bool) -> Res<Shadow> {
    let mut inset = false;
    let mut col = None;
    let mut lengths: Option<[f32; 4]> = None;
    while !input.is_exhausted() {
        if is_box && !inset && try_word(input, "inset") {
            inset = true;
        } else if lengths.is_none()
            && input.try_parse(|i| length(i, cx)).is_ok_and(|x| {
                lengths = Some([x, 0.0, 0.0, 0.0]);
                true
            })
        {
            let l = lengths.get_or_insert([0.0; 4]);
            l[1] = length(input, cx)?;
            if let Ok(v) = input.try_parse(|i| positive_length(i, cx)) {
                l[2] = v;
                if is_box {
                    l[3] = input.try_parse(|i| length(i, cx)).unwrap_or(0.0);
                }
            }
        } else if col.is_none() {
            col = Some(color(input, cx)?);
        } else {
            return err();
        }
    }
    let Some([x, y, blur, spread]) = lengths else {
        return err();
    };
    Ok(Shadow {
        x,
        y,
        blur,
        spread,
        color: col.unwrap_or(Color::Current),
        inset,
    })
}

pub(crate) fn box_shadow(input: &mut Parser, cx: &Cx) -> Res<List<Shadow>> {
    if try_word(input, "none") {
        return Ok(List::EMPTY);
    }
    layers(input, cx, |i, cx| shadow(i, cx, true))
}

pub(crate) fn text_shadow(input: &mut Parser, cx: &Cx) -> Res<List<Shadow>> {
    if try_word(input, "none") {
        return Ok(List::EMPTY);
    }
    layers(input, cx, |i, cx| shadow(i, cx, false))
}

pub(crate) fn transform(input: &mut Parser, cx: &Cx) -> Res<Transforms> {
    if try_word(input, "none") {
        return Ok(Transforms::EMPTY);
    }
    let mut ops = Vec::new();
    while !input.is_exhausted() {
        let name = input.expect_function()?.to_ascii_lowercase();
        ops.push(input.parse_nested_block(|i| transform_function(&name, i, cx))?);
    }
    match ops.is_empty() {
        true => err(),
        false => Ok(ops.into()),
    }
}

/// A number that only the built-in sheet can set.
pub(crate) fn ua_number(input: &mut Parser, cx: &Cx) -> Res<u16> {
    if !cx.env.ua {
        return err();
    }
    Ok(input.expect_integer()?.clamp(0, 1000) as u16)
}

/// 1 for yes, which only the built-in sheet can say.
pub(crate) fn ua_flag(input: &mut Parser, cx: &Cx) -> Res<bool> {
    Ok(ua_number(input, cx)? != 0)
}

/// `translate`: like the function, with an optional third axis.
pub(crate) fn translate(input: &mut Parser, cx: &Cx) -> Res<Transforms> {
    if try_word(input, "none") {
        return Ok(Transforms::EMPTY);
    }
    let x = length_percentage(input, cx)?;
    let mut z = 0.0;
    let y = match input.try_parse(|i| length_percentage(i, cx)) {
        Ok(y) => {
            z = input.try_parse(|i| length(i, cx)).unwrap_or(0.0);
            y
        }
        Err(_) => LengthPercentage::ZERO,
    };
    Ok(vec![SpaceOp::Translate(x, y, z)].into())
}

/// `scale`: one to three factors.
pub(crate) fn scale_factors(input: &mut Parser, cx: &Cx) -> Res<Transforms> {
    if try_word(input, "none") {
        return Ok(Transforms::EMPTY);
    }
    let x = fraction(input, cx)?;
    let mut z = 1.0;
    let y = match input.try_parse(|i| fraction(i, cx)) {
        Ok(y) => {
            z = input.try_parse(|i| fraction(i, cx)).unwrap_or(1.0);
            y
        }
        Err(_) => x,
    };
    Ok(vec![SpaceOp::Scale([x, y, z])].into())
}

/// `rotate`: an angle, with an axis before or after it.
pub(crate) fn rotate(input: &mut Parser, cx: &Cx) -> Res<Transforms> {
    if try_word(input, "none") {
        return Ok(Transforms::EMPTY);
    }
    let axis = |i: &mut Parser| -> Res<[f32; 3]> {
        match () {
            _ if try_word(i, "x") => Ok([1.0, 0.0, 0.0]),
            _ if try_word(i, "y") => Ok([0.0, 1.0, 0.0]),
            _ if try_word(i, "z") => Ok([0.0, 0.0, 1.0]),
            _ => Ok([number(i, cx)?, number(i, cx)?, number(i, cx)?]),
        }
    };
    let before = input.try_parse(axis).ok();
    let degrees = angle(input, cx)?;
    let axis = before.or_else(|| input.try_parse(axis).ok());
    let axis = axis.unwrap_or([0.0, 0.0, 1.0]);
    Ok(vec![SpaceOp::Rotate(axis, degrees)].into())
}

pub(crate) fn isolation(input: &mut Parser, _: &Cx) -> Res<Effect> {
    ident(input, |s| match () {
        _ if s.eq_ignore_ascii_case("auto") => Some(Effect::None),
        _ if s.eq_ignore_ascii_case("isolate") => Some(Effect::Stacks),
        _ => None,
    })
}

pub(crate) fn filter(input: &mut Parser, cx: &Cx) -> Res<List<FilterFunction>> {
    if try_word(input, "none") {
        return Ok(List::EMPTY);
    }
    let mut out = Vec::new();
    while !input.is_exhausted() || out.is_empty() {
        let f = match input.next()?.clone() {
            Token::Function(name) => {
                input.parse_nested_block(|i| filter_function(&name.to_ascii_lowercase(), i, cx))?
            }
            Token::UnquotedUrl(_) => FilterFunction::Url,
            _ => return err(),
        };
        out.push(f);
    }
    Ok(out.into())
}

fn filter_function(name: &str, i: &mut Parser, cx: &Cx) -> Res<FilterFunction> {
    use FilterFunction::*;
    // Without an argument, the function has its full effect or none.
    let mut amount = |most: f32| -> Res<f32> {
        match i.is_exhausted() {
            true => Ok(1.0),
            false => {
                let calc = matches!(peek(i), Some(Token::Function(_)));
                let v = fraction(i, cx)?;
                let v = if calc { v.max(0.0) } else { v };
                (v >= 0.0)
                    .then_some(v.min(most))
                    .ok_or_else(|| ParseError::custom(()))
            }
        }
    };
    Ok(match name {
        "blur" => match i.is_exhausted() {
            true => Blur(0.0),
            false => Blur(positive_px(i, cx)?),
        },
        "brightness" => Brightness(amount(f32::MAX)?),
        "contrast" => Contrast(amount(f32::MAX)?),
        "grayscale" => Grayscale(amount(1.0)?),
        "invert" => Invert(amount(1.0)?),
        "opacity" => Opacity(amount(1.0)?),
        "saturate" => Saturate(amount(f32::MAX)?),
        "sepia" => Sepia(amount(1.0)?),
        "hue-rotate" => match i.is_exhausted() {
            true => HueRotate(0.0),
            false => HueRotate(angle(i, cx)?),
        },
        "drop-shadow" => {
            let mut color = i.try_parse(|i| self::color(i, cx)).ok();
            let (x, y) = (length(i, cx)?, length(i, cx)?);
            let blur = i.try_parse(|i| positive_px(i, cx)).unwrap_or(0.0);
            if color.is_none() {
                color = i.try_parse(|i| self::color(i, cx)).ok();
            }
            DropShadow {
                x,
                y,
                blur,
                color: color.unwrap_or(Color::Current),
            }
        }
        "url" | "src" => {
            while i.next().is_ok() {}
            Url
        }
        _ => return err(),
    })
}

fn positive_px(i: &mut Parser, cx: &Cx) -> Res<f32> {
    let v = length(i, cx)?;
    (v >= 0.0)
        .then_some(v)
        .ok_or_else(|| ParseError::custom(()))
}

/// All of the box without these lengths.
fn from_end(parts: &[&LengthPercentage]) -> LengthPercentage {
    let node = |l: &&LengthPercentage| match l {
        LengthPercentage::Px(px) => CalcNode::Linear {
            px: *px,
            percent: 0.0,
        },
        LengthPercentage::Percent(percent) => CalcNode::Linear {
            px: 0.0,
            percent: *percent,
        },
        LengthPercentage::Calc(n) => (**n).clone(),
    };
    let sum = CalcNode::Sum(parts.iter().map(node).collect());
    let all = CalcNode::Linear {
        px: 0.0,
        percent: 1.0,
    };
    LengthPercentage::Calc(Rc::new(CalcNode::Sum(vec![
        all,
        CalcNode::Scale(-1.0, Box::new(sum)),
    ])))
}

/// Whether the text follows the grammar of SVG path data. Empty data is none.
pub(crate) fn is_path_data(text: &str) -> bool {
    let mut rest = text.trim_start();
    if !rest.starts_with(['M', 'm']) {
        return false;
    }
    /// The number at the start, and what is after it and a comma.
    fn number(text: &str, is_flag: bool) -> Option<(&str, bool)> {
        let b = text.as_bytes();
        let digits = |mut i: usize| {
            let start = i;
            while b.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
            (i, i > start)
        };
        let end = if is_flag {
            matches!(b.first(), Some(b'0' | b'1')).then_some(1)?
        } else {
            let start = usize::from(matches!(b.first(), Some(b'+' | b'-')));
            let (mut i, whole) = digits(start);
            let mut any = whole;
            if b.get(i) == Some(&b'.') {
                let (end, part) = digits(i + 1);
                any |= part;
                i = end;
            }
            if !any {
                return None;
            }
            if matches!(b.get(i), Some(b'e' | b'E')) {
                let sign = usize::from(matches!(b.get(i + 1), Some(b'+' | b'-')));
                if let (end, true) = digits(i + 1 + sign) {
                    i = end;
                }
            }
            i
        };
        let after = text[end..].trim_start();
        Some(match after.strip_prefix(',') {
            Some(t) => (t.trim_start(), true),
            None => (after, false),
        })
    }
    while let Some(c) = rest.chars().next() {
        let count = match c.to_ascii_lowercase() {
            'm' | 'l' | 't' => 2,
            'h' | 'v' => 1,
            'c' => 6,
            's' | 'q' => 4,
            'a' => 7,
            'z' => 0,
            _ => return false,
        };
        rest = rest[1..].trim_start();
        if count == 0 {
            continue;
        }
        loop {
            let mut comma = false;
            for n in 0..count {
                let is_flag = count == 7 && (n == 3 || n == 4);
                match number(rest, is_flag) {
                    Some(r) => (rest, comma) = r,
                    None => return false,
                }
            }
            let more = rest.starts_with(|c: char| c.is_ascii_digit() || "+-.".contains(c));
            if comma && !more {
                return false;
            }
            if !more {
                break;
            }
        }
    }
    true
}

pub(crate) fn basic_shape(name: &str, i: &mut Parser, cx: &Cx) -> Res<ClipPath> {
    let radius = |i: &mut Parser| -> Res<ShapeRadius> {
        if try_word(i, "closest-side") {
            return Ok(ShapeRadius::ClosestSide);
        }
        if try_word(i, "farthest-side") {
            return Ok(ShapeRadius::FarthestSide);
        }
        positive(i, cx).map(ShapeRadius::Length)
    };
    let centre = |i: &mut Parser| -> Res<Position2D> {
        if try_word(i, "at") {
            return position_2d(i, cx);
        }
        let half = || LengthPercentage::Percent(0.5);
        Ok(Position2D {
            x: half(),
            y: half(),
        })
    };
    let round = |i: &mut Parser| match try_word(i, "round") {
        true => corners(i, cx),
        false => Ok(std::array::from_fn(|_| CornerRadius {
            x: LengthPercentage::ZERO,
            y: LengthPercentage::ZERO,
        })),
    };
    // The corners of a polygon stay sharp.
    let round_corners = |i: &mut Parser| -> Res<()> {
        if positive(i, cx)?.has_percent() {
            return err();
        }
        Ok(i.expect_comma()?)
    };
    match name {
        "inset" => {
            let sides = four(i, |i| length_percentage(i, cx))?;
            Ok(ClipPath::Inset(sides, round(i)?))
        }
        "circle" => {
            let r = i.try_parse(radius).unwrap_or(ShapeRadius::ClosestSide);
            Ok(ClipPath::Circle(r, centre(i)?))
        }
        "ellipse" => {
            let both = i.try_parse(|i| -> Res<_> {
                let x = radius(i)?;
                Ok([x.clone(), i.try_parse(radius).unwrap_or(x)])
            });
            Ok(ClipPath::Ellipse(
                both.unwrap_or([ShapeRadius::ClosestSide, ShapeRadius::ClosestSide]),
                centre(i)?,
            ))
        }
        "polygon" => {
            let even_odd = try_word(i, "evenodd");
            if even_odd || try_word(i, "nonzero") {
                if !i.try_parse(|i| i.expect_ident_matching("round")).is_ok() {
                    i.expect_comma()?;
                } else {
                    round_corners(i)?;
                }
            } else if try_word(i, "round") {
                round_corners(i)?;
            }
            let point = |i: &mut Parser| Ok((length_percentage(i, cx)?, length_percentage(i, cx)?));
            Ok(ClipPath::Polygon(
                i.parse_comma_separated(point)?.into(),
                even_odd,
            ))
        }
        "path" => {
            let even_odd = try_word(i, "evenodd");
            if even_odd || try_word(i, "nonzero") {
                i.expect_comma()?;
            }
            let data = i.expect_string()?;
            match is_path_data(data) {
                true => Ok(ClipPath::Path((&**data).into(), even_odd)),
                false => err(),
            }
        }
        // The sides as distances from the left and the top.
        "rect" => {
            let edge = |i: &mut Parser, auto: f32| match try_word(i, "auto") {
                true => Ok(LengthPercentage::Percent(auto)),
                false => length_percentage(i, cx),
            };
            let [top, right] = [edge(i, 0.0)?, edge(i, 1.0)?];
            let [bottom, left] = [edge(i, 1.0)?, edge(i, 0.0)?];
            let sides = [top, from_end(&[&right]), from_end(&[&bottom]), left];
            Ok(ClipPath::Inset(sides, round(i)?))
        }
        "xywh" => {
            let [x, y] = [length_percentage(i, cx)?, length_percentage(i, cx)?];
            let [w, h] = [positive(i, cx)?, positive(i, cx)?];
            let (right, bottom) = (from_end(&[&x, &w]), from_end(&[&y, &h]));
            Ok(ClipPath::Inset([y, right, bottom, x], round(i)?))
        }
        _ => err(),
    }
}

pub(crate) fn clip_path(input: &mut Parser, cx: &Cx) -> Res<Option<Rc<ClipPath>>> {
    let shape = input.try_parse(|i| {
        let name = i.expect_function()?.to_ascii_lowercase();
        let shape = i.parse_nested_block(|i| basic_shape(&name, i, cx))?;
        let _ = i.try_parse(|i| i.expect_ident_matching("border-box"));
        i.expect_exhausted()?;
        Ok(shape)
    });
    if let Ok(shape) = shape.map_err(|_: ParseError<()>| ()) {
        return Ok(Some(Rc::new(shape)));
    }
    if try_word(input, "none") {
        return Ok(None);
    }
    // What is not done: other boxes, drawings and `shape()`.
    if let Ok(url) = input.try_parse(|i| i.expect_url()) {
        let path = if url.starts_with('#') {
            ClipPath::Fragment((&*url).into())
        } else {
            ClipPath::Other
        };
        return Ok(Some(Rc::new(path)));
    }
    const BOXES: [&str; 7] = [
        "border-box",
        "padding-box",
        "content-box",
        "margin-box",
        "fill-box",
        "stroke-box",
        "view-box",
    ];
    let word = |i: &mut Parser| BOXES.iter().any(|b| try_word(i, b));
    let before = word(input);
    let shape = input.try_parse(|i| -> Res<()> {
        let name = i.expect_function()?.to_ascii_lowercase();
        i.parse_nested_block(|i| match &*name {
            "shape" => {
                while i.next().is_ok() {}
                Ok(())
            }
            _ => basic_shape(&name, i, cx).map(|_| ()),
        })
    });
    if !before && (shape.is_err() || !input.is_exhausted() && !word(input)) {
        return err();
    }
    Ok(Some(Rc::new(ClipPath::Other)))
}

/// One to four values for the sides or corners, clockwise.
pub(crate) fn four<T: Clone>(
    input: &mut Parser,
    mut one: impl FnMut(&mut Parser) -> Res<T>,
) -> Res<[T; 4]> {
    let a = one(input)?;
    let mut or = |d: &T| input.try_parse(&mut one).unwrap_or_else(|_| d.clone());
    let b = or(&a);
    let c = or(&a);
    let d = or(&b);
    Ok([a, b, c, d])
}

/// The value of `border-radius`.
pub(crate) fn corners(input: &mut Parser, cx: &Cx) -> Res<[CornerRadius; 4]> {
    let x = four(input, |i| positive(i, cx))?;
    let y = match input.try_parse(|i| i.expect_delim('/')) {
        Ok(()) => four(input, |i| positive(i, cx))?,
        Err(_) => x.clone(),
    };
    let mut pairs = x.into_iter().zip(y).map(|(x, y)| CornerRadius { x, y });
    let mut next = || pairs.next().ok_or_else(|| ParseError::custom(()));
    Ok([next()?, next()?, next()?, next()?])
}

pub(crate) fn will_change(input: &mut Parser, _: &Cx) -> Res<Effect> {
    if try_word(input, "auto") {
        return Ok(Effect::None);
    }
    const STACKS: [&str; 9] = [
        "opacity",
        "position",
        "z-index",
        "isolation",
        "mix-blend-mode",
        "clip-path",
        "mask",
        "mask-image",
        "view-transition-name",
    ];
    const CONTAINS: [&str; 9] = [
        "transform",
        "translate",
        "rotate",
        "scale",
        "perspective",
        "transform-style",
        "filter",
        "backdrop-filter",
        "contain",
    ];
    let all = input.parse_comma_separated(|i| {
        let name = i.expect_ident()?;
        let is = |list: &[&str]| list.iter().any(|n| name.eq_ignore_ascii_case(n));
        Ok(match () {
            _ if is(&CONTAINS) => Effect::Contains,
            _ if is(&STACKS) => Effect::Stacks,
            _ if is_css_wide(name) || is(&["will-change", "none", "all", "auto"]) => return err(),
            _ => Effect::None,
        })
    })?;
    let most = |e| all.contains(&e).then_some(e);
    Ok(most(Effect::Contains)
        .or(most(Effect::Stacks))
        .unwrap_or_default())
}

pub(crate) fn intrinsic_length(input: &mut Parser, cx: &Cx) -> Res<IntrinsicLength> {
    let auto = try_word(input, "auto");
    let px = match try_word(input, "none") {
        true => None,
        false => Some(positive_px(input, cx)?),
    };
    Ok(IntrinsicLength::new(auto, px))
}

pub(crate) fn contain(input: &mut Parser, _: &Cx) -> Res<Contain> {
    let one = |s: &str| {
        let is = |k: &str| s.eq_ignore_ascii_case(k);
        Some(match () {
            _ if is("size") => Contain::SIZE,
            _ if is("inline-size") => Contain::INLINE_SIZE,
            _ if is("layout") => Contain::LAYOUT,
            _ if is("paint") => Contain::PAINT,
            _ if is("style") => Contain::STYLE,
            _ => return None,
        })
    };
    let first = input.expect_ident_cloned()?;
    if first.eq_ignore_ascii_case("none") {
        return Ok(Contain::NONE);
    }
    if first.eq_ignore_ascii_case("content") {
        return Ok(Contain(7));
    }
    if first.eq_ignore_ascii_case("strict") {
        return Ok(Contain(31));
    }
    let Some(mut all) = one(&first) else {
        return err();
    };
    while let Some(c) = try_ident(input, one) {
        if all.0 & c.0 != 0 {
            return err();
        }
        all.0 |= c.0;
    }
    Ok(all)
}

pub(crate) fn break_between(input: &mut Parser, _: &Cx) -> Res<BreakBetween> {
    ident(input, |s| {
        let region = s.eq_ignore_ascii_case("region") || s.eq_ignore_ascii_case("avoid-region");
        BreakBetween::from_keyword(s).or(region.then_some(BreakBetween::Auto))
    })
}

/// `outline-style`, where `auto` is up to us.
pub(crate) fn outline_style(input: &mut Parser, cx: &Cx) -> Res<BorderStyle> {
    match try_word(input, "auto") {
        true => Ok(BorderStyle::Solid),
        false => match border_style(input, cx)? {
            BorderStyle::Hidden => err(),
            style => Ok(style),
        },
    }
}

fn transform_function(name: &str, i: &mut Parser, cx: &Cx) -> Res<SpaceOp> {
    use TransformOp as T;
    let zero = LengthPercentage::ZERO;
    let second = |i: &mut Parser| i.try_parse(|i| i.expect_comma()).is_ok();
    Ok(SpaceOp::Flat(match name {
        "matrix" => {
            let v = i.parse_comma_separated(|i| number(i, cx))?;
            match v.try_into() {
                Ok(m) => T::Matrix(m),
                Err(_) => return err(),
            }
        }
        "matrix3d" => {
            let v = i.parse_comma_separated(|i| number(i, cx))?;
            return match <[f32; 16]>::try_from(v) {
                Ok(m) => Ok(SpaceOp::Matrix(m.into())),
                Err(_) => err(),
            };
        }
        "translate" => {
            let x = length_percentage(i, cx)?;
            let y = if second(i) {
                length_percentage(i, cx)?
            } else {
                zero
            };
            T::Translate(x, y)
        }
        "translate3d" => {
            let x = length_percentage(i, cx)?;
            i.expect_comma()?;
            let y = length_percentage(i, cx)?;
            i.expect_comma()?;
            return Ok(SpaceOp::Translate(x, y, length(i, cx)?));
        }
        "translatex" => T::Translate(length_percentage(i, cx)?, zero),
        "translatey" => T::Translate(zero, length_percentage(i, cx)?),
        "translatez" => return Ok(SpaceOp::Translate(zero.clone(), zero, length(i, cx)?)),
        "scale" => {
            let x = fraction(i, cx)?;
            let y = if second(i) { fraction(i, cx)? } else { x };
            T::Scale(x, y)
        }
        "scale3d" => {
            let v = i.parse_comma_separated(|i| fraction(i, cx))?;
            return match v.try_into() {
                Ok(v) => Ok(SpaceOp::Scale(v)),
                Err(_) => err(),
            };
        }
        "scalex" => T::Scale(fraction(i, cx)?, 1.0),
        "scaley" => T::Scale(1.0, fraction(i, cx)?),
        "scalez" => return Ok(SpaceOp::Scale([1.0, 1.0, fraction(i, cx)?])),
        "rotate" | "rotatez" => T::Rotate(angle(i, cx)?),
        "rotatex" => return Ok(SpaceOp::Rotate([1.0, 0.0, 0.0], angle(i, cx)?)),
        "rotatey" => return Ok(SpaceOp::Rotate([0.0, 1.0, 0.0], angle(i, cx)?)),
        "rotate3d" => {
            let mut axis = [0.0; 3];
            for v in &mut axis {
                *v = number(i, cx)?;
                i.expect_comma()?;
            }
            return Ok(SpaceOp::Rotate(axis, angle(i, cx)?));
        }
        "perspective" => {
            if try_word(i, "none") {
                return Ok(SpaceOp::Perspective(None));
            }
            return Ok(SpaceOp::Perspective(Some(positive_length(i, cx)?)));
        }
        "skew" => {
            let x = angle(i, cx)?;
            let y = if second(i) { angle(i, cx)? } else { 0.0 };
            T::Skew(x, y)
        }
        "skewx" => T::Skew(angle(i, cx)?, 0.0),
        "skewy" => T::Skew(0.0, angle(i, cx)?),
        _ => return err(),
    }))
}

// ----- generated content -----

pub(crate) fn content(input: &mut Parser, cx: &Cx) -> Res<Content> {
    if try_word(input, "normal") {
        return Ok(Content::Normal);
    }
    if try_word(input, "none") {
        return Ok(Content::None);
    }
    let mut items = Vec::new();
    loop {
        if let Ok(u) = input.try_parse(|i| i.expect_url()) {
            items.push(ContentItem::Url(cx.url(&u)));
            continue;
        }
        let Ok(token) = input.next().cloned() else {
            break;
        };
        items.push(match token {
            Token::QuotedString(s) => ContentItem::String((&*s).into()),
            Token::Ident(s) => match () {
                _ if s.eq_ignore_ascii_case("open-quote") => ContentItem::OpenQuote,
                _ if s.eq_ignore_ascii_case("close-quote") => ContentItem::CloseQuote,
                _ if s.eq_ignore_ascii_case("no-open-quote") => ContentItem::NoOpenQuote,
                _ if s.eq_ignore_ascii_case("no-close-quote") => ContentItem::NoCloseQuote,
                _ => return err(),
            },
            Token::Function(name) => input.parse_nested_block(|i| -> Res<ContentItem> {
                let style = |i: &mut Parser| -> Res<ListStyleType> {
                    if i.try_parse(|i| i.expect_comma()).is_err() {
                        return Ok(ListStyleType::Decimal);
                    }
                    if try_word(i, "none") {
                        return err();
                    }
                    list_style_type(i, cx)
                };
                match () {
                    _ if name.eq_ignore_ascii_case("attr") => {
                        // With more in it, it is replaced before.
                        let attr = i.expect_ident()?.to_ascii_lowercase();
                        i.expect_exhausted()?;
                        Ok(ContentItem::Attr(attr.into()))
                    }
                    _ if name.eq_ignore_ascii_case("counter") => {
                        let n = custom_ident(i)?;
                        Ok(ContentItem::Counter(n, style(i)?))
                    }
                    _ if name.eq_ignore_ascii_case("counters") => {
                        let n = custom_ident(i)?;
                        i.expect_comma()?;
                        let sep = i.expect_string()?.as_ref().into();
                        Ok(ContentItem::Counters(n, sep, style(i)?))
                    }
                    _ => err(),
                }
            })?,
            // Alternative text for assistive technology.
            Token::Delim('/') if !items.is_empty() => {
                while input.next().is_ok() {}
                break;
            }
            _ => return err(),
        });
    }
    if items.is_empty() {
        return err();
    }
    Ok(Content::Items(items.into()))
}

fn counters(input: &mut Parser, cx: &Cx, default: i32) -> Res<List<CounterChange>> {
    if try_word(input, "none") {
        return Ok(List::EMPTY);
    }
    let mut v = Vec::new();
    while !input.is_exhausted() {
        let name = custom_ident(input)?;
        let value = input.try_parse(|i| integer(i, cx)).unwrap_or(default);
        v.push(CounterChange { name, value });
    }
    if v.is_empty() {
        err()
    } else {
        Ok(v.into())
    }
}

pub(crate) fn counter_reset(input: &mut Parser, cx: &Cx) -> Res<List<CounterChange>> {
    counters(input, cx, 0)
}

pub(crate) fn counter_increment(input: &mut Parser, cx: &Cx) -> Res<List<CounterChange>> {
    counters(input, cx, 1)
}

/// A positive integer or `auto`.
pub(crate) fn column_count(input: &mut Parser, cx: &Cx) -> Res<Option<u32>> {
    count_or(input, cx, "auto")
}

fn count_or(input: &mut Parser, cx: &Cx, word: &str) -> Res<Option<u32>> {
    if try_word(input, word) {
        return Ok(None);
    }
    match integer(input, cx)? {
        n if n > 0 => Ok(Some(n as u32)),
        _ => err(),
    }
}

pub(crate) fn column_width(input: &mut Parser, cx: &Cx) -> Res<Option<f32>> {
    if try_word(input, "auto") {
        return Ok(None);
    }
    match positive(input, cx)? {
        LengthPercentage::Px(v) => Ok(Some(v)),
        _ => err(),
    }
}

// ----- flex and grid -----

fn align(input: &mut Parser, allowed: impl Fn(Align) -> bool) -> Res<Align> {
    let mut first = input.expect_ident_cloned()?;
    let safe = first.eq_ignore_ascii_case("safe");
    let guarded = safe || first.eq_ignore_ascii_case("unsafe");
    if guarded {
        first = input.expect_ident_cloned()?;
    }
    let a = if first.eq_ignore_ascii_case("first") || first.eq_ignore_ascii_case("last") {
        input.expect_ident_matching("baseline")?;
        if first.eq_ignore_ascii_case("first") {
            Align::Baseline
        } else {
            Align::LastBaseline
        }
    } else {
        match Align::from_keyword(&first) {
            Some(a) if a != Align::AnchorCenter => a,
            _ => return err(),
        }
    };
    // Of what is not aligned, only boxes can be guarded.
    let is_box = !allowed(Align::SpaceBetween);
    match a.guarded(safe) {
        _ if !allowed(a) => err(),
        Some(with) if guarded => Ok(with),
        None if guarded && !(is_box && a == Align::Normal) => err(),
        _ => Ok(a),
    }
}

fn is_space(a: Align) -> bool {
    matches!(
        a,
        Align::SpaceBetween | Align::SpaceAround | Align::SpaceEvenly
    )
}

pub(crate) fn align_content(input: &mut Parser, _: &Cx) -> Res<Align> {
    align(input, |a| {
        !matches!(
            a,
            Align::Auto | Align::SelfStart | Align::SelfEnd | Align::Left | Align::Right
        )
    })
}

pub(crate) fn justify_content(input: &mut Parser, _: &Cx) -> Res<Align> {
    align(input, |a| {
        !matches!(
            a,
            Align::Auto | Align::SelfStart | Align::SelfEnd | Align::Baseline | Align::LastBaseline
        )
    })
}

pub(crate) fn justify_items(input: &mut Parser, _: &Cx) -> Res<Align> {
    let sides = |i: &mut Parser| {
        try_ident(i, |s| {
            let known = [Align::Left, Align::Right, Align::Center];
            Align::from_keyword(s).filter(|a| known.contains(a))
        })
    };
    if try_word(input, "legacy") {
        return Ok(sides(input).unwrap_or(Align::Normal));
    }
    let legacy = |i: &mut Parser| -> Res<Align> {
        let side = sides(i);
        i.expect_ident_matching("legacy")?;
        side.ok_or_else(|| ParseError::custom(()))
    };
    if let Ok(a) = input.try_parse(legacy) {
        return Ok(a);
    }
    align(input, |a| a != Align::Auto && !is_space(a))
}

fn anchor_center(input: &mut Parser) -> Option<Align> {
    try_word(input, "anchor-center").then_some(Align::AnchorCenter)
}

pub(crate) fn justify_self(input: &mut Parser, _: &Cx) -> Res<Align> {
    if let Some(a) = anchor_center(input) {
        return Ok(a);
    }
    align(input, |a| !is_space(a))
}

fn is_side(a: Align) -> bool {
    matches!(a, Align::Left | Align::Right)
}

pub(crate) fn align_items(input: &mut Parser, _: &Cx) -> Res<Align> {
    align(input, |a| a != Align::Auto && !is_space(a) && !is_side(a))
}

pub(crate) fn align_self(input: &mut Parser, _: &Cx) -> Res<Align> {
    if let Some(a) = anchor_center(input) {
        return Ok(a);
    }
    align(input, |a| !is_space(a) && !is_side(a))
}

pub(crate) fn gap(input: &mut Parser, cx: &Cx) -> Res<LengthPercentage> {
    if try_word(input, "normal") {
        return Ok(LengthPercentage::ZERO);
    }
    positive(input, cx)
}

fn track_breadth(input: &mut Parser, cx: &Cx) -> Res<TrackBreadth> {
    if let Some(b) = try_ident(input, |s| match () {
        _ if s.eq_ignore_ascii_case("auto") => Some(TrackBreadth::Auto),
        _ if s.eq_ignore_ascii_case("min-content") => Some(TrackBreadth::MinContent),
        _ if s.eq_ignore_ascii_case("max-content") => Some(TrackBreadth::MaxContent),
        _ => None,
    }) {
        return Ok(b);
    }
    let fr = input.try_parse(|i| match i.next() {
        Ok(Token::Dimension { value, unit, .. })
            if unit.eq_ignore_ascii_case("fr") && *value >= 0.0 =>
        {
            Ok(finite(*value))
        }
        _ => Err(()),
    });
    if let Ok(v) = fr {
        return Ok(TrackBreadth::Fr(v));
    }
    positive(input, cx).map(TrackBreadth::Length)
}

pub(crate) fn track_size(input: &mut Parser, cx: &Cx) -> Res<TrackSize> {
    if input
        .try_parse(|i| i.expect_function_matching("minmax"))
        .is_ok()
    {
        return input.parse_nested_block(|i| {
            let min = track_breadth(i, cx)?;
            i.expect_comma()?;
            let max = track_breadth(i, cx)?;
            if matches!(min, TrackBreadth::Fr(_)) {
                err()
            } else {
                Ok(TrackSize::MinMax(min, max))
            }
        });
    }
    if input
        .try_parse(|i| i.expect_function_matching("fit-content"))
        .is_ok()
    {
        return input.parse_nested_block(|i| positive(i, cx).map(TrackSize::FitContent));
    }
    track_breadth(input, cx).map(TrackSize::Breadth)
}

/// A name for lines: not `span` or `auto`, which mean something else there.
fn line_name(input: &mut Parser) -> Res<Rc<str>> {
    let name = custom_ident(input)?;
    match name.eq_ignore_ascii_case("span") || name.eq_ignore_ascii_case("auto") {
        true => err(),
        false => Ok(name),
    }
}

/// A line has no more names than this: `repeat()` copies them, and each is
/// compared with all others.
const MAX_LINE_NAMES: usize = 500;

pub(crate) fn line_names(input: &mut Parser) -> Res<Rc<[Rc<str>]>> {
    input.expect_square_bracket_block()?;
    input.parse_nested_block(|i| {
        let mut names: Vec<Rc<str>> = Vec::new();
        while !i.is_exhausted() {
            let name = line_name(i)?;
            if names.len() < MAX_LINE_NAMES {
                names.push(name);
            }
        }
        Ok(names.into())
    })
}

fn track_items(input: &mut Parser, cx: &Cx, nested: bool) -> Res<List<GridTrack>> {
    let mut v = Vec::new();
    let mut any = false;
    loop {
        if let Ok(names) = input.try_parse(line_names) {
            if matches!(v.last(), Some(GridTrack::LineNames(_))) {
                return err();
            }
            v.push(GridTrack::LineNames(names));
        } else if !nested
            && input
                .try_parse(|i| i.expect_function_matching("repeat"))
                .is_ok()
        {
            any = true;
            v.push(input.parse_nested_block(|i| {
                let count = if try_word(i, "auto-fill") {
                    GridRepeat::AutoFill
                } else if try_word(i, "auto-fit") {
                    GridRepeat::AutoFit
                } else {
                    match integer(i, cx)? {
                        n if n > 0 => GridRepeat::Count(n.min(10_000) as u16),
                        _ => return err(),
                    }
                };
                i.expect_comma()?;
                Ok(GridTrack::Repeat(count, track_items(i, cx, true)?))
            })?);
        } else if let Ok(t) = input.try_parse(|i| track_size(i, cx)) {
            any = true;
            v.push(GridTrack::Size(t));
        } else {
            break;
        }
    }
    // Next to a repetition that fills the grid, all sizes are known without
    // content.
    let is_auto = |t: &&GridTrack| {
        matches!(
            t,
            GridTrack::Repeat(GridRepeat::AutoFill | GridRepeat::AutoFit, _)
        )
    };
    match v.iter().filter(is_auto).count() {
        _ if !any => err(),
        0 => Ok(v.into()),
        1 if v.iter().all(|t| is_auto(&t) || is_known(t)) => Ok(v.into()),
        _ => err(),
    }
}

/// `<fixed-size>`, or a repetition of them.
fn is_known(track: &GridTrack) -> bool {
    use TrackBreadth::Length;
    match track {
        GridTrack::Size(TrackSize::Breadth(b)) => matches!(b, Length(_)),
        GridTrack::Size(TrackSize::MinMax(a, b)) => {
            matches!(a, Length(_)) || matches!(b, Length(_))
        }
        GridTrack::Size(TrackSize::FitContent(_)) => false,
        GridTrack::Repeat(_, inner) => inner.iter().all(is_known),
        _ => true,
    }
}

/// What follows `subgrid`: `[ <line-names> | repeat(n | auto-fill, <line-names>+) ]*`.
fn subgrid_lines(input: &mut Parser, cx: &Cx) -> Res<List<GridTrack>> {
    let mut v = vec![GridTrack::Subgrid];
    let mut filled = false;
    loop {
        if let Ok(names) = input.try_parse(line_names) {
            v.push(GridTrack::LineNames(names));
        } else if input
            .try_parse(|i| i.expect_function_matching("repeat"))
            .is_ok()
        {
            v.push(input.parse_nested_block(|i| {
                let count = if !filled && try_word(i, "auto-fill") {
                    filled = true;
                    GridRepeat::AutoFill
                } else {
                    match integer(i, cx)? {
                        n if n > 0 => GridRepeat::Count(n.min(10_000) as u16),
                        _ => return err(),
                    }
                };
                i.expect_comma()?;
                let mut names = vec![GridTrack::LineNames(line_names(i)?)];
                while let Ok(n) = i.try_parse(line_names) {
                    names.push(GridTrack::LineNames(n));
                }
                Ok(GridTrack::Repeat(count, names.into()))
            })?);
        } else {
            return Ok(v.into());
        }
    }
}

pub(crate) fn grid_template(input: &mut Parser, cx: &Cx) -> Res<List<GridTrack>> {
    if try_word(input, "none") {
        return Ok(List::EMPTY);
    }
    if try_word(input, "subgrid") {
        return subgrid_lines(input, cx);
    }
    track_items(input, cx, false)
}

pub(crate) fn grid_auto_tracks(input: &mut Parser, cx: &Cx) -> Res<List<TrackSize>> {
    let mut v = vec![track_size(input, cx)?];
    while let Ok(t) = input.try_parse(|i| track_size(i, cx)) {
        v.push(t);
    }
    // `auto` is the initial value.
    Ok(
        if matches!(v[..], [TrackSize::Breadth(TrackBreadth::Auto)]) {
            List::EMPTY
        } else {
            v.into()
        },
    )
}

pub(crate) fn grid_auto_flow(input: &mut Parser, _: &Cx) -> Res<GridAutoFlow> {
    let (mut column, mut dense) = (None, false);
    loop {
        match () {
            _ if column.is_none() && try_word(input, "row") => column = Some(false),
            _ if column.is_none() && try_word(input, "column") => column = Some(true),
            _ if !dense && try_word(input, "dense") => dense = true,
            _ => break,
        }
    }
    if column.is_none() && !dense {
        return err();
    }
    Ok(GridAutoFlow {
        column: column.unwrap_or(false),
        dense,
    })
}

/// `nowrap | [ wrap | wrap-reverse ] || balance`.
pub(crate) fn flex_wrap(input: &mut Parser, _: &Cx) -> Res<FlexWrap> {
    let word = |i: &mut Parser| {
        try_ident(i, |s| match FlexWrap::from_keyword(s) {
            Some(FlexWrap::BalanceReverse) => None,
            v => v,
        })
    };
    let Some(first) = word(input) else {
        return err();
    };
    if first == FlexWrap::Nowrap {
        return Ok(first);
    }
    let state = input.state();
    Ok(match (first, word(input)) {
        (FlexWrap::Balance, Some(FlexWrap::Wrap)) | (FlexWrap::Wrap, Some(FlexWrap::Balance)) => {
            FlexWrap::Balance
        }
        (FlexWrap::Balance, Some(FlexWrap::WrapReverse))
        | (FlexWrap::WrapReverse, Some(FlexWrap::Balance)) => FlexWrap::BalanceReverse,
        _ => {
            input.reset(&state);
            first
        }
    })
}

/// `normal | [ row | column ] [ fill-reverse || track-reverse ]?`.
pub(crate) fn grid_lanes_direction(input: &mut Parser, _: &Cx) -> Res<GridLanesDirection> {
    let mut out = GridLanesDirection::default();
    if try_word(input, "normal") {
        return Ok(out);
    }
    out.rows = match () {
        _ if try_word(input, "row") => Some(true),
        _ if try_word(input, "column") => Some(false),
        _ => return err(),
    };
    loop {
        if !out.fill_reverse && try_word(input, "fill-reverse") {
            out.fill_reverse = true;
        } else if !out.track_reverse && try_word(input, "track-reverse") {
            out.track_reverse = true;
        } else {
            return Ok(out);
        }
    }
}

pub(crate) fn fit_tolerance(input: &mut Parser, cx: &Cx) -> Res<FitTolerance> {
    if try_word(input, "normal") {
        return Ok(FitTolerance::Normal);
    }
    if try_word(input, "infinite") {
        return Ok(FitTolerance::Infinite);
    }
    positive(input, cx).map(FitTolerance::Length)
}

/// The names and the runs of dots, which need no space around them.
fn area_cells(row: &str) -> Res<Vec<&str>> {
    let mut out = Vec::new();
    for word in row.split_ascii_whitespace() {
        let mut rest = word;
        while let Some(first) = rest.chars().next() {
            let kind = |c: char| match c {
                '.' => 0,
                '-' | '_' | '0'..='9' | 'a'..='z' | 'A'..='Z' => 1,
                c if !c.is_ascii() => 1,
                _ => 2,
            };
            if kind(first) == 2 {
                return err();
            }
            let end = rest.find(|c| kind(c) != kind(first));
            let (cell, more) = rest.split_at(end.unwrap_or(rest.len()));
            out.push(cell);
            rest = more;
        }
    }
    Ok(out)
}

/// Builds the areas from one string per row.
pub(crate) fn areas_from_rows(rows: &[String]) -> Res<Rc<GridAreas>> {
    let mut areas: Vec<GridArea> = Vec::new();
    // Where the area of each name is.
    let mut known: HashMap<&str, usize> = HashMap::new();
    let mut counts: Vec<u32> = Vec::new();
    let mut columns = 0;
    for (r, row) in rows.iter().enumerate() {
        let cells = area_cells(row)?;
        if cells.is_empty() || (r > 0 && cells.len() != columns) {
            return err();
        }
        columns = cells.len();
        for (c, name) in cells.iter().enumerate() {
            if name.bytes().all(|b| b == b'.') {
                continue;
            }
            let (r, c) = (r as u32 + 1, c as u32 + 1);
            match known.get(name) {
                Some(&i) => {
                    counts[i] += 1;
                    let a = &mut areas[i];
                    a.row_end = r + 1;
                    a.column_end = a.column_end.max(c + 1);
                    a.column_start = a.column_start.min(c);
                }
                None => {
                    known.insert(*name, areas.len());
                    counts.push(1);
                    areas.push(GridArea {
                        name: (*name).into(),
                        row_start: r,
                        row_end: r + 1,
                        column_start: c,
                        column_end: c + 1,
                    });
                }
            }
        }
    }
    // Every area must be a filled rectangle.
    let rectangular = areas
        .iter()
        .zip(&counts)
        .all(|(a, &n)| (a.row_end - a.row_start) * (a.column_end - a.column_start) == n);
    if rows.is_empty() || !rectangular {
        return err();
    }
    Ok(Rc::new(GridAreas {
        rows: rows.len() as u32,
        columns: columns as u32,
        areas,
    }))
}

pub(crate) fn grid_areas(input: &mut Parser, _: &Cx) -> Res<Option<Rc<GridAreas>>> {
    if try_word(input, "none") {
        return Ok(None);
    }
    let mut rows = Vec::new();
    while let Ok(s) = input.try_parse(|i| i.expect_string_cloned()) {
        rows.push(s.to_string());
        if rows.len() > 1000 {
            return err();
        }
    }
    areas_from_rows(&rows).map(Some)
}

pub(crate) fn grid_line(input: &mut Parser, cx: &Cx) -> Res<GridLine> {
    if try_word(input, "auto") {
        return Ok(GridLine::Auto);
    }
    let mut span = false;
    let mut name = None;
    let mut n = None;
    loop {
        // First or last.
        let late = name.is_some() || n.is_some();
        if !span && try_word(input, "span") {
            span = true;
            if late {
                break;
            }
        } else if name.is_none()
            && input.try_parse(line_name).is_ok_and(|s| {
                name = Some(s);
                true
            })
            || n.is_none()
                && input.try_parse(|i| integer(i, cx)).is_ok_and(|v| {
                    n = Some(v.clamp(-10_000, 10_000));
                    true
                })
        {
        } else {
            break;
        }
    }
    match (span, name, n) {
        (_, _, Some(0)) => err(),
        (true, _, Some(n)) if n < 0 => err(),
        (true, None, None) | (false, None, None) => err(),
        (true, None, Some(n)) => Ok(GridLine::Span(n as u32)),
        (true, Some(s), n) => Ok(GridLine::SpanNamed(s, n.unwrap_or(1) as u32)),
        (false, None, Some(n)) => Ok(GridLine::Line(n)),
        (false, Some(s), n) => Ok(GridLine::Named(s, n.unwrap_or(0))),
    }
}

/// White space as CSS has it: no vertical tab and nothing of Unicode.
pub(crate) trait Blanks {
    fn css_trim(&self) -> &str;
    fn css_trim_start(&self) -> &str;
}

const BLANKS: [char; 5] = [' ', '\t', '\n', '\r', '\u{c}'];

impl Blanks for str {
    fn css_trim(&self) -> &str {
        self.trim_matches(BLANKS)
    }

    fn css_trim_start(&self) -> &str {
        self.trim_start_matches(BLANKS)
    }
}

#[cfg(test)]
mod area_tests {
    use super::*;

    fn areas(rows: &[&str]) -> Option<Rc<GridAreas>> {
        let rows: Vec<String> = rows.iter().map(|r| r.to_string()).collect();
        areas_from_rows(&rows).ok()
    }

    #[test]
    fn areas_are_rectangles() {
        let a = areas(&["a a . b", "a a ... b", ". c . b"]).unwrap();
        assert_eq!((a.rows, a.columns), (3, 4));
        let all: Vec<_> = (a.areas.iter())
            .map(|a| {
                (
                    &*a.name,
                    a.row_start,
                    a.row_end,
                    a.column_start,
                    a.column_end,
                )
            })
            .collect();
        assert_eq!(
            all,
            [("a", 1, 3, 1, 3), ("b", 1, 4, 4, 5), ("c", 3, 4, 2, 3)]
        );
        for wrong in [
            &["a a", "a ."][..],
            &["a b a"],
            &["a", "b", "a"],
            &["a .", ". a"],
            &["a b", "a"],
            &["a", ""],
            &["a !"],
            &[],
        ] {
            assert!(areas(wrong).is_none(), "{wrong:?}");
        }
    }

    /// Names are not searched one by one.
    #[test]
    fn very_many_areas() {
        let row: String = (0..200_000).map(|i| format!("a{i} ")).collect();
        let a = areas(&[&row, &row]).unwrap();
        assert_eq!(a.areas.len(), 200_000);
        assert_eq!(
            (a.areas[199_999].row_end, a.areas[199_999].column_start),
            (3, 200_000)
        );
    }
}
