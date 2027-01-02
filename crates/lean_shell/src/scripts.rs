//! Runs the scripts of a page, after the script processing model of the HTML
//! standard.
//!
//! The document is parsed as it arrives, see [`loading`]. At a classic script
//! the parser stops until that has run, for which the script and the style
//! sheets in front of it have to be here; `document.write` puts markup where
//! the parser stands. `async` scripts run whenever they have arrived; after the
//! end of the document come `defer` scripts and modules in order;
//! `DOMContentLoaded`; what scripts inserted; `load`; then the event loop until
//! the page is quiet or the time is up. Waits for timers and frames are
//! skipped, see [`Clock`].
//!
//! What scripts may load, read and run is decided in [`crate::security`]: here
//! for what the shell fetches, in [`ShellHost`] for what happens inside
//! `lean_js`. Both use the [`ScriptContext`] in [`Services`].

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use lean_dom::{atoms as a, Document, NodeId};
use lean_js::{TrustedTypes, MediaControl,
    EventData, EventTarget, TrustedEvent,
    script_kind, FetchResponse, FrameId, FrameInit, FrameOrigin, IdleState, JsConfig, JsError, JsErrorKind, JsHost, JsLimits, JsMode,
    JsRuntime, JsValue, Listening, ModuleRequest, ModuleScript, ModuleSource, ModuleType, Mutations, ScriptKind, ServiceNote, WorkerScriptKind, WorkerSource,
};
use lean_layout::LayoutResult;
use lean_net::Client;
use lean_paint::{FontContext, Point};
use lean_style::{ScopedSheets, SheetSet, StyleContext, StyleMap, Url};

use crate::clock::Clock;
use crate::engine::Js;
use crate::frames::{windows::Windows, Letter, TOP};
use crate::css::{decode_css, sheet_response, ACCEPT_CSS};
use crate::link_sheets::is_open;
use crate::options::{Budget, LoadOptions, Until};
use crate::security::Credentials;
use crate::pictures;
use crate::page::{ResourceError, ResourceKind};
use crate::pool::{Fetcher, Job};
use crate::images::{self, ahead, has_lazy};
use crate::media::{MediaOrder, PageMedia};
use crate::script_host::{too_deep, LayoutCost, Need, Services, ShellHost};
use crate::security::{
    element_nonce, CspUse, Destination, PageSecurity, RequestMode, SubresourceRequest, SubresourceResponse, Tainting,
};

/// The parser and the requests of the document itself.
#[path = "loading.rs"]
pub(crate) mod loading;

use crate::web_storage::{News, WebStorage};
use crate::shadow::{adopted_texts, undefined, AdoptedTexts, ScopeCounts};
use loading::{Loading, Orders};

/// The links that send for something before it is needed.
#[path = "preload.rs"]
mod preload;

use preload::{hollow, Links, Next, Place};

/// Looks after the workers of a page.
#[path = "minder.rs"]
mod minder;

use minder::Minder;

/// Requests of script, and their answers bit by bit.
#[path = "streams.rs"]
mod streams;

#[path = "sync_xhr.rs"]
pub(crate) mod sync_xhr;

pub use streams::{left_behind, Left};
use streams::Streams;

/// WebSockets.
#[path = "sockets.rs"]
mod sockets;

pub(crate) use sockets::SocketOrder;
use sockets::Sockets;

/// The same driver for pages that stay alive.
#[path = "live.rs"]
pub(crate) mod live;

/// The page counts as finished when it has not changed for this long.
const QUIET: Duration = Duration::from_millis(300);
/// Longest wait between checks for worker messages.
const POLL: Duration = Duration::from_millis(50);
/// See [`Driver::send_for_pictures`].
const PICTURE_PATIENCE: Duration = Duration::from_millis(4);
/// Timers further away than this are not waited for.
const TIMER_CAP_MS: f64 = 500.0;
/// Animation frames run after `load`. Endless animations end here, unless
/// somebody waits for what the console will show.
const MAX_FRAMES: u32 = 10;
const FRAME: Duration = Duration::from_millis(16);
/// One round of the event loop ends after the task that reaches this.
const SLICE: Duration = Duration::from_millis(100);

/// Most time for making code caches after a page was captured. Rarely more than
/// a tenth of it is needed, and only on the second visit.
const CODE_TIME: Duration = Duration::from_millis(500);
/// Most bytes for the heap of one worker; no more than half of the page's.
const WORKER_HEAP: usize = 256 << 20;
/// Requests listed in a [`SettleReport`].
const MAX_LISTED: usize = 100;

/// Where the time between `load` and the end went.
#[derive(Clone, Debug, Default)]
pub struct SettleReport {
    /// Script, without what it had computed.
    pub script: Duration,
    /// Styles and layouts that scripts asked for.
    pub cost: LayoutCost,
    /// How many of those.
    pub layouts: usize,
    /// Waits for the network, timers and animation frames.
    pub fetch_wait: Duration,
    /// See `fetch_wait`.
    pub timer_wait: Duration,
    /// See `fetch_wait`.
    pub frame_wait: Duration,
    /// The requests that were under way at some time.
    pub requests: Vec<SettleRequest>,
}

/// A request that was under way after `load`.
#[derive(Clone, Debug)]
pub struct SettleRequest {
    /// The URL, without query and fragment.
    pub url: String,
    /// What for: `script`, `module`, `resource`, `fetch`, `guess`, `preload`.
    pub what: &'static str,
    /// When it was sent, after `load`; zero if before that.
    pub sent: Duration,
    /// When it was answered, after `load`; `None` if nobody waited that long.
    pub answered: Option<Duration>,
    /// Whether the page was not finished without it.
    pub awaited: bool,
}

/// What the scripts of a page did.
#[derive(Clone, Debug, Default)]
pub struct ScriptReport {
    /// Scripts and modules fetched, from the page and inserted ones.
    pub fetched: usize,
    /// Scripts and module graphs run. Inline scripts that scripts insert are
    /// not counted.
    pub executed: usize,
    /// Requests made with `fetch` and `XMLHttpRequest`.
    pub requests: usize,
    /// Time in script, with the layouts it asked for.
    pub script_time: Duration,
    /// Time nothing could go on without an answer from the network.
    pub fetch_wait: Duration,
    /// Time waited for timers. The waits that were skipped are in `skipped`.
    pub timer_wait: Duration,
    /// The same for animation frames.
    pub frame_wait: Duration,
    /// Time between the `load` event and the end of the scripts.
    pub settle_time: Duration,
    /// What happened in that time.
    pub settle: SettleReport,
    /// What `layout_time` went to.
    pub layout_cost: LayoutCost,
    /// How far the clock of the page was put forward instead of waiting.
    pub skipped: Duration,
    /// Animation frames run.
    pub frames: u32,
    /// Uncaught exceptions, promise rejections included.
    pub exceptions: usize,
    /// The uncaught errors by message, most frequent first.
    pub errors: Vec<(String, usize)>,
    /// Live bytes on V8's heap at the end.
    pub heap_used: usize,
    /// Bytes V8 had reserved for its heap at the end.
    pub heap_total: usize,
    /// Changes to the DOM.
    pub mutations: usize,
    /// Layouts done because a script asked for sizes or styles.
    pub layouts: usize,
    /// Their time, styling included.
    pub layout_time: Duration,
    /// Why the whole page was laid out for scripts, with counts.
    pub rebuilt: Vec<(&'static str, usize)>,
    /// How often the style sheets of shadow trees were looked for.
    pub scopes: ScopeCounts,
    /// Full style computations and layouts of the page itself after scripts.
    pub restyles: usize,
    /// Whether the time was up before the page came to rest.
    pub timed_out: bool,
    /// Whether a script used up the heap limit.
    pub out_of_memory: bool,
    /// Workers that were started, and those that were ended because they took
    /// too much time or memory.
    pub workers: usize,
    /// See `workers`.
    pub workers_stopped: usize,
    /// Scripts that were compiled from a code cache, and caches stored.
    pub code_cache_hits: usize,
    /// See `code_cache_hits`.
    pub code_cache_stored: usize,
}

impl SettleReport {
    fn since(self, before: &SettleReport) -> SettleReport {
        SettleReport {
            script: self.script.saturating_sub(before.script),
            cost: LayoutCost {
                restyle: self.cost.restyle - before.cost.restyle,
                layout: self.cost.layout - before.cost.layout,
                containers: self.cost.containers - before.cost.containers,
            },
            layouts: self.layouts - before.layouts,
            fetch_wait: self.fetch_wait - before.fetch_wait,
            timer_wait: self.timer_wait - before.timer_wait,
            frame_wait: self.frame_wait - before.frame_wait,
            requests: self.requests,
        }
    }
}

/// How long a page is not finished because of a request.
///
/// Scripts, modules, style sheets and the scripts of workers are part of the
/// page, so it waits for them until they are answered or have failed. The
/// answer to a `fetch` or `XMLHttpRequest` may change the page as well, but
/// some only come when there is news, so there is a limit of 1.5 s; 0.25 s if
/// script cannot read the answer (`no-cors`). Not waited for at all are requests
/// that may outlive the page (`keepalive`), as they report something; those that
/// call themselves a prefetch; and scripts that were sent for on a guess. The
/// budget of the scripts limits all of it, and workers are waited for that long
/// while they compute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Patience {
    /// Not at all.
    None,
    /// This long after it was sent.
    Until(Duration),
    /// Until it is answered.
    Endless,
}

