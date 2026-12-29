//! Live ranges, the selection, iterators, tree walkers and node operations.

use std::cmp::Ordering;

use lean_dom::{
    parse_html, position, serialize, Boundary, Document, DomError, Filter, Go, NodeId, RangeError,
    RangeId, SelectionDirection, ShadowRootInit, ShadowRootMode, StaticRange, Step, TreeWalk,
};

fn at(node: NodeId, offset: usize) -> Boundary {
    Boundary::new(node, offset)
}

/// A document with `html` in its body.
fn body(html: &str) -> (Document, NodeId) {
    let doc = parse_html(html.as_bytes(), Some("utf-8"));
    let body = find(&doc, "body");
    (doc, body)
}

fn find(doc: &Document, name: &str) -> NodeId {
    doc.descendants(doc.root()).find(|&n| doc.tag_name(n) == Some(name)).unwrap()
}

fn text(doc: &Document, wanted: &str) -> NodeId {
    doc.descendants(doc.root()).find(|&n| doc.text(n) == Some(wanted)).unwrap()
}

fn range(doc: &mut Document, start: Boundary, end: Boundary) -> RangeId {
    let r = doc.create_range();
    doc.set_range_start(r, start).unwrap();
    doc.set_range_end(r, end).unwrap();
    r
}

fn points(doc: &Document, r: RangeId) -> (Boundary, Boundary) {
    let r = doc.range(r).unwrap();
    (r.start, r.end)
}

#[test]
fn a_range_inside_a_comment_excludes_following_text() {
    let (doc, _) = body("<p><!--note-->outside</p>");
    let comment = text(&doc, "note");
    let range = StaticRange {
        start: at(comment, 1),
        end: at(comment, 3),
    };
    assert_eq!(doc.range_text(&range), "");
}

#[test]
fn ranges_follow_the_tree() {
    let (mut doc, body) = body("<p>one</p><p>two</p><p>three</p>");
    let ps: Vec<NodeId> = doc.children(body).collect();
    let two = doc.first_child(ps[1]).unwrap();
    let r = range(&mut doc, at(two, 1), at(body, 2));
    let new = doc.create_element("b");
    doc.insert_before(body, new, Some(ps[0])).unwrap();
    assert_eq!(points(&doc, r), (at(two, 1), at(body, 3)));
    // At the end point: not in the range.
    let new = doc.create_element("i");
    doc.insert_before(body, new, Some(ps[2])).unwrap();
    assert_eq!(points(&doc, r), (at(two, 1), at(body, 3)));
    doc.detach(ps[1]).unwrap();
    assert_eq!(points(&doc, r), (at(body, 2), at(body, 2)));
    doc.remove(ps[0]).unwrap();
    assert_eq!(points(&doc, r), (at(body, 1), at(body, 1)));
    // Freed with its parent.
    doc.remove(body).unwrap();
    let html = doc.document_element().unwrap();
    assert_eq!(points(&doc, r), (at(html, 1), at(html, 1)));
    doc.drop_range(r);
    assert_eq!(doc.range(r), None);
    assert_eq!(doc.collapse_range(r, true), Err(RangeError::State));
}

#[test]
fn points_in_a_freed_tree_go_to_the_document() {
    let mut doc = Document::new();
    let p = doc.create_element("p");
    let t = doc.create_text("abc");
    doc.append_child(p, t).unwrap();
    let r = range(&mut doc, at(t, 1), at(p, 1));
    let i = doc.create_node_iterator(p, !0);
    doc.remove(p).unwrap();
    assert_eq!(points(&doc, r), (at(doc.root(), 0), at(doc.root(), 0)));
    assert_eq!(doc.iterator_reference(i), Some((doc.root(), true)));
}

