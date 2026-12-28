//! The swap of the old app for the new one, when a window starts and no other one runs.
//!
//! Every window holds the `Info.plist` of its app open with a shared lock as long as it runs. Who
//! gets that lock for himself alone knows that nobody uses the app, and that nobody will before he
//! is done. So a window that starts and finds a new version waiting does this:
//!
//! 1. It checks the signature of the new app once more.
//! 2. It starts a guard, the small `leanium-watch` of the old app.
//! 3. It exchanges the apps, and becomes the window of the new one.
//!
//! The new version has run well once it has drawn something and gone on for a while
//! ([`Trial::well`]). Then the old one is deleted. If it crashes or is killed before that, the guard
//! exchanges the apps again and starts the old one, and that version is not tried any more. If the
//! user quits it or logs out before that ([`Trial::ends`]), nobody knows yet, and it is on trial
//! again the next time. If the guard is gone
//! too, as after a power cut, the new version goes back by itself after a few starts.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::signature::PATIENCE;
use crate::place::{version_of, App, Room, State, Step};
use crate::Version;

/// First argument of a window that has been started in place of another one.
pub const EXCHANGED: &str = "--exchanged";
/// First arguments of `leanium-watch`: to go back if the window with this number ends too early,
const GUARD: &str = "--guard";
/// and to start a window when that one has ended.
const AFTER: &str = "--after";
/// So often a new version is started without running well.
const MOST_STARTS: u64 = 3;
/// The guard looks this often, and after a minute less so.
const LOOK: Duration = Duration::from_millis(200);
const LATER: Duration = Duration::from_secs(1);
/// So long, and with such breaks, a window tries to get the shared lock: longer than any swap, whose
/// slowest part is the check of the signature.
const HOLDS: Duration = PATIENCE.saturating_add(Duration::from_secs(30));
const HOLD: Duration = Duration::from_millis(10);

/// What the swap needs of others.
pub struct How<'a> {
    /// Checks who has signed an app, see [`signature::check`](crate::signature::check).
    pub check: &'a dyn Fn(&Path, Version) -> Result<(), String>,
    /// Starts the guard for the window that this process is.
    pub guard: &'a dyn Fn(&App) -> io::Result<Guard>,
}

/// The guard, as long as it can be called off.
pub struct Guard(Option<Child>);

impl Guard {
    /// Starts the one of this app. `args` are those of the old window, should it come back.
    ///
    /// # Errors
    ///
    /// Those of the system. Without a guard there is no swap.
    pub fn start(app: &App, args: &[OsString]) -> io::Result<Guard> {
        let step = Room::find(app).and_then(|r| r.step()).ok_or(io::ErrorKind::InvalidData)?;
        let generation = step.generation();
        watcher(app.program(), GUARD, Some(generation), args).map(|c| Guard(Some(c)))
    }

    /// Nobody watches, for tests.
    #[cfg(test)]
    pub fn none() -> Guard {
        Guard(None)
    }

