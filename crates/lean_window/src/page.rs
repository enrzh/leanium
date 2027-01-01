//! A page on its own thread.
//!
//! Each navigation gets a thread that owns one [`PageSession`]: it loads the
//! page, runs its scripts, hands input to it, keeps its layout up to date and
//! records display lists for the raster threads. It sleeps on a condition variable when there is nothing
//! to do and ends when its [`PageHandle`] is dropped, even in the middle of a
//! script.
//!
//! The UI thread only ever takes the mailbox lock, which is held for a few
//! instructions; it never waits for the page. A new layout replaces the one on
//! screen when its visible tiles are painted, and the page makes no further
//! layout before that. So a page that changes all the time costs as much as
//! the window can show, and tiles that look the same as before are kept.
//!
//! Between other work the page records rows a few screens ahead of the view.
//! So scrolling finds something to paint while a script runs.
//!
//! All rows of a scene are recorded for one scroll position, so that a box
//! with `position: sticky` is in one place of it. When such a box has to be
//! somewhere else after scrolling, the page sends another scene, in which only
//! the rows that the box leaves or enters are recorded again.
//!
//! Most of these boxes are not in the rows at all: if nothing is painted above
//! them, the window has a picture of each and moves it by itself.

use std::collections::VecDeque;
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use lean_mem::MemoryPressure;
use lean_net::{CancelHandle, Client};
use lean_sys::{current_job, Job};
use lean_layout::{Apart, Moving, StickyBox, View};
use lean_paint::{DeviceRect, DisplayList, RasterAssets, Rect};
use lean_shell::session::translation::Batch;
use lean_shell::session::{
    OpenerPolicy,
    Arrived, Cancel, Command, FormValue, Hold, MouseKind, Navigation, Overlay, PageSession, Reply, SessionMemory, SessionOptions, Update,
};
use lean_shell::blocker::Tally;
use lean_shell::dialogs::{Answer, Dialogs, Question};
use lean_shell::download::Offer;
use lean_shell::security::{Permission, PermissionAsk};
use lean_shell::{relieve, PageError, TabStorage, Viewport};

use crate::browser::Network;
use crate::ext::{installed, store::Extensions};
use crate::fixed;
use crate::pages;
use crate::moving;
use crate::settings::Store;
use crate::scene::{row_area, Band, Geometry, MovingLayer, Scene};
use crate::threads::{Fonts, Threads};
use crate::tiles::{Tile, TileKey, TILE};
use crate::trouble::{self, Failed, Trouble};

mod ahead;
mod flows;
mod help;
mod processes;
mod remote;
mod service;
mod sockets;
mod uploads;

pub(crate) use service::service_workers_apart;

/// Shortest time between two frames of a page.
const FRAME: Duration = Duration::from_micros(16_667);
/// A layout for another size of the window looks for something more urgent
/// after this time.
const RESIZING: Duration = Duration::from_millis(6);
/// A layout that the window has not shown after this time holds up the next
/// one no longer.
const UNSHOWN: Duration = Duration::from_millis(250);
/// Time for recording rows around the view before a new layout is sent. The
/// visible ones are recorded in any case.
const PREPARE: Duration = Duration::from_millis(4);
/// Time for recording more rows before the page looks for other work.
const SLICE: Duration = Duration::from_millis(2);
/// Most bytes for the pictures of all that moves on top of a page.
pub(crate) const PICTURES: usize = 16 << 20;
/// Views that are recorded ahead of the current one, and half as many behind:
/// at a fast 5000 px/s this lasts for half a second of script.
const AHEAD: u32 = 4;
/// A page whose next timer is at least this far away counts as quiet.
const QUIET: Duration = Duration::from_millis(50);
/// In the number of an update: it may come after the page was done with that command.
pub(crate) const LATE: u64 = 1 << 63;

/// Counting the memory of a page takes about a millisecond, so it is not done
/// more often than this,
const REPORTS: Duration = Duration::from_secs(1);
/// and only after the page had nothing to do for this time,
const CALM: Duration = Duration::from_millis(200);
/// unless the figures are this old. What gives up memory is told at once.
const STALE: Duration = Duration::from_secs(5);

/// Identifies a loaded document; unique in the process.
pub type PageId = u64;

/// Bytes a page holds.
pub type PageMemory = SessionMemory;

// The rows are recorded without the boxes that do not scroll, so nothing has to
// be moved out of the way.
const _: f32 = fixed::SHIFT;

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// What all pages share.
pub struct Shared {
    /// Also true when the first window itself is private.
    pub(crate) private: bool,
    /// Network client: connections, cookies, cache.
    pub client: Arc<Client>,
    /// Extensions: those of the ordinary windows, also in private ones.
    pub(crate) extensions: Arc<Extensions>,
    /// The threads that run pages.
    pub threads: Threads,
    /// How pages behave; the viewport is that of the window at the time.
    pub session: SessionOptions,
    /// The user wants less motion at the moment.
    pub reduces_motion: AtomicBool,
    /// The system is in dark mode at the moment.
    pub dark: AtomicBool,
    /// Tells whether this machine is in a network.
    pub network: Option<Network>,
    /// There is a way to show notifications.
    pub notifies: bool,
    /// Pages of `http` and `https` get a process of their own, see `remote`.
    pub page_processes: bool,
    /// The program for them.
    pub page_program: PageProgram,
    /// How many pages have not ended yet.
    pub pages: Arc<()>,
    /// Bookmarks and settings, for the pages that show them.
    pub(crate) store: Mutex<Store>,
    /// For private windows: what the ordinary ones have. The user finds his bookmarks, settings
    /// and passwords there; nothing goes there by itself.
    pub(crate) home: Option<Arc<Shared>>,
}

impl Shared {
    /// Where bookmarks, settings and passwords are.
    pub(crate) fn home(&self) -> &Shared {
        self.home.as_deref().unwrap_or(self)
    }
}

/// The program for pages in processes of their own, and what all of them are told.
#[derive(Clone, Debug, Default)]
pub struct PageProgram {
    pub(crate) processes: processes::Processes,
    /// Where it is, if not next to this one.
    pub path: Option<std::path::PathBuf>,
    /// The identity of the browser client, for scripts.
    pub user_agent: String,
    /// The languages that requests name, for `navigator.languages`. The browser makes the
    /// requests, so what a page process does with them changes no header.
    pub languages: Vec<String>,
    /// Pages have WebGL. One that asks for it without gets nothing.
    pub webgl: bool,
}

/// Called on another thread after it has posted events or tiles.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// A finished layout.
pub struct LayoutInfo {
    /// Its id; unique in the process.
    pub layout: u64,
    /// What it looks like. The page goes on recording into it.
    pub scene: Arc<Scene>,
    /// The viewport it was made for.
    pub viewport: Viewport,
    /// Scrollable size in CSS px.
    pub content: (f32, f32),
    /// Scrollable size in device pixels.
    pub content_px: (u32, u32),
    /// Colour behind the page as `0xffRRGGBB`.
    pub background: u32,
    /// CSS for the viewport scrollbars.
    pub bars: lean_ipc::favor::BarStyle,
    /// The URL after redirects. Scripts can have changed it since; see
    /// [`Update::SameDocument`].
    pub url: String,
    /// The title, or an empty string.
    pub title: String,
    /// Where the fragment of the URL leads.
    pub anchor: Option<f32>,
    /// Caret, selection and focus ring.
    pub overlay: Overlay,
    /// The document could not be loaded; this is the error page.
    pub failed: bool,
    /// Style and layout time.
    pub time: Duration,
}

/// Who a page is for other windows that are linked with its own.
pub enum Reach {
    /// Out of reach.
    Cut,
    /// The empty document.
    Blank,
    /// This origin has the page, with this policy.
    Origin(String, OpenerPolicy),
}

