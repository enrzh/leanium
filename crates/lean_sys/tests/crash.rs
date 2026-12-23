//! Crashes a copy of this program in every way there is, and reads what it says.
#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::io::Read;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};

use lean_sys::{Crash, Job, KEY};

const KEYED: [u8; KEY] = *b"key of this test";

/// Not a test: what the copy does. Its standard input is the pipe.
#[test]
#[ignore = "run by the others"]
fn child() {
    use std::os::fd::AsFd;
    let Ok(way) = std::env::var("LEANIUM_TEST_CRASH") else { return };
    if way != "without" {
        let pipe = std::io::stderr().as_fd().try_clone_to_owned().unwrap();
        lean_sys::tell_crashes(pipe, &KEYED).unwrap();
    }
    let run = move || {
        let _job = Job::begin(42);
        match way.as_str() {
            "abort" | "without" => std::process::abort(),
            // SAFETY: none; this is meant to crash.
            "segv" => unsafe { std::ptr::null_mut::<u8>().wrapping_add(8).write_volatile(1) },
            #[cfg(target_arch = "aarch64")]
            // SAFETY: as above.
            "trap" => unsafe { std::arch::asm!("brk #0") },
            #[cfg(target_arch = "x86_64")]
            // SAFETY: as above.
            "trap" => unsafe { std::arch::asm!("int3") },
            #[cfg(target_arch = "aarch64")]
            // SAFETY: as above.
            "ill" => unsafe { std::arch::asm!("udf #0") },
            #[cfg(target_arch = "x86_64")]
            // SAFETY: as above.
            "ill" => unsafe { std::arch::asm!("ud2") },
            // SAFETY: only sends a signal to this process.
            "sent" => unsafe {
                libc::kill(libc::getpid(), libc::SIGBUS);
                std::thread::sleep(std::time::Duration::from_secs(5));
            },
            "deep" => {
                std::hint::black_box(deep(1));
            }
            "term" => unsafe {
                // SAFETY: as above.
                libc::raise(libc::SIGTERM);
            },
            "quiet" => {
                lean_sys::keep_crashes_quiet();
                std::process::abort();
            }
            "end" => std::process::exit(7),
            _ => {}
        }
    };
    let _ = std::thread::spawn(run).join();
}

#[allow(unconditional_recursion)]
fn deep(n: u64) -> u64 {
    let room = std::hint::black_box([n; 100]);
    deep(n + 1) + room[(n % 100) as usize]
}

/// The signal it ended by, what it wrote, and the record in that.
fn crash(way: &str) -> (Option<i32>, String, Option<Crash>) {
    let mut c = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "child", "--nocapture"])
        .env("LEANIUM_TEST_CRASH", way)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = Vec::new();
    c.stderr.take().unwrap().read_to_end(&mut out).unwrap();
    let ended = c.wait().unwrap();
    (ended.signal(), String::from_utf8_lossy(&out).into_owned(), Crash::read(&out, &KEYED))
}

#[test]
fn a_crash_is_told_and_stays_what_it_is() {
    for (way, signals) in [
        ("abort", &[libc::SIGABRT][..]),
        ("segv", &[libc::SIGSEGV, libc::SIGBUS]),
        ("trap", &[libc::SIGTRAP]),
        ("ill", &[libc::SIGILL]),
        ("sent", &[libc::SIGBUS]),
    ] {
        let (signal, _, told) = crash(way);
        assert!(signals.contains(&signal.unwrap()), "{way}: {signal:?}");
        let told = told.unwrap_or_else(|| panic!("{way}: no record"));
        assert_eq!(told.signal as i32, signal.unwrap(), "{way}");
        assert_eq!(told.busy[0], 42, "{way}");
        if way != "sent" {
            // A signal from outside is handled by any thread.
            assert_eq!(told.culprit, Some(42), "{way}");
        }
    }
}

#[test]
fn a_stack_overflow_is_still_reported() {
    let (signal, text, told) = crash("deep");
    assert_eq!(signal, Some(libc::SIGABRT));
    assert!(text.contains("has overflowed its stack"), "{text}");
    assert_eq!(told.unwrap().culprit, Some(42));
}

#[test]
fn an_end_on_purpose_says_nothing() {
    for (way, signal) in
        [("end", None), ("term", Some(libc::SIGTERM)), ("quiet", Some(libc::SIGABRT)), ("without", Some(libc::SIGABRT))]
    {
        let (ended, _, told) = crash(way);
        assert_eq!((ended, told), (signal, None), "{way}");
    }
}
