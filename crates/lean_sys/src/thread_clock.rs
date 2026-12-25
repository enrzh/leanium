//! The CPU time of one thread, read from any other.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// Tells the CPU time, that of the user and of the system, of the thread that
/// made it. Any thread may ask.
///
/// Time in which the thread waits, or in which the machine is busy with others,
/// does not count. On macOS the system adds up what a thread has used when it
/// is interrupted or waits: for one that runs without a pause the answer may be
/// 10 ms old. It is never too large.
///
/// Once the thread has ended the answer is `None`, from the moment its
/// thread-local variables are dropped, so at the latest when it has been joined.
/// The number of a thread that has ended may be given to a new one, and must
/// not be asked about any more. That cannot happen: the thread notes its end
/// under a lock when it drops its thread-local variables, while it is still
/// there, and the time is read under the same lock, only if there is no such
/// note.
///
/// Not for the child of a `fork`, which has none of the other threads.
#[derive(Debug)]
pub struct ThreadClock {
    alive: Arc<Mutex<bool>>,
    source: Option<imp::Source>,
}

/// Belongs to a thread, and is dropped by it at its end.
struct Life(Arc<Mutex<bool>>);

impl Drop for Life {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = false;
    }
}

thread_local! {
    static LIFE: Life = Life(Arc::new(Mutex::new(true)));
}

impl ThreadClock {
    /// The clock of the thread that calls this. One made while the thread drops
    /// its thread-local variables may tell nothing.
    pub fn current() -> ThreadClock {
        match LIFE.try_with(|life| life.0.clone()) {
            Ok(alive) => ThreadClock { alive, source: imp::Source::current() },
            Err(_) => ThreadClock { alive: Arc::default(), source: None },
        }
    }

    /// The CPU time the thread has used since it began, or `None` if it has
    /// ended or the system does not say.
    pub fn time(&self) -> Option<Duration> {
        let alive = self.alive.lock().unwrap_or_else(PoisonError::into_inner);
        // The lock is held until the time is read.
        if *alive { self.source.as_ref()?.time() } else { None }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::mem::MaybeUninit;
    use std::time::Duration;

    use libc::{mach_port_t, thread_basic_info, KERN_SUCCESS, THREAD_BASIC_INFO, THREAD_BASIC_INFO_COUNT};

    extern "C" {
        static mach_task_self_: mach_port_t;
        fn mach_thread_self() -> mach_port_t;
        fn mach_port_deallocate(task: mach_port_t, name: mach_port_t) -> libc::kern_return_t;
    }

    /// A reference to the port of a thread. The name stays taken for as long as
    /// there is one, also after the end of the thread.
    #[derive(Debug)]
    pub struct Source(mach_port_t);

    impl Source {
        pub fn current() -> Option<Source> {
            // SAFETY: the call has no conditions. It returns a reference that
            // is ours, or 0; `drop` gives it back.
            let port = unsafe { mach_thread_self() };
            (port != 0).then_some(Source(port))
        }

        /// `THREAD_EXTENDED_INFO` counts in nanoseconds, but measured it is no finer: both
        /// move by whole microseconds, and only every 10 ms while the thread runs.
        pub fn time(&self) -> Option<Duration> {
            let mut info = MaybeUninit::<thread_basic_info>::uninit();
            let mut count = THREAD_BASIC_INFO_COUNT;
            // SAFETY: `info` has room for `count` integers, which is the size
            // of what this flavor writes, and the port is ours.
            let result = unsafe { libc::thread_info(self.0, THREAD_BASIC_INFO as _, info.as_mut_ptr().cast(), &mut count) };
            if result != KERN_SUCCESS || count < THREAD_BASIC_INFO_COUNT {
                return None;
            }
            // SAFETY: the call succeeded and has written all of it.
            let info = unsafe { info.assume_init() };
            let of = |t: libc::time_value_t| {
                Some(Duration::new(t.seconds.try_into().ok()?, 0) + Duration::from_micros(t.microseconds.try_into().ok()?))
            };
            Some(of(info.user_time)? + of(info.system_time)?)
        }
    }

    impl Drop for Source {
        fn drop(&mut self) {
            // SAFETY: gives back the one reference from `current`. There is no
            // copy of the name, as `Source` cannot be cloned.
            unsafe { mach_port_deallocate(mach_task_self_, self.0) };
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::mem::MaybeUninit;
    use std::time::Duration;

    extern "C" {
        /// Not in `libc` for Linux. In glibc and musl.
        fn pthread_getcpuclockid(thread: libc::pthread_t, clock: *mut libc::clockid_t) -> libc::c_int;
    }

    /// The clock of a thread, which has the number of the thread in it.
    #[derive(Debug)]
    pub struct Source(libc::clockid_t);

    impl Source {
        pub fn current() -> Option<Source> {
            let mut clock = MaybeUninit::uninit();
            // SAFETY: the thread is the one that calls, so it has not ended,
            // and `clock` has room for the answer.
            let result = unsafe { pthread_getcpuclockid(libc::pthread_self(), clock.as_mut_ptr()) };
            // SAFETY: the call succeeded and has written it.
            (result == 0).then(|| Source(unsafe { clock.assume_init() }))
        }

        /// Only while the thread is there.
        pub fn time(&self) -> Option<Duration> {
            let mut time = MaybeUninit::<libc::timespec>::uninit();
            // SAFETY: `time` has room for the answer. A clock that is not there
            // gives an error.
            let result = unsafe { libc::clock_gettime(self.0, time.as_mut_ptr()) };
            if result != 0 {
                return None;
            }
            // SAFETY: the call succeeded and has written it.
            let time = unsafe { time.assume_init() };
            Some(Duration::new(time.tv_sec.try_into().ok()?, time.tv_nsec.try_into().ok()?))
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod imp {
    #[derive(Debug)]
    pub struct Source;

    impl Source {
        pub fn current() -> Option<Source> {
            None
        }

        pub fn time(&self) -> Option<std::time::Duration> {
            None
        }
    }
}
