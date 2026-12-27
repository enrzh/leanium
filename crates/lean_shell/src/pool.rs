//! A bounded pool of fetch threads.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use lean_net::Client;

use crate::options::Budget;
use crate::security::{fetch_subresource, PageSecurity, SubresourceRequest, SubresourceResponse};
use crate::threads;

/// One request for the pool.
pub(crate) struct Job {
    pub request: SubresourceRequest,
    pub max_bytes: usize,
    pub timeout: Duration,
}

/// Wakes a thread that waits for one of several things to arrive.
#[derive(Clone, Default)]
pub(crate) struct Wake(Arc<(Mutex<bool>, Condvar)>);

impl Wake {
    /// Something has arrived.
    pub fn wake(&self) {
        *self.0 .0.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.0 .1.notify_one();
    }

    /// Waits until something arrives, or has since the last call.
    pub fn wait(&self, most: Duration) {
        let news = self.0 .0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut news = match self.0 .1.wait_timeout_while(news, most, |n| !*n) {
            Ok((news, _)) => news,
            Err(e) => e.into_inner().0,
        };
        *news = false;
    }
}

/// Jobs in the order in which threads take them: what the first picture of a page needs most
/// comes first, and of the same kind what was asked for first.
struct Queue<T> {
    jobs: Mutex<Waiting<T>>,
    news: Condvar,
    /// How many jobs that can wait may be out at a time.
    slow: AtomicUsize,
}

struct Waiting<T> {
    all: BTreeMap<(u8, u64), (T, Job, Arc<PageSecurity>)>,
    last: u64,
    /// How many of those that can wait are being worked on. They leave some threads free
    /// for what cannot.
    slow: usize,
    /// No more will come.
    closed: bool,
}

/// From this urgency on a job can wait, see [`Destination::urgency`].
const SLOW: u8 = 3;

impl<T> Queue<T> {
    fn new() -> Queue<T> {
        Queue { jobs: Mutex::new(Waiting { all: BTreeMap::new(), last: 0, slow: 0, closed: false }), news: Condvar::new(), slow: AtomicUsize::new(1) }
    }

    /// A third of so many threads is for what cannot wait.
    fn share(&self, workers: usize) {
        self.slow.store(workers - workers / 3, Ordering::Relaxed);
        self.news.notify_all();
    }

    fn push(&self, job: (T, Job, Arc<PageSecurity>)) {
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        jobs.last += 1;
        let key = (job.1.request.destination.urgency(), jobs.last);
        jobs.all.insert(key, job);
        drop(jobs);
        self.news.notify_one();
    }

    /// The next one, when there is one, and whether it can wait. `None` if none will
    /// come. [`Self::done`] ends one that can wait.
    fn pop(&self) -> Option<(T, Job, Arc<PageSecurity>, bool)> {
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let waits = jobs.all.first_key_value().map(|(k, _)| k.0 >= SLOW);
            if waits.is_some_and(|waits| !waits || jobs.slow < self.slow.load(Ordering::Relaxed)) {
                let ((urgency, _), (tag, job, page)) = jobs.all.pop_first()?;
                let waits = urgency >= SLOW;
                jobs.slow += usize::from(waits);
                return Some((tag, job, page, waits));
            }
            if jobs.closed {
                return None;
            }
            jobs = self.news.wait(jobs).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn done(&self) {
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        jobs.slow = jobs.slow.saturating_sub(1);
        drop(jobs);
        self.news.notify_one();
    }

    fn close(&self) {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner).closed = true;
        self.news.notify_all();
    }
}

type Fetched = Result<SubresourceResponse, String>;

/// Fetch threads that outlive a single batch: results come back one by one,
/// tagged, while the caller does other work.
pub(crate) struct Fetcher<T, R = SubresourceResponse> {
    jobs: Arc<Queue<T>>,
    page: Arc<PageSecurity>,
    results: mpsc::Receiver<(T, Result<R, String>)>,
    /// For what no thread has done.
    failed: mpsc::Sender<(T, Result<R, String>)>,
    /// Starts another thread.
    start: Box<dyn Fn() -> io::Result<JoinHandle<()>> + Send>,
    /// Those there are, and how many there may be.
    threads: RefCell<Vec<JoinHandle<()>>>,
    workers: usize,
    /// Jobs that wait or are being worked on.
    busy: Arc<AtomicUsize>,
    /// Nobody wants the rest of the jobs.
    over: Arc<AtomicBool>,
    wake: Wake,
}

