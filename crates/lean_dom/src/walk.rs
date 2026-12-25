//! `TreeWalker` steps, the comparison of nodes and moves.

use std::cmp::Ordering;

use crate::atom::Atom;
use crate::document::{AttrRef, Document, DomError, NodeId, NodeKind};
use crate::mutation::MutationKind;

/// What a `NodeFilter` says about a node. The numbers are those of the
/// standard.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Filter {
    /// `FILTER_ACCEPT`
    Accept = 1,
    /// `FILTER_REJECT`: not the node, and for a tree walker nothing below it.
    Reject = 2,
    /// `FILTER_SKIP`: not the node.
    Skip = 3,
}

/// What a walk needs or has found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Ask the filter about this node and pass on the answer. Without a
    /// filter, it is [`Filter::Accept`].
    Ask(NodeId),
    /// The walk is over, with the node it found.
    Done(Option<NodeId>),
}

/// Where a tree walker goes: its methods.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Go {
    /// `parentNode()`
    Parent,
    /// `firstChild()`
    FirstChild,
    /// `lastChild()`
    LastChild,
    /// `nextSibling()`
    NextSibling,
    /// `previousSibling()`
    PreviousSibling,
    /// `nextNode()`
    Next,
    /// `previousNode()`
    Previous,
}

/// Whether `whatToShow` includes the kind of a node.
pub(crate) fn shown(doc: &Document, id: NodeId, what_to_show: u32) -> bool {
    let kind = doc.node_type(id);
    kind != 0 && what_to_show >> (kind - 1) & 1 != 0
}

/// One call of a method of a `TreeWalker`. The caller keeps `root`,
/// `whatToShow` and `currentNode`, which becomes the node that is found, and
/// asks the filter; it may change the document meanwhile.
///
/// ```
/// use lean_dom::{parse_html, Filter, Go, TreeWalk};
/// let doc = parse_html(b"<ul><li>a<li>b</ul>", None);
/// let mut current = doc.root();
/// let mut names = Vec::new();
/// // Without scripts, `run` calls the filter.
/// while let Some(n) = TreeWalk::new(doc.root(), 1, current, Go::Next)
///     .run(&doc, |n| if doc.tag_name(n) == Some("li") { Filter::Accept } else { Filter::Skip })
/// {
///     names.push(doc.text_content(n));
///     current = n;
/// }
/// assert_eq!(names, ["a", "b"]);
/// ```
#[derive(Clone, Copy, Debug)]
pub struct TreeWalk {
    root: NodeId,
    what_to_show: u32,
    from: NodeId,
    node: NodeId,
    go: Go,
    at: At,
}

/// What the node of a walk was reached as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum At {
    Start,
    /// Below or beside.
    Down,
    /// As the parent of the one before.
    Up,
}

impl TreeWalk {
    /// A walk from `current`.
    pub fn new(root: NodeId, what_to_show: u32, current: NodeId, go: Go) -> TreeWalk {
        TreeWalk { root, what_to_show, from: current, node: current, go, at: At::Start }
    }

    /// Goes on. `answer` is what the filter said about the node of the last
    /// [`Step::Ask`], or `None` at first.
    pub fn advance(&mut self, doc: &Document, answer: Option<Filter>) -> Step {
        let mut answer = answer.unwrap_or(Filter::Skip);
        loop {
            match self.next(doc, answer) {
                Err(done) => return Step::Done(done),
                Ok((node, at)) => (self.node, self.at) = (node, at),
            }
            if shown(doc, self.node, self.what_to_show) {
                return Step::Ask(self.node);
            }
            answer = Filter::Skip;
        }
    }

    /// The whole walk, with a filter that does not need the document mutably.
    pub fn run(mut self, doc: &Document, mut filter: impl FnMut(NodeId) -> Filter) -> Option<NodeId> {
        let mut answer = None;
        loop {
            match self.advance(doc, answer) {
                Step::Ask(n) => answer = Some(filter(n)),
                Step::Done(n) => return n,
            }
        }
    }

