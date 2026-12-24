//! The time a page lives in.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Where the time of a page begins, as its script host tells the runtime.
///
/// Nobody watches a page that is only captured, so while nothing is on its way
/// from the network its time is put forward to the next timer or frame instead
/// of waiting for it. The runtime does that itself
/// ([`JsRuntime::run_timers_at`](lean_js::JsRuntime::run_timers_at)), and time
/// runs on by itself while scripts work and while the network is waited for.
#[derive(Clone, Copy)]
pub(crate) struct Clock {
    started: Instant,
    /// The Unix time of then, in milliseconds.
    origin: f64,
    skips: bool,
}

impl Clock {
    /// The time that really passes, for pages that someone looks at.
    pub fn real() -> Clock {
        let origin = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        Clock { started: Instant::now(), origin: origin.as_secs_f64() * 1000.0, skips: false }
    }

    /// Has waits skipped.
    pub fn skipping() -> Clock {
        Clock { skips: true, ..Clock::real() }
    }

    /// Whether waits are skipped.
    pub fn skips(self) -> bool {
        self.skips
    }

    /// When the time was 0.
    pub fn started(self) -> Instant {
        self.started
    }

    /// Real time since the page began. The runtime adds what it skipped.
    pub fn now(self) -> Duration {
        self.started.elapsed()
    }

    /// For [`JsHost::unix_time_origin`](lean_js::JsHost::unix_time_origin).
    /// `None` if no time is skipped: `Date` then asks the system, which is
    /// right even after the computer has slept or its clock was set.
    pub fn unix_origin(self) -> Option<f64> {
        self.skips.then_some(self.origin)
    }
}
