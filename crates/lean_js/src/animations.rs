//! Web Animations: what script says to the host's animations, and what they
//! say to script.
//!
//! The rules for the times of an animation of script are in
//! `prelude_animations.js`; the host only learns when it starts, at which time
//! it stands still, and when it is gone. Animations and transitions of style
//! sheets are the host's, script asks for them.

use lean_dom::NodeId;

use crate::bindings::{add_native, coarse, list_length, node_arg, wrap, Args, Ret, Scope, Natives};
use crate::event_loop::{self, Call};
use crate::events::{self, Arg, Listening};
use crate::ffi;
use crate::host::DomView;
use crate::runtime::JsRuntime;
use crate::strings::{js_str, to_text};

/// The number of an animation, which the host gives out: from 1 to 2^53, and
/// never twice in a document.
pub type AnimationNumber = u64;

/// `direction`
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum AnimationDirection {
    #[default]
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

/// `fill`. `auto` is `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum AnimationFill {
    #[default]
    None,
    Forwards,
    Backwards,
    Both,
}

/// `composite`
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum AnimationComposite {
    #[default]
    Replace,
    Add,
    Accumulate,
}

/// The timing of an effect. Times are in ms and finite, unless it says
/// otherwise.
#[derive(Clone, Debug, PartialEq)]
pub struct AnimationTiming {
    /// `delay`, may be negative.
    pub delay: f64,
    /// `endDelay`, may be negative.
    pub end_delay: f64,
    /// Of one iteration; not negative, may be infinite.
    pub duration: f64,
    /// Not negative, may be infinite.
    pub iterations: f64,
    /// Not negative.
    pub iteration_start: f64,
    /// Which way it runs.
    pub direction: AnimationDirection,
    /// What holds before and after it.
    pub fill: AnimationFill,
    /// A timing function of CSS that is known to be valid.
    pub easing: String,
    /// `iterationComposite` is `accumulate`.
    pub accumulate: bool,
}

impl Default for AnimationTiming {
    fn default() -> Self {
        AnimationTiming {
            delay: 0.0,
            end_delay: 0.0,
            duration: 0.0,
            iterations: 1.0,
            iteration_start: 0.0,
            direction: AnimationDirection::Normal,
            fill: AnimationFill::None,
            easing: "linear".to_owned(),
            accumulate: false,
        }
    }
}

/// A keyframe.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AnimationKeyframe {
    /// Where it is, from 0 to 1. They are in order.
    pub offset: f64,
    /// A timing function of CSS, up to the next one.
    pub easing: String,
    /// `None` is `auto`: as for the whole effect.
    pub composite: Option<AnimationComposite>,
    /// The declarations, as in a `style` attribute.
    pub css: String,
}

/// Where an animation of script is in time. The times of the timeline are those
/// of [`JsHost::now`](crate::JsHost::now).
///
/// With a `start`, its time is `(now - start) * rate`. Without one it stands
/// still at `hold`, whether it is paused or waits for the next frame to start;
/// one of the two is always there. With a rate of 0 there may be both, and
/// `hold` counts.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AnimationClock {
    /// `startTime`
    pub start: Option<f64>,
    /// `currentTime`, if there is no start or the rate is 0.
    pub hold: Option<f64>,
    /// `playbackRate`
    pub rate: f64,
}

/// A new animation of script.
#[derive(Clone, Debug, PartialEq)]
pub struct AnimationRequest {
    /// The element, which need not be in the document.
    pub node: NodeId,
    /// The pseudo-element of it, such as `::before`, or empty.
    pub pseudo: String,
    /// What it does.
    pub keyframes: Vec<AnimationKeyframe>,
    /// How long, how often.
    pub timing: AnimationTiming,
    /// How it joins what is below it.
    pub composite: AnimationComposite,
    /// Where it is now.
    pub clock: AnimationClock,
}

