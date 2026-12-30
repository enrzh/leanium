//! What the user does with tabs beside opening them: he opens closed ones again, also those of
//! the last window, and moves them. And the list of tabs in the profile, which is there after
//! an end that nobody wanted.
//!
//! The list is written whenever the tabs have changed. A mark beside it says that a browser
//! runs; it goes when that ends as it should. Whoever finds the mark comes after a power cut or
//! something like it, and gets the tabs back; else they come back if the user wants that in the
//! settings, or when he asks for closed tabs. List, mark and closed tabs are of all windows
//! together, see `house`.

use std::rc::Rc;
use std::time::{Duration, Instant};

use super::groups::Selection;
use super::house::{What, Wish};
use super::leave::Quit;
use super::access::TabNumber;
use super::{Above, Browser, Tab};
use crate::input::{Key, Mods};
use crate::page::Inbox;
use crate::placement::Placement;
use crate::recover::SavedWindow;
use crate::ui;

/// Time between two looks at whether the tabs have changed.
const LOOK: Duration = Duration::from_secs(2);
/// A tab goes with the pointer once that has moved so far.
const LOOSE: f32 = 10.0;
/// So far above or below the row it leaves that.
const PULLED: f32 = 40.0;

/// The tab that the user has hold of.
struct Held {
    ids: Selection,
    header: bool,
    single_on_release: bool,
    tab: TabNumber,
    /// Where he took it.
    from: f32,
    /// It goes with the pointer.
    loose: bool,
    /// It has left the row: where he lets go, it goes to another window.
    out: bool,
}

/// A tab that goes to another window: whoever has the windows finds out which one is there, and
/// calls [`Browser::hand_tab`] or [`Browser::part_with`].
pub struct Thrown {
    ids: Selection,
    tab: TabNumber,
    /// Where, in CSS px of this window; it may be outside of it. `None`: to the next window.
    pub at: Option<(f32, f32)>,
}

/// Tabs that were closed at once.
pub(super) struct Closed {
    /// Where the first one was.
    pub at: usize,
    /// The one in front.
    pub active: usize,
    pub tabs: Vec<Tab>,
    /// They were a window, which was here.
    pub window: bool,
    pub place: Option<[f64; 4]>,
}

#[derive(Default)]
pub(super) struct State {
    pub(super) selected: Selection,
    pub(super) anchor: Option<TabNumber>,
    pub(super) naming: Option<(TabNumber, crate::urlbar::LineEdit)>,
    held: Option<Held>,
    thrown: Option<Thrown>,
    /// When the tabs were looked at, and when that is due again.
    looked: Option<Instant>,
    look_at: Option<Instant>,
    /// Where the window is.
    place: Option<[f64; 4]>,
    /// The user wants another window.
    wish: Option<Wish>,
}

impl State {
    /// When to look at the tabs again although nothing happens.
    pub(super) fn wake_at(&self) -> Option<Instant> {
        self.look_at
    }

    /// The user has hold of a tab.
    pub(super) fn is_held(&self) -> bool {
        self.held.is_some()
    }

    /// And it has left the row.
    pub(super) fn is_out(&self) -> bool {
        self.held.as_ref().is_some_and(|h| h.out)
    }
}

/// What is kept of a tab that is closed; nothing if it had nothing.
pub(super) fn laid_down(mut tab: Tab) -> Option<Tab> {
    tab.save_scroll();
    let saved = tab.save();
    if saved.url.is_empty() || saved.url.starts_with("about:") {
        return None;
    }
    // What is on its way has no place in the history yet.
    let history = tab.loading.is_none().then(|| std::mem::take(&mut tab.history)).filter(|h| !h.is_empty());
    let mut asleep = Tab::asleep(saved);
    if let Some(history) = history {
        asleep.history = history;
    }
    Some(asleep)
}

