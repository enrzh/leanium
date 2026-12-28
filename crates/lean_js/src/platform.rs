//! Process-wide V8 initialisation.

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use v8::PagePermission;

use crate::error::{JsError, JsErrorKind};
use crate::messages::{Mail, Mailbox};
use crate::{ffi, stores};

/// How V8 executes code.
///
/// V8 reads this from process-wide flags that are frozen once it starts, so
/// the first [`JsRuntime`](crate::JsRuntime) of a process decides for all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JsMode {
    /// The full pipeline: interpreter, baseline and optimising compilers.
    #[default]
    Jit,
    /// Interpreter only: no executable memory, no WebAssembly, slower code.
    Jitless,
}

/// To be counted up when the runtime comes to use V8 in a way that its own
/// version does not tell, and code caches from before should not be used.
pub(crate) const FORMAT: u64 = 1;

/// The mode and the stack size in KB that V8 was started with.
static ACTIVE: OnceLock<(JsMode, Option<usize>)> = OnceLock::new();

/// Starts V8 on first use. Fails if it already runs with other settings; no
/// stack size means any will do.
pub(crate) fn ensure_initialized(mode: JsMode, stack_size: Option<usize>) -> Result<(), JsError> {
    let stack_kb = stack_size.map(|bytes| (bytes >> 10).max(64));
    let active = *ACTIVE.get_or_init(|| {
        if mode == JsMode::Jitless {
            v8::V8::set_flags_from_string("--jitless");
        }
        if let Some(kb) = stack_kb {
            // The per-isolate setting is overwritten while V8 15.8 creates
            // the isolate, which leaves the flag.
            v8::V8::set_flags_from_string(&format!("--stack-size={kb}"));
        }
        // V8 builds the code of its compilers on their threads. If the heap is
        // full there, it calls `ffi::near_heap_limit` on that thread, inside a
        // `HandleScope` of the isolate, whose fields are plain numbers that the
        // thread of the page writes as well. The page then went on with handles
        // that were overwritten or without a scope, and V8 ended the process.
        // It did so, too, if the limit was put back at that moment. No callback
        // can prevent that. Sparkplug and Maglev could leave that one step to the
        // page's thread (`--no-maglev-build-code-on-background`), but Turbofan
        // has no switch for it. So they all compile there.
        if mode == JsMode::Jit {
            v8::V8::set_flags_from_string("--no-concurrent-sparkplug");
            v8::V8::set_flags_from_string("--no-concurrent-recompilation");
        }
        // With loop unrolling, V8 15.8 never sees a termination request in
        // some optimised loops, e.g. `for (;;) a.push(new Array(100))`. Such
        // a loop could neither be interrupted nor stopped at the heap limit.
        v8::V8::set_flags_from_string("--no-turboshaft-loop-unrolling");
        // Otherwise V8 compiles the functions on the stack again to tell the
        // lines of an error. With large functions, as libraries have, one
        // error that a page catches took 3 ms. The lines take 1% of its heap.
        // The prelude in a snapshot goes without: its functions are small, and
        // hardly anyone asks for their lines.
        if !crate::snapshot::is_made() {
            v8::V8::set_flags_from_string("--no-enable-lazy-source-positions");
        }
        // 1 GiB for one memory of WebAssembly on Unix. What all of a page have together
        // is limited by `stores`.
        v8::V8::set_flags_from_string(if cfg!(unix) {
            "--wasm-max-mem-pages=16384"
        } else {
            "--wasm-max-mem-pages=8192"
        });
        // What a closed page leaves behind goes back to the system at once. V8
        // would keep it for other isolates, and only ever clean up when one of
        // them is told of memory pressure.
        v8::V8::set_flags_from_string("--no-memory-pool-share-memory-on-teardown");
        // Two workers are enough for concurrent marking and compilation; the
        // default is one per core.
        let platform = v8::new_custom_platform(2, false, false, Platform).make_shared();
        v8::V8::initialize_platform(platform);
        v8::V8::initialize();
        (mode, stack_kb)
    });
    if active.0 == mode && (stack_kb.is_none() || stack_kb == active.1) {
        Ok(())
    } else {
        Err(JsError::new(
            JsErrorKind::Config,
            format!(
                "V8 already runs in this process with mode {:?} and stack size {:?} KB",
                active.0, active.1
            ),
        ))
    }
}

