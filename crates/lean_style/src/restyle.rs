//! Styling again after changes, limited to the elements they can affect.

use std::collections::HashMap;
use std::mem::take;
use std::rc::Rc;

use lean_dom::{Document, NodeId, NodeKind};

use crate::collect::SheetSet;
use crate::containers::{ContainerSize, Questions};
use crate::engine::{compute_in, Basis, Engine, Styled, Styler, IDLE_BUDGET};
use crate::hints::HintContext;
use crate::invalidate::{Invalidator, Marks};
use crate::map::{Bits, PseudoStyles, StyleMap, NONE};
use crate::matching::{Lists, Matcher, MIN_NODES, SAFE_HAS_DEPTH};
use crate::properties::{ComputedStyle, PropertyId as P};
use crate::selector::Tree;
use crate::state::ElementState;
use crate::values::*;
use crate::vars::{CustomProperties, Names};
use crate::StyleContext;

/// Bytes of match lists kept between restyles.
const LISTS_BUDGET: usize = 1 << 20;
/// Changes to one element's children after which all of them are looked at
/// once instead of once per change.
const MANY: u32 = 8;

/// Something that happened to the document since it was last styled.
///
/// Report every change; the order does not matter. Styles of elements that
/// are not reported stay as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StyleChange {
    /// An attribute was set, changed or removed.
    Attribute {
        /// The element.
        node: NodeId,
        /// The attribute's name.
        name: Box<str>,
        /// The value before, `None` if there was none.
        old: Option<Box<str>>,
    },
    /// A node of any kind was inserted, with everything below it.
    Inserted {
        /// The node.
        node: NodeId,
    },
    /// A node of any kind was removed. A move is a removal and an insertion.
    Removed {
        /// The parent it had.
        parent: NodeId,
        /// The sibling after it, of any kind.
        next: Option<NodeId>,
        /// The node and everything below it.
        nodes: Box<[NodeId]>,
    },
    /// The content of a text node changed.
    Text {
        /// The text node.
        node: NodeId,
    },
    /// States of an element in [`StyleContext::states`] changed. The methods
    /// of [`ElementStates`](crate::ElementStates) return these.
    State {
        /// The element.
        node: NodeId,
        /// The states that differ.
        changed: ElementState,
    },
}

impl StyleChange {
    /// For an attribute that is about to change; call this *before*.
    pub fn attribute(doc: &Document, node: NodeId, name: &str) -> Self {
        StyleChange::Attribute {
            node,
            name: name.into(),
            old: doc.attr_by_name(node, name).map(Into::into),
        }
    }

    /// For a node that was inserted.
    pub fn inserted(node: NodeId) -> Self {
        StyleChange::Inserted { node }
    }

    /// For a node that is about to be removed; call this *before*. `None` if
    /// the node has no parent.
    pub fn removed(doc: &Document, node: NodeId) -> Option<Self> {
        Some(StyleChange::Removed {
            parent: doc.parent(node)?,
            next: doc.next_sibling(node),
            nodes: std::iter::once(node).chain(doc.descendants(node)).collect(),
        })
    }

    /// For a text node whose content changed.
    pub fn text(node: NodeId) -> Self {
        StyleChange::Text { node }
    }
}

/// What a different style means for the page, mildest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Damage {
    /// Nothing to see: custom properties or the cursor.
    Invisible,
    /// The element must be painted again; sizes and positions stay.
    Repaint,
    /// Layout is needed.
    Relayout,
}

/// What [`StyleMap::restyle`] did.
#[derive(Clone, Debug, Default)]
pub struct RestyleResult {
    /// The elements whose style, or that of `::before` or `::after`, is
    /// different now. New elements are [`Damage::Relayout`]; removed ones are
    /// not listed. With container queries, a few may be listed that are
    /// as before.
    pub changed: Vec<(NodeId, Damage)>,
    /// How many elements were matched again.
    pub restyled: usize,
    /// Everything was styled again, because the sheets, the context, the root
    /// element or its font size changed, or because the changes affect most of
    /// a large document, which is faster with several threads.
    pub full: bool,
}

impl RestyleResult {
    /// The strongest damage, `None` if no style changed.
    pub fn damage(&self) -> Option<Damage> {
        self.changed.iter().map(|c| c.1).max()
    }

    /// The elements that need layout.
    pub fn relayout(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.with(Damage::Relayout)
    }

    /// The elements that only need to be painted again.
    pub fn repaint(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.with(Damage::Repaint)
    }

