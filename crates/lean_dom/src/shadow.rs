//! Shadow trees: shadow roots, slots, the flat tree and event paths.
//!
//! Everything here is kept beside the arena in one box that exists only once
//! the document has a shadow root, so other documents pay one pointer and
//! elements nothing.
//!
//! The assignment of nodes to slots is worked out late: a change marks the
//! shadow root, and [`Document::update_slots`] brings the lists up to date.
//! Reads in between give the right answer, too, but have to look for it.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use crate::atom::{atoms, Atom};
use crate::document::{
    Document, DomError, Namespace, NodeId, NodeKind, HOST, MAY_SLOT, SHADOW_ROOT,
};
use crate::iter::Children;
use crate::mutation::MutationKind;

/// Whether scripts outside can reach a shadow root.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ShadowRootMode {
    /// `element.shadowRoot` returns it.
    #[default]
    Open,
    /// It is hidden, also from event paths seen outside.
    Closed,
}

/// How nodes get into the slots of a shadow tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SlotAssignment {
    /// By the `slot` attribute of the node and the `name` of the slot.
    #[default]
    Named,
    /// By [`Document::assign_slot_nodes`] only.
    Manual,
}

/// The options of `attachShadow`, which the shadow root keeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShadowRootInit {
    /// Open or closed.
    pub mode: ShadowRootMode,
    /// Whether focusing the host focuses the first focusable area inside.
    pub delegates_focus: bool,
    /// How slots are filled.
    pub slot_assignment: SlotAssignment,
    /// Whether cloning the host clones the shadow root.
    pub clonable: bool,
    /// Whether [`Document::get_html`] may include it on request.
    pub serializable: bool,
}

/// What is known about a shadow root; see [`Document::shadow_root_info`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShadowRootInfo {
    /// The element it is attached to.
    pub host: NodeId,
    /// The options it was attached with.
    pub init: ShadowRootInit,
    /// Whether it comes from `<template shadowrootmode>` or a clone, and no
    /// `attachShadow` has claimed it yet.
    pub declarative: bool,
}

/// One step of an event's path; see [`Document::event_path`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventPathEntry {
    /// The node whose listeners are called (*invocation target*).
    pub node: NodeId,
    /// `event.target` from here on. Only the entries that have one are *at
    /// target*; for the others it is that of the nearest earlier entry with
    /// one.
    pub target: Option<NodeId>,
    /// `event.relatedTarget` for the listeners of this node.
    pub related_target: Option<NodeId>,
    /// Whether `node` is a closed shadow root.
    pub root_of_closed_tree: bool,
    /// Whether `node` is a slot in a closed shadow tree and the entry before
    /// is a node assigned to it.
    pub slot_in_closed_tree: bool,
}

/// The way of an event through the tree; see [`Document::event_path`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventPath {
    /// From the target outwards.
    pub entries: Vec<EventPathEntry>,
    /// Whether `target` and `relatedTarget` are set to null after dispatch,
    /// so that nodes of a shadow tree do not leak.
    pub clear_targets: bool,
}

impl EventPath {
    /// `event.composedPath()` for a listener on `entries[current]`: the nodes
    /// from the target outwards, without those in closed trees that the
    /// listener may not see. (`window` is for the caller to append if the path
    /// ends at the document.)
    pub fn composed_path(&self, current: usize) -> Vec<NodeId> {
        if current >= self.entries.len() {
            return Vec::new();
        }
        // How many closed trees the current target is in.
        let mut own = 0i64;
        for e in self.entries[current..].iter().rev() {
            own += i64::from(e.root_of_closed_tree);
            if e.node == self.entries[current].node {
                break;
            }
            own -= i64::from(e.slot_in_closed_tree);
        }
        let mut out = Vec::new();
        let (mut level, mut max) = (own, own);
        for e in self.entries[..current].iter().rev() {
            level += i64::from(e.root_of_closed_tree);
            if level <= max {
                out.push(e.node);
            }
            if e.slot_in_closed_tree {
                level -= 1;
                max = max.min(level);
            }
        }
        out.reverse();
        out.push(self.entries[current].node);
        let (mut level, mut max) = (own, own);
        for e in &self.entries[current + 1..] {
            level += i64::from(e.slot_in_closed_tree);
            if level <= max {
                out.push(e.node);
            }
            if e.root_of_closed_tree {
                level -= 1;
                max = max.min(level);
            }
        }
        out
    }
}

/// One shadow root.
#[derive(Debug)]
struct Shadow {
    info: ShadowRootInfo,
    /// The slots in tree order, and the first one of each name, unless
    /// `slots_changed`.
    slots: Vec<NodeId>,
    first: HashMap<Box<str>, NodeId>,
    /// A slot was added, removed, moved or renamed.
    slots_changed: bool,
    /// Assigned nodes may have changed. Set whenever `slots_changed` is.
    changed: bool,
}

/// The nodes assigned to a slot when it was last looked at.
#[derive(Debug)]
struct Assigned {
    root: NodeId,
    nodes: Vec<NodeId>,
}

/// All shadow roots of a document.
#[derive(Debug, Default)]
pub(crate) struct ShadowStore {
    /// By shadow root.
    shadows: HashMap<NodeId, Shadow>,
    /// The shadow root by host.
    hosts: HashMap<NodeId, NodeId>,
    /// For every slot in the `slots` of a shadow root.
    assigned: HashMap<NodeId, Assigned>,
    /// *Manually assigned nodes* by slot. An entry counts only while
    /// `manual_slot` says the same.
    manual: HashMap<NodeId, Vec<NodeId>>,
    manual_slot: HashMap<NodeId, NodeId>,
    /// Shadow roots with `changed`.
    changed: Vec<NodeId>,
    /// *Signal slots*, oldest first; those in `signaled` count.
    signals: Vec<NodeId>,
    signaled: HashSet<NodeId>,
}

