//! Shorthand properties and the property name table.

use std::collections::HashMap;
use std::hash::Hasher;
use std::sync::OnceLock;

use cssparser::{ParseError, Parser, Token};

use crate::color::Exact;
use crate::more::{self as x, *};
use crate::parse::{self as p, err, try_word, Cx, Res};
use crate::properties::{parse_longhand, PropertyId, Value};
use crate::rules::Keyed;
use crate::values::*;
use PropertyId as P;

/// A property an author can write.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Property {
    Long(PropertyId),
    Short(Shorthand),
}

macro_rules! shorthands {
    ($($Id:ident $name:literal $(| $alias:literal)* => [$($long:ident),* $(,)?];)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub(crate) enum Shorthand { All, $($Id,)* }

        impl Shorthand {
            const NAMES: &'static [(&'static str, Shorthand)] =
                &[("all", Shorthand::All), $(($name, Shorthand::$Id), $(($alias, Shorthand::$Id),)*)*];

            pub(crate) fn longhands(self) -> &'static [PropertyId] {
                match self {
                    Shorthand::All => PropertyId::ALL,
                    $(Shorthand::$Id => &[$(P::$long),*],)*
                }
            }
        }
    };
}

shorthands! {
    Margin "margin" => [MarginTop, MarginRight, MarginBottom, MarginLeft];
    MarginInline "margin-inline" => [MarginLeft, MarginRight];
    MarginBlock "margin-block" => [MarginTop, MarginBottom];
    Padding "padding" => [PaddingTop, PaddingRight, PaddingBottom, PaddingLeft];
    PaddingInline "padding-inline" => [PaddingLeft, PaddingRight];
    PaddingBlock "padding-block" => [PaddingTop, PaddingBottom];
    Inset "inset" => [Top, Right, Bottom, Left];
    InsetInline "inset-inline" => [Left, Right];
    InsetBlock "inset-block" => [Top, Bottom];
    BorderWidth "border-width" => [BorderTopWidth, BorderRightWidth, BorderBottomWidth, BorderLeftWidth];
    BorderStyle "border-style" => [BorderTopStyle, BorderRightStyle, BorderBottomStyle, BorderLeftStyle];
    BorderColor "border-color" => [BorderTopColor, BorderRightColor, BorderBottomColor, BorderLeftColor];
    BorderInlineWidth "border-inline-width" => [BorderLeftWidth, BorderRightWidth];
    BorderInlineStyle "border-inline-style" => [BorderLeftStyle, BorderRightStyle];
    BorderInlineColor "border-inline-color" => [BorderLeftColor, BorderRightColor];
    BorderBlockWidth "border-block-width" => [BorderTopWidth, BorderBottomWidth];
    BorderBlockStyle "border-block-style" => [BorderTopStyle, BorderBottomStyle];
    BorderBlockColor "border-block-color" => [BorderTopColor, BorderBottomColor];
    Border "border" => [
        BorderTopWidth, BorderTopStyle, BorderTopColor, BorderRightWidth, BorderRightStyle, BorderRightColor,
        BorderBottomWidth, BorderBottomStyle, BorderBottomColor, BorderLeftWidth, BorderLeftStyle, BorderLeftColor,
    ];
    BorderInline "border-inline" => [
        BorderLeftWidth, BorderLeftStyle, BorderLeftColor, BorderRightWidth, BorderRightStyle, BorderRightColor,
    ];
    BorderBlock "border-block" => [
        BorderTopWidth, BorderTopStyle, BorderTopColor, BorderBottomWidth, BorderBottomStyle, BorderBottomColor,
    ];
    BorderTop "border-top" | "border-block-start" => [BorderTopWidth, BorderTopStyle, BorderTopColor];
    BorderRight "border-right" | "border-inline-end" => [BorderRightWidth, BorderRightStyle, BorderRightColor];
    BorderBottom "border-bottom" | "border-block-end" => [BorderBottomWidth, BorderBottomStyle, BorderBottomColor];
    BorderLeft "border-left" | "border-inline-start" => [BorderLeftWidth, BorderLeftStyle, BorderLeftColor];
    Outline "outline" => [OutlineWidth, OutlineStyle, OutlineColor];
    BorderRadius "border-radius" | "-webkit-border-radius" | "-moz-border-radius" => [
        BorderTopLeftRadius, BorderTopRightRadius, BorderBottomRightRadius, BorderBottomLeftRadius,
    ];
    Background "background" => [
        BackgroundColor, BackgroundImage, BackgroundRepeat, BackgroundPosition, BackgroundSize,
        BackgroundAttachment, BackgroundOrigin, BackgroundClip,
    ];
    Font "font" => [
        FontStyle, FontVariantCaps, FontWeight, FontStretch, FontSize, LineHeight, FontFamily,
        FontVariantLigatures, FontVariantAlternates, FontVariantNumeric, FontVariantEastAsian,
        FontVariantPosition, FontVariantEmoji, FontKerning, FontFeatureSettings, FontVariationSettings, FontSizeAdjust, FontLanguageOverride,
        FontOpticalSizing,
    ];
    FontVariant "font-variant" => [
        FontVariantLigatures, FontVariantCaps, FontVariantAlternates, FontVariantNumeric,
        FontVariantEastAsian, FontVariantPosition, FontVariantEmoji,
    ];
    TextEmphasis "text-emphasis" | "-webkit-text-emphasis" => [TextEmphasisStyle, TextEmphasisColor];
    TextStroke "-webkit-text-stroke" => [TextStrokeWidth, TextStrokeColor];
    BorderImage "border-image" | "-webkit-border-image" => [
        BorderImageSource, BorderImageSlice, BorderImageWidth, BorderImageOutset, BorderImageRepeat,
    ];
    MaskBorder "mask-border" => [
        MaskBorderSource, MaskBorderSlice, MaskBorderWidth, MaskBorderOutset, MaskBorderRepeat, MaskBorderMode,
    ];
    Offset "offset" => [OffsetPosition, OffsetPath, OffsetDistance, OffsetRotate, OffsetAnchor];
    FontSynthesis "font-synthesis" => [FontSynthesisWeight, FontSynthesisStyle, FontSynthesisSmallCaps];
    ContainIntrinsicSize "contain-intrinsic-size" => [ContainIntrinsicWidth, ContainIntrinsicHeight];
    ListStyle "list-style" => [ListStyleType, ListStylePosition, ListStyleImage];
    Overflow "overflow" => [OverflowX, OverflowY];
    TextDecoration "text-decoration" | "-webkit-text-decoration" => [
        TextDecorationLine, TextDecorationStyle, TextDecorationColor, TextDecorationThickness,
    ];
    Flex "flex" | "-webkit-flex" => [FlexGrow, FlexShrink, FlexBasis];
    FlexFlow "flex-flow" | "-webkit-flex-flow" => [FlexDirection, FlexWrap];
    Gap "gap" | "grid-gap" => [RowGap, RowGapNormal, ColumnGap, ColumnGapNormal];
    RowGap "row-gap" | "grid-row-gap" => [RowGap, RowGapNormal];
    ColumnGap "column-gap" | "grid-column-gap" | "-webkit-column-gap" => [ColumnGap, ColumnGapNormal];
    Container "container" => [ContainerName, ContainerType];
    OverscrollBehavior "overscroll-behavior" => [OverscrollBehaviorX, OverscrollBehaviorY];
    ScrollMargin "scroll-margin" => [ScrollMarginTop, ScrollMarginRight, ScrollMarginBottom, ScrollMarginLeft];
    ScrollMarginInline "scroll-margin-inline" => [ScrollMarginLeft, ScrollMarginRight];
    ScrollMarginBlock "scroll-margin-block" => [ScrollMarginTop, ScrollMarginBottom];
    ScrollPadding "scroll-padding" => [ScrollPaddingTop, ScrollPaddingRight, ScrollPaddingBottom, ScrollPaddingLeft];
    ScrollPaddingInline "scroll-padding-inline" => [ScrollPaddingLeft, ScrollPaddingRight];
    ScrollPaddingBlock "scroll-padding-block" => [ScrollPaddingTop, ScrollPaddingBottom];
    ShortLineClamp "line-clamp" => [LineClamp, BlockEllipsis, Continue];
    OldLineClamp "-webkit-line-clamp" => [LineClamp, BlockEllipsis, Continue];
    TextBox "text-box" => [TextBoxTrim, TextBoxEdge];
    PositionTry "position-try" => [PositionTryOrder, PositionTryFallbacks];
    TextWrap "text-wrap" => [TextWrapMode, TextWrapStyle];
    WhiteSpace "white-space" => [WhiteSpace, TextWrapMode];
    PlaceContent "place-content" => [AlignContent, JustifyContent];
    PlaceItems "place-items" => [AlignItems, JustifyItems];
    PlaceSelf "place-self" => [AlignSelf, JustifySelf];
    GridRow "grid-row" => [GridRowStart, GridRowEnd];
    GridColumn "grid-column" => [GridColumnStart, GridColumnEnd];
    GridArea "grid-area" => [GridRowStart, GridColumnStart, GridRowEnd, GridColumnEnd];
    GridTemplate "grid-template" => [GridTemplateRows, GridTemplateColumns, GridTemplateAreas];
    Grid "grid" => [
        GridTemplateRows, GridTemplateColumns, GridTemplateAreas, GridAutoRows, GridAutoColumns, GridAutoFlow,
    ];
    ColumnRule "column-rule" | "-webkit-column-rule" => [ColumnRuleWidth, ColumnRuleStyle, ColumnRuleColor];
    Mask "mask" | "-webkit-mask" => [MaskImage, MaskRepeat, MaskPosition, MaskSize, MaskOrigin, MaskClip, MaskComposite];
    Animation "animation" | "-webkit-animation" => [
        AnimationName, AnimationDuration, AnimationTimingFunction, AnimationDelay, AnimationIterationCount,
        AnimationDirection, AnimationFillMode, AnimationPlayState, AnimationComposition,
        AnimationTimeline, AnimationRangeStart, AnimationRangeEnd,
    ];
    ScrollTimeline "scroll-timeline" => [ScrollTimelineName, ScrollTimelineAxis];
    ViewTimeline "view-timeline" => [ViewTimelineName, ViewTimelineAxis, ViewTimelineInset];
    AnimationRange "animation-range" => [AnimationRangeStart, AnimationRangeEnd];
    Transition "transition" | "-webkit-transition" => [
        TransitionProperty, TransitionDuration, TransitionTimingFunction, TransitionDelay, TransitionBehavior,
    ];
    Columns "columns" | "-webkit-columns" => [ColumnWidth, ColumnCount];
}

