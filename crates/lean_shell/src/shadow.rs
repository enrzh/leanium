//! Shadow trees: the ways through a document that lead into them, their style
//! sheets, and what happens to them.
//!
//! The style sheets of the shadow trees of a page are in [`Scoped`], next to
//! those of the document in `Services`. Whoever asks `lean_style` for styles
//! passes both, as [`Sheets`].

use std::collections::{HashMap, HashSet};
use std::iter::successors;

use lean_dom::{Atom, Document, NodeId};
use lean_js::DomView;
use lean_style::{Adopted, ElementStates, ScopedSheets, SheetSet, StyleChange, StyleContext, StylesheetLoader};

/// Whether a node is in the document, or in a shadow tree of it.
pub(crate) fn is_connected(doc: &Document, node: NodeId) -> bool {
    doc.is_alive(node) && doc.is_connected(node)
}

/// The parents of a node, and the host after a shadow root.
pub(crate) fn above(doc: &Document, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    let up = |n: NodeId| doc.parent(n).or_else(|| doc.shadow_host(n));
    successors(up(node), move |n| up(*n))
}

/// What a node is shown in, from the inside out.
pub(crate) fn around(doc: &Document, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    let flat = doc.has_shadow_roots();
    let up = move |n: NodeId| if flat { doc.flat_parent(n) } else { doc.parent(n) };
    successors(up(node), move |n| up(*n))
}

/// Everything below a node in document order. A shadow tree comes right after
/// its host.
pub(crate) fn below(doc: &Document, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    let mut walks = vec![doc.descendants(node)];
    let mut root = doc.shadow_root(node);
    let enters = doc.has_shadow_roots();
    std::iter::from_fn(move || {
        if let Some(root) = root.take() {
            walks.push(doc.descendants(root));
            return Some(root);
        }
        loop {
            if let Some(n) = walks.last_mut()?.next() {
                root = if enters { doc.shadow_root(n) } else { None };
                return Some(n);
            }
            walks.pop();
        }
    })
}

/// Calls `visit` for a node and everything shown below it, in the order in
/// which it is shown. What `visit` returns false for is not entered.
pub(crate) fn walk_shown(doc: &Document, root: NodeId, mut visit: impl FnMut(NodeId) -> bool) {
    let flat = doc.has_shadow_roots();
    let mut open = vec![root];
    while let Some(node) = open.pop() {
        if !visit(node) {
            continue;
        }
        let first = open.len();
        if flat {
            open.extend(doc.flat_children(node));
        } else {
            open.extend(doc.children(node));
        }
        open[first..].reverse();
    }
}

/// How often the sheets of shadow trees were looked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScopeCounts {
    /// In all of them: at first, and after a sheet has arrived, the size
    /// decides about other ones, or nobody knows what has changed.
    pub collects: usize,
    /// Only in those that changes are about.
    pub updates: usize,
    /// How many of these brought other sheets.
    pub changed: usize,
}

/// The style sheets of the shadow trees of a page.
#[derive(Default)]
pub(crate) struct Scoped {
    pub sheets: ScopedSheets,
    pub counts: ScopeCounts,
    /// They were collected, and nothing has happened since that no change
    /// tells.
    known: bool,
    seen: Seen,
}

impl Scoped {
    /// Has them looked for everywhere next time.
    pub fn expire(&mut self) {
        self.known = false;
    }

    /// Drops them.
    pub fn clear(&mut self) {
        (self.sheets, self.known) = (ScopedSheets::new(), false);
    }

    /// What happened to shadow trees and custom elements since the last call
    /// that no record of `lean_js` tells.
    pub fn news(&mut self, doc: &Document, view: Option<&DomView>) -> Vec<StyleChange> {
        self.seen.news(doc, view)
    }

