//! A service worker that runs: a thread that hears what it reports, gives it
//! scripts and answers, and ends it when it has nothing to do or does not come
//! to rest.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use lean_js::{
    BroadcastGroup, FetchOptions, FetchRequest, FetchResponse, JsConfig, JsLimits, JsMode, LogLevel, ResponseKind, ServiceNote, ServiceReport,
    WorkerScriptKind, WorkerSource,
};
use lean_net::{CancelHandle, Client};
use lean_style::Url;

use super::engine::{Engine, Plan, Starter};
use super::orders::Beginning;
use super::shelf::{Scripts, Veil};
use super::{lock, Hub, Place, Version, IDLE, JITLESS};
use crate::security::{stream_subresource, Carriage, Destination, PageSecurity, Part, SubresourceRequest, Tainting};

const HEAP: usize = 128 << 20;
/// Script that does not come to rest for so long is stopped.
pub(super) const MAX_BUSY: Duration = Duration::from_secs(10);
/// How long the script may take to run at first, with all that it imports.
pub(super) const MAX_START: Duration = Duration::from_secs(60);
/// What `waitUntil` may be given.
pub(super) const MAX_EVENT: Duration = Duration::from_secs(300);
/// Requests of its own at a time, and those that wait.
pub(super) const MAX_FETCHES: usize = 16;
pub(super) const MAX_WAITING: usize = 1000;
/// Events that have not ended.
const MAX_EVENTS: usize = 1000;
pub(super) const FETCH_TIME: Duration = Duration::from_secs(300);
/// Bytes of an answer that script has not read.
pub(super) const ENOUGH: usize = 1 << 20;
/// Bytes of one answer, and of those that wait for script to pass them on.
pub(super) const MAX_BODY: usize = 512 << 20;
const MAX_VEIL: usize = 32 << 20;
/// Bytes of all answers that are arriving and that nobody may read.
const MAX_VEILING: usize = 2 * MAX_VEIL;
/// Bytes of a piece of an answer. The worker sends one when it is asked to.
const MAX_PIECE: usize = 1 << 20;
/// Bytes of status, headers and the like of an answer.
const MAX_HEAD: usize = 1 << 20;
/// Bytes of what the worker is sent with its events, and of what it sends with
/// requests that wait.
pub(super) const MAX_CARRIED: usize = 64 << 20;
/// What a worker is told before its script has run, without its events: so many notes with so
/// many bytes, then its questions fail. With twice as many it is ended.
const MAX_TOLD: usize = 1000;
const MAX_TOLD_BYTES: usize = 16 << 20;
/// What a note counts for besides its bytes, and each of its texts.
const EACH_NOTE: usize = 256;
const EACH_TEXT: usize = 32;
/// Characters of what a page hears of an error.
pub(super) const MAX_LOG: usize = 1000;
pub(super) const MAX_SCRIPT: usize = 8 << 20;
pub(super) const MAX_SCRIPTS: usize = 200;
/// Those that are fetched at a time.
pub(super) const MAX_IMPORTERS: usize = 6;
/// Answers whose addresses are known. One that is forgotten counts as made by
/// the worker.
const MAX_SOURCES: usize = 1000;
const MAX_SOURCES_BYTES: usize = 1 << 20;

