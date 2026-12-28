//! `lean_style`: CSS parsing, selector matching and the cascade for Leanium.
//!
//! [`compute_styles`] turns a [`Document`](lean_dom::Document) into a
//! [`StyleMap`]: one [`ComputedStyle`] per element, plus styles for
//! `::before` and `::after`. Equal styles are the same allocation, and each
//! style consists of four groups that are shared on their own.
//!
//! After a change to the document, [`StyleMap::restyle`] updates the map
//! without styling everything again.
//!
//! Networking is up to the caller, through [`StylesheetLoader`].
//!
//! ```
//! use lean_style::{compute_styles, Display, StyleContext};
//! let doc = lean_dom::parse_html(b"<style>p { color: red }</style><p>Hi</p>", None);
//! let styles = compute_styles(&doc, &StyleContext::new(1280.0, 720.0));
//! let p = doc.descendants(doc.root()).find(|&n| doc.tag_name(n) == Some("p")).unwrap();
//! let style = styles.get(p).unwrap();
//! assert_eq!(style.layout.display, Display::Block);
//! assert_eq!(style.text.color.r, 255);
//! ```
#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[macro_use]
mod values;

mod anchor;
mod animate;
mod attr;
mod calc;
mod cascade;
mod collect;
mod color;
mod containers;
mod counter_style;
mod declarations;
mod declared;
mod dropped;
mod easing;
mod engine;
mod forms;
mod geometry;
mod hints;
mod interpolate;
mod invalidate;
mod map;
mod matching;
mod media;
mod more;
mod motion;
mod page;
mod parse;
mod properties;
mod reach;
mod restyle;
mod rules;
mod scope;
mod scoped;
mod selector;
mod serialize;
mod short_text;
mod shift;
mod shorthands;
mod slots;
mod space;
mod state;
mod stylesheet;
mod timelines;
mod timing;
mod typed;
mod vars;
mod within;
#[cfg(test)]
mod wpt_values;
mod zoom;

pub use anchor::{
    AnchorFn, AnchorPart, AnchorRoom, AnchorScope, AreaSpan, Lines, PositionAnchor, PositionArea,
    PositionTry, TryFlip, TryOption, TryPlace, MAX_TRY_PLACES,
};
pub use animate::{
    AnimatedPart, AnimationError, AnimationEvent, AnimationEventKind, AnimationFrame, AnimationId,
    AnimationInfo, AnimationSource, Composited, PlayState, ReplaceState, Tick, ViewEffect,
};
pub use collect::{collect_sheets, SheetCache, SheetSet};
pub use containers::ContainerSize;
pub use counter_style::{CounterStyle, CounterSystem};
pub use declarations::{supports_property, PAINT_PROPERTIES};
pub use declared::{check_declaration, condition_text, DeclarationCheck};
pub use dropped::DroppedCss;
pub use easing::{Easing, StepPosition};
pub use engine::{compute_styles, compute_styles_with};
pub use geometry::SVG_GEOMETRY;
pub use map::{StyleMap, StyleMemory};
pub use media::{supports_condition, MediaQueryList};
pub use more::{
    ClipMargin, ColorSchemes, DecorationInset, EastAsianSet, EmphasisPosition, EmphasisStyle,
    FloatShape, FontPalette, FontSetting, FontSizeAdjust, HangingSet, HyphenLimits, ImageRepeat,
    ImageSide, ImageSides, ImageSlice, InitialLetter, LigatureSet, NumericSet, OffsetPath,
    OffsetPosition, OffsetRotate, PositionVisibility, TextBoxEdge, TextSizeAdjust, TouchAction,
};
pub use motion::{
    AnimationDirection, AnimationFill, AnimationName, AnimationPlayState, Composite, RangeEdge,
    RangeName, Time, TransitionBehavior, TransitionProperty,
};
pub use parse::CALC_SIZE;
pub use timelines::{Line, LineAxis, LineInset, LineScroller, Timeline};
pub use properties::{
    BoxStyle, ComputedStyle, ExtraStyle, FineStyle, MotionStyle, PropertyId, RareStyle,
    ScrollStyle, TextStyle, VisualStyle,
};
pub use reach::Reach;
pub use restyle::{Damage, RestyleResult, StyleChange};
pub use scoped::{Adopted, ScopedSheets};
pub use selector::{is_style_rule, supports_selector};
pub use serialize::{grid_value, property_value};
pub use space::{Matrix4, SpaceOp, Transforms};
pub use state::{ElementState, ElementStates};
pub use stylesheet::{
    FontFace, FontSource, ImportRule, Keyframe, Keyframes, SheetOptions, Stylesheet,
};
pub use timing::{AnimationPhase, EffectTiming, Moment};
pub use url::Url;
pub use values::*;
pub use vars::Registered;

/// Value of `prefers-color-scheme`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum ColorScheme {
    #[default]
    Light,
    Dark,
}

/// The medium being rendered to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum MediaType {
    #[default]
    Screen,
    Print,
}

/// A fetched style sheet.
#[derive(Clone, Debug, Default)]
pub struct LoadedCss {
    /// The decoded text.
    pub text: String,
    /// The URL after redirects, if it differs from the requested one.
    pub final_url: Option<String>,
}

/// Fetches external style sheets.
pub trait StylesheetLoader {
    /// Returns the sheet at an absolute URL, or `None` if it cannot be had
    /// (network error, wrong content type).
    fn load(&self, url: &str) -> Option<LoadedCss>;

