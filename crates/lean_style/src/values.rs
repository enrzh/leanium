//! Computed value types. Lengths are CSS px; percentages are fractions
//! (`50%` is `0.5`) and stay unresolved until layout knows the basis.

use std::hash::{Hash, Hasher};
use std::mem::{discriminant, size_of};
use std::ops::Deref;
use std::rc::Rc;

use crate::anchor::AnchorFn;
use crate::calc::{self, Func};
use crate::zoom::Zoom;

/// What a style field needs so that equal groups can be shared: a hash that
/// agrees with `==`, and the heap bytes it holds.
///
/// Rare compound values hash only a summary; equality still decides.
pub(crate) trait Field {
    fn feed<H: Hasher>(&self, h: &mut H);
    fn heap(&self) -> usize {
        0
    }
}

impl Field for f32 {
    fn feed<H: Hasher>(&self, h: &mut H) {
        // `+ 0.0` turns -0.0 into 0.0, which compares equal to it.
        (self + 0.0).to_bits().hash(h)
    }
}

macro_rules! hash_fields {
    ($($t:ty),*) => {$(impl Field for $t {
        fn feed<H: Hasher>(&self, h: &mut H) { self.hash(h) }
    })*};
}
hash_fields!(bool, u8, u16, u32, i32, MaxLines);

macro_rules! summary_fields {
    ($($t:ty),* $(,)?) => {$(impl Field for $t {
        fn feed<H: Hasher>(&self, h: &mut H) { discriminant(self).hash(h) }
    })*};
}

impl Field for Rc<str> {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.hash(h)
    }
    fn heap(&self) -> usize {
        self.len() + 16
    }
}

/// Text that few styles have: unlike `Rc<str>`, a pointer to it is one word.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ThinStr(Rc<Box<str>>);

impl std::ops::Deref for ThinStr {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl From<&str> for ThinStr {
    fn from(text: &str) -> Self {
        ThinStr(Rc::new(text.into()))
    }
}

impl Field for ThinStr {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.0.hash(h)
    }
    fn heap(&self) -> usize {
        self.0.len() + 32
    }
}

/// The chosen list marker URL and its pixel density, shared by descendants.
#[derive(Clone, Debug, PartialEq)]
pub struct ListImage(Rc<MarkerImage>);

#[derive(Debug, PartialEq)]
struct MarkerImage {
    url: Rc<str>,
    density: f32,
}

impl ListImage {
    pub(crate) fn new(url: Rc<str>, density: f32) -> Self {
        Self(Rc::new(MarkerImage { url, density }))
    }

    /// Image pixels per CSS pixel.
    pub fn density(&self) -> f32 {
        self.0.density
    }
}

impl std::ops::Deref for ListImage {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0.url
    }
}

impl Field for ListImage {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.0.url.feed(h);
        self.density().feed(h);
    }
    fn heap(&self) -> usize {
        self.0.url.heap() + 16 + size_of::<MarkerImage>()
    }
}

impl Field for Rc<Box<str>> {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.hash(h)
    }
    fn heap(&self) -> usize {
        self.len() + 32
    }
}

impl<T: Field> Field for Option<T> {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.is_some().hash(h);
        if let Some(v) = self {
            v.feed(h)
        }
    }
    fn heap(&self) -> usize {
        self.as_ref().map_or(0, Field::heap)
    }
}

/// An immutable shared list. Cloning copies a pointer, which is one word: most
/// lists of a style are empty. Dereferences to a slice.
#[derive(Debug, PartialEq)]
pub struct List<T>(Option<Rc<Box<[T]>>>);

impl<T> Default for List<T> {
    fn default() -> Self {
        List(None)
    }
}

impl<T> Clone for List<T> {
    fn clone(&self) -> Self {
        List(self.0.clone())
    }
}

impl<T> List<T> {
    /// The empty list; does not allocate.
    pub const EMPTY: List<T> = List(None);
}

impl<T> From<Vec<T>> for List<T> {
    fn from(v: Vec<T>) -> Self {
        List((!v.is_empty()).then(|| Rc::new(v.into())))
    }
}

impl<T> Deref for List<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        self.0.as_deref().map_or(&[], |v| v)
    }
}

impl<T: Field> Field for List<T> {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.len().hash(h);
        self.iter().for_each(|v| v.feed(h))
    }
    fn heap(&self) -> usize {
        match &self.0 {
            None => 0,
            Some(v) => 32 + v.len() * size_of::<T>() + v.iter().map(Field::heap).sum::<usize>(),
        }
    }
}

