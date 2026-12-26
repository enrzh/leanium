//! Asking the user for what a page may not do by itself: read the clipboard, and show
//! notifications.
//!
//! The question is in the bar of the window, where no page can draw. It belongs to one page
//! and goes with it. A page can ask only just after the user has done something in it, and
//! gets one answer for that; also with an answer that is kept, each look at the clipboard
//! needs a click of its own. The origin is what the browser knows, see `page/remote.rs`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_ipc::act::{MAX_NOTICE, MAX_PASTE};
use lean_shell::security::{Permission, PermissionAsk, WantsPermission};
use lean_shell::session::Command;

use super::{Browser, ACTIVATION};
use crate::page::{PageId, Shared};
use crate::permissions::Kind;
use crate::ui::{self, Zone};

/// A question that nobody answers goes.
const PATIENCE: Duration = Duration::from_secs(120);
/// What has just come up was not what the user wanted to click.
const SETTLES: Duration = Duration::from_millis(500);
/// Most notifications in [`NOTICES_PER`], of all pages.
const NOTICES: usize = 10;
const NOTICES_PER: Duration = Duration::from_secs(60);

/// Shows a notification: the origin it is from, its title and its text. Called by the thread
/// of the window, so it must not wait.
#[derive(Clone)]
pub struct Notifier(pub Arc<dyn Fn(&str, &str, &str) + Send + Sync>);

impl std::fmt::Debug for Notifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Notifier")
    }
}

impl Notifier {
    /// That of the system, by its script tool: the way of an app itself needs a signature
    /// that stays the same. They are shown as from the script tool, and say nothing when they
    /// are clicked.
    pub fn of_system() -> Option<Notifier> {
        // The first character of each is there so that nothing looks like an option.
        const SCRIPT: &str = "on run argv
display notification (text 2 thru -1 of item 3 of argv) with title (text 2 thru -1 of item 2 of argv) subtitle (text 2 thru -1 of item 1 of argv)
end run";
        cfg!(target_os = "macos").then(|| {
            Notifier(Arc::new(|origin, title, body| {
                let args = [origin, title, body].map(|t| {
                    let plain: String = t.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
                    // There has to be something after the first character.
                    format!(".{}", if plain.is_empty() { " " } else { &plain })
                });
                let _ = std::thread::Builder::new().name("notify".into()).spawn(move || {
                    let _ = std::process::Command::new("/usr/bin/osascript").args(["-e", SCRIPT]).args(args).output();
                });
            }))
        })
    }
}

/// The question of a page.
pub(super) struct Question {
    page: PageId,
    number: u32,
    kind: Kind,
    origin: String,
    until: Instant,
    /// Since when it is in sight.
    since: Option<Instant>,
}

/// When notifications were shown lately.
#[derive(Default)]
pub(super) struct State(Vec<Instant>);

/// What a page gets if the user has not decided.
fn undecided(kind: Kind) -> Option<String> {
    (kind == Kind::Notifications).then(|| "default".into())
}

impl Shared {
    /// What a page of this origin is told of notifications when it comes.
    pub(crate) fn notifications(&self, origin: &str) -> Permission {
        if !self.notifies {
            return Permission::Denied;
        }
        self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner).permissions.of(origin, Kind::Notifications)
    }
}

impl Browser {
    /// A page wants something. It gets an answer in any case.
    pub(super) fn heed_wish(&mut self, index: usize, from_loading: bool, wish: WantsPermission, now: Instant) {
        let WantsPermission { number, origin, ask } = wish;
        let kind = match ask {
            PermissionAsk::ReadClipboard => Kind::Clipboard,
            PermissionAsk::Notifications => Kind::Notifications,
            PermissionAsk::Notify { title, body } => {
                let shown = self.notify(&origin, &title, &body, now);
                return self.answer_wish(index, from_loading, number, shown.then(String::new));
            }
        };
        let (front, since) = (index == self.active && self.in_front, self.in_front_since);
        let shown = self.tabs.get_mut(index).and_then(|t| t.shown.as_mut()).filter(|_| !from_loading);
        // What was clicked before the user went elsewhere does not count.
        let touched = shown.and_then(|s| Some((s.page.id, s.touched.take()?)));
        let touched = touched.filter(|(_, at)| front && *at >= since && now.saturating_duration_since(*at) < ACTIVATION);
        let Some((page, _)) = touched else { return self.answer_wish(index, from_loading, number, undecided(kind)) };
        let may = match kind {
            Kind::Notifications if self.options.notifier.is_none() => Permission::Denied,
            Kind::Clipboard if self.options.pasteboard.is_none() => Permission::Denied,
            _ => self.store().permissions.of(&origin, kind),
        };
        if may != Permission::Ask {
            let answer = self.decided(kind, may == Permission::Granted);
            return self.answer_wish(index, false, number, answer);
        }
        let waits = self.tabs.get(index).and_then(|t| t.wish.as_ref()).is_some_and(|q| q.page == page);
        if waits {
            return self.answer_wish(index, false, number, undecided(kind));
        }
        self.leave_fullscreen();
        if let Some(t) = self.tabs.get_mut(index) {
            t.wish = Some(Question { page, number, kind, origin, until: now + PATIENCE, since: None });
            self.toolbar_dirty = true;
        }
    }

