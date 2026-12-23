//! `@scope`: rules for what is inside of some elements and not inside of
//! others in there.

use std::sync::Arc;

use lean_dom::NodeId;
use selectors::matching::matches_selector;
use selectors::Element;
use selectors::SelectorList;

use crate::rules::Rule;
use crate::selector::{uses, ElementRef, Selectors};

type MatchingContext<'a> = selectors::context::MatchingContext<'a, Selectors>;

/// An `@scope` rule as written.
pub(crate) struct ScopeCondition {
    /// The one around it; 0 is none.
    pub parent: u16,
    /// What the scoping root matches; without it, the root is the element that
    /// the style sheet is in.
    pub start: Option<SelectorList<Selectors>>,
    /// What is out of scope again.
    pub end: Option<SelectorList<Selectors>>,
}

/// An `@scope` rule of the sheets in use.
#[derive(Clone, Default)]
pub(crate) struct Within {
    parent: u32,
    pub start: Option<SelectorList<Selectors>>,
    pub end: Option<SelectorList<Selectors>>,
    /// The scoping root if there is no `start`. Without one, it is the top of
    /// the tree, or its host.
    owner: Option<NodeId>,
    /// Nothing is in scope.
    dead: bool,
}

/// Those of all sheets. The first stands for no scope at all.
pub(crate) type Scopes = Arc<Vec<Within>>;

/// Adds those of a sheet in this element. Returns what to add to their
/// numbers, which start at 1.
pub(crate) fn add(all: &mut Scopes, new: &[ScopeCondition], owner: Option<NodeId>) -> u32 {
    let all = Arc::make_mut(all);
    if new.is_empty() {
        return 0;
    }
    if all.is_empty() {
        all.push(Within::default());
    }
    let before = all.len() as u32 - 1;
    all.extend(new.iter().map(|s| Within {
        parent: match s.parent {
            0 => 0,
            p => before + p as u32,
        },
        start: s.start.clone(),
        end: s.end.clone(),
        owner,
        dead: false,
    }));
    before
}

impl Within {
    pub fn selectors(&self) -> impl Iterator<Item = &selectors::parser::Selector<Selectors>> {
        let lists = [&self.start, &self.end];
        lists.into_iter().flatten().flat_map(|l| l.slice())
    }

    pub fn uses(&self) -> (bool, bool) {
        let each = self.selectors().map(uses);
        each.fold((false, false), |a, b| (a.0 | b.0, a.1 | b.1))
    }
}

/// Makes those that use `:has()` match nothing.
pub(crate) fn drop_has(all: &mut Scopes) {
    if all.iter().any(|w| w.uses().0) {
        for w in Arc::make_mut(all) {
            w.dead |= w.uses().0;
        }
    }
}

/// Calls `f` for the scope at `n` and those around it.
pub(crate) fn for_each_around(all: &[Within], n: u32, mut f: impl FnMut(&Within)) {
    let mut at = n;
    while let Some(w) = all.get(at as usize).filter(|_| at != 0) {
        f(w);
        at = w.parent;
    }
}

/// An element on the way up in the tree of the rules. The host is on top.
#[derive(Clone, Copy)]
struct Step<'a, const FLAT: bool> {
    element: ElementRef<'a, FLAT>,
    is_host: bool,
}

impl<const FLAT: bool> Step<'_, FLAT> {
    fn key(self) -> u32 {
        (self.element.id.index() as u32) << 1 | self.is_host as u32
    }

    /// The one on the way up with this key.
    fn at(self, key: u32) -> Self {
        let id = NodeId::from_index(key as usize >> 1);
        Step {
            element: ElementRef {
                id: id.unwrap_or(self.element.id),
                ..self.element
            },
            is_host: key & 1 != 0,
        }
    }

    fn up(self) -> Option<Self> {
        if self.is_host {
            return None;
        }
        let (element, is_host) = match self.element.parent_element() {
            Some(p) => (p, false),
            None if FLAT => (self.element.containing_shadow_host()?, true),
            None => return None,
        };
        Some(Step { element, is_host })
    }

    fn matches(
        self,
        list: &SelectorList<Selectors>,
        scope: Option<Self>,
        cx: &mut MatchingContext,
    ) -> bool {
        let scope = scope.map(|s| s.element.opaque());
        cx.nest_for_scope_condition(scope, |cx| {
            cx.with_featureless(self.is_host, |cx| {
                let one = |s| matches_selector(s, 0, None, self.element, cx);
                list.slice().iter().any(one)
            })
        })
    }
}