impl ShadowStore {
    pub fn bytes(&self) -> usize {
        use std::mem::size_of;
        fn map<K, V>(m: &HashMap<K, V>) -> usize {
            m.capacity() * (size_of::<(K, V)>() + 1)
        }
        let id = size_of::<NodeId>();
        size_of::<ShadowStore>()
            + map(&self.shadows)
            + map(&self.hosts)
            + map(&self.assigned)
            + map(&self.manual)
            + map(&self.manual_slot)
            + (self.changed.capacity() + self.signals.capacity()) * id
            + self.signaled.capacity() * (id + 1)
            + self
                .shadows
                .values()
                .map(|s| s.slots.capacity() * id + map(&s.first))
                .sum::<usize>()
            + self.assigned.values().map(|a| a.nodes.capacity() * id).sum::<usize>()
            + self.manual.values().map(|n| n.capacity() * id).sum::<usize>()
    }

    pub fn shrink(&mut self) {
        self.shadows.shrink_to_fit();
        self.hosts.shrink_to_fit();
        self.assigned.shrink_to_fit();
        self.manual.shrink_to_fit();
        self.manual_slot.shrink_to_fit();
        self.changed.shrink_to_fit();
        self.signals.shrink_to_fit();
        self.signaled.shrink_to_fit();
        for s in self.shadows.values_mut() {
            s.slots.shrink_to_fit();
            s.first.shrink_to_fit();
        }
    }

    fn mark(&mut self, root: NodeId, slots: bool) {
        if let Some(s) = self.shadows.get_mut(&root) {
            s.slots_changed |= slots;
            if !std::mem::replace(&mut s.changed, true) {
                self.changed.push(root);
            }
        }
    }

    /// Forgets a node that is being freed.
    pub fn forget(&mut self, id: NodeId, flags: u16) {
        self.manual_slot.remove(&id);
        if flags & MAY_SLOT != 0 {
            self.assigned.remove(&id);
            self.signaled.remove(&id);
            self.clear_manual(id);
        }
        if flags & SHADOW_ROOT != 0 {
            if let Some(s) = self.shadows.remove(&id) {
                self.hosts.remove(&s.info.host);
                // Slots that had left the tree, which nobody noticed so far.
                for slot in s.slots {
                    if self.assigned.get(&slot).is_none_or(|a| a.root != id) {
                        continue;
                    }
                    let lost = self.assigned.remove(&slot);
                    if lost.is_some_and(|a| !a.nodes.is_empty()) && self.signaled.insert(slot) {
                        self.signals.push(slot);
                    }
                }
            }
        }
    }

    fn clear_manual(&mut self, slot: NodeId) {
        for n in self.manual.remove(&slot).unwrap_or_default() {
            if self.manual_slot.get(&n) == Some(&slot) {
                self.manual_slot.remove(&n);
            }
        }
    }

    /// The nodes manually assigned to `slot`, wherever they are.
    fn manual_nodes(&self, slot: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let nodes = self.manual.get(&slot).map_or(&[][..], |n| n);
        nodes.iter().copied().filter(move |n| self.manual_slot.get(n) == Some(&slot))
    }
}

/// Whether an element may be a shadow host: a valid custom element name or one
/// of the listed elements.
fn may_be_host(name: &str) -> bool {
    const RESERVED: [&str; 8] = [
        "annotation-xml", "color-profile", "font-face", "font-face-src", "font-face-uri",
        "font-face-format", "font-face-name", "missing-glyph",
    ];
    const BUILT_IN: [&str; 18] = [
        "article", "aside", "blockquote", "body", "div", "footer", "h1", "h2", "h3", "h4", "h5",
        "h6", "header", "main", "nav", "p", "section", "span",
    ];
    if !name.contains('-') {
        return BUILT_IN.contains(&name);
    }
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && !name.contains(|c: char| {
            c.is_ascii_uppercase() || c.is_ascii_whitespace() || matches!(c, '\0' | '/' | '>')
        })
        && !RESERVED.contains(&name)
}

/// The place of a node among trees: the root of each tree it is in, outermost
/// first, each with the node that stands for it in that tree.
type Chain = Vec<(NodeId, NodeId)>;

impl Document {
    // ----- shadow roots -----

    /// `element.attachShadow(init)`: gives an element a shadow root and
    /// returns that, an empty node of kind [`NodeKind::DocumentFragment`]
    /// without a parent. Its children are added and removed like any others.
    ///
    /// If the element has a declarative shadow root of the same mode, that one
    /// is emptied and returned instead, once.
    ///
    /// # Errors
    ///
    /// [`DomError::WrongKind`] if the element cannot be a host (only HTML
    /// elements with a custom name and some built-in ones can);
    /// [`DomError::Hierarchy`] if it has a shadow root already. Both are a
    /// `NotSupportedError` in JavaScript, as is the `disabledFeatures` of a
    /// custom element, which the caller has to check.
    pub fn attach_shadow(&mut self, host: NodeId, init: ShadowRootInit) -> Result<NodeId, DomError> {
        self.may_attach_shadow(host)?;
        if let Some(root) = self.shadow_root(host) {
            let shadow = self.shadow.as_mut().and_then(|s| s.shadows.get_mut(&root));
            match shadow {
                Some(s) if s.info.declarative && s.info.init.mode == init.mode => {
                    s.info.declarative = false;
                }
                _ => return Err(DomError::Hierarchy),
            }
            while let Some(c) = self.first_child(root) {
                self.detach(c)?;
            }
            return Ok(root);
        }
        Ok(self.new_shadow_root(host, init, false))
    }

