//! Asking the user for what a page may not do by itself: read the clipboard, show
//! notifications, and know where he is. Text that he has just clicked to copy goes to the clipboard without a
//! question. A page in front may keep the screen on, without a question as well.
//!
//! The question is in the bar of the window, where no page can draw, see `asks`. It belongs to one page
//! and goes with it. A page can ask only just after the user has done something in it, and
//! gets one answer for that; also with an answer that is kept, each look at the clipboard
//! needs a click of its own. The origin is what the browser knows, see `page/remote.rs`.

use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_ipc::act::{MAX_NOTICE, MAX_PASTE};
use lean_shell::security::{Permission, PermissionAsk, WantsPermission};
use lean_shell::session::Command;
use lean_sys::Place;

use super::asks::{Which, PATIENCE};
use super::{Above, Browser, ACTIVATION};
use crate::ext::store::means_of;
use crate::page::{PageId, Shared};
use crate::permissions::{wants_to_change, wants_to_change_short, wants_to_see, wants_to_see_short, Kind};
use crate::ui;

/// Most notifications in [`NOTICES_PER`], of all pages.
const NOTICES: usize = 10;
const NOTICES_PER: Duration = Duration::from_secs(60);
/// Most texts that are copied for one click: each starts a program of the system.
const COPIES: usize = 10;
/// How long a page waits for its place, with the question of the system, and how often it is
/// looked whether it is there.
const SEARCH: Duration = Duration::from_secs(60);
const LOOK: Duration = Duration::from_millis(100);
/// Most that one page asks at once.
const SEARCHES: usize = 100;
/// Most documents of one page that keep the screen on: it and those in its frames.
const AWAKE: usize = 128;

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
    /// One identity for the native service. Custom embedders retain their callback.
    pub fn of_system() -> Option<Notifier> {
        static SYSTEM: std::sync::OnceLock<Notifier> = std::sync::OnceLock::new();
        cfg!(target_os = "macos").then(|| {
            SYSTEM
                .get_or_init(|| {
                    Notifier(Arc::new(|origin, title, body| {
                        #[cfg(target_os = "macos")]
                        let _ = lean_sys::notify(
                            [origin.into(), title.into(), body.into()],
                            &Arc::default(),
                            Arc::default(),
                        );
                        #[cfg(not(target_os = "macos"))]
                        let _ = (origin, title, body);
                    }))
                })
                .clone()
        })
    }
}

/// Keeps the screen on for a page, by its number in this process, or not any more; it goes on
/// until the last one says so. Returns whether it does as it is told, and must not wait.
#[derive(Clone)]
pub struct Keeper(pub Arc<dyn Fn(PageId, bool) -> bool + Send + Sync>);

impl std::fmt::Debug for Keeper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Keeper")
    }
}

impl Keeper {
    /// That of the system.
    pub fn of_system() -> Option<Keeper> {
        cfg!(target_os = "macos").then(|| Keeper(Arc::new(lean_sys::keep_screen_on)))
    }
}

/// Finds out where the user is, which it tells later, or drops the sender. Called by the thread
/// of the window, and only for a page that he has allowed to know.
#[derive(Clone)]
pub struct Locator(pub Arc<dyn Fn(Sender<Option<Place>>) + Send + Sync>);

impl std::fmt::Debug for Locator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Locator")
    }
}

impl Locator {
    /// That of the system, which asks the user too, once for this program.
    pub fn of_system() -> Option<Locator> {
        cfg!(target_os = "macos").then(|| {
            Locator(Arc::new(|tell: Sender<Option<Place>>| {
                lean_sys::locate(move |place| {
                    let _ = tell.send(place);
                });
            }))
        })
    }
}

/// A page that waits for its place.
pub(super) struct Search {
    origin: String,
    page: PageId,
    numbers: Vec<u32>,
    answer: Receiver<Option<Place>>,
    until: Instant,
}

/// What a page is told, see [`PermissionAsk::Place`]; nothing if that is not known.
fn written(place: Option<Place>) -> String {
    let Some(p) = place else { return String::new() };
    let or = |v: Option<f64>| v.map_or("-".into(), |v| v.to_string());
    let (altitude, within) = (or(p.altitude.map(|a| a.0)), or(p.altitude.map(|a| a.1)));
    format!("{} {} {} {altitude} {within} {} {} {}", p.latitude, p.longitude, p.accuracy, or(p.heading), or(p.speed), p.at)
}

