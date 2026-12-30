//! Tasks, timers, animation frames and unhandled rejections.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, VecDeque};

use crate::bindings::{Args, Ret, Scope};
use crate::error::{JsError, JsErrorKind};
use crate::ffi;
use crate::frames;
use crate::messages::{self, Mail};
use crate::state::{Heap, Shared};
use crate::streams::Stream;
use crate::strings::js_str;
use crate::workers;

/// What is left after [`JsRuntime::run_until_idle`](crate::JsRuntime::run_until_idle).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum IdleState {
    /// Nothing is queued and no timer is set.
    Idle,
    /// The next timer is due in this many milliseconds.
    WaitingForTimer {
        /// Milliseconds from now.
        due_in_ms: f64,
    },
    /// The deadline passed with work still due.
    DeadlineReached,
}

/// How much a page may do by itself.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Activity {
    /// All of it: the page is shown.
    #[default]
    Active,
    /// The page is in a background tab. Timers run in batches at least this
    /// far apart, and no animation frames are wanted.
    Background {
        /// Milliseconds between two batches of timers.
        min_interval: f64,
    },
    /// Nothing runs by itself: neither tasks nor timers nor animation frames.
    /// They wait until the page is resumed; intervals do not catch up. Events
    /// that the embedder fires are still delivered.
    Frozen,
}

/// What a page waits for, see [`JsRuntime::pending`](crate::JsRuntime::pending).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pending {
    /// Tasks that could run now, such as messages and answers to requests.
    pub tasks: usize,
    /// Requests of `fetch` and `XMLHttpRequest` without an answer, or of which
    /// the end has not arrived.
    pub fetches: usize,
    /// Scripts, style sheets and modules that the embedder still loads.
    pub resources: usize,
    /// Timers due within the time asked for, and intervals shorter than it.
    pub timers: usize,
    /// Animation frame callbacks.
    pub frames: usize,
    /// Workers that are starting or at work.
    pub workers: usize,
    /// WebSockets, whether they are open yet or not. Something may come at any
    /// time, or never.
    pub sockets: usize,
    /// Locks of `navigator.locks` that the page and its workers hold or wait
    /// for. Other tabs may wait for them to be given back.
    pub locks: usize,
}

impl Pending {
    /// Whether nothing would be cut short by [`Activity::Frozen`]. Animation
    /// frames do not count: they stop in the background in any case.
    pub fn can_freeze(&self) -> bool {
        self.tasks == 0
            && self.fetches == 0
            && self.resources == 0
            && self.timers == 0
            && self.workers == 0
            && self.sockets == 0
            && self.locks == 0
    }
}

/// A callback with its arguments.
pub(crate) struct Call {
    pub function: v8::Global<v8::Function>,
    pub args: Vec<v8::Global<v8::Value>>,
    /// The frame whose script asked for the call, if that is not the one it
    /// runs in, see `frames::initiator`.
    pub from: Option<u32>,
}

struct Timer {
    call: std::rc::Rc<Call>,
    interval: Option<f64>,
    /// Timer nesting level, for the 4 ms clamp of the HTML standard.
    nesting: u32,
}

struct Due {
    at: f64,
    seq: u64,
    id: u32,
}

