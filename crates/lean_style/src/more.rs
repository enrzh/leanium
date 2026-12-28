//! Values of properties that few pages set. They live in the two groups
//! [`FineStyle`](crate::FineStyle) and [`ExtraStyle`](crate::ExtraStyle), which
//! are only pointers until then.

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use cssparser::{Parser, Token};

use crate::parse::*;
use crate::serialize::{length_text, position, string, with_unit};
use crate::values::*;

// ----- sets of words -----

macro_rules! word_sets {
    ($($(#[$m:meta])* $Name:ident($parse:ident) {
        $initial:literal, alone [$($alone:literal),*], $([$($w:literal),+]),+
    })*) => {$(
        $(#[$m])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
        pub struct $Name(u16);

        impl $Name {
            /// Of each group there can be one; the first group is for words
            /// that stand alone.
            pub(crate) const NONE: Self = $Name(0);
            const GROUPS: &'static [&'static [&'static str]] = &[&[$($alone),*], $(&[$($w),+]),+];

            fn words() -> impl Iterator<Item = &'static str> {
                Self::GROUPS.iter().flat_map(|g| g.iter().copied())
            }

            /// Whether one of the CSS keywords is there.
            pub fn has(self, word: &str) -> bool {
                Self::words().position(|w| w == word).is_some_and(|i| self.0 >> i & 1 != 0)
            }

            /// Whether this is the initial value.
            pub fn is_initial(self) -> bool {
                self.0 == 0
            }

            /// Adds the next word, if there is one that fits.
            pub(crate) fn add(&mut self, input: &mut Parser) -> bool {
                let mut bit = 0;
                for (i, group) in Self::GROUPS.iter().enumerate() {
                    let own = ((1u32 << group.len()) - 1) << bit;
                    // Alone, or nothing else of the same group.
                    let taken = if i == 0 { u32::MAX } else { own | ((1 << Self::GROUPS[0].len()) - 1) };
                    if u32::from(self.0) & taken == 0 {
                        for (n, w) in group.iter().enumerate() {
                            if try_word(input, w) {
                                self.0 |= 1 << (bit + n);
                                return true;
                            }
                        }
                    }
                    bit += group.len();
                }
                false
            }

            /// The value as CSS.
            pub fn to_css(self) -> String {
                if self.0 == 0 {
                    return $initial.into();
                }
                let all: Vec<_> = Self::words().filter(|w| self.has(w)).collect();
                all.join(" ")
            }
        }

        impl Field for $Name {
            fn feed<H: Hasher>(&self, h: &mut H) { self.hash(h) }
        }

        pub(crate) fn $parse(input: &mut Parser, _: &Cx) -> Res<$Name> {
            let mut out = $Name::default();
            if try_word(input, $initial) {
                return Ok(out);
            }
            while out.add(input) {}
            if out.is_initial() { err() } else { Ok(out) }
        }
    )*};
}

word_sets! {
    /// `position-visibility`.
    PositionVisibility(position_visibility) {
        "always", alone [], ["anchor-valid"], ["anchor-visible"], ["no-overflow"]
    }
    /// `font-variant-ligatures`.
    LigatureSet(ligatures) {
        "normal", alone ["none"],
        ["common-ligatures", "no-common-ligatures"],
        ["discretionary-ligatures", "no-discretionary-ligatures"],
        ["historical-ligatures", "no-historical-ligatures"],
        ["contextual", "no-contextual"]
    }
    /// `font-variant-numeric`.
    NumericSet(numeric) {
        "normal", alone [],
        ["lining-nums", "oldstyle-nums"],
        ["proportional-nums", "tabular-nums"],
        ["diagonal-fractions", "stacked-fractions"],
        ["ordinal"],
        ["slashed-zero"]
    }
    /// `font-variant-east-asian`.
    EastAsianSet(east_asian) {
        "normal", alone [],
        ["jis78", "jis83", "jis90", "jis04", "simplified", "traditional"],
        ["full-width", "proportional-width"],
        ["ruby"]
    }
    /// `hanging-punctuation`.
    HangingSet(hanging) {
        "none", alone [],
        ["first"],
        ["force-end", "allow-end"],
        ["last"]
    }
    /// `touch-action`.
    TouchAction(touch_action) {
        "auto", alone ["none", "manipulation"],
        ["pan-x", "pan-left", "pan-right"],
        ["pan-y", "pan-up", "pan-down"],
        ["pinch-zoom"]
    }
}

impl PositionVisibility {
    /// `anchor-visible`.
    pub(crate) const INITIAL: Self = PositionVisibility(1 << 1);

    /// `anchor-valid`: the box does not show if it asks for its usual anchor
    /// and there is none.
    pub fn needs_valid_anchor(self) -> bool {
        self.0 & 1 != 0
    }

    /// `anchor-visible`: it does not show where that is not seen.
    pub fn needs_visible_anchor(self) -> bool {
        self.0 & 1 << 1 != 0
    }

    /// `no-overflow`: it does not show if it fits nowhere.
    pub fn needs_room(self) -> bool {
        self.0 & 1 << 2 != 0
    }
}

// ----- colour schemes -----

/// `color-scheme`; empty is `normal`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ColorSchemes(Option<Rc<(Vec<Rc<str>>, bool, bool)>>);

impl ColorSchemes {
    /// `normal`.
    pub(crate) const NORMAL: Self = ColorSchemes(None);

    /// Whether one of the schemes is there.
    pub fn has(&self, name: &str) -> bool {
        let names = self.0.as_ref().map_or(&[][..], |v| &v.0);
        names.iter().any(|n| **n == *name)
    }

    /// Whether the element is shown dark, for a user who likes that or not.
    pub fn is_dark(&self, wanted: bool) -> bool {
        self.has("dark") && (wanted || !self.has("light"))
    }

    /// The scheme selected for this element during the cascade.
    pub fn used_dark(&self) -> bool {
        self.0.as_ref().is_some_and(|v| v.2)
    }

    pub(crate) fn to_css(&self) -> String {
        let Some(v) = &self.0 else {
            return "normal".into();
        };
        let mut out: Vec<_> = v.0.iter().map(|n| crate::serialize::ident(n)).collect();
        out.extend(v.1.then(|| "only".into()));
        out.join(" ")
    }
}

pub(crate) fn color_scheme(input: &mut Parser, cx: &Cx) -> Res<ColorSchemes> {
    if try_word(input, "normal") {
        return Ok(ColorSchemes::NORMAL);
    }
    let (mut names, mut only) = (Vec::new(), try_word(input, "only"));
    while let Ok(name) = input.try_parse(custom_ident) {
        if name.eq_ignore_ascii_case("normal") || names.len() > 100 {
            return err();
        }
        if name.eq_ignore_ascii_case("only") {
            if only || names.is_empty() {
                return err();
            }
            only = true;
            break;
        }
        let known = ["light", "dark"].into_iter();
        let mut known = known.filter(|k| name.eq_ignore_ascii_case(k));
        names.push(known.next().map_or(name, Into::into));
    }
    match names.is_empty() {
        true => err(),
        false => {
            let has = |s: &str| names.iter().any(|n| **n == *s);
            let dark = has("dark") && (cx.dark || !has("light"));
            if has("dark") && has("light") {
                cx.dependent.set(true);
            }
            Ok(ColorSchemes(Some(Rc::new((names, only, dark)))))
        }
    }
}

// ----- text -----

/// `text-emphasis-style`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum EmphasisStyle {
    /// `none`.
    None,
    /// One of the marks, and whether it is `open`. Without a shape in the
    /// style sheet it is a circle, on vertical lines a sesame.
    Mark(EmphasisMark, bool),
    /// A string of which the first letter is shown.
    Text(Rc<str>),
}