    fn may_attach_shadow(&self, host: NodeId) -> Result<(), DomError> {
        if !self.is_alive(host) {
            return Err(DomError::StaleNode);
        }
        if !self.is_html_element(host) || !self.tag_name(host).is_some_and(may_be_host) {
            return Err(DomError::WrongKind);
        }
        Ok(())
    }

    /// The parser's version. `None` if there cannot be one or is one already.
    pub(crate) fn attach_declared_shadow(
        &mut self,
        host: NodeId,
        init: ShadowRootInit,
    ) -> Option<NodeId> {
        self.may_attach_shadow(host).ok()?;
        if self.shadow_root(host).is_some() {
            return None;
        }
        Some(self.new_shadow_root(host, init, true))
    }

    /// `host` must be an element without a shadow root.
    pub(crate) fn new_shadow_root(
        &mut self,
        host: NodeId,
        init: ShadowRootInit,
        declarative: bool,
    ) -> NodeId {
        let root = self.create_fragment();
        self.node_mut(root).flags |= SHADOW_ROOT;
        self.node_mut(host).flags |= HOST;
        let store = self.shadow.get_or_insert_default();
        store.hosts.insert(host, root);
        let info = ShadowRootInfo {
            host,
            init,
            declarative,
        };
        store.shadows.insert(
            root,
            Shadow {
                info,
                slots: Vec::new(),
                first: HashMap::new(),
                slots_changed: false,
                changed: false,
            },
        );
        self.log(MutationKind::ShadowAttached, host, Some(root), Atom::EMPTY);
        root
    }

    /// The shadow root of an element, open or closed. `element.shadowRoot`
    /// is this if [`Document::shadow_root_info`] says that it is open.
    #[inline]
    pub fn shadow_root(&self, host: NodeId) -> Option<NodeId> {
        if self.node(host).flags & HOST == 0 {
            return None;
        }
        self.shadow.as_ref()?.hosts.get(&host).copied()
    }

    /// Whether the node is a shadow root.
    pub fn is_shadow_root(&self, id: NodeId) -> bool {
        self.node(id).flags & SHADOW_ROOT != 0
    }

    /// Host and options of a shadow root; `None` for any other node.
    pub fn shadow_root_info(&self, root: NodeId) -> Option<ShadowRootInfo> {
        self.shadow_data(root).map(|s| s.info)
    }

    /// The element a shadow root belongs to; `None` for any other node.
    pub fn shadow_host(&self, root: NodeId) -> Option<NodeId> {
        self.shadow_data(root).map(|s| s.info.host)
    }

    fn shadow_data(&self, root: NodeId) -> Option<&Shadow> {
        if !self.is_shadow_root(root) {
            return None;
        }
        self.shadow.as_ref()?.shadows.get(&root)
    }

    /// Whether the document has (or had) a shadow root. If not, the flat tree
    /// is the tree.
    pub fn has_shadow_roots(&self) -> bool {
        self.shadow.is_some()
    }

    /// The root of the tree the node is in: the document, a shadow root, or
    /// the top of a detached tree (`getRootNode()`). O(depth).
    pub fn root_node(&self, id: NodeId) -> NodeId {
        self.ancestors(id).last().unwrap_or(id)
    }

    /// The shadow root whose tree the node is in, or that it is. O(depth).
    pub fn containing_shadow_root(&self, id: NodeId) -> Option<NodeId> {
        self.shadow.as_ref()?;
        Some(self.root_node(id)).filter(|&r| self.is_shadow_root(r))
    }

    /// The root after leaving all shadow trees (`getRootNode({composed:
    /// true})`). O(depth).
    pub fn composed_root_node(&self, id: NodeId) -> NodeId {
        let mut root = self.root_node(id);
        while let Some(host) = self.shadow_host(root) {
            root = self.root_node(host);
        }
        root
    }

    /// Whether the node is in the document, also by way of shadow roots
    /// (`isConnected`). O(depth).
    pub fn is_connected(&self, id: NodeId) -> bool {
        self.composed_root_node(id) == self.root()
    }

    // ----- slots -----

    /// Whether the node is a `<slot>` element, in a shadow tree or not.
    pub fn is_slot(&self, id: NodeId) -> bool {
        let n = self.node(id);
        n.kind == Some(NodeKind::Element) && n.b == atoms::SLOT.0 && n.ns == Namespace::Html
    }

    fn is_slottable(&self, id: NodeId) -> bool {
        matches!(self.kind(id), Some(NodeKind::Element | NodeKind::Text))
    }

    fn slot_name(&self, slot: NodeId) -> &str {
        self.attr(slot, atoms::NAME).unwrap_or("")
    }

    fn slottable_name(&self, node: NodeId) -> &str {
        self.attr(node, atoms::SLOT).unwrap_or("")
    }

    /// The slots below a shadow root in tree order. Looks only where there may
    /// be some.
    fn find_slots(&self, root: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let mut nodes = self.descendants(root);
        std::iter::from_fn(move || loop {
            let n = nodes.next()?;
            if self.node(n).flags & MAY_SLOT == 0 {
                nodes.skip_subtree(n);
            } else if self.is_slot(n) {
                return Some(n);
            }
        })
    }

    /// The first slot with a name in a shadow tree.
    fn slot_named(&self, root: NodeId, name: &str) -> Option<NodeId> {
        let shadow = self.shadow_data(root)?;
        if shadow.slots_changed {
            self.find_slots(root).find(|&s| self.slot_name(s) == name)
        } else {
            shadow.first.get(name).copied()
        }
    }

