//! The runtime the embedder drives.

use std::cell::{Cell, OnceCell, RefCell};
use std::fmt;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_dom::{atoms, Document, NodeId};

use crate::bindings::{wrap, Templates};
use crate::codecache::{self, CodeCacheStats};
use crate::error::{JsError, JsErrorKind};
use crate::event_loop::{self, Activity, IdleState, Pending, Queues};
use crate::events::EventTarget as Target;
use crate::ffi::{self, Entered, Slot};
use crate::frames::{self, FrameId, FrameInit, Frames, Place};
use crate::host::{DomView, FetchResponse, JsHost, ResponseInfo, ResponseKind};
use crate::limits::{self, JsLimits};
use crate::messages::{Family, Mailbox, Ports};
use crate::modules::{self, ModuleRequest, ModuleScript, ModuleSource};
use crate::mutation::Mutations;
use crate::parsing::Parsing;
use crate::platform::{self, JsMode};
use crate::policy::{self, ScriptMeta};
use crate::scripts::{self, ResourceRequest};
use crate::sockets::{self, SocketClose, SocketEvent, SocketMessage};
use crate::state::{Heap, Hooks, Shared, State, MIN_COLLECT};
use crate::streams::{self, Piece};
use crate::timing::PerformanceRecord;
use crate::strings::js_str;
use crate::workers::{self, Inside, WorkerHandle, WorkerSource, Workers};
use crate::writing;

/// One function; the parts share its scope. V8 reads the text, which has to be
/// ASCII, from the executable instead of keeping a copy in each heap.
// The check for ASCII walks through a megabyte.
#[allow(long_running_const_eval)]
pub(crate) static PRELUDE: v8::OneByteConst = v8::String::create_external_onebyte_const(
    concat!(
        include_str!("prelude.js"),
        include_str!("prelude_dom.js"),
        include_str!("prelude_shorthands.js"),
        include_str!("prelude_text.js"),
        include_str!("prelude_inputs.js"),
        include_str!("prelude_html.js"),
        include_str!("prelude_net.js"),
        include_str!("prelude_streams.js"),
        include_str!("prelude_more.js"),
        include_str!("prelude_svg_units.js"),
        include_str!("prelude_work.js"),
        include_str!("prelude_canvas.js"),
        include_str!("prelude_webgl.js"),
        include_str!("prelude_idb.js"),
        include_str!("prelude_apis.js"),
        include_str!("prelude_xpath.js"),
        include_str!("prelude_animations.js"),
        include_str!("prelude_events.js"),
        include_str!("prelude_editing.js"),
        include_str!("prelude_media.js"),
        include_str!("prelude_mse.js"),
        include_str!("prelude_frames.js"),
        include_str!("prelude_service.js"),
        include_str!("prelude_locks.js"),
        include_str!("prelude_worklet.js"),
        include_str!("prelude_audio.js"),
        include_str!("prelude_capture.js"),
        include_str!("prelude_recorder.js"),
        include_str!("prelude_calls.js"),
        include_str!("prelude_url_pattern.js"),
        include_str!("prelude_user.js"),
        include_str!("prelude_handles.js"),
        include_str!("prelude_highlights.js"),
        include_str!("prelude_sites.js"),
        include_str!("prelude_desktop.js"),
        include_str!("prelude_webauthn.js"),
        include_str!("prelude_compat.js"),
        include_str!(concat!(env!("OUT_DIR"), "/bootstrap.js")),
        include_str!("prelude_end.js"),
    )
    .as_bytes(),
);

/// Names, and those to rehearse with their arguments.
type BootstrapLists = (&'static [&'static str], &'static [(&'static str, &'static str)]);
/// What `build.rs` found in `bootstrap.list`.
static LISTED: BootstrapLists = include!(concat!(env!("OUT_DIR"), "/bootstrap.rs"));
pub(crate) static BOOTSTRAPS: &[&str] = LISTED.0;
pub(crate) static REHEARSED: &[(&str, &str)] = LISTED.1;

/// The name of the script that the prelude is. See [`crate::stacks`].
pub(crate) const PRELUDE_NAME: &str = "lean_js:prelude";

/// Settings of a [`JsRuntime`].
#[derive(Clone, Debug)]
pub struct JsConfig {
    /// With or without JIT; the same for all runtimes of a process.
    pub mode: JsMode,
    /// Limit for long-lived objects in bytes. `None` leaves V8's default
    /// (gigabytes). A script that hits it is stopped with
    /// [`JsErrorKind::OutOfMemory`].
    pub max_old_space: Option<usize>,
    /// Size of one semi-space in bytes: the buffer for new objects. Smaller
    /// saves up to three times this amount, but collects more often.
    pub semi_space: Option<usize>,
    /// Stack V8 may use, in bytes from the start of the thread's stack. Like
    /// the mode, the first runtime of a process decides for all. `None`
    /// leaves that value, or V8's default of just under 1 MB.
    pub stack_size: Option<usize>,
    /// `navigator.userAgent`
    pub user_agent: String,
    /// `navigator.languages`, and the first is `navigator.language`. Each without a comma.
    pub languages: Vec<String>,
    /// `window.innerWidth` and `innerHeight`
    pub viewport: (u32, u32),
    /// `window.devicePixelRatio`
    pub device_pixel_ratio: f64,
    /// Bytes script may hold in array buffers and memories of WebAssembly.
    /// Allocations beyond it throw a `RangeError`.
    pub max_array_buffers: usize,
    /// Bounds on timers, nodes, strings and the like.
    pub limits: JsLimits,
    /// The origin of the page is one like no other, whatever its address: a sandbox has
    /// taken it away.
    pub opaque_origin: bool,
    /// `navigator.pdfViewerEnabled`: the browser shows PDF files itself. The lists of plugins and
    /// of their types follow from it.
    pub pdf_viewer: bool,
}

impl Default for JsConfig {
    /// For a foreground tab: JIT, V8's own heap sizing.
    fn default() -> Self {
        JsConfig {
            mode: JsMode::Jit,
            max_old_space: None,
            semi_space: None,
            stack_size: None,
            user_agent: "Mozilla/5.0 (compatible; Leanium/0.0)".to_owned(),
            languages: vec!["en-US".to_owned()],
            viewport: (1280, 720),
            device_pixel_ratio: 1.0,
            max_array_buffers: 512 << 20,
            limits: JsLimits::default(),
            opaque_origin: false,
            pdf_viewer: false,
        }
    }
}

impl JsConfig {
    /// Reduced heap: 1 MB semi-spaces and at most 128 MB of old space.
    pub fn small() -> Self {
        JsConfig {
            max_old_space: Some(128 << 20),
            semi_space: Some(1 << 20),
            ..Self::default()
        }
    }
}

/// The result of a script, copied out of the JavaScript heap.
#[derive(Clone, Debug, PartialEq)]
pub enum JsValue {
    /// `undefined`
    Undefined,
    /// `null`
    Null,
    /// A boolean.
    Bool(bool),
    /// A number.
    Number(f64),
    /// A string. Lone surrogates become U+FFFD.
    String(String),
    /// Anything else, as V8 describes it (`#<Object>`, `[object Array]`).
    Other(String),
}

impl fmt::Display for JsValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JsValue::Undefined => f.write_str("undefined"),
            JsValue::Null => f.write_str("null"),
            JsValue::Bool(b) => b.fmt(f),
            JsValue::Number(n) => n.fmt(f),
            JsValue::String(s) | JsValue::Other(s) => f.write_str(s),
        }
    }
}

/// Memory of one runtime, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JsMemory {
    /// Live and not yet collected objects on the V8 heap.
    pub heap_used: usize,
    /// Memory V8 has reserved for its heap.
    pub heap_total: usize,
    /// The part of `heap_total` that is resident.
    pub heap_physical: usize,
    /// What the heap may grow to before scripts are stopped.
    pub heap_limit: usize,
    /// Memory outside the heap that V8 objects keep alive, such as array
    /// buffers and static node lists.
    pub external: usize,
    /// Memory V8 allocated with `malloc`.
    pub malloced: usize,
    /// Machine code and its metadata.
    pub code: usize,
    /// Bytecode and its metadata.
    pub bytecode: usize,
    /// V8's handle blocks, mostly one handle per node wrapper.
    pub global_handles: usize,
    /// Nodes that have a wrapper object.
    pub wrappers: usize,
    /// Rust-side tables: wrapper table, tree index, collections, change log.
    pub wrapper_table: usize,
    /// What V8 has reserved for the heaps of the page's workers, as of when they
    /// last came to rest.
    pub worker_heaps: usize,
    /// Contexts of documents: that of the page, those of frames in which script
    /// ran, and those of documents that are gone but still held by script.
    pub contexts: usize,
}

/// How badly memory is needed, for [`JsRuntime::low_memory`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryPressure {
    /// Caches are dropped and a collection begins; takes well under a
    /// millisecond at once.
    Moderate,
    /// Everything that can be freed is, as in [`JsRuntime::collect_garbage`],
    /// which takes milliseconds.
    Critical,
}

/// Stops a running script from another thread.
#[derive(Clone)]
pub struct InterruptHandle(v8::IsolateHandle);

impl InterruptHandle {
    /// Makes the running script fail with [`JsErrorKind::Terminated`]. If none
    /// runs, the next one is hit. Returns false if the runtime is gone.
    pub fn interrupt(&self) -> bool {
        self.0.terminate_execution()
    }
}

/// A V8 isolate with the context of one document.
///
/// Several runtimes may live on one thread. The type is not `Send`.
pub struct JsRuntime {
    // Dropped first: handles become inert once the isolate is gone.
    isolate: v8::OwnedIsolate,
    _tasks: platform::Forget,
    /// The document the methods are about: that of the page, or for the time of
    /// [`JsRuntime::in_frame`] that of a frame.
    shared: Rc<Shared>,
}

impl JsRuntime {
    /// Creates the isolate and a context for `document`.
    pub fn new(
        config: JsConfig,
        host: Box<dyn JsHost>,
        document: Document,
        url: &str,
    ) -> Result<JsRuntime, JsError> {
        JsRuntime::new_or_return(config, host, document, url).map_err(|failed| failed.0)
    }

    /// Like [`JsRuntime::new`], but a failure gives the document back.
    pub fn new_or_return(
        config: JsConfig,
        host: Box<dyn JsHost>,
        document: Document,
        url: &str,
    ) -> Result<JsRuntime, Box<(JsError, Document)>> {
        JsRuntime::build(config, host, document, url, None, Default::default())
    }

    /// The runtime of a worker, on whose thread this is called.
    pub(crate) fn for_worker(
        config: JsConfig,
        host: Box<dyn JsHost>,
        url: &str,
        inside: Rc<Inside>,
        mail: Arc<Mailbox>,
        family: Arc<Family>,
    ) -> Result<JsRuntime, JsError> {
        let link = (mail, family);
        JsRuntime::build(config, host, Document::new(), url, Some(inside), link)
            .map_err(|failed| failed.0)
    }

