//! The style sheets of shadow trees.

use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use lean_dom::{atoms as a, Document, NodeId};

use crate::anchor::PositionTry;
use crate::collect::{Asked, Collector, Parsed, SheetSet};
use crate::restyle::StyleChange;
use crate::scope::{RootScope, Roots, NO_SCOPE};
use crate::stylesheet::{FontFace, Keyframes, Stylesheet};
use crate::StyleContext;

/// Constructed style sheets, `adoptedStyleSheets`.
#[derive(Clone, Copy)]
pub struct Adopted<'a> {
    /// Different when any shadow root may have other sheets than before, or
    /// one of the sheets another text.
    pub version: u64,
    /// Calls the function it is given with the number and text of each sheet
    /// of a shadow root, in order. Equal numbers mean the same sheet.
    #[allow(clippy::type_complexity)]
    pub sheets: &'a dyn Fn(NodeId, &mut dyn FnMut(u32, &str)),
}

/// The style sheets of all shadow roots of a document: the `<style>` and
/// `<link rel=stylesheet>` elements in each shadow tree, and adopted sheets
/// after them. For [`StyleContext::shadow`](crate::StyleContext::shadow).
///
/// Sheets with the same text are parsed once, and shadow roots with the same
/// sheets share one *scope*, so another instance of a component costs a few
/// bytes here.
///
/// What a sheet names is not all scoped alike. Selectors are, and so are
/// cascade layers: `@layer a` in two trees are two layers. `@font-face`,
/// `@keyframes` and `@property` hold for the whole document, as if they were
/// in it; if a name is taken, later scopes win for `@keyframes`.
#[derive(Default)]
pub struct ScopedSheets {
    parsed: Parsed,
    /// Scopes that no root has any more leave a gap.
    scopes: Vec<Option<Scope>>,
    /// All shadow roots in the document, sorted.
    pub(crate) roots: Roots,
    /// The elements with sheets, with their shadow roots.
    elements: HashMap<NodeId, NodeId>,
    adopted: u64,
    asked: Asked,
    version: u64,
    /// Nodes removed since `roots` was last searched for shadow roots that
    /// are gone. Those do no harm.
    removed: usize,
}

pub(crate) struct Scope {
    /// Never the same for two scopes.
    pub serial: u32,
    pub set: SheetSet,
}

/// What stays the same while roots are looked at.
struct Run<'a> {
    collector: Collector<'a>,
    /// Adopted sheets by number.
    known: HashMap<u32, Rc<Stylesheet>>,
    /// Scopes by the sheets that were asked for.
    scopes: HashMap<Vec<usize>, u32>,
}

impl ScopedSheets {
    /// No sheets.
    pub fn new() -> Self {
        Self::default()
    }

    /// Looks at the whole document. Needed at first, and when the viewport,
    /// media type or colour scheme changes or a sheet has been loaded, like
    /// [`collect_sheets`](crate::collect_sheets).
    pub fn collect(&mut self, doc: &Document, cx: &StyleContext, adopted: Option<&Adopted>) {
        let mut roots = Vec::new();
        if doc.has_shadow_roots() {
            find_roots(doc, doc.root(), &mut roots);
        }
        self.elements.clear();
        self.asked = Asked::default();
        self.look_at(doc, cx, adopted, &roots, true);
        self.adopted = adopted.map_or(0, |a| a.version);
    }

