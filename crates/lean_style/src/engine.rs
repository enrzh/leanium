//! Running the cascade over a document.
//!
//! The work per element is: look up candidate rules by id, class and tag,
//! match them, and look the list of matched declaration blocks up together
//! with the parent's style. Only a combination that was not seen before is
//! computed. Results are then reduced to shared groups and shared styles.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::hash::{Hash, Hasher};
use std::mem::{size_of, take};
use std::rc::{Rc, Weak};

use lean_dom::{Document, Namespace, NodeId};
use selectors::parser::AncestorHashes;
use url::Url;

use crate::anchor::PositionTry;
use crate::animate::{Animations, Before, Was};
use crate::attr::{names_in, Attributes};
use crate::cascade::With;
use crate::collect::{collect_sheets, SheetSet};
use crate::containers::{Containers, Questions};
use crate::declarations::{parse_style_attribute, Block, Decl};
use crate::hints::{hint_key, HintContext};
use crate::invalidate::Deps;
use crate::map::{Bits, PseudoStyles, StyleMap, NONE, PSEUDOS};
use crate::matching::{
    match_all, Found, Lists, Matched, Matcher, Plan, MAX_HAS_DEPTH, SAFE_HAS_DEPTH,
};
use crate::parse::Env;
use crate::properties::*;
use crate::rules::{
    cannot_match, AtomCache, FastMap, Keyed, Mix, Origin, PageMap, Rank, Rule, RuleSet,
};
use crate::scope::{ScopeRules, Shadows};
use crate::scoped::{Scope, ScopedSheets};
use crate::selector::{host_context_specificity, never_matches, PseudoElement, Tree};
use crate::slots::Slots;
use crate::stylesheet::{Keyframes, Stylesheet};
use crate::values::*;
use crate::vars::{has_attr, CustomProperties, Kept, Names, NamesUsed, Registered, Registry};
use crate::within::{self, Scopes};
use crate::{ColorScheme, MediaType, StyleContext};

mod apart;
pub(crate) use apart::Answers;

/// Caches keyed by element data are dropped when they pass this many bytes.
const CACHE_BUDGET: usize = 4 << 20;
/// The same between restyles, when most of it will not be asked for again.
pub(crate) const IDLE_BUDGET: usize = 512 << 10;

// ----- entry points -----

/// Collects the document's style sheets and computes the style of every
/// element. Use [`collect_sheets`] and [`compute_styles_with`] to keep the
/// sheets for another run.
///
/// If the document has shadow roots, they are styled with the sheets in them,
/// unless [`StyleContext::shadow`] has others.
pub fn compute_styles(doc: &Document, cx: &StyleContext) -> StyleMap {
    let sheets = collect_sheets(doc, cx);
    if cx.shadow.is_some() || !doc.has_shadow_roots() {
        return compute_styles_with(doc, cx, &sheets);
    }
    let mut scoped = ScopedSheets::new();
    scoped.collect(doc, cx, None);
    compute_styles_with(doc, &cx.clone().with_shadow(&scoped), &sheets)
}

/// All `@counter-style` rules that apply.
pub(crate) fn counter_styles(
    cx: &StyleContext,
    sheets: &SheetSet,
    shadow: Option<&ScopedSheets>,
) -> crate::List<crate::CounterStyle> {
    let mut all = sheets.counter_styles(cx);
    for (_, s) in shadow.into_iter().flat_map(|s| s.scopes()) {
        all.extend(s.set.counter_styles(cx));
    }
    all.into()
}

/// The room for scrollbars, as a number to compute with.
pub(crate) fn room(cx: &StyleContext) -> f32 {
    match cx.scrollbar_room {
        v if v > 0.0 => v.min(100.0),
        _ => 0.0,
    }
}

/// The custom elements at or below a node that are not defined.
pub(crate) fn find_undefined(
    doc: &Document,
    cx: &StyleContext,
    node: NodeId,
    out: &mut HashSet<NodeId>,
) {
    let Some(is_defined) = cx.is_defined else {
        return;
    };
    let mut todo = vec![node];
    while let Some(top) = todo.pop() {
        for n in std::iter::once(top).chain(doc.descendants(top)) {
            let is_custom = doc.namespace(n) == Some(Namespace::Html)
                && (doc.tag_name(n).is_some_and(|t| t.contains('-'))
                    || doc.attr_by_name(n, "is").is_some());
            if is_custom && !is_defined(n) {
                out.insert(n);
            }
            todo.extend(doc.shadow_root(n));
        }
    }
}

thread_local! {
    static UA_SHEETS: RefCell<Option<[Rc<Stylesheet>; 2]>> = const { RefCell::new(None) };
}

/// The built-in sheet and its quirks mode addition, parsed once per thread.
fn ua_sheets() -> [Rc<Stylesheet>; 2] {
    UA_SHEETS.with(|s| {
        s.borrow_mut()
            .get_or_insert_with(|| {
                [concat!(include_str!("mathml.css"), "\n", include_str!("ua.css")), include_str!("ua_quirks.css")].map(|css| {
                    Rc::new(Stylesheet::parse_env(
                        css,
                        Env {
                            base: None,
                            quirks: false,
                            ua: true,
                        },
                    ))
                })
            })
            .clone()
    })
}

/// Computes styles with sheets collected before.
///
/// Large documents are matched on several threads (see
/// [`StyleContext::threads`]); the result does not depend on that.
pub fn compute_styles_with(doc: &Document, cx: &StyleContext, sheets: &SheetSet) -> StyleMap {
    compute_in(doc, cx, sheets, Containers::default(), None).0
}

/// Computes styles with what is known about containers. Also returns what the
/// sheets ask them. `before` is the map that this one replaces, with its
/// animations.
pub(crate) fn compute_in(
    doc: &Document,
    cx: &StyleContext,
    sheets: &SheetSet,
    containers: Containers,
    before: Option<(&Rc<StyleMap>, Box<Animations>)>,
) -> (StyleMap, Questions) {
    let mut map = StyleMap {
        font_faces: Rc::new(sheets.font_faces(cx)),
        counter_styles: counter_styles(cx, sheets, cx.shadow.filter(|_| doc.has_shadow_roots())),
        basis: Basis::new(doc, cx, sheets),
        top: cx.states.map_or(&[][..], |s| s.top_layer()).into(),
        scrollbar_room: room(cx),
        ..Default::default()
    };
    for e in &sheets.entries {
        map.dropped.merge(&e.sheet.dropped);
    }
    let shadow = cx.shadow.filter(|_| doc.has_shadow_roots());
    if let Some(s) = shadow {
        Rc::make_mut(&mut map.font_faces).extend(s.font_faces(cx));
        for e in s.scopes().flat_map(|(_, s)| &s.set.entries) {
            map.dropped.merge(&e.sheet.dropped);
        }
        map.roots = Some(s.roots.clone());
    }
    let Some(root) = doc.document_element() else {
        map.containers = containers;
        map.animations = before.map(|b| b.1);
        return (map, Questions::default());
    };
    let mut tree = Tree::new(doc, cx.states);
    tree.flat = shadow.is_some();
    let mut engine = Engine::new(&tree, cx, sheets, false);
    let mut undefined = HashSet::new();
    if engine.has_defined() {
        find_undefined(doc, cx, doc.root(), &mut undefined);
        tree.undefined = Some(&undefined);
    }
    engine.styler.containers = containers;
    if let Some((old, animations)) = before {
        engine.styler.go_on(old, animations);
    }
    map.index.resize(doc.node_capacity() + 1, NONE);
    map.root = Some(root);
    map.link = engine.styler.hint_cx.link;
    engine.run(&tree, cx, root, &mut map);
    map.styles = take(&mut engine.styler.styles);
    map.styles.shrink_to_fit();
    map.explicit = take(&mut engine.styler.explicit);
    map.explicit_ids = engine.styler.explicit_ids;
    map.animations = take(&mut engine.styler.animations);
    map.sized = take(&mut engine.styler.sized);
    map.has_siblings = engine.styler.has_siblings;
    map.names = take(&mut engine.styler.names);
    map.names.shrink_to_fit();
    map.containers = take(&mut engine.styler.containers);
    map.pseudo.sort_unstable_by_key(|p| p.key());
    map.pseudo.shrink_to_fit();
    if !undefined.is_empty() {
        map.undefined = Some(Box::new(undefined));
    }
    (map, engine.styler.questions)
}