/// Other names for longhands. Logical properties map to their physical
/// counterparts in horizontal left-to-right text; see [`Flow`].
const ALIASES: &[(&str, PropertyId)] = &[
    ("word-wrap", P::OverflowWrap),
    ("page-break-before", P::BreakBefore),
    ("page-break-after", P::BreakAfter),
    ("page-break-inside", P::BreakInside),
    ("-webkit-column-break-before", P::BreakBefore),
    ("-webkit-column-break-after", P::BreakAfter),
    ("-webkit-column-break-inside", P::BreakInside),
    ("-webkit-margin-start", P::MarginLeft),
    ("-webkit-margin-end", P::MarginRight),
    ("-webkit-padding-start", P::PaddingLeft),
    ("-webkit-padding-end", P::PaddingRight),
    ("-webkit-logical-width", P::Width),
    ("-webkit-logical-height", P::Height),
    ("-webkit-min-logical-width", P::MinWidth),
    ("-webkit-min-logical-height", P::MinHeight),
    ("-webkit-max-logical-width", P::MaxWidth),
    ("-webkit-max-logical-height", P::MaxHeight),
    ("inline-size", P::Width),
    ("block-size", P::Height),
    ("min-inline-size", P::MinWidth),
    ("min-block-size", P::MinHeight),
    ("max-inline-size", P::MaxWidth),
    ("max-block-size", P::MaxHeight),
    ("margin-inline-start", P::MarginLeft),
    ("margin-inline-end", P::MarginRight),
    ("margin-block-start", P::MarginTop),
    ("margin-block-end", P::MarginBottom),
    ("padding-inline-start", P::PaddingLeft),
    ("padding-inline-end", P::PaddingRight),
    ("padding-block-start", P::PaddingTop),
    ("padding-block-end", P::PaddingBottom),
    ("inset-inline-start", P::Left),
    ("inset-inline-end", P::Right),
    ("inset-block-start", P::Top),
    ("inset-block-end", P::Bottom),
    ("border-inline-start-width", P::BorderLeftWidth),
    ("border-inline-end-width", P::BorderRightWidth),
    ("border-block-start-width", P::BorderTopWidth),
    ("border-block-end-width", P::BorderBottomWidth),
    ("border-inline-start-style", P::BorderLeftStyle),
    ("border-inline-end-style", P::BorderRightStyle),
    ("border-block-start-style", P::BorderTopStyle),
    ("border-block-end-style", P::BorderBottomStyle),
    ("border-inline-start-color", P::BorderLeftColor),
    ("border-inline-end-color", P::BorderRightColor),
    ("border-block-start-color", P::BorderTopColor),
    ("border-block-end-color", P::BorderBottomColor),
    ("border-start-start-radius", P::BorderTopLeftRadius),
    ("border-start-end-radius", P::BorderTopRightRadius),
    ("border-end-end-radius", P::BorderBottomRightRadius),
    ("border-end-start-radius", P::BorderBottomLeftRadius),
    ("overflow-inline", P::OverflowX),
    ("overflow-block", P::OverflowY),
    ("overscroll-behavior-inline", P::OverscrollBehaviorX),
    ("overscroll-behavior-block", P::OverscrollBehaviorY),
    ("scroll-margin-inline-start", P::ScrollMarginLeft),
    ("scroll-margin-inline-end", P::ScrollMarginRight),
    ("scroll-margin-block-start", P::ScrollMarginTop),
    ("scroll-margin-block-end", P::ScrollMarginBottom),
    ("scroll-padding-inline-start", P::ScrollPaddingLeft),
    ("scroll-padding-inline-end", P::ScrollPaddingRight),
    ("scroll-padding-block-start", P::ScrollPaddingTop),
    ("scroll-padding-block-end", P::ScrollPaddingBottom),
    ("contain-intrinsic-inline-size", P::ContainIntrinsicWidth),
    ("contain-intrinsic-block-size", P::ContainIntrinsicHeight),
    ("font-width", P::FontStretch),
    ("white-space-collapse", P::WhiteSpace),
    ("-moz-tab-size", P::TabSize),
    ("-moz-text-size-adjust", P::TextSizeAdjust),
    ("color-adjust", P::PrintColorAdjust),
    ("-moz-appearance", P::Appearance),
];

/// The other shorthands whose name says a side of the text, not of the box.
const LOGICAL_SHORTHANDS: &[&str] = &[
    "margin-inline",
    "margin-block",
    "padding-inline",
    "padding-block",
    "inset-inline",
    "inset-block",
    "scroll-margin-inline",
    "scroll-margin-block",
    "scroll-padding-inline",
    "scroll-padding-block",
    "border-inline",
    "border-block",
    "border-inline-width",
    "border-inline-style",
    "border-inline-color",
    "border-block-width",
    "border-block-style",
    "border-block-color",
    "border-inline-start",
    "border-inline-end",
    "border-block-start",
    "border-block-end",
];

/// How text runs on an element: what decides which sides its logical
/// properties set.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Flow {
    pub mode: WritingMode,
    pub direction: Direction,
}

impl Flow {
    /// The property to set for one that is written for horizontal text from
    /// left to right.
    pub fn physical(self, id: PropertyId) -> PropertyId {
        use WritingMode::*;
        let rtl = self.direction == Direction::Rtl;
        if self.mode == HorizontalTb && !rtl {
            return id;
        }
        // The sides 0 to 3 are top, right, bottom and left.
        let start = match self.mode {
            HorizontalTb => 3,
            VerticalRl | SidewaysRl | VerticalLr => 0,
            SidewaysLr => 2,
        };
        let inline = if rtl { (start + 2) % 4 } else { start };
        let block = match self.mode {
            HorizontalTb => 0,
            VerticalRl | SidewaysRl => 1,
            VerticalLr | SidewaysLr => 3,
        };
        let side = |s: usize| match s {
            0 => block,
            1 => (inline + 2) % 4,
            2 => (block + 2) % 4,
            _ => inline,
        };
        if let Some((g, s)) = place(SIDES, id) {
            return SIDES[g][side(s)];
        }
        if let Some((g, s)) = place(CORNERS, id) {
            // A corner is where the side with its number begins, clockwise.
            let (a, b) = match s {
                0 => (block, inline),
                1 => (block, side(1)),
                2 => (side(2), side(1)),
                _ => (side(2), inline),
            };
            let corner = match (a.min(b), a.max(b)) {
                (0, 3) => 0,
                (0, _) => 1,
                (1, _) => 2,
                _ => 3,
            };
            return CORNERS[g][corner];
        }
        match place(AXES, id) {
            Some((g, s)) if self.mode != HorizontalTb => AXES[g][1 - s],
            _ => id,
        }
    }
}

fn place<const N: usize>(groups: &[[PropertyId; N]], id: PropertyId) -> Option<(usize, usize)> {
    let find = |(g, ids): (usize, &[PropertyId; N])| Some((g, ids.iter().position(|&i| i == id)?));
    groups.iter().enumerate().find_map(find)
}

