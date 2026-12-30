//! Service workers: the part of the engine.
//!
//! A service worker is a [worker](super) without a page: whoever started it
//! reads what it reports and answers, with [`ServiceWorker`]. What it is for
//! (scopes, life cycle, which requests it hears of) is the embedder's business.
//! Documents and service workers speak with the embedder in [`ServiceNote`]s;
//! the other end of those is `prelude_service.js`, which says what they mean.
//!
//! A shared worker is one of these, too, with another global object: documents ask for
//! one with the note `shared-connect` and hear `shared-error`, and it is told `connect`
//! (`prelude_work.js`). It may have connections, whose events it is given with
//! [`ServiceWorker::socket`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::{run, Common, Inside, Luggage, Order, Report, WorkerHandle, WorkerScriptKind, WorkerSource};
use crate::bindings::{Args, Natives, Ret, Scope};
use crate::databases::Databases;
use crate::error::JsError;
use crate::event_loop;
use crate::events::Call;
use crate::ffi;
use crate::host::{FetchOptions, FetchRequest, FetchResponse, LogLevel, ResponseInfo, TrustedTypes};
use crate::messages::{self, BroadcastGroup, Endpoint, Family, Mail, Mailbox, Packet};
use crate::modules::ModuleRequest;
use crate::relay::ParcelRoom;
use crate::runtime::{JsConfig, JsRuntime, MemoryPressure};
use crate::sockets::{SocketEvent, SocketOrder, Ticket};
use crate::state::Shared;
use crate::streams::Piece;
use crate::strings::{js_str, to_text};

/// A message awaiting admission by the host. Dropping it leaves the sender intact.
pub struct ServiceTransfer<'s>(messages::Prepared<'s>);

impl ServiceTransfer<'_> {
    /// Combined data and buffer bytes, buffer count and port count.
    pub fn lengths(&self) -> (usize, usize, usize) {
        self.0.lengths()
    }

    /// Takes the buffers and ports once delivery has been accepted.
    pub fn accept(self) -> Parcel {
        Parcel(self.0.finish())
    }
}

/// A message of script on its way from one runtime to another.
pub struct Parcel(pub(crate) Packet);

impl std::fmt::Debug for Parcel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Parcel").field("bytes", &self.0.bytes()).finish()
    }
}

impl Parcel {
    /// How much memory it counts for.
    pub fn bytes(&self) -> usize {
        self.0.bytes()
    }

    /// How many ports move with it.
    pub fn ports(&self) -> usize {
        self.0.ports()
    }
}

/// What a document or a service worker and the embedder tell each other.
#[derive(Debug, Default)]
pub struct ServiceNote {
    /// What it is about, a word of `prelude_service.js`.
    pub what: String,
    /// The number of a question or an event.
    pub id: u32,
    /// What else there is to say.
    pub texts: Vec<String>,
    /// The body of a request, or a part of that of a response.
    pub body: Option<Vec<u8>>,
    /// What `postMessage` was given.
    pub parcel: Option<Parcel>,
}

impl ServiceNote {
    /// One without a body or a message.
    pub fn new(what: &str, id: u32, texts: Vec<String>) -> ServiceNote {
        ServiceNote { what: what.to_owned(), id, texts, ..ServiceNote::default() }
    }
}

/// What a service worker is made of.
pub struct ServiceStart {
    /// The settings of its runtime. The heap is that for workers in the limits.
    pub config: JsConfig,
    /// Whether its script is a module.
    pub module: bool,
    /// Its script.
    pub source: WorkerSource,
    /// What `registration` is, in the words of `prelude_service.js`, and the
    /// number of the worker in there.
    pub about: Vec<String>,
    /// The databases of its origin.
    pub databases: Arc<Databases>,
    /// Whom it hears on a `BroadcastChannel`.
    pub group: Option<BroadcastGroup>,
    /// It is a shared worker, and `about` its name.
    pub shared: bool,
    /// Whether the shared worker's owners are secure. True for service workers.
    pub secure_creator: bool,
}