    /// Adds what changed before.
    fn merge(&mut self, before: Vec<(NodeId, Damage)>) {
        let at: HashMap<NodeId, usize> = self
            .changed
            .iter()
            .enumerate()
            .map(|(i, c)| (c.0, i))
            .collect();
        for (n, d) in before {
            match at.get(&n) {
                Some(&i) => self.changed[i].1 = self.changed[i].1.max(d),
                None => self.changed.push((n, d)),
            }
        }
    }

    fn with(&self, d: Damage) -> impl Iterator<Item = NodeId> + '_ {
        self.changed.iter().filter(move |c| c.1 == d).map(|c| c.0)
    }
}

/// How the difference between two styles shows; `None` if they are equal.
fn damage(old: &ComputedStyle, new: &ComputedStyle) -> Option<Damage> {
    let mut worst = None;
    let collapsed = |s: &ComputedStyle| s.text.border_collapse == BorderCollapse::Collapse;
    old.for_each_difference(new, |id| {
        let d = match id {
            P::Cursor | P::SizeFromKeyword | P::PointerEvents | P::UserSelect => Damage::Invisible,
            // What this does to other values shows there.
            P::Container | P::ContainerName => Damage::Invisible,
            P::Color
            | P::TextShadow
            | P::EmptyCells
            | P::Opacity
            | P::MixBlendMode
            | P::ZIndex
            | P::TextDecorationLine
            | P::TextDecorationStyle
            | P::TextDecorationColor
            | P::TextDecorationThickness
            | P::TransformOrigin
            | P::BoxShadow
            | P::OutlineWidth
            | P::OutlineStyle
            | P::OutlineColor
            | P::OutlineOffset
            | P::ObjectFit
            | P::ObjectPosition
            | P::Clip
            | P::BorderTopColor
            | P::BorderRightColor
            | P::BorderBottomColor
            | P::BorderLeftColor
            | P::BorderTopLeftRadius
            | P::BorderTopRightRadius
            | P::BorderBottomRightRadius
            | P::BorderBottomLeftRadius
            | P::BackgroundColor
            | P::BackgroundImage
            | P::MaskImage
            | P::MaskRepeat
            | P::MaskPosition
            | P::MaskSize
            | P::MaskOrigin
            | P::MaskClip
            | P::MaskComposite
            | P::AccentColor
            | P::ImageRendering
            | P::ColumnRuleWidth
            | P::ColumnRuleStyle
            | P::ColumnRuleColor
            | P::BackgroundRepeat
            | P::BackgroundPosition
            | P::BackgroundSize
            | P::BackgroundAttachment
            | P::BackgroundOrigin
            | P::BackgroundClip => Damage::Repaint,
            // Styles take part in resolving the conflicts of collapsed borders.
            P::BorderTopStyle | P::BorderRightStyle | P::BorderBottomStyle | P::BorderLeftStyle
                if !collapsed(old) && !collapsed(new) =>
            {
                Damage::Repaint
            }
            P::Visibility
                if old.text.visibility != Visibility::Collapse
                    && new.text.visibility != Visibility::Collapse =>
            {
                Damage::Repaint
            }
            // Any transform or filter makes a containing block for fixed boxes.
            P::Transform | P::Translate | P::Rotate | P::Scale | P::Filter | P::BackdropFilter
                if old.holds_fixed() == new.holds_fixed() =>
            {
                Damage::Repaint
            }
            _ => Damage::Relayout,
        };
        worst = worst.max(Some(d));
    });
    if worst.is_none() && !old.same_custom_properties(new) {
        worst = Some(Damage::Invisible);
    }
    worst
}

/// Damage by pairs of style indices, since many elements change alike.
#[derive(Default)]
struct DamageCache(HashMap<(u32, u32), Option<Damage>>);

impl DamageCache {
    fn between(
        &mut self,
        (old, a): (&[Rc<ComputedStyle>], u32),
        (new, b): (&[Rc<ComputedStyle>], u32),
    ) -> Option<Damage> {
        match (old.get(a as usize), new.get(b as usize)) {
            (None, None) => None,
            (Some(x), Some(y)) => *self.0.entry((a, b)).or_insert_with(|| damage(x, y)),
            _ => Some(Damage::Relayout),
        }
    }
}

/// Why the children of an element are visited.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Children {
    /// Only those that are marked themselves.
    Marked,
    /// Those that inherit something unusual as well.
    Explicit,
    /// All, because the container around them or custom properties changed.
    Shift,
    /// All, because other inherited values changed.
    Inherit,
    /// All, and everything below, for the first time.
    New,
}

