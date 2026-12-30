//! What scripts can ask of the shell: requests, the console, and questions
//! about style and layout.

use std::cell::{Ref, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lean_dom::{Document, NodeId};
use lean_js::{
    AnimationClock, AnimationComposite, AnimationInfo, AnimationKeyframe, AnimationNumber, AnimationRequest, AnimationTiming, CssValue, MediaId, MediaRequest, MediaSupport, SourceAnswer,
    SourceOrder,
};
use lean_js::{ChosenFile, Databases, FrameInit, HostArg, ImageRequest, ImageState, InputFile, JsValue};
use lean_net::Profile;
use lean_js::{
    BroadcastGroup, CanvasCommand, CanvasFont, CanvasId, CanvasTextMetrics, GlAnswer, GlAttributes, GlData, ClipArea, CodeCache, CodeCacheKey, ContentCheck, FontOrder, FoundFont, DomView, ElementLayout, FetchMode, FetchOptions, FetchRequest,
    JsError, JsErrorKind, JsHost, LinkSheet, LogLevel, ResponseInfo, ScrollBehavior, ScrollBox, ScrollIntoView, ServiceNote, SocketMessage, SocketRequest, Waker,
    WorkerRequest, WorkerScriptKind, TopLayerKind, TrustedTypes, UserState, WriteOutcome,
};
use lean_layout::{LayoutResult, Size, Updated};
use lean_mem::{Codec, CompressedStr, HotBlocks};
use lean_paint::{unpack_font, FontContext, ImageStore, Point};
use lean_style::{Adopted, ElementState, ElementStates, MediaQueryList, SheetCache, SheetSet, StyleChange, StyleContext, StyleMap, Url};

use crate::canvas::{self, CanvasFonts, Canvases, SharedCanvases, DRAW_WAIT};
use crate::clock::Clock;
use crate::places::{Places, Scrolls};
use crate::codestore::SiteCode;
use crate::computed::{computed_value, is_sized, other_value, tracks};
use crate::link_sheets::LinkSheets;
use crate::script_fonts::ScriptFonts;
use crate::css::{names_fonts, sheet_signature, sheets_from_cache, CssCache, FromCache};
use crate::feed::Feed;
use crate::web_moves::{css_value, Captured, Scripted};
use crate::web_storage::{WebStorage, Whose};
use crate::far::guests::guest_of;
use crate::frames::{blank, Asker, BlankOrigin, Goal, Step, Whom};
use crate::session::files::Chosen;
use crate::session::forms::{self, Submission};
use crate::session::{Cancel, Navigation};
use crate::frames::{windows, Frames, Place};
use crate::images::{self, body_of, font_job, Asset, Tried};
use crate::incremental::Look;
use crate::media::MediaOrder;
use crate::calls::Calls;
use crate::tracks::Tracks;
use crate::web_audio::{Tap, WebAudio};
use crate::mse::Stock;
use crate::page::ResourceError;
use crate::past::Past;
use crate::pictures::{self, Asks, Pictures};
use crate::pool::{fetch_one, Wake};
use crate::pseudo_values;
use crate::scripts::{Patience, SocketOrder};
use crate::security::{document_of, Destination, PageSecurity, ScriptContext};
use crate::shadow::{Scoped, Sheets};

/// A page is not finished while it waits for the answer to a request, but no
/// longer than this for one made by `fetch` or `XMLHttpRequest`: some are
/// answered when something happens. See [`Patience`].
const FETCH_PATIENCE: Patience = Patience::Until(Duration::from_millis(1500));
/// The same if script cannot read the answer (`no-cors`).
const BLIND_PATIENCE: Patience = Patience::Until(Duration::from_millis(250));
/// Different messages kept for the report.
const MAX_MESSAGES: usize = 200;

/// Time spent on answering what scripts ask about style and layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayoutCost {
    /// Style, or restyling what changed.
    pub restyle: Duration,
    /// Layout, or updating it.
    pub layout: Duration,
    /// Styling and laying out again what is in size containers.
    pub containers: Duration,
}

/// Rings on any thread when something has arrived for the scripts of a page: a
/// message of a worker, another page or a WebSocket, or the answer to a request.
#[derive(Clone, Default)]
pub(crate) struct Bell {
    /// For the driver, if it waits for something. The same that ends its waits
    /// for the network.
    pub wake: Wake,
    rung: Arc<AtomicBool>,
    outer: Arc<Mutex<Option<Waker>>>,
}

impl Bell {
    /// Something has arrived.
    pub fn ring(&self) {
        self.rung.store(true, Ordering::Release);
        self.wake.wake();
        let outer = self.outer.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(outer) = outer {
            outer();
        }
    }

    /// One that only calls somebody.
    pub fn of(waker: Waker) -> Bell {
        let bell = Bell::default();
        bell.set_outer(waker);
        bell
    }

    /// Whether it has rung since the last [`hush`](Self::hush).
    pub fn has_rung(&self) -> bool {
        self.rung.load(Ordering::Acquire)
    }

    /// Forgets that it has rung, and says whether it had. To be called before
    /// looking for messages.
    pub fn hush(&self) -> bool {
        self.rung.swap(false, Ordering::AcqRel)
    }

    /// Whether anyone hears it who does not look by himself.
    pub fn has_outer(&self) -> bool {
        self.outer.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    /// Has the owner of the page called too.
    pub fn set_outer(&self, waker: Waker) {
        *self.outer.lock().unwrap_or_else(PoisonError::into_inner) = Some(waker);
    }
}

/// What [`Services::bring_up`] is for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Need {
    /// Styles for a renderer, which lays the page out and looks after size
    /// containers by itself.
    Bare,
    Styles,
    Layout,
}

/// Styles and layout, and the versions of the document they belong to.
#[derive(Default)]
pub(crate) struct Boxes {
    pub styles: Option<StyleMap>,
    pub layout: Option<LayoutResult>,
    style_version: u64,
    layout_version: u64,
    look: Look,
    index: crate::places::Index,
}

impl Boxes {
    /// Whether the styles and the layout are those of this version.
    pub fn are_of(&self, version: u64) -> (bool, bool) {
        let styled = self.styles.is_some() && self.style_version == version;
        (styled, self.layout.is_some() && self.layout_version == version)
    }

    /// An element has another picture, which the layout has to know.
    fn arrived(&mut self, node: NodeId) {
        self.look.arrived(node);
        self.layout_version = u64::MAX;
    }
}

/// Players of a document that script feeds at once.
const MAX_STOCKS: usize = 16;

/// Lives in both the host and the script driver.
pub(crate) struct Services {
    pub desktop_visible: bool,
    /// What the document allows. Every host asks here, whether the page is
    /// rendered once or stays open; there is none without it.
    pub page: ScriptContext,
    /// Top-level window messages only.
    pub windows: crate::options::WindowPort,
    pub window_command: u64,
    /// Whom `alert`, `confirm` and `prompt` ask.
    pub dialogs: crate::dialogs::Dialogs,
    pub sheets: SheetSet,
    /// What `sheets` was made from, see [`Services::refresh_sheets`].
    pub signature: u64,
    /// What it was parsed from.
    parsed: SheetCache,
    /// What filter lists hide in the document.
    pub hiding: crate::blocker::Hiding,
    /// Whether everything that `sheets` need was there.
    complete: bool,
    /// The sheets of shadow trees, see [`Services::follow_scopes`], and
    /// whether everything that they need was there.
    pub scoped: Scoped,
    scopes_complete: bool,
    /// What a page that is only captured looks like, without pictures. A page
    /// that stays open has a view of its own.
    pub boxes: Boxes,
    /// Why whole pages were laid out, with counts.
    pub rebuilt: BTreeMap<&'static str, usize>,
    pub css: CssCache,
    /// Which of them script may read, and what it has changed.
    pub links: LinkSheets,
    /// Texts that were taken out of `css` to save memory, by URL.
    packed: Vec<(String, CompressedStr)>,
    /// Those in it that were sent for on a guess and that no element has asked
    /// for: nobody may use them without the checks of [`Loading`].
    ///
    /// [`Loading`]: crate::scripts::loading::Loading
    pub guessed: HashSet<String>,
    /// Counts style sheets that have arrived for elements of the document.
    pub arrivals: u64,
    /// Those of them that `scoped` knows.
    scoped_arrivals: u64,
    /// The parser, while the document is not complete.
    pub feed: Option<Box<Feed>>,
    /// Sub-resources that failed.
    pub errors: Vec<ResourceError>,
    /// Why the document did not arrive completely.
    pub failure: Option<String>,
    /// For the console.
    pub notes: Vec<String>,
    /// Requests of `fetch` and `XMLHttpRequest`, to be sent by the driver, and
    /// how long the page is not finished without the answer. The last one says
    /// whether they outlive the page.
    pub requests: Vec<(FetchRequest, Patience, bool)>,
    pub xhr: Option<crate::scripts::sync_xhr::Loader>,
    /// Those that script does not want any more.
    pub aborted: Vec<u32>,
    /// What script does with WebSockets.
    pub sockets: Vec<SocketOrder>,
    /// What script does with the players of `<audio>`.
    pub media: Vec<MediaOrder>,
    pub web_audio: Arc<WebAudio>,
    pub calls: Arc<Calls>,
    pub tracks: Arc<Tracks>,
    /// What it feeds those of a `MediaSource` with.
    pub stocks: HashMap<MediaId, Arc<Stock>>,
    /// Scripts that workers need.
    pub worker_scripts: Vec<WorkerRequest>,
    /// What came with the scripts of workers from the network.
    pub worker_pages: HashMap<u32, PageSecurity>,
    pub bell: Bell,
    /// Workers made so far.
    pub workers: usize,
    /// The pages that hear each other.
    pub group: BroadcastGroup,
    /// Compiled scripts of earlier visits.
    pub code: Option<SiteCode>,
    /// Where the databases of the page are.
    pub profile: Option<Profile>,
    /// Set when nobody wants the page any more, which stops its scripts.
    pub gone: Cancel,
    pub exceptions: usize,
    /// Uncaught errors by message, with counts.
    pub messages: HashMap<String, usize>,
    /// How often layout ran for a script, and for how long.
    pub layouts: usize,
    pub layout_time: Duration,
    pub cost: LayoutCost,
    /// What layout for scripts has loaded. The page itself uses it afterwards:
    /// finding the first font of a process takes longer than most layouts.
    pub fonts: Option<FontContext>,
    /// Where script has scrolled the page and its elements.
    pub scroll: (f32, f32),
    pub scrolls: HashMap<NodeId, Point>,
    /// What of that has not fired `scroll` yet; `None` for the page.
    pub scrolled: Vec<Option<NodeId>>,
    /// When the user has last clicked or typed in the document.
    pub touched: Option<Instant>,
    /// What the page has said in `navigator.mediaSession`.
    pub session: Option<Box<lean_js::MediaSessionInfo>>,
    /// Whether the page may show notifications, as was known when it came.
    pub notifications: lean_js::Permission,
    /// The user has done something in it at some time.
    pub acted: bool,
    /// What scripts draw on, with all pictures of the page.
    pub canvases: SharedCanvases,
    /// The limit for its pictures.
    decoded: usize,
    /// The pictures that they may draw.
    pub pictures: Pictures,
    /// The PDF file that the document shows, if it is one around that.
    pub paper: Option<crate::paper_page::Viewer>,
    /// The files that the user has chosen for its forms.
    pub files: Chosen,
    /// What was fetched for the layout that script sees, see
    /// [`Services::fetch_shown`].
    pub tried: Tried,
    /// Elements that had no picture when they were laid out.
    without: RefCell<HashSet<NodeId>>,
    /// Whether layout for scripts waits for all pictures and fonts, as `load`
    /// has come, and whether it does so for fonts in any case.
    pub is_loaded: bool,
    pub asks_for_fonts: bool,
    /// Script has been told that fonts are on their way.
    pub fonts_told: bool,
    /// The version of the document that was last looked through for them.
    looked_through: Option<u64>,
    /// The fonts that they draw with.
    pub canvas_fonts: CanvasFonts,
    /// Those of `FontFace`.
    pub script_fonts: ScriptFonts,
    /// The documents in this one.
    pub frames: Frames,
    pub web: WebStorage,
    /// Without a session around it.
    pub past: Past,
    /// The encoding of the document.
    pub encoding: &'static encoding_rs::Encoding,
    /// `document.referrer`, if it is not for the engine to say.
    pub referrer: Option<String>,
    /// The page ends when the console shows this.
    pub last_words: Option<String>,
    /// Script has opened the document anew: nothing of what the shell has loaded
    /// for it runs any more.
    pub opened: bool,
    /// What has the focus. A user does nothing in a captured page, but its
    /// scripts may.
    pub states: ElementStates,
    states_changed: Vec<StyleChange>,
    focused: Option<NodeId>,
    /// Animations of a page that is only captured.
    pub moves: Captured,
}

