//! Web Animations: what scripts say to the animations of `lean_style`.
//!
//! Both sides have a clock of their own and other names for an animation. Here
//! one becomes the other, for pages in a window and for those that are only
//! captured.

use std::collections::HashMap;

use lean_dom::{Document, NodeId};
use lean_js as js;
use lean_js::{AnimationNumber, DomView};
use lean_layout::Change;
use lean_style::{
    AnimatedPart, AnimationDirection, AnimationEventKind, AnimationFill, AnimationFrame, AnimationId, AnimationSource,
    Composite, Damage, DeclarationCheck, Easing, EffectTiming, PlayState, RestyleResult, SheetSet, StyleContext, StyleMap,
    Tick,
};

use crate::incremental::for_layout;

/// What scripts know of the animations of a document.
#[derive(Default)]
pub(crate) struct Scripted {
    /// Script has asked for animations.
    pub is_on: bool,
    /// See [`Scripted::new`].
    pub zero: f64,
    ids: HashMap<AnimationNumber, AnimationId>,
    numbers: HashMap<AnimationId, AnimationNumber>,
    last: AnimationNumber,
    /// How many there may be before those that are gone are looked for.
    prune: usize,
}

/// What moves in a page that is only captured: for tests that say when they are
/// done. Others are shown as if no time went by.
#[derive(Default)]
pub(crate) struct Captured {
    pub is_on: bool,
    /// The time of the page, with what was skipped.
    pub now: f64,
    pub web: Scripted,
    /// The time for which the styles are right.
    whole: Option<f64>,
    tick: Tick,
    events: Vec<lean_style::AnimationEvent>,
}

