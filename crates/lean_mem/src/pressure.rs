use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

/// How short memory is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MemoryPressure {
    /// Enough memory; nothing to do.
    #[default]
    None,
    /// Background tabs trim their caches and compress cold data.
    Moderate,
    /// Background tabs are frozen as well, and the foreground trims its caches.
    Critical,
}

impl From<lean_sys::PressureLevel> for MemoryPressure {
    fn from(level: lean_sys::PressureLevel) -> Self {
        match level {
            lean_sys::PressureLevel::None => MemoryPressure::None,
            lean_sys::PressureLevel::Moderate => MemoryPressure::Moderate,
            lean_sys::PressureLevel::Critical => MemoryPressure::Critical,
        }
    }
}

/// Tells how short memory is.
///
/// The OS signal (sysctl on macOS, PSI on Linux) comes from `lean_sys`: with
/// the `os-pressure` feature, `lean_sys::OsPressure` implements this trait.
pub trait PressureSource {
    /// The level now. Called once per [`PressureController::tick`], so it
    /// should take microseconds.
    fn poll(&mut self) -> MemoryPressure;
}

/// The operating system's signal and the process footprint, from
/// [`lean_sys::OsPressure`]. Poll-based and cached, so it takes well under a
/// microsecond between reads.
#[cfg(feature = "os-pressure")]
impl PressureSource for lean_sys::OsPressure {
    fn poll(&mut self) -> MemoryPressure {
        lean_sys::OsPressure::poll(self).into()
    }
}

/// Derives pressure from the memory footprint of the process.
///
/// To avoid flapping, a level is only left once the footprint is 10% below
/// the threshold that started it.
pub struct FootprintSource<F> {
    footprint: F,
    moderate: u64,
    critical: u64,
    level: MemoryPressure,
}

impl<F: FnMut() -> Option<u64>> FootprintSource<F> {
    /// `footprint` returns bytes, or `None` if unknown, which counts as no
    /// pressure. The other two are the thresholds in bytes.
    pub fn new(footprint: F, moderate: u64, critical: u64) -> Self {
        FootprintSource {
            footprint,
            moderate,
            critical: critical.max(moderate),
            level: MemoryPressure::None,
        }
    }
}

impl<F: FnMut() -> Option<u64>> PressureSource for FootprintSource<F> {
    fn poll(&mut self) -> MemoryPressure {
        let bytes = (self.footprint)().unwrap_or(0);
        let reached = |threshold: u64, level| {
            bytes
                >= if self.level >= level {
                    threshold - threshold / 10
                } else {
                    threshold
                }
        };
        self.level = if reached(self.critical, MemoryPressure::Critical) {
            MemoryPressure::Critical
        } else if reached(self.moderate, MemoryPressure::Moderate) {
            MemoryPressure::Moderate
        } else {
            MemoryPressure::None
        };
        self.level
    }
}

/// What a handler does, in the order in which it is asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReclaimStage {
    /// Drops data that is rebuilt on demand: decoded images, glyphs, tiles.
    TrimCaches,
    /// Compresses data that is needed again only rarely.
    Compress,
    /// Replaces the state of a tab by a snapshot.
    Freeze,
}

/// Whose memory a handler manages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Visibility {
    /// Tabs the user does not see.
    Background,
    /// The visible tab, and caches it shares with others.
    Foreground,
}

/// The time one step may take. Long handlers check it between units of work.
#[derive(Clone, Copy, Debug)]
pub struct StepBudget {
    /// `None` for no limit.
    end: Option<Instant>,
}

impl StepBudget {
    /// A budget that starts now.
    pub fn new(time: Duration) -> Self {
        StepBudget {
            end: Instant::now().checked_add(time),
        }
    }

    /// No limit.
    pub fn unlimited() -> Self {
        StepBudget { end: None }
    }

    /// Whether the time is used up.
    pub fn expired(&self) -> bool {
        self.end.is_some_and(|end| Instant::now() >= end)
    }
}

/// The result of one call to a handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reclaimed {
    /// Bytes freed by this call.
    pub bytes: usize,
    /// False if the handler stopped because of the time budget and wants to
    /// go on in the next step. It may have freed nothing yet, for example
    /// while it writes a snapshot, but it must finish eventually.
    pub done: bool,
}

/// Something that can give memory back.
///
/// Handlers are called through `&self`, on the thread that ticks the
/// controller. They must not call the controller.
pub trait Reclaimable {
    /// Frees memory and returns the number of bytes. For work that takes well
    /// under a millisecond.
    fn reclaim(&self, level: MemoryPressure) -> usize;