macro_rules! keywords {
    ($($(#[$m:meta])* $name:ident { $($(#[$vm:meta])* $v:ident = $s:literal $(| $alias:literal)*,)+ })*) => {$(
        $(#[$m])*
        #[allow(missing_docs)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[repr(u8)]
        pub enum $name { $($(#[$vm])* $v,)+ }

        impl $name {
            pub(crate) fn from_keyword(s: &str) -> Option<Self> {
                $(if s.eq_ignore_ascii_case($s) $(|| s.eq_ignore_ascii_case($alias))* {
                    return Some($name::$v);
                })+
                None
            }
            /// The CSS keyword.
            pub fn as_str(self) -> &'static str {
                match self { $($name::$v => $s,)+ }
            }
        }
        impl Field for $name {
            fn feed<H: Hasher>(&self, h: &mut H) { self.hash(h) }
        }
    )*};
}

keywords! {
    /// `text-decoration-skip-ink`.
    SkipInk { Auto = "auto", None = "none", All = "all", }
    /// `text-emphasis-style`.
    EmphasisMark { Dot = "dot", Circle = "circle", DoubleCircle = "double-circle", Triangle = "triangle", Sesame = "sesame", }
    /// `text-align-last`.
    TextAlignLast {
        Auto = "auto", Start = "start", End = "end", Left = "left", Right = "right",
        Center = "center", Justify = "justify", MatchParent = "match-parent",
    }
    /// `text-justify`.
    TextJustify { Auto = "auto", None = "none", InterWord = "inter-word", InterCharacter = "inter-character" | "distribute", }
    /// `text-rendering`.
    TextRendering {
        Auto = "auto", OptimizeSpeed = "optimizespeed", OptimizeLegibility = "optimizelegibility",
        GeometricPrecision = "geometricprecision",
    }
    /// `line-break`.
    LineBreak { Auto = "auto", Loose = "loose", Normal = "normal", Strict = "strict", Anywhere = "anywhere", }
    /// `font-kerning`.
    FontKerning { Auto = "auto", Normal = "normal", None = "none", }
    /// `font-optical-sizing`.
    OpticalSizing { Auto = "auto", None = "none", }
    /// `font-variant-alternates`, without what `@font-feature-values` names.
    FontVariantAlternates { Normal = "normal", HistoricalForms = "historical-forms", }
    /// `font-variant-position`.
    FontVariantPosition { Normal = "normal", Sub = "sub", Super = "super", }
    /// `font-variant-emoji`.
    FontVariantEmoji { Normal = "normal", Text = "text", Emoji = "emoji", Unicode = "unicode", }
    /// What `font-size-adjust` makes equal.
    FontMetric {
        ExHeight = "ex-height", CapHeight = "cap-height", ChWidth = "ch-width",
        IcWidth = "ic-width", IcHeight = "ic-height",
    }
    /// `-webkit-font-smoothing`.
    FontSmoothing { Auto = "auto", None = "none", Antialiased = "antialiased", SubpixelAntialiased = "subpixel-antialiased", }
    /// `-webkit-text-security`.
    TextSecurity { None = "none", Disc = "disc", Circle = "circle", Square = "square", }
    /// `print-color-adjust`.
    PrintColorAdjust { Economy = "economy", Exact = "exact", }
    /// `forced-color-adjust`.
    ForcedColorAdjust { Auto = "auto", None = "none", PreserveParentColor = "preserve-parent-color", }
    /// `position-try-order`.
    PositionTryOrder {
        Normal = "normal", MostWidth = "most-width", MostHeight = "most-height",
        MostBlockSize = "most-block-size", MostInlineSize = "most-inline-size",
    }
    /// A side in `anchor()`.
    AnchorSide {
        Inside = "inside", Outside = "outside", Top = "top", Left = "left", Right = "right", Bottom = "bottom",
        Start = "start", End = "end", SelfStart = "self-start", SelfEnd = "self-end", Center = "center",
    }
    /// A size in `anchor-size()`.
    AnchorSize {
        Width = "width", Height = "height", Block = "block", Inline = "inline",
        SelfBlock = "self-block", SelfInline = "self-inline",
    }
    /// `interpolate-size`.
    InterpolateSize { NumericOnly = "numeric-only", AllowKeywords = "allow-keywords", }
    /// An edge of `text-box-edge`.
    TextEdge { Text = "text", Ideographic = "ideographic", IdeographicInk = "ideographic-ink", Cap = "cap", Ex = "ex", Alphabetic = "alphabetic", }
    /// `text-box-trim`.
    TextBoxTrim { None = "none", TrimStart = "trim-start", TrimEnd = "trim-end", TrimBoth = "trim-both", }
    /// `resize`.
    Resize { None = "none", Both = "both", Horizontal = "horizontal", Vertical = "vertical", Block = "block", Inline = "inline", }
    /// `overflow-anchor`.
    OverflowAnchor { Auto = "auto", None = "none", }
    /// `field-sizing`.
    FieldSizing { Fixed = "fixed", Content = "content", }
    /// `backface-visibility`.
    BackfaceVisibility { Visible = "visible", Hidden = "hidden", }
    /// `transform-style`.
    TransformStyle { Flat = "flat", Preserve3d = "preserve-3d", }
    /// `transform-box`.
    TransformBox {
        ViewBox = "view-box", ContentBox = "content-box", BorderBox = "border-box",
        FillBox = "fill-box", StrokeBox = "stroke-box",
    }
    /// `box-decoration-break`.
    BoxDecorationBreak { Slice = "slice", Clone = "clone", }
    /// `vector-effect`.
    VectorEffect { None = "none", NonScalingStroke = "non-scaling-stroke", }
    /// `mask-type`.
    MaskType { Luminance = "luminance", Alpha = "alpha", }
    /// `mask-border-mode`.
    MaskBorderMode { Alpha = "alpha", Luminance = "luminance", }
    /// A side of `border-image-repeat`.
    BorderRepeat { Stretch = "stretch", Repeat = "repeat", Round = "round", Space = "space", }
    /// `baseline-source`.
    BaselineSource { Auto = "auto", First = "first", Last = "last", }
    /// How long a `ray()` is.
    RaySize {
        ClosestSide = "closest-side", ClosestCorner = "closest-corner", FarthestSide = "farthest-side",
        FarthestCorner = "farthest-corner", Sides = "sides",
    }
    /// The box that an `offset-path` is in.
    CoordBox {
        BorderBox = "border-box", PaddingBox = "padding-box", ContentBox = "content-box",
        FillBox = "fill-box", StrokeBox = "stroke-box", ViewBox = "view-box",
    }
    /// The box that a `shape-outside` is in.
    FloatBox {
        MarginBox = "margin-box", BorderBox = "border-box", PaddingBox = "padding-box",
        ContentBox = "content-box",
    }
    /// `display`. Values are already blockified for the root, floats,
    /// absolutely positioned boxes and flex/grid items.
    Display {
        None = "none",
        Contents = "contents",
        Block = "block",
        WebkitBox = "-webkit-box",
        FlowRoot = "flow-root",
        Inline = "inline" | "ruby" | "math",
        InlineBlock = "inline-block",
        WebkitInlineBox = "-webkit-inline-box",
        ListItem = "list-item",
        Flex = "flex" | "-webkit-flex",
        InlineFlex = "inline-flex" | "-webkit-inline-flex",
        Grid = "grid",
        InlineGrid = "inline-grid",
        GridLanes = "grid-lanes",
        InlineGridLanes = "inline-grid-lanes",
        Table = "table",
        InlineTable = "inline-table",
        TableRowGroup = "table-row-group",
        TableHeaderGroup = "table-header-group",
        TableFooterGroup = "table-footer-group",
        TableRow = "table-row",
        TableCell = "table-cell",
        TableColumnGroup = "table-column-group",
        TableColumn = "table-column",
        TableCaption = "table-caption",
    }
    /// `position`.
    Position {
        Static = "static",
        Relative = "relative",
        Absolute = "absolute",
        Fixed = "fixed",
        Sticky = "sticky" | "-webkit-sticky",
    }
    /// `float`. `None` when the box is absolutely positioned.
    Float { None = "none", Left = "left" | "inline-start", Right = "right" | "inline-end", }
    /// `clear`.
    Clear { None = "none", Left = "left" | "inline-start", Right = "right" | "inline-end", Both = "both", }
    /// `box-sizing`.
    BoxSizing { ContentBox = "content-box", BorderBox = "border-box", }
    /// `overflow-x`, `overflow-y`.
    Overflow { Visible = "visible", Hidden = "hidden", Clip = "clip", Scroll = "scroll", Auto = "auto" | "overlay", }
    /// `table-layout`.
    TableLayout { Auto = "auto", Fixed = "fixed", }
    /// `border-*-style` and `outline-style`.
    BorderStyle {
        None = "none", Hidden = "hidden", Dotted = "dotted", Dashed = "dashed", Solid = "solid",
        Double = "double", Groove = "groove", Ridge = "ridge", Inset = "inset", Outset = "outset",
    }
    /// One axis of `background-repeat`.
    RepeatMode { Repeat = "repeat", NoRepeat = "no-repeat", Space = "space", Round = "round", }
    /// `background-attachment`.
    BackgroundAttachment { Scroll = "scroll", Fixed = "fixed", Local = "local", }
    /// `background-origin` and `background-clip`.
    BackgroundBox { BorderBox = "border-box", PaddingBox = "padding-box", ContentBox = "content-box", Text = "text", }
    /// `font-style`.
    FontStyle { Normal = "normal", Italic = "italic", Oblique = "oblique", }
    /// `font-variant-caps`.
    FontVariantCaps {
        Normal = "normal", SmallCaps = "small-caps", AllSmallCaps = "all-small-caps",
        PetiteCaps = "petite-caps", AllPetiteCaps = "all-petite-caps", Unicase = "unicase",
        TitlingCaps = "titling-caps",
    }
    /// `text-align`. The `Legacy*` values come from `<center>` and the `align`
    /// attribute of block elements: like `Left`/`Center`/`Right` for lines,
    /// and they also align block-level children (such as tables) in the
    /// containing block.
    TextAlign {
        Start = "start", End = "end", Left = "left", Right = "right", Center = "center",
        Justify = "justify", JustifyAll = "justify-all",
        LegacyLeft = "-webkit-left" | "-moz-left",
        LegacyCenter = "-webkit-center" | "-moz-center",
        LegacyRight = "-webkit-right" | "-moz-right",
    }
    /// `text-transform`; see [`TextTransform::parts`].
    TextTransform {
        None = "none", Uppercase = "uppercase", Lowercase = "lowercase", Capitalize = "capitalize",
        FullWidth = "full-width", UppercaseFullWidth = "uppercase full-width",
        LowercaseFullWidth = "lowercase full-width", CapitalizeFullWidth = "capitalize full-width",
        FullSizeKana = "full-size-kana", UppercaseFullSizeKana = "uppercase full-size-kana",
        LowercaseFullSizeKana = "lowercase full-size-kana", CapitalizeFullSizeKana = "capitalize full-size-kana",
        FullBoth = "full-width full-size-kana", UppercaseFullBoth = "uppercase full-width full-size-kana",
        LowercaseFullBoth = "lowercase full-width full-size-kana",
        CapitalizeFullBoth = "capitalize full-width full-size-kana",
        MathAuto = "math-auto",
    }
    /// `white-space`. The other names are those of `white-space-collapse`.
    WhiteSpace {
        Normal = "normal" | "collapse", Nowrap = "nowrap", Pre = "pre",
        PreWrap = "pre-wrap" | "-moz-pre-wrap" | "preserve",
        PreLine = "pre-line" | "preserve-breaks", BreakSpaces = "break-spaces",
    }
    /// `word-break`.
    WordBreak { Normal = "normal", BreakAll = "break-all", KeepAll = "keep-all", BreakWord = "break-word", KeepHangul = "keep-hangul", }
    /// `overflow-wrap`.
    OverflowWrap { Normal = "normal", BreakWord = "break-word", Anywhere = "anywhere", }
    /// `hyphens`.
    Hyphens { None = "none", Manual = "manual", Auto = "auto", }
    /// `list-style-position`.
    ListStylePosition { Outside = "outside", Inside = "inside", }
    /// `border-collapse`.
    BorderCollapse { Separate = "separate", Collapse = "collapse", }
    /// `caption-side`.
    CaptionSide { Top = "top", Bottom = "bottom", }
    /// `empty-cells`.
    EmptyCells { Show = "show", Hide = "hide", }
    /// `visibility`.
    Visibility { Visible = "visible", Hidden = "hidden", Collapse = "collapse", }
    /// `direction`.
    Direction { Ltr = "ltr", Rtl = "rtl", }
    /// `cursor` (images are dropped; the fallback keyword is kept).
    Cursor {
        Auto = "auto", Default = "default", None = "none", ContextMenu = "context-menu", Help = "help",
        Pointer = "pointer" | "hand", Progress = "progress", Wait = "wait", Cell = "cell", Crosshair = "crosshair",
        Text = "text", VerticalText = "vertical-text", Alias = "alias", Copy = "copy", Move = "move",
        NoDrop = "no-drop", NotAllowed = "not-allowed", Grab = "grab" | "-webkit-grab",
        Grabbing = "grabbing" | "-webkit-grabbing",
        EResize = "e-resize", NResize = "n-resize", NeResize = "ne-resize", NwResize = "nw-resize",
        SResize = "s-resize", SeResize = "se-resize", SwResize = "sw-resize", WResize = "w-resize",
        EwResize = "ew-resize", NsResize = "ns-resize", NeswResize = "nesw-resize", NwseResize = "nwse-resize",
        ColResize = "col-resize", RowResize = "row-resize", AllScroll = "all-scroll",
        ZoomIn = "zoom-in", ZoomOut = "zoom-out",
    }
    /// `text-decoration-style`.
    TextDecorationStyle { Solid = "solid", Double = "double", Dotted = "dotted", Dashed = "dashed", Wavy = "wavy", }
    /// `continue`: what becomes of the content after the last line that shows.
    /// `Legacy` is `-webkit-legacy`, which only does something in a box with
    /// `-webkit-box-orient: vertical`.
    Continue {
        Normal = "normal", Collapse = "collapse", Discard = "discard", Legacy = "-webkit-legacy",
    }
    /// Main-axis distribution in a legacy flexible box.
    BoxPack { Start = "start", End = "end", Center = "center", Justify = "justify", }
    /// Cross-axis alignment in a legacy flexible box.
    BoxAlign { Start = "start", End = "end", Center = "center", Baseline = "baseline", Stretch = "stretch", }
    /// `-webkit-box-orient`.
    BoxOrient { Horizontal = "horizontal" | "inline-axis", Vertical = "vertical" | "block-axis", }
    /// `flex-direction`.
    FlexDirection { Row = "row", RowReverse = "row-reverse", Column = "column", ColumnReverse = "column-reverse", }
    /// `flex-wrap`.
    FlexWrap { Nowrap = "nowrap", Wrap = "wrap", WrapReverse = "wrap-reverse",
        Balance = "balance", BalanceReverse = "wrap-reverse balance", }
    /// `grid-lanes-pack`.
    GridLanesPack { Normal = "normal", Dense = "dense", }
    /// Values of the `align-*` and `justify-*` properties. `Auto` occurs only
    /// for `*-self`, the `Space*` values only for `*-content`.
    Align {
        Auto = "auto", Normal = "normal", Stretch = "stretch", Start = "start", End = "end",
        FlexStart = "flex-start", FlexEnd = "flex-end", FlowStart = "flow-start", FlowEnd = "flow-end", SelfStart = "self-start", SelfEnd = "self-end",
        Center = "center", Left = "left", Right = "right", Baseline = "baseline", LastBaseline = "last baseline",
        SpaceBetween = "space-between", SpaceAround = "space-around", SpaceEvenly = "space-evenly",
        SafeStart = "safe start", SafeEnd = "safe end", SafeFlexStart = "safe flex-start",
        SafeFlexEnd = "safe flex-end", SafeSelfStart = "safe self-start", SafeSelfEnd = "safe self-end",
        SafeCenter = "safe center", SafeLeft = "safe left", SafeRight = "safe right",
        SafeFlowStart = "safe flow-start", SafeFlowEnd = "safe flow-end",
        UnsafeStart = "unsafe start", UnsafeEnd = "unsafe end", UnsafeFlexStart = "unsafe flex-start",
        UnsafeFlexEnd = "unsafe flex-end", UnsafeSelfStart = "unsafe self-start", UnsafeSelfEnd = "unsafe self-end",
        UnsafeCenter = "unsafe center", UnsafeLeft = "unsafe left", UnsafeRight = "unsafe right",
        UnsafeFlowStart = "unsafe flow-start", UnsafeFlowEnd = "unsafe flow-end",
        AnchorCenter = "anchor-center",
    }
    /// `object-fit`.
    ObjectFit { Fill = "fill", Contain = "contain", Cover = "cover", None = "none", ScaleDown = "scale-down", }
    /// `appearance`: whether form controls keep their native look. All but
    /// `None` are the same as `Auto`, but scripts see which one it is.
    Appearance {
        Auto = "auto", None = "none", Textfield = "textfield", MenulistButton = "menulist-button",
        Button = "button", Checkbox = "checkbox", Listbox = "listbox", Menulist = "menulist",
        Meter = "meter", ProgressBar = "progress-bar", Radio = "radio", Searchfield = "searchfield",
        Textarea = "textarea", BaseSelect = "base-select",
    }
    /// `image-rendering`.
    ImageRendering {
        Auto = "auto" | "smooth" | "high-quality" | "optimizequality" | "-webkit-optimize-contrast",
        Pixelated = "pixelated" | "crisp-edges" | "-moz-crisp-edges" | "optimizespeed",
    }
    /// `pointer-events`; outside of SVG, all but `none` are as `auto`.
    PointerEvents {
        Auto = "auto", None = "none", VisiblePainted = "visiblepainted", VisibleFill = "visiblefill",
        VisibleStroke = "visiblestroke", Visible = "visible", Painted = "painted", Fill = "fill",
        Stroke = "stroke", All = "all", BoundingBox = "bounding-box",
    }
    /// `user-select`.
    UserSelect { Auto = "auto" | "text", None = "none", All = "all" | "contain", }
    /// `unicode-bidi`.
    UnicodeBidi {
        Normal = "normal", Embed = "embed", Isolate = "isolate" | "-webkit-isolate",
        BidiOverride = "bidi-override", IsolateOverride = "isolate-override", Plaintext = "plaintext",
    }
    /// `scroll-behavior`.
    ScrollBehavior { Auto = "auto", Smooth = "smooth", }
    /// `overscroll-behavior-x`, `overscroll-behavior-y`.
    OverscrollBehavior { Auto = "auto", Contain = "contain", None = "none", }
    /// The axes of `scroll-snap-type`; `None` is no snapping.
    SnapAxis { None = "none", X = "x", Y = "y", Block = "block", Inline = "inline", Both = "both", }
    /// One axis of `scroll-snap-align`.
    SnapEdge { None = "none", Start = "start", End = "end", Center = "center", }
    /// `scroll-snap-stop`.
    SnapStop { Normal = "normal", Always = "always", }
    /// `scrollbar-width`.
    ScrollbarWidth { Auto = "auto", Thin = "thin", None = "none", }
    /// `scrollbar-gutter`.
    ScrollbarGutter { Auto = "auto", Stable = "stable", BothEdges = "stable both-edges", }
    /// `text-underline-position`. `Left` and `Right` are the sides of
    /// vertical lines; on horizontal ones they are `Auto`, and the values with
    /// `Under` are `Under`.
    UnderlinePosition {
        Auto = "auto", FromFont = "from-font", Under = "under", Left = "left", Right = "right",
        UnderLeft = "under left", UnderRight = "under right",
        FromFontLeft = "from-font left", FromFontRight = "from-font right",
    }
    /// `column-span`.
    ColumnSpan { None = "none", All = "all", }
    /// `container-type`.
    ContainerType { Normal = "normal", InlineSize = "inline-size", Size = "size", }
    /// `column-fill`.
    ColumnFill { Balance = "balance" | "balance-all", Auto = "auto", }
    /// `break-before` and `break-after` for columns and pages.
    BreakBetween { Auto = "auto", Avoid = "avoid", Column = "column", All = "all", Page = "page" | "always" | "left" | "right" | "recto" | "verso", AvoidPage = "avoid-page", AvoidColumn = "avoid-column", }
    /// `break-inside` for columns and pages.
    BreakInside { Auto = "auto" | "avoid-region", AvoidPage = "avoid-page", AvoidColumn = "avoid-column", Avoid = "avoid", }
    /// `writing-mode`.
    WritingMode {
        HorizontalTb = "horizontal-tb" | "lr" | "lr-tb" | "rl" | "rl-tb",
        VerticalRl = "vertical-rl" | "tb" | "tb-rl", VerticalLr = "vertical-lr" | "tb-lr",
        SidewaysRl = "sideways-rl", SidewaysLr = "sideways-lr",
    }
    /// `text-wrap-mode`. The computed `white-space` already includes it.
    TextWrapMode { Wrap = "wrap", Nowrap = "nowrap", }
    /// `mix-blend-mode`.
    BlendMode {
        Normal = "normal", Multiply = "multiply", Screen = "screen", Overlay = "overlay",
        Darken = "darken", Lighten = "lighten", ColorDodge = "color-dodge", ColorBurn = "color-burn",
        HardLight = "hard-light", SoftLight = "soft-light", Difference = "difference",
        Exclusion = "exclusion", Hue = "hue", Saturation = "saturation", Color = "color",
        Luminosity = "luminosity", PlusDarker = "plus-darker", PlusLighter = "plus-lighter",
    }
    /// `mask-composite`: how a layer is combined with those below it. The
    /// aliases are the words of `-webkit-mask-composite`.
    MaskComposite {
        Add = "add" | "source-over", Subtract = "subtract" | "source-out",
        Intersect = "intersect" | "source-in", Exclude = "exclude" | "xor",
    }
    /// `text-wrap-style`; the finer points of `stable` are not told apart from
    /// `auto`.
    TextWrapStyle { Auto = "auto" | "stable", Balance = "balance", Pretty = "pretty", }
    /// `font-synthesis-weight` and the like: whether a face that a family does
    /// not have is made from another one.
    FontSynthesis { Auto = "auto", None = "none", }
    /// `content-visibility`.
    ContentVisibility { Visible = "visible", Auto = "auto", Hidden = "hidden", }
    /// `text-orientation`: how letters stand on vertical lines.
    TextOrientation {
        Mixed = "mixed", Upright = "upright", Sideways = "sideways" | "sideways-right",
    }
    /// `text-combine-upright`: whether the text of a box takes the place of one
    /// upright letter on a vertical line.
    TextCombineUpright { None = "none", All = "all", }
}

impl Display {
    /// True for boxes that sit in a line: `inline` and the `inline-*` values.
    pub fn is_inline_level(self) -> bool {
        use Display::*;
        matches!(
            self,
            Inline
                | InlineBlock
                | WebkitInlineBox
                | InlineFlex
                | InlineGrid
                | InlineGridLanes
                | InlineTable
        )
    }

    /// The block-level equivalent (CSS Display 3, "blockification").
    pub(crate) fn blockified(self) -> Display {
        use Display::*;
        match self {
            Inline | InlineBlock | TableRowGroup | TableHeaderGroup | TableFooterGroup
            | TableRow | TableCell | TableColumnGroup | TableColumn | TableCaption => Block,
            WebkitInlineBox => WebkitBox,
            InlineFlex => Flex,
            InlineGrid => Grid,
            InlineGridLanes => GridLanes,
            InlineTable => Table,
            other => other,
        }
    }

    pub(crate) fn is_in_line(self) -> bool {
        self.is_inline_level()
    }

    pub(crate) fn blockifies_children(self) -> bool {
        use Display::*;
        matches!(
            self,
            WebkitBox
                | WebkitInlineBox
                | Flex
                | InlineFlex
                | Grid
                | InlineGrid
                | GridLanes
                | InlineGridLanes
        )
    }
}

/// A calculation that still needs a percentage basis.
#[derive(Clone, Debug, PartialEq)]
pub enum CalcNode {
    /// `px + percent * basis`.
    Linear {
        /// Absolute part.
        px: f32,
        /// Percentage part, as a fraction.
        percent: f32,
    },
    /// Sum of the terms.
    Sum(Vec<CalcNode>),
    /// A term times a factor.
    Scale(f32, Box<CalcNode>),
    /// `min()`.
    Min(Vec<CalcNode>),
    /// `max()`.
    Max(Vec<CalcNode>),
    /// `fit-content()` or `stretch()` around the only term of a [`Size`]; see
    /// [`Size::within`].
    Within(Within, LengthPercentage),
    /// `calc-size()` as the only term of a [`Size`]; see [`Size::calc_size`].
    Sized(Box<CalcSize>),
    /// `size` in the calculation of a `calc-size()`.
    Basis,
    /// Any other function or product of things with percentages.
    Math(Box<MathNode>),
    /// `anchor()` or `anchor-size()`, which only layout knows. Until it says
    /// so with [`with_anchors`](crate::ComputedStyle::with_anchors), this is
    /// what stands in for it.
    Anchor(Box<AnchorFn>),
}

/// A calculation that is not a sum of parts of the basis; see
/// [`CalcNode::Math`].
#[derive(Clone, Debug, PartialEq)]
pub struct MathNode(Math);

#[derive(Clone, Debug, PartialEq)]
enum Math {
    Times(CalcNode, CalcNode),
    Over(CalcNode, CalcNode),
    Function(Func, Vec<CalcNode>),
}

/// `calc-size()`: a size made of another one.
#[derive(Clone, Debug, PartialEq)]
pub struct CalcSize {
    basis: SizeBasis,
    /// With [`CalcNode::Basis`] where `size` is.
    value: CalcNode,
}

/// What a [`CalcSize`] is made of.
#[derive(Clone, Debug, PartialEq)]
pub enum SizeBasis {
    /// `any`: nothing, the calculation does not ask for it.
    Any,
    /// `content`, for `flex-basis` only.
    Content,
    /// A keyword, or a length, which may be a `calc-size()` itself. Never
    /// `none`.
    Size(Size),
}

impl CalcSize {
    pub(crate) fn new(basis: SizeBasis, value: CalcNode) -> Self {
        let value = value.tidy();
        CalcSize { basis, value }
    }

    /// Whether the size that it is made of is one with a percentage.
    pub(crate) fn is_part(&self) -> bool {
        matches!(self.basis(), SizeBasis::Size(Size::Length(l)) if l.has_percent())
    }

    pub(crate) fn parts(&self) -> (&SizeBasis, &CalcNode) {
        (&self.basis, &self.value)
    }

    pub(crate) fn parts_mut(&mut self) -> (&mut SizeBasis, &mut CalcNode) {
        (&mut self.basis, &mut self.value)
    }

    /// The `calc-size()` that is the basis of this one.
    fn inner(&self) -> Option<&CalcSize> {
        match &self.basis {
            SizeBasis::Size(s) => s.calc_size(),
            _ => None,
        }
    }

    /// What layout has to find the size for first, going through all that are
    /// inside of each other. With [`SizeBasis::Any`] or a length there is
    /// nothing to find, and [`resolve`](Self::resolve) takes any size.
    /// Except if the length has a percentage of a size that is not definite:
    /// then it stands for `auto`, or for `none` in the largest size.
    pub fn basis(&self) -> &SizeBasis {
        let mut c = self;
        while let Some(inner) = c.inner() {
            c = inner;
        }
        &c.basis
    }

    /// The value in px, never negative, for the content box size that the
    /// [`basis`](Self::basis) stands for and what percentages are of. That is
    /// 0 if there is nothing definite; see [`resolve_open`](Self::resolve_open)
    /// for a basis with a percentage.
    pub fn resolve(&self, size: f32, percent_of: f32) -> f32 {
        self.value_of(size, percent_of, false)
    }

    /// The same if percentages are of nothing definite. One in the basis
    /// makes it `size`, that of the content, and all others are 0.
    pub fn resolve_open(&self, size: f32) -> f32 {
        self.value_of(size, 0.0, true)
    }

    fn value_of(&self, size: f32, percent_of: f32, open: bool) -> f32 {
        let size = match (self.inner(), &self.basis) {
            (Some(inner), _) => inner.value_of(size, percent_of, open),
            (None, SizeBasis::Size(Size::Length(l))) if !(open && l.has_percent()) => {
                l.resolve(percent_of).max(0.0)
            }
            _ => size,
        };
        let known = CalcNode::Linear {
            px: size,
            percent: 0.0,
        };
        // Bounded in every step: they multiply.
        let new = self.value.with_basis(&known).resolve(percent_of);
        crate::parse::finite(new).max(0.0)
    }

    /// The same as one calculation with a keyword or nothing.
    /// `None` if that would be too long, as it doubles when `size` is there
    /// twice.
    pub(crate) fn flat(&self) -> Option<CalcSize> {
        let (basis, by) = match (&self.basis, self.inner()) {
            (_, Some(inner)) => {
                let inner = inner.flat()?;
                (inner.basis, inner.value)
            }
            (SizeBasis::Size(Size::Length(l)), _) => (SizeBasis::Any, l.node()),
            _ => return Some(self.clone()),
        };
        let new = CalcSize::new(basis, self.value.with_basis(&by));
        (crate::interpolate::count(&new.value) <= crate::interpolate::MAX_TERMS).then_some(new)
    }
}

impl CalcNode {
    /// The same with the lengths first, then what `size` is multiplied by, and
    /// then everything else, so that equal ones look the same.
    fn tidy(self) -> CalcNode {
        fn collect(n: CalcNode, f: f32, sum: &mut [f32; 3], rest: &mut Vec<CalcNode>) {
            match n {
                CalcNode::Linear { px, percent } => {
                    sum[0] += px * f;
                    sum[1] += percent * f;
                }
                CalcNode::Basis => sum[2] += f,
                CalcNode::Scale(g, n) => collect(*n, f * g, sum, rest),
                CalcNode::Sum(all) => all.into_iter().for_each(|n| collect(n, f, sum, rest)),
                n => rest.push(crate::parse::scale(n, crate::parse::finite(f))),
            }
        }
        let (mut sum, mut rest) = ([0.0; 3], Vec::new());
        collect(self, 1.0, &mut sum, &mut rest);
        let [px, percent, size] = sum.map(crate::parse::finite);
        let mut all = Vec::new();
        if (px, percent) != (0.0, 0.0) {
            all.push(CalcNode::Linear { px, percent });
        }
        match size {
            0.0 => {}
            1.0 => all.push(CalcNode::Basis),
            f => all.push(CalcNode::Scale(f, Box::new(CalcNode::Basis))),
        }
        for n in rest {
            all.push(match n {
                CalcNode::Scale(1.0, n) => *n,
                n => n,
            });
        }
        match (all.len(), all.pop()) {
            (1, Some(n)) => n,
            (_, Some(n)) => {
                all.push(n);
                CalcNode::Sum(all)
            }
            _ => CalcNode::Linear {
                px: 0.0,
                percent: 0.0,
            },
        }
    }

    /// With something in the place of `size`.
    fn with_basis(&self, by: &CalcNode) -> CalcNode {
        let all = |v: &[CalcNode]| v.iter().map(|n| n.with_basis(by)).collect();
        match self {
            CalcNode::Basis => by.clone(),
            CalcNode::Sum(v) => CalcNode::Sum(all(v)),
            CalcNode::Min(v) => CalcNode::Min(all(v)),
            CalcNode::Max(v) => CalcNode::Max(all(v)),
            CalcNode::Scale(f, n) => crate::parse::scale(n.with_basis(by), *f),
            CalcNode::Math(m) => {
                let mut m = m.clone();
                for part in m.parts_mut() {
                    *part = part.with_basis(by);
                }
                CalcNode::Math(m)
            }
            CalcNode::Anchor(f) => {
                let mut f = f.clone();
                if let Some(LengthPercentage::Calc(n)) = &mut f.fallback {
                    *n = Rc::new(n.with_basis(by));
                }
                CalcNode::Anchor(f)
            }
            CalcNode::Linear { .. } | CalcNode::Within(..) | CalcNode::Sized(_) => self.clone(),
        }
    }

    /// Makes all percentages this many times as large.
    pub(crate) fn widen(&mut self, by: f32) {
        match self {
            CalcNode::Linear { percent, .. } => *percent *= by,
            CalcNode::Sum(all) | CalcNode::Min(all) | CalcNode::Max(all) => {
                all.iter_mut().for_each(|n| n.widen(by))
            }
            CalcNode::Scale(_, n) => n.widen(by),
            CalcNode::Within(_, LengthPercentage::Percent(p)) => *p *= by,
            CalcNode::Within(_, LengthPercentage::Calc(n)) => Rc::make_mut(n).widen(by),
            CalcNode::Within(..) => {}
            // It has grown with the lengths, too.
            CalcNode::Basis => *self = CalcNode::Scale(by, Box::new(CalcNode::Basis)),
            CalcNode::Sized(c) => {
                c.value.widen(by);
                match &mut c.basis {
                    SizeBasis::Size(Size::Length(LengthPercentage::Percent(p))) => *p *= by,
                    SizeBasis::Size(Size::Length(LengthPercentage::Calc(n))) => {
                        Rc::make_mut(n).widen(by)
                    }
                    _ => {}
                }
            }
            CalcNode::Math(m) => m.parts_mut().into_iter().for_each(|n| n.widen(by)),
            // It has grown, too, but not what stands in for it.
            CalcNode::Anchor(f) => {
                if let Some(l) = &mut f.fallback {
                    l.zoom(1.0 / by);
                }
                let own = std::mem::replace(self, CalcNode::Basis);
                *self = CalcNode::Scale(by, Box::new(own));
            }
        }
    }
}

impl MathNode {
    pub(crate) fn times(a: CalcNode, b: CalcNode) -> CalcNode {
        CalcNode::Math(Box::new(MathNode(Math::Times(a, b))))
    }

    pub(crate) fn over(a: CalcNode, b: CalcNode) -> CalcNode {
        CalcNode::Math(Box::new(MathNode(Math::Over(a, b))))
    }

    pub(crate) fn function(f: Func, args: Vec<CalcNode>) -> CalcNode {
        CalcNode::Math(Box::new(MathNode(Math::Function(f, args))))
    }

    fn of(&self, basis: f64) -> f64 {
        match &self.0 {
            Math::Times(a, b) => a.of(basis) * b.of(basis),
            Math::Over(a, b) => a.of(basis) / b.of(basis),
            Math::Function(f, args) => {
                let v: Vec<f64> = args.iter().map(|a| a.of(basis)).collect();
                calc::apply(*f, &v)
            }
        }
    }

    /// Whether the text is that of a function.
    pub(crate) fn is_function(&self) -> bool {
        matches!(self.0, Math::Function(..))
    }

    /// The parts, for walking through all of it.
    pub(crate) fn parts(&self) -> Vec<&CalcNode> {
        match &self.0 {
            Math::Times(a, b) | Math::Over(a, b) => vec![a, b],
            Math::Function(_, args) => args.iter().collect(),
        }
    }

    pub(crate) fn parts_mut(&mut self) -> Vec<&mut CalcNode> {
        match &mut self.0 {
            Math::Times(a, b) | Math::Over(a, b) => vec![a, b],
            Math::Function(_, args) => args.iter_mut().collect(),
        }
    }

    /// The text, with that of the parts.
    pub(crate) fn text(&self, part: &dyn Fn(&CalcNode) -> String) -> String {
        match &self.0 {
            Math::Times(a, b) => format!("({}) * ({})", part(a), part(b)),
            Math::Over(a, b) => format!("({}) / ({})", part(a), part(b)),
            Math::Function(f, args) => {
                let args: Vec<String> = args.iter().map(part).collect();
                calc::function_text(*f, &args.join(", "))
            }
        }
    }
}

/// The functions among sizes. Both take the room there is supposed to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Within {
    /// `fit-content()`: the size of the content, but no more than that.
    FitContent,
    /// `stretch()`: all of that, margins included.
    Stretch,
}

impl CalcNode {
    /// The value for a percentage basis in px.
    pub fn resolve(&self, basis: f32) -> f32 {
        match self {
            CalcNode::Linear { px, percent } => px + percent * basis,
            CalcNode::Sum(v) => v.iter().map(|n| n.resolve(basis)).sum(),
            CalcNode::Scale(f, n) => f * n.resolve(basis),
            CalcNode::Min(v) => v
                .iter()
                .map(|n| n.resolve(basis))
                .fold(f32::INFINITY, f32::min),
            CalcNode::Max(v) => v
                .iter()
                .map(|n| n.resolve(basis))
                .fold(f32::NEG_INFINITY, f32::max),
            CalcNode::Within(_, l) => l.resolve(basis),
            CalcNode::Sized(c) => c.resolve(0.0, basis),
            CalcNode::Basis => 0.0,
            CalcNode::Math(m) => calc::settle(m.of(basis.into())),
            CalcNode::Anchor(f) => f.fallback.as_ref().map_or(0.0, |l| l.resolve(basis)),
        }
    }

    /// The same without limits, for the inside of functions.
    pub(crate) fn of(&self, basis: f64) -> f64 {
        match self {
            CalcNode::Linear { px, percent } => f64::from(*px) + f64::from(*percent) * basis,
            CalcNode::Sum(v) => v.iter().map(|n| n.of(basis)).sum(),
            CalcNode::Scale(f, n) => f64::from(*f) * n.of(basis),
            CalcNode::Math(m) => m.of(basis),
            CalcNode::Min(v) | CalcNode::Max(v) => {
                let v: Vec<f64> = v.iter().map(|n| n.of(basis)).collect();
                let min = matches!(self, CalcNode::Min(_));
                calc::apply(if min { Func::Min } else { Func::Max }, &v)
            }
            CalcNode::Within(..) | CalcNode::Sized(_) | CalcNode::Basis | CalcNode::Anchor(_) => {
                self.resolve(basis as f32).into()
            }
        }
    }

    /// The bytes of all of it.
    fn bytes(&self) -> usize {
        size_of::<CalcNode>()
            + match self {
                CalcNode::Linear { .. } | CalcNode::Basis => 0,
                CalcNode::Sized(c) => {
                    let basis = match &c.basis {
                        SizeBasis::Size(s) => s.heap(),
                        _ => 0,
                    };
                    size_of::<CalcSize>() + basis + c.value.bytes()
                }
                CalcNode::Sum(v) | CalcNode::Min(v) | CalcNode::Max(v) => {
                    v.iter().map(CalcNode::bytes).sum()
                }
                CalcNode::Scale(_, n) => n.bytes(),
                CalcNode::Math(m) => m.parts().into_iter().map(CalcNode::bytes).sum(),
                CalcNode::Within(_, l) => l.heap(),
                CalcNode::Anchor(f) => size_of::<AnchorFn>() + f.fallback.heap(),
            }
    }

    /// Whether there are percentages only, and no lengths.
    pub(crate) fn is_relative(&self) -> bool {
        match self {
            CalcNode::Linear { px, .. } => *px == 0.0,
            CalcNode::Sum(v) | CalcNode::Min(v) | CalcNode::Max(v) => {
                v.iter().all(CalcNode::is_relative)
            }
            CalcNode::Scale(_, n) => n.is_relative(),
            CalcNode::Math(m) => m.parts().into_iter().all(CalcNode::is_relative),
            CalcNode::Within(..) | CalcNode::Sized(_) | CalcNode::Basis | CalcNode::Anchor(_) => {
                false
            }
        }
    }
}

/// The values of `text-transform` by what they do to widths and kana, and to
/// the case of letters.
const TRANSFORMS: [[TextTransform; 4]; 4] = {
    use TextTransform::*;
    [
        [None, Uppercase, Lowercase, Capitalize],
        [
            FullWidth,
            UppercaseFullWidth,
            LowercaseFullWidth,
            CapitalizeFullWidth,
        ],
        [
            FullSizeKana,
            UppercaseFullSizeKana,
            LowercaseFullSizeKana,
            CapitalizeFullSizeKana,
        ],
        [
            FullBoth,
            UppercaseFullBoth,
            LowercaseFullBoth,
            CapitalizeFullBoth,
        ],
    ]
};

impl TextTransform {
    /// What it does to the case of letters, whether they become as wide as
    /// ideographs, and whether small kana become large.
    pub fn parts(self) -> (TextTransform, bool, bool) {
        for (i, row) in TRANSFORMS.iter().enumerate() {
            if let Some(k) = row.iter().position(|t| *t == self) {
                return (TRANSFORMS[0][k], i & 1 != 0, i & 2 != 0);
            }
        }
        (self, false, false)
    }

    pub(crate) fn from_parts(case: usize, full_width: bool, full_size_kana: bool) -> Self {
        TRANSFORMS[usize::from(full_width) + 2 * usize::from(full_size_kana)][case.min(3)]
    }
}

/// Positions, and what they are with `safe` and with `unsafe` in front.
const GUARDED: [[Align; 3]; 11] = [
    [Align::Start, Align::SafeStart, Align::UnsafeStart],
    [Align::End, Align::SafeEnd, Align::UnsafeEnd],
    [
        Align::FlexStart,
        Align::SafeFlexStart,
        Align::UnsafeFlexStart,
    ],
    [Align::FlexEnd, Align::SafeFlexEnd, Align::UnsafeFlexEnd],
    [
        Align::SelfStart,
        Align::SafeSelfStart,
        Align::UnsafeSelfStart,
    ],
    [Align::SelfEnd, Align::SafeSelfEnd, Align::UnsafeSelfEnd],
    [Align::Center, Align::SafeCenter, Align::UnsafeCenter],
    [Align::Left, Align::SafeLeft, Align::UnsafeLeft],
    [Align::Right, Align::SafeRight, Align::UnsafeRight],
    [
        Align::FlowStart,
        Align::SafeFlowStart,
        Align::UnsafeFlowStart,
    ],
    [Align::FlowEnd, Align::SafeFlowEnd, Align::UnsafeFlowEnd],
];

impl Align {
    /// The value without `safe` or `unsafe`, and whether the first was there:
    /// then what is too large is aligned to the start, so that nothing of it is
    /// out of reach. `flow-start` and `flow-end` are `flex-start` and
    /// `flex-end`, as they do the same, and `anchor-center` is what it is
    /// without an anchor, `center`.
    pub fn safety(self) -> (Align, bool) {
        let (a, safe) = match GUARDED.iter().find(|g| g[1..].contains(&self)) {
            Some(g) => (g[0], g[1] == self),
            None => (self, false),
        };
        let a = match a {
            Align::FlowStart => Align::FlexStart,
            Align::FlowEnd => Align::FlexEnd,
            Align::AnchorCenter => Align::Center,
            a => a,
        };
        (a, safe)
    }

    /// The value as scripts see it when it is computed: `flex-start` and
    /// `flex-end` are old names of `flow-start` and `flow-end`.
    pub fn computed(self) -> Align {
        match self {
            Align::FlexStart => Align::FlowStart,
            Align::FlexEnd => Align::FlowEnd,
            Align::SafeFlexStart => Align::SafeFlowStart,
            Align::SafeFlexEnd => Align::SafeFlowEnd,
            Align::UnsafeFlexStart => Align::UnsafeFlowStart,
            Align::UnsafeFlexEnd => Align::UnsafeFlowEnd,
            a => a,
        }
    }

    /// Whether `unsafe` is in front: it is aligned as asked for, even if parts
    /// of it are out of reach then.
    pub fn is_unsafe(self) -> bool {
        GUARDED.iter().any(|g| g[2] == self)
    }

    /// The value with `safe` or `unsafe` in front. `None` where that makes no
    /// sense.
    pub(crate) fn guarded(self, safe: bool) -> Option<Align> {
        let g = GUARDED.iter().find(|g| g[0] == self)?;
        Some(if safe { g[1] } else { g[2] })
    }
}

/// A length, a percentage, or a calculation mixing both.
#[derive(Clone, Debug, PartialEq)]
pub enum LengthPercentage {
    /// CSS px.
    Px(f32),
    /// A fraction of the property's basis: `50%` is `0.5`.
    Percent(f32),
    /// Anything that mixes the two.
    Calc(Rc<CalcNode>),
}

impl LengthPercentage {
    /// Zero px.
    pub const ZERO: LengthPercentage = LengthPercentage::Px(0.0);

    /// The value in px for a percentage basis in px. `calc()` results are not
    /// clamped; clamp at zero where the property does not allow negatives.
    pub fn resolve(&self, basis: f32) -> f32 {
        match self {
            LengthPercentage::Px(v) => *v,
            LengthPercentage::Percent(p) => p * basis,
            LengthPercentage::Calc(n) => n.resolve(basis),
        }
    }

    /// The px value, if it does not depend on a basis.
    pub fn to_px(&self) -> Option<f32> {
        match self {
            LengthPercentage::Px(v) => Some(*v),
            _ => None,
        }
    }

    /// True if a percentage is involved.
    pub fn has_percent(&self) -> bool {
        !matches!(self, LengthPercentage::Px(_))
    }
}

impl LengthPercentage {
    #[inline]
    pub(crate) fn sized(&self) -> Option<&CalcSize> {
        let LengthPercentage::Calc(n) = self else {
            return None;
        };
        match &**n {
            CalcNode::Sized(c) => Some(c),
            _ => None,
        }
    }

    pub(crate) fn node(&self) -> CalcNode {
        let (px, percent) = match self {
            LengthPercentage::Px(v) => (*v, 0.0),
            LengthPercentage::Percent(v) => (0.0, *v),
            LengthPercentage::Calc(n) => return (**n).clone(),
        };
        CalcNode::Linear { px, percent }
    }
}

impl Field for LengthPercentage {
    fn feed<H: Hasher>(&self, h: &mut H) {
        discriminant(self).hash(h);
        match self {
            LengthPercentage::Px(v) | LengthPercentage::Percent(v) => v.feed(h),
            LengthPercentage::Calc(_) => {}
        }
    }
    fn heap(&self) -> usize {
        match self {
            LengthPercentage::Calc(n) => 16 + n.bytes(),
            _ => 0,
        }
    }
}

/// `auto` or a length: margins and insets.
#[derive(Clone, Debug, PartialEq)]
pub enum LengthOrAuto {
    /// `auto`.
    Auto,
    /// A length or percentage.
    Length(LengthPercentage),
}

impl LengthOrAuto {
    /// The px value for a basis, or `None` for `auto`.
    pub fn resolve(&self, basis: f32) -> Option<f32> {
        match self {
            LengthOrAuto::Auto => None,
            LengthOrAuto::Length(l) => Some(l.resolve(basis)),
        }
    }
}

impl Field for LengthOrAuto {
    fn feed<H: Hasher>(&self, h: &mut H) {
        discriminant(self).hash(h);
        if let LengthOrAuto::Length(l) = self {
            l.feed(h)
        }
    }
}

/// `width`, `height` and their `min-`/`max-` forms.
#[derive(Clone, Debug, PartialEq)]
pub enum Size {
    /// `auto` (never for `max-*`).
    Auto,
    /// `none` (only for `max-*`).
    None,
    /// A length or percentage.
    Length(LengthPercentage),
    /// `min-content`.
    MinContent,
    /// `max-content`.
    MaxContent,
    /// `fit-content`.
    FitContent,
    /// `stretch`, `-webkit-fill-available`.
    Stretch,
}

impl Size {
    /// The function and its argument, if the size is one of [`Within`].
    #[inline]
    pub fn within(&self) -> Option<(Within, &LengthPercentage)> {
        let Size::Length(LengthPercentage::Calc(n)) = self else {
            return None;
        };
        match &**n {
            CalcNode::Within(f, l) => Some((*f, l)),
            _ => None,
        }
    }

    /// The `calc-size()` that the size is. It is a [`Size::Length`] for all
    /// that do not ask.
    #[inline]
    pub fn calc_size(&self) -> Option<&CalcSize> {
        match self {
            Size::Length(l) => l.sized(),
            _ => None,
        }
    }

    /// The px value for a basis, if this is a length or percentage.
    pub fn resolve(&self, basis: f32) -> Option<f32> {
        match self {
            Size::Length(l) => Some(l.resolve(basis)),
            _ => None,
        }
    }
}

impl Field for Size {
    fn feed<H: Hasher>(&self, h: &mut H) {
        discriminant(self).hash(h);
        if let Size::Length(l) = self {
            l.feed(h)
        }
    }
}

/// `flex-basis`.
#[derive(Clone, Debug, PartialEq)]
pub enum FlexBasis {
    /// `auto`: use `width`/`height`.
    Auto,
    /// `content`.
    Content,
    /// A length or percentage.
    Length(LengthPercentage),
    /// The size keywords and functions: never `Auto`, `None` or a plain length.
    Size(Rc<Size>),
}

/// `z-index`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ZIndex {
    /// `auto`.
    Auto,
    /// A stack level.
    Index(i32),
}

/// `vertical-align`.
#[derive(Clone, Debug, PartialEq)]
#[allow(missing_docs)]
pub enum VerticalAlign {
    Baseline,
    Sub,
    Super,
    Top,
    TextTop,
    Middle,
    Bottom,
    TextBottom,
    /// Raised by a length; percentages refer to the line height.
    Length(LengthPercentage),
}

impl VerticalAlign {
    /// Whether this is a value of `baseline-shift`.
    pub(crate) fn is_shift(&self) -> bool {
        use VerticalAlign::*;
        matches!(self, Sub | Super | Top | Bottom | Length(_))
    }

    /// The part that is `baseline-shift`.
    pub(crate) fn shift(&self) -> VerticalAlign {
        match self.is_shift() {
            true => self.clone(),
            false => VerticalAlign::Length(LengthPercentage::ZERO),
        }
    }
}

/// `line-height`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineHeight {
    /// Use the font's metrics.
    Normal,
    /// A multiple of the font size.
    Number(f32),
    /// Absolute.
    Px(f32),
}

/// `max-lines`: after how many lines the rest is left out, if `continue` asks
/// for that.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MaxLines {
    /// `auto`: after those that fit into the height.
    #[default]
    Auto,
    /// After this many, however high the box is.
    Count(u32),
    /// Whichever comes first.
    CountOrAuto(u32),
}

