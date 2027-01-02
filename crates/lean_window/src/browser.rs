//! The browser behind the window: tabs, navigation, input, and composing
//! frames. It knows nothing about the window system, so tests can drive it.
//!
//! The owner calls [`Browser::update`] when input, a wake-up from a page or
//! the time from [`Browser::next_wakeup`] arrives, and [`Browser::draw`] when
//! [`Browser::needs_frame`] says so. Between those calls it does nothing.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_mem::{MemoryAccount, MemoryPressure, PageVec};
use lean_net::{AddressSpace, CacheMode, ClearWhat, Profile, ProfileMode};
use lean_paint::Rect;
use lean_shell::bars::{Bar, Bars, Scrolled};
use lean_shell::session::{Command, Cursor, Found, FullscreenAnswer, FullscreenAsk, FullscreenName, Listens, LoginField, MouseKind, Navigation, NewPassword, Overlay, Popup, Update};
use lean_shell::download::Save;
use lean_shell::security::Initiator;
use lean_shell::{parse_input_url, TabStorage, Viewport};
use lean_sys::{OsPressure, OsPressureConfig, PressureLevel, PressureWatch};

use crate::clipboard;
use crate::colors;
use crate::downloads::{Downloads, FileOpener};
use crate::history::{Entry, History};
use crate::hosts;
use crate::input::{Key, Mods};
use crate::keep::Recovery;
use crate::lifecycle::{discard_after, Holding, Picture, Rest, Return, TabState, HELD, STEP, SWEEP, SWEEPS, TEND, TEND_TOLD};
use crate::moving::{Moving, Sight};
use crate::page::{only_last_navigations, PageId, Inbox, LayoutInfo, PageEvent, PageHandle, PageMemory, Shared, Waker};
use crate::raster::{self, Job, Raster};
use crate::recover::{Saved, SavedTab, Wake};
use crate::scene::{MovingLayer, Scene, Spot};
use crate::scroll::Scroll;
use crate::stats::{FrameSample, FrameStats};
use crate::tiles::{
    ahead, budget_for, changes, compose_layer, compose_page, joined, tile_cost, visible, Frame, Gaps, Image, Mark, Pixels, PxRect,
    Tile, TileCache, TileKey,
};
#[cfg(feature = "gpu")]
use crate::tiles::TILE;
use crate::ui::{self, Toolbar, Zone};
use crate::urlbar::{typed, written, LineEdit, Motion};
use crate::zoom::Way;

#[cfg(target_os = "macos")]
pub use access::{wanted, ReaderWish};
pub use access::{Reading, SamplePage};
pub use handles::FolderChooser;
pub use passwords::{Answer, Authenticator};
pub use permissions::{Keeper, Locator, Notifier};
pub use drag::Outlet;
pub use outside::Opener;
pub use trouble::Network;
pub use spelling::{Checker, WhenChecked};
pub use stage::{Stage, StageTools};

mod access;
mod asks;
mod blink;
mod blocker;
mod budget;
mod capture;
mod contact;
mod copy;
mod dev;
mod dialogs;
mod files;
mod handles;
mod held;
#[cfg(any(test, target_os = "macos"))]
mod webauthn;
pub use held::Share;
mod drag;
mod extend;
mod leave;
mod list;
mod lens;
mod lost;
mod marks;
mod menu;
mod translation;
mod notices;
mod services;
mod outside;
mod panes;
mod addresses;
mod passwords;
mod luggage;
mod paste;
mod permissions;
mod notification;
mod pinch;
mod print;
mod restart;
mod skills;
mod snaps;
mod sound;
mod spelling;
mod stage;
mod swipe;
mod trouble;
mod zoom;

/// After this long without movement, tiles outside the view are dropped.
const TIDY_DELAY: Duration = Duration::from_secs(2);
/// A key that is held down is heard of again before that.
const KEY_HELD: Duration = Duration::from_secs(3);
/// What is seen of a key before the window has it comes to the window by then, if
/// no input method keeps it.
const KEY_COMES: Duration = Duration::from_millis(500);
/// Texts of a composition, and keys that are down, that are remembered.
const REMEMBERED: usize = 32;
/// Sizes that follow each other within this time are one movement.
const RESIZING: Duration = Duration::from_millis(50);
/// Time between frames of the loading indicator.
const LOADING_FRAME: Duration = Duration::from_millis(50);
/// After scrolling, the page learns what is under the pointer once it has
/// been still for this long.
const HOVER_DELAY: Duration = Duration::from_millis(100);
/// A page that wants to see the wheel first gets this long to answer.
const WHEEL_PATIENCE: Duration = Duration::from_millis(150);
/// Scripts can open tabs for this long after a click or key press.
const ACTIVATION: Duration = Duration::from_secs(5);
/// Vertical distance of an arrow key press or wheel notch in CSS px.
pub const LINE: f32 = 40.0;

/// Asks the user for files, one or several, and waits for the answer. Nothing
/// comes back if there is none.
#[derive(Clone)]
pub struct Chooser(pub Arc<dyn Fn(bool) -> Vec<PathBuf> + Send + Sync>);

impl std::fmt::Debug for Chooser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Chooser")
    }
}

impl Chooser {
    /// The dialog of the system.
    pub fn of_system() -> Option<Chooser> {
        // The names end with a character that none can contain.
        const ONE: &str = "POSIX path of (choose file) & character id 0";
        const MANY: &str = "set out to \"\"
repeat with f in (choose file with multiple selections allowed)
set out to out & POSIX path of f & character id 0
end repeat
out";
        cfg!(target_os = "macos").then(|| {
            Chooser(Arc::new(|multiple| {
                let script = if multiple { MANY } else { ONE };
                let out = std::process::Command::new("/usr/bin/osascript").args(["-e", script]).output();
                let text = out.ok().filter(|o| o.status.success()).and_then(|o| String::from_utf8(o.stdout).ok());
                let text = text.unwrap_or_default();
                // The last piece is the end of the line of output.
                let names = text.rsplit_once('\0').map_or("", |(names, _)| names);
                names.split('\0').filter(|n| n.starts_with('/')).map(PathBuf::from).collect()
            }))
        })
    }
}

/// Asks the user where to save a file, with a name to begin with, and waits for the answer.
#[derive(Clone)]
pub struct Saver(pub Arc<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>);

impl std::fmt::Debug for Saver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Saver")
    }
}

impl Saver {
    /// The dialog of the system, which also asks before a file is replaced.
    pub fn of_system() -> Option<Saver> {
        const SCRIPT: &str = "on run argv
return POSIX path of (choose file name default name (item 1 of argv)) & character id 0
end run";
        cfg!(target_os = "macos").then(|| {
            Saver(Arc::new(|name| {
                let out = std::process::Command::new("/usr/bin/osascript").args(["-e", SCRIPT, name]).output().ok()?;
                let text = String::from_utf8(out.stdout).ok().filter(|_| out.status.success())?;
                text.split_once('\0').map(|(path, _)| path).filter(|p| p.starts_with('/')).map(PathBuf::from)
            }))
        })
    }
}

/// Settings.
#[derive(Clone, Debug)]
pub struct Options {
    /// Search engine URL; `%s` stands for the search term.
    pub search_url: String,
    /// `search_url` was asked for, so the one in the profile does not count.
    pub search_given: bool,
    /// Load images.
    pub load_images: bool,
    /// Bytes of the shared HTTP cache, which makes going back fast.
    pub http_cache_bytes: usize,
    /// Print what pages write to the console.
    pub console: bool,
    /// Pages in background tabs are frozen after this time.
    pub freeze_after: Duration,
    /// Frozen tabs are discarded when they were not used for this time.
    pub discard_after: Duration,
    /// Bytes that the process should stay below. Background tabs give up what
    /// they hold for that.
    pub memory_budget: Option<u64>,
    /// Do the same when the system says that memory is short.
    pub system_pressure: bool,
    /// Most threads that paint tiles.
    pub raster_threads: usize,
    /// Where cookies and the HTTP cache are kept. Without one they are gone
    /// with the browser.
    pub profile: Option<Profile>,
    /// Where files are saved. Without a folder there are no downloads.
    pub downloads: Option<PathBuf>,
    /// Whoever has the window shows a print dialog, see [`Browser::take_print`]. Without it a page
    /// that is printed is saved as a PDF file.
    pub prints: bool,
    /// The same for the menu with the programs that something can be handed to, see
    /// [`Browser::take_share`]. Without it nothing is.
    pub shares: bool,
    /// Opens a file that was saved, if the user wants that; without it none is opened.
    pub file_opener: Option<FileOpener>,
    /// Asks the user for files that a form is to send.
    pub chooser: Option<Chooser>,
    /// The same for a folder.
    pub folders: Option<FolderChooser>,
    /// Asks him where to save a file with his passwords. Without it none is written.
    pub saver: Option<Saver>,
    /// The clipboard, for pictures and for pages that may read it.
    pub pasteboard: Option<clipboard::Pasteboard>,
    /// Where extensions of the Chrome Web Store come from, for tests; see [`crate::ext::market::ADDRESS`].
    pub extension_store: Option<String>,
    /// Opens what other programs are for, such as `mailto:`; without it nothing does.
    pub opener: Option<Opener>,
    /// Tells of the network, to load again what did not come; without it nothing does.
    pub network: Option<Network>,
    /// Shows notifications of pages that the user has allowed that; without it none may.
    pub notifier: Option<Notifier>,
    /// Keeps the screen on for a page that wants that; without it none can.
    pub keeper: Option<Keeper>,
    /// Shows what plays, and a film in a small window; without it the system hears of nothing, and no film gets one.
    pub stage: Option<Stage>,
    /// Finds out where the user is, for pages that he lets know; without it none can.
    pub locator: Option<Locator>,
    /// The languages of the user, like `de-DE`: hosts in their scripts are shown in letters,
    /// and pages and servers hear of the first two. Without any it is `en-US`.
    pub languages: Vec<String>,
    /// Makes sure that it is the user who wants to copy a saved password. Without it none can
    /// be copied.
    pub authenticator: Option<Authenticator>,
    /// Contact this machine only, for measurements.
    pub local_only: bool,
    /// A process of its own for each page of `http` and `https`, fenced in. An
    /// experiment: what does not work there is in `page/remote.rs`.
    pub page_processes: bool,
    /// That was said on the command line, so the settings do not count.
    pub page_processes_given: bool,
    /// The program for them; without it `leanium-page` next to this one.
    pub page_program: Option<PathBuf>,
    /// Allow WebGL through the fenced GPU process for this run.
    pub webgl: bool,
    /// The command line overrides the profile.
    pub webgl_given: bool,
    /// Come back after a crash.
    pub recovery: Option<Recovery>,
    /// The tabs to begin with: those from before a crash.
    pub saved: Saved,
    /// Whoever has the window can open more of them, see [`Browser::take_wish`]. Without that all tabs from
    /// before are in one.
    pub windows: bool,
    /// The window is a private one, and shows that. Its profile has to be one that keeps nothing.
    pub private: bool,
}

/// Leads nowhere. What is mistyped in a test does not leave the machine; the
/// program says where else to look.
pub const NO_SEARCH: &str = "http://127.0.0.1:9/?q=%s";

impl Default for Options {
    fn default() -> Self {
        Options {
            search_url: NO_SEARCH.into(),
            search_given: false,
            load_images: true,
            http_cache_bytes: 8 << 20,
            console: false,
            freeze_after: Duration::from_secs(30),
            discard_after: Duration::from_secs(3600),
            memory_budget: None,
            system_pressure: true,
            raster_threads: raster::DEFAULT_THREADS,
            profile: None,
            downloads: None,
            file_opener: None,
            prints: false,
            shares: false,
            chooser: None,
            folders: None,
            saver: None,
            pasteboard: None,
            extension_store: None,
            opener: None,
            network: None,
            notifier: None,
            keeper: None,
            stage: None,
            locator: None,
            languages: Vec::new(),
            authenticator: None,
            local_only: false,
            page_processes: false,
            page_processes_given: false,
            webgl: lean_shell::WEBGL_SUPPORTED,
            webgl_given: false,
            page_program: None,
            recovery: None,
            saved: Saved::default(),
            windows: false,
            private: false,
        }
    }
}

/// A window that nobody sees draws no frames. Its page moves on after this
/// time, so that it arrives.
const UNSEEN: Duration = Duration::from_millis(100);

/// How long the end of the process waits for the last messages of pages.
const LAST_WORDS: Duration = Duration::from_millis(200);

/// How a load changes the history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    New,
    /// In place of the current entry.
    Replace,
    Reload,
    Traverse(usize),
}

/// What a page has told about itself.
#[derive(Default)]
struct Live {
    /// After a prompt or a manual stop this document needs a click to ask again.
    capture_asked: bool,
    notifications: notification::Inbox,
    sound_host: std::sync::OnceLock<Option<String>>,
    local_mute: bool,
    translation: translation::State,
    listens: Listens,
    cursor: Option<Cursor>,
    link: Option<String>,
    overlay: Overlay,
    popup: Option<Popup>,
    /// The keyboard is in this field of a login form.
    login: Option<LoginField>,
    address_field: Option<LoginField>,
    /// It is in one for a new password.
    new_password: Option<Box<NewPassword>>,
    /// The script waits for an answer to this.
    dialog: Option<Box<dialogs::Asked>>,
    /// The entry of the list that Enter chooses, and the first one in sight.
    marked: (usize, usize),
    /// The picture for the tab.
    icon: Option<ui::Icon>,
    /// What the blocker has refused.
    tally: Option<Arc<lean_shell::blocker::Tally>>,
    /// It is no page, but says why there is none.
    trouble: Option<Box<crate::trouble::Trouble>>,
    /// What it plays already before it is shown.
    playing: Option<lean_ipc::stage::Playing>,
}

/// A page on its way. The current page stays visible until it can be shown.
struct Loading {
    service: services::Reply,
    page: PageHandle,
    url: String,
    /// See [`Entry::initiator`].
    initiator: Option<Initiator>,
    kind: Kind,
    started: Instant,
    /// The document has arrived.
    loaded: bool,
    info: Option<Box<LayoutInfo>>,
    scroll: (f32, f32),
    /// Where it should be scrolled to. The page may be too short for that yet.
    target: (f32, f32),
    /// It is the answer to a form that was posted.
    posted: bool,
    /// The user wants it, and not only the page that was there before.
    wanted: Wanted,
    live: Live,
    /// History entries that scripts have made already: URL, number, and
    /// whether it is a new one.
    moves: Vec<(String, u32, bool)>,
    drafts: Option<(String, Vec<u8>)>,
    /// What it wants of the user or the system before it is there.
    wishes: Vec<lean_shell::security::WantsPermission>,
}

/// The page on screen.
struct Shown {
    page: PageHandle,
    info: Box<LayoutInfo>,
    /// A layout for another window size, shown once its tiles are painted.
    next: Option<Box<LayoutInfo>>,
    /// Where the page wants to be scrolled to with `next`.
    next_scroll: Option<(f32, f32)>,
    /// Where to scroll once the page is long enough, unless the user does
    /// something before.
    target: Option<(f32, f32)>,
    posted: bool,
    /// The viewport last asked for.
    asked: Viewport,
    /// That of the newest layout, shown or not.
    laid: Viewport,
    /// A layout was replaced before it could be shown; the next one is not.
    skipped: bool,
    scroll: Scroll,
    /// It is magnified.
    lens: Option<Box<lens::Lens>>,
    live: Live,
    /// Wheel movements the page looks at first: number of the command, how
    /// long to wait, distance, and whether the wheel has notches.
    wheel: VecDeque<(u64, Instant, (f32, f32), bool)>,
    /// The last click or key press.
    touched: Option<Instant>,
    /// Which activation was a primary-Shift click, also for process pages.
    foreground_click: Option<u64>,
    /// There was one at some time.
    used: bool,
    /// Its command, and the last command whose effects are known here. In
    /// between, a click may have moved the focus.
    acting: u64,
    heard: u64,
}

impl Shown {
    /// Where the page is scrolled to when the next layout is shown.
    fn scroll_after(&self, next: &LayoutInfo) -> (f32, f32) {
        match self.next_scroll {
            Some((x, y)) => Scroll::at(x, y, limits(next)).offset(),
            None => moved_scroll(&self.info, next, self.scroll.offset()),
        }
    }
}

#[derive(Default)]
struct Tab {
    contact: contact::Endpoint,
    /// Stays the same wherever the tab is.
    number: access::TabNumber,
    /// Where a page wants to go by itself as soon as someone has seen it.
    later: Option<Navigation>,
    /// Since when it has done so without being on screen.
    unseen: Option<Instant>,
    history: History,
    /// The `sessionStorage` of its pages.
    storage: TabStorage,
    shown: Option<Shown>,
    loading: Option<Loading>,
    memory: PageMemory,
    /// The same by kind, with its pictures.
    holding: Holding,
    /// What is left of a page that was discarded.
    rest: Option<Rest>,
    /// When that is loaded again.
    wake: Wake,
    /// Whether the process of its page has ended.
    stopped: bool,
    /// What it looked like when it was left.
    picture: Option<Picture>,
    /// The same for other pages of its history.
    sights: swipe::Sights,
    frozen: bool,
    /// The discard request for this time in the background.
    parting: Option<u64>,
    /// When last left, or when first loaded in the background.
    used: Option<Instant>,
    /// It was asked for memory and has not given any; until then it is left alone.
    held: Option<Instant>,
    /// Its page is asked whether it may be left.
    leaving: Option<leave::Leaving>,
    /// That has been answered; what follows does not ask again.
    released: bool,
    /// It need not be asked again while the window is being closed.
    agreed: bool,
    /// What its last window had for it, while it is on its way to another one.
    luggage: Option<luggage::Luggage>,
    /// Its page wants something that needs a word of the user.
    wish: Option<permissions::Question>,
    /// It leads to another program.
    outside: outside::State,
    /// It stands in front of the others, and is small.
    pinned: bool,
    group: Option<Arc<crate::recover::TabGroup>>,
    /// The user has silenced it, and whether it is heard.
    muted: bool,
    sound: ui::Sound,
    /// Whether to save the password that was sent here.
    question: Option<passwords::Question>,
    addresses: std::collections::VecDeque<addresses::Question>,
    /// The password that was made for its page and is not sent yet.
    made: Option<passwords::Made>,
}

impl Tab {
    /// Whether the user is on the way elsewhere, so that the page that is still
    /// shown does not lead the tab any more; `touched` is when the user has done
    /// something in it, if that was why.
    fn is_leaving(&self, touched: Option<Instant>) -> bool {
        self.loading.as_ref().is_some_and(|l| match l.wanted {
            Wanted::No => false,
            Wanted::Click => touched.is_none(),
            Wanted::Typed => touched.is_none_or(|t| t <= l.started),
        })
    }

    /// The address: of the page being loaded, else of the current one.
    fn url(&self) -> &str {
        match (&self.loading, &self.shown) {
            (Some(l), _) => &l.url,
            (None, Some(s)) => &s.info.url,
            _ => self.rest.as_ref().map_or("", |r| &r.url),
        }
    }

    fn title(&self) -> String {
        let title = match (&self.shown, &self.loading) {
            (Some(s), _) if !s.info.title.is_empty() => &s.info.title,
            (Some(s), _) => &s.info.url,
            (None, Some(l)) => self.rest.as_ref().map_or(&l.url, |r| &r.title),
            _ => self.rest.as_ref().map_or("", |r| &r.title),
        };
        title.chars().take(100).collect()
    }

    fn icon(&self) -> Option<ui::Icon> {
        self.shown.as_ref().and_then(|s| s.live.icon.clone())
    }

    /// The pages that run in it, for the record of a crash.
    fn pages(&self) -> [PageId; 2] {
        [self.shown.as_ref().map_or(0, |s| s.page.id), self.loading.as_ref().map_or(0, |l| l.page.id)]
    }

    /// Whether it waits for the user to say that it may load.
    fn waits(&self) -> bool {
        self.wake != Wake::Shown && self.shown.is_none() && self.loading.is_none() && self.rest.is_some()
    }

    /// What of it comes back after a crash. Without an address, only its place
    /// does: what a sandbox confines must not come back without it.
    fn save(&self) -> SavedTab {
        let entry = self.history.current();
        let (scroll, led, posted) = match (&self.loading, &self.shown) {
            (Some(l), _) => (l.scroll, l.initiator.as_ref(), l.posted),
            (None, Some(s)) => (s.scroll.offset(), entry.and_then(|e| e.initiator.as_ref()), s.posted),
            (None, None) => (entry.map_or((0.0, 0.0), |e| e.scroll), entry.and_then(|e| e.initiator.as_ref()), false),
        };
        let space = led.map(|i| SPACES.iter().position(|s| *s == i.space && !i.sandbox.is_some()));
        // What script has made is gone by then, and its address is nobody's business.
        let made = self.url().starts_with("blob:");
        let url = if made || space == Some(None) { String::new() } else { self.url().to_owned() };
        let title = if made { String::new() } else { self.title() };
        let led = space.flatten().map(|s| s as u8);
        // Nobody sends a form twice without having been asked, or gets
        // something else in its place without a word.
        let wake = if posted { Wake::Asked } else { self.wake };
        SavedTab {
            url,
            title,
            scroll,
            pages: self.pages(),
            wake,
            led,
            pinned: self.pinned,
            group: self.group.clone(),
            history: Vec::new(),
        }
    }

    /// A tab that has not loaded its page yet.
    fn asleep(from: SavedTab) -> Tab {
        let space = from.led.map(|l| SPACES.get(usize::from(l)).copied().unwrap_or(AddressSpace::Public));
        let initiator = again(from.url.clone(), space, None, CacheMode::Default).initiator;
        let mut t = Tab {
            wake: from.wake,
            pinned: from.pinned,
            group: from.group,
            ..Tab::default()
        };
        let (url, title) = (from.url.clone(), from.title.clone());
        if !url.is_empty() {
            let here = Entry { url, title, scroll: from.scroll, document: 0, state: 0, initiator,
                posted: false, drafts: Default::default() };
            t.history = restart::restore(here, &from.history);
        }
        t.rest = Some(Rest { url: from.url, title: from.title, forms: Vec::new() });
        t
    }

    /// What it holds while it is not shown.
    fn state(&self) -> TabState {
        match (&self.shown, &self.loading, &self.rest) {
            (None, None, Some(_)) => TabState::Discarded,
            _ if self.frozen => TabState::Frozen,
            _ => TabState::Hidden,
        }
    }

    fn set_memory(&mut self, memory: PageMemory) {
        self.memory = memory;
        self.holding.set(&memory, self.frozen);
    }

    /// Whether it may be asked to give up memory.
    fn is_spare(&self, now: Instant) -> bool {
        self.shown.is_some() && self.loading.is_none() && self.held.is_none_or(|t| now >= t)
    }

    fn record_entry(&mut self, kind: Kind, entry: Entry) {
        // Opening the current address again does not add an entry.
        let same = self.history.current().is_some_and(|e| e.url == entry.url);
        match kind {
            Kind::New if !same => self.history.push(entry),
            Kind::New | Kind::Replace | Kind::Reload => match self.history.current_mut() {
                Some(e) => *e = entry,
                None => self.history.push(entry),
            },
            Kind::Traverse(i) => {
                self.history.go_to(i);
                if let Some(e) = self.history.current_mut() {
                    *e = entry;
                }
            }
        }
    }

    /// Notes the scroll offset in the history before leaving the page.
    fn save_scroll(&mut self) {
        if let (Some(s), Some(e)) = (&self.shown, self.history.current_mut()) {
            e.scroll = s.scroll.offset();
        }
    }
}

fn limits(info: &LayoutInfo) -> (f32, f32) {
    (
        info.content.0 - info.viewport.width,
        info.content.1 - info.viewport.height,
    )
}

/// The part of the page that a viewport shows, in device pixels.
fn view_of(info: &LayoutInfo, scroll: (f32, f32), area: PxRect) -> PxRect {
    let s = info.viewport.device_pixel_ratio;
    PxRect::new(
        (scroll.0 * s).round() as i32,
        (scroll.1 * s).round() as i32,
        area.w,
        area.h,
    )
}

/// The same with the place of the page in the window, for what moves in it.
fn sight_of(info: &LayoutInfo, view: PxRect) -> Sight {
    let area = PxRect::new(0, 0, view.w, view.h);
    Sight { area, scroll: (view.x, view.y), scale: info.viewport.device_pixel_ratio }
}

/// The parts that move, and where they are when the page shows `view`. What
/// depends on how far it is scrolled is found out here.
fn moving_in(info: &LayoutInfo, view: PxRect) -> Vec<MovingLayer> {
    let scale = info.viewport.device_pixel_ratio;
    let px = |v: i32| v as f32 / scale;
    let window = Rect::new(px(view.x), px(view.y), px(view.w), px(view.h));
    info.scene.moving().into_iter().map(|l| l.seen_from(window, scale)).collect()
}

/// Where a scroll offset is in a new layout: at the same fraction of the page
/// if the width changed.
fn moved_scroll(old: &LayoutInfo, new: &LayoutInfo, (x, y): (f32, f32)) -> (f32, f32) {
    let y = if old.viewport.width == new.viewport.width || old.content.1 <= 0.0 {
        y
    } else {
        y * new.content.1 / old.content.1
    };
    Scroll::at(x, y, limits(new)).offset()
}

/// Where tiles are.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    Screen,
    /// They come into view next. Unlike others outside they are not packed, so
    /// that this thread need not unpack them.
    Near,
    Far,
}

/// Everything the window can do for one layout, collected over all of them.
#[derive(Default)]
struct Plan {
    /// Tiles that are of use.
    keep: HashSet<TileKey>,
    /// Tiles that were looked at. Not the same as `keep`: what is only kept to
    /// be shown until another tile is there may still have to be painted.
    seen: HashSet<TileKey>,
    /// Tiles to paint, most urgent first.
    jobs: Vec<Job>,
    /// Every tile may be packed, as none is drawn from memory.
    packs: bool,
}