    /// What the page gets for what the user says.
    fn decided(&self, kind: Kind, allowed: bool) -> Option<String> {
        match (kind, allowed) {
            (Kind::Notifications, true) => Some("granted".into()),
            (Kind::Notifications, false) => Some("denied".into()),
            (Kind::Clipboard, false) => None,
            (Kind::Clipboard, true) => {
                let mut text = (self.options.pasteboard.as_ref()?.text)();
                text.truncate(text.floor_char_boundary(MAX_PASTE));
                Some(text)
            }
        }
    }

    fn answer_wish(&self, index: usize, from_loading: bool, number: u32, answer: Option<String>) {
        let Some(t) = self.tabs.get(index) else { return };
        let page = match (&t.loading, &t.shown) {
            (Some(l), _) if from_loading => &l.page,
            (_, Some(s)) if !from_loading => &s.page,
            _ => return,
        };
        page.send(Command::Permission { number, answer });
    }

    /// Shows a notification if the user has allowed that. Returns whether it is shown.
    fn notify(&mut self, origin: &str, title: &str, body: &str, now: Instant) -> bool {
        let Some(notifier) = self.options.notifier.clone() else { return false };
        if self.store().permissions.of(origin, Kind::Notifications) != Permission::Granted {
            return false;
        }
        self.notices.0.retain(|at| now.saturating_duration_since(*at) < NOTICES_PER);
        if self.notices.0.len() >= NOTICES {
            return false;
        }
        self.notices.0.push(now);
        let cut = |t: &str| t[..t.floor_char_boundary(MAX_NOTICE)].to_owned();
        (notifier.0)(origin, &cut(title), &cut(body));
        true
    }

    /// The question, if it is in sight: it is in the place of the address.
    fn wish(&self) -> Option<&Question> {
        let free = !self.focused && self.find.is_none() && self.fullscreen().is_none();
        let t = self.tab()?;
        let page = t.shown.as_ref()?.page.id;
        t.wish.as_ref().filter(|q| free && q.page == page)
    }

    /// The same for the bar.
    pub(super) fn wish_state(&self) -> Option<ui::WishState> {
        self.wish().map(|q| ui::WishState { origin: q.origin.clone(), wants: q.kind.wants() })
    }

    /// The question in sight as the user reads it, but for a long origin.
    pub fn permission_question(&self) -> Option<String> {
        self.wish().map(|q| format!("{}{}", q.origin, q.kind.wants()))
    }

    /// The primary button went down. Returns whether that was for the question.
    pub(super) fn press_wish(&mut self, now: Instant) -> bool {
        let (x, y) = self.pointer;
        let Some(q) = self.wish() else { return false };
        let settled = q.since.is_some_and(|s| now.saturating_duration_since(s) >= SETTLES);
        if self.zone_at(x, y) != Some(Zone::UrlBar) {
            return false;
        }
        let width = self.size.0 as f32 / self.scale - if self.downloads.is_empty() { 0.0 } else { ui::BUTTON };
        if let Some(allowed) = ui::wish_answer_at(width, x).filter(|_| settled) {
            self.answer_permission(allowed);
        }
        true
    }

    /// Answers the question in sight, and keeps the answer. False if there is none.
    pub fn answer_permission(&mut self, allowed: bool) -> bool {
        if self.wish().is_none() {
            return false;
        }
        let Some(q) = self.tabs.get_mut(self.active).and_then(|t| t.wish.take()) else { return false };
        self.toolbar_dirty = true;
        {
            let mut store = self.store();
            store.permissions.set(&q.origin, q.kind, allowed);
            // In a private window it is for as long as that is open.
            store.permissions.keep(self.shared.client.profile());
        }
        let answer = self.decided(q.kind, allowed);
        self.answer_wish(self.active, false, q.number, answer);
        true
    }

    /// When the next question has waited long enough.
    pub(super) fn wishes_at(&self) -> Option<Instant> {
        self.tabs.iter().filter_map(|t| t.wish.as_ref()).map(|q| q.until).min()
    }

    /// Drops questions of pages that are gone, and those that have waited too long.
    pub(super) fn tend_wishes(&mut self, now: Instant) {
        for index in 0..self.tabs.len() {
            let Some(t) = self.tabs.get_mut(index) else { continue };
            let page = t.shown.as_ref().map(|s| s.page.id);
            let Some(q) = t.wish.take_if(|q| now >= q.until || Some(q.page) != page) else { continue };
            self.toolbar_dirty = true;
            if Some(q.page) == page {
                self.answer_wish(index, false, q.number, undecided(q.kind));
            }
        }
        let seen = self.wish().is_some();
        if let Some(q) = self.tabs.get_mut(self.active).and_then(|t| t.wish.as_mut()) {
            if q.since.is_some() != seen {
                q.since = seen.then_some(now);
                self.toolbar_dirty = true;
            }
        }
    }

    /// The button of `about:settings` that takes an answer back. False if this is not it.
    pub(super) fn forget_permission(&mut self, key: &str, value: &str) -> bool {
        if key != crate::permissions::FORGET {
            return false;
        }
        let mut store = self.store();
        if store.permissions.forget_named(value) {
            store.permissions.keep(self.shared.client.profile());
        }
        true
    }
}
