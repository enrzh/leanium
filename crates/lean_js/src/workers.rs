//! Dedicated workers: a runtime of their own on a thread of their own.
//!
//! The thread starts once the script has arrived. A worker reaches the outside
//! only through the page: it reports what it wants ([`Report`]), the page's
//! runtime asks the host on its own thread, and the answer comes back as an
//! [`Order`]. So the host never hears from another thread, and its rules for
//! requests of the page hold for those of its workers too.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lean_dom::Document;

use crate::error::{JsError, JsErrorKind};
use crate::event_loop::{self, Activity, IdleState};
use crate::ffi;
use crate::host::{
    ContentCheck, ContentKind, FetchCredentials, FetchOptions, FetchRequest, FetchResponse, JsHost,
    LogLevel, ResponseInfo,
};
use crate::messages::{self, BroadcastGroup, Endpoint, Event, Mail, Mailbox};
use crate::runtime::{JsConfig, JsRuntime, MemoryPressure};
use crate::state::Shared;

/// What a worker needs a script for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerScriptKind {
    /// The script the worker consists of, `new Worker(url)`.
    Classic,
    /// The module the worker consists of, `new Worker(url, { type: 'module' })`.
    Module,
    /// `importScripts(url)`. The worker stands still until it is there.
    Import,
    /// A module that a module of the worker imports.
    ModuleImport,
}

/// A script that a worker needs, see [`JsHost::worker_script`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerRequest {
    /// Identifies the request in
    /// [`JsRuntime::complete_worker_script`](crate::JsRuntime::complete_worker_script).
    pub id: u32,
    /// The worker, as in [`WorkerHandle::id`].
    pub worker: u32,
    /// What it is for.
    pub kind: WorkerScriptKind,
    /// The absolute URL. That of [`Classic`](WorkerScriptKind::Classic) and
    /// [`Module`](WorkerScriptKind::Module) has the page's origin or is a
    /// `blob:` or `data:` URL.
    pub url: String,
    /// Whose request it is: the URL of the page or of the worker.
    pub referrer: String,
    /// Whether cookies are sent; matters for modules only.
    pub credentials: FetchCredentials,
    /// Whether the runtime has the source already, because it is a blob of the
    /// page. The host is only asked whether the content policy allows it, and
    /// must not answer the request.
    pub known: bool,
}

/// The answer to a [`WorkerRequest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerSource {
    /// The URL after redirects.
    pub url: String,
    /// The text.
    pub source: String,
    /// Whether the content policy that came with the worker's script allows
    /// `eval` and WebAssembly. Only looked at for the script a worker starts
    /// with. One made from a blob goes by the policy of the page.
    pub allow_eval: bool,
}

/// What a worker tells the page.
pub(crate) enum Report {
    Log(LogLevel, String),
    /// Nobody in the worker dealt with it.
    Error(JsError),
    /// Its script did not arrive.
    Failed(String),
    Fetch(Box<(FetchRequest, FetchOptions)>),
    Need {
        kind: WorkerScriptKind,
        url: String,
    },
    /// The last thing it says.
    Ended,
}

/// What the page tells a worker.
pub(crate) enum Order {
    Imported {
        url: String,
        result: Result<WorkerSource, String>,
    },
    Module {
        url: String,
        result: Result<WorkerSource, String>,
    },
    Fetched(Box<(u32, Result<FetchResponse, String>, Option<ResponseInfo>)>),
}

// ----- handles -----

/// The part of a worker that both threads see.
struct Common {
    id: u32,
    url: String,
    mail: Arc<Mailbox>,
    isolate: Mutex<Option<v8::IsolateHandle>>,
    /// Since when it runs script, in ms after [`epoch`] plus 1; 0 if it does
    /// not.
    busy_since: AtomicU64,
    heap: AtomicUsize,
}

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// A worker, for watching it. May be used on any thread, for example that of a
/// watchdog that also stops pages which take too long.
#[derive(Clone)]
pub struct WorkerHandle(Arc<Common>);

