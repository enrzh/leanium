//! A bounded pool of fetch threads.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use lean_net::Client;

use crate::options::Budget;
use crate::security::{fetch_subresource, PageSecurity, SubresourceRequest, SubresourceResponse};

/// One request for the pool.
pub(crate) struct Job {
    pub request: SubresourceRequest,
    pub max_bytes: usize,
    pub timeout: Duration,
}

type Fetched = Result<SubresourceResponse, String>;

/// Fetch threads that outlive a single batch: results come back one by one,
/// tagged, while the caller does other work.
pub(crate) struct Fetcher<T, R = SubresourceResponse> {
    jobs: mpsc::Sender<(T, Job, Arc<PageSecurity>)>,
    page: Arc<PageSecurity>,
    results: mpsc::Receiver<(T, Result<R, String>)>,
}

impl<T: Send + 'static, R: Send + 'static> Fetcher<T, R> {
    /// Starts `workers` threads. They end when the fetcher is dropped; a
    /// request in flight finishes in the background and is thrown away.
    pub fn new(client: &Arc<Client>, page: &Arc<PageSecurity>, budget: &Arc<Budget>, workers: usize) -> Self
    where
        R: From<SubresourceResponse>,
    {
        Self::with(client, page, budget, workers, |_, response| Ok(response.into()))
    }

    /// The same, with work to do on each response before it is handed over.
    pub fn with(
        client: &Arc<Client>,
        page: &Arc<PageSecurity>,
        budget: &Arc<Budget>,
        workers: usize,
        prepare: fn(&Job, SubresourceResponse) -> Result<R, String>,
    ) -> Self {
        let (jobs, queue) = mpsc::channel::<(T, Job, Arc<PageSecurity>)>();
        let (tx, results) = mpsc::channel();
        let queue = Arc::new(Mutex::new(queue));
        for _ in 0..workers.max(1) {
            let (client, budget, queue, tx) = (client.clone(), budget.clone(), queue.clone(), tx.clone());
            std::thread::spawn(move || loop {
                // The lock is held while waiting, which is fine: the others
                // wait for the same thing.
                let next = queue.lock().map(|q| q.recv());
                let Ok(Ok((tag, job, page))) = next else { break };
                let result = fetch_one(&client, &page, &job, &budget).and_then(|r| prepare(&job, r));
                if tx.send((tag, result)).is_err() {
                    break;
                }
            });
        }
        Fetcher { jobs, page: page.clone(), results }
    }

    /// Queues a request.
    pub fn submit(&self, tag: T, job: Job) {
        // Cannot fail while the threads wait on the queue.
        let _ = self.jobs.send((tag, job, self.page.clone()));
    }

    /// What later requests are checked against: scripts can add policies.
    pub fn set_page(&mut self, page: &Arc<PageSecurity>) {
        self.page = page.clone();
    }

    /// The next result, waiting at most `wait`.
    pub fn next(&self, wait: Duration) -> Option<(T, Result<R, String>)> {
        if wait.is_zero() {
            self.results.try_recv().ok()
        } else {
            self.results.recv_timeout(wait).ok()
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
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let tx = tx.clone();
            let next = &next;
            scope.spawn(move || loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(job) = jobs.get(i) else { break };
                if tx.send((i, fetch_one(client, page, job, budget))).is_err() {
                    break;
                }
            });
        }
        drop(tx);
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