impl Plan {
    /// Adds tiles of a layout. Returns the rows that the page has to record.
    fn add(&mut self, have: &Tiles, info: &LayoutInfo, tiles: &[(u32, u32)], place: Place) -> Vec<u32> {
        let mut rows = Vec::new();
        info.scene.saw(tiles.iter().map(|t| t.1));
        for spot in info.scene.spots(tiles) {
            if !spot.fresh && rows.last() != Some(&spot.row) {
                rows.push(spot.row);
            }
            let Some(key) = spot.key else { continue };
            let there = have.cache.get(&key);
            if there.is_none() {
                self.keep.extend(spot.before);
            }
            // To change between packed and not, tiles are painted again. That
            // costs less than doing it on this thread.
            let useful = there.is_some_and(|t| match place {
                Place::Screen => true,
                Place::Near => self.packs || !t.is_packed(),
                Place::Far => t.dense || !matches!(t.pixels, Pixels::Bitmap(_)),
            });
            self.keep.insert(key);
            if self.seen.insert(key) && !useful {
                let job = info.scene.job(key, self.packs || place == Place::Far);
                if job.is_none() && there.is_none() {
                    // Another layout may have what this tile is made of.
                    self.seen.remove(&key);
                    if info.scene.want(spot.row) && rows.last() != Some(&spot.row) {
                        rows.push(spot.row);
                    }
                }
                self.jobs.extend(job);
            }
        }
        rows
    }

    /// Adds the parts of a layout that do not scroll.
    fn add_layers(&mut self, have: &Tiles, info: &LayoutInfo) {
        self.jobs.extend(info.scene.layer_jobs(|k| !have.layers.contains_key(k)));
        for (_, key, before) in info.scene.layers().into_iter().flatten() {
            if !have.layers.contains_key(&key) {
                self.keep.extend(before);
            }
            self.keep.insert(key);
        }
    }

    /// Adds the parts of a layout that move.
    fn add_moving(&mut self, moving: &mut Moving, have: &Tiles, info: &LayoutInfo, view: PxRect) {
        let ready = |k: &TileKey| have.layers.contains_key(k);
        moving.want(&moving_in(info, view), &sight_of(info, view), ready, &mut self.jobs, |k| {
            self.keep.insert(k);
        });
    }
}

/// The painted tiles of the active tab.
struct Tiles {
    cache: TileCache,
    /// The parts that do not scroll. They are not many.
    layers: HashMap<TileKey, Tile>,
    /// The parts that move; their pictures are among the layers.
    moving: Moving,
    /// What is of use now; everything else is dropped.
    keep: HashSet<TileKey>,
}

impl Tiles {
    fn bytes(&self) -> usize {
        self.cache.bytes() + self.layers.values().map(Tile::bytes).sum::<usize>()
    }

    fn clear(&mut self) {
        self.cache.clear();
        self.layers.clear();
        self.moving.clear();
        self.keep.clear();
    }

    /// Whether everything a layout shows in a view is painted.
    fn complete(&self, info: &LayoutInfo, view: PxRect) -> bool {
        let ready = |k: &TileKey| self.cache.contains(k);
        let spots = info.scene.spots(&visible(view, info.content_px));
        spots.iter().all(|s| s.fresh && s.key.as_ref().is_some_and(ready))
            && info.scene.layers().is_some_and(|l| l.iter().all(|l| self.layers.contains_key(&l.1)))
            && self.moving.complete(&moving_in(info, view), &sight_of(info, view), |k| self.layers.contains_key(k))
    }
}

/// The debug panel as drawn last.
struct Panel {
    picture: Above,
    drawn: Instant,
}

/// Browser lists above the page and its select popup, front to back.
enum ListHit {
    Downloads(f32, f32),
    Suggestion(usize),
    Menu(usize),
}

/// Something small that lies above the page.
struct Above {
    at: (i32, i32),
    pixels: PageVec<u32>,
    width: u32,
    id: u64,
}

impl Above {
    fn new(at: (i32, i32), pixels: PageVec<u32>, width: u32) -> Above {
        let id = Image::of(&pixels, width).id;
        Above { at, pixels, width, id }
    }

    fn draw(&self, f: &mut Frame, area: PxRect) {
        f.blend(self.at.0, self.at.1, Image { pixels: &self.pixels, width: self.width, id: self.id }, area);
    }
}

/// What the last frames looked like.
#[derive(Default)]
struct Drawn {
    whole: PxRect,
    marks: Vec<Mark>,
    /// What each of them changed, the last one first.
    changes: VecDeque<Vec<PxRect>>,
}

impl Drawn {
    /// More than there are surfaces in turn.
    const FRAMES: usize = 8;

    /// Adds a frame, one that looks like the one before only if `always`.
    /// Returns whether it looks different.
    fn add(&mut self, whole: PxRect, marks: Vec<Mark>, always: bool) -> bool {
        // Of the first one nobody has seen anything.
        let first = self.whole != whole || self.changes.is_empty();
        if first {
            *self = Drawn { whole, ..Drawn::default() };
        }
        let new = changes(&self.marks, &marks);
        let differs = first || !new.is_empty();
        self.marks = marks;
        if !differs && !always {
            return false;
        }
        self.changes.truncate(Self::FRAMES - 1);
        self.changes.push_front(new);
        differs
    }

    /// What is different from `age` frames ago; `None` if all of it can be.
    fn since(&self, age: usize) -> Option<Vec<PxRect>> {
        let of = (1..=self.changes.len()).contains(&age).then(|| self.changes.range(..age))?;
        Some(joined(of.flatten().copied()))
    }
}

/// Memory of one tab, for the debug panel and statistics.
#[derive(Clone, Debug)]
pub struct TabMemory {
    /// Page title.
    pub title: String,
    /// What the page holds.
    pub page: PageMemory,
    /// Bytes of its tiles, or of its picture in the background.
    pub tiles: usize,
    /// What the page holds, by kind.
    pub account: MemoryAccount,
    /// What state it is in.
    pub state: TabState,
}

/// Loads an address again. A page cannot lead to a more private
/// network by having the user do that: `space` is where the page came from that
/// led to the address, if one did.
/// `led` is who led there; a sandbox for the tab stays.
fn again(url: String, space: Option<AddressSpace>, led: Option<&Initiator>, cache_mode: CacheMode) -> Navigation {
    // What script has made is only there as long as somebody has it.
    if let Some(by) = led.filter(|i| i.made.as_ref().is_some_and(|m| m.is_at(&url))) {
        return Navigation { url, initiator: Some(by.clone()), cache_mode, ..Navigation::default() };
    }
    let sandbox = led.map(|i| i.sandbox.clone()).unwrap_or_default();
    let target = parse_input_url(&url).ok().filter(|u| matches!(u.scheme(), "http" | "https") || sandbox.is_some());
    let initiator = target.zip(space).map(|(u, s)| Initiator { sandbox, ..Initiator::again(u, s) });
    Navigation { url, initiator, cache_mode, ..Navigation::default() }
}

/// The search in a page.
struct Find {
    page: PageId,
    edit: LineEdit,
    /// The keyboard is there.
    focused: bool,
    found: Found,
}

/// Who wants a page that is on its way.
#[derive(Clone, Copy, PartialEq)]
enum Wanted {
    /// A page, by itself.
    No,
    /// The user has clicked in a page.
    Click,
    /// The user, whatever pages say.
    Typed,
}

/// The networks by the number they have in a saved tab.
const SPACES: [AddressSpace; 3] = [AddressSpace::Loopback, AddressSpace::Local, AddressSpace::Public];

/// What a frame shows of the page.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Showing {
    #[default]
    Nothing,
    /// What the tab looked like when it was left.
    Picture,
    Page,
}

/// A tab was shown again.
struct Entered {
    from: TabState,
    at: Instant,
    first: Option<Duration>,
}

/// The browser.
pub struct Browser {
    /// Bookmarks, suggestions and what goes with them.
    user: user::State,
    /// The tab that is moved, and the list in the profile.
    row: tabs::State,
    /// What the windows of the profile share, and which of them this is.
    house: Rc<House>,
    window: u64,
    /// Those of the languages of the user.
    scripts: hosts::Scripts,
    /// The context menu.
    menu: menu::State,
    /// The picture that is to be copied.
    copy: copy::State,
    paste: Option<paste::Pending>,
    notices: permissions::State,
    /// The pointer that a page holds, and what one hands on.
    held: held::State,
    #[cfg(target_os = "macos")]
    security_key: Option<webauthn::Job>,
    /// Pages that did not come.
    trouble: trouble::State,
    /// The bookmark bar.
    marks: marks::State,
    /// The pages that are silenced.
    sounds: sound::State,
    captures: capture::State,
    /// What goes to the printer.
    print: print::State,
    /// The files that pages have been given.
    handles: handles::State,
    staged: stage::State,
    passwords: passwords::State,
    address_editor: Option<Box<addresses::Editor>>,
    /// What someone reads who does not see the window.
    access: access::State,
    /// Words that are written wrong.
    spelling: spelling::State,
    dragging: drag::State,
    /// Pages of extensions that are in no tab.
    panes: panes::State,
    /// Notifications of extensions.
    cards: notices::State,
    service_focus: bool,
    /// The key that comes next, by itself.
    bare: extend::Bare,
    /// Two fingers that make the page larger.
    pinch: pinch::State,
    /// What they do at the ends of the page.
    pulls: swipe::State,
    options: Options,
    shared: Arc<Shared>,
    /// The threads that paint its tiles.
    raster: Raster,
    /// What the pages were told of the system.
    motion: bool,
    dark: bool,
    inbox: Inbox,
    waker: Waker,
    tabs: Vec<Tab>,
    active: usize,
    size: (u32, u32),
    scale: f32,
    tiles: Tiles,
    /// What the user chooses at the moment.
    choosing: Option<Arc<Mutex<Option<(PageId, u64, Vec<PathBuf>)>>>>,
    /// The page that fills the screen, and the name of the document in it.
    full: Option<(PageId, FullscreenName)>,
    window_full: bool,
    auto_hide: bool,
    toolbar_hidden: bool,
    revealed: bool,
    /// Escape has ended that and was still down then. The release may never come.
    escaped: Option<Instant>,
    /// The keys whose press a page has got, with that page. It gets the release of
    /// no others.
    down: Vec<(PageId, Key)>,
    /// The window has the keyboard.
    in_front: bool,
    /// Whether Leanium may look for updates.
    update_question: crate::updates::Question,
    /// Since when it has shown this tab without a break.
    in_front_since: Instant,
    downloads: Downloads,
    /// The list of them is open.
    listing: bool,
    suggestion_clip: ui::PanelClip,
    menu_clip: ui::PanelClip,
    popup_clip: ui::PanelClip,
    download_clip: ui::PanelClip,
    toolbar: Toolbar,
    toolbar_dirty: bool,
    /// Where the tabs begin and end.
    ends: ui::Ends,
    /// The strip of tabs is the bar of the window.
    is_bar: bool,
    /// Nothing of the window can be seen.
    covered: bool,
    dirty: bool,
    drawn: Drawn,
    edit: LineEdit,
    focused: bool,
    /// The search in the page, while it is open.
    find: Option<Find>,
    /// What was looked for last.
    sought: String,
    selection_request: Option<(PageId, Option<bool>)>,
    hover: Option<Zone>,
    pointer: (f32, f32),
    /// The button that went down in the page, and with which modifiers.
    pressed: Option<(u8, Mods)>,
    selecting: bool,
    hover_at: Option<Instant>,
    /// Scrollbars of the page on screen.
    bars: Bars<()>,
    /// When a scrollbar, also one inside the page, looks different next.
    bars_at: Option<Instant>,
    /// The caret of the page.
    blink: blink::Blink,
    /// An input method is at work; in the address, on this range.
    composing: Option<Option<std::ops::Range<usize>>>,
    /// It has taken its text back, and may commit it now.
    uncomposed: bool,
    /// What the input method has sent last, until it is done.
    preedit: String,
    /// What it was before. An input method may go back to that by itself.
    composed_before: Vec<String>,
    /// When the page was moved for a frame that is not drawn yet.
    ticked: Option<Instant>,
    /// How often the page was moved.
    ticks: usize,
    /// The button went down on one of the page.
    on_bar: bool,
    /// When the oldest input came whose effect on the page is not shown yet.
    acted_at: Option<Instant>,
    /// Times from input to the frame that shows its effect, in ms.
    updates: VecDeque<f32>,
    /// The frame drawn next shows an update of the page.
    updated: bool,
    /// Paint tiles before they are visible; off while nothing moves.
    prefetch: bool,
    resize_at: Option<Instant>,
    tidy_at: Option<Instant>,
    /// The bar tells the size of the page; see `zoom.rs`.
    zoom_until: Option<Instant>,
    default_zoom: Option<u16>,
    /// What the bar says of the blocker.
    refused: Option<(u32, bool)>,
    /// The window is being closed; see `leave.rs`.
    quit: leave::Quit,
    loading_at: Option<Instant>,
    input_at: Option<Instant>,
    panel_on: bool,
    panel: Option<Panel>,
    dev: dev::State,
    found_link: Option<Option<Rect>>,
    evaluated: Option<Result<String, String>>,
    contains: Option<bool>,
    /// What the last frame could not show.
    gaps: Gaps,
    showing: Showing,
    entered: Option<Entered>,
    returns: Vec<Return>,
    /// When the window got a size that the page was not told yet, and those
    /// that it was told but is not shown at yet.
    resized: (Option<Instant>, Vec<(Viewport, Instant)>),
    /// Times until it was, in ms.
    resizes: Vec<f32>,
    /// Tells of changes, unless the system cannot.
    watch: Option<PressureWatch>,
    /// It has done so.
    alarmed: Arc<AtomicBool>,
    /// When to look at the memory again.
    tend_at: Instant,
    /// Caches were trimmed since memory became short.
    trimmed: bool,
    /// Pages have ended since freed memory was last given back; this is how
    /// often that may still be put off, plus one.
    sweeps: u32,
    /// Tiles stay packed; the GPU has the ones on screen.
    packs: bool,
    /// The last change of the window size.
    resized_at: Option<Instant>,
    /// The same, until a layout for that size is shown.
    settling: Option<Instant>,
    settles: Vec<f32>,
    /// Frame times.
    pub stats: FrameStats,
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.close();
    }
}

mod groups;
#[cfg(test)]
mod rune_tests;
mod house;
mod tabs;
mod updates;
mod user;
pub use house::{House, Wish};
pub use print::Print;
pub use tabs::Thrown;
use house::What;
mod vault;

/// So much of an address is shown. A page can give itself one of megabytes.
const MOST_SHOWN: usize = 2000;

/// The part of an address that the address bar has.
fn start_of(url: &str) -> &str {
    let mut end = url.len().min(MOST_SHOWN);
    while !url.is_char_boundary(end) {
        end -= 1;
    }
    &url[..end]
}

impl Browser {
    /// A browser without tabs for a window of `size` device pixels. `waker` is
    /// called on other threads when [`update`](Self::update) should run.
    pub fn new(options: Options, size: (u32, u32), scale: f32, waker: Waker) -> Browser {
        let (house, first) = House::found(options, waker);
        Browser::in_house(house, first.what, size, scale)
    }

    /// One more window of a house.
    fn in_house(house: Rc<House>, what: What, size: (u32, u32), scale: f32) -> Browser {
        let window = house.enter();
        let mut b = Browser::raw(house, window, false);
        b.toolbar.colors = colors::of(b.dark);
        let (bar, zoom) = {
            let store = b.home_store();
            (store.settings.bookmark_bar, store.settings.default_zoom)
        };
        b.default_zoom = zoom;
        b.marks.on = bar;
        b.set_size(size, scale);
        b.tend_marks(Instant::now());
        b.furnish(what, Instant::now());
        b
    }

    /// One that shows nothing yet. `is_part` says that it is only a part of this window, see
    /// `panes`.
    fn raw(house: Rc<House>, window: u64, is_part: bool) -> Browser {
        let (shared, waker, options) = (house.shared.clone(), house.waker(), house.options().clone());
        let alarmed = Arc::new(AtomicBool::new(false));
        let watch = (options.system_pressure && !is_part).then(|| {
            let (news, wake) = (alarmed.clone(), waker.clone());
            PressureWatch::new(&OsPressureConfig::default(), move |_| {
                news.store(true, Ordering::Release);
                wake();
            })
        });
        // The threads of a pool come and go with its work, so one that rests has none.
        let raster = Raster::new(options.raster_threads, shared.session.load.image_decoded_budget, waker.clone());
        let motion = shared.reduces_motion.load(Ordering::Acquire);
        let dark = shared.dark.load(Ordering::Acquire);
        Browser {
            user: user::State::default(),
            row: tabs::State::default(),
            window,
            scripts: hosts::Scripts::of(&options.languages),
            menu: menu::State::default(),
            copy: copy::State::default(),
            paste: None,
            notices: permissions::State::default(),
            held: held::State::default(),
            #[cfg(target_os = "macos")]
            security_key: None,
            trouble: trouble::State::default(),
            marks: marks::State::default(),
            sounds: sound::State::default(),
            captures: capture::State::default(),
            print: print::State::default(),
            handles: handles::State::default(),
            staged: stage::State::default(),
            passwords: passwords::State::default(),
            address_editor: None,
            access: access::State::default(),
            spelling: spelling::State::default(),
            dragging: drag::State::default(),
            panes: panes::State::default(),
            cards: notices::State::default(),
            service_focus: false,
            bare: Default::default(),
            pinch: pinch::State::default(),
            pulls: swipe::State::default(),
            choosing: None,
            full: None,
            window_full: false,
            auto_hide: false,
            toolbar_hidden: false,
            revealed: false,
            escaped: None,
            down: Vec::new(),
            find: None,
            sought: String::new(),
            selection_request: None,
            in_front: true,
            update_question: Default::default(),
            in_front_since: Instant::now(),
            downloads: house.downloads(),
            listing: false,
            options,
            shared,
            house,
            raster,
            motion,
            dark,
            inbox: Inbox::default(),
            waker,
            tabs: Vec::new(),
            active: 0,
            size: (1, 1),
            scale: 1.0,
            tiles: Tiles { cache: TileCache::new(0), layers: HashMap::new(), moving: Moving::default(), keep: HashSet::new() },
            #[cfg(feature = "rune-ui")]
            toolbar: Toolbar::for_window(),
            #[cfg(not(feature = "rune-ui"))]
            toolbar: Toolbar::new(),
            suggestion_clip: Default::default(),
            menu_clip: Default::default(),
            popup_clip: Default::default(),
            download_clip: Default::default(),
            toolbar_dirty: true,
            ends: ui::Ends::default(),
            is_bar: false,
            covered: false,
            dirty: true,
            drawn: Drawn::default(),
            edit: LineEdit::default(),
            focused: false,
            hover: None,
            pointer: (-1.0, -1.0),
            pressed: None,
            selecting: false,
            hover_at: None,
            bars: Bars::default(),
            bars_at: None,
            blink: blink::Blink::default(),
            composing: None,
            uncomposed: false,
            preedit: String::new(),
            composed_before: Vec::new(),
            ticked: None,
            ticks: 0,
            on_bar: false,
            acted_at: None,
            updates: VecDeque::new(),
            updated: false,
            prefetch: true,
            resize_at: None,
            tidy_at: None,
            zoom_until: None,
            default_zoom: None,
            refused: None,
            quit: Default::default(),
            loading_at: None,
            input_at: None,
            panel_on: false,
            panel: None,
            dev: dev::State::default(),
            found_link: None,
            evaluated: None,
            contains: None,
            gaps: Gaps::default(),
            showing: Showing::default(),
            entered: None,
            returns: Vec::new(),
            resized: (None, Vec::new()),
            resizes: Vec::new(),
            watch: watch.and_then(Result::ok),
            alarmed,
            tend_at: Instant::now() + TEND,
            trimmed: false,
            sweeps: 0,
            packs: false,
            resized_at: None,
            settling: None,
            settles: Vec::new(),
            stats: FrameStats::default(),
        }
    }

    /// What it shares with the other windows of its profile, and the way to more of them.
    pub fn house(&self) -> Rc<House> {
        self.house.clone()
    }

    fn german(&self) -> bool {
        self.options.languages.first().is_some_and(|l| l.split('-').next().is_some_and(|s| s.eq_ignore_ascii_case("de")))
    }

    /// Whether this is a private window: nothing of it is kept.
    pub fn is_private(&self) -> bool {
        self.options.private
    }

    /// What comes back of the window after a crash.
    pub fn saved(&self) -> Saved {
        let encrypted = !self.is_private() && self.shared.client.profile().is_encrypted();
        let mut saved = Saved::of(self.tabs.iter().map(Tab::save), self.active);
        if encrypted {
            let mut room = crate::recover::HISTORIES;
            let order = (saved.active..saved.tabs.len()).chain(0..saved.active);
            for i in order {
                if room == 0 { break; }
                let Some((tab, out)) = self.tabs.get(i).zip(saved.tabs.get_mut(i)) else { break };
                if !out.url.is_empty() {
                    let bytes = restart::save(tab, self.house.history_cleared.get());
                    if bytes.len() <= room {
                        room -= bytes.len();
                        out.history = bytes;
                    }
                }
            }
        }
        saved
    }

    /// The state and the address of each tab, for tests.
    pub fn tabs_line(&self) -> String {
        let state = |i: usize, t: &Tab| match (t.wake, t.waits()) {
            (Wake::Guilty, true) => "guilty",
            (_, true) if t.url().is_empty() => "lost",
            (_, true) if t.stopped => "stopped",
            (_, true) => "asks",
            _ if i == self.active => "active",
            _ => t.state().name(),
        };
        let tab = |(i, t): (usize, &Tab)| format!("{}{} {}", if i == self.active { "*" } else { "" }, state(i, t), t.url());
        self.tabs.iter().enumerate().map(tab).collect::<Vec<_>>().join(", ")
    }

    /// Has the thread of a page end the process, for tests: of the first page
    /// whose address contains `text`. If that is one of its own, only that one ends. Returns false if there is none.
    pub fn crash(&self, text: &str) -> bool {
        let shown = self.tabs.iter().filter(|t| t.url().contains(text)).find_map(|t| t.shown.as_ref());
        shown.inspect(|s| s.page.crash()).is_some()
    }

    fn set_size(&mut self, size: (u32, u32), scale: f32) {
        self.size = (size.0.max(1), size.1.max(1));
        self.scale = if scale.is_finite() {
            scale.clamp(0.25, 8.0)
        } else {
            1.0
        };
        let area = self.page_area();
        self.tiles
            .cache
            .set_budget(budget_for(area.w as u32, area.h as u32));
        self.toolbar_dirty = true;
        self.dirty = true;
    }

    /// The window has another size (device pixels) or scale factor. The old
    /// contents stay until the page is laid out again.
    pub fn resize(&mut self, size: (u32, u32), scale: f32, now: Instant) {
        if (size.0.max(1), size.1.max(1)) == self.size && scale == self.scale {
            return;
        }
        self.set_size(size, scale);
        self.lay_out_again(now);
    }

    /// The page has another part of the window than before.
    fn lay_out_again(&mut self, now: Instant) {
        self.resize_at.get_or_insert(now);
        self.resized.0.get_or_insert(now);
        self.resized_at = Some(now);
        self.settling = Some(now);
        self.raster.hurry(true);
        self.tidy_at = Some(now + TIDY_DELAY);
        self.refresh_tiles();
    }

    fn toolbar_px(&self) -> i32 {
        (self.top() * self.scale).round() as i32
    }

    /// The part of the window below the toolbar that the page of the tab has, in device pixels.
    pub fn page_area(&self) -> PxRect {
        let top = self.toolbar_px();
        PxRect::new(
            0,
            top,
            (self.size.0 as i32 - self.panes.room()).max(1),
            (self.size.1 as i32 - top).max(1),
        )
    }

    // ----- state for the owner and for scripts -----

    /// Whether something changed since the last frame.
    pub fn needs_frame(&self) -> bool {
        self.dirty || self.toolbar_dirty || self.panes.needs_frame()
    }

    /// Whether the page is moving, so that frames are needed one after another.
    pub fn moving(&self) -> bool {
        self.glides() || self.pulls_back() || self.shown().is_some_and(|s| s.scroll.moving()) || self.panes.moving()
    }

    /// How often the page was moved, which is once per frame.
    pub fn ticks(&self) -> usize {
        self.ticks
    }

    /// Whether the user is just changing the size of the window.
    pub fn resizing(&self, now: Instant) -> bool {
        self.resized_at.is_some_and(|t| now.saturating_duration_since(t) < RESIZING)
    }

    /// Whether the user wants less motion, which all pages are told.
    pub fn set_reduced_motion(&mut self, on: bool) {
        self.shared.reduces_motion.store(on, Ordering::Release);
        if std::mem::replace(&mut self.motion, on) == on {
            return;
        }
        for t in &self.tabs {
            let pages = t.shown.iter().map(|s| &s.page).chain(t.loading.iter().map(|l| &l.page));
            for p in pages {
                p.send(Command::ReduceMotion(on));
            }
        }
        self.panes.browsers().for_each(|b| b.set_reduced_motion(on));
    }

    /// Whether the system is in dark mode. The window follows with the next frame, and all
    /// pages are told, which stay as they are otherwise.
    pub fn set_dark_mode(&mut self, on: bool) {
        self.shared.dark.store(on, Ordering::Release);
        if std::mem::replace(&mut self.dark, on) == on {
            return;
        }
        self.toolbar.colors = colors::of(on);
        self.panel = None;
        (self.dirty, self.toolbar_dirty) = (true, true);
        for t in &self.tabs {
            let pages = t.shown.iter().map(|s| &s.page).chain(t.loading.iter().map(|l| &l.page));
            for p in pages {
                p.send(Command::DarkMode(on));
            }
        }
        self.panes.browsers().for_each(|b| b.set_dark_mode(on));
    }

    /// The window is minimized or covered by others, or not any more. The page
    /// in front is told; those of other tabs are hidden anyway.
    pub fn set_covered(&mut self, on: bool) {
        if std::mem::replace(&mut self.covered, on) == on {
            return;
        }
        if let Some(t) = self.tabs.get(self.active) {
            let pages = t.shown.iter().map(|s| &s.page).chain(t.loading.iter().map(|l| &l.page));
            for p in pages {
                p.send(Command::Covered(on));
            }
        }
        self.panes.browsers().for_each(|b| b.set_covered(on));
    }

