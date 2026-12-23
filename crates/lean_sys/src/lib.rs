//! `lean_sys`: the small OS-level calls Leanium needs, and the only crate in
//! the workspace that contains `unsafe` for them.
//!
//! - [`release_free_memory`] gives freed heap pages back to the OS.
//! - [`memory`] reports resident and footprint bytes without spawning `ps`.
//! - [`OsPressure`] reads the OS memory-pressure signal and the footprint.
//! - [`PressureWatch`] calls back when that signal changes.
//! - [`PageVec`] and [`PageString`] are growable arrays that own whole pages
//!   and unmap them when dropped.
//! - [`Freeze`] and [`Frozen`] pack those arrays while a document is not used.
//! - [`available_parallelism`] is a thread-count helper.
//!
//! Every `unsafe` block carries a `SAFETY` comment and is exercised by the
//! tests in `tests/`. Platforms other than macOS and Linux get no-op results
//! (`false`, zeros, `None`).
#![warn(missing_docs)]

mod frozen;
mod pages;
mod pressure;
mod watch;
pub use frozen::{Arena, Freeze, Frozen, FrozenArenas, ThawError};
pub use pages::{page_size, PageString, PageVec, HEAP_LIMIT};
pub use pressure::{OsPressure, OsPressureConfig, PressureLevel};
pub use watch::PressureWatch;

#[cfg(feature = "mimalloc")]
pub use mimalloc::MiMalloc;

/// Process memory figures, in bytes. Fields a platform cannot report are 0
/// (or `None` for the footprint).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessMemory {
    /// Resident set size now.
    pub resident_bytes: u64,
    /// Highest resident set size so far (`ru_maxrss`).
    pub peak_resident_bytes: u64,
    /// The physical footprint that Activity Monitor and `footprint` report:
    /// dirty plus compressed pages owned by the process. Linux: anonymous
    /// resident pages plus what is in swap, which is nearly the same. `None`
    /// where the OS has no such number.
    pub footprint_bytes: Option<u64>,
}

/// How many threads to use for parallel work: the available parallelism, at
/// least 1.
pub fn available_parallelism() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// Index of `mi_option_purge_delay` in mimalloc 3.x's option enum
/// (`mimalloc.h`, 16th entry). `libmimalloc-sys` does not export it. A test
/// reads the default through this index and expects 1000 ms, so a version bump
/// that moves the entry fails loudly (the 3.x default is 1000 ms).
#[cfg(all(feature = "mimalloc", not(feature = "mimalloc-v2")))]
const MI_OPTION_PURGE_DELAY: libmimalloc_sys::mi_option_t = 15;

/// Call once at the start of `main` when `MiMalloc` is the global allocator.
/// Sets mimalloc's purge delay from its default of 1000 ms to 0, so freed pages go back to the
/// OS at once: measured on a 15 MB page, that drops the footprint after the
/// render from 482 MB to 55 MB (median), and the peak from 519 MB to 374 MB.
/// `MIMALLOC_PURGE_DELAY` in the environment still wins if it is set to
/// anything. Does nothing without the `mimalloc` feature or with
/// `mimalloc-v2`.
pub fn tune_allocator() {
    #[cfg(all(feature = "mimalloc", not(feature = "mimalloc-v2")))]
    if std::env::var_os("MIMALLOC_PURGE_DELAY").is_none() {
        // SAFETY: `mi_option_set` stores an integer in mimalloc's option
        // table; it may be called at any time, from any thread. The option
        // index is a valid `mi_option_t` of the linked mimalloc (see the test
        // that checks its default).
        unsafe { libmimalloc_sys::mi_option_set(MI_OPTION_PURGE_DELAY, 0) };
    }
}

/// Asks the allocator to return free memory to the OS. Returns whether a
/// request was made (not whether anything was released): `true` on macOS and
/// on Linux with glibc, `false` elsewhere.
///
/// macOS: `malloc_zone_pressure_relief(NULL, 0)` over all zones. Linux:
/// `malloc_trim(0)`. With the `mimalloc` feature, mimalloc's own free pages
/// are collected as well.
pub fn release_free_memory() -> bool {
    #[cfg(feature = "mimalloc")]
    {
        // SAFETY: `mi_collect` may be called at any time from any thread; it
        // only frees memory mimalloc already considers unused. With
        // `force = true` it also returns pages to the OS.
        unsafe { libmimalloc_sys::mi_collect(true) };
    }
    release_platform()
}