impl WorkerHandle {
    /// Its number within the page.
    pub fn id(&self) -> u32 {
        self.0.id
    }

    /// The URL it was made with.
    pub fn url(&self) -> &str {
        &self.0.url
    }

    /// How long it has been running without a break; `None` if it waits.
    pub fn busy_for(&self) -> Option<Duration> {
        let since = self.0.busy_since.load(Ordering::Relaxed).checked_sub(1)?;
        Some(
            epoch()
                .elapsed()
                .saturating_sub(Duration::from_millis(since)),
        )
    }

    /// Bytes V8 had reserved for its heap when it last came to rest.
    pub fn heap(&self) -> usize {
        self.0.heap.load(Ordering::Relaxed)
    }

    /// Ends it, also in the middle of a script. The page hears of an error.
    pub fn terminate(&self) {
        // In this order: the worker shows its isolate first and then looks
        // whether it should stop.
        self.0.mail.stop();
        let isolate = self
            .0
            .isolate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(isolate) = &*isolate {
            isolate.terminate_execution();
        }
    }

    fn busy(&self, on: bool) {
        let since = if on {
            epoch().elapsed().as_millis() as u64 + 1
        } else {
            0
        };
        self.0.busy_since.store(since, Ordering::Relaxed);
    }
}

impl std::fmt::Debug for WorkerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerHandle")
            .field("id", &self.0.id)
            .field("url", &self.0.url)
            .finish_non_exhaustive()
    }
}

// ----- the side of the page -----

struct Worker {
    handle: WorkerHandle,
    module: bool,
    name: String,
    credentials: FetchCredentials,
    /// The inner end of its implicit port, until it starts.
    port: Option<Endpoint>,
    thread: Option<JoinHandle<()>>,
}

/// Whom the answer to a request is for.
struct Asked {
    worker: u32,
    kind: WorkerScriptKind,
    /// The URL as the worker knows it.
    url: String,
}

/// The workers of a page.
pub(crate) struct Workers {
    running: HashMap<u32, Worker>,
    /// Threads of workers that were told to end.
    leaving: Vec<JoinHandle<()>>,
    requests: HashMap<u32, Asked>,
    /// Requests of workers in flight: the page's number -> worker and its own.
    fetches: HashMap<u32, (u32, u32)>,
    last: u32,
    last_request: u32,
    /// What workers are made with.
    config: JsConfig,
}

impl Workers {
    pub fn new(config: &JsConfig) -> Workers {
        Workers {
            running: HashMap::new(),
            leaving: Vec::new(),
            requests: HashMap::new(),
            fetches: HashMap::new(),
            last: 0,
            last_request: 0,
            config: config.clone(),
        }
    }

    pub fn handles(&self) -> Vec<WorkerHandle> {
        self.running.values().map(|w| w.handle.clone()).collect()
    }

    /// Those that do something or are about to.
    pub fn busy(&self) -> usize {
        let busy = |w: &&Worker| {
            w.thread.is_none() || w.handle.busy_for().is_some() || w.handle.0.mail.has_mail()
        };
        self.running.values().filter(busy).count()
    }

    /// How many requests of theirs are in flight.
    pub fn fetches(&self) -> usize {
        self.fetches.len()
    }

    fn ask(&mut self, worker: u32, kind: WorkerScriptKind, url: &str) -> u32 {
        self.last_request = self.last_request.wrapping_add(1);
        let asked = Asked {
            worker,
            kind,
            url: url.to_owned(),
        };
        self.requests.insert(self.last_request, asked);
        self.last_request
    }

    /// Ends a worker without waiting for its thread.
    fn end(&mut self, id: u32) {
        if let Some(mut worker) = self.running.remove(&id) {
            worker.handle.terminate();
            self.leaving.extend(worker.thread.take());
        }
        self.requests.retain(|_, asked| asked.worker != id);
        self.fetches.retain(|_, (worker, _)| *worker != id);
        self.leaving.retain(|thread| !thread.is_finished());
    }

