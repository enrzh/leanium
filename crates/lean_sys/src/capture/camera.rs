//! The cameras of the system, through AVFoundation, which is opened when it is first asked for.

use std::collections::BTreeMap;
use std::ffi::{c_char, c_void, CStr};
use std::ptr;
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{msg_send, sel};
use objc2_core_foundation::CFString;

use super::{lock, Caught, Device, Fault, Kind, Picture, Tell, Wish};
use crate::video::fits;

/// Longer than the question of the system should ever be there.
const PATIENCE: Duration = Duration::from_secs(300);

type Ref = *const c_void;

/// What is used of the C interfaces.
struct Api {
    image: unsafe extern "C" fn(Ref) -> Ref,
    lock: unsafe extern "C" fn(Ref, u64) -> i32,
    unlock: unsafe extern "C" fn(Ref, u64) -> i32,
    base: unsafe extern "C" fn(Ref) -> *const u8,
    row: unsafe extern "C" fn(Ref) -> usize,
    width: unsafe extern "C" fn(Ref) -> usize,
    height: unsafe extern "C" fn(Ref) -> usize,
    format: unsafe extern "C" fn(Ref) -> u32,
}

extern "C" {
    /// Of libSystem, which every program has.
    fn dispatch_queue_create(label: *const c_char, attributes: *const c_void) -> *mut AnyObject;
}

fn framework(path: &CStr) -> Option<*mut c_void> {
    // SAFETY: the path is a C string; the framework is one of the system and is never closed.
    let library = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
    (!library.is_null()).then_some(library)
}

fn load() -> Option<Api> {
    framework(c"/System/Library/Frameworks/AVFoundation.framework/AVFoundation")?;
    let cm = framework(c"/System/Library/Frameworks/CoreMedia.framework/CoreMedia")?;
    let cv = framework(c"/System/Library/Frameworks/CoreVideo.framework/CoreVideo")?;
    macro_rules! function {
        ($library:expr, $name:literal) => {{
            // SAFETY: the library is open, and the name a C string.
            let found = unsafe { libc::dlsym($library, $name.as_ptr()) };
            if found.is_null() {
                return None;
            }
            // SAFETY: the field it goes to has the signature that the headers of the system give
            // the function of this name.
            unsafe { std::mem::transmute::<*mut c_void, _>(found) }
        }};
    }
    Some(Api {
        image: function!(cm, c"CMSampleBufferGetImageBuffer"),
        lock: function!(cv, c"CVPixelBufferLockBaseAddress"),
        unlock: function!(cv, c"CVPixelBufferUnlockBaseAddress"),
        base: function!(cv, c"CVPixelBufferGetBaseAddress"),
        row: function!(cv, c"CVPixelBufferGetBytesPerRow"),
        width: function!(cv, c"CVPixelBufferGetWidth"),
        height: function!(cv, c"CVPixelBufferGetHeight"),
        format: function!(cv, c"CVPixelBufferGetPixelFormatType"),
    })
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(load).as_ref()
}

/// A `CFString` is an `NSString`.
fn object(string: &CFString) -> *const AnyObject {
    ptr::from_ref(string).cast()
}

fn text(string: Option<Retained<AnyObject>>) -> String {
    // SAFETY: an `NSString` is a `CFString`, and lives as long as this.
    string.map(|s| unsafe { &*Retained::as_ptr(&s).cast::<CFString>() }.to_string()).unwrap_or_default()
}

/// `AVMediaTypeVideo` and `AVMediaTypeAudio`.
fn media(kind: Kind) -> &'static str {
    match kind {
        Kind::Camera | Kind::Screen => "vide",
        Kind::Microphone => "soun",
    }
}

