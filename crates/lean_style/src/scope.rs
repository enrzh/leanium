//! Rules of shadow trees.
//!
//! Every shadow root with sheets has a *scope*: rules, their index and what
//! they depend on. Roots with the same sheets have the same scope. An element
//! of a tree is matched with the built-in rules and those of its own tree;
//! rules from other trees reach it only by way of `:host`, `::slotted()` and
//! `::part()`, so these are kept apart.
//!
//! Which tree a rule is from counts more than its layer and specificity. The
//! trees that can style an element have numbers, its *contexts*. For normal
//! declarations the largest wins, for important ones the smallest:
//!
//! - 0 is the shadow tree of the element, if it is a host (`:host`)
//! - then those with the slots that show it (`::slotted`), innermost first
//! - [`OWN`] is the tree the element is in; `style` attributes belong to it
//! - then the trees around that one (`::part`)

use std::collections::HashSet;
use std::mem::size_of;
use std::sync::Arc;

use lean_dom::{Document, NodeId};
use selectors::parser::{Combinator, Component, Selector};

use crate::invalidate::Deps;
use crate::restyle::StyleChange;
use crate::rules::{cannot_match, AtomCache, Rule, RuleSet};
use crate::selector::{never_matches, PseudoClass, Selectors, Tree};
use crate::state::ElementState;
use crate::within::{for_each_around, Within};

/// The context of the tree an element is in.
pub(crate) const OWN: u16 = 1 << 15;
/// Slots in slots that are followed, and trees around parts.
pub(crate) const MAX_CONTEXTS: u16 = 256;

/// Stands before the blocks of a context in a list of blocks.
pub(crate) const CONTEXT: u32 = u32::MAX - 1;
/// The same for the element's own tree. In a list with contexts there is
/// exactly one of these.
pub(crate) const OWN_CONTEXT: u32 = u32::MAX - 2;

/// The scope of a shadow root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RootScope {
    /// Node index of the root.
    pub root: u32,
    /// Position of the scope, or [`NO_SCOPE`].
    pub slot: u32,
    /// Never the same for two scopes.
    pub serial: u32,
}

pub(crate) const NO_SCOPE: u32 = u32::MAX;

/// By root.
pub(crate) type Roots = Arc<Vec<RootScope>>;

pub(crate) fn find_root(roots: &Roots, root: NodeId) -> Option<RootScope> {
    let i = roots.binary_search_by_key(&(root.index() as u32), |r| r.root);
    i.ok().map(|i| roots[i])
}

/// Conditions on what is around a host or a slotted element, and what else
/// is not worth tracking down: if one changes, all of the shadow trees it can
/// be about are styled again.
#[derive(Default)]
pub(crate) struct Loose {
    /// `.class`, `#id` and `[attribute`.
    names: HashSet<Box<str>>,
    states: ElementState,
    /// The position among siblings, or what is inside. The change can be
    /// next to what is around then.
    pub structure: bool,
}

impl Loose {
    pub fn is_empty(&self) -> bool {
        self.names.is_empty() && self.states.is_empty() && !self.structure
    }

    pub fn attr(&mut self, name: &str) {
        self.names
            .insert(format!("[{name}").to_ascii_lowercase().into());
    }

