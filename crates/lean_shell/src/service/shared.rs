//! Shared workers: one for all documents of an origin below the same top-level site that
//! ask for the same script with the same name. It ends when the last of them is gone.
//!
//! A document says `shared-connect` with a port ([`Guest::told`]). Which workers it may
//! share follows from its guest's [`Place`] and secure context, never from what it says. A worker runs
//! where service workers do ([`Engine`]): here, or in a process of its own, which gets the
//! port through the browser. Whoever has asked first says by which rules the script is
//! fetched; after that the worker has the policies that came with the script, as a service
//! worker does.
//!
//! A thread for each one hears what it reports. Its notes count for nothing but that its
//! script has run (`ran`); it is not one of those that a [`Hub`] listens to.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use lean_js::{
    BroadcastGroup, FetchCredentials, FetchOptions, FetchRequest, FetchResponse, LogLevel, Parcel, ServiceNote, ServiceReport, ServiceWorker, SocketClose,
    SocketEvent, SocketMessage, SocketOrder, SocketRequest, WorkerRequest, WorkerScriptKind, WorkerSource,
};
use lean_net::{CancelHandle, Client, WebSocket, WsBudget, WsEvent, WsFlushed, WsSendError};
use lean_style::Url;

use super::engine::{Engine, Plan, Starter};
use super::keeper::{bytes_of, ENOUGH, FETCH_TIME, MAX_BODY, MAX_BUSY, MAX_CARRIED, MAX_FETCHES, MAX_IMPORTERS, MAX_LOG, MAX_SCRIPT, MAX_SCRIPTS, MAX_START, MAX_WAITING};
use super::orders::Beginning;
use super::{jobs, lock, Guest, Hub, Place, Post, JITLESS};
use crate::security::{stream_subresource, Carriage, Destination, Origin, PageSecurity, Part, SubresourceRequest, Tainting};

/// Service workers and shared ones that run at a time, in a profile.
pub(super) const MAX_TOGETHER: usize = 12;
/// How many of them may be shared ones, as those are not ended for others, and how many of
/// these the pages of a site may have, with all the frames in them, whoever these are of.
const MAX_SHARED: usize = 10;
const MAX_OF_SITE: usize = 4;
/// Connections of one worker.
const MAX_CLIENTS: usize = 1000;
/// Bytes of the note that brings a port: there is nothing else in it.
const MAX_BROUGHT: usize = 64 << 10;
const MAX_URL: usize = 2 << 20;
const MAX_NAME: usize = 64 << 10;
/// WebSockets of one worker.
const MAX_SOCKETS: usize = 64;

/// `new SharedWorker()` of a document.
#[derive(Clone)]
struct Asker {
    guest: String,
    /// The document's number for it.
    id: u32,
    post: Arc<Post>,
}

impl Asker {
    fn tell(&self, what: &str, texts: Vec<String>) {
        self.post.tell(what, self.id, texts);
    }
}

/// Something that takes a while.
enum Work {
    Fetch(Box<(FetchRequest, FetchOptions)>, CancelHandle),
    Script(WorkerScriptKind, String),
}

/// Requests and imports have threads of their own, so that answers without an end do not
/// hold up a script.
#[derive(Default)]
struct Lane {
    waiting: VecDeque<Work>,
    hands: usize,
}

const FETCHES: usize = 0;
const SCRIPTS: usize = 1;
const HANDS: [usize; 2] = [MAX_FETCHES, MAX_IMPORTERS];

#[derive(Default)]
struct Desk {
    askers: Vec<Asker>,
    /// Ports that came before its script had run.
    held: Vec<ServiceNote>,
    ran: bool,
    over: bool,
    lanes: [Lane; 2],
    fetches: HashMap<u32, CancelHandle>,
    /// Scripts that it has asked for, and their bytes.
    imported: (usize, usize),
}

/// A connection.
struct Line {
    net: WebSocket,
    /// Sizes of the messages that have not left yet, and their sum.
    unsent: VecDeque<usize>,
    unsent_bytes: usize,
    /// Why it has failed. The end of it is still to come.
    error: Option<String>,
}

/// Rings when there is something about a connection.
#[derive(Default)]
struct Rung(Mutex<bool>, Condvar);

impl Rung {
    fn ring(&self) {
        *lock(&self.0) = true;
        self.1.notify_all();
    }