    pub fn end_all(&mut self) {
        let ids: Vec<u32> = self.running.keys().copied().collect();
        ids.into_iter().for_each(|id| self.end(id));
    }

    /// Waits for the threads, which end at once unless V8 is in the middle of
    /// something it does not interrupt. A thread that takes longer than
    /// `patience` is left alone; it can do no harm and ends by itself.
    pub fn join(&mut self, patience: Duration) {
        let end = Instant::now() + patience;
        for thread in std::mem::take(&mut self.leaving) {
            let mut nap = Duration::from_micros(50);
            while !thread.is_finished() && Instant::now() < end {
                std::thread::sleep(nap);
                nap = (nap * 2).min(Duration::from_millis(5));
            }
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }

    fn send(&self, worker: u32, order: Order) {
        if let Some(worker) = self.running.get(&worker) {
            worker.handle.0.mail.push(Mail::Order(order));
        }
    }

    pub fn set_activity(&self, activity: Activity) {
        for worker in self.running.values() {
            worker.handle.0.mail.set_activity(activity);
        }
    }

    pub fn low_memory(&self, pressure: MemoryPressure) {
        for worker in self.running.values() {
            worker.handle.0.mail.set_pressure(pressure);
        }
    }
}

/// `new Worker()`: a number for the worker and one for its port, or why there
/// is none. `source` is given if the URL is that of a blob.
pub(crate) fn create(
    shared: &Shared,
    url: &str,
    module: bool,
    name: String,
    credentials: FetchCredentials,
    source: Option<String>,
) -> Result<(u32, u32), String> {
    let kind = if module {
        WorkerScriptKind::Module
    } else {
        WorkerScriptKind::Classic
    };
    let (id, request) = {
        let workers = &mut *shared.workers.borrow_mut();
        workers.leaving.retain(|thread| !thread.is_finished());
        let most = shared.limits.workers;
        if workers.running.len() + workers.leaving.len() >= most {
            // Those that were told to end are gone in a moment.
            workers.join(Duration::from_millis(100));
        }
        if workers.running.len() + workers.leaving.len() >= most {
            return Err("the page has too many workers".to_owned());
        }
        workers.last += 1;
        let id = workers.last;
        (id, workers.ask(id, kind, url))
    };
    let known = source.is_some();
    let answer = {
        let request = WorkerRequest {
            id: request,
            worker: id,
            kind,
            url: url.to_owned(),
            referrer: shared.state.borrow().url.clone(),
            credentials,
            known,
        };
        shared.host.borrow_mut().worker_script(&request)
    };
    if let Err(why) = answer {
        shared.workers.borrow_mut().requests.remove(&request);
        return Err(why);
    }
    shared.mail.set_waker(shared.host.borrow_mut().waker());
    let (outer, inner) = {
        let ports = &mut *shared.ports.borrow_mut();
        let (outer, inner) = Endpoint::pair(&ports.family);
        (ports.adopt(outer), inner)
    };
    let handle = WorkerHandle(Arc::new(Common {
        id,
        url: url.to_owned(),
        mail: Arc::default(),
        isolate: Mutex::new(None),
        busy_since: AtomicU64::new(0),
        heap: AtomicUsize::new(0),
    }));
    handle.0.mail.set_activity(shared.queues.borrow().activity);
    let worker = Worker {
        handle,
        module,
        name,
        credentials,
        port: Some(inner),
        thread: None,
    };
    shared.workers.borrow_mut().running.insert(id, worker);
    if let Some(source) = source {
        let allow_eval = !shared.policed.get()
            || [ContentKind::Eval, ContentKind::Wasm]
                .iter()
                .all(|&kind| crate::policy::allows(shared, kind, ""));
        let source = WorkerSource {
            url: url.to_owned(),
            source,
            allow_eval,
        };
        complete(shared, request, Ok(source));
    }
    Ok((id, outer))
}

/// `terminate()`
pub(crate) fn terminate(shared: &Shared, id: u32) {
    shared.workers.borrow_mut().end(id);
}

/// Takes the answer of the host to a request.
pub(crate) fn complete(shared: &Shared, request: u32, result: Result<WorkerSource, String>) {
    let workers = &mut *shared.workers.borrow_mut();
    let Some(Asked { worker, kind, url }) = workers.requests.remove(&request) else {
        return;
    };
    match kind {
        WorkerScriptKind::Import => workers.send(worker, Order::Imported { url, result }),
        WorkerScriptKind::ModuleImport => workers.send(worker, Order::Module { url, result }),
        WorkerScriptKind::Classic | WorkerScriptKind::Module => {
            let started = result.and_then(|source| {
                let group = shared.ports.borrow().group.clone();
                start(shared, workers, worker, source, group)
            });
            if let Err(why) = started {
                // As a task, like all news of a worker.
                shared.mail.push(Mail::Report(worker, Report::Failed(why)));
            }
        }
    }
}

/// Everything a worker's thread takes along.
struct Luggage {
    handle: WorkerHandle,
    page: Arc<Mailbox>,
    port: Endpoint,
    config: JsConfig,
    name: String,
    module: bool,
    source: WorkerSource,
    group: Option<BroadcastGroup>,
    /// The page's clock, and when it showed that.
    now: f64,
    at: Instant,
    unix_origin: Option<f64>,
    family: Arc<messages::Family>,
}

fn start(
    shared: &Shared,
    workers: &mut Workers,
    id: u32,
    source: WorkerSource,
    group: Option<BroadcastGroup>,
) -> Result<(), String> {
    let mut config = workers.config.clone();
    config.max_old_space = Some(shared.limits.worker_heap);
    config.semi_space = Some(config.semi_space.unwrap_or(1 << 20).min(1 << 20));
    config.max_array_buffers = config.max_array_buffers.min(shared.limits.worker_heap * 2);
    let gone = || "the worker has ended".to_owned();
    let worker = workers.running.get_mut(&id).ok_or_else(gone)?;
    // The host is not borrowed: `worker_script` has returned.
    let unix_origin = shared.host.borrow_mut().unix_time_origin();
    let group = match group {
        Some(group) => group,
        None => {
            let given = shared.host.borrow_mut().broadcast_group();
            let ports = &mut *shared.ports.borrow_mut();
            ports.group.insert(given.unwrap_or_default()).clone()
        }
    };
    let luggage = Luggage {
        handle: worker.handle.clone(),
        page: shared.mail.clone(),
        port: worker.port.take().ok_or_else(gone)?,
        config,
        name: std::mem::take(&mut worker.name),
        module: worker.module,
        source,
        group: Some(group),
        now: shared.now(),
        at: Instant::now(),
        unix_origin,
        family: shared.ports.borrow().family.clone(),
    };
    // V8 measures its limit from where the isolate is made; the rest is for
    // native code below that. Only what is touched takes memory.
    let stack = crate::platform::stack_size() + (3 << 20);
    let thread = std::thread::Builder::new()
        .name("lean_js worker".to_owned())
        .stack_size(stack)
        .spawn(move || run(luggage));
    worker.thread = Some(thread.map_err(|e| format!("no thread for the worker: {e}"))?);
    Ok(())
}

/// Deals with what a worker told the page.
pub(crate) fn on_report(scope: &mut v8::PinScope, id: u32, report: Report) {
    let shared = ffi::shared(scope);
    if !shared.workers.borrow().running.contains_key(&id) {
        return;
    }
    let failed = |scope: &mut v8::PinScope, error: JsError| {
        let args = messages::error_args(scope, &error);
        if !messages::tell(scope, Event::WorkerError, id, &args) {
            shared.host.borrow_mut().uncaught(&error);
        }
    };
    match report {
        Report::Log(level, text) => shared.host.borrow_mut().log(level, &text),
        Report::Error(error) => failed(scope, error),
        Report::Failed(why) => {
            let mut error = JsError::new(JsErrorKind::Exception, why);
            if let Some(worker) = shared.workers.borrow().running.get(&id) {
                error.url.clone_from(&worker.handle.0.url);
            }
            shared.workers.borrow_mut().end(id);
            failed(scope, error);
            messages::tell(scope, Event::WorkerEnded, id, &[]);
        }
        Report::Fetch(what) => {
            let (mut request, options) = *what;
            let own = request.id;
            let too_many = shared.workers.borrow().fetches.len() >= shared.limits.fetches;
            let answer = if too_many {
                Err("too many requests at a time".to_owned())
            } else {
                request.id = shared.queues.borrow_mut().reserve_fetch_id();
                let page_id = request.id;
                let fetches = &mut shared.workers.borrow_mut().fetches;
                fetches.insert(page_id, (id, own));
                let answer = shared.host.borrow_mut().fetch_with(request, options);
                answer.inspect_err(|_| {
                    fetches.remove(&page_id);
                })
            };
            if let Err(why) = answer {
                let order = Order::Fetched(Box::new((own, Err(why), None)));
                shared.workers.borrow().send(id, order);
            }
        }
        Report::Need { kind, url } => {
            let request = {
                let workers = &mut *shared.workers.borrow_mut();
                let Some(worker) = workers.running.get(&id) else {
                    return;
                };
                let (referrer, credentials) = (worker.handle.0.url.clone(), worker.credentials);
                WorkerRequest {
                    id: workers.ask(id, kind, &url),
                    worker: id,
                    kind,
                    url,
                    referrer,
                    credentials,
                    known: false,
                }
            };
            let answer = shared.host.borrow_mut().worker_script(&request);
            if let Err(why) = answer {
                complete(shared, request.id, Err(why));
            }
        }
        Report::Ended => {
            let stopped = {
                let workers = &mut *shared.workers.borrow_mut();
                let stopped = workers
                    .running
                    .get(&id)
                    .is_some_and(|w| w.handle.0.mail.is_stopped());
                workers.end(id);
                stopped
            };
            // Not by the page, or it would no longer be in the list.
            if stopped {
                let why = "the worker was stopped";
                failed(scope, JsError::new(JsErrorKind::Terminated, why));
            }
            messages::tell(scope, Event::WorkerEnded, id, &[]);
        }
    }
}

/// Passes on the answer to a request that a worker made. Gives it back if the
/// request was not one of those.
pub(crate) fn on_fetched(
    shared: &Shared,
    id: u32,
    result: Result<FetchResponse, String>,
) -> Option<Result<FetchResponse, String>> {
    let Some((worker, own)) = shared.workers.borrow_mut().fetches.remove(&id) else {
        return Some(result);
    };
    let info = shared.host.borrow_mut().response_info(id);
    let order = Order::Fetched(Box::new((own, result, info)));
    shared.workers.borrow().send(worker, order);
    None
}

// ----- the side of the worker -----

/// A worker that had nothing to do for so long gives memory back.
const TIDY_AFTER: Duration = Duration::from_secs(2);

/// What a runtime knows about the worker it is.
pub(crate) struct Inside {
    handle: WorkerHandle,
    page: Arc<Mailbox>,
    pub name: String,
    pub module: bool,
    /// Set by `close()`.
    pub closing: Cell<bool>,
    /// Its end of the implicit port.
    port: RefCell<Option<Endpoint>>,
    pub port_id: Cell<u32>,
}

impl Inside {
    fn report(&self, report: Report) {
        self.page.push(Mail::Report(self.handle.id(), report));
    }
}

/// The host of a worker's runtime: hands everything to the page.
struct WorkerHost {
    inside: Rc<Inside>,
    mail: Arc<Mailbox>,
    url: String,
    allow_eval: bool,
    now: f64,
    at: Instant,
    unix_origin: Option<f64>,
    group: Option<BroadcastGroup>,
}

impl JsHost for WorkerHost {
    fn fetch_with(
        &mut self,
        request: FetchRequest,
        mut options: FetchOptions,
    ) -> Result<(), String> {
        // A blob is no referrer; that of its page is the default.
        if self.url.starts_with("http") {
            options.referrer.get_or_insert_with(|| self.url.clone());
        }
        self.inside
            .report(Report::Fetch(Box::new((request, options))));
        Ok(())
    }
    fn has_content_policy(&mut self) -> bool {
        !self.allow_eval
    }
    fn allows(&mut self, check: &ContentCheck) -> bool {
        // Modules are asked for as scripts of a worker.
        self.allow_eval || !matches!(check.kind, ContentKind::Eval | ContentKind::Wasm)
    }
    fn mutes_errors(&mut self, url: &str) -> bool {
        let origin = |url: &str| url::Url::parse(url).ok().map(|u| u.origin());
        origin(url) != origin(&self.url)
    }
    fn log(&mut self, level: LogLevel, message: &str) {
        // A worker must not fill the memory of a page that has no time to
        // look: what does not fit is lost.
        if self.inside.page.len() < 10_000 {
            let most = message.len().min(1 << 16);
            let cut = (0..=most).rev().find(|&i| message.is_char_boundary(i));
            let text = message[..cut.unwrap_or(0)].to_owned();
            self.inside.report(Report::Log(level, text));
        }
    }
    fn uncaught(&mut self, error: &JsError) {
        if error.kind == JsErrorKind::Terminated {
            return;
        }
        if self.inside.page.len() < 10_000 {
            self.inside.report(Report::Error(error.clone()));
        }
        if error.kind == JsErrorKind::OutOfMemory {
            self.mail.stop();
        }
    }
    fn broadcast_group(&mut self) -> Option<BroadcastGroup> {
        self.group.clone()
    }
    fn now(&mut self) -> f64 {
        self.now + self.at.elapsed().as_secs_f64() * 1e3
    }
    fn unix_time_origin(&mut self) -> Option<f64> {
        self.unix_origin
    }
}

/// The thread of a worker.
fn run(luggage: Luggage) {
    let (page, id) = (luggage.page.clone(), luggage.handle.id());
    if let Err(error) = live(luggage) {
        page.push(Mail::Report(id, Report::Error(error)));
    }
    page.push(Mail::Report(id, Report::Ended));
}

fn live(luggage: Luggage) -> Result<(), JsError> {
    let handle = luggage.handle;
    let mail = handle.0.mail.clone();
    if mail.is_stopped() {
        return Ok(());
    }
    handle.busy(true);
    let inside = Rc::new(Inside {
        handle: handle.clone(),
        page: luggage.page,
        name: luggage.name,
        module: luggage.module,
        closing: Cell::new(false),
        port: RefCell::new(Some(luggage.port)),
        port_id: Cell::new(0),
    });
    let WorkerSource {
        url,
        source,
        allow_eval,
    } = luggage.source;
    let host = WorkerHost {
        inside: inside.clone(),
        mail: mail.clone(),
        url: url.clone(),
        allow_eval,
        now: luggage.now,
        at: luggage.at,
        unix_origin: luggage.unix_origin,
        group: luggage.group,
    };
    let mut js = JsRuntime::for_worker(
        luggage.config,
        Box::new(host),
        &url,
        inside.clone(),
        mail.clone(),
        luggage.family,
    )?;
    *handle
        .0
        .isolate
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(js.isolate_handle());
    let ended = || mail.is_stopped() || inside.closing.get();
    if ended() {
        return Ok(());
    }

    let root = js.with_document(Document::root);
    let mut module = None;
    if inside.module {
        module = Some(js.add_module_script(root, &url, Some(&source)));
    } else {
        if let Err(error) = js.run_script(root, &source, &url) {
            js.report_uncaught(&error);
        }
        js.start_port(inside.port_id.get());
    }
    drop(source);

    let mut frozen = false;
    // Whether it has cleaned up since it last did something.
    let mut tidy = false;
    while !ended() {
        for url in js.take_module_requests() {
            let kind = WorkerScriptKind::ModuleImport;
            inside.report(Report::Need { kind, url });
        }
        if let Some(script) = module.take_if(|script| js.is_module_ready(script)) {
            if let Err(error) = js.run_module(&script) {
                js.report_uncaught(&error);
            }
            js.start_port(inside.port_id.get());
            continue;
        }
        let (activity, pressure) = mail.take_notes();
        if let Some(activity) = activity {
            frozen = activity == Activity::Frozen;
            js.set_activity(activity);
        }
        if let Some(pressure) = pressure {
            js.low_memory(pressure);
        }
        let time = match js.run_until_idle(Duration::from_millis(50)) {
            IdleState::DeadlineReached => continue,
            IdleState::WaitingForTimer { due_in_ms } => {
                Some(Duration::from_secs_f64((due_in_ms / 1e3).clamp(0.0, 1e6)))
            }
            IdleState::Idle => None,
        };
        // What came may have led to more, or be the last of the first module.
        if js.has_module_requests() || module.as_ref().is_some_and(|m| js.is_module_ready(m)) {
            continue;
        }
        handle
            .0
            .heap
            .store(js.memory_usage().heap_total, Ordering::Relaxed);
        handle.busy(false);
        let rest = if tidy { time } else { Some(TIDY_AFTER) };
        mail.wait(!frozen, time.min(rest).or(rest));
        handle.busy(true);
        if mail.has_mail() || time.is_some_and(|time| time <= TIDY_AFTER) {
            tidy = false;
        } else if !tidy {
            tidy = true;
            js.low_memory(MemoryPressure::Critical);
        }
    }
    // Nobody may use it any more once the isolate is gone.
    *handle
        .0
        .isolate
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = None;
    Ok(())
}

/// Gives the implicit port a number, for the prelude.
pub(crate) fn unpack_port(shared: &Shared) {
    if let Some(inside) = &shared.inside {
        if let Some(port) = inside.port.borrow_mut().take() {
            inside.port_id.set(shared.ports.borrow_mut().adopt(port));
        }
    }
}

/// `importScripts()`, one of them: fetches and runs it. Leaves an exception
/// pending if that fails.
pub(crate) fn import_script(scope: &mut v8::PinScope, url: &str, known: Option<String>) {
    let shared = ffi::shared(scope);
    let Some(inside) = &shared.inside else { return };
    let answer = match known {
        Some(source) => Some(Ok(WorkerSource {
            url: url.to_owned(),
            source,
            allow_eval: true,
        })),
        None => {
            inside.report(Report::Need {
                kind: WorkerScriptKind::Import,
                url: url.to_owned(),
            });
            inside.handle.busy(false);
            let answer = shared.mail.wait_for(|mail| match mail {
                Mail::Order(Order::Imported { url: got, result }) if got == url => {
                    Some(std::mem::replace(result, Err(String::new())))
                }
                _ => None,
            });
            inside.handle.busy(true);
            answer
        }
    };
    match answer {
        // Told to end: V8 stops the script by itself.
        None => {}
        Some(Err(why)) => {
            let message = format!("the script at '{url}' failed to load: {why}");
            crate::bindings::throw_dom(scope, "NetworkError", &message);
        }
        Some(Ok(source)) => {
            let muted = shared.host.borrow_mut().mutes_errors(&source.url);
            let script = crate::runtime::compile_with(
                scope,
                &source.source,
                &source.url,
                muted,
                &Default::default(),
            );
            if let Some(script) = script {
                script.run(scope);
            }
        }
    }
}

/// Deals with what the page told this worker.
pub(crate) fn on_order(scope: &mut v8::PinScope, order: Order) {
    match order {
        // Nobody waits for it any more.
        Order::Imported { .. } => {}
        Order::Module { url, result } => {
            let result = result.map(|s| (s.url, s.source));
            crate::modules::complete(scope, &url, result);
            event_loop::checkpoint(scope);
        }
        Order::Fetched(answer) => {
            let (id, result, info) = *answer;
            crate::runtime::finish_fetch(scope, id, result, info);
        }
    }
}
