//! What a page process may know of the machine. It is the only test here, as the
//! fence stays around this process.
#![cfg(target_os = "macos")]

use std::ffi::CStr;

/// Whether the system says something under this name.
fn says(name: &CStr) -> bool {
    let mut length = 0;
    // SAFETY: the name ends with 0, and without a buffer only the length is written.
    let done = unsafe { libc::sysctlbyname(name.as_ptr(), std::ptr::null_mut(), &mut length, std::ptr::null_mut(), 0) };
    done == 0 && length > 0
}

#[test]
fn a_page_does_not_know_which_machine_it_is_on() {
    const SECRET: [&CStr; 5] = [c"kern.hostname", c"kern.boottime", c"kern.uuid", c"kern.osversion", c"hw.model"];
    const NEEDED: [&CStr; 4] = [c"hw.pagesize", c"hw.pagesize_compat", c"hw.ncpu", c"hw.memsize"];
    assert!(SECRET.iter().chain(&NEEDED).all(|name| says(name)));
    // All processes: kern.proc.all.
    let others = || {
        let (mut name, mut length) = ([libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_ALL], 0);
        // SAFETY: the name has three parts, and without a buffer only the length is written.
        let done = unsafe { libc::sysctl(name.as_mut_ptr(), 3, std::ptr::null_mut(), &mut length, std::ptr::null_mut(), 0) };
        done == 0 && length > 0
    };
    assert!(others());
    lean_sys::confine_page().unwrap();
    for name in SECRET {
        assert!(!says(name), "{name:?}");
    }
    assert!(!others());
    assert!(NEEDED.iter().all(|name| says(name)));
    // Rust and V8 start threads.
    assert_eq!(std::thread::spawn(|| 42).join().unwrap(), 42);
    assert!(std::thread::available_parallelism().is_ok());
}