/// What a page reports.
pub enum PageEvent {
    /// Origin from the fetched response, never supplied by a page process.
    ContactOrigin(Reach),
    /// A synchronous question on the sending document's own channel.
    Contact(Instant, lean_ipc::favor::Contact, Option<Box<Navigation>>, std::sync::mpsc::SyncSender<String>),
    /// Current address and typed text for encrypted session recovery.
    Drafts(String, Vec<u8>),
    /// It is no page but a file, or nothing if that is `None`: what was there
    /// stays.
    NoPage(Option<Offer>),
    /// The document has arrived; scripts and layout follow.
    Loaded,
    /// Before [`Loaded`](Self::Loaded): where the blocker counts what it refuses on the page.
    Tally(Arc<Tally>),
    /// The same: it is the page that explains why nothing came.
    Trouble(Box<Trouble>),
    /// A layout is ready to be painted.
    Layout(Box<LayoutInfo>),
    /// Caret, selection or focus ring moved.
    Overlay(Overlay),
    /// A script waits for the user, see [`PageHandle::answer`].
    Dialog(Box<Question>),
    /// A part that [`PageHandle::want_sharp`] has asked for, or that the page cannot paint it.
    Sharp(TileKey, Option<Tile>),
    /// Something for the browser to do, and the number of the command it
    /// answers.
    Update(u64, Update),
    /// The picture for the tab, from a page in a process of its own: see
    /// [`lean_ipc::icon::Icon`]. Others send [`Update::Icon`].
    Icon(Option<Arc<[u8]>>),
    /// The process of the page has ended, and nothing more comes from it.
    Lost,
    /// Answer to [`PageHandle::find_link`].
    LinkRect(Option<Rect>),
    /// New memory figures.
    Memory(PageMemory),
    /// The page was frozen, or there was a reason not to when it was asked to.
    Frozen(bool),
    /// Request number of [`PageHandle::part`], what keeps the page from being dropped,
    /// and what the user has entered.
    Parting(u64, Option<Hold>, Vec<FormValue>),
}

/// A part of a page that is painted at another scale, for a page in a process of its own.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sharp {
    /// Names the result.
    pub key: TileKey,
    /// It is of what does not scroll.
    pub fixed: bool,
    /// Device pixels per CSS px.
    pub scale: f32,
    /// Where it is, in such pixels: on the page, or in its window if it is `fixed`.
    pub region: DeviceRect,
}

/// Receives events of all pages.
pub type Inbox = Arc<Mutex<VecDeque<(PageId, PageEvent)>>>;

enum Request {
    AgentAction(lean_shell::session::AgentAction, u32, std::sync::Weak<lean_ipc::access::Tree>, std::sync::Weak<Mutex<bool>>, std::sync::mpsc::Sender<bool>),
    ReadText((bool, std::sync::mpsc::Sender<Batch>)),
    Translate(Option<(Batch, Vec<String>)>),
    Session(Command),
    FindLink(String),
    Part,
    /// To freeze a hidden page; only if that cuts nothing short, unless forced.
    Freeze(bool),
    /// To give memory back.
    Relieve(MemoryPressure),
    /// To end the process, for tests of what happens then.
    Crash,
}

#[derive(Default)]
struct State {
    quit: bool,
    requests: VecDeque<(u64, Request)>,
    /// Number of the last request sent, and of the last one done.
    sent: u64,
    done: u64,
    /// The layout on screen, and since when.
    shown: u64,
    shown_at: Option<Instant>,
    /// The page has nothing to do for a while.
    quiet: bool,
    /// Something was sent that the page has not looked at.
    news: bool,
    /// Rows that the window needs of a layout.
    wanted: (u64, Vec<u32>),
    /// The same for parts at another scale.
    sharp: (u64, VecDeque<Sharp>),
}

#[derive(Default)]
struct Mailbox {
    contact: std::sync::OnceLock<Post>,
    service_client: std::sync::OnceLock<String>,
    state: Mutex<State>,
    wake: Condvar,
}

impl Mailbox {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The UI thread's end of a page. Dropping it ends the page: a running script
/// is stopped. A document still on its way is abandoned (its thread ends when
/// the fetch returns).
pub struct PageHandle {
    /// Identifies events of this page.
    pub id: PageId,
    mailbox: Arc<Mailbox>,
    cancel: Cancel,
    dialogs: Dialogs,
    address: Address,
}

impl Drop for PageHandle {
    fn drop(&mut self) {
        // In this order, so that it does not stop the page from saying goodbye.
        // Which it does without dialogs.
        self.dialogs.close();
        self.cancel.cancel();
        *self.mailbox.lock() = State { quit: true, ..State::default() };
        self.mailbox.wake.notify_one();
    }
}

impl PageHandle {
    pub(crate) fn service_client(&self) -> Option<&str> {
        self.mailbox.service_client.get().map(String::as_str)
    }

    /// Starts loading a page. `visible` is false for a background tab, which
    /// gives up its caches right after layout. `storage` is that of the tab.
    /// `forms` is filled in.
    #[allow(clippy::too_many_arguments)]
    pub fn load(
        shared: &Arc<Shared>,
        to: Navigation,
        storage: TabStorage,
        viewport: Viewport,
        visible: bool,
        forms: Vec<FormValue>,
        inbox: &Inbox,
        waker: &Waker,
    ) -> PageHandle {
        let id = next_id();
        let mailbox = Arc::new(Mailbox::default());
        let cancel = Cancel::default();
        let address: Address = Arc::new(Mutex::new(inbox.clone()));
        let post = Post { id, inbox: address.clone(), waker: waker.clone() };
        let (sh, mb, stop) = (shared.clone(), mailbox.clone(), cancel.clone());
        let failed = post.clone();
        let ask = post.clone();
        let dialogs = Dialogs::new(move |q| ask.send(PageEvent::Dialog(Box::new(q))));
        let theirs = dialogs.clone();
        let thread = shared.threads.run(move |fonts| {
            // Names the page if this thread crashes, or one that it starts.
            let _job = Job::begin(id);
            run(&sh, &to, storage, viewport, visible, forms, &mb, &stop, &theirs, post, fonts);
            // The engine and the document are gone now.
            lean_sys::release_free_memory();
        });
        if thread.is_err() {
            // No layout will arrive. Leave the tab usable.
            failed.send(PageEvent::Lost);
        }
        PageHandle { id, mailbox, cancel, dialogs, address }
    }

    /// Has all events of the page come to this inbox from now on, also those that wait in the
    /// last one.
    pub fn send_to(&self, inbox: &Inbox) {
        let mut address = self.address.lock().unwrap_or_else(|e| e.into_inner());
        if Arc::ptr_eq(&address, inbox) {
            return;
        }
        let mut left = address.lock().unwrap_or_else(|e| e.into_inner());
        type Events = VecDeque<(PageId, PageEvent)>;
        let (mut own, others): (Events, Events) = std::mem::take(&mut *left).into_iter().partition(|e| e.0 == self.id);
        *left = others;
        drop(left);
        inbox.lock().unwrap_or_else(|e| e.into_inner()).append(&mut own);
        *address = inbox.clone();
    }

    fn request(&self, mut request: Request) -> u64 {
        let mut s = self.mailbox.lock();
        s.news = true;
        // How far the mouse was moved adds up.
        if let Request::Session(Command::Mouse { kind: MouseKind::Push, point, mods }) = &mut request {
            if let Some((_, Request::Session(Command::Mouse { kind: MouseKind::Push, point: old, mods: with }))) = s.requests.back() {
                if with == mods {
                    *point = (point.0 + old.0, point.1 + old.1);
                    s.requests.pop_back();
                }
            }
        }
        if let Request::Session(new) = &request {
            // Only the latest of these counts, if nothing happened between.
            let moves = |c: &Command| matches!(c, Command::Mouse { kind: MouseKind::Move, .. });
            let replaces = |old: &Command| match new {
                Command::Mouse { .. } => moves(new) && moves(old),
                Command::Scroll(..) => matches!(old, Command::Scroll(..)),
                Command::Resize(_) => matches!(old, Command::Resize(_)),
                _ => false,
            };
            if s.requests.back().is_some_and(|(_, r)| matches!(r, Request::Session(c) if replaces(c))) {
                s.requests.pop_back();
            }
        }
        s.sent += 1;
        let number = s.sent;
        s.requests.push_back((number, request));
        drop(s);
        self.mailbox.wake.notify_one();
        number
    }

    /// Bound messages in flight, including those already sent to a page process.
    pub(super) fn post_window(&self, message: Command) {
        let state = self.mailbox.lock();
        if state.quit || state.sent.saturating_sub(state.done) >= 32 { return; }
        drop(state);
        self.send(message);
    }

    /// Sends a command to the page. Returns its number.
    pub fn send(&self, command: Command) -> u64 {
        self.request(Request::Session(command))
    }

    /// Answers a [`PageEvent::Dialog`]. The script goes on.
    pub fn answer(&self, number: u32, answer: Answer) {
        self.dialogs.answer(number, answer);
    }

