//! Whether the user wants less motion on the screen.

/// Whether the user has asked the system to reduce motion. It may change at any
/// time; asking is cheap. Call it from the main thread.
///
/// The answer comes from AppKit, which this does not load: in a program without
/// windows, and on other platforms than macOS, it is `false`.
pub fn reduces_motion() -> bool {
    imp::reduces_motion()
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn reduces_motion() -> bool {
        false
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{c_char, c_void, CStr};
    use std::mem::transmute;

    /// `id`, `Class` and `SEL`: pointers that are only passed on.
    type Ref = *const c_void;

    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> Ref;
        fn sel_registerName(name: *const c_char) -> Ref;
        fn class_getClassMethod(class: Ref, selector: Ref) -> Ref;
        fn class_getInstanceMethod(class: Ref, selector: Ref) -> Ref;
        /// Has to be called as the type of the method that it is for.
        fn objc_msgSend();
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(pool: *mut c_void);
    }

    /// What is released later is released when this is dropped.
    struct Pool(*mut c_void);

    impl Pool {
        fn new() -> Pool {
            // SAFETY: the call has no conditions; `drop` pops the pool on the
            // same thread, as a raw pointer keeps `Pool` from being sent.
            Pool(unsafe { objc_autoreleasePoolPush() })
        }
    }

    impl Drop for Pool {
        fn drop(&mut self) {
            // SAFETY: it comes from the push in `new`, and is popped once. Pools
            // are local variables here, so later ones are gone already.
            unsafe { objc_autoreleasePoolPop(self.0) }
        }
    }

    fn selector(name: &CStr) -> Ref {
        // SAFETY: `name` ends with a zero, and the call copies it.
        unsafe { sel_registerName(name.as_ptr()) }
    }

    pub fn reduces_motion() -> bool {
        // SAFETY: the name ends with a zero. The answer is null, or a class,
        // which stays for as long as the program runs.
        let class = unsafe { objc_getClass(c"NSWorkspace".as_ptr()) };
        if class.is_null() {
            return false;
        }
        let shared = selector(c"sharedWorkspace");
        let reduces = selector(c"accessibilityDisplayShouldReduceMotion");
        // SAFETY: `class` is a class and both selectors are registered.
        let known = unsafe {
            !class_getClassMethod(class, shared).is_null() && !class_getInstanceMethod(class, reduces).is_null()
        };
        if !known {
            return false;
        }
        let _pool = Pool::new();
        // SAFETY: `+[NSWorkspace sharedWorkspace]` takes nothing and returns an
        // object, so this is the type its method has; the class has it, as was
        // checked. The object lives as long as the program, and at least until
        // the pool is popped.
        let workspace = unsafe {
            let send: extern "C" fn(Ref, Ref) -> Ref = transmute(objc_msgSend as unsafe extern "C" fn());
            send(class, shared)
        };
        if workspace.is_null() {
            return false;
        }
        // SAFETY: `-[NSWorkspace accessibilityDisplayShouldReduceMotion]` takes
        // nothing and returns a `BOOL`, one byte that is 0 or 1 and is read as
        // `u8` so that no other value could do harm. `workspace` is not null and
        // an instance of that class, which has the method.
        let answer = unsafe {
            let send: extern "C" fn(Ref, Ref) -> u8 = transmute(objc_msgSend as unsafe extern "C" fn());
            send(workspace, reduces)
        };
        answer != 0
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    /// With AppKit in the program, it is what the system says.
    #[test]
    fn asks_the_system() {
        #[link(name = "AppKit", kind = "framework")]
        extern "C" {
            static NSAppKitVersionNumber: f64;
        }
        // SAFETY: a constant of the framework. Reading it has it linked.
        assert!(unsafe { NSAppKitVersionNumber } > 0.0);
        let first = super::reduces_motion();
        for _ in 0..1000 {
            assert_eq!(super::reduces_motion(), first);
        }
    }
}