    fn call_off(self) {
        if let Some(mut child) = self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn watcher(window: &Path, what: &str, generation: Option<String>, args: &[OsString]) -> io::Result<Child> {
    let mut command = Command::new(window.with_file_name("leanium-watch"));
    command.arg(what).arg(std::process::id().to_string()).arg(window).args(generation).args(args);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
}

/// Has the window of the app start once this process has ended.
///
/// # Errors
///
/// Those of the system.
pub fn start_after_this(window: &Path, args: &[OsString]) -> io::Result<()> {
    watcher(window, AFTER, None, args).map(drop)
}

/// This window may go on. As long as it is there, the app stays as it is.
#[derive(Debug, Default)]
pub struct Stay {
    _lock: Option<File>,
    trial: Option<Trial>,
}

impl Stay {
    /// If this is a new version that has yet to run well.
    pub fn trial(&mut self) -> Option<Trial> {
        self.trial.take()
    }
}

/// A new version that has yet to run well.
#[derive(Debug)]
pub struct Trial(Room, Step);

fn current(room: &Room, expected: Step) -> Option<Step> {
    room.step().filter(|s| s.app == expected.app && s.to == expected.to && room.state() == Some(State::Trying(expected.to)))
}

impl Trial {
    /// It is ended in order, by the user or by the system, before it is known how it does. To be
    /// called first of all: the system may not wait for the rest.
    pub fn ends(&self) {
        let Ok(_lock) = self.0.wait_lock() else { return };
        if let Some(step) = current(&self.0, self.1) {
            let _ = self.0.put_step(Step { starts: step.starts.saturating_sub(1), ended: true, ..step });
        }
    }

    /// It does. The old version goes.
    pub fn well(self) {
        // Without the step nobody goes back; only then the old app may go.
        let Ok(_lock) = self.0.wait_lock() else { return };
        if current(&self.0, self.1).is_some() && !self.0.refuses(self.1.to) && self.0.end_step().is_ok() {
            let _ = self.0.drop_other();
        }
    }
}

/// Another program has to go on in place of this one.
#[derive(Debug)]
pub struct Again {
    window: PathBuf,
    app: App,
    /// The apps were exchanged for that, and nobody else gets in as long as this is there.
    swapped: Option<File>,
    running: Version,
    // Keep the room locked through exec, also if it fails.
    change: Option<(File, Room, Step)>,
}

impl Again {
    /// Becomes the installed window. On failure only a matching, locked app can continue.
    pub fn become_it(self, args: &[OsString]) -> Option<Stay> {
        use std::os::unix::process::CommandExt;
        let why = Command::new(&self.window).arg(EXCHANGED).args(args).exec();
        self.failed(&why)
    }

    fn failed(self, why: &io::Error) -> Option<Stay> {
        eprintln!("leanium-window: the new version does not start: {why}");
        if let Some((_lock, room, step)) = self.change {
            let _ = go_back(&room, step);
        }
        drop(self.swapped);
        let lock = hold(&self.app)?;
        (self.app.is_at(&lock) && version_of(self.app.path()) == Some(self.running)).then_some(Stay { _lock: Some(lock), trial: None })
    }
}

/// What a window does that starts.
#[derive(Debug)]
pub enum Start {
    /// This process cannot safely use the installed helpers.
    Stop,
    /// It goes on.
    Go(Stay),
    /// It has to leave that to another one.
    Leave(Again),
}

/// Holds the app as it is, once a swap that is under way is over.
fn hold(app: &App) -> Option<File> {
    let file = File::open(app.sign()).ok()?;
    let until = Instant::now() + HOLDS;
    while file.try_lock_shared().is_err() {
        if Instant::now() >= until {
            return None;
        }
        std::thread::sleep(HOLD);
    }
    Some(file)
}

/// The app for this process alone, if nobody runs it.
fn alone(app: &App) -> Option<File> {
    let file = File::open(app.sign()).ok()?;
    file.try_lock().ok()?;
    app.is_at(&file).then_some(file)
}

// Never wait behind a download. Under both locks, read the generation anew.
fn change(app: &App, running: Version, how: &How) -> Option<Again> {
    let room = Room::find(app)?;
    let file = alone(app)?;
    let lock = room.lock().ok()??;
    let step = room.step().filter(|_| version_of(app.path()) == Some(running))?;
    match room.state() {
        Some(State::Ready(to)) if to > running => {
            if let Err(e) = swap(app, &room, to, how) {
                eprintln!("leanium-window: no update: {e}");
                return None;
            }
        }
        Some(State::Trying(to)) if to == running && (step.starts >= MOST_STARTS || room.refuses(to)) => go_back(&room, step).ok()?,
        None if room.rolled_back(step) => {
            let _ = room.finish_rollback(step);
            return None;
        }
        _ => return None,
    }
    Some(Again { window: app.program().to_owned(), app: app.clone(), running, swapped: Some(file), change: Some((lock, room, step)) })
}

/// To be called by every window before it opens anything. `program` is its own, `again` says that
/// it was started with [`EXCHANGED`]. Without `how` it only takes part in the locks.
pub fn begin(program: &Path, running: Version, again: bool, how: Option<&How>) -> Start {
    let Some(app) = App::of(program) else { return if again { Start::Stop } else { Start::Go(Stay::default()) } };
    if let Some(other) = how.and_then(|how| change(&app, running, how)) {
        return Start::Leave(other);
    }
    let lock = hold(&app);
    let installed = version_of(app.path());
    if lock.as_ref().is_some_and(|f| !app.is_at(f)) || installed != Some(running) {
        if again {
            return Start::Stop;
        }
        return Start::Leave(Again { window: app.program().to_owned(), app, running, swapped: None, change: None });
    }
    let Some(lock) = lock else { return Start::Stop };
    let mut trial = None;
    if let (Some(how), Some(room)) = (how, Room::find(&app).filter(|r| r.state() == Some(State::Trying(running)))) {
        let Ok(_change) = room.wait_lock() else { return Start::Stop };
        if let Some(step) = room.step().filter(|_| room.state() == Some(State::Trying(running))) {
            if room.refuses(running) || room.put_step(Step { starts: step.starts.saturating_add(1), ended: false, ..step }).is_err() {
                return Start::Stop;
            }
            if step.ended {
                let _ = (how.guard)(&app);
            }
            trial = Some(Trial(room, step));
        }
    }
    Start::Go(Stay { _lock: Some(lock), trial })
}

/// Nobody else runs the app or starts it now.
fn swap(app: &App, room: &Room, to: Version, how: &How) -> Result<(), String> {
    if let Err(e) = (how.check)(&room.other(), to) {
        // Whatever has happened to it, it is fetched again.
        let _ = room.end_step().and_then(|()| room.drop_other());
        return Err(e);
    }
    let guard = (how.guard)(app).map_err(|e| e.to_string())?;
    room.exchange().map_err(|e| {
        guard.call_off();
        e.to_string()
    })
}

/// Puts the old app back. Nobody else runs the new one.
fn go_back(room: &Room, expected: Step) -> io::Result<()> {
    rollback(room, expected, Room::refuse)
}

fn rollback(room: &Room, expected: Step, record: fn(&Room, Version) -> io::Result<()>) -> io::Result<()> {
    let step = current(room, expected).ok_or(io::ErrorKind::InvalidData)?;
    // A refusal is useful across a power cut, but must never veto the exchange.
    let _ = record(room, step.to);
    crate::place::cut();
    room.exchange()?;
    let _ = room.finish_rollback(step);
    Ok(())
}

/// The work of the guard: waits until the new version runs well or `lives` says that it has ended.
/// Returns whether the old one is there again.
fn watch_generation(room: &Room, app: &App, expected: Step, lives: impl Fn() -> bool, nap: impl Fn(u32)) -> bool {
    for i in 0.. {
        // First the one, then the other: it may do its last step and end.
        let ended = !lives();
        let Some(step) = room.step().filter(|s| s.app == expected.app && s.to == expected.to) else { return false };
        if ended {
            if step.ended {
                return false;
            }
            break;
        }
        nap(i);
    }
    // If somebody has started it again meanwhile, it counts its starts.
    let Some(_alone) = alone(app) else { return false };
    let Ok(_lock) = room.wait_lock() else { return false };
    current(room, expected).is_some_and(|s| !s.ended) && go_back(room, expected).is_ok()
}

/// What `leanium-watch` does if it was started by this crate. `None` if the first argument, `what`,
/// is not for it.
pub fn help(what: &OsStr, mut args: impl Iterator<Item = OsString>) -> Option<Result<(), &'static str>> {
    let guards = what == GUARD;
    if !guards && what != AFTER {
        return None;
    }
    let mut work = || {
        let window_id: u32 = args.next().and_then(|a| a.to_str()?.parse().ok()).ok_or("started by the browser, not by hand")?;
        let window = PathBuf::from(args.next().ok_or("no window")?);
        // The window has started this one, which gets another parent when it ends.
        let lives = || std::os::unix::process::parent_id() == window_id;
        let nap = |i: u32| std::thread::sleep(if i < 300 { LOOK } else { LATER });
        if guards {
            let app = App::of(&window).ok_or("no app")?;
            let room = Room::find(&app).ok_or("no update")?;
            let generation = args.next().ok_or("no generation")?;
            let Some(step) = room.step() else { return Ok(()) };
            if generation != OsString::from(step.generation()) || !watch_generation(&room, &app, step, lives, nap) {
                return Ok(());
            }
        } else {
            (0..).take_while(|_| lives()).for_each(nap);
        }
        Command::new(window).args(&mut args).stdin(Stdio::null()).spawn().map(drop).map_err(|_| "the window does not start")
    };
    Some(work())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::place::tests::until_cut;
    use crate::testing::{make_app, version_of as programs_of, Folder};

    const OLD: Version = Version([0, 0, 1]);
    const NEW: Version = Version([0, 0, 2]);

    fn watch(room: &Room, app: &App, lives: impl Fn() -> bool, nap: impl Fn(u32)) -> bool {
        watch_generation(room, app, room.step().unwrap(), lives, nap)
    }

    fn good(_: &Path, _: Version) -> Result<(), String> {
        Ok(())
    }

    fn how() -> How<'static> {
        How { check: &good, guard: &|_| Ok(Guard::none()) }
    }