/// The inputs a map was computed from, apart from the document's content. If
/// they change, everything has to be styled again.
#[derive(Default)]
pub(crate) struct Basis {
    /// Weak, so that a map does not keep replaced sheets alive. The addresses
    /// stay taken as long as this exists, so equal means the same sheet.
    /// With a hash of where their layers are.
    sheets: Vec<(Weak<Stylesheet>, u64)>,
    base: Option<Rc<Url>>,
    viewport: (f32, f32),
    /// Hash of the order of all layers and the plain settings.
    settings: u64,
}

impl PartialEq for Basis {
    fn eq(&self, other: &Self) -> bool {
        self.viewport == other.viewport
            && self.settings == other.settings
            && self.base == other.base
            && self.same_layers(other)
    }
}

/// Rules of a sheet that apply now and did not before, or the other way round:
/// those with these conditions.
pub(crate) type News = (Rc<Stylesheet>, Vec<bool>);

impl Basis {
    pub fn new(doc: &Document, cx: &StyleContext, sheets: &SheetSet) -> Self {
        let mut h = Keyed::default();
        sheets.layers.ranks().hash(&mut h);
        for v in [cx.device_pixel_ratio, cx.default_font_size] {
            v.to_bits().hash(&mut h);
        }
        (cx.color_scheme == ColorScheme::Dark).hash(&mut h);
        (cx.media == MediaType::Print).hash(&mut h);
        // Windows seldom move to another one.
        let screen = cx.screen.map(|(w, h)| (w.to_bits(), h.to_bits()));
        screen.hash(&mut h);
        cx.skip_hidden.hash(&mut h);
        cx.reduced_motion.hash(&mut h);
        cx.states.is_some().hash(&mut h);
        (cx.shadow.is_some(), cx.is_defined.is_some()).hash(&mut h);
        doc.quirks_mode().hash(&mut h);
        sheets.registered.hash(&mut h);
        Basis {
            sheets: sheets
                .entries
                .iter()
                .map(|e| {
                    let mut h = Keyed::default();
                    e.layers.hash(&mut h);
                    if e.sheet.has_own_scope() {
                        e.owner.map(NodeId::index).hash(&mut h);
                    }
                    (Rc::downgrade(&e.sheet), h.finish())
                })
                .collect(),
            base: sheets.base.clone(),
            viewport: cx.viewport,
            settings: h.finish(),
        }
    }

    /// How many sheets are the same at the start.
    fn common_start(&self, other: &Self) -> usize {
        let pairs = self.sheets.iter().zip(&other.sheets);
        pairs.take_while(|(a, b)| same_sheet(a, b)).count()
    }

    /// Which rules are different for `new`, which `cx` and `sheets` lead to.
    /// `None` if that is not all, or if it cannot be told; with `changed`, the
    /// document is another one than before, and nobody knows any more what
    /// rules of sheets that are gone did there.
    pub fn news(
        &self,
        new: &Self,
        cx: &StyleContext,
        sheets: &SheetSet,
        changed: bool,
    ) -> Option<Vec<News>> {
        if self.settings != new.settings || self.base != new.base {
            return None;
        }
        let old = StyleContext {
            viewport: self.viewport,
            ..cx.clone()
        };
        let resized = self.viewport != new.viewport;
        let mut inner = cx.shadow.into_iter().flat_map(|s| s.scopes());
        let mut all = sheets
            .sheets()
            .chain(inner.by_ref().flat_map(|(_, s)| s.set.sheets()));
        if resized
            && (sheets.registered.iter().any(Registered::sees_viewport)
                || all.any(|s| s.properties.iter().any(|p| p.1.sees_viewport())))
        {
            return None;
        }
        let flips = |s: &Stylesheet| s.active_conditions(&old) != s.active_conditions(cx);
        let mut inner = cx.shadow.into_iter().flat_map(|s| s.scopes());
        if resized && inner.any(|(_, s)| s.set.entries.iter().any(|e| flips(&e.sheet))) {
            return None;
        }

        let start = self.common_start(new);
        let (a, b) = (&self.sheets[start..], &new.sheets[start..]);
        let pairs = a.iter().rev().zip(b.iter().rev());
        let end = pairs.take_while(|(a, b)| same_sheet(a, b)).count();
        let mut out = Vec::new();
        for (sheet, _) in &a[..a.len() - end] {
            let sheet = sheet.upgrade()?;
            let active = sheet.active_conditions(&old);
            out.push((sheet, active));
        }
        let entries = &sheets.entries;
        for e in &entries[start..entries.len() - end] {
            out.push((e.sheet.clone(), e.sheet.active_conditions(cx)));
        }
        // The answers to `@container` rules have places by number.
        let asks = |n: &News| n.0.rules.iter().any(|r| r.block.query.is_some());
        if out.iter().any(asks) {
            return None;
        }
        let gone = a.len() > end;
        if resized {
            for e in entries[..start]
                .iter()
                .chain(&entries[entries.len() - end..])
            {
                let (was, is) = (
                    e.sheet.active_conditions(&old),
                    e.sheet.active_conditions(cx),
                );
                if was != is {
                    let differ = was.iter().zip(&is).map(|(a, b)| a != b);
                    out.push((e.sheet.clone(), differ.collect()));
                }
            }
        }
        let registers = |n: &News| n.0.properties.iter().any(|p| n.1[p.0 as usize]);
        let parts = |n: &News| {
            let mut all = n.0.rules.iter().flat_map(|r| r.selectors.slice());
            cx.shadow.is_some() && all.any(|s| s.is_part())
        };
        // What these match depends on where the sheet is, or was.
        let own = |n: &News| n.0.has_own_scope();
        // These are part of the styles, but nobody knows of which.
        let tries = |n: &News| n.0.position_tries.iter().any(|p| n.1[p.0 as usize]);
        let hard = gone && changed
            || out
                .iter()
                .any(|n| registers(n) || parts(n) || own(n) || tries(n));
        (!hard).then_some(out)
    }

    pub fn is_resized(&self, new: &Self) -> bool {
        self.viewport != new.viewport
    }

    /// The same sheets in the same layers.
    pub fn same_layers(&self, other: &Self) -> bool {
        self.sheets.len() == other.sheets.len() && self.common_start(other) == self.sheets.len()
    }

    pub fn same_sheets(&self, other: &Self) -> bool {
        let pairs = self.sheets.iter().zip(&other.sheets);
        self.sheets.len() == other.sheets.len() && pairs.into_iter().all(|(a, b)| a.0.ptr_eq(&b.0))
    }

    pub fn bytes(&self) -> usize {
        self.sheets.capacity() * size_of::<(Weak<Stylesheet>, u64)>()
    }
}

fn same_sheet(a: &(Weak<Stylesheet>, u64), b: &(Weak<Stylesheet>, u64)) -> bool {
    a.0.ptr_eq(&b.0) && a.1 == b.1
}

/// Calls `visit` for the elements outside of shadow trees that some of these
/// rules match, or have a pseudo-element that they match.
pub(crate) fn matched_by(
    tree: &Tree,
    cx: &StyleContext,
    sheets: &SheetSet,
    news: &[News],
    root: NodeId,
    mut visit: impl FnMut(NodeId),
) {
    let mut rules = RuleSet::new(tree);
    let mut styler = Styler::new(tree, cx, sheets);
    let mut order = 0;
    for (sheet, active) in news {
        let mut add = |rule: Rule| rules.insert(rule, Some(tree));
        styler.add_rules(
            sheet,
            active,
            None,
            None,
            Origin::Author,
            &|_| 0,
            &mut order,
            &mut add,
        );
    }
    if order == 0 {
        return;
    }
    let doc = tree.doc;
    let (atoms, lists) = (AtomCache::default(), Lists::default());
    let scopes = styler.scopes.clone();
    let mut matcher = Matcher::new(tree, &rules, None, false, scopes, atoms, lists);
    let mut open: Vec<(NodeId, usize)> = Vec::new();
    let mut cur = root;
    loop {
        let found = matcher.find(cur);
        if found.element != 0 || found.pseudo != [0; PSEUDOS] {
            visit(cur);
        }
        if let Some(child) = doc.first_element_child(cur) {
            open.push((cur, matcher.open(cur)));
            cur = child;
            continue;
        }
        loop {
            if cur == root {
                return;
            }
            if let Some(next) = doc.next_element_sibling(cur) {
                cur = next;
                break;
            }
            let Some((up, mark)) = open.pop() else {
                return;
            };
            matcher.close(mark);
            cur = up;
        }
    }
}

// ----- the engine -----

