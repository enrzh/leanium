//! The arena document: node records, side stores, navigation and mutation.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::num::NonZeroU32;

use lean_sys::PageVec;

use crate::atom::{atoms, Atom, Interner, MAX_ATOMS};
use crate::live::LiveStore;
use crate::iter::{Ancestors, Children, Descendants, SiblingIndexer};
use crate::mutation::{Mutation, MutationKind};
use crate::parse::ParseReport;
use crate::shadow::ShadowStore;
use crate::storage::{SlicePool, Span, StrArena, ValueArena};
use crate::steps;

/// Index of a node in its [`Document`].
///
/// Ids are recycled: after [`Document::remove`] frees a node, a later creation
/// may return the same id. Do not keep ids of removed nodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub(crate) NonZeroU32);

impl NodeId {
    /// The document node; it exists in every document.
    pub const DOCUMENT: NodeId = NodeId(NonZeroU32::MIN);

    /// The arena index. Dense, so side tables may be plain vectors of
    /// [`Document::node_capacity`] entries.
    pub fn index(self) -> usize {
        self.0.get() as usize
    }

    /// The id for an arena index; `None` for 0 or an index beyond `u32`.
    pub fn from_index(index: usize) -> Option<NodeId> {
        u32::try_from(index)
            .ok()
            .and_then(NonZeroU32::new)
            .map(NodeId)
    }
}

/// What a node is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum NodeKind {
    /// The root of the document.
    Document,
    /// `<!DOCTYPE ...>`.
    Doctype,
    /// An element.
    Element,
    /// Character data.
    Text,
    /// `<!-- ... -->`.
    Comment,
    /// A parentless container, such as the contents of a `<template>`.
    DocumentFragment,
}

/// Namespace of an element or attribute.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Namespace {
    /// No namespace: ordinary attributes.
    #[default]
    None,
    /// `http://www.w3.org/1999/xhtml`
    Html,
    /// `http://www.w3.org/2000/svg`
    Svg,
    /// `http://www.w3.org/1998/Math/MathML`
    MathMl,
    /// `http://www.w3.org/1999/xlink`
    XLink,
    /// `http://www.w3.org/XML/1998/namespace`
    Xml,
    /// `http://www.w3.org/2000/xmlns/`
    XmlNs,
    /// Of attributes only: any other, see [`Document::attr_namespace_uri`].
    Other,
}

impl Namespace {
    /// The namespace URL; empty for [`Namespace::None`] and
    /// [`Namespace::Other`].
    pub fn url(self) -> &'static str {
        match self {
            Namespace::None | Namespace::Other => "",
            Namespace::Html => "http://www.w3.org/1999/xhtml",
            Namespace::Svg => "http://www.w3.org/2000/svg",
            Namespace::MathMl => "http://www.w3.org/1998/Math/MathML",
            Namespace::XLink => "http://www.w3.org/1999/xlink",
            Namespace::Xml => "http://www.w3.org/XML/1998/namespace",
            Namespace::XmlNs => "http://www.w3.org/2000/xmlns/",
        }
    }

    /// The namespace for a URL, if it is one of the known ones.
    pub fn from_url(url: &str) -> Option<Namespace> {
        Self::ALL.into_iter().find(|&n| n != Namespace::Other && n.url() == url)
    }

    const ALL: [Namespace; 8] = [
        Namespace::None,
        Namespace::Html,
        Namespace::Svg,
        Namespace::MathMl,
        Namespace::XLink,
        Namespace::Xml,
        Namespace::XmlNs,
        Namespace::Other,
    ];
}

/// The document's rendering mode, chosen by the doctype.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum QuirksMode {
    /// Standards mode.
    #[default]
    NoQuirks,
    /// Almost standards mode.
    LimitedQuirks,
    /// Quirks mode: ids and classes match ASCII case-insensitively.
    Quirks,
}

/// Why a mutation was refused. The document is unchanged in that case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DomError {
    /// The id does not name a live node.
    StaleNode,
    /// The node kinds do not allow this parent/child relation, or it would
    /// create a cycle.
    Hierarchy,
    /// The reference node is not a child of the given parent.
    NotAChild,
    /// The operation does not apply to this kind of node.
    WrongKind,
}

impl fmt::Display for DomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            DomError::StaleNode => "node is not alive",
            DomError::Hierarchy => "node cannot be inserted there",
            DomError::NotAChild => "reference node is not a child of the parent",
            DomError::WrongKind => "operation does not apply to this node kind",
        })
    }
}

impl std::error::Error for DomError {}

/// The data of a doctype node.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Doctype {
    /// The name, normally `html`.
    pub name: String,
    /// The public identifier, or empty.
    pub public_id: String,
    /// The system identifier, or empty.
    pub system_id: String,
}

/// One attribute of an element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttrRef<'a> {
    /// Local name (`href` for `xlink:href`), or the qualified name in a
    /// namespace that is [`Namespace::Other`].
    pub name: Atom,
    /// Namespace; [`Namespace::None`] for ordinary attributes.
    pub namespace: Namespace,
    /// The value.
    pub value: &'a str,
}

/// What a [`Namespace`] and a local name do not say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RareName {
    /// Of elements only: attributes have it in their name.
    prefix: Atom,
    /// `EMPTY` if the namespace is one of [`Namespace`].
    uri: Atom,
}

/// A namespace URL that has been looked up: it can be long, and there is no need
/// to read it again for each element and attribute.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Uri {
    pub known: Option<Namespace>,
    /// `EMPTY` if it is known.
    pub atom: Atom,
}

impl Uri {
    pub fn known(namespace: Namespace) -> Uri {
        Uri { known: Some(namespace), atom: Atom::EMPTY }
    }
}

/// Bytes held by a document, by category. Counts heap blocks and pages in use,
/// not just live data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryReport {
    /// Node records.
    pub nodes: usize,
    /// Per-element records and class lists.
    pub elements: usize,
    /// Attribute slots and values.
    pub attributes: usize,
    /// Text and comment data.
    pub text: usize,
    /// Interned names.
    pub interner: usize,
    /// Rare side tables (doctypes, template contents, shadow roots). Estimated.
    pub rare: usize,
}

impl MemoryReport {
    /// Sum of all categories.
    pub fn total(&self) -> usize {
        self.nodes + self.elements + self.attributes + self.text + self.interner + self.rare
    }
}

/// Text block is padded to a power of two (see `StrArena::append`).
const PADDED: u16 = 1;
/// MathML `annotation-xml` acting as an HTML integration point.
const INTEGRATION_POINT: u16 = 2;
/// Element has an entry in `templates`.
const TEMPLATE: u16 = 4;
/// Element has a shadow root.
pub(crate) const HOST: u16 = 8;
/// Fragment is a shadow root.
pub(crate) const SHADOW_ROOT: u16 = 16;
/// The node is a `<slot>` or there is, or was, one below it. If a node has
/// this, all its ancestors do.
pub(crate) const MAY_SLOT: u16 = 32;
/// The comment is a processing instruction, with an entry in `targets`.
const INSTRUCTION: u16 = 64;
/// The text is a CDATA section.
const CDATA: u16 = 128;
/// A boundary point of a range or a node iterator is, or was, in the node or
/// below it. If a node has this, all its ancestors do.
pub(crate) const MAY_POINT: u16 = 256;
/// The element or one of its attributes has an entry in `names`.
const NAMED: u16 = 512;

/// The fixed part of a node.
///
/// Opaque: its only public use is [`Document::node_identity`], whose address
/// identifies the node (exported as `NodeRecord`).
///
/// `a` and `b` depend on the kind:
/// - element: `a` = index into `elements` (0 = no attributes), `b` = tag atom
/// - text, comment: `a` = offset, `b` = length in the text arena
/// - fragment: `a` = the owning `<template>` element, or 0
/// - free slot (`kind` is `None`): `next` = next free slot
#[derive(Clone, Copy, Debug)]
pub struct Node {
    pub(crate) parent: Option<NodeId>,
    pub(crate) first: Option<NodeId>,
    last: Option<NodeId>,
    prev: Option<NodeId>,
    pub(crate) next: Option<NodeId>,
    pub(crate) kind: Option<NodeKind>,
    pub(crate) ns: Namespace,
    pub(crate) flags: u16,
    a: u32,
    pub(crate) b: u32,
}

const _: () = assert!(std::mem::size_of::<Node>() == 32);

const DEAD: Node = Node {
    parent: None,
    first: None,
    last: None,
    prev: None,
    next: None,
    kind: None,
    ns: Namespace::None,
    flags: 0,
    a: 0,
    b: 0,
};

impl Node {
    fn span(&self) -> Span {
        Span {
            off: self.a,
            len: self.b,
        }
    }

    fn is_chardata(&self) -> bool {
        matches!(self.kind, Some(NodeKind::Text | NodeKind::Comment))
    }
}

/// Present only for elements that have (or had) attributes.
#[derive(Clone, Copy, Debug, Default)]
struct ElementData {
    /// `EMPTY` when the element has no id.
    id: Atom,
    attrs: u32,
    classes: u32,
    attrs_len: u16,
    classes_len: u16,
}

/// 8 bytes per attribute.
#[derive(Clone, Copy, Debug, Default)]
struct AttrSlot {
    /// Name atom in the low 29 bits, namespace in the high 3.
    name: u32,
    /// An address in the value arena, or an atom with `ATOM_VALUE` set.
    value: u32,
}

const ATOM_VALUE: u32 = 1 << 31;
const NAME_MASK: u32 = MAX_ATOMS - 1;
/// Values up to this length are stored as an atom if one already exists, or
/// if the parser has just seen the same value.
const SHARE_LIMIT: usize = 256;

impl AttrSlot {
    fn key(ns: Namespace, name: Atom) -> u32 {
        name.0 | (ns as u32) << 29
    }

    fn atom(key: u32, value: Atom) -> AttrSlot {
        AttrSlot {
            name: key,
            value: value.0 | ATOM_VALUE,
        }
    }

    /// The address of a value that is not an atom.
    fn address(self) -> Option<u32> {
        (self.value & ATOM_VALUE == 0).then_some(self.value)
    }
}

/// Attribute values the parser stored lately, by hash: the second time a value
/// comes up it becomes an atom, which all later elements share.
///
/// An entry is a hash and an address in the value arena. Addresses may go
/// stale; whoever finds one compares the text.
#[derive(Debug)]
struct RecentValues([(u32, u32); RecentValues::SIZE]);

impl RecentValues {
    const SIZE: usize = 1024;

    fn new() -> Box<RecentValues> {
        Box::new(RecentValues([(0, 0); RecentValues::SIZE]))
    }
}

/// What the value of an `<input>` is, as the HTML standard has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueMode {
    /// What the user or script has put there, else the attribute `value`.
    Value,
    /// The attribute.
    Default,
    /// The attribute, or `on`.
    DefaultOn,
    /// The name of a file.
    Filename,
}

