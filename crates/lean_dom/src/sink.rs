//! The `html5ever` tree sink: applies the tree builder's calls to a [`Document`].

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use html5ever::interface::{ElementFlags, NodeOrText, QuirksMode as ParserQuirks, TreeSink};
use html5ever::tendril::StrTendril;
use html5ever::{Attribute, ExpandedName, LocalName, QualName};

use crate::atom::Atom;
use crate::document::{Doctype, Document, Namespace, NodeId, QuirksMode};
use crate::parse::ParseLimits;
use crate::shadow::{ShadowRootInit, ShadowRootMode, SlotAssignment};

/// What the parser holds for each node it still refers to: the id, plus the
/// element name in the parser's own types so that `elem_name` is free.
#[derive(Clone)]
pub(crate) struct Handle {
    pub id: NodeId,
    pub ns: html5ever::Namespace,
    pub local: LocalName,
}

impl Handle {
    fn unnamed(id: NodeId) -> Handle {
        Handle {
            id,
            ns: html5ever::Namespace::default(),
            local: LocalName::default(),
        }
    }
}

/// Units of work (see [`ParseLimits::max_work_per_byte`]) for making a node.
const NODE_WORK: u64 = 64;
/// The same for each attribute, besides one unit per byte of its value.
const ATTRIBUTE_WORK: u64 = 16;

/// Added to the work when there are too many nodes: more than any budget.
pub(crate) const TOO_MANY_NODES: u64 = 1 << 62;

pub(crate) struct Sink {
    pub doc: RefCell<Document>,
    /// The node the parser treats as the document: the document node, or a
    /// scratch fragment when parsing a fragment.
    pub root: NodeId,
    /// The context element of a fragment.
    pub context: Option<NodeId>,
    /// Work done so far. The tree builder's walks over its lists show up here
    /// because they ask for the name or identity of every entry.
    pub work: Cell<u64>,
    /// The element whose name was asked for last.
    pub last_named: Cell<NodeId>,
    /// Reused by the guard's checks.
    pub scratch: RefCell<Vec<Handle>>,
    nodes: Cell<usize>,
    max_nodes: usize,
    max_attributes: usize,
    max_attribute_bytes: usize,
    /// Attributes left out so far.
    pub dropped: Cell<bool>,
    /// The `<body>` that a `<frameset>` replaced.
    pub replaced: Cell<Option<NodeId>>,
    /// An `<iframe srcdoc>` document, which has no quirks.
    pub srcdoc: bool,
    /// Whether `<template shadowrootmode>` makes a shadow root.
    pub shadow_roots: bool,
    /// The shadow root for each template that stands for one while it is
    /// open. Such templates are not in the tree.
    declared: RefCell<HashMap<NodeId, Option<NodeId>>>,
    names: NameCache,
    /// The next comment is a processing instruction with this target.
    pub target: RefCell<Option<String>>,
    /// Whether there was a `<selectedcontent>`.
    selected_content: Cell<bool>,
}

/// Remembers the atoms of the names seen last, which are few in any document.
struct NameCache(RefCell<[(LocalName, Atom); NameCache::SIZE]>);

impl NameCache {
    const SIZE: usize = 64;

    /// The atom for a name of the parser.
    #[inline]
    fn atom(&self, doc: &mut Document, name: &LocalName) -> Atom {
        let slot = &mut self.0.borrow_mut()[name.get_hash() as usize % Self::SIZE];
        if slot.0 != *name {
            *slot = (name.clone(), doc.intern(name));
        }
        slot.1
    }
}

fn namespace(ns: &html5ever::Namespace) -> Namespace {
    if *ns == html5ever::ns!(html) {
        Namespace::Html
    } else {
        Namespace::from_url(ns).unwrap_or_default()
    }
}

fn or_unlimited(limit: usize) -> usize {
    if limit == 0 {
        usize::MAX
    } else {
        limit
    }
}