/// What made an animation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnimationSource {
    /// [`JsHost::animate`](crate::JsHost::animate)
    Script,
    /// `animation-name`, with that name.
    Animation(String),
    /// `transition-property`, with the longhand or custom property.
    Transition(String),
}

/// `playState`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum AnimationPlayState {
    Idle,
    Running,
    Paused,
    Finished,
}

/// What the host knows about an animation.
#[derive(Clone, Debug, PartialEq)]
pub struct AnimationInfo {
    /// The element.
    pub node: NodeId,
    /// The pseudo-element of it, or empty.
    pub pseudo: String,
    /// What made it.
    pub source: AnimationSource,
    /// `playState`
    pub state: AnimationPlayState,
    /// `startTime`, on the clock of [`JsHost::now`](crate::JsHost::now).
    pub start: Option<f64>,
    /// `currentTime`
    pub current: Option<f64>,
    /// `playbackRate`
    pub rate: f64,
    /// Whether it waits for the next frame to begin. Then `start` is `None`
    /// and `current` where it will begin.
    pub pending: bool,
    /// `effect.getTiming()`
    pub timing: AnimationTiming,
}

/// What happened to an animation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum AnimationEventKind {
    TransitionRun,
    TransitionStart,
    TransitionEnd,
    TransitionCancel,
    AnimationStart,
    AnimationIteration,
    AnimationEnd,
    AnimationCancel,
    /// Any animation is over, also one of script: for the `finish` event and
    /// the promise `finished`.
    Finish,
    /// One of a style sheet was cancelled by a change of styles: for the
    /// `cancel` event.
    Cancel,
    /// One of script is over and hidden by others, and has no effect any more:
    /// for the `remove` event. The host still knows it, for `commitStyles()`.
    Remove,
}

impl AnimationEventKind {
    /// The type of the event at the element, and what it was called once.
    fn names(self) -> Option<(&'static str, &'static str)> {
        Some(match self {
            AnimationEventKind::TransitionRun => ("transitionrun", ""),
            AnimationEventKind::TransitionStart => ("transitionstart", ""),
            AnimationEventKind::TransitionEnd => ("transitionend", "webkitTransitionEnd"),
            AnimationEventKind::TransitionCancel => ("transitioncancel", ""),
            AnimationEventKind::AnimationStart => ("animationstart", "webkitAnimationStart"),
            AnimationEventKind::AnimationIteration => {
                ("animationiteration", "webkitAnimationIteration")
            }
            AnimationEventKind::AnimationEnd => ("animationend", "webkitAnimationEnd"),
            AnimationEventKind::AnimationCancel => ("animationcancel", ""),
            AnimationEventKind::Finish | AnimationEventKind::Cancel | AnimationEventKind::Remove => {
                return None
            }
        })
    }

    fn is_transition(self) -> bool {
        matches!(
            self,
            AnimationEventKind::TransitionRun
                | AnimationEventKind::TransitionStart
                | AnimationEventKind::TransitionEnd
                | AnimationEventKind::TransitionCancel
        )
    }
}

/// See [`JsRuntime::deliver_animations`].
#[derive(Clone, Debug, PartialEq)]
pub struct AnimationEvent {
    /// What happened.
    pub kind: AnimationEventKind,
    /// To which one, which may be gone already.
    pub animation: AnimationNumber,
    /// The element. If it has been freed, nothing is fired.
    pub node: NodeId,
    /// The pseudo-element of it, or empty.
    pub pseudo: String,
    /// `animationName` or `propertyName`.
    pub name: String,
    /// `elapsedTime`, in seconds.
    pub elapsed: f64,
}

/// What a host makes of a value of a property, see
/// [`JsHost::css_value`](crate::JsHost::css_value).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CssValue {
    /// The host does not check values: they stay as they are.
    Unchecked,
    /// The property does not take it.
    Invalid,
    /// The value as CSSOM shows it.
    Valid(String),
}

