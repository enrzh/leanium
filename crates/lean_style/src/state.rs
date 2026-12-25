//! Element states that are not in the document: hover, focus, checkedness.

use std::ops::{BitOr, BitOrAssign};

use lean_dom::{atoms as a, Atom, Document, NodeId};

use crate::restyle::StyleChange;

/// A set of element states.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ElementState(u16);

impl ElementState {
    /// No state.
    pub const NONE: Self = Self(0);
    /// `:hover`: the pointer is over the element or a descendant.
    pub const HOVER: Self = Self(1);
    /// `:active`: the element or a descendant is being pressed.
    pub const ACTIVE: Self = Self(1 << 1);
    /// `:focus`.
    pub const FOCUS: Self = Self(1 << 2);
    /// `:focus-visible`.
    pub const FOCUS_VISIBLE: Self = Self(1 << 3);
    /// `:focus-within`: the element or a descendant has focus.
    pub const FOCUS_WITHIN: Self = Self(1 << 4);
    /// `:target`.
    pub const TARGET: Self = Self(1 << 5);
    /// `:checked`, whatever the attributes say.
    pub const CHECKED: Self = Self(1 << 6);
    /// Not `:checked`, whatever the attributes say.
    pub const UNCHECKED: Self = Self(1 << 7);

    /// `:modal`: a dialog that was opened with `showModal()`. Set by
    /// [`ElementStates::set_top_layer`].
    pub const MODAL: Self = Self(1 << 8);
    /// `:popover-open`: a popover that is shown. Set by
    /// [`ElementStates::set_top_layer`].
    pub const POPOVER_OPEN: Self = Self(1 << 9);

    /// `:user-valid`: valid, and the user has changed it or tried to submit
    /// it. Set by [`ElementStates::set_user_validity`].
    pub const USER_VALID: Self = Self(1 << 10);
    /// `:user-invalid`: the same for one that is not valid.
    pub const USER_INVALID: Self = Self(1 << 11);

    /// `:fullscreen`: the element fills the screen, or is a shadow host with
    /// such an element inside. Set by [`ElementStates::set_top_layer`], or by
    /// [`ElementStates::set`] for a host and for elements below the topmost.
    pub const FULLSCREEN: Self = Self(1 << 12);

    /// `:indeterminate` of a checkbox, which only scripts can set.
    pub const INDETERMINATE: Self = Self(1 << 13);

    pub(crate) const COUNT: usize = 14;

    /// Whether all states in `other` are set.
    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether no state is set.
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// This set with `other` added or removed.
    pub fn with(self, other: Self, on: bool) -> Self {
        if on {
            Self(self.0 | other.0)
        } else {
            Self(self.0 & !other.0)
        }
    }

    /// The states that differ between two sets.
    pub fn difference(self, other: Self) -> Self {
        Self(self.0 ^ other.0)
    }

    pub(crate) fn meets(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    /// Positions of the states that are set.
    pub(crate) fn bits(self) -> impl Iterator<Item = usize> {
        (0..Self::COUNT).filter(move |i| self.0 & (1 << i) != 0)
    }
}

impl BitOr for ElementState {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}
impl BitOrAssign for ElementState {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

/// The states of a document's elements, for
/// [`StyleContext::states`](crate::StyleContext::states).
///
/// Only elements with a state take space. While a table is supplied,
/// `:checked`, `:disabled` and `:enabled` follow the attributes, and
/// `:checked` can be overridden here; without a table no state pseudo-class
/// matches. `:visited` never matches, so pages cannot read the history.
///
/// The `set_*` methods return the changes to pass to
/// [`StyleMap::restyle`](crate::StyleMap::restyle).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ElementStates {
    /// Sorted by node.
    entries: Vec<(NodeId, ElementState)>,
    /// The top layer, the topmost element last.
    top: Vec<NodeId>,
    /// The same elements in another order, to find one.
    in_top: Vec<NodeId>,
}

impl ElementStates {
    /// An empty table.
    pub fn new() -> Self {
        Self::default()
    }

    fn find(&self, node: NodeId) -> Result<usize, usize> {
        self.entries
            .binary_search_by_key(&node.index(), |e| e.0.index())
    }

    /// The states of an element.
    pub fn get(&self, node: NodeId) -> ElementState {
        self.find(node)
            .map_or(ElementState::NONE, |i| self.entries[i].1)
    }

