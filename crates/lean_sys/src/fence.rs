//! The fence around a process that works on a page.
//!
//! **Provisional.** `sandbox_init` with a profile of our own is deprecated and
//! not documented; whether it works, and whether V8 and the fonts live behind
//! it, is what `lean_js/examples/fence.rs` is to find out, which has not been
//! run. It only ever fences the calling process, and there is no way out of it.

use std::io;

/// Fences in the process of a page: it may read the fonts and libraries of the
/// system, talk to the font service and make machine code. No other file, no
/// network, no other program.
///
/// `Ok` only if the fence is up, which is tried by doing what it forbids. After
/// an error the process must end.
#[cfg(target_os = "macos")]
pub fn confine_page() -> io::Result<()> {
    use std::ffi::{c_char, c_int, CStr};

    extern "C" {
        fn sandbox_init(profile: *const c_char, flags: u64, error: *mut *mut c_char) -> c_int;
        fn sandbox_free_error(error: *mut c_char);
    }

    // As the probe has it, without the fonts of the user: a helper has no HOME.
    const PROFILE: &CStr = c"(version 1)
(deny default)
(allow process-info* (target self))
(allow signal (target self))
(allow sysctl-read)
(allow file-read*
  (literal \"/\") (literal \"/dev/null\") (literal \"/dev/random\") (literal \"/dev/urandom\")
  (subpath \"/System/Library\") (subpath \"/usr/lib\") (subpath \"/usr/share\")
  (subpath \"/private/var/db/timezone\")
  (subpath \"/Library/Fonts\"))
(allow file-map-executable (subpath \"/System/Library\") (subpath \"/usr/lib\"))
(allow mach-lookup (global-name \"com.apple.fonts\") (global-name \"com.apple.FontObjectsServer\"))
(allow dynamic-code-generation)
";

    let mut error = std::ptr::null_mut();
    // SAFETY: both pointers are valid during the call, and the text ends with 0.
    // It only changes what the system lets this process do.
    if unsafe { sandbox_init(PROFILE.as_ptr(), 0, &mut error) } != 0 {
        if error.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: after a failure it is a text that ends with 0 and is ours
        // until it is given back, once.
        let text = unsafe {
            let text = CStr::from_ptr(error).to_string_lossy().into_owned();
            sandbox_free_error(error);
            text
        };
        return Err(io::Error::other(text));
    }
    // Both work for every program that is not fenced in.
    if std::fs::File::open("/private/etc/hosts").is_ok() || std::net::UdpSocket::bind("127.0.0.1:0").is_ok() {
        return Err(io::Error::other("the fence does not hold"));
    }
    Ok(())
}

/// There is no fence here yet.
#[cfg(not(target_os = "macos"))]
pub fn confine_page() -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
