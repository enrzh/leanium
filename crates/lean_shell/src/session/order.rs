//! The order in which the Tab key goes through a page ("tabindex-ordered focus
//! navigation scopes" of the HTML standard).

use std::collections::{HashMap, HashSet};

use lean_dom::{atoms as a, Document, NodeId};

use super::forms;

/// What the order depends on beside the document.
pub(super) struct Rules<'a> {
    /// Whether the user can get to an element: it is shown and not inert.
    pub reachable: &'a dyn Fn(NodeId) -> bool,
    /// Whether an element has a box of its own.
    pub boxed: &'a dyn Fn(NodeId) -> bool,
    /// Where the focus is. It has a place in the order even if the Tab key
    /// would skip it.
    pub from: Option<NodeId>,
    pub back: bool,
    /// Open popovers, each with the button that opened it. The key goes from
    /// the button into the popover, and then on from where the button is.
    pub invoked: &'a [(NodeId, NodeId)],
}

struct Walk<'a> {
    doc: &'a Document,
    rules: Rules<'a>,
    /// Button -> the popover that comes after it, and the other way round.
    popovers: HashMap<NodeId, NodeId>,
    buttons: HashMap<NodeId, NodeId>,
    /// `from` and the owners of the scopes that it is in.
    path: HashSet<NodeId>,
    /// The radio buttons that stand for their groups, by each member.
    radios: HashMap<NodeId, NodeId>,
    /// The trees whose radio buttons are in there.
    grouped: HashSet<NodeId>,
}

/// Every element that the Tab key stops at, in its order, and `from`.
pub(super) fn tab_order(doc: &Document, rules: Rules) -> Vec<NodeId> {
    let mut walk = Walk {
        doc,
        rules,
        popovers: HashMap::new(),
        buttons: HashMap::new(),
        path: HashSet::new(),
        radios: HashMap::new(),
        grouped: HashSet::new(),
    };
    for &(popover, button) in walk.rules.invoked {
        // A button that the key does not come to would take the popover with
        // it, and so would one that is in it.
        let leads = doc.is_alive(popover)
            && doc.is_alive(button)
            && forms::tab_index(doc, button).is_some()
            && (walk.rules.boxed)(button)
            && (walk.rules.reachable)(button)
            && !std::iter::successors(Some(button), |&n| doc.flat_parent(n)).any(|n| n == popover);
        if leads && !walk.popovers.contains_key(&button) && !walk.buttons.contains_key(&popover) {
            walk.popovers.insert(button, popover);
            walk.buttons.insert(popover, button);
        }
    }
    let mut at = walk.rules.from;
    while let Some(n) = at {
        // Popovers may lead to each other in a circle.
        if !walk.path.insert(n) {
            break;
        }
        at = walk.owner(n);
    }
    let mut out = Vec::new();
    // Scopes nest as deep as slots and hosts do, which may be very deep.
    let mut open = vec![walk.scope(doc.root()).into_iter()];
    while let Some(scope) = open.last_mut() {
        let Some(n) = scope.next() else {
            open.pop();
            continue;
        };
        let host = doc.shadow_root(n);
        let delegates = host.and_then(|r| doc.shadow_root_info(r)).is_some_and(|i| i.init.delegates_focus);
        if walk.rules.from == Some(n) || !delegates && walk.stops_at(n) {
            out.push(n);
        }
        // Below its own content in the stack, so after it.
        if let Some(&popover) = walk.popovers.get(&n) {
            open.push(vec![popover].into_iter());
        }
        if owns(doc, n) || walk.buttons.contains_key(&n) {
            open.push(walk.scope(n).into_iter());
        }
    }
    out
}

/// Whether an element has a scope of its own: shadow hosts, and slots in a
/// shadow tree.
fn owns(doc: &Document, node: NodeId) -> bool {
    doc.shadow_root(node).is_some() || doc.is_slot(node) && doc.containing_shadow_root(node).is_some()
}

