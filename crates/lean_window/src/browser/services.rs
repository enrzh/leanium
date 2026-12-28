//! Match the returned text against the original selection before editing.
use super::Browser;
use lean_ipc::favor::{ServiceText, SERVICE_LIMIT};
use lean_shell::session::Command;
use std::time::Instant;

impl Browser {
    /// Selection of the active editor or page. The number identifies the owner.
    pub fn service_selection(&self) -> Option<(u64, ServiceText)> {
        if !self.in_front || self.asked().is_some() || self.is_covered() || self.dev_has_keys() {
            return None;
        }
        let edit = if self.finds() {
            Some((&self.find.as_ref()?.edit, 1))
        } else if self.focused {
            Some((&self.edit, 0))
        } else {
            None
        };
        if let Some((edit, kind)) = edit {
            let part = edit.selection();
            if part.is_empty() || part.len() > SERVICE_LIMIT || self.composing.is_some() {
                return None;
            }
            return Some((
                u64::MAX - kind,
                ServiceText {
                    text: edit.selected().into(),
                    field: Some(0),
                    ends: [0, part.start as u32, 0, part.end as u32],
                },
            ));
        }
        if self.vault().is_some() || !self.panes.is_plain() {
            return None;
        }
        let s = self.shown()?;
        Some((s.page.id, s.live.overlay.service.clone()?))
    }

    /// Apply a Service result once, preserving the normal editor event path.
    pub fn service_replace(&mut self, old: (u64, ServiceText), text: String, now: Instant) {
        if text.len() > SERVICE_LIMIT || old.1.field.is_none() || self.service_selection().as_ref() != Some(&old) {
            return;
        }
        if self.finds() {
            if let Some(f) = &mut self.find {
                f.edit.insert(&text);
            }
            self.toolbar_dirty = true;
            self.look_for();
        } else if self.focused {
            self.edit.insert(&text);
            self.toolbar_dirty = true;
            self.suggest();
        } else {
            self.act(now);
            if let Some(s) = self.shown_mut() {
                s.page.send(Command::Service(old.1, text));
            }
        }
    }
}