    /// Replaces an element's states. Returns the change, if there is one.
    pub fn set(&mut self, node: NodeId, state: ElementState) -> Option<StyleChange> {
        let old = self.get(node);
        match (self.find(node), state.is_empty()) {
            (Ok(i), true) => drop(self.entries.remove(i)),
            (Ok(i), false) => self.entries[i].1 = state,
            (Err(_), true) => {}
            (Err(i), false) => self.entries.insert(i, (node, state)),
        }
        let changed = old.difference(state);
        (!changed.is_empty()).then_some(StyleChange::State { node, changed })
    }

    /// Forgets a node; call this when one is removed from the document.
    pub fn remove(&mut self, node: NodeId) {
        if let Ok(i) = self.find(node) {
            self.entries.remove(i);
        }
        if self.is_on_top(node) {
            self.top.retain(|n| *n != node);
            self.in_top.retain(|n| *n != node);
        }
    }

    /// Gives `state` to exactly the nodes in `now`.
    fn assign(&mut self, state: ElementState, now: &[NodeId]) -> Vec<StyleChange> {
        let before: Vec<NodeId> = self
            .entries
            .iter()
            .filter(|e| e.1.contains(state))
            .map(|e| e.0)
            .collect();
        let mut sorted: Vec<usize> = now.iter().map(|n| n.index()).collect();
        sorted.sort_unstable();
        let gone = before
            .iter()
            .filter(|n| sorted.binary_search(&n.index()).is_err());
        let all = gone
            .map(|n| (*n, false))
            .chain(now.iter().map(|n| (*n, true)));
        all.filter_map(|(n, on)| self.set(n, self.get(n).with(state, on)))
            .collect()
    }

    /// Moves the pointer to an element; its ancestors match `:hover` too.
    pub fn set_hovered(&mut self, doc: &Document, node: Option<NodeId>) -> Vec<StyleChange> {
        self.assign(ElementState::HOVER, &chain(doc, node))
    }

    /// Sets the element being pressed; its ancestors match `:active` too.
    pub fn set_active(&mut self, doc: &Document, node: Option<NodeId>) -> Vec<StyleChange> {
        self.assign(ElementState::ACTIVE, &chain(doc, node))
    }

    /// Moves the focus. `visible` is whether a focus ring should show, which
    /// is normally the case after keyboard input.
    pub fn set_focused(
        &mut self,
        doc: &Document,
        node: Option<NodeId>,
        visible: bool,
    ) -> Vec<StyleChange> {
        let mut changes = self.assign(ElementState::FOCUS, node.as_slice());
        let ring = node.filter(|_| visible);
        changes.extend(self.assign(ElementState::FOCUS_VISIBLE, ring.as_slice()));
        changes.extend(self.assign(ElementState::FOCUS_WITHIN, &chain(doc, node)));
        changes
    }

    /// Sets the element the URL fragment points to.
    pub fn set_target(&mut self, node: Option<NodeId>) -> Vec<StyleChange> {
        self.assign(ElementState::TARGET, node.as_slice())
    }

    /// Sets the top layer: its elements in the order in which they lie on top
    /// of each other, the topmost last, each with [`ElementState::MODAL`],
    /// [`ElementState::POPOVER_OPEN`] or [`ElementState::FULLSCREEN`], or
    /// several of them. The other elements lose these states. The root element
    /// can be in it to be `:fullscreen`; it stays where it is and has no
    /// backdrop.
    ///
    /// Elements that only changed places are reported as well, so whenever
    /// the result is not empty, styles and layout have to be brought up to
    /// date; [`StyleMap::top_layer`](crate::StyleMap::top_layer) hands the
    /// order on to layout. Setting what is set already costs next to nothing.
    pub fn set_top_layer(&mut self, top: &[(NodeId, ElementState)]) -> Vec<StyleChange> {
        let kinds = [
            ElementState::MODAL,
            ElementState::POPOVER_OPEN,
            ElementState::FULLSCREEN,
        ];
        let any = kinds.into_iter().fold(ElementState::NONE, BitOr::bitor);
        let same = |(old, (new, state)): (&NodeId, &(NodeId, ElementState))| {
            old == new && !self.get(*new).difference(*state).meets(any)
        };
        if self.top.len() == top.len() && self.top.iter().zip(top).all(same) {
            return Vec::new();
        }
        let old = std::mem::take(&mut self.top);
        // Each element is in it once.
        (self.top, self.in_top) = once(top.iter().map(|t| t.0));
        let with = |state: ElementState| -> Vec<NodeId> {
            let all = top.iter().filter(|t| t.1.contains(state));
            all.map(|t| t.0).collect()
        };
        let mut changes = Vec::new();
        for kind in kinds {
            changes.extend(self.assign(kind, &with(kind)));
        }
        for node in moved(&old, &self.top) {
            let changed = ElementState::NONE;
            changes.push(StyleChange::State { node, changed });
        }
        changes
    }

