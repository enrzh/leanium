//! Glue between the `selectors` crate and `lean_dom`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::Hash;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

use cssparser::{Parser, ToCss};
use lean_dom::{atoms, Atom, AttrRef, Document, FlatChildren, Namespace, NodeId, QuirksMode};
use lean_sys::PageVec;
use precomputed_hash::PrecomputedHash;
use selectors::attr::{AttrSelectorOperation, CaseSensitivity, NamespaceConstraint};
use selectors::bloom::BloomFilter;
use selectors::matching::{matches_selector, ElementSelectorFlags, MatchingContext};
use selectors::parser::{
    Component, ParseRelative, RelativeSelector, Selector, SelectorList, SelectorParseErrorKind,
};
use selectors::{Element, OpaqueElement, SelectorImpl};

use crate::forms::FormState;
use crate::parse::Res;
use crate::rules::PageMap;
use crate::state::{is_disabled, is_open, ElementState, ElementStates};

// ----- names -----

/// An identifier in a selector. Independent of any document; the matching
/// atom of the document being styled is looked up once and remembered. Shared
/// between threads while a large document is matched.
#[derive(Clone)]
pub(crate) struct Name(Arc<NameData>);

struct NameData {
    text: Box<str>,
    hash: u32,
    /// The binding session (high half), and the index of the atom found in it
    /// or `u32::MAX`. One word, so threads never see a mix of two sessions.
    bound: AtomicU64,
}

thread_local! {
    /// Names seen while one sheet is parsed, so repeated ones are stored once.
    static POOL: RefCell<PageMap<Box<str>, Name>> = RefCell::default();
}

/// Frees the name pool; call after parsing a sheet.
pub(crate) fn clear_name_pool() {
    POOL.with(|p| p.take());
}

/// FNV-1a with a final mix; used for the ancestor bloom filter.
pub(crate) fn hash_str(s: &str) -> u32 {
    let h = s.bytes().fold(0x811c_9dc5_u32, |h, b| {
        (h ^ b as u32).wrapping_mul(0x0100_0193)
    });
    h ^ (h >> 15)
}

impl From<&str> for Name {
    fn from(s: &str) -> Self {
        POOL.with(|p| {
            let mut pool = p.borrow_mut();
            if let Some(n) = pool.get(s) {
                return n.clone();
            }
            let n = Name::unpooled(s);
            pool.insert(s.into(), n.clone());
            n
        })
    }
}

impl Name {
    fn unpooled(s: &str) -> Name {
        Name(Arc::new(NameData {
            text: s.into(),
            hash: hash_str(s),
            bound: AtomicU64::new(0),
        }))
    }

    pub fn as_str(&self) -> &str {
        &self.0.text
    }

    /// Whether this is the name of the atom in the tree's document.
    #[inline]
    fn is(&self, tree: &Tree, atom: Atom) -> bool {
        self.bind(tree) == atom.index()
    }

    #[inline]
    fn bind(&self, tree: &Tree) -> u32 {
        let bound = self.0.bound.load(Ordering::Relaxed);
        if (bound >> 32) as u32 == tree.session.0 {
            return bound as u32;
        }
        let atom = tree.doc.atom(&self.0.text).map_or(u32::MAX, Atom::index);
        let bound = (tree.session.0 as u64) << 32 | atom as u64;
        self.0.bound.store(bound, Ordering::Relaxed);
        atom
    }
}

impl Default for Name {
    fn default() -> Self {
        // Asked for each time an attribute selector is matched.
        thread_local!(static EMPTY: Name = Name::from(""));
        EMPTY.with(Name::clone)
    }
}
impl PartialEq for Name {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
            || (self.0.hash == other.0.hash && self.0.text == other.0.text)
    }
}
impl Eq for Name {}
impl fmt::Debug for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.text)
    }
}
impl ToCss for Name {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        cssparser::serialize_identifier(&self.0.text, dest)
    }
}
impl PrecomputedHash for Name {
    fn precomputed_hash(&self) -> u32 {
        self.0.hash
    }
}
impl AsRef<str> for Name {
    fn as_ref(&self) -> &str {
        &self.0.text
    }
}

/// An attribute value in a selector.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct AttrValue(Name);
impl From<&str> for AttrValue {
    fn from(s: &str) -> Self {
        AttrValue(s.into())
    }
}
impl AsRef<str> for AttrValue {
    fn as_ref(&self) -> &str {
        self.0.as_str()
    }
}
impl ToCss for AttrValue {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        cssparser::serialize_string(self.0.as_str(), dest)
    }
}

// ----- pseudo-classes and pseudo-elements -----

/// Pseudo-classes that are not about tree structure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PseudoClass {
    /// `:link`, `:any-link`.
    Link,
    /// `:defined`: false for the custom elements that are not known yet.
    Defined,
    /// `:open`.
    Open,
    /// `:host-context()`; only made inside of `:host()`.
    HostContext(SelectorList<Selectors>),
    /// `:has()` next to `:host`, about the shadow tree; only made inside of
    /// `:host()`. The selectors start at `:host`.
    HostHas(SelectorList<Selectors>),
    Lang(Arc<[Box<str>]>),
    /// `:dir()`; true for rtl.
    Dir(bool),
    /// A user action state; looked up in the table of the style context.
    Is(ElementState),
    /// `:checked`.
    Checked,
    /// `:disabled`, or `:enabled` if false.
    Disabled(bool),
    /// `:required`, `:valid` and the like.
    Form(FormState),
    /// `:heading`, or `:heading()` with the levels.
    Heading(Arc<[i32]>),
    /// `:has-slotted`.
    HasSlotted,
    /// A state that is not tracked, or `:visited`: never matches.
    Never,
}

impl ToCss for PseudoClass {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        match self {
            // Its names are what matters, see `Debug` of a selector.
            PseudoClass::HostContext(_) => dest.write_str(":host-context"),
            PseudoClass::HostHas(_) => dest.write_str(":host-has"),
            _ => write!(dest, ":{self:?}"),
        }
    }
}

