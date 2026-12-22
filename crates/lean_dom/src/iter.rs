//! Tree iterators.

use std::collections::HashMap;

use crate::document::{Document, NodeId};

/// Children of a node; see [`Document::children`].
#[derive(Clone, Debug)]
pub struct Children<'a> {
    doc: &'a Document,
    ends: Option<(NodeId, NodeId)>,
}

impl<'a> Children<'a> {
    pub(crate) fn new(doc: &'a Document, id: NodeId) -> Self {
        Children {
            doc,
            ends: doc.first_child(id).zip(doc.last_child(id)),
        }
    }
}

impl Iterator for Children<'_> {
    type Item = NodeId;

    fn next(&mut self) -> Option<NodeId> {
        let (front, back) = self.ends?;
        self.ends = if front == back {
            None
        } else {
            self.doc.next_sibling(front).zip(Some(back))
        };
        Some(front)
    }
}

impl DoubleEndedIterator for Children<'_> {
    fn next_back(&mut self) -> Option<NodeId> {
        let (front, back) = self.ends?;
        self.ends = if front == back {
            None
        } else {
            Some(front).zip(self.doc.prev_sibling(back))
        };
        Some(back)
    }
}

/// Ancestors of a node, nearest first; see [`Document::ancestors`].
#[derive(Clone, Debug)]
pub struct Ancestors<'a> {
    doc: &'a Document,
    next: Option<NodeId>,
}

impl<'a> Ancestors<'a> {
    pub(crate) fn new(doc: &'a Document, id: NodeId) -> Self {
        Ancestors {
            doc,
            next: doc.parent(id),
        }
    }
}

impl Iterator for Ancestors<'_> {
    type Item = NodeId;

    fn next(&mut self) -> Option<NodeId> {
        let id = self.next?;
        self.next = self.doc.parent(id);
        Some(id)
    }
}

/// Descendants in document order; see [`Document::descendants`].
#[derive(Clone, Debug)]
pub struct Descendants<'a> {
    doc: &'a Document,
    root: NodeId,
    next: Option<NodeId>,
}

impl<'a> Descendants<'a> {
    pub(crate) fn new(doc: &'a Document, root: NodeId) -> Self {
        Descendants {
            doc,
            root,
            next: doc.first_child(root),
        }
    }

    /// Continues after the subtree of `id`, a node this iterator has yielded.
    /// Call it right after `next` returned `id` to skip what is below it.
    pub fn skip_subtree(&mut self, id: NodeId) {
        self.next = self.after(id);
    }

    fn after(&self, id: NodeId) -> Option<NodeId> {
        let mut cur = id;
        while cur != self.root {
            if let Some(s) = self.doc.next_sibling(cur) {
                return Some(s);
            }
            cur = self.doc.parent(cur)?;
        }
        None
    }
}

impl Iterator for Descendants<'_> {
    type Item = NodeId;

    fn next(&mut self) -> Option<NodeId> {
        let id = self.next?;
        self.next = self.doc.first_child(id).or_else(|| self.after(id));
        Some(id)
    }
}

/// Answers "which element child is this?" for many elements.
///
/// Remembers the last answer and the number of element children per parent.
/// Visiting siblings in order costs O(1) each; a query that goes backwards
/// walks to the first sibling. It borrows the document, so it cannot outlive
/// a mutation. See [`Document::sibling_indexer`].
#[derive(Debug)]
pub struct SiblingIndexer<'a> {
    doc: &'a Document,
    last: HashMap<NodeId, (NodeId, usize)>,
    counts: HashMap<NodeId, usize>,
}

impl<'a> SiblingIndexer<'a> {
    pub(crate) fn new(doc: &'a Document) -> Self {
        SiblingIndexer {
            doc,
            last: HashMap::new(),
            counts: HashMap::new(),
        }
    }

    /// 1-based position among element siblings, as for `:nth-child`.
    pub fn index(&mut self, id: NodeId) -> usize {
        let Some(parent) = self.doc.parent(id) else {
            return 1;
        };
        let known = self.last.get(&parent).copied();
        let mut steps = 0;
        let mut cur = id;
        let index = loop {
            if let Some((_, index)) = known.filter(|k| k.0 == cur) {
                break index + steps;
            }
            steps += 1;
            match self.doc.prev_element_sibling(cur) {
                Some(prev) => cur = prev,
                None => break steps,
            }
        };
        self.last.insert(parent, (id, index));
        index
    }

    /// 1-based position counted from the end, as for `:nth-last-child`.
    pub fn index_from_end(&mut self, id: NodeId) -> usize {
        let Some(parent) = self.doc.parent(id) else {
            return 1;
        };
        let doc = self.doc;
        let count = *self
            .counts
            .entry(parent)
            .or_insert_with(|| doc.children(parent).filter(|&c| doc.is_element(c)).count());
        count + 1 - self.index(id)
    }
}