/// The rules of a document with everything needed to apply them.
pub(crate) struct Engine {
    pub rules: RuleSet,
    pub atoms: AtomCache,
    pub lists: Lists,
    /// For restyling only.
    pub deps: Deps,
    /// Which `@media` conditions are met, those of all sheets of the document
    /// one after the other. For restyling only; otherwise there are no rules
    /// that do not apply. The first is always met.
    pub conditions: Vec<bool>,
    pub styler: Styler,
    /// The rules of shadow trees, if the document has any.
    pub shadows: Option<Box<Shadows>>,
    /// Blocks of rules that are gone.
    dead_blocks: usize,
    /// The tree is so deep that `:has()` needs a larger stack.
    pub deep: bool,
}

impl Engine {
    /// With `keep`, also keeps rules that the document cannot match yet, and
    /// works out what they depend on.
    pub fn new(tree: &Tree, cx: &StyleContext, sheets: &SheetSet, keep: bool) -> Self {
        Engine::with(tree, cx, sheets, keep, None)
    }

    /// With `apart`, only the rules for this pseudo-element, as if they were for
    /// `::marker`.
    fn with(
        tree: &Tree,
        cx: &StyleContext,
        sheets: &SheetSet,
        keep: bool,
        apart: Option<PseudoElement>,
    ) -> Self {
        let mut engine = Engine {
            rules: RuleSet::new(tree),
            atoms: AtomCache::default(),
            lists: Lists::default(),
            deps: Deps::default(),
            conditions: vec![true],
            styler: Styler::new(tree, cx, sheets),
            shadows: tree.flat.then(|| Box::new(Shadows::new(tree))),
            dead_blocks: 0,
            deep: false,
        };
        engine.styler.apart = apart;
        let ua = ua_sheets();
        let ranks = sheets.layers.ranks();
        let top = ranks[0];
        let only = (!keep).then_some(tree);
        let mut order = 0;
        {
            let Engine {
                rules,
                styler,
                shadows,
                conditions,
                ..
            } = &mut engine;
            // Where the conditions of the next sheet start.
            let mut next = |sheet: &Stylesheet| {
                keep.then(|| {
                    let start = conditions.len();
                    conditions.extend(sheet.active_conditions(cx));
                    start as u32
                })
            };
            let mut add = |rule: Rule| {
                if let Some(s) = shadows {
                    s.ua.insert(rule.clone(), only);
                }
                rules.insert(rule, only)
            };
            let origin = Origin::UserAgent;
            let at = next(&ua[0]);
            styler.add_sheet(&ua[0], cx, at, None, origin, &|_| top, &mut order, &mut add);
            if tree.quirks() {
                let at = next(&ua[1]);
                styler.add_sheet(&ua[1], cx, at, None, origin, &|_| top, &mut order, &mut add);
            }
            let mut add = |rule: Rule| match shadows {
                // Only shadow trees have parts.
                Some(s) if rule.selector.is_part() => {
                    let fits = !never_matches(&rule.selector, true)
                        && !only.is_some_and(|t| cannot_match(&rule.selector, t));
                    if fits {
                        rules.note(&rule.selector);
                        s.parts.push(rule);
                    }
                    fits
                }
                _ => rules.insert(rule, only),
            };
            for e in &sheets.entries {
                let layer = |l: u32| ranks[e.layers[l as usize] as usize];
                let origin = Origin::Author;
                let at = next(&e.sheet);
                styler.add_sheet(
                    &e.sheet, cx, at, e.owner, origin, &layer, &mut order, &mut add,
                );
            }
        }
        if let (true, Some(scoped)) = (tree.flat, cx.shadow) {
            for (slot, scope) in scoped.scopes() {
                engine.add_scope(tree, cx, slot, scope, only);
            }
            if let Some(s) = &mut engine.shadows {
                s.roots = scoped.roots.clone();
            }
        }
        for p in sheets.registered.iter() {
            engine.styler.register(p);
        }
        engine.styler.register_initial();
        engine.styler.find_keyframes(tree, cx, sheets);
        engine.styler.rule_blocks = engine.styler.blocks.len();
        if engine.has_has() && tree_depth(tree, cx) > MAX_HAS_DEPTH {
            engine.drop_has();
            engine.deep = true;
        }
        if keep {
            let parts = engine.shadows.as_ref().map_or(&[][..], |s| &s.parts);
            let scopes = &engine.styler.scopes;
            engine.deps = Deps::new(&mut engine.rules, parts, scopes);
            if let Some(s) = &mut engine.shadows {
                s.ua_deps = Deps::new(&mut s.ua, &[], &[]);
                let all = s.scopes.iter_mut().flatten();
                all.for_each(|s| s.find_deps(scopes));
            }
        }
        engine
    }

    /// Evaluates the `@media` conditions of the document's sheets again, which
    /// must be the ones it was made with.
    pub fn update_conditions(&mut self, tree: &Tree, cx: &StyleContext, sheets: &SheetSet) {
        let ua = ua_sheets();
        let ua = ua.iter().take(1 + tree.quirks() as usize);
        self.conditions.truncate(1);
        for s in ua.chain(sheets.entries.iter().map(|e| &e.sheet)) {
            self.conditions.extend(s.active_conditions(cx));
        }
    }

    /// Adds the rules of a scope of [`ScopedSheets`].
    fn add_scope(
        &mut self,
        tree: &Tree,
        cx: &StyleContext,
        slot: usize,
        scope: &Scope,
        only: Option<&Tree>,
    ) {
        let Some(shadows) = &mut self.shadows else {
            return;
        };
        let mut rules = ScopeRules::new(tree, scope.serial);
        let ranks = scope.set.layers.ranks();
        let before = self.styler.blocks.len();
        let mut order = 0;
        for e in &scope.set.entries {
            let layer = |l: u32| ranks[e.layers[l as usize] as usize];
            let mut add = |rule: Rule| rules.insert(rule, only);
            let origin = Origin::Author;
            self.styler.add_sheet(
                &e.sheet, cx, None, None, origin, &layer, &mut order, &mut add,
            );
        }
        rules.blocks = self.styler.blocks.len() - before;
        if shadows.scopes.len() <= slot {
            shadows.scopes.resize_with(slot + 1, || None);
        }
        shadows.scopes[slot] = Some(rules);
    }

    /// Takes over the scopes of [`StyleContext::shadow`] after a change to
    /// them. False if everything has to be styled again.
    pub fn update_scopes(&mut self, tree: &Tree, cx: &StyleContext) -> bool {
        let (Some(scoped), Some(shadows)) = (cx.shadow, &mut self.shadows) else {
            return true;
        };
        if std::sync::Arc::ptr_eq(&shadows.roots, &scoped.roots) {
            return true;
        }
        shadows.roots = scoped.roots.clone();
        for (slot, s) in shadows.scopes.iter_mut().enumerate() {
            if s.as_ref()
                .is_some_and(|s| scoped.serial(slot) != Some(s.serial))
            {
                self.dead_blocks += s.take().map_or(0, |s| s.blocks);
            }
        }
        let has = |s: &Self, slot: usize| {
            let scopes = s.shadows.as_ref().map(|s| &s.scopes);
            scopes.is_some_and(|s| s.get(slot).is_some_and(Option::is_some))
        };
        let new: Vec<_> = scoped.scopes().filter(|(i, _)| !has(self, *i)).collect();
        if new.is_empty() {
            return true;
        }
        // Properties are registered for the whole document, and containers
        // have their answers to the queries known so far.
        let registers = |s: &Scope| s.set.entries.iter().any(|e| !e.sheet.properties.is_empty());
        if new.iter().any(|(_, s)| registers(s)) {
            return false;
        }
        let asked = self.styler.questions.count();
        self.styler.forget_attr_blocks();
        for (slot, scope) in new {
            self.add_scope(tree, cx, slot, scope, None);
            if let Some(s) = &mut self.shadows {
                if let Some(rules) = &mut s.scopes[slot] {
                    rules.find_deps(&self.styler.scopes);
                }
                s.caches(&mut self.atoms)[slot + 1] = AtomCache::sparse();
            }
        }
        self.styler.rule_blocks = self.styler.blocks.len();
        self.deep |= self.has_has() && tree_depth(tree, cx) > SAFE_HAS_DEPTH;
        self.styler.containers.is_empty() || self.styler.questions.count() == asked
    }

    /// Whether the scope at this position has `::part()` rules.
    pub fn has_parts(&self, slot: u32) -> bool {
        let scopes = self.shadows.as_ref().map(|s| &s.scopes);
        let scope = scopes.and_then(|s| s.get(slot as usize)?.as_ref());
        scope.is_some_and(|s| !s.parts.is_empty() || !s.own_parts.is_empty())
    }

    /// Whether so many rules are left over that a new engine is better.
    pub fn is_worn(&self) -> bool {
        self.dead_blocks > 1024 + self.styler.rule_blocks / 2
    }