impl selectors::parser::NonTSPseudoClass for PseudoClass {
    fn is_active_or_hover(&self) -> bool {
        matches!(
            self,
            PseudoClass::Is(ElementState::HOVER | ElementState::ACTIVE)
        )
    }
    fn is_user_action_state(&self) -> bool {
        matches!(self, PseudoClass::Is(_) | PseudoClass::Never)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PseudoElement {
    Before,
    After,
    Marker,
    /// Only controls with text have one, see [`is_text_control`].
    Placeholder,
    /// Only elements in the top layer have one.
    Backdrop,
    FirstLetter,
    FirstLine,
    FileButton,
    Scrollbar,
    ScrollbarThumb,
    ScrollbarTrack,
    SliderThumb,
    SliderTrack,
    ProgressBar,
    ProgressValue,
    /// One of [`APART`], whose styles only scripts ask for.
    Apart(u8),
    /// `::highlight(name)`, see [`highlight_named`].
    Highlight(Arc<str>),
    /// Kind and selector name (None for the universal selector).
    View(u8, Option<Arc<str>>),
    /// Parsed, not computed.
    Other,
}

/// Highlights queried through [`StyleMap::pseudo_style`](crate::StyleMap::pseudo_style).
const APART: [&str; 4] = [
    "selection",
    "target-text",
    "grammar-error",
    "spelling-error",
];

/// Keep names only as long as their selectors or cached answers live.
pub(crate) fn highlight_named(name: &str) -> PseudoElement {
    if name.len() > 1000 {
        return PseudoElement::Other;
    }
    PseudoElement::Highlight(name.into())
}

#[test]
fn pseudo_names_do_not_exhaust_a_process_pool() {
    for n in 0..20_001 {
        let name = format!("item{n}");
        assert!(PseudoElement::view("view-transition-new", &name).is_some());
    }
    assert!(matches!(highlight_named("later"), PseudoElement::Highlight(_)));
}

#[test]
fn highlight_names_do_not_exhaust_a_process_quota() {
    for i in 0..20_001 {
        assert!(highlight_named(&format!("note-{i}")).is_highlight());
    }
    assert_eq!(
        highlight_named("later"),
        PseudoElement::Highlight("later".into())
    );
}

/// Whether `::placeholder` applies to an element. These never show a marker, so
/// its style is kept where others have that of `::marker`.
pub(crate) fn is_text_control(doc: &Document, id: NodeId) -> bool {
    matches!(doc.tag(id), Some(lean_dom::atoms::INPUT | lean_dom::atoms::TEXTAREA))
}

impl PseudoElement {
    /// Only one kind of control can own the two slots on a given element.
    pub fn control_slot(&self, doc: &Document, id: NodeId) -> Option<usize> {
        let input = |kind: &str| {
            doc.tag(id) == Some(atoms::INPUT)
                && doc
                    .attr(id, atoms::TYPE)
                    .is_some_and(|s| s.eq_ignore_ascii_case(kind))
        };
        match self {
            Self::FileButton if input("file") => Some(0),
            Self::SliderTrack if input("range") => Some(0),
            Self::SliderThumb if input("range") => Some(1),
            Self::ProgressBar if doc.tag(id) == Some(atoms::PROGRESS) => Some(0),
            Self::ProgressValue if doc.tag(id) == Some(atoms::PROGRESS) => Some(1),
            _ => None,
        }
    }

    fn view(kind: &str, name: &str) -> Option<Self> {
        let kinds = [
            "view-transition-group",
            "view-transition-image-pair",
            "view-transition-old",
            "view-transition-new",
        ];
        let i = kinds.iter().position(|k| kind.eq_ignore_ascii_case(k))?;
        let number = match name {
            "*" => None,
            _ => match highlight_named(name) {
                Self::Highlight(n) => Some(n),
                _ => return None,
            },
        };
        Some(Self::View(i as u8, number))
    }

    pub fn applies(&self, target: &Self) -> bool {
        self == target
            || matches!((self, target), (Self::View(a, None), Self::View(b, _)) if a == b)
    }

    /// By its name without colons.
    pub fn by_name(name: &str) -> Option<Self> {
        if let Some((kind, arg)) = name.split_once('(') {
            return Self::view(kind, arg.strip_suffix(')')?.trim());
        }
        let is = |s: &str| name.eq_ignore_ascii_case(s);
        Some(match () {
            _ if is("view-transition") => Self::View(4, None),
            _ if is("before") => PseudoElement::Before,
            _ if is("after") => PseudoElement::After,
            _ if is("marker") => PseudoElement::Marker,
            _ if is("placeholder") => PseudoElement::Placeholder,
            _ if is("backdrop") => PseudoElement::Backdrop,
            _ if is("first-letter") => PseudoElement::FirstLetter,
            _ if is("first-line") => PseudoElement::FirstLine,
            _ if is("file-selector-button") => PseudoElement::FileButton,
            _ if is("-webkit-scrollbar-thumb") => PseudoElement::ScrollbarThumb,
            _ if is("-webkit-scrollbar-track") => PseudoElement::ScrollbarTrack,
            _ if is("-webkit-scrollbar") => PseudoElement::Scrollbar,
            _ if is("-webkit-slider-thumb") => PseudoElement::SliderThumb,
            _ if is("-webkit-slider-runnable-track") => PseudoElement::SliderTrack,
            _ if is("-webkit-progress-bar") => PseudoElement::ProgressBar,
            _ if is("-webkit-progress-value") => PseudoElement::ProgressValue,
            _ if is("-webkit-file-upload-button") => PseudoElement::FileButton,
            _ => PseudoElement::Apart(APART.iter().position(|s| is(s))? as u8),
        })
    }

    /// Whether a [`StyleMap`](crate::StyleMap) has the styles for it.
    pub fn is_kept(&self) -> bool {
        !matches!(
            self,
            Self::View(..)
                | PseudoElement::Apart(_)
                | PseudoElement::Highlight(_)
                | PseudoElement::Other
        )
    }

    /// Whether it inherits from that of the element around.
    pub fn is_highlight(&self) -> bool {
        matches!(self, PseudoElement::Apart(_) | PseudoElement::Highlight(_))
    }
}

impl ToCss for PseudoElement {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        write!(dest, "::{self:?}")
    }
}

impl selectors::parser::PseudoElement for PseudoElement {
    fn accepts_state_pseudo_classes(&self) -> bool {
        true
    }
    fn is_before_or_after(&self) -> bool {
        matches!(self, PseudoElement::Before | PseudoElement::After)
    }
    fn valid_after_slotted(&self) -> bool {
        true
    }
    /// `::before::marker` and the like.
    fn valid_after_before_or_after(&self) -> bool {
        !self.is_before_or_after()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Selectors;

impl SelectorImpl for Selectors {
    type ExtraMatchingData<'a> = ();
    type AttrValue = AttrValue;
    type Identifier = Name;
    type LocalName = Name;
    type NamespaceUrl = Name;
    type NamespacePrefix = Name;
    type BorrowedNamespaceUrl = Name;
    type BorrowedLocalName = Name;
    type NonTSPseudoClass = PseudoClass;
    type PseudoElement = PseudoElement;
}

// ----- parsing -----

/// The `@namespace` rules of a sheet.
#[derive(Clone, Debug, Default)]
pub(crate) struct Namespaces {
    pub default: Option<Name>,
    pub prefixes: Vec<(Name, Name)>,
}

struct SelectorParser<'a> {
    namespaces: &'a Namespaces,
    /// Inside a style rule, where `&` is allowed.
    nested: bool,
    /// There is a `:host-context()`.
    host_context: Cell<bool>,
    /// It was changed by [`wrap_host`].
    wrapped: bool,
    /// For `@supports`: nothing unknown is let pass.
    strict: bool,
}

/// The pseudo-class or pseudo-element that is not known, if that is the
/// reason.
pub(crate) struct SelectorError(Option<Box<str>>);
impl From<SelectorParseErrorKind> for SelectorError {
    fn from(_: SelectorParseErrorKind) -> Self {
        SelectorError(None)
    }
}
type SelRes<T> = Result<T, cssparser::ParseError<SelectorError>>;

fn unsupported<T>(name: &str) -> SelRes<T> {
    let name = name.to_ascii_lowercase().into();
    Err(cssparser::ParseError::custom(SelectorError(Some(name))))
}

impl<'i> selectors::Parser<'i> for SelectorParser<'_> {
    type Impl = Selectors;
    type Error = SelectorError;

    fn parse_nth_child_of(&self) -> bool {
        true
    }
    fn parse_is_and_where(&self) -> bool {
        true
    }
    fn parse_has(&self) -> bool {
        true
    }
    fn parse_host(&self) -> bool {
        true
    }
    fn parse_slotted(&self) -> bool {
        true
    }
    fn parse_part(&self) -> bool {
        true
    }
    fn parse_parent_selector(&self) -> bool {
        self.nested
    }
    fn allow_forgiving_selectors(&self) -> bool {
        !self.strict
    }
    fn default_namespace(&self) -> Option<Name> {
        self.namespaces.default.clone()
    }
    fn namespace_for_prefix(&self, prefix: &Name) -> Option<Name> {
        let mut all = self.namespaces.prefixes.iter().rev();
        all.find(|(p, _)| p == prefix).map(|(_, url)| url.clone())
    }
    fn is_is_alias(&self, name: &str) -> bool {
        name.eq_ignore_ascii_case("-webkit-any") || name.eq_ignore_ascii_case("matches")
    }