#[test]
fn ranges_follow_text() {
    let (mut doc, body) = body("<p>a😀bcdef</p>");
    let p = doc.first_child(body).unwrap();
    let t = doc.first_child(p).unwrap();
    let r = range(&mut doc, at(t, 3), at(t, 6));
    assert_eq!(doc.range_text(&doc.range(r).unwrap()), "bcd");
    doc.replace_data(t, 0, 1, "xyz").unwrap();
    assert_eq!(points(&doc, r), (at(t, 5), at(t, 8)));
    doc.replace_data(t, 4, 2, "-").unwrap();
    assert_eq!(doc.text(t), Some("xyz\u{FFFD}-cdef"));
    assert_eq!(points(&doc, r), (at(t, 4), at(t, 7)));
    let rest = doc.split_text(t, 6).unwrap();
    assert_eq!(doc.text(t), Some("xyz\u{FFFD}-c"));
    assert_eq!(doc.text(rest), Some("def"));
    assert_eq!(points(&doc, r), (at(t, 4), at(rest, 1)));
    let removed = doc.normalize(p);
    assert_eq!(removed, [rest]);
    assert_eq!(points(&doc, r), (at(t, 4), at(t, 7)));
    doc.set_text(t, "new").unwrap();
    assert_eq!(points(&doc, r), (at(t, 0), at(t, 0)));
    assert_eq!(doc.replace_data(t, 4, 0, ""), Err(RangeError::IndexSize));
    assert_eq!(doc.substring_data(t, 1, 99).unwrap(), "ew");
}

#[test]
fn setting_points_keeps_the_order() {
    let (mut doc, body) = body("<p>one</p><p>two</p>");
    let one = text(&doc, "one");
    let two = text(&doc, "two");
    let r = range(&mut doc, at(two, 1), at(two, 2));
    doc.set_range_end(r, at(one, 1)).unwrap();
    assert_eq!(points(&doc, r), (at(one, 1), at(one, 1)));
    doc.set_range_start(r, at(body, 2)).unwrap();
    assert_eq!(points(&doc, r), (at(body, 2), at(body, 2)));
    assert_eq!(doc.set_range_start(r, at(body, 3)), Err(RangeError::IndexSize));
    let alone = doc.create_text("alone");
    doc.set_range_start(r, at(alone, 2)).unwrap();
    assert_eq!(points(&doc, r), (at(alone, 2), at(alone, 2)));
    let other = StaticRange { start: at(one, 0), end: at(alone, 0) };
    assert!(!other.is_valid(&doc));
    let other = StaticRange { start: at(one, 1), end: at(one, 3) };
    assert_eq!(doc.compare_point(&other, at(two, 1)), Ok(Ordering::Greater));
    assert_eq!(doc.compare_point(&other, at(one, 0)), Ok(Ordering::Less));
    assert_eq!(doc.compare_point(&other, at(alone, 1)), Err(RangeError::WrongTree));
}

#[test]
fn contents_of_ranges() {
    let html = "<p>one<b>two</b></p><hr><ul><li>x</li><li>yes</li></ul>";
    let ends = |doc: &Document| (at(text(doc, "one"), 1), at(text(doc, "yes"), 2));
    let taken = "<p>ne<b>two</b></p><hr><ul><li>x</li><li>ye</li></ul>";

    let (mut doc, body) = body(html);
    let (start, end) = ends(&doc);
    let r = range(&mut doc, start, end);
    assert_eq!(doc.range_text(&doc.range(r).unwrap()), "netwoxye");
    let copy = doc.clone_range_contents(r).unwrap();
    assert_eq!(serialize(&doc, copy), taken);
    assert_eq!(serialize(&doc, body), format!("<body>{html}</body>"));

    let cut = doc.extract_range_contents(r).unwrap();
    assert_eq!(serialize(&doc, cut), taken);
    assert_eq!(serialize(&doc, body), "<body><p>o</p><ul><li>s</li></ul></body>");
    assert_eq!(points(&doc, r), (at(body, 1), at(body, 1)));

    doc.insert_at_range(r, cut).unwrap();
    assert_eq!(serialize(&doc, body), format!("<body><p>o</p>{taken}<ul><li>s</li></ul></body>"));
    assert_eq!(points(&doc, r), (at(body, 1), at(body, 4)));
    let removed = doc.delete_range_contents(r).unwrap();
    assert_eq!(removed.len(), 3);
    assert_eq!(serialize(&doc, body), "<body><p>o</p><ul><li>s</li></ul></body>");
}

#[test]
fn surrounding_a_range() {
    let (mut doc, body) = body("<p>one two three<i>x</i></p>");
    let t = text(&doc, "one two three");
    let r = range(&mut doc, at(t, 4), at(t, 7));
    let b = doc.create_element("b");
    doc.surround_range(r, b).unwrap();
    let want = "<body><p>one <b>two</b> three<i>x</i></p></body>";
    assert_eq!(serialize(&doc, body), want);
    let p = doc.first_child(body).unwrap();
    assert_eq!(points(&doc, r), (at(p, 1), at(p, 2)));
    let x = text(&doc, "x");
    doc.set_range_end(r, at(x, 1)).unwrap();
    assert_eq!(doc.surround_range(r, b), Err(RangeError::State));
    assert_eq!(serialize(&doc, body), want);
}

