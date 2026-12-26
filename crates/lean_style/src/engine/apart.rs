//! Styles of pseudo-elements that a [`StyleMap`] does not keep, for scripts
//! that ask: `::selection`, and `::marker`, `::placeholder` or `::backdrop` of
//! elements that have none. Almost every page has a rule for `::selection`
//! that applies to all of its elements, and almost nobody wants to know.

use std::cell::RefCell;
use std::rc::Rc;

use lean_dom::{Document, NodeId};

use super::{
    find_undefined, tree_depth, AtomCache, Engine, Lists, Matcher, Plan, Tree, NONE, PSEUDO,
};
use crate::map::StyleMap;
use crate::properties::{ComputedStyle, PropertyId};
use crate::selector::{is_text_control, PseudoElement};
use crate::{SheetSet, StyleContext};

/// The answers since the styles changed last: the element, the pseudo-element
/// and its style, if a rule applies.
#[derive(Default)]
pub(crate) struct Answers(RefCell<Vec<(NodeId, PseudoElement, Option<Rc<ComputedStyle>>)>>);

/// Who asks for one property asks for others of the same.
const MAX_ANSWERS: usize = 32;

impl Answers {
    pub fn clear(&mut self) {
        self.0 = RefCell::default();
    }
}

/// What a highlight can set that is not inherited by itself; it is from the
/// highlight of the parent.
const OF_HIGHLIGHTS: [PropertyId; 6] = [
    PropertyId::BackgroundColor,
    PropertyId::TextDecorationLine,
    PropertyId::TextDecorationStyle,
    PropertyId::TextDecorationColor,
    PropertyId::TextDecorationThickness,
    PropertyId::TextUnderlineOffset,
];

impl StyleMap {
    /// The style of a pseudo-element by its name without colons, if a rule
    /// applies to it. `doc`, `cx` and `sheets` have to be the ones that the
    /// styles are from. The first answer for an element after a change looks
    /// at all rules.
    pub fn pseudo_style(
        &self,
        doc: &Document,
        cx: &StyleContext,
        sheets: &SheetSet,
        id: NodeId,
        name: &str,
    ) -> Option<Rc<ComputedStyle>> {
        let which = PseudoElement::by_name(name)?;
        let kept = match which {
            PseudoElement::Before => return self.before(id).cloned(),
            PseudoElement::After => return self.after(id).cloned(),
            PseudoElement::FirstLetter => return self.first_letter(id).cloned(),
            PseudoElement::FirstLine => return self.first_line(id).cloned(),
            PseudoElement::Marker if !is_text_control(doc, id) => self.marker(id),
            PseudoElement::Placeholder => self.placeholder(doc, id),
            PseudoElement::Backdrop => self.backdrop(id),
            _ => None,
        };
        if kept.is_some() {
            return kept.cloned();
        }
        let mut answers = self.answers.0.borrow_mut();
        if let Some(known) = answers.iter().find(|a| a.0 == id && a.1 == which) {
            return known.2.clone();
        }
        let style = self.find_apart(doc, cx, sheets, id, which);
        if answers.len() >= MAX_ANSWERS {
            answers.clear();
        }
        answers.push((id, which, style.clone()));
        style
    }

    fn find_apart(
        &self,
        doc: &Document,
        cx: &StyleContext,
        sheets: &SheetSet,
        id: NodeId,
        which: PseudoElement,
    ) -> Option<Rc<ComputedStyle>> {
        let own = self.get(id)?;
        let mut tree = Tree::new(doc, cx.states);
        tree.flat = self.is_flat() && cx.shadow.is_some();
        let mut engine = Engine::with(&tree, cx, sheets, false, Some(which));
        let mut undefined = std::collections::HashSet::new();
        if engine.has_defined() {
            find_undefined(doc, cx, doc.root(), &mut undefined);
            tree.undefined = Some(&undefined);
        }
        if !Plan::new(0, 1, engine.has_has(), || tree_depth(&tree, cx)).is_direct() {
            engine.drop_has();
        }
        let mut path: Vec<NodeId> = std::iter::successors(Some(id), |&n| tree.parent(n)).collect();
        path.reverse();
        let Engine {
            rules,
            styler,
            shadows,
            ..
        } = &mut engine;
        if let Some(root) = self.root.and_then(|r| self.get(r)) {
            styler.root_font_size = root.text.font_size;
            styler.root_line = crate::cascade::line(root);
        }
        let mut styles = vec![own.clone()];
        styler.adopt(&mut styles, None);
        styler.styles = styles;
        let link = styler.hint_cx.link.is_some();
        let scopes = styler.scopes.clone();
        let mut matcher = Matcher::new(
            &tree,
            rules,
            shadows.as_deref(),
            link,
            scopes,
            AtomCache::default(),
            Lists::default(),
        );
        let is_highlight = which.is_highlight();
        let mut last = NONE;
        for n in path {
            // Highlights inherit from those of the elements around.
            if n == id || is_highlight {
                // With the rules of one pseudo-element, they are at the place of
                // `::marker`.
                let list = matcher.find(n).pseudo[2];
                if list != 0 {
                    let asked = match styler.has_attr || styler.has_siblings {
                        true => styler.ask_attributes(doc, n, NONE, Some((list, &matcher.lists))),
                        false => NONE,
                    };
                    let around = if last == NONE { 0 } else { last };
                    let key = [around, list | PSEUDO, NONE, asked];
                    let mut i = styler.style(key, &matcher.lists).0;
                    if last != NONE {
                        i = highlight_in(styler, last, i);
                    }
                    last = i;
                }
            }
            matcher.open(n);
        }
        styler.styles.get(last as usize).cloned()
    }
}

/// A highlight in another one: what it does not set is as there. A value that is
/// the initial one counts as not set.
fn highlight_in(styler: &mut super::Styler, outer: u32, own: u32) -> u32 {
    let (Some(from), Some(st)) = (
        styler.styles.get(outer as usize).cloned(),
        styler.styles.get(own as usize).cloned(),
    ) else {
        return own;
    };
    let mut with = (*st).clone();
    for id in OF_HIGHLIGHTS {
        if st.value(id) == styler.initial.value(id) {
            with.copy(id, &from);
        }
    }
    if with == *st {
        return own;
    }
    styler.add_like(own, with)
}
