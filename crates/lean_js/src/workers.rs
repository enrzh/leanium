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

use lean_dom::{Document, NodeId};

use crate::canvas::{CanvasCommand, CanvasFont, CanvasId, CanvasTextMetrics};
use crate::codecache::{self, CodeCache, CodeCacheKey};
use crate::error::{JsError, JsErrorKind};
use crate::event_loop::{self, Activity, IdleState};
use crate::ffi;
use crate::host::{
    ContentCheck, ContentKind, FetchCredentials, FetchMode, FetchOptions, FetchRequest,
    FetchResponse, FetchWorker, JsHost, LogLevel, ResponseInfo, ResponseKind, TrustedTypes,
};
use crate::media::{BlobData, BlobMaker, MediaId, MediaSupport, SourceAnswer, SourceOrder};
use crate::messages::{self, BroadcastGroup, Endpoint, Event, Mail, Mailbox};
use crate::modules::{ModuleRequest, ModuleSource, ModuleType};
use crate::runtime::{JsConfig, JsRuntime, MemoryPressure};
use crate::sockets::{self, SocketEvent, SocketMessage, SocketOrder, SocketRequest, Ticket};
use crate::state::Shared;
use crate::streams::Piece;
use crate::webgl::{GlAnswer, GlAttributes, GlData};
use crate::worker_canvas::{Canvases, WorkerCanvases};

#[path = "service.rs"]
pub(crate) mod service;

/// What a worker needs a script for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerScriptKind {
    /// The script the worker consists of, `new Worker(url)`.
    Classic,
    /// The module the worker consists of, `new Worker(url, { type: 'module' })`.
    Module,
    /// AudioWorklet module graph fetched with CORS.
    AudioWorklet,
    /// `importScripts(url)`. The worker stands still until it is there.
    Import,
    /// A module that a module of the worker imports.
    ModuleImport,
    /// The same of the type `json`: `connect-src` decides about it.
    JsonImport,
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
    /// The `Content-Type`. Looked at for
    /// [`JsonImport`](WorkerScriptKind::JsonImport) only; for scripts the host
    /// has to look.
    pub mime: String,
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
    /// A request it does not want answered any more.
    Abort(u32),
    Need {
        mode: Option<FetchCredentials>,
        kind: WorkerScriptKind,
        url: String,
    },
    /// A code cache for the host to keep.
    Cache(CodeCacheKey, Vec<u8>),
    /// A `blob:` URL the worker has made, with type and content, or taken back.
    Blob(String, Option<(String, Vec<u8>)>),
    /// Something about a WebSocket.
    Socket(SocketOrder),
    /// The sink and the start of a text that is no trusted type.
    Untrusted(String, String),
    /// Whether a policy with this name may be made, if there is one or not.
    /// The worker waits for [`Order::Policy`].
    Policy(String, bool),
    /// Synchronous MSE calls. Only one request per worker can be outstanding.
    Source(MediaId, SourceOrder),
    Supports(String, bool),
    /// From a service worker.
    Service(service::ServiceNote),
    /// The last thing it says.
    Ended,
}

/// What the host said about the code cache of a script, sent along with it.
type Cached = Option<(CodeCacheKey, CodeCache)>;

/// The worker's number of a request, the answer, how it came about, and whether
/// the body follows.
type Fetched = (
    u32,
    Result<FetchResponse, String>,
    Option<ResponseInfo>,
    bool,
);

/// What the page tells a worker.
pub(crate) enum Order {
    Imported {
        url: String,
        result: Result<WorkerSource, String>,
        cache: Cached,
    },
    Module {
        module: ModuleRequest,
        result: Result<WorkerSource, String>,
        cache: Cached,
    },
    Fetched(Box<Fetched>),
    /// The answer to [`Report::Policy`].
    Policy(bool),
    Source(SourceAnswer),
    /// More of an answer, by the worker's number.
    Piece(u32, Piece, Option<Ticket>),
    /// What happened to a WebSocket, by the worker's number.
    Socket(u32, SocketEvent, Option<Ticket>),
    /// To a service worker.
    Service(service::ServiceNote),
}

// ----- handles -----

/// The part of a worker that both threads see.
struct Common {
    cluster: Option<String>,
    // A dedicated worker cannot be secure if its creator was insecure.
    secure_creator: bool,
    worklet_rate: Option<f64>,
    id: u32,
    url: String,
    mail: Arc<Mailbox>,
    isolate: Mutex<Option<v8::IsolateHandle>>,
    /// Since when it runs script, in ms after [`epoch`] plus 1; 0 if it does
    /// not.
    busy_since: AtomicU64,
    /// When its next timer is due while it waits for that, like `busy_since`.
    timer_at: AtomicU64,
    heap: AtomicUsize,
    cache_hits: AtomicUsize,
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
    pub(crate) fn worklet_mail(&self) -> Option<std::sync::Weak<Mailbox>> {
        self.0.worklet_rate.map(|_| Arc::downgrade(&self.0.mail))
    }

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

    /// How many of its scripts were compiled from a code cache.
    pub fn code_cache_hits(&self) -> usize {
        self.0.cache_hits.load(Ordering::Relaxed)
    }

