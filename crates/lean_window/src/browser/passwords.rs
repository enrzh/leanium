//! Saving and filling in passwords, as far as the user sees it.
//!
//! The question whether to save one is in the bar of the window, where no page can draw, and
//! belongs to the tab, see `asks`: the page that has sent the password is usually gone by then. The list
//! of saved logins is drawn above the page at the field that has the keyboard. The page
//! notices neither: it gets its events as if nothing was there, until the user chooses one.
//! Only then a password is opened, and sent to that page for that field.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lean_ipc::secret::{Secret, Zeroizing};
use lean_paint::Rect;
use lean_shell::security::Origin;
use lean_shell::session::{Command, Login};
use lean_style::Url;

use super::asks::{has_settled, Which, PATIENCE};
use super::files::{self, Wanted};
use super::{menu, vault, Above, Browser};
use crate::generator;
use crate::input::{Key, Mods};
use crate::page::PageId;
use crate::passwords::{allowed, Known};
use crate::ui;

/// Logins in sight.
const ROWS: usize = 8;
/// The least and the most width of the list, in CSS px.
const WIDTH: (f32, f32) = (220.0, 420.0);
/// The least size of a field that gets a list.
const LEAST: (f32, f32) = (20.0, 8.0);
/// A copied password leaves the clipboard after this time.
const COPIED: Duration = Duration::from_secs(60);

/// Has the system ask the user who he is, for the reason given, and waits for that. False if
/// it was not him, or nobody knows.
#[derive(Clone)]
pub struct Authenticator(pub Arc<dyn Fn(&str) -> bool + Send + Sync>);

impl std::fmt::Debug for Authenticator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Authenticator")
    }
}

impl Authenticator {
    /// The one of the system: a fingerprint, or the password of the account.
    pub fn of_system() -> Option<Authenticator> {
        cfg!(target_os = "macos").then(|| Authenticator(Arc::new(lean_sys::authenticate)))
    }
}

/// What the user says to the question whether to save a password.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Save it.
    Save,
    /// Not this time.
    NotNow,
    /// Do not ask for this site any more.
    Never,
}

/// The question whether to save a login.
pub(super) struct Question {
    origin: String,
    name: String,
    password: Secret,
    /// There is another password for this name.
    update: bool,
    /// The saved login that it would replace, as it was when the question came up.
    replaces: Option<u64>,
    pub(super) until: Instant,
    /// Since when it is in sight.
    pub(super) since: Option<Instant>,
}

/// The list of logins for a field.
struct Offer {
    page: PageId,
    field: u32,
    address: bool,
    origin: String,
    /// Their numbers in the store, and their names.
    rows: Vec<(u64, String)>,
    /// The one under the pointer or that the keys have come to, and whether it was those.
    marked: Option<(usize, bool)>,
    /// The first in sight.
    top: usize,
    /// Where it is in the window, and since when.
    place: Rect,
    since: Instant,
    /// The user has come to the field by himself. Else script has led him there, perhaps
    /// while he was about to press some key: then only a click on the list releases a login.
    led: bool,
}

/// What a page has got from the generator and has not sent yet.
pub(super) struct Made {
    page: PageId,
    origin: String,
    password: Secret,
}

/// The entry of the list that stands for a new password; the store never gives this number.
const NEW: u64 = 0;

fn new_name(german: bool) -> &'static str {
    if german { "Neues sicheres Passwort verwenden" } else { "Use a new strong password" }
}

fn login_heading(german: bool) -> &'static str {
    if german { "Passwörter für " } else { "Passwords for " }
}

impl Offer {
    /// How many are in sight.
    fn seen(&self) -> usize {
        self.rows.len().min(ROWS)
    }

    /// Whether the user can have seen it: it has been where it is for a while without any
    /// input. What comes too early has the wait begin again, so that no series of clicks or
    /// keys that was meant for something else gets through.
    fn settled(&mut self, now: Instant) -> bool {
        let settled = has_settled(self.since, now);
        if !settled {
            self.since = now;
        }
        settled
    }
}

/// A user name as the bar and the list have it.
fn named(name: &str) -> String {
    let name = menu::brief(name);
    if name.is_empty() { "(no name)".into() } else { name }
}

/// The origin of an address, `None` if it has none.
fn origin_of(url: &str) -> Option<Origin> {
    Some(Origin::of(&Url::parse(url).ok()?)).filter(|o| !o.is_opaque())
}

