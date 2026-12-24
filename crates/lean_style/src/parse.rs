//! Parsers for value types. Every parser produces computed values directly,
//! using the lengths in [`Cx`]. A value that read something element-specific
//! (font size, viewport, inherited weight, ...) marks the context as
//! `dependent`; such declarations are kept as text and parsed again for each
//! distinct style (see `declarations::Late`).

use std::cell::Cell;
use std::rc::Rc;

use cssparser::color::{parse_hash_color, parse_named_color};
use cssparser::{ParseError, Parser, Token};
use url::Url;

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
    /// The height of a line of the element and of the root element, in px.
    pub line: (f32, f32),
    pub viewport: (f32, f32),
    /// What `cqw` and `cqh` are a hundredth of.
    pub container: (f32, f32),
    /// The `medium` font size.
    pub medium: f32,
    pub parent: &'a TextStyle,
    pub dark: bool,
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
    /// What the names in a relative colour stand for.
    pub channels: Cell<Option<Channels>>,
    /// A colour was written in another way than those of old, so that it
    /// changes through Oklab.
    pub modern: Cell<bool>,
    /// Quirk: unitless numbers are px for the property being parsed.
    pub unitless: Cell<bool>,
    /// In calculations, dimensions are angles.
    pub angles: Cell<bool>,
}

/// Lengths beyond this are clamped; keeps layout arithmetic finite.
const MAX_LENGTH: f32 = 1e7;
const MAX_CALC_TERMS: usize = 256;

pub(crate) fn finite(v: f32) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(-MAX_LENGTH, MAX_LENGTH)
    }
}

/// The origin colour of a relative one: its channels by name, then its alpha.
#[derive(Clone, Copy)]
pub(crate) struct Channels {
    names: [&'static str; 3],
    values: [f32; 3],
    alpha: f32,
}

impl<'a> Cx<'a> {
    /// The number a channel name stands for.
    fn channel(&self, name: &str) -> Option<f32> {
        let c = self.channels.get()?;
        if name.eq_ignore_ascii_case("alpha") {
            return Some(c.alpha);
        }
        let i = c.names.iter().position(|n| name.eq_ignore_ascii_case(n))?;
        Some(finite(c.values[i]))
    }

    /// A context for validating declarations before any element is known.
    pub fn probe(env: &'a Env, parent: &'a TextStyle) -> Self {
        Cx {
            env,
            em: 16.0,
            zero: (0.5, 0.5),
            rem: 16.0,
            line: (19.2, 19.2),
            viewport: (1280.0, 720.0),
            container: (1280.0, 720.0),
            medium: 16.0,
            parent,
            dark: false,
            body_color: None,
            vertical: false,
            dependent: Cell::new(false),
            measures: Cell::new(false),
            sees_viewport: Cell::new(false),
            size_keyword: Cell::new(false),
            size_relative: Cell::new(false),
            channels: Cell::new(None),
            modern: Cell::new(false),
            unitless: Cell::new(false),
            angles: Cell::new(false),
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
            body_color: self.body_color,
            vertical: self.vertical,
            ..Cx::probe(self.env, self.parent)
        }
    }

    pub fn em(&self) -> f32 {
        self.dependent.set(true);
        self.size_relative.set(true);
        self.em
    }