    /// Adds everything a selector looks at.
    fn selector(&mut self, rules: &RuleSet, s: &Selector<Selectors>) {
        for c in s.iter_raw_match_order() {
            match c {
                Component::Class(n) => {
                    self.names
                        .insert(format!(".{}", rules.fold(n.as_str())).into());
                }
                Component::ID(n) => {
                    self.names
                        .insert(format!("#{}", rules.fold(n.as_str())).into());
                }
                Component::AttributeInNoNamespaceExists { local_name, .. }
                | Component::AttributeInNoNamespace { local_name, .. } => {
                    self.attr(local_name.as_str())
                }
                Component::AttributeOther(o) => self.attr(o.local_name.as_str()),
                Component::Negation(l) | Component::Is(l) | Component::Where(l) => {
                    l.slice().iter().for_each(|s| self.selector(rules, s))
                }
                Component::Has(l) => {
                    self.structure = true;
                    l.iter().for_each(|r| self.selector(rules, &r.selector));
                }
                Component::Nth(_) | Component::Empty => self.structure = true,
                Component::NthOf(n) => {
                    self.structure = true;
                    n.selectors().iter().for_each(|s| self.selector(rules, s));
                }
                Component::Combinator(Combinator::NextSibling | Combinator::LaterSibling) => {
                    self.structure = true
                }
                Component::NonTSPseudoClass(p) => match p {
                    PseudoClass::Is(s) => self.states |= *s,
                    PseudoClass::Checked => {
                        self.states |= ElementState::CHECKED | ElementState::UNCHECKED;
                        for name in ["checked", "selected", "type"] {
                            self.attr(name);
                        }
                    }
                    PseudoClass::Disabled(_) => {
                        self.structure = true;
                        self.attr("disabled")
                    }
                    PseudoClass::Lang(_) => self.attr("lang"),
                    PseudoClass::Dir(_) => self.attr("dir"),
                    PseudoClass::Link => self.attr("href"),
                    PseudoClass::Defined => self.attr(DEFINED),
                    PseudoClass::Open => self.attr("open"),
                    PseudoClass::HasSlotted => self.attr(HAS_SLOTTED),
                    PseudoClass::Heading(_) => {
                        self.attr("headingoffset");
                        self.attr("headingreset")
                    }
                    PseudoClass::HostContext(l) => {
                        l.slice().iter().for_each(|s| self.selector(rules, s))
                    }
                    PseudoClass::HostHas(l) => {
                        self.structure = true;
                        l.slice().iter().for_each(|s| self.selector(rules, s))
                    }
                    PseudoClass::Form(s) => {
                        self.structure |= s.asks_content() || s.asks_disabled();
                        self.states |= s.states();
                        s.attributes().iter().for_each(|n| self.attr(n));
                        ["disabled", "contenteditable", "selected"]
                            .iter()
                            .for_each(|n| self.attr(n));
                    }
                    PseudoClass::Never => {}
                },
                _ => {}
            }
        }
    }

    /// Whether a change can matter.
    pub fn is_hit(&self, doc: &Document, rules: &RuleSet, change: &StyleChange) -> bool {
        match change {
            StyleChange::State { changed, .. } => changed.meets(self.states),
            StyleChange::Attribute { node, name, old } => {
                if self.names.is_empty() {
                    return false;
                }
                let attr = format!("[{name}").to_ascii_lowercase();
                if self.names.contains(&*attr) {
                    return true;
                }
                let sign = match &**name {
                    "class" => '.',
                    "id" => '#',
                    _ => return false,
                };
                let new = doc.attr_by_name(*node, name).unwrap_or("");
                let old = old.as_deref().unwrap_or("");
                // Those in both did not change.
                let has = |l: &str, n: &str| l.split_ascii_whitespace().any(|x| x == n);
                let gone = old.split_ascii_whitespace().filter(|n| !has(new, n));
                let come = new.split_ascii_whitespace().filter(|n| !has(old, n));
                gone.chain(come)
                    .any(|n| self.names.contains(&*format!("{sign}{}", rules.fold(n))))
            }
            StyleChange::Defined { .. } => self.names.contains(DEFINED_NAME),
            StyleChange::SlotChanged { .. } => self.names.contains(HAS_SLOTTED_NAME),
            StyleChange::Inserted { .. }
            | StyleChange::Removed { .. }
            | StyleChange::Text { .. } => {
                // The text can decide about the direction.
                let place = crate::restyle::place_of(change);
                let mut around = std::iter::once(place).chain(doc.ancestors(place));
                let auto = |n| crate::selector::has_auto_direction(doc, n);
                self.structure || self.names.contains("[dir") && around.any(auto)
            }
            _ => false,
        }
    }