    fn wait(&self, time: Duration) {
        let rung = lock(&self.0);
        let mut rung = match self.1.wait_timeout_while(rung, time, |rung| !*rung) {
            Ok((rung, _)) => rung,
            Err(e) => e.into_inner().0,
        };
        *rung = false;
    }
}

/// A shared worker, from the moment when somebody asks for it.
pub(super) struct Shared {
    pub place: Place,
    secure_creator: bool,
    url: String,
    name: String,
    module: bool,
    credentials: FetchCredentials,
    net: Weak<Client>,
    desk: Mutex<Desk>,
    /// Once its script is there.
    engine: OnceLock<Arc<Engine>>,
    /// Its own rules.
    rules: OnceLock<PageSecurity>,
    lines: Mutex<HashMap<u32, Line>>,
    /// For the thread that sees to them, which is there once there was one.
    rung: Arc<Rung>,
    attended: OnceLock<Arc<WsBudget>>,
}

/// What it is made of.
struct Birth {
    /// The rules of the document that asks first. They must not keep that alive.
    page: PageSecurity,
    url: Url,
    /// If that is a blob of the document.
    text: Option<String>,
    group: Option<BroadcastGroup>,
    starter: Option<Starter>,
}

impl Guest {
    /// `new SharedWorker()`: connects the document to the worker that it may share, or to a
    /// new one. The document hears if that does not run.
    pub(super) fn share(&self, note: ServiceNote, page: &PageSecurity) {
        let ServiceNote { id, texts, body, parcel, .. } = note;
        let asker = Asker { guest: self.id.clone(), id, post: self.post.clone() };
        // It has the port and nothing else.
        let Some(parcel) = parcel.filter(|p| p.ports() == 1 && Parcel::bytes(p) <= MAX_BROUGHT) else { return };
        match self.shared(&asker, &texts, body, page) {
            Ok(worker) => worker.connect(&asker, ServiceNote { parcel: Some(parcel), ..ServiceNote::new("connect", 0, Vec::new()) }),
            Err(why) => asker.tell("shared-error", vec![why]),
        }
    }

    fn shared(&self, asker: &Asker, texts: &[String], body: Option<Vec<u8>>, page: &PageSecurity) -> Result<Arc<Shared>, String> {
        let [script, name, kind, credentials] = texts else { return Err("that is no shared worker".into()) };
        if script.len() > MAX_URL || name.len() > MAX_NAME {
            return Err("its address or its name is too long".into());
        }
        let url = Url::parse(script).map_err(|e| e.to_string())?;
        let (is_blob, home) = match url.scheme() {
            "http" | "https" => (false, Some(url.clone())),
            "blob" => (true, Url::parse(url.path()).ok()),
            _ => (false, None),
        };
        if !home.is_some_and(|home| self.origin.is_origin_of(&home)) {
            return Err("the script has another origin".into());
        }
        let module = kind == "module";
        let script_kind = if module { WorkerScriptKind::Module } else { WorkerScriptKind::Classic };
        page.allows_worker(script_kind, url.as_str())?;
        let credentials = match credentials.as_str() {
            "omit" => FetchCredentials::Omit,
            "include" => FetchCredentials::Include,
            _ => FetchCredentials::SameOrigin,
        };
        let state = &mut *lock(&self.hub.state);
        // Use the browser's record of the document and all its ancestors, even
        // when the connection request came from another process.
        let secure_creator = super::is_eligible(&self.url, self.framing.as_deref());
        for worker in state.shared.iter().filter(|w| {
            w.place == self.place && w.secure_creator == secure_creator && w.url == *script && w.name == *name
        }) {
            if !worker.takes(asker)? {
                continue;
            }
            if worker.module != module || worker.credentials != credentials {
                worker.leave_one(asker);
                return Err("it runs already, with another type or other credentials".into());
            }
            return Ok(worker.clone());
        }
        let text = match body.filter(|_| is_blob) {
            Some(bytes) if bytes.len() > MAX_SCRIPT => return Err("its script is too long".into()),
            Some(bytes) => Some(encoding_rs::UTF_8.decode_with_bom_removal(&bytes).0.into_owned()),
            None if is_blob => return Err("there is no such blob".into()),
            None => None,
        };
        // Those that are ending count: their threads are still there.
        if state.shared.len() >= MAX_SHARED || state.shared.iter().filter(|w| w.place.top() == self.place.top()).count() >= MAX_OF_SITE {
            return Err("too many shared workers run".into());
        }
        state.make_room()?;
        let worker = Arc::new(Shared {
            place: self.place.clone(),
            secure_creator,
            url: script.clone(),
            name: name.clone(),
            module,
            credentials,
            net: state.net.clone(),
            desk: Mutex::new(Desk { askers: vec![asker.clone()], ..Desk::default() }),
            engine: OnceLock::new(),
            rules: OnceLock::new(),
            lines: Mutex::default(),
            rung: Arc::default(),
            attended: OnceLock::new(),
        });
        let birth = Birth { page: page.apart(), url, text, group: lock(&self.group).clone(), starter: state.starter.clone() };
        let (theirs, hub) = (worker.clone(), Arc::downgrade(&self.hub));
        let thread = std::thread::Builder::new().name("shared worker keeper".to_owned());
        thread.spawn(lean_sys::same_job(move || theirs.keep(&hub, birth))).map_err(|e| format!("no thread for the worker: {e}"))?;
        state.shared.push(worker.clone());
        Ok(worker)
    }

