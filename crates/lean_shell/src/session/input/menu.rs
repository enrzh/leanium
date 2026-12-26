//! What is under the pointer when the user opens the context menu. The menu itself is
//! the browser's.

use lean_ipc::act::MAX_EXCERPT;

use super::*;

/// What a context menu can be about.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Menu {
    /// Where the link there leads.
    pub link: Option<Navigation>,
    /// The picture there.
    pub image: Option<Navigation>,
    /// The start of the text that is selected there, empty if there is none or if it is
    /// that of a password.
    pub selected: String,
    /// It is a field for text, and whether the user can change it.
    pub field: Option<bool>,
}

impl PageSession<'_> {
    /// The field for text that a press on this element is for.
    pub(super) fn field_at(&self, target: NodeId) -> Option<NodeId> {
        let v = self.view.borrow();
        let boxed = |n| v.styles.as_ref().is_none_or(|s| has_box(s, n));
        self.engine.doc(|d| forms::focus_at(d, target, self.input.focus, &boxed).filter(|&n| forms::text_kind(d, n).is_some()))
    }

    /// The secondary button gives the keyboard to a field, for what the menu does there.
    /// What is selected in it stays.
    pub(super) fn focus_for_menu(&mut self, target: NodeId, point: (f32, f32)) {
        if !self.engine.doc(|d| d.is_alive(target) && connected(d, target)) {
            return;
        }
        let Some(field) = self.field_at(target) else { return self.menu_in_host(target, point) };
        let chosen = self.input.edit.as_ref().is_some_and(|e| e.node == field && !e.text.selection().is_empty());
        self.input.by_key = false;
        self.set_focus(Some(field));
        self.led_to(Some(field));
        if !chosen && self.input.edit.as_ref().is_some_and(|e| e.node == field) {
            self.place_caret(point, false);
        }
    }

    /// Has the browser show the menu for this place.
    pub(super) fn open_menu(&mut self, target: NodeId, link: Option<NodeId>, point: (f32, f32)) {
        // Script may have taken away what was pressed.
        let there = |n: NodeId| self.engine.doc(|d| d.is_alive(n) && connected(d, n));
        if !there(target) {
            return self.updates.push(Update::Menu(Box::default()));
        }
        let link = link.filter(|&l| there(l)).map(|l| self.clicked(l)).and_then(|c| {
            let referrer = c.referrer();
            Some(self.lead_to(c.url?, referrer))
        });
        let image = self.image_at(target).map(|url| self.lead_to(url, None));
        let field = self.field_at(target);
        let edit = self.input.edit.as_ref().filter(|e| Some(e.node) == field);
        let (selected, field) = match edit {
            Some(e) => {
                let fixed = self.engine.doc(|d| d.attr_by_name(e.node, "readonly").is_some() || forms::is_disabled(d, e.node));
                let secret = e.kind == TextKind::Password;
                (if secret { String::new() } else { e.text.selected().to_owned() }, Some(!fixed))
            }
            None => {
                let edits = self.is_pressed_to_edit(target);
                (self.selected_at(point).unwrap_or_default(), edits.then_some(true))
            }
        };
        let selected = selected[..selected.floor_char_boundary(MAX_EXCERPT)].to_owned();
        self.updates.push(Update::Menu(Box::new(Menu { link, image, selected, field })));
    }

    /// As with a link that opens a new tab.
    fn lead_to(&self, url: Url, referrer: Option<ReferrerPolicy>) -> Navigation {
        let mut to = self.navigation(url, None, referrer, false);
        if let Some(by) = &mut to.initiator {
            by.sandbox = self.security.sandbox_of_popups();
        }
        to
    }

    /// The address of the picture that an element shows, if one could have led there by
    /// a link.
    pub(super) fn image_at(&self, node: NodeId) -> Option<Url> {
        let services = self.services.borrow();
        let src = self.engine.doc(|d| match d.tag(node) {
            Some(a::IMG) => services.pictures.source(node).or_else(|| d.attr_by_name(node, "src")).map(str::to_owned),
            Some(a::INPUT) if forms::input_type(d, node).as_deref() == Some("image") => d.attr_by_name(node, "src").map(str::to_owned),
            _ => None,
        })?;
        resolve_link_in(&self.page_url, &self.base, &src, services.encoding)
    }

    /// The selected text, if the point is on it.
    pub(super) fn selected_at(&mut self, point: (f32, f32)) -> Option<String> {
        let scroll = self.view.borrow().scroll;
        let (x, y) = (point.0 + scroll.0, point.1 + scroll.1);
        let on = |r: &Rect| x >= r.x && x < r.right() && y >= r.y && y < r.bottom();
        self.selection_marks().iter().any(on).then(|| self.selected_text()).flatten()
    }
}