/// An HTML document: every node, name and piece of text in it.
///
/// Reads with an id that is not alive return `None` or an empty result;
/// mutations return [`DomError::StaleNode`].
///
/// Freed node slots, attribute blocks and class lists are recycled through
/// free lists. Dead text is reclaimed by compacting the text arena once more
/// than half of it is dead, which keeps mutation amortised O(changed data).
/// Names of elements and attributes are never freed while the document lives,
/// ids and classes are if there are many; see [`Document::set_max_name_bytes`].
///
/// Each store is one [`PageVec`]: past 32 KB it is a mapping of its own, so
/// dropping the document returns its memory to the OS at once.
#[derive(Debug)]
pub struct Document {
    /// Slot 0 is an unused dead node, so an id is its own index.
    nodes: PageVec<Node>,
    free: Option<NodeId>,
    /// Whether free slots go into the list of `held`, its first and last one,
    /// see [`Document::hold_ids`].
    holds: bool,
    held: Option<(NodeId, NodeId)>,
    held_count: u32,
    live: usize,
    reused: Option<Vec<NodeId>>,
    /// Low-numbered tag atoms ever created, including detached trees.
    tags: u64,
    /// Slot 0 is unused.
    elements: PageVec<ElementData>,
    free_elements: PageVec<u32>,
    attrs: SlicePool<AttrSlot>,
    classes: SlicePool<Atom>,
    values: ValueArena,
    recent: Option<Box<RecentValues>>,
    /// The same for copies of elements, from the first on.
    copied: Option<Box<RecentValues>>,
    text: StrArena,
    interner: Interner,
    doctypes: HashMap<NodeId, Doctype>,
    templates: HashMap<NodeId, NodeId>,
    /// The targets of processing instructions.
    targets: HashMap<NodeId, Atom>,
    // Only while CharacterData contains lone UTF-16 surrogates. The arena
    // remains scalar UTF-8 for layout, painting and other Rust consumers.
    pub(crate) raw_data: HashMap<NodeId, Vec<u16>>,
    // IDs outside Unicode scalar strings cannot be keys in the CSS ID index.
    raw_ids: HashMap<NodeId, Vec<u16>>,
    /// What is in the inputs that somebody has changed, see [`Document::current_value`].
    typed: HashMap<NodeId, Box<str>>,
    /// Inputs that were for a password and say something else now, see
    /// [`Document::holds_password`].
    unmasked: HashSet<NodeId>,
    custom_errors: HashSet<NodeId>,
    /// Made with the first shadow root.
    pub(crate) shadow: Option<Box<ShadowStore>>,
    /// Made with the first range or iterator.
    pub(crate) followers: Option<Box<LiveStore>>,
    /// Prefixes and unusual namespaces, which only XML and scripts make. The
    /// atom is [`Atom::EMPTY`] for the element itself, else the name of an
    /// attribute in [`Namespace::Other`].
    names: HashMap<(NodeId, Atom), RareName>,
    quirks: QuirksMode,
    html: bool,
    scripting: bool,
    tracking: bool,
    mutations: Vec<Mutation>,
    changes: u64,
    structure: u64,
    /// Where `moveBefore` has put nodes that have not been removed since.
    pub(crate) moved: HashSet<NodeId>,
    max_depth: usize,
    report: ParseReport,
    /// Units of work that went into class lists so far, for the parsers.
    pub(crate) class_work: u64,
}

/// Default for [`Document::max_depth`]: elements nested deeper than this are
/// re-parented by the parser.
pub const DEFAULT_MAX_DEPTH: usize = 512;

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

/// Packs a document that nobody needs for a while, see [`lean_sys::Frozen`]:
/// ids stay as they are. Shadow roots, ranges and the maps for what is rare
/// keep their memory.
///
/// The document must not be read or changed while it is packed.
/// [`Frozen`](lean_sys::Frozen) owns it and so sees to that.
impl lean_sys::Freeze for Document {
    fn arenas(&mut self, visit: &mut dyn FnMut(&mut dyn lean_sys::Arena)) {
        visit(&mut self.nodes);
        visit(&mut self.elements);
        visit(&mut self.free_elements);
        visit(self.attrs.arena());
        visit(self.classes.arena());
        visit(self.values.arena());
        visit(self.text.arena());
        self.interner.arenas(visit);
    }
}

impl Document {
    /// An empty HTML document.
    pub fn new() -> Self {
        let root = Node {
            kind: Some(NodeKind::Document),
            ..DEAD
        };
        Document {
            nodes: PageVec::from(&[DEAD, root][..]),
            free: None,
            live: 1,
            reused: None,
            tags: 0,
            elements: PageVec::from(&[ElementData::default()][..]),
            free_elements: PageVec::new(),
            attrs: SlicePool::default(),
            classes: SlicePool::default(),
            values: ValueArena::default(),
            recent: None,
            copied: None,
            text: StrArena::default(),
            interner: Interner::default(),
            doctypes: HashMap::new(),
            templates: HashMap::new(),
            targets: HashMap::new(),
            raw_data: HashMap::new(),
            raw_ids: HashMap::new(),
            typed: HashMap::new(),
            unmasked: HashSet::new(),
            custom_errors: HashSet::new(),
            shadow: None,
            followers: None,
            names: HashMap::new(),
            quirks: QuirksMode::NoQuirks,
            holds: false,
            held: None,
            held_count: 0,
            html: true,
            scripting: false,
            tracking: false,
            mutations: Vec::new(),
            changes: 0,
            structure: 0,
            moved: HashSet::new(),
            max_depth: DEFAULT_MAX_DEPTH,
            report: ParseReport::default(),
            class_work: 0,
        }
    }

    // ----- mutation log -----

    /// Turns the mutation log on or off. While on, every public mutation
    /// (child inserted or removed, attribute set or removed, text changed)
    /// appends a [`Mutation`] that [`Document::take_mutations`] drains. While
    /// off the cost is one branch per mutation. Turning it off discards the
    /// log. The parser and [`Document::parse_fragment`] never log.
    pub fn set_mutation_tracking(&mut self, on: bool) {
        self.tracking = on;
        if !on {
            self.mutations = Vec::new();
        }
    }

    /// Whether the mutation log is on.
    pub fn mutation_tracking(&self) -> bool {
        self.tracking
    }

    /// Drains the mutation log, oldest first. Calls
    /// [`Document::update_slots`].
    pub fn take_mutations(&mut self) -> Vec<Mutation> {
        self.update_slots();
        std::mem::take(&mut self.mutations)
    }

    pub(crate) fn suspend_tracking(&mut self) {
        self.tracking = false;
    }

    pub(crate) fn resume_tracking(&mut self, on: bool) {
        self.tracking = on;
    }

    /// Revisions for DOM changes and changes that can reorder descendants.
    pub fn revisions(&self) -> (u64, u64) {
        (self.changes, self.structure)
    }

    #[inline]
    pub(crate) fn log(&mut self, kind: MutationKind, target: NodeId, node: Option<NodeId>, attr: Atom) {
        self.changes = self.changes.wrapping_add(1);
        if !matches!(kind, MutationKind::AttributeChanged | MutationKind::TextChanged) {
            self.structure = self.structure.wrapping_add(1);
        }
        if self.tracking {
            self.mutations.push(Mutation {
                kind,
                target,
                node,
                attr,
            });
        }
    }

    /// Records the removal of `child` from its parent, if it has one.
    #[inline]
    fn log_removal(&mut self, child: NodeId) {
        if !self.moved.is_empty() {
            self.moved.remove(&child);
        }
        // Revisions also serve readers that do not collect mutation records.
        if let Some(p) = self.parent(child) {
            self.log(MutationKind::ChildRemoved, p, Some(child), Atom::EMPTY);
        }
    }

    // ----- depth limit -----

    /// The depth beyond which the parser re-parents elements; 0 means no
    /// limit. See [`Document::limit_depth`].
    pub fn max_depth(&self) -> usize {
        self.max_depth
    }

    /// Sets the depth limit used by [`Document::parse_fragment`].
    pub fn set_max_depth(&mut self, max_depth: usize) {
        self.max_depth = max_depth;
    }

    /// Caps the nesting below `root` at `max_depth` levels (`root`'s children
    /// are level 1; template contents count as children of their template).
    /// Every node deeper than that is re-parented, in document order, to the
    /// ancestor at the last allowed level, as HTML parsers in browsers do. No
    /// node is dropped. Returns how many nodes were moved. O(subtree);
    /// iterative, so hostile depth cannot overflow the stack. 0 means no limit.
    ///
    /// A shadow tree is capped at the levels that are left at its host, but at
    /// least one.
    pub fn limit_depth(&mut self, root: NodeId, max_depth: usize) -> usize {
        if max_depth == 0 || !self.is_alive(root) {
            return 0;
        }
        let mut trees = vec![(root, max_depth)];
        let mut moved = 0;
        while let Some((root, max_depth)) = trees.pop() {
            moved += self.limit_tree_depth(root, max_depth, &mut trees);
        }
        moved
    }

