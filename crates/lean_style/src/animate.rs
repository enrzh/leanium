//! Animations and transitions of a [`StyleMap`].
//!
//! An element that something moves on has two styles more than others: its
//! *base*, which is what the rules give it, and its *rest*, the same if
//! nothing moved around it either. What moves is put on top of the base, into
//! a style that only this element has. Transitions start from differences
//! between two rests, so nothing that runs starts another one.
//!
//! [`StyleMap::tick`] changes that own style in place where nothing else
//! depends on it. Everything else, like inherited values, goes the way of
//! [`StyleMap::restyle`], which comes here for each element it looks at
//! ([`Styler::animated`]).

mod drive;
mod view;
pub use view::ViewEffect;

use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::mem::{size_of, size_of_val, take};
use std::ops::Deref;
use std::rc::{Rc, Weak};

use lean_dom::{Atom, Document, NodeId};

use crate::attr;
use crate::cascade::{adjust, modern_bit, whole_pixels, Computed, With};
use crate::collect::SheetSet;
use crate::color::{self, Exact};
use crate::declarations::{parse_frames_text, Block, Decl};
use crate::easing::Easing;
use crate::engine::{ResultKey, Styled, Styler};
use crate::interpolate::{flip, is_fixed, is_padded, Blend, Op};
use crate::map::{PseudoStyles, StyleMap, NONE, PSEUDOS};
use crate::matching::Lists;
use crate::motion::*;
use crate::properties::{ComputedStyle, MotionStyle, PropertyId as P, Value};
use crate::reach::{Points, Reach, Way, MAX_WAYS};
use crate::restyle::{damage, Damage, StyleChange};
use crate::rules::FastMap;
use crate::shorthands::Flow;
use crate::space::Transforms;
use crate::stylesheet::{Keyframe, Keyframes};
use crate::timelines::{Line, Timeline};
use crate::timing::{AnimationPhase, EffectTiming, Moment};
use crate::values::*;
use crate::vars::{CustomValue, Registry};
use crate::StyleContext;

/// Animations of one element at a time; of more only the first ones run.
const MAX_PER_ELEMENT: usize = 1024;
/// Animations of a document.
const MAX_ANIMATIONS: usize = 200_000;
/// Keyframes of one animation.
const MAX_FRAMES: usize = 4096;
/// Custom properties of one animation, or that transitions compare.
const MAX_CUSTOM: usize = 1024;
/// Properties of all animations of an element together; the lowest animations
/// are left out beyond that.
const MAX_LAYERS: usize = 16_384;
/// Bytes that the keyframes of all animations of a document may take. One
/// that has no room left has no effect; its times and events go on.
const MAX_BYTES: usize = 32 << 20;
/// How much of that has to be given back before keyframes that there was no
/// room for are tried again, so that this happens only a few times.
const ROOM_STEP: usize = MAX_BYTES / 32;
/// Elements that wait for such room. More of them get it only with their next
/// style.
const MAX_CROWDED: usize = 4096;
/// How many of those are tried again in one frame.
const MAX_RETRIES: usize = 16;
/// Among how many keyframes of a rule to look for equal ones.
const MAX_ALIKE: usize = 8;

/// An animation or transition of a [`StyleMap`]. Never given out twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AnimationId {
    serial: u64,
    index: u32,
}

/// What of an element is animated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
#[allow(missing_docs)]
pub enum AnimatedPart {
    /// The element itself.
    Element,
    Before,
    After,
    Marker,
    Backdrop,
    FirstLetter,
    FirstLine,
}

impl AnimatedPart {
    const ALL: [AnimatedPart; 7] = [
        AnimatedPart::Element,
        AnimatedPart::Before,
        AnimatedPart::After,
        AnimatedPart::Marker,
        AnimatedPart::Backdrop,
        AnimatedPart::FirstLetter,
        AnimatedPart::FirstLine,
    ];

    /// The selector of the pseudo-element, empty for the element.
    pub fn as_str(self) -> &'static str {
        match self {
            AnimatedPart::Element => "",
            AnimatedPart::Before => "::before",
            AnimatedPart::After => "::after",
            AnimatedPart::Marker => "::marker",
            AnimatedPart::Backdrop => "::backdrop",
            AnimatedPart::FirstLetter => "::first-letter",
            AnimatedPart::FirstLine => "::first-line",
        }
    }
}

/// What happened to an animation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
    /// For the `finish` event and the `finished` promise of an `Animation`.
    Finish,
    /// For the `cancel` event of an `Animation`.
    Cancel,
    /// For the `remove` event of an `Animation`, see [`ReplaceState`].
    Remove,
}

impl AnimationEventKind {
    /// The `type` of the event.
    pub fn as_str(self) -> &'static str {
        match self {
            AnimationEventKind::TransitionRun => "transitionrun",
            AnimationEventKind::TransitionStart => "transitionstart",
            AnimationEventKind::TransitionEnd => "transitionend",
            AnimationEventKind::TransitionCancel => "transitioncancel",
            AnimationEventKind::AnimationStart => "animationstart",
            AnimationEventKind::AnimationIteration => "animationiteration",
            AnimationEventKind::AnimationEnd => "animationend",
            AnimationEventKind::AnimationCancel => "animationcancel",
            AnimationEventKind::Finish => "finish",
            AnimationEventKind::Cancel => "cancel",
            AnimationEventKind::Remove => "remove",
        }
    }
}

/// `replaceState` of an `Animation`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReplaceState {
    /// It has an effect as long as its timing says.
    #[default]
    Active,
    /// It ended, and later ones that ended as well hide it completely; it has
    /// no effect any more and [`StyleMap::animations`] leaves it out.
    Removed,
    /// It is never removed, see [`StyleMap::persist_animation`].
    Persisted,
}

/// An event to dispatch, in the order of [`Tick::events`].
#[derive(Clone, Debug, PartialEq)]
pub struct AnimationEvent {
    /// What happened.
    pub kind: AnimationEventKind,
    /// To which one. Those that ended or were cancelled may be gone already.
    pub animation: AnimationId,
    /// The target of the event; may have been removed meanwhile.
    pub node: NodeId,
    /// For `pseudoElement`.
    pub part: AnimatedPart,
    /// `animationName` or `propertyName`; empty for those of scripts.
    pub name: Rc<str>,
    /// `elapsedTime`, in seconds; for `finish` and `cancel` the current time
    /// in ms.
    pub elapsed: f64,
    /// When it happened, on the clock of [`StyleContext::now`].
    pub time: f64,
}

/// New values of an element for which nothing but moving and blending what is
/// painted already is needed. They are in its style, too.
#[derive(Clone, Debug, PartialEq)]
pub struct Composited {
    /// The element.
    pub node: NodeId,
    /// Or a pseudo-element of it.
    pub part: AnimatedPart,
    /// `opacity`, if that is animated.
    pub opacity: Option<f32>,
    /// `translate`, `rotate`, `scale` and `transform`, to be applied in this
    /// order, if one of them is animated.
    pub transform: Option<[Transforms; 4]>,
}

/// What [`StyleMap::tick`] found. Keep one for all ticks, then it does not
/// allocate.
#[derive(Debug, Default)]
pub struct Tick {
    /// The elements with another style, as from [`StyleMap::restyle`]. Those
    /// where only `opacity` and transforms moved are in `composited` instead.
    pub changed: Vec<(NodeId, Damage)>,
    /// What only has to be put together again.
    pub composited: Vec<Composited>,
    /// To be dispatched in this order.
    pub events: Vec<AnimationEvent>,
    /// When to call it again: a time on the clock of [`StyleContext::now`],
    /// not later than that for the next frame, or `None` if nothing will
    /// happen by itself. See [`StyleMap::next_tick`].
    pub next: Option<f64>,
    /// Everything was styled again, see
    /// [`RestyleResult::full`](crate::RestyleResult::full).
    pub full: bool,
    /// See [`RestyleResult::silent`](crate::RestyleResult::silent).
    pub silent: bool,
}

impl Tick {
    /// The strongest damage apart from what is composited.
    pub fn damage(&self) -> Option<Damage> {
        self.changed.iter().map(|c| c.1).max()
    }
}

/// `playState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum PlayState {
    Idle,
    Running,
    Paused,
    Finished,
}

/// What made an animation.
#[derive(Clone, Debug, PartialEq)]
pub enum AnimationSource {
    /// `animation-name`, with that name: a `CSSAnimation`.
    Animation(Rc<str>),
    /// `transition-property`, with the longhand or custom property: a
    /// `CSSTransition`.
    Transition(Rc<str>),
    /// [`StyleMap::animate`].
    Script,
}

/// What scripts can ask about an animation.
#[derive(Clone, Debug, PartialEq)]
pub struct AnimationInfo {
    /// The element.
    pub node: NodeId,
    /// Or a pseudo-element of it.
    pub part: AnimatedPart,
    /// What made it.
    pub source: AnimationSource,
    /// `playState`.
    pub state: PlayState,
    /// `currentTime`.
    pub current_time: Option<f64>,
    /// `startTime`, on the clock of [`StyleContext::now`].
    pub start_time: Option<f64>,
    /// Whether it waits for the next frame to start, see
    /// [`StyleContext::between_frames`]. Then `startTime` is null for scripts.
    pub pending: bool,
    /// `playbackRate`.
    pub rate: f64,
    /// `effect.getTiming()`.
    pub timing: EffectTiming,
    /// For `effect.getComputedTiming()`.
    pub moment: Moment,
    /// `effect.composite`.
    pub composite: Composite,
    /// `replaceState`.
    pub replace: ReplaceState,
}

/// A keyframe of [`StyleMap::animate`].
#[derive(Clone, Debug, Default)]
pub struct AnimationFrame {
    /// Where it is, from 0 to 1. Those without one are spread evenly.
    pub offset: Option<f64>,
    /// Up to the next one; `linear` if there is none.
    pub easing: Option<Easing>,
    /// `None` is `auto`: as for the whole effect.
    pub composite: Option<Composite>,
    /// The declarations, as in a `style` attribute.
    pub css: String,
}

/// Why a call to an animation did nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnimationError {
    /// It is over and forgotten, or belongs to another document.
    Gone,
    /// `InvalidStateError`: like finishing an endless one.
    State,
    /// `TypeError`: offsets out of order or beyond 0 to 1.
    Frames,
    /// There are too many.
    Limit,
}

/// An animated property.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Prop {
    Long(P),
    Custom(Rc<str>),
}

/// A value of one.
#[derive(Clone, Debug, PartialEq)]
enum Val {
    Long(Value),
    Custom(Option<Rc<str>>),
}

/// The value of a property in a keyframe.
#[derive(Clone, Debug, PartialEq)]
struct Frame {
    at: f64,
    easing: Easing,
    composite: Composite,
    /// `None` for what is below.
    value: Option<Val>,
    /// A colour in it was written in a way that changes through Oklab.
    modern: bool,
    /// The colour that it is, if it has more than 8 bits.
    exact: Option<Box<Exact>>,
    /// It is a keyword that is kept as a number.
    word: bool,
    /// See [`sides_of`].
    sides: u8,
}

/// The keyframes of one property.
#[derive(Clone, Debug, PartialEq)]
struct Track {
    prop: Prop,
    /// Without those between two that say the same.
    frames: Vec<Frame>,
    /// Where those were.
    skipped: List<f64>,
}

impl Track {
    /// Leaves out the last but one if it is between equal ones; gives its
    /// bytes.
    fn thin(&mut self, skipped: &mut Vec<f64>) -> usize {
        let [.., a, b, c] = &self.frames[..] else {
            return 0;
        };
        if a.at >= b.at || b.at >= c.at || !a.says_the_same(b) || !b.says_the_same(c) {
            return 0;
        }
        let bytes = b.bytes();
        skipped.push(b.at);
        self.frames.remove(self.frames.len() - 2);
        bytes
    }
}

impl Frame {
    fn says_the_same(&self, other: &Frame) -> bool {
        self.value == other.value
            && self.easing == other.easing
            && self.exact == other.exact
            && (self.composite, self.modern, self.word, self.sides)
                == (other.composite, other.modern, other.word, other.sides)
    }

    fn bytes(&self) -> usize {
        size_of::<Frame>()
            + self.exact.as_ref().map_or(0, |_| size_of::<Exact>())
            + match &self.value {
                Some(Val::Long(v)) => v.heap(),
                Some(Val::Custom(v)) => v.heap(),
                None => 0,
            }
    }
}

/// What the keyframes of a document take.
#[derive(Debug, Default)]
struct Budget(Cell<usize>);

impl Budget {
    /// Whether to try again what did not fit when others took this much.
    /// What had everything for itself never does.
    fn has_room_since(&self, others: usize) -> bool {
        others > 0 && self.0.get() + ROOM_STEP.min(others) <= others
    }
}

/// A part of a [`Budget`], given back in the end.
#[derive(Debug)]
struct Share {
    of: Rc<Budget>,
    bytes: usize,
}

impl Share {
    fn new(of: &Rc<Budget>) -> Share {
        Share {
            of: of.clone(),
            bytes: 0,
        }
    }

    fn add(&mut self, bytes: usize) {
        self.bytes += bytes;
        self.of.0.set(self.of.0.get() + bytes);
    }

    /// Adds these if there is room for them.
    fn try_add(&mut self, bytes: usize) -> bool {
        let fits = self.of.0.get().saturating_add(bytes) <= MAX_BYTES;
        if fits {
            self.add(bytes);
        }
        fits
    }

    fn give_back(&mut self, bytes: usize) {
        let bytes = bytes.min(self.bytes);
        self.bytes -= bytes;
        self.of.0.set(self.of.0.get().saturating_sub(bytes));
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.give_back(self.bytes);
    }
}

/// The keyframes of an animation, by property.
#[derive(Debug)]
struct Tracks {
    list: Vec<Track>,
    /// There was no room for them, and this is what others took then.
    refused: Option<usize>,
    /// For its end.
    share: Share,
}

impl Tracks {
    fn refused(budget: &Rc<Budget>, others: usize) -> Tracks {
        Tracks {
            list: Vec::new(),
            refused: Some(others),
            share: Share::new(budget),
        }
    }
}

impl Deref for Tracks {
    type Target = [Track];
    fn deref(&self) -> &[Track] {
        &self.list
    }
}

/// An element, or a pseudo-element of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    node: u32,
    part: u8,
}

impl Key {
    fn of(node: NodeId, part: usize) -> Key {
        Key {
            node: node.index() as u32,
            part: part as u8,
        }
    }
    fn id(self) -> Option<NodeId> {
        NodeId::from_index(self.node as usize)
    }
    fn part(self) -> AnimatedPart {
        AnimatedPart::ALL[self.part as usize % AnimatedPart::ALL.len()]
    }
}

#[derive(Debug)]
enum Kind {
    Css {
        name: Rc<str>,
        state: AnimationPlayState,
    },
    Transition {
        prop: Prop,
        to: Val,
        /// The "reversing-adjusted start value" and the factor for it.
        back: Val,
        factor: f64,
    },
    Script,
}

#[derive(Debug)]
struct Animation {
    id: AnimationId,
    key: Key,
    kind: Kind,
    /// Composite order: transitions, animations, those of scripts.
    order: (u8, u64, u32),
    timing: EffectTiming,
    rate: f64,
    start: Option<f64>,
    /// The time when `start` was found; no clock is behind it, although the
    /// one for styles may lag after that of the frame.
    since: f64,
    hold: Option<f64>,
    /// Stays at `start` until the next frame.
    waits: bool,
    /// What it goes along with, if not with the clock. Then it has no `start`, and
    /// `hold` is where that is.
    line: Option<Rc<Line>>,
    line_node: Option<(NodeId, f64)>,
    /// Not if a script has taken it from there.
    driven: bool,
    /// For keyframes that do not say.
    easing: Easing,
    composite: Composite,
    rule: Option<Rc<Keyframes>>,
    /// What `rule` takes, if it is of a script.
    share: Option<Share>,
    /// Shared by the animations of equal elements.
    tracks: Option<Rc<Tracks>>,
    /// What it said when it was last looked at.
    moment: Moment,
    /// The progress that is in the style.
    shown: Option<f64>,
    /// `finish` was reported.
    finished: bool,
    /// A script has it.
    watched: bool,
    replace: ReplaceState,
}

impl Animation {
    fn time(&self, now: f64) -> Option<f64> {
        if self.hold.is_some() {
            return self.hold;
        }
        let start = self.start?;
        let now = match () {
            _ if self.waits => start,
            _ if now < self.since => self.since,
            _ => now,
        };
        let time = exact((now - start) * self.rate);
        Some(match () {
            _ if self.rate > 0.0 => time.min(self.timing.end_time()),
            _ if self.rate < 0.0 => time.max(0.0),
            _ => time,
        })
    }

