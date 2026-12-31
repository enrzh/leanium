//! Where the script of a service worker, or a shared one, runs: in this process, or, if pages have
//! processes of their own, in one like theirs. That is started by whoever starts those
//! (a [`Starter`]); what goes to and fro is in `orders`.
//!
//! In the browser, [`Engine`] never waits for a process: orders queue, and a thread
//! starts the process, sends them and ends it. What the process says is no more than
//! what a service worker says in one process, and `keeper` judges it the same way; its
//! databases and channels are asked for like those of a page, with the browser's record
//! of the worker.
//!
//! In the process, [`work`] has the worker and passes on both ways. It has no network:
//! what the worker fetches or imports is a report, and the browser does it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use lean_ipc::frame_want::FIRST;
use lean_ipc::serve::Piece;
use lean_js::{BroadcastGroup, FetchResponse, ParcelRoom, ResponseInfo, ServiceNote, ServiceReport, ServiceStart, ServiceWorker, SocketEvent, SocketOrder, WorkerScriptKind, WorkerSource};
use lean_net::{Client, ClientConfig, Profile};

use super::orders::{Beginning, Order, Report};
use super::{keeper, lock, Place};
use crate::far::notes::{in_pieces, Coming};
use crate::security::{Documents, Judge, PageSecurity};

/// Most bytes of orders that wait. A process that takes so few is ended.
const MAX_QUEUED: usize = 256 << 20;
/// What an order counts for besides its bytes.
const EACH: usize = 64;
/// Pieces of reports that wait. Then the process is not read any more.
const MAX_REPORTS: usize = 128;
/// How often the process says whether script runs. One that is silent for longer is taken
/// for busy.
const BEAT: Duration = Duration::from_secs(1);

/// Starts a process for a service worker and serves it until it ends or [`Workshop::next`]
/// returns `None`. On a thread of its own.
pub type Starter = Arc<dyn Fn(Workshop) -> Result<(), String> + Send + Sync>;

/// Ends it as soon as somebody wants that.
#[derive(Default)]
struct Over(AtomicBool);

