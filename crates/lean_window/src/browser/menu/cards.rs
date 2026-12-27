//! The notifications of extensions for the keyboard: a menu of all that can be done with them.

use super::super::Browser;
use super::{brief, About, Deed, Entry};
use crate::ui;

impl Browser {
    pub(in crate::browser) fn open_cards_menu(&mut self) {
        let deeds = self.card_deeds();
        if deeds.is_empty() {
            return;
        }
        let mut entries: Vec<Entry> = deeds.into_iter().map(|(label, number, part)| Entry { label: brief(&label), usable: true, deed: Deed::Card(number, part) }).collect();
        let room = ((self.size.1 as f32 / self.scale - self.top()) / ui::ROW) as usize;
        entries.truncate(room.max(1));
        self.take_keyboard();
        self.show_menu(About::Window, (self.size.0 as f32 / self.scale, self.size.1 as f32 / self.scale), entries);
    }
}
