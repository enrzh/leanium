//! DOM operations on [`State`]: the document plus everything that has to stay
//! in step with it (connectedness, id index, caches, the mutation record).
//! Nothing here touches V8 beyond dropping cached handles.

use crate::fastmap::{FastMap, FastSet};
use std::collections::hash_map::Entry;
use std::collections::VecDeque;

use lean_dom::{atoms, Atom, Document, DomError, Namespace, NodeId, NodeKind, ValueMode};

use crate::mutation::MutationRecord;
use crate::policy;
use crate::state::{State, WrapperTable};

/// Which nodes are in the document, and where ids are.
///
/// Kept up to date per change in O(nodes inserted or removed).
#[derive(Default)]
pub(crate) struct TreeIndex {
    /// False until the first walk, and after changes made without us.
    valid: bool,
    /// One bit per node index.
    connected: Vec<u64>,
    /// Elements with an id. Built on the first lookup.
    ids: Option<FastMap<Atom, IdEntry>>,
    /// Counts child list changes; validates cached collections.
    pub tree_version: u64,
    /// Counts changes of class attributes.
    pub class_version: u64,
    /// Attribute changes that can move a radio between groups.
    pub radio_version: u64,
    /// `<script>` and `<link>` elements that entered the document and were
    /// not looked at yet. With a content security policy, `<style>` and
    /// `<base>` as well, also when they change.
    pub arrived: Vec<NodeId>,
    /// Names of defined custom elements.
    pub custom: FastSet<Atom>,
    /// What has just happened to custom elements. Who has made the change takes it
    /// from here, see [`next_reaction`](Self::next_reaction).
    pub reactions: VecDeque<Reaction>,
    /// What each element is still to hear of, in order.
    queued: FastMap<NodeId, VecDeque<Reaction>>,
}

/// A change that may call a custom element callback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Reaction {
    Connected(NodeId),
    Disconnected(NodeId),
    /// Its local name, the old value and its namespace.
    Attribute(NodeId, Atom, Option<String>, Option<Atom>),
    /// Made by `cloneNode`.
    Copied(NodeId),
    /// Moved by `moveBefore`.
    Moved(NodeId),
    /// Came from the first document into the second.
    Adopted(NodeId, NodeId, NodeId),
}

impl Reaction {
    pub fn node(&self) -> NodeId {
        match self {
            Reaction::Connected(n)
            | Reaction::Disconnected(n)
            | Reaction::Copied(n)
            | Reaction::Moved(n)
            | Reaction::Adopted(n, ..)
            | Reaction::Attribute(n, ..) => *n,
        }
    }
}

/// See [`State::documents_between`].
#[derive(Clone, Copy)]
struct Between {
    from: NodeId,
    to: NodeId,
    was: bool,
    is: bool,
}

/// Why a node cannot be cloned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CloneError {
    /// Documents and shadow roots have no copies.
    Document,
    /// See [`JsLimits`](crate::JsLimits).
    TooManyNodes,
}

struct IdEntry {
    /// The element, if known; valid only when `count == 1`.
    node: Option<NodeId>,
    count: u32,
}

impl TreeIndex {
    pub fn invalidate(&mut self) {
        self.valid = false;
        self.ids = None;
        self.tree_version += 1;
        self.class_version += 1;
    }

    pub fn ensure(&mut self, doc: &Document, wrappers: &mut WrapperTable) {
        if self.valid {
            return;
        }
        self.valid = true;
        self.connected.clear();
        wrappers.detached = wrappers.len();
        self.connect(doc, wrappers, doc.root(), false, false);
    }

    fn bit(&self, node: NodeId) -> bool {
        let i = node.index();
        self.connected
            .get(i / 64)
            .is_some_and(|w| w >> (i % 64) & 1 != 0)
    }

    /// Whether a node is in the document, unless that takes a walk first.
    #[inline(always)]
    pub fn known_connected(&self, node: NodeId) -> Option<bool> {
        self.valid.then(|| self.bit(node))
    }

    /// The element with an id (`Some(None)`: there is none), unless that takes
    /// a walk.
    #[inline(always)]
    pub fn known_id(&self, id: Atom) -> Option<Option<NodeId>> {
        let ids = self.ids.as_ref().filter(|_| self.valid)?;
        match ids.get(&id) {
            None => Some(None),
            Some(entry) => (entry.count == 1 && entry.node.is_some()).then_some(entry.node),
        }
    }

    fn set_bit(&mut self, node: NodeId, on: bool) {
        let i = node.index();
        if i / 64 >= self.connected.len() {
            if !on {
                return;
            }
            self.connected.resize(i / 64 + 1, 0);
        }
        let word = &mut self.connected[i / 64];
        *word = *word & !(1 << (i % 64)) | (on as u64) << (i % 64);
    }

    /// Marks a tree as part of the document, with the shadow trees in it. With
    /// `react`, notes elements that act on insertion; with `policed`, also
    /// those a policy cares about.
    pub fn connect(
        &mut self,
        doc: &Document,
        wrappers: &mut WrapperTable,
        root: NodeId,
        react: bool,
        policed: bool,
    ) {
        let shadow = in_shadow_tree(doc, root);
        each(doc, root, shadow, |n, shadow| {
            self.set_bit(n, true);
            if react {
                if let Some(tag) = doc.tag(n) {
                    if tag == atoms::SCRIPT
                        || tag == atoms::LINK
                        || tag == atoms::META
                        || tag == atoms::IFRAME
                        || (policed && policy::is_watched(doc, n))
                    {
                        self.arrived.push(n);
                    } else if !self.custom.is_empty() && self.custom.contains(&tag) {
                        self.reactions.push_back(Reaction::Connected(n));
                    }
                }
            }
            let known = wrappers.get(n).is_some() as usize;
            wrappers.detached = wrappers.detached.saturating_sub(known);
            if let Some(id) = doc.id(n).filter(|_| !shadow) {
                self.add_id(id, n);
            }
        });
    }

    /// The opposite, for a tree that was in the tree of `parent`.
    fn disconnect(
        &mut self,
        doc: &Document,
        wrappers: &mut WrapperTable,
        root: NodeId,
        parent: NodeId,
    ) {
        let shadow = in_shadow_tree(doc, parent);
        each(doc, root, shadow, |n, shadow| {
            self.set_bit(n, false);
            if self.is_custom(doc, n) {
                self.reactions.push_back(Reaction::Disconnected(n));
            }
            wrappers.detached += wrappers.get(n).is_some() as usize;
            if let Some(id) = doc.id(n).filter(|_| !shadow) {
                self.remove_id(id, n);
            }
        });
    }

    /// For a tree that was moved from one connected parent to another.
    fn moved(&mut self, doc: &Document, root: NodeId, old: NodeId, new: NodeId) {
        if !self.custom.is_empty() {
            for connected in [false, true] {
                each(doc, root, false, |n, _| {
                    if self.is_custom(doc, n) {
                        self.reactions.push_back(match connected {
                            false => Reaction::Disconnected(n),
                            true => Reaction::Connected(n),
                        });
                    }
                });
            }
        }
        // Order may have changed, which only matters for duplicate ids, and
        // those are looked up by a walk.
        let (was, is) = (in_shadow_tree(doc, old), in_shadow_tree(doc, new));
        if was != is {
            for n in std::iter::once(root).chain(doc.descendants(root)) {
                match doc.id(n) {
                    Some(id) if is => self.remove_id(id, n),
                    Some(id) => self.add_id(id, n),
                    None => {}
                }
            }
        }
    }

