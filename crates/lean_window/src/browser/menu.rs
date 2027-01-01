//! The context menu. The page says what is under the pointer ([`Menu`]), once for each
//! press of the secondary button and only soon after it; what is in the menu, where it
//! is and what comes of a choice is up to the window. It is drawn like the other lists.

use std::time::{Duration, Instant};

use lean_ipc::act::VideoAction;
use lean_paint::Rect;
use lean_shell::download::Save;
use lean_shell::session::{Command, Menu, Navigation};

use super::access::TabNumber;
use super::extend::under;
use super::house::{What, Wish};
use super::{Above, Browser, Kind, Tab};
use crate::clipboard;
use crate::downloads::Act;
use crate::ext::host::{Item, Under};
use crate::input::{Key, Mods};
use crate::page::PageId;
use crate::ui;
use crate::urlbar::search_for;

mod cards;
mod clear;
mod files;
mod marks;
mod site;
mod media;
mod tab;

/// A page that takes longer to say what is there gets no menu any more.
const PATIENCE: Duration = Duration::from_secs(3);
/// Letters of an address or a selected text in the menu.
const LETTERS: usize = 48;
/// The least and the most width, in CSS px.
const WIDTH: (f32, f32) = (140.0, 420.0);

/// What an entry does.
#[derive(Clone, Debug, PartialEq)]
enum Deed {
    /// In another window, which may be a private one.
    Window(Navigation, bool),
    /// It only says something.
    Nothing,
    Open(Navigation),
    Save(Navigation),
    Copy(String),
    CopyImage(Navigation),
    Video(u32, VideoAction),
    Search(String),
    Translate(super::translation::Action),
    /// Puts this in the place of the word that is written wrong.
    Respell(String),
    /// What a shortcut with this letter does in the page.
    Letter(&'static str),
    /// Takes the last change of a field back, or makes it again.
    Turn(bool),
    Media(PageId, lean_ipc::stage::Do),
    Sessions(usize),
    Back,
    Forward,
    Reload,
    Print,
    SavePaper,
    Backgrounds,
    Scale(u16),
    /// Something with the tab that the menu is about.
    Tab(tab::TabDeed),
    /// Something with bookmarks.
    Mark(marks::MarkDeed),
    /// Something with a file on the list of downloads, by its number.
    File(u64, Act),
    Site(site::Site),
    Clear(clear::Clear),
    /// Shows the folder for them.
    Folder,
    /// Something with a notification of an extension, by its number.
    Card(u64, ui::CardPart),
    /// Something of an extension.
    Extension(Item, Under),
}

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    label: String,
    usable: bool,
    deed: Deed,
}

/// What the menu is about.
#[derive(Clone, Copy)]
enum About {
    Page(PageId),
    Tab(TabNumber),
    /// Something of the window that is there with any page.
    Window,
}

struct Open {
    about: About,
    /// The upper left corner in the window, if there is room for it (CSS px).
    at: (f32, f32),
    width: f32,
    entries: Vec<Entry>,
    marked: Option<usize>,
}

#[derive(Default)]
pub(super) struct State {
    /// The secondary button went down in this page, here and then.
    asked: Option<(PageId, (f32, f32), Instant)>,
    open: Option<Open>,
    /// The primary button stands for the secondary one, as Control is held.
    pub(super) by_control: bool,
}

/// The start of a text in one line, without what could make it look like another one.
pub(super) fn brief(text: &str) -> String {
    let odd = |c: char| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
    let clean: String = text.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|c| !odd(*c)).collect();
    let mut words = String::new();
    for word in clean.split(' ').filter(|w| !w.is_empty()) {
        if !words.is_empty() {
            words.push(' ');
        }
        words.push_str(word);
    }
    match words.char_indices().nth(LETTERS) {
        Some((end, _)) => format!("{}\u{2026}", &words[..end]),
        None => words,
    }
}