    /// When [`update`](Self::update) should run even without input.
    pub fn next_wakeup(&self, now: Instant) -> Option<Instant> {
        [
            self.moving().then(|| self.ticked.map_or(now, |t| t + UNSEEN)),
            self.resize_at,
            self.tidy_at,
            self.translation_at(),
            self.zoom_until,
            self.loading_at,
            self.hover_at,
            self.bars_at,
            self.blink.wake_at(),
            self.shown().and_then(|s| s.wheel.front()).map(|w| w.1),
            Some(self.tend_at),
            self.house.looks_at(self.window),
            self.user.notice().map(|n| n.1),
            self.user.keeps_at(),
            self.setting_due(),
            self.user.query_at(),
            self.row.wake_at(),
            self.leave_at(),
            self.wishes_at(),
            #[cfg(target_os = "macos")]
            self.security_key.as_ref().map(|_| now + Duration::from_millis(40)),
            self.stage_at(),
            self.outside_at(),
            self.trouble.wake_at(),
            self.sounds.wake_at(),
            self.updates_at(),
            self.extensions_at(),
            self.passwords_at(),
            self.reading_at(),
            self.spelling.wake_at(),
            self.dragging.wake_at(),
            self.pinch_wakes(),
            self.cover_wakes(),
            self.panes.wake_at(now),
            self.cards.wake_at(),
            self.house.services.wake_at(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Whether the active tab is loading.
    pub fn loading(&self) -> bool {
        self.tab().is_some_and(|t| t.loading.is_some())
    }

    /// Whether the page is loaded and complete on screen, whatever its scripts
    /// are doing.
    pub fn complete(&self) -> bool {
        self.tab().is_some_and(|t| t.loading.is_none() && t.shown.is_some())
            && self.resize_at.is_none()
            && !self.moving()
            && self.gaps == Gaps::default()
    }

    /// Whether everything is loaded, laid out and painted, nothing moves and
    /// no script will run for a while.
    pub fn settled(&self) -> bool {
        // Before the inbox: a page posts first and rests then.
        let quiet = |t: &Tab| t.shown.as_ref().is_none_or(|s| s.page.quiet() && s.wheel.is_empty());
        if !self.tabs.iter().all(quiet) {
            return false;
        }
        let laid_out = |s: &Shown| s.next.is_none() && s.asked == s.info.viewport;
        let idle = |t: &Tab| t.loading.is_none() && t.shown.as_ref().is_none_or(laid_out);
        self.paste.is_none()
            && self.tabs.iter().all(idle)
            && self.resize_at.is_none()
            && self.hover_at.is_none()
            && !self.dragging.is_going()
            && !self.needs_frame()
            && !self.moving()
            && self.gaps == Gaps::default()
            && !self.scenes().any(|s| s.has_news() || s.is_behind())
            && self.raster.idle()
            && self
                .inbox
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
            && self.panes.settled()
    }

    /// The scenes that the active tab shows, or will show.
    fn scenes(&self) -> impl Iterator<Item = &Scene> {
        let t = self.tab();
        let shown = t.and_then(|t| t.shown.as_ref());
        let loading = t.and_then(|t| t.loading.as_ref()?.info.as_ref());
        let infos = [shown.map(|s| &s.info), shown.and_then(|s| s.next.as_ref()), loading];
        infos.into_iter().flatten().map(|i| &*i.scene)
    }

    fn tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    fn shown(&self) -> Option<&Shown> {
        self.tab()?.shown.as_ref()
    }

    fn shown_mut(&mut self) -> Option<&mut Shown> {
        self.tabs.get_mut(self.active)?.shown.as_mut()
    }

    /// Address of the current page.
    pub fn url(&self) -> &str {
        self.shown().map_or("", |s| &s.info.url)
    }

    /// Title of the current page.
    pub fn title(&self) -> &str {
        self.shown().map_or("", |s| &s.info.title)
    }

    /// Names the layout that is shown: another one means that the page was laid
    /// out or painted anew.
    pub fn layout_id(&self) -> u64 {
        self.shown().map_or(0, |s| s.info.layout)
    }

    /// Whether the current page is an error page.
    pub fn failed(&self) -> bool {
        self.shown().is_some_and(|s| s.info.failed)
    }

    /// Whether the active tab has a picture, for tests.
    pub fn has_icon(&self) -> bool {
        self.tab().is_some_and(|t| t.icon().is_some())
    }

    /// Text of the address bar.
    pub fn address(&self) -> &str {
        self.edit.text()
    }

    /// Scroll offset and its limits in CSS px.
    pub fn scroll(&self) -> ((f32, f32), (f32, f32)) {
        self.shown()
            .map_or_else(Default::default, |s| (s.scroll.offset(), s.scroll.limits()))
    }

    /// Time the last layout of the current page took.
    pub fn layout_time(&self) -> Duration {
        self.shown().map_or(Duration::ZERO, |s| s.info.time)
    }

    /// Number of tabs and the active one.
    pub fn tab_count(&self) -> (usize, usize) {
        (self.tabs.len(), self.active)
    }

    /// Bytes in the tile cache, its budget, and the number of tiles.
    pub fn tile_usage(&self) -> (usize, usize, usize) {
        let plain = self.shown().and_then(|s| s.lens.as_ref()).map_or(0, |l| l.bytes());
        (self.tiles.bytes() + plain, self.tiles.cache.budget(), self.tiles.cache.len() + self.tiles.layers.len())
    }

    /// Number of raster threads, and the bytes of decoded images they hold.
    pub fn raster_usage(&self) -> (usize, usize) {
        self.raster.usage()
    }

    /// Page, frame and worker helpers across all windows, including starts
    /// and shutdowns, and their combined reported footprint in bytes.
    pub fn page_processes(&self) -> (usize, usize) {
        self.shared.page_program.processes.totals()
    }

    /// Memory of each tab.
    pub fn tab_memory(&self) -> Vec<TabMemory> {
        self.tabs
            .iter()
            .enumerate()
            .map(|(i, t)| TabMemory {
                title: t.title(),
                page: t.memory,
                tiles: match &t.picture {
                    _ if i == self.active => self.tiles.bytes(),
                    picture => picture.as_ref().map_or(0, Picture::bytes),
                },
                account: t.holding.account().clone(),
                state: if i == self.active { TabState::Active } else { t.state() },
            })
            .collect()
    }

    /// Times from a new window size to the first frame with a layout that takes
    /// it into account, in ms.
    pub fn resize_latency(&self) -> impl Iterator<Item = f32> + '_ {
        self.resizes.iter().copied()
    }

    /// Times from the last of several changes of the window size to the frame
    /// that shows the page laid out for it, in ms.
    pub fn settle_latency(&self) -> impl Iterator<Item = f32> + '_ {
        self.settles.iter().copied()
    }

    /// How long it took to show tabs again.
    pub fn returns(&self) -> &[Return] {
        &self.returns
    }

    /// Takes all tabs in the background to a state now, except those that must
    /// stay as they are.
    pub fn retire(&mut self, to: TabState) {
        for (_, t) in self.tabs.iter_mut().enumerate().filter(|(i, _)| *i != self.active) {
            let Some(s) = t.shown.as_ref().filter(|_| t.loading.is_none()) else { continue };
            match to {
                TabState::Frozen if !t.frozen => s.page.freeze(true),
                TabState::Discarded if !s.posted => t.parting = Some(s.page.part()),
                _ => {}
            }
        }
    }

    /// The window title.
    pub fn window_title(&self) -> String {
        if let Some((notice, _)) = self.user.notice() {
            return notice.clone();
        }
        let title = self.tab().map(|t| t.title()).filter(|t| !t.is_empty()).unwrap_or_else(|| "Leanium".into());
        if self.is_private() { format!("{title} (Private)") } else { title }
    }

    /// Whether the pointer is over a link.
    pub fn over_link(&self) -> bool {
        self.hover.is_none() && self.shown().is_some_and(|s| s.live.link.is_some())
    }

    /// The shape of the pointer.
    pub fn cursor(&self) -> Cursor {
        if let Some(cursor) = self.dragging.cursor().or_else(|| self.pane_cursor()) {
            return cursor;
        }
        if self.row.is_out() {
            return Cursor::Grabbing;
        }
        match self.hover {
            Some(Zone::UrlBar) if self.bar_question().is_none() => Cursor::Text,
            Some(_) => Cursor::Default,
            None => self.shown().and_then(|s| s.live.cursor).unwrap_or(Cursor::Default),
        }
    }

    /// Times from input to the frame that shows what a page made of it, in ms.
    pub fn update_latency(&self) -> impl Iterator<Item = f32> + '_ {
        self.updates.iter().copied()
    }

    /// Whether the pointer is over the address bar.
    pub fn over_text(&self) -> bool {
        self.hover == Some(Zone::UrlBar)
    }

    // ----- navigation -----

    /// Opens a tab: after the active one, or at the end if it stays in the
    /// background and only loads.
    pub fn open_tab(&mut self, url: &str, background: bool, now: Instant) {
        self.open_navigation(Navigation::to(url), background, now);
    }

    fn open_navigation(&mut self, to: Navigation, background: bool, now: Instant) -> usize {
        let at = if background {
            self.tabs.len()
        } else {
            self.after_group(self.active)
                .max(self.tab_row().pinned)
                .min(self.tabs.len())
        };
        self.tabs.insert(at, Tab::default());
        if !background || self.tabs.len() == 1 {
            // The new one is in front of it now.
            let left = if self.active >= at { self.active + 1 } else { self.active };
            self.active = left;
            self.leave_tab(now);
            self.active = at;
            self.enter_tab(now);
            // A new empty tab is for typing an address.
            self.focused = to.url == "about:newtab";
        }
        self.load(at, to, Kind::New, now);
        at
    }

    /// Shows another tab. The one left keeps its document and drops its tiles
    /// and decoded images.
    pub fn select_tab(&mut self, index: usize, now: Instant) {
        if index < self.tabs.len() && index != self.active {
            self.leave_tab(now);
            self.active = index;
            self.enter_tab(now);
        }
    }

    /// Keeps what the active tab looks like.
    fn take_picture(&mut self) {
        // Without a new one, the one it was left with before may still be right.
        let Some(picture) = self.picture_now() else { return };
        if let Some(t) = self.tabs.get_mut(self.active) {
            t.picture = Some(picture);
        }
    }

    fn leave_tab(&mut self, now: Instant) {
        self.finish_setting();
        self.invalidate_agent();
        self.selection_request = None;
        self.leave_fullscreen();
        self.resized = (None, Vec::new());
        self.adopt_layout(self.active);
        self.take_picture();
        self.entered = None;
        self.bars.clear();
        (self.bars_at, self.on_bar) = (None, false);
        // Nobody will paint its tiles now.
        self.raster.want(Vec::new(), &HashSet::new());
        self.tiles.clear();
        self.end_pinch();
        self.end_pulls(false);
        self.focused = false;
        self.pressed = None;
        self.acted_at = None;
        if let Some(t) = self.tabs.get_mut(self.active) {
            t.used = Some(now);
            t.held = None;
            if let Some(s) = &mut t.shown {
                let (x, y) = s.scroll.offset();
                s.scroll.jump(x, y);
                s.wheel.clear();
                if s.live.popup.take().is_some() {
                    s.page.send(Command::Choose(None));
                }
                s.page.set_visible(false);
            }
            if let Some(l) = &t.loading {
                l.page.set_visible(false);
            }
        }
    }

    fn enter_tab(&mut self, now: Instant) {
        self.invalidate_agent();
        self.enter_row();
        self.in_front_since = now;
        let viewport = self.viewport();
        if let Some(t) = self.tabs.get_mut(self.active) {
            self.entered = t.used.map(|_| Entered { from: t.state(), at: now, first: None });
            t.frozen = false;
            t.parting = None;
            t.unseen = None;
            if let Some(s) = &mut t.shown {
                s.page.set_visible(true);
                s.page.send(Command::Covered(self.covered));
                if s.asked != viewport {
                    s.asked = viewport;
                    s.page.send(Command::Resize(viewport));
                }
            }
            if let Some(l) = &t.loading {
                l.page.set_visible(true);
                l.page.send(Command::Covered(self.covered));
            }
            if !t.waits() {
                self.wake(now);
            }
        }
        let later = self.tabs.get_mut(self.active).filter(|t| t.loading.is_none()).and_then(|t| t.later.take());
        if let Some(to) = later {
            self.load(self.active, to, Kind::Replace, now);
        }
        self.prefetch = true;
        self.sync_address();
        self.dirty = true;
        self.refresh_tiles();
    }

    /// Loads the page of the active tab if it has none.
    fn wake(&mut self, now: Instant) {
        let Some(t) = self.tab() else { return };
        if let (None, None, Some(r)) = (&t.shown, &t.loading, t.rest.as_ref().filter(|r| !r.url.is_empty())) {
            let initiator = t.history.current().and_then(|e| e.initiator.clone());
            let to = Navigation { url: r.url.clone(), initiator, cache_mode: CacheMode::ForceCache, ..Navigation::default() };
            self.load(self.active, to, Kind::Reload, now);
        }
    }

    /// Closes a tab. Returns false if it was the last one.
    pub fn close_tab(&mut self, index: usize, now: Instant) -> bool {
        if index >= self.tabs.len() {
            return true;
        }
        self.finish_tab_setting(index);
        // The window goes with the last one.
        if self.tabs.len() == 1 && self.holds_files(false, now) {
            return true;
        }
        if self.holds_back(index, now, || leave::After::Close) {
            return true;
        }
        if index == self.active {
            self.invalidate_agent();
            self.leave_fullscreen();
            self.tiles.clear();
            self.focused = false;
        }
        self.user.slots = None;
        let gone = self.tabs.remove(index);
        self.row.selected.remove(&gone.number);
        self.keep_closed(index, gone);
        self.sweeps = SWEEPS;
        self.tend_at = now + SWEEP;
        if self.tabs.is_empty() {
            self.active = 0;
            self.toolbar_dirty = true;
            return false;
        }
        if index < self.active {
            self.active -= 1;
        } else if index == self.active {
            self.active = self.active.min(self.tabs.len() - 1);
            self.enter_tab(now);
        }
        self.toolbar_dirty = true;
        self.tidy_at = Some(now + TIDY_DELAY);
        true
    }

    /// Loads a URL in the active tab. A load in progress is given up.
    pub fn navigate(&mut self, url: &str, now: Instant) {
        if self.tabs.is_empty() {
            return self.open_tab(url, false, now);
        }
        self.go_to(Navigation::to(url), now);
    }

    fn go_to(&mut self, to: Navigation, now: Instant) {
        self.focused = false;
        self.load(self.active, to, Kind::New, now);
    }

    fn load(&mut self, index: usize, to: Navigation, kind: Kind, now: Instant) {
        self.load_for_service(index, to, kind, now, services::Reply::default());
    }

    fn load_for_service(&mut self, index: usize, to: Navigation, kind: Kind, now: Instant, mut service: services::Reply) {
        if self.holds_back(index, now, || leave::After::Load(Box::new(to.clone()), kind, std::mem::take(&mut service))) {
            return;
        }
        if index == self.active {
            self.invalidate_agent();
            self.leave_fullscreen();
        }
        self.finish_tab_setting(index);
        // The user, or the page, is on the way elsewhere.
        self.dismiss_dialog(index);
        // The address bar shows this while the page loads.
        let mut to = to;
        to.url = written(to.url);
        #[cfg(target_os = "macos")]
        if to.url == "about:settings" && to.initiator.is_none() {
            let state = lean_sys::default_browser();
            self.home_store().default_browser = state;
        }
        let viewport = self.viewport_for(&to.url);
        let visible = index == self.active;
        // An address that the user enters ends what links two windows. Pages that lead on, as in
        // signing in, do not.
        if to.initiator.is_none() {
            self.revoke_contacts(index);
        }
        let Some(t) = self.tabs.get_mut(index) else {
            return;
        };
        let scroll = match (kind, &t.shown) {
            (Kind::New | Kind::Replace, _) => (0.0, 0.0),
            (Kind::Reload, Some(s)) => s.scroll.offset(),
            (Kind::Reload, None) => t.history.current().map_or((0.0, 0.0), |e| e.scroll),
            (Kind::Traverse(i), _) => t.history.get(i).map_or((0.0, 0.0), |e| e.scroll),
        };
        // A page that was discarded gets back what the user has entered.
        let back = kind == Kind::Reload && to.cache_mode == CacheMode::ForceCache;
        let forms = t.rest.as_ref().filter(|r| back && r.url == to.url && !r.forms.is_empty()).map(|r| r.forms.clone())
            .or_else(|| {
                let e = match kind {
                    Kind::Traverse(i) => t.history.recoverable(i, self.house.history_cleared.get()),
                    Kind::Reload if back => t.history.recoverable(t.history.position(), self.house.history_cleared.get()),
                    _ => None,
                }?;
                (e.url == to.url && !e.drafts.is_empty()).then(|| lean_shell::session::FormValue::drafts(&e.drafts))
            });
        t.later = None;
        t.parting = None;
        // A cancelled load must leave a crashed tab waiting for the user.
        if !t.stopped {
            t.wake = Wake::Shown;
        }
        // Replacing `loading` drops the handle of the old load, which cancels it.
        t.loading = Some(Loading {
            service,
            url: to.url.clone(),
            posted: to.post.is_some(),
            wanted: match &to.initiator {
                Some(_) if to.touched.is_none() => Wanted::No,
                Some(_) => Wanted::Click,
                None => Wanted::Typed,
            },
            target: scroll,
            initiator: to.initiator.clone(),
            page: PageHandle::load(&self.shared, to, t.storage.clone(), viewport, visible, forms.unwrap_or_default(), &self.inbox, &self.waker),
            kind,
            started: now,
            loaded: false,
            info: None,
            scroll,
            live: Live::default(),
            moves: Vec::new(),
            drafts: None,
            wishes: Vec::new(),
        });
        if visible {
            if let Some(l) = t.loading.as_ref().filter(|_| self.covered) {
                l.page.send(Command::Covered(true));
            }
            self.loading_at = Some(now + LOADING_FRAME);
            self.sync_address();
        }
        self.toolbar_dirty = true;
        self.refresh_tiles();
    }

    /// Goes back (-1) or forward (1).
    pub fn traverse(&mut self, delta: isize, now: Instant) {
        self.leave_fullscreen();
        self.travel(delta, now);
        self.want(self.active);
    }

    fn travel(&mut self, delta: isize, now: Instant) {
        let Some(t) = self.tabs.get_mut(self.active) else {
            return;
        };
        // Pressing "back" twice quickly goes back two pages.
        let from = match &t.loading {
            Some(Loading {
                kind: Kind::Traverse(i),
                ..
            }) => *i,
            _ => t.history.position(),
        };
        let Some(to) = t.history.offset(from, delta) else {
            return;
        };
        t.save_scroll();
        let Some(entry) = t.history.get(to).cloned() else {
            return;
        };
        match &mut t.shown {
            // The same document, only scrolled elsewhere.
            Some(s) if s.page.id == entry.document => {
                t.loading = None;
                t.history.go_to(to);
                s.page.send(Command::Travel { url: entry.url.clone(), state: entry.state });
                s.info.url = entry.url;
                s.scroll.jump(entry.scroll.0, entry.scroll.1);
                self.after_move(now);
                self.sync_address();
                self.toolbar_dirty = true;
            }
            _ => {
                let back = Navigation { url: entry.url, initiator: entry.initiator, cache_mode: CacheMode::ForceCache, ..Navigation::default() };
                self.load(self.active, back, Kind::Traverse(to), now);
            }
        }
    }

    /// The user does not want to be led elsewhere by the page he is leaving.
    fn want(&mut self, index: usize) {
        if let Some(l) = self.tabs.get_mut(index).and_then(|t| t.loading.as_mut()) {
            l.wanted = Wanted::Typed;
        }
    }

    /// A page leads elsewhere by itself. What is on its way is shown first, and
    /// where nobody looks that comes to an end.
    fn refresh(&mut self, index: usize, to: Navigation, from_loading: bool, now: Instant) {
        let patience = self.options.freeze_after;
        let Some(t) = self.tabs.get_mut(index) else { return };
        let unseen = index != self.active && now.saturating_duration_since(*t.unseen.get_or_insert(now)) >= patience;
        if from_loading || unseen {
            t.later = Some(to);
        } else {
            self.load(index, to, Kind::Replace, now);
        }
    }

    /// Loads the current page again. The server is asked whether the document
    /// is still the same; `hard` goes past the cache for everything.
    pub fn reload(&mut self, hard: bool, now: Instant) {
        self.reload_tab(self.active, hard, now);
    }

    fn reload_tab(&mut self, index: usize, hard: bool, now: Instant) {
        let Some(t) = self.tabs.get(index) else { return };
        let url = t.url().to_owned();
        let initiator = match &t.loading {
            Some(l) => l.initiator.as_ref(),
            None => t.history.current().and_then(|e| e.initiator.as_ref()),
        };
        let mode = if hard { CacheMode::Reload } else { CacheMode::NoCache };
        let guessed = t.loading.is_none() && t.trouble().is_some_and(|t| t.guessed);
        let to = Navigation { guessed, ..again(url, initiator.map(|i| i.space), initiator, mode) };
        if !to.url.is_empty() {
            self.load(index, to, Kind::Reload, now);
            self.want(index);
        }
    }

