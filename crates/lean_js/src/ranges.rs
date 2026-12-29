//! Live ranges, the selection, node iterators and tree walkers.
//!
//! The boundary points of a page's ranges are kept here and follow each change
//! that script makes; `lean_dom` does the arithmetic on points. It has live
//! ranges as well, but never gives up the room of dropped ones, all of which
//! it looks at with each change: pages that measure text make ranges by the
//! ten thousand. Here an entry goes as soon as its `Range` was collected. The
//! selection has a range of `lean_dom` too, so that whoever paints the
//! document finds it at [`Document::selection`].
//!
//! Filters and listeners are script and may change the tree at any moment, so
//! nothing is borrowed while they run, and each step looks at the tree anew.

use std::cmp::Ordering;

use lean_dom::{
    Boundary, Document, DomError, Filter, Go, IteratorId, NodeId, NodeKind, RangeError, RangeId,
    SelectionDirection, StaticRange, Step, TreeWalk,
};

use crate::bindings::{
    add_native, check, node_arg, return_node, throw_dom, throw_type_error, wrap, Args, Ret, Scope, Natives};
use crate::ffi;
use crate::limits::{reserve_nodes, throw_too_many_nodes};
use crate::mutation::MutationRecord;
use crate::node::CloneError;
use crate::scripts::settle;
use crate::state::State;
use crate::strings::{js_units, to_js_string, with_str};

struct Entry {
    id: u32,
    at: StaticRange,
    /// The `Range`; none for a selection that script has not looked at.
    object: Option<v8::Weak<v8::Object>>,
}

#[derive(Clone, Copy)]
struct Selected {
    /// The entry.
    id: u32,
    /// The same range in the document.
    copy: RangeId,
    direction: SelectionDirection,
}

struct Iterator {
    id: IteratorId,
    object: v8::Weak<v8::Object>,
}

/// No entry has this id.
const NOWHERE: u32 = u32::MAX;

/// Ranges or iterators that may pile up before a garbage collection is forced.
const MANY: usize = 4096;

#[derive(Default)]
pub(crate) struct Ranges {
    entries: Vec<Entry>,
    /// Where the entry with an id is.
    places: Vec<u32>,
    /// Ids that are not in use.
    free: Vec<u32>,
    selected: Option<Selected>,
    /// A child that was looked for last, and its index.
    known: Option<(NodeId, NodeId, usize)>,
    /// By the number the prelude has for them.
    iterators: Vec<Option<Iterator>>,
    iterators_free: Vec<u32>,
    /// Entries at which garbage is collected.
    collect_at: usize,
}

/// How an insertion changes points: worked out before, applied after it.
pub(crate) struct Plan {
    /// Points in what moves: which entry, whether its end, and where they go.
    moved: Vec<(usize, bool, Boundary)>,
    /// Behind this place in a list, there are now fewer or more nodes.
    removed: Option<(NodeId, usize)>,
    added: Option<(NodeId, usize, usize)>,
}

impl Ranges {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn entry(&self, id: u32) -> Option<&Entry> {
        let place = *self.places.get(id as usize)?;
        self.entries.get(place as usize)
    }

    pub fn get(&self, id: u32) -> Option<StaticRange> {
        self.entry(id).map(|e| e.at)
    }

    fn add(&mut self, at: StaticRange, object: Option<v8::Weak<v8::Object>>) -> u32 {
        let id = self.free.pop().unwrap_or_else(|| {
            self.places.push(NOWHERE);
            self.places.len() as u32 - 1
        });
        self.places[id as usize] = self.entries.len() as u32;
        self.entries.push(Entry { id, at, object });
        id
    }

    /// Drops the entries whose `Range` was collected.
    fn sweep(&mut self) {
        let mut i = 0;
        while let Some(entry) = self.entries.get(i) {
            let gone = entry.object.as_ref().is_none_or(v8::Weak::is_empty)
                && self.selected.is_none_or(|s| s.id != entry.id);
            if !gone {
                i += 1;
                continue;
            }
            let old = self.entries.swap_remove(i);
            self.places[old.id as usize] = NOWHERE;
            self.free.push(old.id);
            if let Some(moved) = self.entries.get(i) {
                self.places[moved.id as usize] = i as u32;
            }
        }
        if self.entries.is_empty() {
            (self.entries, self.places, self.free) = Default::default();
        }
    }

    fn sweep_iterators(&mut self, doc: &mut Document) {
        for (number, slot) in self.iterators.iter_mut().enumerate() {
            if let Some(gone) = slot.take_if(|i| i.object.is_empty()) {
                doc.drop_iterator(gone.id);
                self.iterators_free.push(number as u32);
            }
        }
    }

    /// How many ranges and iterators there are.
    fn count(&self) -> usize {
        self.entries.len() + self.iterators.len() - self.iterators_free.len()
    }

    /// Nodes that must not be freed while a range or an iterator is there.
    pub fn held_nodes(&mut self, doc: &mut Document, held: &mut std::collections::HashSet<NodeId>) {
        self.sweep();
        self.sweep_iterators(doc);
        for entry in &self.entries {
            held.extend([entry.at.start.node, entry.at.end.node]);
        }
        for i in self.iterators.iter().flatten() {
            held.extend(doc.iterator_reference(i.id).map(|r| r.0));
        }
    }

    /// Whether garbage has to be collected before there are more.
    fn is_full(&mut self, doc: &mut Document) -> bool {
        if self.count() < self.collect_at.max(MANY) {
            return false;
        }
        self.sweep();
        self.sweep_iterators(doc);
        self.count() >= self.collect_at.max(MANY) / 2
    }

    pub fn bytes(&self) -> usize {
        self.entries.capacity() * std::mem::size_of::<Entry>()
            + (self.places.capacity() + self.free.capacity()) * 4
            + self.iterators.capacity() * std::mem::size_of::<Option<Iterator>>()
    }

    // ----- following changes -----

    fn points(&mut self) -> impl std::iter::Iterator<Item = &mut Boundary> {
        self.entries
            .iter_mut()
            .flat_map(|e| [&mut e.at.start, &mut e.at.end])
    }

    /// Whether there is a point behind a child in a list.
    fn in_list(&mut self, parent: NodeId) -> bool {
        self.points().any(|p| p.node == parent && p.offset > 0)
    }

