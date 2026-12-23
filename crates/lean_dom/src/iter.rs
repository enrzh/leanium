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

    #[inline]
    fn after(&self, id: NodeId) -> Option<NodeId> {
        let mut cur = id;
        while cur != self.root {
            let n = self.doc.node(cur);
            if n.next.is_some() {
                return n.next;
            }
            cur = n.parent?;
        }
        None
    }
}

impl Iterator for Descendants<'_> {
    type Item = NodeId;

    #[inline]
    fn next(&mut self) -> Option<NodeId> {
        let id = self.next?;
        // Looks at each node once; this is what most queries wait for.
        let n = self.doc.node(id);
        self.next = match (n.first, n.next) {
            (None, Some(next)) => Some(next),
            (None, None) => n.parent.and_then(|p| self.after(p)),
            (first, _) => first,
        };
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
    /// For the parents that were asked for by type: the positions of all their
    /// element children among those of the same type, from both ends.
    types: HashMap<NodeId, HashMap<NodeId, (usize, usize)>>,
}

impl<'a> SiblingIndexer<'a> {
    pub(crate) fn new(doc: &'a Document) -> Self {
        SiblingIndexer {
            doc,
            last: HashMap::new(),
            counts: HashMap::new(),
            types: HashMap::new(),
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

    /// 1-based position among the siblings with the same name and namespace,
    /// as for `:nth-of-type`. The first question about a parent costs
    /// O(children), all others O(1).
    pub fn index_of_type(&mut self, id: NodeId) -> usize {
        self.of_type(id).0
    }

    /// 1-based position from the end, as for `:nth-last-of-type`.
    pub fn index_of_type_from_end(&mut self, id: NodeId) -> usize {
        self.of_type(id).1
    }

    fn of_type(&mut self, id: NodeId) -> (usize, usize) {
        let doc = self.doc;
        let Some(parent) = doc.parent(id) else { return (1, 1) };
        let positions = self.types.entry(parent).or_insert_with(|| {
            let name = |n| Some((doc.tag(n)?, doc.namespace_uri(n)));
            let mut count = HashMap::new();
            let mut out = HashMap::new();
            for n in doc.children(parent) {
                let Some(name) = name(n) else { continue };
                let c = count.entry(name).or_insert(0usize);
                *c += 1;
                out.insert(n, (*c, 0));
            }
            for (&n, position) in &mut out {
                let all = name(n).and_then(|t| count.get(&t)).copied().unwrap_or(0);
                position.1 = all + 1 - position.0;
            }
            out
        });
        positions.get(&id).copied().unwrap_or((1, 1))
    }
}