/// Whose storage a document sees. Those with an origin of their own have none.
pub(crate) fn whose(profile: &Option<Profile>, security: &PageSecurity) -> Option<Whose> {
    let origin = security.origin();
    (!origin.is_opaque()).then(|| Whose { document: document_of(security), profile: profile.clone(), origin: origin.to_string(), site: security.cache_site() })
}

/// What script has changed in a `<picture>`.
#[derive(Default)]
struct Choice {
    /// Its `<source>` elements that are new or different, and whether pictures
    /// load anew for them if they have it already.
    sources: HashMap<NodeId, bool>,
    /// One is gone.
    all: bool,
}

impl Services {
    /// When the user has clicked or typed in the document, if that counts still.
    pub fn just_touched(&self) -> Option<Instant> {
        self.touched.filter(|at| at.elapsed() < crate::frames::ACTIVATION)
    }

    /// Script has put these files into a control.
    pub fn set_files(&mut self, view: &DomView, control: NodeId, files: Vec<InputFile>) {
        let desk = &mut *self.frames.desk.borrow_mut();
        self.files.tidy(view);
        self.files.set(&mut desk.lent, self.page.security.origin(), control, files);
    }

    /// Looks what some `<img>` elements ask for, and those that the parser has
    /// made since the last time.
    pub fn look_at_pictures(&mut self, view: &DomView, cx: &StyleContext<'static>, page: &PageSecurity, mut nodes: Vec<NodeId>) {
        nodes.splice(0..0, std::mem::take(&mut self.pictures.found));
        let doc = view.document;
        let known = std::cell::OnceCell::new();
        let at = Asks { doc, cx, base: &|| known.get_or_init(|| page.base(doc)).clone(), src: None };
        for node in nodes {
            // In a document without a window nothing loads.
            if doc.is_alive(node) && doc.tag(node) == Some(lean_dom::atoms::IMG) && !view.is_windowless(node) {
                self.pictures.look(&at, node);
            }
        }
    }

    /// Notes which elements may ask for another picture after a change, each
    /// once.
    pub fn follow_pictures(&mut self, view: &DomView, news: &lean_js::Mutations) {
        use lean_dom::atoms as a;
        if !self.pictures.is_on() {
            return;
        }
        let doc = view.document;
        let is = |n: NodeId, tag| doc.tag(n) == Some(tag);
        let mut nodes = std::mem::take(&mut self.pictures.found);
        let mut known: HashSet<NodeId> = nodes.iter().copied().collect();
        let (mut seen, mut new) = (HashSet::new(), Vec::new());
        // The `<picture>` elements in which something else can be chosen now, in
        // order, with what is known of that.
        let mut order = Vec::new();
        let mut around: HashMap<NodeId, Choice> = HashMap::new();
        let mut source_changed = |source: NodeId, again: bool| {
            let Some(picture) = doc.parent(source).filter(|&p| is(p, a::PICTURE)) else { return };
            let choice = around.entry(picture).or_insert_with(|| {
                order.push(picture);
                Choice::default()
            });
            *choice.sources.entry(source).or_default() |= again;
        };
        let mut fewer = Vec::new();
        if news.overflowed {
            pictures::within(doc, doc.root(), &mut seen, &mut nodes);
            nodes.retain({
                let mut once = HashSet::new();
                move |&n| once.insert(n)
            });
        }
        for record in &news.records {
            match *record {
                lean_js::MutationRecord::ChildInserted { child: node, .. } if doc.is_alive(node) => {
                    pictures::within(doc, node, &mut seen, &mut new);
                    for n in new.drain(..) {
                        if self.pictures.stays(doc, n) {
                            continue;
                        }
                        if n == node {
                            self.pictures.load_again(n);
                        }
                        nodes.extend(known.insert(n).then_some(n));
                    }
                    if is(node, a::SOURCE) {
                        source_changed(node, true);
                    }
                }
                // A `<source>` may be gone, or what it was for.
                lean_js::MutationRecord::ChildRemoved { parent, child } if doc.is_alive(parent) && is(parent, a::PICTURE) => {
                    if !doc.is_alive(child) || is(child, a::SOURCE) {
                        fewer.push(parent);
                    } else if is(child, a::IMG) {
                        self.pictures.load_again(child);
                        nodes.extend(known.insert(child).then_some(child));
                    }
                }
                lean_js::MutationRecord::Attribute { element: node, name } if doc.is_alive(node) && pictures::counts(doc, node, name) => {
                    let again = matches!(doc.atom_str(name), "src" | "srcset" | "sizes" | "media" | "type");
                    if is(node, a::SOURCE) {
                        source_changed(node, again);
                    } else {
                        if again {
                            self.pictures.load_again(node);
                        }
                        nodes.extend(known.insert(node).then_some(node));
                    }
                }
                _ => {}
            }
        }
        // Nobody knows any more whether the one that is gone was before them.
        for picture in fewer {
            let choice = around.entry(picture).or_insert_with(|| {
                order.push(picture);
                Choice::default()
            });
            choice.all = true;
        }
        for picture in order {
            let choice = &around[&picture];
            let (mut counts, mut again) = (choice.all, false);
            for n in doc.children(picture) {
                // One is for those that come after it.
                if let Some(anew) = choice.sources.get(&n) {
                    (counts, again) = (true, again || *anew);
                } else if counts && is(n, a::IMG) {
                    if again {
                        self.pictures.load_again(n);
                    }
                    nodes.extend(known.insert(n).then_some(n));
                }
            }
        }
        self.pictures.found = nodes;
    }

    /// Drops what is known about nodes that are gone, as others get their ids.
    pub fn forget_nodes(&mut self, gone: &[NodeId]) {
        if self.pictures.is_empty() && self.canvases.borrow().is_empty() && self.states.memory_usage() == 0 {
            return;
        }
        for &node in gone {
            self.states.remove(node);
            self.pictures.forget(node);
            self.canvases.borrow_mut().forget(node);
        }
    }

    /// Takes what the scripts tell that the shell adds to every page.
    pub fn told(&mut self, name: &str, values: &[HostArg]) -> JsValue {
        let Some(what) = name.strip_prefix("storage ") else { return JsValue::Undefined };
        let (profile, page) = (&self.profile, &self.page);
        self.web.told(what, values, || whose(profile, &page.security))
    }