impl<T: Send + 'static, R: Send + 'static> Fetcher<T, R> {
    /// Starts up to `workers` threads as they are needed. They end when the
    /// fetcher is dropped; a request in flight finishes in the background and
    /// is thrown away.
    pub fn new(client: &Arc<Client>, page: &Arc<PageSecurity>, budget: &Arc<Budget>, workers: usize, wake: &Wake) -> Self
    where
        R: From<SubresourceResponse>,
    {
        Self::with(client, page, budget, workers, wake, |_, _, response| Ok(response.into()))
    }

    /// The same, with work to do on each response before it is handed over.
    pub fn with(
        client: &Arc<Client>,
        page: &Arc<PageSecurity>,
        budget: &Arc<Budget>,
        workers: usize,
        wake: &Wake,
        prepare: impl Fn(&Job, &PageSecurity, SubresourceResponse) -> Result<R, String> + Copy + Send + 'static,
    ) -> Self {
        let jobs = Arc::new(Queue::new());
        let (tx, results) = mpsc::channel();
        let queue = jobs.clone();
        let (busy, over) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        let (client, budget, theirs) = (client.clone(), budget.clone(), wake.clone());
        let (counter, end, failed) = (busy.clone(), over.clone(), tx.clone());
        jobs.share(workers.max(1));
        let start = Box::new(move || {
            let (client, budget, queue, tx) = (client.clone(), budget.clone(), queue.clone(), tx.clone());
            let (wake, busy, over) = (theirs.clone(), counter.clone(), end.clone());
            threads::start("fetch", move || loop {
                let Some((tag, job, page, waits)) = queue.pop() else { break };
                if over.load(Ordering::Relaxed) {
                    break;
                }
                let result = fetch_one(&client, &page, &job, &budget).and_then(|r| prepare(&job, &page, r));
                if waits {
                    queue.done();
                }
                busy.fetch_sub(1, Ordering::Relaxed);
                if tx.send((tag, result)).is_err() {
                    break;
                }
                wake.wake();
            })
        });
        let (threads, workers) = (RefCell::default(), workers.max(1));
        Fetcher { jobs, page: page.clone(), results, failed, start, threads, workers, busy, over, wake: wake.clone() }
    }

    /// Queues a request.
    pub fn submit(&self, tag: T, job: Job) {
        let waiting = self.busy.fetch_add(1, Ordering::Relaxed);
        let threads = &mut *self.threads.borrow_mut();
        if waiting >= threads.len() && threads.len() < self.workers {
            match (self.start)() {
                Ok(thread) => threads.push(thread),
                // The others come to it.
                Err(_) if !threads.is_empty() => {}
                Err(e) => {
                    self.busy.fetch_sub(1, Ordering::Relaxed);
                    let _ = self.failed.send((tag, Err(format!("no thread for the request: {e}"))));
                    return self.wake.wake();
                }
            }
        }
        self.jobs.push((tag, job, self.page.clone()));
    }

    /// What later requests are checked against: scripts can add policies.
    pub fn set_page(&mut self, page: &Arc<PageSecurity>) {
        self.page = page.clone();
    }

    /// How many threads there may be from now on, instead of those of the start.
    pub fn set_workers(&mut self, workers: usize) {
        self.workers = workers.max(1);
        self.jobs.share(self.workers);
    }

    /// The next result, waiting at most `wait`. Returns early, with nothing,
    /// if something else arrives that has the same [`Wake`].
    pub fn next(&self, wait: Duration) -> Option<(T, Result<R, String>)> {
        let mut result = self.results.try_recv().ok();
        if result.is_none() && !wait.is_zero() {
            self.wake.wait(wait);
            result = self.results.try_recv().ok();
        }
        result
    }
}

/// Without requests in flight, the threads are gone when this returns: each has
/// the client, which keeps the profile locked for the next one who opens it.
impl<T, R> Drop for Fetcher<T, R> {
    fn drop(&mut self) {
        self.over.store(true, Ordering::Relaxed);
        self.jobs.close();
        if self.busy.load(Ordering::Relaxed) == 0 {
            for thread in self.threads.take() {
                let _ = thread.join();
            }
        }
    }
}