    fn has_has(&self) -> bool {
        let scopes = &self.styler.scopes;
        self.rules.has_has
            || scopes.iter().any(|w| w.uses().0)
            || self.shadows.as_ref().is_some_and(|s| s.has_has())
    }

    pub fn has_defined(&self) -> bool {
        let scopes = &self.styler.scopes;
        self.rules.has_defined
            || scopes.iter().any(|w| w.uses().1)
            || self.shadows.as_ref().is_some_and(|s| s.has_defined())
    }

    fn drop_has(&mut self) {
        self.rules.drop_has();
        within::drop_has(&mut self.styler.scopes);
        if let Some(s) = &mut self.shadows {
            s.drop_has();
        }
    }

    /// An engine that goes on from the styles of a map.
    pub fn resume(tree: &Tree, cx: &StyleContext, sheets: &SheetSet, map: &mut StyleMap) -> Self {
        let mut engine = Engine::new(tree, cx, sheets, true);
        engine.deep |= !Plan::new(0, 1, engine.has_has(), || tree_depth(tree, cx)).is_direct();
        let animations = map.animations.as_deref();
        engine.styler.adopt(&mut map.styles, animations);
        engine.styler.live_styles = map.styles.len();
        if let Some(root) = map.root.and_then(|r| map.style_index(r)) {
            engine.styler.root_font_size = map.styles[root as usize].text.font_size;
            engine.styler.root_line = crate::cascade::line(&map.styles[root as usize]);
        }
        if let Some(root) = map.root.filter(|_| tree.quirks()) {
            let bodies = tree.doc.children(root);
            let last = bodies
                .filter(|n| tree.doc.tag(*n) == Some(lean_dom::atoms::BODY))
                .last();
            let style = last.and_then(|b| map.get(b));
            engine.styler.body_color = style.map(|s| s.text.color);
        }
        engine
    }

    /// Styles the whole document.
    fn run(&mut self, tree: &Tree, cx: &StyleContext, root: NodeId, map: &mut StyleMap) {
        let doc = tree.doc;
        let link = self.styler.hint_cx.link.is_some();
        let plan = Plan::new(doc.node_count(), cx.threads, self.has_has(), || {
            tree_depth(tree, cx)
        });
        let mut done = None;
        if !plan.is_direct() {
            let shadows = self.shadows.as_deref();
            done = match_all(
                tree,
                &self.rules,
                shadows,
                link,
                &self.styler.scopes,
                root,
                plan,
                &mut self.lists,
            );
            if done.is_none() {
                self.drop_has();
            }
        }
        let Engine {
            rules,
            atoms,
            lists,
            styler,
            shadows,
            ..
        } = self;
        match done {
            Some(done) => styler.visit_all(tree, root, cx.skip_hidden, &mut (&done, &*lists), map),
            None => {
                let shadows = shadows.as_deref();
                let (atoms, lists) = (take(atoms), take(lists));
                let scopes = styler.scopes.clone();
                let mut m = Matcher::new(tree, rules, shadows, link, scopes, atoms, lists);
                styler.visit_all(tree, root, cx.skip_hidden, &mut m, map);
            }
        }
    }

    pub fn bytes(&self) -> usize {
        self.rules.bytes()
            + self.atoms.bytes()
            + self.lists.bytes()
            + self.deps.bytes()
            + self.conditions.capacity()
            + self.shadows.as_ref().map_or(0, |s| s.bytes())
            + self.styler.bytes()
    }
}

/// Where [`Styler::visit_all`] gets matches from.
trait Source {
    fn open(&mut self, id: NodeId) -> usize;
    fn close(&mut self, mark: usize);
    fn find(&mut self, id: NodeId) -> Found;
    fn lists(&self) -> &Lists;
}

impl Source for Matcher<'_> {
    fn open(&mut self, id: NodeId) -> usize {
        Matcher::open(self, id)
    }
    fn close(&mut self, mark: usize) {
        Matcher::close(self, mark)
    }
    fn find(&mut self, id: NodeId) -> Found {
        Matcher::find(self, id)
    }
    fn lists(&self) -> &Lists {
        &self.lists
    }
}

impl Source for (&Matched, &Lists) {
    fn open(&mut self, _: NodeId) -> usize {
        0
    }
    fn close(&mut self, _: usize) {}
    fn find(&mut self, id: NodeId) -> Found {
        self.0.get(id)
    }
    fn lists(&self) -> &Lists {
        self.1
    }
}

// ----- sharing -----

/// Finds an equal value that already exists. The last answer is kept, because
/// groups that nothing was set in come again and again.
struct Pool<T> {
    slots: Slots,
    items: Vec<Rc<T>>,
    last: Option<Rc<T>>,
}

impl<T> Default for Pool<T> {
    fn default() -> Self {
        Pool {
            slots: Slots::default(),
            items: Vec::new(),
            last: None,
        }
    }
}

impl<T: Field + PartialEq> Pool<T> {
    fn intern(&mut self, rc: Rc<T>) -> Rc<T> {
        if self.last.as_ref().is_some_and(|last| Rc::ptr_eq(last, &rc)) {
            return rc;
        }
        let rc = self.find(rc);
        self.last = Some(rc.clone());
        rc
    }

    fn find(&mut self, rc: Rc<T>) -> Rc<T> {
        let mut h = Keyed::default();
        rc.feed(&mut h);
        let (h, items) = (h.finish(), &mut self.items);
        let same = |n: u32| {
            let old = &items[n as usize];
            Rc::ptr_eq(old, &rc) || **old == *rc
        };
        if let Some(n) = self.slots.find(h, same) {
            return items[n as usize].clone();
        }
        self.slots.insert(h, items.len() as u32);
        items.push(rc.clone());
        rc
    }

    fn bytes(&self) -> usize {
        self.slots.bytes() + self.items.capacity() * 8
    }
}

#[derive(Default)]
struct Pools {
    text: Pool<TextStyle>,
    fine: Pool<FineStyle>,
    layout: Pool<BoxStyle>,
    visual: Pool<VisualStyle>,
    rare: Pool<RareStyle>,
    custom: Pool<CustomProperties>,
    /// The numbers of the styles by the addresses of their groups.
    styles: Slots,
}

/// A hash of the addresses of a style's groups.
fn hash_groups(groups: &[usize; 5]) -> u64 {
    let mut h = Mix::default();
    groups.iter().for_each(|g| h.write_usize(*g));
    h.finish()
}

impl Pools {
    fn intern_text(&mut self, mut text: Rc<TextStyle>) -> Rc<TextStyle> {
        // Texts that differ often have the same rare properties.
        if let Some(own) = &text.fine {
            let one = self.fine.intern(own.clone());
            if !Rc::ptr_eq(&one, own) {
                Rc::make_mut(&mut text).fine = Some(one);
            }
        }
        self.text.intern(text)
    }

    fn intern(&mut self, s: ComputedStyle) -> (ComputedStyle, [usize; 5]) {
        let s = ComputedStyle {
            text: self.intern_text(s.text),
            layout: self.layout.intern(s.layout),
            visual: self.visual.intern(s.visual),
            rare: self.rare.intern(s.rare),
            custom: s.custom.map(|c| self.custom.intern(c)),
        };
        let key = groups(&s);
        (s, key)
    }

    /// Like `intern` for one whose other groups are in the pools already.
    fn intern_inherited(&mut self, s: ComputedStyle) -> (ComputedStyle, [usize; 5]) {
        let s = ComputedStyle {
            text: self.intern_text(s.text),
            custom: s.custom.map(|c| self.custom.intern(c)),
            ..s
        };
        let key = groups(&s);
        (s, key)
    }
}

/// The addresses of a style's groups.
pub(crate) fn groups(s: &ComputedStyle) -> [usize; 5] {
    [
        Rc::as_ptr(&s.text) as usize,
        Rc::as_ptr(&s.layout) as usize,
        Rc::as_ptr(&s.visual) as usize,
        Rc::as_ptr(&s.rare) as usize,
        s.custom.as_ref().map_or(0, |c| Rc::as_ptr(c) as usize),
    ]
}

/// The styles of an element and its pseudo-elements, by index.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Styled {
    pub element: u32,
    /// `::before`, `::after`, `::marker`, `::backdrop`, `::first-letter` and
    /// `::first-line`, or `NONE`.
    pub pseudo: [u32; PSEUDOS],
}

/// Parent style, list, hint block and inline block.
pub(crate) type ResultKey = [u32; 4];
/// Set in the list number for pseudo-elements.
const PSEUDO: u32 = 1 << 31;
/// Set in the number of the inline block if it is one in
/// [`Styler::attributes`] instead.
const WITH_ATTRIBUTES: u32 = 1 << 31;