    /// The index of a child, counted from the first or from the one looked for
    /// last.
    fn index(&mut self, doc: &Document, parent: NodeId, child: NodeId) -> usize {
        let known = self.known.filter(|k| k.0 == parent);
        let (mut forward, mut back) = (Some(child), child);
        let mut steps = 0;
        let index = loop {
            if let Some((_, node, index)) = known {
                if back == node {
                    break index + steps;
                }
                if forward == Some(node) && index >= steps {
                    break index - steps;
                }
            }
            let Some(before) = doc.prev_sibling(back) else {
                break steps;
            };
            back = before;
            forward = forward.and_then(|f| doc.next_sibling(f));
            steps += 1;
        };
        self.known = Some((parent, child, index));
        index
    }

    /// Points in the subtree of `child`, which go to `to`.
    fn points_in(
        &self,
        doc: &Document,
        child: NodeId,
        to: Boundary,
        moved: &mut Vec<(usize, bool, Boundary)>,
    ) {
        let leaf = doc.first_child(child).is_none();
        // Many ranges are at the same node.
        let mut last = (child, true);
        for (i, entry) in self.entries.iter().enumerate() {
            for (end, p) in [(false, entry.at.start), (true, entry.at.end)] {
                if p.node == to.node {
                    continue;
                }
                if p.node != last.0 {
                    let inside = p.node == child
                        || !leaf && doc.ancestors(p.node).any(|n| n == child);
                    last = (p.node, inside);
                }
                if last.1 {
                    moved.push((i, end, to));
                }
            }
        }
    }

    /// Called before a node is taken out of its parent.
    pub fn before_removal(&mut self, doc: &Document, parent: NodeId, child: NodeId) {
        self.sweep();
        let mut moved = Vec::new();
        self.points_in(doc, child, Boundary::new(parent, 0), &mut moved);
        if moved.is_empty() && !self.in_list(parent) {
            self.known = self.known.filter(|k| k.0 != parent);
            return;
        }
        let index = self.index(doc, parent, child);
        self.known = match (doc.prev_sibling(child), doc.next_sibling(child)) {
            (Some(p), _) => Some((parent, p, index - 1)),
            (None, next) => next.map(|n| (parent, n, index)),
        };
        for to in &mut moved {
            to.2.offset = index;
        }
        self.apply(Plan {
            moved,
            removed: Some((parent, index)),
            added: None,
        });
    }

    /// Called before a node is inserted, which may move it from elsewhere.
    pub fn before_insertion(
        &mut self,
        doc: &Document,
        parent: NodeId,
        child: NodeId,
        reference: Option<NodeId>,
    ) -> Plan {
        self.sweep();
        let mut plan = Plan {
            moved: Vec::new(),
            removed: None,
            added: None,
        };
        if reference == Some(child) {
            // It stays where it is.
            return plan;
        }
        let mut count = 1;
        let old = doc.parent(child);
        if doc.kind(child) == Some(NodeKind::DocumentFragment) {
            count = doc.children(child).count();
            let to = Boundary::new(child, 0);
            self.points_in(doc, child, to, &mut plan.moved);
            for (i, entry) in self.entries.iter().enumerate() {
                for (end, p) in [(false, entry.at.start), (true, entry.at.end)] {
                    if p.node == child {
                        plan.moved.push((i, end, to));
                    }
                }
            }
        } else if let Some(old) = old {
            self.points_in(doc, child, Boundary::new(old, 0), &mut plan.moved);
            if !plan.moved.is_empty() || self.in_list(old) {
                let index = self.index(doc, old, child);
                for to in &mut plan.moved {
                    to.2.offset = index;
                }
                plan.removed = Some((old, index));
            }
        }
        if let Some(reference) = reference {
            let after_removal = plan.moved.iter().any(|m| m.2.node == parent);
            if after_removal || self.in_list(parent) {
                let mut index = self.index(doc, parent, reference);
                if old == Some(parent) && plan.removed.is_some_and(|r| r.1 < index) {
                    index -= 1;
                }
                plan.added = Some((parent, index, count));
            }
        }
        plan
    }

    /// Changes the points, once the change of the tree has worked.
    pub fn apply(&mut self, plan: Plan) {
        for (i, end, to) in plan.moved {
            let at = &mut self.entries[i].at;
            *(if end { &mut at.end } else { &mut at.start }) = to;
        }
        if let Some((parent, index)) = plan.removed {
            for p in self.points() {
                p.offset -= usize::from(p.node == parent && p.offset > index);
            }
        }
        if let Some((parent, index, count)) = plan.added {
            for p in self.points() {
                if p.node == parent && p.offset > index {
                    p.offset += count;
                }
            }
        }
    }

    /// The same after an insertion.
    pub fn inserted(&mut self, plan: Plan) {
        self.apply(plan);
        self.known = None;
    }

    /// `count` units at `offset` of a text have become `new`.
    pub fn text_replaced(&mut self, node: NodeId, offset: usize, count: usize, new: usize) {
        for p in self.points() {
            if p.node == node && p.offset > offset {
                p.offset = if p.offset <= offset.saturating_add(count) {
                    offset
                } else {
                    p.offset - count + new
                };
            }
        }
    }

    /// Nodes are about to be freed.
    pub fn freed(&mut self, root: NodeId, nodes: &[NodeId]) {
        self.known = None;
        for p in self.points() {
            if nodes.contains(&p.node) {
                *p = Boundary::new(root, 0);
            }
        }
    }

    /// The document changed, and nobody knows how.
    pub fn recheck(&mut self, doc: &Document) {
        self.known = None;
        for p in self.points() {
            if !doc.is_alive(p.node) {
                *p = Boundary::new(doc.root(), 0);
            } else if p.offset > 0 {
                p.offset = p.offset.min(doc.node_length(p.node));
            }
        }
    }
}

/// Sets a range of `lean_dom`.
fn put(doc: &mut Document, range: RangeId, to: StaticRange) {
    // They fail only for points that do not exist, which `Ranges` has not got.
    let _ = doc.set_range_start(range, to.start);
    let _ = doc.set_range_end(range, to.end);
}

/// What becomes of the contents of a range.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Take {
    Copy,
    Extract,
    Delete,
}

enum Failure {
    Range(RangeError),
    TooManyNodes,
}

impl From<RangeError> for Failure {
    fn from(e: RangeError) -> Failure {
        Failure::Range(e)
    }
}

impl From<DomError> for Failure {
    fn from(e: DomError) -> Failure {
        Failure::Range(RangeError::Tree(e))
    }
}

impl From<CloneError> for Failure {
    fn from(e: CloneError) -> Failure {
        match e {
            CloneError::Document => DomError::Hierarchy.into(),
            CloneError::TooManyNodes => Failure::TooManyNodes,
        }
    }
}

const GONE: RangeError = RangeError::State;