impl PartialEq for Due {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for Due {}
impl PartialOrd for Due {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Due {
    /// Reversed, as `BinaryHeap` yields the greatest element first.
    fn cmp(&self, other: &Self) -> Ordering {
        other.at.total_cmp(&self.at).then(other.seq.cmp(&self.seq))
    }
}

#[derive(Default)]
pub(crate) struct Queues {
    heap: BinaryHeap<Due>,
    timers: HashMap<u32, Timer>,
    next_timer: u32,
    seq: u64,
    /// Nesting level of the timer that is running.
    nesting: u32,
    pub tasks: VecDeque<Call>,
    /// Whether timers have a turn before tasks and messages. They alternate, as
    /// messages that lead to more messages would keep timers from running.
    timers_first: bool,
    pub frames: Vec<(u32, Call)>,
    running_frames: VecDeque<(u32, Call)>,
    next_frame: u32,
    next_fetch: u32,
    /// Requests in flight, by id, with their URLs.
    pub fetches: HashMap<u32, String>,
    /// Answers whose body is still arriving or not read to its end.
    pub streams: HashMap<u32, Stream>,
    /// The ones that the tasks for `Hooks::arrived` are about, in order.
    pub arrived: VecDeque<u32>,
    /// The WebSockets that the tasks for `Hooks::socket` are about, in order.
    pub sockets: VecDeque<u32>,
    /// Promises rejected without a handler since the last checkpoint, in
    /// order. An entry becomes `None` when its promise gets a handler.
    rejections: Vec<Option<Rejection>>,
    /// Identity hash of a promise -> places in `rejections`.
    rejected: HashMap<i32, Vec<usize>>,
    pub activity: Activity,
    /// In the background: when the last batch of timers ran, and when the next
    /// one may.
    batch: f64,
    wake_at: f64,
}

/// The promise, why it was rejected, and whether the script that did it is one
/// whose errors are hidden.
type Rejection = (v8::Global<v8::Promise>, v8::Global<v8::Value>, bool);

impl Queues {
    pub fn set_timer(&mut self, call: Call, delay: f64, repeat: bool, now: f64) -> u32 {
        let mut delay = if delay.is_finite() {
            delay.max(0.0)
        } else {
            0.0
        };
        let nesting = self.nesting + 1;
        if nesting > 5 {
            delay = delay.max(4.0);
        }
        self.next_timer = self.next_timer % (i32::MAX as u32) + 1;
        let id = self.next_timer;
        self.timers.insert(
            id,
            Timer {
                call: std::rc::Rc::new(call),
                interval: repeat.then_some(delay),
                nesting,
            },
        );
        self.schedule(id, now + delay);
        id
    }

    fn schedule(&mut self, id: u32, at: f64) {
        self.seq += 1;
        let seq = self.seq;
        self.heap.push(Due { at, seq, id });
    }

    /// Retire the settled capture's callbacks without reusing their IDs.
    /// A late cancellation must not affect a subsequent message's callbacks.
    pub fn clear_timers_and_frames(&mut self) {
        self.heap.clear();
        self.timers.clear();
        self.frames.clear();
    }

    pub fn clear_timer(&mut self, id: u32) {
        self.timers.remove(&id);
        // Cancelled entries stay in the heap until due; drop them in bulk when
        // they dominate.
        if self.heap.len() > 64 && self.heap.len() > self.timers.len() * 2 {
            let timers = &self.timers;
            self.heap.retain(|d| timers.contains_key(&d.id));
        }
    }

    /// The time the next timer may run.
    pub fn next_due(&mut self) -> Option<f64> {
        let at = self.next_set()?;
        match self.activity {
            Activity::Active => Some(at),
            // Those that came due while the batch ran wait for the next one.
            Activity::Background { .. } if at <= self.batch => Some(at),
            Activity::Background { .. } => Some(at.max(self.wake_at)),
            Activity::Frozen => None,
        }
    }

    /// The time the next timer is set to.
    fn next_set(&mut self) -> Option<f64> {
        while let Some(due) = self.heap.peek() {
            if self.timers.contains_key(&due.id) {
                return Some(due.at);
            }
            self.heap.pop();
        }
        None
    }

    /// Takes the next timer due at `now`. Intervals are rescheduled.
    fn take_due(&mut self, now: f64) -> Option<std::rc::Rc<Call>> {
        if self.next_due()? > now {
            return None;
        }
        let Due { id, at, .. } = self.heap.pop()?;
        if let Activity::Background { min_interval } = self.activity {
            if at > self.batch {
                self.batch = now;
                self.wake_at = now + min_interval.max(0.0);
            }
        }
        let timer = self.timers.get_mut(&id)?;
        self.nesting = timer.nesting;
        let Some(interval) = timer.interval else {
            return self.timers.remove(&id).map(|t| t.call);
        };
        let call = timer.call.clone();
        timer.nesting += 1;
        let interval = if timer.nesting > 5 {
            interval.max(4.0)
        } else {
            interval
        };
        self.schedule(id, now + interval);
        Some(call)
    }

