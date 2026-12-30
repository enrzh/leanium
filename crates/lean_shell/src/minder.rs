//! The workers of a page.
//!
//! They run on threads of their own, so the watchdog of the page does not reach
//! them. The standard lets them compute for as long as they like; the limits
//! are ours. A captured page waits for its workers, and one that runs for half
//! of the budget without a break is ended. On a page that stays open only
//! workers of a hidden page have a limit, see [`HIDDEN_BUSY`]. Together with the
//! page all of them may use as much heap as the page alone; beyond that the
//! largest one is ended. The page hears of an `error` event in each case.

use super::*;
use lean_js::FetchWorker;

/// A worker of a hidden page may compute for this long without a break.
pub(super) const HIDDEN_BUSY: Duration = Duration::from_secs(30);
/// Heaps are looked at this often.
const EVERY: Duration = Duration::from_millis(100);
/// A worker is at rest once it was seen so for this long: between the moment it
/// takes a message and the one it says that it is at work, it looks idle.
const CALM: Duration = Duration::from_millis(5);

struct Rules {
    /// For what the worker imports.
    imports: Arc<PageSecurity>,
    /// For what it asks for with `fetch` and the like.
    requests: Arc<PageSecurity>,
}

#[derive(Default)]
pub(super) struct Minder {
    /// What workers may do that go by other rules than the page.
    rules: HashMap<u32, Rules>,
    /// Were told to end.
    stopped: HashSet<u32>,
    looked: Option<Instant>,
    calm: Option<Instant>,
    /// A recurring worker cannot start another quiet period for its timers.
    timers_until: Option<Instant>,
}

#[derive(Debug, PartialEq)]
pub(super) enum Settle {
    Continue,
    CheckTimers,
    Finish,
}

impl Minder {
    fn settle(&self, now: Instant, page_work: bool, busy: bool) -> Settle {
        if page_work {
            Settle::Continue
        } else if self.timers_until.is_some_and(|until| now >= until) {
            Settle::Finish
        } else if busy {
            Settle::Continue
        } else {
            Settle::CheckTimers
        }
    }
}

#[test]
fn worker_grace_ends_with_messages_pending() {
    let start = Instant::now();
    let end = start + QUIET;
    let mut minder = Minder::default();
    let pending = true;
    assert_eq!(minder.settle(start, false, false), Settle::CheckTimers);
    assert_eq!(minder.settle(end, false, pending), Settle::Continue);
    minder.timers_until = Some(end);
    assert_eq!(minder.settle(start, false, pending), Settle::Continue);
    assert_eq!(minder.settle(end + SLICE, true, pending), Settle::Continue);
    assert_eq!(minder.settle(end + SLICE, false, pending), Settle::Finish);
    assert_eq!(minder.settle(end, false, pending), Settle::Finish);
}

/// See [`Driver::awaits_pictures`].
const PICTURE_WAIT: Duration = Duration::from_millis(1500);

impl Driver {
    /// Sends for the scripts that workers have asked for.
    pub(super) fn send_for_workers(&mut self) {
        let requests = std::mem::take(&mut self.services.borrow_mut().worker_scripts);
        for request in requests {
            let first = matches!(request.kind, WorkerScriptKind::Classic | WorkerScriptKind::Module);
            let Some(url) = Url::parse(&request.url).ok().filter(|u| allowed(&self.page_url, u)) else {
                self.answers.push_back(Answer::Worker(request.id, Err("the URL is not allowed".into())));
                continue;
            };
            let job = script_job(PageSecurity::worker_request(&request, url), &self.opts);
            let rules = match self.minder.rules.get(&request.worker) {
                _ if request.kind == WorkerScriptKind::AudioWorklet => self.security.clone(),
                Some(rules) if request.kind == WorkerScriptKind::JsonImport => rules.requests.clone(),
                Some(rules) => rules.imports.clone(),
                // The page starts it.
                None if first => self.security.clone(),
                // Also before it has asked for anything else: it could read
                // JSON that is only for the page.
                None if request.referrer.starts_with("data:") => {
                    let origin = "null".to_owned();
                    self.rules_of(Some(&FetchWorker { id: request.worker, url: request.referrer.clone(), origin }))
                }
                None => Arc::new(self.security.silent()),
            };
            self.orders.send(Tag::Worker(request.id, request.worker, first), job, &rules);
        }
    }