    fn state(&self, now: f64) -> PlayState {
        let Some(time) = self.time(now) else {
            return PlayState::Idle;
        };
        let end = self.timing.end_time();
        match () {
            _ if self.start.is_none() && (!self.is_driven() || self.is_paused_by_style()) => {
                PlayState::Paused
            }
            _ if self.rate > 0.0 && time >= end => PlayState::Finished,
            _ if self.rate < 0.0 && time <= 0.0 => PlayState::Finished,
            _ => PlayState::Running,
        }
    }

    fn at(&self, now: f64) -> Moment {
        match self.time(now) {
            Some(t) => self.timing.at(t, self.rate),
            None => Moment::IDLE,
        }
    }

    /// When its time will be, or was, `time`.
    fn when(&self, time: f64, now: f64) -> f64 {
        match self.start {
            Some(s) if self.rate != 0.0 && time.is_finite() => s + time / self.rate,
            _ => now,
        }
    }

    /// Whether it does something now or later.
    fn matters(&self, now: f64) -> bool {
        self.moment.progress.is_some()
            || self.moment.phase != AnimationPhase::Idle && self.state(now) != PlayState::Finished
    }

    fn name(&self) -> Rc<str> {
        match &self.kind {
            Kind::Css { name, .. } => name.clone(),
            Kind::Transition { prop, .. } => match prop {
                Prop::Long(id) => id.name().into(),
                Prop::Custom(name) => shown_name(name),
            },
            Kind::Script => "".into(),
        }
    }

    /// The time of the next change, if it is seen or not.
    fn next(&self, now: f64, seen: bool, iterations: bool) -> Option<f64> {
        if self.state(now) != PlayState::Running || self.rate == 0.0 || self.is_driven() {
            return None;
        }
        let time = self.time(now)?;
        let m = self.timing.at(time, self.rate);
        let (from, to) = self.timing.bounds();
        let up = self.rate > 0.0;
        let end = self.timing.end_time();
        // Where the phase ends.
        let bound = match m.phase {
            AnimationPhase::Before if up => from,
            AnimationPhase::Active => [from, to][up as usize],
            AnimationPhase::After if !up => to,
            _ => [0.0, end][up as usize],
        };
        let mut next = self.when(bound, now);
        if !bound.is_finite() {
            next = f64::INFINITY;
        }
        if m.phase == AnimationPhase::Active && self.timing.duration > 0.0 {
            let per = self.timing.duration / self.rate.abs();
            if iterations && matches!(self.kind, Kind::Css { .. }) || seen {
                let rising = m.forward == up;
                let left = if rising { 1.0 - m.linear } else { m.linear };
                next = next.min(now + left * per);
            }
            if seen {
                next = next.min(now + self.still_for(&m, up) * per);
            }
        }
        // A bit later, so that it has really happened by then.
        next.is_finite().then_some(match next > now {
            true => next + 1e-3,
            false => now,
        })
    }

    /// How much progress there is until something moves.
    fn still_for(&self, m: &Moment, up: bool) -> f64 {
        if self.timing.easing != Easing::Linear {
            return 0.0;
        }
        let rising = m.forward == up;
        let p = m.linear;
        let mut least = 1.0f64;
        for t in self.tracks.iter().flat_map(|t| t.iter()) {
            let (a, b) = t.segment(p);
            let (from, to) = (&t.frames[a], &t.frames[b]);
            let edge = if rising { to.at } else { from.at };
            let still = from.value.is_some()
                && from.value == to.value
                && (from.composite, to.composite) == (Composite::Replace, Composite::Replace);
            let size = to.at - from.at;
            let next = match () {
                _ if still || size <= 0.0 => edge,
                _ => match from.easing.next_step((p - from.at) / size, rising) {
                    Some(step) => {
                        let next = from.at + step * size;
                        if rising {
                            next.min(to.at)
                        } else {
                            next.max(from.at)
                        }
                    }
                    None => return 0.0,
                },
            };
            least = least.min((next - p).abs());
        }
        least
    }

    fn affects(&self, prop: &Prop) -> bool {
        self.tracks
            .iter()
            .flat_map(|t| t.iter())
            .any(|t| t.prop == *prop)
    }
}

/// How to put values together on an element.
struct Mixer<'a> {
    current: Rgba,
    registry: Option<&'a Registry>,
    em: f32,
    /// See [`Blend::keywords`].
    keywords: bool,
}

impl Mixer<'_> {
    fn blend(&self, op: Op, a: &Val, b: &Val, oklab: bool, name: Option<&str>) -> Option<Val> {
        match (a, b) {
            (Val::Long(a), Val::Long(b)) => {
                let by = Blend {
                    op,
                    current: self.current,
                    oklab,
                    keywords: self.keywords,
                };
                by.value(a, b).map(Val::Long)
            }
            (Val::Custom(Some(a)), Val::Custom(Some(b))) => {
                let rule = self.registry?.get(name?)?;
                let (x, y) = (attr::plain(a), attr::plain(b));
                let text = crate::typed::combine(&rule.syntax, x, y, op, self.current, self.em)?;
                Some(Val::Custom(Some(
                    match attr::is_marked(a) || attr::is_marked(b) {
                        true => attr::seal(&attr::mark(&text)).into(),
                        false => text.into(),
                    },
                )))
            }
            _ => None,
        }
    }

    /// Between two values, also of those that have nothing in between.
    fn mix(&self, (a, x): (&Val, &Frame), (b, y): (&Val, &Frame), t: f64, prop: &Prop) -> Val {
        let mixed = match x.word || y.word {
            true => None,
            false => self.blend(Op::Mix(t), a, b, x.modern || y.modern, prop.custom()),
        };
        mixed.unwrap_or_else(|| match (a, b) {
            (Val::Long(a), Val::Long(b)) => Val::Long(flip(a, b, t)),
            _ => {
                let is_marked = |v: &Val| matches!(v, Val::Custom(Some(v)) if attr::is_marked(v));
                match if t < 0.5 { a } else { b } {
                    // That it is this one tells something about the other.
                    Val::Custom(Some(v)) if is_marked(a) != is_marked(b) => {
                        let new = attr::seal(&attr::mark(attr::plain(v)));
                        Val::Custom(Some(new.into()))
                    }
                    v => v.clone(),
                }
            }
        })
    }
}

/// The name of a custom property, or of the one of SVG that it stands for.
fn shown_name(name: &Rc<str>) -> Rc<str> {
    crate::geometry::name(name).map_or_else(|| name.clone(), Rc::from)
}

impl Prop {
    fn custom(&self) -> Option<&str> {
        match self {
            Prop::Custom(name) => Some(name),
            Prop::Long(_) => None,
        }
    }

    fn of(&self, style: &ComputedStyle) -> Val {
        match self {
            Prop::Long(id) => Val::Long(style.value(*id)),
            Prop::Custom(name) => {
                let set = style.custom.as_ref();
                Val::Custom(set.and_then(|c| c.get(name)).cloned())
            }
        }
    }
}

fn is_size(id: P) -> bool {
    matches!(
        id,
        P::Width
            | P::Height
            | P::MinWidth
            | P::MinHeight
            | P::MaxWidth
            | P::MaxHeight
            | P::FlexBasis
    )
}

fn allows_keywords(style: &ComputedStyle) -> bool {
    style.fine().interpolate_size == InterpolateSize::AllowKeywords
}

/// Whether a value counts as a keyword although it is a number.
fn is_word(prop: &Prop, style: &ComputedStyle) -> bool {
    match prop {
        Prop::Long(P::RowGap) => style.rare.row_gap_normal,
        Prop::Long(P::ColumnGap) => style.rare.column_gap_normal,
        _ => false,
    }
}

/// The bits of `flow_sides` that are about `float` or `clear`.
fn side_bits(id: P) -> u8 {
    match id {
        P::Float => 3,
        P::Clear => 12,
        _ => 0,
    }
}

/// For `float` and `clear`: whether it was written as a side of the text.
fn sides_of(prop: &Prop, style: &ComputedStyle) -> u8 {
    match prop {
        Prop::Long(id) => style.rare.flow_sides & side_bits(*id),
        Prop::Custom(_) => 0,
    }
}

/// After a value was set by an animation: the same for it.
fn put_sides(style: &mut ComputedStyle, id: P, sides: u8) {
    let new = style.rare.flow_sides & !side_bits(id) | sides;
    if new != style.rare.flow_sides {
        style.set(&Value::FlowSides(new));
    }
}

fn exact_of(prop: &Prop, style: &ComputedStyle) -> Option<Exact> {
    match prop {
        Prop::Long(id) => color::exact_of(style, *id),
        Prop::Custom(_) => None,
    }
}

fn is_modern(prop: &Prop, style: &ComputedStyle) -> bool {
    let bits = style.rare.modern_colors;
    match prop {
        Prop::Long(id) if bits != 0 => modern_bit(*id).is_some_and(|b| bits & b != 0),
        _ => false,
    }
}

impl Track {
    /// The keyframes around this progress.
    fn segment(&self, p: f64) -> (usize, usize) {
        let n = self.frames.len();
        if n < 2 {
            return (0, 0);
        }
        let after = self.frames.partition_point(|f| f.at <= p);
        let a = match after {
            0 => 0,
            // Beyond the end: the last two that are apart.
            _ if after == n => {
                let last = self.frames[n - 1].at;
                let before = self.frames.partition_point(|f| f.at < last);
                match before {
                    0 => n - 2,
                    // Several at the end stand for a jump there.
                    _ if before < n - 1 => return (n - 1, n - 1),
                    _ => before - 1,
                }
            }
            _ => after - 1,
        };
        (a, a + 1)
    }

    /// Pairs of keyframes that something can be between, for the progress of
    /// the whole, with how far on the way from one to the other it can be.
    fn segments(&self, p: (f64, f64)) -> impl Iterator<Item = (usize, usize, (f64, f64))> + '_ {
        let n = self.frames.len();
        let alone = (n == 1).then_some((0, 0, (0.0, 0.0)));
        let apart = |i: &usize| self.frames[i + 1].at > self.frames[*i].at;
        let last = (0..n.saturating_sub(1)).rev().find(apart);
        let pairs = (0..n.saturating_sub(1)).map(move |i| {
            let (a, b) = (&self.frames[i], &self.frames[i + 1]);
            let size = b.at - a.at;
            if size <= 0.0 {
                return (i, i + 1, (0.0, 1.0));
            }
            // Beyond the ends the first and the last ones go on.
            let from = if i == 0 { a.at.min(p.0) } else { a.at };
            let to = match Some(i) == last {
                true => b.at.max(p.1),
                false => b.at,
            };
            let way = |v: f64| (v - a.at) / size;
            let (low, high) = a.easing.range(way(from), way(to));
            (i, i + 1, (low.min(0.0), high.max(1.0)))
        });
        alone.into_iter().chain(pairs)
    }

    /// Adds what this makes of a transform property, on top of all that can be
    /// below it. `None` if there is no bound, or if it is not worth it.
    fn ways(
        &self,
        p: (f64, f64),
        size: (f32, f32),
        base: &[TransformOp],
        all: &mut Vec<Way>,
    ) -> Option<()> {
        let below = take(all);
        // What a keyframe does not say comes from below, if that is one value.
        let base = Some(base).filter(|_| below.len() == 1);
        fn list<'a>(f: &'a Frame, base: Option<&'a [TransformOp]>) -> Option<&'a [TransformOp]> {
            match &f.value {
                Some(Val::Long(v)) => steps(v),
                Some(_) => None,
                None => base,
            }
        }
        let op = |f: &Frame| match f.value {
            Some(_) => f.composite,
            None => Composite::Replace,
        };
        let mut own: Vec<Way> = Vec::new();
        for (a, b, at) in self.segments(p) {
            let (x, y) = (&self.frames[a], &self.frames[b]);
            if [x, y].iter().any(|f| op(f) == Composite::Accumulate) {
                return None;
            }
            match (list(x, base), list(y, base)) {
                (Some(from), Some(to)) if op(x) == op(y) => {
                    let mut now = vec![Way::at(from, size)?, Way::at(to, size)?];
                    now.extend(Way::mix(from, to, at, size)?);
                    match op(x) {
                        Composite::Replace => own.append(&mut now),
                        // The part below is the same on both sides.
                        _ => {
                            for b in &below {
                                own.extend(now.iter().map(|n| b.then(n)));
                            }
                        }
                    }
                }
                _ => return None,
            }
            if own.len() + below.len() > MAX_WAYS {
                return None;
            }
        }
        all.extend(below);
        all.append(&mut own);
        Some(())
    }

    /// Whether nothing below is to be seen at this progress.
    fn covers(&self, p: f64) -> bool {
        let (a, b) = self.segment(p);
        let whole = |f: &Frame| f.value.is_some() && f.composite == Composite::Replace;
        whole(&self.frames[a]) && whole(&self.frames[b])
    }

    /// How far it is from one of two keyframes to the other. `None` if it is
    /// only the first.
    fn way(&self, p: f64, (a, b): (usize, usize)) -> Option<f64> {
        let (x, y) = (&self.frames[a], &self.frames[b]);
        if a == b || p < 0.0 && x.at == 0.0 && y.at == 0.0 {
            return None;
        }
        let size = y.at - x.at;
        Some(match size > 0.0 {
            true => x.easing.at((p - x.at) / size, false),
            false => 1.0,
        })
    }

    /// The colour, if it is one that has more than 8 bits. `below` is what is
    /// below, if that is known.
    fn exact(&self, p: f64, below: Option<Exact>, by: &Mixer) -> Option<Exact> {
        let (a, b) = self.segment(p);
        let of = |f: &Frame| match (&f.value, f.composite, &f.exact) {
            (None, ..) => below,
            (_, Composite::Replace, Some(e)) => Some(**e),
            (Some(Val::Long(v)), Composite::Replace, None) => color::plain_of(v, by.current),
            _ => None,
        };
        let is = |f: &Frame| f.modern || f.value.is_none() && below.is_some_and(|b| !b.is_legacy());
        let (x, y) = (&self.frames[a], &self.frames[b]);
        match self.way(p, (a, b)) {
            None => of(x).filter(|c| !c.is_legacy()),
            Some(_) if !is(x) && !is(y) => None,
            Some(t) => Some(color::between(of(x)?, of(y)?, t)),
        }
    }

    /// What `iterationComposite: 'accumulate'` makes of a value after so
    /// many iterations: the last keyframe is added for each of them.
    fn accumulated(&self, mut value: Val, iterations: f64, by: &Mixer) -> Val {
        let Some(last) = self.frames.last() else {
            return value;
        };
        let Some(end) = &last.value else {
            return value;
        };
        // What the page sets is bounded; endless ones stop growing here.
        for _ in 0..iterations.clamp(0.0, 256.0) as u32 {
            match by.blend(Op::Accumulate, end, &value, last.modern, self.prop.custom()) {
                Some(next) => value = next,
                None => break,
            }
        }
        value
    }

    fn sample(&self, p: f64, below: &Val, by: &Mixer) -> Val {
        let (a, b) = self.segment(p);
        let on_top = |f: &Frame| -> Val {
            let Some(own) = &f.value else {
                return below.clone();
            };
            let op = match f.composite {
                Composite::Replace => return own.clone(),
                Composite::Add => Op::Add,
                Composite::Accumulate => Op::Accumulate,
            };
            by.blend(op, below, own, f.modern, self.prop.custom())
                .unwrap_or_else(|| own.clone())
        };
        let (x, y) = (&self.frames[a], &self.frames[b]);
        let t = self.way(p, (a, b));
        let padded = match self.prop {
            Prop::Long(id) => is_padded(id),
            Prop::Custom(_) => true,
        };
        // One that is a keyword becomes a `calc-size()` there, too.
        let whole = padded || by.keywords && matches!(self.prop, Prop::Long(id) if is_size(id));
        let Some(t) = t else {
            let own = on_top(x);
            // Sums may be out of range.
            return match padded && x.composite == Composite::Accumulate {
                true => by.mix((&own, x), (&own, x), 1.0, &self.prop),
                false => own,
            };
        };
        match t {
            0.0 if !whole => on_top(x),
            1.0 if !whole => on_top(y),
            t => by.mix((&on_top(x), x), (&on_top(y), y), t, &self.prop),
        }
    }
}

/// What a change of the animated properties of an element means.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Cost {
    Compositor,
    Paint,
    Layout,
    /// Others depend on the values.
    Restyle,
}

/// The functions of a transform property that stays in the plane. How far
/// others reach on their way is not worked out.
fn steps(value: &Value) -> Option<&[TransformOp]> {
    match value {
        Value::Transform(v) | Value::Translate(v) | Value::Rotate(v) | Value::Scale(v) => {
            v.space().is_empty().then_some(v)
        }
        _ => None,
    }
}

fn is_transform(id: P) -> bool {
    matches!(id, P::Transform | P::Translate | P::Rotate | P::Scale)
}

/// An animated property with those that animate it, lowest first: positions
/// in the target's list, and of the track.
#[derive(Debug)]
struct Stack {
    prop: Prop,
    by: Vec<(u32, u32)>,
}