/// `text-emphasis-position`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct EmphasisPosition {
    /// Below horizontal lines.
    pub under: bool,
    /// Left of vertical lines.
    pub left: bool,
}

pub(crate) fn emphasis_style(input: &mut Parser, cx: &Cx) -> Res<EmphasisStyle> {
    if try_word(input, "none") {
        return Ok(EmphasisStyle::None);
    }
    if let Ok(s) = input.try_parse(|i| i.expect_string_cloned()) {
        return Ok(EmphasisStyle::Text((&*s).into()));
    }
    let (mut fill, mut mark) = (None, None);
    loop {
        if fill.is_none() && try_word(input, "open") {
            fill = Some(true);
        } else if fill.is_none() && try_word(input, "filled") {
            fill = Some(false);
        } else if let Some(m) =
            try_ident(input, EmphasisMark::from_keyword).filter(|_| mark.is_none())
        {
            mark = Some(m);
        } else {
            break;
        }
    }
    if fill.is_none() && mark.is_none() {
        return err();
    }
    if mark.is_none() {
        cx.dependent.set(true);
    }
    let own = match cx.vertical {
        true => EmphasisMark::Sesame,
        false => EmphasisMark::Circle,
    };
    Ok(EmphasisStyle::Mark(mark.unwrap_or(own), fill == Some(true)))
}

pub(crate) fn emphasis_position(input: &mut Parser, _: &Cx) -> Res<EmphasisPosition> {
    let (mut under, mut left) = (None, None);
    loop {
        let mut pick = |slot: &mut Option<bool>, no, yes| {
            if slot.is_some() {
                return false;
            }
            *slot = match () {
                _ if try_word(input, no) => Some(false),
                _ if try_word(input, yes) => Some(true),
                _ => None,
            };
            slot.is_some()
        };
        if !pick(&mut under, "over", "under") && !pick(&mut left, "right", "left") {
            break;
        }
    }
    match under {
        Some(under) => Ok(EmphasisPosition {
            under,
            left: left == Some(true),
        }),
        None => err(),
    }
}

pub(crate) fn underline_offset(input: &mut Parser, cx: &Cx) -> Res<Option<LengthPercentage>> {
    if try_word(input, "auto") {
        return Ok(None);
    }
    length_percentage(input, cx).map(Some)
}

