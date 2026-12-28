//! What is on the screen, through ScreenCaptureKit, which is opened when it is first asked for. The user chooses a window,
//! a program or a screen in the picker of the system, and nothing else can be seen by this program: it
//! never asks for the right to see all.

use std::collections::BTreeMap;
use std::ffi::{c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::encode::{Encode, Encoding};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyClass, AnyObject, ClassBuilder, Sel};
use objc2::{msg_send, sel};

use super::{camera, lock, Caught, Fault, Tell, Wish};

/// How long a page waits before retiring the dialog.
const PATIENCE: Duration = Duration::from_secs(300);
/// How often it is looked whether the page still wants it.
const LOOK: Duration = Duration::from_millis(200);
const START: Duration = Duration::from_secs(10);
/// The largest picture for a page that does not say what it wants.
const USUAL: (u32, u32) = (1920, 1200);

/// `CGRect`
#[repr(C)]
#[derive(Clone, Copy)]
struct Rect([f64; 4]);

// SAFETY: a `CGRect` has a point and a size of two `CGFloat` each, which lie in it like this.
unsafe impl Encode for Rect {
    const ENCODING: Encoding = Encoding::Struct(
        "CGRect",
        &[Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]), Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING])],
    );
}

/// `CMTime`
#[repr(C)]
#[derive(Clone, Copy)]
struct Time {
    value: i64,
    scale: i32,
    flags: u32,
    epoch: i64,
}

// SAFETY: the fields of a `CMTime`, in their order.
unsafe impl Encode for Time {
    const ENCODING: Encoding = Encoding::Struct("?", &[i64::ENCODING, i32::ENCODING, u32::ENCODING, i64::ENCODING]);
}

extern "C" {
    // Of libSystem, which every program has.
    fn dispatch_queue_create(label: *const c_char, attributes: *const c_void) -> *mut AnyObject;
    fn dispatch_async_f(queue: *const c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_after_f(when: u64, queue: *const c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
    static _dispatch_main_q: c_void;
}

/// Runs this on the main thread, soon.
fn on_main(work: extern "C" fn(*mut c_void)) {
    // SAFETY: the main queue is always there, and the work takes no context.
    unsafe { dispatch_async_f(&raw const _dispatch_main_q, ptr::null_mut(), work) };
}

fn class(name: &std::ffi::CStr) -> Option<&'static AnyClass> {
    static OPEN: OnceLock<bool> = OnceLock::new();
    // SAFETY: the path is a C string; the framework is one of the system and is never closed.
    let is_open = OPEN.get_or_init(|| unsafe {
        !libc::dlopen(c"/System/Library/Frameworks/ScreenCaptureKit.framework/ScreenCaptureKit".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL).is_null()
    });
    AnyClass::get(name).filter(|_| *is_open)
}

/// What the user has chosen (`SCContentFilter`).
pub(super) struct Filter(Retained<AnyObject>);

// SAFETY: a filter does not change, and may be used on any thread.
unsafe impl Send for Filter {}

/// The slot stays reserved until the main queue has removed this observer.
struct Choice {
    observer: usize,
    tell: Option<Sender<Option<Filter>>>,
    _active: Use,
}

static WAITS: Mutex<Option<Choice>> = Mutex::new(None);
struct Dialog {
    picker: Retained<AnyObject>,
    observer: Retained<AnyObject>,
}

thread_local! {
    static DIALOG: std::cell::RefCell<Option<Dialog>> = const { std::cell::RefCell::new(None) };
}
/// Streams that run, and choices under way.
static USED: AtomicUsize = AtomicUsize::new(0);

fn answer(observer: usize, filter: Option<Filter>) {
    let tell = lock(&WAITS).as_mut().filter(|c| c.observer == observer).and_then(|c| c.tell.take());
    if let Some(tell) = tell { let _ = tell.send(filter); }
}

/// `contentSharingPicker:didUpdateWithFilter:forStream:`
extern "C-unwind" fn chosen(this: *mut AnyObject, _: Sel, _: *mut AnyObject, filter: *mut AnyObject, stream: *mut AnyObject) {
    if !stream.is_null() { return; }
    // SAFETY: the filter lives during the call; this keeps it.
    answer(this as usize, unsafe { Retained::retain(filter) }.map(Filter));
}

/// `contentSharingPicker:didCancelForStream:`
extern "C-unwind" fn cancelled(this: *mut AnyObject, _: Sel, _: *mut AnyObject, stream: *mut AnyObject) {
    if stream.is_null() { answer(this as usize, None); }
}

/// `contentSharingPickerStartDidFailWithError:`
extern "C-unwind" fn failed(this: *mut AnyObject, _: Sel, _: *mut AnyObject) {
    answer(this as usize, None);
}

/// Each presentation gets its own observer so queued callbacks retain their identity.
fn observer() -> Option<Retained<AnyObject>> {
    static CLASS: OnceLock<Option<&'static AnyClass>> = OnceLock::new();
    let class = (*CLASS.get_or_init(|| {
        let mut builder = ClassBuilder::new(c"LeaniumPickerObserver", AnyClass::get(c"NSObject")?)?;
        // SAFETY: the types are those of the methods of `SCContentSharingPickerObserver`, which take
        // objects only.
        unsafe {
            let method: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject) = chosen;
            builder.add_method(sel!(contentSharingPicker:didUpdateWithFilter:forStream:), method);
            let method: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) = cancelled;
            builder.add_method(sel!(contentSharingPicker:didCancelForStream:), method);
            let method: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) = failed;
            builder.add_method(sel!(contentSharingPickerStartDidFailWithError:), method);
        }
        Some(builder.register())
    }))?;
    // SAFETY: a new object of the registered class.
    unsafe { msg_send![class, new] }
}