    pub fn length(&self, v: f32, unit: &str) -> Option<f32> {
        let (mut vw, mut vh) = self.viewport;
        let dep = |x: f32| {
            self.dependent.set(true);
            x
        };
        let u = |s: &str| unit.eq_ignore_ascii_case(s);
        let factor = if u("px") {
            1.0
        } else if u("em") {
            self.em()
        } else if u("rem") {
            dep(self.rem)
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
            self.size_relative.set(true);
            dep(self.line.0)
        } else if u("rex") || u("rch") {
            dep(self.rem) * 0.5
        } else if u("rlh") {
            dep(self.line.1)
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
    font_variant_position: FontVariantPosition, font_variant_emoji: FontVariantEmoji, font_smoothing: FontSmoothing,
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
    continue_: Continue, box_orient: BoxOrient,  flex_direction: FlexDirection, grid_lanes_pack: GridLanesPack,
    object_fit: ObjectFit, repeat_mode: RepeatMode,
    background_attachment: BackgroundAttachment, background_box: BackgroundBox,
}

pub(crate) fn appearance(input: &mut Parser, _: &Cx) -> Res<Appearance> {
    ident(input, |s| {
        Some(Appearance::from_keyword(s).unwrap_or(Appearance::Auto))
    })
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
        input.expect_url()?;
        if input.try_parse(|i| number(i, cx)).is_ok() {
            number(input, cx)?;
        }
        input.expect_comma()?;
    }
}

// ----- numbers and calc() -----

enum Calc {
    Num(f32),
    Len(CalcNode),
}

fn linear(px: f32, percent: f32) -> CalcNode {
    CalcNode::Linear { px, percent }
}

pub(crate) fn scale(n: CalcNode, f: f32) -> CalcNode {
    match n {
        CalcNode::Linear { px, percent } => linear(finite(px * f), finite(percent * f)),
        CalcNode::Scale(g, inner) => CalcNode::Scale(finite(f * g), inner),
        n => CalcNode::Scale(f, Box::new(n)),
    }
}

fn add(a: Calc, b: Calc) -> Res<Calc> {
    Ok(match (a, b) {
        (Calc::Num(a), Calc::Num(b)) => Calc::Num(finite(a + b)),
        (Calc::Len(a), Calc::Len(b)) => Calc::Len(match (a, b) {
            (
                CalcNode::Linear { px, percent },
                CalcNode::Linear {
                    px: p2,
                    percent: q2,
                },
            ) => linear(finite(px + p2), finite(percent + q2)),
            (CalcNode::Sum(mut v), b) if v.len() < MAX_CALC_TERMS => {
                v.push(b);
                CalcNode::Sum(v)
            }
            (a, b) => CalcNode::Sum(vec![a, b]),
        }),
        _ => return err(),
    })
}

fn calc_sum(input: &mut Parser, cx: &Cx) -> Res<Calc> {
    let mut acc = calc_product(input, cx)?;
    let mut terms = 0;
    loop {
        let sign = match input.try_parse(|i| match i.next() {
            Ok(Token::Delim('+')) => Ok(1.0),
            Ok(Token::Delim('-')) => Ok(-1.0),
            _ => Err(()),
        }) {
            Ok(s) => s,
            Err(()) => return Ok(acc),
        };
        // Bounds the nesting of the tree as well as its size.
        terms += 1;
        if terms > MAX_CALC_TERMS {
            return err();
        }
        let term = match calc_product(input, cx)? {
            Calc::Num(n) => Calc::Num(sign * n),
            Calc::Len(n) if sign < 0.0 => Calc::Len(scale(n, -1.0)),
            t => t,
        };
        acc = add(acc, term)?;
    }
}

fn calc_product(input: &mut Parser, cx: &Cx) -> Res<Calc> {
    let mut acc = calc_value(input, cx)?;
    loop {
        let mul = match input.try_parse(|i| match i.next() {
            Ok(Token::Delim('*')) => Ok(true),
            Ok(Token::Delim('/')) => Ok(false),
            _ => Err(()),
        }) {
            Ok(m) => m,
            Err(()) => return Ok(acc),
        };
        let rhs = calc_value(input, cx)?;
        acc = match (acc, rhs, mul) {
            (Calc::Num(a), Calc::Num(b), true) => Calc::Num(finite(a * b)),
            (Calc::Num(a), Calc::Num(b), false) => Calc::Num(finite(a / b)),
            (Calc::Len(a), Calc::Num(b), true) | (Calc::Num(b), Calc::Len(a), true) => {
                Calc::Len(scale(a, b))
            }
            (Calc::Len(a), Calc::Num(b), false) => Calc::Len(scale(a, finite(1.0 / b))),
            _ => return err(),
        };
    }
}

fn calc_value(input: &mut Parser, cx: &Cx) -> Res<Calc> {
    match input.next()?.clone() {
        Token::Number { value, .. } => Ok(Calc::Num(finite(value))),
        Token::Percentage { unit_value, .. } => Ok(Calc::Len(linear(0.0, finite(unit_value)))),
        Token::Dimension { value, unit, .. } => {
            let own = match cx.angles.get() {
                true => degrees(value, &unit),
                false => cx.length(value, &unit),
            };
            match own {
                Some(v) => Ok(Calc::Len(linear(v, 0.0))),
                None => err(),
            }
        }
        Token::ParenthesisBlock => input.parse_nested_block(|i| calc_sum(i, cx)),
        Token::Function(name) => calc_function(&name, input, cx),
        Token::Ident(name) => match () {
            _ if name.eq_ignore_ascii_case("pi") => Ok(Calc::Num(std::f32::consts::PI)),
            _ if name.eq_ignore_ascii_case("e") => Ok(Calc::Num(std::f32::consts::E)),
            _ if name.eq_ignore_ascii_case("infinity") => Ok(Calc::Num(MAX_LENGTH)),
            _ if name.eq_ignore_ascii_case("-infinity") => Ok(Calc::Num(-MAX_LENGTH)),
            _ => cx
                .channel(&name)
                .map(Calc::Num)
                .ok_or_else(|| ParseError::custom(())),
        },
        _ => err(),
    }
}

/// `calc()`, `min()`, `max()`, `clamp()`; the function token was consumed.
fn calc_function(name: &str, input: &mut Parser, cx: &Cx) -> Res<Calc> {
    let is = |s: &str| name.eq_ignore_ascii_case(s);
    if is("calc") || is("-webkit-calc") || is("-moz-calc") {
        return input.parse_nested_block(|i| calc_sum(i, cx));
    }
    if !(is("min") || is("max") || is("clamp")) {
        return input.parse_nested_block(|i| math_function(name, i, cx));
    }
    let mut args = input.parse_nested_block(|i| i.parse_comma_separated(|i| calc_sum(i, cx)))?;
    if args.len() > MAX_CALC_TERMS {
        return err();
    }
    if is("clamp") {
        // clamp(lo, v, hi) = max(lo, min(v, hi))
        if args.len() != 3 {
            return err();
        }
        let hi = args.pop();
        let v = args.pop();
        let inner = extreme(v.into_iter().chain(hi).collect(), true)?;
        args.push(inner);
        return extreme(args, false);
    }
    extreme(args, is("min"))
}

/// The math functions that need the values of their arguments right away. With
/// percentages, which are only known in layout, they are not supported.
fn math_function(name: &str, input: &mut Parser, cx: &Cx) -> Res<Calc> {
    let is = |s: &str| name.eq_ignore_ascii_case(s);
    if is("sin") || is("cos") || is("tan") {
        let radians = match with_angles(cx, true, || calc_sum(input, cx))? {
            Calc::Num(n) => n,
            Calc::Len(CalcNode::Linear { px, percent: 0.0 }) => px.to_radians(),
            _ => return err(),
        };
        return Ok(Calc::Num(finite(match () {
            _ if is("sin") => radians.sin(),
            _ if is("cos") => radians.cos(),
            _ => radians.tan(),
        })));
    }
    if is("sign") {
        // Of a value of any type.
        for angles in [cx.angles.get(), !cx.angles.get()] {
            let one = |i: &mut Parser| match with_angles(cx, angles, || calc_sum(i, cx))? {
                Calc::Num(n)
                | Calc::Len(CalcNode::Linear {
                    px: n,
                    percent: 0.0,
                }) => {
                    i.expect_exhausted()?;
                    Ok(if n == 0.0 { 0.0 } else { n.signum() })
                }
                _ => err(),
            };
            if let Ok(n) = input.try_parse(one) {
                return Ok(Calc::Num(n));
            }
        }
        return err();
    }
    let arc = is("asin") || is("acos") || is("atan");
    if (arc || is("atan2")) && !cx.angles.get() {
        return err();
    }
    let mut strategy = "nearest";
    if is("round") {
        for s in ["nearest", "up", "down", "to-zero"] {
            if try_word(input, s) {
                strategy = s;
                input.expect_comma()?;
                break;
            }
        }
    }
    let args = input.parse_comma_separated(|i| calc_sum(i, cx))?;
    let lengths = matches!(args.first(), Some(Calc::Len(_)));
    let mut v = Vec::with_capacity(args.len().min(8));
    for a in args {
        v.push(match a {
            Calc::Num(n) if !lengths => n,
            Calc::Len(CalcNode::Linear { px, percent: 0.0 }) if lengths => px,
            _ => return err(),
        });
    }
    let same = |n: f32| match lengths {
        true => Calc::Len(linear(finite(n), 0.0)),
        false => Calc::Num(finite(n)),
    };
    let number = |n: f32| match lengths {
        true => err(),
        false => Ok(Calc::Num(finite(n))),
    };
    let turned = |radians: f32| Ok(Calc::Len(linear(finite(radians.to_degrees()), 0.0)));
    match v[..] {
        [a] if is("abs") => Ok(same(a.abs())),
        [a] if is("asin") && !lengths => turned(a.asin()),
        [a] if is("acos") && !lengths => turned(a.acos()),
        [a] if is("atan") && !lengths => turned(a.atan()),
        [a, b] if is("atan2") => turned(a.atan2(b)),
        [a] if is("sqrt") => number(a.sqrt()),
        [a] if is("exp") => number(a.exp()),
        [a] if is("log") => number(a.ln()),
        [a, b] if is("log") => number(a.ln() / b.ln()),
        [a, b] if is("pow") => number(a.powf(b)),
        [a, b] if is("rem") => Ok(same(a % b)),
        [a, b] if is("mod") => Ok(same(a - b * (a / b).floor())),
        [a] if is("round") && !lengths => Ok(same(round_to(a, 1.0, strategy))),
        [a, b] if is("round") => Ok(same(round_to(a, b, strategy))),
        [_, ..] if is("hypot") => Ok(same(v.iter().map(|a| a * a).sum::<f32>().sqrt())),
        _ => err(),
    }
}

fn round_to(a: f32, step: f32, strategy: &str) -> f32 {
    let step = step.abs();
    let n = a / step;
    step * match strategy {
        "up" => n.ceil(),
        "down" => n.floor(),
        "to-zero" => n.trunc(),
        // Halves go up, also below zero.
        _ => (n + 0.5).floor(),
    }
}

fn extreme(args: Vec<Calc>, min: bool) -> Res<Calc> {
    let pick = |a: f32, b: f32| if min { a.min(b) } else { a.max(b) };
    let mut nums = Vec::new();
    let mut nodes = Vec::new();
    for a in args {
        match a {
            Calc::Num(n) => nums.push(n),
            Calc::Len(n) => nodes.push(n),
        }
    }
    if nodes.is_empty() {
        return nums
            .into_iter()
            .reduce(pick)
            .map(Calc::Num)
            .map_or_else(err, Ok);
    }
    if !nums.is_empty() {
        return err();
    }
    let px: Option<Vec<f32>> = nodes
        .iter()
        .map(|n| match n {
            CalcNode::Linear { px, percent } if *percent == 0.0 => Some(*px),
            _ => None,
        })
        .collect();
    Ok(Calc::Len(
        match px.and_then(|v| v.into_iter().reduce(pick)) {
            Some(px) => linear(px, 0.0),
            None if min => CalcNode::Min(nodes),
            None => CalcNode::Max(nodes),
        },
    ))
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
        Token::Function(name) => match calc_function(&name, input, cx)? {
            Calc::Len(n) => Ok(to_lp(n)),
            Calc::Num(_) => err(),
        },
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

pub(crate) fn number(input: &mut Parser, cx: &Cx) -> Res<f32> {
    match input.next()?.clone() {
        Token::Ident(name) => cx.channel(&name).ok_or_else(|| ParseError::custom(())),
        Token::Number { value, .. } => Ok(finite(value)),
        Token::Function(name) => match calc_function(&name, input, cx)? {
            Calc::Num(n) => Ok(n),
            Calc::Len(_) => err(),
        },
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
        Token::Function(name) => match calc_function(&name, input, cx)? {
            Calc::Num(n) => Ok(n.round() as i32),
            Calc::Len(_) => err(),
        },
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
        .or_else(|_| match length_percentage(input, cx)? {
            LengthPercentage::Percent(v) => Ok(v),
            _ => err(),
        })
}

pub(crate) fn opacity(input: &mut Parser, cx: &Cx) -> Res<f32> {
    Ok(fraction(input, cx)?.clamp(0.0, 1.0))
}

/// An angle in degrees.
pub(crate) fn angle(input: &mut Parser, cx: &Cx) -> Res<f32> {
    match input.next()?.clone() {
        Token::Number { value, .. } if value == 0.0 => Ok(0.0),
        Token::Dimension { value, unit, .. } => match degrees(value, &unit) {
            Some(v) => Ok(v),
            None => err(),
        },
        Token::Function(name) => match with_angles(cx, true, || calc_function(&name, input, cx))? {
            Calc::Len(CalcNode::Linear { px, percent: 0.0 }) => Ok(px),
            _ => err(),
        },
        _ => err(),
    }
}

fn degrees(value: f32, unit: &str) -> Option<f32> {
    Some(finite(match () {
        _ if unit.eq_ignore_ascii_case("deg") => value,
        _ if unit.eq_ignore_ascii_case("grad") => value * 0.9,
        _ if unit.eq_ignore_ascii_case("rad") => value.to_degrees(),
        _ if unit.eq_ignore_ascii_case("turn") => value * 360.0,
        _ => return None,
    }))
}

/// Runs something with dimensions in calculations being angles or lengths.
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

/// A length, or `fit-content()` or `stretch()` with one.
fn length_size(input: &mut Parser, cx: &Cx) -> Res<Size> {
    let function = |i: &mut Parser| -> Res<Within> {
        let name = i.expect_function()?;
        match () {
            _ if name.eq_ignore_ascii_case("fit-content") => Ok(Within::FitContent),
            _ if name.eq_ignore_ascii_case("stretch") => Ok(Within::Stretch),
            _ => err(),
        }
    };
    if let Ok(f) = input.try_parse(function) {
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
    length_size(input, cx)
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
    length_size(input, cx)
}

pub(crate) fn flex_basis(input: &mut Parser, cx: &Cx) -> Res<FlexBasis> {
    if let Some(b) = try_ident(input, |s| match () {
        _ if s.eq_ignore_ascii_case("auto") => Some(FlexBasis::Auto),
        _ if s.eq_ignore_ascii_case("content") => Some(FlexBasis::Content),
        _ => intrinsic(s).map(|s| FlexBasis::Size(Rc::new(s))),
    }) {
        return Ok(b);
    }
    Ok(match length_size(input, cx)? {
        s if s.within().is_some() => FlexBasis::Size(Rc::new(s)),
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
            Ok(cx.parent.color)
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
        BackgroundImage::Url(u) => Ok(Some(u)),
        _ => Ok(None),
    }
}

pub(crate) fn list_image(input: &mut Parser, cx: &Cx) -> Res<Option<ThinStr>> {
    Ok(url_or_none(input, cx)?.map(|u| (&*u).into()))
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

// ----- colours -----

pub(crate) fn color(input: &mut Parser, cx: &Cx) -> Res<Color> {
    let start = input.position();
    let token = input.next()?.clone();
    match &token {
        Token::Hash(h) | Token::IDHash(h) => return hash_color(h),
        Token::Ident(name) => {
            if let Some(c) = named_color(name) {
                return Ok(c);
            }
        }
        Token::Function(name) => {
            let name = name.clone();
            return input.parse_nested_block(|i| color_function(&name, i, cx));
        }
        _ => {}
    }
    // Quirk: `color: ff6600`.
    if cx.unitless.get() {
        let text = input.slice_from(start).trim();
        if matches!(text.len(), 3 | 6) {
            return hash_color(text);
        }
    }
    err()
}

fn hash_color(h: &str) -> Res<Color> {
    match parse_hash_color(h.as_bytes()) {
        Ok((r, g, b, a)) => Ok(Color::Rgba(Rgba {
            r,
            g,
            b,
            a: unit_to_u8(a),
        })),
        Err(()) => err(),
    }
}

fn named_color(name: &str) -> Option<Color> {
    let is = |k: &str| name.eq_ignore_ascii_case(k);
    if is("currentcolor") {
        return Some(Color::Current);
    }
    if is("transparent") {
        return Some(Color::TRANSPARENT);
    }
    if let Ok((r, g, b)) = parse_named_color(name) {
        return Some(Color::Rgba(Rgba::rgb(r, g, b)));
    }
    const SYSTEM: [(&str, u32); 18] = [
        ("-webkit-focus-ring-color", 0x005fcc),
        ("canvas", 0xffffff),
        ("canvastext", 0x000000),
        ("linktext", 0x0000ee),
        ("visitedtext", 0x551a8b),
        ("activetext", 0xff0000),
        ("buttonface", 0xefefef),
        ("buttontext", 0x000000),
        ("buttonborder", 0x000000),
        ("field", 0xffffff),
        ("fieldtext", 0x000000),
        ("highlight", 0xb5d5ff),
        ("highlighttext", 0x000000),
        ("selecteditem", 0x0066cc),
        ("selecteditemtext", 0xffffff),
        ("mark", 0xffff00),
        ("marktext", 0x000000),
        ("graytext", 0x808080),
    ];
    let v = SYSTEM.iter().find(|(k, _)| is(k))?.1;
    Some(Color::Rgba(Rgba::rgb(
        (v >> 16) as u8,
        (v >> 8) as u8,
        v as u8,
    )))
}

fn unit_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// A colour to mix in Oklab.
pub(crate) fn to_oklab(c: Rgba) -> [f32; 3] {
    let unit = [c.r, c.g, c.b].map(|v| f32::from(v) / 255.0);
    MixSpace::Oklab.components(unit).0
}

/// The colour for components in Oklab.
pub(crate) fn from_oklab(c: [f32; 3], alpha: f32) -> Rgba {
    match rgba(MixSpace::Oklab.to_rgb(c), alpha) {
        Color::Rgba(c) => c,
        Color::Current => Rgba::TRANSPARENT,
    }
}

fn rgba(c: [f32; 3], alpha: f32) -> Color {
    Color::Rgba(Rgba {
        r: unit_to_u8(c[0]),
        g: unit_to_u8(c[1]),
        b: unit_to_u8(c[2]),
        a: unit_to_u8(alpha),
    })
}

/// A colour channel: a number, a percentage of `full`, or `none`.
fn channel(input: &mut Parser, cx: &Cx, full: f32) -> Res<f32> {
    if try_word(input, "none") {
        return Ok(0.0);
    }
    if let Ok(p) = input.try_parse(|i| i.expect_percentage()) {
        return Ok(finite(p * full));
    }
    number(input, cx)
}

fn hue(input: &mut Parser, cx: &Cx) -> Res<f32> {
    if try_word(input, "none") {
        return Ok(0.0);
    }
    input
        .try_parse(|i| angle(i, cx))
        .or_else(|_: ParseError<()>| number(input, cx))
}

fn alpha(input: &mut Parser, cx: &Cx) -> Res<f32> {
    if input.is_exhausted() {
        return Ok(cx.channels.get().map_or(1.0, |c| c.alpha));
    }
    match input.next()? {
        Token::Comma | Token::Delim('/') => {}
        _ => return err(),
    }
    channel(input, cx, 1.0).map(|a| a.clamp(0.0, 1.0))
}

/// The channels of a colour in the units that the function `name` takes; `i`
/// is after the colour.
fn channels(name: &str, c: Rgba, i: &mut Parser) -> Res<Channels> {
    let is = |k: &str| name.eq_ignore_ascii_case(k);
    let unit = [c.r, c.g, c.b].map(|v| f32::from(v) / 255.0);
    let of = |space: MixSpace| space.components(unit).0;
    let (names, values) = match () {
        _ if is("rgb") || is("rgba") => (["r", "g", "b"], unit.map(|v| v * 255.0)),
        _ if is("hsl") || is("hsla") => {
            let [h, s, l] = of(MixSpace::Hsl);
            (["h", "s", "l"], [h, s * 100.0, l * 100.0])
        }
        _ if is("hwb") => {
            let [h, w, b] = of(MixSpace::Hwb);
            (["h", "w", "b"], [h, w * 100.0, b * 100.0])
        }
        _ if is("alpha") => ([""; 3], unit),
        _ if is("lab") => (["l", "a", "b"], of(MixSpace::Lab)),
        _ if is("oklab") => (["l", "a", "b"], of(MixSpace::Oklab)),
        _ if is("lch") => (["l", "c", "h"], of(MixSpace::Lch)),
        _ if is("oklch") => (["l", "c", "h"], of(MixSpace::Oklch)),
        _ if is("color") => {
            let start = i.state();
            let space = i.expect_ident_cloned()?;
            i.reset(&start);
            let is = |k: &str| space.eq_ignore_ascii_case(k);
            let light = unit.map(ungamma);
            match () {
                _ if is("srgb-linear") => (["r", "g", "b"], light),
                _ if is("xyz") || is("xyz-d65") => (["x", "y", "z"], unmul(XYZ_D65_TO_RGB, light)),
                _ if is("xyz-d50") => (["x", "y", "z"], unmul(XYZ_D50_TO_RGB, light)),
                _ => match Wide::from_name(&space) {
                    Some(w) => (["r", "g", "b"], w.from_rgb(light)),
                    None => (["r", "g", "b"], unit),
                },
            }
        }
        _ => return err(),
    };
    let alpha = f32::from(c.a) / 255.0;
    Ok(Channels {
        names,
        values,
        alpha,
    })
}

fn color_function(name: &str, i: &mut Parser, cx: &Cx) -> Res<Color> {
    if !try_word(i, "from") {
        // Names of an outer colour mean nothing in here.
        let outer = cx.channels.take();
        let c = plain_color_function(name, i, cx);
        cx.channels.set(outer);
        return c;
    }
    let origin = match color(i, cx)? {
        Color::Rgba(c) => c,
        Color::Current => {
            cx.dependent.set(true);
            cx.parent.color
        }
    };
    let outer = cx.channels.replace(Some(channels(name, origin, i)?));
    let c = if name.eq_ignore_ascii_case("alpha") {
        cx.modern.set(true);
        if i.is_exhausted() {
            return err();
        }
        alpha(i, cx).map(|a| {
            Color::Rgba(Rgba {
                a: unit_to_u8(a),
                ..origin
            })
        })
    } else {
        plain_color_function(name, i, cx)
    };
    cx.channels.set(outer);
    c
}

/// Whether there is a comma after the first value.
fn commas(i: &mut Parser) -> bool {
    let state = i.state();
    let _ = i.next();
    let found = i.expect_comma().is_ok();
    i.reset(&state);
    found
}

fn plain_color_function(name: &str, i: &mut Parser, cx: &Cx) -> Res<Color> {
    let is = |k: &str| name.eq_ignore_ascii_case(k);
    let comma = |i: &mut Parser| {
        let _ = i.try_parse(|i| i.expect_comma());
    };
    if is("rgb") || is("rgba") {
        if commas(i) {
            // All of them are numbers or all are percentages.
            let state = i.state();
            let first = i.next()?.clone();
            i.reset(&state);
            let one = |i: &mut Parser| -> Res<f32> {
                match first {
                    Token::Percentage { .. } => Ok(finite(i.expect_percentage()? * 255.0)),
                    Token::Number { .. } => number(i, cx),
                    _ => channel(i, cx, 255.0),
                }
            };
            let r = one(i)?;
            i.expect_comma()?;
            let g = one(i)?;
            i.expect_comma()?;
            let b = one(i)?;
            return Ok(rgba([r / 255.0, g / 255.0, b / 255.0], alpha(i, cx)?));
        }
        let r = channel(i, cx, 255.0)?;
        comma(i);
        let g = channel(i, cx, 255.0)?;
        comma(i);
        let b = channel(i, cx, 255.0)?;
        return Ok(rgba([r / 255.0, g / 255.0, b / 255.0], alpha(i, cx)?));
    }
    if is("hsl") || is("hsla") || is("hwb") {
        let h = hue(i, cx)?;
        comma(i);
        let s = channel(i, cx, 100.0)? / 100.0;
        comma(i);
        let l = channel(i, cx, 100.0)? / 100.0;
        let a = alpha(i, cx)?;
        let c = if is("hwb") {
            hwb(h, s, l)
        } else {
            hsl(h, s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
        };
        return Ok(rgba(c, a));
    }
    if is("lab") || is("lch") || is("oklab") || is("oklch") {
        cx.modern.set(true);
        let ok = is("oklab") || is("oklch");
        let l = channel(i, cx, if ok { 1.0 } else { 100.0 })?;
        let (a, b) = if is("lch") || is("oklch") {
            let c = channel(i, cx, if ok { 0.4 } else { 150.0 })?.max(0.0);
            let (sin, cos) = hue(i, cx)?.to_radians().sin_cos();
            (c * cos, c * sin)
        } else {
            let full = if ok { 0.4 } else { 125.0 };
            (channel(i, cx, full)?, channel(i, cx, full)?)
        };
        let rgb = if ok { oklab(l, a, b) } else { lab(l, a, b) };
        return Ok(rgba(rgb, alpha(i, cx)?));
    }
    if is("color") {
        cx.modern.set(true);
        let matrix = i.try_parse(|i| {
            ident(i, |s| match () {
                _ if s.eq_ignore_ascii_case("xyz") || s.eq_ignore_ascii_case("xyz-d65") => {
                    Some(XYZ_D65_TO_RGB)
                }
                _ if s.eq_ignore_ascii_case("xyz-d50") => Some(XYZ_D50_TO_RGB),
                _ => None,
            })
        });
        if let Ok(m) = matrix {
            let c = [
                channel(i, cx, 1.0)?,
                channel(i, cx, 1.0)?,
                channel(i, cx, 1.0)?,
            ];
            return Ok(rgba(mul(m, c).map(gamma), alpha(i, cx)?));
        }
        let space = i.expect_ident_cloned()?;
        let c = [
            channel(i, cx, 1.0)?,
            channel(i, cx, 1.0)?,
            channel(i, cx, 1.0)?,
        ];
        let rgb = match () {
            _ if space.eq_ignore_ascii_case("srgb") => c,
            _ if space.eq_ignore_ascii_case("srgb-linear") => c.map(gamma),
            _ => match Wide::from_name(&space) {
                Some(w) => w.to_rgb(c).map(gamma),
                None => return err(),
            },
        };
        return Ok(rgba(rgb, alpha(i, cx)?));
    }
    if is("contrast-color") {
        let c = match color(i, cx)? {
            Color::Rgba(c) => c,
            Color::Current => {
                cx.dependent.set(true);
                cx.parent.color
            }
        };
        let [r, g, b] = [c.r, c.g, c.b].map(|v| ungamma(f32::from(v) / 255.0));
        let light = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        // The one with the higher contrast, white if they are equal.
        let white = 1.05 / (light + 0.05) >= (light + 0.05) / 0.05;
        return Ok(Color::Rgba(if white {
            Rgba::rgb(255, 255, 255)
        } else {
            Rgba::BLACK
        }));
    }
    if is("light-dark") {
        let light = color(i, cx)?;
        i.expect_comma()?;
        let dark = color(i, cx)?;
        cx.dependent.set(true);
        return Ok(if cx.dark { dark } else { light });
    }
    if is("color-mix") {
        cx.modern.set(true);
        return color_mix(i, cx);
    }
    err()
}

/// A colour space with more colours than sRGB. What sRGB does not have is cut
/// off channel by channel, as on other browsers with such a screen.
#[derive(Clone, Copy, PartialEq)]
enum Wide {
    P3,
    LinearP3,
    A98,
    ProPhoto,
    Rec2020,
}

impl Wide {
    fn from_name(name: &str) -> Option<Wide> {
        let is = |k: &str| name.eq_ignore_ascii_case(k);
        Some(match () {
            _ if is("display-p3") => Wide::P3,
            _ if is("display-p3-linear") => Wide::LinearP3,
            _ if is("a98-rgb") => Wide::A98,
            _ if is("prophoto-rgb") => Wide::ProPhoto,
            _ if is("rec2020") => Wide::Rec2020,
            _ => return None,
        })
    }

    /// From linear light to linear light of sRGB; for ProPhoto to XYZ.
    fn matrix(self) -> Matrix {
        match self {
            Wide::P3 | Wide::LinearP3 => [
                [1.224_940_2, -0.224_940_18, 0.0],
                [-0.042_056_955, 1.042_056_9, 0.0],
                [-0.019_637_555, -0.078_636_04, 1.098_273_6],
            ],
            Wide::A98 => [
                [1.398_355_7, -0.398_355_7, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, -0.042_928_986, 1.042_929],
            ],
            Wide::ProPhoto => [
                [0.797_766_6, 0.135_181_3, 0.031_347_74],
                [0.288_071_1, 0.711_843_2, 0.000_085_653_96],
                [0.0, 0.0, 0.825_104_6],
            ],
            Wide::Rec2020 => [
                [1.660_491, -0.587_641_1, -0.072_849_86],
                [-0.124_550_47, 1.132_899_9, -0.008_349_422],
                [-0.018_150_763, -0.100_578_9, 1.118_729_7],
            ],
        }
    }

    /// The exponent of the channels, where it is not the curve of sRGB.
    fn exponent(self) -> Option<f32> {
        match self {
            Wide::P3 => None,
            Wide::LinearP3 => Some(1.0),
            Wide::A98 => Some(563.0 / 256.0),
            Wide::ProPhoto => Some(1.8),
            Wide::Rec2020 => Some(2.4),
        }
    }

    /// To linear light of sRGB.
    fn to_rgb(self, c: [f32; 3]) -> [f32; 3] {
        let light = c.map(|v| match self.exponent() {
            None => ungamma(v.abs()).copysign(v),
            Some(_) if self == Wide::ProPhoto && v.abs() <= 0.031_25 => v / 16.0,
            Some(e) => v.abs().powf(e).copysign(v),
        });
        let out = mul(self.matrix(), light);
        match self {
            Wide::ProPhoto => mul(XYZ_D50_TO_RGB, out),
            _ => out,
        }
    }

    /// From linear light of sRGB, which these spaces all contain.
    fn from_rgb(self, light: [f32; 3]) -> [f32; 3] {
        let from = match self {
            Wide::ProPhoto => unmul(XYZ_D50_TO_RGB, light),
            _ => light,
        };
        unmul(self.matrix(), from).map(|v| match self.exponent() {
            None => gamma(v),
            Some(_) if self == Wide::ProPhoto && v <= 0.001_953_125 => v * 16.0,
            Some(e) => v.max(0.0).powf(1.0 / e),
        })
    }
}

/// `color-mix()`.
fn color_mix(i: &mut Parser, cx: &Cx) -> Res<Color> {
    i.expect_ident_matching("in")?;
    let space = ident(i, MixSpace::from_name)?;
    let mut way = String::new();
    if space.hue().is_some() {
        way = try_ident(i, |s| {
            let known = ["shorter", "longer", "increasing", "decreasing"];
            known
                .iter()
                .any(|k| s.eq_ignore_ascii_case(k))
                .then(|| s.to_owned())
        })
        .unwrap_or_default();
        if !way.is_empty() {
            i.expect_ident_matching("hue")?;
        }
    }
    i.expect_comma()?;
    let part = |i: &mut Parser| -> Res<(Color, Option<f32>)> {
        let before = i.try_parse(|i| i.expect_percentage()).ok();
        let c = color(i, cx)?;
        let p = before.or_else(|| i.try_parse(|i| i.expect_percentage()).ok());
        match p {
            Some(p) if !(0.0..=1.0).contains(&p) => err(),
            p => Ok((c, p)),
        }
    };
    let (c1, p1) = part(i)?;
    i.expect_comma()?;
    let (c2, p2) = part(i)?;
    let (p1, p2) = match (p1, p2) {
        (None, None) => (0.5, 0.5),
        (Some(p), None) => (p, 1.0 - p),
        (None, Some(p)) => (1.0 - p, p),
        (Some(a), Some(b)) => (a, b),
    };
    let sum = p1 + p2;
    if sum <= 0.0 {
        return err();
    }
    // A mix that involves currentcolor uses the inherited colour, which is
    // exact except when the same element also sets `color`.
    let get = |c: Color| match c {
        Color::Rgba(c) => c,
        Color::Current => {
            cx.dependent.set(true);
            cx.parent.color
        }
    };
    let (a, b, wa, wb) = (get(c1), get(c2), p1 / sum, p2 / sum);
    let (aa, ab) = (a.a as f32 / 255.0 * wa, b.a as f32 / 255.0 * wb);
    let alpha = aa + ab;
    if alpha <= 0.0 {
        return Ok(Color::TRANSPARENT);
    }
    let unit = |c: Rgba| [c.r, c.g, c.b].map(|v| v as f32 / 255.0);
    let (mut x, x_hue) = space.components(unit(a));
    let (mut y, y_hue) = space.components(unit(b));
    if let Some(h) = space.hue() {
        // Greys have no hue of their own.
        match (x_hue, y_hue) {
            (false, true) => x[h] = y[h],
            (true, false) => y[h] = x[h],
            _ => y[h] = fix_hue(x[h], y[h], &way),
        }
    }
    // Colours are weighted by their alpha, hues are not.
    let mixed = [0, 1, 2].map(|i| {
        if space.hue() == Some(i) {
            x[i] * wa + y[i] * wb
        } else {
            (x[i] * aa + y[i] * ab) / alpha
        }
    });
    Ok(rgba(space.to_rgb(mixed), alpha * sum.min(1.0)))
}

fn hsl(h: f32, s: f32, l: f32) -> [f32; 3] {
    let h = h.rem_euclid(360.0) / 30.0;
    let a = s * l.min(1.0 - l);
    [0.0, 8.0, 4.0].map(|n| {
        let k = (n + h) % 12.0;
        l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    })
}

fn hwb(h: f32, w: f32, b: f32) -> [f32; 3] {
    let (w, b) = (w.max(0.0), b.max(0.0));
    if w + b >= 1.0 {
        return [w / (w + b); 3];
    }
    hsl(h, 1.0, 0.5).map(|c| c * (1.0 - w - b) + w)
}

/// Linear light to sRGB.
fn gamma(v: f32) -> f32 {
    if v <= 0.0031308 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

fn mul(m: [[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    m.map(|r| r[0] * v[0] + r[1] * v[1] + r[2] * v[2])
}

type Matrix = [[f32; 3]; 3];

const OKLAB_TO_LMS: Matrix = [
    [1.0, 0.396_337_78, 0.215_803_76],
    [1.0, -0.105_561_346, -0.063_854_17],
    [1.0, -0.089_484_18, -1.291_485_5],
];
const LMS_TO_RGB: Matrix = [
    [4.076_741_7, -3.307_711_6, 0.230_969_94],
    [-1.268_438, 2.609_757_4, -0.341_319_38],
    [-0.004_196_086_3, -0.703_418_6, 1.707_614_7],
];
const XYZ_D50_TO_RGB: Matrix = [
    [3.134_136, -1.617_386_4, -0.490_661_9],
    [-0.978_795_5, 1.916_254_4, 0.033_442_7],
    [0.071_955_4, -0.228_976_8, 1.405_386],
];
const XYZ_D65_TO_RGB: Matrix = [
    [3.240_97, -1.537_383_2, -0.498_610_8],
    [-0.969_243_64, 1.875_967_5, 0.041_555_06],
    [0.055_630_08, -0.203_976_96, 1.056_971_5],
];
const WHITE_D50: [f32; 3] = [0.964_295_7, 1.0, 0.825_104_6];

/// Solves `m * x = v` by Cramer's rule; the matrices above are regular.
fn unmul(m: Matrix, v: [f32; 3]) -> [f32; 3] {
    let det = |m: Matrix| {
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let d = det(m);
    [0, 1, 2].map(|column| {
        let mut n = m;
        for row in 0..3 {
            n[row][column] = v[row];
        }
        det(n) / d
    })
}

fn oklab(l: f32, a: f32, b: f32) -> [f32; 3] {
    let lms = mul(OKLAB_TO_LMS, [l, a, b]);
    mul(LMS_TO_RGB, lms.map(|v| v * v * v)).map(gamma)
}

fn lab(l: f32, a: f32, b: f32) -> [f32; 3] {
    let fy = (l + 16.0) / 116.0;
    let inv = |t: f32| {
        if t > 6.0 / 29.0 {
            t * t * t
        } else {
            (116.0 * t - 16.0) * 27.0 / 24389.0
        }
    };
    let xyz = [
        inv(fy + a / 500.0) * WHITE_D50[0],
        inv(fy),
        inv(fy - b / 200.0) * WHITE_D50[2],
    ];
    mul(XYZ_D50_TO_RGB, xyz).map(gamma)
}

/// sRGB to linear light.
fn ungamma(v: f32) -> f32 {
    if v <= 0.040_45 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// The spaces `color-mix()` interpolates in. The wide-gamut RGB spaces are
/// close to sRGB for the sRGB colours that are mixed here.
#[derive(Clone, Copy, PartialEq)]
enum MixSpace {
    Srgb,
    Linear,
    Lab,
    Oklab,
    /// The rest have a hue.
    Lch,
    Oklch,
    Hsl,
    Hwb,
}

impl MixSpace {
    fn from_name(s: &str) -> Option<Self> {
        const NAMES: [(&str, MixSpace); 14] = [
            ("srgb", MixSpace::Srgb),
            ("display-p3", MixSpace::Srgb),
            ("a98-rgb", MixSpace::Srgb),
            ("prophoto-rgb", MixSpace::Srgb),
            ("rec2020", MixSpace::Srgb),
            ("srgb-linear", MixSpace::Linear),
            ("xyz", MixSpace::Linear),
            ("xyz-d50", MixSpace::Linear),
            ("xyz-d65", MixSpace::Linear),
            ("lab", MixSpace::Lab),
            ("oklab", MixSpace::Oklab),
            ("lch", MixSpace::Lch),
            ("oklch", MixSpace::Oklch),
            ("hsl", MixSpace::Hsl),
        ];
        if s.eq_ignore_ascii_case("hwb") {
            return Some(MixSpace::Hwb);
        }
        let mut all = NAMES.iter();
        all.find(|(n, _)| n.eq_ignore_ascii_case(s)).map(|n| n.1)
    }

    /// Position of the hue among the components.
    fn hue(self) -> Option<usize> {
        match self {
            MixSpace::Hsl | MixSpace::Hwb => Some(0),
            MixSpace::Lch | MixSpace::Oklch => Some(2),
            _ => None,
        }
    }

    /// Converts from sRGB. Also says whether the hue means anything.
    fn components(self, c: [f32; 3]) -> ([f32; 3], bool) {
        let polar = |[l, a, b]: [f32; 3], grey: f32| {
            let chroma = a.hypot(b);
            ([l, chroma, b.atan2(a).to_degrees()], chroma > grey)
        };
        let as_oklab = || {
            let lms = unmul(LMS_TO_RGB, c.map(ungamma)).map(f32::cbrt);
            unmul(OKLAB_TO_LMS, lms)
        };
        let as_lab = || {
            let [x, y, z] = unmul(XYZ_D50_TO_RGB, c.map(ungamma));
            let f = |t: f32| {
                if t > 216.0 / 24389.0 {
                    t.cbrt()
                } else {
                    (t * 24389.0 / 27.0 + 16.0) / 116.0
                }
            };
            let (x, y, z) = (f(x / WHITE_D50[0]), f(y), f(z / WHITE_D50[2]));
            [116.0 * y - 16.0, 500.0 * (x - y), 200.0 * (y - z)]
        };
        let (max, min) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
        let range = max - min;
        let hue = match () {
            _ if range <= 0.0 => 0.0,
            _ if max == c[0] => 60.0 * (c[1] - c[2]) / range,
            _ if max == c[1] => 60.0 * (c[2] - c[0]) / range + 120.0,
            _ => 60.0 * (c[0] - c[1]) / range + 240.0,
        };
        match self {
            MixSpace::Srgb => (c, true),
            MixSpace::Linear => (c.map(ungamma), true),
            MixSpace::Lab => (as_lab(), true),
            MixSpace::Oklab => (as_oklab(), true),
            MixSpace::Lch => polar(as_lab(), 0.15),
            MixSpace::Oklch => polar(as_oklab(), 0.0004),
            MixSpace::Hsl => {
                let l = (max + min) / 2.0;
                let room = l.min(1.0 - l);
                let s = if room > 0.0 { (max - l) / room } else { 0.0 };
                ([hue, s, l], range > 0.0)
            }
            MixSpace::Hwb => ([hue, min, 1.0 - max], range > 0.0),
        }
    }

    fn to_rgb(self, [x, y, z]: [f32; 3]) -> [f32; 3] {
        let polar = |f: fn(f32, f32, f32) -> [f32; 3]| {
            let (sin, cos) = z.to_radians().sin_cos();
            f(x, y * cos, y * sin)
        };
        match self {
            MixSpace::Srgb => [x, y, z],
            MixSpace::Linear => [x, y, z].map(gamma),
            MixSpace::Lab => lab(x, y, z),
            MixSpace::Oklab => oklab(x, y, z),
            MixSpace::Lch => polar(lab),
            MixSpace::Oklch => polar(oklab),
            MixSpace::Hsl => hsl(x, y, z),
            MixSpace::Hwb => hwb(x, y, z),
        }
    }
}

/// Moves the second hue so that going from `a` to it takes the right way
/// around the circle.
fn fix_hue(a: f32, b: f32, way: &str) -> f32 {
    let up = (b - a).rem_euclid(360.0);
    let is = |s: &str| way.eq_ignore_ascii_case(s);
    a + match () {
        _ if is("increasing") => up,
        _ if is("decreasing") && up > 0.0 => up - 360.0,
        _ if is("longer") && up > 0.0 && up < 180.0 => up - 360.0,
        _ if is("longer") => up,
        _ if up > 180.0 => up - 360.0,
        _ => up,
    }
}

// ----- images, positions, shadows, transforms -----

pub(crate) fn image(input: &mut Parser, cx: &Cx) -> Res<BackgroundImage> {
    if try_word(input, "none") {
        return Ok(BackgroundImage::None);
    }
    if let Ok(u) = input.try_parse(|i| i.expect_url()) {
        return Ok(BackgroundImage::Url(cx.url(&u)));
    }
    let name = input.expect_function()?.clone();
    let bare = name.trim_start_matches("-webkit-").to_ascii_lowercase();
    input.parse_nested_block(|i| match &*bare {
        "linear-gradient" | "repeating-linear-gradient" if !name.starts_with('-') => {
            let mut g = linear_gradient(i, cx)?;
            g.repeating = bare.starts_with('r');
            Ok(BackgroundImage::LinearGradient(Rc::new(g)))
        }
        "radial-gradient" | "repeating-radial-gradient" if !name.starts_with('-') => {
            let mut g = radial_gradient(i, cx)?;
            g.repeating = bare.starts_with("rep");
            Ok(BackgroundImage::RadialGradient(Rc::new(g)))
        }
        "conic-gradient" | "repeating-conic-gradient" if !name.starts_with('-') => {
            let mut g = conic_gradient(i, cx)?;
            g.repeating = bare.starts_with('r');
            Ok(BackgroundImage::ConicGradient(Rc::new(g)))
        }
        "radial-gradient" | "repeating-radial-gradient" => {
            while i.next().is_ok() {}
            Ok(BackgroundImage::Unsupported)
        }
        // The first candidate; all candidates show the same picture.
        "image-set" => {
            let first = match i.try_parse(|i| i.expect_url_or_string()) {
                Ok(u) => BackgroundImage::Url(cx.url(&u)),
                Err(_) => image(i, cx)?,
            };
            while i.next().is_ok() {}
            Ok(first)
        }
        _ => err(),
    })
}

fn linear_gradient(input: &mut Parser, cx: &Cx) -> Res<LinearGradient> {
    let direction = input.try_parse(|i| -> Res<GradientDirection> {
        let d = if let Ok(a) = i.try_parse(|i| angle(i, cx)) {
            GradientDirection::Angle(a)
        } else {
            i.expect_ident_matching("to")?;
            let (mut x, mut y) = (None, None);
            while let Some((horizontal, far)) = try_ident(i, |s| match () {
                _ if s.eq_ignore_ascii_case("left") => Some((true, false)),
                _ if s.eq_ignore_ascii_case("right") => Some((true, true)),
                _ if s.eq_ignore_ascii_case("top") => Some((false, false)),
                _ if s.eq_ignore_ascii_case("bottom") => Some((false, true)),
                _ => None,
            }) {
                let slot = if horizontal { &mut x } else { &mut y };
                if slot.replace(far).is_some() {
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
        color_space(i);
        i.expect_comma()?;
        Ok(d)
    });
    Ok(LinearGradient {
        direction: direction.unwrap_or(GradientDirection::Angle(180.0)),
        stops: color_stops(input, cx, length_percentage)?,
        repeating: false,
    })
}

/// `in <color space> [<hue method> hue]`: accepted and ignored.
fn color_space(input: &mut Parser) -> bool {
    let whole = |i: &mut Parser| -> Res<()> {
        i.expect_ident_matching("in")?;
        let space = i.expect_ident_cloned()?;
        let polar = ["hsl", "hwb", "lch", "oklch"];
        if polar.iter().any(|p| space.eq_ignore_ascii_case(p)) {
            let ways = ["shorter", "longer", "increasing", "decreasing"];
            if ways.iter().any(|w| try_word(i, w)) {
                i.expect_ident_matching("hue")?;
            }
        }
        Ok(())
    };
    input.try_parse(whole).is_ok()
}

fn radial_gradient(input: &mut Parser, cx: &Cx) -> Res<RadialGradient> {
    let mut shape: Option<bool> = None;
    let mut size = None;
    let mut position = None;
    let mut lone = false;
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
            if color_space(i) {
                any = true;
                continue;
            }
            break;
        }
        if try_word(i, "at") {
            position = Some(position_2d(i, cx)?);
            any = true;
            color_space(i);
        }
        if !any {
            return err();
        }
        Ok(i.expect_comma()?)
    });
    if head.is_err() {
        (shape, size, position, lone) = (None, None, None, false);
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
        stops: color_stops(input, cx, length_percentage)?,
        repeating: false,
    })
}

const CENTER: Position2D = Position2D {
    x: LengthPercentage::Percent(0.5),
    y: LengthPercentage::Percent(0.5),
};

fn conic_gradient(input: &mut Parser, cx: &Cx) -> Res<ConicGradient> {
    let (mut from, mut position) = (0.0, None);
    let head = input.try_parse(|i| -> Res<()> {
        let mut any = color_space(i);
        if try_word(i, "from") {
            from = angle(i, cx)?;
            any = true;
        }
        if try_word(i, "at") {
            position = Some(position_2d(i, cx)?);
            any = true;
        }
        if !(color_space(i) || any) {
            return err();
        }
        Ok(i.expect_comma()?)
    });
    if head.is_err() {
        (from, position) = (0.0, None);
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
        stops: color_stops(input, cx, turn)?,
        repeating: false,
    })
}

/// The rest of a gradient: colours with positions read by `place`.
fn color_stops(
    input: &mut Parser,
    cx: &Cx,
    place: impl Fn(&mut Parser, &Cx) -> Res<LengthPercentage>,
) -> Res<Vec<ColorStop>> {
    let mut stops = Vec::new();
    loop {
        if let Ok(color) = input.try_parse(|i| color(i, cx)) {
            let position = input.try_parse(|i| place(i, cx)).ok();
            let second = input.try_parse(|i| place(i, cx)).ok();
            stops.push(ColorStop { color, position });
            if second.is_some() {
                stops.push(ColorStop {
                    color,
                    position: second,
                });
            }
        } else {
            // A midpoint hint: ignored, the transition stays linear.
            place(input, cx)?;
        }
        if input.is_exhausted() {
            break;
        }
        input.expect_comma()?;
    }
    if stops.len() < 2 {
        return err();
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
        if ["none", "and", "or", "not"]
            .iter()
            .any(|w| name.eq_ignore_ascii_case(w))
        {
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

pub(crate) fn transform_origin(input: &mut Parser, cx: &Cx) -> Res<Position2D> {
    // A third value (z) would be read as a third position part, so look for
    // that first.
    let with_z = |input: &mut Parser| -> Res<Position2D> {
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
        length(input, cx)?;
        input.expect_exhausted()?;
        match (a.0, b.0) {
            (Some(false), Some(false)) | (Some(true), Some(true)) => err(),
            (Some(false), _) | (_, Some(true)) => Ok(Position2D { x: b.1, y: a.1 }),
            _ => Ok(Position2D { x: a.1, y: b.1 }),
        }
    };
    if let Ok(p) = input.try_parse(with_z) {
        return Ok(p);
    }
    any_position(input, cx, &[1, 2])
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
    if input.try_parse(|i| i.expect_url()).is_ok() {
        return Ok(Some(Rc::new(ClipPath::Other)));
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
    const PAGES: [&str; 9] = [
        "avoid-page",
        "avoid-region",
        "page",
        "left",
        "right",
        "recto",
        "verso",
        "region",
        "always",
    ];
    ident(input, |s| {
        let page = PAGES.iter().any(|p| s.eq_ignore_ascii_case(p));
        BreakBetween::from_keyword(s).or(page.then_some(BreakBetween::Auto))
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
                        let attr = i.expect_ident()?.to_ascii_lowercase();
                        while i.next().is_ok() {}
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
            Some(a) => a,
            None => return err(),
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

/// Without an anchor `anchor-center` is the same as `center`.
fn anchor_center(input: &mut Parser) -> Option<Align> {
    try_word(input, "anchor-center").then_some(Align::Center)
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

pub(crate) fn line_names(input: &mut Parser) -> Res<Rc<[Rc<str>]>> {
    input.expect_square_bracket_block()?;
    input.parse_nested_block(|i| {
        let mut names: Vec<Rc<str>> = Vec::new();
        while !i.is_exhausted() {
            names.push(line_name(i)?);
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
            match areas.iter_mut().find(|a| &*a.name == *name) {
                Some(a) => {
                    a.row_end = r + 1;
                    a.column_end = a.column_end.max(c + 1);
                    a.column_start = a.column_start.min(c);
                }
                None => areas.push(GridArea {
                    name: (*name).into(),
                    row_start: r,
                    row_end: r + 1,
                    column_start: c,
                    column_end: c + 1,
                }),
            }
        }
    }
    // Every area must be a filled rectangle.
    let mut cells = vec![0u32; areas.len()];
    for name in rows.iter().flat_map(|r| area_cells(r).unwrap_or_default()) {
        if let Some(i) = areas.iter().position(|a| &*a.name == name) {
            cells[i] += 1;
        }
    }
    let rectangular = areas
        .iter()
        .zip(&cells)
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