    /// The document is gone, and with it those workers that only it had.
    pub(super) fn leave_shared(&self, all: &[Arc<Shared>]) {
        for worker in all.iter().filter(|w| w.place == self.place) {
            worker.leave(&self.id);
        }
    }
}

impl Shared {
    /// Counts one more document, unless it is ending.
    fn takes(&self, asker: &Asker) -> Result<bool, String> {
        let desk = &mut *lock(&self.desk);
        if desk.over {
            return Ok(false);
        }
        if desk.askers.len() >= MAX_CLIENTS {
            return Err("the shared worker has too many connections".into());
        }
        desk.askers.push(asker.clone());
        Ok(true)
    }

    /// Takes the last one back.
    fn leave_one(&self, asker: &Asker) {
        let askers = &mut lock(&self.desk).askers;
        if let Some(i) = askers.iter().rposition(|a| a.guest == asker.guest && a.id == asker.id) {
            askers.remove(i);
        }
    }

    fn leave(&self, guest: &str) {
        let is_last = {
            let desk = &mut *lock(&self.desk);
            desk.askers.retain(|a| a.guest != guest);
            desk.askers.is_empty()
        };
        if is_last {
            self.end();
        }
    }

    /// Gives it a port, now or when its script has run. Not to be called with the hub locked.
    fn connect(&self, asker: &Asker, note: ServiceNote) {
        let mut note = Some(note);
        {
            let desk = &mut *lock(&self.desk);
            if desk.over {
                // Dropped after the lock, as it was there before.
                return;
            }
            if !desk.ran {
                desk.held.extend(note.take());
            }
        }
        if let (Some(note), Some(engine)) = (note, self.engine.get()) {
            engine.send(note);
            asker.tell("shared-ran", Vec::new());
        }
    }

    pub fn is_over(&self) -> bool {
        lock(&self.desk).over
    }

    /// Ends it, whatever it does. Never waits. The hub may be locked, so the ports that wait
    /// are left to the thread of [`keep`](Self::keep).
    pub fn end(&self) {
        {
            let desk = &mut *lock(&self.desk);
            desk.over = true;
            desk.fetches.values().for_each(CancelHandle::cancel);
            desk.lanes.iter_mut().for_each(|lane| lane.waiting.clear());
        }
        if let Some(engine) = self.engine.get() {
            engine.terminate();
        }
        self.rung.ring();
    }

    // ----- its thread -----

    fn keep(self: Arc<Self>, hub: &Weak<Hub>, birth: Birth) {
        let done = self.begin(birth).and_then(|engine| self.attend(&engine));
        if let Err(why) = done {
            // At once, so that nobody comes who does not hear of it.
            let askers = {
                let desk = &mut *lock(&self.desk);
                desk.over = true;
                std::mem::take(&mut desk.askers)
            };
            askers.iter().for_each(|a| a.tell("shared-error", vec![why.clone()]));
        }
        self.end();
        let held = std::mem::take(&mut lock(&self.desk).held);
        drop(held);
        if let Some(hub) = hub.upgrade() {
            lock(&hub.state).shared.retain(|w| !Arc::ptr_eq(w, &self));
        }
    }