impl MaxLines {
    /// The number, if there is one.
    pub fn count(self) -> Option<u32> {
        match self {
            MaxLines::Auto => None,
            MaxLines::Count(n) | MaxLines::CountOrAuto(n) => Some(n),
        }
    }
}

impl LineHeight {
    /// About how high a line is in px, for lengths in `lh`. What fonts ask for
    /// is not known here, but nearly always close to this.
    pub(crate) fn px(self, font_size: f32) -> f32 {
        match self {
            LineHeight::Normal => font_size * 1.2,
            LineHeight::Number(n) => font_size * n,
            LineHeight::Px(px) => px,
        }
    }
}

/// An sRGB colour, 8 bits per channel, not premultiplied.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    /// Opaque black.
    pub const BLACK: Rgba = Rgba::rgb(0, 0, 0);
    /// Fully transparent.
    pub const TRANSPARENT: Rgba = Rgba {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };

    /// An opaque colour.
    pub const fn rgb(r: u8, g: u8, b: u8) -> Rgba {
        Rgba { r, g, b, a: 255 }
    }
}

/// A colour that may refer to the element's `color`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Color {
    /// `currentcolor`.
    Current,
    /// A fixed colour.
    Rgba(Rgba),
}

impl Color {
    /// `transparent`.
    pub const TRANSPARENT: Color = Color::Rgba(Rgba::TRANSPARENT);

