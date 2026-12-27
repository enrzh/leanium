//! The menus for bookmarks: of a folder in the bar, of what has no room there, of one bookmark
//! and of the star. All are of the same kind as the context menu, with the same keys.

use std::time::Instant;

use super::super::marks::{name_of, Leads};
use super::super::Browser;
use super::{About, Deed, Entry};
use crate::bookmarks::Stand;
use crate::ui;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MarkDeed {
    Open(String),
    OpenBehind(String),
    Folder(String),
    Edit(String),
    Remove(String),
    All,
    /// Shows the bar, or hides it.
    Bar(bool),
}

fn entry(label: impl Into<String>, deed: MarkDeed) -> Entry {
    Entry { label: label.into(), usable: true, deed: Deed::Mark(deed) }
}

/// What stands in the bar, as entries.
fn entries<'a>(all: impl Iterator<Item = Stand<'a>>) -> Vec<Entry> {
    all.map(|stand| match stand {
        Stand::Page(b) => entry(name_of(b), MarkDeed::Open(b.url.clone())),
        Stand::Folder(name) => entry(format!("{} \u{25b8}", super::brief(name)), MarkDeed::Folder(name.to_owned())),
    })
    .collect()
}

impl Browser {
    /// Shows as many of these as have room, then the way to all of them, and `last`.
    fn show_marks_menu(&mut self, mut entries: Vec<Entry>, last: Option<Entry>, x: f32) {
        let rows = ((self.size.1 as f32 / self.scale - self.top()) / ui::ROW) as usize;
        let room = rows.saturating_sub(1 + usize::from(last.is_some())).max(1);
        entries.truncate(room);
        entries.push(entry("All Bookmarks", MarkDeed::All));
        entries.extend(last);
        self.take_keyboard();
        self.show_menu(About::Window, (x, self.top()), entries);
    }

    pub(in crate::browser) fn open_folder_menu(&mut self, name: &str, x: f32) {
        let entries = entries(self.home_store().bookmarks.in_folder(name).map(Stand::Page));
        self.show_marks_menu(entries, None, x);
    }

    /// What the bar has no room for.
    pub(in crate::browser) fn open_rest_menu(&mut self) {
        let entries = entries(self.home_store().bookmarks.bar().into_iter().skip(self.marks.leads.len()));
        self.show_marks_menu(entries, None, self.size.0 as f32 / self.scale);
    }

    /// All that is in the bar, or would be: for the keyboard.
    pub(in crate::browser) fn open_marks_menu(&mut self, x: f32) {
        let entries = entries(self.home_store().bookmarks.bar().into_iter());
        let on = self.marks.on;
        let switch = entry(if on { "Hide Bookmark Bar" } else { "Show Bookmark Bar" }, MarkDeed::Bar(!on));
        self.show_marks_menu(entries, Some(switch), x);
    }

    /// The menu of what is in the bar at this place.
    pub(in crate::browser) fn open_mark_menu(&mut self, index: usize) {
        match self.marks.leads.get(index).cloned() {
            Some(Leads::Page(url)) => {
                let entries = vec![
                    entry("Open in New Tab", MarkDeed::OpenBehind(url.clone())),
                    entry("Edit", MarkDeed::Edit(url.clone())),
                    entry("Remove", MarkDeed::Remove(url)),
                ];
                self.take_keyboard();
                self.show_menu(About::Window, self.pointer, entries);
            }
            Some(Leads::Folder(_)) => self.press_mark(index, false, Instant::now()),
            None => {}
        }
    }

    pub(in crate::browser) fn open_star_menu(&mut self, url: String) {
        let (edit, remove, all) = if self.home_store().german {
            (
                "Lesezeichen bearbeiten",
                "Lesezeichen entfernen",
                "Alle Lesezeichen",
            )
        } else {
            ("Edit Bookmark", "Remove Bookmark", "All Bookmarks")
        };
        let entries = vec![
            entry(edit, MarkDeed::Edit(url.clone())),
            entry(remove, MarkDeed::Remove(url)),
            entry(all, MarkDeed::All),
        ];
        self.take_keyboard();
        self.show_menu(About::Window, (self.size.0 as f32 / self.scale, self.top()), entries);
    }

    pub(super) fn do_to_mark(&mut self, deed: MarkDeed, now: Instant) {
        match deed {
            MarkDeed::Open(url) => self.navigate(&url, now),
            MarkDeed::OpenBehind(url) => self.open_tab(&url, true, now),
            MarkDeed::Folder(name) => {
                let named = |l: &Leads| *l == Leads::Folder(name.clone());
                let at = self.marks.leads.iter().position(named).and_then(|i| self.marks.shown.get(i));
                let x = at.map_or(self.size.0 as f32 / self.scale, |m| m.area.x);
                self.open_folder_menu(&name, x);
            }
            MarkDeed::Edit(url) => self.edit_mark(&url, now),
            MarkDeed::Remove(url) => self.drop_mark(&url),
            MarkDeed::All => self.open_own("about:bookmarks", now),
            MarkDeed::Bar(on) => self.show_marks(on),
        }
    }
}