/// The question of a page.
pub(super) struct Question {
    pub(super) version: Option<std::sync::Weak<()>>,
    pub(super) page: PageId,
    /// Of all wishes that wait for the answer.
    pub(super) numbers: Vec<u32>,
    pub(super) rich: bool,
    pub(super) kind: Kind,
    pub(super) origin: String,
    pub(super) until: Instant,
    /// Since when it is in sight.
    pub(super) since: Option<Instant>,
    /// For [`Kind::Files`].
    pub(super) about: Option<About>,
    /// For [`Kind::Extension`].
    pub(super) more: Option<More>,
}

/// The rights that an extension asks for.
pub(super) struct More {
    /// Its name in addresses.
    pub(super) extension: String,
    pub(super) wants: Vec<String>,
    /// The number of the question for `ext::host`.
    pub(super) ask: u64,
}

/// The file or folder that a question is about.
pub(super) struct About {
    /// As the user reads it.
    pub(super) name: String,
    pub(super) is_folder: bool,
    /// The page is only to see it.
    pub(super) sees: bool,
    pub(super) handle: String,
}

/// When notifications were shown lately, how many texts a page has copied since which click,
/// which page keeps the screen on, with the numbers of its wishes, and which wait for their place.
#[derive(Default)]
pub(super) struct State(Vec<Instant>, Option<(Instant, usize)>, Option<(PageId, Vec<u32>)>, Vec<Search>);

impl Question {
    fn stale(&self) -> bool {
        self.version.as_ref().is_some_and(|v| v.strong_count() == 0)
    }

    /// What the page wants, after its origin.
    fn wants(&self) -> String {
        if let Some(more) = &self.more {
            return format!(" also wants to {}", means_of(&more.wants).join("; "));
        }
        self.about.as_ref().map_or_else(|| self.kind.wants().to_owned(), |a| if a.sees { wants_to_see(&a.name, a.is_folder) } else { wants_to_change(&a.name, a.is_folder) })
    }

