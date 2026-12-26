//! What has to be styled again when something changes.
//!
//! Every name, state and structural condition in a selector becomes a
//! [`Dep`]: where, seen from an element that gains or loses it, are the
//! elements whose match can change, and which id, class or tag do they have.
//! A change then marks those elements only.

use std::collections::{HashMap, HashSet};
use std::mem::{size_of, take};

use lean_dom::{atoms as a, Document, NodeId};
use selectors::parser::{Combinator, Component, NthSelectorData, NthType, Selector};

use lean_sys::PageVec;

use crate::forms::FormState;
use crate::map::Bits;
use crate::rules::{compound_keys, subject_keys, AtomCache, Key, PageMap, Rule, RuleSet};
use crate::scope::{ScopeRules, DEFINED, HAS_SLOTTED};
use crate::selector::{has_auto_direction, parent_element, PseudoClass, Selectors};
use crate::state::ElementState;
use crate::within::{for_each_around, Within};

/// A region around an element, as a set of these bits. "Below" excludes the
/// element itself.
type Region = u16;
const SELF: Region = 1;
const NEXT: Region = 1 << 1;
/// All later siblings, the next one included.
const LATER: Region = 1 << 2;
const EARLIER: Region = 1 << 3;
/// Shift from a region to what is below it.
const BELOW: u32 = 4;
const LEVEL: Region = 0xf;
/// Below the element, and nowhere else.
const BENEATH: Region = SELF << BELOW;
/// Anywhere in the document.
const ANYWHERE: Region = 1 << 8;

/// Where the elements in `b` around the elements in `a` can be.
fn compose(a: Region, b: Region) -> Region {
    if (a | b) & ANYWHERE != 0 {
        return ANYWHERE;
    }
    // Siblings of what is below a region are below it as well.
    let level = |b: Region| {
        let mut r = a & !LEVEL;
        if b & SELF != 0 {
            r |= a;
        }
        if b & NEXT != 0 {
            r |= if a & SELF != 0 { NEXT } else { 0 };
            r |= if a & (NEXT | LATER) != 0 { LATER } else { 0 };
            r |= if a & EARLIER != 0 { EARLIER | SELF } else { 0 };
        }
        if b & LATER != 0 {
            r |= if a & (SELF | NEXT | LATER) != 0 {
                LATER
            } else {
                0
            };
            r |= if a & EARLIER != 0 {
                EARLIER | SELF | LATER
            } else {
                0
            };
        }
        if b & EARLIER != 0 {
            r |= if a & LEVEL != 0 { EARLIER } else { 0 };
            r |= if a & (NEXT | LATER) != 0 {
                SELF | LATER
            } else {
                0
            };
        }
        r
    };
    let mut r = 0;
    if b & LEVEL != 0 {
        r |= level(b & LEVEL);
    }
    if b >> BELOW & LEVEL != 0 {
        let l = level(b >> BELOW & LEVEL);
        r |= (l & !LEVEL) | (l & LEVEL) << BELOW;
    }
    r
}

/// Subjects that are in another tree than what the rule depends on: elements
/// in slots, and those with a `part`.
const SLOTTED: u32 = u32::MAX;
const PARTS: u32 = u32::MAX - 1;

/// From an element inside `:has()` to the one that has it.
type Up = u8;
const ANCESTORS: Up = 1;
/// Earlier siblings; with `ANCESTORS`, also those of the ancestors.
const BEFORE: Up = 2;

/// One consequence of a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Dep {
    /// Bucket the element that changed has to be in; 0 for any. If it was in
    /// there before, that name has changed as well and has its own [`Dep`].
    own: u32,
    /// The same for one of the ancestors of that element.
    outer: u32,
    /// Bucket of the elements that may match differently; 0 for all.
    subject: u32,
    /// Bucket of an element between, if the subjects are below and could be
    /// anything otherwise.
    via: u32,
    /// With `up`: bucket of the elements that have the `:has()`.
    anchor: u32,
    region: Region,
    up: Up,
}

/// The way from a compound selector to the subject of the rule.
#[derive(Clone)]
struct Path {
    region: Region,
    up: Up,
    anchors: Vec<u32>,
    /// As in [`Dep`], for changes of the element the path starts from.
    own: u32,
    outer: u32,
    via: u32,
}

impl Path {
    fn new(region: Region) -> Path {
        Path {
            region,
            up: 0,
            anchors: vec![],
            own: 0,
            outer: 0,
            via: 0,
        }
    }

    /// The path of an element that sees the start of this one in `region`.
    fn from(&self, region: Region) -> Path {
        if self.up != 0 && region != SELF {
            return Path::new(ANYWHERE);
        }
        Path {
            own: 0,
            outer: 0,
            region: compose(region, self.region),
            ..self.clone()
        }
    }
}

/// All dependencies of a set of rules.
#[derive(Default)]
pub(crate) struct Deps {
    classes: PageMap<Box<str>, Vec<Dep>>,
    ids: PageMap<Box<str>, Vec<Dep>>,
    /// By lower-case name.
    attrs: PageMap<Box<str>, Vec<Dep>>,
    states: [Vec<Dep>; ElementState::COUNT],
    empty: Vec<Dep>,
    /// First and last children.
    edge: Vec<Dep>,
    /// Positions counted from the start or the end.
    forward: Vec<Dep>,
    backward: Vec<Dep>,
    /// `+` and `~`, seen from the element on the right.
    adjacent: Vec<Dep>,
    later: Vec<Dep>,
    /// One for each `:has()`, for changes in the structure.
    has: Vec<Dep>,
}

