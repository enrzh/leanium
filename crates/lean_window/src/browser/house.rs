//! What the windows of a profile have together, and how there comes to be another one.
//!
//! All windows of a profile are in one house: they share its connections, cookies, caches, stores,
//! page threads, downloads, closed tabs and the list of tabs that comes back. Each has tabs, tiles
//! and an address bar of its own. The first one ([`Browser::new`]) makes the house, the others come
//! from [`House::open`].
//!
//! Private windows are in a house of their own beside it, which has everything anew: a network
//! client with a profile that is in memory only, and so also its own connections, names of hosts,
//! storage, workers, channels and permissions. A tab never goes from one house to the other, and
//! neither does what a page has open. Of the ordinary house a private one knows bookmarks,
//! settings, passwords and the lists of the blocker, as the user looks for them there ([`Shared::home`]); a page gets none
//! of it unless the user chooses so. It writes nothing down: no list of tabs, no closed tabs, no
//! page that was seen. All of it is gone with its last window.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lean_net::{ClearWhat, Client, ClientConfig, OwnHosts, OwnLends, OwnLogins, OwnReach, OwnWorlds, Profile, ProfileMode};
use lean_shell::blocker::Blocker;
use lean_shell::session::{Navigation, SessionOptions};

use super::extend::State;
use super::list::{List, RUNS};
use super::tabs::Closed;
use super::{Browser, Options, Tab};
use crate::downloads::Downloads;
use crate::ext::store::Extensions;
use crate::filters::Filters;
use crate::keep::Keeper;
use crate::page::{PageProgram, Shared, Waker};
use crate::placement::Placement;
use crate::recover::{Saved, SavedWindow, MAX_WINDOWS};
use crate::settings::Store;
use crate::threads::Threads;

/// Times that tabs were closed, to be undone one by one.
const MOST_CLOSED: usize = 25;
/// So long the user has to close all again although files are arriving.
const SURE: Duration = Duration::from_secs(10);
/// So long the pages of the last private window have to end before what they left is deleted.
const LAST_PAGES: Duration = Duration::from_secs(5);

/// What a new window shows.
pub(super) enum What {
    /// Nothing; whoever has asked for it opens something.
    Nothing,
    /// What the user begins with.
    Fresh,
    Go(Box<Navigation>),
    /// These, and the one in front.
    Tabs(Vec<Tab>, usize),
}

/// A window that is to be there.
pub struct Wish {
    private: bool,
    place: Option<[f64; 4]>,
    pub(super) what: What,
}

impl Wish {
    pub(super) fn of(private: bool, what: What) -> Wish {
        Wish { private, place: None, what }
    }

    /// The same at this place.
    pub(super) fn at(self, place: Placement) -> Wish {
        Wish { place: Some(place.into()), ..self }
    }

    /// A new one with an empty tab, or the start page of the user.
    pub fn fresh(private: bool) -> Wish {
        Wish::of(private, What::Fresh)
    }

    /// An ordinary one with this address.
    pub fn to(url: &str) -> Wish {
        Wish::of(false, What::Go(Box::new(Navigation::to(url))))
    }

    fn again(from: SavedWindow) -> Wish {
        Wish { private: false, place: from.place, what: What::Tabs(from.tabs.into_iter().map(Tab::asleep).collect(), from.active) }
    }

    pub(super) fn reopen(closed: Closed, private: bool) -> Wish {
        Wish { private, place: closed.place, what: What::Tabs(closed.tabs, closed.active) }
    }

    /// Whether it is a private one.
    pub fn is_private(&self) -> bool {
        self.private
    }

    /// Where it was, if it was there before.
    pub fn place(&self) -> Option<Placement> {
        self.place.map(Placement::from)
    }
}

/// A window of the house.
struct Resident {
    tabs: Vec<(super::access::TabNumber, String, String)>,
    select: Option<super::access::TabNumber>,
    id: u64,
    /// Its tabs as they were seen last.
    saved: SavedWindow,
    /// It is there. Those that go when all of it ends are still in the list.
    open: bool,
}

