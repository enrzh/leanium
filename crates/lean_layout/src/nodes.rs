//! The nodes of a page in the order they are laid out: of a document whose
//! shadow trees are styled the flat tree, else the document's own.

use lean_dom::{Descendants, Document, FlatDescendants, NodeId, SlotAssignment};

/// How to get from node to node. Costs next to nothing without shadow trees.
#[derive(Clone, Copy)]
pub struct Nodes<'a> {
    pub doc: &'a Document,
    pub flat: bool,
}

impl<'a> Nodes<'a> {
    /// `None` also for what is not shown.
    #[inline]
    pub fn parent(&self, n: NodeId) -> Option<NodeId> {
        match self.flat {
            false => self.doc.parent(n),
            true => self.doc.flat_parent(n),
        }
    }

    /// From the parent up.
    pub fn ancestors(self, n: NodeId) -> impl Iterator<Item = NodeId> + 'a {
        std::iter::successors(self.parent(n), move |n| self.parent(*n))
    }

    pub fn children(&self, n: NodeId) -> impl Iterator<Item = NodeId> + 'a {
        let own = (!self.flat).then(|| self.doc.children(n));
        let flat = self.flat.then(|| self.doc.flat_children(n));
        own.into_iter().flatten().chain(flat.into_iter().flatten())
    }

    /// Everything inside of a node.
    pub fn descendants(&self, n: NodeId) -> Inside<'a> {
        match self.flat {
            false => Inside::Own(self.doc.descendants(n)),
            true => Inside::Flat(self.doc.flat_descendants(n)),
        }
    }

    /// The slot that shows a node which is not inside of it.
    fn slot(&self, n: NodeId) -> Option<NodeId> {
        self.doc.assigned_slot(n).filter(|_| self.flat)
    }

    #[inline]
    pub fn next(&self, n: NodeId) -> Option<NodeId> {
        match self.flat {
            false => self.doc.next_sibling(n),
            true => self.beside(
                n,
                |n| self.doc.next_sibling(n),
                |mut all| {
                    all.find(|k| *k == n);
                    all.next()
                },
            ),
        }
    }

    #[inline]
    pub fn prev(&self, n: NodeId) -> Option<NodeId> {
        match self.flat {
            false => self.doc.prev_sibling(n),
            true => self.beside(
                n,
                |n| self.doc.prev_sibling(n),
                |mut all| {
                    all.rfind(|k| *k == n);
                    all.next_back()
                },
            ),
        }
    }

    /// The next one by `step` that is shown by the same slot, if any.
    fn beside(
        &self,
        n: NodeId,
        step: impl Fn(NodeId) -> Option<NodeId>,
        search: impl Fn(lean_dom::FlatChildren) -> Option<NodeId>,
    ) -> Option<NodeId> {
        let Some(slot) = self.slot(n) else {
            return step(n);
        };
        let root = self.doc.containing_shadow_root(slot);
        let info = root.and_then(|r| self.doc.shadow_root_info(r));
        if info.is_some_and(|i| i.init.slot_assignment == SlotAssignment::Manual) {
            // In any order.
            return search(self.doc.flat_children(slot));
        }
        let mut at = step(n);
        while let Some(k) = at.filter(|k| self.doc.assigned_slot(*k) != Some(slot)) {
            at = step(k);
        }
        at
    }
}

/// See [`Nodes::descendants`].
pub enum Inside<'a> {
    Own(Descendants<'a>),
    Flat(FlatDescendants<'a>),
}

impl Iterator for Inside<'_> {
    type Item = NodeId;

    #[inline]
    fn next(&mut self) -> Option<NodeId> {
        match self {
            Inside::Own(i) => i.next(),
            Inside::Flat(i) => i.next(),
        }
    }
}