/// What is in the menu. `ways` is whether there is a page to go back and forward to.
fn entries(what: Menu, ways: (bool, bool), guesses: Vec<String>, german: bool) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut add = |label: &str, usable: bool, deed: Deed| out.push(Entry { label: label.to_owned(), usable, deed });
    let Menu { link, image, video, selected, field } = what;
    if let Some(v) = video {
        let label = |en: &'static str, de: &'static str| if german { de } else { en };
        let action = |a| Deed::Video(v.token, a);
        add(
            if v.playing {
                "Pause"
            } else {
                label("Play", "Wiedergeben")
            },
            true,
            action(VideoAction::Play),
        );
        add(
            if v.looping {
                label("✓ Loop", "✓ Endlosschleife")
            } else {
                label("Loop", "Endlosschleife")
            },
            true,
            action(VideoAction::Loop),
        );
        add(
            if v.controls {
                label("Hide Controls", "Steuerelemente ausblenden")
            } else {
                label("Show Controls", "Steuerelemente einblenden")
            },
            true,
            action(VideoAction::Controls),
        );
        add(
            label("Picture in Picture", "Bild im Bild"),
            v.picture,
            action(VideoAction::Picture),
        );
        let copy = v.source.as_ref().map(|to| Deed::Copy(to.url.clone()));
        add(
            label("Copy Video Address", "Videoadresse kopieren"),
            copy.is_some(),
            copy.unwrap_or(Deed::Nothing),
        );
        add(
            label("Save Video", "Video speichern"),
            v.source.is_some(),
            v.source.map_or(Deed::Nothing, Deed::Save),
        );
    }
    let has_text = !selected.trim().is_empty();
    if let Some(to) = link {
        // As the browser reads it, whatever the page writes there.
        add(&brief(&to.url), false, Deed::Nothing);
        add("Open Link in New Tab", true, Deed::Open(to.clone()));
        add("Copy Link Address", true, Deed::Copy(to.url.clone()));
        add("Save Link", true, Deed::Save(to));
    }
    if let Some(to) = image {
        add("Open Image in New Tab", true, Deed::Open(to.clone()));
        add("Copy Image", true, Deed::CopyImage(to.clone()));
        add("Copy Image Address", true, Deed::Copy(to.url.clone()));
        add("Save Image", true, Deed::Save(to));
    }
    if let Some(changes) = field {
        for guess in guesses.into_iter().filter(|_| changes) {
            add(&brief(&guess), true, Deed::Respell(guess.clone()));
        }
        add("Undo", changes, Deed::Turn(false));
        add("Redo", changes, Deed::Turn(true));
        add("Cut", changes && !selected.is_empty(), Deed::Letter("x"));
        add("Copy", !selected.is_empty(), Deed::Letter("c"));
        add("Paste", changes, Deed::Letter("v"));
        add("Select All", true, Deed::Letter("a"));
    } else if has_text {
        add("Copy", true, Deed::Letter("c"));
    }
    if has_text {
        add(&format!("Search for \u{201c}{}\u{201d}", brief(&selected)), true, Deed::Search(selected));
    }
    if out.is_empty() {
        let mut add = |label: &str, usable: bool, deed: Deed| out.push(Entry { label: label.to_owned(), usable, deed });
        add("Back", ways.0, Deed::Back);
        add("Forward", ways.1, Deed::Forward);
        add("Reload", true, Deed::Reload);
        add("Save as PDF", true, Deed::SavePaper);
    }
    out
}

/// The windows that a link can be opened in, from a private one or not.
fn windows_for(to: Navigation, private: bool) -> Vec<Entry> {
    let entry = |label: &str, deed: Deed| Entry { label: label.to_owned(), usable: true, deed };
    let bare = if !private && (to.url.starts_with("https://") || to.url.starts_with("http://")) {
        to.initiator
            .as_ref()
            .and_then(|by| by.private_link())
            .map(|by| Navigation {
                initiator: Some(by),
                ..Navigation::to(&to.url)
            })
    } else {
        None
    };
    let mut out = vec![entry("Open Link in New Window", Deed::Window(to, private))];
    if let Some(bare) = bare {
        out.push(entry("Open Link in New Private Window", Deed::Window(bare, true)));
    }
    out
}

// Cutting a UTF-8 character may leave up to three bytes unused.
fn selection_label(text: &str) -> &'static str {
    if text.len() > lean_ipc::act::MAX_EXCERPT - 4 {
        "Translate Selection (first 1 KB only)"
    } else {
        "Translate Selection"
    }
}

