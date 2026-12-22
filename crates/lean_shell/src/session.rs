//! A live page: a document whose scripts keep running, that answers input and
//! says when it looks different.
//!
//! A [`PageSession`] belongs to one thread, the page thread; none of its parts
//! can leave it. The owner feeds it [`Command`]s, calls [`PageSession::run`]
//! when [`PageSession::wake_at`] says so, and once per frame
//! [`PageSession::refresh`], which brings styles and layout up to date and
//! tells whether there is something new to paint. What the browser around the
//! page has to do comes back as [`Update`]s.
//!
//! ```text
//! input, timers, network, animation frames -> script, default actions
//!        -> changes of the document -> restyle -> layout -> new generation
//! ```
//!
//! Any number of tasks between two frames cost one style and layout pass, and
//! none if nothing visible has changed.
//!
//! `lean_js` offers no hooks for typed input events, navigation, history and
//! scrolling yet. `session/bridge.js` adds them; see there.

mod edit;
mod forms;
mod hit;
mod input;
mod keys;
pub(crate) mod view;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_dom::{atoms as a, parse_html_with, Document, NodeId, ParseOptions};
use lean_js::{InterruptHandle, MutationRecord, Mutations};
use lean_layout::LayoutResult;
use lean_net::{Client, MemoryCookieJar, Response};
use lean_paint::{FontContext, ImageStore, Rect};
use lean_style::{BackgroundImage, Damage, Display, ElementStates, StyleChange, StyleContext, StyleMap, Url};

pub use edit::{Motion, TextEdit};
pub use input::{MouseKind, Overlay, Popup};
pub use keys::{Key, Mods};
pub use lean_style::Cursor;

use crate::css::{document_base, load_sheets, CssCache};
use crate::images::{pick_image_source, ACCEPT_IMAGE};
use crate::loader::clear_noscript;
use crate::options::{Budget, LoadOptions, Viewport};
use crate::page::{LoadedImage, PageError, ResourceError};
use crate::pool::{Fetcher, Job};
use crate::script_host::{too_deep, Services, ShellHost};
use crate::scripts::live::{no_scripts, Live};
use crate::scripts::{plan, start_fetches, DriverInput};
use crate::security::{
    fetch_document, Destination, Initiator, PageSecurity, Policy, ReferrerPolicy, ScriptContext, SubresourceRequest,
};
use crate::urls::{parse_input_url, resolve_url};
use hit::{BoxHits, HitTest, Scene};
use view::{refresh_sheets, Images, LiveHost, View};

/// The script that connects a page to its session.
const BRIDGE: &str = include_str!("session/bridge.js");
/// Script tasks run for about this long before the page looks at its input
/// and paints. A single task may take longer.
const SLICE: Duration = Duration::from_millis(8);
/// Threads that fetch for a page that is loaded.
const IDLE_WORKERS: usize = 2;
/// Parallel image requests.
const IMAGE_WORKERS: usize = 6;

/// How a live page behaves.
#[derive(Clone, Debug)]
pub struct SessionOptions {
    /// Limits and viewport of the load. `scripts.budget` limits a single task:
    /// one that takes longer than half of it is stopped.
    pub load: LoadOptions,
    /// Time between two rounds of timers while the page is hidden.
    pub hidden_interval: Duration,
    /// A page hidden for this long is frozen: no timers, no network.
    pub freeze_after: Duration,
    /// The first frame waits this long for images.
    pub image_patience: Duration,
    /// Lets `document.cookie` read and write this jar, which should be the one
    /// the client was configured with. See
    /// [`PageLoader::with_script_cookies`](crate::PageLoader::with_script_cookies).
    pub script_cookies: Option<Arc<MemoryCookieJar>>,
}

impl Default for SessionOptions {
    fn default() -> Self {
        let mut load = LoadOptions::default();
        load.scripts.budget = Duration::from_secs(10);
        SessionOptions {
            load,
            hidden_interval: Duration::from_secs(1),
            freeze_after: Duration::from_secs(300),
            image_patience: Duration::from_millis(500),
            script_cookies: None,
        }
    }
}

/// Where to go.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Navigation {
    /// The URL, with its fragment.
    pub url: String,
    /// The body of a form sent with POST.
    pub post: Option<Vec<u8>>,
    /// The page that leads there; `None` if the user asked for it. See
    /// [`LoadOptions::initiator`].
    pub initiator: Option<Initiator>,
}

impl Navigation {
    /// Opens an address, as typed: nobody leads there.
    pub fn to(url: impl Into<String>) -> Self {
        Navigation { url: url.into(), ..Navigation::default() }
    }
}

/// Ends a session from another thread, also in the middle of a script.
#[derive(Clone, Default)]
pub struct Cancel(Arc<(AtomicBool, Mutex<Option<InterruptHandle>>)>);

impl Cancel {
    /// Stops a running script for good.
    pub fn cancel(&self) {
        self.0 .0.store(true, Ordering::SeqCst);
        if let Some(handle) = &*self.0 .1.lock().unwrap_or_else(|e| e.into_inner()) {
            handle.interrupt();
        }
    }

    /// Whether [`cancel`](Self::cancel) was called.
    pub fn is_cancelled(&self) -> bool {
        self.0 .0.load(Ordering::SeqCst)
    }

    fn arm(&self, handle: InterruptHandle) {
        let mut slot = self.0 .1.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_cancelled() {
            handle.interrupt();
        }
        *slot = Some(handle);
    }
}

/// What the page is told. Points and lengths are CSS px; points are relative
/// to the viewport.
#[derive(Clone, Debug)]
pub enum Command {
    /// The pointer moved or a button changed.
    Mouse {
        /// What happened.
        kind: MouseKind,
        /// Where.
        point: (f32, f32),
        /// Modifier keys.
        mods: Mods,
    },
    /// The wheel or a trackpad moved while the page listens to that. The page
    /// answers with [`Update::WheelDefault`] unless it handles the event.
    Wheel {
        /// Where the pointer is.
        point: (f32, f32),
        /// Distance; positive is further down the page.
        delta: (f32, f32),
        /// Modifier keys.
        mods: Mods,
        /// From a wheel with notches. Passed back.
        notched: bool,
    },
    /// A key went down or, with `down` off, up.
    Key {
        /// The key.
        key: Key,
        /// Modifier keys.
        mods: Mods,
        /// Down or up.
        down: bool,
        /// The clipboard, if the key pastes.
        paste: Option<String>,
    },
    /// An entry of the list in [`Update::Popup`] was chosen, or the list was
    /// closed.
    Choose(Option<usize>),
    /// The page was scrolled to this offset.
    Scroll(f32, f32),
    /// The window has another size.
    Resize(Viewport),
    /// The tab was brought to the front or sent to the back.
    Visible(bool),
    /// Freezes the page now if it is hidden.
    Freeze,
    /// The history moved to another entry of this document.
    Travel {
        /// Its URL.
        url: String,
        /// Its number, from [`Update::SameDocument`]; 0 is the first entry.
        state: u32,
    },
    /// Follow a fragment of the current URL, as a link would.
    Fragment(String),
    /// Runs a script and answers with [`Update::Evaluated`].
    Eval(String),
    /// Asks whether the visible text contains this: [`Update::Contains`].
    Contains(String),
}