    /// The colour to paint, given the element's `text.color`.
    pub fn resolve(self, current: Rgba) -> Rgba {
        match self {
            Color::Current => current,
            Color::Rgba(c) => c,
        }
    }
}

/// One `font-family` entry.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum FontFamily {
    /// A family name, as written.
    Named(Rc<str>),
    Serif,
    SansSerif,
    Monospace,
    Cursive,
    Fantasy,
    SystemUi,
    Emoji,
    Math,
}

/// `text-overflow` at the end of a line.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum TextOverflow {
    Clip,
    Ellipsis,
    /// This instead of an ellipsis.
    String(ThinStr),
}

/// `list-style-type`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum ListStyleType {
    None,
    Disc,
    Circle,
    Square,
    Decimal,
    DecimalLeadingZero,
    LowerAlpha,
    UpperAlpha,
    LowerRoman,
    UpperRoman,
    LowerGreek,
    DisclosureOpen,
    DisclosureClosed,
    /// A literal marker string.
    String(ThinStr),
    /// Another counter style name. Layout knows the predefined ones and shows
    /// the others as decimal.
    Named(ThinStr),
}

/// `border-spacing`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BorderSpacing {
    /// Between columns.
    pub x: f32,
    /// Between rows.
    pub y: f32,
}

/// A corner of `border-*-radius`.
#[derive(Clone, Debug, PartialEq)]
pub struct CornerRadius {
    /// Horizontal radius; percentages refer to the border box width.
    pub x: LengthPercentage,
    /// Vertical radius; percentages refer to the border box height.
    pub y: LengthPercentage,
}