/// See [`Builder::keys`].
struct Keys {
    own: u32,
    outer: u32,
}

/// Nested selector lists looked into; the parser's limit is lower.
const MAX_DEPTH: usize = 200;

struct Builder<'a> {
    rules: &'a mut RuleSet,
    deps: Deps,
    /// What depends on the host of the tree that the rules are for.
    host: Deps,
    /// Buckets of the current rule's subject.
    subjects: Vec<u32>,
}

impl Deps {
    /// Adds buckets to the rules for names that only occur in `:has()`.
    pub fn new(rules: &mut RuleSet, parts: &[Rule], scopes: &[Within]) -> Deps {
        Self::build(rules, &[(parts, PARTS)], scopes).0
    }

    /// Those of the rules of a scope: what depends on the elements of a tree,
    /// and what depends on its host.
    pub fn of_scope(s: &mut ScopeRules, scopes: &[Within]) -> (Deps, Deps) {
        Self::build(
            &mut s.rules,
            &[
                (&s.host, 0),
                (&s.slotted, SLOTTED),
                (&s.parts, PARTS),
                (&s.own_parts, PARTS),
            ],
            scopes,
        )
    }

    fn build(rules: &mut RuleSet, apart: &[(&[Rule], u32)], scopes: &[Within]) -> (Deps, Deps) {
        let mut b = Builder {
            rules,
            deps: Deps::default(),
            host: Deps::default(),
            subjects: vec![],
        };
        for i in 0..b.rules.buckets.len() {
            for j in 0..b.rules.buckets[i].len() {
                b.subjects = vec![i as u32];
                let rule = &b.rules.buckets[i][j];
                let (selector, scope) = (rule.selector.clone(), rule.scope);
                b.selector(&selector, &Path::new(SELF), 0);
                b.scope(scopes, scope);
            }
        }
        for j in 0..b.rules.backdrop.len() {
            let rule = &b.rules.backdrop[j];
            let (selector, scope) = (rule.selector.clone(), rule.scope);
            let keys = subject_keys(&selector);
            b.subjects = keys.iter().map(|k| b.rules.bucket(k)).collect();
            if b.subjects.is_empty() {
                b.subjects.push(0);
            }
            b.selector(&selector, &Path::new(SELF), 0);
            b.scope(scopes, scope);
        }
        for &(rules, subject) in apart {
            b.subjects = vec![subject];
            for r in rules {
                b.selector(&r.selector, &Path::new(SELF), 0);
                b.scope(scopes, r.scope);
            }
        }
        let mut both = (b.deps, b.host);
        both.0.lists_mut().chain(both.1.lists_mut()).for_each(|l| {
            l.sort_unstable();
            l.dedup();
            l.shrink_to_fit();
        });
        both
    }

    pub fn is_empty(&self) -> bool {
        let lists = [
            &self.empty,
            &self.edge,
            &self.forward,
            &self.backward,
            &self.adjacent,
            &self.later,
            &self.has,
        ];
        self.classes.is_empty()
            && self.ids.is_empty()
            && self.attrs.is_empty()
            && self.states.iter().chain(lists).all(Vec::is_empty)
    }

    fn lists_mut(&mut self) -> impl Iterator<Item = &mut Vec<Dep>> {
        self.classes
            .values_mut()
            .chain(self.ids.values_mut())
            .chain(self.attrs.values_mut())
            .chain(self.states.iter_mut())
            .chain([
                &mut self.empty,
                &mut self.edge,
                &mut self.forward,
                &mut self.backward,
                &mut self.adjacent,
                &mut self.later,
                &mut self.has,
            ])
    }

    pub fn bytes(&self) -> usize {
        let map = |m: &PageMap<Box<str>, Vec<Dep>>| {
            m.capacity() * 41
                + m.iter()
                    .map(|(k, v)| k.len() + v.capacity() * size_of::<Dep>())
                    .sum::<usize>()
        };
        let list = |l: &Vec<Dep>| l.capacity() * size_of::<Dep>();
        map(&self.classes)
            + map(&self.ids)
            + map(&self.attrs)
            + self.states.iter().map(list).sum::<usize>()
            + [
                &self.empty,
                &self.edge,
                &self.forward,
                &self.backward,
                &self.adjacent,
                &self.later,
                &self.has,
            ]
            .map(list)
            .iter()
            .sum::<usize>()
    }
}

/// Where the right side of a combinator is, seen from the left.
fn region_of(c: Combinator) -> Region {
    match c {
        Combinator::Child | Combinator::Descendant => SELF << BELOW,
        Combinator::NextSibling => NEXT,
        Combinator::LaterSibling => LATER,
        Combinator::PseudoElement => SELF,
        // Into other trees; the subject says what to do.
        _ => ANYWHERE,
    }
}