/// What the page wants from the browser around it, or tells it.
#[derive(Clone, Debug, PartialEq)]
pub enum Update {
    /// Leave this page.
    Navigate {
        /// Where to.
        to: Navigation,
        /// In a new tab.
        new_tab: bool,
        /// Without an entry in the history.
        replace: bool,
    },
    /// Load this page again.
    Reload,
    /// Go back (negative) or forward in the history.
    Travel(i32),
    /// The URL changed without a load: a fragment or `history.pushState`.
    SameDocument {
        /// The new URL.
        url: String,
        /// The number of the history entry, for [`Command::Travel`].
        state: u32,
        /// Whether this is a new entry.
        push: bool,
    },
    /// Scroll the page to this offset.
    ScrollTo(f32, f32),
    /// The title changed.
    Title(String),
    /// What is under the pointer.
    Hover {
        /// The shape of the pointer.
        cursor: Cursor,
        /// The address of the link there.
        link: Option<String>,
    },
    /// Show or close the list of a `<select>`.
    Popup(Option<Popup>),
    /// The clipboard gets this text.
    Clipboard(String),
    /// The page did nothing with a key, so the browser may scroll.
    KeyDefault(Key, Mods),
    /// The page did nothing with the wheel, so the browser scrolls.
    WheelDefault {
        /// From [`Command::Wheel`].
        delta: (f32, f32),
        /// From [`Command::Wheel`].
        notched: bool,
    },
    /// Which input the page has to see before the browser acts on it.
    Listens(Listens),
    /// Output of `console` and uncaught errors.
    Console(String),
    /// The answer to [`Command::Eval`]: the value, or the error.
    Evaluated(Result<String, String>),
    /// The answer to [`Command::Contains`].
    Contains(bool),
}

/// Input that a page listens to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Listens {
    /// Scripts listen to keys, or a control has the focus.
    pub keys: bool,
    /// Scripts listen to the wheel.
    pub wheel: bool,
    /// Scripts may keep the wheel from scrolling.
    pub blocking_wheel: bool,
    /// A text field has the focus.
    pub editing: bool,
}

/// Bytes a live page holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionMemory {
    /// The document.
    pub dom: usize,
    /// Computed styles and style sheets kept for scripts.
    pub styles: usize,
    /// Boxes, lines and shaped text.
    pub layout: usize,
    /// Image files as downloaded.
    pub images_encoded: usize,
    /// Decoded image pixels.
    pub images_decoded: usize,
    /// Glyphs and font tables, without the index of the system fonts.
    pub fonts: usize,
    /// The script heap with everything the engine allocated for it.
    pub script: usize,
}

/// A document that has arrived but is not parsed yet. The session borrows
/// from it.
pub struct Arrived {
    url: Url,
    status: u16,
    response: Option<Response>,
    security: PageSecurity,
    options: SessionOptions,
    client: Arc<Client>,
    errors: Vec<ResourceError>,
}

impl Arrived {
    /// Fetches the document of a page. Blocks.
    pub fn fetch(client: &Arc<Client>, to: &Navigation, mut options: SessionOptions) -> Result<Arrived, PageError> {
        let url = parse_input_url(&to.url).map_err(PageError::InvalidUrl)?;
        options.load.initiator.clone_from(&to.initiator);
        let load = &options.load;
        let (initiator, post) = (load.initiator.as_ref(), to.post.as_deref());
        let fetched =
            fetch_document(client, &url, initiator, post, load.overall_deadline, load.max_document_bytes)
                .map_err(|message| PageError::Fetch { url: url.to_string(), message })?;
        let response = fetched.response;
        let url = Url::parse(&response.final_url).unwrap_or(url);
        Ok(Arrived {
            security: PageSecurity::new(&url, &response.headers, fetched.address_space),
            url,
            status: response.status,
            response: Some(response),
            options,
            client: client.clone(),
            errors: Vec::new(),
        })
    }

    /// The URL after redirects.
    pub fn url(&self) -> &str {
        self.url.as_str()
    }

    /// HTTP status (200 for files and data URLs).
    pub fn status(&self) -> u16 {
        self.status
    }

    /// Sub-resources that failed, once the session is over.
    pub fn errors(&self) -> &[ResourceError] {
        &self.errors
    }
}

/// The document, with or without a script engine around it.
enum Engine<'a> {
    Live(Box<Live<'a>>),
    /// Pages without scripts never pay for V8.
    Still(Box<Document>),
}

impl Engine<'_> {
    fn doc<R>(&self, f: impl FnOnce(&Document) -> R) -> R {
        match self {
            Engine::Live(l) => l.js().with_document(f),
            Engine::Still(d) => f(d),
        }
    }

    /// Changes the document without script noticing.
    fn edit<R>(&mut self, f: impl FnOnce(&mut Document) -> R) -> R {
        match self {
            Engine::Live(l) => l.js_mut().with_document_mut(f),
            Engine::Still(d) => f(d),
        }
    }
}

/// The classes and ids that elements had when their styles were computed.
/// `lean_js` reports that an attribute changed but not what it was before,
/// and `lean_style` needs that for these two.
#[derive(Default)]
struct Before {
    /// Index into `texts` by node, 0 for none.
    classes: Vec<u32>,
    ids: Vec<u32>,
    texts: Vec<Rc<str>>,
    known: HashMap<Rc<str>, u32>,
}

impl Before {
    fn number(&mut self, text: Option<&str>) -> u32 {
        let Some(text) = text else { return 0 };
        if let Some(i) = self.known.get(text) {
            return *i;
        }
        let text: Rc<str> = text.into();
        self.texts.push(text.clone());
        let i = self.texts.len() as u32;
        self.known.insert(text, i);
        i
    }

    fn get(&self, node: NodeId, class: bool) -> Option<Box<str>> {
        let table = if class { &self.classes } else { &self.ids };
        let i = *table.get(node.index())? as usize;
        self.texts.get(i.checked_sub(1)?).map(|t| (&**t).into())
    }

    fn put(&mut self, doc: &Document, node: NodeId) {
        if !doc.is_element(node) {
            return;
        }
        let (class, id) = (self.number(doc.attr(node, a::CLASS)), self.number(doc.attr(node, a::ID)));
        let n = node.index();
        for (table, value) in [(&mut self.classes, class), (&mut self.ids, id)] {
            if value != 0 && table.len() <= n {
                table.resize(n + 1, 0);
            }
            if let Some(slot) = table.get_mut(n) {
                *slot = value;
            }
        }
    }

    fn put_tree(&mut self, doc: &Document, root: NodeId) {
        self.put(doc, root);
        for n in doc.descendants(root) {
            self.put(doc, n);
        }
    }
}

/// `value`, `checked` and `selected` of a control before the user changed it.
type Defaults = (Option<String>, bool, bool);

/// Names of the bridge in the page.
struct Bridge {
    name: String,
    probe: String,
}

/// What has to be brought up to date before the next frame.
#[derive(Default)]
struct Pending {
    changes: Vec<StyleChange>,
    /// The changes are not known; style everything.
    all: bool,
    /// Something changed that shows even with the same styles.
    layout: bool,
    /// Pictures may have come or gone.
    images: bool,
    title: bool,
}

impl Pending {
    fn any(&self) -> bool {
        self.all || self.layout || self.images || self.title || !self.changes.is_empty()
    }
}

/// Attributes that change boxes without a style: controls, pictures, tables.
fn shows_itself(name: &str) -> bool {
    matches!(
        name,
        "value" | "checked" | "selected" | "placeholder" | "type" | "src" | "srcset" | "sizes" | "width" | "height"
            | "rows" | "cols" | "size" | "open" | "colspan" | "rowspan" | "span" | "label" | "start" | "alt" | "min"
            | "max" | "low" | "high" | "multiple" | "poster" | "media" | "reversed"
    )
}

fn connected(doc: &Document, node: NodeId) -> bool {
    doc.is_alive(node) && doc.ancestors(node).last() == Some(doc.root())
}

/// Whether an element and all around it are displayed.
fn displayed(doc: &Document, styles: &StyleMap, node: NodeId) -> bool {
    std::iter::once(node)
        .chain(doc.ancestors(node))
        .filter(|&n| doc.is_element(n))
        .all(|n| styles.get(n).is_some_and(|s| s.layout.display != Display::None))
}

