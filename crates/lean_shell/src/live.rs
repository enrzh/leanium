//! Keeps the scripts of a page running after it has been shown.
//!
//! A child of `scripts`, so that a live page goes through the same [`Driver`]
//! as a page that is only captured: which URLs a script may reach, how
//! resources are requested and how a hanging script is stopped is decided in
//! one place. Only the order of things is different here.

use super::*;
use lean_js::{JsHost, JsMemory, JsValue};

/// The plan of a page that has event handlers but no `<script>`.
pub(crate) fn no_scripts() -> Plan {
    Plan { scripts: Vec::new(), import_maps: Vec::new(), preloads: Vec::new() }
}

/// What a [`Live`] is made from.
pub(crate) struct LiveInput<'a> {
    pub document: Document,
    pub plan: Option<Plan>,
    pub page_url: &'a Url,
    pub opts: &'a LoadOptions,
    pub fetcher: Fetcher<Tag>,
    pub services: Rc<RefCell<Services>>,
    pub host: Box<dyn JsHost>,
    pub errors: &'a mut Vec<ResourceError>,
}

/// The scripts of a page and their event loop.
pub(crate) struct Live<'a> {
    d: Driver<'a>,
    /// `load` has been fired.
    loaded: bool,
    /// Script ran since timers were last looked at.
    stirred: bool,
    /// When the next timer is due.
    timer: Option<Instant>,
}

