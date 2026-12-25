//! The Escape key, whoever keeps it.

use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{msg_send, MainThreadMarker};

/// `NSEventMaskKeyDown`.
const KEY_DOWN: u64 = 1 << 10;
/// `kVK_Escape`, on every keyboard.
const ESCAPE: u16 = 53;
/// `NSEventModifierFlagControl`, `Option` and `Command`.
const OTHER_KEYS: usize = 1 << 18 | 1 << 19 | 1 << 20;

/// Tells of presses of Escape until it is dropped. It stays on the main thread.
pub struct EscapeWatch(Retained<AnyObject>);

/// Calls `f` on the main thread for each press of Escape in this program,
/// before the window and the input method get it, which often keeps the first
/// one to drop what it composes. The press goes on to them all the same. Not
/// for repeats of a key that is held, nor with Control, Option or Command.
///
/// After the watch is dropped `f` is not called any more, but AppKit may keep
/// what belongs to it. `None` if this is not the main thread, or the program has no AppKit.
pub fn watch_escape(f: Box<dyn Fn() + Send>) -> Option<EscapeWatch> {
    MainThreadMarker::new()?;
    let class = AnyClass::get(c"NSEvent")?;
    let block = RcBlock::new(move |event: NonNull<AnyObject>| -> *mut AnyObject {
        // SAFETY: AppKit calls this with an `NSEvent` that lives during the
        // call. The mask lets only presses of keys through, which have a key
        // code (`unsigned short`), modifiers (`NSUInteger`) and `isARepeat`.
        let (key, flags, again): (u16, usize, bool) = unsafe {
            let event = event.as_ref();
            (msg_send![event, keyCode], msg_send![event, modifierFlags], msg_send![event, isARepeat])
        };
        if key == ESCAPE && flags & OTHER_KEYS == 0 && !again {
            f();
        }
        event.as_ptr()
    });
    // SAFETY: the method takes a mask of 64 bits and a block of this type,
    // which it copies, and returns an object or null. This is the main thread.
    // With a pool, nothing waits for one of the caller to be let go.
    let monitor: Option<Retained<AnyObject>> =
        autoreleasepool(|_| unsafe { msg_send![class, addLocalMonitorForEventsMatchingMask: KEY_DOWN, handler: &*block] });
    monitor.map(EscapeWatch)
}

impl Drop for EscapeWatch {
    fn drop(&mut self) {
        let Some(class) = AnyClass::get(c"NSEvent") else { return };
        // SAFETY: the object is what adding the monitor has returned, and it is
        // removed once. `Retained<AnyObject>` keeps it on the main thread.
        autoreleasepool(|_| unsafe { msg_send![class, removeMonitor: &*self.0] })
    }
}