    /// The node to look at after `self.node`, or the result.
    fn next(&self, doc: &Document, answer: Filter) -> Result<(NodeId, At), Option<NodeId>> {
        let node = self.node;
        let accepted = self.at != At::Start && answer == Filter::Accept;
        let enter = self.at == At::Start || answer != Filter::Reject;
        match self.go {
            Go::Parent => {
                if accepted {
                    return Err(Some(node));
                }
                let parent = doc.parent(node).filter(|_| node != self.root);
                parent.map(|p| (p, At::Up)).ok_or(None)
            }
            Go::Next => {
                if accepted {
                    return Err(Some(node));
                }
                if let Some(c) = doc.first_child(node).filter(|_| enter) {
                    return Ok((c, At::Down));
                }
                std::iter::once(node)
                    .chain(doc.ancestors(node))
                    .take_while(|&n| n != self.root)
                    .find_map(|n| doc.next_sibling(n))
                    .map(|n| (n, At::Down))
                    .ok_or(None)
            }
            Go::Previous => {
                if self.at == At::Down {
                    if let Some(c) = doc.last_child(node).filter(|_| enter) {
                        return Ok((c, At::Down));
                    }
                }
                if accepted {
                    return Err(Some(node));
                }
                // As in the standard, a walk that began outside the root sees
                // the root only on its way up.
                let is_root = node == self.root;
                match doc.prev_sibling(node).filter(|_| !is_root || self.at == At::Down) {
                    Some(n) => Ok((n, At::Down)),
                    None if is_root => Err(None),
                    None => doc.parent(node).map(|p| (p, At::Up)).ok_or(None),
                }
            }
            Go::FirstChild | Go::LastChild => {
                if accepted {
                    return Err(Some(node));
                }
                let forward = self.go == Go::FirstChild;
                let child = end_child(doc, node, forward);
                if let Some(c) = child.filter(|_| enter) {
                    return Ok((c, At::Down));
                }
                if node == self.from {
                    return Err(None);
                }
                let up = doc.ancestors(node).take_while(|&n| n != self.root && n != self.from);
                std::iter::once(node)
                    .chain(up)
                    .find_map(|n| sibling(doc, n, forward))
                    .map(|n| (n, At::Down))
                    .ok_or(None)
            }
            Go::NextSibling | Go::PreviousSibling => {
                let forward = self.go == Go::NextSibling;
                if accepted {
                    // A parent that is shown has siblings of its own.
                    return Err(Some(node).filter(|_| self.at == At::Down));
                }
                if self.at == At::Down {
                    if let Some(c) = end_child(doc, node, forward).filter(|_| enter) {
                        return Ok((c, At::Down));
                    }
                }
                if self.at == At::Start && node == self.root {
                    return Err(None);
                }
                if let Some(n) = sibling(doc, node, forward) {
                    return Ok((n, At::Down));
                }
                match doc.parent(node).filter(|&p| p != self.root) {
                    Some(p) => Ok((p, At::Up)),
                    None => Err(None),
                }
            }
        }
    }
}

fn sibling(doc: &Document, id: NodeId, next: bool) -> Option<NodeId> {
    if next {
        doc.next_sibling(id)
    } else {
        doc.prev_sibling(id)
    }
}

fn end_child(doc: &Document, id: NodeId, first: bool) -> Option<NodeId> {
    if first {
        doc.first_child(id)
    } else {
        doc.last_child(id)
    }
}

/// Bits of [`Document::compare_position`], as in the standard.
pub mod position {
    /// The nodes are in different trees.
    pub const DISCONNECTED: u16 = 1;
    /// The other node comes before.
    pub const PRECEDING: u16 = 2;
    /// The other node comes after.
    pub const FOLLOWING: u16 = 4;
    /// The other node contains this one.
    pub const CONTAINS: u16 = 8;
    /// This node contains the other one.
    pub const CONTAINED_BY: u16 = 16;
    /// The order says nothing.
    pub const IMPLEMENTATION_SPECIFIC: u16 = 32;
}

