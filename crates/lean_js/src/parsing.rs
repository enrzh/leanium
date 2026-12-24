//! Scripts that run while the embedder still parses the document: which nodes
//! the parser may refer to, and what it added between two scripts.
//!
//! The parser (`lean_dom::HtmlParser`) works on the document directly and
//! tells nobody what it does, so its work is found by comparing: new nodes are
//! those with an id that was not in use before, and existing ones can only
//! have changed where the parser stood, on the path from the root to the last
//! node, or next to what it did last. That takes time in proportion to what is
//! new and to the depth.

use std::cmp::Reverse;
use std::collections::HashSet;

use lean_dom::{atoms, Atom, Document, Namespace, NodeId};

use crate::fastmap::FastSet;
use crate::mutation::{MutationRecord, ShadowChange};
use crate::node::{each, Reaction};
use crate::policy;
use crate::state::{Shared, State};

/// One bit per node index.
#[derive(Default)]
struct Bits(Vec<u64>);

impl Bits {
    fn has(&self, node: NodeId) -> bool {
        let i = node.index();
        self.0.get(i / 64).is_some_and(|w| w >> (i % 64) & 1 != 0)
    }

    fn add(&mut self, node: NodeId) {
        let i = node.index();
        if i / 64 >= self.0.len() {
            self.0.resize(i / 64 + 1, 0);
        }
        self.0[i / 64] |= 1 << (i % 64);
    }

    fn count(&self) -> usize {
        self.0.iter().map(|w| w.count_ones() as usize).sum()
    }

    /// Takes out all nodes that `f` agrees to, in ascending order.
    fn take(&mut self, mut f: impl FnMut(NodeId) -> bool) {
        for (at, word) in self.0.iter_mut().enumerate() {
            let mut left = *word;
            while left != 0 {
                let bit = left.trailing_zeros() as usize;
                left &= left - 1;
                if NodeId::from_index(at * 64 + bit).is_none_or(&mut f) {
                    *word &= !(1 << bit);
                }
            }
        }
    }
}

/// The state of a parse that scripts interrupt.
#[derive(Default)]
pub(crate) struct Parsing {
    /// Nodes that the parser made. It may still refer to any of them, so they
    /// are not freed before the end.
    held: Bits,
    /// Ids below the arena's size that name no node.
    vacant: Bits,
    /// Detached trees that would have been freed if the parser were done.
    deferred: HashSet<NodeId>,
    /// The text nodes the parser made last. It may append to one of them.
    texts: Vec<NodeId>,
    /// Whether script writes the document, so that nobody else looks after the
    /// style sheets and frames in it.
    written: bool,
}

impl Parsing {
    /// For a document that script has emptied: the parser refers to none of
    /// the nodes there are.
    pub fn empty(doc: &Document) -> Parsing {
        let mut parsing = Parsing {
            written: true,
            ..Parsing::default()
        };
        for id in (0..doc.node_capacity()).filter_map(NodeId::from_index) {
            if !doc.is_alive(id) {
                parsing.vacant.add(id);
            }
        }
        parsing
    }

    /// Starts with all nodes there are.
    pub fn new(doc: &Document) -> Parsing {
        let mut parsing = Parsing::default();
        for id in (0..doc.node_capacity()).filter_map(NodeId::from_index) {
            if doc.is_alive(id) {
                parsing.held.add(id);
                if doc.is_text(id) {
                    parsing.texts.push(id);
                }
            } else {
                parsing.vacant.add(id);
            }
        }
        parsing
    }

    pub fn holds_any(&self, nodes: &[NodeId]) -> bool {
        nodes.iter().any(|&n| self.held.has(n))
    }

    pub fn defer(&mut self, root: NodeId) {
        self.deferred.insert(root);
    }

    pub fn freed(&mut self, node: NodeId) {
        self.vacant.add(node);
    }
}

/// A node on the path to where the parser stands.
struct Open {
    node: NodeId,
    parent: Option<NodeId>,
    attributes: usize,
}

/// What is known before the parser runs.
struct Before {
    capacity: usize,
    path: Vec<Open>,
    /// The length of the text nodes that the parser may append to.
    texts: Vec<(NodeId, usize)>,
    /// The parser's work is found for a document without a parse as well, for
    /// this step only.
    parsing: Box<Parsing>,
    lasting: bool,
}

