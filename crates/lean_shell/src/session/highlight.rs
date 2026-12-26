//! The look of selected text. Most pages say nothing about it: then whoever
//! shows the page marks the text above it. With rules for `::selection` the
//! page itself paints the text again, on another ground.

use std::collections::HashMap;
use std::rc::Rc;

use lean_dom::NodeId;
use lean_paint::{FontContext, Rect};
use lean_style::ComputedStyle;

use super::hit::Selection;
use super::{Engine, PageSession};

/// What is known about the selection in one version of the page.
#[derive(Default)]
pub(super) struct Marks {
    /// The selection as it was set, whether or not there is such a place.
    of: Option<Selection>,
    /// The version of the page.
    at: u64,
    /// Where it is, in page coordinates.
    pub all: Vec<Rect>,
    /// Some of it has a style of its own.
    pub is_styled: bool,
    /// The rest of `all`, if so.
    pub plain: Vec<Rect>,
    /// The styles for elements in that version, unless there are no rules.
    styles: HashMap<NodeId, Option<Rc<ComputedStyle>>>,
    has_rules: bool,
}

impl PageSession<'_> {
    /// What is selected, if that is not just a place.
    fn selected(&self) -> Option<Selection> {
        self.input.selection.filter(|s| s.from != s.to)
    }

    /// Whether the page has yet to show what is selected now.
    pub(super) fn has_other_selection(&self) -> bool {
        let m = &self.input.marks;
        // Without rules there is nothing to paint.
        m.of != self.selected() && (m.of.is_none() || m.has_rules)
    }

    /// Finds out where the selection is and has it painted if it has a style.
    /// Returns whether the page looks different.
    pub(super) fn follow_selection(&mut self) -> bool {
        let (of, at) = (self.selected(), self.generation());
        if (self.input.marks.of, self.input.marks.at) == (of, at) || of.is_none() && self.input.marks.of.is_none() {
            return false;
        }
        let mut old = std::mem::take(&mut self.input.marks);
        let mut new = Marks { of, at, ..Marks::default() };
        // The document may have lost the text.
        let selection = self.selection();
        let live = matches!(self.engine, Engine::Live(_));
        let services = &mut *self.services.borrow_mut();
        let v = &mut *self.view.borrow_mut();
        let Some(layout) = &mut v.layout else {
            self.input.marks = new;
            return false;
        };
        let Some(s) = selection else {
            let differs = old.is_styled && layout.choose_nothing();
            if differs {
                v.repainted();
                new.at = v.generation;
            }
            self.input.marks = new;
            return differs;
        };
        // In the same version there are no other rules.
        let same = old.of.is_some() && old.at == at;
        let mut known = if same { std::mem::take(&mut old.styles) } else { HashMap::new() };
        let mut has_rules = !same || old.has_rules;
        let fonts = v.fonts.get_or_insert_with(FontContext::new);
        let (cx, states, styles) = (&v.cx, &v.states, &v.styles);
        let (all, plain, differs) = self.engine.view(|doc, view| {
            layout.choose(doc, fonts, s.from, s.to, |elements| {
                let Some(styles) = styles.as_ref().filter(|_| has_rules) else { return Vec::new() };
                let missing: Vec<NodeId> = elements.iter().copied().filter(|n| !known.contains_key(n)).collect();
                if !missing.is_empty() {
                    if live && services.refresh_sheets(cx, doc) {
                        services.follow_scopes(cx, doc, view, None);
                    }
                    let defined = |n| view.is_some_and(|v| v.is_defined(n));
                    let sheets = services.sheets(&defined);
                    let found = styles.selections(doc, &sheets.dress(cx, Some(states)), sheets.document, &missing);
                    has_rules = !found.is_empty();
                    known.extend(missing.into_iter().zip(found));
                }
                elements.iter().map(|n| known.get(n).cloned().flatten()).collect()
            })
        });
        new.is_styled = plain.len() != all.len();
        if new.is_styled {
            new.plain = plain;
        }
        (new.all, new.styles, new.has_rules) = (all, known, has_rules);
        if differs {
            v.repainted();
            new.at = v.generation;
        }
        self.input.marks = new;
        differs
    }
}