    /// Fetches the script and starts it.
    fn begin(&self, birth: Birth) -> Result<Arc<Engine>, String> {
        let Birth { page, url, text, group, starter } = birth;
        let gone = || "the browser is closing".to_owned();
        let (source, rules) = match text {
            // It has the policies of the document that has made it.
            Some(source) => {
                let allow_eval = page.allows_eval() && page.allows_wasm();
                (WorkerSource { url: url.to_string(), mime: "text/javascript".into(), source, allow_eval }, page)
            }
            None => {
                let net = self.net.upgrade().ok_or_else(gone)?;
                let kind = if self.module { WorkerScriptKind::Module } else { WorkerScriptKind::Classic };
                let request = self.request(kind, url, page.url());
                let response = jobs::fetch(&net, &page, &request, false, true, MAX_SCRIPT)?;
                let at = Url::parse(response.final_url()).map_err(|e| e.to_string())?;
                if Origin::of(&at) != *page.origin() {
                    return Err("the script came from another origin".into());
                }
                let (script, headers) = jobs::text_of(response)?;
                let rules = PageSecurity::of_service(&at, &headers, page.space(), page.framing());
                if ["allow-scripts", "allow-same-origin"].iter().any(|a| rules.is_sandboxed(a)) {
                    return Err("its Content-Security-Policy puts it into a sandbox".into());
                }
                let allow_eval = rules.allows_eval() && rules.allows_wasm();
                (WorkerSource { url: at.to_string(), mime: script.mime, source: script.text, allow_eval }, rules)
            }
        };
        if self.is_over() {
            return Err("nobody wants it any more".into());
        }
        let net = self.net.upgrade().ok_or_else(gone)?;
        let begin = Beginning {
            jitless: JITLESS.load(Ordering::Relaxed),
            module: self.module,
            source,
            about: vec![self.name.clone()],
            user_agent: net.user_agent().to_owned(),
            languages: net.languages().to_vec(),
            shared: true,
            secure_creator: self.secure_creator,
        };
        let plan = Plan { begin, page: rules.clone(), place: self.place.clone(), group, profile: net.profile().clone() };
        let _ = self.rules.set(rules);
        let engine = Arc::new(Engine::start(plan, starter)?);
        let _ = self.engine.set(engine.clone());
        // Whoever has ended it meanwhile did not find it.
        if self.is_over() {
            engine.terminate();
        }
        Ok(engine)
    }

    fn request(&self, kind: WorkerScriptKind, url: Url, referrer: &Url) -> SubresourceRequest {
        let request = WorkerRequest {
            id: 0,
            worker: 0,
            kind,
            url: url.to_string(),
            referrer: referrer.to_string(),
            credentials: self.credentials,
            known: false,
        };
        let mut wanted = PageSecurity::worker_request(&request, url);
        if wanted.destination == Destination::Worker {
            wanted.detail = Some("sharedworker");
        }
        wanted
    }

    /// Hears it until it ends. The error is why its script does not run.
    fn attend(self: &Arc<Self>, engine: &Arc<Engine>) -> Result<(), String> {
        let began = Instant::now();
        let (mut ran, mut broken) = (false, None);
        loop {
            match engine.next(Duration::from_millis(500)) {
                Some(ServiceReport::Ended) if ran || self.is_over() => return Ok(()),
                Some(ServiceReport::Ended) => return Err("it ended before its script had run".into()),
                Some(ServiceReport::Log(LogLevel::Error, text)) => self.complain(&text),
                Some(ServiceReport::Log(..)) | None => {}
                Some(ServiceReport::Error(error)) => {
                    let why = error.to_string();
                    self.complain(&why);
                    // Script that throws has run; what is no script, or lacks a module, has not.
                    if !ran && error.kind == lean_js::JsErrorKind::Compile {
                        broken = Some(why);
                    }
                }
                Some(ServiceReport::Note(note)) => {
                    if note.what == "ran" && !ran {
                        if let Some(why) = broken.take().filter(|_| note.id == 0) {
                            return Err(why);
                        }
                        ran = true;
                        self.runs(engine);
                    }
                }
                Some(ServiceReport::Fetch(what)) => self.fetch(engine, what),
                Some(ServiceReport::Abort(id)) => self.abort(id),
                Some(ServiceReport::Need { kind, url }) => self.import(engine, kind, url),
                Some(ServiceReport::Socket(order)) => self.on_socket(engine, order),
            }
            if self.is_over() || self.net.strong_count() == 0 {
                return Ok(());
            }
            if !ran && began.elapsed() > MAX_START {
                return Err("its script takes too long".into());
            }
            // Nobody gets an answer from it, and others want its place.
            if engine.busy_for().is_some_and(|time| time > MAX_BUSY) {
                return Err("it has run for too long without a break".into());
            }
        }
    }