    fn build(
        config: JsConfig,
        mut host: Box<dyn JsHost>,
        document: Document,
        url: &str,
        inside: Option<Rc<Inside>>,
        link: (Arc<Mailbox>, Arc<Family>),
    ) -> Result<JsRuntime, Box<(JsError, Document)>> {
        if let Err(error) = platform::ensure_initialized(config.mode, config.stack_size) {
            return Err(Box::new((error, document)));
        }
        let buffer_refused = Arc::new(AtomicBool::new(false));
        let buffers = ffi::BufferBudget::new(config.max_array_buffers, buffer_refused.clone());
        let mut params = v8::CreateParams::default().array_buffer_allocator(
            ffi::limited_allocator(buffers.clone()),
        );
        if let Some(bytes) = config.max_old_space {
            params = params.set_max_old_generation_size_in_bytes(bytes);
        }
        if let Some(bytes) = config.semi_space {
            // V8 divides the young generation into three such parts.
            params = params.set_max_young_generation_size_in_bytes(bytes * 3);
        }
        let (mut isolate, from_snapshot) = crate::snapshot::new_isolate(config.mode, params);
        // V8 and NetworkWatch can post mail even on a page that never creates
        // a worker or a channel. Connect its mailbox before either can post.
        if inside.is_none() {
            link.0.set_waker(host.waker());
        }
        platform::open_tasks(&isolate, &link.0);
        isolate.set_slot(buffers);
        isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);
        isolate.set_capture_stack_trace_for_uncaught_exceptions(true, 10);

        let heap = Rc::new(Heap::new(buffer_refused));
        let shared = new_shared(&config, host, document, url, heap, inside, link);
        shared.place.opaque.set(config.opaque_origin && shared.inside.is_none());
        Frames::plant(&shared, &config);
        workers::unpack_port(&shared);
        ffi::set_shared(&mut isolate, &shared);
        // The cells are fresh, so `set` cannot fail.
        let _ = shared.heap.interrupt.set(isolate.thread_safe_handle());
        isolate.set_promise_reject_callback(ffi::promise_rejected);
        isolate.set_prepare_stack_trace_callback(crate::stacks::prepare);
        ffi::watch_heap_limit(&mut isolate, &shared);
        ffi::watch_code(&mut isolate, &shared);
        isolate.set_modify_code_generation_from_strings_callback(policy::may_generate);
        isolate.set_allow_wasm_code_generation_callback(ffi::allow_wasm);
        // With this, each context gets the two functions.
        isolate.set_wasm_streaming_callback(crate::compiles::begin);
        // The only thread must not block, nor serve as a clock.
        isolate.set_allow_atomics_wait(false);
        isolate.set_host_import_module_dynamically_callback(modules::on_dynamic_import);
        isolate.set_host_initialize_import_meta_object_callback(ffi::import_meta);