    pub fn bytes(&self) -> usize {
        self.names.capacity() * 17 + self.names.iter().map(|n| n.len()).sum::<usize>()
    }
}

/// Stands for `:defined` among the attributes; no real one is called that.
pub(crate) const DEFINED: &str = ":defined";
const DEFINED_NAME: &str = "[:defined";
/// The same for `:has-slotted`.
pub(crate) const HAS_SLOTTED: &str = ":has-slotted";
const HAS_SLOTTED_NAME: &str = "[:has-slotted";

/// Whether a selector inside `:host()` or `::slotted()` only looks at names
/// and states of that very element.
fn is_local(s: &Selector<Selectors>) -> bool {
    s.iter_raw_match_order().all(|c| match c {
        Component::Combinator(_) | Component::Has(_) | Component::Nth(_) => false,
        Component::NthOf(_) | Component::Empty => false,
        Component::Negation(l) | Component::Is(l) | Component::Where(l) => {
            l.slice().iter().all(is_local)
        }
        Component::NonTSPseudoClass(p) => !matches!(
            p,
            PseudoClass::HostContext(_)
                | PseudoClass::Lang(_)
                | PseudoClass::Dir(_)
                | PseudoClass::Heading(_)
                | PseudoClass::HasSlotted
                | PseudoClass::Disabled(_)
                | PseudoClass::Form(_)
        ),
        _ => true,
    })
}

/// Calls `f` with each selector that has a [`PseudoClass::HostHas`] in it.
fn host_has(s: &Selector<Selectors>, f: &mut dyn FnMut(&Selector<Selectors>)) {
    for c in s.iter_raw_match_order() {
        match c {
            Component::Host(Some(x)) => {
                let is = |c| matches!(c, &Component::NonTSPseudoClass(PseudoClass::HostHas(_)));
                if x.iter_raw_match_order().any(is) {
                    f(x);
                }
            }
            Component::Negation(l) | Component::Is(l) | Component::Where(l) => {
                l.slice().iter().for_each(|s| host_has(s, f))
            }
            _ => {}
        }
    }
}

/// Whether a selector asks for the language and the direction somewhere.
fn attrs_inherited(s: &Selector<Selectors>) -> (bool, bool) {
    let any = |a: (bool, bool), b: (bool, bool)| (a.0 | b.0, a.1 | b.1);
    let list = |l: &[Selector<Selectors>]| l.iter().map(attrs_inherited).fold((false, false), any);
    let each = s.iter_raw_match_order().map(|c| match c {
        Component::NonTSPseudoClass(PseudoClass::Lang(_)) => (true, false),
        Component::NonTSPseudoClass(PseudoClass::Dir(_)) => (false, true),
        Component::Negation(l) | Component::Is(l) | Component::Where(l) => list(l.slice()),
        Component::NthOf(n) => list(n.selectors()),
        Component::Has(l) => {
            let each = l.iter().map(|r| attrs_inherited(&r.selector));
            each.fold((false, false), any)
        }
        _ => (false, false),
    });
    each.fold((false, false), any)
}

/// The states a selector looks at.
fn states(rules: &RuleSet, s: &Selector<Selectors>) -> ElementState {
    let mut all = Loose::default();
    all.selector(rules, s);
    all.states
}

/// Whether a selector with `::part()` can mean parts of the tree it is in
/// itself, which takes `:host` before that, and parts of hosts in the tree.
fn part_of(s: &Selector<Selectors>) -> (bool, bool) {
    /// Whether it can match the host, and other elements.
    fn compound<'a>(all: impl Iterator<Item = &'a Component<Selectors>>) -> (bool, bool) {
        let (mut host, mut others, mut any) = (true, true, false);
        for c in all {
            any = true;
            let (h, o) = match c {
                Component::Host(_) => (true, false),
                Component::Is(l) | Component::Where(l) => {
                    let each = l.slice().iter().map(|s| compound(s.iter_raw_match_order()));
                    each.fold((false, false), |a, b| (a.0 | b.0, a.1 | b.1))
                }
                _ => (false, true),
            };
            (host, others) = (host && h, others && o);
        }
        (host && any, others)
    }
    let is_part = |c: &&Component<Selectors>| **c == Component::Combinator(Combinator::Part);
    let mut all = s.iter_raw_match_order();
    all.find(is_part);
    compound(all)
}

