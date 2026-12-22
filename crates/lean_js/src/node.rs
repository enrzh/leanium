//! DOM operations on [`State`]: the document plus everything that has to stay
//! in step with it (connectedness, id index, caches, the mutation record).
//! Nothing here touches V8 beyond dropping cached handles.

use std::collections::hash_map::Entry;
use std::collections::HashMap;

use lean_dom::{atoms, Atom, Document, DomError, Namespace, NodeId, NodeKind};

use crate::mutation::MutationRecord;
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
    ids: Option<HashMap<Atom, IdEntry>>,
    /// Counts child list changes; validates cached collections.
    pub tree_version: u64,
    /// Counts changes of class attributes.
    pub class_version: u64,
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

    fn ensure(&mut self, doc: &Document, wrappers: &mut WrapperTable) {
        if self.valid {
            return;
        }
        self.valid = true;
        self.connected.clear();
        wrappers.detached = wrappers.len();
        self.connect(doc, wrappers, doc.root());
    }

    fn bit(&self, node: NodeId) -> bool {
        let i = node.index();
        self.connected
            .get(i / 64)
            .is_some_and(|w| w >> (i % 64) & 1 != 0)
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

    fn connect(&mut self, doc: &Document, wrappers: &mut WrapperTable, root: NodeId) {
        for n in std::iter::once(root).chain(doc.descendants(root)) {
            self.set_bit(n, true);
            wrappers.detached -= wrappers.get(n).is_some() as usize;
            if let Some(id) = doc.id(n) {
                self.add_id(id, n);
            }
        }
    }

    fn disconnect(&mut self, doc: &Document, wrappers: &mut WrapperTable, root: NodeId) {
        for n in std::iter::once(root).chain(doc.descendants(root)) {
            self.set_bit(n, false);
            wrappers.detached += wrappers.get(n).is_some() as usize;
            if let Some(id) = doc.id(n) {
                self.remove_id(id, n);
            }
        }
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
            entry.count -= 1;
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
            + self.ids.as_ref().map_or(0, |m| {
                m.capacity() * (std::mem::size_of::<(Atom, IdEntry)>() + 1)
            })
    }
}

/// Appends a node and everything below it, including template contents.
pub(crate) fn subtree(doc: &Document, root: NodeId, out: &mut Vec<NodeId>) {
    let mut roots = vec![root];
    while let Some(root) = roots.pop() {
        for n in std::iter::once(root).chain(doc.descendants(root)) {
            out.push(n);
            roots.extend(doc.template_contents(n));
        }
    }
}

impl State {
    pub fn is_connected(&mut self, node: NodeId) -> bool {
        self.index.ensure(&self.doc, &mut self.wrappers);
        self.index.bit(node)
    }

