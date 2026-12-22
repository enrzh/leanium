//! Bringing styles and layout up to date instead of making them again.
//!
//! `lean_style` and `lean_layout` can do that if they are told what happened
//! to the document. For a frame of a live page `lean_js` tells. While a script
//! runs it does not, but that is when scripts ask for sizes, so [`Snapshot`]
//! finds out: it notes the shape of a document, and two of them give the
//! changes in between. That takes one walk over the document, a small part of
//! what styling and laying it out takes.
//!
//! SEAM: once `DomView` lists the changes since an earlier version (with the
//! class and id from before), [`Look::restyle`] can turn that list into
//! `changes` and needs no [`Snapshot`]. Nothing outside of it knows.

use std::collections::{HashMap, HashSet};

use lean_dom::{atoms as a, Atom, Document, NodeId, NodeKind};
use lean_layout::Change;
use lean_style::{compute_styles_with, Damage, RestyleResult, SheetSet, StyleChange, StyleContext, StyleMap};

/// More new or changed boxes than this are laid out faster together.
pub(crate) const MANY_CHANGES: usize = 500;
/// More changes than this are not worth looking at one by one.
const TOO_MANY: usize = 4000;

/// A fingerprint of a text. Whoever finds two texts with the same one only
/// gets a wrong picture of the page that contains both.
fn print_of(text: &str, seed: u64) -> u64 {
    const K: u64 = 0x9e37_79b9_7f4a_7c15;
    let mix = |h: u64, v: u64| {
        let wide = u128::from(h ^ v) * u128::from(K);
        (wide as u64) ^ (wide >> 64) as u64
    };
    let mut h = mix(seed ^ K, text.len() as u64 + 1);
    let mut chunks = text.as_bytes().chunks_exact(8);
    for c in &mut chunks {
        h = mix(h.rotate_left(23), u64::from_le_bytes(c.try_into().unwrap_or_default()));
    }
    let mut last = [0; 8];
    let rest = chunks.remainder();
    last[..rest.len()].copy_from_slice(rest);
    mix(h.rotate_left(23), u64::from_le_bytes(last))
}

/// A node as it was.
struct Seen {
    node: NodeId,
    /// Position of the parent in [`Snapshot::nodes`].
    parent: u32,
    /// Position after the last node below this one.
    end: u32,
    /// Where its attributes start.
    attrs: u32,
    /// What sort of node: elements have their name in it.
    what: u64,
    /// Fingerprint of the content of a text node.
    text: u64,
}

/// The shape of a document at some time.
#[derive(Default)]
pub(crate) struct Snapshot {
    /// All nodes in the tree, in document order.
    nodes: Vec<Seen>,
    /// Position in `nodes` plus one, by node.
    index: Vec<u32>,
    attrs: Vec<(Atom, u64)>,
    /// Classes and ids by fingerprint. `lean_style` asks for the old ones.
    names: HashMap<u64, Box<str>>,
}

const NOWHERE: u32 = u32::MAX;

impl Snapshot {
    pub fn of(doc: &Document) -> Snapshot {
        let mut s = Snapshot { index: vec![0; doc.node_capacity() + 1], ..Snapshot::default() };
        s.push(doc, doc.root(), NOWHERE);
        let mut open = vec![(doc.root(), 0u32)];
        for node in doc.descendants(doc.root()) {
            let parent = doc.parent(node);
            while open.len() > 1 && open.last().map(|o| o.0) != parent {
                s.close(&mut open);
            }
            let at = s.nodes.len() as u32;
            let above = open.last().map_or(NOWHERE, |o| o.1);
            s.push(doc, node, above);
            if doc.first_child(node).is_some() {
                open.push((node, at));
            }
        }
        while !open.is_empty() {
            s.close(&mut open);
        }
        s
    }

    fn close(&mut self, open: &mut Vec<(NodeId, u32)>) {
        let end = self.nodes.len() as u32;
        if let Some(n) = open.pop().and_then(|o| self.nodes.get_mut(o.1 as usize)) {
            n.end = end;
        }
    }