/// The pivot of a transform, including the optional depth in CSS pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Position3D {
    /// From the left.
    pub x: LengthPercentage,
    /// From the top.
    pub y: LengthPercentage,
    /// Towards the viewer.
    pub z: f32,
}

/// Shared transform origin. The usual centre needs no allocation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pivot(pub(crate) Option<Rc<Position3D>>);

impl Pivot {
    const CENTER: &'static Position3D = &Position3D {
        x: LengthPercentage::Percent(0.5),
        y: LengthPercentage::Percent(0.5),
        z: 0.0,
    };

    pub(crate) fn new(p: Position3D) -> Self {
        Self((&p != Self::CENTER).then(|| Rc::new(p)))
    }
}

impl Deref for Pivot {
    type Target = Position3D;

    fn deref(&self) -> &Position3D {
        self.0.as_deref().unwrap_or(Self::CENTER)
    }
}

impl Field for Pivot {
    fn feed<H: Hasher>(&self, h: &mut H) {
        (**self).feed(h)
    }
    fn heap(&self) -> usize {
        self.0
            .as_ref()
            .map_or(0, |p| 16 + size_of::<Position3D>() + p.heap())
    }
}

/// A 2D position for `background-position` and `object-position`.
#[derive(Clone, Debug, PartialEq)]
pub struct Position2D {
    /// From the left.
    pub x: LengthPercentage,
    /// From the top.
    pub y: LengthPercentage,
}

