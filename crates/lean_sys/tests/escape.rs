//! Presses of Escape that this program sends to itself. Nothing is typed, and no
//! window opens. It needs the main thread, so it is no usual test.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_core_foundation::{CFString, CGPoint};

    #[link(name = "AppKit", kind = "framework")]
    extern "C" {}

    let count = Arc::new(AtomicUsize::new(0));
    let watch = || {
        let count = count.clone();
        lean_sys::watch_escape(Box::new(move || _ = count.fetch_add(1, Ordering::Relaxed)))
    };
    assert!(std::thread::spawn(|| lean_sys::watch_escape(Box::new(|| ())).is_none()).join().unwrap());
    // Takes a press through the program as one of the user.
    let press = |key: u16, flags: usize, again: bool| {
        autoreleasepool(|_| {
            let chars = CFString::from_str("\u{1b}");
            let chars: *const AnyObject = (&*chars as *const CFString).cast();
            // SAFETY: these are methods of AppKit with their types, called on
            // the main thread; a `CFString` is an `NSString`.
            unsafe {
                let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
                let event: Option<Retained<AnyObject>> = msg_send![class!(NSEvent), keyEventWithType: 10usize, location: CGPoint { x: 0.0, y: 0.0 },
                    modifierFlags: flags, timestamp: 0f64, windowNumber: 0isize, context: std::ptr::null::<AnyObject>(),
                    characters: chars, charactersIgnoringModifiers: chars, isARepeat: again, keyCode: key];
                let _: () = msg_send![&*app, sendEvent: &*event.expect("an event")];
            }
        });
        count.swap(0, Ordering::Relaxed)
    };
    assert_eq!(press(53, 0, false), 0);
    let first = watch().expect("a monitor");
    assert_eq!(press(53, 0, false), 1);
    // Another key, one that is held, and Command.
    assert_eq!((press(0, 0, false), press(53, 0, true), press(53, 1 << 20, false)), (0, 0, 0));
    // Shift and Caps Lock are nothing.
    assert_eq!(press(53, 1 << 16 | 1 << 17, false), 1);
    let second = watch();
    assert_eq!(press(53, 0, false), 2);
    drop(first);
    assert_eq!(press(53, 0, false), 1);
    drop(second);
    assert_eq!(press(53, 0, false), 0);
    // AppKit keeps one of the first ones; no more of them stay.
    for _ in 0..100 {
        let _watch = watch().expect("a monitor");
        assert_eq!(press(53, 0, false), 1);
    }
    assert!(Arc::strong_count(&count) <= 2, "{}", Arc::strong_count(&count));
    println!("ok");
}
