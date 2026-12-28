//! Browser-only address prompts and editor. The underlying settings document is empty.
use super::{
    asks::{Which, PATIENCE},
    menu, type_into, Above, Browser,
};
use crate::{
    addresses::label,
    input::{Key, Mods},
    page::PageId,
    settings::ADDRESSES,
    ui::TEXT,
    urlbar::LineEdit,
};
use lean_ipc::address::{Address, PARTS};
use lean_paint::{DisplayList, Rect};
use std::time::Instant;

pub(super) struct Question {
    pub(super) origin: String,
    address: Box<Address>,
    pub(super) until: Instant,
    pub(super) since: Option<Instant>,
}

fn prompt(de: bool, a: &Address) -> String {
    let ask = if de {
        "Adresse speichern?"
    } else {
        "Save address?"
    };
    format!("{ask} {}", menu::brief(&label(a)))
}

impl Browser {
    pub(super) fn heed_address(
        &mut self,
        index: usize,
        origin: String,
        address: Box<Address>,
        now: Instant,
    ) {
        if self.is_private() || !crate::passwords::allowed(&origin) {
            return;
        }
        let Some(t) = self.tabs.get(index) else {
            return;
        };
        if !t.shown.as_ref().is_some_and(|s| s.used)
            || t.addresses.len() >= 2
            || t.addresses.iter().any(|q| q.address == address)
        {
            return;
        }
        if self
            .home_store()
            .addresses
            .accepts(self.home_profile(), &address)
        {
            if let Some(t) = self.tabs.get_mut(index) {
                t.addresses.push_back(Question {
                    origin,
                    address,
                    until: now + PATIENCE,
                    since: None,
                });
                self.toolbar_dirty = true;
            }
        }
    }

    pub(super) fn address_question(&self) -> Option<String> {
        if self.is_private() || self.bar_question() != Some(Which::Address) {
            return None;
        }
        Some(prompt(
            self.home_store().german,
            &self.tab()?.addresses.front()?.address,
        ))
    }

    pub(super) fn answer_address(&mut self, yes: bool) {
        if self.address_question().is_none() {
            return;
        }
        let Some(t) = self.tabs.get_mut(self.active) else {
            return;
        };
        let Some(q) = t.addresses.pop_front() else {
            return;
        };
        self.toolbar_dirty = true;
        if yes {
            let saved =
                self.home_store()
                    .addresses
                    .change(self.home_profile(), None, Some(&q.address));
            self.address_result(saved);
        }
    }

    fn address_result(&mut self, saved: bool) {
        let de = self.home_store().german;
        self.tell(
            match (saved, de) {
                (true, true) => "Gespeichert",
                (true, false) => "Saved",
                (false, true) => "Adresse konnte nicht gespeichert werden",
                (false, false) => "Could not save address",
            }
            .into(),
        );
    }
}

const FIELDS: usize = PARTS.len();
const LINE: f32 = 34.0;
const START: f32 = 92.0;
const EN: [&str; FIELDS] = [
    "Full name",
    "First name",
    "Last name",
    "Company",
    "Street",
    "House number",
    "Address line 2",
    "Postal code",
    "City",
    "State / region",
    "Country",
    "Phone",
    "Email",
];
const DE: [&str; FIELDS] = [
    "Vollständiger Name",
    "Vorname",
    "Nachname",
    "Firma",
    "Straße",
    "Hausnummer",
    "Adresszusatz",
    "Postleitzahl",
    "Ort",
    "Bundesland",
    "Land",
    "Telefon",
    "E-Mail",
];

pub(super) struct Editor {
    page: PageId,
    id: Option<u64>,
    fields: [LineEdit; FIELDS],
    focus: usize,
    scroll: f32,
    confirm: bool,
    position: usize,
    count: usize,
}

impl Editor {
    fn address(&self) -> Option<Address> {
        let mut a = Address::default();
        for (p, e) in PARTS.into_iter().zip(&self.fields) {
            if !a.set(p, e.text()) {
                return None;
            }
        }
        a.complete().then_some(a)
    }

    fn scroll_to(&mut self, h: f32, y: f32) {
        self.scroll = y.clamp(0.0, (START + LINE * FIELDS as f32 - h).max(0.0));
    }
}