/// An element with animations.
#[derive(Debug)]
struct Target {
    key: Key,
    /// In composite order.
    animations: Vec<u32>,
    /// The style without them.
    base: u32,
    /// The style with them, if there is a difference to be expected.
    slot: u32,
    stacks: Vec<Stack>,
    cost: Cost,
    /// All of the inherited ones are for text; fine without children.
    inherits: bool,
    /// What the keyframes were computed for.
    made_for: Option<(ResultKey, u64)>,
    /// What the element was when it was styled, to notice some of those that
    /// are others now.
    tag: Option<Atom>,
}

impl Target {
    fn new(key: Key) -> Target {
        Target {
            key,
            animations: Vec::new(),
            base: NONE,
            slot: NONE,
            stacks: Vec::new(),
            cost: Cost::Restyle,
            inherits: false,
            made_for: None,
            tag: None,
        }
    }
}

/// Keyframes with the values that they have for some style: many elements and
/// many animations of one share them. Nothing here keeps them: with the last
/// animation that has them, their part of the budget is given back.
#[derive(Default)]
struct Made {
    epoch: u64,
    all: FastMap<(usize, ResultKey), Vec<MadeOf>>,
    /// Size of `all` at which to look for those that nobody has any more.
    sweep_at: usize,
    /// By rule: some that were made, for elements that differ in what does
    /// not matter to them.
    alike: FastMap<usize, (Rc<Keyframes>, Vec<Weak<Tracks>>)>,
    /// Rules that there was no room for, with what others took then.
    refused: FastMap<usize, (Rc<Keyframes>, usize)>,
}

type MadeOf = (Rc<Keyframes>, Easing, Composite, Weak<Tracks>);

impl Made {
    fn get(&self, a: &Animation, key: ResultKey, epoch: u64) -> Option<Rc<Tracks>> {
        let rule = a.rule.as_ref().filter(|_| self.epoch == epoch)?;
        let place = (Rc::as_ptr(rule) as usize, key);
        let mut all = self.all.get(&place)?.iter();
        all.find_map(|m| match m.1 == a.easing && m.2 == a.composite {
            true => m.3.upgrade(),
            false => None,
        })
    }

    /// Whether there was no room for the keyframes of another element, and
    /// there is not more by now; with what others took then.
    fn is_refused(&self, a: &Animation, epoch: u64, budget: &Budget) -> Option<usize> {
        let rule = a.rule.as_ref().filter(|_| self.epoch == epoch)?;
        let (_, others) = self.refused.get(&(Rc::as_ptr(rule) as usize))?;
        (!budget.has_room_since(*others)).then_some(*others)
    }

    /// Forgets what nobody has any more, now and then.
    fn sweep(&mut self) {
        if self.all.len() < self.sweep_at.max(64) {
            return;
        }
        self.all.retain(|_, list| {
            list.retain(|m| m.3.strong_count() > 0);
            !list.is_empty()
        });
        let is_used = |all: &Vec<Weak<Tracks>>| all.iter().any(|t| t.strong_count() > 0);
        self.alike.retain(|_, (_, all)| is_used(all));
        self.sweep_at = 2 * self.all.len();
    }

    /// Notes new ones; gives equal ones that are there already.
    fn add(&mut self, a: &Animation, key: ResultKey, epoch: u64, tracks: Tracks) -> Rc<Tracks> {
        if self.epoch != epoch {
            self.epoch = epoch;
            self.all.clear();
            self.sweep_at = 0;
            self.refused.clear();
            self.alike
                .retain(|_, (_, all)| all.iter().any(|t| t.strong_count() > 0));
        }
        // Those of scripts have keyframes of their own.
        let (Some(rule), Kind::Css { .. }) = (&a.rule, &a.kind) else {
            return Rc::new(tracks);
        };
        let place = Rc::as_ptr(rule) as usize;
        if let Some(others) = tracks.refused {
            self.refused.insert(place, (rule.clone(), others));
            return Rc::new(tracks);
        }
        self.refused.remove(&place);
        self.sweep();
        let (_, alike) = self
            .alike
            .entry(place)
            .or_insert_with(|| (rule.clone(), Vec::new()));
        let same = alike.iter().filter_map(Weak::upgrade);
        let same = same.into_iter().find(|t| t.list == tracks.list);
        let tracks = same.unwrap_or_else(|| {
            let new = Rc::new(tracks);
            alike.retain(|t| t.strong_count() > 0);
            if alike.len() >= MAX_ALIKE {
                alike.remove(0);
            }
            alike.push(Rc::downgrade(&new));
            new
        });
        let own = (
            rule.clone(),
            a.easing.clone(),
            a.composite,
            Rc::downgrade(&tracks),
        );
        let list = self.all.entry((place, key)).or_default();
        list.retain(|m| m.3.strong_count() > 0);
        list.push(own);
        tracks
    }
}

/// The animations of a document.
#[derive(Default)]
pub(crate) struct Animations {
    targets: FastMap<Key, Target>,
    all: Vec<Option<Animation>>,
    free: Vec<u32>,
    count: usize,
    serial: u64,
    events: Vec<AnimationEvent>,
    /// Have to be styled again.
    dirty: HashSet<Key>,
    /// Those with keyframes that there was no room for, and what others took
    /// then. It is less each time that one is tried again in vain, so that
    /// this comes to an end.
    crowded: FastMap<Key, usize>,
    /// The styles under animations and what they would be if nothing moved.
    rest: FastMap<u32, u32>,
    /// The own styles of animated elements; with whether another style was
    /// computed from it.
    owned: FastMap<u32, bool>,
    made: Made,
    budget: Rc<Budget>,
    /// Look again whether they have animations that are hidden.
    recheck: Vec<Key>,
    /// Where something ended between frames; replacing waits for the next one.
    deferred: Vec<Key>,
    iteration_events: bool,
    /// Some wait for the next frame.
    waiting: bool,
    /// There may be some that go along with something else than the clock.
    driven: bool,
    /// Some of those have to be brought to their place, whatever is scrolled.
    relined: bool,
}

/// The styles before a full run.
pub(crate) struct Before {
    pub map: Rc<StyleMap>,
    rest: FastMap<u32, u32>,
}

/// What is known about the time before of an element that is styled.
#[derive(Clone, Copy)]
pub(crate) struct Was {
    /// Numbers of the styles in [`Styler::before`], or else the styler.
    pub styles: Styled,
    /// Whether something around it had `display: none`, and has it now.
    pub hidden: (bool, bool),
}

impl Was {
    pub const NOTHING: Was = Was {
        styles: Styled {
            element: NONE,
            pseudo: [NONE; PSEUDOS],
        },
        hidden: (false, false),
    };
}

impl Animations {
    fn get(&self, id: AnimationId) -> Result<&Animation, AnimationError> {
        let found = self.all.get(id.index as usize).and_then(Option::as_ref);
        found.filter(|a| a.id == id).ok_or(AnimationError::Gone)
    }

    fn get_mut(&mut self, id: AnimationId) -> Result<&mut Animation, AnimationError> {
        let found = self.all.get_mut(id.index as usize);
        let found = found.and_then(Option::as_mut).filter(|a| a.id == id);
        found.ok_or(AnimationError::Gone)
    }

    fn at(&self, i: u32) -> Option<&Animation> {
        self.all.get(i as usize)?.as_ref()
    }

    /// Adds an animation to its target.
    fn add(&mut self, make: impl FnOnce(AnimationId) -> Animation) -> Option<AnimationId> {
        if self.count >= MAX_ANIMATIONS {
            return None;
        }
        self.serial += 1;
        let index = self.free.pop().unwrap_or(self.all.len() as u32);
        let id = AnimationId {
            serial: self.serial,
            index,
        };
        let new = make(id);
        let key = new.key;
        if index as usize == self.all.len() {
            self.all.push(None);
        }
        let target = self.targets.entry(key).or_insert_with(|| Target::new(key));
        if target.animations.len() >= MAX_PER_ELEMENT {
            self.free.push(index);
            return None;
        }
        self.all[index as usize] = Some(new);
        self.count += 1;
        self.attach(index);
        Some(id)
    }

    /// Puts an animation at its place in the order of its element.
    fn attach(&mut self, index: u32) {
        let of = |i: &u32| self.all.get(*i as usize).and_then(Option::as_ref);
        let Some(new) = of(&index) else { return };
        // It may be gone if nothing else moves there.
        let target = self.targets.entry(new.key);
        let target = target.or_insert_with(|| Target::new(new.key));
        let before = |i: &u32| of(i).is_none_or(|o| o.order <= new.order);
        let place = target.animations.partition_point(before);
        target.animations.insert(place, index);
        target.stacks.clear();
    }

    /// Takes away what has ended and is hidden by others that ended later
    /// (Web Animations, "replacing animations"), so that pages that start one
    /// after another do not pile them up.
    fn replace_hidden(&mut self, key: Key, now: f64) {
        let Some(t) = self.targets.get_mut(&key) else {
            return;
        };
        let mut above = Places::default();
        let mut gone: Vec<u32> = Vec::new();
        for i in t.animations.iter().rev() {
            let Some(Some(a)) = self.all.get_mut(*i as usize) else {
                continue;
            };
            let over = matches!(a.kind, Kind::Script) && a.finished;
            if !over || a.moment.progress.is_none() {
                continue;
            }
            let Some(tracks) = &a.tracks else {
                // It is new; its values come with the next styles.
                self.recheck.push(key);
                break;
            };
            let hidden = tracks.iter().all(|t| above.get(&t.prop).is_some());
            if hidden && tracks.refused.is_none() && a.replace == ReplaceState::Active {
                a.replace = ReplaceState::Removed;
                gone.push(*i);
                let Some(node) = key.id() else { continue };
                self.events.push(AnimationEvent {
                    kind: AnimationEventKind::Remove,
                    animation: a.id,
                    node,
                    part: key.part(),
                    name: "".into(),
                    elapsed: a.time(now).unwrap_or(0.0),
                    time: now,
                });
            } else {
                for t in tracks.iter() {
                    above.insert(&t.prop, 0);
                }
            }
        }
        if !gone.is_empty() {
            t.animations.retain(|i| !gone.contains(i));
            self.stack(key);
        }
    }

    /// Forgets an animation; its target stays, to be styled again.
    fn remove(&mut self, index: u32) -> Option<Animation> {
        let gone = self.all.get_mut(index as usize)?.take()?;
        self.free.push(index);
        self.count -= 1;
        if let Some(t) = self.targets.get_mut(&gone.key) {
            t.animations.retain(|i| *i != index);
            t.stacks.clear();
        }
        Some(gone)
    }

    /// Gives the keyframes of an animation up before others take their place,
    /// if there might be no room for both and nobody else has them.
    fn make_room(&mut self, index: u32) {
        let used = self.budget.0.get();
        let Some(Some(a)) = self.all.get_mut(index as usize) else {
            return;
        };
        let is_tight = |t: &Rc<Tracks>| {
            Rc::strong_count(t) == 1 && used.saturating_add(t.share.bytes) > MAX_BYTES
        };
        if a.tracks.as_ref().is_some_and(is_tight) {
            a.tracks = None;
        }
    }

    /// Notes whether an element waits for room for keyframes.
    fn note_crowded(&mut self, key: Key, list: &[u32]) {
        let refused = |i: &u32| self.at(*i)?.tracks.as_ref()?.refused;
        // With nothing from others there will never be more.
        match list.iter().filter_map(refused).max().filter(|n| *n > 0) {
            Some(others) => {
                if self.crowded.len() < MAX_CROWDED || self.crowded.contains_key(&key) {
                    self.crowded.insert(key, others);
                }
            }
            None if self.crowded.is_empty() => {}
            None => drop(self.crowded.remove(&key)),
        }
    }

    /// Whether one of those that wait may have room now.
    fn has_room_again(&self) -> bool {
        let mut all = self.crowded.values();
        all.any(|others| self.budget.has_room_since(*others))
    }

    /// Has some of them styled again. They wait again if that fails.
    fn retry_crowded(&mut self) {
        if self.crowded.is_empty() {
            return;
        }
        let all = self.crowded.iter();
        let some = all.filter(|(_, others)| self.budget.has_room_since(**others));
        let some: Vec<Key> = some.map(|(key, _)| *key).take(MAX_RETRIES).collect();
        for key in some {
            self.crowded.remove(&key);
            if self.targets.contains_key(&key) {
                self.dirty.insert(key);
            }
        }
    }

    /// Brings the events of an animation up to date.
    fn advance(&mut self, index: u32, now: f64) {
        let Some(a) = self.all.get_mut(index as usize).and_then(Option::as_mut) else {
            return;
        };
        let (was, is) = (a.moment, a.at(now));
        let done = a.state(now) == PlayState::Finished;
        if was == is && done == a.finished {
            return;
        }
        a.moment = is;
        let Some(node) = a.key.id() else { return };
        let (id, part) = (a.id, a.key.part());
        let (from, to) = a.timing.bounds();
        let active = a.timing.active_duration();
        // `elapsedTime` where the active phase starts and ends.
        let first = (-a.timing.delay).max(0.0).min(active);
        let first_at = a.when(from, now);
        let last_at = a.when(to, now);
        let name = a.name();
        let mut push = |kind, elapsed: f64, time| {
            self.events.push(AnimationEvent {
                kind,
                animation: id,
                node,
                part,
                name: name.clone(),
                elapsed,
                time,
            })
        };
        use AnimationEventKind as E;
        use AnimationPhase::*;
        let (x, y) = (was.phase, is.phase);
        match a.kind {
            Kind::Css { .. } => match (x, y) {
                (Idle | Before, Active) => push(E::AnimationStart, first / 1e3, first_at),
                (Idle | Before, After) => {
                    push(E::AnimationStart, first / 1e3, first_at);
                    push(E::AnimationEnd, active / 1e3, last_at);
                }
                (Active, Before) => push(E::AnimationEnd, first / 1e3, first_at),
                (Active, After) => push(E::AnimationEnd, active / 1e3, last_at),
                (After, Active) => push(E::AnimationStart, active / 1e3, last_at),
                (After, Before) => {
                    push(E::AnimationStart, active / 1e3, last_at);
                    push(E::AnimationEnd, first / 1e3, first_at);
                }
                (Active, Active) if was.iteration != is.iteration && self.iteration_events => {
                    let start = is.iteration.max(was.iteration) - a.timing.iteration_start;
                    let at = start * a.timing.duration;
                    let time = a.when(a.timing.delay + at, now);
                    push(E::AnimationIteration, at / 1e3, time);
                }
                _ => {}
            },
            Kind::Transition { .. } => {
                if x == Idle && y != Idle {
                    push(E::TransitionRun, first / 1e3, a.start.unwrap_or(now));
                }
                match (x, y) {
                    (Idle | Before, Active) => push(E::TransitionStart, first / 1e3, first_at),
                    (Idle | Before, After) => {
                        push(E::TransitionStart, first / 1e3, first_at);
                        push(E::TransitionEnd, active / 1e3, last_at);
                    }
                    (Active, After) => push(E::TransitionEnd, active / 1e3, last_at),
                    (Active, Before) => push(E::TransitionEnd, first / 1e3, first_at),
                    (After, Active) => push(E::TransitionStart, active / 1e3, last_at),
                    (After, Before) => {
                        push(E::TransitionStart, active / 1e3, last_at);
                        push(E::TransitionEnd, first / 1e3, first_at);
                    }
                    _ => {}
                }
            }
            Kind::Script => {}
        }
        if done && !a.finished && (a.watched || matches!(a.kind, Kind::Script)) {
            let end = if a.rate < 0.0 {
                0.0
            } else {
                a.timing.end_time()
            };
            push(E::Finish, end, a.when(end, now));
        }
        a.finished = done;
    }

    /// Reports that an animation ends before its time.
    fn cancelled(&mut self, a: &Animation, now: f64) {
        let Some(node) = a.key.id() else { return };
        use AnimationPhase::*;
        let kind = match a.kind {
            Kind::Css { .. } => AnimationEventKind::AnimationCancel,
            Kind::Transition { .. } => AnimationEventKind::TransitionCancel,
            Kind::Script => AnimationEventKind::Cancel,
        };
        let time = a.time(now);
        let mut push = |kind, elapsed| {
            self.events.push(AnimationEvent {
                kind,
                animation: a.id,
                node,
                part: a.key.part(),
                name: a.name(),
                elapsed,
                time: now,
            })
        };
        let since = time.unwrap_or(0.0) - a.timing.delay;
        let elapsed = since.max(0.0).min(a.timing.active_duration()) / 1e3;
        // Nothing was reported yet of one that was made since the last tick.
        if matches!(a.kind, Kind::Script) {
            if a.moment.phase != Idle {
                push(kind, time.unwrap_or(0.0));
            }
        } else if matches!(a.moment.phase, Before | Active) {
            push(kind, elapsed);
        }
        if a.watched && !matches!(a.kind, Kind::Script) {
            push(AnimationEventKind::Cancel, time.unwrap_or(0.0));
        }
    }

