//! Stops scripts that do not return.
//!
//! A task has a limit of CPU time, so that a page on a busy machine gets as much
//! done as on a quiet one. What does not compute is ended as well, after
//! [`WALL`] times the limit. The system may be late with the CPU time, but never
//! says too much.

use std::cell::RefCell;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use lean_js::InterruptHandle;
use lean_sys::ThreadClock;

use crate::threads;

/// A task takes at most this many times its limit.
const WALL: u32 = 3;
/// The CPU time is not more exact than this.
const COARSE: Duration = Duration::from_millis(10);
/// A task that goes on is interrupted again after this time.
const AGAIN: Duration = Duration::from_millis(100);
/// After so many times it is given up, and with it all script of the page.
const MOST: u32 = 50;

type Watched = (Mutex<State>, Condvar);

thread_local! {
    /// The watchdogs for scripts of this thread.
    static HERE: RefCell<Vec<Weak<Watched>>> = const { RefCell::new(Vec::new()) };
}

/// The tasks of this thread do not use up time while this lives.
pub(crate) struct Pause {
    since: Instant,
    tasks: Vec<(Arc<Watched>, Task)>,
}

/// For a script that waits for the user. `None` if it is being stopped.
pub(crate) fn pause() -> Option<Pause> {
    let all: Vec<Arc<Watched>> = HERE.with(|h| h.borrow().iter().filter_map(Weak::upgrade).collect());
    let mut pause = Pause { since: Instant::now(), tasks: Vec::new() };
    for dog in all {
        let task = {
            let mut state = dog.0.lock().ok()?;
            if state.given_up || state.task.as_ref().is_some_and(|t| t.interrupts > 0) {
                return None;
            }
            state.task.take()
        };
        if let Some(task) = task {
            dog.1.notify_one();
            pause.tasks.push((dog, task));
        }
    }
    Some(pause)
}

impl Drop for Pause {
    fn drop(&mut self) {
        let waited = self.since.elapsed();
        for (dog, mut task) in self.tasks.drain(..) {
            task.began += waited;
            task.look = Instant::now();
            if let Ok(mut state) = dog.0.lock() {
                state.task = Some(task);
            }
            dog.1.notify_one();
        }
    }
}

/// A thread that interrupts the runtime when a task has used up its time.
pub(crate) struct Watchdog {
    shared: Arc<(Mutex<State>, Condvar)>,
    clock: Clock,
}

/// The CPU time of the thread that runs the scripts, if it is known.
type Clock = Arc<dyn Fn() -> Option<Duration> + Send + Sync>;

#[derive(Default)]
struct State {
    task: Option<Task>,
    given_up: bool,
    quit: bool,
}

struct Task {
    began: Instant,
    /// The CPU time by then.
    before: Option<Duration>,
    limit: Duration,
    /// When it is looked after next.
    look: Instant,
    interrupts: u32,
}

/// What became of a task.
pub(crate) struct Done {
    /// It was interrupted, perhaps when it had just ended.
    pub interrupted: bool,
    /// The time to count.
    pub spent: Duration,
}

impl Task {
    fn used(&self, clock: &Clock) -> Option<Duration> {
        Some(clock()?.saturating_sub(self.before?))
    }

    /// When to look again; `None` if it is over the limit.
    fn next(&self, now: Instant, clock: &Clock) -> Option<Instant> {
        // Without an initial CPU reading the first deadline is final. A pause
        // moves began forward but asks us to check again immediately.
        if self.before.is_none() {
            let end = self.began + self.limit;
            return (now < end).then_some(end);
        }
        let end = self.began + self.limit * WALL;
        let left = self.limit.checked_sub(self.used(clock)?).filter(|l| !l.is_zero())?;
        (now < end).then(|| (now + left.max(COARSE)).min(end))
    }

    fn spent(&self, clock: &Clock) -> Duration {
        let wall = self.began.elapsed();
        if wall <= COARSE * 2 {
            return wall;
        }
        // What waits all the time comes to its end too.
        self.used(clock).map_or(wall, |used| (used + COARSE).max(wall / WALL).min(wall))
    }
}

impl Watchdog {
    /// For scripts of this thread.
    pub fn of(handle: InterruptHandle) -> Watchdog {
        let clock = ThreadClock::current();
        let dog = Watchdog::new(Arc::new(move || clock.time()), move || {
            handle.interrupt();
        });
        HERE.with(|h| {
            let mut all = h.borrow_mut();
            all.retain(|d| d.strong_count() > 0);
            all.push(Arc::downgrade(&dog.shared));
        });
        dog
    }

    fn new(clock: Clock, interrupt: impl Fn() + Send + 'static) -> Watchdog {
        let shared = Arc::new((Mutex::new(State::default()), Condvar::new()));
        let (theirs, time) = (shared.clone(), clock.clone());
        let thread = threads::start("watchdog", move || {
            let (lock, wake) = &*theirs;
            let Ok(mut state) = lock.lock() else { return };
            while !state.quit {
                let now = Instant::now();
                let next = match &mut state.task {
                    Some(task) if task.look <= now => {
                        let next = if task.interrupts == 0 { task.next(now, &time) } else { None };
                        task.look = next.unwrap_or_else(|| {
                            // Under the lock, so it cannot hit a later task.
                            interrupt();
                            task.interrupts += 1;
                            now + AGAIN
                        });
                        let given_up = task.interrupts >= MOST;
                        state.given_up |= given_up;
                        continue;
                    }
                    Some(task) => {
                        let rest = task.look - now;
                        wake.wait_timeout(state, rest).map(|r| r.0).map_err(drop)
                    }
                    None => wake.wait(state).map_err(drop),
                };
                match next {
                    Ok(s) => state = s,
                    Err(()) => return,
                }
            }
        });
        if thread.is_err() {
            // What nobody can stop must not begin.
            if let Ok(mut state) = shared.0.lock() {
                state.given_up = true;
            }
        }
        Watchdog { shared, clock }
    }