#[test]
fn deep_ranges_do_not_recurse() {
    let mut doc = Document::new();
    let top = doc.create_element("div");
    let mut n = top;
    for _ in 0..50_000 {
        let c = doc.create_element("i");
        doc.append_child(n, c).unwrap();
        n = c;
    }
    let t = doc.create_text("abc");
    doc.append_child(n, t).unwrap();
    let r = range(&mut doc, at(top, 0), at(t, 2));
    let cut = doc.extract_range_contents(r).unwrap();
    assert_eq!(doc.text(t), Some("c"));
    assert_eq!(doc.text_content(cut), "ab");
    let copy = doc.clone_node(cut, true);
    assert!(doc.is_equal_node(copy, cut));
    assert!(doc.normalize(top).is_empty());
}

#[test]
fn the_selection() {
    let (mut doc, body) = body("<p>one</p><p>two</p>");
    let (one, two) = (text(&doc, "one"), text(&doc, "two"));
    assert_eq!(doc.selection(), None);
    doc.select(at(two, 1), at(one, 2)).unwrap().unwrap();
    let s = doc.selection().unwrap();
    assert_eq!((s.anchor, s.focus), (at(two, 1), at(one, 2)));
    assert_eq!(s.direction, SelectionDirection::Backward);
    assert!(doc.selection_contains(one, true) && !doc.selection_contains(one, false));
    doc.extend_selection(at(two, 3)).unwrap();
    let s = doc.selection().unwrap();
    assert_eq!((s.anchor, s.focus), (at(two, 1), at(two, 3)));
    assert_eq!(s.direction, SelectionDirection::Forward);
    // Script changes the range.
    doc.set_range_start(s.range, at(body, 0)).unwrap();
    assert_eq!(doc.selection().unwrap().anchor, at(body, 0));
    assert!(doc.selection_contains(one, false));
    let other = doc.create_range();
    assert!(!doc.add_selection_range(other));
    doc.collapse_selection(false).unwrap();
    assert_eq!(doc.selection().unwrap().focus, at(two, 3));
    doc.select_all_children(body).unwrap();
    assert_eq!(doc.selection().unwrap().focus, at(body, 2));
    doc.clear_selection();
    assert!(doc.selection().is_none() && doc.add_selection_range(other));
    let alone = doc.create_text("x");
    assert_eq!(doc.select(at(alone, 0), at(alone, 0)), Ok(None));
    doc.drop_range(other);
    assert!(doc.selection().is_none());
    assert_eq!(doc.extend_selection(at(one, 0)), Err(RangeError::State));
}

fn iterate(doc: &mut Document, i: lean_dom::IteratorId, forward: bool) -> Option<NodeId> {
    let mut walk = doc.iterate(i, forward)?;
    let mut answer = None;
    loop {
        match walk.advance(doc, answer) {
            Step::Ask(_) => answer = Some(Filter::Accept),
            Step::Done(n) => return n,
        }
    }
}

#[test]
fn node_iterators_survive_removals() {
    let (mut doc, body) = body("<a></a><b><i></i></b><u></u>");
    let ids = ["a", "b", "i", "u"].map(|n| find(&doc, n));
    let [a, b, i, u] = ids;
    let it = doc.create_node_iterator(body, 1);
    for want in [body, a, b, i] {
        assert_eq!(iterate(&mut doc, it, true), Some(want));
    }
    // The pointer is after the reference: it goes back.
    doc.detach(b).unwrap();
    assert_eq!(doc.iterator_reference(it), Some((a, false)));
    assert_eq!(iterate(&mut doc, it, true), Some(u));
    assert_eq!(iterate(&mut doc, it, false), Some(u));
    assert_eq!(doc.iterator_reference(it), Some((u, true)));
    // Before it: forwards if there is something, else back.
    doc.detach(u).unwrap();
    assert_eq!(doc.iterator_reference(it), Some((a, false)));
    doc.append_child(body, b).unwrap();
    doc.append_child(body, u).unwrap();
    assert_eq!(iterate(&mut doc, it, true), Some(b));
    assert_eq!(iterate(&mut doc, it, false), Some(b));
    doc.detach(b).unwrap();
    assert_eq!(doc.iterator_reference(it), Some((u, true)));
    doc.drop_iterator(it);
    assert!(doc.iterate(it, true).is_none());
}