impl Captured {
    /// The context for that time.
    pub fn at(&self, cx: &StyleContext<'static>) -> StyleContext<'static> {
        StyleContext { now: self.is_on.then_some(self.now), ..cx.clone() }
    }

    /// Time goes on for what moves with the frames of a window only: what a
    /// script has begun is still there for the next one.
    pub fn follow(&mut self, now: f64) {
        if now >= self.now + 1000.0 / 60.0 {
            self.now = now;
        }
    }

    /// Goes to the time that scripts have now.
    pub fn go_to(&mut self, dom: &DomView) {
        if let Some(time) = dom.timeline().filter(|_| self.web.is_on) {
            self.now = time;
        }
    }

    /// Script has done something to animations.
    pub fn stir(&mut self) {
        self.whole = None;
    }

    fn has_moves(&self, styles: &StyleMap) -> bool {
        // Script may have just taken the last of it away.
        styles.has_animations() || self.web.is_on && self.whole.is_none()
    }

    /// Whether [`tick`](Self::tick) has something to do.
    pub fn is_behind(&self, styles: Option<&StyleMap>) -> bool {
        self.is_on && self.whole != Some(self.now) && styles.is_some_and(|s| self.has_moves(s))
    }

    /// Moves everything to the time of `cx`. Returns what that means for the
    /// layout, `None` for a new one.
    pub fn tick(&mut self, styles: &mut StyleMap, doc: &Document, cx: &StyleContext, sheets: &SheetSet) -> Option<Vec<Change>> {
        self.whole = cx.now;
        styles.set_iteration_events(true);
        styles.tick(doc, cx, sheets, &[], &|_, _| true, &mut self.tick);
        self.events.append(&mut self.tick.events);
        let mut changed = std::mem::take(&mut self.tick.changed);
        changed.extend(self.tick.composited.drain(..).map(|c| (c.node, Damage::Repaint)));
        let result = RestyleResult { changed, full: self.tick.full, silent: self.tick.silent, ..Default::default() };
        for_layout(doc, styles, &[], &result, &[])
    }

    /// Whether something will move or has something to tell.
    pub fn goes_on(&self, styles: Option<&StyleMap>, cx: &StyleContext<'static>) -> bool {
        self.is_on && (!self.events.is_empty() || styles.is_some_and(|s| self.has_moves(s) && s.next_tick(&self.at(cx), &|_, _| true).is_some()))
    }

    /// What to tell scripts in this frame, if there is a reason to.
    pub fn take_events(&mut self, styles: Option<&StyleMap>, cx: &StyleContext<'static>) -> Option<Vec<js::AnimationEvent>> {
        let cx = self.at(cx);
        let events = self.web.events(styles, &cx, std::mem::take(&mut self.events));
        (self.is_on && (self.web.is_on || !events.is_empty())).then_some(events)
    }
}

/// `element.style` and keyframes ask this.
pub(crate) fn css_value(property: &str, value: &str) -> js::CssValue {
    match lean_style::check_declaration(property, value) {
        DeclarationCheck::Unchecked => js::CssValue::Unchecked,
        DeclarationCheck::Invalid => js::CssValue::Invalid,
        DeclarationCheck::Valid(v) => js::CssValue::Valid(v),
    }
}

fn part_of(pseudo: &str) -> Option<AnimatedPart> {
    Some(match pseudo.strip_prefix(':').map(|p| p.strip_prefix(':').unwrap_or(p)) {
        None if pseudo.is_empty() => AnimatedPart::Element,
        Some("before") => AnimatedPart::Before,
        Some("after") => AnimatedPart::After,
        Some("marker") => AnimatedPart::Marker,
        Some("backdrop") => AnimatedPart::Backdrop,
        Some("first-letter") => AnimatedPart::FirstLetter,
        Some("first-line") => AnimatedPart::FirstLine,
        _ => return None,
    })
}

fn blend(c: js::AnimationComposite) -> Composite {
    match c {
        js::AnimationComposite::Replace => Composite::Replace,
        js::AnimationComposite::Add => Composite::Add,
        js::AnimationComposite::Accumulate => Composite::Accumulate,
    }
}

fn easing(text: &str) -> Easing {
    Easing::parse(text).unwrap_or(Easing::Linear)
}

fn frames_of(keyframes: Vec<js::AnimationKeyframe>) -> Vec<AnimationFrame> {
    let one = |k: js::AnimationKeyframe| AnimationFrame {
        offset: Some(k.offset),
        easing: Some(easing(&k.easing)),
        composite: k.composite.map(blend),
        css: k.css,
    };
    keyframes.into_iter().map(one).collect()
}

fn effect(t: &js::AnimationTiming) -> EffectTiming {
    EffectTiming {
        delay: t.delay,
        end_delay: t.end_delay,
        duration: t.duration,
        iterations: t.iterations,
        iteration_start: t.iteration_start,
        direction: match t.direction {
            js::AnimationDirection::Normal => AnimationDirection::Normal,
            js::AnimationDirection::Reverse => AnimationDirection::Reverse,
            js::AnimationDirection::Alternate => AnimationDirection::Alternate,
            js::AnimationDirection::AlternateReverse => AnimationDirection::AlternateReverse,
        },
        fill: match t.fill {
            js::AnimationFill::None => AnimationFill::None,
            js::AnimationFill::Forwards => AnimationFill::Forwards,
            js::AnimationFill::Backwards => AnimationFill::Backwards,
            js::AnimationFill::Both => AnimationFill::Both,
        },
        easing: easing(&t.easing),
        accumulate: t.accumulate,
    }
}

fn timing(t: &EffectTiming) -> js::AnimationTiming {
    js::AnimationTiming {
        delay: t.delay,
        end_delay: t.end_delay,
        duration: t.duration,
        iterations: t.iterations,
        iteration_start: t.iteration_start,
        direction: match t.direction {
            AnimationDirection::Normal => js::AnimationDirection::Normal,
            AnimationDirection::Reverse => js::AnimationDirection::Reverse,
            AnimationDirection::Alternate => js::AnimationDirection::Alternate,
            AnimationDirection::AlternateReverse => js::AnimationDirection::AlternateReverse,
        },
        fill: match t.fill {
            AnimationFill::None => js::AnimationFill::None,
            AnimationFill::Forwards => js::AnimationFill::Forwards,
            AnimationFill::Backwards => js::AnimationFill::Backwards,
            AnimationFill::Both => js::AnimationFill::Both,
        },
        easing: t.easing.to_string(),
        accumulate: t.accumulate,
    }
}

impl Scripted {
    /// `zero` is the time of styles at which the clock of scripts was 0.
    pub fn new(zero: f64) -> Scripted {
        Scripted { zero, ..Scripted::default() }
    }