impl DomView<'_> {
    /// The time of `document.timeline` for the running script, on the clock of
    /// [`JsHost::now`](crate::JsHost::now): styles that script asks for have to
    /// be those of this time. `None` if script has not asked for animations;
    /// then any time will do. Once it has, each task has a time from its start.
    pub fn timeline(&self) -> Option<f64> {
        self.time
    }
}

/// So many events wait for the next frame at most.
const MAX_LATE: usize = 10_000;

impl JsRuntime {
    /// Tells script what happened to animations and transitions, in this order:
    /// fires `transitionend`, `animationstart` and so on at the elements, starts
    /// those animations of script that wait for a frame, and settles what
    /// [`JsHost::animate`](crate::JsHost::animate) promised.
    ///
    /// Call it for each document once per frame, after the host has moved the
    /// animations to `time` and before
    /// [`run_animation_frame`](JsRuntime::run_animation_frame), and also with
    /// no events. `time` is on the clock of [`JsHost::now`](crate::JsHost::now).
    /// It costs nothing if there is nothing to tell. The frame that follows has
    /// the same time. If script is interrupted, the events that are left come with
    /// the next one.
    pub fn deliver_animations(&mut self, time: f64, events: &[AnimationEvent]) {
        if self.is_bare() {
            return;
        }
        let late = std::mem::take(&mut self.shared().state.borrow_mut().late_animations);
        let events: Vec<&AnimationEvent> = late.iter().chain(events).collect();
        let cuts = self.shared().heap.cuts.get();
        let ours = self.shared().state.borrow().animates;
        let mut told = Vec::new();
        for (at, event) in events.iter().enumerate() {
            if self.shared().heap.cuts.get() != cuts {
                if self.shared().heap.lost.get() {
                    return;
                }
                // With what script has not been told of before.
                let (before, left) = events.split_at(at);
                let before = before.iter().filter(|e| e.kind.names().is_none());
                let late = before.chain(left).take(MAX_LATE).map(|&e| e.clone()).collect();
                self.shared().state.borrow_mut().late_animations = late;
                return;
            }
            let Some((name, old)) = event.kind.names() else {
                let sign = if event.kind == AnimationEventKind::Remove { -1.0 } else { 1.0 };
                told.push(Arg::Number(sign * event.animation as f64));
                continue;
            };
            if !self.with_document(|doc| doc.is_alive(event.node)) {
                continue;
            }
            let target = events::EventTarget::Node(event.node);
            let name = if self.is_heard(target, name) {
                name
            } else if !old.is_empty() && self.listening(old) != Listening::No {
                old
            } else {
                continue;
            };
            let args = [
                Arg::Node(event.node),
                Arg::Text(name),
                Arg::Flag(event.kind.is_transition()),
                Arg::Text(&event.name),
                Arg::Number(event.elapsed),
                Arg::Text(&event.pseudo),
                Arg::Number(event.animation as f64),
            ];
            self.call_at(time, events::Call::AnimationEvent, &args);
        }
        if ours {
            self.shared().state.borrow_mut().frame_time = Some(time);
            self.call_at(time, events::Call::Animated, &[Arg::List(told)]);
            self.call_at(time, events::Call::Animated, &[]);
        }
    }

    /// Calls the prelude in a task whose timeline has this time.
    fn call_at(&mut self, time: f64, call: events::Call, args: &[Arg]) {
        self.with_scope(|scope| {
            let shared = ffi::shared(scope);
            let origin = shared.time_origin.get();
            shared.state.borrow_mut().timeline = Some(coarse(time - origin) + origin);
            events::call_prelude(scope, call, args);
            event_loop::checkpoint(scope);
        });
    }
}

// ----- functions for the prelude -----

pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    add_native(s, natives, "animates", animates);
    add_native(s, natives, "time", time);
    add_native(s, natives, "scrollTimeline", scroll_timeline);
    add_native(s, natives, "nextFrame", next_frame);
    add_native(s, natives, "start", start);
    add_native(s, natives, "clock", set_clock);
    add_native(s, natives, "timing", set_timing);
    add_native(s, natives, "keyframes", set_keyframes);
    add_native(s, natives, "frames", keyframes);
    add_native(s, natives, "info", info);
    add_native(s, natives, "list", list);
    add_native(s, natives, "commit", commit);
    add_native(s, natives, "drop", drop_one);
    add_native(s, natives, "persist", persist);
}

/// `animates()`: whether the host moves what it is told to. From now on the
/// host's events are for script, too.
fn animates(scope: Scope, _args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    shared.state.borrow_mut().animates = true;
    rv.set_bool(shared.host.borrow_mut().animates());
}

/// A task begins. If script has asked for animations, its timeline has the time
/// of now, so that styles and animations agree whoever asks first.
#[inline]
pub(crate) fn begin_task(scope: &v8::Isolate) {
    if ffi::shared(scope).state.borrow().animates {
        now(scope);
    }
}

/// The time of the timeline on the clock of the host. It is that of the frame,
/// or of the task, from the first question on.
pub(crate) fn now(scope: &v8::Isolate) -> f64 {
    let shared = ffi::shared(scope);
    if let Some(time) = shared.state.borrow().timeline {
        return time;
    }
    let origin = shared.time_origin.get();
    let time = coarse(shared.now() - origin) + origin;
    shared.state.borrow_mut().timeline = Some(time);
    time
}

/// `time()`: since the origin of the document.
fn time(scope: Scope, _args: Args, mut rv: Ret) {
    let time = now(scope) - ffi::shared(scope).time_origin.get();
    // Without what adding the origin has left behind.
    rv.set_double((time * 10.0).round() / 10.0);
}

/// `nextFrame(f, g)`: calls `f` and then `g` at the start of the next frame, before what the
/// page has asked for.
fn next_frame(scope: Scope, args: Args, _rv: Ret) {
    for i in [1, 0] {
        let Ok(function) = v8::Local::<v8::Function>::try_from(args.get(i)) else {
            return;
        };
        let call = Call {
            function: v8::Global::new(scope, function),
            args: Vec::new(),
            from: None,
        };
        ffi::shared(scope).queues.borrow_mut().first_in_frame(call);
    }
}

fn scroll_timeline(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let id = id_arg(scope, &args);
    let shared = ffi::shared(scope);
    if args.length() == 1 {
        let source = shared
            .host
            .borrow_mut()
            .view_source(&shared.state.borrow_mut().view(), node);
        if let Some(element) = source.and_then(|n| wrap(scope, &mut shared.state.borrow_mut(), n)) {
            rv.set(element.into());
        }
        return;
    }
    let Some(text) = to_text(scope, args.get(2)) else {
        return;
    };
    let start = number(scope, args.get(3)).filter(|n| n.is_finite()).unwrap_or_default();
    let state = &mut *shared.state.borrow_mut();
    let mut host = shared.host.borrow_mut();
    if let Some(progress) = host.scroll_timeline(&state.view(), node, &text, id, start) {
        rv.set_double(progress);
    }
}

fn number(scope: &mut v8::PinScope, value: v8::Local<v8::Value>) -> Option<f64> {
    if !value.is_number() {
        return None;
    }
    value.number_value(scope).filter(|v| !v.is_nan())
}

fn id_arg(scope: &mut v8::PinScope, args: &Args) -> AnimationNumber {
    number(scope, args.get(1)).unwrap_or(0.0) as AnimationNumber
}

fn items<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    value: v8::Local<v8::Value>,
) -> Vec<v8::Local<'s, v8::Value>> {
    let Ok(array) = v8::Local::<v8::Array>::try_from(value) else {
        return Vec::new();
    };
    (0..list_length(array))
        .filter_map(|i| array.get_index(scope, i))
        .collect()
}