impl<'a> Live<'a> {
    /// Starts the engine. A failure gives the document back.
    pub fn new(input: LiveInput<'a>) -> Result<Live<'a>, Box<(String, Document)>> {
        let LiveInput { document, plan, page_url, opts, fetcher, services, host, errors } = input;
        let vp = opts.viewport;
        let config = JsConfig {
            mode: if opts.scripts.jitless { JsMode::Jitless } else { JsMode::Jit },
            max_old_space: Some(opts.scripts.max_heap),
            semi_space: Some(2 << 20),
            max_array_buffers: opts.scripts.max_heap,
            viewport: (vp.width as u32, vp.height as u32),
            device_pixel_ratio: f64::from(vp.device_pixel_ratio),
            ..JsConfig::default()
        };
        let js = JsRuntime::new_or_return(config, host, document, page_url.as_str()).map_err(|failed| {
            let (error, document) = *failed;
            Box::new((error.to_string(), document))
        })?;
        let plan = plan.unwrap_or_else(no_scripts);
        let modules = plan.scripts.iter().filter(|s| s.module).filter_map(|s| s.url.clone());
        let early = modules.chain(plan.preloads.iter().cloned()).map(|url| (url, None)).collect();
        let in_flight = plan.scripts.iter().filter(|s| s.url.is_some()).count() + plan.preloads.len();
        let mut d = Driver {
            watchdog: Watchdog::new(js.interrupt_handle()),
            js,
            services,
            fetcher,
            page_url,
            opts,
            scripts: plan.scripts,
            early,
            wanted: Vec::new(),
            inserted_modules: Vec::new(),
            answers: VecDeque::new(),
            blocking: 0,
            in_flight,
            left: opts.scripts.budget,
            report: ScriptReport::default(),
            mutations: Mutations::default(),
            errors,
        };
        for map in &plan.import_maps {
            d.enter(|js| js.set_import_map(map));
        }
        Ok(Live { d, loaded: false, stirred: true, timer: None })
    }

    pub fn js(&self) -> &JsRuntime {
        &self.d.js
    }

    /// For what does not run script. Use [`run`](Self::run) otherwise.
    pub fn js_mut(&mut self) -> &mut JsRuntime {
        &mut self.d.js
    }

    /// Gives the next task its full time.
    fn renew(&mut self) {
        self.d.left = self.d.opts.scripts.budget;
        self.d.services.borrow_mut().layout_time = Duration::ZERO;
        // Kept for the report of a load; a live page has no end.
        self.d.errors.truncate(1000);
        self.stirred = true;
    }

    /// Runs script as a task of its own.
    pub fn run<R>(&mut self, f: impl FnOnce(&mut JsRuntime) -> R) -> Option<R> {
        self.renew();
        let mut out = None;
        self.d.enter(|js| {
            out = Some(f(js));
            Ok(())
        });
        out
    }

    /// Evaluates a script of the browser.
    pub fn eval(&mut self, source: &str) -> Result<JsValue, String> {
        self.run(|js| js.eval(source, "leanium:session"))
            .unwrap_or_else(|| Ok(JsValue::Undefined))
            .map_err(|e| e.to_string())
    }

    /// Runs the page's own scripts up to `DOMContentLoaded`. Returns early
    /// when `cancelled` says so. Mirrors the first half of `Driver::page`.
    pub fn run_document(&mut self, cancelled: &dyn Fn() -> bool) {
        let started = Instant::now();
        self.renew();
        let d = &mut self.d;
        for i in 0..d.scripts.len() {
            let script = &mut d.scripts[i];
            d.js.mark_script_started(script.node);
            if script.module {
                let inline = match &script.source {
                    Source::Ready(Ok((text, _))) => Some(text.clone()),
                    Source::Ready(Err(_)) => continue,
                    _ => None,
                };
                let url = script.url.clone().unwrap_or_else(|| d.page_url.to_string());
                let module = d.js.add_module_script(script.node, &url, inline.as_deref());
                script.source = Source::Module(module);
            }
        }
        // An `async` script can be here before the first script runs, but the
        // parser would have run the ones in front of it by then. Until those
        // are done it counts as one in order, so that nobody starts it.
        let mut held: VecDeque<usize> = (0..d.scripts.len()).filter(|i| d.scripts[*i].when == When::Async).collect();
        for i in &held {
            d.scripts[*i].when = When::InOrder;
        }
        d.collect();
        d.deliver();
        for phase in [When::InOrder, When::Deferred] {
            for i in 0..d.scripts.len() {
                if held.front() == Some(&i) {
                    held.pop_front();
                    d.scripts[i].when = When::Async;
                    if d.is_ready(i) {
                        d.run(i);
                    }
                    continue;
                }
                if d.scripts[i].when != phase {
                    continue;
                }
                while !d.is_ready(i) && d.in_flight > 0 && !d.left.is_zero() && !d.overall_deadline_passed(started) {
                    if cancelled() {
                        return;
                    }
                    d.receive(Duration::from_millis(20));
                }
                while d.receive(Duration::ZERO) {}
                d.run_ready_modules();
                if cancelled() {
                    return;
                }
                d.run(i);
            }
        }
        d.run_ready_modules();
        d.enter(|js| {
            js.fire_dom_content_loaded();
            Ok(())
        });
    }

    /// Handles what has arrived and what is due, for about `slice` at most.
    /// With `timers` off, only the network is served.
    pub fn turn(&mut self, slice: Duration, timers: bool, now: Instant) {
        if self.d.in_flight > 0 || !self.d.answers.is_empty() {
            self.renew();
            self.d.deliver();
            let end = now + slice;
            while self.d.receive(Duration::ZERO) && Instant::now() < end {}
            self.d.run_ready_modules();
        }
        if !self.loaded && !self.d.pending_before_load() {
            self.loaded = true;
            self.run(|js| js.fire_load());
        }
        if !timers || !(self.stirred || self.timer.is_some_and(|t| t <= now)) {
            return;
        }
        self.renew();
        let mut state = IdleState::Idle;
        self.d.enter(|js| {
            state = js.run_until_idle(slice);
            Ok(())
        });
        self.d.run_ready_modules();
        self.stirred = !self.d.answers.is_empty();
        self.timer = match state {
            IdleState::Idle => None,
            IdleState::DeadlineReached => Some(now),
            IdleState::WaitingForTimer { due_in_ms } => {
                // Far timers are looked at again once a day.
                let wait = Duration::from_secs_f64(due_in_ms.clamp(0.0, 86_400_000.0) / 1000.0);
                Some(Instant::now() + wait)
            }
        };
    }

    /// When [`turn`](Self::turn) has work next, results from the network aside.
    pub fn due(&self, now: Instant) -> Option<Instant> {
        if self.stirred || !self.loaded && !self.d.pending_before_load() {
            return Some(now);
        }
        self.timer
    }

    /// Requests under way.
    pub fn in_flight(&self) -> usize {
        self.d.in_flight
    }

    pub fn loaded(&self) -> bool {
        self.loaded
    }

    pub fn wants_frame(&self) -> bool {
        self.d.js.wants_animation_frame()
    }

    pub fn animation_frame(&mut self) {
        self.run(|js| js.run_animation_frame());
    }

    /// The changes to the document since the last call.
    pub fn take_mutations(&mut self) -> Mutations {
        self.d.drain_mutations();
        std::mem::take(&mut self.d.mutations)
    }

    /// Replaces the fetch threads by fewer. Only without requests under way.
    pub fn shrink_pool(&mut self, make: impl FnOnce() -> Fetcher<Tag>) {
        if self.d.in_flight == 0 {
            self.d.fetcher = make();
        }
    }

    pub fn memory(&mut self) -> JsMemory {
        self.d.js.memory_usage()
    }
}
