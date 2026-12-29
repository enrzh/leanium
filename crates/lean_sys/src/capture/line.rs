//! Sound of others that is to be heard soon: what comes over a connection, or of a microphone. A
//! [`Speaker`](crate::sound::Speaker) has a store that is too long for a talk. While a microphone is on with
//! its echo taken out, the same unit of the system plays this, so that it does not come back; else one of
//! its own does, as long as there is a [`Line`].

use std::collections::VecDeque;
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use super::{lock, RATE};
use crate::current_job;
use crate::sound::{is_muted, note};

/// Samples that wait before a line begins, and at most: 40 and 200 ms.
const START: usize = RATE as usize / 25;
const MOST: usize = RATE as usize / 5;
/// Louder than that is heard.
const SILENT: f32 = 0.001;
const OFTEN: Duration = Duration::from_millis(250);

#[derive(Default)]
struct State {
    waiting: VecDeque<f32>,
    /// Else it collects some first.
    flows: bool,
    noted: Option<Instant>,
}

struct Shared {
    job: u64,
    state: Mutex<State>,
}

/// Something that is played, of the job that has made it: see [`sound`](crate::sound).
pub struct Line(Option<Arc<Shared>>);

static LINES: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());
/// The microphone that plays them, by a number of its own; 0 if none does.
#[cfg(target_os = "macos")]
pub(super) static PLAYS: AtomicU64 = AtomicU64::new(0);

#[cfg(target_os = "macos")]
static OUTPUT: Mutex<Option<super::voice::Unit>> = Mutex::new(None);

/// Turns the unit of the lines on or off, as is right now. May wait for the system.
pub(super) fn settle() {
    #[cfg(target_os = "macos")]
    if !super::is_made_up() {
        let mut output = lock(&OUTPUT);
        let needed = PLAYS.load(Ordering::Acquire) == 0 && lock(&LINES).iter().any(|l| l.strong_count() > 0);
        if needed != output.is_some() {
            *output = if needed { super::voice::Unit::output() } else { None };
        }
    }
}

impl Line {
    fn new() -> Line {
        let shared = Arc::new(Shared { job: current_job(), state: Mutex::default() });
        let mut lines = lock(&LINES);
        lines.retain(|l| l.strong_count() > 0);
        lines.push(Arc::downgrade(&shared));
        Line(Some(shared))
    }

    /// A new one, silent. May wait for the system.
    pub fn open() -> Line {
        let line = Line::new();
        settle();
        line
    }

    /// Adds samples of one channel, [`RATE`](super::RATE) a second, at a volume between 0 and 1.
    pub fn put(&self, samples: &[f32], volume: f32) {
        let Some(shared) = &self.0 else { return };
        let volume = if is_muted(shared.job) { 0.0 } else { volume.clamp(0.0, 1.0) };
        let mut state = lock(&shared.state);
        state.waiting.extend(samples.iter().map(|s| s * volume));
        if state.waiting.len() > MOST {
            // Clocks differ: it must not fall behind for good.
            let old = state.waiting.len() - START;
            state.waiting.drain(..old);
        }
        let now = Instant::now();
        let is_due = state.noted.is_none_or(|at| now.saturating_duration_since(at) >= OFTEN);
        if is_due && volume > 0.0 && samples.iter().any(|s| s.abs() * volume > SILENT) {
            state.noted = Some(now);
            drop(state);
            note(shared.job, now);
        }
    }

    /// Samples that wait.
    pub fn waits(&self) -> usize {
        self.0.as_ref().map_or(0, |shared| lock(&shared.state).waiting.len())
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        self.0 = None;
        settle();
    }
}

/// Adds up what the lines have.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn mix(into: &mut [f32]) {
    into.fill(0.0);
    for line in lock(&LINES).iter().filter_map(Weak::upgrade) {
        let mut state = lock(&line.state);
        let State { waiting, flows, .. } = &mut *state;
        *flows = *flows || waiting.len() >= START;
        if !*flows {
            continue;
        }
        let count = waiting.len().min(into.len());
        for (to, sample) in into.iter_mut().zip(waiting.drain(..count)) {
            *to = (*to + sample).clamp(-1.0, 1.0);
        }
        *flows = count == into.len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_added_up_and_never_grow() {
        // Without a unit of the system.
        let (one, two) = (Line::new(), Line::new());
        one.put(&[0.5; START], 1.0);
        two.put(&[0.5; START - 1], 0.5);
        let mut into = [9.0; 4];
        mix(&mut into);
        assert_eq!(into, [0.5; 4], "the other one collects");
        two.put(&[0.5], 0.5);
        mix(&mut into);
        assert_eq!(into, [0.75; 4]);
        one.put(&[0.1; MOST], 1.0);
        assert_eq!(one.waits(), START);
        let mut all = vec![0.0; START + 1];
        mix(&mut all);
        assert_eq!((one.waits(), all.last()), (0, Some(&0.0)));
        for line in [one, two] {
            let mut line = line;
            line.0 = None;
            std::mem::forget(line);
        }
    }
}