    pub fn set_activity(&mut self, activity: Activity) {
        self.activity = activity;
        (self.batch, self.wake_at) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    }

    /// Timers that fire before `end`, or more often than every `every` ms.
    pub fn timers_within(&self, end: f64, every: f64) -> usize {
        let due = self.heap.iter().filter(|d| {
            self.timers
                .get(&d.id)
                .is_some_and(|t| d.at < end || t.interval.is_some_and(|i| i < every))
        });
        due.count()
    }

    /// How many timers are set.
    pub fn timer_count(&self) -> usize {
        self.timers.len()
    }

    /// Whether a task waits, which needs no timer.
    pub fn has_tasks(&self) -> bool {
        !self.tasks.is_empty()
    }

    pub fn has_timers(&self) -> bool {
        !self.timers.is_empty()
    }

    pub fn request_frame(&mut self, call: Call) -> u32 {
        self.next_frame = self.next_frame % (i32::MAX as u32) + 1;
        self.frames.push((self.next_frame, call));
        self.next_frame
    }

    /// Asks for a call at the start of the next frame.
    pub fn first_in_frame(&mut self, call: Call) {
        self.next_frame = self.next_frame % (i32::MAX as u32) + 1;
        self.frames.insert(0, (self.next_frame, call));
    }

    pub fn cancel_frame(&mut self, id: u32) {
        self.frames.retain(|f| f.0 != id);
        self.running_frames.retain(|f| f.0 != id);
    }

    /// Starts a request; it counts as in flight until it is taken out of
    /// `fetches`.
    pub fn next_fetch_id(&mut self, url: &str) -> u32 {
        let id = self.reserve_fetch_id();
        self.fetches.insert(id, url.to_owned());
        id
    }

    /// A number for a request that is somebody else's.
    pub fn reserve_fetch_id(&mut self) -> u32 {
        self.next_fetch = self.next_fetch.wrapping_add(1);
        self.next_fetch
    }

    /// Requests that the host is busy with.
    pub fn requests(&self) -> usize {
        self.fetches.len() + self.streams.values().filter(|s| !s.over).count()
    }

