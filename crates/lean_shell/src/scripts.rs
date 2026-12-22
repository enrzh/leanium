//! Runs the scripts of a page, after the script processing model of the HTML
//! standard, with one difference: the document is parsed completely before
//! the first script runs. So no script blocks the parser, and
//! `document.write` cannot feed it (`lean_js` inserts the markup behind the
//! running script instead).
//!
//! Order: classic scripts in document order; `async` ones whenever they have
//! arrived; then `defer` scripts and modules in order; `DOMContentLoaded`;
//! what scripts inserted; `load`; then the event loop until the page is quiet
//! or the time is up.
//!
//! What scripts may load, read and run is decided in [`crate::security`]. Not
//! covered, because it happens inside `lean_js` and the shell is not asked:
//! inline scripts and `style` attributes that a script inserts, the mode and
//! credentials options of `fetch`, and `document.cookie`.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use lean_dom::{atoms as a, Document, NodeId};
use lean_js::{
    script_kind, FetchResponse, IdleState, InterruptHandle, JsConfig, JsError, JsErrorKind, JsHost, JsMode,
    JsRuntime, ModuleScript, Mutations, ScriptKind,
};
use lean_net::Client;
use lean_style::{SheetSet, StyleContext, Url};

use crate::css::{decode_css, sheet_response, CssCache, ACCEPT_CSS};
use crate::options::{Budget, LoadOptions};
use crate::page::{ResourceError, ResourceKind};
use crate::pool::{Fetcher, Job};
use crate::script_host::{Services, ShellHost};
use crate::security::{
    element_nonce, CspUse, Destination, PageSecurity, SubresourceRequest, SubresourceResponse,
};

/// The same driver for pages that stay alive.
#[path = "live.rs"]
pub(crate) mod live;

/// The page counts as finished when it has not changed for this long.
const QUIET: Duration = Duration::from_millis(300);
/// Timers further away than this are not waited for.
const TIMER_CAP_MS: f64 = 500.0;
/// Animation frames run after `load`. Endless animations end here.
const MAX_FRAMES: u32 = 10;
const FRAME: Duration = Duration::from_millis(16);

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
    /// Full style computations and layouts of the page itself after scripts.
    pub restyles: usize,
    /// Whether the time was up before the page came to rest.
    pub timed_out: bool,
    /// Whether a script used up the heap limit.
    pub out_of_memory: bool,
}

