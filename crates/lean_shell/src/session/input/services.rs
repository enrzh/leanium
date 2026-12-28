//! Only a selection the user could copy can go to a Service.
use super::*;
use lean_ipc::favor::{ServiceText, SERVICE_LIMIT};

impl PageSession<'_> {
    pub(super) fn service_text(&self, cached: bool) -> Option<ServiceText> {
        if self.input.composing.is_some() || self.input.selecting_page {
            return None;
        }
        let id = |n: NodeId| n.index() as u32;
        if let Some(e) = &self.input.edit {
            let text = e.text.selected();
            if text.is_empty()
                || text.len() > SERVICE_LIMIT
                || e.kind == TextKind::Password
                || self.input.focus != Some(e.node)
            {
                return None;
            }
            let writable = self.engine.doc(|d| {
                if !connected(d, e.node)
                    || d.holds_password(e.node)
                    || forms::text_kind(d, e.node) == Some(TextKind::Password)
                {
                    return None;
                }
                Some(!forms::is_disabled(d, e.node) && d.attr_by_name(e.node, "readonly").is_none())
            })?;
            let at = e.text.selection();
            let n = id(e.node);
            return Some(ServiceText {
                text: text.into(),
                field: writable.then_some(n),
                ends: [n, at.start as u32, n, at.end as u32],
            });
        }
        let s = self.selection()?;
        // Script can change the DOM before the next layout consumes its changes.
        let cached = cached && !self.pending.any() && !self.has_chosen();
        let previous = self
            .view
            .borrow()
            .service
            .as_ref()
            .filter(|(of, _)| cached && *of == s)
            .map(|(_, text)| text.clone());
        let text = previous.unwrap_or_else(|| {
            let text = self
                .selected_up_to(SERVICE_LIMIT)
                .filter(|s| !s.is_empty() && s.len() <= SERVICE_LIMIT);
            if cached {
                self.view.borrow_mut().service = Some((s, text.clone()));
            }
            text
        })?;
        let field = self
            .host_now()
            .filter(|h| {
                [s.from, s.to].iter().all(|p| {
                    self.host_of(p.node)
                        .is_some_and(|other| other.node == h.node)
                })
            })
            .map(|h| id(h.node));
        Some(ServiceText {
            text,
            field,
            ends: [
                id(s.from.node),
                s.from.offset as u32,
                id(s.to.node),
                s.to.offset as u32,
            ],
        })
    }

    pub(in crate::session) fn service_reply(&mut self, old: ServiceText, text: &str) {
        if old.field.is_none() || text.len() > SERVICE_LIMIT {
            return;
        }
        self.sync_edit();
        self.mirror_host();
        if self.service_text(false).as_ref() != Some(&old) {
            return;
        }
        if self.input.edit.is_some() {
            self.change_text("insertReplacementText", Some(text), |edit| {
                // beforeinput may have changed the selection.
                let at = edit.selection();
                if at.start == old.ends[1] as usize
                    && at.end == old.ends[3] as usize
                    && edit.selected() == old.text
                {
                    edit.insert(text);
                }
            });
        } else {
            self.replace_service(&old, text);
        }
    }
}
