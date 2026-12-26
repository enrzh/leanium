//! `AudioParam`: a value with a plan for later.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use super::nodes::{Curve, Held};

/// Frames that are computed at once.
pub(crate) const BLOCK: usize = 128;
pub(crate) type Block = [f32; BLOCK];

/// Most changes that wait in one plan.
const MAX_CHANGES: usize = 100_000;

#[derive(Clone, Debug)]
pub(crate) enum Step {
    Set(f32),
    Linear(f32),
    Exponential(f32),
    Target { to: f32, tau: f64 },
    Curve { values: Arc<Curve>, length: f64 },
}

#[derive(Debug)]
struct Change {
    at: f64,
    step: Step,
    /// What it is counted with.
    _held: Option<Held>,
}

/// Copies are there for a moment only.
impl Clone for Change {
    fn clone(&self) -> Change {
        Change { at: self.at, step: self.step.clone(), _held: None }
    }
}

impl Change {
    /// Whether nothing is left of it if `next` comes at the same time.
    fn is_replaced_by(&self, next: &Step) -> bool {
        match next {
            Step::Set(_) => !matches!(self.step, Step::Linear(_) | Step::Exponential(_)),
            Step::Target { .. } => matches!(self.step, Step::Target { tau, .. } if tau > 0.0),
            _ => false,
        }
    }
}

/// The value as script reads it: the number of its last change by script, and its bits. So
/// the thread that computes does not write an old value over a new one.
#[derive(Debug, Default)]
pub(crate) struct Shown(AtomicU64);

impl Shown {
    pub fn new(value: f32) -> Shown {
        Shown(AtomicU64::new(u64::from(value.to_bits())))
    }

    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed) as u32)
    }

    /// For script. Returns the number of the change.
    pub fn set(&self, value: f32) -> u32 {
        let turn = ((self.0.load(Ordering::Relaxed) >> 32) as u32).wrapping_add(1);
        self.0.store(u64::from(turn) << 32 | u64::from(value.to_bits()), Ordering::Relaxed);
        turn
    }

    fn note(&self, turn: u32, value: f32) {
        let old = self.0.load(Ordering::Relaxed);
        if (old >> 32) as u32 == turn {
            let new = u64::from(turn) << 32 | u64::from(value.to_bits());
            let _ = self.0.compare_exchange(old, new, Ordering::Relaxed, Ordering::Relaxed);
        }
    }
}

/// What the value was at the last change, and what goes on since then.
#[derive(Clone, Debug)]
struct Plan {
    from: f64,
    value: f32,
    going: Option<Step>,
    /// Something has been planned before, which a ramp starts from.
    begun: bool,
    changes: VecDeque<Change>,
}

fn along(values: &[f32], part: f64) -> f32 {
    let last = values.len().saturating_sub(1);
    let place = part.clamp(0.0, 1.0) * last as f64;
    let i = (place as usize).min(last);
    let (a, b) = (values.get(i).copied().unwrap_or(0.0), values.get((i + 1).min(last)).copied().unwrap_or(0.0));
    a + (b - a) * (place - i as f64) as f32
}

impl Plan {
    /// Without looking at the changes that come.
    fn rest(&self, t: f64) -> f32 {
        match &self.going {
            Some(Step::Target { to, tau }) => {
                if *tau <= 0.0 {
                    return *to;
                }
                to + (self.value - to) * (-(t - self.from).max(0.0) / tau).exp() as f32
            }
            Some(Step::Curve { values, length }) => along(values, (t - self.from) / length),
            _ => self.value,
        }
    }

