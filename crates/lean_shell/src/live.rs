//! Keeps the scripts of a page running after it has been shown.
//!
//! A child of `scripts`, so that a live page goes through the same [`Driver`]
//! as a page that is only captured: which URLs a script may reach, how
//! resources are requested and how a hanging script is stopped is decided in
//! one place. Only the order of things is different here.

use super::*;
use crate::frames;
use crate::images::Asset;
use lean_js::{Activity, JsMemory, JsValue, MemoryPressure, Pending};
use loading::{Course, Phase};

/// Once a page has been loaded for so long, code caches are made of its scripts,
/// with the functions that were compiled by then; a little at a time.
const CODE_AFTER: Duration = Duration::from_secs(3);
const CODE_SLICE: Duration = Duration::from_millis(5);
/// When the page is left before that is done, the rest gets this long.
const CODE_END: Duration = Duration::from_millis(100);
/// What a page does when it is left ends after this time.
const LEAVE: Duration = Duration::from_millis(50);
/// The browser asks no longer than this which controls are valid.
const JUDGE: Duration = Duration::from_millis(500);
/// If a hidden page still has work after a slice, it rests for this many.
const HIDDEN_REST: u32 = 20;
/// Workers that compute are looked after this often.
const MIND: Duration = Duration::from_secs(1);

/// The parser gives way to other work after this time.
const PARSE_SLICE: Duration = Duration::from_millis(8);

/// The scripts of a page and their event loop.
pub(crate) struct Live {
    d: Driver,
    /// The scripts of the document, until all have run.
    course: Option<Course>,
    /// The next one of them is on its way.
    waiting: bool,
    /// `load` has been fired.
    loaded: bool,
    /// Script ran since timers were last looked at.
    stirred: bool,
    /// When the next timer is due.
    timer: Option<Instant>,
    /// What the page may do by itself.
    activity: Activity,
    /// A hidden page does nothing until then.
    rest: Option<Instant>,
    /// No timer wakes a page that was just hidden before this.
    quiet: Option<Instant>,
    /// When code caches are made next.
    code: Option<Instant>,
    /// Some were made already.
    keeps: bool,
}

impl Drop for Live {
    fn drop(&mut self) {
        frames::end_guests(&self.d.services, true);
        if self.d.guest {
            // Its timers, workers and databases, and what is on its way.
            let (js, me) = (self.d.js.clone(), self.d.services.borrow().frames.seat.me);
            js.page(|rt| js.windows().borrow_mut().unsettle(rt, me));
            js.forget();
            js.stir();
            return;
        }
        // What was made is written when the services are gone.
        if self.code.is_some_and(|at| self.keeps || at <= Instant::now()) {
            self.d.js.store_code_caches(CODE_END);
        }
    }
}

impl Live {
    /// Starts the engine. A failure gives the document back.
    pub fn new(input: DriverInput) -> Result<Live, Box<Failed>> {
        let loaded = input.adopts;
        Ok(Live {
            d: Driver::start(input)?,
            course: None,
            waiting: false,
            loaded,
            stirred: true,
            timer: None,
            activity: Activity::Active,
            rest: None,
            quiet: None,
            code: None,
            keeps: false,
        })
    }

    /// For what does not run script. Use [`run`](Self::run) otherwise.
    pub fn js(&self) -> &Js {
        &self.d.js
    }

    /// Whether the scripts of the browser are in the document. As long as they
    /// are not, no script knows of it.
    pub fn is_primed(&self) -> bool {
        self.d.hooks.is_empty()
    }

    /// See [`Windows::sync`].
    pub fn sync_windows(&mut self) {
        self.d.sync_windows();
    }

    /// See [`Driver::run_code`].
    pub fn run_code(&mut self, id: Option<u32>, code: &Url) {
        self.renew();
        self.d.run_code(id, code);
    }

    /// See [`Driver::run_frame_code`].
    pub fn run_frame_code(&mut self) {
        if self.d.services.borrow().frames.has_code() {
            self.renew();
            self.d.run_frame_code();
        }
    }

    pub fn has_other_windows(&self) -> bool {
        self.d.js.windows().borrow().is_stale()
    }