    /// Drops everything queued; ids keep counting.
    pub fn clear(&mut self) {
        *self = Queues {
            next_timer: self.next_timer,
            next_frame: self.next_frame,
            next_fetch: self.next_fetch,
            activity: self.activity,
            batch: self.batch,
            wake_at: self.wake_at,
            ..Default::default()
        };
    }
}

/// Milliseconds on the runtime's clock: the host's, plus what was skipped.
pub(crate) fn now(scope: &v8::Isolate) -> f64 {
    ffi::shared(scope).now()
}

/// Runs the next due task or timer. Returns whether there was one.
pub(crate) fn run_one(scope: &mut v8::PinScope) -> bool {
    let shared = ffi::shared(scope);
    if shared.queues.borrow().activity == Activity::Frozen || shared.ended() {
        return false;
    }
    let now = now(scope);
    {
        let state = &mut *shared.state.borrow_mut();
        state.new_task();
        state.memo.rest();
    }
    crate::animations::begin_task(scope);
    if shared.modules.borrow().dynamic_ready {
        shared.modules.borrow_mut().held = false;
        crate::modules::settle_dynamic(scope);
        checkpoint(scope);
        return true;
    }
    let timers_first = std::mem::take(&mut shared.queues.borrow_mut().timers_first);
    if timers_first && run_timer(scope, now) {
        return true;
    }
    let task = shared.queues.borrow_mut().tasks.pop_front();
    if let Some(call) = task {
        run_call(scope, &call);
    } else if let Some(mail) = shared.mail.take() {
        run_mail(scope, mail);
    } else {
        return !timers_first && run_timer(scope, now);
    }
    shared.queues.borrow_mut().timers_first = true;
    true
}

fn run_timer(scope: &mut v8::PinScope, now: f64) -> bool {
    let shared = ffi::shared(scope);
    let timer = shared.queues.borrow_mut().take_due(now);
    let Some(call) = timer else { return false };
    run_call(scope, &call);
    shared.queues.borrow_mut().nesting = 0;
    true
}

/// Deals with something that came from another thread, as one task.
fn run_mail(scope: &mut v8::PinScope, mail: Mail) {
    v8::scope!(let scope, scope);
    match mail {
        Mail::Network(online) => {
            if ffi::shared(scope).online.replace(online) != online {
                let global = scope.get_current_context().global(scope);
                let name = if online { "online" } else { "offline" };
                crate::writing::fire(scope, Some(global.into()), name, false);
            }
        }
        Mail::Port(id) => messages::deliver(scope, id),
        Mail::Broadcast(id, data) => messages::deliver_broadcast(scope, id, &data),
        Mail::Audio(mail) => crate::audio::deliver(scope, mail),
        Mail::Call(mail) => crate::calls::deliver(scope, mail),
        Mail::Track(mail) => crate::capture::deliver(scope, mail),
        Mail::Lock(answer) => crate::locks::deliver(scope, answer),
        Mail::Report(worker, report) => workers::on_report(scope, worker, report),
        Mail::Order(order) => workers::on_order(scope, order),
        Mail::Database => crate::idb::run(scope),
        Mail::Rest => {
            ffi::shared(scope).put_off.set(false);
            crate::scripts::settle(scope);
            crate::writing::go_on(scope);
        }
        Mail::Platform => crate::platform::pump(scope),
        Mail::Frame => return,
    }
    checkpoint(scope);
}

/// Things that are done one after the other in one task, such as the callbacks
/// of a frame. The embedder watches the task as a whole. Once it had to interrupt
/// one of them, the others are put off, or each could take as long.
pub(crate) struct Batch(u32);

impl Batch {
    pub fn begin(scope: &v8::Isolate) -> Batch {
        Batch(ffi::shared(scope).heap.cuts.get())
    }