/// Only the browser supplies the network metadata for a forwarded fetch.
#[derive(Clone, Copy)]
pub(super) enum Forward {
    Resource(&'static str),
    Navigation(crate::security::NavigationMetadata),
}

struct Intercepted {
    url: String,
    method: String,
    context: Forward,
    referrer: Option<String>,
}

impl Intercepted {
    fn resolve(&self, (request, options): &(FetchRequest, FetchOptions)) -> Option<Forward> {
        if self.url != request.url || self.method != request.method {
            return None;
        }
        if let Forward::Navigation(_) = self.context {
            // Match the GET made by ask_document, including the immutable
            // headers. A clone can have been edited after construction.
            let accept = matches!(request.headers.as_slice(), [(name, value)]
                if name.eq_ignore_ascii_case("accept") && value == super::serve::DOCUMENT_ACCEPT);
            if !accept || request.body.is_some() || options.body.is_some()
                || options.mode != lean_js::FetchMode::Cors
                || options.credentials != lean_js::FetchCredentials::Include
                || options.redirect != lean_js::FetchRedirect::Manual
                || options.cache != lean_js::FetchCache::Default
                || options.referrer != self.referrer || !options.referrer_policy.is_empty()
                || !options.integrity.is_empty() || options.keepalive
            {
                return None;
            }
        }
        Some(self.context)
    }
}

/// Something that the worker was told of, until it says that it is done.
struct Event {
    /// Browser-owned URL, method and destination of an intercepted fetch.
    forwarded: Option<Intercepted>,
    // Only the browser can start a notification click.
    interaction: bool,
    began: Instant,
    /// Someone waits for its answer.
    read: bool,
    /// What it was answered with: `None` for an error.
    head: Option<Option<Vec<String>>>,
    piece: Option<Vec<u8>>,
    /// The worker was told to send one.
    asked: bool,
    /// Bytes that it took along.
    carries: usize,
    /// The body is complete, or never will be.
    end: Option<bool>,
    settled: Option<Result<(), String>>,
}

#[derive(Default)]
struct Desk {
    /// Whether its script has run well, once it has.
    ran: Option<bool>,
    hears: bool,
    over: bool,
    last: u32,
    used: Option<Instant>,
    /// What came before its script had run.
    held: Vec<ServiceNote>,
    /// How many of those are no events, and their bytes.
    told: (usize, usize),
    /// Bytes of those that are. The worker may have said that they are over.
    begun: usize,
    events: HashMap<u32, Event>,
    fetches: HashMap<u32, CancelHandle>,
    /// Scripts that it wants while it is installed, how many it has asked for,
    /// and the threads that fetch them.
    imports: VecDeque<(WorkerScriptKind, String)>,
    imported: usize,
    importers: usize,
    queue: VecDeque<((FetchRequest, FetchOptions), Option<Forward>)>,
    veils: VecDeque<(u32, Arc<Veil>)>,
    /// Where the answers came from that it can read, and redirects, by their
    /// requests.
    sources: VecDeque<(u32, Source)>,
}

/// What an answer of the network is, whatever the worker says of it.
#[derive(Clone)]
pub(super) struct Source {
    pub url: String,
    pub tainting: Tainting,
    pub redirected: bool,
    /// Of a redirect that was not followed, which script cannot read: its status
    /// and the headers that say where it leads.
    pub moved: Option<(u16, Vec<(String, String)>)>,
}

impl Source {
    fn size(&self) -> usize {
        let headers = self.moved.iter().flat_map(|(_, headers)| headers);
        self.url.len() + headers.map(|(k, v)| k.len() + v.len()).sum::<usize>()
    }
}

/// The body of a request that waits.
pub(super) fn bytes_of((request, options): &(FetchRequest, FetchOptions)) -> usize {
    request.body.as_ref().map_or(0, String::len) + options.body.as_ref().map_or(0, Vec::len)
}

impl Desk {
    fn has_work(&self) -> bool {
        self.ran.is_none() || self.events.values().any(|e| e.settled.is_none() || e.read)
    }

    /// Holds a note that is no event until the script has run. `false` if the worker has to
    /// be ended.
    fn hold(&mut self, mut note: ServiceNote) -> bool {
        let fits = |(number, bytes): (usize, usize), size: usize, times: usize| number < times * MAX_TOLD && bytes.saturating_add(size) <= times * MAX_TOLD_BYTES;
        if note.what == "done" && !fits(self.told, weight(&note), 1) {
            note = ServiceNote::new("fail", note.id, vec!["QuotaExceededError".into(), "the service worker asks too much".into()]);
        }
        let size = weight(&note);
        let has_room = fits(self.told, size, 2);
        if has_room {
            self.told = (self.told.0 + 1, self.told.1 + size);
            self.held.push(note);
        }
        has_room
    }

