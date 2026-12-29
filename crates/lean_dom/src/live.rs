//! What follows changes of the tree: live ranges, node iterators and the
//! selection.
//!
//! All of it is in one box that exists only once there is a range or an
//! iterator. A node in which one of their points is, or was, has the flag
//! `MAY_POINT`, and so have all its ancestors; changes elsewhere cost one
//! comparison. Offsets in text are in UTF-16 units, as scripts count them.

use std::cmp::Ordering;
use std::fmt;

use crate::document::{Document, DomError, NodeId, NodeKind, MAY_POINT};
use crate::walk::{shown, Filter, Step};

/// A place in the tree: before the child, or the UTF-16 unit, number `offset`
/// of `node`, or at its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Boundary {
    /// The container.
    pub node: NodeId,
    /// Children or UTF-16 units before the place.
    pub offset: usize,
}

impl Boundary {
    /// The boundary point (`node`, `offset`).
    pub fn new(node: NodeId, offset: usize) -> Boundary {
        Boundary { node, offset }
    }
}

/// Two boundary points: a `StaticRange`, or what a live range is now. All that
/// the standard has in `AbstractRange`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StaticRange {
    /// Where it begins.
    pub start: Boundary,
    /// Where it ends.
    pub end: Boundary,
}

impl StaticRange {
    /// `AbstractRange.collapsed`
    pub fn collapsed(&self) -> bool {
        self.start == self.end
    }

    /// Whether both points exist in one tree and are in order, which nobody
    /// guarantees for a `StaticRange`.
    pub fn is_valid(&self, doc: &Document) -> bool {
        [self.start, self.end].iter().all(|p| doc.check_boundary(*p).is_ok())
            && doc.compare_boundaries(self.start, self.end).is_some_and(Ordering::is_le)
    }
}

/// A live range of a [`Document`]. It exists until
/// [`Document::drop_range`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RangeId(u32);

/// A `NodeIterator` of a [`Document`]. It exists until
/// [`Document::drop_iterator`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct IteratorId(u32);

/// Why an operation on a range or on text was refused. Nothing has changed
/// then, except where noted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RangeError {
    /// `InvalidNodeTypeError`: not a node that can be there.
    NodeType,
    /// `IndexSizeError`: the offset is beyond the end.
    IndexSize,
    /// `InvalidStateError`: the range contains part of a node that is not
    /// text, or has been dropped.
    State,
    /// `WrongDocumentError`: the points are in different trees.
    WrongTree,
    /// The tree does not allow the change.
    Tree(DomError),
}

impl From<DomError> for RangeError {
    fn from(e: DomError) -> RangeError {
        RangeError::Tree(e)
    }
}

impl fmt::Display for RangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RangeError::NodeType => f.write_str("a range cannot have a boundary there"),
            RangeError::IndexSize => f.write_str("offset is beyond the end of the node"),
            RangeError::State => f.write_str("the range does not allow this operation"),
            RangeError::WrongTree => f.write_str("boundary points are in different trees"),
            RangeError::Tree(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for RangeError {}

/// Which end of the selection moves with the user.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SelectionDirection {
    /// `none`: made without a direction, as by a double click. The anchor is
    /// the start.
    None,
    /// The anchor is the start.
    #[default]
    Forward,
    /// The anchor is the end.
    Backward,
}

/// The selection of a document; see [`Document::selection`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    /// The live range, for `getRangeAt(0)`. Changing it changes the selection.
    pub range: RangeId,
    /// Where it was begun.
    pub anchor: Boundary,
    /// The end that moves.
    pub focus: Boundary,
    /// Whether the focus is behind the anchor or before it.
    pub direction: SelectionDirection,
}

#[derive(Clone, Copy, Debug)]
struct NodeIterator {
    root: NodeId,
    reference: NodeId,
    /// Whether the pointer is before the reference.
    before: bool,
    what_to_show: u32,
}

#[derive(Debug, Default)]
pub(crate) struct LiveStore {
    ranges: Vec<Option<StaticRange>>,
    iterators: Vec<Option<NodeIterator>>,
    selection: Option<(RangeId, SelectionDirection)>,
    /// The index of a child of a parent that was asked for last.
    known: Option<(NodeId, NodeId, usize)>,
}

impl LiveStore {
    pub fn bytes(&self) -> usize {
        std::mem::size_of::<LiveStore>()
            + self.ranges.capacity() * std::mem::size_of::<Option<StaticRange>>()
            + self.iterators.capacity() * std::mem::size_of::<Option<NodeIterator>>()
    }

    fn points(&mut self) -> impl Iterator<Item = &mut Boundary> {
        self.ranges.iter_mut().flatten().flat_map(|r| [&mut r.start, &mut r.end])
    }
}

fn store<T>(slots: &mut Vec<Option<T>>, value: T) -> u32 {
    let at = slots.iter().position(Option::is_none).unwrap_or_else(|| {
        slots.push(None);
        slots.len() - 1
    });
    slots[at] = Some(value);
    at as u32
}

/// The length of a string as scripts see it.
fn utf16_len(s: &str) -> usize {
    s.bytes().map(|b| usize::from(b & 0xC0 != 0x80) + usize::from(b >= 0xF0)).sum()
}

/// The byte position of a UTF-16 offset, and whether it is in the middle of
/// the character that starts there. `None` beyond the end.
fn utf16_position(s: &str, offset: usize) -> Option<(usize, bool)> {
    if s.is_ascii() {
        return (offset <= s.len()).then_some((offset, false));
    }
    let mut units = 0;
    for (at, c) in s.char_indices() {
        if units == offset {
            return Some((at, false));
        }
        units += c.len_utf16();
        if units > offset {
            return Some((at, true));
        }
    }
    (units == offset).then_some((s.len(), false))
}

/// The part of `s` between two UTF-16 offsets; half a surrogate pair at an end
/// becomes U+FFFD, as this crate stores UTF-8.
fn utf16_slice(s: &str, from: usize, to: usize) -> String {
    let (Some((a, half_a)), Some((b, half_b))) = (utf16_position(s, from), utf16_position(s, to))
    else {
        return String::new();
    };
    if from >= to {
        return String::new();
    }
    let after = |at: usize| at + s[at..].chars().next().map_or(0, char::len_utf8);
    let a = if half_a { after(a) } else { a };
    let mut out = String::new();
    if half_a {
        out.push('\u{FFFD}');
    }
    out.push_str(s.get(a..b).unwrap_or(""));
    if half_b {
        out.push('\u{FFFD}');
    }
    out
}