impl Builder<'_> {
    fn deps(&self, path: &Path) -> Vec<Dep> {
        let anchors = match path.anchors.as_slice() {
            [] => &[0],
            some => some,
        };
        let mut out = Vec::new();
        for &subject in &self.subjects {
            if subject >= PARTS && path.region == SELF {
                // Conditions on the slotted element or the part itself.
                continue;
            }
            for &anchor in anchors {
                out.push(Dep {
                    own: path.own,
                    outer: path.outer,
                    subject,
                    via: match (subject, path.region) {
                        (0, BENEATH) => path.via,
                        _ => 0,
                    },
                    anchor,
                    region: path.region,
                    up: path.up,
                });
            }
        }
        out
    }

    fn attr(&mut self, name: &str, path: &Path) {
        // The element itself is always styled again after such a change.
        if path.up == 0 && path.region == SELF {
            return;
        }
        let deps = self.deps(path);
        let name = name.to_ascii_lowercase().into();
        self.deps.attrs.entry(name).or_default().extend(deps);
    }

    fn state(&mut self, state: ElementState, path: &Path) {
        let deps = self.deps(path);
        for i in state.bits() {
            self.deps.states[i].extend(&deps);
        }
    }

    /// Records what an `@scope` asks of the elements around the subject.
    fn scope(&mut self, scopes: &[Within], n: u32) {
        for_each_around(scopes, n, |w| {
            for s in w.selectors() {
                self.selector(s, &Path::new(SELF | BENEATH), 0);
            }
        });
    }

    /// Records a selector whose subject reaches the rule's by `path`.
    fn selector(&mut self, s: &Selector<Selectors>, path: &Path, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        let parts = s.iter_raw_match_order().as_slice();
        let keys = self.keys(parts);
        let around = path;
        let mut path = path.clone();
        // Whether this is still the element `around` is about, or a sibling.
        let (mut same, mut level) = (true, true);
        let mut combinators = parts.iter().filter_map(|c| match c {
            Component::Combinator(c) => Some(*c),
            _ => None,
        });
        for (i, compound) in parts
            .split(|c| matches!(c, Component::Combinator(_)))
            .enumerate()
        {
            path.own = match keys[i].own {
                0 if same => around.own,
                k => k,
            };
            path.outer = match keys[i].outer {
                0 if level => around.outer,
                k => k,
            };
            let compound: Vec<_> = compound.iter().collect();
            self.compound(&compound, &path, depth);
            let Some(c) = combinators.next() else { return };
            match c {
                Combinator::NextSibling => {
                    let d = self.deps(&path);
                    self.deps.adjacent.extend(d);
                }
                Combinator::LaterSibling => {
                    let d = self.deps(&path);
                    self.deps.later.extend(d);
                }
                _ => {}
            }
            same &= c == Combinator::PseudoElement;
            level &= matches!(
                c,
                Combinator::PseudoElement | Combinator::NextSibling | Combinator::LaterSibling
            );
            let via = match path.region {
                BENEATH if path.via == 0 => path.own,
                _ => path.via,
            };
            path = path.from(region_of(c));
            path.via = via;
        }
    }

    /// For each compound of a selector what [`Dep::own`] and [`Dep::outer`]
    /// are as far as this selector tells.
    fn keys(&mut self, parts: &[Component<Selectors>]) -> Vec<Keys> {
        let mut out: Vec<Keys> = parts
            .split(|c| matches!(c, Component::Combinator(_)))
            .map(|compound| {
                let mut keys = Vec::new();
                compound.iter().for_each(|c| compound_keys(c, 0, &mut keys));
                let own = match keys.as_slice() {
                    [one] => self.rules.bucket(one),
                    _ => 0,
                };
                Keys { own, outer: 0 }
            })
            .collect();
        // From left to right.
        let combinators = parts.iter().rev().filter_map(|c| match c {
            Component::Combinator(c) => Some(*c),
            _ => None,
        });
        let last = out.len() - 1;
        for (n, c) in combinators.enumerate() {
            let left = &out[last - n];
            out[last - n - 1].outer = match c {
                Combinator::Child | Combinator::Descendant if left.own != 0 => left.own,
                Combinator::Child
                | Combinator::Descendant
                | Combinator::PseudoElement
                | Combinator::NextSibling
                | Combinator::LaterSibling => left.outer,
                _ => 0,
            };
        }
        out
    }

    fn compound(&mut self, parts: &[&Component<Selectors>], path: &Path, depth: usize) {
        for c in parts {
            match c {
                Component::Class(n) => self.name(n.as_str(), path, true),
                Component::ID(n) => self.name(n.as_str(), path, false),
                Component::AttributeInNoNamespaceExists { local_name, .. }
                | Component::AttributeInNoNamespace { local_name, .. } => {
                    self.attr(local_name.as_str(), path)
                }
                Component::AttributeOther(o) => self.attr(o.local_name.as_str(), path),
                Component::Negation(l) | Component::Is(l) | Component::Where(l) => {
                    for s in l.slice() {
                        self.selector(s, path, depth + 1);
                    }
                }
                Component::Nth(n) => self.position(n, path),
                Component::NthOf(n) => {
                    self.position(n.nth_data(), path);
                    let mut from = path.from(SELF | LATER | EARLIER);
                    from.outer = path.outer;
                    for s in n.selectors() {
                        self.selector(s, &from, depth + 1);
                    }
                }
                Component::Empty => {
                    let d = self.deps(path);
                    self.deps.empty.extend(d);
                }
                Component::NonTSPseudoClass(p) => self.pseudo_class(p, path),
                Component::Host(Some(s)) => {
                    std::mem::swap(&mut self.deps, &mut self.host);
                    self.selector(s, path, depth + 1);
                    std::mem::swap(&mut self.deps, &mut self.host);
                }
                Component::Has(list) => {
                    let mut keys = Vec::new();
                    for c in parts {
                        compound_keys(c, 0, &mut keys);
                    }
                    let mut anchors: Vec<u32> = keys.iter().map(|k| self.rules.bucket(k)).collect();
                    if anchors.is_empty() && path.own != 0 {
                        // As for `:not(:has(x))` in a larger compound.
                        anchors.push(path.own);
                    }
                    for r in list.iter() {
                        self.relative(&r.selector, path, &anchors, depth + 1);
                    }
                }
                _ => {}
            }
        }
    }

    fn name(&mut self, name: &str, path: &Path, class: bool) {
        if path.up == 0 && path.region == SELF {
            return;
        }
        // Several names of an element may go at once, so none can ask for
        // the others.
        let deps = self.deps(&Path {
            own: 0,
            ..path.clone()
        });
        let name = self.rules.fold(name);
        let map = if class {
            &mut self.deps.classes
        } else {
            &mut self.deps.ids
        };
        map.entry(name).or_default().extend(deps);
    }

    fn position(&mut self, n: &NthSelectorData, path: &Path) {
        let deps = self.deps(path);
        let ends = n.an_plus_b.0 == 0 && n.an_plus_b.1 == 1;
        let d = &mut self.deps;
        match n.ty {
            NthType::Child | NthType::LastChild | NthType::OnlyChild if ends => d.edge.extend(deps),
            NthType::Child | NthType::OfType => d.forward.extend(deps),
            NthType::LastChild | NthType::LastOfType => d.backward.extend(deps),
            NthType::OnlyChild | NthType::OnlyOfType => {
                d.forward.extend(&deps);
                d.backward.extend(deps);
            }
        }
    }

    fn pseudo_class(&mut self, p: &PseudoClass, path: &Path) {
        let inherited = path.from(SELF | SELF << BELOW);
        match p {
            PseudoClass::Is(s) => self.state(*s, path),
            PseudoClass::Checked => {
                self.state(ElementState::CHECKED | ElementState::UNCHECKED, path);
                for name in ["checked", "selected", "type"] {
                    self.attr(name, path);
                }
            }
            PseudoClass::Disabled(_) => self.attr("disabled", &inherited),
            PseudoClass::Lang(_) => self.attr("lang", &inherited),
            PseudoClass::Dir(_) => self.attr("dir", &inherited),
            PseudoClass::Link => self.attr("href", path),
            PseudoClass::Defined => self.attr(DEFINED, path),
            PseudoClass::Open => self.attr("open", path),
            PseudoClass::HasSlotted => self.attr(HAS_SLOTTED, path),
            PseudoClass::Heading(_) => {
                self.attr("headingoffset", &inherited);
                self.attr("headingreset", &inherited);
            }
            // For the first, see `Loose`.
            PseudoClass::HostContext(_) | PseudoClass::HostHas(_) | PseudoClass::Never => {}
            PseudoClass::Form(s) => {
                for name in s.attributes() {
                    self.attr(name, path);
                }
                if s.asks_disabled() {
                    self.attr("disabled", &inherited);
                }
                if matches!(s, FormState::Writable(_)) {
                    self.attr("contenteditable", &inherited);
                }
                if s.asks_content() {
                    // The text of a `textarea` and the options of a list.
                    let d = self.deps(path);
                    self.deps.empty.extend(d);
                }
                self.state(s.states(), path);
                if matches!(s, FormState::Valid(_)) {
                    // Of an option somewhere inside.
                    let far = match path.up {
                        0 => Path {
                            up: ANCESTORS,
                            own: 0,
                            ..path.clone()
                        },
                        _ => Path::new(ANYWHERE),
                    };
                    let d = self.deps(&far);
                    self.deps.has.extend(d);
                    self.attr("selected", &far);
                    self.state(s.states(), &far);
                    // Many others have a value that changes.
                    let option = Path {
                        own: self.rules.bucket(&Key::Tag("option")),
                        ..far
                    };
                    self.attr("value", &option);
                    // Without one, its text is the value.
                    let d = self.deps(&option);
                    self.deps.empty.extend(d);
                }
            }
        }
    }

    /// Records a selector inside the `:has()` of a compound with this path.
    fn relative(&mut self, s: &Selector<Selectors>, path: &Path, anchors: &[u32], depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        let parts = s.iter_raw_match_order().as_slice();
        // For each compound selector the combinators between it and the
        // anchor. From right to left that way gets shorter.
        let mut ways: Vec<Up> = Vec::new();
        let combinators = parts.iter().rev().filter_map(|c| match c {
            Component::Combinator(c) => Some(*c),
            _ => None,
        });
        let mut way = 0;
        for c in combinators {
            way |= match c {
                Combinator::Child | Combinator::Descendant => ANCESTORS,
                Combinator::NextSibling | Combinator::LaterSibling => BEFORE,
                _ => 0,
            };
            ways.push(way);
        }
        ways.reverse();
        let anchored = |up: Up| match path.up {
            0 => Path {
                up,
                anchors: anchors.to_vec(),
                // What the anchor is in, all it has is in as well.
                outer: path.outer,
                via: path.via,
                ..Path::new(path.region)
            },
            // Nested `:has()` is invalid, but `&` may bring one in.
            _ => Path::new(ANYWHERE),
        };
        let d = self.deps(&anchored(way));
        self.deps.has.extend(d);
        let keys = self.keys(parts);
        // The last one is the anchor itself.
        let compounds = parts.split(|c| matches!(c, Component::Combinator(_)));
        for (i, (compound, way)) in compounds.zip(ways).enumerate() {
            let compound: Vec<&Component<Selectors>> = compound.iter().collect();
            let mut path = anchored(way);
            path.own = keys[i].own;
            if keys[i].outer != 0 {
                path.outer = keys[i].outer;
            }
            self.compound(&compound, &path, depth);
        }
    }
}