/// Who a finished request is for.
pub(crate) enum Tag {
    /// A script of the page, by index.
    Script(usize),
    /// A module, by URL.
    Module(String),
    /// A script or style sheet that a script inserted.
    Inserted(lean_js::ResourceRequest),
    /// `fetch` or `XMLHttpRequest`.
    Fetch(u32),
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

/// The scripts of a parsed document.
pub(crate) struct Plan {
    scripts: Vec<Script>,
    import_maps: Vec<String>,
    preloads: Vec<SubresourceRequest>,
    /// A nonce of the page's scripts. What they import inherits it.
    nonce: String,
}

/// Lists what has to run. `None` if that is nothing, so that pages without
/// scripts never pay for V8.
pub(crate) fn plan(doc: &Document, base: &Url, security: &PageSecurity) -> Option<Plan> {
    let mut plan = Plan {
        scripts: Vec::new(),
        import_maps: Vec::new(),
        preloads: Vec::new(),
        nonce: String::new(),
    };
    let mut handlers = false;
    let resolve = |href: &str| {
        let href = href.trim();
        (!href.is_empty())
            .then(|| base.join(href).ok())
            .flatten()
            .filter(|u| allowed(base, u))
    };
    for node in doc.descendants(doc.root()) {
        if !doc.is_html_element(node) {
            continue;
        }
        if doc.tag(node) == Some(a::BODY) {
            handlers |= doc.attr(node, a::ONLOAD).is_some();
        }
        if doc.tag(node) == Some(a::LINK) && doc.attr(node, a::REL) == Some("modulepreload") {
            let url = doc.attr(node, a::HREF).and_then(resolve);
            plan.preloads
                .extend(url.map(|u| SubresourceRequest::of_element(u, Destination::Module, doc, node)));
        }
        if doc.tag(node) != Some(a::SCRIPT) {
            continue;
        }
        let kind = script_kind(doc, node);
        let has = |name| doc.attr(node, name).is_some();
        let module = match kind {
            ScriptKind::Data => continue,
            ScriptKind::ImportMap => {
                let text = doc.text_content(node);
                if security.allows_inline(CspUse::Script, element_nonce(doc, node), &text, "an import map") {
                    plan.import_maps.push(text);
                }
                continue;
            }
            ScriptKind::Classic if has(a::NOMODULE) => continue,
            ScriptKind::Classic => false,
            ScriptKind::Module => true,
        };
        let src = doc.attr(node, a::SRC);
        let destination = if module { Destination::Module } else { Destination::Script };
        let request = src
            .and_then(resolve)
            .map(|u| SubresourceRequest::of_element(u, destination, doc, node));
        let nonce = element_nonce(doc, node);
        let source = match (src, &request) {
            (Some(src), None) => Source::Ready(Err(format!("cannot be loaded from '{src}'"))),
            (Some(_), Some(_)) => Source::Waiting,
            (None, _) => {
                let text = doc.text_content(node);
                if text.trim().is_empty()
                    || !security.allows_inline(CspUse::Script, nonce, &text, "an inline script")
                {
                    continue;
                }
                Source::Ready(Ok((text, String::new())))
            }
        };
        let external = src.is_some();
        if plan.nonce.is_empty() {
            plan.nonce = nonce.to_owned();
        }
        plan.scripts.push(Script {
            node,
            when: if has(a::ASYNC) && (external || module) {
                When::Async
            } else if module || (has(a::DEFER) && external) {
                When::Deferred
            } else {
                When::InOrder
            },
            request,
            module,
            source,
        });
    }
    (!plan.scripts.is_empty() || handlers).then_some(plan)
}

/// Pages from the network must not reach local files.
fn allowed(page: &Url, target: &Url) -> bool {
    match target.scheme() {
        "http" | "https" | "data" => true,
        "file" => page.scheme() == "file",
        _ => false,
    }
}

/// Stops scripts that do not return: a thread that interrupts the runtime when
/// an armed deadline passes.
struct Watchdog {
    shared: Arc<(Mutex<WatchState>, Condvar)>,
}

#[derive(Default)]
struct WatchState {
    deadline: Option<Instant>,
    fired: bool,
    quit: bool,
}

impl Watchdog {
    fn new(handle: InterruptHandle) -> Watchdog {
        let shared = Arc::new((Mutex::new(WatchState::default()), Condvar::new()));
        let theirs = shared.clone();
        std::thread::spawn(move || {
            let (lock, wake) = &*theirs;
            let Ok(mut state) = lock.lock() else { return };
            while !state.quit {
                let now = Instant::now();
                let next = match state.deadline {
                    Some(at) if at <= now => {
                        // Under the lock, so it cannot hit a later task.
                        state.fired = true;
                        state.deadline = None;
                        handle.interrupt();
                        continue;
                    }
                    Some(at) => wake.wait_timeout(state, at - now).map(|r| r.0).map_err(drop),
                    None => wake.wait(state).map_err(drop),
                };
                match next {
                    Ok(s) => state = s,
                    Err(()) => return,
                }
            }
        });
        Watchdog { shared }
    }

    fn set(&self, f: impl FnOnce(&mut WatchState) -> bool) -> bool {
        let Ok(mut state) = self.shared.0.lock() else {
            return false;
        };
        let result = f(&mut state);
        self.shared.1.notify_one();
        result
    }

    fn arm(&self, deadline: Instant) {
        self.set(|s| {
            s.deadline = Some(deadline);
            s.fired = false;
            false
        });
    }

    /// Returns whether the script was interrupted.
    fn disarm(&self) -> bool {
        self.set(|s| {
            s.deadline = None;
            s.fired
        })
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.set(|s| {
            s.quit = true;
            false
        });
    }
}

/// Everything the driver needs from the loader.
pub(crate) struct ScriptInput<'a> {
    pub plan: Plan,
    pub page_url: &'a Url,
    pub security: &'a Arc<PageSecurity>,
    pub cx: &'a StyleContext<'static>,
    pub opts: &'a LoadOptions,
    pub fetcher: Fetcher<Tag>,
    pub sheets: SheetSet,
    pub css: CssCache,
}

