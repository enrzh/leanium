//! The menu of the system with the programs that something can be handed to: Mail, Messages,
//! AirDrop and what else the user has.

use std::cell::RefCell;

use objc2::encode::{Encode, Encoding};
use objc2::rc::{autoreleasepool, Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, ClassBuilder, Sel};
use objc2::{msg_send, sel, MainThreadMarker};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::mac_app::string;

/// `NSRect`: where it is, and how large.
#[repr(C)]
#[derive(Clone, Copy)]
struct Area {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

/// The two halves of it, as the system names them.
const POINT: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
const SIZE: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);

// SAFETY: four numbers in a row, which is how the two structs in this one lie.
unsafe impl Encode for Area {
    const ENCODING: Encoding = Encoding::Struct("CGRect", &[POINT, SIZE]);
}

/// `NSRectEdgeMinY`
const EDGE: usize = 1;

/// Hears once whether the user has chosen a program.
pub type Chosen = Box<dyn FnOnce(bool)>;

struct Job {
    picker: Retained<AnyObject>,
    view: Retained<AnyObject>,
    /// The picker does not hold it itself.
    _delegate: Retained<AnyObject>,
    at: Area,
    tell: Chosen,
}

thread_local! {
    /// What is shared now: one thing at a time.
    static JOB: RefCell<Option<Job>> = const { RefCell::new(None) };
}

/// `leaniumShow:`, once the loop of the program is at it again: while the menu is there, the
/// system runs a loop of its own.
extern "C-unwind" fn show(_: *mut AnyObject, _: Sel, _: *mut AnyObject) {
    let job = JOB.with(|j| j.try_borrow().ok()?.as_ref().map(|j| (j.picker.clone(), j.view.clone(), j.at)));
    let Some((picker, view, at)) = job else { return };
    // SAFETY: the method takes a rectangle in the view, the view and an edge.
    unsafe { msg_send![&*picker, showRelativeToRect: at, ofView: &*view, preferredEdge: EDGE] }
}

/// `sharingServicePicker:didChooseSharingService:`, with nothing if the user has closed it.
extern "C-unwind" fn chose(_: *mut AnyObject, _: Sel, _: *mut AnyObject, service: *mut AnyObject) {
    let job = JOB.with(|j| j.try_borrow_mut().ok()?.take());
    let Some(job) = job else { return };
    // Both are in use until this has returned.
    let _ = Retained::autorelease_ptr(job.picker);
    let _ = Retained::autorelease_ptr(job._delegate);
    (job.tell)(!service.is_null());
}

fn delegate_class() -> Option<&'static AnyClass> {
    if let Some(class) = AnyClass::get(c"LeaniumShareDelegate") {
        return Some(class);
    }
    let mut builder = ClassBuilder::new(c"LeaniumShareDelegate", AnyClass::get(c"NSObject")?)?;
    // SAFETY: the types are those that `performSelector:withObject:afterDelay:` and
    // `NSSharingServicePickerDelegate` have for these methods.
    unsafe {
        let method: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) = show;
        builder.add_method(sel!(leaniumShow:), method);
        let method: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) = chose;
        builder.add_method(sel!(sharingServicePicker:didChooseSharingService:), method);
    }
    Some(builder.register())
}

/// Shows the menu for a text and an address (either may be empty) at a point of the window, in
/// points from its upper left corner. Returns false if there is one already, or nothing to
/// share. For the main thread, on which `tell` is called later, too.
pub fn share(window: &impl HasWindowHandle, at: (f64, f64), text: &str, url: &str, tell: Chosen) -> bool {
    let is_busy = JOB.with(|j| j.try_borrow().map_or(true, |j| j.is_some()));
    if MainThreadMarker::new().is_none() || is_busy || (text.is_empty() && url.is_empty()) {
        return false;
    }
    let Some(RawWindowHandle::AppKit(handle)) = window.window_handle().ok().map(|h| h.as_raw()) else { return false };
    let begun = autoreleasepool(|_| {
        let class = delegate_class()?;
        let (kind, list) = (AnyClass::get(c"NSSharingServicePicker")?, AnyClass::get(c"NSMutableArray")?);
        // SAFETY: the handle is one of a window that lives, so this is its `NSView`, on the main
        // thread. The methods take and return what is named here; the job holds all of it until
        // the user has chosen.
        unsafe {
            let view: Retained<AnyObject> = Retained::retain(handle.ns_view.as_ptr().cast::<AnyObject>())?;
            let items: Retained<AnyObject> = msg_send![list, new];
            if !text.is_empty() {
                let () = msg_send![&*items, addObject: &*string(text)];
            }
            if !url.is_empty() {
                let address: Option<Retained<AnyObject>> = msg_send![AnyClass::get(c"NSURL")?, URLWithString: &*string(url)];
                let () = msg_send![&*items, addObject: &*address?];
            }
            let empty: Allocated<AnyObject> = msg_send![kind, alloc];
            let picker: Retained<AnyObject> = msg_send![empty, initWithItems: &*items];
            let delegate: Retained<AnyObject> = msg_send![class, new];
            let () = msg_send![&*picker, setDelegate: &*delegate];
            let sound = |v: f64| if v.is_finite() { v.clamp(0.0, 20_000.0) } else { 0.0 };
            let at = Area { x: sound(at.0), y: sound(at.1), width: 1.0, height: 1.0 };
            JOB.with(|j| *j.borrow_mut() = Some(Job { picker, view, _delegate: delegate.clone(), at, tell }));
            let () = msg_send![
                &*delegate,
                performSelector: sel!(leaniumShow:),
                withObject: std::ptr::null::<AnyObject>(),
                afterDelay: 0.0_f64
            ];
        }
        Some(())
    });
    begun.is_some()
}