        let context = {
            v8::scope!(let scope, &mut isolate);
            if from_snapshot {
                // The templates come out of the snapshot with the context.
                shared.from_snapshot.set(true);
            } else {
                let _ = shared.templates.set(Rc::new(Templates::new(scope)));
            }
            make_context(scope)
        };
        ffi::leave_new(&isolate);
        let context = match context {
            Ok(context) => context,
            Err(error) => {
                platform::close_tasks(&isolate);
                ffi::enter_for_drop(&isolate);
                let document = std::mem::take(&mut shared.state.borrow_mut().doc);
                forget_frames(&shared);
                return Err(Box::new((error, document)));
            }
        };
        *shared.context.borrow_mut() = Some(context);
        Ok(JsRuntime {
            _tasks: platform::Forget::new(&isolate),
            isolate,
            shared,
        })
    }

    /// Runs `f` inside the context, then restores the heap limit if the script
    /// had run into it.
    pub(crate) fn with_scope<R>(&mut self, f: impl FnOnce(&mut v8::PinScope) -> R) -> R {
        self.shared.state.borrow_mut().new_task();
        let entered = Entered::new(&mut self.isolate);
        if self.shared.multi.get() {
            ffi::set_current(entered.0, &self.shared);
        }
        let context = self.shared.context.borrow().clone();
        let context = context.unwrap_or_else(|| {
            v8::scope!(let scope, &mut *entered.0);
            frames::realise(scope, &self.shared);
            let context = self.shared.context.borrow().clone();
            context.unwrap_or_else(|| {
                let context = v8::Context::new(scope, v8::ContextOptions::default());
                v8::Global::new(scope, context)
            })
        });
        let result = {
            v8::scope_with_context!(let scope, &mut *entered.0, &context);
            let answers = self.shared.multi.get().then_some(self.shared.place.id);
            frames::forget_askers(scope);
            let before = frames::answer_for(scope, answers);
            crate::animations::begin_task(scope);
            // A page that is lost runs nothing at all, not even what makes up for
            // an interrupt.
            if !ffi::stop_if_lost(scope, &self.shared.heap) {
                event_loop::make_up(scope);
            }
            let result = f(scope);
            frames::answer_for(scope, before);
            frames::each(scope, crate::canvas::finish);
            result
        };
        let heap = &self.shared.heap;
        if let Some(limit) = heap.out_of_memory.get().or(heap.limit_raised.take()) {
            // V8 ends the process if something in there makes a handle and
            // there is no scope for it, so not even this goes without.
            v8::scope!(let scope, &mut *entered.0);
            if !heap.lost.get() {
                // Still marked as full, so that this is not taken for a script
                // that has filled it once more.
                scope.low_memory_notification();
                ffi::reset_heap_limit(scope, &self.shared, limit);
            }
            if heap.out_of_memory.take().is_some() {
                // The script may have ended before it noticed; the next one has
                // nothing to do with it.
                scope.cancel_terminate_execution();
            }
        }
        result
    }

    /// Runs a classic script and then the microtasks it queued.
    ///
    /// `url` names the script in errors.
    pub fn eval(&mut self, source: &str, url: &str) -> Result<JsValue, JsError> {
        if !self.shared.place.allows_scripts() {
            return Err(sandboxed());
        }
        self.announce();
        self.with_scope(|scope| {
            let result = eval(scope, source, url);
            event_loop::checkpoint(scope);
            result
        })
    }

    // ----- event loop -----

    /// Runs due tasks and timers until none is left or `budget` has passed.
    ///
    /// Never sleeps, and only checks the time between tasks; use
    /// [`JsRuntime::interrupt_handle`] to stop a script that does not return.
    pub fn run_until_idle(&mut self, budget: Duration) -> IdleState {
        let end = event_loop::now(&self.isolate) + budget.as_secs_f64() * 1e3;
        self.run_while(|scope| event_loop::now(scope) < end)
    }

    /// Runs what is due in the [current frame](Self::current_frame) alone, for
    /// `budget` at most. All other documents wait, also if this is the main one.
    pub fn run_alone(&mut self, budget: Duration) {
        let end = event_loop::now(&self.isolate) + budget.as_secs_f64() * 1e3;
        while self.with_scope(|scope| event_loop::now(scope) < end && event_loop::run_one(scope)) {}
    }

    fn run_while(&mut self, go_on: impl Fn(&v8::Isolate) -> bool) -> IdleState {
        self.announce();
        loop {
            if let Some(state) = self.with_scope(|scope| run_tasks(scope, &go_on)) {
                return state;
            }
        }
    }

    /// The time on the runtime's clock: [`JsHost::now`], plus the time that
    /// [`JsRuntime::run_timers_at`] skipped.
    pub fn now(&self) -> f64 {
        self.shared.now()
    }

    /// When the next timer is due, on the clock of [`JsRuntime::now`]. That is
    /// the current time if a task waits already, and `None` if nothing will
    /// happen by itself: what is left then depends on the embedder, which
    /// knows about requests and
    /// [animation frames](JsRuntime::wants_animation_frame).
    pub fn next_timer_due(&self) -> Option<f64> {
        let mut first: Option<f64> = None;
        for shared in self.covered(true) {
            let ready = shared.modules.borrow().dynamic_ready;
            let queues = &mut *shared.queues.borrow_mut();
            if queues.activity == Activity::Frozen {
                continue;
            }
            if ready || queues.has_tasks() || shared.mail.has_mail() {
                return Some(shared.now());
            }
            if let Some(due) = queues.next_due() {
                first = Some(first.map_or(due, |f| f.min(due)));
            }
        }
        first
    }

    /// The documents a method is about that looks after the whole page unless
    /// it is called within [`JsRuntime::in_frame`]: all, or those with a context.
    fn covered(&self, realised: bool) -> Vec<Rc<Shared>> {
        match self.shared.place.frames.get() {
            Some(frames) if self.shared.place.is_main() => frames.list(realised),
            _ => vec![self.shared.clone()],
        }
    }

    /// Whether there is no context, and so nothing that could listen or run.
    pub(crate) fn is_bare(&self) -> bool {
        self.shared.context.borrow().is_none()
    }

    /// Sets the runtime's clock to `at`, unless it is later already, and runs
    /// what is due then. The clock stays ahead of the host's by what was
    /// skipped, so time never goes back for the page.
    ///
    /// With this, an embedder that waits for nothing else need not sleep:
    ///
    /// ```
    /// # use std::time::Duration;
    /// # use lean_js::{ConsoleHost, JsConfig, JsRuntime};
    /// # let doc = lean_dom::parse_html(b"<p>", None);
    /// # let mut js = JsRuntime::new(JsConfig::default(), Box::new(ConsoleHost), doc, "about:blank").unwrap();
    /// js.eval("var done = false; setTimeout(() => done = true, 60_000)", "a.js").unwrap();
    /// let end = js.now() + 100_000.0;
    /// while let Some(due) = js.next_timer_due().filter(|&due| due <= end) {
    ///     js.run_timers_at(due, Duration::from_secs(1));
    /// }
    /// assert_eq!(js.eval("done", "b.js").unwrap().to_string(), "true");
    /// ```
    ///
    /// Unlike that of [`JsRuntime::run_until_idle`], the `budget` is real
    /// time, as the clock may stand still. See [`JsHost::unix_time_origin`]
    /// for `Date`.
    pub fn run_timers_at(&mut self, at: f64, budget: Duration) -> IdleState {
        let ahead = at - self.shared.now();
        if ahead > 0.0 && ahead.is_finite() {
            self.shared.skipped.set(self.shared.skipped.get() + ahead);
            // Rounding must not leave the timer a tiny bit in the future.
            if self.shared.now() < at {
                self.shared
                    .skipped
                    .set(self.shared.skipped.get() + (at.abs().next_up() - at.abs()));
            }
        }
        let start = Instant::now();
        self.run_while(|_| start.elapsed() < budget)
    }

    /// Whether this runtime was made from the embedded startup snapshot. It is
    /// not if the snapshot is stale or `LEAN_JS_SNAPSHOT=0` is set; the
    /// behaviour is the same, only start-up is slower.
    pub fn uses_snapshot(&self) -> bool {
        self.shared.from_snapshot.get()
    }

    /// Retire page timers and frame callbacks before dispatching a late
    /// worker message in a settled capture. Tasks and worker clocks stay live.
    pub fn clear_page_timers_and_frames(&mut self) {
        for s in self.covered(true) {
            s.queues.borrow_mut().clear_timers_and_frames();
        }
    }

    /// Whether a document timer is due within the given time, even when
    /// queued messages would make [`JsRuntime::next_timer_due`] return now.
    pub fn has_page_timer_within(&self, milliseconds: f64) -> bool {
        self.covered(true).into_iter().any(|s| {
            s.queues.borrow_mut().next_due().is_some_and(|at| at <= s.now() + milliseconds)
        })
    }

    /// Whether any timer is set.
    pub fn has_pending_timers(&self) -> bool {
        let mut all = self.covered(true).into_iter();
        all.any(|s| s.queues.borrow().has_timers())
    }

    /// Whether script waits for an animation frame. Never so in the background.
    pub fn wants_animation_frame(&self) -> bool {
        self.covered(true).iter().any(|shared| {
            let queues = shared.queues.borrow();
            let late = || !shared.state.borrow().late_animations.is_empty();
            queues.activity == Activity::Active && (!queues.frames.is_empty() || late())
        })
    }

    /// Slows down or stops what the page does by itself, or lets it go on.
    /// It takes effect with the next task, and stays when the document is
    /// replaced. The same goes for the page's workers. [`JsRuntime::next_timer_due`] and
    /// [`JsRuntime::run_until_idle`] take it into account, so an embedder that
    /// sleeps until then needs to do nothing else.
    ///
    /// A frozen page gives up its connections to databases that do nothing, so
    /// that other pages can upgrade or delete them. They are there again
    /// afterwards; if the database was changed meanwhile, script gets the event
    /// `close` instead.
    pub fn set_activity(&mut self, activity: Activity) {
        for shared in self.covered(false) {
            shared.queues.borrow_mut().set_activity(activity);
            shared.workers.borrow().set_activity(activity);
            shared.idb.borrow_mut().rest(activity == Activity::Frozen, &shared.mail);
        }
    }

    /// What was set with [`JsRuntime::set_activity`].
    pub fn activity(&self) -> Activity {
        self.shared.queues.borrow().activity
    }

    /// What the page waits for. `within` says which timers count: those due
    /// in that time, and intervals that are shorter.
    /// [`Pending::can_freeze`] tells whether a background tab may be stopped.
    pub fn pending(&self, within: Duration) -> Pending {
        let within_ms = within.as_secs_f64() * 1e3;
        let end = self.shared.now() + within_ms;
        let mut sum = Pending::default();
        for shared in self.covered(false) {
            let state = shared.state.borrow();
            let modules = shared.modules.borrow();
            let queues = shared.queues.borrow();
            let workers = shared.workers.borrow();
            sum.tasks +=
                queues.tasks.len() + usize::from(modules.dynamic_ready) + shared.mail.len();
            // Others may wait for them to end.
            sum.tasks += shared.idb.borrow().transactions();
            sum.fetches += queues.requests() + workers.fetches();
            sum.resources += state.requests.len() + modules.loading();
            sum.timers += queues.timers_within(end, within_ms) + workers.timers(within);
            sum.frames += queues.frames.len();
            sum.workers += workers.busy();
            sum.sockets += shared.sockets.borrow().len() + shared.players.borrow().calls.as_ref().map_or(0, |calls| calls.len());
            sum.sockets += shared.players.borrow().tracks.as_ref().map_or(0, |tracks| tracks.len());
            // All documents of a page have the same count.
            sum.locks = sum.locks.max(shared.ports.borrow().family.locks.load(Ordering::Relaxed));
        }
        sum
    }

    /// Gives back the canvases that script has lost, for who has no frames.
    pub(crate) fn sweep_canvases(&mut self) {
        crate::canvas::sweep(&self.shared);
    }

    /// Runs the `requestAnimationFrame` callbacks. Call it once per frame,
    /// before style and layout. If one is interrupted, the rest of the page's
    /// waits for the next frame.
    pub fn run_animation_frame(&mut self) {
        self.each_in_turn(|js| {
            let origin = js.shared.time_origin.get();
            js.with_scope(|scope| {
                // That of `deliver_animations`, if there was one.
                let moved = ffi::shared(scope).state.borrow_mut().frame_time.take();
                let now = moved.unwrap_or_else(|| event_loop::now(scope));
                let time = crate::bindings::coarse(now - origin);
                ffi::shared(scope).state.borrow_mut().timeline = Some(time + origin);
                event_loop::run_frame(scope, time);
                crate::canvas::sweep(ffi::shared(scope));
                crate::media::sweep(ffi::shared(scope));
            });
        });
    }

    /// Tells `ResizeObserver`s and `IntersectionObserver`s what is new, asking
    /// the host for the boxes of their targets with
    /// [`JsHost::element_layout`]. Call it once per frame, after
    /// [`run_animation_frame`](JsRuntime::run_animation_frame) and before
    /// painting; the host brings styles and layout up to date when it is asked.
    /// Afterwards, layout may be out of date again, as resize observers have
    /// run. Those for intersections run in a task of their own.
    ///
    /// Costs nothing on a page without such observers, else a question for each
    /// target and for each element that clips one.
    pub fn deliver_layout(&mut self) {
        self.each_in_turn(|js| {
            if js.shared.state.borrow().layout.active() && js.activity() == Activity::Active {
                js.with_scope(crate::layout::deliver);
            }
        });
    }

    /// Runs `f` for each document with a context that this call is about. After an
    /// interrupt the others have to wait. They are the first ones the next time,
    /// so that none can keep the others from their turn.
    fn each_in_turn(&mut self, mut f: impl FnMut(&mut JsRuntime)) {
        let frames = self.shared.place.frames.get().cloned();
        let Some(frames) = frames.filter(|_| self.shared.multi.get()) else {
            return f(self);
        };
        let mut list = self.covered(true);
        if let Some(last) = frames.cut_in.take() {
            let first = list.iter().position(|s| s.place.id > last).unwrap_or(0);
            list.rotate_left(first);
        }
        let cuts = self.shared.heap.cuts.get();
        for shared in list {
            if self.shared.heap.cuts.get() != cuts {
                let state = &mut *shared.state.borrow_mut();
                state.frame_time = None;
                if !shared.heap.lost.get() {
                    state.layout.ask_again();
                }
                continue;
            }
            let id = shared.place.id;
            self.with_shared(shared, &mut f);
            if self.shared.heap.cuts.get() != cuts {
                frames.cut_in.set(Some(id));
            }
        }
    }

    pub(crate) fn current(&self) -> Rc<Shared> {
        self.shared.clone()
    }

    pub(crate) fn with_shared<R>(&mut self, shared: Rc<Shared>, f: impl FnOnce(&mut JsRuntime) -> R) -> R {
        struct Back<'a>(&'a mut JsRuntime, Rc<Shared>);
        impl Drop for Back<'_> {
            fn drop(&mut self) {
                std::mem::swap(&mut self.0.shared, &mut self.1);
            }
        }
        let before = std::mem::replace(&mut self.shared, shared);
        let back = Back(self, before);
        f(&mut *back.0)
    }

    /// Whether something observed waits for its first report, or for another
    /// round, so that a frame is needed although nothing was changed.
    pub fn wants_layout_delivery(&self) -> bool {
        let mut all = self.covered(true).into_iter();
        all.any(|s| s.state.borrow().layout.due())
    }

    /// Whether the page observes layout: then
    /// [`deliver_layout`](JsRuntime::deliver_layout) has to be called after
    /// scrolling as well.
    pub fn observes_layout(&self) -> bool {
        let mut all = self.covered(true).into_iter();
        all.any(|s| s.state.borrow().layout.active())
    }

    /// Queues the settling of a `fetch()` promise as a task.
    ///
    /// `id` is the one of the [`FetchRequest`](crate::FetchRequest); unknown
    /// ids are ignored.
    pub fn complete_fetch(&mut self, id: u32, result: Result<FetchResponse, String>) {
        self.settle_fetch(id, result, false);
    }

    fn settle_fetch(&mut self, id: u32, result: Result<FetchResponse, String>, streamed: bool) {
        let Some(result) = workers::on_fetched(&self.shared, id, result, streamed) else {
            return;
        };
        let info = self.shared.host.borrow_mut().response_info(id);
        self.with_scope(|scope| finish_fetch(scope, id, result, info, streamed));
    }

    /// The other way to answer a request: with the status and the headers as
    /// soon as they are there and the body bit by bit. `response` may have the
    /// first part of it. [`JsRuntime::response_data`] and
    /// [`JsRuntime::end_response`] have to follow. Script can read each part as
    /// it comes; `EventSource` needs this. If script loses interest, the host
    /// hears of it with [`JsHost::abort_fetch`](crate::JsHost::abort_fetch).
    pub fn begin_response(&mut self, id: u32, mut response: FetchResponse) {
        let first = std::mem::take(&mut response.body);
        self.settle_fetch(id, Ok(response), true);
        self.response_data(id, first);
    }

    /// More of the body after [`JsRuntime::begin_response`]. Returns how many
    /// bytes wait for script to read them; a host should stop reading from the
    /// network while that is much, and look at
    /// [`JsRuntime::response_backlog`] now and then. Unknown ids are ignored.
    pub fn response_data(&mut self, id: u32, data: Vec<u8>) -> usize {
        streams::on_piece(&self.shared, id, Piece::Data(data))
    }

    /// See [`JsRuntime::response_data`].
    pub fn response_backlog(&self, id: u32) -> usize {
        streams::on_piece(&self.shared, id, Piece::Data(Vec::new()))
    }

    /// The end of the body after [`JsRuntime::begin_response`], or the reason
    /// why the rest does not come.
    pub fn end_response(&mut self, id: u32, result: Result<(), String>) {
        streams::on_piece(&self.shared, id, Piece::End(result));
    }

    // ----- WebSockets -----

    /// The WebSocket is open. `protocol` is the one the server chose out of
    /// [`SocketRequest::protocols`](crate::SocketRequest::protocols), or
    /// empty; `extensions` are those in use, such as `permessage-deflate`.
    ///
    /// This and the calls below queue a task each. Unknown ids are ignored, such as those of
    /// connections that script or a limit has ended meanwhile.
    pub fn socket_opened(&mut self, id: u32, protocol: &str, extensions: &str) {
        let event = SocketEvent::Opened {
            protocol: protocol.to_owned(),
            extensions: extensions.to_owned(),
        };
        sockets::on_event(&self.shared, id, event);
    }

    /// A message has arrived. Returns [`JsRuntime::socket_backlog`]. A message
    /// longer than [`JsLimits::socket_message`](crate::JsLimits::socket_message)
    /// ends the connection.
    pub fn socket_message(&mut self, id: u32, message: SocketMessage) -> usize {
        sockets::on_event(&self.shared, id, SocketEvent::Message(message));
        self.socket_backlog(id)
    }

    /// Bytes that have arrived on a WebSocket and wait for script to take
    /// them, with a little more for each message. A host should stop reading
    /// from the connection while this is large, say above a megabyte, so that
    /// the server notices; one that goes on until
    /// [`JsLimits::socket_queue`](crate::JsLimits::socket_queue) ends the
    /// connection.
    pub fn socket_backlog(&self, id: u32) -> usize {
        self.shared.sockets.borrow().waiting(id)
    }

    /// The next `count` messages of [`JsHost::send_socket`], in order, have
    /// been handed to the network. Without this, `bufferedAmount` grows until
    /// the limit ends the connection.
    pub fn socket_sent(&mut self, id: u32, count: usize) {
        sockets::on_event(&self.shared, id, SocketEvent::Sent(count));
    }

    /// The closing handshake is complete, whoever began it. Script gets a
    /// `close` event; the id is forgotten.
    pub fn socket_closed(&mut self, id: u32, close: SocketClose) {
        sockets::on_event(&self.shared, id, SocketEvent::Closed(close));
    }

    /// The connection could not be established, or broke down. Script gets an
    /// `error` and a `close` event with the code 1006 and does not learn why;
    /// `reason` goes to the console. The id is forgotten.
    pub fn socket_failed(&mut self, id: u32, reason: &str) {
        sockets::on_event(&self.shared, id, SocketEvent::Failed(reason.to_owned()));
    }

    // ----- workers -----

    /// Answers a [`WorkerRequest`](crate::WorkerRequest) with the script, or
    /// with the reason why there is none. Unknown ids are ignored, such as
    /// those of a worker that has ended meanwhile.
    pub fn complete_worker_script(&mut self, id: u32, result: Result<WorkerSource, String>) {
        workers::complete(&self.shared, id, result);
    }

    /// The workers of the page, for a watchdog: they run on threads of their
    /// own, so an [interrupt](JsRuntime::interrupt_handle) of the page does not
    /// reach them. Workers may compute for as long as they like by the
    /// standard; a limit on [`WorkerHandle::busy_for`] is up to the embedder.
    pub fn workers(&self) -> Vec<WorkerHandle> {
        let all = self.covered(true).into_iter();
        all.flat_map(|s| s.workers.borrow().handles()).collect()
    }

    /// Sleeps until something has come from a worker or another page, at most
    /// for `time`. Returns whether there is something for
    /// [`JsRuntime::run_until_idle`] to do. For embedders without a loop of
    /// their own; others use [`JsHost::waker`].
    pub fn wait_for_messages(&self, time: Duration) -> bool {
        self.shared.mail.wait(true, Some(time));
        self.shared.mail.has_mail()
    }

    /// The end of the implicit port of a worker starts to receive.
    pub(crate) fn start_port(&self, id: u32) {
        self.shared.ports.borrow().start(id, &self.shared.mail);
    }

    pub(crate) fn isolate_handle(&self) -> v8::IsolateHandle {
        self.isolate.thread_safe_handle()
    }

    pub(crate) fn report_uncaught(&self, error: &JsError) {
        self.shared.host.borrow_mut().uncaught(error);
    }

    pub(crate) fn has_module_requests(&self) -> bool {
        self.shared.modules.borrow().has_requests()
    }

    // ----- scripts and resources -----

    /// Whether script has changed the text of a `<script>` that the parser
    /// made, or has made it, and no trusted type gave it the text it has. With
    /// [`TrustedTypes::Required`](crate::TrustedTypes) the embedder refuses an
    /// import map of which this is true; other scripts are checked here.
    pub fn is_script_touched(&self, node: NodeId) -> bool {
        policy::is_touched(&self.shared.state.borrow(), node)
    }

    /// Marks a script element as started, so that moving it does not run it
    /// again. Call it for every script the embedder took from the parsed
    /// document.
    pub fn mark_script_started(&mut self, node: NodeId) {
        let state = &mut *self.shared.state.borrow_mut();
        state.started_scripts.insert(node);
        state.pinned.insert(node);
        policy::note_taken(&self.shared, state, node);
    }

    /// Runs the source of a classic script element, with
    /// `document.currentScript` set, and then the microtasks it queued.
    pub fn run_script(&mut self, node: NodeId, source: &str, url: &str) -> Result<(), JsError> {
        if !self.shared.place.allows_scripts() {
            return Err(sandboxed());
        }
        self.announce();
        self.with_scope(|scope| {
            let Ok(other) = policy::admit_taken(scope, node, source) else {
                return Ok(());
            };
            let source = other.as_deref().unwrap_or(source);
            let shared = ffi::shared(scope);
            let written = writing::script_begins(shared, node);
            let result = scripts::run(scope, node, source, url, true);
            if let Some(stamp) = written {
                writing::script_ended(shared, node, stamp);
            }
            result
        })
    }

    /// The text of an inline script. For a module that script inserted, what
    /// it was at that moment.
    pub fn script_text(&self, node: NodeId) -> String {
        if let Some(text) = self.shared.state.borrow().module_texts.get(&node) {
            return text.to_string();
        }
        self.with_document(|doc| scripts::script_text(doc, node))
    }

    /// What elements that script inserted want loaded. Call it after each
    /// task. Inline classic scripts are not listed; they have already run.
    pub fn take_resource_requests(&mut self) -> Vec<ResourceRequest> {
        std::mem::take(&mut self.shared.state.borrow_mut().requests)
    }

    /// Runs the script of a `javascript:` URL in this document, such as that of
    /// a link the user clicked, as a task of its own; its result is dropped.
    /// `from` is the document that navigates: the one with the link or the form,
    /// or for the `src` of an `<iframe>` the one that has the element. Returns
    /// whether the content security policies of both allow it. They have to be
    /// of one origin.
    pub fn run_javascript_url(&mut self, from: FrameId, url: &str) -> bool {
        let Some(from) = self.in_frame(from, |js| js.shared.clone()) else {
            return false;
        };
        let target = self.shared.clone();
        if !target.place.allows_scripts() {
            return false;
        }
        self.with_scope(|scope| scripts::run_javascript_url(scope, &from, &target, url))
    }

    /// Releases an inserted classic script superseded by document.open().
    pub fn discard_inserted_script(&mut self, node: NodeId) {
        self.shared.state.borrow_mut().pinned.remove(&node);
    }

    /// Reports the end of a resource: fires `load`, or `error` if it
    /// failed, at its element.
    pub fn resource_done(&mut self, node: NodeId, loaded: bool) {
        let alive = {
            let state = &mut *self.shared.state.borrow_mut();
            state.pinned.remove(&node);
            state.module_texts.remove(&node);
            state.doc.is_alive(node)
        };
        if alive {
            let name = if loaded { "load" } else { "error" };
            self.fire(Target::Node(node), name, false, false);
        }
        if self.shared.written.borrow().is_opened() {
            self.with_scope(|scope| writing::resource_done(scope, node));
        }
    }

    /// Whether script holds an object for the node, and so may listen to it.
    pub fn is_node_known(&self, node: NodeId) -> bool {
        self.shared.state.borrow().wrappers.get(node).is_some()
    }

    /// Takes in an import map (`<script type=importmap>`).
    pub fn set_import_map(&mut self, json: &str) -> Result<(), JsError> {
        let base = self.shared.state.borrow_mut().base_url();
        let base = base.map(String::from).unwrap_or_default();
        self.with_scope(|scope| modules::set_import_map(scope, json, &base))
    }

    /// Starts loading a module script: from `url`, or `inline` source whose
    /// imports are relative to `url`.
    pub fn add_module_script(
        &mut self,
        node: NodeId,
        url: &str,
        inline: Option<&str>,
    ) -> ModuleScript {
        self.with_scope(|scope| modules::add_script(scope, node, url, inline))
    }

    /// The modules to fetch, for static and dynamic imports. Each must be
    /// answered with [`JsRuntime::complete_module`].
    pub fn take_module_requests(&mut self) -> Vec<ModuleRequest> {
        self.shared.modules.borrow_mut().take_requests()
    }

    /// Delivers a module that was asked for.
    pub fn complete_module(&mut self, module: &ModuleRequest, result: Result<ModuleSource, String>) {
        self.with_scope(|scope| {
            modules::complete(scope, module, result);
        });
    }

    /// Whether all modules a script needs have been delivered.
    pub fn is_module_ready(&mut self, script: &ModuleScript) -> bool {
        self.with_scope(|scope| modules::is_complete(scope, &script.key))
    }

    /// Runs a module script that is ready.
    pub fn run_module(&mut self, script: &ModuleScript) -> Result<(), JsError> {
        if !self.shared.place.allows_scripts() {
            return Err(sandboxed());
        }
        self.announce();
        self.with_scope(|scope| {
            let result = modules::run(scope, script);
            event_loop::checkpoint(scope);
            result
        })
    }

    /// Makes the code caches that the host asked for, and hands them to
    /// [`JsHost::store_code_cache`]. Returns whether some are left when
    /// `budget` is over; one takes about a millisecond per 500 KB of source.
    ///
    /// Call it when the page has come to rest, some seconds after it was
    /// loaded: a cache holds the functions that were compiled up to then.
    pub fn store_code_caches(&mut self, budget: Duration) -> bool {
        if self.shared.caches.borrow().is_empty() {
            return false;
        }
        let start = Instant::now();
        self.with_scope(|scope| codecache::store(scope, || start.elapsed() < budget))
    }

    /// How often a code cache has helped.
    pub fn code_cache_stats(&self) -> CodeCacheStats {
        self.shared.caches.borrow().stats
    }

    // ----- document lifecycle -----

    /// Sets `readyState` to `interactive` and fires `readystatechange`, unless
    /// that has happened. After [`JsRuntime::end_parsing`] there is no need for
    /// it; an embedder that does not use that calls it when the document is
    /// parsed, before the deferred scripts run.
    pub fn fire_interactive(&mut self) {
        if self.shared.written.borrow().is_opened() {
            return;
        }
        self.become_interactive();
        self.announce();
    }

    fn become_interactive(&mut self) {
        let ready_state = &mut self.shared.state.borrow_mut().ready_state;
        if *ready_state == "loading" {
            *ready_state = "interactive";
            self.shared.unannounced.set(true);
        }
    }

    /// Fires the `readystatechange` that [`JsRuntime::end_parsing`] owes.
    pub(crate) fn announce(&mut self) {
        if self.shared.unannounced.take() {
            self.mark("domInteractive");
            self.fire(Target::Document, "readystatechange", false, false);
        }
    }

    /// Fires `DOMContentLoaded`, after [`JsRuntime::fire_interactive`] if that
    /// has not been called. Call it when parsing and deferred scripts are done.
    pub fn fire_dom_content_loaded(&mut self) {
        if self.shared.written.borrow().is_opened() {
            return;
        }
        self.fire_interactive();
        self.mark("domContentLoadedEventStart");
        self.fire(Target::Document, "DOMContentLoaded", true, false);
        self.mark("domContentLoadedEventEnd");
    }

    /// Sets `readyState` to `complete` and fires `load` then `pageshow` on the window. Call it
    /// when all sub-resources are there. Like the two before, it does nothing
    /// once script has opened the document, see [`JsHost::document_opened`].
    pub fn fire_load(&mut self) {
        if self.shared.written.borrow().is_opened() {
            return;
        }
        self.announce();
        let before = std::mem::replace(&mut self.shared.state.borrow_mut().ready_state, "complete");
        self.mark("domComplete");
        if before != "complete" {
            self.fire(Target::Document, "readystatechange", false, false);
        }
        self.mark("loadEventStart");
        self.fire(Target::Window, "load", false, false);
        self.mark("loadEventEnd");
        // A load listener can open another document, which finishes in writing::advance.
        if before != "complete" && !self.shared.written.borrow().is_opened() {
            self.fire(Target::Window, "pageshow", true, true);
        }
    }

    /// For `performance.timing`.
    fn mark(&mut self, name: &str) {
        if self.is_bare() {
            return;
        }
        self.with_scope(|scope| crate::timing::mark(scope, name));
    }

    /// Tells the page about its loading, if
    /// [`JsHost::reports_performance`](crate::JsHost::reports_performance):
    /// observers get it in a task.
    pub fn record_performance(&mut self, record: PerformanceRecord) {
        if self.is_bare() {
            return;
        }
        self.with_scope(|scope| crate::timing::record(scope, record));
    }

    /// Dispatches a trusted, cancelable event at a node, e.g. `click`. Returns false if a
    /// listener prevented the default action.
    pub fn dispatch_event(&mut self, node: NodeId, name: &str, bubbles: bool) -> bool {
        self.announce();
        self.fire(Target::Node(node), name, bubbles, true)
    }

    /// The window has another size, or is on a screen with another ratio. This
    /// is for what native code reports; script is told by the embedder.
    pub fn set_viewport(&mut self, viewport: (u32, u32), device_pixel_ratio: f64) {
        let mut state = self.shared.state.borrow_mut();
        state.viewport = viewport;
        state.device_pixel_ratio = device_pixel_ratio;
    }

    /// Whether fonts of the page are on their way, for `document.fonts`: its
    /// `ready` waits until the document has loaded and none is. Call it when
    /// the first one is asked for, and when the last one is there or has
    /// failed.
    pub fn set_fonts_loading(&mut self, loading: bool) {
        self.update_fonts(loading, false);
    }

    /// Also notify observers of individual faces when the aggregate status stays the same.
    pub fn update_fonts(&mut self, loading: bool, changed: bool) {
        let live = self.shared.state.borrow().live.clone();
        if (live.fonts.replace(loading) != loading || changed) && !self.is_bare() {
            self.call_host(crate::events::Call::Fonts, &[]);
        }
    }

    /// The user is about to go to another URL by a click on a link, a form or
    /// a button of the browser: fires `navigate` at `window.navigation`, if the
    /// page has asked for that. Returns whether to go on; if not, the page has
    /// prevented it, or it shows the other URL by itself and
    /// [`JsHost::push_history`](crate::JsHost::push_history) was called for it.
    /// `source` is the link or the button. What script starts asks by itself.
    /// For another fragment of this document there is
    /// [`go_to_fragment`](JsRuntime::go_to_fragment).
    pub fn navigate_event(&mut self, url: &str, replace: bool, source: Option<NodeId>) -> bool {
        if self.is_bare() {
            return true;
        }
        let args = [
            crate::events::Arg::Text(url),
            crate::events::Arg::Flag(replace),
            crate::events::Arg::node(source),
        ];
        // Without an answer, a listener has failed: the user still gets there.
        !matches!(
            self.call_host(crate::events::Call::Navigate, &args),
            crate::events::Answer::Flag(false)
        )
    }

    /// The user goes to another fragment of this document, by a link (`source`)
    /// or otherwise: `navigate` fires as for
    /// [`navigate_event`](JsRuntime::navigate_event), but says so, then the
    /// document has the URL, the host hears of it with
    /// [`JsHost::push_fragment`](crate::JsHost::push_fragment), and `popstate`
    /// and `hashchange` follow. All of that is done here; `false` if the page has
    /// prevented it or shows the place by itself (then there may have been a
    /// `push_history`). If `url` is that of the document, the entry is replaced.
    pub fn go_to_fragment(&mut self, url: &str, replace: bool, source: Option<NodeId>) -> bool {
        if self.is_bare() {
            let at = url.find('#').and_then(|at| Some(at + url[at..].find(":~:")?));
            let (url, directive) = at.map_or((url, None), |at| (&url[..at], Some(&url[at + 3..])));
            self.restore_history(url, None);
            let mut host = self.shared.host.borrow_mut();
            if let Some(directive) = directive {
                host.fragment_directive(directive);
            }
            host.push_fragment(url, replace, &[]);
            return true;
        }
        let args = [
            crate::events::Arg::Text(url),
            crate::events::Arg::Flag(replace),
            crate::events::Arg::node(source),
        ];
        matches!(
            self.call_host(crate::events::Call::Fragment, &args),
            crate::events::Answer::Flag(true)
        )
    }

    /// Delivers a browser-routed message to this document only.
    pub fn window_message(&mut self, source: &str, origin: &str, data: &str) {
        use crate::events::{Arg, Call};
        if !self.is_bare() {
            self.call_host(Call::WindowMessage, &[Arg::Text(source), Arg::Text(origin), Arg::Text(data)]);
        }
    }

    /// The encoding the document came in, by any of its labels, for
    /// `document.characterSet`. It is UTF-8 until the host says otherwise,
    /// which it should before the first script runs, and again for each
    /// document that takes the place of this one. Returns whether the label is
    /// known.
    pub fn set_encoding(&mut self, label: &str) -> bool {
        let found = encoding_rs::Encoding::for_label(label.as_bytes());
        if let Some(encoding) = found {
            self.shared.state.borrow_mut().encoding = encoding.name();
        }
        found.is_some()
    }

    /// Selects from the anchor to the focus, as the user does with the mouse,
    /// or nothing, and fires `selectionchange`. Returns false, and does
    /// nothing, if a point is not in the document. What is selected is at
    /// [`Document::selection`].
    pub fn select(&mut self, points: Option<(lean_dom::Boundary, lean_dom::Boundary)>) -> bool {
        let done = self.shared.state.borrow_mut().select_points(points);
        if done {
            self.fire(Target::Document, "selectionchange", false, false);
        }
        done
    }

    fn fire(&mut self, target: Target, name: &str, bubbles: bool, cancelable: bool) -> bool {
        if self.is_bare() && !self.has_handler(target, name) {
            return true;
        }
        self.with_scope(|scope| {
            let shared = ffi::shared(scope);
            let target: v8::Local<v8::Value> = match target {
                Target::Window => {
                    let context = scope.get_current_context();
                    context.global(scope).into()
                }
                Target::Document | Target::Node(_) => {
                    let state = &mut *shared.state.borrow_mut();
                    let node = match target {
                        Target::Node(node) => node,
                        _ => state.doc.root(),
                    };
                    match wrap(scope, state, node) {
                        Some(object) => object.into(),
                        None => return true,
                    }
                }
            };
            crate::html::complete(scope);
            let fire = shared
                .state
                .borrow()
                .hooks
                .fire
                .as_ref()
                .map(|f| v8::Local::new(scope, f));
            let Some(fire) = fire else { return true };
            let args = [
                target,
                js_str(scope, name).into(),
                v8::Boolean::new(scope, bubbles).into(),
                v8::Boolean::new(scope, cancelable).into(),
            ];
            let go_on = {
                v8::tc_scope!(let tc, scope);
                let this = v8::undefined(tc).into();
                match fire.call(tc, this, &args) {
                    Some(result) => !result.is_false(),
                    None => {
                        let thrown = event_loop::caught(tc);
                        event_loop::report(tc, thrown);
                        true
                    }
                }
            };
            event_loop::checkpoint(scope);
            go_on
        })
    }

    pub(crate) fn shared(&self) -> &Shared {
        &self.shared
    }

    /// Whether an attribute such as `onclick` listens to an event, in a
    /// document in which nothing else can.
    pub(crate) fn has_handler(&self, target: Target, name: &str) -> bool {
        if !self.shared.place.allows_scripts() {
            return false;
        }
        let state = self.shared.state.borrow();
        let doc = &state.doc;
        let Some(name) = doc.peek_atom(&format!("on{name}")) else {
            return false;
        };
        let body = doc.document_element().and_then(|e| {
            let mut children = doc.children(e);
            children.find(|&c| matches!(doc.tag(c), Some(atoms::BODY | atoms::FRAMESET)))
        });
        let on_window = body.is_some_and(|b| doc.attr(b, name).is_some());
        on_window
            || match target {
                Target::Node(node) => {
                    let path = std::iter::once(node).chain(doc.ancestors(node));
                    path.into_iter().any(|n| doc.attr(n, name).is_some())
                }
                _ => false,
            }
    }

    /// Replaces the document (a navigation): new context, all timers and
    /// pending work dropped, old wrappers cut off. Returns the old document. All
    /// frames go with it. Use [`JsRuntime::navigate_frame`] for that of a frame.
    pub fn replace_document(&mut self, document: Document, url: &str) -> Result<Document, JsError> {
        if !self.shared.place.is_main() {
            let why = "a frame gets a new document with navigate_frame";
            return Err(JsError::new(JsErrorKind::Config, why));
        }
        self.drop_children(0);
        let now = self.shared.now();
        self.shared.time_origin.set(now);
        self.shared.heap.lost.set(false);
        let old = self.with_scope(|scope| {
            clear(scope, document, url)
        });
        let entered = Entered::new(&mut self.isolate);
        v8::scope!(let scope, &mut *entered.0);
        frames::retire(scope, &self.shared);
        ffi::set_current(scope, &self.shared);
        let context = make_context(scope)?;
        *self.shared.context.borrow_mut() = Some(context);
        scope.context_disposed_notification(v8::ContextDependants::NoDependants);
        Ok(old)
    }

    /// Hides what the shadow trees of the page do not show, to be called once
    /// before [`JsRuntime::into_document`], by an embedder that does not render
    /// shadow trees: without this, all children of their hosts are visible.
    /// Does nothing if it [does](JsHost::styles_shadow_trees).
    pub fn hide_unslotted(&mut self) {
        let Some(function) = self.shared.state.borrow_mut().hooks.finish.take() else {
            return;
        };
        self.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let function = v8::Local::new(tc, function);
            let this = v8::undefined(tc).into();
            // Page code can only fail here in reactions of custom elements.
            let _ = function.call(tc, this, &[]);
        });
    }

    /// Ends the runtime and hands the document back. All of V8's memory for
    /// it is released.
    pub fn into_document(self) -> Document {
        let state = &mut *self.shared.state.borrow_mut();
        std::mem::take(&mut state.doc)
    }

    // ----- frames -----

    /// Gives an `<iframe>` of a document a frame: a document with a window of
    /// its own. Script of the same origin reaches it at once, through
    /// `contentDocument` and the like; that of others is kept out.
    ///
    /// The methods of this type are about the page. To use them for a frame, to
    /// parse its document, run its scripts, fire its events, answer its requests or
    /// take its mutations, call them within [`JsRuntime::in_frame`]. What drives
    /// the page as a whole, such as [`JsRuntime::run_until_idle`],
    /// [`JsRuntime::next_timer_due`], [`JsRuntime::run_animation_frame`],
    /// [`JsRuntime::deliver_layout`] or [`JsRuntime::collect_garbage`], looks
    /// after all frames when called outside of it.
    ///
    /// A frame costs little until script runs in it or another one looks into
    /// it. The element is kept until [`JsRuntime::drop_frame`], which the
    /// embedder calls when the element has left the document.
    ///
    /// # Errors
    ///
    /// If there is no such parent or element, the element has a frame, or there
    /// are [too many](crate::JsLimits::frames).
    pub fn create_frame(
        &mut self,
        parent: FrameId,
        element: NodeId,
        init: FrameInit,
    ) -> Result<FrameId, JsError> {
        let frames = self.frames();
        frames.open(parent.0, element, init)
    }

    /// Gives a frame a new document, which has no script yet. The frame, its
    /// name and what script holds of its window stay; its old frames are gone.
    /// Returns the old document.
    ///
    /// # Errors
    ///
    /// If there is no such frame, or it is the page: see
    /// [`JsRuntime::replace_document`].
    pub fn navigate_frame(&mut self, id: FrameId, init: FrameInit) -> Result<Document, JsError> {
        let frames = self.frames();
        let shared = frames.get(id.0).filter(|s| !s.place.is_main());
        let above = shared.as_ref().and_then(|s| frames.get(s.place.parent));
        let (Some(shared), Some(above)) = (shared, above) else {
            return Err(JsError::new(JsErrorKind::Config, "there is no such frame"));
        };
        self.drop_children(id.0);
        let old = self.clear_frame(&shared, init.document, &init.url);
        *shared.host.borrow_mut() = init.host;
        let base = above.state.borrow_mut().base_url().map(String::from);
        shared.place.safe_ancestors.set(init.safe_ancestors);
        frames::settle_place(&above, &shared, init.origin, init.sandbox);
        shared.state.borrow_mut().inherited_base = init.base_url.or(base);
        if let Some(viewport) = init.viewport {
            shared.state.borrow_mut().viewport = viewport;
        }
        if let Some(name) = init.name {
            *shared.place.name.borrow_mut() = name;
        }
        shared.time_origin.set(shared.now());
        Ok(old)
    }

    /// Ends a frame and those in it, and returns its document. `None` if there
    /// is no such frame, or for the page.
    pub fn drop_frame(&mut self, id: FrameId) -> Option<Document> {
        let frames = self.frames();
        let shared = frames.get(id.0).filter(|s| !s.place.is_main())?;
        self.drop_children(id.0);
        let old = self.clear_frame(&shared, Document::new(), "about:blank");
        frames.remove(id.0);
        if let (Some(element), Some(above)) = (shared.place.element, frames.get(shared.place.parent)) {
            self.with_shared(above, |js| js.unpin_node(element));
        }
        Some(old)
    }

    /// Calls the methods of this type for a frame. Returns `None` if it does
    /// not exist.
    ///
    /// ```
    /// # use lean_js::{ConsoleHost, FrameId, FrameInit, JsConfig, JsRuntime};
    /// let page = lean_dom::parse_html(b"<iframe></iframe>", None);
    /// let host = Box::new(ConsoleHost);
    /// let mut js = JsRuntime::new(JsConfig::default(), host, page, "https://a.example/")?;
    /// let element = js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("iframe")));
    /// let inner = lean_dom::parse_html(b"<p>inside", None);
    /// let init = FrameInit::new(Box::new(ConsoleHost), inner, "https://a.example/inner");
    /// let frame = js.create_frame(FrameId::MAIN, element.unwrap(), init)?;
    /// js.in_frame(frame, |js| js.eval("parent.answer = 42", "inner.js")).unwrap()?;
    /// let seen = js.eval("answer + frames[0].document.body.textContent", "page.js")?;
    /// assert_eq!(seen.to_string(), "42inside");
    /// # Ok::<(), lean_js::JsError>(())
    /// ```
    pub fn in_frame<R>(&mut self, id: FrameId, f: impl FnOnce(&mut JsRuntime) -> R) -> Option<R> {
        let shared = self.frames().get(id.0)?;
        Some(self.with_shared(shared, f))
    }

    /// The frame of an `<iframe>` in the document of `parent`. Script may have
    /// made the host open it, see [`JsHost::open_frame`].
    pub fn frame_of(&self, parent: FrameId, element: NodeId) -> Option<FrameId> {
        let found = self.frames().of(parent.0, element)?;
        Some(FrameId(found.place.id))
    }

    /// The frame that the methods are about: [`FrameId::MAIN`] outside of
    /// [`JsRuntime::in_frame`].
    pub fn current_frame(&self) -> FrameId {
        FrameId(self.shared.place.id)
    }

    /// The frames below one, parents first.
    pub fn frames_below(&self, id: FrameId) -> Vec<FrameId> {
        let below = self.frames().below(id.0);
        below.into_iter().skip(1).map(FrameId).collect()
    }

    /// Whether the document of a frame has a context, which costs about half a
    /// megabyte: because script ran in it, or looked into it.
    pub fn has_context(&self) -> bool {
        !self.is_bare()
    }

    /// The restrictions of the document, those of the frames around it
    /// included.
    pub fn sandbox(&self) -> Option<frames::Sandbox> {
        self.shared.place.sandbox.get()
    }

    /// The origin of the document as script sees it: `null` if it is opaque.
    pub fn origin(&self) -> String {
        self.shared.origin().text().to_owned()
    }

    /// `window.name`
    pub fn window_name(&self) -> String {
        self.shared.place.name.borrow().clone()
    }

    pub(crate) fn frames(&self) -> Rc<Frames> {
        // Set in `build`; without it, there are none.
        self.shared.place.frames.get().cloned().unwrap_or_default()
    }

    fn drop_children(&mut self, id: u32) {
        // The innermost first.
        for (remote, _) in self.frames().remotes.children(id) {
            self.drop_remote_frame(FrameId(remote));
        }
        for id in self.frames().below(id).into_iter().skip(1).rev() {
            self.drop_frame(FrameId(id));
        }
    }

    /// Takes a frame's document and all that belongs to it.
    fn clear_frame(&mut self, shared: &Rc<Shared>, document: Document, url: &str) -> Document {
        let main = self.frames().get(0).unwrap_or_else(|| shared.clone());
        // In the context of the page, so that the frame needs none.
        self.with_shared(main, |js| {
            js.with_scope(|scope| {
                let page = ffi::shared(scope);
                ffi::set_current(scope, shared);
                let old = clear(scope, document, url);
                frames::retire(scope, shared);
                ffi::set_current(scope, page);
                old
            })
        })
    }

    /// The user went back or forward to an entry that `history.pushState` or a
    /// fragment has made: the document gets its URL, and `popstate` fires with
    /// its state, then `hashchange` if the fragment is another one. `state` is
    /// what [`JsHost::push_history`] got, or `None` for the entry the document
    /// was loaded with.
    pub fn restore_history(&mut self, url: &str, state: Option<&[u8]>) {
        if self.is_bare() {
            let state = &mut *self.shared.state.borrow_mut();
            (state.url, state.base) = (url.to_owned(), None);
            return;
        }
        self.with_scope(|scope| {
            let value = state.and_then(|state| crate::messages::read(scope, state, Vec::new()));
            let value = value.unwrap_or_else(|| v8::null(scope).into());
            let url = js_str(scope, url).into();
            crate::messages::tell(scope, crate::messages::Event::History, 0, &[value, url]);
            event_loop::checkpoint(scope);
        });
    }

    // ----- the document -----

    /// Runs `f` with the document.
    pub fn with_document<R>(&self, f: impl FnOnce(&Document) -> R) -> R {
        f(&self.shared.state.borrow().doc)
    }

    /// Runs `f` with the document for changes that do not come from script,
    /// such as nodes the parser adds. They are not in the mutation record.
    ///
    /// Do not free nodes with `Document::remove`, as script may hold wrappers
    /// for them; use [`JsRuntime::remove_node`].
    pub fn with_document_mut<R>(&mut self, f: impl FnOnce(&mut Document) -> R) -> R {
        let state = &mut *self.shared.state.borrow_mut();
        let result = f(&mut state.doc);
        state.index.invalidate();
        state.changed_unseen();
        result
    }

    /// Says that the embedder is still parsing the document and will let
    /// scripts run in between. From now on until [`JsRuntime::end_parsing`],
    /// no node that is in the document now or that comes in through
    /// [`JsRuntime::run_parser`] is freed, as the parser may refer to it:
    /// script only detaches them. `document.write` goes to
    /// [`JsHost::document_write`].
    ///
    /// An embedder that parses in steps goes like this, with the document in
    /// the runtime whenever script can run:
    ///
    /// ```
    /// use std::mem::swap;
    /// use lean_dom::{Document, HtmlParser, ParseLimits, ParseOptions, Progress};
    /// use lean_js::{ConsoleHost, JsConfig, JsRuntime};
    ///
    /// let options = ParseOptions { scripting: true, ..Default::default() };
    /// let mut parser = HtmlParser::new(&options, &ParseLimits::default());
    /// parser.pause_at_scripts(true);
    /// parser.push(b"<p id=a><script>var n = document.querySelectorAll('*').length</script><p id=b>");
    /// parser.close();
    /// let config = JsConfig::default();
    /// let mut js = JsRuntime::new(config, Box::new(ConsoleHost), Document::new(), "about:blank")?;
    /// js.begin_parsing();
    /// loop {
    ///     let progress = js.run_parser(|doc| {
    ///         swap(parser.document_mut(), doc);
    ///         let progress = parser.run(None);
    ///         swap(parser.document_mut(), doc);
    ///         progress
    ///     });
    ///     let Progress::Script(script) = progress else { break };
    ///     js.mark_script_started(script);
    ///     let text = js.script_text(script);
    ///     js.run_script(script, &text, "about:blank")?;
    /// }
    /// js.end_parsing();
    /// assert_eq!(js.eval("n + ' ' + b.id", "")?.to_string(), "5 b");
    /// # Ok::<(), lean_js::JsError>(())
    /// ```
    pub fn begin_parsing(&mut self) {
        let state = &mut *self.shared.state.borrow_mut();
        if state.parsing.is_none() {
            state.parsing = Some(Box::new(Parsing::new(&state.doc)));
            if !self.shared.written.borrow().is_opened() {
                state.ready_state = "loading";
    state.encoding = "UTF-8";
            }
        }
    }

    /// Runs `f` with the document for the work of a parser. Unlike
    /// [`JsRuntime::with_document_mut`], this treats what it inserts like
    /// insertions by script: it is in the mutation record, mutation observers
    /// are told, custom elements are upgraded, nonces are hidden if there is a
    /// content policy, and `<meta>` elements with a policy take effect.
    ///
    /// Not so scripts and style sheets: as in a document that arrives complete,
    /// the embedder loads and runs them, and calls
    /// [`JsRuntime::mark_script_started`] for the former.
    ///
    /// `f` may insert nodes, append text to the last text node and move open
    /// elements, all that `lean_dom`'s parser does; it must not free nodes. It
    /// may swap the document out as long as it swaps it back in.
    pub fn run_parser<R>(&mut self, f: impl FnOnce(&mut Document) -> R) -> R {
        let (result, waiting) = {
            let state = &mut *self.shared.state.borrow_mut();
            let result = crate::parsing::step(&self.shared, state, f);
            let index = &state.index;
            let waiting = !index.arrived.is_empty()
                || !index.reactions.is_empty()
                || state.observers.has_records();
            (result, waiting)
        };
        if waiting {
            self.with_scope(|scope| {
                scripts::settle(scope);
                event_loop::checkpoint(scope);
            });
        }
        result
    }

    /// Says that the parser is done and refers to no node any more. What script
    /// has removed meanwhile is freed. `document.readyState` becomes
    /// `interactive`. Nothing runs yet: the event for that is fired before the
    /// next script, task or event.
    pub fn end_parsing(&mut self) {
        self.shared.state.borrow_mut().end_parsing();
        self.become_interactive();
    }

    /// Keeps a node from being freed, whatever script does with it, until
    /// [`JsRuntime::unpin_node`]. Nodes of a parser need this only outside of
    /// [`JsRuntime::begin_parsing`] and [`JsRuntime::end_parsing`].
    pub fn pin_node(&mut self, node: NodeId) {
        let state = &mut *self.shared.state.borrow_mut();
        if state.doc.is_alive(node) {
            state.kept.insert(node);
        }
    }

    /// Ends [`JsRuntime::pin_node`]. If the node is out of the document by now
    /// and out of script's reach, it is freed.
    pub fn unpin_node(&mut self, node: NodeId) {
        let state = &mut *self.shared.state.borrow_mut();
        if state.kept.remove(&node) {
            let root = state.doc.composed_root_node(node);
            state.discard_detached(root);
        }
    }

    /// Runs `f` with the document as [`JsHost::layout_rect`] sees it, to ask for
    /// the changes since a version seen there or here.
    pub fn with_view<R>(&mut self, f: impl FnOnce(&DomView) -> R) -> R {
        f(&self.shared.state.borrow_mut().view())
    }

    /// Takes a node out of the document. Its memory is freed at once if script
    /// never saw the tree, else when script lets go of it.
    pub fn remove_node(&mut self, node: NodeId) {
        // Handles may be dropped, which needs no scope.
        let state = &mut *self.shared.state.borrow_mut();
        if node != state.doc.root() && state.doc.parent(node).is_some() {
            state.detach(node);
            state.discard(node);
        }
    }

    /// The DOM changes since the last call. Call it after each task.
    pub fn take_mutations(&mut self) -> Mutations {
        std::mem::take(&mut self.shared.state.borrow_mut().mutations)
    }

    // ----- control and memory -----

    /// A handle to stop a running script from another thread.
    pub fn interrupt_handle(&self) -> InterruptHandle {
        InterruptHandle(self.isolate.thread_safe_handle())
    }

    /// Withdraws an interrupt that came after the script it was meant for had
    /// ended.
    pub fn clear_interrupt(&mut self) {
        self.isolate.cancel_terminate_execution();
    }

    /// Runs a full GC, frees detached trees script no longer reaches and
    /// returns unused heap pages. Takes milliseconds; meant for idle time and
    /// for tabs that go to the background.
    pub fn collect_garbage(&mut self) {
        let all = self.covered(true);
        self.with_scope(|scope| {
            crate::collect::collect_all(scope, &all);
            scope.memory_pressure_notification(v8::MemoryPressureLevel::Critical);
            scope.memory_pressure_notification(v8::MemoryPressureLevel::None);
        });
    }

    /// Gives back memory, to be called when the system or the embedder's own
    /// budget runs short. All of it is transparent to the page.
    pub fn low_memory(&mut self, pressure: MemoryPressure) {
        for shared in self.covered(true) {
            shared.workers.borrow().low_memory(pressure);
        }
        self.with_scope(|scope| {
            frames::each(scope, |scope| {
                let shared = ffi::shared(scope);
                if pressure == MemoryPressure::Critical {
                    shared.caches.borrow_mut().clear();
                }
                let state = &mut *shared.state.borrow_mut();
                state.log.reset();
                state.selectors.clear();
                state.memo.clear();
                state.strings.clear(scope);
                state.collections.drop_caches(scope);
                state.scratch = Vec::new();
            });
            if pressure == MemoryPressure::Moderate {
                // V8 starts to collect in steps that do not hold up the page.
                scope.memory_pressure_notification(v8::MemoryPressureLevel::Moderate);
                scope.memory_pressure_notification(v8::MemoryPressureLevel::None);
            }
        });
        // Collect after releasing the handles, including those of child frames.
        if pressure == MemoryPressure::Critical {
            self.collect_garbage();
        }
    }

    /// Everything in the V8 heap, as JSON in the format of `.heapsnapshot`
    /// files, to see what takes the memory.
    pub fn heap_snapshot(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        let entered = Entered::new(&mut self.isolate);
        v8::scope!(let scope, &mut *entered.0);
        scope.take_heap_snapshot(|piece| {
            out.extend_from_slice(piece);
            true
        });
        out
    }

    /// The parts of the V8 heap: name, bytes in use, and bytes taken from the
    /// system, which are whole pages of 256 KB.
    pub fn heap_spaces(&mut self) -> Vec<(String, usize, usize)> {
        let entered = Entered::new(&mut self.isolate);
        v8::scope!(let scope, &mut *entered.0);
        let count = scope.number_of_heap_spaces();
        (0..count)
            .filter_map(|i| scope.get_heap_space_statistics(i))
            .map(|s| {
                let name = s.space_name().to_string_lossy().into_owned();
                (name, s.space_used_size(), s.space_size())
            })
            .collect()
    }

    /// Heap statistics and the size of the binding tables.
    pub fn memory_usage(&mut self) -> JsMemory {
        let (heap, code) = {
            let entered = Entered::new(&mut self.isolate);
            v8::scope!(let scope, &mut *entered.0);
            let heap = scope.get_heap_statistics();
            (heap, scope.get_heap_code_and_metadata_statistics())
        };
        let workers = self.workers();
        let (mut wrappers, mut wrapper_table) = (0, 0);
        for shared in self.covered(false) {
            let state = shared.state.borrow();
            wrappers += state.wrappers.len();
            wrapper_table += state.wrappers.bytes()
                + state.index.bytes()
                + state.collections.bytes()
                + state.memo.bytes()
                + state.ranges.bytes()
                + state.log.heap_bytes()
                + state.layout.bytes();
        }
        JsMemory {
            heap_used: heap.used_heap_size(),
            heap_total: heap.total_heap_size(),
            heap_physical: heap.total_physical_size(),
            heap_limit: heap.heap_size_limit(),
            external: heap.external_memory(),
            malloced: heap.malloced_memory(),
            code: code.as_ref().map_or(0, |c| c.code_and_metadata_size()),
            bytecode: code.as_ref().map_or(0, |c| c.bytecode_and_metadata_size()),
            global_handles: heap.total_global_handles_size(),
            wrappers,
            wrapper_table,
            worker_heaps: workers.iter().map(WorkerHandle::heap).sum(),
            contexts: heap.number_of_native_contexts(),
        }
    }
}

