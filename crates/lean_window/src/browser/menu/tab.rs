//! The menu of a tab: the secondary button on it, or Control and a click on a Mac. It is about
//! that tab, wherever it is by the time that the user chooses.

use std::time::Instant;

use super::super::access::TabNumber;
use super::super::leave::Quit;
use super::super::{Browser, Tab};
use super::{About, Deed, Entry};
use crate::ui::{self, Zone};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TabDeed {
    Reload,
    Duplicate,
    /// Pins it, or no more.
    Pin,
    /// Silences it, or no more.
    Mute,
    ToNewWindow,
    ToOtherWindow,
    Close,
    CloseOthers,
    CloseRight,
    Reopen,
    NewGroup,
    AddTo(TabNumber),
    Remove,
    Rename,
    Color(u8),
    Ungroup,
}

/// What the menu goes by.
#[derive(Clone, Copy, Default)]
struct Facts {
    /// The place of the tab, and how many there are.
    at: usize,
    count: usize,
    can_copy: bool,
    can_reopen: bool,
    pinned: bool,
    muted: bool,
    /// How many windows of this kind there are; 0 if there can be only one.
    windows: usize,
}

/// What is in the menu of a tab.
fn entries(f: Facts) -> Vec<Entry> {
    let Facts { at, count, can_copy, can_reopen, .. } = f;
    [
        ("Reload", true, TabDeed::Reload),
        ("Duplicate", can_copy, TabDeed::Duplicate),
        (if f.pinned { "Unpin Tab" } else { "Pin Tab" }, true, TabDeed::Pin),
        (if f.muted { "Unmute Tab" } else { "Mute Tab" }, true, TabDeed::Mute),
        ("Move Tab to New Window", count > 1, TabDeed::ToNewWindow),
        ("Move Tab to Other Window", f.windows > 1, TabDeed::ToOtherWindow),
        ("Close Tab", true, TabDeed::Close),
        ("Close Other Tabs", count > 1, TabDeed::CloseOthers),
        ("Close Tabs to the Right", at + 1 < count, TabDeed::CloseRight),
        ("Reopen Closed Tab", can_reopen, TabDeed::Reopen),
    ]
    .into_iter()
    .filter(|e| f.windows > 0 || !matches!(e.2, TabDeed::ToNewWindow | TabDeed::ToOtherWindow))
    .map(|(label, usable, deed)| Entry { label: label.to_owned(), usable, deed: Deed::Tab(deed) })
    .collect()
}

impl Browser {
    /// Opens the menu of a tab where the pointer is.
    pub(in crate::browser) fn open_tab_menu(&mut self, index: usize) {
        self.show_tab_menu(index, self.pointer);
    }

    /// The same for the keyboard: that of the tab in front, below it.
    pub(in crate::browser) fn open_front_menu(&mut self) {
        let place = ui::place_of(
            Zone::Tab(self.slot(self.active)),
            self.size.0 as f32 / self.scale,
            self.ends,
            self.tab_row(),
            false,
        );
        self.show_tab_menu(self.active, (place.x, self.top()));
    }

    fn show_tab_menu(&mut self, index: usize, at: (f32, f32)) {
        if self.dragging.is_going() {
            return;
        }
        let Some(tab) = self.tabs.get(index) else { return };
        let number = tab.number;
        let facts = Facts {
            at: index,
            count: self.tabs.len(),
            can_copy: tab.copied().is_some(),
            can_reopen: self.house.has_closed(),
            pinned: tab.pinned,
            muted: tab.muted,
            windows: if self.options.windows { self.house.count() } else { 0 },
        };
        let de = self.store().german;
        let mut items = entries(facts);
        let several = self.row.selected.len() > 1 && self.row.selected.contains(&number);
        if several {
            for item in &mut items {
                match item.deed {
                    Deed::Tab(TabDeed::ToNewWindow) => {
                        item.usable = self.row.selected.len() < self.tabs.len();
                        item.label = if de {
                            "Tabs in neues Fenster verschieben"
                        } else {
                            "Move Tabs to New Window"
                        }
                        .into();
                    }
                    Deed::Tab(TabDeed::ToOtherWindow) => {
                        item.label = if de {
                            "Tabs in anderes Fenster verschieben"
                        } else {
                            "Move Tabs to Other Window"
                        }
                        .into();
                    }
                    _ => {}
                }
            }
        }
        let mut add = |label: &str, deed| {
            items.push(Entry {
                label: label.into(),
                usable: true,
                deed: Deed::Tab(deed),
            })
        };
        let new = match (de, several) {
            (false, false) => "Add Tab to New Group",
            (false, true) => "Add Tabs to New Group",
            (true, false) => "Tab zu neuer Gruppe hinzufügen",
            (true, true) => "Tabs zu neuer Gruppe hinzufügen",
        };
        add(new, TabDeed::NewGroup);
        if tab.group.is_some() {
            add(
                if de {
                    "Aus Gruppe entfernen"
                } else {
                    "Remove from Group"
                },
                TabDeed::Remove,
            );
        }
        let prefix = if de { "Hinzufügen zu" } else { "Add to" };
        for (i, _) in self.slots().filter(|(_, header)| *header).take(12) {
            let other = &self.tabs[i];
            if let Some(g) = &other.group {
                if !tab.belongs(g) {
                    add(
                        &format!("{prefix} {}", g.name),
                        TabDeed::AddTo(other.number),
                    );
                }
            }
        }
        self.take_keyboard();
        self.show_menu(About::Tab(number), at, items);
    }