/// The attributes that `attr()` in some blocks asks for.
#[derive(Clone)]
enum Asks {
    Nothing,
    Some(Rc<[Rc<str>]>),
    /// Which ones shows only when the values are computed.
    Any,
}

/// Custom properties by the address of the inherited ones and those of the
/// declarations. Keeps what is inherited, and the names that were looked at.
type VariablesCache = FastMap<
    Box<[usize]>,
    (
        Option<Rc<CustomProperties>>,
        Option<Rc<CustomProperties>>,
        Names,
    ),
>;

/// Turns matched blocks into shared styles.
pub(crate) struct Styler {
    /// With their origin and layer.
    pub blocks: Vec<(Origin, u32, Rc<Block>)>,
    /// The `@scope` rules that rules refer to.
    pub scopes: Scopes,
    /// `blocks` beyond this come from attributes and may be dropped.
    pub rule_blocks: usize,
    /// The only pseudo-element that rules are for, see [`Engine::with`].
    apart: Option<PseudoElement>,
    inline: PageMap<Box<str>, u32>,
    /// Inline blocks, each with some attributes of the elements that have it.
    attributes: Vec<(u32, Rc<Attributes>)>,
    /// Their positions, by all that is in them.
    attribute_sets: PageMap<Box<str>, u32>,
    /// By match list and inline block.
    asks: FastMap<(u32, u32), (Asks, bool)>,
    /// There is an `attr()` in some block.
    has_attr: bool,
    /// There may be a `sibling-index()` or `sibling-count()` in one of them,
    /// or in an animation.
    pub has_siblings: bool,
    /// The place of the element that was asked for last in a parent, and how
    /// many there are. Empty between two updates.
    pub places: HashMap<NodeId, (NodeId, u32, u32)>,
    hints: PageMap<Box<str>, u32>,
    pub hint_cx: HintContext,
    pub attr_env: Rc<Env>,
    /// The style and the set of what is asked of containers.
    results: FastMap<ResultKey, (u32, u32)>,
    pub variables: RefCell<VariablesCache>,
    /// The texts that custom properties keep.
    pub kept: Kept,
    /// The styles of containers, by those without a size and scopes.
    entered: FastMap<(u32, u16), u32>,
    /// What [`Styler::shift`] made, by the style before and the parent's
    /// styles; for one restyle.
    pub shifted: FastMap<(u32, u32, u32), u32>,
    /// Entries charged to fallback copies during this restyle.
    pub shift_entries: usize,
    pub containers: Containers,
    pub questions: Questions,
    cache_bytes: usize,
    pub initial: ComputedStyle,
    pub root_font_size: f32,
    /// The height of a line of the root element.
    pub root_line: f32,
    quirks: bool,
    /// In quirks mode the color of `body`, which tables start with.
    pub body_color: Option<Rgba>,
    pub viewport: (f32, f32),
    pub pixel_ratio: f32,
    pub dark: bool,
    print: bool,
    reduced_motion: bool,
    pub styles: Vec<Rc<ComputedStyle>>,
    pub explicit: Bits,
    /// As in [`StyleMap`].
    pub explicit_ids: IdSet,
    /// As in [`StyleMap`].
    pub sized: Bits,
    /// As in [`StyleMap`].
    pub names: NamesUsed,
    /// The `@property` rules by name.
    pub registry: Registry,
    pools: Pools,
    key: String,
    /// See [`StyleContext::now`].
    pub clock: Option<f64>,
    /// See [`StyleContext::between_frames`].
    pub between_frames: bool,
    pub animations: Option<Box<Animations>>,
    /// During a full run, what the map was before.
    pub before: Option<Box<Before>>,
    /// The `@keyframes` rules by name.
    pub keyframes: PageMap<Rc<str>, Rc<Keyframes>>,
    /// The `@position-try` rules by name.
    pub position_tries: PageMap<Rc<str>, Rc<PositionTry>>,
    /// There are rules in `@starting-style`.
    pub has_starting: bool,
    /// Some style has properties for animations or transitions.
    pub has_motion: bool,
    /// Changes when the numbers in a [`ResultKey`] mean something else.
    pub epoch: u64,
    /// How many styles were in use when that was last counted.
    pub live_styles: usize,
}

impl Styler {
    fn new(tree: &Tree, cx: &StyleContext, sheets: &SheetSet) -> Self {
        let mut initial = ComputedStyle::default();
        let size = crate::parse::finite(cx.default_font_size).max(1.0);
        initial.set(&Value::FontSize(size));
        let attr_env = Rc::new(Env {
            base: sheets.base.clone(),
            quirks: tree.quirks(),
            ua: false,
        });
        let mut pools = Pools::default();
        let initial = pools.intern(initial).0;
        Styler {
            blocks: Vec::new(),
            scopes: Scopes::default(),
            rule_blocks: 0,
            apart: None,
            inline: PageMap::default(),
            attributes: Vec::new(),
            attribute_sets: PageMap::default(),
            asks: FastMap::default(),
            has_attr: false,
            has_siblings: false,
            places: HashMap::new(),
            hints: PageMap::default(),
            hint_cx: HintContext::new(tree.doc, attr_env.clone()),
            attr_env,
            results: FastMap::default(),
            variables: RefCell::default(),
            kept: Kept::default(),
            entered: FastMap::default(),
            shift_entries: 0,
            shifted: FastMap::default(),
            containers: Containers::default(),
            questions: Questions::default(),
            cache_bytes: 0,
            initial,
            root_font_size: size,
            root_line: size * 1.2,
            quirks: tree.quirks(),
            body_color: None,
            viewport: cx.viewport,
            pixel_ratio: match cx.device_pixel_ratio {
                r if r.is_finite() && r > 0.0 => r,
                _ => 1.0,
            },
            dark: cx.color_scheme == ColorScheme::Dark,
            print: cx.media == MediaType::Print,
            reduced_motion: cx.reduced_motion,
            styles: Vec::new(),
            explicit: Bits::default(),
            explicit_ids: IdSet::default(),
            sized: Bits::default(),
            names: NamesUsed::default(),
            registry: Registry::with_geometry(),
            pools,
            key: String::new(),
            clock: cx.now.filter(|t| t.is_finite()),
            between_frames: cx.between_frames,
            animations: None,
            before: None,
            keyframes: PageMap::default(),
            position_tries: PageMap::default(),
            has_starting: false,
            has_motion: false,
            epoch: 0,
            live_styles: 0,
        }
    }

    /// Adds what is in a sheet. `add` takes the rules and tells which can
    /// match. With `conditions`, also those that do not apply now; their
    /// conditions have numbers from there on. The sheet is in `owner`.
    #[allow(clippy::too_many_arguments)]
    fn add_sheet(
        &mut self,
        sheet: &Stylesheet,
        cx: &StyleContext,
        conditions: Option<u32>,
        owner: Option<NodeId>,
        origin: Origin,
        layer: &dyn Fn(u32) -> u32,
        order: &mut u32,
        add: &mut dyn FnMut(Rule) -> bool,
    ) {
        let active = sheet.active_conditions(cx);
        for (condition, p) in &sheet.properties {
            if active[*condition as usize] {
                self.register(p);
            }
        }
        // Also those that are not active, so that the numbers stay the same.
        for q in sheet.rules.iter().filter_map(|r| r.block.query.as_ref()) {
            self.questions.add(q);
        }
        self.add_rules(sheet, &active, conditions, owner, origin, layer, order, add);
    }

    /// Adds the rules with an active condition, or all.
    #[allow(clippy::too_many_arguments)]
    fn add_rules(
        &mut self,
        sheet: &Stylesheet,
        active: &[bool],
        conditions: Option<u32>,
        owner: Option<NodeId>,
        origin: Origin,
        layer: &dyn Fn(u32) -> u32,
        order: &mut u32,
        add: &mut dyn FnMut(Rule) -> bool,
    ) {
        let mode = match self.quirks {
            true => selectors::context::QuirksMode::Quirks,
            false => selectors::context::QuirksMode::NoQuirks,
        };
        let scopes = within::add(&mut self.scopes, &sheet.scopes, owner);
        for rule in &sheet.rules {
            let condition = match conditions {
                Some(start) if rule.condition != 0 => start + rule.condition,
                None if !active[rule.condition as usize] => continue,
                _ => 0,
            };
            *order += 1;
            let layer = layer(rule.layer as u32);
            let block = self.blocks.len() as u32;
            let mut used = false;
            for selector in rule.selectors.slice() {
                let pseudo = match (selector.pseudo_element(), self.apart.as_ref()) {
                    (Some(p), Some(apart)) if p.applies(apart) => Some(PseudoElement::Other),
                    (_, Some(_)) => continue,
                    (Some(p), None) if !p.is_kept() => continue,
                    (p, None) => p.cloned(),
                };
                used |= add(Rule {
                    selector: selector.clone(),
                    hashes: AncestorHashes::new(selector, mode),
                    pseudo,
                    condition,
                    needs: crate::rules::needs(selector),
                    by_root: rule.scope != 0 && crate::selector::asks_for_scope(selector),
                    scope: match rule.scope {
                        0 => 0,
                        s => scopes + s as u32,
                    },
                    rank: Rank::new(
                        origin,
                        layer,
                        host_context_specificity(selector),
                        *order,
                        block,
                    ),
                });
            }
            if used {
                self.has_starting |= rule.block.starting;
                self.has_attr |= rule.block.attr;
                self.note_siblings(rule.block.siblings);
                self.blocks.push((origin, layer, rule.block.clone()));
            }
        }
    }

