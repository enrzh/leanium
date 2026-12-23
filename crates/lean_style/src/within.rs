//! `@scope`: rules for what is inside of some elements and not inside of
//! others in there.

use std::cell::Cell;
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

struct Walk<'w> {
    all: &'w [Within],
    steps: Cell<u32>,
}

impl Walk<'_> {
    fn is_over(&self) -> bool {
        self.steps.set(self.steps.get() + 1);
        self.steps.get() > MAX_STEPS
    }
}

/// Calls `hit` with the scoping roots around an element that is in scope, the
/// nearest first, and how far away they are, until it returns true.
fn find_root<'a, const FLAT: bool>(
    walk: &Walk,
    n: u32,
    from: Step<'a, FLAT>,
    cx: &mut MatchingContext,
    hit: &mut dyn FnMut(Step<'a, FLAT>, u32, &mut MatchingContext) -> bool,
) -> bool {
    let Some(w) = walk.all.get(n as usize).filter(|w| !w.dead) else {
        return false;
    };
    let mut at = Some(from);
    let mut hops = 0;
    while let Some(root) = at {
        if walk.is_over() {
            return false;
        }
        at = root.up();
        let is_owner = match w.owner {
            _ if w.start.is_some() => true,
            Some(o) => o == root.element.id,
            None => at.is_none(),
        };
        let fits = |outer: Option<Step<'a, FLAT>>, cx: &mut MatchingContext| {
            w.start.as_ref().is_none_or(|l| root.matches(l, outer, cx))
        };
        let is_root = is_owner
            && match w.parent {
                0 => fits(None, cx),
                p => find_root(walk, p, root, cx, &mut |outer, _, cx| fits(Some(outer), cx)),
            };
        if is_root && !is_cut_off(walk, w, from, root, cx) && hit(root, hops, cx) {
            return true;
        }
        hops += 1;
    }
    false
}

/// Whether there is a limit between an element and the scoping root.
fn is_cut_off<const FLAT: bool>(
    walk: &Walk,
    w: &Within,
    from: Step<FLAT>,
    root: Step<FLAT>,
    cx: &mut MatchingContext,
) -> bool {
    let Some(end) = &w.end else { return false };
    let mut at = Some(from);
    while let Some(e) = at.filter(|e| e.element.id != root.element.id) {
        if walk.is_over() || e.matches(end, Some(root), cx) {
            return true;
        }
        at = e.up();
    }
    false
}

/// Matches a rule in an `@scope`. Returns how far away the scoping root is.
pub(crate) fn match_rule<const FLAT: bool>(
    all: &[Within],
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
    let mut found = None;
    let steps = Cell::new(0);
    find_root(
        &Walk { all, steps },
        rule.scope,
        from,
        cx,
        &mut |root, hops, cx| {
            let is_match = cx.nest_for_scope(Some(root.element.opaque()), |cx| {
                matches_selector(&rule.selector, 0, Some(&rule.hashes), element, cx)
            });
            found = is_match.then_some(hops);
            is_match
        },
    );
    found
}