// ----- applying changes -----

/// Bits per node for the elements a restyle has to visit.
#[derive(Default)]
pub(crate) struct Marks {
    /// To be styled again.
    pub dirty: Bits,
    /// To be styled with everything below, as if new.
    pub fresh: Bits,
    /// On the way from the root to a marked element.
    pub path: Bits,
    /// Parent and child for each element in `path`.
    pub links: PageVec<(u32, u32)>,
    /// Paths go up the flat tree.
    pub flat: bool,
}

impl Marks {
    pub fn new(capacity: usize, flat: bool) -> Self {
        Marks {
            flat,
            dirty: Bits::with_capacity(capacity),
            fresh: Bits::default(),
            path: Bits::with_capacity(capacity),
            links: PageVec::new(),
        }
    }

    pub fn mark(&mut self, doc: &Document, id: NodeId) {
        if !self.dirty.set(id.index()) {
            return;
        }
        let mut cur = id;
        while self.path.set(cur.index()) {
            let Some(p) = parent_element(doc, self.flat, cur) else {
                break;
            };
            self.links.push((p.index() as u32, cur.index() as u32));
            cur = p;
        }
    }
}

/// A set of buckets; 0 stands for every element.
#[derive(Default)]
struct Buckets(Option<Bits>);

impl Buckets {
    fn add(&mut self, b: u32) {
        self.0.get_or_insert_default().set(b as usize);
    }
    fn is_empty(&self) -> bool {
        self.0.is_none()
    }
}

