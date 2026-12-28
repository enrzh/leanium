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

use super::house::{What, Wish};
use super::leave::Quit;
use super::access::TabNumber;
use super::{Above, Browser, Tab};
use crate::input::Key;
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
        let at = last.at.min(self.tabs.len());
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

    /// The button went down on the tab in front.
    pub(super) fn hold_tab(&mut self) {
        let Some(tab) = self.tab().map(|t| t.number) else { return };
        self.row.held = Some(Held { tab, from: self.pointer.0, loose: false, out: false });
    }

    /// The button went up.
    pub(super) fn let_go_of_tab(&mut self) {
        let Some(held) = self.row.held.take() else { return };
        if held.out {
            self.row.thrown = Some(Thrown { tab: held.tab, at: Some(self.pointer) });
            self.dirty = true;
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
        let held = self.row.held.as_ref().filter(|h| h.out)?;
        let title = super::menu::brief(&self.tabs.iter().find(|t| t.number == held.tab)?.title());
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
        if self.row.held.as_ref().is_some_and(|h| Some(h.tab) != front) {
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
        let to = ui::tab_at(self.size.0 as f32 / self.scale, self.ends, self.tab_row(), x);
        self.move_tab(to);
        true
    }

    /// Puts the tab in front at another place in the row. Pinned ones stay among themselves.
    pub fn move_tab(&mut self, to: usize) {
        let pinned = self.tab_row().pinned;
        let to = if self.tab().is_some_and(|t| t.pinned) { to.min(pinned.saturating_sub(1)) } else { to.max(pinned) };
        if to == self.active || to >= self.tabs.len() || self.active >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(self.active);
        self.tabs.insert(to, tab);
        self.active = to;
        (self.dirty, self.toolbar_dirty) = (true, true);
    }

    // ----- pinned tabs -----

    /// How many tabs there are, and how many of them are pinned.
    pub(super) fn tab_row(&self) -> ui::TabRow {
        ui::TabRow { tabs: self.tabs.len(), pinned: self.tabs.iter().take_while(|t| t.pinned).count() }
    }

    /// Pins a tab, or no more. It goes to the others of its kind.
    pub(super) fn pin_tab(&mut self, index: usize) {
        if let Some(t) = self.tabs.get_mut(index) {
            t.pinned = !t.pinned;
            self.settle_row();
            self.toolbar_dirty = true;
        }
    }

    /// Puts pinned tabs in front of the others. The one in front stays that.
    fn settle_row(&mut self) {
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
        self.row.thrown = Some(Thrown { tab, at: None });
    }

    /// Whether another window may get tabs of this one: a private one never gives any to an
    /// ordinary one, or the other way round.
    pub fn may_give_to(&self, other: &Browser) -> bool {
        self.window != other.window && Rc::ptr_eq(&self.house, &other.house)
    }

    /// Takes a tab out of the window with all that it has. Its pages go on.
    fn give_away(&mut self, tab: TabNumber, now: Instant) -> Option<Tab> {
        let index = self.tabs.iter().position(|t| t.number == tab)?;
        self.close_menu();
        self.pack(index);
        let was_front = index == self.active;
        if was_front {
            self.leave_tab(now);
        }
        let mut tab = self.tabs.remove(index);
        (tab.leaving, tab.agreed) = (None, false);
        // Nothing is lost on the way.
        tab.tell(&Inbox::default());
        if index < self.active {
            self.active -= 1;
        }
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        if was_front && !self.tabs.is_empty() {
            self.enter_tab(now);
        }
        (self.dirty, self.toolbar_dirty) = (true, true);
        Some(tab)
    }

    /// Puts a tab into the row of another window, at `x` (CSS px there) or at the end. With its
    /// last tab this window ends. Returns false if that may not be.
    pub fn hand_tab(&mut self, thrown: &Thrown, to: &mut Browser, x: Option<f32>, now: Instant) -> bool {
        if !self.may_give_to(to) {
            self.tell("Tabs stay in windows of their own kind, private or not".into());
            return false;
        }
        let Some(mut tab) = self.give_away(thrown.tab, now) else { return false };
        if self.tabs.is_empty() {
            self.quit = Quit::Now;
        }
        let row = to.tab_row();
        let at = x.map_or(row.tabs, |x| ui::gap_at(to.size.0 as f32 / to.scale, to.ends, row, x));
        to.close_menu();
        to.leave_tab(now);
        tab.tell(&to.inbox);
        to.unpack(&mut tab);
        to.active = at.min(to.tabs.len());
        to.tabs.insert(to.active, tab);
        to.settle_row();
        to.enter_tab(now);
        (to.dirty, to.toolbar_dirty) = (true, true);
        true
    }

    /// Takes a tab that a part of this window has opened, see `panes`.
    pub(super) fn take_tab_of(&mut self, from: &mut Browser, tab: TabNumber, now: Instant) {
        let was_front = from.tab().is_some_and(|t| t.number == tab);
        let Some(mut tab) = from.give_away(tab, now) else { return };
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
        if self.tabs.len() < 2 || !self.options.windows {
            return None;
        }
        if !self.house.has_room() {
            self.tell("There are too many windows".into());
            return None;
        }
        let tab = self.give_away(thrown.tab, now)?;
        let wish = Wish::of(self.is_private(), What::Tabs(vec![tab], 0));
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
        if let Some(wish) = self.part_with(&Thrown { tab, at: None }, None, now) {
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