/// The rules of one or more shadow trees.
pub(crate) struct ScopeRules {
    pub serial: u32,
    /// How many blocks of declarations it has.
    pub blocks: usize,
    /// For the elements of the tree.
    pub rules: RuleSet,
    /// `:host`, for the host.
    pub host: Vec<Rule>,
    /// `::slotted()`, for what slots of the tree show.
    pub slotted: Vec<Rule>,
    /// `::part()`, for elements of shadow trees in this one.
    pub parts: Vec<Rule>,
    /// `:host::part()`, for elements of the tree itself.
    pub own_parts: Vec<Rule>,
    /// What depends on the elements of the tree.
    pub deps: Deps,
    /// What depends on the host, for `:host(x)`.
    pub host_deps: Deps,
    /// Conditions on what is around the host.
    pub loose: Loose,
    /// What `:host:has()` looks at in the tree.
    pub inside: Loose,
    /// The same for `::slotted()`: those are inside of the host or above it.
    pub slotted_loose: Loose,
    /// States that `::slotted()` looks at.
    pub slotted_states: ElementState,
}

impl ScopeRules {
    pub fn new(tree: &Tree, serial: u32) -> Self {
        ScopeRules {
            serial,
            blocks: 0,
            rules: RuleSet::new(tree),
            host: Vec::new(),
            slotted: Vec::new(),
            parts: Vec::new(),
            own_parts: Vec::new(),
            deps: Deps::default(),
            host_deps: Deps::default(),
            loose: Loose::default(),
            inside: Loose::default(),
            slotted_loose: Loose::default(),
            slotted_states: ElementState::NONE,
        }
    }

    /// Adds a rule where it belongs; false if it cannot match.
    pub fn insert(&mut self, rule: Rule, only: Option<&Tree>) -> bool {
        let s = &rule.selector;
        if never_matches(s, true) || only.is_some_and(|t| cannot_match(s, t)) {
            return false;
        }
        self.rules.note(s);
        if s.is_slotted() {
            self.slotted.push(rule);
        } else if s.is_part() {
            let (own, others) = part_of(s);
            if own {
                self.own_parts.push(rule.clone());
            }
            if others {
                self.parts.push(rule);
            }
        } else {
            use selectors::parser::MatchesFeaturelessHost as M;
            match s.matches_featureless_host(true) {
                M::Never => self.rules.add(rule),
                // The root of an `@scope` can be another element.
                M::Only if rule.scope == 0 => self.host.push(rule),
                M::Yes | M::Only => {
                    self.host.push(rule.clone());
                    self.rules.add(rule);
                }
            }
        }
        true
    }