    /// What an empty document in an element begins with.
    pub fn blank_origin(
        &self,
        doc: &Document,
        element: NodeId,
        cx: &StyleContext,
        clock: Clock,
        budget: Duration,
    ) -> BlankOrigin {
        let ratio = cx.device_pixel_ratio;
        let outer_scheme = cx.color_scheme;
        let layout = self.boxes.layout.as_ref();
        let size = layout.zip(self.boxes.styles.as_ref()).and_then(|(layout, styles)| {
            let r = crate::session::content_box(layout.node_rect(element)?, styles.get(element)?);
            Some((r.width, r.height)).filter(|s| s.0 > 0.0)
        });
        let given = |name: &str, or: f32| {
            let value = doc.attr_by_name(element, name).and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok());
            value.filter(|v| (0.0..100_000.0).contains(v)).unwrap_or(or)
        };
        let size = size.unwrap_or_else(|| (given("width", 300.0), given("height", 150.0)));
        let embedding = self.frames.embedding(doc, element, &self.page.security);
        let base = self.page.security.base(doc);
        let shown = Url::parse("about:blank").unwrap_or_else(|_| base.clone());
        let mut cx = StyleContext::new(size.0, size.1).with_base_url(base.as_str());
        cx.device_pixel_ratio = ratio;
        cx.color_scheme = outer_scheme;
        BlankOrigin {
            page: ScriptContext { security: Arc::new(embedding.inline(shown, base)), cookies: None },
            cx,
            clock,
            budget,
            decoded: self.decoded,
        }
    }

    /// Whether other pages, or documents of this one, have sent something.
    pub fn has_post(&self) -> bool {
        self.frames.has_post() || self.web.has_news() || self.page.security.has_service_news()
    }

    /// Has a page that listens to `storage` hear of what others change.
    pub fn listen_to_storage(&mut self) {
        let (profile, page) = (&self.profile, &self.page);
        self.web.listen(|| whose(profile, &page.security));
    }

    /// Looks which frames the document has now. Returns whether there are
    /// others.
    pub fn follow_frames(&mut self, doc: &Document) -> bool {
        let security = self.page.security.clone();
        self.frames.follow(doc, &security.base(doc), &security, &mut self.canvases.borrow_mut())
    }

    /// Tells the frames of a page that is only captured where they are.
    /// `ratio` are device pixels per CSS px, `far` how far down one that is
    /// lazy is loaded.
    pub fn place_frames(&mut self, layout: &lean_layout::LayoutResult, styles: &StyleMap, ratio: f32, far: f32) {
        let mut index = lean_layout::BoxIndex::default();
        let places: HashMap<NodeId, Place> = self
            .frames
            .nodes()
            .into_iter()
            .filter_map(|node| {
                let rect = layout.node_rect_with(node, &mut index)?;
                let style = styles.get(node)?;
                let r = crate::session::content_box(rect, style);
                let embedder_dark = style.fine().color_scheme.used_dark();
                // It may be a capture of the whole page.
                Some((node, Place { size: (r.width, r.height), ratio, embedder_dark, near: r.y < far, shown: true }))
            })
            .collect();
        let find = |node: NodeId| places.get(&node).copied().unwrap_or(Place { ratio, ..Place::default() });
        self.frames.place(find);
    }

    /// Takes what frames have sent. Returns whether there was anything.
    pub fn receive_frames(&mut self) -> bool {
        self.frames.receive(&mut self.canvases.borrow_mut())
    }

    /// `decoded` limits the bytes of decoded pictures.
    pub fn new(page: ScriptContext, decoded: usize) -> Services {
        Services {
            page,
            windows: Default::default(),
            window_command: 0,
            dialogs: Default::default(),
            canvases: Rc::new(RefCell::new(Canvases::new(Rc::new(ImageStore::new(decoded))))),
            decoded,
            pictures: Pictures::default(),
            paper: None,
            files: Chosen::default(),
            tried: Tried::default(),
            without: RefCell::default(),
            is_loaded: false,
            asks_for_fonts: false,
            fonts_told: false,
            looked_through: None,
            canvas_fonts: CanvasFonts::default(),
            script_fonts: ScriptFonts::default(),
            frames: Frames::default(),
            web: WebStorage::default(),
            desktop_visible: false,
            encoding: encoding_rs::UTF_8,
            past: Past::default(),
            referrer: None,
            last_words: None,
            opened: false,
            states: ElementStates::new(),
            states_changed: Vec::new(),
            focused: None,
            moves: Captured::default(),
            sheets: SheetSet::default(),
            signature: 0,
            parsed: SheetCache::default(),
            hiding: crate::blocker::Hiding::default(),
            complete: true,
            scoped: Scoped::default(),
            scopes_complete: true,
            boxes: Boxes::default(),
            rebuilt: BTreeMap::new(),
            css: CssCache::new(),
            links: LinkSheets::default(),
            packed: Vec::new(),
            guessed: HashSet::new(),
            arrivals: 0,
            scoped_arrivals: 0,
            feed: None,
            errors: Vec::new(),
            failure: None,
            notes: Vec::new(),
            requests: Vec::new(),
            xhr: None,
            aborted: Vec::new(),
            sockets: Vec::new(),
            media: Vec::new(),
            web_audio: Arc::default(),
            calls: Arc::default(),
            tracks: Arc::default(),
            stocks: HashMap::new(),
            worker_scripts: Vec::new(),
            worker_pages: HashMap::new(),
            bell: Bell::default(),
            workers: 0,
            group: BroadcastGroup::default(),
            code: None,
            profile: None,
            gone: Cancel::default(),
            exceptions: 0,
            messages: HashMap::new(),
            layouts: 0,
            layout_time: Duration::ZERO,
            cost: LayoutCost::default(),
            fonts: None,
            scroll: (0.0, 0.0),
            scrolls: HashMap::new(),
            scrolled: Vec::new(),
            touched: None,
            session: None,
            notifications: lean_js::Permission::Denied,
            acted: false,
        }
    }

    /// Collects the style sheets of the document again if it has others now, or
    /// if one has arrived or others apply. Returns whether that was so.
    pub fn refresh_sheets(&mut self, cx: &StyleContext<'static>, doc: &Document) -> bool {
        self.hiding.follow(doc, &self.page.security);
        let signature = self.sign(doc);
        if signature == self.signature && self.sheets.fits(cx) {
            return false;
        }
        self.unpack_sheets();
        let own = format!("{}\n{}", self.script_fonts.sheet, self.hiding.sheet());
        (self.sheets, self.complete) =
            sheets_from_cache(doc, cx, (&self.css, &self.links, own.trim_start()), &mut self.parsed, doc.scripting_enabled());
        self.signature = signature;
        true
    }

    /// Looks which web fonts there are if canvases may need them.
    pub fn know_fonts(&mut self, cx: &StyleContext<'static>, doc: &Document) {
        let signature = self.sign(doc);
        if !self.canvas_fonts.used || self.canvas_fonts.signature == signature || too_deep(doc) {
            return;
        }
        self.unpack_sheets();
        self.canvas_fonts.signature = signature;
        // Reading all sheets takes longer than what this is for, which most
        // pages do not have.
        self.canvas_fonts.faces = if !self.script_fonts.sheet.is_empty() || names_fonts(doc, &self.css) {
            let (sheets, _) = sheets_from_cache(doc, cx, (&self.css, &self.links, self.script_fonts.sheet.as_str()), &mut self.parsed, doc.scripting_enabled());
            sheets.font_faces(cx)
        } else {
            Vec::new()
        };
    }

    /// Fetches the web fonts that a canvas needs for a text, and waits.
    fn fetch_fonts(&mut self, font: &CanvasFont, text: &str) {
        let known = &self.canvas_fonts;
        if known.faces.is_empty() {
            return;
        }
        let faces = crate::fonts::needed_by(&known.faces, font, text).into_iter().filter_map(|i| known.faces.get(i).cloned()).collect();
        self.fetch_faces(faces);
    }

    fn fetch_faces(&mut self, faces: Vec<lean_style::FontFace>) {
        let Some(loader) = self.pictures.loader.as_ref().filter(|l| l.opts.load_fonts) else { return };
        let origin = self.page.security.url().origin().ascii_serialization();
        for face in faces {
            // Those of script were registered when they were shown.
            if self.canvas_fonts.done.contains(&face) || self.script_fonts.of_rule(&face).is_some() {
                continue;
            }
            self.canvas_fonts.done.push(face.clone());
            let rule = [face];
            let mut from = 0;
            while let Some((Asset::Font { source, url, .. }, mut job)) = font_job(&rule, 0, from, &loader.opts) {
                job.timeout = job.timeout.min(DRAW_WAIT);
                let fetched = fetch_one(&loader.client, &self.page.security, &job, &loader.budget).and_then(body_of);
                if let Some(data) = fetched.ok().and_then(|b| unpack_font(b.bytes).ok()) {
                    let fonts = self.fonts.get_or_insert_with(FontContext::new);
                    if crate::fonts::register(fonts, &origin, &rule[0], &url, data) {
                        // Text has other sizes now.
                        self.boxes.index.clear();
                        self.boxes.layout = None;
                        break;
                    }
                }
                from = source + 1;
            }
        }
    }

    /// Brings the sheets of shadow trees up to date with the document after
    /// some changes, `None` if they are not known. `view` is there if the page
    /// has scripts.
    pub fn follow_scopes(
        &mut self,
        cx: &StyleContext<'static>,
        doc: &Document,
        view: Option<&DomView>,
        changes: Option<&[StyleChange]>,
    ) {
        if !doc.has_shadow_roots() {
            return;
        }
        if std::mem::replace(&mut self.scoped_arrivals, self.arrivals) != self.arrivals {
            self.scoped.expire();
        }
        self.unpack_sheets();
        let collects = self.scoped.counts.collects;
        let loader = FromCache::new(&self.css, &self.links);
        let sheets = |root: NodeId, f: &mut dyn FnMut(u32, &str)| {
            view.into_iter().flat_map(|v| v.adopted_sheets(root)).for_each(|(number, text)| f(number, text));
        };
        let adopted = view.map(|v| Adopted { version: v.adopted_version(), sheets: &sheets });
        self.scoped.follow(doc, cx, &loader, changes, adopted.as_ref());
        let anew = self.scoped.counts.collects != collects;
        self.scopes_complete = loader.complete.get() && (anew || self.scopes_complete);
    }

    /// Whether another size of the window can need other sheets.
    pub fn depend_on_media(&self) -> bool {
        self.sheets.depends_on_media() || self.scoped.sheets.depends_on_media()
    }

    /// All sheets, for styling.
    pub fn sheets<'a>(&'a self, defined: &'a dyn Fn(NodeId) -> bool) -> Sheets<'a> {
        Sheets { document: &self.sheets, scoped: &self.scoped.sheets, defined }
    }

    /// Drops the style sheets and compresses their texts, from which
    /// [`refresh_sheets`](Self::refresh_sheets) makes them again. Styles must
    /// not be brought up to date without calling that before.
    pub fn pack_sheets(&mut self) {
        self.sheets = SheetSet::default();
        self.parsed = SheetCache::default();
        self.scoped.clear();
        self.signature = 0;
        for (url, css) in &mut self.css {
            if let Some(css) = css.as_mut().filter(|c| !c.text.is_empty()) {
                let text = std::mem::take(&mut css.text);
                self.packed.push((url.clone(), CompressedStr::new(Codec::Dense, &text)));
            }
        }
        self.css.shrink_to_fit();
    }

    pub fn unpack_sheets(&mut self) {
        let hot = HotBlocks::new(0);
        for (url, text) in std::mem::take(&mut self.packed) {
            // One with a text has been fetched again.
            if let Some(css) = self.css.get_mut(&url).and_then(Option::as_mut).filter(|c| c.text.is_empty()) {
                css.text = text.get(&hot, 0..text.len()).map(|t| t.to_string()).unwrap_or_default();
            }
        }
    }

    /// Bytes of the parsed style sheets.
    pub fn parsed_sheets(&self) -> usize {
        self.sheets.memory_usage() + self.parsed.memory_usage() + self.scoped.sheets.total_memory()
    }

    /// Bytes of the texts of style sheets.
    pub fn sheet_texts(&self) -> usize {
        self.css.values().flatten().map(|c| c.text.capacity()).sum::<usize>() + self.packed.iter().map(|p| p.1.compressed_bytes()).sum::<usize>()
    }

    fn sign(&self, doc: &Document) -> u64 {
        sheet_signature(doc) ^ (self.arrivals + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ self.hiding.version().rotate_left(48)
    }

    /// Whether `sheets` are those of the document as it is, and complete, as are
    /// those of shadow trees after [`bring_up`](Self::bring_up).
    pub fn is_fresh(&self, doc: &Document) -> bool {
        self.complete && self.scopes_complete && (self.scoped_arrivals == self.arrivals || !doc.has_shadow_roots()) && self.sign(doc) == self.signature
    }

    fn tell_states(&mut self, changes: Vec<StyleChange>) {
        if !changes.is_empty() {
            self.states_changed.extend(changes);
            (self.boxes.style_version, self.boxes.layout_version) = (u64::MAX, u64::MAX);
        }
    }

    /// What is taken out of the document loses the focus, which nobody is told.
    pub fn follow_focus(&mut self, doc: &Document) {
        if self.focused.take_if(|n| !doc.is_connected(*n)).is_some() {
            self.states_changed.extend(self.states.set_focused(doc, None, true));
        }
    }

    /// Brings styles and, if asked for, layout up to date with the document.
    /// It must not be too deep.
    pub fn bring_up(&mut self, view: &DomView, cx: &StyleContext<'static>, need: Need) {
        let (t, doc) = (Instant::now(), view.document);
        let (is_styled, mut is_laid) = self.boxes.are_of(view.version);
        // A box that follows an anchor wants another place.
        let wants = self.boxes.layout.as_ref().is_some_and(|l| l.wants_update());
        is_laid &= !wants;
        let now;
        let cx = if self.moves.is_on {
            now = self.moves.at(cx);
            &now
        } else {
            cx
        };
        if !is_styled && self.refresh_sheets(cx, doc) && need == Need::Bare && !self.moves.is_on {
            // Nobody asks what is different, and this is faster then.
            self.boxes = Boxes::default();
        }
        if !is_styled {
            self.boxes.look.gather(view, &mut self.scoped);
            let look = std::mem::take(&mut self.boxes.look);
            self.follow_scopes(cx, doc, Some(view), look.told());
            self.boxes.look = look;
            self.follow_focus(doc);
        }
        let shown = Shown {
            pictures: &self.pictures,
            store: self.canvases.borrow().images.clone(),
            base: std::cell::LazyCell::new(|| self.page.security.base(doc)),
            cx,
            without: &self.without,
        };
        let boxes = &mut self.boxes;
        let defined = |n: NodeId| view.is_defined(n);
        let sheets = Sheets { document: &self.sheets, scoped: &self.scoped.sheets, defined: &defined };
        if !is_styled {
            let states = std::mem::take(&mut self.states_changed);
            boxes.look.restyle(&mut boxes.styles, doc, &sheets.dress(cx, Some(&self.states)), &self.sheets, states);
            boxes.style_version = view.version;
        }
        if self.moves.is_behind(boxes.styles.as_ref()) {
            if let Some(styles) = &mut boxes.styles {
                let changes = self.moves.tick(styles, doc, &sheets.dress(cx, Some(&self.states)), &self.sheets);
                if changes.as_ref().is_none_or(|c| !c.is_empty()) {
                    boxes.look.add(doc, changes);
                    (is_laid, boxes.layout_version) = (false, u64::MAX);
                }
            }
        }
        let styled = Instant::now();
        self.cost.restyle += styled - t;
        let Some(styles) = &mut boxes.styles else { return };
        // `@container` rules are part of the styles.
        if is_laid || need == Need::Bare || need == Need::Styles && !styles.has_containers() {
            return;
        }
        let fonts = self.fonts.get_or_insert_with(FontContext::new);
        let changes = boxes.look.for_layout();
        if !wants && boxes.layout.is_some() && changes.as_ref().is_some_and(Vec::is_empty) {
            // Observers ask after every change, also where nothing is seen.
            boxes.layout_version = view.version;
            return;
        }
        let rebuilt = match (changes, &mut boxes.layout) {
            (Some(changes), Some(layout)) => {
                let new = layout.update(doc, styles, fonts, &shown, &changes) == Updated::Rebuilt;
                layout.rebuilt_because().filter(|_| new)
            }
            (changes, layout) => {
                let why = if layout.is_none() { "first layout" } else { "too many changes to tell" };
                debug_assert!(layout.is_none() || changes.is_none());
                let size = Size { width: cx.viewport.0, height: cx.viewport.1 };
                *layout = Some(lean_layout::layout_document(doc, styles, fonts, &shown, size));
                Some(why)
            }
        };
        if let Some(layout) = &mut boxes.layout {
            layout.scroll_page(Point::new(self.scroll.0, self.scroll.1));
            // Elements stay scrolled as far as they reach.
            let scrolled = &mut self.scrolled;
            self.scrolls.retain(|&node, at| {
                if layout.node_rect(node).is_none() {
                    return true;
                }
                let old = std::mem::replace(at, layout.scroll_to(node, *at));
                if *at != old && !scrolled.contains(&Some(node)) {
                    scrolled.push(Some(node));
                }
                *at != Point::default()
            });
        }
        if let Some(why) = rebuilt {
            *self.rebuilt.entry(why).or_default() += 1;
        }
        let laid = Instant::now();
        self.cost.layout += laid - styled;
        if let Some(layout) = &mut boxes.layout {
            let cx = sheets.dress(cx, Some(&self.states));
            lean_layout::settle_containers(
                layout,
                styles,
                fonts,
                |styles, sizes| styles.resize_containers(doc, &cx, &self.sheets, sizes),
                |layout, styles, changes| {
                    layout.update(doc, styles, fonts, &shown, changes);
                },
            );
        }
        self.cost.containers += laid.elapsed();
        boxes.index.clear();
        boxes.layout_version = view.version;
        self.layouts += 1;
    }

    /// Whether a style sheet of the document names fonts.
    pub fn names_fonts(&self, doc: &Document) -> bool {
        names_fonts(doc, &self.css)
    }

    /// Whether script that asks for a layout waits for what it shows.
    fn waits_for_shown(&self) -> bool {
        self.pictures.loader.is_some() && (self.is_loaded || self.asks_for_fonts)
    }

    /// Fetches the web fonts and, after `load`, the pictures that the layout
    /// depends on, and waits. A captured page has them fetched only once its
    /// scripts are done otherwise, but these see that `load` has come, or that
    /// `document.fonts` is ready. Returns whether something has arrived.
    fn fetch_shown(&mut self, doc: &Document, cx: &StyleContext<'static>) -> bool {
        let (Some(loader), Some(styles)) = (&self.pictures.loader, &self.boxes.styles) else { return false };
        let mut opts = loader.opts.clone();
        opts.load_images &= self.is_loaded;
        let faces = styles.font_faces();
        let origin = self.page.security.url().origin().ascii_serialization();
        let is_new = |face: &lean_style::FontFace| {
            !self.tried.faces.contains(face)
                && !self.fonts.as_ref().is_some_and(|c| crate::fonts::is_here(c, &origin, face))
        };
        opts.load_fonts &= faces.iter().any(is_new)
            && crate::fonts::needed(doc, styles, &[doc.root()]).into_iter().any(|i| is_new(&faces[i]));
        let base = self.page.security.base(doc);
        if opts.load_images {
            let mut without = self.without.borrow().clone();
            if self.boxes.layout.is_none() {
                without.extend(crate::shadow::below(doc, doc.root()).filter(|n| doc.tag(*n) == Some(lean_dom::atoms::IMG)));
            }
            opts.load_images = without.into_iter().any(|node| {
                let Some(style) = styles.get(node).filter(|_| crate::shadow::is_connected(doc, node)) else { return false };
                let is_px = |s: &lean_style::Size| matches!(s, lean_style::Size::Length(lean_style::LengthPercentage::Px(_)));
                let l = &style.layout;
                let lazy = doc.attr(node, lean_dom::atoms::LOADING).is_some_and(|v| v.trim().eq_ignore_ascii_case("lazy"));
                // What the attributes say is what most pictures are. Test suites
                // look at the others.
                let sides = usize::from(is_px(&l.width)) + usize::from(is_px(&l.height));
                let has_ratio = style.rare.aspect_ratio.ratio.is_some() && !self.asks_for_fonts;
                if l.display == lean_style::Display::None || sides + usize::from(has_ratio && sides > 0) >= 2 || lazy {
                    return false;
                }
                pictures::shown(doc, node, &base, cx).is_some_and(|key| {
                    !pictures::url_of(&key).starts_with("blob:") && !self.tried.urls.contains(&key) && !self.pictures.by_url.contains_key(&key)
                })
            });
        }
        if !opts.load_images && !opts.load_fonts {
            return false;
        }
        opts.overall_deadline = opts.overall_deadline.min(DRAW_WAIT);
        opts.font_deadline = opts.font_deadline.min(DRAW_WAIT);
        let page = self.page.security.clone();
        self.tried.goes_on = true;
        self.tried.urls.extend(self.pictures.failed());
        let budget = loader.budget.clone();
        let loaded = images::load_images(
            &loader.client,
            &page,
            doc,
            styles,
            self.boxes.layout.as_ref(),
            &base,
            cx,
            &opts,
            &loader.budget,
            &mut self.fonts,
            &mut self.errors,
            (self.canvases.clone(), std::mem::take(&mut self.pictures.by_url)),
            &mut self.tried,
        );
        let has_fonts = !loaded.fonts.borrow().is_empty();
        loaded.register_fonts(&origin, self.fonts.get_or_insert_with(FontContext::new));
        self.pictures.by_url = loaded.by_url;
        budget.with_early(|early| {
            let under_way = |key: &str| early.as_ref().is_some_and(|e| e.images.iter().any(|i| i == key));
            self.pictures.settle(under_way);
        });
        if has_fonts {
            // They change every line.
            self.boxes.index.clear();
            self.boxes.layout = None;
        }
        if self.boxes.layout.is_none() {
            return true;
        }
        let without = std::mem::take(&mut *self.without.borrow_mut());
        let (here, still): (HashSet<_>, HashSet<_>) = without.into_iter().partition(|&node| {
            let shown = pictures::shown(doc, node, &base, cx).filter(|_| crate::shadow::is_connected(doc, node));
            shown.is_some_and(|key| self.pictures.by_url.contains_key(&key))
        });
        *self.without.borrow_mut() = still;
        here.iter().for_each(|node| self.boxes.arrived(*node));
        !here.is_empty()
    }

    /// The picture of an element has arrived otherwise, or will not come.
    pub fn show_picture(&mut self, node: NodeId) {
        if self.without.borrow_mut().remove(&node) {
            self.boxes.arrived(node);
        }
    }

    /// Counts an error. Returns whether it is new.
    pub fn count_error(&mut self, error: &JsError) -> bool {
        // The end of the page stops what runs, which is no fault of the script.
        if error.kind == JsErrorKind::Terminated && self.gone.is_cancelled() {
            return false;
        }
        let message = error.message.as_str();
        self.exceptions += 1;
        if let Some(n) = self.messages.get_mut(message) {
            *n += 1;
            return false;
        }
        if self.messages.len() < MAX_MESSAGES {
            self.messages.insert(message.chars().take(300).collect(), 1);
        }
        true
    }
}