/// What [`Document::take_range`] does with what is in a range.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Take {
    Copy,
    Extract,
    Delete,
}

impl Document {
    // ----- boundary points -----

    /// The number of UTF-16 units of a text or comment node, else the number
    /// of children (*length* in the standard). O(length).
    pub fn node_length(&self, id: NodeId) -> usize {
        match self.text(id) {
            Some(t) => utf16_len(t),
            None => self.children(id).count(),
        }
    }

    /// The number of siblings before a node (*index*). O(index).
    pub fn node_index(&self, id: NodeId) -> usize {
        std::iter::successors(self.prev_sibling(id), |&n| self.prev_sibling(n)).count()
    }

    /// Whether a range may have a boundary there.
    pub fn check_boundary(&self, p: Boundary) -> Result<(), RangeError> {
        match self.kind(p.node) {
            None => Err(RangeError::Tree(DomError::StaleNode)),
            Some(NodeKind::Doctype) => Err(RangeError::NodeType),
            Some(_) if p.offset > 0 && p.offset > self.node_length(p.node) => {
                Err(RangeError::IndexSize)
            }
            Some(_) => Ok(()),
        }
    }

    /// The order of two boundary points in tree order; `None` if they are in
    /// different trees. Shadow trees are trees of their own. O(depth +
    /// siblings).
    pub fn compare_boundaries(&self, a: Boundary, b: Boundary) -> Option<Ordering> {
        if a.node == b.node {
            return Some(a.offset.cmp(&b.offset));
        }
        let path = |n: NodeId| {
            let mut path: Vec<NodeId> = std::iter::once(n).chain(self.ancestors(n)).collect();
            path.reverse();
            path
        };
        let (pa, pb) = (path(a.node), path(b.node));
        if pa[0] != pb[0] {
            return None;
        }
        let common = pa.iter().zip(&pb).take_while(|(x, y)| x == y).count();
        Some(match (pa.get(common), pb.get(common)) {
            // One of them contains the other.
            (None, Some(&child)) if self.is_index_below(child, a.offset) => Ordering::Greater,
            (None, _) => Ordering::Less,
            (Some(&child), None) if self.is_index_below(child, b.offset) => Ordering::Less,
            (_, None) => Ordering::Greater,
            (Some(&x), Some(&y)) if self.is_sibling_before(x, y) => Ordering::Less,
            _ => Ordering::Greater,
        })
    }

    /// Whether the index of a node is less than `n`. O(min(index, n)).
    fn is_index_below(&self, id: NodeId, n: usize) -> bool {
        let before = std::iter::successors(self.prev_sibling(id), |&n| self.prev_sibling(n));
        n > 0 && before.take(n).count() < n
    }

    /// Whether `x` comes before its sibling `y`. Looks in both directions, so
    /// that near siblings are found soon.
    pub(crate) fn is_sibling_before(&self, x: NodeId, y: NodeId) -> bool {
        let (mut forward, mut back) = (self.next_sibling(x), self.prev_sibling(x));
        loop {
            match (forward, back) {
                (Some(n), _) if n == y => return true,
                (_, Some(n)) if n == y => return false,
                (None, _) => return false,
                (_, None) => return true,
                (Some(f), Some(b)) => {
                    (forward, back) = (self.next_sibling(f), self.prev_sibling(b));
                }
            }
        }
    }

    // ----- following changes -----

    fn live_store(&mut self) -> &mut LiveStore {
        self.followers.get_or_insert_default()
    }

    /// Marks a node and its ancestors as having a point in them. Amortised
    /// O(1).
    pub(crate) fn mark_may_point(&mut self, id: NodeId) {
        let mut next = Some(id);
        while let Some(n) = next.filter(|&n| self.is_alive(n)) {
            next = self.parent(n);
            let n = self.node_mut(n);
            if n.flags & MAY_POINT != 0 {
                break;
            }
            n.flags |= MAY_POINT;
        }
    }

    /// The index of a child, counted from the ends of its siblings and from
    /// the one asked for last.
    fn live_index(&mut self, parent: NodeId, child: NodeId) -> usize {
        let known = self.followers.as_ref().and_then(|l| l.known).filter(|k| k.0 == parent);
        let (mut forward, mut back) = (Some(child), child);
        let mut steps = 0;
        let index = loop {
            if let Some((_, node, index)) = known {
                if back == node {
                    break index + steps;
                }
                if forward == Some(node) {
                    break index - steps;
                }
            }
            let Some(p) = self.prev_sibling(back) else { break steps };
            back = p;
            forward = forward.and_then(|f| self.next_sibling(f));
            steps += 1;
        };
        self.live_store().known = Some((parent, child, index));
        index
    }

    /// Whether a point in the child list of `parent` might be behind some
    /// child.
    fn has_points_in_list(&mut self, parent: NodeId) -> bool {
        self.live_store().points().any(|p| p.node == parent && p.offset > 0)
    }

    /// Called before a node is inserted before `reference` in a parent with
    /// `MAY_POINT`.
    #[cold]
    pub(crate) fn live_insert(&mut self, parent: NodeId, child: NodeId, reference: NodeId) {
        if !self.has_points_in_list(parent) {
            self.live_store().known = None;
            return;
        }
        let index = self.live_index(parent, reference);
        let store = self.live_store();
        store.known = Some((parent, child, index));
        for p in store.points().filter(|p| p.node == parent && p.offset > index) {
            p.offset += 1;
        }
    }