/// What changes.
#[derive(Default)]
struct Kept {
    closed: Vec<Closed>,
    /// The one in front is last.
    windows: Vec<Resident>,
    last_id: u64,
    /// Windows from before that are not open again yet.
    waiting: Vec<SavedWindow>,
    /// The list and the mark in the profile are ours to write.
    owns: bool,
    /// The mark is there.
    runs: bool,
    /// The list of tabs in the profile.
    list: List,
    /// The user knows that files are arriving.
    warned: Option<Instant>,
    /// Has the tabs come back after a crash.
    keeper: Option<Keeper>,
}

impl Kept {
    fn joined(&self) -> Saved {
        Saved::join(self.windows.iter().map(|w| w.saved.clone()).collect())
    }

    fn put(&mut self, window: u64, saved: SavedWindow) {
        if let Some(w) = self.windows.iter_mut().find(|w| w.id == window) {
            w.saved = saved;
        }
    }

    fn tell_keeper(&mut self) {
        let all = self.joined();
        if let Some(k) = &mut self.keeper {
            k.tell(all);
        }
    }

    /// Has the list written, at once if this is the end. Returns when to look at it again.
    fn write(&mut self, profile: &Profile, ends: bool, now: Instant) -> Option<Instant> {
        if !self.runs {
            return None;
        }
        let all = self.joined();
        let bytes = (!all.tabs.is_empty()).then(|| all.to_bytes());
        if ends {
            self.list.end(profile, bytes);
            return None;
        }
        self.list.put(profile, bytes?, now)
    }

    fn keep(&mut self, closed: Closed) {
        if self.closed.len() >= MOST_CLOSED {
            self.closed.remove(0);
        }
        self.closed.push(closed);
    }

    /// Finds the tabs of the last windows. Returns those that are to be there at once: the ones
    /// from a crash that are in `saved`, or those from the profile.
    fn begin(&mut self, store: &Store, profile: &Profile, saved: Saved, several: bool) -> Vec<SavedWindow> {
        let split = |mut saved: Saved| {
            if !several {
                // All of them in the one that there is.
                saved.windows.clear();
            }
            saved.split()
        };
        // Another program has the profile, and those are its tabs.
        if profile.mode() != ProfileMode::ReadWrite {
            return split(saved);
        }
        self.owns = true;
        let cut_off = profile.read_own(RUNS, 16).is_some() | crate::updates::has_come_again(profile);
        self.runs = profile.write_own(RUNS, b"1").is_ok();
        if !saved.tabs.is_empty() {
            return split(saved);
        }
        let Some(last) = store
            .session(profile)
            .filter(|s| s.tabs.iter().any(|t| t.pinned || t.group.is_some() || t.url != "about:newtab"))
        else {
            return Vec::new();
        };
        let windows = split(last);
        if cut_off || store.settings.restore_tabs {
            return windows;
        }
        self.pinned_windows(windows)
    }

    fn pinned_windows(&mut self, windows: Vec<SavedWindow>) -> Vec<SavedWindow> {
        let mut open = Vec::new();
        let front = windows.len().saturating_sub(1);
        for (i, w) in windows.into_iter().enumerate() {
            let before = w.tabs.iter().take(w.active).filter(|t| t.pinned).count();
            let (pins, rest): (Vec<_>, Vec<_>) = w.tabs.into_iter().partition(|t| t.pinned);
            if !pins.is_empty() {
                open.push(SavedWindow {
                    active: before.min(pins.len() - 1),
                    tabs: pins,
                    place: w.place,
                });
            }
            if !rest.is_empty() {
                let active = w.active.saturating_sub(before).min(rest.len() - 1);
                let tabs = rest.into_iter().map(Tab::asleep).collect();
                self.keep(Closed {
                    at: 0,
                    active,
                    tabs,
                    window: i != front,
                    place: w.place,
                });
            }
        }
        open
    }
}

/// See the module.
pub struct House {
    pub(super) budget: Rc<RefCell<super::budget::Budget>>,
    pub(super) shared: Arc<Shared>,
    options: Options,
    waker: Waker,
    downloads: Downloads,
    kept: RefCell<Kept>,
    pub(super) history_cleared: Cell<Option<Instant>>,
    /// The ordinary one, if this is private.
    home: Option<Rc<House>>,
    /// And the other way round, while there are private windows.
    private: RefCell<Weak<House>>,
    /// The program goes on without windows of this house.
    stays: Cell<bool>,
    /// All windows are being closed, to be there again.
    quits: Cell<bool>,
    /// What extensions do.
    pub(super) extend: State,
    pub(super) services: Arc<super::services::Windows>,
}

