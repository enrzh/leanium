//! The requests of `fetch`, `XMLHttpRequest`, `EventSource` and `sendBeacon`,
//! and their answers, which script gets while they arrive.
//!
//! A child of `scripts`. Each request that is under way has a thread. No more
//! than [`LoadOptions::workers`] of them work at a time, but one that has been
//! busy for a while, as with a stream of events or an answer that waits for
//! news, is not counted any more, so that it does not hold up the others.
//!
//! What arrives is collected in a [`Stream`] until the page takes it. While
//! script has not read [`ENOUGH`] of an answer, nothing more is taken, and once
//! as much waits here the thread stops reading, so that the server notices.
//!
//! Requests with `keepalive` go on without the page. They are small, and
//! nobody waits for them. Once the page is gone, they end with the head of the
//! answer, as nobody can read the rest.

use super::*;
use crate::security::{stream_subresource, Carriage, Part};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{MutexGuard, PoisonError};
use std::thread::JoinHandle;

use crate::script_host::Bell;
use crate::threads;

/// The requests that go on although their pages may be gone.
static LEFT_BEHIND: AtomicUsize = AtomicUsize::new(0);
/// Those of them that are requests.
static REQUESTS: AtomicUsize = AtomicUsize::new(0);
/// Most of those in the whole process, whatever number of documents they are of:
/// each has a thread.
const MAX_REQUESTS: usize = 256;

/// Counts one more, unless there are `most`.
fn count(all: &AtomicUsize, most: usize) -> bool {
    all.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < most).then_some(n + 1)).is_ok()
}

/// How many `keepalive` requests are under way in this process. Before it ends
/// it should give them a moment.
pub fn left_behind() -> usize {
    LEFT_BEHIND.load(Ordering::Acquire)
}

/// Counts one of them, or something else that is worth that moment.
pub struct Left {
    is_request: bool,
}

impl Left {
    /// From now on, until this is dropped.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Left {
        LEFT_BEHIND.fetch_add(1, Ordering::AcqRel);
        Left { is_request: false }
    }

    /// The same for a request that nobody waits for. `None` if there are too
    /// many of them; then it must not be made.
    pub fn of_request() -> Option<Left> {
        if !count(&REQUESTS, MAX_REQUESTS) {
            return None;
        }
        LEFT_BEHIND.fetch_add(1, Ordering::AcqRel);
        Some(Left { is_request: true })
    }
}