    /// Finds the `@keyframes` and `@position-try` rules; the last one with a
    /// name counts.
    pub fn find_keyframes(&mut self, tree: &Tree, cx: &StyleContext, sheets: &SheetSet) {
        self.keyframes.clear();
        let mut add = |all: Vec<Rc<Keyframes>>| {
            let all = all.into_iter().map(|k| (k.name.clone(), k));
            self.keyframes.extend(all);
        };
        add(sheets.keyframes(cx));
        if let (true, Some(scoped)) = (tree.flat, cx.shadow) {
            add(scoped.keyframes(cx));
        }
        self.position_tries.clear();
        let mut add = |all: Vec<Rc<PositionTry>>| {
            let all = all.into_iter().map(|t| (t.name.clone(), t));
            self.position_tries.extend(all);
        };
        add(sheets.position_tries(cx));
        if let (true, Some(scoped)) = (tree.flat, cx.shadow) {
            add(scoped.position_tries(cx));
        }
    }

    /// Whether something is so in what media queries are about.
    pub fn is_met(&self, question: impl FnOnce(&StyleContext) -> bool) -> bool {
        let (width, height) = self.viewport;
        let mut cx = StyleContext::new(width, height);
        cx.device_pixel_ratio = self.pixel_ratio;
        cx.reduced_motion = self.reduced_motion;
        if self.dark {
            cx.color_scheme = ColorScheme::Dark;
        }
        if self.print {
            cx.media = MediaType::Print;
        }
        question(&cx)
    }

    /// Drops the blocks of attributes, so that rules can be added.
    fn forget_attr_blocks(&mut self) {
        self.results = FastMap::default();
        self.epoch += 1;
        self.variables = RefCell::default();
        self.inline = PageMap::default();
        self.attributes = Vec::new();
        self.attribute_sets = PageMap::default();
        self.asks = FastMap::default();
        self.hints = PageMap::default();
        self.blocks.truncate(self.rule_blocks);
        self.cache_bytes = 0;
    }

    fn register(&mut self, rule: &Registered) {
        let style = &self.initial.text;
        let cx = crate::parse::Cx {
            viewport: self.viewport,
            container: self.viewport,
            dark: self.dark,
            ..crate::parse::Cx::probe(&self.attr_env, style)
        };
        self.registry.insert(rule.clone(), &cx);
    }

    /// Gives the initial style the initial values of registered properties.
    fn register_initial(&mut self) {
        if let Some(custom) = CustomProperties::initial(&self.registry) {
            let mut initial = self.initial.clone();
            initial.custom = Some(custom);
            self.initial = self.pools.intern(initial).0;
        }
    }

    /// Fills the pools with existing styles, which keep their positions, and
    /// forgets everything that refers to others.
    pub fn adopt(&mut self, styles: &mut [Rc<ComputedStyle>], animations: Option<&Animations>) {
        self.epoch += 1;
        self.results.clear();
        self.variables.get_mut().clear();
        self.entered.clear();
        self.pools = Pools::default();
        for i in 0..styles.len() {
            self.has_motion |= styles[i].rare.motion.is_some();
            // Those that change in place stay apart.
            if animations.is_some_and(|a| a.is_owned(i as u32)) {
                continue;
            }
            let (shared, key) = self.pools.intern((*styles[i]).clone());
            if key != groups(&styles[i]) {
                styles[i] = Rc::new(shared);
            }
            let h = hash_groups(&key);
            let same = |n: u32| groups(&styles[n as usize]) == key;
            if self.pools.styles.find(h, same).is_none() {
                self.pools.styles.insert(h, i as u32);
            }
        }
        self.initial = self.pools.intern(self.initial.clone()).0;
    }

    fn visit_all(
        &mut self,
        tree: &Tree,
        root: NodeId,
        skip_hidden: bool,
        source: &mut impl Source,
        map: &mut StyleMap,
    ) {
        let doc = tree.doc;
        if tree.flat {
            let kids = |n| doc.flat_children(n).filter(|n| doc.is_element(*n));
            match self.clock {
                None => self.visit::<false, _>(tree, root, skip_hidden, source, map, kids),
                Some(_) => self.visit::<true, _>(tree, root, skip_hidden, source, map, kids),
            }
        } else {
            // The next one is looked up when it is its turn. After the last,
            // nobody asks again: it would start over.
            let kids = |n| {
                let mut last = None;
                std::iter::from_fn(move || {
                    last = match last {
                        None => doc.first_element_child(n),
                        Some(n) => doc.next_element_sibling(n),
                    };
                    last
                })
            };
            match self.clock {
                None => self.visit::<false, _>(tree, root, skip_hidden, source, map, kids),
                Some(_) => self.visit::<true, _>(tree, root, skip_hidden, source, map, kids),
            }
        }
    }

    /// Visits the tree in document order with an explicit stack.
    fn visit<const MOVES: bool, K: Iterator<Item = NodeId>>(
        &mut self,
        tree: &Tree,
        root: NodeId,
        skip_hidden: bool,
        source: &mut impl Source,
        map: &mut StyleMap,
        kids: impl Fn(NodeId) -> K,
    ) {
        let doc = tree.doc;
        // What is left of the children of open elements, the styles of those
        // and marks in the source.
        let mut open: Vec<(K, u32, usize)> = Vec::new();
        // Whether each of them is hidden, before and now, for transitions.
        let mut hidden: Vec<(bool, bool)> = Vec::new();
        let mut cur = root;
        loop {
            self.trim_caches(CACHE_BUDGET);
            let found = source.find(cur);
            let parent = open.last().map(|o| o.1);
            let mut was = Was::NOTHING;
            if MOVES {
                was = self.was(cur, hidden.last().copied());
            }
            let s = self.element::<MOVES>(doc, cur, parent, &found, source.lists(), &was);
            map.index[cur.index()] = s.element;
            map.elements += 1;
            if s.pseudo != [NONE; PSEUDOS] {
                let entries = PseudoStyles::of(cur, s.pseudo);
                map.pseudo
                    .extend(entries.into_iter().filter(|p| !p.is_empty()));
            }

            if !(skip_hidden && self.is_hidden(s.element)) {
                let mut kids = kids(cur);
                if let Some(child) = kids.next() {
                    if MOVES {
                        let own = self.is_hidden(s.element);
                        hidden.push((was.hidden.0, was.hidden.1 || own));
                    }
                    open.push((kids, s.element, source.open(cur)));
                    cur = child;
                    continue;
                }
            }
            loop {
                let Some((kids, _, mark)) = open.last_mut() else {
                    return;
                };
                if let Some(next) = kids.next() {
                    cur = next;
                    break;
                }
                source.close(*mark);
                open.pop();
                if MOVES {
                    hidden.pop();
                }
            }
        }
    }

    /// What an element was like in the map before. `around` is whether its
    /// parent is hidden, before and now; the result has the element's own
    /// state from before in it.
    fn was(&self, id: NodeId, around: Option<(bool, bool)>) -> Was {
        let mut was = Was {
            hidden: around.unwrap_or_default(),
            ..Was::NOTHING
        };
        if let Some(b) = &self.before {
            was.styles = Styled {
                element: b.map.style_index(id).unwrap_or(NONE),
                pseudo: b.map.pseudos(id),
            };
        }
        was
    }

    /// The position of the match list in a key.
    pub fn list_of(&self, key: ResultKey) -> usize {
        (key[1] & !PSEUDO) as usize
    }

    /// For when the numbers of match lists change.
    pub fn forget_results(&mut self) {
        self.results = FastMap::default();
        self.asks = FastMap::default();
        self.epoch += 1;
    }

    pub fn is_hidden(&self, style: u32) -> bool {
        self.styles[style as usize].layout.display == Display::None
    }