    /// The slot that shows this node: for a child of a shadow host, the slot
    /// in the host's shadow tree it is assigned to. In JavaScript,
    /// `node.assignedSlot` is null if the shadow root is closed; see
    /// [`Document::open_assigned_slot`].
    ///
    /// O(1) after [`Document::update_slots`].
    pub fn assigned_slot(&self, node: NodeId) -> Option<NodeId> {
        let root = self.shadow_root(self.parent(node)?)?;
        if !self.is_slottable(node) {
            return None;
        }
        match self.shadow_data(root)?.info.init.slot_assignment {
            SlotAssignment::Named => self.slot_named(root, self.slottable_name(node)),
            SlotAssignment::Manual => {
                let slot = *self.shadow.as_ref()?.manual_slot.get(&node)?;
                (self.slot_root(slot) == Some(root)).then_some(slot)
            }
        }
    }

    /// `node.assignedSlot`: [`Document::assigned_slot`] unless that is in a
    /// closed shadow tree.
    pub fn open_assigned_slot(&self, node: NodeId) -> Option<NodeId> {
        let root = self.shadow_root(self.parent(node)?)?;
        let open = self.shadow_data(root)?.info.init.mode == ShadowRootMode::Open;
        self.assigned_slot(node).filter(|_| open)
    }

    /// The shadow root a slot is in.
    fn slot_root(&self, slot: NodeId) -> Option<NodeId> {
        let store = self.shadow.as_ref()?;
        let known = store.assigned.get(&slot).map(|a| a.root);
        match known.and_then(|r| store.shadows.get(&r)) {
            // Not since then has a slot left that tree.
            Some(s) if !s.slots_changed => known,
            _ => self.containing_shadow_root(slot),
        }
    }

