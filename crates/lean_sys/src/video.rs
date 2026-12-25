//! H.264 pictures through VideoToolbox. As in [`audio`](crate::audio), the
//! frameworks are opened when they are first asked for, not linked. Elsewhere
//! nothing can be opened.
//!
//! A [`Decoder`] takes the samples of a track one by one, in the order of the
//! file, and gives each its [`Picture`]. Neither is `Send`.

#[cfg(target_os = "macos")]
pub use mac::{Decoder, Picture};
#[cfg(not(target_os = "macos"))]
pub use none::{Decoder, Picture};

/// The longest side and the area of the pictures that are given out, and of
/// those that are decoded.
const MAX_SIDE: u32 = 8192;
const MAX_AREA: u64 = 4096 * 2304;

/// Whether pictures of this size are given out.
pub fn fits(width: u32, height: u32) -> bool {
    (1..=MAX_SIDE).contains(&width)
        && (1..=MAX_SIDE).contains(&height)
        && u64::from(width) * u64::from(height) <= MAX_AREA
}

/// Loads the frameworks, for a process that is about to be fenced in.
#[cfg(target_os = "macos")]
pub(crate) fn load() -> bool {
    mac::loaded()
}

#[cfg(not(target_os = "macos"))]
mod none {
    /// No decoder on this system.
    pub struct Decoder(std::convert::Infallible);

    impl Decoder {
        /// Always `None`.
        pub fn open(
            _sps: &[&[u8]],
            _pps: &[&[u8]],
            _length: u8,
            width: u32,
            height: u32,
        ) -> Option<Decoder> {
            let _ = super::fits(width, height);
            None
        }
        /// The picture of one sample.
        pub fn decode(&mut self, _sample: &[u8]) -> Option<Picture> {
            match self.0 {}
        }
    }

    /// No pictures on this system.
    pub struct Picture(std::convert::Infallible);

    impl Picture {
        /// Width, height and opaque RGBA rows from the top.
        pub fn rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
            match self.0 {}
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{c_char, c_void, CStr};
    use std::ptr::{null, null_mut};
    use std::sync::OnceLock;

    type Ref = *const c_void;
    type Status = i32;

    /// `CMTime`
    #[allow(dead_code)] // Written by the system.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Time {
        value: i64,
        scale: i32,
        flags: u32,
        epoch: i64,
    }

    /// `VTDecompressionOutputCallbackRecord`
    #[allow(dead_code)] // Read by the system.
    #[repr(C)]
    struct Callback {
        call: unsafe extern "C" fn(*mut c_void, *mut c_void, Status, u32, Ref, Time, Time),
        data: *mut c_void,
    }

    /// The functions and constants of the frameworks.
    struct Api {
        release: unsafe extern "C" fn(Ref),
        retain: unsafe extern "C" fn(Ref) -> Ref,
        number: unsafe extern "C" fn(Ref, isize, *const c_void) -> Ref,
        dictionary: unsafe extern "C" fn(Ref, *const Ref, *const Ref, isize, Ref, Ref) -> Ref,
        key_callbacks: usize,
        value_callbacks: usize,
        format_key: usize,
        width_key: usize,
        height_key: usize,
        description: unsafe extern "C" fn(
            Ref,
            usize,
            *const *const u8,
            *const usize,
            i32,
            *mut Ref,
        ) -> Status,
        block: unsafe extern "C" fn(
            Ref,
            *mut c_void,
            usize,
            Ref,
            Ref,
            usize,
            usize,
            u32,
            *mut Ref,
        ) -> Status,
        fill: unsafe extern "C" fn(*const c_void, Ref, usize, usize) -> Status,
        sample: unsafe extern "C" fn(
            Ref,
            Ref,
            Ref,
            isize,
            isize,
            *const c_void,
            isize,
            *const usize,
            *mut Ref,
        ) -> Status,
        create: unsafe extern "C" fn(Ref, Ref, Ref, Ref, *const Callback, *mut Ref) -> Status,
        decode: unsafe extern "C" fn(Ref, Ref, u32, *mut c_void, *mut u32) -> Status,
        invalidate: unsafe extern "C" fn(Ref),
        lock: unsafe extern "C" fn(Ref, u64) -> i32,
        unlock: unsafe extern "C" fn(Ref, u64) -> i32,
        base: unsafe extern "C" fn(Ref) -> *const u8,
        row: unsafe extern "C" fn(Ref) -> usize,
        width: unsafe extern "C" fn(Ref) -> usize,
        height: unsafe extern "C" fn(Ref) -> usize,
    }