    /// Closes all tabs before the process ends. Their pages may send a last
    /// message, for which there is a moment. Blocks.
    pub fn close(&mut self) {
        self.finish_setting();
        self.panes.close();
        if self.is_pane() {
            // The window goes on.
            return self.tabs.clear();
        }
        // The second time there is nothing left to do.
        if !self.house.has(self.window) {
            return;
        }
        self.take_back_copy();
        self.write_visits();
        self.let_sleep();
        // What its pages have not written to the end goes with them.
        self.handles = handles::State::default();
        self.end_dev();
        self.end_extensions(self.house.count() <= 1);
        if !self.leave_house() {
            // The others go on, and nobody waits for this one.
            return;
        }
        let end = Instant::now() + LAST_WORDS;
        while Arc::strong_count(&self.shared.pages) > 1 || lean_shell::left_behind() > 0 {
            if Instant::now() >= end {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        // Pages that are still busy may hold the profile until the end.
        self.flush();
    }

    /// Writes what is to be kept to the profile. Blocks.
    pub fn flush(&self) {
        self.shared.client.profile().flush();
    }

    /// Deletes cookies, caches and everything else that sites have left. Open
    /// pages stay as they are.
    pub fn clear_data(&mut self) {
        // They tell where the user has been.
        self.forget_closed();
        // What ordinary windows have seen is not a matter of a private one.
        if !self.is_private() {
            self.forget_visits();
            self.house.forget_all_closed();
        }
        self.downloads.forget();
        self.store().quiet.clear(self.shared.client.profile());
        self.store().zooms.clear(self.shared.client.profile());
        self.store().permissions.clear(self.shared.client.profile());
        self.store().shelved.clear(self.shared.client.profile());
        let (shared, lost) = (self.shared.clone(), self.house.list_lost());
        // The disk may be slow. Other windows go on meanwhile, and write what they have.
        let _ = std::thread::Builder::new().name("clear".into()).spawn(move || {
            if let Err(e) = lean_shell::clear_data(&shared.client, ClearWhat::All, None) {
                eprintln!("leanium-window: cannot delete browsing data: {e}");
            }
            lost();
        });
    }

    /// Asks the user for files, if no other page does at the moment. That takes
    /// time, so it is not done here.
    fn choose_files(&mut self, page: Option<PageId>, ask: u64, multiple: bool, folder: bool) {
        let Some(page) = page else { return };
        let (chooser, folders) = (self.options.chooser.clone().filter(|_| !folder), self.options.folders.clone().filter(|_| folder));
        if chooser.is_none() && folders.is_none() {
            return;
        }
        if self.choosing.as_ref().is_some_and(|c| Arc::strong_count(c) > 1) {
            return;
        }
        self.leave_fullscreen();
        let answer = Arc::new(Mutex::new(None));
        self.choosing = Some(answer.clone());
        let waker = self.waker.clone();
        let profile = self.home_profile().path().map(std::path::Path::to_owned);
        let _ = std::thread::Builder::new().name("chooser".into()).spawn(move || {
            let chosen = folders.and_then(|f| (f.0)("The page gets all files in this folder"));
            let paths: Vec<std::path::PathBuf> = match (chooser, chosen) {
                // Some folders look like files, as programs do, and what follows one would be taken
                // for what is in it.
                (Some(chooser), _) => (chooser.0)(multiple).into_iter().filter(|p| !p.is_dir()).collect(),
                (None, Some(folder)) => crate::handles::all_in(&folder, lean_ipc::favor::MAX_FILES, profile.as_deref()),
                _ => Vec::new(),
            };
            *answer.lock().unwrap_or_else(|e| e.into_inner()) = Some((page, ask, paths));
            drop(answer);
            waker();
        });
    }

    /// Hands over what the user has chosen, to the page that has asked only.
    fn hand_files(&mut self) {
        let Some(c) = &self.choosing else { return };
        let Some((page, ask, paths)) = c.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        self.choosing = None;
        if let Some(s) = self.tabs.iter().filter_map(|t| t.shown.as_ref()).find(|s| s.page.id == page) {
            s.page.send(Command::Files { ask, paths });
        }
    }

    /// Who fills the screen, if somebody does.
    pub fn fullscreen(&self) -> Option<&FullscreenName> {
        let page = self.shown()?.page.id;
        self.full.as_ref().filter(|f| f.0 == page).map(|f| &f.1)
    }

    /// How the search in the page stands, if it is open.
    pub fn found(&self) -> Option<Found> {
        self.find.as_ref().map(|f| f.found)
    }

    fn find_selection(&mut self) {
        if self.focused {
            let text = self.edit.selected().to_owned();
            self.use_selection(text);
        } else if self.finds() {
            if let Some(f) = &self.find {
                self.use_selection(f.edit.selected().to_owned());
            }
        } else if let Some(s) = self.shown() {
            s.page.send(Command::FindSelection);
            self.selection_request = Some((s.page.id, None));
        }
    }

    fn use_selection(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        self.sought = text;
        if let Some(f) = &mut self.find {
            f.edit.set(&self.sought);
            f.edit.select_all();
            self.look_for();
        }
    }

    /// Opens the search in the page, or goes back to its field.
    fn start_find(&mut self) {
        if self.search_vault() {
            return;
        }
        let Some(page) = self.shown().map(|s| s.page.id) else { return };
        if self.focused {
            self.focused = false;
            self.sync_address();
        }
        self.composing = None;
        self.choose(None);
        self.toolbar_dirty = true;
        if let Some(f) = self.find.as_mut().filter(|f| f.page == page) {
            f.focused = true;
            f.edit.select_all();
            return;
        }
        let mut edit = LineEdit::default();
        edit.set(&self.sought);
        edit.select_all();
        self.find = Some(Find { page, edit, focused: true, found: Found::default() });
        self.look_for();
    }

    /// The marks go, and what was typed is kept for the next time.
    fn end_find(&mut self) {
        let Some(f) = self.find.take() else { return };
        self.composing = None;
        self.sought = f.edit.text().to_owned();
        self.toolbar_dirty = true;
        if let Some(s) = self.tabs.iter().filter_map(|t| t.shown.as_ref()).find(|s| s.page.id == f.page) {
            s.page.send(Command::Find(String::new()));
        }
    }

    /// Has the page look for what is in the field.
    fn look_for(&mut self) {
        let Some(f) = &self.find else { return };
        if let Some(s) = self.shown().filter(|s| s.page.id == f.page) {
            s.page.send(Command::Find(f.edit.text().to_owned()));
        }
        self.toolbar_dirty = true;
    }

    fn find_next(&mut self, back: bool, now: Instant) {
        let page = self.shown().map(|s| s.page.id);
        if let Some((_, step)) = self
            .selection_request
            .as_mut()
            .filter(|(id, _)| Some(*id) == page)
        {
            *step = Some(back);
            return;
        }
        if self.find.is_none() {
            self.start_find();
            if self.find.as_ref().is_none_or(|f| f.edit.text().is_empty()) {
                return;
            }
        }
        if self.is_covered() {
            return;
        }
        self.act(now);
        if let Some(s) = self.shown_mut() {
            s.target = None;
            s.page.send(Command::FindNext { back });
        }
    }

    fn finds(&self) -> bool {
        self.find.as_ref().is_some_and(|f| f.focused)
    }

    /// Whether the keyboard is in a field of the browser.
    fn in_field(&self) -> bool {
        self.focused || self.finds()
    }

    fn find_key(&mut self, key: &Key, mods: Mods, now: Instant) {
        match key {
            Key::Enter => return self.find_next(mods.shift, now),
            Key::Escape => return self.end_find(),
            _ => {}
        }
        let Some(f) = &mut self.find else { return };
        let before = f.edit.text().to_owned();
        type_into(&mut f.edit, key, mods);
        self.toolbar_dirty = true;
        if f.edit.text() != before {
            self.look_for();
        }
    }

    /// The window got the keyboard, or lost it. Without it, no page can begin
    /// to fill the screen.
    pub fn set_in_front(&mut self, on: bool) {
        self.in_front = on;
        self.panes.browsers().for_each(|b| b.set_in_front(on));
        if on {
            self.house.to_front(self.window);
        }
        self.in_front_since = Instant::now();
        self.escaped.take_if(|_| !on);
        if !on {
            self.finish_setting();
            // The releases go to others.
            self.down.clear();
            self.release_pointer();
        }
    }

    /// Nothing fills the screen any more. The page is told, not asked, and
    /// needs a new click to begin again.
    pub fn leave_fullscreen(&mut self) {
        self.release_pointer();
        let Some((page, _)) = self.full.take() else { return };
        self.toolbar_dirty = true;
        if let Some(s) = self.tabs.iter_mut().filter_map(|t| t.shown.as_mut()).find(|s| s.page.id == page) {
            s.touched = None;
            s.page.send(Command::Fullscreen(FullscreenAnswer::Left));
        }
    }

    /// A page wants to fill the screen. It has to be the one that the user looks
    /// at and has just clicked, and nothing of the browser is in use. The click
    /// is used up either way, also for new tabs, and whichever of the documents
    /// in the page it was in.
    fn ask_fullscreen(&mut self, index: usize, from_loading: bool, ask: FullscreenAsk, now: Instant) {
        let chooses = self.choosing.as_ref().is_some_and(|c| Arc::strong_count(c) > 1);
        let free = index == self.active && self.in_front && !self.in_field() && !chooses && !self.is_pane();
        let Some(t) = self.tabs.get_mut(index) else { return };
        let quiet = t.loading.is_none();
        if from_loading {
            if let Some(l) = &t.loading {
                l.page.send(Command::Fullscreen(FullscreenAnswer::Refused(ask.number)));
            }
            return;
        }
        let since = self.in_front_since;
        let Some(s) = &mut t.shown else { return };
        // What was clicked before the user went elsewhere does not count.
        let touched = s.touched.take().is_some_and(|at| at >= since && now.saturating_duration_since(at) < ACTIVATION);
        if !(free && quiet && touched) {
            s.page.send(Command::Fullscreen(FullscreenAnswer::Refused(ask.number)));
            return;
        }
        s.page.send(Command::Fullscreen(FullscreenAnswer::Granted(ask.number)));
        self.full = Some((s.page.id, ask.name));
        (self.hover, self.listing) = (None, false);
        (self.toolbar_dirty, self.dirty) = (true, true);
    }

    /// The files that are being saved.
    pub fn downloads(&mut self) -> &mut Downloads {
        &mut self.downloads
    }

    fn toggle_list(&mut self) {
        self.listing = !self.listing && !self.downloads.is_empty();
        self.dirty = true;
    }

    fn save(&mut self, what: Save) {
        self.downloads.add(what);
        self.listing = !self.downloads.is_empty();
        self.toolbar_dirty = true;
    }

    /// Saves the document of the active tab as a file.
    pub fn save_page(&mut self, now: Instant) {
        let Some(url) = self.shown().filter(|s| !s.info.failed).map(|s| s.info.url.clone()) else { return };
        if !parse_input_url(&url).is_ok_and(|u| matches!(u.scheme(), "http" | "https")) {
            return;
        }
        // The user asks for what is open already, not the page.
        self.save(Save::Fetch(Navigation { url, download: Some(String::new()), touched: Some(now), ..Navigation::default() }));
    }

    /// What of the toolbar is at a point.
    fn zone_at(&self, x: f32, y: f32) -> Option<Zone> {
        if self.toolbar_hidden || self.fullscreen().is_some() || self.is_pane() || self.below_toolbar(y) {
            return None;
        }
        if self.in_marks(y) {
            return self.mark_at(x, y);
        }
        let width = self.size.0 as f32 / self.scale;
        // The buttons for the downloads and of extensions are at the end of the lower bar only.
        let button = if y < ui::TABS { 0.0 } else { self.right_room() };
        let on_star = |zone: &Zone| *zone == Zone::UrlBar && x >= width - button - 8.0 - self.star_room();
        ui::zone_at(width - button, self.ends, self.tab_row(), x, y)
            .and_then(|zone| self.row_zone(zone))
            .map(|zone| if on_star(&zone) { Zone::Star } else { self.on_sound(zone, x) })
            .or_else(|| (!self.downloads.is_empty() && ui::on_downloads(width, x, y)).then_some(Zone::Downloads))
            .or_else(|| {
                let w = if self.downloads.is_empty() { width } else { width - ui::BUTTON };
                (self.staged.visible && ui::on_downloads(w, x, y)).then_some(Zone::Media)
            })
            .or_else(|| self.button_at(x, y))
    }

    /// The strip of tabs is the bar of the window, whose buttons take so much of it (CSS px) at
    /// the left and at the right end. `None` if there is another bar, or none as in full screen.
    pub fn set_title_row(&mut self, buttons: Option<(f32, f32)>) {
        let ends = buttons.map_or_else(ui::Ends::default, |(left, right)| ui::Ends::beside(left, right));
        self.is_bar = buttons.is_some();
        if ends.left != self.ends.left || ends.right != self.ends.right {
            self.ends = ends;
            (self.dirty, self.toolbar_dirty) = (true, true);
        }
    }

    /// Whether the pointer is on a free place of that bar, so that a press there is for the
    /// window. What lies over the bar comes first.
    pub fn is_on_title_row(&self) -> bool {
        let (x, y) = self.pointer;
        let inside = (0.0..self.size.0 as f32 / self.scale).contains(&x) && (0.0..ui::TABS).contains(&y);
        self.is_bar && inside && self.fullscreen().is_none() && !self.has_menu() && !self.dragging.is_going() && self.zone_at(x, y).is_none()
    }

    // Undo CursorMoved's division without losing an integer pixel to
    // float rounding. Fractional positions stay in the containing pixel.
    fn device_pixel(&self, v: f32) -> f32 {
        let px = v * self.scale;
        let next = px.ceil();
        if next / self.scale == v { next } else { px.floor() }
    }

    fn below_toolbar(&self, y: f32) -> bool {
        self.device_pixel(y) >= self.toolbar_px() as f32
    }

    /// Puts lists and cards above all that is there, each on its shadow.
    fn raise(&self, above: &mut Vec<Above>, all: impl IntoIterator<Item = Above>) {
        let gap = (ui::SHADE * self.scale).round() as i32;
        for one in all {
            let height = one.pixels.len() as u32 / one.width.max(1);
            let (pixels, size) = self.toolbar.shade((one.width, height), self.scale);
            above.push(Above::new((one.at.0 - gap, one.at.1 - gap), pixels, size.0));
            above.push(one);
        }
    }

    /// What the window title says for a moment, over the browser's own pages: there the user has
    /// just changed something, and sees whether that is kept.
    fn notice_picture(&self, area: PxRect) -> Option<Above> {
        let (says, _) = self.user.notice().filter(|_| self.url().starts_with("about:") && !self.is_covered())?;
        let (pixels, size) = self.toolbar.panel(&[says.clone()], self.scale);
        let gap = (20.0 * self.scale) as i32;
        let at = (area.x + (area.w - size.0 as i32) / 2, area.y + area.h - size.1 as i32 - gap);
        Some(Above::new(at, pixels, size.0))
    }

    /// Device pixel relative to a composited picture.
    fn pointer_pixel(&self, (left, top): (i32, i32)) -> (f32, f32) {
        (self.device_pixel(self.pointer.0) - left as f32, self.device_pixel(self.pointer.1) - top as f32)
    }

    fn picture_origin(&self, x: f32, y: f32) -> (i32, i32) {
        ((x * self.scale).round() as i32, (y * self.scale).round() as i32)
    }

    fn panel_row(&self, clip: &ui::PanelClip, origin: (i32, i32), size: (f32, f32)) -> Option<usize> {
        let (x, y) = self.pointer_pixel(origin);
        clip.contains_pixel(size, self.scale, x, y).then(|| (y / (ui::ROW * self.scale)) as usize)
    }

    // Reverse of prepare's paint order. Transparent corners expose the next list.
    fn list_hit(&self) -> Option<ListHit> {
        if let Some((x, y)) = self.in_list() {
            return Some(ListHit::Downloads(x, y));
        }
        if let Some(row) = self.suggestion_row() {
            return Some(ListHit::Suggestion(row));
        }
        self.menu_row().map(ListHit::Menu)
    }

    fn download_origin(&self) -> Option<(i32, i32)> {
        if !self.listing {
            return None;
        }
        let (x, y) = self.list_at()?;
        Some(self.picture_origin(x, y))
    }

    /// Check coverage in device pixels before mapping to the action rectangles.
    fn in_list(&self) -> Option<(f32, f32)> {
        let (x, y) = self.pointer_pixel(self.download_origin()?);
        let size = self.download_size(self.downloads.row_count());
        self.download_clip.contains_pixel(size, self.scale, x, y)
            .then_some((x / self.scale, y / self.scale))
    }

    fn download_size(&self, rows: usize) -> (f32, f32) {
        ui::list_size(rows, self.size.0 as f32 / self.scale)
    }

    fn list_at(&self) -> Option<(f32, f32)> {
        (!self.downloads.is_empty()).then(|| ((self.size.0 as f32 / self.scale - self.download_size(0).0 - 8.0).max(0.0), self.top() + 4.0))
    }

    /// Gives up the load in progress.
    pub fn stop(&mut self) {
        if let Some(t) = self.tabs.get_mut(self.active) {
            t.loading = None;
            t.later = None;
        }
        self.loading_at = None;
        self.sync_address();
        self.toolbar_dirty = true;
        self.refresh_tiles();
    }

    fn sync_address(&mut self) {
        self.toolbar_dirty = true;
        if self.focused {
            return;
        }
        let url = self.tab().map_or("", |t| t.url());
        let text = if url == "about:newtab" { String::new() } else { self.in_letters(url) };
        self.edit.set(&text);
        self.user.pasted = false;
    }

    /// What the address bar has of an address: the start, with the host in its own
    /// letters if they can be read as nothing else.
    fn in_letters(&self, url: &str) -> String {
        start_of(&hosts::shown(start_of(url), &self.scripts)).to_owned()
    }

    /// What the text in the address bar stands for: of a very long address,
    /// only the start is there.
    fn meant(&self) -> &str {
        let (text, url) = (self.edit.text(), self.tab().map_or("", |t| t.url()));
        if !text.is_empty() && text == self.in_letters(url) { url } else { text }
    }

    /// What the user copies out of the address bar, with the host as others need it.
    fn copied(&self) -> String {
        let all = self.edit.selected() == self.edit.text();
        let part = if all { self.meant() } else { self.edit.selected() };
        hosts::sent(part, self.tab().map_or("", |t| t.url()), &self.scripts)
    }

    // ----- events from pages -----

    /// Handles what pages reported and every timer that is due.
    pub fn update(&mut self, now: Instant) {
        self.advance(now);
        if self.is_pane() {
            return;
        }
        self.tend_tab_search(now);
        self.tend_queries(now);
        self.tend_services(now);
        self.tend_panes(now);
        self.house.look(self.window, now, self.tabs.iter().map(Tab::pages), || self.saved_window());
        self.keep_session(now);
        self.keep_visits(now);
        if self.setting_due().is_some_and(|at| at <= now) {
            self.finish_setting();
        }
        self.dirty |= self.user.notice_ends();
        self.tend_translation(now);
        self.tend_blocker();
        self.tend_extensions(now);
        self.tend_dev(now);
        self.tend_marks(now);
        self.tend_toolbar(now);
        self.tend_updates();
    }

    fn advance(&mut self, now: Instant) {
        self.hand_files();
        self.leave_the_silent(now);
        if self
            .selection_request
            .is_some_and(|(id, _)| self.shown().is_none_or(|s| s.page.id != id))
        {
            self.selection_request = None;
        }
        if self.full.is_some() && self.fullscreen().is_none() {
            // Its page is gone.
            self.leave_fullscreen();
        }
        if self.find.as_ref().is_some_and(|f| self.shown().is_none_or(|s| s.page.id != f.page)) {
            // Its page is not in front any more.
            self.end_find();
        }
        // Before the inbox, so that all events of these commands are in it.
        let done = self.shown().map(|s| (s.page.id, s.page.done()));
        let mut events: VecDeque<_> =
            std::mem::take(&mut *self.inbox.lock().unwrap_or_else(|e| e.into_inner()));
        only_last_navigations(&mut events);
        for (id, event) in events {
            let of = |t: &Tab| {
                t.shown.as_ref().is_some_and(|s| s.page.id == id)
                    || t.loading.as_ref().is_some_and(|l| l.page.id == id)
            };
            // Events of pages that are gone find no tab.
            if let Some(i) = self.tabs.iter().position(of) {
                self.on_event(i, id, event, now);
            }
        }
        let covered = self.is_covered();
        self.tend_menu();
        self.tend_copies();
        self.tend_paste();
        self.tend_passwords(now);
        self.tend_wishes(now);
        self.tend_stage();
        self.tend_outside(now);
        self.tend_sounds(now);
        self.tend_print();
        self.tend_share();
        self.tend_question(now);
        if self.downloads.has_news() {
            self.listing &= !self.downloads.is_empty();
            self.toolbar_dirty = true;
        }
        let still = |s: &Shown| s.next.is_none() && s.page.quiet();
        if self.acted_at.is_some() && !self.updated && self.shown().is_some_and(still) {
            // It had no visible effect.
            self.acted_at = None;
        }
        if self.resize_at.is_some_and(|t| now >= t) {
            self.resize_at = None;
            let viewport = self.viewport();
            if let Some(s) = self.shown_mut() {
                // The page lays out for one size while the tiles of the last
                // one are painted. While it is busy, sizes pass by; its layout
                // has the latest one sent.
                let ready = s.laid == s.asked && !(s.skipped && s.next.is_some());
                if ready && s.asked != viewport {
                    s.asked = viewport;
                    s.page.send(Command::Resize(viewport));
                    let since = self.resized.0.take();
                    self.resized.1.extend(since.map(|at| (viewport, at)));
                }
            }
            if let Some(l) = self.tab().and_then(|t| t.loading.as_ref()).filter(|_| self.resize_at.is_none()) {
                l.page.send(Command::Resize(self.viewport_for(l.info.as_ref().map_or(&l.url, |i| &i.url))));
            }
        }
        self.settle_wheel(done, now);
        self.settle_pinch(done, now);
        self.tend_pinch(now);
        if std::mem::take(&mut self.uncomposed) {
            self.send_text("", None, true, now);
        }
        if self.hover_at.is_some_and(|t| now >= t) {
            self.hover_at = None;
            // Another page may be seen by now.
            if self.in_page() && self.popup_row().is_none() {
                self.send_pointer(MouseKind::Move, Mods::default());
            }
        }
        if self.moving() && self.ticked.is_none_or(|t| now >= t + UNSEEN) {
            self.ticked = Some(now);
            self.ticks += 1;
            let glides = self.tick_glide(now) | self.tick_pull(now);
            if self.shown_mut().is_some_and(|s| s.scroll.tick(now)) {
                self.after_move(now);
            } else if !glides {
                // No frame comes of this.
                self.ticked = None;
            }
        }
        if self.bars_at.is_some_and(|t| now >= t) {
            self.bars_at = None;
            self.dirty = true;
        }
        self.dirty |= self.blink.is_due(now);
        if self.loading_at.is_some_and(|t| now >= t) {
            self.loading_at = self.loading().then(|| now + LOADING_FRAME);
            self.dirty = true;
        }
        // All of them have to be asked, as asking resets them.
        if self.scenes().filter(|s| s.take_news()).count() > 0 {
            // Parts that move by themselves are in other places now.
            let moves = self.shown().is_some_and(|s| !s.info.scene.moving().is_empty());
            self.dirty |= moves || self.gaps != Gaps::default();
            self.refresh_tiles();
        }
        self.collect_tiles(now);
        // The pages that are ready are shown by now, with those that did not come.
        self.tend_trouble(now);
        self.tend_cover(now);
        if covered && !self.is_covered() {
            // The page is seen again, and nothing else may wake the window for its list.
            self.tend_passwords(now);
        }
        // What a script has drawn is shown when all of it is painted.
        let area = self.page_area();
        let whole = |s: &&Shown| s.info.scene.is_behind() && self.tiles.complete(&s.info, view_of(&s.info, s.scroll.offset(), area));
        if let Some(s) = self.shown().filter(whole) {
            s.info.scene.catch_up();
            s.page.caught_up();
            self.dirty = true;
        }
        if self.tidy_at.is_some_and(|t| now >= t) {
            self.tidy_at = None;
            self.prefetch = false;
            self.raster.hurry(false);
            self.refresh_tiles();
            lean_sys::release_free_memory();
        }
        if self.zoom_until.take_if(|t| now >= *t).is_some() {
            self.toolbar_dirty = true;
        }
        if self.alarmed.swap(false, Ordering::AcqRel) || now >= self.tend_at {
            self.tend(now);
        }
        self.tend_spelling(now);
        self.tend_drag(now);
        self.tend_reading(now);
    }

    /// Looks after the memory: discards tabs that were not used for long, and
    /// takes one step if memory is short.
    fn tend(&mut self, now: Instant) {
        if self.is_pane() {
            // The window looks after the memory of all.
            self.tend_at = now + self.options.discard_after.max(TEND_TOLD);
            return;
        }
        // Nobody tells of a budget that is used up.
        let told = self.watch.is_some() && self.options.memory_budget.is_none();
        self.tend_at = now + if told { TEND_TOLD.min(self.options.discard_after.max(TEND)) } else { TEND };
        let (count, level) = self.house.budget.borrow_mut().poll(self, now);
        let after = discard_after(self.options.discard_after, count);
        for t in &mut self.tabs {
            t.holding.set_picture(t.picture.as_ref().map_or(0, Picture::bytes) + t.sights.bytes());
        }
        let old = |t: &Tab| t.used.is_some_and(|u| now.saturating_duration_since(u) >= after);
        for (i, t) in self.tabs.iter_mut().enumerate() {
            if i != self.active && t.frozen && t.is_spare(now) && old(t) {
                discard(t, now);
            }
        }
        if level == PressureLevel::None {
            self.trimmed = false;
        } else if self.relieve(level, now) {
            self.tend_at = now + STEP;
        }
        let swept = self.sweeps == 0;
        if !swept && level == PressureLevel::None {
            // Heaps of pages that are gone have left their mark on the ones
            // that share memory with them. A page that is busy is asked later.
            let rests = !self.moving() && self.shown().is_none_or(|s| s.page.quiet());
            self.sweeps = if rests { 0 } else { self.sweeps - 1 };
            if self.sweeps > 0 {
                self.tend_at = now + SWEEP;
            } else if let Some(s) = self.shown() {
                s.page.relieve(MemoryPressure::Critical);
            }
        }
        if level != PressureLevel::None || !swept {
            lean_sys::release_free_memory();
        }
    }

    /// Takes the cheapest step that frees memory. Returns false if there is
    /// none, or none that is worth it.
    fn relieve(&mut self, level: PressureLevel, now: Instant) -> bool {
        let critical = level == PressureLevel::Critical;
        if !std::mem::replace(&mut self.trimmed, true) {
            let pressure = if critical { MemoryPressure::Critical } else { MemoryPressure::Moderate };
            self.reclaim_tab(critical, now, false);
            lean_shell::relieve(pressure, Some(&self.shared.client), None);
            // Hidden pages have dropped their caches when they were left.
            if let Some(s) = self.shown() {
                s.page.relieve(pressure);
            }
            if !self.moving() {
                self.raster.trim();
                self.prefetch = false;
                self.refresh_tiles();
            }
            return true;
        }
        let active = self.active;
        for t in &mut self.tabs {
            t.sights.clear();
            let bytes = t.picture.as_ref().map_or(0, Picture::bytes);
            t.holding.set_picture(bytes);
        }
        if self.reclaim_tab(critical, now, true) {
            return true;
        }
        if !critical {
            return false;
        }
        for (i, t) in self.tabs.iter_mut().enumerate() {
            if i != active {
                t.picture = None;
            }
        }
        false
    }

    fn on_event(&mut self, index: usize, id: u64, event: PageEvent, now: Instant) {
        let (active, viewport) = (index == self.active, self.viewport_of(index));
        let Some(t) = self.tabs.get_mut(index) else {
            return;
        };
        let from_loading = t.loading.as_ref().is_some_and(|l| l.page.id == id);
        match event {
            PageEvent::ContactOrigin(reach) if from_loading => self.arrive_contact(index, id, reach),
            PageEvent::Contact(until, request, to, reply) if Instant::now() < until => {
                let answer = self.window_contact(index, id, request, to, now);
                let _ = reply.send(answer.unwrap_or_default());
            }
            PageEvent::Loaded => {
                if let Some(l) = t.loading.as_mut().filter(|_| from_loading) {
                    l.loaded = true;
                }
            }
            PageEvent::NoPage(file) if from_loading => {
                t.loading = None;
                // A tab that was opened for the file alone has nothing to show.
                let is_new = t.shown.is_none() && t.rest.is_none();
                if let Some(file) = file {
                    self.save(Save::Take(file));
                }
                if is_new && self.tabs.len() > 1 {
                    self.close_tab(index, now);
                } else if is_new {
                    self.load(index, Navigation::to("about:newtab"), Kind::New, now);
                } else if active {
                    self.stop();
                }
            }
            PageEvent::Layout(info) if from_loading => {
                if let Some(l) = &mut t.loading {
                    if let (Kind::New, Some(y)) = (l.kind, info.anchor) {
                        l.target = (0.0, y);
                    }
                    l.scroll = Scroll::at(l.target.0, l.target.1, limits(&info)).offset();
                    l.info = Some(info);
                }
                if active {
                    self.refresh_tiles();
                } else {
                    self.commit(index, now);
                }
            }
            PageEvent::Layout(info) => {
                if let Some(s) = &mut t.shown {
                    s.laid = info.viewport;
                    if active && s.laid != viewport {
                        self.resize_at.get_or_insert(now);
                    }
                    s.skipped = s.next.is_some();
                    s.next = Some(info);
                    s.next_scroll = s.next_scroll.or(s.target);
                }
                if active {
                    self.refresh_tiles();
                } else {
                    self.adopt_layout(index);
                }
            }
            PageEvent::Overlay(o) => {
                // Scrollbars move with the picture of their frame, which is
                // shown when all of it is painted.
                let waits = |s: &Shown| s.next.is_none() && s.info.scene.is_behind() && {
                    let old = &s.live.overlay;
                    old.bars != o.bars && *old == Overlay { bars: old.bars.clone(), ..o.clone() }
                };
                let waits = !from_loading && t.shown.as_ref().is_some_and(waits);
                match (&mut t.loading, &mut t.shown) {
                    (Some(l), _) if from_loading => l.live.overlay = o,
                    (_, Some(s)) => match &mut s.next {
                        Some(n) => n.overlay = o,
                        None => s.live.overlay = o,
                    },
                    _ => {}
                }
                if !waits {
                    self.show_update(active);
                }
            }
            PageEvent::Update(command, update) => self.on_update(index, from_loading, command, update, now),
            PageEvent::Dialog(question) => {
                self.on_dialog(index, id, *question);
                self.leave_waits(index, now);
            }
            PageEvent::Tally(tally) => match (&mut t.loading, &mut t.shown) {
                (Some(l), _) if from_loading => l.live.tally = Some(tally),
                (_, Some(s)) => s.live.tally = Some(tally),
                _ => {}
            },
            PageEvent::Trouble(trouble) => {
                if let Some(l) = t.loading.as_mut().filter(|_| from_loading) {
                    l.live.trouble = Some(trouble);
                }
            }
            PageEvent::Icon(icon) => {
                let live = match (&mut t.loading, &mut t.shown) {
                    (Some(l), _) if from_loading => &mut l.live,
                    (_, Some(s)) => &mut s.live,
                    _ => return,
                };
                live.icon = icon.map(ui::Icon::Pixels);
                self.toolbar_dirty = true;
            }
            PageEvent::Sharp(key, tile) if active && !from_loading => {
                // Nobody waits for others any more.
                if let Some(tile) = tile.filter(|_| self.tiles.keep.contains(&key)) {
                    self.tiles.layers.insert(key, tile);
                } else if let Some(lens) = t.shown.as_mut().and_then(|s| s.lens.as_mut()) {
                    lens.give_up(key);
                }
                self.dirty = true;
            }
            PageEvent::Lost => self.on_lost(index, id, now),
            PageEvent::LinkRect(r) => self.found_link = Some(r),
            PageEvent::Frozen(frozen) if !active && !from_loading => {
                t.frozen = frozen;
                if frozen {
                    // It can be discarded now.
                    t.held = None;
                }
            }
            PageEvent::Drafts(url, bytes) if from_loading => {
                if let Some(l) = &mut t.loading {
                    l.drafts = Some((url, bytes));
                }
            }
            PageEvent::Drafts(url, bytes) => {
                if let Some(e) = t.history.current_mut().filter(|e| e.document == id && e.url == url && !e.posted) {
                    e.drafts = bytes.into();
                }
            }
            PageEvent::Parting(number, hold, forms) if !active && !from_loading && t.loading.is_none() && t.parting == Some(number) => {
                t.parting = None;
                if hold.is_none() {
                    t.save_scroll();
                    if let Some(s) = t.shown.take() {
                        t.rest = Some(Rest { url: s.info.url.clone(), title: s.info.title.clone(), forms });
                    }
                    t.frozen = false;
                    t.set_memory(PageMemory::default());
                    self.sweeps = SWEEPS;
                }
            }
            PageEvent::Memory(m) if !from_loading || t.shown.is_none() => t.set_memory(m),
            _ => {}
        }
    }

    /// A page has something for the browser to do.
    fn on_update(&mut self, index: usize, from_loading: bool, command: u64, mut update: Update, now: Instant) {
        if let Update::Extension(text) = &update {
            return self.hear_extension(index, from_loading, text, now);
        }
        if let Update::ExtensionIn(said) = &update {
            return self.hear_extension_in(index, from_loading, said, now);
        }
        if let Update::Navigate { to, new_tab, .. } = &mut update {
            *new_tab |= self.leaves_pane(&to.url);
            if self.is_kept_from_extension(index, from_loading, &to.url) {
                return;
            }
            if self.from_trouble(index, from_loading, to, now) || self.from_marks(index, from_loading, to, now) || self.from_settings(index, from_loading, to, now) {
                return;
            }
            self.from_list(index, from_loading, to);
        }
        let active = index == self.active;
        if active && !from_loading && matches!(update, Update::SameDocument { push: true, .. }) {
            self.keep_sight(true, now);
        }
        if active && !from_loading && matches!(update, Update::WheelDefault { .. }) && self.pinch_left(command & !crate::page::LATE, now) {
            return;
        }
        let Some(t) = self.tabs.get_mut(index) else { return };
        let live = match (&mut t.loading, &mut t.shown) {
            (Some(l), _) if from_loading => &mut l.live,
            (_, Some(s)) => &mut s.live,
            _ => return,
        };
        match update {
            Update::Listens(l) => live.listens = l,
            Update::Icon(icon) => {
                live.icon = icon.map(ui::Icon::File);
                self.toolbar_dirty = true;
            }
            Update::Hover { cursor, link } => (live.cursor, live.link) = (Some(cursor), link),
            Update::Popup(p) => {
                live.marked = p.as_ref().and_then(|p| p.selected).map_or((0, 0), |i| (i, i.saturating_sub(5)));
                live.popup = p;
                if active && self.is_covered() {
                    self.choose(None);
                }
                self.show_update(active);
            }
            Update::AddressField(field) => live.address_field = field,
            Update::Address(origin, address) if !from_loading => self.heed_address(index, origin, address, now),
            Update::LoginField(field) => live.login = field,
            Update::NewPassword(field) => live.new_password = field,
            Update::Access(tree) => {
                if let Some(page) = t.shown.as_ref().filter(|_| !from_loading).map(|s| s.page.id) {
                    self.heed_tree(page, tree);
                }
            }
            Update::Words(words) => {
                if let Some(page) = t.shown.as_ref().filter(|_| !from_loading).map(|s| s.page.id) {
                    self.heed_words(page, words.map(|w| *w));
                }
            }
            Update::Drag(start) => {
                if let Some(page) = t.shown.as_ref().filter(|_| !from_loading).map(|s| s.page.id) {
                    self.begin_drag(page, active, *start, now);
                }
            }
            Update::DragTold { effect, dropped } => {
                if let Some(page) = t.shown.as_ref().filter(|_| !from_loading).map(|s| s.page.id) {
                    self.heed_drag(page, effect, dropped);
                }
            }
            Update::Login(login) if !from_loading => self.heed_login(index, login, now),
            Update::Menu(what) => {
                if let Some(page) = t.shown.as_ref().filter(|_| active && !from_loading).map(|s| s.page.id) {
                    self.open_menu(page, *what, now);
                }
            }
            Update::Files { ask, multiple, folder } => {
                let shown = t.shown.as_mut().filter(|_| !from_loading && active);
                // The click was for that.
                let page = shown.map(|s| (s.touched = None, s.page.id).1);
                self.choose_files(page, ask, multiple, folder);
            }
            Update::Fullscreen(Some(ask)) => self.ask_fullscreen(index, from_loading, ask, now),
            Update::Fullscreen(None) => {
                let page = t.shown.as_ref().filter(|_| !from_loading).map(|s| s.page.id);
                if self.full.take_if(|f| Some(f.0) == page).is_some() {
                    self.toolbar_dirty = true;
                }
            }
            Update::FullscreenName(name) => {
                let page = t.shown.as_ref().filter(|_| !from_loading).map(|s| s.page.id);
                if let Some(f) = self.full.as_mut().filter(|f| Some(f.0) == page) {
                    f.1 = name;
                    self.toolbar_dirty = true;
                }
            }
            Update::Save(what) | Update::Printed(0, what) => self.save(what),
            Update::Printed(job, what) => {
                let page = t.shown.as_ref().filter(|_| !from_loading).map(|s| s.page.id);
                if let Some(what) = self.keep_from_printer(page, job, what, now) {
                    self.save(what);
                }
            }
            // A page that is asked whether it may be left does not choose
            // where to.
            Update::Navigate { .. } | Update::Reload(_) | Update::Travel(_) if !from_loading && t.leaving.is_some() => {}
            Update::Navigate { to, new_tab: true, .. } => {
                // A page that nobody has touched opens no tabs.
                let touched = t.shown.as_mut().filter(|_| !from_loading).and_then(|s| s.touched.take());
                if touched.is_some_and(|at| now.saturating_duration_since(at) < ACTIVATION) {
                    let show = active
                        && t.shown
                            .as_ref()
                            .is_some_and(|s| s.foreground_click == Some(command));
                    self.open_navigation(to, !show, now);
                }
            }
            Update::Navigate { to, .. } if !from_loading && t.is_leaving(to.touched) => {}
            Update::Navigate { to, .. } if to.refreshes > 0 => self.refresh(index, to, from_loading, now),
            Update::Navigate { to, replace, .. } => {
                let kind = match &t.loading {
                    Some(l) if from_loading => l.kind,
                    _ if replace => Kind::Replace,
                    _ => Kind::New,
                };
                self.load(index, to, kind, now);
            }
            Update::Reload(_) | Update::Travel(_) if !from_loading && t.is_leaving(None) => {}
            Update::Reload(space) => {
                if let Some(s) = t.shown.as_ref().filter(|_| !from_loading) {
                    let led = t.history.current().and_then(|e| e.initiator.as_ref());
                    let to = again(s.info.url.clone(), Some(space), led, CacheMode::NoCache);
                    self.load(index, to, Kind::Reload, now);
                }
            }
            Update::Travel(delta) if active && !from_loading => self.travel(delta as isize, now),
            Update::SameDocument { url, state, push } => match (&mut t.loading, &mut t.shown) {
                (Some(l), _) if from_loading => {
                    if let Some(last) = l.moves.last_mut().filter(|_| !push) {
                        (last.0, last.1) = (url, state);
                    } else if l.moves.len() < 100 {
                        l.moves.push((url, state, push));
                    }
                }
                (_, Some(s)) => {
                    let entry = Entry {
                        url: url.clone(),
                        title: s.info.title.clone(),
                        scroll: s.scroll.offset(),
                        document: s.page.id,
                        posted: s.posted,
                        drafts: t.history.same_draft(s.page.id, &url, self.house.history_cleared.get()),
                        state,
                        initiator: t.history.current().and_then(|e| e.initiator.clone()),
                    };
                    s.info.url = url;
                    // A page that nobody has used does not fill the list.
                    let visited = push && s.used;
                    if push {
                        t.save_scroll();
                        t.history.push(entry);
                    } else if let Some(e) = t.history.current_mut() {
                        *e = entry;
                    }
                    if active {
                        self.sync_address();
                    }
                    if visited {
                        self.visited(index);
                    }
                }
                _ => {}
            },
            Update::ScrollTo(x, y) => match (&mut t.loading, &mut t.shown) {
                (Some(l), _) if from_loading => {
                    l.target = (x, y);
                    l.scroll = l.info.as_ref().map_or((x, y), |i| Scroll::at(x, y, limits(i)).offset());
                    self.refresh_tiles();
                }
                (_, Some(s)) => {
                    s.target = None;
                    let at = if let Some(next) = &s.next {
                        // The page already uses the new layout. Echoing the old
                        // tiles' offset would undo even the last step of a glide.
                        s.next_scroll = Some((x, y));
                        s.scroll_after(next)
                    } else {
                        s.scroll.jump(x, y);
                        s.scroll.offset()
                    };
                    if active {
                        self.moved_to(now, at);
                    }
                }
                _ => {}
            },
            Update::Title(title) => {
                match (&mut t.loading, &mut t.shown) {
                    (Some(l), _) if from_loading => {
                        if let Some(i) = &mut l.info {
                            i.title = title;
                        }
                    }
                    (_, Some(s)) => {
                        if let Some(n) = &mut s.next {
                            n.title.clone_from(&title);
                        }
                        if let Some(e) = t.history.current_mut().filter(|e| e.document == s.page.id) {
                            e.title.clone_from(&title);
                        }
                        s.info.title = title;
                        self.renamed(index);
                    }
                    _ => {}
                }
                self.toolbar_dirty = true;
            }
            Update::Clipboard(text) if active && !from_loading => clipboard::write(&text),
            Update::Copied(both) if active && !from_loading => clipboard::write_rich(&both.0, &both.1),
            Update::KeyDefault(key, mods) if active && !from_loading => self.scroll_key(&key, mods, now),
            Update::Block(block) => {
                if let Some(page) = t.shown.as_ref().filter(|_| active && !from_loading).map(|s| s.page.id) {
                    self.on_block(page, block, now);
                }
            }
            Update::WheelDefault { delta, notched } => {
                // The answer may come too late.
                if let Some(s) = t.shown.as_mut().filter(|_| !from_loading) {
                    let (number, late) = (command & !crate::page::LATE, command & crate::page::LATE != 0);
                    let waits = s.wheel.iter().position(|w| w.0 == number);
                    if let Some(i) = waits {
                        s.wheel.remove(i);
                    }
                    // A far frame leaves it to the page when that is done with it.
                    if waits.is_some() || late && number <= s.heard {
                        if active {
                            self.scroll_now(delta, notched, now);
                        }
                    }
                }
            }
            Update::Evaluated(result) if active && !from_loading => {
                if let Some(result) = self.heed_evaluated(result) {
                    self.evaluated = Some(result);
                }
            }
            Update::Evaluated(result) => self.evaluated = Some(result),
            Update::Console(text) if active => self.heed_console(&text),
            Update::FindSelection(text) => {
                let page = t
                    .shown
                    .as_ref()
                    .filter(|_| active && !from_loading)
                    .map(|s| s.page.id);
                if let Some((_, step)) = self.selection_request.take_if(|(id, _)| Some(*id) == page)
                {
                    self.use_selection(text);
                    if let Some(back) = step {
                        self.find_next(back, now);
                    }
                }
            }
            Update::Found(found) => {
                let page = t.shown.as_ref().filter(|_| !from_loading).map(|s| s.page.id);
                if let Some(f) = self.find.as_mut().filter(|f| Some(f.page) == page) {
                    f.found = found;
                    self.toolbar_dirty = true;
                }
            }
            Update::Contains(yes) => self.contains = Some(yes),
            Update::Outside { to, origin } => self.heed_outside(index, from_loading, origin, to.url, now),
            Update::Permission(wish) => self.heed_wish(index, from_loading, *wish, now),
            Update::Playing(playing) => self.heed_playing(index, from_loading, playing.map(|p| *p)),
            Update::Film(film) => self.heed_film(index, from_loading, &film),
            Update::Leave(leave) if !from_loading => self.on_leave(index, leave, now),
            _ => {}
        }
    }

    /// Drops wheel movements that the page has prevented, and goes on with
    /// those that it takes too long to look at.
    fn settle_wheel(&mut self, done: Option<(u64, u64)>, now: Instant) {
        let Some(s) = self.shown_mut() else { return };
        if let Some((_, done)) = done.filter(|d| d.0 == s.page.id) {
            s.wheel.retain(|w| w.0 > done);
            s.heard = done;
        }
        while let Some((_, _, delta, notched)) = self.shown_mut().and_then(|s| {
            let late = s.wheel.front().is_some_and(|w| now >= w.1);
            if late { s.wheel.pop_front() } else { None }
        }) {
            self.scroll_now(delta, notched, now);
        }
    }

    /// The next frame shows what the page made of the last input.
    fn show_update(&mut self, active: bool) {
        if active {
            self.dirty = true;
            self.updated = true;
        }
    }

    /// Replaces the current page by the one that was loading.
    fn commit(&mut self, index: usize, now: Instant) {
        // It may have been led to another site on the way.
        let loaded = self.tabs.get(index).and_then(|t| t.loading.as_ref()?.info.as_ref());
        let viewport = self.viewport_for(loaded.map_or("", |i| i.url.as_str()));
        let active = index == self.active;
        if active {
            // The page that was asked says nothing any more.
            self.contains = Some(false);
            let kind = self.tab().and_then(|t| t.loading.as_ref()).map(|l| l.kind);
            if matches!(kind, Some(Kind::New | Kind::Traverse(_))) {
                self.keep_sight(false, now);
            }
            self.end_pinch();
            self.end_pulls(true);
        }
        let Some(t) = self.tabs.get_mut(index) else {
            return;
        };
        let Some(Loading {
            service,
            page,
            initiator,
            kind,
            info: Some(mut info),
            scroll,
            target,
            posted,
            mut live,
            moves,
            drafts,
            wishes,
            ..
        }) = t.loading.take()
        else {
            return;
        };
        service.finish(page.service_client());
        t.save_scroll();
        let entry = Entry {
            url: info.url.clone(),
            title: info.title.clone(),
            scroll,
            document: page.id,
            posted,
            drafts: match kind {
                Kind::Traverse(i) => t.history.get(i),
                Kind::Reload if t.rest.is_some() => t.history.current(),
                _ => None,
            }.filter(|e| e.url == info.url).map(|e| e.drafts.clone()).unwrap_or_default(),
            state: 0,
            initiator,
        };
        t.record_entry(kind, entry);
        for (url, state, push) in moves {
            info.url.clone_from(&url);
            let Some(now) = t.history.current().cloned() else { break };
            let drafts = t.history.same_draft(page.id, &url, self.house.history_cleared.get());
            let entry = Entry { url, state, drafts, ..now };
            if push && matches!(kind, Kind::New | Kind::Replace) {
                t.history.push(entry);
            } else if let Some(e) = t.history.current_mut() {
                *e = entry;
            }
        }
        if let Some((url, bytes)) = drafts {
            if let Some(e) = t.history.current_mut().filter(|e| e.url == url && !e.posted) {
                e.drafts = bytes.into();
            }
        }
        if !active {
            // A tab opened behind another may never have been selected.
            t.used.get_or_insert(now);
        }
        t.rest = None;
        t.wake = Wake::Shown;
        t.stopped = false;
        t.frozen = false;
        t.set_memory(PageMemory::default());
        let asked = info.viewport;
        let limit = limits(&info);
        page.show(info.layout);
        page.send(Command::Scroll(scroll.0, scroll.1));
        live.overlay = std::mem::take(&mut info.overlay);
        let profile = self.shared.client.profile();
        if profile.mode() == ProfileMode::ReadWrite {
            // Off this thread, since it waits for the disk.
            let profile = profile.clone();
            let _ = std::thread::Builder::new().name("profile-flush".into()).spawn(move || profile.flush());
        }
        // Dropping the old page ends its thread.
        let s = t.shown.insert(Shown {
            page,
            info,
            next: None,
            next_scroll: None,
            target: Some(target).filter(|t| *t != scroll),
            posted,
            asked,
            laid: asked,
            skipped: false,
            scroll: Scroll::at(scroll.0, scroll.1, limit),
            lens: None,
            live,
            wheel: VecDeque::new(),
            touched: None,
            foreground_click: None,
            used: false,
            acting: 0,
            heard: 0,
        });
        if active {
            if s.asked != viewport && self.resize_at.is_none() {
                s.asked = viewport;
                s.page.send(Command::Resize(viewport));
            }
            self.loading_at = None;
            self.pressed = None;
            self.bars.clear();
            // A tile can commit the page after tend_passwords, before the next key.
            self.tend_addresses();
            self.sync_address();
            self.after_move(now);
        }
        if matches!(kind, Kind::New | Kind::Replace) {
            self.visited(index);
        }
        if let Some(to) = self.tabs.get_mut(index).and_then(|t| t.later.take()) {
            self.refresh(index, to, false, now);
        }
        // It says so only once.
        let playing = self.tabs.get_mut(index).and_then(|t| t.shown.as_mut()?.live.playing.take());
        if playing.is_some() {
            self.heed_playing(index, false, playing);
        }
        for wish in wishes {
            self.heed_wish(index, false, wish, now);
        }
        // A tile can commit after the regular sound pass, with no further wakeup.
        self.tend_sounds(now);
        self.toolbar_dirty = true;
    }

    /// Shows the layout for the new window size at the same place of the page.
    fn adopt_layout(&mut self, index: usize) {
        let viewport = self.viewport_of(index);
        let Some(s) = self.tabs.get_mut(index).and_then(|t| t.shown.as_mut()) else {
            return;
        };
        let Some(mut next) = s.next.take() else { return };
        s.skipped = false;
        let (x, y) = s.scroll_after(&next);
        s.next_scroll = None;
        s.scroll.set_limits(limits(&next));
        if (x, y) != s.scroll.offset() {
            s.scroll.jump(x, y);
        }
        s.target = s.target.filter(|t| *t != (x, y));
        // The URL may have got another fragment since the page was loaded.
        next.url = std::mem::take(&mut s.info.url);
        s.live.overlay = std::mem::take(&mut next.overlay);
        s.info = next;
        Browser::fit_look(s);
        s.page.show(s.info.layout);
        let caught_up = s.info.viewport == viewport;
        if index == self.active && !caught_up {
            self.resize_at.get_or_insert_with(Instant::now);
        }
        self.show_update(index == self.active);
    }

    // ----- tiles -----

    /// Takes painted tiles and shows a new page or layout once it is complete.
    fn collect_tiles(&mut self, now: Instant) {
        let area = self.page_area();
        let Some(t) = self.tabs.get(self.active) else {
            return;
        };
        let new = self.raster.take();
        let candidate = t.shown.as_ref().is_some_and(|s| s.next.is_some())
            || t.loading.as_ref().is_some_and(|l| l.info.is_some());
        if new.is_empty() && !candidate {
            return;
        }
        // Tiles far from this view go first if there are too many.
        let view = match (&t.shown, &t.loading) {
            (Some(s), _) => view_of(&s.info, s.scroll.offset(), area),
            (None, Some(Loading { info: Some(i), scroll, .. })) => view_of(i, *scroll, area),
            _ => PxRect::default(),
        };
        // What is on screen in the place of a new one, which may look the same:
        // a canvas is often drawn on again without a difference.
        let older: Vec<(TileKey, TileKey)> = match t.shown.as_ref().filter(|_| !new.is_empty()) {
            Some(s) => {
                let spots = s.info.scene.spots(&visible(view, s.info.content_px)).into_iter().filter_map(|p| Some((p.key?, p.before?)));
                let layers = s.info.scene.layers().into_iter().flatten().filter_map(|(_, key, before)| Some((key, before?)));
                spots.chain(layers).collect()
            }
            None => Vec::new(),
        };
        let came = !new.is_empty();
        for (key, mut tile) in new {
            // It may have been asked for so long ago that nobody needs it.
            if !self.tiles.keep.contains(&key) {
                continue;
            }
            if let Some((_, old)) = older.iter().find(|o| o.0 == key) {
                let old = if key.is_layer() { self.tiles.layers.get(old) } else { self.tiles.cache.get(old) };
                old.inspect(|old| TileCache::name(old, &mut tile));
            }
            // One that is here already was painted without its images.
            let known = self.tiles.cache.contains(&key) || self.tiles.layers.contains_key(&key);
            self.dirty |= known || self.gaps != Gaps::default();
            if key.is_layer() {
                self.tiles.layers.insert(key, tile);
            } else {
                self.tiles.cache.insert(key, tile, view);
            }
        }
        let complete = |info: &LayoutInfo, scroll| self.tiles.complete(info, view_of(info, scroll, area));
        let loaded = t.loading.as_ref().and_then(|l| Some((l.info.as_ref()?, l.scroll)));
        let commit = loaded.is_some_and(|(i, scroll)| complete(i, scroll));
        let next = t.shown.as_ref().and_then(|s| Some((s.next.as_ref()?, s)));
        let adopt = next.is_some_and(|(n, s)| complete(n, s.scroll_after(n)));
        // Pictures that all tiles are made of go, and make room for others.
        let sheds = came && t.shown.as_ref().is_some_and(|s| s.info.scene.picture_bytes() + s.next.as_ref().map_or(0, |n| n.scene.picture_bytes()) > 0);
        let sheds = sheds || came && loaded.is_some_and(|(i, _)| i.scene.picture_bytes() > 0);
        if commit {
            self.commit(self.active, now);
        } else if adopt {
            self.adopt_layout(self.active);
        }
        if commit || adopt || sheds {
            self.refresh_tiles();
        }
    }

    /// Drops tiles that are no longer useful and asks for those that are
    /// missing: first what is on screen, then what will replace it, then what
    /// comes into view next.
    fn refresh_tiles(&mut self) {
        let area = self.page_area();
        // Put back below.
        let mut lens = self.shown_mut().and_then(|s| {
            let place = lens::Place::of(s, area, view_of(&s.info, s.scroll.offset(), area));
            Some((place, s.lens.take()?))
        });
        let Some(t) = self.tabs.get(self.active) else {
            return;
        };
        let mut moving = std::mem::take(&mut self.tiles.moving);
        let have = &self.tiles;
        let mut plan = Plan { packs: self.packs, ..Plan::default() };
        let mut wanted = Vec::new();
        if let Some(s) = &t.shown {
            let view = view_of(&s.info, s.scroll.offset(), area);
            plan.add_layers(have, &s.info);
            if lens.is_none() {
                plan.add_moving(&mut moving, have, &s.info, view);
            }
            let mut rows = plan.add(have, &s.info, &visible(view, s.info.content_px), Place::Screen);
            let mut newest = &s.info;
            let mut view = view;
            if let Some(n) = &s.next {
                // The page can only record its newest layout.
                newest = n;
                view = view_of(n, s.scroll_after(n), area);
                plan.add_layers(have, n);
                plan.add_moving(&mut moving, have, n, view);
                rows = plan.add(have, n, &visible(view, n.content_px), Place::Screen);
            }
            if self.prefetch {
                let room = (have.cache.budget() / tile_cost()).saturating_sub(plan.keep.len());
                let ahead = ahead(view, newest.content_px, s.scroll.direction(), room);
                let next = ahead.first().filter(|_| s.scroll.direction() != 0).map(|t| t.1);
                let (near, far) = ahead.split_at(ahead.iter().take_while(|t| Some(t.1) == next).count());
                rows.extend(plan.add(have, newest, near, Place::Near));
                rows.extend(plan.add(have, newest, far, Place::Far));
            }
            wanted.push((&s.page, newest.layout, rows));
            if let Some((place, lens)) = &mut lens {
                // After what the page shows without it, which can be drawn larger.
                let sharp = lens.want(place, &mut plan, &mut moving, have, &s.info, view_of(&s.info, s.scroll.offset(), area));
                s.page.want_sharp(s.info.layout, sharp);
            }
        }
        if let Some(l) = &t.loading {
            if let Some(i) = &l.info {
                plan.add_layers(have, i);
                plan.add_moving(&mut moving, have, i, view_of(i, l.scroll, area));
                let rows = plan.add(have, i, &visible(view_of(i, l.scroll, area), i.content_px), Place::Screen);
                wanted.push((&l.page, i.layout, rows));
            }
        }
        self.raster.want(plan.jobs, &plan.keep);
        let keep = plan.keep;
        // What is painted needs no picture any more. That makes room for others.
        let next = t.shown.as_ref().and_then(|s| s.next.as_deref());
        let shown = t.shown.as_ref().map(|s| &*s.info);
        for info in shown.into_iter().chain(next).chain(t.loading.as_ref().and_then(|l| l.info.as_deref())) {
            info.scene.shed(|k| self.tiles.cache.contains(k) || !keep.contains(k));
        }
        for (page, layout, rows) in wanted {
            page.want_rows(layout, rows);
        }
        self.tiles.cache.retain(|k| keep.contains(k));
        self.tiles.layers.retain(|k, _| keep.contains(k));
        self.tiles.keep = keep;
        moving.tidy();
        self.tiles.moving = moving;
        if let (Some(s), Some((_, lens))) = (self.shown_mut(), lens) {
            s.lens = Some(lens);
        }
    }

    /// The page was scrolled.
    fn after_move(&mut self, now: Instant) {
        let Some(s) = self.shown_mut() else { return };
        // Input takes precedence over a scroll waiting for the next layout.
        s.next_scroll = None;
        let at = s.scroll.offset();
        self.moved_to(now, at);
    }

    fn moved_to(&mut self, now: Instant, (x, y): (f32, f32)) {
        self.dirty = true;
        self.prefetch = true;
        self.tidy_at = Some(now + TIDY_DELAY);
        self.refresh_tiles();
        if let Some(s) = self.shown() {
            s.page.send(Command::Scroll(x, y));
        }
        if self.in_page() {
            self.hover_at = Some(now + HOVER_DELAY);
        }
    }

    // ----- input -----

    /// The pointer moved to a point of the window (CSS px).
    pub fn pointer_moved(&mut self, x: f32, y: f32) {
        // It stands still, whatever the system says; see [`Self::pointer_pushed`].
        if self.holds_pointer() {
            return;
        }
        self.pointer = (x, y);
        if self.point_at_panes() {
            return;
        }
        if self.window_full && (y <= 2.0 || y >= self.top()) {
            self.reveal_toolbar(y <= 2.0, Instant::now());
        }
        if self.move_drag(Instant::now()) {
            return;
        }
        if self.carry_tab() || self.carry_mark() {
            return;
        }
        // A list may appear between Down and Up. Keep the page's gesture
        // until release, except for a secondary press opening its own menu.
        let page_drag = self.pressed.is_some_and(|(button, _)| button != 2 || !self.has_menu());
        if !page_drag {
            let hit = self.list_hit();
            if self.has_menu() {
                self.mark_menu(match hit {
                    Some(ListHit::Menu(row)) => Some(row),
                    _ => None,
                });
                if hit.is_none() {
                    return;
                }
            }
            if hit.is_some() && !self.selecting && !self.bars.is_dragging() {
                if let Some(ListHit::Suggestion(row)) = hit {
                    self.mark_suggestion(row);
                }
                self.toolbar_dirty |= self.hover.take().is_some();
                self.hover_at = None;
                return self.leave_page();
            }
        }
        self.point_at_offer();
        if self.selecting {
            let at = self.toolbar.offset_at(&self.edit, x);
            self.edit.place(at, true);
            self.toolbar_dirty = true;
            return;
        }
        let zone = self.zone_at(x, y);
        if zone != self.hover {
            self.hover = zone;
            self.toolbar_dirty = true;
        }
        if self.asked().is_some() {
            // The page does not get to know.
            self.hover_at = None;
            if let Some(s) = self.shown_mut() {
                (s.live.cursor, s.live.link) = (None, None);
            }
            return;
        }
        if self.point_at_vault() {
            return self.leave_page();
        }
        if self.point_at_bars(Instant::now()) {
            return;
        }
        if let Some(row) = self.popup_row().filter(|_| !page_drag) {
            if let Some(s) = self.shown_mut() {
                s.live.marked.0 = row;
                self.dirty = true;
            }
        } else if self.in_page() || self.pressed.is_some() {
            self.hover_at = None;
            let mods = self.pressed.map_or_else(Mods::default, |p| p.1);
            self.acted_at.get_or_insert_with(Instant::now);
            self.send_pointer(MouseKind::Move, mods);
        } else {
            self.leave_page();
        }
    }

    /// The pointer left the window.
    pub fn pointer_left(&mut self) {
        // Where a button is held, the pointer is heard of outside of the window too.
        if self.bars.is_dragging() || self.pressed.is_some() || self.dragging.is_going() || self.row.is_held() || self.marks.is_held() {
            return;
        }
        self.pointer = (-1.0, -1.0);
        self.point_at_panes();
        self.hover_at = None;
        self.point_at_bars(Instant::now());
        self.leave_page();
        if self.hover.take().is_some() {
            self.toolbar_dirty = true;
        }
    }

    /// Nothing of the page is under the pointer any more.
    fn leave_page(&mut self) {
        if self.shown().is_some_and(|s| s.live.cursor.is_some()) {
            self.send_leave();
        }
    }

    fn send_leave(&mut self) {
        if let Some(s) = self.shown_mut() {
            (s.live.cursor, s.live.link) = (None, None);
            let (point, mods) = ((-1.0, -1.0), Mods::default());
            s.page.send(Command::Mouse { kind: MouseKind::Leave, point, mods });
        }
    }

    fn release_page(&mut self, button: u8, mods: Mods) {
        self.send_pointer(MouseKind::Up(button), mods);
        if self.list_hit().is_some() || self.popup_row().is_some() {
            // The page may not have answered the last Move yet.
            self.hover_at = None;
            self.send_leave();
        }
    }

    /// Whether the pointer is over the page.
    fn in_page(&self) -> bool {
        self.pointer.0 >= 0.0 && self.below_toolbar(self.pointer.1)
            && self.list_hit().is_none()
            && !self.is_covered() && !self.is_over_pane() && !self.is_over_card()
    }

    /// Tells the page what the pointer does.
    fn send_pointer(&mut self, kind: MouseKind, mods: Mods) {
        let point = self.page_point();
        let point = (point.x, point.y);
        if let Some(s) = self.shown_mut() {
            let number = s.page.send(Command::Mouse { kind, point, mods });
            if kind == MouseKind::Up(0) && mods.primary() && mods.shift {
                s.foreground_click = Some(number);
            }
            if kind != MouseKind::Move {
                s.acting = number;
            }
        }
    }

    /// The user does something to the page.
    fn touch(&mut self, now: Instant) {
        self.act(now);
        if let Some(s) = self.shown_mut() {
            (s.touched, s.used) = (Some(now), true);
        }
    }

    /// The same for what lets the page open no tabs.
    fn act(&mut self, now: Instant) {
        self.acted_at.get_or_insert(now);
        if let Some(s) = self.shown_mut() {
            s.target = None;
        }
    }

    /// A button went down in the page.
    fn press(&mut self, button: u8, mods: Mods, now: Instant) {
        if self.tab().is_some_and(Tab::waits) {
            if button == 0 {
                if let Some(notice) = self.crash_notice() {
                    if notice.hit(self.pointer) {
                        self.reload(false, now);
                    }
                } else {
                    self.wake(now);
                }
            }
            return;
        }
        if self.asked().is_some() {
            if button == 0 {
                self.click_dialog();
            }
            return;
        }
        // Nobody presses what is not seen.
        if self.is_covered() {
            return;
        }
        if self.shown().is_some_and(|s| s.live.popup.is_some()) {
            let row = self.popup_row();
            return self.choose(row);
        }
        if button == 0 && self.press_bar(now) {
            return;
        }
        self.touch(now);
        self.pressed = Some((button, mods));
        if button == 2 {
            self.await_menu(now);
        }
        self.send_pointer(MouseKind::Down(button), mods);
    }

    /// The secondary button went down, or up.
    pub fn secondary(&mut self, down: bool, mods: Mods, now: Instant) {
        if down {
            self.finish_name(true);
        }
        if !down && self.release_in_pane(|b| b.secondary(false, mods, now)) {
            return;
        }
        if down {
            if self.list_press(2).is_some() {
                return;
            }
            if self.press_pane_with(|b| b.secondary(true, mods, now)) {
                return;
            }
            match self.zone_at(self.pointer.0, self.pointer.1) {
                Some(Zone::Group(i)) => return self.group_menu(i),
                Some(Zone::Tab(i) | Zone::Sound(i) | Zone::CloseTab(i)) => return self.open_tab_menu(i),
                _ => {}
            }
            if !self.below_toolbar(self.pointer.1) && self.in_marks(self.pointer.1) {
                return match self.hovered_mark() {
                    Some(i) => self.open_mark_menu(i),
                    None => self.open_marks_menu(self.pointer.0),
                };
            }
        }
        if down && self.in_page() {
            if let Some(f) = &mut self.find {
                self.toolbar_dirty |= std::mem::take(&mut f.focused);
            }
            if std::mem::take(&mut self.focused) {
                self.sync_address();
            }
            self.press(2, mods, now);
        } else if self.pressed.take_if(|p| p.0 == 2).is_some() {
            self.release_page(2, mods);
        }
    }

    /// Ends the list of a `<select>`. For a page that is not seen nothing is chosen.
    fn choose(&mut self, option: Option<usize>) {
        let option = option.filter(|_| !self.is_covered());
        if let Some(s) = self.shown_mut() {
            let usable = |p: &Popup| option.is_none_or(|i| p.options.get(i).is_some_and(|o| o.1));
            if s.live.popup.as_ref().is_some_and(usable) {
                s.live.popup = None;
                s.page.send(Command::Choose(option));
                self.dirty = true;
            }
        }
    }

    /// Where the open list is in the window (CSS px).
    fn popup_rect(&self) -> Option<(Rect, usize)> {
        let s = self.shown()?;
        let p = s.live.popup.as_ref()?;
        let (w, h) = (self.page_area().w as f32 / self.scale, self.size.1 as f32 / self.scale);
        let at = self.on_screen(p.rect, p.fixed);
        let (left, top, wide, high) = (at.x, at.y, at.width, at.height);
        let below = h - top - high;
        let above = top - self.top();
        let up = below < 4.0 * ui::ROW && above > below;
        let room = (if up { above } else { below } / ui::ROW).floor().max(1.0) as usize;
        let rows = p.options.len().clamp(1, room.min(20));
        let height = rows as f32 * ui::ROW;
        let width = wide.max(80.0).min(w);
        // The page says where it is, and never covers the bars.
        let y = if up { top - height } else { top + high }.max(self.top());
        Some((Rect::new(left.clamp(0.0, (w - width).max(0.0)), y, width, height), rows))
    }

    /// The entry of the open list under the pointer.
    fn popup_row(&self) -> Option<usize> {
        let (r, _) = self.popup_rect()?;
        let live = &self.shown()?.live;
        let row = self.panel_row(&self.popup_clip, self.picture_origin(r.x, r.y), (r.width, r.height))?;
        let row = live.marked.1 + row;
        (row < live.popup.as_ref()?.options.len()).then_some(row)
    }

    /// Moves the mark in the open list and keeps it in sight.
    fn mark(&mut self, step: isize) {
        let rows = self.popup_rect().map_or(1, |p| p.1);
        let Some(s) = self.shown_mut() else { return };
        let Some(p) = &s.live.popup else { return };
        let last = p.options.len().saturating_sub(1);
        let (at, top) = s.live.marked;
        let at = at.saturating_add_signed(step).min(last);
        s.live.marked = (at, top.clamp((at + 1).saturating_sub(rows), at));
        self.dirty = true;
    }

    fn press_download(&mut self, x: f32, y: f32) {
        let (numbers, rows) = self.downloads.panel();
        match ui::list_part(&self.download_clip, &rows, x, y, self.download_size(rows.len()).0) {
            Some(ui::ListPart::Act(row, act)) => {
                if let Some(&number) = numbers.get(row) {
                    self.downloads.act_on(number, act);
                }
            }
            Some(ui::ListPart::Folder) => self.downloads.open_folder(),
            None => {}
        }
        self.dirty = true;
    }

    // Resolve the frontmost target before changing focus or closing a menu.
    // Only the primary button consumes a miss to dismiss an open menu.
    fn list_press(&mut self, button: u8) -> Option<ListHit> {
        let hit = self.list_hit();
        if hit.is_some() || (button == 0 && self.has_menu()) {
            self.focus_pane_for_press(None);
        }
        if button != 0 {
            self.close_menu();
        }
        // Secondary presses on page space used to leave the editor before
        // opening a context menu. Keep the blur without pressing through.
        if button == 2 && matches!(hit, Some(ListHit::Suggestion(_) | ListHit::Menu(_))) {
            self.take_keyboard();
        }
        hit
    }

    /// The primary button went down. Returns false if the last tab was closed.
    pub fn pointer_pressed(&mut self, mods: Mods, now: Instant) -> bool {
        self.input_at.get_or_insert(now);
        self.finish_name(true);
        match self.list_press(0) {
            Some(ListHit::Downloads(x, y)) => {
                self.close_menu();
                self.take_keyboard();
                self.press_download(x, y);
                return true;
            }
            Some(ListHit::Suggestion(row)) => {
                self.close_menu();
                self.open_suggestion(row, now);
                return true;
            }
            Some(ListHit::Menu(row)) => {
                self.choose_entry(row, now);
                return true;
            }
            None if self.has_menu() => {
                self.close_menu();
                return true;
            }
            None => {}
        }
        if self.press_question(now) || self.press_panes(mods, now) {
            return true;
        }
        let (x, y) = self.pointer;
        if self.fullscreen().is_some() && !self.below_toolbar(y) {
            self.leave_fullscreen();
            return true;
        }
        if self.press_card(now) || self.press_offer(now) {
            return true;
        }
        let zone = self.zone_at(x, y);
        if zone != Some(Zone::UrlBar) {
            self.take_keyboard();
        }
        if self.listing && zone != Some(Zone::Downloads) {
            self.listing = false;
            self.dirty = true;
        }
        match zone {
            Some(Zone::Site) => self.open_site(None),
            Some(Zone::Downloads) => self.toggle_list(),
            Some(Zone::Media) => self.open_media(0),
            Some(Zone::Star) => self.press_star(),
            Some(Zone::Extension(i)) => self.press_button(i, now),
            Some(Zone::Mark(_) | Zone::MoreMarks) if mods.ctrl && cfg!(target_os = "macos") => self.secondary(true, mods, now),
            Some(Zone::Mark(i)) => self.hold_mark(i, mods.primary()),
            Some(Zone::MoreMarks) => self.open_rest_menu(),
            // As on every Mac.
            Some(Zone::Tab(i) | Zone::Sound(i) | Zone::CloseTab(i)) if mods.ctrl && cfg!(target_os = "macos") => self.open_tab_menu(i),
            Some(Zone::Group(i)) if mods.ctrl && cfg!(target_os = "macos") => self.group_menu(i),
            Some(Zone::Group(i)) => self.hold_group(i),
            Some(Zone::Tab(i)) => self.press_tab(i, mods, now),
            Some(Zone::Sound(i)) => self.press_sound(i, now),
            Some(Zone::CloseTab(i)) => return self.close_tab(i, now),
            Some(Zone::SearchTabs) => self.search_tabs(),
            Some(Zone::NewTab) => self.open_tab("about:newtab", false, now),
            Some(Zone::Back) => self.traverse(-1, now),
            Some(Zone::Forward) => self.traverse(1, now),
            Some(Zone::Reload) if self.loading() => self.stop(),
            Some(Zone::Reload) => self.reload(mods.shift, now),
            Some(Zone::UrlBar) if self.find.is_some() => {
                let width = self.size.0 as f32 / self.scale - self.right_room();
                if ui::on_end_of_find(width, x, y) {
                    self.end_find();
                } else if let Some(f) = &mut self.find {
                    let at = self.toolbar.offset_at(&f.edit, x);
                    f.edit.place(at, mods.shift && f.focused);
                    f.focused = true;
                    self.toolbar_dirty = true;
                }
            }
            Some(Zone::UrlBar) if self.focused => {
                let at = self.toolbar.offset_at(&self.edit, x);
                self.edit.place(at, mods.shift);
                self.selecting = true;
                self.toolbar_dirty = true;
            }
            Some(Zone::UrlBar) if self.press_translation(x) => {}
            Some(Zone::UrlBar) if self.press_refusals(x, now) => {}
            Some(Zone::UrlBar) => self.focus_address(),
            None if self.press_vault(now) => {}
            None if self.in_page() && self.press_dev() => {}
            // As on every Mac. Elsewhere Control opens links in new tabs.
            None if self.below_toolbar(y) && mods.ctrl && cfg!(target_os = "macos") => {
                self.menu.by_control = true;
                self.secondary(true, mods, now);
            }
            None if self.below_toolbar(y) => self.press(0, mods, now),
            None => {}
        }
        true
    }

    /// The primary or middle button went up. `new_tab` is for the middle
    /// button and for the shortcut modifier.
    pub fn pointer_released(&mut self, new_tab: bool, now: Instant) {
        if self.release_in_pane(|b| b.pointer_released(new_tab, now)) {
            return;
        }
        self.selecting = false;
        self.let_go_of_tab(now);
        if self.let_go_of_mark(now) {
            return;
        }
        if self.drop_drag(now) {
            return;
        }
        if std::mem::take(&mut self.menu.by_control) {
            return self.secondary(false, Mods { ctrl: true, ..Mods::default() }, now);
        }
        if std::mem::take(&mut self.on_bar) {
            self.bars.release(now);
            self.bars_at = Some(now);
            return;
        }
        let Some((button, mut mods)) = self.pressed.take_if(|p| p.0 != 2) else { return };
        self.input_at.get_or_insert(now);
        // The same click, which may have been used up when it went down.
        let used = self.shown().is_some_and(|s| s.touched.is_none());
        self.touch(now);
        if let Some(s) = self.shown_mut().filter(|_| used) {
            s.touched = None;
        }
        if new_tab && button == 0 {
            if cfg!(target_os = "macos") {
                mods.meta = true;
            } else {
                mods.ctrl = true;
            }
        }
        self.release_page(button, mods);
        let (x, y) = (self.pointer.0 * self.scale, self.pointer.1 * self.scale);
        if x < 0.0 || y < 0.0 || x >= self.size.0 as f32 || y >= self.size.1 as f32 {
            self.pointer_left();
        }
    }

    /// The middle button went down.
    pub fn middle_pressed(&mut self, now: Instant) {
        if self.list_press(1).is_some() {
            return;
        }
        if self.press_pane_with(|b| b.middle_pressed(now)) {
            return;
        }
        let zone = self.zone_at(self.pointer.0, self.pointer.1);
        if let Some(Zone::Tab(i) | Zone::Sound(i) | Zone::CloseTab(i)) = zone {
            if !self.close_tab(i, now) {
                self.quit = leave::Quit::Now;
            }
        } else if let Some(Zone::Mark(i)) = zone {
            self.press_mark(i, true, now);
        } else if self.in_page() {
            self.press(1, Mods::default(), now);
        }
    }

    /// Trackpad movement in CSS px; positive is further down the page.
    pub fn scroll_pixels(&mut self, dx: f32, dy: f32, now: Instant) {
        if self.scroll_menu(dy) || self.list_hit().is_some() {
            return;
        }
        if let Some(b) = self.pane_over() {
            return b.scroll_pixels(dx, dy, now);
        }
        self.wheel((dx, dy), false, now);
    }

    /// Wheel notches; positive is further down the page.
    pub fn scroll_lines(&mut self, dx: f32, dy: f32, now: Instant) {
        if self.scroll_menu(dy * LINE) || self.list_hit().is_some() {
            return;
        }
        if let Some(b) = self.pane_over() {
            return b.scroll_lines(dx, dy, now);
        }
        self.wheel((dx * LINE, dy * LINE), true, now);
    }

    fn wheel(&mut self, delta: (f32, f32), notched: bool, now: Instant) {
        self.input_at.get_or_insert(now);
        if self.asked().is_some() || self.has_menu() || self.scroll_vault(delta.1) || self.is_covered() {
            return;
        }
        if (0.0..ui::TABS).contains(&self.pointer.1)
            && !self.toolbar_hidden
            && !self.is_pane()
            && self.fullscreen().is_none()
        {
            let by = if delta.0.abs() > delta.1.abs() {
                delta.0
            } else {
                delta.1
            };
            let row = self.tab_row();
            if by.is_finite() && by != 0.0 {
                let step = if notched {
                    by.signum() * ui::TAB_MIN
                } else {
                    by
                };
                self.ends
                    .shift(self.size.0 as f32 / self.scale, row, step, None);
            }
            (self.dirty, self.toolbar_dirty) = (true, true);
            return;
        }
        if self.shown().is_some_and(|s| s.live.popup.is_some()) {
            return self.mark(if delta.1 > 0.0 { 1 } else { -1 });
        }
        let (point, enlarged) = (self.page_point(), self.enlarged() * self.look().scale);
        let (point, delta) = ((point.x, point.y), (delta.0 / enlarged, delta.1 / enlarged));
        let Some(s) = self.shown_mut() else { return };
        let listens = s.live.listens;
        if listens.wheel {
            let mods = Mods::default();
            let number = s.page.send(Command::Wheel { point, delta, mods, notched });
            if listens.blocking_wheel {
                s.wheel.push_back((number, now + WHEEL_PATIENCE, delta, notched));
                return;
            }
        }
        self.scroll_now(delta, notched, now);
    }

    fn scroll_now(&mut self, by: (f32, f32), notched: bool, now: Instant) {
        let by = if notched { by } else { self.ease_pull(by) };
        let (dx, dy) = self.pan(by, now);
        let Some(s) = self.shown_mut() else { return };
        s.target = None;
        let old = s.scroll.offset();
        let moved = !notched && s.scroll.by(dx, dy);
        if notched {
            s.scroll.ease_by(dx, dy, now);
        }
        let new = s.scroll.offset();
        self.show_bars((dx != 0.0, dy != 0.0), now);
        if moved {
            self.after_move(now);
        }
        if !notched {
            let went = (new.0 - old.0, new.1 - old.1);
            self.pulls.panned(by.0 - dx);
            self.pull_on(went, (dx - went.0, dy - went.1), now);
        }
    }

    /// The user scrolls the page.
    fn show_bars(&mut self, ways: (bool, bool), now: Instant) {
        self.bars.show((), ways, now);
        self.bars_at = Some(now);
    }

    /// The pointer has moved. Returns whether that is only for a scrollbar of
    /// the page.
    fn point_at_bars(&mut self, now: Instant) -> bool {
        if self.bars.is_empty() {
            return false;
        }
        let dragging = self.bars.is_dragging();
        let at = Some(self.page_point()).filter(|_| self.in_page() || dragging);
        let Some(s) = self.tabs.get(self.active).and_then(|t| t.shown.as_ref()) else { return false };
        let to = self.bars.point(at, now, |()| own_bars(s));
        self.bars_at = Some(now);
        if let Some(((), to)) = to {
            self.jump(to, now);
        }
        dragging
    }

    /// The user puts the page somewhere.
    fn jump(&mut self, (x, y): (f32, f32), now: Instant) {
        if let Some(s) = self.shown_mut() {
            s.target = None;
            s.scroll.jump(x, y);
            self.after_move(now);
        }
    }

    /// The button went down. Returns whether that was on a scrollbar of the
    /// page.
    fn press_bar(&mut self, now: Instant) -> bool {
        let at = self.page_point();
        let Some(s) = self.tabs.get_mut(self.active).and_then(|t| t.shown.as_mut()) else { return false };
        let Some(to) = self.bars.press(at, now, |()| own_bars(s)) else { return false };
        self.on_bar = true;
        self.bars_at = Some(now);
        s.target = None;
        if let Some(((), (x, y))) = to {
            s.scroll.ease_to(x, y, now);
        }
        true
    }

    /// Scrolls at a constant speed (CSS px per second), for measurements.
    pub fn glide(&mut self, dy: f32, speed: f32, now: Instant) {
        if let Some(s) = self.shown_mut() {
            s.target = None;
            s.scroll.glide(dy, speed, now);
        }
    }

    /// Scrolls to a vertical offset at once.
    pub fn scroll_to(&mut self, y: f32, now: Instant) {
        if let Some(s) = self.shown_mut() {
            let x = s.scroll.offset().0;
            s.target = None;
            s.scroll.jump(x, y);
            self.after_move(now);
        }
    }

    fn focus_address(&mut self) {
        self.finish_setting();
        self.leave_fullscreen();
        self.end_find();
        self.composing = None;
        self.choose(None);
        self.focused = true;
        self.user.forget();
        self.edit.select_all();
        self.toolbar_dirty = true;
    }

    /// Says of the key that comes next what it writes with nothing held, and what the one at its
    /// place writes on an American keyboard: shortcuts of extensions go by that.
    pub fn name_key(&mut self, bare: Option<String>, place: Option<char>) {
        self.bare = (bare, place);
    }

    /// Keys that write nothing yet, such as an accent: they can only be a shortcut.
    pub fn silent_key(&mut self, mods: Mods, now: Instant) {
        let bare = std::mem::take(&mut self.bare);
        if let Some(t) = bare.0.clone() {
            self.extension_key(&Key::Text(t), bare, mods, now);
        }
    }

    /// A key press. Returns false if the last tab was closed.
    pub fn key(&mut self, key: &Key, mods: Mods, now: Instant) -> bool {
        self.press_key(key, mods, false, now)
    }

    /// Whether Escape has just ended fullscreen. `again` says that a key which is
    /// down has come again.
    fn is_escaping(&self, again: bool, now: Instant) -> bool {
        let time = if again { KEY_HELD } else { KEY_COMES };
        self.escaped.is_some_and(|at| now.saturating_duration_since(at) < time)
    }

    // Downloads are painted last. Escape peels off just that panel.
    // Reveal a keyboard list before moving its mark, never confirm it blind.
    fn download_list_key(&mut self, key: &Key) -> bool {
        if !self.listing {
            return false;
        }
        match key {
            Key::Escape if self.fullscreen().is_none() && !self.holds_pointer() => {}
            Key::Up | Key::Down | Key::PageUp | Key::PageDown | Key::Home | Key::End | Key::Enter
                if self.has_menu() || self.suggesting() || self.popup_rect().is_some() => {}
            _ => return false,
        }
        self.listing = false;
        self.dirty = true;
        if *key == Key::Enter {
            // A repeated Enter must not run a previously covered file action.
            self.mark_menu(None);
        }
        matches!(key, Key::Escape | Key::Enter)
    }

    fn press_key(&mut self, key: &Key, mods: Mods, again: bool, now: Instant) -> bool {
        let bare = std::mem::take(&mut self.bare);
        self.input_at.get_or_insert(now);
        if !again {
            // The release may have gone elsewhere.
            self.down.retain(|d| d.1 != *key);
        }
        if self.group_name_key(key, mods)
            || self.tab_key(key)
            || self.mark_key(key)
            || self.drag_key(key, mods, now)
            || self.download_list_key(key)
            || self.menu_key(key, mods, now)
            || self.offer_key(key, mods, again, now)
        {
            return true;
        }
        if let Some(open) = self.pane_key(key, mods, again, now) {
            return open;
        }
        // The page does not see this one, so it cannot keep the user in.
        if *key == Key::Escape && (self.is_escaping(again, now) || self.fullscreen().is_some() || self.holds_pointer()) {
            self.escaped = Some(now);
            self.escape();
            return true;
        }
        if let Some(open) = self.shortcut(key, mods, now) {
            self.leave_fullscreen();
            return open;
        }
        if !again && self.extension_key(key, bare, mods, now) {
            return true;
        }
        if *key == Key::Tab
            && mods == Mods::default()
            && self.in_field()
            && self.tab().is_some_and(Tab::crashed)
        {
            self.focus_reload();
        } else if self.finds() {
            self.find_key(key, mods, now);
        } else if self.focused {
            self.edit_key(key, mods, now);
        } else if self.asked().is_some() {
            self.dialog_key(key, mods, again);
        } else if self.dev_has_keys() {
            self.dev_key(key, mods);
        } else if self.tab().is_some_and(Tab::crashed) {
            if !again
                && mods == Mods::default()
                && (*key == Key::Enter || matches!(key, Key::Text(s) if s == " "))
            {
                self.reload(false, now);
            }
        } else if !self.vault_key(key, mods, again, now) {
            self.page_key(key, mods, now);
        }
        true
    }

    /// Escape went down, whoever keeps it: an input method may want the first one
    /// for its list. In fullscreen the user is out at once. The press and the
    /// release may still come here, and do nothing more.
    pub fn escape_seen(&mut self) {
        if self.fullscreen().is_some() {
            self.escaped = Some(Instant::now());
            self.escape();
        }
    }

    /// Out of fullscreen, and of what an input method is at.
    fn escape(&mut self) {
        self.leave_fullscreen();
        if self.composing.is_some() {
            self.uncomposed = false;
            self.send_text("", None, true, Instant::now());
        }
    }

    /// A key that is still down comes again. For pages that is no new click.
    pub fn key_again(&mut self, key: &Key, mods: Mods, now: Instant) -> bool {
        let before = self.shown().and_then(|s| s.touched);
        let open = self.press_key(key, mods, true, now);
        if let Some(s) = self.shown_mut() {
            s.touched = s.touched.and(before);
        }
        open
    }

    /// A key was released.
    pub fn key_up(&mut self, key: &Key, mods: Mods) {
        self.release(key, key, mods);
    }

    /// The same for a key that may have been another one when it was pressed, as
    /// Shift was down then.
    pub fn release(&mut self, pressed: &Key, key: &Key, mods: Mods) {
        if let Some(b) = self.pane_with_keys() {
            return b.release(pressed, key, mods);
        }
        if key.is_modifier() {
            self.drag_key(key, mods, Instant::now());
        }
        if *key == Key::Escape && self.escaped.take().is_none() && self.fullscreen().is_some() {
            // An input method has kept the press for itself.
            return self.escape();
        }
        let Some(at) = self.down.iter().position(|d| d.1 == *pressed) else { return };
        let (page, _) = self.down.swap_remove(at);
        if self
            .paste
            .as_mut()
            .is_some_and(|p| p.release(page, pressed, key, mods))
        {
            return;
        }
        if let Some(s) = self.shown().filter(|s| s.page.id == page && (s.live.listens.keys || s.heard < s.acting)) {
            s.page.send(Command::Key { key: key.clone(), mods, down: false, paste: None });
        }
    }

    /// Whether typed text goes into a field, so that an input method is of use.
    pub fn takes_text(&self) -> bool {
        if let Some(takes) = self.pane_takes_text() {
            return takes;
        }
        self.row.naming.is_some()
            || self.in_field()
            || self.vault_takes_text()
            || self.asked().is_some_and(|a| a.takes_text())
            || self.shown().is_some_and(|s| s.live.listens.editing)
    }

    /// Where the caret is in the window (CSS px), for the list of an input
    /// method. It is the pointer if nobody knows.
    pub fn caret(&self) -> Rect {
        if let Some(caret) = self.pane_caret() {
            return caret;
        }
        let over = self.shown().filter(|_| !self.in_field()).map(|s| &s.live.overlay);
        match over.and_then(|o| Some((o.caret?, o.fixed))) {
            Some((r, fixed)) => self.on_screen(r, fixed),
            None => Rect::new(self.pointer.0.max(0.0), self.pointer.1.max(0.0), 1.0, 20.0),
        }
    }

    /// An input method composes `text`, in place of what it has sent before;
    /// `caret` is a place in it in bytes. With an empty text it gives up,
    /// unless [`composed`](Self::composed) comes right after that.
    pub fn compose(&mut self, text: &str, caret: Option<usize>, now: Instant) {
        if let Some(b) = self.pane_with_keys() {
            return b.compose(text, caret, now);
        }
        self.input_at.get_or_insert(now);
        if text.is_empty() {
            // `preedit` stays, as the same text may follow for good.
            self.uncomposed = self.composing.is_some();
            return;
        }
        self.uncomposed = false;
        self.send_text(text, caret, false, now);
    }

    /// The input method is done, and this is the text.
    pub fn composed(&mut self, text: &str, now: Instant) {
        if let Some(b) = self.pane_with_keys() {
            return b.composed(text, now);
        }
        self.input_at.get_or_insert(now);
        self.uncomposed = false;
        self.send_text(text, None, true, now);
    }

    fn send_text(&mut self, text: &str, caret: Option<usize>, done: bool, now: Instant) {
        if self.row.naming.is_some() {
            if done {
                self.group_name_key(&Key::Text(text.into()), Mods::default());
            }
            return;
        }
        if !self.focused && !self.finds() && self.asked().is_some() {
            if done {
                self.dialog_text(text);
            }
            return;
        }
        if self.dev_has_keys() {
            if done {
                self.dev_text(text);
            }
            return;
        }
        if self.vault_text(text, done) {
            return;
        }
        // The end of it may come by itself, without any key.
        let before = text == self.preedit || self.composed_before.iter().any(|b| b == text);
        let acts = !text.is_empty() && !before && !self.is_escaping(true, now);
        let last = std::mem::take(&mut self.preedit);
        if done && !text.is_empty() {
            self.composed_before.clear();
        } else if !last.is_empty() && !self.composed_before.contains(&last) {
            self.composed_before.truncate(REMEMBERED - 1);
            self.composed_before.insert(0, last);
        }
        if !done {
            self.preedit.push_str(text);
        }
        if self.in_field() {
            let edit = self.find.as_mut().filter(|f| f.focused).map_or(&mut self.edit, |f| &mut f.edit);
            let old = self.composing.take().flatten().unwrap_or_else(|| edit.selection());
            let all = old == (0..edit.text().len());
            let new = edit.replace(old, text, caret);
            self.composing = (!done).then_some(Some(new));
            self.toolbar_dirty = true;
            if self.finds() {
                self.look_for();
            } else {
                self.user.pasted &= !all;
                self.suggest();
            }
            return;
        }
        let (mut text, mut caret, mut done, mut acts) = (text, caret, done, acts);
        if self.is_covered() {
            // This is not for a page that is not seen; what was begun there is given up.
            if self.composing.is_none() {
                return;
            }
            (text, caret, done, acts) = ("", None, true, false);
        }
        self.composing = (!done).then_some(None);
        if let Some(s) = self.shown_mut() {
            if acts {
                (s.touched, s.used) = (Some(now), true);
            }
            s.acting = s.page.send(Command::Compose { text: text.to_owned(), caret, done, acts });
        }
    }

    /// Keys that work everywhere. `None` if the key is none of them.
    fn shortcut(&mut self, key: &Key, mods: Mods, now: Instant) -> Option<bool> {
        if self.is_pane() {
            return None;
        }
        let count = self.tabs.len().max(1);
        // In a text field these move by words.
        let editing = self.in_field() || self.shown().is_some_and(|s| s.live.listens.editing);
        match key {
            Key::F(5) => self.reload(mods.shift || mods.ctrl, now),
            Key::F(12) => self.switch_panel(mods.shift, now),
            Key::Backspace if mods.primary() && mods.shift => self.open_clear(now),
            Key::Tab if mods.ctrl => self.cycle_visible(mods.shift, now),
            // As in Chrome. In a text field they move the caret.
            Key::Left if mods.primary() && mods.alt => self.cycle_visible(true, now),
            Key::Right if mods.primary() && mods.alt => self.cycle_visible(false, now),
            Key::Left if cfg!(target_os = "macos") && mods.primary() && !mods.shift && !editing => self.traverse(-1, now),
            Key::Right if cfg!(target_os = "macos") && mods.primary() && !mods.shift && !editing => self.traverse(1, now),
            Key::Left if mods.alt && !editing => self.traverse(-1, now),
            Key::Right if mods.alt && !editing => self.traverse(1, now),
            // Alt writes another sign on a Mac.
            Key::Text(t) if mods.primary() && mods.alt && matches!(t.to_lowercase().as_str(), "b" | "\u{222b}") => self.open_own("about:bookmarks", now),
            Key::Text(t) if mods.primary() && mods.alt && matches!(t.to_lowercase().as_str(), "l" | "\u{ac}" | "@") => self.open_files_menu(),
            Key::Text(t) if mods.primary() && mods.alt && matches!(t.to_lowercase().as_str(), "o" | "\u{f8}") => self.open_cards_menu(),
            Key::Text(t) if mods.primary() && mods.alt && matches!(t.to_lowercase().as_str(), "t" | "\u{2020}") => self.open_front_menu(),
            Key::Text(t) if mods.primary() && !mods.alt => match t.to_lowercase().as_str() {
                "a" if mods.shift => self.search_tabs(),
                "l" => self.focus_address(),
                "f" if mods.shift && cfg!(target_os = "macos") => self.toggle_toolbar(now),
                "f" => self.start_find(),
                "g" => self.find_next(mods.shift, now),
                "n" => return self.want_window(mods.shift),
                "t" if mods.shift => self.reopen_tab(now),
                "t" => self.open_tab("about:newtab", false, now),
                "," => self.open_own("about:settings", now),
                "y" if !editing => self.open_own("about:history", now),
                "b" if mods.shift => {
                    let on = self.home_store().settings.bookmark_bar;
                    self.show_marks(!on);
                }
                "o" if !editing => self.open_file(),
                "." if self.loading() => self.stop(),
                // Shift writes the other sign on some keyboards.
                "[" | "{" if mods.shift => self.cycle_visible(true, now),
                "]" | "}" if mods.shift => self.cycle_visible(false, now),
                "w" if mods.shift && self.options.windows => return Some(!self.may_close(now)),
                "w" => return Some(self.close_tab(self.active, now)),
                "r" => self.reload(mods.shift, now),
                "s" => self.save_page(now),
                "p" => self.print_page(now),
                "j" => self.toggle_list(),
                "[" => self.traverse(-1, now),
                "]" => self.traverse(1, now),
                "d" if mods.shift => self.bookmark_tabs(),
                "d" => self.bookmark_page(),
                "e" if mods.shift => self.switch_blocker(now),
                "e" => self.find_selection(),
                d if matches!(d.as_bytes(), [b'1'..=b'8']) => {
                    self.select_tab((d.as_bytes()[0] - b'1') as usize, now)
                }
                "9" => self.select_tab(count - 1, now),
                "+" | "=" => self.change_zoom(Way::Larger, now),
                "-" | "_" => self.change_zoom(Way::Smaller, now),
                "0" => self.change_zoom(Way::Usual, now),
                _ => return None,
            },
            _ => return None,
        }
        Some(true)
    }

    fn edit_key(&mut self, key: &Key, mods: Mods, now: Instant) {
        if self.suggestion_key(key, mods, now) {
            return;
        }
        match key {
            Key::Text(t) if mods.primary() && matches!(t.to_lowercase().as_str(), "c" | "x") => {
                clipboard::write(&self.copied());
                if t.eq_ignore_ascii_case("x") {
                    self.edit.insert("");
                    self.suggest();
                }
            }
            Key::Enter if mods.primary() => {
                let chosen = self
                    .user
                    .chosen()
                    .or_else(|| self.user.completed(self.edit.text()));
                if let Some(url) = chosen {
                    self.open_tab(&url, false, now);
                } else if !self.meant().starts_with("blob:") {
                    if let Some((url, guessed)) = typed(self.meant(), &self.search_url()) {
                        self.open_navigation(
                            Navigation {
                                guessed,
                                ..Navigation::to(url)
                            },
                            false,
                            now,
                        );
                    }
                }
            }
            Key::Enter => {
                if let Some(url) = self.user.completed(self.edit.text()) {
                    self.navigate(&url, now);
                } else if !self.command(now) {
                    if self.meant().starts_with("blob:") {
                        // It is the page that is there, or nothing.
                        if self.tab().is_some_and(|t| t.url() == self.meant()) {
                            self.focused = false;
                            self.reload(false, now);
                        }
                    } else if let Some((url, guessed)) = typed(self.meant(), &self.search_url()) {
                        self.go_to(Navigation { guessed, ..Navigation::to(url) }, now);
                    }
                }
            }
            Key::Escape => {
                self.focused = false;
                self.sync_address();
            }
            _ => {
                let before = self.edit.text().to_owned();
                let all = self.edit.selected() == before;
                type_into(&mut self.edit, key, mods);
                if self.edit.text() != before {
                    if mods.primary() && matches!(key, Key::Text(t) if t.eq_ignore_ascii_case("v"))
                    {
                        self.suggest_local();
                    } else {
                        self.user.pasted &= !all;
                        self.suggest();
                    }
                    if matches!(key, Key::Text(_)) {
                        self.complete_host();
                    }
                }
            }
        }
        self.toolbar_dirty = true;
    }

    fn page_key(&mut self, key: &Key, mods: Mods, now: Instant) {
        if *key == Key::Escape && self.loading() {
            return self.stop();
        }
        if self.is_covered() {
            return;
        }
        let Some(s) = self.shown_mut() else { return };
        if let Some(p) = &s.live.popup {
            let page = p.options.len().min(10) as isize;
            match key {
                Key::Up => self.mark(-1),
                Key::Down => self.mark(1),
                Key::PageUp => self.mark(-page),
                Key::PageDown => self.mark(page),
                Key::Home => self.mark(-isize::MAX),
                Key::End => self.mark(isize::MAX),
                Key::Enter => {
                    let at = s.live.marked.0;
                    self.touch(now);
                    self.choose(Some(at));
                }
                Key::Escape | Key::Tab => self.choose(None),
                _ => {}
            }
            return;
        }
        if key.is_modifier() && !s.live.listens.keys {
            return;
        }
        let pastes = mods.primary() && !mods.alt && matches!(key, Key::Text(t) if t.eq_ignore_ascii_case("v"));
        let board = pastes.then(|| self.options.pasteboard.clone());
        let Some(s) = self.shown_mut() else { return };
        // Scrolling does not wait for a page that has no use for keys.
        // Whether it has a use for those of `accesskey` only it knows.
        let named = mods.ctrl && mods.alt && matches!(key, Key::Text(_));
        if !s.live.listens.keys && s.heard >= s.acting && *key != Key::Tab && !named {
            return self.scroll_key(key, mods, now);
        }
        // A single key and snapshot, also for pages with just a paste listener.
        let press = (s.page.id, key.clone());
        if let Some(board) = board {
            let item = clipboard::snapshot(board.as_ref(), mods);
            if !mods.shift
                && (item.png.is_some()
                    || item.tiff.is_some()
                    || !item.paths.is_empty()
                    || item.html.is_some())
            {
                if !self.start_paste(press.0, item, key.clone(), mods) {
                    return;
                }
            } else {
                s.acting = s.page.send(clipboard::prepare(item, key.clone(), mods));
            }
        } else {
            s.acting = s.page.send(Command::Key {
                key: key.clone(),
                mods,
                down: true,
                paste: None,
            });
        }
        if !self.down.contains(&press) {
            self.down.truncate(REMEMBERED - 1);
            self.down.insert(0, press);
        }
        match key {
            Key::Escape => self.act(now),
            _ if key.is_modifier() => {}
            _ => self.touch(now),
        }
    }

    /// Keys that scroll.
    fn scroll_key(&mut self, key: &Key, mods: Mods, now: Instant) {
        let line = LINE / self.enlarged();
        let Some(s) = self.shown_mut() else { return };
        s.target = None;
        // Keep some of the old view in sight.
        let page = (s.info.viewport.height * 0.875).max(line);
        let x = s.scroll.offset().0;
        let sideways = matches!(key, Key::Left | Key::Right);
        match key {
            Key::Text(t) if t == " " => {
                s.scroll
                    .ease_by(0.0, if mods.shift { -page } else { page }, now)
            }
            Key::PageDown => s.scroll.ease_by(0.0, page, now),
            Key::PageUp => s.scroll.ease_by(0.0, -page, now),
            Key::Home => s.scroll.ease_to(x, 0.0, now),
            Key::End => s.scroll.ease_to(x, s.scroll.limits().1, now),
            Key::Up if mods.primary() => s.scroll.ease_to(x, 0.0, now),
            Key::Down if mods.primary() => s.scroll.ease_to(x, s.scroll.limits().1, now),
            Key::Up => s.scroll.ease_by(0.0, -line, now),
            Key::Down => s.scroll.ease_by(0.0, line, now),
            Key::Left => s.scroll.ease_by(-line, 0.0, now),
            Key::Right => s.scroll.ease_by(line, 0.0, now),
            _ => return,
        }
        self.show_bars((sideways, !sideways), now);
    }

    /// Asks where the first link is whose text or address contains `text`;
    /// [`take_found_link`](Self::take_found_link) has the answer later.
    pub fn find_link(&mut self, text: &str) {
        self.found_link = None;
        if let Some(s) = self.shown() {
            s.page.find_link(text);
        }
    }

    /// Runs a script in the page; [`take_evaluated`](Self::take_evaluated)
    /// has the result later.
    pub fn eval(&mut self, source: &str) {
        self.evaluated = None;
        if let Some(s) = self.shown() {
            s.page.send(Command::Eval(source.to_owned()));
        } else if self.shared.page_processes {
            // The first rows may still be on their way. Queue once on this
            // navigation's mailbox so a replacement page cannot inherit it.
            if let Some(loading) = self.tab().and_then(|t| t.loading.as_ref()) {
                loading.page.send(Command::Eval(source.to_owned()));
            }
        }
    }

    /// The result of [`eval`](Self::eval), once it is there.
    pub fn take_evaluated(&mut self) -> Option<Result<String, String>> {
        self.evaluated.take()
    }

    /// Asks whether the visible text of the page contains `text`;
    /// [`take_contains`](Self::take_contains) has the answer later.
    pub fn ask_contains(&mut self, text: &str) {
        self.contains = None;
        if let Some(s) = self.shown() {
            s.page.send(Command::Contains(text.to_owned()));
        }
    }

    /// The answer to [`ask_contains`](Self::ask_contains), once it is there.
    pub fn take_contains(&mut self) -> Option<bool> {
        self.contains.take()
    }

    /// The answer to [`find_link`](Self::find_link) in page coordinates, once it is there.
    pub fn take_found_link(&mut self) -> Option<Option<Rect>> {
        self.found_link.take()
    }

    // ----- drawing -----

    /// Composes the window contents. `pixels` has the size of the window.
    pub fn draw(&mut self, pixels: &mut [u32], now: Instant) {
        self.draw_on(pixels, self.size.0 as usize, 0, now);
    }

    /// The same for pixels that still show what the window looked like `age`
    /// frames ago, with `stride` of them from one row to the next: only what
    /// looks different since is drawn. 0 if nobody knows what they show.
    /// Returns whether the window looks different from the last frame.
    pub fn draw_on(&mut self, pixels: &mut [u32], stride: usize, age: usize, now: Instant) -> bool {
        self.draw_frame(now, true, || Ok::<_, ()>((pixels, stride, age))) == Ok(true)
    }

    /// Draws a frame if the window looks different from the last one, and
    /// returns whether it does. Only then `canvas` is asked for the pixels, the
    /// stride and the age, as in [`draw_on`](Self::draw_on), and only then the
    /// frame counts for the age of others.
    pub fn draw_if_new<'p, E>(&mut self, now: Instant, canvas: impl FnOnce() -> Result<(&'p mut [u32], usize, usize), E>) -> Result<bool, E> {
        self.draw_frame(now, false, canvas)
    }