    /// Called before a node is taken out of a parent with `MAY_POINT`.
    #[cold]
    pub(crate) fn live_remove(&mut self, parent: NodeId, child: NodeId) {
        let inside = self.node(child).flags & MAY_POINT != 0;
        if !inside && !self.has_points_in_list(parent) {
            self.live_store().known = None;
            return;
        }
        let index = self.live_index(parent, child);
        let (prev, next) = (self.prev_sibling(child), self.next_sibling(child));
        let Some(mut store) = self.followers.take() else { return };
        store.known = match (prev, next) {
            (Some(p), _) => Some((parent, p, index - 1)),
            (None, next) => next.map(|n| (parent, n, index)),
        };
        for p in store.points() {
            if p.node == parent {
                p.offset -= usize::from(p.offset > index);
            } else if inside && self.is_inclusive_ancestor(child, p.node) {
                *p = Boundary::new(parent, index);
            }
        }
        if inside {
            for i in store.iterators.iter_mut().flatten() {
                if !self.is_inclusive_ancestor(child, i.reference)
                    || self.is_inclusive_ancestor(child, i.root)
                {
                    continue;
                }
                if i.before {
                    // The first node after it that stays, inside the root.
                    let after = std::iter::once(child)
                        .chain(self.ancestors(child))
                        .take_while(|&n| n != i.root)
                        .find_map(|n| self.next_sibling(n));
                    if let Some(n) = after {
                        i.reference = n;
                        continue;
                    }
                    i.before = false;
                }
                i.reference = match prev {
                    Some(mut n) => {
                        while let Some(last) = self.last_child(n) {
                            n = last;
                        }
                        n
                    }
                    None => parent,
                };
            }
        }
        // New places of points are marked, as `parent` is.
        let references: Vec<NodeId> = store.iterators.iter().flatten().map(|i| i.reference).collect();
        self.followers = Some(store);
        if inside {
            for n in references {
                self.mark_may_point(n);
            }
        }
    }

    /// Called for a node with `MAY_POINT` that is freed: a detached root or
    /// something below it.
    #[cold]
    pub(crate) fn live_free(&mut self, id: NodeId) {
        let root = self.root();
        let Some(store) = &mut self.followers else { return };
        store.known = None;
        for p in store.points().filter(|p| p.node == id) {
            *p = Boundary::new(root, 0);
        }
        for i in store.iterators.iter_mut().flatten() {
            if i.reference == id || i.root == id {
                (i.root, i.reference) = (root, root);
            }
        }
        self.mark_may_point(root);
    }

    fn is_inclusive_ancestor(&self, a: NodeId, node: NodeId) -> bool {
        a == node || self.ancestors(node).any(|n| n == a)
    }

    /// Called when `count` units at `offset` of a text have become `new`.
    #[cold]
    pub(crate) fn live_replace(&mut self, id: NodeId, offset: usize, count: usize, new: usize) {
        for p in self.live_store().points().filter(|p| p.node == id && p.offset > offset) {
            p.offset = if p.offset <= offset + count { offset } else { p.offset - count + new };
        }
    }

    // ----- text by units -----

    /// Exact code units when the UTF-8 view of CharacterData is lossy.
    pub fn raw_data(&self, id: NodeId) -> Option<&[u16]> {
        self.raw_data.get(&id).map(Vec::as_slice)
    }

    /// Whether a textContent read may need the UTF-16 path.
    pub fn has_raw_data(&self) -> bool {
        !self.raw_data.is_empty()
    }

    /// Restore the original code units after writing their scalar projection.
    pub fn retain_raw_data(&mut self, id: NodeId, units: &[u16]) {
        if let Some(text) = self.text(id) {
            if text.contains('\u{FFFD}') && text.encode_utf16().ne(units.iter().copied())
                && String::from_utf16_lossy(units) == text
            {
                self.raw_data.insert(id, units.to_vec());
            }
        }
    }

    /// Append the DOM code units of a CharacterData node.
    pub fn extend_data(&self, id: NodeId, units: &mut Vec<u16>) {
        if let Some(raw) = self.raw_data(id) {
            units.extend_from_slice(raw);
        } else if let Some(text) = self.text(id) {
            units.extend(text.encode_utf16());
        }
    }

    /// Keep a copied interval exact if it contains an unpaired surrogate.
    pub fn retain_slice(&mut self, src: NodeId, dst: NodeId, start: usize) {
        if let Some(text) = self.text(dst).filter(|s| s.contains('\u{FFFD}')) {
            let end = start.saturating_add(utf16_len(text));
            let mut units = Vec::new();
            self.extend_data(src, &mut units);
            if let Some(slice) = units.get(start..end) {
                self.retain_raw_data(dst, slice);
            }
        }
    }

    /// Replace a UTF-16 interval, joining pairs before projecting to UTF-8.
    pub fn replace_data_utf16(
        &mut self, id: NodeId, offset: usize, count: usize, data: &[u16],
    ) -> Result<(), RangeError> {
        let text = self.text(id).ok_or(RangeError::Tree(DomError::WrongKind))?;
        let mut units = self.raw_data(id).map_or_else(
            || text.encode_utf16().collect::<Vec<_>>(), |u| u.to_vec(),
        );
        if offset > units.len() {
            return Err(RangeError::IndexSize);
        }
        let appending = offset == units.len();
        let count = count.min(units.len() - offset);
        units.splice(offset..offset + count, data.iter().copied());
        self.put_units(id, units)?;
        // As in append_text, normalization has already moved the points
        // from the next node into the appended interval.
        if !appending && self.node(id).flags & MAY_POINT != 0 {
            self.live_replace(id, offset, count, data.len());
        }
        Ok(())
    }

    // Write a complete run without moving boundary points a second time.
    fn put_units(&mut self, id: NodeId, units: Vec<u16>) -> Result<(), DomError> {
        #[cfg(test)]
        tests::PROJECTED_UNITS.with(|n| n.set(n.get() + units.len()));
        match String::from_utf16(&units) {
            Ok(s) => self.put_text(id, &s)?,
            Err(_) => {
                self.put_text(id, &String::from_utf16_lossy(&units))?;
                self.raw_data.insert(id, units);
            }
        }
        Ok(())
    }

    /// `node.substringData(offset, count)`
    pub fn substring_data(&self, id: NodeId, offset: usize, count: usize) -> Result<String, RangeError> {
        let text = self.text(id).ok_or(RangeError::Tree(DomError::WrongKind))?;
        let len = utf16_len(text);
        if offset > len {
            return Err(RangeError::IndexSize);
        }
        Ok(utf16_slice(text, offset, len.min(offset.saturating_add(count))))
    }