    /// Forgets an event that nobody waits for any more.
    fn tidy(&mut self, id: u32) {
        if self.events.get(&id).is_some_and(|e| e.settled.is_some() && !e.read) {
            self.events.remove(&id);
        }
    }
}

pub(super) struct Running {
    pub version: u32,
    pub place: Place,
    worker: Engine,
    pub(super) page: PageSecurity,
    net: Weak<Client>,
    scripts: Arc<Scripts>,
    /// Until it is installed, it may import what it has not imported before.
    installs: AtomicBool,
    /// Its script has not run to its end.
    failed: AtomicBool,
    /// Bytes that are arriving and that nobody may read.
    veiling: AtomicUsize,
    began: Instant,
    desk: Mutex<Desk>,
    turn: Condvar,
}

/// The settings of the engine for one.
pub(super) fn config(jitless: bool, user_agent: String, languages: &[String]) -> JsConfig {
    let config = JsConfig {
        mode: if jitless { JsMode::Jitless } else { JsMode::Jit },
        max_array_buffers: 2 * HEAP,
        limits: JsLimits { worker_heap: HEAP, ..JsLimits::default() },
        ..JsConfig::small()
    };
    crate::scripts::speaking(config, user_agent, languages)
}

/// What a note takes in memory for as long as it waits.
fn weight(note: &ServiceNote) -> usize {
    let texts = note.texts.iter().map(|t| t.len() + EACH_TEXT).sum::<usize>();
    EACH_NOTE + note.body.as_ref().map_or(0, Vec::len) + texts + note.parcel.as_ref().map_or(0, lean_js::Parcel::bytes)
}

impl Running {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        hub: &Arc<Hub>,
        place: &Place,
        version: &Version,
        installs: bool,
        (scripts, about): (Arc<Scripts>, Vec<String>),
        page: PageSecurity,
        group: Option<BroadcastGroup>,
        net: &Arc<Client>,
        starter: Option<Starter>,
    ) -> Result<Arc<Running>, String> {
        let script = lock(&scripts.0).get(version.url.as_str()).cloned().ok_or("its script is lost")?;
        let source = WorkerSource {
            url: version.url.to_string(),
            mime: script.mime,
            source: script.text,
            allow_eval: page.allows_eval() && page.allows_wasm(),
        };
        let begin = Beginning { jitless: JITLESS.load(Ordering::Relaxed), module: version.module, source, about,
            user_agent: net.user_agent().to_owned(), languages: net.languages().to_vec(), shared: false, secure_creator: true };
        let plan = Plan { begin, page: page.clone(), place: place.clone(), group, profile: net.profile().clone() };
        let running = Arc::new(Running {
            version: version.id,
            place: place.clone(),
            worker: Engine::start(plan, starter)?,
            page,
            net: Arc::downgrade(net),
            scripts,
            installs: AtomicBool::new(installs),
            failed: AtomicBool::new(false),
            veiling: AtomicUsize::new(0),
            began: Instant::now(),
            desk: Mutex::default(),
            turn: Condvar::new(),
        });
        let (theirs, hub) = (running.clone(), Arc::downgrade(hub));
        let thread = std::thread::Builder::new().name("service worker keeper".to_owned());
        thread.spawn(lean_sys::same_job(move || theirs.keep(&hub))).map_err(|e| {
            running.end();
            format!("no thread for the worker: {e}")
        })?;
        Ok(running)
    }

    pub fn is_over(&self) -> bool {
        lock(&self.desk).over
    }

    pub fn is_idle(&self) -> bool {
        !lock(&self.desk).has_work()
    }

    pub fn last_used(&self) -> Instant {
        lock(&self.desk).used.unwrap_or(self.began)
    }

    /// Ends it, whatever it does. Never waits. The hub may be locked, so what is `held`,
    /// which can have ports, is left to the thread of [`keep`](Self::keep).
    pub fn end(&self) {
        let desk = &mut *lock(&self.desk);
        desk.over = true;
        desk.queue.clear();
        desk.imports.clear();
        desk.fetches.values().for_each(CancelHandle::cancel);
        desk.veils.clear();
        for event in desk.events.values_mut() {
            event.end.get_or_insert(false);
            event.settled.get_or_insert_with(|| Err("the worker has ended".to_owned()));
        }
        self.worker.terminate();
        self.turn.notify_all();
    }

    /// It is installed: from now on it has the scripts that it has.
    pub fn is_installed(&self) {
        self.installs.store(false, Ordering::Relaxed);
    }

    /// How many notes wait for its script to run, and how many of them are answers and errors.
    #[cfg(test)]
    pub fn waiting(&self) -> (usize, usize, usize) {
        let held = &lock(&self.desk).held;
        let of = |what: &str| held.iter().filter(|n| n.what == what).count();
        (held.len(), of("done"), of("fail"))
    }

    // ----- what it is told -----

    /// Tells it something that is no event.
    pub fn send(&self, note: ServiceNote) {
        let desk = &mut *lock(&self.desk);
        match desk.ran {
            _ if desk.over => {}
            // The thread that hears it ends it, as this has the desk.
            None if self.failed.load(Ordering::Relaxed) => {}
            None => {
                if !desk.hold(note) {
                    self.failed.store(true, Ordering::Relaxed);
                }
            }
            Some(_) => self.worker.send(note),
        }
    }