pub(crate) struct ScriptOutcome {
    pub document: Document,
    pub sheets: SheetSet,
    /// Signature of the document `sheets` belongs to; `None` if they are gone.
    pub signature: Option<u64>,
    pub css: CssCache,
    pub report: ScriptReport,
    /// What scripts changed, for incremental styling.
    pub mutations: Mutations,
}

impl ScriptOutcome {
    /// For when the engine could not start.
    pub fn without_scripts(document: Document) -> ScriptOutcome {
        ScriptOutcome {
            document,
            sheets: SheetSet::default(),
            signature: None,
            css: CssCache::new(),
            report: ScriptReport::default(),
            mutations: Mutations::default(),
        }
    }
}

/// Creates the fetch threads and sends for the scripts of a plan, to be
/// called before style sheets are loaded so that both travel together.
pub(crate) fn start_fetches(
    plan: &Plan,
    client: &Arc<Client>,
    security: &Arc<PageSecurity>,
    budget: &Arc<Budget>,
    opts: &LoadOptions,
) -> Fetcher<Tag> {
    let fetcher = Fetcher::new(client, security, budget, opts.workers);
    for (i, script) in plan.scripts.iter().enumerate() {
        if let Some(request) = &script.request {
            let tag = if script.module {
                Tag::Module(request.url.to_string())
            } else {
                Tag::Script(i)
            };
            fetcher.submit(tag, script_job(request.clone(), opts));
        }
    }
    for request in &plan.preloads {
        fetcher.submit(Tag::Module(request.url.to_string()), script_job(request.clone(), opts));
    }
    fetcher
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
    let encoding = resp
        .charset
        .as_deref()
        .and_then(|l| encoding_rs::Encoding::for_label(l.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    let (text, _, _) = encoding.decode(&resp.body);
    Ok((text.into_owned(), resp.final_url))
}

/// The final URL of a module and its source, in the order `lean_js` wants.
fn module_source(result: Result<SubresourceResponse, String>) -> Result<(String, String), String> {
    decode_script(result).map(|(text, url)| (url, text))
}

/// All that script learns about a request that failed.
const NETWORK_ERROR: &str = "network error";

/// Final URL and source of a module, or why there is none.
type Sourced = Result<(String, String), String>;

/// Something to tell the runtime. Doing so runs script (event handlers,
/// promise reactions), so it waits for its own turn under the watchdog.
enum Answer {
    Resource(NodeId, bool),
    /// Requested URL; final URL and source.
    Module(String, Sourced),
    Fetch(u32, Result<FetchResponse, String>),
}

struct Driver<'a> {
    js: JsRuntime,
    services: Rc<RefCell<Services>>,
    watchdog: Watchdog,
    fetcher: Fetcher<Tag>,
    page_url: &'a Url,
    security: Arc<PageSecurity>,
    /// See [`Plan::nonce`].
    nonce: String,
    opts: &'a LoadOptions,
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
    inserted_modules: Vec<ModuleScript>,
    /// Not yet delivered.
    answers: VecDeque<Answer>,
    /// Requests under way that the `load` event waits for.
    blocking: usize,
    /// Requests under way in total.
    in_flight: usize,
    /// What is left of the time budget.
    left: Duration,
    report: ScriptReport,
    mutations: Mutations,
    errors: &'a mut Vec<ResourceError>,
}

/// What a [`Driver`] is made from.
pub(crate) struct DriverInput<'a> {
    pub document: Document,
    pub plan: Plan,
    pub page_url: &'a Url,
    pub security: Arc<PageSecurity>,
    pub opts: &'a LoadOptions,
    pub fetcher: Fetcher<Tag>,
    pub services: Rc<RefCell<Services>>,
    pub host: Box<dyn JsHost>,
    pub errors: &'a mut Vec<ResourceError>,
}

/// Runs the scripts of a page. Takes the document and gives it back; the
/// script engine and all its memory are gone afterwards.
pub(crate) fn run_scripts(
    document: Document,
    input: ScriptInput,
    errors: &mut Vec<ResourceError>,
) -> Result<ScriptOutcome, Box<(String, Document)>> {
    let ScriptInput {
        plan,
        page_url,
        security,
        cx,
        opts,
        fetcher,
        sheets,
        css,
    } = input;
    let services = Rc::new(RefCell::new(Services::new(sheets, css, &document)));
    let console = opts.scripts.console;
    let host = ShellHost::new(services.clone(), cx.clone(), opts.viewport, console, opts.scripts.budget / 3);
    let max_depth = document.max_depth();
    let mut d = Driver::start(DriverInput {
        document,
        plan,
        page_url,
        security: security.clone(),
        opts,
        fetcher,
        services,
        host: Box::new(host),
        errors,
    })?;
    d.page();
    d.finish(max_depth)
}

