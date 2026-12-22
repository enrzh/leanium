//! The browser behind the window: tabs, navigation, input, and composing
//! frames. It knows nothing about the window system, so tests can drive it.
//!
//! The owner calls [`Browser::update`] when input, a wake-up from a page or
//! the time from [`Browser::next_wakeup`] arrives, and [`Browser::draw`] when
//! [`Browser::needs_frame`] says so. Between those calls it does nothing.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::{Client, ClientConfig, MemoryCookieJar};
use lean_paint::Rect;
use lean_shell::Viewport;

use crate::clipboard;
use crate::history::{Entry, History};
use crate::input::{Key, Mods};
use crate::page::{
    HitPurpose, Inbox, LayoutInfo, PageEvent, PageHandle, PageMemory, Query, Shared, Waker,
};
use crate::scroll::Scroll;
use crate::stats::{FrameSample, FrameStats};
use crate::threads::Threads;
use crate::tiles::{
    ahead, budget_for, compose_page, tile_cost, visible, Frame, PxRect, TileCache, TileKey,
};
use crate::ui::{self, Toolbar, Zone};
use crate::urlbar::{interpret, LineEdit, Motion};

/// Window size changes are followed by a layout once they pause this long.
const RESIZE_DELAY: Duration = Duration::from_millis(80);
/// After this long without movement, tiles outside the view are dropped.
const TIDY_DELAY: Duration = Duration::from_secs(2);
/// Time between frames of the loading indicator.
const LOADING_FRAME: Duration = Duration::from_millis(50);
/// Vertical distance of an arrow key press or wheel notch in CSS px.
pub const LINE: f32 = 40.0;

/// Settings.
#[derive(Clone, Debug)]
pub struct Options {
    /// Search engine URL; `%s` stands for the search term.
    pub search_url: String,
    /// Load images.
    pub load_images: bool,
    /// Bytes of the shared HTTP cache, which makes going back fast.
    pub http_cache_bytes: usize,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            search_url: "https://html.duckduckgo.com/html/?q=%s".into(),
            load_images: true,
            http_cache_bytes: 8 << 20,
        }
    }
}

/// How a load changes the history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    New,
    Reload,
    Traverse(usize),
}

/// A page on its way. The current page stays visible until it can be shown.
struct Loading {
    page: PageHandle,
    url: String,
    kind: Kind,
    started: Instant,
    /// The document has arrived.
    loaded: bool,
    info: Option<Box<LayoutInfo>>,
    scroll: (f32, f32),
}

/// The page on screen.
struct Shown {
    page: PageHandle,
    info: Box<LayoutInfo>,
    /// A layout for another window size, shown once its tiles are painted.
    next: Option<Box<LayoutInfo>>,
    /// The viewport last asked for.
    asked: Viewport,
    scroll: Scroll,
}

#[derive(Default)]
struct Tab {
    history: History,
    shown: Option<Shown>,
    loading: Option<Loading>,
    memory: PageMemory,
}

impl Tab {
    /// The address: of the page being loaded, else of the current one.
    fn url(&self) -> &str {
        match (&self.loading, &self.shown) {
            (Some(l), _) => &l.url,
            (None, Some(s)) => &s.info.url,
            _ => "",
        }
    }

    fn title(&self) -> String {
        let title = match (&self.shown, &self.loading) {
            (Some(s), _) if !s.info.title.is_empty() => &s.info.title,
            (Some(s), _) => &s.info.url,
            (None, Some(l)) => &l.url,
            _ => "",
        };
        title.chars().take(100).collect()
    }

    /// Notes the scroll offset in the history before leaving the page.
    fn save_scroll(&mut self) {
        if let (Some(s), Some(e)) = (&self.shown, self.history.current_mut()) {
            e.scroll = s.scroll.offset();
        }
    }
}