const SIDES: &[[PropertyId; 4]] = &[
    [P::MarginTop, P::MarginRight, P::MarginBottom, P::MarginLeft],
    [
        P::PaddingTop,
        P::PaddingRight,
        P::PaddingBottom,
        P::PaddingLeft,
    ],
    [P::Top, P::Right, P::Bottom, P::Left],
    [
        P::BorderTopWidth,
        P::BorderRightWidth,
        P::BorderBottomWidth,
        P::BorderLeftWidth,
    ],
    [
        P::BorderTopStyle,
        P::BorderRightStyle,
        P::BorderBottomStyle,
        P::BorderLeftStyle,
    ],
    [
        P::BorderTopColor,
        P::BorderRightColor,
        P::BorderBottomColor,
        P::BorderLeftColor,
    ],
    [
        P::ScrollMarginTop,
        P::ScrollMarginRight,
        P::ScrollMarginBottom,
        P::ScrollMarginLeft,
    ],
    [
        P::ScrollPaddingTop,
        P::ScrollPaddingRight,
        P::ScrollPaddingBottom,
        P::ScrollPaddingLeft,
    ],
];
const CORNERS: &[[PropertyId; 4]] = &[[
    P::BorderTopLeftRadius,
    P::BorderTopRightRadius,
    P::BorderBottomRightRadius,
    P::BorderBottomLeftRadius,
]];
const AXES: &[[PropertyId; 2]] = &[
    [P::Width, P::Height],
    [P::MinWidth, P::MinHeight],
    [P::MaxWidth, P::MaxHeight],
    [P::OverflowX, P::OverflowY],
    [P::ContainIntrinsicWidth, P::ContainIntrinsicHeight],
    [P::OverscrollBehaviorX, P::OverscrollBehaviorY],
];

impl Value {
    /// The same value for another property of the same kind.
    pub(crate) fn moved(self, to: PropertyId) -> Value {
        macro_rules! kinds {
            ($($($id:ident)|+;)*) => {
                match self {
                    $($(Value::$id(v))|+ => match to {
                        $(P::$id => Value::$id(v),)+
                        _ => unreachable!("a property of another kind"),
                    },)*
                    v => v,
                }
            };
        }
        if self.id() == to {
            return self;
        }
        kinds! {
            MarginTop | MarginRight | MarginBottom | MarginLeft;
            PaddingTop | PaddingRight | PaddingBottom | PaddingLeft;
            Top | Right | Bottom | Left;
            BorderTopWidth | BorderRightWidth | BorderBottomWidth | BorderLeftWidth;
            BorderTopStyle | BorderRightStyle | BorderBottomStyle | BorderLeftStyle;
            BorderTopColor | BorderRightColor | BorderBottomColor | BorderLeftColor;
            BorderTopLeftRadius | BorderTopRightRadius | BorderBottomRightRadius | BorderBottomLeftRadius;
            Width | Height;
            MinWidth | MinHeight;
            MaxWidth | MaxHeight;
            OverflowX | OverflowY;
            ContainIntrinsicWidth | ContainIntrinsicHeight;
            OverscrollBehaviorX | OverscrollBehaviorY;
            ScrollMarginTop | ScrollMarginRight | ScrollMarginBottom | ScrollMarginLeft;
            ScrollPaddingTop | ScrollPaddingRight | ScrollPaddingBottom | ScrollPaddingLeft;
        }
    }
}

/// Longhands that also exist with a `-webkit-` prefix.
const PREFIXED: &[PropertyId] = &[
    P::TextSizeAdjust,
    P::TextDecorationLine,
    P::TextDecorationStyle,
    P::TextDecorationColor,
    P::TextDecorationSkipInk,
    P::TextEmphasisStyle,
    P::TextEmphasisColor,
    P::TextEmphasisPosition,
    P::FontFeatureSettings,
    P::FontKerning,
    P::FontVariantLigatures,
    P::LineBreak,
    P::HyphenateCharacter,
    P::PrintColorAdjust,
    P::Perspective,
    P::PerspectiveOrigin,
    P::TransformStyle,
    P::BackfaceVisibility,
    P::BoxDecorationBreak,
    P::ShapeOutside,
    P::ShapeMargin,
    P::ShapeImageThreshold,
    P::Transform,
    P::TransformOrigin,
    P::BoxSizing,
    P::BoxShadow,
    P::Appearance,
    P::Hyphens,
    P::HyphenateCharacter,
    P::LineBreak,
    P::FlexDirection,
    P::FlexWrap,
    P::FlexGrow,
    P::FlexShrink,
    P::FlexBasis,
    P::JustifyContent,
    P::AlignContent,
    P::AlignItems,
    P::AlignSelf,
    P::Order,
    P::BackgroundSize,
    P::BackgroundClip,
    P::BackgroundOrigin,
    P::ColumnCount,
    P::ColumnWidth,
    P::ColumnFill,
    P::WritingMode,
    P::Opacity,
    P::BorderTopLeftRadius,
    P::BorderTopRightRadius,
    P::BorderBottomLeftRadius,
    P::BorderBottomRightRadius,
    P::MaskImage,
    P::MaskRepeat,
    P::MaskPosition,
    P::MaskPositionX,
    P::MaskPositionY,
    P::MaskSize,
    P::MaskOrigin,
    P::MaskClip,
    P::MaskComposite,
    P::ColumnRuleWidth,
    P::ColumnRuleStyle,
    P::ColumnRuleColor,
    P::ColumnSpan,
    P::UserSelect,
    P::Filter,
    P::BackdropFilter,
    P::ClipPath,
    P::TextOrientation,
    P::AnimationName,
    P::AnimationDuration,
    P::AnimationTimingFunction,
    P::AnimationIterationCount,
    P::AnimationDirection,
    P::AnimationPlayState,
    P::AnimationDelay,
    P::AnimationFillMode,
    P::TransitionProperty,
    P::TransitionDuration,
    P::TransitionTimingFunction,
    P::TransitionDelay,
];

impl Shorthand {
    /// So many of the longhands of `font` have a value in it.
    const FONT_SET: usize = 7;

    /// The longhands that `font` only resets.
    pub fn font_rest() -> &'static [PropertyId] {
        &Shorthand::Font.longhands()[Self::FONT_SET..]
    }
}

/// All names, in lower case.
struct Table {
    /// Positions in `entries` plus one, by hash; 0 is free.
    slots: Box<[u16]>,
    entries: Box<[Entry]>,
}

struct Entry {
    name: &'static str,
    property: Property,
    /// See [`Flow`].
    logical: bool,
    /// There is also one with `-webkit-` before it.
    prefixed: bool,
}

impl Table {
    /// Twice as many as there are names, at least.
    const SLOTS: usize = 1024;

    fn new() -> Table {
        // The value of the exception is only valid in the built-in sheet.
        let long = P::ALL.iter().filter(|id| {
            matches!(**id, P::QuirkyMargins | P::Overlay) || !id.name().starts_with("-lean-")
        });
        let long = long.filter(|id| crate::parse::CALC_SIZE || **id != P::InterpolateSize);
        let long = long.map(|&id| (id.name(), Property::Long(id)));
        let aliases = ALIASES.iter().map(|&(n, id)| (n, Property::Long(id)));
        let short = Shorthand::NAMES
            .iter()
            .map(|&(n, s)| (n, Property::Short(s)));
        // The later ones win.
        let all: HashMap<&'static str, Property> = long.chain(aliases).chain(short).collect();
        let mut table = Table {
            slots: vec![0; Self::SLOTS].into(),
            entries: Box::default(),
        };
        assert!(all.len() < Self::SLOTS / 4 * 3);
        let entry = |(name, property)| Entry {
            name,
            property,
            logical: Property::is_logical(name),
            prefixed: PREFIXED.iter().any(|id| id.name() == name),
        };
        table.entries = all.into_iter().map(entry).collect();
        for (i, e) in table.entries.iter().enumerate() {
            let mut at = Table::start(e.name);
            while table.slots[at] != 0 {
                at = (at + 1) % Self::SLOTS;
            }
            table.slots[at] = i as u16 + 1;
        }
        table
    }

    fn start(name: &str) -> usize {
        let mut h = Keyed::default();
        h.write(name.as_bytes());
        h.finish() as usize % Self::SLOTS
    }

    fn entry(&self, name: &str) -> Option<&Entry> {
        let mut at = Table::start(name);
        loop {
            // There are always free slots.
            let i = usize::from(self.slots[at]).checked_sub(1)?;
            let e = &self.entries[i];
            if e.name == name {
                return Some(e);
            }
            at = (at + 1) % Self::SLOTS;
        }
    }