/// Whether an address is of the same site as an origin: the scheme and the registrable domain.
fn is_on_site(url: &str, origin: &str) -> bool {
    origin_of(url).zip(origin_of(origin)).is_some_and(|(a, b)| a.same_site(&b))
}

#[derive(Default)]
pub(super) struct State {
    offer: Option<Offer>,
    /// The field for which the user does not want it, or has had it.
    done: Option<(PageId, u32)>,
    /// The system is asking who the user is, for this.
    asking: Option<(Errand, Arc<Mutex<Option<bool>>>)>,
    /// This was copied then.
    copied: Option<(Secret, Instant)>,
    /// `about:passwords`, while it is in front.
    pub(super) vault: Option<Box<vault::Vault>>,
    /// The user chooses a file.
    pub(super) files: files::State,
}

/// What is done once the system knows who the user is: for the login with this number and
/// origin.
pub(super) enum Errand {
    Copy(u64, String),
    Show(u64, String),
    /// All of them into a file.
    Export,
}

impl State {
    /// Whether something of this is drawn above the page.
    pub(super) fn is_drawn(&self) -> bool {
        self.offer.is_some() || self.vault.is_some()
    }
}

impl Browser {
    /// A page has sent a login.
    pub(super) fn heed_login(&mut self, index: usize, login: Login, now: Instant) {
        let used = self.tabs.get(index).and_then(|t| t.shown.as_ref()).is_some_and(|s| s.used);
        // Where the user has been in a private window is not written down, nor asked about.
        if self.is_private() || !used || login.password.is_empty() {
            return;
        }
        let known = {
            let store = self.home_store();
            if !store.passwords.asks(&login.origin) {
                return;
            }
            store.passwords.compare(self.home_profile(), &login.origin, &login.name, &login.password)
        };
        let Login { origin, name, password } = login;
        if let Some(t) = self.tabs.get_mut(index) {
            // One of the generator the user has agreed to already.
            let is_made = t.made.take_if(|m| m.origin == origin && m.password == password).is_some();
            if is_made && known == Known::New {
                t.question = None;
                self.toolbar_dirty = true;
                let saved = self.home_store().passwords.save(self.home_profile(), &origin, &name, &password);
                if saved {
                    return self.tell("New password saved".into());
                }
            }
        }
        let (name, update) = match known {
            Known::Same => (name, None),
            Known::Changed(name) => (name, Some(true)),
            Known::New => (name, Some(false)),
        };
        let replaces = self.home_store().passwords.at(&origin, &name);
        let question = update.map(|update| Question { origin, name, password, update, replaces, until: now + PATIENCE, since: None });
        if let Some(t) = self.tabs.get_mut(index) {
            // The last word counts.
            t.question = question;
            self.toolbar_dirty = true;
        }
    }

    /// The question, if it is in sight.
    fn question(&self) -> Option<&Question> {
        self.tab()?.question.as_ref().filter(|_| self.bar_question() == Some(Which::Password))
    }

    /// The same for the bar.
    pub(super) fn password_state(&self) -> Option<ui::AskState> {
        self.question().map(|q| {
            let elsewhere = origin_of(self.url()).is_none_or(|o| o.to_string() != q.origin);
            ui::AskState { update: q.update, name: named(&q.name), origin: q.origin.clone(), elsewhere }
        })
    }

    /// Answers the question in the tab in front. Returns false if there is none, or what the
    /// user wants cannot be done.
    pub fn answer_password(&mut self, answer: Answer) -> bool {
        if self.question().is_none() {
            return false;
        }
        let Some(mut q) = self.tabs.get_mut(self.active).and_then(|t| t.question.take()) else { return false };
        self.toolbar_dirty = true;
        if answer == Answer::Save {
            // Another tab or window may have saved one with this name since the question came
            // up, which is newer than this one.
            let (now, known) = {
                let store = self.home_store();
                let known = store.passwords.compare(self.home_profile(), &q.origin, &q.name, &q.password);
                (store.passwords.at(&q.origin, &q.name), known)
            };
            if now.is_some() && now != q.replaces && known != Known::Same {
                if q.update {
                    // The same question once more would not tell him why.
                    self.tell("Not saved: a newer password was saved since".into());
                } else {
                    // That is not replaced before the user has read so.
                    (q.update, q.replaces, q.since) = (true, now, None);
                    if let Some(t) = self.tabs.get_mut(self.active) {
                        t.question = Some(q);
                    }
                }
                return false;
            }
        }
        let done = {
            let (mut store, profile) = (self.home_store(), self.home_profile());
            match answer {
                Answer::Save => store.passwords.save(profile, &q.origin, &q.name, &q.password),
                Answer::NotNow => true,
                Answer::Never => store.passwords.never_ask(profile, &q.origin),
            }
        };
        if !done {
            self.tell("This could not be saved".into());
        } else if answer == Answer::Save {
            self.tell("Password saved".into());
        }
        // The list may be another one now.
        self.close_offer();
        done
    }