    /// Frees memory in pieces: returns with `done: false` when `budget` has
    /// expired and continues in the next call. The controller calls this one;
    /// handlers that may take longer than a millisecond should implement it.
    fn reclaim_within(&self, level: MemoryPressure, budget: &StepBudget) -> Reclaimed {
        let _ = budget;
        Reclaimed {
            bytes: self.reclaim(level),
            done: true,
        }
    }
}

/// Names a registered handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HandlerId(u64);

struct Handler {
    id: HandlerId,
    name: String,
    stage: ReclaimStage,
    priority: i32,
    visibility: Visibility,
    target: Weak<dyn Reclaimable>,
}

/// Settings of a [`PressureController`].
#[derive(Clone, Copy, Debug)]
pub struct PressureConfig {
    /// Time per [`tick`](PressureController::tick). Handlers cannot be
    /// interrupted, so the last one may overrun it.
    pub step: Duration,
    /// Pause after a full pass before the same level starts another one.
    /// Without it, caches would be emptied as fast as they fill.
    pub cooldown: Duration,
}

impl Default for PressureConfig {
    /// 2 ms steps, which leave most of a 120 Hz frame, and 5 s between passes.
    fn default() -> Self {
        PressureConfig {
            step: Duration::from_millis(2),
            cooldown: Duration::from_secs(5),
        }
    }
}

/// One handler call in a [`ReclaimReport`].
#[derive(Clone, Debug)]
pub struct ReclaimAction {
    /// The name given at registration.
    pub name: String,
    /// Its stage.
    pub stage: ReclaimStage,
    /// Bytes it says it freed.
    pub freed: usize,
    /// Time it took.
    pub elapsed: Duration,
    /// Whether it has finished its work.
    pub done: bool,
}

/// What a step did.
#[derive(Clone, Debug, Default)]
pub struct ReclaimReport {
    /// The level at the start of the step.
    pub level: MemoryPressure,
    /// The calls, in order.
    pub actions: Vec<ReclaimAction>,
    /// Sum of the bytes freed.
    pub freed: usize,
    /// Time of the whole step.
    pub elapsed: Duration,
    /// Whether work is left for the next step.
    pub pending: bool,
}

struct Pass {
    level: MemoryPressure,
    queue: VecDeque<HandlerId>,
}

/// Runs reclaim handlers when memory is short, in small steps.
///
/// Background handlers run first: stage by stage, inside a stage by ascending
/// priority. What runs depends on the level:
///
/// | | trim caches | compress | freeze |
/// |---|---|---|---|
/// | background | from Moderate | from Moderate | from Critical |
/// | foreground | from Critical, after the background | never | never |
///
/// Call [`tick`](Self::tick) from the event loop when it is idle, and again
/// soon while the report says `pending`.
pub struct PressureController<S> {
    source: S,
    config: PressureConfig,
    handlers: Vec<Handler>,
    next_id: u64,
    pass: Option<Pass>,
    last: Option<(Instant, MemoryPressure)>,
}

fn applies(visibility: Visibility, stage: ReclaimStage, level: MemoryPressure) -> bool {
    match (visibility, stage) {
        (Visibility::Background, ReclaimStage::Freeze) => level >= MemoryPressure::Critical,
        (Visibility::Background, _) => level >= MemoryPressure::Moderate,
        (Visibility::Foreground, ReclaimStage::TrimCaches) => level >= MemoryPressure::Critical,
        (Visibility::Foreground, _) => false,
    }
}

impl<S: PressureSource> PressureController<S> {
    /// A controller without handlers.
    pub fn new(source: S, config: PressureConfig) -> Self {
        PressureController {
            source,
            config,
            handlers: Vec::new(),
            next_id: 0,
            pass: None,
            last: None,
        }
    }

    /// Adds a handler. Lower `priority` runs earlier inside a stage.
    ///
    /// Only a weak reference is kept: the owner keeps the `Rc`, and the
    /// handler disappears with it. Register one handler per stage for a
    /// subsystem that takes part in several.
    pub fn register(
        &mut self,
        name: impl Into<String>,
        stage: ReclaimStage,
        priority: i32,
        visibility: Visibility,
        target: &Rc<impl Reclaimable + 'static>,
    ) -> HandlerId {
        let id = HandlerId(self.next_id);
        self.next_id += 1;
        let target: Weak<dyn Reclaimable> = Rc::<_>::downgrade(target) as _;
        self.handlers.push(Handler {
            id,
            name: name.into(),
            stage,
            priority,
            visibility,
            target,
        });
        id
    }

    /// Removes a handler before its target is dropped.
    pub fn unregister(&mut self, id: HandlerId) {
        self.handlers.retain(|h| h.id != id);
    }

    /// Call when a tab is shown or hidden. Takes effect at once, also for a
    /// pass that has started.
    pub fn set_visibility(&mut self, id: HandlerId, visibility: Visibility) {
        if let Some(h) = self.handlers.iter_mut().find(|h| h.id == id) {
            h.visibility = visibility;
        }
    }