    /// `getElementById` on the document.
    pub fn element_by_id(&mut self, id: Atom) -> Option<NodeId> {
        self.index.ensure(&self.doc, &mut self.wrappers);
        let State { doc, index, .. } = self;
        let ids = index.ids.get_or_insert_with(|| {
            let mut ids: HashMap<Atom, IdEntry> = HashMap::new();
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

    /// `insertBefore`/`appendChild`, with the checks of the DOM standard that
    /// `lean_dom` leaves to its callers.
    pub fn insert(
        &mut self,
        parent: NodeId,
        child: NodeId,
        reference: Option<NodeId>,
    ) -> Result<(), DomError> {
        self.index.ensure(&self.doc, &mut self.wrappers);
        if parent == self.doc.root() {
            self.check_document_child(child)?;
        }
        let fragment = self.doc.kind(child) == Some(NodeKind::DocumentFragment);
        let moved: Vec<NodeId> = if fragment {
            self.doc.children(child).collect()
        } else {
            Vec::new()
        };
        let old_parent = self.doc.parent(child);
        self.doc.insert_before(parent, child, reference)?;
        self.index.tree_version += 1;
        if fragment {
            for n in moved {
                self.inserted(child.into(), parent, n);
            }
        } else {
            self.inserted(old_parent, parent, child);
        }
        Ok(())
    }

    /// Bookkeeping after `child` moved from `old` to `parent`.
    fn inserted(&mut self, old: Option<NodeId>, parent: NodeId, child: NodeId) {
        if let Some(old) = old {
            self.mutations
                .push(MutationRecord::ChildRemoved { parent: old, child });
        }
        self.mutations
            .push(MutationRecord::ChildInserted { parent, child });
        match (self.index.bit(child), self.index.bit(parent)) {
            (false, true) => self.index.connect(&self.doc, &mut self.wrappers, child),
            (true, false) => self.index.disconnect(&self.doc, &mut self.wrappers, child),
            // Moved inside the document: order may have changed, which only
            // matters for duplicate ids, and those are looked up by a walk.
            _ => {}
        }
    }

    /// A document has at most one element child.
    fn check_document_child(&self, child: NodeId) -> Result<(), DomError> {
        let doc = &self.doc;
        let new = match doc.kind(child) {
            Some(NodeKind::DocumentFragment) => {
                doc.children(child).filter(|&c| doc.is_element(c)).count()
            }
            Some(NodeKind::Element) => 1,
            _ => 0,
        };
        let other = doc.document_element().filter(|&e| e != child).is_some();
        if new + other as usize > 1 && new > 0 {
            return Err(DomError::Hierarchy);
        }
        Ok(())
    }

    /// Takes a node out of its parent; it stays alive.
    pub fn detach(&mut self, child: NodeId) {
        let Some(parent) = self.doc.parent(child) else {
            return;
        };
        self.index.ensure(&self.doc, &mut self.wrappers);
        // Cannot fail: a node with a parent is alive.
        let _ = self.doc.detach(child);
        self.index.tree_version += 1;
        self.mutations
            .push(MutationRecord::ChildRemoved { parent, child });
        if self.index.bit(child) {
            self.index.disconnect(&self.doc, &mut self.wrappers, child);
        }
    }

    /// Frees a detached tree right away if script cannot reach any node of it.
    /// Otherwise the collection pass takes care of it.
    pub fn discard(&mut self, root: NodeId) {
        if self.collections.has_static_lists() {
            return;
        }
        let mut nodes = Vec::new();
        subtree(&self.doc, root, &mut nodes);
        if nodes.iter().all(|&n| self.wrappers.get(n).is_none()) {
            self.free(root, &nodes);
        }
    }

    /// Frees a detached tree whose nodes (`nodes`) have no wrappers.
    pub fn free(&mut self, root: NodeId, nodes: &[NodeId]) {
        for &node in nodes {
            self.mutations.push(MutationRecord::Freed { node });
        }
        self.strings.forget_values();
        // Cannot fail: `root` is a live, detached node.
        let _ = self.doc.remove(root);
    }

    /// Sets `textContent`.
    pub fn set_text_content(&mut self, node: NodeId, text: &str) -> Result<(), DomError> {
        match self.doc.kind(node) {
            Some(NodeKind::Text | NodeKind::Comment) => return self.set_data(node, text),
            Some(NodeKind::Element | NodeKind::DocumentFragment) => {}
            _ => return Ok(()),
        }
        if let (Some(first), true) = (
            self.doc.first_child(node),
            self.doc.first_child(node) == self.doc.last_child(node),
        ) {
            // Nobody can tell a reused text node from a new one as long as
            // script never saw it.
            if self.doc.is_text(first) && !text.is_empty() && self.unseen(first) {
                return self.set_data(first, text);
            }
        }
        while let Some(child) = self.doc.last_child(node) {
            self.detach(child);
            self.discard(child);
        }
        if !text.is_empty() {
            let new = self.doc.create_text(text);
            self.insert(node, new, None)?;
        }
        Ok(())
    }

    fn unseen(&self, node: NodeId) -> bool {
        self.wrappers.get(node).is_none() && !self.collections.has_static_lists()
    }

    /// Sets the data of a text or comment node.
    pub fn set_data(&mut self, node: NodeId, text: &str) -> Result<(), DomError> {
        if self.doc.text(node) == Some(text) {
            return Ok(());
        }
        self.doc.set_text(node, text)?;
        self.mutations.push(MutationRecord::Text { node });
        Ok(())
    }

    pub fn set_attribute(&mut self, el: NodeId, name: Atom, value: &str) -> Result<(), DomError> {
        if self.doc.attr(el, name) == Some(value) {
            return Ok(());
        }
        self.index.ensure(&self.doc, &mut self.wrappers);
        let old_id = self.doc.id(el);
        self.doc.set_attr_ns(el, Namespace::None, name, value)?;
        self.attribute_changed(el, name, old_id);
        Ok(())
    }

    pub fn remove_attribute(&mut self, el: NodeId, name: Atom) -> Result<(), DomError> {
        self.index.ensure(&self.doc, &mut self.wrappers);
        let old_id = self.doc.id(el);
        if self.doc.remove_attr_ns(el, Namespace::None, name)? {
            self.attribute_changed(el, name, old_id);
        }
        Ok(())
    }

    fn attribute_changed(&mut self, el: NodeId, name: Atom, old_id: Option<Atom>) {
        self.strings.forget_attr(el, name);
        if name == atoms::CLASS {
            self.index.class_version += 1;
        } else if name == atoms::ID && self.index.bit(el) {
            if let Some(old) = old_id {
                self.index.remove_id(old, el);
            }
            if let Some(new) = self.doc.id(el) {
                self.index.add_id(new, el);
            }
        }
        self.mutations
            .push(MutationRecord::Attribute { element: el, name });
    }

    /// `cloneNode`. Iterative, so depth is not limited by the stack.
    pub fn clone_node(&mut self, node: NodeId, deep: bool) -> Option<NodeId> {
        let root = self.clone_one(node)?;
        if !deep {
            return Some(root);
        }
        // (original, copy) pairs whose children are still to be copied.
        let mut todo = vec![(node, root)];
        while let Some((from, to)) = todo.pop() {
            let mut child = self.doc.first_child(from);
            while let Some(c) = child {
                let copy = self.clone_one(c)?;
                // Cannot fail: same parent/child kinds as the original.
                let _ = self.doc.append_child(to, copy);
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
        Some(root)
    }

    /// Copies one node without children. `None` for documents.
    fn clone_one(&mut self, node: NodeId) -> Option<NodeId> {
        let doc = &mut self.doc;
        Some(match doc.kind(node)? {
            NodeKind::Document => return None,
            NodeKind::Doctype => {
                let data = doc.doctype(node).cloned().unwrap_or_default();
                doc.create_doctype(data)
            }
            NodeKind::DocumentFragment => doc.create_fragment(),
            NodeKind::Text => {
                let text = doc.text(node).unwrap_or("").to_owned();
                doc.create_text(&text)
            }
            NodeKind::Comment => {
                let text = doc.text(node).unwrap_or("").to_owned();
                doc.create_comment(&text)
            }
            NodeKind::Element => {
                let copy = doc.create_element_ns(doc.namespace(node)?, doc.tag(node)?);
                let attrs: Vec<(Namespace, Atom, String)> = doc
                    .attrs(node)
                    .map(|a| (a.namespace, a.name, a.value.to_owned()))
                    .collect();
                for (ns, name, value) in attrs {
                    // Cannot fail: `copy` is a live element.
                    let _ = doc.set_attr_ns(copy, ns, name, &value);
                }
                copy
            }
        })
    }
}