    pub(crate) fn agent_action(&self, action: lean_shell::session::AgentAction, node: u32, tree: std::sync::Weak<lean_ipc::access::Tree>, valid: std::sync::Weak<Mutex<bool>>) -> std::sync::mpsc::Receiver<bool> {
        let (send, receive) = std::sync::mpsc::channel();
        self.request(Request::AgentAction(action, node, tree, valid, send));
        receive
    }

    pub(crate) fn read_text(&self, detect: bool) -> std::sync::mpsc::Receiver<Batch> {
        let (send, receive) = std::sync::mpsc::channel();
        self.request(Request::ReadText((detect, send)));
        receive
    }

    pub(crate) fn translate(&self, answer: Option<(Batch, Vec<String>)>) {
        self.request(Request::Translate(answer));
    }

    /// Asks where the first link is whose text or `href` contains `text`.
    pub fn find_link(&self, text: &str) {
        self.request(Request::FindLink(text.to_owned()));
    }

    /// Has the thread of the page end the process, for tests.
    pub fn crash(&self) {
        self.request(Request::Crash);
    }

    /// Asks what would be lost if the page were dropped and returns the request number.
    pub fn part(&self) -> u64 {
        self.request(Request::Part)
    }

    /// Asks a hidden page to stop and to keep only what it cannot make again.
    /// Without `force`, a page that waits for something goes on.
    pub fn freeze(&self, force: bool) {
        self.request(Request::Freeze(force));
    }

    /// Has the page give back what it can make again.
    pub fn relieve(&self, pressure: MemoryPressure) {
        self.request(Request::Relieve(pressure));
    }

    /// Tells the page whether its tab is active.
    pub fn set_visible(&self, visible: bool) {
        let mut s = self.mailbox.lock();
        s.wanted.1.clear();
        s.sharp.1.clear();
        drop(s);
        self.send(Command::Visible(visible));
    }

    /// The number of the last command the page is done with. Everything it
    /// posted about it is in the inbox.
    pub fn done(&self) -> u64 {
        self.mailbox.lock().done
    }

    /// Whether the page has done everything it was asked for and nothing will
    /// happen on it for a while.
    pub fn quiet(&self) -> bool {
        let s = self.mailbox.lock();
        s.quiet && !s.news && s.requests.is_empty() && s.wanted.1.is_empty() && s.sharp.1.is_empty()
    }

    /// Tells the page which layout is on screen.
    pub fn show(&self, layout: u64) {
        let mut s = self.mailbox.lock();
        if s.shown != layout {
            s.shown = layout;
            s.shown_at = Some(Instant::now());
            s.news = true;
            drop(s);
            self.mailbox.wake.notify_one();
        }
    }

    /// Tells the page that everything it has repainted is on screen.
    pub fn caught_up(&self) {
        self.mailbox.lock().news = true;
        self.mailbox.wake.notify_one();
    }

    /// Replaces the list of rows of tiles to record next, most urgent first.
    /// The page marks the scene when it has done them.
    pub fn want_rows(&self, layout: u64, rows: Vec<u32>) {
        let mut s = self.mailbox.lock();
        if s.wanted.0 == layout && s.wanted.1 == rows {
            return;
        }
        let work = !rows.is_empty();
        s.wanted = (layout, rows);
        drop(s);
        if work {
            self.mailbox.wake.notify_one();
        }
    }

    /// Replaces the list of parts to paint at another scale. Each comes as a
    /// [`PageEvent::Sharp`].
    pub fn want_sharp(&self, layout: u64, parts: Vec<Sharp>) {
        let work = !parts.is_empty();
        self.mailbox.lock().sharp = (layout, parts.into());
        if work {
            self.mailbox.wake.notify_one();
        }
    }
}

/// Drops the navigations of pages that they have led on from themselves right
/// after: each would be begun, on a thread of its own, only to be cancelled. One that
/// the user has begun stays, as what a page wants after it does not replace it.
pub(crate) fn only_last_navigations(events: &mut VecDeque<(PageId, PageEvent)>) {
    let mut later = std::collections::BTreeSet::new();
    let mut kept = VecDeque::with_capacity(events.len());
    while let Some((id, event)) = events.pop_back() {
        if let PageEvent::Update(_, Update::Navigate { to, new_tab: false, .. }) = &event {
            if to.refreshes == 0 && !later.insert(id) && to.touched.is_none() {
                continue;
            }
        }
        kept.push_front((id, event));
    }
    *events = kept;
}

/// Where the events of a page go: another window may have its tab by then.
type Address = Arc<Mutex<Inbox>>;

#[derive(Clone)]
struct Post {
    id: PageId,
    inbox: Address,
    waker: Waker,
}

/// Most events of a page process that wait for the window. One can have 1 MB.
const CROWD: usize = 64;

impl Post {
    /// Whether the window has not come to look at a lot of this page.
    fn is_crowded(&self) -> bool {
        let inbox = self.inbox.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
        inbox.iter().filter(|e| e.0 == self.id).count() >= CROWD
    }

    fn contact(&self, request: lean_ipc::favor::Contact, to: Option<Navigation>) -> String {
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        let wait = std::time::Duration::from_secs(2);
        self.send(PageEvent::Contact(Instant::now() + wait, request, to.map(Box::new), send));
        receive.recv_timeout(wait).unwrap_or_default()
    }