/// How much stack V8 uses at most.
pub(crate) fn stack_size() -> usize {
    ACTIVE.get().and_then(|a| a.1).unwrap_or(984) << 10
}

/// Runs the foreground work V8 has queued, such as finishing a concurrent GC.
pub(crate) fn pump(isolate: &v8::Isolate) {
    let key = ffi::isolate_key(isolate);
    loop {
        // A statement of its own, so that the lock is not held while the task
        // runs: it may queue others.
        let next = tasks().get_mut(&key).and_then(Queue::next);
        let Some(task) = next else { return };
        task.run();
    }
}

/// What V8 wants done on the thread of an isolate.
#[derive(Default)]
struct Queue {
    ready: VecDeque<v8::Task>,
    delayed: Vec<(Instant, v8::Task)>,
    /// The isolate is going away: nothing will run any more.
    closed: bool,
    /// Who is told when another thread has queued something, such as a module of
    /// WebAssembly that is compiled: the runtime may be asleep.
    mail: Weak<Mailbox>,
    told: bool,
    /// The thread that the runtime was last seen on.
    thread: Option<ThreadId>,
}

impl Queue {
    fn next(&mut self) -> Option<v8::Task> {
        let task = self.take_due();
        if task.is_none() {
            self.told = false;
            self.thread = Some(std::thread::current().id());
        }
        task
    }

    /// The mailbox, if there has to be a letter for the task that came just now.
    fn to_tell(&mut self) -> Option<Arc<Mailbox>> {
        if self.told || self.thread == Some(std::thread::current().id()) {
            return None;
        }
        let mail = self.mail.upgrade();
        self.told = mail.is_some();
        mail
    }

    fn take_due(&mut self) -> Option<v8::Task> {
        if let Some(task) = self.ready.pop_front() {
            return Some(task);
        }
        if self.delayed.is_empty() {
            return None;
        }
        let now = Instant::now();
        let due = self.delayed.iter().position(|(at, _)| *at <= now)?;
        Some(self.delayed.remove(due).1)
    }
}

type Queues = HashMap<usize, Queue>;

/// By the address of the isolate.
fn tasks() -> MutexGuard<'static, Queues> {
    static TASKS: OnceLock<Mutex<Queues>> = OnceLock::new();
    TASKS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Call it for an isolate that was just made, in case its address had been
/// another's.
pub(crate) fn open_tasks(isolate: &v8::Isolate, mail: &Arc<Mailbox>) {
    let mut tasks = tasks();
    let queue = tasks.entry(ffi::isolate_key(isolate)).or_default();
    queue.closed = false;
    queue.told = false;
    queue.mail = Arc::downgrade(mail);
    queue.thread = Some(std::thread::current().id());
}

/// Drops the work of an isolate that is about to be disposed, and what is
/// queued for it from now on.
pub(crate) fn close_tasks(isolate: &v8::Isolate) {
    let queue = Queue {
        closed: true,
        ..Queue::default()
    };
    // Dropped after the lock is released, as it calls into V8.
    let old = tasks().insert(ffi::isolate_key(isolate), queue);
    drop(old);
}

/// Forgets an isolate, to be dropped after it.
pub(crate) struct Forget(usize);

impl Forget {
    pub fn new(isolate: &v8::Isolate) -> Forget {
        Forget(ffi::isolate_key(isolate))
    }
}

impl Drop for Forget {
    fn drop(&mut self) {
        let mut tasks = tasks();
        // If it is open, another isolate has got the address meanwhile.
        if tasks.get(&self.0).is_some_and(|queue| queue.closed) {
            tasks.remove(&self.0);
        }
    }
}