    fn push(&mut self, doc: &Document, node: NodeId, parent: u32) {
        let (attrs, end) = (self.attrs.len() as u32, self.nodes.len() as u32 + 1);
        let mut text = 0;
        let what = match (doc.kind(node), doc.tag(node), doc.namespace(node)) {
            (_, Some(tag), Some(space)) => {
                for attr in doc.attrs(node) {
                    let print = print_of(attr.value, attr.namespace as u64);
                    if attr.name == a::CLASS || attr.name == a::ID {
                        self.names.entry(print).or_insert_with(|| attr.value.into());
                    }
                    self.attrs.push((attr.name, print));
                }
                u64::from(tag.index()) << 8 | (space as u64) << 1 | 1
            }
            (Some(NodeKind::Text), ..) => {
                text = print_of(doc.text(node).unwrap_or(""), 0);
                0
            }
            _ => 2,
        };
        if let Some(slot) = self.index.get_mut(node.index()) {
            *slot = end;
        }
        self.nodes.push(Seen { node, parent, end, attrs, what, text });
    }

    fn at(&self, node: NodeId) -> Option<usize> {
        (*self.index.get(node.index())? as usize).checked_sub(1)
    }

    /// Whether the node was in the document.
    pub fn has(&self, node: NodeId) -> bool {
        self.at(node).is_some()
    }

    fn attrs_of(&self, i: usize) -> &[(Atom, u64)] {
        let end = self.nodes.get(i + 1).map_or(self.attrs.len(), |n| n.attrs as usize);
        &self.attrs[self.nodes[i].attrs as usize..end]
    }

    /// What happened between this snapshot and a later one of `doc`.
    pub fn changes(&self, new: &Snapshot, doc: &Document) -> Vec<StyleChange> {
        let mut out = Vec::new();
        // By position: the nodes that are where they were, or below a node
        // that is.
        let (mut stayed, mut stays) = (vec![false; self.nodes.len()], vec![false; new.nodes.len()]);
        // By position of the parent: how far its old children have been met.
        let mut met = vec![0usize; new.nodes.len()];
        for (i, n) in new.nodes.iter().enumerate() {
            let above = n.parent as usize;
            if i > 0 && !stays[above] {
                continue;
            }
            let same = self.at(n.node).filter(|&o| {
                let old = &self.nodes[o];
                let parent = self.nodes.get(old.parent as usize).map(|p| p.node);
                old.what == n.what && (i == 0 || parent == Some(new.nodes[above].node) && o > met[above])
            });
            let Some(o) = same else {
                out.push(StyleChange::Inserted { node: n.node });
                continue;
            };
            (stayed[o], stays[i]) = (true, true);
            if i > 0 {
                met[above] = o;
            }
            if self.nodes[o].text != n.text {
                out.push(StyleChange::Text { node: n.node });
            }
            self.compare(new, (o, i), doc, &mut out);
        }
        // By position of the parent: the first child behind that stayed.
        let mut next: Vec<Option<NodeId>> = vec![None; self.nodes.len()];
        for (o, n) in self.nodes.iter().enumerate().skip(1).rev() {
            let above = n.parent as usize;
            if stayed[o] {
                next[above] = Some(n.node);
            } else if stayed[above] {
                let nodes = self.nodes[o..n.end as usize].iter().map(|n| n.node).collect();
                out.push(StyleChange::Removed { parent: self.nodes[above].node, next: next[above], nodes });
            }
        }
        out
    }

    fn compare(&self, new: &Snapshot, (o, i): (usize, usize), doc: &Document, out: &mut Vec<StyleChange>) {
        let (before, now) = (self.attrs_of(o), new.attrs_of(i));
        if before == now {
            return;
        }
        let differs = |x: &&(Atom, u64), others: &[(Atom, u64)]| !others.contains(x);
        let mut names: Vec<Atom> = before.iter().filter(|x| differs(x, now)).map(|x| x.0).collect();
        names.extend(now.iter().filter(|x| differs(x, before)).map(|x| x.0));
        names.sort_unstable_by_key(|n| n.index());
        names.dedup();
        for name in names {
            let old = before.iter().find(|x| x.0 == name).and_then(|x| self.names.get(&x.1));
            let old = old.filter(|_| name == a::CLASS || name == a::ID).cloned();
            out.push(StyleChange::Attribute { node: new.nodes[i].node, name: doc.atom_str(name).into(), old });
        }
    }