/// The top layer as `lean_style` wants to have it.
pub(crate) fn raised(top: &[(NodeId, TopLayerKind)]) -> Vec<(NodeId, ElementState)> {
    let state = |kind| if kind == TopLayerKind::Modal { ElementState::MODAL } else { ElementState::POPOVER_OPEN };
    top.iter().map(|&(node, kind)| (node, state(kind))).collect()
}

pub(crate) struct ShellHost {
    pub services: Rc<RefCell<Services>>,
    /// Those of `services`.
    pub canvases: SharedCanvases,
    clock: Clock,
    cx: StyleContext<'static>,
    console: bool,
    /// Layout may take this long in total. After that, scripts get the last
    /// answers, however old: a page that measures in a loop must not hang.
    layout_budget: Duration,
}

impl ShellHost {
    pub fn new(
        services: Rc<RefCell<Services>>,
        clock: Clock,
        cx: StyleContext<'static>,
        console: bool,
        layout_budget: Duration,
    ) -> ShellHost {
        let canvases = services.borrow().canvases.clone();
        ShellHost {
            services,
            canvases,
            clock,
            cx,
            console,
            layout_budget,
        }
    }

    fn security(&self) -> Ref<'_, PageSecurity> {
        Ref::map(self.services.borrow(), |s| &*s.page.security)
    }

    /// What says whether a worker needs trusted types: what came with its script
    /// if it is from the network, else the page.
    fn of_worker(&self, worker: u32) -> Ref<'_, PageSecurity> {
        Ref::map(self.services.borrow(), |s| s.worker_pages.get(&worker).unwrap_or(&s.page.security))
    }

    fn update_layout(&mut self, view: &DomView) {
        self.update(view, true);
    }

    /// Brings the styles, and the layout if asked for, up to date with the
    /// document, if there is time.
    fn update(&mut self, view: &DomView, layout: bool) {
        let services = &mut *self.services.borrow_mut();
        services.moves.go_to(view);
        let (styled, laid) = services.boxes.are_of(view.version);
        let styled = styled && !services.moves.is_behind(services.boxes.styles.as_ref());
        let waits = layout && services.waits_for_shown() && services.looked_through != Some(view.version);
        if styled && (laid && !waits || !layout) {
            return;
        }
        let answer = services.boxes.styles.is_some() && (services.boxes.layout.is_some() || !layout);
        if (answer && services.layout_time >= self.layout_budget) || too_deep(view.document) {
            return;
        }
        // Waiting for the network does not count.
        let bring_up = |services: &mut Services, need| {
            let t = Instant::now();
            services.bring_up(view, &self.cx, need);
            services.layout_time += t.elapsed();
        };
        if waits {
            bring_up(services, Need::Styles);
            services.looked_through = Some(view.version);
            services.fetch_shown(view.document, &self.cx);
        }
        bring_up(services, if layout { Need::Layout } else { Need::Styles });
        // That was the first to ask for some of the pictures.
        if waits && !services.without.borrow().is_empty() && services.fetch_shown(view.document, &self.cx) {
            bring_up(services, Need::Layout);
        }
    }

    /// Script asks something about animations, or does something to them.
    fn with_web<R>(&mut self, view: Option<&DomView>, f: impl FnOnce(&mut Scripted, &mut StyleMap, &StyleContext) -> R) -> Option<R> {
        let services = &mut *self.services.borrow_mut();
        if let Some(view) = view {
            services.moves.go_to(view);
        }
        let cx = services.moves.at(&self.cx);
        services.moves.stir();
        Some(f(&mut services.moves.web, services.boxes.styles.as_mut()?, &cx))
    }

    /// A computed value of a pseudo-element.
    fn pseudo_value(&mut self, view: &DomView, node: NodeId, which: &str, name: &str) -> Option<String> {
        self.update(view, false);
        let style = {
            let services = &mut *self.services.borrow_mut();
            // They may have been put away.
            services.refresh_sheets(&self.cx, view.document);
            let defined = |n: NodeId| view.is_defined(n);
            let cx = services.sheets(&defined).dress(&self.cx, Some(&services.states));
            services.boxes.styles.as_ref()?.pseudo_style(view.document, &cx, &services.sheets, node, which)
        };
        let used = style.as_deref().filter(|s| pseudo_values::wants_box(which, s, name));
        let used = used.and_then(|s| self.ask(view, |p| Some(p.used_beside(node, which == "after", s))));
        let services = self.services.borrow();
        let styles = services.boxes.styles.as_ref()?;
        pseudo_values::value(styles, node, (which, name), style.as_deref(), used.unwrap_or_default(), services.moves.is_on)
    }

    /// Asks the layout of the document as it is now.
    fn ask<R>(&mut self, view: &DomView, f: impl FnOnce(&Places) -> Option<R>) -> Option<R> {
        self.update_layout(view);
        self.services.borrow().look(view.document, f).flatten()
    }
}