    /// An old app, and a new one that waits.
    fn installed(name: &str) -> (Folder, App, Room) {
        let dir = Folder::new(name);
        let app = App::of(&make_app(&dir.join("Leanium.app"), OLD)).unwrap();
        let room = app.room().unwrap();
        room.clear().unwrap();
        make_app(&room.other(), NEW);
        room.is_ready(NEW).unwrap();
        (dir, app, room)
    }

    fn start(app: &App, running: Version) -> Start {
        begin(app.program(), running, false, Some(&how()))
    }

    /// Starts what is there, as the system does, until something stays.
    fn run(app: &App) -> (Version, Stay) {
        for _ in 0..3 {
            let running = programs_of(app.path());
            if let Start::Go(stay) = start(app, running) {
                return (running, stay);
            }
        }
        panic!("it goes around in circles");
    }

    #[test]
    fn a_start_swaps_and_a_good_run_ends_it() {
        let (_dir, app, room) = installed("swap-good");
        let Start::Leave(again) = start(&app, OLD) else { panic!() };
        assert_eq!((programs_of(app.path()), programs_of(&room.other()), room.state()), (NEW, OLD, Some(State::Trying(NEW))));
        drop(again);
        let (running, mut stay) = run(&app);
        assert_eq!((running, room.step().unwrap().starts), (NEW, 1));
        assert!(room.other().exists(), "the old one stays until then");
        stay.trial().unwrap().well();
        assert!(!room.other().exists() && room.state().is_none());
        let (running, mut stay) = run(&app);
        assert!(running == NEW && stay.trial().is_none());
    }

