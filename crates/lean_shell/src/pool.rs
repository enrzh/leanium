//! A bounded pool of fetch threads.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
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
    req.headers.push(("Accept".into(), job.accept.into()));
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