// A geometry query inside a drawing can use pictures already here. Unlike
// Shown it must not register another request while answering the query.
impl lean_layout::ImageResolver for Pictures {
    fn element_image(&self, _: &Document, node: NodeId) -> Option<lean_layout::ResolvedImage> {
        let (w, h) = self.size(node)?;
        Some(lean_layout::ResolvedImage {
            id: self.here(node)?.id,
            size: Size::new(w as f32, h as f32),
        })
    }

    fn url_image(&self, url: &str) -> Option<lean_layout::ResolvedImage> {
        self.by_url
            .get(url)
            .map(|i| crate::render::resolved(i, 1.0))
    }
}

impl Scrolls for Services {
    fn look<R>(&self, doc: &Document, f: impl FnOnce(&Places) -> R) -> Option<R> {
        Some(f(&Places {
            doc,
            images: &self.pictures,
            styles: self.boxes.styles.as_ref()?,
            layout: self.boxes.layout.as_ref()?,
            fonts: self.fonts.as_ref()?,
            index: &self.boxes.index,
            scroll: self.scroll,
            start: Point::default(),
            scrolls: &self.scrolls,
        }))
    }

    fn scroll_element(&mut self, node: NodeId, to: Point) {
        let Some(layout) = &mut self.boxes.layout else { return };
        let old = self.scrolls.get(&node).copied().unwrap_or_default();
        let now = layout.scroll_to(node, to);
        let now = layout.scroll_to(node, layout.snap(Some(node), old, now));
        if self.scrolls.insert(node, now).unwrap_or_default() != now && !self.scrolled.contains(&Some(node)) {
            self.scrolled.push(Some(node));
        }
        if now == Point::default() {
            self.scrolls.remove(&node);
        }
    }

    fn scroll_page(&mut self, to: (f32, f32)) {
        let to = self.boxes.layout.as_ref().map_or(to, |l| {
            let at = l.snap(None, Point::new(self.scroll.0, self.scroll.1), Point::new(to.0, to.1));
            (at.x, at.y)
        });
        if std::mem::replace(&mut self.scroll, to) != to && !self.scrolled.contains(&None) {
            self.scrolled.push(None);
        }
        if let Some(layout) = &mut self.boxes.layout {
            layout.scroll_page(Point::new(self.scroll.0, self.scroll.1));
            self.boxes.index.clear();
        }
    }
}

/// The pictures that layout for a script knows: those that have arrived for it,
/// see [`Services::fetch_shown`]. It notes which elements have none.
struct Shown<'a, F> {
    pictures: &'a Pictures,
    store: Rc<ImageStore>,
    base: std::cell::LazyCell<Url, F>,
    cx: &'a StyleContext<'static>,
    without: &'a RefCell<HashSet<NodeId>>,
}

impl<F: FnOnce() -> Url> lean_layout::ImageResolver for Shown<'_, F> {
    fn element_image(&self, doc: &Document, node: NodeId) -> Option<lean_layout::ResolvedImage> {
        self.pictures.loader.as_ref()?;
        let (url, density, what) = images::shown(doc, node, &self.base, self.cx)?;
        let key = pictures::key(url.as_str(), doc.attr(node, lean_dom::atoms::CROSSORIGIN).is_some(), what);
        let image = self.pictures.by_url.get(&key);
        if image.is_none() {
            self.without.borrow_mut().insert(node);
        }
        image.map(|i| crate::render::resolved(i, density))
    }

    fn has_failed(&self, doc: &Document, node: NodeId) -> bool {
        // Script can measure the new source before the old request is forgotten.
        pictures::shown(doc, node, &self.base, self.cx).is_none_or(|key| self.pictures.has_failed(&key))
    }

    fn url_image(&self, url: &str) -> Option<lean_layout::ResolvedImage> {
        self.pictures.by_url.get(url).map(|i| crate::render::resolved(i, 1.0))
    }

    fn intrinsic_size(&self, id: lean_paint::ImageId) -> Option<lean_paint::IntrinsicSize> {
        self.store.intrinsic_size(id)
    }
}

/// Script can nest elements deeper than the parser allows. Style and layout go through
/// them without the stack, or get more of it, and layout puts what is below its own limit
/// of boxes into the last of them. This many levels are tested there
/// (`hosts_nested_10000_deep`); a document with more is neither styled nor laid out, since
/// work that goes up from each element would never end. (The headless driver caps the depth
/// before the final layout.)
const MOST_LEVELS: usize = 10_000;

/// Whether a document has more levels than [`MOST_LEVELS`].
pub(crate) fn too_deep(doc: &Document) -> bool {
    let limit = match doc.max_depth() {
        0 => return false,
        // What the parser finds further down becomes children of the elements at the limit.
        limit => limit.max(MOST_LEVELS) + 1,
    };
    if doc.has_shadow_roots() {
        // What is slotted is as deep as its slot.
        let mut open = vec![(doc.root(), 0usize)];
        while let Some((at, depth)) = open.pop() {
            if depth > limit {
                return true;
            }
            open.extend(doc.flat_children(at).map(|c| (c, depth + 1)));
        }
        return false;
    }
    let (mut depth, mut at) = (0usize, doc.root());
    loop {
        if let Some(child) = doc.first_child(at) {
            depth += 1;
            if depth > limit {
                return true;
            }
            at = child;
            continue;
        }
        while doc.next_sibling(at).is_none() {
            match doc.parent(at) {
                Some(p) => at = p,
                None => return false,
            }
            depth = depth.saturating_sub(1);
        }
        match doc.next_sibling(at) {
            Some(next) => at = next,
            None => return false,
        }
    }
}

/// Whether a request says of itself that it is made ahead of time: by the
/// `Purpose` header that browsers use for this, or that of a framework.
fn is_prefetch(request: &FetchRequest) -> bool {
    request.headers.iter().any(|(name, value)| {
        let name = name.to_ascii_lowercase();
        let named = matches!(name.as_str(), "purpose" | "sec-purpose" | "x-purpose" | "x-moz");
        named && value.to_ascii_lowercase().contains("prefetch") || name.ends_with("-prefetch")
    })
}

/// What script may know of the state of an element.
pub(crate) fn user_state(s: ElementState) -> UserState {
    UserState {
        hover: s.contains(ElementState::HOVER),
        active: s.contains(ElementState::ACTIVE),
        focus_visible: s.contains(ElementState::FOCUS_VISIBLE),
        user_valid: s.contains(ElementState::USER_VALID),
        user_invalid: s.contains(ElementState::USER_INVALID),
        target: s.contains(ElementState::TARGET),
        fullscreen: s.contains(ElementState::FULLSCREEN),
    }
}