    /// Like [`load`](Self::load), allowing a cache to lend the source while
    /// the collector parses it or looks it up among already parsed sheets.
    fn load_cow(&self, url: &str) -> Option<std::borrow::Cow<'_, LoadedCss>> {
        self.load(url).map(std::borrow::Cow::Owned)
    }

    /// What script has made of the sheet at this URL for one `<link>`, instead of
    /// [`load`](Self::load).
    fn changed(&self, link: lean_dom::NodeId, url: &str) -> Option<LoadedCss> {
        let _ = (link, url);
        None
    }
}

impl<F: Fn(&str) -> Option<LoadedCss>> StylesheetLoader for F {
    fn load(&self, url: &str) -> Option<LoadedCss> {
        self(url)
    }
}

/// The environment styles are computed for.
#[derive(Clone)]
pub struct StyleContext<'a> {
    /// Width and height in CSS px.
    pub viewport: (f32, f32),
    /// Width and height of the screen in CSS px, for `device-width` and the
    /// like. Without it, the viewport stands for the screen.
    pub screen: Option<(f32, f32)>,
    /// Device pixels per CSS px.
    pub device_pixel_ratio: f32,
    /// The document's URL.
    pub base_url: Option<Url>,
    /// Source of external sheets; without one they are skipped.
    pub loader: Option<&'a dyn StylesheetLoader>,
    /// Preferred colour scheme.
    pub color_scheme: ColorScheme,
    /// Medium.
    pub media: MediaType,
    /// The `medium` font size in px.
    pub default_font_size: f32,
    /// States such as `:hover` and `:checked`. Without a table no state
    /// pseudo-class matches.
    pub states: Option<&'a ElementStates>,
    /// Leaves the contents of `display: none` elements without a style, which
    /// saves time and memory; [`StyleMap::reveal`] styles them on request.
    /// Off by default.
    pub skip_hidden: bool,
    /// The sheets of shadow trees. With them, elements in shadow trees are
    /// styled as well, and styles are inherited along the flat tree; without
    /// them (the default) there is only the tree of the document. Rules in
    /// shadow trees see `:host` and what is slotted, those outside see parts.
    pub shadow: Option<&'a ScopedSheets>,
    /// Whether a custom element is defined, for `:defined`. It is asked about
    /// elements with a `-` in their name or an `is` attribute only. Without
    /// it, all are. Report changes with [`StyleChange::Defined`].
    pub is_defined: Option<&'a dyn Fn(lean_dom::NodeId) -> bool>,
    /// How much room scrollbars take, in px. 0 (the default) is for those that
    /// lie over the content; then `overflow: scroll` and `scrollbar-gutter`
    /// leave no room either, as CSS has it.
    pub scrollbar_room: f32,
    /// Threads used to style a whole document. 0 (the default) uses several
    /// for large documents only, 1 stays on the calling thread, and other
    /// numbers are used as given, up to 8.
    pub threads: usize,
    /// `prefers-reduced-motion: reduce`.
    pub reduced_motion: bool,
    /// The time of the page's animations in ms, from any fixed moment on.
    /// Animations and transitions run with it, see [`StyleMap::tick`];
    /// without one (the default) there are none.
    pub now: Option<f64>,
    /// Whether this is not the time of a frame: scripts run, or styles are
    /// asked for between two frames. Animations and transitions of style sheets
    /// that begin then stay at their beginning until the next frame, so that
    /// all of them start together. That is with
    /// [`StyleMap::begin_frame`] or a [`StyleMap::tick`] that has `false`
    /// here, one of which has to follow. Off by default.
    pub between_frames: bool,
}

impl<'a> StyleContext<'a> {
    /// A light screen of the given size with a 16px default font.
    pub fn new(width: f32, height: f32) -> Self {
        StyleContext {
            viewport: (width, height),
            screen: None,
            device_pixel_ratio: 1.0,
            base_url: None,
            loader: None,
            color_scheme: ColorScheme::Light,
            media: MediaType::Screen,
            default_font_size: 16.0,
            states: None,
            skip_hidden: false,
            shadow: None,
            is_defined: None,
            scrollbar_room: 0.0,
            threads: 0,
            reduced_motion: false,
            now: None,
            between_frames: false,
        }
    }

    /// Sets the table of element states.
    pub fn with_states(mut self, states: &'a ElementStates) -> Self {
        self.states = Some(states);
        self
    }

    /// Styles shadow trees with these sheets.
    pub fn with_shadow(mut self, sheets: &'a ScopedSheets) -> Self {
        self.shadow = Some(sheets);
        self
    }

    /// Sets the test for `:defined`.
    pub fn with_defined(mut self, is_defined: &'a dyn Fn(lean_dom::NodeId) -> bool) -> Self {
        self.is_defined = Some(is_defined);
        self
    }

    /// Runs animations, see [`now`](Self::now).
    pub fn with_now(mut self, now: f64) -> Self {
        self.now = Some(now);
        self
    }

    /// Sets the document URL. An invalid one is ignored.
    pub fn with_base_url(mut self, url: &str) -> Self {
        self.base_url = Url::parse(url).ok();
        self
    }

    /// Sets the loader.
    pub fn with_loader(mut self, loader: &'a dyn StylesheetLoader) -> Self {
        self.loader = Some(loader);
        self
    }
}
