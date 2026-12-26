//! Whether it is the user of this account who sits there.

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::CStr;
    use std::ptr;
    use std::sync::mpsc;
    use std::time::Duration;

    use block2::RcBlock;
    use objc2::rc::{autoreleasepool, Allocated, Retained};
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::msg_send;
    use objc2_core_foundation::CFString;

    /// `LAPolicyDeviceOwnerAuthentication`: a fingerprint, a watch, or the password.
    const OWNER: isize = 2;
    /// Longer than the dialog should ever be there.
    const PATIENCE: Duration = Duration::from_secs(180);

    fn context() -> Option<Retained<AnyObject>> {
        const PATH: &CStr = c"/System/Library/Frameworks/LocalAuthentication.framework/LocalAuthentication";
        // SAFETY: the path is a C string; the framework is one of the system and is never
        // closed, so its classes stay.
        if unsafe { libc::dlopen(PATH.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) }.is_null() {
            return None;
        }
        let class = AnyClass::get(c"LAContext")?;
        // SAFETY: a new object of a class of the system, made as every other is.
        unsafe {
            let new: Allocated<AnyObject> = msg_send![class, alloc];
            msg_send![new, init]
        }
    }

    fn can(context: &AnyObject) -> bool {
        // SAFETY: the method takes an `NSInteger` and a place for an error, which may be null,
        // and returns a `BOOL`.
        unsafe { msg_send![context, canEvaluatePolicy: OWNER, error: ptr::null_mut::<*mut AnyObject>()] }
    }

    pub fn authenticate(reason: &str) -> bool {
        autoreleasepool(|_| {
            let Some(context) = context().filter(|c| can(c)) else { return false };
            let (tell, answer) = mpsc::channel();
            let block = RcBlock::new(move |yes: Bool, _error: *mut AnyObject| {
                let _ = tell.send(yes.as_bool());
            });
            let reason = CFString::from_str(reason);
            // A `CFString` is an `NSString`.
            let reason: *const AnyObject = ptr::from_ref::<CFString>(&reason).cast();
            // SAFETY: the method takes an `NSInteger`, an `NSString` that is not empty and
            // lives during the call, and a block with a `BOOL` and an error, which it copies
            // and calls once on a thread of its own; all that the block has can go there.
            let () = unsafe { msg_send![&*context, evaluatePolicy: OWNER, localizedReason: reason, reply: &*block] };
            let yes = answer.recv_timeout(PATIENCE).unwrap_or(false);
            // SAFETY: a method without arguments. It takes the dialog away if it is still there.
            let () = unsafe { msg_send![&*context, invalidate] };
            yes
        })
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn authenticate(_reason: &str) -> bool {
        false
    }
}

/// Has the system ask the user to prove who he is, and waits for the answer; not for the main
/// thread. `reason` goes on after "Leanium is trying to". False if he does not, or it cannot
/// ask.
pub fn authenticate(reason: &str) -> bool {
    !reason.is_empty() && imp::authenticate(reason)
}