/// `filter` by name: rejects `x`, skips `s`, accepts the rest.
fn walk(doc: &Document, root: NodeId, from: NodeId, go: Go) -> Option<NodeId> {
    TreeWalk::new(root, 1, from, go).run(doc, |n| match doc.tag_name(n) {
        Some("x") => Filter::Reject,
        Some("s") => Filter::Skip,
        _ => Filter::Accept,
    })
}

#[test]
fn tree_walkers() {
    let (doc, body) = body("<x><a></a></x><s>t<b><i></i></b></s>t<u></u><s><x></x></s>");
    let name = |n: Option<NodeId>| n.and_then(|n| doc.tag_name(n)).unwrap_or("-").to_owned();
    let go = |from: NodeId, go| name(walk(&doc, body, from, go));
    let [a, b, i, u] = ["a", "b", "i", "u"].map(|n| find(&doc, n));
    assert_eq!(go(body, Go::FirstChild), "b");
    assert_eq!(go(body, Go::LastChild), "u");
    assert_eq!(go(body, Go::Parent), "-");
    assert_eq!(go(body, Go::Next), "b");
    assert_eq!(go(b, Go::Next), "i");
    assert_eq!(go(i, Go::Next), "u");
    assert_eq!(go(u, Go::Next), "-");
    assert_eq!(go(u, Go::Previous), "i");
    assert_eq!(go(i, Go::Previous), "b");
    assert_eq!(go(b, Go::Previous), "body");
    assert_eq!(go(b, Go::NextSibling), "u");
    assert_eq!(go(i, Go::NextSibling), "-");
    assert_eq!(go(u, Go::PreviousSibling), "b");
    assert_eq!(go(i, Go::Parent), "b");
    assert_eq!(go(b, Go::Parent), "body");
    assert_eq!(go(a, Go::Parent), "body");
    assert_eq!(go(a, Go::Previous), "body");
}

/// The walks as the standard writes them.
mod reference {
    use super::*;

    type Judge<'a> = &'a dyn Fn(NodeId) -> Filter;

    pub fn run(doc: &Document, root: NodeId, from: NodeId, go: Go, f: Judge) -> Option<NodeId> {
        let mut node = from;
        match go {
            Go::Parent => {
                while node != root {
                    node = doc.parent(node)?;
                    if f(node) == Filter::Accept {
                        return Some(node);
                    }
                }
                None
            }
            Go::FirstChild | Go::LastChild => children(doc, root, node, go == Go::FirstChild, f),
            Go::NextSibling | Go::PreviousSibling => {
                let next = go == Go::NextSibling;
                if node == root {
                    return None;
                }
                loop {
                    let mut sibling = beside(doc, node, next);
                    while let Some(s) = sibling {
                        node = s;
                        let result = f(node);
                        if result == Filter::Accept {
                            return Some(node);
                        }
                        sibling = if next { doc.first_child(node) } else { doc.last_child(node) };
                        if result == Filter::Reject || sibling.is_none() {
                            sibling = beside(doc, node, next);
                        }
                    }
                    node = doc.parent(node)?;
                    if node == root || f(node) == Filter::Accept {
                        return None;
                    }
                }
            }
            Go::Previous => {
                while node != root {
                    let mut sibling = doc.prev_sibling(node);
                    while let Some(s) = sibling {
                        node = s;
                        let mut result = f(node);
                        while result != Filter::Reject && doc.last_child(node).is_some() {
                            node = doc.last_child(node)?;
                            result = f(node);
                        }
                        if result == Filter::Accept {
                            return Some(node);
                        }
                        sibling = doc.prev_sibling(node);
                    }
                    if node == root || doc.parent(node).is_none() {
                        return None;
                    }
                    node = doc.parent(node)?;
                    if f(node) == Filter::Accept {
                        return Some(node);
                    }
                }
                None
            }
            Go::Next => {
                let mut result = Filter::Accept;
                loop {
                    while result != Filter::Reject && doc.first_child(node).is_some() {
                        node = doc.first_child(node)?;
                        result = f(node);
                        if result == Filter::Accept {
                            return Some(node);
                        }
                    }
                    let mut up = Some(node);
                    node = loop {
                        let n = up.filter(|&n| n != root)?;
                        if let Some(s) = doc.next_sibling(n) {
                            break s;
                        }
                        up = doc.parent(n);
                    };
                    result = f(node);
                    if result == Filter::Accept {
                        return Some(node);
                    }
                }
            }
        }
    }