    /// One focus or new window per click, during its waitUntil lifetime.
    pub(super) fn take_interaction(&self) -> bool {
        let mut desk = lock(&self.desk);
        let Some(event) = desk.events.values_mut().find(|e| {
            e.interaction && e.settled.is_none() && e.began.elapsed() < Duration::from_secs(5)
        }) else {
            return false;
        };
        event.interaction = false;
        true
    }

    /// Begins an event. Its number, unless the worker takes no more. With `read`,
    /// the caller waits for an answer and has to call [`leave`](Self::leave).
    pub fn begin(&self, note: ServiceNote, read: bool) -> Option<u32> {
        self.begin_with_destination(note, read, None)
    }

    pub(super) fn begin_with_destination(&self, mut note: ServiceNote, read: bool, destination: Option<Forward>) -> Option<u32> {
        let desk = &mut *lock(&self.desk);
        let forwarded = destination.and_then(|context| {
            let referrer = match context {
                Forward::Resource("") => return None,
                Forward::Resource(_) => None,
                Forward::Navigation(_) => Some(note.texts.get(7)?.clone()),
            };
            Some(Intercepted { url: note.texts.first()?.clone(), method: note.texts.get(1)?.clone(), context, referrer })
        });
        let carries = weight(&note) + forwarded.as_ref().map_or(0, |r| r.url.len() + r.method.len() + r.referrer.as_ref().map_or(0, String::len));
        let all: usize = desk.events.values().map(|e| e.carries).sum();
        if desk.over || desk.events.len() >= MAX_EVENTS || carries > MAX_CARRIED.saturating_sub(all) {
            return None;
        }
        if desk.ran.is_none() {
            if desk.held.len() >= MAX_EVENTS + 2 * MAX_TOLD || carries > MAX_CARRIED.saturating_sub(desk.begun) {
                return None;
            }
            desk.begun += carries;
        }
        desk.last = desk.last.wrapping_add(1).max(1);
        let id = desk.last;
        desk.used = Some(Instant::now());
        let event = Event { forwarded, interaction: note.what == "notificationclick", began: Instant::now(), read, head: None, piece: None, asked: false, carries, end: None, settled: None };
        desk.events.insert(id, event);
        note.id = id;
        match desk.ran {
            None => desk.held.push(note),
            Some(_) => self.worker.send(note),
        }
        Some(id)
    }

