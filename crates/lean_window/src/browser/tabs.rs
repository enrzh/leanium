//! What the user does with tabs beside opening them: he opens closed ones again, also those of
//! the last window, and moves them. And the list of tabs in the profile, which is there after
//! an end that nobody wanted.
//!
//! The list is written whenever the tabs have changed. A mark beside it says that a browser
//! runs; it goes when that ends as it should. Whoever finds the mark comes after a power cut or
//! something like it, and gets the tabs back; else they come back if the user wants that in the
//! settings, or when he asks for closed tabs.

use std::time::{Duration, Instant};

use lean_net::{Profile, ProfileMode};

use super::{Browser, Tab};
use crate::recover::Saved;
use crate::settings::Store;
use crate::ui;

/// Times that tabs were closed, to be undone one by one.
const MOST: usize = 25;
/// Time between two looks at whether the tabs have changed.
const LOOK: Duration = Duration::from_secs(2);
/// The name of the mark.
const RUNS: &str = "running";
/// A tab goes with the pointer once that has moved so far.
const LOOSE: f32 = 10.0;
/// So long the user has to close the window again although files are arriving.
const SURE: Duration = Duration::from_secs(10);

/// Tabs that were closed at once.
struct Closed {
    /// Where the first one was.
    at: usize,
    /// The one in front.
    active: usize,
    tabs: Vec<Tab>,
}

#[derive(Default)]
pub(super) struct State {
    closed: Vec<Closed>,
    /// Where a tab was taken hold of, and whether it goes with the pointer.
    held: Option<(f32, bool)>,
    /// The user knows that files are arriving.
    warned: Option<Instant>,
    /// The mark is ours.
    runs: bool,
    /// When the tabs were looked at, and when that is due again.
    looked: Option<Instant>,
    look_at: Option<Instant>,
    /// The list of tabs as it was written last.
    session: Vec<u8>,
}

impl State {
    /// The tabs of the last window go into `saved` if they are to be there at once.
    pub(super) fn begin(store: &Store, profile: &Profile, saved: &mut Saved) -> State {
        let mut state = State::default();
        // Another window has the profile, and those are its tabs.
        if profile.mode() != ProfileMode::ReadWrite {
            return state;
        }
        let cut_off = profile.read_own(RUNS, 16).is_some();
        state.runs = profile.write_own(RUNS, b"1").is_ok();
        if !saved.tabs.is_empty() {
            return state;
        }
        let Some(last) = store.session(profile).filter(|s| s.tabs.iter().any(|t| t.url != "about:newtab")) else { return state };
        if cut_off || store.settings.restore_tabs {
            *saved = last;
        } else {
            let tabs = last.tabs.into_iter().map(Tab::asleep).collect();
            state.closed.push(Closed { at: 0, active: last.active, tabs });
        }
        state
    }

    /// When to look at the tabs again although nothing happens.
    pub(super) fn wake_at(&self) -> Option<Instant> {
        self.look_at
    }
}

impl Browser {
    // ----- closed tabs -----

    /// Keeps a tab that is closed.
    pub(super) fn keep_closed(&mut self, at: usize, mut tab: Tab) {
        tab.save_scroll();
        let saved = tab.save();
        if saved.url.is_empty() || saved.url.starts_with("about:") {
            return;
        }
        // What is on its way has no place in the history yet.
        let history = tab.loading.is_none().then(|| std::mem::take(&mut tab.history)).filter(|h| !h.is_empty());
        let mut asleep = Tab::asleep(saved);
        if let Some(history) = history {
            asleep.history = history;
        }
        if self.row.closed.len() >= MOST {
            self.row.closed.remove(0);
        }
        self.row.closed.push(Closed { at, active: 0, tabs: vec![asleep] });
    }

    /// Opens again what was closed last.
    pub fn reopen_tab(&mut self, now: Instant) {
        let Some(last) = self.row.closed.pop() else {
            return self.tell("There is no closed tab".into());
        };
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
        self.row.closed.clear();
        // It is written anew once the old one is deleted.
        self.row.session.clear();
        self.row.look_at = Some(Instant::now() + LOOK);
        self.row.looked = Some(Instant::now());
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
    /// it. The user is told, and may do it again.
    pub(super) fn holds_files(&mut self, now: Instant) -> bool {
        let files = self.downloads.running();
        if files == 0 || self.row.warned.is_some_and(|t| now < t + SURE) {
            return false;
        }
        self.row.warned = Some(now);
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
        if self.tabs.is_empty() || !self.row.runs {
            return;
        }
        if let Some(at) = self.row.looked.map(|t| t + LOOK).filter(|at| now < *at) {
            // What has changed by now is not left to chance.
            self.row.look_at = Some(at);
            return;
        }
        (self.row.looked, self.row.look_at) = (Some(now), None);
        self.write_session();
    }

    pub(super) fn write_session(&mut self) {
        if self.tabs.is_empty() || !self.row.runs {
            return;
        }
        let bytes = self.saved().to_bytes();
        if bytes != self.row.session && self.shared.client.profile().write_own("session", &bytes).is_ok() {
            self.row.session = bytes;
        }
    }

    /// The browser ends as it should.
    pub(super) fn end_session(&mut self) {
        self.write_session();
        if std::mem::take(&mut self.row.runs) {
            let _ = self.shared.client.profile().remove_own(RUNS);
        }
    }
}