/// Which children of an open element come next.
enum Kids {
    /// Positions in the sorted links.
    Links(usize, usize),
    All(Option<NodeId>),
}

struct Frame {
    style: u32,
    /// The style before.
    was: u32,
    mark: usize,
    why: Children,
    kids: Kids,
}

impl StyleMap {
    /// Brings the styles up to date after changes to the document.
    ///
    /// The map must have been computed for this document, and `changes` must
    /// list everything that happened to it since. The result is the same as
    /// computing all styles again, but only elements that the changes can
    /// affect are matched. If `sheets` or `cx` are not the ones used before,
    /// everything is styled again; `sheets` can stay the same as long as no
    /// style sheet was added, removed or edited.
    ///
    /// The first call also builds the rule index, which later calls reuse;
    /// call this with no changes to do that ahead of time.
    pub fn restyle(
        &mut self,
        doc: &Document,
        cx: &StyleContext,
        sheets: &SheetSet,
        changes: &[StyleChange],
    ) -> RestyleResult {
        self.restyle_with(doc, cx, sheets, changes, &[])
    }

    /// Whether an element is a container for queries about its size, or was
    /// one before the last change; then
    /// [`resize_containers`](Self::resize_containers) wants to know the sizes.
    pub fn has_containers(&self) -> bool {
        let is = |s: &Rc<ComputedStyle>| s.rare.container_type != ContainerType::Normal;
        !self.containers.is_empty() || self.styles.iter().any(is)
    }

    /// Takes the sizes of all elements with a `container-type` from layout and
    /// styles again what is in those that have another size than before:
    /// `@container` rules and units like `cqw` refer to them. Until the first
    /// call no such rule about sizes applies, and the units refer to the
    /// viewport. The sizes are kept for later restyling.
    pub fn resize_containers(
        &mut self,
        doc: &Document,
        cx: &StyleContext,
        sheets: &SheetSet,
        sizes: &[ContainerSize],
    ) -> RestyleResult {
        let changed = self.containers.resize(sizes);
        if changed.is_empty() {
            return RestyleResult::default();
        }
        if self.containers.is_crowded() {
            return self.restyle_all(doc, cx, sheets);
        }
        self.restyle_with(doc, cx, sheets, &[], &changed)
    }

    /// Tells containers what elements ask them. Returns those for which that
    /// was new.
    fn introduce(&mut self, doc: &Document, questions: &Questions) -> Vec<NodeId> {
        let mut containers = take(&mut self.containers);
        let style = |n| self.get(n).map(|s| &**s);
        let out = containers.introduce(doc, questions, style);
        self.containers = containers;
        out
    }

    /// `also` are containers of another size.
    fn restyle_with(
        &mut self,
        doc: &Document,
        cx: &StyleContext,
        sheets: &SheetSet,
        changes: &[StyleChange],
        also: &[NodeId],
    ) -> RestyleResult {
        self.conceal();
        self.forget_removed(doc, changes);
        let root = doc.document_element();
        let (Some(root), true) = (
            root.filter(|r| self.style_index(*r).is_some() && self.root == root),
            self.basis == Basis::new(doc, cx, sheets),
        ) else {
            return self.restyle_all(doc, cx, sheets);
        };
        if HintContext::new(doc, Rc::default()).link != self.link {
            return self.restyle_all(doc, cx, sheets);
        }
        let tree = Tree::new(doc, cx.states);
        let mut engine = match self.engine.take() {
            Some(e) => e,
            None => Box::new(Engine::resume(&tree, cx, sheets, self)),
        };
        if engine.deep {
            return self.restyle_all(doc, cx, sheets);
        }
        engine.styler.trim_caches(IDLE_BUDGET);
        if engine.lists.bytes() > LISTS_BUDGET {
            engine.lists = Lists::default();
            engine.styler.forget_results();
        }

        let mut marks = Marks::new(doc.node_capacity() + 1);
        if !mark_changes(doc, &mut engine, &mut marks, root, changes) {
            return self.restyle_all(doc, cx, sheets);
        }
        let asked = self.introduce(doc, &engine.styler.questions);
        let also = also.iter().filter(|n| self.containers.is_asked(**n));
        for &n in also.chain(&asked) {
            if doc.is_alive(n) && self.style_index(n).is_some() {
                marks.mark(doc, n);
            }
        }
        // Restyling runs on one thread, a full run on several.
        let nodes = doc.node_count();
        if cx.threads != 1 && nodes >= MIN_NODES && marks.links.len() > nodes / 3 {
            return self.restyle_all(doc, cx, sheets);
        }
        if self.index.len() <= doc.node_capacity() {
            self.index.resize(doc.node_capacity() + 1, NONE);
        }
        let result = if marks.path.get(root.index()) {
            std::mem::swap(&mut self.styles, &mut engine.styler.styles);
            std::mem::swap(&mut self.explicit, &mut engine.styler.explicit);
            std::mem::swap(&mut self.names, &mut engine.styler.names);
            std::mem::swap(&mut self.containers, &mut engine.styler.containers);
            let result = self.restyle_marked(&tree, cx, &mut engine, root, marks);
            std::mem::swap(&mut self.styles, &mut engine.styler.styles);
            std::mem::swap(&mut self.explicit, &mut engine.styler.explicit);
            std::mem::swap(&mut self.names, &mut engine.styler.names);
            std::mem::swap(&mut self.containers, &mut engine.styler.containers);
            result
        } else {
            Ok(RestyleResult::default())
        };
        let result = match result {
            Ok(r) => r,
            Err(before) => {
                let mut all = self.restyle_all(doc, cx, sheets);
                all.merge(before);
                return all;
            }
        };
        self.drop_unused_styles(&mut engine.styler);
        let asked = self.introduce(doc, &engine.styler.questions);
        self.engine = Some(engine);
        if asked.is_empty() {
            return result;
        }
        // Something asks a container what nothing asked before.
        let mut all = self.restyle_with(doc, cx, sheets, &[], &asked);
        all.restyled += result.restyled;
        all.merge(result.changed);
        all
    }

