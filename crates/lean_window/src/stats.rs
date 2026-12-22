//! Frame times.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Samples kept.
const KEEP: usize = 20_000;
/// A longer pause means that nothing was moving, not that frames were late.
const PAUSE: Duration = Duration::from_millis(250);

/// Figures of one drawn frame.
#[derive(Clone, Copy, Debug)]
pub struct FrameSample {
    /// Start of drawing.
    pub started: Instant,
    /// The window system has taken the pixels.
    pub presented: Instant,
    /// Tiles that should have been visible but were not painted yet.
    pub missing_tiles: usize,
    /// Visible tiles that showed an older state of the page.
    pub stale_tiles: usize,
    /// The page was moving, so another frame was due one period later.
    pub moving: bool,
    /// When the oldest input shown by this frame arrived.
    pub input: Option<Instant>,
}

/// Median, percentiles and maximum in milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spread {
    /// Number of samples.
    pub count: usize,
    /// Median.
    pub median: f64,
    /// 95th percentile.
    pub p95: f64,
    /// 99th percentile.
    pub p99: f64,
    /// Maximum.
    pub max: f64,
}

impl Spread {
    /// Of values in milliseconds.
    pub fn of(values: impl IntoIterator<Item = f32>) -> Spread {
        let mut v: Vec<f32> = values.into_iter().collect();
        v.sort_by(f32::total_cmp);
        let at = |q: usize| v.get(v.len() * q / 100).copied().unwrap_or(0.0).into();
        Spread {
            count: v.len(),
            median: at(50),
            p95: at(95),
            p99: at(99),
            max: v.last().copied().unwrap_or(0.0).into(),
        }
    }
}

/// Collects samples.
#[derive(Default)]
pub struct FrameStats {
    /// Frames drawn since the last reset.
    pub frames: u64,
    /// Frames of a moving page that the display should have shown but did not get.
    pub dropped: u64,
    /// Frames of a moving page with at least one unpainted tile.
    pub incomplete: u64,
    /// Frames of a moving page with at least one outdated tile.
    pub stale: u64,
    work: VecDeque<f32>,
    interval: VecDeque<f32>,
    latency: VecDeque<f32>,
    recent: VecDeque<Instant>,
    last: Option<(Instant, bool)>,
}

fn keep(v: &mut VecDeque<f32>, d: Duration) {
    if v.len() == KEEP {
        v.pop_front();
    }
    v.push_back(d.as_secs_f32() * 1000.0);
}

impl FrameStats {
    /// Nothing has moved for `time`: a frame that comes later than that begins
    /// anew.
    pub fn rest_after(&mut self, time: Duration) {
        self.last = self.last.filter(|(t, _)| t.elapsed() < time);
    }

    /// Records a frame; `period` is the time between two refreshes of the display.
    pub fn record(&mut self, s: FrameSample, period: Duration) {
        self.frames += 1;
        keep(&mut self.work, s.presented - s.started);
        if let Some(t) = s.input {
            keep(&mut self.latency, s.presented.saturating_duration_since(t));
        }
        if let Some((last, true)) = self.last {
            let gap = s.presented.saturating_duration_since(last);
            if gap < PAUSE {
                keep(&mut self.interval, gap);
                // Half a period of timer jitter does not make a frame late.
                let periods = gap.as_secs_f64() / period.as_secs_f64().max(1e-4);
                self.dropped += (periods - 0.5).floor().max(0.0) as u64;
            }
        }
        if s.moving && s.missing_tiles > 0 {
            self.incomplete += 1;
        }
        if s.moving && s.stale_tiles > 0 {
            self.stale += 1;
        }
        self.last = Some((s.presented, s.moving));
        self.recent.push_back(s.presented);
        while self
            .recent
            .front()
            .is_some_and(|t| s.presented - *t > Duration::from_secs(1))
        {
            self.recent.pop_front();
        }
    }

    /// Frames in the second before the last frame.
    pub fn fps(&self) -> usize {
        self.recent.len()
    }

    /// Time from the start of drawing to the hand-over of the pixels.
    pub fn work(&self) -> Spread {
        Spread::of(self.work.iter().copied())
    }

    /// Drawing time of the last frame in milliseconds.
    pub fn last_work(&self) -> f32 {
        self.work.back().copied().unwrap_or(0.0)
    }

    /// Time between frames while the page was moving.
    pub fn intervals(&self) -> Spread {
        Spread::of(self.interval.iter().copied())
    }

    /// Time from input to the hand-over of the pixels that show its effect.
    pub fn latency(&self) -> Spread {
        Spread::of(self.latency.iter().copied())
    }

    /// Starts over.
    pub fn reset(&mut self) {
        *self = FrameStats::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles() {
        let s = Spread::of((1..=100).map(|v| v as f32));
        assert_eq!((s.count, s.median, s.p95, s.p99, s.max), (100, 51.0, 96.0, 100.0, 100.0));
        assert_eq!(Spread::of([]), Spread::default());
    }

    #[test]
    fn late_frames_are_counted() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut f = FrameStats::default();
        let mut frame = |at: u64, moving: bool, missing: usize| {
            let started = t0 + ms(at);
            f.record(
                FrameSample {
                    started,
                    presented: started + ms(2),
                    missing_tiles: missing,
                    stale_tiles: 0,
                    moving,
                    input: None,
                },
                ms(16),
            );
        };
        for at in [0, 16, 33, 48] {
            frame(at, true, 0);
        }
        frame(96, true, 1); // two refreshes missed
        frame(112, false, 0);
        frame(180, true, 0); // was at rest before
        frame(5000, true, 0); // a pause
        assert_eq!((f.frames, f.dropped, f.incomplete), (8, 2, 1));
        assert_eq!(f.intervals().count, 5);
        assert_eq!(f.work().median, 2.0);
        assert_eq!(f.fps(), 1);
    }
}