    #[inline]
    fn is_custom(&self, doc: &Document, node: NodeId) -> bool {
        !self.custom.is_empty() && doc.tag(node).is_some_and(|t| self.custom.contains(&t))
    }

    fn add_id(&mut self, id: Atom, node: NodeId) {
        let Some(ids) = &mut self.ids else { return };
        let entry = ids.entry(id).or_insert(IdEntry {
            node: Some(node),
            count: 0,
        });
        entry.count += 1;
    }

    fn remove_id(&mut self, id: Atom, node: NodeId) {
        let Some(ids) = &mut self.ids else { return };
        if let Entry::Occupied(mut e) = ids.entry(id) {
            let entry = e.get_mut();
            entry.count = entry.count.saturating_sub(1);
            if entry.node == Some(node) {
                entry.node = None;
            }
            if entry.count == 0 {
                e.remove();
            }
        }
    }

    pub fn bytes(&self) -> usize {
        self.connected.capacity() * 8
            + self.queued.capacity() * (std::mem::size_of::<(NodeId, VecDeque<Reaction>)>() + 1)
            + self.ids.as_ref().map_or(0, |m| {
                m.capacity() * (std::mem::size_of::<(Atom, IdEntry)>() + 1)
            })
    }

    /// The next one of the elements in `level`, which are those that one change concerns, after
    /// what is new was added to them. A change that a callback makes has a level of its own: it
    /// does not go on with the other elements of the one before, or a page that puts in a
    /// thousand of them at once would be a thousand callbacks deep. But an element hears of all
    /// that has happened to it in order, wherever it stands.
    pub fn next_reaction(&mut self, level: &mut VecDeque<NodeId>) -> Option<Reaction> {
        if self.reactions.len() == 1 && level.is_empty() && self.queued.is_empty() {
            return self.reactions.pop_front();
        }
        for reaction in self.reactions.drain(..) {
            let node = reaction.node();
            level.push_back(node);
            self.queued.entry(node).or_default().push_back(reaction);
        }
        while let Some(node) = level.front() {
            if let Some(all) = self.queued.get_mut(node) {
                let next = all.pop_front();
                if all.is_empty() {
                    self.queued.remove(node);
                }
                if next.is_some() {
                    return next;
                }
            }
            level.pop_front();
        }
        if self.queued.is_empty() && self.queued.capacity() > 256 {
            self.queued = FastMap::default();
        }
        None
    }

    /// Keeps what the elements in `level` have not heard of for whoever comes next.
    pub fn put_back(&mut self, level: VecDeque<NodeId>) {
        let mut all = VecDeque::new();
        for node in level {
            all.extend(self.queued.remove(&node).unwrap_or_default());
        }
        all.append(&mut self.reactions);
        self.reactions = all;
    }

    /// The elements that callbacks are still to be called for.
    pub fn awaiting(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.reactions.iter().map(Reaction::node).chain(self.queued.keys().copied())
    }

    pub fn forget_reactions(&mut self) {
        self.reactions.clear();
        self.queued.clear();
    }
}

/// Whether a node is in a shadow tree.
#[inline]
pub(crate) fn in_shadow_tree(doc: &Document, node: NodeId) -> bool {
    doc.has_shadow_roots() && doc.containing_shadow_root(node).is_some()
}

/// Calls `f` for a node and everything below it in shadow-including tree order:
/// an element comes before its shadow tree, and that before its children. `f`
/// also hears whether the node is in a shadow tree, which `shadow` says of the
/// first.
#[inline]
pub(crate) fn each(doc: &Document, root: NodeId, shadow: bool, mut f: impl FnMut(NodeId, bool)) {
    if !doc.has_shadow_roots() {
        std::iter::once(root)
            .chain(doc.descendants(root))
            .for_each(|n| f(n, shadow));
        return;
    }
    f(root, shadow);
    let mut todo = vec![(doc.descendants(root), shadow)];
    if let Some(inner) = doc.shadow_root(root) {
        f(inner, true);
        todo.push((doc.descendants(inner), true));
    }
    while let Some((rest, shadow)) = todo.last_mut() {
        let Some(n) = rest.next() else {
            todo.pop();
            continue;
        };
        f(n, *shadow);
        if let Some(inner) = doc.shadow_root(n) {
            f(inner, true);
            todo.push((doc.descendants(inner), true));
        }
    }
}

/// Appends a node and everything below it, including template contents and
/// shadow trees.
pub(crate) fn subtree(doc: &Document, root: NodeId, out: &mut Vec<NodeId>) {
    let (mut next, mut roots) = (Some(root), Vec::new());
    let shadows = doc.has_shadow_roots();
    while let Some(root) = next {
        for n in std::iter::once(root).chain(doc.descendants(root)) {
            out.push(n);
            roots.extend(doc.template_contents(n));
            if shadows {
                roots.extend(doc.shadow_root(n));
            }
        }
        next = roots.pop();
    }
}

/// What says which nodes belong to a document without a window.
#[derive(Clone, Copy)]
pub(crate) struct Apart<'a> {
    pub inert: &'a crate::fastmap::FastMap<NodeId, crate::state::Inert>,
    pub made: &'a crate::fastmap::FastMap<NodeId, NodeId>,
    pub loose: &'a crate::fastmap::FastSet<NodeId>,
}

impl Apart<'_> {
    pub fn has(&self, doc: &Document, node: NodeId) -> bool {
        let root = doc.composed_root_node(node);
        root != doc.root()
            && (doc.template_host(root).is_some()
                || self.inert.contains_key(&root)
                || self.made.contains_key(&root)
                || self.loose.contains(&root))
    }
}

impl State {
    /// See [`DomView::is_windowless`](crate::DomView::is_windowless).
    pub fn is_windowless(&self, node: NodeId) -> bool {
        Apart { inert: &self.inert, made: &self.made, loose: &self.loose }.has(&self.doc, node)
    }

    /// Notes that a new detached node belongs to the document of another one.
    pub fn made_like(&mut self, other: NodeId, node: NodeId) {
        if let Some((document, _)) = self.inert_document(other) {
            self.made.insert(node, document);
        } else if self.is_windowless(other) {
            self.loose.insert(node);
        }
    }

    pub fn is_connected(&mut self, node: NodeId) -> bool {
        self.index.ensure(&self.doc, &mut self.wrappers);
        self.index.bit(node)
    }

    /// `getElementById` on the document.
    pub fn element_by_id(&mut self, id: Atom) -> Option<NodeId> {
        self.index.ensure(&self.doc, &mut self.wrappers);
        let State { doc, index, .. } = self;
        let ids = index.ids.get_or_insert_with(|| {
            let mut ids: FastMap<Atom, IdEntry> = FastMap::default();
            for n in doc.descendants(doc.root()) {
                if let Some(id) = doc.id(n) {
                    ids.entry(id)
                        .or_insert(IdEntry {
                            node: Some(n),
                            count: 0,
                        })
                        .count += 1;
                }
            }
            ids
        });
        let entry = ids.get_mut(&id)?;
        if let (1, Some(node)) = (entry.count, entry.node) {
            return Some(node);
        }
        // Duplicate ids: the first in document order counts. Rare.
        let first = doc.descendants(doc.root()).find(|&n| doc.id(n) == Some(id));
        if entry.count == 1 {
            entry.node = first;
        }
        first
    }