    /// The origin that the question in sight is about, the name, and whether it is to change
    /// a password there is.
    pub fn password_question(&self) -> Option<(&str, &str, bool)> {
        self.question().map(|q| (q.origin.as_str(), q.name.as_str(), q.update))
    }

    /// When the next question has waited long enough, or a password is to leave the clipboard.
    pub(super) fn passwords_at(&self) -> Option<Instant> {
        let questions = self.tabs.iter().filter_map(|t| t.question.as_ref()).map(|q| q.until);
        questions.chain(self.tabs.iter().flat_map(|t| t.addresses.iter().map(|q| q.until))).chain(self.passwords.copied.as_ref().map(|c| c.1 + COPIED)).chain(self.vault_at()).min()
    }

    /// Brings the question and the list up to date with the pages.
    pub(super) fn tend_passwords(&mut self, now: Instant) {
        let mut gone = false;
        for t in &mut self.tabs {
            // A login often leads from one host of a site to another. On another site it ends:
            // there what it says could be taken for something of the page.
            let at = t.shown.as_ref().map_or("", |s| &s.info.url);
            // The page is gone and nobody has seen it sent a form: it may have done so in its own
            // way, and then only the user can say what is to become of the password.
            let page = t.shown.as_ref().map(|s| s.page.id);
            if let Some(m) = t.made.take_if(|m| page != Some(m.page)).filter(|_| t.question.is_none()) {
                let until = now + PATIENCE;
                t.question = Some(Question { origin: m.origin, name: String::new(), password: m.password, update: false, replaces: None, until, since: None });
                gone = true;
            }
            let count = t.addresses.len();
            t.addresses.retain(|q| now < q.until && is_on_site(at, &q.origin));
            gone |= count != t.addresses.len();
            gone |= t.question.take_if(|q| now >= q.until || !is_on_site(at, &q.origin)).is_some();
        }
        self.toolbar_dirty |= gone;
        self.tend_offer(now);
        self.tend_copy(now);
        self.tend_vault(now);
        self.tend_addresses();
        self.tend_files();
    }

    // ----- the list at a field -----

    pub(super) fn close_offer(&mut self) {
        self.dirty |= self.passwords.offer.take().is_some();
    }

    /// The user does not want the list, or has chosen.
    fn end_offer(&mut self) {
        if let Some(o) = &self.passwords.offer {
            self.passwords.done = Some((o.page, o.field));
        }
        self.close_offer();
    }

    /// The field in front that could get a login: its page, number, origin and place in the
    /// window, and whether the user has led the keyboard there. The origin is what the browser
    /// knows, see `page/remote.rs`.
    fn login_place(&self) -> Option<(PageId, u32, &str, Rect, bool, bool)> {
        let free = self.in_front
            && self.fullscreen().is_none()
            && self.asked().is_none()
            && !self.in_field()
            && !self.has_menu()
            && !self.is_covered()
            && !self.listing;
        let s = self.shown().filter(|s| free && s.used && s.live.popup.is_none())?;
        let login = s.live.new_password.as_ref().map(|n| &n.field).or(s.live.login.as_ref());
        let f = login.or(s.live.address_field.as_ref().filter(|_| !self.is_private()))?;
        let mut r = self.on_screen(f.rect, f.fixed);
        if s.live.login.is_some() && s.live.new_password.is_none() {
            // A choice must show the entire origin, including scheme and port.
            let heading = login_heading(self.home_store().german);
            let width = self.toolbar.width_of(heading) + self.toolbar.width_of(&f.origin) + 20.0;
            if width > WIDTH.1.min(self.size.0 as f32 / self.scale) {
                return None;
            }
            if r.width >= LEAST.0 && r.x + r.width > 0.0 {
                r.width = r.width.max(width);
            }
        }
        let (w, h) = (self.size.0 as f32 / self.scale, self.size.1 as f32 / self.scale);
        let seen = r.width >= LEAST.0 && r.height >= LEAST.1 && r.x < w && r.x + r.width > 0.0 && r.y < h && r.y + r.height > self.top();
        (seen && self.passwords.done != Some((s.page.id, f.number))).then_some((s.page.id, f.number, f.origin.as_str(), r, f.led, login.is_none()))
    }

