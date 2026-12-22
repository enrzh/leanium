//! A page on its own thread.
//!
//! [`lean_shell::LoadedPage`] and [`LayoutResult`] cannot leave the thread that
//! made them, so each navigation gets a thread that loads the page, lays it out
//! and then serves it: painting tiles, answering hit tests, laying out again
//! for another window size. It sleeps on a condition variable when there is
//! nothing to do and ends when its [`PageHandle`] is dropped.
//!
//! The UI thread only ever takes the mailbox lock, which is held for a few
//! instructions; it never waits for the page.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use lean_dom::{atoms as a, Document, NodeId};
use lean_layout::{layout_document, LayoutResult, ResolvedImage, Size};
use lean_net::Client;
use lean_paint::{render_region, Color, DeviceRect, DisplayList, FontContext, Rect};
use lean_shell::{style, LoadOptions, LoadedImage, LoadedPage, PageLoader, Viewport};
use lean_style::{Display, Position, StyleMap, Url};

use crate::fixed;
use crate::links::Links;
use crate::pages;
use crate::threads::{Fonts, Threads};
use crate::tiles::{tile_size, to_argb, PxRect, Tile, TileKey, TILE};

/// Identifies a loaded document; unique in the process.
pub type PageId = u64;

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
    /// Load `<img>` and background images.
    pub load_images: bool,
}

/// Called on a page thread after it has posted events or tiles.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// Part of the page that does not scroll (`position: fixed`), painted.
pub struct FixedLayer {
    /// Position in the page area, in device pixels.
    pub rect: PxRect,
    /// Premultiplied `0xAARRGGBB` rows.
    pub pixels: Box<[u32]>,
}

/// Bytes a page holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PageMemory {
    /// The document.
    pub dom: usize,
    /// Computed styles.
    pub styles: usize,
    /// Boxes, lines, link areas and shaped text.
    pub layout: usize,
    /// Image files as downloaded.
    pub images_encoded: usize,
    /// Decoded image pixels.
    pub images_decoded: usize,
    /// Glyphs and font tables, without the index of the system fonts.
    pub fonts: usize,
}

impl PageMemory {
    /// Sum of all parts.
    pub fn total(&self) -> usize {
        self.dom
            + self.styles
            + self.layout
            + self.images_encoded
            + self.images_decoded
            + self.fonts
    }
}

/// A finished layout.
pub struct LayoutInfo {
    /// Its id, used in [`TileKey::layout`].
    pub layout: u64,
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
    /// The title, or an empty string.
    pub title: String,
    /// Where the fragment of the URL leads.
    pub anchor: Option<f32>,
    /// The document could not be loaded; this is the error page.
    pub failed: bool,
    /// Style and layout time.
    pub time: Duration,
}

/// Why a hit test was asked for; returned with the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitPurpose {
    /// The pointer moved.
    Hover,
    /// Follow the link.
    Click,
    /// Follow the link in a new tab.
    ClickNewTab,
}

/// What a page reports.
pub enum PageEvent {
    /// The document is loaded; layout follows.
    Loaded,
    /// A layout is ready to be painted.
    Layout(Box<LayoutInfo>),
    /// The link at a point.
    Hit {
        /// From the question.
        purpose: HitPurpose,
        /// `href` as written.
        href: Option<String>,
    },
    /// Answer to [`Query::Anchor`].
    Anchor {
        /// The fragment.
        fragment: String,
        /// Its vertical position in CSS px.
        y: Option<f32>,
    },
    /// Answer to [`Query::FindLink`].
    LinkRect(Option<Rect>),
    /// New memory figures.
    Memory(PageMemory),
}

/// Questions to a page.
pub enum Query {
    /// Which link is at `point` of the viewport at this scroll offset (CSS px)?
    Hit {
        /// Point in the page area.
        point: (f32, f32),
        /// Scroll offset.
        scroll: (f32, f32),
        /// Passed back.
        purpose: HitPurpose,
    },
    /// Where is the element with this id or name?
    Anchor(String),
    /// Where is the first link whose text or `href` contains this?
    FindLink(String),
}