impl Over {
    fn is_set(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// What the process of a service worker is to do.
pub struct Workshop {
    documents: Arc<Documents>,
    orders: mpsc::Receiver<Option<Vec<u8>>>,
    waiting: Arc<AtomicUsize>,
    reports: Option<mpsc::SyncSender<Piece>>,
    over: Arc<Over>,
}

impl Workshop {
    /// The browser's record: there is one document, which is the worker.
    pub fn documents(&self) -> &Arc<Documents> {
        &self.documents
    }

    /// Has the next orders sent, in pieces. Waits for them. `false` if the process is to
    /// end, or `send` says that it is gone.
    pub fn next(&self, send: impl FnMut(Piece) -> bool) -> bool {
        let Ok(Some(bytes)) = self.orders.recv() else { return false };
        let sent = !self.is_over() && in_pieces(&bytes, send);
        self.waiting.fetch_sub(bytes.len() + EACH, Ordering::AcqRel);
        sent
    }

    /// Whether the process is to end at once.
    pub fn is_over(&self) -> bool {
        self.over.is_set()
    }

    /// For the thread that hears the process. The first one gets it. The worker counts as
    /// ended once it is dropped.
    pub fn reports(&mut self) -> Option<Reports> {
        Some(Reports { to: self.reports.take()?, over: self.over.clone() })
    }
}

/// Takes what the process reports.
pub struct Reports {
    to: mpsc::SyncSender<Piece>,
    over: Arc<Over>,
}

impl Reports {
    /// Waits for room. `false` if nobody listens any more.
    pub fn take(&self, mut piece: Piece) -> bool {
        loop {
            match self.to.try_send(piece) {
                Ok(()) => return true,
                Err(mpsc::TrySendError::Disconnected(_)) => return false,
                Err(mpsc::TrySendError::Full(_)) if self.over.is_set() => return false,
                Err(mpsc::TrySendError::Full(back)) => piece = back,
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// What is known of the process by what it says.
struct Seen {
    heard: Instant,
    /// Since when script runs.
    busy: Option<Instant>,
}

/// Counts an event of a WebSocket among what is arriving, see [`ServiceWorker::socket`].
fn count(bodies: &mut HashMap<u32, (u64, u64)>, id: u32, event: &SocketEvent) {
    let key = ServiceWorker::socket_key(id);
    match event {
        SocketEvent::Opened { .. } => {
            bodies.insert(key, (0, 0));
        }
        SocketEvent::Message(message) => {
            if let Some(body) = bodies.get_mut(&key) {
                body.0 += message.cost() as u64;
            }
        }
        SocketEvent::Sent(_) => {}
        SocketEvent::Closed(_) | SocketEvent::Failed(_) => {
            bodies.remove(&key);
        }
    }
}

/// The way to such a process.
struct Orders {
    queue: mpsc::Sender<Option<Vec<u8>>>,
    waiting: Arc<AtomicUsize>,
    over: Arc<Over>,
}

impl Orders {
    /// Never waits.
    fn push(&self, order: Order, room: &ParcelRoom) {
        // What waits in the ports of a note follows it, when `_given` is dropped.
        let Some((bytes, _given)) = order.pack(room) else { return };
        let size = bytes.len() + EACH;
        let all = self.waiting.fetch_add(size, Ordering::AcqRel).saturating_add(size);
        if all > MAX_QUEUED {
            self.end();
        }
        if !self.over.is_set() {
            let _ = self.queue.send(Some(bytes));
        }
    }

    fn end(&self) {
        // Once is enough: nobody may be there to take them.
        if !self.over.0.swap(true, Ordering::AcqRel) {
            let _ = self.queue.send(None);
        }
    }
}

/// A worker in another process.
pub(super) struct Far {
    orders: Arc<Orders>,
    reports: Mutex<(mpsc::Receiver<Piece>, Coming)>,
    seen: Mutex<Seen>,
    /// Bytes of the bodies that are arriving: those that were sent, and those that script
    /// has read.
    bodies: Mutex<HashMap<u32, (u64, u64)>>,
    /// With the ports that it has with documents and other workers.
    room: ParcelRoom,
}

/// Where a worker runs.
pub(super) enum Engine {
    Here(ServiceWorker),
    Far(Far),
}

/// What a worker is made of, wherever that is.
pub(super) struct Plan {
    pub begin: Beginning,
    pub page: PageSecurity,
    pub place: Place,
    pub group: Option<BroadcastGroup>,
    pub profile: Profile,
}

impl Far {
    fn start(plan: Plan, start: Starter) -> Result<Far, String> {
        // The databases and channels go by this record.
        if plan.page.origin().is_opaque() || plan.page.origin().to_string() != plan.place.origin || plan.page.cache_site() != plan.place.site {
            return Err("the worker is not one of its site".into());
        }
        let (orders, queue) = mpsc::channel();
        let (reports, from) = mpsc::sync_channel(MAX_REPORTS);
        let (waiting, over) = (Arc::<AtomicUsize>::default(), Arc::<Over>::default());
        let orders = Arc::new(Orders { queue: orders, waiting: waiting.clone(), over: over.clone() });
        let to = orders.clone();
        let far = Far {
            orders,
            reports: Mutex::new((from, Coming::default())),
            seen: Mutex::new(Seen { heard: Instant::now(), busy: None }),
            bodies: Mutex::default(),
            room: ParcelRoom::default().with_ports(false, move |room, note| to.push(Order::Note(note), room)),
        };
        far.push(Order::Begin(plan.begin));
        let (page, profile) = (plan.page.apart(), plan.profile);
        let run = move || {
            // A client of its own: the one of the pages is gone with the profile, and that
            // ends the worker. This one makes no requests.
            let client = Arc::new(Client::new(ClientConfig { profile: Some(profile), ..ClientConfig::default() }));
            let documents = Arc::new(Documents::new(Judge { security: page, client }));
            let workshop = Workshop { documents, orders: queue, waiting, reports: Some(reports), over };
            if let Err(why) = start(workshop) {
                eprintln!("leanium: note: a service worker has no process: {why}");
            }
        };
        let thread = std::thread::Builder::new().name("service worker process".to_owned());
        thread.spawn(lean_sys::same_job(run)).map_err(|e| format!("no thread for the worker: {e}"))?;
        Ok(far)
    }

    /// Never waits.
    fn push(&self, order: Order) {
        self.orders.push(order, &self.room);
    }

    fn end(&self) {
        self.orders.end();
    }

    /// As [`ServiceWorker::next`].
    fn next(&self, time: Duration) -> Option<ServiceReport> {
        let until = Instant::now() + time;
        let (from, coming) = &mut *lock(&self.reports);
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            let piece = match from.recv_timeout(left) {
                Ok(piece) => piece,
                Err(mpsc::RecvTimeoutError::Timeout) => return None,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Some(ServiceReport::Ended),
            };
            lock(&self.seen).heard = Instant::now();
            let report = match coming.take(piece) {
                Ok(None) => continue,
                Ok(Some(bytes)) => Report::unpack(&bytes, &self.room),
                Err(why) => Err(why),
            };
            match report {
                Ok(Some(Report::Service(report))) => {
                    if let ServiceReport::Socket(SocketOrder::Drop(id)) = &report {
                        lock(&self.bodies).remove(&ServiceWorker::socket_key(*id));
                    }
                    return Some(report);
                }
                Ok(Some(Report::Taken(id, bytes))) => {
                    if let Some(body) = lock(&self.bodies).get_mut(&id) {
                        body.1 = bytes.min(body.0);
                    }
                }
                Ok(Some(Report::Busy(time))) => {
                    let since = Instant::now().checked_sub(Duration::from_millis(time.into()));
                    lock(&self.seen).busy = since.filter(|_| time > 0);
                }
                // A message that there is no room for.
                Ok(None) => {}
                Err(why) => {
                    eprintln!("leanium: note: the process of a service worker is not heard any more: {why}");
                    self.end();
                    return Some(ServiceReport::Ended);
                }
            }
        }
    }

    fn busy_for(&self) -> Option<Duration> {
        let seen = lock(&self.seen);
        let silent = Some(seen.heard.elapsed()).filter(|t| *t > 3 * BEAT);
        seen.busy.map(|since| since.elapsed()).max(silent)
    }

    fn backlog(&self, id: u32) -> usize {
        lock(&self.bodies).get(&id).map_or(0, |(sent, taken)| usize::try_from(sent.saturating_sub(*taken)).unwrap_or(usize::MAX))
    }
}

impl Drop for Far {
    fn drop(&mut self) {
        self.end();
    }
}

impl Engine {
    /// Never waits for a process. With a `starter` the worker gets one.
    pub fn start(plan: Plan, starter: Option<Starter>) -> Result<Engine, String> {
        if let Some(starter) = starter {
            return Far::start(plan, starter).map(Engine::Far);
        }
        let Beginning { jitless, module, source, about, user_agent, languages, shared, secure_creator } = plan.begin;
        let databases = crate::databases::of(&plan.profile, &plan.place.origin, &plan.place.site);
        let start = ServiceStart { config: keeper::config(jitless, user_agent, &languages), module, source, about, databases, group: plan.group, shared, secure_creator };
        ServiceWorker::start(start).map(Engine::Here)
    }

    /// Ends it, whatever it does. Never waits.
    pub fn terminate(&self) {
        match self {
            Engine::Here(worker) => worker.handle().terminate(),
            Engine::Far(far) => far.end(),
        }
    }

    /// For how long script has been running.
    pub fn busy_for(&self) -> Option<Duration> {
        match self {
            Engine::Here(worker) => worker.handle().busy_for(),
            Engine::Far(far) => far.busy_for(),
        }
    }

    /// As [`ServiceWorker::next`], and so are the others.
    pub fn next(&self, time: Duration) -> Option<ServiceReport> {
        match self {
            Engine::Here(worker) => worker.next(time),
            Engine::Far(far) => far.next(time),
        }
    }

    pub fn send(&self, note: ServiceNote) {
        match self {
            Engine::Here(worker) => worker.send(note),
            Engine::Far(far) => far.push(Order::Note(note)),
        }
    }

    pub fn script(&self, kind: WorkerScriptKind, url: String, result: Result<WorkerSource, String>) {
        match self {
            Engine::Here(worker) => worker.script(kind, url, result),
            Engine::Far(far) => far.push(Order::Script(kind, url, result)),
        }
    }

    pub fn fetched(&self, id: u32, result: Result<FetchResponse, String>, info: Option<ResponseInfo>, streamed: bool) {
        match self {
            Engine::Here(worker) => worker.fetched(id, result, info, streamed),
            Engine::Far(far) => {
                if streamed {
                    lock(&far.bodies).insert(id, (0, 0));
                }
                far.push(Order::Fetched(id, result, info, streamed));
            }
        }
    }

    pub fn data(&self, id: u32, bytes: &[u8]) {
        match self {
            Engine::Here(worker) => {
                worker.data(id, bytes);
            }
            Engine::Far(far) => {
                let is_open = lock(&far.bodies).get_mut(&id).map(|body| body.0 += bytes.len() as u64).is_some();
                if is_open && !bytes.is_empty() {
                    far.push(Order::Data(id, bytes.to_vec()));
                }
            }
        }
    }

    pub fn backlog(&self, id: u32) -> usize {
        match self {
            Engine::Here(worker) => worker.backlog(id),
            Engine::Far(far) => far.backlog(id),
        }
    }

    pub fn socket(&self, id: u32, event: SocketEvent) {
        match self {
            Engine::Here(worker) => worker.socket(id, event),
            Engine::Far(far) => {
                count(&mut lock(&far.bodies), id, &event);
                far.push(Order::Socket(id, event));
            }
        }
    }

    pub fn end(&self, id: u32, result: Result<(), String>) {
        match self {
            Engine::Here(worker) => worker.end(id, result),
            Engine::Far(far) => {
                if lock(&far.bodies).remove(&id).is_some() {
                    far.push(Order::End(id, result));
                }
            }
        }
    }
}

// ----- in the process of the worker -----

struct Here {
    worker: ServiceWorker,
    /// Bytes of the bodies that are arriving: those that have come, and those of which the
    /// browser knows that script has read them.
    bodies: Mutex<HashMap<u32, (u64, u64)>>,
}

impl Here {
    fn begin(begin: Beginning) -> Result<Here, String> {
        let Beginning { jitless, module, source, about, user_agent, languages, shared, secure_creator } = begin;
        // Both are with the browser, and go by its record.
        let databases = crate::far::databases::elsewhere(Some(FIRST));
        let group = BroadcastGroup::default().through(Arc::new(crate::far::casts::Casts(FIRST)));
        let start = ServiceStart { config: keeper::config(jitless, user_agent, &languages), module, source, about, databases, group: Some(group), shared, secure_creator };
        Ok(Here { worker: ServiceWorker::start(start)?, bodies: Mutex::default() })
    }

    fn obey(&self, order: Order) -> Result<(), String> {
        match order {
            Order::Begin(_) => return Err("a second service worker".into()),
            Order::Note(note) => self.worker.send(note),
            Order::Script(kind, url, result) => self.worker.script(kind, url, result),
            Order::Fetched(id, result, info, streamed) => {
                if streamed {
                    lock(&self.bodies).insert(id, (0, 0));
                }
                self.worker.fetched(id, result, info, streamed);
            }
            Order::Data(id, bytes) => {
                self.worker.data(id, &bytes);
                if let Some(body) = lock(&self.bodies).get_mut(&id) {
                    body.0 += bytes.len() as u64;
                }
            }
            Order::End(id, result) => {
                lock(&self.bodies).remove(&id);
                self.worker.end(id, result);
            }
            Order::Socket(id, event) => {
                count(&mut lock(&self.bodies), id, &event);
                self.worker.socket(id, event);
            }
        }
        Ok(())
    }

    /// Passes on what the worker reports until it ends.
    fn report(&self, room: &ParcelRoom, say: &dyn Fn(&[u8]) -> bool) {
        let tell = |report: Report| report.pack(room).is_none_or(|(bytes, _given)| say(&bytes));
        let mut beat = Instant::now();
        loop {
            // The browser waits until script has read enough.
            let (open, unread) = {
                let bodies = lock(&self.bodies);
                // A connection can rest for hours.
                let is_socket = |key: u32| ServiceWorker::socket_key(key) == key;
                (bodies.keys().any(|key| !is_socket(*key)), bodies.values().any(|(come, told)| come > told))
            };
            let nap = if unread { 5 } else if open { 20 } else { 200 };
            if let Some(report) = self.worker.next(Duration::from_millis(nap)) {
                let ends = matches!(report, ServiceReport::Ended);
                let mut opens = None;
                match &report {
                    ServiceReport::Socket(SocketOrder::Drop(id)) => drop(lock(&self.bodies).remove(&ServiceWorker::socket_key(*id))),
                    ServiceReport::Socket(SocketOrder::Open(request)) => opens = Some(request.id),
                    _ => {}
                }
                let asks = match &report {
                    ServiceReport::Fetch(what) => Some(what.0.id),
                    _ => None,
                };
                let Some((bytes, _given)) = Report::Service(report).pack(room) else {
                    // It is longer than anything that is sent.
                    if let Some(id) = opens {
                        self.worker.socket(id, SocketEvent::Failed("the request is too long".to_owned()));
                    }
                    asks.into_iter().for_each(|id| self.worker.fetched(id, Err("network error".to_owned()), None, false));
                    continue;
                };
                if !say(&bytes) || ends {
                    return;
                }
            }
            let read: Vec<(u32, u64)> = {
                let mut bodies = lock(&self.bodies);
                let changed = bodies.iter_mut().filter_map(|(id, (come, told))| {
                    let now = come.saturating_sub(self.worker.backlog(*id) as u64);
                    (now > *told).then(|| {
                        *told = now;
                        (*id, now)
                    })
                });
                changed.collect()
            };
            if !read.into_iter().all(|(id, bytes)| tell(Report::Taken(id, bytes))) {
                return;
            }
            if beat.elapsed() >= BEAT {
                beat = Instant::now();
                let busy = self.worker.handle().busy_for().map_or(0, |t| u32::try_from(t.as_millis()).unwrap_or(u32::MAX).max(1));
                if !tell(Report::Busy(busy)) {
                    return;
                }
            }
        }
    }
}

/// In a process of its own: runs a service worker. `first` is the first message, `next`
/// waits for more and returns `None` when the browser wants no more or is gone, and `say`
/// sends and waits for room; it returns `false` if the browser is gone.
///
/// # Errors
///
/// If the browser says what it never says.
pub fn work(first: Piece, mut next: impl FnMut() -> Option<Piece>, say: impl Fn(Piece) -> bool + Send + 'static) -> Result<(), String> {
    // Reports and what ports say come from several threads; the pieces of one stay together.
    let say = Arc::new(Mutex::new(say));
    let whole = move |bytes: &[u8]| {
        let say = lock(&say);
        in_pieces(bytes, |piece| say(piece))
    };
    let theirs = whole.clone();
    let room = ParcelRoom::default().with_ports(true, move |room, note| {
        if let Some((bytes, _given)) = Report::Service(ServiceReport::Note(note)).pack(room) {
            theirs(&bytes);
        }
    });
    let mut coming = Coming::default();
    let (mut say, mut running) = (Some(whole), None::<Arc<Here>>);
    let mut piece = Some(first);
    while let Some(part) = piece {
        if let Some(bytes) = coming.take(part).map_err(|e| e.to_string())? {
            match (Order::unpack(&bytes, &room).map_err(|e| e.to_string())?, running.clone()) {
                (Some(Order::Begin(begin)), None) => {
                    let here = Arc::new(Here::begin(begin)?);
                    let (theirs, say) = (here.clone(), say.take().ok_or("a second service worker")?);
                    let thread = std::thread::Builder::new().name("service worker reports".to_owned());
                    let room = room.clone();
                    thread.spawn(move || theirs.report(&room, &say)).map_err(|e| e.to_string())?;
                    running = Some(here);
                }
                (Some(order), Some(here)) => here.obey(order)?,
                (Some(_), None) => return Err("orders for no service worker".into()),
                (None, _) => {}
            }
        }
        piece = next();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(place: &str) -> Plan {
        let url = lean_style::Url::parse("https://a.test/sw.js").unwrap();
        let page = PageSecurity::new(&url, &[], None);
        let source = WorkerSource { url: url.to_string(), mime: "text/javascript".into(), source: "0".into(), allow_eval: true };
        Plan {
            begin: Beginning { jitless: true, module: false, source, about: Vec::new(), user_agent: lean_net::user_agent(), languages: Vec::new(), shared: false, secure_creator: true },
            place: Place { origin: place.into(), site: page.cache_site() },
            page,
            group: None,
            profile: Profile::ephemeral(),
        }
    }

    /// Says to the browser what `said` has, and passes on what comes from there.
    fn process(said: Vec<Vec<u8>>, to: mpsc::Sender<Option<Order>>) -> Starter {
        let to = Mutex::new(to);
        Arc::new(move |mut workshop: Workshop| {
            let reports = workshop.reports().unwrap();
            for bytes in &said {
                in_pieces(bytes, |piece| reports.take(piece));
            }
            let mut coming = Coming::default();
            while workshop.next(|piece| {
                if let Some(bytes) = coming.take(piece).unwrap() {
                    lock(&to).send(Order::unpack(&bytes, &ParcelRoom::default()).unwrap()).unwrap();
                }
                true
            }) {}
            lock(&to).send(None).unwrap();
            Ok(())
        })
    }

    fn bytes(report: Report) -> Vec<u8> {
        report.pack(&ParcelRoom::default()).unwrap().0
    }

    fn soon<T>(from: &mpsc::Receiver<T>) -> T {
        from.recv_timeout(Duration::from_secs(10)).unwrap()
    }

    #[test]
    fn a_process_gets_orders_and_is_believed_no_more_than_it_may() {
        let said = vec![bytes(Report::Service(ServiceReport::Abort(7))), bytes(Report::Busy(5000)), bytes(Report::Taken(1, u64::MAX)), vec![77]];
        let (to, orders) = mpsc::channel();
        let engine = Engine::start(plan("https://a.test"), Some(process(said, to))).unwrap();
        assert!(matches!(soon(&orders), Some(Order::Begin(_))));
        engine.fetched(1, Ok(FetchResponse::default()), None, true);
        engine.data(1, &[0; 100]);
        assert!(matches!(soon(&orders), Some(Order::Fetched(1, Ok(_), None, true))));
        assert!(matches!(soon(&orders), Some(Order::Data(1, bytes)) if bytes.len() == 100));
        assert_eq!(engine.backlog(1), 100);
        assert!(matches!(engine.next(Duration::from_secs(10)), Some(ServiceReport::Abort(7))));
        // What is no report ends it, after what came before.
        assert!(matches!(engine.next(Duration::from_secs(10)), Some(ServiceReport::Ended)));
        assert_eq!(engine.backlog(1), 0);
        assert!(engine.busy_for().is_some_and(|t| t >= Duration::from_secs(5)));
        assert!(soon(&orders).is_none());
    }

    #[test]
    fn a_worker_that_is_ended_takes_its_process_along() {
        let (to, orders) = mpsc::channel();
        let engine = Engine::start(plan("https://a.test"), Some(process(Vec::new(), to))).unwrap();
        assert!(matches!(soon(&orders), Some(Order::Begin(_))));
        engine.terminate();
        assert!(soon(&orders).is_none());
        assert!(matches!(engine.next(Duration::from_secs(10)), Some(ServiceReport::Ended)));
        // Without a process there is no worker.
        let engine = Engine::start(plan("https://a.test"), Some(Arc::new(|_| Err("no".into())))).unwrap();
        assert!(matches!(engine.next(Duration::from_secs(10)), Some(ServiceReport::Ended)));
        assert!(Engine::start(plan("https://b.test"), Some(Arc::new(|_| Ok(())))).is_err());
    }
}