    fn parse_non_ts_pseudo_class(&self, name: &str) -> SelRes<PseudoClass> {
        const UNTRACKED: &[&str] = &[
            "visited",
            "target-within",
            "autofill",
            "-webkit-autofill",
            "playing",
            "paused",
            "picture-in-picture",
            "local-link",
            "blank",
            "active-view-transition",
            "seeking",
            "buffering",
            "stalled",
            "muted",
            "volume-locked",
        ];
        let is = |s: &str| name.eq_ignore_ascii_case(s);
        Ok(match () {
            _ if is("link") || is("any-link") || is("-webkit-any-link") => PseudoClass::Link,
            _ if is("hover") => PseudoClass::Is(ElementState::HOVER),
            _ if is("active") => PseudoClass::Is(ElementState::ACTIVE),
            _ if is("focus") => PseudoClass::Is(ElementState::FOCUS),
            _ if is("focus-visible") => PseudoClass::Is(ElementState::FOCUS_VISIBLE),
            _ if is("focus-within") => PseudoClass::Is(ElementState::FOCUS_WITHIN),
            _ if is("user-valid") => PseudoClass::Is(ElementState::USER_VALID),
            _ if is("user-invalid") => PseudoClass::Is(ElementState::USER_INVALID),
            _ if is("target") => PseudoClass::Is(ElementState::TARGET),
            _ if is("checked") => PseudoClass::Checked,
            _ if is("disabled") => PseudoClass::Disabled(true),
            _ if is("enabled") => PseudoClass::Disabled(false),
            _ if is("defined") => PseudoClass::Defined,
            _ if is("open") => PseudoClass::Open,
            _ if is("heading") => PseudoClass::Heading(Arc::from([])),
            _ if is("has-slotted") => PseudoClass::HasSlotted,
            _ if is("modal") => PseudoClass::Is(ElementState::MODAL),
            _ if is("popover-open") => PseudoClass::Is(ElementState::POPOVER_OPEN),
            _ if is("fullscreen") || is("-webkit-full-screen") => {
                PseudoClass::Is(ElementState::FULLSCREEN)
            }
            _ if UNTRACKED.iter().any(|s| is(s)) => PseudoClass::Never,
            _ => match FormState::from_name(name) {
                Some(s) => PseudoClass::Form(s),
                None => return unsupported(name),
            },
        })
    }

    fn parse_non_ts_functional_pseudo_class(
        &self,
        name: &str,
        input: &mut Parser<'i>,
        _after_part: bool,
    ) -> SelRes<PseudoClass> {
        if name.eq_ignore_ascii_case("lang") {
            let list = input.parse_comma_separated(|i| -> SelRes<Box<str>> {
                Ok(i.expect_ident_or_string()?.to_ascii_lowercase().into())
            })?;
            return Ok(PseudoClass::Lang(list.into()));
        }
        if name.eq_ignore_ascii_case("dir") {
            let dir = input.expect_ident_cloned()?;
            return Ok(match () {
                _ if dir.eq_ignore_ascii_case("rtl") => PseudoClass::Dir(true),
                _ if dir.eq_ignore_ascii_case("ltr") => PseudoClass::Dir(false),
                // Allowed, but nothing has it.
                _ => PseudoClass::Never,
            });
        }
        if name.eq_ignore_ascii_case("heading") {
            let list =
                input.parse_comma_separated(|i| -> SelRes<i32> { Ok(i.expect_integer()?) })?;
            return Ok(PseudoClass::Heading(list.into()));
        }
        if name.eq_ignore_ascii_case("host-context") {
            self.host_context.set(true);
            let list = SelectorList::parse(self, input, ParseRelative::No)?;
            // One compound selector.
            let is_plain = |s: &Selector<Selectors>| {
                !s.iter_raw_match_order()
                    .any(|c| c.is_combinator() || c.is_host())
            };
            return match list.slice() {
                [one] if is_plain(one) => Ok(PseudoClass::HostContext(list)),
                _ => Err(cssparser::ParseError::custom(SelectorError(None))),
            };
        }
        if self.wrapped && name == HOST_HAS {
            let mut all = Vec::new();
            input.parse_comma_separated(|i| -> SelRes<()> {
                let start = i.position();
                while i.next().is_ok() {}
                let text = format!(":host {}", i.slice_from(start));
                let list = SelectorList::parse(self, &mut Parser::new(&text), ParseRelative::No)?;
                all.extend(list.slice().iter().cloned());
                Ok(())
            })?;
            let is_plain = |s: &Selector<Selectors>| {
                s.pseudo_element().is_none() && !s.is_slotted() && !s.is_part() && !uses_has(s)
            };
            return match all.iter().all(is_plain) {
                true => Ok(PseudoClass::HostHas(SelectorList::from_iter(
                    all.into_iter(),
                ))),
                false => Err(cssparser::ParseError::custom(SelectorError(None))),
            };
        }
        const UNTRACKED: &[&str] = &["state", "active-view-transition-type"];
        if UNTRACKED.iter().any(|s| name.eq_ignore_ascii_case(s)) {
            input.next()?;
            while input.next().is_ok() {}
            return Ok(PseudoClass::Never);
        }
        unsupported(name)
    }

    fn parse_pseudo_element(&self, name: &str) -> SelRes<PseudoElement> {
        const KNOWN: &[&str] = &[
            "-webkit-scrollbar-track-piece",
            "-webkit-scrollbar-button",
            "-webkit-scrollbar-corner",
            "-webkit-resizer",
            "-webkit-search-cancel-button",
            "-webkit-inner-spin-button",
            "-webkit-outer-spin-button",
            "-webkit-color-swatch",
            "-webkit-color-swatch-wrapper",
            "-webkit-calendar-picker-indicator",
            "details-content",
            "cue",
            "checkmark",
            "picker-icon",
            "column",
            "scroll-marker",
            "scroll-marker-group",
            "search-text",
        ];
        let is = |s: &str| name.eq_ignore_ascii_case(s);
        if let Some(known) = PseudoElement::by_name(name) {
            return Ok(known);
        }
        Ok(match () {
            // The name from before there was a standard, in the sheets of many pages.
            _ if is("-webkit-input-placeholder") => PseudoElement::Placeholder,
            _ if KNOWN.iter().any(|s| is(s)) => PseudoElement::Other,
            // Unknown `-webkit-` pseudo-elements are valid and match nothing.
            _ if !self.strict
                && name
                    .get(..8)
                    .is_some_and(|p| p.eq_ignore_ascii_case("-webkit-")) =>
            {
                PseudoElement::Other
            }
            _ => return unsupported(name),
        })
    }

