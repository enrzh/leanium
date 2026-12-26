//! When an animation is where (Web Animations 1, "Timing model").

use crate::easing::Easing;
use crate::motion::{finite_count, finite_time, AnimationDirection, AnimationFill};

/// The timing of an effect, as in `EffectTiming` of the Web Animations API.
/// Times are in ms.
#[derive(Clone, Debug, PartialEq)]
pub struct EffectTiming {
    /// Before it starts; may be negative.
    pub delay: f64,
    /// After it ended, until the animation is finished.
    pub end_delay: f64,
    /// Of one iteration; not negative.
    pub duration: f64,
    /// How often it runs; not negative, may be infinite.
    pub iterations: f64,
    /// Where it starts, in iterations; not negative.
    pub iteration_start: f64,
    /// Which way it runs.
    pub direction: AnimationDirection,
    /// What holds before and after it. `auto` is the same as `none`.
    pub fill: AnimationFill,
    /// For the progress of a whole iteration.
    pub easing: Easing,
    /// `iterationComposite: 'accumulate'`: each iteration goes on from where
    /// the one before ended.
    pub accumulate: bool,
}

impl Default for EffectTiming {
    /// The defaults of the Web Animations API.
    fn default() -> Self {
        EffectTiming {
            delay: 0.0,
            end_delay: 0.0,
            duration: 0.0,
            iterations: 1.0,
            iteration_start: 0.0,
            direction: AnimationDirection::Normal,
            fill: AnimationFill::None,
            easing: Easing::Linear,
            accumulate: false,
        }
    }
}

/// Where the time of an animation is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AnimationPhase {
    /// It has no time: cancelled or not started.
    Idle,
    /// In the delay.
    Before,
    /// Running or paused on the way.
    Active,
    /// It is over.
    After,
}

/// The state of an effect at a time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Moment {
    /// Before, on the way or after.
    pub phase: AnimationPhase,
    /// How far it is between its keyframes, after the easing of the whole
    /// effect. `None` if it has no effect now.
    pub progress: Option<f64>,
    /// The number of the iteration, from 0; infinite after endless ones.
    pub iteration: f64,
    /// The progress before easing, and whether it goes up with time.
    pub(crate) linear: f64,
    pub(crate) forward: bool,
}

impl Moment {
    pub(crate) const IDLE: Moment = Moment {
        phase: AnimationPhase::Idle,
        progress: None,
        iteration: 0.0,
        linear: 0.0,
        forward: true,
    };
}

impl EffectTiming {
    /// With all numbers in ranges that can be computed with.
    pub(crate) fn checked(mut self) -> Self {
        self.delay = finite_time(self.delay);
        self.end_delay = finite_time(self.end_delay);
        self.duration = finite_time(self.duration).max(0.0);
        self.iterations = finite_count(self.iterations);
        self.iteration_start = match finite_count(self.iteration_start) {
            v if v.is_infinite() => 0.0,
            v => v,
        };
        self
    }

    /// The same for one that goes along with something else than the clock: without a
    /// duration it takes the whole range, and it has to have an end.
    pub(crate) fn for_a_line(mut self) -> Self {
        /// Any number will do, as only its parts count.
        const WHOLE: f64 = 1000.0;
        if self.iterations.is_infinite() {
            self.iterations = 1.0;
        }
        if self.duration <= 0.0 {
            (self.delay, self.end_delay) = (0.0, 0.0);
            self.duration = WHOLE / self.iterations.max(1e-3);
        }
        self
    }

    /// How long the active phase is; may be infinite.
    pub fn active_duration(&self) -> f64 {
        match self.duration == 0.0 || self.iterations == 0.0 {
            true => 0.0,
            false => self.duration * self.iterations,
        }
    }

    /// When it is over, with the delays.
    pub fn end_time(&self) -> f64 {
        (self.delay + self.active_duration() + self.end_delay).max(0.0)
    }

    /// Start and end of the active phase.
    pub(crate) fn bounds(&self) -> (f64, f64) {
        let end = self.end_time();
        let from = self.delay.min(end).max(0.0);
        let to = (self.delay + self.active_duration()).min(end).max(0.0);
        (from, to)
    }

    /// The state at a time of the animation.
    pub fn at(&self, time: f64, rate: f64) -> Moment {
        use AnimationPhase::*;
        let (from, to) = self.bounds();
        let phase = match () {
            _ if time < from || rate < 0.0 && time == from => Before,
            _ if time > to || rate >= 0.0 && time == to => After,
            _ => Active,
        };
        let active = self.active_duration();
        let fills = |a| self.fill == a || self.fill == AnimationFill::Both;
        let shown = match phase {
            Before => fills(AnimationFill::Backwards),
            After => fills(AnimationFill::Forwards),
            _ => true,
        };
        let own = match phase {
            Before => (time - self.delay).max(0.0),
            After => (time - self.delay).min(active).max(0.0),
            _ => time - self.delay,
        };
        let mut overall = match self.duration == 0.0 {
            true if phase == Before => 0.0,
            true => self.iterations,
            false => own / self.duration,
        };
        overall += self.iteration_start;
        let mut simple = match overall.is_infinite() {
            true => self.iteration_start % 1.0,
            false => overall % 1.0,
        };
        if simple == 0.0
            && matches!(phase, Active | After)
            && own == active
            && self.iterations != 0.0
        {
            simple = 1.0;
        }
        let iteration = match () {
            _ if phase == After && self.iterations.is_infinite() => f64::INFINITY,
            _ if simple == 1.0 => (overall.floor() - 1.0).max(0.0),
            _ => overall.floor(),
        };
        let forward = match self.direction {
            AnimationDirection::Normal => true,
            AnimationDirection::Reverse => false,
            d => {
                let odd = iteration.is_finite() && iteration % 2.0 == 1.0;
                odd == (d == AnimationDirection::AlternateReverse)
            }
        };
        let linear = if forward { simple } else { 1.0 - simple };
        let before = phase == Before && forward || phase == After && !forward;
        Moment {
            phase,
            progress: shown.then(|| self.easing.at(linear, before)),
            iteration,
            linear,
            forward,
        }
    }
}