    pub fn trim_caches(&mut self, budget: usize) {
        if self.cache_bytes > budget {
            self.forget_attr_blocks();
        }
    }

    /// The styles for an element with these matches.
    pub fn element<const MOVES: bool>(
        &mut self,
        doc: &Document,
        id: NodeId,
        parent: Option<u32>,
        found: &Found,
        lists: &Lists,
        was: &Was,
    ) -> Styled {
        let (mut hint, mut inline) = (NONE, NONE);
        if found.attrs {
            hint = self.hint_block(doc, id);
            inline = self.inline_block(doc, id);
        }
        let parent = parent.unwrap_or(NONE);
        if self.has_attr || self.has_siblings {
            inline = self.ask_attributes(doc, id, inline, Some((found.element, lists)));
        }
        let key = [parent, found.element, hint, inline];
        let (mut element, asked) = self.style(key, lists);
        let mut inside = None;
        if !self.containers.is_empty() {
            if let Some(size) = self.containers.size(id) {
                element = self.enter(id, parent == NONE, element, size);
                inside = Some(size);
            }
        }
        // Without a clock nothing moves, nor on pages that do not ask for it.
        if MOVES && (self.has_motion || self.animations.is_some()) {
            if let Some(a) = &mut self.animations {
                a.note_parent(parent);
            }
            if self.may_move(id, 0, parent, element) {
                element = self.animated(doc, id, 0, key, element, inside, *was, lists);
            }
        }
        if parent == NONE {
            // Its pseudo-elements refer to it, too.
            self.root_font_size = self.styles[element as usize].text.font_size;
            self.root_line = crate::cascade::line(&self.styles[element as usize]);
        }
        if self.quirks && doc.tag(id) == Some(lean_dom::atoms::BODY) {
            let root = doc.document_element();
            if root.is_some() && doc.parent(id) == root {
                self.body_color = Some(self.styles[element as usize].text.color);
            }
        }
        if found.pseudo == [0; PSEUDOS] {
            self.containers.user(id, asked, [0; PSEUDOS]);
            return Styled {
                element,
                pseudo: [NONE; PSEUDOS],
            };
        }
        // Also of those without a box, which may get one from a container query.
        let mut inside = [0; PSEUDOS];
        let is_control = crate::selector::is_text_control(doc, id);
        let mut pseudo = |which: usize| {
            let list = found.pseudo[which];
            if list == 0 {
                return NONE;
            }
            let own = &self.styles[element as usize].layout;
            let is_there = match which {
                2 => own.display == Display::ListItem || is_control,
                3 => own.overlay,
                _ => true,
            };
            if !is_there {
                return NONE;
            }
            let own = match self.has_attr || self.has_siblings {
                true => self.ask_attributes(doc, id, NONE, Some((list, lists))),
                false => NONE,
            };
            let key = [element, list | PSEUDO, NONE, own];
            let (mut i, asked) = self.style(key, lists);
            inside[which] = asked;
            self.names.copy(element, i);
            if which == 4 {
                i = self.letter(i);
            }
            if which < 6 && MOVES && (self.has_motion || self.animations.is_some()) {
                if let Some(a) = &mut self.animations {
                    a.note_parent(element);
                }
                if self.may_move(id, which + 1, element, i) {
                    let mut was = *was;
                    was.hidden.1 |= self.is_hidden(element);
                    i = self.animated(doc, id, which + 1, key, i, None, was, lists);
                }
            }
            match self.styles[i as usize].rare.content {
                Content::Items(_) => i,
                _ if which >= 2 => i,
                _ => NONE,
            }
        };
        let pseudo = std::array::from_fn(&mut pseudo);
        self.containers.user(id, asked, inside);
        Styled { element, pseudo }
    }

    /// The style of a `::first-letter`: it is part of a line or floats. What is for boxes
    /// among others, as the items of a flex container are, does not apply to it.
    fn letter(&mut self, style: u32) -> u32 {
        let key = [style, NONE, NONE, NONE];
        if let Some(&(i, _)) = self.results.get(&key) {
            return i;
        }
        let own = self.styles[style as usize].clone();
        let mut with = (*own).clone();
        with.set(&Value::Display(match own.layout.float {
            Float::None => Display::Inline,
            _ => Display::Block,
        }));
        with.set(&Value::Position(Position::Static));
        for id in [
            PropertyId::Order,
            PropertyId::FlexGrow,
            PropertyId::FlexShrink,
            PropertyId::FlexBasis,
            PropertyId::AlignSelf,
            PropertyId::JustifySelf,
            PropertyId::Transform,
        ] {
            with.copy(id, &self.initial);
        }
        let i = match with == *own {
            true => style,
            false => self.add_like(style, with),
        };
        self.results.insert(key, (i, 0));
        i
    }

    fn hint_block(&mut self, doc: &Document, id: NodeId) -> u32 {
        let mut key = take(&mut self.key);
        let mut block = NONE;
        if hint_key(self.hint_cx.link.is_some(), doc, id, &mut key) {
            block = match self.hints.get(key.as_str()) {
                Some(&b) => b,
                None => {
                    let block = self.hint_cx.build(doc, id);
                    let b = self.add_attr_block(Origin::Hint, block, key.len());
                    self.hints.insert(key.as_str().into(), b);
                    b
                }
            };
        }
        self.key = key;
        block
    }

    fn inline_block(&mut self, doc: &Document, id: NodeId) -> u32 {
        let Some(text) = doc.attr(id, lean_dom::atoms::STYLE) else {
            return NONE;
        };
        if let Some(&b) = self.inline.get(text) {
            return b;
        }
        let block = parse_style_attribute(text, &self.attr_env);
        self.has_attr |= block.attr;
        self.note_siblings(block.siblings);
        let b = self.add_attr_block(Origin::Inline, block, text.len());
        self.inline.insert(text.into(), b);
        b
    }

    /// The inline block for a key, with the attributes that the blocks of a
    /// match list or it ask for, or without a list with all. Elements that
    /// have the same ones share it, and with it their styles.
    pub fn ask_attributes(
        &mut self,
        doc: &Document,
        id: NodeId,
        inline: u32,
        list: Option<(u32, &Lists)>,
    ) -> u32 {
        let inline = self.with_attributes(inline).0;
        let (mut asks, place) = match list {
            None => (Asks::Any, self.has_siblings),
            Some((list, lists)) => match self.asks.get(&(list, inline)) {
                Some(known) => known.clone(),
                None => {
                    let asks = self.asks_of(&lists.lists[list as usize], inline);
                    self.asks.insert((list, inline), asks.clone());
                    asks
                }
            },
        };
        let html = doc.is_html_document() && doc.is_html_element(id);
        if let Asks::Some(names) = &asks {
            // One can ask for others itself.
            let value = |n: &Rc<str>| match html {
                true => doc.attr_by_name(id, &n.to_ascii_lowercase()),
                false => doc.attr_by_name(id, n),
            };
            if names.iter().filter_map(value).any(has_attr) {
                asks = Asks::Any;
            }
        }
        let mut values: Vec<(Rc<str>, Option<Rc<str>>)> = Vec::new();
        match asks {
            Asks::Nothing if !place => return inline,
            Asks::Nothing => {}
            Asks::Some(names) => values.extend(names.iter().map(|n| {
                let name = match html {
                    true => n.to_ascii_lowercase().into(),
                    false => n.clone(),
                };
                let value = doc.attr_by_name(id, &name).map(Rc::from);
                (name, value)
            })),
            Asks::Any => {
                let own = doc.attrs(id).filter(|a| a.namespace == Namespace::None);
                values.extend(own.map(|a| (doc.atom_str(a.name).into(), Some(a.value.into()))));
            }
        }
        let place = place.then(|| self.place(doc, id));
        let mut key = format!("{inline} {html} {place:?}");
        for (name, value) in &values {
            let _ = match value {
                Some(v) => write!(key, " {} {} {name}{v}", name.len(), v.len()),
                None => write!(key, " {} - {name}", name.len()),
            };
        }
        if let Some(&known) = self.attribute_sets.get(key.as_str()) {
            return known | WITH_ATTRIBUTES;
        }
        self.cache_bytes += 128 + 2 * key.len();
        let number = self.attributes.len() as u32;
        self.attribute_sets.insert(key.into(), number);
        let set = Rc::new(Attributes::new(html, values, place));
        self.attributes.push((inline, set));
        number | WITH_ATTRIBUTES
    }

    /// What the last number in a key stands for.
    pub fn with_attributes(&self, inline: u32) -> (u32, Option<&Rc<Attributes>>) {
        if inline == NONE || inline & WITH_ATTRIBUTES == 0 {
            return (inline, None);
        }
        let (block, set) = &self.attributes[(inline & !WITH_ATTRIBUTES) as usize];
        (*block, Some(set))
    }