    /// Ends what the style sheets have running on an element.
    fn cancel_css(&mut self, key: Key, now: f64) {
        let Some(t) = self.targets.get(&key) else {
            return;
        };
        for i in t.animations.clone() {
            if self.at(i).is_some_and(|a| !matches!(a.kind, Kind::Script)) {
                self.advance(i, now);
                if let Some(a) = self.remove(i) {
                    self.cancelled(&a, now);
                }
            }
        }
    }

    /// Forgets what is about a node that is gone; its number can be that of
    /// another one by now, so nobody gets to know.
    fn forget(&mut self, node: u32) {
        for part in 0..AnimatedPart::ALL.len() as u8 {
            let key = Key { node, part };
            let Some(t) = self.targets.remove(&key) else {
                continue;
            };
            for i in t.animations {
                self.remove(i);
            }
            self.dirty.remove(&key);
            self.crowded.remove(&key);
        }
    }

    /// Forgets the events that would go to nodes that are gone. What is about
    /// an `Animation` that a script has stays.
    fn forget_events(&mut self, gone: &HashSet<NodeId>) {
        use AnimationEventKind::*;
        let kept = |e: &AnimationEvent| matches!(e.kind, Finish | Cancel | Remove);
        self.events.retain(|e| kept(e) || !gone.contains(&e.node));
    }

    pub fn is_owned(&self, style: u32) -> bool {
        self.owned.contains_key(&style)
    }

    /// The style without anything that moves.
    fn rest_of(&self, style: u32) -> u32 {
        self.rest.get(&style).copied().unwrap_or(style)
    }

    /// Whether a style depends on something that moves.
    pub fn moves(&self, style: u32) -> bool {
        self.rest.contains_key(&style)
    }

    /// A child or pseudo-element gets its style from this one.
    pub fn note_parent(&mut self, style: u32) {
        if let Some(used) = self.owned.get_mut(&style) {
            *used = true;
        }
    }

    /// Everything that has numbers of styles gets others; `place` gives them
    /// and keeps those styles that are asked for.
    pub fn renumber(&mut self, is_kept: impl Fn(u32) -> bool, mut place: impl FnMut(u32) -> u32) {
        for t in self.targets.values_mut() {
            for s in [&mut t.base, &mut t.slot] {
                if *s != NONE {
                    *s = place(*s);
                }
            }
            t.made_for = None;
        }
        let rest = take(&mut self.rest).into_iter();
        let rest = rest.filter(|(k, _)| is_kept(*k));
        let mut rest: Vec<(u32, u32)> = rest.collect();
        rest.sort_unstable();
        self.rest = rest
            .into_iter()
            .map(|(k, v)| (place(k), place(v)))
            .collect();
        let owned = take(&mut self.owned).into_iter();
        let owned = owned.filter(|(k, _)| is_kept(*k));
        self.owned = owned.map(|(k, v)| (place(k), v)).collect();
    }

    /// For a full run: nothing has a style yet.
    fn detach(&mut self) -> FastMap<u32, u32> {
        for t in self.targets.values_mut() {
            (t.base, t.slot, t.made_for) = (NONE, NONE, None);
            t.stacks.clear();
        }
        self.owned = FastMap::default();
        // Numbers of styles mean others from now on.
        self.made = Made::default();
        take(&mut self.rest)
    }

    pub fn bytes(&self) -> usize {
        self.all.capacity() * size_of::<Option<Animation>>()
            + self.targets.capacity() * (size_of::<Target>() + 8)
            + self.budget.0.get()
            + self.crowded.capacity() * 17
            + (self.rest.capacity() + self.owned.capacity()) * 9
    }

    /// Lists for each property who animates it.
    fn stack(&mut self, key: Key) {
        let Some(t) = self.targets.get_mut(&key) else {
            return;
        };
        t.stacks.clear();
        let tracks = |i: &u32| {
            let own = self.all.get(*i as usize).and_then(Option::as_ref);
            own.and_then(|a| a.tracks.as_ref())
        };
        let mut layers = 0;
        let first = t.animations.iter().rposition(|i| {
            layers += tracks(i).map_or(0, |t| t.len());
            layers > MAX_LAYERS
        });
        let first = first.map_or(0, |n| n + 1);
        let mut at = Places::default();
        for (n, i) in t.animations.iter().enumerate().skip(first) {
            let tracks = tracks(i);
            for (k, track) in tracks.into_iter().flat_map(|t| t.iter()).enumerate() {
                let found = at.get(&track.prop);
                let by = (n as u32, k as u32);
                match found {
                    Some(s) => t.stacks[s].by.push(by),
                    None => {
                        at.insert(&track.prop, t.stacks.len());
                        t.stacks.push(Stack {
                            prop: track.prop.clone(),
                            by: vec![by],
                        });
                    }
                }
            }
        }
    }
}

/// Where a property is in some list.
#[derive(Default)]
struct Places {
    long: FastMap<P, usize>,
    custom: HashMap<Rc<str>, usize>,
}

impl Places {
    fn get(&self, prop: &Prop) -> Option<usize> {
        match prop {
            Prop::Long(id) => self.long.get(id).copied(),
            Prop::Custom(name) => self.custom.get(name).copied(),
        }
    }

    fn insert(&mut self, prop: &Prop, place: usize) {
        match prop {
            Prop::Long(id) => self.long.insert(*id, place),
            Prop::Custom(name) => self.custom.insert(name.clone(), place),
        };
    }
}

/// The value of a property with everything that animates it.
fn fold(
    all: &[Option<Animation>],
    list: &[u32],
    stack: &Stack,
    base: &ComputedStyle,
    by: &Mixer,
) -> Val {
    let one = |(n, k): &(u32, u32)| {
        let a = all.get(*list.get(*n as usize)? as usize)?.as_ref()?;
        let iteration = if a.timing.accumulate {
            a.moment.iteration
        } else {
            0.0
        };
        Some((
            a.tracks.as_ref()?.get(*k as usize)?,
            a.moment.progress?,
            iteration,
        ))
    };
    // What is below a whole value does not matter.
    let covers = |by: &(u32, u32)| one(by).is_some_and(|(track, p, _)| track.covers(p));
    let from = stack.by.iter().rposition(covers).unwrap_or(0);
    let mut value: Option<Val> = None;
    for by_one in &stack.by[from..] {
        let Some((track, p, iteration)) = one(by_one) else {
            continue;
        };
        let below = value.unwrap_or_else(|| stack.prop.of(base));
        let own = track.sample(p, &below, by);
        value = Some(track.accumulated(own, iteration, by));
    }
    value.unwrap_or_else(|| stack.prop.of(base))
}

/// What [`sides_of`] is for the value that [`fold`] gives. There is nothing
/// between two sides, so it is always the one of a keyframe or of `base`.
fn fold_sides(all: &[Option<Animation>], list: &[u32], stack: &Stack, base: &ComputedStyle) -> u8 {
    if !matches!(stack.prop, Prop::Long(P::Float | P::Clear)) {
        return 0;
    }
    let own = stack.by.iter().rev().find_map(|(n, k)| {
        let a = all.get(*list.get(*n as usize)? as usize)?.as_ref()?;
        let (track, p) = (a.tracks.as_ref()?.get(*k as usize)?, a.moment.progress?);
        let (x, y) = track.segment(p);
        let frame = match track.way(p, (x, y)) {
            Some(t) if t >= 0.5 => &track.frames[y],
            _ => &track.frames[x],
        };
        frame.value.as_ref().map(|_| frame.sides)
    });
    own.unwrap_or_else(|| sides_of(&stack.prop, base))
}

/// The same for a colour, with what scripts read.
fn fold_color(
    all: &[Option<Animation>],
    list: &[u32],
    stack: &Stack,
    base: &ComputedStyle,
    by: &Mixer,
) -> (Val, Option<Exact>) {
    let value = fold(all, list, stack, base, by);
    let Val::Long(v) = &value else {
        return (value, None);
    };
    let exact = || {
        if !color::is_color(v) {
            return None;
        }
        let (n, k) = stack.by.last()?;
        let a = all.get(*list.get(*n as usize)? as usize)?.as_ref()?;
        let (tracks, p) = (a.tracks.as_ref()?, a.moment.progress?);
        // Of several on top of each other only the last one is looked at.
        let below = match stack.by.len() {
            1 => exact_of(&stack.prop, base)
                .or_else(|| color::plain_of(&base.value(v.id()), by.current)),
            _ => None,
        };
        tracks.get(*k as usize)?.exact(p, below, by)
    };
    match exact() {
        Some(e) => (Val::Long(color::with_color(v.clone(), e.rgba())), Some(e)),
        None => (value, None),
    }
}

/// Lines have whole device pixels.
fn snapped(value: Value, pixel_ratio: f32) -> Value {
    match value {
        Value::BorderTopWidth(v) => Value::BorderTopWidth(whole_pixels(v, pixel_ratio)),
        Value::BorderRightWidth(v) => Value::BorderRightWidth(whole_pixels(v, pixel_ratio)),
        Value::BorderBottomWidth(v) => Value::BorderBottomWidth(whole_pixels(v, pixel_ratio)),
        Value::BorderLeftWidth(v) => Value::BorderLeftWidth(whole_pixels(v, pixel_ratio)),
        Value::OutlineWidth(v) => Value::OutlineWidth(whole_pixels(v, pixel_ratio)),
        Value::ColumnRuleWidth(v) => Value::ColumnRuleWidth(whole_pixels(v, pixel_ratio)),
        v => v,
    }
}

fn pixel_ratio(cx: &StyleContext) -> f32 {
    match cx.device_pixel_ratio {
        r if r.is_finite() && r > 0.0 => r,
        _ => 1.0,
    }
}

/// Whether there are units of it, so that others are computed with it.
fn is_for_units(id: P) -> bool {
    matches!(id, P::FontSize | P::LineHeight)
}

/// A difference of two times on the clock without what only comes from how
/// large those are: whole nanoseconds.
fn exact(ms: f64) -> f64 {
    match ms.abs() < 1e9 {
        true => (ms * 1e6).round() / 1e6 + 0.0,
        false => ms,
    }
}

/// What it costs when a property moves.
fn cost_of(id: P, base: &ComputedStyle) -> Cost {
    match id {
        P::Color if base.rare.uses_current => Cost::Restyle,
        P::Opacity => Cost::Compositor,
        id if is_transform(id) => Cost::Compositor,
        // These have a say in other values, or in the children's.
        P::FontSize
        | P::LineHeight
        | P::FontFamily
        | P::Display
        | P::Position
        | P::Float
        | P::Clear
        | P::VerticalAlign
        | P::BaselineShift
        | P::OverflowX
        | P::OverflowY
        | P::WhiteSpace
        | P::TextWrapMode => Cost::Restyle,
        P::Filter | P::BackdropFilter => Cost::Paint,
        P::BorderTopStyle | P::BorderRightStyle | P::BorderBottomStyle | P::BorderLeftStyle => {
            match base.text.border_collapse {
                BorderCollapse::Collapse => Cost::Layout,
                _ => Cost::Paint,
            }
        }
        P::Visibility => Cost::Layout,
        id => match crate::restyle::damage_of(id, base, base) {
            Damage::Relayout => Cost::Layout,
            _ => Cost::Paint,
        },
    }
}

// ----- while styling -----

impl Styler {
    /// Takes the animations of the map before; they go on in this run.
    pub fn go_on(&mut self, map: &Rc<StyleMap>, mut animations: Box<Animations>) {
        self.before = Some(Box::new(Before {
            map: map.clone(),
            rest: animations.detach(),
        }));
        self.animations = Some(animations);
    }

    /// The style before of an element: as it was, and as if nothing had moved.
    fn before(&self, all: &Animations, style: u32) -> Option<[Rc<ComputedStyle>; 2]> {
        let (styles, rest) = match &self.before {
            Some(b) => (&b.map.styles, &b.rest),
            None => (&self.styles, &all.rest),
        };
        let own = styles.get(style as usize)?;
        let rest = rest.get(&style).copied().unwrap_or(style);
        Some([own.clone(), styles.get(rest as usize)?.clone()])
    }

    /// Whether something may be animated here.
    #[inline]
    pub fn may_move(&self, id: NodeId, part: usize, parent: u32, base: u32) -> bool {
        self.styles[base as usize].rare.motion.is_some()
            || self.animations.as_ref().is_some_and(|a| {
                !a.rest.is_empty() && (a.moves(parent) || a.moves(base))
                    || a.targets.contains_key(&Key::of(id, part))
            })
    }

    /// The style of an element or pseudo-element with everything that moves
    /// on it. `base` is the one from the rules, made from `key`.
    #[allow(clippy::too_many_arguments)]
    pub fn animated(
        &mut self,
        doc: &Document,
        id: NodeId,
        part: usize,
        key: ResultKey,
        base: u32,
        size: Option<(f32, f32)>,
        was: Was,
        lists: &Lists,
    ) -> u32 {
        let Some(now) = self.clock else { return base };
        let mut all = self.animations.take().unwrap_or_default();
        let place = Key::of(id, part);
        let parent = key[0];

        // As if nothing moved around it.
        let mut rest = base;
        let quiet = if parent == NONE {
            NONE
        } else {
            all.rest_of(parent)
        };
        if quiet != parent {
            let mut own = key;
            own[0] = quiet;
            rest = self.style(own, lists).0;
            if let Some(size) = size {
                rest = self.enter(id, false, rest, size);
            }
        }

        let old = match part {
            0 => was.styles.element,
            _ => was.styles.pseudo[part - 1],
        };
        let old = Some(old).filter(|o| *o != NONE && !was.hidden.0);
        let new = self.styles[rest as usize].clone();
        if was.hidden.1 {
            all.cancel_css(place, now);
        } else {
            let list = &lists.lists[self.list_of(key)];
            self.transitions(&mut all, place, old, &new, quiet, key, list, now);
            let shown = new.layout.display != Display::None
                || all.targets.get(&place).is_some_and(|t| {
                    let mut list = t.animations.iter().filter_map(|i| all.at(*i));
                    list.any(|a| {
                        matches!(a.kind, Kind::Transition { .. })
                            && a.affects(&Prop::Long(P::Display))
                    })
                });
            match shown {
                true => self.css_animations(&mut all, place, new.motion(), now),
                false => all.cancel_css(place, now),
            }
        }

        let target = all.targets.get_mut(&place);
        let mut out = base;
        let target = target.map(|t| {
            t.tag = doc.tag(id);
            &*t
        });
        match target {
            Some(t) if !t.animations.is_empty() => {
                let own = t.animations.clone();
                let rules = own.iter().filter_map(|i| all.at(*i)?.rule.as_ref());
                let mut key = key;
                let frames = rules.flat_map(|r| r.frames.iter().map(|f| &f.block));
                let asks = frames.fold((false, false), |a, b| (a.0 | b.attr, a.1 | b.siblings));
                self.note_siblings(asks.1);
                if asks.0 || asks.1 {
                    key[3] = self.ask_attributes(doc, id, key[3], None);
                }
                out = self.compose(&mut all, place, base, key, lists, now);
            }
            Some(_) => {
                all.targets.remove(&place);
                all.crowded.remove(&place);
            }
            None => {}
        }
        all.dirty.remove(&place);
        match rest == out {
            true => drop(all.rest.remove(&out)),
            false => drop(all.rest.insert(out, rest)),
        }
        self.animations = Some(all);
        out
    }

