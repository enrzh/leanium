//! The list of downloads for the keyboard: a menu of all that can be done with them.

use super::super::Browser;
use super::{brief, About, Deed, Entry};
use crate::ui;

impl Browser {
    pub(in crate::browser) fn open_files_menu(&mut self) {
        if self.downloads.dir().is_none() && self.downloads.is_empty() {
            return;
        }
        let german = self.home_store().german;
        let (numbers, rows) = self.downloads.panel();
        let rows = numbers.into_iter().zip(rows);
        let mut entries: Vec<Entry> = rows
            .flat_map(|(number, row)| {
                let name = brief(&row.name);
                let entry = move |act: crate::downloads::Act| Entry {
                    label: format!("{} {name}", act.localized(german)),
                    usable: true,
                    deed: Deed::File(number, act),
                };
                row.acts.into_iter().map(entry)
            })
            .collect();
        let room = ((self.size.1 as f32 / self.scale - self.top()) / ui::ROW) as usize;
        entries.truncate(room.saturating_sub(1).max(1));
        entries.push(Entry {
            label: if german {
                "Ordner öffnen"
            } else {
                "Open Folder"
            }
            .into(),
            usable: self.downloads.dir().is_some(),
            deed: Deed::Folder,
        });
        self.take_keyboard();
        self.show_menu(About::Window, (self.size.0 as f32 / self.scale, self.top()), entries);
    }
}