    /// Brings the sheets up to date with the document after some changes, which
    /// are `None` if they are not known. Call it before styling.
    pub fn follow(
        &mut self,
        doc: &Document,
        cx: &StyleContext,
        loader: &dyn StylesheetLoader,
        changes: Option<&[StyleChange]>,
        adopted: Option<&Adopted>,
    ) {
        if !doc.has_shadow_roots() {
            return;
        }
        let cx = cx.clone().with_loader(loader);
        match changes.filter(|_| self.known && self.sheets.fits(&cx)) {
            Some(changes) => {
                self.counts.updates += 1;
                self.counts.changed += usize::from(self.sheets.update(doc, &cx, changes, adopted));
            }
            None => {
                self.counts.collects += 1;
                self.sheets.collect(doc, &cx, adopted);
                self.known = true;
            }
        }
    }
}

/// What `lean_style` needs to know about a page besides the document.
#[derive(Clone, Copy)]
pub(crate) struct Sheets<'a> {
    pub document: &'a SheetSet,
    pub scoped: &'a ScopedSheets,
    /// See [`StyleContext::is_defined`].
    pub defined: &'a dyn Fn(NodeId) -> bool,
}

impl<'a> Sheets<'a> {
    /// The context with what belongs to it.
    pub fn dress(self, cx: &StyleContext<'static>, states: Option<&'a ElementStates>) -> StyleContext<'a> {
        let cx: StyleContext<'a> = cx.clone();
        let cx = cx.with_shadow(self.scoped).with_defined(self.defined);
        match states {
            Some(states) => cx.with_states(states),
            None => cx,
        }
    }
}

/// The sheets that shadow roots have adopted, with their numbers, for when the
/// scripts are gone.
pub(crate) type AdoptedTexts = HashMap<NodeId, Vec<(u32, String)>>;

pub(crate) fn adopted_texts(doc: &Document, view: &DomView) -> AdoptedTexts {
    let roots = below(doc, doc.root()).filter(|n| doc.is_shadow_root(*n));
    let texts = |root| view.adopted_sheets(root).map(|(number, text)| (number, text.to_owned())).collect::<Vec<_>>();
    roots.map(|r| (r, texts(r))).filter(|r| !r.1.is_empty()).collect()
}

/// The custom elements that have no definition.
pub(crate) fn undefined(doc: &Document, view: &DomView) -> HashSet<NodeId> {
    below(doc, doc.root()).filter(|n| custom_name(doc, *n).is_some() && !view.is_defined(*n)).collect()
}

/// The name of an element that can be defined, and whether it is the value of
/// `is`.
fn custom_name(doc: &Document, node: NodeId) -> Option<(Atom, Box<str>)> {
    let tag = doc.tag(node).filter(|_| doc.is_html_element(node))?;
    let is = doc.attr_by_name(node, "is").unwrap_or("");
    (doc.atom_str(tag).contains('-') || !is.is_empty()).then(|| (tag, is.into()))
}

/// The shadow roots, slots and definitions that were there.
///
/// SEAM: goes away with `DomView::shadow_changes_since`, which `lean_js` is
/// going to have.
#[derive(Default)]
struct Seen {
    /// The version of the document, if script has it.
    version: Option<u64>,
    /// Hosts and their shadow roots, in the order of their numbers.
    hosts: Vec<(NodeId, NodeId)>,
    /// Slots and a hash of what they show, in the same order.
    slots: Vec<(NodeId, u64)>,
    definitions: usize,
    defined: HashSet<(Atom, Box<str>)>,
}