    /// Makes [`TreeIndex::known_id`] ready for what is below `root`. False if
    /// it does not tell of those: they are not in the document, or in a shadow
    /// tree.
    pub fn indexes_ids_of(&mut self, root: NodeId) -> bool {
        self.index.ensure(&self.doc, &mut self.wrappers);
        if !self.index.bit(root) || in_shadow_tree(&self.doc, root) {
            return false;
        }
        if self.index.ids.is_none() {
            self.element_by_id(Atom::EMPTY);
        }
        true
    }

    /// `insertBefore`/`appendChild`, with the checks of the DOM standard that
    /// `lean_dom` leaves to its callers.
    pub fn insert(
        &mut self,
        parent: NodeId,
        child: NodeId,
        reference: Option<NodeId>,
    ) -> Result<(), DomError> {
        self.index.ensure(&self.doc, &mut self.wrappers);
        if !self.inert.is_empty() && self.inert.contains_key(&child) {
            let known = reference.is_none_or(|r| self.doc.parent(r) == Some(parent));
            return Err(match known {
                true => DomError::Hierarchy,
                false => DomError::NotAChild,
            });
        }
        if self.is_document(parent) {
            self.check_document_child(parent, child, reference, None)?;
        }
        let fragment = self.doc.kind(child) == Some(NodeKind::DocumentFragment);
        let moved: Vec<NodeId> = if fragment {
            self.doc.children(child).collect()
        } else {
            Vec::new()
        };
        let old_parent = self.doc.parent(child);
        let old_siblings = (self.doc.prev_sibling(child), self.doc.next_sibling(child));
        let points = (!self.ranges.is_empty()).then(|| {
            self.ranges
                .before_insertion(&self.doc, parent, child, reference)
        });
        self.doc.insert_before(parent, child, reference)?;
        if let Some(points) = points {
            self.ranges.inserted(points);
        }
        if fragment {
            // From the end, so that each finds its next sibling in the lists.
            for &n in moved.iter().rev() {
                self.child_moved(n, Some(child), Some(parent));
            }
        } else {
            self.child_moved(child, old_parent, Some(parent));
        }
        if self.observers.active() {
            let nodes = if fragment { moved.clone() } else { vec![child] };
            if let Some(old) = old_parent {
                self.observers
                    .children(&self.doc, old, &[], &nodes, old_siblings);
            }
            if let (Some(&first), Some(&last)) = (nodes.first(), nodes.last()) {
                let siblings = (self.doc.prev_sibling(first), self.doc.next_sibling(last));
                self.observers
                    .children(&self.doc, parent, &nodes, &[], siblings);
            }
        }
        if fragment {
            for n in moved {
                self.inserted(child.into(), parent, n);
            }
        } else {
            if self.log.is_on() {
                self.log.next = old_siblings.1;
            }
            self.inserted(old_parent, parent, child);
        }
        Ok(())
    }

    /// Keeps what is known about lists of nodes in step.
    fn child_moved(&mut self, child: NodeId, from: Option<NodeId>, to: Option<NodeId>) {
        let before = self.index.tree_version;
        self.collections
            .child_moved(&self.doc, before, child, from, to);
        self.memo.child_moved(&self.doc, before, child, from, to);
        self.index.tree_version += 1;
    }

    /// `moveBefore`: like [`State::insert`], but a custom element may stay as
    /// it is.
    pub fn move_before(
        &mut self,
        parent: NodeId,
        child: NodeId,
        reference: Option<NodeId>,
    ) -> Result<(), DomError> {
        self.index.ensure(&self.doc, &mut self.wrappers);
        let siblings = (self.doc.prev_sibling(child), self.doc.next_sibling(child));
        let old = self.doc.parent(child);
        let reference = match reference {
            Some(r) if r == child => siblings.1,
            r => r,
        };
        let points = (!self.ranges.is_empty()).then(|| {
            self.ranges
                .before_insertion(&self.doc, parent, child, reference)
        });
        self.doc.move_before(parent, child, reference)?;
        if let Some(points) = points {
            self.ranges.inserted(points);
        }
        self.child_moved(child, old, Some(parent));
        if self.observers.active() {
            if let Some(old) = old {
                self.observers
                    .children(&self.doc, old, &[], &[child], siblings);
            }
            let siblings = (self.doc.prev_sibling(child), self.doc.next_sibling(child));
            self.observers
                .children(&self.doc, parent, &[child], &[], siblings);
        }
        if self.log.is_on() {
            self.log.next = siblings.1;
        }
        let from = self.index.reactions.len();
        self.inserted(old, parent, child);
        // One callback instead of two, if the element has it.
        let new = self.index.reactions.split_off(from);
        for reaction in new {
            match reaction {
                Reaction::Disconnected(n) => {
                    self.index.reactions.push_back(Reaction::Moved(n));
                }
                Reaction::Connected(_) => {}
                other => self.index.reactions.push_back(other),
            }
        }
        Ok(())
    }

    /// Bookkeeping after `child` moved from `old` to `parent`.
    fn inserted(&mut self, old: Option<NodeId>, parent: NodeId, child: NodeId) {
        let between = (!self.inert.is_empty()).then(|| self.documents_between(old, parent, child));
        if !self.made.is_empty() {
            self.made.remove(&child);
        }
        if !self.loose.is_empty() {
            self.loose.remove(&child);
        }
        if let Some(old) = old {
            // `log.next` was set by `insert`.
            self.record(MutationRecord::ChildRemoved { parent: old, child });
        }
        self.record(MutationRecord::ChildInserted { parent, child });
        let between = between.filter(|_| !self.index.custom.is_empty());
        if let Some(Between { from, to, was: true, .. }) = between {
            // Of trees that the index does not know.
            self.react_in(child, Reaction::Disconnected);
            if from != to {
                self.react_in(child, |n| Reaction::Adopted(n, from, to));
            }
        }
        match (self.index.bit(child), self.index.bit(parent)) {
            (false, true) => {
                if let Some(Between { from, to, was: false, .. }) = between.filter(|b| b.from != b.to) {
                    self.react_in(child, |n| Reaction::Adopted(n, from, to));
                }
                let policed = self.policy.on;
                self.index
                    .connect(&self.doc, &mut self.wrappers, child, true, policed);
            }
            (true, false) => {
                let from = old.unwrap_or(parent);
                self.index
                    .disconnect(&self.doc, &mut self.wrappers, child, from);
            }
            (true, true) if !self.index.custom.is_empty() || self.doc.has_shadow_roots() => {
                self.index
                    .moved(&self.doc, child, old.unwrap_or(parent), parent);
            }
            _ => {}
        }
        if let Some(Between { from, to, was, is }) = between.filter(|_| !self.index.bit(parent)) {
            if from != to && !was {
                self.react_in(child, |n| Reaction::Adopted(n, from, to));
            }
            if is {
                self.react_in(child, Reaction::Connected);
            }
        }
        policy::text_changed(self, parent);
    }