    #[test]
    fn nothing_changes_under_a_window() {
        let (_dir, app, room) = installed("swap-runs");
        // One that was there before the update came.
        let first = begin(app.program(), OLD, false, None);
        let Start::Go(second) = start(&app, OLD) else { panic!("it swapped") };
        assert_eq!(room.state(), Some(State::Ready(NEW)));
        drop(first);
        let Start::Go(third) = start(&app, OLD) else { panic!("it swapped") };
        drop((second, third));
        assert!(matches!(start(&app, OLD), Start::Leave(_)));
    }

    #[test]
    fn two_starts_at_the_same_time() {
        for _ in 0..20 {
            let (_dir, app, room) = installed("swap-two");
            let swaps = std::sync::atomic::AtomicU32::new(0);
            std::thread::scope(|s| {
                let one = || match start(&app, OLD) {
                    // It becomes the other one, which is of the version that is there.
                    Start::Stop => panic!("a first start should retry"),
                    Start::Leave(again) => {
                        swaps.fetch_add(u32::from(again.swapped.is_some()), std::sync::atomic::Ordering::Relaxed);
                        drop(again);
                        assert_eq!(programs_of(app.path()), NEW);
                        assert!(matches!(begin(app.program(), NEW, true, Some(&how())), Start::Go(_)));
                    }
                    // The others wait for this one to end.
                    Start::Go(_stay) => assert_eq!(programs_of(app.path()), OLD),
                };
                (0..4).for_each(|_| drop(s.spawn(one)));
            });
            assert!(swaps.into_inner() <= 1);
            let there = programs_of(app.path());
            assert!([programs_of(&room.other()), there] == [OLD, NEW] || there == OLD);
        }
    }