/// Subjects by region.
#[derive(Default)]
struct Wanted {
    own: Buckets,
    next: Buckets,
    later: Buckets,
    earlier: Buckets,
    below: Buckets,
    /// All elements below those that are below.
    via: Buckets,
    below_next: Buckets,
    below_later: Buckets,
    below_earlier: Buckets,
    any: bool,
}

impl Wanted {
    /// Adds the subjects of a dependency for a part of its region.
    fn add(&mut self, region: Region, d: &Dep) {
        self.any = true;
        if d.via != 0 {
            return self.via.add(d.via);
        }
        let subject = d.subject;
        let below = region >> BELOW;
        for (r, bit, set) in [
            (region, SELF, &mut self.own),
            (region, NEXT, &mut self.next),
            (region, LATER, &mut self.later),
            (region, EARLIER, &mut self.earlier),
            (below, SELF, &mut self.below),
            (below, NEXT, &mut self.below_next),
            (below, LATER, &mut self.below_later),
            (below, EARLIER, &mut self.below_earlier),
        ] {
            if r & bit != 0 {
                set.add(subject);
            }
        }
    }
}

/// Turns changes into marks.
pub(crate) struct Invalidator<'a> {
    pub doc: &'a Document,
    pub rules: &'a RuleSet,
    pub deps: &'a Deps,
    pub atoms: &'a mut AtomCache,
    pub marks: &'a mut Marks,
    pub root: NodeId,
    anywhere: Buckets,
    /// Parents for which `:has()` was already considered.
    has_done: HashSet<NodeId>,
    /// An element and the buckets of it and its ancestors.
    around: (Option<NodeId>, Vec<u32>),
    /// Kept for its memory.
    own: Vec<u32>,
    /// A host and its shadow root: the dependencies are those on the host of
    /// a tree, and what is below it is in that tree.
    pub host: Option<(NodeId, NodeId)>,
    pub other: OtherTrees,
}

/// What may match differently in other trees than that of the change.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct OtherTrees {
    /// All that slots of the tree show.
    pub slotted: bool,
    /// All parts in shadow trees of the tree.
    pub parts: bool,
}

/// Elements that changed in the same way.
#[derive(Clone, Copy)]
enum Changed {
    One(NodeId),
    /// The children from the first on and before the second.
    Children(NodeId, Option<NodeId>, Option<NodeId>),
}

impl<'a> Invalidator<'a> {
    pub fn new(
        doc: &'a Document,
        rules: &'a RuleSet,
        deps: &'a Deps,
        atoms: &'a mut AtomCache,
        marks: &'a mut Marks,
        root: NodeId,
    ) -> Self {
        Invalidator {
            doc,
            rules,
            deps,
            atoms,
            marks,
            root,
            anywhere: Buckets::default(),
            has_done: HashSet::new(),
            around: (None, Vec::new()),
            own: Vec::new(),
            host: None,
            other: OtherTrees::default(),
        }
    }

    /// Where to find what is below an element.
    fn below(&self, id: NodeId) -> NodeId {
        match self.host {
            Some((host, root)) if host == id => root,
            _ => id,
        }
    }

