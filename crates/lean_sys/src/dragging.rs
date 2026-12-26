//! Dragging between the window and other programs, as far as the window library has nothing for
//! it: where the pointer is while files are over the window, and the way out for text and
//! addresses. All of it is for the main thread, and only a drag of the user starts anything.

#[cfg(target_os = "macos")]
use raw_window_handle::HasWindowHandle;

/// It may be copied there; bits as in [`drag_out`].
pub const OUT_COPY: u8 = 1;
/// It may be linked to.
pub const OUT_LINK: u8 = 2;

/// What another program can take.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outgoing {
    /// As text.
    pub text: String,
    /// As markup.
    pub html: String,
    /// As an address.
    pub url: String,
}

#[cfg(target_os = "macos")]
mod system {
    use std::cell::OnceCell;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    use objc2::encode::{Encode, Encoding};
    use objc2::rc::{autoreleasepool, Allocated, Retained};
    use objc2::runtime::{AnyClass, AnyObject, ClassBuilder, Sel};
    use objc2::{msg_send, sel, MainThreadMarker};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::{Outgoing, OUT_COPY, OUT_LINK};
    use crate::mac_app::string;

    /// `NSPoint`
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct At {
        x: f64,
        y: f64,
    }

    /// `NSSize`
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Size {
        width: f64,
        height: f64,
    }

    /// `NSRect`
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Area {
        origin: At,
        size: Size,
    }

    // SAFETY: laid out and named as the system has it, as are the two below.
    unsafe impl Encode for At {
        const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
    }

    // SAFETY: see above.
    unsafe impl Encode for Size {
        const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
    }

    // SAFETY: see above.
    unsafe impl Encode for Area {
        const ENCODING: Encoding = Encoding::Struct("CGRect", &[At::ENCODING, Size::ENCODING]);
    }

    /// `NSEventTypeLeftMouseDragged`
    const DRAGGED: usize = 6;
    /// `NSDragOperationCopy`, `Link` and `Generic`
    const COPY: usize = 1;
    const LINK: usize = 2;
    const GENERIC: usize = 4;
    /// The side of the picture under the pointer, in points.
    const PICTURE: f64 = 24.0;

    type Ended = Box<dyn FnOnce(u8) + Send>;

    /// What may be done with what is dragged now, and who hears what was.
    static ALLOWED: AtomicUsize = AtomicUsize::new(0);
    static ENDED: Mutex<Option<Ended>> = Mutex::new(None);

    thread_local! {
        /// The one source of all drags. AppKit may keep no hold on it.
        static SOURCE: OnceCell<Option<Retained<AnyObject>>> = const { OnceCell::new() };
    }

    /// `draggingSession:sourceOperationMaskForDraggingContext:`
    extern "C-unwind" fn operations(_: *mut AnyObject, _: Sel, _: *mut AnyObject, _: isize) -> usize {
        ALLOWED.load(Ordering::Relaxed)
    }

    /// `draggingSession:endedAtPoint:operation:`
    extern "C-unwind" fn ended(_: *mut AnyObject, _: Sel, _: *mut AnyObject, _: At, operation: usize) {
        let done = if operation & (COPY | GENERIC) != 0 {
            OUT_COPY
        } else if operation & LINK != 0 {
            OUT_LINK
        } else {
            0
        };
        let tell = ENDED.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(tell) = tell {
            tell(done);
        }
    }