    fn parse_functional_pseudo_element(
        &self,
        name: &str,
        input: &mut Parser<'i>,
    ) -> SelRes<PseudoElement> {
        if name.eq_ignore_ascii_case("highlight") {
            let name = input.expect_ident_cloned()?;
            return Ok(highlight_named(&name));
        }
        if let Some(any) = PseudoElement::view(name, "*") {
            let target = if input.try_parse(|p| p.expect_delim('*')).is_ok() {
                any
            } else if let Ok(arg) = input.try_parse(|p| p.expect_ident_cloned()) {
                PseudoElement::view(name, &arg).unwrap_or(PseudoElement::Other)
            } else {
                input.next()?;
                PseudoElement::Other
            };
            // Class filters are parsed but do not match yet.
            if input.is_exhausted() {
                return Ok(target);
            }
            while input.next().is_ok() {}
            return Ok(PseudoElement::Other);
        }
        const KNOWN: &[&str] = &[
            "cue",
            "cue-region",
            "picker",
            "scroll-button",
            "view-transition-group-children",
        ];
        if !KNOWN.iter().any(|s| name.eq_ignore_ascii_case(s)) {
            return unsupported(name);
        }
        input.next()?;
        while input.next().is_ok() {}
        Ok(PseudoElement::Other)
    }
}

/// The crate matches one combinator per stack frame, so the length of a
/// selector is bounded, with that of the longest one in each list inside.
const MAX_COMPONENTS: usize = 512;

/// Bound on the simple selectors in one selector with all lists inside, and on
/// those a nested rule stands for when every `&` is written out; each level can
/// multiply it.
const MAX_WEIGHT: usize = 4096;

/// The selectors of an enclosing style rule.
#[derive(Clone)]
pub(crate) struct Parent {
    /// What `&` stands for; empty if it can match nothing.
    list: SelectorList<Selectors>,
    size: Size,
}

/// Parses a selector list without namespaces or nesting.
pub(crate) fn parse_selectors(input: &mut Parser) -> Res<SelectorList<Selectors>> {
    parse_rule_selectors(input, &Namespaces::default(), None, false)
        .map_err(|_| cssparser::ParseError::custom(()))
}

/// Whether the rest of the input is a selector that is known in all of its
/// parts, for `selector()` in `@supports`.
pub(crate) fn supports_strictly(input: &mut Parser, namespaces: &Namespaces) -> bool {
    let parser = SelectorParser {
        namespaces,
        nested: true,
        host_context: Cell::new(false),
        wrapped: false,
        strict: true,
    };
    SelectorList::parse(&parser, input, ParseRelative::No)
        .is_ok_and(|l| l.slice().len() == 1 && Size::of(l.slice(), Size::default()).fits())
}

/// Whether a selector list can be used here, as `querySelector` asks. Pseudo-classes that never match are valid.
pub fn supports_selector(selectors: &str) -> bool {
    Parser::new(selectors)
        .parse_entirely(parse_selectors)
        .is_ok()
}

/// Whether `text` is one style rule with valid selectors, as `insertRule()`
/// has to know. In `[a{}` the braces belong to the selector, so nobody
/// should split the text at the first one.
pub fn is_style_rule(text: &str) -> bool {
    let mut input = Parser::new(text);
    let selectors = input.parse_until_before(cssparser::Delimiter::CurlyBracketBlock, |i| {
        i.parse_entirely(parse_selectors)
    });
    selectors.is_ok() && input.expect_curly_bracket_block().is_ok() && input.is_exhausted()
}

/// An invalid selector list, with the name of the pseudo-class or
/// pseudo-element that is not known if that is the reason.
pub(crate) struct Rejected(pub Option<Box<str>>);

/// Parses the selectors of a style rule. In a nested rule `&` is replaced by
/// the parent's selectors; `scoped` is for one right inside of an `@scope`.
pub(crate) fn parse_rule_selectors(
    input: &mut Parser,
    namespaces: &Namespaces,
    parent: Option<&Parent>,
    scoped: bool,
) -> Result<SelectorList<Selectors>, Rejected> {
    let mut parser = SelectorParser {
        namespaces,
        nested: parent.is_some(),
        host_context: Cell::new(false),
        wrapped: false,
        strict: false,
    };
    let relative = match parent {
        Some(_) if scoped => ParseRelative::ForScope,
        Some(_) => ParseRelative::ForNesting,
        None => ParseRelative::No,
    };
    let rejected = |e: cssparser::ParseError<SelectorError>| match e.kind {
        cssparser::ParseErrorKind::Custom(SelectorError(name)) => Rejected(name),
        _ => Rejected(None),
    };
    let start = input.position();
    let mut list = SelectorList::parse(&parser, input, relative).map_err(rejected)?;
    let text = input.slice_from(start);
    let has = |name: &[u8]| {
        let mut all = text.as_bytes().windows(name.len());
        all.any(|w| w.eq_ignore_ascii_case(name))
    };
    if parser.host_context.get() || has(b":has(") && has(b":host") {
        // The host has no features, so only `:host()` can look at it.
        let text = wrap_host(text);
        parser.wrapped = true;
        let mut wrapped = Parser::new(&text);
        // A `:scope` in there is not seen from outside, so that the parser
        // would put one in front, which the host cannot be below.
        let is_implicit = |s: &Selector<Selectors>| {
            let mut all = s.iter_raw_match_order();
            all.any(|c| matches!(c, Component::ImplicitScope))
        };
        let own_scope = scoped && !list.slice().iter().any(is_implicit);
        let relative = match own_scope {
            true => ParseRelative::No,
            false => relative,
        };
        list = SelectorList::parse(&parser, &mut wrapped, relative).map_err(rejected)?;
    }
    let Some(parent) = parent else {
        // Most have no lists inside.
        let is_plain = !text.as_bytes().contains(&b'(');
        let fits = |s: &Selector<Selectors>| match is_plain {
            true => s.len() <= MAX_COMPONENTS,
            false => Size::of(std::slice::from_ref(s), Size::default()).fits(),
        };
        return match list.slice().iter().all(fits) {
            true => Ok(list),
            false => Err(Rejected(None)),
        };
    };
    if !Size::of(list.slice(), parent.size).fits() || parent.list.slice().is_empty() {
        return Err(Rejected(None));
    }
    Ok(list.replace_parent_selector(&parent.list))
}

/// The name of [`PseudoClass::HostHas`] in what [`wrap_host`] writes.
const HOST_HAS: &str = "-host-has";

/// Turns `:host-context(x)` into `:host(:host-context(x))`, and `:has(x)` next
/// to `:host` into `:host(:-host-has(x))`.
fn wrap_host(text: &str) -> String {
    /// A pair of parentheses, or the text as a whole.
    #[derive(Clone, Copy, Default)]
    struct Level {
        /// It is closed twice.
        twice: bool,
        /// What is in here is about the host from the start.
        outer: bool,
        /// The present compound selector is about the host.
        host: bool,
        /// There is something in that compound selector.
        started: bool,
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len() + 24);
    let mut open = vec![Level::default()];
    let (mut at, mut copied) = (0, 0);
    while let Some(&b) = bytes.get(at) {
        let here = |name: &str| {
            let own = bytes.get(at..at + name.len());
            own.is_some_and(|h| h.eq_ignore_ascii_case(name.as_bytes()))
        };
        let last = open.len() - 1;
        let now = &mut open[last];
        match b {
            b'\\' => at += 1,
            b'"' | b'\'' => {
                at += 1;
                while let Some(&c) = bytes.get(at).filter(|c| **c != b) {
                    at += 1 + (c == b'\\') as usize;
                }
            }
            b'/' if here("/*") => {
                let end = text.get(at + 2..).and_then(|t| t.find("*/"));
                at = end.map_or(bytes.len(), |e| at + 2 + e + 1);
            }
            b':' if here(":host-context(") => {
                (now.host, now.started) = (true, true);
                out.push_str(&text[copied..at]);
                out.push_str(":host(");
                (copied, at) = (at, at + ":host-context".len());
                open.push(Level {
                    twice: true,
                    ..Level::default()
                });
            }
            b':' if now.host && here(":has(") => {
                out.push_str(&text[copied..at]);
                out.push_str(":host(:");
                out.push_str(HOST_HAS);
                at += ":has".len();
                copied = at;
                open.push(Level {
                    twice: true,
                    ..Level::default()
                });
            }
            b':' => {
                now.started = true;
                let inner = [":not(", ":is(", ":where("].iter().find(|n| here(n));
                if let Some(name) = inner {
                    let outer = now.host;
                    at += name.len() - 1;
                    open.push(Level {
                        outer,
                        host: outer,
                        ..Level::default()
                    });
                } else if here(":host") {
                    let next = bytes.get(at + ":host".len());
                    let goes_on = |c: &u8| {
                        c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'\\') || *c > 127
                    };
                    now.host |= !next.is_some_and(goes_on);
                }
            }
            b'(' => open.push(Level::default()),
            b')' if last > 0 => {
                if now.twice {
                    out.push_str(&text[copied..at]);
                    out.push(')');
                    copied = at;
                }
                open.pop();
            }
            b',' => (now.host, now.started) = (now.outer, false),
            b'>' | b'+' | b'~' => now.host = false,
            _ if b.is_ascii_whitespace() => now.host &= !now.started,
            _ => now.started = true,
        }
        at += 1;
    }
    out.push_str(&text[copied..]);
    out
}

/// What `:host-context(x)` as written counts more or less than it does here:
/// it is one pseudo-class and its argument.
pub(crate) fn host_context_specificity(s: &Selector<Selectors>) -> u32 {
    let class = 1 << 10;
    let mut specificity = s.specificity();
    for c in s.iter_raw_match_order() {
        let Component::Host(Some(inner)) = c else {
            continue;
        };
        for c in inner.iter_raw_match_order() {
            // `:host` counts in each part of a `:has()`, too.
            let (l, extra) = match c {
                Component::NonTSPseudoClass(PseudoClass::HostContext(l)) => (l, class),
                Component::NonTSPseudoClass(PseudoClass::HostHas(l)) => (l, 3 * class),
                _ => continue,
            };
            let own = l.slice().iter().map(Selector::specificity).max();
            specificity = (specificity + own.unwrap_or(0)).saturating_sub(extra);
        }
    }
    specificity
}

