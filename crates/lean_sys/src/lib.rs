//! `lean_sys`: the small OS-level calls Leanium needs, and the only crate in
//! the workspace that contains `unsafe` for them.
//!
//! - [`configure_allocator`] makes the allocator return what is freed.
//! - [`release_free_memory`] gives freed heap pages back to the OS.
//! - [`memory`] reports resident and footprint bytes without spawning `ps`.
//! - [`OsPressure`] reads the OS memory-pressure signal and the footprint.
//! - [`PressureWatch`] calls back when that signal changes.
//! - [`audio`] decodes and plays sound with the system.
//! - [`video`] decodes H.264, VP9 and AV1 pictures with the system.
//! - [`open_cbc`] opens the pieces of streams that are locked with AES-128.
//! - [`PageVec`] and [`PageString`] are growable arrays that own whole pages
//!   and unmap them when dropped.
//! - [`Freeze`] and [`Frozen`] pack those arrays while a document is not used.
//! - [`fallback_font`] asks the font service of the system.
//! - [`decode_avif`] lets the system read an AVIF picture; only on macOS.
//! - [`papers`] reads and draws PDF files with the system; only on macOS.
//! - [`confine_page`] fences in a process that works on a page (provisional).
//! - [`confine_decoder`] does so for one that runs a decoder of the system. Only such
//!   a process may give bytes of a page to the decoders of [`aac`], [`audio`], [`papers`] and [`video`] and to [`decode_avif`];
//!   all others go through `lean_decode`.
//! - [`confine_gpu`] does so for the one that draws with the graphics processor for all pages.
//! - `Sheet` is memory for pictures that two processes see.
//! - `metal` (macOS on Apple silicon) draws with the graphics processor, for WebGL.
//! - [`shader`] translates the shaders of WebGL for it, on all systems. It has no `unsafe`, but `metal` relies on it.
//! - [`Trouble`] remembers that work on the graphics processor has failed.
//! - [`reduces_motion`] asks whether the user wants less motion.
//! - [`has_network`] and [`NetworkWatch`] (macOS) tell of the network of this machine.
//! - `tell_crashes` sends a [`Crash`] through a pipe before a signal ends the
//!   process, with the [`Job`] of the thread.
//! - `send_with_handles` and `receive_with_handles` pass open files to
//!   another process, for `lean_ipc`.
//! - `WindowSurface` is the picture of a window that the system shows without
//!   a copy; only on macOS.
//! - `watch_app` and `add_menus` (macOS) take what the system sends an
//!   application: URLs and files to open, and the menu bar.
//! - `TitleButtons` (macOS) holds the buttons of a window in a row that the program draws.
//! - `watch_escape` (macOS) tells of the Escape key also when the input method keeps it.
//! - [`ThreadClock`] tells other threads how much CPU time one has used.
//! - [`available_parallelism`] is a thread-count helper.
//!
//! Every `unsafe` block carries a `SAFETY` comment and is exercised by the
//! tests in `tests/`. APIs that pass Unix file descriptors are only available on Unix.
#![warn(missing_docs)]
#![deny(unsafe_op_in_unsafe_fn)]

