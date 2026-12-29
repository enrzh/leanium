//! A heading occupies one slot. All other slots refer to visible tabs.
//! Keep real indices for page operations and stable numbers across a drag.
use super::{access::TabNumber, type_into, Above, Browser, Tab};
use crate::input::{Key, Mods};
use crate::recover::{TabGroup, GROUP_NAME};
use crate::ui::{self, Zone};
use crate::urlbar::LineEdit;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

pub(super) type Selection = HashSet<TabNumber>;

#[derive(Default)]
pub(super) struct Strip {
    pub titles: Vec<String>,
    pub sounds: Vec<ui::Sound>,
    pub icons: Vec<Option<ui::Icon>>,
    pub decorations: Vec<ui::Decoration>,
    pub active: usize,
}

impl Tab {
    pub(super) fn belongs(&self, g: &Arc<TabGroup>) -> bool {
        self.group.as_ref().is_some_and(|own| Arc::ptr_eq(own, g))
    }

    pub(super) fn folded(&self) -> bool {
        self.group.as_ref().is_some_and(|g| g.folded)
    }
}

impl Browser {
    pub(super) fn slots(&self) -> impl Iterator<Item = (usize, bool)> + '_ {
        self.tabs.iter().enumerate().flat_map(move |(i, t)| {
            let first = t
                .group
                .as_ref()
                .is_some_and(|g| i == 0 || !self.tabs[i - 1].belongs(g));
            first
                .then_some((i, true))
                .into_iter()
                .chain((!t.folded()).then_some((i, false)))
        })
    }

    pub(super) fn slot(&self, index: usize) -> usize {
        self.slots()
            .position(|s| s == (index, false))
            .unwrap_or_default()
    }

    pub(super) fn row_zone(&self, zone: Zone) -> Option<Zone> {
        let (Zone::Tab(slot) | Zone::CloseTab(slot)) = zone else {
            return Some(zone);
        };
        let (i, header) = self.slots().nth(slot)?;
        Some(if header {
            Zone::Group(i)
        } else if zone == Zone::Tab(slot) {
            Zone::Tab(i)
        } else {
            Zone::CloseTab(i)
        })
    }

    pub(super) fn strip_hover(&self) -> Option<Zone> {
        Some(match self.hover? {
            Zone::Tab(i) => Zone::Tab(self.slot(i)),
            Zone::Sound(i) => Zone::Sound(self.slot(i)),
            Zone::CloseTab(i) => Zone::CloseTab(self.slot(i)),
            other => other,
        })
    }

    pub(super) fn visible_strip(&self) -> Strip {
        let mut strip = Strip::default();
        for (i, header) in self.slots() {
            let t = &self.tabs[i];
            let title = if let Some(g) = t.group.as_ref().filter(|_| header) {
                format!("{} {}", if g.folded { "▶" } else { "▼" }, g.name)
            } else {
                if i == self.active {
                    strip.active = strip.titles.len();
                }
                let title = t.title();
                if i != self.active && t.waits_for_answer() {
                    format!("● {title}")
                } else {
                    title
                }
            };
            strip.titles.push(title);
            strip.icons.push(if header { None } else { t.icon() });
            strip
                .sounds
                .push(if header { ui::Sound::None } else { t.sound });
            strip.decorations.push(ui::Decoration {
                header,
                color: t.group.as_ref().map(|g| g.color),
                selected: self.row.selected.contains(&t.number),
            });
        }
        strip
    }

    pub(super) fn after_group(&self, i: usize) -> usize {
        let Some(g) = self.tabs.get(i).and_then(|t| t.group.as_ref()) else {
            return i.saturating_add(1);
        };
        i + self.tabs[i..].iter().take_while(|t| t.belongs(g)).count()
    }

    pub(super) fn before_group(&self, i: usize) -> usize {
        let Some(g) = self.tabs.get(i).and_then(|t| t.group.as_ref()) else {
            return i;
        };
        i - self.tabs[..i]
            .iter()
            .rev()
            .take_while(|t| t.belongs(g))
            .count()
    }

    pub(super) fn enter_row(&mut self) {
        self.row.selected.clear();
        self.row.anchor = None;
        if self.tab().is_some_and(Tab::folded) {
            self.change_group(self.active, |g| g.folded = false);
        }
    }

    /// Keyboard cycling skips collapsed members. Explicit tab search still reveals them.
    pub(super) fn cycle_visible(&mut self, back: bool, now: Instant) {
        let n = self.tabs.len();
        let next = (1..n)
            .map(|step| (self.active + if back { n - step } else { step }) % n)
            .find(|&i| !self.tabs[i].folded());
        if let Some(i) = next {
            self.select_tab(i, now);
        }
    }

    pub(super) fn select_more(&mut self, i: usize, mods: Mods, now: Instant) -> bool {
        let Some(id) = self.tabs.get(i).map(|t| t.number) else {
            return false;
        };
        let mut selected = std::mem::take(&mut self.row.selected);
        let mut anchor = self.row.anchor;
        let mut front = i;
        if let Some(active) = self.tab().map(|t| t.number) {
            selected.insert(active);
            if mods.shift {
                let start = anchor
                    .and_then(|a| self.tabs.iter().position(|t| t.number == a))
                    .unwrap_or(self.active);
                anchor = Some(self.tabs[start].number);
                if !mods.primary() {
                    selected.clear();
                }
                selected.extend(
                    self.tabs[start.min(i)..=start.max(i)]
                        .iter()
                        .filter(|t| !t.folded())
                        .map(|t| t.number),
                );
            } else if mods.primary() {
                if selected.len() > 1 && selected.remove(&id) {
                    front = if active == id {
                        self.tabs
                            .iter()
                            .position(|t| selected.contains(&t.number))
                            .unwrap_or(i)
                    } else {
                        self.active
                    };
                } else {
                    selected.insert(id);
                }
                anchor = Some(self.tabs[front].number);
            } else if !selected.contains(&id) {
                selected.clear();
                anchor = None;
            }
        }
        self.select_tab(front, now);
        self.row.anchor = anchor;
        if selected.len() > 1 {
            self.row.selected = selected;
        }
        self.row_changed();
        front == i
    }

    pub(super) fn row_changed(&mut self) {
        self.user.slots = None;
        (self.dirty, self.toolbar_dirty) = (true, true);
    }

    pub(super) fn picked(&self, id: TabNumber) -> Selection {
        if self.row.selected.contains(&id) {
            self.row.selected.clone()
        } else {
            Selection::from([id])
        }
    }

    pub(super) fn members(&self, i: usize) -> Selection {
        let Some(g) = self.tabs.get(i).and_then(|t| t.group.as_ref()) else {
            return Selection::new();
        };
        self.tabs
            .iter()
            .filter(|t| t.belongs(g))
            .map(|t| t.number)
            .collect()
    }

    pub(super) fn change_group(&mut self, i: usize, change: impl FnOnce(&mut TabGroup)) {
        let Some(old) = self.tabs.get(i).and_then(|t| t.group.clone()) else {
            return;
        };
        let mut new = (*old).clone();
        change(&mut new);
        let new = Arc::new(new);
        self.house.update_closed_group(&old, &new);
        for t in &mut self.tabs {
            if t.belongs(&old) {
                t.group = Some(new.clone());
            }
        }
        self.row_changed();
    }

    pub(super) fn fold_group(&mut self, i: usize, now: Instant) {
        let Some(group) = self.tabs.get(i).and_then(|t| t.group.clone()) else {
            return;
        };
        if self.tab().is_some_and(|t| t.belongs(&group)) {
            let next = (self.after_group(i)..self.tabs.len())
                .chain((0..self.before_group(i)).rev())
                .find(|&j| !self.tabs[j].folded());
            if let Some(j) = next {
                self.select_tab(j, now);
            } else {
                self.open_tab("about:newtab", false, now);
            }
        }
        self.row.selected.clear();
        self.row.anchor = None;
        self.change_group(i, |g| g.folded = !g.folded);
    }

    // Insert at a group boundary so removing or moving a subset cannot split a heading.
    pub(super) fn regroup(&mut self, i: usize, target: Option<Arc<TabGroup>>) {
        let Some(id) = self.tabs.get(i).map(|t| t.number) else {
            return;
        };
        let ids = self.picked(id);
        let Some(first) = self.tabs.iter().position(|t| ids.contains(&t.number)) else {
            return;
        };
        let at = if let Some(g) = &target {
            self.tabs
                .iter()
                .rposition(|t| t.belongs(g))
                .map_or_else(|| self.before_group(first), |j| j + 1)
        } else {
            self.after_group(i)
        };
        let front = self.tab().map(|t| t.number);
        let gap = self.tabs[..at]
            .iter()
            .filter(|t| !ids.contains(&t.number))
            .count();
        let mut block = self.extract(&ids);
        for t in &mut block {
            t.pinned = false;
            t.group = target.clone();
        }
        self.put_block(gap, block, front);
        self.row.selected.clear();
        self.row.anchor = None;
        if self.tab().is_some_and(Tab::folded) {
            self.change_group(self.active, |g| g.folded = false);
        }
    }

    pub(super) fn extract(&mut self, ids: &Selection) -> Vec<Tab> {
        // Only whole groups keep their identity on a move.
        let left: HashSet<_> = self
            .tabs
            .iter()
            .filter(|t| !ids.contains(&t.number))
            .filter_map(|t| t.group.as_ref().map(Arc::as_ptr))
            .collect();
        let (mut block, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.tabs)
            .into_iter()
            .partition(|t| ids.contains(&t.number));
        self.tabs = rest;
        for t in &mut block {
            if t.group
                .as_ref()
                .is_some_and(|g| left.contains(&Arc::as_ptr(g)))
            {
                t.group = None;
            }
        }
        block
    }

    pub(super) fn put_block(&mut self, gap: usize, block: Vec<Tab>, front: Option<TabNumber>) {
        let at = gap.min(self.tabs.len());
        drop(self.tabs.splice(at..at, block));
        self.active = self
            .tabs
            .iter()
            .position(|t| Some(t.number) == front)
            .unwrap_or(at.min(self.tabs.len().saturating_sub(1)));
        self.settle_row();
        self.row_changed();
    }

    pub(super) fn name_group(&mut self, i: usize) {
        let Some(t) = self.tabs.get(i) else { return };
        let Some(g) = &t.group else { return };
        let mut edit = LineEdit::default();
        edit.set(&g.name);
        edit.select_all();
        self.row.naming = Some((t.number, edit));
        self.dirty = true;
    }

    pub(super) fn finish_name(&mut self, save: bool) {
        let Some((id, edit)) = self.row.naming.take() else {
            return;
        };
        if save {
            if let Some(i) = self.tabs.iter().position(|t| t.number == id) {
                self.change_group(i, |g| g.name = edit.text().trim().to_owned());
            }
        }
        self.dirty = true;
    }

    pub(super) fn group_name_key(&mut self, key: &Key, mods: Mods) -> bool {
        let Some((_, edit)) = &mut self.row.naming else {
            return false;
        };
        match key {
            Key::Enter | Key::Escape => self.finish_name(*key == Key::Enter),
            _ => {
                type_into(edit, key, mods);
                if edit.text().len() > GROUP_NAME {
                    let end = edit.text().floor_char_boundary(GROUP_NAME);
                    edit.replace(end..edit.text().len(), "", None);
                }
                self.dirty = true;
            }
        }
        true
    }

    pub(super) fn name_picture(&self) -> Option<Above> {
        let (_, edit) = self.row.naming.as_ref()?;
        let label = if self.store().german {
            "Gruppenname · Eingabe zum Speichern"
        } else {
            "Group name · Enter to save"
        };
        let mut line = edit.text().to_owned();
        line.insert(edit.caret(), '│');
        let (pixels, size) = self.toolbar.panel(&[label.into(), line], self.scale);
        Some(Above::new(
            (8, self.below_bars().y + (4.0 * self.scale).round() as i32),
            pixels,
            size.0,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::{house::What, Options};
    use crate::recover::{Saved, SavedTab, Wake};

    const SIZE: (u32, u32) = (1200, 600);

    fn window(lang: &str, count: usize) -> Browser {
        let tabs = (1..=count).map(|i| SavedTab {
            url: format!("http://127.0.0.1/{i}"),
            title: i.to_string(),
            wake: Wake::Asked,
            ..Default::default()
        });
        let options = Options {
            windows: true,
            saved: Saved::of(tabs, 0),
            languages: vec![lang.into()],
            ..Default::default()
        };
        Browser::new(options, SIZE, 1.0, Arc::new(|| {}))
    }

    fn titles(b: &Browser) -> Vec<String> {
        b.tabs.iter().map(Tab::title).collect()
    }

    fn point(b: &mut Browser, slot: usize) {
        let r = ui::place_of(Zone::Tab(slot), SIZE.0 as f32, b.ends, b.tab_row(), false);
        b.pointer_moved(r.x + 14.0, 15.0);
    }

    fn click(b: &mut Browser, slot: usize, mods: Mods) {
        point(b, slot);
        b.pointer_pressed(mods, Instant::now());
        b.pointer_released(mods.primary(), Instant::now());
    }

    fn choose(b: &mut Browser, slot: usize, label: &str) {
        point(b, slot);
        b.secondary(true, Mods::default(), Instant::now());
        b.secondary(false, Mods::default(), Instant::now());
        assert!(
            b.choose_menu(label, Instant::now()),
            "{label} {:?}",
            b.menu()
        );
    }

    fn shift() -> Mods {
        Mods {
            shift: true,
            ..Default::default()
        }
    }
    fn command() -> Mods {
        Mods {
            meta: cfg!(target_os = "macos"),
            ctrl: !cfg!(target_os = "macos"),
            ..Default::default()
        }
    }

    #[test]
    fn closed_member_follows_group_edits() {
        let mut b = window("en", 3);
        let group = Arc::new(TabGroup {
            name: "Old".into(),
            color: 2,
            folded: false,
        });
        b.tabs[1].group = Some(group.clone());
        b.tabs[2].group = Some(group);
        let closed = b.tabs.remove(2);
        b.keep_closed(2, closed);
        b.change_group(1, |g| g.name = "New".into());
        b.reopen_tab(Instant::now());
        assert_eq!(b.members(1).len(), 2);
        assert_eq!(b.tabs[2].group.as_ref().unwrap().name, "New");
    }

    #[test]
    fn named_group_moves_and_returns_folded() {
        for (lang, new, green, ungroup) in [
            ("en", "Add Tabs to New Group", "Green", "Ungroup"),
            (
                "de",
                "Tabs zu neuer Gruppe hinzufügen",
                "Grün",
                "Gruppierung aufheben",
            ),
        ] {
            let mut b = window(lang, 4);
            click(&mut b, 2, shift());
            choose(&mut b, 1, new);
            b.key(&Key::Text("Bücher".into()), Mods::default(), Instant::now());
            b.key(&Key::Enter, Mods::default(), Instant::now());
            choose(&mut b, 0, green);
            click(&mut b, 0, Mods::default());
            assert_eq!(b.visible_strip().titles, ["▶ Bücher", "4"]);
            point(&mut b, 0);
            b.pointer_pressed(Mods::default(), Instant::now());
            point(&mut b, 1);
            b.pointer_released(false, Instant::now());
            assert_eq!(titles(&b), ["4", "1", "2", "3"]);
            let saved = Saved::receive(&b.saved().to_bytes()[..]);
            let mut b = Browser::new(
                Options {
                    saved,
                    languages: vec![lang.into()],
                    ..Default::default()
                },
                SIZE,
                1.0,
                Arc::new(|| {}),
            );
            assert_eq!(b.visible_strip().titles, ["4", "▶ Bücher"]);
            b.key(
                &Key::Tab,
                Mods {
                    ctrl: true,
                    ..Mods::default()
                },
                Instant::now(),
            );
            assert_eq!(b.active, 0);
            assert_eq!(b.members(1).len(), 3);
            assert_eq!(b.tabs[1].group.as_ref().unwrap().color, 4);
            click(&mut b, 1, Mods::default());
            assert_eq!(b.visible_strip().titles, ["4", "▼ Bücher", "1", "2", "3"]);
            choose(&mut b, 1, ungroup);
            assert_eq!(b.visible_strip().titles, ["4", "1", "2", "3"]);
        }
    }

    #[test]
    fn equal_labels_stay_separate_and_a_member_can_leave() {
        let mut b = window("en", 3);
        choose(&mut b, 0, "Add Tab to New Group");
        b.key(&Key::Enter, Mods::default(), Instant::now());
        choose(&mut b, 2, "Add Tab to New Group");
        b.key(&Key::Enter, Mods::default(), Instant::now());
        let saved = Saved::receive(&b.saved().to_bytes()[..]);
        let groups: Vec<_> = saved.tabs.iter().filter_map(|t| t.group.as_ref()).collect();
        assert_eq!(groups.len(), 2);
        assert!(!Arc::ptr_eq(groups[0], groups[1]));
        assert_eq!(saved, b.saved());
        let mut joined = saved.clone();
        joined.tabs[1].group = Some(Arc::clone(groups[0]));
        assert_ne!(saved, joined);
        choose(&mut b, 4, "Add to New Group");
        assert_eq!(b.members(0).len(), 2);
        choose(&mut b, 2, "Remove from Group");
        assert_eq!(b.members(0).len(), 1);
        assert!(b.tabs[1].group.is_none());
    }

    #[test]
    fn selected_tabs_can_be_torn_off_together() {
        for (lang, label) in [
            ("de", "Tabs in neues Fenster verschieben"),
            ("en", "Move Tabs to New Window"),
        ] {
            let mut b = window(lang, 4);
            click(&mut b, 2, command());
            choose(&mut b, 0, label);
            let wish = b.take_wish().unwrap();
            let other = b.house.open(wish, SIZE, 1.0);
            assert_eq!(titles(&b), ["2", "4"]);
            assert_eq!(titles(&other), ["1", "3"]);
            assert_eq!(other.active, 1);
        }
    }

    #[test]
    fn sparse_selection_crosses_windows_in_strip_order() {
        let mut b = window("en", 6);
        let mut other = Browser::in_house(b.house.clone(), What::Nothing, SIZE, 1.0);
        other.tabs.push(Tab::default());
        click(&mut b, 1, Mods::default());
        click(&mut b, 5, command());
        click(&mut b, 3, command());
        click(&mut b, 2, command());
        click(&mut b, 2, command());
        point(&mut b, 3);
        b.pointer_pressed(Mods::default(), Instant::now());
        b.pointer_moved(40.0, 180.0);
        b.pointer_released(false, Instant::now());
        let thrown = b.take_thrown().unwrap();
        assert!(b.hand_tab(&thrown, &mut other, Some(12.0), Instant::now()));
        assert_eq!(titles(&b), ["1", "3", "5"]);
        assert_eq!(titles(&other), ["2", "4", "6", ""]);
        assert_eq!(other.active, 1);
        assert_eq!(other.row.selected.len(), 3);
    }

    #[test]
    fn shift_uses_original_anchor_and_plain_click_releases_the_block() {
        let mut b = window("de", 6);
        click(&mut b, 1, Mods::default());
        click(&mut b, 4, shift());
        click(&mut b, 3, shift());
        assert_eq!(b.row.selected.len(), 3);
        point(&mut b, 2);
        b.pointer_pressed(Mods::default(), Instant::now());
        point(&mut b, 5);
        b.pointer_released(false, Instant::now());
        assert_eq!(titles(&b), ["1", "5", "6", "2", "3", "4"]);
        assert_eq!(b.active, 4);
        click(&mut b, 3, Mods::default());
        assert!(b.row.selected.is_empty());
    }
}
