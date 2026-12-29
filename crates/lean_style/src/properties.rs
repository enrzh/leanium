//! The property table: one row per longhand, from which the style groups,
//! property ids and the typed declaration values are generated.

use std::hash::Hasher;
use std::rc::Rc;

use cssparser::Parser;

use crate::anchor::{self as a, AnchorScope, PositionAnchor, PositionArea, TryOption, TryPlace};
use crate::color::ExactColor;
use crate::easing::Easing;
use crate::more::{self as x, *};
use crate::motion::{
    self as m, AnimationDirection, AnimationFill, AnimationName, AnimationPlayState, Composite,
    RangeEdge, Time, TransitionBehavior, TransitionProperty,
};
use crate::parse::{self as p, Cx, Res};
use crate::space::{matrix, matrix_text, Matrix4, Transforms};
use crate::timelines::{self as t, LineAxis, LineInset, Timeline};
use crate::values::*;
use crate::vars::CustomProperties;

macro_rules! longhands {
    ($(
        $(#[$gm:meta])*
        $group:ident: $Group:ident, inherited = $inherited:literal {
            $( $(#[$fm:meta])* $css:literal $field:ident: $ty:ty = $init:expr, $Id:ident, $parse:expr; )*
        }
    )*
        // Groups that are only a pointer in another one until they are used.
        $(; $(#[$nm:meta])*
        $nested:ident: $Nested:ident in $outer:ident, inherited = $ninherited:literal {
            $( $(#[$nfm:meta])* $ncss:literal $nfield:ident: $nty:ty = $ninit:expr, $NId:ident, $nparse:expr; )*
        })*
        // Parts of a longhand above, which is where they are kept. Not
        // inherited.
        @ parts { $( $pcss:literal $PId:ident: $pty:ty = $get:expr, $set:expr, $pparse:expr; )* }
    ) => {
        $(
            $(#[$nm])*
            #[derive(Clone, Debug, PartialEq)]
            pub struct $Nested { $( $(#[$nfm])* #[doc = concat!("\n\nCSS: `", $ncss, "`.")] pub $nfield: $nty, )* }

            impl $Nested {
                /// The initial values.
                const INITIAL: &'static $Nested = &$Nested { $($nfield: $ninit,)* };
            }

            impl $Nested {
                #[allow(dead_code)]
                fn feed_all<H: Hasher>(&self, h: &mut H) { $(self.$nfield.feed(h);)* }
            }

            impl Default for $Nested {
                fn default() -> Self { $Nested::INITIAL.clone() }
            }

            // No number in it is ever NaN. With this, equal pointers are enough.
            impl Eq for $Nested {}

            impl Field for $Nested {
                fn feed<H: Hasher>(&self, h: &mut H) { self.summary(h) }
                fn heap(&self) -> usize { 0 $(+ self.$nfield.heap())* }
            }

            impl Field for Rc<$Nested> {
                fn feed<H: Hasher>(&self, h: &mut H) { self.summary(h) }
                fn heap(&self) -> usize { 16 + size_of::<$Nested>() + (**self).heap() }
            }

            impl ComputedStyle {
                #[doc = concat!("The values of [`", stringify!($Nested), "`].")]
                pub fn $nested(&self) -> &$Nested {
                    self.$outer.$nested.as_deref().unwrap_or($Nested::INITIAL)
                }
            }
        )*

        $(
            $(#[$gm])*
            #[derive(Clone, Debug, PartialEq)]
            pub struct $Group { $( $(#[$fm])* #[doc = concat!("\n\nCSS: `", $css, "`.")] pub $field: $ty, )* }

            impl Default for $Group {
                fn default() -> Self { $Group { $($field: $init,)* } }
            }

            impl Field for $Group {
                fn feed<H: Hasher>(&self, h: &mut H) { $(self.$field.feed(h);)* }
                fn heap(&self) -> usize { 0 $(+ self.$field.heap())* }
            }
        )*

        /// A longhand property.
        #[allow(missing_docs)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[repr(u16)]
        pub enum PropertyId { $($($Id,)*)* $($($NId,)*)* $($PId,)* }

        impl PropertyId {
            /// Every longhand.
            pub const ALL: &'static [PropertyId] = &[$($(PropertyId::$Id,)*)* $($(PropertyId::$NId,)*)* $(PropertyId::$PId,)*];

            /// The CSS name.
            pub fn name(self) -> &'static str {
                match self { $($(PropertyId::$Id => $css,)*)* $($(PropertyId::$NId => $ncss,)*)* $(PropertyId::$PId => $pcss,)* }
            }

            /// Whether the property inherits by default.
            pub fn inherited(self) -> bool {
                match self { $($(PropertyId::$Id => $inherited,)*)* $($(PropertyId::$NId => $ninherited,)*)* $(PropertyId::$PId => false,)* }
            }
        }

        /// A computed value of one longhand.
        #[derive(Clone, Debug, PartialEq)]
        pub(crate) enum Value { $($($Id($ty),)*)* $($($NId($nty),)*)* $($PId($pty),)* }

        impl Value {
            pub fn id(&self) -> PropertyId {
                match self { $($(Value::$Id(_) => PropertyId::$Id,)*)* $($(Value::$NId(_) => PropertyId::$NId,)*)* $(Value::$PId(_) => PropertyId::$PId,)* }
            }

            /// Bytes besides its own.
            pub fn heap(&self) -> usize {
                match self { $($(Value::$Id(v) => v.heap(),)*)* $($(Value::$NId(v) => v.heap(),)*)* $(Value::$PId(_) => 0,)* }
            }
        }

        pub(crate) fn parse_longhand(id: PropertyId, input: &mut Parser, cx: &Cx) -> Res<Value> {
            match id {
                $($(PropertyId::$Id => $parse(input, cx).map(Value::$Id),)*)*
                $($(PropertyId::$NId => $nparse(input, cx).map(Value::$NId),)*)*
                $(PropertyId::$PId => $pparse(input, cx).map(Value::$PId),)*
            }
        }

        impl ComputedStyle {
            /// Calls `f` for each longhand with another value, but not for
            /// the parts of one.
            pub(crate) fn for_each_difference(&self, other: &Self, mut f: impl FnMut(PropertyId)) {
                $(if !Rc::ptr_eq(&self.$group, &other.$group) {
                    $(if self.$group.$field != other.$group.$field { f(PropertyId::$Id) })*
                })*
                $(if self.$outer.$nested != other.$outer.$nested {
                    let (a, b) = (self.$nested(), other.$nested());
                    $(if a.$nfield != b.$nfield { f(PropertyId::$NId) })*
                })*
            }

            /// Sets a longhand; leaves a group shared if nothing changes.
            pub(crate) fn set(&mut self, value: &Value) {
                match value {
                    $($(Value::$Id(v) => {
                        if self.$group.$field != *v { Rc::make_mut(&mut self.$group).$field = v.clone(); }
                    })*)*
                    $($(Value::$NId(v) => {
                        if self.$nested().$nfield != *v {
                            let own = Rc::make_mut(&mut self.$outer).$nested.get_or_insert_default();
                            Rc::make_mut(own).$nfield = v.clone();
                        }
                    })*)*
                    $(Value::$PId(v) => $set(self, v),)*
                }
            }

            /// The value of a longhand.
            pub(crate) fn value(&self, id: PropertyId) -> Value {
                match id {
                    $($(PropertyId::$Id => Value::$Id(self.$group.$field.clone()),)*)*
                    $($(PropertyId::$NId => Value::$NId(self.$nested().$nfield.clone()),)*)*
                    $(PropertyId::$PId => Value::$PId($get(self)),)*
                }
            }

            /// Copies a longhand from another style.
            pub(crate) fn copy(&mut self, id: PropertyId, from: &ComputedStyle) {
                match id {
                    $($(PropertyId::$Id => {
                        if self.$group.$field != from.$group.$field {
                            Rc::make_mut(&mut self.$group).$field = from.$group.$field.clone();
                        }
                    })*)*
                    $($(PropertyId::$NId => self.set(&Value::$NId(from.$nested().$nfield.clone())),)*)*
                    $(PropertyId::$PId => self.set(&Value::$PId($get(from))),)*
                }
            }
        }
    };
}

/// Fields without a CSS property use a name that no author can write.
fn internal<T>(_: &mut Parser, _: &Cx) -> Res<T> {
    p::err()
}

fn blend_modes(input: &mut Parser, cx: &Cx) -> Res<List<BlendMode>> {
    let all = p::layers(input, cx, p::blend_mode)?;
    let normal = all.iter().all(|m| *m == BlendMode::Normal);
    Ok(if normal { List::EMPTY } else { all })
}

longhands! {
    /// Inherited properties: font, text, list and table text settings.
    text: TextStyle, inherited = true {
        /// Text colour; also what `Color::Current` means.
        "color" color: Rgba = Rgba::BLACK, Color, p::text_color;
        /// Families in order of preference. Empty means the default font.
        "font-family" font_family: List<FontFamily> = List::EMPTY, FontFamily, p::font_family;
        /// In px.
        "font-size" font_size: f32 = 16.0, FontSize, p::font_size;
        /// 1 to 1000.
        "font-weight" font_weight: u16 = 400, FontWeight, p::font_weight;
        /// Slant.
        "font-style" font_style: FontStyle = FontStyle::Normal, FontStyle, p::font_style;
        /// Width as a fraction; 1.0 is normal.
        "font-stretch" font_stretch: f32 = 1.0, FontStretch, p::font_stretch;
        /// Small capitals.
        "font-variant-caps" font_variant_caps: FontVariantCaps = FontVariantCaps::Normal, FontVariantCaps, p::font_variant_caps;
        /// Line height.
        "line-height" line_height: LineHeight = LineHeight::Normal, LineHeight, p::line_height;
        /// Inline alignment.
        "text-align" text_align: TextAlign = TextAlign::Start, TextAlign, p::text_align;
        /// First-line indent; percentages refer to the containing block width.
        "text-indent" text_indent: LengthPercentage = LengthPercentage::ZERO, TextIndent, p::text_indent;
        /// Case conversion.
        "text-transform" text_transform: TextTransform = TextTransform::None, TextTransform, p::text_transform;
        /// Shadows, front to back.
        "text-shadow" text_shadow: List<Shadow> = List::EMPTY, TextShadow, p::text_shadow;
        /// White space handling and wrapping.
        "white-space" white_space: WhiteSpace = WhiteSpace::Normal, WhiteSpace, p::white_space;
        /// Break opportunities inside words.
        "word-break" word_break: WordBreak = WordBreak::Normal, WordBreak, p::word_break;
        /// Emergency breaks inside words.
        "overflow-wrap" overflow_wrap: OverflowWrap = OverflowWrap::Normal, OverflowWrap, p::overflow_wrap;
        /// Hyphenation.
        "hyphens" hyphens: Hyphens = Hyphens::Manual, Hyphens, p::hyphens;
        /// Extra px after each character.
        "letter-spacing" letter_spacing: f32 = 0.0, LetterSpacing, p::spacing;
        /// Extra px at each space.
        "word-spacing" word_spacing: f32 = 0.0, WordSpacing, p::spacing;
        /// Tab stops, in spaces; less than zero is a distance in px.
        "tab-size" tab_size: f32 = 8.0, TabSize, p::tab_size;
        /// Marker style.
        "list-style-type" list_style_type: ListStyleType = ListStyleType::Disc, ListStyleType, p::list_style_type;
        /// Marker position.
        "list-style-position" list_style_position: ListStylePosition = ListStylePosition::Outside, ListStylePosition, p::list_style_position;
        /// Marker image URL.
        "list-style-image" list_style_image: Option<ListImage> = None, ListStyleImage, p::list_image;
        /// Table border model.
        "border-collapse" border_collapse: BorderCollapse = BorderCollapse::Separate, BorderCollapse, p::border_collapse;
        /// Gaps between table cells in the separate model.
        "border-spacing" border_spacing: BorderSpacing = BorderSpacing { x: 0.0, y: 0.0 }, BorderSpacing, p::border_spacing;
        /// Table caption position.
        "caption-side" caption_side: CaptionSide = CaptionSide::Top, CaptionSide, p::caption_side;
        /// Whether empty cells are painted.
        "empty-cells" empty_cells: EmptyCells = EmptyCells::Show, EmptyCells, p::empty_cells;
        /// Visibility.
        "visibility" visibility: Visibility = Visibility::Visible, Visibility, p::visibility;
        /// Mouse cursor.
        "cursor" cursor: Cursor = Cursor::Auto, Cursor, p::cursor;
        /// Base direction.
        "direction" direction: Direction = Direction::Ltr, Direction, p::direction;
        /// Marks for `open-quote` and `close-quote`.
        "quotes" quotes: Quotes = Quotes::Auto, Quotes, p::quotes;
        /// How images are scaled.
        "image-rendering" image_rendering: ImageRendering = ImageRendering::Auto, ImageRendering, p::image_rendering;
        /// Colour of checked and filled form controls; `None` is `auto`.
        "accent-color" accent_color: Option<Color> = None, AccentColor, p::auto_color;
        /// Where underlines go.
        "text-underline-position" text_underline_position: UnderlinePosition = UnderlinePosition::Auto, TextUnderlinePosition, p::underline_position;
        /// Whether the element can be hit by the pointer.
        "pointer-events" pointer_events: PointerEvents = PointerEvents::Auto, PointerEvents, p::pointer_events;
        /// Whether its text can be selected.
        "user-select" user_select: UserSelect = UserSelect::Auto, UserSelect, p::user_select;
        /// Direction of lines and blocks.
        "writing-mode" writing_mode: WritingMode = WritingMode::HorizontalTb, WritingMode, p::writing_mode;
        /// Whether lines wrap; `white_space` has this worked in.
        "text-wrap-mode" text_wrap_mode: TextWrapMode = TextWrapMode::Wrap, TextWrapMode, p::text_wrap_mode;
        /// Whether the lines of a block are made equally long.
        "text-wrap-style" text_wrap_style: TextWrapStyle = TextWrapStyle::Auto, TextWrapStyle, p::text_wrap_style;
        /// How letters stand on vertical lines.
        "text-orientation" text_orientation: TextOrientation = TextOrientation::Mixed, TextOrientation, p::text_orientation;
        /// Whether text takes the place of one letter on vertical lines.
        "text-combine-upright" text_combine_upright: TextCombineUpright = TextCombineUpright::None, TextCombineUpright, p::text_combine_upright;
        /// Whether bold letters may be made from others.
        "font-synthesis-weight" font_synthesis_weight: FontSynthesis = FontSynthesis::Auto, FontSynthesisWeight, p::font_synthesis;
        /// Whether slanted letters may be made from upright ones.
        "font-synthesis-style" font_synthesis_style: FontSynthesis = FontSynthesis::Auto, FontSynthesisStyle, p::font_synthesis;
        /// Whether small capitals may be made from large ones.
        "font-synthesis-small-caps" font_synthesis_small_caps: FontSynthesis = FontSynthesis::Auto, FontSynthesisSmallCaps, p::font_synthesis;
        /// The language from the `lang` attribute.
        "-lean-lang" lang: Option<Rc<Box<str>>> = None, Lang, internal;
        /// The font size came from a keyword (possibly scaled by `em`), so it
        /// follows the smaller default of monospace fonts.
        "-lean-size-from-keyword" size_from_keyword: bool = true, SizeFromKeyword, internal;
        /// The number of the innermost container around the content of the
        /// element that queries can ask for its size; 0 is none.
        "-lean-container" container: u16 = 0, Container, internal;
        /// Always false. In a declaration of `font` it stands for all that
        /// the shorthand only resets: see `Shorthand::font_rest`.
        "-lean-font-rest" font_rest: bool = false, FontRest, internal;
        /// What few pages set; see [`ComputedStyle::fine`].
        "-lean-fine" fine: Option<Rc<FineStyle>> = None, Fine, internal;
    }

    /// Box generation, size and position.
    layout: BoxStyle, inherited = false {
        /// Box type.
        "display" display: Display = Display::Inline, Display, p::display;
        /// Positioning scheme.
        "position" position: Position = Position::Static, Position, p::position;
        /// Float side.
        "float" float: Float = Float::None, Float, p::float;
        /// Clearance.
        "clear" clear: Clear = Clear::None, Clear, p::clear;
        /// What `width` and `height` measure.
        "box-sizing" box_sizing: BoxSizing = BoxSizing::ContentBox, BoxSizing, p::box_sizing;
        /// Width.
        "width" width: Size = Size::Auto, Width, p::size;
        /// Height.
        "height" height: Size = Size::Auto, Height, p::size;
        /// Minimum width.
        "min-width" min_width: Size = Size::Auto, MinWidth, p::size;
        /// Minimum height.
        "min-height" min_height: Size = Size::Auto, MinHeight, p::size;
        /// Maximum width; `Size::None` for no limit.
        "max-width" max_width: Size = Size::None, MaxWidth, p::max_size;
        /// Maximum height; `Size::None` for no limit.
        "max-height" max_height: Size = Size::None, MaxHeight, p::max_size;
        /// Margin.
        "margin-top" margin_top: LengthOrAuto = LengthOrAuto::Length(LengthPercentage::ZERO), MarginTop, p::margin;
        /// Margin.
        "margin-right" margin_right: LengthOrAuto = LengthOrAuto::Length(LengthPercentage::ZERO), MarginRight, p::margin;
        /// Margin.
        "margin-bottom" margin_bottom: LengthOrAuto = LengthOrAuto::Length(LengthPercentage::ZERO), MarginBottom, p::margin;
        /// Margin.
        "margin-left" margin_left: LengthOrAuto = LengthOrAuto::Length(LengthPercentage::ZERO), MarginLeft, p::margin;
        /// Padding.
        "padding-top" padding_top: LengthPercentage = LengthPercentage::ZERO, PaddingTop, p::positive;
        /// Padding.
        "padding-right" padding_right: LengthPercentage = LengthPercentage::ZERO, PaddingRight, p::positive;
        /// Padding.
        "padding-bottom" padding_bottom: LengthPercentage = LengthPercentage::ZERO, PaddingBottom, p::positive;
        /// Padding.
        "padding-left" padding_left: LengthPercentage = LengthPercentage::ZERO, PaddingLeft, p::positive;
        /// Inset.
        "top" top: LengthOrAuto = LengthOrAuto::Auto, Top, p::inset;
        /// Inset.
        "right" right: LengthOrAuto = LengthOrAuto::Auto, Right, p::inset;
        /// Inset.
        "bottom" bottom: LengthOrAuto = LengthOrAuto::Auto, Bottom, p::inset;
        /// Inset.
        "left" left: LengthOrAuto = LengthOrAuto::Auto, Left, p::inset;
        /// Horizontal overflow. `Visible`/`Clip` never pair with a scrolling value.
        "overflow-x" overflow_x: Overflow = Overflow::Visible, OverflowX, p::overflow;
        /// Vertical overflow.
        "overflow-y" overflow_y: Overflow = Overflow::Visible, OverflowY, p::overflow;
        /// Stack level.
        "z-index" z_index: ZIndex = ZIndex::Auto, ZIndex, p::z_index;
        /// Alignment in the line or table cell.
        "vertical-align" vertical_align: VerticalAlign = VerticalAlign::Baseline, VerticalAlign, p::vertical_align;
        /// Table layout algorithm.
        "table-layout" table_layout: TableLayout = TableLayout::Auto, TableLayout, p::table_layout;
        /// Quirks mode: which margins from the built-in sheet are left out
        /// next to the edge of the body or a table cell. 1: the upper one at
        /// the top, 2: the lower one at the bottom of a cell, 4: the lower
        /// one at the top.
        "-lean-quirky-margins" quirky_margins: u16 = 0, QuirkyMargins, p::ua_number;
        /// For `display: contents`: its children are flex or grid items.
        "-lean-holds-items" holds_items: bool = false, HoldsItems, internal;
        /// An absolutely positioned box that would be in a line if it was not
        /// taken out of the flow.
        "-lean-from-line" from_line: bool = false, FromLine, internal;
        /// The element is in the top layer, or this is its `::backdrop`; what
        /// `overlay: auto` stands for in CSS. Only the built-in sheet sets it.
        "-lean-overlay" overlay: bool = false, Overlay, p::ua_flag;
        /// For layout, which swaps sides and sizes where lines are vertical:
        /// what it did. Always 0 in a [`StyleMap`](crate::StyleMap).
        "-lean-turn" turn: u8 = 0, Turn, internal;
    }

    /// Borders and backgrounds.
    visual: VisualStyle, inherited = false {
        /// Used width in px: 0 when the style is `none` or `hidden`.
        "border-top-width" border_top_width: f32 = 0.0, BorderTopWidth, p::line_width;
        /// Used width in px.
        "border-right-width" border_right_width: f32 = 0.0, BorderRightWidth, p::line_width;
        /// Used width in px.
        "border-bottom-width" border_bottom_width: f32 = 0.0, BorderBottomWidth, p::line_width;
        /// Used width in px.
        "border-left-width" border_left_width: f32 = 0.0, BorderLeftWidth, p::line_width;
        /// Border line.
        "border-top-style" border_top_style: BorderStyle = BorderStyle::None, BorderTopStyle, p::border_style;
        /// Border line.
        "border-right-style" border_right_style: BorderStyle = BorderStyle::None, BorderRightStyle, p::border_style;
        /// Border line.
        "border-bottom-style" border_bottom_style: BorderStyle = BorderStyle::None, BorderBottomStyle, p::border_style;
        /// Border line.
        "border-left-style" border_left_style: BorderStyle = BorderStyle::None, BorderLeftStyle, p::border_style;
        /// Border colour.
        "border-top-color" border_top_color: Color = Color::Current, BorderTopColor, p::color;
        /// Border colour.
        "border-right-color" border_right_color: Color = Color::Current, BorderRightColor, p::color;
        /// Border colour.
        "border-bottom-color" border_bottom_color: Color = Color::Current, BorderBottomColor, p::color;
        /// Border colour.
        "border-left-color" border_left_color: Color = Color::Current, BorderLeftColor, p::color;
        /// Corner.
        "border-top-left-radius" border_top_left_radius: CornerRadius = SQUARE, BorderTopLeftRadius, p::corner_radius;
        /// Corner.
        "border-top-right-radius" border_top_right_radius: CornerRadius = SQUARE, BorderTopRightRadius, p::corner_radius;
        /// Corner.
        "border-bottom-right-radius" border_bottom_right_radius: CornerRadius = SQUARE, BorderBottomRightRadius, p::corner_radius;
        /// Corner.
        "border-bottom-left-radius" border_bottom_left_radius: CornerRadius = SQUARE, BorderBottomLeftRadius, p::corner_radius;
        /// Background colour.
        "background-color" background_color: Color = Color::TRANSPARENT, BackgroundColor, p::color;
        /// Layers, top first. Empty means `none`. The other background lists
        /// repeat to match its length; when empty they have the initial value.
        "background-image" background_image: List<BackgroundImage> = List::EMPTY, BackgroundImage, p::background_image;
        /// Initially `repeat`.
        "background-repeat" background_repeat: List<BackgroundRepeat> = List::EMPTY, BackgroundRepeat, |i: &mut Parser, c: &Cx| p::layers(i, c, p::background_repeat);
        /// Initially `0% 0%`.
        "background-position" background_position: List<Position2D> = List::EMPTY, BackgroundPosition, |i: &mut Parser, c: &Cx| p::layers(i, c, p::layer_position);
        /// Initially `auto auto`.
        "background-size" background_size: List<BackgroundSize> = List::EMPTY, BackgroundSize, |i: &mut Parser, c: &Cx| p::layers(i, c, p::background_size);
        /// Initially `scroll`.
        "background-attachment" background_attachment: List<BackgroundAttachment> = List::EMPTY, BackgroundAttachment, |i: &mut Parser, c: &Cx| p::layers(i, c, p::background_attachment);
        /// Initially `padding-box`.
        "background-origin" background_origin: List<BackgroundBox> = List::EMPTY, BackgroundOrigin, |i: &mut Parser, c: &Cx| p::layers(i, c, p::background_box);
        /// Initially `border-box`.
        "background-clip" background_clip: List<BackgroundBox> = List::EMPTY, BackgroundClip, |i: &mut Parser, c: &Cx| p::layers(i, c, p::background_box);
    }

    /// Everything most elements leave at its initial value.
    rare: RareStyle, inherited = false {
        /// 0.0 to 1.0.
        "opacity" opacity: f32 = 1.0, Opacity, p::opacity;
        /// Lines drawn on this box's text; layout propagates them to descendants.
        "text-decoration-line" text_decoration_line: TextDecorationLine = TextDecorationLine::default(), TextDecorationLine, p::text_decoration_line;
        /// Line style.
        "text-decoration-style" text_decoration_style: TextDecorationStyle = TextDecorationStyle::Solid, TextDecorationStyle, p::text_decoration_style;
        /// Line colour.
        "text-decoration-color" text_decoration_color: Color = Color::Current, TextDecorationColor, p::color;
        /// Line thickness in px; `None` is automatic.
        "text-decoration-thickness" text_decoration_thickness: Option<f32> = None, TextDecorationThickness, p::thickness;
        /// Overflowing line ends.
        "text-overflow" text_overflow: TextOverflow = TextOverflow::Clip, TextOverflow, p::text_overflow;
        /// Main axis.
        "flex-direction" flex_direction: FlexDirection = FlexDirection::Row, FlexDirection, p::flex_direction;
        /// Wrapping.
        "flex-wrap" flex_wrap: FlexWrap = FlexWrap::Nowrap, FlexWrap, p::flex_wrap;
        /// How many lines there are at least with `flex-wrap: balance`.
        "flex-line-count" flex_line_count: u16 = 1, FlexLineCount, p::line_count;
        /// Grow factor.
        "flex-grow" flex_grow: f32 = 0.0, FlexGrow, p::positive_number;
        /// Shrink factor.
        "flex-shrink" flex_shrink: f32 = 1.0, FlexShrink, p::positive_number;
        /// Base size.
        "flex-basis" flex_basis: FlexBasis = FlexBasis::Auto, FlexBasis, p::flex_basis;
        /// Main-axis distribution.
        "justify-content" justify_content: Align = Align::Normal, JustifyContent, p::justify_content;
        /// Default `justify-self` of the children.
        "justify-items" justify_items: Align = Align::Normal, JustifyItems, p::justify_items;
        /// Inline-axis alignment in the grid area.
        "justify-self" justify_self: Align = Align::Auto, JustifySelf, p::justify_self;
        /// Cross-axis distribution of lines.
        "align-content" align_content: Align = Align::Normal, AlignContent, p::align_content;
        /// Default `align-self` of the children.
        "align-items" align_items: Align = Align::Normal, AlignItems, p::align_items;
        /// Cross-axis alignment.
        "align-self" align_self: Align = Align::Auto, AlignSelf, p::align_self;
        /// Order among siblings.
        "order" order: i32 = 0, Order, p::integer;
        /// Gap between rows.
        "row-gap" row_gap: LengthPercentage = LengthPercentage::ZERO, RowGap, p::gap;
        /// `row-gap` is `normal`, which is 0 except in subgrids.
        "-lean-row-gap-normal" row_gap_normal: bool = true, RowGapNormal, internal;
        /// Gap between columns.
        "column-gap" column_gap: LengthPercentage = LengthPercentage::ZERO, ColumnGap, p::gap;
        /// `column-gap` is `normal`, which is 0 except between the columns of
        /// multi-column containers.
        "-lean-column-gap-normal" column_gap_normal: bool = true, ColumnGapNormal, internal;
        /// Column tracks; empty is `none`.
        "grid-template-columns" grid_template_columns: List<GridTrack> = List::EMPTY, GridTemplateColumns, p::grid_template;
        /// Row tracks; empty is `none`.
        "grid-template-rows" grid_template_rows: List<GridTrack> = List::EMPTY, GridTemplateRows, p::grid_template;
        /// Named areas.
        "grid-template-areas" grid_template_areas: Option<Rc<GridAreas>> = None, GridTemplateAreas, p::grid_areas;
        /// Implicit columns; empty is `auto`.
        "grid-auto-columns" grid_auto_columns: List<TrackSize> = List::EMPTY, GridAutoColumns, p::grid_auto_tracks;
        /// Implicit rows; empty is `auto`.
        "grid-auto-rows" grid_auto_rows: List<TrackSize> = List::EMPTY, GridAutoRows, p::grid_auto_tracks;
        /// Auto-placement.
        "grid-auto-flow" grid_auto_flow: GridAutoFlow = GridAutoFlow { column: false, dense: false }, GridAutoFlow, p::grid_auto_flow;
        /// Which way the tracks of `display: grid-lanes` run.
        "grid-lanes-direction" grid_lanes_direction: GridLanesDirection = GridLanesDirection { rows: None, fill_reverse: false, track_reverse: false }, GridLanesDirection, p::grid_lanes_direction;
        /// Whether items go back into gaps between others.
        "grid-lanes-pack" grid_lanes_pack: GridLanesPack = GridLanesPack::Normal, GridLanesPack, p::grid_lanes_pack;
        /// Which tracks count as equally long.
        "fit-tolerance" fit_tolerance: FitTolerance = FitTolerance::Normal, FitTolerance, p::fit_tolerance;
        /// Placement.
        "grid-row-start" grid_row_start: GridLine = GridLine::Auto, GridRowStart, p::grid_line;
        /// Placement.
        "grid-row-end" grid_row_end: GridLine = GridLine::Auto, GridRowEnd, p::grid_line;
        /// Placement.
        "grid-column-start" grid_column_start: GridLine = GridLine::Auto, GridColumnStart, p::grid_line;
        /// Placement.
        "grid-column-end" grid_column_end: GridLine = GridLine::Auto, GridColumnEnd, p::grid_line;
        /// Multi-column count.
        "column-count" column_count: Option<u32> = None, ColumnCount, p::column_count;
        /// Multi-column width in px.
        "column-width" column_width: Option<f32> = None, ColumnWidth, p::column_width;
        /// Line between columns; used width in px, 0 when the style is `none`.
        "column-rule-width" column_rule_width: f32 = 0.0, ColumnRuleWidth, p::line_width;
        /// Line between columns.
        "column-rule-style" column_rule_style: BorderStyle = BorderStyle::None, ColumnRuleStyle, p::border_style;
        /// Colour of the line between columns.
        "column-rule-color" column_rule_color: Color = Color::Current, ColumnRuleColor, p::color;
        /// Whether the box interrupts the columns.
        "column-span" column_span: ColumnSpan = ColumnSpan::None, ColumnSpan, p::column_span;
        /// Whether columns get about the same height.
        "column-fill" column_fill: ColumnFill = ColumnFill::Balance, ColumnFill, p::column_fill;
        /// How far the inside of the box is independent of the rest. See
        /// also [`ComputedStyle::contains`].
        "contain" contain: Contain = Contain::NONE, Contain, p::contain;
        /// Whether the content is laid out and painted at all.
        "content-visibility" content_visibility: ContentVisibility = ContentVisibility::Visible, ContentVisibility, p::content_visibility;
        /// How wide content counts as that is not looked at.
        "contain-intrinsic-width" contain_intrinsic_width: IntrinsicLength = IntrinsicLength::NONE, ContainIntrinsicWidth, p::intrinsic_length;
        /// How high it does.
        "contain-intrinsic-height" contain_intrinsic_height: IntrinsicLength = IntrinsicLength::NONE, ContainIntrinsicHeight, p::intrinsic_length;
        /// Whether the box is a stacking context.
        "isolation" isolation: Effect = Effect::None, Isolation, p::isolation;
        /// How the box is mixed with what is below it.
        "mix-blend-mode" mix_blend_mode: BlendMode = BlendMode::Normal, MixBlendMode, p::blend_mode;
        /// Applied to the box and everything in it.
        "filter" filter: List<FilterFunction> = List::EMPTY, Filter, p::filter;
        /// Applied to what is below the box.
        "backdrop-filter" backdrop_filter: List<FilterFunction> = List::EMPTY, BackdropFilter, p::filter;
        /// Clips the box and everything in it.
        "clip-path" clip_path: Option<Rc<ClipPath>> = None, ClipPath, p::clip_path;
        /// What the properties that will change do to layers.
        "will-change" will_change: Effect = Effect::None, WillChange, p::will_change;
        /// Whether container queries can ask for the size of the box.
        "container-type" container_type: ContainerType = ContainerType::Normal, ContainerType, p::container_type;
        /// Names that container queries can ask for.
        "container-name" container_name: ContainerNames = ContainerNames(None), ContainerName, p::container_name;
        /// Column break before the box.
        "break-before" break_before: BreakBetween = BreakBetween::Auto, BreakBefore, p::break_between;
        /// Column break after the box.
        "break-after" break_after: BreakBetween = BreakBetween::Auto, BreakAfter, p::break_between;
        /// Column breaks inside of the box.
        "break-inside" break_inside: BreakInside = BreakInside::Auto, BreakInside, p::break_inside;
        /// Bidirectional embedding.
        "unicode-bidi" unicode_bidi: UnicodeBidi = UnicodeBidi::Normal, UnicodeBidi, p::unicode_bidi;
        /// Mask layers. Empty means `none`; the other mask lists work like
        /// the background lists.
        "mask-image" mask_image: List<BackgroundImage> = List::EMPTY, MaskImage, p::background_image;
        /// Initially `repeat`.
        "mask-repeat" mask_repeat: List<BackgroundRepeat> = List::EMPTY, MaskRepeat, |i: &mut Parser, c: &Cx| p::layers(i, c, p::background_repeat);
        /// Initially `0% 0%`.
        "mask-position" mask_position: List<Position2D> = List::EMPTY, MaskPosition, |i: &mut Parser, c: &Cx| p::layers(i, c, p::position_2d);
        /// Initially `auto auto`.
        "mask-size" mask_size: List<BackgroundSize> = List::EMPTY, MaskSize, |i: &mut Parser, c: &Cx| p::layers(i, c, p::background_size);
        /// Initially `border-box`.
        "mask-origin" mask_origin: List<BackgroundBox> = List::EMPTY, MaskOrigin, |i: &mut Parser, c: &Cx| p::layers(i, c, p::mask_box);
        /// Initially `border-box`.
        "mask-clip" mask_clip: List<BackgroundBox> = List::EMPTY, MaskClip, |i: &mut Parser, c: &Cx| p::layers(i, c, p::mask_box);
        /// Initially `add`.
        "mask-composite" mask_composite: List<MaskComposite> = List::EMPTY, MaskComposite, |i: &mut Parser, c: &Cx| p::layers(i, c, p::mask_composite);
        /// Applied before `rotate`, `scale` and `transform`; at most one step.
        "translate" translate: Transforms = Transforms::EMPTY, Translate, p::translate;
        /// At most one step.
        "rotate" rotate: Transforms = Transforms::EMPTY, Rotate, p::rotate;
        /// At most one step.
        "scale" scale: Transforms = Transforms::EMPTY, Scale, p::scale_factors;
        /// Applied left to right; empty is `none`. See also
        /// [`ComputedStyle::transforms`].
        "transform" transform: Transforms = Transforms::EMPTY, Transform, p::transform;
        /// Relative to the border box.
        "transform-origin" transform_origin: Pivot = Pivot::default(), TransformOrigin, |i: &mut Parser, c: &Cx| p::transform_origin(i, c).map(Pivot::new);
        /// Shadows, front to back.
        "box-shadow" box_shadow: List<Shadow> = List::EMPTY, BoxShadow, p::box_shadow;
        /// Used width in px: 0 when the style is `none`.
        "outline-width" outline_width: f32 = 0.0, OutlineWidth, p::line_width;
        /// Outline line.
        "outline-style" outline_style: BorderStyle = BorderStyle::None, OutlineStyle, p::outline_style;
        /// Whether the page has said how the outline is. The ring around what
        /// has the focus is there only if it has not.
        "-lean-own-outline" own_outline: bool = false, OwnOutline, internal;
        /// Outline colour.
        "outline-color" outline_color: Color = Color::Current, OutlineColor, p::color;
        /// Gap between border and outline.
        "outline-offset" outline_offset: f32 = 0.0, OutlineOffset, p::length;
        /// Generated content of `::before` and `::after`.
        "content" content: Content = Content::Normal, Content, p::content;
        /// Counters to create.
        "counter-reset" counter_reset: List<CounterChange> = List::EMPTY, CounterReset, p::counter_reset;
        /// Counters to change.
        "counter-increment" counter_increment: List<CounterChange> = List::EMPTY, CounterIncrement, p::counter_increment;
        /// Counters to give a value; those that do not exist are created.
        "counter-set" counter_set: List<CounterChange> = List::EMPTY, CounterSet, p::counter_reset;
        /// Preferred ratio.
        "aspect-ratio" aspect_ratio: AspectRatio = AspectRatio { auto: true, ratio: None }, AspectRatio, p::aspect_ratio;
        /// How replaced content fills its box.
        "object-fit" object_fit: ObjectFit = ObjectFit::Fill, ObjectFit, p::object_fit;
        /// Where replaced content sits in its box.
        "object-position" object_position: Position2D = CENTER, ObjectPosition, p::position_2d;
        /// Native look of form controls.
        "appearance" appearance: Appearance = Appearance::None, Appearance, p::appearance;
        /// What [`ComputedStyle::scroll`] gives, if any of it was set.
        "-lean-scroll" scroll: Option<Rc<ScrollStyle>> = None, Scroll, internal;
        /// What [`ComputedStyle::motion`] gives, if any of it was set.
        "-lean-motion" motion: Option<Rc<MotionStyle>> = None, Motion, internal;
        /// What [`ComputedStyle::extra`] gives, if any of it was set.
        "-lean-extra" extra: Option<Rc<ExtraStyle>> = None, Extra, internal;
        /// Set while animations of transforms or `opacity` run, so that the
        /// layers stay the same: 1 is a stacking context, 2 holds fixed boxes.
        "-lean-moving" moving: u8 = 0, Moving, internal;
        /// Which colours were written in a way that makes them change through
        /// Oklab, one bit per property.
        "-lean-modern-colors" modern_colors: u16 = 0, ModernColors, internal;
        /// A computed value depends on this element's colour.
        "-lean-uses-current" uses_current: bool = false, UsesCurrent, internal;
        /// Which of `float` and `clear` were written as a side of the text:
        /// 1 and 2 are the start and the end for the first, 4 and 8 for the
        /// other.
        "-lean-flow-sides" flow_sides: u8 = 0, FlowSides, internal;
    }

    ;
    /// Text and fonts in detail, and other inherited properties that few
    /// pages set. See [`ComputedStyle::fine`].
    fine: FineStyle in text, inherited = true {
        /// What scripts read of inherited colours that are more than `Rgba`.
        "-lean-exact-text" exact_text: List<ExactColor> = List::EMPTY, ExactText, internal;
        /// Colours of the thumb and the track of scrollbars; `None` is `auto`.
        "scrollbar-color" scrollbar_color: Option<Rc<[Color; 2]>> = None, ScrollbarColor, p::scrollbar_color;
        /// Light, dark or both; form controls, scrollbars and `light-dark()` go by it.
        "color-scheme" color_scheme: ColorSchemes = ColorSchemes::NORMAL, ColorScheme, x::color_scheme;
        /// The bar where text is typed; `None` is `auto`, the text colour.
        "caret-color" caret_color: Option<Color> = None, CaretColor, p::auto_color;
        /// From the text to the underline; percentages refer to the font size.
        "text-underline-offset" text_underline_offset: Option<LengthPercentage> = None, TextUnderlineOffset, x::underline_offset;
        /// Whether lines leave out letters that they would cross.
        "text-decoration-skip-ink" text_decoration_skip_ink: SkipInk = SkipInk::Auto, TextDecorationSkipInk, p::skip_ink;
        /// Marks at each letter.
        "text-emphasis-style" text_emphasis_style: EmphasisStyle = EmphasisStyle::None, TextEmphasisStyle, x::emphasis_style;
        /// Their colour.
        "text-emphasis-color" text_emphasis_color: Color = Color::Current, TextEmphasisColor, p::color;
        /// Where they are.
        "text-emphasis-position" text_emphasis_position: EmphasisPosition = EmphasisPosition { under: false, left: false }, TextEmphasisPosition, x::emphasis_position;
        /// The colour of the letters without the lines.
        "-webkit-text-fill-color" text_fill_color: Color = Color::Current, TextFillColor, p::color;
        /// The colour of the outline of the letters.
        "-webkit-text-stroke-color" text_stroke_color: Color = Color::Current, TextStrokeColor, p::color;
        /// Its width in px, half of it inside.
        "-webkit-text-stroke-width" text_stroke_width: f32 = 0.0, TextStrokeWidth, p::line_width;
        /// Alignment of the last line and of lines before a forced break.
        "text-align-last" text_align_last: TextAlignLast = TextAlignLast::Auto, TextAlignLast, p::text_align_last;
        /// Where justified lines get more room.
        "text-justify" text_justify: TextJustify = TextJustify::Auto, TextJustify, p::text_justify;
        /// Speed or beauty.
        "text-rendering" text_rendering: TextRendering = TextRendering::Auto, TextRendering, p::text_rendering;
        /// How strict the rules for line breaks are.
        "line-break" line_break: LineBreak = LineBreak::Auto, LineBreak, p::line_break;
        /// Punctuation that may stand outside of the line.
        "hanging-punctuation" hanging_punctuation: HangingSet = HangingSet::NONE, HangingPunctuation, x::hanging;
        /// What `text-box-trim` trims to.
        "text-box-edge" text_box_edge: TextBoxEdge = TextBoxEdge::Auto, TextBoxEdge, x::text_box_edge;
        /// Lines to keep before a break.
        "orphans" orphans: u16 = 2, Orphans, x::lines;
        /// Lines to keep after a break.
        "widows" widows: u16 = 2, Widows, x::lines;
        /// OpenType features, by tag.
        "font-feature-settings" font_feature_settings: List<FontSetting> = List::EMPTY, FontFeatureSettings, x::font_features;
        /// Axes of variable fonts, by tag.
        "font-variation-settings" font_variation_settings: List<FontSetting> = List::EMPTY, FontVariationSettings, x::font_variations;
        /// Kerning.
        "font-kerning" font_kerning: FontKerning = FontKerning::Auto, FontKerning, p::font_kerning;
        /// Whether the `opsz` axis follows the font size.
        "font-optical-sizing" font_optical_sizing: OpticalSizing = OpticalSizing::Auto, FontOpticalSizing, p::optical_sizing;
        /// Ligatures.
        "font-variant-ligatures" font_variant_ligatures: LigatureSet = LigatureSet::NONE, FontVariantLigatures, x::ligatures;
        /// The look of digits.
        "font-variant-numeric" font_variant_numeric: NumericSet = NumericSet::NONE, FontVariantNumeric, x::numeric;
        /// The look of Chinese characters.
        "font-variant-east-asian" font_variant_east_asian: EastAsianSet = EastAsianSet::NONE, FontVariantEastAsian, x::east_asian;
        /// Other forms of the letters.
        "font-variant-alternates" font_variant_alternates: FontVariantAlternates = FontVariantAlternates::Normal, FontVariantAlternates, p::font_variant_alternates;
        /// Letters made for super- and subscripts.
        "font-variant-position" font_variant_position: FontVariantPosition = FontVariantPosition::Normal, FontVariantPosition, p::font_variant_position;
        /// Coloured or plain.
        "font-variant-emoji" font_variant_emoji: FontVariantEmoji = FontVariantEmoji::Normal, FontVariantEmoji, p::font_variant_emoji;
        /// Makes fonts equally large to the eye.
        "font-size-adjust" font_size_adjust: Option<FontSizeAdjust> = None, FontSizeAdjust, x::font_size_adjust;
        /// Colours of coloured fonts.
        "font-palette" font_palette: FontPalette = FontPalette::Normal, FontPalette, x::font_palette;
        /// The OpenType language to use.
        "font-language-override" font_language_override: Option<Rc<str>> = None, FontLanguageOverride, x::language_override;
        /// Whether phones may make text larger.
        "text-size-adjust" text_size_adjust: TextSizeAdjust = TextSizeAdjust::Auto, TextSizeAdjust, x::text_size_adjust;
        /// What stands at the end of a hyphenated line.
        "hyphenate-character" hyphenate_character: Option<Rc<str>> = None, HyphenateCharacter, x::auto_string;
        /// How short words and their parts may be.
        "hyphenate-limit-chars" hyphenate_limit_chars: HyphenLimits = HyphenLimits([None; 3]), HyphenateLimitChars, x::hyphen_limits;
        /// Whether sizes can change to and from `auto`.
        "interpolate-size" interpolate_size: InterpolateSize = InterpolateSize::NumericOnly, InterpolateSize, p::interpolate_size;
        /// Whether backgrounds are printed.
        "print-color-adjust" print_color_adjust: PrintColorAdjust = PrintColorAdjust::Economy, PrintColorAdjust, p::print_color_adjust;
        /// Whether the user's own colours replace these.
        "forced-color-adjust" forced_color_adjust: ForcedColorAdjust = ForcedColorAdjust::Auto, ForcedColorAdjust, p::forced_color_adjust;
        /// What flashes when a link is tapped.
        "-webkit-tap-highlight-color" tap_highlight_color: Color = Color::TRANSPARENT, TapHighlightColor, p::color;
        /// How the edges of letters are drawn.
        "-webkit-font-smoothing" font_smoothing: FontSmoothing = FontSmoothing::Auto, FontSmoothing, p::font_smoothing;
        /// What is shown for each character, so that nobody can read along.
        "-webkit-text-security" text_security: TextSecurity = TextSecurity::None, TextSecurity, p::text_security;
    }

    ;
    /// What few pages set and does not inherit. See [`ComputedStyle::extra`].
    extra: ExtraStyle in rare, inherited = false {
        /// What scripts read of the other colours that are more than `Rgba`.
        "-lean-exact-colors" exact_colors: List<ExactColor> = List::EMPTY, ExactColors, internal;
        /// Whether the user can change the size.
        "resize" resize: Resize = Resize::None, Resize, p::resize;
        /// What fingers do without the page.
        "touch-action" touch_action: TouchAction = TouchAction::NONE, TouchAction, x::touch_action;
        /// Whether scrolling may hold on to this.
        "overflow-anchor" overflow_anchor: OverflowAnchor = OverflowAnchor::Auto, OverflowAnchor, p::overflow_anchor;
        /// Size and sink of a dropped or raised first letter.
        "initial-letter" initial_letter: InitialLetter = InitialLetter(0.0, None), InitialLetter, x::initial_letter;
        /// Whether form controls are as large as their text.
        "field-sizing" field_sizing: FieldSizing = FieldSizing::Fixed, FieldSizing, p::field_sizing;
        /// The distance of the viewer in px, for what is inside.
        "perspective" perspective: Option<f32> = None, Perspective, x::perspective;
        /// Where the viewer is.
        "perspective-origin" perspective_origin: Position2D = CENTER, PerspectiveOrigin, p::position_2d;
        /// Whether what is inside shares the space.
        "transform-style" transform_style: TransformStyle = TransformStyle::Flat, TransformStyle, p::transform_style;
        /// Whether the back is seen.
        "backface-visibility" backface_visibility: BackfaceVisibility = BackfaceVisibility::Visible, BackfaceVisibility, p::backface_visibility;
        /// The box that transforms refer to.
        "transform-box" transform_box: TransformBox = TransformBox::ViewBox, TransformBox, p::transform_box;
        /// Borders at breaks.
        "box-decoration-break" box_decoration_break: BoxDecorationBreak = BoxDecorationBreak::Slice, BoxDecorationBreak, p::box_decoration_break;
        /// By layer; empty is `normal`.
        "background-blend-mode" background_blend_mode: List<BlendMode> = List::EMPTY, BackgroundBlendMode, blend_modes;
        /// The room above and below the text that is taken away.
        "text-box-trim" text_box_trim: TextBoxTrim = TextBoxTrim::None, TextBoxTrim, p::text_box_trim;
        /// Lines shown before clamping.
        "max-lines" line_clamp: MaxLines = MaxLines::Auto, LineClamp, p::max_lines;
        /// What stands after the last line that shows.
        "block-ellipsis" block_ellipsis: Option<ThinStr> = None, BlockEllipsis, p::block_ellipsis;
        /// Whether content after a number of lines, or after those that fit,
        /// is left out.
        "continue" continue_: Continue = Continue::Normal, Continue, p::continue_;
        /// Legacy flexible box distribution.
        "-webkit-box-pack" box_pack: BoxPack = BoxPack::Start, BoxPack, p::box_pack;
        /// Legacy flexible box alignment.
        "-webkit-box-align" box_align: BoxAlign = BoxAlign::Stretch, BoxAlign, p::box_align;
        /// Flexibility inside a legacy flexible box.
        "-webkit-box-flex" box_flex: f32 = 0.0, BoxFlex, p::positive_number;
        /// Legacy flexible box direction and line clamping.
        "-webkit-box-orient" box_orient: BoxOrient = BoxOrient::Horizontal, BoxOrient, p::box_orient;
        /// An image in place of the border.
        "border-image-source" border_image_source: BackgroundImage = BackgroundImage::None, BorderImageSource, x::image_source;
        /// Where it is cut.
        "border-image-slice" border_image_slice: ImageSlice = ImageSlice::FULL, BorderImageSlice, x::image_slice;
        /// How wide the parts are.
        "border-image-width" border_image_width: ImageSides = ImageSides::All(ImageSide::Number(1.0)), BorderImageWidth, x::image_width;
        /// How far it goes out of the box.
        "border-image-outset" border_image_outset: ImageSides = ImageSides::All(ImageSide::Number(0.0)), BorderImageOutset, x::image_outset;
        /// How the sides are filled.
        "border-image-repeat" border_image_repeat: ImageRepeat = ImageRepeat { x: BorderRepeat::Stretch, y: BorderRepeat::Stretch }, BorderImageRepeat, x::image_repeat;
        /// The same for a mask.
        "mask-border-source" mask_border_source: BackgroundImage = BackgroundImage::None, MaskBorderSource, x::image_source;
        /// See `border-image-slice`.
        "mask-border-slice" mask_border_slice: ImageSlice = ImageSlice::NOTHING, MaskBorderSlice, x::image_slice;
        /// See `border-image-width`.
        "mask-border-width" mask_border_width: ImageSides = ImageSides::All(ImageSide::Auto), MaskBorderWidth, x::image_width;
        /// See `border-image-outset`.
        "mask-border-outset" mask_border_outset: ImageSides = ImageSides::All(ImageSide::Number(0.0)), MaskBorderOutset, x::image_outset;
        /// See `border-image-repeat`.
        "mask-border-repeat" mask_border_repeat: ImageRepeat = ImageRepeat { x: BorderRepeat::Stretch, y: BorderRepeat::Stretch }, MaskBorderRepeat, x::image_repeat;
        /// What of the image is the mask.
        "mask-border-mode" mask_border_mode: MaskBorderMode = MaskBorderMode::Alpha, MaskBorderMode, p::mask_border_mode;
        /// The path that the box is on.
        "offset-path" offset_path: Option<Rc<OffsetPath>> = None, OffsetPath, x::offset_path;
        /// How far along.
        "offset-distance" offset_distance: LengthPercentage = LengthPercentage::ZERO, OffsetDistance, p::length_percentage;
        /// How it is turned.
        "offset-rotate" offset_rotate: OffsetRotate = OffsetRotate { auto: true, angle: 0.0 }, OffsetRotate, x::offset_rotate;
        /// The point of the box that is on the path; `None` is `transform-origin`.
        "offset-anchor" offset_anchor: Option<Position2D> = None, OffsetAnchor, x::auto_position;
        /// How much shorter the lines at the text are than the text.
        "text-decoration-inset" text_decoration_inset: DecorationInset = DecorationInset::By(LengthPercentage::ZERO, LengthPercentage::ZERO), TextDecorationInset, x::decoration_inset;
        /// Where rays start.
        "offset-position" offset_position: OffsetPosition = OffsetPosition::Normal, OffsetPosition, x::offset_position;
        /// Lines of SVGs that keep their width.
        "vector-effect" vector_effect: VectorEffect = VectorEffect::None, VectorEffect, p::vector_effect;
        /// What of a `<mask>` counts.
        "mask-type" mask_type: MaskType = MaskType::Luminance, MaskType, p::mask_type;
        /// Its name in a view transition.
        "view-transition-name" view_transition_name: Option<Rc<str>> = None, ViewTransitionName, x::none_or_name;
        /// How far `overflow: clip` lets out.
        "overflow-clip-margin" overflow_clip_margin: ClipMargin = ClipMargin { from: BackgroundBox::PaddingBox, margin: 0.0 }, OverflowClipMargin, x::clip_margin;
        /// A factor for all sizes, which are not changed by it here.
        "zoom" zoom: f32 = 1.0, Zoom, x::zoom;
        /// The shape that lines next to a float follow.
        "shape-outside" shape_outside: Option<Rc<FloatShape>> = None, ShapeOutside, x::float_shape;
        /// Room around it; percentages refer to the width of the containing block.
        "shape-margin" shape_margin: LengthPercentage = LengthPercentage::ZERO, ShapeMargin, p::positive;
        /// How opaque an image has to be to count.
        "shape-image-threshold" shape_image_threshold: f32 = 0.0, ShapeImageThreshold, p::opacity;
        /// Which line of an inline block is on the line.
        "baseline-source" baseline_source: BaselineSource = BaselineSource::Auto, BaselineSource, p::baseline_source;
        /// Clip rectangle of absolutely positioned boxes.
        "clip" clip: Option<Rc<ClipRect>> = None, Clip, p::clip_rect;
        /// The names that the box has as an anchor for others; empty is `none`.
        "anchor-name" anchor_name: List<Rc<str>> = List::EMPTY, AnchorName, a::anchor_name;
        /// Names of anchors that end at the element.
        "anchor-scope" anchor_scope: AnchorScope = AnchorScope::None, AnchorScope, a::anchor_scope;
        /// The anchor of the box where none is named.
        "position-anchor" position_anchor: PositionAnchor = PositionAnchor::Normal, PositionAnchor, a::position_anchor;
        /// Where around the anchor the box goes.
        "position-area" position_area: PositionArea = PositionArea::NONE, PositionArea, a::position_area;
        /// When the box does not show, because of its anchor or of its size.
        "position-visibility" position_visibility: PositionVisibility = PositionVisibility::INITIAL, PositionVisibility, x::position_visibility;
        /// Which of the places that are tried comes first.
        "position-try-order" position_try_order: PositionTryOrder = PositionTryOrder::Normal, PositionTryOrder, a::position_try_order;
        /// Other places to try if the box does not fit.
        "position-try-fallbacks" position_try_fallbacks: List<TryOption> = List::EMPTY, PositionTryFallbacks, a::position_try_fallbacks;
        /// What the `@position-try` rules among those make of the style.
        "-lean-try-places" try_places: List<TryPlace> = List::EMPTY, TryPlaces, internal;
    }

    ;
    /// How a box is scrolled, and how its place counts for boxes around it
    /// that are. See [`ComputedStyle::scroll`].
    scroll: ScrollStyle in rare, inherited = false {
        /// Whether scrolling by scripts and links takes time.
        "scroll-behavior" scroll_behavior: ScrollBehavior = ScrollBehavior::Auto, ScrollBehavior, p::scroll_behavior;
        /// What happens at the left and right end.
        "overscroll-behavior-x" overscroll_behavior_x: OverscrollBehavior = OverscrollBehavior::Auto, OverscrollBehaviorX, p::overscroll_behavior;
        /// What happens at the top and bottom end.
        "overscroll-behavior-y" overscroll_behavior_y: OverscrollBehavior = OverscrollBehavior::Auto, OverscrollBehaviorY, p::overscroll_behavior;
        /// Room to keep around the box when it is scrolled to, in px.
        "scroll-margin-top" scroll_margin_top: f32 = 0.0, ScrollMarginTop, p::length;
        /// See the top.
        "scroll-margin-right" scroll_margin_right: f32 = 0.0, ScrollMarginRight, p::length;
        /// See the top.
        "scroll-margin-bottom" scroll_margin_bottom: f32 = 0.0, ScrollMarginBottom, p::length;
        /// See the top.
        "scroll-margin-left" scroll_margin_left: f32 = 0.0, ScrollMarginLeft, p::length;
        /// The part of the scrolled area that does not count as seen;
        /// percentages refer to its height.
        "scroll-padding-top" scroll_padding_top: LengthOrAuto = LengthOrAuto::Auto, ScrollPaddingTop, p::scroll_padding;
        /// The same; percentages refer to its width.
        "scroll-padding-right" scroll_padding_right: LengthOrAuto = LengthOrAuto::Auto, ScrollPaddingRight, p::scroll_padding;
        /// See the top.
        "scroll-padding-bottom" scroll_padding_bottom: LengthOrAuto = LengthOrAuto::Auto, ScrollPaddingBottom, p::scroll_padding;
        /// See the right.
        "scroll-padding-left" scroll_padding_left: LengthOrAuto = LengthOrAuto::Auto, ScrollPaddingLeft, p::scroll_padding;
        /// Whether and how strictly scrolling ends at boxes inside.
        "scroll-snap-type" scroll_snap_type: SnapType = SnapType { axis: SnapAxis::None, mandatory: false }, ScrollSnapType, p::snap_type;
        /// Which edges of the box scrolling ends at.
        "scroll-snap-align" scroll_snap_align: SnapAlign = SnapAlign { block: SnapEdge::None, inline: SnapEdge::None }, ScrollSnapAlign, p::snap_align;
        /// Whether scrolling may pass the box.
        "scroll-snap-stop" scroll_snap_stop: SnapStop = SnapStop::Normal, ScrollSnapStop, p::snap_stop;
        /// How wide scrollbars are.
        "scrollbar-width" scrollbar_width: ScrollbarWidth = ScrollbarWidth::Auto, ScrollbarWidth, p::scrollbar_width;
        /// Whether there is room for a scrollbar that is not needed.
        "scrollbar-gutter" scrollbar_gutter: ScrollbarGutter = ScrollbarGutter::Auto, ScrollbarGutter, p::scrollbar_gutter;
    }

    ;
    /// Animations and transitions. See [`ComputedStyle::motion`]. The lists
    /// repeat to match the names or properties; empty ones have the initial
    /// value.
    motion: MotionStyle in rare, inherited = false {
        /// Empty is `none`.
        "animation-name" animation_name: List<AnimationName> = List::EMPTY, AnimationName, m::animation_name;
        /// `auto` is 0.
        "animation-duration" animation_duration: List<Time> = List::EMPTY, AnimationDuration, m::animation_duration;
        /// Initially `ease`.
        "animation-timing-function" animation_timing_function: List<Easing> = List::EMPTY, AnimationTimingFunction, m::easings;
        /// Initially 1; may be infinite.
        "animation-iteration-count" animation_iteration_count: List<f32> = List::EMPTY, AnimationIterationCount, m::counts;
        /// Initially `normal`.
        "animation-direction" animation_direction: List<AnimationDirection> = List::EMPTY, AnimationDirection, m::directions;
        /// Initially `running`.
        "animation-play-state" animation_play_state: List<AnimationPlayState> = List::EMPTY, AnimationPlayState, m::play_states;
        /// Initially 0.
        "animation-delay" animation_delay: List<Time> = List::EMPTY, AnimationDelay, m::delays;
        /// Initially `none`.
        "animation-fill-mode" animation_fill_mode: List<AnimationFill> = List::EMPTY, AnimationFillMode, m::fills;
        /// Initially `replace`.
        "animation-composition" animation_composition: List<Composite> = List::EMPTY, AnimationComposition, m::composites;
        /// Initially `auto`, which is the clock.
        "animation-timeline" animation_timeline: List<Timeline> = List::EMPTY, AnimationTimeline, t::timelines;
        /// Initially `normal`. Only for timelines that are not the clock.
        "animation-range-start" animation_range_start: List<RangeEdge> = List::EMPTY, AnimationRangeStart, |i: &mut Parser, c: &Cx| m::range_edges(i, c, 0.0);
        /// Initially `normal`.
        "animation-range-end" animation_range_end: List<RangeEdge> = List::EMPTY, AnimationRangeEnd, |i: &mut Parser, c: &Cx| m::range_edges(i, c, 1.0);
        /// The names that how far the element is scrolled has as a timeline.
        "scroll-timeline-name" scroll_timeline_name: List<AnimationName> = List::EMPTY, ScrollTimelineName, t::names;
        /// Initially `block`.
        "scroll-timeline-axis" scroll_timeline_axis: List<LineAxis> = List::EMPTY, ScrollTimelineAxis, t::axes;
        /// The names that the way of the element through its scroller has.
        "view-timeline-name" view_timeline_name: List<AnimationName> = List::EMPTY, ViewTimelineName, t::names;
        /// Initially `block`.
        "view-timeline-axis" view_timeline_axis: List<LineAxis> = List::EMPTY, ViewTimelineAxis, t::axes;
        /// Initially `auto`.
        "view-timeline-inset" view_timeline_inset: List<LineInset> = List::EMPTY, ViewTimelineInset, t::insets;
        /// Names from further inside that count for all in the element; `all` for all.
        "timeline-scope" timeline_scope: List<AnimationName> = List::EMPTY, TimelineScope, t::scope;
        /// Empty is `all`.
        "transition-property" transition_property: List<TransitionProperty> = List::EMPTY, TransitionProperty, m::transition_property;
        /// Initially 0.
        "transition-duration" transition_duration: List<Time> = List::EMPTY, TransitionDuration, m::durations;
        /// Initially `ease`.
        "transition-timing-function" transition_timing_function: List<Easing> = List::EMPTY, TransitionTimingFunction, m::easings;
        /// Initially 0.
        "transition-delay" transition_delay: List<Time> = List::EMPTY, TransitionDelay, m::delays;
        /// Initially `normal`.
        "transition-behavior" transition_behavior: List<TransitionBehavior> = List::EMPTY, TransitionBehavior, m::behaviors;
    }

    @ parts {
        "background-position-x" BackgroundPositionX: List<LengthPercentage> = |s: &_| axis(s, false, |p| &p.x), |s: &mut _, v: &_| set_axis(s, false, v, |p| &mut p.x), |i: &mut Parser, c: &Cx| p::layers(i, c, p::position_x);
        "mask-position-x" MaskPositionX: List<LengthPercentage> = |s: &_| axis(s, true, |p| &p.x), |s: &mut _, v: &_| set_axis(s, true, v, |p| &mut p.x), |i: &mut Parser, c: &Cx| p::layers(i, c, p::position_x);
        "baseline-shift" BaselineShift: VerticalAlign = |s: &ComputedStyle| s.layout.vertical_align.shift(), |s: &mut ComputedStyle, v: &VerticalAlign| set_shift(s, v), p::baseline_shift;
        "background-position-y" BackgroundPositionY: List<LengthPercentage> = |s: &_| axis(s, false, |p| &p.y), |s: &mut _, v: &_| set_axis(s, false, v, |p| &mut p.y), |i: &mut Parser, c: &Cx| p::layers(i, c, p::position_y);
        "mask-position-y" MaskPositionY: List<LengthPercentage> = |s: &_| axis(s, true, |p| &p.y), |s: &mut _, v: &_| set_axis(s, true, v, |p| &mut p.y), |i: &mut Parser, c: &Cx| p::layers(i, c, p::position_y);
    }
}

const SQUARE: CornerRadius = CornerRadius {
    x: LengthPercentage::ZERO,
    y: LengthPercentage::ZERO,
};
const CENTER: Position2D = Position2D {
    x: LengthPercentage::Percent(0.5),
    y: LengthPercentage::Percent(0.5),
};

/// A set of longhands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct IdSet([u64; 6]);

impl IdSet {
    pub fn add(&mut self, id: PropertyId) {
        self.0[id as usize / 64] |= 1 << (id as usize % 64);
    }
    pub fn has(&self, id: PropertyId) -> bool {
        self.0[id as usize / 64] >> (id as usize % 64) & 1 != 0
    }
    pub fn add_all(&mut self, other: &IdSet) {
        self.0.iter_mut().zip(other.0).for_each(|(a, b)| *a |= b);
    }
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// The computed values of an element, in four shared groups.
///
/// Read values as `style.layout.display` or `style.text.font_size`. Groups with
/// equal content are the same allocation within one [`StyleMap`](crate::StyleMap).
#[derive(Clone, Debug, PartialEq)]
pub struct ComputedStyle {
    /// Inherited properties.
    pub text: Rc<TextStyle>,
    /// Box generation, size and position.
    pub layout: Rc<BoxStyle>,
    /// Borders and backgrounds.
    pub visual: Rc<VisualStyle>,
    /// Flex, grid, effects and other rarely set properties.
    pub rare: Rc<RareStyle>,
    pub(crate) custom: Option<Rc<CustomProperties>>,
}

impl Default for ComputedStyle {
    /// Initial values for every property.
    fn default() -> Self {
        ComputedStyle {
            text: Default::default(),
            layout: Default::default(),
            visual: Default::default(),
            rare: Default::default(),
            custom: None,
        }
    }
}

macro_rules! all_of_it {
    ($($t:ty),*) => {$(impl $t {
        fn summary<H: Hasher>(&self, h: &mut H) { self.feed_all(h) }
    })*};
}
all_of_it!(ScrollStyle, MotionStyle, ExtraStyle);

impl FineStyle {
    /// What tells most of these apart, as hashing all of it would cost every
    /// element that inherits one.
    fn summary<H: Hasher>(&self, h: &mut H) {
        let color = |c: &Color| match c {
            Color::Current => 0,
            Color::Rgba(c) => u32::from_ne_bytes([c.r, c.g, c.b, c.a]) | 1,
        };
        let first = self.font_variation_settings.first();
        let few = [
            self.font_feature_settings.len() as u8,
            self.font_smoothing as u8,
            u8::from(self.caret_color.is_some()),
            u8::from(self.text_underline_offset.is_some()),
        ];
        // `+ 0.0` turns -0.0 into 0.0, which compares equal to it.
        let more = first.map_or(0, |f| (f.value + 0.0).to_bits()) ^ color(&self.text_fill_color);
        h.write_u64(u64::from(u32::from_ne_bytes(few)) << 32 | u64::from(more));
    }
}

/// One axis of the positions of a background or mask.
fn axis(
    s: &ComputedStyle,
    mask: bool,
    of: fn(&Position2D) -> &LengthPercentage,
) -> List<LengthPercentage> {
    let all = if mask {
        &s.rare.mask_position
    } else {
        &s.visual.background_position
    };
    let all = all.iter();
    all.map(|p| of(p).clone()).collect::<Vec<_>>().into()
}

/// Puts other values on one axis. Lists of other lengths are repeated.
fn set_axis(
    s: &mut ComputedStyle,
    mask: bool,
    new: &List<LengthPercentage>,
    of: fn(&mut Position2D) -> &mut LengthPercentage,
) {
    const START: LengthPercentage = LengthPercentage::Percent(0.0);
    const MAX: usize = 1000;
    let old = if mask {
        &s.rare.mask_position
    } else {
        &s.visual.background_position
    };
    let (a, b) = (old.len().max(1), new.len().max(1));
    let both = (1..=b).map(|n| n * a).find(|n| n % b == 0);
    let both = both.filter(|n| *n <= MAX).unwrap_or(a.max(b));
    let at = |i: usize| {
        let mut p = old.get(i % a).cloned();
        let p1 = p.get_or_insert(Position2D { x: START, y: START });
        *of(p1) = new.get(i % b).cloned().unwrap_or(START);
        p1.clone()
    };
    let all: Vec<Position2D> = (0..both).map(at).collect();
    let is_start = |p: &Position2D| p.x == START && p.y == START;
    if !(old.is_empty() && all.iter().all(is_start)) {
        let value = if mask {
            Value::MaskPosition
        } else {
            Value::BackgroundPosition
        };
        s.set(&value(all.into()));
    }
}

/// `vertical-align` has one value for both of its parts: a shift takes the
/// place of an alignment, and none leaves it.
fn set_shift(s: &mut ComputedStyle, v: &VerticalAlign) {
    let is_none = matches!(v, VerticalAlign::Length(l) if *l == LengthPercentage::ZERO);
    if !is_none || s.layout.vertical_align.is_shift() {
        s.set(&Value::VerticalAlign(v.clone()));
    }
}

impl PropertyId {
    /// The longhand that this one is only a part of.
    pub(crate) fn whole(self) -> Option<PropertyId> {
        use PropertyId as P;
        match self {
            P::BackgroundPositionX | P::BackgroundPositionY => Some(P::BackgroundPosition),
            P::MaskPositionX | P::MaskPositionY => Some(P::MaskPosition),
            P::BaselineShift => Some(P::VerticalAlign),
            _ => None,
        }
    }
}

impl ComputedStyle {
    /// For the style of a `::first-letter` whose text is not directly in the
    /// element it belongs to (`block`) but in one inside of it (`inner`): what
    /// is inherited, and as in the element, comes from there instead.
    pub fn letter_inside(&self, block: &Self, inner: &Self) -> ComputedStyle {
        let mut own = Vec::new();
        self.for_each_difference(block, |id| own.push(id));
        let mut out = self.clone();
        inner.for_each_difference(block, |id| {
            if id.inherited() && !own.contains(&id) {
                out.copy(id, inner);
            }
        });
        out
    }

    /// For the style on the first line of a `block` of what is inside of it
    /// with the style `inner`, or for the block itself. This is the style of
    /// `::first-line`: what is inherited comes from there.
    pub fn on_first_line(&self, block: &Self, inner: &Self) -> ComputedStyle {
        let mut out = inner.clone();
        let mut own = Vec::new();
        inner.for_each_difference(block, |id| own.push(id));
        self.for_each_difference(block, |id| {
            if id.inherited() && !own.contains(&id) {
                out.copy(id, self);
            }
        });
        out
    }

    /// Whether inherited values are equal, apart from the container.
    pub(crate) fn same_text_but_container(&self, other: &Self) -> bool {
        let mut text = other.text.clone();
        if text.container != self.text.container {
            Rc::make_mut(&mut text).container = self.text.container;
        }
        text == self.text
    }

    /// Stored bytes, including internal marks, without scanning the value.
    pub fn custom_property_bytes(&self, name: &str) -> usize {
        self.custom.as_ref().and_then(|values| values.get(name)).map_or(0, |v| v.len())
    }

    /// The value of a custom property (`--name`, with the dashes).
    pub fn custom_property(&self, name: &str) -> Option<&str> {
        let value = self.custom.as_ref()?.get(name);
        value.map(|v| crate::attr::plain(v))
    }

    /// Whether all custom properties have equal values.
    pub(crate) fn same_custom_properties(&self, other: &Self) -> bool {
        CustomProperties::same_values(self.custom.as_ref(), other.custom.as_ref())
    }

    /// Style for an anonymous box inside this one: inherited values from
    /// here, initial values otherwise, with the given `display`.
    pub fn anonymous_child(&self, display: Display) -> ComputedStyle {
        ComputedStyle {
            text: self.text.clone(),
            layout: Rc::new(BoxStyle {
                display,
                ..Default::default()
            }),
            custom: self.custom.clone(),
            ..Default::default()
        }
    }

    /// All steps of `translate`, `rotate`, `scale` and `transform`, in this
    /// order.
    pub fn transforms(&self) -> impl Iterator<Item = &TransformOp> {
        let r = &*self.rare;
        let own = r.translate.iter().chain(r.rotate.iter());
        own.chain(r.scale.iter()).chain(r.transform.iter())
    }

    /// Whether a transform leaves the plane. As long as no perspective is
    /// about and nothing is `preserve-3d`, [`transforms`](Self::transforms)
    /// has all that is to be seen of it; otherwise see
    /// [`matrix`](Self::matrix).
    pub fn is_spatial(&self) -> bool {
        let r = &*self.rare;
        let all = [&r.translate, &r.rotate, &r.scale, &r.transform];
        all.iter().any(|t| !t.space().is_empty())
    }

    /// All transforms together for a border box of this size, by columns and
    /// around its top left corner: the origin is not in it.
    pub fn matrix(&self, width: f32, height: f32) -> Matrix4 {
        let r = &*self.rare;
        let all = [&r.translate, &r.rotate, &r.scale, &r.transform];
        matrix(all.into_iter(), width, height)
    }

    /// `transform` as `getComputedStyle()` has it, for a border box of this
    /// size: `none`, `matrix()` or `matrix3d()`.
    pub fn transform_text(&self, width: f32, height: f32) -> String {
        matrix_text(&self.rare.transform, width, height)
    }

    /// Whether any of the transform properties is set, even if it does not
    /// move anything.
    #[inline]
    pub fn is_transformed(&self) -> bool {
        let r = &*self.rare;
        !(r.transform.is_empty()
            && r.translate.is_empty()
            && r.rotate.is_empty()
            && r.scale.is_empty())
    }

    /// All containment, that of `container-type` and `content-visibility`
    /// included. With `content-visibility: auto` there is also
    /// [`Contain::SIZE`] while the content is skipped, which only layout knows.
    pub fn contains(&self) -> Contain {
        let r = &*self.rare;
        let size = match r.container_type {
            ContainerType::Normal => Contain::NONE,
            ContainerType::InlineSize => Contain::INLINE_SIZE,
            ContainerType::Size => Contain::SIZE,
        };
        let skips = match r.content_visibility {
            ContentVisibility::Visible => 0,
            ContentVisibility::Auto => 7,
            ContentVisibility::Hidden => 31,
        };
        Contain(r.contain.0 | size.0 | skips)
    }

    /// Whether a box with this style is the containing block of fixed boxes
    /// and a stacking context, whatever its position.
    #[inline]
    pub fn holds_fixed(&self) -> bool {
        let r = &*self.rare;
        self.is_transformed()
            || r.contain.0 & 3 != 0
            || r.content_visibility != ContentVisibility::Visible
            || r.will_change == Effect::Contains
            || r.moving & 2 != 0
            || !(r.filter.is_empty() && r.backdrop_filter.is_empty())
            || r.extra.as_ref().is_some_and(|x| {
                x.perspective.is_some() || x.transform_style == TransformStyle::Preserve3d
            })
    }

    /// Whether a box with this style is a stacking context whatever its
    /// position.
    #[inline]
    pub fn is_isolated(&self) -> bool {
        let r = &*self.rare;
        let effects = [r.isolation, r.will_change];
        r.opacity < 1.0
            || self.holds_fixed()
            || r.extra
                .as_ref()
                .is_some_and(|x| x.backface_visibility == BackfaceVisibility::Hidden)
            || effects != [Effect::None; 2]
            || r.moving != 0
            || r.mix_blend_mode != BlendMode::Normal
            || r.clip_path.is_some()
            || !r.mask_image.is_empty()
    }

    /// The four margins.
    pub fn margin(&self) -> Sides<&LengthOrAuto> {
        let l = &*self.layout;
        Sides {
            top: &l.margin_top,
            right: &l.margin_right,
            bottom: &l.margin_bottom,
            left: &l.margin_left,
        }
    }

    /// The four paddings.
    pub fn padding(&self) -> Sides<&LengthPercentage> {
        let l = &*self.layout;
        Sides {
            top: &l.padding_top,
            right: &l.padding_right,
            bottom: &l.padding_bottom,
            left: &l.padding_left,
        }
    }

    /// `top`, `right`, `bottom`, `left`.
    pub fn inset(&self) -> Sides<&LengthOrAuto> {
        let l = &*self.layout;
        Sides {
            top: &l.top,
            right: &l.right,
            bottom: &l.bottom,
            left: &l.left,
        }
    }

    /// Used border widths in px.
    pub fn border_width(&self) -> Sides<f32> {
        let v = &*self.visual;
        Sides {
            top: v.border_top_width,
            right: v.border_right_width,
            bottom: v.border_bottom_width,
            left: v.border_left_width,
        }
    }

    /// Border line styles.
    pub fn border_style(&self) -> Sides<BorderStyle> {
        let v = &*self.visual;
        Sides {
            top: v.border_top_style,
            right: v.border_right_style,
            bottom: v.border_bottom_style,
            left: v.border_left_style,
        }
    }

    /// Border colours with `currentcolor` resolved.
    pub fn border_color(&self) -> Sides<Rgba> {
        let (v, c) = (&*self.visual, self.text.color);
        Sides {
            top: v.border_top_color.resolve(c),
            right: v.border_right_color.resolve(c),
            bottom: v.border_bottom_color.resolve(c),
            left: v.border_left_color.resolve(c),
        }
    }

    /// The background colour with `currentcolor` resolved.
    pub fn background_color(&self) -> Rgba {
        self.visual.background_color.resolve(self.text.color)
    }
}

// Every declaration has one: what is larger needs a box.
const _: () = assert!(size_of::<Value>() <= 40);
// All of them fit into an `IdSet`.
const _: () = assert!(PropertyId::ALL.len() <= 6 * 64);