pub mod aac;
#[cfg(target_os = "macos")]
mod access;
#[cfg(unix)]
mod alone;
pub mod audio;
pub mod capture;
mod cipher;
mod coding;
mod crash;
pub mod desktop;
mod dragging;
mod exchange;
#[cfg(target_os = "macos")]
pub mod download;
pub mod encode;
#[cfg(target_os = "macos")]
mod escape;
mod fence;
mod fonts;
mod frozen;
#[cfg(unix)]
mod handles;
mod idle;
mod imageio;
mod languages;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub mod metal;
#[cfg(target_os = "macos")]
mod mac_app;
#[cfg(target_os = "macos")]
mod notifications;
#[cfg(target_os = "macos")]
pub use notifications::notify;
#[cfg(target_os = "macos")]
mod menu_bar;
mod motion;
mod network;
mod opener;
mod pages;
pub mod papers;
mod pasteboard;
mod pressure;
#[cfg(all(feature = "probe", target_os = "macos"))]
pub mod probe;
pub mod shader;
#[cfg(target_os = "macos")]
mod share;
#[cfg(target_os = "macos")]
pub mod security_key;
#[cfg(target_os = "macos")]
pub mod passkey;
#[cfg(unix)]
mod sheet;
pub mod sound;
mod spelling;
mod stage;
#[cfg(target_os = "macos")]
mod surface;
mod thread_clock;
mod place;
mod power;
#[cfg(target_os = "macos")]
mod print;
#[cfg(target_os = "macos")]
mod title_row;
mod trouble;
pub mod video;
#[cfg(unix)]
mod wait;
mod watch;
mod who;
mod zone;
#[cfg(target_os = "macos")]
pub use access::{accesskit, WindowReader};
#[cfg(unix)]
pub use alone::{start_alone, Process};
pub use cipher::open_cbc;
pub use crash::{current_job, same_job, Crash, Job, CRASH_RECORD, KEY};
#[cfg(unix)]
pub use crash::{close_inherited, keep_crashes_quiet, tell_crashes};
#[cfg(target_os = "macos")]
pub use escape::{watch_escape, EscapeWatch};
pub use exchange::exchange;
pub use fence::{confine_call, confine_decoder, confine_gpu, confine_page, Decodes};
pub use fonts::{fallback_font, font_families, hyphenate};
pub use frozen::{Arena, Freeze, Frozen, FrozenArenas, ThawError};
pub use idle::user_idle;
#[cfg(unix)]
pub use handles::{receive_with_handles, send_with_handles, widen_socket, MAX_HANDLES};
pub use imageio::{decode_avif, reads_avif};
pub use dragging::{Outgoing, OUT_COPY, OUT_LINK};
#[cfg(target_os = "macos")]
pub use dragging::{drag_out, pointer_in};
pub use languages::languages;
#[cfg(target_os = "macos")]
pub use mac_app::{
    add_menus, ask_before_quitting, ask_early, default_browser, has_url_to_open,
    request_default_browser, take_app_events, watch_app, AppEvent,
};
pub use motion::reduces_motion;
pub use network::{has_network, NetworkWatch};
pub use opener::{open_outside, outside_scheme, program_for, MAX_OUTSIDE};
pub use pasteboard::{copy_formats, pasted_formats, PasteFormats, copy_html, copy_png, copy_secret, pasted_html};
pub use pages::{page_size, PageString, PageVec, HEAP_LIMIT};
pub use pressure::{OsPressure, OsPressureConfig, PressureLevel};
#[cfg(unix)]
pub use sheet::{Sheet, SheetPen, MAX_SHEET};
#[cfg(target_os = "macos")]
pub use spelling::SpellChecker;
#[cfg(target_os = "macos")]
pub use surface::WindowSurface;
pub use thread_clock::ThreadClock;
#[cfg(target_os = "macos")]
pub use menu_bar::covered_by_menu_bar;
#[cfg(target_os = "macos")]
pub use title_row::{click_count, double_click_action, keep_no_state, RowAction, TitleButtons};
pub use place::{locate, Place};
pub use zone::time_zone;
pub use power::keep_screen_on;
#[cfg(target_os = "macos")]
pub use print::{print_sheets, DrawSheet};
#[cfg(target_os = "macos")]
pub use share::{share, Chosen};
pub use stage::{close_small, show_playing, show_small, small_plays, take_stage_keys, NowPlaying, StageKey};
pub use trouble::Trouble;
#[cfg(unix)]
pub use wait::wait_readable;
pub use watch::PressureWatch;
pub use who::authenticate;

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

/// Installed memory on macOS, if known. This is a machine size, not free RAM.
pub fn installed_memory() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        static SIZE: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        *SIZE.get_or_init(|| {
            let mut size = 0u64;
            let mut len = std::mem::size_of_val(&size);
            // SAFETY: hw.memsize writes a uint64_t, with the supplied capacity.
            // No new value is supplied.
            let error = unsafe {
                libc::sysctlbyname(
                    c"hw.memsize".as_ptr(),
                    std::ptr::from_mut(&mut size).cast(),
                    &mut len,
                    std::ptr::null_mut(),
                    0,
                )
            };
            (error == 0 && len == 8).then_some(size)
        })
    }
    #[cfg(not(target_os = "macos"))]
    None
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