    fn send(&self, event: PageEvent) {
        {
            // It is held until the event is there, or that would be left behind.
            let inbox = self.inbox.lock().unwrap_or_else(|e| e.into_inner());
            inbox.lock().unwrap_or_else(|e| e.into_inner()).push_back((self.id, event));
        }
        (self.waker)();
    }
}

/// The page that explains why nothing came. The window hears of it first.
fn explained(shared: &Shared, to: &Navigation, message: &str, post: &Post) -> Navigation {
    let strict = trouble::plain(&to.url).is_some_and(|url| shared.client.profile().hsts_upgrade(&url).is_some());
    let online = shared.network.as_ref().is_none_or(|n| (n.is_there)());
    let failed = Failed { url: &to.url, message, guessed: to.guessed, posted: to.post.is_some(), online, strict };
    let (page, trouble) = trouble::explain(&failed);
    post.send(PageEvent::Trouble(Box::new(trouble)));
    Navigation::to(page)
}

/// Fetches a document, or makes the page that explains why it did not arrive.
fn fetch(shared: &Shared, to: &Navigation, storage: TabStorage, viewport: Viewport, dialogs: &Dialogs, post: &Post) -> Option<(Arrived, bool)> {
    let mut options = shared.session.clone();
    options.load.viewport = viewport;
    options.reduced_motion = shared.reduces_motion.load(Ordering::Acquire);
    options.dark = shared.dark.load(Ordering::Acquire);
    options.painted_is_told = true;
    options.load.tab = storage;
    let route = post.clone();
    options.load.windows.0 = Some(Arc::new(move |request, to| route.contact(request, to)));
    options.load.dialogs = dialogs.clone();
    // Extensions that look at requests hear of this one, too.
    options.load.page = post.id;
    let addresses = shared.home.is_none() && shared.client.profile().keeps_secrets();
    let own = shared.home().store.lock().unwrap_or_else(std::sync::PoisonError::into_inner).page(to, addresses, !shared.private);
    let special = own.or_else(|| pages::builtin(&to.url)).map(Navigation::to);
    match Arrived::ask(&shared.client, special.as_ref().unwrap_or(to), options.clone(), CancelHandle::new()) {
        Ok(Reply::Page(page)) => Some((*page, false)),
        Ok(Reply::File(file)) => {
            post.send(PageEvent::NoPage(Some(Offer::from(*file))));
            None
        }
        Ok(Reply::Nothing) => {
            post.send(PageEvent::NoPage(None));
            None
        }
        Err(e) => {
            let message = match e {
                PageError::InvalidUrl(why) => format!("invalid URL: {why}"),
                PageError::Fetch { message, .. } | PageError::Unsaved { message, .. } => message,
            };
            let page = explained(shared, to, &message, post);
            Arrived::fetch(&shared.client, &page, options).ok().map(|p| (p, true))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run(
    shared: &Shared,
    to: &Navigation,
    storage: TabStorage,
    viewport: Viewport,
    visible: bool,
    forms: Vec<FormValue>,
    mailbox: &Arc<Mailbox>,
    cancel: &Cancel,
    dialogs: &Dialogs,
    post: Post,
    fonts: &mut Fonts,
) {
    // A page of an extension has a process of its own in any case.
    let own = installed::owner(&to.url).is_some();
    let ahead = ((shared.page_processes || own) && remote::wants(&to.url))
        .then(|| ahead::Ahead::start(shared.page_program.clone(), post.id as u32, mailbox.clone(), shared.pages.clone()))
        .flatten();
    let Some((mut arrived, failed)) = fetch(shared, to, storage.clone(), viewport, dialogs, &post)
    else {
        return;
    };
    // The page that explains an error is shown here, and stays.
    let ahead = ahead.filter(|_| !failed);
    if cancel.is_cancelled() {
        return;
    }
    if let Some(id) = arrived.service_client_id().filter(|_| !failed) {
        let _ = mailbox.service_client.set(id);
    }
    let reach = match arrived.contact_origin() {
        _ if failed || own => Reach::Cut,
        Some((origin, policy)) => Reach::Origin(origin, policy),
        None if to.url == "about:blank" => Reach::Blank,
        None => Reach::Cut,
    };
    post.send(PageEvent::ContactOrigin(reach));
    let _ = mailbox.contact.set(post.clone());
    arrived.judge().tally().set_page(post.id);
    let asks_as = arrived.judge().asks_as(&PermissionAsk::Notifications);
    arrived.set_notifications(asks_as.map_or(Permission::Denied, |origin| shared.notifications(&origin)));
    let world = Some(arrived.url().to_owned()).filter(|_| !failed).and_then(|url| shared.extensions.world(post.id, &url, shared.private));
    let _noted = world.map(|(world, noted)| {
        arrived.set_world(Some(Arc::new(world)));
        noted
    });
    // A page that script has made goes where that of its maker would.
    let address = if to.url.starts_with("blob:") { arrived.judge().url().to_owned() } else { to.url.clone() };
    if (shared.page_processes || own) && !failed && remote::wants(&address) {
        // The discard protocol has no way to request the stricter restart checks.
        let forms = forms.into_iter().filter(|v| !v.is_draft()).collect();
        let result = remote::show(
            shared, arrived, to, viewport, visible, forms, mailbox, cancel, dialogs, &post, fonts,
            storage, ahead,
        );
        if let Err(why) = result {
            if !cancel.is_cancelled() && !mailbox.lock().quit {
                eprintln!(
                    "leanium-window: the process of page {} is given up: {why}",
                    post.id
                );
                post.send(PageEvent::Lost);
            }
        }
        return;
    }
    post.send(PageEvent::Tally(arrived.judge().tally()));
    post.send(PageEvent::Loaded);
    let builtin = failed || pages::builtin(&to.url).is_some();
    // The fragment is not sent to the server and may be missing after a redirect.
    let fragment = to.url.split_once('#').map(|(_, f)| f);
    let fragment = fragment.filter(|_| !builtin && !arrived.url().contains('#'));
    let first = match (&fragment, builtin) {
        (_, true) => to.url.clone(),
        (Some(f), _) => format!("{}#{f}", arrived.url()),
        (None, _) => arrived.url().to_owned(),
    };
    let started = Instant::now();
    let Some(session) = PageSession::open(&mut arrived, fragment, fonts.take(), visible, cancel) else {
        return;
    };
    let _open = shared.pages.clone();
    let mut session = session;
    let drafts = !builtin && shared.home.is_none() && shared.client.profile().is_encrypted()
        && !session.security().origin().is_opaque() && to.post.is_none()
        && (first.starts_with("https://") || first.starts_with("http://"));
    let forms = forms.into_iter().filter(|v| !builtin && first == to.url && (!v.is_draft() || drafts)).collect();
    if drafts {
        session.enable_drafts();
    }
    let bell = mailbox.clone();
    // Workers and other pages have sent something.
    session.set_waker(Arc::new(move || {
        bell.lock().news = true;
        bell.wake.notify_one();
    }));
    let now = Instant::now();
    let mut w = Worker {
        url: first,
        failed,
        post,
        mailbox,
        visible,
        laid: Laid {
            id: 0,
            viewport,
            scene: Arc::new(Scene::new(Geometry { content: (1, 1), scale: viewport.device_pixel_ratio, shift: 0 })),
            boxes: Vec::new(),
            scroll: (0.0, 0.0),
            sticky: Vec::new(),
            apart: Vec::new(),
            same: None,
        },
        session,
        generation: 0,
        partial: false,
        starved: false,
        later: Vec::new(),
        overlay: Overlay::default(),
        frame_at: now,
        framed: false,
        published: now,
        command: 0,
        unfilled: false,
        direction: 1,
        prepared: false,
        report: true,
        reported: None,
        acted: now,
        forms,
        spent: now - started,
    };
    w.start();
    w.serve();
    *fonts = w.session.close();
}

/// When memory figures are sent again.
fn report_due(last: Instant, acted: Instant) -> Instant {
    (last + REPORTS).max((acted + CALM).min(last + STALE))
}

/// A recovery deadline wakes the worker without starting a script turn.
/// If both are due, the page goes first and its flush includes the draft.
#[derive(Debug, PartialEq)]
enum Due {
    Page,
    Draft,
    Wait(Option<Instant>),
}

fn due_at(now: Instant, page: Option<Instant>, draft: Option<Instant>) -> Due {
    if page.is_some_and(|at| at <= now) {
        Due::Page
    } else if draft.is_some_and(|at| at <= now) {
        Due::Draft
    } else {
        Due::Wait(page.into_iter().chain(draft).min())
    }
}

/// The current layout.
struct Laid {
    id: u64,
    viewport: Viewport,
    scene: Arc<Scene>,
    /// The boxes that do not scroll; see [`fixed`].
    boxes: Vec<Rect>,
    /// The scroll position that the rows are recorded for.
    scroll: (f32, f32),
    /// The boxes that stick to the window, as they are at that position.
    sticky: Vec<StickyBox>,
    /// Those that are not on the page but move on top of it.
    apart: Vec<Apart>,
    /// If only sticky boxes have moved: the scene before.
    same: Option<Same>,
}

impl Laid {
    /// The part of the page that the rows are recorded for.
    fn window(&self) -> Rect {
        Rect::new(self.scroll.0, self.scroll.1, self.viewport.width, self.viewport.height)
    }

    /// The sticky boxes that are painted on the page.
    fn stuck<'a>(&'a self, all: &'a [StickyBox]) -> impl Iterator<Item = &'a StickyBox> {
        all.iter().filter(|b| b.part.is_none_or(|p| !self.apart.iter().any(|a| (a.node, a.part) == p)))
    }

    /// All places of the page where something can move.
    fn reach(&self) -> Rect {
        let (w, h) = self.scene.geometry().content;
        let scale = self.scene.geometry().scale;
        let (mut top, mut bottom) = (f32::INFINITY, f32::NEG_INFINITY);
        for r in self.sticky.iter().map(swept).chain(self.apart.iter().map(|a| a.reach).filter(|r| r.height > 0.0)) {
            (top, bottom) = (top.min(r.y), bottom.max(r.bottom()));
        }
        let (top, bottom) = (top.max(0.0), bottom.min(h as f32 / scale));
        Rect::new(0.0, top, w as f32 / scale, (bottom - top).max(0.0))
    }

    /// The names of those that can really move on top of the page.
    fn can_move(&self, layers: &[MovingLayer]) -> Vec<u64> {
        // Sticky boxes that stay on the page are in other places later. It is
        // not known which of the two is above the other.
        let stuck: Vec<Rect> = self.stuck(&self.sticky).filter(|b| b.axes.is_none_or(|a| a.iter().any(|a| a.range() != (0.0, 0.0)))).map(swept).collect();
        let is = |l: &MovingLayer, n, p| MovingLayer::id_of(n, p) == l.id;
        let place = |l: &MovingLayer| {
            let sticks = self.sticky.iter().find(|b| b.part.is_some_and(|(n, p)| is(l, n, p))).map(swept);
            sticks.or_else(|| self.apart.iter().find(|a| is(l, a.node, a.part)).map(|a| a.reach))
        };
        let free = |l: &&MovingLayer| place(l).is_none_or(|r| !stuck.iter().any(|s| s.y < r.bottom() && r.y < s.bottom() && s.x < r.right() && r.x < s.right()));
        // What is in a box that does not scroll is in its picture.
        let mut can: Vec<&MovingLayer> = layers.iter().filter(|l| !l.fixed).filter(free).collect();
        can.sort_by_key(|l| l.stick.is_none());
        let mut room = PICTURES;
        can.retain(|l| {
            let left = room.checked_sub(moving::cost(l.area, self.viewport.device_pixel_ratio));
            room = left.unwrap_or(room);
            left.is_some()
        });
        can.iter().map(|l| l.id).collect()
    }
}

/// All places that a sticky box can be in.
pub(crate) fn swept(b: &StickyBox) -> Rect {
    let Some([x, y]) = b.axes else { return Rect::new(-1e9, -1e9, 2e9, 2e9) };
    let (left, right) = x.range();
    let (up, down) = y.range();
    let (top, bottom) = (b.top - b.rect.y, b.bottom - b.rect.y);
    let (top, bottom) = ((y.at + top + up).max(-1e9), (y.at + bottom + down).min(1e9));
    Rect::new(x.at + left, top, x.size + right - left, bottom - top)
}

/// A scene that another one has most rows in common with.
struct Same {
    scene: Arc<Scene>,
    /// The parts of the page where they differ, in CSS px from the top.
    except: Vec<(f32, f32)>,
}

impl Same {
    fn differs(&self, row: Rect) -> bool {
        self.except.iter().any(|(top, bottom)| *top < row.bottom() && *bottom > row.y)
    }

    /// The band of a row that looks the same.
    fn band(&self, row: u32, area: Rect) -> Option<Band> {
        if self.differs(area) {
            return None;
        }
        let spot = self.scene.spots(&[(0, row)]).pop().filter(|s| s.fresh)?;
        let band = self.scene.job(spot.key?, false)?.band;
        Some(Band { list: band.list.clone(), assets: band.assets.clone(), scale: band.scale, page: band.page })
    }
}

struct Worker<'a, 'p> {
    session: PageSession<'p>,
    /// The address of the first history entry.
    url: String,
    failed: bool,
    post: Post,
    mailbox: &'a Mailbox,
    visible: bool,
    laid: Laid,
    /// The layout of the session that was sent last.
    generation: u64,
    /// That one was not whole: the page was hidden and has changed since.
    partial: bool,
    /// The window waits for rows that are made with the next layout.
    starved: bool,
    /// What is sent after the next layout, with the command it answers.
    later: Vec<(u64, Update)>,
    overlay: Overlay,
    /// When the next frame may start.
    frame_at: Instant,
    /// Timers have not run since the last frame.
    framed: bool,
    published: Instant,
    /// The command being handled.
    command: u64,
    /// Rows near the view may have to be recorded.
    unfilled: bool,
    /// Where the page was scrolled last: 1 is down.
    direction: i8,
    /// The styles are ready for changes. See [`PageSession::prepare`].
    prepared: bool,
    /// Memory figures changed since they were last sent.
    report: bool,
    /// When that was. `None` if the next ones are urgent.
    reported: Option<Instant>,
    /// When the page last had something to do.
    acted: Instant,
    /// What is still to be filled in.
    forms: Vec<FormValue>,
    /// Time the last update of the page took.
    spent: Duration,
}

impl Worker<'_, '_> {
    /// Sends the first layout.
    fn start(&mut self) {
        // What is asked for by now makes this layout useless.
        let waiting: Vec<(u64, Request)> = {
            let mut s = self.mailbox.lock();
            s.news = false;
            s.requests.drain(..).collect()
        };
        for (n, r) in waiting {
            self.answer(n, r);
        }
        self.forms = self.session.restore_form(std::mem::take(&mut self.forms));
        self.session.refresh();
        self.flush(true);
    }

    fn serve(&mut self) {
        loop {
            let (now, ahead) = (Instant::now(), self.is_ahead());
            let (request, rows, shown, shown_at) = {
                let mut s = self.mailbox.lock();
                if s.quit {
                    return;
                }
                s.news = false;
                // A layout that waits is not put off by one request after another.
                let late = ahead && now >= self.frame_at + FRAME && self.session.is_dirty() && !self.blocked(s.shown, now);
                let request = if late { None } else { s.requests.pop_front() };
                let mut rows = Vec::new();
                if request.is_none() {
                    // Rows of an older layout are of no use to anybody.
                    if s.wanted.0 == self.laid.id {
                        rows.append(&mut s.wanted.1);
                    } else {
                        s.wanted.1.clear();
                    }
                }
                (request, rows, s.shown, s.shown_at)
            };
            if let Some((number, request)) = request {
                self.acted = Instant::now();
                self.answer(number, request);
                continue;
            }
            let now = Instant::now();
            // What was sent last is on the screen.
            if shown == self.laid.id && self.session.painted(shown_at.map_or(Duration::ZERO, |at| at.elapsed())) {
                self.flush(false);
            }
            if self.session.follow_icon() {
                self.flush(false);
            }
            if self.visible && self.session.is_unfinished() {
                // The window has another size. Until the layout for it is there,
                // the old one stays, and a newer size or input comes first.
                self.session.refresh_until(now + RESIZING);
                self.spent += now.elapsed();
                self.show_frame();
                if !rows.is_empty() {
                    self.record(rows);
                    self.laid.scene.announce();
                    (self.post.waker)();
                }
                continue;
            }
            let behind = shown != self.laid.id || self.laid.scene.is_behind();
            let blocked = self.blocked(shown, now);
            let animates = self.session.wants_animation();
            let drafts = self.session.drafts_due().filter(|_| self.later.is_empty());
            let due = due_at(now, self.session.wake_at(now), drafts);
            // When frames take too long, timers still get their turn.
            let turn = !(self.framed && due == Due::Page);
            if self.visible && !blocked && turn && now >= self.frame_at && (animates || self.session.is_dirty()) {
                let next = self.frame_at + FRAME;
                self.frame_at = if next > now { next } else { now + FRAME };
                self.framed = true;
                self.session.animate();
                if self.is_ahead() {
                    // Else it would show what a script has measured in this
                    // frame, and wait for more of the document.
                    self.session.hurry();
                }
                self.session.refresh_until(now + RESIZING);
                self.spent = now.elapsed();
                self.show_frame();
                continue;
            }
            if self.visible && !blocked && !ahead && self.has_drawn() {
                self.repaint();
            }
            let moved = self.moved();
            if moved && !blocked {
                self.restick();
                continue;
            }
            if !rows.is_empty() {
                if ahead {
                    self.starved = true;
                } else {
                    self.record(rows);
                    self.laid.scene.announce();
                    (self.post.waker)();
                }
                continue;
            }
            self.fill();
            let wake = match due {
                Due::Page => {
                    self.framed = false;
                    let frozen = self.session.is_frozen();
                    self.session.run(now);
                    self.flush(false);
                    if !frozen && self.session.is_frozen() {
                        self.froze();
                    }
                    continue;
                }
                Due::Draft => {
                    self.send_drafts();
                    continue;
                }
                Due::Wait(wake) => wake,
            };
            let dirty = self.visible && self.session.is_dirty();
            let frame = (self.visible && (dirty || animates)).then(|| {
                self.frame_at.max(if blocked { self.published + UNSHOWN } else { self.frame_at })
            });
            let moved = (moved || behind && !ahead && self.has_drawn()).then_some(self.published + UNSHOWN);
            let until = [wake, frame, moved].into_iter().flatten().min();
            if self.unfilled {
                continue;
            }
            let quiet = !dirty && !animates && moved.is_none() && !self.session.is_fetching() && wake.is_none_or(|t| t > now + QUIET) && {
                let waits = self.session.pending(Duration::ZERO);
                waits.tasks + waits.fetches + waits.resources == 0
            };
            if quiet {
                if !self.forms.is_empty() {
                    // What scripts have not made by now will not come.
                    let forms = std::mem::take(&mut self.forms);
                    self.session.restore_form(forms);
                    continue;
                }
                let report = self.rest(now);
                self.sleep(until.into_iter().chain(report).min(), quiet);
                continue;
            }
            self.sleep(until, quiet);
        }
    }

    /// Waits for a message, or until a time.
    fn sleep(&self, until: Option<Instant>, quiet: bool) {
        let mut s = self.mailbox.lock();
        s.quiet = quiet;
        while !(s.quit || s.news || !s.requests.is_empty() || !s.wanted.1.is_empty()) {
            s = match until {
                None => self.mailbox.wake.wait(s).unwrap_or_else(|e| e.into_inner()),
                Some(t) => {
                    let left = t.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    self.mailbox.wake.wait_timeout(s, left).unwrap_or_else(|e| e.into_inner()).0
                }
            };
        }
        s.quiet = false;
    }

    /// Before sleeping: sends memory figures, or tells when to do so.
    fn rest(&mut self, now: Instant) -> Option<Instant> {
        if self.visible && !std::mem::replace(&mut self.prepared, true) {
            self.session.prepare();
        }
        if !self.report {
            return None;
        }
        let due = self.reported.map(|last| report_due(last, self.acted));
        if due.is_some_and(|t| t > now) {
            return due;
        }
        (self.report, self.reported) = (false, Some(now));
        let memory = self.session.memory();
        self.post.send(PageEvent::Memory(memory));
        None
    }

    /// The page may take more or less memory than before.
    fn changed(&mut self) {
        self.report = true;
        self.acted = Instant::now();
    }

    /// The page gave up memory. The window may be waiting for that.
    fn report_now(&mut self) {
        (self.report, self.reported) = (true, None);
    }

    /// After an attempt to freeze the page.
    fn froze(&mut self) {
        let frozen = self.session.is_frozen();
        if frozen {
            lean_sys::release_free_memory();
            self.report_now();
        }
        self.post.send(PageEvent::Frozen(frozen));
    }

    fn answer(&mut self, number: u64, request: Request) {
        self.command = number;
        let now = Instant::now();
        match request {
            Request::Session(command) => {
                let sees = match &command {
                    Command::Visible(v) => Some(*v),
                    _ => None,
                };
                if let Command::Resize(v) = &command {
                    self.laid.viewport = *v;
                    // Nobody waits for the old size.
                    self.frame_at = now;
                }
                if let Command::Scroll(_, y) = &command {
                    let before = self.session.scroll().1;
                    if *y != before {
                        self.direction = if *y > before { 1 } else { -1 };
                        self.unfilled = true;
                    }
                }
                let frozen = self.session.is_frozen();
                let at_rest = matches!(command, Command::Resize(_)) && !self.visible;
                self.session.numbered_command(number, command, now);
                if at_rest {
                    self.session.refresh();
                }
                if let Some(v) = sees {
                    self.visible = v;
                    if v && self.partial {
                        self.session.hurry();
                    }
                    if v && (frozen || self.partial) && self.session.refresh() {
                        // There is a new layout, which is sent below.
                    } else if v {
                        self.unhide();
                    } else {
                        self.hide();
                    }
                }
            }
            Request::Crash => std::process::abort(),
            Request::Freeze(force) => {
                if force || self.session.can_freeze() {
                    self.session.command(Command::Freeze, now);
                }
                self.froze();
            }
            Request::Relieve(pressure) => {
                relieve(pressure, None, Some(&mut self.session));
                self.report_now();
            }
            Request::Part => {
                let frozen = self.session.is_frozen();
                let hold = self.session.discard_hold();
                if !frozen && self.session.is_frozen() {
                    self.froze();
                }
                let forms = self.session.form_values();
                self.post.send(PageEvent::Parting(number, hold, forms));
            }
            Request::AgentAction(action, node, tree, valid, send) => {
                // Serialize cancellation and acceptance, never hold the lock across script.
                let accept = || {
                    let Some(valid) = valid.upgrade() else { return false };
                    let mut live = valid.lock().unwrap_or_else(|e| e.into_inner());
                    std::mem::take(&mut *live) && send.send(true).is_ok()
                };
                if !self.session.agent_action(action, node, tree, accept) {
                    let _ = send.send(false);
                }
            }
            Request::ReadText((detect, send)) => {
                let _ = send.send(if detect { self.session.language_sample() } else { self.session.translation_batch() });
            }
            Request::Translate(answer) => self.session.translate_text(answer),
            Request::FindLink(text) => {
                self.session.refresh();
                self.flush(false);
                let rect = self.session.find_link(&text);
                self.post.send(PageEvent::LinkRect(rect));
            }
        }
        self.flush(false);
        self.mailbox.lock().done = number;
    }

    /// Drops everything that can be made again.
    fn hide(&mut self) {
        self.laid.scene.clear();
        self.session.set_apart([]);
        self.laid.same = None;
        self.unfilled = false;
        self.session.drop_caches();
        lean_sys::release_free_memory();
        self.report_now();
    }

    /// Records again what [`hide`](Self::hide) has dropped.
    fn unhide(&mut self) {
        self.prepared = false;
        self.record_layers();
        self.record_moving(false);
        self.unfilled = true;
        self.laid.scene.announce();
        (self.post.waker)();
    }

    /// The page has a layout that a script has asked for and that is not shown,
    /// as the page has changed since. The scene is of an older one, so nothing
    /// may be recorded for it.
    fn is_ahead(&self) -> bool {
        self.visible && self.session.generation() != self.generation
    }

    /// Whether the window has yet to show what it was sent. Not for ever, and
    /// not if it waits for the next layout itself.
    fn blocked(&self, shown: u64, now: Instant) -> bool {
        let behind = shown != self.laid.id || self.laid.scene.is_behind();
        behind && now < self.published + UNSHOWN && !(self.starved && self.is_ahead())
    }

    /// Sends what the page has done: a new layout first, as the rest may refer
    /// to it. If the page has changed since that was made, it was made for a
    /// script and is nothing to be seen: the next frame shows what became of it.
    fn flush(&mut self, first: bool) {
        let ahead = !first && self.is_ahead();
        if ahead {
            // The most of the work is done, also while the document arrives.
            self.session.hurry();
        }
        let whole = !ahead || !self.session.is_dirty();
        self.tell(first, whole);
    }

    /// The same after a frame, which has laid out everything. What has changed
    /// by now is for the next one, so a page that always changes is shown, too.
    fn show_frame(&mut self) {
        let whole = !self.is_ahead() || !self.session.is_unfinished();
        self.tell(false, whole);
    }

    fn tell(&mut self, first: bool, whole: bool) {
        if whole {
            let overlay = self.session.overlay();
            if first || self.session.generation() != self.generation {
                self.publish(overlay.clone());
            } else if self.visible && self.has_drawn() && !self.laid.scene.is_behind() {
                self.repaint();
            }
            self.follow();
            if overlay != self.overlay {
                self.overlay = overlay.clone();
                self.post.send(PageEvent::Overlay(overlay));
            }
            for (command, update) in std::mem::take(&mut self.later) {
                self.post.send(PageEvent::Update(command, update));
            }
        }
        for update in self.session.take_updates() {
            self.changed();
            // A frame has given it back, maybe long after the command.
            let (command, update) = match update {
                Update::WheelBack { delta, notched, .. } => (LATE, Update::WheelDefault { delta, notched }),
                other => (self.command, other),
            };
            // Places are those of the next layout, and all stays in its order.
            let waits = !self.later.is_empty() || !whole && matches!(update, Update::ScrollTo(..) | Update::Popup(_));
            if waits {
                self.later.push((command, update));
            } else {
                // A sticky backdrop or a covered fixed box lives in the rows.
                // Send those rows first so the window adopts the script's
                // offset together with the picture for that step.
                if matches!(update, Update::ScrollTo(..)) && self.moved() {
                    self.restick();
                }
                self.post.send(PageEvent::Update(command, update));
            }
        }
        self.send_drafts();
    }

    fn send_drafts(&mut self) {
        // Deliver the matching SameDocument update before its draft.
        if self.later.is_empty() {
            if let Some(bytes) = self.session.take_drafts() {
                self.post.send(PageEvent::Drafts(self.session.url().to_owned(), bytes));
            }
        }
    }

    /// Shows what scripts have drawn on canvases, in the layout as it is. The
    /// next time waits until this is on screen.
    fn repaint(&mut self) {
        if self.redraw() {
            self.published = Instant::now();
            self.laid.scene.announce();
            (self.post.waker)();
        }
    }

    /// Has the tiles with canvases that were drawn on painted again.
    fn redraw(&mut self) -> bool {
        let framed = self.reframe();
        let damage = self.session.take_canvas_damage();
        let scene = &self.laid.scene;
        let drawn = !damage.is_empty() && self.session.paint(|_, fonts, images| scene.repaint(&damage, fonts, images)).unwrap_or(false);
        framed || drawn
    }

    /// Whether something was drawn that needs no new layout.
    fn has_drawn(&self) -> bool {
        self.session.has_drawn() || self.session.has_framed()
    }

    /// Records the rows again whose frames look different.
    fn reframe(&mut self) -> bool {
        let frames = self.session.take_framed();
        if frames.is_empty() {
            return false;
        }
        let (rows, layers) = self.laid.scene.outdate(&frames);
        if rows.is_empty() && !layers {
            return false;
        }
        // Its bands show the frames as they were.
        self.laid.same = None;
        if layers {
            self.record_layers();
            self.record_moving(true);
        }
        let view = self.view();
        self.record(rows.into_iter().filter(|r| view.contains(r)).collect());
        self.unfilled = true;
        self.laid.scene.fall_behind();
        true
    }

    /// Whether a sticky box that can be seen is no longer where the scene
    /// shows it.
    fn moved(&self) -> bool {
        let laid = &self.laid;
        if !self.visible || self.is_ahead() || laid.scroll == self.session.scroll() {
            return false;
        }
        let window = self.window();
        if !laid.boxes.is_empty() && self.session.paint(|result, fonts, _| result.unsettles_fixed(fonts, window)) == Some(true) {
            return true;
        }
        if laid.stuck(&laid.sticky).next().is_none() {
            return false;
        }
        let now = self.session.paint(|result, fonts, _| result.sticky_boxes(fonts, window));
        let seen = |b: &StickyBox| b.top < window.bottom() && b.bottom > window.y;
        let now = now.unwrap_or_default();
        let mut pairs = laid.stuck(&laid.sticky).zip(laid.stuck(&now));
        pairs.any(|(a, b)| a != b && (seen(a) || seen(b)))
    }

    /// The part of the page that can be seen at the current scroll position.
    fn window(&self) -> Rect {
        let (x, y) = self.session.scroll();
        Rect::new(x, y, self.laid.viewport.width, self.laid.viewport.height)
    }

    /// Sends the same layout with the sticky boxes in their new places.
    fn restick(&mut self) {
        self.spent = Duration::ZERO;
        self.send(self.overlay.clone(), true);
    }

    fn publish(&mut self, overlay: Overlay) {
        self.generation = self.session.generation();
        if !self.visible {
            self.session.hurry();
        }
        self.partial = !self.visible && self.session.is_dirty();
        self.starved = false;
        // The scene holds what is needed to compare with it.
        drop(self.session.take_old_layout());
        self.send(overlay, false);
    }

    /// Sends a scene. `same` if only sticky boxes differ from the one before.
    fn send(&mut self, overlay: Overlay, same: bool) {
        self.changed();
        let viewport = self.laid.viewport;
        let boxes = match same {
            true => std::mem::take(&mut self.laid.boxes),
            false => self.session.fixed_boxes(),
        };
        let window = self.window();
        let bars = self.session.viewport_bars();
        let sent = self.session.paint(|result, fonts, _| {
            let scale = viewport.device_pixel_ratio;
            let content = result.content_size();
            let px = |v: f32, view: f32| (v.max(view) * scale).round().clamp(1.0, 16_000_000.0) as u32;
            let geometry = Geometry {
                content: (px(content.width, viewport.width), px(content.height, viewport.height)),
                scale,
                shift: 0,
            };
            let c = result.canvas_color();
            let flips = !boxes.is_empty() && result.settle_fixed(fonts, window);
            let sticky = result.sticky_boxes(fonts, window);
            let info = LayoutInfo {
                layout: next_id(),
                scene: Arc::new(Scene::after(&self.laid.scene, geometry)),
                viewport,
                content: (content.width.max(viewport.width), content.height.max(viewport.height)),
                content_px: geometry.content,
                background: u32::from_be_bytes([255, c.r, c.g, c.b]),
                bars,
                url: self.url.clone(),
                title: String::new(),
                anchor: None,
                overlay: overlay.clone(),
                failed: self.failed,
                time: self.spent,
            };
            (info, sticky, flips)
        });
        let Some((mut info, sticky, flips)) = sent else { return };
        let old = std::mem::replace(
            &mut self.laid,
            Laid {
                id: info.layout,
                viewport,
                scene: info.scene.clone(),
                boxes,
                scroll: (window.x, window.y),
                sticky,
                apart: Vec::new(),
                same: None,
            },
        );
        if same {
            self.laid.apart = old.apart;
            let laid = &self.laid;
            let pairs = laid.stuck(&old.sticky).zip(laid.stuck(&laid.sticky)).filter(|(a, b)| a != b);
            let mut except: Vec<(f32, f32)> = pairs.flat_map(|(a, b)| [(a.top, a.bottom), (b.top, b.bottom)]).collect();
            if flips {
                // A fixed box has come to the page, or left it.
                except.extend([old.scroll.1, window.y].map(|y| (y, y + viewport.height)));
            }
            self.laid.same = Some(Same { scene: old.scene, except });
        }
        if self.visible {
            if !same || flips {
                self.record_layers();
            }
            if !same {
                self.record_moving(false);
            }
            let view = self.view();
            self.record(view.clone().collect());
            self.record(self.outdated());
            let end = Instant::now() + PREPARE;
            for row in self.around(&view, 1) {
                if Instant::now() > end {
                    break;
                }
                self.record(vec![row]);
            }
            self.unfilled = true;
        }
        self.redraw();
        self.overlay = overlay;
        self.session.title().clone_into(&mut info.title);
        info.anchor = self.session.anchor();
        self.published = Instant::now();
        self.post.send(PageEvent::Layout(Box::new(info)));
        if !self.visible {
            self.hide();
        }
    }

    /// The rows that still show a sticky box in its old place.
    fn outdated(&self) -> Vec<u32> {
        let Some(same) = &self.laid.same else { return Vec::new() };
        let g = self.laid.scene.geometry();
        let rows = (0..g.content.1.div_ceil(TILE)).filter(|r| same.differs(row_area(&g, *r)));
        let spots = self.laid.scene.spots(&rows.map(|r| (0, r)).collect::<Vec<_>>());
        spots.iter().filter(|s| s.key.is_some() && !s.fresh).map(|s| s.row).collect()
    }

    /// The rows of tiles that are on screen.
    fn view(&self) -> RangeInclusive<u32> {
        let g = self.laid.scene.geometry();
        let last = g.content.1.div_ceil(TILE).max(1) - 1;
        let row = |y: f32| ((y.max(0.0) * g.scale) as u32 / TILE).min(last);
        let y = self.session.scroll().1;
        row(y)..=row(y + self.laid.viewport.height)
    }

    /// The rows up to some views away from the view, nearest first, and those
    /// in the direction of scrolling twice as far.
    fn around(&self, view: &RangeInclusive<u32>, views: u32) -> Vec<u32> {
        let last = self.laid.scene.geometry().content.1.div_ceil(TILE).max(1) - 1;
        let count = (view.end() - view.start() + 1) * views;
        let mut rows = Vec::new();
        for i in 1..=count {
            let half = (i % 2 == 0).then_some(i / 2);
            let (down, up) = if self.direction > 0 { (Some(i), half) } else { (half, Some(i)) };
            rows.extend(down.map(|d| view.end() + d).filter(|r| *r <= last));
            rows.extend(up.and_then(|u| view.start().checked_sub(u)));
        }
        rows
    }

    /// Records more rows around the view, for a short time.
    fn fill(&mut self) {
        // The next layout asks for them again.
        if !std::mem::take(&mut self.unfilled) || !self.visible || self.is_ahead() {
            return;
        }
        let end = Instant::now() + SLICE;
        let view = self.view();
        let keep = self.around(&view, 1);
        let nearest = keep.iter().copied().fold(view.clone(), |v, r| (*v.start()).min(r)..=(*v.end()).max(r));
        let far = self.around(&view, AHEAD);
        for row in view.clone().chain(far) {
            if self.laid.scene.is_fresh(row) {
                continue;
            }
            if !self.laid.scene.trim(nearest.clone()) && !nearest.contains(&row) {
                return;
            }
            if Instant::now() > end {
                self.unfilled = true;
                return;
            }
            self.record(vec![row]);
        }
    }

    /// Records some rows of tiles from the current layout.
    fn record(&mut self, rows: Vec<u32>) {
        if self.is_ahead() {
            return;
        }
        let scene = &self.laid.scene;
        let g = scene.geometry();
        let count = g.content.1.div_ceil(TILE);
        for row in rows {
            if row >= count || scene.is_fresh(row) {
                continue;
            }
            let area = row_area(&g, row);
            let band = self.laid.same.as_ref().and_then(|s| s.band(row, area)).or_else(|| {
                let view = View { viewport: self.laid.window(), clip: area, fixed: false };
                self.session.paint(|result, fonts, images| {
                    let mut list = result.display_without(fonts, &view, &self.laid.apart);
                    self.session.nest_frames(&mut list);
                    list.shrink_to_fit();
                    let assets = RasterAssets::like(&scene.some_assets(row), &list, fonts, images);
                    Band { list: Arc::new(list), assets, scale: g.scale, page: current_job() }
                })
            });
            if let Some(band) = band {
                scene.put(row, band);
                (self.report, self.acted) = (true, Instant::now());
            }
        }
    }

    /// Finds out which parts of the page can move on top of it, and records
    /// them. Rows are recorded without those from then on, so this comes first.
    /// `again` if the rows stay, which lack those of the last time.
    fn record_moving(&mut self, again: bool) {
        if !again {
            let laid = &mut self.laid;
            laid.apart = laid.sticky.iter().filter_map(Apart::sticky).collect();
            // A box that sticks as well is painted with the page when it fades.
            let sticks = |a: &Apart| laid.sticky.iter().any(|b| b.part == Some((a.node, a.part)));
            laid.apart.extend(self.session.may_be_apart().into_iter().filter(|a| !sticks(a)));
        }
        let scale = self.laid.viewport.device_pixel_ratio;
        let mut layers = Vec::new();
        // Small things that are over them go along, but are not asked for twice.
        let mut lift = true;
        while !self.laid.apart.is_empty() {
            let laid = &self.laid;
            // One answer for all rows.
            let view = View { viewport: laid.window(), clip: laid.reach(), fixed: false };
            let found = self.session.paint(|result, fonts, images| {
                let split = match lift {
                    true => result.split_lifting(fonts, &view, &laid.apart),
                    false => result.split(fonts, &view, &laid.apart),
                };
                let still = split.moving.iter().filter(|m| !laid.apart.iter().any(|a| (a.node, a.part) == (m.node, m.part)));
                let still: Vec<Apart> = still.map(|m| Apart { node: m.node, part: m.part, sticky: false, reach: m.area }).collect();
                let band = |mut list: DisplayList| {
                    self.session.nest_frames(&mut list);
                    list.shrink_to_fit();
                    let assets = RasterAssets::new(&list, fonts, images);
                    Arc::new(Band { list: Arc::new(list), assets, scale, page: current_job() })
                };
                let layer = |m: Moving| MovingLayer {
                    id: MovingLayer::id_of(m.node, m.part),
                    band: band(m.list),
                    area: m.area,
                    matrix: m.matrix,
                    stick: m.stick,
                    opacity: m.opacity,
                    clip: m.clip,
                    fixed: m.fixed,
                };
                (split.moving.into_iter().map(layer).collect::<Vec<_>>(), still)
            });
            let still;
            (layers, still) = found.unwrap_or_default();
            self.laid.apart.extend(still);
            lift = false;
            // The others have been found to be on the page.
            let ids: Vec<u64> = layers.iter().map(|l| l.id).collect();
            self.laid.apart.retain(|a| ids.contains(&MovingLayer::id_of(a.node, a.part)));
            let keep = self.laid.can_move(&layers);
            if keep.len() == layers.len() {
                break;
            }
            // What is on the page now may cover some of the rest.
            self.laid.apart.retain(|a| keep.contains(&MovingLayer::id_of(a.node, a.part)));
            layers.clear();
        }
        self.laid.scene.put_moving(layers);
        // Of these, the page need not be painted when they move by themselves.
        self.session.set_apart(self.laid.apart.iter().filter(|a| !a.sticky).map(|a| (a.node, a.part)));
    }

    /// Moves what the window has pictures of, without a new layout.
    fn follow(&mut self) {
        let mut any = false;
        for m in self.session.take_moved() {
            any |= self.laid.scene.move_layer(MovingLayer::id_of(m.piece.0, m.piece.1), m.matrix, m.opacity);
        }
        if any && self.visible {
            self.laid.scene.announce();
            (self.post.waker)();
        }
    }

    /// Records the parts that do not scroll.
    fn record_layers(&mut self) {
        let laid = &self.laid;
        let scale = laid.viewport.device_pixel_ratio;
        let recorded = self.session.paint(|result, fonts, images| {
            let (parts, mut list) = fixed::record(result, fonts, &laid.boxes, laid.viewport)?;
            self.session.nest_frames(&mut list);
            let assets = RasterAssets::new(&list, fonts, images);
            Some((parts, Band { list: Arc::new(list), assets, scale, page: current_job() }))
        });
        match recorded.flatten() {
            Some((parts, band)) => laid.scene.put_layers(&parts, Some(band)),
            None => laid.scene.put_layers(&[], None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leads(url: &str, touched: Option<Instant>, new_tab: bool) -> PageEvent {
        PageEvent::Update(0, Update::Navigate { to: Navigation { touched, ..Navigation::to(url) }, new_tab, replace: false })
    }

    #[test]
    fn a_page_that_leads_on_again_and_again_does_so_once() {
        let mut events: VecDeque<_> = (0..1000).map(|i| (1, leads(&i.to_string(), None, false))).collect();
        events.push_front((1, leads("click", Some(Instant::now()), false)));
        events.push_front((2, leads("other", None, false)));
        events.push_front((1, leads("tab", None, true)));
        events.push_front((1, PageEvent::Loaded));
        only_last_navigations(&mut events);
        let left: Vec<_> = events
            .iter()
            .map(|(id, event)| match event {
                PageEvent::Update(_, Update::Navigate { to, .. }) => (*id, to.url.as_str()),
                _ => (*id, ""),
            })
            .collect();
        assert_eq!(left, [(1, ""), (1, "tab"), (2, "other"), (1, "click"), (1, "999")]);
    }

    #[test]
    fn a_page_waits_for_the_window() {
        let (inbox, waker): (Inbox, Waker) = (Inbox::default(), Arc::new(|| {}));
        let [one, other] = [1, 2].map(|id| Post { id, inbox: Arc::new(Mutex::new(inbox.clone())), waker: waker.clone() });
        for _ in 0..CROWD {
            assert!(!one.is_crowded());
            one.send(PageEvent::Loaded);
        }
        assert!(one.is_crowded() && !other.is_crowded());
        inbox.lock().unwrap().clear();
        assert!(!one.is_crowded());
    }

    #[test]
    fn the_events_of_a_page_go_with_its_tab() {
        let (old, new, waker): (Inbox, Inbox, Waker) = (Inbox::default(), Inbox::default(), Arc::new(|| {}));
        let address: Address = Arc::new(Mutex::new(old.clone()));
        let post = Post { id: 1, inbox: address.clone(), waker: waker.clone() };
        let other = Post { id: 2, inbox: Arc::new(Mutex::new(old.clone())), waker };
        let page = PageHandle { id: 1, mailbox: Arc::default(), cancel: Cancel::default(), dialogs: Dialogs::new(|_| {}), address };
        post.send(PageEvent::Loaded);
        other.send(PageEvent::Loaded);
        page.send_to(&new);
        page.send_to(&new);
        post.send(PageEvent::Loaded);
        let ids = |inbox: &Inbox| inbox.lock().unwrap().iter().map(|e| e.0).collect::<Vec<_>>();
        assert_eq!((ids(&old), ids(&new)), (vec![2], vec![1, 1]));
    }

    #[test]
    fn a_draft_wakes_only_its_writer() {
        let start = Instant::now();
        let draft = start + Duration::from_millis(150);
        let timer = draft + QUIET;
        assert_eq!(
            due_at(start, Some(timer), Some(draft)),
            Due::Wait(Some(draft))
        );
        assert_eq!(due_at(draft, Some(timer), Some(draft)), Due::Draft);
        assert_eq!(due_at(draft, None, Some(draft)), Due::Draft);
        assert_eq!(due_at(timer, Some(timer), Some(draft)), Due::Page);
        assert_eq!(due_at(timer, None, None), Due::Wait(None));
    }

    #[test]
    fn memory_is_counted_when_the_page_is_calm() {
        let last = Instant::now();
        let ms = |n| last + Duration::from_millis(n);
        assert_eq!(report_due(last, last), ms(1000));
        assert_eq!(report_due(last, ms(1500)), ms(1700));
        // A page that never rests is counted all the same.
        assert_eq!(report_due(last, ms(60_000)), ms(5000));
    }
}