    fn beside(doc: &Document, n: NodeId, next: bool) -> Option<NodeId> {
        if next { doc.next_sibling(n) } else { doc.prev_sibling(n) }
    }

    fn children(doc: &Document, root: NodeId, from: NodeId, first: bool, f: Judge) -> Option<NodeId> {
        let child = |n| if first { doc.first_child(n) } else { doc.last_child(n) };
        let mut node = child(from)?;
        loop {
            match f(node) {
                Filter::Accept => return Some(node),
                Filter::Skip if child(node).is_some() => {
                    node = child(node)?;
                    continue;
                }
                _ => {}
            }
            while beside(doc, node, first).is_none() {
                node = doc.parent(node).filter(|&p| p != root && p != from)?;
            }
            node = beside(doc, node, first)?;
        }
    }
}

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % n.max(1)
    }
}

/// A random tree of `n` nodes: elements and some text.
fn random_tree(doc: &mut Document, random: &mut Random, n: usize) -> Vec<NodeId> {
    let mut all = vec![doc.create_element("div")];
    while all.len() < n {
        let new = match random.below(3) {
            0 => doc.create_text(["", "ab", "x😀y", "hello"][random.below(4)]),
            _ => doc.create_element("i"),
        };
        let parent = all[random.below(all.len())];
        if doc.is_element(parent) {
            let index = random.below(doc.node_length(parent) + 1);
            let reference = doc.children(parent).nth(index);
            doc.insert_before(parent, new, reference).unwrap();
            all.push(new);
        }
    }
    all
}

#[test]
fn tree_walkers_agree_with_the_standard() {
    let mut random = Random(77);
    for round in 0..400 {
        let mut doc = Document::new();
        let all = random_tree(&mut doc, &mut random, 14);
        let judge = |n: NodeId| match (n.index() + round) * 7 % 5 {
            0 => Filter::Reject,
            1 | 2 => Filter::Skip,
            _ => Filter::Accept,
        };
        for root in [all[0], all[1]] {
            for &from in &all {
                for go in [
                    Go::Parent,
                    Go::FirstChild,
                    Go::LastChild,
                    Go::NextSibling,
                    Go::PreviousSibling,
                    Go::Next,
                    Go::Previous,
                ] {
                    let want = reference::run(&doc, root, from, go, &judge);
                    let got = TreeWalk::new(root, !0, from, go).run(&doc, judge);
                    assert_eq!(got, want, "{go:?} from {from:?}, root {root:?}");
                }
            }
        }
    }
}

/// Points kept up to date by the rules of the standard, one by one.
#[derive(Default)]
struct Model {
    ranges: Vec<[Boundary; 2]>,
    iterators: Vec<(NodeId, NodeId, bool)>,
}

impl Model {
    fn points(&mut self) -> impl Iterator<Item = &mut Boundary> {
        self.ranges.iter_mut().flatten()
    }

    fn insert(&mut self, parent: NodeId, index: usize) {
        for p in self.points().filter(|p| p.node == parent && p.offset > index) {
            p.offset += 1;
        }
    }

    fn remove(&mut self, doc: &Document, node: NodeId) {
        let Some(parent) = doc.parent(node) else { return };
        let index = doc.node_index(node);
        let inside = |n: NodeId| n == node || doc.ancestors(n).any(|a| a == node);
        for p in self.points() {
            if inside(p.node) {
                *p = at(parent, index);
            }
        }
        for p in self.points().filter(|p| p.node == parent && p.offset > index) {
            p.offset -= 1;
        }
        for (root, reference, before) in &mut self.iterators {
            if !inside(*reference) || inside(*root) {
                continue;
            }
            if *before {
                let all: Vec<NodeId> =
                    std::iter::once(*root).chain(doc.descendants(*root)).collect();
                let last = all.iter().rposition(|&n| inside(n)).unwrap();
                if let Some(&next) = all.get(last + 1) {
                    *reference = next;
                    continue;
                }
                *before = false;
            }
            *reference = match doc.prev_sibling(node) {
                Some(p) => doc.descendants(p).last().unwrap_or(p),
                None => parent,
            };
        }
    }

    fn replace(&mut self, id: NodeId, offset: usize, count: usize, new: usize) {
        for p in self.points().filter(|p| p.node == id && p.offset > offset) {
            p.offset = if p.offset <= offset + count { offset } else { p.offset + new - count };
        }
    }
}