impl Sink {
    pub fn new(doc: Document, root: NodeId, context: Option<NodeId>, limits: &ParseLimits) -> Sink {
        Sink {
            doc: RefCell::new(doc),
            root,
            context,
            work: Cell::new(0),
            last_named: Cell::new(root),
            scratch: RefCell::default(),
            nodes: Cell::new(0),
            max_nodes: or_unlimited(limits.max_nodes),
            max_attributes: or_unlimited(limits.max_attributes).min(u16::MAX as usize),
            max_attribute_bytes: or_unlimited(limits.max_attribute_bytes),
            dropped: Cell::new(false),
            replaced: Cell::new(None),
            shadow_roots: false,
            srcdoc: false,
            declared: RefCell::default(),
            target: RefCell::default(),
            selected_content: Cell::new(false),
            names: NameCache(RefCell::new(std::array::from_fn(|_| Default::default()))),
        }
    }

    #[inline]
    pub fn charge(&self, units: u64) {
        self.work.set(self.work.get() + units);
    }

    pub fn too_many_nodes(&self) -> bool {
        self.work.get() & TOO_MANY_NODES != 0
    }

    fn count_node(&self) {
        let n = self.nodes.get() + 1;
        self.nodes.set(n);
        self.charge(NODE_WORK);
        if n > self.max_nodes {
            // The guard has only one number to look at.
            self.work.set(self.work.get() | TOO_MANY_NODES);
        }
    }

    /// Applies the limits to the attributes of a new element.
    fn limit_attributes(&self, attrs: &mut Vec<Attribute>) {
        let size = |a: &Attribute| a.name.local.len() + a.value.len();
        let bytes: usize = attrs.iter().map(size).sum();
        self.charge(attrs.len() as u64 * ATTRIBUTE_WORK + bytes as u64);
        if attrs.len() > self.max_attributes || bytes > self.max_attribute_bytes {
            self.dropped.set(true);
            attrs.truncate(self.max_attributes);
            let mut left = self.max_attribute_bytes;
            attrs.retain(|a| match left.checked_sub(size(a)) {
                Some(rest) => {
                    left = rest;
                    true
                }
                None => false,
            });
        }
    }

    /// Inserts before `reference`, or at the end, merging adjacent text.
    fn insert(&self, parent: NodeId, child: NodeOrText<Handle>, reference: Option<NodeId>) {
        let doc = &mut *self.doc.borrow_mut();
        let child = match child {
            NodeOrText::AppendNode(h) => {
                if reference == Some(h.id) {
                    return;
                }
                // The parser may move nodes that already have a parent.
                doc.unlink(h.id);
                // Scripts that ran meanwhile can have put `parent` into the
                // node it moves. The standard says nothing about that; the
                // node then stays out of the tree instead of closing a cycle.
                if doc.contains_inclusive(h.id, parent) {
                    return;
                }
                h.id
            }
            NodeOrText::AppendText(text) => {
                let before = match reference {
                    Some(r) => doc.prev_sibling(r),
                    None => doc.last_child(parent),
                };
                if let Some(t) = before.filter(|&n| doc.is_text(n)) {
                    // Cannot fail: `t` is a live text node.
                    let _ = doc.append_text(t, &text);
                    return;
                }
                self.count_node();
                doc.create_text(&text)
            }
        };
        doc.link(parent, child, reference);
    }
}

impl TreeSink for Sink {
    type Handle = Handle;
    type Output = Document;
    type ElemName<'a> = ExpandedName<'a>;