impl Parent {
    /// `written` is the rule's own selector list after replacing `&`.
    pub fn new(written: &SelectorList<Selectors>) -> Self {
        // `&` cannot stand for a pseudo-element.
        let elements = |s: &&Selector<Selectors>| s.pseudo_element().is_none();
        let list = if written.slice().iter().all(|s| elements(&s)) {
            written.clone()
        } else {
            let some: Vec<_> = written.slice().iter().filter(elements).cloned().collect();
            SelectorList::from_iter(some.into_iter())
        };
        Parent {
            size: Size::of(list.slice(), Size::default()),
            list,
        }
    }
}

/// How large selectors are.
#[derive(Clone, Copy, Default)]
struct Size {
    /// The simple selectors in all of them and in all lists inside. Counting
    /// stops some way past the limit.
    all: usize,
    /// The parts of the longest one, with those of the longest one in a list
    /// inside, and so on: what matching may need of the stack.
    long: usize,
}

impl Size {
    /// The size of a list with `parent` for each `&`.
    fn of(list: &[Selector<Selectors>], parent: Size) -> Size {
        let mut size = Size::default();
        size.long = size.add(list, parent);
        size
    }

    fn fits(self) -> bool {
        self.all <= MAX_WEIGHT && self.long <= MAX_COMPONENTS
    }

    /// Counts a list and gives what is `long` for it.
    fn add(&mut self, list: &[Selector<Selectors>], parent: Size) -> usize {
        let mut long = 0;
        for s in list {
            let mut inside = 0;
            for c in s.iter_raw_match_order() {
                if self.all > MAX_WEIGHT {
                    return long.max(s.len() + inside);
                }
                self.all += 1;
                let own = match c {
                    Component::ParentSelector => {
                        self.all += parent.all;
                        parent.long
                    }
                    Component::Is(l) | Component::Where(l) | Component::Negation(l) => {
                        self.add(l.slice(), parent)
                    }
                    Component::NthOf(n) => self.add(n.selectors(), parent),
                    Component::Has(l) => {
                        let each = l.iter().map(|r| std::slice::from_ref(&r.selector));
                        each.map(|s| self.add(s, parent)).max().unwrap_or(0)
                    }
                    Component::Host(Some(s)) | Component::Slotted(s) => {
                        self.add(std::slice::from_ref(s), parent)
                    }
                    Component::NonTSPseudoClass(
                        PseudoClass::HostContext(l) | PseudoClass::HostHas(l),
                    ) => self.add(l.slice(), parent),
                    _ => 0,
                };
                inside = inside.max(own);
            }
            long = long.max(s.len() + inside);
        }
        long
    }
}

/// Whether the selector can only match in a state that is not tracked or, for
/// a rule of the document, in a shadow tree; that is, never.
pub(crate) fn never_matches(s: &Selector<Selectors>, shadow: bool) -> bool {
    // `::before::marker` belongs to a box without an element.
    let pseudo = |c: &&Component<Selectors>| matches!(c, Component::PseudoElement(_));
    if s.iter_raw_match_order().filter(pseudo).count() > 1 {
        return true;
    }
    s.iter_raw_match_order().any(|c| match c {
        Component::Host(None) | Component::Part(_) => !shadow,
        Component::Host(Some(s)) | Component::Slotted(s) => !shadow || never_matches(s, true),
        Component::NonTSPseudoClass(p) => *p == PseudoClass::Never,
        Component::Is(l) | Component::Where(l) => {
            l.slice().iter().all(|s| never_matches(s, shadow))
        }
        _ => false,
    })
}

/// Whether `:has()` occurs anywhere in the selector.
pub(crate) fn uses_has(s: &Selector<Selectors>) -> bool {
    uses(s).0
}

/// Whether `:has()` and `:defined` occur anywhere in the selector.
pub(crate) fn uses(s: &Selector<Selectors>) -> (bool, bool) {
    let any = |l: &[Selector<Selectors>]| {
        l.iter()
            .map(uses)
            .fold((false, false), |a, b| (a.0 | b.0, a.1 | b.1))
    };
    let mut all = (false, false);
    for c in s.iter_raw_match_order() {
        let one = match c {
            Component::Has(l) => {
                let inside = |r: &RelativeSelector<Selectors>| uses(&r.selector).1;
                (true, l.iter().any(inside))
            }
            Component::Is(l) | Component::Where(l) | Component::Negation(l) => any(l.slice()),
            Component::NthOf(n) => any(n.selectors()),
            Component::Host(Some(s)) | Component::Slotted(s) => uses(s),
            Component::NonTSPseudoClass(PseudoClass::HostContext(l) | PseudoClass::HostHas(l)) => {
                any(l.slice())
            }
            Component::NonTSPseudoClass(PseudoClass::Defined) => (false, true),
            _ => continue,
        };
        all = (all.0 | one.0, all.1 | one.1);
    }
    all
}

/// Whether the selector depends on what `:scope` stands for.
pub(crate) fn asks_for_scope(s: &Selector<Selectors>) -> bool {
    let any = |l: &[Selector<Selectors>]| l.iter().any(asks_for_scope);
    s.iter_raw_match_order().any(|c| match c {
        Component::Scope | Component::ImplicitScope => true,
        Component::Has(l) => l.iter().any(|r| asks_for_scope(&r.selector)),
        Component::Is(l) | Component::Where(l) | Component::Negation(l) => any(l.slice()),
        Component::NthOf(n) => any(n.selectors()),
        Component::Host(Some(s)) | Component::Slotted(s) => asks_for_scope(s),
        Component::NonTSPseudoClass(PseudoClass::HostContext(l) | PseudoClass::HostHas(l)) => {
            any(l.slice())
        }
        _ => false,
    })
}

// ----- matching -----

/// Answers that are kept at least, before those about other elements go.
const MIN_ANSWERS: usize = 1 << 15;

/// What was found out about an element while a document is matched, by element
/// and question. Many elements and many rules can ask the same.
struct Answers<Q> {
    /// That of the [`Tree`].
    session: u32,
    all: HashMap<(NodeId, Q), bool>,
    /// How many there can be until some have to go.
    room: usize,
}

impl<Q> Default for Answers<Q> {
    fn default() -> Self {
        Answers {
            session: 0,
            all: HashMap::new(),
            room: MIN_ANSWERS,
        }
    }
}

impl<Q: Copy + Eq + Hash> Answers<Q> {
    fn get(&self, session: u32, key: (NodeId, Q)) -> Option<bool> {
        let all = Some(&self.all).filter(|_| self.session == session)?;
        all.get(&key).copied()
    }

    fn add(&mut self, session: u32, key: (NodeId, Q), answer: bool) {
        if self.session != session {
            *self = Answers {
                session,
                ..Answers::default()
            };
        }
        if self.all.len() >= self.room {
            // Those about this one are asked for again right now. If all of
            // them are, there are just as many questions.
            self.all.retain(|k, _| k.0 == key.0);
            self.room = MIN_ANSWERS.max(2 * self.all.len());
        }
        self.all.insert(key, answer);
    }

    /// Gives the memory back if it is of this session.
    fn end(&mut self, session: u32) {
        if self.session == session {
            *self = Answers::default();
        }
    }
}

thread_local! {
    /// Whether something in the shadow tree of a host matches a list, which
    /// is known by its address, with what `:scope` is there.
    static ANSWERS: RefCell<Answers<(usize, Option<OpaqueElement>)>> = RefCell::default();
    /// What the pseudo-classes of form controls say.
    static FORMS: RefCell<Answers<FormState>> = RefCell::default();
}

/// With the end of this, what the thread has found out in a session goes.
/// Other threads end before.
struct Session(u32);

impl Drop for Session {
    fn drop(&mut self) {
        // There is nothing to do if the thread is ending.
        let _ = ANSWERS.try_with(|a| a.borrow_mut().end(self.0));
        let _ = FORMS.try_with(|a| a.borrow_mut().end(self.0));
    }
}

