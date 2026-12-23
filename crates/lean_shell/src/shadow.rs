//! Shadow trees: the ways through a document that lead into them, their style
//! sheets, and what happens to them.
//!
//! The style sheets of the shadow trees of a page are in [`Scoped`], next to
//! those of the document in `Services`. Whoever asks `lean_style` for styles
//! passes both, as [`Sheets`].

use std::collections::{HashMap, HashSet};
use std::iter::successors;

use lean_dom::{Atom, Document, NodeId};
use lean_js::{DomView, ShadowChange};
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
    /// The version of the document whose news were told.
    at: Option<u64>,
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
    /// that shows in no attribute or child list. `None` if that is too much.
    pub fn news(&mut self, view: &DomView) -> Option<Vec<StyleChange>> {
        let Some(at) = self.at.replace(view.version) else {
            self.known = false;
            return Some(Vec::new());
        };
        if at == view.version {
            return Some(Vec::new());
        }
        let Some(all) = view.shadow_changes_since(at) else {
            self.known = false;
            return None;
        };
        let doc = view.document;
        let (mut out, mut names, mut slots) = (Vec::new(), HashSet::new(), HashSet::new());
        for change in all {
            match *change {
                ShadowChange::Attached { host, .. } if is_connected(doc, host) => {
                    out.push(StyleChange::ShadowAttached { host });
                }
                ShadowChange::SlotChanged { slot } if slots.insert(slot) && is_connected(doc, slot) => {
                    out.push(StyleChange::SlotChanged { slot });
                }
                ShadowChange::Defined { name } => drop(names.insert(name)),
                // The version of all adopted sheets tells of those.
                _ => {}
            }
        }
        if !names.is_empty() {
            let named = |n: &NodeId| doc.tag(*n).is_some_and(|t| names.contains(&t)) && is_custom(doc, *n);
            let now = below(doc, doc.root()).filter(|n| named(n) && view.is_defined(*n));
            out.extend(now.map(|node| StyleChange::Defined { node }));
        }
        Some(out)
    }

    /// The document has this version after changes that were told otherwise.
    /// Before them, [`news`](Self::news) has to be called.
    pub fn goes_to(&mut self, version: u64) {
        self.at = self.at.map(|_| version);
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
    below(doc, doc.root()).filter(|n| is_custom(doc, *n) && !view.is_defined(*n)).collect()
}

/// Whether an element can be defined.
fn is_custom(doc: &Document, node: NodeId) -> bool {
    let named = |tag: Atom| doc.atom_str(tag).contains('-') || doc.attr_by_name(node, "is").is_some_and(|v| !v.is_empty());
    doc.is_html_element(node) && doc.tag(node).is_some_and(named)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_dom::{HtmlParser, ParseLimits, ParseOptions};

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
}