    fn finish(self) -> Document {
        let mut doc = self.doc.into_inner();
        for template in self.declared.into_inner().into_keys() {
            // Cannot fail: nobody else knows these.
            let _ = doc.remove(template);
        }
        doc
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> Handle {
        Handle::unnamed(self.root)
    }

    fn elem_name<'a>(&'a self, target: &'a Handle) -> ExpandedName<'a> {
        self.work.set(self.work.get() + 1);
        self.last_named.set(target.id);
        ExpandedName {
            ns: &target.ns,
            local: &target.local,
        }
    }

    fn create_element(
        &self,
        name: QualName,
        mut attrs: Vec<Attribute>,
        flags: ElementFlags,
    ) -> Handle {
        self.count_node();
        if !attrs.is_empty() {
            self.limit_attributes(&mut attrs);
        }
        if name.local.len() == 15 && &*name.local == "selectedcontent" {
            self.selected_content.set(true);
        }
        let doc = &mut *self.doc.borrow_mut();
        let tag = self.names.atom(doc, &name.local);
        let id = doc.create_element_ns(namespace(&name.ns), tag);
        doc.init_attrs(
            id,
            attrs
                .iter()
                .map(|a| (namespace(&a.name.ns), &a.name.local, &*a.value)),
            |doc, name| self.names.atom(doc, name),
        );
        if flags.mathml_annotation_xml_integration_point {
            doc.mark_integration_point(id);
        }
        Handle {
            id,
            ns: name.ns,
            local: name.local,
        }
    }

    fn create_comment(&self, text: StrTendril) -> Handle {
        self.count_node();
        let doc = &mut *self.doc.borrow_mut();
        Handle::unnamed(match self.target.borrow_mut().take() {
            Some(target) => doc.create_processing_instruction(&target, &text),
            None => doc.create_comment(&text),
        })
    }

    /// Not called: the tree builder does not know them. See `target`.
    fn create_pi(&self, target: StrTendril, data: StrTendril) -> Handle {
        Handle::unnamed(self.doc.borrow_mut().create_processing_instruction(&target, &data))
    }

    fn append(&self, parent: &Handle, child: NodeOrText<Handle>) {
        self.insert(parent.id, child, None);
    }

    fn append_based_on_parent_node(
        &self,
        element: &Handle,
        prev_element: &Handle,
        child: NodeOrText<Handle>,
    ) {
        let parent = self.doc.borrow().parent(element.id);
        match parent {
            Some(p) => self.insert(p, child, Some(element.id)),
            None => self.insert(prev_element.id, child, None),
        }
    }

    fn append_before_sibling(&self, sibling: &Handle, child: NodeOrText<Handle>) {
        let parent = self.doc.borrow().parent(sibling.id);
        if let Some(p) = parent {
            self.insert(p, child, Some(sibling.id));
        }
    }

    fn append_doctype_to_document(&self, name: StrTendril, public: StrTendril, system: StrTendril) {
        if self.root != NodeId::DOCUMENT {
            return;
        }
        let doc = &mut *self.doc.borrow_mut();
        let id = doc.create_doctype(Doctype {
            name: name.into(),
            public_id: public.into(),
            system_id: system.into(),
        });
        doc.link(NodeId::DOCUMENT, id, None);
    }

    fn get_template_contents(&self, target: &Handle) -> Handle {
        if let Some(&Some(root)) = self.declared.borrow().get(&target.id) {
            return Handle::unnamed(root);
        }
        Handle::unnamed(
            self.doc
                .borrow()
                .template_contents(target.id)
                .unwrap_or(target.id),
        )
    }

    fn same_node(&self, x: &Handle, y: &Handle) -> bool {
        self.work.set(self.work.get() + 1);
        x.id == y.id
    }

    fn set_quirks_mode(&self, mode: ParserQuirks) {
        if self.root != NodeId::DOCUMENT || self.srcdoc {
            return;
        }
        self.doc.borrow_mut().set_quirks_mode(match mode {
            ParserQuirks::Quirks => QuirksMode::Quirks,
            ParserQuirks::LimitedQuirks => QuirksMode::LimitedQuirks,
            ParserQuirks::NoQuirks => QuirksMode::NoQuirks,
        });
    }

    fn add_attrs_if_missing(&self, target: &Handle, attrs: Vec<Attribute>) {
        let doc = &mut *self.doc.borrow_mut();
        for a in attrs {
            // Each lookup walks the attributes there are, and so does storing.
            let present = doc.attrs(target.id).len();
            self.charge(present as u64 / 2 + ATTRIBUTE_WORK + a.value.len() as u64);
            if present >= self.max_attributes || a.value.len() > self.max_attribute_bytes {
                self.dropped.set(true);
                continue;
            }
            let (ns, name) = (namespace(&a.name.ns), doc.intern(&a.name.local));
            if doc.attr_ns(target.id, ns, name).is_none() {
                // Cannot fail: the parser only passes live elements.
                let _ = doc.set_attr_ns(target.id, ns, name, &a.value);
            }
        }
    }

    fn remove_from_parent(&self, target: &Handle) {
        self.doc.borrow_mut().unlink(target.id);
        if target.local == html5ever::local_name!("body") {
            self.replaced.set(Some(target.id));
        }
    }

    fn reparent_children(&self, node: &Handle, new_parent: &Handle) {
        self.doc
            .borrow_mut()
            .reparent_children(node.id, new_parent.id);
    }

    fn is_mathml_annotation_xml_integration_point(&self, target: &Handle) -> bool {
        self.doc.borrow().is_integration_point(target.id)
    }

    /// The standard fills `<selectedcontent>` when an option is popped off the
    /// stack; the tree builder only calls the method made for it at an end tag.
    fn pop(&self, option: &Handle) {
        if !self.selected_content.get()
            || option.local != html5ever::local_name!("option")
            || option.ns != html5ever::ns!(html)
        {
            return;
        }
        let doc = &mut *self.doc.borrow_mut();
        let (to, steps) = doc.selected_content_for(option.id);
        self.charge(steps);
        let Some(to) = to else { return };
        while let Some(old) = doc.first_child(to) {
            // The parser may still refer to what is in it.
            doc.unlink(old);
        }
        let children: Vec<NodeId> = doc.children(option.id).collect();
        for child in children {
            let before = doc.node_count();
            let copy = doc.clone_node(child, true);
            for _ in before..doc.node_count() {
                self.count_node();
            }
            doc.link(to, copy, None);
        }
    }

    fn allow_declarative_shadow_roots(&self, _intended_parent: &Handle) -> bool {
        self.shadow_roots
    }

    fn attach_declarative_shadow(
        &self,
        location: &Handle,
        template: &Handle,
        attrs: &[Attribute],
    ) -> bool {
        let get = |name: &str| attrs.iter().find(|a| &*a.name.local == name).map(|a| &*a.value);
        let has = |name| get(name).is_some();
        let init = ShadowRootInit {
            mode: match get("shadowrootmode") {
                Some("closed") => ShadowRootMode::Closed,
                _ => ShadowRootMode::Open,
            },
            delegates_focus: has("shadowrootdelegatesfocus"),
            slot_assignment: SlotAssignment::Named,
            clonable: has("shadowrootclonable"),
            serializable: has("shadowrootserializable"),
        };
        let root = self.doc.borrow_mut().attach_declared_shadow(location.id, init);
        if root.is_some() {
            self.count_node();
        }
        // If there is none, the parser makes another template and inserts it.
        self.declared.borrow_mut().insert(template.id, root);
        root.is_some()
    }
}

impl Document {
    /// The `<selectedcontent>` that shows the contents of `option` when the
    /// parser has read it, if it is selected in a `<select>` that has one, and
    /// how many nodes were looked at.
    fn selected_content_for(&self, option: NodeId) -> (Option<NodeId>, u64) {
        let is = |n: NodeId, name: &str| self.is_html_element(n) && self.tag_name(n) == Some(name);
        let mut steps = 0;
        let mut counted = |n: NodeId| {
            steps += 1;
            n
        };
        let select = self.ancestors(option).map(&mut counted).find(|&n| is(n, "select"));
        let Some(select) = select else { return (None, steps) };
        if self.attr_by_name(select, "multiple").is_some() {
            return (None, steps);
        }
        let mut nodes = self.descendants(select).map(&mut counted);
        let content = nodes.find(|&n| is(n, "selectedcontent"));
        drop(nodes);
        let Some(content) = content else { return (None, steps) };
        let disabled = |n: NodeId| is(n, "option") || is(n, "selectedcontent");
        if self.ancestors(content).take_while(|&n| n != select).any(disabled) {
            return (None, steps);
        }
        // It is the last option so far, so `selected` decides at once.
        let chosen = self.attr_by_name(option, "selected").is_some() || {
            let mut first = None;
            let mut other = false;
            for n in self.descendants(select).map(&mut counted).filter(|&n| is(n, "option")) {
                other |= self.attr_by_name(n, "selected").is_some();
                if first.is_none() && self.attr_by_name(n, "disabled").is_none() {
                    first = Some(n);
                }
            }
            !other && first == Some(option)
        };
        (Some(content).filter(|_| chosen), steps)
    }
}