/// `text-decoration-inset`: how much shorter lines are than the text.
#[derive(Clone, Debug, PartialEq)]
pub enum DecorationInset {
    /// `auto`: so much that those of neighbours do not touch.
    Auto,
    /// At the start and at the end; percentages refer to the length of the
    /// line, and negative values make it longer.
    By(LengthPercentage, LengthPercentage),
}

impl Field for DecorationInset {
    fn feed<H: Hasher>(&self, h: &mut H) {
        std::mem::discriminant(self).hash(h);
        if let DecorationInset::By(a, b) = self {
            a.feed(h);
            b.feed(h);
        }
    }
}

pub(crate) fn decoration_inset(input: &mut Parser, cx: &Cx) -> Res<DecorationInset> {
    if try_word(input, "auto") {
        return Ok(DecorationInset::Auto);
    }
    let start = length_percentage(input, cx)?;
    let end = input.try_parse(|i| length_percentage(i, cx));
    let end = end.unwrap_or_else(|_| start.clone());
    Ok(DecorationInset::By(start, end))
}

/// `text-box-edge`: what the upper and the lower edge of the text are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextBoxEdge {
    /// `auto`, which is as `text`.
    #[default]
    Auto,
    /// Both edges.
    Edges(TextEdge, TextEdge),
}

pub(crate) fn text_box_edge(input: &mut Parser, _: &Cx) -> Res<TextBoxEdge> {
    use TextEdge::*;
    if try_word(input, "auto") {
        return Ok(TextBoxEdge::Auto);
    }
    let over = ident(input, TextEdge::from_keyword)?;
    if over == Alphabetic {
        return err();
    }
    let under = try_ident(input, TextEdge::from_keyword);
    match (over, under) {
        (_, Some(Cap | Ex)) => err(),
        (_, Some(u)) => Ok(TextBoxEdge::Edges(over, u)),
        // Those without a side of their own below are `text` there.
        (Cap | Ex, None) => Ok(TextBoxEdge::Edges(over, Text)),
        (_, None) => Ok(TextBoxEdge::Edges(over, over)),
    }
}

/// `text-size-adjust`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TextSizeAdjust {
    /// The browser may make small text larger.
    Auto,
    /// It may not.
    None,
    /// A factor for all text.
    Factor(f32),
}

pub(crate) fn text_size_adjust(input: &mut Parser, cx: &Cx) -> Res<TextSizeAdjust> {
    if try_word(input, "auto") {
        return Ok(TextSizeAdjust::Auto);
    }
    if try_word(input, "none") {
        return Ok(TextSizeAdjust::None);
    }
    match positive(input, cx)? {
        LengthPercentage::Percent(v) => Ok(TextSizeAdjust::Factor(v.max(0.0))),
        _ => err(),
    }
}

/// `auto` or a string.
pub(crate) fn auto_string(input: &mut Parser, _: &Cx) -> Res<Option<Rc<str>>> {
    if try_word(input, "auto") {
        return Ok(None);
    }
    // This string can be shaped at every possible word break.
    let text = input.expect_string()?;
    Ok((text.len() <= 128).then(|| (&**text).into()))
}

/// `hyphenate-limit-chars`: letters of the word, before and after the hyphen;
/// `None` is `auto`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct HyphenLimits(pub [Option<u16>; 3]);

pub(crate) fn hyphen_limits(input: &mut Parser, cx: &Cx) -> Res<HyphenLimits> {
    let one = |i: &mut Parser| -> Res<Option<u16>> {
        if try_word(i, "auto") {
            return Ok(None);
        }
        match integer(i, cx)? {
            v if v < 0 => err(),
            v => Ok(Some(v.min(65_535) as u16)),
        }
    };
    let word = one(input)?;
    let before = input.try_parse(one).unwrap_or(None);
    let after = input.try_parse(one).unwrap_or(before);
    Ok(HyphenLimits([word, before, after]))
}

pub(crate) fn lines(input: &mut Parser, cx: &Cx) -> Res<u16> {
    match integer(input, cx)? {
        v if v < 1 => err(),
        v => Ok(v.min(65_535) as u16),
    }
}

// ----- fonts -----

/// One of `font-feature-settings` or `font-variation-settings`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontSetting {
    /// Four letters.
    pub tag: [u8; 4],
    /// A whole number for features.
    pub value: f32,
}

impl Field for FontSetting {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.tag.hash(h);
        self.value.feed(h)
    }
}

fn settings(input: &mut Parser, value: impl Fn(&mut Parser) -> Res<f32>) -> Res<List<FontSetting>> {
    if try_word(input, "normal") {
        return Ok(List::EMPTY);
    }
    let one = |i: &mut Parser| -> Res<FontSetting> {
        let tag: [u8; 4] = match i.expect_string()?.as_bytes().try_into() {
            Ok(tag) => tag,
            Err(_) => return err(),
        };
        if !tag.iter().all(|c| (32..127).contains(c)) {
            return err();
        }
        Ok(FontSetting {
            tag,
            value: value(i)?,
        })
    };
    let mut all: Vec<FontSetting> = input.parse_comma_separated(one)?;
    // By tag; the last of each counts.
    all.reverse();
    all.sort_by_key(|s| s.tag);
    all.dedup_by_key(|s| s.tag);
    Ok(all.into())
}