    /// Whether script was stopped meanwhile, or is about to be.
    pub fn is_cut(&self, scope: &v8::Isolate) -> bool {
        ffi::shared(scope).heap.cuts.get() != self.0 || scope.is_execution_terminating()
    }
}

/// Queues a task for what an interrupt has cut off in the current document. A
/// page whose [heap is full](crate::state::Heap::is_full) gets no such task.
pub(crate) fn put_off(scope: &v8::Isolate) {
    let shared = ffi::shared(scope);
    if !shared.heap.is_full() && !shared.ended() && !shared.put_off.replace(true) {
        shared.mail.push(Mail::Rest);
    }
}

/// Runs the callbacks requested for this frame. After an interrupt, the others
/// come with the next one.
pub(crate) fn run_frame(scope: &mut v8::PinScope, time: f64) {
    let shared = ffi::shared(scope);
    {
        let q = &mut *shared.queues.borrow_mut();
        if q.activity != Activity::Active {
            return;
        }
        q.running_frames = std::mem::take(&mut q.frames).into();
    }
    let batch = Batch::begin(scope);
    loop {
        if batch.is_cut(scope) {
            let q = &mut *shared.queues.borrow_mut();
            let left = std::mem::take(&mut q.running_frames);
            if !shared.heap.is_full() {
                q.frames.splice(0..0, left);
            }
            break;
        }
        // Taken one by one: a callback may cancel a later one.
        let next = shared.queues.borrow_mut().running_frames.pop_front();
        let Some((_, mut call)) = next else { break };
        v8::scope!(let scope, scope);
        let arg: v8::Local<v8::Value> = v8::Number::new(scope, time).into();
        call.args = vec![v8::Global::new(scope, arg)];
        run_call(scope, &call);
    }
}

/// Calls a prelude function; reports what it throws. No microtasks run.
pub(crate) fn call<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    function: &v8::Global<v8::Function>,
    args: &[v8::Local<'s, v8::Value>],
) {
    let function = v8::Local::new(scope, function);
    let this = v8::undefined(scope).into();
    v8::tc_scope!(let tc, scope);
    if function.call(tc, this, args).is_none() {
        let error = caught(tc);
        report(tc, error);
    }
}

/// Calls a function as one task: reports what it throws, then runs microtasks.
pub(crate) fn run_call(scope: &mut v8::PinScope, call: &Call) {
    v8::scope!(let scope, scope);
    let answered = call.from.map(|from| frames::answer_for(scope, Some(from)));
    let function = v8::Local::new(scope, &call.function);
    let args: Vec<_> = call.args.iter().map(|a| v8::Local::new(scope, a)).collect();
    let this = v8::undefined(scope).into();
    {
        v8::tc_scope!(let tc, scope);
        if function.call(tc, this, &args).is_none() {
            let error = caught(tc);
            report(tc, error);
        }
    }
    if let Some(before) = answered {
        frames::answer_for(scope, before);
    }
    checkpoint(scope);
}

/// Runs microtasks, then reports promises that were left rejected.
pub(crate) fn checkpoint(scope: &mut v8::PinScope) {
    // Listeners for `unhandledrejection` may leave more promises rejected.
    // The bound stops those that always do; the rest waits for the next time.
    let batch = Batch::begin(scope);
    for _ in 0..10 {
        microtasks(scope, &batch);
        let mut more = false;
        frames::each(scope, |scope| {
            if !batch.is_cut(scope) {
                more |= report_rejections(scope, &batch);
            }
        });
        if batch.is_cut(scope) {
            frames::each(scope, |scope| {
                let shared = ffi::shared(scope);
                if shared.heap.is_full() {
                    shared.state.borrow_mut().slot_signals.clear();
                    let queues = &mut *shared.queues.borrow_mut();
                    queues.rejections.clear();
                    queues.rejected.clear();
                } else if waits_for_checkpoint(shared) {
                    put_off(scope);
                }
            });
            break;
        }
        if !more {
            break;
        }
    }
}

fn waits_for_checkpoint(shared: &Shared) -> bool {
    let state = shared.state.borrow();
    shared.settle.get()
        || state.observers.has_records()
        || !state.slot_signals.is_empty()
        || !shared.queues.borrow().rejections.is_empty()
}

fn microtasks(scope: &mut v8::PinScope, batch: &Batch) {
    // Mutation observers run after the microtasks that are queued, and may
    // queue more. The bound stops observers that keep triggering themselves.
    for _ in 0..1000 {
        scope.perform_microtask_checkpoint();
        if scope.is_execution_terminating() {
            let thrown = terminated(scope);
            report(scope, thrown);
            break;
        }
        let mut more = false;
        let mut settle = false;
        frames::each(scope, |scope| {
            if batch.is_cut(scope) {
                return;
            }
            more |= tell_observers(scope, batch);
            settle |= ffi::shared(scope).settle.get();
        });
        if batch.is_cut(scope) {
            break;
        }
        if more {
            continue;
        }
        if !settle {
            break;
        }
        // Transactions of databases take no more requests now.
        frames::each(scope, |scope| {
            if ffi::shared(scope).settle.replace(false) {
                messages::tell(scope, messages::Event::Settled, 0, &[]);
            }
        });
    }
}

/// Returns whether there was something to tell mutation observers or slots.
fn tell_observers(scope: &mut v8::PinScope, batch: &Batch) -> bool {
    let deliver = {
        let state = ffi::shared(scope).state.borrow();
        let waiting = state.observers.has_records();
        waiting.then(|| state.hooks.deliver.clone()).flatten()
    };
    if let Some(function) = &deliver {
        call(scope, function, &[]);
        if batch.is_cut(scope) {
            return true;
        }
    }
    crate::shadow::signal_slots(scope, batch) || deliver.is_some()
}

/// Returns whether script heard of a rejection, and so may have done more.
fn report_rejections(scope: &mut v8::PinScope, batch: &Batch) -> bool {
    let shared = ffi::shared(scope);
    let (rejections, hook) = {
        let queues = &mut *shared.queues.borrow_mut();
        queues.rejected.clear();
        (
            std::mem::take(&mut queues.rejections),
            shared.state.borrow().hooks.rejection.clone(),
        )
    };
    let mut heard = false;
    let mut rejections = rejections.into_iter().flatten();
    while let Some((promise, value, muted)) = rejections.next() {
        v8::scope!(let scope, scope);
        let value = v8::Local::new(scope, &value);
        let thrown = describe(scope, value, "Uncaught (in promise)");
        let handled = match &hook {
            Some(hook) if !muted && !thrown.muted => {
                heard = true;
                let args = [v8::Local::new(scope, &promise).into(), value];
                ask(scope, hook, &args)
            }
            _ => false,
        };
        if !handled {
            shared.host.borrow_mut().uncaught(&thrown.error);
        }
        if batch.is_cut(scope) {
            let queues = &mut *shared.queues.borrow_mut();
            queues.rejections.splice(0..0, rejections.map(Some));
            // The places have changed. A promise may still get a handler.
            queues.rejected.clear();
            for (at, entry) in queues.rejections.iter().enumerate() {
                if let Some((promise, ..)) = entry {
                    let hash = v8::Local::new(scope, promise).get_identity_hash().get();
                    queues.rejected.entry(hash).or_default().push(at);
                }
            }
            break;
        }
    }
    heard
}

/// Something script threw and did not catch.
pub(crate) struct Thrown {
    /// All there is to know, for the embedder.
    pub error: JsError,
    value: Option<v8::Global<v8::Value>>,
    /// It comes from a script of another origin that did not allow reading it,
    /// so the page is told only that there was an error.
    muted: bool,
    /// An interrupt that ends the script below as well. Whoever stops it there
    /// tells the embedder.
    goes_on: bool,
}

impl From<JsError> for Thrown {
    fn from(error: JsError) -> Thrown {
        Thrown {
            error,
            value: None,
            muted: false,
            goes_on: false,
        }
    }
}

/// Calls a hook of the prelude that answers whether script dealt with an
/// error. What the hook throws counts as no.
fn ask<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    hook: &v8::Global<v8::Function>,
    args: &[v8::Local<'s, v8::Value>],
) -> bool {
    let shared = ffi::shared(scope);
    if shared.reporting.replace(true) {
        return false;
    }
    let handled = {
        v8::tc_scope!(let tc, scope);
        let hook = v8::Local::new(tc, hook);
        let this = v8::undefined(tc).into();
        let result = hook.call(tc, this, args);
        let handled = result.is_some_and(|r| r.is_true());
        if tc.has_terminated() {
            let thrown = terminated(tc);
            tell_uncaught(tc, &thrown);
        }
        handled
    };
    shared.reporting.set(false);
    handled
}

/// Calls a hook of the prelude and reports what it throws. Returns whether it
/// answered `true`.
pub(crate) fn ask_or_report<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    hook: &v8::Global<v8::Function>,
    args: &[v8::Local<'s, v8::Value>],
) -> bool {
    let hook = v8::Local::new(scope, hook);
    let this = v8::undefined(scope).into();
    v8::tc_scope!(let tc, scope);
    match hook.call(tc, this, args) {
        Some(answer) => answer.is_true(),
        None => {
            let error = caught(tc);
            report(tc, error);
            false
        }
    }
}

/// Fires `error` at the window. Returns whether a listener dealt with it, so
/// that it need not be reported.
pub(crate) fn fire_error(scope: &mut v8::PinScope, thrown: &Thrown) -> bool {
    if !matches!(
        thrown.error.kind,
        JsErrorKind::Exception | JsErrorKind::Compile
    ) {
        return false;
    }
    let hook = ffi::shared(scope).state.borrow().hooks.error.clone();
    let Some(hook) = hook else { return false };
    v8::scope!(let scope, scope);
    let null: v8::Local<v8::Value> = v8::null(scope).into();
    let args = if thrown.muted {
        let zero = v8::Integer::new(scope, 0).into();
        let empty = v8::String::empty(scope).into();
        [
            js_str(scope, "Script error.").into(),
            empty,
            zero,
            zero,
            null,
        ]
    } else {
        let e = &thrown.error;
        [
            js_str(scope, &e.message).into(),
            js_str(scope, &e.url).into(),
            v8::Integer::new_from_unsigned(scope, e.line).into(),
            v8::Integer::new_from_unsigned(scope, e.column).into(),
            thrown
                .value
                .as_ref()
                .map_or(null, |v| v8::Local::new(scope, v)),
        ]
    };
    ask(scope, &hook, &args)
}

/// Reports an exception: to the window, and unless that dealt with it, to the
/// host. Called with nothing borrowed.
pub(crate) fn report(scope: &mut v8::PinScope, thrown: Thrown) {
    if !fire_error(scope, &thrown) {
        tell_uncaught(scope, &thrown);
    }
}

/// Tells the host, unless somebody else will.
fn tell_uncaught(scope: &v8::PinScope, thrown: &Thrown) {
    if !thrown.goes_on {
        ffi::shared(scope).host.borrow_mut().uncaught(&thrown.error);
    }
}

/// What to know about a value that was thrown earlier.
pub(crate) fn describe(
    scope: &mut v8::PinScope,
    value: v8::Local<v8::Value>,
    prefix: &str,
) -> Thrown {
    v8::tc_scope!(let tc, scope);
    let message = v8::Exception::create_message(tc, value);
    let mut error = JsError::from_exception(tc, JsErrorKind::Exception, value, message);
    if let Some(rest) = error.message.strip_prefix("Uncaught") {
        error.message = format!("{prefix}{rest}");
    }
    Thrown {
        error,
        value: Some(v8::Global::new(tc, value)),
        muted: message.is_opaque(),
        goes_on: false,
    }
}

/// Says why script was stopped, and lifts that if no script is below that has
/// to stop as well.
fn terminated(scope: &v8::PinScope) -> Thrown {
    let shared = ffi::shared(scope);
    let mut goes_on = false;
    // In a worker that has to end, nothing else may run, nor in a page whose
    // heap is full: each callback after this one would fill it further. The
    // runtime lifts that when it has cleaned up.
    if !shared.mail.is_stopped() && shared.heap.out_of_memory.get().is_none() {
        goes_on = is_called_by_script(scope);
        if !goes_on {
            scope.cancel_terminate_execution();
        }
    }
    if !goes_on {
        // Script that was stopped may have left some.
        frames::forget_askers(scope);
        end_run(&shared.heap);
        shared.heap.cuts.set(shared.heap.cuts.get().wrapping_add(1));
    }
    let error = if shared.heap.out_of_memory.get().is_some() {
        JsError::new(JsErrorKind::OutOfMemory, "script exceeded the heap limit")
    } else {
        JsError::new(JsErrorKind::Terminated, "script was interrupted")
    };
    Thrown { goes_on, ..error.into() }
}

/// Does again what an interrupt has cut short in the prelude and pages rely on.
/// Nothing that is allowed or refused depends on it.
pub(crate) fn make_up(scope: &mut v8::PinScope) {
    let heap = &ffi::shared(scope).heap;
    if heap.unfinished.get() && !scope.is_execution_terminating() {
        heap.unfinished.set(false);
        frames::each(scope, |scope| {
            crate::policy::tell_types(scope);
            crate::html::complete(scope);
        });
    }
}

/// `runs()`: an array with the number of the run of script, which ends when all
/// script on the stack is stopped. The preludes mark with it what is at work,
/// as a `finally` does not run then. All of them see the same memory, so that no
/// script has to run when a run ends: that could be stopped again, or be some
/// that the page has put in the way.
pub(crate) fn runs(scope: Scope, _args: Args, mut rv: Ret) {
    let heap = &ffi::shared(scope).heap;
    let store = heap.runs.get_or_init(|| {
        let first = 1u32.to_ne_bytes().to_vec();
        v8::ArrayBuffer::new_backing_store_from_vec(first).make_shared()
    });
    let buffer = v8::ArrayBuffer::with_backing_store(scope, store);
    if let Some(array) = v8::Uint32Array::new(scope, buffer, 0, 1) {
        rv.set(array.into());
    }
}

fn end_run(heap: &Heap) {
    let Some(store) = heap.runs.get() else { return };
    let mut number = [0; 4];
    for (to, from) in number.iter_mut().zip(store.iter()) {
        *to = from.get();
    }
    // 0 is for no run at all.
    let next = u32::from_ne_bytes(number).wrapping_add(1).max(1);
    for (to, from) in store.iter().zip(next.to_ne_bytes()) {
        to.set(from);
    }
}

/// Whether there is script on the stack, which has called the engine.
fn is_called_by_script(scope: &v8::PinScope) -> bool {
    v8::StackTrace::current_stack_trace(scope, 1).is_some_and(|t| t.get_frame_count() > 0)
}

/// Turns what a `TryCatch` caught into an error. An interrupt goes on through
/// all script that waits for this one, and then the isolate is usable again.
pub(crate) fn caught<'s, 'o, 'i>(
    tc: &mut v8::PinnedRef<'s, v8::TryCatch<'_, 'o, v8::HandleScope<'i>>>,
) -> Thrown {
    if tc.has_terminated() {
        return terminated(tc);
    }
    let (exception, message) = (tc.exception(), tc.message());
    tc.reset();
    match (exception, message) {
        (Some(e), Some(m)) => Thrown {
            error: JsError::from_exception(tc, JsErrorKind::Exception, e, m),
            value: Some(v8::Global::new(tc, e)),
            muted: m.is_opaque(),
            goes_on: false,
        },
        _ => JsError::new(JsErrorKind::Exception, "unknown error").into(),
    }
}

pub(crate) fn on_promise_rejected(scope: &mut v8::PinScope, message: &v8::PromiseRejectMessage) {
    let shared = ffi::shared(scope);
    let promise = message.get_promise();
    let hash = promise.get_identity_hash().get();
    match message.get_event() {
        v8::PromiseRejectEvent::PromiseRejectWithNoHandler => {
            let value = message
                .get_value()
                .unwrap_or_else(|| v8::undefined(scope).into());
            // A value that is no error object does not know its script. When
            // a rejection is only passed on, no script runs, and V8 does not
            // check the index of the frame it is asked for.
            let muted = v8::StackTrace::current_stack_trace(scope, 1)
                .filter(|s| s.get_frame_count() > 0)
                .and_then(|s| s.get_frame(scope, 0))
                .and_then(|f| f.get_script_name(scope))
                .map(|url| url.to_rust_string_lossy(scope))
                .is_some_and(|url| shared.host.borrow_mut().mutes_errors(&url));
            let entry = (
                v8::Global::new(scope, promise),
                v8::Global::new(scope, value),
                muted,
            );
            let queues = &mut *shared.queues.borrow_mut();
            queues
                .rejected
                .entry(hash)
                .or_default()
                .push(queues.rejections.len());
            queues.rejections.push(Some(entry));
        }
        v8::PromiseRejectEvent::PromiseHandlerAddedAfterReject => {
            let queues = &mut *shared.queues.borrow_mut();
            let Queues {
                rejections,
                rejected,
                ..
            } = queues;
            for &at in rejected.get(&hash).into_iter().flatten() {
                if let Some(entry) = rejections.get_mut(at) {
                    if entry.as_ref().is_some_and(|(p, ..)| promise == *p) {
                        *entry = None;
                    }
                }
            }
        }
        _ => {}
    }
}

#[test]
fn network_changes_update_the_getter_before_dispatch() {
    let doc = lean_dom::parse_html(b"<p>", None);
    let mut js = crate::JsRuntime::new(Default::default(), Box::new(crate::ConsoleHost), doc, "about:blank").unwrap();
    js.shared().online.set(true);
    js.eval("var seen = []; onoffline = ononline = e => seen.push(e.type + navigator.onLine)", "").unwrap();
    for state in [true, false, false, true] {
        js.shared().mail.push(Mail::Network(state));
    }
    js.run_until_idle(std::time::Duration::from_secs(1));
    assert_eq!(js.eval("seen.join()", "").unwrap().to_string(), "offlinefalse,onlinetrue");
}