    /// The elements of the top layer, the topmost last.
    pub fn top_layer(&self) -> &[NodeId] {
        &self.top
    }

    /// Whether an element is in the top layer.
    pub(crate) fn is_on_top(&self, node: NodeId) -> bool {
        self.in_top.binary_search(&node).is_ok()
    }

    /// Overrides whether an element is checked; `None` goes back to the
    /// attributes.
    pub fn set_checked(&mut self, node: NodeId, checked: Option<bool>) -> Option<StyleChange> {
        let state = self
            .get(node)
            .with(ElementState::CHECKED, checked == Some(true))
            .with(ElementState::UNCHECKED, checked == Some(false));
        self.set(node, state)
    }

    /// Sets whether the value of a form control is valid, once the user has
    /// changed it or tried to submit its form; `None` before that, and again
    /// after the form was reset.
    pub fn set_user_validity(&mut self, node: NodeId, valid: Option<bool>) -> Option<StyleChange> {
        let state = self
            .get(node)
            .with(ElementState::USER_VALID, valid == Some(true))
            .with(ElementState::USER_INVALID, valid == Some(false));
        self.set(node, state)
    }

    /// Bytes held.
    pub fn memory_usage(&self) -> usize {
        self.entries.capacity() * std::mem::size_of::<(NodeId, ElementState)>()
            + (self.top.capacity() + self.in_top.capacity()) * std::mem::size_of::<NodeId>()
    }