    /// `node.replaceData(offset, count, data)` in UTF-16 units; `insertData`,
    /// `appendData` and `deleteData` are special cases. Unlike
    /// [`Document::set_text`], this keeps the boundary points in the parts that
    /// stay. Unpaired units remain available via [Self::raw_data].
    pub fn replace_data(
        &mut self,
        id: NodeId,
        offset: usize,
        count: usize,
        data: &str,
    ) -> Result<(), RangeError> {
        let text = self.text(id).ok_or(RangeError::Tree(DomError::WrongKind))?;
        let len = utf16_len(text);
        if offset > len {
            return Err(RangeError::IndexSize);
        }
        let count = count.min(len - offset);
        if offset == len {
            // Nothing is behind it.
            return Ok(self.append_text(id, data)?);
        }
        let (start, split_start) = utf16_position(text, offset).ok_or(RangeError::IndexSize)?;
        let (end, split_end) = utf16_position(text, offset + count).ok_or(RangeError::IndexSize)?;
        if split_start || split_end || self.raw_data(id).is_some() {
            let units: Vec<_> = data.encode_utf16().collect();
            return self.replace_data_utf16(id, offset, count, &units);
        }
        let new = [&text[..start], data, &text[end..]].concat();
        self.put_text(id, &new)?;
        if self.node(id).flags & MAY_POINT != 0 {
            self.live_replace(id, offset, count, utf16_len(data));
        }
        Ok(())
    }

    /// `text.splitText(offset)`: moves what is behind `offset` to a new text
    /// node, the next sibling if the node has a parent.
    pub fn split_text(&mut self, id: NodeId, offset: usize) -> Result<NodeId, RangeError> {
        if !self.is_text(id) {
            return Err(RangeError::Tree(DomError::WrongKind));
        }
        let rest = self.substring_data(id, offset, usize::MAX)?;
        let new = if self.is_cdata(id) {
            self.create_cdata(&rest)
        } else {
            self.create_text(&rest)
        };
        self.retain_slice(id, new, offset);
        if let Some(parent) = self.parent(id) {
            self.insert_before(parent, new, self.next_sibling(id))?;
            if self.node(id).flags & MAY_POINT != 0 {
                for p in self.live_store().points() {
                    if p.node == id && p.offset > offset {
                        *p = Boundary::new(new, p.offset - offset);
                    }
                }
                self.mark_may_point(new);
            }
            if self.node(parent).flags & MAY_POINT != 0 && self.has_points_in_list(parent) {
                let after = self.live_index(parent, id) + 1;
                for p in self.live_store().points() {
                    if p.node == parent && p.offset == after {
                        p.offset += 1;
                    }
                }
            }
        }
        self.replace_data(id, offset, usize::MAX, "")?;
        Ok(new)
    }

    /// `node.normalize()`: joins adjacent text nodes below `id` and removes
    /// empty ones, leaving out CDATA sections. Boundary points move along.
    /// Returns the removed nodes, which are detached and not freed, as scripts
    /// may hold them. O(subtree).
    pub fn normalize(&mut self, id: NodeId) -> Vec<NodeId> {
        let plain = |doc: &Document, n: NodeId| doc.is_text(n) && !doc.is_cdata(n);
        let mut removed = Vec::new();
        let mut next = self.descendants(id).next();
        while let Some(node) = next {
            if !plain(self, node) {
                next = self.next_in(id, node);
                continue;
            }
            if self.text(node) == Some("") {
                next = self.next_after(id, node);
                let _ = self.detach(node);
                removed.push(node);
                continue;
            }
            let parent = self.parent(node).unwrap_or(id);
            let points = self.followers.is_some() && self.node(parent).flags & MAY_POINT != 0;
            let mut length = 0;
            let mut units = Vec::new();
            while let Some(other) = self.next_sibling(node).filter(|&n| plain(self, n)) {
                if points {
                    if length == 0 {
                        length = self.node_length(node);
                    }
                    let index = self.live_index(parent, other);
                    for p in self.live_store().points() {
                        if p.node == other {
                            *p = Boundary::new(node, length + p.offset);
                        } else if p.node == parent && p.offset == index {
                            *p = Boundary::new(node, length);
                        }
                    }
                    self.mark_may_point(node);
                    length += self.node_length(other);
                }
                // Stay on the amortised UTF-8 append path until a sibling
                // can complete a surrogate pair. Project the rest just once.
                if !units.is_empty() || self.raw_data(other).is_some() {
                    if units.is_empty() {
                        self.extend_data(node, &mut units);
                    }
                    self.extend_data(other, &mut units);
                } else if let Some(text) = self.text(other).filter(|s| !s.is_empty()) {
                    let _ = self.append_text(node, &text.to_owned());
                }
                let _ = self.detach(other);
                removed.push(other);
            }
            if !units.is_empty() {
                let _ = self.put_units(node, units);
            }
            next = self.next_after(id, node);
        }
        removed
    }

    /// The next node in tree order inside `root`.
    fn next_in(&self, root: NodeId, id: NodeId) -> Option<NodeId> {
        self.first_child(id).or_else(|| self.next_after(root, id))
    }

    /// The same without what is below `id`.
    fn next_after(&self, root: NodeId, id: NodeId) -> Option<NodeId> {
        std::iter::once(id)
            .chain(self.ancestors(id))
            .take_while(|&n| n != root)
            .find_map(|n| self.next_sibling(n))
    }

    // ----- ranges -----

    /// `document.createRange()`: a live range, collapsed at the start of the
    /// document. Free it with [`Document::drop_range`]: changes in places with
    /// ranges look at all of them.
    pub fn create_range(&mut self) -> RangeId {
        let start = Boundary::new(self.root(), 0);
        self.mark_may_point(start.node);
        RangeId(store(&mut self.live_store().ranges, StaticRange { start, end: start }))
    }

    /// Ends a range. If it is that of the selection, the selection is empty.
    pub fn drop_range(&mut self, range: RangeId) {
        let Some(live) = &mut self.followers else { return };
        if live.selection.is_some_and(|s| s.0 == range) {
            live.selection = None;
        }
        if let Some(slot) = live.ranges.get_mut(range.0 as usize) {
            *slot = None;
        }
    }