/// Puts another document in the place of the current one, and drops all that
/// belonged to that. Returns it. The context is still there.
pub(crate) fn clear(scope: &mut v8::PinScope, document: Document, url: &str) -> Document {
    let shared = ffi::shared(scope);
    crate::compiles::end(shared);
    shared.queues.borrow_mut().clear();
    end_messages(shared);
    shared.online.set(lean_sys::has_network());
    crate::media::clear(shared);
    let state = &mut *shared.state.borrow_mut();
    for wrapper in state.wrappers.drain() {
        // Field 0 becomes "no node", which every callback checks.
        ffi::set_field(scope, wrapper.local(scope), 0, 0);
        wrapper.release(scope);
    }
    state.collections.clear(scope);
    state.selectors.clear();
    state.memo.clear();
    state.ranges = Default::default();
    state.inert = Default::default();
    state.made = Default::default();
    state.loose = Default::default();
    state.strings.clear(scope);
    state.index.invalidate();
    state.mutations = Mutations::default();
    state.changed_unseen();
    state.observers = Default::default();
    state.layout = Default::default();
    let mut host = shared.host.borrow_mut();
    for id in state.canvases.clear() {
        host.canvas_close(id);
    }
    state.slot_signals = Vec::new();
    state.late_animations = Vec::new();
    state.current_script = None;
    state.running.clear();
    state.source_bytes = 0;
    state.started_scripts.clear();
    state.force_async.clear();
    state.made_as.clear();
    state.decoders.clear();
    state.requests.clear();
    state.pinned.clear();
    state.module_texts.clear();
    state.kept.clear();
    state.parsing = None;
    state.base = None;
    state.index.arrived.clear();
    state.index.forget_reactions();
    state.index.custom.clear();
    state.sheets = Default::default();
    state.live.clear();
    shared.pointers.take();
    if shared.place.is_main() {
        shared.heap.listened.borrow_mut().clear();
    }
    shared.caches.borrow_mut().clear();
    *shared.modules.borrow_mut() = Default::default();
    shared.interfaces.borrow_mut().new_context();
    state.hooks = Default::default();
    state.ready_state = "loading";
    shared.written.borrow_mut().clear();
    shared.unannounced.set(false);
    state.collect_at = MIN_COLLECT;
    state.url = url.to_owned();
    state.inherited_base = None;
    shared.place.renew();
    std::mem::replace(&mut state.doc, document)
}