    /// Starts, turns around and ends the transitions of an element. `quiet`
    /// is the parent's style if nothing moves there.
    #[allow(clippy::too_many_arguments)]
    fn transitions(
        &mut self,
        all: &mut Animations,
        place: Key,
        old: Option<u32>,
        new: &Rc<ComputedStyle>,
        quiet: u32,
        key: ResultKey,
        list: &[u32],
        now: f64,
    ) {
        let m = new.motion();
        let timed = |l: &List<Time>| l.iter().any(|t| t.0 > 0.0);
        let any = timed(&m.transition_duration) || timed(&m.transition_delay);
        let mut running: Vec<u32> = Vec::new();
        if let Some(t) = all.targets.get(&place) {
            let is = |i: &&u32| {
                let a = all.at(**i);
                a.is_some_and(|a| matches!(a.kind, Kind::Transition { .. }))
            };
            running.extend(t.animations.iter().filter(is));
        }
        if !any && running.is_empty() {
            return;
        }
        let before = old.and_then(|o| self.before(all, o));
        // What was not there starts from `@starting-style`.
        let before = before.filter(|b| b[0].layout.display != Display::None);
        let before = match before {
            Some(b) => b,
            None => {
                if !any || !self.has_starting {
                    for i in running {
                        self.stop(all, i, now);
                    }
                    return;
                }
                let mut own = key;
                own[0] = quiet;
                if !self.compute(own, list, With::Nothing).starting {
                    return;
                }
                let start = Rc::new(self.compute(own, list, With::Starting).style);
                [start.clone(), start]
            }
        };
        let [live, rest] = before;
        if running.is_empty() && Rc::ptr_eq(&rest, new) {
            return;
        }

        let flow = Flow {
            mode: new.text.writing_mode,
            direction: new.text.direction,
        };
        let mut differ: Vec<Prop> = Vec::new();
        for &i in &running {
            if let Some(Kind::Transition { prop, to, .. }) = all.at(i).map(|a| &a.kind) {
                let covered = self.wanted(m, prop, flow).is_some();
                if !covered || *to != prop.of(new) {
                    differ.push(prop.clone());
                }
            }
        }
        rest.for_each_difference(new, |id| {
            let mut add = |id| {
                let prop = Prop::Long(id);
                if !is_fixed(id) && !differ.contains(&prop) {
                    differ.push(prop);
                }
            };
            if matches!(id, P::BackgroundPosition | P::MaskPosition)
                && self.wanted(m, &Prop::Long(id), flow).is_none()
            {
                // A transition can also be for one of its parts.
                let parts = if id == P::MaskPosition {
                    [P::MaskPositionX, P::MaskPositionY]
                } else {
                    [P::BackgroundPositionX, P::BackgroundPositionY]
                };
                let is = |id: &P| rest.value(*id) != new.value(*id);
                parts.into_iter().filter(is).for_each(add);
            } else if id == P::VerticalAlign {
                // It is made of others; as of now, of this one.
                let shift = |s: &ComputedStyle| s.layout.vertical_align.shift();
                match shift(&rest) == shift(new) {
                    true => add(id),
                    false => add(P::BaselineShift),
                }
            } else {
                add(id);
            }
        });
        if !rest.same_custom_properties(new) {
            // Those of SVG are among the registered ones.
            let named = m.transition_property.iter().filter_map(|p| match p {
                TransitionProperty::Named(n) if n.starts_with("--") => Some(n.clone()),
                _ => None,
            });
            let names: HashSet<Rc<str>> = named
                .chain(self.registry.names().cloned())
                .take(MAX_CUSTOM)
                .collect();
            let mut names: Vec<Rc<str>> = names.into_iter().collect();
            names.sort_unstable();
            for name in names {
                let prop = Prop::Custom(name);
                if prop.of(&rest) != prop.of(new) && !differ.contains(&prop) {
                    differ.push(prop);
                }
            }
        }
        if differ.is_empty() {
            return;
        }
        // What animations set now is theirs. The values of new ones from
        // scripts are not computed yet.
        let mut theirs: Vec<Rc<Tracks>> = Vec::new();
        for i in all.targets.get(&place).iter().flat_map(|t| &t.animations) {
            let Some(a) = all.at(*i) else { continue };
            let sets = match a.kind {
                Kind::Transition { .. } => false,
                Kind::Css { .. } => true,
                Kind::Script => a.replace != ReplaceState::Removed && a.at(now).progress.is_some(),
            };
            match &a.tracks {
                _ if !sets => {}
                Some(t) => theirs.push(t.clone()),
                None => theirs.push(Rc::new(self.tracks(a, key, list, &all.budget))),
            }
        }
        let serial = all.serial;
        for (n, prop) in differ.into_iter().enumerate() {
            let is = |i: &&u32| {
                let a = all.at(**i);
                a.is_some_and(|a| matches!(&a.kind, Kind::Transition { prop: p, .. } if *p == prop))
            };
            let run = running.iter().find(is).copied();
            let end = prop.of(new);
            let wanted = self.wanted(m, &prop, flow);
            if let (Some(run), Some(_)) = (run, &wanted) {
                if let Some(Kind::Transition { to, .. }) = all.at(run).map(|a| &a.kind) {
                    if *to == end {
                        continue;
                    }
                }
            }
            let stop = |all: &mut Animations| {
                if let Some(run) = run {
                    self.stop(all, run, now);
                }
            };
            let Some((duration, delay, easing, behavior)) = wanted else {
                stop(all);
                continue;
            };
            let by = self.mixer(new);
            // Where it is now.
            let current = run.and_then(|r| {
                let a = all.at(r)?;
                let track = a.tracks.as_ref()?.first()?;
                let p = a.at(now).progress?;
                let exact = track.exact(p, None, &by);
                let value = match (track.sample(p, &end, &by), exact) {
                    (Val::Long(v), Some(e)) => Val::Long(color::with_color(v, e.rgba())),
                    (v, _) => v,
                };
                Some((value, exact))
            });
            let (start, exact) =
                current.unwrap_or_else(|| (prop.of(&live), exact_of(&prop, &live)));
            let exacts = [exact, exact_of(&prop, new)].map(|e| e.map(Box::new));
            let word = is_word(&prop, &live) || is_word(&prop, new);
            let modern = exact.is_some() || is_modern(&prop, &live) || is_modern(&prop, new);
            let smooth = !word
                && by
                    .blend(Op::Mix(0.5), &start, &end, modern, prop.custom())
                    .is_some();
            let allowed = smooth || behavior == TransitionBehavior::AllowDiscrete;
            // The rules of animations hold above those of transitions.
            let whole = match prop {
                Prop::Long(id) => Prop::Long(id.whole().unwrap_or(id)),
                Prop::Custom(_) => prop.clone(),
            };
            let taken = theirs
                .iter()
                .any(|t| t.iter().any(|t| t.prop == prop || t.prop == whole));
            if start == end || !allowed || taken || duration.max(0.0) + delay <= 0.0 {
                stop(all);
                continue;
            }
            // Turning around takes as long as it took to get here.
            let (mut duration, mut delay) = (duration, delay);
            let (mut back, mut factor) = (start.clone(), 1.0);
            if let Some(a) = run.and_then(|r| all.at(r)) {
                if let Kind::Transition {
                    back: first,
                    to,
                    factor: before,
                    ..
                } = &a.kind
                {
                    if *first == end {
                        let m = a.at(now);
                        let p = m.progress.unwrap_or(0.0);
                        let eased = match a.tracks.as_ref().and_then(|t| t.first()) {
                            Some(t) => t.frames[0].easing.at(p, false),
                            None => p,
                        };
                        factor = (eased * before + 1.0 - before).abs().clamp(0.0, 1.0);
                        duration *= factor;
                        delay *= if delay < 0.0 { factor } else { 1.0 };
                        back = to.clone();
                    }
                }
            }
            stop(all);
            let [from, to] = exacts;
            let sides = [sides_of(&prop, &live), sides_of(&prop, new)];
            let frame = |at, value, exact, sides| Frame {
                at,
                easing: easing.clone(),
                composite: Composite::Replace,
                value: Some(value),
                modern,
                exact,
                word,
                sides,
            };
            all.waiting |= self.between_frames;
            let track = Track {
                prop: prop.clone(),
                frames: vec![
                    frame(0.0, start, from, sides[0]),
                    frame(1.0, end.clone(), to, sides[1]),
                ],
                skipped: List::EMPTY,
            };
            let mut share = Share::new(&all.budget);
            share.add(size_of::<Track>() + track.frames.iter().map(Frame::bytes).sum::<usize>());
            let tracks = Tracks {
                list: vec![track],
                refused: None,
                share,
            };
            all.add(|id| Animation {
                id,
                key: place,
                kind: Kind::Transition {
                    prop,
                    to: end,
                    back,
                    factor,
                },
                order: (0, serial, n as u32),
                timing: EffectTiming {
                    delay,
                    duration,
                    fill: AnimationFill::Backwards,
                    ..Default::default()
                }
                .checked(),
                rate: 1.0,
                start: Some(now),
                since: now,
                hold: None,
                waits: self.between_frames,
                line: None,
                line_node: None,
                driven: false,
                easing: Easing::Linear,
                composite: Composite::Replace,
                rule: None,
                share: None,
                tracks: Some(Rc::new(tracks)),
                moment: Moment::IDLE,
                shown: None,
                finished: false,
                watched: false,
                replace: ReplaceState::Active,
            });
        }
    }

    fn mixer(&self, style: &ComputedStyle) -> Mixer<'_> {
        Mixer {
            current: style.text.color,
            registry: Some(&self.registry),
            em: style.text.font_size,
            keywords: allows_keywords(style),
        }
    }

    fn stop(&self, all: &mut Animations, index: u32, now: f64) {
        all.advance(index, now);
        if let Some(a) = all.remove(index) {
            all.cancelled(&a, now);
        }
    }

    /// How a property is to change: duration, delay, easing and behaviour.
    fn wanted(
        &self,
        m: &MotionStyle,
        prop: &Prop,
        flow: Flow,
    ) -> Option<(f64, f64, Easing, TransitionBehavior)> {
        let covers = |p: &TransitionProperty| match (p, prop) {
            (TransitionProperty::All, _) => true,
            (p, Prop::Long(id)) => p.covers(
                match id {
                    P::RowGapNormal => P::RowGap,
                    P::ColumnGapNormal => P::ColumnGap,
                    id => *id,
                },
                flow,
            ),
            (TransitionProperty::Named(n), Prop::Custom(name)) => *n == shown_name(name),
            _ => false,
        };
        let i = match m.transition_property.len() {
            0 => 0,
            _ => m.transition_property.iter().rposition(covers)?,
        };
        Some((
            nth(&m.transition_duration, i, Time(0.0)).0,
            nth(&m.transition_delay, i, Time(0.0)).0,
            nth(&m.transition_timing_function, i, Easing::Ease),
            nth(&m.transition_behavior, i, TransitionBehavior::Normal),
        ))
    }

    /// Brings the animations of `animation-name` in line with the style.
    fn css_animations(&mut self, all: &mut Animations, place: Key, m: &MotionStyle, now: f64) {
        let mut known: Vec<u32> = Vec::new();
        if let Some(t) = all.targets.get(&place) {
            let is = |i: &&u32| {
                let a = all.at(**i);
                a.is_some_and(|a| matches!(a.kind, Kind::Css { .. }))
            };
            known.extend(t.animations.iter().filter(is));
        }
        if m.animation_name.is_empty() && known.is_empty() {
            return;
        }
        let mut found: Vec<Option<u32>> = vec![None; m.animation_name.len()];
        // The last ones with a name are the same as before.
        for (n, name) in m.animation_name.iter().enumerate().rev() {
            let is = |i: &u32| {
                let a = all.at(*i);
                let name = name.0.as_ref();
                a.is_some_and(|a| matches!(&a.kind, Kind::Css { name: b, .. } if Some(b) == name))
            };
            let there = name
                .0
                .as_ref()
                .is_some_and(|n| self.keyframes.contains_key(n));
            if let Some(k) = known.iter().rposition(is).filter(|_| there) {
                found[n] = Some(known.remove(k));
            }
        }
        for i in known {
            self.stop(all, i, now);
        }
        for (n, name) in m.animation_name.iter().enumerate() {
            let Some(name) = &name.0 else { continue };
            let Some(rule) = self.keyframes.get(name).cloned() else {
                continue;
            };
            let timing = EffectTiming {
                delay: nth(&m.animation_delay, n, Time(0.0)).0,
                duration: nth(&m.animation_duration, n, Time(0.0)).0,
                iterations: f64::from(nth(&m.animation_iteration_count, n, 1.0)),
                direction: nth(&m.animation_direction, n, AnimationDirection::Normal),
                fill: nth(&m.animation_fill_mode, n, AnimationFill::None),
                ..Default::default()
            }
            .checked();
            let line = nth(&m.animation_timeline, n, Timeline::Auto);
            let line = (line != Timeline::Auto).then(|| {
                Rc::new(Line {
                    timeline: line,
                    start: nth(&m.animation_range_start, n, RangeEdge::Normal),
                    end: nth(&m.animation_range_end, n, RangeEdge::Normal),
                })
            });
            let timing = match line {
                Some(_) => timing.for_a_line(),
                None => timing,
            };
            let easing = nth(&m.animation_timing_function, n, Easing::Ease);
            let composite = nth(&m.animation_composition, n, Composite::Replace);
            let state = nth(&m.animation_play_state, n, AnimationPlayState::Running);
            let order = (
                1,
                u64::from(place.node) << 3 | u64::from(place.part),
                n as u32,
            );
            if let Some(i) = found[n] {
                let Some(a) = all.all.get_mut(i as usize).and_then(Option::as_mut) else {
                    continue;
                };
                let same_rule = a.rule.as_ref().is_some_and(|r| Rc::ptr_eq(r, &rule));
                if !same_rule || a.easing != easing || a.composite != composite {
                    a.tracks = None;
                    (a.rule, a.easing, a.composite) = (Some(rule), easing, composite);
                }
                let mut relined = line.is_some() && a.timing != timing;
                a.timing = timing;
                a.order = order;
                if a.line != line {
                    // With something else from now on, or from the start with the clock.
                    relined = line.is_some();
                    let paused = state == AnimationPlayState::Paused;
                    (a.start, a.hold, a.waits) = match relined {
                        true => (None, None, false),
                        false => ((!paused).then_some(now), paused.then_some(0.0), false),
                    };
                    (a.since, a.line, a.driven) = (now, line, relined);
                }
                let was = match &mut a.kind {
                    Kind::Css { state: s, .. } if *s != state => {
                        *s = state;
                        true
                    }
                    _ => false,
                };
                if was && a.is_driven() {
                    relined = true;
                } else if was {
                    match state {
                        AnimationPlayState::Paused if a.start.is_some() => {
                            a.hold = a.time(now);
                            (a.start, a.waits) = (None, false);
                        }
                        AnimationPlayState::Running if a.start.is_none() => {
                            let at = a.hold.take().unwrap_or(0.0);
                            (a.start, a.since) = (Some(now - at / a.rate), now);
                        }
                        _ => {}
                    }
                }
                all.relined |= relined;
                all.driven |= relined;
                continue;
            }
            let paused = state == AnimationPlayState::Paused;
            let driven = line.is_some();
            let waits = self.between_frames && !paused && !driven;
            all.waiting |= waits;
            all.relined |= driven;
            all.driven |= driven;
            all.add(|id| Animation {
                id,
                key: place,
                kind: Kind::Css {
                    name: name.clone(),
                    state,
                },
                order,
                timing,
                rate: 1.0,
                start: (!paused && !driven).then_some(now),
                since: now,
                hold: (paused && !driven).then_some(0.0),
                waits,
                line,
                line_node: None,
                driven,
                easing,
                composite,
                rule: Some(rule),
                share: None,
                tracks: None,
                moment: Moment::IDLE,
                shown: None,
                finished: false,
                watched: false,
                replace: ReplaceState::Active,
            });
        }
        let Animations {
            targets, all: list, ..
        } = all;
        if let Some(t) = targets.get_mut(&place) {
            t.animations.sort_by_key(|i| {
                let a = list.get(*i as usize).and_then(Option::as_ref);
                a.map(|a| a.order)
            });
            t.stacks.clear();
        }
    }

    /// Computes the values of keyframes for an element.
    fn tracks(&self, a: &Animation, key: ResultKey, list: &[u32], budget: &Rc<Budget>) -> Tracks {
        let Some(rule) = &a.rule else {
            return Tracks::refused(budget, 0);
        };
        let mut share = Share::new(budget);
        let is_script = matches!(a.kind, Kind::Script);
        let mut at: Vec<(f64, usize)> = Vec::new();
        for (n, f) in rule.frames.iter().enumerate() {
            at.extend(f.offsets.iter().map(|o| (f64::from(*o), n)));
        }
        at.truncate(MAX_FRAMES);
        at.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut tracks: Vec<Track> = Vec::new();
        let mut skipped: Vec<Vec<f64>> = Vec::new();
        let mut places = Places::default();
        // Of those for several offsets.
        let mut computed: FastMap<usize, Rc<Computed>> = FastMap::default();
        // Offsets that the same keyframe is for, between others of it.
        let mut within: Vec<f64> = Vec::new();
        for (i, &(offset, n)) in at.iter().enumerate() {
            let f = &rule.frames[n];
            let is = |o: Option<&(f64, usize)>, order| {
                o.is_some_and(|o| o.1 == n && offset.total_cmp(&o.0) == order)
            };
            let before = i.checked_sub(1).and_then(|i| at.get(i));
            // The last one has to stay, so nothing may take its place.
            let last = at.get(i + 1).zip(at.get(i + 2));
            let stays = last.is_none_or(|(a, b)| a.0 != b.0);
            if stays && is(before, Ordering::Greater) && is(at.get(i + 1), Ordering::Less) {
                within.push(offset);
                continue;
            }
            let c = computed.get(&n).cloned().unwrap_or_else(|| {
                let c = Rc::new(self.compute(key, list, With::Block(&f.block)));
                if f.offsets.len() > 1 {
                    computed.insert(n, c.clone());
                }
                c
            });
            let mut easing = f.easing.clone().unwrap_or_else(|| a.easing.clone());
            let mut composite = f.composite.unwrap_or(a.composite);
            for id in &c.own {
                match id {
                    P::AnimationTimingFunction if !is_script => {
                        let list = &c.style.motion().animation_timing_function;
                        easing = nth(list, 0, Easing::Ease);
                    }
                    P::AnimationComposition if !is_script => {
                        let list = &c.style.motion().animation_composition;
                        composite = nth(list, 0, Composite::Replace);
                    }
                    _ => {}
                }
            }
            let own = c.own.iter().filter(|id| !is_fixed(**id));
            let own = own.map(|id| Prop::Long(*id));
            let custom = f.block.customs().map(|n| Prop::Custom(n.clone()));
            for prop in own.chain(custom) {
                let frame = Frame {
                    at: offset,
                    easing: easing.clone(),
                    composite,
                    value: Some(prop.of(&c.style)),
                    modern: is_modern(&prop, &c.style),
                    exact: exact_of(&prop, &c.style).map(Box::new),
                    word: is_word(&prop, &c.style),
                    sides: sides_of(&prop, &c.style),
                };
                if !share.try_add(frame.bytes()) {
                    return Tracks::refused(budget, budget.0.get() - share.bytes);
                }
                let Some(place) = places.get(&prop) else {
                    if places.custom.len() >= MAX_CUSTOM && prop.custom().is_some() {
                        continue;
                    }
                    places.insert(&prop, tracks.len());
                    share.add(size_of::<Track>());
                    tracks.push(Track {
                        prop,
                        frames: vec![frame],
                        skipped: List::EMPTY,
                    });
                    skipped.push(Vec::new());
                    continue;
                };
                let track = &mut tracks[place];
                match track.frames.last_mut() {
                    // Of the rules for one place the last one wins.
                    Some(last) if last.at == offset && !is_script => {
                        share.give_back(last.bytes());
                        *last = frame;
                    }
                    _ => {
                        share.give_back(track.thin(&mut skipped[place]));
                        skipped[place].extend(&within);
                        track.frames.push(frame);
                    }
                }
            }
            within.clear();
        }
        let mut before: List<f64> = List::EMPTY;
        for (t, mut skipped) in tracks.iter_mut().zip(skipped) {
            share.give_back(t.thin(&mut skipped));
            if !skipped.is_empty() {
                // Those of one rule are mostly the same.
                if *before != *skipped {
                    share.add(size_of_val(&skipped[..]));
                    before = skipped.into();
                }
                t.skipped = before.clone();
            }
            let below = |at| Frame {
                at,
                easing: a.easing.clone(),
                composite: Composite::Replace,
                value: None,
                modern: false,
                exact: None,
                word: false,
                sides: 0,
            };
            if t.frames.first().is_none_or(|f| f.at > 0.0) {
                t.frames.insert(0, below(0.0));
            }
            if t.frames.last().is_none_or(|f| f.at < 1.0) {
                t.frames.push(below(1.0));
            }
            t.frames.shrink_to_fit();
        }
        Tracks {
            list: tracks,
            refused: None,
            share,
        }
    }

    /// The style of an element with its animations; `base` if none of them
    /// does anything now or later.
    fn compose(
        &mut self,
        all: &mut Animations,
        place: Key,
        base: u32,
        key: ResultKey,
        lists: &Lists,
        now: f64,
    ) -> u32 {
        let list = &lists.lists[self.list_of(key)];
        let made_for = Some((key, self.epoch));
        let Some(t) = all.targets.get_mut(&place) else {
            return base;
        };
        let again = t.made_for != made_for;
        t.made_for = made_for;
        t.base = base;
        let old = t.slot;
        let indices = t.animations.clone();
        for &i in &indices {
            all.advance(i, now);
            let Some(a) = all.all.get(i as usize).and_then(Option::as_ref) else {
                continue;
            };
            let anew = match &a.tracks {
                None => true,
                Some(_) if matches!(a.kind, Kind::Transition { .. }) => false,
                // Not again and again while there is little room.
                Some(t) => match t.refused {
                    Some(others) if all.budget.has_room_since(others) => true,
                    Some(_) => again && all.budget.0.get() <= MAX_BYTES / 2,
                    None => again,
                },
            };
            if anew {
                let known = all.made.get(a, key, self.epoch);
                if known.is_none() {
                    all.make_room(i);
                }
                let Some(a) = all.all.get(i as usize).and_then(Option::as_ref) else {
                    continue;
                };
                let tracks = known.unwrap_or_else(|| {
                    let new = match all.made.is_refused(a, self.epoch, &all.budget) {
                        Some(others) => Tracks::refused(&all.budget, others),
                        None => self.tracks(a, key, list, &all.budget),
                    };
                    all.made.add(a, key, self.epoch, new)
                });
                if let Some(Some(a)) = all.all.get_mut(i as usize) {
                    a.tracks = Some(tracks);
                }
                all.targets.get_mut(&place).into_iter().for_each(|t| {
                    t.stacks.clear();
                });
            }
        }
        all.note_crowded(place, &indices);
        if !indices
            .iter()
            .any(|i| all.at(*i).is_some_and(|a| a.matters(now)))
        {
            if let Some(t) = all.targets.get_mut(&place) {
                t.slot = NONE;
            }
            return base;
        }
        all.stack(place);
        let Animations {
            targets,
            all: list_all,
            ..
        } = &mut *all;
        let Some(t) = targets.get_mut(&place) else {
            return base;
        };
        let base_style = self.styles[base as usize].clone();
        let mut style = (*base_style).clone();
        let mut cost = Cost::Compositor;
        let mut moving = 0;
        t.inherits = false;
        let mut declared: [Vec<Decl>; 2] = Default::default();
        {
            let is_transition = |s: &Stack| {
                let mut own = s.by.iter().filter_map(|b| list_all.get(*t.animations.get(b.0 as usize)? as usize)?.as_ref());
                own.all(|a| matches!(a.kind, Kind::Transition { .. }))
            };
            let by = self.mixer(&base_style);
            for s in &t.stacks {
                match &s.prop {
                    Prop::Custom(name) => {
                        cost = Cost::Restyle;
                        let Val::Custom(v) = fold(list_all, &t.animations, s, &base_style, &by)
                        else {
                            continue;
                        };
                        let v = v.map_or(CustomValue::Initial, CustomValue::Text);
                        declared[usize::from(is_transition(s))].push(Decl::Custom(Rc::new((name.clone(), v))));
                    }
                    Prop::Long(id) => {
                        cost = cost.max(cost_of(*id, &base_style));
                        if self.explicit_ids.has(*id) {
                            cost = Cost::Restyle;
                        }
                        t.inherits |= id.inherited();
                        if is_transform(*id) || matches!(id, P::Filter | P::BackdropFilter) {
                            moving |= 3;
                        }
                        if matches!(id, P::Opacity | P::ClipPath | P::MaskImage) {
                            moving |= 1;
                        }
                        // Feed the sampled colour into dependent declarations.
                        // The second pass still records its exact interpolation.
                        if is_for_units(*id) || (*id == P::Color && base_style.rare.uses_current) {
                            let v = fold(list_all, &t.animations, s, &base_style, &by);
                            if let Val::Long(v) = v {
                                declared[usize::from(is_transition(s))].push(Decl::Value(v));
                            }
                        }
                    }
                }
            }
        }
        if declared.iter().any(|d| !d.is_empty()) {
            // Others are computed with these.
            let [animations, transitions] = declared;
            let block = Block::moving(animations, transitions);
            let c = self.compute(key, list, With::Block(&block));
            self.explicit_ids.add_all(&c.explicit);
            style = c.style;
            style.set(&Value::Container(base_style.text.container));
        }
        let again = style.clone();
        let by = self.mixer(&base_style);
        let mut fix = false;
        for s in &t.stacks {
            if let Prop::Long(id) = &s.prop {
                if is_for_units(*id) {
                    continue;
                }
                fix |= matches!(id, P::Position | P::Float | P::Display);
                let underlying = if *id == P::Color && base_style.rare.uses_current {
                    &*base_style
                } else {
                    &again
                };
                let found = fold_color(list_all, &t.animations, s, underlying, &by);
                if let (Val::Long(v), exact) = found {
                    let v = snapped(v, self.pixel_ratio);
                    style.set(&v);
                    color::put(&mut style, &v, exact);
                    let sides = fold_sides(list_all, &t.animations, s, &again);
                    put_sides(&mut style, *id, sides);
                }
            }
        }
        if fix {
            let parent = match key[0] {
                NONE => &self.initial,
                p => &*self.styles[p as usize],
            };
            adjust(&mut style, key[0] == NONE, parent);
        }
        style.set(&Value::Moving(moving));
        t.cost = cost;
        for i in &t.animations {
            if let Some(Some(a)) = list_all.get_mut(*i as usize) {
                a.shown = a.moment.progress;
            }
        }
        if self.styles.get(old as usize).is_some_and(|s| **s == style) {
            return old;
        }
        self.styles.push(Rc::new(style));
        let slot = self.styles.len() as u32 - 1;
        t.slot = slot;
        for bits in [&mut self.explicit, &mut self.sized] {
            if bits.get(base as usize) {
                bits.set(slot as usize);
            }
        }
        self.names.copy(slot, base);
        all.owned.insert(slot, false);
        slot
    }
}