impl Browser {
    pub(super) fn translation_menu(&mut self, rows: Vec<(String, Option<super::translation::Action>)>) {
        let Some(id) = self.shown().map(|s| s.page.id) else { return };
        let entries = rows.into_iter().map(|(label, action)| Entry {
            label, usable: action.is_some(), deed: action.map_or(Deed::Nothing, Deed::Translate),
        }).collect();
        self.take_keyboard();
        self.show_menu(About::Page(id), self.pointer, entries);
    }

    pub(super) fn selection_result(&mut self, result: Result<String, &str>) {
        let Some(id) = self.shown().map(|s| s.page.id) else { return };
        let mut entries = Vec::new();
        let text = result.as_deref().unwrap_or_else(|e| *e);
        let mut line = String::new();
        for ch in text.chars().filter(|c| !c.is_control() || c.is_whitespace()) {
            line.push(if ch.is_whitespace() { ' ' } else { ch });
            if line.chars().count() >= LETTERS || self.toolbar.width_of(&line) >= 340.0 {
                entries.push(Entry { label: brief(&line), usable: false, deed: Deed::Nothing });
                line.clear();
                if entries.len() == 8 { break }
            }
        }
        if !line.is_empty() { entries.push(Entry { label: brief(&line), usable: false, deed: Deed::Nothing }); }
        if let Ok(text) = result {
            entries.push(Entry { label: "Copy Translation".into(), usable: true, deed: Deed::Copy(text) });
        }
        entries.push(Entry { label: "Close".into(), usable: true, deed: Deed::Nothing });
        self.show_menu(About::Page(id), self.pointer, entries);
    }

    /// The secondary button has gone down in the page in front.
    pub(super) fn await_menu(&mut self, now: Instant) {
        let page = self.shown().map(|s| s.page.id);
        self.menu.asked = page.map(|p| (p, self.pointer, now));
    }

    /// The page in front says what is there.
    pub(super) fn open_menu(&mut self, page: PageId, what: Menu, now: Instant) {
        // One word for each press.
        let Some((_, at, _)) = self.menu.asked.take_if(|a| a.0 == page).filter(|a| now.saturating_duration_since(a.2) < PATIENCE) else {
            return;
        };
        if self.asked().is_some() || self.in_field() || self.is_covered() {
            return;
        }
        let history = self.tab().map(|t| (t.history.position(), &t.history));
        let can = |d| history.is_some_and(|(at, h)| h.offset(at, d).is_some());
        let guesses = self.guesses_there(page, at, &what.selected);
        let link = what.link.clone().filter(|_| self.options.windows);
        let under = under(&what);
        let selected = (!what.selected.trim().is_empty() && super::translation::available()).then(|| what.selected.clone());
        let mut entries = entries(what, (can(-1), can(1)), guesses, self.store().german);
        if let Some(text) = selected {
            entries.push(Entry { label: selection_label(&text).into(), usable: true, deed: Deed::Translate(super::translation::Action::Selection(text)) });
        }
        let paper = entries.iter().position(|e| e.deed == Deed::SavePaper);
        if let Some(at) = paper {
            let switch = if self.print.backgrounds { "Disable print backgrounds" } else { "Enable print backgrounds" };
            let percent = match self.print.percent.unwrap_or(100) {
                100 => 75,
                75 => 125,
                _ => 100,
            };
            entries.insert(at + 1, Entry { label: switch.into(), usable: true, deed: Deed::Backgrounds });
            entries.insert(at + 2, Entry { label: format!("Set print scale to {percent}%"), usable: true, deed: Deed::Scale(percent) });
        }
        if let Some(at) = paper.filter(|_| self.options.prints) {
            entries.insert(at, Entry { label: "Print\u{2026}".into(), usable: true, deed: Deed::Print });
        }
        if let Some(to) = link {
            // After the address and the tab.
            let at = entries.len().min(2);
            drop(entries.splice(at..at, windows_for(to, self.is_private())));
        }
        let extensions = self.extension_entries(&under).into_iter();
        entries.extend(extensions.map(|item| Entry { label: brief(&item.label), usable: true, deed: Deed::Extension(item, under.clone()) }));
        self.show_menu(About::Page(page), at, entries);
    }