    /// The boundary points of a range as they are now; `None` if it was
    /// dropped.
    pub fn range(&self, range: RangeId) -> Option<StaticRange> {
        *self.followers.as_ref()?.ranges.get(range.0 as usize)?
    }

    /// Sets both points, which must be in order.
    fn put_range(&mut self, range: RangeId, to: StaticRange) -> Result<(), RangeError> {
        let slot = self.live_store().ranges.get_mut(range.0 as usize);
        *slot.and_then(|s| s.as_mut()).ok_or(RangeError::State)? = to;
        self.mark_may_point(to.start.node);
        self.mark_may_point(to.end.node);
        Ok(())
    }

    /// `range.setStart(node, offset)`: the end moves along if it would be
    /// before it or in another tree.
    pub fn set_range_start(&mut self, range: RangeId, to: Boundary) -> Result<(), RangeError> {
        self.check_boundary(to)?;
        let old = self.range(range).ok_or(RangeError::State)?;
        let fits = self.compare_boundaries(to, old.end).is_some_and(Ordering::is_le);
        let end = if fits { old.end } else { to };
        self.put_range(range, StaticRange { start: to, end })
    }

    /// `range.setEnd(node, offset)`: the start moves along if it would be
    /// behind it or in another tree.
    pub fn set_range_end(&mut self, range: RangeId, to: Boundary) -> Result<(), RangeError> {
        self.check_boundary(to)?;
        let old = self.range(range).ok_or(RangeError::State)?;
        let fits = self.compare_boundaries(old.start, to).is_some_and(Ordering::is_le);
        let start = if fits { old.start } else { to };
        self.put_range(range, StaticRange { start, end: to })
    }

    /// `range.collapse(toStart)`
    pub fn collapse_range(&mut self, range: RangeId, to_start: bool) -> Result<(), RangeError> {
        let old = self.range(range).ok_or(RangeError::State)?;
        let at = if to_start { old.start } else { old.end };
        self.put_range(range, StaticRange { start: at, end: at })
    }

    /// The place before a node, for `setStartBefore` and the like; that after
    /// it has an offset greater by 1.
    pub fn boundary_before(&self, node: NodeId) -> Result<Boundary, RangeError> {
        let parent = self.parent(node).ok_or(RangeError::NodeType)?;
        Ok(Boundary::new(parent, self.node_index(node)))
    }

    /// `range.selectNode(node)`
    pub fn select_node(&mut self, range: RangeId, node: NodeId) -> Result<(), RangeError> {
        let start = self.boundary_before(node)?;
        let end = Boundary::new(start.node, start.offset + 1);
        self.put_range(range, StaticRange { start, end })
    }

    /// `range.selectNodeContents(node)`
    pub fn select_node_contents(&mut self, range: RangeId, node: NodeId) -> Result<(), RangeError> {
        self.check_boundary(Boundary::new(node, 0))?;
        let end = Boundary::new(node, self.node_length(node));
        self.put_range(range, StaticRange { start: Boundary::new(node, 0), end })
    }

    /// `range.commonAncestorContainer`; `None` for points in different trees.
    pub fn range_common_ancestor(&self, range: &StaticRange) -> Option<NodeId> {
        std::iter::once(range.start.node)
            .chain(self.ancestors(range.start.node))
            .find(|&n| self.is_inclusive_ancestor(n, range.end.node))
    }

    /// `range.comparePoint(node, offset)`: whether the point is before
    /// (`Less`), in or after the range.
    pub fn compare_point(&self, range: &StaticRange, p: Boundary) -> Result<Ordering, RangeError> {
        let to_start = self.compare_boundaries(p, range.start).ok_or(RangeError::WrongTree)?;
        self.check_boundary(p)?;
        if to_start.is_lt() {
            return Ok(Ordering::Less);
        }
        let after = self.compare_boundaries(p, range.end).is_some_and(Ordering::is_gt);
        Ok(if after { Ordering::Greater } else { Ordering::Equal })
    }

    /// `range.intersectsNode(node)`
    pub fn range_intersects(&self, range: &StaticRange, node: NodeId) -> bool {
        if self.root_node(node) != self.root_node(range.start.node) {
            return false;
        }
        let Ok(before) = self.boundary_before(node) else { return true };
        let after = Boundary::new(before.node, before.offset + 1);
        self.compare_boundaries(before, range.end).is_some_and(Ordering::is_lt)
            && self.compare_boundaries(after, range.start).is_some_and(Ordering::is_gt)
    }

    /// `range.toString()`: the text in the range.
    pub fn range_text(&self, range: &StaticRange) -> String {
        // A surrogate pair may straddle two nodes until normalize joins them.
        String::from_utf16_lossy(&self.range_units(range))
    }

    /// The exact code units for the DOM Range stringifier.
    pub fn range_units(&self, range: &StaticRange) -> Vec<u16> {
        let StaticRange { start, end } = *range;
        let mut out = Vec::new();
        let part = |out: &mut Vec<u16>, id: NodeId, from: usize, to: usize| {
            let count = to.saturating_sub(from);
            if let Some(raw) = self.raw_data(id) {
                out.extend(raw.iter().skip(from).take(count).copied());
            } else if let Some(text) = self.text(id) {
                out.extend(text.encode_utf16().skip(from).take(count));
            }
        };
        if start.node == end.node && self.text(start.node).is_some() {
            if self.is_text(start.node) {
                part(&mut out, start.node, start.offset, end.offset);
            }
            // Comments and processing instructions contribute no text.
            return out;
        }
        // The first node behind the start, and that behind the end.
        let after = |p: Boundary| match self.children(p.node).nth(p.offset) {
            Some(n) => Some(n),
            None if p.offset == 0 && self.kind(p.node).is_some() => self.next_in(self.root_node(p.node), p.node),
            None => self.next_after(self.root_node(p.node), p.node),
        };
        let mut next = if self.text(start.node).is_some() {
            if self.is_text(start.node) {
                part(&mut out, start.node, start.offset, usize::MAX);
            }
            self.next_after(self.root_node(start.node), start.node)
        } else {
            after(start)
        };
        let last = if self.text(end.node).is_some() { Some(end.node) } else { after(end) };
        while let Some(n) = next.filter(|_| next != last) {
            if self.is_text(n) {
                self.extend_data(n, &mut out);
            }
            next = self.next_in(self.root_node(n), n);
        }
        if self.is_text(end.node) {
            part(&mut out, end.node, 0, end.offset);
        }
        out
    }