// ----- the clock -----

impl StyleMap {
    /// A frame begins, at this time on the clock of [`StyleContext::now`]: all
    /// that waited for it since the last one starts now, see
    /// [`StyleContext::between_frames`]. Call this before the scripts of the
    /// frame. It costs nothing if nothing waits.
    pub fn begin_frame(&mut self, now: f64) {
        let Some(all) = &mut self.animations else {
            return;
        };
        if now.is_finite() && take(&mut all.waiting) {
            all.all.iter_mut().flatten().for_each(|a| a.begin(now));
        }
    }

    /// Moves on to the time in [`StyleContext::now`]: brings the styles of
    /// everything that is animated up to date, and tells what happened.
    ///
    /// Call this at the start of a frame, dispatch the events, and later in the
    /// frame call [`restyle`](Self::restyle) with the same time for what
    /// scripts changed. `changes` are those that were not reported yet, as for
    /// `restyle`; with any, this includes one.
    ///
    /// `is_seen` tells whether it is worth to move an element. It gets the kind
    /// of work: [`Damage::Invisible`] if a compositor can do it. If it is not,
    /// the element keeps the style it has, and only the events and the end
    /// matter for [`Tick::next`]. When an element comes into view, call `tick`
    /// again. Something that takes layout can move others even if it is out of
    /// view itself. Elements that are not displayed have no animations.
    pub fn tick(
        &mut self,
        doc: &Document,
        cx: &StyleContext,
        sheets: &SheetSet,
        changes: &[StyleChange],
        is_seen: &dyn Fn(NodeId, Damage) -> bool,
        out: &mut Tick,
    ) {
        out.changed.clear();
        out.composited.clear();
        out.events.clear();
        out.full = false;
        out.silent = false;
        out.next = None;
        let Some(now) = cx.now else { return };
        if !cx.between_frames {
            self.begin_frame(now);
        }
        if let Some(mut all) = self.animations.take() {
            self.move_targets(doc, cx, &mut all, now, is_seen, out);
            all.retry_crowded();
            self.animations = Some(all);
        }
        let dirty = self
            .animations
            .as_ref()
            .is_some_and(|a| !a.dirty.is_empty());
        if dirty || !changes.is_empty() {
            let result = self.restyle(doc, cx, sheets, changes);
            out.full = result.full;
            out.silent = result.silent;
            if out.changed.is_empty() {
                out.changed = result.changed;
            } else {
                let mut all = crate::RestyleResult {
                    changed: take(&mut out.changed),
                    ..Default::default()
                };
                all.merge(result.changed);
                out.changed = all.changed;
            }
            // Those are in one list only.
            if out.full {
                out.composited.clear();
            }
        }
        if let Some(all) = &mut self.animations {
            if !cx.between_frames {
                for key in take(&mut all.deferred) {
                    all.replace_hidden(key, now);
                }
            }
            for key in take(&mut all.recheck) {
                all.replace_hidden(key, now);
            }
            all.recheck.clear();
            out.events.append(&mut all.events);
            if out.events.len() > 1 {
                let order = |e: &AnimationEvent| match all.get(e.animation) {
                    Ok(a) => a.order,
                    Err(_) => (0, e.animation.serial, 0),
                };
                let cancels = |e: &AnimationEvent| {
                    use AnimationEventKind::*;
                    !matches!(e.kind, AnimationCancel | TransitionCancel | Cancel)
                };
                out.events.sort_by(|a, b| {
                    let first = cancels(a).cmp(&cancels(b));
                    let time = first.then(a.time.total_cmp(&b.time));
                    time.then_with(|| order(a).cmp(&order(b)))
                });
            }
        }
        out.next = self.next_tick(cx, is_seen);
    }

    fn move_targets(
        &mut self,
        doc: &Document,
        cx: &StyleContext,
        all: &mut Animations,
        now: f64,
        is_seen: &dyn Fn(NodeId, Damage) -> bool,
        out: &mut Tick,
    ) {
        // Animations first: which of them moved, and which transitions ended.
        let mut over: Vec<u32> = Vec::new();
        let mut finished: Vec<Key> = Vec::new();
        for i in 0..all.all.len() as u32 {
            let was = all.at(i).is_some_and(|a| a.finished);
            all.advance(i, now);
            let Some(a) = all.at(i) else { continue };
            if a.finished && !was && matches!(a.kind, Kind::Script) {
                finished.push(a.key);
            }
            if matches!(a.kind, Kind::Transition { .. }) && a.moment.phase == AnimationPhase::After
            {
                over.push(i);
            }
        }
        finished.sort_unstable_by_key(|k| (k.node, k.part));
        finished.dedup();
        // Animations are replaced in frames only: what a script reads before
        // the next one still has all of them.
        for key in finished {
            if !cx.between_frames {
                all.replace_hidden(key, now);
            } else if all.deferred.len() < MAX_CROWDED {
                all.deferred.push(key);
            }
        }
        let mut ended: Vec<Key> = Vec::new();
        for i in over {
            if let Some(a) = all.remove(i) {
                if ended.last() != Some(&a.key) {
                    ended.push(a.key);
                }
            }
        }
        for key in ended {
            all.stack(key);
            if let Some(t) = all.targets.get_mut(&key) {
                // So that it is looked at.
                if let Some(i) = t.animations.first() {
                    if let Some(Some(a)) = all.all.get_mut(*i as usize) {
                        a.shown = Some(f64::NAN);
                    }
                }
            }
        }

        let ratio = pixel_ratio(cx);
        let mut freed: Vec<Key> = Vec::new();
        let Animations {
            targets,
            all: list,
            dirty,
            rest,
            owned,
            ..
        } = all;
        for (key, t) in targets.iter_mut() {
            let Some(node) = key.id() else { continue };
            let list_of = |i: &u32| list.get(*i as usize).and_then(Option::as_ref);
            let moved = t
                .animations
                .iter()
                .filter_map(list_of)
                .any(|a| a.shown != a.moment.progress);
            if t.slot == NONE {
                // It may do something again.
                if t.base != NONE
                    && t.animations
                        .iter()
                        .filter_map(list_of)
                        .any(|a| a.matters(now))
                {
                    dirty.insert(*key);
                } else if t.animations.is_empty() {
                    freed.push(*key);
                }
                continue;
            }
            let matters = t
                .animations
                .iter()
                .filter_map(list_of)
                .any(|a| a.matters(now));
            if matters && !moved {
                continue;
            }
            let alone = || {
                !t.inherits
                    || !owned.get(&t.slot).copied().unwrap_or(true)
                        && doc.is_alive(node)
                        && doc.first_element_child(node).is_none()
            };
            if t.cost == Cost::Restyle || !alone() {
                let seen = !matters || is_seen(node, Damage::Relayout);
                if seen {
                    dirty.insert(*key);
                }
                continue;
            }
            if !matters {
                // Back to the style from the rules, at the same place.
                let (Some(own), Some(base)) = (
                    self.styles.get(t.slot as usize),
                    self.styles.get(t.base as usize),
                ) else {
                    dirty.insert(*key);
                    continue;
                };
                let d = damage(own, base);
                if !self.set_style(*key, t.slot, t.base) {
                    dirty.insert(*key);
                    continue;
                }
                let quiet = rest.remove(&t.slot).unwrap_or(t.base);
                if quiet != t.base {
                    rest.insert(t.base, quiet);
                }
                owned.remove(&t.slot);
                t.slot = NONE;
                if let Some(d) = d {
                    out.changed.push((node, d));
                }
                if t.animations.is_empty() {
                    freed.push(*key);
                }
                for i in &t.animations {
                    if let Some(Some(a)) = list.get_mut(*i as usize) {
                        a.shown = a.moment.progress;
                    }
                }
                continue;
            }
            let kind = match t.cost {
                Cost::Compositor => Damage::Invisible,
                Cost::Paint => Damage::Repaint,
                _ => Damage::Relayout,
            };
            let ended = |a: &Animation| a.moment.phase == AnimationPhase::After && a.shown != a.moment.progress;
            if !is_seen(node, kind) && !t.animations.iter().filter_map(list_of).any(ended) {
                continue;
            }
            let Some(base) = self.styles.get(t.base as usize).cloned() else {
                continue;
            };
            let Some(style) = self.styles.get_mut(t.slot as usize) else {
                continue;
            };
            let by = Mixer {
                current: style.text.color,
                registry: None,
                em: 0.0,
                keywords: allows_keywords(&base),
            };
            let mut differs = false;
            for s in &t.stacks {
                let Prop::Long(id) = s.prop else { continue };
                let (value, exact) = fold_color(list, &t.animations, s, &base, &by);
                if let Val::Long(v) = value {
                    let v = snapped(v, ratio);
                    let same = style.value(id) == v;
                    if !same {
                        Rc::make_mut(style).set(&v);
                        differs = true;
                    }
                    if exact.is_some() || !same {
                        color::put(Rc::make_mut(style), &v, exact);
                    }
                    let sides = fold_sides(list, &t.animations, s, &base);
                    if sides != sides_of(&s.prop, style) {
                        put_sides(Rc::make_mut(style), id, sides);
                        differs = true;
                    }
                }
            }
            for i in &t.animations {
                if let Some(Some(a)) = list.get_mut(*i as usize) {
                    a.shown = a.moment.progress;
                }
            }
            if !differs {
                continue;
            }
            if kind != Damage::Invisible {
                out.changed.push((node, kind));
                continue;
            }
            let has = |f: fn(P) -> bool| {
                let mut all = t.stacks.iter();
                all.any(|s| matches!(s.prop, Prop::Long(id) if f(id)))
            };
            let r = &*style.rare;
            out.composited.push(Composited {
                node,
                part: key.part(),
                opacity: has(|id| id == P::Opacity).then_some(r.opacity),
                transform: has(is_transform).then(|| {
                    [
                        r.translate.clone(),
                        r.rotate.clone(),
                        r.scale.clone(),
                        r.transform.clone(),
                    ]
                }),
            });
        }
        for key in freed {
            all.targets.remove(&key);
        }
    }

