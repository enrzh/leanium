//! A page on its own thread.
//!
//! Each navigation gets a thread that owns one [`PageSession`]: it loads the
//! page, runs its scripts, hands input to it, keeps its layout up to date and
//! paints its tiles. It sleeps on a condition variable when there is nothing
//! to do and ends when its [`PageHandle`] is dropped, even in the middle of a
//! script.
//!
//! The UI thread only ever takes the mailbox lock, which is held for a few
//! instructions; it never waits for the page. A new layout replaces the one on
//! screen when its visible tiles are painted, and the page makes no further
//! layout before that. So a page that changes all the time costs as much as
//! the window can show, and tiles that look the same as before are kept.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use lean_layout::LayoutResult;
use lean_net::Client;
use lean_paint::{render_region, Color, DeviceRect, DisplayList, FontContext, Rect};
use lean_shell::session::{
    Arrived, Cancel, Command, MouseKind, Navigation, Overlay, PageSession, SessionMemory, SessionOptions, Update,
};
use lean_shell::Viewport;

use crate::fixed;
use crate::pages;
use crate::threads::{Fonts, Threads};
use crate::tiles::{tile_size, to_argb, PxRect, Tile, TileKey, TILE};

/// Shortest time between two frames of a page.
const FRAME: Duration = Duration::from_micros(16_667);
/// A layout that the window has not shown after this time holds up the next
/// one no longer.
const UNSHOWN: Duration = Duration::from_millis(250);
/// Time for finding out which tiles a new layout leaves as they are.
const COMPARE: Duration = Duration::from_millis(6);
/// A page whose next timer is at least this far away counts as quiet.
const QUIET: Duration = Duration::from_millis(50);

/// Identifies a loaded document; unique in the process.
pub type PageId = u64;

/// Bytes a page holds.
pub type PageMemory = SessionMemory;

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// What all pages share.
pub struct Shared {
    /// Network client: connections, cookies, cache.
    pub client: Arc<Client>,
    /// The threads that run pages.
    pub threads: Threads,
    /// How pages behave; the viewport is that of the window at the time.
    pub session: SessionOptions,
}

/// Called on a page thread after it has posted events or tiles.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// Part of the page that does not scroll (`position: fixed`), painted.
#[derive(Clone)]
pub struct FixedLayer {
    /// Position in the page area, in device pixels.
    pub rect: PxRect,
    /// Premultiplied `0xAARRGGBB` rows.
    pub pixels: Arc<[u32]>,
}

/// A finished layout.
pub struct LayoutInfo {
    /// Its id, used in [`TileKey::layout`].
    pub layout: u64,
    /// The layout it was compared with, and the tiles, as column and row, that
    /// look the same in both.
    pub same: (u64, HashSet<(u32, u32)>),
    /// The viewport it was made for.
    pub viewport: Viewport,
    /// Scrollable size in CSS px.
    pub content: (f32, f32),
    /// Scrollable size in device pixels.
    pub content_px: (u32, u32),
    /// Colour behind the page as `0xffRRGGBB`.
    pub background: u32,
    /// The parts that do not scroll.
    pub fixed: Vec<FixedLayer>,
    /// The URL after redirects.
    pub url: String,
    /// The number of the history entry; see [`Command::Travel`].
    pub state: u32,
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

/// What a page reports.
pub enum PageEvent {
    /// The document has arrived; scripts and layout follow.
    Loaded,
    /// A layout is ready to be painted.
    Layout(Box<LayoutInfo>),
    /// Caret, selection or focus ring moved.
    Overlay(Overlay),
    /// Something for the browser to do, and the number of the command it
    /// answers.
    Update(u64, Update),
    /// Answer to [`PageHandle::find_link`].
    LinkRect(Option<Rect>),
    /// New memory figures.
    Memory(PageMemory),
}

/// Receives events of all pages.
pub type Inbox = Arc<Mutex<VecDeque<(PageId, PageEvent)>>>;

enum Request {
    Session(Command),
    FindLink(String),
}

#[derive(Default)]
struct State {
    quit: bool,
    requests: VecDeque<(u64, Request)>,
    /// Number of the last request sent, and of the last one done.
    sent: u64,
    done: u64,
    /// The layout on screen.
    shown: u64,
    /// The page has nothing to do for a while.
    quiet: bool,
    /// Something was sent that the page has not looked at.
    news: bool,
    wanted: VecDeque<TileKey>,
    busy: Option<TileKey>,
    ready: Vec<(TileKey, Tile)>,
}

#[derive(Default)]
struct Mailbox {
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
}

impl Drop for PageHandle {
    fn drop(&mut self) {
        *self.mailbox.lock() = State { quit: true, ..State::default() };
        self.cancel.cancel();
        self.mailbox.wake.notify_one();
    }
}

impl PageHandle {
    /// Starts loading a page. `visible` is false for a background tab, which
    /// gives up its caches right after layout.
    pub fn load(
        shared: &Arc<Shared>,
        to: Navigation,
        viewport: Viewport,
        visible: bool,
        inbox: &Inbox,
        waker: &Waker,
    ) -> PageHandle {
        let id = next_id();
        let mailbox = Arc::new(Mailbox::default());
        let cancel = Cancel::default();
        let post = Post { id, inbox: inbox.clone(), waker: waker.clone() };
        let (sh, mb, stop) = (shared.clone(), mailbox.clone(), cancel.clone());
        let failed = post.clone();
        let thread = shared.threads.run(move |fonts| {
            run(&sh, &to, viewport, visible, &mb, &stop, post, fonts);
            // The engine and the document are gone now.
            lean_sys::release_free_memory();
        });
        if thread.is_err() {
            // Out of threads: nothing will arrive. Report an empty page.
            failed.send(PageEvent::Loaded);
        }
        PageHandle { id, mailbox, cancel }
    }