/// What a service worker wants or has done.
#[derive(Debug)]
pub enum ServiceReport {
    /// It has written to its console.
    Log(LogLevel, String),
    /// Nobody in it dealt with it.
    Error(JsError),
    /// A request, to be answered with [`ServiceWorker::fetched`].
    Fetch(Box<(FetchRequest, FetchOptions)>),
    /// A request it does not want answered any more.
    Abort(u32),
    /// A script, to be answered with [`ServiceWorker::script`].
    Need {
        /// What for.
        kind: WorkerScriptKind,
        /// The absolute URL.
        url: String,
    },
    /// Something for service workers and shared ones only.
    Note(ServiceNote),
    /// Something about a WebSocket of a shared worker.
    Socket(SocketOrder),
    /// It has ended, and says nothing more.
    Ended,
}

/// A running service worker. Dropping the last one ends it.
pub struct ServiceWorker {
    handle: WorkerHandle,
    page: Arc<Mailbox>,
    family: Arc<Family>,
    /// How much of the bodies that are arriving it has not read.
    waiting: Mutex<HashMap<u32, Arc<AtomicUsize>>>,
    /// The outer end of the port that all workers have.
    _port: Endpoint,
    shared: bool,
}

/// Sets the number of a WebSocket apart from those of requests, where both count what
/// script has not read. No request has one so high.
const SOCKET: u32 = 1 << 31;

impl std::fmt::Debug for ServiceWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceWorker").field("handle", &self.handle).finish_non_exhaustive()
    }
}

impl Drop for ServiceWorker {
    fn drop(&mut self) {
        self.handle.terminate();
        self.family.end();
    }
}

impl ServiceWorker {
    /// Starts one on a thread of its own. Its script runs at once; the note
    /// `ran` says that it has.
    ///
    /// # Errors
    ///
    /// If there is no thread for it.
    pub fn start(start: ServiceStart) -> Result<ServiceWorker, String> {
        let ServiceStart { mut config, module, source, about, databases, group, shared, secure_creator } = start;
        let heap = config.limits.worker_heap;
        config.max_old_space = Some(heap);
        config.semi_space = Some(1 << 20);
        config.max_array_buffers = config.max_array_buffers.min(heap.saturating_mul(2));
        let family = Arc::<Family>::default();
        let origin = url::Url::parse(&source.url).map(|url| url.origin().ascii_serialization());
        family.databases(&origin.map_err(|e| e.to_string())?, || Some(databases));
        let (outer, inner) = Endpoint::pair(&family);
        let handle = WorkerHandle(Arc::new(Common {
            cluster: None,
            secure_creator,
            worklet_rate: None,
            id: 1,
            url: source.url.clone(),
            mail: Arc::default(),
            isolate: Mutex::new(None),
            busy_since: AtomicU64::new(0),
            timer_at: AtomicU64::new(0),
            heap: AtomicUsize::new(0),
            cache_hits: AtomicUsize::new(0),
        }));
        let page = Arc::<Mailbox>::default();
        let luggage = Luggage {
            handle: handle.clone(),
            page: page.clone(),
            port: inner,
            config,
            name: about.join("\n"),
            module,
            source,
            cache: None,
            group,
            now: 0.0,
            at: Instant::now(),
            unix_origin: None,
            family: family.clone(),
            trusted: TrustedTypes::Free,
            service: true,
            shared,
            canvases: None,
            feeds: false,
        };
        let stack = crate::platform::stack_size() + (3 << 20);
        let thread = std::thread::Builder::new().name("service worker".to_owned()).stack_size(stack);
        thread.spawn(lean_sys::same_job(move || run(luggage))).map_err(|e| format!("no thread for the worker: {e}"))?;
        Ok(ServiceWorker { handle, page, family, waiting: Mutex::default(), _port: outer, shared })
    }

    /// For watching it.
    pub fn handle(&self) -> &WorkerHandle {
        &self.handle
    }