impl Seen {
    fn news(&mut self, doc: &Document, view: Option<&DomView>) -> Vec<StyleChange> {
        let mut out = Vec::new();
        let version = view.map(|v| v.version);
        if version.is_some() && version == self.version {
            return out;
        }
        self.version = version;
        if let Some(view) = view.filter(|v| v.definitions() != self.definitions) {
            self.definitions = view.definitions();
            let mut new = HashSet::new();
            for n in below(doc, doc.root()) {
                let Some(name) = custom_name(doc, n) else { continue };
                if !self.defined.contains(&name) && view.is_defined(n) {
                    out.push(StyleChange::Defined { node: n });
                    new.insert(name);
                }
            }
            self.defined.extend(new);
        }
        if !doc.has_shadow_roots() {
            return out;
        }
        let (mut hosts, mut slots) = (Vec::with_capacity(self.hosts.len()), Vec::with_capacity(self.slots.len()));
        let mut old_hosts = self.hosts.iter().copied().peekable();
        let mut old_slots = self.slots.iter().copied().peekable();
        for n in (1..doc.node_capacity()).filter_map(NodeId::from_index).filter(|n| doc.is_alive(*n)) {
            if let Some(root) = doc.shadow_root(n) {
                hosts.push((n, root));
                while old_hosts.next_if(|h| h.0.index() < n.index()).is_some() {}
                if old_hosts.next_if(|h| h.0 == n) != Some((n, root)) && doc.is_connected(n) {
                    out.push(StyleChange::ShadowAttached { host: n });
                }
            }
            if doc.is_slot(n) && doc.containing_shadow_root(n).is_some() {
                // Numbers of nodes are small.
                let mix = |h: u64, n: &NodeId| (h.rotate_left(5) ^ n.index() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                let shows = doc.assigned_nodes(n).iter().fold(0, mix);
                slots.push((n, shows));
                while old_slots.next_if(|s| s.0.index() < n.index()).is_some() {}
                // A new slot comes with its tree.
                if old_slots.next_if(|s| s.0 == n).is_some_and(|s| s.1 != shows) && doc.is_connected(n) {
                    out.push(StyleChange::SlotChanged { slot: n });
                }
            }
        }
        drop((old_hosts, old_slots));
        (self.hosts, self.slots) = (hosts, slots);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_dom::{HtmlParser, ParseLimits, ParseOptions, ShadowRootInit};

    fn parse(html: &str) -> Document {
        let mut parser = HtmlParser::new(&ParseOptions::default(), &ParseLimits::default());
        parser.allow_shadow_roots(true);
        parser.feed(html.as_bytes());
        parser.finish()
    }

    #[test]
    fn ways_lead_into_shadow_trees() {
        let doc = parse("<body><div id=h><template shadowrootmode=open><p id=in><slot></slot></p></template><b id=s>x</b></div><i id=after></i>");
        let ids = |nodes: Vec<NodeId>| nodes.into_iter().filter_map(|n| doc.attr(n, lean_dom::atoms::ID)).collect::<Vec<_>>().join(" ");
        let all = below(&doc, doc.root()).collect::<Vec<_>>();
        assert_eq!(ids(all.clone()), "h in s after");
        let host = all.iter().copied().find(|n| doc.shadow_root(*n).is_some()).unwrap();
        let inside = doc.first_child(doc.shadow_root(host).unwrap()).unwrap();
        assert!(is_connected(&doc, inside));
        assert_eq!(ids(above(&doc, inside).collect()), "h");
        let slotted = doc.last_child(host).unwrap();
        assert!(is_connected(&doc, slotted));
        assert_eq!(ids(above(&doc, slotted).collect()), "h");
        assert_eq!(ids(around(&doc, slotted).collect()), "in h");
        let mut shown = Vec::new();
        walk_shown(&doc, doc.root(), |n| {
            shown.push(n);
            true
        });
        assert_eq!(ids(shown), "h in s after");
    }

    #[test]
    fn news_are_told_once() {
        let mut doc = parse("<body><div id=h><template shadowrootmode=open><slot></slot></template><b>x</b></div><i></i>");
        let mut seen = Seen::default();
        assert_eq!(seen.news(&doc, None).len(), 1);
        assert_eq!(seen.news(&doc, None), []);
        let find = |doc: &Document, tag: &str| below(doc, doc.root()).find(|n| doc.tag_name(*n) == Some(tag)).unwrap();
        let (b, i, slot) = (find(&doc, "b"), find(&doc, "i"), find(&doc, "slot"));
        doc.set_attr(b, "slot", "other").unwrap();
        doc.attach_shadow(b, ShadowRootInit::default()).unwrap_err();
        assert_eq!(seen.news(&doc, None), [StyleChange::SlotChanged { slot }]);
        doc.remove(i).unwrap();
        assert_eq!(seen.news(&doc, None), []);
    }
}