impl Document {
    /// `node.nodeType`; 0 for an id that is not alive.
    pub fn node_type(&self, id: NodeId) -> u32 {
        match self.kind(id) {
            None => 0,
            Some(NodeKind::Element) => 1,
            Some(NodeKind::Text) if self.is_cdata(id) => 4,
            Some(NodeKind::Text) => 3,
            Some(NodeKind::Comment) if self.instruction_target(id).is_some() => 7,
            Some(NodeKind::Comment) => 8,
            Some(NodeKind::Document) => 9,
            Some(NodeKind::Doctype) => 10,
            Some(NodeKind::DocumentFragment) => 11,
        }
    }

    /// `node.compareDocumentPosition(other)`, with the bits of [`position`].
    /// A shadow tree and that of its host are different trees. The order of
    /// nodes in different trees is that of their ids. O(depth + siblings).
    pub fn compare_position(&self, node: NodeId, other: NodeId) -> u16 {
        use position::*;
        if node == other {
            return 0;
        }
        let (a, b) = (self.path(node, false), self.path(other, false));
        if a[0] != b[0] {
            let order = if other < node { PRECEDING } else { FOLLOWING };
            return DISCONNECTED | IMPLEMENTATION_SPECIFIC | order;
        }
        let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
        match (a.get(common), b.get(common)) {
            (None, _) => CONTAINED_BY | FOLLOWING,
            (_, None) => CONTAINS | PRECEDING,
            (Some(&x), Some(&y)) if self.is_sibling_before(x, y) => FOLLOWING,
            _ => PRECEDING,
        }
    }

    /// The order of two nodes in *shadow-including tree order*, where a shadow
    /// tree comes right after its host, before its children. `None` if the
    /// nodes are not connected even so. O(depth + siblings).
    pub fn compare_composed(&self, a: NodeId, b: NodeId) -> Option<Ordering> {
        let (pa, pb) = (self.path(a, true), self.path(b, true));
        if pa[0] != pb[0] {
            return None;
        }
        let common = pa.iter().zip(&pb).take_while(|(x, y)| x == y).count();
        Some(match (pa.get(common), pb.get(common)) {
            (None, None) => Ordering::Equal,
            (None, _) => Ordering::Less,
            (_, None) => Ordering::Greater,
            (Some(&x), _) if self.is_shadow_root(x) => Ordering::Less,
            (_, Some(&y)) if self.is_shadow_root(y) => Ordering::Greater,
            (Some(&x), Some(&y)) if self.is_sibling_before(x, y) => Ordering::Less,
            _ => Ordering::Greater,
        })
    }

    /// From the root down to the node.
    fn path(&self, id: NodeId, composed: bool) -> Vec<NodeId> {
        let up = |&n: &NodeId| {
            self.parent(n).or_else(|| self.shadow_host(n).filter(|_| composed))
        };
        let mut path: Vec<NodeId> = std::iter::successors(Some(id), up).collect();
        path.reverse();
        path
    }

    /// `node.isEqualNode(other)`: whether two trees have the same nodes with the
    /// same names, attributes (in any order) and data. Shadow trees and the
    /// contents of templates do not count. O(smaller subtree).
    pub fn is_equal_node(&self, a: NodeId, b: NodeId) -> bool {
        let mut todo = vec![(a, b)];
        while let Some((a, b)) = todo.pop() {
            if a == b {
                continue;
            }
            if !self.is_equal_shallow(a, b) {
                return false;
            }
            let (mut x, mut y) = (self.first_child(a), self.first_child(b));
            while let (Some(c), Some(d)) = (x, y) {
                todo.push((c, d));
                (x, y) = (self.next_sibling(c), self.next_sibling(d));
            }
            if x.is_some() || y.is_some() {
                return false;
            }
        }
        true
    }