/// Makes the system's `malloc` return memory when it is freed, by starting
/// the program again with `MallocSpaceEfficient=1` in its environment. Call it
/// first thing in `main`, before there are threads, windows or open files:
/// what `main` did up to then happens twice. It returns in the new process,
/// or if there is nothing to do or it did not work.
///
/// The `malloc` of recent macOS versions keeps blocks from 8 KB up for good
/// once they are freed, and nothing but this makes it let go of them:
/// `malloc_zone_pressure_relief` does nothing there. V8 compiles in such
/// blocks, so that each page that was ever open leaves some megabytes behind,
/// of which none is in use. Does nothing on other systems.
pub fn use_lean_malloc() {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::process::CommandExt;
        const NAME: &str = "MallocSpaceEfficient";
        if std::env::var_os(NAME).is_some() {
            return;
        }
        let Ok(program) = std::env::current_exe() else {
            return;
        };
        let mut args = std::env::args_os();
        let mut command = std::process::Command::new(program);
        if let Some(name) = args.next() {
            command.arg0(name);
        }
        // Only comes back if it failed.
        let _ = command.args(args).env(NAME, "1").exec();
    }
}


/// V8's default platform, except that its tasks wait in [`tasks`], and that
/// memory V8 gives up is really given back, see [`ffi::give_back`].
struct Platform;

fn queue(isolate: *mut c_void, task: v8::Task, delay: Option<f64>) {
    let (refused, mail) = {
        let mut tasks = tasks();
        let queue = tasks.entry(isolate as usize).or_default();
        if queue.closed {
            (Some(task), None)
        } else {
            let mut mail = None;
            match delay {
                None => {
                    queue.ready.push_back(task);
                    mail = queue.to_tell();
                }
                Some(seconds) => {
                    let delay = Duration::try_from_secs_f64(seconds).unwrap_or_default();
                    queue.delayed.push((Instant::now() + delay, task));
                }
            }
            (None, mail)
        }
    };
    drop(refused);
    if let Some(mail) = mail {
        mail.push(Mail::Platform);
    }
}

/// Address ranges for machine code. They are made in a way of their own, so
/// their pages are left alone; V8 decommits them by itself.
static CODE: Mutex<Vec<Range<usize>>> = Mutex::new(Vec::new());

fn code_ranges() -> MutexGuard<'static, Vec<Range<usize>>> {
    CODE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl v8::PlatformImpl for Platform {
    fn post_task(&self, isolate: *mut c_void, task: v8::Task) {
        queue(isolate, task, None);
    }
    // Tasks only ever run from the outermost loop, so all are non-nestable.
    fn post_non_nestable_task(&self, isolate: *mut c_void, task: v8::Task) {
        queue(isolate, task, None);
    }
    fn post_delayed_task(&self, isolate: *mut c_void, task: v8::Task, seconds: f64) {
        queue(isolate, task, Some(seconds));
    }
    fn post_non_nestable_delayed_task(&self, isolate: *mut c_void, task: v8::Task, seconds: f64) {
        queue(isolate, task, Some(seconds));
    }

    fn wrap_page_allocator(&self) -> bool {
        cfg!(unix)
    }
    fn on_allocate_pages(&self, _length: usize, alignment: usize, _: PagePermission) -> bool {
        stores::reserving(alignment);
        true
    }
    fn on_pages_allocated(&self, at: *mut c_void, length: usize, access: PagePermission) {
        use PagePermission::{NoAccessWillJitLater, ReadExecute, ReadWriteExecute};
        let code = matches!(access, NoAccessWillJitLater | ReadWriteExecute | ReadExecute);
        if code && !at.is_null() {
            code_ranges().push(at as usize..at as usize + length);
        }
        if access == PagePermission::NoAccess {
            stores::reserved(at as usize);
        }
    }
    fn on_free_pages(&self, at: *mut c_void, _length: usize) {
        code_ranges().retain(|range| range.start != at as usize);
        stores::freed(at as usize);
    }
    fn on_set_permissions(&self, at: *mut c_void, length: usize, access: PagePermission) -> bool {
        if access == PagePermission::NoAccess
            && !code_ranges().iter().any(|range| range.contains(&(at as usize)))
        {
            stores::decommit(at as usize);
            ffi::give_back(at, length);
        }
        access != PagePermission::ReadWrite || stores::commit(at as usize, length)
    }
}