    /// Which documents a node goes from and to, and whether it was and is in
    /// one without a window.
    fn documents_between(&self, old: Option<NodeId>, parent: NodeId, child: NodeId) -> Between {
        let root = self.doc.root();
        let made = |n: NodeId| self.made.get(&n).copied();
        let from = match old {
            // A fragment tells for what was in it.
            Some(old) => self.document_of(old),
            None => made(child).unwrap_or(root),
        };
        let inert = |n| self.inert.contains_key(&self.doc.composed_root_node(n));
        Between { from, to: self.document_of(parent), was: old.is_some_and(inert), is: inert(parent) }
    }

    /// Queues a reaction for each custom element in a tree.
    fn react_in(&mut self, root: NodeId, reaction: impl Fn(NodeId) -> Reaction) {
        let State { doc, index, .. } = self;
        each(doc, root, false, |n, _| {
            if index.is_custom(doc, n) {
                index.reactions.push_back(reaction(n));
            }
        });
    }

    /// Whether `child` may become a child of `parent`, a document, before
    /// `reference` or in place of `gone`: a document has at most one doctype,
    /// one element after it, and no text.
    pub(crate) fn check_document_child(
        &self,
        parent: NodeId,
        child: NodeId,
        reference: Option<NodeId>,
        gone: Option<NodeId>,
    ) -> Result<(), DomError> {
        let doc = &self.doc;
        let new = match doc.kind(child) {
            Some(NodeKind::DocumentFragment) => {
                if doc.children(child).any(|c| doc.is_text(c)) {
                    return Err(DomError::Hierarchy);
                }
                doc.children(child).filter(|&c| doc.is_element(c)).count()
            }
            Some(NodeKind::Element) => 1,
            Some(NodeKind::Text) => return Err(DomError::Hierarchy),
            _ => 0,
        };
        let stays = |c: NodeId| c != child && Some(c) != gone;
        let mut others = doc.children(parent).filter(|&c| stays(c));
        if new == 0 {
            if doc.kind(child) != Some(NodeKind::Doctype) {
                return Ok(());
            }
            // Before any element, and the only one.
            let before = doc.children(parent).take_while(|&c| Some(c) != reference);
            let late = before.filter(|&c| stays(c)).any(|c| doc.is_element(c));
            let second = others.any(|c| doc.kind(c) == Some(NodeKind::Doctype));
            return if late || second {
                Err(DomError::Hierarchy)
            } else {
                Ok(())
            };
        }
        // The doctype comes first.
        let early = reference.is_some_and(|r| {
            let after = std::iter::successors(Some(r), |&c| doc.next_sibling(c));
            after.filter(|&c| stays(c)).any(|c| doc.kind(c) == Some(NodeKind::Doctype))
        });
        if new > 1 || early || others.any(|c| doc.is_element(c)) {
            return Err(DomError::Hierarchy);
        }
        Ok(())
    }

    pub(crate) fn is_document(&self, node: NodeId) -> bool {
        node == self.doc.root() || !self.inert.is_empty() && self.inert.contains_key(&node)
    }

    /// `replaceChild`, whose checks come before anything changes.
    pub fn replace(&mut self, parent: NodeId, new: NodeId, old: NodeId) -> Result<(), DomError> {
        let doc = &self.doc;
        if matches!(
            doc.kind(parent),
            Some(NodeKind::Text | NodeKind::Comment | NodeKind::Doctype)
        ) || doc.kind(new) == Some(NodeKind::Document)
            || new == parent
            || doc.first_child(new).is_some() && doc.ancestors(parent).any(|a| a == new)
        {
            return Err(DomError::Hierarchy);
        }
        if doc.parent(old) != Some(parent) {
            return Err(DomError::NotAChild);
        }
        let mut next = doc.next_sibling(old);
        if next == Some(new) {
            next = doc.next_sibling(new);
        }
        if self.is_document(parent) {
            self.check_document_child(parent, new, next, Some(old))?;
        }
        // Take the old node out first, so that replacing the root element does
        // not look like a second one; put it back if the new one does not fit.
        let after = self.doc.next_sibling(old);
        self.detach(old);
        self.insert(parent, new, next).inspect_err(|_| {
            // Cannot fail: this restores the previous state.
            let _ = self.insert(parent, old, after);
        })
    }

    /// Takes a node out of its parent; it stays alive.
    pub fn detach(&mut self, child: NodeId) {
        let Some(parent) = self.doc.parent(child) else {
            return;
        };
        self.index.ensure(&self.doc, &mut self.wrappers);
        if self.observers.active() {
            let siblings = (self.doc.prev_sibling(child), self.doc.next_sibling(child));
            self.observers
                .children(&self.doc, parent, &[], &[child], siblings);
        }
        if self.log.is_on() {
            self.log.next = self.doc.next_sibling(child);
        }
        if !self.ranges.is_empty() {
            self.ranges.before_removal(&self.doc, parent, child);
        }
        let document = self.inert_document(child);
        let inside = document.is_some() && self.inert.contains_key(&self.doc.composed_root_node(child));
        // Those in the document are the most.
        let loose = document.is_none() && !self.index.bit(child) && self.is_windowless(child);
        // Cannot fail: a node with a parent is alive.
        let _ = self.doc.detach(child);
        if let Some((document, _)) = document {
            self.made.insert(child, document);
        } else if loose {
            self.loose.insert(child);
        }
        self.child_moved(child, Some(parent), None);
        self.record(MutationRecord::ChildRemoved { parent, child });
        if self.index.bit(child) {
            self.index
                .disconnect(&self.doc, &mut self.wrappers, child, parent);
        } else if inside && !self.index.custom.is_empty() {
            // Of a tree that the index does not know.
            self.react_in(child, Reaction::Disconnected);
        }
        policy::text_changed(self, parent);
        if self.has_live() {
            self.sweep_live();
        }
    }

    /// Frees a detached tree right away if script cannot reach any node of it.
    /// Otherwise the collection pass takes care of it.
    pub fn discard(&mut self, root: NodeId) {
        if self.collections.has_static_lists() || self.observers.has_records() {
            return;
        }
        // Often called for each of many small trees.
        let mut nodes = std::mem::take(&mut self.scratch);
        subtree(&self.doc, root, &mut nodes);
        let special = !self.pinned.is_empty() || !self.running.is_empty() || !self.kept.is_empty() || !self.editing.held().is_empty();
        let held = |n: &NodeId| {
            self.wrappers.get(*n).is_some()
                || (special
                    && (self.pinned.contains(n)
                        || self.running.contains(n)
                        || self.editing.held().contains(n)
                        || self.kept.contains(n)))
        };
        if !nodes.iter().any(held) {
            match &mut self.parsing {
                // Later, if it is still garbage then.
                Some(parsing) if parsing.holds_any(&nodes) => parsing.defer(root),
                _ => self.free(root, &nodes),
            }
        }
        if nodes.capacity() <= 1024 {
            nodes.clear();
            self.scratch = nodes;
        }
    }

    /// Frees a detached tree whose nodes (`nodes`) have no wrappers.
    pub fn free(&mut self, root: NodeId, nodes: &[NodeId]) {
        self.let_go(nodes);
        // Cannot fail: `root` is a live, detached node.
        let _ = self.doc.remove(root);
    }