#[test]
fn live_points_agree_with_the_standard() {
    let mut random = Random(4242);
    for _ in 0..300 {
        let mut doc = Document::new();
        let mut all = random_tree(&mut doc, &mut random, 20);
        let html = all[0];
        doc.append_child(doc.root(), html).unwrap();
        let mut model = Model::default();
        let mut ranges = Vec::new();
        let mut iterators = Vec::new();
        for _ in 0..5 {
            let mut point = || {
                let n = all[random.below(all.len())];
                at(n, random.below(doc.node_length(n) + 1))
            };
            let (a, b) = (point(), point());
            let r = range(&mut doc, a, b);
            let (a, b) = points(&doc, r);
            ranges.push(r);
            model.ranges.push([a, b]);
            let root = all[random.below(all.len())];
            let i = doc.create_node_iterator(root, !0);
            let mut before = true;
            let mut reference = root;
            for _ in 0..random.below(6) {
                if let Some(n) = iterate(&mut doc, i, true) {
                    (reference, before) = (n, false);
                }
            }
            iterators.push(i);
            model.iterators.push((root, reference, before));
        }
        for _ in 0..40 {
            let n = all[1 + random.below(all.len() - 1)];
            let other = all[random.below(all.len())];
            match random.below(6) {
                0 => {
                    model.remove(&doc, n);
                    doc.detach(n).unwrap();
                }
                1 | 2 if doc.is_element(other) => {
                    let inside = n == other || doc.ancestors(other).any(|a| a == n);
                    if inside {
                        assert_eq!(doc.append_child(other, n), Err(DomError::Hierarchy));
                        continue;
                    }
                    model.remove(&doc, n);
                    doc.detach(n).unwrap();
                    let index = random.below(doc.node_length(other) + 1);
                    model.insert(other, index);
                    let reference = doc.children(other).nth(index);
                    doc.insert_before(other, n, reference).unwrap();
                }
                3 if doc.is_text(n) => {
                    let offset = random.below(doc.node_length(n) + 1);
                    let count = random.below(4).min(doc.node_length(n) - offset);
                    model.replace(n, offset, count, 2);
                    doc.replace_data(n, offset, count, "zz").unwrap();
                }
                4 if doc.is_text(n) => {
                    let offset = random.below(doc.node_length(n) + 1);
                    let parent = doc.parent(n);
                    let index = doc.node_index(n);
                    let new = doc.split_text(n, offset).unwrap();
                    all.push(new);
                    if let Some(parent) = parent {
                        model.insert(parent, index + 1);
                        for p in model.points() {
                            if p.node == n && p.offset > offset {
                                *p = at(new, p.offset - offset);
                            } else if p.node == parent && p.offset == index + 1 {
                                p.offset += 1;
                            }
                        }
                    }
                    model.replace(n, offset, usize::MAX / 2, 0);
                }
                _ => {}
            }
            for (r, want) in ranges.iter().zip(&model.ranges) {
                let (a, b) = points(&doc, *r);
                assert_eq!([a, b], *want);
            }
            for (i, want) in iterators.iter().zip(&model.iterators) {
                assert_eq!(doc.iterator_reference(*i), Some((want.1, want.2)));
            }
        }
        // Joining text changes no text a range has.
        let texts: Vec<String> =
            ranges.iter().map(|&r| doc.range_text(&doc.range(r).unwrap())).collect();
        doc.normalize(html);
        for (r, want) in ranges.iter().zip(&texts) {
            let r = doc.range(*r).unwrap();
            assert!(r.is_valid(&doc));
            assert_eq!(doc.range_text(&r), *want);
        }
        assert!(!doc.descendants(html).any(|n| {
            doc.is_text(n)
                && (doc.text(n) == Some("") || doc.next_sibling(n).is_some_and(|m| doc.is_text(m)))
        }));
    }
}

