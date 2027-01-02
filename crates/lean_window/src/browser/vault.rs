//! `about:passwords`: the saved logins, to look for, show, copy, change, delete and add.
//!
//! The page of that address is empty. What the user sees is drawn by the window above it, and
//! his clicks and keys for it stay in the window. So neither a page nor the thread or process
//! of a page ever has a name or an origin of this, much less a password, and no page can have
//! this list in it, press something there or read it. It is only there where the user has
//! gone himself: an address that a page leads to has an initiator, and stays an empty page.
//!
//! A password is in the clear while the user has it shown, and for a moment to see which are
//! weak; what he types is in memory that is wiped. Someone who has the window read to him is
//! never told one.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use lean_ipc::access::{state, Role};
use lean_ipc::fresh::FieldRules;
use lean_ipc::secret::{Secret, Zeroize, Zeroizing, MAX_NAME, MAX_PASSWORD};
use lean_paint::{CornerRadii, DisplayList, Rect};
use lean_shell::security::Origin;
use lean_style::Url;

use super::access::Parts;
use super::files::Wanted;
use super::passwords::Errand;
use super::{menu, type_into, Above, Browser};
use crate::input::{Key, Mods};
use crate::page::PageId;
use crate::passwords::allowed;
use crate::settings::PASSWORDS;
use crate::strength::{self, Marks};
use crate::transfer::{Found, Login};
use crate::ui::{self, Toolbar, TEXT};
use crate::urlbar::LineEdit;
use crate::{clipboard, generator};

/// A password is shown for this time.
const SHOWN: Duration = Duration::from_secs(30);

const WIDTH: f32 = 760.0;
const CARD_WIDTH: f32 = 440.0;
const PAD: f32 = 16.0;
/// Heights of a login, and of a site that is never asked about.
const ENTRY: f32 = 48.0;
const NEVER: f32 = 32.0;
const LINE: f32 = 18.0;
const BUTTON: f32 = 26.0;
/// The numbers of the parts for someone who does not see them begin here.
pub(super) const NUMBERS: u64 = 0xE100_0000;
/// Most logins that he is told of at once; he can search.
const TOLD: usize = 500;
/// Most letters that stand for a password in its field.
const DOTS: usize = 40;

/// Something in the page that the user can do or write into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Deed {
    Search,
    Add,
    Import,
    Export,
    Clear,
    Show(u64),
    Copy(u64),
    Change(u64),
    Delete(u64),
    /// By the place in the list of sites.
    AskAgain(usize),
    // In a card.
    Site,
    Name,
    Password,
    Make,
    Save,
    Replace,
    Yes,
    Cancel,
}

impl Deed {
    fn is_text(self) -> bool {
        matches!(self, Deed::Search | Deed::Site | Deed::Name | Deed::Password)
    }

