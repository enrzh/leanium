//! The print dialog of the system, for sheets that somebody else draws. It hangs on the window as
//! a sheet, so that the program goes on; AppKit asks for each sheet when it shows or prints it.

use std::cell::RefCell;
use std::ptr::null_mut;
use std::rc::Rc;

use objc2::encode::{Encode, Encoding, RefEncode};
use objc2::rc::{autoreleasepool, Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{msg_send, sel, MainThreadMarker};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::mac_app::string;
use crate::PageVec;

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

/// `NSRange`
#[repr(C)]
#[derive(Clone, Copy)]
struct Range {
    at: usize,
    length: usize,
}

// SAFETY: laid out and named as the system has it, as are the three below.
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

// SAFETY: see above.
unsafe impl Encode for Range {
    const ENCODING: Encoding = Encoding::Struct("_NSRange", &[usize::ENCODING, usize::ENCODING]);
}

// SAFETY: a pointer to one is that and nothing more.
unsafe impl RefEncode for Range {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Range::ENCODING);
}

/// Pixels for a point on paper, and on the screen.
const FINE: f64 = 3.0;
const COARSE: f64 = 1.5;
/// Most pixels of a sheet.
const MOST: f64 = 12e6;
/// The parts of the dialog: copies, pages, the size of the paper and which way it lies, and the
/// picture of what comes.
const PARTS: usize = 1 | 1 << 1 | 1 << 2 | 1 << 3 | 1 << 17;
/// `NSPaperOrientationLandscape`
const LANDSCAPE: isize = 1;

/// Draws a sheet, counted from 0, with so many pixels: premultiplied RGBA from the top.
pub type DrawSheet = Box<dyn Fn(usize, (u32, u32)) -> Option<PageVec<u8>>>;

struct Job {
    /// The sizes of the sheets in points.
    sizes: Vec<(f32, f32)>,
    draw: DrawSheet,
    operation: Retained<AnyObject>,
}

thread_local! {
    /// What is printed now: one thing at a time.
    static JOB: RefCell<Option<Rc<Job>>> = const { RefCell::new(None) };
}

fn job() -> Option<Rc<Job>> {
    JOB.with(|j| j.try_borrow().ok()?.clone())
}

/// The size of the paper that the user has chosen, and the part of it that the printer reaches.
fn paper(job: &Job) -> (Size, Area) {
    // SAFETY: getters of an `NSPrintOperation` and its `NSPrintInfo`, with the types that they
    // have there.
    let (size, area): (Size, Area) = unsafe {
        let info: Retained<AnyObject> = msg_send![&*job.operation, printInfo];
        (msg_send![&*info, paperSize], msg_send![&*info, imageablePageBounds])
    };
    let sound = |v: f64| if v.is_finite() { v.clamp(1.0, 20_000.0) } else { 1.0 };
    (Size { width: sound(size.width), height: sound(size.height) }, area)
}

/// Where a sheet of this size goes on the paper: as large as it can be, in the middle.
fn fitted(sheet: (f32, f32), within: Area) -> Area {
    let (width, height) = (f64::from(sheet.0).max(1.0), f64::from(sheet.1).max(1.0));
    let by = (within.size.width / width).min(within.size.height / height).max(0.0);
    let size = Size { width: width * by, height: height * by };
    let x = within.origin.x + (within.size.width - size.width) / 2.0;
    let y = within.origin.y + (within.size.height - size.height) / 2.0;
    Area { origin: At { x, y }, size }
}

/// Pixels for a sheet that is so large on the paper.
fn pixels(size: Size, fine: bool) -> (u32, u32) {
    let area = (size.width * size.height).max(1.0);
    let by = if fine { FINE } else { COARSE }.min((MOST / area).sqrt());
    let side = |v: f64| (v * by).round().clamp(1.0, 16_000.0) as u32;
    (side(size.width), side(size.height))
}

/// `knowsPageRange:`
extern "C-unwind" fn knows_range(view: *mut AnyObject, _: Sel, range: *mut Range) -> Bool {
    let Some(job) = job() else { return Bool::NO };
    let (size, _) = paper(&job);
    let all = Size { width: size.width, height: size.height * job.sizes.len() as f64 };
    // SAFETY: AppKit calls this for a view that lives, with a range that it wants to have filled.
    unsafe {
        let Some(view) = view.as_ref() else { return Bool::NO };
        let () = msg_send![view, setFrameSize: all];
        if let Some(range) = range.as_mut() {
            *range = Range { at: 1, length: job.sizes.len() };
        }
    }
    Bool::YES
}