    fn number(&mut self, styles: &StyleMap, cx: &StyleContext, id: AnimationId) -> AnimationNumber {
        if let Some(n) = self.numbers.get(&id) {
            return *n;
        }
        if self.ids.len() >= self.prune.max(256) {
            self.ids.retain(|_, id| styles.animation(cx, *id).is_some());
            let ids = &self.ids;
            self.numbers.retain(|_, n| ids.contains_key(n));
            self.prune = 2 * self.ids.len();
        }
        self.last += 1;
        self.ids.insert(self.last, id);
        self.numbers.insert(id, self.last);
        self.last
    }

    pub fn follow(
        &self,
        styles: &mut StyleMap,
        n: AnimationNumber,
        node: NodeId,
        line: lean_style::Line,
        start: f64,
    ) {
        if let Some(id) = self.ids.get(&n) {
            styles.follow_timeline(*id, node, line, start);
        }
    }

    /// Script starts one.
    pub fn animate(&mut self, styles: &mut StyleMap, cx: &StyleContext, r: js::AnimationRequest) -> Option<AnimationNumber> {
        let part = part_of(&r.pseudo)?;
        let id = styles.animate(cx, r.node, part, &frames_of(r.keyframes), effect(&r.timing), blend(r.composite)).ok()?;
        self.set(styles, cx, id, r.clock);
        Some(self.number(styles, cx, id))
    }

    fn set(&self, styles: &mut StyleMap, cx: &StyleContext, id: AnimationId, clock: js::AnimationClock) {
        // One that is gone by now does not mind.
        let _ = styles.set_animation_rate(cx, id, clock.rate);
        let _ = styles.set_animation_start(cx, id, clock.start.map(|t| t + self.zero));
        if let (None, Some(at)) = (clock.start, clock.hold) {
            let _ = styles.seek_animation(cx, id, at);
        }
        // Scripts have their clock in tenths of a millisecond: a start they
        // counted back from it, as `finish()` does, may fall short of the end
        // by half of one.
        const SHORT: f64 = 0.051;
        let (Some(_), Some(now), Some(a)) = (clock.start, cx.now, styles.animation(cx, id)) else { return };
        let Some(time) = a.current_time else { return };
        let end = if clock.rate > 0.0 { a.timing.end_time() } else { 0.0 };
        let left = if clock.rate > 0.0 { end - time } else { time };
        if clock.rate != 0.0 && left > 0.0 && left < SHORT {
            let _ = styles.set_animation_start(cx, id, Some(now - end / clock.rate));
        }
    }

    pub fn set_clock(&self, styles: &mut StyleMap, cx: &StyleContext, n: AnimationNumber, clock: js::AnimationClock) {
        if let Some(id) = self.ids.get(&n) {
            self.set(styles, cx, *id, clock);
        }
    }

    pub fn set_timing(&self, styles: &mut StyleMap, cx: &StyleContext, n: AnimationNumber, t: &js::AnimationTiming) {
        if let Some(id) = self.ids.get(&n) {
            let _ = styles.set_animation_timing(cx, *id, effect(t));
        }
    }

    pub fn set_keyframes(
        &self,
        styles: &mut StyleMap,
        cx: &StyleContext,
        n: AnimationNumber,
        keyframes: Vec<js::AnimationKeyframe>,
        composite: js::AnimationComposite,
    ) {
        if let Some(id) = self.ids.get(&n) {
            let _ = styles.set_animation_frames(cx, *id, &frames_of(keyframes), blend(composite));
        }
    }

    pub fn keyframes(&self, styles: &StyleMap, n: AnimationNumber) -> Vec<js::AnimationKeyframe> {
        let frames = self.ids.get(&n).and_then(|id| styles.animation_frames(*id)).unwrap_or_default();
        let one = |f: AnimationFrame| js::AnimationKeyframe {
            offset: f.offset.unwrap_or(0.0),
            easing: f.easing.unwrap_or(Easing::Linear).to_string(),
            composite: f.composite.map(|c| match c {
                Composite::Replace => js::AnimationComposite::Replace,
                Composite::Add => js::AnimationComposite::Add,
                Composite::Accumulate => js::AnimationComposite::Accumulate,
            }),
            css: f.css,
        };
        frames.into_iter().map(one).collect()
    }

