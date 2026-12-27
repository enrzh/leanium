//! The look of selected text. Most pages say nothing about it: then whoever
//! shows the page marks the text above it. With rules for `::selection` the
//! page itself paints the text again, on another ground. So it does with what script
//! marks by `CSS.highlights`.

use std::collections::HashMap;
use std::rc::Rc;

use lean_dom::NodeId;
use lean_layout::{Mark, TextPosition};
use lean_paint::{FontContext, Rect};
use lean_style::ComputedStyle;

use super::hit::Selection;
use super::{Engine, PageSession};

/// A text field and the characters that are selected in it.
type Field = (NodeId, (usize, usize));

/// What is known about the selection in one version of the page.
#[derive(Default)]
pub(super) struct Marks {
    /// The selection as it was set, whether or not there is such a place.
    of: Option<Selection>,
    /// The same in the edited field, by its characters, if nothing of the page is selected.
    pub field: Option<Field>,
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
        (m.of, m.field) != (self.selected(), self.selected_field()) && (m.of.is_none() && m.field.is_none() || m.has_rules)
    }

    fn selected_field(&self) -> Option<Field> {
        let (node, text, range) = self.edited_part().filter(|_| self.selected().is_none())?;
        let count = |at: usize| text.get(..at).map_or(0, |t| t.chars().count());
        Some((node, (count(range.start), count(range.end))))
    }

    /// Finds out where the selection is and has it painted if it has a style.
    /// Returns whether the page looks different.
    pub(super) fn follow_selection(&mut self) -> bool {
        let (of, field, at) = (self.selected(), self.selected_field(), self.generation());
        let m = &self.input.marks;
        if (m.of, m.field, m.at) == (of, field, at) || of.is_none() && m.of.is_none() && field.is_none() && m.field.is_none() {
            return false;
        }
        let mut old = std::mem::take(&mut self.input.marks);
        let mut new = Marks { of, field, at, ..Marks::default() };
        if let Some(field) = field {
            return self.follow_field(old, new, field);
        }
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

    /// The same for what is selected in a text field, which looks as `::selection` of the field
    /// says.
    fn follow_field(&mut self, old: Marks, mut new: Marks, (node, part): Field) -> bool {
        let live = matches!(self.engine, Engine::Live(_));
        // In the same version there are no other rules.
        let same = old.field.is_some() && old.at == new.at;
        new.has_rules = !same || old.has_rules;
        new.styles = if same { old.styles } else { HashMap::new() };
        let services = &mut *self.services.borrow_mut();
        let v = &mut *self.view.borrow_mut();
        let (cx, states, styles) = (&v.cx, &v.states, &v.styles);
        if let Some(styles) = styles.as_ref().filter(|_| new.has_rules && !new.styles.contains_key(&node)) {
            let found = self.engine.view(|doc, view| {
                if live && services.refresh_sheets(cx, doc) {
                    services.follow_scopes(cx, doc, view, None);
                }
                let defined = |n| view.is_some_and(|v| v.is_defined(n));
                let sheets = services.sheets(&defined);
                styles.selections(doc, &sheets.dress(cx, Some(states)), sheets.document, &[node])
            });
            new.has_rules = !found.is_empty();
            new.styles.insert(node, found.into_iter().next().flatten());
        }
        let style = new.styles.get(&node).cloned().flatten();
        let differs = v.layout.as_mut().is_some_and(|layout| {
            let chosen = style.and_then(|s| layout.choose_in_field(node, part, &s, v.index.get_mut()));
            new.is_styled = chosen.is_some();
            chosen.unwrap_or_else(|| old.is_styled && layout.choose_nothing())
        });
        if differs {
            v.repainted();
            new.at = v.generation;
        }
        self.input.marks = new;
        differs
    }

    /// Has the ranges painted that script has marked, where they are now. Returns whether the page
    /// looks different.
    pub(super) fn follow_highlights(&mut self) -> bool {
        let (any, new, at) = {
            let v = &mut *self.view.borrow_mut();
            (v.has_highlights, std::mem::take(&mut v.new_highlights), v.generation)
        };
        if !any && self.input.marked_at.is_none() || !new && self.input.marked_at == Some(at) {
            return false;
        }
        let all = match &self.engine {
            Engine::Live(l) if any => l.js().on(|js| js.highlights()).unwrap_or_default(),
            _ => Vec::new(),
        };
        let mut marks = Vec::new();
        for (which, highlight) in all.iter().enumerate() {
            let places = highlight.parts.iter().map(|p| p.map(|(node, offset)| TextPosition { node, offset }));
            // In one text only those that go forward have something in them.
            let places = places.filter(|[from, to]| from.node != to.node || from.offset < to.offset);
            marks.extend(places.map(|[from, to]| Mark { which: which as u32, from, to }));
        }
        let services = &mut *self.services.borrow_mut();
        let v = &mut *self.view.borrow_mut();
        let (cx, states, styles) = (&v.cx, &v.states, &v.styles);
        let Some((layout, styles)) = v.layout.as_mut().zip(styles.as_ref()) else { return false };
        let differs = self.engine.view(|doc, view| {
            layout.mark(doc, &marks, |which, elements| {
                let Some(highlight) = all.get(which as usize) else { return Vec::new() };
                if services.refresh_sheets(cx, doc) {
                    services.follow_scopes(cx, doc, view, None);
                }
                let defined = |n| view.is_some_and(|v| v.is_defined(n));
                let sheets = services.sheets(&defined);
                styles.highlights(doc, &sheets.dress(cx, Some(states)), sheets.document, elements, &highlight.name)
            })
        });
        if differs {
            v.repainted();
        }
        self.input.marked_at = any.then_some(v.generation);
        differs
    }
}