    fn get(&self, name: &str) -> Option<(Property, bool)> {
        let own = self.entry(name).or_else(|| {
            let e = self.entry(name.strip_prefix("-webkit-")?)?;
            e.prefixed.then_some(e)
        })?;
        Some((own.property, own.logical))
    }
}

impl Property {
    /// Looks a name up, ASCII case-insensitively.
    pub fn from_name(name: &str) -> Option<Property> {
        Property::look_up(name).map(|p| p.0)
    }

    /// Also tells whether it is a logical property, see [`Flow`].
    pub fn look_up(name: &str) -> Option<(Property, bool)> {
        static TABLE: OnceLock<Table> = OnceLock::new();
        let table = TABLE.get_or_init(Table::new);
        match table.get(name) {
            None if name.bytes().any(|b| b.is_ascii_uppercase()) => {
                table.get(&name.to_ascii_lowercase())
            }
            found => found,
        }
    }

    /// Whether a name, in lower case, is that of a logical property.
    fn is_logical(name: &str) -> bool {
        // All names of these contain one of the words; that `ALIASES` maps
        // them makes a logical name differ from those of the longhands.
        let word = |w| name.split('-').any(|n| n == w);
        LOGICAL_SHORTHANDS.contains(&name)
            || ALIASES.iter().any(|a| a.0 == name)
                && (word("inline")
                    || word("block")
                    || word("logical")
                    || word("start")
                    || word("end"))
    }

    /// The longhands this property sets.
    pub fn for_each_longhand(self, mut f: impl FnMut(PropertyId)) {
        match self {
            Property::Long(id) => f(id),
            Property::Short(Shorthand::All) => P::ALL
                .iter()
                .copied()
                .filter(|&id| id != P::Direction && id.whole().is_none())
                .for_each(f),
            Property::Short(s) => s.longhands().iter().copied().for_each(f),
        }
    }

    /// The properties that a declaration of this one is kept as. They are the
    /// longhands, but for what `font` only resets there is one for all.
    pub fn for_each_declared(self, mut f: impl FnMut(PropertyId)) {
        match self {
            Property::Short(Shorthand::Font) => {
                let (set, _) = Shorthand::Font.longhands().split_at(Shorthand::FONT_SET);
                set.iter().copied().for_each(&mut f);
                f(P::FontRest);
            }
            _ => self.for_each_longhand(f),
        }
    }

    /// Properties that take unitless lengths and hashless colours in quirks mode.
    fn is_quirky(self) -> bool {
        use Property::{Long, Short};
        matches!(
            self,
            Short(
                Shorthand::Margin
                    | Shorthand::Padding
                    | Shorthand::BorderWidth
                    | Shorthand::BorderColor
            ) | Long(
                P::MarginTop
                    | P::MarginRight
                    | P::MarginBottom
                    | P::MarginLeft
                    | P::PaddingTop
                    | P::PaddingRight
                    | P::PaddingBottom
                    | P::PaddingLeft
                    | P::Width
                    | P::Height
                    | P::MinWidth
                    | P::MinHeight
                    | P::MaxWidth
                    | P::MaxHeight
                    | P::Top
                    | P::Right
                    | P::Bottom
                    | P::Left
                    | P::FontSize
                    | P::LetterSpacing
                    | P::WordSpacing
                    | P::TextIndent
                    | P::VerticalAlign
                    | P::BorderSpacing
                    | P::BorderTopWidth
                    | P::BorderRightWidth
                    | P::BorderBottomWidth
                    | P::BorderLeftWidth
                    | P::Color
                    | P::BackgroundColor
                    | P::BorderTopColor
                    | P::BorderRightColor
                    | P::BorderBottomColor
                    | P::BorderLeftColor
            )
        )
    }
}

/// Parses a complete value and appends the longhand values it sets.
pub(crate) fn parse_property(
    property: Property,
    text: &str,
    cx: &Cx,
    out: &mut Vec<Value>,
) -> Res<()> {
    let start = out.len();
    cx.unitless.set(cx.env.quirks && property.is_quirky());
    let mut input = Parser::new(text);
    let result = match property {
        Property::Long(id) => parse_longhand(id, &mut input, cx).map(|v| out.push(v)),
        Property::Short(s) => parse_shorthand(s, &mut input, cx, out),
    };
    let result = result.and_then(|()| input.expect_exhausted().map_err(ParseError::from));
    if result.is_err() {
        out.truncate(start);
    }
    result
}