/// `rectForPage:`: they lie one above the other.
extern "C-unwind" fn rect_for(_: *mut AnyObject, _: Sel, page: isize) -> Area {
    let size = job().map_or(Size { width: 1.0, height: 1.0 }, |job| paper(&job).0);
    Area { origin: At { x: 0.0, y: (page.max(1) - 1) as f64 * size.height }, size }
}

/// `drawRect:`
extern "C-unwind" fn draw(_: *mut AnyObject, _: Sel, dirty: Area) {
    let Some(job) = job() else { return };
    let (size, reach) = paper(&job);
    // SAFETY: the context that AppKit draws with now, if there is one.
    let on_screen = unsafe {
        let Some(class) = AnyClass::get(c"NSGraphicsContext") else { return };
        let context: Option<Retained<AnyObject>> = msg_send![class, currentContext];
        let Some(context) = context else { return };
        let on_screen: bool = msg_send![&*context, isDrawingToScreen];
        on_screen
    };
    // A hair of the next one does not count.
    let first = ((dirty.origin.y + 0.5) / size.height).max(0.0) as usize;
    let end = ((dirty.origin.y + dirty.size.height - 0.5) / size.height).ceil().max(0.0) as usize;
    for page in first..end.min(job.sizes.len()) {
        let Some(sheet) = job.sizes.get(page) else { break };
        let mut place = fitted(*sheet, reach);
        place.origin.y += page as f64 * size.height;
        let pixels = pixels(place.size, !on_screen);
        if let Some(picture) = (job.draw)(page, pixels) {
            autoreleasepool(|_| put(&picture, pixels, place));
        }
    }
}

/// Draws the picture there.
fn put(picture: &[u8], (width, height): (u32, u32), place: Area) -> Option<()> {
    let bytes = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if bytes == 0 || picture.len() != bytes {
        return None;
    }
    let (kind, space) = (AnyClass::get(c"NSBitmapImageRep")?, AnyClass::get(c"NSColorSpace")?);
    let (wide, high) = (width as isize, height as isize);
    // SAFETY: the initializer makes a picture of just this form with memory of its own, of
    // `height` rows of `width * 4` bytes, which are filled before it is drawn.
    unsafe {
        let empty: Allocated<AnyObject> = msg_send![kind, alloc];
        let name = string("NSCalibratedRGBColorSpace");
        let rep: Option<Retained<AnyObject>> = msg_send![
            empty,
            initWithBitmapDataPlanes: null_mut::<*mut u8>(),
            pixelsWide: wide,
            pixelsHigh: high,
            bitsPerSample: 8_isize,
            samplesPerPixel: 4_isize,
            hasAlpha: true,
            isPlanar: false,
            colorSpaceName: &*name,
            bytesPerRow: wide * 4,
            bitsPerPixel: 32_isize
        ];
        let rep = rep?;
        let to: *mut u8 = msg_send![&*rep, bitmapData];
        if to.is_null() {
            return None;
        }
        std::ptr::copy_nonoverlapping(picture.as_ptr(), to, bytes);
        // The numbers are those of sRGB.
        let srgb: Retained<AnyObject> = msg_send![space, sRGBColorSpace];
        let tagged: Option<Retained<AnyObject>> = msg_send![&*rep, bitmapImageRepByRetaggingWithColorSpace: &*srgb];
        let _: bool = msg_send![&*tagged.unwrap_or(rep), drawInRect: place];
    }
    Some(())
}

/// The user has printed it, or not.
extern "C-unwind" fn done(_: *mut AnyObject, _: Sel, _: *mut AnyObject, _: Bool, _: *mut std::ffi::c_void) {
    let job = JOB.with(|j| j.try_borrow_mut().ok().and_then(|mut j| j.take()));
    if let Some(job) = job {
        // It is the one that calls this, and lives until it has returned.
        let _ = Retained::autorelease_ptr(job.operation.clone());
    }
}

