//! Last words: when a fatal signal ends the process, a prepared record goes to
//! a pipe first, so that whoever holds the other end knows that it was a crash
//! and which thread it was. Nothing else changes: afterwards the signal does
//! what it would have done, crash report of the system included.

#[cfg(unix)]
use std::io;
#[cfg(unix)]
use std::os::fd::{AsRawFd, OwnedFd};
#[cfg(unix)]
use std::sync::atomic::AtomicI32;
use std::sync::atomic::{AtomicU64, Ordering};

/// Bytes of the value that tells a record from anything else in the pipe.
pub const KEY: usize = 16;
/// Bytes of a record: the key, the signal, and the job of the thread that has
/// crashed; 0 for none.
pub const CRASH_RECORD: usize = KEY + 8 + 8;

/// What was going on when the process crashed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Crash {
    /// The number of the signal.
    pub signal: u32,
    /// The job of the thread that has crashed, if it had one.
    pub culprit: Option<u64>,
}

impl Crash {
    /// Reads the last record with this key in `bytes`, if there is one.
    pub fn read(bytes: &[u8], key: &[u8; KEY]) -> Option<Crash> {
        let record = bytes.windows(CRASH_RECORD).rfind(|w| w.starts_with(key))?;
        let mut numbers = record[KEY..].chunks_exact(8).map(|b| u64::from_le_bytes(b.try_into().unwrap_or_default()));
        let signal = numbers.next()? as u32;
        let culprit = numbers.next().filter(|&n| n != 0);
        Some(Crash { signal, culprit })
    }
}

/// A thread with a job. `name` is 0 while the slot is free.
struct Slot {
    name: AtomicU64,
    thread: AtomicU64,
}

/// More threads than this are not told apart.
const SLOTS: usize = 1024;
static JOBS: [Slot; SLOTS] = [const { Slot { name: AtomicU64::new(0), thread: AtomicU64::new(0) } }; SLOTS];

/// The job of the current thread, for the record of a crash. It ends when this
/// is dropped.
#[derive(Debug)]
pub struct Job(Option<usize>);

impl Job {
    /// The current thread begins the job `name`; 0 is none. Several threads can
    /// have the same one.
    pub fn begin(name: u64) -> Job {
        let free = |s: &Slot| s.name.compare_exchange(0, name, Ordering::AcqRel, Ordering::Relaxed).is_ok();
        let slot = if name == 0 { None } else { JOBS.iter().position(free) };
        if let Some(i) = slot {
            JOBS[i].thread.store(thread_id(), Ordering::Release);
        }
        Job(slot)
    }
}

/// The name of the job of the current thread; 0 if it has none.
pub fn current_job() -> u64 {
    let me = thread_id();
    let own = JOBS.iter().find(|s| s.thread.load(Ordering::Acquire) == me);
    own.map_or(0, |s| s.name.load(Ordering::Acquire))
}

/// Work for another thread, which has the job of the current one meanwhile. For
/// every thread that is started for a page.
pub fn same_job<T>(work: impl FnOnce() -> T) -> impl FnOnce() -> T {
    let name = current_job();
    move || {
        let _job = Job::begin(name);
        work()
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if let Some(i) = self.0 {
            JOBS[i].thread.store(0, Ordering::Release);
            JOBS[i].name.store(0, Ordering::Release);
        }
    }
}

/// Where the record goes; -1 for nowhere.
#[cfg(unix)]
static PIPE: AtomicI32 = AtomicI32::new(-1);
#[cfg(any(unix, test))]
static KEYS: [AtomicU64; KEY / 8] = [const { AtomicU64::new(0) }; KEY / 8];

/// From now on, a crash writes a record with `key` into `pipe`, which stays open
/// until the process has ended. A second call only changes the pipe and the key.
/// On systems other than macOS and Linux this is an error.
///
/// Handlers that are there already (Rust has one that reports stack overflows)
/// are called afterwards if an instruction has faulted. Those installed later replace this one.
#[cfg(unix)]
pub fn tell_crashes(pipe: OwnedFd, key: &[u8; KEY]) -> io::Result<()> {
    PIPE.store(-1, Ordering::Release);
    for (k, b) in KEYS.iter().zip(key.chunks_exact(8)) {
        k.store(u64::from_ne_bytes(b.try_into().unwrap_or_default()), Ordering::Release);
    }
    imp::install()?;
    let fd = pipe.as_raw_fd();
    // It must outlive every thread that may crash.
    std::mem::forget(pipe);
    PIPE.store(fd, Ordering::Release);
    Ok(())
}