    /// Gives an element or pseudo-element another style, if it has `from`.
    fn set_style(&mut self, key: Key, from: u32, to: u32) -> bool {
        let Some(node) = key.id() else { return false };
        if key.part == 0 {
            return match self.index.get_mut(node.index()) {
                Some(s) if *s == from => {
                    *s = to;
                    true
                }
                _ => false,
            };
        }
        let mut styles = self.pseudos(node);
        let which = key.part as usize - 1;
        if styles[which] != from {
            return false;
        }
        styles[which] = to;
        let [most, seldom, ..] = PseudoStyles::of(node, styles);
        let entry = if which < 3 { most } else { seldom };
        self.update_pseudo(vec![entry]);
        true
    }

    /// When to call [`tick`](Self::tick) next, as [`Tick::next`]. Ask after
    /// each `restyle` and after calls to animations: they may have started
    /// something. The answer is [`StyleContext::now`] itself for something that
    /// moves with every frame, and later for the end of a delay, the next step
    /// of `steps()` and the events of what is not seen.
    pub fn next_tick(
        &self,
        cx: &StyleContext,
        is_seen: &dyn Fn(NodeId, Damage) -> bool,
    ) -> Option<f64> {
        let now = cx.now?;
        let all = self.animations.as_deref()?;
        let is_due = all.waiting || !all.events.is_empty() || !all.dirty.is_empty()
            || !all.deferred.is_empty();
        // The caller records which active targets it can leave out of
        // this frame. A due target must not hide the rest of the list.
        let mut next = (is_due || all.has_room_again()).then_some(now);
        for t in all.targets.values() {
            // Asked for once per element, and only if it matters.
            let mut seen = None;
            for a in t.animations.iter().filter_map(|i| all.at(*i)) {
                if a.moment == Moment::IDLE && a.time(now).is_some() {
                    next = Some(now);
                }
                let there = a.is_driven().then(|| a.at(now));
                if there.is_some_and(|m| m.phase != a.moment.phase) {
                    next = Some(now);
                }
                let mut is_seen = || {
                    *seen.get_or_insert_with(|| {
                        let kind = match t.cost {
                            Cost::Compositor => Damage::Invisible,
                            Cost::Paint => Damage::Repaint,
                            _ => Damage::Relayout,
                        };
                        t.slot != NONE && t.key.id().is_some_and(|n| is_seen(n, kind))
                    })
                };
                // It was brought elsewhere, and somebody sees it.
                if there.is_some_and(|m| m.progress != a.shown) && is_seen() {
                    next = Some(now);
                }
                let active = a.moment.phase == AnimationPhase::Active;
                let seen = active && a.state(now) == PlayState::Running && is_seen();
                if next == Some(now) {
                    continue;
                }
                if let Some(at) = a.next(now, seen, all.iteration_events) {
                    let at = at.max(now);
                    next = Some(next.map_or(at, |n| n.min(at)));
                }
            }
        }
        next
    }

    /// Whether to report `animationiteration`, which wakes the page once per
    /// iteration even for what is not seen. Off at first; turn it on when
    /// something listens.
    pub fn set_iteration_events(&mut self, on: bool) {
        if on || self.animations.is_some() {
            self.animations.get_or_insert_default().iteration_events = on;
        }
    }

    /// Whether there are any animations or transitions, also ended ones.
    pub fn has_animations(&self) -> bool {
        self.animations.as_ref().is_some_and(|a| a.count > 0)
    }

    /// Elements that have to be styled again because of their animations.
    pub(crate) fn dirty(&self) -> Vec<NodeId> {
        let Some(all) = &self.animations else {
            return Vec::new();
        };
        let mut out: Vec<NodeId> = all.dirty.iter().filter_map(|k| k.id()).collect();
        out.sort_unstable_by_key(|n| n.index());
        out.dedup();
        out
    }

    /// Elements whose `animation-name` may mean another rule now.
    pub(crate) fn named(&self) -> Vec<NodeId> {
        let is = |s: &u32| {
            let style = self.styles.get(*s as usize);
            style.is_some_and(|s| !s.motion().animation_name.is_empty())
        };
        let own = self.index.iter().enumerate();
        let own = own.filter(|(_, s)| is(s)).map(|(i, _)| i);
        let pseudo = self.pseudo.iter().filter(|p| p.styles.iter().any(is));
        own.chain(pseudo.map(PseudoStyles::index))
            .filter_map(NodeId::from_index)
            .collect()
    }

    /// Forgets nodes that were freed ([`Document::remove`]), as they are not
    /// the ones that have these ids now: their styles, from which nothing may
    /// change over time any more, and their animations, without events. Call
    /// this before [`restyle_all`](Self::restyle_all), which cannot know.
    pub fn forget_freed(&mut self, nodes: impl IntoIterator<Item = NodeId>) {
        let gone: HashSet<NodeId> = nodes.into_iter().collect();
        if gone.is_empty() {
            return;
        }
        self.forget_styles(&gone);
        if let Some(all) = &mut self.animations {
            gone.iter().for_each(|n| all.forget(n.index() as u32));
            all.forget_events(&gone);
        }
    }

    /// Forgets the animations of nodes that are clearly others than before.
    pub(crate) fn forget_strangers(&mut self, doc: &Document) {
        let Some(all) = &self.animations else {
            return;
        };
        let strange = |t: &&Target| {
            let now = t.key.id().filter(|n| doc.is_alive(*n));
            now.is_none_or(|n| t.tag.is_some() && t.tag != doc.tag(n))
        };
        let gone: Vec<NodeId> = all
            .targets
            .values()
            .filter(strange)
            .filter_map(|t| t.key.id())
            .collect();
        self.forget_freed(gone);
    }

    /// Ends the animations from style sheets of nodes that were taken out of
    /// the document.
    pub(crate) fn end_removed(&mut self, node: NodeId, now: Option<f64>) {
        let Some(all) = &mut self.animations else {
            return;
        };
        for part in 0..AnimatedPart::ALL.len() {
            all.cancel_css(Key::of(node, part), now.unwrap_or(0.0));
        }
    }

    /// Whether a part of an element has animations or transitions of its own,
    /// also ended ones.
    pub fn is_animated(&self, node: NodeId, part: AnimatedPart) -> bool {
        let place = AnimatedPart::ALL.iter().position(|p| *p == part);
        let all = self.animations.as_ref().zip(place);
        all.is_some_and(|(a, p)| a.targets.contains_key(&Key::of(node, p)))
    }

    /// Where a box of an element, or of a pseudo-element of it, can be with
    /// all that its animations do to `translate`, `rotate`, `scale`,
    /// `transform` and `transform-origin`, now, later and before they start
    /// or after they end, as far as they are known by now. `size` is that of
    /// the box that percentages refer to. It can be larger than needed.
    ///
    /// `None` if there is no bound that is of any use, or if the element has
    /// no style yet.
    pub fn reach(&self, node: NodeId, part: AnimatedPart, size: (f32, f32)) -> Option<Reach> {
        let place = Key::of(node, AnimatedPart::ALL.iter().position(|p| *p == part)?);
        let target = self.animations.as_ref();
        let target = target.and_then(|a| Some((&**a, a.targets.get(&place)?)));
        let base = match target {
            Some((_, t)) if t.base != NONE => t.base,
            _ => match place.part {
                0 => self.style_index(node)?,
                part => self.pseudos(node)[part as usize - 1],
            },
        };
        let base = &**self.styles.get(base as usize)?;
        let mut tracks: Vec<(&Animation, &Track)> = Vec::new();
        if let Some((all, t)) = target {
            for a in t.animations.iter().filter_map(|i| all.at(*i)) {
                // Its values come with the next styles.
                tracks.extend(a.tracks.as_ref()?.iter().map(|t| (a, t)));
            }
        }
        let of = |id: P| {
            let is = |t: &&(&Animation, &Track)| t.1.prop == Prop::Long(id);
            tracks.iter().filter(is).copied().collect::<Vec<_>>()
        };

        let (mut x, mut y) = {
            let o = &base.rare.transform_origin;
            let (x, y) = (
                f64::from(o.x.resolve(size.0)),
                f64::from(o.y.resolve(size.1)),
            );
            ((x, x), (y, y))
        };
        for (a, t) in of(P::TransformOrigin) {
            let places = t.frames.iter().map(|f| match (&f.value, f.composite) {
                (Some(Val::Long(Value::TransformOrigin(o))), Composite::Replace) => {
                    Some((o.x.resolve(size.0).into(), o.y.resolve(size.1).into()))
                }
                _ => None,
            });
            let places: Vec<(f64, f64)> = places.collect::<Option<_>>()?;
            for (i, j, (from, to)) in t.segments(a.timing.easing.range(0.0, 1.0)) {
                for t in [from, to] {
                    let (p, q) = (places[i], places[j]);
                    let (u, v) = (p.0 + (q.0 - p.0) * t, p.1 + (q.1 - p.1) * t);
                    x = (x.0.min(u), x.1.max(u));
                    y = (y.0.min(v), y.1.max(v));
                }
            }
        }

        let mut points = Points::of(size);
        points.shift((x, y), true);
        for id in [P::Transform, P::Scale, P::Rotate, P::Translate] {
            let value = base.value(id);
            let own = steps(&value)?;
            let mut ways = vec![Way::at(own, size)?];
            for (a, t) in of(id) {
                t.ways(a.timing.easing.range(0.0, 1.0), size, own, &mut ways)?;
            }
            points = points.by(&ways);
        }
        points.shift((x, y), false);
        points.reach()
    }

    /// Ends the animations of elements that have no style any more: of those
    /// in `lost`, or of all after a full run.
    pub(crate) fn end_unstyled(&mut self, doc: &Document, now: Option<f64>, full: bool) {
        let mut lost = take(&mut self.lost);
        let Some(mut all) = self.animations.take() else {
            return;
        };
        let has_clock = now.is_some_and(f64::is_finite);
        let now = now.unwrap_or(0.0);
        let mut gone: Vec<Key> = Vec::new();
        let mut look = |key: &Key, t: &Target| {
            let there = match key.part {
                0 => self
                    .index
                    .get(key.node as usize)
                    .is_some_and(|s| *s != NONE),
                part => key
                    .id()
                    .is_some_and(|n| self.pseudos(n)[part as usize - 1] != NONE),
            };
            if !there || t.slot != NONE && !all.owned.contains_key(&t.slot) {
                gone.push(*key);
            }
        };
        if full || lost.len() > all.targets.len() {
            all.targets.iter().for_each(|(key, t)| look(key, t));
        } else {
            lost.sort_unstable();
            lost.dedup();
            for node in lost {
                for part in 0..AnimatedPart::ALL.len() as u8 {
                    let key = Key { node, part };
                    if let Some(t) = all.targets.get(&key) {
                        look(&key, t);
                    }
                }
            }
        }
        gone.sort_unstable_by_key(|k| (k.node, k.part));
        for key in gone {
            all.cancel_css(key, now);
            all.dirty.remove(&key);
            all.crowded.remove(&key);
            let alive = key.id().is_some_and(|n| doc.is_alive(n));
            if !alive {
                let left = all.targets.get(&key).map(|t| t.animations.clone());
                for i in left.into_iter().flatten() {
                    all.remove(i);
                }
            }
            let Some(t) = all.targets.get_mut(&key) else {
                continue;
            };
            (t.base, t.slot) = (NONE, NONE);
            if t.animations.is_empty() {
                all.targets.remove(&key);
            }
        }
        // Whoever was to be styled again has been, or has no style now. Then
        // it gets one with all that animates it when it is displayed. Nothing
        // may stay, or there would be a next frame for ever.
        if has_clock {
            all.dirty.clear();
        }
        self.animations = Some(all);
    }
}

// ----- for scripts -----

impl StyleMap {
    /// `element.animate()`: starts an animation now, at the time of `cx`. The
    /// styles change with the next [`tick`](Self::tick) or
    /// [`restyle`](Self::restyle).
    ///
    /// It stays, also after its end, until [`cancel`](Self::cancel_animation)
    /// and [`forget`](Self::forget_animation).
    pub fn animate(
        &mut self,
        cx: &StyleContext,
        node: NodeId,
        part: AnimatedPart,
        frames: &[AnimationFrame],
        timing: EffectTiming,
        composite: Composite,
    ) -> Result<AnimationId, AnimationError> {
        let rule = script_frames(cx, frames)?;
        let now = cx.now.unwrap_or(0.0);
        let key = Key::of(node, part as usize);
        let all = self.animations.get_or_insert_default();
        let (rule, share) = within(rule, &all.budget);
        let order = (2, all.serial, 0);
        let id = all.add(|id| Animation {
            id,
            key,
            kind: Kind::Script,
            order,
            timing: timing.checked(),
            rate: 1.0,
            start: Some(now),
            since: now,
            hold: None,
            waits: false,
            line: None,
            line_node: None,
            driven: false,
            easing: Easing::Linear,
            composite,
            rule,
            share: Some(share),
            tracks: None,
            moment: Moment::IDLE,
            shown: None,
            finished: false,
            watched: true,
            replace: ReplaceState::Active,
        });
        all.dirty.insert(key);
        id.ok_or(AnimationError::Limit)
    }

    /// What there is to know about an animation at the time of `cx`. `None` if
    /// it is gone; then scripts see it as idle, or as finished if it ended.
    pub fn animation(&self, cx: &StyleContext, id: AnimationId) -> Option<AnimationInfo> {
        let a = self.animations.as_ref()?.get(id).ok()?;
        let now = cx.now.unwrap_or(0.0);
        Some(AnimationInfo {
            node: a.key.id()?,
            part: a.key.part(),
            source: match &a.kind {
                Kind::Css { name, .. } => AnimationSource::Animation(name.clone()),
                Kind::Transition { .. } => AnimationSource::Transition(a.name()),
                Kind::Script => AnimationSource::Script,
            },
            state: a.state(now),
            current_time: a.time(now),
            start_time: a.start,
            pending: a.waits,
            rate: a.rate,
            timing: a.timing.clone(),
            moment: a.at(now),
            composite: a.composite,
            replace: a.replace,
        })
    }

    /// `getAnimations()` of an element, or of everything if `node` is `None`,
    /// in composite order: those that run or still have an effect. With
    /// `below`, also those of pseudo-elements and of what is in the element.
    /// Bring the styles up to date before.
    pub fn animations(
        &mut self,
        doc: &Document,
        cx: &StyleContext,
        node: Option<NodeId>,
        below: bool,
    ) -> Vec<AnimationId> {
        let now = cx.now.unwrap_or(0.0);
        let Some(all) = &mut self.animations else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for a in all.all.iter_mut().flatten() {
            let Some(own) = a.key.id().filter(|n| doc.is_alive(*n)) else {
                continue;
            };
            let fits = match node {
                None => true,
                Some(n) if n == own => below || a.key.part == 0,
                Some(n) => below && doc.ancestors(own).any(|a| a == n),
            };
            let m = a.at(now);
            let current = m.phase != AnimationPhase::Idle && a.state(now) != PlayState::Finished;
            let there = a.replace != ReplaceState::Removed;
            if fits && there && (current || m.progress.is_some()) {
                a.watched = true;
                out.push((a.order, a.id));
            }
        }
        out.sort_unstable();
        out.into_iter().map(|(_, id)| id).collect()
    }

