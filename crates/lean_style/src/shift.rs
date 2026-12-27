//! Other custom properties at the top of a page, without a visit to every
//! element.
//!
//! Everything below inherits them, but few elements look at them. A page has
//! thousands of elements and hardly a hundred different styles, so the styles
//! are changed and not the elements: those that ask for one of the names are
//! marked, all others just get the number of another style.

use std::rc::Rc;

use lean_dom::NodeId;

use crate::engine::{groups, Styler};
use crate::invalidate::Marks;
use crate::map::{Bits, StyleMap, NONE};
use crate::motion::TransitionProperty;
use crate::properties::ComputedStyle;
use crate::selector::Tree;
use crate::vars::{CustomProperties, Names};

/// How many elements may be outside of the one that changed. They are looked
/// at one by one.
const MAX_OUTSIDE: usize = 256;

impl StyleMap {
    /// Gives everything below `cur` styles with other inherited custom
    /// properties, now that it has the style `to` instead of `from`; `names`
    /// are those that differ. Those that ask for them are marked, and the
    /// result is how many these are. `None`, with nothing done, if there is more
    /// to it. The styles are in the styler during this.
    pub(crate) fn shift_below(
        &mut self,
        tree: &Tree,
        styler: &mut Styler,
        marks: &mut Marks,
        cur: NodeId,
        (from, to): (u32, u32),
        names: &Names,
    ) -> Option<usize> {
        let whole = |s: &ComputedStyle| {
            let set = s.custom.as_ref();
            CustomProperties::inherited(set).map(Rc::as_ptr) == set.map(Rc::as_ptr)
        };
        let (a, b) = (styler.styles.get(from as usize)?, styler.styles.get(to as usize)?);
        // Nothing else that could be inherited, be it by `inherit`.
        let same = groups(a)[..4] == groups(b)[..4] && whole(a) && whole(b);
        let typed = styler.registry.names().any(|n| names.may_have(n));
        if !same || typed || !styler.containers.is_empty() {
            return None;
        }
        let outside = self.outside(tree, cur)?;
        let kept: Vec<(usize, u32)> = outside
            .iter()
            .filter_map(|&i| Some((i, std::mem::replace(self.index.get_mut(i)?, NONE))))
            .collect();
        let found = self.shift_styles(styler, &outside, (from, to), names);
        let users = found.map(|(place, users)| {
            let new = |i: &mut u32| {
                if let Some(&to) = place.get(*i as usize).filter(|to| **to != NONE) {
                    *i = to;
                }
            };
            self.index.iter_mut().for_each(new);
            let inside = self.pseudo.iter_mut();
            inside
                .filter(|p| outside.binary_search(&p.index()).is_err())
                .for_each(|p| p.styles.iter_mut().for_each(new));
            users
        });
        for (i, style) in kept {
            self.index[i] = style;
        }
        let users = users?;
        for &n in &users {
            marks.mark(tree.doc, n);
        }
        Some(users.len())
    }

    /// The indices of `cur` and of all elements that are not below it, sorted.
    /// `None` if they are many.
    fn outside(&self, tree: &Tree, cur: NodeId) -> Option<Vec<usize>> {
        let doc = tree.doc;
        let mut out = vec![cur.index()];
        let mut inner = cur;
        loop {
            let up = match tree.flat {
                true => doc.flat_parent(inner),
                false => doc.parent(inner),
            };
            let Some(p) = up.filter(|p| doc.is_element(*p)) else {
                break;
            };
            out.push(p.index());
            let mut open = vec![tree.kids(p)];
            while let Some(kids) = open.last_mut() {
                match kids.next(doc) {
                    None => drop(open.pop()),
                    Some(n) if n == inner => {}
                    Some(_) if out.len() >= MAX_OUTSIDE => return None,
                    Some(n) => {
                        out.push(n.index());
                        open.push(tree.kids(n));
                    }
                }
            }
            inner = p;
        }
        out.sort_unstable();
        Some(out)
    }

    /// For each style in use the one that takes its place, and the elements
    /// that have to be styled again.
    fn shift_styles(
        &self,
        styler: &mut Styler,
        outside: &[usize],
        (from, to): (u32, u32),
        names: &Names,
    ) -> Option<(Vec<u32>, Vec<NodeId>)> {
        let mut used = Bits::default();
        let pseudo = self.pseudo.iter();
        let pseudo = pseudo.filter(|p| outside.binary_search(&p.index()).is_err());
        let all = self.index.iter().chain(pseudo.flat_map(|p| p.styles.iter()));
        for &i in all.filter(|i| **i != NONE) {
            used.set(i as usize);
        }
        let mut place = vec![NONE; styler.styles.len()];
        let mut asks = Bits::default();
        let mut asked = false;
        for (i, place) in place.iter_mut().enumerate().filter(|(i, _)| used.get(*i)) {
            let style = i as u32;
            if styler.animations.as_ref().is_some_and(|a| a.moves(style)) {
                return None;
            }
            if let Some(m) = &styler.styles[i].rare.motion {
                // Keyframes may ask for anything, and transitions go from the
                // value before.
                let named = |p: &TransitionProperty| matches!(p, TransitionProperty::Named(n) if n.starts_with("--"));
                let moves = m.animation_name.iter().any(|n| n.0.is_some());
                if moves || m.transition_property.iter().any(named) {
                    return None;
                }
            }
            if styler.names.get(style).is_some_and(|n| n.meets(names)) {
                asks.set(i);
                asked = true;
            }
            *place = styler.shift_one(style, from, to, names)?;
        }
        let mut users = Vec::new();
        if asked {
            let most = self.elements / 8 + 16;
            for (i, _) in self.index.iter().enumerate().filter(|(_, s)| asks.get(**s as usize)) {
                if users.len() >= most {
                    return None;
                }
                users.extend(NodeId::from_index(i));
            }
        }
        Some((place, users))
    }
}