    fn api() -> Option<&'static Api> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(load).as_ref()
    }

    pub(super) fn loaded() -> bool {
        api().is_some()
    }

    fn open_framework(path: &CStr) -> Option<*mut c_void> {
        // SAFETY: the path is a C string of a framework of the system, which
        // is never closed.
        let library = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        (!library.is_null()).then_some(library)
    }

    fn load() -> Option<Api> {
        let cf =
            open_framework(c"/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")?;
        let cm = open_framework(c"/System/Library/Frameworks/CoreMedia.framework/CoreMedia")?;
        let cv = open_framework(c"/System/Library/Frameworks/CoreVideo.framework/CoreVideo")?;
        let vt = open_framework(c"/System/Library/Frameworks/VideoToolbox.framework/VideoToolbox")?;
        macro_rules! address {
            ($library:expr, $name:literal) => {{
                let name: *const c_char = concat!($name, "\0").as_ptr().cast();
                // SAFETY: the library is open and `name` ends with a zero.
                let found = unsafe { libc::dlsym($library, name) };
                if found.is_null() {
                    return None;
                }
                found
            }};
        }
        macro_rules! function {
            ($library:expr, $name:literal) => {{
                let found = address!($library, $name);
                // SAFETY: the field it goes to has the signature that the
                // headers of the system give the function of this name.
                unsafe { std::mem::transmute::<*mut c_void, _>(found) }
            }};
        }
        macro_rules! constant {
            ($library:expr, $name:literal) => {{
                let found = address!($library, $name);
                // SAFETY: the symbol is a variable that holds an object.
                unsafe { *found.cast::<usize>() }
            }};
        }
        Some(Api {
            release: function!(cf, "CFRelease"),
            retain: function!(cf, "CFRetain"),
            number: function!(cf, "CFNumberCreate"),
            dictionary: function!(cf, "CFDictionaryCreate"),
            key_callbacks: address!(cf, "kCFTypeDictionaryKeyCallBacks") as usize,
            value_callbacks: address!(cf, "kCFTypeDictionaryValueCallBacks") as usize,
            format_key: constant!(cv, "kCVPixelBufferPixelFormatTypeKey"),
            width_key: constant!(cv, "kCVPixelBufferWidthKey"),
            height_key: constant!(cv, "kCVPixelBufferHeightKey"),
            description: function!(cm, "CMVideoFormatDescriptionCreateFromH264ParameterSets"),
            block: function!(cm, "CMBlockBufferCreateWithMemoryBlock"),
            fill: function!(cm, "CMBlockBufferReplaceDataBytes"),
            sample: function!(cm, "CMSampleBufferCreateReady"),
            create: function!(vt, "VTDecompressionSessionCreate"),
            decode: function!(vt, "VTDecompressionSessionDecodeFrame"),
            invalidate: function!(vt, "VTDecompressionSessionInvalidate"),
            lock: function!(cv, "CVPixelBufferLockBaseAddress"),
            unlock: function!(cv, "CVPixelBufferUnlockBaseAddress"),
            base: function!(cv, "CVPixelBufferGetBaseAddress"),
            row: function!(cv, "CVPixelBufferGetBytesPerRow"),
            width: function!(cv, "CVPixelBufferGetWidth"),
            height: function!(cv, "CVPixelBufferGetHeight"),
        })
    }

    /// One reference to an object.
    struct Owned {
        api: &'static Api,
        object: Ref,
    }

    impl Owned {
        /// `object` is null or a reference that the caller has to release.
        fn new(api: &'static Api, object: Ref) -> Option<Owned> {
            (!object.is_null()).then_some(Owned { api, object })
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: the one reference that this holds.
            unsafe { (self.api.release)(self.object) };
        }
    }

    /// Takes the picture of a sample into the `Ref` that came with it.
    unsafe extern "C" fn output(
        _data: *mut c_void,
        into: *mut c_void,
        status: Status,
        _flags: u32,
        image: Ref,
        _at: Time,
        _long: Time,
    ) {
        if status != 0 || image.is_null() || into.is_null() {
            return;
        }
        let Some(api) = api() else { return };
        // SAFETY: `into` is the `Ref` of `decode`, which waits for this call;
        // the image is kept with a reference of its own.
        unsafe {
            let into = into.cast::<Ref>();
            if (*into).is_null() {
                *into = (api.retain)(image);
            }
        }
    }

    /// A decompression session of one track.
    pub struct Decoder {
        api: &'static Api,
        session: Owned,
        description: Owned,
    }

    impl Decoder {
        /// For a track with these parameter sets, whose samples have NAL units
        /// with a length of `length` bytes in front. The pictures are given out
        /// at `width` by `height`.
        pub fn open(
            sps: &[&[u8]],
            pps: &[&[u8]],
            length: u8,
            width: u32,
            height: u32,
        ) -> Option<Decoder> {
            if !super::fits(width, height)
                || sps.is_empty()
                || pps.is_empty()
                || !matches!(length, 1 | 2 | 4)
            {
                return None;
            }
            let api = api()?;
            let sets: Vec<&[u8]> = sps.iter().chain(pps).copied().take(32).collect();
            let pointers: Vec<*const u8> = sets.iter().map(|s| s.as_ptr()).collect();
            let sizes: Vec<usize> = sets.iter().map(|s| s.len()).collect();
            let mut description = null();
            // SAFETY: both arrays have as many entries as told, each pointer
            // with its size; the result is a new reference.
            let status = unsafe {
                (api.description)(
                    null(),
                    sets.len(),
                    pointers.as_ptr(),
                    sizes.as_ptr(),
                    length.into(),
                    &mut description,
                )
            };
            let description = Owned::new(api, description)?;
            if status != 0 {
                return None;
            }
            let number = |value: i32| {
                // SAFETY: 3 is `kCFNumberSInt32Type`, the type of `value`.
                Owned::new(api, unsafe {
                    (api.number)(null(), 3, (&value as *const i32).cast())
                })
            };
            let format = number(i32::from_be_bytes(*b"BGRA"))?;
            let (w, h) = (number(width as i32)?, number(height as i32)?);
            let keys = [
                api.format_key as Ref,
                api.width_key as Ref,
                api.height_key as Ref,
            ];
            let values = [format.object, w.object, h.object];
            // SAFETY: three keys and three objects; the callbacks are those of
            // the system for them.
            let wanted = Owned::new(api, unsafe {
                (api.dictionary)(
                    null(),
                    keys.as_ptr(),
                    values.as_ptr(),
                    3,
                    api.key_callbacks as Ref,
                    api.value_callbacks as Ref,
                )
            })?;
            let callback = Callback {
                call: output,
                data: null_mut(),
            };
            let mut session = null();
            // SAFETY: all objects are alive; the record is copied.
            let status = unsafe {
                (api.create)(
                    null(),
                    description.object,
                    null(),
                    wanted.object,
                    &callback,
                    &mut session,
                )
            };
            let session = Owned::new(api, session)?;
            (status == 0).then_some(Decoder {
                api,
                session,
                description,
            })
        }

        /// The picture of one sample, `None` if it is damaged.
        pub fn decode(&mut self, sample: &[u8]) -> Option<Picture> {
            let api = self.api;
            let len = sample.len();
            if len == 0 {
                return None;
            }
            let mut block = null();
            // SAFETY: the block allocates `len` bytes itself (flag 1: now).
            let status = unsafe {
                (api.block)(
                    null(),
                    null_mut(),
                    len,
                    null(),
                    null(),
                    0,
                    len,
                    1,
                    &mut block,
                )
            };
            let block = Owned::new(api, block)?;
            // SAFETY: the block has room for the `len` bytes of `sample`.
            if status != 0
                || unsafe { (api.fill)(sample.as_ptr().cast(), block.object, 0, len) } != 0
            {
                return None;
            }
            let mut buffer = null();
            // SAFETY: one sample of `len` bytes without timing.
            let status = unsafe {
                (api.sample)(
                    null(),
                    block.object,
                    self.description.object,
                    1,
                    0,
                    null(),
                    1,
                    &len,
                    &mut buffer,
                )
            };
            let buffer = Owned::new(api, buffer)?;
            if status != 0 {
                return None;
            }
            let mut image: Ref = null();
            // SAFETY: without flags the call is synchronous, so `output` writes
            // to `image` before it returns.
            let status = unsafe {
                (api.decode)(
                    self.session.object,
                    buffer.object,
                    0,
                    (&mut image as *mut Ref).cast(),
                    null_mut(),
                )
            };
            let image = Owned::new(api, image)?;
            (status == 0).then_some(Picture(image))
        }
    }

    impl Drop for Decoder {
        fn drop(&mut self) {
            // SAFETY: the session is open; it is released after this.
            unsafe { (self.api.invalidate)(self.session.object) };
        }
    }

    /// A decoded frame, BGRA in memory of the system.
    pub struct Picture(Owned);

    impl Picture {
        /// Width, height and opaque RGBA rows from the top.
        pub fn rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
            let (api, image) = (self.0.api, self.0.object);
            // SAFETY: `image` is a pixel buffer; 1 locks it for reading.
            if unsafe { (api.lock)(image, 1) } != 0 {
                return None;
            }
            // SAFETY: the buffer is locked.
            let (base, row, width, height) = unsafe {
                (
                    (api.base)(image),
                    (api.row)(image),
                    (api.width)(image),
                    (api.height)(image),
                )
            };
            let fit = u32::try_from(width)
                .ok()
                .zip(u32::try_from(height).ok())
                .filter(|&(w, h)| super::fits(w, h));
            let out = fit
                .filter(|_| !base.is_null() && row >= width * 4)
                .and_then(|(w, h)| {
                    let mut out = Vec::new();
                    out.try_reserve_exact(width * height * 4).ok()?;
                    for y in 0..height {
                        // SAFETY: a BGRA buffer has `height` rows of `row` bytes,
                        // of which the first `width * 4` are pixels.
                        let line =
                            unsafe { std::slice::from_raw_parts(base.add(y * row), width * 4) };
                        out.extend(
                            line.as_chunks::<4>()
                                .0
                                .iter()
                                .flat_map(|&[b, g, r, _]| [r, g, b, 255]),
                        );
                    }
                    Some((w, h, out))
                });
            // SAFETY: locked above with the same flag.
            unsafe { (api.unlock)(image, 1) };
            out
        }
    }
}