    /// Notes a subject that is in another tree.
    fn is_elsewhere(&mut self, d: &Dep) -> bool {
        self.other.slotted |= d.subject == SLOTTED;
        self.other.parts |= d.subject == PARTS;
        d.subject >= PARTS
    }

    fn has(&mut self, id: NodeId, set: &Buckets) -> bool {
        let Some(bits) = &set.0 else { return false };
        let mut found = bits.get(0);
        if !found {
            self.atoms
                .buckets(self.rules, self.doc, id, |b| found |= bits.get(b as usize));
        }
        found
    }

    fn mark_if(&mut self, id: NodeId, set: &Buckets) {
        // The top of a shadow tree is no element.
        if self.has(id, set) && self.doc.is_element(id) {
            self.marks.mark(self.doc, id);
        }
    }

    fn mark_below(&mut self, id: NodeId, set: &Buckets) {
        if set.is_empty() {
            return;
        }
        let doc = self.doc;
        for n in doc.descendants(self.below(id)) {
            if doc.is_element(n) {
                self.mark_if(n, set);
            }
        }
    }

    fn mark_beneath(&mut self, id: NodeId, w: &Wanted) {
        self.mark_below(id, &w.below);
        if w.via.is_empty() {
            return;
        }
        let doc = self.doc;
        let id = self.below(id);
        let after = |mut n: NodeId| loop {
            if n == id {
                return None;
            }
            if let Some(next) = doc.next_element_sibling(n) {
                return Some(next);
            }
            n = doc.parent(n)?;
        };
        let mut cur = doc.first_element_child(id);
        while let Some(n) = cur {
            cur = if self.has(n, &w.via) {
                let mut all = Buckets::default();
                all.add(0);
                self.mark_below(n, &all);
                after(n)
            } else {
                doc.first_element_child(n).or_else(|| after(n))
            };
        }
    }

    /// Whether an element at this place can be inside of `bucket`.
    fn is_inside(&mut self, parent: Option<NodeId>, bucket: u32) -> bool {
        let Some(parent) = parent.filter(|_| bucket != 0) else {
            return bucket == 0;
        };
        if self.around.0 != Some(parent) {
            let mut all = take(&mut self.around.1);
            all.clear();
            let doc = self.doc;
            for n in std::iter::once(parent).chain(doc.ancestors(parent)) {
                self.atoms.buckets(self.rules, doc, n, |b| all.push(b));
            }
            all.sort_unstable();
            all.dedup();
            self.around = (Some(parent), all);
        }
        self.around.1.binary_search(&bucket).is_ok()
    }

    fn apply(&mut self, at: Changed, deps: &[Dep]) {
        if deps.is_empty() {
            return;
        }
        let doc = self.doc;
        let mut wanted = Wanted::default();
        // What only happens if an element has a certain name.
        let mut named: HashMap<u32, Wanted> = HashMap::new();
        let mut names = Buckets::default();
        let (from, until) = match at {
            Changed::One(node) => {
                let mut own = take(&mut self.own);
                own.clear();
                self.atoms.buckets(self.rules, doc, node, |b| own.push(b));
                let parent = doc.parent_element(node);
                for d in deps {
                    if d.own != 0 && !own.contains(&d.own) || !self.is_inside(parent, d.outer) {
                        continue;
                    }
                    if self.is_elsewhere(d) {
                        continue;
                    }
                    if d.region & ANYWHERE != 0 {
                        self.anywhere.add(d.subject);
                    } else if d.up == 0 {
                        wanted.add(d.region, d);
                    } else {
                        self.apply_up(node, d);
                    }
                }
                self.own = own;
                return self.apply_wanted(at, &wanted);
            }
            Changed::Children(parent, from, until) => {
                // Positions inside `:has()` only change with the structure, and
                // then `structure` looks at every `:has()`.
                for d in deps {
                    let own = d.region & (SELF | SELF << BELOW);
                    let region = match d.own {
                        0 => d.region,
                        // These come below.
                        _ => d.region & !own,
                    };
                    if !self.is_inside(Some(parent), d.outer) {
                        continue;
                    }
                    if self.is_elsewhere(d) {
                        continue;
                    }
                    if d.region & ANYWHERE != 0 {
                        self.anywhere.add(d.subject);
                    } else if d.up == 0 {
                        if region != 0 {
                            wanted.add(region, d);
                        }
                        if region != d.region {
                            named.entry(d.own).or_default().add(own, d);
                            names.add(d.own);
                        }
                    }
                }
                (from, until)
            }
        };
        if !names.is_empty() {
            let mut cur = from;
            while let Some(n) = cur.filter(|n| Some(*n) != until) {
                if self.has(n, &names) {
                    let mut own = Vec::new();
                    self.atoms.buckets(self.rules, doc, n, |b| own.push(b));
                    for w in own.iter().filter_map(|b| named.get(b)) {
                        self.mark_if(n, &w.own);
                        self.mark_beneath(n, w);
                    }
                }
                cur = doc.next_element_sibling(n);
            }
        }
        self.apply_wanted(at, &wanted);
    }