/// Whether this program says in its `Info.plist` what it wants this for. Without that the system does
/// not ask: it ends the program.
fn is_explained(kind: Kind) -> bool {
    let key = CFString::from_str(match kind {
        Kind::Camera | Kind::Screen => "NSCameraUsageDescription",
        Kind::Microphone => "NSMicrophoneUsageDescription",
    });
    let Some(class) = AnyClass::get(c"NSBundle") else { return false };
    // SAFETY: a getter of the class, and one that takes a string and returns an object or nothing.
    unsafe {
        let bundle: Option<Retained<AnyObject>> = msg_send![class, mainBundle];
        let Some(bundle) = bundle else { return false };
        let value: Option<Retained<AnyObject>> = msg_send![&*bundle, objectForInfoDictionaryKey: object(&key)];
        value.is_some()
    }
}

/// Whether the system lets this program have such a device. The first time the user is asked, for which
/// this waits.
pub(super) fn may(kind: Kind) -> Result<(), Fault> {
    api().ok_or(Fault::Missing)?;
    autoreleasepool(|_| {
        let class = AnyClass::get(c"AVCaptureDevice").ok_or(Fault::Missing)?;
        let media = CFString::from_str(media(kind));
        // SAFETY: a method of the class that takes a string and returns an `NSInteger`.
        let status: isize = unsafe { msg_send![class, authorizationStatusForMediaType: object(&media)] };
        match status {
            3 => Ok(()),
            0 if is_explained(kind) => {
                let (tell, answer) = mpsc::channel();
                let block = RcBlock::new(move |yes: Bool| {
                    let _ = tell.send(yes.as_bool());
                });
                // SAFETY: the method takes a string and a block with a `BOOL`, which it copies and calls
                // once on a thread of its own; all that the block has can go there.
                let () = unsafe { msg_send![class, requestAccessForMediaType: object(&media), completionHandler: &*block] };
                if answer.recv_timeout(PATIENCE).unwrap_or(false) { Ok(()) } else { Err(Fault::Denied) }
            }
            _ => Err(Fault::Denied),
        }
    })
}

/// The cameras, the preferred one first.
pub(super) fn devices() -> Vec<Device> {
    if api().is_none() {
        return Vec::new();
    }
    autoreleasepool(|_| {
        let Some(class) = AnyClass::get(c"AVCaptureDevice") else { return Vec::new() };
        let media = CFString::from_str(media(Kind::Camera));
        // SAFETY: methods of the class that take a string; one returns an `NSArray`, the other one
        // of what is in it, or nothing.
        let (list, first): (Option<Retained<AnyObject>>, Option<Retained<AnyObject>>) = unsafe {
            (msg_send![class, devicesWithMediaType: object(&media)], msg_send![class, defaultDeviceWithMediaType: object(&media)])
        };
        // SAFETY: getters of a device that return strings.
        let name = |d: &AnyObject| unsafe { (text(msg_send![d, uniqueID]), text(msg_send![d, localizedName])) };
        let first = first.map(|d| name(&d).0);
        let mut all = Vec::new();
        if let Some(list) = list {
            // SAFETY: the count of an array, and what is in it below that.
            let count: usize = unsafe { msg_send![&*list, count] };
            for i in 0..count.min(32) {
                // SAFETY: as above.
                let device: Option<Retained<AnyObject>> = unsafe { msg_send![&*list, objectAtIndex: i] };
                if let Some((id, label)) = device.map(|d| name(&d)) {
                    all.push(Device { kind: Kind::Camera, id, label });
                }
            }
        }
        all.sort_by_key(|d| Some(&d.id) != first.as_ref());
        all
    })
}

/// Who gets the pictures of a delegate, by its address. It is there as long as its camera.
static TELLS: Mutex<BTreeMap<usize, Tell>> = Mutex::new(BTreeMap::new());

/// `captureOutput:didOutputSampleBuffer:fromConnection:`
extern "C-unwind" fn caught(this: *mut AnyObject, _: Sel, _: *mut AnyObject, sample: *mut c_void, _: *mut AnyObject) {
    let Some(tell) = lock(&TELLS).get(&(this as usize)).cloned() else { return };
    if let Some(picture) = picture_of(sample) {
        tell.tell(Caught::Picture(Arc::new(picture)));
    }
}