impl Browser {
    fn address_page(&self) -> Option<PageId> {
        let t = self.tab()?;
        let s = t.shown.as_ref()?;
        (!self.is_private()
            && s.info.url.eq_ignore_ascii_case(ADDRESSES)
            && t.history.current()?.initiator.is_none())
        .then_some(s.page.id)
    }

    fn editor(&self) -> Option<&Editor> {
        self.address_editor
            .as_deref()
            .filter(|e| Some(e.page) == self.address_page())
    }

    pub(super) fn tend_addresses(&mut self) {
        if self.address_editor.as_ref().map(|e| e.page) != self.address_page() {
            self.show_address(0);
        }
    }

    fn show_address(&mut self, position: usize) {
        self.dirty = true;
        self.address_editor = None;
        let Some(page) = self.address_page() else {
            return;
        };
        let (id, a, count) = {
            let store = self.home_store();
            let rows = store.addresses.rows(self.home_profile());
            let id = rows.get(position).map(|r| r.0);
            let a = id
                .and_then(|id| store.addresses.get(self.home_profile(), id))
                .unwrap_or_default();
            (id, a, rows.len())
        };
        let fields = PARTS.map(|p| {
            let mut e = LineEdit::default();
            e.set(a.get(p));
            e
        });
        self.address_editor = Some(Box::new(Editor {
            page,
            id,
            fields,
            position,
            count,
            focus: 0,
            scroll: 0.0,
            confirm: false,
        }));
    }

    fn editor_size(&self) -> (f32, f32) {
        (
            self.size.0 as f32 / self.scale,
            (self.size.1 as f32 / self.scale - self.top()).max(1.0),
        )
    }

    pub(super) fn address_scroll(&mut self, by: f32) -> bool {
        if self.editor().is_none() {
            return false;
        }
        let h = self.editor_size().1;
        if let Some(e) = &mut self.address_editor {
            e.scroll_to(h, e.scroll + by);
            self.dirty = true;
        }
        true
    }

    pub(super) fn address_press(&mut self) -> bool {
        let Some(e) = self.editor() else { return false };
        let (x, y) = (self.pointer.0, self.pointer.1 - self.top());
        if y < 0.0 {
            return false;
        }
        let (w, _) = self.editor_size();
        let left = ((w - 620.0) / 2.0).max(12.0);
        if e.id.is_none() || x < left || x > w - left {
            return true;
        }
        if (48.0..78.0).contains(&y) {
            let width = (w - 2.0 * left) / 4.0;
            let button = ((x - left) / width) as usize;
            if (x - left) % width < width - 4.0 {
                self.address_action(button);
            }
        } else if y >= START {
            let i = ((y - START + e.scroll) / LINE) as usize;
            if let Some(e) = self.address_editor.as_mut().filter(|_| i < FIELDS) {
                e.focus = i;
                e.confirm = false;
                self.dirty = true;
            }
        }
        true
    }

    fn address_action(&mut self, button: usize) {
        let Some(e) = self.editor() else { return };
        let Some(id) = e.id else { return };
        match button {
            0 | 1 if e.count > 0 => self
                .show_address((e.position + if button == 0 { e.count - 1 } else { 1 }) % e.count),
            2 | 3 => {
                if button == 3 && !e.confirm {
                    if let Some(e) = &mut self.address_editor {
                        e.confirm = true;
                    }
                    self.dirty = true;
                    return;
                }
                let a = e.address();
                let ok = (button == 3 || a.is_some())
                    && self.home_store().addresses.change(
                        self.home_profile(),
                        Some(id),
                        if button == 3 { None } else { a.as_ref() },
                    );
                if ok {
                    self.show_address(0);
                }
                self.address_result(ok);
            }
            _ => {}
        }
    }

    pub(super) fn address_input(&self) -> bool {
        self.editor().is_some_and(|e| e.id.is_some())
    }