    /// The nodes assigned to a slot, in order (`slot.assignedNodes()`). Empty
    /// if there are none or the slot is not in a shadow tree; then it shows
    /// its own children.
    ///
    /// O(1) after [`Document::update_slots`].
    pub fn assigned_nodes(&self, slot: NodeId) -> Cow<'_, [NodeId]> {
        self.assigned_in(slot).map_or(Cow::Borrowed(&[]), |(_, nodes)| nodes)
    }

    /// The shadow root and assigned nodes of a slot in a shadow tree.
    fn assigned_in(&self, slot: NodeId) -> Option<(NodeId, Cow<'_, [NodeId]>)> {
        let store = self.shadow.as_ref()?;
        if !self.is_slot(slot) {
            return None;
        }
        let root = self.slot_root(slot)?;
        let shadow = store.shadows.get(&root)?;
        if !shadow.changed {
            return Some((root, Cow::Borrowed(&store.assigned.get(&slot)?.nodes)));
        }
        let host = shadow.info.host;
        let nodes = match shadow.info.init.slot_assignment {
            SlotAssignment::Manual => self.manually_assigned(slot, host),
            SlotAssignment::Named => {
                let name = self.slot_name(slot);
                if self.slot_named(root, name) == Some(slot) {
                    self.children(host)
                        .filter(|&c| self.is_slottable(c) && self.slottable_name(c) == name)
                        .collect()
                } else {
                    Vec::new()
                }
            }
        };
        Some((root, Cow::Owned(nodes)))
    }

    fn manually_assigned(&self, slot: NodeId, host: NodeId) -> Vec<NodeId> {
        let Some(store) = &self.shadow else {
            return Vec::new();
        };
        store.manual_nodes(slot).filter(|&n| self.parent(n) == Some(host)).collect()
    }

    /// `slot.assignedNodes({flatten: true})`: the assigned nodes, or else the
    /// slot's own children, with every slot among them that is in a shadow
    /// tree replaced by its nodes in turn. Empty if the slot is not in a
    /// shadow tree.
    pub fn flattened_assigned_nodes(&self, slot: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut todo = Vec::new();
        let mut next = Some(slot);
        while let Some(n) = next {
            match self.assigned_in(n) {
                Some((_, nodes)) if nodes.is_empty() => {
                    todo.extend(self.children(n).rev().filter(|&c| self.is_slottable(c)));
                }
                Some((_, nodes)) => todo.extend(nodes.iter().rev()),
                None if n == slot => {}
                None => out.push(n),
            }
            next = todo.pop();
        }
        out
    }

    /// `slot.assign(...nodes)`: sets the nodes for a slot whose shadow root
    /// has [`SlotAssignment::Manual`]. Takes them away from other slots. A
    /// node shows up in the slot while it is a child of the host. Kept, but
    /// without effect, for slots elsewhere.
    pub fn assign_slot_nodes(&mut self, slot: NodeId, nodes: &[NodeId]) -> Result<(), DomError> {
        for &n in nodes.iter().chain([&slot]) {
            if !self.is_alive(n) {
                return Err(DomError::StaleNode);
            }
        }
        if !self.is_slot(slot) || !nodes.iter().all(|&n| self.is_slottable(n)) {
            return Err(DomError::WrongKind);
        }
        let mut roots = vec![self.containing_shadow_root(slot)];
        let store = self.shadow.get_or_insert_default();
        store.clear_manual(slot);
        let mut list = Vec::with_capacity(nodes.len());
        let mut before = Vec::new();
        for &n in nodes {
            match store.manual_slot.insert(n, slot) {
                Some(s) if s == slot => continue,
                other => before.extend(other),
            }
            list.push(n);
        }
        store.manual.insert(slot, list);
        before.sort_unstable();
        before.dedup();
        roots.extend(before.into_iter().map(|s| self.containing_shadow_root(s)));
        for root in roots.into_iter().flatten() {
            self.mark_shadow(root, false);
        }
        Ok(())
    }

    fn mark_shadow(&mut self, root: NodeId, slots: bool) {
        if let Some(store) = &mut self.shadow {
            store.mark(root, slots);
        }
    }

    /// *Signals a slot change*.
    fn signal(&mut self, slot: NodeId) {
        let Some(store) = &mut self.shadow else { return };
        if store.signaled.insert(slot) {
            store.signals.push(slot);
        }
        self.log(MutationKind::SlotChanged, slot, None, Atom::EMPTY);
    }

    /// Something about a slottable child of a host changes: it is about to
    /// leave, has just come, or its `slot` attribute is about to change or has
    /// just changed.
    fn note_slottable(&mut self, host: NodeId, node: NodeId) {
        let Some(root) = self.shadow_root(host) else { return };
        let (Some(store), Some(shadow)) = (&self.shadow, self.shadow_data(root)) else {
            return;
        };
        if !self.is_slottable(node) {
            return;
        }
        if shadow.info.init.slot_assignment == SlotAssignment::Manual {
            if store.manual_slot.contains_key(&node) {
                self.mark_shadow(root, false);
            }
            return;
        }
        // From before the change if slots have changed, too; then this only
        // serves to signal the slot that loses or gets a node.
        let slot = shadow.first.get(self.slottable_name(node)).copied();
        let slot = slot.filter(|s| store.assigned.get(s).is_some_and(|a| a.root == root));
        if let Some(slot) = slot {
            self.mark_shadow(root, false);
            self.signal(slot);
            return;
        }
        // Its slots are new and nothing is in them, so this is its first
        // change that may be signaled: it comes after those of other trees.
        // The limits keep a page from paying for this much.
        let empty = |s: &NodeId| store.assigned.get(s).is_none_or(|a| a.nodes.is_empty());
        if shadow.slots_changed
            && store.changed.len() <= 64
            && shadow.slots.len() <= 64
            && store.changed.last() != Some(&root)
            && shadow.slots.iter().all(empty)
        {
            let Some(store) = &mut self.shadow else { return };
            if let Some(i) = store.changed.iter().position(|&r| r == root) {
                store.changed.remove(i);
                store.changed.push(root);
            }
        }
    }

    /// Called after `child` was linked and before it is unlinked, if the
    /// document has shadow roots.
    pub(crate) fn note_child(&mut self, parent: NodeId, child: NodeId) {
        if self.node(parent).flags & HOST != 0 {
            self.note_slottable(parent, child);
        }
        let slots = self.node(child).flags & MAY_SLOT != 0;
        let fallback = self.is_slot(parent);
        if !slots && !fallback {
            return;
        }
        let Some(root) = self.containing_shadow_root(parent) else {
            return;
        };
        if slots {
            self.mark_shadow(root, true);
        }
        let assigned = self.shadow.as_ref().and_then(|s| s.assigned.get(&parent));
        if fallback && assigned.is_none_or(|a| a.nodes.is_empty()) {
            self.signal(parent);
        }
    }

    /// Called before and after an attribute without a namespace gets another
    /// value, if the document has shadow roots.
    pub(crate) fn note_attr(&mut self, id: NodeId, name: Atom) {
        if name == atoms::SLOT {
            if let Some(p) = self.parent(id) {
                self.note_slottable(p, id);
            }
        } else if name == atoms::NAME && self.is_slot(id) {
            if let Some(root) = self.containing_shadow_root(id) {
                self.mark_shadow(root, true);
            }
        }
    }

    /// Brings the slots up to date after changes to the tree. Costs one
    /// comparison if there were none; else O(children of the host), plus
    /// O(shadow tree) if slots changed, for each shadow root concerned.
    ///
    /// Call it before style and layout read the flat tree, before scripts ask
    /// for assigned nodes, and at the microtask checkpoint before
    /// [`Document::take_slot_changes`]. [`Document::take_mutations`] calls it.
    pub fn update_slots(&mut self) {
        // In the order of the changes, which is that of the signals. An update
        // may lead to more.
        while let Some(shadow) = self.shadow.as_mut().filter(|s| !s.changed.is_empty()) {
            for root in std::mem::take(&mut shadow.changed) {
                self.update_shadow(root);
            }
        }
    }

    fn update_shadow(&mut self, root: NodeId) {
        let Some(shadow) = self.shadow_data(root) else { return };
        let (host, mode) = (shadow.info.host, shadow.info.init.slot_assignment);
        let mut gone = Vec::new();
        if shadow.slots_changed {
            let slots: Vec<NodeId> = self.find_slots(root).collect();
            let mut first: HashMap<Box<str>, NodeId> = HashMap::new();
            for &s in &slots {
                let name = self.slot_name(s);
                if !first.contains_key(name) {
                    first.insert(name.into(), s);
                }
            }
            let now: HashSet<NodeId> = slots.iter().copied().collect();
            gone.extend(shadow.slots.iter().copied().filter(|s| !now.contains(s)));
            if let Some(s) = self.shadow.as_mut().and_then(|s| s.shadows.get_mut(&root)) {
                (s.slots, s.first, s.slots_changed) = (slots, first, false);
            }
        }
        let (Some(store), Some(shadow)) = (&self.shadow, self.shadow_data(root)) else {
            return;
        };
        let mut nodes: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
        match mode {
            SlotAssignment::Named if shadow.first.is_empty() => {}
            SlotAssignment::Named => {
                for c in self.children(host).filter(|&c| self.is_slottable(c)) {
                    if let Some(&slot) = shadow.first.get(self.slottable_name(c)) {
                        nodes.entry(slot).or_default().push(c);
                    }
                }
            }
            SlotAssignment::Manual => {
                for &slot in &shadow.slots {
                    nodes.insert(slot, self.manually_assigned(slot, host));
                }
            }
        }
        gone.retain(|s| store.assigned.get(s).is_some_and(|a| a.root == root));
        let slots = shadow.slots.clone();
        let mut signals = Vec::new();
        let Some(store) = &mut self.shadow else { return };
        for s in gone {
            if store.assigned.remove(&s).is_some_and(|a| !a.nodes.is_empty()) {
                signals.push(s);
            }
        }
        for s in slots {
            let nodes = nodes.remove(&s).unwrap_or_default();
            let new = Assigned { root, nodes };
            let same = |old: &Assigned| old.nodes == new.nodes;
            if !store.assigned.get(&s).map_or(new.nodes.is_empty(), same) {
                signals.push(s);
            }
            store.assigned.insert(s, new);
        }
        if let Some(s) = store.shadows.get_mut(&root) {
            s.changed = false;
        }
        for s in signals {
            // Also if it is waiting for its `slotchange` event: who reads the
            // log may have done so since it was signaled.
            self.signal(s);
        }
    }

    /// Drains the *signal slots*: the slots to fire `slotchange` at (bubbling,
    /// not composed), at the microtask checkpoint, after the callbacks of
    /// mutation observers. Calls [`Document::update_slots`].
    pub fn take_slot_changes(&mut self) -> Vec<NodeId> {
        self.update_slots();
        let Some(store) = &mut self.shadow else {
            return Vec::new();
        };
        let mut signals = std::mem::take(&mut store.signals);
        signals.retain(|s| store.signaled.remove(s));
        signals
    }

    // ----- the flat tree -----

    /// The children in the flat tree, which is what is styled and laid out: of
    /// a shadow host those of its shadow root, of a slot in a shadow tree the
    /// nodes assigned to it (or its own children if there are none), of any
    /// other node its children. Comments are included.
    ///
    /// Call [`Document::update_slots`] first, or each slot costs O(shadow
    /// tree) here.
    ///
    /// The flat tree can be much deeper than [`Document::max_depth`], as slots
    /// and hosts nest in each other: recursive code needs a limit of its own.
    #[inline]
    pub fn flat_children(&self, id: NodeId) -> FlatChildren<'_> {
        if self.shadow.is_some() {
            if let Some(root) = self.shadow_root(id) {
                return FlatChildren(Flat::Siblings(self.children(root)));
            }
            match self.assigned_nodes(id) {
                Cow::Borrowed([]) => {}
                Cow::Borrowed(nodes) => return FlatChildren(Flat::Assigned(nodes.iter())),
                Cow::Owned(nodes) if nodes.is_empty() => {}
                Cow::Owned(nodes) => return FlatChildren(Flat::Found(nodes.into_iter())),
            }
        }
        FlatChildren(Flat::Siblings(self.children(id)))
    }

    /// The parent in the flat tree: the inverse of
    /// [`Document::flat_children`]. `None` for nodes that are not shown there:
    /// children of a host without a slot, and children of a slot that shows
    /// assigned nodes. For a shadow root it is the host, although the root is
    /// not in the flat tree itself.
    #[inline]
    pub fn flat_parent(&self, id: NodeId) -> Option<NodeId> {
        if self.shadow.is_none() {
            return self.parent(id);
        }
        let Some(parent) = self.parent(id) else {
            return self.shadow_host(id);
        };
        let flags = self.node(parent).flags;
        if flags & SHADOW_ROOT != 0 {
            return self.shadow_host(parent);
        }
        if flags & HOST != 0 {
            return self.assigned_slot(id);
        }
        (!self.is_slot(parent) || self.assigned_nodes(parent).is_empty()).then_some(parent)
    }

    /// The parent in the flat tree if that is an element: what styles are
    /// inherited from.
    pub fn flat_parent_element(&self, id: NodeId) -> Option<NodeId> {
        self.flat_parent(id).filter(|&p| self.is_element(p))
    }

    /// Everything below the node in the flat tree, in its order, without the
    /// node itself.
    pub fn flat_descendants(&self, id: NodeId) -> FlatDescendants<'_> {
        FlatDescendants {
            doc: self,
            stack: vec![self.flat_children(id)],
            last: None,
        }
    }

    // ----- events -----

    fn chain(&self, id: NodeId) -> Chain {
        let mut chain = vec![(self.root_node(id), id)];
        while let Some(host) = self.shadow_host(chain[chain.len() - 1].0) {
            chain.push((self.root_node(host), host));
        }
        chain.reverse();
        chain
    }

    /// *Retargets* `node` against `against`: the node itself if `against` may
    /// know about it, else the innermost host around it for which that is so.
    /// O(depth).
    pub fn retarget(&self, node: NodeId, against: NodeId) -> NodeId {
        if self.shadow.is_none() {
            return node;
        }
        let (a, b) = (self.chain(node), self.chain(against));
        let common = a.iter().zip(&b).take_while(|(x, y)| x.0 == y.0).count();
        a[common.max(1) - 1].1
    }

    /// The path an event takes when it is dispatched at `target`, up to the
    /// root of the tree (the caller appends `window` if that is the document,
    /// except for `load`, with the related target of the last entry).
    /// `composed` events leave the shadow tree they are dispatched in;
    /// `related` is `relatedTarget`.
    ///
    /// Empty if target and related target are the same seen from the target's
    /// tree: then the event is not dispatched at all.
    ///
    /// Entries are for the capturing phase in reverse order, and for the
    /// bubbling phase in order. O(length of the path + depth).
    pub fn event_path(
        &self,
        target: NodeId,
        composed: bool,
        related: Option<NodeId>,
    ) -> EventPath {
        let mut out = EventPath::default();
        if !self.is_alive(target) {
            return out;
        }
        let related = related.filter(|&r| self.is_alive(r));
        let from = related.map(|r| self.chain(r)).unwrap_or_default();
        // The roots of the trees around the current node, outermost first.
        let mut trees: Vec<NodeId> = self.chain(target).into_iter().map(|c| c.0).collect();
        // How many of them are around the related target as well.
        let mut common = from.iter().zip(&trees).take_while(|(x, y)| x.0 == **y).count();
        let related_for = |common: usize| from.get(common.max(1) - 1).map(|c| c.1);
        let mut related_target = related_for(common);
        if related_target == Some(target) && related != Some(target) {
            return out;
        }
        // Where the current target is.
        let (mut level, mut tree) = (trees.len() - 1, trees[trees.len() - 1]);
        let first_tree = tree;
        let closed = |id: NodeId| {
            self.shadow_data(id)
                .is_some_and(|s| s.info.init.mode == ShadowRootMode::Closed)
        };
        let mut node = target;
        let mut shown = Some(target);
        let mut slot_in_closed_tree = false;
        loop {
            out.entries.push(EventPathEntry {
                node,
                target: shown,
                related_target,
                root_of_closed_tree: closed(node),
                slot_in_closed_tree,
            });
            slot_in_closed_tree = false;
            let next = if self.is_shadow_root(node) {
                if !composed && node == first_tree {
                    break;
                }
                trees.pop();
                common = common.min(trees.len());
                self.shadow_host(node)
            } else if let Some(slot) = self.assigned_slot(node) {
                // A slot is in the shadow tree of the node's parent.
                let root = self.parent(node).and_then(|p| self.shadow_root(p));
                let root = root.unwrap_or(tree);
                if common == trees.len() && from.get(common).is_some_and(|c| c.0 == root) {
                    common += 1;
                }
                trees.push(root);
                slot_in_closed_tree = closed(root);
                Some(slot)
            } else {
                self.parent(node)
            };
            let Some(next) = next else { break };
            node = next;
            related_target = related_for(common);
            if trees.get(level) == Some(&tree) {
                shown = None;
            } else if related_target == Some(node) {
                break;
            } else {
                shown = Some(node);
                (level, tree) = (trees.len() - 1, trees[trees.len() - 1]);
            }
        }
        // The last target and its related target, if in a shadow tree.
        let last = out.entries.iter().rev().find(|e| e.target.is_some());
        out.clear_targets = last.is_some_and(|e| {
            [e.target, e.related_target]
                .into_iter()
                .flatten()
                .any(|n| self.containing_shadow_root(n).is_some())
        });
        out
    }

    // ----- parts -----

    /// The part names of an element: the tokens of its `part` attribute.
    pub fn part_names(&self, id: NodeId) -> impl Iterator<Item = &str> + '_ {
        self.attr(id, atoms::PART).unwrap_or("").split_ascii_whitespace()
    }

    /// The `exportparts` of an element, a shadow host, as (name inside, name
    /// outside).
    pub fn exported_parts(&self, id: NodeId) -> impl Iterator<Item = (&str, &str)> + '_ {
        let list = self.attr(id, atoms::EXPORTPARTS).unwrap_or("").split(',');
        list.filter_map(|item| {
            let (inner, outer) = item.split_once(':').unwrap_or((item, item));
            let (inner, outer) = (inner.trim_ascii(), outer.trim_ascii());
            let valid = |s: &str| !s.is_empty() && !s.contains([' ', '\t', '\n', '\r', '\x0c', ':']);
            (valid(inner) && valid(outer)).then_some((inner, outer))
        })
    }

    /// The names under which `host::part()` finds this element: its part names
    /// if it is in the shadow tree of `host` itself, or what they are exported
    /// as if it is in a shadow tree nested in that. Without duplicates.
    pub fn part_names_at(&self, id: NodeId, host: NodeId) -> Vec<&str> {
        let mut names: Vec<&str> = self.part_names(id).collect();
        let mut at = id;
        loop {
            names.sort_unstable();
            names.dedup();
            if names.is_empty() {
                return names;
            }
            let Some(h) = self.containing_shadow_root(at).and_then(|r| self.shadow_host(r)) else {
                return Vec::new();
            };
            if h == host {
                return names;
            }
            let exported = self.exported_parts(h);
            names = exported
                .filter(|(inner, _)| names.binary_search(inner).is_ok())
                .map(|(_, outer)| outer)
                .collect();
            at = h;
        }
    }

    // ----- between documents -----

    /// `document.importNode(node, deep)`: a copy of a node of another
    /// document, made like [`Document::clone_node`].
    pub fn import_node(&mut self, from: &Document, node: NodeId, deep: bool) -> NodeId {
        self.copy_from(from, node, deep, false)[0].1
    }

    /// `document.adoptNode(node)`: moves a node with all that is in it, also
    /// shadow trees, from another document into this one, where it is
    /// detached. Ids belong to a document, so each node gets a new one:
    /// returns all pairs of old and new id, that of `node` first, for the
    /// caller to update what refers to them. The old ids are not alive any
    /// more.
    ///
    /// # Errors
    ///
    /// [`DomError::Hierarchy`] for a document, a shadow root or the contents
    /// of a template.
    pub fn adopt_node(
        &mut self,
        from: &mut Document,
        node: NodeId,
    ) -> Result<Vec<(NodeId, NodeId)>, DomError> {
        if !from.is_alive(node) {
            return Err(DomError::StaleNode);
        }
        if node == from.root() || from.is_shadow_root(node) || from.template_host(node).is_some() {
            return Err(DomError::Hierarchy);
        }
        let pairs = self.copy_from(from, node, true, true);
        if let Some(store) = from.shadow.as_ref().filter(|s| !s.manual.is_empty()) {
            let new: HashMap<NodeId, NodeId> = pairs.iter().copied().collect();
            for &(old, copy) in pairs.iter().filter(|(old, _)| store.manual.contains_key(old)) {
                let nodes = store.manual_nodes(old).filter_map(|n| new.get(&n).copied());
                self.assign_slot_nodes(copy, &nodes.collect::<Vec<_>>())?;
            }
        }
        from.remove(node)?;
        Ok(pairs)
    }

    fn copy_from(
        &mut self,
        from: &Document,
        node: NodeId,
        deep: bool,
        adopt: bool,
    ) -> Vec<(NodeId, NodeId)> {
        self.sweep_names_if_worthwhile();
        let mut pairs = Vec::new();
        let mut names = HashMap::new();
        // Node, new parent, and whether to go into it.
        let mut stack = vec![(node, None, deep)];
        while let Some((src, parent, deep)) = stack.pop() {
            let n = *from.node(src);
            let copy = match n.kind {
                Some(NodeKind::Element) => {
                    let tag = self.intern(from.atom_str(Atom(n.b)));
                    let copy = self.create_element_ns(n.ns, tag);
                    let attrs = from.attrs(src).map(|a| (a.namespace, a.name, a.value));
                    self.init_attrs(copy, attrs, |doc, name| doc.intern(from.atom_str(name)));
                    self.copy_names(Some((from, &mut names)), src, copy);
                    self.copy_typed(from, src, copy);
                    if from.is_integration_point(src) {
                        self.mark_integration_point(copy);
                    }
                    copy
                }
                Some(NodeKind::Text) if from.is_cdata(src) => {
                    self.create_cdata(from.text(src).unwrap_or(""))
                }
                Some(NodeKind::Text) => self.create_text(from.text(src).unwrap_or("")),
                Some(NodeKind::Comment) => {
                    let data = from.text(src).unwrap_or("");
                    match from.instruction_target(src) {
                        Some(target) => self.create_processing_instruction(target, data),
                        None => self.create_comment(data),
                    }
                }
                Some(NodeKind::Doctype) => {
                    self.create_doctype(from.doctype(src).cloned().unwrap_or_default())
                }
                Some(NodeKind::Document | NodeKind::DocumentFragment) | None => {
                    self.create_fragment()
                }
            };
            if let Some(p) = parent {
                self.link(p, copy, None);
            }
            pairs.push((src, copy));
            let shadow = from.shadow_root(src).and_then(|r| Some((r, from.shadow_root_info(r)?)));
            if let Some((root, info)) = shadow.filter(|(_, i)| adopt || i.init.clonable) {
                let to = self.new_shadow_root(copy, info.init, info.declarative);
                pairs.push((root, to));
                stack.extend(from.children(root).rev().map(|c| (c, Some(to), true)));
            }
            if !deep {
                continue;
            }
            stack.extend(from.children(src).rev().map(|c| (c, Some(copy), true)));
            let contents = from.template_contents(src).zip(self.template_contents(copy));
            if let Some((old, to)) = contents {
                pairs.push((old, to));
                stack.extend(from.children(old).rev().map(|c| (c, Some(to), true)));
            }
        }
        pairs
    }
}