    fn apply_wanted(&mut self, at: Changed, w: &Wanted) {
        if !w.any {
            return;
        }
        let doc = self.doc;
        let after = |n| std::iter::successors(n, |&n| doc.next_element_sibling(n));
        match at {
            Changed::One(node) => {
                self.mark_if(node, &w.own);
                self.mark_beneath(node, w);
                if let Some(next) = doc.next_element_sibling(node) {
                    self.mark_if(next, &w.next);
                    self.mark_below(next, &w.below_next);
                }
                if !(w.later.is_empty() && w.below_later.is_empty()) {
                    for n in after(doc.next_element_sibling(node)) {
                        self.mark_if(n, &w.later);
                        self.mark_below(n, &w.below_later);
                    }
                }
                if !(w.earlier.is_empty() && w.below_earlier.is_empty()) {
                    let first = doc.parent(node).and_then(|p| doc.first_element_child(p));
                    for n in after(first).take_while(|&n| n != node) {
                        self.mark_if(n, &w.earlier);
                        self.mark_below(n, &w.below_earlier);
                    }
                }
            }
            Changed::Children(parent, from, until) => {
                for n in after(from).take_while(|&n| Some(n) != until) {
                    self.mark_if(n, &w.own);
                    self.mark_beneath(n, w);
                }
                // Siblings of many siblings: all of them.
                let siblings = [&w.next, &w.later, &w.earlier];
                if siblings.iter().any(|s| !s.is_empty()) {
                    for n in after(doc.first_element_child(parent)) {
                        siblings.iter().for_each(|s| self.mark_if(n, s));
                    }
                }
                for s in [&w.below_next, &w.below_later, &w.below_earlier] {
                    self.mark_below(parent, s);
                }
            }
        }
    }

    /// Follows a dependency out of `:has()`, then on to the subject.
    fn apply_up(&mut self, node: NodeId, d: &Dep) {
        let doc = self.doc;
        let mut anchor = Buckets::default();
        anchor.add(d.anchor);
        let mut wanted = Wanted::default();
        wanted.add(d.region, d);
        let only_below = d.region == SELF << BELOW;
        let mut path: Vec<NodeId> = doc.ancestors(node).filter(|&n| doc.is_element(n)).collect();
        if d.up & BEFORE != 0 {
            let levels: &[NodeId] = if d.up & ANCESTORS != 0 { &path } else { &[] };
            for &n in [node].iter().chain(levels) {
                if let Some(parent) = doc.parent(n) {
                    self.apply_before(parent, Some(n), &anchor, &wanted);
                }
            }
        }
        if d.up & ANCESTORS != 0 {
            path.reverse();
            for n in path {
                if self.has(n, &anchor) {
                    self.apply_wanted(Changed::One(n), &wanted);
                    if only_below {
                        // Everything further in was below this one.
                        break;
                    }
                }
            }
        }
    }

    /// The same for anchors among the children before `until`.
    fn apply_before(
        &mut self,
        parent: NodeId,
        until: Option<NodeId>,
        anchor: &Buckets,
        wanted: &Wanted,
    ) {
        let doc = self.doc;
        let mut cur = doc.first_element_child(parent);
        let mut hits = 0;
        while let Some(n) = cur.filter(|n| Some(*n) != until) {
            if self.has(n, anchor) {
                self.apply_wanted(Changed::One(n), wanted);
                hits += 1;
                if hits > 16 {
                    let rest = doc.next_element_sibling(n);
                    return self.apply_wanted(Changed::Children(parent, rest, until), wanted);
                }
            }
            cur = doc.next_element_sibling(n);
        }
    }

    // ----- the kinds of change -----

    /// An attribute got another value.
    pub fn attribute(&mut self, node: NodeId, name: &str, old: Option<&str>) {
        let doc = self.doc;
        let new = doc.attr_by_name(node, name);
        if old.is_some() && old == new {
            return;
        }
        self.marks.mark(doc, node);
        self.renamed(node, name, old, new);
        // `dir` takes text out of the scan of an element around, or puts it
        // back, and a control takes its direction from its value.
        if name.eq_ignore_ascii_case("dir") {
            if let Some(p) = doc.parent(node) {
                self.direction(p);
            }
        } else if matches!(doc.tag(node), Some(a::INPUT | a::TEXTAREA))
            && (name.eq_ignore_ascii_case("value") || name.eq_ignore_ascii_case("type"))
        {
            if let Some(d) = self.deps.attrs.get("dir") {
                self.apply(Changed::One(node), d);
            }
        }
        // Selectors have the name without the prefix.
        if let Some((_, local)) = name.split_once(':') {
            if let Some(d) = self.deps.attrs.get(local) {
                self.apply(Changed::One(node), d);
            }
        }
    }

    /// It is known by now, and `:defined`.
    pub fn defined(&mut self, node: NodeId) {
        let deps = self.deps;
        self.marks.mark(self.doc, node);
        if let Some(d) = deps.attrs.get(DEFINED) {
            self.apply(Changed::One(node), d);
        }
    }

    fn renamed(&mut self, node: NodeId, name: &str, old: Option<&str>, new: Option<&str>) {
        let deps = self.deps;
        let at = Changed::One(node);
        if let Some(d) = deps.attrs.get(name) {
            self.apply(at, d);
        } else if name.bytes().any(|b| b.is_ascii_uppercase()) {
            if let Some(d) = deps.attrs.get(&*name.to_ascii_lowercase()) {
                self.apply(at, d);
            }
        }
        let map = match name {
            "class" => &deps.classes,
            "id" => &deps.ids,
            _ => return self.table_attribute(node, name),
        };
        if map.is_empty() {
            return;
        }
        let split = |v: Option<&str>| -> Vec<Box<str>> {
            let v = v.unwrap_or("");
            if name == "id" {
                return vec![self.rules.fold(v)];
            }
            v.split_ascii_whitespace()
                .map(|c| self.rules.fold(c))
                .collect()
        };
        let (old, new) = (split(old), split(new));
        let gone = old.iter().filter(|c| !new.contains(c));
        for c in gone.chain(new.iter().filter(|c| !old.contains(c))) {
            if let Some(d) = map.get(c) {
                self.apply(at, d);
            }
        }
    }