#[test]
fn positions() {
    let (mut doc, body) = body("<p>a<b></b></p><div></div>");
    let [p, b, div] = ["p", "b", "div"].map(|n| find(&doc, n));
    assert_eq!(doc.compare_position(p, p), 0);
    assert_eq!(doc.compare_position(p, b), position::CONTAINED_BY | position::FOLLOWING);
    assert_eq!(doc.compare_position(b, p), position::CONTAINS | position::PRECEDING);
    assert_eq!(doc.compare_position(b, div), position::FOLLOWING);
    assert_eq!(doc.compare_position(div, b), position::PRECEDING);
    let init = ShadowRootInit { mode: ShadowRootMode::Open, ..Default::default() };
    let root = doc.attach_shadow(p, init).unwrap();
    let inner = doc.create_element("i");
    doc.append_child(root, inner).unwrap();
    let apart = position::DISCONNECTED | position::IMPLEMENTATION_SPECIFIC;
    assert_eq!(doc.compare_position(inner, b) & !6, apart);
    let sum = doc.compare_position(inner, b) ^ doc.compare_position(b, inner);
    assert_eq!(sum, position::PRECEDING | position::FOLLOWING);
    assert_eq!(doc.compare_composed(inner, b), Some(Ordering::Less));
    assert_eq!(doc.compare_composed(div, inner), Some(Ordering::Greater));
    assert_eq!(doc.compare_composed(p, inner), Some(Ordering::Less));
    assert_eq!(doc.compare_composed(body, body), Some(Ordering::Equal));
    let alone = doc.create_element("u");
    assert_eq!(doc.compare_composed(alone, body), None);
}

#[test]
fn equal_nodes() {
    let (mut doc, body) = body("<p id=a class=b>x<!--c--></p><p class=b id=a>x<!--c--></p>");
    let ps: Vec<NodeId> = doc.children(body).collect();
    assert!(doc.is_equal_node(ps[0], ps[1]));
    let c = doc.last_child(ps[1]).unwrap();
    doc.set_text(c, "d").unwrap();
    assert!(!doc.is_equal_node(ps[0], ps[1]));
    let copy = doc.clone_node(ps[0], true);
    assert!(doc.is_equal_node(ps[0], copy));
    doc.set_attr_qualified(copy, "urn:x", "id", "a").unwrap();
    assert!(!doc.is_equal_node(ps[0], copy));
    let [x, y, z] = ["urn:x", "urn:y", "urn:x"].map(|u| doc.create_element_qualified(u, "p:a"));
    assert!(!doc.is_equal_node(x, y) && doc.is_equal_node(x, z));
    assert_eq!((doc.namespace_uri(x), doc.prefix(x)), (Some("urn:x"), Some("p")));
    let copy = doc.clone_node(x, false);
    assert_eq!((doc.namespace_uri(copy), doc.prefix(copy)), (Some("urn:x"), Some("p")));
    // Ids are used again; names are not.
    doc.remove(x).unwrap();
    let new = doc.create_element("p");
    assert_eq!((doc.namespace(new), doc.prefix(new)), (doc.namespace(ps[0]), None));
}

#[test]
fn moving_before() {
    let (mut doc, body) = body("<p>a</p><div></div>");
    let [p, div] = ["p", "div"].map(|n| find(&doc, n));
    let a = text(&doc, "a");
    doc.move_before(div, a, None).unwrap();
    doc.move_before(body, div, Some(p)).unwrap();
    doc.move_before(body, div, Some(div)).unwrap();
    assert_eq!(serialize(&doc, body), "<body><div>a</div><p></p></body>");
    assert_eq!(doc.move_before(div, div, None), Err(DomError::Hierarchy));
    assert_eq!(doc.move_before(body, a, Some(a)), Err(DomError::NotAChild));
    let alone = doc.create_element("i");
    assert_eq!(doc.move_before(body, alone, None), Err(DomError::Hierarchy));
    let html = doc.document_element().unwrap();
    assert_eq!(doc.move_before(doc.root(), p, Some(html)), Err(DomError::Hierarchy));
    assert_eq!(serialize(&doc, body), "<body><div>a</div><p></p></body>");
}

#[test]
fn many_removals_with_a_range_stay_linear() {
    let mut doc = Document::new();
    let top = doc.create_element("div");
    let list: Vec<NodeId> = (0..200_000)
        .map(|_| {
            let c = doc.create_element("i");
            doc.append_child(top, c).unwrap();
            c
        })
        .collect();
    let r = doc.create_range();
    doc.select_node_contents(r, top).unwrap();
    // From the end, the front and in between.
    for &n in list[150_000..].iter().rev().chain(&list[..50_000]) {
        doc.detach(n).unwrap();
    }
    for &n in &list[100_000..150_000] {
        doc.detach(n).unwrap();
    }
    let middle = list[99_999];
    for &n in &list[..50_000] {
        doc.insert_before(top, n, Some(middle)).unwrap();
    }
    assert_eq!(points(&doc, r), (at(top, 0), at(top, 100_000)));
}