impl ShellHost {
    /// See [`JsHost::load_image`]; `page` has the URL that the document has now.
    pub(crate) fn load_picture(&mut self, view: &DomView, request: ImageRequest, page: &PageSecurity) -> bool {
        let services = &mut *self.services.borrow_mut();
        let (doc, node) = (view.document, request.element);
        let at = Asks { doc, cx: &self.cx, base: &|| page.base(doc), src: pictures::plain(doc, node, &request.url) };
        // One that is forbidden is as if it were broken.
        let blob = request.blob.filter(|_| Url::parse(&request.url).is_ok_and(|u| page.allows_blob(&u, Destination::Image)));
        let blob = blob.map(|b| images::Body { bytes: b.bytes, readable: true, site: None });
        services.pictures.load(&at, node, blob, &self.canvases.borrow().images)
    }

    /// See [`JsHost::image_state`].
    pub(crate) fn picture_state(&mut self, view: &DomView, node: NodeId, page: &PageSecurity) -> Option<ImageState> {
        let services = &mut *self.services.borrow_mut();
        if services.pictures.state(node).is_none() && !view.is_windowless(node) {
            // The parser has made it, or a part of it, just now.
            services.look_at_pictures(view, &self.cx, page, vec![node]);
        }
        services.pictures.state(node)
    }
}

impl JsHost for ShellHost {
    fn dialog(&mut self, kind: lean_js::DialogKind, message: &str, default: &str) -> Option<Option<String>> {
        let (dialogs, sandboxed, by) = {
            let services = self.services.borrow();
            let security = &services.page.security;
            (services.dialogs.clone(), security.is_sandboxed("allow-modals"), (crate::dialogs::named(security.origin()), crate::security::document_of(security)))
        };
        if !dialogs.can_ask() {
            return None;
        }
        if sandboxed {
            return Some(None);
        }
        // The time the user takes is not that of the script.
        let Some(_pause) = crate::watchdog::pause() else { return Some(None) };
        Some(dialogs.ask(kind, message, default, by))
    }

    fn user_state(&mut self, node: NodeId) -> UserState {
        self.services.try_borrow().map(|s| user_state(s.states.get(node))).unwrap_or_default()
    }

    fn history_go(&mut self, delta: i32) -> bool {
        self.services.borrow_mut().past.go(delta);
        true
    }

    fn push_history(&mut self, url: &str, replace: bool, state: &[u8]) {
        let services = &mut *self.services.borrow_mut();
        services.past.push(services.page.security.url().as_str(), url, replace, state);
    }

    fn styles_shadow_trees(&mut self) -> bool {
        true
    }

    fn fetch(&mut self, request: FetchRequest) -> Result<(), String> {
        self.services.borrow_mut().requests.push((request, FETCH_PATIENCE, false));
        Ok(())
    }

    fn fetch_with(&mut self, mut request: FetchRequest, options: FetchOptions) -> Result<(), String> {
        let patience = match options.mode {
            _ if options.keepalive || is_prefetch(&request) => Patience::None,
            FetchMode::NoCors => BLIND_PATIENCE,
            _ => FETCH_PATIENCE,
        };
        let keepalive = options.keepalive;
        self.security().note_options(&mut request, options)?;
        self.services.borrow_mut().requests.push((request, patience, keepalive));
        Ok(())
    }