/// A document prepared for matching.
pub(crate) struct Tree<'a> {
    pub doc: &'a Document,
    session: Session,
    root: Option<NodeId>,
    /// Shadow trees are styled as well, and what is styled is the flat tree.
    pub flat: bool,
    states: Option<&'a ElementStates>,
    /// One byte per node: its address identifies the node to `selectors`.
    identities: PageVec<u8>,
    /// The custom elements that are not defined.
    pub undefined: Option<&'a HashSet<NodeId>>,
}

impl<'a> Tree<'a> {
    pub fn new(doc: &'a Document, states: Option<&'a ElementStates>) -> Self {
        static SESSION: AtomicU32 = AtomicU32::new(1);
        let mut session = SESSION.fetch_add(1, Ordering::Relaxed);
        if session == 0 {
            session = SESSION.fetch_add(1, Ordering::Relaxed);
        }
        Tree {
            doc,
            session: Session(session),
            root: doc.document_element(),
            states,
            undefined: None,
            flat: false,
            identities: PageVec::<u8>::zeroed(doc.node_capacity() + 1),
        }
    }

    /// The parent that styles are inherited from.
    #[inline]
    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        parent_element(self.doc, self.flat, id)
    }

    /// The child elements that inherit from an element.
    #[inline]
    pub fn kids(&self, id: NodeId) -> Kids<'a> {
        match self.flat {
            false => Kids::Light(self.doc.first_element_child(id)),
            true => Kids::Flat(self.doc.flat_children(id)),
        }
    }

    /// The states of an element.
    #[inline]
    pub fn states_of(&self, id: NodeId) -> ElementState {
        self.states.map_or(ElementState::NONE, |s| s.get(id))
    }

    /// Whether an element is in the top layer.
    #[inline]
    pub fn is_on_top(&self, id: NodeId) -> bool {
        self.states.is_some_and(|s| s.is_on_top(id))
    }

    /// `FLAT` can only be false if [`Tree::flat`] is.
    pub fn element<const FLAT: bool>(&self, id: NodeId) -> ElementRef<'_, FLAT> {
        debug_assert!(FLAT || !self.flat);
        ElementRef { tree: self, id }
    }

    pub fn quirks(&self) -> bool {
        self.doc.quirks_mode() == QuirksMode::Quirks
    }

    /// Whether any element could carry this name.
    pub fn knows(&self, name: &Name) -> bool {
        name.bind(self) != u32::MAX
    }
}

/// The parent element in the flat tree, or in the document's own tree.
#[inline]
pub(crate) fn parent_element(doc: &Document, flat: bool, id: NodeId) -> Option<NodeId> {
    match flat {
        false => doc.parent_element(id),
        true => doc.flat_parent_element(id),
    }
}

/// Everything below a node in the flat tree, or in the document's own tree.
pub(crate) fn for_each_below(doc: &Document, flat: bool, id: NodeId, f: &mut dyn FnMut(NodeId)) {
    match flat {
        false => doc.descendants(id).for_each(f),
        true => doc.flat_descendants(id).for_each(f),
    }
}

/// Child elements that are still to come; see [`Tree::kids`].
#[derive(Clone)]
pub(crate) enum Kids<'a> {
    Light(Option<NodeId>),
    Flat(FlatChildren<'a>),
    /// Given away by another thread.
    Some(std::vec::IntoIter<NodeId>),
}

impl Kids<'_> {
    #[inline]
    pub fn next(&mut self, doc: &Document) -> Option<NodeId> {
        match self {
            Kids::Light(next) => {
                let n = (*next)?;
                *next = doc.next_element_sibling(n);
                Some(n)
            }
            Kids::Flat(all) => all.find(|n| doc.is_element(*n)),
            Kids::Some(all) => all.next(),
        }
    }
}

/// An element during matching. Not `FLAT` is for documents without shadow
/// trees: matching does not have to ask then.
#[derive(Clone, Copy)]
pub(crate) struct ElementRef<'a, const FLAT: bool> {
    pub tree: &'a Tree<'a>,
    pub id: NodeId,
}

impl<const FLAT: bool> fmt::Debug for ElementRef<'_, FLAT> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} {:?}", self.tree.doc.tag_name(self.id), self.id)
    }
}

impl<'a, const FLAT: bool> ElementRef<'a, FLAT> {
    #[inline]
    fn is_flat(&self) -> bool {
        FLAT && self.tree.flat
    }

    fn at(&self, id: Option<NodeId>) -> Option<Self> {
        id.map(|id| ElementRef {
            tree: self.tree,
            id,
        })
    }

    /// The nearest `name` attribute on this element or an ancestor.
    fn inherited_attr(&self, name: Atom) -> Option<&'a str> {
        let doc = self.tree.doc;
        let from = |n: NodeId| {
            doc.attr(n, name)
                .or_else(|| doc.ancestors(n).find_map(|n| doc.attr(n, name)))
        };
        if !self.is_flat() {
            return from(self.id);
        }
        let mut at = Some(self.id);
        while let Some(n) = at {
            if let Some(v) = from(n) {
                return Some(v);
            }
            at = doc.shadow_host(doc.root_node(n));
        }
        None
    }

    /// Whether one of the selectors matches something in the shadow tree of
    /// this host.
    fn has_inside(
        &self,
        list: &SelectorList<Selectors>,
        cx: &mut MatchingContext<Selectors>,
    ) -> bool {
        let doc = self.tree.doc;
        let Some(root) = doc.shadow_root(self.id) else {
            return false;
        };
        let key = (self.id, (list.slice().as_ptr() as usize, cx.scope_element));
        let session = self.tree.session.0;
        if let Some(known) = ANSWERS.with_borrow(|a| a.get(session, key)) {
            return known;
        }
        let mut below = doc.descendants(root).filter(|n| doc.is_element(*n));
        let found = below.any(|n| {
            let e = self.tree.element::<FLAT>(n);
            let mut all = list.slice().iter();
            all.any(|s| matches_selector(s, 0, None, e, cx))
        });
        ANSWERS.with_borrow_mut(|a| a.add(session, key, found));
        found
    }

    fn has_form_state(&self, s: FormState) -> bool {
        let doc = self.tree.doc;
        let Some(states) = self.tree.states else {
            return false;
        };
        if !s.is_costly(doc, self.id) {
            return s.holds(doc, states, self.id);
        }
        let (session, key) = (self.tree.session.0, (self.id, s));
        if let Some(known) = FORMS.with_borrow(|a| a.get(session, key)) {
            return known;
        }
        let holds = s.holds(doc, states, self.id);
        FORMS.with_borrow_mut(|a| a.add(session, key, holds));
        holds
    }

    /// Whether one of the selectors matches the element or anything around
    /// it, out of all shadow trees.
    fn is_around(
        &self,
        list: &SelectorList<Selectors>,
        cx: &mut MatchingContext<Selectors>,
    ) -> bool {
        let doc = self.tree.doc;
        let mut at = Some(self.id);
        while let Some(n) = at {
            if doc.is_element(n) {
                let e = self.tree.element::<FLAT>(n);
                let matches = |s| matches_selector(s, 0, None, e, cx);
                if list.slice().iter().any(matches) {
                    return true;
                }
            }
            at = doc.parent(n).or_else(|| doc.shadow_host(n));
        }
        false
    }
}