    /// Its script has run: now it can hear of its documents.
    fn runs(&self, engine: &Engine) {
        let (held, askers) = {
            let desk = &mut *lock(&self.desk);
            desk.ran = true;
            (std::mem::take(&mut desk.held), desk.askers.clone())
        };
        held.into_iter().for_each(|note| engine.send(note));
        askers.iter().for_each(|a| a.tell("shared-ran", Vec::new()));
    }

    /// Tells its documents what a developer wants to know.
    fn complain(&self, text: &str) {
        let text: String = text.chars().take(MAX_LOG).collect();
        let mut told: Vec<&str> = Vec::new();
        let desk = lock(&self.desk);
        for asker in &desk.askers {
            if !told.contains(&asker.guest.as_str()) {
                told.push(&asker.guest);
                asker.tell("shared-log", vec![text.clone()]);
            }
        }
    }

    // ----- its requests -----

    /// Has something done as soon as there is a thread for it.
    fn send_out(self: &Arc<Self>, engine: &Arc<Engine>, which: usize, work: Work) {
        let refused = {
            let desk = &mut *lock(&self.desk);
            if desk.over {
                return;
            }
            let lane = &mut desk.lanes[which];
            let size = |work: &Work| match work {
                Work::Fetch(what, _) => bytes_of(what),
                Work::Script(..) => 0,
            };
            let bytes: usize = lane.waiting.iter().map(size).sum();
            if lane.waiting.len() >= MAX_WAITING || size(&work) > MAX_CARRIED.saturating_sub(bytes) {
                Some(work)
            } else {
                lane.waiting.push_back(work);
                if lane.hands < HANDS[which] {
                    let (own, engine) = (self.clone(), engine.clone());
                    let thread = std::thread::Builder::new().name("shared worker fetch".to_owned());
                    if thread.spawn(lean_sys::same_job(move || own.work(&engine, which))).is_ok() {
                        lane.hands += 1;
                    }
                }
                if lane.hands == 0 { lane.waiting.pop_back() } else { None }
            }
        };
        match refused {
            Some(Work::Fetch(what, _)) => {
                lock(&self.desk).fetches.remove(&what.0.id);
                engine.fetched(what.0.id, Err("network error".to_owned()), None, false);
            }
            Some(Work::Script(kind, url)) => engine.script(kind, url, Err("there is no room for it".to_owned())),
            None => {}
        }
    }

    fn work(&self, engine: &Engine, which: usize) {
        loop {
            let next = {
                let lane = &mut lock(&self.desk).lanes[which];
                let next = lane.waiting.pop_front();
                if next.is_none() {
                    lane.hands -= 1;
                }
                next
            };
            match next {
                Some(Work::Fetch(what, cancel)) => {
                    let id = what.0.id;
                    self.fetch_now(engine, *what, cancel);
                    lock(&self.desk).fetches.remove(&id);
                }
                Some(Work::Script(kind, url)) => {
                    let result = self.fetch_script(kind, &url);
                    engine.script(kind, url, result);
                }
                None => return,
            }
        }
    }

    fn import(self: &Arc<Self>, engine: &Arc<Engine>, kind: WorkerScriptKind, url: String) {
        let too_many = {
            let desk = &mut *lock(&self.desk);
            desk.imported.0 += 1;
            desk.imported.0 > MAX_SCRIPTS
        };
        if too_many {
            return engine.script(kind, url, Err("the worker imports too much".to_owned()));
        }
        self.send_out(engine, SCRIPTS, Work::Script(kind, url));
    }

    fn fetch_script(&self, kind: WorkerScriptKind, url: &str) -> Result<WorkerSource, String> {
        let left = || MAX_SCRIPT.saturating_sub(lock(&self.desk).imported.1);
        let (net, rules) = self.net.upgrade().zip(self.rules.get()).ok_or("the browser is closing")?;
        let request = self.request(kind, Url::parse(url).map_err(|e| e.to_string())?, rules.url());
        let response = jobs::fetch(&net, rules, &request, false, true, left().max(1))?;
        let at = response.final_url().to_owned();
        let (script, _) = jobs::text_of(response)?;
        // Others may have come meanwhile.
        if script.text.len() > left() {
            return Err("the worker imports too much".to_owned());
        }
        lock(&self.desk).imported.1 += script.text.len();
        Ok(WorkerSource { url: at, mime: script.mime, source: script.text, allow_eval: false })
    }