    /// Styles everything again and compares.
    fn restyle_all(
        &mut self,
        doc: &Document,
        cx: &StyleContext,
        sheets: &SheetSet,
    ) -> RestyleResult {
        let mut old = take(self);
        let same = old.basis.same_sheets(&Basis::new(doc, cx, sheets));
        let mut containers = take(&mut old.containers).renewed(same);
        loop {
            let (map, questions) = compute_in(doc, cx, sheets, containers);
            *self = map;
            if self.introduce(doc, &questions).is_empty() {
                break;
            }
            // Now it is known what the containers are asked.
            containers = take(&mut self.containers).renewed(true);
        }
        let mut cache = DamageCache::default();
        let mut result = RestyleResult {
            changed: Vec::new(),
            restyled: self.elements,
            full: true,
        };
        let none = PseudoStyles {
            node: 0,
            styles: [NONE; 3],
        };
        for (i, &new) in self.index.iter().enumerate() {
            let Some(id) = NodeId::from_index(i).filter(|_| new != NONE) else {
                continue;
            };
            let was = old.index.get(i).copied().unwrap_or(NONE);
            let mut d = cache.between((&old.styles, was), (&self.styles, new));
            if !(old.pseudo.is_empty() && self.pseudo.is_empty()) {
                let (a, b) = (
                    old.pseudo(id).unwrap_or(&none),
                    self.pseudo(id).unwrap_or(&none),
                );
                for (a, b) in a.styles.into_iter().zip(b.styles) {
                    d = d.max(cache.between((&old.styles, a), (&self.styles, b)));
                }
            }
            if let Some(d) = d {
                result.changed.push((id, d));
            }
        }
        result
    }

    fn clear(&mut self, i: usize, pseudo: &mut Vec<PseudoStyles>) {
        if let Some(s) = self.index.get_mut(i).filter(|s| **s != NONE) {
            *s = NONE;
            self.elements -= 1;
            if !self.pseudo.is_empty() {
                pseudo.push(PseudoStyles {
                    node: i as u32,
                    styles: [NONE; 3],
                });
            }
        }
    }

    fn forget_removed(&mut self, doc: &Document, changes: &[StyleChange]) {
        let mut pseudo = Vec::new();
        for c in changes {
            if let StyleChange::Removed { nodes, .. } = c {
                for n in nodes.iter() {
                    self.clear(n.index(), &mut pseudo);
                    self.containers.forget(*n);
                }
            }
        }
        self.update_pseudo(pseudo);
        debug_assert!(self.elements <= doc.node_capacity());
    }