impl<const FLAT: bool> Element for ElementRef<'_, FLAT> {
    type Impl = Selectors;

    fn opaque(&self) -> OpaqueElement {
        // Ids are always below the node capacity; slot 0 is unused.
        OpaqueElement::new(
            self.tree
                .identities
                .get(self.id.index())
                .unwrap_or(&self.tree.identities[0]),
        )
    }
    fn parent_element(&self) -> Option<Self> {
        self.at(self.tree.doc.parent_element(self.id))
    }
    fn parent_node_is_shadow_root(&self) -> bool {
        let doc = self.tree.doc;
        self.is_flat() && doc.parent(self.id).is_some_and(|p| doc.is_shadow_root(p))
    }
    fn containing_shadow_host(&self) -> Option<Self> {
        if !self.is_flat() {
            return None;
        }
        let doc = self.tree.doc;
        self.at(doc.shadow_host(doc.root_node(self.id)))
    }
    fn is_pseudo_element(&self) -> bool {
        false
    }
    fn prev_sibling_element(&self) -> Option<Self> {
        self.at(self.tree.doc.prev_element_sibling(self.id))
    }
    fn next_sibling_element(&self) -> Option<Self> {
        self.at(self.tree.doc.next_element_sibling(self.id))
    }
    fn first_element_child(&self) -> Option<Self> {
        self.at(self.tree.doc.first_element_child(self.id))
    }
    fn is_html_element_in_html_document(&self) -> bool {
        self.tree.doc.is_html_element(self.id)
    }
    fn has_local_name(&self, name: &Name) -> bool {
        self.tree
            .doc
            .tag(self.id)
            .is_some_and(|t| name.is(self.tree, t))
    }
    fn has_namespace(&self, ns: &Name) -> bool {
        self.tree.doc.namespace_uri(self.id).unwrap_or("") == ns.as_str()
    }
    fn is_same_type(&self, other: &Self) -> bool {
        let doc = self.tree.doc;
        doc.tag(self.id) == doc.tag(other.id)
            && doc.namespace_uri(self.id) == doc.namespace_uri(other.id)
    }

    fn attr_matches(
        &self,
        ns: &NamespaceConstraint<&Name>,
        local_name: &Name,
        operation: &AttrSelectorOperation<&AttrValue>,
    ) -> bool {
        let doc = self.tree.doc;
        let is_name = |a: Atom| local_name.is(self.tree, a);
        // The URL of a namespace that [`Namespace`] does not have. The names
        // of such attributes are kept with the prefix.
        let rare = |a: &AttrRef| match a.namespace {
            Namespace::Other => doc.attr_namespace_uri(self.id, a.namespace, a.name),
            _ => None,
        };
        let is_local = |a: Atom| {
            let name = doc.atom_str(a);
            name.split_once(':').map_or(name, |n| n.1) == local_name.as_str()
        };
        let known = match ns {
            NamespaceConstraint::Any => None,
            NamespaceConstraint::Specific(url) if url.as_str().is_empty() => {
                // Next to all of them. The value is asked for before what is
                // seldom.
                return doc.attrs(self.id).any(|a| {
                    is_name(a.name)
                        && a.namespace == Namespace::None
                        && operation.eval_str(a.value)
                        && rare(&a).is_none()
                });
            }
            NamespaceConstraint::Specific(url) => match Namespace::from_url(url.as_str()) {
                Some(n) => Some(n),
                None => {
                    return doc.attrs(self.id).any(|a| {
                        rare(&a) == Some(url.as_str())
                            && is_local(a.name)
                            && operation.eval_str(a.value)
                    });
                }
            },
        };
        doc.attrs(self.id).any(|a| {
            let fits = match known {
                Some(n) => is_name(a.name) && a.namespace == n && rare(&a).is_none(),
                None => is_name(a.name) || rare(&a).is_some() && is_local(a.name),
            };
            fits && operation.eval_str(a.value)
        })
    }

    fn match_non_ts_pseudo_class(
        &self,
        pc: &PseudoClass,
        cx: &mut MatchingContext<Selectors>,
    ) -> bool {
        match pc {
            PseudoClass::Link => self.is_link(),
            PseudoClass::Defined => !self
                .tree
                .undefined
                .is_some_and(|all| all.contains(&self.id)),
            PseudoClass::Open => is_open(self.tree.doc, self.id),
            PseudoClass::HostContext(list) => self.is_around(list, cx),
            PseudoClass::HostHas(list) => self.has_inside(list, cx),
            PseudoClass::Form(s) => self.has_form_state(*s),
            PseudoClass::Never => false,
            PseudoClass::Is(s) => self
                .tree
                .states
                .is_some_and(|t| t.get(self.id).contains(*s)),
            PseudoClass::Checked => self
                .tree
                .states
                .is_some_and(|t| t.is_checked(self.tree.doc, self.id)),
            PseudoClass::Disabled(on) => {
                self.tree.states.is_some() && is_disabled(self.tree.doc, self.id) == Some(*on)
            }
            PseudoClass::Dir(rtl) => is_rtl(self.tree.doc, self.id) == *rtl,
            PseudoClass::Heading(levels) => heading_level(self.tree.doc, self.id)
                .is_some_and(|l| levels.is_empty() || levels.contains(&l)),
            PseudoClass::HasSlotted => {
                let doc = self.tree.doc;
                doc.is_slot(self.id)
                    && !doc.assigned_nodes(self.id).is_empty()
                    && !doc.flattened_assigned_nodes(self.id).is_empty()
            }
            PseudoClass::Lang(ranges) => {
                let lang = self.inherited_attr(atoms::LANG).unwrap_or("");
                ranges.iter().any(|r| in_range(lang, r))
            }
        }
    }

    fn match_pseudo_element(&self, _: &PseudoElement, _: &mut MatchingContext<Selectors>) -> bool {
        false
    }
    fn apply_selector_flags(&self, _: ElementSelectorFlags) {}

    fn is_link(&self) -> bool {
        let doc = self.tree.doc;
        match doc.tag(self.id) {
            Some(atoms::A) if !doc.is_html_element(self.id) => {
                doc.attrs(self.id).any(|a| a.name == atoms::HREF)
            }
            Some(atoms::A | atoms::AREA) => doc.attr(self.id, atoms::HREF).is_some(),
            _ => false,
        }
    }
    /// Only of those that are slots; others can be in one.
    fn is_html_slot_element(&self) -> bool {
        self.is_flat()
            && self.tree.doc.is_slot(self.id)
            && self.tree.doc.containing_shadow_root(self.id).is_some()
    }
    fn assigned_slot(&self) -> Option<Self> {
        self.at(self.tree.doc.assigned_slot(self.id))
    }

    fn has_id(&self, id: &Name, case: CaseSensitivity) -> bool {
        let Some(own) = self.tree.doc.id(self.id) else {
            return false;
        };
        match case {
            CaseSensitivity::CaseSensitive => id.is(self.tree, own),
            CaseSensitivity::AsciiCaseInsensitive => self
                .tree
                .doc
                .atom_str(own)
                .eq_ignore_ascii_case(id.as_str()),
        }
    }
    fn has_class(&self, name: &Name, case: CaseSensitivity) -> bool {
        match case {
            CaseSensitivity::CaseSensitive => {
                let own = self.tree.doc.classes(self.id);
                own.iter().any(|&c| name.is(self.tree, c))
            }
            CaseSensitivity::AsciiCaseInsensitive => {
                self.tree.doc.has_class_ignore_case(self.id, name.as_str())
            }
        }
    }

    fn has_custom_state(&self, _: &Name) -> bool {
        false
    }
    /// The names inside that are exported as one of these. Several parts may
    /// get the same name, so names here are lists separated by spaces.
    fn imported_part(&self, names: &Name) -> Option<Name> {
        let mut out = String::new();
        for (inner, outer) in self.tree.doc.exported_parts(self.id) {
            if names.as_str().split(' ').any(|n| n == outer) {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(inner);
            }
        }
        (!out.is_empty()).then(|| Name::unpooled(&out))
    }
    fn is_part(&self, names: &Name) -> bool {
        let mut own = self.tree.doc.part_names(self.id);
        own.any(|p| names.as_str().split(' ').any(|n| n == p))
    }
    fn is_empty(&self) -> bool {
        self.tree.doc.is_empty(self.id)
    }
    fn is_root(&self) -> bool {
        self.tree.root == Some(self.id)
    }

    fn add_element_unique_hashes(&self, filter: &mut BloomFilter) -> bool {
        element_hashes(self.tree.doc, self.id, &mut |h| filter.insert_hash(h));
        true
    }
}

