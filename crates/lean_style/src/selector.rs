//! Glue between the `selectors` crate and `lean_dom`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};

use cssparser::{Parser, ToCss};
use lean_dom::{atoms, Atom, Document, Namespace, NodeId, QuirksMode};
use precomputed_hash::PrecomputedHash;
use selectors::attr::{AttrSelectorOperation, CaseSensitivity, NamespaceConstraint};
use selectors::bloom::BloomFilter;
use selectors::matching::{ElementSelectorFlags, MatchingContext};
use selectors::parser::{Component, ParseRelative, Selector, SelectorList, SelectorParseErrorKind};
use selectors::{Element, OpaqueElement, SelectorImpl};

use crate::parse::Res;

// ----- names -----

/// An identifier in a selector. Independent of any document; the matching
/// atom of the document being styled is looked up once and remembered.
#[derive(Clone)]
pub(crate) struct Name(Rc<NameData>);

struct NameData {
    text: Box<str>,
    hash: u32,
    /// Binding session and the atom found in it.
    bound: Cell<(u32, Option<Atom>)>,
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
            let n = Name(Rc::new(NameData {
                text: s.into(),
                hash: hash_str(s),
                bound: Cell::new((0, None)),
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

    fn atom(&self, tree: &Tree) -> Option<Atom> {
        let (session, atom) = self.0.bound.get();
        if session == tree.session {
            return atom;
        }
        let atom = tree.doc.atom(&self.0.text);
        self.0.bound.set((tree.session, atom));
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
        Rc::ptr_eq(&self.0, &other.0)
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
    /// `:defined`: always true, there are no custom elements.
    Defined,
    Lang(Rc<[Box<str>]>),
    /// `:dir()`; true for rtl.
    Dir(bool),
    Hover,
    Active,
    /// A user or form state (`:focus`, `:checked`, ...) that is not tracked
    /// yet and therefore never matches.
    State,
}

impl ToCss for PseudoClass {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        write!(dest, ":{self:?}")
    }
}

impl selectors::parser::NonTSPseudoClass for PseudoClass {
    fn is_active_or_hover(&self) -> bool {
        matches!(self, PseudoClass::Hover | PseudoClass::Active)
    }
    fn is_user_action_state(&self) -> bool {
        matches!(
            self,
            PseudoClass::Hover | PseudoClass::Active | PseudoClass::State
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PseudoElement {
    Before,
    After,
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
        *self != PseudoElement::Other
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

struct SelectorParser;

pub(crate) struct SelectorError;
impl From<SelectorParseErrorKind> for SelectorError {
    fn from(_: SelectorParseErrorKind) -> Self {
        SelectorError
    }
}
type SelRes<T> = Result<T, cssparser::ParseError<SelectorError>>;

fn unsupported<T>() -> SelRes<T> {
    Err(cssparser::ParseError::custom(SelectorError))
}

impl<'i> selectors::Parser<'i> for SelectorParser {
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
    fn is_is_alias(&self, name: &str) -> bool {
        name.eq_ignore_ascii_case("-webkit-any") || name.eq_ignore_ascii_case("matches")
    }

    fn parse_non_ts_pseudo_class(&self, name: &str) -> SelRes<PseudoClass> {
        const STATES: &[&str] = &[
            "focus",
            "focus-visible",
            "focus-within",
            "checked",
            "disabled",
            "enabled",
            "visited",
            "target",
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
        ];
        let is = |s: &str| name.eq_ignore_ascii_case(s);
        Ok(match () {
            _ if is("link") || is("any-link") || is("-webkit-any-link") => PseudoClass::Link,
            _ if is("hover") => PseudoClass::Hover,
            _ if is("active") => PseudoClass::Active,
            _ if is("defined") => PseudoClass::Defined,
            _ if STATES.iter().any(|s| is(s)) => PseudoClass::State,
            _ => return unsupported(),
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
        unsupported()
    }

    fn parse_pseudo_element(&self, name: &str) -> SelRes<PseudoElement> {
        const KNOWN: &[&str] = &[
            "first-line",
            "first-letter",
            "marker",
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
        ];
        let is = |s: &str| name.eq_ignore_ascii_case(s);
        Ok(match () {
            _ if is("before") => PseudoElement::Before,
            _ if is("after") => PseudoElement::After,
            _ if KNOWN.iter().any(|s| is(s)) => PseudoElement::Other,
            // Unknown `-webkit-` pseudo-elements are valid and match nothing.
            _ if name
                .get(..8)
                .is_some_and(|p| p.eq_ignore_ascii_case("-webkit-")) =>
            {
                PseudoElement::Other
            }
            _ => return unsupported(),
        })
    }
}

/// The crate matches one combinator per stack frame, so length is bounded.
const MAX_COMPONENTS: usize = 512;

pub(crate) fn parse_selectors(input: &mut Parser) -> Res<SelectorList<Selectors>> {
    let list = SelectorList::parse(&SelectorParser, input, ParseRelative::No)
        .map_err(|_| cssparser::ParseError::custom(()))?;
    if list.slice().iter().any(|s| s.len() > MAX_COMPONENTS) {
        return crate::parse::err();
    }
    Ok(list)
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
    /// One byte per node: its address identifies the node to `selectors`.
    identities: Vec<u8>,
}

impl<'a> Tree<'a> {
    pub fn new(doc: &'a Document) -> Self {
        static SESSION: AtomicU32 = AtomicU32::new(1);
        let mut session = SESSION.fetch_add(1, Ordering::Relaxed);
        if session == 0 {
            session = SESSION.fetch_add(1, Ordering::Relaxed);
        }
        Tree {
            doc,
            session,
            root: doc.document_element(),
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
        name.atom(self).is_some()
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
        name.atom(self.tree)
            .is_some_and(|a| self.tree.doc.tag(self.id) == Some(a))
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
        let Some(name) = local_name.atom(self.tree) else {
            return false;
        };
        let doc = self.tree.doc;
        match ns {
            NamespaceConstraint::Any => doc
                .attrs(self.id)
                .any(|a| a.name == name && operation.eval_str(a.value)),
            NamespaceConstraint::Specific(url) => Namespace::from_url(url.as_str())
                .and_then(|n| doc.attr_ns(self.id, n, name))
                .is_some_and(|v| operation.eval_str(v)),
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
            PseudoClass::Hover | PseudoClass::Active | PseudoClass::State => false,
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
            CaseSensitivity::CaseSensitive => id.atom(self.tree) == Some(own),
            CaseSensitivity::AsciiCaseInsensitive => self
                .tree
                .doc
                .atom_str(own)
                .eq_ignore_ascii_case(id.as_str()),
        }
    }
    fn has_class(&self, name: &Name, case: CaseSensitivity) -> bool {
        match case {
            CaseSensitivity::CaseSensitive => name
                .atom(self.tree)
                .is_some_and(|a| self.tree.doc.has_class(self.id, a)),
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