/// An attribute in a namespace that has no meaning here is found by that
/// namespace and by its qualified name, never as one without a namespace.
#[test]
fn attributes_of_other_namespaces() {
    let (mut doc, body) = body("<p src=a></p>");
    let p = doc.first_child(body).unwrap();
    doc.set_attr_qualified(p, "urn:x", "src", "b").unwrap();
    doc.set_attr_qualified(p, "urn:x", "onclick", "c").unwrap();
    doc.set_attr_qualified(p, "urn:y", "y:onclick", "d").unwrap();
    // The same local name: keeps its prefix.
    doc.set_attr_qualified(p, "urn:y", "z:onclick", "e").unwrap();
    assert_eq!((doc.attr_by_name(p, "src"), doc.attr_by_name(p, "onclick")), (Some("a"), None));
    let all = |doc: &Document, p| {
        let list = doc.attrs(p).map(|a| {
            let uri = doc.attr_namespace_uri(p, a.namespace, a.name).unwrap_or("");
            format!("{uri} {}={}", doc.atom_str(a.name), a.value)
        });
        let mut list: Vec<_> = list.collect();
        list.sort();
        list.join(";")
    };
    let expected = " src=a;urn:x onclick=c;urn:x src=b;urn:y y:onclick=e";
    assert_eq!(all(&doc, p), expected);
    let copy = doc.clone_node(p, true);
    assert_eq!(all(&doc, copy), expected);
    let mut other = Document::new();
    let moved = other.import_node(&doc, p, true);
    assert_eq!(all(&other, moved), expected);
    doc.remove_attr(p, "src").unwrap();
    let onclick = doc.atom("onclick").unwrap();
    doc.remove_attr_ns(p, lean_dom::Namespace::Other, onclick).unwrap();
    assert_eq!(all(&doc, p), "urn:x src=b;urn:y y:onclick=e");
    doc.set_attr(p, "src", "f").unwrap();
    assert_eq!(all(&doc, p), " src=f;urn:x src=b;urn:y y:onclick=e");
}

#[test]
fn normalize_rejoins_a_pair_split_between_text_nodes() {
    let (mut doc, parent) = body("a😀b");
    let left = doc.first_child(parent).unwrap();
    let right = doc.split_text(left, 2).unwrap();
    let r = range(&mut doc, at(left, 1), at(right, 1));
    assert_eq!(doc.range_text(&doc.range(r).unwrap()), "😀");
    let half = StaticRange { start: at(left, 1), end: at(left, 2) };
    assert_eq!(doc.range_units(&half), [0xd83d]);
    doc.normalize(parent);
    assert_eq!(doc.text(left), Some("a😀b"));
    assert_eq!(points(&doc, r), (at(left, 1), at(left, 3)));
}

#[test]
fn delete_rejoins_a_pair_in_a_comment() {
    let (mut doc, _) = body("");
    let n = doc.create_comment("a😀b");
    doc.replace_data(n, 2, 0, "x").unwrap();
    doc.replace_data(n, 2, 1, "").unwrap();
    assert_eq!(doc.text(n), Some("a😀b"));
    assert!(!doc.has_raw_data());
}

#[test]
fn lone_units_leave_with_their_node_or_its_data() {
    let (mut doc, _) = body("");
    let n = doc.create_text("😀");
    doc.replace_data(n, 1, 1, "").unwrap();
    let copy = doc.clone_node(n, false);
    assert_eq!(doc.raw_data(copy), Some(&[0xd83d][..]));
    doc.set_text(n, "�").unwrap();
    assert_eq!(doc.raw_data(n), None);
    doc.remove(copy).unwrap();
    assert!(!doc.has_raw_data());
}

#[test]
fn raw_ids_survive_cloning_and_leave_with_the_attribute_or_element() {
    let (mut doc, el) = body("");
    doc.set_id_units(el, vec![0xd800]).unwrap();
    assert!(doc.id(el).is_none());
    let copy = doc.clone_node(el, false);
    assert_eq!(doc.raw_id(copy), Some(&[0xd800][..]));
    doc.set_attr(el, "id", "�").unwrap();
    assert_eq!(doc.raw_id(el), None);
    assert_eq!(doc.atom_str(doc.id(el).unwrap()), "�");
    doc.remove_attr(copy, "id").unwrap();
    assert_eq!(doc.raw_id(copy), None);
    doc.set_id_units(copy, vec![0xdc00]).unwrap();
    doc.remove(copy).unwrap();
    assert_eq!(doc.raw_id(copy), None);
}