impl State {
    /// Sets a range. Its points must be in order.
    fn put_range(&mut self, id: u32, to: StaticRange) {
        let Some(&place) = self.ranges.places.get(id as usize) else {
            return;
        };
        if let Some(entry) = self.ranges.entries.get_mut(place as usize) {
            entry.at = to;
            self.copy_selection(id);
        }
    }

    /// Tells the document where the selection is, if that is this range.
    fn copy_selection(&mut self, id: u32) {
        if let Some(s) = self.ranges.selected.filter(|s| s.id == id) {
            if let Some(at) = self.ranges.get(id) {
                put(&mut self.doc, s.copy, at);
            }
        }
    }

    /// Sets one end; the other moves along if it has to.
    fn put_end(&mut self, id: u32, end: bool, to: Boundary) -> Result<(), RangeError> {
        let doc = &self.doc;
        doc.check_boundary(to)?;
        let old = self.ranges.get(id).ok_or(GONE)?;
        let (start, end) = if end { (old.start, to) } else { (to, old.end) };
        let fits = doc
            .compare_boundaries(start, end)
            .is_some_and(Ordering::is_le);
        let at = StaticRange { start, end };
        self.put_range(id, if fits { at } else { StaticRange { start: to, end: to } });
        Ok(())
    }

    fn selection(&self) -> Option<(Selected, StaticRange)> {
        let selected = self.ranges.selected?;
        let at = self.ranges.get(selected.id)?;
        let inside = self.doc.composed_root_node(at.start.node) == self.doc.root();
        inside.then_some((selected, at))
    }

    /// Makes a range the selection, or nothing.
    fn select(&mut self, id: Option<u32>, direction: SelectionDirection) {
        if let Some(old) = self.ranges.selected.take() {
            self.doc.drop_range(old.copy);
        }
        let Some((id, at)) = id.and_then(|id| Some((id, self.ranges.get(id)?))) else {
            return;
        };
        let copy = self.doc.create_range();
        put(&mut self.doc, copy, at);
        self.doc.add_selection_range(copy);
        self.doc.set_selection_direction(direction);
        self.ranges.selected = Some(Selected {
            id,
            copy,
            direction,
        });
    }

    /// Selects from `anchor` to `focus`, for the user, or nothing. Returns
    /// whether that is possible.
    pub fn select_points(&mut self, points: Option<(Boundary, Boundary)>) -> bool {
        let Some((anchor, focus)) = points else {
            self.select(None, SelectionDirection::None);
            return true;
        };
        let doc = &self.doc;
        let fits = |p: Boundary| {
            doc.check_boundary(p).is_ok() && doc.composed_root_node(p.node) == doc.root()
        };
        if !fits(anchor) || !fits(focus) {
            return false;
        }
        let Some(order) = doc.compare_boundaries(anchor, focus) else {
            return false;
        };
        let (at, direction) = match order {
            Ordering::Greater => (
                StaticRange {
                    start: focus,
                    end: anchor,
                },
                SelectionDirection::Backward,
            ),
            _ => (
                StaticRange {
                    start: anchor,
                    end: focus,
                },
                SelectionDirection::Forward,
            ),
        };
        let id = self.ranges.add(at, None);
        self.select(Some(id), direction);
        true
    }

    /// `replaceData`, and all that comes down to it.
    pub(crate) fn replace_data(
        &mut self,
        node: NodeId,
        offset: usize,
        count: usize,
        text: &str,
    ) -> Result<(), RangeError> {
        self.edit_data(node, offset, count, text, None)
    }

    fn edit_data(
        &mut self,
        node: NodeId,
        offset: usize,
        count: usize,
        text: &str,
        raw: Option<&[u16]>,
    ) -> Result<(), RangeError> {
        let old = self.doc.text(node).ok_or(RangeError::Tree(DomError::WrongKind))?;
        if self.observers.active() {
            let old = old.to_owned();
            self.doc.substring_data(node, offset, 0)?;
            self.observers.text(&self.doc, node, old);
        }
        if let Some(units) = raw {
            self.doc.replace_data_utf16(node, offset, count, units)?;
        } else {
            self.doc.replace_data(node, offset, count, text)?;
        }
        if !self.ranges.is_empty() {
            let new = raw.map_or_else(|| text.encode_utf16().count(), <[u16]>::len);
            self.ranges.text_replaced(node, offset, count, new);
        }
        self.record(MutationRecord::Text { node });
        if let Some(parent) = self.doc.parent(node) {
            crate::policy::text_changed(self, parent);
        }
        Ok(())
    }

    /// `splitText`: returns the new node with what is behind `offset`.
    fn split_text(&mut self, node: NodeId, offset: usize) -> Result<NodeId, RangeError> {
        if !self.doc.is_text(node) {
            return Err(RangeError::Tree(DomError::WrongKind));
        }
        let rest = self.doc.substring_data(node, offset, usize::MAX)?;
        let new = if self.doc.is_cdata(node) {
            self.doc.create_cdata(&rest)
        } else {
            self.doc.create_text(&rest)
        };
        self.doc.retain_slice(node, new, offset);
        if let Some(parent) = self.doc.parent(node) {
            let next = self.doc.next_sibling(node);
            self.insert(parent, new, next)?;
            if !self.ranges.is_empty() {
                let after = self.ranges.index(&self.doc, parent, node) + 1;
                for p in self.ranges.points() {
                    if p.node == node && p.offset > offset {
                        *p = Boundary::new(new, p.offset - offset);
                    } else if p.node == parent && p.offset == after {
                        p.offset += 1;
                    }
                }
            }
        }
        self.replace_data(node, offset, usize::MAX, "")?;
        if let Some(s) = self.ranges.selected {
            self.copy_selection(s.id);
        }
        Ok(new)
    }