    /// Bytes held.
    pub fn memory_usage(&self) -> usize {
        let names: usize = self.names.values().map(|t| t.len() + 32).sum();
        self.nodes.capacity() * size_of::<Seen>()
            + self.index.capacity() * size_of::<u32>()
            + self.attrs.capacity() * size_of::<(Atom, u64)>()
            + names
    }
}

/// What changes to a document and its styles mean for its layout. `None` if
/// that is so much that the page is better laid out as a whole.
pub(crate) fn for_layout(
    doc: &Document,
    changes: &[StyleChange],
    result: &RestyleResult,
    arrived: &[NodeId],
) -> Option<Vec<Change>> {
    if result.changed.iter().filter(|c| c.1 == Damage::Relayout).count() > MANY_CHANGES {
        return None;
    }
    let mut changes = Change::list(changes, result);
    changes.extend(arrived.iter().map(|n| Change::Content(*n)));
    // A drawing is one picture: whatever happens inside changes it.
    let mut drawings = HashSet::new();
    changes.retain(|c| {
        // Also custom properties, which carry the paint of drawings.
        let node = match *c {
            Change::Style(n, _) | Change::Inserted(n) | Change::Content(n) => n,
            Change::Removed { parent, .. } => parent,
            _ => return true,
        };
        let svg = |n: &NodeId| doc.tag(*n) == Some(a::SVG);
        if let Some(outer) = doc.ancestors(node).filter(svg).last() {
            drawings.insert(outer);
            return false;
        }
        let own = matches!(c, Change::Style(..) | Change::Removed { .. }) && svg(&node);
        if own {
            drawings.insert(node);
        }
        !matches!(c, Change::Removed { .. }) || !own
    });
    changes.extend(drawings.into_iter().map(Change::Content));
    Some(changes)
}

/// What is known about the document that styles and layout belong to.
#[derive(Default)]
pub(crate) struct Look {
    /// The document that the styles belong to, if someone took a picture.
    seen: Option<Snapshot>,
    /// What the layout does not know yet; `None` if it needs to be made anew.
    behind: Option<Vec<Change>>,
}

impl Look {
    /// Brings styles up to date with a document that has changed in unknown
    /// ways. `also` are changes that do not show in the document: states.
    pub fn restyle(
        &mut self,
        styles: &mut Option<StyleMap>,
        doc: &Document,
        cx: &StyleContext,
        sheets: &SheetSet,
        also: Vec<StyleChange>,
    ) {
        let now = Snapshot::of(doc);
        let old = self.seen.replace(now);
        let Some(now) = &self.seen else { return };
        if let (Some(styles), Some(old)) = (styles.as_mut(), old) {
            let mut changes = old.changes(now, doc);
            changes.extend(also);
            if changes.len() <= TOO_MANY {
                let result = styles.restyle(doc, cx, sheets, &changes);
                let new = for_layout(doc, &changes, &result, &[]);
                self.behind = match (self.behind.take(), new) {
                    (Some(mut all), Some(new)) => {
                        // Those from before may be about nodes that are gone.
                        all.retain(|c| match *c {
                            Change::Style(n, _) | Change::Inserted(n) | Change::Content(n) => now.has(n),
                            Change::Removed { parent, .. } => now.has(parent),
                            _ => true,
                        });
                        all.extend(new);
                        Some(all).filter(|a| a.len() <= TOO_MANY)
                    }
                    _ => None,
                };
                return;
            }
        }
        *styles = Some(compute_styles_with(doc, cx, sheets));
        self.behind = None;
    }

    /// Whether a document was noted down.
    pub fn is_kept(&self) -> bool {
        self.seen.is_some()
    }

    /// Takes the changes the layout has to be told, as it will be up to date
    /// next.
    pub fn for_layout(&mut self) -> Option<Vec<Change>> {
        self.behind.replace(Vec::new())
    }

    /// What [`for_layout`](Self::for_layout) would give.
    pub fn behind(&self) -> Option<&[Change]> {
        self.behind.as_deref()
    }