/// Ends the workers and closes the ports of a document.
fn end_messages(shared: &Shared) {
    shared.workers.borrow_mut().end_all();
    sockets::end_all(shared);
    shared.idb.borrow_mut().clear();
    shared.settle.set(false);
    let ports = &mut *shared.ports.borrow_mut();
    ports.clear(&shared.mail);
    if shared.inside.is_none() && shared.place.is_main() {
        ports.family.end();
    }
    shared.mail.clear();
    shared.put_off.set(false);
}

/// Frames and the page hold each other; this lets go of the frames.
fn forget_frames(shared: &Shared) {
    if let Some(frames) = shared.place.frames.get() {
        drop(frames.clear());
    }
}

fn sandboxed() -> JsError {
    let why = "scripts are disabled in a sandboxed document";
    JsError::new(JsErrorKind::Config, why)
}

impl Drop for JsRuntime {
    fn drop(&mut self) {
        let all = self.covered(false);
        for shared in &all {
            end_messages(shared);
        }
        // They stop at once, save for what V8 does not interrupt.
        for shared in &all {
            shared.workers.borrow_mut().join(Duration::from_secs(2));
        }
        // From here on, only the page is left; V8 may still ask for it.
        ffi::set_current(&mut self.isolate, &self.shared);
        forget_frames(&self.shared);
        ffi::enter_for_drop(&self.isolate);
        crate::compiles::end_all(&self.shared);
        platform::close_tasks(&self.isolate);
    }
}