    /// Replaces entries of the pseudo-element table; both styles `NONE`
    /// removes one. The last update of a node counts.
    fn update_pseudo(&mut self, mut updates: Vec<PseudoStyles>) {
        let gone = |p: &PseudoStyles| p.styles == [NONE; 3];
        if updates.len() <= 16 {
            for u in updates {
                match self.pseudo.binary_search_by_key(&u.node, |p| p.node) {
                    Ok(i) if gone(&u) => drop(self.pseudo.remove(i)),
                    Ok(i) => self.pseudo[i] = u,
                    Err(_) if gone(&u) => {}
                    Err(i) => self.pseudo.insert(i, u),
                }
            }
            return;
        }
        // Stable, so that the last one of a node stays last.
        updates.sort_by_key(|p| p.node);
        let old = take(&mut self.pseudo);
        let mut old = old.iter().copied().peekable();
        let mut updates = updates.into_iter().peekable();
        while let Some(u) = updates.next() {
            if updates.peek().is_some_and(|n| n.node == u.node) {
                continue;
            }
            while let Some(p) = old.next_if(|p| p.node < u.node) {
                self.pseudo.push(p);
            }
            old.next_if(|p| p.node == u.node);
            if !gone(&u) {
                self.pseudo.push(u);
            }
        }
        self.pseudo.extend(old);
    }

    /// Visits the marked elements, parents first. Fails if the font size of
    /// the root changed, which `rem` lengths anywhere may refer to, or the
    /// color tables have in quirks mode; then with what changed so far. The
    /// styles are in the engine during this.
    fn restyle_marked(
        &mut self,
        tree: &Tree,
        cx: &StyleContext,
        engine: &mut Engine,
        root: NodeId,
        mut marks: Marks,
    ) -> Result<RestyleResult, Vec<(NodeId, Damage)>> {
        let doc = tree.doc;
        let Engine {
            rules,
            atoms,
            lists,
            styler,
            ..
        } = engine;
        let link = styler.hint_cx.link.is_some();
        let mut matcher = Matcher::new(tree, rules, link, take(atoms), take(lists));
        // With many marks, looking at all children is cheaper than sorting.
        let dense = marks.links.len() > 64 && marks.links.len() > doc.node_count() / 16;
        if !dense {
            marks.links.sort_unstable();
        }
        let mut cache = DamageCache::default();
        let mut result = RestyleResult::default();
        let mut pseudo = Vec::new();
        let mut complete = true;
        let mut differences: HashMap<[Option<_>; 2], Names> = HashMap::new();
        styler.shifted.clear();

        let mut open: Vec<Frame> = Vec::new();
        let mut cur = root;
        loop {
            let (parent, was, why) = match open.last() {
                Some(f) => (Some(f.style), f.was, f.why),
                None => (None, NONE, Children::Marked),
            };
            let i = cur.index();
            let new = why == Children::New || marks.fresh.get(i);
            let old = if new { NONE } else { self.index[i] };
            let mut style = self.index[i];
            let mut inner = Children::Marked;
            let visit = new
                || why == Children::Inherit
                || marks.dirty.get(i)
                || (matches!(why, Children::Explicit | Children::Shift)
                    && self.is_explicit(styler, cur));
            let mut now = None;
            if why == Children::Shift && !visit && old != NONE {
                // Most elements do not ask for what changed around them.
                if let Some(to) = parent.filter(|_| !styler.containers.involves(cur)) {
                    let set = |i: u32| {
                        let s = styler.styles.get(i as usize);
                        s.and_then(|s| s.custom.as_ref())
                    };
                    let (a, b) = (set(was), set(to));
                    let key = [a, b].map(|c| c.map(Rc::as_ptr));
                    let names = differences
                        .entry(key)
                        .or_insert_with(|| CustomProperties::difference(a, b));
                    let own = Styled {
                        element: old,
                        pseudo: self.pseudo(cur).map_or([NONE; 3], |p| p.styles),
                    };
                    now = styler.shift(own, was, to, names);
                }
            }
            if visit || why == Children::Shift || old == NONE {
                let body = styler.body_color;
                let now = now.unwrap_or_else(|| {
                    let found = matcher.find(cur);
                    result.restyled += 1;
                    styler.element(doc, cur, parent, &found, &matcher.lists)
                });
                if body != styler.body_color {
                    complete = false;
                    break;
                }
                if parent.is_none()
                    && styler.styles[now.element as usize].text.font_size != styler.root_font_size
                {
                    complete = false;
                    break;
                }
                let was = self.replace(cur, now, old == NONE, &mut pseudo);
                let styles = &styler.styles[..];
                let pairs = was.pseudo.into_iter().zip(now.pseudo);
                let d = std::iter::once((was.element, now.element))
                    .chain(pairs)
                    .filter(|(a, b)| a != b)
                    .filter_map(|(a, b)| cache.between((styles, a), (styles, b)))
                    .max();
                if let Some(d) = d {
                    result.changed.push((cur, d));
                }
                inner = children_of(styles, was.element, now.element);
                style = now.element;
                if cx.skip_hidden {
                    let hidden = styler.is_hidden(style);
                    let shown = old != NONE && !styler.is_hidden(old);
                    if hidden && shown {
                        // What is in it had styles until now.
                        for n in doc.descendants(cur) {
                            self.clear(n.index(), &mut pseudo);
                        }
                    } else if !hidden && !shown {
                        inner = Children::New;
                    }
                }
            }

            // Go down, right or up.
            let skip = cx.skip_hidden && styler.is_hidden(style);
            if !skip && (inner != Children::Marked || marks.path.get(i)) {
                let kids = if inner != Children::Marked || dense {
                    Kids::All(doc.first_element_child(cur))
                } else {
                    let i = i as u32;
                    let start = marks.links.partition_point(|l| l.0 < i);
                    let end = start + marks.links[start..].partition_point(|l| l.0 == i);
                    Kids::Links(start, end)
                };
                open.push(Frame {
                    style,
                    was: old,
                    mark: matcher.open(cur),
                    why: inner,
                    kids,
                });
            }
            let next = loop {
                let Some(f) = open.last_mut() else {
                    break None;
                };
                let next = match &mut f.kids {
                    Kids::Links(start, end) => {
                        let link = marks.links[..*end].get(*start);
                        *start += 1;
                        link.and_then(|l| NodeId::from_index(l.1 as usize))
                    }
                    Kids::All(next) => {
                        let wanted = |n: &NodeId| {
                            f.why == Children::New
                                || f.why == Children::Inherit
                                || f.why == Children::Shift
                                || marks.path.get(n.index())
                                || f.why == Children::Explicit
                        };
                        let mut n = *next;
                        while let Some(x) = n.filter(|n| !wanted(n)) {
                            n = doc.next_element_sibling(x);
                        }
                        *next = n.and_then(|n| doc.next_element_sibling(n));
                        n
                    }
                };
                if next.is_some() {
                    break next;
                }
                matcher.close(f.mark);
                open.pop();
            };
            match next {
                Some(n) => cur = n,
                None => break,
            }
        }
        *atoms = take(&mut matcher.atoms);
        *lists = take(&mut matcher.lists);
        self.update_pseudo(pseudo);
        match complete {
            true => Ok(result),
            false => Err(result.changed),
        }
    }