#[cfg(target_os = "macos")]
fn release_platform() -> bool {
    extern "C" {
        // <malloc/malloc.h>: returns the number of bytes released.
        fn malloc_zone_pressure_relief(zone: *mut libc::c_void, goal: libc::size_t)
            -> libc::size_t;
    }
    // SAFETY: a null zone means "all zones" and a goal of 0 means "release as
    // much as possible"; the call takes no pointers it would dereference and
    // is thread-safe (it takes the zones' locks itself).
    unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
    true
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn release_platform() -> bool {
    // SAFETY: `malloc_trim` is thread-safe; 0 keeps no padding at the top of
    // the heap. It only returns free memory to the OS.
    unsafe { libc::malloc_trim(0) };
    true
}

#[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
fn release_platform() -> bool {
    false
}

/// The memory figures of this process.
///
/// macOS: `proc_pid_rusage` (`RUSAGE_INFO_V4`: `ri_resident_size`,
/// `ri_phys_footprint`) and `getrusage`. Linux: `/proc/self/statm` and
/// `/proc/self/status`, and `getrusage`. No process is spawned.
pub fn memory() -> ProcessMemory {
    let peak_resident_bytes = peak_resident();
    #[cfg(target_os = "macos")]
    if let Some(u) = rusage_v4() {
        return ProcessMemory {
            resident_bytes: u.ri_resident_size,
            peak_resident_bytes,
            footprint_bytes: Some(u.ri_phys_footprint),
        };
    }
    ProcessMemory {
        resident_bytes: current_resident().unwrap_or(0),
        peak_resident_bytes,
        footprint_bytes: anonymous(),
    }
}

/// The highest physical footprint so far (`ri_lifetime_max_phys_footprint`);
/// `None` off macOS.
pub fn peak_footprint_bytes() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        rusage_v4().map(|u| u.ri_lifetime_max_phys_footprint)
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
fn rusage_v4() -> Option<libc::rusage_info_v4> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
    // SAFETY: `info` is a writable buffer of exactly the size of the
    // `rusage_info_v4` struct that flavor `RUSAGE_INFO_V4` fills in (the
    // struct is all `u64`/`u8`, so zeroed is a valid value). `getpid` has no
    // preconditions. On a non-zero return the buffer is ignored.
    unsafe {
        let rc = libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V4,
            info.as_mut_ptr().cast(),
        );
        (rc == 0).then(|| info.assume_init())
    }
}

fn peak_resident() -> u64 {
    let mut ru = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: `ru` is a writable `rusage` (plain integers, so zeroed is a
    // valid value) and RUSAGE_SELF is a valid `who`. The value is only read
    // when the call succeeds.
    let ru = unsafe {
        if libc::getrusage(libc::RUSAGE_SELF, ru.as_mut_ptr()) != 0 {
            return 0;
        }
        ru.assume_init()
    };
    let max = ru.ru_maxrss.max(0) as u64;
    // `ru_maxrss` is in bytes on macOS and in kilobytes elsewhere.
    if cfg!(target_os = "macos") {
        max
    } else {
        max * 1024
    }
}

#[cfg(target_os = "linux")]
fn current_resident() -> Option<u64> {
    // Fields of statm, in pages: size resident shared text lib data dt.
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_ascii_whitespace().nth(1)?.parse().ok()?;
    // SAFETY: `sysconf` with a valid name has no preconditions.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    Some(pages * u64::try_from(page).ok().filter(|&p| p > 0).unwrap_or(4096))
}

#[cfg(not(target_os = "linux"))]
fn current_resident() -> Option<u64> {
    None
}

#[cfg(target_os = "linux")]
fn anonymous() -> Option<u64> {
    parse_status(&std::fs::read_to_string("/proc/self/status").ok()?)
}

#[cfg(not(target_os = "linux"))]
fn anonymous() -> Option<u64> {
    None
}

/// `RssAnon` plus `VmSwap` from `/proc/self/status`, in bytes.
#[cfg(any(target_os = "linux", test))]
fn parse_status(text: &str) -> Option<u64> {
    let kb = |key: &str| -> Option<u64> {
        let line = text.lines().find_map(|l| l.strip_prefix(key))?;
        line.split_ascii_whitespace().next()?.parse().ok()
    };
    Some((kb("RssAnon:")? + kb("VmSwap:").unwrap_or(0)) * 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_status_is_parsed() {
        let text = "Name:\tx\nVmRSS:\t  900 kB\nRssAnon:\t     500 kB\nRssFile:\t 400 kB\nVmSwap:\t      12 kB\n";
        assert_eq!(parse_status(text), Some(512 * 1024));
        assert_eq!(parse_status("Name: x"), None);
    }

    #[test]
    fn parallelism_is_positive() {
        assert!(available_parallelism() >= 1);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn memory_is_plausible() {
        let m = memory();
        assert!(m.resident_bytes > 100_000, "{m:?}");
        assert!(m.peak_resident_bytes >= m.resident_bytes / 2, "{m:?}");
        #[cfg(target_os = "macos")]
        assert!(m.footprint_bytes.is_some_and(|f| f > 100_000), "{m:?}");
    }

    #[test]
    fn release_is_callable_repeatedly() {
        let expected = cfg!(any(
            target_os = "macos",
            all(target_os = "linux", target_env = "gnu")
        ));
        assert_eq!(release_free_memory(), expected);
        assert_eq!(release_free_memory(), expected);
    }

    #[cfg(all(feature = "mimalloc", not(feature = "mimalloc-v2")))]
    #[test]
    fn purge_delay_index_is_right() {
        if std::env::var_os("MIMALLOC_PURGE_DELAY").is_some() {
            return;
        }
        // SAFETY: reads an option value; valid at any time.
        let before = unsafe { libmimalloc_sys::mi_option_get(MI_OPTION_PURGE_DELAY) };
        assert_eq!(before, 1000, "mimalloc's option enum moved");
        tune_allocator();
        // SAFETY: as above.
        assert_eq!(unsafe { libmimalloc_sys::mi_option_get(MI_OPTION_PURGE_DELAY) }, 0);
    }
}