pub(crate) fn font_features(input: &mut Parser, cx: &Cx) -> Res<List<FontSetting>> {
    settings(input, |i| {
        if i.is_exhausted() || matches!(peek(i), Some(Token::Comma)) || try_word(i, "on") {
            return Ok(1.0);
        }
        if try_word(i, "off") {
            return Ok(0.0);
        }
        match integer(i, cx)? {
            v if v < 0 => err(),
            v => Ok(v as f32),
        }
    })
}

pub(crate) fn font_variations(input: &mut Parser, cx: &Cx) -> Res<List<FontSetting>> {
    settings(input, |i| number(i, cx))
}

/// `font-size-adjust` without `none`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontSizeAdjust {
    /// What is made equal.
    pub metric: FontMetric,
    /// In em; `None` is `from-font`.
    pub value: Option<f32>,
}

impl Field for FontSizeAdjust {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.metric.feed(h);
        self.value.feed(h)
    }
}

pub(crate) fn font_size_adjust(input: &mut Parser, cx: &Cx) -> Res<Option<FontSizeAdjust>> {
    if try_word(input, "none") {
        return Ok(None);
    }
    let metric = try_ident(input, FontMetric::from_keyword).unwrap_or(FontMetric::ExHeight);
    let value = match try_word(input, "from-font") {
        true => None,
        false => Some(positive_number(input, cx)?),
    };
    Ok(Some(FontSizeAdjust { metric, value }))
}

/// Size in lines and optional sink for an initial letter. Zero size means normal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InitialLetter(pub f32, pub Option<u16>);

impl Field for InitialLetter {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.0.feed(h);
        self.1.hash(h);
    }
}

pub(crate) fn initial_letter(input: &mut Parser, cx: &Cx) -> Res<InitialLetter> {
    if try_word(input, "normal") {
        return Ok(InitialLetter(0.0, None));
    }
    let size = number(input, cx)?;
    if size < 1.0 {
        return err();
    }
    let sink = if input.is_exhausted() {
        None
    } else {
        let n = integer(input, cx)?;
        if n < 1 {
            return err();
        }
        Some(n.min(65535) as u16)
    };
    Ok(InitialLetter(size, sink))
}

/// `font-palette`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum FontPalette {
    /// The first one of the font.
    #[default]
    Normal,
    /// One for light backgrounds.
    Light,
    /// One for dark backgrounds.
    Dark,
    /// The name of an `@font-palette-values` rule.
    Named(Rc<str>),
}

pub(crate) fn font_palette(input: &mut Parser, _: &Cx) -> Res<FontPalette> {
    ident(input, |s| {
        let is = |k: &str| s.eq_ignore_ascii_case(k);
        Some(match s {
            _ if is("normal") => FontPalette::Normal,
            _ if is("light") => FontPalette::Light,
            _ if is("dark") => FontPalette::Dark,
            s if s.starts_with("--") => FontPalette::Named(s.into()),
            _ => return None,
        })
    })
}

pub(crate) fn language_override(input: &mut Parser, _: &Cx) -> Res<Option<Rc<str>>> {
    if try_word(input, "normal") {
        return Ok(None);
    }
    let tag = input.expect_string()?;
    match tag.len() {
        1..=4 if tag.bytes().all(|c| (32..127).contains(&c)) => Ok(Some(tag.trim_end().into())),
        _ => err(),
    }
}

// ----- boxes -----

/// `perspective`: `none` or a distance.
pub(crate) fn perspective(input: &mut Parser, cx: &Cx) -> Res<Option<f32>> {
    if try_word(input, "none") {
        return Ok(None);
    }
    positive_length(input, cx).map(Some)
}

/// `zoom`, as a factor.
pub(crate) fn zoom(input: &mut Parser, cx: &Cx) -> Res<f32> {
    if try_word(input, "normal") || try_word(input, "reset") {
        return Ok(1.0);
    }
    let factor = match input.try_parse(|i| positive_number(i, cx)) {
        Ok(v) => v,
        Err(_) => match positive(input, cx)? {
            LengthPercentage::Percent(v) => v,
            _ => return err(),
        },
    };
    // 0 is as if it was not there.
    Ok(if factor > 0.0 { factor } else { 1.0 })
}

/// `overflow-clip-margin`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipMargin {
    /// The box it counts from, which is not `Text`.
    pub from: BackgroundBox,
    /// In px.
    pub margin: f32,
}

impl Field for ClipMargin {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.from.feed(h);
        self.margin.feed(h)
    }
}

pub(crate) fn clip_margin(input: &mut Parser, cx: &Cx) -> Res<ClipMargin> {
    let (mut from, mut margin) = (None, None);
    loop {
        if from.is_none() {
            from = input.try_parse(|i| visual_box(i)).ok();
            if from.is_some() {
                continue;
            }
        }
        if margin.is_none() {
            margin = input.try_parse(|i| positive_length(i, cx)).ok();
            if margin.is_some() {
                continue;
            }
        }
        break;
    }
    if from.is_none() && margin.is_none() {
        return err();
    }
    Ok(ClipMargin {
        from: from.unwrap_or(BackgroundBox::PaddingBox),
        margin: margin.unwrap_or(0.0),
    })
}