    fn plan(&mut self, level: MemoryPressure) -> Pass {
        self.handlers.retain(|h| h.target.strong_count() > 0);
        let mut order: Vec<&Handler> = self.handlers.iter().collect();
        order.retain(|h| applies(h.visibility, h.stage, level));
        order.sort_by_key(|h| (h.visibility, h.stage, h.priority, h.id.0));
        Pass {
            level,
            queue: order.iter().map(|h| h.id).collect(),
        }
    }

    /// Polls the source and works for at most about [`PressureConfig::step`].
    /// Costs one poll when there is nothing to do.
    pub fn tick(&mut self) -> ReclaimReport {
        let level = self.source.poll();
        let start = match (&self.pass, self.last) {
            (_, _) if level == MemoryPressure::None => {
                self.pass = None;
                return ReclaimReport::default();
            }
            (Some(pass), _) => level > pass.level,
            (None, Some((at, old))) => level > old || at.elapsed() >= self.config.cooldown,
            (None, None) => true,
        };
        if start {
            self.pass = Some(self.plan(level));
        }
        match self.pass.take() {
            Some(pass) => self.run(pass, StepBudget::new(self.config.step)),
            None => ReclaimReport {
                level,
                ..Default::default()
            },
        }
    }

    /// Runs a full pass for `level` now, whatever the source says and however
    /// long it takes. For tests, and for when the user asks to free memory.
    pub fn reclaim_all(&mut self, level: MemoryPressure) -> ReclaimReport {
        let pass = self.plan(level);
        self.run(pass, StepBudget::unlimited())
    }