impl Tab {
    /// What its pages say goes to this window from now on.
    fn tell(&self, inbox: &Inbox) {
        let pages = self.shown.iter().map(|s| &s.page).chain(self.loading.iter().map(|l| &l.page));
        pages.for_each(|p| p.send_to(inbox));
    }

    /// Another tab with the same page, which is loaded once it is seen, and the same history.
    /// `None` if there is nothing to load. A page that came of a form asks the user first.
    pub(super) fn copied(&self) -> Option<Tab> {
        let saved = self.save();
        if saved.url.is_empty() {
            return None;
        }
        // What is on its way has no place in the history yet.
        let mut history = self.loading.is_none().then(|| self.history.clone()).filter(|h| !h.is_empty());
        if let Some(e) = history.as_mut().and_then(|h| h.current_mut()) {
            e.scroll = saved.scroll;
        }
        let mut copy = Tab::asleep(saved);
        copy.pinned = false;
        if let Some(history) = history {
            copy.history = history;
        }
        Some(copy)
    }
}

impl Browser {
    /// Opens the page of a tab once more, beside it and in front.
    pub(super) fn duplicate_tab(&mut self, index: usize, now: Instant) {
        let Some(copy) = self.tabs.get(index).and_then(Tab::copied) else { return };
        let at = (index + 1).max(self.tab_row().pinned);
        self.leave_tab(now);
        self.active = at;
        self.tabs.insert(at, copy);
        self.enter_tab(now);
        self.toolbar_dirty = true;
    }

    // ----- closed tabs -----

    /// Keeps a tab that is closed.
    pub(super) fn keep_closed(&mut self, at: usize, tab: Tab) {
        if let Some(tab) = laid_down(tab) {
            self.house.keep_closed(Closed { at, active: 0, tabs: vec![tab], window: false, place: None });
        }
    }

    /// Opens again what was closed last, in any of the windows: a tab here, a window as one.
    pub fn reopen_tab(&mut self, now: Instant) {
        let Some(last) = self.house.last_closed() else {
            return self.tell("There is no closed tab".into());
        };
        if last.window && self.options.windows && self.house.has_room() {
            self.row.wish = Some(Wish::reopen(last, self.is_private()));
            return;
        }
        self.leave_tab(now);
        // An empty window has nothing that anyone would miss.
        let blank = matches!(self.tabs.as_slice(), [t] if !t.pinned && t.url() == "about:newtab");
        if blank && !self.loading() {
            self.tabs.clear();
        }
        let mut at = last.at.min(self.tabs.len());
        // A group may have moved while its member was closed.
        let original = last.tabs.first().and_then(|t| t.group.as_ref());
        if let Some(first) = original.and_then(|g| self.tabs.iter().position(|t| t.belongs(g))) {
            at = at.clamp(first, self.after_group(first));
        } else {
            at = self.before_group(at);
        }
        self.active = at + last.active.min(last.tabs.len().saturating_sub(1));
        drop(self.tabs.splice(at..at, last.tabs));
        self.settle_row();
        self.enter_tab(now);
        self.toolbar_dirty = true;
    }

    pub(super) fn forget_closed(&mut self) {
        self.house.forget_closed();
    }

    // ----- windows -----

    /// The user wants another window. `None` if whoever has this one can open no other.
    pub(super) fn want_window(&mut self, private: bool) -> Option<bool> {
        self.ask_window(Wish::fresh(private)).then_some(true)
    }

    /// The same with something in it. False if there is no way.
    pub(super) fn ask_window(&mut self, wish: Wish) -> bool {
        if !self.options.windows {
            return false;
        }
        if self.house.has_room() {
            self.row.wish = Some(wish);
        } else {
            self.tell("There are too many windows".into());
        }
        true
    }

    /// The window that the user wants beside this one, to be opened with `House::open`.
    pub fn take_wish(&mut self) -> Option<Wish> {
        self.row.wish.take()
    }

    /// Where the window is, for the list.
    pub fn set_place(&mut self, place: Placement) {
        self.row.place = Some(place.into());
    }