impl House {
    /// The house of the first window, and what that shows.
    pub(super) fn found(mut options: Options, waker: Waker) -> (Rc<House>, Wish) {
        let mut saved = std::mem::take(&mut options.saved);
        let recovery = options.recovery.take();
        let house = House::build(options, waker, None);
        let mut kept = house.kept.borrow_mut();
        kept.keeper = recovery.map(|r| Keeper::new(r, std::mem::take(&mut saved.crashes)));
        let mut windows = {
            let store = house.shared.store.lock().unwrap_or_else(PoisonError::into_inner);
            kept.begin(&store, house.shared.client.profile(), saved, house.options.windows)
        };
        let first = windows.pop().map_or(Wish::of(false, What::Nothing), Wish::again);
        kept.waiting = windows;
        drop(kept);
        (house, first)
    }

    fn build(mut options: Options, waker: Waker, home: Option<Rc<House>>) -> Rc<House> {
        // The system can retain notifications after the private window closes.
        if options.private {
            options.notifier = None;
        }
        let profile = options.profile.clone().unwrap_or_else(Profile::ephemeral);
        let cookies = profile.cookie_jar();
        let mut store = Store::load(&profile);
        if let Some(home) = &home {
            store.active_agent = home.shared.store.lock().unwrap_or_else(PoisonError::into_inner).active_agent;
        }
        store.german = options.languages.first().is_some_and(|s| {
            s.split(['-', '_'])
                .next()
                .is_some_and(|l| l.eq_ignore_ascii_case("de"))
        });
        let extensions = match &home {
            // Those that the user allows in private windows.
            Some(home) => home.shared.extensions.clone(),
            None => Arc::new(Extensions::load(&profile, &options.languages)),
        };
        store.extensions = extensions.clone();
        let extend = State::new(options.private);
        if let Some(on) = store.settings.page_processes.filter(|_| !options.page_processes_given) {
            options.page_processes = on;
        }
        if let Some(on) = store.settings.webgl.filter(|_| !options.webgl_given) {
            options.webgl = on;
        }
        options.webgl &= lean_shell::WEBGL_SUPPORTED;
        if options.webgl {
            lean_shell::allow_webgl();
        }
        if options.local_only {
            lean_shell::calls_stay_home();
        }
        let (own, private) = (extensions.clone(), options.private);
        let (reach, worlds, lends) = (extensions.clone(), extensions.clone(), extensions.clone());
        let (logins, wakes) = (extensions.clone(), waker.clone());
        let client = Client::new(ClientConfig {
            own_logins: Some(OwnLogins(Arc::new(move |asked, wait, over| logins.login(asked, private, wait, over, &*wakes)))),
            own_reach: Some(OwnReach(Arc::new(move |page, url| reach.reaches(page, url, private)))),
            own_lends: Some(OwnLends(Arc::new(move |page, url| lends.lends(page, url, private)))),
            own_worlds: Some(OwnWorlds(Arc::new(move |url, inline| worlds.world_in_frame(url, inline, private)))),
            own_hosts: Some(OwnHosts(Arc::new(move |url| own.answer(url, private)))),
            cache_budget_bytes: options.http_cache_bytes,
            cookie_jar: Some(cookies.clone()),
            // Each idle connection holds 256 KB of buffers.
            max_idle_connections: 6,
            max_preconnect_origins: if private { 0 } else { ClientConfig::default().max_preconnect_origins },
            // Some sites set a cookie with every file.
            cache_set_cookie_responses: true,
            profile: Some(profile),
            user_agent: store.active_agent.header(),
            languages: if options.languages.is_empty() { vec!["en-US".into()] } else { options.languages.clone() },
            test_resolver: options.local_only.then(|| lean_shell::resolver(Vec::new(), true)),
            ..ClientConfig::default()
        });
        let mut session = SessionOptions { freeze_after: options.freeze_after, script_cookies: Some(cookies), ..SessionOptions::default() };
        session.load.load_images = options.load_images;
        session.load.scripts.console = options.console;
        let processes = home.as_ref().map(|h| h.shared.page_program.processes.clone()).unwrap_or_default();
        let page_program = PageProgram { processes, path: options.page_program.clone(), user_agent: client.user_agent().to_owned(), languages: client.languages().to_vec(), webgl: options.webgl };
        let shared = Shared {
            private,
            client: Arc::new(client),
            extensions,
            threads: Threads::default(),
            session,
            reduces_motion: AtomicBool::new(false),
            dark: AtomicBool::new(home.as_ref().is_some_and(|h| h.shared.dark.load(Ordering::Acquire))),
            network: options.network.clone(),
            notifies: options.notifier.is_some(),
            page_processes: options.page_processes,
            page_program,
            pages: Arc::default(),
            store: Mutex::new(store),
            home: home.as_ref().map(|h| h.shared.clone()),
        };
        // A page that begins to be heard gets a sign on its tab.
        lean_sys::sound::watch(waker.clone());
        lean_sys::capture::watch(waker.clone());
        if options.page_processes {
            crate::page::service_workers_apart(&shared.client, shared.page_program.clone());
        }
        // Before the first page. Private windows have no lists of their own, and fetch none.
        match &home {
            Some(home) => Blocker::follow(shared.client.profile(), home.shared.client.profile()),
            None => Filters::of(shared.client.profile()).start(&shared.client, &waker),
        }
        let downloads = Downloads::new(options.downloads.clone(), shared.client.clone(), shared.session.clone(), options.file_opener.clone(), waker.clone());
        let budget = home.as_ref().map(|h| h.budget.clone()).unwrap_or_else(|| Rc::new(RefCell::new(super::budget::Budget::new(&options))));
        let shared = Arc::new(shared);
        let services = super::services::Windows::install(&shared, waker.clone());
        Rc::new(House {
            budget,
            shared,
            services,
            options,
            waker,
            downloads,
            kept: RefCell::default(),
            history_cleared: Cell::new(None),
            home,
            private: RefCell::default(),
            stays: Cell::new(false),
            quits: Cell::new(false),
            extend,
        })
    }