/// The picture of a `CMSampleBuffer`, if there is one in it.
pub(super) fn picture_of(sample: *mut c_void) -> Option<Picture> {
    api().and_then(|api| read(api, sample))
}

/// The same.
fn read(api: &Api, sample: *mut c_void) -> Option<Picture> {
    if sample.is_null() {
        return None;
    }
    // SAFETY: the sample lives during the call of the delegate, and its image with it. 1 locks it for
    // reading.
    let image = unsafe { (api.image)(sample) };
    if image.is_null() || unsafe { (api.format)(image) } != u32::from_be_bytes(*b"BGRA") || unsafe { (api.lock)(image, 1) } != 0 {
        return None;
    }
    // SAFETY: the buffer is locked.
    let (base, row, width, height) = unsafe { ((api.base)(image), (api.row)(image), (api.width)(image), (api.height)(image)) };
    let size = u32::try_from(width).ok().zip(u32::try_from(height).ok()).filter(|&(w, h)| fits(w, h));
    let picture = size.filter(|_| !base.is_null() && row >= width * 4).and_then(|(w, h)| {
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(width * height * 4).ok()?;
        for y in 0..height {
            // SAFETY: a BGRA buffer has `height` rows of `row` bytes, of which the first
            // `width * 4` are pixels.
            let line = unsafe { std::slice::from_raw_parts(base.add(y * row), width * 4) };
            pixels.extend(line.as_chunks::<4>().0.iter().flat_map(|&[b, g, r, _]| [r, g, b, 255]));
        }
        Some(Picture { width: w, height: h, pixels })
    });
    // SAFETY: locked above with the same flag.
    unsafe { (api.unlock)(image, 1) };
    picture
}

fn delegate() -> Option<Retained<AnyObject>> {
    static CLASS: OnceLock<Option<&'static AnyClass>> = OnceLock::new();
    let class = (*CLASS.get_or_init(|| {
        let mut builder = ClassBuilder::new(c"LeaniumCameraDelegate", AnyClass::get(c"NSObject")?)?;
        // SAFETY: the types are those of the method of `AVCaptureVideoDataOutputSampleBufferDelegate`: an
        // object, a pointer, and an object.
        unsafe {
            let method: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut c_void, *mut AnyObject) = caught;
            builder.add_method(sel!(captureOutput:didOutputSampleBuffer:fromConnection:), method);
        }
        Some(builder.register())
    }))?;
    // SAFETY: a new object of this class.
    unsafe { msg_send![class, new] }
}

/// A camera that is on.
pub(super) struct Camera {
    session: Retained<AnyObject>,
    output: Retained<AnyObject>,
    delegate: Retained<AnyObject>,
    _queue: Retained<AnyObject>,
}