    /// The keyboard is for a menu of the window now, and not for the address any more.
    pub(super) fn take_keyboard(&mut self) {
        if let Some(f) = &mut self.find {
            self.toolbar_dirty |= std::mem::take(&mut f.focused);
        }
        if std::mem::take(&mut self.focused) {
            self.sync_address();
        }
    }

    fn show_menu(&mut self, about: About, at: (f32, f32), entries: Vec<Entry>) {
        let widest = entries.iter().map(|e| self.toolbar.width_of(&e.label)).fold(0.0, f32::max);
        let width = (widest.ceil() + 2.0 * ui::INSET).clamp(WIDTH.0, WIDTH.1);
        #[cfg(feature = "rune-ui")]
        let width = if entries.iter().any(|e| matches!(e.deed, Deed::Site(_))) {
            (widest + 36.0).clamp(280.0, WIDTH.1)
        } else { width };
        self.menu.open = Some(Open { about, at, width, entries, marked: None });
        self.dirty = true;
    }

    /// Whether the menu is there.
    pub(super) fn has_menu(&self) -> bool {
        self.menu.open.as_ref().is_some_and(|m| match m.about {
            About::Page(page) => self.shown().is_some_and(|s| s.page.id == page),
            About::Tab(tab) => self.place_of_tab(tab).is_some(),
            About::Window => true,
        })
    }

    pub(super) fn close_menu(&mut self) {
        self.menu.asked = None;
        self.dirty |= self.menu.open.take().is_some();
    }

    /// Closes it if it is about something that is not in front any more.
    pub(super) fn tend_menu(&mut self) {
        let Some(open) = &self.menu.open else { return };
        let of_page = matches!(open.about, About::Page(_));
        if !self.has_menu() || of_page && (self.asked().is_some() || self.in_field()) {
            self.close_menu();
        }
    }

    /// Where it is in the window (CSS px): never over the bars, whose place no page
    /// can have.
    fn menu_rect(&self) -> Option<Rect> {
        let m = self.menu.open.as_ref().filter(|_| self.has_menu())?;
        let (w, h) = (self.size.0 as f32 / self.scale, self.size.1 as f32 / self.scale);
        let (width, height) = (m.width.min(w), m.entries.len() as f32 * ui::ROW);
        let left = m.at.0.min(w - width).max(0.0);
        let top = m.at.1.min(h - height).max(self.top());
        Some(Rect::new(left, top, width, height))
    }

    /// Where it is, and the marked entry.
    pub(super) fn menu_place(&self) -> Option<(Rect, Option<usize>)> {
        Some((self.menu_rect()?, self.menu.open.as_ref()?.marked))
    }

    /// The entry under the pointer.
    pub(super) fn menu_row(&self) -> Option<usize> {
        let r = self.menu_rect()?;
        let row = self.panel_row(&self.menu_clip, self.picture_origin(r.x, r.y), (r.width, r.height))?;
        (row < self.menu.open.as_ref()?.entries.len()).then_some(row)
    }

    /// The menu, to be drawn above the page.
    pub(super) fn menu_picture(&mut self) -> Option<Above> {
        let (r, m) = (self.menu_rect()?, self.menu.open.as_ref()?);
        let rows: Vec<(String, bool)> = m.entries.iter().map(|e| (e.label.clone(), e.usable)).collect();
        let plain = || self.toolbar.list(&rows, (m.marked.unwrap_or(usize::MAX), 0), rows.len(), r.width, self.scale);
        #[cfg(feature = "rune-ui")]
        let (pixels, size) = if m.entries.iter().any(|e| matches!(e.deed, Deed::Site(site::Site::Choose(_)))) {
            // Only split labels created by the site menu, never website or extension text.
            let parts = m.entries.iter().enumerate().map(|(i, e)| {
                let value = matches!(e.deed, Deed::Site(site::Site::Choose(_)))
                    .then(|| e.label.rsplit_once("  ·  ")).flatten();
                let (name, value) = value.map_or((e.label.as_str(), None), |(name, v)| (name, Some(v.to_owned())));
                (name.to_owned(), e.usable, m.marked == Some(i) && e.usable, value)
            }).collect();
            self.toolbar.rune_menu(parts, rows.len(), r.width, self.scale).unwrap_or_else(plain)
        } else { plain() };
        #[cfg(not(feature = "rune-ui"))]
        let (pixels, size) = plain();
        self.menu_clip.record(&pixels, size, self.scale);
        Some(Above::new(self.picture_origin(r.x, r.y), pixels, size.0))
    }