fn parse_shorthand(s: Shorthand, i: &mut Parser, cx: &Cx, out: &mut Vec<Value>) -> Res<()> {
    use Shorthand as S;
    let ids = s.longhands();
    match s {
        S::All => err(),
        // One to four values: top, right, bottom, left.
        S::Margin
        | S::Padding
        | S::Inset
        | S::ScrollMargin
        | S::ScrollPadding
        | S::BorderWidth
        | S::BorderStyle
        | S::BorderColor => {
            // Each side has its own `Value` variant, so parse per side,
            // rereading the source for the values that are repeated.
            let state = i.state();
            let mut count = 0;
            while count < 4 && !i.is_exhausted() {
                parse_longhand(ids[0], i, cx)?;
                count += 1;
            }
            if count == 0 {
                return err();
            }
            let end = i.state();
            let is_modern = matches!(s, S::BorderColor) && cx.modern.get();
            let mut exact = Vec::new();
            for (side, id) in ids.iter().enumerate() {
                let source = match (count, side) {
                    (1, _) => 0,
                    (2, _) => side % 2,
                    (3, 3) => 1,
                    _ => side,
                };
                i.reset(&state);
                for _ in 0..source {
                    parse_longhand(ids[0], i, cx)?;
                }
                cx.exact.take();
                out.push(parse_longhand(*id, i, cx)?);
                if is_modern {
                    let own = cx.exact.take().pop();
                    exact.push(own.unwrap_or(Exact::of(Rgba::TRANSPARENT)));
                }
            }
            cx.exact.set(exact);
            i.reset(&end);
            Ok(())
        }
        // One or two values.
        S::MarginInline
        | S::MarginBlock
        | S::PaddingInline
        | S::PaddingBlock
        | S::InsetInline
        | S::InsetBlock
        | S::BorderInlineWidth
        | S::BorderInlineStyle
        | S::BorderInlineColor
        | S::BorderBlockWidth
        | S::BorderBlockStyle
        | S::BorderBlockColor
        | S::Overflow
        | S::OverscrollBehavior
        | S::ScrollMarginInline
        | S::ScrollMarginBlock
        | S::ScrollPaddingInline
        | S::ScrollPaddingBlock
        | S::PlaceContent
        | S::PlaceItems
        | S::PlaceSelf => {
            let state = i.state();
            let first = parse_longhand(ids[0], i, cx)?;
            let baseline = matches!(
                first,
                Value::AlignContent(Align::Baseline | Align::LastBaseline)
            );
            out.push(first);
            if i.is_exhausted() {
                if baseline {
                    out.push(Value::JustifyContent(Align::Start));
                    return Ok(());
                }
                i.reset(&state);
            }
            out.push(parse_longhand(ids[1], i, cx)?);
            Ok(())
        }
        S::Gap | S::RowGap | S::ColumnGap => {
            let gap = |i: &mut Parser| -> Res<(LengthPercentage, bool)> {
                let normal = i.try_parse(|i| i.expect_ident_matching("normal")).is_ok();
                Ok(match normal {
                    true => (LengthPercentage::ZERO, true),
                    false => (p::gap(i, cx)?, false),
                })
            };
            let state = i.state();
            if s != S::ColumnGap {
                let (gap, normal) = gap(i)?;
                out.extend([Value::RowGap(gap), Value::RowGapNormal(normal)]);
                if s == S::RowGap {
                    return Ok(());
                }
                if i.is_exhausted() {
                    i.reset(&state);
                }
            }
            let (gap, normal) = gap(i)?;
            out.extend([Value::ColumnGap(gap), Value::ColumnGapNormal(normal)]);
            Ok(())
        }
        S::Container => {
            out.push(Value::ContainerName(p::container_name(i, cx)?));
            let kind = match i.try_parse(|i| i.expect_delim('/')).is_ok() {
                true => p::container_type(i, cx)?,
                false => ContainerType::Normal,
            };
            out.push(Value::ContainerType(kind));
            Ok(())
        }
        S::PositionTry => {
            let order = i.try_parse(|i| crate::anchor::position_try_order(i, cx));
            out.push(Value::PositionTryOrder(
                order.unwrap_or(PositionTryOrder::Normal),
            ));
            let all = crate::anchor::position_try_fallbacks(i, cx)?;
            out.push(Value::PositionTryFallbacks(all));
            Ok(())
        }
        S::ShortLineClamp | S::OldLineClamp => {
            let old = s == S::OldLineClamp;
            let dots = || Some("\u{2026}".into());
            let (mut lines, mut ellipsis, mut rest) = (None, None, Continue::Normal);
            if !p::try_word(i, "none") {
                if old {
                    lines = Some(match p::max_lines(i, cx)? {
                        MaxLines::Count(n) => MaxLines::Count(n),
                        _ => return err(),
                    });
                } else {
                    // `auto` and a number may have the ellipsis between them.
                    let (mut n, mut auto) = (None, false);
                    loop {
                        if !auto && p::try_word(i, "auto") {
                            auto = true;
                        } else if !set(&mut n, i, |i| match p::integer(i, cx)? {
                            n if n > 0 => Ok(n as u32),
                            _ => err(),
                        }) && !set(&mut ellipsis, i, |i| p::block_ellipsis(i, cx))
                        {
                            break;
                        }
                    }
                    if !auto && n.is_none() && ellipsis.is_none() {
                        return err();
                    }
                    lines = Some(match n {
                        None => MaxLines::Auto,
                        Some(n) if auto => MaxLines::CountOrAuto(n),
                        Some(n) => MaxLines::Count(n),
                    });
                }
                let legacy = !old && p::try_word(i, "-webkit-legacy");
                rest = match old || legacy {
                    true => Continue::Legacy,
                    false => Continue::Collapse,
                };
                ellipsis = ellipsis.or_else(|| Some(dots()));
            }
            let lines = lines.unwrap_or_default();
            out.extend([
                Value::LineClamp(lines),
                Value::BlockEllipsis(ellipsis.flatten()),
                Value::Continue(rest),
            ]);
            Ok(())
        }
        S::TextWrap => {
            let (mut mode, mut style) = (None, None);
            while set(&mut mode, i, |i| p::text_wrap_mode(i, cx))
                || set(&mut style, i, |i| p::text_wrap_style(i, cx))
            {}
            if mode.is_none() && style.is_none() {
                return err();
            }
            out.extend([
                Value::TextWrapMode(mode.unwrap_or(TextWrapMode::Wrap)),
                Value::TextWrapStyle(style.unwrap_or(TextWrapStyle::Auto)),
            ]);
            Ok(())
        }
        S::WhiteSpace => {
            let (mut kind, mut mode) = (None, None);
            loop {
                let known = [
                    ("collapse", WhiteSpace::Normal),
                    ("preserve", WhiteSpace::PreWrap),
                    ("preserve-breaks", WhiteSpace::PreLine),
                ];
                if set(&mut mode, i, |i| p::text_wrap_mode(i, cx)) {
                    continue;
                }
                let word = known.iter().find(|k| kind.is_none() && try_word(i, k.0));
                match word {
                    Some(k) => kind = Some(k.1),
                    None => break,
                }
            }
            if kind.is_none() && mode.is_none() {
                kind = Some(p::white_space(i, cx)?);
            }
            // `nowrap` alone was taken as whether lines wrap, which is the same.
            let kind = kind.unwrap_or(WhiteSpace::Normal);
            let own = match kind {
                WhiteSpace::Nowrap | WhiteSpace::Pre => TextWrapMode::Nowrap,
                _ => TextWrapMode::Wrap,
            };
            let mode = mode.unwrap_or(own);
            let kind = match (kind, mode) {
                (WhiteSpace::Normal, TextWrapMode::Nowrap) => WhiteSpace::Nowrap,
                (WhiteSpace::PreWrap, TextWrapMode::Nowrap) => WhiteSpace::Pre,
                (kind, _) => kind,
            };
            out.extend([Value::WhiteSpace(kind), Value::TextWrapMode(mode)]);
            Ok(())
        }
        S::TextEmphasis => {
            let (mut style, mut color) = (None, None);
            while set(&mut style, i, |i| x::emphasis_style(i, cx))
                || set(&mut color, i, |i| p::color(i, cx))
            {}
            if style.is_none() && color.is_none() {
                return err();
            }
            out.push(Value::TextEmphasisStyle(
                style.unwrap_or(EmphasisStyle::None),
            ));
            out.push(Value::TextEmphasisColor(color.unwrap_or(Color::Current)));
            Ok(())
        }
        S::TextStroke => {
            let (mut width, mut color) = (None, None);
            while set(&mut width, i, |i| p::line_width(i, cx))
                || set(&mut color, i, |i| p::color(i, cx))
            {}
            if width.is_none() && color.is_none() {
                return err();
            }
            out.push(Value::TextStrokeWidth(width.unwrap_or(0.0)));
            out.push(Value::TextStrokeColor(color.unwrap_or(Color::Current)));
            Ok(())
        }
        S::TextBox => {
            let (mut trim, mut edge) = (None, None);
            if !try_word(i, "normal") {
                while set(&mut trim, i, |i| p::text_box_trim(i, cx))
                    || set(&mut edge, i, |i| x::text_box_edge(i, cx))
                {}
                if trim.is_none() && edge.is_none() {
                    return err();
                }
                trim = trim.or(Some(TextBoxTrim::TrimBoth));
            }
            out.push(Value::TextBoxTrim(trim.unwrap_or(TextBoxTrim::None)));
            out.push(Value::TextBoxEdge(edge.unwrap_or_default()));
            Ok(())
        }
        S::BorderImage | S::MaskBorder => image_border(s == S::MaskBorder, i, cx, out),
        S::Offset => {
            let position = i.try_parse(|i| x::offset_position(i, cx)).ok();
            let path = i.try_parse(|i| x::offset_path(i, cx)).ok();
            if position.is_none() && path.is_none() {
                return err();
            }
            let (mut distance, mut turn, mut anchor) = (None, None, None);
            if path.is_some() {
                while set(&mut distance, i, |i| p::length_percentage(i, cx))
                    || set(&mut turn, i, |i| x::offset_rotate(i, cx))
                {}
            }
            if slash(i) {
                anchor = x::auto_position(i, cx)?;
            }
            let turn = turn.unwrap_or(OffsetRotate {
                auto: true,
                angle: 0.0,
            });
            out.extend([
                Value::OffsetPosition(position.unwrap_or(OffsetPosition::Normal)),
                Value::OffsetPath(path.flatten()),
                Value::OffsetDistance(distance.unwrap_or(LengthPercentage::ZERO)),
                Value::OffsetRotate(turn),
                Value::OffsetAnchor(anchor),
            ]);
            Ok(())
        }
        S::Border
        | S::BorderInline
        | S::BorderBlock
        | S::BorderTop
        | S::BorderRight
        | S::BorderBottom
        | S::BorderLeft
        | S::ColumnRule
        | S::Outline => {
            let read = match s {
                S::Outline => p::outline_style,
                _ => p::border_style,
            };
            let (width, style, color) = line(i, cx, read)?;
            for id in ids {
                out.push(line_value(*id, width, style, color));
            }
            Ok(())
        }
        S::Animation => crate::motion::animation(i, cx, out),
        S::AnimationRange => crate::motion::animation_range(i, cx, out),
        S::ScrollTimeline => crate::timelines::declared(i, cx, false, out),
        S::ViewTimeline => crate::timelines::declared(i, cx, true, out),
        S::Transition => crate::motion::transition(i, cx, out),
        S::BorderRadius => border_radius(i, cx, out),
        S::Background => background(i, cx, out),
        S::Mask => mask(i, cx, out),
        S::Font => {
            font(i, cx, out)?;
            // What the shorthand cannot say goes back to the start.
            out.push(Value::FontRest(false));
            Ok(())
        }
        S::FontVariant => {
            let (mut ligatures, mut numeric) = (LigatureSet::NONE, NumericSet::NONE);
            let (mut asian, mut caps) = (EastAsianSet::NONE, None);
            let (mut position, mut emoji, mut forms) = (None, None, None);
            if !try_word(i, "normal") {
                let mut any = false;
                // `none` is about ligatures, and stands alone.
                while ligatures.add(i)
                    || numeric.add(i)
                    || asian.add(i)
                    || set(&mut caps, i, |i| p::font_variant_caps(i, cx))
                    || set(&mut position, i, |i| p::font_variant_position(i, cx))
                    || set(&mut emoji, i, |i| p::font_variant_emoji(i, cx))
                    || set(&mut forms, i, |i| p::font_variant_alternates(i, cx))
                {
                    if ligatures.has("none") {
                        if any {
                            return err();
                        }
                        any = true;
                        break;
                    }
                    any = true;
                }
                let normal = caps == Some(FontVariantCaps::Normal)
                    || position == Some(FontVariantPosition::Normal)
                    || emoji == Some(FontVariantEmoji::Normal)
                    || forms == Some(FontVariantAlternates::Normal);
                if !any || normal {
                    return err();
                }
            }
            out.extend([
                Value::FontVariantLigatures(ligatures),
                Value::FontVariantCaps(caps.unwrap_or(FontVariantCaps::Normal)),
                Value::FontVariantNumeric(numeric),
                Value::FontVariantEastAsian(asian),
                Value::FontVariantPosition(position.unwrap_or(FontVariantPosition::Normal)),
                Value::FontVariantEmoji(emoji.unwrap_or(FontVariantEmoji::Normal)),
                Value::FontVariantAlternates(forms.unwrap_or(FontVariantAlternates::Normal)),
            ]);
            Ok(())
        }
        S::FontSynthesis => {
            let mut on = [FontSynthesis::None; 3];
            if !try_word(i, "none") {
                while let Ok(word) = i.expect_ident_cloned() {
                    let all = ["weight", "style", "small-caps", "position"];
                    match all.iter().position(|a| word.eq_ignore_ascii_case(a)) {
                        // Only superscripts would need it.
                        Some(3) => {}
                        Some(n) if on[n] == FontSynthesis::None => on[n] = FontSynthesis::Auto,
                        _ => return err(),
                    }
                }
            }
            out.extend([
                Value::FontSynthesisWeight(on[0]),
                Value::FontSynthesisStyle(on[1]),
                Value::FontSynthesisSmallCaps(on[2]),
            ]);
            Ok(())
        }
        S::ContainIntrinsicSize => {
            let w = p::intrinsic_length(i, cx)?;
            let h = i.try_parse(|i| p::intrinsic_length(i, cx)).unwrap_or(w);
            out.extend([
                Value::ContainIntrinsicWidth(w),
                Value::ContainIntrinsicHeight(h),
            ]);
            Ok(())
        }
        S::ListStyle => list_style(i, cx, out),
        S::TextDecoration => {
            let mut line = None;
            let mut style = None;
            let mut color = None;
            let mut thick = None;
            while !i.is_exhausted() {
                if set(&mut line, i, |i| p::text_decoration_line(i, cx))
                    || set(&mut style, i, |i| p::text_decoration_style(i, cx))
                    || set(&mut thick, i, |i| p::thickness(i, cx))
                    || set(&mut color, i, |i| p::color(i, cx))
                {
                    continue;
                }
                return err();
            }
            if line.is_none() && style.is_none() && color.is_none() && thick.is_none() {
                return err();
            }
            out.push(Value::TextDecorationLine(line.unwrap_or_default()));
            out.push(Value::TextDecorationStyle(
                style.unwrap_or(TextDecorationStyle::Solid),
            ));
            out.push(Value::TextDecorationColor(color.unwrap_or(Color::Current)));
            out.push(Value::TextDecorationThickness(thick.flatten()));
            Ok(())
        }
        S::Flex => flex(i, cx, out),
        S::FlexFlow => {
            let mut dir = None;
            let mut wrap = None;
            while set(&mut dir, i, |i| p::flex_direction(i, cx))
                || set(&mut wrap, i, |i| p::flex_wrap(i, cx))
            {}
            if dir.is_none() && wrap.is_none() {
                return err();
            }
            out.push(Value::FlexDirection(dir.unwrap_or(FlexDirection::Row)));
            out.push(Value::FlexWrap(wrap.unwrap_or(FlexWrap::Nowrap)));
            Ok(())
        }
        S::GridRow | S::GridColumn => {
            let (start, end) = {
                let start = p::grid_line(i, cx)?;
                let end = if slash(i) {
                    p::grid_line(i, cx)?
                } else {
                    implied_line(&start)
                };
                (start, end)
            };
            if s == S::GridRow {
                out.extend([Value::GridRowStart(start), Value::GridRowEnd(end)]);
            } else {
                out.extend([Value::GridColumnStart(start), Value::GridColumnEnd(end)]);
            }
            Ok(())
        }
        S::GridArea => {
            let row_start = p::grid_line(i, cx)?;
            let mut next = |or: &GridLine| {
                if slash(i) {
                    p::grid_line(i, cx)
                } else {
                    Ok(implied_line(or))
                }
            };
            let column_start = next(&row_start)?;
            let row_end = next(&row_start)?;
            let column_end = next(&column_start)?;
            out.extend([
                Value::GridRowStart(row_start),
                Value::GridColumnStart(column_start),
                Value::GridRowEnd(row_end),
                Value::GridColumnEnd(column_end),
            ]);
            Ok(())
        }
        S::GridTemplate => grid_template(i, cx, out),
        S::Grid => grid(i, cx, out),
        S::Columns => {
            let (mut width, mut count, mut autos) = (None, None, 0);
            while !i.is_exhausted() {
                if try_word(i, "auto") {
                    autos += 1;
                } else if !(set(&mut count, i, |i| p::column_count(i, cx))
                    || set(&mut width, i, |i| p::column_width(i, cx)))
                {
                    return err();
                }
            }
            let given = usize::from(width.is_some()) + usize::from(count.is_some());
            if !(1..=2).contains(&(autos + given)) {
                return err();
            }
            out.push(Value::ColumnWidth(width.flatten()));
            out.push(Value::ColumnCount(count.flatten()));
            Ok(())
        }
    }
}