fn visual_box(input: &mut Parser) -> Res<BackgroundBox> {
    let known = |b: &BackgroundBox| *b != BackgroundBox::Text;
    ident(input, |s| BackgroundBox::from_keyword(s).filter(known))
}

/// `none` or a name.
pub(crate) fn none_or_name(input: &mut Parser, _: &Cx) -> Res<Option<Rc<str>>> {
    if try_word(input, "none") {
        return Ok(None);
    }
    let name = custom_ident(input)?;
    match name.eq_ignore_ascii_case("auto") {
        true => Ok(Some("auto".into())),
        false => Ok(Some(name)),
    }
}

// ----- images around boxes -----

/// A side of `border-image-width`, `-slice` or `-outset`.
#[derive(Clone, Debug, PartialEq)]
pub enum ImageSide {
    /// `auto`, for widths: as large as the slice.
    Auto,
    /// Pixels of the image for slices, else times the width of the border.
    Number(f32),
    /// Percentages refer to the image for slices, and to the area of the
    /// border image for widths.
    Length(LengthPercentage),
}

impl Field for ImageSide {
    fn feed<H: Hasher>(&self, h: &mut H) {
        std::mem::discriminant(self).hash(h);
        match self {
            ImageSide::Auto => {}
            ImageSide::Number(v) => v.feed(h),
            ImageSide::Length(v) => v.feed(h),
        }
    }
    fn heap(&self) -> usize {
        match self {
            ImageSide::Length(v) => v.heap(),
            _ => 0,
        }
    }
}

/// `border-image-slice`: from the top, clockwise.
#[derive(Clone, Debug, PartialEq)]
pub struct ImageSlice {
    /// Numbers and percentages.
    pub sides: ImageSides,
    /// The middle is painted, too.
    pub fill: bool,
}

impl Field for ImageSlice {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.sides.feed(h);
        self.fill.feed(h)
    }
    fn heap(&self) -> usize {
        self.sides.heap()
    }
}

/// Four of them, from the top clockwise.
#[derive(Clone, Debug, PartialEq)]
pub enum ImageSides {
    /// All are the same.
    All(ImageSide),
    /// Not all are.
    Each(Rc<[ImageSide; 4]>),
}

impl From<[ImageSide; 4]> for ImageSides {
    fn from(sides: [ImageSide; 4]) -> Self {
        let [first, rest @ ..] = &sides;
        match rest.iter().all(|s| s == first) {
            true => ImageSides::All(first.clone()),
            false => ImageSides::Each(sides.into()),
        }
    }
}

impl std::ops::Index<usize> for ImageSides {
    type Output = ImageSide;
    fn index(&self, i: usize) -> &ImageSide {
        match self {
            ImageSides::All(side) => side,
            ImageSides::Each(sides) => &sides[i],
        }
    }
}

impl Field for ImageSides {
    fn feed<H: Hasher>(&self, h: &mut H) {
        (0..4).for_each(|i| self[i].feed(h))
    }
    fn heap(&self) -> usize {
        match self {
            ImageSides::All(side) => side.heap(),
            ImageSides::Each(s) => {
                16 + size_of::<[ImageSide; 4]>() + s.iter().map(Field::heap).sum::<usize>()
            }
        }
    }
}

/// `border-image-repeat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageRepeat {
    /// At the top and the bottom.
    pub x: BorderRepeat,
    /// At the left and the right.
    pub y: BorderRepeat,
}

impl ImageSlice {
    pub(crate) const FULL: Self = ImageSlice {
        sides: ImageSides::All(ImageSide::Length(LengthPercentage::Percent(1.0))),
        fill: false,
    };
    pub(crate) const NOTHING: Self = ImageSlice {
        sides: ImageSides::All(ImageSide::Number(0.0)),
        fill: false,
    };
}

pub(crate) fn image_source(input: &mut Parser, cx: &Cx) -> Res<BackgroundImage> {
    image(input, cx)
}

pub(crate) fn image_slice(input: &mut Parser, cx: &Cx) -> Res<ImageSlice> {
    let mut fill = try_word(input, "fill");
    let sides = four(input, |i| {
        if let Ok(v) = i.try_parse(|i| positive_number(i, cx)) {
            return Ok(ImageSide::Number(v));
        }
        match positive(i, cx)? {
            v @ LengthPercentage::Percent(_) => Ok(ImageSide::Length(v)),
            _ => err(),
        }
    })?;
    fill = fill || try_word(input, "fill");
    Ok(ImageSlice {
        sides: sides.into(),
        fill,
    })
}

pub(crate) fn image_width(input: &mut Parser, cx: &Cx) -> Res<ImageSides> {
    four(input, |i| match try_word(i, "auto") {
        true => Ok(ImageSide::Auto),
        false => match i.try_parse(|i| positive_number(i, cx)) {
            Ok(v) => Ok(ImageSide::Number(v)),
            Err(_) => positive(i, cx).map(ImageSide::Length),
        },
    })
    .map(Into::into)
}