/// The base for relative URLs, unless the policies forbid the page to set it.
fn allowed_base(doc: &Document, page: &Url, security: &PageSecurity) -> Url {
    let base = document_base(doc, page);
    if base != *page && !security.allows_base(&base) {
        return page.clone();
    }
    base
}

/// Whether a document may claim to be at `to` without a load
/// (`history.pushState`; "can have its URL rewritten" in the HTML standard).
fn may_become(page: &Url, to: &Url) -> bool {
    let site = |u: &Url| {
        let port = u.port_or_known_default();
        (u.scheme().to_owned(), u.username().to_owned(), u.password().map(str::to_owned), u.host_str().map(str::to_owned), port)
    };
    let file = page.scheme() == "file";
    let web = matches!(page.scheme(), "http" | "https");
    site(page) == site(to) && (web || page.path() == to.path() && (file || page.query() == to.query()))
}

/// Whether there are inline event handlers. They need scripts without a
/// `<script>`.
fn has_handlers(doc: &Document) -> bool {
    doc.descendants(doc.root())
        .filter(|&n| doc.is_element(n))
        .any(|n| doc.attrs(n).any(|a| doc.atom_str(a.name).starts_with("on")))
}

/// Resolves the address of a link or form: `None` for those that lead nowhere
/// (`javascript:`, `mailto:`) or that a page must not open.
pub fn resolve_link(page: &Url, base: &Url, href: &str) -> Option<Url> {
    let href = href.trim();
    // Fragments of a `data:` document cannot be joined to other bases.
    let base = if page.scheme() == "data" && href.starts_with('#') { page } else { base };
    let url = base.join(href).ok()?;
    match url.scheme() {
        "http" | "https" => Some(url),
        "file" => (page.scheme() == "file").then_some(url),
        "data" => (page.scheme() == "data" && href.starts_with('#')).then_some(url),
        _ => None,
    }
}

