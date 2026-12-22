//! Tasks, timers, animation frames and unhandled rejections.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, VecDeque};

use crate::error::{JsError, JsErrorKind};
use crate::ffi;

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

/// A callback with its arguments.
pub(crate) struct Call {
    pub function: v8::Global<v8::Function>,
    pub args: Vec<v8::Global<v8::Value>>,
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
    pub frames: Vec<(u32, v8::Global<v8::Function>)>,
    running_frames: VecDeque<(u32, v8::Global<v8::Function>)>,
    next_frame: u32,
    next_fetch: u32,
    /// Promises rejected without a handler since the last checkpoint.
    rejections: Vec<(v8::Global<v8::Promise>, v8::Global<v8::Value>)>,
}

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

    pub fn clear_timer(&mut self, id: u32) {
        self.timers.remove(&id);
        // Cancelled entries stay in the heap until due; drop them in bulk when
        // they dominate.
        if self.heap.len() > 64 && self.heap.len() > self.timers.len() * 2 {
            let timers = &self.timers;
            self.heap.retain(|d| timers.contains_key(&d.id));
        }
    }

    /// The time the next timer is due.
    pub fn next_due(&mut self) -> Option<f64> {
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
        let id = self.heap.pop()?.id;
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

    pub fn has_timers(&self) -> bool {
        !self.timers.is_empty()
    }

    pub fn request_frame(&mut self, function: v8::Global<v8::Function>) -> u32 {
        self.next_frame = self.next_frame % (i32::MAX as u32) + 1;
        self.frames.push((self.next_frame, function));
        self.next_frame
    }

    pub fn cancel_frame(&mut self, id: u32) {
        self.frames.retain(|f| f.0 != id);
        self.running_frames.retain(|f| f.0 != id);
    }

    pub fn next_fetch_id(&mut self) -> u32 {
        self.next_fetch = self.next_fetch.wrapping_add(1);
        self.next_fetch
    }

    /// Drops everything queued; ids keep counting.
    pub fn clear(&mut self) {
        *self = Queues {
            next_timer: self.next_timer,
            next_frame: self.next_frame,
            next_fetch: self.next_fetch,
            ..Default::default()
        };
    }
}

/// Milliseconds from the host clock.
pub(crate) fn now(scope: &v8::Isolate) -> f64 {
    ffi::shared(scope).host.borrow_mut().now()
}

/// Runs the next due task or timer. Returns whether there was one.
pub(crate) fn run_one(scope: &mut v8::PinScope) -> bool {
    let shared = ffi::shared(scope);
    let now = now(scope);
    let task = shared.queues.borrow_mut().tasks.pop_front();
    if let Some(call) = task {
        run_call(scope, &call);
        return true;
    }
    let timer = shared.queues.borrow_mut().take_due(now);
    let Some(call) = timer else { return false };
    run_call(scope, &call);
    shared.queues.borrow_mut().nesting = 0;
    true
}

/// Runs the callbacks requested for this frame.
pub(crate) fn run_frame(scope: &mut v8::PinScope, time: f64) {
    let shared = ffi::shared(scope);
    {
        let q = &mut *shared.queues.borrow_mut();
        q.running_frames = std::mem::take(&mut q.frames).into();
    }
    loop {
        // Taken one by one: a callback may cancel a later one.
        let next = shared.queues.borrow_mut().running_frames.pop_front();
        let Some((_, function)) = next else { break };
        v8::scope!(let scope, scope);
        let arg: v8::Local<v8::Value> = v8::Number::new(scope, time).into();
        let call = Call {
            args: vec![v8::Global::new(scope, arg)],
            function,
        };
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
    checkpoint(scope);
}

/// Runs microtasks, then reports promises that were left rejected.
pub(crate) fn checkpoint(scope: &mut v8::PinScope) {
    let shared = ffi::shared(scope);
    // Mutation observers run after the microtasks that are queued, and may
    // queue more. The bound stops observers that keep triggering themselves.
    for _ in 0..1000 {
        scope.perform_microtask_checkpoint();
        if scope.is_execution_terminating() {
            let error = terminated(scope);
            report(scope, error);
            break;
        }
        let deliver = {
            let state = shared.state.borrow();
            if !state.observers.has_records() {
                break;
            }
            state.hooks.deliver.clone()
        };
        let Some(function) = deliver else { break };
        call(scope, &function, &[]);
    }
    let rejections = std::mem::take(&mut shared.queues.borrow_mut().rejections);
    for (_, value) in rejections {
        v8::scope!(let scope, scope);
        let value = v8::Local::new(scope, &value);
        let error = describe(scope, value, "Uncaught (in promise)");
        report(scope, error);
    }
}

pub(crate) fn report(scope: &v8::Isolate, error: JsError) {
    ffi::shared(scope).host.borrow_mut().uncaught(&error);
}

/// Builds an error for a value that was thrown earlier.
pub(crate) fn describe(
    scope: &mut v8::PinScope,
    value: v8::Local<v8::Value>,
    prefix: &str,
) -> JsError {
    v8::tc_scope!(let tc, scope);
    let message = v8::Exception::create_message(tc, value);
    let mut error = JsError::from_exception(tc, JsErrorKind::Exception, value, message);
    if let Some(rest) = error.message.strip_prefix("Uncaught") {
        error.message = format!("{prefix}{rest}");
    }
    error
}

/// Lifts a termination and says why it happened.
fn terminated(isolate: &v8::Isolate) -> JsError {
    isolate.cancel_terminate_execution();
    if ffi::shared(isolate).out_of_memory.get().is_some() {
        JsError::new(JsErrorKind::OutOfMemory, "script exceeded the heap limit")
    } else {
        JsError::new(JsErrorKind::Terminated, "script was interrupted")
    }
}

/// Turns what a `TryCatch` caught into an error, and clears termination so the
/// isolate stays usable.
pub(crate) fn caught<'s, 'o, 'i>(
    tc: &mut v8::PinnedRef<'s, v8::TryCatch<'_, 'o, v8::HandleScope<'i>>>,
) -> JsError {
    if tc.has_terminated() {
        return terminated(tc);
    }
    let (exception, message) = (tc.exception(), tc.message());
    tc.reset();
    match (exception, message) {
        (Some(e), Some(m)) => JsError::from_exception(tc, JsErrorKind::Exception, e, m),
        _ => JsError::new(JsErrorKind::Exception, "unknown error"),
    }
}

pub(crate) fn on_promise_rejected(scope: &mut v8::PinScope, message: &v8::PromiseRejectMessage) {
    let shared = ffi::shared(scope);
    let promise = message.get_promise();
    match message.get_event() {
        v8::PromiseRejectEvent::PromiseRejectWithNoHandler => {
            let value = message
                .get_value()
                .unwrap_or_else(|| v8::undefined(scope).into());
            let entry = (
                v8::Global::new(scope, promise),
                v8::Global::new(scope, value),
            );
            shared.queues.borrow_mut().rejections.push(entry);
        }
        v8::PromiseRejectEvent::PromiseHandlerAddedAfterReject => shared
            .queues
            .borrow_mut()
            .rejections
            .retain(|(p, _)| promise != *p),
        _ => {}
    }
}