    /// What a new window shows.
    pub(super) fn furnish(&mut self, what: What, now: Instant) {
        match what {
            What::Nothing => {}
            What::Fresh => {
                // What the user begins with would be the first to know of a private window.
                let start = self.start_page().filter(|_| !self.is_private());
                self.open_tab(start.as_deref().unwrap_or("about:newtab"), false, now);
            }
            What::Go(to) => {
                self.tabs.push(Tab::default());
                self.enter_tab(now);
                self.load(0, *to, super::Kind::New, now);
            }
            What::Tabs(mut tabs, active) => {
                self.active = active.min(tabs.len().saturating_sub(1));
                // They may come from another window.
                for t in &mut tabs {
                    t.tell(&self.inbox);
                    self.unpack(t);
                }
                self.tabs = tabs;
                self.settle_row();
                self.enter_tab(now);
            }
        }
    }

    /// The window is closed. Returns whether everything ends with it.
    pub(super) fn leave_house(&mut self) -> bool {
        let saved = self.saved_window();
        let (mut tabs, mut active) = (Vec::new(), 0);
        for (i, tab) in std::mem::take(&mut self.tabs).into_iter().enumerate() {
            if i <= self.active {
                active = tabs.len();
            }
            tabs.extend(laid_down(tab));
        }
        let closed = Closed { at: 0, active: active.min(tabs.len().saturating_sub(1)), tabs, window: true, place: self.row.place };
        self.active = 0;
        self.house.leave(self.window, saved, closed)
    }

    // ----- the pointer -----

    pub(super) fn press_tab(&mut self, i: usize, mods: Mods, now: Instant) {
        if !self.select_more(i, mods, now) { return; }
        let Some(tab) = self.tab().map(|t| t.number) else { return };
        self.row.held = Some(Held {
            tab,
            ids: self.picked(tab),
            header: false,
            single_on_release: !mods.primary() && !mods.shift,
            from: self.pointer.0,
            loose: false,
            out: false,
        });
    }

    pub(super) fn hold_group(&mut self, i: usize) {
        let Some(t) = self.tabs.get(i) else { return };
        self.row.held = Some(Held {
            tab: t.number,
            ids: self.members(i),
            header: true,
            single_on_release: false,
            from: self.pointer.0,
            loose: false,
            out: false,
        });
    }

    pub(super) fn let_go_of_tab(&mut self, now: Instant) {
        let Some(held) = self.row.held.take() else { return };
        if held.out {
            self.row.thrown = Some(Thrown {
                tab: held.tab,
                ids: held.ids,
                at: Some(self.pointer),
            });
            self.dirty = true;
        } else if !held.loose {
            if held.header {
                if let Some(i) = self.tabs.iter().position(|t| t.number == held.tab) {
                    self.fold_group(i, now);
                }
            } else if held.single_on_release {
                self.row.selected.clear();
                self.row.anchor = None;
                self.row_changed();
            }
        }
    }

    /// Escape has a tab stay that was about to leave. Returns whether the key was for that.
    pub(super) fn tab_key(&mut self, key: &Key) -> bool {
        let stays = *key == Key::Escape && self.row.held.as_ref().is_some_and(|h| h.loose);
        if stays {
            self.row.held = None;
            self.dirty = true;
        }
        stays
    }

    /// The name of the tab that has left the row, at the pointer.
    pub(super) fn tab_picture(&self) -> Option<Above> {
        if self.row.naming.is_some() {
            return self.name_picture();
        }
        let held = self.row.held.as_ref().filter(|h| h.out)?;
        let title = super::menu::brief(&self.tabs.iter().find(|t| t.number == held.tab)?.title());
        let title = if held.ids.len() > 1 {
            format!("{} Tabs · {title}", held.ids.len())
        } else {
            title
        };
        let (pixels, size) = self.toolbar.panel(&[title], self.scale);
        let px = |v: f32| (v * self.scale).round() as i32;
        Some(Above::new((px(self.pointer.0 + 12.0), px(self.pointer.1 + 12.0)), pixels, size.0))
    }