/// Whether a language is in a range, by the extended filtering of RFC 4647.
fn in_range(lang: &str, range: &str) -> bool {
    if lang.is_empty() || range.is_empty() {
        return lang.is_empty() && range.is_empty();
    }
    let (mut tags, mut wanted) = (lang.split('-'), range.split('-'));
    let first = |r: &str, t: &str| r == "*" || r.eq_ignore_ascii_case(t);
    if !first(wanted.next().unwrap_or(""), tags.next().unwrap_or("")) {
        return false;
    }
    wanted.filter(|w| *w != "*").all(|w| loop {
        match tags.next() {
            Some(t) if t.eq_ignore_ascii_case(w) => return true,
            Some(t) if t.len() != 1 => {}
            _ => return false,
        }
    })
}

/// The parent, or the host of the tree. Slots do not count.
fn parent_or_host(doc: &Document, id: NodeId) -> Option<NodeId> {
    let up = doc.parent(id)?;
    match doc.is_shadow_root(up) {
        true => doc.shadow_host(up),
        false => Some(up),
    }
}

/// The level of an HTML heading, with the offsets of what it is in.
fn heading_level(doc: &Document, id: NodeId) -> Option<i32> {
    let own = match doc.tag(id)? {
        atoms::H1 => 1,
        atoms::H2 => 2,
        atoms::H3 => 3,
        atoms::H4 => 4,
        atoms::H5 => 5,
        atoms::H6 => 6,
        _ => return None,
    };
    if !doc.is_html_element(id) {
        return None;
    }
    let (mut offset, mut at) = (0, Some(id));
    while let Some(n) = at.filter(|n| doc.is_element(*n) && offset < 8) {
        let own = doc.attr_by_name(n, "headingoffset");
        let own = own.and_then(|v| v.trim_ascii().parse::<i32>().ok());
        offset += own.unwrap_or(0).clamp(0, 8);
        if doc.attr_by_name(n, "headingreset").is_some() {
            break;
        }
        at = parent_or_host(doc, n);
    }
    Some((own + offset).min(9))
}

/// What `dir` says, if it is one of the known values: true for `auto`.
fn dir_auto(doc: &Document, id: NodeId) -> Option<Result<bool, ()>> {
    let v = doc.attr(id, atoms::DIR)?;
    match () {
        _ if v.eq_ignore_ascii_case("rtl") => Some(Ok(true)),
        _ if v.eq_ignore_ascii_case("ltr") => Some(Ok(false)),
        _ if v.eq_ignore_ascii_case("auto") => Some(Err(())),
        _ => None,
    }
}

/// Whether the direction of an element follows its text.
pub(crate) fn has_auto_direction(doc: &Document, id: NodeId) -> bool {
    match dir_auto(doc, id) {
        Some(v) => v.is_err(),
        None => doc.tag(id) == Some(atoms::BDI) && doc.is_html_element(id),
    }
}

/// The directionality of an element (HTML section 3.2.6.4).
fn is_rtl(doc: &Document, id: NodeId) -> bool {
    let mut at = Some(id);
    while let Some(n) = at.filter(|n| doc.is_element(*n)) {
        match dir_auto(doc, n) {
            Some(Ok(rtl)) => return rtl,
            _ if has_auto_direction(doc, n) => return text_is_rtl(doc, n),
            _ => {}
        }
        let kind = || doc.attr(n, atoms::TYPE);
        if doc.tag(n) == Some(atoms::INPUT) && kind().is_some_and(|t| t.eq_ignore_ascii_case("tel"))
        {
            return false;
        }
        at = parent_or_host(doc, n);
    }
    false
}

/// The direction of the first letter that has one.
fn text_is_rtl(doc: &Document, id: NodeId) -> bool {
    let first = |text: &str| text.chars().find_map(letter_is_rtl);
    if doc.tag(id) == Some(atoms::INPUT) {
        const WITHOUT_TEXT: &str = "date month week time datetime-local number range color \
             checkbox radio file image";
        let mut kinds = WITHOUT_TEXT.split_ascii_whitespace();
        let own = doc.attr(id, atoms::TYPE).unwrap_or("");
        if kinds.any(|k| k.eq_ignore_ascii_case(own)) {
            return false;
        }
        return doc.current_value(id).and_then(first) == Some(true);
    }
    // What is typed into a <textarea>. Until then its text counts.
    if let Some(typed) = doc.typed_value(id) {
        return first(typed) == Some(true);
    }
    let mut at = doc.first_child(id);
    while let Some(n) = at {
        let skip = match doc.is_element(n) {
            true => {
                matches!(
                    doc.tag(n),
                    Some(atoms::BDI | atoms::SCRIPT | atoms::STYLE | atoms::TEXTAREA)
                ) || dir_auto(doc, n).is_some()
            }
            false => {
                if let Some(rtl) = doc.text(n).and_then(first) {
                    return rtl;
                }
                true
            }
        };
        at = match doc.first_child(n).filter(|_| !skip) {
            Some(c) => Some(c),
            None => {
                let up = std::iter::successors(Some(n), |n| doc.parent(*n));
                up.take_while(|n| *n != id)
                    .find_map(|n| doc.next_sibling(n))
            }
        };
    }
    false
}

/// Whether a letter is of a script from right to left; nothing for characters
/// that have no direction.
fn letter_is_rtl(c: char) -> Option<bool> {
    match u32::from(c) {
        0x5BE..=0x8FF
        | 0xFB1D..=0xFDFF
        | 0xFE70..=0xFEFC
        | 0x10800..=0x10FFF
        | 0x1E800..=0x1EFFF => c.is_alphabetic().then_some(true),
        0x200E => Some(false),
        0x200F => Some(true),
        _ => c.is_alphabetic().then_some(false),
    }
}

/// Namespace selectors contribute their URL to both bloom filters.
pub(crate) fn namespace_hash(uri: &str) -> u32 {
    hash_str(uri) & selectors::bloom::BLOOM_HASH_MASK
}

/// The hashes the `selectors` crate may look for on an element.
fn element_hashes(doc: &Document, id: NodeId, f: &mut dyn FnMut(u32)) {
    f(namespace_hash(doc.namespace_uri(id).unwrap_or("")));
    let mut add = |a: Atom| f(hash_str(doc.atom_str(a)) & selectors::bloom::BLOOM_HASH_MASK);
    if let Some(t) = doc.tag(id) {
        add(t)
    }
    if let Some(i) = doc.id(id) {
        add(i)
    }
    doc.classes(id).iter().for_each(|c| add(*c));
}

#[cfg(test)]
mod tests {
    use lean_dom::parse_html;

    use super::*;

    #[test]
    fn answers_are_bounded_and_given_back() {
        let doc = parse_html(b"<p><p><p>", None);
        let all: Vec<NodeId> = doc.descendants(doc.root()).collect();
        let (a, b) = (all[0], all[1]);
        let mut answers = Answers::default();
        for q in 0..MIN_ANSWERS {
            answers.add(1, (a, q), q % 2 == 0);
        }
        assert_eq!(answers.get(1, (a, 1)), Some(false));
        assert_eq!(answers.get(2, (a, 1)), None);
        // Another one has no room next to it.
        answers.add(1, (b, 0), true);
        assert_eq!((answers.all.len(), answers.get(1, (a, 1))), (1, None));
        // But one can ask as much as it wants.
        for q in 0..3 * MIN_ANSWERS {
            answers.add(1, (b, q), true);
        }
        assert_eq!(answers.all.len(), 3 * MIN_ANSWERS);
        answers.end(2);
        assert_eq!(answers.get(1, (b, 1)), Some(true));
        answers.add(2, (b, 1), false);
        assert_eq!(answers.all.len(), 1);
        answers.end(2);
        assert_eq!(answers.all.capacity(), 0);
    }

    #[test]
    fn nothing_is_kept_after_matching() {
        let doc = parse_html(b"<p>", None);
        let node = doc.document_element().unwrap();
        let count = || ANSWERS.with_borrow(|a| a.all.capacity());
        let tree = Tree::new(&doc, None);
        ANSWERS.with_borrow_mut(|a| a.add(tree.session.0, (node, (1, None)), true));
        assert!(count() > 0);
        drop(Tree::new(&doc, None));
        assert!(count() > 0, "that was another one");
        drop(tree);
        assert_eq!(count(), 0);
    }
}