/// Decodes `%XX`, and `+` in form data. Broken sequences stay as they are.
pub(crate) fn decode(text: &str, plus: bool) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |at: usize| bytes.get(at).and_then(|b| (*b as char).to_digit(16));
        match (bytes[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
            (b'+', ..) if plus => out.push(b' '),
            (b, ..) => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A string literal of JavaScript.
fn js_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if c < ' ' || c == '\u{2028}' || c == '\u{2029}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A name that a page cannot guess.
fn random_name() -> String {
    use std::hash::{BuildHasher, Hasher};
    let part = || std::collections::hash_map::RandomState::new().build_hasher().finish();
    format!("lean{:016x}{:016x}", part(), part())
}

/// A live page. See the module documentation.
pub struct PageSession<'a> {
    engine: Engine<'a>,
    view: Rc<RefCell<View>>,
    services: Rc<RefCell<Services>>,
    options: &'a SessionOptions,
    client: Arc<Client>,
    /// What the document is and allows. A new document has another session.
    security: Arc<PageSecurity>,
    /// For requests after the load: no deadline and no total.
    budget: Arc<Budget>,
    /// The URL the document was loaded from.
    page_url: &'a Url,
    base: Url,
    /// The URL now, after `pushState` and fragments.
    url: Url,
    /// Number of the current history entry, and the last one given out.
    entry: u32,
    last_entry: u32,
    title: String,
    bridge: Option<Bridge>,
    before: Option<Before>,
    pending: Pending,
    /// The layout that was reported last.
    seen: u64,
    hits: Box<dyn HitTest>,
    pictures: Option<Fetcher<String>>,
    pictures_in_flight: usize,
    /// When results from the network are looked for again. They wake nobody.
    poll_at: Instant,
    poll: Duration,
    visible: bool,
    hidden_since: Instant,
    hidden_turn: Instant,
    frozen: bool,
    settled_pool: bool,
    updates: Vec<Update>,
    input: input::Input,
    /// For resetting forms.
    defaults: Vec<(NodeId, Defaults)>,
    listens: Listens,
    known: HashSet<String>,
    /// To be scrolled to once the layout is up to date: an element and
    /// `block` of `scrollIntoView`.
    show: Option<(NodeId, String)>,
    /// Limits of the scroll offset as last told to the page.
    told: (f32, f32),
}

impl<'a> PageSession<'a> {
    /// Parses the document, loads its style sheets, runs its scripts and makes
    /// the first layout. `fonts` is reused if there is one. Blocks; `None` if
    /// it was cancelled.
    pub fn open(
        arrived: &'a mut Arrived,
        fragment: Option<&str>,
        fonts: Option<FontContext>,
        visible: bool,
        cancel: &Cancel,
    ) -> Option<PageSession<'a>> {
        let started = Instant::now();
        let Arrived { url, response, security, options, client, errors, .. } = arrived;
        let (page_url, options): (&'a Url, &'a SessionOptions) = (url, options);
        let opts = &options.load;
        let resp = response.take()?;
        let budget = Arc::new(Budget::new(opts, started));
        let endless = LoadOptions {
            max_resources: usize::MAX,
            total_byte_budget: usize::MAX >> 1,
            overall_deadline: Duration::from_secs(10 * 365 * 86_400),
            ..opts.clone()
        };
        let live_budget = Arc::new(Budget::new(&endless, started));

        let mut security = security.clone();
        let scripting = opts.scripts.enabled && security.allows_scripts();
        let parse = ParseOptions {
            encoding_hint: resp.charset.as_deref(),
            scripting,
        };
        let mut document = parse_html_with(&resp.body, &parse);
        drop(resp);
        security.add_meta(&document);
        security.sanitize(&mut document);
        let mut security = Arc::new(security);
        let mut base = allowed_base(&document, page_url, &security);
        let vp = opts.viewport;
        let mut cx = StyleContext::new(vp.width, vp.height).with_base_url(page_url.as_str());
        cx.device_pixel_ratio = vp.device_pixel_ratio;
        let plan = scripting
            .then(|| plan(&document, &base, &security).or_else(|| has_handlers(&document).then(no_scripts)))
            .flatten();
        let fetcher = plan.as_ref().map(|p| start_fetches(p, client, &security, &live_budget, opts));
        let mut cache = CssCache::new();
        let css = load_sheets(
            client, &security, &document, &base, &cx, opts, &budget, errors, &mut cache, plan.is_some(),
        );
        if cancel.is_cancelled() {
            return None;
        }

        let page = ScriptContext { security: security.clone(), cookies: options.script_cookies.clone() };
        let mut services = Services::new(page, css.sheets, cache, &document);
        services.signature = 0;
        let live = plan.is_some();
        if live {
            refresh_sheets(&mut services, &cx, &document);
        }
        let services = Rc::new(RefCell::new(services));
        let bridge = Bridge { name: random_name(), probe: random_name() };
        let view = Rc::new(RefCell::new(View {
            cx: cx.clone(),
            states: ElementStates::new(),
            styles: None,
            layout: None,
            old: None,
            generation: 0,
            style_version: None,
            layout_version: None,
            computed: false,
            fonts,
            images: Images {
                store: ImageStore::new(opts.image_decoded_budget),
                by_url: HashMap::new(),
                by_node: HashMap::new(),
            },
            scroll: (0.0, 0.0),
            secret: random_name(),
            messages: Vec::new(),
            probing: false,
            probed: None,
            console: Vec::new(),
        }));

        let mut engine = match (plan, fetcher) {
            (Some(plan), Some(fetcher)) => {
                let shell =
                    ShellHost::new(services.clone(), cx, vp, opts.scripts.console, opts.scripts.budget);
                let host = LiveHost { shell, services: services.clone(), view: view.clone() };
                let input = DriverInput {
                    document,
                    plan,
                    page_url,
                    opts,
                    fetcher,
                    services: services.clone(),
                    host: Box::new(host),
                    errors,
                };
                match Live::new(input) {
                    Ok(live) => Engine::Live(Box::new(live)),
                    Err(failed) => {
                        document = failed.1;
                        Engine::Still(Box::new(document))
                    }
                }
            }
            _ => Engine::Still(Box::new(document)),
        };
        let mut connected = false;
        if let Engine::Live(live) = &mut engine {
            cancel.arm(live.js().interrupt_handle());
            let secret = view.borrow().secret.clone();
            let source = format!("{BRIDGE}(\"{}\", \"{secret}\", \"{}\")", bridge.name, bridge.probe);
            connected = live.eval(&source).is_ok();
            live.run_document(&|| cancel.is_cancelled());
            if cancel.is_cancelled() {
                return None;
            }
            live.run(|js| js.hide_unslotted());
            live.turn(SLICE, true, Instant::now());
        }
        if scripting {
            engine.edit(clear_noscript);
        }
        if let Engine::Live(live) = &engine {
            security = live.security().clone();
        }
        base = engine.doc(|d| allowed_base(d, page_url, &security));
        let mut current = page_url.clone();
        if let Some(f) = fragment {
            current.set_fragment(Some(f));
        }
        let now = Instant::now();
        let mut s = PageSession {
            engine,
            view,
            services,
            options,
            client: client.clone(),
            security,
            budget: live_budget,
            page_url,
            base,
            url: current,
            entry: 0,
            last_entry: 0,
            title: String::new(),
            bridge: connected.then_some(bridge),
            before: None,
            pending: Pending { all: true, title: true, ..Pending::default() },
            seen: 0,
            hits: Box::new(BoxHits::default()),
            pictures: None,
            pictures_in_flight: 0,
            poll_at: now,
            poll: Duration::from_millis(2),
            visible,
            hidden_since: now,
            hidden_turn: now,
            frozen: false,
            settled_pool: false,
            updates: Vec::new(),
            input: input::Input::default(),
            defaults: Vec::new(),
            listens: Listens::default(),
            known: HashSet::new(),
            show: None,
            told: (-1.0, -1.0),
        };
        if let Engine::Live(live) = &mut s.engine {
            // Everything is styled from scratch, so what changed does not matter.
            live.take_mutations();
            let mut before = Before::default();
            live.js().with_document(|d| before.put_tree(d, d.root()));
            s.before = Some(before);
        }
        s.scan_handlers();
        s.after_script();
        s.pending.all = true;
        let target = s.url.fragment().and_then(|f| s.engine.doc(|d| fragment_target(d, f)));
        s.view.borrow_mut().states.set_target(target);
        if !s.first_frame(cancel) {
            return None;
        }
        s.autofocus();
        s.refresh();
        Some(s)
    }

    /// Styles the page, waits a little for its images and lays it out.
    fn first_frame(&mut self, cancel: &Cancel) -> bool {
        {
            let services = &mut *self.services.borrow_mut();
            let v = &mut *self.view.borrow_mut();
            self.engine.doc(|doc| {
                if !too_deep(doc) {
                    if matches!(self.engine, Engine::Live(_)) {
                        refresh_sheets(services, &v.cx, doc);
                    }
                    v.style_all(doc, &services.sheets);
                }
            });
        }
        self.find_images();
        let until = Instant::now() + self.options.image_patience;
        while self.pictures_in_flight > 0 && Instant::now() < until {
            if cancel.is_cancelled() {
                return false;
            }
            self.receive_images(Duration::from_millis(10));
        }
        self.pending.images = false;
        self.refresh();
        !cancel.is_cancelled()
    }

    // ----- state -----

    /// The URL now.
    pub fn url(&self) -> &str {
        self.url.as_str()
    }

    /// The box of the first link whose text or address contains `text`, in
    /// page coordinates.
    pub fn find_link(&self, text: &str) -> Option<Rect> {
        let links = self.engine.doc(|d| {
            let link = |&n: &NodeId| d.tag(n) == Some(a::A) && d.attr(n, a::HREF).is_some();
            let has = |&n: &NodeId| {
                d.attr(n, a::HREF).is_some_and(|h| h.contains(text)) || d.text_content(n).contains(text)
            };
            d.descendants(d.root()).filter(link).filter(has).collect::<Vec<_>>()
        });
        links.into_iter().filter_map(|n| self.rect_of(n)).map(|r| r.0).find(|r| r.width > 0.0 && r.height > 0.0)
    }

    /// The scroll offset, as last told.
    pub fn scroll(&self) -> (f32, f32) {
        self.view.borrow().scroll
    }

    /// The title, or an empty string.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Counts layouts. A new number means that the page looks different.
    pub fn generation(&self) -> u64 {
        self.view.borrow().generation
    }

    /// Runs `f` with everything needed to paint. `None` before the first
    /// layout.
    pub fn paint<R>(&self, f: impl FnOnce(&LayoutResult, &FontContext, &ImageStore) -> R) -> Option<R> {
        let v = &mut *self.view.borrow_mut();
        let fonts = v.fonts.get_or_insert_with(FontContext::new);
        v.layout.as_ref().map(|l| f(l, fonts, &v.images.store))
    }

    /// The layout before the current one, for finding out what changed. Drop
    /// it soon.
    pub fn take_old_layout(&self) -> Option<LayoutResult> {
        self.view.borrow_mut().old.take()
    }

    /// Viewport rectangles of the outermost `position: fixed` elements.
    pub fn fixed_boxes(&self) -> Vec<Rect> {
        let v = self.view.borrow();
        let (Some(styles), Some(layout)) = (&v.styles, &v.layout) else { return Vec::new() };
        let is_fixed = |st: &lean_style::ComputedStyle| st.layout.position == lean_style::Position::Fixed;
        if !styles.styles().iter().any(|s| is_fixed(s)) {
            return Vec::new();
        }
        let shown = |n: &NodeId| styles.get(*n).is_some_and(|s| is_fixed(s) && s.layout.display != Display::None);
        self.engine.doc(|doc| {
            let nodes = doc.descendants(doc.root()).filter(shown);
            nodes.filter_map(|n| layout.node_rect(n)).collect()
        })
    }

    /// Where the fragment of the URL leads, as a vertical offset.
    pub fn anchor(&self) -> Option<f32> {
        self.anchor_of(self.url.fragment()?)
    }

    fn anchor_of(&self, fragment: &str) -> Option<f32> {
        if fragment.is_empty() {
            return Some(0.0);
        }
        let v = self.view.borrow();
        let layout = v.layout.as_ref()?;
        self.engine.doc(|doc| match fragment_target(doc, fragment) {
            // An empty or hidden anchor has no box: use what is around it.
            Some(n) => std::iter::once(n)
                .chain(doc.ancestors(n))
                .find_map(|n| layout.node_rect(n))
                .map(|r| r.y),
            None => decode(fragment, false).eq_ignore_ascii_case("top").then_some(0.0),
        })
    }

    /// The origin and the policies of the document. Its
    /// [`warnings`](PageSecurity::warnings) list what was blocked.
    pub fn security(&self) -> &PageSecurity {
        &self.security
    }

    /// Whether scripts run on this page.
    pub fn has_scripts(&self) -> bool {
        matches!(self.engine, Engine::Live(_))
    }

    /// Whether the page waits for something from the network.
    pub fn is_fetching(&self) -> bool {
        let scripts = match &self.engine {
            Engine::Live(l) => l.in_flight() > 0 || !l.loaded(),
            Engine::Still(_) => false,
        };
        scripts || self.pictures_in_flight > 0
    }

    /// Whether the page is frozen.
    pub fn is_frozen(&self) -> bool {
        self.frozen
    }

    /// Whether [`refresh`](Self::refresh) has work.
    pub fn is_dirty(&self) -> bool {
        let v = self.view.borrow();
        self.pending.any() || v.computed || self.show.is_some() || v.generation != self.seen
    }

    /// Whether a script waits for [`animate`](Self::animate).
    pub fn wants_animation(&self) -> bool {
        match &self.engine {
            Engine::Live(l) => self.visible && l.wants_frame(),
            Engine::Still(_) => false,
        }
    }

    /// When [`run`](Self::run) should be called even without input.
    pub fn wake_at(&self, now: Instant) -> Option<Instant> {
        if self.frozen {
            return None;
        }
        let mut at = None;
        let mut add = |t: Option<Instant>| {
            at = match (at, t) {
                (Some(a), Some(b)) => Some(std::cmp::min::<Instant>(a, b)),
                (a, b) => a.or(b),
            }
        };
        if let Engine::Live(l) = &self.engine {
            let due = l.due(now);
            add(if self.visible { due } else { due.map(|d| d.max(self.hidden_turn)) });
            if l.in_flight() > 0 {
                add(Some(self.poll_at));
            }
        }
        if self.pictures_in_flight > 0 {
            add(Some(self.poll_at));
        }
        if !self.visible {
            add(Some(self.hidden_since + self.options.freeze_after));
        }
        at
    }

    /// Takes what the page wants from the browser.
    pub fn take_updates(&mut self) -> Vec<Update> {
        std::mem::take(&mut self.updates)
    }

    /// What the page holds.
    pub fn memory(&mut self) -> SessionMemory {
        let script = match &mut self.engine {
            Engine::Live(l) => {
                let m = l.memory();
                m.heap_total + m.external
            }
            Engine::Still(_) => 0,
        };
        let dom = self.engine.doc(|d| d.memory_usage().total());
        let v = self.view.borrow();
        let images = v.images.store.memory_usage();
        let css: usize = self.services.borrow().css.values().flatten().map(|c| c.text.len()).sum();
        SessionMemory {
            dom,
            styles: v.styles.as_ref().map_or(0, |s| s.memory_usage().total()) + css,
            layout: v.layout.as_ref().map_or(0, |l| l.memory_usage()),
            images_encoded: images.encoded_bytes,
            images_decoded: images.decoded_bytes,
            fonts: v.fonts.as_ref().map_or(0, |f| {
                let m = f.memory_usage();
                m.registered_font_bytes + m.glyph_cache_bytes + m.lookup_bytes
            }),
            script,
        }
    }

    /// Ends the page and gives the fonts back for the next one.
    pub fn close(self) -> Option<FontContext> {
        if self.options.load.scripts.console {
            for warning in self.security.warnings() {
                eprintln!("leanium: security: {}: {warning}", self.page_url);
            }
        }
        let PageSession { engine, view, services, .. } = self;
        drop(engine);
        drop(services);
        let fonts = view.borrow_mut().fonts.take();
        fonts
    }

    // ----- the event loop -----

    /// Tells the page something.
    pub fn command(&mut self, command: Command, now: Instant) {
        match command {
            Command::Mouse { kind, point, mods } => self.mouse(kind, point, mods, now),
            Command::Wheel { point, delta, mods, notched } => self.wheel(point, delta, mods, notched),
            Command::Key { key, mods, down, paste } => self.key(key, mods, down, paste),
            Command::Choose(option) => self.choose(option),
            Command::Scroll(x, y) => self.scrolled(x, y),
            Command::Resize(v) => self.resize(v),
            Command::Visible(on) => self.set_visible(on, now),
            Command::Freeze => {
                if !self.visible {
                    self.freeze();
                }
            }
            Command::Travel { url, state } => self.travel(&url, state),
            Command::Fragment(f) => {
                let mut to = self.url.clone();
                to.set_fragment(Some(&f));
                self.go_to_fragment(to);
            }
            Command::Eval(source) => {
                let result = match &mut self.engine {
                    Engine::Live(l) => l.eval(&source).map(|v| v.to_string()),
                    Engine::Still(_) => Err("this page runs no scripts".into()),
                };
                self.after_script();
                self.updates.push(Update::Evaluated(result));
            }
            Command::Contains(text) => {
                self.refresh();
                let all = self.text();
                self.updates.push(Update::Contains(all.contains(&text)));
            }
        }
    }

    /// Runs what is due: results from the network, timers. Returns after a few
    /// milliseconds unless a single task takes longer.
    pub fn run(&mut self, now: Instant) {
        if self.frozen {
            return;
        }
        if !self.visible && now >= self.hidden_since + self.options.freeze_after {
            return self.freeze();
        }
        let timers = self.visible || now >= self.hidden_turn;
        if timers && !self.visible {
            self.hidden_turn = now + self.options.hidden_interval;
        }
        let mut arrived = false;
        if let Engine::Live(l) = &mut self.engine {
            let before = l.in_flight();
            l.turn(SLICE, timers, now);
            arrived = l.in_flight() != before;
            if l.loaded() && l.in_flight() == 0 && !self.settled_pool {
                self.settled_pool = true;
                l.shrink_pool(|| Fetcher::new(&self.client, &self.security, &self.budget, IDLE_WORKERS));
            }
            self.after_script();
        }
        arrived |= self.receive_images(Duration::ZERO);
        // The longer nothing comes, the less often it is worth looking.
        self.poll = if arrived { Duration::from_millis(2) } else { (self.poll * 2).min(Duration::from_millis(32)) };
        self.poll_at = Instant::now() + self.poll;
    }

    /// Runs the callbacks of `requestAnimationFrame`; once per frame.
    pub fn animate(&mut self) {
        if !self.wants_animation() {
            return;
        }
        if let Engine::Live(l) = &mut self.engine {
            l.animation_frame();
        }
        self.after_script();
    }

    /// Collects what a script has done: changes, messages, output.
    fn after_script(&mut self) {
        for _ in 0..50 {
            let mutations = match &mut self.engine {
                Engine::Live(l) => l.take_mutations(),
                Engine::Still(_) => return,
            };
            let new_policies = self.follow_security();
            self.absorb(mutations);
            if new_policies {
                if let Some(p) = &mut self.pictures {
                    p.set_page(&self.security);
                }
            }
            let (messages, console) = {
                let v = &mut *self.view.borrow_mut();
                (std::mem::take(&mut v.messages), std::mem::take(&mut v.console))
            };
            for (level, text) in console {
                self.updates.push(Update::Console(format!("{level:?}: {text}")));
            }
            if messages.is_empty() {
                break;
            }
            for m in messages {
                self.message(m);
            }
        }
    }

    /// Takes over the policies that scripts have added. Returns whether there are any.
    fn follow_security(&mut self) -> bool {
        let Engine::Live(live) = &self.engine else { return false };
        let new = !Arc::ptr_eq(live.security(), &self.security);
        if new {
            self.security = live.security().clone();
        }
        new
    }

    /// Handles a message of the bridge.
    fn message(&mut self, m: view::Message) {
        let arg = |i: usize| m.args.get(i).cloned().unwrap_or_default();
        let number = |i: usize| m.args.get(i).and_then(|a| a.parse::<f64>().ok()).unwrap_or(0.0);
        let node = m.nodes.first().copied();
        match m.kind.as_str() {
            "listen" => {
                self.known.insert(arg(0));
                self.update_listens();
            }
            "wheel" => {
                self.listens.blocking_wheel = true;
                self.update_listens();
            }
            "focus" => self.focus_moved(node),
            "blur" => self.focus_moved(None),
            "activate" => {
                if let Some(n) = node {
                    self.activate(n, Mods::default(), false, 0);
                }
            }
            "select" => self.selection_from_script(number(0) as usize, number(1) as usize),
            "clipboard" => self.updates.push(Update::Clipboard(arg(0))),
            "submit" => {
                if let Some(form) = node {
                    self.submit(form, m.nodes.get(1).copied());
                }
            }
            "reset" => {
                if let Some(form) = node {
                    self.reset_form(form);
                }
            }
            "go" => {
                if let Some(url) = resolve_link(self.page_url, &self.base, &arg(0)) {
                    self.navigate(url, None, false, arg(1) == "1", None);
                }
            }
            "open" => {
                if let Some(url) = resolve_link(self.page_url, &self.base, &arg(0)) {
                    self.navigate(url, None, true, false, None);
                }
            }
            "reload" => self.updates.push(Update::Reload),
            "travel" => self.updates.push(Update::Travel(number(0) as i32)),
            "hash" | "push" | "replace" => {
                // The script behind this message runs in the page.
                let Some(url) = Url::parse(&arg(0)).ok().filter(|u| may_become(self.page_url, u)) else { return };
                let hash = m.kind == "hash";
                let push = m.kind == "push" || (hash && arg(1) != "1");
                let state = number(if hash { 2 } else { 1 }) as u32;
                self.same_document(url, state, push);
                if hash {
                    self.follow_fragment();
                }
            }
            "scroll" => self.updates.push(Update::ScrollTo(number(0) as f32, number(1) as f32)),
            "show" => self.show = node.map(|n| (n, arg(0))),
            _ => {}
        }
    }

    fn update_listens(&mut self) {
        let has = |t: &str| self.known.contains(t);
        let now = Listens {
            keys: has("keydown") || has("keypress") || has("keyup") || self.input.focus.is_some(),
            wheel: has("wheel") || has("mousewheel"),
            blocking_wheel: self.listens.blocking_wheel,
            editing: self.input.edit.is_some(),
        };
        let told = self.updates.iter().rev().find_map(|u| match u {
            Update::Listens(l) => Some(*l),
            _ => None,
        });
        if now != self.listens || told.is_some_and(|t| t != now) || (now.blocking_wheel && told.is_none()) {
            self.listens = now;
            self.updates.push(Update::Listens(now));
        }
    }

    /// Notes the events that inline handlers listen to.
    fn scan_handlers(&mut self) {
        if self.bridge.is_none() {
            return;
        }
        let found: HashSet<String> = self.engine.doc(|doc| {
            let mut found = HashSet::new();
            for n in doc.descendants(doc.root()).filter(|&n| doc.is_element(n)) {
                for attr in doc.attrs(n) {
                    if let Some(event) = doc.atom_str(attr.name).strip_prefix("on") {
                        found.insert(event.to_ascii_lowercase());
                    }
                }
            }
            found
        });
        self.known.extend(found);
        self.update_listens();
    }

    /// Turns what `lean_js` recorded into what `lean_style` wants to know.
    fn absorb(&mut self, m: Mutations) {
        if m.overflowed {
            self.pending.all = true;
            self.pending.layout = true;
            self.pending.images = true;
            self.pending.title = true;
            if let Some(b) = &mut self.before {
                *b = Before::default();
                self.engine.doc(|d| b.put_tree(d, d.root()));
            }
            return;
        }
        if m.records.is_empty() {
            return;
        }
        let p = &mut self.pending;
        let mut fresh = Before::default();
        let before = self.before.as_mut().unwrap_or(&mut fresh);
        let view = self.view.clone();
        let mut view = view.borrow_mut();
        let v = &mut *view;
        let styles = v.styles.as_ref();
        let shown = |doc: &Document, n| styles.is_none_or(|s| displayed(doc, s, n));
        let mut inserted = HashSet::new();
        self.engine.doc(|doc| {
            for record in &m.records {
                match *record {
                    MutationRecord::Attribute { element, name } => {
                        let class = name == a::CLASS;
                        let old = if class || name == a::ID { before.get(element, class) } else { None };
                        before.put(doc, element);
                        if !connected(doc, element) {
                            continue;
                        }
                        let name = doc.atom_str(name);
                        let known = shows_itself(name);
                        p.layout |= known;
                        p.images |= known && matches!(doc.tag(element), Some(a::IMG | a::SOURCE));
                        p.changes.push(StyleChange::Attribute { node: element, name: name.into(), old });
                        if name.starts_with("on") {
                            let event = name[2..].to_owned();
                            self.known.insert(event);
                        }
                    }
                    MutationRecord::ChildInserted { parent, child } => {
                        if !connected(doc, child) {
                            continue;
                        }
                        p.title |= matches!(doc.tag(parent), Some(a::TITLE | a::HEAD));
                        if inserted.insert(child) {
                            before.put_tree(doc, child);
                            p.changes.push(StyleChange::Inserted { node: child });
                            p.layout |= shown(doc, parent);
                            p.images = true;
                        }
                    }
                    MutationRecord::ChildRemoved { parent, child } => {
                        if !connected(doc, parent) {
                            continue;
                        }
                        p.title |= matches!(doc.tag(parent), Some(a::TITLE | a::HEAD));
                        p.layout |= shown(doc, parent);
                        let mut nodes = vec![child];
                        if doc.is_alive(child) && !connected(doc, child) {
                            nodes.extend(doc.descendants(child));
                        }
                        // A `next` that is no child of the parent stands for
                        // an unknown position.
                        let next = Some(doc.root());
                        p.changes.push(StyleChange::Removed { parent, next, nodes: nodes.into() });
                    }
                    MutationRecord::Text { node } => {
                        if !connected(doc, node) {
                            continue;
                        }
                        let parent = doc.parent(node);
                        p.title |= parent.is_some_and(|p| doc.tag(p) == Some(a::TITLE));
                        p.layout |= parent.is_some_and(|p| shown(doc, p));
                        p.changes.push(StyleChange::Text { node });
                    }
                    MutationRecord::Freed { node } => {
                        v.states.remove(node);
                        v.images.by_node.remove(&node);
                    }
                }
            }
        });
        drop(view);
        if self.input.focus.is_some_and(|n| !self.engine.doc(|d| connected(d, n))) {
            self.input.focus = None;
            self.input.edit = None;
            self.update_listens();
        }
    }

    /// Changes an attribute as the browser does for input, so that script is
    /// not told. `None` removes it.
    fn set_attr(&mut self, node: NodeId, name: &str, value: Option<&str>) {
        let same = self.engine.doc(|d| d.attr_by_name(node, name) == value);
        if same {
            return;
        }
        self.pending.changes.push(self.engine.doc(|d| StyleChange::attribute(d, node, name)));
        self.engine.edit(|d| {
            let _ = match value {
                Some(v) => d.set_attr(node, name, v),
                None => d.remove_attr(node, name).map(drop),
            };
        });
        self.touched();
    }

    /// The document was changed behind the back of script.
    fn touched(&mut self) {
        self.pending.layout = true;
        self.restate();
    }

    /// Styles and layout that scripts got so far are out of date.
    fn restate(&mut self) {
        let mut v = self.view.borrow_mut();
        v.style_version = None;
        v.layout_version = None;
    }

    /// The version of the document, as the host of the scripts sees it.
    fn version(&mut self) -> Option<u64> {
        let (Engine::Live(l), Some(b)) = (&mut self.engine, &self.bridge) else { return None };
        self.view.borrow_mut().probing = true;
        let _ = l.eval(&format!("{}.version()", b.name));
        let mut v = self.view.borrow_mut();
        v.probing = false;
        v.probed.take()
    }

    /// Brings styles and layout up to date. Returns whether there is a new
    /// layout to paint. Does nothing if nothing changed.
    pub fn refresh(&mut self) -> bool {
        if !self.is_dirty() {
            return false;
        }
        let version = if self.view.borrow().computed { self.version() } else { None };
        let pending = std::mem::take(&mut self.pending);
        let deep = self.engine.doc(too_deep);
        if !deep {
            self.restyle(&pending, version);
            // New styles can bring backgrounds or show pictures that were hidden.
            if pending.images || self.pending.layout {
                self.find_images();
            }
        }
        let mut lay_out = !deep;
        {
            let v = &mut *self.view.borrow_mut();
            // A script may have asked for this very layout already.
            let done = v.computed && version.is_some() && v.layout_version == version;
            lay_out &= !done && (self.pending.layout || pending.all || v.layout.is_none());
            v.computed = false;
            if lay_out {
                self.engine.doc(|d| v.lay_out(d));
            }
        }
        self.pending.layout = false;
        if pending.title {
            self.update_title();
        }
        let generation = self.generation();
        let new = generation != self.seen;
        self.seen = generation;
        if new {
            self.hits.reset();
            self.base = self.engine.doc(|d| allowed_base(d, self.page_url, &self.security));
        }
        if self.has_scripts() {
            if let Some(current) = self.version() {
                let mut v = self.view.borrow_mut();
                v.style_version = Some(current);
                v.layout_version = Some(current);
            }
        }
        if new {
            self.tell_scroll();
            if self.pending.any() {
                self.restate();
            }
        }
        if let Some((node, block)) = self.show.take() {
            self.scroll_into_view(node, &block);
        }
        new
    }

    /// Applies the changes to the styles. Sets `self.pending.layout` if the
    /// boxes are out of date.
    fn restyle(&mut self, pending: &Pending, version: Option<u64>) {
        let services = &mut *self.services.borrow_mut();
        let v = &mut *self.view.borrow_mut();
        let live = matches!(self.engine, Engine::Live(_));
        let need = &mut self.pending.layout;
        *need |= pending.layout;
        self.engine.doc(|doc| {
            if live && refresh_sheets(services, &v.cx, doc) {
                v.style_version = None;
            }
            if v.computed && version.is_some() && v.style_version == version {
                // Styled for a script, after the last change.
                *need = true;
                return;
            }
            let cx = v.cx.clone();
            let cx = cx.with_states(&v.states);
            match v.styles.as_mut().filter(|_| !pending.all && !v.computed) {
                Some(styles) => {
                    let result = styles.restyle(doc, &cx, &services.sheets, &pending.changes);
                    // SEAM: `Damage::Repaint` needs no layout once
                    // `lean_layout` can take new styles without one.
                    *need |= result.full || result.damage().is_some_and(|d| d != Damage::Invisible);
                }
                None => {
                    v.style_all(doc, &services.sheets);
                    *need = true;
                }
            }
        });
    }

    fn update_title(&mut self) {
        let title = self.engine.doc(|doc| {
            let node = doc
                .descendants(doc.root())
                .find(|&n| doc.tag(n) == Some(a::TITLE) && doc.is_html_element(n));
            let text = node.map(|n| doc.text_content(n)).unwrap_or_default();
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        });
        if title != self.title {
            self.title = title;
            self.updates.push(Update::Title(self.title.clone()));
        }
    }

    /// The visible text: boxes on lines of their own, whitespace collapsed,
    /// with what is typed into controls.
    fn text(&self) -> String {
        let v = self.view.borrow();
        let Some(styles) = &v.styles else { return String::new() };
        let raw = self.engine.doc(|doc| {
            let mut out = String::new();
            let mut walk = doc.descendants(doc.root());
            while let Some(n) = walk.next() {
                if let Some(t) = doc.text(n).filter(|_| doc.is_text(n)) {
                    out.push_str(t);
                    continue;
                }
                let Some(st) = styles.get(n) else { continue };
                if st.layout.display == Display::None {
                    walk.skip_subtree(n);
                } else {
                    if st.layout.display != Display::Inline {
                        out.push(' ');
                    }
                    if doc.tag(n) == Some(a::INPUT) {
                        out.push_str(doc.attr(n, a::VALUE).unwrap_or(""));
                    }
                }
            }
            out
        });
        raw.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    // ----- images -----

    /// Looks for pictures that are not there yet and sends for them.
    fn find_images(&mut self) {
        if !self.options.load.load_images {
            return;
        }
        let mut wanted: Vec<SubresourceRequest> = Vec::new();
        {
            let v = &mut *self.view.borrow_mut();
            let Some(styles) = &v.styles else { return };
            let (cx, base, images) = (&v.cx, &self.base, &mut v.images);
            self.engine.doc(|doc| {
                for n in doc.descendants(doc.root()) {
                    if doc.tag(n) != Some(a::IMG) || !doc.is_html_element(n) || !displayed(doc, styles, n) {
                        continue;
                    }
                    let url = pick_image_source(doc, n, cx).and_then(|href| resolve_url(Some(base), &href));
                    match url {
                        Some(url) => {
                            let key = url.to_string();
                            if !images.by_url.contains_key(&key) {
                                images.by_url.insert(key.clone(), None);
                                wanted.push(SubresourceRequest::of_element(url, Destination::Image, doc, n));
                            }
                            images.by_node.insert(n, key);
                        }
                        None => {
                            images.by_node.remove(&n);
                        }
                    }
                }
            });
            for style in styles.styles() {
                for layer in style.visual.background_image.iter() {
                    let BackgroundImage::Url(u) = layer else { continue };
                    let Some(url) = resolve_url(Some(base), u) else { continue };
                    if !images.by_url.contains_key(url.as_str()) {
                        images.by_url.insert(url.to_string(), None);
                        wanted.push(SubresourceRequest::new(url, Destination::Image));
                    }
                }
            }
        }
        if wanted.is_empty() {
            return;
        }
        let (client, security, budget) = (&self.client, &self.security, &self.budget);
        let pool = self.pictures.get_or_insert_with(|| Fetcher::new(client, security, budget, IMAGE_WORKERS));
        let opts = &self.options.load;
        for mut request in wanted {
            self.pictures_in_flight += 1;
            request.accept = ACCEPT_IMAGE;
            let url = request.url.to_string();
            pool.submit(url, Job { request, max_bytes: opts.max_image_bytes, timeout: opts.request_timeout });
        }
        self.poll = Duration::from_millis(2);
        self.poll_at = Instant::now();
    }

    /// Takes pictures that have arrived. Returns whether there were any.
    fn receive_images(&mut self, wait: Duration) -> bool {
        let mut any = false;
        let mut wait = wait;
        while let Some((url, result)) = self.pictures.as_ref().and_then(|p| p.next(wait)) {
            wait = Duration::ZERO;
            any = true;
            self.pictures_in_flight = self.pictures_in_flight.saturating_sub(1);
            let Some(resp) = result.ok().map(|r| r.into_internal()).filter(|r| (200..300).contains(&r.status)) else { continue };
            let view = self.view.clone();
            let v = &mut *view.borrow_mut();
            let images = &mut v.images;
            let bytes = resp.body.len();
            if let Ok(id) = images.store.add(Arc::<[u8]>::from(resp.body)) {
                let (width, height) = images.store.size(id).unwrap_or((0, 0));
                images.by_url.insert(url, Some(LoadedImage { id, width, height, bytes }));
                self.pending.layout = true;
                // A layout made for a script lacks the picture.
                v.layout_version = None;
            }
        }
        if self.pictures_in_flight == 0 {
            self.pictures = None;
        }
        any
    }

    // ----- size, scrolling, visibility -----

    fn resize(&mut self, to: Viewport) {
        {
            let mut v = self.view.borrow_mut();
            let ratio = v.cx.device_pixel_ratio;
            if v.cx.viewport == (to.width, to.height) && ratio == to.device_pixel_ratio {
                return;
            }
            v.cx.viewport = (to.width, to.height);
            v.cx.device_pixel_ratio = to.device_pixel_ratio;
        }
        self.pending.all = true;
        self.pending.images = true;
        self.restate();
        self.call(&format!(
            "resized({},{},{})",
            to.width.round(),
            to.height.round(),
            to.device_pixel_ratio
        ));
    }

    /// Calls a function of the bridge.
    fn call(&mut self, what: &str) -> Option<lean_js::JsValue> {
        let (Engine::Live(l), Some(b)) = (&mut self.engine, &self.bridge) else { return None };
        let result = l.eval(&format!("{}.{what}", b.name)).ok();
        self.after_script();
        result
    }

    fn limits(&self) -> (f32, f32) {
        let v = self.view.borrow();
        let size = v.viewport();
        v.layout.as_ref().map_or((0.0, 0.0), |l| {
            let c = l.content_size();
            ((c.width - size.width).max(0.0), (c.height - size.height).max(0.0))
        })
    }

    /// Tells script the scroll offset and its limits, if they are new.
    fn tell_scroll(&mut self) {
        let max = self.limits();
        if self.bridge.is_some() && max != self.told {
            self.told = max;
            let (x, y) = self.view.borrow().scroll;
            self.call(&format!("scrolled({x},{y},{},{})", max.0, max.1));
        }
    }

    fn scrolled(&mut self, x: f32, y: f32) {
        let old = std::mem::replace(&mut self.view.borrow_mut().scroll, (x, y));
        if old == (x, y) || self.bridge.is_none() {
            return;
        }
        let max = self.limits();
        self.told = max;
        self.call(&format!("scrolled({x},{y},{},{})", max.0, max.1));
        if self.known.contains("scroll") {
            let root = self.engine.doc(|d| d.root());
            self.fire_plain(root, "scroll", true);
        }
    }

    /// Scrolls so that an element is in view.
    fn scroll_into_view(&mut self, node: NodeId, block: &str) {
        let Some((rect, false)) = self.rect_of(node) else { return };
        let (view, (x, y)) = {
            let v = self.view.borrow();
            (v.viewport(), v.scroll)
        };
        let (top, bottom) = (rect.y, rect.bottom());
        let to = match block {
            "center" => (top + bottom - view.height) / 2.0,
            "end" => bottom - view.height,
            "nearest" if top < y => top,
            "nearest" if bottom > y + view.height => bottom - view.height,
            "nearest" => y,
            _ => top,
        };
        let max = self.limits();
        let to = to.clamp(0.0, max.1);
        if to != y {
            self.updates.push(Update::ScrollTo(x, to));
        }
    }

    /// The box of an element, and whether it is relative to the viewport.
    fn rect_of(&self, node: NodeId) -> Option<(Rect, bool)> {
        let v = &mut *self.view.borrow_mut();
        let fonts = v.fonts.get_or_insert_with(FontContext::new);
        let (styles, layout) = (v.styles.as_ref()?, v.layout.as_ref()?);
        let rect = self.engine.doc(|doc| self.hits.rect(&Scene { doc, styles, layout, fonts }, node))?;
        let fixed = self.engine.doc(|doc| v.is_fixed(doc, node));
        Some((rect, fixed))
    }

    /// The innermost element at a point of the viewport.
    fn hit(&self, point: (f32, f32)) -> Option<NodeId> {
        let v = &mut *self.view.borrow_mut();
        let fonts = v.fonts.get_or_insert_with(FontContext::new);
        let (styles, layout, scroll) = (v.styles.as_ref()?, v.layout.as_ref()?, v.scroll);
        self.engine.doc(|doc| self.hits.hit(&Scene { doc, styles, layout, fonts }, point, scroll))
    }

    fn set_visible(&mut self, on: bool, now: Instant) {
        if on == self.visible {
            return;
        }
        self.visible = on;
        self.frozen = false;
        self.hidden_since = now;
        self.hidden_turn = now;
        if !on {
            self.drop_caches();
        }
        self.call(&format!("seen({on})"));
        let root = self.engine.doc(|d| d.root());
        self.fire_plain(root, "visibilitychange", true);
    }

    /// Drops everything that can be made again: decoded images, fonts, shaped
    /// text.
    pub fn drop_caches(&mut self) {
        let v = &mut *self.view.borrow_mut();
        v.fonts = None;
        v.old = None;
        v.images.store.purge_decoded();
        if let Some(l) = &v.layout {
            l.purge_caches();
        }
        if let Some(s) = &mut v.styles {
            s.release_caches();
        }
    }

    /// Stops timers and the network until the page is shown again, and gives
    /// back the memory that is not needed for that.
    fn freeze(&mut self) {
        if self.frozen {
            return;
        }
        self.drop_caches();
        if let Engine::Live(l) = &mut self.engine {
            l.js_mut().collect_garbage();
        }
        self.frozen = true;
    }

    // ----- navigation -----

    /// Leaves the page. `referrer` is the policy of the element that leads
    /// away, if it has one of its own.
    fn navigate(
        &mut self,
        to: Url,
        post: Option<Vec<u8>>,
        new_tab: bool,
        replace: bool,
        referrer: Option<ReferrerPolicy>,
    ) {
        if new_tab && self.sandboxed("allow-popups") {
            return;
        }
        let initiator = Initiator {
            url: self.url.clone(),
            referrer_policy: referrer.unwrap_or(self.security.referrer_policy()),
        };
        let to = Navigation { url: to.into(), post, initiator: Some(initiator) };
        self.updates.push(Update::Navigate { to, new_tab, replace });
    }

    /// Whether the `sandbox` directive forbids something.
    fn sandboxed(&self, allowance: &str) -> bool {
        let sandboxed = self.security.policies().iter().any(|p: &Policy| p.sandboxes(allowance));
        if sandboxed {
            self.security.warn(format!("refused by the content security policy (sandbox without {allowance})"));
        }
        sandboxed
    }

    fn same_document(&mut self, url: Url, state: u32, push: bool) {
        self.url = url;
        self.entry = state;
        self.last_entry = self.last_entry.max(state);
        self.updates.push(Update::SameDocument { url: self.url.to_string(), state, push });
    }

    /// Follows a link to a place of this page.
    fn go_to_fragment(&mut self, to: Url) {
        let push = to != self.url;
        let number = self.call(&format!("hash({},{push})", js_string(to.as_str())));
        let state = match number {
            Some(lean_js::JsValue::Number(n)) => n as u32,
            _ if push => self.last_entry + 1,
            _ => self.entry,
        };
        self.same_document(to, state, push);
        self.follow_fragment();
    }

    /// Scrolls to the fragment of the URL and marks its element as `:target`.
    fn follow_fragment(&mut self) {
        self.mark_target();
        self.refresh();
        if let Some(y) = self.anchor() {
            let y = y.clamp(0.0, self.limits().1);
            let x = self.view.borrow().scroll.0;
            self.updates.push(Update::ScrollTo(x, y));
        }
    }

    fn mark_target(&mut self) {
        let fragment = self.url.fragment().unwrap_or("").to_owned();
        let target = self.engine.doc(|d| fragment_target(d, &fragment));
        let changes = self.view.borrow_mut().states.set_target(target);
        self.restated(changes);
    }

    /// States of elements have changed.
    fn restated(&mut self, changes: Vec<StyleChange>) {
        if !changes.is_empty() {
            self.pending.changes.extend(changes);
            self.restate();
        }
    }

    fn travel(&mut self, url: &str, state: u32) {
        let Ok(url) = Url::parse(url) else { return };
        let hash = url.fragment() != self.url.fragment();
        self.call(&format!("travel({},{state},{hash})", js_string(url.as_str())));
        self.url = url;
        self.entry = state;
        self.mark_target();
    }
}

/// The element a URL fragment names: by id, or `<a name>`.
fn fragment_target(doc: &Document, fragment: &str) -> Option<NodeId> {
    if fragment.is_empty() {
        return None;
    }
    let decoded = decode(fragment, false);
    let find = |name: &str| {
        let id = doc.atom(name);
        doc.descendants(doc.root()).find(|&n| {
            id.is_some() && doc.id(n) == id || doc.tag(n) == Some(a::A) && doc.attr(n, a::NAME) == Some(name)
        })
    };
    find(fragment).or_else(|| find(&decoded))
}