    /// Forgets all about nodes that are about to go.
    pub fn let_go(&mut self, nodes: &[NodeId]) {
        if !self.ranges.is_empty() {
            self.ranges.freed(self.doc.root(), nodes);
        }
        if !self.inert.is_empty() {
            for node in nodes {
                self.made.remove(node);
                if self.inert.remove(node).is_some() {
                    // What it has made still has no window.
                    let loose = &mut self.loose;
                    self.made.retain(|made, document| {
                        let stays = document != node;
                        if !stays {
                            loose.insert(*made);
                        }
                        stays
                    });
                }
            }
        }
        if !self.loose.is_empty() {
            for node in nodes {
                self.loose.remove(node);
            }
        }
        self.mutations.note_freed(nodes);
        self.collections.freed(nodes);
        self.memo.freed(nodes);
        for &node in nodes {
            self.record(MutationRecord::Freed { node });
            if let Some(parsing) = &mut self.parsing {
                parsing.freed(node);
            }
            if !self.started_scripts.is_empty() {
                self.started_scripts.remove(&node);
            }
            self.force_async.remove(&node);
            if !self.made_as.is_empty() {
                self.made_as.remove(&node);
            }
            self.policy.forget(node);
            self.sheets.forget(node);
        }
        if self.layout.active() {
            for &node in nodes {
                self.layout.freed(node);
            }
        }
        if !self.slot_signals.is_empty() {
            self.slot_signals.retain(|slot| !nodes.contains(slot));
        }
        if self.observers.active()
            || !self.index.reactions.is_empty()
            || !self.index.queued.is_empty()
            || !self.index.arrived.is_empty()
        {
            self.forget_freed(nodes);
        }
    }

    /// Takes freed nodes out of all lists of nodes to be looked at.
    fn forget_freed(&mut self, nodes: &[NodeId]) {
        // The usual tree is small, and looking through it costs less than
        // hashing; a large one must not make this quadratic.
        let set: FastSet<NodeId> = if nodes.len() > 32 {
            nodes.iter().copied().collect()
        } else {
            FastSet::default()
        };
        let freed = |n: NodeId| {
            if nodes.len() > 32 {
                set.contains(&n)
            } else {
                nodes.contains(&n)
            }
        };
        self.observers.forget(freed);
        if !self.index.reactions.is_empty() {
            self.index.reactions.retain(|r| !freed(r.node()));
        }
        if !self.index.queued.is_empty() {
            self.index.queued.retain(|&n, _| !freed(n));
        }
        if !self.index.arrived.is_empty() {
            self.index.arrived.retain(|&n| !freed(n));
        }
    }

    /// Sets `textContent`.
    pub fn set_text_content(&mut self, node: NodeId, text: &str) -> Result<(), DomError> {
        match self.doc.kind(node) {
            Some(NodeKind::Text | NodeKind::Comment) => return self.set_data(node, text),
            Some(NodeKind::Element | NodeKind::DocumentFragment) => {}
            _ => return Ok(()),
        }
        let heard = self.observers.hears_children(&self.doc, node);
        let reused = self.reusable_text(node).filter(|_| !heard && !text.is_empty());
        if let Some(only) = reused {
            return self.set_data(only, text);
        }
        self.replace_all(node, |state| {
            if !text.is_empty() {
                let new = state.doc.create_text(text);
                state.insert(node, new, None)?;
            }
            Ok(())
        })
    }

    /// Empties a node and lets `put` fill it again with new nodes, which
    /// observers see as one change.
    pub fn replace_all(
        &mut self,
        node: NodeId,
        put: impl FnOnce(&mut State) -> Result<(), DomError>,
    ) -> Result<(), DomError> {
        if !self.observers.hears_children(&self.doc, node) {
            self.clear_children(node);
            return put(self);
        }
        let removed: Vec<NodeId> = self.doc.children(node).collect();
        self.observers.quiet = true;
        for &child in &removed {
            self.detach(child);
        }
        let result = put(self);
        self.observers.quiet = false;
        let added: Vec<NodeId> = self.doc.children(node).collect();
        if !(added.is_empty() && removed.is_empty()) {
            self.observers
                .children(&self.doc, node, &added, &removed, (None, None));
        }
        // They wait for the collection if a record has them.
        for child in removed {
            self.discard(child);
        }
        result
    }

    /// The text node that takes the new text when `textContent` is set: the
    /// node itself or its only child. Nobody can tell a reused one from a new
    /// one as long as script never saw it.
    #[inline]
    pub fn reusable_text(&self, node: NodeId) -> Option<NodeId> {
        match self.doc.kind(node)? {
            NodeKind::Text | NodeKind::Comment => Some(node),
            NodeKind::Element | NodeKind::DocumentFragment => {
                self.doc.first_child(node).filter(|&n| {
                    self.doc.is_text(n) && self.doc.next_sibling(n).is_none() && self.unseen(n)
                })
            }
            NodeKind::Document | NodeKind::Doctype => None,
        }
    }

    fn unseen(&self, node: NodeId) -> bool {
        self.wrappers.get(node).is_none() && !self.collections.has_static_lists()
    }

    /// Sets the data of a text or comment node.
    pub fn set_data(&mut self, node: NodeId, text: &str) -> Result<(), DomError> {
        if self.doc.text(node) == Some(text) && self.doc.raw_data(node).is_none() {
            // Ranges and observers notice all the same.
            if !self.ranges.is_empty() {
                self.ranges.text_replaced(node, 0, usize::MAX, 0);
                // Its own ranges, such as the selection, move as well.
                self.doc.set_text(node, text)?;
            }
            if self.observers.active() {
                self.observers.text(&self.doc, node, text.to_owned());
            }
            return Ok(());
        }
        if self.observers.active() {
            let old = self.doc.text(node).unwrap_or("").to_owned();
            self.observers.text(&self.doc, node, old);
        }
        self.doc.set_text(node, text)?;
        if !self.ranges.is_empty() {
            self.ranges.text_replaced(node, 0, usize::MAX, 0);
        }
        self.record(MutationRecord::Text { node });
        if let Some(parent) = self.doc.parent(node) {
            policy::text_changed(self, parent);
        }
        Ok(())
    }

    /// Whether setting an attribute to the value it has can have effects:
    /// custom elements and observers are told each time.
    #[inline(always)]
    pub fn hears_of_attributes(&self) -> bool {
        self.observers.active() || !self.index.custom.is_empty()
    }

    /// An empty target attribute can still have an explicit element reference.
    pub(crate) fn clears_target(&self, name: Atom, value: &str) -> bool {
        value.is_empty() && matches!(self.doc.atom_str(name), "popovertarget" | "commandfor")
    }

    pub fn set_attribute(&mut self, el: NodeId, name: Atom, value: &str) -> Result<(), DomError> {
        self.set_dom_attribute(el, name, value, None)
    }