/// Receives events of all pages.
pub type Inbox = Arc<Mutex<VecDeque<(PageId, PageEvent)>>>;

#[derive(Default)]
struct State {
    quit: bool,
    relayout: Option<Viewport>,
    visible: Option<bool>,
    queries: VecDeque<Query>,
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

/// The UI thread's end of a page. Dropping it ends the page; a load still in
/// progress is abandoned (its thread ends when the current fetch returns).
pub struct PageHandle {
    /// Identifies events of this page.
    pub id: PageId,
    mailbox: Arc<Mailbox>,
}

impl Drop for PageHandle {
    fn drop(&mut self) {
        let mut s = self.mailbox.lock();
        *s = State {
            quit: true,
            ..State::default()
        };
        drop(s);
        self.mailbox.wake.notify_one();
    }
}

impl PageHandle {
    /// Starts loading a page. `visible` is false for a background tab, which
    /// gives up its caches right after layout.
    pub fn load(
        shared: &Arc<Shared>,
        url: &str,
        viewport: Viewport,
        visible: bool,
        inbox: &Inbox,
        waker: &Waker,
    ) -> PageHandle {
        let id = next_id();
        let mailbox = Arc::new(Mailbox::default());
        let post = Post {
            id,
            inbox: inbox.clone(),
            waker: waker.clone(),
        };
        let (sh, url, mb) = (shared.clone(), url.to_owned(), mailbox.clone());
        let failed = post.clone();
        let thread = shared
            .threads
            .run(move |fonts| run(sh, &url, viewport, visible, mb, post, fonts));
        if thread.is_err() {
            // Out of threads: nothing will arrive. Report an empty page.
            failed.send(PageEvent::Loaded);
        }
        PageHandle { id, mailbox }
    }

    fn update(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.mailbox.lock());
        self.mailbox.wake.notify_one();
    }

    /// Asks for a layout for another viewport. Only the latest request counts.
    pub fn relayout(&self, viewport: Viewport) {
        self.update(|s| s.relayout = Some(viewport));
    }

    /// Tells the page whether its tab is active.
    pub fn set_visible(&self, visible: bool) {
        self.update(|s| {
            s.visible = Some(visible);
            s.wanted.clear();
            s.ready.clear();
        });
    }

    /// Asks a question. A new hover question replaces an unanswered one.
    pub fn ask(&self, query: Query) {
        self.update(|s| {
            if matches!(
                query,
                Query::Hit {
                    purpose: HitPurpose::Hover,
                    ..
                }
            ) {
                s.queries.retain(|q| {
                    !matches!(
                        q,
                        Query::Hit {
                            purpose: HitPurpose::Hover,
                            ..
                        }
                    )
                });
            }
            s.queries.push_back(query);
        });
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

enum Job {
    Quit,
    Visible(bool),
    Relayout(Viewport),
    Query(Query),
    Tile(TileKey),
}

/// The next job by urgency, or `None` if there is none.
fn next_job(s: &mut State) -> Option<Job> {
    if s.quit {
        return Some(Job::Quit);
    }
    if let Some(v) = s.visible.take() {
        return Some(Job::Visible(v));
    }
    if let Some(q) = s.queries.pop_front() {
        return Some(Job::Query(q));
    }
    if let Some(v) = s.relayout.take() {
        return Some(Job::Relayout(v));
    }
    let key = s.wanted.pop_front()?;
    s.busy = Some(key);
    Some(Job::Tile(key))
}

/// Resolves images of the page for layout.
struct PageImages<'a>(&'a LoadedPage);

impl lean_layout::ImageResolver for PageImages<'_> {
    fn element_image(&self, _: &Document, element: NodeId) -> Option<ResolvedImage> {
        self.0.images.for_node(element).map(resolved)
    }
    fn url_image(&self, url: &str) -> Option<ResolvedImage> {
        self.0.images.get(url).map(resolved)
    }
}

fn resolved(image: &LoadedImage) -> ResolvedImage {
    ResolvedImage {
        id: image.id,
        size: Size::new(image.width as f32, image.height as f32),
    }
}

