//! How long the browser waits for something that a page process owes it.
//!
//! One that says nothing is given up after a while. That does not count while the process
//! may be waiting itself: for the user, or for a server. As a server can make that last for
//! as long as it likes, and a script that never ends looks the same from here, there is a
//! limit for all of it, too. Only the time of the user is not taken from that.

use std::time::{Duration, Instant};

pub(super) struct Patience {
    /// For silence.
    silence: Duration,
    end: Instant,
    /// What is left for all of it.
    whole: Duration,
}

impl Patience {
    pub fn new(silence: Duration, whole: Duration) -> Patience {
        Patience { silence, end: Instant::now() + silence, whole }
    }

    /// The process has said something, or a new wait begins.
    pub fn renew(&mut self, now: Instant) {
        self.end = now + self.silence;
    }

    /// Time has passed in which the process may have waited for the user, or for a server.
    pub fn passes(&mut self, from: Instant, to: Instant, for_user: bool, for_server: bool) {
        if for_user || for_server {
            // Silence begins where that may have ended.
            self.renew(to);
        }
        if !for_user {
            self.whole = self.whole.saturating_sub(to.saturating_duration_since(from));
        }
    }

    /// Whatever the process says now.
    pub fn is_used_up(&self) -> bool {
        self.whole.is_zero()
    }

    /// If the process says nothing.
    pub fn is_over(&self, now: Instant) -> bool {
        self.is_used_up() || now >= self.end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: Duration = Duration::from_millis(50);
    const SILENCE: Duration = Duration::from_secs(20);
    const WHOLE: Duration = Duration::from_secs(300);

    /// How long a process that says nothing is waited for, an hour at most.
    fn waits(for_user: bool, for_server: bool) -> Duration {
        let mut patience = Patience::new(SILENCE, WHOLE);
        let start = Instant::now();
        patience.renew(start);
        let mut now = start;
        while !patience.is_over(now) && now - start < Duration::from_secs(3600) {
            let next = now + STEP;
            patience.passes(now, next, for_user, for_server);
            now = next;
        }
        now - start
    }

    #[test]
    fn a_server_that_never_ends_does_not_keep_a_process_that_hangs() {
        assert_eq!(waits(false, false), SILENCE);
        assert_eq!(waits(false, true), WHOLE);
        // The user may think for as long as he likes.
        assert_eq!(waits(true, false), Duration::from_secs(3600));
        assert_eq!(waits(true, true), Duration::from_secs(3600));
    }

    /// The thread may get its turn late.
    #[test]
    fn one_long_wait_for_somebody_else_is_no_silence() {
        for (for_user, for_server) in [(true, false), (false, true)] {
            let mut patience = Patience::new(SILENCE, WHOLE);
            let start = Instant::now();
            patience.renew(start);
            let end = start + SILENCE * 2;
            patience.passes(start, end, for_user, for_server);
            assert!(!patience.is_over(end) && !patience.is_over(end + SILENCE - STEP));
            assert!(patience.is_over(end + SILENCE));
        }
        let mut patience = Patience::new(SILENCE, WHOLE);
        let start = Instant::now();
        patience.renew(start);
        patience.passes(start, start + SILENCE * 2, false, false);
        assert!(patience.is_over(start + SILENCE * 2));
    }

    #[test]
    fn talk_does_not_help_for_ever() {
        let mut patience = Patience::new(SILENCE, WHOLE);
        let mut now = Instant::now();
        for _ in 0..299 {
            patience.passes(now, now + Duration::from_secs(1), false, false);
            now += Duration::from_secs(1);
            patience.renew(now);
            assert!(!patience.is_over(now));
        }
        patience.passes(now, now + Duration::from_secs(1), false, false);
        assert!(patience.is_used_up());
    }
}