impl Before {
    fn new(state: &mut State) -> Before {
        let lasting = state.parsing.is_some();
        let mut parsing = state
            .parsing
            .take()
            .unwrap_or_else(|| Box::new(Parsing::new(&state.doc)));
        let doc = &state.doc;
        // Ids that script has used since.
        parsing.vacant.take(|n| doc.is_alive(n));
        // `lean_dom` frees some nodes by itself, those it needs to parse a
        // fragment. The first place in the arena is never used.
        if 1 + parsing.vacant.count() + doc.node_count() != doc.node_capacity() {
            parsing.vacant = Bits::default();
            for id in (0..doc.node_capacity()).filter_map(NodeId::from_index) {
                if !doc.is_alive(id) {
                    parsing.vacant.add(id);
                }
            }
        }
        let mut path = Vec::new();
        let mut at = Some(doc.root());
        while let Some(node) = at {
            path.push(Open {
                node,
                parent: doc.parent(node),
                attributes: doc.attrs(node).len(),
            });
            at = doc.last_child(node);
        }
        // A `<frameset>` takes the body out, wherever script has put it.
        let html = doc.document_element();
        let body = html.and_then(|h| doc.children(h).find(|&c| doc.tag(c) == Some(atoms::BODY)));
        path.extend(
            body.filter(|b| !path.iter().any(|o| o.node == *b))
                .map(|node| Open {
                    node,
                    parent: html,
                    attributes: doc.attrs(node).len(),
                }),
        );
        let texts = std::mem::take(&mut parsing.texts);
        Before {
            capacity: doc.node_capacity(),
            texts: texts
                .into_iter()
                .filter_map(|n| Some((n, doc.text(n)?.len())))
                .collect(),
            path,
            parsing,
            lasting,
        }
    }
}

/// Lets `f`, a parser, work on the document, and then does for its changes
/// what is done for those of script: they are recorded, mutation observers
/// hear of them, custom elements get their reactions and nonces are hidden.
/// `scripts::settle` has to follow, with nothing borrowed.
///
/// Scripts, style sheets and `<base>` of the parser are the embedder's
/// business, as they are in a document that arrives complete.
pub(crate) fn step<R>(shared: &Shared, state: &mut State, f: impl FnOnce(&mut Document) -> R) -> R {
    state.index.ensure(&state.doc, &mut state.wrappers);
    let mut before = Before::new(state);
    // What the embedder parses is up to the embedder.
    let checked = before.parsing.written && state.policy.on;
    // A later tag of theirs gives these two the attributes that they lack.
    let mut unstyled = Vec::new();
    if checked {
        let html = state.doc.document_element();
        let body = html.and_then(|h| state.doc.children(h).find(|&c| state.doc.tag(c) == Some(atoms::BODY)));
        unstyled.extend(html.into_iter().chain(body));
        unstyled.retain(|&n| state.doc.attr(n, atoms::STYLE).is_none());
    }
    let result = f(&mut state.doc);
    if state.doc.node_capacity() < before.capacity {
        // Another document. Nothing that is known holds for it.
        state.index.invalidate();
        state.changed_unseen();
        return result;
    }
    let new = find_new(&state.doc, &mut before);
    if checked {
        unstyled.retain(|&n| state.doc.is_alive(n));
        policy::strip_own_styles(shared, state, new.iter().chain(&unstyled).copied());
    }
    let grown = report_changed(state, &before);
    if !new.is_empty() {
        report_new(shared, state, &before, &new);
    }
    if before.lasting {
        let texts = &mut before.parsing.texts;
        texts.extend(new.iter().filter(|&&n| state.doc.is_text(n)));
        if texts.is_empty() && grown.is_empty() {
            texts.extend(before.texts.iter().map(|t| t.0));
        }
        texts.extend(grown);
        for &n in &new {
            before.parsing.held.add(n);
        }
        state.parsing = Some(before.parsing);
    }
    result
}

/// The nodes that came into being, with their ids in ascending order.
fn find_new(doc: &Document, before: &mut Before) -> Vec<NodeId> {
    let mut new = Vec::new();
    before.parsing.vacant.take(|n| {
        let alive = doc.is_alive(n);
        if alive {
            new.push(n);
        }
        alive
    });
    let added = (before.capacity..doc.node_capacity()).filter_map(NodeId::from_index);
    for n in added {
        if doc.is_alive(n) {
            new.push(n);
        } else {
            before.parsing.vacant.add(n);
        }
    }
    new
}