    /// Brings the sheets up to date after changes to the document or, if
    /// their version changed, to adopted sheets. Call it before
    /// [`StyleMap::restyle`](crate::StyleMap::restyle) with the same changes.
    /// Returns whether any shadow root has other sheets now.
    ///
    /// Without changes this costs next to nothing.
    pub fn update(
        &mut self,
        doc: &Document,
        cx: &StyleContext,
        changes: &[StyleChange],
        adopted: Option<&Adopted>,
    ) -> bool {
        if !doc.has_shadow_roots() {
            return false;
        }
        let mut roots = Vec::new();
        for c in changes {
            match c {
                StyleChange::ShadowAttached { host } if doc.is_alive(*host) => {
                    if doc.is_connected(*host) {
                        find_roots(doc, *host, &mut roots);
                    }
                }
                StyleChange::Inserted { node } if doc.is_alive(*node) => {
                    if !doc.is_connected(*node) {
                        continue;
                    }
                    let has_sheet = find_roots(doc, *node, &mut roots);
                    let parent = doc.parent(*node);
                    if has_sheet || parent.is_some_and(|p| self.elements.contains_key(&p)) {
                        roots.extend(doc.containing_shadow_root(*node));
                    }
                }
                StyleChange::Removed { parent, nodes, .. } => {
                    // Text of a `<style>` that stays.
                    roots.extend(self.elements.get(parent));
                    self.removed += nodes.len();
                    for n in nodes.iter() {
                        roots.extend(self.elements.remove(n));
                    }
                }
                StyleChange::Text { node } if doc.is_alive(*node) => {
                    let parent = doc.parent(*node);
                    roots.extend(parent.and_then(|p| self.elements.get(&p)));
                }
                StyleChange::Attribute { node, .. } if doc.is_alive(*node) => {
                    if matches!(doc.tag(*node), Some(a::STYLE | a::LINK)) {
                        roots.extend(doc.containing_shadow_root(*node));
                    }
                }
                _ => {}
            }
        }
        let version = adopted.map_or(self.adopted, |a| a.version);
        if version != self.adopted {
            self.adopted = version;
            let known = self.roots.iter();
            roots.extend(known.filter_map(|r| NodeId::from_index(r.root as usize)));
        }
        let sweep = self.removed > 256.max(self.roots.len() / 2);
        if roots.is_empty() && !sweep {
            return false;
        }
        roots.retain(|r| doc.is_alive(*r) && doc.is_shadow_root(*r) && doc.is_connected(*r));
        if sweep {
            let is_there =
                |n: &NodeId| doc.is_alive(*n) && doc.is_shadow_root(*n) && doc.is_connected(*n);
            let known = self.roots.iter().copied();
            let left = known.filter(|r| {
                let root = NodeId::from_index(r.root as usize);
                root.filter(is_there).is_some()
            });
            self.roots = Arc::new(left.collect());
            self.removed = 0;
        }
        self.look_at(doc, cx, adopted, &roots, false)
    }

    /// Whether [`collect`](Self::collect) would find the same sheets for this
    /// context, if the document is as it was.
    pub fn fits(&self, cx: &StyleContext) -> bool {
        self.asked.holds(cx)
    }

    /// Whether [`fits`](Self::fits) can say no.
    pub fn depends_on_media(&self) -> bool {
        !self.asked.is_empty()
    }

    /// Changes whenever a shadow root has other sheets than before, or there
    /// is another shadow root.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// The number of shadow roots, and of different lists of sheets they have.
    pub fn count(&self) -> (usize, usize) {
        (self.roots.len(), self.scopes.iter().flatten().count())
    }

    /// `@font-face` rules of all shadow trees whose `@media` matches.
    pub fn font_faces(&self, cx: &StyleContext) -> Vec<FontFace> {
        self.scopes()
            .flat_map(|(_, s)| s.set.font_faces(cx))
            .collect()
    }

    /// `@keyframes` rules of all shadow trees whose `@media` matches.
    pub fn keyframes(&self, cx: &StyleContext) -> Vec<Rc<Keyframes>> {
        self.scopes()
            .flat_map(|(_, s)| s.set.keyframes(cx))
            .collect()
    }

    /// `@position-try` rules of all shadow trees whose `@media` matches.
    pub(crate) fn position_tries(&self, cx: &StyleContext) -> Vec<Rc<PositionTry>> {
        self.scopes()
            .flat_map(|(_, s)| s.set.position_tries(cx))
            .collect()
    }

    /// The different sheets of all shadow trees.
    pub fn sheets(&self) -> impl Iterator<Item = &Stylesheet> {
        let mut seen = HashSet::new();
        let all = self.scopes().flat_map(|(_, s)| &s.set.entries);
        all.map(|e| &*e.sheet)
            .filter(move |s| seen.insert(std::ptr::from_ref(*s)))
    }

    /// Approximate bytes held, with the sheets. Those that several scopes have
    /// count once.
    pub fn total_memory(&self) -> usize {
        self.memory_usage() + self.sheets().map(Stylesheet::memory_usage).sum::<usize>()
    }

    /// Bytes held, without the sheets.
    pub fn memory_usage(&self) -> usize {
        let set = |s: &Scope| {
            let layers = s.set.entries.iter().map(|e| 32 + e.layers.capacity() * 4);
            layers.sum::<usize>()
        };
        self.parsed.bytes()
            + self.scopes.capacity() * size_of::<Option<Scope>>()
            + self.scopes.iter().flatten().map(set).sum::<usize>()
            + self.roots.capacity() * size_of::<RootScope>()
            + self.elements.capacity() * 9
    }

    pub(crate) fn scopes(&self) -> impl Iterator<Item = (usize, &Scope)> {
        let all = self.scopes.iter().enumerate();
        all.filter_map(|(i, s)| Some((i, s.as_ref()?)))
    }

    pub(crate) fn serial(&self, slot: usize) -> Option<u32> {
        self.scopes.get(slot)?.as_ref().map(|s| s.serial)
    }