    fn at(&mut self, t: f64) -> f32 {
        while let Some(change) = self.changes.pop_front_if(|c| c.at <= t) {
            let value = match &change.step {
                Step::Set(v) | Step::Linear(v) | Step::Exponential(v) => *v,
                Step::Target { .. } => self.rest(change.at),
                Step::Curve { values, .. } => values.first().copied().unwrap_or(0.0),
            };
            let going = matches!(change.step, Step::Target { .. } | Step::Curve { .. }).then_some(change.step);
            (self.from, self.value, self.going, self.begun) = (change.at, value, going, true);
        }
        if let Some(Step::Curve { values, length }) = &self.going {
            if t >= self.from + length {
                (self.from, self.value) = (self.from + length, values.last().copied().unwrap_or(0.0));
                self.going = None;
            } else {
                return self.rest(t);
            }
        }
        match self.changes.front() {
            Some(Change { at, step: Step::Linear(to), .. }) => {
                let part = ((t - self.from) / (at - self.from)).clamp(0.0, 1.0);
                self.value + (to - self.value) * part as f32
            }
            Some(Change { at, step: Step::Exponential(to), .. }) => {
                if self.value == 0.0 || (self.value < 0.0) != (*to < 0.0) {
                    return self.value;
                }
                let part = ((t - self.from) / (at - self.from)).clamp(0.0, 1.0);
                (f64::from(self.value) * (f64::from(*to) / f64::from(self.value)).powf(part)) as f32
            }
            _ => self.rest(t),
        }
    }

    /// Whether the value stays until then.
    fn is_still(&self, until: f64) -> bool {
        self.going.is_none()
            && self.changes.front().is_none_or(|c| c.at > until && !matches!(c.step, Step::Linear(_) | Step::Exponential(_)))
    }
}

/// One of a node, on the thread that computes.
#[derive(Debug)]
pub(crate) struct Param {
    plan: Plan,
    min: f32,
    max: f32,
    /// One value for each block.
    pub is_slow: bool,
    shown: Arc<Shown>,
    turn: u32,
    /// What is added: places of nodes, and their outputs.
    pub inputs: Vec<(usize, u32)>,
    pub values: Block,
    /// All of `values` are the same.
    pub is_constant: bool,
}

impl Param {
    pub fn new(shown: Arc<Shown>, min: f32, max: f32, is_slow: bool) -> Param {
        let value = shown.get();
        let plan = Plan { from: 0.0, value, going: None, begun: false, changes: VecDeque::new() };
        Param { plan, min, max, is_slow, shown, turn: 0, inputs: Vec::new(), values: [value; BLOCK], is_constant: true }
    }

    pub fn first(&self) -> f32 {
        self.values[0]
    }

    /// Script has set the value.
    pub fn set(&mut self, value: f32, now: f64, turn: u32, held: Option<Held>) {
        self.turn = turn;
        self.add(now, Step::Set(value), now, held);
    }

    pub fn add(&mut self, at: f64, step: Step, now: f64, held: Option<Held>) {
        let plan = &mut self.plan;
        let mut place = plan.changes.partition_point(|c| c.at <= at);
        // While the time stands still, a page may go on changing the same.
        while let Some(last) = place.checked_sub(1).filter(|i| plan.changes[*i].at == at && plan.changes[*i].is_replaced_by(&step)) {
            plan.changes.remove(last);
            place = last;
            plan.begun = true;
        }
        if plan.changes.len() >= MAX_CHANGES {
            return;
        }
        // A ramp without anything before it starts now.
        if !plan.begun && plan.changes.is_empty() && matches!(step, Step::Linear(_) | Step::Exponential(_)) {
            (plan.from, plan.begun) = (now, true);
        }
        plan.changes.insert(place, Change { at, step, _held: held });
    }

    /// Forgets what comes from `at` on. With `holds`, the value stays as it is then.
    pub fn cancel(&mut self, at: f64, holds: bool) {
        let mut then = self.plan.clone();
        let next = self.plan.changes.iter().find(|c| c.at > at).map(|c| c.step.clone());
        let is_curve = |p: &Plan| matches!(&p.going, Some(Step::Curve { length, .. }) if at < p.from + length);
        if holds {
            let value = then.at(at);
            self.plan.changes.retain(|c| c.at <= at);
            match next {
                Some(Step::Linear(_)) if !is_curve(&then) => self.add(at, Step::Linear(value), at, None),
                Some(Step::Exponential(_)) if !is_curve(&then) => self.add(at, Step::Exponential(value), at, None),
                _ if then.going.is_some() => self.add(at, Step::Set(value), at, None),
                _ => {}
            }
        } else {
            self.plan.changes.retain(|c| {
                let end = c.at + if let Step::Curve { length, .. } = &c.step { *length } else { 0.0 };
                c.at < at && end <= at.max(c.at)
            });
            if self.plan.from <= at && is_curve(&self.plan) {
                self.plan.value = self.plan.rest(at);
                self.plan.going = None;
            }
        }
    }