    /// The options of its windows.
    pub(super) fn options(&self) -> &Options {
        &self.options
    }

    pub(super) fn waker(&self) -> Waker {
        self.waker.clone()
    }

    /// The list of files, for one more window.
    pub(super) fn downloads(&self) -> Downloads {
        self.downloads.clone()
    }

    /// Whether nothing of it is kept.
    pub fn is_private(&self) -> bool {
        self.options.private
    }

    fn root(&self) -> &House {
        self.home.as_deref().unwrap_or(self)
    }

    /// The one for private windows: the one there is, or a new one that knows of nothing.
    fn beside(self: &Rc<House>) -> Rc<House> {
        if self.is_private() {
            return self.clone();
        }
        if let Some(there) = self.private.borrow().upgrade().filter(|h| h.count() > 0) {
            return there;
        }
        let options = Options {
            private: true,
            profile: None,
            recovery: None,
            saved: Saved::default(),
            console: false,
            ..self.options.clone()
        };
        let new = House::build(options, self.waker.clone(), Some(self.clone()));
        *self.private.borrow_mut() = Rc::downgrade(&new);
        new
    }

    /// Another window, in this house or in the one beside it.
    pub fn open(self: &Rc<House>, wish: Wish, size: (u32, u32), scale: f32) -> Browser {
        let house = match (wish.private, &self.home) {
            (true, _) => self.beside(),
            (false, Some(home)) => home.clone(),
            (false, None) => self.clone(),
        };
        Browser::in_house(house, wish.what, size, scale)
    }

    /// The next window from before that is not open yet.
    pub fn next_waiting(&self) -> Option<Wish> {
        let mut kept = self.kept.borrow_mut();
        (!kept.waiting.is_empty()).then(|| Wish::again(kept.waiting.remove(0)))
    }

    /// The program goes on when the last window of this house is closed, and may open another one.
    pub fn stay(&self) {
        self.stays.set(true);
    }

    /// The program ends: the windows that are closed from now on are there again after the next
    /// start if the user wants that, and a crash brings nothing back.
    pub fn quit(&self) {
        self.root().quits.set(true);
        self.root().end_keeper();
    }

