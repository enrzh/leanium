//! Glue between the `selectors` crate and `lean_dom`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

use cssparser::{Parser, ToCss};
use lean_dom::{atoms, Atom, Document, Namespace, NodeId, QuirksMode};
use precomputed_hash::PrecomputedHash;
use selectors::attr::{AttrSelectorOperation, CaseSensitivity, NamespaceConstraint};
use selectors::bloom::BloomFilter;
use selectors::matching::{ElementSelectorFlags, MatchingContext};
use selectors::parser::{Component, ParseRelative, Selector, SelectorList, SelectorParseErrorKind};
use selectors::{Element, OpaqueElement, SelectorImpl};

use crate::parse::Res;
use crate::state::{is_disabled, ElementState, ElementStates};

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
    static POOL: RefCell<HashMap<Box<str>, Name>> = RefCell::default();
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
            let n = Name(Arc::new(NameData {
                text: s.into(),
                hash: hash_str(s),
                bound: AtomicU64::new(0),
            }));
            pool.insert(s.into(), n.clone());
            n
        })
    }
}

impl Name {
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
        if (bound >> 32) as u32 == tree.session {
            return bound as u32;
        }
        let atom = tree.doc.atom(&self.0.text).map_or(u32::MAX, Atom::index);
        let bound = (tree.session as u64) << 32 | atom as u64;
        self.0.bound.store(bound, Ordering::Relaxed);
        atom
    }
}

impl Default for Name {
    fn default() -> Self {
        Name::from("")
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
    /// No element or text before it in its parent; for the built-in sheet.
    First,
    /// The same after it.
    Last,
    /// Neither elements nor text in it.
    Blank,
    /// `:defined`: always true, there are no custom elements.
    Defined,
    Lang(Arc<[Box<str>]>),
    /// `:dir()`; true for rtl.
    Dir(bool),
    /// A user action state; looked up in the table of the style context.
    Is(ElementState),
    /// `:checked`.
    Checked,
    /// `:disabled`, or `:enabled` if false.
    Disabled(bool),
    /// A state that is not tracked, or `:visited`: never matches.
    Never,
}

impl ToCss for PseudoClass {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        write!(dest, ":{self:?}")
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PseudoElement {
    Before,
    After,
    Marker,
    /// Parsed, not computed.
    Other,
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

#[derive(Clone, Debug)]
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
#[derive(Debug, Default)]
pub(crate) struct Namespaces {
    pub default: Option<Name>,
    pub prefixes: Vec<(Name, Name)>,
}

struct SelectorParser<'a> {
    namespaces: &'a Namespaces,
    /// Inside a style rule, where `&` is allowed.
    nested: bool,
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
    // There are no shadow trees, so these are valid and match nothing.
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
            "indeterminate",
            "default",
            "required",
            "optional",
            "valid",
            "invalid",
            "user-valid",
            "user-invalid",
            "in-range",
            "out-of-range",
            "read-only",
            "read-write",
            "placeholder-shown",
            "autofill",
            "-webkit-autofill",
            "open",
            "popover-open",
            "modal",
            "fullscreen",
            "-webkit-full-screen",
            "playing",
            "paused",
            "picture-in-picture",
            "local-link",
            "blank",
            "has-slotted",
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
            _ if is("target") => PseudoClass::Is(ElementState::TARGET),
            _ if is("checked") => PseudoClass::Checked,
            _ if is("disabled") => PseudoClass::Disabled(true),
            _ if is("enabled") => PseudoClass::Disabled(false),
            _ if is("defined") => PseudoClass::Defined,
            _ if is("-lean-first") => PseudoClass::First,
            _ if is("-lean-last") => PseudoClass::Last,
            _ if is("-lean-blank") => PseudoClass::Blank,
            _ if UNTRACKED.iter().any(|s| is(s)) => PseudoClass::Never,
            _ => return unsupported(name),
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
            return Ok(PseudoClass::Dir(dir.eq_ignore_ascii_case("rtl")));
        }
        const UNTRACKED: &[&str] = &["host-context", "state", "active-view-transition-type"];
        if UNTRACKED.iter().any(|s| name.eq_ignore_ascii_case(s)) {
            input.next()?;
            while input.next().is_ok() {}
            return Ok(PseudoClass::Never);
        }
        unsupported(name)
    }