    fn run(&mut self, mut pass: Pass, budget: StepBudget) -> ReclaimReport {
        let begin = Instant::now();
        let mut report = ReclaimReport {
            level: pass.level,
            ..Default::default()
        };
        while let Some(&id) = pass.queue.front() {
            // At least one call per step, so that every pass ends.
            if !report.actions.is_empty() && budget.expired() {
                break;
            }
            // Gone, or its tab was shown since the pass was planned?
            let target = self
                .handlers
                .iter()
                .find(|h| h.id == id && applies(h.visibility, h.stage, pass.level))
                .and_then(|h| Some((h, h.target.upgrade()?)));
            let Some((h, target)) = target else {
                pass.queue.pop_front();
                continue;
            };
            let t = Instant::now();
            let r = target.reclaim_within(pass.level, &budget);
            report.actions.push(ReclaimAction {
                name: h.name.clone(),
                stage: h.stage,
                freed: r.bytes,
                elapsed: t.elapsed(),
                done: r.done,
            });
            report.freed += r.bytes;
            if r.done {
                pass.queue.pop_front();
            } else {
                // It has work for another step; do not call it twice in one.
                break;
            }
        }
        if pass.queue.is_empty() {
            self.last = Some((Instant::now(), pass.level));
        } else {
            report.pending = true;
            self.pass = Some(pass);
        }
        report.elapsed = begin.elapsed();
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use MemoryPressure::*;
    use ReclaimStage::*;
    use Visibility::*;

    struct Fixed(Rc<Cell<MemoryPressure>>);

    impl PressureSource for Fixed {
        fn poll(&mut self) -> MemoryPressure {
            self.0.get()
        }
    }

    /// Frees one byte per call until `left` is 0, taking `time` for each.
    struct Slow {
        name: &'static str,
        left: Cell<usize>,
        time: Duration,
        log: Rc<RefCell<Vec<&'static str>>>,
    }

    impl Reclaimable for Slow {
        fn reclaim(&self, _: MemoryPressure) -> usize {
            self.left.replace(0)
        }

        fn reclaim_within(&self, _: MemoryPressure, budget: &StepBudget) -> Reclaimed {
            self.log.borrow_mut().push(self.name);
            let mut bytes = 0;
            while self.left.get() > 0 {
                std::thread::sleep(self.time);
                self.left.set(self.left.get() - 1);
                bytes += 1;
                if budget.expired() {
                    break;
                }
            }
            Reclaimed {
                bytes,
                done: self.left.get() == 0,
            }
        }
    }

    struct Setup {
        level: Rc<Cell<MemoryPressure>>,
        log: Rc<RefCell<Vec<&'static str>>>,
        c: PressureController<Fixed>,
    }

    fn setup(config: PressureConfig) -> Setup {
        let level = Rc::new(Cell::new(None));
        let c = PressureController::new(Fixed(level.clone()), config);
        Setup {
            level,
            log: Rc::default(),
            c,
        }
    }

    impl Setup {
        fn slow(&self, name: &'static str, left: usize, ms: u64) -> Rc<Slow> {
            let time = Duration::from_millis(ms);
            Rc::new(Slow {
                name,
                left: Cell::new(left),
                time,
                log: self.log.clone(),
            })
        }
    }

    fn quick(cooldown: Duration) -> PressureConfig {
        PressureConfig {
            step: Duration::from_secs(5),
            cooldown,
        }
    }

    #[test]
    fn order_and_levels() {
        let mut s = setup(quick(Duration::ZERO));
        let h: Vec<_> = ["freeze", "fg", "pack", "trim2", "trim1", "fgpack"]
            .map(|n| s.slow(n, 1, 0))
            .into();
        s.c.register("freeze", Freeze, 0, Background, &h[0]);
        s.c.register("fg", TrimCaches, -5, Foreground, &h[1]);
        s.c.register("pack", Compress, 0, Background, &h[2]);
        s.c.register("trim2", TrimCaches, 2, Background, &h[3]);
        s.c.register("trim1", TrimCaches, 1, Background, &h[4]);
        s.c.register("fgpack", Compress, 0, Foreground, &h[5]);
        assert!(s.c.tick().actions.is_empty());
        s.level.set(Moderate);
        let r = s.c.tick();
        assert_eq!((r.freed, r.pending), (3, false));
        assert_eq!(*s.log.borrow(), ["trim1", "trim2", "pack"]);
        s.log.borrow_mut().clear();
        s.level.set(Critical);
        assert_eq!(s.c.tick().freed, 2);
        assert_eq!(*s.log.borrow(), ["trim1", "trim2", "pack", "freeze", "fg"]);
    }

    #[test]
    fn steps_respect_the_time_budget() {
        let step = Duration::from_millis(4);
        let mut s = setup(PressureConfig {
            step,
            cooldown: Duration::from_secs(60),
        });
        let (a, b) = (s.slow("a", 10, 2), s.slow("b", 1, 0));
        s.c.register("a", TrimCaches, 0, Background, &a);
        s.c.register("b", TrimCaches, 1, Background, &b);
        s.level.set(Moderate);
        let first = s.c.tick();
        assert!(first.pending && first.freed >= 1 && first.freed < 10);
        assert_eq!(b.left.get(), 1);
        let mut ticks = 1;
        while s.c.tick().pending {
            ticks += 1;
        }
        assert!(ticks >= 2);
        assert_eq!((a.left.get(), b.left.get()), (0, 0));
        // Same level again: cooling down. A higher level starts at once.
        a.left.set(3);
        assert!(s.c.tick().actions.is_empty());
        s.level.set(Critical);
        assert!(!s.c.tick().actions.is_empty());
    }

    #[test]
    fn a_tab_shown_during_a_pass_is_left_alone() {
        let step = Duration::ZERO;
        let mut s = setup(PressureConfig {
            step,
            cooldown: Duration::ZERO,
        });
        let (a, b, c) = (s.slow("a", 1, 0), s.slow("b", 1, 0), s.slow("c", 1, 0));
        s.c.register("a", TrimCaches, 0, Background, &a);
        let freeze = s.c.register("b", Freeze, 0, Background, &b);
        s.c.register("c", Freeze, 1, Background, &c);
        s.level.set(Critical);
        assert!(s.c.tick().pending);
        s.c.set_visibility(freeze, Foreground);
        drop(c);
        let r = s.c.tick();
        assert!(!r.pending && r.actions.is_empty());
        assert_eq!(b.left.get(), 1);
    }

    #[test]
    fn a_pass_ends_when_pressure_does() {
        let mut s = setup(PressureConfig {
            step: Duration::ZERO,
            cooldown: Duration::ZERO,
        });
        let (a, b) = (s.slow("a", 1, 0), s.slow("b", 1, 0));
        s.c.register("a", TrimCaches, 0, Background, &a);
        s.c.register("b", TrimCaches, 0, Background, &b);
        s.level.set(Moderate);
        assert!(s.c.tick().pending);
        s.level.set(None);
        assert!(!s.c.tick().pending);
        assert_eq!(b.left.get(), 1);
        assert_eq!(s.c.reclaim_all(Moderate).freed, 1);
    }

    #[test]
    fn footprint_thresholds_have_hysteresis() {
        let now = Rc::new(Cell::new(Some(0)));
        let read = now.clone();
        let mut f = FootprintSource::new(move || read.get(), 1000, 2000);
        let mut at = |v| {
            now.set(v);
            f.poll()
        };
        assert_eq!(at(Some(999)), None);
        assert_eq!(at(Some(1000)), Moderate);
        assert_eq!(at(Some(950)), Moderate);
        assert_eq!(at(Some(899)), None);
        assert_eq!(at(Some(2000)), Critical);
        assert_eq!(at(Some(1801)), Critical);
        assert_eq!(at(Some(1799)), Moderate);
        assert_eq!(at(Option::None), None);
    }
}
