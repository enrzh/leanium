//! What scripts can ask of the shell: requests, the console, and questions
//! about style and layout.

use std::cell::{Ref, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lean_dom::{Document, NodeId};
use lean_js::{
    BroadcastGroup, CodeCache, CodeCacheKey, ContentCheck, DomView, FetchMode, FetchOptions, FetchRequest, JsError, JsHost, LogLevel, ResponseInfo, SocketMessage, SocketRequest, Waker, WorkerRequest,
    WorkerScriptKind, WriteOutcome,
};
use lean_layout::{LayoutResult, Size};
use lean_paint::FontContext;
use lean_style::{MediaQueryList, SheetSet, StyleContext, StyleMap};

use crate::clock::Clock;
use crate::codestore::SiteCode;
use crate::computed::computed_value;
use crate::css::{sheet_signature, sheets_from_cache, CssCache};
use crate::feed::Feed;
use crate::incremental::Look;
use crate::options::Viewport;
use crate::page::ResourceError;
use crate::pool::Wake;
use crate::scripts::{Patience, SocketOrder};
use crate::security::{PageSecurity, ScriptContext};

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

/// Lives in both the host and the script driver.
pub(crate) struct Services {
    /// What the document allows. Every host asks here, whether the page is
    /// rendered once or stays open; there is none without it.
    pub page: ScriptContext,
    pub sheets: SheetSet,
    /// What `sheets` was made from, see [`Services::refresh_sheets`].
    pub signature: u64,
    pub css: CssCache,
    /// Those in it that were sent for on a guess and that no element has asked
    /// for: nobody may use them without the checks of [`Loading`].
    ///
    /// [`Loading`]: crate::scripts::loading::Loading
    pub guessed: HashSet<String>,
    /// Counts style sheets that have arrived for elements of the document.
    pub arrivals: u64,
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
    /// Those that script does not want any more.
    pub aborted: Vec<u32>,
    /// What script does with WebSockets.
    pub sockets: Vec<SocketOrder>,
    /// Scripts that workers need.
    pub worker_scripts: Vec<WorkerRequest>,
    pub bell: Bell,
    /// Workers made so far.
    pub workers: usize,
    /// The pages that hear each other.
    pub group: BroadcastGroup,
    /// Compiled scripts of earlier visits.
    pub code: Option<SiteCode>,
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
}

impl Services {
    pub fn new(page: ScriptContext) -> Services {
        Services {
            page,
            sheets: SheetSet::default(),
            signature: 0,
            css: CssCache::new(),
            guessed: HashSet::new(),
            arrivals: 0,
            feed: None,
            errors: Vec::new(),
            failure: None,
            notes: Vec::new(),
            requests: Vec::new(),
            aborted: Vec::new(),
            sockets: Vec::new(),
            worker_scripts: Vec::new(),
            bell: Bell::default(),
            workers: 0,
            group: BroadcastGroup::default(),
            code: None,
            exceptions: 0,
            messages: HashMap::new(),
            layouts: 0,
            layout_time: Duration::ZERO,
            cost: LayoutCost::default(),
            fonts: None,
        }
    }

    /// Collects the style sheets again if the document has others now, or if
    /// one has arrived. Returns whether they changed.
    pub fn refresh_sheets(&mut self, cx: &StyleContext<'static>, doc: &Document) -> bool {
        let signature = self.sign(doc);
        if signature == self.signature {
            return false;
        }
        self.sheets = sheets_from_cache(doc, cx, &self.css, doc.scripting_enabled());
        self.signature = signature;
        true
    }

    fn sign(&self, doc: &Document) -> u64 {
        sheet_signature(doc) ^ (self.arrivals + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15)
    }

    /// Whether `sheets` are those of the document as it is.
    pub fn is_fresh(&self, doc: &Document) -> bool {
        self.sign(doc) == self.signature
    }

    /// Counts an error. Returns whether it is new.
    pub fn count_error(&mut self, message: &str) -> bool {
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

pub(crate) struct ShellHost {
    pub services: Rc<RefCell<Services>>,
    clock: Clock,
    cx: StyleContext<'static>,
    viewport: Viewport,
    console: bool,
    /// Styles and boxes, and the versions of the document they belong to.
    styles: Option<StyleMap>,
    layout: Option<LayoutResult>,
    style_version: u64,
    layout_version: u64,
    look: Look,
    /// Layout may take this long in total. After that, scripts get the last
    /// answers, however old: a page that measures in a loop must not hang.
    layout_budget: Duration,
}

impl ShellHost {
    pub fn new(
        services: Rc<RefCell<Services>>,
        clock: Clock,
        cx: StyleContext<'static>,
        viewport: Viewport,
        console: bool,
        layout_budget: Duration,
    ) -> ShellHost {
        ShellHost {
            services,
            clock,
            cx,
            viewport,
            console,
            styles: None,
            layout: None,
            style_version: 0,
            layout_version: 0,
            look: Look::default(),
            layout_budget,
        }
    }

    fn security(&self) -> Ref<'_, PageSecurity> {
        Ref::map(self.services.borrow(), |s| &*s.page.security)
    }

    fn exhausted(&self) -> bool {
        self.services.borrow().layout_time >= self.layout_budget
    }

    /// Brings the styles up to date with the document, if there is time.
    fn update_styles(&mut self, view: &DomView) {
        self.update(view, false);
    }

    fn update_layout(&mut self, view: &DomView) {
        self.update(view, true);
    }

    fn update(&mut self, view: &DomView, layout: bool) {
        let doc = view.document;
        let styled = self.styles.is_some() && self.style_version == view.version;
        let laid = self.layout.is_some() && self.layout_version == view.version;
        if styled && (laid || !layout) {
            return;
        }
        let answer = self.styles.is_some() && (self.layout.is_some() || !layout);
        if (answer && self.exhausted()) || too_deep(doc) {
            return;
        }
        let t = Instant::now();
        let services = &mut *self.services.borrow_mut();
        if !styled {
            services.refresh_sheets(&self.cx, doc);
            self.look.gather(view);
            self.look.restyle(&mut self.styles, doc, &self.cx, &services.sheets, Vec::new());
            self.style_version = view.version;
        }
        let styled = Instant::now();
        services.cost.restyle += styled - t;
        let Some(styles) = &mut self.styles else { return };
        // `@container` rules are part of the styles.
        if layout || styles.has_containers() {
            let fonts = services.fonts.get_or_insert_with(FontContext::new);
            match (self.look.for_layout(), &mut self.layout) {
                (Some(changes), Some(layout)) => {
                    layout.update(doc, styles, fonts, &NoImages, &changes);
                }
                (_, layout) => {
                    let size = Size { width: self.viewport.width, height: self.viewport.height };
                    *layout = Some(lean_layout::layout_document(doc, styles, fonts, &NoImages, size));
                }
            }
            let laid = Instant::now();
            services.cost.layout += laid - styled;
            if let Some(layout) = &mut self.layout {
                lean_layout::settle_containers(
                    layout,
                    styles,
                    fonts,
                    |styles, sizes| styles.resize_containers(doc, &self.cx, &services.sheets, sizes),
                    |layout, styles, changes| {
                        layout.update(doc, styles, fonts, &NoImages, changes);
                    },
                );
            }
            services.cost.containers += laid.elapsed();
            self.layout_version = view.version;
            services.layouts += 1;
        }
        services.layout_time += t.elapsed();
    }

    fn rect(&self, node: NodeId) -> Option<[f64; 4]> {
        let r = self.layout.as_ref()?.node_rect(node)?;
        Some([r.x, r.y, r.width, r.height].map(f64::from))
    }
}

/// Pictures are fetched after scripts, so layout for a script knows only the
/// sizes given in the markup and in style sheets.
struct NoImages;

impl lean_layout::ImageResolver for NoImages {
    fn element_image(&self, _: &Document, _: NodeId) -> Option<lean_layout::ResolvedImage> {
        None
    }
    fn url_image(&self, _: &str) -> Option<lean_layout::ResolvedImage> {
        None
    }
}

/// Script can nest elements deeper than the parser allows; style and layout
/// recurse, so such a document is not measured. (The driver caps the depth
/// before the final layout.)
pub(crate) fn too_deep(doc: &Document) -> bool {
    let limit = match doc.max_depth() {
        0 => return false,
        limit => limit,
    };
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

impl JsHost for ShellHost {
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

    fn worker_script(&mut self, request: &WorkerRequest) -> Result<(), String> {
        if matches!(request.kind, WorkerScriptKind::Classic | WorkerScriptKind::Module) {
            self.services.borrow_mut().workers += 1;
        }
        if request.known {
            return self.security().allows_worker(&request.url);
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
        let alone = self.security().origin().is_opaque();
        (!alone).then(|| self.services.borrow().group.clone())
    }

    fn keeps_code_cache(&mut self) -> bool {
        self.services.borrow().code.is_some()
    }

    fn code_cache(&mut self, key: &CodeCacheKey) -> CodeCache {
        self.services.borrow_mut().code.as_mut().map_or(CodeCache::Skip, |c| c.get(key))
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
            page.security = Arc::new(new);
        }
    }

    fn allows(&mut self, check: &ContentCheck) -> bool {
        self.security().allows_content(check)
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

    fn log(&mut self, level: LogLevel, message: &str) {
        if self.console {
            let text: String = message.chars().take(2000).collect();
            eprintln!("leanium: console {level:?}: {text}");
        }
    }

    fn uncaught(&mut self, error: &JsError) {
        let new = self.services.borrow_mut().count_error(&error.message);
        if self.console && new {
            eprintln!("leanium: script error: {error}");
            if let Some(stack) = Some(&error.stack).filter(|s| !s.is_empty()) {
                eprintln!("{}", stack.chars().take(1500).collect::<String>());
            }
        }
    }

    fn layout_rect(&mut self, view: &DomView, node: NodeId) -> Option<[f64; 4]> {
        self.update_layout(view);
        self.rect(node)
    }

    fn computed_style(&mut self, view: &DomView, node: NodeId, property: &str) -> Option<String> {
        self.update_styles(view);
        let border_box = if matches!(property, "width" | "height") {
            self.update_layout(view);
            self.rect(node).map(|r| (r[2] as f32, r[3] as f32))
        } else {
            None
        };
        computed_value(self.styles.as_ref()?.get(node)?, property, border_box)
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