/// Who a finished request is for.
pub(crate) enum Tag {
    /// A script of the page, by index.
    Script(usize),
    /// A module, by URL.
    Module(String),
    /// A module that is no script but JSON or a style sheet.
    Data(ModuleRequest),
    /// A script or style sheet that a script inserted.
    Inserted(lean_js::ResourceRequest),
    /// Position on the document's ordered list and URL for diagnostics.
    Ordered(u64, String),
    /// An import of a sheet fetched by the driver, by URL and depth.
    Import(String, usize),
    /// A script of a worker, by number of request and worker; whether it is the first.
    Worker(u32, u32, bool),
    /// A script or module that the parser has not reached, by URL.
    Ahead(String, bool),
    /// What a `<link rel=preload>` asks for, by element and number of its request.
    Preload(NodeId, u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum When {
    /// In document order, before anything else.
    InOrder,
    /// After those, in order.
    Deferred,
    /// As soon as it is here.
    Async,
}

enum Source {
    /// Not here yet.
    Waiting,
    /// Text and final URL, or why there is none.
    Ready(Result<(String, String), String>),
    /// A module; the runtime knows when it is complete.
    Module(ModuleScript),
    Done,
}

struct Script {
    node: NodeId,
    when: When,
    /// The request for an external script.
    request: Option<SubresourceRequest>,
    module: bool,
    source: Source,
}

/// Pages from the network must not reach local files.
fn allowed(page: &Url, target: &Url) -> bool {
    match target.scheme() {
        "http" | "https" | "data" => true,
        "file" => page.scheme() == "file",
        _ => false,
    }
}

pub(crate) struct ScriptOutcome {
    /// The engine, if documents of frames still live in it.
    pub guests: Option<Js>,
    pub document: Document,
    pub sheets: SheetSet,
    pub scoped: ScopedSheets,
    /// Custom elements that have no definition.
    pub undefined: HashSet<NodeId>,
    /// The sheets that shadow roots have adopted, unless `fresh`.
    pub adopted: AdoptedTexts,
    /// Whether `sheets` are those of the document as it is now.
    pub fresh: bool,
    pub report: ScriptReport,
    /// What scripts changed, for incremental styling.
    pub mutations: Mutations,
    /// When the `load` event had been handled.
    pub loaded: Option<Instant>,
    /// Fonts that layout for scripts has loaded.
    pub fonts: Option<FontContext>,
    /// The styles of the document with `sheets`, and its layout without
    /// pictures, if they are there and up to date.
    pub styles: Option<StyleMap>,
    pub layout: Option<LayoutResult>,
    /// When the document had arrived, and how long it took to parse.
    pub timings: Option<(Option<Instant>, Duration)>,
    /// Where the page and its elements are scrolled to.
    pub scroll: (f32, f32),
    pub scrolls: HashMap<NodeId, Point>,
}

fn script_job(request: SubresourceRequest, opts: &LoadOptions) -> Job {
    Job {
        request,
        max_bytes: opts.scripts.max_script_bytes,
        timeout: opts.request_timeout,
    }
}

/// The text of a script response and its final URL.
fn decode_script(result: Result<SubresourceResponse, String>) -> Result<(String, String), String> {
    let resp = result?.into_internal();
    if !(200..300).contains(&resp.status) {
        return Err(format!("HTTP {}", resp.status));
    }
    let text = crate::source_text::decode(resp.body, resp.charset.as_deref());
    Ok((text, resp.final_url))
}

/// The final URL of a module and its source, in the order `lean_js` wants.
fn module_source(result: Result<SubresourceResponse, String>) -> Result<(String, String), String> {
    decode_script(result).map(|(text, url)| (url, text))
}

/// A module that is no script. The runtime looks at its type.
fn data_source(result: Result<SubresourceResponse, String>) -> Result<ModuleSource, String> {
    let response = result?.into_internal();
    if !(200..300).contains(&response.status) {
        return Err(format!("HTTP {}", response.status));
    }
    Ok(ModuleSource {
        mime: crate::security::declared_type(&response.headers).unwrap_or_default(),
        // Always UTF-8.
        text: encoding_rs::UTF_8.decode_with_bom_removal(&response.body).0.into_owned(),
        url: response.final_url,
    })
}

fn module_answer(url: &str, result: Sourced) -> Answer {
    Answer::Module(ModuleRequest::script(url), result.map(|(url, text)| ModuleSource::script(url, text)))
}

/// All that script learns about a request that failed.
const NETWORK_ERROR: &str = "network error";

/// Script text and final URL (reversed for modules), or why there is none.
type Sourced = Result<(String, String), String>;

/// HTML's list of scripts that will execute in order as soon as possible.
/// Positions survive popping the front and are never reused after document.open().
#[derive(Default)]
struct OrderedScripts {
    document: u64,
    first: u64,
    slots: VecDeque<(NodeId, Option<Sourced>)>,
    bytes: usize,
}

fn source_bytes(source: &Sourced) -> usize {
    source.as_ref().map_or(0, |(text, url)| text.capacity() + url.capacity())
}

/// Something to tell the runtime. Doing so runs script (event handlers,
/// promise reactions), so it waits for its own turn under the watchdog.
enum Answer {
    /// The head of the ordered list is ready.
    Ordered,
    Resource(NodeId, bool),
    Module(ModuleRequest, Result<ModuleSource, String>),
    /// The answer to a `fetch` as a whole, or in parts.
    Fetch(u32, Result<FetchResponse, String>),
    Begin(u32, FetchResponse),
    Data(u32, Vec<u8>),
    End(u32, Result<(), String>),
    Worker(u32, Result<WorkerSource, String>),
    /// Of an `<img>` that script may draw; whether there is one.
    Picture(NodeId, bool),
    /// The document of an `<iframe>` was loaded.
    Frame(NodeId),
    /// The document goes to another entry of its history.
    Travel(crate::past::Entry),
    /// Another page has changed `localStorage`.
    Stored(News),
    /// Something about service workers.
    Service(ServiceNote),
    /// What brings a message from another frame to its listeners.
    Letter(Letter),
    /// A policy of the document has refused something, or would have.
    Violation(Box<lean_js::PolicyViolation>),
}

/// What the driver waits for, for the report.
#[derive(Clone, Copy)]
enum For {
    Network,
    WorkerTimer,
    Timer,
    Frame,
}

struct Driver {
    js: Js,
    /// The engine is that of the document around this one.
    guest: bool,
    /// The task of the engine after which this document was looked at.
    seen: u64,
    /// Scripts of the browser that run before any of the document.
    hooks: Vec<Hook>,
    /// The version of the document that observers of the layout know.
    observed: u64,
    clock: Clock,
    loaded: Option<Instant>,
    /// How much longer the loaded page has to wait for the network until
    /// [`Driver::send_for_pictures`] is called.
    pictures_due: Option<Duration>,
    services: Rc<RefCell<Services>>,
    orders: Orders,
    /// The document, until it is complete with its style sheets.
    loading: Option<Loading>,
    page_url: Rc<Url>,
    security: Arc<PageSecurity>,
    /// A nonce of the page's scripts. What they import inherits it.
    nonce: String,
    opts: Rc<LoadOptions>,
    scripts: Vec<Script>,
    /// Modules sent for or received before the runtime asked for them.
    /// `None` while on their way.
    early: HashMap<String, Option<Sourced>>,
    /// Early modules the runtime is waiting for.
    wanted: Vec<String>,
    /// Requests of module scripts that scripts inserted, by URL, until the
    /// runtime asks for the source.
    module_requests: HashMap<String, SubresourceRequest>,
    /// Module scripts that scripts inserted, waiting for their graphs.
    inserted_modules: Vec<(ModuleScript, String)>,
    /// URLs of modules that did not arrive.
    lost_modules: HashSet<String>,
    /// Imports in flight, shared by links without sharing their load events.
    importing: HashSet<String>,
    links: Links,
    /// The parser has made elements that were not looked at, see [`Driver::look`].
    parses: bool,
    /// Not yet delivered.
    answers: VecDeque<Answer>,
    /// Requests under way that the `load` event waits for.
    blocking: usize,
    ordered: OrderedScripts,
    /// How many were answered.
    received: usize,
    /// What styles depend on.
    cx: StyleContext<'static>,
    minder: Minder,
    streams: Streams,
    sockets: Sockets,
    media: PageMedia,
    /// What is left of the time budget.
    left: Duration,
    report: ScriptReport,
    mutations: Mutations,
}

/// A function of `bootstrap.list` in `lean_js`, and its arguments.
pub(crate) type Hook = (&'static str, Vec<JsValue>);

/// What a [`Driver`] is made from.
pub(crate) struct DriverInput {
    pub document: Document,
    pub loading: Loading,
    pub page_url: Rc<Url>,
    pub opts: Rc<LoadOptions>,
    pub services: Rc<RefCell<Services>>,
    /// The clock of the host.
    pub clock: Clock,
    pub host: Box<dyn JsHost>,
    /// The engine of the document around it, if it has the same origin.
    pub around: Option<Js>,
    /// That has the document already, and `document` is not used.
    pub adopts: bool,
    /// What runs before the scripts of the document.
    pub hooks: Vec<Hook>,
}

/// Runs the scripts of a page that is being parsed, and parses it to the end.
/// Takes the document and gives it back; the script engine and all its memory
/// are gone afterwards.
pub(crate) fn run_scripts(
    document: Document,
    loading: Loading,
    page_url: Rc<Url>,
    cx: &StyleContext<'static>,
    opts: Rc<LoadOptions>,
    services: Rc<RefCell<Services>>,
) -> Result<ScriptOutcome, Box<Failed>> {
    let console = opts.scripts.console;
    let clock = Clock::skipping();
    let host = ShellHost::new(services.clone(), clock, cx.clone(), console, opts.scripts.budget / 3);
    let max_depth = document.max_depth();
    let host = Box::new(host);
    let mut d = Driver::start(DriverInput { document, loading, page_url, opts, services, clock, host, around: None, adopts: false, hooks: Vec::new() })?;
    d.page();
    d.finish(max_depth)
}

/// Why there is no engine, and everything that it was given.
pub(crate) struct Failed {
    pub message: String,
    pub document: Document,
    pub loading: Option<Loading>,
}

/// What [`Driver::step_document`] did.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// A script ran, or something has arrived.
    Ran,
    /// The next script is not here yet.
    Waiting,
    /// `DOMContentLoaded` was fired.
    Done,
}

/// The engine of a document that is in others.
fn start_framed(
    config: JsConfig,
    mut windows: Windows,
    init: FrameInit,
    clock: Clock,
    services: &RefCell<Services>,
) -> Result<Js, Box<(String, Document)>> {
    let bell = services.borrow().bell.clone();
    let (host, top, url) = windows.top(clock, Arc::new(move || bell.ring()));
    let mut js = match JsRuntime::new(config, host, top, &url) {
        Ok(js) => js,
        Err(error) => return Err(Box::new((error.to_string(), init.document))),
    };
    let entered = windows.enter(&mut js, init);
    match entered {
        Ok(frame) => Ok(Js::new(js, windows).of(frame)),
        Err(why) => Err(Box::new((why, Document::new()))),
    }
}

/// With the `User-Agent` and the languages that the requests of the page name; without any
/// languages it has its own.
pub(crate) fn speaking(config: JsConfig, user_agent: String, languages: &[String]) -> JsConfig {
    let config = JsConfig { user_agent, ..config };
    if languages.is_empty() {
        return config;
    }
    JsConfig { languages: languages.to_vec(), ..config }
}

impl Driver {
    /// Starts the engine. It asks the host for the policies before anything of
    /// the page runs. A failure gives the document back.
    fn start(input: DriverInput) -> Result<Driver, Box<Failed>> {
        let DriverInput { document, mut loading, page_url, opts, services, clock, host, around, adopts, mut hooks } = input;
        let security = services.borrow().page.security.clone();
        services.borrow_mut().moves.is_on = clock.skips() && matches!(opts.scripts.until, Until::Console(_));
        let vp = opts.viewport;
        let config = JsConfig {
            mode: if opts.scripts.jitless { JsMode::Jitless } else { JsMode::Jit },
            max_old_space: Some(opts.scripts.max_heap),
            // Costs no measurable time on real pages, but keeps the heap from
            // growing to more than twice its live size (bbc.com: 160 to 100 MB).
            semi_space: Some(2 << 20),
            max_array_buffers: opts.scripts.buffer_limit(),
            limits: JsLimits { worker_heap: WORKER_HEAP.min(opts.scripts.max_heap / 2), ..JsLimits::default() },
            viewport: (vp.width as u32, vp.height as u32),
            device_pixel_ratio: f64::from(vp.device_pixel_ratio),
            pdf_viewer: crate::paper_page::takes(crate::paper_page::MIME),
            ..JsConfig::default()
        };
        let client = loading.client();
        let config = speaking(config, client.user_agent().to_owned(), client.languages());
        services.borrow_mut().bell.wake = loading.wake.clone();
        {
            let services = &mut *services.borrow_mut();
            services.frames.enter(&services.page.security, &services.bell);
            services.frames.stale = true;
        }
        let seat = services.borrow().frames.seat.clone();
        let is_guest = around.is_some();
        let (shown, base) = security.shown();
        let base_url = base.map(|b| b.to_string());
        // As a document in another one has the origin of that.
        let inner = base_url.is_some();
        let windows = || Windows::new(seat.group.clone(), seat.me);
        let made = if let Some(js) = around.as_ref().filter(|_| adopts) {
            let frame = js.page(|rt| js.windows().borrow_mut().adopt(rt, seat.me, host));
            frame.map(|f| js.of(f)).map_err(|why| Box::new((why, Document::new())))
        } else if let Some(js) = around {
            let init = FrameInit {
                // Which the caller has compared.
                origin: FrameOrigin::Parent,
                sandbox: security.sandbox(),
                safe_ancestors: security.framing().map(|f| f.is_safe()),
                name: Some(seat.name.clone()),
                viewport: Some(config.viewport),
                base_url,
                ..FrameInit::new(host, document, shown.as_str())
            };
            let frame = js.page(|rt| js.windows().borrow_mut().settle(rt, seat.me, init));
            frame.map(|f| js.of(f)).map_err(|why| Box::new((why, Document::new())))
        } else if seat.me == TOP {
            // One that script has made has a URL of its own, which names its origin.
            let url = security.made_url().unwrap_or(&page_url);
            let config = JsConfig { opaque_origin: security.is_sandboxed("allow-same-origin"), ..config };
            let made = JsRuntime::new_or_return(config, host, document, url.as_str());
            made.map(|js| Js::new(js, windows())).map_err(|failed| Box::new((failed.0.to_string(), failed.1)))
        } else {
            let opaque = security.origin().is_opaque();
            let init = FrameInit {
                origin: match opaque {
                    true => FrameOrigin::Opaque,
                    false if inner => FrameOrigin::Parent,
                    false => FrameOrigin::Url,
                },
                sandbox: security.sandbox(),
                safe_ancestors: security.framing().map(|f| f.is_safe()),
                name: Some(seat.name.clone()),
                viewport: Some(config.viewport),
                base_url,
                ..FrameInit::new(host, document, shown.as_str())
            };
            start_framed(config, windows(), init, clock, &services)
        };
        let js = match made {
            Ok(js) => js,
            Err(failed) => {
                let (message, document) = *failed;
                return Err(Box::new(Failed { message, document, loading: Some(loading) }));
            }
        };
        {
            let frames = &mut services.borrow_mut().frames;
            frames.desk = js.windows().borrow().desk.clone();
            frames.host();
            frames.desk.borrow_mut().speak(js.frame(), &services);
        }
        if let Some(feed) = &mut services.borrow_mut().feed {
            feed.scripted = true;
            js.begin_parsing();
        }
        let Some(orders) = loading.orders.take() else {
            let document = js.into_document();
            return Err(Box::new(Failed { message: "started twice".into(), document, loading: Some(loading) }));
        };
        let early = loading.preloads.drain(..).map(|url| (url, None)).collect();
        let mut links = std::mem::take(&mut loading.links);
        let answers = links.told.drain(..).map(|(link, loaded)| Answer::Resource(link, loaded)).collect();
        let import_maps = std::mem::take(&mut loading.import_maps);
        let bell = services.borrow().bell.clone();
        services.borrow_mut().xhr = Some(sync_xhr::Loader {
            client: orders.client.clone(), budget: orders.budget.clone(), page_url: page_url.clone(), opts: opts.clone(),
        });
        let streams = Streams::new(&orders.client, &orders.budget, bell, opts.workers, !clock.skips());
        let cx = loading.context().clone();
        let mut d = Driver {
            observed: 0,
            guest: is_guest,
            // What others have done to it is news.
            seen: if adopts { u64::MAX } else { js.ran() },
            hooks: Vec::new(),
            js,
            clock,
            loaded: None,
            pictures_due: None,
            services,
            orders,
            page_url,
            left: opts.scripts.budget,
            security,
            nonce: loading.nonce.clone(),
            opts,
            scripts: std::mem::take(&mut loading.first),
            loading: Some(loading),
            early,
            wanted: Vec::new(),
            module_requests: HashMap::new(),
            inserted_modules: Vec::new(),
            lost_modules: HashSet::new(),
            importing: HashSet::new(),
            links,
            parses: false,
            answers,
            blocking: 0,
            ordered: OrderedScripts::default(),
            received: 0,
            cx,
            minder: Minder::default(),
            streams,
            sockets: Sockets::default(),
            media: PageMedia::default(),
            report: ScriptReport::default(),
            mutations: Mutations::default(),
        };
        {
            let services = &mut *d.services.borrow_mut();
            let bell = services.bell.clone();
            services.web = WebStorage::new(d.js.number(), bell, d.opts.tab.clone());
            let page = &d.security;
            // Files have no origin either, but their own storage as long as the page lives.
            let refused = page.is_sandboxed("allow-same-origin") || page.origin().is_opaque() && page.url().scheme() != "file";
            hooks.push(("web_storage", vec![JsValue::Null, JsValue::Bool(refused)]));
        }
        d.hooks = hooks;
        d.tell_encoding();
        // A guest with extension scripts needs its context even if the frame
        // has no page scripts and nobody looks into it before DOMContentLoaded.
        if !is_guest || d.hooks.iter().any(|(name, _)| *name == "world") {
            d.prime();
        }
        for map in &import_maps {
            d.enter(|js| js.set_import_map(map));
        }
        Ok(d)
    }

    /// Runs the scripts that the browser adds to a document, before any other.
    /// They cost a context, which most documents without scripts never need.
    fn prime(&mut self) {
        for (name, args) in std::mem::take(&mut self.hooks) {
            self.enter(|js| js.bootstrap(name, &args).map(drop));
        }
        self.report_timings();
    }

    /// Tells script when requests of the page were made. Returns whether there
    /// was anything to tell.
    pub fn report_timings(&mut self) -> bool {
        if self.clock.skips() || !self.js.has_context() || !self.security.has_timings() {
            return false;
        }
        let security = self.security.clone();
        self.enter(|js| {
            let now = js.now();
            security.take_timings(now).into_iter().for_each(|r| js.record_performance(r));
            Ok(())
        });
        true
    }

    /// Before script runs that may draw text on a canvas.
    fn know_fonts(&self, source: Option<&str>) {
        let used = {
            let services = &mut *self.services.borrow_mut();
            services.asks_for_fonts |= source.is_some_and(|s| s.contains("document.fonts"));
            let known = &mut services.canvas_fonts;
            known.used |= known.waits && source.is_some_and(|s| s.contains("getContext"));
            known.waits && known.used
        };
        if used {
            self.js.with_document(|doc| self.services.borrow_mut().know_fonts(&self.cx, doc));
        }
    }

    /// The same if script has looked into the document from elsewhere.
    fn prime_if_seen(&mut self) {
        if !self.hooks.is_empty() && self.js.has_context() {
            self.prime();
        }
    }

    /// Whether script of another document of the engine has run since this one
    /// was looked at.
    fn is_behind(&self) -> bool {
        self.seen != self.js.ran()
    }

    /// Runs script under the watchdog, then sends what it asked for.
    fn enter(&mut self, f: impl FnOnce(&mut JsRuntime) -> Result<(), JsError>) {
        self.enter_for(self.opts.scripts.budget, f);
    }

    /// The same for what is about all documents of the engine.
    fn enter_page(&mut self, f: impl FnOnce(&mut JsRuntime) -> Result<(), JsError>) {
        let js = self.js.of(FrameId::MAIN);
        self.enter_as(&js, self.opts.scripts.budget, f);
    }

    /// Does what may run script by the way, such as an observer that hears of
    /// what the parser has made. It has to be done in any case, so it does not
    /// ask for the time that is left.
    pub(crate) fn watched<R>(&mut self, f: impl FnOnce(&Js) -> R) -> R {
        self.js.watchdog().arm(self.opts.scripts.budget / 2);
        let result = f(&self.js);
        if self.js.watchdog().disarm().interrupted {
            self.js.clear_interrupt();
        }
        result
    }

    fn enter_for(&mut self, most: Duration, f: impl FnOnce(&mut JsRuntime) -> Result<(), JsError>) {
        let js = self.js.clone();
        self.enter_as(&js, most, f);
    }

    fn enter_as(&mut self, js: &Js, most: Duration, f: impl FnOnce(&mut JsRuntime) -> Result<(), JsError>) {
        if self.left.is_zero() {
            return;
        }
        // One script that hangs must leave time for the others.
        let limit = self.left.min(most).min(self.opts.scripts.budget / 2);
        let t = Instant::now();
        if !self.js.watchdog().arm(limit) {
            // One has not ended for so long that no other gets to run.
            self.js.watchdog().disarm();
            self.left = Duration::ZERO;
            return;
        }
        let result = js.on(f);
        let done = self.js.watchdog().disarm();
        if done.interrupted {
            self.js.clear_interrupt();
        }
        if let Some(Err(error)) = result {
            self.script_failed(&error);
        }
        self.report.script_time += t.elapsed();
        self.left = self.left.saturating_sub(done.spent);
        let before = self.js.ran();
        let now = self.js.stir();
        if self.seen == before {
            self.seen = now;
        }
        self.collect();
    }

    fn script_failed(&mut self, error: &JsError) {
        self.report.out_of_memory |= error.kind == JsErrorKind::OutOfMemory;
        let new = self.services.borrow_mut().count_error(error);
        if new && self.opts.scripts.console {
            eprintln!("leanium: script error: {error}");
        }
    }

    fn submit(&mut self, tag: Tag, job: Job) {
        self.orders.send(tag, job, &self.security);
    }

    /// Sends for the style sheet of a link that script has made or changed, or that is not for
    /// this window.
    fn send_for_sheet(&mut self, request: lean_js::ResourceRequest) {
        let Some(url) = Url::parse(&request.url).ok().filter(|u| allowed(&self.page_url, u)) else {
            self.answers.push_back(Answer::Resource(request.node, false));
            return;
        };
        let security = &self.security;
        let mut wanted = self
            .js
            .with_document(|doc| SubresourceRequest::of_element(url, Destination::Style, doc, request.node).with_nonce(security, doc, request.node));
        wanted.parser_inserted = false;
        let mut job = script_job(wanted, &self.opts);
        if let Err(why) = self.security.allows_sheet(&job.request) {
            // Not even one that is here. It stays for the element that was allowed to have it.
            self.resource_error(request.url, ResourceKind::Stylesheet, why);
            self.answers.push_back(Answer::Resource(request.node, false));
            return;
        }
        let known = {
            let services = &mut *self.services.borrow_mut();
            if services.guessed.remove(&request.url) {
                self.security.guessed(&request.url, false);
                services.drop_sheet(&request.url);
            }
            services.css.get(&request.url).map(Option::is_some)
        };
        if let (Some(loaded), true) = (known, job.request.integrity.is_empty()) {
            self.answers.push_back(Answer::Resource(request.node, loaded));
            return;
        }
        job.request.accept = ACCEPT_CSS;
        job.max_bytes = self.opts.max_stylesheet_bytes;
        self.blocking += 1;
        self.submit(Tag::Inserted(request), job);
    }

    /// Sends the requests that scripts have made.
    fn collect(&mut self) {
        self.follow_policies();
        // First, so that a request for the same finds what the links have sent for.
        self.drain_mutations();
        let opened = self.services.borrow().opened;
        if self.ordered.document != opened {
            let list = &mut self.ordered;
            list.document = opened;
            list.first += list.slots.len() as u64;
            list.bytes = 0;
            self.js.on(|js| {
                for (node, _) in list.slots.drain(..) {
                    js.discard_inserted_script(node);
                }
            });
            list.slots.clear();
            self.answers.retain(|a| !matches!(a, Answer::Ordered));
        }
        let requests = self.js.take_resource_requests();
        let sheets = requests.iter().filter(|r| r.kind == lean_js::ResourceKind::Stylesheet);
        self.links.made.extend(sheets.map(|r| r.node));
        self.mind_links();
        while let Some(entry) = self.services.borrow_mut().past.take_due() {
            self.answers.push_back(Answer::Travel(entry));
        }
        if !self.services.borrow().web.listens() && self.js.listening("storage") != Listening::No {
            self.services.borrow_mut().listen_to_storage();
        }
        for request in requests {
            if request.kind == lean_js::ResourceKind::Stylesheet {
                self.send_for_sheet(request);
                continue;
            }
            let url = Url::parse(&request.url).ok().filter(|u| allowed(&self.page_url, u));
            if request.kind == lean_js::ResourceKind::Module {
                let script = if request.url.is_empty() {
                    let text = self.js.script_text(request.node);
                    let nonce = self
                        .js
                        .with_document(|doc| element_nonce(doc, request.node).to_owned());
                    if !self.security.allows_inline(CspUse::Script, &nonce, &text, "an inline module") {
                        self.answers.push_back(Answer::Resource(request.node, false));
                        continue;
                    }
                    let page = self.page_url.to_string();
                    self.js.add_module_script(request.node, &page, Some(&text))
                } else {
                    if let Some(url) = url {
                        let (security, node) = (&self.security, request.node);
                        let mut wanted = self
                            .js
                            .with_document(|doc| SubresourceRequest::of_element(url, Destination::Module, doc, node).with_nonce(security, doc, node));
                        wanted.parser_inserted = false;
                        self.module_requests.insert(request.url.clone(), wanted);
                    }
                    self.js.add_module_script(request.node, &request.url, None)
                };
                self.inserted_modules.extend(script.map(|s| (s, request.url)));
                continue;
            }
            let position = if request.ordered {
                let list = &mut self.ordered;
                if list.slots.len() >= self.opts.max_resources {
                    self.answers.push_back(Answer::Resource(request.node, false));
                    continue;
                }
                let position = list.first + list.slots.len() as u64;
                list.slots.push_back((request.node, None));
                Some(position)
            } else {
                None
            };
            let Some(url) = url else {
                if let Some(position) = position {
                    self.ordered_ready(position, Err("invalid script URL".into()));
                } else {
                    self.answers.push_back(Answer::Resource(request.node, false));
                }
                continue;
            };
            let security = &self.security;
            let mut wanted = self
                .js
                .with_document(|doc| SubresourceRequest::of_element(url, Destination::Script, doc, request.node).with_nonce(security, doc, request.node));
            wanted.parser_inserted = false;
            let job = script_job(wanted, &self.opts);
            if let Some(position) = position {
                self.submit(Tag::Ordered(position, request.url), job);
            } else {
                self.blocking += 1;
                self.submit(Tag::Inserted(request), job);
            }
        }
        for module in self.js.take_module_requests() {
            if module.kind != ModuleType::JavaScript {
                self.send_for_data(module);
                continue;
            }
            let url = module.url;
            match self.early.remove(&url) {
                Some(Some(result)) => self.answers.push_back(module_answer(&url, result)),
                Some(None) => {
                    self.early.insert(url.clone(), None);
                    self.wanted.push(url);
                }
                None => {
                    match Url::parse(&url).ok().filter(|u| u.scheme() == "blob" || allowed(&self.page_url, u)) {
                        Some(target) if target.scheme() == "blob" => {
                            let source = self.security.module_of_blob(target, || self.js.blob(&url));
                            self.note_failure(Some(url.clone()), &source);
                            let source = source.map(|text| (url.clone(), text));
                            self.answers.push_back(module_answer(&url, source));
                        }
                        Some(target) => {
                            let request = self.module_requests.remove(&url).unwrap_or_else(|| SubresourceRequest {
                                nonce: self.nonce.clone(),
                                parser_inserted: false,
                                ..SubresourceRequest::new(target, Destination::Module)
                            });
                            self.links.module_sent(&url);
                            // A link may still name it, which is then not for later.
                            self.wanted.push(url.clone());
                            self.submit(Tag::Module(url), script_job(request, &self.opts));
                        }
                        None => {
                            let error = Err("the URL is not allowed".into());
                            self.answers.push_back(module_answer(&url, error));
                        }
                    }
                }
            }
        }
        self.send_for_workers();
        self.send_requests();
        self.obey_sockets();
        self.obey_media();
        let violations = self.security.take_violations(self.services.borrow().referrer.as_deref());
        self.answers.extend(violations.into_iter().map(|v| Answer::Violation(Box::new(v))));
        self.drain_mutations();
        self.mind_links();
        if !self.services.borrow().pictures.live {
            self.mind_pictures();
        }
    }

    /// Has the requests from now on checked against the policies that scripts
    /// have added.
    fn follow_policies(&mut self) {
        let services = self.services.borrow();
        if !Arc::ptr_eq(&services.page.security, &self.security) {
            self.security = services.page.security.clone();
        }
    }

    /// Sends for a module that is no script. What it is decides about the
    /// directive of the policies.
    fn send_for_data(&mut self, module: ModuleRequest) {
        let destination = match module.kind {
            ModuleType::Css => Destination::Style,
            _ => Destination::Connect,
        };
        let target = Url::parse(&module.url).ok().filter(|u| u.scheme() == "blob" || allowed(&self.page_url, u));
        let Some(target) = target else {
            self.answers.push_back(Answer::Module(module, Err("the URL is not allowed".into())));
            return;
        };
        if target.scheme() == "blob" {
            let source = self.security.data_of_blob(&target, destination, || self.js.blob(&module.url));
            let source = source.map(|(mime, text)| ModuleSource { url: module.url.clone(), mime, text });
            self.note_failure(Some(module.url.clone()), &source);
            self.answers.push_back(Answer::Module(module, source));
            return;
        }
        let request = SubresourceRequest {
            mode: RequestMode::Cors,
            credentials: Credentials::SameOrigin,
            nonce: self.nonce.clone(),
            parser_inserted: false,
            of_sheet: false,
            detail: matches!(module.kind, ModuleType::Json).then_some("json"),
            ..SubresourceRequest::new(target, destination)
        };
        self.submit(Tag::Data(module), script_job(request, &self.opts));
    }

    fn ordered_ready(&mut self, position: u64, source: Sourced) {
        let list = &mut self.ordered;
        let Some(index) = position.checked_sub(list.first) else { return };
        let Some((_, slot)) = list.slots.get_mut(index as usize) else { return };
        list.bytes += source_bytes(&source);
        // The diagnostic has already been recorded.
        *slot = Some(source.map_err(|_| String::new()));
        if index == 0 {
            self.answers.push_back(Answer::Ordered);
        }
    }

    fn run_inserted(&mut self, node: NodeId, source: Sourced) -> bool {
        let Ok((text, url)) = source else { return false };
        self.report.executed += 1;
        self.prime();
        self.know_fonts(Some(&text));
        self.enter(|js| js.run_script(node, &text, &url));
        true
    }

    /// Delivers answers until there are none, also those that arise on the way.
    fn deliver(&mut self) {
        while !self.left.is_zero() {
            let Some(mut answer) = self.answers.pop_front() else { break };
            if let Answer::Ordered = answer {
                let list = &mut self.ordered;
                let Some((node, Some(source))) = list.slots.pop_front() else { continue };
                list.first += 1;
                list.bytes -= source_bytes(&source);
                if matches!(list.slots.front(), Some((_, Some(_)))) {
                    self.answers.push_front(Answer::Ordered);
                }
                let document = list.document;
                let loaded = self.run_inserted(node, source);
                // Even if the next source is here, fire load/error first.
                if self.ordered.document == document {
                    self.answers.push_front(Answer::Resource(node, loaded));
                } else {
                    self.js.on(|js| js.discard_inserted_script(node));
                }
                continue;
            }
            if let Answer::Picture(node, loaded) = &mut answer {
                match self.services.borrow_mut().pictures.owes(*node) {
                    Some(now) => *loaded = now,
                    None => continue,
                }
            }
            if let Answer::Module(ModuleRequest { url, kind: ModuleType::JavaScript }, Err(_)) = &answer {
                self.lost_modules.insert(url.clone());
            }
            if let Answer::Letter(letter) = &answer {
                self.sync_windows();
                let (js, me) = (self.js.clone(), self.services.borrow().frames.seat.me);
                self.enter_page(|rt| js.windows().borrow_mut().deliver(rt, me, letter));
                continue;
            }
            self.enter(|js| {
                match answer {
                    Answer::Resource(node, loaded) => js.resource_done(node, loaded),
                    Answer::Module(module, result) => js.complete_module(&module, result),
                    Answer::Fetch(id, result) => js.complete_fetch(id, result),
                    Answer::Begin(id, response) => js.begin_response(id, response),
                    Answer::Data(id, data) => drop(js.response_data(id, data)),
                    Answer::End(id, result) => js.end_response(id, result),
                    Answer::Worker(id, result) => js.complete_worker_script(id, result),
                    Answer::Picture(node, loaded) => js.image_done(node, loaded),
                    Answer::Frame(node) => drop(js.dispatch_event(node, "load", false)),
                    Answer::Travel((url, state)) => js.restore_history(&url, state.as_deref()),
                    Answer::Stored(news) => {
                        let mut args = vec![JsValue::Number(news.index as f64)];
                        args.extend(news.change.as_deref().map(|text| JsValue::String(text.to_owned())));
                        js.bootstrap("web_storage", &args)?;
                    }
                    Answer::Service(note) => js.service_note(note),
                    Answer::Violation(what) => js.policy_violated(None, &what),
                    Answer::Ordered | Answer::Letter(_) => {}
                }
                Ok(())
            });
        }
    }

    fn drain_mutations(&mut self) -> bool {
        let new = self.js.take_mutations();
        let changed = !new.is_empty();
        if changed || !new.freed.is_empty() {
            self.js.with_document(|doc| self.links.follow(doc, &new));
        }
        self.report.mutations += new.records.len();
        {
            let services = &mut *self.services.borrow_mut();
            services.forget_nodes(&new.freed);
            self.js.with_view(|view| services.follow_pictures(view, &new));
            if !services.files.is_empty() {
                self.js.with_view(|view| services.files.tidy(view));
            }
        }
        // The session looks for itself, as it also has pages without scripts.
        if changed && self.clock.skips() {
            self.services.borrow_mut().frames.stale = true;
        }
        let all = &mut self.mutations;
        if new.overflowed || all.records.len() + new.records.len() > 1 << 18 {
            all.records = Vec::new();
            all.overflowed = true;
        } else if !all.overflowed {
            all.records.extend(new.records);
        }
        changed
    }

    /// Takes one result from the network, if there is one within `wait`.
    /// Returns whether there was.
    fn receive(&mut self, wait: Duration) -> bool {
        if self.read_streams() | self.read_sockets() | self.read_media() | self.read_frames() | self.read_storage() | self.read_service() | self.read_pictures() {
            self.received += 1;
            return true;
        }
        if self.orders.in_flight == 0 {
            if !wait.is_zero() {
                // For a message of a worker, or the answer to a `fetch`.
                self.orders.wake.wait(wait);
            }
            return false;
        }
        let Some((tag, result)) = self.orders.next(wait) else {
            return false;
        };
        self.received += 1;
        match tag {
            Tag::Script(i) => {
                self.report.fetched += 1;
                let result = decode_script(result);
                let url = self.scripts[i].request.as_ref().map(|r| r.url.to_string());
                self.note_failure(url, &result);
                self.scripts[i].source = Source::Ready(result);
                if self.scripts[i].when == When::Async {
                    self.run(i);
                }
            }
            Tag::Module(url) => {
                self.report.fetched += 1;
                let result = module_source(result);
                self.note_failure(Some(url.clone()), &result);
                let came = result.is_ok();
                let waiting = self.links.module_landed(&url, came);
                if self.wanted.contains(&url) {
                    self.wanted.retain(|w| *w != url);
                    self.early.remove(&url);
                    self.answers.push_back(module_answer(&url, result));
                    self.deliver();
                } else if let Some(kept) = self.early.get_mut(&url) {
                    *kept = Some(result);
                }
                if !waiting.is_empty() {
                    self.answers.extend(waiting.into_iter().map(|link| Answer::Resource(link, came)));
                    self.deliver();
                }
                self.run_ready_modules();
            }
            Tag::Data(module) => {
                let result = data_source(result);
                self.note_failure(Some(module.url.clone()), &result);
                self.answers.push_back(Answer::Module(module, result));
                self.deliver();
                self.run_ready_modules();
            }
            // Only leaves `Orders::next` as what it stands for.
            Tag::Ahead(..) => {}
            Tag::Preload(link, number) => {
                if let Some(loaded) = self.links.landed(link, number, &result) {
                    self.answers.push_back(Answer::Resource(link, loaded));
                    self.deliver();
                }
            }
            Tag::Worker(id, worker, first) => {
                let source = self.worker_source(worker, first, result);
                self.answers.push_back(Answer::Worker(id, source));
                self.deliver();
            }
            Tag::Import(url, depth) => {
                self.blocking -= 1;
                self.importing.remove(&url);
                // A link with its own request (possibly with integrity) takes precedence.
                if !self.services.borrow().css.contains_key(&url) {
                    self.driver_sheet(url, depth, result);
                }
            }
            Tag::Ordered(position, url) => {
                self.report.fetched += 1;
                if position >= self.ordered.first {
                    let mut source = decode_script(result);
                    // Only later responses need storage while the head is missing.
                    if position != self.ordered.first
                        && source_bytes(&source) > self.opts.total_byte_budget.saturating_sub(self.ordered.bytes)
                    {
                        source = Err("ordered scripts exceed page byte budget".into());
                    }
                    self.note_failure(Some(url), &source);
                    self.ordered_ready(position, source);
                    self.deliver();
                }
            }
            Tag::Inserted(request) => {
                self.blocking -= 1;
                let node = request.node;
                let loaded = if request.kind == lean_js::ResourceKind::Stylesheet {
                    self.driver_sheet(request.url, 0, result)
                } else {
                    self.report.fetched += 1;
                    let result = decode_script(result);
                    self.note_failure(Some(request.url), &result);
                    self.run_inserted(node, result)
                };
                self.answers.push_back(Answer::Resource(node, loaded));
                self.deliver();
            }
        }
        true
    }

    /// Looks which frames the document has now.
    fn follow_frames(&mut self) {
        if self.services.borrow().frames.stale {
            follow_frames(&self.js, &self.services);
        }
        self.sync_windows();
        self.run_frame_code();
    }

    /// Runs the script of a `javascript:` URL that this document has, in a
    /// document of the page or in this one. Whether this one may lead that one
    /// elsewhere is for the caller to ask.
    pub fn run_code(&mut self, id: Option<u32>, code: &Url) {
        let from = self.js.frame();
        let target = match id {
            Some(id) => self.js.page(|js| self.js.windows().borrow().document(js, id)),
            None => Some(from),
        };
        let Some(target) = target else {
            return self.security.warn("a javascript: URL was refused, as it leads to a document of another origin".into());
        };
        self.prime();
        self.enter(|js| {
            js.in_frame(target, |js| js.run_javascript_url(from, code.as_str()));
            Ok(())
        });
    }

    /// Runs the scripts that new frames have for their addresses.
    pub fn run_frame_code(&mut self) {
        let all = self.services.borrow_mut().frames.take_code();
        for (id, code) in all {
            self.run_code(Some(id), &code);
        }
    }

    /// Makes the engine know the other documents of the page.
    fn sync_windows(&mut self) {
        // As long as their frames are still there.
        crate::frames::end_guests(&self.services, false);
        let (own, me) = {
            let frames = &self.services.borrow().frames;
            (frames.own(), frames.seat.me)
        };
        let windows = &mut *self.js.windows().borrow_mut();
        if windows.is_stale() || !own.is_empty() {
            let services = self.services.borrow();
            let new: Vec<_> = services.frames.empties().into_iter().filter(|e| windows.wants_blank(e.1, e.2)).collect();
            let budget = self.opts.scripts.budget / 3;
            let origin = |(node, id, _)| (id, self.js.with_document(|doc| services.blank_origin(doc, node, &self.cx, self.clock, budget)));
            let blanks: std::collections::BTreeMap<_, _> = new.into_iter().map(origin).collect();
            windows.desk.borrow_mut().blanks = blanks;
        }
        windows.set_own(me, own);
        windows.sync(&self.js);
    }

    /// Takes what other documents of the page have sent to this one. Returns
    /// whether there was anything.
    fn read_frames(&mut self) -> bool {
        {
            let services = &mut *self.services.borrow_mut();
            let pictures = self.clock.skips() && services.receive_frames();
            if !services.frames.has_post() {
                return pictures;
            }
            self.answers.extend(services.frames.take_loads().into_iter().map(Answer::Frame));
            self.answers.extend(services.frames.take_letters().into_iter().map(Answer::Letter));
        }
        self.sync_windows();
        true
    }

    /// Takes what other pages have changed in `localStorage`. Returns whether
    /// there was anything.
    fn read_storage(&mut self) -> bool {
        let services = self.services.borrow();
        if !services.web.has_news() {
            return false;
        }
        self.answers.extend(services.web.news().into_iter().map(Answer::Stored));
        true
    }

    /// Takes what service workers have for the document. Returns whether there
    /// was anything.
    fn read_service(&mut self) -> bool {
        if !self.security.has_service_news() {
            return false;
        }
        for note in self.security.service_news() {
            if note.what == "log" {
                self.security.warn(format!("service worker: {}", note.texts.join(" ")));
            } else if note.what == "shared-log" {
                self.security.warn(format!("shared worker: {}", note.texts.join(" ")));
            } else {
                self.answers.push_back(Answer::Service(note));
            }
        }
        true
    }

    /// For a page that is only captured: says how large its frames are, and does
    /// what its scripts want of them.
    fn mind_frames(&mut self) {
        self.follow_frames();
        {
            let frames = &self.services.borrow().frames;
            let leads = frames.desk.borrow_mut().take_leads(frames.seat.me);
            // The page itself stays where it is, as with a link.
            leads.into_iter().for_each(|l| drop(frames.lead(l)));
        }
        if self.services.borrow().frames.is_asking() {
            grant(&self.js, &self.services);
        }
        if !self.loading.as_ref().is_none_or(Loading::is_parsed) || !self.services.borrow().frames.wants_places() {
            return;
        }
        let (services, cx, opts) = (&self.services, &self.cx, &self.opts);
        self.js.with_view(|view| {
            let services = &mut *services.borrow_mut();
            if too_deep(view.document) {
                return;
            }
            services.bring_up(view, cx, Need::Layout);
            let boxes = std::mem::take(&mut services.boxes);
            if let (Some(styles), Some(layout)) = (&boxes.styles, &boxes.layout) {
                let v = opts.viewport;
                services.place_frames(layout, styles, v.device_pixel_ratio, v.height * (1.0 + opts.lazy_margin));
            }
            services.boxes = boxes;
        });
    }

    /// Finds out what `<img>` elements ask for, sends for it, and has those
    /// told that know.
    pub(crate) fn mind_pictures(&mut self) {
        if !self.services.borrow().pictures.has_news() {
            return;
        }
        let blobs = {
            let services = &mut *self.services.borrow_mut();
            let page = services.page.security.clone();
            self.js.with_view(|view| services.look_at_pictures(view, &self.cx, &page, Vec::new()));
            services.pictures.take_blobs()
        };
        for url in blobs {
            let known = Url::parse(&url).is_ok_and(|u| self.security.allows_blob(&u, Destination::Image));
            let blob = if known { self.js.blob(&url) } else { None };
            let services = &mut *self.services.borrow_mut();
            let store = services.canvases.borrow().images.clone();
            let image = blob.and_then(|b| images::add(&store, images::Body { bytes: b.bytes, readable: true, site: None }).ok());
            services.pictures.landed(&url, image);
        }
        let services = &mut *self.services.borrow_mut();
        self.js.with_document(|doc| services.pictures.send(doc, |to| pictures::may_ask(&self.security, to)));
        if !services.pictures.live {
            let jobs = services.pictures.take_jobs();
            if !jobs.is_empty() {
                crate::warm::send_late(jobs, &self.orders.client, &self.orders.budget, &self.security, &self.opts, &self.orders.wake);
            }
        }
        for id in services.pictures.take_loose() {
            services.canvases.borrow().images.remove(id);
        }
        let ready = services.pictures.take_ready();
        if !services.pictures.live {
            ready.iter().for_each(|r| services.show_picture(r.0));
        }
        self.answers.extend(ready.into_iter().map(|(node, loaded)| Answer::Picture(node, loaded)));
    }

    /// Takes the pictures that have arrived for a captured page. Returns
    /// whether there were any.
    fn read_pictures(&mut self) -> bool {
        if self.services.borrow().pictures.live {
            return false;
        }
        let mut arrived = Vec::new();
        self.orders.budget.with_early(|early| {
            let Some(early) = early else { return };
            while let Some((asset, result)) = early.fetcher.next(Duration::ZERO) {
                match asset {
                    images::Asset::Image(key) => {
                        early.images.retain(|i| *i != key);
                        arrived.push((key, result));
                    }
                    // Until a rule asks for it.
                    images::Asset::EarlyFont(url) => drop(early.fonts.arrived(&url, result.map(|b| b.bytes))),
                    _ => {}
                }
            }
        });
        let any = !arrived.is_empty();
        for (key, result) in arrived {
            let services = &mut *self.services.borrow_mut();
            let store = services.canvases.borrow().images.clone();
            let image = result.and_then(|body| images::add(&store, body));
            if let Err(message) = &image {
                let url = pictures::url_of(&key).chars().take(160).collect();
                services.errors.push(ResourceError { url, kind: ResourceKind::Image, message: message.clone() });
            }
            services.pictures.landed(&key, image.ok());
        }
        if any {
            self.mind_pictures();
        }
        any
    }

    /// Whether something may arrive for scripts.
    fn is_expecting(&self) -> bool {
        self.orders.in_flight > 0 || self.hears() || self.streams.has_kept() || self.media.expects()
    }

    /// Whether something may arrive that rings the bell.
    fn hears(&self) -> bool {
        !self.streams.is_empty() || !self.sockets.is_empty() || { let s = self.services.borrow(); s.calls.is_open() || s.tracks.is_open() }
    }

    /// Does what script has asked of its players.
    fn obey_media(&mut self) {
        let (orders, bell) = {
            let services = &mut *self.services.borrow_mut();
            (std::mem::take(&mut services.media), services.bell.clone())
        };
        for order in orders {
            if let MediaOrder::Close(id) = order {
                self.services.borrow().canvases.borrow_mut().close_film(id.0);
            }
            self.media.obey(order, &self.orders.client, &self.security, &bell);
        }
        self.tell_players();
    }

    /// Tells script what its players have done. That only queues tasks.
    /// Returns whether there was anything.
    fn read_media(&mut self) -> bool {
        let news = self.media.read();
        for (id, update) in &news {
            self.js.media_update(*id, update);
        }
        if !news.is_empty() {
            self.tell_players();
        }
        let frames = self.media.frames();
        for (node, id, frame, readable) in &frames {
            self.services.borrow().canvases.borrow_mut().show_film(*node, id.0, frame, *readable);
            let count = self.media.shown(*id);
            self.js.media_update(*id, &lean_js::MediaUpdate::Frame { at: frame.at, size: (frame.width, frame.height), count });
        }
        !news.is_empty() || !frames.is_empty()
    }

    /// Keeps what the controls of the players show.
    fn tell_players(&self) {
        if self.media.expects() {
            let services = self.services.borrow();
            let mut canvases = services.canvases.borrow_mut();
            canvases.players.extend(self.media.states());
        }
    }

    /// Loads the `<audio>` and `<video>` of the markup that have controls or
    /// play by themselves, which no script may ever touch. Those that load
    /// nothing yet only get their controls: what script has for players is
    /// made when the first one is needed.
    pub(crate) fn mind_media(&mut self) {
        let found: Vec<NodeId> = self.js.with_document(|d| {
            let all = d.descendants(d.root());
            all.filter(|&n| crate::controls::is_wanted(d, n))
                .take(32)
                .collect()
        });
        for node in found {
            {
                let services = self.services.borrow();
                services.canvases.borrow_mut().players.entry(node).or_default();
            }
            if self.js.with_document(|d| crate::controls::can_wait(d, node)) {
                continue;
            }
            self.enter(|js| {
                js.media_control(node, MediaControl::Load);
                Ok(())
            });
        }
    }

    fn resource_error(&mut self, url: String, kind: ResourceKind, message: String) {
        self.services.borrow_mut().errors.push(ResourceError { url, kind, message });
    }

    fn note_failure<T>(&mut self, url: Option<String>, result: &Result<T, String>) {
        if let (Some(url), Err(message)) = (url, result) {
            self.resource_error(url, ResourceKind::Script, message.clone());
        }
    }

    /// Whether `document.write` reaches the parser.
    fn let_write(&self, on: bool) {
        if let Some(feed) = &mut self.services.borrow_mut().feed {
            feed.let_write(on);
        }
    }

    /// Runs a script of the page whose source is here.
    fn run(&mut self, i: usize) {
        if self.services.borrow().opened != 0 {
            // It belongs to what was there before.
            self.scripts[i].source = Source::Done;
            return;
        }
        let node = self.scripts[i].node;
        let external = self.scripts[i].request.is_some();
        let (loaded, source) = match std::mem::replace(&mut self.scripts[i].source, Source::Done) {
            Source::Ready(Ok(source)) => (true, Some(source)),
            Source::Ready(Err(_)) => (false, None),
            Source::Module(script) => {
                self.report.executed += 1;
                self.prime();
                self.know_fonts(None);
                self.enter(|js| js.run_module(&script));
                let lost = |r: &SubresourceRequest| self.lost_modules.contains(r.url.as_str());
                (!self.scripts[i].request.as_ref().is_some_and(lost), None)
            }
            Source::Waiting | Source::Done => return,
        };
        if let Some((text, mut url)) = source {
            self.prime();
            if url.is_empty() {
                url = self.page_url.to_string();
            }
            self.report.executed += 1;
            self.let_write(self.scripts[i].when == When::InOrder);
            self.know_fonts(Some(&text));
            self.enter(|js| js.run_script(node, &text, &url));
            self.let_write(false);
        }
        if external || !loaded {
            self.answers.push_back(Answer::Resource(node, loaded));
        }
        self.deliver();
    }

    /// Runs `async` modules and inserted ones whose graphs are complete.
    fn run_ready_modules(&mut self) {
        for i in 0..self.scripts.len() {
            if self.scripts[i].when == When::Async && self.is_ready(i) && self.scripts[i].module {
                self.run(i);
            }
        }
        let mut waiting = std::mem::take(&mut self.inserted_modules);
        waiting.retain(|(script, url)| {
            if !self.js.is_module_ready(script) {
                return true;
            }
            self.report.executed += 1;
            self.prime();
            self.enter(|js| js.run_module(script));
            let loaded = !self.lost_modules.contains(url);
            self.answers.push_back(Answer::Resource(script.node, loaded));
            false
        });
        self.inserted_modules.append(&mut waiting);
        self.deliver();
    }

    fn is_ready(&mut self, i: usize) -> bool {
        match &self.scripts[i].source {
            Source::Waiting => false,
            Source::Ready(_) => true,
            Source::Module(script) => self.js.is_module_ready(script),
            Source::Done => false,
        }
    }

    fn overall_deadline_passed(&self, started: Instant) -> bool {
        started.elapsed() >= self.opts.overall_deadline
    }

    /// Runs the scripts of the document up to `DOMContentLoaded`.
    fn run_document(&mut self) {
        let mut course = self.begin_document(None);
        while self.step_document(&mut course, Duration::from_millis(20)) != Step::Done {}
    }

    /// The whole life of the page.
    fn page(&mut self) {
        self.run_document();
        self.mind_frames();

        // `load` waits for async scripts and for what scripts inserted.
        while self.pending_before_load() && !self.left.is_zero() {
            self.turn(None, false);
        }
        self.services.borrow_mut().is_loaded = true;
        self.enter(|js| {
            js.fire_load();
            Ok(())
        });
        self.security.end_load();
        self.mind_media();

        let loaded = Instant::now();
        self.loaded = Some(loaded);
        self.pictures_due = Some(PICTURE_PATIENCE);
        self.orders.watch();
        let before = self.spent();
        self.settle();
        self.pictures_due = None;
        self.report.settle_time = loaded.elapsed();
        self.report.settle = self.spent().since(&before);
        self.report.settle.requests = self.orders.watched(loaded);
    }

    /// What was spent so far.
    fn spent(&self) -> SettleReport {
        let (r, s) = (&self.report, self.services.borrow());
        SettleReport {
            script: r.script_time.saturating_sub(s.layout_time),
            cost: s.cost,
            layouts: s.layouts,
            fetch_wait: r.fetch_wait,
            timer_wait: r.timer_wait,
            frame_wait: r.frame_wait,
            requests: Vec::new(),
        }
    }

    /// Runs the event loop after `load`.
    fn settle(&mut self) {
        if self.opts.scripts.until == Until::Load {
            self.deliver();
            self.enter_page(|js| {
                js.run_until_idle(Duration::from_millis(100));
                Ok(())
            });
            if self.wants_frame() {
                self.frame();
            }
            return;
        }
        let waits = matches!(self.opts.scripts.until, Until::Console(_));
        let mut last_change = (self.now(), Instant::now());
        // When the next animation frame is due, if the page wants one.
        let mut frame_due = None;
        let mut resumed = false;
        loop {
            if self.left.is_zero() {
                self.report.timed_out = true;
                break;
            }
            let before = (self.report.mutations, self.received);
            if self.wants_frame() {
                frame_due.get_or_insert(self.now() + FRAME);
            } else {
                frame_due = None;
            }
            let idle = self.turn(frame_due, std::mem::take(&mut resumed)) && !self.wants_frame();
            if frame_due.is_some_and(|at| self.now() >= at) {
                frame_due = None;
                self.frame();
            }
            let changed = self.report.mutations != before.0;
            if changed {
                last_change = (self.now(), Instant::now());
            }
            if self.received != before.1 {
                // Script has not had its turn with the answer yet.
                continue;
            }
            if self.services.borrow().last_words.is_some() {
                if !changed && idle {
                    // Somebody else may still have something to say, in real time.
                    let from = Instant::now();
                    self.receive(Duration::from_millis(20).min(self.left));
                    self.left = self.left.saturating_sub(from.elapsed());
                }
            } else if waits {
                if !changed {
                    break;
                }
            } else {
                match self.settle_step(changed, idle || self.now() - last_change.0 >= QUIET) {
                    minder::Settle::Continue => continue,
                    minder::Settle::Finish => break,
                    minder::Settle::CheckTimers => {}
                }
                if !self.wait_for_worker_event(last_change.1 + QUIET) {
                    break;
                }
                // A new task may schedule a page timer without changing the DOM.
                // The worker deadline, unlike the page clock, stays fixed.
                resumed = true;
                last_change.0 = self.now();
            }
        }
    }

    /// The page has settled. Polling a sleeping worker must not take another
    /// page turn: even a silent poll could advance the clock to an old interval.
    fn wait_for_worker_event(&mut self, quiet_until: Instant) -> bool {
        let received = self.received;
        let Some(mut time) = self.worker_timer_wait(quiet_until) else { return false };
        // Capture would end here without the worker. Retire old callbacks
        // before waiting: receive can itself dispatch an answer and schedule
        // fresh callbacks, regardless of what wakes the page.
        self.js.page(|js| js.clear_page_timers_and_frames());
        loop {
            self.wait(time, For::WorkerTimer);
            self.mind_workers(Some(self.opts.scripts.budget / 2));
            if self.received != received || self.awaits_other_work() || self.js.pending(Duration::ZERO).tasks > 0 {
                return true;
            }
            if self.workers_work() {
                time = self.worker_poll().0;
                if time.is_zero() || self.left <= POLL {
                    return false;
                }
            } else if let Some(next) = self.worker_timer_wait(quiet_until) {
                time = next;
            } else {
                return false;
            }
        }
    }

    /// The time of the page, with what was skipped.
    fn now(&self) -> Duration {
        Duration::try_from_secs_f64(self.js.now() / 1000.0).unwrap_or_default()
    }

    fn wants_frame(&mut self) -> bool {
        // Who waits for words waits as long as there is time.
        (self.report.frames < MAX_FRAMES || self.services.borrow().last_words.is_some())
            && (self.js.wants_animation_frame()
                || !self.services.borrow().scrolled.is_empty()
                || self.js.wants_layout_delivery()
                || self.moves_on()
                || self.js.observes_layout() && self.js.with_view(|v| v.version).is_some_and(|v| v != self.observed))
    }

    /// Whether something will move, or has something to tell.
    fn moves_on(&self) -> bool {
        let services = self.services.borrow();
        services.moves.goes_on(services.boxes.styles.as_ref(), &self.cx)
    }

    /// Animations of a captured page move to the time of this frame.
    fn move_on(&mut self) {
        let time = self.js.now();
        let events = {
            let services = &mut *self.services.borrow_mut();
            if !services.moves.is_on {
                return;
            }
            services.moves.now = time;
            let cx = &self.cx;
            self.js.with_view(|view| {
                if services.moves.is_behind(services.boxes.styles.as_ref()) && !too_deep(view.document) {
                    services.bring_up(view, cx, Need::Styles);
                }
            });
            services.moves.take_events(services.boxes.styles.as_ref(), cx)
        };
        if let Some(events) = events {
            self.enter(|js| {
                js.deliver_animations(time, &events);
                Ok(())
            });
        }
    }

    fn frame(&mut self) {
        self.report.frames += 1;
        self.move_on();
        if !self.services.borrow().scrolls.is_empty() {
            // What is scrolled may reach less far by now, which is to be told.
            let (services, cx) = (&self.services, &self.cx);
            self.js.with_view(|view| {
                let services = &mut *services.borrow_mut();
                if !services.boxes.are_of(view.version).1 && !too_deep(view.document) {
                    services.bring_up(view, cx, Need::Layout);
                }
            });
        }
        let scrolled = std::mem::take(&mut self.services.borrow_mut().scrolled);
        self.enter(|js| {
            for node in scrolled {
                let target = node.unwrap_or_else(|| js.with_document(|d| d.root()));
                // All scrolling is done at once here.
                for name in ["scroll", "scrollend"] {
                    let event = TrustedEvent { bubbles: node.is_none(), ..TrustedEvent::new(name, EventData::Plain) };
                    js.dispatch(EventTarget::Node(target), &event);
                }
            }
            js.run_animation_frame();
            js.deliver_layout();
            Ok(())
        });
        self.observed = self.js.with_view(|v| v.version).unwrap_or(self.observed);
    }

    fn pending_before_load(&self) -> bool {
        let waiting = |s: &Script| s.when == When::Async && !matches!(s.source, Source::Done);
        !self.ordered.slots.is_empty()
            || self.loading.as_ref().is_some_and(Loading::is_busy)
            || { let p = &self.services.borrow().pictures; p.is_waiting() || p.has_news() }
            || self.services.borrow().frames.is_loading()
            || self.answers.iter().any(|a| matches!(a, Answer::Frame(_) | Answer::Picture(..)))
            || self.orders.in_flight > 0
            && (self.blocking > 0 || !self.inserted_modules.is_empty() || self.scripts.iter().any(waiting))
    }

    /// Time since `from` without the script that ran in it; `from` also has the
    /// script time of then.
    fn waited_since(&self, from: (Instant, Duration)) -> Duration {
        from.0.elapsed().saturating_sub(self.report.script_time - from.1)
    }

    /// Lets time pass, or handles a result that comes in; charged to the
    /// budget. While requests are under way that matter, time is real, as nobody
    /// knows how long they take.
    fn wait(&mut self, time: Duration, why: For) {
        let time = time.min(self.left);
        let from = (Instant::now(), self.report.script_time);
        let waited = if matches!(why, For::WorkerTimer) || self.awaits() || self.services.borrow().frames.is_loading() {
            // Workers are looked after in between.
            let most = self.pictures_due.unwrap_or(POLL);
            self.receive(time.min(most));
            if let Some(left) = &mut self.pictures_due {
                *left = left.saturating_sub(from.0.elapsed());
                if left.is_zero() {
                    self.pictures_due = None;
                    self.send_for_pictures();
                }
            }
            // Script time inside is already charged.
            self.waited_since(from)
        } else {
            if self.clock.skips() {
                self.report.skipped += time;
                let at = self.js.now() + time.as_secs_f64() * 1000.0;
                self.services.borrow_mut().moves.now = at;
                self.enter_page(|js| {
                    js.run_timers_at(at, SLICE);
                    Ok(())
                });
            } else {
                std::thread::sleep(time);
            }
            time
        };
        self.left = self.left.saturating_sub(waited);
        let real = self.waited_since(from);
        *match why {
            For::Network => &mut self.report.fetch_wait,
            For::Timer | For::WorkerTimer => &mut self.report.timer_wait,
            For::Frame => &mut self.report.frame_wait,
        } += real;
    }

    /// One round of the event loop. If nothing is due, waits for what comes
    /// first: a timer, the network, or the animation frame at `frame`. Returns
    /// whether nothing is left to do that is worth waiting for.
    fn turn(&mut self, frame: Option<Duration>, resumed: bool) -> bool {
        self.services.borrow_mut().moves.follow(self.js.now());
        self.mind_frames();
        crate::frames::step_guests(&self.services, &self.js, Instant::now());
        if self.is_behind() {
            self.seen = self.js.ran();
            self.collect();
        }
        self.deliver();
        while self.receive(Duration::ZERO) {}
        self.know_fonts(None);
        self.mind_workers(Some(self.opts.scripts.budget / 2));
        let mut state = IdleState::Idle;
        // The slice ends between tasks; a single task may take longer.
        self.enter_page(|js| {
            state = js.run_until_idle(SLICE);
            Ok(())
        });
        self.run_ready_modules();
        if self.loaded.is_none() && !self.pending_before_load() {
            // It is time for `load`, whatever timers there are.
            return false;
        }
        let timer = match state {
            IdleState::DeadlineReached => return false,
            IdleState::WaitingForTimer { due_in_ms } if due_in_ms <= TIMER_CAP_MS || matches!(self.opts.scripts.until, Until::Console(_)) => {
                Some(Duration::from_secs_f64(due_in_ms / 1000.0).max(Duration::from_micros(200)))
            }
            IdleState::Idle | IdleState::WaitingForTimer { .. } => None,
        };
        // A late task can request both a frame and a timer. Let settle
        // schedule the new frame before skipping to the timer.
        if resumed && frame.is_none() && timer.is_some() && self.wants_frame() {
            return false;
        }
        let frame = frame.map(|at| at.saturating_sub(self.now()));
        match (timer, frame) {
            (Some(timer), None) => self.wait(timer, For::Timer),
            (Some(timer), Some(frame)) if timer < frame => self.wait(timer, For::Timer),
            (_, Some(frame)) => self.wait(frame, For::Frame),
            (None, None) => {
                let received = self.received;
                let working = self.workers_work();
                if working || self.awaits() {
                    let (time, why) = if working { self.worker_poll() } else { (POLL, For::Network) };
                    self.wait(time, why);
                }
                // What came in may have queued tasks.
                return self.received == received && !working;
            }
        }
        false
    }

    /// The page is loaded: sends for the pictures and fonts it shows, while its
    /// scripts wait for answers. If these come at once it is not worth it, as
    /// the page has to be styled and laid out for it.
    fn send_for_pictures(&mut self) {
        let opts = self.opts.clone();
        if self.opts.scripts.until == Until::Load || !(opts.load_images || opts.load_fonts) {
            return;
        }
        let Some(base) = self.loading.as_ref().map(|l| l.base().clone()) else { return };
        let (services, cx, orders, page) = (&self.services, &self.cx, &self.orders, &self.security);
        self.js.with_view(|view| {
            let services = &mut *services.borrow_mut();
            if too_deep(view.document) {
                return;
            }
            services.bring_up(view, cx, if has_lazy(view.document) { Need::Layout } else { Need::Bare });
            // Without all style sheets nobody knows what is shown.
            if !services.is_fresh(view.document) {
                return;
            }
            let Some(styles) = &services.boxes.styles else { return };
            let mut jobs = ahead(view.document, styles, services.boxes.layout.as_ref().zip(services.fonts.as_ref()), &base, cx, &opts);
            jobs.retain(|j| match &j.0 {
                images::Asset::Image(key) => !services.tried.urls.contains(key) && services.pictures.begin(key),
                _ => !services.tried.urls.contains(j.1.request.url.as_str()),
            });
            crate::warm::send_late(jobs, &orders.client, &orders.budget, page, &opts, &orders.wake);
        });
    }

    fn finish(mut self, max_depth: usize) -> Result<ScriptOutcome, Box<Failed>> {
        self.js.watchdog().arm(Duration::from_millis(200));
        self.js.hide_unslotted();
        if self.js.watchdog().disarm().interrupted {
            self.js.clear_interrupt();
        }
        self.drain_mutations();
        // V8 can only do it while the scripts are there.
        // They are written once the services are gone.
        if self.services.borrow().code.is_some() {
            self.js.store_code_caches(CODE_TIME);
        }
        let memory = self.js.memory_usage();
        let mut report = self.report;
        let code = self.js.code_cache_stats();
        (report.code_cache_hits, report.code_cache_stored) = (code.hits, code.stored);
        report.heap_used = memory.heap_used;
        report.heap_total = memory.heap_total;
        // Styles are needed in any case; most of the time little has changed.
        let mut up = (false, false);
        if !self.js.with_document(too_deep) {
            let (services, cx) = (&self.services, &self.cx);
            let brought = self.js.with_view(|view| {
                let services = &mut *services.borrow_mut();
                let layout = services.boxes.layout.is_some() && has_lazy(view.document);
                services.bring_up(view, cx, if layout { Need::Layout } else { Need::Bare });
                services.boxes.are_of(view.version)
            });
            up = brought.unwrap_or(up);
        }
        let (undefined, adopted) = self.js.with_view(|view| {
            let doc = view.document;
            let lacking = doc.has_shadow_roots() && !self.services.borrow().is_fresh(doc);
            (undefined(doc, view), if lacking { adopted_texts(doc, view) } else { AdoptedTexts::new() })
        }).unwrap_or_default();
        {
            let services = &mut *self.services.borrow_mut();
            let store = services.canvases.borrow().images.clone();
            let known = &services.pictures.by_url;
            let found = images::blobs(&self.js, services.boxes.styles.as_ref(), &services.page.security, &store, &|u| known.contains_key(u));
            services.pictures.by_url.extend(found);
        }
        // Those that have not begun need the document around them.
        crate::frames::step_guests(&self.services, &self.js, Instant::now());
        let guests = {
            let frames = &self.services.borrow().frames;
            frames.unhost();
            frames.has_guests().then(|| self.js.clone())
        };
        let mut document = self.js.into_document();
        if max_depth > 0 {
            let root = document.root();
            document.limit_depth(root, max_depth);
        }
        let timings = self.loading.as_ref().map(|l| (l.arrived, l.parse_time));
        let services = &mut *self.services.borrow_mut();
        report.exceptions = services.exceptions;
        report.layouts = services.layouts;
        report.layout_time = services.layout_time;
        report.layout_cost = services.cost;
        report.workers = services.workers;
        report.errors = std::mem::take(&mut services.messages).into_iter().collect();
        report.errors.sort_by(|x, y| y.1.cmp(&x.1).then_with(|| x.0.cmp(&y.0)));
        report.scopes = services.scoped.counts;
        report.rebuilt = std::mem::take(&mut services.rebuilt).into_iter().collect();
        let fresh = services.is_fresh(&document);
        let boxes = std::mem::take(&mut services.boxes);
        Ok(ScriptOutcome {
            guests,
            document,
            fresh,
            sheets: std::mem::take(&mut services.sheets),
            scoped: std::mem::take(&mut services.scoped.sheets),
            undefined,
            adopted,
            report,
            mutations: self.mutations,
            loaded: self.loaded,
            fonts: services.fonts.take(),
            styles: boxes.styles.filter(|_| fresh && up.0),
            layout: boxes.layout.filter(|_| fresh && up.1),
            timings,
            scroll: services.scroll,
            scrolls: std::mem::take(&mut services.scrolls),
        })
    }
}
/// Has the frames of a document show what they are led to.
pub(crate) fn grant(js: &Js, services: &RefCell<Services>) {
    js.with_document(|doc| {
        let services = &mut *services.borrow_mut();
        let page = services.page.security.clone();
        services.frames.grant(doc, &page);
    });
}

/// Looks which frames the document of an engine has now.
pub(crate) fn follow_frames(js: &Js, services: &RefCell<Services>) {
    // What they stand for is with the engine.
    let lacking = js.with_document(|doc| services.borrow().frames.lacking_blobs(doc));
    let blobs = lacking.into_iter().filter_map(|url| {
        let blob = js.blob(&url)?;
        let rules = crate::frames::rules_of(&services.borrow(), &blob);
        Some((url, Arc::new(blob), rules))
    });
    let blobs = blobs.collect();
    services.borrow_mut().frames.blobs = blobs;
    js.with_document(|doc| services.borrow_mut().follow_frames(doc));
}