    /// Where a list is for a field: below it, or above, but never over the bars.
    fn offer_rect(&self, field: Rect, rows: usize) -> Rect {
        let (w, h) = (self.size.0 as f32 / self.scale, self.size.1 as f32 / self.scale);
        let (width, height) = (field.width.clamp(WIDTH.0, WIDTH.1).min(w), (rows + 1) as f32 * ui::ROW);
        let below = field.y + field.height;
        let top = if below + height <= h || field.y - height < self.top() { below.min(h - height) } else { field.y - height };
        Rect::new(field.x.min(w - width).max(0.0), top.max(self.top()), width, height)
    }

    fn tend_offer(&mut self, now: Instant) {
        let Some((page, field, origin, at, led, address)) = self.login_place().map(|(p, f, o, r, l, a)| (p, f, o.to_owned(), r, l, a)) else {
            return self.close_offer();
        };
        let is_it = |o: &Offer| o.page == page && o.field == field && o.origin == origin && o.address == address;
        if !self.passwords.offer.as_ref().is_some_and(is_it) {
            self.close_offer();
            if !allowed(&origin) {
                return;
            }
            let rows = if address { self.home_store().addresses.rows(self.home_profile()) } else { self.offered(&origin) };
            if rows.is_empty() {
                // Not to try again each time to make one that this field does not take.
                if self.shown().is_some_and(|s| s.live.new_password.is_some()) {
                    self.passwords.done = Some((page, field));
                }
                return;
            }
            let place = self.offer_rect(at, rows.len().min(ROWS));
            self.passwords.offer = Some(Offer { page, field, origin, address, rows, marked: None, top: 0, place, since: now, led });
            self.dirty = true;
            return;
        }
        let rows = self.passwords.offer.as_ref().map_or(0, Offer::seen);
        let place = self.offer_rect(at, rows);
        if let Some(o) = self.passwords.offer.as_mut().filter(|o| o.place != place) {
            (o.place, o.since) = (place, now);
            self.dirty = true;
        }
        if let Some(o) = self.passwords.offer.as_mut().filter(|o| o.led != led) {
            (o.led, o.since, o.marked) = (led, now, None);
            self.dirty = true;
        }
    }

    /// What the list for the field in front has. A new password is only offered where it would
    /// be saved, and if one can be made that the field takes.
    fn offered(&self, origin: &str) -> Vec<(u64, String)> {
        let new = self.shown().and_then(|s| s.live.new_password.as_deref());
        let store = self.home_store();
        let mut rows: Vec<(u64, String)> = match new {
            Some(n) if n.sure => Vec::new(),
            _ => store.passwords.of(origin).map(|e| (e.id, e.name.clone())).collect(),
        };
        if !self.is_private() && new.is_some_and(|n| store.passwords.asks(origin) && generator::password(&n.rules).is_some()) {
            rows.push((NEW, new_name(store.german).into()));
        }
        rows
    }

    /// The user wants a new password in this field. It is made now, and kept until the form is
    /// sent.
    fn release_new(&mut self, field: u32, origin: String) -> bool {
        let rules = self.shown().and_then(|s| s.live.new_password.as_deref()).map(|n| n.rules.clone());
        let Some(password) = rules.and_then(|r| generator::password(&r)) else { return false };
        let Some(t) = self.tabs.get_mut(self.active) else { return false };
        let Some(s) = &t.shown else { return false };
        t.made = Some(Made { page: s.page.id, origin, password: password.clone() });
        s.page.send(Command::FillNew { field, password });
        true
    }

    /// What is under the pointer: something of the list, and which entry.
    fn offer_row(&self) -> Option<Option<usize>> {
        let o = self.passwords.offer.as_ref()?;
        let (x, y) = (self.pointer.0 - o.place.x, self.pointer.1 - o.place.y);
        let inside = x >= 0.0 && y >= 0.0 && x < o.place.width && y < o.place.height && self.pointer.1 >= self.top();
        let row = (y.max(0.0) / ui::ROW) as usize;
        // The first line only says what this is.
        inside.then(|| row.checked_sub(1).filter(|r| *r < o.seen()).map(|r| r + o.top))
    }