    pub(in crate::browser) fn group_menu(&mut self, i: usize) {
        let Some(tab) = self.tabs.get(i) else { return };
        let number = tab.number;
        let de = self.store().german;
        let mut items = Vec::new();
        let mut add = |label: &str, deed| {
            items.push(Entry {
                label: label.into(),
                usable: true,
                deed: Deed::Tab(deed),
            })
        };
        add(
            if de {
                "Gruppe umbenennen"
            } else {
                "Rename Group"
            },
            TabDeed::Rename,
        );
        for (index, &(en, german, _)) in ui::GROUP_COLORS.iter().enumerate() {
            add(if de { german } else { en }, TabDeed::Color(index as u8));
        }
        add(
            if de {
                "Gruppierung aufheben"
            } else {
                "Ungroup"
            },
            TabDeed::Ungroup,
        );
        self.take_keyboard();
        self.show_menu(About::Tab(number), self.pointer, items);
    }

    /// Where a tab is now.
    pub(super) fn place_of_tab(&self, number: TabNumber) -> Option<usize> {
        self.tabs.iter().position(|t| t.number == number)
    }

    pub(super) fn do_to_tab(&mut self, number: TabNumber, deed: TabDeed, now: Instant) {
        let Some(at) = self.place_of_tab(number) else { return };
        match deed {
            TabDeed::Reload => self.reload_tab(at, false, now),
            TabDeed::Duplicate => self.duplicate_tab(at, now),
            TabDeed::Pin => self.pin_tab(at),
            TabDeed::Mute => self.mute_tab(at, now),
            TabDeed::ToNewWindow => self.tab_to_window(number, now),
            TabDeed::ToOtherWindow => self.throw_tab(number),
            TabDeed::Close => {
                if !self.close_tab(at, now) {
                    self.quit = Quit::Now;
                }
            }
            TabDeed::CloseOthers => self.close_all_but(number, |_| true, now),
            TabDeed::CloseRight => self.close_all_but(number, |i| i > at, now),
            TabDeed::Reopen => self.reopen_tab(now),
            TabDeed::NewGroup => {
                let name = if self.store().german {
                    "Neue Gruppe"
                } else {
                    "New Group"
                };
                let group = crate::recover::TabGroup {
                    name: name.into(),
                    ..Default::default()
                };
                self.regroup(at, Some(std::sync::Arc::new(group)));
                if let Some(i) = self.place_of_tab(number) {
                    self.name_group(i);
                }
            }
            TabDeed::AddTo(id) => {
                if let Some(g) = self
                    .place_of_tab(id)
                    .and_then(|i| self.tabs[i].group.clone())
                {
                    self.regroup(at, Some(g));
                }
            }
            TabDeed::Remove => self.regroup(at, None),
            TabDeed::Rename => self.name_group(at),
            TabDeed::Color(color) => self.change_group(at, |g| g.color = color),
            TabDeed::Ungroup => {
                let members = self.members(at);
                for t in &mut self.tabs {
                    if members.contains(&t.number) {
                        t.group = None;
                    }
                }
                self.row_changed();
            }
        }
    }

    /// Closes the tabs at these places, but never this one, which comes to the front if the one
    /// there is closed. Pinned ones stay. A page that wants to be asked before is asked.
    fn close_all_but(&mut self, number: TabNumber, goes: impl Fn(usize) -> bool, now: Instant) {
        if let Some(at) = self.place_of_tab(number).filter(|_| goes(self.active)) {
            self.select_tab(at, now);
        }
        // From the right, so that each comes back to its place.
        let gone = |(i, t): (usize, &Tab)| (goes(i) && t.number != number && !t.pinned).then_some(t.number);
        let all: Vec<TabNumber> = self.tabs.iter().enumerate().filter_map(gone).collect();
        for tab in all.into_iter().rev() {
            if let Some(at) = self.place_of_tab(tab) {
                // Never the last one.
                self.close_tab(at, now);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_can_be_done_can_be_chosen() {
        let usable = |at, count, can_copy, can_reopen| -> Vec<bool> {
            entries(Facts { at, count, can_copy, can_reopen, ..Facts::default() }).iter().map(|e| e.usable).collect()
        };
        assert_eq!(usable(0, 1, false, false), [true, false, true, true, true, false, false, false]);
        assert_eq!(usable(0, 3, true, true), [true; 8]);
        assert_eq!(usable(2, 3, true, false), [true, true, true, true, true, true, false, false]);
        let with = |count, windows| entries(Facts { count, windows, ..Facts::default() });
        let moves = |all: Vec<Entry>| all.into_iter().filter(|e| e.label.starts_with("Move")).map(|e| e.usable).collect::<Vec<_>>();
        assert_eq!((moves(with(1, 0)), moves(with(1, 1)), moves(with(2, 2))), (vec![], vec![false, false], vec![true, true]));
    }
}