const COMPOSITES: [AnimationComposite; 3] = [
    AnimationComposite::Replace,
    AnimationComposite::Add,
    AnimationComposite::Accumulate,
];
const DIRECTIONS: [AnimationDirection; 4] = [
    AnimationDirection::Normal,
    AnimationDirection::Reverse,
    AnimationDirection::Alternate,
    AnimationDirection::AlternateReverse,
];
const FILLS: [AnimationFill; 4] = [
    AnimationFill::None,
    AnimationFill::Forwards,
    AnimationFill::Backwards,
    AnimationFill::Both,
];

fn choice<T: Copy>(
    scope: &mut v8::PinScope,
    value: v8::Local<v8::Value>,
    all: &[T],
) -> Option<T> {
    all.get(value.uint32_value(scope)? as usize).copied()
}

fn read_keyframes(
    scope: &mut v8::PinScope,
    value: v8::Local<v8::Value>,
) -> Vec<AnimationKeyframe> {
    let all = items(scope, value);
    let mut out = Vec::with_capacity(all.len() / 4);
    for part in all.chunks_exact(4) {
        out.push(AnimationKeyframe {
            offset: number(scope, part[0]).unwrap_or(0.0),
            easing: to_text(scope, part[1]).unwrap_or_default(),
            composite: choice(scope, part[2], &COMPOSITES),
            css: to_text(scope, part[3]).unwrap_or_default(),
        });
    }
    out
}

fn read_timing(
    scope: &mut v8::PinScope,
    value: v8::Local<v8::Value>,
) -> AnimationTiming {
    let mut timing = AnimationTiming::default();
    let all = items(scope, value);
    let [delay, end_delay, duration, iterations, iteration_start, direction, fill, easing, accumulate] =
        all[..]
    else {
        return timing;
    };
    timing.delay = number(scope, delay).unwrap_or(0.0);
    timing.end_delay = number(scope, end_delay).unwrap_or(0.0);
    timing.duration = number(scope, duration).unwrap_or(0.0);
    timing.iterations = number(scope, iterations).unwrap_or(1.0);
    timing.iteration_start = number(scope, iteration_start).unwrap_or(0.0);
    timing.direction = choice(scope, direction, &DIRECTIONS).unwrap_or_default();
    timing.fill = choice(scope, fill, &FILLS).unwrap_or_default();
    timing.easing = to_text(scope, easing).unwrap_or_default();
    timing.accumulate = accumulate.is_true();
    timing
}

/// Start, hold and rate, from argument `at` on.
fn read_clock(scope: &mut v8::PinScope, args: &Args, at: i32) -> AnimationClock {
    let origin = ffi::shared(scope).time_origin.get();
    AnimationClock {
        start: number(scope, args.get(at)).map(|t| t + origin),
        hold: number(scope, args.get(at + 1)),
        rate: number(scope, args.get(at + 2)).unwrap_or(1.0),
    }
}

/// `start(element, pseudo, keyframes, timing, composite, start, hold, rate)`:
/// the number of the new animation, or `undefined`. The first argument of all
/// these functions is the element, as it knows its document.
fn start(scope: Scope, args: Args, mut rv: Ret) {
    let pseudo = to_text(scope, args.get(1)).unwrap_or_default();
    let keyframes = read_keyframes(scope, args.get(2));
    let timing = read_timing(scope, args.get(3));
    let composite = choice(scope, args.get(4), &COMPOSITES).unwrap_or_default();
    let clock = read_clock(scope, &args, 5);
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let request = AnimationRequest { node, pseudo, keyframes, timing, composite, clock };
    now(scope);
    let shared = ffi::shared(scope);
    let state = &mut *shared.state.borrow_mut();
    let id = shared.host.borrow_mut().animate(&state.view(), request);
    if let Some(id) = id {
        rv.set_double(id as f64);
    }
}

fn set_clock(scope: Scope, args: Args, _rv: Ret) {
    let id = id_arg(scope, &args);
    let clock = read_clock(scope, &args, 2);
    now(scope);
    let shared = ffi::shared(scope);
    let state = &mut *shared.state.borrow_mut();
    let mut host = shared.host.borrow_mut();
    host.set_animation_clock(&state.view(), id, clock);
}