fn view_class() -> Option<&'static AnyClass> {
    if let Some(class) = AnyClass::get(c"LeaniumPaperView") {
        return Some(class);
    }
    let mut builder = ClassBuilder::new(c"LeaniumPaperView", AnyClass::get(c"NSView")?)?;
    // SAFETY: the types are those that `NSView` has for these methods, and for the last one those
    // that an `NSPrintOperation` calls it with.
    unsafe {
        let method: extern "C-unwind" fn(*mut AnyObject, Sel, *mut Range) -> Bool = knows_range;
        builder.add_method(sel!(knowsPageRange:), method);
        let method: extern "C-unwind" fn(*mut AnyObject, Sel, isize) -> Area = rect_for;
        builder.add_method(sel!(rectForPage:), method);
        let method: extern "C-unwind" fn(*mut AnyObject, Sel, Area) = draw;
        builder.add_method(sel!(drawRect:), method);
        let method: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, Bool, *mut std::ffi::c_void) = done;
        builder.add_method(sel!(leaniumPrinted:success:context:), method);
    }
    Some(builder.register())
}

/// Shows the dialog for sheets of these sizes (in points) on a window. Returns false if there is
/// one already, or it cannot be shown. For the main thread, on which `draw` is called, too.
pub fn print_sheets(window: &impl HasWindowHandle, title: &str, sizes: Vec<(f32, f32)>, draw: DrawSheet) -> bool {
    if MainThreadMarker::new().is_none() || sizes.is_empty() || job().is_some() {
        return false;
    }
    let Some(RawWindowHandle::AppKit(handle)) = window.window_handle().ok().map(|h| h.as_raw()) else { return false };
    let lies = sizes.first().is_some_and(|s| s.0 > s.1);
    let begun = autoreleasepool(|_| {
        let (info, operation) = (AnyClass::get(c"NSPrintInfo")?, AnyClass::get(c"NSPrintOperation")?);
        let class = view_class()?;
        // SAFETY: the handle is one of a window that lives, so this is its `NSView`, on the main
        // thread. The methods take and return what is named here. The operation holds the view;
        // the job holds the operation until it has said that it is over.
        unsafe {
            let window: Option<Retained<AnyObject>> = msg_send![handle.ns_view.cast::<AnyObject>().as_ref(), window];
            let window = window?;
            let sheet: Option<Retained<AnyObject>> = msg_send![&*window, attachedSheet];
            if sheet.is_some() {
                return None;
            }
            let shared: Retained<AnyObject> = msg_send![info, sharedPrintInfo];
            let info: Retained<AnyObject> = msg_send![&*shared, copy];
            let () = msg_send![&*info, setTopMargin: 0.0_f64];
            let () = msg_send![&*info, setBottomMargin: 0.0_f64];
            let () = msg_send![&*info, setLeftMargin: 0.0_f64];
            let () = msg_send![&*info, setRightMargin: 0.0_f64];
            let () = msg_send![&*info, setHorizontallyCentered: false];
            let () = msg_send![&*info, setVerticallyCentered: false];
            if lies {
                let () = msg_send![&*info, setOrientation: LANDSCAPE];
            }
            let empty: Allocated<AnyObject> = msg_send![class, alloc];
            let frame = Area { origin: At { x: 0.0, y: 0.0 }, size: msg_send![&*info, paperSize] };
            let view: Retained<AnyObject> = msg_send![empty, initWithFrame: frame];
            let operation: Option<Retained<AnyObject>> = msg_send![operation, printOperationWithView: &*view, printInfo: &*info];
            let operation = operation?;
            let () = msg_send![&*operation, setJobTitle: &*string(title)];
            let () = msg_send![&*operation, setCanSpawnSeparateThread: false];
            let panel: Retained<AnyObject> = msg_send![&*operation, printPanel];
            let () = msg_send![&*panel, setOptions: PARTS];
            JOB.with(|j| *j.borrow_mut() = Some(Rc::new(Job { sizes, draw, operation: operation.clone() })));
            let () = msg_send![
                &*operation,
                runOperationModalForWindow: &*window,
                delegate: &*view,
                didRunSelector: sel!(leaniumPrinted:success:context:),
                contextInfo: null_mut::<std::ffi::c_void>()
            ];
        }
        Some(())
    });
    begun.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sheet_fits_on_the_paper() {
        let within = Area { origin: At { x: 10.0, y: 20.0 }, size: Size { width: 400.0, height: 800.0 } };
        let a = fitted((200.0, 200.0), within);
        assert_eq!((a.origin.x, a.origin.y, a.size.width, a.size.height), (10.0, 220.0, 400.0, 400.0));
        assert_eq!(pixels(Size { width: 600.0, height: 800.0 }, true), (1800, 2400));
        assert_eq!(pixels(Size { width: 600.0, height: 800.0 }, false), (900, 1200));
        let (w, h) = pixels(Size { width: 9000.0, height: 9000.0 }, true);
        assert!(u64::from(w) * u64::from(h) <= 12_100_000);
    }
}