    /// A task begins. Returns whether it may: not after one that could not be
    /// stopped. It is watched all the same.
    pub fn arm(&self, limit: Duration) -> bool {
        let before = (self.clock)();
        let Ok(mut state) = self.shared.0.lock() else { return false };
        let now = Instant::now();
        state.task = Some(Task { began: now, before, limit, look: now + limit, interrupts: 0 });
        self.shared.1.notify_one();
        !state.given_up
    }

    /// The task has ended.
    pub fn disarm(&self) -> Done {
        let task = self.shared.0.lock().ok().and_then(|mut s| s.task.take());
        self.shared.1.notify_one();
        task.map_or(Done { interrupted: false, spent: Duration::ZERO }, |t| Done {
            interrupted: t.interrupts > 0,
            spent: t.spent(&self.clock),
        })
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        if let Ok(mut state) = self.shared.0.lock() {
            state.quit = true;
        }
        self.shared.1.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    const LIMIT: Duration = Duration::from_millis(200);

    /// A watchdog for a thread that uses a part of the time, and the interrupts.
    fn watchdog(share: Option<f64>) -> (Watchdog, Arc<AtomicU32>) {
        let (start, count) = (Instant::now(), Arc::new(AtomicU32::new(0)));
        let told = count.clone();
        let clock: Clock = Arc::new(move || share.map(|s| start.elapsed().mul_f64(s)));
        (Watchdog::new(clock, move || {
            told.fetch_add(1, Ordering::SeqCst);
        }), count)
    }

    /// How long a task runs until it is interrupted.
    fn lasts(share: Option<f64>) -> Duration {
        let (dog, count) = watchdog(share);
        assert!(dog.arm(LIMIT));
        let start = Instant::now();
        while count.load(Ordering::SeqCst) == 0 {
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(1));
        }
        start.elapsed()
    }

    // Upper bounds would be about the load of the machine.
    #[test]
    fn a_task_has_cpu_time() {
        assert!(lasts(Some(1.0)) >= LIMIT);
        assert!(lasts(None) >= LIMIT);
        // Others have half of the machine.
        assert!(lasts(Some(0.5)) >= LIMIT * 2);
        // It waits, or the machine is so busy that it hardly gets on.
        assert!(lasts(Some(0.0)) >= LIMIT * WALL);
    }

    #[test]
    fn a_check_on_resume_keeps_the_deadline_without_a_cpu_clock() {
        let clock: Clock = Arc::new(|| None);
        let began = Instant::now();
        let end = began + LIMIT;
        // On resume the watchdog can run before disarm, with part of the limit spent.
        let look = began + LIMIT / 2;
        let mut task = Task { began, before: None, limit: LIMIT, look, interrupts: 0 };
        assert_eq!(task.next(look, &clock), Some(end));
        assert_eq!(task.next(end - Duration::from_nanos(1), &clock), Some(end));
        assert_eq!(task.next(end, &clock), None);
        assert_eq!(task.next(end + LIMIT, &clock), None);

        // Losing a clock after the task started still stops it immediately.
        task.before = Some(Duration::ZERO);
        assert_eq!(task.next(look, &clock), None);
    }

    #[test]
    fn waiting_for_the_user_takes_no_time() {
        let (dog, count) = watchdog(None);
        HERE.with(|h| h.borrow_mut().push(Arc::downgrade(&dog.shared)));
        assert!(dog.arm(LIMIT));
        let wait = pause().unwrap();
        std::thread::sleep(LIMIT * (WALL + 1));
        drop(wait);
        let done = dog.disarm();
        assert!(!done.interrupted && done.spent < LIMIT);
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn what_goes_on_is_interrupted_again() {
        let (dog, count) = watchdog(None);
        assert!(dog.arm(Duration::from_millis(1)));
        while count.load(Ordering::SeqCst) < 3 {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(dog.disarm().interrupted);
        // Nothing hits the next one.
        let before = count.load(Ordering::SeqCst);
        assert!(dog.arm(Duration::from_secs(60)));
        std::thread::sleep(AGAIN * 3);
        assert!(!dog.disarm().interrupted);
        std::thread::sleep(AGAIN * 2);
        assert_eq!(count.load(Ordering::SeqCst), before);
    }

    #[test]
    fn what_cannot_be_stopped_is_the_last() {
        let (dog, count) = watchdog(None);
        assert!(dog.arm(Duration::ZERO));
        while count.load(Ordering::SeqCst) < MOST {
            std::thread::sleep(Duration::from_millis(5));
        }
        dog.disarm();
        assert!(!dog.arm(LIMIT));
    }

    #[test]
    fn without_a_thread_no_script_runs() {
        assert!(!threads::without(|| watchdog(None)).0.arm(LIMIT));
    }

    #[test]
    fn the_time_that_counts() {
        let spent = |share, wall: u64| {
            let (dog, _) = watchdog(share);
            let start = Instant::now();
            dog.arm(Duration::from_secs(60));
            std::thread::sleep(Duration::from_millis(wall));
            let spent = dog.disarm().spent;
            (spent, start.elapsed())
        };
        let (all, wall) = spent(None, 90);
        assert!(all >= Duration::from_millis(90) && all <= wall);
        let (little, _) = spent(Some(0.0), 90);
        assert!(little >= Duration::from_millis(30));
        let (little, wall) = spent(Some(0.1), 300);
        assert!(little >= Duration::from_millis(100) && little < wall);
    }
}