/// Fetches all jobs on up to `workers` threads and returns the outcomes in
/// the order of `jobs`. Refused requests (limits, deadline) come back as errors.
///
/// Only responses cross the thread boundary; parsing stays on the
/// calling thread because the style and image types are not `Send`.
pub(crate) fn fetch_all(
    client: &Client,
    page: &PageSecurity,
    jobs: &[Job],
    workers: usize,
    budget: &Budget,
) -> Vec<Fetched> {
    let n = jobs.len();
    if n == 0 {
        return Vec::new();
    }
    let workers = workers.clamp(1, n);
    let next = AtomicUsize::new(0);
    let (tx, rx) = mpsc::channel::<(usize, Fetched)>();
    let mut out: Vec<Option<Fetched>> = (0..n).map(|_| None).collect();
    let work = |tx: mpsc::Sender<(usize, Fetched)>| loop {
        let i = next.fetch_add(1, Ordering::Relaxed);
        let Some(job) = jobs.get(i) else { break };
        if tx.send((i, fetch_one(client, page, job, budget))).is_err() {
            break;
        }
    };
    std::thread::scope(|scope| {
        let mut started = false;
        for _ in 0..workers {
            let (tx, work) = (tx.clone(), &work);
            let thread = std::thread::Builder::new().name("fetch".into());
            started |= thread.spawn_scoped(scope, lean_sys::same_job(move || work(tx))).is_ok();
        }
        if started {
            drop(tx);
        } else {
            // There is none to be had, so this one does it.
            work(tx);
        }
        for (i, result) in rx {
            out[i] = Some(result);
        }
    });
    out.into_iter()
        .map(|r| r.unwrap_or_else(|| Err("fetch worker failed".into())))
        .collect()
}

/// One request, with the budget applied. Also used for sheets requested late
/// from the main thread.
pub(crate) fn fetch_one(client: &Client, page: &PageSecurity, job: &Job, budget: &Budget) -> Fetched {
    let grant = if job.request.url.scheme() == "data" {
        budget.grant_local(job.timeout, job.max_bytes)
    } else {
        budget.grant(job.timeout, job.max_bytes)
    };
    let grant = grant
        .map_err(|r| r.message().to_owned())?;
    let fetched = fetch_subresource(client, page, &job.request, grant.timeout, grant.max_bytes)?;
    let network = matches!(job.request.url.scheme(), "http" | "https");
    budget.record(fetched.body_len(), network);
    Ok(fetched)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use lean_net::ClientConfig;
    use lean_style::Url;

    use super::*;
    use crate::options::LoadOptions;
    use crate::security::Destination;

    #[test]
    fn what_is_seen_first_comes_first() {
        let page = Arc::new(PageSecurity::new(&Url::parse("http://a.test/").unwrap(), &[], None));
        let queue = Queue::new();
        let kinds = [Destination::Image, Destination::Script, Destination::Font, Destination::Image, Destination::Style, Destination::Script];
        for (i, kind) in kinds.into_iter().enumerate() {
            let request = SubresourceRequest::new(Url::parse("http://a.test/x").unwrap(), kind);
            queue.push((i, Job { request, max_bytes: 1, timeout: Duration::from_secs(1) }, page.clone()));
        }
        queue.close();
        // One picture at a time.
        let order: Vec<usize> = std::iter::from_fn(|| queue.pop()).map(|j| j.0).collect();
        assert_eq!(order, [4, 2, 1, 5, 0]);
        queue.done();
        assert_eq!(queue.pop().map(|j| (j.0, j.3)), Some((3, true)));
    }

    #[test]
    fn without_a_thread_a_request_fails() {
        let client = Arc::new(Client::new(ClientConfig::default()));
        let budget = Arc::new(Budget::new(&LoadOptions::default(), Instant::now()));
        let page = Arc::new(PageSecurity::new(&Url::parse("http://a.test/").unwrap(), &[], None));
        let fetcher: Fetcher<u32> = Fetcher::new(&client, &page, &budget, 2, &Wake::default());
        let job = || Job {
            request: SubresourceRequest::new(Url::parse("data:text/css,x").unwrap(), Destination::Style),
            max_bytes: 100,
            timeout: Duration::from_secs(5),
        };
        threads::without(|| fetcher.submit(1, job()));
        // Who waits may be woken for nothing.
        let next = || (0..100).find_map(|_| fetcher.next(Duration::from_secs(5)));
        assert!(matches!(next(), Some((1, Err(_)))));
        // The next one finds a thread again.
        fetcher.submit(2, job());
        assert!(matches!(next(), Some((2, Ok(_)))));
    }
}