    fn draw_frame<'p, E>(&mut self, now: Instant, always: bool, canvas: impl FnOnce() -> Result<(&'p mut [u32], usize, usize), E>) -> Result<bool, E> {
        let (w, h) = self.size;
        self.ticked = None;
        let above = self.prepare(now);
        self.dirty = false;
        let area = self.page_area();
        let shown = self.tabs.get(self.active).and_then(|t| t.shown.as_ref()).filter(|_| self.showing == Showing::Page);
        let seen = shown.map(|s| Seen::new(&mut self.tiles, &s.info, view_of(&s.info, s.scroll.offset(), area)));
        self.prepare_lens(self.pulled_area(), seen.as_ref());
        // What there is to draw is asked first, by the same code that draws it.
        let (w, h) = (w as i32, h as i32);
        let mut marks = Vec::with_capacity(self.drawn.marks.len());
        self.gaps = self.paint(&mut Frame::marking(&mut marks, w, h), seen.as_ref(), &above, now);
        // Something has come near, or has become much larger.
        let blurred = self.shown().zip(seen.as_ref()).is_some_and(|(s, seen)| self.tiles.moving.is_blurred(&seen.moving, &sight_of(&s.info, seen.view)));
        let whole = PxRect::new(0, 0, w, h);
        let differs = self.drawn.add(whole, marks, always);
        if differs || always {
            let room = |c: &(&mut [u32], usize, usize)| c.1 >= w as usize && c.0.len() >= c.1 * h as usize;
            match canvas() {
                Ok(c) if room(&c) => {
                    let (pixels, stride, age) = c;
                    for part in self.drawn.since(age).unwrap_or_else(|| vec![whole]) {
                        self.paint(&mut Frame::part(pixels, stride, part), seen.as_ref(), &above, now);
                    }
                }
                // Nobody has seen this frame, so the next one is different.
                Ok(_) => self.drawn = Drawn::default(),
                Err(e) => {
                    self.drawn = Drawn::default();
                    return Err(e);
                }
            }
        }
        if blurred {
            self.refresh_tiles();
        }
        Ok(differs)
    }

    /// The same for a page that is magnified.
    fn prepare_lens(&mut self, area: PxRect, seen: Option<&Seen>) {
        let Some((s, seen)) = self.tabs.get_mut(self.active).and_then(|t| t.shown.as_mut()).zip(seen) else { return };
        let place = lens::Place::of(s, area, seen.view);
        if let Some(lens) = &mut s.lens {
            lens.prepare(&place, &self.tiles, &s.info, seen);
        }
    }

    /// Brings up to date what is drawn in one piece, and returns those pieces
    /// that lie above the page.
    fn prepare(&mut self, now: Instant) -> Vec<Above> {
        let w = self.size.0;
        self.draw_panes(now);
        if std::mem::take(&mut self.toolbar_dirty) && !self.is_pane() {
            // A tab behind that waits for an answer says so.
            let strip = self.visible_strip();
            let history = self.tab().map(|t| (t.history.position(), &t.history));
            let can = |d| history.is_some_and(|(at, h)| h.offset(at, d).is_some());
            let (back, forward) = (can(-1), can(1));
            let full = self.fullscreen().cloned();
            let asks = self.question_state();
            let extensions = self.buttons_state();
            let state = ui::State {
                ends: self.ends,
                tabs: &strip.titles,
                decorations: &strip.decorations,
                pinned: self.tab_row().pinned,
                sounds: &strip.sounds,
                icons: &strip.icons,
                active: strip.active,
                back,
                forward,
                loading: self.loading(),
                edit: &self.edit,
                focused: self.focused,
                find: self.find.as_ref().map(|f| ui::FindState { edit: &f.edit, focused: f.focused, found: f.found }),
                hover: self.strip_hover(),
                downloads: !self.downloads.is_empty(),
                media: self.staged.visible,
                extensions: &extensions,
                full: full.as_ref(),
                translation: self.translation_label(),
                zoom: self.zoom_notice(),
                private: self.is_private(),
                refused: self.refused,
                asks: asks.as_ref(),
                star: self.star(),
                marks: self.marks.on.then_some(&self.marks.shown[..]),
            };
            self.toolbar.draw(&state, w, self.scale);
        }
        let area = self.page_area();
        let scale = self.scale;
        let mut above = Vec::new();
        self.showing = Showing::Page;
        if let Some(t) = self.tabs.get_mut(self.active) {
            let view = t.shown.as_ref().map(|s| view_of(&s.info, s.scroll.offset(), area));
            let whole = t.shown.as_ref().zip(view).is_some_and(|(s, v)| self.tiles.complete(&s.info, v));
            // The picture is of use until the page is painted or was scrolled.
            let same = |p: &Picture| !whole && view.is_none_or(|v| p.scroll == (v.x, v.y));
            t.picture = t.picture.take().filter(same);
            if t.picture.as_ref().is_some_and(|p| p.can_draw(area)) {
                self.showing = Showing::Picture;
            } else if t.shown.is_none() {
                self.showing = Showing::Nothing;
                if t.waits() && !t.stopped {
                    let (pixels, size) = self.toolbar.panel(&[t.note().into()], self.scale);
                    let at = |room: i32, of: u32| (room - of as i32) / 2;
                    above.push(Above::new((area.x + at(area.w, size.0), area.y + at(area.h, size.1)), pixels, size.0));
                }
            }
        }
        if let Some(notice) = self.crash_notice() {
            above.push(notice.draw(&self.toolbar, scale, !self.in_field()));
        }
        if let (Some((r, rows)), Some(s)) = (self.popup_rect(), self.shown()) {
            if let Some(p) = &s.live.popup {
                let (pixels, size) = self.toolbar.list(&p.options, s.live.marked, rows, r.width, self.scale);
                self.popup_clip.record(&pixels, size, scale);
                self.raise(&mut above, [Above::new(self.picture_origin(r.x, r.y), pixels, size.0)]);
            }
        }
        above.extend(self.vault_picture());
        self.raise(&mut above, self.offer_picture());
        self.raise(&mut above, self.card_pictures());
        above.extend(self.dialog_picture());
        above.extend(self.question_picture());
        above.extend(self.capture_picture());
        let menu = self.menu_picture();
        self.raise(&mut above, menu);
        let suggestions = self.suggestions();
        self.raise(&mut above, suggestions);
        above.extend(self.drag_picture());
        above.extend(self.tab_picture());
        if let Some(origin) = self.download_origin() {
            let german = self.home_store().german;
            let (pixels, size) = self
                .toolbar
                .downloads(&self.downloads.panel().1, german, self.scale);
            self.download_clip.record(&pixels, size, scale);
            self.raise(&mut above, [Above::new(origin, pixels, size.0)]);
        }
        above.extend(self.notice_picture(area));
        let is_old = |p: &Panel| now.saturating_duration_since(p.drawn) > Duration::from_millis(250);
        if self.panel_on && self.panel.as_ref().is_none_or(is_old) {
            let (pixels, size) = self.toolbar.panel(&self.panel_lines(), self.scale);
            let gap = (12.0 * self.scale) as i32;
            let picture = Above::new((area.w - size.0 as i32 - gap, area.y + gap), pixels, size.0);
            self.panel = Some(Panel { picture, drawn: now });
        }
        above
    }

    /// Draws a frame, or a part of it. Does the same each time with the same
    /// arguments, which nothing may be asked beside that other threads change.
    fn paint(&mut self, f: &mut Frame, seen: Option<&Seen>, above: &[Above], now: Instant) -> Gaps {
        let area = self.page_area();
        let bounds = f.bounds();
        let blank = colors::pixel(self.toolbar.colors.blank);
        let mut gaps = Gaps::default();
        // The user may have pulled the page away.
        let at = self.pulled_area();
        let covered = self.draw_below(f, self.shown().map_or(blank, |s| s.info.background));
        match self.tabs.get(self.active) {
            _ if covered => gaps.missing = 1,
            Some(t) if self.showing == Showing::Picture => {
                if !t.picture.as_ref().is_some_and(|p| p.draw(f, at)) {
                    f.fill(at, bounds, blank);
                }
                gaps.missing = 1;
            }
            Some(Tab { shown: Some(s), .. }) => {
                let place = lens::Place::of(s, at, view_of(&s.info, s.scroll.offset(), at));
                gaps = seen.map_or(gaps, |seen| match &s.lens {
                    Some(lens) => lens.compose(f, &place, &self.tiles, &s.info, seen),
                    None => compose(f, at, &self.tiles, &s.info, seen),
                });
                let caret = self.blink.shows(&s.live.overlay, now);
                // Where the page would be if all of its window were seen.
                let (window, scroll, scale) = (place.window(), place.scroll(), place.density(zoom::density(s)));
                overlay_rects(window, scroll, &s.live.overlay, scale, caret, ring_on(s), |r, c| f.blend_rect(r, at, c));
                spelling::lines(&self.spelling, s, window, scroll, scale, |r, c| f.blend_rect(r, at, c));
                self.bars_at = draw_bars(&mut self.bars, s, now, window, scroll, scale, |r, c| f.blend_rect(r, at, c));
            }
            _ => f.fill(at, bounds, blank),
        }
        if self.panes.is_hidden() {
            // Only the page is wanted.
            return gaps;
        }
        self.draw_beside(f);
        self.paint_panes(f);
        for a in above {
            a.draw(f, self.below_bars());
        }
        if self.is_pane() {
            return gaps;
        }
        if !self.toolbar_hidden {
            f.copy(0, 0, self.toolbar.pixels(), bounds);
        }
        if let Some(l) = self.tab().and_then(|t| t.loading.as_ref()) {
            // The loader reports no progress, so the bar shows time: it nears
            // its end but only reaches it when the page is there.
            let t = now.saturating_duration_since(l.started).as_secs_f32();
            let part = if l.loaded {
                0.9
            } else {
                0.05 + 0.75 * (1.0 - (-t / 1.5).exp())
            };
            let height = (2.0 * self.scale).round() as i32;
            let bar = PxRect::new(0, area.y - height, (self.size.0 as f32 * part) as i32, height);
            f.fill(bar, bounds, colors::pixel(self.toolbar.colors.accent));
        }
        if let Some(p) = self.panel.as_ref().filter(|_| self.panel_on) {
            p.picture.draw(f, area);
        }
        gaps
    }

    /// Like [`draw`](Self::draw), on the GPU. What is on screen for a moment
    /// only, such as an open list, is composed as before and uploaded.
    /// Returns whether a frame was presented.
    #[cfg(feature = "gpu")]
    pub fn draw_gpu(&mut self, gpu: &mut crate::gpu::Gpu, now: Instant) -> Result<bool, String> {
        self.packs = true;
        self.ticked = None;
        let area = self.page_area();
        let (w, h) = self.size;
        gpu.resize(w, h);
        let plain = !self.toolbar_hidden
            && !self.panel_on
            && !self.listing
            && self.asked().is_none()
            && self.popup_rect().is_none()
            && !self.has_menu()
            && !self.dragging.is_going()
            && !self.row.is_out()
            && self.address_editor.is_none()
            && !self.passwords.is_drawn()
            && !self.toolbar_dirty
            && gpu.has_toolbar()
            && !self.loading()
            && !self.is_pulled()
            && self.panes.is_plain()
            && self.cards.is_empty()
            && self.tab().is_some_and(|t| {
                let whole = |s: &Shown| self.tiles.complete(&s.info, view_of(&s.info, s.scroll.offset(), area));
                // Those that move are drawn in memory so far, and what is magnified.
                let moves = t.shown.as_ref().is_some_and(|s| !s.info.scene.moving().is_empty() || s.lens.is_some());
                t.shown.is_some() && !moves && (t.picture.is_none() || t.shown.as_ref().is_some_and(whole))
            });
        if !plain {
            let mut pixels = vec![0; w as usize * h as usize];
            self.draw(&mut pixels, now);
            gpu.window(&pixels, (w, h));
            let (toolbar, size) = (self.toolbar.pixels(), self.toolbar.size());
            if !self.toolbar_hidden {
                gpu.toolbar(Some(toolbar.pixels), size);
            }
            return gpu.present();
        }
        self.dirty = false;
        self.gaps = Gaps::default();
        self.showing = Showing::Page;
        let bar = self.toolbar.size();
        if let Some(t) = self.tabs.get_mut(self.active) {
            t.picture = None;
        }
        let Some(s) = self.tabs.get(self.active).and_then(|t| t.shown.as_ref()) else { return Ok(false) };
        let view = view_of(&s.info, s.scroll.offset(), area);
        let (scale, mut gaps) = (zoom::density(s), Gaps::default());
        gpu.rect(area, s.info.background);
        for spot in s.info.scene.spots(&visible(view, s.info.content_px)) {
            let (x, y) = (area.x + (spot.col * TILE) as i32 - view.x, area.y + (spot.row * TILE) as i32 - view.y);
            let get = |k: Option<TileKey>| k.and_then(|k| Some((k, self.tiles.cache.get(&k)?)));
            let newest = get(spot.key);
            gaps.stale += usize::from(newest.is_none() || !spot.fresh);
            match newest.or_else(|| get(spot.before)) {
                Some((key, tile)) => gpu.tile(key, tile, x, y),
                None => gaps.missing += 1,
            }
        }
        for (rect, key, before) in s.info.scene.layers().unwrap_or_default() {
            let get = |k: TileKey| self.tiles.layers.get(&k).map(|t| (k, t));
            gaps.stale += usize::from(before.is_some() && !self.tiles.layers.contains_key(&key));
            match get(key).or_else(|| get(before?)) {
                Some((key, tile)) => gpu.tile(key, tile, area.x + rect.x, area.y + rect.y),
                None => gaps.missing += 1,
            }
        }
        let caret = self.blink.shows(&s.live.overlay, now);
        overlay_rects(area, (view.x, view.y), &s.live.overlay, scale, caret, ring_on(s), |r, color| gpu.rect(r, color));
        spelling::lines(&self.spelling, s, area, (view.x, view.y), scale, |r, color| gpu.rect(r, color));
        let mut bars = std::mem::take(&mut self.bars);
        let next = draw_bars(&mut bars, s, now, area, (view.x, view.y), scale, |r, color| gpu.rect(r, color));
        (self.bars, self.bars_at) = (bars, next);
        gpu.toolbar(None, bar);
        self.gaps = gaps;
        gpu.present()
    }

    /// Records the times of the frame that [`draw`](Self::draw) composed.
    pub fn frame_done(&mut self, started: Instant, presented: Instant, period: Duration) {
        self.house.is_seen();
        // The window can have the next size by now.
        let shown = self.shown().map(|s| s.info.viewport);
        if let Some(i) = self.resized.1.iter().rposition(|r| Some(r.0) == shown) {
            let at = self.resized.1.drain(..=i).next_back().map(|r| r.1);
            if let Some(at) = at.filter(|_| self.resizes.len() < 1000) {
                self.resizes.push(presented.saturating_duration_since(at).as_secs_f32() * 1000.0);
            }
        }
        let viewport = self.viewport();
        let settled = self.gaps == Gaps::default() && self.shown().is_some_and(|s| s.info.viewport == viewport);
        if let Some(at) = self.settling.take_if(|_| settled) {
            if self.settles.len() < 1000 {
                self.settles.push(presented.saturating_duration_since(at).as_secs_f32() * 1000.0);
            }
        }
        if let Some(e) = &mut self.entered {
            let after = presented.saturating_duration_since(e.at);
            let page = self.showing == Showing::Page && self.gaps == Gaps::default();
            if page || self.showing == Showing::Picture {
                e.first.get_or_insert(after);
            }
            if let (true, Some(first)) = (page, e.first) {
                self.returns.push(Return { from: e.from, first, live: after });
                self.entered = None;
            }
        }
        if !self.moving() && !self.resizing(started) {
            // The time to the layout for the final size is not one between
            // frames of a movement.
            self.stats.rest_after(RESIZING);
        }
        let sample = FrameSample {
            started,
            presented,
            missing_tiles: self.gaps.missing,
            stale_tiles: self.gaps.stale,
            moving: self.moving() || self.resizing(started),
            input: self.input_at.take(),
        };
        if std::mem::take(&mut self.updated) {
            if let Some(at) = self.acted_at.take() {
                if self.updates.len() >= 1000 {
                    self.updates.pop_front();
                }
                self.updates.push_back((presented - at).as_secs_f32() * 1000.0);
            }
        }
        self.stats.record(sample, period);
    }

    fn panel_lines(&self) -> Vec<String> {
        if let Some(lines) = self.dev_lines() {
            return lines;
        }
        let mb = |b: usize| b as f64 / f64::from(1 << 20);
        let memory = lean_sys::memory();
        let footprint = memory.footprint_bytes.unwrap_or(memory.resident_bytes) as usize;
        let mut out = vec![
            format!(
                "{} fps, {:.1} ms per frame",
                self.stats.fps(),
                self.stats.last_work()
            ),
            format!("process {:.1} MB", mb(footprint)),
            format!(
                "tiles {:.1} of {:.1} MB ({})",
                mb(self.tiles.bytes()),
                mb(self.tiles.cache.budget()),
                self.tiles.cache.len()
            ),
            format!("{} raster threads, {:.1} MB of images", self.raster_usage().0, mb(self.raster_usage().1)),
            format!("HTTP cache {:.1} MB", mb(self.shared.client.memory_usage())),
        ];
        if let (count @ 1.., bytes) = self.page_processes() {
            out.push(format!("{count} page processes {:.1} MB", mb(bytes)));
        }
        for (i, t) in self.tab_memory().into_iter().enumerate() {
            let title: String = t.title.chars().take(28).collect();
            let mark = if i == self.active { "*" } else { " " };
            out.push(format!(
                "{mark}{} {title}: {:.1} MB, {}",
                i + 1,
                mb(t.page.total() + t.tiles),
                t.state.name()
            ));
        }
        out
    }
}