/// `background-size`.
#[derive(Clone, Debug, PartialEq)]
pub enum BackgroundSize {
    /// `cover`.
    Cover,
    /// `contain`.
    Contain,
    /// Width and height.
    Size(LengthOrAuto, LengthOrAuto),
}

/// `background-repeat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BackgroundRepeat {
    /// Horizontal.
    pub x: RepeatMode,
    /// Vertical.
    pub y: RepeatMode,
}

/// A layer of `background-image`.
#[derive(Clone, Debug, PartialEq)]
pub enum BackgroundImage {
    /// `none`.
    None,
    /// An absolute URL and its resolution in dots per CSS pixel.
    Url(Rc<str>, f32),
    /// `linear-gradient()` and `repeating-linear-gradient()`.
    LinearGradient(Rc<LinearGradient>),
    /// `radial-gradient()` and `repeating-radial-gradient()`.
    RadialGradient(Rc<RadialGradient>),
    /// `conic-gradient()` and `repeating-conic-gradient()`.
    ConicGradient(Rc<ConicGradient>),
    /// A valid image type that is not implemented; paint nothing.
    Unsupported,
}

/// The size of a radial gradient's ending shape.
#[derive(Clone, Debug, PartialEq)]
pub enum RadialSize {
    /// `closest-side`.
    ClosestSide,
    /// `closest-corner`.
    ClosestCorner,
    /// `farthest-side`.
    FarthestSide,
    /// `farthest-corner`, the default.
    FarthestCorner,
    /// Radii; percentages refer to the width and height of the box.
    Radii(LengthPercentage, LengthPercentage),
}

