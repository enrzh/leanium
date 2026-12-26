//! Saving and filling in passwords, as far as the user sees it.
//!
//! The question whether to save one is in the bar of the window, where no page can draw, and
//! belongs to the tab: the page that has sent the password is usually gone by then. The list
//! of saved logins is drawn above the page at the field that has the keyboard. The page
//! notices neither: it gets its events as if nothing was there, until the user chooses one.
//! Only then a password is opened, and sent to that page for that field.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lean_ipc::secret::Secret;
use lean_paint::Rect;
use lean_shell::session::{Command, Login};

use super::{menu, Above, Browser};
use crate::clipboard;
use crate::input::{Key, Mods};
use crate::page::PageId;
use crate::passwords::{allowed, Known};
use crate::ui::{self, Zone};

/// A question that nobody answers goes, and the password with it.
const PATIENCE: Duration = Duration::from_secs(120);
/// What has just come up was not what the user wanted to click.
const SETTLES: Duration = Duration::from_millis(500);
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
    until: Instant,
    /// Since when it is in sight.
    since: Option<Instant>,
}

/// The list of logins for a field.
struct Offer {
    page: PageId,
    field: u32,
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

fn has_settled(since: Instant, now: Instant) -> bool {
    now.saturating_duration_since(since) >= SETTLES
}

#[derive(Default)]
pub(super) struct State {
    offer: Option<Offer>,
    /// The field for which the user does not want it, or has had it.
    done: Option<(PageId, u32)>,
    /// The system is asking who the user is, for this login.
    asking: Option<(u64, String, Arc<Mutex<Option<bool>>>)>,
    /// This login was copied then.
    copied: Option<(u64, String, Instant)>,
}

impl State {
    pub(super) fn has_offer(&self) -> bool {
        self.offer.is_some()
    }
}

impl Browser {
    /// A page has sent a login.
    pub(super) fn heed_login(&mut self, index: usize, login: Login, now: Instant) {
        let used = self.tabs.get(index).and_then(|t| t.shown.as_ref()).is_some_and(|s| s.used);
        if !used || login.password.is_empty() {
            return;
        }
        let known = {
            let store = self.store();
            if !store.passwords.asks(&login.origin) {
                return;
            }
            store.passwords.compare(self.shared.client.profile(), &login.origin, &login.name, &login.password)
        };
        let Login { origin, name, password } = login;
        let (name, update) = match known {
            Known::Same => (name, None),
            Known::Changed(name) => (name, Some(true)),
            Known::New => (name, Some(false)),
        };
        let question = update.map(|update| Question { origin, name, password, update, until: now + PATIENCE, since: None });
        if let Some(t) = self.tabs.get_mut(index) {
            // The last word counts.
            t.question = question;
            self.toolbar_dirty = true;
        }
    }

    /// The question, if it is in sight: it is in the place of the address.
    fn question(&self) -> Option<&Question> {
        let free = !self.focused && self.find.is_none() && self.fullscreen().is_none();
        self.tab()?.question.as_ref().filter(|_| free)
    }

    /// The same for the bar.
    pub(super) fn question_state(&self) -> Option<ui::AskState> {
        self.question().map(|q| ui::AskState { update: q.update, origin: q.origin.clone() })
    }

    /// The primary button went down. Returns whether that was for the question.
    pub(super) fn press_question(&mut self, now: Instant) -> bool {
        let (x, y) = self.pointer;
        if self.question().is_none() || self.zone_at(x, y) != Some(Zone::UrlBar) {
            return false;
        }
        let settled = self.question().and_then(|q| q.since).is_some_and(|s| has_settled(s, now));
        if !settled {
            // As with the list, see `Offer::settled`.
            if let Some(q) = self.tabs.get_mut(self.active).and_then(|t| t.question.as_mut()) {
                q.since = Some(now);
            }
        }
        let width = self.size.0 as f32 / self.scale - if self.downloads.is_empty() { 0.0 } else { ui::BUTTON };
        if let Some(answer) = ui::answer_at(width, x).filter(|_| settled) {
            self.answer_password(answer);
        }
        true
    }