    /// `normalize`: joins texts and takes out empty ones.
    fn normalize(&mut self, root: NodeId) {
        let mut texts = Vec::new();
        crate::node::subtree(&self.doc, root, &mut texts);
        texts.retain(|&n| self.doc.is_text(n) && !self.doc.is_cdata(n) && n != root);
        let mut texts = texts.into_iter().peekable();
        while let Some(node) = texts.next() {
            if self.doc.text(node) == Some("") {
                self.detach(node);
                self.discard(node);
                continue;
            }
            let mut others = Vec::new();
            let mut more = String::new();
            let mut last = node;
            let mut merged = 0;
            while let Some(&next) = texts.peek() {
                if self.doc.next_sibling(last) != Some(next) {
                    break;
                }
                more.push_str(self.doc.text(next).unwrap_or(""));
                others.push(next);
                if self.doc.text(next) != Some("") {
                    merged = others.len();
                }
                last = next;
                texts.next();
            }
            if others.is_empty() {
                continue;
            }
            let mut length = self.doc.node_length(node);
            // Cannot fail: it is a text, and that is its end.
            if others.iter().any(|&n| self.doc.raw_data(n).is_some()) {
                let mut units = Vec::new();
                for &n in &others {
                    self.doc.extend_data(n, &mut units);
                }
                let _ = self.edit_data(node, length, 0, "", Some(&units));
            } else {
                let _ = self.replace_data(node, length, 0, &more);
            }
            // Empty trailing nodes are removed at the parent boundary.
            // Only a following contribution makes an empty node internal
            // to the merged text, including when several empties adjoin.
            for (i, other) in others.into_iter().enumerate() {
                let own = self.doc.node_length(other);
                if let Some(parent) = self.doc.parent(other).filter(|_| i < merged && !self.ranges.is_empty()) {
                    let index = self.ranges.index(&self.doc, parent, other);
                    for p in self.ranges.points() {
                        if p.node == other {
                            *p = Boundary::new(node, length + p.offset);
                        } else if p.node == parent && p.offset == index {
                            *p = Boundary::new(node, length);
                        }
                    }
                }
                length += own;
                self.detach(other);
                self.discard(other);
            }
        }
        if let Some(s) = self.ranges.selected {
            self.copy_selection(s.id);
        }
    }

    // ----- contents of ranges -----

    /// The node a point is before.
    fn node_at(&self, p: Boundary) -> Option<NodeId> {
        if self.doc.text(p.node).is_some() {
            return None;
        }
        self.doc.children(p.node).nth(p.offset)
    }

    /// Part of a text, comment or the like: a copy with it, unless it is only
    /// to go, and the rest without.
    fn take_text(
        &mut self,
        node: NodeId,
        from: usize,
        to: usize,
        take: Take,
    ) -> Result<Option<NodeId>, Failure> {
        let count = to.saturating_sub(from);
        let copy = if take == Take::Delete {
            None
        } else {
            let text = self.doc.substring_data(node, from, count)?;
            let copy = self.clone_one(node)?;
            self.doc.set_text(copy, &text)?;
            self.doc.retain_slice(node, copy, from);
            Some(copy)
        };
        if take != Take::Copy {
            self.replace_data(node, from, count, "")?;
        }
        Ok(copy)
    }

    /// Takes siblings from `first` up to and without `end`, all of them in the
    /// range, to the end of `to`.
    fn take_nodes(
        &mut self,
        first: Option<NodeId>,
        end: Option<NodeId>,
        to: Option<NodeId>,
        take: Take,
    ) -> Result<(), Failure> {
        let mut next = first;
        while let Some(node) = next.filter(|&n| Some(n) != end) {
            next = self.doc.next_sibling(node);
            match to {
                Some(to) if take == Take::Copy => {
                    let copy = self.clone_node(node, true)?;
                    self.doc.append_child(to, copy)?;
                }
                Some(to) => self.insert(to, node, None)?,
                None => {
                    self.detach(node);
                    self.discard(node);
                }
            }
        }
        Ok(())
    }

    /// What of `p.node` is behind the point, or before it, with copies of the
    /// elements around it up to a child of `common`. Goes from the inside to
    /// the outside, so depth does not matter.
    fn take_side(
        &mut self,
        p: Boundary,
        behind: bool,
        common: NodeId,
        take: Take,
    ) -> Result<Option<NodeId>, Failure> {
        let mut node = p.node;
        let mut taken = if self.doc.text(node).is_some() {
            let length = self.doc.node_length(node);
            let (from, to) = if behind {
                (p.offset, length)
            } else {
                (0, p.offset)
            };
            self.take_text(node, from, to, take)?
        } else {
            let at = self.node_at(p);
            let copy = self.copy_for(node, take)?;
            if behind {
                self.take_nodes(at, None, copy, take)?;
            } else {
                let first = self.doc.first_child(node);
                self.take_nodes(first, at, copy, take)?;
            }
            copy
        };
        while let Some(parent) = self.doc.parent(node).filter(|&n| n != common) {
            let copy = self.copy_for(parent, take)?;
            if behind {
                if let (Some(copy), Some(taken)) = (copy, taken) {
                    self.doc.append_child(copy, taken)?;
                }
                let next = self.doc.next_sibling(node);
                self.take_nodes(next, None, copy, take)?;
            } else {
                let first = self.doc.first_child(parent);
                self.take_nodes(first, Some(node), copy, take)?;
                if let (Some(copy), Some(taken)) = (copy, taken) {
                    self.insert(copy, taken, None)?;
                }
            }
            (node, taken) = (parent, copy);
        }
        Ok(taken)
    }

    fn copy_for(&mut self, node: NodeId, take: Take) -> Result<Option<NodeId>, Failure> {
        if take == Take::Delete {
            return Ok(None);
        }
        Ok(Some(self.clone_one(node)?))
    }

    /// `cloneContents`, `extractContents` and `deleteContents`: a fragment
    /// with what is in the range.
    fn take_range(&mut self, id: u32, take: Take) -> Result<Option<NodeId>, Failure> {
        let at = self.ranges.get(id).ok_or(GONE)?;
        let StaticRange { start, end } = at;
        let fragment = (take != Take::Delete).then(|| self.doc.create_fragment());
        if let Some(fragment) = fragment {
            self.made_like(start.node, fragment);
        }
        if at.collapsed() {
            return Ok(fragment);
        }
        let push = |state: &mut State, part: Option<NodeId>| match (fragment, part) {
            (Some(fragment), Some(part)) => state.insert(fragment, part, None),
            _ => Ok(()),
        };
        if start.node == end.node && self.doc.text(start.node).is_some() {
            let part = self.take_text(start.node, start.offset, end.offset, take)?;
            push(self, part)?;
            if take != Take::Copy {
                self.put_range(id, StaticRange { start, end: start });
            }
            return Ok(fragment);
        }
        let common = self.doc.range_common_ancestor(&at).ok_or(GONE)?;
        // The children of the common ancestor that are partly in the range.
        let partial = |doc: &Document, node: NodeId| {
            let mut up = std::iter::once(node).chain(doc.ancestors(node));
            up.find(|&n| n != common && doc.parent(n) == Some(common))
        };
        let first = partial(&self.doc, start.node);
        let last = partial(&self.doc, end.node);
        let from = match first {
            Some(n) => self.doc.next_sibling(n),
            None => self.node_at(start),
        };
        let to = match last {
            Some(n) => Some(n),
            None => self.node_at(end),
        };
        let mut next = from;
        while let Some(n) = next.filter(|&n| Some(n) != to) {
            if self.doc.kind(n) == Some(NodeKind::Doctype) && take != Take::Delete {
                return Err(DomError::Hierarchy.into());
            }
            next = self.doc.next_sibling(n);
        }
        // Where the range is afterwards.
        let place = match first {
            None => start,
            Some(first) => {
                let before = self.doc.boundary_before(first)?;
                Boundary::new(before.node, before.offset + 1)
            }
        };
        if first.is_some() {
            let part = self.take_side(start, true, common, take)?;
            push(self, part)?;
        }
        self.take_nodes(from, to, fragment, take)?;
        if last.is_some() {
            // The point has followed the changes, unless it was dropped.
            let end = self.ranges.get(id).map_or(end, |r| r.end);
            let part = self.take_side(end, false, common, take)?;
            push(self, part)?;
        }
        if take != Take::Copy {
            self.put_range(
                id,
                StaticRange {
                    start: place,
                    end: place,
                },
            );
        }
        Ok(fragment)
    }