impl fmt::Debug for JsRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsRuntime").finish_non_exhaustive()
    }
}

/// The state callbacks reach, for a runtime that has just been made.
pub(crate) fn new_shared(
    config: &JsConfig,
    mut host: Box<dyn JsHost>,
    document: Document,
    url: &str,
    heap: Rc<Heap>,
    inside: Option<Rc<Inside>>,
    link: (Arc<Mailbox>, Arc<Family>),
) -> Rc<Shared> {
    let now = host.now();
    let shared = shared_parts(config, host, document, url, heap, inside, link);
    shared.time_origin.set(now);
    Rc::new(shared)
}

/// The state of a document in any place, whose times start at 0.
pub(crate) fn shared_parts(
    config: &JsConfig,
    host: Box<dyn JsHost>,
    document: Document,
    url: &str,
    heap: Rc<Heap>,
    inside: Option<Rc<Inside>>,
    (mail, family): (Arc<Mailbox>, Arc<Family>),
) -> Shared {
    let mut state = State::new(document, url);
    state.limits = config.limits;
    state.user_agent.clone_from(&config.user_agent);
    state.languages = config.languages.join(",");
    state.pdf_viewer = config.pdf_viewer;
    state.viewport = config.viewport;
    state.device_pixel_ratio = config.device_pixel_ratio;
    let host = Rc::new(RefCell::new(host));
    let _ = state.live.host.set(crate::events::HostLink(host.clone()));
    Shared {
        state: RefCell::new(state),
        queues: RefCell::new(Queues::default()),
        host,
        templates: OnceCell::new(),
        interfaces: RefCell::default(),
        modules: RefCell::default(),
        caches: RefCell::default(),
        _network: {
            let weak = Arc::downgrade(&mail);
            lean_sys::NetworkWatch::new(move || {
                if let Some(mail) = weak.upgrade() {
                    mail.push(crate::messages::Mail::Network(lean_sys::has_network()));
                }
            })
        },
        online: Cell::new(lean_sys::has_network()),
        mail,
        ports: RefCell::new(Ports::new(family)),
        workers: RefCell::new(Workers::new(config)),
        sockets: RefCell::default(),
        idb: RefCell::default(),
        highlights: RefCell::default(),
        pointers: RefCell::default(),
        players: RefCell::default(),
        settle: Cell::new(false),
        put_off: Cell::new(false),
        inside,
        heap,
        context: RefCell::default(),
        multi: Cell::new(false),
        working: Cell::new(0),
        holds_ids: Cell::new(false),
        place: Place::default(),
        time_origin: Cell::new(0.0),
        skipped: Rc::default(),
        from_snapshot: Cell::new(false),
        undecorated: Cell::new(false),
        policed: Cell::new(false),
        trusted: Cell::default(),
        roots: Cell::default(),
        reporting: Cell::new(false),
        unannounced: Cell::new(false),
        writing: Cell::new(0),
        written: RefCell::default(),
        limits: config.limits,
    }
}

