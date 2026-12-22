//! The time a page lives in.

use std::cell::Cell;
use std::time::{Duration, Instant};

/// The clock behind timers, animation frames and `performance.now`.
///
/// Nobody watches a page that is only captured, so while nothing is on its way
/// from the network its clock is put forward to the next timer or frame
/// instead of waiting for it. It never goes back, and runs on by itself while
/// scripts work and while the network is waited for.
pub(crate) struct Clock {
    started: Instant,
    skipped: Cell<Duration>,
    skips: bool,
}

impl Clock {
    /// Shows the time that really passes, for pages that someone looks at.
    pub fn real() -> Clock {
        Clock { started: Instant::now(), skipped: Cell::default(), skips: false }
    }

    /// Skips waits.
    pub fn skipping() -> Clock {
        Clock { skips: true, ..Clock::real() }
    }

    /// Whether [`wait`](Self::wait) takes no time.
    pub fn skips(&self) -> bool {
        self.skips
    }

    /// The time since the page began.
    pub fn now(&self) -> Duration {
        self.started.elapsed() + self.skipped.get()
    }

    /// Lets `time` pass.
    pub fn wait(&self, time: Duration) {
        if self.skips {
            self.skipped.set(self.skipped.get() + time);
        } else {
            std::thread::sleep(time);
        }
    }
}

/// Has `Date` follow the clock. The script engine takes it from the system;
/// `performance.now` already asks the host.
pub(crate) const DATE_FOLLOWS: &str = r"(() => {
  const Real = Date, { construct } = Reflect, { floor } = Math;
  const origin = performance.timeOrigin, clock = performance.now.bind(performance);
  const { now } = { now() { return floor(origin + clock()); } };
  Object.defineProperty(Real, 'now', { value: now, writable: true, enumerable: false, configurable: true });
  const Ours = new Proxy(Real, {
    construct: (target, args, by) => construct(target, args.length ? args : [now()], by),
    apply: () => `${new Real(now())}`,
  });
  Real.prototype.constructor = Ours;
  globalThis.Date = Ours;
})()";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_are_skipped() {
        let (clock, t) = (Clock::skipping(), Instant::now());
        let before = clock.now();
        clock.wait(Duration::from_secs(3600));
        assert!(clock.now() - before >= Duration::from_secs(3600));
        assert!(t.elapsed() < Duration::from_secs(60));
        let clock = Clock::real();
        clock.wait(Duration::from_millis(5));
        assert!(clock.now() >= Duration::from_millis(5));
    }
}
