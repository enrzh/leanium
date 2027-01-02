//! Bookmarks, the pages that were seen, suggestions in the address bar and
//! settings, as far as the browser acts on them.

use std::sync::{MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lean_net::{Profile, ProfileMode};
use lean_shell::session::Navigation;
use lean_style::Url;

use super::access::TabNumber;
use super::files::Wanted;
use super::{Above, Browser, Kind};
use crate::import;
use crate::input::{Key, Mods};
use crate::settings::{Store, FORM, PASSWORDS};
use crate::ui;
use crate::urlbar::interpret;
use crate::visits::{Match, Visits};

mod automatic;
mod open_tabs;
mod queries;

enum Choice {
    Visit(String),
    Switch(TabNumber),
    Enable,
    Search(String),
}

struct Row {
    label: String,
    choice: Choice,
}

/// Suggestions in the list.
const ROWS: usize = 8;
/// So long the window title tells what was done.
const NOTICE: Duration = Duration::from_secs(3);
/// So long after a page was seen that is written to the profile, with all that come until then.
const KEEP: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct State {
    /// Addresses and titles that match what was typed.
    found: Vec<Row>,
    queries: queries::Queries,
    raise: bool,
    pub(super) pasted: bool,
    pub(super) slots: Option<(usize, usize, ui::TabRow, usize)>,
    strip: Option<(usize, ui::TabRow, f32, f32, f32)>,
    /// The one that the keys or the pointer have marked.
    at: Option<usize>,
    /// The text they were found for.
    typed: String,
    #[cfg(target_os = "macos")]
    requested_default: bool,
    notice: Option<(String, Instant)>,
    /// It may still be in the picture.
    noted: bool,
    /// What was written in the address bar for the user, and where it leads.
    whole: Option<(String, String)>,
    /// When the pages that were seen are written.
    keep_at: Option<Instant>,
    draft: Option<automatic::Draft>,
}

impl State {
    pub(super) fn notice(&self) -> Option<&(String, Instant)> {
        self.notice.as_ref().filter(|n| n.1 > Instant::now())
    }

    /// Whether what was told is to be taken away, once.
    pub(super) fn notice_ends(&mut self) -> bool {
        self.noted && self.notice().is_none() && std::mem::take(&mut self.noted)
    }

    pub(super) fn forget(&mut self) {
        self.queries.clear();
        self.found.clear();
        self.at = None;
        self.whole = None;
    }

    pub(super) fn keeps_at(&self) -> Option<Instant> {
        self.keep_at
    }

    pub(super) fn chosen(&self) -> Option<String> {
        match &self.found.get(self.at?)?.choice {
            Choice::Visit(url) => Some(url.clone()),
            _ => None,
        }
    }

    /// Where this text leads if it was completed.
    pub(super) fn completed(&self, text: &str) -> Option<String> {
        self.whole.as_ref().filter(|w| w.0 == text).map(|w| w.1.clone())
    }
}

impl Browser {
    pub(super) fn store(&self) -> MutexGuard<'_, Store> {
        self.shared.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Where bookmarks, settings, passwords and the pages that were seen are: for a private
    /// window with the ordinary ones.
    pub(super) fn home_store(&self) -> MutexGuard<'_, Store> {
        self.shared.home().store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn home_profile(&self) -> &Profile {
        self.shared.home().client.profile()
    }

    /// The search engine as it is set now, in whichever window.
    pub(super) fn search_url(&self) -> String {
        let set = if self.options.search_given { None } else { self.home_store().settings.search.clone() };
        set.unwrap_or_else(|| self.options.search_url.clone())
    }

    /// Opened when the window starts without anything else to show.
    pub fn start_page(&self) -> Option<String> {
        self.home_store().settings.start_page.clone()
    }

    pub(super) fn tell(&mut self, text: String) {
        self.user.notice = Some((text, Instant::now() + NOTICE));
        (self.user.noted, self.dirty) = (true, true);
    }

    /// Keeps the page as a bookmark, or offers to edit the one there is.
    pub(super) fn bookmark_page(&mut self) {
        let Some((url, title)) = self.shown().map(|s| (s.info.url.clone(), s.info.title.clone())) else { return };
        if self.home_store().bookmarks.contains(&url) {
            return self.open_star_menu(url);
        }
        let (done, kept) = {
            let mut store = self.home_store();
            let done = store.bookmarks.add(&url, &title, "").then_some("Bookmark added");
            (done, done.is_none() || store.keep_bookmarks(self.home_profile()))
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
            let mut store = self.home_store();
            let before = store.bookmarks.len();
            import::parse(text, |url, title, folder| {
                store.bookmarks.add(url, title, folder);
            });
            let added = store.bookmarks.len() - before;
            (added, added == 0 || store.keep_bookmarks(self.home_profile()))
        };
        let note = if kept { "" } else { " (until this window closes)" };
        self.tell(format!("Imported {added} bookmarks{note}"));
    }

    /// Changes one setting. Returns whether that was one.
    fn set(&mut self, key: &str, value: &str) -> bool {
        let search = self.search_url();
        let web = |v: &str| v.split_once("://").is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"));
        let kept = {
            let mut store = self.home_store();
            let done = match key {
                "search" if value.is_empty() || (web(value) && value.contains("%s") && !value.contains(char::is_whitespace)) => {
                    store.settings.search = Some(value.to_owned()).filter(|v| !v.is_empty());
                    true
                }
                "suggestions" if matches!(value, "on" | "off") => {
                    store.settings.suggestions = Some(value == "on");
                    (self.waker)();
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
                "user-agent" => {
                    let Some(agent) = lean_net::UserAgent::parse(value) else { return false };
                    store.settings.user_agent = agent;
                    true
                }
                "default-zoom" => {
                    let Some(percent) = crate::zoom::percent(value) else {
                        return false;
                    };
                    store.settings.default_zoom = Some(percent);
                    (self.waker)();
                    true
                }
                "restore-tabs" if matches!(value, "on" | "off") => {
                    store.settings.restore_tabs = value == "on";
                    true
                }
                "page-processes" if matches!(value, "on" | "off") => {
                    // Following the default needs no override in the profile.
                    store.settings.page_processes = Some(value == "on").filter(|on| *on != crate::settings::PAGE_PROCESSES);
                    true
                }
                "bookmark-bar" if matches!(value, "on" | "off") => {
                    store.settings.bookmark_bar = value == "on";
                    // The other windows follow.
                    (self.waker)();
                    true
                }
                "offers" if matches!(value, "on" | "off") => {
                    store.settings.no_offers = value == "off";
                    true
                }
                "forget-translations" if value == "yes" => {
                    store.settings.translation_rules.clear();
                    if self.shared.home.is_some() {
                        self.store().settings.translation_rules.clear();
                    }
                    true
                }
                "webgl" if matches!(value, "on" | "off") => {
                    store.settings.webgl = Some(value == "on");
                    true
                }
                _ => false,
            };
            done.then(|| store.keep_settings(self.home_profile()))
        };
        let Some(kept) = kept else {
            self.tell("That is no setting".into());
            return false;
        };
        if key == "default-zoom" {
            self.default_zoom = crate::zoom::percent(value);
            self.follow_zoom(Instant::now());
        }
        if key == "search" && self.options.search_given && !value.is_empty() {
            self.options.search_url = value.to_owned();
        }
        self.setting_notice(kept);
        true
    }

    pub(super) fn setting_notice(&mut self, kept: bool) {
        let message = match (self.home_store().german, kept) {
            (true, true) => "Einstellung gespeichert",
            (true, false) => "Nicht gespeichert. Gilt nur für diese Sitzung.",
            (false, true) => "Setting saved",
            (false, false) => "Not saved. Applies only to this session.",
        };
        self.tell(message.into());
    }

    /// Consumed only by an interactive window.
    #[cfg(target_os = "macos")]
    pub fn take_default_request(&mut self) -> bool {
        std::mem::take(&mut self.user.requested_default)
    }

    /// Check again when returning from System Settings or an AppKit prompt.
    #[cfg(target_os = "macos")]
    pub fn refresh_default_browser(&mut self, now: Instant) {
        if self.url() == "about:settings"
            && !self.loading()
            && lean_sys::default_browser() != self.home_store().default_browser
        {
            self.reload(false, now);
        }
    }

    /// Takes the form of `about:settings`. Only the page that the window has
    /// made itself counts, and only after a click or a key: no web page can
    /// have that address with content of its own. Returns whether it was that.
    pub(super) fn from_settings(&mut self, index: usize, from_loading: bool, to: &Navigation, now: Instant) -> bool {
        if from_loading || !to.url.starts_with(FORM) {
            return false;
        }
        let Some(tab) = self.tabs.get(index).filter(|t| t.history.current().is_some_and(|e| e.initiator.is_none())) else {
            return false;
        };
        let Some(shown) = tab.shown.as_ref() else { return false };
        let history = crate::visits::is_history(&shown.info.url);
        let ours = shown.info.url == "about:settings";
        let form = to.initiator.as_ref().is_some_and(|i| i.form.is_some());
        if ours && self.handle_setting_edit(index, shown.page.id, to, form, now) {
            return true;
        }
        if to.touched.is_none() {
            return false;
        }
        if history && form {
            if let Ok(form) = Url::parse(&to.url) {
                let (url, changed) = self.home_store().visits.submit(&form);
                if changed {
                    self.user.forget();
                    self.home_store().visits.keep(self.home_profile());
                }
                self.load(index, Navigation::to(url), Kind::Replace, now);
            }
            return true;
        }
        let Some(url) = Url::parse(&to.url).ok().filter(|_| ours) else { return false };
        self.finish_setting();
        #[cfg(target_os = "macos")]
        if to.url == format!("{FORM}?default-browser=yes") {
            if index == self.active
                && self.in_front
                && form
                && self.home_store().default_browser == Some(false)
            {
                self.user.requested_default = true;
            }
            return true;
        }
        let mut pairs: Vec<(String, String)> = Vec::new();
        for (key, value) in url.query_pairs().take(crate::settings::PREFERENCE_FIELDS) {
            // The checkbox comes after what says that it is off.
            pairs.retain(|p| p.0 != key);
            pairs.push((key.into_owned(), value.trim().to_owned()));
        }
        // The page comes back at the part where the user was.
        if let Some(at) = pairs.iter().position(|p| p.0 == "section") {
            let group = pairs.remove(at).1;
            self.home_store().come_back_to(&group);
        }
        if self.change_extensions(index, &pairs, now) {
            return true;
        }
        if self.change_skills(index, &pairs, now) {
            return true;
        }
        if pairs.iter().any(|p| p.0 == "addresses" && p.1 == "open") {
            if !self.is_private() {
                self.load(index, Navigation::to(crate::settings::ADDRESSES), Kind::New, now);
            }
            return true;
        }
        if pairs.iter().any(|p| p.0 == "passwords" && p.1 == "open") {
            self.load(index, Navigation::to(PASSWORDS), Kind::New, now);
            return true;
        }
        if pairs.iter().any(|p| p.0 == "import" && p.1 == "bookmarks") {
            self.choose_file(Wanted::Bookmarks);
            return true;
        }
        if pairs.iter().any(|p| p.0 == "filter-file" && p.1 == "open") {
            self.choose_file(Wanted::Filters);
            return true;
        }
        if pairs.iter().any(|p| p.0 == "history" && p.1 == "open") {
            self.load(index, Navigation::to("about:history"), Kind::New, now);
            return true;
        }
        if pairs.iter().any(|p| p.0 == "bookmarks" && p.1 == "open") {
            self.load(index, Navigation::to("about:bookmarks"), Kind::New, now);
            return true;
        }
        if pairs.iter().any(|p| p.0 == "clear-history" && p.1 == "yes") {
            self.forget_visits();
            // It is that of the ordinary windows, from a private one too.
            self.house.forget_all_closed();
            self.tell("History deleted".into());
            self.load(index, Navigation::to("about:settings"), Kind::Replace, now);
            return true;
        }
        let mut all = true;
        for (key, value) in &pairs {
            all &= self.forget_permission(key, value) || self.change_passwords(key, value) || self.change_filters(key, value) || self.change_updates(key, value) || self.forget_sites(key, value) || self.set(key, value);
        }
        if !all {
            self.tell("Not everything was a setting".into());
        }
        self.load(index, Navigation::to("about:settings"), Kind::Replace, now);
        true
    }

    /// Forgets the page sizes or the silence that the user has chosen for sites. False if this is
    /// about something else.
    fn forget_sites(&mut self, key: &str, value: &str) -> bool {
        if value != "yes" || !matches!(key, "clear-zooms" | "clear-muted") {
            return false;
        }
        let mut store = self.home_store();
        let gone = if key == "clear-zooms" { store.zooms.clear(self.home_profile()) } else { store.quiet.clear(self.home_profile()) };
        let german = store.german;
        drop(store);
        if !gone {
            self.tell(if german { "Nur bis zum Beenden: Das Profil lässt sich nicht ändern" } else { "Only until you quit: the profile cannot be changed" }.into());
        }
        (self.waker)();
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

    /// A click in the list of bookmarks or of pages that were seen is as good as typing the
    /// address: the list is a `data:` page, which may not lead to the local network.
    pub(super) fn from_list(&self, index: usize, from_loading: bool, to: &mut Navigation) {
        let shown = self.tabs.get(index).and_then(|t| t.shown.as_ref()).filter(|_| !from_loading);
        // No web page can have this address.
        let ours = shown.is_some_and(|s| match s.info.url.as_str() {
            "about:bookmarks" => self.home_store().bookmarks.contains(&to.url),
            url if crate::visits::is_history(url) => self.home_store().visits.contains(&to.url),
            _ => false,
        });
        if ours {
            *to = Navigation { url: std::mem::take(&mut to.url), touched: to.touched, ..Navigation::default() };
        }
    }

    // ----- suggestions -----

    /// The user has changed the text of the address bar.
    pub(super) fn suggest(&mut self) {
        self.user.pasted &= !self.edit.text().is_empty();
        self.fill_suggestions(!self.user.pasted);
    }

    /// A paste may be an unrecognizable secret.
    pub(super) fn suggest_local(&mut self) {
        self.user.pasted = !self.edit.text().is_empty();
        self.fill_suggestions(false);
    }

    fn fill_suggestions(&mut self, typed_here: bool) {
        let typed = self.edit.text().to_owned();
        self.user.forget();
        self.user.typed.clone_from(&typed);
        self.dirty = true;
        if let Some(query) = typed.strip_prefix("@tabs ") {
            self.user.found = self.matching_tabs(query, true);
            return;
        }
        let mut rows = self.matching_tabs(&typed, false);
        if typed_here {
            self.prepare_query(&typed, &mut rows);
        }
        let limit = if self.user.queries.awaiting() {
            ROWS - 3
        } else {
            ROWS
        };
        let mut found = {
            let store = self.home_store();
            let mut found = store.bookmarks.matching(&typed, ROWS);
            found.extend(store.visits.matching(&typed, 2 * ROWS));
            found
        };
        // Bookmarks come first among the same.
        found.sort_by_key(|m| m.rank);

        for Match { url, title, .. } in found {
            if rows.len() < limit
                && !rows
                    .iter()
                    .any(|r| matches!(&r.choice, Choice::Visit(u) if *u == url))
            {
                let short: String = url.chars().take(200).collect();
                let label = if title.is_empty() {
                    short
                } else {
                    format!("{title}  –  {short}")
                };
                rows.push(Row {
                    label,
                    choice: Choice::Visit(url),
                });
            }
        }
        self.user.found = rows;
    }

    pub(super) fn suggesting(&self) -> bool {
        self.focused && !self.finds() && !self.user.found.is_empty() && self.user.typed == self.edit.text()
    }

    /// Width of the list in CSS px.
    fn list_width(&self) -> f32 {
        (self.size.0 as f32 / self.scale - self.right_room() - 8.0 - ui::URL_X).max(0.0)
    }

    fn suggestion_origin(&self) -> (i32, i32) {
        ((ui::URL_X * self.scale).round() as i32, self.toolbar_px())
    }

    pub(super) fn suggestion_row(&self) -> Option<usize> {
        if !self.suggesting() {
            return None;
        }
        let first = self.first_row();
        let visible = self.user.found.len().saturating_sub(first).min(ROWS);
        let size = (self.list_width(), visible as f32 * ui::ROW);
        let row = self.panel_row(&self.suggestion_clip, self.suggestion_origin(), size)?;
        (row < visible).then_some(first + row)
    }

    pub(super) fn mark_suggestion(&mut self, row: usize) {
        if self.user.at != Some(row) {
            self.user.at = Some(row);
            self.dirty = true;
        }
    }

    pub(super) fn open_suggestion(&mut self, row: usize, now: Instant) {
        if row >= self.user.found.len() {
            return;
        }
        let choice = self.user.found.remove(row).choice;
        self.user.forget();
        self.dirty = true;
        match choice {
            Choice::Visit(url) => self.navigate(&url, now),
            Choice::Switch(id) => {
                self.focused = false;
                self.sync_address();
                if let Some(i) = self.tabs.iter().position(|t| t.number == id) {
                    self.user.strip = None;
                    self.select_tab(i, now);
                } else {
                    self.house.find_tab(id);
                }
            }
            Choice::Enable => {
                let undecided = self.home_store().settings.suggestions.is_none();
                if undecided && !self.is_private() {
                    self.set("suggestions", "on");
                }
                self.suggest();
            }
            Choice::Search(term) => {
                self.navigate(&crate::urlbar::search_for(&term, &self.search_url()), now)
            }
        }
    }

    /// A key while the address bar has the keyboard; true if the list took it.
    pub(super) fn suggestion_key(&mut self, key: &Key, mods: Mods, now: Instant) -> bool {
        if self.edit.text().starts_with("@tabs ") && *key == Key::Escape {
            self.user.forget();
            self.focused = false;
            self.sync_address();
            self.dirty = true;
            return true;
        }
        if self.edit.text().starts_with("@tabs ") && *key == Key::Enter {
            self.open_suggestion(self.user.at.unwrap_or(0), now);
            return true;
        }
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

    fn first_row(&self) -> usize {
        self.user.at.unwrap_or(0) / ROWS * ROWS
    }

    pub(super) fn suggestion_rows(&self) -> Option<(Vec<String>, Option<usize>)> {
        let first = self.first_row();
        self.suggesting().then(|| {
            (
                self.user
                    .found
                    .iter()
                    .skip(first)
                    .take(ROWS)
                    .map(|r| r.label.clone())
                    .collect(),
                self.user.at.map(|i| i - first),
            )
        })
    }

    pub(super) fn suggestion_label(&self, label: &str) -> String {
        self.toolbar.suggestion_label(label, self.list_width(), self.scale)
    }

    /// The list, to be drawn above the page.
    pub(super) fn suggestions(&mut self) -> Option<Above> {
        let (labels, at) = self.suggestion_rows()?;
        let rows: Vec<_> = labels.into_iter().map(|r| (self.suggestion_label(&r), true)).collect();
        let marked = (at.unwrap_or(usize::MAX), 0);
        let (pixels, size) = self.toolbar.list(&rows, marked, rows.len(), self.list_width(), self.scale);
        self.suggestion_clip.record(&pixels, size, self.scale);
        Some(Above::new(self.suggestion_origin(), pixels, size.0))
    }

    /// Writes the rest of the host that the user goes to most behind what he has typed. It is
    /// marked, so that the next letter is in its place and Backspace takes it away.
    pub(super) fn complete_host(&mut self) {
        let typed = self.edit.text().to_owned();
        if self.composing.is_some() || self.edit.caret() != typed.len() {
            return;
        }
        let Some((host, url)) = self.home_store().visits.site(&typed) else { return };
        let Some(rest) = host.get(typed.len()..) else { return };
        let whole = format!("{typed}{rest}");
        self.edit.set(&whole);
        self.edit.select(typed.len(), whole.len());
        // The list still belongs to it.
        self.user.typed.clone_from(&whole);
        self.user.whole = Some((whole, url));
        (self.dirty, self.toolbar_dirty) = (true, true);
    }

    // ----- pages that were seen -----

    /// The page of this tab is another one than before.
    pub(super) fn visited(&mut self, index: usize) {
        self.note_page(index, |v, url, title| {
            v.add(url, title, crate::settings::timestamp())
        });
    }

    /// It has another title.
    pub(super) fn renamed(&mut self, index: usize) {
        self.note_page(index, |v, url, title| v.rename(url, title));
    }

    fn note_page(&mut self, index: usize, note: impl FnOnce(&mut Visits, &str, &str) -> bool) {
        if self.is_pane() {
            return;
        }
        // What is seen in a private window is noted nowhere, not even for itself.
        let shown = self.tabs.get(index).and_then(|t| t.shown.as_ref()).filter(|s| !s.info.failed && !self.is_private());
        let Some(s) = shown else { return };
        let changed = note(&mut self.home_store().visits, &s.info.url, &s.info.title);
        if changed && self.home_profile().mode() == ProfileMode::ReadWrite {
            self.user.keep_at.get_or_insert_with(|| Instant::now() + KEEP);
        }
    }

    pub(super) fn keep_visits(&mut self, now: Instant) {
        if self.user.keep_at.is_some_and(|t| now >= t) {
            self.write_visits();
        }
    }

    pub(super) fn write_visits(&mut self) {
        if self.user.keep_at.take().is_some() {
            self.home_store().visits.keep(self.home_profile());
        }
    }

    pub(super) fn forget_visits(&mut self) {
        self.user.keep_at = None;
        self.user.forget();
        self.home_store().visits.clear(self.home_profile());
    }

    /// Shows a page of the browser itself: in the tab that has it, or a new one.
    pub(super) fn open_own(&mut self, url: &str, now: Instant) {
        if let Some(at) = self.tabs.iter().position(|t| t.url() == url) {
            self.select_tab(at, now);
            // It is made anew each time.
            if at == self.active && url != "about:settings" {
                self.reload(false, now);
            }
        } else if self.tabs.len() > self.active && self.url() == "about:newtab" && !self.loading() {
            self.navigate(url, now);
        } else {
            self.open_tab(url, false, now);
        }
    }

    /// Asks the user for a file to show.
    pub(super) fn open_file(&mut self) {
        self.choose_file(Wanted::Page);
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn the_address_bar_cannot_request_a_default_browser_change() {
    let mut b = Browser::new(Default::default(), (600, 400), 1.0, std::sync::Arc::new(|| {}));
    b.home_store().default_browser = Some(false);
    assert!(!b.set("default-browser", "yes"));
    assert!(!b.take_default_request());
}

#[test]
fn only_explicit_consent_arms_the_timer_and_never_in_private() {
    let size = (620, 400);
    let options = super::Options {
        search_url: "https://html.duckduckgo.com/html/?q=%s".into(),
        ..Default::default()
    };
    let mut b = Browser::new(options, size, 1.0, std::sync::Arc::new(|| {}));
    b.focus_address();
    b.edit.set("wett");
    b.suggest();
    assert!(b.user.query_at().is_none());
    assert!(matches!(
        &b.user.found[..],
        [Row {
            choice: Choice::Enable,
            ..
        }]
    ));
    b.open_suggestion(0, Instant::now());
    assert!(b.user.query_at().is_some());
    b.suggest_local();
    assert!(b.user.query_at().is_none());
    b.edit_key(&Key::Text("e".into()), Mods::default(), Instant::now());
    assert!(b.user.query_at().is_none());
    b.edit_key(&Key::Backspace, Mods::default(), Instant::now());
    assert!(b.user.query_at().is_none());
    b.edit.select_all();
    b.edit_key(&Key::Text("wind".into()), Mods::default(), Instant::now());
    assert!(b.user.query_at().is_some());
    let original = b.search_url();
    assert!(b.set("search", "https://www.google.com/search?q=%s"));
    b.suggest();
    assert!(b.user.query_at().is_some());
    assert!(b.set("search", ""));
    assert_eq!(b.search_url(), original);
    b.tend_queries(Instant::now());
    assert!(b.user.query_at().is_none());
    let mut private = b.house.open(super::house::Wish::fresh(true), size, 1.0);
    private.focus_address();
    private.edit.set("wett");
    private.suggest();
    assert!(private.user.query_at().is_none() && private.user.found.is_empty());
    assert!(b.set("suggestions", "off"));
    b.suggest();
    assert!(b.user.query_at().is_none() && b.user.found.is_empty());
}