impl Walk<'_> {
    /// The owner of the scope that a node is in; for a popover its button.
    fn owner(&self, node: NodeId) -> Option<NodeId> {
        if let Some(&button) = self.buttons.get(&node) {
            return Some(button);
        }
        let mut at = self.doc.flat_parent(node);
        while let Some(n) = at.filter(|&n| !owns(self.doc, n) && !self.buttons.contains_key(&n)) {
            at = self.doc.flat_parent(n);
        }
        at
    }

    /// What is in the scope of `owner`, in its order. Other owners stand for
    /// what is in theirs.
    fn scope(&self, owner: NodeId) -> Vec<NodeId> {
        let doc = self.doc;
        // Those without a place of their own get that of a neighbour.
        let mut all: Vec<(i32, NodeId)> = Vec::new();
        let mut open = vec![doc.flat_children(owner)];
        while let Some(children) = open.last_mut() {
            let Some(n) = children.next() else {
                open.pop();
                continue;
            };
            // A popover with a button comes where that is.
            if !doc.is_element(n) || self.buttons.contains_key(&n) {
                continue;
            }
            let own = owns(doc, n);
            let index = match forms::given_tab_index(doc, n) {
                Some(i) => Some(i),
                None if own => Some(0),
                None => forms::tab_index(doc, n),
            };
            if let Some(i) = index.filter(|&i| i >= 0 || self.path.contains(&n)) {
                all.push((i, n));
            } else if self.rules.from == Some(n) {
                all.push((-1, n));
            }
            if !own {
                open.push(doc.flat_children(n));
            }
        }
        // At most the way to `from` is in here without an index.
        if let Some(at) = all.iter().position(|&(i, _)| i < 0) {
            let (_, node) = all.remove(at);
            let next = if self.rules.back { at.checked_sub(1) } else { Some(at).filter(|&i| i < all.len()) };
            let beside = next.map(|i| all[i].1);
            sort(&mut all);
            let place = match beside.and_then(|b| all.iter().position(|&(_, n)| n == b)) {
                Some(i) => i + usize::from(self.rules.back),
                None if self.rules.back => 0,
                None => all.len(),
            };
            all.insert(place, (0, node));
        } else {
            sort(&mut all);
        }
        all.into_iter().map(|(_, n)| n).collect()
    }

    /// Whether the Tab key stops at an element.
    fn stops_at(&mut self, node: NodeId) -> bool {
        forms::tab_index(self.doc, node).is_some()
            && (self.rules.boxed)(node)
            && (self.rules.reachable)(node)
            && self.stands_for_group(node)
    }

    /// Of a group of radio buttons, the key stops at the chosen one, or else at
    /// the first one that it comes to.
    fn stands_for_group(&mut self, node: NodeId) -> bool {
        let doc = self.doc;
        if forms::input_type(doc, node).as_deref() != Some("radio") {
            return true;
        }
        let tree = forms::tree_of(doc, node);
        let groups = if self.grouped.insert(tree) { forms::radio_groups(doc, tree) } else { Vec::new() };
        for group in groups {
            let mut usable = group.iter().copied().filter(|&n| {
                forms::tab_index(doc, n).is_some() && (self.rules.boxed)(n) && (self.rules.reachable)(n)
            });
            let chosen = self.rules.from.filter(|f| group.contains(f)).or_else(|| {
                let checked = group.iter().copied().find(|&n| doc.attr(n, a::CHECKED).is_some());
                checked.filter(|&n| usable.any(|u| u == n))
            });
            let one = chosen.or_else(|| if self.rules.back { usable.last() } else { usable.next() });
            let Some(one) = one else { continue };
            self.radios.extend(group.into_iter().map(|n| (n, one)));
        }
        self.radios.get(&node).is_none_or(|&one| one == node)
    }
}