fn picker() -> Option<Retained<AnyObject>> {
    let class = class(c"SCContentSharingPicker")?;
    // SAFETY: a getter of the class.
    unsafe { msg_send![class, sharedPicker] }
}

/// On the main thread.
extern "C" fn present(_: *mut c_void) {
    autoreleasepool(|_| {
        let found = picker().zip(observer()).zip(class(c"SCContentSharingPickerConfiguration"));
        let Some(((picker, observer), configuration)) = found else { return answer(0, None) };
        if let Some(choice) = lock(&WAITS).as_mut() {
            choice.observer = Retained::as_ptr(&observer) as usize;
        } else {
            return;
        }
        DIALOG.with_borrow_mut(|slot| *slot = Some(Dialog { picker: picker.clone(), observer: observer.clone() }));
        // SAFETY: DIALOG keeps the object alive until removal on this queue.
        // The modes are a window, a program and a screen.
        unsafe {
            let made: Option<Retained<AnyObject>> = msg_send![configuration, new];
            if let Some(made) = made {
                let () = msg_send![&*made, setAllowedPickerModes: 1usize | 4 | 16];
                let () = msg_send![&*made, setAllowsChangingSelectedContent: false];
                let () = msg_send![&*picker, setDefaultConfiguration: &*made];
            }
            let () = msg_send![&*picker, addObserver: &*observer];
            let () = msg_send![&*picker, setActive: true];
            let () = msg_send![&*picker, present];
        }
    });
}

/// Called exactly once by the worker, even if the system never replies.
extern "C" fn close(_: *mut c_void) {
    autoreleasepool(|_| {
        if let Some(Dialog { picker, observer }) = DIALOG.with_borrow_mut(Option::take) {
            // SAFETY: this is the observer registered on this main queue.
            let () = unsafe { msg_send![&*picker, removeObserver: &*observer] };
            if !release_choice(false) {
                // No terminal callback. Disable system interaction before reuse.
                // SAFETY: the shared picker's active property, on the main queue.
                let () = unsafe { msg_send![&*picker, setActive: false] };
                DIALOG.with_borrow_mut(|slot| *slot = Some(Dialog { picker, observer }));
                on_main(confirm_closed);
            }
        } else {
            // Presentation failed before registering an observer.
            release_choice(true);
        }
    });
}

extern "C" fn confirm_closed(_: *mut c_void) {
    autoreleasepool(|_| {
        let Some(dialog) = DIALOG.with_borrow_mut(Option::take) else { return };
        let picker = &*dialog.picker;
        // SAFETY: the active property of the same singleton, one main queue turn later.
        let active: bool = unsafe { msg_send![picker, isActive] };
        if active {
            // SAFETY: retry without spinning the main queue.
            unsafe {
                let () = msg_send![picker, setActive: false];
                DIALOG.with_borrow_mut(|slot| *slot = Some(dialog));
                dispatch_after_f(dispatch_time(0, 200_000_000), &raw const _dispatch_main_q, ptr::null_mut(), confirm_closed);
            }
            return;
        }
        if USED.load(Ordering::Acquire) > 1 {
            // SAFETY: restore system controls for existing streams.
            let () = unsafe { msg_send![picker, setActive: true] };
        }
        release_choice(true);
    });
}

