//! The `html5ever` tree sink: applies the tree builder's calls to a [`Document`].

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use html5ever::interface::{ElementFlags, NodeOrText, QuirksMode as ParserQuirks, TreeSink};
use html5ever::tendril::StrTendril;
use html5ever::{Attribute, ExpandedName, LocalName, QualName};

use crate::atom::{atoms, Atom};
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
/// The same for each byte that a copy for `<selectedcontent>` takes. More than
/// it costs in time, because it stays: this way the text of all copies together
/// is at most about three times the input. One copy of all text always fits.
const COPIED_BYTE_WORK: u64 = 8;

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
    /// The work that may be done; [`Guard`](crate::guard::Guard) sets it.
    pub budget: Cell<u64>,
    /// Whether a copy for `<selectedcontent>` was left out or cut because of a
    /// limit. Then the limit is passed, too.
    pub cut: Cell<bool>,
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
    /// Whether there was a `<selectedcontent>` that is to be filled.
    pub selected_content: Cell<bool>,
}

/// Remembers the atoms of the names seen last, which are few in any document.
pub(crate) struct NameCache(RefCell<[(LocalName, Atom); NameCache::SIZE]>);

impl NameCache {
    pub const SIZE: usize = 64;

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
            budget: Cell::new(0),
            cut: Cell::new(false),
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

    /// Whether a limit is passed.
    #[inline]
    pub fn is_over(&self) -> bool {
        self.work.get() > self.budget.get()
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

    /// Accounts for a copy of a node, without its children, before it is made.
    /// Returns whether it may be made.
    fn may_copy(&self, doc: &Document, id: NodeId) -> bool {
        let contents = [doc.template_contents(id), doc.shadow_root(id)];
        let made = 1 + contents.iter().flatten().count();
        let attrs = doc.attrs(id);
        let mut work = made as u64 * NODE_WORK + attrs.len() as u64 * ATTRIBUTE_WORK;
        let bytes = attrs.map(|a| a.value.len()).sum::<usize>() + doc.text(id).map_or(0, str::len);
        work += bytes as u64 * COPIED_BYTE_WORK;
        self.charge(work);
        let nodes = self.nodes.get() + made;
        if nodes > self.max_nodes {
            self.work.set(self.work.get() | TOO_MANY_NODES);
        } else {
            self.nodes.set(nodes);
        }
        self.cut.set(self.cut.get() || self.is_over());
        !self.is_over()
    }

    /// Replaces what is in `to` by copies of what is in `option`, as far as the
    /// limits allow.
    fn fill(&self, doc: &mut Document, to: NodeId, option: NodeId) {
        while let Some(old) = doc.first_child(to) {
            // The parser may still refer to what is in it.
            doc.unlink(old);
        }
        let mut next = doc.first_child(option);
        while let Some(child) = next.filter(|&n| self.may_copy(doc, n)) {
            next = doc.next_sibling(child);
            let copy = doc.clone_one(child);
            doc.clone_inside(child, copy, true, |doc, n| self.may_copy(doc, n));
            doc.link(to, copy, None);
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
        let class_work = doc.class_work;
        doc.init_attrs(
            id,
            attrs
                .iter()
                .map(|a| (namespace(&a.name.ns), &a.name.local, &*a.value)),
            |doc, name| self.names.atom(doc, name),
        );
        // Formatting elements are made again and again, with all their classes.
        self.charge(doc.class_work - class_work);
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
    ///
    /// Any number of options may be popped for one token, and at the end of the
    /// input all that are open are, each with all that is in it. So this looks
    /// at the limits itself, before each node.
    fn pop(&self, option: &Handle) {
        if !self.selected_content.get()
            || option.local != html5ever::local_name!("option")
            || option.ns != html5ever::ns!(html)
        {
            return;
        }
        let doc = &mut *self.doc.borrow_mut();
        if !self.is_over() {
            let left = self.budget.get().saturating_sub(self.work.get());
            let (to, steps) = doc.selected_content_for(option.id, left);
            self.charge(steps);
            if !self.is_over() {
                if let Some(to) = to {
                    self.fill(doc, to, option.id);
                }
                return;
            }
        }
        self.cut.set(true);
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
    /// how many nodes were looked at. Gives up after `most`, and then says that
    /// there were more.
    fn selected_content_for(&self, option: NodeId, most: u64) -> (Option<NodeId>, u64) {
        let steps = Cell::new(0u64);
        let count = |_: &NodeId| {
            steps.set(steps.get() + 1);
            steps.get() <= most
        };
        let is = |n: NodeId, name: Atom| self.is_html_element(n) && self.tag(n) == Some(name);
        let has = |n: NodeId, name: Atom| {
            steps.set(steps.get() + self.attrs(n).len() as u64 / 8);
            self.attr(n, name).is_some()
        };
        let find = || -> Option<NodeId> {
            let mut around = self.ancestors(option).take_while(&count);
            let select = around.find(|&n| is(n, atoms::SELECT))?;
            if has(select, atoms::MULTIPLE) {
                return None;
            }
            // This comes first: for nearly all options it is a quick no.
            let below = || self.descendants(select).take_while(&count);
            let mut options = below().filter(|&n| is(n, atoms::OPTION));
            let may_be = |&n: &NodeId| has(n, atoms::SELECTED) || !has(n, atoms::DISABLED);
            // It is the last option so far, so `selected` decides at once.
            let chosen = has(option, atoms::SELECTED)
                || options.find(may_be) == Some(option)
                    && !options.any(|n| has(n, atoms::SELECTED));
            if !chosen {
                return None;
            }
            let content = below().find(|&n| is(n, atoms::SELECTEDCONTENT))?;
            let disabled = |n: NodeId| is(n, atoms::OPTION) || is(n, atoms::SELECTEDCONTENT);
            let mut between = self.ancestors(content).take_while(|&n| n != select);
            (!between.any(disabled)).then_some(content)
        };
        let found = find();
        (found, steps.get())
    }
}