    /// Whether the element's current styles inherit something unusual.
    fn is_explicit(&self, styler: &Styler, id: NodeId) -> bool {
        let is = |i: u32| i != NONE && styler.explicit.get(i as usize);
        is(self.index[id.index()])
    }

    /// Stores an element's styles and returns the previous ones.
    fn replace(
        &mut self,
        id: NodeId,
        now: Styled,
        new: bool,
        pseudo: &mut Vec<PseudoStyles>,
    ) -> Styled {
        let old = std::mem::replace(&mut self.index[id.index()], now.element);
        if old == NONE {
            self.elements += 1;
        }
        let p = self.pseudo(id).copied();
        let was = p.map_or([NONE; 3], |p| p.styles);
        if was != now.pseudo {
            pseudo.push(PseudoStyles {
                node: id.index() as u32,
                styles: now.pseudo,
            });
        }
        if new {
            return Styled {
                element: NONE,
                pseudo: [NONE; 3],
            };
        }
        Styled {
            element: old,
            pseudo: was,
        }
    }

    /// Frees styles that no element uses, once there are many.
    fn drop_unused_styles(&mut self, styler: &mut Styler) {
        if self.styles.len() < 2 * styler.live_styles + 256 {
            return;
        }
        let mut place = vec![NONE; self.styles.len()];
        let mut kept: Vec<Rc<ComputedStyle>> = Vec::new();
        let mut explicit = Bits::default();
        let pseudo = self.pseudo.iter_mut().flat_map(|p| p.styles.iter_mut());
        for i in self.index.iter_mut().chain(pseudo).filter(|i| **i != NONE) {
            let old = *i as usize;
            if place[old] == NONE {
                place[old] = kept.len() as u32;
                if self.explicit.get(old) {
                    explicit.set(kept.len());
                }
                kept.push(self.styles[old].clone());
            }
            *i = place[old];
        }
        self.styles = kept;
        self.explicit = explicit;
        self.names.renumber(&place);
        self.containers.renumber(&place);
        styler.adopt(&mut self.styles);
        styler.live_styles = self.styles.len();
    }