/// Without its fragment.
fn document_url(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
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

/// The debug panel as drawn last.
struct Panel {
    pixels: Box<[u32]>,
    size: (u32, u32),
    drawn: Instant,
}

/// Memory of one tab, for the debug panel and statistics.
#[derive(Clone, Debug)]
pub struct TabMemory {
    /// Page title.
    pub title: String,
    /// What the page holds.
    pub page: PageMemory,
    /// Bytes of its tiles; 0 for background tabs.
    pub tiles: usize,
}

/// The browser.
pub struct Browser {
    options: Options,
    shared: Arc<Shared>,
    inbox: Inbox,
    waker: Waker,
    tabs: Vec<Tab>,
    active: usize,
    size: (u32, u32),
    scale: f32,
    tiles: TileCache,
    toolbar: Toolbar,
    toolbar_dirty: bool,
    dirty: bool,
    edit: LineEdit,
    focused: bool,
    hover: Option<Zone>,
    pointer: (f32, f32),
    pressed: Option<(f32, f32)>,
    selecting: bool,
    over_link: bool,
    /// Paint tiles before they are visible; off while nothing moves.
    prefetch: bool,
    resize_at: Option<Instant>,
    tidy_at: Option<Instant>,
    loading_at: Option<Instant>,
    input_at: Option<Instant>,
    panel_on: bool,
    panel: Option<Panel>,
    found_link: Option<Option<Rect>>,
    missing: usize,
    /// Frame times.
    pub stats: FrameStats,
}

impl Browser {
    /// A browser without tabs for a window of `size` device pixels. `waker` is
    /// called on other threads when [`update`](Self::update) should run.
    pub fn new(options: Options, size: (u32, u32), scale: f32, waker: Waker) -> Browser {
        let client = Client::new(ClientConfig {
            cache_budget_bytes: options.http_cache_bytes,
            cookie_jar: Some(Arc::new(MemoryCookieJar::new())),
            // Each idle connection holds 256 KB of buffers.
            max_idle_connections: 6,
            ..ClientConfig::default()
        });
        let shared = Shared {
            client: Arc::new(client),
            threads: Threads::default(),
            load_images: options.load_images,
        };
        let mut b = Browser {
            options,
            shared: Arc::new(shared),
            inbox: Inbox::default(),
            waker,
            tabs: Vec::new(),
            active: 0,
            size: (1, 1),
            scale: 1.0,
            tiles: TileCache::new(0),
            toolbar: Toolbar::new(),
            toolbar_dirty: true,
            dirty: true,
            edit: LineEdit::default(),
            focused: false,
            hover: None,
            pointer: (-1.0, -1.0),
            pressed: None,
            selecting: false,
            over_link: false,
            prefetch: true,
            resize_at: None,
            tidy_at: None,
            loading_at: None,
            input_at: None,
            panel_on: false,
            panel: None,
            found_link: None,
            missing: 0,
            stats: FrameStats::default(),
        };
        b.set_size(size, scale);
        b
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
        self.resize_at = Some(now + RESIZE_DELAY);
        self.refresh_tiles();
    }

    fn toolbar_px(&self) -> i32 {
        (ui::HEIGHT * self.scale).round() as i32
    }

    /// The part of the window below the toolbar, in device pixels.
    pub fn page_area(&self) -> PxRect {
        let top = self.toolbar_px();
        PxRect::new(
            0,
            top,
            self.size.0 as i32,
            (self.size.1 as i32 - top).max(1),
        )
    }

    fn viewport(&self) -> Viewport {
        let a = self.page_area();
        Viewport {
            width: a.w as f32 / self.scale,
            height: a.h as f32 / self.scale,
            device_pixel_ratio: self.scale,
        }
    }

    // ----- state for the owner and for scripts -----

    /// Whether something changed since the last frame.
    pub fn needs_frame(&self) -> bool {
        self.dirty || self.toolbar_dirty
    }

    /// Whether the page is moving, so that frames are needed one after another.
    pub fn moving(&self) -> bool {
        self.shown().is_some_and(|s| s.scroll.moving())
    }

    /// When [`update`](Self::update) should run even without input.
    pub fn next_wakeup(&self, now: Instant) -> Option<Instant> {
        [
            self.moving().then_some(now),
            self.resize_at,
            self.tidy_at,
            self.loading_at,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Whether the active tab is loading.
    pub fn loading(&self) -> bool {
        self.tab().is_some_and(|t| t.loading.is_some())
    }

    /// Whether everything is loaded, laid out and painted and nothing moves.
    pub fn settled(&self) -> bool {
        let laid_out = |s: &Shown| s.next.is_none() && s.asked == s.info.viewport;
        let idle = |t: &Tab| t.loading.is_none() && t.shown.as_ref().is_none_or(laid_out);
        self.tabs.iter().all(idle)
            && self.resize_at.is_none()
            && !self.needs_frame()
            && !self.moving()
            && self.missing == 0
            && self
                .inbox
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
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

    /// Whether the current page is an error page.
    pub fn failed(&self) -> bool {
        self.shown().is_some_and(|s| s.info.failed)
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
        (self.tiles.bytes(), self.tiles.budget(), self.tiles.len())
    }

    /// Memory of each tab.
    pub fn tab_memory(&self) -> Vec<TabMemory> {
        self.tabs
            .iter()
            .enumerate()
            .map(|(i, t)| TabMemory {
                title: t.title(),
                page: t.memory,
                tiles: if i == self.active {
                    self.tiles.bytes()
                } else {
                    0
                },
            })
            .collect()
    }

    /// The window title.
    pub fn window_title(&self) -> String {
        self.tab()
            .map(|t| t.title())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "Leanium".into())
    }

    /// Whether the pointer is over a link.
    pub fn over_link(&self) -> bool {
        self.over_link && self.hover.is_none()
    }

    /// Whether the pointer is over the address bar.
    pub fn over_text(&self) -> bool {
        self.hover == Some(Zone::UrlBar)
    }

    // ----- navigation -----

    /// Opens a tab: after the active one, or at the end if it stays in the
    /// background and only loads.
    pub fn open_tab(&mut self, url: &str, background: bool, now: Instant) {
        let at = if background {
            self.tabs.len()
        } else {
            (self.active + 1).min(self.tabs.len())
        };
        self.tabs.insert(at, Tab::default());
        if !background || self.tabs.len() == 1 {
            self.leave_tab();
            self.active = at;
            self.enter_tab();
            // A new empty tab is for typing an address.
            self.focused = url == "about:newtab";
        }
        self.load(at, url, Kind::New, now);
    }

    /// Shows another tab. The one left keeps its document and drops its tiles
    /// and decoded images.
    pub fn select_tab(&mut self, index: usize) {
        if index < self.tabs.len() && index != self.active {
            self.leave_tab();
            self.active = index;
            self.enter_tab();
        }
    }

    fn leave_tab(&mut self) {
        self.tiles.clear();
        self.over_link = false;
        self.focused = false;
        if let Some(t) = self.tabs.get_mut(self.active) {
            if let Some(s) = &mut t.shown {
                let (x, y) = s.scroll.offset();
                s.scroll.jump(x, y);
                s.page.set_visible(false);
            }
            if let Some(l) = &t.loading {
                l.page.set_visible(false);
            }
        }
    }

    fn enter_tab(&mut self) {
        let viewport = self.viewport();
        if let Some(t) = self.tabs.get_mut(self.active) {
            if let Some(s) = &mut t.shown {
                s.page.set_visible(true);
                if s.asked != viewport {
                    s.asked = viewport;
                    s.page.relayout(viewport);
                }
            }
            if let Some(l) = &t.loading {
                l.page.set_visible(true);
            }
        }
        self.prefetch = true;
        self.sync_address();
        self.dirty = true;
        self.refresh_tiles();
    }

    /// Closes a tab. Returns false if it was the last one.
    pub fn close_tab(&mut self, index: usize, now: Instant) -> bool {
        if index >= self.tabs.len() {
            return true;
        }
        if index == self.active {
            self.tiles.clear();
            self.over_link = false;
            self.focused = false;
        }
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            self.active = 0;
            self.toolbar_dirty = true;
            return false;
        }
        if index < self.active {
            self.active -= 1;
        } else if index == self.active {
            self.active = self.active.min(self.tabs.len() - 1);
            self.enter_tab();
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
        self.focused = false;
        self.load(self.active, url, Kind::New, now);
    }

    fn load(&mut self, index: usize, url: &str, kind: Kind, now: Instant) {
        let viewport = self.viewport();
        let visible = index == self.active;
        let Some(t) = self.tabs.get_mut(index) else {
            return;
        };
        let scroll = match (kind, &t.shown) {
            (Kind::New, _) => (0.0, 0.0),
            (Kind::Reload, Some(s)) => s.scroll.offset(),
            (Kind::Reload, None) => t.history.current().map_or((0.0, 0.0), |e| e.scroll),
            (Kind::Traverse(i), _) => t.history.get(i).map_or((0.0, 0.0), |e| e.scroll),
        };
        // Replacing `loading` drops the handle of the old load, which cancels it.
        t.loading = Some(Loading {
            page: PageHandle::load(
                &self.shared,
                url,
                viewport,
                visible,
                &self.inbox,
                &self.waker,
            ),
            url: url.to_owned(),
            kind,
            started: now,
            loaded: false,
            info: None,
            scroll,
        });
        if visible {
            self.loading_at = Some(now + LOADING_FRAME);
            self.sync_address();
        }
        self.toolbar_dirty = true;
        self.refresh_tiles();
    }

    /// Goes back (-1) or forward (1).
    pub fn traverse(&mut self, delta: isize, now: Instant) {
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
                s.info.url = entry.url;
                s.scroll.jump(entry.scroll.0, entry.scroll.1);
                self.after_move(now);
                self.sync_address();
                self.toolbar_dirty = true;
            }
            _ => self.load(self.active, &entry.url, Kind::Traverse(to), now),
        }
    }

    /// Loads the current page again, past the cache.
    pub fn reload(&mut self, now: Instant) {
        self.shared.client.clear_cache();
        let url = self.url().to_owned();
        if !url.is_empty() {
            self.load(self.active, &url, Kind::Reload, now);
        }
    }

    /// Gives up the load in progress.
    pub fn stop(&mut self) {
        if let Some(t) = self.tabs.get_mut(self.active) {
            t.loading = None;
        }
        self.loading_at = None;
        self.sync_address();
        self.toolbar_dirty = true;
        self.refresh_tiles();
    }

    /// Follows a link of the current page.
    fn follow(&mut self, url: &str, new_tab: bool, now: Instant) {
        if new_tab {
            return self.open_tab(url, true, now);
        }
        if let (Some(s), Some((base, fragment))) = (self.shown(), url.split_once('#')) {
            if base == document_url(&s.info.url) {
                s.page.ask(Query::Anchor(fragment.to_owned()));
                return;
            }
        }
        self.navigate(url, now);
    }

    fn sync_address(&mut self) {
        self.toolbar_dirty = true;
        if self.focused {
            return;
        }
        let url = self.tab().map_or("", |t| t.url());
        let url = if url == "about:newtab" { "" } else { url }.to_owned();
        self.edit.set(&url);
    }

    // ----- events from pages -----

    /// Handles what pages reported and every timer that is due.
    pub fn update(&mut self, now: Instant) {
        let events: VecDeque<_> =
            std::mem::take(&mut *self.inbox.lock().unwrap_or_else(|e| e.into_inner()));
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
        if self.resize_at.is_some_and(|t| now >= t) {
            self.resize_at = None;
            let viewport = self.viewport();
            if let Some(s) = self.shown_mut() {
                if s.asked != viewport {
                    s.asked = viewport;
                    s.page.relayout(viewport);
                }
            }
            if let Some(l) = self.tab().and_then(|t| t.loading.as_ref()) {
                l.page.relayout(viewport);
            }
        }
        if self.shown_mut().is_some_and(|s| s.scroll.tick(now)) {
            self.after_move(now);
        }
        if self.loading_at.is_some_and(|t| now >= t) {
            self.loading_at = self.loading().then(|| now + LOADING_FRAME);
            self.dirty = true;
        }
        self.collect_tiles(now);
        if self.tidy_at.is_some_and(|t| now >= t) {
            self.tidy_at = None;
            self.prefetch = false;
            self.refresh_tiles();
            lean_sys::release_free_memory();
        }
    }

    fn on_event(&mut self, index: usize, id: u64, event: PageEvent, now: Instant) {
        let active = index == self.active;
        let Some(t) = self.tabs.get_mut(index) else {
            return;
        };
        let from_loading = t.loading.as_ref().is_some_and(|l| l.page.id == id);
        match event {
            PageEvent::Loaded => {
                if let Some(l) = t.loading.as_mut().filter(|_| from_loading) {
                    l.loaded = true;
                }
            }
            PageEvent::Layout(info) if from_loading => {
                if let Some(l) = &mut t.loading {
                    if let (Kind::New, Some(y)) = (l.kind, info.anchor) {
                        l.scroll = (0.0, y);
                    }
                    let limit = limits(&info);
                    l.scroll = Scroll::at(l.scroll.0, l.scroll.1, limit).offset();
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
                    s.next = Some(info);
                }
                if active {
                    self.refresh_tiles();
                } else {
                    self.adopt_layout(index);
                }
            }
            PageEvent::Hit { purpose, href } if active && !from_loading => match (purpose, href) {
                (HitPurpose::Hover, href) => self.over_link = href.is_some(),
                (HitPurpose::Click, Some(url)) => self.follow(&url, false, now),
                (HitPurpose::ClickNewTab, Some(url)) => self.follow(&url, true, now),
                _ => {}
            },
            PageEvent::Anchor {
                fragment,
                y: Some(y),
            } if !from_loading => {
                t.save_scroll();
                if let Some(s) = &mut t.shown {
                    s.info.url = format!("{}#{fragment}", document_url(&s.info.url));
                    t.history.push(Entry {
                        url: s.info.url.clone(),
                        title: s.info.title.clone(),
                        scroll: (0.0, y),
                        document: id,
                    });
                    let x = s.scroll.offset().0;
                    s.scroll.jump(x, y);
                }
                if active {
                    self.after_move(now);
                    self.sync_address();
                }
            }
            PageEvent::LinkRect(r) => self.found_link = Some(r),
            PageEvent::Memory(m) if !from_loading || t.shown.is_none() => t.memory = m,
            _ => {}
        }
    }

    /// Replaces the current page by the one that was loading.
    fn commit(&mut self, index: usize, now: Instant) {
        let viewport = self.viewport();
        let active = index == self.active;
        let Some(t) = self.tabs.get_mut(index) else {
            return;
        };
        let Some(Loading {
            page,
            url: _,
            kind,
            info: Some(info),
            scroll,
            ..
        }) = t.loading.take()
        else {
            return;
        };
        t.save_scroll();
        let entry = Entry {
            url: info.url.clone(),
            title: info.title.clone(),
            scroll,
            document: page.id,
        };
        // Opening the current address again does not add an entry.
        let same = t.history.current().is_some_and(|e| e.url == entry.url);
        match kind {
            Kind::New if !same => t.history.push(entry),
            Kind::New | Kind::Reload => match t.history.current_mut() {
                Some(e) => *e = entry,
                None => t.history.push(entry),
            },
            Kind::Traverse(i) => {
                t.history.go_to(i);
                if let Some(e) = t.history.current_mut() {
                    *e = entry;
                }
            }
        }
        t.memory = PageMemory::default();
        let asked = info.viewport;
        let limit = limits(&info);
        // Dropping the old page ends its thread.
        let s = t.shown.insert(Shown {
            page,
            info,
            next: None,
            asked,
            scroll: Scroll::at(scroll.0, scroll.1, limit),
        });
        if active {
            if s.asked != viewport && self.resize_at.is_none() {
                s.asked = viewport;
                s.page.relayout(viewport);
            }
            self.loading_at = None;
            self.over_link = false;
            self.sync_address();
            self.after_move(now);
        }
        self.toolbar_dirty = true;
    }

    /// Shows the layout for the new window size at the same place of the page.
    fn adopt_layout(&mut self, index: usize) {
        let Some(s) = self.tabs.get_mut(index).and_then(|t| t.shown.as_mut()) else {
            return;
        };
        let Some(next) = s.next.take() else { return };
        let (x, y) = Self::moved_scroll(&s.info, &next, s.scroll.offset());
        s.scroll.set_limits(limits(&next));
        if (x, y) != s.scroll.offset() {
            s.scroll.jump(x, y);
        }
        // The URL may have got another fragment since the page was loaded.
        let url = std::mem::take(&mut s.info.url);
        s.info = next;
        s.info.url = url;
        self.dirty = true;
    }

    /// Where a scroll offset is in a new layout: at the same fraction of the
    /// page if the width changed.
    fn moved_scroll(old: &LayoutInfo, new: &LayoutInfo, (x, y): (f32, f32)) -> (f32, f32) {
        let y = if old.viewport.width == new.viewport.width || old.content.1 <= 0.0 {
            y
        } else {
            y * new.content.1 / old.content.1
        };
        Scroll::at(x, y, limits(new)).offset()
    }

    // ----- tiles -----

    /// Takes painted tiles and shows a new page or layout once it is complete.
    fn collect_tiles(&mut self, now: Instant) {
        let area = self.page_area();
        let Some(t) = self.tabs.get(self.active) else {
            return;
        };
        let mut views: Vec<(u64, PxRect)> = Vec::with_capacity(3);
        let mut new = Vec::new();
        let mut shown_layout = 0;
        if let Some(s) = &t.shown {
            shown_layout = s.info.layout;
            views.push((s.info.layout, view_of(&s.info, s.scroll.offset(), area)));
            if let Some(n) = &s.next {
                views.push((
                    n.layout,
                    view_of(n, Self::moved_scroll(&s.info, n, s.scroll.offset()), area),
                ));
            }
            new.append(&mut s.page.take_tiles());
        }
        if let Some(l) = &t.loading {
            if let Some(i) = &l.info {
                views.push((i.layout, view_of(i, l.scroll, area)));
            }
            new.append(&mut l.page.take_tiles());
        }
        let waiting = |i: &Option<Box<LayoutInfo>>| i.is_some();
        let candidate = t.shown.as_ref().is_some_and(|s| waiting(&s.next))
            || t.loading.as_ref().is_some_and(|l| waiting(&l.info));
        if new.is_empty() && !candidate {
            return;
        }
        for (key, tile) in new {
            let Some((_, view)) = views.iter().find(|(l, _)| *l == key.layout) else {
                continue;
            };
            let on_screen = key.layout == shown_layout && self.missing > 0;
            self.dirty |= self.tiles.insert(key, tile, *view) && on_screen;
        }
        let complete = |info: &LayoutInfo, scroll| {
            visible(view_of(info, scroll, area), info.content_px, info.layout)
                .iter()
                .all(|k| self.tiles.contains(k))
        };
        let commit = t
            .loading
            .as_ref()
            .and_then(|l| l.info.as_ref().map(|i| complete(i, l.scroll)))
            == Some(true);
        let adopt = t.shown.as_ref().and_then(|s| {
            let n = s.next.as_ref()?;
            Some(complete(
                n,
                Self::moved_scroll(&s.info, n, s.scroll.offset()),
            ))
        }) == Some(true);
        if commit {
            self.commit(self.active, now);
        } else if adopt {
            self.adopt_layout(self.active);
        }
        if commit || adopt {
            self.refresh_tiles();
        }
    }

    /// Drops tiles that are no longer useful and asks for those that are missing.
    fn refresh_tiles(&mut self) {
        let area = self.page_area();
        let Some(t) = self.tabs.get(self.active) else {
            return;
        };
        let mut keep: Vec<TileKey> = Vec::new();
        if let Some(l) = &t.loading {
            if let Some(i) = &l.info {
                keep.extend(visible(view_of(i, l.scroll, area), i.content_px, i.layout));
                l.page.want_tiles(self.absent(&keep));
            }
        }
        if let Some(s) = &t.shown {
            let from = keep.len();
            if let Some(n) = &s.next {
                // The page can only paint its newest layout.
                let scroll = Self::moved_scroll(&s.info, n, s.scroll.offset());
                keep.extend(visible(view_of(n, scroll, area), n.content_px, n.layout));
                s.page.want_tiles(self.absent(&keep[from..]));
                keep.extend(visible(
                    view_of(&s.info, s.scroll.offset(), area),
                    s.info.content_px,
                    s.info.layout,
                ));
            } else {
                let view = view_of(&s.info, s.scroll.offset(), area);
                keep.extend(visible(view, s.info.content_px, s.info.layout));
                if self.prefetch {
                    let room = (self.tiles.budget() / tile_cost()).saturating_sub(keep.len());
                    let dir = s.scroll.direction();
                    keep.extend(ahead(view, s.info.content_px, s.info.layout, dir, room));
                }
                s.page.want_tiles(self.absent(&keep[from..]));
            }
        }
        let keep: std::collections::HashSet<TileKey> = keep.into_iter().collect();
        self.tiles.retain(|k| keep.contains(k));
    }

    fn absent(&self, keys: &[TileKey]) -> Vec<TileKey> {
        keys.iter()
            .filter(|k| !self.tiles.contains(k))
            .copied()
            .collect()
    }

    /// The page was scrolled.
    fn after_move(&mut self, now: Instant) {
        self.dirty = true;
        self.prefetch = true;
        self.tidy_at = Some(now + TIDY_DELAY);
        self.refresh_tiles();
        self.ask_hover();
    }

    // ----- input -----

    /// The pointer moved to a point of the window (CSS px).
    pub fn pointer_moved(&mut self, x: f32, y: f32) {
        self.pointer = (x, y);
        if self.selecting {
            let at = self.toolbar.offset_at(&self.edit, x);
            self.edit.place(at, true);
            self.toolbar_dirty = true;
            return;
        }
        let zone = ui::zone_at(self.size.0 as f32 / self.scale, self.tabs.len(), x, y);
        if zone != self.hover {
            self.hover = zone;
            self.toolbar_dirty = true;
        }
        self.ask_hover();
    }

    /// The pointer left the window.
    pub fn pointer_left(&mut self) {
        self.pointer = (-1.0, -1.0);
        self.over_link = false;
        if self.hover.take().is_some() {
            self.toolbar_dirty = true;
        }
    }

    /// The pointer relative to the page area, if it is inside.
    fn page_point(&self) -> Option<(f32, f32)> {
        let (x, y) = self.pointer;
        (x >= 0.0 && y >= ui::HEIGHT).then_some((x, y - ui::HEIGHT))
    }

    fn ask_hover(&mut self) {
        match self.page_point() {
            Some(_) => self.ask_hit(HitPurpose::Hover),
            None => self.over_link = false,
        }
    }

    fn ask_hit(&self, purpose: HitPurpose) {
        if let (Some(point), Some(s)) = (self.page_point(), self.shown()) {
            s.page.ask(Query::Hit {
                point,
                scroll: s.scroll.offset(),
                purpose,
            });
        }
    }

    /// The primary button went down. Returns false if the last tab was closed.
    pub fn pointer_pressed(&mut self, mods: Mods, now: Instant) -> bool {
        self.input_at.get_or_insert(now);
        let (x, y) = self.pointer;
        self.pressed = Some(self.pointer);
        let zone = ui::zone_at(self.size.0 as f32 / self.scale, self.tabs.len(), x, y);
        if zone != Some(Zone::UrlBar) && self.focused {
            self.focused = false;
            self.sync_address();
        }
        match zone {
            Some(Zone::Tab(i)) => self.select_tab(i),
            Some(Zone::CloseTab(i)) => return self.close_tab(i, now),
            Some(Zone::NewTab) => self.open_tab("about:newtab", false, now),
            Some(Zone::Back) => self.traverse(-1, now),
            Some(Zone::Forward) => self.traverse(1, now),
            Some(Zone::Reload) if self.loading() => self.stop(),
            Some(Zone::Reload) => self.reload(now),
            Some(Zone::UrlBar) if self.focused => {
                let at = self.toolbar.offset_at(&self.edit, x);
                self.edit.place(at, mods.shift);
                self.selecting = true;
                self.toolbar_dirty = true;
            }
            Some(Zone::UrlBar) => self.focus_address(),
            None => {}
        }
        true
    }

    /// A button went up: a click if the pointer has not moved. `new_tab` is
    /// for the middle button and for the shortcut modifier.
    pub fn pointer_released(&mut self, new_tab: bool, now: Instant) {
        self.selecting = false;
        let Some((x, y)) = self.pressed.take() else {
            return;
        };
        let near = (x - self.pointer.0).hypot(y - self.pointer.1) < 5.0;
        if near && y >= ui::HEIGHT {
            self.input_at.get_or_insert(now);
            self.ask_hit(if new_tab {
                HitPurpose::ClickNewTab
            } else {
                HitPurpose::Click
            });
        }
    }

    /// The middle button went down.
    pub fn middle_pressed(&mut self) {
        self.pressed = Some(self.pointer);
    }

    /// Trackpad movement in CSS px; positive is further down the page.
    pub fn scroll_pixels(&mut self, dx: f32, dy: f32, now: Instant) {
        self.input_at.get_or_insert(now);
        if self.shown_mut().is_some_and(|s| s.scroll.by(dx, dy)) {
            self.after_move(now);
        }
    }

    /// Wheel notches; positive is further down the page.
    pub fn scroll_lines(&mut self, dx: f32, dy: f32, now: Instant) {
        self.input_at.get_or_insert(now);
        if let Some(s) = self.shown_mut() {
            s.scroll.ease_by(dx * LINE, dy * LINE, now);
        }
    }

    /// Scrolls at a constant speed (CSS px per second), for measurements.
    pub fn glide(&mut self, dy: f32, speed: f32, now: Instant) {
        if let Some(s) = self.shown_mut() {
            s.scroll.glide(dy, speed, now);
        }
    }

    /// Scrolls to a vertical offset at once.
    pub fn scroll_to(&mut self, y: f32, now: Instant) {
        if let Some(s) = self.shown_mut() {
            let x = s.scroll.offset().0;
            s.scroll.jump(x, y);
            self.after_move(now);
        }
    }

    fn focus_address(&mut self) {
        self.focused = true;
        self.edit.select_all();
        self.toolbar_dirty = true;
    }

    /// A key press. Returns false if the last tab was closed.
    pub fn key(&mut self, key: &Key, mods: Mods, now: Instant) -> bool {
        self.input_at.get_or_insert(now);
        if let Some(open) = self.shortcut(key, mods, now) {
            return open;
        }
        if self.focused {
            self.edit_key(key, mods, now);
        } else {
            self.page_key(key, mods, now);
        }
        true
    }

    /// Keys that work everywhere. `None` if the key is none of them.
    fn shortcut(&mut self, key: &Key, mods: Mods, now: Instant) -> Option<bool> {
        let count = self.tabs.len().max(1);
        match key {
            Key::F(5) => self.reload(now),
            Key::F(12) => {
                self.panel_on = !self.panel_on;
                self.panel = None;
                self.dirty = true;
            }
            Key::Tab if mods.ctrl => {
                let step = if mods.shift { count - 1 } else { 1 };
                self.select_tab((self.active + step) % count);
            }
            Key::Left if mods.alt && !self.focused => self.traverse(-1, now),
            Key::Right if mods.alt && !self.focused => self.traverse(1, now),
            Key::Text(t) if mods.primary() && !mods.alt => match t.to_lowercase().as_str() {
                "l" => self.focus_address(),
                "t" => self.open_tab("about:newtab", false, now),
                "w" => return Some(self.close_tab(self.active, now)),
                "r" => self.reload(now),
                "[" => self.traverse(-1, now),
                "]" => self.traverse(1, now),
                "d" => return self.shortcut(&Key::F(12), Mods::default(), now),
                d if matches!(d.as_bytes(), [b'1'..=b'8']) => {
                    self.select_tab((d.as_bytes()[0] - b'1') as usize)
                }
                "9" => self.select_tab(count - 1),
                _ => return None,
            },
            _ => return None,
        }
        Some(true)
    }

    fn edit_key(&mut self, key: &Key, mods: Mods, now: Instant) {
        let word = mods.word();
        let line = cfg!(target_os = "macos") && mods.meta;
        let left = if line {
            Motion::Start
        } else if word {
            Motion::WordLeft
        } else {
            Motion::Left
        };
        let right = if line {
            Motion::End
        } else if word {
            Motion::WordRight
        } else {
            Motion::Right
        };
        match key {
            Key::Text(t) if mods.primary() => match t.to_lowercase().as_str() {
                "a" => self.edit.select_all(),
                "c" => clipboard::write(self.edit.selected()),
                "x" => {
                    clipboard::write(self.edit.selected());
                    self.edit.insert("");
                }
                "v" => self.edit.insert(&clipboard::read()),
                _ => {}
            },
            Key::Text(t) if !mods.ctrl => self.edit.insert(t),
            Key::Enter => {
                if let Some(url) = interpret(self.edit.text(), &self.options.search_url) {
                    self.navigate(&url, now);
                }
            }
            Key::Escape => {
                self.focused = false;
                self.sync_address();
            }
            Key::Backspace => self.edit.delete(left),
            Key::Delete => self.edit.delete(right),
            Key::Left => self.edit.move_caret(left, mods.shift),
            Key::Right => self.edit.move_caret(right, mods.shift),
            Key::Home | Key::Up => self.edit.move_caret(Motion::Start, mods.shift),
            Key::End | Key::Down => self.edit.move_caret(Motion::End, mods.shift),
            _ => {}
        }
        self.toolbar_dirty = true;
    }

    fn page_key(&mut self, key: &Key, mods: Mods, now: Instant) {
        if *key == Key::Escape && self.loading() {
            return self.stop();
        }
        let Some(s) = self.shown_mut() else { return };
        // Keep some of the old view in sight.
        let page = (s.info.viewport.height * 0.875).max(LINE);
        let x = s.scroll.offset().0;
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
            Key::Up => s.scroll.ease_by(0.0, -LINE, now),
            Key::Down => s.scroll.ease_by(0.0, LINE, now),
            Key::Left => s.scroll.ease_by(-LINE, 0.0, now),
            Key::Right => s.scroll.ease_by(LINE, 0.0, now),
            _ => {}
        }
    }

    /// Asks where the first link is whose text or address contains `text`;
    /// [`take_found_link`](Self::take_found_link) has the answer later.
    pub fn find_link(&mut self, text: &str) {
        self.found_link = None;
        if let Some(s) = self.shown() {
            s.page.ask(Query::FindLink(text.to_owned()));
        }
    }

    /// The answer to [`find_link`](Self::find_link) in page coordinates, once it is there.
    pub fn take_found_link(&mut self) -> Option<Option<Rect>> {
        self.found_link.take()
    }

    // ----- drawing -----

    /// Composes the window contents. `pixels` has the size of the window.
    pub fn draw(&mut self, pixels: &mut [u32], now: Instant) {
        let (w, h) = self.size;
        if pixels.len() != w as usize * h as usize {
            return;
        }
        if std::mem::take(&mut self.toolbar_dirty) {
            let titles: Vec<String> = self.tabs.iter().map(Tab::title).collect();
            let history = self.tab().map(|t| (t.history.position(), &t.history));
            let can = |d| history.is_some_and(|(at, h)| h.offset(at, d).is_some());
            let (back, forward) = (can(-1), can(1));
            let state = ui::State {
                tabs: &titles,
                active: self.active,
                back,
                forward,
                loading: self.loading(),
                edit: &self.edit,
                focused: self.focused,
                hover: self.hover,
            };
            self.toolbar.draw(&state, w, self.scale);
        }
        self.dirty = false;
        let area = self.page_area();
        let mut f = Frame {
            pixels,
            width: w as i32,
            height: h as i32,
        };
        let bounds = f.bounds();

        self.missing = 0;
        match self.tabs.get(self.active).and_then(|t| t.shown.as_ref()) {
            Some(s) => {
                let view = view_of(&s.info, s.scroll.offset(), area);
                let i = &s.info;
                self.missing = compose_page(
                    &mut f,
                    area,
                    &self.tiles,
                    i.layout,
                    i.content_px,
                    (view.x, view.y),
                    i.background,
                );
                for l in &i.fixed {
                    f.blend(
                        area.x + l.rect.x,
                        area.y + l.rect.y,
                        &l.pixels,
                        l.rect.w as u32,
                        area,
                    );
                }
                if let Some(bar) = scrollbar(area, view.y, i.content_px.1 as i32, self.scale) {
                    f.blend_rect(bar, area, 0x7030_3030);
                }
            }
            None => f.fill(area, bounds, 0xffff_ffff),
        }

        let (toolbar, size) = self.toolbar.pixels();
        f.copy(0, 0, toolbar, size.0, bounds);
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
            let bar = PxRect::new(0, area.y - height, (w as f32 * part) as i32, height);
            f.fill(bar, bounds, 0xff1a_73e8);
        }

        if self.panel_on {
            if self
                .panel
                .as_ref()
                .is_none_or(|p| now.saturating_duration_since(p.drawn) > Duration::from_millis(250))
            {
                let (pixels, size) = self.toolbar.panel(&self.panel_lines(), self.scale);
                self.panel = Some(Panel {
                    pixels,
                    size,
                    drawn: now,
                });
            }
            if let Some(p) = &self.panel {
                let gap = (12.0 * self.scale) as i32;
                f.blend(
                    area.w - p.size.0 as i32 - gap,
                    area.y + gap,
                    &p.pixels,
                    p.size.0,
                    area,
                );
            }
        }
    }

    /// Records the times of the frame that [`draw`](Self::draw) composed.
    pub fn frame_done(&mut self, started: Instant, presented: Instant, period: Duration) {
        let sample = FrameSample {
            started,
            presented,
            missing_tiles: self.missing,
            moving: self.moving(),
            input: self.input_at.take(),
        };
        self.stats.record(sample, period);
    }

    fn panel_lines(&self) -> Vec<String> {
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
                mb(self.tiles.budget()),
                self.tiles.len()
            ),
            format!("HTTP cache {:.1} MB", mb(self.shared.client.memory_usage())),
        ];
        for (i, t) in self.tab_memory().into_iter().enumerate() {
            let title: String = t.title.chars().take(28).collect();
            let mark = if i == self.active { "*" } else { " " };
            out.push(format!(
                "{mark}{} {title}: {:.1} MB",
                i + 1,
                mb(t.page.total() + t.tiles)
            ));
        }
        out
    }
}