    /// The pointer has moved; true if a tab goes with it.
    pub(super) fn carry_tab(&mut self) -> bool {
        let (x, y) = self.pointer;
        let front = self.tab().map(|t| t.number);
        // Where there is only one window, tabs stay in their row.
        let leaves = self.options.windows && !(-PULLED..ui::TABS + PULLED).contains(&y);
        // Another tab may have come to the front meanwhile.
        if self
            .row
            .held
            .as_ref()
            .is_some_and(|h| !h.header && Some(h.tab) != front)
        {
            self.row.held = None;
            self.dirty = true;
        }
        let Some(held) = &mut self.row.held else { return false };
        held.loose |= leaves || (x - held.from).abs() > LOOSE;
        if !held.loose {
            return false;
        }
        self.dirty |= held.out || leaves;
        held.out = leaves;
        if leaves {
            return true;
        }
        let slot = ui::tab_at(
            self.size.0 as f32 / self.scale,
            self.ends,
            self.tab_row(),
            x,
        );
        let Some((to, _)) = self.slots().nth(slot) else {
            return true;
        };
        let Some(held) = self.row.held.take() else {
            return true;
        };
        self.move_block(held.tab, &held.ids, to);
        self.row.held = Some(held);
        true
    }

    /// Moves the active selection in strip order, keeping pinned tabs first.
    pub fn move_tab(&mut self, to: usize) {
        if let Some(id) = self.tab().map(|t| t.number) {
            self.move_block(id, &self.picked(id), to);
        }
    }

    fn move_block(&mut self, id: TabNumber, ids: &Selection, to: usize) {
        let Some(target) = self.tabs.get(to) else {
            return;
        };
        if ids.contains(&target.number) {
            return;
        }
        let Some(from) = self.tabs.iter().position(|t| t.number == id) else {
            return;
        };
        let front = self.tab().map(|t| t.number);
        let same = target
            .group
            .as_ref()
            .filter(|g| {
                self.tabs
                    .iter()
                    .filter(|t| ids.contains(&t.number))
                    .all(|t| t.belongs(g))
            })
            .cloned();
        let gap = if same.is_some() {
            to + usize::from(from < to)
        } else if from < to {
            self.after_group(to)
        } else {
            self.before_group(to)
        };
        let gap = self.tabs[..gap]
            .iter()
            .filter(|t| !ids.contains(&t.number))
            .count();
        let mut block = self.extract(ids);
        if let Some(g) = same {
            for t in &mut block {
                t.group = Some(g.clone());
            }
        }
        self.put_block(gap, block, front);
    }

    // ----- pinned tabs -----

    /// How many tabs there are, and how many of them are pinned.
    pub(super) fn tab_row(&self) -> ui::TabRow {
        ui::TabRow {
            tabs: self.slots().count(),
            pinned: self.tabs.iter().take_while(|t| t.pinned).count(),
        }
    }

    /// Pins a tab, or no more. It goes to the others of its kind.
    pub(super) fn pin_tab(&mut self, index: usize) {
        if let Some(t) = self.tabs.get_mut(index) {
            t.pinned = !t.pinned;
            t.group = None;
            self.settle_row();
            self.toolbar_dirty = true;
        }
    }

    /// Puts pinned tabs in front of the others. The one in front stays that.
    pub(super) fn settle_row(&mut self) {
        self.user.slots = None;
        let front = self.tab().map(|t| t.number);
        // Those of a kind stay in their order.
        self.tabs.sort_by_key(|t| !t.pinned);
        self.active = self.tabs.iter().position(|t| Some(t.number) == front).unwrap_or(self.active);
    }

    // ----- from window to window -----

    /// A tab that goes to another window.
    pub fn take_thrown(&mut self) -> Option<Thrown> {
        self.row.thrown.take()
    }

