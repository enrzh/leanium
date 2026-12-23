//! What matching selectors has found out about the tree.
//!
//! Some parts of a selector look at many nodes for one element: positions
//! (`:nth-child`), `~`, long chains of ancestors and `:has()`. Asked for each
//! element of a page in turn, that is quadratic. Short looks are taken as they
//! are, which is all that most pages need. Longer ones are remembered here, for
//! as long as the document stays as it is; positions even longer, as long as
//! the children of that one parent do.
//!
//! Remembering costs a walk over all siblings. A page that changes the tree
//! after each question gets nothing for it, so that walk is only taken once
//! plain steps have cost a good part of the last one.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use lean_dom::{Atom, Document, Namespace, NodeId};

use crate::fastmap::FastMap;

/// Steps from one element that are taken without a thought.
pub(crate) const NEAR: usize = 16;

/// Entries kept in all; more than a page with a million nodes needs is a page
/// that asks a thousand questions about each.
const MAX_ENTRIES: usize = 1 << 21;

/// Query results kept.
const RESULTS: usize = 8;

/// One question about an element: the number of a part of a selector, see
/// `selector::Complex`, and the element or parent it is about.
pub(crate) type Question = (u32, NodeId);

/// The places of the element children of one parent, from 1.
#[derive(Default)]
struct Places {
    count: u32,
    at: FastMap<NodeId, u32>,
    types: Option<Types>,
}

#[derive(Default)]
struct Types {
    /// How many there are of each type.
    counts: Vec<u32>,
    /// The place among those of its type, and the type.
    at: FastMap<NodeId, (u32, u32)>,
}

struct Found {
    selector: u32,
    root: NodeId,
    nodes: Rc<[NodeId]>,
}

#[derive(Default)]
pub(crate) struct Memo {
    tree_version: Cell<u64>,
    version: Cell<u64>,
    places: RefCell<FastMap<NodeId, Places>>,
    has_places: Cell<bool>,
    answers: RefCell<FastMap<Question, u32>>,
    found: RefCell<Vec<Found>>,
    entries: Cell<usize>,
    /// Steps taken since the last long walk, and how many are due for the next.
    steps: Cell<usize>,
    due: Cell<usize>,
}

impl Memo {
    /// Prepares for questions about a document. With `fresh`, the answers
    /// depend on more than that and are not to be reused.
    pub fn begin(&self, tree_version: u64, version: u64, fresh: bool) {
        if self.tree_version.replace(tree_version) != tree_version {
            self.drop_places();
        }
        if self.version.replace(version) != version {
            self.found.borrow_mut().clear();
            self.drop_answers();
        } else if fresh {
            self.drop_answers();
        }
        if self.entries.get() > MAX_ENTRIES {
            self.clear();
        }
    }

    fn drop_places(&self) {
        if self.has_places.replace(false) {
            *self.places.borrow_mut() = FastMap::default();
            self.entries.set(self.answers.borrow().len());
        }
    }

    fn drop_answers(&self) {
        let answers = &mut *self.answers.borrow_mut();
        if !answers.is_empty() {
            self.entries
                .set(self.entries.get().saturating_sub(answers.len()));
            if answers.capacity() > 1024 {
                *answers = FastMap::default();
            } else {
                answers.clear();
            }
        }
    }

    /// Forgets everything.
    pub fn clear(&self) {
        self.has_places.set(false);
        *self.places.borrow_mut() = FastMap::default();
        *self.answers.borrow_mut() = FastMap::default();
        *self.found.borrow_mut() = Vec::new();
        self.entries.set(0);
    }

    /// A new task begins: what takes much memory is worked out again if it is
    /// still needed.
    #[inline]
    pub fn rest(&self) {
        if self.entries.get() > 8192 {
            self.clear();
        }
    }

    pub fn bytes(&self) -> usize {
        let found = self.found.borrow();
        self.entries.get() * 20 + found.iter().map(|f| f.nodes.len() * 4).sum::<usize>()
    }

    /// Notes steps to nodes; true if a long walk is worth it by now.
    #[inline]
    pub fn walked(&self, steps: usize) -> bool {
        self.steps.set(self.steps.get() + steps);
        self.steps.get() > self.due.get().max(4 * NEAR)
    }

    /// A long walk took place.
    fn paid(&self, steps: usize) {
        self.steps.set(0);
        self.due.set(steps / 4);
    }

    pub fn answer(&self, question: Question) -> Option<u32> {
        let answers = self.answers.borrow();
        if answers.is_empty() {
            return None;
        }
        answers.get(&question).copied()
    }