    /// Styles the contents of hidden elements around and below `node`, which
    /// [`StyleContext::skip_hidden`] left out, so that [`get`](Self::get)
    /// works for them. They are forgotten at the next
    /// [`restyle`](Self::restyle). Does nothing if `node` has a style and is
    /// not hidden itself.
    pub fn reveal(&mut self, doc: &Document, cx: &StyleContext, sheets: &SheetSet, node: NodeId) {
        let Some(root) = self.root.filter(|r| self.style_index(*r).is_some()) else {
            return;
        };
        if self.basis != Basis::new(doc, cx, sheets) {
            return;
        }
        let tree = Tree::new(doc, cx.states);
        let mut engine = match self.engine.take() {
            Some(e) => e,
            None => Box::new(Engine::resume(&tree, cx, sheets, self)),
        };
        // The nearest ancestor with a style is where to go on.
        let mut path: Vec<NodeId> = std::iter::once(node).chain(doc.ancestors(node)).collect();
        if path.iter().all(|n| *n != root) || engine.deep {
            self.engine = Some(engine);
            return;
        }
        path.retain(|n| doc.is_element(*n));
        path.reverse();
        std::mem::swap(&mut self.styles, &mut engine.styler.styles);
        std::mem::swap(&mut self.explicit, &mut engine.styler.explicit);
        std::mem::swap(&mut self.names, &mut engine.styler.names);
        std::mem::swap(&mut self.containers, &mut engine.styler.containers);
        self.index
            .resize(self.index.len().max(doc.node_capacity() + 1), NONE);
        let Engine {
            rules,
            atoms,
            lists,
            styler,
            ..
        } = &mut *engine;
        let link = styler.hint_cx.link.is_some();
        let mut matcher = Matcher::new(&tree, rules, link, take(atoms), take(lists));
        let mut pseudo = Vec::new();
        let mut parent = None;
        let mut add = |map: &mut Self, m: &mut Matcher, n: NodeId, parent: Option<u32>| {
            let style = map.index[n.index()];
            if style != NONE {
                return style;
            }
            let found = m.find(n);
            let now = styler.element(doc, n, parent, &found, &m.lists);
            map.replace(n, now, true, &mut pseudo);
            map.revealed.push(n.index() as u32);
            now.element
        };
        for &n in &path {
            parent = Some(add(self, &mut matcher, n, parent));
            matcher.open(n);
        }
        // Then everything below the node itself.
        let mut open = vec![(node, parent, usize::MAX)];
        let mut cur = doc.first_element_child(node);
        while let Some(n) = cur {
            let style = add(self, &mut matcher, n, open.last().and_then(|o| o.1));
            if let Some(c) = doc.first_element_child(n) {
                open.push((n, Some(style), matcher.open(n)));
                cur = Some(c);
                continue;
            }
            let mut at = n;
            cur = loop {
                if let Some(next) = doc.next_element_sibling(at) {
                    break Some(next);
                }
                match open.pop() {
                    Some((up, _, mark)) if mark != usize::MAX => {
                        matcher.close(mark);
                        at = up;
                    }
                    _ => break None,
                }
            };
        }
        *atoms = take(&mut matcher.atoms);
        *lists = take(&mut matcher.lists);
        std::mem::swap(&mut self.styles, &mut engine.styler.styles);
        std::mem::swap(&mut self.explicit, &mut engine.styler.explicit);
        std::mem::swap(&mut self.names, &mut engine.styler.names);
        std::mem::swap(&mut self.containers, &mut engine.styler.containers);
        self.update_pseudo(pseudo);
        self.engine = Some(engine);
    }

    /// Undoes [`reveal`](Self::reveal).
    fn conceal(&mut self) {
        let mut pseudo = Vec::new();
        for i in take(&mut self.revealed) {
            self.clear(i as usize, &mut pseudo);
        }
        self.update_pseudo(pseudo);
    }
}