/// What a scene shows in a view. The page changes scenes at any time, so all of
/// one frame goes by the same.
struct Seen {
    view: PxRect,
    spots: Vec<Spot>,
    layers: Option<Vec<(PxRect, TileKey, Option<TileKey>)>>,
    moving: Vec<MovingLayer>,
}

impl Seen {
    fn new(tiles: &mut Tiles, info: &LayoutInfo, view: PxRect) -> Seen {
        let spots = info.scene.spots(&visible(view, info.content_px));
        for key in spots.iter().flat_map(|s| [s.key, s.before]).flatten() {
            tiles.cache.unpack(&key);
        }
        Seen { view, spots, layers: info.scene.layers(), moving: moving_in(info, view) }
    }
}

/// Draws what is painted of a page.
fn compose(f: &mut Frame, area: PxRect, tiles: &Tiles, info: &LayoutInfo, seen: &Seen) -> Gaps {
    let Tiles { cache, layers, moving, .. } = tiles;
    let view = seen.view;
    let mut gaps = compose_page(f, area, cache, &seen.spots, info.content_px, (view.x, view.y), info.background);
    let sight = Sight { area, ..sight_of(info, view) };
    moving.draw(f, seen.moving.iter().filter(|l| !l.fixed), &sight, |k| layers.get(k), &mut gaps);
    let Some(all) = &seen.layers else {
        gaps.missing += 1;
        return gaps;
    };
    for (rect, key, before) in all {
        gaps.stale += usize::from(before.is_some() && !layers.contains_key(key));
        match layers.get(key).or_else(|| layers.get(before.as_ref()?)) {
            Some(tile) => compose_layer(f, area, *rect, tile),
            None => gaps.missing += 1,
        }
    }
    moving.draw(f, seen.moving.iter().filter(|l| l.fixed), &sight, |k| layers.get(k), &mut gaps);
    gaps
}

