//! Whose sound it is. Everything that is heard goes through a [`Speaker`], which belongs to the
//! job of the thread that has opened it (see [`current_job`]), and so to a page. So the browser
//! knows which page is heard, by what it plays and not by what it says, and can silence it.
//!
//! Nothing runs for this: whoever plays notes it, and [`watch`] tells when a page begins.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::audio::{Output, Samples};
use crate::current_job;

/// A page counts as heard for so long after its last sound: there are short silences.
const STAYS: Duration = Duration::from_secs(2);
/// A speaker says at most so often that it is heard.
const OFTEN: Duration = Duration::from_millis(250);
/// What is not louder than this nobody hears, a thousandth of the most.
const SILENT: u16 = 32;

#[derive(Default)]
struct Line {
    /// How many want it to be silent.
    mutes: u32,
    heard: Option<Instant>,
}

impl Line {
    fn is_heard(&self, now: Instant) -> bool {
        self.heard.is_some_and(|at| now < at + STAYS)
    }
}

type Wake = Arc<dyn Fn() + Send + Sync>;

static LINES: Mutex<BTreeMap<u64, Line>> = Mutex::new(BTreeMap::new());
static WAKE: Mutex<Option<Wake>> = Mutex::new(None);

fn lines() -> MutexGuard<'static, BTreeMap<u64, Line>> {
    LINES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Calls this whenever a job begins to be heard, on the thread that plays. The last one counts.
pub fn watch(wake: Arc<dyn Fn() + Send + Sync>) {
    *WAKE.lock().unwrap_or_else(PoisonError::into_inner) = Some(wake);
}

/// Silences a job, or lets it be heard again: it is silent until all who wanted that have
/// taken it back. It plays on, and still counts as heard.
pub fn mute(job: u64, on: bool) {
    let mut lines = lines();
    let line = lines.entry(job).or_default();
    line.mutes = if on { line.mutes.saturating_add(1) } else { line.mutes.saturating_sub(1) };
    let now = Instant::now();
    lines.retain(|_, l| l.mutes > 0 || l.is_heard(now));
}

/// Whether a job is silenced.
pub fn is_muted(job: u64) -> bool {
    lines().get(&job).is_some_and(|l| l.mutes > 0)
}

/// Until when a job counts as heard, if nothing more comes.
pub fn heard_until(job: u64) -> Option<Instant> {
    lines().get(&job).and_then(|l| l.heard).map(|at| at + STAYS)
}

/// Something of this job is played now.
pub fn note(job: u64, now: Instant) {
    if job == 0 {
        return;
    }
    let begins = {
        let mut lines = lines();
        let begins = !lines.get(&job).is_some_and(|l| l.is_heard(now));
        if begins {
            // Those that are over go when another one begins.
            lines.retain(|_, l| l.mutes > 0 || l.is_heard(now));
        }
        lines.entry(job).or_default().heard = Some(now);
        begins
    };
    let wake = WAKE.lock().unwrap_or_else(PoisonError::into_inner).clone();
    if let Some(wake) = wake.filter(|_| begins) {
        wake();
    }
}

/// Looks at samples on their way.
struct Ear<'a> {
    from: &'a mut dyn Samples,
    loud: bool,
}

impl Samples for Ear<'_> {
    fn channels(&self) -> u32 {
        self.from.channels()
    }

    fn read(&mut self, into: &mut [i16]) -> usize {
        let frames = self.from.read(into);
        let count = frames.saturating_mul(self.from.channels() as usize).min(into.len());
        self.loud = self.loud || into[..count].iter().any(|s| s.unsigned_abs() > SILENT);
        frames
    }
}

/// An output of the system that belongs to a job. It stays on the thread that made it.
pub struct Speaker {
    own: Output,
    job: u64,
    volume: f64,
    muted: bool,
    noted: Option<Instant>,
}

impl Speaker {
    /// Opens an output for samples at this rate, of 1 or 2 channels.
    pub fn open(rate: f64, channels: u32) -> Option<Speaker> {
        let mut speaker = Speaker { own: Output::open(rate, channels)?, job: current_job(), volume: 1.0, muted: false, noted: None };
        speaker.obey();
        Some(speaker)
    }

    /// Follows the user.
    fn obey(&mut self) {
        let muted = is_muted(self.job);
        if muted != self.muted {
            self.muted = muted;
            self.own.set_volume(if muted { 0.0 } else { self.volume });
        }
    }

    /// Between 0 and 1.
    pub fn set_volume(&mut self, volume: f64) {
        self.volume = volume;
        if !self.muted {
            self.own.set_volume(volume);
        }
    }

    /// How fast, and whether the pitch stays.
    pub fn set_rate(&mut self, rate: f64, keeps_pitch: bool) {
        self.own.set_rate(rate, keeps_pitch);
    }

    /// Takes the next samples if there is room.
    pub fn fill(&mut self, source: &mut dyn Samples) {
        self.obey();
        let mut ear = Ear { from: source, loud: false };
        self.own.fill(&mut ear);
        if ear.loud && self.volume > 0.0 {
            let now = Instant::now();
            if self.noted.is_none_or(|at| now.saturating_duration_since(at) >= OFTEN) {
                self.noted = Some(now);
                note(self.job, now);
            }
        }
    }

    /// Begins to play.
    pub fn start(&mut self) -> bool {
        self.own.start()
    }

    /// Frames that have been played.
    pub fn played(&self) -> u64 {
        self.own.played()
    }

    /// Whether nothing waits to be played.
    pub fn is_empty(&self) -> bool {
        self.own.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Numbers that no other test has: the lines are those of the process.
    const JOB: u64 = 0xfeed_0001;

    #[test]
    fn a_job_is_heard_for_a_while() {
        let now = Instant::now();
        assert!(heard_until(JOB).is_none());
        note(JOB, now);
        assert_eq!(heard_until(JOB), Some(now + STAYS));
        note(0, now);
        assert!(heard_until(0).is_none(), "that is nobody");
    }

    #[test]
    fn it_is_silent_until_all_have_taken_it_back() {
        let job = JOB + 1;
        mute(job, true);
        mute(job, true);
        mute(job, false);
        assert!(is_muted(job));
        mute(job, false);
        mute(job, false);
        assert!(!is_muted(job) && !is_muted(JOB + 2));
    }

    #[test]
    fn silence_is_not_heard() {
        struct Some16(i16);
        impl Samples for Some16 {
            fn channels(&self) -> u32 {
                2
            }
            fn read(&mut self, into: &mut [i16]) -> usize {
                into.fill(self.0);
                into.len() / 2
            }
        }
        for (sample, loud) in [(0, false), (-32, false), (900, true), (i16::MIN, true)] {
            let mut from = Some16(sample);
            let mut ear = Ear { from: &mut from, loud: false };
            assert_eq!((ear.read(&mut [0; 8]), ear.loud), (4, loud), "{sample}");
        }
    }
}