    pub fn info(&self, styles: &StyleMap, cx: &StyleContext, n: AnimationNumber) -> Option<js::AnimationInfo> {
        let a = styles.animation(cx, *self.ids.get(&n)?)?;
        Some(js::AnimationInfo {
            node: a.node,
            pseudo: a.part.as_str().to_owned(),
            source: match a.source {
                AnimationSource::Script => js::AnimationSource::Script,
                AnimationSource::Animation(name) => js::AnimationSource::Animation(name.to_string()),
                AnimationSource::Transition(name) => js::AnimationSource::Transition(name.to_string()),
            },
            state: match a.state {
                PlayState::Idle => js::AnimationPlayState::Idle,
                PlayState::Running => js::AnimationPlayState::Running,
                PlayState::Paused => js::AnimationPlayState::Paused,
                PlayState::Finished => js::AnimationPlayState::Finished,
            },
            // One that waits for its first frame has no start yet.
            start: if a.pending { None } else { a.start_time.map(|t| t - self.zero) },
            pending: a.pending,
            current: a.current_time,
            rate: a.rate,
            timing: timing(&a.timing),
        })
    }

    /// The styles have to be up to date.
    pub fn list(
        &mut self,
        styles: &mut StyleMap,
        doc: &Document,
        cx: &StyleContext,
        node: Option<NodeId>,
        below: bool,
    ) -> Vec<AnimationNumber> {
        let all = styles.animations(doc, cx, node, below);
        all.into_iter().map(|id| self.number(styles, cx, id)).collect()
    }

    /// The styles have to be up to date.
    pub fn commit(&self, styles: &StyleMap, n: AnimationNumber) -> Option<Vec<(String, String)>> {
        let all = styles.commit_styles(*self.ids.get(&n)?).ok()?;
        Some(all.into_iter().map(|(name, value)| (name.to_string(), value)).collect())
    }

    pub fn persist(&self, styles: &mut StyleMap, cx: &StyleContext, n: AnimationNumber) {
        if let Some(id) = self.ids.get(&n) {
            let _ = styles.persist_animation(cx, *id);
        }
    }

    pub fn drop(&mut self, styles: &mut StyleMap, cx: &StyleContext, n: AnimationNumber) {
        if let Some(id) = self.ids.remove(&n) {
            self.numbers.remove(&id);
            let _ = styles.cancel_animation(cx, id);
            styles.forget_animation(cx, id);
        }
    }

    /// Events as scripts are to hear of them. Without an `Animation` object in
    /// the page, those are left out that only such ones get.
    pub fn events(&mut self, styles: Option<&StyleMap>, cx: &StyleContext, all: Vec<lean_style::AnimationEvent>) -> Vec<js::AnimationEvent> {
        let mut out = Vec::with_capacity(all.len());
        for e in all {
            use js::AnimationEventKind as Kind;
            let kind = match e.kind {
                AnimationEventKind::TransitionRun => Kind::TransitionRun,
                AnimationEventKind::TransitionStart => Kind::TransitionStart,
                AnimationEventKind::TransitionEnd => Kind::TransitionEnd,
                AnimationEventKind::TransitionCancel => Kind::TransitionCancel,
                AnimationEventKind::AnimationStart => Kind::AnimationStart,
                AnimationEventKind::AnimationIteration => Kind::AnimationIteration,
                AnimationEventKind::AnimationEnd => Kind::AnimationEnd,
                AnimationEventKind::AnimationCancel => Kind::AnimationCancel,
                AnimationEventKind::Finish => Kind::Finish,
                AnimationEventKind::Cancel => Kind::Cancel,
                AnimationEventKind::Remove => Kind::Remove,
            };
            let is_plain = !matches!(kind, Kind::Finish | Kind::Cancel | Kind::Remove);
            let known = self.numbers.get(&e.animation).copied();
            let animation = match (known, styles) {
                (Some(n), _) => n,
                // Nobody has an object for it, and nobody will know its number.
                (None, _) if !is_plain => continue,
                (None, Some(styles)) if self.is_on && styles.animation(cx, e.animation).is_some() => self.number(styles, cx, e.animation),
                _ => 0,
            };
            out.push(js::AnimationEvent {
                kind,
                animation,
                node: e.node,
                pseudo: e.part.as_str().to_owned(),
                name: e.name.to_string(),
                elapsed: e.elapsed,
            });
        }
        out
    }
}
