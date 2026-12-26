//! Keeps the screen on.

/// From now on the screen does not go dark by itself, or it does again. The system shows the
/// reason to users who look for it. False if that cannot be had.
pub fn keep_screen_on(on: bool) -> bool {
    imp::keep_screen_on(on)
}

#[cfg(target_os = "macos")]
mod imp {
    use std::sync::{Mutex, PoisonError};

    use objc2_core_foundation::CFString;

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOPMAssertionCreateWithName(kind: *const CFString, level: u32, name: *const CFString, id: *mut u32) -> i32;
        fn IOPMAssertionRelease(id: u32) -> i32;
    }

    /// `kIOPMAssertionLevelOn`
    const ON: u32 = 255;
    /// The one there is.
    static HELD: Mutex<Option<u32>> = Mutex::new(None);

    pub fn keep_screen_on(on: bool) -> bool {
        let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        if !on {
            if let Some(id) = held.take() {
                // SAFETY: the number comes from the call below and is given back once.
                unsafe { IOPMAssertionRelease(id) };
            }
            return true;
        }
        if held.is_none() {
            let kind = CFString::from_static_str("PreventUserIdleDisplaySleep");
            let name = CFString::from_static_str("A page in Leanium keeps the screen on");
            let mut id = 0;
            // SAFETY: both strings live during the call, which copies them, and `id` is a place
            // for a number.
            let failed = unsafe { IOPMAssertionCreateWithName(&*kind, ON, &*name, &mut id) };
            *held = (failed == 0).then_some(id);
        }
        held.is_some()
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn keep_screen_on(_on: bool) -> bool {
        false
    }
}