    fn request(&self, request: Request) -> u64 {
        let mut s = self.mailbox.lock();
        s.news = true;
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

    /// Sends a command to the page. Returns its number.
    pub fn send(&self, command: Command) -> u64 {
        self.request(Request::Session(command))
    }

    /// Asks where the first link is whose text or `href` contains `text`.
    pub fn find_link(&self, text: &str) {
        self.request(Request::FindLink(text.to_owned()));
    }

    /// Tells the page whether its tab is active.
    pub fn set_visible(&self, visible: bool) {
        {
            let mut s = self.mailbox.lock();
            s.wanted.clear();
            s.ready.clear();
        }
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
        s.quiet && !s.news && s.requests.is_empty() && s.wanted.is_empty() && s.busy.is_none() && s.ready.is_empty()
    }

    /// Tells the page which layout is on screen.
    pub fn show(&self, layout: u64) {
        let mut s = self.mailbox.lock();
        if s.shown != layout {
            s.shown = layout;
            s.news = true;
            drop(s);
            self.mailbox.wake.notify_one();
        }
    }

    /// Takes the tiles painted so far.
    pub fn take_tiles(&self) -> Vec<(TileKey, Tile)> {
        std::mem::take(&mut self.mailbox.lock().ready)
    }

    /// Replaces the list of tiles to paint, most urgent first. Tiles that are
    /// being painted or wait to be collected are not painted twice.
    pub fn want_tiles(&self, keys: Vec<TileKey>) {
        let mut s = self.mailbox.lock();
        if keys.is_empty() && s.wanted.is_empty() {
            return;
        }
        let new: VecDeque<TileKey> = keys
            .into_iter()
            .filter(|k| s.busy != Some(*k) && !s.ready.iter().any(|(r, _)| r == k))
            .collect();
        let work = !new.is_empty();
        s.wanted = new;
        drop(s);
        if work {
            self.mailbox.wake.notify_one();
        }
    }
}

#[derive(Clone)]
struct Post {
    id: PageId,
    inbox: Inbox,
    waker: Waker,
}

impl Post {
    fn send(&self, event: PageEvent) {
        self.inbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back((self.id, event));
        (self.waker)();
    }
}

/// Fetches a document, or makes the page that explains why it did not arrive.
fn fetch(shared: &Shared, to: &Navigation, viewport: Viewport) -> Option<(Arrived, bool)> {
    let mut options = shared.session.clone();
    options.load.viewport = viewport;
    let special = pages::builtin(&to.url).map(Navigation::to);
    match Arrived::fetch(&shared.client, special.as_ref().unwrap_or(to), options.clone()) {
        Ok(page) => Some((page, false)),
        Err(e) => {
            let page = Navigation::to(pages::error(&to.url, &e.to_string()));
            Arrived::fetch(&shared.client, &page, options).ok().map(|p| (p, true))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run(
    shared: &Shared,
    to: &Navigation,
    viewport: Viewport,
    visible: bool,
    mailbox: &Mailbox,
    cancel: &Cancel,
    post: Post,
    fonts: &mut Fonts,
) {
    let Some((mut arrived, failed)) = fetch(shared, to, viewport) else { return };
    if cancel.is_cancelled() {
        return;
    }
    post.send(PageEvent::Loaded);
    let builtin = failed || pages::builtin(&to.url).is_some();
    // The fragment is not sent to the server and may be missing after a redirect.
    let fragment = to.url.split_once('#').map(|(_, f)| f);
    let fragment = fragment.filter(|_| !builtin && !arrived.url().contains('#'));
    let started = Instant::now();
    let Some(session) = PageSession::open(&mut arrived, fragment, fonts.take(), visible, cancel) else {
        return;
    };
    let now = Instant::now();
    let mut w = Worker {
        name: builtin.then(|| to.url.clone()),
        failed,
        post,
        mailbox,
        visible,
        laid: Laid::new(0, viewport),
        base: None,
        session,
        generation: 0,
        overlay: Overlay::default(),
        frame_at: now,
        framed: false,
        published: now,
        command: 0,
        row: None,
        report: true,
        spent: now - started,
        fixed: None,
    };
    w.start();
    w.serve();
    *fonts = w.session.close();
}

/// The current layout.
struct Laid {
    id: u64,
    viewport: Viewport,
    content_px: (u32, u32),
    /// The page has boxes that do not scroll; see [`fixed`].
    fixed: bool,
    /// The tiles that the window has got.
    painted: HashSet<(u32, u32)>,
}

impl Laid {
    fn new(id: u64, viewport: Viewport) -> Laid {
        Laid { id, viewport, content_px: (1, 1), fixed: false, painted: HashSet::new() }
    }
}

struct Worker<'a, 'p> {
    session: PageSession<'p>,
    /// The address to show for pages that the browser makes itself.
    name: Option<String>,
    failed: bool,
    post: Post,
    mailbox: &'a Mailbox,
    visible: bool,
    laid: Laid,
    /// The layout on screen, while a newer one waits to be shown.
    base: Option<(Laid, LayoutResult)>,
    /// The layout of the session that was sent last.
    generation: u64,
    overlay: Overlay,
    /// When the next frame may start.
    frame_at: Instant,
    /// Timers have not run since the last frame.
    framed: bool,
    published: Instant,
    /// The command being handled.
    command: u64,
    /// The display list of the row of tiles painted last.
    row: Option<(u64, u32, DisplayList)>,
    /// Memory figures changed since they were last sent.
    report: bool,
    /// Time the last update of the page took.
    spent: Duration,
    fixed: Option<(fixed::Recorded, Vec<FixedLayer>)>,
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
        self.session.refresh();
        self.flush(true);
    }

    fn serve(&mut self) {
        loop {
            let (request, tile, shown) = {
                let mut s = self.mailbox.lock();
                if s.quit {
                    return;
                }
                s.news = false;
                let request = s.requests.pop_front();
                let tile = if request.is_none() { s.wanted.front().copied() } else { None };
                (request, tile, s.shown)
            };
            if let Some((number, request)) = request {
                self.answer(number, request);
                continue;
            }
            if shown == self.laid.id && self.base.take().is_some() {
                self.report = true;
            }
            let now = Instant::now();
            let blocked = shown != self.laid.id && now < self.published + UNSHOWN;
            let animates = self.session.wants_animation();
            let wake = self.session.wake_at(now);
            let due = wake.is_some_and(|t| t <= now);
            // When frames take too long, timers still get their turn.
            let turn = !(self.framed && due);
            if self.visible && !blocked && turn && now >= self.frame_at && (animates || self.session.is_dirty()) {
                let next = self.frame_at + FRAME;
                self.frame_at = if next > now { next } else { now + FRAME };
                self.framed = true;
                self.session.animate();
                self.session.refresh();
                self.spent = now.elapsed();
                self.flush(false);
                continue;
            }
            if let Some(key) = tile {
                self.tile(key);
                continue;
            }
            if due {
                self.framed = false;
                let frozen = self.session.is_frozen();
                self.session.run(now);
                self.flush(false);
                if !frozen && self.session.is_frozen() {
                    lean_sys::release_free_memory();
                }
                continue;
            }
            let dirty = self.visible && self.session.is_dirty();
            let frame = (self.visible && (dirty || animates)).then(|| {
                self.frame_at.max(if blocked { self.published + UNSHOWN } else { self.frame_at })
            });
            let until = [wake, frame].into_iter().flatten().min();
            let quiet = !dirty && !animates && !self.session.is_fetching() && wake.is_none_or(|t| t > now + QUIET);
            if quiet {
                self.rest();
            }
            self.sleep(until, quiet);
        }
    }

    /// Waits for a message, or until a time.
    fn sleep(&self, until: Option<Instant>, quiet: bool) {
        let mut s = self.mailbox.lock();
        s.quiet = quiet;
        while !(s.quit || s.news || !s.requests.is_empty() || !s.wanted.is_empty()) {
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

    /// Before sleeping: sends memory figures.
    fn rest(&mut self) {
        self.row = None;
        if std::mem::take(&mut self.report) {
            let memory = self.session.memory();
            self.post.send(PageEvent::Memory(memory));
        }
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
                let at_rest = matches!(command, Command::Resize(_)) && !self.visible;
                self.session.command(command, now);
                if at_rest {
                    self.session.refresh();
                }
                if let Some(v) = sees {
                    self.visible = v;
                    if !v {
                        self.hide();
                    }
                }
            }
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
        self.row = None;
        self.base = None;
        self.fixed = None;
        self.laid.painted.clear();
        self.session.drop_caches();
        lean_sys::release_free_memory();
        self.report = true;
    }

    /// Sends what the page has done: a new layout first, as the rest may refer
    /// to it.
    fn flush(&mut self, first: bool) {
        let overlay = self.session.overlay();
        if first || self.session.generation() != self.generation {
            self.publish(overlay);
        } else if overlay != self.overlay {
            self.overlay = overlay.clone();
            self.post.send(PageEvent::Overlay(overlay));
        }
        for update in self.session.take_updates() {
            self.report = true;
            // The first layout tells the address.
            if !(first && matches!(update, Update::SameDocument { .. })) {
                self.post.send(PageEvent::Update(self.command, update));
            }
        }
    }

    fn publish(&mut self, overlay: Overlay) {
        self.generation = self.session.generation();
        self.row = None;
        self.report = true;
        let shown = self.mailbox.lock().shown;
        let old = self.session.take_old_layout();
        let viewport = self.laid.viewport;
        let mut new = Laid::new(next_id(), viewport);
        let boxes = self.session.fixed_boxes();
        new.fixed = !boxes.is_empty();
        let previous = std::mem::replace(&mut self.laid, new);
        // The layout on screen is the one to compare with.
        if previous.id == shown {
            self.base = old.map(|l| (previous, l)).filter(|_| self.visible);
        }
        let known = self.fixed.take();
        let base = self.base.as_ref().filter(|b| b.0.id == shown);
        let near = (self.session.scroll().1 * viewport.device_pixel_ratio) as u32 / TILE;
        let info = self.session.paint(|result, fonts, images| {
            let scale = viewport.device_pixel_ratio;
            let content = result.content_size();
            let px = |v: f32, view: f32| (v.max(view) * scale).round().clamp(1.0, 16_000_000.0) as u32;
            let content_px = (px(content.width, viewport.width), px(content.height, viewport.height));
            self.laid.content_px = content_px;
            let same = base.map_or_else(HashSet::new, |(old, layout)| {
                unchanged((old, layout), (&self.laid, result), fonts, near)
            });
            // Pictures that are on the way count as new.
            let recorded = fixed::record(result, fonts, &boxes, viewport);
            let layers = match (&recorded, known) {
                (Some(new), Some((old, layers))) if new.same(&old) => layers,
                (Some(new), _) => {
                    let paint = new.paint(fonts, images).into_iter();
                    paint.map(|(rect, p)| FixedLayer { rect, pixels: to_argb(&p).into() }).collect()
                }
                _ => Vec::new(),
            };
            let c = result.canvas_color();
            let info = LayoutInfo {
                layout: self.laid.id,
                same: (base.map_or(0, |b| b.0.id), same),
                viewport,
                content: (content.width.max(viewport.width), content.height.max(viewport.height)),
                content_px,
                background: u32::from_be_bytes([255, c.r, c.g, c.b]),
                fixed: layers.clone(),
                url: String::new(),
                state: 0,
                title: String::new(),
                anchor: None,
                overlay: overlay.clone(),
                failed: self.failed,
                time: self.spent,
            };
            (info, recorded.map(|r| (r, layers)))
        });
        let Some((mut info, layers)) = info else { return };
        self.fixed = layers;
        self.laid.painted = info.same.1.clone();
        self.overlay = overlay;
        info.url = self.name.clone().unwrap_or_else(|| self.session.url().to_owned());
        info.state = self.session.entry();
        self.session.title().clone_into(&mut info.title);
        info.anchor = self.session.anchor();
        self.published = Instant::now();
        self.post.send(PageEvent::Layout(Box::new(info)));
        if !self.visible {
            self.hide();
        }
    }

    fn tile(&mut self, key: TileKey) {
        {
            let mut s = self.mailbox.lock();
            // The list may have been replaced since.
            if s.wanted.front() != Some(&key) {
                return;
            }
            s.wanted.pop_front();
            s.busy = Some(key);
        }
        let tile = self.paint(key);
        let mut s = self.mailbox.lock();
        s.busy = None;
        let first = s.ready.is_empty();
        if let Some(t) = tile {
            s.ready.push((key, t));
            drop(s);
            if first {
                (self.post.waker)();
            }
            self.laid.painted.insert((key.col, key.row));
        }
        self.report = true;
    }

    fn paint(&mut self, key: TileKey) -> Option<Tile> {
        let laid = Some(&self.laid).filter(|l| l.id == key.layout)?;
        let row = &mut self.row;
        self.session
            .paint(|result, fonts, images| {
                let (width, height) = tile_size(laid.content_px, key.col, key.row);
                let scale = laid.viewport.device_pixel_ratio;
                if row.as_ref().is_none_or(|(l, r, _)| (*l, *r) != (key.layout, key.row)) {
                    // One list serves the whole row of tiles.
                    let list = result.display_list(fonts, row_area(laid, key.row));
                    *row = Some((key.layout, key.row, list));
                }
                let (_, _, list) = row.as_ref()?;
                let shift = if laid.fixed { fixed::SHIFT } else { 0.0 };
                let region = DeviceRect {
                    x: (key.col * TILE) as i32 + (shift * scale).round() as i32,
                    y: 0,
                    width,
                    height,
                };
                let pixmap = render_region(list, images, fonts, scale, Color::WHITE, region).ok()?;
                Some(Tile::new(&pixmap))
            })
            .flatten()
    }
}

/// The part of the page that a row of tiles shows.
fn row_area(laid: &Laid, row: u32) -> Rect {
    let scale = laid.viewport.device_pixel_ratio;
    let shift = if laid.fixed { fixed::SHIFT } else { 0.0 };
    let (_, height) = tile_size(laid.content_px, 0, row);
    let y = (row * TILE) as f32 / scale;
    Rect::new(-shift, y, laid.content_px.0 as f32 / scale + shift, height as f32 / scale)
}

/// The tiles painted from the old layout that would look the same painted from
/// the new one. Looks at the rows next to `near` first and stops when it takes
/// too long.
fn unchanged(
    (old, before): (&Laid, &LayoutResult),
    (new, after): (&Laid, &LayoutResult),
    fonts: &FontContext,
    near: u32,
) -> HashSet<(u32, u32)> {
    let mut out = HashSet::new();
    if old.viewport.device_pixel_ratio != new.viewport.device_pixel_ratio
        || old.content_px.0 != new.content_px.0
        || old.fixed != new.fixed
    {
        return out;
    }
    let end = Instant::now() + COMPARE;
    let mut rows: Vec<u32> = old.painted.iter().map(|t| t.1).collect();
    rows.sort_unstable_by_key(|r| (r.abs_diff(near), *r));
    rows.dedup();
    let scale = new.viewport.device_pixel_ratio;
    for row in rows {
        if tile_size(old.content_px, 0, row) != tile_size(new.content_px, 0, row) {
            continue;
        }
        if Instant::now() > end {
            break;
        }
        let area = row_area(new, row);
        let same = |area: Rect| fixed::equal(&before.display_list(fonts, area), &after.display_list(fonts, area));
        let tiles = old.painted.iter().filter(|t| t.1 == row);
        if same(area) {
            out.extend(tiles);
        } else if !new.fixed {
            // With a shift for fixed boxes, the area would start elsewhere.
            let width = TILE as f32 / scale;
            out.extend(tiles.filter(|t| same(Rect::new(t.0 as f32 * width, area.y, width, area.height))));
        }
    }
    out
}