    fn fetch_sync(&mut self, request: FetchRequest, options: FetchOptions, timeout: std::time::Duration) -> Result<lean_js::FetchResponse, &'static str> {
        let services = self.services.borrow();
        services.xhr.as_ref().ok_or("NetworkError")?.send(&services.page.security, request, options, timeout)
    }

    fn abort_fetch(&mut self, id: u32) {
        self.services.borrow_mut().aborted.push(id);
    }

    fn knows_worker_origins(&mut self) -> bool {
        true
    }

    // The answers of the policies come with those of the network.
    fn open_socket(&mut self, request: SocketRequest) -> Result<(), String> {
        self.services.borrow_mut().sockets.push(SocketOrder::Open(request));
        Ok(())
    }

    fn send_socket(&mut self, id: u32, message: SocketMessage) {
        self.services.borrow_mut().sockets.push(SocketOrder::Send(id, message));
    }

    fn close_socket(&mut self, id: u32, code: Option<u16>, reason: &str) {
        self.services.borrow_mut().sockets.push(SocketOrder::Close(id, code, reason.to_owned()));
    }

    fn drop_socket(&mut self, id: u32) {
        self.services.borrow_mut().sockets.push(SocketOrder::Drop(id));
    }

    fn can_play_type(&mut self, mime: &str) -> MediaSupport {
        crate::media::can_play_type(mime)
    }

    // Never to be heard before the user has done something here.
    fn media_may_play(&mut self, _: &DomView, _: NodeId, silent: bool, gesture: bool) -> bool {
        silent || gesture
    }

    fn media_open(&mut self, view: &DomView, request: MediaRequest) -> bool {
        let film = view.document.tag(request.element) == Some(lean_dom::atoms::VIDEO);
        let services = &mut *self.services.borrow_mut();
        if request.live {
            let live = services.tracks.player(request.id);
            services.media.push(MediaOrder::Live(request, film, live));
            return true;
        }
        let stock = request.feeds.then(Arc::<Stock>::default);
        if let Some(stock) = &stock {
            if services.stocks.len() >= MAX_STOCKS {
                return false;
            }
            services.stocks.insert(request.id, stock.clone());
        }
        services.media.push(MediaOrder::Open(request, film, stock));
        true
    }

    fn media_source_supports(&mut self, mime: &str) -> bool {
        crate::mse::supports(mime)
    }

    // Script wants the answer at once; the player hears of it afterwards.
    fn media_source(&mut self, id: MediaId, order: SourceOrder) -> SourceAnswer {
        let services = &mut *self.services.borrow_mut();
        let Some(stock) = services.stocks.get(&id) else {
            return SourceAnswer::Refused;
        };
        let asks = matches!(order, SourceOrder::Buffered(_));
        let answer = stock.order(order);
        if !asks {
            services.media.push(MediaOrder::Fed(id));
        }
        answer
    }

    fn media_play(&mut self, id: MediaId) {
        self.services.borrow_mut().media.push(MediaOrder::Play(id));
    }

    fn media_pause(&mut self, id: MediaId) {
        self.services.borrow_mut().media.push(MediaOrder::Pause(id));
    }

    fn media_seek(&mut self, id: MediaId, seconds: f64) {
        self.services.borrow_mut().media.push(MediaOrder::Seek(id, seconds));
    }

    fn media_rate(&mut self, id: MediaId, rate: f64, keeps_pitch: bool) {
        self.services.borrow_mut().media.push(MediaOrder::Rate(id, rate, keeps_pitch));
    }

    fn media_volume(&mut self, id: MediaId, volume: f64) {
        self.services.borrow_mut().media.push(MediaOrder::Volume(id, volume));
    }

    fn media_close(&mut self, id: MediaId) {
        let services = &mut *self.services.borrow_mut();
        services.stocks.remove(&id);
        services.tracks.close(id);
        services.media.push(MediaOrder::Close(id));
    }

    fn audio_host(&mut self) -> Option<Arc<dyn lean_js::AudioHost>> {
        Some(self.services.borrow().web_audio.clone())
    }

    fn track_host(&mut self) -> Option<Arc<dyn lean_js::TrackHost>> {
        let services = self.services.borrow();
        if crate::far::line().is_some() {
            return crate::far::studio::host(&services.tracks, &services.calls, &services.page.security).map(|host| host as Arc<dyn lean_js::TrackHost>);
        }
        services.tracks.settle(&services.page.security.origin().to_string(), services.page.security.devices());
        Some(services.tracks.clone())
    }

    fn call_host(&mut self) -> Option<Arc<dyn lean_js::CallHost>> {
        let services = self.services.borrow();
        if crate::far::line().is_some() {
            return crate::far::studio::host(&services.tracks, &services.calls, &services.page.security).map(|host| host as Arc<dyn lean_js::CallHost>);
        }
        services.tracks.settle(&services.page.security.origin().to_string(), services.page.security.devices());
        Some(Arc::new(crate::calls::Host { calls: services.calls.clone(), tracks: services.tracks.clone() }))
    }

    fn media_tap(&mut self, id: MediaId) -> Option<Arc<dyn lean_js::AudioTap>> {
        let tap = Arc::<Tap>::default();
        self.services.borrow_mut().media.push(MediaOrder::Tap(id, tap.clone()));
        Some(tap)
    }

    fn worker_script(&mut self, request: &WorkerRequest) -> Result<(), String> {
        if matches!(request.kind, WorkerScriptKind::Classic | WorkerScriptKind::Module) {
            self.services.borrow_mut().workers += 1;
        }
        if request.known {
            let services = self.services.borrow();
            let page = &services.page.security;
            return match services.worker_pages.get(&request.worker) {
                Some(own) if request.kind == WorkerScriptKind::JsonImport => page.ruled_by(own).silent().allows_worker(request.kind, &request.url),
                _ => page.allows_worker(request.kind, &request.url),
            };
        }
        // The answer of the policies comes with that of the network.
        self.services.borrow_mut().worker_scripts.push(request.clone());
        Ok(())
    }

    fn waker(&mut self) -> Option<Waker> {
        let bell = self.services.borrow().bell.clone();
        Some(Arc::new(move || bell.ring()))
    }

    fn broadcast_group(&mut self) -> Option<BroadcastGroup> {
        // A sandboxed document only has the address of its origin.
        let services = self.services.borrow();
        let security = &services.page.security;
        if security.origin().is_opaque() {
            return None;
        }
        let group = &services.group;
        // In the process of a page, the browser knows who else there is.
        let line = document_of(security).map(|document| Arc::new(crate::far::casts::Casts(document)));
        Some(line.map_or_else(|| group.clone(), |line| group.through(line)))
    }

    fn keeps_code_cache(&mut self) -> bool {
        self.services.borrow().code.is_some()
    }

    fn code_cache(&mut self, key: &CodeCacheKey) -> CodeCache {
        self.services.borrow_mut().code.as_mut().map(|c| c.get(key)).unwrap_or_default()
    }

    fn store_code_cache(&mut self, key: &CodeCacheKey, bytes: Vec<u8>) {
        if let Some(code) = &mut self.services.borrow_mut().code {
            code.put(key, bytes);
        }
    }

    fn response_info(&mut self, id: u32) -> Option<ResponseInfo> {
        self.security().take_info(id)
    }

    fn has_content_policy(&mut self) -> bool {
        self.security().has_policies()
    }

    fn meta_changed(&mut self, document: &Document) {
        let page = &mut self.services.borrow_mut().page;
        if let Some(new) = page.security.with_meta(document) {
            new.tell_browser();
            page.security = Arc::new(new);
        }
    }

    fn allows(&mut self, check: &ContentCheck) -> bool {
        self.security().allows_content(check)
    }

    fn trusted_types(&mut self) -> TrustedTypes {
        self.security().trusted_types()
    }

    fn allows_trusted_policy(&mut self, name: &str, again: bool) -> bool {
        self.security().allows_trusted_policy(name, again)
    }

    fn trusted_types_violated(&mut self, sink: &str, text: &str) {
        self.security().trusted_types_violated(sink, text)
    }

    fn worker_trusted_types(&mut self, worker: u32, _: &str) -> Option<TrustedTypes> {
        Some(self.of_worker(worker).trusted_types())
    }

    fn worker_types_violated(&mut self, worker: u32, sink: &str, text: &str) {
        // The event is for the worker, and not from here.
        self.of_worker(worker).silent().trusted_types_violated(sink, text)
    }

    fn worker_allows_policy(&mut self, worker: u32, name: &str, again: bool) -> bool {
        self.of_worker(worker).silent().allows_trusted_policy(name, again)
    }

    fn allows_fullscreen(&mut self) -> bool {
        self.security().allows_fullscreen()
    }

    fn element_nonce(&mut self, node: NodeId, nonce: &str) {
        self.security().set_nonce(node, nonce);
    }

    fn document_cookie(&mut self, url: &str) -> Option<String> {
        self.services.borrow().page.cookie(url)
    }

    fn set_document_cookie(&mut self, url: &str, cookie: &str) {
        self.services.borrow().page.set_cookie(url, cookie);
    }

    fn mutes_errors(&mut self, url: &str) -> bool {
        self.security().mutes_errors(url)
    }

    fn module_integrity(&mut self, url: &str, integrity: &str) {
        self.security().set_module_integrity(url, integrity);
    }

    fn document_write(&mut self, document: &mut Document, markup: &str) -> WriteOutcome {
        let services = &mut *self.services.borrow_mut();
        match &mut services.feed {
            Some(feed) => feed.write(document, &mut services.page.security, markup),
            None => WriteOutcome::Unhandled,
        }
    }

    fn document_opened(&mut self) {
        self.services.borrow_mut().opened = true;
    }

    fn draws_canvas(&mut self) -> bool {
        true
    }

    fn canvas_open(&mut self, id: CanvasId, node: Option<NodeId>, width: u32, height: u32) -> bool {
        self.services.borrow_mut().canvas_fonts.used = true;
        self.canvases.borrow_mut().open(id, node, width, height)
    }

    fn canvas_draw(&mut self, id: CanvasId, commands: Vec<CanvasCommand>) {
        let services = &mut *self.services.borrow_mut();
        for (font, text) in services.canvas_fonts.texts(id, &commands) {
            services.fetch_fonts(&font, &text);
        }
        let (fonts, pictures) = (services.fonts.get_or_insert_with(FontContext::new), &services.pictures);
        self.canvases.borrow_mut().draw(id, commands, fonts, &|n| pictures.here(n).map(|i| i.id));
    }

    fn canvas_close(&mut self, id: CanvasId) {
        self.canvases.borrow_mut().close(id);
    }

    fn canvas_read(&mut self, id: CanvasId, area: [u32; 4]) -> Option<Vec<u8>> {
        self.canvases.borrow_mut().read(id, area)
    }

    fn canvas_write(&mut self, id: CanvasId, area: [u32; 4], pixels: &[u8]) {
        self.canvases.borrow_mut().write(id, area, pixels);
    }

    fn canvas_encode(&mut self, id: CanvasId, kind: &str, quality: Option<f64>) -> Option<(String, Vec<u8>)> {
        self.canvases.borrow_mut().encode(id, kind, quality)
    }

    fn canvas_decode(&mut self, id: CanvasId, file: &[u8], max_pixels: usize) -> Option<(u32, u32)> {
        self.canvases.borrow_mut().decode(id, file, max_pixels)
    }

    fn worker_canvases(&mut self) -> Option<lean_js::WorkerCanvases> {
        Some(crate::worker_canvas::of(self.security().origin().clone()))
    }

    fn draws_webgl(&mut self) -> bool {
        lean_gpu::available()
    }

    fn webgl_open(&mut self, id: CanvasId, width: u32, height: u32, attributes: GlAttributes) -> Option<[u32; 2]> {
        let origin = self.security().origin().clone();
        self.canvases.borrow_mut().webgl_open(id, width, height, attributes, &origin)
    }

    fn webgl(&mut self, id: CanvasId, call: u32, numbers: &[f64], data: GlData) -> GlAnswer {
        self.canvases.borrow_mut().webgl(id, call, numbers, data)
    }

    fn webgl_show(&mut self, id: CanvasId) -> bool {
        self.canvases.borrow_mut().webgl_show(id)
    }

    fn measure_text(&mut self, text: &str, font: &CanvasFont) -> Option<CanvasTextMetrics> {
        let services = &mut *self.services.borrow_mut();
        services.fetch_fonts(font, text);
        Some(canvas::measure(services.fonts.get_or_insert_with(FontContext::new), text, font))
    }

    fn image_size(&mut self, node: NodeId) -> Option<(u32, u32)> {
        let film = self.canvases.borrow().film_size(node);
        film.or_else(|| self.services.borrow().pictures.size(node))
    }

    fn nodes_freed(&mut self, nodes: &[NodeId]) {
        self.services.borrow_mut().forget_nodes(nodes);
    }

    fn load_image(&mut self, view: &DomView, request: ImageRequest) -> bool {
        let page = self.services.borrow().page.security.clone();
        self.load_picture(view, request, &page)
    }

    fn image_state(&mut self, view: &DomView, node: NodeId) -> Option<ImageState> {
        let page = self.services.borrow().page.security.clone();
        self.picture_state(view, node, &page)
    }

    fn image_source(&mut self, node: NodeId) -> Option<String> {
        self.services.borrow().pictures.source(node).map(str::to_owned)
    }

    fn frame_source_set(&mut self, _: &DomView, element: NodeId) {
        self.services.borrow_mut().frames.renew(element);
    }

    fn referrer(&mut self) -> Option<String> {
        self.services.borrow().referrer.clone()
    }

    fn focus_changed(&mut self, view: &DomView, element: Option<NodeId>) {
        let services = &mut *self.services.borrow_mut();
        // Nobody has used a pointer, so the focus is to be seen.
        services.focused = element;
        let changes = services.states.set_focused(view.document, element, true);
        services.tell_states(changes);
    }

    fn top_layer_changed(&mut self, _: &DomView, top: &[(NodeId, TopLayerKind)]) {
        let services = &mut *self.services.borrow_mut();
        let changes = services.states.set_top_layer(&raised(top));
        services.tell_states(changes);
    }

    fn image_is_readable(&mut self, node: NodeId) -> bool {
        let film = self.canvases.borrow().film_readable(node);
        film.unwrap_or_else(|| self.services.borrow().pictures.here(node).is_some_and(|i| i.readable))
    }

    fn told(&mut self, _: &DomView, name: &str, values: &[HostArg]) -> JsValue {
        self.services.borrow_mut().told(name, values)
    }

    fn log(&mut self, level: LogLevel, message: &str) {
        let services = &mut *self.services.borrow_mut();
        services.last_words.take_if(|w| message.contains(&**w));
        if self.console {
            let text: String = message.chars().take(2000).collect();
            eprintln!("leanium: console {level:?}: {text}");
        }
    }

    fn uncaught(&mut self, error: &JsError) {
        let new = self.services.borrow_mut().count_error(error);
        if self.console && new {
            eprintln!("leanium: script error: {error}");
            if let Some(stack) = Some(&error.stack).filter(|s| !s.is_empty()) {
                eprintln!("{}", stack.chars().take(1500).collect::<String>());
            }
        }
    }

    fn layout_rect(&mut self, view: &DomView, node: NodeId) -> Option<[f64; 4]> {
        self.ask(view, |p| p.bounds(node))
    }

    fn flat_rect(&mut self, view: &DomView, node: NodeId) -> Option<[f64; 4]> {
        self.ask(view, |p| p.flat(node))
    }

    fn range_rects(&mut self, view: &DomView, range: &lean_dom::StaticRange) -> Option<Vec<[f64; 4]>> {
        self.ask(view, |p| Some(p.range_rects(range)))
    }

    fn observes_layout(&mut self) -> bool {
        true
    }

    fn zoom(&mut self, view: &DomView, node: NodeId) -> f64 {
        self.ask(view, |p| Some(p.zoom(node))).unwrap_or(1.0)
    }

    fn element_layout(&mut self, view: &DomView, node: NodeId) -> Option<ElementLayout> {
        self.ask(view, |p| p.layout_of(node))
    }

    fn clipping_ancestor(&mut self, view: &DomView, node: NodeId) -> Option<NodeId> {
        self.ask(view, |p| p.clipping_ancestor(node))
    }

    fn elements_at(&mut self, view: &DomView, x: f64, y: f64) -> Option<Vec<NodeId>> {
        self.ask(view, |p| Some(p.elements_at(x, y)))
    }

    fn element_at(&mut self, view: &DomView, x: f64, y: f64) -> Option<Vec<NodeId>> {
        self.ask(view, |p| Some(p.element_at(x, y).into_iter().collect()))
    }

    fn scroll_frame(&mut self, view: &DomView, node: Option<NodeId>) -> Option<ScrollBox> {
        self.ask(view, |p| p.scroll_frame(node))
    }

    fn clip_area(&mut self, view: &DomView, node: NodeId) -> Option<ClipArea> {
        self.ask(view, |p| p.clip_area(node))
    }

    fn scroll_box(&mut self, view: &DomView, node: Option<NodeId>) -> Option<ScrollBox> {
        self.ask(view, |p| p.scroll_box(node))
    }

    // All scrolling is done at once.
    fn scroll_to(&mut self, view: &DomView, node: Option<NodeId>, to: [f64; 2], _: ScrollBehavior) {
        self.update_layout(view);
        self.services.borrow_mut().scroll(view.document, node, to);
    }

    fn scroll_into_view(&mut self, view: &DomView, node: NodeId, how: ScrollIntoView) {
        self.update_layout(view);
        self.services.borrow_mut().show(view.document, node, how);
    }

    fn css_value(&mut self, property: &str, value: &str) -> CssValue {
        css_value(property, value)
    }

    fn animates(&mut self) -> bool {
        let moves = &mut self.services.borrow_mut().moves;
        moves.web.is_on = moves.is_on;
        moves.is_on
    }

    fn scroll_timeline(
        &mut self,
        dom: &DomView,
        node: NodeId,
        text: &str,
        id: AnimationNumber,
        start: f64,
    ) -> Option<f64> {
        let line = lean_style::Line::anonymous(text)?;
        if id != 0 {
            self.with_web(Some(dom), |web, styles, _| {
                web.follow(styles, id, node, line, start)
            });
            return None;
        }
        self.ask(dom, |p| {
            p.along(node, &line, &mut crate::timelines::Scopes::default())
        })
    }

    fn view_source(&mut self, dom: &DomView, node: NodeId) -> Option<NodeId> {
        self.ask(dom, |p| {
            p.nearest(node).or_else(|| dom.document.document_element())
        })
    }

    fn animate(&mut self, dom: &DomView, request: AnimationRequest) -> Option<AnimationNumber> {
        {
            // See the one of live pages.
            let services = &mut *self.services.borrow_mut();
            services.moves.go_to(dom);
            services.boxes.look.gather(dom, &mut services.scoped);
            let boxes = &services.boxes;
            let known = boxes.look.knows(request.node) && boxes.styles.as_ref().is_some_and(|s| s.get(request.node).is_some());
            if !known && !boxes.are_of(dom.version).0 && !too_deep(dom.document) {
                services.bring_up(dom, &self.cx, Need::Styles);
            }
        }
        self.with_web(Some(dom), |web, styles, cx| web.animate(styles, cx, request)).flatten()
    }

    fn set_animation_clock(&mut self, dom: &DomView, id: AnimationNumber, clock: AnimationClock) {
        self.with_web(Some(dom), |web, styles, cx| web.set_clock(styles, cx, id, clock));
    }

    fn set_animation_timing(&mut self, dom: &DomView, id: AnimationNumber, timing: AnimationTiming) {
        self.with_web(Some(dom), |web, styles, cx| web.set_timing(styles, cx, id, &timing));
    }

    fn set_animation_keyframes(&mut self, dom: &DomView, id: AnimationNumber, keyframes: Vec<AnimationKeyframe>, composite: AnimationComposite) {
        self.with_web(Some(dom), |web, styles, cx| web.set_keyframes(styles, cx, id, keyframes, composite));
    }

    fn animation_keyframes(&mut self, dom: &DomView, id: AnimationNumber) -> Vec<AnimationKeyframe> {
        self.update(dom, false);
        self.with_web(Some(dom), |web, styles, _| web.keyframes(styles, id)).unwrap_or_default()
    }

    fn animation(&mut self, dom: &DomView, id: AnimationNumber) -> Option<AnimationInfo> {
        self.with_web(Some(dom), |web, styles, cx| web.info(styles, cx, id)).flatten()
    }

    fn animations(&mut self, dom: &DomView, node: Option<NodeId>, below: bool) -> Vec<AnimationNumber> {
        self.update(dom, false);
        let list = self.with_web(Some(dom), |web, styles, cx| web.list(styles, dom.document, cx, node, below));
        list.unwrap_or_default()
    }

    fn animation_styles(&mut self, dom: &DomView, id: AnimationNumber) -> Option<Vec<(String, String)>> {
        self.update(dom, false);
        self.with_web(Some(dom), |web, styles, _| web.commit(styles, id)).flatten()
    }

    fn persist_animation(&mut self, dom: &DomView, id: AnimationNumber) {
        self.with_web(Some(dom), |web, styles, cx| web.persist(styles, cx, id));
    }

    fn drop_animation(&mut self, id: AnimationNumber) {
        self.with_web(None, |web, styles, cx| web.drop(styles, cx, id));
    }

    fn link_sheet(&mut self, view: &DomView, link: NodeId, known: u32) -> LinkSheet {
        self.services.borrow_mut().link_sheet(view.document, link, known)
    }

    fn set_link_sheet(&mut self, view: &DomView, link: NodeId, text: String) -> u32 {
        let services = &mut *self.services.borrow_mut();
        let stamp = services.set_link_sheet(view.document, link, text);
        (services.boxes.style_version, services.boxes.layout_version) = (u64::MAX, u64::MAX);
        stamp
    }

    fn script_font(&mut self, view: &DomView, number: u32, order: FontOrder) -> Option<bool> {
        let services = &mut *self.services.borrow_mut();
        if let FontOrder::Load { text, data } = order {
            return services.load_script_font(view.document, number, &text, data, true);
        }
        let fonts = services.fonts.take().unwrap_or_else(FontContext::new);
        let done = match order {
            FontOrder::Show => services.show_script_font(number, &fonts),
            _ => services.hide_script_font(number, &fonts),
        };
        services.fonts = Some(fonts);
        // Every line can have another size.
        services.boxes.index.clear();
        services.boxes.layout = None;
        (services.boxes.style_version, services.boxes.layout_version) = (u64::MAX, u64::MAX);
        Some(done)
    }

    fn sheet_fonts(&mut self, view: &DomView, load: Option<usize>) -> Vec<lean_js::SheetFont> {
        let services = &mut *self.services.borrow_mut();
        services.canvas_fonts.used = true;
        services.know_fonts(&self.cx, view.document);
        if let Some(face) = load.and_then(|i| services.canvas_fonts.faces.get(i)).cloned() {
            services.fetch_faces(vec![face]);
        }
        services.sheet_list(&services.canvas_fonts.faces, services.fonts.as_ref())
    }

    fn fonts_for(&mut self, view: &DomView, font: &CanvasFont, text: &str, load: Option<u32>) -> Option<Vec<FoundFont>> {
        let services = &mut *self.services.borrow_mut();
        if !services.loads_fonts() {
            return Some(Vec::new());
        }
        // As for a canvas, which waits as well.
        services.canvas_fonts.used = true;
        services.know_fonts(&self.cx, view.document);
        if load.is_some() {
            services.fetch_fonts(font, text);
        }
        Some(services.found_fonts(&services.canvas_fonts.faces, services.fonts.as_ref(), font, text))
    }

    fn computed_style(&mut self, view: &DomView, node: NodeId, property: &str) -> Option<String> {
        if property.starts_with("-lean-svg ") || property == "-lean-bbox" {
            // Many are only made to be measured, and need no layout.
            return match view.document.is_connected(node) {
                true => self.ask(view, |p| p.svg_query(node, property)),
                false => crate::svg_parts::query_loose(view.document, node, property),
            };
        }
        if let Some((which, name)) = pseudo_values::split(property) {
            return self.pseudo_value(view, node, which, name);
        }
        let tracks = tracks(property);
        self.update(view, tracks.is_some());
        if let Some(rows) = tracks {
            let services = self.services.borrow();
            let value = services.boxes.layout.as_ref().and_then(|l| l.grid_template(node, rows, &mut services.boxes.index.borrow_mut()));
            if value.is_some() {
                return value;
            }
        }
        {
            let services = self.services.borrow();
            let styles = services.boxes.styles.as_ref()?;
            if let Some(value) = other_value(view.document, styles, node, property) {
                return value;
            }
        }
        let style = self.services.borrow().boxes.styles.as_ref()?.get(node)?.clone();
        let used = is_sized(&style, property).then(|| self.ask(view, |p| Some(p.used(node)))).flatten().unwrap_or_default();
        let moves = self.services.borrow().moves.is_on;
        computed_value(&style, property, used, moves)
    }

    fn offers_services(&mut self) -> bool {
        let services = self.services.borrow();
        // In the process of a page, the browser knows the workers.
        if let Some(guest) = guest_of(&services.page.security) {
            guest.listen(services.bell.clone());
            return crate::service::may_have(&services.page.security);
        }
        let guest = services.page.security.guest();
        if let Some(guest) = &guest {
            guest.listen(services.bell.clone(), Some(services.group.clone()));
        }
        guest.is_some() && crate::service::may_have(&services.page.security)
    }

    fn service(&mut self, note: ServiceNote) -> Result<String, String> {
        let page = self.services.borrow().page.security.clone();
        if let Some(guest) = guest_of(&page) {
            return guest.told(note);
        }
        page.guest().ok_or("the document can have no such workers")?.told(note, &page)
    }

    fn service_transfer(
        &mut self,
        note: ServiceNote,
        transfer: lean_js::ServiceTransfer<'_>,
    ) -> Result<String, String> {
        let page = self.services.borrow().page.security.clone();
        if let Some(guest) = guest_of(&page) {
            return guest.transfer(note, transfer);
        }
        page.guest()
            .ok_or("the document can have no such workers")?
            .told_with(note, &page, Some(transfer))
    }

    fn databases(&mut self) -> Option<Arc<Databases>> {
        let services = self.services.borrow();
        let security = &services.page.security;
        if crate::far::line().is_some() {
            return Some(crate::far::databases::elsewhere(document_of(security)));
        }
        let profile = services.profile.as_ref().filter(|_| !security.origin().is_opaque())?;
        Some(crate::databases::of(profile, &security.origin().to_string(), &security.cache_site()))
    }

    fn empty_frame_inserted(&mut self, _: &DomView, element: NodeId) -> bool {
        let frames = &mut self.services.borrow_mut().frames;
        frames.stale = true;
        frames.tell_empty(element)
    }

    fn open_frame(&mut self, view: &DomView, element: NodeId) -> Option<FrameInit> {
        // Those of the shell show up with the next look at the document.
        self.services.borrow_mut().frames.stale = true;
        let origin = || self.services.borrow().blank_origin(view.document, element, &self.cx, self.clock, self.layout_budget);
        windows::may_open(view, element).then(|| {
            let (me, desk) = {
                let frames = &self.services.borrow().frames;
                (frames.seat.me, frames.desk.clone())
            };
            desk.borrow_mut().open(&self.services);
            blank(Some(origin()), desk, Whom::Within(me, element))
        })
    }

    fn chosen_files(&mut self, view: &DomView, input: NodeId) -> Option<Vec<ChosenFile>> {
        let files = &mut self.services.borrow_mut().files;
        files.tidy(view);
        files.told(input)
    }

    fn read_file(&mut self, id: u64, start: u64, into: &mut [u8]) -> bool {
        let services = &*self.services.borrow();
        let desk = services.frames.desk.borrow();
        desk.lent.read(services.page.security.origin(), id, start, into)
    }

    fn files_set(&mut self, view: &DomView, input: NodeId, files: Vec<InputFile>) {
        self.services.borrow_mut().set_files(view, input, files);
    }

    fn submit_form(&mut self, view: &DomView, form: NodeId, submitter: Option<NodeId>) -> bool {
        self.services.borrow_mut().files.tidy(view);
        let services = &*self.services.borrow();
        let (doc, page) = (view.document, &services.page.security);
        if page.is_sandboxed("allow-forms") {
            return true;
        }
        let to = forms::submission(doc, form, submitter, page.url(), &page.base(doc), services.encoding, &services.files);
        let Some(Submission { url, body, window }) = to else { return true };
        // The page itself stays where it is.
        let Goal::Window(id) = services.frames.goal(&window) else { return false };
        if page.allows_form_action(&url) {
            let initiator = Some(page.as_form_initiator());
            let to = Navigation { url: url.into(), post: body, initiator, ..Navigation::default() };
            let lead = Asker::of(services).lead(Whom::Window(id), to, Step::New, false);
            lead.into_iter().for_each(|l| services.frames.desk.borrow_mut().post(l));
        }
        true
    }

    fn match_media(&mut self, query: &str) -> bool {
        MediaQueryList::parse(query).matches(&self.cx)
    }

    fn now(&mut self) -> f64 {
        self.clock.now().as_secs_f64() * 1000.0
    }

    fn unix_time_origin(&mut self) -> Option<f64> {
        self.clock.unix_origin()
    }
}