/// Fills an empty slot if the input continues with such a value.
fn set<T>(slot: &mut Option<T>, input: &mut Parser, f: impl FnOnce(&mut Parser) -> Res<T>) -> bool {
    if slot.is_none() {
        *slot = input.try_parse(f).ok();
        return slot.is_some();
    }
    false
}

fn slash(input: &mut Parser) -> bool {
    input.try_parse(|i| i.expect_delim('/')).is_ok()
}

/// An omitted end line repeats a name and is `auto` otherwise.
fn implied_line(start: &GridLine) -> GridLine {
    match start {
        GridLine::Named(name, 0) => GridLine::Named(name.clone(), 0),
        _ => GridLine::Auto,
    }
}

/// `<width> || <style> || <color>`, for borders and outlines, which have
/// different styles.
fn line(
    i: &mut Parser,
    cx: &Cx,
    read: fn(&mut Parser, &Cx) -> Res<BorderStyle>,
) -> Res<(f32, BorderStyle, Color)> {
    let (mut width, mut style, mut color) = (None, None, None);
    let mut any = false;
    while !i.is_exhausted() {
        if set(&mut width, i, |i| p::line_width(i, cx))
            || set(&mut style, i, |i| read(i, cx))
            || set(&mut color, i, |i| p::color(i, cx))
        {
            any = true;
            continue;
        }
        return err();
    }
    if !any {
        return err();
    }
    Ok((
        width.unwrap_or(3.0),
        style.unwrap_or(BorderStyle::None),
        color.unwrap_or(Color::Current),
    ))
}

fn line_value(id: PropertyId, w: f32, s: BorderStyle, c: Color) -> Value {
    match id {
        P::BorderTopWidth => Value::BorderTopWidth(w),
        P::BorderRightWidth => Value::BorderRightWidth(w),
        P::BorderBottomWidth => Value::BorderBottomWidth(w),
        P::BorderLeftWidth => Value::BorderLeftWidth(w),
        P::BorderTopStyle => Value::BorderTopStyle(s),
        P::BorderRightStyle => Value::BorderRightStyle(s),
        P::BorderBottomStyle => Value::BorderBottomStyle(s),
        P::BorderLeftStyle => Value::BorderLeftStyle(s),
        P::BorderTopColor => Value::BorderTopColor(c),
        P::BorderRightColor => Value::BorderRightColor(c),
        P::BorderBottomColor => Value::BorderBottomColor(c),
        P::BorderLeftColor => Value::BorderLeftColor(c),
        P::OutlineWidth => Value::OutlineWidth(w),
        P::OutlineStyle => Value::OutlineStyle(s),
        P::ColumnRuleWidth => Value::ColumnRuleWidth(w),
        P::ColumnRuleStyle => Value::ColumnRuleStyle(s),
        P::ColumnRuleColor => Value::ColumnRuleColor(c),
        _ => Value::OutlineColor(c),
    }
}

fn border_radius(i: &mut Parser, cx: &Cx, out: &mut Vec<Value>) -> Res<()> {
    let [a, b, c, d] = p::corners(i, cx)?;
    out.extend([
        Value::BorderTopLeftRadius(a),
        Value::BorderTopRightRadius(b),
        Value::BorderBottomRightRadius(c),
        Value::BorderBottomLeftRadius(d),
    ]);
    Ok(())
}

const REPEAT: BackgroundRepeat = BackgroundRepeat {
    x: RepeatMode::Repeat,
    y: RepeatMode::Repeat,
};
const CORNER: Position2D = Position2D {
    x: LengthPercentage::Percent(0.0),
    y: LengthPercentage::Percent(0.0),
};
const AUTO_SIZE: BackgroundSize = BackgroundSize::Size(LengthOrAuto::Auto, LengthOrAuto::Auto);