    fn end_keeper(&self) {
        if self.kept.borrow_mut().keeper.take().is_some() {
            lean_sys::keep_crashes_quiet();
        }
    }

    // ----- its windows -----

    pub(super) fn enter(&self) -> u64 {
        let kept = &mut *self.kept.borrow_mut();
        if !kept.windows.iter().any(|w| w.open) {
            // Those that were there last come back from the closed ones, if at all.
            kept.windows.clear();
            if kept.owns && !kept.runs {
                kept.runs = self.shared.client.profile().write_own(RUNS, b"1").is_ok();
            }
        }
        kept.last_id += 1;
        kept.windows.push(Resident {
            tabs: Vec::new(),
            select: None,
            id: kept.last_id,
            saved: SavedWindow::default(),
            open: true,
        });
        kept.last_id
    }

    /// How many windows it has.
    pub fn count(&self) -> usize {
        self.kept.borrow().windows.iter().filter(|w| w.open).count()
    }

    /// Whether there is room for one more window.
    pub(super) fn has_room(&self) -> bool {
        let root = self.root();
        let beside = root.private.borrow().upgrade().map_or(0, |h| h.count());
        root.count() + beside < MAX_WINDOWS
    }

    pub(super) fn has(&self, window: u64) -> bool {
        self.kept.borrow().windows.iter().any(|w| w.id == window && w.open)
    }

    pub(super) fn front(&self, window: u64) -> bool {
        self.kept.borrow().windows.iter().rev().find(|w| w.open).is_some_and(|w| w.id == window)
    }

    pub(super) fn to_front(&self, window: u64) {
        let windows = &mut self.kept.borrow_mut().windows;
        if let Some(at) = windows.iter().position(|w| w.id == window) {
            let front = windows.remove(at);
            windows.push(front);
        }
    }

    /// Whether what a window has is of use once that is closed: the program goes on.
    fn goes_on(&self, others: bool) -> bool {
        let root = self.root();
        !root.quits.get() && (others || root.stays.get() || (self.home.is_some() && root.count() > 0))
    }

    /// A window is closed: these are its tabs, for the list in the profile and to be opened
    /// again. Returns whether all of the house is to end, and has time for that.
    pub(super) fn leave(&self, window: u64, saved: SavedWindow, closed: Closed) -> bool {
        let kept = &mut *self.kept.borrow_mut();
        let others = kept.windows.iter().any(|w| w.open && w.id != window);
        let goes_on = self.goes_on(others);
        if !others && !goes_on && kept.keeper.take().is_some() {
            // Whatever goes wrong now, the user does not want it back.
            lean_sys::keep_crashes_quiet();
        }
        if let Some(k) = &mut kept.keeper {
            k.forget(window);
        }
        if goes_on && others {
            kept.windows.retain(|w| w.id != window);
        } else {
            // Without tabs it is as it was seen last.
            if !saved.tabs.is_empty() {
                kept.put(window, saved);
            }
            kept.windows.iter_mut().filter(|w| w.id == window).for_each(|w| w.open = false);
        }
        if kept.write(self.shared.client.profile(), !(goes_on && others), Instant::now()).is_some() {
            // The others see to it.
            (self.waker)();
        }
        if goes_on {
            if !self.is_private() && !closed.tabs.is_empty() {
                kept.keep(closed);
            }
        }
        if others {
            kept.tell_keeper();
            return false;
        }
        if std::mem::take(&mut kept.runs) {
            let _ = self.shared.client.profile().remove_own(RUNS);
        }
        if let Some(k) = &mut kept.keeper {
            // After a crash there is nothing to come back with.
            k.tell(Saved::default());
        }
        if goes_on && self.is_private() {
            self.wipe();
        }
        !goes_on
    }