impl Drop for Left {
    fn drop(&mut self) {
        LEFT_BEHIND.fetch_sub(1, Ordering::AcqRel);
        if self.is_request {
            REQUESTS.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Bytes that may wait for script, and as many for the page.
pub(super) const ENOUGH: usize = 1 << 20;
/// A request that takes longer than this is not counted among the workers.
const LONG: Duration = Duration::from_secs(2);
/// Most of those.
const MAX_LONG: usize = 64;
/// Bytes that a page may leave behind in all its `keepalive` requests together,
/// after the Fetch standard, and how many requests.
const MAX_KEPT: (usize, usize) = (64 << 10, 32);
/// Most bytes of one answer on a page that stays open. Script takes them bit by
/// bit; what it keeps counts for its heap.
const MAX_LIVE_BYTES: usize = 512 << 20;
/// A captured page is not finished while a stream of events brings something
/// more often than this.
pub(super) const LULL: Duration = Duration::from_millis(300);

/// An answer on its way from its thread to the page.
#[derive(Default)]
struct Stream {
    state: Mutex<Arrived>,
    /// The page has taken something, or wants no more.
    room: Condvar,
    cancelled: AtomicBool,
    /// The page is gone: the request goes on until it is answered.
    left: AtomicBool,
    /// Until when the thread waits for script to read, if not for ever.
    until: Option<Instant>,
    how: Carriage,
}

#[derive(Default)]
struct Arrived {
    head: Option<FetchResponse>,
    data: Vec<u8>,
    end: Option<Result<(), String>>,
    /// Script may not see the body.
    opaque: bool,
    /// The head has arrived.
    answered: bool,
    /// Script has not read in time.
    late: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a `keepalive` request takes of the limits of its document.
struct Kept {
    of: Arc<(AtomicUsize, AtomicUsize)>,
    size: usize,
    _left: Left,
}

impl Drop for Kept {
    fn drop(&mut self) {
        self.of.0.fetch_sub(self.size, Ordering::Relaxed);
        self.of.1.fetch_sub(1, Ordering::Relaxed);
    }
}

struct Order {
    stream: Arc<Stream>,
    job: Job,
    page: Arc<PageSecurity>,
}

#[derive(Default)]
struct Queue {
    orders: VecDeque<Order>,
    /// Threads that take orders.
    workers: usize,
    /// Those that are left to their last one.
    long: usize,
}

/// What the threads need.
#[derive(Clone)]
struct Common {
    client: Arc<Client>,
    budget: Arc<Budget>,
    bell: Bell,
    queue: Arc<Mutex<Queue>>,
    /// Something has arrived.
    news: Arc<AtomicBool>,
}

struct Worker {
    thread: JoinHandle<()>,
    /// Since when it has been busy with its order. `None` between two, and at the end.
    since: Arc<Mutex<Option<Instant>>>,
    /// Takes no more orders.
    retired: Arc<AtomicBool>,
}

/// A request of script that has no complete answer yet.
struct Open {
    stream: Arc<Stream>,
    page: Arc<PageSecurity>,
    /// Its number in [`Orders`].
    flight: u64,
    sent: Instant,
    begun: bool,
    /// An `EventSource`, or something like it.
    events: bool,
    keepalive: bool,
}

/// What has arrived for script.
enum News {
    All(FetchResponse),
    Begin(FetchResponse),
    Data(Vec<u8>),
    End(Result<(), String>),
}

pub(super) struct Streams {
    common: Common,
    workers: usize,
    max_bytes: usize,
    threads: Vec<Worker>,
    open: BTreeMap<u32, Open>,
    /// Bytes and number of the `keepalive` requests under way.
    kept: Arc<(AtomicUsize, AtomicUsize)>,
}

impl Streams {
    pub fn new(client: &Arc<Client>, budget: &Arc<Budget>, bell: Bell, workers: usize, live: bool) -> Streams {
        let queue = Arc::default();
        let common = Common { client: client.clone(), budget: budget.clone(), bell, queue, news: Arc::default() };
        let max_bytes = if live { MAX_LIVE_BYTES } else { 0 };
        Streams { common, workers: workers.max(1), max_bytes, threads: Vec::new(), open: BTreeMap::new(), kept: Arc::default() }
    }

    /// How many requests script waits for, streams of events that are open
    /// aside.
    pub fn waiting(&self) -> usize {
        self.open.values().filter(|o| !(o.keepalive || o.begun && o.events)).count()
    }

    /// Whether there is an answer that is not complete.
    pub fn is_empty(&self) -> bool {
        self.open.values().all(|o| o.keepalive)
    }

    /// Whether there may be something of a `keepalive` request to read. Nobody waits for
    /// those, but script may want the answer.
    pub fn has_kept(&self) -> bool {
        let fresh = self.common.news.load(Ordering::Acquire);
        self.open.values().any(|o| o.keepalive && (fresh || o.begun))
    }

    fn send(&mut self, id: u32, mut job: Job, page: &Arc<PageSecurity>, flight: u64, keepalive: bool) -> Result<(), String> {
        job.max_bytes = job.max_bytes.max(self.max_bytes);
        let events = job.request.headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("accept") && v.contains("text/event-stream"));
        // On a page that stays open a stream may be quiet for as long as it
        // likes. What nobody waits for has its time.
        let patient = self.max_bytes > 0 && !keepalive;
        let how = Carriage { patient, unhurried: keepalive, ..Carriage::default() };
        // Script may keep an answer and never read it.
        let until = keepalive.then(|| Instant::now() + job.timeout);
        let stream = Arc::new(Stream { how, until, ..Stream::default() });
        let order = Order { stream: stream.clone(), job, page: page.clone() };
        if keepalive {
            self.leave_behind(order)?;
        } else {
            lock(&self.common.queue).orders.push_back(order);
            self.tend();
        }
        let open = Open { stream, page: page.clone(), flight, sent: Instant::now(), begun: false, events, keepalive };
        self.open.insert(id, open);
        Ok(())
    }

    /// Sends a request that does not end with the page.
    fn leave_behind(&self, order: Order) -> Result<(), String> {
        let size = order.job.request.body.len();
        let (bytes, number) = &*self.kept;
        if bytes.load(Ordering::Relaxed) + size > MAX_KEPT.0 || number.load(Ordering::Relaxed) >= MAX_KEPT.1 {
            return Err("too much is sent with keepalive".into());
        }
        let left = Left::of_request().ok_or("too much is sent with keepalive in all pages")?;
        bytes.fetch_add(size, Ordering::Relaxed);
        number.fetch_add(1, Ordering::Relaxed);
        let kept = Kept { of: self.kept.clone(), size, _left: left };
        let common = self.common.clone();
        let run = move || {
            common.fetch(order);
            drop(kept);
        };
        threads::start("keepalive", run).map(drop).map_err(|e| format!("no thread for the request: {e}"))
    }

    /// Leaves threads to requests that take long, and starts others for what
    /// waits.
    fn tend(&mut self) {
        self.threads.retain(|w| !w.thread.is_finished());
        let queue = &mut *lock(&self.common.queue);
        for w in &self.threads {
            if queue.orders.is_empty() || queue.long >= MAX_LONG {
                break;
            }
            let long = lock(&w.since).is_some_and(|since| since.elapsed() >= LONG);
            if long && !w.retired.swap(true, Ordering::Relaxed) {
                queue.workers -= 1;
                queue.long += 1;
            }
        }
        let mut new = queue.orders.len();
        while new > 0 && queue.workers < self.workers {
            new -= 1;
            queue.workers += 1;
            let (common, since, retired) = (self.common.clone(), Arc::default(), Arc::default());
            let theirs = (Arc::clone(&since), Arc::clone(&retired));
            let Ok(thread) = threads::start("fetch", move || common.work(&theirs.0, &theirs.1)) else {
                queue.workers -= 1;
                break;
            };
            self.threads.push(Worker { thread, since, retired });
        }
        // Without a thread that will come to them, they fail.
        if queue.workers == 0 && !queue.orders.is_empty() {
            for order in queue.orders.drain(..) {
                lock(&order.stream.state).end = Some(Err("there is no thread for the request".into()));
            }
            self.common.tell();
        }
    }

    /// When requests wait for a thread that may be free by then.
    pub fn due(&self) -> Option<Duration> {
        (!lock(&self.common.queue).orders.is_empty()).then_some(LONG / 4)
    }

    /// Script does not want the answer any more.
    fn cancel(&mut self, id: u32) -> Option<u64> {
        let open = self.open.remove(&id)?;
        let _ = open.page.take_info(id);
        open.stream.cancel();
        lock(&self.common.queue).orders.retain(|o| !Arc::ptr_eq(&o.stream, &open.stream));
        Some(open.flight)
    }

    /// The next thing that has arrived. `backlog` says how much of an answer
    /// script has not read.
    fn next(&mut self, backlog: impl Fn(u32) -> usize) -> Option<(u32, News)> {
        for (&id, open) in &mut self.open {
            let state = &mut *lock(&open.stream.state);
            if !open.begun {
                match (&state.head, &state.end) {
                    (Some(_), Some(Ok(()))) => {
                        let mut all = state.head.take()?;
                        all.body.append(&mut state.data);
                        return Some((id, News::All(all)));
                    }
                    (Some(_), _) => {
                        open.begun = true;
                        return state.head.take().map(|head| (id, News::Begin(head)));
                    }
                    (None, Some(_)) => return state.end.take().map(|end| (id, News::End(end))),
                    (None, None) => continue,
                }
            }
            if !state.data.is_empty() {
                if backlog(id) < ENOUGH {
                    let data = std::mem::take(&mut state.data);
                    open.stream.room.notify_all();
                    return Some((id, News::Data(data)));
                }
            } else if let Some(end) = state.end.take() {
                return Some((id, News::End(end)));
            }
        }
        None
    }

    /// Whether script has read so much of an answer that there is more for it.
    pub fn has_room(&self, js: &Js) -> bool {
        self.open.iter().any(|(id, o)| o.begun && !lock(&o.stream.state).data.is_empty() && js.response_backlog(*id) < ENOUGH)
    }
}

impl Drop for Streams {
    fn drop(&mut self) {
        let ids: Vec<u32> = self.open.keys().copied().collect();
        for id in ids {
            match self.open.get(&id).filter(|o| o.keepalive) {
                Some(open) => open.stream.leave(),
                None => drop(self.cancel(id)),
            }
        }
        lock(&self.common.queue).orders.clear();
        for w in self.threads.drain(..) {
            // The others wait for the network. They end with what comes next.
            if lock(&w.since).is_none() {
                let _ = w.thread.join();
            }
        }
    }
}

impl Stream {
    fn cancel(&self) {
        {
            // Under the lock, so that the thread does not miss it.
            let _state = lock(&self.state);
            self.cancelled.store(true, Ordering::Relaxed);
            self.room.notify_all();
        }
        self.how.cancel.cancel();
    }

    /// Nobody can read the answer any more, but the request is to reach the
    /// server. What has arrived goes, and the thread does not wait for room.
    fn leave(&self) {
        let answered = {
            let mut state = lock(&self.state);
            self.left.store(true, Ordering::Relaxed);
            state.data = Vec::new();
            self.room.notify_all();
            state.answered
        };
        if answered {
            self.how.cancel.cancel();
        }
    }

    /// Whether somebody may read what arrives.
    fn is_wanted(&self) -> bool {
        !(self.cancelled.load(Ordering::Relaxed) || self.left.load(Ordering::Relaxed))
    }

    /// Takes a part from the network. Waits while there is too much. Returns
    /// whether more is wanted.
    fn take(&self, part: Part) -> bool {
        let mut state = lock(&self.state);
        match part {
            Part::Head(response) => {
                state.answered = true;
                state.opaque = response.tainting == Tainting::Opaque;
                let r = response.filtered();
                state.head = Some(FetchResponse { status: r.status, url: r.final_url, headers: r.headers, body: r.body });
            }
            Part::Data(_) if state.opaque => {}
            Part::Data(data) => {
                while state.data.len() >= ENOUGH && self.is_wanted() {
                    let Some(until) = self.until else {
                        state = self.room.wait(state).unwrap_or_else(PoisonError::into_inner);
                        continue;
                    };
                    let rest = until.saturating_duration_since(Instant::now());
                    if rest.is_zero() {
                        state.late = true;
                        return false;
                    }
                    state = self.room.wait_timeout(state, rest).unwrap_or_else(PoisonError::into_inner).0;
                }
                if self.is_wanted() {
                    state.data.extend_from_slice(data);
                }
            }
        }
        self.is_wanted()
    }
}

impl Common {
    /// Works on orders until there are none.
    fn work(&self, since: &Mutex<Option<Instant>>, retired: &AtomicBool) {
        loop {
            let order = {
                let mut queue = lock(&self.queue);
                if retired.load(Ordering::Relaxed) {
                    queue.long -= 1;
                    return;
                }
                let Some(order) = queue.orders.pop_front() else {
                    queue.workers -= 1;
                    return;
                };
                *lock(since) = Some(Instant::now());
                order
            };
            self.fetch_then(order, || *lock(since) = None);
        }
    }

    fn fetch(&self, order: Order) {
        self.fetch_then(order, || {});
    }

    /// `done` is called before the page hears of the end.
    fn fetch_then(&self, order: Order, done: impl FnOnce()) {
        let Order { stream, job, page } = order;
        let result = self.run(&stream, &job, &page);
        done();
        lock(&stream.state).end = Some(result);
        self.tell();
    }

    fn tell(&self) {
        self.news.store(true, Ordering::Release);
        self.bell.ring();
    }

    fn run(&self, stream: &Stream, job: &Job, page: &PageSecurity) -> Result<(), String> {
        let local = job.request.url.scheme() == "data";
        let grant = if local { self.budget.grant_local(job.timeout, job.max_bytes) } else { self.budget.grant(job.timeout, job.max_bytes) };
        let grant = grant.map_err(|r| r.message().to_owned())?;
        let mut size = 0;
        let result = stream_subresource(&self.client, page, &job.request, (grant.timeout, grant.max_bytes), &stream.how, &mut |part| {
            size += match &part {
                Part::Head(response) => response.body_len(),
                Part::Data(data) => data.len(),
            };
            let more = stream.take(part);
            self.tell();
            more
        });
        self.budget.record(size, !local);
        // A part of the answer must not look like all of it.
        if lock(&stream.state).late {
            return Err("the answer was not read in time".into());
        }
        result
    }
}

impl Driver {
    /// Sends the requests that script has made.
    pub(super) fn send_requests(&mut self) {
        let (requests, aborted) = {
            let services = &mut *self.services.borrow_mut();
            (std::mem::take(&mut services.requests), std::mem::take(&mut services.aborted))
        };
        for (request, patience, keepalive) in requests {
            let id = request.id;
            let Some(url) = Url::parse(&request.url).ok().filter(|u| allowed(&self.page_url, u)) else {
                self.answers.push_back(Answer::Fetch(id, Err(NETWORK_ERROR.into())));
                continue;
            };
            self.report.requests += 1;
            let page = self.rules_of(request.worker.as_ref());
            // The options of `fetch` are added in `stream_subresource`, but for
            // a body that is no text.
            let mut wanted = SubresourceRequest::new(url.clone(), Destination::Connect);
            wanted.method = request.method;
            wanted.headers = request.headers;
            wanted.body = request.body.map(String::into_bytes).unwrap_or_default();
            let mut job = script_job(wanted, &self.opts);
            if !self.clock.skips() && !keepalive {
                // An answer may take as long as it likes; that nothing at all
                // comes is noticed below.
                job.timeout = Duration::from_secs(86_400);
            }
            let flight = self.orders.note(url, patience);
            if self.streams.send(id, job, &page, flight, keepalive).is_err() {
                self.orders.landed(flight);
                self.answers.push_back(Answer::Fetch(id, Err(NETWORK_ERROR.into())));
            }
        }
        for id in aborted {
            if let Some(flight) = self.streams.cancel(id) {
                self.orders.landed(flight);
            }
        }
    }

    /// Gives script what has arrived for it. Returns whether there was
    /// anything.
    pub(super) fn read_streams(&mut self) -> bool {
        if self.streams.open.is_empty() {
            return false;
        }
        if self.streams.due().is_some() {
            self.streams.tend();
        }
        let fresh = self.streams.common.news.swap(false, Ordering::Acquire);
        if !fresh && !self.streams.has_room(&self.js) {
            return false;
        }
        let mut any = false;
        while let Some((id, news)) = self.streams.next(|id| self.js.response_backlog(id)) {
            any = true;
            let Some(open) = self.streams.open.get(&id) else { continue };
            if open.events {
                // Counts as an answer for as long as something comes.
                let most = Duration::from_millis(1500);
                self.orders.be_patient(open.flight, (open.sent.elapsed() + LULL).min(most));
            }
            let end = matches!(news, News::All(_) | News::End(_));
            let begun = open.begun;
            if end {
                self.orders.landed(open.flight);
                self.streams.open.remove(&id);
            }
            // The reason is for the developer; to the script, a refusal must
            // look like any other failure.
            let hide = |e: Result<(), String>| e.map_err(|_| NETWORK_ERROR.to_owned());
            self.answers.push_back(match news {
                News::All(response) => Answer::Fetch(id, Ok(response)),
                News::Begin(response) => Answer::Begin(id, response),
                News::Data(data) => Answer::Data(id, data),
                News::End(end) if begun => Answer::End(id, hide(end)),
                News::End(end) => Answer::Fetch(id, Err(hide(end).err().unwrap_or_default())),
            });
            self.deliver();
        }
        any
    }

    /// Ends all requests of a page that is frozen.
    pub(super) fn end_streams(&mut self) {
        let ids: Vec<u32> = self.streams.open.iter().filter(|(_, o)| !o.keepalive).map(|(id, _)| *id).collect();
        for id in ids {
            let begun = self.streams.open.get(&id).is_some_and(|o| o.begun);
            if let Some(flight) = self.streams.cancel(id) {
                self.orders.landed(flight);
            }
            let error = NETWORK_ERROR.to_owned();
            if begun { self.js.end_response(id, Err(error)) } else { self.js.complete_fetch(id, Err(error)) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A thread that has more for a stream which is full.
    fn waits(stream: Stream) -> (Arc<Stream>, JoinHandle<bool>) {
        let stream = Arc::new(stream);
        lock(&stream.state).data = vec![0; ENOUGH];
        let theirs = stream.clone();
        (stream, std::thread::spawn(move || theirs.take(Part::Data(b"more"))))
    }

    #[test]
    fn an_answer_that_nobody_can_read_holds_up_no_thread() {
        for abort in [false, true] {
            let (stream, thread) = waits(Stream::default());
            std::thread::sleep(Duration::from_millis(30));
            assert!(!thread.is_finished());
            if abort {
                stream.cancel();
            } else {
                stream.leave();
                assert!(lock(&stream.state).data.is_empty());
            }
            assert!(!thread.join().unwrap(), "more was wanted");
        }
    }

    #[test]
    fn a_request_that_is_left_goes_on_until_it_is_answered() {
        let stream = Stream::default();
        stream.leave();
        assert!(!stream.how.cancel.is_cancelled());
        let stream = Stream::default();
        lock(&stream.state).answered = true;
        stream.leave();
        assert!(stream.how.cancel.is_cancelled());
    }

    #[test]
    fn script_that_does_not_read_has_its_time() {
        let until = Some(Instant::now() + Duration::from_millis(40));
        let (stream, thread) = waits(Stream { until, ..Stream::default() });
        assert!(!thread.join().unwrap());
        assert!(lock(&stream.state).late);
    }

    #[test]
    fn all_pages_together_have_a_limit() {
        let all = AtomicUsize::new(0);
        assert!(count(&all, 2) && count(&all, 2) && !count(&all, 2));
        all.fetch_sub(1, Ordering::AcqRel);
        assert!(count(&all, 2) && !count(&all, 2));
    }

    #[test]
    fn without_threads_requests_fail() {
        let opts = LoadOptions::default();
        let budget = Arc::new(Budget::new(&opts, Instant::now()));
        let client = Arc::new(Client::new(lean_net::ClientConfig::default()));
        let mut streams = Streams::new(&client, &budget, Bell::default(), 2, true);
        let page = Arc::new(PageSecurity::new(&Url::parse("http://a.test/").unwrap(), &[], None));
        let job = || script_job(SubresourceRequest::new(Url::parse("data:,x").unwrap(), Destination::Connect), &opts);
        crate::threads::without(|| {
            assert!(streams.send(1, job(), &page, 1, true).is_err());
            assert_eq!(streams.kept.1.load(Ordering::Relaxed), 0);
            streams.send(2, job(), &page, 2, false).unwrap();
        });
        assert!(matches!(streams.next(|_| 0), Some((2, News::End(Err(_))))));
    }
}