/// Empties a list that says no more than the initial value. Others stay even
/// without an image: a later `background-image` may bring one.
fn clear_initial<T: PartialEq>(list: &mut Vec<T>, initial: &T) {
    if list.iter().all(|v| v == initial) {
        list.clear();
    }
}

fn background(i: &mut Parser, cx: &Cx, out: &mut Vec<Value>) -> Res<()> {
    let mut color = None;
    let (mut images, mut repeats, mut positions, mut sizes) = (vec![], vec![], vec![], vec![]);
    let (mut attachments, mut origins, mut clips) = (vec![], vec![], vec![]);
    i.parse_comma_separated(|i| -> Res<()> {
        if color.is_some() {
            // Only the last layer may have a colour.
            return err();
        }
        let (mut image, mut repeat, mut position, mut size) = (None, None, None, None);
        let (mut attachment, mut origin, mut clip) = (None, None, None);
        let mut any = false;
        while !i.is_exhausted() {
            if set(&mut position, i, |i| p::layer_position(i, cx)) {
                if slash(i) {
                    size = Some(p::background_size(i, cx)?);
                }
            } else if !(set(&mut image, i, |i| p::image(i, cx))
                || set(&mut repeat, i, |i| p::background_repeat(i, cx))
                || set(&mut attachment, i, |i| p::background_attachment(i, cx))
                || set(&mut origin, i, |i| p::background_box(i, cx))
                || set(&mut clip, i, |i| p::background_box(i, cx))
                || set(&mut color, i, |i| p::color(i, cx)))
            {
                return err();
            }
            any = true;
        }
        if !any {
            return err();
        }
        images.push(image.unwrap_or(BackgroundImage::None));
        repeats.push(repeat.unwrap_or(REPEAT));
        positions.push(position.unwrap_or(CORNER));
        sizes.push(size.unwrap_or(AUTO_SIZE));
        attachments.push(attachment.unwrap_or(BackgroundAttachment::Scroll));
        clips.push(clip.or(origin).unwrap_or(BackgroundBox::BorderBox));
        origins.push(origin.unwrap_or(BackgroundBox::PaddingBox));
        Ok(())
    })?;
    // Most backgrounds are just a colour; initial values allocate nothing.
    if images.iter().all(|i| *i == BackgroundImage::None) {
        images.clear();
        clear_initial(&mut repeats, &REPEAT);
        clear_initial(&mut positions, &CORNER);
        clear_initial(&mut sizes, &AUTO_SIZE);
        clear_initial(&mut attachments, &BackgroundAttachment::Scroll);
        clear_initial(&mut origins, &BackgroundBox::PaddingBox);
        clear_initial(&mut clips, &BackgroundBox::BorderBox);
    }
    out.extend([
        Value::BackgroundColor(color.unwrap_or(Color::TRANSPARENT)),
        Value::BackgroundImage(images.into()),
        Value::BackgroundRepeat(repeats.into()),
        Value::BackgroundPosition(positions.into()),
        Value::BackgroundSize(sizes.into()),
        Value::BackgroundAttachment(attachments.into()),
        Value::BackgroundOrigin(origins.into()),
        Value::BackgroundClip(clips.into()),
    ]);
    Ok(())
}

fn mask(i: &mut Parser, cx: &Cx, out: &mut Vec<Value>) -> Res<()> {
    // Accepted, but masks always go by their alpha.
    const MODES: [&str; 3] = ["alpha", "luminance", "match-source"];
    let (mut images, mut repeats, mut positions, mut sizes) = (vec![], vec![], vec![], vec![]);
    let (mut origins, mut clips, mut composites) = (vec![], vec![], vec![]);
    i.parse_comma_separated(|i| -> Res<()> {
        let (mut image, mut repeat, mut position, mut size) = (None, None, None, None);
        let (mut origin, mut clip, mut composite, mut mode) = (None, None, None, None);
        let mut any = false;
        while !i.is_exhausted() {
            if set(&mut position, i, |i| p::position_2d(i, cx)) {
                if slash(i) {
                    size = Some(p::background_size(i, cx)?);
                }
            } else if !(set(&mut image, i, |i| p::image(i, cx))
                || set(&mut repeat, i, |i| p::background_repeat(i, cx))
                || set(&mut origin, i, |i| p::mask_box(i, cx))
                || set(&mut clip, i, |i| p::mask_box(i, cx))
                || set(&mut composite, i, |i| p::mask_composite(i, cx))
                || set(&mut mode, i, |i| {
                    match MODES.iter().any(|m| try_word(i, m)) {
                        true => Ok(()),
                        false => err(),
                    }
                }))
            {
                return err();
            }
            any = true;
        }
        if !any {
            return err();
        }
        images.push(image.unwrap_or(BackgroundImage::None));
        repeats.push(repeat.unwrap_or(REPEAT));
        positions.push(position.unwrap_or(CORNER));
        sizes.push(size.unwrap_or(AUTO_SIZE));
        clips.push(clip.or(origin).unwrap_or(BackgroundBox::BorderBox));
        origins.push(origin.unwrap_or(BackgroundBox::BorderBox));
        composites.push(composite.unwrap_or(MaskComposite::Add));
        Ok(())
    })?;
    clear_initial(&mut composites, &MaskComposite::Add);
    if images.iter().all(|i| *i == BackgroundImage::None) {
        images.clear();
        clear_initial(&mut repeats, &REPEAT);
        clear_initial(&mut positions, &CORNER);
        clear_initial(&mut sizes, &AUTO_SIZE);
        clear_initial(&mut origins, &BackgroundBox::BorderBox);
        clear_initial(&mut clips, &BackgroundBox::BorderBox);
    }
    out.extend([
        Value::MaskImage(images.into()),
        Value::MaskRepeat(repeats.into()),
        Value::MaskPosition(positions.into()),
        Value::MaskSize(sizes.into()),
        Value::MaskOrigin(origins.into()),
        Value::MaskClip(clips.into()),
        Value::MaskComposite(composites.into()),
    ]);
    Ok(())
}

/// `border-image` and `mask-border`.
fn image_border(mask: bool, i: &mut Parser, cx: &Cx, out: &mut Vec<Value>) -> Res<()> {
    let (mut source, mut slice, mut repeat, mut mode) = (None, None, None, None);
    let (mut width, mut outset) = (None, None);
    let mut any = false;
    loop {
        if set(&mut slice, i, |i| x::image_slice(i, cx)) {
            if slash(i) {
                width = i.try_parse(|i| x::image_width(i, cx)).ok();
                if slash(i) {
                    outset = Some(x::image_outset(i, cx)?);
                } else if width.is_none() {
                    return err();
                }
            }
        } else if !(set(&mut source, i, |i| x::image_source(i, cx))
            || set(&mut repeat, i, |i| x::image_repeat(i, cx))
            || mask && set(&mut mode, i, |i| p::mask_border_mode(i, cx)))
        {
            break;
        }
        any = true;
    }
    if !any {
        return err();
    }
    let source = source.unwrap_or(BackgroundImage::None);
    let repeat = repeat.unwrap_or(ImageRepeat {
        x: BorderRepeat::Stretch,
        y: BorderRepeat::Stretch,
    });
    let outset = outset.unwrap_or(ImageSides::All(ImageSide::Number(0.0)));
    if mask {
        out.extend([
            Value::MaskBorderSource(source),
            Value::MaskBorderSlice(slice.unwrap_or(ImageSlice::NOTHING)),
            Value::MaskBorderWidth(width.unwrap_or(ImageSides::All(ImageSide::Auto))),
            Value::MaskBorderOutset(outset),
            Value::MaskBorderRepeat(repeat),
            Value::MaskBorderMode(mode.unwrap_or(MaskBorderMode::Alpha)),
        ]);
    } else {
        // `border` should reset these, too, but does not: every border on a
        // page would have to pay for it.
        out.extend([
            Value::BorderImageSource(source),
            Value::BorderImageSlice(slice.unwrap_or(ImageSlice::FULL)),
            Value::BorderImageWidth(width.unwrap_or(ImageSides::All(ImageSide::Number(1.0)))),
            Value::BorderImageOutset(outset),
            Value::BorderImageRepeat(repeat),
        ]);
    }
    Ok(())
}