    pub(super) fn mark_menu(&mut self, row: Option<usize>) {
        if let Some(m) = &mut self.menu.open {
            let row = row.filter(|&r| m.entries.get(r).is_some_and(|e| e.usable));
            self.dirty |= std::mem::replace(&mut m.marked, row) != row;
        }
    }

    /// A key while it is open. Returns whether the key was for it; shortcuts close it
    /// and do what they always do.
    pub(super) fn menu_key(&mut self, key: &Key, mods: Mods, now: Instant) -> bool {
        if !self.has_menu() || key.is_modifier() {
            return false;
        }
        if mods.primary() || mods.ctrl || mods.alt {
            self.close_menu();
            return false;
        }
        match key {
            Key::Up => self.step_menu(true),
            Key::Down => self.step_menu(false),
            Key::Home | Key::PageUp | Key::End | Key::PageDown => {
                self.mark_menu(None);
                self.step_menu(matches!(key, Key::End | Key::PageDown));
            }
            Key::Enter => {
                if let Some(row) = self.menu.open.as_ref().and_then(|m| m.marked) {
                    self.choose_entry(row, now);
                }
            }
            Key::Escape | Key::Tab => self.close_menu(),
            Key::Text(letter) => self.seek_menu(letter),
            _ => {}
        }
        true
    }

    /// Marks the next entry that begins with what was typed, after the marked one and around.
    fn seek_menu(&mut self, letter: &str) {
        let Some(m) = self.menu.open.as_ref().filter(|_| !letter.trim().is_empty()) else { return };
        let from = m.marked.map_or(0, |at| at + 1);
        let fits = |e: &Entry| e.usable && e.label.to_lowercase().starts_with(&letter.to_lowercase());
        let count = m.entries.len();
        if let Some(row) = (0..count).map(|i| (from + i) % count).find(|&i| fits(&m.entries[i])) {
            self.mark_menu(Some(row));
        }
    }

    /// Marks the next entry that can be chosen, from the ends if there is none.
    fn step_menu(&mut self, up: bool) {
        let Some(m) = &self.menu.open else { return };
        let usable = |r: &usize| m.entries.get(*r).is_some_and(|e| e.usable);
        let count = m.entries.len();
        let next = match (m.marked, up) {
            (Some(at), true) => (0..at).rev().find(usable),
            (Some(at), false) => (at + 1..count).find(usable),
            (None, true) => (0..count).rev().find(usable),
            (None, false) => (0..count).find(usable),
        };
        if next.is_some() {
            self.mark_menu(next);
        }
    }