    /// `insertNode`
    fn insert_at_range(&mut self, id: u32, node: NodeId) -> Result<(), Failure> {
        let at = self.ranges.get(id).ok_or(GONE)?;
        let start = at.start;
        let in_text = self.doc.is_text(start.node);
        let has_text = self.doc.text(start.node).is_some();
        let parent = match self.doc.parent(start.node).filter(|_| in_text) {
            Some(parent) => parent,
            None if has_text => return Err(DomError::Hierarchy.into()),
            None => start.node,
        };
        let fits = node != start.node
            && node != parent
            && !self.doc.ancestors(parent).any(|n| n == node)
            && !matches!(self.doc.kind(node), None | Some(NodeKind::Document))
            && !self.doc.is_shadow_root(node)
            && !self.is_document(node)
            && (self.doc.kind(node) != Some(NodeKind::Doctype) || self.is_document(parent));
        if !fits {
            return Err(DomError::Hierarchy.into());
        }
        let mut before = if in_text {
            Some(self.split_text(start.node, start.offset)?)
        } else {
            self.node_at(start)
        };
        if before == Some(node) {
            before = self.doc.next_sibling(node);
        }
        if self.is_document(parent) {
            self.check_document_child(parent, node, before, None)?;
        }
        self.detach(node);
        let count = match self.doc.kind(node) {
            Some(NodeKind::DocumentFragment) => self.doc.children(node).count(),
            _ => 1,
        };
        let offset = match before {
            Some(n) => self.doc.node_index(n),
            None => self.doc.node_length(parent),
        };
        self.insert(parent, node, before)?;
        if let Some(now) = self.ranges.get(id).filter(StaticRange::collapsed) {
            let end = Boundary::new(parent, offset + count);
            self.put_range(
                id,
                StaticRange {
                    start: now.start,
                    end,
                },
            );
        }
        Ok(())
    }

    /// `surroundContents`
    fn surround_range(&mut self, id: u32, parent: NodeId) -> Result<(), Failure> {
        let at = self.ranges.get(id).ok_or(GONE)?;
        let common = self.doc.range_common_ancestor(&at).ok_or(GONE)?;
        for p in [at.start, at.end] {
            let mut up = std::iter::once(p.node)
                .chain(self.doc.ancestors(p.node))
                .take_while(|&n| n != common);
            if up.any(|n| !self.doc.is_text(n)) {
                return Err(RangeError::State.into());
            }
        }
        if matches!(
            self.doc.kind(parent),
            Some(NodeKind::Document | NodeKind::Doctype | NodeKind::DocumentFragment)
        ) {
            return Err(RangeError::NodeType.into());
        }
        let fragment = self.take_range(id, Take::Extract)?;
        self.clear_children(parent);
        self.insert_at_range(id, parent)?;
        if let Some(fragment) = fragment {
            self.insert(parent, fragment, None)?;
        }
        let start = self.doc.boundary_before(parent)?;
        let end = Boundary::new(start.node, start.offset + 1);
        self.put_range(id, StaticRange { start, end });
        Ok(())
    }
}

// ----- natives -----

fn throw_range(scope: &mut v8::PinScope, error: RangeError) {
    let name = match error {
        RangeError::NodeType => "InvalidNodeTypeError",
        RangeError::IndexSize => "IndexSizeError",
        RangeError::State => "InvalidStateError",
        RangeError::WrongTree => "WrongDocumentError",
        RangeError::Tree(error) => {
            check(scope, Err(error));
            return;
        }
        _ => "InvalidStateError",
    };
    throw_dom(scope, name, &error.to_string());
}

fn throw(scope: &mut v8::PinScope, failure: Failure) {
    match failure {
        Failure::Range(error) => throw_range(scope, error),
        Failure::TooManyNodes => throw_too_many_nodes(scope),
    }
}

fn number(scope: &v8::PinScope, args: &Args, index: i32) -> u32 {
    args.get(index).uint32_value(scope).unwrap_or(0)
}

fn node(scope: &mut v8::PinScope, args: &Args, index: i32) -> Option<NodeId> {
    let node = node_arg(scope, args.get(index));
    if node.is_none() {
        throw_type_error(scope, "the parameter is not a node of this document");
    }
    node
}

/// Collects garbage if there are very many ranges or iterators.
fn make_room(scope: &mut v8::PinScope) {
    let full = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        state.ranges.is_full(&mut state.doc)
    };
    if full {
        scope.low_memory_notification();
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        state.ranges.sweep();
        state.ranges.sweep_iterators(&mut state.doc);
        state.ranges.collect_at = state.ranges.count() * 2;
    }
}

/// `rangeNew(object, id)`: a range at the start of the document or, with an
/// id, the object of a range that has none. Returns the id.
fn range_new(scope: Scope, args: Args, mut rv: Ret) {
    let Ok(object) = v8::Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let known = args.get(1).is_uint32().then(|| number(scope, &args, 1));
    if known.is_none() {
        make_room(scope);
    }
    let weak = v8::Weak::new(scope, object);
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let id = match known {
        Some(id) => {
            let ranges = &mut state.ranges;
            let place = ranges.places.get(id as usize).copied().unwrap_or(NOWHERE);
            if let Some(entry) = ranges.entries.get_mut(place as usize) {
                entry.object = Some(weak);
            }
            id
        }
        None => {
            let start = Boundary::new(state.doc.root(), 0);
            state.ranges.add(StaticRange { start, end: start }, Some(weak))
        }
    };
    rv.set_uint32(id);
}