fn font(i: &mut Parser, cx: &Cx, out: &mut Vec<Value>) -> Res<()> {
    const SYSTEM: [&str; 6] = [
        "caption",
        "icon",
        "menu",
        "message-box",
        "small-caption",
        "status-bar",
    ];
    let system = i.try_parse(|i| {
        p::ident(i, |s| {
            SYSTEM
                .iter()
                .any(|k| s.eq_ignore_ascii_case(k))
                .then_some(())
        })
    });
    if system.is_ok() {
        out.extend([
            Value::FontStyle(FontStyle::Normal),
            Value::FontVariantCaps(FontVariantCaps::Normal),
            Value::FontWeight(400),
            Value::FontStretch(1.0),
            Value::FontSize(40.0 / 3.0),
            Value::LineHeight(LineHeight::Normal),
            Value::FontFamily(vec![FontFamily::SystemUi].into()),
        ]);
        return Ok(());
    }
    let (mut style, mut caps, mut weight, mut stretch) = (None, None, None, None);
    for _ in 0..4 {
        if try_word(i, "normal") {
            continue;
        }
        let _ = set(&mut style, i, |i| p::font_style(i, cx))
            || set(&mut caps, i, |i| match try_word(i, "small-caps") {
                // The others are newer than the shorthand.
                true => Ok(FontVariantCaps::SmallCaps),
                false => err(),
            })
            || set(&mut weight, i, |i| p::font_weight(i, cx))
            || set(&mut stretch, i, |i| p::ident(i, p::font_stretch_keyword));
    }
    let size = p::font_size(i, cx)?;
    let line_height = if slash(i) {
        // Relative line heights refer to the new font size.
        let own = cx.with_em(size);
        let l = p::line_height(i, &own)?;
        cx.dependent.set(cx.dependent.get() || own.dependent.get());
        l
    } else {
        LineHeight::Normal
    };
    let family = p::font_family(i, cx)?;
    out.extend([
        Value::FontStyle(style.unwrap_or(FontStyle::Normal)),
        Value::FontVariantCaps(caps.unwrap_or(FontVariantCaps::Normal)),
        Value::FontWeight(weight.unwrap_or(400)),
        Value::FontStretch(stretch.unwrap_or(1.0)),
        Value::FontSize(size),
        Value::LineHeight(line_height),
        Value::FontFamily(family),
    ]);
    Ok(())
}

fn list_style(i: &mut Parser, cx: &Cx, out: &mut Vec<Value>) -> Res<()> {
    let (mut kind, mut position, mut image) = (None, None, None);
    let mut nones = 0;
    let mut any = false;
    while !i.is_exhausted() {
        any = true;
        if try_word(i, "none") {
            nones += 1;
        } else if !(set(&mut position, i, |i| p::list_style_position(i, cx))
            || set(&mut image, i, |i| p::list_image(i, cx))
            || set(&mut kind, i, |i| p::list_style_type(i, cx)))
        {
            return err();
        }
    }
    let free = kind.is_none() as u32 + image.is_none() as u32;
    if !any || nones > free {
        return err();
    }
    let default = if nones > 0 {
        ListStyleType::None
    } else {
        ListStyleType::Disc
    };
    out.extend([
        Value::ListStyleType(kind.unwrap_or(default)),
        Value::ListStylePosition(position.unwrap_or(ListStylePosition::Outside)),
        Value::ListStyleImage(image.flatten()),
    ]);
    Ok(())
}

fn flex(i: &mut Parser, cx: &Cx, out: &mut Vec<Value>) -> Res<()> {
    let (grow, shrink, basis) = if try_word(i, "none") {
        (0.0, 0.0, FlexBasis::Auto)
    } else if try_word(i, "initial") {
        (0.0, 1.0, FlexBasis::Auto)
    } else {
        let mut factors = None;
        let mut basis = None;
        while !i.is_exhausted() {
            let numbers = |i: &mut Parser| -> Res<(f32, f32)> {
                let g = p::positive_number(i, cx)?;
                Ok((g, i.try_parse(|i| p::positive_number(i, cx)).unwrap_or(1.0)))
            };
            if !(set(&mut factors, i, numbers) || set(&mut basis, i, |i| p::flex_basis(i, cx))) {
                return err();
            }
        }
        if factors.is_none() && basis.is_none() {
            return err();
        }
        let (g, s) = factors.unwrap_or((1.0, 1.0));
        // An omitted basis is 0; a percentage so that it behaves as `content`
        // in containers of indefinite size, like browsers do.
        (
            g,
            s,
            basis.unwrap_or(FlexBasis::Length(LengthPercentage::Percent(0.0))),
        )
    };
    out.extend([
        Value::FlexGrow(grow),
        Value::FlexShrink(shrink),
        Value::FlexBasis(basis),
    ]);
    Ok(())
}

fn grid_template(i: &mut Parser, cx: &Cx, out: &mut Vec<Value>) -> Res<()> {
    let plain = i.try_parse(|i| -> Res<_> {
        let rows = p::grid_template(i, cx)?;
        if try_word(i, "none") {
            return err();
        }
        let columns = if slash(i) {
            p::grid_template(i, cx)?
        } else if rows.is_empty() {
            List::EMPTY
        } else {
            return err();
        };
        i.expect_exhausted()?;
        Ok((rows, columns))
    });
    if let Ok((rows, columns)) = plain {
        out.extend([
            Value::GridTemplateRows(rows),
            Value::GridTemplateColumns(columns),
            Value::GridTemplateAreas(None),
        ]);
        return Ok(());
    }
    // [names]? "a b" <size>? [names]? ... / <columns>
    let mut rows = Vec::new();
    let mut strings = Vec::new();
    loop {
        // The ones after a row, and the ones before the next.
        let names = i.try_parse(p::line_names).ok();
        let more = match strings.is_empty() {
            true => None,
            false => i.try_parse(p::line_names).ok(),
        };
        let two = more.is_some();
        rows.extend(
            [names, more]
                .into_iter()
                .flatten()
                .map(GridTrack::LineNames),
        );
        let Ok(s) = i.try_parse(|i| i.expect_string_cloned()) else {
            if two {
                return err();
            }
            break;
        };
        strings.push(s.to_string());
        if strings.len() > 1000 {
            return err();
        }
        let size = i.try_parse(|i| p::track_size(i, cx));
        rows.push(GridTrack::Size(
            size.unwrap_or(TrackSize::Breadth(TrackBreadth::Auto)),
        ));
    }
    let areas = p::areas_from_rows(&strings)?;
    let columns = if slash(i) {
        let columns = p::grid_template(i, cx)?;
        if columns.is_empty() {
            return err();
        }
        columns
    } else {
        List::EMPTY
    };
    out.extend([
        Value::GridTemplateRows(rows.into()),
        Value::GridTemplateColumns(columns),
        Value::GridTemplateAreas(Some(areas)),
    ]);
    Ok(())
}

fn grid(i: &mut Parser, cx: &Cx, out: &mut Vec<Value>) -> Res<()> {
    // `auto-flow` on one side of the slash, explicit tracks on the other.
    let auto_flow = |i: &mut Parser| -> Res<bool> {
        let mut dense = try_word(i, "dense");
        i.expect_ident_matching("auto-flow")?;
        dense |= try_word(i, "dense");
        Ok(dense)
    };
    let tracks = |i: &mut Parser| -> Res<List<TrackSize>> {
        match i.next() {
            Ok(Token::Delim('/')) | Err(_) => return Ok(List::EMPTY),
            Ok(_) => {}
        }
        err()
    };
    let (mut rows, mut columns) = (List::EMPTY, List::EMPTY);
    let (mut auto_rows, mut auto_columns) = (List::EMPTY, List::EMPTY);
    let mut flow = GridAutoFlow::default();
    if let Ok(dense) = i.try_parse(auto_flow) {
        flow.dense = dense;
        match i.try_parse(tracks) {
            Ok(_) => {}
            Err(_) => {
                auto_rows = p::grid_auto_tracks(i, cx)?;
                i.expect_delim('/')?;
            }
        }
        columns = p::grid_template(i, cx)?;
    } else {
        let column_flow = i.try_parse(|i| -> Res<_> {
            let rows = p::grid_template(i, cx)?;
            i.expect_delim('/')?;
            Ok((rows, auto_flow(i)?))
        });
        match column_flow {
            Ok((r, dense)) => {
                rows = r;
                flow = GridAutoFlow {
                    column: true,
                    dense,
                };
                if !i.is_exhausted() {
                    auto_columns = p::grid_auto_tracks(i, cx)?;
                }
            }
            Err(_) => {
                grid_template(i, cx, out)?;
                out.extend([
                    Value::GridAutoRows(auto_rows),
                    Value::GridAutoColumns(auto_columns),
                    Value::GridAutoFlow(flow),
                ]);
                return Ok(());
            }
        }
    }
    out.extend([
        Value::GridTemplateRows(rows),
        Value::GridTemplateColumns(columns),
        Value::GridTemplateAreas(None),
        Value::GridAutoRows(auto_rows),
        Value::GridAutoColumns(auto_columns),
        Value::GridAutoFlow(flow),
    ]);
    Ok(())
}