// A terminal callback takes the sender. Without one we require confirmation
// that the picker was disabled before another observer can be installed.
fn release_choice(deactivated: bool) -> bool {
    let mut waits = lock(&WAITS);
    if !deactivated && waits.as_ref().is_some_and(|c| c.tell.is_some()) {
        return false;
    }
    waits.take();
    true
}

/// On the main thread: the picker goes if nobody needs it.
extern "C" fn rest(_: *mut c_void) {
    autoreleasepool(|_| {
        if USED.load(Ordering::Acquire) == 0 {
            if let Some(picker) = picker() {
                // SAFETY: a setter of the picker.
                let () = unsafe { msg_send![&*picker, setActive: false] };
            }
        }
    });
}

/// Keeps the picker active.
struct Use;

impl Use {
    fn begin() -> Use {
        USED.fetch_add(1, Ordering::AcqRel);
        Use
    }
}

impl Drop for Use {
    fn drop(&mut self) {
        USED.fetch_sub(1, Ordering::AcqRel);
        on_main(rest);
    }
}

/// What the user chooses, for which this waits, but not longer than the page wants it.
pub(super) fn choose(stop: &AtomicBool) -> Result<Filter, Fault> {
    class(c"SCContentSharingPicker").ok_or(Fault::Missing)?;
    let (tell, told) = channel();
    reserve(tell)?;
    on_main(present);
    let mut result = Err(Fault::Denied);
    let end = Instant::now() + PATIENCE;
    while !stop.load(Ordering::Acquire) && Instant::now() < end {
        match told.recv_timeout(LOOK) {
            Ok(filter) if !stop.load(Ordering::Acquire) && Instant::now() < end => {
                result = filter.ok_or(Fault::Denied);
                break;
            }
            Err(RecvTimeoutError::Timeout) => continue,
            _ => break,
        }
    }
    on_main(close);
    result
}

fn reserve(tell: Sender<Option<Filter>>) -> Result<(), Fault> {
    let mut waits = lock(&WAITS);
    if waits.is_some() {
        return Err(Fault::Busy);
    }
    *waits = Some(Choice { observer: 0, tell: Some(tell), _active: Use::begin() });
    Ok(())
}

/// Who gets the pictures of a delegate, by its address. It is there as long as its stream.
static TELLS: Mutex<BTreeMap<usize, Tell>> = Mutex::new(BTreeMap::new());

/// `stream:didOutputSampleBuffer:ofType:`
extern "C-unwind" fn caught(this: *mut AnyObject, _: Sel, _: *mut AnyObject, sample: *mut c_void, kind: isize) {
    let Some(tell) = lock(&TELLS).get(&(this as usize)).cloned().filter(|_| kind == 0) else { return };
    // Without a picture in it nothing has changed.
    if let Some(picture) = camera::picture_of(sample) {
        tell.tell(Caught::Picture(Arc::new(picture)));
    }
}

/// `stream:didStopWithError:`, also if the user ends it by the system.
extern "C-unwind" fn stopped(this: *mut AnyObject, _: Sel, _: *mut AnyObject, _: *mut AnyObject) {
    let tell = lock(&TELLS).get(&(this as usize)).cloned();
    if let Some(tell) = tell {
        tell.end();
    }
}

fn delegate() -> Option<Retained<AnyObject>> {
    static CLASS: OnceLock<Option<&'static AnyClass>> = OnceLock::new();
    let class = (*CLASS.get_or_init(|| {
        let mut builder = ClassBuilder::new(c"LeaniumScreenDelegate", AnyClass::get(c"NSObject")?)?;
        // SAFETY: the types are those of the methods of `SCStreamOutput` and `SCStreamDelegate`: objects, a pointer,
        // and an `NSInteger`.
        unsafe {
            let method: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut c_void, isize) = caught;
            builder.add_method(sel!(stream:didOutputSampleBuffer:ofType:), method);
            let method: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) = stopped;
            builder.add_method(sel!(stream:didStopWithError:), method);
        }
        Some(builder.register())
    }))?;
    // SAFETY: a new object of this class.
    unsafe { msg_send![class, new] }
}