    /// `range.cloneContents()`: a fragment with copies.
    pub fn clone_range_contents(&mut self, range: RangeId) -> Result<NodeId, RangeError> {
        Ok(self.take_range(range, Take::Copy)?.0)
    }

    /// `range.extractContents()`: a fragment with what is in the range, taken
    /// out of the tree. Nodes that are partly in it are copied.
    pub fn extract_range_contents(&mut self, range: RangeId) -> Result<NodeId, RangeError> {
        Ok(self.take_range(range, Take::Extract)?.0)
    }

    /// `range.deleteContents()`. Returns the removed nodes, which are detached
    /// and not freed, as scripts may hold them.
    pub fn delete_range_contents(&mut self, range: RangeId) -> Result<Vec<NodeId>, RangeError> {
        let (fragment, removed) = self.take_range(range, Take::Delete)?;
        self.remove(fragment)?;
        Ok(removed)
    }

    /// Puts a node that is in the range as a whole at the end of `to`.
    fn take_node(
        &mut self,
        node: NodeId,
        to: NodeId,
        take: Take,
        removed: &mut Vec<NodeId>,
    ) -> Result<(), RangeError> {
        match take {
            Take::Copy => {
                let copy = self.clone_node(node, true);
                self.append_child(to, copy)?;
            }
            Take::Extract => self.append_child(to, node)?,
            Take::Delete => {
                self.detach(node)?;
                removed.push(node);
            }
        }
        Ok(())
    }

    /// Copies or moves what is in the range to a new fragment. Nodes that are
    /// partly in it are on the way from its points up to their common ancestor;
    /// both ways are walked from below, so depth does not matter.
    fn take_range(&mut self, id: RangeId, take: Take) -> Result<(NodeId, Vec<NodeId>), RangeError> {
        let range = self.range(id).ok_or(RangeError::State)?;
        let StaticRange { start, end } = range;
        let mut removed = Vec::new();
        if range.collapsed() {
            return Ok((self.create_fragment(), removed));
        }
        let common = self.range_common_ancestor(&range).ok_or(RangeError::State)?;
        let way = |from: NodeId| -> Vec<NodeId> {
            std::iter::once(from)
                .chain(self.ancestors(from))
                .take_while(|&n| n != common)
                .collect()
        };
        let (left, right) = (way(start.node), way(end.node));
        let is_data = self.text(common).is_some();
        // The children of the common ancestor that are in it as a whole.
        let first = match left.last() {
            Some(&n) => self.next_sibling(n),
            None => self.children(common).nth(start.offset),
        };
        let behind = match right.last() {
            Some(&n) => Some(n),
            None => self.children(common).nth(end.offset),
        };
        let whole: Vec<NodeId> = std::iter::successors(first, |&n| self.next_sibling(n))
            .take_while(|&n| Some(n) != behind)
            .collect();
        if whole.iter().any(|&n| self.kind(n) == Some(NodeKind::Doctype)) {
            return Err(RangeError::Tree(DomError::Hierarchy));
        }
        let at = match left.last() {
            Some(&n) => {
                let p = self.boundary_before(n)?;
                Boundary::new(p.node, p.offset + 1)
            }
            None => start,
        };
        let fragment = self.create_fragment();
        if is_data {
            self.take_data(start.node, start.offset, end.offset, fragment, take)?;
        }
        // The parts on the left, from the start upwards.
        let mut below: Option<(NodeId, NodeId)> = None;
        for &n in &left {
            let copy = if self.text(n).is_some() {
                self.take_data(n, start.offset, usize::MAX, fragment, take)?
            } else {
                let copy = self.clone_node(n, false);
                let mut next = match below {
                    Some((old, new)) => {
                        self.append_child(copy, new)?;
                        self.next_sibling(old)
                    }
                    None => self.children(n).nth(start.offset),
                };
                while let Some(c) = next {
                    next = self.next_sibling(c);
                    self.take_node(c, copy, take, &mut removed)?;
                }
                copy
            };
            below = Some((n, copy));
        }
        if let Some((_, new)) = below {
            self.append_child(fragment, new)?;
        }
        for n in whole {
            self.take_node(n, fragment, take, &mut removed)?;
        }
        // Those on the right, from the end upwards.
        let mut below: Option<(NodeId, NodeId)> = None;
        for &n in &right {
            let copy = if self.text(n).is_some() {
                self.take_data(n, 0, end.offset, fragment, take)?
            } else {
                let copy = self.clone_node(n, false);
                let stop = match below {
                    Some((old, _)) => Some(old),
                    None => self.children(n).nth(end.offset),
                };
                let mut next = self.first_child(n);
                while let Some(c) = next.filter(|_| next != stop) {
                    next = self.next_sibling(c);
                    self.take_node(c, copy, take, &mut removed)?;
                }
                if let Some((_, new)) = below {
                    self.append_child(copy, new)?;
                }
                copy
            };
            below = Some((n, copy));
        }
        if let Some((_, new)) = below {
            self.append_child(fragment, new)?;
        }
        if take != Take::Copy {
            self.put_range(id, StaticRange { start: at, end: at })?;
        }
        Ok((fragment, removed))
    }

    /// Copies part of a text to a new node at the end of `to`, which is
    /// returned.
    fn take_data(
        &mut self,
        id: NodeId,
        from: usize,
        until: usize,
        to: NodeId,
        take: Take,
    ) -> Result<NodeId, RangeError> {
        let count = until.saturating_sub(from);
        let text = self.substring_data(id, from, count)?;
        let copy = self.clone_node(id, false);
        self.put_text(copy, &text)?;
        self.append_child(to, copy)?;
        if take != Take::Copy {
            self.replace_data(id, from, count, "")?;
        }
        Ok(copy)
    }