    /// Some attributes of a table are hints for its cells.
    fn table_attribute(&mut self, node: NodeId, name: &str) {
        let doc = self.doc;
        let is_table = doc.tag(node) == Some(a::TABLE);
        if !is_table || !doc.atom(name).is_some_and(crate::hints::styles_cells) {
            return;
        }
        for n in doc.descendants(node) {
            if matches!(doc.tag(n), Some(a::TD | a::TH)) {
                self.marks.mark(doc, n);
            }
        }
    }

    pub fn state(&mut self, node: NodeId, changed: ElementState) {
        let deps = self.deps;
        for i in changed.bits() {
            self.apply(Changed::One(node), &deps.states[i]);
        }
    }

    /// The text or the number of children of an element changed.
    pub fn content(&mut self, parent: NodeId) {
        let deps = self.deps;
        self.apply(Changed::One(parent), &deps.empty);
        // The text decides about the direction of what is around.
        self.direction(parent);
    }

    /// What is in `node` may give the element that it is in, or one around,
    /// another direction.
    fn direction(&mut self, node: NodeId) {
        let (doc, deps) = (self.doc, self.deps);
        if let Some(d) = deps.attrs.get("dir") {
            let mut around = std::iter::once(node).chain(doc.ancestors(node));
            if let Some(n) = around.find(|n| has_auto_direction(doc, *n)) {
                self.apply(Changed::One(n), d);
            }
        }
    }

    /// Something else is in the slot.
    pub fn slotted(&mut self, slot: NodeId) {
        let deps = self.deps;
        self.marks.mark(self.doc, slot);
        if let Some(d) = deps.attrs.get(HAS_SLOTTED) {
            self.apply(Changed::One(slot), d);
        }
    }

    /// An element was inserted at `node`, or removed before `next`. With
    /// neither, all children may have moved.
    pub fn children(&mut self, parent: NodeId, node: Option<NodeId>, next: Option<Option<NodeId>>) {
        let (doc, deps) = (self.doc, self.deps);
        self.content(parent);
        let first = doc.first_element_child(parent);
        let range = |from, until| Changed::Children(parent, from, until);
        let (before, after) = match (node, next) {
            (Some(n), _) => {
                let next = doc.next_element_sibling(n);
                for e in [next, doc.prev_element_sibling(n)].into_iter().flatten() {
                    self.apply(Changed::One(e), &deps.edge);
                }
                if let Some(e) = next {
                    self.apply(Changed::One(e), &deps.adjacent);
                }
                (range(first, Some(n)), range(next, None))
            }
            (None, Some(next)) => {
                let next = next.and_then(|n| match doc.is_element(n) {
                    true => Some(n),
                    false => doc.next_element_sibling(n),
                });
                for e in [first, doc.last_element_child(parent)]
                    .into_iter()
                    .flatten()
                {
                    self.apply(Changed::One(e), &deps.edge);
                }
                if let Some(e) = next {
                    self.apply(Changed::One(e), &deps.adjacent);
                }
                (range(first, next), range(next, None))
            }
            (None, None) => {
                let all = range(first, None);
                self.apply(all, &deps.edge);
                self.apply(all, &deps.adjacent);
                (all, all)
            }
        };
        self.apply(before, &deps.backward);
        self.apply(after, &deps.forward);
        self.apply(after, &deps.later);
        // A first legend may have come or gone.
        if doc.tag(parent) == Some(a::FIELDSET) {
            if let Some(d) = deps.attrs.get("disabled") {
                self.apply(Changed::One(parent), d);
            }
        }
        if !deps.has.is_empty() && self.has_done.insert(parent) {
            self.structure(parent);
        }
    }

    /// The children of an element changed; looks at every `:has()`.
    fn structure(&mut self, parent: NodeId) {
        let deps = self.deps;
        for d in &deps.has {
            if !self.is_inside(Some(parent), d.outer) {
                continue;
            }
            if self.is_elsewhere(d) {
                continue;
            }
            if d.region & ANYWHERE != 0 {
                self.anywhere.add(d.subject);
                continue;
            }
            let mut anchor = Buckets::default();
            anchor.add(d.anchor);
            let mut wanted = Wanted::default();
            wanted.add(d.region, d);
            if d.up & BEFORE != 0 {
                self.apply_before(parent, None, &anchor, &wanted);
            }
            if d.up & ANCESTORS != 0 {
                if self.has(parent, &anchor) {
                    self.apply_wanted(Changed::One(parent), &wanted);
                }
                self.apply_up(parent, d);
            }
        }
    }

    /// Marks what could be anywhere in the tree.
    pub fn finish(mut self) -> OtherTrees {
        let set = take(&mut self.anywhere);
        if !set.is_empty() {
            self.mark_if(self.root, &set);
            self.mark_below(self.root, &set);
        }
        self.other
    }
}