/// The size for something so large, in what is wanted; even, and never larger than it is.
fn fitted(has: (f64, f64), wants: (u32, u32)) -> (usize, usize) {
    let wants = (if wants.0 == 0 { USUAL.0 } else { wants.0 }, if wants.1 == 0 { USUAL.1 } else { wants.1 });
    let has = if has.0 >= 1.0 && has.1 >= 1.0 { has } else { (f64::from(USUAL.0), f64::from(USUAL.1)) };
    let area = (crate::video::MAX_AREA as f64 / (has.0 * has.1)).sqrt();
    let scale = (f64::from(wants.0.min(4096)) / has.0).min(f64::from(wants.1.min(4096)) / has.1).min(area).min(1.0);
    let side = |s: f64| ((s * scale).clamp(32.0, 4096.0) as usize) & !1;
    (side(has.0), side(has.1))
}

/// Something on the screen that is seen now.
pub(super) struct Screen {
    stream: Retained<AnyObject>,
    delegate: Retained<AnyObject>,
    _queue: Retained<AnyObject>,
    _use: Use,
}

impl Screen {
    pub fn start(wish: &Wish, filter: &Filter, tell: Tell) -> Result<Screen, Fault> {
        autoreleasepool(|_| {
            let class = |name| class(name).ok_or(Fault::Missing);
            let in_use = Use::begin();
            let delegate = delegate().ok_or(Fault::Busy)?;
            // SAFETY: a queue that does one thing after another; the reference is ours.
            let queue = unsafe { Retained::from_raw(dispatch_queue_create(c"leanium.screen".as_ptr(), ptr::null())) }.ok_or(Fault::Busy)?;
            // SAFETY: getters of a filter, and a new object.
            let (area, scale, settings): (Rect, f32, Option<Retained<AnyObject>>) = unsafe {
                (msg_send![&*filter.0, contentRect], msg_send![&*filter.0, pointPixelScale], msg_send![class(c"SCStreamConfiguration")?, new])
            };
            let settings = settings.ok_or(Fault::Busy)?;
            let scale = f64::from(scale).clamp(1.0, 4.0);
            let (width, height) = fitted((area.0[2] * scale, area.0[3] * scale), wish.size);
            // SAFETY: setters with what they take; then the stream is made of all this, and hears of the
            // delegate, which stays as long as it.
            let stream: Option<Retained<AnyObject>> = unsafe {
                let () = msg_send![&*settings, setWidth: width];
                let () = msg_send![&*settings, setHeight: height];
                let () = msg_send![&*settings, setPixelFormat: u32::from_be_bytes(*b"BGRA")];
                let () = msg_send![&*settings, setMinimumFrameInterval: Time { value: 1, scale: 30, flags: 1, epoch: 0 }];
                let () = msg_send![&*settings, setShowsCursor: true];
                let new: objc2::rc::Allocated<AnyObject> = msg_send![class(c"SCStream")?, alloc];
                msg_send![new, initWithFilter: &*filter.0, configuration: &*settings, delegate: &*delegate]
            };
            let stream = stream.ok_or(Fault::Busy)?;
            // SAFETY: takes the delegate, 0 for pictures, a queue, and a place for an error, which may be null.
            let takes: bool = unsafe {
                msg_send![&*stream, addStreamOutput: &*delegate, type: 0isize, sampleHandlerQueue: &*queue, error: ptr::null_mut::<*mut AnyObject>()]
            };
            if !takes {
                return Err(Fault::Busy);
            }
            lock(&TELLS).insert(Retained::as_ptr(&delegate) as usize, tell);
            // From here on it is stopped when it goes.
            let screen = Screen { stream, delegate, _queue: queue, _use: in_use };
            let (say, said) = channel();
            let block = RcBlock::new(move |error: *mut AnyObject| {
                let _ = say.send(error.is_null());
            });
            // SAFETY: the block takes an error or nothing, and is copied; all that it has can go to other threads.
            let () = unsafe { msg_send![&*screen.stream, startCaptureWithCompletionHandler: &*block] };
            if said.recv_timeout(START).unwrap_or(false) { Ok(screen) } else { Err(Fault::Denied) }
        })
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        autoreleasepool(|_| {
            let (say, said) = channel();
            let block = RcBlock::new(move |_: *mut AnyObject| {
                let _ = say.send(());
            });
            // SAFETY: as above.
            let () = unsafe { msg_send![&*self.stream, stopCaptureWithCompletionHandler: &*block] };
            // The sign stays until it is off.
            let _ = said.recv_timeout(START);
            lock(&TELLS).remove(&(Retained::as_ptr(&self.delegate) as usize));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abandoned_dialog_releases_after_deactivation_and_ignores_old_answers() {
        let (first, gone) = channel();
        reserve(first).unwrap();
        lock(&WAITS).as_mut().unwrap().observer = 1;
        drop(gone);
        let (next, receive) = channel();
        assert!(matches!(reserve(next.clone()), Err(Fault::Busy)));
        assert!(!release_choice(false));
        assert!(matches!(reserve(next.clone()), Err(Fault::Busy)));
        assert!(release_choice(true));
        reserve(next).unwrap();
        lock(&WAITS).as_mut().unwrap().observer = 2;
        answer(1, None);
        assert!(receive.try_recv().is_err());
        answer(2, None);
        assert!(receive.recv().unwrap().is_none());
        assert!(release_choice(false));
    }

    #[test]
    fn a_screen_fits_into_what_is_wanted() {
        assert_eq!(fitted((5120.0, 5120.0), (4096, 4096)), (3072, 3072));
        assert_eq!(fitted((3840.0, 2160.0), (0, 0)), (1920, 1080));
        assert_eq!(fitted((801.0, 601.0), (0, 0)), (800, 600));
        assert_eq!(fitted((2000.0, 1000.0), (1000, 1000)), (1000, 500));
        assert_eq!(fitted((f64::NAN, 1.0), (0, 0)), (1920, 1200));
    }

    /// The system knows all methods that are called here, with these types. Nothing is shown and nothing seen.
    #[test]
    fn the_system_has_what_is_used() {
        let Some(picker) = class(c"SCContentSharingPicker") else { return };
        assert!(picker.instance_method(sel!(present)).is_some() && picker.instance_method(sel!(setActive:)).is_some());
        assert!(picker.instance_method(sel!(addObserver:)).is_some() && picker.instance_method(sel!(setDefaultConfiguration:)).is_some());
        assert!(picker.instance_method(sel!(removeObserver:)).is_some() && picker.instance_method(sel!(isActive)).is_some());
        let stream = class(c"SCStream").unwrap();
        for name in [
            sel!(initWithFilter:configuration:delegate:), sel!(addStreamOutput:type:sampleHandlerQueue:error:),
            sel!(startCaptureWithCompletionHandler:), sel!(stopCaptureWithCompletionHandler:),
        ] {
            assert!(stream.instance_method(name).is_some(), "{name:?}");
        }
        let filter = class(c"SCContentFilter").unwrap();
        assert!(filter.instance_method(sel!(contentRect)).is_some() && filter.instance_method(sel!(pointPixelScale)).is_some());
        // Settings are only an object. With checks on, a wrong type here ends the test.
        // SAFETY: a new object, and setters and getters of it.
        unsafe {
            let settings: Retained<AnyObject> = msg_send![class(c"SCStreamConfiguration").unwrap(), new];
            let () = msg_send![&*settings, setWidth: 640usize];
            let () = msg_send![&*settings, setHeight: 480usize];
            let () = msg_send![&*settings, setPixelFormat: u32::from_be_bytes(*b"BGRA")];
            let () = msg_send![&*settings, setMinimumFrameInterval: Time { value: 1, scale: 30, flags: 1, epoch: 0 }];
            let () = msg_send![&*settings, setShowsCursor: true];
            let (width, pause): (usize, Time) = (msg_send![&*settings, width], msg_send![&*settings, minimumFrameInterval]);
            assert_eq!((width, pause.value, pause.scale, pause.flags, pause.epoch), (640, 1, 30, 1, 0));
            let modes: Retained<AnyObject> = msg_send![class(c"SCContentSharingPickerConfiguration").unwrap(), new];
            let () = msg_send![&*modes, setAllowedPickerModes: 21usize];
            let () = msg_send![&*modes, setAllowsChangingSelectedContent: false];
            let set: usize = msg_send![&*modes, allowedPickerModes];
            assert_eq!(set, 21);
        }
        assert!(delegate().is_some() && observer().is_some());
    }
}
