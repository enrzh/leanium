//! How long the user has not done anything, and whether the screen is locked.

/// Seconds since the user has last used a key, the mouse or the like in any program, and whether the
/// screen is locked. The system asks nobody for this. Zero and false if it is not known.
pub fn user_idle() -> (f64, bool) {
    imp::user_idle()
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{c_char, c_void};

    type Ref = *const c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringCreateWithCString(allocator: Ref, text: *const c_char, encoding: u32) -> Ref;
        fn CFDictionaryGetValue(dictionary: Ref, key: Ref) -> Ref;
        fn CFGetTypeID(value: Ref) -> usize;
        fn CFBooleanGetTypeID() -> usize;
        fn CFBooleanGetValue(value: Ref) -> u8;
        fn CFRelease(value: Ref);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(state: i32, kind: u32) -> f64;
        fn CGSessionCopyCurrentDictionary() -> Ref;
    }

    /// `kCGEventSourceStateCombinedSessionState`
    const SESSION: i32 = 0;
    /// `kCGAnyInputEventType`
    const ANY: u32 = u32::MAX;
    /// `kCFStringEncodingUTF8`
    const UTF8: u32 = 0x0800_0100;

    pub fn user_idle() -> (f64, bool) {
        // SAFETY: takes two numbers and gives one.
        let seconds = unsafe { CGEventSourceSecondsSinceLastEventType(SESSION, ANY) };
        (if seconds.is_finite() { seconds.max(0.0) } else { 0.0 }, is_locked())
    }

    fn is_locked() -> bool {
        // SAFETY: the dictionary and the name belong to this function and are given back once. The
        // value belongs to the dictionary and is only read while that is there, and only if it is
        // a boolean.
        unsafe {
            let session = CGSessionCopyCurrentDictionary();
            if session.is_null() {
                return false;
            }
            let name = CFStringCreateWithCString(std::ptr::null(), c"CGSSessionScreenIsLocked".as_ptr(), UTF8);
            let value = if name.is_null() { std::ptr::null() } else { CFDictionaryGetValue(session, name) };
            let locked = !value.is_null() && CFGetTypeID(value) == CFBooleanGetTypeID() && CFBooleanGetValue(value) != 0;
            if !name.is_null() {
                CFRelease(name);
            }
            CFRelease(session);
            locked
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn user_idle() -> (f64, bool) {
        (0.0, false)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn it_is_a_time() {
        assert!(super::user_idle().0 >= 0.0);
    }
}