    /// Answers the question in the tab in front. Returns false if there is none, or what the
    /// user wants cannot be done.
    pub fn answer_password(&mut self, answer: Answer) -> bool {
        if self.question().is_none() {
            return false;
        }
        let Some(q) = self.tabs.get_mut(self.active).and_then(|t| t.question.take()) else { return false };
        self.toolbar_dirty = true;
        let done = {
            let (mut store, profile) = (self.store(), self.shared.client.profile());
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
        questions.chain(self.passwords.copied.as_ref().map(|c| c.2 + COPIED)).min()
    }

    /// Brings the question and the list up to date with the pages.
    pub(super) fn tend_passwords(&mut self, now: Instant) {
        let mut gone = false;
        for t in &mut self.tabs {
            gone |= t.question.take_if(|q| now >= q.until).is_some();
        }
        self.toolbar_dirty |= gone;
        let seen = self.question().is_some();
        if let Some(q) = self.tabs.get_mut(self.active).and_then(|t| t.question.as_mut()) {
            if q.since.is_some() != seen {
                q.since = seen.then_some(now);
                self.toolbar_dirty = true;
            }
        }
        self.tend_offer(now);
        self.tend_copy(now);
    }

    // ----- the list at a field -----

    fn close_offer(&mut self) {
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
    fn login_place(&self) -> Option<(PageId, u32, &str, Rect, bool)> {
        let free = self.in_front
            && self.fullscreen().is_none()
            && self.asked().is_none()
            && !self.in_field()
            && !self.has_menu()
            && !self.listing;
        let s = self.shown().filter(|s| free && s.used && s.live.popup.is_none())?;
        let f = s.live.login.as_ref()?;
        let (dx, dy) = if f.fixed { (0.0, 0.0) } else { s.scroll.offset() };
        let by = self.enlarged();
        let r = Rect::new((f.rect.x - dx) * by, (f.rect.y - dy) * by + ui::HEIGHT, f.rect.width * by, f.rect.height * by);
        let (w, h) = (self.size.0 as f32 / self.scale, self.size.1 as f32 / self.scale);
        let seen = r.width >= LEAST.0 && r.height >= LEAST.1 && r.x < w && r.x + r.width > 0.0 && r.y < h && r.y + r.height > ui::HEIGHT;
        (seen && self.passwords.done != Some((s.page.id, f.number))).then_some((s.page.id, f.number, f.origin.as_str(), r, f.led))
    }

    /// Where a list is for a field: below it, or above, but never over the bars.
    fn offer_rect(&self, field: Rect, rows: usize) -> Rect {
        let (w, h) = (self.size.0 as f32 / self.scale, self.size.1 as f32 / self.scale);
        let (width, height) = (field.width.clamp(WIDTH.0, WIDTH.1).min(w), (rows + 1) as f32 * ui::ROW);
        let below = field.y + field.height;
        let top = if below + height <= h || field.y - height < ui::HEIGHT { below.min(h - height) } else { field.y - height };
        Rect::new(field.x.min(w - width).max(0.0), top.max(ui::HEIGHT), width, height)
    }

    fn tend_offer(&mut self, now: Instant) {
        let Some((page, field, origin, at, led)) = self.login_place().map(|(p, f, o, r, l)| (p, f, o.to_owned(), r, l)) else {
            return self.close_offer();
        };
        let is_it = |o: &Offer| o.page == page && o.field == field && o.origin == origin;
        if !self.passwords.offer.as_ref().is_some_and(is_it) {
            self.close_offer();
            if !allowed(&origin) {
                return;
            }
            let rows: Vec<(u64, String)> = self.store().passwords.of(&origin).map(|e| (e.id, e.name.clone())).collect();
            if rows.is_empty() {
                return;
            }
            let place = self.offer_rect(at, rows.len().min(ROWS));
            self.passwords.offer = Some(Offer { page, field, origin, rows, marked: None, top: 0, place, since: now, led });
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

    /// What is under the pointer: something of the list, and which entry.
    fn offer_row(&self) -> Option<Option<usize>> {
        let o = self.passwords.offer.as_ref()?;
        let (x, y) = (self.pointer.0 - o.place.x, self.pointer.1 - o.place.y);
        let inside = x >= 0.0 && y >= 0.0 && x < o.place.width && y < o.place.height && self.pointer.1 >= ui::HEIGHT;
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
            // Nobody can have seen the list. Without a choice Enter is for the page, see below.
            (Key::Down | Key::Up, _) | (Key::Enter, Some((_, true))) if !settled => return true,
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
        let same = self.login_place().zip(self.passwords.offer.as_ref()).is_some_and(|(at, o)| at.0 == o.page && at.1 == o.field && at.2 == o.origin);
        let chosen = self.passwords.offer.as_ref().filter(|_| same).and_then(|o| Some((o.rows.get(row)?.0, o.field, o.origin.clone())));
        self.end_offer();
        let Some((id, field, origin)) = chosen.filter(|c| allowed(&c.2)) else { return false };
        let found = self.store().passwords.open(self.shared.client.profile(), id, &origin);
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
        let head = "Passwords for ";
        let room = o.place.width - 14.0 - self.toolbar.width_of(head);
        let mut rows = vec![(format!("{head}{}", self.toolbar.end_of(&o.origin, room)), false)];
        rows.extend(o.rows.iter().skip(o.top).take(ROWS).map(|r| {
            let name = menu::brief(&r.1);
            (if name.is_empty() { "(no name)".into() } else { name }, true)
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

    // ----- the settings -----

    /// Deletes all passwords and the sites that are never asked about. That is a choice of
    /// its own, beside [`clear_data`](Self::clear_data).
    pub fn clear_passwords(&mut self) -> bool {
        let done = self.store().passwords.clear(self.shared.client.profile());
        self.tabs.iter_mut().for_each(|t| t.question = None);
        self.toolbar_dirty = true;
        self.close_offer();
        done
    }

    /// What the list in `about:settings` can do. Returns whether it was something of that.
    pub(super) fn change_passwords(&mut self, key: &str, value: &str) -> bool {
        let id = value.parse::<u64>().ok();
        let done = match (key, id) {
            ("delete-password", Some(id)) => self.store().passwords.remove(self.shared.client.profile(), id),
            ("ask-again", _) => self.store().passwords.ask_again(self.shared.client.profile(), value),
            ("clear-passwords", _) if value == "yes" => self.clear_passwords(),
            ("copy-password", Some(id)) => {
                self.copy_password(id);
                return true;
            }
            _ => return false,
        };
        self.close_offer();
        self.tell(if done { "Deleted".into() } else { "This could not be deleted".into() });
        true
    }

    /// Asks the system who the user is, which takes as long as it takes.
    fn copy_password(&mut self, id: u64) {
        let Some(ask) = self.options.authenticator.clone() else { return };
        if self.passwords.asking.as_ref().is_some_and(|a| Arc::strong_count(&a.2) > 1) {
            return;
        }
        let origin = self.store().passwords.all().iter().find(|e| e.id == id).map(|e| e.origin.clone());
        let Some(origin) = origin else { return };
        let answer = Arc::new(Mutex::new(None));
        self.passwords.asking = Some((id, origin.clone(), answer.clone()));
        let waker = self.waker.clone();
        let _ = std::thread::Builder::new().name("authenticate".into()).spawn(move || {
            let yes = (ask.0)(&format!("copy the password for {origin}"));
            *answer.lock().unwrap_or_else(PoisonError::into_inner) = Some(yes);
            drop(answer);
            waker();
        });
    }

    fn tend_copy(&mut self, now: Instant) {
        let answer = self.passwords.asking.as_ref().and_then(|a| a.2.lock().unwrap_or_else(PoisonError::into_inner).take());
        if let Some((id, origin, yes)) = answer.and_then(|yes| self.passwords.asking.take().map(|a| (a.0, a.1, yes))) {
            let found = if yes { self.store().passwords.open(self.shared.client.profile(), id, &origin) } else { None };
            if let Some((_, password)) = &found {
                clipboard::write(password.expose());
                self.passwords.copied = Some((id, origin, now));
            }
            self.tell(if found.is_some() { "Password copied for a minute".into() } else { "Not copied".into() });
        }
        if let Some((id, origin, _)) = self.passwords.copied.take_if(|c| now >= c.2 + COPIED) {
            // Only if nothing else was copied since.
            let found = self.store().passwords.open(self.shared.client.profile(), id, &origin);
            if found.is_some_and(|(_, p)| Secret::new(&clipboard::read()) == p) {
                clipboard::clear();
            }
        }
    }
}
