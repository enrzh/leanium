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

unsafe extern "C" {
    static bootstrap_port: u32;
    fn bootstrap_look_up(port: u32, name: *const std::ffi::c_char, service: *mut u32) -> i32;
}

/// Whether this process may talk to a service of the system.
fn finds(service: &CStr) -> bool {
    let mut port = 0;
    // SAFETY: the port is that of every process, the name ends with 0, and the other port is
    // written. It is given back when the process ends.
    unsafe { bootstrap_look_up(bootstrap_port, service.as_ptr(), &mut port) == 0 }
}

fn opens(path: &str) -> bool {
    std::fs::File::open(path).is_ok()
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
    // What a page needs no more, one by one.
    const CLOSED: [&str; 7] = ["/", "/dev/null", "/dev/random", "/usr/lib/dyld", "/usr/share/locale", "/System/Library/LaunchDaemons", "/System/Library/Frameworks"];
    const OPEN: [&str; 5] = ["/dev/urandom", "/System/Library/Fonts/Helvetica.ttc", "/Library/Fonts", "/System/Library/Video", "/System/Library/CoreServices/SystemVersion.plist"];
    assert!(CLOSED.iter().chain(&OPEN).all(|path| opens(path)));
    assert!(finds(c"com.apple.fonts") && std::fs::read_link("/etc/localtime").is_ok());
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let there = server.local_addr().unwrap();
    assert!(std::net::TcpStream::connect(there).is_ok());
    lean_sys::confine_page().unwrap();
    for path in CLOSED {
        assert!(!opens(path), "{path}");
    }
    for path in OPEN {
        assert!(opens(path), "{path}");
    }
    assert!(!finds(c"com.apple.fonts") && std::fs::read_link("/etc/localtime").is_err());
    assert!(std::net::TcpStream::connect(there).is_err());
    assert!(std::process::Command::new("/usr/bin/true").status().is_err());
    assert!(lean_sys::memory().footprint_bytes.is_some());
    for name in SECRET {
        assert!(!says(name), "{name:?}");
    }
    assert!(!others());
    assert!(NEEDED.iter().all(|name| says(name)));
    // Rust and V8 start threads.
    assert_eq!(std::thread::spawn(|| 42).join().unwrap(), 42);
    assert!(std::thread::available_parallelism().is_ok());
}