    /// Blocks with or without a question for the place among the siblings
    /// were added.
    pub fn note_siblings(&mut self, asks: bool) {
        if asks && !self.has_siblings {
            self.has_siblings = true;
            self.asks = FastMap::default();
        }
    }

    /// The place of an element among its siblings and how many there are.
    fn place(&mut self, doc: &Document, id: NodeId) -> (u32, u32) {
        let Some(parent) = doc.parent(id) else {
            return (1, 1);
        };
        let known = self.places.get(&parent).copied();
        let (mut cur, mut steps) = (id, 0);
        let index = loop {
            if let Some((_, index, _)) = known.filter(|k| k.0 == cur) {
                break index + steps;
            }
            steps += 1;
            match doc.prev_element_sibling(cur) {
                Some(n) => cur = n,
                None => break steps,
            }
        };
        let all = known.map_or_else(
            || doc.children(parent).filter(|n| doc.is_element(*n)).count() as u32,
            |k| k.2,
        );
        self.places.insert(parent, (id, index, all));
        (index, all)
    }

    /// Also whether the place among the siblings matters. A `var()` may lead
    /// to it.
    fn asks_of(&self, list: &[u32], inline: u32) -> (Asks, bool) {
        let mut names = Vec::new();
        let blocks = list.iter().chain([&inline]);
        let mut blocks = blocks.filter_map(|i| self.blocks.get(*i as usize));
        let place = self.has_siblings
            && blocks.any(|b| b.2.siblings || b.2.replaced().any(|t| t.contains("var(")));
        for i in list.iter().chain([&inline]) {
            // The list has marks in it, too.
            let Some((_, _, block)) = self.blocks.get(*i as usize).filter(|b| b.2.attr) else {
                continue;
            };
            if !block.replaced().all(|t| names_in(t, &mut names)) {
                return (Asks::Any, place);
            }
        }
        names.sort_unstable();
        names.dedup();
        match names.is_empty() {
            true => (Asks::Nothing, place),
            false => (Asks::Some(names.into()), place),
        }
    }

    fn add_attr_block(&mut self, origin: Origin, block: Block, key: usize) -> u32 {
        let decls = block.normal().len() + block.important().len();
        self.cache_bytes += 64 + key + decls * size_of::<Decl>();
        if block.is_empty() {
            return NONE;
        }
        self.blocks.push((origin, NONE, Rc::new(block)));
        self.blocks.len() as u32 - 1
    }

    /// The style for a parent style and matched blocks, and the set of what is
    /// asked of containers.
    pub fn style(&mut self, key: ResultKey, lists: &Lists) -> (u32, u32) {
        if let Some(&found) = self.results.get(&key) {
            return found;
        }
        let list = &lists.lists[(key[1] & !PSEUDO) as usize];
        let mut c = self.compute(key, list, With::Nothing);
        self.find_places(key, list, &mut c);
        self.explicit_ids.add_all(&c.explicit);
        self.has_motion |= c.style.rare.motion.is_some();
        let i = self.add(c.style, !c.explicit.is_empty());
        if c.sees_viewport {
            self.sized.set(i as usize);
        }
        let asked = self.containers.set(c.asks);
        self.names.add(i, &c.names);
        self.cache_bytes += size_of::<(ResultKey, (u32, u32))>() + 8;
        self.results.insert(key, (i, asked));
        (i, asked)
    }

    /// The style of a container of this size.
    pub fn enter(&mut self, id: NodeId, is_root: bool, style: u32, size: (f32, f32)) -> u32 {
        let own = self.styles[style as usize].clone();
        let rem = match is_root {
            true => own.text.font_size,
            false => self.root_font_size,
        };
        let scope = self.containers.enter(&self.questions, id, &own, size, rem);
        if scope == own.text.container {
            return style;
        }
        if let Some(&i) = self.entered.get(&(style, scope)) {
            return i;
        }
        let mut with = (*own).clone();
        with.set(&Value::Container(scope));
        let i = self.add_like(style, with);
        self.entered.insert((style, scope), i);
        i
    }

    /// Adds a style that came about like another one and inherited other things.
    fn add_like(&mut self, other: u32, style: ComputedStyle) -> u32 {
        let (style, key) = self.pools.intern_inherited(style);
        let i = self.add_shared(style, key, self.explicit.get(other as usize));
        self.names.copy(i, other);
        if self.sized.get(other as usize) {
            self.sized.set(i as usize);
        }
        i
    }

    /// The window has another size.
    pub fn set_viewport(&mut self, viewport: (f32, f32)) {
        self.viewport = viewport;
        self.epoch += 1;
        self.results = FastMap::default();
    }

    /// The styles of an element that only inherits something else than before:
    /// the number of the container and custom properties it did not look at.
    /// The parent has the style `to` instead of `from`; `names` are the
    /// properties that differ. `None` if there is more to it.
    pub fn shift(&mut self, old: Styled, from: u32, to: u32, names: &Names) -> Option<Styled> {
        if self.names.get(old.element).is_some_and(|n| n.meets(names)) {
            return None;
        }
        if let (Some(_), Some(a)) = (self.clock, &self.animations) {
            if [old.element, from, to].iter().any(|s| a.moves(*s)) {
                return None;
            }
        }
        if self.clock.is_some() && self.styles[old.element as usize].rare.motion.is_some() {
            return None;
        }
        let element = self.shift_one(old.element, from, to, names)?;
        let mut pseudo = old.pseudo;
        for p in pseudo.iter_mut().filter(|p| **p != NONE) {
            *p = self.shift_one(*p, old.element, element, names)?;
        }
        Some(Styled { element, pseudo })
    }

    pub fn shift_one(&mut self, style: u32, from: u32, to: u32, names: &Names) -> Option<u32> {
        if from == to {
            return Some(style);
        }
        if let Some(&i) = self.shifted.get(&(style, from, to)) {
            return Some(i);
        }
        let set = |i: u32| CustomProperties::inherited(self.styles[i as usize].custom.as_ref());
        let own = &self.styles[style as usize];
        let old_scope = self.styles[from as usize].text.container;
        if own.text.container != old_scope {
            return None;
        }
        let custom = CustomProperties::on_top_of(
            own.custom.as_ref(),
            set(from),
            set(to),
            names,
            &mut self.shift_entries,
        )?;
        let mut new = (**own).clone();
        new.custom = custom;
        let scope = self.styles[to as usize].text.container;
        if scope != old_scope {
            new.set(&Value::Container(scope));
        }
        let i = self.add_like(style, new);
        self.shifted.insert((style, from, to), i);
        Some(i)
    }

    /// The number of a style, which is new or like an earlier one.
    fn add(&mut self, style: ComputedStyle, explicit: bool) -> u32 {
        let (style, key) = self.pools.intern(style);
        self.add_shared(style, key, explicit)
    }

    fn add_shared(&mut self, style: ComputedStyle, key: [usize; 5], explicit: bool) -> u32 {
        let (styles, h) = (&mut self.styles, hash_groups(&key));
        let same = |n: u32| groups(&styles[n as usize]) == key;
        let i = self.pools.styles.find(h, same).unwrap_or_else(|| {
            styles.push(Rc::new(style));
            let i = styles.len() as u32 - 1;
            self.pools.styles.insert(h, i);
            i
        });
        if explicit {
            self.explicit.set(i as usize);
        }
        i
    }

    fn bytes(&self) -> usize {
        self.cache_bytes
            + self.questions.bytes()
            + self.variables.borrow().capacity() * 97
            + self.blocks.capacity() * size_of::<(Origin, u32, Rc<Block>)>()
            + self.pools.text.bytes()
            + self.pools.layout.bytes()
            + self.pools.visual.bytes()
            + self.pools.rare.bytes()
            + self.pools.custom.bytes()
            + self.pools.fine.bytes()
            + self.pools.styles.bytes()
    }
}

/// How deep the elements are in the tree they are in, at most.
pub(crate) fn tree_depth(tree: &Tree, cx: &StyleContext) -> usize {
    let doc = tree.doc;
    let roots = cx.shadow.filter(|_| tree.flat).map(|s| &s.roots);
    let roots = roots.into_iter().flat_map(|r| r.iter());
    let inner = roots
        .filter_map(|r| NodeId::from_index(r.root as usize))
        .filter(|r| doc.is_alive(*r))
        .map(|r| depth_below(doc, r));
    inner.max().unwrap_or(0).max(depth_below(doc, doc.root()))
}

/// The same below a node, without shadow trees in there.
pub(crate) fn depth_below(doc: &Document, node: NodeId) -> usize {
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