    /// Everything that private windows have left goes. It is in memory only, and would go with
    /// the last who has it; but workers may run on for a while.
    fn wipe(&self) {
        let shared = self.shared.clone();
        let _ = std::thread::Builder::new().name("clear".into()).spawn(move || {
            let end = Instant::now() + LAST_PAGES;
            while Arc::strong_count(&shared.pages) > 1 && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(10));
            }
            let _ = lean_shell::clear_data(&shared.client, ClearWhat::All, None);
        });
    }

    // ----- the lists of tabs -----

    pub(super) fn note_tabs(
        &self,
        window: u64,
        tabs: Option<&[Tab]>,
    ) -> Option<super::access::TabNumber> {
        let mut kept = self.kept.borrow_mut();
        let here = kept.windows.iter_mut().find(|w| w.id == window)?;
        if let Some(tabs) = tabs {
            here.tabs = tabs
                .iter()
                .map(|t| (t.number, t.title(), t.url().chars().take(2048).collect()))
                .collect();
        }
        here.select.take()
    }

    pub(super) fn other_tabs(
        &self,
        window: u64,
        mut visit: impl FnMut(super::access::TabNumber, &str, &str),
    ) {
        let kept = self.kept.borrow();
        for w in kept
            .windows
            .iter()
            .rev()
            .filter(|w| w.open && w.id != window)
        {
            for (id, title, url) in &w.tabs {
                visit(*id, title, url);
            }
        }
    }

    pub(super) fn find_tab(&self, tab: super::access::TabNumber) {
        let mut kept = self.kept.borrow_mut();
        if let Some(w) = kept
            .windows
            .iter_mut()
            .find(|w| w.open && w.tabs.iter().any(|t| t.0 == tab))
        {
            w.select = Some(tab);
            drop(kept);
            (self.waker)();
        }
    }

    /// Tells the watcher of the tabs of a window, if it is time for that.
    pub(super) fn look(&self, window: u64, now: Instant, pages: impl Iterator<Item = [u64; 2]> + Clone, save: impl FnOnce() -> SavedWindow) {
        let kept = &mut *self.kept.borrow_mut();
        if kept.keeper.as_mut().is_some_and(|k| k.is_due(window, now, pages)) {
            kept.put(window, save());
            kept.tell_keeper();
        }
    }

    pub(super) fn looks_at(&self, window: u64) -> Option<Instant> {
        self.kept.borrow().keeper.as_ref()?.wake_at(window)
    }

    /// The first frame is there.
    pub(super) fn is_seen(&self) {
        if let Some(k) = &mut self.kept.borrow_mut().keeper {
            k.start();
        }
    }

    /// Whether the list in the profile is kept up to date.
    pub(super) fn keeps_session(&self) -> bool {
        self.kept.borrow().runs
    }

    /// Returns when to come again although nothing happens.
    pub(super) fn keep_session(&self, window: u64, saved: SavedWindow, now: Instant) -> Option<Instant> {
        let kept = &mut *self.kept.borrow_mut();
        kept.put(window, saved);
        kept.write(self.shared.client.profile(), false, now)
    }

    pub(super) fn keep_closed(&self, closed: Closed) {
        // Of a private window nothing comes back, not even in another one.
        if !self.is_private() {
            self.kept.borrow_mut().keep(closed);
        }
    }

    /// A window that could not be opened, when there is none that could have its tabs: they are
    /// among the closed ones.
    pub fn keep_unopened(&self, wish: Wish) {
        if let (false, What::Tabs(tabs, active)) = (wish.private, wish.what) {
            let tabs: Vec<Tab> = tabs.into_iter().filter_map(super::tabs::laid_down).collect();
            if !tabs.is_empty() {
                self.root().keep_closed(Closed { at: 0, active: active.min(tabs.len() - 1), tabs, window: true, place: wish.place });
            }
        }
    }

    // Closed members share the same allocation as the live group.
    // Replace both sets of references together, including after a move.
    pub(super) fn update_closed_group(&self, old: &Arc<crate::recover::TabGroup>, new: &Arc<crate::recover::TabGroup>) {
        for tab in self.kept.borrow_mut().closed.iter_mut().flat_map(|c| &mut c.tabs) {
            if tab.belongs(old) {
                tab.group = Some(new.clone());
            }
        }
    }

    pub(super) fn last_closed(&self) -> Option<Closed> {
        self.kept.borrow_mut().closed.pop()
    }

    /// Whether there is one to be opened again.
    pub(super) fn has_closed(&self) -> bool {
        !self.kept.borrow().closed.is_empty()
    }

    pub(super) fn forget_closed(&self) {
        self.kept.borrow_mut().closed.clear();
    }

    /// To be called when the list in the profile has been deleted, so that it is written anew.
    pub(super) fn list_lost(&self) -> impl FnOnce() + Send + 'static {
        let (lost, waker) = (self.kept.borrow().list.lost(), self.waker.clone());
        move || {
            lost();
            // Any window writes it for all.
            waker();
        }
    }

    /// The same for the ordinary windows, whichever house this is; and what the last of them has
    /// had, if all of them are closed, is not there after the next start.
    pub(super) fn forget_all_closed(&self) {
        let root = self.root();
        root.forget_closed();
        let kept = &mut *root.kept.borrow_mut();
        kept.windows.retain(|w| w.open);
        root.history_cleared.set(Some(Instant::now()));
        for window in &mut kept.windows {
            for tab in &mut window.saved.tabs {
                tab.history.clear();
            }
        }
        for window in &mut kept.waiting {
            for tab in &mut window.tabs {
                tab.history.clear();
            }
        }
        kept.tell_keeper();
        if kept.owns {
            let profile = root.shared.client.profile();
            kept.list.remove(profile);
            kept.write(profile, true, Instant::now());
        }
    }

    /// Whether the user has to hear that files are arriving; once.
    pub(super) fn warns(&self, now: Instant) -> bool {
        let warned = &mut self.kept.borrow_mut().warned;
        if warned.is_some_and(|t| now < t + SURE) {
            return false;
        }
        *warned = Some(now);
        true
    }
}

