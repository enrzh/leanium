//! Memory pressure as an event, for programs that sleep while nothing happens.
//!
//! - macOS: a dispatch source of type `MEMORYPRESSURE`.
//! - Linux: PSI triggers on `/proc/pressure/memory` and the `memory.events`
//!   file of the process's cgroup, which `poll` waits for on a thread.

use std::fmt;
use std::io;

use crate::{OsPressureConfig, PressureLevel};

/// Calls a function whenever the system's memory pressure changes, until it is
/// dropped.
///
/// The function runs on a thread of the system's (macOS) or of the watch's own
/// (Linux), one call at a time. It should only pass the news on, for example
/// wake the event loop, which then asks [`OsPressure`](crate::OsPressure); that
/// also knows about the footprint. There is no first call for the level at the
/// start. A call that has begun when the watch is dropped goes on.
pub struct PressureWatch {
    _source: imp::Source,
}

impl PressureWatch {
    /// Starts watching. Of `config`, Linux uses the PSI thresholds; the rest
    /// belongs to [`OsPressure`](crate::OsPressure). An error means that the
    /// system has no such signal, and that the caller has to poll.
    pub fn new(
        config: &OsPressureConfig,
        changed: impl FnMut(PressureLevel) + Send + 'static,
    ) -> io::Result<PressureWatch> {
        Ok(PressureWatch {
            _source: imp::Source::new(config, Box::new(changed))?,
        })
    }
}

impl fmt::Debug for PressureWatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PressureWatch")
    }
}