    /// Waits until `look` finds something, the time is over, or nobody wants it.
    fn wait<T>(&self, until: Instant, cancel: Option<&CancelHandle>, mut look: impl FnMut(&mut Desk) -> Option<T>) -> Option<T> {
        let mut desk = lock(&self.desk);
        loop {
            if let Some(found) = look(&mut desk) {
                return Some(found);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || desk.over || cancel.is_some_and(CancelHandle::is_cancelled) {
                return None;
            }
            let nap = if cancel.is_some() { left.min(Duration::from_millis(50)) } else { left };
            desk = match self.turn.wait_timeout(desk, nap) {
                Ok((desk, _)) => desk,
                Err(e) => e.into_inner().0,
            };
        }
    }

    /// Whether its script has run well, and whether it listens to `fetch`.
    pub fn has_run(&self) -> Option<bool> {
        self.wait(self.began + MAX_START, None, |desk| desk.ran.map(|well| (well, desk.hears))).filter(|r| r.0).map(|r| r.1)
    }

    /// Waits for the end of an event.
    pub fn settle(&self, id: u32) -> Result<(), String> {
        let end = self.wait(Instant::now() + MAX_EVENT, None, |desk| match desk.events.get(&id) {
            Some(event) => event.settled.clone(),
            None => Some(Err("the worker has ended".to_owned())),
        });
        self.leave(id);
        end.unwrap_or_else(|| Err("it takes too long".to_owned()))
    }

    /// The start of an answer: `None` if there is none in time or the worker has
    /// ended, and `Some(None)` if it has only an error to give.
    pub fn answer(&self, id: u32, until: Instant, cancel: Option<&CancelHandle>) -> Option<Option<Vec<String>>> {
        self.wait(until, cancel, |desk| {
            let event = desk.events.get_mut(&id)?;
            event.head.take().map(Some).or_else(|| event.settled.is_some().then_some(None))
        })
        .flatten()
    }

    /// More of the body. `None` at its end.
    pub fn piece(&self, id: u32, until: Instant, cancel: Option<&CancelHandle>) -> Option<Result<Vec<u8>, String>> {
        let found = self.wait(until, cancel, |desk| {
            let event = desk.events.get_mut(&id)?;
            if let Some(piece) = event.piece.take() {
                return Some(Some(Ok(piece)));
            }
            if event.end.is_none() && !std::mem::replace(&mut event.asked, true) {
                self.worker.send(ServiceNote::new("more", id, Vec::new()));
            }
            event.end.map(|well| (!well).then(|| Err("the service worker has broken off".to_owned())))
        });
        found.unwrap_or_else(|| Some(Err("the service worker takes too long".to_owned())))
    }

    /// Nobody waits for an answer any more.
    pub fn leave(&self, id: u32) {
        let stops = {
            let desk = &mut *lock(&self.desk);
            desk.used = Some(Instant::now());
            let Some(event) = desk.events.get_mut(&id) else { return };
            event.read = false;
            event.piece = None;
            let stops = event.end.is_none();
            desk.tidy(id);
            stops
        };
        if stops {
            self.send(ServiceNote::new("stop", id, Vec::new()));
        }
    }

    /// An answer that nobody may read, by the number of the request.
    pub fn veil(&self, id: u32) -> Option<Arc<Veil>> {
        lock(&self.desk).veils.iter().find(|(i, _)| *i == id).map(|(_, veil)| veil.clone())
    }

    /// Where an answer came from that it could read, by the number of the
    /// request. The worker chooses the number, so this can be another one of
    /// its answers, but never something that it did not get.
    pub fn source(&self, id: u32) -> Option<Source> {
        lock(&self.desk).sources.iter().find(|(i, _)| *i == id).map(|(_, source)| source.clone())
    }

    fn note_source(&self, id: u32, source: Source) {
        let sources = &mut lock(&self.desk).sources;
        let mut size = source.size() + sources.iter().map(|(_, s)| s.size()).sum::<usize>();
        sources.push_back((id, source));
        while sources.len() > MAX_SOURCES || size > MAX_SOURCES_BYTES {
            let Some((_, old)) = sources.pop_front() else { break };
            size -= old.size();
        }
    }

    // ----- what it reports -----

    fn keep(self: Arc<Self>, hub: &Weak<Hub>) {
        let mut looked = Instant::now();
        loop {
            match self.worker.next(Duration::from_millis(500)) {
                Some(ServiceReport::Ended) => break,
                Some(report) => self.on_report(report, hub),
                None => {}
            }
            if self.failed.load(Ordering::Relaxed) {
                self.end();
            }
            if looked.elapsed() > Duration::from_millis(400) {
                looked = Instant::now();
                if self.should_end() {
                    self.end();
                }
            }
        }
        self.end();
        let held = std::mem::take(&mut lock(&self.desk).held);
        drop(held);
        if let Some(hub) = hub.upgrade() {
            lock(&hub.state).running.retain(|w| !Arc::ptr_eq(w, &self));
            hub.turn.notify_all();
        }
    }

    fn should_end(&self) -> bool {
        if self.net.strong_count() == 0 || self.worker.busy_for().is_some_and(|t| t > MAX_BUSY) {
            return true;
        }
        let desk = &mut *lock(&self.desk);
        for event in desk.events.values_mut().filter(|e| e.settled.is_none() && e.began.elapsed() > MAX_EVENT) {
            event.settled = Some(Err("it takes too long".to_owned()));
            self.turn.notify_all();
        }
        desk.events.retain(|_, e| e.settled.is_none() || e.read);
        if desk.ran.is_none() {
            return self.began.elapsed() > MAX_START;
        }
        !desk.has_work() && desk.used.unwrap_or(self.began).elapsed() > IDLE
    }

    /// Tells the documents what a developer wants to know.
    fn complain(&self, hub: &Weak<Hub>, text: String) {
        let Some(hub) = hub.upgrade() else { return };
        let text: String = text.chars().take(MAX_LOG).collect();
        let state = lock(&hub.state);
        for seat in state.parts.get(&self.place).into_iter().flat_map(|p| &p.seats) {
            seat.post.tell("log", 0, vec![text.clone()]);
        }
    }

    fn on_report(self: &Arc<Self>, report: ServiceReport, hub: &Weak<Hub>) {
        match report {
            ServiceReport::Log(level, text) => {
                if matches!(level, LogLevel::Error) {
                    self.complain(hub, text);
                }
            }
            ServiceReport::Error(error) => self.complain(hub, error.to_string()),
            ServiceReport::Need { kind, url } => self.import(kind, url),
            ServiceReport::Fetch(what) => self.fetch(*what),
            ServiceReport::Abort(id) => {
                let desk = &mut *lock(&self.desk);
                desk.queue.retain(|((request, _), _)| request.id != id);
                if let Some(cancel) = desk.fetches.get(&id) {
                    cancel.cancel();
                }
            }
            ServiceReport::Note(note) => {
                let begins = note.what == "ran" && note.id == 1;
                self.on_note(note, hub);
                let shelf = hub.upgrade().filter(|_| begins).and_then(|hub| hub.shelf(&self.place));
                if shelf.is_some_and(|shelf| shelf.is_unsure()) {
                    self.send(ServiceNote::new("sweep", 0, Vec::new()));
                }
            }
            // Only shared workers have connections.
            ServiceReport::Ended | ServiceReport::Socket(_) => {}
        }
    }

    pub(super) fn on_note(self: &Arc<Self>, note: ServiceNote, hub: &Weak<Hub>) {
        let ServiceNote { what, id, texts, body, parcel } = note;
        let first = texts.first().map_or("", String::as_str);
        match what.as_str() {
            "ran" => {
                let desk = &mut *lock(&self.desk);
                desk.ran = Some(id == 1);
                desk.hears = first == "1";
                desk.used = Some(Instant::now());
                desk.held.drain(..).for_each(|note| self.worker.send(note));
                // One without its script is of no use.
                if id != 1 {
                    self.failed.store(true, Ordering::Relaxed);
                }
            }
            "swept" => {
                if let Some(shelf) = hub.upgrade().and_then(|hub| hub.shelf(&self.place)) {
                    shelf.sweep(&texts);
                }
            }
            "settled" | "pass" | "refuse" | "respond" | "end" | "chunk" => {
                let desk = &mut *lock(&self.desk);
                desk.used = Some(Instant::now());
                let Some(event) = desk.events.get_mut(&id) else {
                    if what == "chunk" {
                        self.worker.send(ServiceNote::new("stop", id, Vec::new()));
                    }
                    return;
                };
                match what.as_str() {
                    "settled" => {
                        let why = || texts.get(1).cloned().unwrap_or_default();
                        event.settled = Some(if first == "1" { Ok(()) } else { Err(why()) });
                        // `respondWith()` counts until the body is complete.
                        event.end.get_or_insert(false);
                    }
                    "pass" => event.head = Some(Some(Vec::new())),
                    "refuse" => event.head = Some(None),
                    "respond" => event.head = Some(Some(texts).filter(|t| t.iter().map(String::len).sum::<usize>() <= MAX_HEAD)),
                    "end" => event.end = Some(first == "1"),
                    _ if event.read && event.asked && body.as_ref().is_some_and(|b| b.len() <= MAX_PIECE) => {
                        event.asked = false;
                        event.piece = body;
                    }
                    // Nobody wants it, or it is more than it may be.
                    _ => {
                        event.end = Some(false);
                        self.worker.send(ServiceNote::new("stop", id, Vec::new()));
                    }
                }
                desk.tidy(id);
            }
            "keep" => {
                let Some(name) = texts.get(1) else { return };
                // One from a cache is copied.
                let own = first.parse().ok().and_then(|id| self.veil(id));
                let Some(hub) = hub.upgrade() else { return };
                // This may take a while. Only the thread of this worker waits for it.
                let kept = hub.shelf(&self.place).is_some_and(|shelf| match own {
                    Some(veil) => shelf.veil(name, &veil),
                    None => shelf.copy_veil(first, name),
                });
                self.send(match kept {
                    true => ServiceNote::new("done", id, Vec::new()),
                    false => ServiceNote::new("fail", id, vec!["QuotaExceededError".into(), "there is no room for the body of the response".into()]),
                });
            }
            _ => {
                if let Some(hub) = hub.upgrade() {
                    hub.told_by(self, &what, id, &texts, parcel);
                }
            }
        }
        self.turn.notify_all();
    }

    /// Gives it a script that it imports: one that it has had since it was
    /// installed, or, until then, a new one.
    fn import(self: &Arc<Self>, kind: WorkerScriptKind, url: String) {
        let found = lock(&self.scripts.0).get(&url).cloned();
        if let Some(script) = found {
            let source = WorkerSource { url: url.clone(), mime: script.mime, source: script.text, allow_eval: false };
            return self.worker.script(kind, url, Ok(source));
        }
        if !self.installs.load(Ordering::Relaxed) {
            return self.worker.script(kind, url, Err("it was not imported when the worker was installed".to_owned()));
        }
        let desk = &mut *lock(&self.desk);
        if desk.over || desk.imported >= MAX_SCRIPTS {
            return self.worker.script(kind, url, Err("the worker imports too much".to_owned()));
        }
        desk.imported += 1;
        desk.imports.push_back((kind, url));
        if desk.importers < MAX_IMPORTERS {
            let own = self.clone();
            let thread = std::thread::Builder::new().name("service worker imports".to_owned());
            if thread.spawn(lean_sys::same_job(move || own.fetch_imports())).is_ok() {
                desk.importers += 1;
            } else if desk.importers == 0 {
                for (kind, url) in desk.imports.drain(..) {
                    self.worker.script(kind, url, Err("there is no thread for it".to_owned()));
                }
            }
        }
    }

    fn fetch_imports(&self) {
        loop {
            let next = {
                let desk = &mut *lock(&self.desk);
                let next = desk.imports.pop_front();
                if next.is_none() {
                    desk.importers -= 1;
                }
                next
            };
            let Some((kind, url)) = next else { return };
            let result = self.fetch_script(kind, &url);
            self.worker.script(kind, url, result);
        }
    }

    fn fetch_script(&self, kind: WorkerScriptKind, url: &str) -> Result<WorkerSource, String> {
        let left = || MAX_SCRIPT.saturating_sub(lock(&self.scripts.0).values().map(|s| s.text.len()).sum());
        let net = self.net.upgrade().ok_or("the browser is closing")?;
        let script = super::jobs::fetch_import(&net, &self.page, kind, url, false, left().max(1))?;
        // Others may have come meanwhile. Once it is installed, there are no more.
        if script.text.len() > left() || !self.installs.load(Ordering::Relaxed) {
            return Err("the worker imports too much".to_owned());
        }
        lock(&self.scripts.0).insert(url.to_owned(), script.clone());
        Ok(WorkerSource { url: url.to_owned(), mime: script.mime, source: script.text, allow_eval: false })
    }

    // ----- its own requests -----

    fn fetch(self: &Arc<Self>, what: (FetchRequest, FetchOptions)) {
        let id = what.0.id;
        let (forward, cancel) = {
            let desk = &mut *lock(&self.desk);
            if desk.over {
                return;
            }
            // A worker does not use a number twice, but one that was taken over could.
            if desk.fetches.contains_key(&id) || desk.queue.iter().any(|((request, _), _)| request.id == id) {
                return;
            }
            // Resolve before queuing or spawning. The event may settle and
            // be removed by tidy before the network thread becomes available.
            let forward = desk.events.get(&what.1.fetch_event)
                .and_then(|event| event.forwarded.as_ref())
                .and_then(|original| original.resolve(&what));
            if desk.fetches.len() >= MAX_FETCHES {
                let bytes: usize = desk.queue.iter().map(|(what, _)| bytes_of(what)).sum();
                if desk.queue.len() < MAX_WAITING && bytes_of(&what) <= MAX_CARRIED.saturating_sub(bytes) {
                    desk.queue.push_back((what, forward));
                } else {
                    self.worker.fetched(id, Err("network error".to_owned()), None, false);
                }
                return;
            }
            let cancel = CancelHandle::new();
            desk.fetches.insert(id, cancel.clone());
            (forward, cancel)
        };
        let own = self.clone();
        let thread = std::thread::Builder::new().name("service worker fetch".to_owned());
        let started = thread.spawn(lean_sys::same_job(move || {
            let mut next = Some((what, forward, cancel));
            while let Some((what, forward, cancel)) = next.take() {
                let id = what.0.id;
                own.fetch_now(what, forward, cancel);
                let desk = &mut *lock(&own.desk);
                desk.fetches.remove(&id);
                next = desk.queue.pop_front().filter(|_| !desk.over).map(|(what, forward)| {
                    let cancel = CancelHandle::new();
                    desk.fetches.insert(what.0.id, cancel.clone());
                    (what, forward, cancel)
                });
            }
        }));
        if started.is_err() {
            lock(&self.desk).fetches.remove(&id);
            self.worker.fetched(id, Err("network error".to_owned()), None, false);
        }
    }

    /// Makes a request under the rules of the worker. What it may not see stays
    /// here, under the number of the request.
    fn fetch_now(&self, (mut request, options): (FetchRequest, FetchOptions), forward: Option<Forward>, cancel: CancelHandle) {
        let id = request.id;
        let fail = || self.worker.fetched(id, Err("network error".to_owned()), None, false);
        let (Some(net), Ok(url)) = (self.net.upgrade(), Url::parse(&request.url)) else { return fail() };
        if self.page.note_options(&mut request, options).is_err() {
            return fail();
        }
        let mut wanted = SubresourceRequest::new(url, Destination::Connect);
        // The metadata never grants navigation privileges. Keep Connect,
        // with the actual worker options for CORS and response filtering.
        match forward {
            Some(Forward::Resource(dest)) => wanted.detail = Some(dest),
            Some(Forward::Navigation(nav)) => wanted.navigation = Some(nav),
            None => {}
        }
        wanted.method = request.method;
        wanted.headers = request.headers;
        wanted.body = request.body.map(String::into_bytes).unwrap_or_default();
        let how = Carriage { cancel: cancel.clone(), ..Carriage::default() };
        let mut veil: Option<Veil> = None;
        let (mut begun, mut cut, mut held) = (false, false, 0);
        let result = stream_subresource(&net, &self.page, &wanted, (FETCH_TIME, MAX_BODY), &how, &mut |part| {
            match part {
                Part::Head(response) if response.tainting == Tainting::Opaque => {
                    let r = response.into_internal();
                    veil = Some(Veil { status: r.status, url: r.final_url, headers: r.headers, body: r.body });
                }
                Part::Head(response) => {
                    let (tainting, redirected) = (response.tainting, response.redirected);
                    let r = response.filtered();
                    self.note_source(id, Source { url: r.final_url.clone(), tainting, redirected, moved: None });
                    begun = true;
                    let info = self.page.take_info(id);
                    let head = FetchResponse { status: r.status, url: r.final_url, headers: r.headers, body: Vec::new() };
                    self.worker.fetched(id, Ok(head), info, true);
                    self.worker.data(id, &r.body);
                }
                Part::Data(data) => match &mut veil {
                    Some(veil) => {
                        let all = self.veiling.fetch_add(data.len(), Ordering::Relaxed);
                        held += data.len();
                        if veil.body.len().saturating_add(data.len()) > MAX_VEIL || all > MAX_VEILING {
                            cut = true;
                            return false;
                        }
                        veil.body.extend_from_slice(data);
                    }
                    None => {
                        self.worker.data(id, data);
                        while self.worker.backlog(id) > ENOUGH && !cancel.is_cancelled() {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                    }
                },
            }
            !cancel.is_cancelled()
        });
        self.veiling.fetch_sub(held, Ordering::Relaxed);
        let info = self.page.take_info(id);
        if begun {
            return self.worker.end(id, result.map_err(|_| "network error".to_owned()));
        }
        // A part of one is as bad as none, but script does not learn of it.
        let mut whole = result.is_ok() && !cut;
        let Some(mut veil) = veil else { return fail() };
        if info.as_ref().is_some_and(|i| i.kind == ResponseKind::OpaqueRedirect) {
            // Its body is for nobody.
            whole = false;
            let mut headers = std::mem::take(&mut veil.headers);
            headers.retain(|(k, _)| ["location", "referrer-policy"].iter().any(|n| k.eq_ignore_ascii_case(n)));
            let url = std::mem::take(&mut veil.url);
            self.note_source(id, Source { url, tainting: Tainting::Basic, redirected: false, moved: Some((veil.status, headers)) });
        }
        if whole && !cancel.is_cancelled() {
            let desk = &mut *lock(&self.desk);
            if !desk.over {
                desk.veils.push_back((id, Arc::new(veil)));
            }
            let mut size: usize = desk.veils.iter().map(|(_, v)| v.body.len()).sum();
            while size > 2 * MAX_VEIL || desk.veils.len() > 256 {
                let Some((_, old)) = desk.veils.pop_front() else { break };
                size -= old.body.len();
            }
        }
        self.worker.fetched(id, Ok(FetchResponse::default()), info, false);
    }
}