    pub(crate) fn set_dom_attribute(
        &mut self, el: NodeId, name: Atom, value: &str, raw_id: Option<Vec<u16>>,
    ) -> Result<(), DomError> {
        if self.doc.attr(el, name) == Some(value)
            && (name != atoms::ID || self.doc.raw_id(el) == raw_id.as_deref())
        {
            // Nothing changes, but some want to hear of it all the same.
            if self.hears_of_attributes() || self.clears_target(name, value) {
                self.before_attribute(el, Namespace::None, name);
                self.log.old = None;
            }
            return Ok(());
        }
        self.index.ensure(&self.doc, &mut self.wrappers);
        let old_id = self.doc.id(el);
        self.before_attribute(el, Namespace::None, name);
        let lists = self.lists_with(el, name);
        let mode = (name == atoms::TYPE).then(|| self.doc.value_mode(el)).flatten();
        if let Some(units) = raw_id {
            self.doc.set_id_units(el, units)?;
        } else {
            self.doc.set_attr_ns(el, Namespace::None, name, value)?;
        }
        self.attribute_changed(el, name, old_id, lists);
        self.type_changed(el, mode)
    }

    pub fn remove_attribute(&mut self, el: NodeId, name: Atom) -> Result<(), DomError> {
        self.index.ensure(&self.doc, &mut self.wrappers);
        let old_id = self.doc.id(el);
        if self.doc.attr(el, name).is_none() {
            return Ok(());
        }
        self.before_attribute(el, Namespace::None, name);
        let lists = self.lists_with(el, name);
        let mode = (name == atoms::TYPE).then(|| self.doc.value_mode(el)).flatten();
        if self.doc.remove_attr_ns(el, Namespace::None, name)? {
            self.attribute_changed(el, name, old_id, lists);
        }
        self.type_changed(el, mode)
    }

    /// The type of an `<input>` is another one, which had this mode before; `None` if it is
    /// not about that. What was typed goes into the attribute if from now on nothing else
    /// counts, and never comes back by itself.
    fn type_changed(&mut self, el: NodeId, before: Option<ValueMode>) -> Result<(), DomError> {
        let (Some(before), Some(now)) = (before, self.doc.value_mode(el)) else { return Ok(()) };
        if before == now {
            return Ok(());
        }
        let Some(typed) = self.doc.typed_value(el).map(str::to_owned) else { return Ok(()) };
        self.doc.set_typed_value(el, None)?;
        // Styles and the layout hear of it even if the attribute stays as it is.
        self.record(MutationRecord::Attribute { element: el, name: atoms::VALUE });
        let into_attribute = matches!(now, ValueMode::Default | ValueMode::DefaultOn);
        if before == ValueMode::Value && into_attribute && !typed.is_empty() {
            self.set_attribute(el, atoms::VALUE, &typed)?;
        }
        Ok(())
    }

    /// `setAttributeNS`, with a namespace URL and a qualified name.
    pub fn set_attribute_ns(
        &mut self,
        el: NodeId,
        uri: &str,
        name: &str,
        value: &str,
    ) -> Result<(), DomError> {
        if uri.is_empty() {
            let name = self.doc.intern(name);
            return self.set_attribute(el, name, value);
        }
        self.index.ensure(&self.doc, &mut self.wrappers);
        let local = name.rsplit(':').next().unwrap_or(name);
        let atom = self.doc.intern(match Namespace::from_url(uri) {
            Some(_) => local,
            None => name,
        });
        let Some(known) = Namespace::from_url(uri) else {
            // It is one of its own, whatever its name means elsewhere.
            let doc = &self.doc;
            let there = doc.attrs(el).find(|a| {
                let name = doc.atom_str(a.name);
                a.namespace == Namespace::Other
                    && name.split_once(':').map_or(name, |n| n.1) == local
                    && doc.attr_namespace_uri(el, a.namespace, a.name) == Some(uri)
            });
            if let Some(there) = there.map(|a| a.name) {
                return self.set_other_attribute(el, there, value);
            }
            self.tell_of(el, Namespace::Other, atom, uri);
            self.doc.set_attr_qualified(el, uri, name, value)?;
            self.record(MutationRecord::Attribute { element: el, name: atom });
            return Ok(());
        };
        self.before_attribute(el, known, atom);
        let lists = self.lists_with(el, atom);
        self.doc.set_attr_qualified(el, uri, name, value)?;
        self.attribute_changed(el, atom, self.doc.id(el), lists);
        Ok(())
    }

    /// Changes an attribute in a namespace that `lean_dom` does not know.
    pub fn set_other_attribute(&mut self, el: NodeId, name: Atom, value: &str) -> Result<(), DomError> {
        self.index.ensure(&self.doc, &mut self.wrappers);
        let uri = self.doc.attr_namespace_uri(el, Namespace::Other, name).unwrap_or("").to_owned();
        self.tell_of(el, Namespace::Other, name, &uri);
        self.doc.set_attr_ns(el, Namespace::Other, name, value)?;
        self.record(MutationRecord::Attribute { element: el, name });
        Ok(())
    }

    /// Removes an attribute by the namespace it is stored with.
    pub fn remove_attribute_ns(
        &mut self,
        el: NodeId,
        ns: Namespace,
        name: Atom,
    ) -> Result<(), DomError> {
        if ns == Namespace::None {
            return self.remove_attribute(el, name);
        }
        self.index.ensure(&self.doc, &mut self.wrappers);
        if ns == Namespace::Other {
            if self.doc.attr_ns(el, ns, name).is_some() {
                let uri = self.doc.attr_namespace_uri(el, ns, name).unwrap_or("").to_owned();
                self.tell_of(el, ns, name, &uri);
                self.doc.remove_attr_ns(el, ns, name)?;
                self.record(MutationRecord::Attribute { element: el, name });
            }
            return Ok(());
        }
        self.before_attribute(el, ns, name);
        let lists = self.lists_with(el, name);
        if self.doc.remove_attr_ns(el, ns, name)? {
            self.attribute_changed(el, name, self.doc.id(el), lists);
        }
        Ok(())
    }

    /// Tells observers and custom elements about a change to come.
    fn before_attribute(&mut self, el: NodeId, ns: Namespace, name: Atom) {
        if name == atoms::IS && !self.made_as.contains_key(&el) {
            // Only what it was made with counts.
            let is = self.doc.attr(el, name).map(Into::into);
            self.made_as.insert(el, is);
        }
        if self.log.is_on() {
            self.log.old = self.doc.attr(el, name).map(Into::into);
        }
        if ns == Namespace::None && self.controls_follow(el, name) {
            self.index.reactions.push_back(Reaction::Attribute(el, name, None, None));
        }
        if (name == atoms::WIDTH || name == atoms::HEIGHT)
            && !self.canvases.is_empty()
            && self.doc.tag(el) == Some(atoms::CANVAS)
        {
            // Clears it, once this is over.
            let old = self.doc.attr(el, name).map(str::to_owned);
            self.index
                .reactions
                .push_back(Reaction::Attribute(el, name, old, None));
        }
        if ns == Namespace::None && name == atoms::OPEN && self.is_plain_details(el) {
            // Tells whether it is another state, and closes others.
            let old = self.doc.attr(el, name).map(str::to_owned);
            self.index.reactions.push_back(Reaction::Attribute(el, name, old, None));
        }
        self.tell_of(el, ns, name, ns.url());
    }

    /// A `<details>` of which `tell_of` does not tell the prelude.
    fn is_plain_details(&self, el: NodeId) -> bool {
        self.doc.tag(el) == Some(atoms::DETAILS)
            && self.doc.is_html_element(el)
            && !self.index.custom.contains(&atoms::DETAILS)
    }