pub(crate) fn image_outset(input: &mut Parser, cx: &Cx) -> Res<ImageSides> {
    four(input, |i| {
        if let Ok(v) = i.try_parse(|i| positive_number(i, cx)) {
            return Ok(ImageSide::Number(v));
        }
        let v = positive_length(i, cx)?;
        Ok(ImageSide::Length(LengthPercentage::Px(v)))
    })
    .map(Into::into)
}

pub(crate) fn image_repeat(input: &mut Parser, _: &Cx) -> Res<ImageRepeat> {
    let x = ident(input, BorderRepeat::from_keyword)?;
    let y = try_ident(input, BorderRepeat::from_keyword).unwrap_or(x);
    Ok(ImageRepeat { x, y })
}

// ----- a way to go -----

/// `offset-path`.
#[derive(Clone, Debug, PartialEq)]
pub enum OffsetPath {
    /// `ray()`.
    Ray {
        /// In degrees, clockwise from the top.
        angle: f32,
        /// How long it is.
        size: RaySize,
        /// Made shorter so that the box stays inside.
        contain: bool,
        /// Where it starts; `None` is `offset-position`.
        at: Option<Position2D>,
    },
    /// The outline of a shape.
    Shape(ClipPath, CoordBox),
    /// The outline of a box.
    Box(CoordBox),
    /// `url()` of a shape in an SVG.
    Url(Rc<str>),
}

impl Field for Rc<OffsetPath> {
    fn feed<H: Hasher>(&self, h: &mut H) {
        std::mem::discriminant(&**self).hash(h);
    }
    fn heap(&self) -> usize {
        16 + size_of::<OffsetPath>()
    }
}

/// `offset-rotate`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OffsetRotate {
    /// The box turns with the path.
    pub auto: bool,
    /// Degrees on top of that.
    pub angle: f32,
}

impl Field for OffsetRotate {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.auto.feed(h);
        self.angle.feed(h)
    }
}

/// `offset-position`.
#[derive(Clone, Debug, PartialEq)]
pub enum OffsetPosition {
    /// `normal`: the middle of the containing block.
    Normal,
    /// `auto`: where the box is.
    Auto,
    /// In the containing block.
    At(Position2D),
}

impl Field for OffsetPosition {
    fn feed<H: Hasher>(&self, h: &mut H) {
        std::mem::discriminant(self).hash(h);
        if let OffsetPosition::At(p) = self {
            p.feed(h)
        }
    }
}

pub(crate) fn offset_path(input: &mut Parser, cx: &Cx) -> Res<Option<Rc<OffsetPath>>> {
    if try_word(input, "none") {
        return Ok(None);
    }
    if let Ok(url) = input.try_parse(|i| url_or_none(i, cx)) {
        return Ok(url.map(|u| Rc::new(OffsetPath::Url(u))));
    }
    let before = try_ident(input, CoordBox::from_keyword);
    let shape = input.try_parse(|i| {
        let name = i.expect_function()?.to_ascii_lowercase();
        i.parse_nested_block(|i| match &*name {
            "ray" => ray(i, cx),
            name => Ok(OffsetPath::Shape(
                match basic_shape(name, i, cx)? {
                    ClipPath::Path(d, r) => {
                        let absolute = crate::interpolate::absolute_path(&d);
                        ClipPath::Path(absolute.map_or(d, Into::into), r)
                    }
                    s => s,
                },
                CoordBox::BorderBox,
            )),
        })
    });
    let own = before.or_else(|| try_ident(input, CoordBox::from_keyword));
    let given = own.unwrap_or(CoordBox::BorderBox);
    Ok(Some(Rc::new(match (shape, own) {
        (Ok(OffsetPath::Shape(s, _)), _) => OffsetPath::Shape(s, given),
        (Ok(ray), _) => ray,
        (Err(_), Some(own)) => OffsetPath::Box(own),
        (Err(e), None) => return Err(e),
    })))
}

fn ray(input: &mut Parser, cx: &Cx) -> Res<OffsetPath> {
    let (mut turn, mut size, mut contain, mut at) = (None, None, false, None);
    while !input.is_exhausted() {
        if size.is_none() {
            size = try_ident(input, RaySize::from_keyword);
            if size.is_some() {
                continue;
            }
        }
        if !contain && try_word(input, "contain") {
            contain = true;
        } else if at.is_none() && try_word(input, "at") {
            at = Some(position_2d(input, cx)?);
        } else if turn.is_none() {
            turn = Some(angle(input, cx)?);
        } else {
            return err();
        }
    }
    match turn {
        Some(angle) => Ok(OffsetPath::Ray {
            angle,
            size: size.unwrap_or(RaySize::ClosestSide),
            contain,
            at,
        }),
        None => err(),
    }
}