    /// The rules for a request of a worker, or of the page itself. Those of a
    /// worker from the network came with its script. One from a `blob:` or
    /// `data:` URL has those of the page, but in the latter case an origin that
    /// has nothing in common with any other.
    pub(super) fn rules_of(&mut self, worker: Option<&FetchWorker>) -> Arc<PageSecurity> {
        let Some(worker) = worker else { return self.security.clone() };
        if let Some(rules) = self.minder.rules.get(&worker.id) {
            return rules.requests.clone();
        }
        if !worker.is_opaque() || self.security.origin().is_opaque() {
            return Arc::new(self.security.silent());
        }
        let own = Arc::new(self.security.of_opaque_worker());
        self.minder.rules.insert(worker.id, Rules { imports: own.clone(), requests: own.clone() });
        own
    }

    /// The text of a script for a worker.
    pub(super) fn worker_source(
        &mut self,
        worker: u32,
        first: bool,
        result: Result<SubresourceResponse, String>,
    ) -> Result<WorkerSource, String> {
        self.report.fetched += 1;
        let response = result?.into_internal();
        if !(200..300).contains(&response.status) {
            return Err(format!("HTTP {}", response.status));
        }
        let mut allow_eval = self.security.allows_eval() && self.security.allows_wasm();
        if first {
            let running: HashSet<u32> = self.js.workers().iter().map(|w| w.id()).collect();
            self.minder.rules.retain(|id, _| running.contains(id));
            self.services.borrow_mut().worker_pages.retain(|id, _| running.contains(id));
            self.minder.stopped.retain(|id| running.contains(id));
            let url = Url::parse(&response.final_url).ok().filter(|u| matches!(u.scheme(), "http" | "https"));
            if let Some(url) = url {
                // It has the origin of the page that made it, whoever has answered.
                if !self.security.origin().is_origin_of(&url) {
                    return Err("the script came from another origin".into());
                }
                let own = PageSecurity::new(&url, &response.headers, None).beside(&self.security);
                // A worker has the origin of its URL, and runs scripts or is
                // none: so it does not start if either is taken from it.
                if ["allow-scripts", "allow-same-origin"].iter().any(|a| own.is_sandboxed(a)) {
                    return Err("its Content-Security-Policy puts it into a sandbox".into());
                }
                allow_eval = own.allows_eval() && own.allows_wasm();
                let imports = Arc::new(self.security.for_worker(&url, &response.headers));
                let requests = Arc::new(self.security.of_worker(&url, &response.headers));
                self.minder.rules.insert(worker, Rules { imports, requests });
                self.services.borrow_mut().worker_pages.insert(worker, own);
            }
        }
        let mime = crate::security::declared_type(&response.headers).unwrap_or_default();
        // Scripts of workers are always UTF-8.
        let (source, _) = encoding_rs::UTF_8.decode_with_bom_removal(&response.body);
        Ok(WorkerSource { url: response.final_url, mime, source: source.into_owned(), allow_eval })
    }

    /// Whether the page is not finished because of a request or a worker.
    pub(super) fn awaits(&mut self) -> bool {
        self.awaits_other_work() || self.workers_work()
    }

    /// Work that would keep the page waiting even without a worker timer.
    pub(super) fn awaits_other_work(&self) -> bool {
        self.awaits_pictures() || self.orders.awaited() > 0 || self.sockets.awaited() || self.media.awaited() || self.services.borrow().frames.is_busy()
    }

    /// Before `load` a page waits for all pictures, later only a while: pages
    /// tell others what the user does by asking for one.
    fn awaits_pictures(&self) -> bool {
        let services = self.services.borrow();
        if services.is_loaded { services.pictures.is_waiting_since(PICTURE_WAIT) } else { services.pictures.is_waiting() }
    }