/// How much it helps, and how little it hurts, to have a tab give up its memory.
fn weight(bytes: u64, idle: Option<Duration>) -> u128 {
    // Small tabs go by age alone.
    u128::from(bytes.max(8 << 20)) * idle.unwrap_or(Duration::MAX).as_millis().min(1 << 60).max(1)
}

/// Asks the page of a tab whether it can be dropped. Its answer does that.
fn discard(t: &mut Tab, now: Instant) {
    t.held = Some(now + HELD);
    if let Some(s) = t.shown.as_ref().filter(|s| !s.posted) {
        t.parting = Some(s.page.part());
    }
}

/// What a key does in a field of the browser, besides Enter and Escape.
fn type_into(edit: &mut LineEdit, key: &Key, mods: Mods) {
    let word = mods.word();
    let line = cfg!(target_os = "macos") && mods.meta;
    let motion = |line_to, word_to, one| if line { line_to } else if word { word_to } else { one };
    let left = motion(Motion::Start, Motion::WordLeft, Motion::Left);
    let right = motion(Motion::End, Motion::WordRight, Motion::Right);
    match key {
        Key::Text(t) if mods.primary() => match t.to_lowercase().as_str() {
            "a" => edit.select_all(),
            "c" => clipboard::write(edit.selected()),
            "x" => {
                clipboard::write(edit.selected());
                edit.insert("");
            }
            "v" => edit.insert(&clipboard::read()),
            _ => {}
        },
        Key::Text(t) if !mods.ctrl => edit.insert(t),
        Key::Backspace => edit.delete(left),
        Key::Delete => edit.delete(right),
        Key::Left => edit.move_caret(left, mods.shift),
        Key::Right => edit.move_caret(right, mods.shift),
        Key::Home | Key::Up => edit.move_caret(Motion::Start, mods.shift),
        Key::End | Key::Down => edit.move_caret(Motion::End, mods.shift),
        _ => {}
    }
}