    /// The pointer has moved. The page is told as always.
    pub(super) fn point_at_offer(&mut self) {
        let row = self.offer_row().flatten();
        let Some(o) = &mut self.passwords.offer else { return };
        // What the keys have marked stays until the pointer comes to something.
        if row.is_some() || o.marked.is_some_and(|m| !m.1) {
            let marked = row.map(|r| (r, false));
            self.dirty |= std::mem::replace(&mut o.marked, marked) != marked;
        }
    }

    /// The primary button went down. Returns whether that was for the list.
    pub(super) fn press_offer(&mut self, now: Instant) -> bool {
        let row = self.offer_row();
        // It is where the field was when it was drawn last, and has been there for a while.
        let same = self.login_place().zip(self.passwords.offer.as_ref()).is_some_and(|(at, o)| self.offer_rect(at.3, o.seen()) == o.place);
        // Clicks beside it count too: the next one may be on it.
        let settled = self.passwords.offer.as_mut().is_some_and(|o| o.settled(now)) && same;
        let Some(row) = row else { return false };
        if let Some(row) = row.filter(|_| settled) {
            self.release_login(row);
        }
        true
    }

    /// A key while the list is there. Returns whether it was for the list.
    pub(super) fn offer_key(&mut self, key: &Key, mods: Mods, again: bool, now: Instant) -> bool {
        let Some(settled) = self.passwords.offer.as_mut().map(|o| o.settled(now)) else { return false };
        if mods.shift || mods.ctrl || mods.alt || mods.meta {
            return false;
        }
        let Some(o) = &mut self.passwords.offer else { return false };
        // The page gets these as if there was no list.
        if !o.led && matches!(key, Key::Down | Key::Up | Key::Enter) {
            return false;
        }
        let last = o.rows.len().saturating_sub(1);
        let to = match (key, o.marked) {
            // Nobody can have seen the list. Enter too: Down before it has marked nothing.
            (Key::Down | Key::Up | Key::Enter, _) if !settled => return true,
            (Key::Down, None) => 0,
            (Key::Down, Some((at, _))) => at.saturating_add(1).min(last),
            (Key::Up, None) => last,
            (Key::Up, Some((at, _))) => at.saturating_sub(1),
            // Without a choice of the keys Enter sends the form, as always.
            (Key::Enter, Some((row, true))) => {
                if !again {
                    self.release_login(row);
                }
                return true;
            }
            (Key::Escape, _) => {
                self.end_offer();
                return true;
            }
            // The user types the name or the password himself.
            (Key::Text(_), _) => {
                self.end_offer();
                return false;
            }
            _ => return false,
        };
        o.marked = Some((to, true));
        o.top = o.top.clamp((to + 1).saturating_sub(ROWS), to);
        self.dirty = true;
        true
    }

    /// The user has chosen a login: the one moment at which a page gets a password. All is
    /// checked once more with what the browser knows of the page now.
    fn release_login(&mut self, row: usize) -> bool {
        let same = self.login_place().zip(self.passwords.offer.as_ref()).is_some_and(|(at, o)| at.0 == o.page && at.1 == o.field && at.2 == o.origin && at.5 == o.address);
        let chosen = self.passwords.offer.as_ref().filter(|_| same).and_then(|o| Some((o.rows.get(row)?.0, o.field, o.origin.clone(), o.address)));
        self.end_offer();
        let Some((id, field, origin, address)) = chosen.filter(|c| allowed(&c.2)) else { return false };
        if address {
            let Some(a) = self.home_store().addresses.get(self.home_profile(), id) else { return false };
            let Some(s) = self.shown() else { return false };
            s.page.send(Command::FillAddress(field, Box::new(a)));
            return true;
        }
        if id == NEW {
            return self.release_new(field, origin);
        }
        let found = self.home_store().passwords.open(self.home_profile(), id, &origin);
        match (found, self.shown()) {
            (Some((name, password)), Some(s)) => {
                s.page.send(Command::Fill { field, name, password });
                true
            }
            _ => false,
        }
    }