    pub(crate) fn is_checked(&self, doc: &Document, node: NodeId) -> bool {
        let state = self.get(node);
        if state.contains(ElementState::CHECKED) || state.contains(ElementState::UNCHECKED) {
            return state.contains(ElementState::CHECKED);
        }
        match html_tag(doc, node) {
            Some(a::INPUT) => {
                doc.attr(node, a::CHECKED).is_some()
                    && doc.attr(node, a::TYPE).is_some_and(|t| {
                        t.eq_ignore_ascii_case("checkbox") || t.eq_ignore_ascii_case("radio")
                    })
            }
            Some(a::OPTION) => doc.attr(node, a::SELECTED).is_some(),
            _ => false,
        }
    }
}

fn sorted<T: Copy + Ord>(list: &[T]) -> Vec<T> {
    let mut list = list.to_vec();
    list.sort_unstable();
    list
}

/// The elements in their order without those that were there before, and
/// sorted.
fn once<T: Copy + Ord>(all: impl Iterator<Item = T>) -> (Vec<T>, Vec<T>) {
    let mut list: Vec<T> = all.collect();
    let mut own = sorted(&list);
    let before = own.len();
    own.dedup();
    if own.len() < before {
        let mut seen = vec![false; own.len()];
        list.retain(|n| match own.binary_search(n) {
            Ok(i) => !std::mem::replace(&mut seen[i], true),
            Err(_) => false,
        });
    }
    (list, own)
}

/// The elements in both lists that lie above another number of the others that
/// are in both.
pub(crate) fn moved<T: Copy + Ord>(old: &[T], new: &[T]) -> Vec<T> {
    // Most often one more lies on top, or one less.
    let same = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let (old, new) = (&old[same..], &new[same..]);
    if old.is_empty() || new.is_empty() {
        return Vec::new();
    }
    let (in_old, in_new) = (sorted(old), sorted(new));
    let before = old.iter().filter(|n| in_new.binary_search(n).is_ok());
    let after = new.iter().filter(|n| in_old.binary_search(n).is_ok());
    let both = before.zip(after);
    both.filter(|(a, b)| a != b).map(|(_, b)| *b).collect()
}

/// `:open`: a disclosure or a dialog that is.
pub(crate) fn is_open(doc: &Document, node: NodeId) -> bool {
    matches!(html_tag(doc, node), Some(a::DETAILS | a::DIALOG)) && doc.attr(node, a::OPEN).is_some()
}

pub(crate) fn html_tag(doc: &Document, node: NodeId) -> Option<Atom> {
    doc.tag(node).filter(|_| doc.is_html_element(node))
}

/// The element and its ancestor elements in the flat tree.
fn chain(doc: &Document, node: Option<NodeId>) -> Vec<NodeId> {
    std::iter::successors(node, |&n| doc.flat_parent_element(n)).collect()
}

/// Whether a form element is disabled; `None` for other elements.
pub(crate) fn is_disabled(doc: &Document, node: NodeId) -> Option<bool> {
    let tag = html_tag(doc, node)?;
    let own = doc.attr(node, a::DISABLED).is_some();
    let off = |n: NodeId| doc.attr(n, a::DISABLED).is_some();
    match tag {
        a::OPTGROUP | a::OPTION => Some(
            own || {
                let in_group = |p| html_tag(doc, p) == Some(a::OPTGROUP) && off(p);
                let select = || {
                    let mut up = doc.ancestors(node);
                    up.find(|n| html_tag(doc, *n) == Some(a::SELECT))
                };
                tag == a::OPTION && doc.parent_element(node).is_some_and(in_group)
                    || select().is_some_and(|s| is_disabled(doc, s) == Some(true))
            },
        ),
        a::BUTTON | a::INPUT | a::SELECT | a::TEXTAREA | a::FIELDSET => {
            if own {
                return Some(true);
            }
            // A disabled fieldset disables everything but its first legend.
            let mut child = node;
            for p in doc.ancestors(node) {
                if html_tag(doc, p) == Some(a::FIELDSET) && off(p) {
                    let legend = doc
                        .children(p)
                        .find(|&c| html_tag(doc, c) == Some(a::LEGEND));
                    if legend != Some(child) {
                        return Some(true);
                    }
                }
                child = p;
            }
            Some(false)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::cmp::Ordering;

    use super::*;

    thread_local!(static STEPS: Cell<usize> = const { Cell::new(0) });

    /// Counts how often it is compared.
    #[derive(Clone, Copy, Debug, Eq)]
    struct Counted(usize);

    impl PartialEq for Counted {
        fn eq(&self, other: &Self) -> bool {
            self.cmp(other).is_eq()
        }
    }

    impl PartialOrd for Counted {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    impl Ord for Counted {
        fn cmp(&self, other: &Self) -> Ordering {
            STEPS.set(STEPS.get() + 1);
            self.0.cmp(&other.0)
        }
    }

    fn steps(f: impl FnOnce()) -> usize {
        STEPS.set(0);
        f();
        STEPS.get()
    }

    #[test]
    fn a_top_layer_takes_steps_by_its_length() {
        const N: usize = 1000;
        // In an order that sorting does not like.
        let all: Vec<_> = (0..N).map(|i| Counted(i * 387 % N)).collect();
        let opened = steps(|| {
            for n in 1..=N {
                assert_eq!(once(all[..n].iter().copied()).0.len(), n);
                assert!(moved(&all[..n - 1], &all[..n]).is_empty());
            }
        });
        // Half a million elements in all of the lists, about 20 for each.
        // Looking through the lists would take hundreds of millions.
        assert!(opened < 15_000_000, "{opened}");
        // The first goes to the top: all are in another place.
        let mut turned = all.clone();
        turned.rotate_left(1);
        let turn = steps(|| assert_eq!(moved(&all, &turned).len(), N));
        assert!(turn < 100_000, "{turn}");
        let twice = steps(|| {
            let (list, _) = once(all.iter().chain(&turned).copied());
            assert_eq!(list, all);
        });
        assert!(twice < 100_000, "{twice}");
    }

    #[test]
    fn what_moved_is_what_looking_through_the_lists_finds() {
        let mut seed = 7_u32;
        let mut next = |n: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) % n
        };
        for _ in 0..3000 {
            let mut list = || -> Vec<u32> {
                let n = next(9);
                (0..n).map(|_| next(8)).collect()
            };
            let slow = |all: &[u32]| {
                let mut out = Vec::new();
                for n in all {
                    if !out.contains(n) {
                        out.push(*n);
                    }
                }
                out
            };
            let (a, b) = (list(), list());
            let (old, new) = (slow(&a), slow(&b));
            assert_eq!(once(a.iter().copied()).0, old);
            let before = old.iter().filter(|n| new.contains(n));
            let after = new.iter().filter(|n| old.contains(n));
            let want: Vec<u32> = before
                .zip(after)
                .filter(|(a, b)| a != b)
                .map(|(_, b)| *b)
                .collect();
            assert_eq!(moved(&old, &new), want, "{old:?} {new:?}");
        }
    }
}