    /// Does what an entry says. Returns false if it cannot be chosen; then the menu
    /// stays.
    pub(super) fn choose_entry(&mut self, row: usize, now: Instant) -> bool {
        let entry = self.menu.open.as_ref().and_then(|m| m.entries.get(row)).filter(|e| e.usable);
        let Some(deed) = entry.map(|e| e.deed.clone()) else { return false };
        let about = self.menu.open.as_ref().map(|m| m.about);
        self.close_menu();
        match deed {
            Deed::Nothing => {}
            Deed::Open(to) => {
                // Behind this one, as with a link that is clicked with the middle button.
                let at = self.tabs.len();
                self.tabs.push(Tab::default());
                self.load(at, Navigation { touched: Some(now), ..to }, Kind::New, now);
            }
            Deed::Window(to, private) => {
                self.ask_window(Wish::of(private, What::Go(Box::new(Navigation { touched: Some(now), ..to }))));
            }
            Deed::Save(to) => self.save(Save::Fetch(Navigation { download: Some(String::new()), touched: Some(now), ..to })),
            Deed::Copy(text) => clipboard::write(&text),
            Deed::CopyImage(to) => self.copy_image(to, now),
            Deed::Video(token, action) => {
                if !self.is_covered() {
                    self.touch(now);
                    if let Some(s) = self.shown() {
                        s.page.send(Command::Video(token, action));
                    }
                }
            }
            Deed::Respell(_) if self.is_covered() => {}
            Deed::Respell(word) => {
                self.touch(now);
                if let Some(s) = self.shown() {
                    s.page.send(Command::Respell(word));
                }
            }
            Deed::Translate(action) => {
                if matches!(about, Some(About::Page(id)) if self.shown().is_some_and(|s| s.page.id == id)) {
                    self.translate_action(action);
                }
            }
            Deed::Search(text) => {
                let url = search_for(&text, &self.search_url());
                self.open_tab(&url, false, now);
            }
            Deed::Letter(letter) => {
                let mac = cfg!(target_os = "macos");
                let (key, mods) = (Key::Text(letter.into()), Mods { meta: mac, ctrl: !mac, ..Mods::default() });
                self.page_key(&key, mods, now);
                self.key_up(&key, mods);
            }
            Deed::Turn(redo) => {
                let mac = cfg!(target_os = "macos");
                let (key, mods) = (Key::Text("z".into()), Mods { meta: mac, ctrl: !mac, shift: redo, ..Mods::default() });
                self.page_key(&key, mods, now);
                self.key_up(&key, mods);
            }
            Deed::Media(page, action) => self.media_choice(page, action, now),
            Deed::Sessions(start) => self.open_media(start),
            Deed::Back => self.traverse(-1, now),
            Deed::Forward => self.traverse(1, now),
            Deed::Reload => self.reload(false, now),
            Deed::Print => self.print_page(now),
            Deed::SavePaper => self.save_paper(),
            Deed::Backgrounds => self.print.backgrounds = !self.print.backgrounds,
            Deed::Scale(percent) => self.print.percent = Some(percent),
            Deed::Tab(deed) => {
                if let Some(About::Tab(tab)) = about {
                    self.do_to_tab(tab, deed, now);
                }
            }
            Deed::Mark(deed) => self.do_to_mark(deed, now),
            Deed::File(number, act) => self.downloads.act_on(number, act),
            Deed::Clear(choice) => self.clear_choice(choice, now),
            Deed::Site(choice) => self.open_site(Some(choice)),
            Deed::Folder => self.downloads.open_folder(),
            Deed::Card(number, part) => self.act_on_card(number, part, now),
            Deed::Extension(item, under) => self.choose_extension(&item, &under, now),
        }
        true
    }

    /// The entries of the menu and whether each can be chosen, while it is open.
    pub fn menu(&self) -> Option<Vec<(String, bool)>> {
        let m = self.menu.open.as_ref().filter(|_| self.has_menu())?;
        Some(m.entries.iter().map(|e| (e.label.clone(), e.usable)).collect())
    }

    /// The entry that the keys or the pointer have come to.
    pub fn menu_marked(&self) -> Option<usize> {
        self.menu.open.as_ref().filter(|_| self.has_menu())?.marked
    }