/// Elements looked at for one rule and one element. Beyond that, which takes a
/// deep tree and scopes in each other, nothing is in scope.
const MAX_STEPS: u32 = 1 << 16;

/// What is known about a scope at an element: where its nearest root is.
#[derive(Clone, Copy, Default)]
struct Known {
    /// The scope; 0 for an empty place.
    scope: u32,
    /// The element, times 2, plus 1 if it is there as the host.
    at: u32,
    /// The root in the same form, or [`NO_ROOT`], and how far away it is.
    root: u32,
    hops: u32,
    /// Whether there is a limit before the root.
    cut: Option<bool>,
}

const NO_ROOT: u32 = u32::MAX;
const PLACES: usize = 1 << 12;

/// The nearest scoping roots of the elements looked at last. Those of an
/// element are mostly the ones of its parent, so that nobody has to walk up the
/// tree for every rule. It is of a fixed size: what has lost its place is found
/// out again.
#[derive(Default)]
pub(crate) struct RootCache(Vec<Known>);

impl RootCache {
    fn place(scope: u32, at: u32) -> usize {
        let h = (at ^ scope.rotate_left(20)).wrapping_mul(0x9e37_79b1);
        (h >> 20) as usize % PLACES
    }

    #[inline]
    fn get(&self, scope: u32, at: u32) -> Option<Known> {
        let known = self.0.get(Self::place(scope, at))?;
        (known.scope == scope && known.at == at).then_some(*known)
    }

    fn put(&mut self, known: Known) {
        if self.0.is_empty() {
            self.0.resize(PLACES, Known::default());
        }
        self.0[Self::place(known.scope, known.at)] = known;
    }
}

/// A scoping root and how far away it is.
type Root<'a, const FLAT: bool> = (Step<'a, FLAT>, u32);

struct Walk<'w> {
    all: &'w [Within],
    known: &'w mut RootCache,
    steps: u32,
}