fn set_timing(scope: Scope, args: Args, _rv: Ret) {
    let id = id_arg(scope, &args);
    let timing = read_timing(scope, args.get(2));
    let shared = ffi::shared(scope);
    let state = &mut *shared.state.borrow_mut();
    let mut host = shared.host.borrow_mut();
    host.set_animation_timing(&state.view(), id, timing);
}

fn set_keyframes(scope: Scope, args: Args, _rv: Ret) {
    let id = id_arg(scope, &args);
    let frames = read_keyframes(scope, args.get(2));
    let composite = choice(scope, args.get(3), &COMPOSITES).unwrap_or_default();
    let shared = ffi::shared(scope);
    let state = &mut *shared.state.borrow_mut();
    let mut host = shared.host.borrow_mut();
    host.set_animation_keyframes(&state.view(), id, frames, composite);
}

fn position<T: PartialEq>(all: &[T], one: &T) -> f64 {
    all.iter().position(|x| x == one).unwrap_or(0) as f64
}

/// `frames(element, id)`: offset, easing, composite operation (3 for none) and
/// declarations of each keyframe.
fn keyframes(scope: Scope, args: Args, mut rv: Ret) {
    let id = id_arg(scope, &args);
    let frames = {
        let shared = ffi::shared(scope);
        let state = &mut *shared.state.borrow_mut();
        let mut host = shared.host.borrow_mut();
        host.animation_keyframes(&state.view(), id)
    };
    let mut out: Vec<v8::Local<v8::Value>> = Vec::with_capacity(frames.len() * 4);
    for f in &frames {
        let composite = f.composite.map_or(3.0, |c| position(&COMPOSITES, &c));
        out.push(v8::Number::new(scope, f.offset).into());
        out.push(js_str(scope, &f.easing).into());
        out.push(v8::Number::new(scope, composite).into());
        out.push(js_str(scope, &f.css).into());
    }
    rv.set(v8::Array::new_with_elements(scope, &out).into());
}

/// `info(element, id)`: start, current time, rate, state and timing, or
/// `undefined`.
fn info(scope: Scope, args: Args, mut rv: Ret) {
    let id = id_arg(scope, &args);
    now(scope);
    let shared = ffi::shared(scope);
    let info = {
        let state = &mut *shared.state.borrow_mut();
        let mut host = shared.host.borrow_mut();
        host.animation(&state.view(), id)
    };
    let Some(info) = info else { return };
    let origin = shared.time_origin.get();
    let state = match info.state {
        AnimationPlayState::Idle => 0.0,
        AnimationPlayState::Running => 1.0,
        AnimationPlayState::Paused => 2.0,
        AnimationPlayState::Finished => 3.0,
    };
    let t = &info.timing;
    let numbers = [
        info.start.map(|v| v - origin),
        info.current,
        Some(info.rate),
        Some(state),
        Some(t.delay),
        Some(t.end_delay),
        Some(t.duration),
        Some(t.iterations),
        Some(t.iteration_start),
        Some(position(&DIRECTIONS, &t.direction)),
        Some(position(&FILLS, &t.fill)),
    ];
    let mut out: Vec<v8::Local<v8::Value>> = Vec::with_capacity(13);
    for n in numbers {
        out.push(match n {
            Some(n) => v8::Number::new(scope, n).into(),
            None => v8::null(scope).into(),
        });
    }
    out.push(js_str(scope, &t.easing).into());
    out.push(v8::Boolean::new(scope, info.pending).into());
    rv.set(v8::Array::new_with_elements(scope, &out).into());
}