    /// `range.insertNode(node)`
    pub fn insert_at_range(&mut self, range: RangeId, node: NodeId) -> Result<(), RangeError> {
        let at = self.range(range).ok_or(RangeError::State)?;
        let start = at.start;
        let in_text = self.is_text(start.node);
        if node == start.node
            || self.text(start.node).is_some() && !in_text
            || in_text && self.parent(start.node).is_none()
        {
            return Err(RangeError::Tree(DomError::Hierarchy));
        }
        let mut before = if in_text {
            Some(start.node)
        } else {
            self.children(start.node).nth(start.offset)
        };
        let parent = if in_text {
            self.parent(start.node).unwrap_or(start.node)
        } else {
            start.node
        };
        self.check_insertion(parent, node)?;
        if in_text {
            before = Some(self.split_text(start.node, start.offset)?);
        }
        if before == Some(node) {
            before = self.next_sibling(node);
        }
        if self.parent(node).is_some() {
            self.detach(node)?;
        }
        let count = match self.kind(node) {
            Some(NodeKind::DocumentFragment) => self.node_length(node),
            _ => 1,
        };
        let offset = match before {
            Some(n) => self.node_index(n),
            None => self.node_length(parent),
        };
        self.insert_before(parent, node, before)?;
        if self.range(range).is_some_and(|r| r.collapsed()) {
            let r = self.range(range).unwrap_or(at);
            let end = Boundary::new(parent, offset + count);
            self.put_range(range, StaticRange { start: r.start, end })?;
        }
        Ok(())
    }

    /// `range.surroundContents(parent)`
    pub fn surround_range(&mut self, range: RangeId, parent: NodeId) -> Result<(), RangeError> {
        let at = self.range(range).ok_or(RangeError::State)?;
        let common = self.range_common_ancestor(&at).ok_or(RangeError::State)?;
        for p in [at.start, at.end] {
            let mut partial = std::iter::once(p.node)
                .chain(self.ancestors(p.node))
                .take_while(|&n| n != common);
            if partial.any(|n| !self.is_text(n)) {
                return Err(RangeError::State);
            }
        }
        if !self.is_element(parent) {
            return Err(RangeError::NodeType);
        }
        let fragment = self.extract_range_contents(range)?;
        while let Some(c) = self.first_child(parent) {
            self.detach(c)?;
        }
        self.insert_at_range(range, parent)?;
        self.append_child(parent, fragment)?;
        self.remove(fragment)?;
        self.select_node(range, parent)
    }

    // ----- selection -----

    /// The selection of the document; `None` while it is empty (`rangeCount`
    /// 0), also when what was selected is not in the document any more.
    pub fn selection(&self) -> Option<Selection> {
        let (range, direction) = self.followers.as_ref()?.selection?;
        let StaticRange { start, end } = self.range(range)?;
        if self.composed_root_node(start.node) != self.root() {
            return None;
        }
        let (anchor, focus) = match direction {
            SelectionDirection::Backward => (end, start),
            _ => (start, end),
        };
        Some(Selection { range, anchor, focus, direction })
    }

    /// `selection.setBaseAndExtent(…)`: selects from `anchor` to `focus` with a
    /// new range, which is returned. That of the selection before is not
    /// dropped, as a script may have it: see [`Document::selection`].
    ///
    /// `None` if a point is not in the document: then nothing happens.
    pub fn select(
        &mut self,
        anchor: Boundary,
        focus: Boundary,
    ) -> Result<Option<RangeId>, RangeError> {
        self.check_boundary(anchor)?;
        self.check_boundary(focus)?;
        if [anchor, focus].iter().any(|p| self.composed_root_node(p.node) != self.root()) {
            return Ok(None);
        }
        let backward = self.compare_boundaries(focus, anchor).is_some_and(Ordering::is_lt);
        let (start, end, direction) = if backward {
            (focus, anchor, SelectionDirection::Backward)
        } else {
            (anchor, focus, SelectionDirection::Forward)
        };
        let range = self.create_range();
        self.set_range_start(range, start)?;
        self.set_range_end(range, end)?;
        self.live_store().selection = Some((range, direction));
        Ok(Some(range))
    }

    /// `selection.extend(node, offset)`: moves the focus. [`RangeError::State`]
    /// if nothing is selected.
    pub fn extend_selection(&mut self, focus: Boundary) -> Result<Option<RangeId>, RangeError> {
        if self.composed_root_node(focus.node) != self.root() {
            return Ok(None);
        }
        let old = self.selection().ok_or(RangeError::State)?;
        if self.root_node(old.anchor.node) != self.root_node(focus.node) {
            return self.select(focus, focus);
        }
        self.select(old.anchor, focus)
    }

    /// `selection.collapseToStart()`, or to the end.
    pub fn collapse_selection(&mut self, to_start: bool) -> Result<Option<RangeId>, RangeError> {
        let old = self.selection().and_then(|s| self.range(s.range)).ok_or(RangeError::State)?;
        let at = if to_start { old.start } else { old.end };
        self.select(at, at)
    }

    /// `selection.selectAllChildren(node)`
    pub fn select_all_children(&mut self, node: NodeId) -> Result<Option<RangeId>, RangeError> {
        self.check_boundary(Boundary::new(node, 0))?;
        self.select(Boundary::new(node, 0), Boundary::new(node, self.children(node).count()))
    }

    /// `selection.addRange(range)`: selects a range unless something is
    /// selected or it is elsewhere. Returns whether it is selected now.
    pub fn add_selection_range(&mut self, range: RangeId) -> bool {
        let Some(at) = self.range(range) else { return false };
        if self.selection().is_some() || self.composed_root_node(at.start.node) != self.root() {
            return false;
        }
        self.live_store().selection = Some((range, SelectionDirection::Forward));
        true
    }

    /// `selection.removeAllRanges()`. The range stays alive.
    pub fn clear_selection(&mut self) {
        if let Some(live) = &mut self.followers {
            live.selection = None;
        }
    }

    /// Sets the direction, if something is selected.
    pub fn set_selection_direction(&mut self, direction: SelectionDirection) {
        if let Some((_, d)) = self.followers.as_mut().and_then(|l| l.selection.as_mut()) {
            *d = direction;
        }
    }