/// Records what the parser did to nodes that were there: it may append text,
/// move elements that were not closed properly, and `<html>` and `<body>` tags
/// may add attributes. Returns the text nodes that grew.
fn report_changed(state: &mut State, before: &Before) -> Vec<NodeId> {
    let mut grown = Vec::new();
    for &(node, len) in &before.texts {
        let text = state.doc.text(node).unwrap_or("");
        if text.len() > len {
            if state.observers.active() {
                let old = text.get(..len).unwrap_or("").to_owned();
                state.observers.text(&state.doc, node, old);
            }
            state.record(MutationRecord::Text { node });
            grown.push(node);
        }
    }
    for open in &before.path {
        let names: Vec<Atom> = state
            .doc
            .attrs(open.node)
            .skip(open.attributes)
            .filter(|a| a.namespace == Namespace::None)
            .map(|a| a.name)
            .collect();
        for name in names {
            let element = open.node;
            state.observers.attribute(&state.doc, element, name, None, None);
            state.record(MutationRecord::Attribute { element, name });
            // Ids and classes are looked up by these.
            state.index.invalidate();
        }
        let parent = state.doc.parent(open.node);
        if parent != open.parent {
            moved(state, open.node, open.parent, parent);
        }
    }
    grown
}

/// Records that the parser has moved a node that was there.
fn moved(state: &mut State, child: NodeId, from: Option<NodeId>, to: Option<NodeId>) {
    if let Some(parent) = from {
        if state.observers.active() {
            // Where it was is not known any more.
            state
                .observers
                .children(&state.doc, parent, &[], &[child], (None, None));
        }
        state.record(MutationRecord::ChildRemoved { parent, child });
    }
    if let Some(parent) = to {
        if state.observers.active() {
            let siblings = (state.doc.prev_sibling(child), state.doc.next_sibling(child));
            state
                .observers
                .children(&state.doc, parent, &[child], &[], siblings);
        }
        state.record(MutationRecord::ChildInserted { parent, child });
    }
    // Its tree may be connected now or not, which is counted anew.
    state.index.invalidate();
}

fn report_new(shared: &Shared, state: &mut State, before: &Before, new: &[NodeId]) {
    let recycled = new.partition_point(|n| n.index() < before.capacity);
    let old_ids: FastSet<NodeId> = new[..recycled].iter().copied().collect();
    let capacity = before.capacity;
    let is_new = |n: NodeId| n.index() >= capacity || old_ids.contains(&n);

    // The first of each run of new siblings in a node that was there.
    let mut runs: Vec<(NodeId, NodeId)> = Vec::new();
    for &n in new {
        let doc = &state.doc;
        let Some(parent) = doc.parent(n) else {
            continue;
        };
        if !is_new(parent) && !doc.prev_sibling(n).is_some_and(is_new) {
            runs.push((parent, n));
        }
    }
    if recycled > 0 {
        // New ids ascend as the parser goes on, recycled ones do not. It
        // fills the innermost element first.
        let doc = &state.doc;
        runs.sort_by_cached_key(|r| Reverse(doc.ancestors(r.0).count()));
    }

    // Records in document order.
    for &(parent, first) in &runs {
        let mut next = Some(first);
        while let Some(root) = next.filter(|&n| is_new(n)) {
            next = state.doc.next_sibling(root);
            state.record(MutationRecord::ChildInserted {
                parent,
                child: root,
            });
        }
        if state.observers.active() {
            observe_run(state, parent, first, &is_new);
        }
    }

    // Elements that were there and are now in new ones: those of a formatting
    // element that was closed too early. They come from the element that the
    // new one is in.
    let mut strays = Vec::new();
    for &n in new {
        let doc = &state.doc;
        if let Some(from) = doc.parent(n) {
            strays.extend(
                doc.children(n)
                    .filter(|&c| !is_new(c))
                    .filter(|c| !before.path.iter().any(|o| o.node == *c))
                    .map(|c| (c, from, n)),
            );
        }
    }
    for (child, from, to) in strays {
        moved(state, child, Some(from), Some(to));
    }

    // The element those are in may itself have been moved. If script has put
    // things behind it, it is not on the path, so that nobody knows.
    for &(parent, first) in &runs {
        let doc = &state.doc;
        if doc.first_child(parent) == Some(first)
            && doc.first_child(first).is_some()
            && !before.path.iter().any(|o| o.node == parent)
        {
            let to = doc.parent(parent);
            moved(state, parent, None, to);
            state.changed_unseen();
        }
    }

    // Which nodes are in the document, unless that is counted anew anyway.
    let known = state.index.known_connected(state.doc.root()).is_some();
    state.index.tree_version += 1;
    state.index.class_version += 1;
    state.collections.attributes_came();
    if known {
        for &(parent, first) in &runs {
            if !state.is_connected(parent) {
                continue;
            }
            let mut next = Some(first);
            while let Some(root) = next.filter(|&n| is_new(n)) {
                next = state.doc.next_sibling(root);
                state
                    .index
                    .connect(&state.doc, &mut state.wrappers, root, false, false);
            }
        }
    }

    // Declarative shadow roots of elements that were there. Those of new ones
    // are found along with them.
    let mut roots = Vec::new();
    if state.doc.has_shadow_roots() {
        roots.extend(new.iter().copied().filter(|&n| {
            let host = state.doc.shadow_host(n);
            host.is_some_and(|h| !is_new(h))
        }));
        roots.retain(|&root| {
            let host = state.doc.shadow_host(root);
            host.is_some_and(|h| state.is_connected(h))
        });
        for &root in &roots {
            if let Some(host) = state.doc.shadow_host(root) {
                state.record_shadow(ShadowChange::Attached { host, root });
            }
        }
        for &root in roots.iter().filter(|_| known) {
            state
                .index
                .connect(&state.doc, &mut state.wrappers, root, false, false);
        }
    }

    // What has to happen to single elements, also in document order.
    for root in roots {
        look_at(shared, state, root, before.parsing.written, &is_new);
    }
    for &(parent, first) in &runs {
        if !state.is_connected(parent) {
            continue;
        }
        let mut next = Some(first);
        while let Some(root) = next.filter(|&n| is_new(n)) {
            next = state.doc.next_sibling(root);
            look_at(shared, state, root, before.parsing.written, &is_new);
        }
    }
}