type Callback = Box<dyn FnMut(PressureLevel) + Send>;

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use std::ffi::c_void;

    /// `struct dispatch_source_type_s`, only used by address.
    #[repr(C)]
    pub(super) struct SourceType([u8; 0]);
    type Function = unsafe extern "C" fn(*mut c_void);

    // <dispatch/dispatch.h>, part of libSystem. Objects are reference-counted
    // pointers.
    extern "C" {
        static _dispatch_source_type_memorypressure: SourceType;
        fn dispatch_get_global_queue(class: isize, flags: usize) -> *mut c_void;
        fn dispatch_source_create(
            kind: *const SourceType,
            handle: usize,
            mask: usize,
            queue: *mut c_void,
        ) -> *mut c_void;
        fn dispatch_set_context(object: *mut c_void, context: *mut c_void);
        fn dispatch_source_set_event_handler_f(source: *mut c_void, handler: Function);
        fn dispatch_source_set_cancel_handler_f(source: *mut c_void, handler: Function);
        fn dispatch_source_get_data(source: *mut c_void) -> usize;
        fn dispatch_resume(object: *mut c_void);
        fn dispatch_source_cancel(source: *mut c_void);
        fn dispatch_release(object: *mut c_void);
    }

    const WARN: usize = 2;
    const CRITICAL: usize = 4;
    /// `NORMAL | WARN | CRITICAL`
    const ALL: usize = 7;
    /// `QOS_CLASS_UTILITY`
    const UTILITY: isize = 0x11;

    /// What the handlers get. Freed by the cancel handler, which is the last.
    struct Context {
        source: *mut c_void,
        changed: Callback,
    }

    unsafe extern "C" fn event(context: *mut c_void) {
        // SAFETY: the pointer is the `Context` of `Source::start`. Handlers of
        // one source never run at the same time, and the one that frees it
        // runs after all others, so the access is exclusive.
        let context = unsafe { &mut *context.cast::<Context>() };
        // SAFETY: called in the handler of this source, as is required; the
        // source lives until its cancel handler has run.
        let data = unsafe { dispatch_source_get_data(context.source) };
        (context.changed)(if data & CRITICAL != 0 {
            PressureLevel::Critical
        } else if data & WARN != 0 {
            PressureLevel::Moderate
        } else {
            PressureLevel::None
        });
    }

    unsafe extern "C" fn canceled(context: *mut c_void) {
        // SAFETY: made by `Box::into_raw` in `start`. This handler runs once,
        // after the last event handler.
        drop(unsafe { Box::from_raw(context.cast::<Context>()) });
    }

    pub(super) struct Source(pub(super) *mut c_void);

    // SAFETY: dispatch objects may be used from any thread, and the callback,
    // which is called and dropped on another one, is `Send`.
    unsafe impl Send for Source {}
    // SAFETY: a shared `Source` offers nothing to call.
    unsafe impl Sync for Source {}

    impl Source {
        pub fn new(_: &OsPressureConfig, changed: Callback) -> io::Result<Source> {
            let kind = &raw const _dispatch_source_type_memorypressure;
            Source::start(kind, ALL, changed)
        }

        pub(super) fn start(kind: *const SourceType, mask: usize, changed: Callback) -> io::Result<Source> {
            // SAFETY: `kind` is one of the system's source types, which need no
            // handle here, with a mask of its flags. A global queue lives
            // forever. The new source is suspended and nobody else knows it,
            // so it can be set up; the handlers fit `context`, which stays
            // valid until `canceled`. `dispatch_resume` starts it, once.
            unsafe {
                let queue = dispatch_get_global_queue(UTILITY, 0);
                let source = dispatch_source_create(kind, 0, mask, queue);
                if source.is_null() {
                    return Err(io::ErrorKind::Unsupported.into());
                }
                let context = Box::new(Context { source, changed });
                dispatch_set_context(source, Box::into_raw(context).cast());
                dispatch_source_set_event_handler_f(source, event);
                dispatch_source_set_cancel_handler_f(source, canceled);
                dispatch_resume(source);
                Ok(Source(source))
            }
        }
    }

    impl Drop for Source {
        fn drop(&mut self) {
            // SAFETY: we own one reference and use it for the last time. The
            // system keeps the source until `canceled` has run.
            unsafe {
                dispatch_source_cancel(self.0);
                dispatch_release(self.0);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::mpsc;
        use std::time::Duration;

        extern "C" {
            // Events that a program makes itself; otherwise the same machinery.
            static _dispatch_source_type_data_or: SourceType;
            fn dispatch_source_merge_data(source: *mut c_void, value: usize);
        }

        #[test]
        fn events_arrive_and_the_callback_is_freed() {
            let (tx, rx) = mpsc::channel();
            let kind = &raw const _dispatch_source_type_data_or;
            let source = Source::start(kind, 0, Box::new(move |l| tx.send(l).unwrap())).unwrap();
            for (data, level) in [
                (WARN, PressureLevel::Moderate),
                (CRITICAL, PressureLevel::Critical),
                (1, PressureLevel::None),
            ] {
                // SAFETY: a live source of a data type.
                unsafe { dispatch_source_merge_data(source.0, data) };
                assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok(level));
            }
            drop(source);
            // The sender goes away with the callback.
            let end = rx.recv_timeout(Duration::from_secs(10));
            assert_eq!(end, Err(mpsc::RecvTimeoutError::Disconnected));
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use crate::pressure::system_level;
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Seek, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    /// Milliseconds between two looks while there is pressure.
    const WHILE_SHORT: i32 = 2_000;
    /// The same without PSI, when nothing would wake us.
    const WITHOUT_PSI: i32 = 5_000;

    /// Closing the pipe ends the thread.
    pub(super) struct Source {
        _stop: io::PipeWriter,
    }

    impl Source {
        pub fn new(config: &OsPressureConfig, changed: Callback) -> io::Result<Source> {
            let (stopped, stop) = io::pipe()?;
            let watch = Watch {
                config: *config,
                some: trigger("some", config.psi_some_moderate),
                full: trigger("full", config.psi_full_critical),
                group: Group::open(),
                stopped,
            };
            std::thread::Builder::new()
                .name("memory-pressure".into())
                .stack_size(128 * 1024)
                .spawn(move || watch.run(changed))?;
            Ok(Source { _stop: stop })
        }
    }

    /// A file that polls as ready when tasks have waited for memory for
    /// `percent` of the last two seconds.
    fn trigger(kind: &str, percent: f32) -> Option<File> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open("/proc/pressure/memory")
            .ok()?;
        file.write_all(trigger_text(kind, percent).as_bytes()).ok()?;
        Some(file)
    }

    /// The `memory.events` of our cgroup (version 2) and its last counts.
    struct Group {
        file: File,
        last: GroupEvents,
    }

    impl Group {
        fn open() -> Option<Group> {
            let groups = std::fs::read_to_string("/proc/self/cgroup").ok()?;
            let path = group_path(&groups)?;
            let file = File::open(format!("/sys/fs/cgroup{path}/memory.events")).ok()?;
            let mut group = Group { file, last: GroupEvents::default() };
            group.news()?;
            Some(group)
        }

        /// What happened since the last call; reading also arms `poll` again.
        fn news(&mut self) -> Option<PressureLevel> {
            let mut text = String::new();
            self.file.rewind().ok()?;
            self.file.read_to_string(&mut text).ok()?;
            let now = parse_group_events(&text);
            Some(std::mem::replace(&mut self.last, now).level_after(now))
        }
    }

    struct Watch {
        config: OsPressureConfig,
        some: Option<File>,
        full: Option<File>,
        group: Option<Group>,
        stopped: io::PipeReader,
    }

    impl Watch {
        fn run(mut self, mut changed: Callback) {
            let mut level = system_level(&self.config);
            loop {
                let fd = |f: Option<&File>, events| libc::pollfd {
                    // Negative ones are skipped by `poll`.
                    fd: f.map_or(-1, |f| f.as_raw_fd()),
                    events,
                    revents: 0,
                };
                let mut fds = [
                    libc::pollfd {
                        fd: self.stopped.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    fd(self.some.as_ref(), libc::POLLPRI),
                    fd(self.full.as_ref(), libc::POLLPRI),
                    fd(self.group.as_ref().map(|g| &g.file), libc::POLLPRI),
                ];
                let timeout = if level != PressureLevel::None {
                    WHILE_SHORT
                } else if self.some.is_none() {
                    WITHOUT_PSI
                } else {
                    -1
                };
                // SAFETY: `fds` is an array of that many `pollfd`s, borrowed
                // for the call; the files stay open during it.
                let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
                if n < 0 {
                    if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return;
                }
                let [stop, some, full, group] = fds.map(|f| f.revents);
                if stop != 0 {
                    return;
                }
                let mut now = system_level(&self.config);
                // A trigger can be taken away; without `POLLPRI` it is of no use.
                for (file, got, means) in [
                    (&mut self.some, some, PressureLevel::Moderate),
                    (&mut self.full, full, PressureLevel::Critical),
                ] {
                    if got & libc::POLLPRI != 0 {
                        now = now.max(means);
                    } else if got != 0 {
                        *file = None;
                    }
                }
                if group != 0 {
                    match self.group.as_mut().and_then(Group::news) {
                        Some(news) => now = now.max(news),
                        None => self.group = None,
                    }
                }
                if now != level {
                    level = now;
                    changed(level);
                }
            }
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod imp {
    use super::*;

    pub(super) struct Source;

    impl Source {
        pub fn new(_: &OsPressureConfig, _: Callback) -> io::Result<Source> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }
}

/// What to write to a PSI file. The kernel gives ordinary users triggers only
/// for windows of whole multiples of two seconds.
#[cfg(any(target_os = "linux", test))]
fn trigger_text(kind: &str, percent: f32) -> String {
    const WINDOW: f32 = 2_000_000.0;
    let stall = (WINDOW * (percent / 100.0).clamp(0.001, 1.0)) as u32;
    format!("{kind} {stall} {}\0", WINDOW as u32)
}

/// The path of the version 2 group in `/proc/self/cgroup`.
#[cfg(any(target_os = "linux", test))]
fn group_path(text: &str) -> Option<&str> {
    let path = text.lines().find_map(|l| l.strip_prefix("0::"))?;
    Some(path.trim_end_matches('/'))
}

/// How often a cgroup was throttled, hit its limit, or lost a process.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct GroupEvents {
    high: u64,
    max: u64,
    oom: u64,
}

#[cfg(any(target_os = "linux", test))]
impl GroupEvents {
    fn level_after(self, now: GroupEvents) -> PressureLevel {
        if now.max > self.max || now.oom > self.oom {
            PressureLevel::Critical
        } else if now.high > self.high {
            PressureLevel::Moderate
        } else {
            PressureLevel::None
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn parse_group_events(text: &str) -> GroupEvents {
    let count = |key: &str| {
        let mut words = text.lines().map(|l| l.split_ascii_whitespace());
        let value = words.find_map(|mut w| (w.next() == Some(key)).then(|| w.next())?);
        value.and_then(|v| v.parse().ok()).unwrap_or(0)
    };
    GroupEvents {
        high: count("high"),
        max: count("max"),
        oom: count("oom"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_files_are_understood() {
        assert_eq!(trigger_text("some", 10.0), "some 200000 2000000\0");
        assert_eq!(trigger_text("full", 0.0), "full 2000 2000000\0");
        let v2 = "1:name=systemd:/x\n0::/user.slice/app.scope\n";
        assert_eq!(group_path(v2), Some("/user.slice/app.scope"));
        assert_eq!(group_path("0::/\n"), Some(""));
        assert_eq!(group_path("4:memory:/x\n"), None);
        let a = parse_group_events("low 0\nhigh 3\nmax 1\noom 0\noom_kill 0\n");
        assert_eq!(a, GroupEvents { high: 3, max: 1, oom: 0 });
        assert_eq!(a.level_after(a), PressureLevel::None);
        assert_eq!(a.level_after(GroupEvents { high: 4, ..a }), PressureLevel::Moderate);
        assert_eq!(a.level_after(GroupEvents { high: 4, max: 2, ..a }), PressureLevel::Critical);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn watches_come_and_go() {
        let (tx, rx) = std::sync::mpsc::channel::<PressureLevel>();
        for _ in 0..100 {
            let tx = tx.clone();
            let watch = PressureWatch::new(&OsPressureConfig::default(), move |l| {
                let _ = tx.send(l);
            });
            drop(watch.unwrap());
        }
        drop(tx);
        // All callbacks are freed.
        while let Ok(_level) = rx.recv_timeout(std::time::Duration::from_secs(10)) {}
        let end = rx.recv_timeout(std::time::Duration::from_secs(1));
        assert_eq!(end, Err(std::sync::mpsc::RecvTimeoutError::Disconnected));
    }
}