    /// The list, to be drawn above the page.
    pub(super) fn offer_picture(&self) -> Option<Above> {
        let o = self.passwords.offer.as_ref()?;
        let head = if o.address {
            if self.home_store().german { "Adresse für " } else { "Address for " }
        } else if o.rows.iter().all(|r| r.0 == NEW) {
            if self.home_store().german { "Neues Passwort für " } else { "New password for " }
        } else { login_heading(self.home_store().german) };
        let room = o.place.width - 2.0 * ui::INSET - self.toolbar.width_of(head);
        let mut rows = vec![(format!("{head}{}", self.toolbar.end_of(&o.origin, room)), false)];
        rows.extend(o.rows.iter().skip(o.top).take(ROWS).map(|r| {
            (named(&r.1), true)
        }));
        let marked = o.marked.map_or(usize::MAX, |m| m.0.saturating_sub(o.top) + 1);
        let (pixels, size) = self.toolbar.list(&rows, (marked, 0), rows.len(), o.place.width, self.scale);
        let px = |v: f32| (v * self.scale).round() as i32;
        Some(Above::new((px(o.place.x), px(o.place.y)), pixels, size.0))
    }

    /// The names in the list and where it is in the window (CSS px), while it is there. The
    /// first entry is one [`ui::ROW`] below the top.
    pub fn password_offer(&self) -> Option<(Vec<&str>, Rect)> {
        self.passwords.offer.as_ref().map(|o| (o.rows.iter().map(|r| r.1.as_str()).collect(), o.place))
    }

    /// The first entry of the list in sight, and the one that the keys have come to.
    pub(super) fn offer_marked(&self) -> (usize, Option<usize>) {
        let offer = self.passwords.offer.as_ref();
        offer.map_or((0, None), |o| (o.top, o.marked.filter(|m| m.1).map(|m| m.0)))
    }

    // ----- the settings -----

    /// Deletes all passwords and the sites that are never asked about. That is a choice of
    /// its own, beside [`clear_data`](Self::clear_data).
    pub fn clear_passwords(&mut self) -> bool {
        let done = self.home_store().passwords.clear(self.home_profile());
        self.tabs.iter_mut().for_each(|t| t.question = None);
        self.toolbar_dirty = true;
        self.close_offer();
        done
    }

    /// What `about:settings` can do. Returns whether it was something of that.
    pub(super) fn change_passwords(&mut self, key: &str, value: &str) -> bool {
        if key != "clear-passwords" || value != "yes" {
            return false;
        }
        let done = self.clear_passwords();
        self.tell(if done { "Deleted".into() } else { "This could not be deleted".into() });
        true
    }

    /// Asks the system who the user is, which takes as long as it takes, and then does that.
    pub(super) fn unlock(&mut self, errand: Errand) {
        let Some(ask) = self.options.authenticator.clone() else { return };
        if self.passwords.asking.as_ref().is_some_and(|a| Arc::strong_count(&a.1) > 1) {
            return;
        }
        let why = match &errand {
            Errand::Copy(_, origin) => format!("copy the password for {origin}"),
            Errand::Show(_, origin) => format!("show the password for {origin}"),
            Errand::Export => "export all saved passwords".into(),
        };
        let answer = Arc::new(Mutex::new(None));
        self.passwords.asking = Some((errand, answer.clone()));
        let waker = self.waker.clone();
        let _ = std::thread::Builder::new().name("authenticate".into()).spawn(move || {
            let yes = (ask.0)(&why);
            *answer.lock().unwrap_or_else(PoisonError::into_inner) = Some(yes);
            drop(answer);
            waker();
        });
    }

    fn tend_copy(&mut self, now: Instant) {
        let answer = self.passwords.asking.as_ref().and_then(|a| a.1.lock().unwrap_or_else(PoisonError::into_inner).take());
        if let Some((errand, yes)) = answer.and_then(|yes| self.passwords.asking.take().map(|a| (a.0, yes))) {
            self.run(errand, yes, now);
        }
        if self.passwords.copied.as_ref().is_some_and(|c| now >= c.1 + COPIED) {
            self.take_back_copy();
        }
    }