/// A crash is nobody's business any more: the program is about to end.
#[cfg(unix)]
pub fn keep_crashes_quiet() {
    PIPE.store(-1, Ordering::Release);
}

/// Closes everything that was inherited but standard input, output and error.
/// For small programs at their start, before they open anything.
#[cfg(unix)]
pub fn close_inherited() {
    imp::close_inherited();
}

fn thread_id() -> u64 {
    imp::thread_id()
}

/// The record, without any memory of the heap.
#[cfg(any(test, target_os = "macos", target_os = "linux"))]
fn record(signal: i32) -> [u8; CRASH_RECORD] {
    let mut out = [0; CRASH_RECORD];
    let mut at = 0;
    let mut put = |bytes: [u8; 8]| {
        out[at..at + 8].copy_from_slice(&bytes);
        at += 8;
    };
    for k in &KEYS {
        put(k.load(Ordering::Acquire).to_ne_bytes());
    }
    put((signal as u64).to_le_bytes());
    put(current_job().to_le_bytes());
    out
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod imp {
    #[cfg(unix)]
    use std::io;

    #[cfg(unix)]
    pub fn install() -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    #[cfg(unix)]
    pub fn close_inherited() {}

    // No signal handler here. Jobs still need a distinct, nonzero ID per thread.
    pub fn thread_id() -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        thread_local! { static ID: u64 = NEXT.fetch_add(1, Ordering::Relaxed); }
        ID.with(|id| *id)
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod imp {
    use std::cell::UnsafeCell;
    use std::io;
    use std::mem::MaybeUninit;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Once;

    use libc::{c_int, c_void, sigaction, siginfo_t};

    const SIGNALS: [c_int; 5] = [libc::SIGABRT, libc::SIGTRAP, libc::SIGILL, libc::SIGSEGV, libc::SIGBUS];
    /// How long to wait for room in the pipe.
    const PATIENCE_MS: c_int = 200;
    /// How often a thread that crashes meanwhile looks, about once per
    /// millisecond, whether the record is out: longer than the above.
    const LOOKS: usize = 400;
    /// Stands in [`TELLER`] once the record is out.
    const TOLD: u64 = u64::MAX;

    /// What each signal did before. Written once, before the handler that reads
    /// it is installed.
    struct Before([UnsafeCell<MaybeUninit<sigaction>>; SIGNALS.len()]);
    // SAFETY: written only within `Once`, before `READY` is set; read only
    // after it was seen to be set.
    unsafe impl Sync for Before {}
    static BEFORE: Before = Before([const { UnsafeCell::new(MaybeUninit::uninit()) }; SIGNALS.len()]);
    static READY: [AtomicBool; SIGNALS.len()] = [const { AtomicBool::new(false) }; SIGNALS.len()];
    /// The thread that writes the record; 0 before there is one.
    static TELLER: AtomicU64 = AtomicU64::new(0);
    static INSTALL: Once = Once::new();

    pub fn install() -> io::Result<()> {
        let mut result = Ok(());
        INSTALL.call_once(|| {
            for (i, &signal) in SIGNALS.iter().enumerate() {
                // SAFETY: `sigaction` is plain data for which zeros are valid,
                // the pointers are to live values of that type, and the handler
                // has the signature that SA_SIGINFO asks for.
                let ok = unsafe {
                    let old = BEFORE.0[i].get();
                    if sigaction(signal, null(), (*old).as_mut_ptr()) != 0 {
                        false
                    } else {
                        READY[i].store(true, Ordering::Release);
                        let mut new: sigaction = std::mem::zeroed();
                        new.sa_sigaction = handler as extern "C" fn(c_int, *mut siginfo_t, *mut c_void) as usize;
                        // Threads of Rust have a stack for signals, without
                        // which a stack overflow could not be reported.
                        new.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
                        libc::sigemptyset(&mut new.sa_mask);
                        sigaction(signal, &new, null_mut()) == 0
                    }
                };
                if !ok {
                    result = Err(io::Error::last_os_error());
                }
            }
        });
        result
    }

    /// Calls only what may be called in a signal handler: `poll`, `write`,
    /// `sigaction`, `raise`, and reads of atomics.
    extern "C" fn handler(signal: c_int, info: *mut siginfo_t, _: *mut c_void) {
        let fd = super::PIPE.load(Ordering::Acquire);
        let me = super::thread_id();
        let teller = TELLER.compare_exchange(0, me, Ordering::AcqRel, Ordering::Acquire);
        if fd >= 0 && teller.is_ok() {
            let record = super::record(signal);
            let mut poll = libc::pollfd { fd, events: libc::POLLOUT, revents: 0 };
            // SAFETY: `poll` and `record` live on this stack for as long as the
            // calls take, and the lengths are theirs. A descriptor that was
            // closed gives an error, which nobody needs.
            unsafe {
                if libc::poll(&mut poll, 1, PATIENCE_MS) == 1 {
                    libc::write(fd, record.as_ptr().cast(), record.len());
                }
            }
        }
        if teller.is_ok() {
            TELLER.store(TOLD, Ordering::Release);
        } else if teller != Err(me) {
            // Another thread crashes at the same time. This one would end the
            // process before that one has written.
            for _ in 0..LOOKS {
                if TELLER.load(Ordering::Acquire) == TOLD {
                    break;
                }
                // SAFETY: without descriptors, it only waits.
                unsafe { libc::poll(null_mut(), 0, 1) };
            }
        }
        let Some(i) = SIGNALS.iter().position(|&s| s == signal) else { return };
        // SAFETY: `info` is valid, as the handler was installed with SA_SIGINFO,
        // and the old action was stored before `READY` was set.
        unsafe {
            // An instruction that faults does so again after the return, now
            // with the old handler and at the right place. Everything else has
            // to be sent once more; it arrives after the return. The old handler
            // is not for that: Rust's would take it for a fault, and return.
            let faults = faulted(signal, &*info);
            if faults && READY[i].load(Ordering::Acquire) {
                sigaction(signal, (*BEFORE.0[i].get()).as_ptr(), null_mut());
                return;
            }
            libc::signal(signal, libc::SIG_DFL);
            if !faults {
                libc::raise(signal);
            }
        }
    }

    /// Whether an instruction has certainly caused it, and not a process that
    /// has sent it. In doubt it is sent once more, which only costs the report
    /// of the system the kind of the fault.
    #[cfg(target_os = "macos")]
    fn faulted(signal: c_int, info: &siginfo_t) -> bool {
        // The code is the same for both.
        match signal {
            libc::SIGSEGV | libc::SIGBUS => !info.si_addr.is_null(),
            libc::SIGTRAP => info.si_pid == 0,
            _ => false,
        }
    }

    #[cfg(target_os = "linux")]
    fn faulted(signal: c_int, info: &siginfo_t) -> bool {
        signal != libc::SIGABRT && info.si_code > 0
    }

    pub fn close_inherited() {
        let numbers = |dir: &str| -> Option<Vec<c_int>> {
            let all = std::fs::read_dir(dir).ok()?;
            Some(all.filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok()).collect())
        };
        for fd in numbers("/dev/fd").unwrap_or_default() {
            if fd > 2 {
                // SAFETY: closing a number that is not open is an error without
                // effect. The caller has not opened anything itself.
                unsafe { libc::close(fd) };
            }
        }
    }

    #[cfg(target_os = "macos")]
    pub fn thread_id() -> u64 {
        let mut id = 0;
        // SAFETY: 0 stands for the current thread, and `id` is a live u64.
        // The function only reads what the thread has of itself.
        unsafe { libc::pthread_threadid_np(0, &mut id) };
        id
    }

    #[cfg(target_os = "linux")]
    pub fn thread_id() -> u64 {
        // SAFETY: takes nothing and cannot fail.
        unsafe { libc::gettid() as u64 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_name_the_thread() {
        let a = Job::begin(7);
        let read = |bytes: &[u8]| Crash::read(bytes, &[0; KEY]).unwrap();
        let mut bytes = b"half of a list".to_vec();
        bytes.extend(record(6));
        bytes.extend(b"the other half");
        let c = read(&bytes);
        assert_eq!((c.signal, c.culprit), (6, Some(7)));
        // Threads have the job of the one that starts them, and so on, until
        // they are done.
        let culprit = || Crash::read(&record(6), &[0; KEY]).unwrap().culprit;
        let deeper = move || (culprit(), std::thread::spawn(same_job(culprit)).join().unwrap());
        assert_eq!(std::thread::spawn(same_job(deeper)).join().unwrap(), (Some(7), Some(7)));
        assert_eq!(std::thread::spawn(deeper).join().unwrap(), (None, None));
        drop(a);
        assert_eq!(culprit(), None);
        assert_eq!(std::thread::spawn(same_job(culprit)).join().unwrap(), None);
        assert_eq!(Crash::read(&bytes, &[1; KEY]), None);
        assert_eq!(Crash::read(b"short", &[0; KEY]), None);
    }
}