/// Loads `url`, or the page that explains why it could not be loaded.
fn load(shared: &Shared, url: &str, viewport: Viewport) -> Option<(LoadedPage, bool)> {
    let loader = PageLoader::with_client(shared.client.clone());
    let opts = LoadOptions {
        viewport,
        load_images: shared.load_images,
        ..LoadOptions::default()
    };
    let special = pages::builtin(url);
    match loader.load(special.as_deref().unwrap_or(url), &opts) {
        Ok(page) => Some((page, false)),
        Err(e) => {
            let page = pages::error(url, &e.to_string());
            loader.load(&page, &opts).ok().map(|p| (p, true))
        }
    }
}

fn run(
    shared: Arc<Shared>,
    url: &str,
    viewport: Viewport,
    visible: bool,
    mailbox: Arc<Mailbox>,
    post: Post,
    fonts: &mut Fonts,
) {
    let Some((page, failed)) = load(&shared, url, viewport) else {
        return;
    };
    if mailbox.lock().quit {
        return;
    }
    post.send(PageEvent::Loaded);
    let builtin = failed || pages::builtin(url).is_some();
    let mut shown = if builtin {
        url.to_owned()
    } else {
        page.url.to_string()
    };
    if let (false, Some((_, fragment))) = (shown.contains('#'), url.split_once('#')) {
        // The fragment is not sent to the server and may be missing after a redirect.
        shown = format!("{shown}#{fragment}");
    }
    let mut w = Worker {
        title: page.title().unwrap_or_default(),
        page,
        url: shown,
        failed,
        post,
        mailbox,
        visible,
        fonts,
        styles: None,
        laid: None,
        links: Links::default(),
        row: None,
        report: true,
    };
    let latest = w.mailbox.lock().relayout.take();
    w.layout(latest.unwrap_or(viewport));
    w.serve();
}

/// The current layout.
struct Laid {
    id: u64,
    result: LayoutResult,
    scale: f32,
    content_px: (u32, u32),
    /// The page has boxes that do not scroll; see [`fixed`].
    fixed: bool,
}

struct Worker<'a> {
    page: LoadedPage,
    title: String,
    url: String,
    failed: bool,
    post: Post,
    mailbox: Arc<Mailbox>,
    visible: bool,
    /// Belongs to the thread. Dropped while the page is in the background.
    fonts: &'a mut Fonts,
    /// Kept until the links are collected.
    styles: Option<StyleMap>,
    laid: Option<Laid>,
    links: Links,
    /// The display list of the row of tiles painted last.
    row: Option<(u64, u32, DisplayList)>,
    /// Memory figures changed since they were last sent.
    report: bool,
}