    /// Whether a worker starts, computes, or has a message to deal with, or the
    /// page has one from a worker. Sleeping timers do not block the page clock.
    pub(super) fn workers_work(&mut self) -> bool {
        if self.js.workers().is_empty() {
            return false;
        }
        let pending = self.js.pending(Duration::ZERO);
        if pending.workers + pending.tasks > 0 {
            self.minder.calm = None;
            return true;
        }
        self.minder.calm.get_or_insert_with(Instant::now).elapsed() < CALM
    }

    pub(super) fn settle_step(&mut self, changed: bool, quiet: bool) -> Settle {
        let now = Instant::now();
        let network = self.awaits_other_work();
        let busy = changed || (!network && self.workers_work()) || !quiet;
        // A message may have started work on the page. Only override a
        // continuing turn when the extra wait is solely for the worker.
        let page_work = network || (busy && self.minder.timers_until.is_some()
            && (self.wants_frame() || self.js.page(|js| js.has_page_timer_within(TIMER_CAP_MS))));
        self.minder.settle(now, page_work, busy)
    }

    /// Only after the page would finish, give worker timers (including frames)
    /// the rest of the quiet period. Their clock never skips with the page.
    pub(super) fn worker_timer_wait(&mut self, quiet_until: Instant) -> Option<Duration> {
        let until = self.minder.timers_until.unwrap_or(quiet_until);
        let left = until.saturating_duration_since(Instant::now()).min(self.left.saturating_sub(POLL));
        if left.is_zero() || !self.js.workers().iter().any(|w| w.has_timer(left)) {
            return None;
        }
        self.minder.timers_until = Some(until);
        self.minder.calm = None;
        Some(left.min(POLL))
    }

    /// Avoid spending the last part of the budget on a full poll after a timer.
    pub(super) fn worker_poll(&self) -> (Duration, For) {
        // The calm check belongs to the timer wait only while a request
        // does not keep the page waiting in its own right.
        if let Some(until) = self.minder.timers_until.filter(|_| !self.awaits_other_work()) {
            let time = POLL.min(self.left.saturating_sub(POLL).max(CALM));
            (time.min(until.saturating_duration_since(Instant::now())), For::Timer)
        } else {
            (POLL, For::Network)
        }
    }

    /// Ends workers that compute for longer than `most` without a break, and the
    /// largest one if all together need too much memory.
    pub(super) fn mind_workers(&mut self, most: Option<Duration>) {
        let workers = self.js.workers();
        if workers.is_empty() || self.minder.looked.is_some_and(|at| at.elapsed() < EVERY) {
            return;
        }
        self.minder.looked = Some(Instant::now());
        for w in &workers {
            if most.zip(w.busy_for()).is_some_and(|(most, busy)| busy > most) {
                self.stop_worker(w, "it ran for too long without a break");
            }
        }
        let live = || workers.iter().filter(|w| !self.minder.stopped.contains(&w.id()));
        let theirs: usize = live().map(|w| w.heap()).sum();
        if theirs == 0 {
            return;
        }
        let own = self.js.memory_usage();
        if own.heap_total + own.external + theirs > self.opts.scripts.buffer_limit() {
            let live = workers.iter().filter(|w| !self.minder.stopped.contains(&w.id()));
            if let Some(largest) = live.max_by_key(|w| w.heap()) {
                self.stop_worker(largest, "the page and its workers use too much memory");
            }
        }
    }

    pub(super) fn stop_worker(&mut self, worker: &lean_js::WorkerHandle, why: &str) {
        if !self.minder.stopped.insert(worker.id()) {
            return;
        }
        worker.terminate();
        self.report.workers_stopped += 1;
        let url: String = worker.url().chars().take(160).collect();
        let note = format!("a worker was ended, as {why}: {url}");
        if self.opts.scripts.console {
            eprintln!("leanium: {note}");
        }
        let notes = &mut self.services.borrow_mut().notes;
        if notes.len() < 1000 {
            notes.push(note);
        }
    }
}