    fn is_equal_shallow(&self, a: NodeId, b: NodeId) -> bool {
        if self.node_type(a) != self.node_type(b) {
            return false;
        }
        match self.kind(a) {
            Some(NodeKind::Element) => {
                let names = |n| (self.tag(n), self.namespace_uri(n), self.prefix(n));
                if names(a) != names(b) || self.attrs(a).len() != self.attrs(b).len() {
                    return false;
                }
                // In the same order, nearly always.
                let same = |x: &AttrRef, y: &AttrRef| {
                    x == y
                        && self.attr_namespace_uri(a, x.namespace, x.name)
                            == self.attr_namespace_uri(b, y.namespace, y.name)
                };
                if self.attrs(a).zip(self.attrs(b)).all(|(x, y)| same(&x, &y)) {
                    return true;
                }
                let mut list: [Vec<_>; 2] = [a, b].map(|n| self.attrs(n).collect());
                for l in &mut list {
                    l.sort_by_key(|x| (x.namespace as u8, x.name.index()));
                }
                list[0].iter().zip(&list[1]).all(|(x, y)| same(x, y))
            }
            Some(NodeKind::Text | NodeKind::Comment) => {
                self.text(a) == self.text(b)
                    && self.instruction_target(a) == self.instruction_target(b)
            }
            Some(NodeKind::Doctype) => self.doctype(a) == self.doctype(b),
            _ => true,
        }
    }

    /// Whether a node is where it is because `moveBefore` put it, or what it
    /// is in, so that what was going on in it goes on.
    pub fn was_moved(&self, node: NodeId) -> bool {
        !self.moved.is_empty()
            && self.is_connected(node)
            && std::iter::successors(Some(node), |&n| self.parent(n).or_else(|| self.shadow_host(n)))
                .any(|n| self.moved.contains(&n))
    }

    /// `parent.moveBefore(node, reference)`: moves an element, text or comment
    /// to another place of the same tree (shadow trees included) without
    /// removing and inserting it: the caller keeps focus, frames, animations
    /// and the like, and calls no `disconnectedCallback`. In the mutation log
    /// it is a removal and an insertion like any other move.
    ///
    /// # Errors
    ///
    /// [`DomError::Hierarchy`] if that is not possible, also when the nodes are
    /// not in the same tree; [`DomError::NotAChild`].
    pub fn move_before(
        &mut self,
        parent: NodeId,
        node: NodeId,
        reference: Option<NodeId>,
    ) -> Result<(), DomError> {
        for id in [Some(parent), Some(node), reference].into_iter().flatten() {
            if !self.is_alive(id) {
                return Err(DomError::StaleNode);
            }
        }
        let movable = matches!(
            self.kind(node),
            Some(NodeKind::Element | NodeKind::Text | NodeKind::Comment)
        );
        let second_root = parent == self.root()
            && self.is_element(node)
            && self.document_element().is_some_and(|e| e != node);
        if !movable
            || second_root
            || self.parent(node).is_none()
            || self.composed_root_node(parent) != self.composed_root_node(node)
        {
            return Err(DomError::Hierarchy);
        }
        self.check_insertion(parent, node)?;
        if reference.is_some_and(|r| self.parent(r) != Some(parent)) {
            return Err(DomError::NotAChild);
        }
        let reference = if reference == Some(node) { self.next_sibling(node) } else { reference };
        let from = self.parent(node).unwrap_or(parent);
        self.log(MutationKind::ChildRemoved, from, Some(node), Atom::EMPTY);
        self.unlink(node);
        self.link(parent, node, reference);
        // A limit on what a page can make us remember.
        if self.moved.len() < 4096 {
            self.moved.insert(node);
        }
        self.log(MutationKind::ChildInserted, parent, Some(node), Atom::EMPTY);
        Ok(())
    }
}