    /// The system has answered whether it was the user.
    fn run(&mut self, errand: Errand, yes: bool, now: Instant) {
        let open = |id: u64, origin: &str| {
            let found = if yes { self.home_store().passwords.open(self.home_profile(), id, origin) } else { None };
            found.map(|(_, password)| password)
        };
        match errand {
            Errand::Copy(id, origin) => {
                let put = |p: &Secret| self.options.pasteboard.as_ref().is_some_and(|b| (b.put_secret)(p.expose()));
                let copied = open(id, &origin).filter(put);
                self.tell(if copied.is_some() { "Password copied for a minute".into() } else { "Not copied".into() });
                if let Some(password) = copied {
                    self.passwords.copied = Some((password, now));
                }
            }
            Errand::Show(id, origin) => match open(id, &origin) {
                Some(password) => self.show_password(id, password, now),
                None => self.tell("Not shown".into()),
            },
            Errand::Export if yes => self.choose_file(Wanted::Export),
            Errand::Export => self.tell("Not exported".into()),
        }
    }

    /// Takes a copied password off the clipboard, unless something else was copied since. Also
    /// when the browser ends, as nobody would do it later.
    pub(super) fn take_back_copy(&mut self) {
        let Some((password, _)) = self.passwords.copied.take() else { return };
        let Some(board) = &self.options.pasteboard else { return };
        if *Zeroizing::new((board.text)()) == password.expose() {
            (board.put_secret)("");
        }
    }
}

#[cfg(test)]
mod tests {
    use lean_net::{Profile, ProfileOptions};

    use super::*;
    use crate::clipboard::Pasteboard;
    use crate::Options;

    #[test]
    fn login_heading_in_both_languages() {
        assert_eq!(login_heading(true), "Passwörter für ");
        assert_eq!(login_heading(false), "Passwords for ");
        assert_eq!(new_name(true), "Neues sicheres Passwort verwenden");
    }

    #[test]
    fn a_question_stays_on_its_site() {
        let login = "https://login.example.com";
        for url in ["https://login.example.com/in", "https://www.example.com/", "https://example.com:8443/x"] {
            assert!(is_on_site(url, login), "{url}");
        }
        for url in ["https://example.org/", "https://example.com.evil.test/", "http://www.example.com/", "data:text/html,x", "about:blank", ""] {
            assert!(!is_on_site(url, login), "{url}");
        }
        assert!(is_on_site("https://www.a.co.uk/", "https://a.co.uk"));
        assert!(!is_on_site("https://b.co.uk/", "https://a.co.uk"));
    }

    #[test]
    fn a_copied_password_leaves_with_the_browser() {
        let dir = std::env::temp_dir().join(format!("lean_window-copied-{}", std::process::id()));
        for (other, late, left) in [(None, false, ""), (None, true, ""), (Some("mine"), false, "mine"), (Some("mine"), true, "mine")] {
            let _ = std::fs::remove_dir_all(&dir);
            // Not that of the user.
            let board = Arc::new(Mutex::new(String::from("before")));
            let (from, to) = (board.clone(), board.clone());
            let pasteboard = Pasteboard {
                formats: None,
                put_formats: None,
                text: Arc::new(move || from.lock().unwrap().clone()),
                put_text: Arc::new(|_| false),
                put_picture: Arc::new(|_| false),
                put_secret: Arc::new(move |text| {
                    *to.lock().unwrap() = text.to_owned();
                    true
                }),
            };
            let options = Options {
                profile: Some(Profile::open_with_key(&dir, ProfileOptions::default(), [3; 32]).unwrap()),
                pasteboard: Some(pasteboard),
                authenticator: Some(Authenticator(Arc::new(|_| true))),
                ..Options::default()
            };
            let mut b = Browser::new(options, (300, 200), 1.0, Arc::new(|| {}));
            assert!(b.store().passwords.save(b.shared.client.profile(), "https://a.test", "me", &Secret::new("made up")));
            let id = b.store().passwords.all()[0].id;
            b.unlock(Errand::Copy(id, "https://a.test".into()));
            let start = Instant::now();
            while *board.lock().unwrap() == "before" {
                assert!(start.elapsed() < Duration::from_secs(20));
                std::thread::sleep(Duration::from_millis(2));
                b.tend_copy(start);
            }
            // It is taken back even if the login is not there any more.
            assert!(!late || b.store().passwords.remove(b.shared.client.profile(), id));
            assert_eq!(*board.lock().unwrap(), "made up");
            if let Some(other) = other {
                *board.lock().unwrap() = other.to_owned();
            }
            if late {
                b.tend_copy(start + COPIED);
                assert_eq!(*board.lock().unwrap(), left);
            }
            drop(b);
            assert_eq!(*board.lock().unwrap(), left);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