    fn parse_pseudo_element(&self, name: &str) -> SelRes<PseudoElement> {
        const KNOWN: &[&str] = &[
            "first-line",
            "first-letter",
            "placeholder",
            "selection",
            "backdrop",
            "file-selector-button",
            "details-content",
            "cue",
            "grammar-error",
            "spelling-error",
            "target-text",
            "view-transition",
            "checkmark",
            "picker-icon",
            "column",
            "scroll-marker",
            "scroll-marker-group",
            "search-text",
        ];
        let is = |s: &str| name.eq_ignore_ascii_case(s);
        Ok(match () {
            _ if is("before") => PseudoElement::Before,
            _ if is("after") => PseudoElement::After,
            _ if is("marker") => PseudoElement::Marker,
            _ if KNOWN.iter().any(|s| is(s)) => PseudoElement::Other,
            // Unknown `-webkit-` pseudo-elements are valid and match nothing.
            _ if name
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
        const KNOWN: &[&str] = &[
            "highlight",
            "cue",
            "cue-region",
            "picker",
            "scroll-button",
            "view-transition-group",
            "view-transition-image-pair",
            "view-transition-old",
            "view-transition-new",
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

/// The crate matches one combinator per stack frame, so length is bounded.
const MAX_COMPONENTS: usize = 512;

/// Bound on the simple selectors a nested rule stands for when every `&` is
/// written out; each level can multiply it.
const MAX_WEIGHT: usize = 4096;

/// The selectors of an enclosing style rule.
#[derive(Clone)]
pub(crate) struct Parent {
    /// What `&` stands for; empty if it can match nothing.
    list: SelectorList<Selectors>,
    weight: usize,
}

/// Parses a selector list without namespaces or nesting.
pub(crate) fn parse_selectors(input: &mut Parser) -> Res<SelectorList<Selectors>> {
    parse_rule_selectors(input, &Namespaces::default(), None).map_err(|_| cssparser::ParseError::custom(()))
}

/// An invalid selector list, with the name of the pseudo-class or
/// pseudo-element that is not known if that is the reason.
pub(crate) struct Rejected(pub Option<Box<str>>);

/// Parses the selectors of a style rule. In a nested rule `&` is replaced by
/// the parent's selectors.
pub(crate) fn parse_rule_selectors(
    input: &mut Parser,
    namespaces: &Namespaces,
    parent: Option<&Parent>,
) -> Result<SelectorList<Selectors>, Rejected> {
    let parser = SelectorParser {
        namespaces,
        nested: parent.is_some(),
    };
    let relative = match parent {
        Some(_) => ParseRelative::ForNesting,
        None => ParseRelative::No,
    };
    let list = SelectorList::parse(&parser, input, relative).map_err(|e| match e.kind {
        cssparser::ParseErrorKind::Custom(SelectorError(name)) => Rejected(name),
        _ => Rejected(None),
    })?;
    if list.slice().iter().any(|s| s.len() > MAX_COMPONENTS) {
        return Err(Rejected(None));
    }
    let Some(parent) = parent else {
        return Ok(list);
    };
    if weight(&list, parent.weight) > MAX_WEIGHT || parent.list.slice().is_empty() {
        return Err(Rejected(None));
    }
    Ok(list.replace_parent_selector(&parent.list))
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
            weight: weight(&list, 0),
            list,
        }
    }
}

/// The number of simple selectors in a list, `parent` for each `&`. Stops
/// counting some way past the limit.
fn weight(list: &SelectorList<Selectors>, parent: usize) -> usize {
    fn add(list: &[Selector<Selectors>], parent: usize, sum: &mut usize) {
        for s in list {
            for c in s.iter_raw_match_order() {
                if *sum > MAX_WEIGHT {
                    return;
                }
                *sum += 1;
                match c {
                    Component::ParentSelector => *sum += parent,
                    Component::Is(l) | Component::Where(l) | Component::Negation(l) => {
                        add(l.slice(), parent, sum)
                    }
                    Component::NthOf(n) => add(n.selectors(), parent, sum),
                    Component::Has(l) => {
                        for r in l.iter() {
                            add(std::slice::from_ref(&r.selector), parent, sum);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    let mut sum = 0;
    add(list.slice(), parent, &mut sum);
    sum
}

/// Whether the selector can only match in a shadow tree or a state that is
/// not tracked, that is, never.
pub(crate) fn never_matches(s: &Selector<Selectors>) -> bool {
    // `::before::marker` belongs to a box without an element.
    let pseudo = |c: &&Component<Selectors>| matches!(c, Component::PseudoElement(_));
    if s.iter_raw_match_order().filter(pseudo).count() > 1 {
        return true;
    }
    s.iter_raw_match_order().any(|c| match c {
        Component::Host(_) | Component::Slotted(_) | Component::Part(_) => true,
        Component::NonTSPseudoClass(p) => *p == PseudoClass::Never,
        Component::Is(l) | Component::Where(l) => l.slice().iter().all(never_matches),
        _ => false,
    })
}

/// Whether `:has()` occurs anywhere in the selector.
pub(crate) fn uses_has(s: &Selector<Selectors>) -> bool {
    s.iter_raw_match_order().any(|c| match c {
        Component::Has(_) => true,
        Component::Is(l) | Component::Where(l) | Component::Negation(l) => {
            l.slice().iter().any(uses_has)
        }
        Component::NthOf(n) => n.selectors().iter().any(uses_has),
        _ => false,
    })
}

// ----- matching -----

/// A document prepared for matching.
pub(crate) struct Tree<'a> {
    pub doc: &'a Document,
    session: u32,
    root: Option<NodeId>,
    states: Option<&'a ElementStates>,
    /// One byte per node: its address identifies the node to `selectors`.
    identities: Vec<u8>,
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
            session,
            root: doc.document_element(),
            states,
            identities: vec![0; doc.node_capacity() + 1],
        }
    }

    pub fn element(&self, id: NodeId) -> ElementRef<'_> {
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

/// An element during matching.
#[derive(Clone, Copy)]
pub(crate) struct ElementRef<'a> {
    tree: &'a Tree<'a>,
    pub id: NodeId,
}

impl fmt::Debug for ElementRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} {:?}", self.tree.doc.tag_name(self.id), self.id)
    }
}

impl<'a> ElementRef<'a> {
    fn at(&self, id: Option<NodeId>) -> Option<ElementRef<'a>> {
        id.map(|id| ElementRef {
            tree: self.tree,
            id,
        })
    }

    /// The nearest `name` attribute on this element or an ancestor.
    fn inherited_attr(&self, name: Atom) -> Option<&'a str> {
        let doc = self.tree.doc;
        doc.attr(self.id, name)
            .or_else(|| doc.ancestors(self.id).find_map(|n| doc.attr(n, name)))
    }
}

impl Element for ElementRef<'_> {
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
        false
    }
    fn containing_shadow_host(&self) -> Option<Self> {
        None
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
        self.tree
            .doc
            .namespace(self.id)
            .is_some_and(|n| n.url() == ns.as_str())
    }
    fn is_same_type(&self, other: &Self) -> bool {
        let doc = self.tree.doc;
        doc.tag(self.id) == doc.tag(other.id) && doc.namespace(self.id) == doc.namespace(other.id)
    }

    fn attr_matches(
        &self,
        ns: &NamespaceConstraint<&Name>,
        local_name: &Name,
        operation: &AttrSelectorOperation<&AttrValue>,
    ) -> bool {
        let doc = self.tree.doc;
        let is_name = |a: Atom| local_name.is(self.tree, a);
        match ns {
            NamespaceConstraint::Any => doc
                .attrs(self.id)
                .any(|a| is_name(a.name) && operation.eval_str(a.value)),
            NamespaceConstraint::Specific(url) => {
                Namespace::from_url(url.as_str()).is_some_and(|n| {
                    doc.attrs(self.id)
                        .any(|a| is_name(a.name) && a.namespace == n && operation.eval_str(a.value))
                })
            }
        }
    }

    fn match_non_ts_pseudo_class(
        &self,
        pc: &PseudoClass,
        _: &mut MatchingContext<Selectors>,
    ) -> bool {
        match pc {
            PseudoClass::Link => self.is_link(),
            PseudoClass::Defined => true,
            PseudoClass::First => {
                let doc = self.tree.doc;
                let mut before = std::iter::successors(doc.prev_sibling(self.id), |n| doc.prev_sibling(*n));
                !before.any(|n| is_substantial(doc, n))
            }
            PseudoClass::Last => {
                let doc = self.tree.doc;
                let mut after = std::iter::successors(doc.next_sibling(self.id), |n| doc.next_sibling(*n));
                !after.any(|n| is_substantial(doc, n))
            }
            PseudoClass::Blank => {
                let doc = self.tree.doc;
                !doc.children(self.id).any(|n| is_substantial(doc, n))
            }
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
            PseudoClass::Dir(rtl) => {
                self.inherited_attr(atoms::DIR)
                    .is_some_and(|d| d.eq_ignore_ascii_case("rtl"))
                    == *rtl
            }
            PseudoClass::Lang(ranges) => {
                let lang = self.inherited_attr(atoms::LANG).unwrap_or("");
                ranges.iter().any(|r| {
                    let r = r.trim_start_matches("*-");
                    let prefix = lang
                        .get(..r.len())
                        .is_some_and(|p| p.eq_ignore_ascii_case(r));
                    !r.is_empty()
                        && prefix
                        && matches!(lang.as_bytes().get(r.len()), None | Some(b'-'))
                })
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
    fn is_html_slot_element(&self) -> bool {
        false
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
    fn imported_part(&self, _: &Name) -> Option<Name> {
        None
    }
    fn is_part(&self, _: &Name) -> bool {
        false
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

/// The hashes the `selectors` crate may look for on an element.
fn element_hashes(doc: &Document, id: NodeId, f: &mut dyn FnMut(u32)) {
    let mut add = |a: Atom| f(hash_str(doc.atom_str(a)) & selectors::bloom::BLOOM_HASH_MASK);
    if let Some(t) = doc.tag(id) {
        add(t)
    }
    if let Some(i) = doc.id(id) {
        add(i)
    }
    doc.classes(id).iter().for_each(|c| add(*c));
}

/// An element, or text that is not only white space.
fn is_substantial(doc: &Document, id: NodeId) -> bool {
    doc.is_element(id)
        || doc.kind(id) == Some(lean_dom::NodeKind::Text)
            && doc
                .text(id)
                .is_some_and(|t| !t.bytes().all(|b| b.is_ascii_whitespace()))
}