/// Notes what a new, connected tree sets off.
fn look_at(
    shared: &Shared,
    state: &mut State,
    root: NodeId,
    written: bool,
    is_new: &impl Fn(NodeId) -> bool,
) {
    let mut nonces = Vec::new();
    let State {
        doc, index, policy, ..
    } = &mut *state;
    each(doc, root, false, |n, _| {
        let Some(tag) = doc.tag(n).filter(|_| is_new(n)) else {
            return;
        };
        let concerns = |tag| {
            let watched = policy.on && policy::is_watched(doc, n);
            tag == atoms::LINK || tag == atoms::IFRAME || watched
        };
        if tag == atoms::META || written && concerns(tag) {
            index.arrived.push(n);
        } else if index.custom.contains(&tag) {
            index.reactions.push_back(Reaction::Connected(n));
        }
        if policy.on && doc.attr(n, atoms::NONCE).is_some() {
            nonces.push(n);
        }
    });
    for n in nonces {
        policy::hide_arrived_nonce(shared, state, n);
    }
}

/// Tells observers of new siblings and of all new nodes below them, one record
/// for the children of each node. A parser inserts them one by one, so pages
/// expect to find every node among the added ones.
fn observe_run(state: &mut State, parent: NodeId, first: NodeId, is_new: &impl Fn(NodeId) -> bool) {
    let mut todo = vec![(parent, first)];
    while let Some((parent, first)) = todo.pop() {
        let doc = &state.doc;
        let mut added = Vec::new();
        let mut next = Some(first);
        while let Some(n) = next.filter(|&n| is_new(n)) {
            added.push(n);
            next = doc.next_sibling(n);
        }
        let siblings = (doc.prev_sibling(first), next);
        state.observers.children(doc, parent, &added, &[], siblings);
        for &n in added.iter().rev() {
            if let Some(child) = doc.first_child(n) {
                // Behind something that was moved there, there is nothing new.
                if is_new(child) {
                    todo.push((n, child));
                }
            }
        }
    }
}

impl State {
    /// The parser is done: frees what was kept for it only.
    pub fn end_parsing(&mut self) {
        let Some(parsing) = self.parsing.take() else {
            return;
        };
        for root in parsing.deferred {
            self.discard_detached(root);
        }
    }

    /// Frees a tree if it is detached and nothing refers to it.
    pub fn discard_detached(&mut self, root: NodeId) {
        let doc = &self.doc;
        if root != doc.root()
            && doc.is_alive(root)
            && doc.parent(root).is_none()
            && doc.template_host(root).is_none()
            && !doc.is_shadow_root(root)
        {
            self.discard(root);
        }
    }
}

/// How deep `document.write` may run scripts that write scripts.
pub(crate) const MAX_WRITE_DEPTH: u32 = 20;
