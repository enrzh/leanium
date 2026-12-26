//! What the user does with tabs beside opening them: he opens closed ones again, also those of
//! the last window, and moves them. And the list of tabs in the profile, which is there after
//! an end that nobody wanted.
//!
//! The list is written whenever the tabs have changed. A mark beside it says that a browser
//! runs; it goes when that ends as it should. Whoever finds the mark comes after a power cut or
//! something like it, and gets the tabs back; else they come back if the user wants that in the
//! settings, or when he asks for closed tabs. List, mark and closed tabs are of all windows
//! together, see `house`.

use std::time::{Duration, Instant};

use super::house::{What, Wish};
use super::{Browser, Tab};
use crate::placement::Placement;
use crate::recover::SavedWindow;
use crate::ui;

/// Time between two looks at whether the tabs have changed.
const LOOK: Duration = Duration::from_secs(2);
/// A tab goes with the pointer once that has moved so far.
const LOOSE: f32 = 10.0;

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
    /// Where a tab was taken hold of, and whether it goes with the pointer.
    held: Option<(f32, bool)>,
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
}

/// What is kept of a tab that is closed; nothing if it had nothing.
fn laid_down(mut tab: Tab) -> Option<Tab> {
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
        self.leave_tab(now);
        self.active = index + 1;
        self.tabs.insert(index + 1, copy);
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
        if self.tabs.len() == 1 && self.url() == "about:newtab" && !self.loading() {
            self.tabs.clear();
        }
        let at = last.at.min(self.tabs.len());
        self.active = at + last.active.min(last.tabs.len().saturating_sub(1));
        drop(self.tabs.splice(at..at, last.tabs));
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
            What::Tabs(tabs, active) => {
                self.active = active.min(tabs.len().saturating_sub(1));
                self.tabs = tabs;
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
        self.row.held = Some((self.pointer.0, false));
    }

    pub(super) fn let_go_of_tab(&mut self) {
        self.row.held = None;
    }

    /// The pointer has moved; true if a tab goes with it.
    pub(super) fn carry_tab(&mut self) -> bool {
        let Some((from, loose)) = &mut self.row.held else { return false };
        let x = self.pointer.0;
        *loose |= (x - *from).abs() > LOOSE;
        if !*loose {
            return false;
        }
        let to = ui::tab_at(self.size.0 as f32 / self.scale, self.ends, self.tabs.len(), x);
        self.move_tab(to);
        true
    }

    /// Puts the tab in front at another place in the row.
    pub fn move_tab(&mut self, to: usize) {
        if to == self.active || to >= self.tabs.len() || self.active >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(self.active);
        self.tabs.insert(to, tab);
        self.active = to;
        (self.dirty, self.toolbar_dirty) = (true, true);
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