    /// Works out what the rules depend on.
    pub fn find_deps(&mut self, scopes: &[Within]) {
        (self.deps, self.host_deps) = Deps::of_scope(self, scopes);
        let mut loose = Loose::default();
        let mut inside = Loose::default();
        let mut slotted_loose = Loose::default();
        let mut slotted = ElementState::NONE;
        let mut inner = |s: &Selector<Selectors>, rules: &RuleSet| {
            host_has(s, &mut |c| inside.selector(rules, c));
            for c in s.iter_raw_match_order() {
                match c {
                    Component::Host(Some(x)) if !is_local(x) => loose.selector(rules, x),
                    Component::Slotted(x) => {
                        slotted |= states(rules, x);
                        if !is_local(x) {
                            slotted_loose.selector(rules, x);
                        }
                    }
                    // `:host` may be in here.
                    Component::Negation(l) | Component::Is(l) | Component::Where(l) => {
                        for c in l.slice().iter().flat_map(|s| s.iter_raw_match_order()) {
                            match c {
                                Component::Host(Some(x)) if !is_local(x) => {
                                    loose.selector(rules, x)
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            // These are inherited by the whole tree.
            let inherited = attrs_inherited(s);
            for (_, name) in [(inherited.0, "lang"), (inherited.1, "dir")]
                .iter()
                .filter(|x| x.0)
            {
                loose.attr(name);
            }
        };
        let own = self.rules.buckets.iter().flatten();
        let own = own.chain(&self.rules.backdrop);
        let apart = [&self.host, &self.slotted, &self.parts, &self.own_parts];
        for r in own.chain(apart.into_iter().flatten()) {
            inner(&r.selector, &self.rules);
            for_each_around(scopes, r.scope, |w| {
                w.selectors().for_each(|s| inner(s, &self.rules))
            });
        }
        self.loose = loose;
        self.inside = inside;
        self.slotted_loose = slotted_loose;
        self.slotted_states = slotted;
    }

    fn bytes(&self) -> usize {
        size_of::<Self>()
            + self.rules.bytes()
            + (self.host.capacity()
                + self.slotted.capacity()
                + self.parts.capacity()
                + self.own_parts.capacity())
                * size_of::<Rule>()
            + self.deps.bytes()
            + self.host_deps.bytes()
            + self.loose.bytes()
            + self.inside.bytes()
            + self.slotted_loose.bytes()
    }
}

/// What a document with shadow trees has in addition to its own rules.
pub(crate) struct Shadows {
    /// The built-in rules, for elements in shadow trees.
    pub ua: RuleSet,
    pub ua_deps: Deps,
    /// The `::part()` rules of the document.
    pub parts: Vec<Rule>,
    /// By the slot of a [`RootScope`].
    pub scopes: Vec<Option<ScopeRules>>,
    pub roots: Roots,
}

impl Shadows {
    pub fn new(tree: &Tree) -> Self {
        Shadows {
            ua: RuleSet::new(tree),
            ua_deps: Deps::default(),
            parts: Vec::new(),
            scopes: Vec::new(),
            roots: Roots::default(),
        }
    }

    /// The scope of a shadow root and its position.
    pub fn scope(&self, root: NodeId) -> Option<(usize, &ScopeRules)> {
        let slot = find_root(&self.roots, root)?.slot as usize;
        Some((slot, self.scopes.get(slot)?.as_ref()?))
    }

    pub fn has_has(&self) -> bool {
        self.scopes.iter().flatten().any(|s| s.rules.has_has)
    }

    pub fn has_defined(&self) -> bool {
        self.scopes.iter().flatten().any(|s| s.rules.has_defined)
    }

    pub fn drop_has(&mut self) {
        for s in self.scopes.iter_mut().flatten() {
            let keep = |r: &Rule| !crate::selector::uses_has(&r.selector);
            s.rules.drop_has();
            s.host.retain(keep);
            s.slotted.retain(keep);
            s.parts.retain(keep);
            s.own_parts.retain(keep);
        }
    }

    /// The caches of names for the rules here: that of `ua`, then one per
    /// scope.
    pub fn caches<'a>(&self, atoms: &'a mut AtomCache) -> &'a mut Vec<AtomCache> {
        let n = self.scopes.len() + 1;
        if atoms.inner.len() < n {
            atoms.inner.resize_with(n, AtomCache::sparse);
        }
        &mut atoms.inner
    }

    pub fn bytes(&self) -> usize {
        size_of::<Self>()
            + self.ua.bytes()
            + self.ua_deps.bytes()
            + self.parts.capacity() * size_of::<Rule>()
            + self.scopes.capacity() * size_of::<Option<ScopeRules>>()
            + self
                .scopes
                .iter()
                .flatten()
                .map(ScopeRules::bytes)
                .sum::<usize>()
    }
}