    fn make_source() -> Option<Retained<AnyObject>> {
        let mut builder = ClassBuilder::new(c"LeaniumDragSource", AnyClass::get(c"NSObject")?)?;
        // SAFETY: the types are those that `NSDraggingSource` has for these methods: an object
        // and an `NSInteger` for an `NSUInteger`; and an object, a point and an `NSUInteger`.
        let class = unsafe {
            let mask: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, isize) -> usize = operations;
            builder.add_method(sel!(draggingSession:sourceOperationMaskForDraggingContext:), mask);
            let end: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, At, usize) = ended;
            builder.add_method(sel!(draggingSession:endedAtPoint:operation:), end);
            builder.register()
        };
        // SAFETY: a class of objects without anything of their own.
        unsafe { msg_send![class, new] }
    }

    /// The view of the window, with `f` in a pool of its own.
    fn with_view<R>(window: &impl HasWindowHandle, f: impl FnOnce(&AnyObject) -> Option<R>) -> Option<R> {
        MainThreadMarker::new()?;
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return None };
        // SAFETY: the handle is one of a window that lives, so this is its `NSView`, and this
        // is the main thread.
        autoreleasepool(|_| f(unsafe { handle.ns_view.cast::<AnyObject>().as_ref() }))
    }

    /// See the function of this name outside.
    pub fn pointer_in(window: &impl HasWindowHandle) -> Option<(f64, f64)> {
        with_view(window, |view| {
            // SAFETY: getters of the view and its window, which take and return what is named
            // here. A point is converted from the window if there is no other view.
            unsafe {
                let window: Option<Retained<AnyObject>> = msg_send![view, window];
                let at: At = msg_send![&*window?, mouseLocationOutsideOfEventStream];
                let at: At = msg_send![view, convertPoint: at, fromView: None::<&AnyObject>];
                let bounds: Area = msg_send![view, bounds];
                let from_top: bool = msg_send![view, isFlipped];
                Some((at.x, if from_top { at.y } else { bounds.size.height - at.y }))
            }
        })
    }

    /// See the function of this name outside.
    pub fn drag_out(window: &impl HasWindowHandle, what: &Outgoing, allowed: u8, tell: Ended) -> bool {
        let copy = if allowed & OUT_COPY != 0 { COPY | GENERIC } else { 0 };
        let mask = copy | if allowed & OUT_LINK != 0 { LINK } else { 0 };
        let kinds = [("public.url", &what.url), ("public.html", &what.html), ("public.utf8-plain-text", &what.text)];
        if mask == 0 || kinds.iter().all(|k| k.1.is_empty()) {
            return false;
        }
        let Some((x, y)) = pointer_in(window) else { return false };
        let begun = with_view(window, |view| {
            let class = |name| AnyClass::get(name);
            let (app, board, dragged, array) =
                (class(c"NSApplication")?, class(c"NSPasteboardItem")?, class(c"NSDraggingItem")?, class(c"NSArray")?);
            let source = SOURCE.with(|s| s.get_or_init(make_source).clone())?;
            // SAFETY: the methods take and return what is named here. The pasteboard item
            // copies the strings; the array and the session keep the item. A session begins
            // only with an event of the mouse being dragged, which this one is by its type.
            unsafe {
                let app: Retained<AnyObject> = msg_send![app, sharedApplication];
                let event: Option<Retained<AnyObject>> = msg_send![&*app, currentEvent];
                let event = event?;
                let kind: usize = msg_send![&*event, type];
                if kind != DRAGGED {
                    return None;
                }
                let item: Retained<AnyObject> = msg_send![board, new];
                for (kind, data) in kinds {
                    if !data.is_empty() {
                        let _: bool = msg_send![&*item, setString: &*string(data), forType: &*string(kind)];
                    }
                }
                let empty: Allocated<AnyObject> = msg_send![dragged, alloc];
                let item: Retained<AnyObject> = msg_send![empty, initWithPasteboardWriter: &*item];
                let name = string(if what.url.is_empty() { "doc.plaintext" } else { "link" });
                let picture: Option<Retained<AnyObject>> = match class(c"NSImage") {
                    Some(image) => msg_send![image, imageWithSystemSymbolName: &*name, accessibilityDescription: None::<&AnyObject>],
                    None => None,
                };
                let from_top: bool = msg_send![view, isFlipped];
                let bounds: Area = msg_send![view, bounds];
                let y = if from_top { y } else { bounds.size.height - y };
                let origin = At { x: x - PICTURE / 2.0, y: y - PICTURE / 2.0 };
                let frame = Area { origin, size: Size { width: PICTURE, height: PICTURE } };
                let _: () = msg_send![&*item, setDraggingFrame: frame, contents: picture.as_deref()];
                let items: Retained<AnyObject> = msg_send![array, arrayWithObject: &*item];
                ALLOWED.store(mask, Ordering::Relaxed);
                *ENDED.lock().unwrap_or_else(|e| e.into_inner()) = Some(tell);
                let session: Option<Retained<AnyObject>> =
                    msg_send![view, beginDraggingSessionWithItems: &*items, event: &*event, source: &*source];
                session.map(|_| ())
            }
        });
        if begun.is_none() {
            ENDED.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
        begun.is_some()
    }
}

/// Where the pointer is in a window, in points from its top left corner, also while something of
/// another program is dragged over it, of which the window library does not say where it is.
#[cfg(target_os = "macos")]
pub fn pointer_in(window: &impl HasWindowHandle) -> Option<(f64, f64)> {
    system::pointer_in(window)
}

/// Hands what the user drags out of this window to the system, for any program that he drops it
/// on. For the main thread, while the movement of the pointer is worked on. Returns whether
/// that has begun; then `tell` is called on this thread with what became of it, [`OUT_COPY`],
/// [`OUT_LINK`] or 0, and the window hears nothing of the button.
#[cfg(target_os = "macos")]
pub fn drag_out(window: &impl HasWindowHandle, what: &Outgoing, allowed: u8, tell: Box<dyn FnOnce(u8) + Send>) -> bool {
    system::drag_out(window, what, allowed, tell)
}