    /// What it reports next. Waits for `time` at most.
    pub fn next(&self, time: Duration) -> Option<ServiceReport> {
        self.page.wait(true, Some(time));
        let Mail::Report(_, report) = self.page.take()? else { return None };
        Some(match report {
            Report::Log(level, text) => ServiceReport::Log(level, text),
            Report::Error(error) => ServiceReport::Error(error),
            Report::Fetch(what) => ServiceReport::Fetch(what),
            Report::Abort(id) => ServiceReport::Abort(id),
            Report::Need { kind, url, .. } => ServiceReport::Need { kind, url },
            Report::Service(note) => ServiceReport::Note(note),
            Report::Ended => ServiceReport::Ended,
            // It has none.
            Report::Policy(..) => {
                self.order(Order::Policy(true));
                return None;
            }
            Report::Socket(order) if self.shared => {
                if let SocketOrder::Drop(id) = &order {
                    self.lock().remove(&(id | SOCKET));
                }
                ServiceReport::Socket(order)
            }
            Report::Socket(SocketOrder::Open(request)) => {
                let why = "a service worker has no connections".to_owned();
                self.order(Order::Socket(request.id, SocketEvent::Failed(why), None));
                return None;
            }
            Report::Source(..) | Report::Supports(..) => return None,
            Report::Failed(_) | Report::Cache(..) | Report::Blob(..) | Report::Socket(_) | Report::Untrusted(..) => return None,
        })
    }

    fn order(&self, order: Order) {
        self.handle.0.mail.push(Mail::Order(order));
    }

    /// Tells it something.
    pub fn send(&self, note: ServiceNote) {
        self.order(Order::Service(note));
    }

    /// The answer to [`ServiceReport::Need`].
    pub fn script(&self, kind: WorkerScriptKind, url: String, result: Result<WorkerSource, String>) {
        use crate::modules::ModuleType;
        let kind = match kind {
            WorkerScriptKind::ModuleImport => ModuleType::JavaScript,
            WorkerScriptKind::JsonImport => ModuleType::Json,
            _ => return self.order(Order::Imported { url, result, cache: None }),
        };
        self.order(Order::Module { module: ModuleRequest { url, kind }, result, cache: None });
    }

    /// The answer to a request, whose body follows if it is `streamed`.
    pub fn fetched(&self, id: u32, result: Result<FetchResponse, String>, info: Option<ResponseInfo>, streamed: bool) {
        if streamed {
            self.lock().insert(id, Arc::default());
        }
        self.order(Order::Fetched(Box::new((id, result, info, streamed))));
    }

