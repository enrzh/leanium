//! A bounded pool of fetch threads.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use lean_net::{Client, NetError, Request, Response};

use crate::options::Budget;

/// One request for the pool.
pub(crate) struct Job {
    pub url: String,
    pub accept: &'static str,
    pub max_bytes: usize,
    pub timeout: Duration,
    pub referrer: Option<String>,
    /// What script chose for a request of its own; `None` is a plain GET.
    pub custom: Option<Custom>,
}

/// Method, headers and body of a request made by script.
pub(crate) struct Custom {
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Fetch threads that outlive a single batch: results come back one by one,
/// tagged, while the caller does other work.
pub(crate) struct Fetcher<T> {
    jobs: mpsc::Sender<(T, Job)>,
    results: mpsc::Receiver<(T, Result<Response, String>)>,
}

impl<T: Send + 'static> Fetcher<T> {
    /// Starts `workers` threads. They end when the fetcher is dropped; a
    /// request in flight finishes in the background and is thrown away.
    pub fn new(client: &Arc<Client>, budget: &Arc<Budget>, workers: usize) -> Fetcher<T> {
        let (jobs, queue) = mpsc::channel::<(T, Job)>();
        let (tx, results) = mpsc::channel();
        let queue = Arc::new(Mutex::new(queue));
        for _ in 0..workers.max(1) {
            let (client, budget, queue, tx) =
                (client.clone(), budget.clone(), queue.clone(), tx.clone());
            std::thread::spawn(move || loop {
                // The lock is held while waiting, which is fine: the others
                // wait for the same thing.
                let next = queue.lock().map(|q| q.recv());
                let Ok(Ok((tag, job))) = next else { break };
                if tx.send((tag, fetch_one(&client, &job, &budget))).is_err() {
                    break;
                }
            });
        }
        Fetcher { jobs, results }
    }

    /// Queues a request.
    pub fn submit(&self, tag: T, job: Job) {
        // Cannot fail while the threads wait on the queue.
        let _ = self.jobs.send((tag, job));
    }

    /// The next result, waiting at most `wait`.
    pub fn next(&self, wait: Duration) -> Option<(T, Result<Response, String>)> {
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
/// Only [`Response`] values cross the thread boundary; parsing stays on the
/// calling thread because the style and image types are not `Send`.
pub(crate) fn fetch_all(
    client: &Client,
    jobs: &[Job],
    workers: usize,
    budget: &Budget,
) -> Vec<Result<Response, String>> {
    let n = jobs.len();
    if n == 0 {
        return Vec::new();
    }
    let workers = workers.clamp(1, n);
    let next = AtomicUsize::new(0);
    let (tx, rx) = mpsc::channel::<(usize, Result<Response, String>)>();
    let mut out: Vec<Option<Result<Response, String>>> = (0..n).map(|_| None).collect();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let tx = tx.clone();
            let next = &next;
            scope.spawn(move || loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(job) = jobs.get(i) else { break };
                if tx.send((i, fetch_one(client, job, budget))).is_err() {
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
pub(crate) fn fetch_one(client: &Client, job: &Job, budget: &Budget) -> Result<Response, String> {
    let grant = budget
        .grant(job.timeout, job.max_bytes)
        .map_err(|r| r.message().to_owned())?;
    let mut req = Request::get(job.url.clone());
    if let Some(custom) = &job.custom {
        req.method.clone_from(&custom.method);
        req.headers.clone_from(&custom.headers);
        req.body.clone_from(&custom.body);
    }
    if !req
        .headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("accept"))
    {
        req.headers.push(("Accept".into(), job.accept.into()));
    }
    req.timeout = Some(grant.timeout);
    req.max_response_bytes = Some(grant.max_bytes);
    req.referrer = job.referrer.clone();
    match client.fetch(&req) {
        Ok(resp) => {
            let network = job.url.starts_with("http");
            budget.record(resp.body.len(), network);
            Ok(resp)
        }
        Err(e) => Err(describe(&e)),
    }
}

fn describe(e: &NetError) -> String {
    e.to_string()
}