    /// The same where there is little room.
    fn wants_short(&self) -> &'static str {
        self.about.as_ref().map_or_else(|| self.kind.short(), |a| if a.sees { wants_to_see_short(a.is_folder) } else { wants_to_change_short(a.is_folder) })
    }
}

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
        if self.is_pane() {
            return self.heed_wish_of_pane(index, from_loading, wish, now);
        }
        // What needs no click is looked at when the page is there: many ask as they load.
        if from_loading && matches!(wish.ask, PermissionAsk::SecurityKey { .. } | PermissionAsk::Place | PermissionAsk::StayAwake(_) | PermissionAsk::Capture { .. }) {
            let loading = self.tabs.get_mut(index).and_then(|t| t.loading.as_mut());
            if matches!(wish.ask, PermissionAsk::SecurityKey { options: None, .. }) {
                if let Some(l) = loading {
                    l.wishes.retain(|w| w.number != wish.number || !matches!(w.ask, PermissionAsk::SecurityKey { .. }));
                }
                return;
            }
            if let Some(l) = loading.filter(|l| l.wishes.len() < SEARCHES) {
                return l.wishes.push(wish);
            }
        }
        let WantsPermission { number, origin, ask } = wish;
        let rich = matches!(ask, PermissionAsk::ReadRich);
        let kind = match ask {
            PermissionAsk::WriteClipboard(_) | PermissionAsk::WriteRich(_) => {
                let copied = !from_loading && self.copy_for(index, &ask, now);
                return self.answer_wish(index, from_loading, number, copied.then(String::new));
            }
            PermissionAsk::ReadClipboard | PermissionAsk::ReadRich => Kind::Clipboard,
            PermissionAsk::Notifications => Kind::Notifications,
            PermissionAsk::Place => {
                // What the user has decided holds without a click, but only in front.
                let page = self.tabs.get(index).and_then(|t| t.shown.as_ref()).filter(|_| !from_loading && index == self.active).map(|s| s.page.id);
                let may = self.store().permissions.of(&origin, Kind::Place);
                if let (Some(page), Permission::Granted) = (page, may) {
                    return self.locate(index, page, number, &origin, now);
                }
                Kind::Place
            }
            PermissionAsk::Files(words) => {
                let answer = if from_loading { Some(None) } else { self.heed_files(index, number, origin, words, now).map(Some) };
                return answer.into_iter().for_each(|a| self.answer_wish(index, from_loading, number, a));
            }
            PermissionAsk::Pointer(element) => return self.heed_pointer(index, from_loading, number, element.is_some(), now),
            #[cfg(target_os = "macos")]
            PermissionAsk::SecurityKey { create, options, cross, .. } => return self.heed_key(index, from_loading, number, origin, create, options, cross, now),
            #[cfg(not(target_os = "macos"))]
            PermissionAsk::SecurityKey { .. } => return self.answer_wish(index, from_loading, number, None),
            PermissionAsk::Share(words) => return self.heed_share(index, from_loading, number, &words, now),
            PermissionAsk::Small(film) => return self.heed_small(index, from_loading, number, &origin, film.is_some(), None, now),
            PermissionAsk::MenuPicture(_, ticket) => return self.heed_small(index, from_loading, number, &origin, true, Some(ticket), now),
            PermissionAsk::Capture { .. } | PermissionAsk::Screen if from_loading => return self.answer_wish(index, true, number, None),
            PermissionAsk::Capture { sound, pictures } => {
                return self.heed_capture(index, number, origin, lean_sys::capture::Live { camera: pictures, microphone: sound, screen: false }, now);
            }
            PermissionAsk::Screen => return self.heed_sharing(index, number, origin, now),
            PermissionAsk::StayAwake(on) => return self.stay_awake(index, from_loading, number, on),
            PermissionAsk::CloseNotice => {
                if let Some(t) = self.tabs.get_mut(index) {
                    let live = if from_loading {
                        t.loading.as_mut().map(|l| &mut l.live)
                    } else {
                        t.shown.as_mut().map(|s| &mut s.live)
                    };
                    if let Some(live) = live {
                        live.notifications.close(number);
                    }
                }
                return;
            }
            PermissionAsk::Notify { title, body } => {
                let granted = self.store().permissions.of(&origin, Kind::Notifications) == Permission::Granted;
                if !granted { return self.answer_wish(index, from_loading, number, None); }
                let answer = self.deliver_notice(&origin, &title, &body, now, Some((index, from_loading, number)));
                if let Some(answer) = answer { return self.answer_wish(index, from_loading, number, answer); }
                return;
            }
        };
        // Who asks for the same again while the question is there gets the same answer. Each look
        // at the clipboard needs a click of its own.
        let tab = self.tabs.get_mut(index).filter(|_| !from_loading && kind != Kind::Clipboard);
        if let Some((s, q)) = tab.and_then(|t| Some((t.shown.as_ref()?, t.wish.as_mut()?))) {
            if q.page == s.page.id && q.kind == kind && q.origin == origin && q.numbers.len() < SEARCHES {
                return q.numbers.push(number);
            }
        }
        let (front, since) = (index == self.active && self.in_front, self.in_front_since);
        let shown = self.tabs.get_mut(index).and_then(|t| t.shown.as_mut()).filter(|_| !from_loading);
        // What was clicked before the user went elsewhere does not count.
        let touched = shown.and_then(|s| Some((s.page.id, s.touched.take()?)));
        let touched = touched.filter(|(_, at)| front && *at >= since && now.saturating_duration_since(*at) < ACTIVATION);
        let Some((page, _)) = touched else { return self.answer_wish(index, from_loading, number, undecided(kind)) };
        let may = match kind {
            Kind::Notifications if self.options.notifier.is_none() => Permission::Denied,
            Kind::Clipboard if self.options.pasteboard.is_none() => Permission::Denied,
            Kind::Place if self.options.locator.is_none() => Permission::Denied,
            _ => self.store().permissions.of(&origin, kind),
        };
        if may != Permission::Ask {
            if rich && may == Permission::Granted {
                return self.read_rich(page, number);
            }
            let answer = self.decided(kind, may == Permission::Granted);
            return self.answer_wish(index, false, number, answer);
        }
        let waits = self.tabs.get(index).and_then(|t| t.wish.as_ref()).is_some_and(|q| q.page == page);
        if waits {
            return self.answer_wish(index, false, number, undecided(kind));
        }
        self.leave_fullscreen();
        let version = Some(self.store().permissions.watch(&origin, kind));
        if let Some(t) = self.tabs.get_mut(index) {
            t.wish = Some(Question {
                version,
                page,
                numbers: vec![number],
                rich,
                kind,
                origin,
                until: now + PATIENCE,
                since: None,
                about: None,
                more: None,
            });
            self.toolbar_dirty = true;
        }
    }

    /// Asks the user whether an extension may have more rights, on a page of it that he has just
    /// used. The question is over the tab in front if that page is in none. False if he is not asked.
    pub(super) fn ask_for_rights(&mut self, page: PageId, name: String, more: More, now: Instant) -> bool {
        let index = self.active;
        let beside = self.panes.page(page).is_some();
        let Some(over) = self.tabs.get(index).filter(|t| t.wish.is_none()).and_then(|t| t.shown.as_ref()).map(|s| s.page.id) else { return false };
        if !beside && over != page || !self.in_front {
            return false;
        }
        if !(if beside { self.pane_was_used(page, now) } else { self.just_used(index, now) }) {
            return false;
        }
        self.leave_fullscreen();
        if let Some(t) = self.tabs.get_mut(index) {
            t.wish = Some(Question {
                version: None,
                rich: false,
                page: over,
                numbers: Vec::new(),
                kind: Kind::Extension,
                origin: name,
                until: now + PATIENCE,
                since: None,
                about: None,
                more: Some(more),
            });
            self.toolbar_dirty = true;
        }
        true
    }

    /// Finds out where the user is, for a page that may know.
    fn locate(&mut self, index: usize, page: PageId, number: u32, origin: &str, now: Instant) {
        if let Some(search) = self
            .notices
            .3
            .iter_mut()
            .find(|s| s.page == page && s.origin == origin)
        {
            if search.numbers.len() < SEARCHES {
                search.numbers.push(number);
                return;
            }
            return self.answer_wish(index, false, number, Some(String::new()));
        }
        let Some(locator) = self.options.locator.clone() else { return self.answer_wish(index, false, number, None) };
        let (tell, answer) = channel();
        (locator.0)(tell);
        self.notices.3.push(Search {
            origin: origin.to_owned(),
            page,
            numbers: vec![number],
            answer,
            until: now + SEARCH,
        });
    }

    /// That this page waits for its place, for another window.
    pub(super) fn take_search(&mut self, page: PageId) -> Option<Search> {
        let all = &mut self.notices.3;
        all.iter().position(|s| s.page == page).map(|at| all.swap_remove(at))
    }

    pub(super) fn put_search(&mut self, search: Search) {
        self.notices.3.push(search);
    }

    /// Tells pages where the user is, once that is known.
    fn tend_searches(&mut self, now: Instant) {
        if self.notices.3.is_empty() {
            return;
        }
        let mut done = Vec::new();
        let store = self
            .shared
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.notices.3.retain_mut(|s| {
            if store.permissions.of(&s.origin, Kind::Place) != Permission::Granted {
                done.push((s.page, std::mem::take(&mut s.numbers), None));
                return false;
            }
            let place = match s.answer.try_recv() {
                Ok(place) => place,
                Err(TryRecvError::Empty) if now < s.until => return true,
                Err(_) => None,
            };
            done.push((s.page, std::mem::take(&mut s.numbers), place));
            false
        });
        drop(store);
        for (page, numbers, place) in done {
            let of = |t: &super::Tab| t.shown.as_ref().is_some_and(|s| s.page.id == page);
            let Some(index) = self.tabs.iter().position(of) else { continue };
            for number in numbers {
                self.answer_wish(index, false, number, Some(written(place)));
            }
        }
    }

    /// The page in front keeps the screen on, or not any more. An answer says that it is over.
    fn stay_awake(&mut self, index: usize, from_loading: bool, number: u32, on: bool) {
        let shown = self.tabs.get(index).and_then(|t| t.shown.as_ref()).filter(|_| !from_loading && index == self.active);
        let page = shown.map(|s| s.page.id);
        if !on {
            // Its own only, and not as long as another document in it wants that.
            if let Some((_, numbers)) = self.notices.2.as_mut().filter(|held| Some(held.0) == page) {
                numbers.retain(|n| *n != number);
                if numbers.is_empty() {
                    self.let_sleep();
                }
            }
            return;
        }
        if let Some((_, numbers)) = self.notices.2.as_mut().filter(|held| Some(held.0) == page) {
            if numbers.len() < AWAKE {
                numbers.push(number);
                return;
            }
            return self.answer_wish(index, from_loading, number, None);
        }
        let keeps = |page: &PageId| self.options.keeper.as_ref().is_some_and(|k| (k.0)(*page, true));
        match page.filter(keeps) {
            Some(page) => {
                // The page that was here before.
                self.end_awake();
                self.notices.2 = Some((page, vec![number]));
            }
            None => self.answer_wish(index, from_loading, number, None),
        }
    }

    /// Whether this page keeps the screen on.
    pub(super) fn is_awake_for(&self, page: PageId) -> bool {
        self.notices.2.as_ref().is_some_and(|held| held.0 == page)
    }

    /// Also when the window is closed.
    pub(super) fn let_sleep(&mut self) {
        if let Some((page, _)) = self.notices.2.take() {
            if let Some(keeper) = &self.options.keeper {
                (keeper.0)(page, false);
            }
        }
    }

    /// Lets the screen go dark again if the page that has kept it on is not in front any more.
    fn tend_screen(&mut self) {
        let Some(page) = self.notices.2.as_ref().map(|held| held.0) else { return };
        let of = |t: &super::Tab| t.shown.as_ref().is_some_and(|s| s.page.id == page);
        let at = self.tabs.iter().position(of);
        if at != Some(self.active) {
            self.end_awake();
        }
    }

    /// The screen may go dark, and the page that has kept it on is told, if it is here still.
    pub(super) fn end_awake(&mut self) {
        let Some((page, numbers)) = self.notices.2.as_mut().map(|held| (held.0, std::mem::take(&mut held.1))) else { return };
        self.let_sleep();
        let of = |t: &super::Tab| t.shown.as_ref().is_some_and(|s| s.page.id == page);
        if let Some(index) = self.tabs.iter().position(of) {
            numbers.into_iter().for_each(|number| self.answer_wish(index, false, number, None));
        }
    }

    /// Puts text of the page in front on the clipboard, if the user has just done something
    /// there and is still at it. That is known here, whatever a page process says, and is not
    /// used up: many pages copy more than once, or do something else as well.
    pub(super) fn copy_for(&mut self, index: usize, ask: &PermissionAsk, now: Instant) -> bool {
        if index != self.active || !self.in_front || self.in_field() {
            return false;
        }
        let touched = self.tabs.get(index).and_then(|t| t.shown.as_ref()).and_then(|s| s.touched);
        let Some(at) = touched.filter(|at| *at >= self.in_front_since && now.saturating_duration_since(*at) < ACTIVATION) else { return false };
        let copies = self.notices.1.filter(|c| c.0 == at).map_or(0, |c| c.1);
        if copies >= COPIES {
            return false;
        }
        self.notices.1 = Some((at, copies + 1));
        self.options
            .pasteboard
            .as_ref()
            .is_some_and(|b| b.copy(ask))
    }

    /// What the page gets for what the user says.
    fn decided(&self, kind: Kind, allowed: bool) -> Option<String> {
        match (kind, allowed) {
            (Kind::Notifications, true) => Some("granted".into()),
            (Kind::Notifications, false) => Some("denied".into()),
            // See `locate`.
            (Kind::Clipboard, false) | (Kind::Place | Kind::Files | Kind::Extension | Kind::Camera | Kind::Microphone | Kind::CameraAndMicrophone, _) => None,
            (Kind::Clipboard, true) => {
                let mut text = (self.options.pasteboard.as_ref()?.text)();
                text.truncate(text.floor_char_boundary(MAX_PASTE));
                Some(text)
            }
        }
    }

    pub(super) fn answer_wish(&self, index: usize, from_loading: bool, number: u32, answer: Option<String>) {
        let Some(t) = self.tabs.get(index) else { return };
        let page = match (&t.loading, &t.shown) {
            (Some(l), _) if from_loading => &l.page,
            (_, Some(s)) if !from_loading => &s.page,
            _ => return,
        };
        page.send(Command::Permission { number, answer });
    }

    /// The same for whoever may do that anyway. Not without end.
    pub(super) fn show_notice(&mut self, origin: &str, title: &str, body: &str, now: Instant) -> bool {
        self.deliver_notice(origin, title, body, now, None).flatten().is_some()
    }

    // Outer None waits for native completion. Inner None means rejection.
    fn deliver_notice(&mut self, origin: &str, title: &str, body: &str, now: Instant, target: Option<(usize, bool, u32)>) -> Option<Option<String>> {
        let Some(notifier) = self.options.notifier.clone() else { return Some(None) };
        self.notices.0.retain(|at| now.saturating_duration_since(*at) < NOTICES_PER);
        if self.notices.0.len() >= NOTICES {
            return Some(None);
        }
        self.notices.0.push(now);
        let cut = |t: &str| t[..t.floor_char_boundary(MAX_NOTICE)].to_owned();
        let words = [origin.to_owned(), cut(title), cut(body)];
        if let Some((index, loading, number)) = target {
            let t = self.tabs.get_mut(index)?;
            let live = if loading { &mut t.loading.as_mut()?.live } else { &mut t.shown.as_mut()?.live };
            return live.notifications.deliver(number, notifier, words);
        }
        (notifier.0)(origin, &words[1], &words[2]);
        Some(Some(String::new()))
    }

    /// The question, if it is in sight.
    fn wish(&self) -> Option<&Question> {
        self.tab()?.wish.as_ref().filter(|_| self.bar_question() == Some(Which::Permission))
    }

    /// The same for the bar.
    pub(super) fn wish_state(&self) -> Option<ui::WishState> {
        self.wish().map(|q| {
            let german = self.german() && q.kind == Kind::Notifications;
            let (wants, short) =
                if german { (" möchte Benachrichtigungen anzeigen".to_owned(), ": Benachrichtigungen?") } else { (q.wants(), q.wants_short()) };
            ui::WishState { origin: q.origin.clone(), wants, short: short.into(), german }
        })
    }

    /// The question about a file or folder once more, below the bar, in as many lines as it needs:
    /// in a narrow window there is no room in the bar to say what is given away.
    pub(super) fn question_picture(&self) -> Option<Above> {
        let q = self.wish().filter(|q| q.about.is_some() || q.more.is_some())?;
        let (width, gap) = (self.size.0 as f32 / self.scale, 12.0);
        // The panel has a margin of its own.
        let room = (width - 2.0 * gap - 20.0).clamp(40.0, 420.0);
        let mut lines = vec![self.toolbar.end_of(&q.origin, room)];
        lines.extend(self.toolbar.wrapped(q.wants().trim_start(), room));
        let (pixels, size) = self.toolbar.panel(&lines, self.scale);
        let px = |v: f32| (v * self.scale).round() as i32;
        let left = (self.size.0 as i32 - size.0 as i32 - px(gap)).max(0);
        Some(Above::new((left, self.page_area().y + px(gap)), pixels, size.0))
    }

    /// The question in sight as the user reads it, but for a long origin.
    pub fn permission_question(&self) -> Option<String> {
        self.wish_state().map(|q| format!("{}{}", q.origin, q.wants))
    }

    /// Answers the question in sight, and keeps the answer. False if there is none.
    pub fn answer_permission(&mut self, allowed: bool) -> bool {
        if self.wish().is_none() {
            return false;
        }
        let Some(q) = self.tabs.get_mut(self.active).and_then(|t| t.wish.take()) else { return false };
        self.toolbar_dirty = true;
        if q.stale() {
            for number in q.numbers {
                self.answer_wish(self.active, false, number, undecided(q.kind));
            }
            return false;
        }
        if let Some(more) = &q.more {
            self.give_rights(more, allowed);
            return true;
        }
        // That is for this file and this page only.
        if let Some(about) = &q.about {
            let answer = self.let_have(q.page, about, allowed);
            q.numbers.iter().for_each(|number| self.answer_wish(self.active, false, *number, Some(answer.clone())));
            return true;
        }
        if matches!(q.kind, Kind::Camera | Kind::Microphone | Kind::CameraAndMicrophone) {
            self.answer_capture(&q, allowed);
            return true;
        }
        {
            let mut store = self.store();
            store.permissions.set(&q.origin, q.kind, allowed);
            // In a private window it is for as long as that is open.
            store.permissions.keep(self.shared.client.profile());
        }
        if q.kind == Kind::Place && allowed {
            q.numbers.iter().for_each(|number| {
                self.locate(self.active, q.page, *number, &q.origin, Instant::now())
            });
            return true;
        }
        if q.rich && allowed {
            for number in q.numbers {
                self.read_rich(q.page, number);
            }
            return true;
        }
        let answer = self.decided(q.kind, allowed);
        q.numbers.iter().for_each(|number| self.answer_wish(self.active, false, *number, answer.clone()));
        true
    }

    /// When the next question has waited long enough.
    pub(super) fn wishes_at(&self) -> Option<Instant> {
        let look = (!self.notices.3.is_empty()).then(|| Instant::now() + LOOK);
        self.tabs.iter().filter_map(|t| t.wish.as_ref()).map(|q| q.until).chain(look).min()
    }

    /// Drops questions of pages that are gone, and those that have waited too long.
    pub(super) fn tend_wishes(&mut self, now: Instant) {
        self.tend_notifications();
        self.tend_screen();
        self.tend_captures();
        self.tend_searches(now);
        self.tend_handles(now);
        for index in 0..self.tabs.len() {
            let Some(t) = self.tabs.get_mut(index) else { continue };
            let page = t.shown.as_ref().map(|s| s.page.id);
            let Some(q) = t.wish.take_if(|q| q.stale() || now >= q.until || Some(q.page) != page) else { continue };
            self.toolbar_dirty = true;
            if let Some(more) = &q.more {
                self.give_rights(more, false);
            }
            if Some(q.page) == page {
                q.numbers.iter().for_each(|number| self.answer_wish(index, false, *number, undecided(q.kind)));
            }
        }
    }

    /// A pending question must not overwrite a newer choice in the menu.
    pub(super) fn recheck_permission(&mut self, origin: &str, kind: Kind) {
        let now = Instant::now();
        for q in self.tabs.iter_mut().filter_map(|t| t.wish.as_mut()) {
            let device = |k| {
                matches!(
                    k,
                    Kind::Camera | Kind::Microphone | Kind::CameraAndMicrophone
                )
            };
            if q.origin == origin && (q.kind == kind || device(kind) && device(q.kind)) {
                q.until = now;
            }
        }
        self.tend_wishes(now);
    }

    /// The button of `about:settings` that takes an answer back. False if this is not it.
    pub(super) fn forget_permission(&mut self, key: &str, value: &str) -> bool {
        if key != crate::permissions::FORGET {
            return false;
        }
        // Those that the settings list, also if a private window shows them.
        let mut store = self.home_store();
        if store.permissions.forget_named(value) {
            store.permissions.keep(self.home_profile());
        }
        true
    }
}

#[test]
fn another_window_invalidates_outstanding_decisions() {
    let size = (620, 400);
    let a = Browser::new(Default::default(), size, 1.0, Arc::new(|| {}));
    let b = Browser::in_house(a.house.clone(), super::house::What::Nothing, size, 1.0);
    let origin = "https://example.test";
    let prompt = a.store().permissions.watch(origin, Kind::Clipboard);
    let devices = a.store().permissions.watch(origin, Kind::CameraAndMicrophone);
    b.store().permissions.set(origin, Kind::Clipboard, false);
    assert!(prompt.upgrade().is_none());
    assert!(devices.upgrade().is_some());
    b.store().permissions.forget(origin, Kind::Clipboard);
    assert!(prompt.upgrade().is_none());
    b.store().permissions.set(origin, Kind::Camera, false);
    assert!(devices.upgrade().is_none());
}