pub(crate) fn offset_rotate(input: &mut Parser, cx: &Cx) -> Res<OffsetRotate> {
    let (mut auto, mut turn) = (None, None);
    loop {
        if auto.is_none() {
            auto = match () {
                _ if try_word(input, "auto") => Some(0.0),
                _ if try_word(input, "reverse") => Some(180.0),
                _ => None,
            };
            if auto.is_some() {
                continue;
            }
        }
        if turn.is_none() {
            // Not a zero without a unit.
            if matches!(peek(input), Some(Token::Number { .. })) {
                return err();
            }
            turn = input.try_parse(|i| angle(i, cx)).ok();
            if turn.is_some() {
                continue;
            }
        }
        break;
    }
    if auto.is_none() && turn.is_none() {
        return err();
    }
    Ok(OffsetRotate {
        auto: auto.is_some(),
        angle: auto.unwrap_or(0.0) + turn.unwrap_or(0.0),
    })
}

/// `auto` or a position.
pub(crate) fn auto_position(input: &mut Parser, cx: &Cx) -> Res<Option<Position2D>> {
    if try_word(input, "auto") {
        return Ok(None);
    }
    position_2d(input, cx).map(Some)
}

pub(crate) fn offset_position(input: &mut Parser, cx: &Cx) -> Res<OffsetPosition> {
    if try_word(input, "normal") {
        return Ok(OffsetPosition::Normal);
    }
    Ok(match auto_position(input, cx)? {
        Some(p) => OffsetPosition::At(p),
        None => OffsetPosition::Auto,
    })
}

// ----- text around floats -----

/// `shape-outside` without `none`.
#[derive(Clone, Debug, PartialEq)]
pub enum FloatShape {
    /// A shape in a box, which is not `Text`.
    Shape(ClipPath, FloatBox),
    /// The box itself.
    Box(FloatBox),
    /// Where the image is not transparent.
    Image(BackgroundImage),
}

impl Field for Rc<FloatShape> {
    fn feed<H: Hasher>(&self, h: &mut H) {
        std::mem::discriminant(&**self).hash(h);
    }
    fn heap(&self) -> usize {
        16 + size_of::<FloatShape>()
    }
}

pub(crate) fn float_shape(input: &mut Parser, cx: &Cx) -> Res<Option<Rc<FloatShape>>> {
    if try_word(input, "none") {
        return Ok(None);
    }
    if let Ok(i) = input.try_parse(|i| image(i, cx)) {
        return Ok(Some(Rc::new(FloatShape::Image(i))));
    }
    let before = try_ident(input, FloatBox::from_keyword);
    let shape = input.try_parse(|i| {
        let name = i.expect_function()?.to_ascii_lowercase();
        i.parse_nested_block(|i| basic_shape(&name, i, cx))
    });
    let own = before.or_else(|| try_ident(input, FloatBox::from_keyword));
    Ok(Some(Rc::new(match (shape, own) {
        (Ok(s), own) => FloatShape::Shape(s, own.unwrap_or(FloatBox::MarginBox)),
        (Err(_), Some(own)) => FloatShape::Box(own),
        (Err(e), None) => return Err(e),
    })))
}

// ----- as text -----

/// How values look to scripts.
pub(crate) trait Show {
    fn show(&self, current: Rgba) -> String;
}

macro_rules! show {
    ($($t:ty: |$v:ident, $c:ident| $e:expr;)*) => {$(
        impl Show for $t {
            fn show(&self, $c: Rgba) -> String {
                let $v = self;
                let _ = $c;
                $e
            }
        }
    )*};
}