#[derive(Clone, Debug)]
enum Flat<'a> {
    Siblings(Children<'a>),
    Assigned(std::slice::Iter<'a, NodeId>),
    Found(std::vec::IntoIter<NodeId>),
}

/// Children in the flat tree; see [`Document::flat_children`]. Reversible.
#[derive(Clone, Debug)]
pub struct FlatChildren<'a>(Flat<'a>);

impl Iterator for FlatChildren<'_> {
    type Item = NodeId;

    #[inline]
    fn next(&mut self) -> Option<NodeId> {
        match &mut self.0 {
            Flat::Siblings(i) => i.next(),
            Flat::Assigned(i) => i.next().copied(),
            Flat::Found(i) => i.next(),
        }
    }
}

impl DoubleEndedIterator for FlatChildren<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<NodeId> {
        match &mut self.0 {
            Flat::Siblings(i) => i.next_back(),
            Flat::Assigned(i) => i.next_back().copied(),
            Flat::Found(i) => i.next_back(),
        }
    }
}

/// Descendants in the flat tree; see [`Document::flat_descendants`].
#[derive(Clone, Debug)]
pub struct FlatDescendants<'a> {
    doc: &'a Document,
    stack: Vec<FlatChildren<'a>>,
    /// Yielded last; its children come next.
    last: Option<NodeId>,
}

impl FlatDescendants<'_> {
    /// Leaves out what is below the node that `next` returned last.
    pub fn skip_subtree(&mut self) {
        self.last = None;
    }
}

impl Iterator for FlatDescendants<'_> {
    type Item = NodeId;

    fn next(&mut self) -> Option<NodeId> {
        if let Some(n) = self.last.take() {
            self.stack.push(self.doc.flat_children(n));
        }
        while let Some(children) = self.stack.last_mut() {
            if let Some(n) = children.next() {
                self.last = Some(n);
                return Some(n);
            }
            self.stack.pop();
        }
        None
    }
}