/// `list(element or null, below)`: of each animation its number, element,
/// pseudo-element, what made it (0 script, 1 an animation, 2 a transition) and
/// the name of that.
fn list(scope: Scope, args: Args, mut rv: Ret) {
    let node = node_arg(scope, args.get(0));
    if node.is_none() && !args.get(0).is_null() {
        return rv.set(v8::Array::new(scope, 0).into());
    }
    let below = args.get(1).is_true();
    now(scope);
    let shared = ffi::shared(scope);
    let found: Vec<(AnimationNumber, AnimationInfo)> = {
        let state = &mut *shared.state.borrow_mut();
        let view = state.view();
        let mut host = shared.host.borrow_mut();
        let ids = host.animations(&view, node, below);
        ids.into_iter()
            .filter_map(|id| Some((id, host.animation(&view, id)?)))
            .collect()
    };
    let mut out: Vec<v8::Local<v8::Value>> = Vec::with_capacity(found.len() * 5);
    for (id, info) in &found {
        let (kind, name) = match &info.source {
            AnimationSource::Script => (0, ""),
            AnimationSource::Animation(name) => (1, name.as_str()),
            AnimationSource::Transition(name) => (2, name.as_str()),
        };
        out.push(v8::Number::new(scope, *id as f64).into());
        let element = wrap(scope, &mut shared.state.borrow_mut(), info.node);
        out.push(element.map_or_else(|| v8::null(scope).into(), Into::into));
        out.push(js_str(scope, &info.pseudo).into());
        out.push(v8::Integer::new(scope, kind).into());
        out.push(js_str(scope, name).into());
    }
    rv.set(v8::Array::new_with_elements(scope, &out).into());
}

/// `commit(element, id)`: names and values for the `style` attribute.
fn commit(scope: Scope, args: Args, mut rv: Ret) {
    let id = id_arg(scope, &args);
    now(scope);
    let styles = {
        let shared = ffi::shared(scope);
        let state = &mut *shared.state.borrow_mut();
        let mut host = shared.host.borrow_mut();
        host.animation_styles(&state.view(), id)
    };
    let Some(styles) = styles else { return };
    let mut out: Vec<v8::Local<v8::Value>> = Vec::with_capacity(styles.len() * 2);
    for (name, value) in &styles {
        out.push(js_str(scope, name).into());
        out.push(js_str(scope, value).into());
    }
    rv.set(v8::Array::new_with_elements(scope, &out).into());
}

fn drop_one(scope: Scope, args: Args, _rv: Ret) {
    let id = id_arg(scope, &args);
    ffi::shared(scope).host.borrow_mut().drop_animation(id);
}

fn persist(scope: Scope, args: Args, _rv: Ret) {
    let id = id_arg(scope, &args);
    let shared = ffi::shared(scope);
    let state = &mut *shared.state.borrow_mut();
    let mut host = shared.host.borrow_mut();
    host.persist_animation(&state.view(), id);
}

/// `registerProperty(name, syntax, inherits, initial)`: whether it is valid.
pub(crate) fn register_property(scope: Scope, args: Args, mut rv: Ret) {
    let (Some(name), Some(syntax)) = (to_text(scope, args.get(0)), to_text(scope, args.get(1))) else {
        return;
    };
    let initial = args.get(3).is_string().then(|| args.get(3).to_rust_string_lossy(scope));
    let host = &ffi::shared(scope).host;
    let valid = host.borrow_mut().register_property(&name, &syntax, args.get(2).is_true(), initial.as_deref());
    rv.set_bool(valid);
}

/// `cssValue(property, value)`: the value as CSSOM shows it, or `undefined` if
/// the property does not take it.
pub(crate) fn css_value(scope: Scope, args: Args, mut rv: Ret) {
    let (Some(name), Some(value)) = (to_text(scope, args.get(0)), to_text(scope, args.get(1)))
    else {
        return;
    };
    let answer = ffi::shared(scope)
        .host
        .borrow_mut()
        .css_value(&name, &value);
    match answer {
        CssValue::Unchecked => rv.set(js_str(scope, value.trim()).into()),
        CssValue::Invalid => {}
        CssValue::Valid(text) => rv.set(js_str(scope, &text).into()),
    }
}