/// `rangeGet(id, what)`: 0 the start's node, 1 its offset, 2 and 3 the same of
/// the end, 4 the common ancestor, 5 whether it is collapsed, 6 the text.
fn range_get(scope: Scope, args: Args, mut rv: Ret) {
    let (id, what) = (number(scope, &args, 0), number(scope, &args, 1));
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let Some(at) = state.ranges.get(id) else {
        return;
    };
    match what {
        0 => return_node(scope, &mut rv, state, Some(at.start.node)),
        1 => rv.set_uint32(at.start.offset as u32),
        2 => return_node(scope, &mut rv, state, Some(at.end.node)),
        3 => rv.set_uint32(at.end.offset as u32),
        4 => {
            let common = state.doc.range_common_ancestor(&at);
            return_node(scope, &mut rv, state, common);
        }
        5 => rv.set_bool(at.collapsed()),
        _ => rv.set(js_units(scope, &state.doc.range_units(&at)).into()),
    }
}

/// `rangeSet(id, how, node, offset)`: 0 `setStart`, 1 `setEnd`, 2 and 3 the
/// same before a node, 4 and 5 after it, 6 `selectNode`,
/// 7 `selectNodeContents`, 8 `collapse` to the end or, with an offset, the
/// start; 9 all of the range with the id `offset`. Returns whether it is the
/// selection.
fn range_set(scope: Scope, args: Args, mut rv: Ret) {
    let (id, how) = (number(scope, &args, 0), number(scope, &args, 1));
    // A throwing offset conversion must leave both boundaries untouched.
    let Some(offset) = args.get(3).uint32_value(scope) else {
        return;
    };
    let node = if how < 8 {
        let Some(node) = node(scope, &args, 2) else {
            return;
        };
        Some(node)
    } else {
        None
    };
    let result = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        set(state, id, how, node.unwrap_or(state.doc.root()), offset)
            .map(|()| state.ranges.selected.is_some_and(|s| s.id == id))
    };
    let shared = ffi::shared(scope);
    if !shared.highlights.borrow().is_empty() {
        shared.host.borrow_mut().highlights(true);
    }
    match result {
        Ok(selected) => rv.set_bool(selected),
        Err(error) => throw_range(scope, error),
    }
}

fn set(state: &mut State, id: u32, how: u32, node: NodeId, offset: u32) -> Result<(), RangeError> {
    let after = |mut p: Boundary| {
        p.offset += 1;
        p
    };
    let at = state.ranges.get(id).ok_or(GONE)?;
    match how {
        0 | 1 => state.put_end(id, how == 1, Boundary::new(node, offset as usize)),
        2 | 3 => state.put_end(id, how == 3, state.doc.boundary_before(node)?),
        4 | 5 => state.put_end(id, how == 5, after(state.doc.boundary_before(node)?)),
        6 => {
            let start = state.doc.boundary_before(node)?;
            let end = after(start);
            state.put_range(id, StaticRange { start, end });
            Ok(())
        }
        7 => {
            let start = Boundary::new(node, 0);
            state.doc.check_boundary(start)?;
            let end = Boundary::new(node, state.doc.node_length(node));
            state.put_range(id, StaticRange { start, end });
            Ok(())
        }
        8 => {
            let p = if offset > 0 { at.start } else { at.end };
            state.put_range(id, StaticRange { start: p, end: p });
            Ok(())
        }
        _ => {
            let other = state.ranges.get(offset).ok_or(GONE)?;
            state.put_range(id, other);
            Ok(())
        }
    }
}

fn sign(order: Ordering) -> i32 {
    order as i32
}

/// `rangeOrder(id, how, other)`: `compareBoundaryPoints` with the range
/// `other`.
fn range_order(scope: Scope, args: Args, mut rv: Ret) {
    let (id, how) = (number(scope, &args, 0), number(scope, &args, 1));
    let other = number(scope, &args, 2);
    let order = {
        let state = ffi::shared(scope).state.borrow();
        let (Some(a), Some(b)) = (state.ranges.get(id), state.ranges.get(other)) else {
            return;
        };
        // START_TO_START, START_TO_END, END_TO_END, END_TO_START: the names
        // have the point of the other range first.
        let mine = if matches!(how, 0 | 3) { a.start } else { a.end };
        let theirs = if matches!(how, 0 | 1) { b.start } else { b.end };
        state.doc.compare_boundaries(mine, theirs)
    };
    match order {
        Some(order) => rv.set_int32(sign(order)),
        None => throw_range(scope, RangeError::WrongTree),
    }
}

/// `rangePoint(id, node, offset, how)`: `comparePoint` or, if `how` is 1,
/// `isPointInRange`; 2 is `intersectsNode`.
fn range_point(scope: Scope, args: Args, mut rv: Ret) {
    let (id, how) = (number(scope, &args, 0), number(scope, &args, 3));
    let offset = number(scope, &args, 2) as usize;
    let Some(node) = node(scope, &args, 1) else {
        return;
    };
    let p = Boundary::new(node, offset);
    let result = {
        let state = ffi::shared(scope).state.borrow();
        let doc = &state.doc;
        let Some(at) = state.ranges.get(id) else {
            return;
        };
        if how == 2 {
            return rv.set_bool(doc.range_intersects(&at, node));
        }
        doc.compare_point(&at, p)
    };
    match (how, result) {
        (1, Err(RangeError::WrongTree)) => rv.set_bool(false),
        (1, Ok(order)) => rv.set_bool(order.is_eq()),
        (_, Ok(order)) => rv.set_int32(sign(order)),
        (_, Err(error)) => throw_range(scope, error),
    }
}

/// `rangeTake(id, what)`: 0 `cloneContents`, 1 `extractContents`,
/// 2 `deleteContents`.
fn range_take(scope: Scope, args: Args, mut rv: Ret) {
    let id = number(scope, &args, 0);
    let take = match number(scope, &args, 1) {
        0 => Take::Copy,
        1 => Take::Extract,
        _ => Take::Delete,
    };
    if !reserve_nodes(scope, 1) {
        return;
    }
    let result = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        let result = state.take_range(id, take);
        if let Ok(fragment @ Some(_)) = result {
            return_node(scope, &mut rv, state, fragment);
        }
        result
    };
    if let Err(failure) = result {
        throw(scope, failure);
    }
    settle(scope);
}

/// `rangeInsert(id, node, surround)`: `insertNode` and `surroundContents`.
fn range_insert(scope: Scope, args: Args, _rv: Ret) {
    let id = number(scope, &args, 0);
    let Some(node) = node(scope, &args, 1) else {
        return;
    };
    let surround = args.get(2).is_true();
    let result = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        if surround {
            state.surround_range(id, node)
        } else {
            state.insert_at_range(id, node)
        }
    };
    if let Err(failure) = result {
        throw(scope, failure);
    }
    settle(scope);
}