#[test]
fn clearing_history_scrubs_all_residents_and_pending_windows() {
    let size = (620, 400);
    let a = Browser::new(Default::default(), size, 1.0, Arc::new(|| {}));
    let b = Browser::in_house(a.house.clone(), What::Nothing, size, 1.0);
    let mut saved = SavedWindow::default();
    saved.tabs.push(crate::recover::SavedTab {
        url: "https://example.test/".into(),
        history: vec![1, 2, 3],
        ..Default::default()
    });
    {
        let mut kept = a.house.kept.borrow_mut();
        kept.put(a.window, saved.clone());
        kept.put(b.window, saved.clone());
        kept.waiting.push(saved);
    }
    a.house.forget_all_closed();
    assert!(b.house.history_cleared.get().is_some());
    let kept = b.house.kept.borrow();
    assert_eq!(kept.windows.len(), 2);
    for window in kept.windows.iter().map(|w| &w.saved).chain(&kept.waiting) {
        assert!(window.tabs[0].history.is_empty());
        assert_eq!(window.tabs[0].url, "https://example.test/");
    }
}

#[test]
fn private_start_disables_notifications() {
    let notifier = Some(crate::Notifier(Arc::new(|_, _, _| panic!())));
    let options = Options {
        private: true,
        notifier,
        ..Options::default()
    };
    let house = House::build(options, Arc::new(|| {}), None);
    assert!(house.options.notifier.is_none());
    assert!(!house.shared.notifies);
}

#[test]
fn private_start_has_no_home_but_still_filters_extensions() {
    let options = Options { private: true, ..Options::default() };
    let house = House::build(options, Arc::new(|| {}), None);
    assert!(house.shared.home.is_none());
    let extensions = &house.shared.extensions;
    let profile = house.shared.client.profile();
    let dir = std::env::temp_dir().join(format!("leanium-private-ext-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let manifest = r#"{"manifest_version":3,"name":"Private","version":"1","content_scripts":[{"matches":["https://a.test/*"],"js":["a.js"]}]}"#;
    std::fs::write(dir.join("manifest.json"), manifest).unwrap();
    std::fs::write(dir.join("a.js"), "1").unwrap();
    extensions.add(profile, &dir).unwrap();
    let id = extensions.section().split("name=extension-id value=").find_map(|s| {
        let value = s.split('>').next()?;
        crate::ext::installed::is_id(value).then(|| value.to_owned())
    }).unwrap();
    extensions.change(profile, "allow", &id, "").unwrap();
    let world = || extensions.world(1, "https://a.test/", house.shared.private);
    assert!(world().is_none());
    extensions.change(profile, "private", &id, "").unwrap();
    assert!(world().is_some());
    std::fs::remove_dir_all(dir).unwrap();
}