impl Worker<'_> {
    fn serve(&mut self) {
        let mailbox = self.mailbox.clone();
        loop {
            let job = next_job(&mut mailbox.lock());
            match job {
                Some(Job::Quit) => return,
                Some(job) => self.work(job),
                None => {
                    if self.collect_links() {
                        continue;
                    }
                    self.rest();
                    let mut s = mailbox.lock();
                    loop {
                        if s.quit {
                            return;
                        }
                        if s.visible.is_some()
                            || s.relayout.is_some()
                            || !s.queries.is_empty()
                            || !s.wanted.is_empty()
                        {
                            break;
                        }
                        s = mailbox.wake.wait(s).unwrap_or_else(|e| e.into_inner());
                    }
                }
            }
        }
    }

    /// Does a slice of link collection. Returns whether it did anything.
    fn collect_links(&mut self) -> bool {
        let (Some(styles), Some(laid)) = (&self.styles, &self.laid) else {
            return false;
        };
        let slice = Instant::now() + Duration::from_millis(3);
        if self
            .links
            .collect(&self.page.document, styles, &laid.result, slice)
        {
            self.styles = None;
            self.report = true;
        }
        true
    }

    /// Before sleeping: sends memory figures.
    fn rest(&mut self) {
        self.row = None;
        if !self.visible && self.fonts.is_some() {
            // A question was answered in the background.
            self.freeze();
        }
        if std::mem::take(&mut self.report) {
            self.post.send(PageEvent::Memory(self.memory()));
        }
    }

    fn memory(&self) -> PageMemory {
        let images = self.page.images.store.memory_usage();
        PageMemory {
            dom: self.page.document.memory_usage().total(),
            styles: self.styles.as_ref().map_or(0, |s| s.memory_usage().total()),
            layout: self.laid.as_ref().map_or(0, |l| l.result.memory_usage())
                + self.links.memory_usage(),
            images_encoded: images.encoded_bytes,
            images_decoded: images.decoded_bytes,
            fonts: self.fonts.as_ref().map_or(0, |f| {
                let m = f.memory_usage();
                m.registered_font_bytes + m.glyph_cache_bytes + m.lookup_bytes
            }),
        }
    }

    fn work(&mut self, job: Job) {
        match job {
            Job::Quit => {}
            Job::Visible(v) => {
                self.visible = v;
                if !v {
                    self.freeze();
                }
            }
            Job::Relayout(v) => self.layout(v),
            Job::Query(q) => self.answer(q),
            Job::Tile(key) => {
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
                }
                self.report = true;
            }
        }
    }

    /// Drops everything that can be made again: decoded images, shaped text.
    /// The document and its layout stay.
    fn freeze(&mut self) {
        self.row = None;
        *self.fonts = None;
        self.page.images.store.purge_decoded();
        if let Some(l) = &self.laid {
            l.result.purge_caches();
        }
        lean_sys::release_free_memory();
        self.report = true;
    }

    /// The font context, created if there is none. Shaped text refers to fonts
    /// of the old one then; [`freeze`](Self::freeze) has dropped it.
    fn need_fonts(&mut self) {
        self.fonts.get_or_insert_with(FontContext::new);
    }

    fn layout(&mut self, viewport: Viewport) {
        let started = Instant::now();
        self.row = None;
        self.laid = None;
        self.need_fonts();
        let Some(fonts) = self.fonts.as_ref() else {
            return;
        };
        let styles = style(&self.page, viewport);
        let size = Size::new(viewport.width, viewport.height);
        let result = layout_document(
            &self.page.document,
            &styles,
            fonts,
            &PageImages(&self.page),
            size,
        );
        let time = started.elapsed();

        let scale = viewport.device_pixel_ratio;
        let content = result.content_size();
        let px = |v: f32, view: f32| (v.max(view) * scale).round().clamp(1.0, 16_000_000.0) as u32;
        let content_px = (
            px(content.width, viewport.width),
            px(content.height, viewport.height),
        );
        let c = result.canvas_color();
        let boxes = fixed_boxes(&self.page.document, &styles, &result);
        let layers = fixed::paint(&result, fonts, &self.page.images.store, &boxes, viewport)
            .into_iter()
            .map(|(rect, pixmap)| FixedLayer {
                rect,
                pixels: to_argb(&pixmap),
            })
            .collect();
        let fragment = self.url.split_once('#').map(|(_, f)| f.to_owned());
        let laid = Laid {
            id: next_id(),
            result,
            scale,
            content_px,
            fixed: !boxes.is_empty(),
        };
        let info = LayoutInfo {
            layout: laid.id,
            viewport,
            content: (
                content.width.max(viewport.width),
                content.height.max(viewport.height),
            ),
            content_px,
            background: u32::from_be_bytes([255, c.r, c.g, c.b]),
            fixed: layers,
            url: self.url.clone(),
            title: self.title.clone(),
            anchor: fragment.and_then(|f| anchor(&self.page.document, &laid.result, &f)),
            failed: self.failed,
            time,
        };
        self.laid = Some(laid);
        self.links = Links::default();
        self.styles = Some(styles);
        self.report = true;
        if !self.visible {
            self.freeze();
        }
        self.post.send(PageEvent::Layout(Box::new(info)));
    }

    fn paint(&mut self, key: TileKey) -> Option<Tile> {
        self.need_fonts();
        let laid = self.laid.as_ref().filter(|l| l.id == key.layout)?;
        let fonts = self.fonts.as_ref()?;
        let (width, height) = tile_size(laid.content_px, key.col, key.row);
        let shift = if laid.fixed { fixed::SHIFT } else { 0.0 };
        if self
            .row
            .as_ref()
            .is_none_or(|(l, r, _)| (*l, *r) != (key.layout, key.row))
        {
            // One list serves the whole row of tiles.
            let y = (key.row * TILE) as f32 / laid.scale;
            let w = laid.content_px.0 as f32 / laid.scale;
            let visible = Rect::new(-shift, y, w + shift, height as f32 / laid.scale);
            self.row = Some((
                key.layout,
                key.row,
                laid.result.display_list(fonts, visible),
            ));
        }
        let (_, _, list) = self.row.as_ref()?;
        let region = DeviceRect {
            x: (key.col * TILE) as i32 + (shift * laid.scale).round() as i32,
            y: 0,
            width,
            height,
        };
        let pixmap = render_region(
            list,
            &self.page.images.store,
            fonts,
            laid.scale,
            Color::WHITE,
            region,
        )
        .ok()?;
        Some(Tile::new(&pixmap))
    }

    fn answer(&mut self, query: Query) {
        while !self.links.complete() && self.collect_links() {}
        self.need_fonts();
        let doc = &self.page.document;
        let (Some(laid), Some(fonts)) = (&self.laid, self.fonts.as_ref()) else {
            return;
        };
        let event = match query {
            Query::Hit {
                point,
                scroll,
                purpose,
            } => PageEvent::Hit {
                purpose,
                href: self
                    .links
                    .hit(&laid.result, fonts, point, scroll)
                    .and_then(|n| doc.attr(n, a::HREF))
                    .and_then(|href| {
                        crate::urlbar::resolve_link(&self.page.url, &self.page.base_url, href)
                    })
                    .map(|u: Url| u.into()),
            },
            Query::Anchor(fragment) => PageEvent::Anchor {
                y: anchor(doc, &laid.result, &fragment),
                fragment,
            },
            Query::FindLink(text) => PageEvent::LinkRect(
                self.links
                    .nodes()
                    .find(|&n| {
                        doc.attr(n, a::HREF).is_some_and(|h| h.contains(&text))
                            || doc.text_content(n).contains(&text)
                    })
                    .and_then(|n| self.links.rect_of(n)),
            ),
        };
        self.post.send(event);
    }
}