/// `radial-gradient()`.
#[derive(Clone, Debug, PartialEq)]
pub struct RadialGradient {
    /// A circle instead of an ellipse.
    pub circle: bool,
    /// Size of the ending shape.
    pub size: RadialSize,
    /// The centre.
    pub position: Position2D,
    /// At least two stops; positions along the horizontal ray.
    pub stops: Vec<ColorStop>,
    /// `repeating-radial-gradient()`.
    pub repeating: bool,
}

/// `conic-gradient()`.
#[derive(Clone, Debug, PartialEq)]
pub struct ConicGradient {
    /// Where the gradient starts, clockwise from the top, in degrees.
    pub from: f32,
    /// The centre.
    pub position: Position2D,
    /// At least two stops; positions are fractions of a turn, given as
    /// percentages.
    pub stops: Vec<ColorStop>,
    /// `repeating-conic-gradient()`.
    pub repeating: bool,
}

/// `quotes`.
#[derive(Clone, Debug, PartialEq)]
pub enum Quotes {
    /// Typographic quotes.
    Auto,
    /// `none`: no marks.
    None,
    /// Opening and closing marks, outermost first; never empty.
    Pairs(Rc<Box<[(Rc<str>, Rc<str>)]>>),
}

/// Direction of a linear gradient.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GradientDirection {
    /// Clockwise from "to top", in degrees.
    Angle(f32),
    /// Towards a corner: `(right, bottom)`.
    Corner(bool, bool),
}

/// A colour stop.
#[derive(Clone, Debug, PartialEq)]
pub struct ColorStop {
    /// The colour.
    pub color: Color,
    /// Position on the gradient line, if given.
    pub position: Option<LengthPercentage>,
    /// How it goes on to the next one, if not in a line through sRGB.
    pub blend: Option<Rc<Blend>>,
}

/// The way from one colour of a gradient to the next.
#[derive(Clone, Debug, PartialEq)]
pub struct Blend {
    // Preserve exact endpoints when inherited currentColor can change the mix.
    pub(crate) dependent: Option<Rc<CurrentBlend>>,
    /// Colours at the same distance from each other between the two.
    pub colors: Vec<Color>,
    /// Where it is half way, if that is given.
    pub hint: Option<LengthPercentage>,
    /// The space as it was written, such as `in oklab`, or nothing. The first
    /// stop has that of the gradient.
    pub space: Box<str>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CurrentBlend {
    pub current: Rgba,
    pub road: crate::color::Road,
    pub ends: [Option<crate::color::Exact>; 2],
}

impl Blend {
    /// Intermediate stops for the colour of the element painting the gradient.
    pub fn colors_for(&self, current: Rgba, count: usize) -> std::borrow::Cow<'_, [Color]> {
        let Some(mix) = self.dependent.as_ref().filter(|m| m.current != current) else {
            return std::borrow::Cow::Borrowed(&self.colors);
        };
        let [a, b] = mix
            .ends
            .map(|c| c.or(Some(crate::color::Exact::of(current))));
        std::borrow::Cow::Owned(mix.road.between(a, b, self.hint.is_some(), count))
    }
}

impl ColorStop {
    /// The heap bytes of a list of them.
    fn bytes(list: &[ColorStop]) -> usize {
        let blend = |b: &Rc<Blend>| {
            16 + size_of::<Blend>()
                + b.colors.len() * size_of::<Color>()
                + b.space.len()
                + b.dependent
                    .as_ref()
                    .map_or(0, |_| 16 + size_of::<CurrentBlend>())
        };
        let more: usize = list
            .iter()
            .filter_map(|s| s.blend.as_ref())
            .map(blend)
            .sum();
        size_of_val(list) + more
    }
}

/// `linear-gradient()`.
#[derive(Clone, Debug, PartialEq)]
pub struct LinearGradient {
    /// Direction.
    pub direction: GradientDirection,
    /// At least two stops.
    pub stops: Vec<ColorStop>,
    /// `repeating-linear-gradient()`.
    pub repeating: bool,
}

/// A `box-shadow` or `text-shadow` (which has no spread and is never inset).
#[derive(Clone, Copy, Debug, PartialEq)]
#[allow(missing_docs)]
pub struct Shadow {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
    pub inset: bool,
}

/// `text-decoration-line`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub struct TextDecorationLine {
    pub underline: bool,
    pub overline: bool,
    pub line_through: bool,
}

/// A transform function in the plane. For the others see
/// [`SpaceOp`](crate::SpaceOp).
#[derive(Clone, Debug, PartialEq)]
pub enum TransformOp {
    /// `matrix(a, b, c, d, e, f)`.
    Matrix([f32; 6]),
    /// Percentages refer to the reference box.
    Translate(LengthPercentage, LengthPercentage),
    /// Factors for x and y.
    Scale(f32, f32),
    /// Degrees, clockwise.
    Rotate(f32),
    /// Degrees for x and y.
    Skew(f32, f32),
}

/// One function of `filter` or `backdrop-filter`. Amounts are numbers where
/// percentages are allowed, too.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FilterFunction {
    /// The standard deviation in pixels.
    Blur(f32),
    /// `drop-shadow()`: offset, standard deviation and colour.
    DropShadow {
        /// To the right.
        x: f32,
        /// Down.
        y: f32,
        /// The standard deviation.
        blur: f32,
        /// The colour.
        color: Color,
    },
    /// 1 changes nothing.
    Brightness(f32),
    /// 1 changes nothing.
    Contrast(f32),
    /// 0 to 1.
    Grayscale(f32),
    /// Degrees.
    HueRotate(f32),
    /// 0 to 1.
    Invert(f32),
    /// 0 to 1.
    Opacity(f32),
    /// 1 changes nothing.
    Saturate(f32),
    /// 0 to 1.
    Sepia(f32),
    /// A reference to an SVG filter, which is not painted.
    Url,
}

/// What a property does to the layers of a page, whether or not it is painted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Effect {
    /// Nothing.
    #[default]
    None,
    /// The box is a stacking context.
    Stacks,
    /// The box is also the containing block of fixed boxes.
    Contains,
}

/// `contain-intrinsic-width` and `-height`: how large the content counts as
/// where it is not looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct IntrinsicLength(u32);

impl IntrinsicLength {
    /// `none`.
    pub const NONE: Self = IntrinsicLength(f32::NAN.to_bits());
    /// The sign.
    const AUTO: u32 = 1 << 31;

    pub(crate) fn new(auto: bool, px: Option<f32>) -> Self {
        let bits = px.map_or(Self::NONE.0, |v| v.max(0.0).to_bits());
        IntrinsicLength(bits & !Self::AUTO | if auto { Self::AUTO } else { 0 })
    }

    /// `auto`: as large as it was the last time it was laid out.
    pub fn is_auto(self) -> bool {
        self.0 & Self::AUTO != 0
    }

    /// In px; `None` is `none`, which is like 0.
    pub fn px(self) -> Option<f32> {
        Some(f32::from_bits(self.0 & !Self::AUTO)).filter(|v| !v.is_nan())
    }
}

/// `contain`, as a set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Contain(pub(crate) u8);

#[allow(missing_docs)]
impl Contain {
    pub const NONE: Contain = Contain(0);
    pub const LAYOUT: Contain = Contain(1);
    pub const PAINT: Contain = Contain(2);
    pub const STYLE: Contain = Contain(4);
    pub const INLINE_SIZE: Contain = Contain(8);
    /// Includes [`INLINE_SIZE`](Self::INLINE_SIZE).
    pub const SIZE: Contain = Contain(24);

    /// Whether all kinds of containment of `other` are there.
    pub fn has(self, other: Contain) -> bool {
        self.0 & other.0 == other.0
    }
}

impl Field for Effect {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.hash(h)
    }
}

impl Field for Contain {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.hash(h)
    }
}

/// `aspect-ratio`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AspectRatio {
    /// `auto` is present: replaced elements prefer their natural ratio.
    pub auto: bool,
    /// Width divided by height.
    pub ratio: Option<f32>,
}

/// `clip: rect(top, right, bottom, left)`, offsets from the border box's
/// top-left corner; `Auto` is the matching edge.
#[derive(Clone, Debug, PartialEq)]
#[allow(missing_docs)]
pub struct ClipRect {
    pub top: LengthOrAuto,
    pub right: LengthOrAuto,
    pub bottom: LengthOrAuto,
    pub left: LengthOrAuto,
}

/// `scroll-snap-type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SnapType {
    /// Where there is snapping.
    pub axis: SnapAxis,
    /// `mandatory`; else `proximity`.
    pub mandatory: bool,
}