    /// Chooses the first entry that contains `label`, as if clicked. Returns false if
    /// there is none that can be chosen.
    pub fn choose_menu(&mut self, label: &str, now: Instant) -> bool {
        let fits = |e: &Entry| e.usable && e.label.contains(label);
        let row = self.menu.open.as_ref().filter(|_| self.has_menu()).and_then(|m| m.entries.iter().position(fits));
        row.is_some_and(|row| self.choose_entry(row, now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translation_warns_even_when_the_last_character_did_not_fit() {
        let long = format!("{}😀", "a".repeat(1021));
        let excerpt = &long[..long.floor_char_boundary(lean_ipc::act::MAX_EXCERPT)];
        assert!(selection_label(excerpt).contains("first 1 KB"));
        assert_eq!(selection_label("short"), "Translate Selection");
    }

    fn labels(what: Menu) -> Vec<String> {
        entries(what, (true, false), vec!["word".into()], false)
            .into_iter()
            .map(|e| {
                if e.usable {
                    e.label
                } else {
                    format!("({})", e.label)
                }
            })
            .collect()
    }

    #[test]
    fn a_private_window_gets_restrictions_without_the_source() {
        use lean_shell::security::{PageSecurity, ReferrerPolicy};
        let source = lean_shell::parse_input_url("https://b.test/secret").unwrap();
        let mut by =
            PageSecurity::new(&source, &[], Some(lean_net::AddressSpace::Public)).as_initiator();
        by.document = Some(7);
        by.may_save = false;
        let labels = |url: &str, private| {
            windows_for(
                Navigation {
                    initiator: Some(by.clone()),
                    touched: Some(Instant::now()),
                    ..Navigation::to(url)
                },
                private,
            )
        };
        let from = labels("https://a.test/x", false);
        assert_eq!(from.iter().map(|e| e.label.as_str()).collect::<Vec<_>>(), ["Open Link in New Window", "Open Link in New Private Window"]);
        let Deed::Window(to, true) = &from[1].deed else {
            panic!()
        };
        assert!(to.touched.is_none());
        let hidden = to.initiator.as_ref().unwrap();
        assert_eq!(hidden.space, by.space);
        assert_eq!(hidden.sandbox, by.sandbox);
        assert!(!hidden.may_save && hidden.document.is_none());
        assert!(hidden.origin.is_opaque() && hidden.url.as_str() == "data:,");
        assert_eq!(hidden.referrer_policy, ReferrerPolicy::NoReferrer);
        assert_eq!(
            windows_for(Navigation::to("https://a.test/x"), false).len(),
            1
        );
        assert_eq!(labels("file:///x", false).len(), 1);
        assert!(matches!(&labels("https://a.test/x", true)[..], [Entry { deed: Deed::Window(_, true), .. }]), "from there no way leads back");
    }

    #[test]
    fn entries_are_about_what_is_there() {
        assert_eq!(labels(Menu::default()), ["Back", "(Forward)", "Reload", "Save as PDF"]);
        let link = Some(Navigation::to("https://a.test/x"));
        assert_eq!(labels(Menu { link, ..Menu::default() }), ["(https://a.test/x)", "Open Link in New Tab", "Copy Link Address", "Save Link"]);
        let image = Some(Navigation::to("https://a.test/i.png"));
        assert_eq!(labels(Menu { image, ..Menu::default() }), ["Open Image in New Tab", "Copy Image", "Copy Image Address", "Save Image"]);
        let selected = "two\n words ".to_owned();
        assert_eq!(labels(Menu { selected: selected.clone(), ..Menu::default() }), ["Copy", "Search for \u{201c}two words\u{201d}"]);
        assert_eq!(labels(Menu { field: Some(true), ..Menu::default() }), ["word", "Undo", "Redo", "(Cut)", "(Copy)", "Paste", "Select All"]);
        let all = labels(Menu { selected, field: Some(false), ..Menu::default() });
        assert_eq!(all[..6], ["(Undo)", "(Redo)", "(Cut)", "Copy", "(Paste)", "Select All"]);
    }

    #[test]
    fn video_menu_without_controls() {
        let video = lean_ipc::act::Video {
            token: 4,
            source: Some(Navigation::to("https://a.test/v")),
            playing: false,
            looping: false,
            controls: false,
            picture: true,
        };
        let mut menu = Menu {
            video: Some(video),
            ..Menu::default()
        };
        assert_eq!(
            labels(menu.clone()),
            [
                "Play",
                "Loop",
                "Show Controls",
                "Picture in Picture",
                "Copy Video Address",
                "Save Video"
            ]
        );
        menu.video.as_mut().unwrap().source = None;
        let items = entries(menu, (false, false), vec![], true);
        assert_eq!(items[0].label, "Wiedergeben");
        assert_eq!(items[3].deed, Deed::Video(4, VideoAction::Picture));
        assert!(!items[4].usable && !items[5].usable);
    }

    #[test]
    fn labels_are_short_and_plain() {
        assert_eq!(brief("a\u{202e}b\tc\u{7}"), "ab c");
        let long = brief(&"\u{e4}".repeat(5000));
        assert!(long.chars().count() == LETTERS + 1 && long.ends_with('\u{2026}'));
    }
}