    /// Has the layout made anew next time.
    pub fn relayout(&mut self) {
        self.behind = None;
    }

    /// The styles were brought up to date with `doc` by someone else, and so
    /// was the layout.
    pub fn note(&mut self, doc: &Document) {
        *self = Look { seen: Some(Snapshot::of(doc)), behind: Some(Vec::new()) };
    }

    /// The styles were changed by someone else.
    pub fn forget(&mut self) {
        *self = Look::default();
    }

    /// Bytes held.
    pub fn memory_usage(&self) -> usize {
        self.seen.as_ref().map_or(0, |s| s.memory_usage())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_layout::{layout_document, LayoutResult, NoImages, Size};
    use lean_paint::FontContext;
    use lean_style::collect_sheets;

    const PAGE: &str = "<style>
        .a{color:red;padding:3px} .b{display:flex} .c>i{font-weight:700;margin:4px} #x~p{height:30px}
        li:nth-child(2n){height:9px} .a .b{width:50%} [title]{border:2px solid} p:empty{height:5px}
        .box{container-type:inline-size;width:300px} .c .box{width:120px} @container (max-width:200px){.a{height:44px}}
        .d{display:none} .e{float:left;width:40px} p+p{margin-top:7px} .f{position:absolute;top:3px}
        </style><main id=m><p class=a>one</p><p>two <i>three</i></p><ul><li>1<li>2<li>3</ul><div class=box><p>q</p></div></main>";

    struct Dice(u64);
    impl Dice {
        fn roll(&mut self, n: usize) -> usize {
            self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 33) as usize) % n.max(1)
        }
    }

    fn change(doc: &mut Document, d: &mut Dice) {
        let root = doc.descendants(doc.root()).find(|&n| doc.tag_name(n) == Some("main")).unwrap();
        let all: Vec<NodeId> = doc.descendants(root).collect();
        let any = |d: &mut Dice| if all.is_empty() { root } else { all[d.roll(all.len())] };
        let elements: Vec<NodeId> =
            std::iter::once(root).chain(all.iter().copied().filter(|&n| doc.is_element(n))).collect();
        let element = |d: &mut Dice| elements[d.roll(elements.len())];
        match d.roll(8) {
            0 | 1 => {
                let classes = ["a", "b", "c", "d", "e", "f", "box", "a b", "c box", ""];
                let _ = doc.set_attr(element(d), "class", classes[d.roll(classes.len())]);
            }
            2 => {
                let (names, e) = (["id", "title", "style"], element(d));
                let name = names[d.roll(3)];
                if d.roll(2) == 0 {
                    let _ = doc.remove_attr(e, name);
                } else {
                    let _ = doc.set_attr(e, name, if name == "style" { "height:21px" } else { "x" });
                }
            }
            3 => {
                let n = any(d);
                if n != root {
                    let _ = if d.roll(2) == 0 { doc.remove(n) } else { doc.detach(n) };
                }
            }
            4 => {
                // Moves something.
                let (n, to) = (any(d), element(d));
                if n != root && n != to && !doc.ancestors(to).any(|a| a == n) {
                    let _ = doc.detach(n);
                    let _ = doc.append_child(to, n);
                }
            }
            5 => {
                let n = any(d);
                if doc.is_text(n) {
                    let _ = doc.set_text(n, ["", "x", "some longer words here"][d.roll(3)]);
                }
            }
            _ => {
                let tag = ["p", "div", "i", "li", "span"][d.roll(5)];
                let (new, to) = (doc.create_element(tag), element(d));
                let text = doc.create_text("new");
                let _ = doc.append_child(new, text);
                let _ = doc.append_child(to, new);
            }
        }
    }

    /// A style without the number of its container, which has no meaning.
    fn plain(styles: &StyleMap, node: NodeId) -> Option<String> {
        let text = format!("{:?}", styles.get(node)?);
        let (a, b) = text.split_once(", container: ")?;
        Some(format!("{a}{}", b.trim_start_matches(|c: char| c.is_ascii_digit())))
    }

    #[test]
    fn following_equals_starting_over() {
        let fonts = FontContext::new();
        let size = Size::new(500.0, 400.0);
        for seed in 0..60 {
            let mut d = Dice(seed * 7919 + 1);
            let mut doc = lean_dom::parse_html(PAGE.as_bytes(), None);
            let cx = StyleContext::new(500.0, 400.0);
            let sheets = collect_sheets(&doc, &cx);
            let (mut look, mut styles, mut layout) = (Look::default(), None, None::<LayoutResult>);
            let settle = |doc: &Document, styles: &mut StyleMap, layout: &mut LayoutResult| {
                lean_layout::settle_containers(
                    layout,
                    styles,
                    &fonts,
                    |s, sizes| s.resize_containers(doc, &cx, &sheets, sizes),
                    |l, s, c| {
                        l.update(doc, s, &fonts, &NoImages, c);
                    },
                );
            };
            for step in 0..40 {
                look.restyle(&mut styles, &doc, &cx, &sheets, Vec::new());
                let map = styles.as_mut().unwrap();
                // Now and then only styles are asked for, unless they need
                // the layout.
                if step == 0 || d.roll(3) > 0 || map.has_containers() {
                    match (look.for_layout(), &mut layout) {
                        (Some(changes), Some(l)) => {
                            l.update(&doc, map, &fonts, &NoImages, &changes);
                        }
                        (_, l) => *l = Some(layout_document(&doc, map, &fonts, &NoImages, size)),
                    }
                    let l = layout.as_mut().unwrap();
                    settle(&doc, map, l);
                    let mut new = compute_styles_with(&doc, &cx, &sheets);
                    let mut page = layout_document(&doc, &new, &fonts, &NoImages, size);
                    settle(&doc, &mut new, &mut page);
                    for n in doc.descendants(doc.root()).filter(|&n| doc.is_element(n)) {
                        assert!(plain(map, n) == plain(&new, n), "style of {n:?}, seed {seed}, step {step}");
                        let (a, b) = (l.node_rect(n), page.node_rect(n));
                        let near = match (a, b) {
                            (Some(a), Some(b)) => [a.x - b.x, a.y - b.y, a.width - b.width, a.height - b.height]
                                .iter()
                                .all(|v| v.abs() < 0.02),
                            (a, b) => a.is_none() && b.is_none(),
                        };
                        assert!(near, "{a:?} is not {b:?}: {:?}, seed {seed}, step {step}", doc.tag_name(n));
                    }
                }
                for _ in 0..=d.roll(5) {
                    change(&mut doc, &mut d);
                }
            }
        }
    }

    #[test]
    fn differences_are_found() {
        let doc = lean_dom::parse_html(b"<p id=a class='x y'>1</p><b>2</b><i>3</i><u>4</u>", None);
        let first = Snapshot::of(&doc);
        assert!(first.changes(&Snapshot::of(&doc), &doc).is_empty());
        let mut doc = doc;
        let find = |doc: &Document, tag: &str| doc.descendants(doc.root()).find(|&n| doc.tag_name(n) == Some(tag)).unwrap();
        let (p, b, i, u) = (find(&doc, "p"), find(&doc, "b"), find(&doc, "i"), find(&doc, "u"));
        doc.set_attr(p, "class", "z").unwrap();
        doc.set_attr(p, "title", "t").unwrap();
        doc.remove(b).unwrap();
        let _ = i;
        let changes = first.changes(&Snapshot::of(&doc), &doc);
        let class = |c: &StyleChange| matches!(c, StyleChange::Attribute { name, old, .. } if &**name == "class" && old.as_deref() == Some("x y"));
        assert_eq!(changes.len(), 3, "{changes:?}");
        assert!(changes.iter().any(class), "{changes:?}");
        assert!(changes.iter().any(|c| matches!(c, StyleChange::Removed { next, nodes, .. } if *next == Some(i) && nodes.len() == 2)));
        // The last one to the front.
        let before = Snapshot::of(&doc);
        let body = doc.parent(p).unwrap();
        doc.detach(u).unwrap();
        doc.insert_before(body, u, Some(p)).unwrap();
        let changes = before.changes(&Snapshot::of(&doc), &doc);
        assert!(changes.iter().any(|c| matches!(c, StyleChange::Inserted { .. })), "{changes:?}");
    }
}