impl Walk<'_> {
    fn is_over(&mut self) -> bool {
        self.steps += 1;
        self.steps > MAX_STEPS
    }

    /// The nearest root of scope `n`, whatever its limits say, which may be the
    /// element itself.
    fn nearest<'a, const FLAT: bool>(
        &mut self,
        n: u32,
        from: Step<'a, FLAT>,
        cx: &mut MatchingContext,
    ) -> Option<Root<'a, FLAT>> {
        if let Some(k) = self.known.get(n, from.key()) {
            return (k.root != NO_ROOT).then(|| (from.at(k.root), k.hops));
        }
        let all = self.all;
        let w = all.get(n as usize).filter(|w| !w.dead)?;
        let mut found = None;
        let mut at = Some(from);
        // How many of those on the way are not known yet.
        let mut passed = 0;
        while let Some(e) = at {
            if self.is_over() {
                return None;
            }
            if let Some(k) = self.known.get(n, e.key()) {
                found = (k.root != NO_ROOT).then(|| (e.at(k.root), passed + k.hops));
                break;
            }
            at = e.up();
            passed += 1;
            if self.is_root(w, e, at.is_none(), cx) {
                found = Some((e, passed - 1));
                break;
            }
        }
        let mut at = Some(from);
        for i in 0..passed {
            let Some(e) = at else { break };
            self.known.put(Known {
                scope: n,
                at: e.key(),
                root: found.map_or(NO_ROOT, |r| r.0.key()),
                hops: found.map_or(0, |r| r.1 - i),
                cut: None,
            });
            at = e.up();
        }
        found
    }

    /// Whether an element is a root of the scope.
    fn is_root<const FLAT: bool>(
        &mut self,
        w: &Within,
        e: Step<FLAT>,
        is_top: bool,
        cx: &mut MatchingContext,
    ) -> bool {
        let is_owner = match w.owner {
            _ if w.start.is_some() => true,
            Some(o) => o == e.element.id,
            None => is_top,
        };
        let fits = |outer: Option<Step<FLAT>>, cx: &mut MatchingContext| {
            w.start.as_ref().is_none_or(|l| e.matches(l, outer, cx))
        };
        is_owner
            && match w.parent {
                0 => fits(None, cx),
                p => self.any_root(p, e, cx, |outer, _, cx| fits(Some(outer), cx)),
            }
    }

    /// Calls `hit` with the scoping roots around an element that is in scope,
    /// the nearest first, and how far away they are, until it returns true.
    fn any_root<'a, const FLAT: bool>(
        &mut self,
        n: u32,
        from: Step<'a, FLAT>,
        cx: &mut MatchingContext,
        mut hit: impl FnMut(Step<'a, FLAT>, u32, &mut MatchingContext) -> bool,
    ) -> bool {
        let mut next = self.nearest(n, from, cx);
        let mut is_nearest = true;
        while let Some((root, hops)) = next {
            if !self.is_cut_off(n, from, root, is_nearest, cx) && hit(root, hops, cx) {
                return true;
            }
            is_nearest = false;
            next = root.up().and_then(|e| self.nearest(n, e, cx));
            next = next.map(|(root, more)| (root, hops + 1 + more));
        }
        false
    }

    /// Whether there is a limit between an element and a scoping root.
    fn is_cut_off<const FLAT: bool>(
        &mut self,
        n: u32,
        from: Step<FLAT>,
        root: Step<FLAT>,
        is_nearest: bool,
        cx: &mut MatchingContext,
    ) -> bool {
        let all = self.all;
        let Some(end) = all.get(n as usize).and_then(|w| w.end.as_ref()) else {
            return false;
        };
        let mut cut = false;
        let mut passed = 0;
        let mut at = Some(from);
        while let Some(e) = at.filter(|e| e.key() != root.key()) {
            if self.is_over() {
                return true;
            }
            let known = self.known.get(n, e.key()).filter(|_| is_nearest);
            if let Some(known) = known.and_then(|k| k.cut) {
                cut = known;
                break;
            }
            passed += 1;
            if e.matches(end, Some(root), cx) {
                cut = true;
                break;
            }
            at = e.up();
        }
        if is_nearest {
            let mut at = Some(from);
            for _ in 0..passed {
                let Some(e) = at else { break };
                if let Some(known) = self.known.get(n, e.key()) {
                    let cut = Some(cut);
                    self.known.put(Known { cut, ..known });
                }
                at = e.up();
            }
        }
        cut
    }
}

/// Matches a rule in an `@scope`. Returns how far away the scoping root is.
pub(crate) fn match_rule<const FLAT: bool>(
    all: &[Within],
    known: &mut RootCache,
    rule: &Rule,
    element: ElementRef<FLAT>,
    cx: &mut MatchingContext,
) -> Option<u32> {
    // The place in the tree of the rules that the element is shown at.
    let mut from = Step {
        element,
        is_host: cx.featureless(),
    };
    if FLAT && (rule.selector.is_part() || rule.selector.is_slotted()) {
        loop {
            let e = from.element;
            from.element = match rule.selector.is_slotted() {
                true => e.assigned_slot()?,
                false => e.containing_shadow_host()?,
            };
            let host = from.element.containing_shadow_host();
            if host.map(|h| h.opaque()) == cx.current_host {
                break;
            }
        }
    }
    let mut walk = Walk {
        all,
        known,
        steps: 0,
    };
    let fits = |root: Option<Step<FLAT>>, cx: &mut MatchingContext| {
        cx.nest_for_scope(root.map(|r| r.element.opaque()), |cx| {
            matches_selector(&rule.selector, 0, Some(&rule.hashes), element, cx)
        })
    };
    let mut found = None;
    // Most selectors do not ask for the root, and most do not match.
    if rule.by_root || fits(None, cx) {
        walk.any_root(rule.scope, from, cx, |root, hops, cx| {
            let is_match = !rule.by_root || fits(Some(root), cx);
            found = is_match.then_some(hops);
            is_match
        });
    }
    found
}