    /// Changes an animation and has its element styled again.
    fn change<T>(
        &mut self,
        cx: &StyleContext,
        id: AnimationId,
        f: impl FnOnce(&mut Animation, f64) -> Result<T, AnimationError>,
    ) -> Result<T, AnimationError> {
        let now = cx.now.unwrap_or(0.0);
        let all = self.animations.as_mut().ok_or(AnimationError::Gone)?;
        let a = all.get_mut(id)?;
        a.watched = true;
        a.begin(now);
        let out = f(a, now);
        let key = a.key;
        all.dirty.insert(key);
        out
    }

    /// `play()`: goes on, or starts again from the beginning if it is over.
    pub fn play_animation(
        &mut self,
        cx: &StyleContext,
        id: AnimationId,
    ) -> Result<(), AnimationError> {
        if let Some(all) = &mut self.animations {
            // It goes along again with what its style says.
            if all.get(id)?.line.is_some() {
                (all.driven, all.relined) = (true, true);
            }
        }
        self.change(cx, id, |a, now| {
            if a.line.is_some() {
                a.driven = true;
                return Ok(());
            }
            let end = a.timing.end_time();
            let time = a.time(now);
            let at = match time {
                Some(t) if a.rate >= 0.0 && t >= 0.0 && t < end => t,
                _ if a.rate >= 0.0 => 0.0,
                Some(t) if t > 0.0 && t <= end => t,
                _ if end.is_infinite() => return Err(AnimationError::State),
                _ => end,
            };
            a.release(now, at);
            Ok(())
        })
    }

    /// `pause()`.
    pub fn pause_animation(
        &mut self,
        cx: &StyleContext,
        id: AnimationId,
    ) -> Result<(), AnimationError> {
        self.change(cx, id, |a, now| {
            let end = a.timing.end_time();
            let at = match a.time(now) {
                Some(t) => t,
                None if a.rate >= 0.0 => 0.0,
                None if end.is_infinite() => return Err(AnimationError::State),
                None => end,
            };
            a.driven = false;
            (a.start, a.hold) = (None, Some(at));
            Ok(())
        })
    }

    /// `finish()`: jumps to the end.
    pub fn finish_animation(
        &mut self,
        cx: &StyleContext,
        id: AnimationId,
    ) -> Result<(), AnimationError> {
        self.change(cx, id, |a, now| {
            let end = a.timing.end_time();
            if a.rate == 0.0 || a.rate > 0.0 && end.is_infinite() {
                return Err(AnimationError::State);
            }
            a.driven = false;
            a.release(now, if a.rate > 0.0 { end } else { 0.0 });
            Ok(())
        })
    }

    /// `cancel()`: without any effect from now on. It can be played again if it
    /// is one of a script.
    pub fn cancel_animation(
        &mut self,
        cx: &StyleContext,
        id: AnimationId,
    ) -> Result<(), AnimationError> {
        let now = cx.now.unwrap_or(0.0);
        let all = self.animations.as_mut().ok_or(AnimationError::Gone)?;
        let key = all.get(id)?.key;
        all.advance(id.index, now);
        // Those of style sheets start again only with another style.
        if let Some(mut a) = all.all.get_mut(id.index as usize).and_then(Option::take) {
            all.cancelled(&a, now);
            (a.start, a.hold, a.moment, a.finished) = (None, None, Moment::IDLE, false);
            (a.waits, a.driven) = (false, false);
            all.all[id.index as usize] = Some(a);
        }
        all.dirty.insert(key);
        Ok(())
    }

    /// `persist()`: it is never removed because others hide it, and has an
    /// effect again if it was.
    pub fn persist_animation(
        &mut self,
        cx: &StyleContext,
        id: AnimationId,
    ) -> Result<(), AnimationError> {
        let mut removed = false;
        self.change(cx, id, |a, _| {
            removed = a.replace == ReplaceState::Removed;
            a.replace = ReplaceState::Persisted;
            Ok(())
        })?;
        if let (true, Some(all)) = (removed, &mut self.animations) {
            all.attach(id.index);
        }
        Ok(())
    }

    /// Drops an animation of a script that nobody can ask for any more. One
    /// that still does something stays until it is over.
    pub fn forget_animation(&mut self, cx: &StyleContext, id: AnimationId) {
        let now = cx.now.unwrap_or(0.0);
        let Some(all) = &mut self.animations else {
            return;
        };
        let idle = |a: &Animation| {
            let over = a.at(now).progress.is_none()
                && matches!(a.state(now), PlayState::Idle | PlayState::Finished);
            matches!(a.kind, Kind::Script) && (over || a.replace == ReplaceState::Removed)
        };
        if all.get(id).is_ok_and(idle) {
            if let Some(a) = all.remove(id.index) {
                all.dirty.insert(a.key);
            }
        }
    }

    /// Sets `currentTime`.
    pub fn seek_animation(
        &mut self,
        cx: &StyleContext,
        id: AnimationId,
        time: f64,
    ) -> Result<(), AnimationError> {
        self.change(cx, id, |a, now| {
            let time = finite_time(time);
            a.driven = false;
            match a.start {
                Some(_) if a.rate != 0.0 => {
                    (a.start, a.since) = (Some(now - time / a.rate), now);
                }
                _ => a.hold = Some(time),
            }
            Ok(())
        })
    }

    /// Sets `startTime`, on the clock of `cx`; `None` pauses.
    pub fn set_animation_start(
        &mut self,
        cx: &StyleContext,
        id: AnimationId,
        start: Option<f64>,
    ) -> Result<(), AnimationError> {
        self.change(cx, id, |a, now| {
            a.driven = false;
            match start {
                Some(s) => {
                    (a.start, a.hold) = (Some(finite_time(s)), None);
                    a.since = f64::NEG_INFINITY;
                }
                None => (a.hold, a.start) = (a.time(now), None),
            }
            Ok(())
        })
    }

    /// Sets `playbackRate` without a jump. For `reverse()`, set the negative
    /// rate and play.
    pub fn set_animation_rate(
        &mut self,
        cx: &StyleContext,
        id: AnimationId,
        rate: f64,
    ) -> Result<(), AnimationError> {
        self.change(cx, id, |a, now| {
            let time = a.time(now);
            a.rate = if rate.is_finite() {
                rate.clamp(-1e6, 1e6)
            } else {
                1.0
            };
            // Not so slow that times get out of hand.
            if a.rate.abs() < 1e-6 {
                a.rate = 0.0;
            }
            a.since = now;
            if let (Some(_), Some(t)) = (a.start, time) {
                match a.rate == 0.0 {
                    true => (a.start, a.hold) = (Some(now), Some(t)),
                    false => (a.start, a.hold) = (Some(now - t / a.rate), None),
                }
            }
            Ok(())
        })
    }

    /// `effect.updateTiming()`.
    pub fn set_animation_timing(
        &mut self,
        cx: &StyleContext,
        id: AnimationId,
        timing: EffectTiming,
    ) -> Result<(), AnimationError> {
        self.change(cx, id, |a, _| {
            a.timing = timing.checked();
            Ok(())
        })
    }

    /// `effect.setKeyframes()`, and `effect.composite`.
    pub fn set_animation_frames(
        &mut self,
        cx: &StyleContext,
        id: AnimationId,
        frames: &[AnimationFrame],
        composite: Composite,
    ) -> Result<(), AnimationError> {
        let rule = script_frames(cx, frames)?;
        let all = self.animations.as_ref().ok_or(AnimationError::Gone)?;
        let budget = all.budget.clone();
        self.change(cx, id, |a, _| {
            // The room of the old ones is for the new ones.
            (a.rule, a.share, a.tracks) = (None, None, None);
            let (rule, share) = within(rule, &budget);
            (a.rule, a.share, a.composite) = (rule, Some(share), composite);
            Ok(())
        })
    }

    /// `getKeyframes()`: the keyframes with their offsets and easing. Values
    /// are computed ones; those of animations from scripts are missing until
    /// the first tick or restyle after [`StyleMap::animate`], and scripts have
    /// theirs as they were written anyway.
    pub fn animation_frames(&self, id: AnimationId) -> Option<Vec<AnimationFrame>> {
        let all = self.animations.as_ref()?;
        let a = all.get(id).ok()?;
        let target = all.targets.get(&a.key);
        let base = target.and_then(|t| self.styles.get(t.base as usize));
        let auto = |c: Composite| (c != a.composite).then_some(c);
        let mut out: Vec<AnimationFrame> = Vec::new();
        for t in a.tracks.iter().flat_map(|t| t.iter()) {
            let skipped = t.skipped.iter().filter_map(|at| {
                let n = t.frames.partition_point(|f| f.at <= *at);
                Some((*at, t.frames.get(n.checked_sub(1)?)?))
            });
            for (at, f) in t.frames.iter().map(|f| (f.at, f)).chain(skipped) {
                let value = match (&f.value, base) {
                    (Some(v), _) => v.clone(),
                    // What is missing at the ends comes from below.
                    (None, Some(b)) if !matches!(a.kind, Kind::Script) => t.prop.of(b),
                    _ => continue,
                };
                let text = match (&t.prop, value) {
                    (Prop::Long(id), Val::Long(v)) => {
                        let mut own = base.map_or_else(Default::default, |b| (**b).clone());
                        own.set(&v);
                        color::put(&mut own, &v, f.exact.as_deref().copied());
                        if f.value.is_some() {
                            put_sides(&mut own, *id, f.sides);
                        }
                        crate::serialize::property_value(&own, id.name())
                            .map(|v| format!("{}: {v};", id.name()))
                    }
                    (Prop::Custom(n), Val::Custom(Some(v))) => {
                        Some(format!("{}: {};", shown_name(n), attr::plain(&v)))
                    }
                    _ => None,
                };
                // Without the noise of numbers with less precision.
                let at = (at * 1e6).round() / 1e6;
                let (easing, composite) = (Some(f.easing.clone()), auto(f.composite));
                let place = out.iter().position(|o| {
                    o.offset == Some(at) && o.easing == easing && o.composite == composite
                });
                let place = place.unwrap_or_else(|| {
                    out.push(AnimationFrame {
                        offset: Some(at),
                        easing,
                        composite,
                        css: String::new(),
                    });
                    out.len() - 1
                });
                let css = &mut out[place].css;
                if let Some(text) = text {
                    if !css.is_empty() {
                        css.push(' ');
                    }
                    css.push_str(&text);
                }
            }
        }
        if a.tracks.as_ref().is_none_or(|t| t.refused.is_some()) {
            for f in a.rule.iter().flat_map(|r| &r.frames) {
                out.extend(f.offsets.iter().map(|at| AnimationFrame {
                    offset: Some((f64::from(*at) * 1e6).round() / 1e6),
                    easing: Some(f.easing.clone().unwrap_or_else(|| a.easing.clone())),
                    composite: f.composite.and_then(auto),
                    css: String::new(),
                }));
            }
        }
        out.sort_by(|a, b| a.offset.unwrap_or(0.0).total_cmp(&b.offset.unwrap_or(0.0)));
        Some(out)
    }

    /// `commitStyles()`: the declarations to put into the `style` attribute,
    /// name and value, for the values the element has with this animation and
    /// those below it. Bring the styles up to date before.
    pub fn commit_styles(&self, id: AnimationId) -> Result<Vec<(Rc<str>, String)>, AnimationError> {
        let all = self.animations.as_ref().ok_or(AnimationError::Gone)?;
        let a = all.get(id)?;
        let t = all.targets.get(&a.key).ok_or(AnimationError::State)?;
        let style = self.styles.get(match t.slot {
            NONE => t.base as usize,
            slot => slot as usize,
        });
        let base = self.styles.get(t.base as usize);
        let (Some(style), Some(base)) = (style, base) else {
            return Err(AnimationError::State);
        };
        let registry = self.engine.as_ref().map(|e| &e.styler.registry);
        let by = Mixer {
            current: style.text.color,
            registry,
            em: style.text.font_size,
            keywords: allows_keywords(base),
        };
        let last = t.animations.iter().position(|i| *i == id.index);
        let mut out: Vec<(Rc<str>, String)> = Vec::new();
        for s in t.stacks.iter().filter(|s| a.affects(&s.prop)) {
            let below = Stack {
                prop: s.prop.clone(),
                by: {
                    let list = s.by.iter().copied();
                    list.filter(|b| Some(b.0 as usize) <= last).collect()
                },
            };
            match (&s.prop, fold(&all.all, &t.animations, &below, base, &by)) {
                (Prop::Long(id), Val::Long(v)) => {
                    let mut own = (**style).clone();
                    own.set(&v);
                    let sides = fold_sides(&all.all, &t.animations, &below, base);
                    put_sides(&mut own, *id, sides);
                    if let Some(text) = crate::serialize::property_value(&own, id.name()) {
                        out.push((id.name().into(), text));
                    }
                }
                (Prop::Custom(name), Val::Custom(Some(v))) => {
                    out.push((shown_name(name), attr::plain(&v).to_owned()));
                }
                _ => {}
            }
        }
        Ok(out)
    }
}

impl Animation {
    /// Ends the time of waiting for a frame.
    fn begin(&mut self, now: f64) {
        if take(&mut self.waits) {
            (self.start, self.since) = (Some(now), now);
        }
    }

    /// Runs from this time on.
    fn release(&mut self, now: f64, at: f64) {
        self.since = now;
        if self.rate == 0.0 {
            (self.start, self.hold) = (Some(now), Some(at));
        } else {
            (self.start, self.hold) = (Some(now - at / self.rate), None);
        }
    }
}

/// The rule of a script, if there is room for it, and what it takes.
fn within(rule: Rc<Keyframes>, budget: &Rc<Budget>) -> (Option<Rc<Keyframes>>, Share) {
    let mut share = Share::new(budget);
    let of = |f: &Keyframe| size_of::<Keyframe>() + 32 + f.block.bytes() + f.block.heap();
    let fits = share.try_add(rule.frames.iter().map(of).sum());
    (fits.then_some(rule), share)
}

/// The keyframes of a script as a rule.
fn script_frames(
    cx: &StyleContext,
    frames: &[AnimationFrame],
) -> Result<Rc<Keyframes>, AnimationError> {
    if frames.len() > MAX_FRAMES {
        return Err(AnimationError::Limit);
    }
    let mut at: Vec<Option<f64>> = frames.iter().map(|f| f.offset).collect();
    let mut last = 0.0;
    for o in at.iter().flatten() {
        if !(last..=1.0).contains(o) {
            return Err(AnimationError::Frames);
        }
        last = *o;
    }
    let n = at.len();
    if n > 1 && at[0].is_none() {
        at[0] = Some(0.0);
    }
    if n > 0 && at[n - 1].is_none() {
        at[n - 1] = Some(1.0);
    }
    let mut from = 0;
    for i in 1..n {
        let (Some(a), Some(b)) = (at[from], at[i]) else {
            continue;
        };
        let gaps = (i - from) as f64;
        for (k, o) in at[from + 1..i].iter_mut().enumerate() {
            *o = Some(a + (b - a) * (k + 1) as f64 / gaps);
        }
        from = i;
    }
    let blocks = parse_frames_text(frames.iter().map(|f| f.css.as_str()), cx);
    let frames = frames.iter().zip(blocks).zip(at);
    let frames = frames.map(|((f, block), at)| Keyframe {
        offsets: vec![at.unwrap_or(1.0) as f32],
        block: Rc::new(block),
        easing: Some(f.easing.clone().unwrap_or(Easing::Linear)),
        composite: f.composite,
    });
    Ok(Rc::new(Keyframes {
        name: "".into(),
        frames: frames.collect(),
    }))
}

/// Scrollbars and control parts do not animate independently.
const _: () = assert!(AnimatedPart::ALL.len() - 1 == PSEUDOS - 5);

#[test]
fn animation_slots_match_both_pseudo_groups() {
    let node = NodeId::from_index(1).unwrap();
    let [most, seldom, ..] = PseudoStyles::of(node, std::array::from_fn(|i| i as u32 + 1));
    for part in AnimatedPart::ALL.into_iter().skip(1) {
        let i = part as usize - 1;
        assert_eq!([most, seldom][i / 3].styles[i % 3], part as u32);
    }
}

#[test]
fn control_and_scrollbar_slots_are_outside_animation_parts() {
    let mut slots = [NONE; PSEUDOS];
    slots[AnimatedPart::ALL.len() - 1..].fill(42);
    let [most, seldom, controls, bars] = PseudoStyles::of(NodeId::from_index(1).unwrap(), slots);
    assert!(most.is_empty() && seldom.is_empty());
    assert_eq!(controls.styles, [42; 3]);
    assert_eq!(bars.styles, [42, 42, NONE]);
}