/// Run before any script of a page whose policy forbids `eval` or event handler
/// attributes. V8 has a switch for the former that `lean_js` does not expose;
/// without it, every way to the compiler is replaced, and the originals are
/// unreachable afterwards.
///
/// `lean_js` compiles handler attributes with `Function` and a recognisable
/// text. That is how they are let through, or, if the policy forbids them,
/// refused also when a script inserts them (`innerHTML`). A script that
/// imitates the text gains nothing: where handlers are allowed, it can write
/// one. Handlers allowed by hash (`'unsafe-hashes'`) are refused here.
const NO_COMPILER: &str = r#"(evalAllowed, handlersAllowed) => {
  const { apply, construct } = Reflect, RealFunction = Function;
  const refuse = () => { throw new EvalError('refused by the content security policy (script-src)'); };
  const define = (o, k, value) => Object.defineProperty(o, k, { value, writable: true, configurable: true, enumerable: false });
  const isHandler = (args) => args.length === 3 && args[0] === 'scope1' && args[1] === 'scope2' &&
    typeof args[2] === 'string' && args[2].startsWith('with (scope1) with (scope2) with (this) {\nreturn function on');
  const constructorFor = (sample, name, compile) => {
    const proto = Object.getPrototypeOf(sample);
    const replacement = function (...args) { return compile(args); };
    Object.defineProperty(replacement, 'name', { value: name, configurable: true });
    Object.defineProperty(replacement, 'prototype', { value: proto, writable: false });
    define(proto, 'constructor', replacement);
    return replacement;
  };
  const NewFunction = constructorFor(function () {}, 'Function',
    (args) => ((isHandler(args) ? handlersAllowed : evalAllowed) ? construct(RealFunction, args) : refuse()));
  define(globalThis, 'Function', NewFunction);
  if (evalAllowed) return;
  define(globalThis, 'eval', { eval(code) { return typeof code === 'string' ? refuse() : code; } }.eval);
  for (const [sample, name] of [[async function () {}, 'AsyncFunction'], [function* () {}, 'GeneratorFunction'],
      [async function* () {}, 'AsyncGeneratorFunction']]) {
    Object.setPrototypeOf(constructorFor(sample, name, refuse), NewFunction);
  }
  for (const name of ['setTimeout', 'setInterval']) {
    const original = globalThis[name];
    define(globalThis, name, { [name](f, ...rest) {
      if (typeof f !== 'function') refuse();
      return apply(original, globalThis, [f, ...rest]);
    } }[name]);
  }
}"#;