    /// Whether the prelude has to hear of an attribute of a button or an input: writing one
    /// that names another element forgets which one script has set, also if the text stays the
    /// same, and what is typed is sanitized again by the new limits.
    fn controls_follow(&self, el: NodeId, name: Atom) -> bool {
        let tag = self.doc.tag(el);
        let input = tag == Some(atoms::INPUT);
        if !input && tag != Some(atoms::BUTTON) {
            return false;
        }
        // `tell_of` tells it of those already. Twice would be one callback too many.
        if tag.is_some_and(|t| self.index.custom.contains(&t)) {
            return false;
        }
        if input && name == atoms::TYPE {
            return true;
        }
        match self.doc.atom_str(name) {
            "popovertarget" | "commandfor" => true,
            "min" | "max" | "step" | "multiple" | "value" | "alpha" | "colorspace" => {
                input && self.doc.typed_value(el).is_some()
            }
            _ => false,
        }
    }

    /// The part for observers and custom elements, for any attribute.
    fn tell_of(&mut self, el: NodeId, ns: Namespace, name: Atom, uri: &str) {
        let custom = !self.index.custom.is_empty()
            && self
                .doc
                .tag(el)
                .is_some_and(|t| self.index.custom.contains(&t));
        if !custom && !self.observers.active() {
            return;
        }
        let old = self.doc.attr_ns(el, ns, name).map(str::to_owned);
        let space = (ns != Namespace::None).then(|| self.doc.intern(uri));
        let name = match self.doc.atom_str(name).split_once(':') {
            Some((_, local)) if ns == Namespace::Other => {
                let local = local.to_owned();
                self.doc.intern(&local)
            }
            _ => name,
        };
        if custom {
            self.index
                .reactions
                .push_back(Reaction::Attribute(el, name, old.clone(), space));
        }
        self.observers.attribute(&self.doc, el, name, space, old);
    }

    /// Which collections an element is in for its attribute, before that
    /// changes.
    fn lists_with(&self, el: NodeId, name: Atom) -> u32 {
        if matches!(name, atoms::CLASS | atoms::HREF | atoms::NAME) {
            self.collections.with_attribute(&self.doc, el, name)
        } else {
            0
        }
    }

    fn attribute_changed(&mut self, el: NodeId, name: Atom, old_id: Option<Atom>, lists: u32) {
        if name == atoms::ASYNC && self.doc.tag(el) == Some(atoms::SCRIPT) {
            self.force_async.insert(el, false);
        }
        if name == atoms::CLASS {
            let before = self.index.class_version;
            self.collections.class_changed(&self.doc, before, el, lists);
            self.index.class_version += 1;
        } else if name == atoms::ID && self.index.bit(el) && !in_shadow_tree(&self.doc, el) {
            if let Some(old) = old_id {
                self.index.remove_id(old, el);
            }
            if let Some(new) = self.doc.id(el) {
                self.index.add_id(new, el);
            }
        }
        if matches!(name, atoms::NAME | atoms::ID | atoms::TYPE | atoms::FORM) {
            self.index.radio_version += 1;
        }
        if name == atoms::NAME || name == atoms::ID {
            self.name_version += 1;
        }
        if name == atoms::HREF || name == atoms::NAME {
            self.collections.attribute_changed(&self.doc, name, el, lists);
        }
        if (name == atoms::SRC || name == atoms::HREF)
            && matches!(self.doc.tag(el), Some(atoms::SCRIPT | atoms::LINK))
            && self.index.bit(el)
        {
            self.index.arrived.push(el);
        }
        if name == atoms::HREF && self.doc.tag(el) == Some(atoms::BASE) {
            self.base = None;
            if self.policy.on && self.index.bit(el) {
                self.index.arrived.push(el);
            }
        } else if name == atoms::NONCE {
            policy::nonce_changed(self, el);
        } else if self.doc.tag(el) == Some(atoms::META) && self.index.bit(el) {
            self.index.arrived.push(el);
        }
        self.record(MutationRecord::Attribute { element: el, name });
    }

    /// Parses markup for `innerHTML` and friends. Scripts in it never run.
    /// With `shadows`, templates may declare shadow roots.
    pub fn parse_markup(
        &mut self,
        context: NodeId,
        html: &str,
        scripts: bool,
        shadows: bool,
    ) -> Vec<NodeId> {
        // Text without markup is common and needs no parser.
        let nodes = if shadows {
            let limits = lean_dom::ParseLimits::default();
            let made = self
                .doc
                .parse_fragment_with_shadow_roots(context, html, &limits);
            made.nodes
        } else if self.doc.is_html_element(context)
            && !html
                .bytes()
                .any(|b| matches!(b, b'<' | b'&' | b'\r' | b'\0'))
            && matches!(
                self.doc.tag(context),
                Some(atoms::DIV | atoms::SPAN | atoms::P | atoms::A | atoms::BUTTON | atoms::LI)
            )
        {
            if html.is_empty() {
                Vec::new()
            } else {
                vec![self.doc.create_text(html)]
            }
        } else {
            self.doc.parse_fragment(context, html)
        };
        if !scripts && crate::markup::may_have_script(html) {
            self.never_run(&nodes);
        }
        nodes
    }

    /// The document without a window that a node is in, and whether that is an
    /// XML document.
    #[inline]
    pub fn inert_document(&self, node: NodeId) -> Option<(NodeId, bool)> {
        if self.inert.is_empty() {
            return None;
        }
        let root = self.doc.root_node(node);
        let document = match self.inert.contains_key(&root) {
            true => root,
            false => *self.made.get(&root)?,
        };
        self.inert.get(&document).map(|d| (document, d.mime != crate::state::HTML))
    }

    /// The document a node belongs to.
    pub fn document_of(&self, node: NodeId) -> NodeId {
        self.inert_document(node).map_or(self.doc.root(), |d| d.0)
    }