    pub(super) fn throw_tab(&mut self, tab: TabNumber) {
        self.row.thrown = Some(Thrown {
            tab,
            ids: self.picked(tab),
            at: None,
        });
    }

    /// Whether another window may get tabs of this one: a private one never gives any to an
    /// ordinary one, or the other way round.
    pub fn may_give_to(&self, other: &Browser) -> bool {
        self.window != other.window && Rc::ptr_eq(&self.house, &other.house)
    }

    /// Hand off each page once without waking intermediate tabs.
    fn give_block(&mut self, thrown: &Thrown, now: Instant) -> Option<(Vec<Tab>, usize)> {
        let ids = &thrown.ids;
        if !self.tabs.iter().any(|t| t.number == thrown.tab) {
            return None;
        }
        self.close_menu();
        let front = self.tab().map(|t| t.number);
        let leaves = front.is_some_and(|id| ids.contains(&id));
        let next = self
            .tabs
            .iter()
            .take(self.active)
            .filter(|t| !ids.contains(&t.number))
            .count();
        for i in 0..self.tabs.len() {
            if ids.contains(&self.tabs[i].number) {
                self.pack(i);
            }
        }
        if leaves {
            self.leave_tab(now);
        }
        let moved = self.tabs.iter().filter(|t| ids.contains(&t.number)).flat_map(Tab::pages).collect();
        for tab in &mut self.tabs {
            tab.contact.disconnect(&moved);
        }
        let mut block = self.extract(ids);
        self.active = next.min(self.tabs.len().saturating_sub(1));
        self.row.selected.clear();
        self.row.anchor = None;
        if leaves && !self.tabs.is_empty() {
            self.enter_tab(now);
        }
        for t in &mut block {
            (t.leaving, t.agreed) = (None, false);
            t.tell(&Inbox::default());
        }
        self.row_changed();
        let active = block
            .iter()
            .position(|t| Some(t.number) == front)
            .or_else(|| block.iter().position(|t| t.number == thrown.tab))
            .unwrap_or_default();
        Some((block, active))
    }

    /// Puts a tab into the row of another window, at `x` (CSS px there) or at the end. With its
    /// last tab this window ends. Returns false if that may not be.
    pub fn hand_tab(&mut self, thrown: &Thrown, to: &mut Browser, x: Option<f32>, now: Instant) -> bool {
        if !self.may_give_to(to) {
            self.tell("Tabs stay in windows of their own kind, private or not".into());
            return false;
        }
        let Some((mut block, active)) = self.give_block(thrown, now) else {
            return false;
        };
        if self.tabs.is_empty() {
            self.quit = Quit::Now;
        }
        let row = to.tab_row();
        let slot = x.map_or(row.tabs, |x| {
            ui::gap_at(to.size.0 as f32 / to.scale, to.ends, row, x)
        });
        let at = to
            .slots()
            .nth(slot)
            .map_or(to.tabs.len(), |(i, _)| to.before_group(i));
        to.close_menu();
        let folded = block.get(active).is_some_and(Tab::folded) && !to.tabs.is_empty();
        let front = if folded {
            to.tab().map(|t| t.number)
        } else {
            to.leave_tab(now);
            block.get(active).map(|t| t.number)
        };
        for t in &mut block {
            t.tell(&to.inbox);
            to.unpack(t);
        }
        to.put_block(at, block, front);
        if !folded {
            to.enter_tab(now);
            if thrown.ids.len() > 1 {
                to.row.selected = thrown.ids.clone();
            }
        }
        true
    }