    /// Adds the shadow roots in the tree to `shadows`.
    fn limit_tree_depth(
        &mut self,
        root: NodeId,
        max_depth: usize,
        shadows: &mut Vec<(NodeId, usize)>,
    ) -> usize {
        let mut at_limit = Vec::new();
        let (mut cur, mut depth) = (root, 0usize);
        'walk: loop {
            if let Some(s) = self.shadow_root(cur) {
                shadows.push((s, max_depth.saturating_sub(depth).max(1)));
            }
            if depth < max_depth {
                if let Some(c) = self.first_inside(cur) {
                    (cur, depth) = (c, depth + 1);
                    continue;
                }
            } else if self.first_inside(cur).is_some() {
                at_limit.push(cur);
            }
            loop {
                if cur == root {
                    break 'walk;
                }
                if let Some(n) = self.next_sibling(cur) {
                    cur = n;
                    break;
                }
                let parent = self.parent(cur).unwrap_or(root);
                cur = self.template_host(parent).filter(|_| parent != root).unwrap_or(parent);
                depth -= 1;
            }
        }
        let mut moved = 0;
        let mut stack = Vec::new();
        let mut order = Vec::new();
        for top in at_limit {
            stack.extend(self.children_inside(top).rev());
            while let Some(n) = stack.pop() {
                order.push(n);
                shadows.extend(self.shadow_root(n).map(|s| (s, 1)));
                stack.extend(self.children_inside(n).rev());
            }
            for &n in &order {
                self.log_removal(n);
                self.unlink(n);
                self.link(top, n, None);
                self.log(MutationKind::ChildInserted, top, Some(n), Atom::EMPTY);
            }
            moved += order.len();
            order.clear();
        }
        moved
    }

    /// The first child, or for a `<template>` the first child of its contents.
    fn first_inside(&self, id: NodeId) -> Option<NodeId> {
        match self.template_contents(id) {
            Some(c) => self.first_child(c),
            None => self.first_child(id),
        }
    }

    fn children_inside(&self, id: NodeId) -> Children<'_> {
        match self.template_contents(id) {
            Some(c) => self.children(c),
            None => self.children(id),
        }
    }

    // ----- document-level state -----

    /// The document node.
    pub fn root(&self) -> NodeId {
        NodeId::DOCUMENT
    }

    /// The root element (`<html>`), if any.
    pub fn document_element(&self) -> Option<NodeId> {
        self.children(self.root()).find(|&n| self.is_element(n))
    }

    /// The rendering mode.
    pub fn quirks_mode(&self) -> QuirksMode {
        self.quirks
    }

    /// Sets the rendering mode.
    pub fn set_quirks_mode(&mut self, mode: QuirksMode) {
        self.quirks = mode;
    }

    /// True for HTML documents, where type selectors and attribute names match
    /// HTML elements ASCII case-insensitively (their names are stored
    /// lowercase). False for what [`parse_xml`](crate::parse_xml) makes.
    pub fn is_html_document(&self) -> bool {
        self.html
    }

    pub(crate) fn set_html_document(&mut self, html: bool) {
        self.html = html;
    }

    /// Whether the document was parsed with scripting enabled (this decides
    /// how `<noscript>` is parsed and serialized).
    pub fn scripting_enabled(&self) -> bool {
        self.scripting
    }

    pub(crate) fn set_scripting_enabled(&mut self, on: bool) {
        self.scripting = on;
    }

    /// What the limits did to the parse that made this document. See
    /// [`ParseLimits`](crate::ParseLimits).
    pub fn parse_report(&self) -> ParseReport {
        self.report
    }

    pub(crate) fn set_parse_report(&mut self, report: ParseReport) {
        self.report = report;
    }

    /// Number of live nodes, including the document node and nodes that are
    /// detached.
    pub fn node_count(&self) -> usize {
        self.live
    }

    /// One more than the largest [`NodeId::index`] in use.
    pub fn node_capacity(&self) -> usize {
        self.nodes.len()
    }

    // ----- names -----

    /// Interns a string, case-sensitively, for the life of the document. It is
    /// [`Atom::EMPTY`] if the document has 4 GB of names already.
    pub fn intern(&mut self, s: &str) -> Atom {
        self.interner.intern(s)
    }

    /// The size of all names, ids and classes that this document knows: their
    /// text, and 16 bytes for each or 4 if it is forgotten. O(1).
    pub fn name_bytes(&self) -> usize {
        self.interner.size()
    }

    /// Sets the [size](Document::name_bytes) at which the document forgets ids
    /// and classes that no element has and nobody asked for, see [`Atom`]. That
    /// is a walk over all elements, before an attribute is set, markup is
    /// parsed or nodes are copied. The next is not before the size has doubled.
    /// The default is 64 MB.
    pub fn set_max_name_bytes(&mut self, bytes: usize) {
        self.interner.set_max_bytes(bytes);
    }

    /// How often names were forgotten. Who keeps atoms from
    /// [`Document::peek_atom`] has to drop them when this changes.
    pub fn name_sweeps(&self) -> u32 {
        self.interner.sweeps
    }

    pub(crate) fn sweep_names_if_worthwhile(&mut self) {
        if self.interner.wants_sweep() {
            self.forget_names();
        }
    }

    /// Forgets ids and classes that no element has and nobody asked for now,
    /// whatever the size; see [`Document::set_max_name_bytes`]. For who is about
    /// to refuse a name because of [`Document::name_bytes`]. O(document), so if
    /// that makes little room, do not call it again before there are many more.
    #[cold]
    pub fn forget_names(&mut self) {
        // All atoms in use are pinned or stored in an element here.
        let mut used = self.interner.used();
        // Freed elements have nothing.
        for e in self.elements.iter() {
            used.add(e.id);
            for &c in self.classes.get(e.classes, e.classes_len) {
                used.add(c);
            }
            for slot in self.attrs.get(e.attrs, e.attrs_len) {
                if slot.address().is_none() {
                    used.add(Atom(slot.value & !ATOM_VALUE));
                }
            }
        }
        self.interner.sweep(&used);
    }

    /// The atom for a string if this document already knows it. `None` means
    /// that nothing in the document can have this name, id or class. The
    /// document keeps the string from now on; if the atom is only for a
    /// comparison, [`Document::peek_atom`] is better.
    pub fn atom(&self, s: &str) -> Option<Atom> {
        self.interner.lookup_pinned(s)
    }

    /// [`Document::atom`] for use before the next change of the document: after
    /// one, the atom of an id or class may be forgotten.
    pub fn peek_atom(&self, s: &str) -> Option<Atom> {
        self.interner.lookup(s)
    }

    /// The atom with this raw index if this document has one: a pre-interned
    /// name or an atom interned here. See [`Atom::index`].
    pub fn atom_from_index(&self, index: u32) -> Option<Atom> {
        ((index as usize) < self.interner.len()).then_some(Atom(index))
    }

    /// The string of an atom.
    pub fn atom_str(&self, atom: Atom) -> &str {
        self.interner.resolve(atom)
    }

    // ----- node records -----

    /// The node's record, for use as an opaque element identity: while the
    /// document is borrowed it is never moved, so its address is stable and
    /// unique per live node. Ids that are not alive share one address that no
    /// live node has. Do not keep the address across a mutation: ids are
    /// recycled and the arena may grow.
    pub fn node_identity(&self, id: NodeId) -> &Node {
        self.node(id)
    }

    /// The address of [`Document::node_identity`] as a number, for hashing and
    /// comparing only.
    pub fn node_address(&self, id: NodeId) -> usize {
        std::ptr::from_ref(self.node(id)) as usize
    }

    #[inline]
    pub(crate) fn node(&self, id: NodeId) -> &Node {
        // Otherwise there is at least the root.
        debug_assert!(!self.nodes.is_empty(), "the document is packed");
        self.nodes.get(id.index()).unwrap_or(&DEAD)
    }

    pub(crate) fn node_mut(&mut self, id: NodeId) -> &mut Node {
        &mut self.nodes[id.index()]
    }

    fn live_node(&self, id: NodeId) -> Result<&Node, DomError> {
        let n = self.node(id);
        if n.kind.is_some() {
            Ok(n)
        } else {
            Err(DomError::StaleNode)
        }
    }

    fn alloc(&mut self, node: Node) -> NodeId {
        self.live += 1;
        if let Some(id) = self.free {
            self.free = self.node(id).next;
            if let Some(ids) = &mut self.reused {
                ids.push(id);
            }
            *self.node_mut(id) = node;
            return id;
        }
        // 2^32 nodes would need 128 GB for this vector alone, so allocation
        // fails long before the index can overflow.
        let id = NodeId::from_index(self.nodes.len()).expect("node arena exceeds u32 indices");
        self.nodes.push(node);
        id
    }

    /// Whether the ids of nodes that go from now on are kept, instead of given
    /// to new nodes. For as long as somebody holds an id while others change
    /// the document: it may then name nothing, but never another node. With
    /// `false`, all that were kept can be used again.
    pub fn hold_ids(&mut self, hold: bool) {
        self.holds = hold;
        if let Some((first, last)) = self.held.take_if(|_| !hold) {
            self.node_mut(last).next = self.free;
            self.free = Some(first);
            self.held_count = 0;
        }
    }

    /// How many ids are [kept](Document::hold_ids).
    pub fn held_count(&self) -> usize {
        self.held_count as usize
    }

    /// Start recording allocations from vacant slots for one parser step.
    pub fn record_reuse(&mut self) {
        self.reused = Some(Vec::new());
    }

    /// Stop recording and return just the slots reused since recording began.
    pub fn take_reused(&mut self) -> Vec<NodeId> {
        self.reused.take().unwrap_or_default()
    }

    /// Vacant slots in allocation order. Held ids cannot be reused yet.
    pub fn reusable_ids(&self) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(self.free, move |&id| self.node(id).next)
    }

    // ----- creation -----

    /// Creates a detached HTML element. The name is ASCII-lowercased.
    pub fn create_element(&mut self, tag: &str) -> NodeId {
        let tag = self.intern_lower(tag);
        self.create_element_ns(Namespace::Html, tag)
    }

    /// Creates a detached element with an exact, case-sensitive name.
    /// HTML `<template>` elements get their contents fragment here.
    pub fn create_element_ns(&mut self, namespace: Namespace, tag: Atom) -> NodeId {
        let flags = self.new_element_flags(namespace, tag);
        let id = self.alloc(Node {
            kind: Some(NodeKind::Element),
            ns: namespace,
            flags,
            b: tag.0,
            ..DEAD
        });
        if namespace == Namespace::Html && tag == atoms::TEMPLATE {
            let kind = Some(NodeKind::DocumentFragment);
            let contents = self.alloc(Node {
                kind,
                a: id.0.get(),
                ..DEAD
            });
            self.templates.insert(id, contents);
            self.node_mut(id).flags |= TEMPLATE;
        }
        id
    }

    #[inline]
    fn new_element_flags(&mut self, namespace: Namespace, tag: Atom) -> u16 {
        self.tags |= 1u64.checked_shl(tag.index()).unwrap_or(0);
        if tag == atoms::SLOT && namespace == Namespace::Html {
            MAY_SLOT
        } else {
            0
        }
    }

    /// A negative answer rules out the tag anywhere in this document.
    /// Untracked tags and tags of removed elements always return true.
    pub fn may_have_tag(&self, tag: Atom) -> bool {
        1u64.checked_shl(tag.index())
            .is_none_or(|bit| self.tags & bit != 0)
    }

    /// Marks the ancestors of a node with `MAY_SLOT`, from its parent on.
    /// Amortised O(1): each node is marked once.
    fn mark_may_slot(&mut self, parent: NodeId) {
        let mut next = Some(parent);
        while let Some(n) = next {
            let n = self.node_mut(n);
            if n.flags & MAY_SLOT != 0 {
                break;
            }
            n.flags |= MAY_SLOT;
            next = n.parent;
        }
    }

    /// Creates a detached text node.
    pub fn create_text(&mut self, text: &str) -> NodeId {
        self.create_chardata(NodeKind::Text, text)
    }

    /// Creates a detached comment node.
    pub fn create_comment(&mut self, text: &str) -> NodeId {
        self.create_chardata(NodeKind::Comment, text)
    }

    /// Creates a detached processing instruction, `<?target data?>`. It is a
    /// node of kind [`NodeKind::Comment`], with [`Document::text`] as its data;
    /// [`Document::instruction_target`] tells it from comments.
    pub fn create_processing_instruction(&mut self, target: &str, data: &str) -> NodeId {
        let target = self.intern(target);
        let id = self.create_chardata(NodeKind::Comment, data);
        self.node_mut(id).flags |= INSTRUCTION;
        self.targets.insert(id, target);
        id
    }

    /// The target of a processing instruction; `None` for all other nodes.
    pub fn instruction_target(&self, id: NodeId) -> Option<&str> {
        if self.node(id).flags & INSTRUCTION == 0 {
            return None;
        }
        self.targets.get(&id).map(|&t| self.atom_str(t))
    }

    /// Creates a detached CDATA section: a node of kind [`NodeKind::Text`] for
    /// which [`Document::is_cdata`] is true.
    pub fn create_cdata(&mut self, text: &str) -> NodeId {
        let id = self.create_chardata(NodeKind::Text, text);
        self.node_mut(id).flags |= CDATA;
        id
    }

    /// Whether the node is a CDATA section, which only XML documents have.
    pub fn is_cdata(&self, id: NodeId) -> bool {
        self.node(id).flags & CDATA != 0
    }

    fn create_chardata(&mut self, kind: NodeKind, text: &str) -> NodeId {
        let s = self.text.push(text);
        self.alloc(Node {
            kind: Some(kind),
            a: s.off,
            b: s.len,
            ..DEAD
        })
    }

    /// Creates a node as the last child of `parent`, which must be live and in
    /// no shadow tree and no shadow host, or detached. `node` says what it is
    /// and has no links.
    #[inline]
    fn append_new(&mut self, parent: Option<NodeId>, node: Node) -> NodeId {
        let Some(parent) = parent else {
            return self.alloc(node);
        };
        let prev = self.node(parent).last;
        let id = self.alloc(Node {
            parent: Some(parent),
            prev,
            ..node
        });
        match prev {
            Some(p) => self.node_mut(p).next = Some(id),
            None => self.node_mut(parent).first = Some(id),
        }
        self.node_mut(parent).last = Some(id);
        id
    }

    /// Creates an element as the last child of `parent`, for the parser. Not
    /// for `<template>`, which has contents.
    pub(crate) fn append_new_element(
        &mut self,
        parent: Option<NodeId>,
        namespace: Namespace,
        tag: Atom,
    ) -> NodeId {
        let flags = self.new_element_flags(namespace, tag);
        if let Some(parent) = parent.filter(|_| flags != 0) {
            self.mark_may_slot(parent);
        }
        self.append_new(
            parent,
            Node {
                kind: Some(NodeKind::Element),
                ns: namespace,
                flags,
                b: tag.0,
                ..DEAD
            },
        )
    }

    /// Creates a text node as the last child of `parent`, for the parser.
    pub(crate) fn append_new_text(&mut self, parent: Option<NodeId>, text: &str) -> NodeId {
        self.append_new_chardata(parent, NodeKind::Text, text)
    }

    /// Creates a comment as the last child of `parent`, for the parser.
    pub(crate) fn append_new_comment(&mut self, parent: Option<NodeId>, text: &str) -> NodeId {
        self.append_new_chardata(parent, NodeKind::Comment, text)
    }

    fn append_new_chardata(
        &mut self,
        parent: Option<NodeId>,
        kind: NodeKind,
        text: &str,
    ) -> NodeId {
        let s = self.text.push(text);
        self.append_new(
            parent,
            Node {
                kind: Some(kind),
                a: s.off,
                b: s.len,
                ..DEAD
            },
        )
    }

    /// Creates a detached doctype node.
    pub fn create_doctype(&mut self, doctype: Doctype) -> NodeId {
        let id = self.alloc(Node {
            kind: Some(NodeKind::Doctype),
            ..DEAD
        });
        self.doctypes.insert(id, doctype);
        id
    }

    /// Creates an empty document fragment.
    pub fn create_fragment(&mut self) -> NodeId {
        self.alloc(Node {
            kind: Some(NodeKind::DocumentFragment),
            ..DEAD
        })
    }

    /// Copies a node into a new detached node of the same document: kind,
    /// name, namespace, attributes, text or doctype data. With `deep` it also
    /// copies the subtree (and the contents of `<template>` elements); without
    /// it the copy has no children. Copying the document node or a fragment
    /// yields a fragment, and an id that is not alive yields an empty
    /// fragment. Iterative, so depth cannot overflow the stack. Not logged.
    ///
    /// A clonable shadow root is copied with all that is in it, also without
    /// `deep`.
    pub fn clone_node(&mut self, id: NodeId, deep: bool) -> NodeId {
        self.sweep_names_if_worthwhile();
        let top = self.clone_one(id);
        self.clone_inside(id, top, deep, |_, _| true);
        top
    }

    /// The part of [`Document::clone_node`] after the node itself: `top` is its
    /// copy. Asks `go_on` before each further node and ends when that says no.
    pub(crate) fn clone_inside(
        &mut self,
        id: NodeId,
        top: NodeId,
        deep: bool,
        mut go_on: impl FnMut(&Document, NodeId) -> bool,
    ) {
        let tracking = std::mem::replace(&mut self.tracking, false);
        // Each is to be copied with all its next siblings.
        let mut stack = Vec::new();
        self.push_shadow_clone_work(id, top, &mut stack);
        if deep {
            self.push_clone_work(id, top, &mut stack);
        }
        while let Some((src, dst_parent)) = stack.pop() {
            if !go_on(self, src) {
                break;
            }
            let c = self.clone_one(src);
            self.link(dst_parent, c, None);
            stack.extend(self.next_sibling(src).map(|n| (n, dst_parent)));
            self.push_shadow_clone_work(src, c, &mut stack);
            self.push_clone_work(src, c, &mut stack);
        }
        self.tracking = tracking;
    }

    /// Gives `dst` a copy of the shadow root of `src` if that is clonable, and
    /// queues what is in it.
    fn push_shadow_clone_work(
        &mut self,
        src: NodeId,
        dst: NodeId,
        stack: &mut Vec<(NodeId, NodeId)>,
    ) {
        let Some(root) = self.shadow_root(src) else { return };
        let Some(info) = self.shadow_root_info(root).filter(|i| i.init.clonable) else {
            return;
        };
        let copy = self.new_shadow_root(dst, info.init, info.declarative);
        stack.extend(self.first_child(root).map(|c| (c, copy)));
    }

    /// Queues the children of `src` (and template contents) to be copied
    /// below `dst`.
    fn push_clone_work(&self, src: NodeId, dst: NodeId, stack: &mut Vec<(NodeId, NodeId)>) {
        stack.extend(self.first_child(src).map(|c| (c, dst)));
        if let (Some(from), Some(to)) = (self.template_contents(src), self.template_contents(dst)) {
            stack.extend(self.first_child(from).map(|c| (c, to)));
        }
    }

    /// Copies one node without its children.
    pub(crate) fn clone_one(&mut self, src: NodeId) -> NodeId {
        let n = *self.node(src);
        match n.kind {
            Some(NodeKind::Element) => {
                let copy = self.create_element_ns(n.ns, Atom(n.b));
                if self.unmasked.contains(&src) {
                    self.unmasked.insert(copy);
                }
                let attrs: Vec<(Namespace, Atom, String)> = self
                    .attrs(src)
                    .map(|a| (a.namespace, a.name, a.value.to_owned()))
                    .collect();
                // Where there is one copy there are often many: they share a
                // value from the second on. The parser has its own list.
                let parsing = self.recent.is_some();
                if !parsing {
                    self.recent = self.copied.take().or_else(|| Some(RecentValues::new()));
                }
                let all = attrs.iter().map(|(ns, name, value)| (*ns, *name, &value[..]));
                self.init_attrs(copy, all, |_, name| name);
                if !parsing {
                    self.copied = self.recent.take();
                }
                if let Some(raw) = self.raw_ids.get(&src).cloned() {
                    self.keep_raw_id(copy, raw);
                }
                self.copy_names(None, src, copy);
                if let Some(typed) = self.typed.get(&src).cloned() {
                    self.typed.insert(copy, typed);
                }
                copy
            }
            Some(kind @ (NodeKind::Text | NodeKind::Comment)) => {
                let text = self.text.get(n.span()).to_owned();
                let copy = self.create_chardata(kind, &text);
                self.node_mut(copy).flags |= n.flags & (CDATA | INSTRUCTION);
                if let Some(units) = self.raw_data.get(&src).cloned() {
                    self.raw_data.insert(copy, units);
                }
                if let Some(&target) = self.targets.get(&src) {
                    self.targets.insert(copy, target);
                }
                copy
            }
            Some(NodeKind::Doctype) => {
                let d = self.doctypes.get(&src).cloned().unwrap_or_default();
                self.create_doctype(d)
            }
            Some(NodeKind::Document | NodeKind::DocumentFragment) | None => self.create_fragment(),
        }
    }

    // ----- navigation -----

    /// What the node is; `None` if the id is not alive.
    pub fn kind(&self, id: NodeId) -> Option<NodeKind> {
        self.node(id).kind
    }

    /// Whether the id names a live node.
    pub fn is_alive(&self, id: NodeId) -> bool {
        self.node(id).kind.is_some()
    }

    /// Whether the node is an element.
    pub fn is_element(&self, id: NodeId) -> bool {
        self.node(id).kind == Some(NodeKind::Element)
    }

    /// Whether the node is a text node.
    pub fn is_text(&self, id: NodeId) -> bool {
        self.node(id).kind == Some(NodeKind::Text)
    }

    /// Whether the node is the root element (matches `:root`).
    pub fn is_root_element(&self, id: NodeId) -> bool {
        self.is_element(id) && self.parent(id) == Some(self.root())
    }

    /// The parent node.
    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.node(id).parent
    }

    /// The first child.
    pub fn first_child(&self, id: NodeId) -> Option<NodeId> {
        self.live_node(id).ok()?.first
    }

    /// The last child.
    pub fn last_child(&self, id: NodeId) -> Option<NodeId> {
        self.live_node(id).ok()?.last
    }

    /// The sibling before this node.
    pub fn prev_sibling(&self, id: NodeId) -> Option<NodeId> {
        self.live_node(id).ok()?.prev
    }

    /// The sibling after this node.
    pub fn next_sibling(&self, id: NodeId) -> Option<NodeId> {
        self.live_node(id).ok()?.next
    }

    /// The parent, if it is an element.
    pub fn parent_element(&self, id: NodeId) -> Option<NodeId> {
        self.parent(id).filter(|&p| self.is_element(p))
    }

    /// The nearest element sibling before this node.
    pub fn prev_element_sibling(&self, id: NodeId) -> Option<NodeId> {
        std::iter::successors(self.prev_sibling(id), |&n| self.prev_sibling(n))
            .find(|&n| self.is_element(n))
    }

    /// The nearest element sibling after this node.
    pub fn next_element_sibling(&self, id: NodeId) -> Option<NodeId> {
        std::iter::successors(self.next_sibling(id), |&n| self.next_sibling(n))
            .find(|&n| self.is_element(n))
    }

    /// The first child that is an element.
    pub fn first_element_child(&self, id: NodeId) -> Option<NodeId> {
        self.children(id).find(|&n| self.is_element(n))
    }

    /// The last child that is an element.
    pub fn last_element_child(&self, id: NodeId) -> Option<NodeId> {
        self.children(id).rev().find(|&n| self.is_element(n))
    }

    /// The children, first to last; reversible.
    pub fn children(&self, id: NodeId) -> Children<'_> {
        Children::new(self, id)
    }

    /// The parent, its parent, and so on.
    pub fn ancestors(&self, id: NodeId) -> Ancestors<'_> {
        Ancestors::new(self, id)
    }

    /// Everything below the node in document order, without the node itself.
    /// Does not enter `<template>` contents.
    pub fn descendants(&self, id: NodeId) -> Descendants<'_> {
        Descendants::new(self, id)
    }

    /// 1-based position among element siblings (`:nth-child`), by walking back
    /// over them. To index many elements use [`Document::sibling_indexer`].
    pub fn element_index(&self, id: NodeId) -> usize {
        1 + std::iter::successors(self.prev_element_sibling(id), |&n| {
            self.prev_element_sibling(n)
        })
        .count()
    }

    /// A cache that makes sibling positions O(1) amortised when elements are
    /// visited in document order.
    pub fn sibling_indexer(&self) -> SiblingIndexer<'_> {
        SiblingIndexer::new(self)
    }

    /// Whether `:empty` matches: no element children and no non-empty text.
    pub fn is_empty(&self, id: NodeId) -> bool {
        !self.children(id).any(|c| match self.kind(c) {
            Some(NodeKind::Element) => true,
            Some(NodeKind::Text) => self.node(c).b != 0,
            _ => false,
        })
    }

    // ----- element data -----

    /// Whether a disabled HTML fieldset disables this control, allowing
    /// descendants of its first legend through to the next outer fieldset.
    pub fn disabled_by_fieldset(&self, el: NodeId) -> bool {
        use crate::atoms as a;
        let html = |n| self.tag(n).filter(|_| self.is_html_element(n));
        let disabled = |n| self.attr(n, a::DISABLED).is_some();
        let mut child = el;
        for ancestor in self.ancestors(el) {
            if html(ancestor) == Some(a::FIELDSET) && disabled(ancestor) {
                // Only the first legend exempts its descendants.
                if html(child) != Some(a::LEGEND)
                    || self
                        .children(ancestor)
                        .find(|&n| html(n) == Some(a::LEGEND))
                        != Some(child)
                {
                    return true;
                }
            }
            child = ancestor;
        }
        false
    }

    /// The element's local name.
    pub fn tag(&self, id: NodeId) -> Option<Atom> {
        let n = self.node(id);
        (n.kind == Some(NodeKind::Element)).then_some(Atom(n.b))
    }

    /// The element's local name as a string.
    pub fn tag_name(&self, id: NodeId) -> Option<&str> {
        self.tag(id).map(|t| self.atom_str(t))
    }

    /// The element's namespace.
    pub fn namespace(&self, id: NodeId) -> Option<Namespace> {
        let n = self.node(id);
        (n.kind == Some(NodeKind::Element)).then_some(n.ns)
    }

    /// Whether this is an element in the HTML namespace.
    pub fn is_html_element(&self, id: NodeId) -> bool {
        self.namespace(id) == Some(Namespace::Html)
    }

    /// Creates a detached element by namespace URL and qualified name, as
    /// `createElementNS` does. Namespaces other than those of [`Namespace`]
    /// are kept, too: [`Document::namespace`] is [`Namespace::None`] for them
    /// and [`Document::namespace_uri`] has the URL. An empty `uri` stands for
    /// no namespace. Names are not checked.
    pub fn create_element_qualified(&mut self, uri: &str, qualified: &str) -> NodeId {
        let uri = self.intern_uri(uri);
        self.create_element_in(uri, qualified)
    }

    pub(crate) fn intern_uri(&mut self, uri: &str) -> Uri {
        match Namespace::from_url(uri) {
            Some(known) => Uri::known(known),
            None => Uri { known: None, atom: self.intern(uri) },
        }
    }

    /// [`Document::create_element_qualified`] without looking at the URL.
    pub(crate) fn create_element_in(&mut self, uri: Uri, qualified: &str) -> NodeId {
        let (prefix, local) = qualified.split_once(':').unwrap_or(("", qualified));
        let local = self.intern(local);
        let id = self.create_element_ns(uri.known.unwrap_or_default(), local);
        if uri.known.is_none() || !prefix.is_empty() {
            let uri = uri.atom;
            let prefix = self.intern(prefix);
            self.names.insert((id, Atom::EMPTY), RareName { prefix, uri });
            self.node_mut(id).flags |= NAMED;
        }
        id
    }

    /// Whether the element may have attributes in [`Namespace::Other`].
    #[inline]
    pub fn has_rare_names(&self, id: NodeId) -> bool {
        self.node(id).flags & NAMED != 0
    }

    fn rare_name(&self, id: NodeId, attribute: Atom) -> Option<RareName> {
        if self.node(id).flags & NAMED == 0 {
            return None;
        }
        self.names.get(&(id, attribute)).copied()
    }

    /// `element.namespaceURI`; `None` for no namespace and other kinds of
    /// nodes.
    pub fn namespace_uri(&self, id: NodeId) -> Option<&str> {
        match self.namespace(id)? {
            Namespace::None => {
                let uri = self.rare_name(id, Atom::EMPTY)?.uri;
                Some(self.atom_str(uri)).filter(|u| !u.is_empty())
            }
            known => Some(known.url()),
        }
    }

    /// `element.prefix`
    pub fn prefix(&self, id: NodeId) -> Option<&str> {
        let prefix = self.rare_name(id, Atom::EMPTY)?.prefix;
        Some(self.atom_str(prefix)).filter(|p| !p.is_empty())
    }

    /// Sets an attribute by namespace URL and qualified name, as
    /// `setAttributeNS` does. Those of [`Namespace`] are stored with their
    /// local name, like [`Document::set_attr_ns`] does. Others are in
    /// [`Namespace::Other`] and have the qualified name as their name;
    /// [`Document::attr_namespace_uri`] has the URL. [`Document::attr`] does
    /// not find them: they mean nothing to anybody but script. An empty `uri`
    /// stands for no namespace.
    pub fn set_attr_qualified(
        &mut self,
        id: NodeId,
        uri: &str,
        qualified: &str,
        value: &str,
    ) -> Result<(), DomError> {
        let local = qualified.split_once(':').map_or(qualified, |(_, l)| l);
        match Namespace::from_url(uri) {
            Some(Namespace::None) => {
                let name = self.intern(qualified);
                self.set_attr_ns(id, Namespace::None, name, value)
            }
            Some(known) => {
                let name = self.intern(local);
                self.set_attr_ns(id, known, name, value)?;
                if matches!(known, Namespace::Html | Namespace::Svg | Namespace::MathMl) {
                    // The parser gives no attribute such a namespace.
                    self.node_mut(id).flags |= NAMED;
                }
                Ok(())
            }
            None => {
                let uri = self.intern(uri);
                steps::add(self.attrs(id).len());
                // One that is there keeps its prefix.
                let old = self.attrs(id).find(|a| {
                    let name = self.atom_str(a.name);
                    a.namespace == Namespace::Other
                        && name.split_once(':').map_or(name, |n| n.1) == local
                        && self.rare_name(id, a.name).is_some_and(|n| n.uri == uri)
                });
                let old = old.map(|a| a.name);
                let name = old.unwrap_or_else(|| self.intern(qualified));
                self.set_attr_ns(id, Namespace::Other, name, value)?;
                self.names.insert((id, name), RareName { prefix: Atom::EMPTY, uri });
                self.node_mut(id).flags |= NAMED;
                Ok(())
            }
        }
    }

    /// Sets the attributes of a new element, given with namespace, qualified and
    /// local name, like one call of [`Document::set_attr_qualified`] for each.
    /// Those make as many steps as there are attributes, every time. No two may
    /// have the same qualified name, or namespace and local name.
    pub(crate) fn init_attrs_qualified<'a>(
        &mut self,
        id: NodeId,
        attrs: impl ExactSizeIterator<Item = (Uri, &'a str, &'a str, &'a str)>,
    ) {
        let attrs = attrs.map(|(uri, qualified, local, value)| {
            let name = if uri.known.is_some() { local } else { qualified };
            (uri.known.unwrap_or(Namespace::Other), (uri, name), value)
        });
        self.init_attrs(id, attrs, |doc, (uri, name)| {
            let name = doc.intern(name);
            if uri.known.is_none() {
                doc.names.insert((id, name), RareName { prefix: Atom::EMPTY, uri: uri.atom });
                doc.node_mut(id).flags |= NAMED;
            }
            name
        });
    }

    /// The namespace URL of an attribute, given as [`Document::attrs`] has it;
    /// `None` for no namespace.
    pub fn attr_namespace_uri(&self, id: NodeId, namespace: Namespace, name: Atom) -> Option<&str> {
        match namespace {
            Namespace::None => None,
            Namespace::Other => self.rare_name(id, name).map(|n| self.atom_str(n.uri)),
            known => Some(known.url()),
        }
    }

    /// Gives `to` the prefixes and unusual namespaces of `from`, a node of this
    /// document or of `other`. That comes with the names that were looked up so
    /// far, because the URL of a namespace may be long and used often.
    pub(crate) fn copy_names(
        &mut self,
        other: Option<(&Document, &mut HashMap<Atom, Atom>)>,
        from: NodeId,
        to: NodeId,
    ) {
        let source = other.as_ref().map_or(&*self, |o| o.0);
        if source.node(from).flags & NAMED == 0 {
            return;
        }
        let names = std::iter::once(Atom::EMPTY).chain(source.attrs(from).map(|a| a.name));
        let mut found: Vec<[Atom; 3]> = names
            .filter_map(|n| {
                let rare = source.names.get(&(from, n))?;
                Some([n, rare.prefix, rare.uri])
            })
            .collect();
        if let Some((source, known)) = other {
            for a in found.iter_mut().flatten() {
                *a = *known.entry(*a).or_insert_with(|| self.intern(source.atom_str(*a)));
            }
        }
        for [name, prefix, uri] in found {
            self.names.insert((to, name), RareName { prefix, uri });
        }
        self.node_mut(to).flags |= NAMED;
    }

    fn element(&self, id: NodeId) -> ElementData {
        let n = self.node(id);
        if n.kind == Some(NodeKind::Element) {
            self.elements[n.a as usize]
        } else {
            ElementData::default()
        }
    }

    fn slots(&self, id: NodeId) -> &[AttrSlot] {
        let e = self.element(id);
        self.attrs.get(e.attrs, e.attrs_len)
    }

    fn value(&self, slot: AttrSlot) -> &str {
        match slot.address() {
            Some(at) => self.values.get(at),
            None => self.atom_str(Atom(slot.value & !ATOM_VALUE)),
        }
    }

    /// The value of an attribute without a namespace.
    pub fn attr(&self, id: NodeId, name: Atom) -> Option<&str> {
        self.attr_ns(id, Namespace::None, name)
    }

    /// The value of an attribute in a namespace.
    pub fn attr_ns(&self, id: NodeId, namespace: Namespace, name: Atom) -> Option<&str> {
        let key = AttrSlot::key(namespace, name);
        self.slots(id)
            .iter()
            .find(|s| s.name == key)
            .map(|&s| self.value(s))
    }

    /// The value of an attribute without a namespace, by name. Case-sensitive;
    /// HTML attribute names are stored lowercase.
    pub fn attr_by_name(&self, id: NodeId, name: &str) -> Option<&str> {
        self.attr(id, self.peek_atom(name)?)
    }

    /// Whether setCustomValidity supplied a nonempty message.
    pub fn has_custom_error(&self, id: NodeId) -> bool {
        self.custom_errors.contains(&id)
    }

    /// Keep the message in script and invalidate selectors only on transitions.
    pub fn set_custom_error(&mut self, id: NodeId, on: bool) {
        let changed = if on { self.custom_errors.insert(id) } else { self.custom_errors.remove(&id) };
        if changed {
            self.log(MutationKind::AttributeChanged, id, None, atoms::VALUE);
        }
    }

    /// What is in an `<input>`: what the user or script has put there, else what the markup
    /// says. The first is a state of its own as the HTML standard has it: attribute selectors
    /// and the serializer see only the default, in the attribute `value`.
    pub fn current_value(&self, id: NodeId) -> Option<&str> {
        self.typed_value(id).or_else(|| self.attr(id, atoms::VALUE))
    }

    /// The same, but `None` if nobody has changed it.
    pub fn typed_value(&self, id: NodeId) -> Option<&str> {
        self.typed.get(&id).map(|v| &**v)
    }

    /// How the value of an `<input>` and its attribute `value` go together, which depends on
    /// its type. `None` for anything else.
    pub fn value_mode(&self, id: NodeId) -> Option<ValueMode> {
        if self.tag(id) != Some(atoms::INPUT) || !self.is_html_element(id) {
            return None;
        }
        let kind = self.attr(id, atoms::TYPE).unwrap_or("");
        let is = |names: &[&str]| names.iter().any(|n| kind.eq_ignore_ascii_case(n));
        Some(if is(&["hidden", "submit", "image", "reset", "button"]) {
            ValueMode::Default
        } else if is(&["checkbox", "radio"]) {
            ValueMode::DefaultOn
        } else if is(&["file"]) {
            ValueMode::Filename
        } else {
            ValueMode::Value
        })
    }

    /// The current textarea text, falling back to direct text children while clean.
    pub fn textarea_value(&self, id: NodeId) -> String {
        self.typed_value(id).map_or_else(
            || self.children(id).filter_map(|n| self.text(n)).collect(),
            str::to_owned,
        )
    }

    /// Whether a `<select>` that drops down shows nothing as long as no option is marked, as
    /// after `selectedIndex = -1`. Otherwise that is its first one.
    pub fn shows_no_option(&self, select: NodeId) -> bool {
        self.tag(select) == Some(atoms::SELECT) && self.typed.contains_key(&select)
    }

    /// Puts something into an input or textarea; for a `<select>` see [`Self::shows_no_option`]. With `None` the default counts again, as after a reset.
    /// Logged as a change of the attribute `value`, since the same depends on both.
    pub fn set_typed_value(&mut self, id: NodeId, value: Option<&str>) -> Result<(), DomError> {
        let takes = matches!(self.tag(id), Some(atoms::INPUT | atoms::TEXTAREA | atoms::SELECT));
        if !takes || !self.is_html_element(id) {
            return Err(DomError::WrongKind);
        }
        match value {
            Some(v) => self.typed.insert(id, v.into()),
            None => self.typed.remove(&id),
        };
        self.log(MutationKind::AttributeChanged, id, None, atoms::VALUE);
        Ok(())
    }

    /// Whether an element is an `<input type=password>` or has been one since it was made,
    /// also if the page shows the password by giving it another type.
    pub fn holds_password(&self, id: NodeId) -> bool {
        self.unmasked.contains(&id) || self.is_masked(id)
    }

    /// Whether it is one now.
    fn is_masked(&self, id: NodeId) -> bool {
        self.tag(id) == Some(atoms::INPUT)
            && self.is_html_element(id)
            && self.attr(id, atoms::TYPE).is_some_and(|t| t.trim().eq_ignore_ascii_case("password"))
    }

    /// Before the type of an element changes.
    fn note_type(&mut self, id: NodeId, key: u32) {
        if key == AttrSlot::key(Namespace::None, atoms::TYPE) && self.is_masked(id) {
            self.unmasked.insert(id);
        }
    }

    /// Copies it from an element of another document, and whether it holds a password.
    pub(crate) fn copy_typed(&mut self, from: &Document, src: NodeId, copy: NodeId) {
        if from.unmasked.contains(&src) {
            self.unmasked.insert(copy);
        }
        if let Some(typed) = from.typed.get(&src) {
            self.typed.insert(copy, typed.clone());
        }
    }

    /// All attributes in source order, including `id` and `class`.
    pub fn attrs(&self, id: NodeId) -> impl ExactSizeIterator<Item = AttrRef<'_>> + '_ {
        self.slots(id).iter().map(|&s| AttrRef {
            name: Atom(s.name & NAME_MASK),
            namespace: Namespace::ALL[(s.name >> 29) as usize % Namespace::ALL.len()],
            value: self.value(s),
        })
    }

    /// The original UTF-16 ID when it contains an unpaired surrogate.
    pub fn raw_id(&self, id: NodeId) -> Option<&[u16]> {
        self.raw_ids.get(&id).map(Vec::as_slice)
    }

    /// Set a DOMString ID without making lone surrogates match CSS U+FFFD.
    pub fn set_id_units(&mut self, id: NodeId, units: Vec<u16>) -> Result<(), DomError> {
        let value = String::from_utf16_lossy(&units);
        self.set_attr_ns(id, Namespace::None, atoms::ID, &value)?;
        if self.attr(id, atoms::ID) == Some(&value) && !value.encode_utf16().eq(units.iter().copied()) {
            self.keep_raw_id(id, units);
        }
        Ok(())
    }

    fn keep_raw_id(&mut self, id: NodeId, units: Vec<u16>) {
        let slot = self.node(id).a as usize;
        self.elements[slot].id = Atom::EMPTY;
        self.raw_ids.insert(id, units);
    }

    /// The element's scalar id. None if absent, empty or represented by raw_id.
    pub fn id(&self, id: NodeId) -> Option<Atom> {
        Some(self.element(id).id).filter(|&a| a != Atom::EMPTY)
    }

    /// The element's classes, in order and without duplicates.
    pub fn classes(&self, id: NodeId) -> &[Atom] {
        let e = self.element(id);
        self.classes.get(e.classes, e.classes_len)
    }

    /// The text of the element's classes, in order and without duplicates: from
    /// the attribute, so it is complete even if [`Document::classes`] is not
    /// because the document has 4 GB of names. O(length of the attribute). For
    /// who writes the attribute again.
    pub fn class_names(&self, id: NodeId) -> Vec<&str> {
        let all = self.attr(id, atoms::CLASS).unwrap_or("").split_ascii_whitespace();
        let mut seen = HashSet::new();
        all.filter(|&c| seen.insert(c)).collect()
    }

    /// Whether the element has the class (case-sensitive).
    pub fn has_class(&self, id: NodeId, class: Atom) -> bool {
        self.classes(id).contains(&class)
    }

    /// Whether the element has the class, ignoring ASCII case. Use this in
    /// [`QuirksMode::Quirks`].
    pub fn has_class_ignore_case(&self, id: NodeId, class: &str) -> bool {
        self.classes(id)
            .iter()
            .any(|&c| self.atom_str(c).eq_ignore_ascii_case(class))
    }

    /// The fragment holding a `<template>` element's contents.
    pub fn template_contents(&self, id: NodeId) -> Option<NodeId> {
        if self.node(id).flags & TEMPLATE == 0 {
            return None;
        }
        self.templates.get(&id).copied()
    }

    /// The `<template>` element that owns this contents fragment.
    pub fn template_host(&self, fragment: NodeId) -> Option<NodeId> {
        let n = self.node(fragment);
        if n.kind != Some(NodeKind::DocumentFragment) {
            return None;
        }
        // 0 for a shadow root.
        NonZeroU32::new(n.a).map(NodeId)
    }

    /// The data of a doctype node.
    pub fn doctype(&self, id: NodeId) -> Option<&Doctype> {
        self.doctypes.get(&id)
    }

    // ----- text -----

    /// The data of a text or comment node; `None` for other kinds.
    pub fn text(&self, id: NodeId) -> Option<&str> {
        let n = self.node(id);
        n.is_chardata().then(|| self.text.get(n.span()))
    }

    /// The text of the node and all text nodes below it, concatenated.
    pub fn text_content(&self, id: NodeId) -> String {
        if let Some(t) = self.text(id) {
            return t.to_owned();
        }
        let mut out = String::new();
        for n in self.descendants(id).filter(|&n| self.is_text(n)) {
            out.push_str(self.text.get(self.node(n).span()));
        }
        out
    }

    /// Replaces the data of a text or comment node.
    ///
    /// Boundary points in it go to its start; [`Document::replace_data`]
    /// changes a part and keeps the others.
    pub fn set_text(&mut self, id: NodeId, text: &str) -> Result<(), DomError> {
        self.put_text(id, text)?;
        if self.node(id).flags & MAY_POINT != 0 {
            self.live_replace(id, 0, usize::MAX, 0);
        }
        Ok(())
    }

    /// `set_text` without moving points.
    pub(crate) fn put_text(&mut self, id: NodeId, text: &str) -> Result<(), DomError> {
        self.release_text(id)?;
        let span = self.text.push(text);
        let n = self.node_mut(id);
        (n.a, n.b) = (span.off, span.len);
        self.compact_text_if_worthwhile();
        self.log(MutationKind::TextChanged, id, None, Atom::EMPTY);
        Ok(())
    }

    /// Appends to the data of a text or comment node in amortised
    /// O(`text.len()`).
    pub fn append_text(&mut self, id: NodeId, text: &str) -> Result<(), DomError> {
        let n = *self.live_node(id)?;
        if !n.is_chardata() {
            return Err(DomError::WrongKind);
        }
        if let Some(units) = self.raw_data.get_mut(&id) {
            units.extend(text.encode_utf16());
        }
        let (span, padded) = self.text.append(n.span(), n.flags & PADDED != 0, text);
        let n = self.node_mut(id);
        (n.a, n.b) = (span.off, span.len);
        n.flags = if padded {
            n.flags | PADDED
        } else {
            n.flags & !PADDED
        };
        self.compact_text_if_worthwhile();
        self.log(MutationKind::TextChanged, id, None, Atom::EMPTY);
        Ok(())
    }

    fn release_text(&mut self, id: NodeId) -> Result<(), DomError> {
        let n = *self.live_node(id)?;
        if !n.is_chardata() {
            return Err(DomError::WrongKind);
        }
        self.raw_data.remove(&id);
        self.text.release(n.span(), n.flags & PADDED != 0);
        let n = self.node_mut(id);
        (n.a, n.b) = (0, 0);
        n.flags &= !PADDED;
        Ok(())
    }

    fn compact_text_if_worthwhile(&mut self) {
        if self.text.wants_compaction(self.nodes.len()) {
            self.compact_text();
        }
    }

    fn compact_text(&mut self) {
        let mut packed = StrArena::with_capacity(self.text.live());
        for n in self.nodes.iter_mut().filter(|n| n.is_chardata()) {
            let span = packed.push(self.text.get(n.span()));
            (n.a, n.b) = (span.off, span.len);
            n.flags &= !PADDED;
        }
        self.text = packed;
    }

    fn compact_values_if_worthwhile(&mut self) {
        if self.values.wants_compaction(self.elements.len()) {
            self.compact_values();
        }
    }

    fn compact_values(&mut self) {
        let mut packed = ValueArena::with_capacity(self.values.live());
        // Freed element slots are reset to zero attributes, so this visits
        // each live attribute once.
        for e in self.elements.iter() {
            for slot in self.attrs.get_mut(e.attrs, e.attrs_len) {
                if let Some(at) = slot.address() {
                    // Fits, because it did before.
                    slot.value = packed
                        .push(self.values.get(at))
                        .unwrap_or(Atom::EMPTY.0 | ATOM_VALUE);
                }
            }
        }
        self.values = packed;
    }

    // ----- attribute mutation -----

    fn intern_lower(&mut self, s: &str) -> Atom {
        if s.bytes().any(|b| b.is_ascii_uppercase()) {
            self.interner.intern(&s.to_ascii_lowercase())
        } else {
            self.interner.intern(s)
        }
    }

    /// Sets an attribute without a namespace. On HTML elements the name is
    /// ASCII-lowercased. An element holds at most 65535 attributes and 65535
    /// classes; more are ignored.
    pub fn set_attr(&mut self, id: NodeId, name: &str, value: &str) -> Result<(), DomError> {
        let name = if self.is_html_element(id) {
            self.intern_lower(name)
        } else {
            self.intern(name)
        };
        self.set_attr_ns(id, Namespace::None, name, value)
    }

    /// Sets an attribute by namespace and exact local name.
    pub fn set_attr_ns(
        &mut self,
        id: NodeId,
        namespace: Namespace,
        name: Atom,
        value: &str,
    ) -> Result<(), DomError> {
        self.put_attr(id, namespace, name, value)?;
        self.log(MutationKind::AttributeChanged, id, None, name);
        Ok(())
    }

    /// `set_attr_ns` without logging.
    pub(crate) fn put_attr(
        &mut self,
        id: NodeId,
        namespace: Namespace,
        name: Atom,
        value: &str,
    ) -> Result<(), DomError> {
        self.sweep_names_if_worthwhile();
        let e = self.element_slot(id)?;
        steps::add(self.elements[e].attrs_len as usize);
        let key = AttrSlot::key(namespace, name);
        self.note_type(id, key);
        let noted = self.shadow.is_some()
            && [atoms::SLOT.0, atoms::NAME.0].contains(&key)
            && self.attr(id, name).unwrap_or("") != value;
        if noted {
            self.note_attr(id, name);
        }
        if key == atoms::ID.0 {
            self.raw_ids.remove(&id);
        }
        let slot = self.store_attr(e, key, value);
        let data = self.elements[e];
        let slots = self.attrs.get_mut(data.attrs, data.attrs_len);
        if let Some(old) = slots.iter_mut().find(|s| s.name == key) {
            let old = std::mem::replace(old, slot);
            self.release_value(old);
        } else if data.attrs_len < u16::MAX {
            self.elements[e].attrs = self.attrs.push(data.attrs, data.attrs_len, slot);
            self.elements[e].attrs_len += 1;
        } else {
            self.release_value(slot);
        }
        self.compact_values_if_worthwhile();
        if noted {
            self.note_attr(id, name);
        }
        Ok(())
    }

    /// Sets the attributes of a new element in one step, so the attribute
    /// block is allocated once at its exact size. Names must be distinct;
    /// `name_of` turns the parser's names into atoms.
    pub(crate) fn init_attrs<'a, N>(
        &mut self,
        id: NodeId,
        attrs: impl ExactSizeIterator<Item = (Namespace, N, &'a str)>,
        mut name_of: impl FnMut(&mut Document, N) -> Atom,
    ) {
        let len = attrs.len().min(u16::MAX as usize);
        if len == 0 {
            return;
        }
        let Ok(e) = self.element_slot(id) else { return };
        let start = self.attrs.alloc(len);
        for (i, (ns, name, value)) in attrs.take(len).enumerate() {
            let name = name_of(self, name);
            let slot = self.store_attr(e, AttrSlot::key(ns, name), value);
            self.attrs.get_mut(start, len as u16)[i] = slot;
        }
        self.elements[e].attrs = start;
        self.elements[e].attrs_len = len as u16;
    }

    /// Removes an attribute without a namespace, with the same name rules as
    /// [`Document::set_attr`]. Returns whether it existed.
    pub fn remove_attr(&mut self, id: NodeId, name: &str) -> Result<bool, DomError> {
        let name = if self.is_html_element(id) {
            self.peek_atom(&name.to_ascii_lowercase())
        } else {
            self.peek_atom(name)
        };
        match name {
            Some(name) => self.remove_attr_ns(id, Namespace::None, name),
            None => self.live_node(id).map(|_| false),
        }
    }

    /// Removes an attribute by namespace and exact local name. Returns whether
    /// it existed.
    pub fn remove_attr_ns(
        &mut self,
        id: NodeId,
        namespace: Namespace,
        name: Atom,
    ) -> Result<bool, DomError> {
        let n = *self.live_node(id)?;
        if n.kind != Some(NodeKind::Element) {
            return Err(DomError::WrongKind);
        }
        let key = AttrSlot::key(namespace, name);
        let Some(index) = self.slots(id).iter().position(|s| s.name == key) else {
            return Ok(false);
        };
        self.note_type(id, key);
        let e = n.a as usize;
        let data = self.elements[e];
        let old = self.slots(id)[index];
        if namespace == Namespace::Other {
            self.names.remove(&(id, name));
        }
        let noted = self.shadow.is_some()
            && [atoms::SLOT.0, atoms::NAME.0].contains(&key)
            && !self.value(old).is_empty();
        if noted {
            self.note_attr(id, name);
        }
        self.elements[e].attrs = self.attrs.remove(data.attrs, data.attrs_len, index);
        self.elements[e].attrs_len -= 1;
        if key == AttrSlot::key(Namespace::None, atoms::ID) {
            self.raw_ids.remove(&id);
            self.elements[e].id = Atom::EMPTY;
        } else if key == AttrSlot::key(Namespace::None, atoms::CLASS) {
            self.replace_classes(e, &[]);
        }
        self.release_value(old);
        self.compact_values_if_worthwhile();
        if noted {
            self.note_attr(id, name);
        }
        self.log(MutationKind::AttributeChanged, id, None, name);
        Ok(true)
    }

    /// The element's index in `elements`, created on first use.
    fn element_slot(&mut self, id: NodeId) -> Result<usize, DomError> {
        let n = *self.live_node(id)?;
        if n.kind != Some(NodeKind::Element) {
            return Err(DomError::WrongKind);
        }
        if n.a != 0 {
            return Ok(n.a as usize);
        }
        let slot = self.free_elements.pop().unwrap_or_else(|| {
            self.elements.push(ElementData::default());
            (self.elements.len() - 1) as u32
        });
        self.node_mut(id).a = slot;
        Ok(slot as usize)
    }

    /// Stores a value and updates the parsed id or class list.
    fn store_attr(&mut self, e: usize, key: u32, value: &str) -> AttrSlot {
        if key == AttrSlot::key(Namespace::None, atoms::ID) {
            // Without an atom, at 4 GB, it is only a value like others.
            let id = self.interner.intern_value(value);
            self.elements[e].id = id;
            if id != Atom::EMPTY {
                return AttrSlot::atom(key, id);
            }
        } else if key == AttrSlot::key(Namespace::None, atoms::CLASS) {
            self.set_classes(e, value);
        }
        if value.is_empty() {
            return AttrSlot::atom(key, Atom::EMPTY);
        }
        let mut hash = 0;
        if value.len() <= SHARE_LIMIT {
            hash = Interner::hash(value);
            if let Some(a) = self.interner.lookup_hashed(value, hash) {
                return AttrSlot::atom(key, a);
            }
            if let Some(recent) = &self.recent {
                let (seen, at) = recent.0[hash as usize % RecentValues::SIZE];
                if seen == (hash >> 32) as u32 && self.values.get(at) == value {
                    let a = self.interner.intern_value(value);
                    if a != Atom::EMPTY {
                        return AttrSlot::atom(key, a);
                    }
                }
            }
        }
        // Only a document with 2 GB of attribute values loses some.
        let Some(at) = self.values.push(value) else {
            return AttrSlot::atom(key, Atom::EMPTY);
        };
        if value.len() <= SHARE_LIMIT {
            if let Some(recent) = &mut self.recent {
                recent.0[hash as usize % RecentValues::SIZE] = ((hash >> 32) as u32, at);
            }
        }
        AttrSlot {
            name: key,
            value: at,
        }
    }

    /// Turns the sharing of repeated attribute values on or off; see
    /// [`RecentValues`].
    pub(crate) fn share_repeated_values(&mut self, on: bool) {
        self.recent = on.then(RecentValues::new);
    }

    fn release_value(&mut self, slot: AttrSlot) {
        if let Some(at) = slot.address() {
            self.values.release(at);
        }
    }

    fn set_classes(&mut self, e: usize, value: &str) {
        // Ordinary lists fit on the stack, and a linear check for duplicates
        // is cheapest for them; long ones switch to a set so that hostile
        // input stays linear.
        const SHORT: usize = 16;
        // Units of work for a class: to look it up, and with the set. Two bytes
        // of markup can be a class, so more would cut long lists that come once.
        const CLASS_WORK: u64 = 10;
        const CLASS_IN_SET_WORK: u64 = 40;
        let mut short = [Atom::EMPTY; SHORT];
        let mut n = 0;
        let mut tokens = value.split_ascii_whitespace();
        for token in &mut tokens {
            self.class_work += CLASS_WORK;
            let c = self.interner.intern_value(token);
            if c == Atom::EMPTY || short[..n].contains(&c) {
                continue;
            }
            if n == SHORT {
                let mut list = short.to_vec();
                let mut seen: HashSet<Atom> = list.iter().copied().collect();
                seen.insert(c);
                list.push(c);
                for token in tokens {
                    self.class_work += CLASS_IN_SET_WORK;
                    let c = self.interner.intern_value(token);
                    if c != Atom::EMPTY && seen.insert(c) && list.len() < u16::MAX as usize {
                        list.push(c);
                    }
                }
                self.replace_classes(e, &list);
                return;
            }
            short[n] = c;
            n += 1;
        }
        self.replace_classes(e, &short[..n]);
    }

    fn replace_classes(&mut self, e: usize, list: &[Atom]) {
        let old = self.elements[e];
        self.classes.release(old.classes, old.classes_len);
        self.elements[e].classes = self.classes.insert(list);
        self.elements[e].classes_len = list.len() as u16;
    }

    pub(crate) fn mark_integration_point(&mut self, id: NodeId) {
        self.node_mut(id).flags |= INTEGRATION_POINT;
    }

    pub(crate) fn is_integration_point(&self, id: NodeId) -> bool {
        self.node(id).flags & INTEGRATION_POINT != 0
    }

    // ----- tree mutation -----

    /// Appends a node as the last child, moving it from its current parent if
    /// it has one. Appending a fragment appends its children instead.
    ///
    /// O(1) for a node without children, plus O(depth of `parent`) for the
    /// cycle check when it has some.
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) -> Result<(), DomError> {
        self.insert_before(parent, child, None)
    }

    /// Inserts a node before `reference`, a child of `parent`, or at the end
    /// if `reference` is `None`. Same rules and cost as
    /// [`Document::append_child`].
    pub fn insert_before(
        &mut self,
        parent: NodeId,
        child: NodeId,
        reference: Option<NodeId>,
    ) -> Result<(), DomError> {
        self.live_node(parent)?;
        let node = *self.live_node(child)?;
        if let Some(r) = reference {
            self.live_node(r)?;
            if self.parent(r) != Some(parent) {
                return Err(DomError::NotAChild);
            }
        }
        self.check_insertion(parent, child)?;
        if node.kind == Some(NodeKind::DocumentFragment) {
            while let Some(c) = self.first_child(child) {
                self.unlink(c);
                self.link(parent, c, reference);
                self.log(MutationKind::ChildInserted, parent, Some(c), Atom::EMPTY);
            }
            return Ok(());
        }
        if reference == Some(child) {
            return Ok(());
        }
        self.log_removal(child);
        self.unlink(child);
        self.link(parent, child, reference);
        self.log(MutationKind::ChildInserted, parent, Some(child), Atom::EMPTY);
        Ok(())
    }

    /// Whether the kinds allow inserting `child`, or what is in it, into
    /// `parent`, and no cycle arises.
    pub(crate) fn check_insertion(&self, parent: NodeId, child: NodeId) -> Result<(), DomError> {
        let parent_kind = self.live_node(parent)?.kind;
        let kind = self.live_node(child)?.kind;
        let allowed = if kind == Some(NodeKind::DocumentFragment) {
            self.children(child)
                .all(|c| Self::may_contain(parent_kind, self.kind(c)))
        } else {
            Self::may_contain(parent_kind, kind)
        };
        if !allowed || self.contains_inclusive(child, parent) {
            return Err(DomError::Hierarchy);
        }
        Ok(())
    }

    fn may_contain(parent: Option<NodeKind>, child: Option<NodeKind>) -> bool {
        use NodeKind::*;
        matches!(
            (parent, child),
            (Some(Document), Some(Element | Comment | Doctype))
                | (
                    Some(Element | DocumentFragment),
                    Some(Element | Comment | Text)
                )
        )
    }

    /// Whether `node` is `root` or below it, counting template contents as
    /// being below their `<template>` and shadow trees as below their host.
    pub(crate) fn contains_inclusive(&self, root: NodeId, node: NodeId) -> bool {
        if root == node {
            return true;
        }
        let r = self.node(root);
        if r.first.is_none() {
            if r.flags & (TEMPLATE | HOST) == 0 {
                return false;
            }
            // Nothing is in what it holds either, as with each new
            // `<template>`: no need to walk up from `node`.
            let held = [self.template_contents(root), self.shadow_root(root)];
            if held.iter().flatten().all(|&f| self.node(f).first.is_none()) {
                return held.contains(&Some(node));
            }
        }
        let up = |&n: &NodeId| {
            let host = || self.template_host(n).or_else(|| self.shadow_host(n));
            self.parent(n).or_else(host)
        };
        std::iter::successors(up(&node), up).any(|n| n == root)
    }

    /// Links a detached node. No checks: callers guarantee that `child` is
    /// detached, `reference` is a child of `parent`, and no cycle arises.
    pub(crate) fn link(&mut self, parent: NodeId, child: NodeId, reference: Option<NodeId>) {
        if let Some(r) = reference {
            if self.node(parent).flags & MAY_POINT != 0 {
                self.live_insert(parent, child, r);
            }
        }
        let prev = match reference {
            Some(r) => self.node_mut(r).prev.replace(child),
            None => self.node_mut(parent).last.replace(child),
        };
        match prev {
            Some(p) => self.node_mut(p).next = Some(child),
            None => self.node_mut(parent).first = Some(child),
        }
        let c = self.node_mut(child);
        (c.parent, c.prev, c.next) = (Some(parent), prev, reference);
        let flags = c.flags;
        if flags & MAY_SLOT != 0 {
            self.mark_may_slot(parent);
        }
        if flags & MAY_POINT != 0 {
            self.mark_may_point(parent);
        }
        if self.shadow.is_some() {
            self.note_child(parent, child);
        }
    }

    /// Takes a node out of its parent's child list, if it has a parent.
    pub(crate) fn unlink(&mut self, id: NodeId) {
        let n = *self.node(id);
        let Some(parent) = n.parent else { return };
        if self.node(parent).flags & MAY_POINT != 0 {
            self.live_remove(parent, id);
        }
        if self.shadow.is_some() {
            self.note_child(parent, id);
        }
        match n.prev {
            Some(p) => self.node_mut(p).next = n.next,
            None => self.node_mut(parent).first = n.next,
        }
        match n.next {
            Some(x) => self.node_mut(x).prev = n.prev,
            None => self.node_mut(parent).last = n.prev,
        }
        let c = self.node_mut(id);
        (c.parent, c.prev, c.next) = (None, None, None);
    }

    /// Takes a node out of the tree but keeps it and its subtree alive, so it
    /// can be inserted again. O(1).
    pub fn detach(&mut self, id: NodeId) -> Result<(), DomError> {
        self.live_node(id)?;
        self.log_removal(id);
        self.unlink(id);
        Ok(())
    }

    /// Takes a node out of the tree and frees it with its whole subtree,
    /// including template contents and shadow trees. Their ids become invalid
    /// and may be reused by later creations. O(size of the subtree).
    ///
    /// The document node, template contents fragments and shadow roots cannot
    /// be removed.
    pub fn remove(&mut self, id: NodeId) -> Result<(), DomError> {
        self.live_node(id)?;
        if id == self.root() || self.template_host(id).is_some() || self.is_shadow_root(id) {
            return Err(DomError::Hierarchy);
        }
        self.log_removal(id);
        self.unlink(id);
        let mut roots = vec![id];
        while let Some(root) = roots.pop() {
            // Post-order walk without recursion: go down to a leaf, free it,
            // continue with its next sibling or its parent.
            let mut cur = root;
            loop {
                while let Some(c) = self.node(cur).first {
                    cur = c;
                }
                let n = *self.node(cur);
                if n.flags & TEMPLATE != 0 {
                    roots.extend(self.templates.remove(&cur));
                }
                roots.extend(self.shadow_root(cur));
                self.free_node(cur);
                if cur == root {
                    break;
                }
                match (n.next, n.parent) {
                    (Some(next), _) => cur = next,
                    (None, Some(parent)) => {
                        self.node_mut(parent).first = None;
                        cur = parent;
                    }
                    (None, None) => break,
                }
            }
        }
        self.compact_text_if_worthwhile();
        self.compact_values_if_worthwhile();
        Ok(())
    }

    fn free_node(&mut self, id: NodeId) {
        let n = *self.node(id);
        if n.flags & NAMED != 0 {
            self.forget_rare_names(id);
        }
        if !self.typed.is_empty() {
            self.typed.remove(&id);
        }
        self.custom_errors.remove(&id);
        if !self.unmasked.is_empty() {
            self.unmasked.remove(&id);
        }
        match n.kind {
            None => return,
            Some(NodeKind::Text | NodeKind::Comment) => {
                self.raw_data.remove(&id);
                self.text.release(n.span(), n.flags & PADDED != 0);
                if n.flags & INSTRUCTION != 0 {
                    self.targets.remove(&id);
                }
            }
            Some(NodeKind::Doctype) => {
                self.doctypes.remove(&id);
            }
            Some(NodeKind::Element) if n.a != 0 => {
                self.raw_ids.remove(&id);
                let e = std::mem::take(&mut self.elements[n.a as usize]);
                for i in (0..e.attrs_len as usize).rev() {
                    let slot = self.attrs.get(e.attrs, e.attrs_len)[i];
                    self.release_value(slot);
                }
                self.attrs.release(e.attrs, e.attrs_len);
                self.classes.release(e.classes, e.classes_len);
                self.free_elements.push(n.a);
            }
            _ => {}
        }
        if n.flags & MAY_POINT != 0 {
            self.live_free(id);
        }
        if let Some(shadow) = &mut self.shadow {
            shadow.forget(id, n.flags);
        }
        self.live -= 1;
        if self.holds {
            let (next, last) = match self.held {
                Some((first, last)) => (Some(first), last),
                None => (None, id),
            };
            *self.node_mut(id) = Node { next, ..DEAD };
            self.held = Some((id, last));
            self.held_count += 1;
            return;
        }
        *self.node_mut(id) = Node {
            next: self.free,
            ..DEAD
        };
        self.free = Some(id);
    }

    fn forget_rare_names(&mut self, id: NodeId) {
        self.names.remove(&(id, Atom::EMPTY));
        let list: Vec<Atom> = self.attrs(id).map(|a| a.name).collect();
        for name in list {
            self.names.remove(&(id, name));
        }
    }

    /// Moves all children of `from` to the end of `to`. O(children moved).
    pub(crate) fn reparent_children(&mut self, from: NodeId, to: NodeId) {
        while let Some(c) = self.first_child(from) {
            self.unlink(c);
            self.link(to, c, None);
        }
    }

    // ----- memory -----

    /// Bytes this document holds, by category.
    pub fn memory_usage(&self) -> MemoryReport {
        use std::mem::size_of;
        let entry = |cap: usize, size: usize| cap * (size + 1);
        MemoryReport {
            nodes: self.nodes.bytes(),
            elements: self.elements.bytes()
                + self.free_elements.bytes()
                + self.classes.bytes(),
            attributes: self.attrs.bytes() + self.values.capacity(),
            text: self.text.capacity(),
            interner: self.interner.bytes(),
            rare: entry(self.doctypes.capacity(), size_of::<(NodeId, Doctype)>())
                + entry(self.templates.capacity(), size_of::<(NodeId, NodeId)>())
                + entry(self.targets.capacity(), size_of::<(NodeId, Atom)>())
                + entry(self.typed.capacity(), size_of::<(NodeId, Box<str>)>())
                + self.typed.values().map(|v| v.len()).sum::<usize>()
                + entry(self.unmasked.capacity(), size_of::<NodeId>())
                + entry(self.custom_errors.capacity(), size_of::<NodeId>())
                + entry(self.names.capacity(), size_of::<((NodeId, Atom), RareName)>())
                + self.followers.as_ref().map_or(0, |l| l.bytes())
                + self.shadow.as_ref().map_or(0, |s| s.bytes()),
        }
    }

    /// Gives unused memory back to the allocator: drops dead text, trailing
    /// free node slots and spare capacity. Live ids stay valid. O(document);
    /// meant for after load and for idle time.
    pub fn shrink_to_fit(&mut self) {
        if self.text.dead() > 0 {
            self.compact_text();
        }
        if self.values.dead() > 0 {
            self.compact_values();
        }
        // Not while somebody knows ids that name nothing any more.
        while !self.holds && self.nodes.len() > 2 && self.nodes.last().is_some_and(|n| n.kind.is_none()) {
            self.nodes.pop();
        }
        if !self.holds {
            self.free = None;
            for i in (2..self.nodes.len()).rev() {
                if self.nodes[i].kind.is_none() {
                    self.nodes[i].next = self.free;
                    self.free = NodeId::from_index(i);
                }
            }
        }
        self.nodes.shrink_to_fit();
        self.elements.shrink_to_fit();
        self.free_elements.shrink_to_fit();
        self.attrs.shrink();
        self.classes.shrink();
        self.values.shrink();
        self.text.shrink();
        self.interner.shrink();
        self.doctypes.shrink_to_fit();
        self.templates.shrink_to_fit();
        self.targets.shrink_to_fit();
        self.names.shrink_to_fit();
        if let Some(shadow) = &mut self.shadow {
            shadow.shrink();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packed_document_comes_back_as_it_was() {
        let html: String = (0..3000)
            .map(|i| format!("<p class='a b{i}' data-n{} title='t{i}'>text {i}<!--c-->", i % 40))
            .collect();
        let mut doc = crate::parse_html(html.as_bytes(), None);
        let gone = doc.descendants(doc.root()).nth(50).unwrap();
        doc.remove(gone).unwrap();
        doc.shrink_to_fit();
        let (before, bytes) = (crate::serialize(&doc, doc.root()), doc.memory_usage().total());
        let frozen = lean_sys::Frozen::new(doc);
        assert!(frozen.bytes() * 2 < bytes, "{} of {bytes}", frozen.bytes());
        let mut doc = frozen.thaw().unwrap();
        assert_eq!(crate::serialize(&doc, doc.root()), before);
        assert_eq!(doc.memory_usage().total(), bytes);
        // It can be changed as before: free slots and names are still known.
        let p = doc.descendants(doc.root()).find(|&n| doc.tag_name(n) == Some("p")).unwrap();
        doc.set_attr(p, "data-n7", "x").unwrap();
        assert_eq!(doc.attr_by_name(p, "data-n7"), Some("x"));
        let new = doc.create_element("section");
        doc.append_child(p, new).unwrap();
        assert!(doc.is_alive(new));
    }

    #[test]
    fn record_sizes() {
        assert_eq!(std::mem::size_of::<Node>(), 32);
        assert_eq!(std::mem::size_of::<Option<NodeId>>(), 4);
        assert_eq!(std::mem::size_of::<ElementData>(), 16);
        assert_eq!(std::mem::size_of::<AttrSlot>(), 8);
    }
}
