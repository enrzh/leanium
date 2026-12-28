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
use crate::selector::{highlight_named, is_text_control, PseudoElement};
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

// Inherited ink comes from the originating element unless a highlight set it.
const INK: [PropertyId; 5] = [
    PropertyId::Color,
    PropertyId::TextFillColor,
    PropertyId::TextStrokeColor,
    PropertyId::TextStrokeWidth,
    PropertyId::TextShadow,
];

fn local_ink(mask: u8) -> impl Iterator<Item = PropertyId> {
    INK.into_iter()
        .enumerate()
        .filter_map(move |(i, id)| (mask & (1 << i) == 0).then_some(id))
}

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
        let named = name.split_once('(').filter(|(kind, _)| kind.eq_ignore_ascii_case("highlight"));
        let which = match named {
            Some((_, name)) => match highlight_named(name.strip_suffix(')')?.trim()) {
                PseudoElement::Other => return None,
                p => p,
            },
            None => PseudoElement::by_name(name)?,
        };
        let kept = match &which {
            PseudoElement::Before => return self.before(id).cloned(),
            PseudoElement::After => return self.after(id).cloned(),
            PseudoElement::FirstLetter => return self.first_letter(id).cloned(),
            PseudoElement::FirstLine => return self.first_line(id).cloned(),
            PseudoElement::Marker if !is_text_control(doc, id) => self.marker(id),
            PseudoElement::Placeholder => self.placeholder(doc, id),
            PseudoElement::Backdrop => self.backdrop(id),
            PseudoElement::Scrollbar => self.scrollbar(id),
            PseudoElement::ScrollbarThumb => self.scrollbar_parts(id)[0],
            PseudoElement::ScrollbarTrack => self.scrollbar_parts(id)[1],
            p if p.is_kept() => p
                .control_slot(doc, id)
                .and_then(|i| self.control_parts(id)[i]),
            _ => None,
        };
        if kept.is_some() {
            return kept.cloned();
        }
        let mut answers = self.answers.0.borrow_mut();
        if let Some(known) = answers.iter().find(|a| a.0 == id && a.1 == which) {
            return known.2.clone();
        }
        let style = self.find_apart(doc, cx, sheets, id, which.clone());
        if answers.len() >= MAX_ANSWERS {
            answers.clear();
        }
        answers.push((id, which, style.clone()));
        style
    }

    /// The styles of the highlights of many elements at once, for who paints
    /// selected text: `None` for those that no rule applies to, and nothing
    /// at all if there is no rule in the page. In document order it is fastest.
    pub fn selections(
        &self,
        doc: &Document,
        cx: &StyleContext,
        sheets: &SheetSet,
        ids: &[NodeId],
    ) -> Vec<Option<Rc<ComputedStyle>>> {
        let which = PseudoElement::by_name("selection");
        which.map_or(Vec::new(), |w| {
            self.find_all_apart(doc, cx, sheets, ids, w, None)
        })
    }

    /// The same for `::highlight()` with this name.
    pub fn highlights(
        &self,
        doc: &Document,
        cx: &StyleContext,
        sheets: &SheetSet,
        ids: &[NodeId],
        name: &str,
    ) -> Vec<Option<Rc<ComputedStyle>>> {
        match highlight_named(name) {
            PseudoElement::Other => Vec::new(),
            which => self.find_all_apart(doc, cx, sheets, ids, which, None),
        }
    }

    fn find_apart(
        &self,
        doc: &Document,
        cx: &StyleContext,
        sheets: &SheetSet,
        id: NodeId,
        which: PseudoElement,
    ) -> Option<Rc<ComputedStyle>> {
        let all = self.find_all_apart(doc, cx, sheets, &[id], which, None);
        all.into_iter().next().flatten()
    }

    /// Cascades one view-transition pseudo-element and resolves its keyframes
    /// once, while the sheet and matching context are available.
    pub fn view_effect(
        &self,
        doc: &Document,
        cx: &StyleContext,
        sheets: &SheetSet,
        root: NodeId,
        name: &str,
    ) -> crate::ViewEffect {
        let mut effect = crate::ViewEffect::default();
        if let Some(which @ PseudoElement::View(..)) = PseudoElement::by_name(name) {
            self.find_all_apart(doc, cx, sheets, &[root], which, Some(&mut effect));
        }
        effect
    }

    fn find_all_apart(
        &self,
        doc: &Document,
        cx: &StyleContext,
        sheets: &SheetSet,
        ids: &[NodeId],
        which: PseudoElement,
        mut effect: Option<&mut crate::ViewEffect>,
    ) -> Vec<Option<Rc<ComputedStyle>>> {
        let mut tree = Tree::new(doc, cx.states);
        tree.flat = self.is_flat() && cx.shadow.is_some();
        let is_highlight = which.is_highlight();
        let mut engine = Engine::with(&tree, cx, sheets, false, Some(which));
        if engine.shadows.is_none() && engine.rules.is_empty() {
            return Vec::new();
        }
        let mut undefined = std::collections::HashSet::new();
        if engine.has_defined() {
            find_undefined(doc, cx, doc.root(), &mut undefined);
            tree.undefined = Some(&undefined);
        }
        if !Plan::new(0, 1, engine.has_has(), || tree_depth(&tree, cx)).is_direct() {
            engine.drop_has();
        }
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
        // Keep the computed highlight and whether it supplies the ink on the open path.
        let mut open: Vec<(NodeId, usize, (u32, u8))> = Vec::new();
        // The highlight of an element by the one around it and its rules.
        let mut within = std::collections::HashMap::new();
        let mut out = Vec::with_capacity(ids.len());
        for &id in ids {
            let Some(own) = self.get(id) else {
                out.push(None);
                continue;
            };
            let mut path: Vec<NodeId> =
                std::iter::successors(Some(id), |&n| tree.parent(n)).collect();
            path.reverse();
            let same = open.iter().zip(&path).take_while(|(o, n)| o.0 == **n);
            let same = same.count();
            if let Some(first) = open.get(same) {
                matcher.close(first.1);
                open.truncate(same);
            }
            for &n in &path[same..] {
                let mut last = open.last().map_or((NONE, 0), |o| o.2);
                // Highlights inherit from those of the elements around.
                if n == id || is_highlight {
                    // With the rules of one pseudo-element, they are at the
                    // place of `::marker`.
                    let list = matcher.find(n).pseudo[2];
                    if list != 0 {
                        let asked = match styler.has_attr || styler.has_siblings {
                            true => {
                                styler.ask_attributes(doc, n, NONE, Some((list, &matcher.lists)))
                            }
                            false => NONE,
                        };
                        if let Some(origin) = self.get(n) {
                            let base = styler.add((**origin).clone(), false);
                            let key = (base, last, list, asked);
                            last = *within.entry(key).or_insert_with(|| {
                                if !is_highlight {
                                    let key = [base, list | PSEUDO, NONE, asked];
                                    let i = styler.style(key, &matcher.lists).0;
                                    if let Some(out) = effect.take() {
                                        *out = styler.view_effect(n, i, key, &matcher.lists);
                                    }
                                    return (i, 0);
                                }
                                // Variables come from this element, even when the ink is inherited.
                                let parent = if let Some(outer) = styler.styles.get(last.0 as usize)
                                {
                                    let mut parent = (**outer).clone();
                                    parent.custom = origin.custom.clone();
                                    for id in local_ink(last.1) {
                                        parent.copy(id, origin);
                                    }
                                    styler.add(parent, false)
                                } else {
                                    base
                                };
                                let c = styler.compute(
                                    [parent, list | PSEUDO, NONE, asked],
                                    &matcher.lists.lists[list as usize],
                                    crate::cascade::With::Highlight,
                                );
                                let mut ink = last.1;
                                for (i, id) in INK.iter().enumerate() {
                                    if c.own.contains(id) {
                                        ink |= 1 << i;
                                    }
                                }
                                let i = styler.add(c.style, false);
                                (highlight_in(styler, last.0, i, &c.own), ink)
                            });
                            if within.len() >= 4096 {
                                within.clear();
                            }
                        }
                    }
                }
                open.push((n, matcher.open(n), last));
            }
            let (last, ink) = open.last().map_or((NONE, 0), |o| o.2);
            let mut answer = styler.styles.get(last as usize).cloned();
            if is_highlight {
                if let Some(s) = &mut answer {
                    for id in local_ink(ink) {
                        if s.value(id) != own.value(id) {
                            Rc::make_mut(s).copy(id, own);
                        }
                    }
                }
            }
            out.push(answer);
        }
        out
    }
}

/// A highlight in another one: only omitted properties come from outside.
fn highlight_in(styler: &mut super::Styler, outer: u32, own: u32, set: &[PropertyId]) -> u32 {
    let (Some(from), Some(st)) = (
        styler.styles.get(outer as usize).cloned(),
        styler.styles.get(own as usize).cloned(),
    ) else {
        return own;
    };
    let mut with = (*st).clone();
    for id in OF_HIGHLIGHTS {
        if !set.contains(&id) {
            with.copy(id, &from);
        }
    }
    if with == *st {
        return own;
    }
    styler.add_like(own, with)
}