    fn fetch(self: &Arc<Self>, engine: &Arc<Engine>, what: Box<(FetchRequest, FetchOptions)>) {
        let cancel = CancelHandle::new();
        {
            let fetches = &mut lock(&self.desk).fetches;
            // A worker does not use a number twice, but one that was taken over could.
            if fetches.contains_key(&what.0.id) {
                return;
            }
            fetches.insert(what.0.id, cancel.clone());
        }
        self.send_out(engine, FETCHES, Work::Fetch(what, cancel));
    }

    fn abort(&self, id: u32) {
        let desk = &mut *lock(&self.desk);
        desk.lanes[FETCHES].waiting.retain(|work| !matches!(work, Work::Fetch(what, _) if what.0.id == id));
        // One that runs takes itself off the list.
        if let Some(cancel) = desk.fetches.get(&id) {
            cancel.cancel();
        }
    }

    /// Makes a request under the rules of the worker, as for a service worker.
    fn fetch_now(&self, engine: &Engine, (mut request, options): (FetchRequest, FetchOptions), cancel: CancelHandle) {
        let id = request.id;
        let fail = || engine.fetched(id, Err("network error".to_owned()), None, false);
        let (Some(net), Some(rules), Ok(url)) = (self.net.upgrade(), self.rules.get(), Url::parse(&request.url)) else { return fail() };
        if cancel.is_cancelled() || rules.note_options(&mut request, options).is_err() {
            return fail();
        }
        let mut wanted = SubresourceRequest::new(url, Destination::Connect);
        wanted.method = request.method;
        wanted.headers = request.headers;
        wanted.body = request.body.map(String::into_bytes).unwrap_or_default();
        let how = Carriage { cancel: cancel.clone(), ..Carriage::default() };
        let (mut begun, mut opaque) = (false, false);
        let result = stream_subresource(&net, rules, &wanted, (FETCH_TIME, MAX_BODY), &how, &mut |part| {
            match part {
                // Nobody may see more of it than that it came.
                Part::Head(response) if response.tainting == Tainting::Opaque => opaque = true,
                Part::Head(response) => {
                    let r = response.filtered();
                    begun = true;
                    let head = FetchResponse { status: r.status, url: r.final_url, headers: r.headers, body: Vec::new() };
                    engine.fetched(id, Ok(head), rules.take_info(id), true);
                    engine.data(id, &r.body);
                }
                Part::Data(data) if begun => {
                    engine.data(id, data);
                    while engine.backlog(id) > ENOUGH && !cancel.is_cancelled() {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                Part::Data(_) => {}
            }
            !cancel.is_cancelled()
        });
        let info = rules.take_info(id);
        if begun {
            engine.end(id, result.map_err(|_| "network error".to_owned()));
        } else if opaque {
            engine.fetched(id, Ok(FetchResponse::default()), info, false);
        } else {
            fail();
        }
    }

    // ----- its connections -----

    fn on_socket(self: &Arc<Self>, engine: &Arc<Engine>, order: SocketOrder) {
        match order {
            SocketOrder::Open(request) => {
                let id = request.id;
                if let Err(why) = self.open_socket(engine, request) {
                    engine.socket(id, SocketEvent::Failed(why));
                }
            }
            SocketOrder::Send(id, message) => {
                let lines = &mut *lock(&self.lines);
                let Some(line) = lines.get_mut(&id) else { return };
                let sent = match &message {
                    SocketMessage::Text(text) => line.net.send_text(text),
                    SocketMessage::Binary(bytes) => line.net.send_binary(bytes),
                };
                if sent == Err(WsSendError::QueueFull) {
                    lines.remove(&id);
                    return engine.socket(id, SocketEvent::Failed("more waits to be sent than is allowed".to_owned()));
                }
                line.unsent.push_back(message.len());
                line.unsent_bytes += message.len();
            }
            SocketOrder::Close(id, code, reason) => {
                if let Some(line) = lock(&self.lines).get(&id) {
                    if line.net.close(code, &reason).is_err() {
                        let _ = line.net.close(None, "");
                    }
                }
            }
            SocketOrder::Drop(id) => drop(lock(&self.lines).remove(&id)),
        }
    }

    fn open_socket(self: &Arc<Self>, engine: &Arc<Engine>, request: SocketRequest) -> Result<(), String> {
        let (net, rules) = self.net.upgrade().zip(self.rules.get()).ok_or("the browser is closing")?;
        let budget = match self.attended.get() {
            Some(budget) => budget.clone(),
            None => {
                let (own, theirs) = (self.clone(), engine.clone());
                let thread = std::thread::Builder::new().name("shared worker sockets".to_owned());
                thread.spawn(lean_sys::same_job(move || own.read_sockets(&theirs))).map_err(|e| e.to_string())?;
                self.attended.get_or_init(|| WsBudget::of_page(0)).clone()
            }
        };
        {
            let lines = lock(&self.lines);
            if lines.len() >= MAX_SOCKETS || lines.contains_key(&request.id) {
                return Err("the worker has too many connections".into());
            }
        }
        let mut wanted = rules.socket_request(net.profile(), &request.url, request.protocols)?;
        let (rung, left) = (self.rung.clone(), self.rung.clone());
        wanted.budget = Some(budget);
        wanted.on_flushed = Some(WsFlushed(Arc::new(move |_| left.ring())));
        let socket = net.websocket(wanted, Some(Arc::new(move || rung.ring()))).map_err(|e| e.to_string())?;
        lock(&self.lines).insert(request.id, Line { net: socket, unsent: VecDeque::new(), unsent_bytes: 0, error: None });
        // Something may have come before it was there.
        self.rung.ring();
        Ok(())
    }

    /// The thread that passes on what comes, until the worker ends.
    fn read_sockets(&self, engine: &Engine) {
        let mut is_behind = false;
        loop {
            self.rung.wait(if is_behind { Duration::from_millis(5) } else { Duration::from_secs(10) });
            let lines = &mut *lock(&self.lines);
            if self.is_over() {
                return lines.clear();
            }
            is_behind = false;
            lines.retain(|id, line| {
                let left = line.net.buffered_amount();
                let mut sent = 0;
                while line.unsent.front().is_some_and(|first| line.unsent_bytes - first >= left) {
                    line.unsent_bytes -= line.unsent.pop_front().unwrap_or(0);
                    sent += 1;
                }
                if sent > 0 {
                    engine.socket(*id, SocketEvent::Sent(sent));
                }
                loop {
                    // While script has so much to read, the server has to wait.
                    if engine.backlog(ServiceWorker::socket_key(*id)) >= ENOUGH {
                        is_behind = true;
                        return true;
                    }
                    let Some(event) = line.net.try_recv() else { return true };
                    let event = match event {
                        WsEvent::Open { protocol, extensions, .. } => SocketEvent::Opened { protocol, extensions },
                        WsEvent::Text(text) => SocketEvent::Message(SocketMessage::Text(text)),
                        WsEvent::Binary(bytes) => SocketEvent::Message(SocketMessage::Binary(bytes)),
                        WsEvent::Error(e) => {
                            line.error = Some(e.to_string());
                            continue;
                        }
                        WsEvent::Closed { code, reason, was_clean } => match line.error.take() {
                            Some(why) => SocketEvent::Failed(why),
                            None if !was_clean => SocketEvent::Failed("the connection was lost".to_owned()),
                            None => SocketEvent::Closed(SocketClose { code: Some(code).filter(|c| *c != 1005), reason }),
                        },
                    };
                    let is_last = event.is_last();
                    engine.socket(*id, event);
                    if is_last {
                        return false;
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use lean_js::ParcelRoom;
    use lean_net::{ClientConfig, Profile};

    use super::*;
    use crate::security::Embedding;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    fn client() -> Arc<Client> {
        Arc::new(Client::new(ClientConfig { profile: Some(Profile::ephemeral()), ..ClientConfig::default() }))
    }

    fn document(c: &Arc<Client>, at: &str, top: Option<&str>) -> PageSecurity {
        let page = match top {
            None => PageSecurity::new(&url(at), &[], None),
            Some(top) => Embedding::new(&PageSecurity::new(&url(top), &[], None), None).document(&url(at), &[], None),
        };
        crate::service::welcome(c, &page, false);
        page
    }

    /// Has a document ask for a worker made of a blob.
    fn ask(page: &PageSecurity, id: u32, at: &str, name: &str, kind: &str, script: &str) {
        let parcel = ParcelRoom::default().parcel(Vec::new(), Vec::new(), &[1]);
        let texts = [at, name, kind, "same-origin"].map(str::to_owned).into();
        let note = ServiceNote { parcel, body: Some(script.as_bytes().to_vec()), ..ServiceNote::new("shared-connect", id, texts) };
        page.guest().unwrap().told(note, page).unwrap();
    }

    fn hears(page: &PageSecurity) -> (String, u32) {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(note) = page.service_news().into_iter().find(|n| n.what != "shared-log") {
                return (note.what, note.id);
            }
            assert!(Instant::now() < end, "nothing is said");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn all(page: &PageSecurity) -> Vec<Arc<Shared>> {
        lock(&page.guest().unwrap().hub.state).shared.iter().filter(|w| !w.is_over()).cloned().collect()
    }

    const AT: &str = "blob:http://a.test/1";

    /// None of these is a secure document, which shared workers do not need.
    #[test]
    fn one_is_shared_by_place_address_and_name() {
        let c = client();
        let [one, two] = [(); 2].map(|()| document(&c, "http://a.test/", None));
        ask(&one, 1, AT, "n", "classic", "0");
        assert_eq!(hears(&one), ("shared-ran".into(), 1));
        ask(&two, 7, AT, "n", "classic", "0");
        assert_eq!(hears(&two), ("shared-ran".into(), 7));
        assert_eq!(all(&one).len(), 1);
        ask(&two, 8, AT, "other", "classic", "0");
        assert_eq!((hears(&two).0.as_str(), all(&one).len()), ("shared-ran", 2));
        // The same origin below another site.
        let framed = document(&c, "http://a.test/", Some("http://top.test/"));
        ask(&framed, 1, AT, "n", "classic", "0");
        assert_eq!((hears(&framed).0.as_str(), all(&one).len()), ("shared-ran", 3));
        // Not with another type, nor one of others.
        ask(&two, 9, AT, "n", "module", "0");
        assert_eq!(hears(&two), ("shared-error".into(), 9));
        ask(&two, 10, "blob:http://b.test/1", "n", "classic", "0");
        assert_eq!(hears(&two), ("shared-error".into(), 10));
        // It stays until its last document is gone.
        let first = all(&one).remove(0);
        drop(one);
        assert!(!first.is_over());
        drop(two);
        assert!(first.is_over());
        assert_eq!(all(&framed).len(), 1);
    }

    #[test]
    fn what_is_no_script_is_an_error_and_what_throws_is_not() {
        let c = client();
        let page = document(&c, "http://a.test/", None);
        ask(&page, 1, AT, "", "classic", "this is none");
        assert_eq!(hears(&page), ("shared-error".into(), 1));
        ask(&page, 2, AT, "", "classic", "throw new Error('no')");
        assert_eq!(hears(&page), ("shared-ran".into(), 2));
    }

    #[test]
    fn there_are_only_so_many() {
        let c = client();
        let page = document(&c, "http://a.test/", None);
        for i in 1..MAX_OF_SITE as u32 {
            ask(&page, i, AT, &i.to_string(), "classic", "0");
            assert_eq!(hears(&page), ("shared-ran".into(), i));
        }
        // A frame of another site takes from the same, and so does the next one.
        const OTHER: &str = "blob:http://b.test/1";
        let framed = document(&c, "http://b.test/", Some("http://a.test/"));
        ask(&framed, 1, OTHER, "", "classic", "0");
        assert_eq!(hears(&framed), ("shared-ran".into(), 1));
        for (page, at) in [(&page, AT), (&framed, OTHER), (&document(&c, "http://c.test/", Some("http://a.test/")), "blob:http://c.test/1")] {
            ask(page, 99, at, "one more", "classic", "0");
            assert_eq!(hears(page), ("shared-error".into(), 99));
        }
        // What is there may still be shared, and other pages have their own.
        ask(&page, 50, AT, "1", "classic", "0");
        assert_eq!(hears(&page), ("shared-ran".into(), 50));
        let other = document(&c, "http://b.test/", None);
        ask(&other, 1, OTHER, "", "classic", "0");
        assert_eq!(hears(&other), ("shared-ran".into(), 1));
    }

    #[test]
    fn one_that_never_rests_is_ended() {
        let c = client();
        let [at_once, later] = [(); 2].map(|()| document(&c, "http://a.test/", None));
        ask(&at_once, 1, AT, "at once", "classic", "for (;;);");
        ask(&later, 1, AT, "later", "classic", "setTimeout(() => { for (;;); }, 50)");
        assert_eq!(hears(&later), ("shared-ran".into(), 1));
        assert_eq!(hears(&at_once), ("shared-error".into(), 1));
        assert_eq!(hears(&later), ("shared-error".into(), 1));
        assert!(all(&later).is_empty());
        // There is a new one for whoever asks again.
        ask(&later, 2, AT, "later", "classic", "0");
        assert_eq!(hears(&later), ("shared-ran".into(), 2));
    }
}