/// A context from the embedded snapshot, set up for the document.
fn context_from_snapshot(
    scope: &mut v8::PinScope<'_, '_, ()>,
) -> Result<v8::Global<v8::Context>, JsError> {
    let failed = || JsError::new(JsErrorKind::Config, "could not set up the context");
    let shared = ffi::shared(scope);
    let context =
        v8::Context::from_snapshot(scope, 0, v8::ContextOptions::default()).ok_or_else(failed)?;
    frames::mark(scope, context, shared);
    let scope = &mut v8::ContextScope::new(scope, context);
    if shared.templates.get().is_none() {
        let templates = Templates::load(scope).ok_or_else(failed)?;
        let _ = shared.templates.set(Rc::new(templates));
    }
    let window = context.global(scope);
    let key = crate::snapshot::hooks_key(scope);
    let list = window
        .get_private(scope, key)
        .and_then(|v| v8::Local::<v8::Array>::try_from(v).ok())
        .ok_or_else(failed)?;
    let hooks = Hooks::from_values(scope, |i| {
        list.get_index(scope, i)
            .unwrap_or_else(|| v8::undefined(scope).into())
    });
    let document = {
        let key = js_str(scope, "document");
        let object = window
            .get(scope, key.into())
            .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
            .ok_or_else(failed)?;
        let state = &mut *shared.state.borrow_mut();
        let root = state.doc.root();
        ffi::set_field(scope, object, 0, root.index() as u32);
        state.wrappers.insert(root, Slot::new(scope, object));
        object
    };
    let _ = document;
    policy::start(scope, context);
    let configure = hooks.configure.clone().ok_or_else(failed)?;
    shared.state.borrow_mut().hooks = hooks;
    v8::tc_scope!(let tc, scope);
    let configure = v8::Local::new(tc, configure);
    if configure.call(tc, window.into(), &[]).is_none() {
        return Err(event_loop::caught(tc).error);
    }
    policy::tell_types(tc);
    Ok(v8::Global::new(tc, context))
}