/// Positive values come first. Those with the same one stay as they are.
fn sort(all: &mut [(i32, NodeId)]) {
    all.sort_by_key(|&(i, _)| (i == 0, i));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(html: &str, from: Option<&str>, back: bool) -> String {
        let mut parser = lean_dom::HtmlParser::new(&Default::default(), &Default::default());
        parser.allow_shadow_roots(true);
        parser.feed(html.as_bytes());
        let doc = parser.finish();
        let all: Vec<NodeId> = crate::shadow::below(&doc, doc.root()).collect();
        let id = |n: NodeId| doc.attr_by_name(n, "id").unwrap_or("?").to_owned();
        let from = from.map(|f| *all.iter().find(|&&n| doc.is_element(n) && id(n) == f).unwrap());
        let boxed = |n| !doc.is_slot(n);
        let find = |wanted: &str| all.iter().copied().find(|&n| doc.is_element(n) && id(n) == wanted);
        let invoked: Vec<(NodeId, NodeId)> = all
            .iter()
            .filter(|&&n| doc.is_element(n))
            .filter_map(|&n| Some((find(doc.attr_by_name(n, "popovertarget")?)?, n)))
            .collect();
        let rules = Rules { reachable: &|_| true, boxed: &boxed, from, back, invoked: &invoked };
        tab_order(&doc, rules).into_iter().map(id).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn slots_and_hosts_are_scopes() {
        let page = "<input id=a tabindex=2><div id=h><input id=s2 slot=x tabindex=2><input id=s1 slot=x tabindex=1><input id=lost>\
            <template shadowrootmode=open><input id=z><slot name=x tabindex=3></slot>\
            <slot><input id=f2 tabindex=2><input id=f1 tabindex=1></slot><input id=y tabindex=1></template></div><input id=b tabindex=1>";
        // The unnamed slot shows `lost`, not its own content.
        assert_eq!(order(page, None, false), "b a y s1 s2 z lost");
        let page = "<div id=h><template shadowrootmode=open><slot><input id=f2 tabindex=2><input id=f1 tabindex=1></slot><input id=z></template></div>";
        assert_eq!(order(page, None, false), "f1 f2 z");
        let page = "<div tabindex=-1><template shadowrootmode=open><input id=hidden></template></div><input id=b>";
        assert_eq!(order(page, None, false), "b", "a host out of the order takes all with it");
        assert_eq!(order(page, Some("hidden"), false), "hidden b");
    }

    #[test]
    fn what_the_key_skips_has_a_place_too() {
        let page = "<p id=x tabindex=-1></p><input id=a><p id=y tabindex=-1></p><input id=b tabindex=1><p id=z tabindex=-1></p>";
        assert_eq!(order(page, None, false), "b a");
        assert_eq!(order(page, Some("x"), false), "b x a");
        assert_eq!(order(page, Some("x"), true), "x b a");
        assert_eq!(order(page, Some("y"), false), "y b a");
        assert_eq!(order(page, Some("y"), true), "b a y");
        assert_eq!(order(page, Some("z"), false), "b a z");
    }

    #[test]
    fn popovers_come_after_their_buttons() {
        let page = "<div id=p><input id=in></div><button id=b popovertarget=p></button><input id=next>";
        assert_eq!(order(page, None, false), "b in next");
        assert_eq!(order(page, Some("in"), false), "b in next");
        // A button inside of its popover does not lead there.
        let page = "<div id=p><button id=b popovertarget=p></button></div><input id=next>";
        assert_eq!(order(page, None, false), "b next");
    }

    #[test]
    fn one_radio_button_for_each_group() {
        let page = "<input id=a type=radio name=g><input id=b type=radio name=g><input id=c type=radio name=k>\
            <input id=d type=radio name=k checked><input id=e type=radio><input id=f type=radio>";
        assert_eq!(order(page, None, false), "a d e f");
        assert_eq!(order(page, None, true), "b d e f");
        assert_eq!(order(page, Some("b"), false), "b d e f");
    }
}