show! {
    f32: |v, _c| with_unit(*v, "");
    u16: |v, _c| v.to_string();
    Color: |v, c| crate::serialize::color(v.resolve(c));
    LengthPercentage: |v, _c| length_text(v);
    LigatureSet: |v, _c| v.to_css();
    NumericSet: |v, _c| v.to_css();
    EastAsianSet: |v, _c| v.to_css();
    HangingSet: |v, _c| v.to_css();
    TouchAction: |v, _c| v.to_css();
    ColorSchemes: |v, _c| v.to_css();
    Position2D: |v, _c| position(v);
    EmphasisStyle: |v, _c| match v {
        EmphasisStyle::None => "none".into(),
        EmphasisStyle::Text(s) => string(s),
        EmphasisStyle::Mark(m, open) => format!("{}{}", if *open { "open " } else { "" }, m.as_str()),
    };
    EmphasisPosition: |v, _c| {
        let side = if v.under { "under" } else { "over" };
        format!("{side}{}", if v.left { " left" } else { "" })
    };
    TextBoxEdge: |v, _c| match v {
        TextBoxEdge::Auto => "auto".into(),
        TextBoxEdge::Edges(a, b) if a == b || (matches!(a, TextEdge::Cap | TextEdge::Ex) && *b == TextEdge::Text) => a.as_str().into(),
        TextBoxEdge::Edges(a, b) => format!("{} {}", a.as_str(), b.as_str()),
    };
    TextSizeAdjust: |v, _c| match v {
        TextSizeAdjust::Auto => "auto".into(),
        TextSizeAdjust::None => "none".into(),
        TextSizeAdjust::Factor(v) => with_unit(v * 100.0, "%"),
    };
    HyphenLimits: |v, _c| {
        let one = v.0.map(|v| v.map_or("auto".into(), |v| v.to_string()));
        let n = if one[2] != one[1] { 3 } else if one[1] != "auto" { 2 } else { 1 };
        one[..n].join(" ")
    };
    Option<FontSizeAdjust>: |v, _c| v.map_or("none".into(), |v| {
        let value = v.value.map_or("from-font".into(), |v| with_unit(v, ""));
        match v.metric {
            FontMetric::ExHeight => value,
            m => format!("{} {value}", m.as_str()),
        }
    });
    InitialLetter: |v, _c| match (v.0, v.1) {
        (0.0, _) => "normal".into(),
        (size, None) => with_unit(size, ""),
        (size, Some(n)) => format!("{} {n}", with_unit(size, "")),
    };
    FontPalette: |v, _c| match v {
        FontPalette::Normal => "normal".into(),
        FontPalette::Light => "light".into(),
        FontPalette::Dark => "dark".into(),
        FontPalette::Named(n) => crate::serialize::ident(n),
    };
    ClipMargin: |v, _c| match (v.from, v.margin) {
        (BackgroundBox::PaddingBox, m) => with_unit(m, "px"),
        (b, 0.0) => b.as_str().into(),
        (b, m) => format!("{} {}", b.as_str(), with_unit(m, "px")),
    };
    ImageSide: |v, _c| match v {
        ImageSide::Auto => "auto".into(),
        ImageSide::Number(v) => with_unit(*v, ""),
        ImageSide::Length(l) => length_text(l),
    };
    ImageSides: |v, c| crate::short_text::sides(&[0, 1, 2, 3].map(|i| v[i].show(c)));
    ImageSlice: |v, c| format!("{}{}", v.sides.show(c), if v.fill { " fill" } else { "" });
    ImageRepeat: |v, _c| match v.x == v.y {
        true => v.x.as_str().into(),
        false => format!("{} {}", v.x.as_str(), v.y.as_str()),
    };
    OffsetRotate: |v, _c| match (v.auto, v.angle) {
        (true, 0.0) => "auto".into(),
        (true, a) => format!("auto {}", with_unit(a, "deg")),
        (false, a) => with_unit(a, "deg"),
    };
    DecorationInset: |v, _c| match v {
        DecorationInset::Auto => "auto".into(),
        DecorationInset::By(a, b) if a == b => crate::serialize::length(a),
        DecorationInset::By(a, b) => [a, b].map(crate::serialize::length).join(" "),
    };
    OffsetPosition: |v, _c| match v {
        OffsetPosition::Normal => "normal".into(),
        OffsetPosition::Auto => "auto".into(),
        OffsetPosition::At(p) => position(p),
    };
    Option<Rc<OffsetPath>>: |v, _c| v.as_ref().map_or("none".into(), |v| match &**v {
        OffsetPath::Url(u) => format!("url({})", string(u)),
        OffsetPath::Box(b) => b.as_str().into(),
        OffsetPath::Shape(s, b) => crate::serialize::shape(s) + &match b {
            CoordBox::BorderBox => String::new(),
            b => format!(" {}", b.as_str()),
        },
        OffsetPath::Ray { angle, size, contain, at } => {
            let mut out = format!("ray({}", with_unit(*angle, "deg"));
            if *size != RaySize::ClosestSide {
                out = format!("{out} {}", size.as_str());
            }
            if *contain {
                out += " contain";
            }
            if let Some(p) = at {
                out = format!("{out} at {}", position(p));
            }
            out + ")"
        }
    });
    Option<Rc<FloatShape>>: |v, c| v.as_ref().map_or("none".into(), |v| match &**v {
        FloatShape::Box(b) => b.as_str().into(),
        FloatShape::Image(i) => crate::serialize::image(i, c),
        FloatShape::Shape(s, FloatBox::MarginBox) => crate::serialize::shape(s),
        FloatShape::Shape(s, b) => format!("{} {}", crate::serialize::shape(s), b.as_str()),
    });
    BackgroundImage: |v, c| crate::serialize::image(v, c);
}

/// Settings of fonts.
pub(crate) fn settings_text(all: &[FontSetting], features: bool) -> String {
    let one = |s: &FontSetting| {
        let tag = string(&String::from_utf8_lossy(&s.tag));
        match features && s.value == 1.0 {
            true => tag,
            false => format!("{tag} {}", with_unit(s.value, "")),
        }
    };
    match all {
        [] => "normal".into(),
        all => all.iter().map(one).collect::<Vec<_>>().join(", "),
    }
}

macro_rules! plain_fields {
    ($($t:ty),*) => {$(impl Field for $t {
        fn feed<H: Hasher>(&self, h: &mut H) { self.hash(h) }
    })*};
}
plain_fields!(
    ColorSchemes,
    EmphasisStyle,
    EmphasisPosition,
    TextBoxEdge,
    HyphenLimits,
    FontPalette,
    ImageRepeat
);

impl Field for TextSizeAdjust {
    fn feed<H: Hasher>(&self, h: &mut H) {
        std::mem::discriminant(self).hash(h);
        if let TextSizeAdjust::Factor(v) = self {
            v.feed(h)
        }
    }
}
