//! Bookmarks, suggestions in the address bar, settings and the tabs to open
//! again, as far as the browser acts on them.

use std::sync::{MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lean_shell::session::Navigation;
use lean_style::Url;

use super::files::Wanted;
use super::{Above, Browser, Kind};
use crate::import;
use crate::input::{Key, Mods};
use crate::settings::{Store, FORM, PASSWORDS};
use crate::ui;
use crate::urlbar::interpret;

/// Suggestions in the list.
const ROWS: usize = 8;
/// So long the window title tells what was done.
const NOTICE: Duration = Duration::from_secs(3);
/// Time between two looks at whether the tabs to open again have changed.
const LOOK: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct State {
    /// Addresses and titles that match what was typed.
    found: Vec<(String, String)>,
    /// The one that the keys or the pointer have marked.
    at: Option<usize>,
    /// The text they were found for.
    typed: String,
    notice: Option<(String, Instant)>,
    looked: Option<Instant>,
    /// The list of tabs as it was written last.
    session: Vec<u8>,
}

impl State {
    pub(super) fn notice(&self) -> Option<&(String, Instant)> {
        self.notice.as_ref().filter(|n| n.1 > Instant::now())
    }

    pub(super) fn forget(&mut self) {
        self.found.clear();
        self.at = None;
    }
}

impl Browser {
    pub(super) fn store(&self) -> MutexGuard<'_, Store> {
        self.shared.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Opened when the window starts without anything else to show.
    pub fn start_page(&self) -> Option<String> {
        self.store().settings.start_page.clone()
    }

    pub(super) fn tell(&mut self, text: String) {
        self.user.notice = Some((text, Instant::now() + NOTICE));
    }

    /// Keeps the page as a bookmark, or removes the one there is.
    pub(super) fn bookmark_page(&mut self) {
        let Some((url, title)) = self.shown().map(|s| (s.info.url.clone(), s.info.title.clone())) else { return };
        let (done, kept) = {
            let mut store = self.store();
            let done = if store.bookmarks.remove(&url) {
                Some("Bookmark removed")
            } else {
                store.bookmarks.add(&url, &title, "").then_some("Bookmark added")
            };
            (done, done.is_none() || store.keep_bookmarks(self.shared.client.profile()))
        };
        let note = if kept { "" } else { " (until this window closes)" };
        self.tell(format!("{}{note}", done.unwrap_or("This page cannot be bookmarked")));
    }

    fn import(&mut self, path: &str) {
        match import::read(path) {
            Ok(text) => self.import_text(&text),
            Err(e) => self.tell(e),
        }
    }

    /// Takes the bookmarks of a file.
    pub(super) fn import_text(&mut self, text: &str) {
        let (added, kept) = {
            let mut store = self.store();
            let before = store.bookmarks.len();
            import::parse(text, |url, title, folder| {
                store.bookmarks.add(url, title, folder);
            });
            let added = store.bookmarks.len() - before;
            (added, added == 0 || store.keep_bookmarks(self.shared.client.profile()))
        };
        let note = if kept { "" } else { " (until this window closes)" };
        self.tell(format!("Imported {added} bookmarks{note}"));
    }

    /// Changes one setting. Returns whether that was one.
    fn set(&mut self, key: &str, value: &str) -> bool {
        let search = self.options.search_url.clone();
        let web = |v: &str| v.starts_with("https://") || v.starts_with("http://");
        let kept = {
            let mut store = self.store();
            let done = match key {
                "search" if value.is_empty() || (web(value) && value.contains("%s") && !value.contains(char::is_whitespace)) => {
                    store.settings.search = Some(value.to_owned()).filter(|v| !v.is_empty());
                    true
                }
                "start-page" => {
                    let url = interpret(value, &search);
                    let good = url.as_deref().is_none_or(|u| web(u) || u.starts_with("about:"));
                    if good {
                        store.settings.start_page = url;
                    }
                    good
                }
                "restore-tabs" if matches!(value, "on" | "off") => {
                    store.settings.restore_tabs = value == "on";
                    true
                }
                "page-processes" if matches!(value, "on" | "off") => {
                    // Who takes what is there anyway goes along when that changes: the form
                    // sends this with every other setting.
                    store.settings.page_processes = Some(value == "on").filter(|on| *on != crate::settings::PAGE_PROCESSES);
                    true
                }
                "webgl" if matches!(value, "on" | "off") => {
                    store.settings.webgl = value == "on";
                    true
                }
                _ => false,
            };
            done.then(|| store.keep_settings(self.shared.client.profile()))
        };
        let Some(kept) = kept else {
            self.tell("That is no setting".into());
            return false;
        };
        if key == "search" && !value.is_empty() {
            self.options.search_url = value.to_owned();
        }
        self.user.session.clear();
        self.user.looked = None;
        self.tell(if kept { "Setting saved".into() } else { "Set until this window closes".into() });
        true
    }

    /// Takes the form of `about:settings`. Only the page that the window has
    /// made itself counts, and only after a click or a key: no web page can
    /// have that address with content of its own. Returns whether it was that.
    pub(super) fn from_settings(&mut self, index: usize, from_loading: bool, to: &Navigation, now: Instant) -> bool {
        if from_loading || to.touched.is_none() || !to.url.starts_with(FORM) {
            return false;
        }
        let ours = self.tabs.get(index).is_some_and(|t| {
            t.shown.as_ref().is_some_and(|s| s.info.url == "about:settings") && t.history.current().is_some_and(|e| e.initiator.is_none())
        });
        let Some(url) = Url::parse(&to.url).ok().filter(|_| ours) else { return false };
        let mut pairs: Vec<(String, String)> = Vec::new();
        for (key, value) in url.query_pairs().take(16) {
            // The checkbox comes after what says that it is off.
            pairs.retain(|p| p.0 != key);
            pairs.push((key.into_owned(), value.trim().to_owned()));
        }
        if pairs.iter().any(|p| p.0 == "passwords" && p.1 == "open") {
            self.load(index, Navigation::to(PASSWORDS), Kind::New, now);
            return true;
        }
        if pairs.iter().any(|p| p.0 == "import" && p.1 == "bookmarks") {
            self.choose_file(Wanted::Bookmarks);
            return true;
        }
        let mut all = true;
        for (key, value) in &pairs {
            all &= self.forget_permission(key, value) || self.change_passwords(key, value) || self.set(key, value);
        }
        if !all {
            self.tell("Not everything was a setting".into());
        }
        self.load(index, Navigation::to("about:settings"), Kind::Replace, now);
        true
    }

    /// What only the user can do, by typing it in the address bar: no page
    /// gets here. Returns whether the text was such a thing.
    pub(super) fn command(&mut self, now: Instant) -> bool {
        let text = self.edit.text().trim().to_owned();
        let Some((page, (key, value))) = text.split_once('?').and_then(|(p, q)| Some((p, q.split_once('=')?))) else {
            return false;
        };
        // An address that a tab has was not typed.
        if self.tab().is_some_and(|t| t.url() == text) {
            return false;
        }
        let page = page.to_ascii_lowercase();
        match (page.as_str(), key) {
            ("about:bookmarks", "import") => self.import(value),
            ("about:settings", _) => {
                self.set(key, value);
            }
            _ => return false,
        }
        self.navigate(&page, now);
        true
    }

    /// A click in the list of bookmarks is as good as typing the address: the
    /// list is a `data:` page, which may not lead to the local network.
    pub(super) fn from_list(&self, index: usize, from_loading: bool, to: &mut Navigation) {
        let shown = self.tabs.get(index).and_then(|t| t.shown.as_ref()).filter(|_| !from_loading);
        // No web page can have this address.
        if shown.is_some_and(|s| s.info.url == "about:bookmarks") && self.store().bookmarks.contains(&to.url) {
            *to = Navigation { url: std::mem::take(&mut to.url), touched: to.touched, ..Navigation::default() };
        }
    }

    // ----- suggestions -----

    /// The user has changed the text of the address bar.
    pub(super) fn suggest(&mut self) {
        let typed = self.edit.text().to_owned();
        let found = self.store().bookmarks.matching(&typed, ROWS);
        self.user.found = found;
        self.user.typed = typed;
        self.user.at = None;
        self.dirty = true;
    }

    fn suggesting(&self) -> bool {
        self.focused && !self.finds() && !self.user.found.is_empty() && self.user.typed == self.edit.text()
    }

    /// Width of the list in CSS px.
    fn list_width(&self) -> f32 {
        let button = if self.downloads.is_empty() { 0.0 } else { ui::BUTTON };
        (self.size.0 as f32 / self.scale - button - 8.0 - ui::URL_X).max(0.0)
    }

    /// The suggestion under the pointer.
    pub(super) fn on_suggestion(&self) -> Option<usize> {
        if !self.suggesting() {
            return None;
        }
        let (x, y) = (self.pointer.0 - ui::URL_X, self.pointer.1 - ui::HEIGHT);
        if !(0.0..self.list_width()).contains(&x) || y < 0.0 {
            return None;
        }
        Some((y / ui::ROW) as usize).filter(|&row| row < self.user.found.len())
    }

    /// The pointer has moved; true if it is on the list.
    pub(super) fn point_at_suggestion(&mut self) -> bool {
        let Some(row) = self.on_suggestion() else { return false };
        if self.user.at != Some(row) {
            self.user.at = Some(row);
            self.dirty = true;
        }
        true
    }

    pub(super) fn open_suggestion(&mut self, row: usize, now: Instant) {
        if let Some(url) = self.user.found.get(row).map(|f| f.0.clone()) {
            self.user.forget();
            self.navigate(&url, now);
        }
    }

    /// A key while the address bar has the keyboard; true if the list took it.
    pub(super) fn suggestion_key(&mut self, key: &Key, mods: Mods, now: Instant) -> bool {
        if !self.suggesting() || mods.shift || mods.primary() {
            return false;
        }
        let count = self.user.found.len();
        match (key, self.user.at) {
            (Key::Down, at) => self.user.at = at.map_or(Some(0), |a| Some(a + 1).filter(|&a| a < count)),
            (Key::Up, at) => self.user.at = at.map_or(count.checked_sub(1), |a| a.checked_sub(1)),
            (Key::Enter, Some(at)) => self.open_suggestion(at, now),
            (Key::Escape, _) => self.user.forget(),
            _ => return false,
        }
        (self.dirty, self.toolbar_dirty) = (true, true);
        true
    }

    /// What is in the list, and the marked entry.
    pub(super) fn suggestion_rows(&self) -> Option<(Vec<String>, Option<usize>)> {
        let row = |(url, title): &(String, String)| {
            let url: String = url.chars().take(200).collect();
            if title.is_empty() { url } else { format!("{title}  \u{2013}  {url}") }
        };
        self.suggesting().then(|| (self.user.found.iter().map(row).collect(), self.user.at))
    }

    /// The list, to be drawn above the page.
    pub(super) fn suggestions(&mut self) -> Option<Above> {
        let rows: Vec<(String, bool)> = self.suggestion_rows()?.0.into_iter().map(|r| (r, true)).collect();
        let marked = (self.user.at.unwrap_or(usize::MAX), 0);
        let (pixels, size) = self.toolbar.list(&rows, marked, rows.len(), self.list_width(), self.scale);
        let px = |v: f32| (v * self.scale).round() as i32;
        Some(Above::new((px(ui::URL_X), px(ui::HEIGHT)), pixels, size.0))
    }

    // ----- tabs to open again -----

    /// Writes the list of tabs if it has changed and the user wants them back.
    pub(super) fn keep_session(&mut self, now: Instant) {
        if self.user.looked.is_some_and(|t| now < t + LOOK) || self.tabs.is_empty() {
            return;
        }
        self.user.looked = Some(now);
        self.write_session();
    }

    pub(super) fn write_session(&mut self) {
        if self.tabs.is_empty() || !self.store().settings.restore_tabs {
            return;
        }
        let bytes = self.saved().to_bytes();
        if bytes != self.user.session && self.shared.client.profile().write_own("session", &bytes).is_ok() {
            self.user.session = bytes;
        }
    }
}