    /// More of the body. Returns how many bytes script has not read yet.
    pub fn data(&self, id: u32, bytes: &[u8]) -> usize {
        let Some(waiting) = self.lock().get(&id).cloned() else { return 0 };
        if !bytes.is_empty() {
            let ticket = Ticket::new(&waiting, bytes.len());
            self.order(Order::Piece(id, Piece::Data(bytes.to_vec()), Some(ticket)));
        }
        waiting.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Bytes of a body that script has not read yet.
    pub fn backlog(&self, id: u32) -> usize {
        self.data(id, &[])
    }

    /// The end of the body.
    pub fn end(&self, id: u32, result: Result<(), String>) {
        if self.lock().remove(&id).is_some() {
            self.order(Order::Piece(id, Piece::End(result), None));
        }
    }

    /// The key of a WebSocket for [`backlog`](Self::backlog).
    pub fn socket_key(id: u32) -> u32 {
        id | SOCKET
    }

    /// What has become of a WebSocket of a shared worker.
    pub fn socket(&self, id: u32, event: SocketEvent) {
        let key = id | SOCKET;
        let ticket = match &event {
            SocketEvent::Opened { .. } => {
                self.lock().insert(key, Arc::default());
                None
            }
            SocketEvent::Message(message) => {
                let Some(waiting) = self.lock().get(&key).cloned() else { return };
                Some(Ticket::new(&waiting, message.cost()))
            }
            SocketEvent::Sent(_) => None,
            SocketEvent::Closed(_) | SocketEvent::Failed(_) => {
                self.lock().remove(&key);
                None
            }
        };
        self.order(Order::Socket(id, event, ticket));
    }

    /// Has it give back memory.
    pub fn low_memory(&self, pressure: MemoryPressure) {
        self.handle.0.mail.set_pressure(pressure);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u32, Arc<AtomicUsize>>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl JsRuntime {
    /// Tells the document something about service workers.
    pub fn service_note(&mut self, note: ServiceNote) {
        self.with_scope(|scope| {
            deliver(scope, note);
            event_loop::checkpoint(scope);
        });
    }
}

/// For `environment()`: 1 if there are service workers for this document, 2 if
/// it is one, 3 if it is a shared worker.
pub(crate) fn kind(shared: &Shared) -> i32 {
    match &shared.inside {
        Some(inside) => if inside.shared { 3 } else { 2 * i32::from(inside.service) },
        None => shared.host.try_borrow_mut().map_or(0, |mut host| i32::from(host.offers_services())),
    }
}

/// The script of a worker has run, well or not.
pub(super) fn ran(js: &mut JsRuntime, inside: &Inside, well: bool) {
    if inside.service {
        js.service_note(ServiceNote::new("ran", u32::from(well), Vec::new()));
    }
}

/// Gives a note to the prelude.
pub(super) fn deliver(scope: &mut v8::PinScope, note: ServiceNote) {
    let Some(hook) = ffi::shared(scope).state.borrow().hooks.host.clone() else { return };
    crate::html::complete(scope);
    let mut args: Vec<v8::Local<v8::Value>> = vec![
        v8::Integer::new(scope, Call::Service as i32).into(),
        js_str(scope, &note.what).into(),
        v8::Integer::new_from_unsigned(scope, note.id).into(),
    ];
    let texts: Vec<v8::Local<v8::Value>> = note.texts.iter().map(|t| js_str(scope, t).into()).collect();
    args.push(v8::Array::new_with_elements(scope, &texts).into());
    args.push(match note.body.and_then(|bytes| crate::web::byte_array(scope, bytes)) {
        Some(bytes) => bytes.into(),
        None => v8::null(scope).into(),
    });
    if let Some(Parcel(packet)) = note.parcel {
        if packet.ports() > 0 {
            crate::frames::set_waker(ffi::shared(scope));
        }
        let found = {
            v8::tc_scope!(let tc, scope);
            let found = messages::unpack(tc, packet);
            // It can only fail for lack of memory.
            if found.is_none() {
                let _ = event_loop::caught(tc);
            }
            found
        };
        if let Some((value, ports)) = found {
            args.extend([value, ports]);
        }
    }
    event_loop::call(scope, &hook, &args);
}

pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    crate::bindings::add_native(s, natives, "service", tell);
}

/// `service(what, id, texts, body, value, buffers, ports)`: tells the host, and
/// returns the text that it answers.
fn tell(scope: Scope, args: Args, mut rv: Ret) {
    let Some(what) = to_text(scope, args.get(0)) else { return };
    let mut note = ServiceNote::new(&what, args.get(1).uint32_value(scope).unwrap_or(0), Vec::new());
    if let Ok(list) = v8::Local::<v8::Array>::try_from(args.get(2)) {
        for i in 0..crate::bindings::list_length(list) {
            let item = list.get_index(scope, i);
            note.texts.extend(item.and_then(|item| to_text(scope, item)));
        }
    }
    if let Ok(view) = v8::Local::<v8::ArrayBufferView>::try_from(args.get(3)) {
        let mut bytes = vec![0; view.byte_length()];
        view.copy_contents(&mut bytes);
        note.body = Some(bytes);
    }
    let shared = ffi::shared(scope);
    let answer = if args.length() > 4 {
        // The other end may be another process, which takes no more.
        let ports = v8::Local::<v8::Array>::try_from(args.get(6)).map_or(0, |list| crate::bindings::list_length(list) as usize);
        if ports > ParcelRoom::MAX_PORTS {
            return crate::bindings::throw_dom(scope, "QuotaExceededError", "too many ports in a message");
        }
        let Some(packet) = messages::prepare(scope, args.get(4), args.get(5), args.get(6), args.get(7).is_true()) else { return };
        if ports > 0 {
            // From now on something can come through a port while the page rests.
            crate::frames::set_waker(ffi::shared(scope));
        }
        let transfer = ServiceTransfer(packet);
        if matches!(transfer.lengths(), (_, 0, 0)) {
            note.parcel = Some(transfer.accept());
            shared.host.borrow_mut().service(note)
        } else {
            shared.host.borrow_mut().service_transfer(note, transfer)
        }
    } else {
        shared.host.borrow_mut().service(note)
    };
    match answer {
        Ok(text) => rv.set(js_str(scope, &text).into()),
        Err(why) => crate::bindings::throw_dom(scope, "InvalidStateError", &why),
    }
}