    /// Finds the sheets of some roots. With `all`, there are no others.
    fn look_at(
        &mut self,
        doc: &Document,
        cx: &StyleContext,
        adopted: Option<&Adopted>,
        which: &[NodeId],
        all: bool,
    ) -> bool {
        let mut parsed = std::mem::take(&mut self.parsed);
        let mut run = Run {
            collector: Collector::new(doc, cx, Some(&mut parsed)),
            known: HashMap::new(),
            scopes: HashMap::new(),
        };
        run.collector.set.asked = std::mem::take(&mut self.asked);
        let mut new: Vec<RootScope> = Vec::with_capacity(which.len());
        for &root in which {
            let slot = self.scope_of(doc, adopted, root, &mut run);
            new.push(RootScope {
                root: root.index() as u32,
                slot,
                serial: self.serial(slot as usize).unwrap_or(0),
            });
        }
        // Those of sheets that are not in use, too.
        self.asked = std::mem::take(&mut run.collector.set.asked);
        drop(run);
        new.sort_unstable_by_key(|r| r.root);
        new.dedup_by_key(|r| r.root);
        if !all {
            // Merges.
            let new_ones = std::mem::take(&mut new);
            let mut next = new_ones.iter().copied().peekable();
            for old in self.roots.iter() {
                while let Some(r) = next.next_if(|r| r.root < old.root) {
                    new.push(r);
                }
                if let Some(r) = next.next_if(|r| r.root == old.root) {
                    new.push(r);
                    continue;
                }
                new.push(*old);
            }
            new.extend(next);
        }
        let changed = *self.roots != new;
        if changed {
            new.shrink_to_fit();
            self.roots = Arc::new(new);
            self.version += 1;
            let used: HashSet<u32> = self.roots.iter().map(|r| r.slot).collect();
            for (i, s) in self.scopes.iter_mut().enumerate() {
                if !used.contains(&(i as u32)) {
                    *s = None;
                }
            }
            parsed.sweep();
        }
        self.parsed = parsed;
        changed
    }

    /// The position of the scope for the sheets of a root.
    fn scope_of(
        &mut self,
        doc: &Document,
        adopted: Option<&Adopted>,
        root: NodeId,
        run: &mut Run,
    ) -> u32 {
        let mut sheets: Vec<Rc<Stylesheet>> = Vec::new();
        for id in doc.descendants(root) {
            if matches!(doc.tag(id), Some(a::STYLE | a::LINK)) {
                self.elements.insert(id, root);
                sheets.extend(run.collector.sheet_of(doc, id));
            }
        }
        if let Some(adopted) = adopted {
            (adopted.sheets)(root, &mut |number, css| {
                let known = run.known.entry(number);
                sheets.push(known.or_insert_with(|| run.collector.parse(css)).clone());
            });
        }
        if sheets.is_empty() {
            return NO_SCOPE;
        }
        let key: Vec<usize> = sheets.iter().map(|s| Rc::as_ptr(s) as usize).collect();
        if let Some(&slot) = run.scopes.get(&key) {
            return slot;
        }
        for s in sheets {
            run.collector.add(s, 0);
        }
        let set = run.collector.take_set();
        let same = |s: &Option<Scope>| s.as_ref().is_some_and(|s| s.set.is_same(&set));
        let slot = self.scopes.iter().position(same).unwrap_or_else(|| {
            static SERIAL: AtomicU32 = AtomicU32::new(1);
            let scope = Some(Scope {
                serial: SERIAL.fetch_add(1, Ordering::Relaxed),
                set,
            });
            match self.scopes.iter().position(Option::is_none) {
                Some(i) => {
                    self.scopes[i] = scope;
                    i
                }
                None => {
                    self.scopes.push(scope);
                    self.scopes.len() - 1
                }
            }
        });
        run.scopes.insert(key, slot as u32);
        slot as u32
    }
}

/// Finds the shadow roots at and below a node, also in each other. Returns
/// whether there is an element with a sheet in the tree of the node itself.
fn find_roots(doc: &Document, node: NodeId, out: &mut Vec<NodeId>) -> bool {
    let mut has_sheet = false;
    let first = out.len();
    for n in std::iter::once(node).chain(doc.descendants(node)) {
        has_sheet |= matches!(doc.tag(n), Some(a::STYLE | a::LINK));
        out.extend(doc.shadow_root(n));
    }
    let mut next = first;
    while let Some(&root) = out.get(next) {
        for n in doc.descendants(root) {
            out.extend(doc.shadow_root(n));
        }
        next += 1;
    }
    has_sheet
}