/// What a changed style means for the children's styles.
fn children_of(styles: &[Rc<ComputedStyle>], old: u32, new: u32) -> Children {
    if old == new {
        return Children::Marked;
    }
    let (Some(a), Some(b)) = (styles.get(old as usize), styles.get(new as usize)) else {
        return Children::New;
    };
    // Groups with equal content are the same allocation.
    let same_custom = match (&a.custom, &b.custom) {
        (Some(a), Some(b)) => Rc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    };
    let blockifies = |s: &ComputedStyle| {
        let l = &*s.layout;
        (l.display.blockifies_children(), l.holds_items)
    };
    let same_text = Rc::ptr_eq(&a.text, &b.text);
    if blockifies(a) != blockifies(b) {
        Children::Inherit
    } else if same_text && same_custom {
        Children::Explicit
    } else if same_text || a.same_text_but_container(b) {
        Children::Shift
    } else {
        Children::Inherit
    }
}

/// Marks the elements that the changes can affect. False if everything has
/// to be styled again.
fn mark_changes(
    doc: &Document,
    engine: &mut Engine,
    marks: &mut Marks,
    root: NodeId,
    changes: &[StyleChange],
) -> bool {
    let is_live = |n: NodeId| {
        let top = std::iter::successors(Some(n), |&n| doc.parent(n)).last();
        doc.is_alive(n) && top == Some(doc.root())
    };
    // Long lists of children should not be walked once per insertion.
    let parent_of = |c: &StyleChange| match c {
        StyleChange::Inserted { node } => doc.parent_element(*node),
        StyleChange::Removed { parent, .. } => Some(*parent),
        _ => None,
    };
    let mut counts: HashMap<NodeId, u32> = HashMap::new();
    if changes.len() > MANY as usize {
        for p in changes.iter().filter_map(parent_of) {
            *counts.entry(p).or_default() += 1;
        }
        counts.retain(|_, n| *n > MANY);
    }

    let mut inv = Invalidator::new(
        doc,
        &engine.rules,
        &engine.deps,
        &mut engine.atoms,
        marks,
        root,
    );
    for c in changes {
        match c {
            StyleChange::Attribute { node, name, old } => {
                if doc.is_element(*node) && is_live(*node) {
                    inv.attribute(*node, name, old.as_deref());
                }
            }
            StyleChange::State { node, changed } => {
                if doc.is_element(*node) && is_live(*node) {
                    inv.state(*node, *changed);
                }
            }
            StyleChange::Text { node } => {
                if let Some(p) = doc.parent_element(*node).filter(|p| is_live(*p)) {
                    inv.content(p);
                }
            }
            StyleChange::Inserted { node } => {
                if !is_live(*node) {
                    continue;
                }
                if doc.is_element(*node) {
                    inv.marks.mark(doc, *node);
                    inv.marks.fresh.set(node.index());
                    if engine.rules.has_has && depth_with(doc, *node) > SAFE_HAS_DEPTH {
                        return false;
                    }
                }
                let Some(parent) = doc.parent_element(*node) else {
                    continue;
                };
                if counts.contains_key(&parent) {
                    continue;
                }
                if doc.is_element(*node) {
                    inv.children(parent, Some(*node), None);
                } else if doc.kind(*node) == Some(NodeKind::Text) {
                    inv.content(parent);
                }
            }
            StyleChange::Removed { parent, next, .. } => {
                if counts.contains_key(parent) || !doc.is_element(*parent) || !is_live(*parent) {
                    continue;
                }
                match next {
                    // If the sibling is gone too, its place is unknown.
                    Some(n) if !doc.is_alive(*n) || doc.parent(*n) != Some(*parent) => {
                        inv.children(*parent, None, None)
                    }
                    n => inv.children(*parent, None, Some(*n)),
                }
            }
        }
    }
    for &p in counts.keys() {
        if doc.is_element(p) && is_live(p) {
            inv.children(p, None, None);
        }
    }
    inv.finish();
    true
}

/// The depth of the deepest element at or below a node.
fn depth_with(doc: &Document, node: NodeId) -> usize {
    let above = doc.ancestors(node).count();
    // Most insertions are far from any limit.
    match doc.first_element_child(node) {
        None => above,
        Some(_) => above + depth_below(doc, node),
    }
}

fn depth_below(doc: &Document, node: NodeId) -> usize {
    let (mut max, mut depth, mut cur) = (0, 0, node);
    loop {
        if let Some(c) = doc.first_element_child(cur) {
            depth += 1;
            max = max.max(depth);
            cur = c;
            continue;
        }
        loop {
            if cur == node {
                return max;
            }
            if let Some(n) = doc.next_element_sibling(cur) {
                cur = n;
                break;
            }
            let Some(p) = doc.parent(cur) else { return max };
            cur = p;
            depth -= 1;
        }
    }
}