/// `scroll-snap-align`. The axes are those of the scrolled box around it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SnapAlign {
    /// Across the lines.
    pub block: SnapEdge,
    /// Along the lines.
    pub inline: SnapEdge,
}

/// `container-name`. Rare, so it is only a pointer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContainerNames(pub(crate) Option<Rc<Vec<Rc<str>>>>);

impl ContainerNames {
    /// Whether this is one of the names.
    pub fn has(&self, name: &str) -> bool {
        let names = self.0.iter().flat_map(|n| n.iter());
        names.into_iter().any(|n| **n == *name)
    }
}

impl Field for ContainerNames {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.0.hash(h)
    }
    fn heap(&self) -> usize {
        let names = self.0.iter().flat_map(|n| n.iter());
        names.map(|n| 32 + n.len()).sum::<usize>() + self.0.as_ref().map_or(0, |_| 40)
    }
}

/// The radius of `circle()` and `ellipse()`.
#[derive(Clone, Debug, PartialEq)]
pub enum ShapeRadius {
    /// Up to the closest side.
    ClosestSide,
    /// Up to the farthest side.
    FarthestSide,
    /// Percentages refer to the box in that direction, for a circle to its
    /// diagonal by the square root of two.
    Length(LengthPercentage),
}

/// `clip-path`.
#[derive(Clone, Debug, PartialEq)]
pub enum ClipPath {
    /// `inset()` of the border box: distances from the top, right, bottom and
    /// left, and the corners clockwise from the top left.
    Inset([LengthPercentage; 4], [CornerRadius; 4]),
    /// `circle()`: radius and centre in the border box.
    Circle(ShapeRadius, Position2D),
    /// `ellipse()`: horizontal and vertical radius, and the centre.
    Ellipse([ShapeRadius; 2], Position2D),
    /// The points of `polygon()`, and whether it is `evenodd`.
    Polygon(Box<[(LengthPercentage, LengthPercentage)]>, bool),
    /// The data of `path()` in pixels from the corner of the border box, and
    /// whether it is `evenodd`.
    Path(Rc<str>, bool),
    /// A local SVG clip path reference, including its leading hash.
    Fragment(Rc<str>),
    /// Another shape, which is not supported and does not clip.
    Other,
}

/// `content`.
#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    /// `normal`: no box for `::before`/`::after`.
    Normal,
    /// `none`.
    None,
    /// The parts to concatenate; may be a single empty string.
    Items(Rc<[ContentItem]>),
}

/// A part of `content`.
#[derive(Clone, Debug, PartialEq)]
#[allow(missing_docs)]
pub enum ContentItem {
    String(Rc<str>),
    /// An image URL.
    Url(Rc<str>),
    /// The value of this attribute of the originating element.
    Attr(Rc<str>),
    Counter(Rc<str>, ListStyleType),
    /// Name, separator, style.
    Counters(Rc<str>, Rc<str>, ListStyleType),
    OpenQuote,
    CloseQuote,
    NoOpenQuote,
    NoCloseQuote,
}

/// An entry of `counter-reset` or `counter-increment`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CounterChange {
    /// Counter name.
    pub name: Rc<str>,
    /// Value to set or add.
    pub value: i32,
}

/// One side of a track size.
#[derive(Clone, Debug, PartialEq)]
#[allow(missing_docs)]
pub enum TrackBreadth {
    Length(LengthPercentage),
    /// Flexible fraction; never a minimum.
    Fr(f32),
    Auto,
    MinContent,
    MaxContent,
}

/// A grid track size.
#[derive(Clone, Debug, PartialEq)]
pub enum TrackSize {
    /// A single breadth.
    Breadth(TrackBreadth),
    /// `minmax(min, max)`.
    MinMax(TrackBreadth, TrackBreadth),
    /// `fit-content(limit)`.
    FitContent(LengthPercentage),
}

/// An item of `grid-template-columns` / `grid-template-rows`.
#[derive(Clone, Debug, PartialEq)]
pub enum GridTrack {
    /// A track.
    Size(TrackSize),
    /// `[name ...]`: names of the line at this point.
    LineNames(Rc<[Rc<str>]>),
    /// `repeat(count, ...)`; the inner list has no nested repeats.
    Repeat(GridRepeat, List<GridTrack>),
    /// `subgrid`: the tracks of the grid around this one. Only at the start
    /// of a list; names of lines may follow, also inside of a `repeat()`.
    Subgrid,
}

/// The count of a `repeat()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GridRepeat {
    /// A fixed number, at most 10000.
    Count(u16),
    /// `auto-fill`.
    AutoFill,
    /// `auto-fit`.
    AutoFit,
}

/// A named area of `grid-template-areas`; line numbers start at 1, ends are
/// exclusive (the line after the last track).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub struct GridArea {
    pub name: Rc<str>,
    pub row_start: u32,
    pub row_end: u32,
    pub column_start: u32,
    pub column_end: u32,
}

/// `grid-template-areas`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub struct GridAreas {
    pub rows: u32,
    pub columns: u32,
    pub areas: Vec<GridArea>,
}

/// `grid-auto-flow`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct GridAutoFlow {
    /// `column` instead of `row`.
    pub column: bool,
    /// `dense`.
    pub dense: bool,
}

/// `grid-lanes-direction` (CSS Grid 3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct GridLanesDirection {
    /// `row` or `column`: the axis that has tracks. `None` is `normal`.
    pub rows: Option<bool>,
    /// `fill-reverse`: items stack up from the end.
    pub fill_reverse: bool,
    /// `track-reverse`: the first track is at the end.
    pub track_reverse: bool,
}

/// `fit-tolerance`: how much further along than the shortest track others may
/// be and still take the next item.
#[derive(Clone, Debug, PartialEq)]
pub enum FitTolerance {
    /// `normal`: 1em.
    Normal,
    /// Items go to the tracks in their order.
    Infinite,
    /// A length or a percentage of the container in the axis of the tracks.
    Length(LengthPercentage),
}

/// `grid-row-start` and friends.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum GridLine {
    /// `auto`.
    Auto,
    /// A line number; negative counts from the end. Never 0.
    Line(i32),
    /// `span n`.
    Span(u32),
    /// A named line, and which occurrence: negative counts from the end. 0 if
    /// there is only the name; that may also be the edge of an area.
    Named(Rc<str>, i32),
    /// `span n name`.
    SpanNamed(Rc<str>, u32),
}

/// Four sides, in CSS order.
#[derive(Clone, Copy, Debug, PartialEq)]
#[allow(missing_docs)]
pub struct Sides<T> {
    pub top: T,
    pub right: T,
    pub bottom: T,
    pub left: T,
}

summary_fields!(
    TextOverflow,
    FlexBasis,
    FitTolerance,
    VerticalAlign,
    LineHeight,
    BackgroundSize,
    TransformOp,
    FilterFunction,
    Content,
    TrackBreadth,
    TrackSize,
    GridTrack,
    Quotes,
);
hash_fields!(
    ZIndex,
    IntrinsicLength,
    Rgba,
    Color,
    FontFamily,
    ListStyleType,
    BackgroundRepeat,
    TextDecorationLine,
    CounterChange,
    GridAutoFlow,
    GridLanesDirection,
    GridLine,
    SnapType,
    SnapAlign
);

macro_rules! struct_fields {
    ($($t:ty { $($f:ident),* })*) => {$(impl Field for $t {
        fn feed<H: Hasher>(&self, h: &mut H) { $(self.$f.feed(h);)* }
        fn heap(&self) -> usize { 0 $(+ self.$f.heap())* }
    })*};
}
struct_fields! {
    BorderSpacing { x, y }
    CornerRadius { x, y }
    Position2D { x, y }
    Position3D { x, y, z }
    Shadow { x, y, blur, spread, color, inset }
    AspectRatio { auto, ratio }
    ClipRect { top, right, bottom, left }
}

impl Field for Rc<ClipRect> {
    fn feed<H: Hasher>(&self, h: &mut H) {
        (**self).feed(h)
    }
    fn heap(&self) -> usize {
        16 + size_of::<ClipRect>() + (**self).heap()
    }
}

impl Field for Rc<[Color; 2]> {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.hash(h)
    }
    fn heap(&self) -> usize {
        16 + size_of::<[Color; 2]>()
    }
}

impl Field for Rc<ClipPath> {
    fn feed<H: Hasher>(&self, h: &mut H) {
        discriminant(&**self).hash(h);
        if let ClipPath::Fragment(url) = &**self {
            url.hash(h);
        }
        if let ClipPath::Inset(sides, _) = &**self {
            sides.iter().for_each(|s| s.feed(h));
        }
    }
    fn heap(&self) -> usize {
        let points = match &**self {
            ClipPath::Polygon(points, _) => size_of_val(&**points),
            ClipPath::Path(data, _) | ClipPath::Fragment(data) => data.heap(),
            _ => 0,
        };
        16 + size_of::<ClipPath>() + points
    }
}

impl Field for BackgroundImage {
    fn feed<H: Hasher>(&self, h: &mut H) {
        discriminant(self).hash(h);
        if let BackgroundImage::Url(u, density) = self {
            u.feed(h);
            density.feed(h)
        }
    }
    fn heap(&self) -> usize {
        match self {
            BackgroundImage::Url(u, _) => u.heap(),
            BackgroundImage::LinearGradient(g) => {
                16 + size_of::<LinearGradient>() + ColorStop::bytes(&g.stops)
            }
            BackgroundImage::RadialGradient(g) => {
                16 + size_of::<RadialGradient>() + ColorStop::bytes(&g.stops)
            }
            BackgroundImage::ConicGradient(g) => {
                16 + size_of::<ConicGradient>() + ColorStop::bytes(&g.stops)
            }
            _ => 0,
        }
    }
}

impl Field for Rc<GridAreas> {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.hash(h)
    }
    fn heap(&self) -> usize {
        16 + size_of::<GridAreas>() + self.areas.len() * size_of::<GridArea>()
    }
}
