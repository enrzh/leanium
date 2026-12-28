//! One pressure history and one reclamation step at a time for the whole
//! browser. Windows offer their best candidate when trimming, then recheck
//! eligibility locally when it is their turn. No page data crosses profiles.

use super::*;

type Window = (bool, u64);
// Freeze before discarding, then prefer more memory idle for longer.
type Priority = (bool, u128);

pub(super) struct Budget {
    pressure: OsPressure,
    sample: Option<(Instant, usize, usize)>,
    offers: HashMap<Window, (Instant, Priority)>,
    last: Option<Instant>,
}

impl Budget {
    pub(super) fn new(options: &Options) -> Self {
        let pressure = OsPressure::new(OsPressureConfig {
            moderate_footprint: options.memory_budget.map(|b| b / 100 * 85),
            critical_footprint: options.memory_budget,
            use_system_signal: options.system_pressure,
            ..OsPressureConfig::default()
        });
        Self {
            pressure,
            sample: None,
            offers: HashMap::new(),
            last: None,
        }
    }

    pub(super) fn poll(&mut self, browser: &Browser, now: Instant) -> (usize, PressureLevel) {
        // Windows often wake together. Read the process list once per step.
        let (count, others) = match self.sample {
            Some((at, count, bytes)) if now.saturating_duration_since(at) < STEP => (count, bytes),
            _ => {
                let (count, bytes) = browser.page_processes();
                self.sample = Some((now, count, bytes));
                (count, bytes)
            }
        };
        let level = self.pressure.poll_with(others as u64);
        if level == PressureLevel::None {
            self.offers.clear();
        }
        (count, level)
    }

    fn offer(
        &mut self,
        window: Window,
        priority: Option<Priority>,
        now: Instant,
        ready: bool,
    ) -> bool {
        // A closed window or one no longer being serviced must not block others.
        self.offers
            .retain(|_, (at, _)| now.saturating_duration_since(*at) <= STEP * 2);
        let Some(priority) = priority else {
            self.offers.remove(&window);
            return false;
        };
        self.offers.insert(window, (now, priority));
        if !ready
            || self
                .last
                .is_some_and(|at| now.saturating_duration_since(at) < STEP)
            || self.offers.values().any(|(_, other)| *other > priority)
        {
            return false;
        }
        self.offers.remove(&window);
        self.last = Some(now);
        true
    }
}

impl Browser {
    /// Returns whether to check again soon, also while another window acts.
    pub(super) fn reclaim_tab(&mut self, critical: bool, now: Instant, ready: bool) -> bool {
        let active = self.active;
        let window = (self.is_private(), self.window);
        let candidates = self
            .tabs
            .iter_mut()
            .enumerate()
            .filter(|(i, t)| *i != active && t.is_spare(now));
        let best = candidates
            .filter_map(|(_, t)| {
                if t.frozen && (!critical || t.shown.as_ref()?.posted) {
                    return None;
                }
                let idle = t.used.map(|u| now.saturating_duration_since(u));
                let score = weight(t.holding.account().usage().total(), idle);
                Some(((!t.frozen, score), t))
            })
            .max_by_key(|(priority, _)| *priority);
        let priority = best.as_ref().map(|(key, _)| *key);
        let turn = self
            .house
            .budget
            .borrow_mut()
            .offer(window, priority, now, ready);
        let Some((_, t)) = best else { return false };
        if turn {
            if t.frozen {
                discard(t, now);
            } else if let Some(s) = &t.shown {
                t.held = Some(now + HELD);
                s.page.freeze(critical);
            }
        }
        true
    }
}

#[test]
fn windows_take_turns_across_profiles_and_stale_offers_expire() {
    let mut budget = Budget::new(&Options::default());
    let now = Instant::now();
    let (a, b) = ((false, 1), (true, 1));
    let heavy = Some((true, 30));
    let light = Some((true, 10));
    assert!(!budget.offer(b, heavy, now, false));
    assert!(!budget.offer(a, light, now, true));
    assert!(budget.offer(b, heavy, now, true));
    assert!(!budget.offer(a, light, now, true));
    assert!(!budget.offer(b, Some((false, 100)), now + STEP, true));
    assert!(budget.offer(a, light, now + STEP, true));
    assert!(!budget.offer(b, heavy, now + STEP, false));
    assert!(budget.offer(a, light, now + STEP * 4, true));
}