/// `rangeRects(id)`: the boxes of the text and the elements in a range as one
/// list of numbers, or `undefined` if the host does not know.
fn range_rects(scope: Scope, args: Args, mut rv: Ret) {
    let id = number(scope, &args, 0);
    let shared = ffi::shared(scope);
    let state = &mut *shared.state.borrow_mut();
    let Some(at) = state.ranges.get(id) else {
        return;
    };
    let rects = if state.is_connected(at.start.node) {
        let view = state.view();
        match shared.host.borrow_mut().range_rects(&view, &at) {
            Some(rects) => rects,
            None => return,
        }
    } else {
        Vec::new()
    };
    let values: Vec<v8::Local<v8::Value>> = rects
        .iter()
        .flatten()
        .map(|&v| v8::Number::new(scope, v).into())
        .collect();
    rv.set(v8::Array::new_with_elements(scope, &values).into());
}

/// `selection()`: `[id, direction, object]` of the selected range, or
/// `undefined`. The object is missing if there is none yet.
fn selection(scope: Scope, _args: Args, mut rv: Ret) {
    let state = ffi::shared(scope).state.borrow();
    let Some((selected, _)) = state.selection() else {
        return;
    };
    let direction = match selected.direction {
        SelectionDirection::None => 0,
        SelectionDirection::Forward => 1,
        SelectionDirection::Backward => 2,
    };
    let object = state.ranges.entry(selected.id);
    let object = object.and_then(|e| e.object.as_ref()?.to_local(scope));
    let values = [
        v8::Integer::new_from_unsigned(scope, selected.id).into(),
        v8::Integer::new(scope, direction).into(),
        match object {
            Some(object) => object.into(),
            None => v8::undefined(scope).into(),
        },
    ];
    rv.set(v8::Array::new_with_elements(scope, &values).into());
}

/// `select(id, backward)`: makes a range the selection, or nothing. Returns
/// whether that worked: it has to be in the document.
fn select(scope: Scope, args: Args, mut rv: Ret) {
    let id = args.get(0).is_uint32().then(|| number(scope, &args, 0));
    let direction = if args.get(1).is_true() {
        SelectionDirection::Backward
    } else {
        SelectionDirection::Forward
    };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let fits = id.is_none_or(|id| {
        state.ranges.get(id).is_some_and(|at| {
            state.doc.composed_root_node(at.start.node) == state.doc.root()
        })
    });
    if fits {
        state.select(id, direction);
    }
    rv.set_bool(fits);
}

/// `selectionHas(node, partly)`
fn selection_has(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = node(scope, &args, 0) else {
        return;
    };
    let partly = args.get(1).boolean_value(scope);
    let state = ffi::shared(scope).state.borrow();
    rv.set_bool(state.doc.selection_contains(node, partly));
}

// ----- text and nodes -----

/// `replaceData(node, offset, count, text)`
fn replace_data(scope: Scope, args: Args, _rv: Ret) {
    let (offset, count) = (number(scope, &args, 1), number(scope, &args, 2));
    let Some(text) = to_js_string(scope, args.get(3)) else {
        return;
    };
    let Some(node) = node(scope, &args, 0) else {
        return;
    };
    let result = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        if let Some(units) = crate::strings::lone_units(scope, text) {
            state.edit_data(node, offset as usize, count as usize, "", Some(&units))
        } else {
            with_str(scope, text, |text| {
                state.replace_data(node, offset as usize, count as usize, text)
            })
        }
    };
    if let Err(error) = result {
        throw_range(scope, error);
    }
    settle(scope);
}

/// `splitText(node, offset)`
fn split_text(scope: Scope, args: Args, mut rv: Ret) {
    let offset = number(scope, &args, 1);
    let Some(node) = node(scope, &args, 0) else {
        return;
    };
    if !reserve_nodes(scope, 1) {
        return;
    }
    let result = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        let result = state.split_text(node, offset as usize);
        if let Ok(new) = result {
            return_node(scope, &mut rv, state, Some(new));
        }
        result
    };
    if let Err(error) = result {
        throw_range(scope, error);
    }
    settle(scope);
}

/// `normalize(node)`
fn normalize(scope: Scope, args: Args, _rv: Ret) {
    let Some(node) = node(scope, &args, 0) else {
        return;
    };
    ffi::shared(scope).state.borrow_mut().normalize(node);
    settle(scope);
}

/// `equal(a, b)`: `isEqualNode`
fn equal(scope: Scope, args: Args, mut rv: Ret) {
    let Some(a) = node_arg(scope, args.get(0)) else {
        return;
    };
    let b = node_arg(scope, args.get(1));
    let shared = ffi::shared(scope);
    if let Some(b) = b {
        return rv.set_bool(shared.state.borrow().doc.is_equal_node(a, b));
    }
    let Some((other, b)) = crate::frames::node_elsewhere(scope, args.get(1)) else {
        return;
    };
    let (here, there) = (shared.state.borrow(), other.state.borrow());
    rv.set_bool(is_equal(&here.doc, a, &there.doc, b));
}

/// [`Document::is_equal_node`] for nodes of two documents, which have their
/// own numbers for most names.
fn is_equal(here: &Document, a: NodeId, there: &Document, b: NodeId) -> bool {
    let mut todo = vec![(a, b)];
    while let Some((a, b)) = todo.pop() {
        if !is_equal_shallow(here, a, there, b) {
            return false;
        }
        let (mut x, mut y) = (here.first_child(a), there.first_child(b));
        while let (Some(c), Some(d)) = (x, y) {
            todo.push((c, d));
            (x, y) = (here.next_sibling(c), there.next_sibling(d));
        }
        if x.is_some() || y.is_some() {
            return false;
        }
    }
    true
}

fn is_equal_shallow(here: &Document, a: NodeId, there: &Document, b: NodeId) -> bool {
    fn names(doc: &Document, n: NodeId) -> [Option<&str>; 3] {
        [doc.tag_name(n), doc.namespace_uri(n), doc.prefix(n)]
    }
    fn attributes(doc: &Document, n: NodeId) -> Vec<(Option<&str>, &str, &str)> {
        let of = |x: lean_dom::AttrRef| doc.attr_namespace_uri(n, x.namespace, x.name);
        let mut all: Vec<_> = doc.attrs(n).map(|x| (of(x), doc.atom_str(x.name), x.value)).collect();
        all.sort_unstable();
        all
    }
    here.node_type(a) == there.node_type(b)
        && names(here, a) == names(there, b)
        && here.text(a) == there.text(b)
        && here.instruction_target(a) == there.instruction_target(b)
        && here.doctype(a) == there.doctype(b)
        && here.attrs(a).len() == there.attrs(b).len()
        && attributes(here, a) == attributes(there, b)
}