    /// The content type of a document.
    pub fn content_type(&self, document: NodeId) -> &'static str {
        if let Some(inert) = self.inert.get(&document) {
            return inert.mime;
        }
        if self.doc.is_html_document() {
            return crate::state::HTML;
        }
        match self.root_element(document).and_then(|e| self.doc.namespace(e)) {
            Some(Namespace::Html) => "application/xhtml+xml",
            Some(Namespace::Svg) => "image/svg+xml",
            _ => "application/xml",
        }
    }

    /// The root element of this document.
    pub fn root_element(&self, document: NodeId) -> Option<NodeId> {
        match self.inert.is_empty() || document == self.doc.root() {
            true => self.doc.document_element(),
            false => self.doc.first_element_child(document),
        }
    }

    /// Whether names of elements and attributes keep their case here.
    pub fn keeps_case(&self, node: NodeId) -> bool {
        match self.inert_document(node) {
            Some((_, xml)) => xml,
            None => !self.doc.is_html_document(),
        }
    }

    /// Notes which document a new node is for.
    #[inline]
    pub fn made_in(&mut self, document: NodeId, node: NodeId) {
        // createElement and createElementNS come here, the parser does not.
        if self.doc.tag(node) == Some(atoms::SCRIPT) && self.doc.is_html_element(node) {
            self.force_async.insert(node, true);
        }
        if !self.inert.is_empty() && self.inert.contains_key(&document) {
            self.made.insert(node, document);
        }
    }

    /// Whether the markup of a node is XML.
    #[inline]
    pub fn is_xml(&self, node: NodeId) -> bool {
        self.inert_document(node).is_some_and(|d| d.1)
    }

    /// Scripts in the trees never run.
    pub fn never_run(&mut self, nodes: &[NodeId]) {
        let doc = &self.doc;
        for &n in nodes {
            each(doc, n, false, |s, _| {
                if doc.tag(s) == Some(atoms::SCRIPT) {
                    self.started_scripts.insert(s);
                }
            });
        }
    }

    /// Inserts parsed nodes before `reference`.
    pub fn insert_all(
        &mut self,
        parent: NodeId,
        nodes: Vec<NodeId>,
        reference: Option<NodeId>,
    ) -> Result<(), DomError> {
        if let [only] = nodes[..] {
            return self
                .insert(parent, only, reference)
                .inspect_err(|_| self.free_tree(only));
        }
        if nodes.is_empty() {
            return Ok(());
        }
        let fragment = self.doc.create_fragment();
        for n in nodes {
            self.doc.append_child(fragment, n)?;
        }
        let result = self.insert(parent, fragment, reference);
        // Empty now, unless the nodes do not belong there.
        self.free_tree(fragment);
        result
    }

    /// Frees a detached tree that script never saw.
    pub fn free_tree(&mut self, root: NodeId) {
        let mut nodes = Vec::new();
        subtree(&self.doc, root, &mut nodes);
        self.free(root, &nodes);
    }

    /// Removes all children.
    pub fn clear_children(&mut self, node: NodeId) {
        while let Some(child) = self.doc.first_child(node) {
            self.detach(child);
            self.discard(child);
        }
    }

    /// `cloneNode`. Iterative, so depth is not limited by the stack.
    pub fn clone_node(&mut self, node: NodeId, deep: bool) -> Result<NodeId, CloneError> {
        if self.doc.is_shadow_root(node) {
            return Err(CloneError::Document);
        }
        let root = self.clone_one(node)?;
        let mut todo = Vec::new();
        self.clone_shadow(node, root, &mut todo);
        self.clone_children(node, root, deep, todo)
            .inspect_err(|_| self.free_tree(root))?;
        // The contents of templates belong to a document without definitions.
        let from = self.doc.composed_root_node(node);
        if !self.index.custom.is_empty() && self.doc.template_host(from).is_none() {
            let (doc, index) = (&self.doc, &mut self.index);
            each(doc, root, false, |n, _| {
                if index.is_custom(doc, n) {
                    index.reactions.push_back(Reaction::Copied(n));
                }
            });
        }
        Ok(root)
    }

    /// Gives the copy of a host a shadow root of its own, if it may be copied.
    /// What is in it is still to be done.
    fn clone_shadow(&mut self, from: NodeId, to: NodeId, todo: &mut Vec<(NodeId, NodeId)>) {
        if !self.doc.has_shadow_roots() {
            return;
        }
        let Some(root) = self.doc.shadow_root(from) else {
            return;
        };
        let info = self.doc.shadow_root_info(root);
        if let Some(info) = info.filter(|i| i.init.clonable) {
            if let Ok(copy) = self.doc.attach_shadow(to, info.init) {
                todo.push((root, copy));
            }
        }
    }

    fn clone_children(
        &mut self,
        node: NodeId,
        root: NodeId,
        deep: bool,
        mut todo: Vec<(NodeId, NodeId)>,
    ) -> Result<(), CloneError> {
        if self.started_scripts.contains(&node) {
            self.started_scripts.insert(root);
        }
        // (original, copy) pairs whose children are still to be copied.
        if deep {
            todo.push((node, root));
        }
        while let Some((from, to)) = todo.pop() {
            let mut child = self.doc.first_child(from);
            while let Some(c) = child {
                let copy = self.clone_one(c)?;
                if self.started_scripts.contains(&c) {
                    self.started_scripts.insert(copy);
                }
                // Cannot fail: same parent/child kinds as the original.
                let _ = self.doc.append_child(to, copy);
                self.clone_shadow(c, copy, &mut todo);
                if self.doc.first_child(c).is_some() || self.doc.template_contents(c).is_some() {
                    todo.push((c, copy));
                }
                child = self.doc.next_sibling(c);
            }
            if let (Some(a), Some(b)) = (
                self.doc.template_contents(from),
                self.doc.template_contents(to),
            ) {
                todo.push((a, b));
            }
        }
        Ok(())
    }

    /// Copies one node without children.
    pub fn clone_one(&mut self, node: NodeId) -> Result<NodeId, CloneError> {
        let copy = self.copy_one(node)?;
        if let Some(is) = self.made_as.get(&node) {
            let is = is.clone();
            self.made_as.insert(copy, is);
        }
        Ok(copy)
    }

    fn copy_one(&mut self, node: NodeId) -> Result<NodeId, CloneError> {
        if !self.may_create(1) {
            return Err(CloneError::TooManyNodes);
        }
        let hidden = self.policy.on.then(|| policy::nonce(self, node).to_owned());
        let doc = &mut self.doc;
        Ok(match doc.kind(node).ok_or(CloneError::Document)? {
            NodeKind::Document => return Err(CloneError::Document),
            NodeKind::Doctype => {
                let data = doc.doctype(node).cloned().unwrap_or_default();
                doc.create_doctype(data)
            }
            NodeKind::DocumentFragment => doc.create_fragment(),
            NodeKind::Text | NodeKind::Comment => doc.clone_node(node, false),
            NodeKind::Element => {
                let (Some(namespace), Some(tag)) = (doc.namespace(node), doc.tag(node)) else {
                    return Err(CloneError::Document);
                };
                let prefix = doc.prefix(node).map(|p| format!("{p}:"));
                let uri = doc.namespace_uri(node).unwrap_or("");
                let rare = prefix.is_some() || (namespace == Namespace::None && !uri.is_empty());
                let copy = if rare {
                    let name = prefix.unwrap_or_default() + doc.atom_str(tag);
                    let uri = uri.to_owned();
                    doc.create_element_qualified(&uri, &name)
                } else {
                    doc.create_element_ns(namespace, tag)
                };
                let attrs: Vec<(Namespace, Atom, String)> = doc
                    .attrs(node)
                    .map(|a| (a.namespace, a.name, a.value.to_owned()))
                    .collect();
                for (ns, name, mut value) in attrs {
                    if let (Namespace::None, atoms::NONCE, Some(nonce)) = (ns, name, &hidden) {
                        value.clone_from(nonce);
                    }
                    let uri = match ns {
                        Namespace::Other => doc.attr_namespace_uri(node, ns, name),
                        _ => None,
                    };
                    // Cannot fail: `copy` is a live element.
                    let _ = match uri.map(str::to_owned) {
                        Some(uri) => {
                            let name = doc.atom_str(name).to_owned();
                            doc.set_attr_qualified(copy, &uri, &name, &value)
                        }
                        None => doc.set_attr_ns(copy, ns, name, &value),
                    };
                }
                if let Some(units) = doc.raw_id(node).map(<[u16]>::to_vec) {
                    let _ = doc.set_id_units(copy, units);
                }
                if let Some(typed) = doc.typed_value(node).map(str::to_owned) {
                    let _ = doc.set_typed_value(copy, Some(&typed));
                }
                self.policy.copy_touched(node, copy);
                copy
            }
        })
    }
}