/// Creates a context for the document: from the snapshot if the isolate has
/// one, else from the templates by running the prelude.
pub(crate) fn make_context(scope: &mut v8::PinScope<'_, '_, ()>) -> Result<v8::Global<v8::Context>, JsError> {
    ffi::shared(scope).roots.set(ffi::Roots::new(scope));
    if ffi::shared(scope).from_snapshot.get() {
        context_from_snapshot(scope)
    } else {
        new_context(scope)
    }
}

/// Creates a context for the document in the shared state and runs the
/// prelude in it.
pub(crate) fn new_context(
    scope: &mut v8::PinScope<'_, '_, ()>,
) -> Result<v8::Global<v8::Context>, JsError> {
    let failed = || JsError::new(JsErrorKind::Config, "could not set up the context");
    let shared = ffi::shared(scope);
    let templates = shared.templates.get().ok_or_else(failed)?;
    let context = v8::Context::new(
        scope,
        v8::ContextOptions {
            global_template: Some(templates.global(scope)),
            ..Default::default()
        },
    );
    frames::mark(scope, context, shared);
    let scope = &mut v8::ContextScope::new(scope, context);
    let window = context.global(scope);
    let native = templates.install(scope, window).ok_or_else(failed)?;
    let document = {
        let state = &mut *shared.state.borrow_mut();
        let root = state.doc.root();
        wrap(scope, state, root).ok_or_else(failed)?
    };
    let key = js_str(scope, "document");
    window.set(scope, key.into(), document.into());

    v8::tc_scope!(let tc, scope);
    let run = v8::String::new_from_onebyte_const(tc, &PRELUDE)
        .and_then(|source| {
            let name = v8::String::new(tc, PRELUDE_NAME)?;
            let origin = v8::ScriptOrigin::new(
                tc,
                name.into(),
                0,
                0,
                false,
                -1,
                None,
                false,
                false,
                false,
                None,
            );
            crate::snapshot::compile_prelude(tc, source, &origin)?.run(tc)
        })
        .and_then(|f| v8::Local::<v8::Function>::try_from(f).ok())
        .and_then(|f| f.call(tc, window.into(), &[native.into(), window.into()]));
    if run.is_none() {
        return Err(event_loop::caught(tc).error);
    }
    policy::start(tc, context);
    policy::tell_types(tc);
    Ok(v8::Global::new(tc, context))
}

pub(crate) fn compile<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: &str,
    url: &str,
) -> Option<v8::Local<'s, v8::Script>> {
    compile_with(scope, source, url, false, &ScriptMeta::default())
}

/// Runs tasks until none is due or `end` has come. `None` if one used up the
/// heap: that has to be cleaned up before the next one.
fn run_tasks(scope: &mut v8::PinScope, go_on: &impl Fn(&v8::Isolate) -> bool) -> Option<IdleState> {
    platform::pump(scope);
    loop {
        if ffi::shared(scope).ended() {
            return Some(IdleState::Idle);
        }
        if !frames::run_one(scope) {
            let now = event_loop::now(scope);
            let next = frames::next_due(scope);
            return Some(match next {
                None => IdleState::Idle,
                // Became due just now.
                Some(at) if at <= now && go_on(scope) => continue,
                Some(at) => IdleState::WaitingForTimer {
                    due_in_ms: (at - now).max(0.0),
                },
            });
        }
        if !go_on(scope) {
            return Some(IdleState::DeadlineReached);
        }
        if ffi::shared(scope).heap.out_of_memory.get().is_some() {
            return None;
        }
    }
}

/// Compiles a classic script. The page is told nothing about the errors of a
/// `muted` one; `meta` is for the modules it imports.
pub(crate) fn compile_with<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: &str,
    url: &str,
    muted: bool,
    meta: &ScriptMeta,
) -> Option<v8::Local<'s, v8::Script>> {
    if !limits::may_compile(scope, source.len()) {
        let message = js_str(scope, limits::TOO_MUCH_SOURCE);
        let error = v8::Exception::range_error(scope, message);
        scope.throw_exception(error);
        return None;
    }
    let text = source;
    let source = js_str(scope, text);
    let name = js_str(scope, url).into();
    // With another number in the options, V8 does not give two frames the same
    // compiled script.
    let inside = !ffi::shared(scope).place.is_main();
    let options = (inside || *meta != ScriptMeta::default()).then(|| meta.to_options(scope));
    let origin = v8::ScriptOrigin::new(
        scope, name, 0, 0, false, -1, None, muted, false, false, options,
    );
    let script = codecache::script(scope, text, source, &origin)?;
    frames::note_script(scope, script.script_id());
    Some(script)
}

/// How much script may see of a response when the host does not say: what the
/// origins of page and response suggest.
pub(crate) fn guess_info(page: &str, asked: &str, got: &str) -> ResponseInfo {
    let origin = |u: &str| url::Url::parse(u).map(|u| u.origin()).ok();
    let same = origin(page).is_some_and(|o| Some(o) == origin(got));
    ResponseInfo {
        kind: if same {
            ResponseKind::Basic
        } else {
            ResponseKind::Cors
        },
        redirected: asked.split('#').next() != got.split('#').next(),
    }
}

/// Queues the task that settles a `fetch()` promise.
pub(crate) fn finish_fetch(
    scope: &mut v8::PinScope,
    id: u32,
    result: Result<FetchResponse, String>,
    info: Option<ResponseInfo>,
    streamed: bool,
) {
    let shared = ffi::shared(scope);
    let Some(function) = shared.state.borrow().hooks.fetch_done.clone() else {
        return;
    };
    // Unknown, or answered already.
    let Some(url) = shared.queues.borrow_mut().fetches.remove(&id) else {
        return;
    };
    let number = id;
    let id = v8::Integer::new_from_unsigned(scope, id).into();
    let args: Vec<v8::Local<v8::Value>> = match result {
        Err(reason) => vec![id, js_str(scope, &reason).into()],
        Ok(r) => {
            let info = info.unwrap_or_else(|| guess_info(&shared.state.borrow().url, &url, &r.url));
            let kind = match info.kind {
                ResponseKind::Basic => "basic",
                ResponseKind::Cors => "cors",
                ResponseKind::Opaque => "opaque",
                ResponseKind::OpaqueRedirect => "opaqueredirect",
            };
            let visible = matches!(info.kind, ResponseKind::Basic | ResponseKind::Cors);
            if streamed && visible {
                let queues = &mut *shared.queues.borrow_mut();
                queues.streams.insert(number, Default::default());
            } else if streamed {
                shared.host.borrow_mut().abort_fetch(number);
            }
            // Whatever the host says of an opaque response stays here.
            let r = match info.kind {
                ResponseKind::Basic | ResponseKind::Cors => r,
                ResponseKind::Opaque | ResponseKind::OpaqueRedirect => FetchResponse::default(),
            };
            let flat: Vec<v8::Local<v8::Value>> = r
                .headers
                .iter()
                .flat_map(|(k, v)| [k, v])
                .map(|s| js_str(scope, s).into())
                .collect();
            vec![
                id,
                v8::null(scope).into(),
                v8::Integer::new(scope, r.status.into()).into(),
                js_str(scope, &r.url).into(),
                v8::Array::new_with_elements(scope, &flat).into(),
                match crate::web::byte_array(scope, r.body) {
                    _ if streamed && visible => v8::Boolean::new(scope, true).into(),
                    Some(bytes) => bytes.into(),
                    None => v8::null(scope).into(),
                },
                crate::strings::js_name(scope, kind).into(),
                v8::Boolean::new(scope, info.redirected).into(),
            ]
        }
    };
    let args = args
        .into_iter()
        .map(|a| v8::Global::new(scope, a))
        .collect();
    shared
        .queues
        .borrow_mut()
        .tasks
        .push_back(event_loop::Call { function, args, from: None });
}

fn eval(scope: &mut v8::PinScope, source: &str, url: &str) -> Result<JsValue, JsError> {
    v8::tc_scope!(let tc, scope);
    let Some(script) = compile(tc, source, url) else {
        let mut error = event_loop::caught(tc).error;
        if error.kind == JsErrorKind::Exception {
            error.kind = JsErrorKind::Compile;
        }
        return Err(error);
    };
    match script.run(tc) {
        Some(value) => Ok(to_value(tc, value)),
        None => Err(event_loop::caught(tc).error),
    }
}

pub(crate) fn to_value(scope: &mut v8::PinScope, value: v8::Local<v8::Value>) -> JsValue {
    if value.is_undefined() {
        JsValue::Undefined
    } else if value.is_null() {
        JsValue::Null
    } else if value.is_boolean() {
        JsValue::Bool(value.is_true())
    } else if value.is_number() {
        JsValue::Number(value.number_value(scope).unwrap_or(f64::NAN))
    } else if value.is_string() {
        JsValue::String(value.to_rust_string_lossy(scope))
    } else {
        // Does not run user code, unlike `ToString`.
        let text = value
            .to_detail_string(scope)
            .map_or(String::new(), |s| s.to_rust_string_lossy(scope));
        JsValue::Other(text)
    }
}