/// The scroll indicator at the right edge.
fn scrollbar(area: PxRect, top: i32, content: i32, scale: f32) -> Option<PxRect> {
    if content <= area.h {
        return None;
    }
    let px = |v: f32| (v * scale).round() as i32;
    let track = area.h - px(4.0);
    let len = ((i64::from(track) * i64::from(area.h) / i64::from(content)) as i32)
        .max(px(28.0))
        .min(track);
    let range = i64::from(content - area.h);
    let at = (i64::from(track - len) * i64::from(top) / range) as i32;
    Some(PxRect::new(
        area.w - px(8.0),
        area.y + px(2.0) + at,
        px(6.0),
        len,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrollbar_spans_the_track() {
        let area = PxRect::new(0, 74, 1000, 600);
        assert!(scrollbar(area, 0, 600, 1.0).is_none());
        let top = scrollbar(area, 0, 60_000, 1.0).unwrap();
        assert_eq!((top.y, top.h), (76, 28));
        let end = scrollbar(area, 59_400, 60_000, 1.0).unwrap();
        assert_eq!(end.y + end.h, 74 + 600 - 2);
    }

    #[test]
    fn documents_ignore_fragments() {
        assert_eq!(document_url("https://a.test/x#y"), "https://a.test/x");
    }
}