/// The environment that makes macOS' `malloc` return what is freed to it.
///
/// Peak footprint of the browser with the page open, and what is left over the
/// footprint with an empty tab after closing it once / three times, in MB
/// (`leanium-window`, macOS 27.2, medians of 5, `allocbench/window.py`):
///
/// | | default | this | mimalloc 3, purge delay 0, V8 with this |
/// |---|---|---|---|
/// | GitHub repository | 62.0, 40.6 / 45.7 | 40.5, 3.1 / 3.2 | 70.4, 9.6 / 11.5 |
/// | GitHub search | 50.5, 29.7 / 34.0 | 33.9, 3.2 / 3.2 | 60.0, 9.6 / 11.7 |
/// | Wikipedia article | 44.2, 14.2 / 17.7 | 30.3, 2.0 / 1.9 | 43.2, 5.2 / 6.4 |
/// | 10,000 cards | 28.0, 4.8 / 6.4 | 20.7, 0.4 / 0.2 | 29.8, 1.9 / 2.2 |
///
/// Load times and CPU time do not differ by more than the noise of 10%. On
/// top of it, `MallocLargeCache=0`, `MallocDeferredReclaim=0`,
/// `MallocAggressiveMadvise=1`, `MallocNanoZone=0` and
/// `MallocXzoneAllocationFronts=1` change nothing. `MallocLargeCache=0` instead
/// of it, alone or with one of the next two, leaves 8 to 13 MB behind. What this leaves is in part really in use,
/// the rest are holes in small blocks.
pub const ALLOCATOR_ENV: &[(&str, &str)] = &[("MallocSpaceEfficient", "1")];

/// Sets up the process's allocator. Call it first thing in `main`, before there
/// are threads, windows or open files.
///
/// - macOS: starts the program again with [`ALLOCATOR_ENV`], as the system's
///   `malloc` reads its settings before `main`. What `main` did up to then
///   happens twice. A variable that is set already is left alone, so
///   `MallocSpaceEfficient=0` in the environment turns this off. Returns in the
///   new process, or in the old one if there is nothing to do or it failed.
/// - Linux with glibc: fixes the size from which a block gets a mapping of its
///   own at 128 KB. Otherwise it grows to 32 MB with the blocks that are
///   freed, and from then on such blocks stay in the heap. (Not measured.)
/// - With the `mimalloc` feature also [`tune_allocator`].
pub fn configure_allocator() {
    tune_allocator();
    #[cfg(target_os = "macos")]
    restart_with(ALLOCATOR_ENV);
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: `mallopt` sets a number in glibc's allocator, under its lock.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024);
    }
}

#[cfg(target_os = "macos")]
fn restart_with(settings: &[(&str, &str)]) {
    use std::os::unix::process::CommandExt;
    let missing = settings.iter().filter(|(name, _)| std::env::var_os(name).is_none());
    let missing: Vec<_> = missing.collect();
    if missing.is_empty() {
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
    command.args(args);
    for (name, value) in missing {
        command.env(name, value);
    }
    // Only comes back if it failed.
    let _ = command.exec();
}

/// Asks the allocator to return free memory to the OS. Returns whether a
/// request was made (not whether anything was released): `true` on macOS and
/// on Linux with glibc, `false` elsewhere.
///
/// macOS: `malloc_zone_pressure_relief(NULL, 0)` over all zones. On macOS 27
/// that has no measurable effect; what counts there is
/// [`configure_allocator`]. Linux:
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
    #[cfg(unix)]
    let peak_resident_bytes = peak_resident();
    #[cfg(not(unix))]
    let peak_resident_bytes = 0; // Unavailable, as specified by ProcessMemory.
    #[cfg(target_os = "macos")]
    if let Some(u) = rusage_v4(std::process::id()) {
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
        rusage_v4(std::process::id()).map(|u| u.ri_lifetime_max_phys_footprint)
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// The physical footprint of another process of the same user, such as one
/// that this one has started; `None` if it is gone, and off macOS.
pub fn footprint_of(process: u32) -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        rusage_v4(process).map(|u| u.ri_phys_footprint)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = process;
        None
    }
}

#[cfg(target_os = "macos")]
fn rusage_v4(process: u32) -> Option<libc::rusage_info_v4> {
    let process = libc::pid_t::try_from(process).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
    // SAFETY: `info` is a writable buffer of exactly the size of the
    // `rusage_info_v4` struct that flavor `RUSAGE_INFO_V4` fills in (the
    // struct is all `u64`/`u8`, so zeroed is a valid value). Any number may be
    // asked for. On a non-zero return the buffer is ignored.
    unsafe {
        let rc = libc::proc_pid_rusage(
            process,
            libc::RUSAGE_INFO_V4,
            info.as_mut_ptr().cast(),
        );
        (rc == 0).then(|| info.assume_init())
    }
}

#[cfg(unix)]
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

// Keep the recorder's encoder entry point type-checked even in library-only builds.
const _: fn(u32, u32, u32, encode::Out) -> Option<encode::Encoder> = encode::Encoder::open;

#[cfg(all(test, not(target_os = "macos")))]
#[test]
fn no_system_encoder() {
    assert!(encode::Encoder::open(320, 240, 500_000, Box::new(|_| panic!("unexpected output"))).is_none());
}