    /// `selection.containsNode(node, partly)`
    pub fn selection_contains(&self, node: NodeId, partly: bool) -> bool {
        let Some(range) = self.selection().and_then(|s| self.range(s.range)) else {
            return false;
        };
        if self.root_node(node) != self.root_node(range.start.node) {
            return false;
        }
        let first = Boundary::new(node, 0);
        let last = Boundary::new(node, self.node_length(node));
        let order = |a, b| self.compare_boundaries(a, b).unwrap_or(Ordering::Less);
        if partly {
            order(range.start, last).is_lt() && order(range.end, first).is_gt()
        } else {
            order(range.start, first).is_lt() && order(range.end, last).is_gt()
        }
    }

    // ----- node iterators -----

    /// `document.createNodeIterator(root, whatToShow)`. Free it with
    /// [`Document::drop_iterator`].
    pub fn create_node_iterator(&mut self, root: NodeId, what_to_show: u32) -> IteratorId {
        self.mark_may_point(root);
        let new = NodeIterator { root, reference: root, before: true, what_to_show };
        IteratorId(store(&mut self.live_store().iterators, new))
    }

    /// Ends an iterator.
    pub fn drop_iterator(&mut self, iterator: IteratorId) {
        let slot = self.followers.as_mut().and_then(|l| l.iterators.get_mut(iterator.0 as usize));
        if let Some(slot) = slot {
            *slot = None;
        }
    }

    fn iterator(&self, id: IteratorId) -> Option<NodeIterator> {
        *self.followers.as_ref()?.iterators.get(id.0 as usize)?
    }

    /// `iterator.referenceNode` and `iterator.pointerBeforeReferenceNode`;
    /// `None` if it was dropped.
    pub fn iterator_reference(&self, id: IteratorId) -> Option<(NodeId, bool)> {
        self.iterator(id).map(|i| (i.reference, i.before))
    }

    /// Goes to the next or previous node that the filter accepts. The filter
    /// is asked by the caller, who may change the document meanwhile; see
    /// [`IteratorWalk`].
    pub fn iterate(&self, id: IteratorId, forward: bool) -> Option<IteratorWalk> {
        let i = self.iterator(id)?;
        Some(IteratorWalk { id, forward, node: i.reference, before: i.before, asked: false })
    }
}

/// One `nextNode()` or `previousNode()` of a node iterator; made by
/// [`Document::iterate`].
///
/// ```
/// use lean_dom::{Document, Filter, Step};
/// let mut doc = lean_dom::parse_html(b"<p>a<b>c</b>", None);
/// let iterator = doc.create_node_iterator(doc.root(), 1);
/// let mut names = Vec::new();
/// loop {
///     let mut walk = doc.iterate(iterator, true).unwrap();
///     let mut answer = None;
///     let found = loop {
///         match walk.advance(&mut doc, answer) {
///             // Here a script would be called.
///             Step::Ask(_) => answer = Some(Filter::Accept),
///             Step::Done(node) => break node,
///         }
///     };
///     let Some(node) = found else { break };
///     names.extend(doc.tag_name(node).map(str::to_owned));
/// }
/// assert_eq!(names, ["html", "head", "body", "p", "b"]);
/// ```
#[derive(Clone, Copy, Debug)]
pub struct IteratorWalk {
    id: IteratorId,
    forward: bool,
    node: NodeId,
    before: bool,
    asked: bool,
}

impl IteratorWalk {
    /// Goes on. `answer` is what the filter said about the node of the last
    /// [`Step::Ask`], or `None` at first.
    pub fn advance(&mut self, doc: &mut Document, answer: Option<Filter>) -> Step {
        let Some(iterator) = doc.iterator(self.id) else { return Step::Done(None) };
        if self.asked && answer == Some(Filter::Accept) {
            if doc.is_alive(self.node) {
                doc.mark_may_point(self.node);
                let slot = doc.live_store().iterators.get_mut(self.id.0 as usize);
                if let Some(i) = slot.and_then(|s| s.as_mut()) {
                    (i.reference, i.before) = (self.node, self.before);
                }
            }
            return Step::Done(Some(self.node));
        }
        loop {
            if self.before == self.forward {
                self.before = !self.forward;
            } else {
                let next = if self.forward {
                    doc.next_in(iterator.root, self.node)
                } else if self.node == iterator.root {
                    None
                } else {
                    match doc.prev_sibling(self.node) {
                        Some(mut n) => {
                            while let Some(last) = doc.last_child(n) {
                                n = last;
                            }
                            Some(n)
                        }
                        None => doc.parent(self.node),
                    }
                };
                let Some(next) = next else { return Step::Done(None) };
                self.node = next;
            }
            if shown(doc, self.node, iterator.what_to_show) {
                self.asked = true;
                return Step::Ask(self.node);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        pub(super) static PROJECTED_UNITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[test]
    fn normalize_projects_each_raw_unit_once() {
        let mut doc = Document::new();
        let parent = doc.create_element("p");
        for _ in 0..12 {
            let text = doc.create_text("😀");
            doc.replace_data(text, 1, 1, "").unwrap();
            doc.append_child(parent, text).unwrap();
        }
        PROJECTED_UNITS.set(0);
        assert_eq!(doc.normalize(parent).len(), 11);
        let first = doc.first_child(parent).unwrap();
        assert_eq!(doc.raw_data(first), Some(&[0xd83d; 12][..]));
        assert_eq!(PROJECTED_UNITS.get(), 12);
    }

    #[test]
    fn utf16_offsets() {
        let s = "aé😀b";
        assert_eq!(utf16_len(s), 5);
        assert_eq!(utf16_position(s, 2), Some((3, false)));
        assert_eq!(utf16_position(s, 3), Some((3, true)));
        assert_eq!(utf16_position(s, 5), Some((8, false)));
        assert_eq!(utf16_position(s, 6), None);
        assert_eq!(utf16_slice(s, 1, 4), "é😀");
        assert_eq!(utf16_slice(s, 3, 5), "\u{FFFD}b");
        assert_eq!(utf16_slice(s, 0, 3), "aé\u{FFFD}");
        assert_eq!(utf16_slice("abc", 1, 2), "b");
    }
}