/// The rectangles of an overlay in premultiplied colours, with the caret if that is seen just
/// now.
fn overlay_rects(area: PxRect, scroll: (i32, i32), o: &Overlay, scale: f32, caret: bool, ring: u32, mut rect: impl FnMut(PxRect, u32)) {
    let (dx, dy) = if o.fixed { (0, 0) } else { scroll };
    let px = |r: &Rect| {
        let edge = |v: f32| (v * scale).clamp(-1e8, 1e8).round() as i32;
        let (x, y) = (edge(r.x), edge(r.y));
        PxRect::new(area.x + x - dx, area.y + y - dy, edge(r.right()) - x, edge(r.bottom()) - y)
    };
    for (rects, color) in [(&o.found, 0x7066_5200), (&o.found_now, 0x9090_4400)] {
        for r in rects {
            // They do not follow a box that stays where it is.
            let moved = if o.fixed { Rect::new(r.x - scroll.0 as f32 / scale, r.y - scroll.1 as f32 / scale, r.width, r.height) } else { *r };
            rect(px(&moved), color);
        }
    }
    for r in &o.selection {
        rect(px(r), 0x5a09_2951);
    }
    if let Some(c) = o.caret.as_ref().filter(|_| caret) {
        let mut r = px(c);
        r.w = (scale.round() as i32).max(1);
        let [red, green, blue, alpha] = o.caret_ink;
        let mul = |v: u8| ((u16::from(v) * u16::from(alpha) + 127) / 255) as u8;
        rect(r, u32::from_be_bytes([alpha, mul(red), mul(green), mul(blue)]));
    }
    let [red, green, blue] = o.ink;
    for r in &o.composed {
        rect(px(r), u32::from_be_bytes([255, red, green, blue]));
    }
    if let Some(r) = &o.ring {
        let (r, t) = (px(r), (2.0 * scale).round() as i32);
        let (w, h) = (r.w + 2 * t, r.h + 2 * t);
        for side in [
            PxRect::new(r.x - t, r.y - t, w, t),
            PxRect::new(r.x - t, r.y + r.h, w, t),
            PxRect::new(r.x - t, r.y, t, h - 2 * t),
            PxRect::new(r.x + r.w, r.y, t, h - 2 * t),
        ] {
            rect(side, ring);
        }
    }
}

/// The colour of the ring around what has the keyboard in a page. It goes by the page, which may
/// be light in a dark system.
fn ring_on(s: &Shown) -> u32 {
    colors::pixel(colors::of(colors::is_dark(s.info.background)).accent)
}

/// The rectangles of a scrollbar in premultiplied colours: rows at the round
/// ends, whose first and last pixel cover less, and one between them. The
/// places of `bar` are relative to `origin`.
pub(crate) fn bar_rects(bar: &Bar, now: Instant, origin: (i32, i32), scale: f32, mut rect: impl FnMut(PxRect, u32)) {
    let Some(thumb) = bar.shape.thumb() else { return };
    let px = |v: f32| (v * scale).clamp(-1e8, 1e8).round() as i32;
    let (left, top) = (px(bar.clip.x), px(bar.clip.y));
    let (right, bottom) = (px(bar.clip.right()), px(bar.clip.bottom()));
    let ink = colors::of(bar.shape.dark).bar;
    let mut pill = |r: &Rect, [red, green, blue, alpha]: [u8; 4]| {
        let alpha = f32::from(alpha) * bar.opacity(now);
        let (x0, y0, x1, y1) = (px(r.x), px(r.y), px(r.right()), px(r.bottom()));
        let mut fill = |x0: i32, y0: i32, x1: i32, y1: i32, part: f32| {
            let (x0, y0, x1, y1) = (x0.max(left), y0.max(top), x1.min(right), y1.min(bottom));
            let a = (alpha * part).round();
            if x1 > x0 && y1 > y0 && a >= 1.0 {
                let c = |v| (f32::from(v) * a / 255.0).round() as u8;
                rect(
                    PxRect::new(origin.0 + x0, origin.1 + y0, x1 - x0, y1 - y0),
                    u32::from_be_bytes([a as u8, c(red), c(green), c(blue)]),
                );
            }
        };
        let radius = (x1 - x0).min(y1 - y0) / 2;
        for i in 0..radius {
            let up = radius as f32 - i as f32 - 0.5;
            let inset = radius as f32 - ((radius as f32).powi(2) - up * up).max(0.0).sqrt();
            let whole = inset.ceil() as i32;
            for y in [y0 + i, y1 - 1 - i] {
                let part = whole as f32 - inset;
                fill(x0 + whole - 1, y, x0 + whole, y + 1, part);
                fill(x0 + whole, y, x1 - whole, y + 1, 1.0);
                fill(x1 - whole, y, x1 - whole + 1, y + 1, part);
            }
        }
        fill(x0, y0 + radius, x1, y1 - radius, 1.0);
    };
    if let Some([front, back]) = bar.style.colors {
        pill(&bar.shape.track(), back.to_be_bytes());
        pill(&thumb, front.to_be_bytes());
    } else {
        if bar.shape.wide {
            pill(&bar.shape.track(), [ink, ink, ink, 28]);
        }
        pill(
            &thumb,
            [ink, ink, ink, if bar.shape.wide { 150 } else { 112 }],
        );
    }
}

/// Draws the scrollbars of the page and those inside it. Returns when they look
/// different next.
fn draw_bars(
    bars: &mut Bars<()>,
    s: &Shown,
    now: Instant,
    area: PxRect,
    scroll: (i32, i32),
    scale: f32,
    mut rect: impl FnMut(PxRect, u32),
) -> Option<Instant> {
    // Controls of players, below the scrollbars.
    for player in &s.live.overlay.players {
        let (x, y) = if player.fixed { (area.x, area.y) } else { (area.x - scroll.0, area.y - scroll.1) };
        let px = |v: f32| (v * scale).round() as i32;
        player.draw(|r, color| {
            let (left, top) = (px(r.x), px(r.y));
            let (width, height) = (px(r.x + r.width) - left, px(r.y + r.height) - top);
            rect(PxRect::new(x.saturating_add(left), y.saturating_add(top), width, height), color);
        });
    }
    let own = bars.all(now, |()| own_bars(s)).into_iter().map(|b| Bar { fixed: true, ..b.1 });
    let mut next: Option<Instant> = None;
    for bar in s.live.overlay.bars.iter().copied().chain(own) {
        let origin = if bar.fixed { (area.x, area.y) } else { (area.x - scroll.0, area.y - scroll.1) };
        bar_rects(&bar, now, origin, scale, &mut rect);
        next = [next, bar.changes_at(now)].into_iter().flatten().min();
    }
    next
}

/// The same if the page has its own: magnified, their place would be anywhere.
fn own_bars(s: &Shown) -> Option<Scrolled> {
    s.lens.is_none().then(|| scrolled(s))
}

/// What the scrollbars of the page need to know, relative to its area.
fn scrolled(s: &Shown) -> Scrolled {
    let (v, (x, y)) = (s.info.viewport, s.scroll.limits());
    Scrolled {
        area: Rect::new(0.0, 0.0, v.width, v.height),
        content: (v.width + x, v.height + y),
        offset: s.scroll.offset(),
        ways: (x > 0.5, y > 0.5),
        style: s.info.bars,
        dark: colors::is_dark(s.info.background),
    }
}

#[cfg(test)]
mod tests {
    use lean_paint::Scrollbar;

    use super::*;

    #[test]
    fn bars_have_round_ends_and_stay_inside() {
        let now = Instant::now();
        let shape = Scrollbar::new(Rect::new(0.0, 0.0, 100.0, 100.0), true, 400.0, 300.0);
        let mut bar = Bar {
            style: Default::default(),
            shape,
            clip: shape.area,
            fixed: true,
            since: now,
            held: false,
        };
        let painted = |bar: &Bar, now| {
            let mut pixels = vec![0u32; 220 * 220];
            let mut f = Frame::new(&mut pixels, 220, 220);
            let all = f.bounds();
            bar_rects(bar, now, (10, 20), 2.0, |r, c| f.blend_rect(r, all, c));
            let count = pixels.iter().filter(|p| **p != 0).count();
            (count, pixels)
        };
        let (count, pixels) = painted(&bar, now);
        // 28 px and 6 px wide, and the thumb is at the end.
        let at = |x: usize, y: usize| pixels[y * 220 + x] >> 24;
        assert_eq!((at(200, 200), at(200, 214), at(200, 217), at(194, 215)), (112, 112, 0, 0));
        assert!(count > 12 * 50 && count < 12 * 56, "{count}");
        bar.style.colors = Some([0xff0000ff, 0x0000ffff]);
        let (_, colored) = painted(&bar, now);
        assert_eq!(colored[200 * 220 + 200], 0xffff0000);
        assert_eq!(colored[100 * 220 + 200], 0xff0000ff);
        bar.style.colors = None;
        bar.clip.height = 80.0;
        assert!(painted(&bar, now).0 < count);
        assert_eq!(painted(&bar, now + Duration::from_secs(2)).0, 0);
    }

    #[test]
    fn who_gives_up_memory_first() {
        let of = |mb: u64, seconds| weight(mb << 20, Some(Duration::from_secs(seconds)));
        assert!(of(1, 60) > of(7, 50) && of(7, 60) > of(1, 50));
        assert!(of(100, 60) > of(10, 300) && of(100, 60) < of(10, 3000));
        assert!(weight(0, None) > of(100, 1 << 30));
    }
}