impl Camera {
    pub fn start(wish: &Wish, tell: Tell) -> Result<Camera, Fault> {
        api().ok_or(Fault::Missing)?;
        autoreleasepool(|_| {
            let class = |name| AnyClass::get(name).ok_or(Fault::Missing);
            let media = CFString::from_str(media(Kind::Camera));
            let devices = class(c"AVCaptureDevice")?;
            // SAFETY: methods of the class that take a string and return a device or nothing.
            let device: Option<Retained<AnyObject>> = unsafe {
                match &wish.device {
                    Some(id) => msg_send![devices, deviceWithUniqueID: object(&CFString::from_str(id))],
                    None => msg_send![devices, defaultDeviceWithMediaType: object(&media)],
                }
            };
            let device = device.ok_or(Fault::Missing)?;
            // SAFETY: takes a device and a place for an error, which may be null.
            let input: Option<Retained<AnyObject>> = unsafe {
                msg_send![class(c"AVCaptureDeviceInput")?, deviceInputWithDevice: &*device, error: ptr::null_mut::<*mut AnyObject>()]
            };
            let input = input.ok_or(Fault::Busy)?;
            // SAFETY: new objects of these classes.
            let (session, output): (Option<Retained<AnyObject>>, Option<Retained<AnyObject>>) =
                unsafe { (msg_send![class(c"AVCaptureSession")?, new], msg_send![class(c"AVCaptureVideoDataOutput")?, new]) };
            let (session, output) = session.zip(output).ok_or(Fault::Busy)?;
            // SAFETY: a queue that does one thing after another; the reference is ours.
            let queue = unsafe { Retained::from_raw(dispatch_queue_create(c"leanium.camera".as_ptr(), ptr::null())) }.ok_or(Fault::Busy)?;
            let delegate = delegate().ok_or(Fault::Busy)?;
            // The settings: the format of the pictures, by the name of its key.
            let key = CFString::from_str("PixelFormatType");
            let number = class(c"NSNumber")?;
            let dictionary = class(c"NSDictionary")?;
            // SAFETY: each method takes what is given here. An input and an output are only added after
            // the session has said that it takes them, and a preset is only set after that too: else
            // these would throw. The delegate is taken off before it goes.
            unsafe {
                let format: Retained<AnyObject> = msg_send![number, numberWithUnsignedInt: u32::from_be_bytes(*b"BGRA")];
                let settings: Retained<AnyObject> = msg_send![dictionary, dictionaryWithObject: &*format, forKey: object(&key)];
                let () = msg_send![&*output, setVideoSettings: &*settings];
                let takes: bool = msg_send![&*session, canAddInput: &*input];
                if !takes {
                    return Err(Fault::Busy);
                }
                let () = msg_send![&*session, addInput: &*input];
                let takes: bool = msg_send![&*session, canAddOutput: &*output];
                if !takes {
                    return Err(Fault::Busy);
                }
                let () = msg_send![&*session, addOutput: &*output];
                for preset in presets(wish.size) {
                    let preset = CFString::from_str(preset);
                    let takes: bool = msg_send![&*session, canSetSessionPreset: object(&preset)];
                    if takes {
                        let () = msg_send![&*session, setSessionPreset: object(&preset)];
                        break;
                    }
                }
                lock(&TELLS).insert(Retained::as_ptr(&delegate) as usize, tell);
                let () = msg_send![&*output, setSampleBufferDelegate: &*delegate, queue: &*queue];
                let camera = Camera { session, output, delegate, _queue: queue };
                let () = msg_send![&*camera.session, startRunning];
                let runs: bool = msg_send![&*camera.session, isRunning];
                if runs { Ok(camera) } else { Err(Fault::Busy) }
            }
        })
    }
}

/// The sizes that fit, the best first.
fn presets((width, height): (u32, u32)) -> [&'static str; 3] {
    const SMALL: &str = "AVCaptureSessionPreset640x480";
    const MIDDLE: &str = "AVCaptureSessionPreset1280x720";
    const LARGE: &str = "AVCaptureSessionPreset1920x1080";
    match (width, height) {
        (0..=640, 0..=480) => [SMALL, MIDDLE, "AVCaptureSessionPresetHigh"],
        (0..=1280, 0..=720) => [MIDDLE, SMALL, "AVCaptureSessionPresetHigh"],
        _ => [LARGE, MIDDLE, "AVCaptureSessionPresetHigh"],
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        autoreleasepool(|_| {
            // SAFETY: methods of what this has made; without a delegate there is no queue either.
            unsafe {
                let () = msg_send![&*self.session, stopRunning];
                let () = msg_send![&*self.output, setSampleBufferDelegate: ptr::null::<AnyObject>(), queue: ptr::null::<AnyObject>()];
            }
            lock(&TELLS).remove(&(Retained::as_ptr(&self.delegate) as usize));
        });
    }
}