    /// Whether it waits for a timer that is due within a time.
    pub fn has_timer(&self, within: Duration) -> bool {
        let at = self.0.timer_at.load(Ordering::Relaxed);
        at != 0 && Duration::from_millis(at - 1) <= epoch().elapsed().saturating_add(within)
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

    /// Says when the next timer is due, before it waits.
    fn waits_for(&self, timer: Option<Duration>) {
        let at = timer.map_or(0, |time| (epoch().elapsed() + time).as_millis() as u64 + 1);
        self.0.timer_at.store(at, Ordering::Relaxed);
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
    /// Known once its script is there.
    who: Option<FetchWorker>,
}

/// Whom the answer to a request is for.
struct Asked {
    worker: u32,
    kind: WorkerScriptKind,
    /// The URL as the worker knows it.
    url: String,
}

/// A request of a worker that the host works on.
struct Passed {
    worker: u32,
    /// The worker's number for it.
    own: u32,
    /// Set if the worker's origin is opaque and the host does not know that.
    guarded: Option<FetchMode>,
    /// Set once the body is arriving: how many bytes wait in the worker.
    stream: Option<Arc<AtomicUsize>>,
}

/// The workers of a page.
pub(crate) struct Workers {
    running: HashMap<u32, Worker>,
    /// Threads of workers that were told to end.
    leaving: Vec<JoinHandle<()>>,
    requests: HashMap<u32, Asked>,
    /// Requests of workers in flight, by the page's number.
    fetches: HashMap<u32, Passed>,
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

    /// Those that rest until a timer that is due within a time.
    pub fn timers(&self, within: Duration) -> usize {
        let waiting = |w: &&Worker| w.handle.busy_for().is_none() && w.handle.has_timer(within);
        self.running.values().filter(waiting).count()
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
        self.fetches.retain(|_, passed| passed.worker != id);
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

    pub fn send(&self, worker: u32, order: Order) {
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
    worklet_rate: Option<f64>,
    secure_creator: bool,
) -> Result<(u32, u32), String> {
    let kind = if worklet_rate.is_some() {
        WorkerScriptKind::AudioWorklet
    } else if module {
        WorkerScriptKind::Module
    } else {
        WorkerScriptKind::Classic
    };
    // The prelude checks this too, but script can change what that relies on.
    if worklet_rate.is_none() && source.is_none() && !url.starts_with("data:") {
        let origin = url::Url::parse(url).map(|url| url.origin().ascii_serialization());
        let allowed = origin.is_ok_and(|to| to != "null" && to == shared.origin().text());
        if !allowed {
            return Err("the script has another origin".to_owned());
        }
    }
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
    shared.share_databases();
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
    crate::frames::set_waker(shared);
    let (outer, inner) = {
        let ports = &mut *shared.ports.borrow_mut();
        let (outer, inner) = Endpoint::pair(&ports.family);
        let Some(port) = ports.adopt(outer) else {
            shared.workers.borrow_mut().requests.remove(&request);
            return Err("too many ports".into());
        };
        (port, inner)
    };
    let handle = WorkerHandle(Arc::new(Common {
        cluster: Some(messages::cluster(shared)),
        secure_creator,
        worklet_rate,
        id,
        url: url.to_owned(),
        mail: Arc::default(),
        isolate: Mutex::new(None),
        busy_since: AtomicU64::new(0),
        timer_at: AtomicU64::new(0),
        heap: AtomicUsize::new(0),
        cache_hits: AtomicUsize::new(0),
    }));
    handle.0.mail.set_activity(shared.queues.borrow().activity);
    let worker = Worker {
        handle,
        module,
        name,
        credentials,
        port: Some(inner),
        thread: None,
        who: None,
    };
    shared.workers.borrow_mut().running.insert(id, worker);
    if let Some(source) = source {
        let allow_eval = !shared.policed.get()
            || [ContentKind::Eval, ContentKind::Wasm]
                .iter()
                .all(|&kind| crate::policy::allows(shared, kind, ""));
        let source = WorkerSource {
            url: url.to_owned(),
            mime: String::new(),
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
    sockets::worker_ended(shared, id);
}

/// Whether the first script of a worker, which was asked for at `asked`, came
/// from another origin.
fn is_elsewhere(asked: &str, from: &str) -> bool {
    let origin = |url: &str| url::Url::parse(url).ok().map(|url| url.origin());
    let is_web = |url: &str| url.starts_with("http:") || url.starts_with("https:");
    (is_web(asked) || is_web(from)) && origin(asked) != origin(from)
}

/// Takes the answer of the host to a request.
pub(crate) fn complete(shared: &Shared, request: u32, result: Result<WorkerSource, String>) {
    let workers = &mut *shared.workers.borrow_mut();
    let Some(Asked { worker, kind, url }) = workers.requests.remove(&request) else {
        return;
    };
    let module = matches!(
        kind,
        WorkerScriptKind::AudioWorklet | WorkerScriptKind::Module | WorkerScriptKind::ModuleImport
    );
    // The page is asked now: a worker could not wait for the answer.
    let cache = match &result {
        Ok(_) if kind == WorkerScriptKind::JsonImport => None,
        Ok(script) => codecache::ask_for_worker(shared, &script.source, module),
        Err(_) => None,
    };
    match kind {
        WorkerScriptKind::Import => {
            let order = Order::Imported { url, result, cache };
            workers.send(worker, order);
        }
        WorkerScriptKind::ModuleImport | WorkerScriptKind::JsonImport => {
            let kind = match kind {
                WorkerScriptKind::JsonImport => ModuleType::Json,
                _ => ModuleType::JavaScript,
            };
            let module = ModuleRequest { url, kind };
            let order = Order::Module { module, result, cache };
            workers.send(worker, order);
        }
        WorkerScriptKind::Classic | WorkerScriptKind::Module | WorkerScriptKind::AudioWorklet => {
            let started = result.and_then(|source| {
                // It would have the origin of that. The page made it, and has
                // asked for a script of its own.
                if kind != WorkerScriptKind::AudioWorklet && is_elsewhere(&url, &source.url) {
                    return Err("the script came from another origin".to_owned());
                }
                let group = shared.ports.borrow().group.clone();
                start(shared, workers, worker, (source, cache), group)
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
    cache: Cached,
    group: Option<BroadcastGroup>,
    /// The page's clock, and when it showed that.
    now: f64,
    at: Instant,
    unix_origin: Option<f64>,
    family: Arc<messages::Family>,
    trusted: TrustedTypes,
    service: bool,
    shared: bool,
    canvases: Option<WorkerCanvases>,
    feeds: bool,
}

fn start(
    shared: &Shared,
    workers: &mut Workers,
    id: u32,
    (source, cache): (WorkerSource, Cached),
    group: Option<BroadcastGroup>,
) -> Result<(), String> {
    let mut config = workers.config.clone();
    config.max_old_space = Some(shared.limits.worker_heap);
    config.semi_space = Some(config.semi_space.unwrap_or(1 << 20).min(1 << 20));
    config.max_array_buffers = config.max_array_buffers.min(shared.limits.worker_heap * 2);
    // They are not counted with those of the page.
    config.limits.canvas_total_pixels /= 4;
    config.limits.canvases /= 4;
    let gone = || "the worker has ended".to_owned();
    let worker = workers.running.get_mut(&id).ok_or_else(gone)?;
    // The host is not borrowed: `worker_script` has returned.
    let unix_origin = shared.host.borrow_mut().unix_time_origin();
    let trusted = shared.host.borrow_mut().worker_trusted_types(id, &source.url);
    let own = source.url.starts_with("blob:") || source.url.starts_with("data:");
    let trusted = trusted.unwrap_or(if own { shared.trusted.get() } else { TrustedTypes::Free });
    let group = match group {
        Some(group) => group,
        None => {
            let given = shared.host.borrow_mut().broadcast_group();
            let ports = &mut *shared.ports.borrow_mut();
            ports.group.insert(given.unwrap_or_default()).clone()
        }
    };
    let canvases = shared.host.borrow_mut().worker_canvases();
    worker.who = Some(who(id, &source.url));
    let luggage = Luggage {
        handle: worker.handle.clone(),
        page: shared.mail.clone(),
        port: worker.port.take().ok_or_else(gone)?,
        config,
        name: std::mem::take(&mut worker.name),
        module: worker.module,
        source,
        cache,
        group: Some(group),
        now: shared.now(),
        at: Instant::now(),
        unix_origin,
        family: shared.ports.borrow().family.clone(),
        trusted,
        service: false,
        shared: false,
        canvases,
        feeds: worker.handle.0.worklet_rate.is_none() && crate::media::feeds(shared),
    };
    // V8 measures its limit from where the isolate is made; the rest is for
    // native code below that. Only what is touched takes memory.
    let stack = crate::platform::stack_size() + (3 << 20);
    let thread = std::thread::Builder::new()
        .name("lean_js worker".to_owned())
        .stack_size(stack)
        .spawn(lean_sys::same_job(move || run(luggage)));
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
            terminate(shared, id);
            failed(scope, error);
            messages::tell(scope, Event::WorkerEnded, id, &[]);
        }
        Report::Fetch(what) => {
            let own = what.0.id;
            let answer = if what.0.url.starts_with("blob:") {
                fetch_blob(scope, id, &what.0).map(Some)
            } else {
                pass_on(shared, id, *what).map(|()| None)
            };
            let answer = match answer {
                Ok(None) => return,
                Ok(Some((response, info))) => (own, Ok(response), Some(info), false),
                Err(why) => (own, Err(why), None, false),
            };
            let order = Order::Fetched(Box::new(answer));
            shared.workers.borrow().send(id, order);
        }
        Report::Abort(own) => {
            let found = {
                let workers = &mut *shared.workers.borrow_mut();
                let mut all = workers.fetches.iter();
                let found = all.find(|(_, p)| p.worker == id && p.own == own);
                let found = found.map(|(&id, _)| id);
                found.inspect(|id| {
                    workers.fetches.remove(id);
                })
            };
            if let Some(id) = found {
                shared.host.borrow_mut().abort_fetch(id);
            }
        }
        Report::Socket(order) => sockets::on_order(shared, id, order),
        // None of them belongs to a page.
        Report::Service(_) => {}
        Report::Untrusted(sink, text) => shared.host.borrow_mut().worker_types_violated(id, &sink, &text),
        request @ (Report::Source(..) | Report::Supports(..)) => {
            let answer = match request {
                Report::Source(player, order) => {
                    shared.host.borrow_mut().media_source(player, order)
                }
                Report::Supports(mime, true)
                    if shared.host.borrow_mut().can_play_type(&mime) == MediaSupport::Probably =>
                {
                    SourceAnswer::Done
                }
                Report::Supports(mime, false)
                    if shared.host.borrow_mut().media_source_supports(&mime) =>
                {
                    SourceAnswer::Done
                }
                _ => SourceAnswer::Refused,
            };
            if let Some(worker) = shared.workers.borrow().running.get(&id) {
                worker
                    .handle
                    .0
                    .mail
                    .push(Mail::Order(Order::Source(answer)));
            }
        }
        Report::Policy(name, again) => {
            let allowed = shared.host.borrow_mut().worker_allows_policy(id, &name, again);
            if let Some(worker) = shared.workers.borrow().running.get(&id) {
                worker.handle.0.mail.push(Mail::Order(Order::Policy(allowed)));
            }
        }
        Report::Cache(key, bytes) => shared.host.borrow_mut().store_code_cache(&key, bytes),
        Report::Blob(url, data) => tell_blob(scope, &url, id, data),
        Report::Need { kind, url, mode } => {
            let blob = url.starts_with("blob:").then(|| {
                let blob = find_blob(scope, &url)?;
                let is_own = matches!(&blob.maker, BlobMaker::Worker(w) if w.id == id);
                let workers = shared.workers.borrow();
                let who = workers.running.get(&id)?.who.as_ref()?;
                // One from a `data:` URL is like nobody else, and has only what
                // it made itself. One from a blob has the origin of the page.
                (is_own || !who.url.starts_with("data:")).then_some(blob)
            });
            let request = {
                let workers = &mut *shared.workers.borrow_mut();
                let Some(worker) = workers.running.get(&id) else {
                    return;
                };
                let (referrer, credentials) = (worker.handle.0.url.clone(), mode.unwrap_or(worker.credentials));
                let audio = worker.handle.0.worklet_rate.is_some();
                WorkerRequest {
                    id: workers.ask(id, kind, &url),
                    worker: id,
                    kind: if audio && kind == WorkerScriptKind::ModuleImport { WorkerScriptKind::AudioWorklet } else { kind },
                    url,
                    referrer,
                    credentials,
                    known: blob.is_some(),
                }
            };
            let answer = shared.host.borrow_mut().worker_script(&request);
            match (answer, blob) {
                (Ok(()), None) => {}
                (Ok(()), Some(blob)) => {
                    let source = blob.ok_or_else(|| NO_BLOB.to_owned()).map(|blob| {
                        let text = String::from_utf8_lossy(&blob.bytes);
                        WorkerSource {
                            mime: blob.mime,
                            url: request.url.clone(),
                            source: text.trim_start_matches('\u{feff}').to_owned(),
                            allow_eval: false,
                        }
                    });
                    complete(shared, request.id, source);
                }
                (Err(why), _) => complete(shared, request.id, Err(why)),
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
            sockets::worker_ended(shared, id);
            // Not by the page, or it would no longer be in the list.
            if stopped {
                let why = "the worker was stopped";
                failed(scope, JsError::new(JsErrorKind::Terminated, why));
            }
            messages::tell(scope, Event::WorkerEnded, id, &[]);
        }
    }
}

const NO_BLOB: &str = "there is no such blob";

/// Hands a request of a worker to the host.
fn pass_on(
    shared: &Shared,
    id: u32,
    (mut request, mut options): (FetchRequest, FetchOptions),
) -> Result<(), String> {
    if shared.workers.borrow().fetches.len() >= shared.limits.fetches {
        return Err("too many requests at a time".to_owned());
    }
    let mut guarded = None;
    let opaque = request.worker.as_ref().is_some_and(FetchWorker::is_opaque);
    if opaque && !request.url.starts_with("data:") {
        if options.mode == FetchMode::SameOrigin {
            return Err("nothing has the origin of this worker".to_owned());
        }
        if !shared.host.borrow_mut().knows_worker_origins() {
            // The host takes it for a request of the page, which a server that
            // trusts the page would obey.
            let plain = matches!(request.method.as_str(), "GET" | "HEAD")
                && request.headers.iter().all(|(name, _)| {
                    ["accept", "accept-language", "content-language"]
                        .contains(&name.to_ascii_lowercase().as_str())
                });
            if !plain {
                return Err("not allowed for a worker without an origin".to_owned());
            }
            options.credentials = FetchCredentials::Omit;
            guarded = Some(options.mode);
        }
    }
    let passed = Passed {
        worker: id,
        own: request.id,
        guarded,
        stream: None,
    };
    request.id = shared.queues.borrow_mut().reserve_fetch_id();
    let page_id = request.id;
    shared.workers.borrow_mut().fetches.insert(page_id, passed);
    let answer = shared.host.borrow_mut().fetch_with(request, options);
    answer.inspect_err(|_| {
        shared.workers.borrow_mut().fetches.remove(&page_id);
    })
}

/// Withholds an answer from the page's origin from a worker that does not
/// belong to it. Those from others are fit for any page, as the host has seen
/// to that.
fn guard(
    mode: FetchMode,
    response: FetchResponse,
    info: &mut ResponseInfo,
) -> Result<FetchResponse, String> {
    if info.kind != ResponseKind::Basic || response.url.starts_with("data:") {
        return Ok(response);
    }
    if mode == FetchMode::NoCors {
        info.kind = ResponseKind::Opaque;
        return Ok(FetchResponse::default());
    }
    let allowed = response.headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("access-control-allow-origin")
            && matches!(value.trim_matches([' ', '\t']), "*" | "null")
    });
    if !allowed {
        return Err("the server does not allow it for a worker without an origin".to_owned());
    }
    info.kind = ResponseKind::Cors;
    Ok(response)
}

/// Asks the prelude for a blob of the page.
pub(crate) fn find_blob(scope: &mut v8::PinScope, url: &str) -> Option<BlobData> {
    let shared = ffi::shared(scope);
    let hook = shared.state.borrow().hooks.blob.clone()?;
    v8::tc_scope!(let tc, scope);
    let hook = v8::Local::new(tc, hook);
    let this = v8::undefined(tc).into();
    let url = crate::strings::js_str(tc, url).into();
    let found = hook.call(tc, this, &[url])?;
    let found = v8::Local::<v8::Array>::try_from(found).ok()?;
    let mime = found.get_index(tc, 0)?.to_rust_string_lossy(tc);
    let view = found.get_index(tc, 1)?;
    let view = v8::Local::<v8::ArrayBufferView>::try_from(view).ok()?;
    let mut bytes = vec![0; view.byte_length()];
    view.copy_contents(&mut bytes);
    let owner = found.get_index(tc, 2)?;
    let maker = if owner.is_undefined() {
        BlobMaker::Document
    } else {
        let id = owner.uint32_value(tc)?;
        let workers = shared.workers.borrow();
        BlobMaker::Worker(workers.running.get(&id)?.who.clone()?)
    };
    Some(BlobData { mime, bytes, maker })
}

/// Tells the prelude of a blob of a worker, see
/// [`Hooks::blob`](crate::state::Hooks::blob).
fn tell_blob(scope: &mut v8::PinScope, url: &str, worker: u32, data: Option<(String, Vec<u8>)>) {
    let Some(hook) = ffi::shared(scope).state.borrow().hooks.blob.clone() else {
        return;
    };
    let mut args: Vec<v8::Local<v8::Value>> = vec![
        crate::strings::js_str(scope, url).into(),
        v8::Integer::new_from_unsigned(scope, worker).into(),
    ];
    if let Some((mime, bytes)) = data {
        args.push(crate::strings::js_str(scope, &mime).into());
        let Some(bytes) = crate::web::byte_array(scope, bytes) else {
            return;
        };
        args.push(bytes.into());
    }
    event_loop::call(scope, &hook, &args);
}

/// Answers a worker's request for a `blob:` URL of the page.
fn fetch_blob(
    scope: &mut v8::PinScope,
    worker: u32,
    request: &FetchRequest,
) -> Result<(FetchResponse, ResponseInfo), String> {
    let opaque = request.worker.as_ref().is_some_and(FetchWorker::is_opaque);
    if opaque || request.method != "GET" {
        return Err(NO_BLOB.to_owned());
    }
    let shared = ffi::shared(scope);
    if shared.workers.borrow().running.get(&worker).is_none() {
        return Err(NO_BLOB.to_owned());
    }
    let BlobData { mime, bytes: body, .. } = find_blob(scope, &request.url).ok_or(NO_BLOB)?;
    let response = FetchResponse {
        status: 200,
        url: request.url.clone(),
        headers: vec![
            ("content-type".to_owned(), mime),
            ("content-length".to_owned(), body.len().to_string()),
        ],
        body,
    };
    let info = ResponseInfo {
        kind: ResponseKind::Basic,
        redirected: false,
    };
    Ok((response, info))
}

/// Passes on the answer to a request that a worker made. Gives it back if the
/// request was not one of those.
pub(crate) fn on_fetched(
    shared: &Shared,
    id: u32,
    result: Result<FetchResponse, String>,
    streamed: bool,
) -> Option<Result<FetchResponse, String>> {
    let Some(passed) = shared.workers.borrow_mut().fetches.remove(&id) else {
        return Some(result);
    };
    let mut info = shared.host.borrow_mut().response_info(id);
    let result = match (passed.guarded, result) {
        (Some(mode), Ok(response)) => {
            let info = info.get_or_insert_with(|| {
                let page = &shared.state.borrow().url;
                crate::runtime::guess_info(page, &response.url, &response.url)
            });
            guard(mode, response, info)
        }
        (_, result) => result,
    };
    let (worker, own) = (passed.worker, passed.own);
    if streamed && result.is_ok() {
        let mut workers = shared.workers.borrow_mut();
        let stream = Some(Arc::default());
        workers.fetches.insert(id, Passed { stream, ..passed });
    } else if streamed {
        shared.host.borrow_mut().abort_fetch(id);
    }
    let order = Order::Fetched(Box::new((own, result, info, streamed)));
    shared.workers.borrow().send(worker, order);
    None
}

/// The worker whose request has an answer that is arriving, its number for it
/// and how many bytes wait there.
pub(crate) fn stream_of(shared: &Shared, id: u32) -> Option<(u32, u32, Arc<AtomicUsize>)> {
    let workers = shared.workers.borrow();
    let passed = workers.fetches.get(&id)?;
    Some((passed.worker, passed.own, passed.stream.clone()?))
}

/// The answer is complete.
pub(crate) fn forget_fetch(shared: &Shared, id: u32) {
    shared.workers.borrow_mut().fetches.remove(&id);
}

// ----- the side of the worker -----

/// A worker that had nothing to do for so long gives memory back.
const TIDY_AFTER: Duration = Duration::from_secs(2);

/// What a runtime knows about the worker it is.
pub(crate) struct Inside {
    pub cluster: Option<String>,
    pub worklet_mode: Cell<Option<FetchCredentials>>,
    handle: WorkerHandle,
    page: Arc<Mailbox>,
    pub name: String,
    pub module: bool,
    pub feeds: bool,
    /// It is a service worker, or a shared one: it has no page, but whoever started it.
    pub service: bool,
    /// It is a shared one.
    pub shared: bool,
    /// Set by `close()`.
    pub closing: Cell<bool>,
    /// Its end of the implicit port.
    port: RefCell<Option<Endpoint>>,
    pub port_id: Cell<u32>,
    /// What the host said about the code caches of scripts to come.
    caches: RefCell<HashMap<CodeCacheKey, CodeCache>>,
    /// The size of the blobs that the page knows.
    blobs: RefCell<HashMap<String, usize>>,
}

/// Bytes of blobs that a worker may leave with the page, and how many. More
/// have URLs only the worker itself knows.
const SHARED_BLOBS: (usize, usize) = (64 << 20, 1000);

impl Inside {
    pub(crate) fn secure_creator(&self) -> bool {
        self.handle.0.secure_creator
    }

    pub(crate) fn worklet_rate(&self) -> Option<f64> {
        self.handle.0.worklet_rate
    }

    fn expect(&self, cache: Cached) {
        self.caches.borrow_mut().extend(cache);
    }

    /// Whether the page takes one more blob.
    pub fn may_share(&self, url: &str, bytes: usize) -> bool {
        let blobs = &mut *self.blobs.borrow_mut();
        let ok = blobs.len() < SHARED_BLOBS.1
            && blobs.values().sum::<usize>().saturating_add(bytes) <= SHARED_BLOBS.0;
        if ok {
            blobs.insert(url.to_owned(), bytes);
        }
        ok
    }

    /// Tells the page of a blob, or that it is gone.
    pub fn share(&self, url: String, data: Option<(String, Vec<u8>)>) {
        if data.is_some() || self.blobs.borrow_mut().remove(&url).is_some() {
            self.report(Report::Blob(url, data));
        }
    }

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
    trusted: TrustedTypes,
    canvases: Canvases,
}

impl WorkerHost {
    // Only take mail for this request. Dropping each ticket lets the page
    // send the next piece without running unrelated script on this stack.
    fn read_xhr(&self, id: u32, end: Instant) -> Result<FetchResponse, &'static str> {
        const LIMIT: usize = 32 << 20;
        let mut response = FetchResponse::default();
        loop {
            if Instant::now() >= end {
                return Err("TimeoutError");
            }
            let part = self.mail.wait_until(Some(end), |mail| match mail {
                Mail::Order(Order::Fetched(answer)) if answer.0 == id => {
                    let (_, result, info, more) = &mut **answer;
                    if info.is_some_and(|i| matches!(i.kind, ResponseKind::Opaque | ResponseKind::OpaqueRedirect)) {
                        return Some(Err("NetworkError"));
                    }
                    let Ok(head) = result else { return Some(Err("NetworkError")) };
                    if head.body.len() > LIMIT {
                        return Some(Err("NetworkError"));
                    }
                    response = std::mem::take(head);
                    Some(Ok(if *more { Piece::Data(Vec::new()) } else { Piece::End(Ok(())) }))
                }
                Mail::Order(Order::Piece(own, piece, _)) if *own == id => {
                    Some(Ok(std::mem::replace(piece, Piece::End(Ok(())))))
                }
                _ => None,
            }).ok_or("TimeoutError")??;
            match part {
                Piece::End(result) => return result.map(|()| response).map_err(|_| "NetworkError"),
                Piece::Data(bytes) => {
                    if response.body.len().saturating_add(bytes.len()) > LIMIT {
                        return Err("NetworkError");
                    }
                    response.body.extend_from_slice(&bytes);
                }
            }
        }
    }

    fn source_answer(&self, request: Report) -> SourceAnswer {
        if !self.inside.feeds || self.mail.is_stopped() {
            return SourceAnswer::Refused;
        }
        // Keep a loop of queries on the same watchdog turn as the script.
        self.inside.report(request);
        let answer = self.mail.wait_for(|mail| match mail {
            Mail::Order(Order::Source(answer)) => {
                Some(std::mem::replace(answer, SourceAnswer::Refused))
            }
            _ => None,
        });
        answer.unwrap_or(SourceAnswer::Refused)
    }

    fn worker(&self) -> FetchWorker {
        who(self.inside.handle.id(), &self.url)
    }
}

/// A worker by the URL of its script after redirects.
fn who(id: u32, url: &str) -> FetchWorker {
    let origin = url::Url::parse(url).map(|url| url.origin().ascii_serialization());
    FetchWorker {
        id,
        url: url.to_owned(),
        origin: origin.unwrap_or_else(|_| "null".to_owned()),
    }
}

impl JsHost for WorkerHost {
    fn can_play_type(&mut self, mime: &str) -> MediaSupport {
        if mime.len() <= 1000
            && self.source_answer(Report::Supports(mime.to_owned(), true)) == SourceAnswer::Done
        {
            MediaSupport::Probably
        } else {
            MediaSupport::No
        }
    }

    fn media_source_supports(&mut self, mime: &str) -> bool {
        mime.len() <= 1000
            && self.source_answer(Report::Supports(mime.to_owned(), false)) == SourceAnswer::Done
    }

    fn media_source(&mut self, id: MediaId, order: SourceOrder) -> SourceAnswer {
        self.source_answer(Report::Source(id, order))
    }

    fn fetch_sync(&mut self, request: FetchRequest, options: FetchOptions, timeout: Duration) -> Result<FetchResponse, &'static str> {
        let id = request.id;
        self.fetch_with(request, options).map_err(|_| "NetworkError")?;
        // A loop of synchronous requests is still one turn for the watchdog.
        let result = self.read_xhr(id, Instant::now() + timeout);
        if result.is_err() {
            self.abort_fetch(id);
        }
        result
    }

    fn fetch_with(
        &mut self,
        mut request: FetchRequest,
        mut options: FetchOptions,
    ) -> Result<(), String> {
        // A blob is no referrer; that of its page is the default.
        if self.url.starts_with("http") {
            options.referrer.get_or_insert_with(|| self.url.clone());
        } else if self.url.starts_with("data:") {
            options.referrer.get_or_insert_default();
        }
        request.worker = Some(self.worker());
        self.inside
            .report(Report::Fetch(Box::new((request, options))));
        Ok(())
    }
    fn abort_fetch(&mut self, id: u32) {
        self.inside.report(Report::Abort(id));
    }
    fn open_socket(&mut self, mut request: SocketRequest) -> Result<(), String> {
        request.worker = Some(self.worker());
        self.inside
            .report(Report::Socket(SocketOrder::Open(request)));
        Ok(())
    }
    fn send_socket(&mut self, id: u32, message: SocketMessage) {
        self.inside
            .report(Report::Socket(SocketOrder::Send(id, message)));
    }
    fn close_socket(&mut self, id: u32, code: Option<u16>, reason: &str) {
        let order = SocketOrder::Close(id, code, reason.to_owned());
        self.inside.report(Report::Socket(order));
    }
    fn drop_socket(&mut self, id: u32) {
        self.inside.report(Report::Socket(SocketOrder::Drop(id)));
    }
    fn keeps_code_cache(&mut self) -> bool {
        // Nothing is hashed for scripts the page's host is not interested in.
        !self.inside.caches.borrow().is_empty()
    }
    fn code_cache(&mut self, key: &CodeCacheKey) -> CodeCache {
        let known = self.inside.caches.borrow_mut().remove(key);
        known.unwrap_or_default()
    }
    fn store_code_cache(&mut self, key: &CodeCacheKey, bytes: Vec<u8>) {
        self.inside.report(Report::Cache(*key, bytes));
    }
    fn has_content_policy(&mut self) -> bool {
        !self.allow_eval || self.trusted != TrustedTypes::Free
    }
    fn trusted_types(&mut self) -> TrustedTypes {
        self.trusted
    }
    fn allows_trusted_policy(&mut self, name: &str, again: bool) -> bool {
        // As with `importScripts`, the page answers from its loop.
        self.inside.report(Report::Policy(name.to_owned(), again));
        self.inside.handle.busy(false);
        let answer = self.mail.wait_for(|mail| match mail {
            Mail::Order(Order::Policy(allowed)) => Some(*allowed),
            _ => None,
        });
        self.inside.handle.busy(true);
        answer.unwrap_or(false)
    }
    fn worker_allows_policy(&mut self, _: u32, name: &str, again: bool) -> bool {
        self.allows_trusted_policy(name, again)
    }
    fn worker_trusted_types(&mut self, _: u32, _: &str) -> Option<TrustedTypes> {
        // A worker has none of its own yet; they would be no freer.
        Some(self.trusted)
    }
    fn worker_types_violated(&mut self, _: u32, sink: &str, text: &str) {
        self.trusted_types_violated(sink, text);
    }
    fn trusted_types_violated(&mut self, sink: &str, text: &str) {
        if self.inside.page.len() < 10_000 {
            let start = text.chars().take(100).collect();
            self.inside.report(Report::Untrusted(sink.to_owned(), start));
        }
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
    fn service_transfer(
        &mut self,
        mut note: service::ServiceNote,
        transfer: service::ServiceTransfer<'_>,
    ) -> Result<String, String> {
        if !self.inside.service {
            return Err("there are no service or shared workers here".to_owned());
        }
        note.parcel = Some(transfer.accept());
        self.service(note)
    }
    fn service(&mut self, note: service::ServiceNote) -> Result<String, String> {
        if !self.inside.service {
            return Err("there are no service or shared workers here".to_owned());
        }
        self.inside.report(Report::Service(note));
        Ok(String::new())
    }
    fn now(&mut self) -> f64 {
        self.now + self.at.elapsed().as_secs_f64() * 1e3
    }
    fn unix_time_origin(&mut self) -> Option<f64> {
        self.unix_origin
    }
    fn draws_canvas(&mut self) -> bool {
        self.canvases.is_there()
    }
    fn canvas_open(&mut self, id: CanvasId, _: Option<NodeId>, width: u32, height: u32) -> bool {
        self.canvases.host().is_some_and(|h| h.canvas_open(id, width, height))
    }
    fn canvas_draw(&mut self, id: CanvasId, commands: Vec<CanvasCommand>) {
        if let Some(host) = self.canvases.host() {
            host.canvas_draw(id, commands);
        }
    }
    fn canvas_close(&mut self, id: CanvasId) {
        if let Some(host) = self.canvases.host() {
            host.canvas_close(id);
        }
    }
    fn canvas_read(&mut self, id: CanvasId, area: [u32; 4]) -> Option<Vec<u8>> {
        self.canvases.host()?.canvas_read(id, area)
    }
    fn canvas_write(&mut self, id: CanvasId, area: [u32; 4], pixels: &[u8]) {
        if let Some(host) = self.canvases.host() {
            host.canvas_write(id, area, pixels);
        }
    }
    fn canvas_encode(&mut self, id: CanvasId, kind: &str, quality: Option<f64>) -> Option<(String, Vec<u8>)> {
        self.canvases.host()?.canvas_encode(id, kind, quality)
    }
    fn canvas_decode(&mut self, id: CanvasId, file: &[u8], max_pixels: usize) -> Option<(u32, u32)> {
        self.canvases.host()?.canvas_decode(id, file, max_pixels)
    }
    fn measure_text(&mut self, text: &str, font: &CanvasFont) -> Option<CanvasTextMetrics> {
        self.canvases.host()?.measure_text(text, font)
    }
    fn draws_webgl(&mut self) -> bool {
        self.canvases.has_webgl()
    }
    fn webgl_open(&mut self, id: CanvasId, width: u32, height: u32, attributes: GlAttributes) -> Option<[u32; 2]> {
        self.canvases.host()?.webgl_open(id, width, height, attributes)
    }
    fn webgl(&mut self, id: CanvasId, call: u32, numbers: &[f64], data: GlData) -> GlAnswer {
        self.canvases.host().map_or(GlAnswer::None, |h| h.webgl(id, call, numbers, data))
    }
    fn webgl_show(&mut self, id: CanvasId) -> bool {
        self.canvases.host().is_some_and(|h| h.webgl_show(id))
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
        cluster: handle.0.cluster.clone(),
        worklet_mode: Cell::new(None),
        handle: handle.clone(),
        page: luggage.page,
        name: luggage.name,
        module: luggage.module,
        feeds: luggage.feeds,
        service: luggage.service,
        shared: luggage.shared,
        closing: Cell::new(false),
        port: RefCell::new(Some(luggage.port)),
        port_id: Cell::new(0),
        caches: RefCell::default(),
        blobs: RefCell::default(),
    });
    inside.expect(luggage.cache);
    let WorkerSource {
        url,
        source,
        allow_eval,
        // The embedder has seen to it that this is a script.
        mime: _,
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
        trusted: luggage.trusted,
        canvases: Canvases::new(luggage.canvases),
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
        let ran = js.run_script(root, &source, &url);
        if let Err(error) = &ran {
            js.report_uncaught(error);
        }
        js.start_port(inside.port_id.get());
        service::ran(&mut js, &inside, ran.is_ok());
    }
    drop(source);

    let mut frozen = false;
    // Whether it has cleaned up since it last did something.
    let mut tidy = false;
    let began = Instant::now();
    while !ended() {
        for ModuleRequest { url, kind } in js.take_module_requests() {
            let kind = match kind {
                ModuleType::Json => WorkerScriptKind::JsonImport,
                _ => WorkerScriptKind::ModuleImport,
            };
            inside.report(Report::Need { kind, url, mode: inside.worklet_mode.get() });
        }
        if let Some(script) = module.take_if(|script| js.is_module_ready(script)) {
            let ran = js.run_module(&script);
            if let Err(error) = &ran {
                js.report_uncaught(error);
            }
            js.start_port(inside.port_id.get());
            if inside.worklet_rate().is_some() && ran.is_ok() {
                // Node construction on the implicit port must precede audio mail.
                js.with_scope(|scope| messages::tell(scope, Event::Audio, 0, &[]));
            }
            service::ran(&mut js, &inside, ran.is_ok());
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
        js.sweep_canvases();
        // It has closed itself: whoever started it is to know now, not when something comes.
        if ended() {
            break;
        }
        // What came may have led to more, or be the last of the first module.
        if js.has_module_requests() || module.as_ref().is_some_and(|m| js.is_module_ready(m)) {
            continue;
        }
        // The functions a script needs have been compiled by now.
        if began.elapsed() >= TIDY_AFTER && js.store_code_caches(Duration::from_millis(50)) {
            continue;
        }
        let common = &handle.0;
        let hits = js.code_cache_stats().hits;
        common.cache_hits.store(hits, Ordering::Relaxed);
        let heap = js.memory_usage().heap_total;
        common.heap.store(heap, Ordering::Relaxed);
        handle.waits_for(time);
        handle.busy(false);
        let rest = if tidy { time } else { Some(TIDY_AFTER) };
        mail.wait(!frozen, time.min(rest).or(rest));
        handle.busy(true);
        if mail.has_mail() || time.is_some_and(|time| time <= TIDY_AFTER) {
            tidy = false;
        } else if !tidy {
            // Critical pressure drops pending bytecode. Store it first, yielding
            // to mail between batches as in the main loop.
            if js.store_code_caches(Duration::from_millis(50)) {
                continue;
            }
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
            if let Some(id) = shared.ports.borrow_mut().adopt(port) {
                inside.port_id.set(id);
            }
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
            mime: String::new(),
            source,
            allow_eval: true,
        })),
        None => {
            inside.report(Report::Need {
                mode: None,
                kind: WorkerScriptKind::Import,
                url: url.to_owned(),
            });
            inside.handle.busy(false);
            let answer = shared.mail.wait_for(|mail| match mail {
                Mail::Order(Order::Imported {
                    url: got,
                    result,
                    cache,
                }) if got == url => {
                    inside.expect(cache.take());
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
        Order::Imported { .. } | Order::Policy(_) | Order::Source(_) => {}
        Order::Module { module, result, cache } => {
            if let Some(inside) = &ffi::shared(scope).inside {
                inside.expect(cache);
            }
            let result = result.map(|s| ModuleSource {
                url: s.url,
                mime: s.mime,
                text: s.source,
            });
            crate::modules::complete(scope, &module, result);
        }
        Order::Fetched(answer) => {
            let (id, result, info, streamed) = *answer;
            crate::runtime::finish_fetch(scope, id, result, info, streamed);
        }
        Order::Piece(id, piece, ticket) => {
            crate::streams::accept(ffi::shared(scope), id, piece, ticket);
        }
        Order::Socket(id, event, ticket) => {
            sockets::accept(ffi::shared(scope), id, event, ticket);
        }
        Order::Service(note) => service::deliver(scope, note),
    }
}