    /// Its number for someone who does not see it.
    fn number(self) -> u64 {
        let of = |id: u64, act: u64| 32 + (id % 0x0100_0000) * 8 + act;
        NUMBERS
            + match self {
                Deed::Search => 1,
                Deed::Add => 2,
                Deed::Clear => 3,
                Deed::Site => 4,
                Deed::Name => 5,
                Deed::Password => 6,
                Deed::Make => 7,
                Deed::Save => 8,
                Deed::Yes => 9,
                Deed::Cancel => 10,
                Deed::Import => 11,
                Deed::Export => 12,
                Deed::Replace => 13,
                Deed::Show(id) => of(id, 0),
                Deed::Copy(id) => of(id, 1),
                Deed::Change(id) => of(id, 2),
                Deed::Delete(id) => of(id, 3),
                Deed::AskAgain(i) => of(i as u64, 4),
            }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Look {
    Button,
    Primary,
    Text,
    Check,
}

/// A part of the page that does something, in CSS px of the window.
#[derive(Clone, Debug)]
struct Control {
    deed: Deed,
    label: &'static str,
    area: Rect,
    look: Look,
}

/// A saved login, without its password.
struct Row {
    id: u64,
    origin: String,
    name: String,
    marks: Marks,
}

/// A password that the user types. Its memory never moves and is wiped.
struct Hidden(Zeroizing<String>);

impl Hidden {
    fn new() -> Hidden {
        Hidden(Zeroizing::new(String::with_capacity(MAX_PASSWORD)))
    }

    fn insert(&mut self, text: &str) {
        for c in text.chars().filter(|c| !c.is_control()) {
            if self.0.len() + c.len_utf8() <= MAX_PASSWORD {
                self.0.push(c);
            }
        }
    }

    fn set(&mut self, text: &Secret) {
        self.0.zeroize();
        self.insert(text.expose());
    }

    fn key(&mut self, key: &Key, mods: Mods) {
        match key {
            Key::Text(t) if mods.primary() && t.eq_ignore_ascii_case("v") => self.insert(&Zeroizing::new(clipboard::read())),
            Key::Text(t) if !mods.primary() && !mods.ctrl => self.insert(t),
            Key::Backspace if mods.primary() || mods.word() => self.0.zeroize(),
            Key::Backspace | Key::Delete => {
                self.0.pop();
            }
            _ => {}
        }
    }
}

/// What the user is about to do that cannot be undone.
#[derive(Clone, Copy, PartialEq)]
enum Sure {
    Delete(u64),
    Clear,
    Export,
}

/// A smaller window over the list.
enum Card {
    /// A login to add, or to change if it has a number.
    Edit { id: Option<u64>, site: LineEdit, name: LineEdit, password: Hidden, says: &'static str },
    Sure { what: Sure, title: &'static str, lines: Vec<String>, yes: &'static str },
    /// What an import would do.
    Preview { plan: Plan, replaces: bool, lines: Vec<String> },
}

/// The logins of a file, by what is saved already.
struct Plan {
    new: Vec<Login>,
    /// Another password is saved for these.
    differ: Vec<Login>,
}

/// A password in sight.
struct Bare {
    id: u64,
    password: Secret,
    until: Instant,
    /// The window was in front since; when it is not any more, that is over.
    fronted: bool,
}

/// The page, while it is in front.
pub(super) struct Vault {
    page: PageId,
    /// Of the store when the rows were made.
    version: Option<u64>,
    rows: Vec<Row>,
    never: Vec<String>,
    search: LineEdit,
    /// What has the keyboard.
    focus: Deed,
    /// Under the pointer.
    hover: Option<Deed>,
    /// How far it is scrolled.
    top: f32,
    /// The size of its window when that was seen to fit.
    fits: (f32, f32),
    card: Option<Card>,
    bare: Option<Bare>,
}

impl Vault {
    /// The logins that fit what is looked for.
    fn listed(&self) -> impl Iterator<Item = &Row> {
        let sought = self.search.text().trim().to_lowercase();
        self.rows.iter().filter(move |r| sought.is_empty() || r.origin.contains(&sought) || r.name.to_lowercase().contains(&sought))
    }

    fn row(&self, id: u64) -> Option<&Row> {
        self.rows.iter().find(|r| r.id == id)
    }

    fn open_card(&mut self, card: Card, focus: Deed) {
        (self.card, self.focus, self.bare) = (Some(card), focus, None);
    }

    fn close_card(&mut self) {
        (self.card, self.focus) = (None, Deed::Search);
    }

    /// The field with the keyboard, but that for a password.
    fn edit(&mut self) -> Option<&mut LineEdit> {
        match (&mut self.card, self.focus) {
            (Some(Card::Edit { site, .. }), Deed::Site) => Some(site),
            (Some(Card::Edit { name, .. }), Deed::Name) => Some(name),
            (None, Deed::Search) => Some(&mut self.search),
            _ => None,
        }
    }

    fn hidden(&mut self) -> Option<&mut Hidden> {
        match &mut self.card {
            Some(Card::Edit { password, .. }) if self.focus == Deed::Password => Some(password),
            _ => None,
        }
    }

    /// Text has come, or a key that changes it.
    fn write(&mut self, f: impl FnOnce(&mut LineEdit)) {
        let searches = self.focus == Deed::Search;
        if let Some(e) = self.edit() {
            f(e);
            if e.text().len() > MAX_NAME {
                let end = (0..=MAX_NAME).rev().find(|i| e.text().is_char_boundary(*i)).unwrap_or(0);
                let cut = e.text().get(..end).unwrap_or("").to_owned();
                e.set(&cut);
            }
        }
        if searches {
            self.top = 0.0;
        }
    }
}

fn named(name: &str) -> String {
    let name = menu::brief(name);
    if name.is_empty() { "(no name)".into() } else { name }
}

/// The origin of a site as somebody writes it.
fn site_of(text: &str) -> Option<String> {
    let text = text.trim();
    let url = if text.contains("://") { text.to_owned() } else { format!("https://{text}") };
    let origin = Origin::of(&Url::parse(&url).ok()?);
    Some(origin.to_string()).filter(|o| !origin.is_opaque() && allowed(o))
}

/// Where everything is.
struct Places {
    controls: Vec<Control>,
    left: f32,
    width: f32,
    /// Where the logins begin, and the sites.
    rows: f32,
    never: f32,
    /// The height of all, without scrolling.
    height: f32,
    card: Option<Rect>,
}

impl Browser {
    /// The page in front, if it is this one and the user has gone there.
    fn vault_page(&self) -> Option<PageId> {
        let t = self.tab()?;
        let s = t.shown.as_ref()?;
        let ours = s.info.url.eq_ignore_ascii_case(PASSWORDS) && t.history.current().is_some_and(|e| e.initiator.is_none());
        ours.then_some(s.page.id)
    }

    pub(super) fn vault(&self) -> Option<&Vault> {
        self.passwords.vault.as_deref().filter(|v| self.vault_page() == Some(v.page))
    }

    fn vault_mut(&mut self) -> Option<&mut Vault> {
        let page = self.vault_page();
        self.passwords.vault.as_deref_mut().filter(|v| page == Some(v.page))
    }

    /// When a password is not to be in sight any more.
    pub(super) fn vault_at(&self) -> Option<Instant> {
        self.passwords.vault.as_ref()?.bare.as_ref().map(|b| b.until)
    }

    /// Brings the page up to date with the tab in front and the store.
    pub(super) fn tend_vault(&mut self, now: Instant) {
        let page = self.vault_page();
        if self.passwords.vault.as_ref().map(|v| v.page) != page {
            self.passwords.vault = page.map(|page| {
                Box::new(Vault {
                    page,
                    version: None,
                    rows: Vec::new(),
                    never: Vec::new(),
                    search: LineEdit::default(),
                    focus: Deed::Search,
                    hover: None,
                    top: 0.0,
                    fits: (0.0, 0.0),
                    card: None,
                    bare: None,
                })
            });
            self.dirty = true;
        }
        let Some(had) = self.passwords.vault.as_ref().map(|v| v.version) else { return };
        let made = {
            let store = self.home_store();
            let p = &store.passwords;
            (had != Some(p.version())).then(|| {
                let profile = self.home_profile();
                let all: Vec<(&str, Option<Secret>)> =
                    p.all().iter().map(|e| (e.name.as_str(), p.open(profile, e.id, &e.origin).map(|o| o.1))).collect();
                let marks = strength::marks(&all);
                let row = |(e, marks): (&crate::passwords::Entry, Marks)| Row { id: e.id, origin: e.origin.clone(), name: e.name.clone(), marks };
                let mut rows: Vec<Row> = p.all().iter().zip(marks).map(row).collect();
                rows.sort_by(|a, b| (site(&a.origin), &a.origin, &a.name).cmp(&(site(&b.origin), &b.origin, &b.name)));
                (p.version(), rows, p.never().to_vec())
            })
        };
        let front = self.in_front;
        let size = (self.size.0 as f32 / self.scale, self.size.1 as f32 / self.scale - self.top());
        let Some(v) = self.passwords.vault.as_deref_mut() else { return };
        let fits = std::mem::replace(&mut v.fits, size) == size && made.is_none();
        if let Some((version, rows, never)) = made {
            (v.version, v.rows, v.never, v.bare) = (Some(version), rows, never, None);
            self.dirty = true;
        }
        if let Some(b) = &mut v.bare {
            b.fronted |= front;
            if now >= b.until || b.fronted && !front {
                v.bare = None;
                self.dirty = true;
            }
        }
        if !fits {
            self.fit_vault();
        }
    }

    /// The system knows the user, who wants to see this one.
    pub(super) fn show_password(&mut self, id: u64, password: Secret, now: Instant) {
        if let Some(v) = self.vault_mut().filter(|v| v.card.is_none()) {
            v.bare = Some(Bare { id, password, until: now + SHOWN, fronted: false });
            self.dirty = true;
        }
    }

    fn vault_places(&self, v: &Vault) -> Places {
        let (w, h) = (self.size.0 as f32 / self.scale, self.size.1 as f32 / self.scale);
        let width = (w - 2.0 * PAD).clamp(200.0, WIDTH);
        let left = ((w - width) / 2.0).max(0.0).round();
        let top = self.top() - v.top;
        let mut controls = vec![Control { deed: Deed::Search, label: "Search", area: Rect::new(left, top + 48.0, width, 30.0), look: Look::Text }];
        let mut x = left;
        let mut button = |deed, label: &'static str, y: f32| {
            let wide = self.toolbar.width_of(label) + 24.0;
            controls.push(Control { deed, label, area: Rect::new(x, y, wide, BUTTON), look: Look::Button });
            x += wide + 8.0;
        };
        let usable = { let store = self.home_store(); store.passwords.is_usable() && !store.passwords.is_broken() };
        if usable {
            button(Deed::Add, "Add a password", top + 88.0);
            if self.options.chooser.is_some() {
                button(Deed::Import, "Import\u{2026}", top + 88.0);
            }
        }
        let unlocks = self.options.authenticator.is_some();
        if unlocks && self.options.saver.is_some() && !v.rows.is_empty() {
            button(Deed::Export, "Export\u{2026}", top + 88.0);
        }
        let rows = top + 130.0;
        let mut y = rows;
        for r in v.listed() {
            let bare = v.bare.as_ref().is_some_and(|b| b.id == r.id);
            let acts = [
                (Deed::Show(r.id), if bare { "Hide" } else { "Show" }, unlocks),
                (Deed::Copy(r.id), "Copy", unlocks && self.options.pasteboard.is_some()),
                (Deed::Change(r.id), "Change", true),
                (Deed::Delete(r.id), "Delete", true),
            ];
            let count = acts.iter().filter(|a| a.2).count() as f32;
            let mut x = left + width - count * 62.0;
            for (deed, label, _) in acts.into_iter().filter(|a| a.2) {
                controls.push(Control { deed, label, area: Rect::new(x + 4.0, y + 11.0, 58.0, BUTTON), look: Look::Button });
                x += 62.0;
            }
            y += ENTRY;
        }
        y = y.max(rows + ENTRY);
        let never = y;
        if !v.never.is_empty() {
            y += 40.0;
            for i in 0..v.never.len() {
                controls.push(Control { deed: Deed::AskAgain(i), label: "Ask again", area: Rect::new(left + width - 90.0, y + 3.0, 90.0, BUTTON), look: Look::Button });
                y += NEVER;
            }
        }
        if self.home_store().passwords.is_broken() || !v.rows.is_empty() || !v.never.is_empty() {
            controls.push(Control { deed: Deed::Clear, label: "Delete all", area: Rect::new(left, y + 16.0, 90.0, BUTTON), look: Look::Button });
            y += 16.0 + BUTTON;
        }
        let height = y + 24.0 - top;
        let card = v.card.as_ref().map(|c| {
            controls.clear();
            self.card_places(c, w, h, &mut controls)
        });
        Places { controls, left, width, rows, never, height, card }
    }

    fn card_places(&self, card: &Card, w: f32, h: f32, controls: &mut Vec<Control>) -> Rect {
        let width = (w - 16.0).clamp(200.0, CARD_WIDTH);
        let x = ((w - width) / 2.0).max(0.0).round();
        let height = match card {
            Card::Edit { .. } => 3.0 * 54.0 + 118.0,
            Card::Sure { lines, .. } => 94.0 + lines.len() as f32 * LINE,
            Card::Preview { lines, .. } => 124.0 + lines.len() as f32 * LINE,
        };
        // It is never over the bars, and its buttons are in sight as long as there is room.
        let y = (self.top() + 24.0).min((h - height).max(self.top()));
        let mut at = x + width - PAD;
        let mut button = |deed, label: &'static str, look| {
            let wide = self.toolbar.width_of(label) + 32.0;
            at -= wide;
            let c = Control { deed, label, area: Rect::new(at, y + height - PAD - 30.0, wide, 30.0), look };
            at -= 8.0;
            c
        };
        match card {
            Card::Edit { .. } => {
                let save = button(Deed::Save, "Save", Look::Primary);
                let cancel = button(Deed::Cancel, "Cancel", Look::Button);
                for (i, (deed, label)) in [(Deed::Site, "Site"), (Deed::Name, "User name"), (Deed::Password, "Password")].into_iter().enumerate() {
                    let area = Rect::new(x + PAD, y + 62.0 + i as f32 * 54.0, width - 2.0 * PAD, 28.0);
                    controls.push(Control { deed, label, area, look: Look::Text });
                }
                let area = Rect::new(x + PAD, y + height - PAD - 30.0, self.toolbar.width_of("Make one") + 24.0, 30.0);
                controls.push(Control { deed: Deed::Make, label: "Make one", area, look: Look::Button });
                controls.extend([cancel, save]);
            }
            Card::Preview { plan, replaces, lines } => {
                if !plan.differ.is_empty() {
                    let area = Rect::new(x + PAD, y + 48.0 + lines.len() as f32 * LINE, width - 2.0 * PAD, 22.0);
                    controls.push(Control { deed: Deed::Replace, label: "Replace the saved ones that differ", area, look: Look::Check });
                }
                let works = !plan.new.is_empty() || *replaces;
                let yes = works.then(|| button(Deed::Yes, "Import", Look::Primary));
                controls.push(button(Deed::Cancel, if works { "Cancel" } else { "Close" }, Look::Button));
                controls.extend(yes);
            }
            Card::Sure { yes, .. } => {
                let yes = button(Deed::Yes, *yes, Look::Primary);
                controls.extend([button(Deed::Cancel, "Cancel", Look::Button), yes]);
            }
        }
        Rect::new(x, y, width, height)
    }

    /// What of it is under the pointer.
    fn vault_hit(&self) -> Option<Deed> {
        let v = self.vault()?;
        let (x, y) = self.pointer;
        let hit = |r: Rect| x >= r.x && x < r.right() && y >= r.y && y < r.bottom();
        (y >= self.top()).then(|| self.vault_places(v).controls.into_iter().find(|c| hit(c.area)).map(|c| c.deed)).flatten()
    }

    /// The pointer has moved. Returns whether it is over this page, which nobody else is
    /// told of.
    pub(super) fn point_at_vault(&mut self) -> bool {
        if self.pointer.1 >= self.top() && self.address_input() { return true; }
        if self.pointer.1 < self.top() || self.vault().is_none() {
            return false;
        }
        let hover = self.vault_hit();
        if let Some(v) = self.vault_mut().filter(|v| v.hover != hover) {
            v.hover = hover;
            self.dirty = true;
        }
        true
    }

    /// The primary button went down. Returns whether that was for this page.
    pub(super) fn press_vault(&mut self, now: Instant) -> bool {
        if self.address_press() { return true; }
        if self.pointer.1 < self.top() || self.vault().is_none() {
            return false;
        }
        if let Some(deed) = self.vault_hit() {
            self.vault_act(deed, now);
        }
        true
    }

    /// Nothing is scrolled further than there is something, as the list or the window may have
    /// another size now.
    fn fit_vault(&mut self) {
        let Some(v) = self.vault().filter(|v| v.top > 0.0) else { return };
        let most = (self.vault_places(v).height - v.fits.1).max(0.0);
        if let Some(v) = self.vault_mut().filter(|v| v.top > most) {
            v.top = most;
            self.dirty = true;
        }
    }

    /// Returns whether the wheel was for this page.
    pub(super) fn scroll_vault(&mut self, by: f32) -> bool {
        if self.address_scroll(by) { return true; }
        let Some(height) = self.vault().map(|v| self.vault_places(v).height) else { return false };
        let room = self.size.1 as f32 / self.scale - self.top();
        if let Some(v) = self.vault_mut().filter(|v| v.card.is_none()) {
            v.top = (v.top + by).min(height - room).max(0.0);
            self.dirty = true;
        }
        true
    }

    /// Whether one types into something of this page.
    pub(super) fn vault_takes_text(&self) -> bool {
        !self.in_field() && (self.address_input() || self.vault().is_some_and(|v| v.focus.is_text()))
    }

    /// Text of an input method. Returns whether it was for this page.
    pub(super) fn vault_text(&mut self, text: &str, done: bool) -> bool {
        if self.in_field() {
            return false;
        }
        if self.address_input() {
            if done { self.address_key(&Key::Text(text.into()), Mods::default(), false); }
            return true;
        }
        let Some(v) = self.vault_mut() else { return false };
        if done {
            match v.hidden() {
                Some(h) => h.insert(text),
                None => v.write(|e| e.insert(text)),
            }
            self.dirty = true;
        }
        true
    }

    /// Goes to the field to search in; false if this is another page.
    pub(super) fn search_vault(&mut self) -> bool {
        let Some(v) = self.vault_mut() else { return false };
        if v.card.is_none() {
            v.focus = Deed::Search;
            v.top = 0.0;
            v.search.select_all();
        }
        if std::mem::take(&mut self.focused) {
            self.sync_address();
        }
        self.dirty = true;
        true
    }

    /// A key for the page. Returns whether it is this one.
    pub(super) fn vault_key(&mut self, key: &Key, mods: Mods, again: bool, now: Instant) -> bool {
        if self.address_key(key, mods, again) { return true; }
        let Some(v) = self.vault() else { return false };
        let (focus, has_card) = (v.focus, v.card.is_some());
        let view = (self.size.1 as f32 / self.scale - self.top() - 40.0).max(ENTRY);
        self.dirty = true;
        match key {
            Key::Tab if !mods.primary() => self.step_vault(mods.shift),
            Key::Escape if !again && has_card => self.vault_act(Deed::Cancel, now),
            Key::Escape if !again => {
                if let Some(v) = self.vault_mut() {
                    v.bare = None;
                    v.write(|e| e.set(""));
                }
            }
            Key::Enter if focus.is_text() => {
                if has_card && !again {
                    self.vault_act(Deed::Save, now);
                }
            }
            Key::Enter if !again => self.vault_act(focus, now),
            Key::Text(t) if t == " " && !focus.is_text() => {
                if !again {
                    self.vault_act(focus, now);
                }
            }
            Key::Down if !has_card => {
                self.scroll_vault(super::LINE);
            }
            Key::Up if !has_card => {
                self.scroll_vault(-super::LINE);
            }
            Key::PageDown => {
                self.scroll_vault(view);
            }
            Key::PageUp => {
                self.scroll_vault(-view);
            }
            Key::End if !focus.is_text() => {
                self.scroll_vault(f32::MAX);
            }
            Key::Home if !focus.is_text() => {
                self.scroll_vault(f32::MIN);
            }
            _ => {
                if let Some(v) = self.vault_mut() {
                    if !focus.is_text() && !has_card && !mods.primary() && matches!(key, Key::Text(_)) {
                        v.focus = Deed::Search;
                    }
                    match v.hidden() {
                        Some(h) => h.key(key, mods),
                        None => v.write(|e| type_into(e, key, mods)),
                    }
                }
            }
        }
        true
    }

    /// The keyboard goes on to the next part, which comes into sight.
    fn step_vault(&mut self, back: bool) {
        let Some(v) = self.vault() else { return };
        let places = self.vault_places(v);
        let count = places.controls.len();
        let at = places.controls.iter().position(|c| c.deed == v.focus);
        let next = match (at, back) {
            (None, _) => 0,
            (Some(i), false) => (i + 1) % count,
            (Some(i), true) => (i + count - 1) % count,
        };
        let Some(c) = places.controls.get(next) else { return };
        let (deed, area, bottom) = (c.deed, c.area, self.size.1 as f32 / self.scale);
        if let Some(v) = self.vault_mut() {
            v.focus = deed;
        }
        let over = area.y - PAD - self.top();
        let under = area.bottom() + PAD - bottom;
        if places.card.is_none() && (over < 0.0 || under > 0.0) {
            self.scroll_vault(if over < 0.0 { over } else { under });
        }
    }

    /// Does what this part is for.
    fn vault_act(&mut self, deed: Deed, now: Instant) {
        self.dirty = true;
        let Some(v) = self.vault_mut() else { return };
        v.focus = deed;
        match deed {
            Deed::Search | Deed::Site | Deed::Name | Deed::Password => {}
            Deed::Cancel => v.close_card(),
            Deed::Add => {
                let card = Card::Edit { id: None, site: LineEdit::default(), name: LineEdit::default(), password: Hidden::new(), says: "" };
                v.open_card(card, Deed::Site);
            }
            Deed::Change(id) => {
                let Some((origin, name)) = v.row(id).map(|r| (r.origin.clone(), r.name.clone())) else { return };
                let (mut site, mut edit) = (LineEdit::default(), LineEdit::default());
                site.set(&origin);
                edit.set(&name);
                v.open_card(Card::Edit { id: Some(id), site, name: edit, password: Hidden::new(), says: "" }, Deed::Password);
            }
            Deed::Delete(id) => {
                let Some(line) = v.row(id).map(|r| format!("{} at {}", named(&r.name), r.origin)) else { return };
                let lines = vec![line, "This cannot be undone.".into()];
                v.open_card(Card::Sure { what: Sure::Delete(id), title: "Delete this password?", lines, yes: "Delete" }, Deed::Cancel);
            }
            Deed::Clear => {
                let count = v.rows.len();
                let lines = vec![format!("{count} saved, and the sites that are never asked about."), "This cannot be undone.".into()];
                v.open_card(Card::Sure { what: Sure::Clear, title: "Delete all passwords?", lines, yes: "Delete all" }, Deed::Cancel);
            }
            Deed::Show(id) if v.bare.as_ref().is_some_and(|b| b.id == id) => v.bare = None,
            Deed::Show(id) | Deed::Copy(id) => {
                let Some(origin) = v.row(id).map(|r| r.origin.clone()) else { return };
                self.unlock(if deed == Deed::Copy(id) { Errand::Copy(id, origin) } else { Errand::Show(id, origin) });
            }
            Deed::AskAgain(i) => {
                let Some(site) = v.never.get(i).cloned() else { return };
                let done = self.home_store().passwords.ask_again(self.home_profile(), &site);
                self.tell(if done { "You will be asked again".into() } else { "This could not be saved".into() });
            }
            Deed::Import => self.choose_file(Wanted::Logins),
            Deed::Export => {
                let lines = [
                    "Every password is in the clear in the file. Whoever can",
                    "read it has all of them, also in a backup or a cloud.",
                    "Delete it as soon as you do not need it any more.",
                ];
                let lines = lines.map(str::to_owned).to_vec();
                v.open_card(Card::Sure { what: Sure::Export, title: "Export all passwords?", lines, yes: "Export" }, Deed::Cancel);
            }
            Deed::Replace => {
                if let Some(Card::Preview { replaces, .. }) = &mut v.card {
                    *replaces = !*replaces;
                }
            }
            Deed::Yes if matches!(v.card, Some(Card::Preview { .. })) => self.take_plan(),
            Deed::Make => {
                if let (Some(Card::Edit { password, .. }), Some(new)) = (&mut v.card, generator::password(&FieldRules::default())) {
                    password.set(&new);
                    v.focus = Deed::Password;
                }
            }
            Deed::Save => self.save_card(),
            Deed::Yes => {
                let Some(Card::Sure { what, .. }) = &v.card else { return };
                let what = *what;
                v.close_card();
                let done = match what {
                    Sure::Export => return self.unlock(Errand::Export),
                    Sure::Delete(id) => self.home_store().passwords.remove(self.home_profile(), id),
                    Sure::Clear => self.clear_passwords(),
                };
                self.tell(if done { "Deleted".into() } else { "This could not be deleted".into() });
            }
        }
        self.tend_vault(now);
    }

    fn save_card(&mut self) {
        let Some(v) = self.vault() else { return };
        let Some(Card::Edit { id, site, name, password, .. }) = &v.card else { return };
        let (id, name) = (*id, name.text().to_owned());
        let old = id.and_then(|id| v.row(id)).map(|r| r.origin.clone());
        let typed = Some(Secret::new(&password.0)).filter(|p| !p.is_empty());
        let says = match site_of(site.text()) {
            None => "This is no address that passwords are kept for",
            Some(origin) => {
                let mut store = self.home_store();
                let profile = self.home_profile();
                // A login keeps the password that it has unless there is another one.
                let password = typed.or_else(|| store.passwords.open(profile, id?, &old?).map(|o| o.1));
                match password {
                    None => "The password is missing",
                    Some(_) if store.passwords.at(&origin, &name).is_some_and(|other| Some(other) != id) => "There is already one with this name",
                    Some(p) if store.passwords.replace(profile, id, &origin, &name, &p) => "",
                    Some(_) => "This could not be saved",
                }
            }
        };
        if says.is_empty() {
            self.tell("Password saved".into());
        }
        let Some(v) = self.vault_mut() else { return };
        if says.is_empty() {
            return v.close_card();
        }
        if let Some(Card::Edit { says: old, .. }) = &mut v.card {
            *old = says;
        }
    }

    /// The user has chosen a file: he sees what is in it before anything is saved.
    pub(super) fn preview(&mut self, found: Found) {
        let count = found.logins.len();
        let (mut new, mut differ): (Vec<Login>, Vec<Login>) = (Vec::new(), Vec::new());
        let (mut same, mut twice) = (0usize, 0usize);
        let room = {
            let store = self.home_store();
            let (p, profile) = (&store.passwords, self.home_profile());
            let mut seen: HashSet<(String, String)> = HashSet::new();
            for l in found.logins {
                // The first one counts if a file has several.
                if !seen.insert((l.origin.clone(), l.name.clone())) {
                    twice += 1;
                    continue;
                }
                match p.at(&l.origin, &l.name).map(|id| p.open(profile, id, &l.origin)) {
                    None => new.push(l),
                    Some(Some((_, old))) if old == l.password => same += 1,
                    Some(_) => differ.push(l),
                }
            }
            p.room()
        };
        let lines = [
            (count, format!("{count} in the file")),
            (new.len(), format!("{} new", new.len())),
            (same, format!("{same} saved already")),
            (differ.len(), format!("{} with another password than the saved one", differ.len())),
            (twice, format!("{twice} more than once in the file; the first one counts")),
            (found.left_out, format!("{} left out: no login, or none for a page with https", found.left_out)),
            (found.cut, format!("{} with a note or one-time code, which Leanium does not keep", found.cut)),
            (new.len().saturating_sub(room), format!("There is only room for {room} more")),
        ];
        let mut lines: Vec<String> = lines.into_iter().filter(|l| l.0 > 0).map(|l| l.1).collect();
        lines.push("The file has all of them in the clear: delete it afterwards.".into());
        let Some(v) = self.vault_mut() else {
            return self.tell("Nothing was imported: the list was closed".into());
        };
        v.open_card(Card::Preview { plan: Plan { new, differ }, replaces: false, lines }, Deed::Cancel);
        self.dirty = true;
    }

    /// Saves what the preview has shown.
    fn take_plan(&mut self) {
        let Some(v) = self.vault_mut() else { return };
        let Some(Card::Preview { plan, replaces, .. }) = v.card.take() else { return };
        v.close_card();
        let mut all = plan.new;
        if replaces {
            all.extend(plan.differ);
        }
        let done = self.home_store().passwords.save_all(self.home_profile(), &all, replaces);
        self.tell(match done {
            Some((saved, 0)) => format!("Imported {saved} passwords. Now delete the file"),
            Some((saved, left)) => format!("Imported {saved} passwords, no room for {left}. Now delete the file"),
            None => "Nothing was imported".into(),
        });
    }

    // ----- how it looks -----

    /// The page, to be drawn above the empty one.
    pub(super) fn vault_picture(&self) -> Option<Above> {
        if let Some(picture) = self.address_picture() { return Some(picture); }
        let v = self.vault()?;
        let (w, h) = (self.size.0 as f32 / self.scale, (self.size.1 as f32 / self.scale - self.top()).max(1.0));
        let p = self.vault_places(v);
        let (t, mut l) = (&self.toolbar, DisplayList::new());
        let up = |y: f32| y - self.top();
        l.fill_rect(Rect::new(0.0, 0.0, w, h), t.colors.surface);
        t.text(&mut l, "Passwords", 22.0, p.left, 26.0 - v.top, t.colors.ink);
        let empty = {
            let store = self.home_store();
            let s = &store.passwords;
            if !s.is_usable() {
                Some("This window keeps none.")
            } else if s.is_broken() {
                Some("The saved passwords cannot be read. None are saved or offered until they are deleted.")
            } else if v.rows.is_empty() {
                Some("None are saved.")
            } else {
                v.listed().next().is_none().then_some("Nothing fits.")
            }
        };
        if let Some(text) = empty {
            t.text(&mut l, text, TEXT, p.left, up(p.rows) + ENTRY / 2.0, t.colors.faint);
        }
        let in_sight = |y: f32, height: f32| y + height > 0.0 && y < h;
        let room = (p.width - 4.0 * 62.0 - 8.0).max(40.0);
        for (i, r) in v.listed().enumerate() {
            let y = up(p.rows) + i as f32 * ENTRY;
            if !in_sight(y, ENTRY) {
                continue;
            }
            l.fill_rect(Rect::new(p.left, y, p.width, 1.0), t.colors.field);
            t.text(&mut l, &t.end_of(&r.origin, room), TEXT, p.left, y + 16.0, t.colors.ink);
            l.push_clip_rect(Rect::new(p.left, y, room, ENTRY));
            match v.bare.as_ref().filter(|b| b.id == r.id) {
                Some(b) => plain(t, &mut l, &b.password, p.left, y + 34.0),
                None => {
                    let name = named(&r.name);
                    t.text(&mut l, &name, TEXT, p.left, y + 34.0, t.colors.faint);
                    let says = match (r.marks.weak, r.marks.reused) {
                        (true, true) => "Weak, and used more than once",
                        (true, false) => "Weak",
                        (false, true) => "Used more than once",
                        _ => "",
                    };
                    t.text(&mut l, says, TEXT, p.left + t.width_of(&name) + 12.0, y + 34.0, t.colors.warns);
                }
            }
            l.pop_clip();
        }
        if !v.never.is_empty() {
            t.text(&mut l, "Never saved for", TEXT, p.left, up(p.never) + 24.0, t.colors.ink);
            for (i, site) in v.never.iter().enumerate() {
                let y = up(p.never) + 40.0 + i as f32 * NEVER;
                if in_sight(y, NEVER) {
                    t.text(&mut l, &t.end_of(site, (p.width - 100.0).max(40.0)), TEXT, p.left, y + NEVER / 2.0, t.colors.ink);
                }
            }
        }
        if let (Some(card), Some(area)) = (&v.card, p.card) {
            l.fill_rect(Rect::new(0.0, 0.0, w, h), t.colors.veil);
            let r = Rect::new(area.x, up(area.y), area.width, area.height);
            l.fill_rounded_rect(r, CornerRadii::uniform(10.0), t.colors.surface);
            draw_card(t, &mut l, card, r);
        }
        for c in &p.controls {
            let area = Rect::new(c.area.x, up(c.area.y), c.area.width, c.area.height);
            if in_sight(area.y, area.height) {
                draw_control(t, &mut l, c, area, v, !self.in_field());
            }
        }
        let (pixels, size) = t.picture(&l, w, h, self.scale);
        Some(Above::new((0, self.toolbar_px()), pixels, size.0))
    }

    // ----- for someone who does not see it -----

    /// Tells what is in the page, without any password. Returns what has the keyboard.
    pub(super) fn read_vault(&self, parts: &mut Parts) -> Option<u64> {
        let v = self.vault()?;
        let places = self.vault_places(v);
        let (w, h) = (self.size.0 as f32 / self.scale, self.size.1 as f32 / self.scale);
        let all = Rect::new(0.0, self.top(), w, (h - self.top()).max(0.0));
        let title = match &v.card {
            None => "Passwords",
            Some(Card::Edit { id: None, .. }) => "Add a password",
            Some(Card::Edit { .. }) => "Change a password",
            Some(Card::Sure { title, .. }) => *title,
            Some(Card::Preview { .. }) => "Import passwords",
        };
        let role = if v.card.is_some() { Role::Dialog } else { Role::Region };
        let group = parts.add(0, NUMBERS, role, title, places.card.unwrap_or(all));
        parts.set(v.card.is_some(), state::MODAL);
        let mut said: Vec<String> = Vec::new();
        match &v.card {
            Some(Card::Sure { lines, .. } | Card::Preview { lines, .. }) => said.extend(lines.iter().cloned()),
            Some(Card::Edit { says, .. }) => said.push((*says).to_owned()),
            None => {}
        }
        for (i, line) in said.iter().filter(|l| !l.is_empty()).enumerate().take(16) {
            parts.add(group, NUMBERS + 0x1000_0000 + i as u64, Role::Text, line, places.card.unwrap_or(all));
        }
        for c in places.controls.iter().take(TOLD * 4) {
            let of = match c.deed {
                Deed::Show(id) | Deed::Copy(id) | Deed::Change(id) | Deed::Delete(id) => v.row(id).map(|r| {
                    let weak = if r.marks.weak { ", weak" } else { "" };
                    let reused = if r.marks.reused { ", used more than once" } else { "" };
                    format!("{} {} at {}{weak}{reused}", c.label, named(&r.name), r.origin)
                }),
                Deed::AskAgain(i) => v.never.get(i).map(|n| format!("{} for {n}", c.label)),
                _ => None,
            };
            let role = match c.deed {
                Deed::Search => Role::SearchField,
                Deed::Password => Role::PasswordField,
                Deed::Site | Deed::Name => Role::TextField,
                Deed::Replace => Role::CheckBox,
                _ => Role::Button,
            };
            parts.add(group, c.deed.number(), role, of.as_deref().unwrap_or(c.label), c.area);
            parts.set(true, state::PRESSABLE);
            parts.set(c.deed.is_text(), state::FOCUSABLE);
            parts.set(c.deed == Deed::Replace, state::CHECKABLE);
            parts.set(is_checked(v, c.deed), state::CHECKED);
            match (&v.card, c.deed) {
                (_, Deed::Search) => parts.say(v.search.text()),
                (Some(Card::Edit { site, .. }), Deed::Site) => parts.say(site.text()),
                (Some(Card::Edit { name, .. }), Deed::Name) => parts.say(name.text()),
                _ => {}
            }
        }
        Some(v.focus.number())
    }

    /// Somebody who has it read to him presses this part.
    pub(super) fn press_vault_part(&mut self, number: u64, now: Instant) {
        let Some(v) = self.vault() else { return };
        let deed = self.vault_places(v).controls.iter().map(|c| c.deed).find(|d| d.number() == number);
        if std::mem::take(&mut self.focused) {
            self.sync_address();
        }
        if let Some(deed) = deed {
            self.vault_act(deed, now);
        }
    }
}

/// An origin without what comes before its name, to sort by.
fn site(origin: &str) -> &str {
    let host = origin.split_once("://").map_or(origin, |o| o.1);
    host.strip_prefix("www.").unwrap_or(host)
}

/// Draws a password letter by letter, so that none of the memory for text has all of it.
fn plain(t: &Toolbar, l: &mut DisplayList, password: &Secret, mut x: f32, middle: f32) {
    let mut buffer = [0u8; 4];
    for c in password.expose().chars() {
        let c: &str = c.encode_utf8(&mut buffer);
        t.text(l, c, TEXT, x, middle, t.colors.ink);
        x += t.width_of(c);
    }
    buffer.zeroize();
}

fn draw_card(t: &Toolbar, l: &mut DisplayList, card: &Card, r: Rect) {
    let left = r.x + PAD;
    match card {
        Card::Edit { id, says, .. } => {
            t.text(l, if id.is_some() { "Change a password" } else { "Add a password" }, 16.0, left, r.y + 24.0, t.colors.ink);
            for (i, label) in ["Site", "User name", if id.is_some() { "New password (empty: as it is)" } else { "Password" }].into_iter().enumerate() {
                t.text(l, label, 12.0, left, r.y + 52.0 + i as f32 * 54.0, t.colors.faint);
            }
            t.text(l, says, TEXT, left, r.y + r.height - PAD - 48.0, t.colors.warns);
        }
        Card::Sure { lines, .. } | Card::Preview { lines, .. } => {
            let title = if let Card::Sure { title, .. } = card { *title } else { "Import passwords" };
            t.text(l, title, 16.0, left, r.y + 24.0, t.colors.ink);
            l.push_clip_rect(Rect::new(left, r.y, r.width - 2.0 * PAD, r.height));
            for (i, line) in lines.iter().enumerate() {
                t.text(l, line, TEXT, left, r.y + 52.0 + i as f32 * LINE, t.colors.ink);
            }
            l.pop_clip();
        }
    }
}

fn is_checked(v: &Vault, deed: Deed) -> bool {
    deed == Deed::Replace && matches!(v.card, Some(Card::Preview { replaces: true, .. }))
}

fn draw_control(t: &Toolbar, l: &mut DisplayList, c: &Control, r: Rect, v: &Vault, has_keys: bool) {
    let focused = has_keys && v.focus == c.deed;
    let radius = CornerRadii::uniform(6.0);
    if focused || c.look == Look::Text {
        l.fill_rounded_rect(Rect::new(r.x - 1.5, r.y - 1.5, r.width + 3.0, r.height + 3.0), CornerRadii::uniform(7.5), if focused { t.colors.accent } else { t.colors.edge });
    }
    if c.look == Look::Check {
        let square = Rect::new(r.x + 2.0, r.y + 4.0, 14.0, 14.0);
        l.fill_rounded_rect(r, radius, t.colors.surface);
        l.fill_rounded_rect(square, CornerRadii::uniform(3.0), if is_checked(v, c.deed) { t.colors.accent } else { t.colors.edge });
        if is_checked(v, c.deed) {
            t.centered(l, "\u{2713}", 12.0, square, t.colors.on_accent);
        } else {
            l.fill_rounded_rect(Rect::new(square.x + 1.0, square.y + 1.0, 12.0, 12.0), CornerRadii::uniform(2.0), t.colors.surface);
        }
        return t.text(l, c.label, TEXT, r.x + 24.0, r.y + r.height / 2.0, t.colors.ink);
    }
    if c.look != Look::Text {
        let (back, ink) = if c.look == Look::Primary { (t.colors.accent, t.colors.on_accent) } else { (t.colors.field, t.colors.ink) };
        if focused {
            l.fill_rounded_rect(Rect::new(r.x - 0.5, r.y - 0.5, r.width + 1.0, r.height + 1.0), radius, t.colors.surface);
        }
        l.fill_rounded_rect(r, radius, back);
        if v.hover == Some(c.deed) {
            l.fill_rounded_rect(r, radius, t.colors.hover);
        }
        return t.centered(l, c.label, TEXT, r, ink);
    }
    l.fill_rounded_rect(r, radius, t.colors.surface);
    let dots;
    let (text, caret, selected) = match (&v.card, c.deed) {
        (Some(Card::Edit { password, .. }), Deed::Password) => {
            dots = "\u{2022}".repeat(password.0.chars().count().min(DOTS));
            (dots.as_str(), dots.len(), 0..0)
        }
        (Some(Card::Edit { site, .. }), Deed::Site) => (site.text(), site.caret(), site.selection()),
        (Some(Card::Edit { name, .. }), Deed::Name) => (name.text(), name.caret(), name.selection()),
        _ => (v.search.text(), v.search.caret(), v.search.selection()),
    };
    draw_line(t, l, r, focused, text, caret, selected, c.deed == Deed::Search);
}

pub(super) fn draw_line(t: &Toolbar, l: &mut DisplayList, r: Rect, focused: bool, text: &str, caret: usize, selected: std::ops::Range<usize>, search: bool) {
    let (room, middle) = ((r.width - 16.0).max(0.0), r.y + r.height / 2.0);
    l.push_clip_rect(Rect::new(r.x + 6.0, r.y, room + 4.0, r.height));
    let to = |end: usize| t.width_of(text.get(..end).unwrap_or(text));
    let at = to(caret);
    let x = r.x + 8.0 - (at - room).max(0.0);
    if focused && !selected.is_empty() {
        l.fill_rect(Rect::new(x + to(selected.start), r.y + 5.0, to(selected.end) - to(selected.start), r.height - 10.0), t.colors.selected);
    }
    if text.is_empty() && search {
        t.text(l, "Search", TEXT, x, middle, t.colors.faint);
    }
    t.text(l, text, TEXT, x, middle, t.colors.ink);
    if focused {
        l.fill_rect(Rect::new(x + at, r.y + 6.0, 1.0, r.height - 12.0), t.colors.ink);
    }
    l.pop_clip();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_as_it_is_written() {
        for (text, origin) in [
            ("a.test", "https://a.test"),
            (" https://A.test/login?x=1 ", "https://a.test"),
            ("a.test:8443/x", "https://a.test:8443"),
            ("http://localhost:3000/", "http://localhost:3000"),
        ] {
            assert_eq!(site_of(text).as_deref(), Some(origin), "{text}");
        }
        for bad in ["", "  ", "http://a.test", "ftp://a.test", "javascript://a.test/x", "a b", "data:text/html,x", "file:///x"] {
            assert_eq!(site_of(bad), None, "{bad}");
        }
    }

    #[test]
    fn what_is_typed_stays_where_it_is() {
        let mut h = Hidden::new();
        let at = h.0.as_ptr();
        h.insert(&"\u{e4}".repeat(MAX_PASSWORD));
        assert!(h.0.len() <= MAX_PASSWORD && h.0.as_ptr() == at);
        h.key(&Key::Backspace, Mods::default());
        assert_eq!(h.0.chars().count(), MAX_PASSWORD / 2 - 1);
        h.set(&Secret::new("made\nup"));
        assert!(h.0.as_str() == "madeup" && h.0.as_ptr() == at);
    }

    #[test]
    fn numbers_of_parts_are_their_own() {
        let all = [Deed::Search, Deed::Add, Deed::Cancel, Deed::Show(1), Deed::Copy(1), Deed::Show(2), Deed::AskAgain(0), Deed::AskAgain(1), Deed::Delete(0x00ff_ffff)];
        let numbers: std::collections::HashSet<u64> = all.iter().map(|d| d.number()).collect();
        assert_eq!(numbers.len(), all.len());
        assert!(numbers.iter().all(|n| (NUMBERS + 1..NUMBERS + 0x1000_0000).contains(n)));
    }
}