    pub(super) fn address_key(&mut self, key: &Key, mods: Mods, again: bool) -> bool {
        if self.editor().is_none() {
            return false;
        }
        let h = self.editor_size().1;
        let Some(e) = &mut self.address_editor else {
            return false;
        };
        self.dirty = true;
        e.confirm = false;
        match key {
            Key::Tab => {
                e.focus = (e.focus + if mods.shift { FIELDS - 1 } else { 1 }) % FIELDS;
                let top = e.focus as f32 * LINE;
                e.scroll_to(h, e.scroll.min(top).max(START + top + LINE - h));
            }
            Key::Enter if !again => self.address_action(2),
            Key::Escape => self.show_address(0),
            _ => {
                if let Some(field) = e.fields.get_mut(e.focus) {
                    type_into(field, key, mods);
                }
            }
        }
        true
    }

    pub(super) fn address_picture(&self) -> Option<Above> {
        let e = self.editor()?;
        let (w, h) = self.editor_size();
        let left = ((w - 620.0) / 2.0).max(12.0);
        let width = (w - 2.0 * left).max(4.0);
        let t = &self.toolbar;
        let mut l = DisplayList::new();
        let de = self.home_store().german;
        let title = if de { "Adressen" } else { "Addresses" };
        let heading = if e.id.is_none() {
            if de {
                "Keine Adressen gespeichert".into()
            } else {
                "No saved addresses".into()
            }
        } else {
            format!("{title}   {} / {}", e.position + 1, e.count)
        };
        l.fill_rect(Rect::new(0.0, 0.0, w, h), t.colors.surface);
        t.text(&mut l, &heading, 21.0, left, 25.0, t.colors.ink);
        if e.id.is_some() {
            let buttons = if de {
                [
                    "Zurück",
                    "Weiter",
                    "Speichern",
                    if e.confirm {
                        "Wirklich löschen?"
                    } else {
                        "Löschen"
                    },
                ]
            } else {
                [
                    "Previous",
                    "Next",
                    "Save",
                    if e.confirm {
                        "Confirm delete"
                    } else {
                        "Delete"
                    },
                ]
            };
            for (i, text) in buttons.into_iter().enumerate() {
                let r = Rect::new(left + i as f32 * width / 4.0, 48.0, width / 4.0 - 4.0, 30.0);
                l.fill_rect(r, t.colors.field);
                t.centered(&mut l, text, TEXT, r, t.colors.ink);
            }
            l.push_clip_rect(Rect::new(0.0, START, w, (h - START).max(0.0)));
            let labels = if de { DE } else { EN };
            let offset = 150.0f32.min(width * 0.45);
            for (i, (field, label)) in e.fields.iter().zip(labels).enumerate() {
                let y = START + i as f32 * LINE - e.scroll;
                t.text(&mut l, label, TEXT, left, y + 15.0, t.colors.ink);
                let r = Rect::new(left + offset, y + 2.0, width - offset, 26.0);
                let focused = i == e.focus && !self.in_field();
                l.fill_rect(
                    r,
                    if focused {
                        t.colors.accent
                    } else {
                        t.colors.edge
                    },
                );
                l.fill_rect(
                    Rect::new(r.x + 1.0, r.y + 1.0, (r.width - 2.0).max(0.0), 24.0),
                    t.colors.surface,
                );
                super::vault::draw_line(
                    t,
                    &mut l,
                    r,
                    focused,
                    field.text(),
                    field.caret(),
                    field.selection(),
                    false,
                );
            }
            l.pop_clip();
        }
        let (pixels, size) = t.picture(&l, w, h, self.scale);
        Some(Above::new((0, self.toolbar_px()), pixels, size.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::address_labels;
    use lean_ipc::address::Part::*;

    #[test]
    fn address_questions_and_editor_labels_in_both_languages() {
        let mut a = Address::default();
        a.set(Street, "Oak Road");
        for (de, ask, yes, no, street, phone) in [
            (
                true,
                "Adresse speichern?",
                "Ja",
                "Nein",
                "Straße",
                "Telefon",
            ),
            (false, "Save address?", "Yes", "No", "Street", "Phone"),
        ] {
            assert_eq!(prompt(de, &a), format!("{ask} Oak Road"));
            assert_eq!(address_labels(de), (yes, no));
            let labels = if de { DE } else { EN };
            assert_eq!(labels[Street as usize], street);
            assert_eq!(labels[Phone as usize], phone);
        }
    }
}