/// How far the scripts of a document have come.
struct Course {
    started: Instant,
    /// `async` scripts whose place in the document was not reached yet.
    held: VecDeque<usize>,
    phase: When,
    at: usize,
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

impl<'a> Driver<'a> {
    /// Starts the engine and applies the policies that concern the compiler,
    /// before anything of the page runs. A failure gives the document back.
    fn start(input: DriverInput<'a>) -> Result<Driver<'a>, Box<(String, Document)>> {
        let DriverInput { document, plan, page_url, security, opts, fetcher, services, host, errors } = input;
        let (eval, handlers) = (security.allows_eval(), security.allows_handlers());
        let vp = opts.viewport;
        let config = JsConfig {
            mode: if opts.scripts.jitless { JsMode::Jitless } else { JsMode::Jit },
            max_old_space: Some(opts.scripts.max_heap),
            // Costs no measurable time on real pages, but keeps the heap from
            // growing to more than twice its live size (bbc.com: 160 to 100 MB).
            semi_space: Some(2 << 20),
            max_array_buffers: opts.scripts.max_heap,
            viewport: (vp.width as u32, vp.height as u32),
            device_pixel_ratio: f64::from(vp.device_pixel_ratio),
            ..JsConfig::default()
        };
        let js = JsRuntime::new_or_return(config, host, document, page_url.as_str()).map_err(|failed| {
            let (error, document) = *failed;
            Box::new((error.to_string(), document))
        })?;
        let modules = plan.scripts.iter().filter(|s| s.module).filter_map(|s| s.request.as_ref());
        let early = modules.chain(&plan.preloads).map(|request| (request.url.to_string(), None)).collect();
        let in_flight = plan.scripts.iter().filter(|s| s.request.is_some()).count() + plan.preloads.len();
        let mut d = Driver {
            watchdog: Watchdog::new(js.interrupt_handle()),
            js,
            services,
            fetcher,
            page_url,
            security,
            nonce: plan.nonce,
            opts,
            scripts: plan.scripts,
            early,
            wanted: Vec::new(),
            module_requests: HashMap::new(),
            inserted_modules: Vec::new(),
            answers: VecDeque::new(),
            blocking: 0,
            in_flight,
            left: opts.scripts.budget,
            report: ScriptReport::default(),
            mutations: Mutations::default(),
            errors,
        };
        if !(eval && handlers) {
            let source = format!("({NO_COMPILER})({eval}, {handlers})");
            d.enter(|js| js.eval(&source, "leanium:policy").map(drop));
        }
        for map in &plan.import_maps {
            d.enter(|js| js.set_import_map(map));
        }
        Ok(d)
    }

    /// Runs script under the watchdog, then sends what it asked for.
    fn enter(&mut self, f: impl FnOnce(&mut JsRuntime) -> Result<(), JsError>) {
        self.enter_for(self.opts.scripts.budget, f);
    }

    fn enter_for(&mut self, most: Duration, f: impl FnOnce(&mut JsRuntime) -> Result<(), JsError>) {
        if self.left.is_zero() {
            return;
        }
        // One script that hangs must leave time for the others.
        let limit = self.left.min(most).min(self.opts.scripts.budget / 2);
        let t = Instant::now();
        self.watchdog.arm(t + limit);
        let result = f(&mut self.js);
        if self.watchdog.disarm() {
            self.js.clear_interrupt();
        }
        if let Err(error) = result {
            self.script_failed(&error);
        }
        let spent = t.elapsed();
        self.report.script_time += spent;
        self.left = self.left.saturating_sub(spent);
        self.collect();
    }

    fn script_failed(&mut self, error: &JsError) {
        self.report.out_of_memory |= error.kind == JsErrorKind::OutOfMemory;
        let new = self.services.borrow_mut().count_error(&error.message);
        if new && self.opts.scripts.console {
            eprintln!("leanium: script error: {error}");
        }
    }

    fn submit(&mut self, tag: Tag, job: Job) {
        self.in_flight += 1;
        self.fetcher.submit(tag, job);
    }

    /// Sends the requests that scripts have made.
    fn collect(&mut self) {
        for request in self.js.take_resource_requests() {
            let url = Url::parse(&request.url).ok().filter(|u| allowed(self.page_url, u));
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
                        let node = request.node;
                        let mut wanted = self
                            .js
                            .with_document(|doc| SubresourceRequest::of_element(url, Destination::Module, doc, node));
                        wanted.parser_inserted = false;
                        self.module_requests.insert(request.url.clone(), wanted);
                    }
                    self.js.add_module_script(request.node, &request.url, None)
                };
                self.inserted_modules.push(script);
                continue;
            }
            let Some(url) = url else {
                self.answers.push_back(Answer::Resource(request.node, false));
                continue;
            };
            let sheet = request.kind == lean_js::ResourceKind::Stylesheet;
            let destination = if sheet { Destination::Style } else { Destination::Script };
            let mut wanted = self
                .js
                .with_document(|doc| SubresourceRequest::of_element(url, destination, doc, request.node));
            wanted.parser_inserted = false;
            let mut job = script_job(wanted, self.opts);
            if sheet {
                let known = self.services.borrow().css.get(&request.url).map(Option::is_some);
                if let (Some(loaded), true) = (known, job.request.integrity.is_empty()) {
                    self.answers.push_back(Answer::Resource(request.node, loaded));
                    continue;
                }
                job.request.accept = ACCEPT_CSS;
                job.max_bytes = self.opts.max_stylesheet_bytes;
            }
            self.blocking += 1;
            self.submit(Tag::Inserted(request), job);
        }
        for url in self.js.take_module_requests() {
            match self.early.remove(&url) {
                Some(Some(result)) => self.answers.push_back(Answer::Module(url, result)),
                Some(None) => {
                    self.early.insert(url.clone(), None);
                    self.wanted.push(url);
                }
                None => {
                    match Url::parse(&url).ok().filter(|u| allowed(self.page_url, u)) {
                        Some(target) => {
                            let request = self.module_requests.remove(&url).unwrap_or_else(|| SubresourceRequest {
                                nonce: self.nonce.clone(),
                                parser_inserted: false,
                                ..SubresourceRequest::new(target, Destination::Module)
                            });
                            self.submit(Tag::Module(url), script_job(request, self.opts));
                        }
                        None => {
                            let error = Err("the URL is not allowed".into());
                            self.answers.push_back(Answer::Module(url, error));
                        }
                    }
                }
            }
        }
        let requests = std::mem::take(&mut self.services.borrow_mut().requests);
        for request in requests {
            let id = request.id;
            let Some(url) = Url::parse(&request.url).ok().filter(|u| allowed(self.page_url, u)) else {
                self.answers.push_back(Answer::Fetch(id, Err(NETWORK_ERROR.into())));
                continue;
            };
            self.report.requests += 1;
            // SEAM: `lean_js` does not pass on the `mode` and `credentials`
            // options, so all requests have the defaults of `fetch`.
            let mut wanted = SubresourceRequest::new(url, Destination::Connect);
            wanted.method = request.method;
            wanted.headers = request.headers;
            wanted.body = request.body.map(String::into_bytes).unwrap_or_default();
            let job = script_job(wanted, self.opts);
            self.submit(Tag::Fetch(id), job);
        }
        self.drain_mutations();
    }

    /// Delivers answers until there are none, also those that arise on the way.
    fn deliver(&mut self) {
        while let Some(answer) = self.answers.pop_front() {
            if self.left.is_zero() {
                return;
            }
            self.enter(|js| {
                match answer {
                    Answer::Resource(node, loaded) => js.resource_done(node, loaded),
                    Answer::Module(url, result) => js.complete_module(&url, result),
                    Answer::Fetch(id, result) => js.complete_fetch(id, result),
                }
                Ok(())
            });
        }
    }

    fn drain_mutations(&mut self) -> bool {
        let new = self.js.take_mutations();
        let changed = !new.is_empty();
        self.report.mutations += new.records.len();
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
        if self.in_flight == 0 {
            return false;
        }
        let Some((tag, result)) = self.fetcher.next(wait) else {
            return false;
        };
        self.in_flight -= 1;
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
                match self.early.remove(&url) {
                    Some(_) if !self.wanted.contains(&url) => {
                        self.early.insert(url, Some(result));
                    }
                    _ => {
                        self.wanted.retain(|w| *w != url);
                        self.answers.push_back(Answer::Module(url, result));
                        self.deliver();
                    }
                }
                self.run_ready_modules();
            }
            Tag::Fetch(id) => {
                // The reason is for the developer; to the script, a refusal
                // must look like any other failure.
                let result = result.map_err(|_| NETWORK_ERROR.to_owned()).map(|r| {
                    let r = r.filtered();
                    FetchResponse {
                        status: r.status,
                        url: r.final_url,
                        headers: r.headers,
                        body: r.body,
                    }
                });
                self.answers.push_back(Answer::Fetch(id, result));
                self.deliver();
            }
            Tag::Inserted(request) => {
                self.blocking -= 1;
                let node = request.node;
                let loaded = if request.kind == lean_js::ResourceKind::Stylesheet {
                    let quirks = self
                        .js
                        .with_document(|doc| doc.quirks_mode() == lean_dom::QuirksMode::Quirks);
                    let css = decode_css(&request.url, sheet_response(result, quirks));
                    let loaded = css.is_ok();
                    if let Err(message) = &css {
                        self.resource_error(request.url.clone(), ResourceKind::Stylesheet, message.clone());
                    }
                    self.services.borrow_mut().css.insert(request.url, css.ok());
                    loaded
                } else {
                    self.report.fetched += 1;
                    let result = decode_script(result);
                    self.note_failure(Some(request.url), &result);
                    match result {
                        Ok((text, url)) => {
                            self.report.executed += 1;
                            self.enter(|js| js.run_script(node, &text, &url));
                            true
                        }
                        Err(_) => false,
                    }
                };
                self.answers.push_back(Answer::Resource(node, loaded));
                self.deliver();
            }
        }
        true
    }

    fn resource_error(&mut self, url: String, kind: ResourceKind, message: String) {
        self.errors.push(ResourceError { url, kind, message });
    }

    fn note_failure<T>(&mut self, url: Option<String>, result: &Result<T, String>) {
        if let (Some(url), Err(message)) = (url, result) {
            self.resource_error(url, ResourceKind::Script, message.clone());
        }
    }

    /// Runs a script of the page whose source is here.
    fn run(&mut self, i: usize) {
        let node = self.scripts[i].node;
        let external = self.scripts[i].request.is_some();
        let (loaded, source) = match std::mem::replace(&mut self.scripts[i].source, Source::Done) {
            Source::Ready(Ok(source)) => (true, Some(source)),
            Source::Ready(Err(_)) => (false, None),
            Source::Module(script) => {
                self.report.executed += 1;
                self.enter(|js| js.run_module(&script));
                (true, None)
            }
            Source::Waiting | Source::Done => return,
        };
        if let Some((text, mut url)) = source {
            if url.is_empty() {
                url = self.page_url.to_string();
            }
            self.report.executed += 1;
            self.enter(|js| js.run_script(node, &text, &url));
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
        waiting.retain(|script| {
            if !self.js.is_module_ready(script) {
                return true;
            }
            self.report.executed += 1;
            self.enter(|js| js.run_module(script));
            self.answers.push_back(Answer::Resource(script.node, true));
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
        let mut course = self.begin_document();
        while self.step_document(&mut course, Duration::from_millis(20)) != Step::Done {}
    }

    /// Prepares running the scripts of the document one by one with
    /// [`step_document`](Self::step_document).
    fn begin_document(&mut self) -> Course {
        let started = Instant::now();
        for i in 0..self.scripts.len() {
            let script = &mut self.scripts[i];
            self.js.mark_script_started(script.node);
            if script.module {
                let inline = match &script.source {
                    Source::Ready(Ok((text, _))) => Some(text.clone()),
                    Source::Ready(Err(_)) => continue,
                    _ => None,
                };
                let url = script.request.as_ref().map_or(self.page_url, |r| &r.url).to_string();
                let module = self.js.add_module_script(script.node, &url, inline.as_deref());
                script.source = Source::Module(module);
            }
        }
        // An `async` script can be here before the first script runs, but the
        // parser would have run the ones in front of it by then. Until those
        // are done it counts as one in order, so that nobody starts it.
        let held: VecDeque<usize> =
            (0..self.scripts.len()).filter(|i| self.scripts[*i].when == When::Async).collect();
        for i in &held {
            self.scripts[*i].when = When::InOrder;
        }
        self.collect();
        self.deliver();
        Course { started, held, phase: When::InOrder, at: 0 }
    }

    /// Runs the next script of the document, or waits for it for `wait`.
    fn step_document(&mut self, course: &mut Course, wait: Duration) -> Step {
        loop {
            let i = course.at;
            if i >= self.scripts.len() {
                if course.phase == When::InOrder {
                    (course.phase, course.at) = (When::Deferred, 0);
                    continue;
                }
                self.run_ready_modules();
                self.enter(|js| {
                    js.fire_dom_content_loaded();
                    Ok(())
                });
                return Step::Done;
            }
            if course.held.front() == Some(&i) {
                course.held.pop_front();
                course.at += 1;
                self.scripts[i].when = When::Async;
                if self.is_ready(i) {
                    self.run(i);
                    return Step::Ran;
                }
                continue;
            }
            if self.scripts[i].when != course.phase {
                course.at += 1;
                continue;
            }
            // Waiting here is waiting for the page itself, so it is not
            // charged to the budget, only to the load as a whole.
            let hopeful = self.in_flight > 0 && !self.left.is_zero() && !self.overall_deadline_passed(course.started);
            if !self.is_ready(i) && hopeful {
                return if self.receive(wait) { Step::Ran } else { Step::Waiting };
            }
            while self.receive(Duration::ZERO) {}
            self.run_ready_modules();
            course.at += 1;
            self.run(i);
            return Step::Ran;
        }
    }

    /// The whole life of the page.
    fn page(&mut self) {
        self.run_document();

        // `load` waits for async scripts and for what scripts inserted.
        while self.pending_before_load() && !self.left.is_zero() {
            self.turn();
        }
        self.enter(|js| {
            js.fire_load();
            Ok(())
        });

        let mut frames = 0;
        let mut last_change = Instant::now();
        loop {
            if self.left.is_zero() {
                self.report.timed_out = true;
                break;
            }
            let before = self.report.mutations;
            let mut idle = self.turn();
            if self.js.wants_animation_frame() && frames < MAX_FRAMES {
                frames += 1;
                self.wait(FRAME);
                self.enter(|js| {
                    js.run_animation_frame();
                    Ok(())
                });
                idle = false;
            }
            if self.report.mutations != before {
                last_change = Instant::now();
            } else if (idle && self.in_flight == 0) || last_change.elapsed() >= QUIET && self.in_flight == 0 {
                break;
            }
        }
    }

    fn pending_before_load(&self) -> bool {
        let waiting = |s: &Script| s.when == When::Async && !matches!(s.source, Source::Done);
        self.in_flight > 0
            && (self.blocking > 0 || !self.inserted_modules.is_empty() || self.scripts.iter().any(waiting))
    }

    /// Sleeps, or handles a result that comes in; charged to the budget.
    fn wait(&mut self, time: Duration) {
        let time = time.min(self.left);
        let t = Instant::now();
        if self.in_flight > 0 {
            let before = self.report.script_time;
            self.receive(time);
            // Script time inside is already charged.
            let script = self.report.script_time - before;
            self.left = self.left.saturating_sub(t.elapsed().saturating_sub(script));
        } else {
            std::thread::sleep(time);
            self.left = self.left.saturating_sub(time);
        }
    }

    /// One round of the event loop. Returns whether nothing is left to do
    /// that is worth waiting for.
    fn turn(&mut self) -> bool {
        self.deliver();
        while self.receive(Duration::ZERO) {}
        let mut state = IdleState::Idle;
        let slice = Duration::from_millis(100);
        // The slice ends between tasks; a single task may take longer.
        self.enter(|js| {
            state = js.run_until_idle(slice);
            Ok(())
        });
        self.run_ready_modules();
        match state {
            IdleState::DeadlineReached => false,
            IdleState::WaitingForTimer { due_in_ms } if due_in_ms <= TIMER_CAP_MS => {
                self.wait(Duration::from_secs_f64(due_in_ms / 1000.0).max(Duration::from_micros(200)));
                false
            }
            IdleState::Idle | IdleState::WaitingForTimer { .. } => {
                let waiting = self.in_flight;
                if waiting > 0 {
                    self.wait(Duration::from_millis(50));
                }
                // What came in may have queued tasks.
                self.in_flight == waiting
            }
        }
    }

    fn finish(mut self, max_depth: usize) -> Result<ScriptOutcome, Box<(String, Document)>> {
        self.watchdog.arm(Instant::now() + Duration::from_millis(200));
        self.js.hide_unslotted();
        self.watchdog.disarm();
        self.drain_mutations();
        let memory = self.js.memory_usage();
        let mut report = self.report;
        report.heap_used = memory.heap_used;
        report.heap_total = memory.heap_total;
        drop(self.watchdog);
        // The host inside holds the other reference to the services.
        let mut document = self.js.into_document();
        if max_depth > 0 {
            let root = document.root();
            document.limit_depth(root, max_depth);
        }
        let services = match Rc::try_unwrap(self.services) {
            Ok(cell) => cell.into_inner(),
            Err(_) => return Err(Box::new(("the script host is still in use".into(), document))),
        };
        report.exceptions = services.exceptions;
        report.layouts = services.layouts;
        report.layout_time = services.layout_time;
        report.errors = services.messages.into_iter().collect();
        report.errors.sort_by(|x, y| y.1.cmp(&x.1).then_with(|| x.0.cmp(&y.0)));
        Ok(ScriptOutcome {
            document,
            sheets: services.sheets,
            signature: Some(services.signature),
            css: services.css,
            report,
            mutations: self.mutations,
        })
    }
}