    /// Computes the values of the block at `t`, with `added` from the inputs.
    pub fn run(&mut self, t: f64, frame: f64, added: Option<&Block>) {
        let end = t + frame * (BLOCK - 1) as f64;
        let own = self.plan.at(t);
        self.is_constant = self.is_slow || (added.is_none() && self.plan.is_still(end));
        self.shown.note(self.turn, own.clamp(self.min, self.max));
        let whole = |own: f32, more: f32| {
            let sum = own + more;
            if sum.is_nan() { 0.0 } else { sum.clamp(self.min, self.max) }
        };
        if self.is_constant {
            self.values = [whole(own, added.map_or(0.0, |a| a[0])); BLOCK];
            return;
        }
        let mut values = [0.0; BLOCK];
        for (i, value) in values.iter_mut().enumerate() {
            *value = whole(self.plan.at(t + frame * i as f64), added.map_or(0.0, |a| a[i]));
        }
        self.values = values;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn param(value: f32) -> Param {
        Param::new(Arc::new(Shown::new(value)), f32::MIN, f32::MAX, false)
    }

    fn near(a: f32, b: f32) {
        assert!((a - b).abs() < 1e-4, "{a} {b}");
    }

    #[test]
    fn a_plan_is_followed() {
        let mut p = param(1.0);
        p.add(1.0, Step::Set(0.0), 0.0, None);
        p.add(2.0, Step::Linear(10.0), 0.0, None);
        p.add(3.0, Step::Exponential(1000.0), 0.0, None);
        p.add(4.0, Step::Target { to: 0.0, tau: 1.0 }, 0.0, None);
        p.add(6.0, Step::Curve { values: Curve::take(&Arc::default(), vec![0.0, 1.0, 5.0]).unwrap(), length: 2.0 }, 0.0, None);
        for (t, value) in [(0.5, 1.0), (1.0, 0.0), (1.5, 5.0), (2.5, 100.0), (3.5, 1000.0), (5.0, 367.8794), (6.5, 0.5), (7.5, 3.0), (9.0, 5.0)] {
            near(p.plan.at(t), value);
        }
    }

    #[test]
    fn a_plan_can_be_cancelled() {
        let mut p = param(0.0);
        // The first ramp starts when it is planned.
        p.add(3.0, Step::Linear(2.0), 1.0, None);
        near(p.plan.at(2.0), 1.0);
        p.cancel(2.5, true);
        near(p.plan.at(2.25), 1.25);
        near(p.plan.at(9.0), 1.5);
        p.add(10.0, Step::Set(7.0), 9.0, None);
        p.cancel(9.5, false);
        near(p.plan.at(11.0), 1.5);
    }

    #[test]
    fn what_is_changed_while_the_time_stands_still_does_not_grow() {
        let all = Arc::default();
        let mut p = param(1.0);
        for i in 0..1000 {
            p.set(i as f32, 0.0, i, Held::small(&all));
            p.add(0.0, Step::Target { to: 5.0, tau: 1.0 }, 0.0, Held::small(&all));
            p.add(0.0, Step::Target { to: i as f32 + 1.0, tau: 1.0 }, 0.0, Held::small(&all));
        }
        assert_eq!(p.plan.changes.len(), 2);
        near(p.plan.at(0.0), 999.0);
        near(p.plan.at(100.0), 1000.0);
        assert_eq!(all.load(Ordering::Relaxed), 0);
        // A ramp that ends then is something else.
        p.add(102.0, Step::Linear(3.0), 100.0, None);
        p.add(102.0, Step::Set(7.0), 100.0, None);
        assert_eq!(p.plan.changes.len(), 2);
    }

    #[test]
    fn a_new_value_is_not_written_over() {
        let mut p = param(1.0);
        let shown = p.shown.clone();
        let turn = shown.set(5.0);
        p.run(0.0, 0.001, None);
        assert_eq!(shown.get(), 5.0);
        p.set(5.0, 0.2, turn, None);
        p.add(0.2, Step::Linear(6.0), 0.2, None);
        p.run(1.0, 0.001, None);
        assert!(p.is_constant);
        assert_eq!((p.first(), shown.get()), (6.0, 6.0));
    }
}
