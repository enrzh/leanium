//! The menu of a tab: the secondary button on it, or Control and a click on a Mac. It is about
//! that tab, wherever it is by the time that the user chooses.

use std::time::Instant;

use super::super::access::TabNumber;
use super::super::leave::Quit;
use super::super::{Browser, Tab};
use super::{About, Deed, Entry};
use crate::ui::{self, Zone};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TabDeed {
    Reload,
    Duplicate,
    /// Pins it, or no more.
    Pin,
    /// Silences it, or no more.
    Mute(Option<String>, Option<crate::page::PageId>, bool),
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
#[derive(Clone, Default)]
struct Facts {
    /// The place of the tab, and how many there are.
    at: usize,
    count: usize,
    can_copy: bool,
    can_reopen: bool,
    pinned: bool,
    muted: bool,
    host: Option<String>,
    page: Option<crate::page::PageId>,
    de: bool,
    /// How many windows of this kind there are; 0 if there can be only one.
    windows: usize,
}

/// What is in the menu of a tab.
fn entries(f: Facts) -> Vec<Entry> {
    let Facts { at, count, can_copy, can_reopen, .. } = f;
    let label = |en: &'static str, de: &'static str| if f.de { de } else { en };
    let sound = match (f.de, f.muted) {
        (true, true) => "Stummschaltung der Website aufheben",
        (true, false) => "Website stummschalten",
        (false, true) => "Unmute Site",
        (false, false) => "Mute Site",
    };
    [
        (label("Reload", "Neu laden"), true, TabDeed::Reload),
        (label("Duplicate", "Duplizieren"), can_copy, TabDeed::Duplicate),
        (if f.pinned { label("Unpin Tab", "Tab lösen") } else { label("Pin Tab", "Tab anheften") }, true, TabDeed::Pin),
        (sound, true, TabDeed::Mute(f.host, f.page, !f.muted)),
        (label("Move Tab to New Window", "Tab in neues Fenster verschieben"), count > 1, TabDeed::ToNewWindow),
        (label("Move Tab to Other Window", "Tab in anderes Fenster verschieben"), f.windows > 1, TabDeed::ToOtherWindow),
        (label("Close Tab", "Tab schließen"), true, TabDeed::Close),
        (label("Close Other Tabs", "Andere Tabs schließen"), count > 1, TabDeed::CloseOthers),
        (label("Close Tabs to the Right", "Tabs rechts schließen"), at + 1 < count, TabDeed::CloseRight),
        (label("Reopen Closed Tab", "Geschlossenen Tab wieder öffnen"), can_reopen, TabDeed::Reopen),
    ]
    .into_iter()
    .filter(|e| f.windows > 0 || !matches!(e.2, TabDeed::ToNewWindow | TabDeed::ToOtherWindow))
    .map(|(label, usable, deed)| Entry { label: label.to_owned(), usable, deed: Deed::Tab(deed) })
    .collect()
}

fn mute_host(tab: &Tab) -> Option<String> {
    crate::quiet::host(
        tab.shown
            .as_ref()
            .map_or_else(|| tab.url(), |s| s.info.url.as_str()),
    )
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
        let de = self.store().german;
        let facts = Facts {
            at: index,
            count: self.tabs.len(),
            can_copy: tab.copied().is_some(),
            can_reopen: self.house.has_closed(),
            pinned: tab.pinned,
            muted: tab.muted,
            host: mute_host(tab),
            page: tab.shown.as_ref().map(|s| s.page.id),
            de,
            windows: if self.options.windows { self.house.count() } else { 0 },
        };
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
            TabDeed::Mute(host, page, wanted) => {
                let t = &self.tabs[at];
                if let Some(host) = host {
                    let url = t
                        .shown
                        .as_ref()
                        .map_or_else(|| t.url(), |s| s.info.url.as_str());
                    self.store()
                        .quiet
                        .set_for(url, &host, wanted, self.shared.client.profile());
                } else if let Some(s) = self.tabs[at].shown.as_mut().filter(|s| {
                    Some(s.page.id) == page && crate::quiet::host(&s.info.url).is_none()
                }) {
                    s.live.local_mute = wanted;
                }
                self.tend_sounds(now);
            }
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
    fn the_sound_choice_names_the_site() {
        let labels = |de, muted| entries(Facts { de, muted, ..Facts::default() })[3].label.clone();
        assert_eq!(labels(true, false), "Website stummschalten");
        assert_eq!(labels(false, true), "Unmute Site");
    }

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