/// `moveBefore(parent, node, reference)`
fn move_before(scope: Scope, args: Args, _rv: Ret) {
    let (Some(parent), Some(child)) = (node(scope, &args, 0), node(scope, &args, 1)) else {
        return;
    };
    let reference = if args.get(2).is_null_or_undefined() {
        None
    } else {
        let Some(reference) = node(scope, &args, 2) else {
            return;
        };
        Some(reference)
    };
    let result = ffi::shared(scope)
        .state
        .borrow_mut()
        .move_before(parent, child, reference);
    if check(scope, result) {
        settle(scope);
    }
}

// ----- walks -----

/// Asks the filter of a walk about a node. `None`: it threw.
fn ask(
    scope: &mut v8::PinScope,
    filter: v8::Local<v8::Value>,
    node: NodeId,
) -> Option<Filter> {
    let Ok(filter) = v8::Local::<v8::Function>::try_from(filter) else {
        return Some(Filter::Accept);
    };
    let object = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        wrap(scope, state, node)
    }?;
    crate::html::complete(scope);
    let this = v8::undefined(scope).into();
    let answer = filter.call(scope, this, &[object.into()])?;
    Some(match answer.uint32_value(scope)? {
        1 => Filter::Accept,
        2 => Filter::Reject,
        _ => Filter::Skip,
    })
}

/// `walk(root, whatToShow, current, go, filter)`: a method of a `TreeWalker`.
/// `filter` is a function of the prelude or `undefined`.
fn walk(scope: Scope, args: Args, mut rv: Ret) {
    let (Some(root), Some(current)) = (node(scope, &args, 0), node(scope, &args, 2)) else {
        return;
    };
    let what = number(scope, &args, 1);
    let go = match number(scope, &args, 3) {
        0 => Go::Parent,
        1 => Go::FirstChild,
        2 => Go::LastChild,
        3 => Go::NextSibling,
        4 => Go::PreviousSibling,
        5 => Go::Next,
        _ => Go::Previous,
    };
    let mut walk = TreeWalk::new(root, what, current, go);
    let mut answer = None;
    loop {
        v8::scope!(let scope, scope);
        let step = {
            let state = ffi::shared(scope).state.borrow();
            walk.advance(&state.doc, answer)
        };
        match step {
            Step::Ask(node) => {
                answer = ask(scope, args.get(4), node);
                if answer.is_none() {
                    return;
                }
            }
            Step::Done(found) => {
                let state = &mut *ffi::shared(scope).state.borrow_mut();
                return return_node(scope, &mut rv, state, found);
            }
        }
    }
}

/// `iterator(object, root, whatToShow)`: a node iterator. Returns its id.
fn iterator_new(scope: Scope, args: Args, mut rv: Ret) {
    let Ok(object) = v8::Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let Some(root) = node(scope, &args, 1) else {
        return;
    };
    let what = number(scope, &args, 2);
    make_room(scope);
    let weak = v8::Weak::new(scope, object);
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let id = state.doc.create_node_iterator(root, what);
    let new = Some(Iterator { id, object: weak });
    let ranges = &mut state.ranges;
    let number = match ranges.iterators_free.pop() {
        Some(number) => {
            ranges.iterators[number as usize] = new;
            number
        }
        None => {
            ranges.iterators.push(new);
            ranges.iterators.len() as u32 - 1
        }
    };
    rv.set_uint32(number);
}

fn iterator_id(state: &State, number: u32) -> Option<IteratorId> {
    let slot = state.ranges.iterators.get(number as usize)?;
    slot.as_ref().map(|i| i.id)
}

/// `iteratorAt(id, before)`: `referenceNode` or
/// `pointerBeforeReferenceNode`.
fn iterator_at(scope: Scope, args: Args, mut rv: Ret) {
    let number = number(scope, &args, 0);
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    let at = iterator_id(state, number).and_then(|id| state.doc.iterator_reference(id));
    match at {
        Some((_, before)) if args.get(1).is_true() => rv.set_bool(before),
        at => return_node(scope, &mut rv, state, at.map(|a| a.0)),
    }
}

/// `iterate(id, forward, filter)`: `nextNode` and `previousNode`.
fn iterate(scope: Scope, args: Args, mut rv: Ret) {
    let number = number(scope, &args, 0);
    let forward = args.get(1).is_true();
    let walk = {
        let state = ffi::shared(scope).state.borrow();
        iterator_id(&state, number).and_then(|id| state.doc.iterate(id, forward))
    };
    let Some(mut walk) = walk else {
        return rv.set_null();
    };
    let mut answer = None;
    loop {
        v8::scope!(let scope, scope);
        let step = {
            let state = &mut *ffi::shared(scope).state.borrow_mut();
            walk.advance(&mut state.doc, answer)
        };
        match step {
            Step::Ask(node) => {
                answer = ask(scope, args.get(2), node);
                if answer.is_none() {
                    return;
                }
            }
            Step::Done(found) => {
                let state = &mut *ffi::shared(scope).state.borrow_mut();
                return return_node(scope, &mut rv, state, found);
            }
        }
    }
}

/// Adds the functions of this module to the object only the prelude sees.
pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    add_native(s, natives, "rangeNew", range_new);
    add_native(s, natives, "rangeGet", range_get);
    add_native(s, natives, "rangeSet", range_set);
    add_native(s, natives, "rangeOrder", range_order);
    add_native(s, natives, "rangePoint", range_point);
    add_native(s, natives, "rangeTake", range_take);
    add_native(s, natives, "rangeInsert", range_insert);
    add_native(s, natives, "rangeRects", range_rects);
    add_native(s, natives, "selection", selection);
    add_native(s, natives, "select", select);
    add_native(s, natives, "selectionHas", selection_has);
    add_native(s, natives, "replaceData", replace_data);
    add_native(s, natives, "splitText", split_text);
    add_native(s, natives, "normalize", normalize);
    add_native(s, natives, "equal", equal);
    add_native(s, natives, "moveBefore", move_before);
    add_native(s, natives, "walk", walk);
    add_native(s, natives, "iterator", iterator_new);
    add_native(s, natives, "iteratorAt", iterator_at);
    add_native(s, natives, "iterate", iterate);
}