    #[test]
    fn a_second_start_waits_for_a_slow_check() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (_dir, app, room) = installed("swap-slow");
        let checks = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                let slow = |_: &Path, _: Version| {
                    checks.store(true, Ordering::Release);
                    std::thread::sleep(Duration::from_secs(6));
                    Ok(())
                };
                let how = How { check: &slow, guard: &|_| Ok(Guard::none()) };
                assert!(matches!(begin(app.program(), OLD, false, Some(&how)), Start::Leave(_)));
            });
            while !checks.load(Ordering::Acquire) {
                std::thread::sleep(HOLD);
            }
            // It never opens a window of the old version while that is taken away.
            assert!(matches!(begin(app.program(), OLD, false, Some(&how())), Start::Leave(Again { swapped: None, .. })));
        });
        assert_eq!(room.state(), Some(State::Trying(NEW)));
    }

    #[test]
    fn a_window_of_the_app_that_was_there_leaves() {
        let (_dir, app, room) = installed("swap-late");
        // It was begun before the swap, and gets to the lock after it.
        room.exchange().unwrap();
        assert!(matches!(begin(app.program(), OLD, false, Some(&how())), Start::Leave(Again { swapped: None, .. })));
        let Start::Leave(retry) = start(&app, OLD) else { panic!() };
        assert!(retry.failed(&io::ErrorKind::NotFound.into()).is_none());
        // But not for ever.
        assert!(matches!(begin(app.program(), OLD, true, Some(&how())), Start::Stop));
    }

    #[test]
    fn what_is_not_signed_any_more_is_not_used() {
        let (_dir, app, room) = installed("swap-bad");
        let how = How { check: &|_, _| Err("changed".into()), guard: &|_| panic!("too early") };
        assert!(matches!(begin(app.program(), OLD, false, Some(&how)), Start::Go(_)));
        assert!(programs_of(app.path()) == OLD && room.step().is_none() && !room.other().exists());
        // Nor without a guard, but then it waits.
        let (_dir, app, room) = installed("swap-alone");
        let how = How { check: &good, guard: &|_| Err(io::ErrorKind::NotFound.into()) };
        assert!(matches!(begin(app.program(), OLD, false, Some(&how)), Start::Go(_)));
        assert!(programs_of(app.path()) == OLD && room.state() == Some(State::Ready(NEW)));
    }

    #[test]
    fn never_back_to_an_older_version_by_an_update() {
        let (_dir, app, room) = installed("swap-older");
        // Somebody has put a newer one there by hand.
        std::fs::remove_dir_all(app.path()).unwrap();
        make_app(app.path(), Version([0, 0, 3]));
        assert!(matches!(start(&app, Version([0, 0, 3])), Start::Go(_)));
        assert_eq!((programs_of(app.path()), room.state()), (Version([0, 0, 3]), Some(State::Ready(NEW))));
    }

    #[test]
    fn the_guard_brings_the_old_one_back() {
        let (_dir, app, room) = installed("swap-guard");
        let Start::Leave(again) = start(&app, OLD) else { panic!() };
        drop(again);
        let looks = Cell::new(0);
        let lives = || looks.replace(looks.get() + 1) < 3;
        assert!(watch(&room, &app, lives, |_| {}));
        assert_eq!((programs_of(app.path()), room.state(), room.refuses(NEW), room.other().exists()), (OLD, None, true, false));
        assert_eq!(std::fs::read_to_string(room.dir().join("refused")).unwrap(), "0.0.2\n");
        assert_eq!(run(&app).0, OLD);

        // One that runs well is left alone, also if it ends right after that.
        let (_dir, app, room) = installed("swap-well");
        drop(start(&app, OLD));
        let lives = || {
            run(&app).1.trial().unwrap().well();
            false
        };
        assert!(!watch(&room, &app, lives, |_| {}));
        assert_eq!((programs_of(app.path()), room.refuses(NEW)), (NEW, false));

        // And so is one that somebody has started again.
        let (_dir, app, room) = installed("swap-again");
        drop(start(&app, OLD));
        let _other = run(&app);
        assert!(!watch(&room, &app, || false, |_| {}));
        assert_eq!(programs_of(app.path()), NEW);
    }

    #[test]
    fn rollback_survives_a_failed_refusal_and_interrupted_cleanup() {
        let (_dir, app, room) = installed("swap-full");
        drop(start(&app, OLD));
        let step = room.step().unwrap();
        std::fs::create_dir(room.dir().join("refused.new")).unwrap();
        rollback(&room, step, |_, _| Err(io::ErrorKind::StorageFull.into())).unwrap();
        assert_eq!(programs_of(app.path()), OLD);
        assert!(room.refuses(NEW) && room.step().is_none() && !room.other().exists());

        let (_dir, app, room) = installed("swap-unfinished");
        drop(run(&app));
        room.exchange().unwrap(); // cut before the fallback rename
        assert!(room.state().is_none() && room.refuses(NEW));
        assert_eq!(run(&app).0, OLD);
        assert!(room.refuses(NEW) && room.step().is_none() && !room.other().exists());
    }

    #[test]
    fn parallel_trials_count_both_and_cannot_recreate_a_finished_step() {
        let (_dir, app, room) = installed("swap-parallel");
        drop(start(&app, OLD));
        let (mut first, mut second) = std::thread::scope(|scope| {
            let one = scope.spawn(|| run(&app).1);
            let two = scope.spawn(|| run(&app).1);
            (one.join().unwrap(), two.join().unwrap())
        });
        assert_eq!(room.step().unwrap().starts, 2);
        first.trial().unwrap().well();
        second.trial().unwrap().ends();
        assert!(room.step().is_none() && !room.other().exists());
    }

    #[test]
    fn stale_trials_and_guards_leave_a_replacement_generation_alone() {
        let (dir, app, room) = installed("swap-stale");
        let trial = run(&app).1.trial().unwrap();
        let old = room.step().unwrap();
        std::fs::rename(app.path(), dir.join("away")).unwrap();
        make_app(app.path(), NEW);
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(app.path()).unwrap();
        let next = Step { app: (m.dev(), m.ino()), ..old };
        room.put_step(next).unwrap();
        trial.ends();
        trial.well();
        assert!(!watch_generation(&room, &app, old, || false, |_| {}));
        assert_eq!(room.step(), Some(next));
        assert_eq!(programs_of(&room.other()), OLD);
    }

    #[test]
    fn an_intermediate_success_keeps_every_higher_refusal() {
        let (_dir, app, room) = installed("swap-history");
        let (a, b) = (Version([0, 0, 4]), Version([0, 0, 3]));
        std::fs::write(room.dir().join("refused"), "0.0.5\n").unwrap();
        for version in [a, b] {
            room.clear().unwrap();
            make_app(&room.other(), version);
            room.is_ready(version).unwrap();
            drop(start(&app, OLD));
            assert!(watch(&room, &app, || false, |_| {}));
        }
        room.clear().unwrap();
        make_app(&room.other(), NEW);
        room.is_ready(NEW).unwrap();
        run(&app).1.trial().unwrap().well();
        let room = Room::find(&app).unwrap();
        assert!(room.refuses(a) && room.refuses(b) && room.refuses(Version([0, 0, 5])));
    }

    #[test]
    fn an_end_in_order_is_no_failed_start() {
        let (_dir, app, room) = installed("swap-ends");
        drop(start(&app, OLD));
        let guards = Cell::new(0);
        let guard = |_: &App| -> io::Result<Guard> {
            guards.set(guards.get() + 1);
            Ok(Guard::none())
        };
        let how = How { check: &good, guard: &guard };
        // The user quits it at once, more often than it may fail.
        for i in 0..=MOST_STARTS + 1 {
            let Start::Go(mut stay) = begin(app.program(), NEW, false, Some(&how)) else { panic!("it went back") };
            assert_eq!((guards.get(), room.step().unwrap().starts), (i, 1), "the first time there is one already");
            stay.trial().unwrap().ends();
            drop(stay);
            assert!(!watch(&room, &app, || false, |_| {}));
            assert_eq!((programs_of(app.path()), room.state(), room.refuses(NEW)), (NEW, Some(State::Trying(NEW)), false));
            assert!(room.other().exists(), "nobody knows yet whether it is any good");
        }
        // It is on trial still: now it crashes.
        drop(begin(app.program(), NEW, false, Some(&how)));
        assert!(watch(&room, &app, || false, |_| {}));
        assert_eq!((programs_of(app.path()), room.refuses(NEW)), (OLD, true));

        // And here it does well after all.
        let (_dir, app, room) = installed("swap-ends-well");
        drop(start(&app, OLD));
        run(&app).1.trial().unwrap().ends();
        run(&app).1.trial().unwrap().well();
        assert_eq!((run(&app).0, room.state(), room.refuses(NEW), room.other().exists()), (NEW, None, false, false));
    }

    #[test]
    fn without_a_guard_it_goes_back_after_some_starts() {
        let (_dir, app, room) = installed("swap-starts");
        drop(start(&app, OLD));
        for i in 1..=MOST_STARTS {
            assert_eq!(run(&app).0, NEW);
            assert_eq!(room.step().unwrap().starts, i);
        }
        let (running, mut stay) = run(&app);
        assert!(running == OLD && stay.trial().is_none() && room.refuses(NEW));
    }

    #[test]
    fn one_that_cannot_be_started_goes_back_at_once() {
        let (_dir, app, room) = installed("swap-exec");
        let Start::Leave(again) = start(&app, OLD) else { panic!() };
        // It is no program at all, so this comes back.
        let mut stay = again.become_it(&[]).unwrap();
        assert!(stay._lock.is_some() && stay.trial().is_none());
        assert_eq!((programs_of(app.path()), room.refuses(NEW)), (OLD, true));
    }

    #[test]
    fn a_swap_that_is_cut_off_anywhere() {
        // Forth, and a good run.
        let mut at = 0;
        loop {
            let (_dir, app, room) = installed("swap-cut");
            let done = until_cut(at, || {
                drop(start(&app, OLD));
                run(&app).1.trial().unwrap().well();
            });
            // All programs are of one version, whichever it is, and it starts and gets to its end.
            programs_of(app.path());
            let (running, mut stay) = run(&app);
            assert_eq!(running, NEW, "{at}");
            if let Some(trial) = stay.trial() {
                assert_eq!(programs_of(&room.other()), OLD, "{at}");
                trial.well();
            }
            assert!(room.state().is_none(), "{at}");
            assert!(room.clear().is_ok(), "{at}");
            if done {
                break;
            }
            at += 1;
        }
        assert!(at >= 5, "{at}");
        // And back.
        let mut at = 0;
        loop {
            let (_dir, app, room) = installed("swap-cut-back");
            drop(start(&app, OLD));
            let done = until_cut(at, || {
                assert!(watch(&room, &app, || false, |_| {}));
            });
            programs_of(app.path());
            let (running, mut stay) = run(&app);
            match stay.trial() {
                // It was not back yet: it may still do well.
                Some(trial) => {
                    assert_eq!(running, NEW, "{at}");
                    trial.well();
                    assert_eq!(room.refuses(NEW), false, "{at}");
                }
                None => assert_eq!((running, room.refuses(NEW), room.state()), (OLD, true, None), "{at}"),
            }
            if done {
                break;
            }
            at += 1;
        }
        assert!(at >= 5, "{at}");
    }

    #[test]
    fn the_helper_knows_its_own_words_only() {
        let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>().into_iter();
        assert!(help(OsStr::new("0123456789abcdef"), args(&["x"])).is_none());
        for what in [GUARD, AFTER] {
            assert!(help(OsStr::new(what), args(&[])).unwrap().is_err());
            assert!(help(OsStr::new(what), args(&["x", "y"])).unwrap().is_err());
        }
        // Its parent is another one than that, so it has ended.
        assert!(help(OsStr::new(AFTER), args(&["1", "/nowhere/window"])).unwrap().is_err());
    }
}