/// Viewport rectangles of the outermost `position: fixed` elements.
fn fixed_boxes(doc: &Document, styles: &StyleMap, layout: &LayoutResult) -> Vec<Rect> {
    let is_fixed = |st: &lean_style::ComputedStyle| st.layout.position == Position::Fixed;
    if !styles.styles().iter().any(|s| is_fixed(s)) {
        return Vec::new();
    }
    doc.descendants(doc.root())
        .filter(|&n| {
            styles
                .get(n)
                .is_some_and(|s| is_fixed(s) && s.layout.display != Display::None)
        })
        .filter_map(|n| layout.node_rect(n))
        .collect()
}

/// Where a URL fragment leads: the element with that id, or `<a name>`.
fn anchor(doc: &Document, layout: &LayoutResult, fragment: &str) -> Option<f32> {
    if fragment.is_empty() {
        return Some(0.0);
    }
    let decoded = pages::percent_decode(fragment);
    let find = |name: &str| {
        let id = doc.atom(name);
        doc.descendants(doc.root()).find(|&n| {
            id.is_some() && doc.id(n) == id
                || doc.tag(n) == Some(a::A) && doc.attr(n, a::NAME) == Some(name)
        })
    };
    let node = find(fragment).or_else(|| find(&decoded));
    match node {
        // An empty or hidden anchor has no box: use the next element that has one.
        Some(n) => std::iter::once(n)
            .chain(doc.ancestors(n))
            .find_map(|n| layout.node_rect(n))
            .map(|r| r.y),
        None => decoded.eq_ignore_ascii_case("top").then_some(0.0),
    }
}