    pub fn remember(&self, question: Question, answer: u32) {
        if self.answers.borrow_mut().insert(question, answer).is_none() {
            self.entries.set(self.entries.get() + 1);
        }
    }

    /// The same for something that took a long walk.
    pub fn remember_walk(&self, question: Question, answer: u32, steps: usize) {
        self.remember(question, answer);
        self.paid(steps);
    }

    /// What a query found, if nothing has changed since.
    pub fn found(&self, selector: u32, root: NodeId) -> Option<Rc<[NodeId]>> {
        let found = self.found.borrow();
        let hit = found
            .iter()
            .find(|f| f.selector == selector && f.root == root)?;
        Some(hit.nodes.clone())
    }

    pub fn keep_found(&self, selector: u32, root: NodeId, nodes: &Rc<[NodeId]>) {
        let found = &mut *self.found.borrow_mut();
        if found.len() >= RESULTS {
            found.remove(0);
        }
        found.push(Found {
            selector,
            root,
            nodes: nodes.clone(),
        });
    }

    /// Where an element is among its siblings, from the start and from the
    /// end, if that is known.
    #[inline]
    pub fn place(&self, doc: &Document, el: NodeId, of_type: bool) -> Option<(u32, u32)> {
        if !self.has_places.get() {
            return None;
        }
        let places = self.places.borrow();
        let known = places.get(&doc.parent(el)?)?;
        if of_type {
            let types = known.types.as_ref()?;
            let &(at, kind) = types.at.get(&el)?;
            Some((at, types.counts[kind as usize] - at + 1))
        } else {
            let &at = known.at.get(&el)?;
            Some((at, known.count - at + 1))
        }
    }

    /// The same, looking at all siblings. An element without a parent has
    /// none.
    pub fn find_place(&self, doc: &Document, el: NodeId, of_type: bool) -> (u32, u32) {
        if let Some(place) = self.place(doc, el, of_type) {
            return place;
        }
        let Some(parent) = doc.parent(el) else {
            return (1, 1);
        };
        {
            let mut places = self.places.borrow_mut();
            self.has_places.set(true);
            let known = places.entry(parent).or_default();
            let mut indexer = doc.sibling_indexer();
            let children = || doc.children(parent).filter(|&n| doc.is_element(n));
            if of_type {
                let mut slots: FastMap<(Option<Namespace>, Option<Atom>), u32> = FastMap::default();
                let mut types = Types::default();
                for n in children() {
                    let next = types.counts.len() as u32;
                    let slot = *slots.entry((doc.namespace(n), doc.tag(n))).or_insert(next);
                    if slot == next {
                        types.counts.push(0);
                    }
                    types.counts[slot as usize] += 1;
                    types.at.insert(n, (indexer.index_of_type(n) as u32, slot));
                }
                self.paid(types.at.len());
                self.entries.set(self.entries.get() + types.at.len());
                known.types = Some(types);
            } else {
                known.at = children().map(|n| (n, indexer.index(n) as u32)).collect();
                known.count = known.at.len() as u32;
                self.paid(known.at.len());
                self.entries.set(self.entries.get() + known.at.len());
            }
        }
        self.place(doc, el, of_type).unwrap_or((1, 1))
    }

    /// One node has moved, which took the tree from version `before` to the
    /// next. Places stay known where nothing changed, and when an element
    /// comes to the end.
    #[inline]
    pub fn child_moved(
        &self,
        doc: &Document,
        before: u64,
        child: NodeId,
        from: Option<NodeId>,
        to: Option<NodeId>,
    ) {
        if self.tree_version.get() == before {
            self.tree_version.set(before + 1);
            if self.has_places.get() && doc.is_element(child) {
                self.element_moved(doc, child, from, to);
            }
        }
    }

    fn element_moved(
        &self,
        doc: &Document,
        child: NodeId,
        from: Option<NodeId>,
        to: Option<NodeId>,
    ) {
        let places = &mut *self.places.borrow_mut();
        if let Some(from) = from {
            places.remove(&from);
        }
        let Some(to) = to.filter(|&to| Some(to) != from) else {
            return;
        };
        if doc.next_element_sibling(child).is_some() {
            places.remove(&to);
        } else if let Some(known) = places.get_mut(&to) {
            known.types = None;
            if known.count > 0 {
                known.count += 1;
                known.at.insert(child, known.count);
                self.entries.set(self.entries.get() + 1);
            }
        }
    }

    /// Nodes are about to be freed; others may get their ids.
    #[inline]
    pub fn freed(&self, nodes: &[NodeId]) {
        if self.has_places.get() {
            let places = &mut *self.places.borrow_mut();
            for node in nodes {
                places.remove(node);
            }
        }
    }
}