    /// Gives the next task its full time.
    fn renew(&mut self) {
        self.d.left = self.d.opts.scripts.budget;
        self.d.services.borrow_mut().layout_time = Duration::ZERO;
        // Kept for the report of a load; a live page has no end.
        self.d.services.borrow_mut().errors.truncate(1000);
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

    /// Runs the last script of the page.
    pub fn leave(&mut self, source: &str) {
        self.renew();
        // Whoever wanted another script to stop has got what he wanted.
        self.d.js.clear_interrupt();
        self.d.enter_for(LEAVE, |js| js.eval(source, "leanium:session").map(drop));
        // What it has posted to documents of other engines is on its way through
        // the stand-ins. No script of a page runs for that.
        let js = self.d.js.clone();
        self.d.enter_for(LEAVE, |rt| {
            js.windows().borrow().hear_out(rt, LEAVE);
            Ok(())
        });
    }

    /// Which form controls have a value that may be submitted; `None` for those
    /// that no such question is for, or if there was no time to find out. The
    /// page has a say in that, with `pattern` for one.
    pub fn are_valid(&mut self, controls: &[NodeId]) -> Vec<Option<bool>> {
        self.renew();
        let mut out = Vec::with_capacity(controls.len());
        self.d.enter_for(JUDGE, |js| {
            let end = Instant::now() + JUDGE;
            let mut left = controls.iter();
            while let Some(&n) = left.next().filter(|_| Instant::now() < end) {
                let valid = js.is_valid(n);
                // The one that was ended has said nothing.
                out.push(valid.filter(|_| Instant::now() < end));
            }
            Ok(())
        });
        out.resize(controls.len(), None);
        out
    }

    /// `document.fonts.ready` waits for the fonts that the document needs, also
    /// if it has come so fast that nobody has looked for these yet.
    fn expect_fonts(&mut self) {
        let some = {
            let services = self.d.services.borrow();
            !self.d.guest && !services.fonts_told && self.d.opts.load_fonts && self.d.js.with_document(|d| services.names_fonts(d))
        };
        if some {
            self.d.services.borrow_mut().fonts_told = true;
            self.run(|js| js.set_fonts_loading(true));
        }
    }

    /// Gets ready to run the scripts of the document.
    pub fn begin_document(&mut self) {
        self.renew();
        self.course = Some(self.d.begin_document(Some(PARSE_SLICE)));
    }

    /// Runs the next script of the document, or waits for it for `wait`.
    pub fn step_document(&mut self, wait: Duration) -> Step {
        let Some(mut course) = self.course.take() else { return Step::Done };
        self.renew();
        let step = self.d.step_document(&mut course, wait);
        self.waiting = step == Step::Waiting;
        if step == Step::Done {
            self.run(|js| js.hide_unslotted());
        } else {
            self.course = Some(course);
        }
        step
    }

    /// Whether only scripts are left that run after the document is parsed
    /// (`defer`, modules).
    pub fn only_deferred(&self) -> bool {
        self.course.as_ref().is_none_or(|c| c.phase == Phase::Deferred)
    }

    /// The document, while it is not complete with its style sheets.
    pub fn loading(&self) -> Option<&Loading> {
        self.d.loading.as_ref()
    }

    /// Waits for a missing style sheet for `wait`.
    pub fn await_sheets(&mut self, wait: Duration) {
        if let Some(l) = &mut self.d.loading {
            l.receive();
            l.await_sheets(wait);
        }
    }

    /// Finds out what `<img>` elements ask for and who is to hear of it. The
    /// session calls this once it knows the URL that script has given the page.
    pub fn mind_pictures(&mut self) {
        if self.d.services.borrow().pictures.has_news() {
            self.d.mind_pictures();
            self.stirred = true;
        }
    }

    /// The images and fonts to be sent for since the last call.
    pub fn take_assets(&mut self) -> Vec<(Asset, Job)> {
        self.d.loading.as_mut().map(|l| std::mem::take(&mut l.assets)).unwrap_or_default()
    }

    /// Handles what has arrived and what is due, for about `slice` at most.
    pub fn turn(&mut self, slice: Duration, now: Instant) {
        let behind = self.d.is_behind();
        if behind {
            self.d.seen = self.d.js.ran();
            self.d.prime_if_seen();
            self.d.collect();
            // What script of others has done here may have led to more.
            self.stirred = true;
        }
        if self.d.security.has_violations() {
            // Of a picture, say, which is not sent for here.
            self.d.collect();
            self.stirred = true;
        }
        if self.d.guest {
            return self.turn_guest(slice, now);
        }
        self.d.mind_workers((self.activity != Activity::Active).then_some(minder::HIDDEN_BUSY));
        // Before looking for what has arrived.
        let rung = self.d.services.borrow().bell.hush();
        self.advance(slice, now);
        self.stirred |= rung;
        if self.rest.is_some_and(|at| at > now) {
            return;
        }
        self.rest = None;
        if !(self.stirred || self.timer.is_some_and(|t| t <= now)) {
            return;
        }
        self.renew();
        let mut state = IdleState::Idle;
        self.d.enter_page(|js| {
            state = js.run_until_idle(slice);
            Ok(())
        });
        self.d.run_ready_modules();
        // Script may have read what it was behind with.
        let room = self.d.sockets.has_room(&self.d.js) || self.d.streams.has_room(&self.d.js);
        self.stirred = !self.d.answers.is_empty() || room;
        self.timer = match state {
            IdleState::Idle => None,
            IdleState::DeadlineReached if self.activity != Activity::Active => {
                self.rest = Some(Instant::now() + slice * HIDDEN_REST);
                self.rest
            }
            IdleState::DeadlineReached => Some(now),
            IdleState::WaitingForTimer { due_in_ms } => {
                // Far timers are looked at again once a day.
                let wait = Duration::from_secs_f64(due_in_ms.clamp(0.0, 86_400_000.0) / 1000.0);
                self.quiet.max(Some(Instant::now() + wait))
            }
        };
    }

    /// Has the documents in this one that share its engine do what is due.
    pub fn step_guests(&mut self, now: Instant) {
        frames::step_guests(&self.d.services, &self.d.js, now);
    }

    /// The same for a document in the engine of another one, whose turn runs
    /// the tasks of all.
    fn turn_guest(&mut self, slice: Duration, now: Instant) {
        self.d.services.borrow().bell.hush();
        self.advance(slice, now);
        self.d.run_ready_modules();
        let room = self.d.sockets.has_room(&self.d.js) || self.d.streams.has_room(&self.d.js);
        self.stirred = !self.d.answers.is_empty() || room;
    }

    /// Goes on with the document and what is on its way for it.
    fn advance(&mut self, slice: Duration, now: Instant) {
        if self.d.report_timings() {
            self.stirred = true;
        }
        if self.d.is_expecting() || !self.d.answers.is_empty() || self.d.services.borrow().has_post() {
            self.renew();
            self.d.deliver();
            let end = now + slice;
            while self.d.receive(Duration::ZERO) {
                if Instant::now() >= end {
                    // There may be more, of which nobody tells again.
                    self.d.services.borrow().bell.ring();
                    break;
                }
            }
            self.d.run_ready_modules();
        }
        if self.course.is_some() {
            let end = now + slice;
            while self.step_document(Duration::ZERO) == Step::Ran && Instant::now() < end {}
        }
        if self.course.is_none() {
            if let Some(l) = &mut self.d.loading {
                l.receive();
            }
            self.d.hear_sheets();
            if self.d.loading.as_ref().is_some_and(|l| !l.is_busy() && l.assets.is_empty()) {
                self.d.loading = None;
            }
        }
        if self.course.is_none() && !self.loaded {
            // `load` waits for the last of them too.
            self.d.follow_frames();
        }
        if self.course.is_none() && !self.loaded && !self.d.pending_before_load() {
            self.loaded = true;
            self.expect_fonts();
            self.run(|js| js.fire_load());
            self.d.security.end_load();
            self.d.mind_media();
            self.stirred = true;
            let keeps = !self.d.guest && self.d.services.borrow().code.is_some();
            self.code = keeps.then(|| Instant::now() + CODE_AFTER);
        }
        if self.code.is_some_and(|at| at <= now) {
            self.keep_code(CODE_SLICE);
        }
    }

    /// When [`turn`](Self::turn) has work next, results from the network aside.
    pub fn due(&self, now: Instant) -> Option<Instant> {
        let ready = match self.course {
            Some(_) => !self.waiting,
            None => !self.loaded && !self.d.pending_before_load(),
        };
        let posted = self.d.services.borrow().frames.has_post();
        let mut at = if self.stirred || ready || self.d.is_behind() || posted || self.d.services.borrow().bell.has_rung() || self.d.security.has_violations() || self.d.services.borrow().pictures.has_news() {
            Some(self.rest.unwrap_or(now))
        } else {
            self.timer
        };
        let working = !self.d.guest && self.d.js.workers().iter().any(|w| w.busy_for().is_some());
        let queued = self.d.streams.due().map(|after| now + after);
        for other in [self.code, queued, working.then(|| now + MIND)].into_iter().flatten() {
            at = Some(at.map_or(other, |at| at.min(other)));
        }
        at
    }

    /// Whether messages may arrive that nobody tells the owner of the page about.
    pub fn is_deaf(&self) -> bool {
        !self.d.guest && !self.d.services.borrow().bell.has_outer() && (!self.d.js.workers().is_empty() || self.d.hears() || self.d.media.is_busy())
    }

    /// Stores code caches for about `most`, or plans to go on.
    pub fn keep_code(&mut self, most: Duration) {
        self.code = None;
        if self.d.services.borrow().code.is_none() {
            return;
        }
        self.keeps = true;
        if self.d.js.store_code_caches(most) {
            self.code = Some(Instant::now() + MIND / 10);
        } else if let Some(code) = &mut self.d.services.borrow_mut().code {
            code.save();
        }
    }

    /// Says what the page and its workers may do by themselves.
    pub fn set_activity(&mut self, activity: Activity) {
        self.activity = activity;
        self.d.js.set_activity(activity);
        (self.rest, self.stirred) = (None, true);
        self.quiet = match activity {
            Activity::Background { min_interval } => {
                Some(Instant::now() + Duration::from_secs_f64(min_interval.clamp(0.0, 60_000.0) / 1000.0))
            }
            _ => None,
        };
        self.d.media.suspend(activity == Activity::Frozen);
        self.d.services.borrow().web_audio.suspend(activity == Activity::Frozen);
        if activity == Activity::Frozen {
            self.d.end_sockets();
            self.d.end_streams();
            self.d.services.borrow().calls.end();
            // They would go on, and nobody would look after them.
            if !self.d.guest {
                self.stop_busy(Duration::ZERO, "the page was frozen");
            }
        }
    }

    /// Ends the workers that compute for longer than `most`.
    fn stop_busy(&mut self, most: Duration, why: &str) {
        for w in self.d.js.workers() {
            if w.busy_for().is_some_and(|busy| busy > most) {
                self.d.stop_worker(&w, why);
            }
        }
    }

    pub fn low_memory(&mut self, pressure: MemoryPressure) {
        if pressure == MemoryPressure::Critical && self.activity != Activity::Active {
            self.stop_busy(MIND, "memory is short");
        }
        if pressure == MemoryPressure::Critical {
            self.d.security.drop_preloads();
        }
        self.d.js.low_memory(pressure);
    }

    /// See [`JsRuntime::pending`].
    pub fn pending(&self, within: Duration) -> Pending {
        self.d.js.pending(within)
    }

    /// Whether script waits for the answer to a request.
    pub fn is_asking(&self) -> bool {
        self.d.streams.waiting() > 0
    }

    /// Whether the page is connected to a server that may send something at any
    /// time.
    pub fn is_connected(&self) -> bool {
        self.d.hears()
    }

    /// The players.
    pub fn media(&mut self) -> &mut crate::media::PageMedia {
        &mut self.d.media
    }

    /// Whether a player or an `AudioContext` is to be heard, or the page hears or sees the user.
    pub fn is_heard(&self) -> bool {
        self.d.media.is_heard() || self.d.services.borrow().web_audio.is_heard() || self.d.services.borrow().tracks.is_live()
    }

    /// Requests under way for scripts and style sheets.
    pub fn in_flight(&self) -> usize {
        self.d.orders.in_flight + usize::from(self.d.loading.as_ref().is_some_and(Loading::is_busy))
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

    /// Whether scripts observe the layout, and whether they wait to hear of it.
    pub fn observes_layout(&self) -> bool {
        self.d.js.observes_layout()
    }

    pub fn wants_layout_delivery(&self) -> bool {
        self.d.js.wants_layout_delivery()
    }

    pub fn deliver_layout(&mut self) {
        self.run(|js| js.deliver_layout());
    }

    /// The changes to the document since the last call.
    pub fn take_mutations(&mut self) -> Mutations {
        self.d.drain_mutations();
        self.d.mind_links();
        std::mem::take(&mut self.d.mutations)
    }

    /// Ends the fetch threads. From now on there are fewer. Only without requests
    /// under way.
    pub fn shrink_pool(&mut self, workers: usize) {
        if self.d.orders.in_flight == 0 {
            self.d.orders.rest(workers);
        }
    }

    pub fn memory(&mut self) -> JsMemory {
        if self.d.guest {
            // The engine counts for the document that it was made for.
            return JsMemory::default();
        }
        self.d.js.memory_usage()
    }
}