    /// Takes a tab that a part of this window has opened, see `panes`.
    pub(super) fn take_tab_of(&mut self, from: &mut Browser, tab: TabNumber, now: Instant) {
        let was_front = from.tab().is_some_and(|t| t.number == tab);
        let thrown = Thrown {
            tab,
            ids: Selection::from([tab]),
            at: None,
        };
        let Some((mut block, _)) = from.give_block(&thrown, now) else {
            return;
        };
        let Some(mut tab) = block.pop() else { return };
        self.close_menu();
        tab.tell(&self.inbox);
        self.unpack(&mut tab);
        if was_front {
            self.leave_tab(now);
            self.active = self.tabs.len();
        }
        self.tabs.push(tab);
        self.settle_row();
        if was_front {
            self.enter_tab(now);
        }
        (self.dirty, self.toolbar_dirty) = (true, true);
    }

    /// A window for a tab that was let go of where there is none. `None` if it is the only one
    /// here, which has a window already.
    pub fn part_with(&mut self, thrown: &Thrown, place: Option<Placement>, now: Instant) -> Option<Wish> {
        if self.tabs.iter().all(|t| thrown.ids.contains(&t.number)) || !self.options.windows {
            return None;
        }
        if !self.house.has_room() {
            self.tell("There are too many windows".into());
            return None;
        }
        let (tabs, active) = self.give_block(thrown, now)?;
        let wish = Wish::of(self.is_private(), What::Tabs(tabs, active));
        Some(match place {
            Some(place) => wish.at(place),
            None => wish,
        })
    }

    /// There is no window for this after all, so what it was to show comes here.
    pub fn take_back(&mut self, wish: Wish, now: Instant) {
        match wish.what {
            What::Tabs(tabs, active) if !tabs.is_empty() => {
                self.close_menu();
                self.leave_tab(now);
                self.active = self.tabs.len() + active.min(tabs.len() - 1);
                for mut tab in tabs {
                    tab.tell(&self.inbox);
                    self.unpack(&mut tab);
                    self.tabs.push(tab);
                }
                self.settle_row();
                self.enter_tab(now);
            }
            What::Go(to) => {
                self.leave_tab(now);
                self.active = self.tabs.len();
                self.tabs.push(Tab::default());
                self.enter_tab(now);
                self.load(self.active, *to, super::Kind::New, now);
            }
            _ => {}
        }
        self.tell("Another window could not be opened".into());
        (self.dirty, self.toolbar_dirty) = (true, true);
    }

    /// The same from the menu.
    pub(super) fn tab_to_window(&mut self, tab: TabNumber, now: Instant) {
        if let Some(wish) = self.part_with(
            &Thrown {
                tab,
                ids: self.picked(tab),
                at: None,
            },
            None,
            now,
        ) {
            self.row.wish = Some(wish);
        }
    }

    // ----- the end -----

    /// Whether the end of the window has to wait, as it would take files that are arriving with
    /// it: if it is the last one, or with it `all` are closed. The user is told, and may do it again.
    pub(super) fn holds_files(&mut self, all: bool, now: Instant) -> bool {
        let files = self.downloads.running();
        if files == 0 || (!all && self.house.count() > 1) || !self.house.warns(now) {
            return false;
        }
        self.leave_fullscreen();
        self.listing = true;
        (self.dirty, self.toolbar_dirty) = (true, true);
        let what = if files == 1 { "A file is".to_owned() } else { format!("{files} files are") };
        self.tell(format!("{what} still arriving. Close again to give up"));
        true
    }

    // ----- the list in the profile -----

    /// Writes the list of tabs if it has changed.
    pub(super) fn keep_session(&mut self, now: Instant) {
        if self.tabs.is_empty() || !self.house.keeps_session() {
            return;
        }
        if let Some(at) = self.row.looked.map(|t| t + LOOK).filter(|at| now < *at) {
            // What has changed by now is not left to chance.
            self.row.look_at = Some(at);
            return;
        }
        self.row.looked = Some(now);
        self.row.look_at = self.house.keep_session(self.window, self.saved_window(), now);
    }

    pub(super) fn saved_window(&self) -> SavedWindow {
        let saved = self.saved();
        SavedWindow { tabs: saved.tabs, active: saved.active, place: self.row.place }
    }
}
