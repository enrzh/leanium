//! H.264, HEVC, VP9 and AV1 pictures through VideoToolbox. As in
//! [`audio`](crate::audio), the frameworks are opened when they are first asked
//! for, not linked. Elsewhere nothing can be opened.
//!
//! H.264 is decoded on every Mac. The others are only decoded by hardware,
//! which not every one has: [`decodes`] tells, and may be asked in any process,
//! also behind the fence of a page (tried on macOS 27.2, M6: 11 ms and 2 MB the
//! first time). That hardware takes no picture with a side below 64 pixels.
//!
//! A [`Decoder`] takes the samples of a track one by one, in the order of the
//! file, and gives each its [`Picture`]. Neither is `Send`.

#[cfg(target_os = "macos")]
pub use mac::{Decoder, Picture};
#[cfg(not(target_os = "macos"))]
pub use none::{Decoder, Picture};

#[cfg(any(test, target_os = "macos"))]
#[path = "avc_sets.rs"]
mod avc_sets;

pub use crate::coding::{Codec, Coding};

/// HEVC profiles and tiers accepted both in MP4 and in a codecs parameter.
/// Main 10 is limited to Apple silicon. Hardware support is checked separately.
pub fn hevc_profile(profile: u8, high: bool, level: u8) -> bool {
    (profile == 1 || profile == 2 && cfg!(target_arch = "aarch64"))
        && (matches!(level, 120 | 123 | 150 | 153 | 156)
            || !high && matches!(level, 30 | 60 | 63 | 90 | 93))
}

/// Bounded HEVCDecoderConfigurationRecord with VPS, SPS and PPS in the description.
pub fn hevc_record(record: &[u8]) -> bool {
    let Some(h) = record.first_chunk::<23>() else {
        return false;
    };
    let profile = h[1] & 31;
    if record.len() > 65536
        || h[0] != 1
        || h[1] & 0xc0 != 0
        || !hevc_profile(profile, h[1] & 32 != 0, h[12])
        || h[16] & 3 != 1
        || profile == 1 && (h[17] & 7 != 0 || h[18] & 7 != 0)
        || h[17] & 7 > 2
        || h[18] & 7 > 2
        || h[21] & 3 == 2
    {
        return false;
    }
    let mut rest = &record[23..];
    let mut found = 0;
    for _ in 0..h[22] {
        let Some(&[kind, a, b]) = rest.first_chunk::<3>() else {
            return false;
        };
        rest = &rest[3..];
        for _ in 0..u16::from_be_bytes([a, b]) {
            let Some(&[hi, lo, nal, ..]) = rest.first_chunk::<4>() else {
                return false;
            };
            let size = usize::from(u16::from_be_bytes([hi, lo]));
            if size < 2 || (nal >> 1) & 63 != kind & 63 {
                return false;
            }
            let Some(next) = rest.get(size + 2..) else {
                return false;
            };
            rest = next;
            if matches!(kind & 63, 32..=34) {
                found |= 1 << (kind & 3);
            }
        }
    }
    rest.is_empty() && found == 7
}

#[test]
fn hevc_requires_complete_parameter_arrays() {
    let mut record = vec![0; 23];
    record[0] = 1;
    record[1] = 1;
    record[12] = 93;
    record[16] = 1;
    record[22] = 3;
    for kind in 32..=34 {
        record.extend([kind, 0, 1, 0, 2, kind << 1, 1]);
    }
    assert!(hevc_record(&record));
    for n in 0..record.len() {
        assert!(!hevc_record(&record[..n]));
    }
    record[1] = 4;
    assert!(!hevc_record(&record));
}

/// Whether this machine has hardware for films of this kind.
pub fn decodes(codec: Codec) -> bool {
    #[cfg(target_os = "macos")]
    return mac::decodes(codec);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = codec;
        false
    }
}

/// The longest side and the area of the pictures that are given out, and of
/// those that are decoded.
const MAX_SIDE: u32 = 8192;
pub(crate) const MAX_AREA: u64 = 4096 * 2304;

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
        pub fn open(_coding: &super::Coding, width: u32, height: u32) -> Option<Decoder> {
            let _ = super::fits(width, height);
            None
        }
        /// Whether nothing more will come.
        pub fn is_stuck(&self) -> bool {
            match self.0 {}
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

    use super::{Codec, Coding};
    use crate::coding::{self, Format, Matrix, Told};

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
        describe: unsafe extern "C" fn(Ref, u32, i32, i32, Ref, *mut Ref) -> Status,
        data: unsafe extern "C" fn(Ref, *const u8, isize) -> Ref,
        string: unsafe extern "C" fn(Ref, *const c_char, u32) -> Ref,
        register: unsafe extern "C" fn(u32),
        has_hardware: unsafe extern "C" fn(u32) -> u8,
        atoms_key: usize,
        matrix_key: usize,
        /// By [`Matrix`].
        matrices: [usize; 3],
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
            describe: function!(cm, "CMVideoFormatDescriptionCreate"),
            data: function!(cf, "CFDataCreate"),
            string: function!(cf, "CFStringCreateWithCString"),
            register: function!(vt, "VTRegisterSupplementalVideoDecoderIfAvailable"),
            has_hardware: function!(vt, "VTIsHardwareDecodeSupported"),
            atoms_key: constant!(
                cm,
                "kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms"
            ),
            matrix_key: constant!(cm, "kCMFormatDescriptionExtension_YCbCrMatrix"),
            matrices: [
                constant!(cv, "kCVImageBufferYCbCrMatrix_ITU_R_601_4"),
                constant!(cv, "kCVImageBufferYCbCrMatrix_ITU_R_709_2"),
                constant!(cv, "kCVImageBufferYCbCrMatrix_ITU_R_2020"),
            ],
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
            // Not `then_some`: that would release nothing, which ends the process.
            (!object.is_null()).then(|| Owned { api, object })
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

    fn code(codec: Codec) -> u32 {
        u32::from_be_bytes(match codec {
            Codec::Hevc => *b"hvc1",
            Codec::Vp9 => *b"vp09",
            Codec::Av1 => *b"av01",
        })
    }

    pub(super) fn decodes(codec: Codec) -> bool {
        static KNOWN: [OnceLock<bool>; 3] = [const { OnceLock::new() }; 3];
        *KNOWN[codec as usize].get_or_init(|| {
            api().is_some_and(|api| {
                // SAFETY: both only take a number. The first has the decoder
                // for VP9 found at all, in this process.
                unsafe {
                    (api.register)(code(codec));
                    (api.has_hardware)(code(codec)) != 0
                }
            })
        })
    }

    /// A dictionary of the system.
    fn dictionary(api: &'static Api, keys: &[Ref], values: &[Ref]) -> Option<Owned> {
        let count = keys.len().min(values.len()) as isize;
        // SAFETY: both have `count` objects, which are alive and which the
        // dictionary keeps; the callbacks are those of the system for them.
        Owned::new(api, unsafe {
            (api.dictionary)(
                null(),
                keys.as_ptr(),
                values.as_ptr(),
                count,
                api.key_callbacks as Ref,
                api.value_callbacks as Ref,
            )
        })
    }

    /// The description of H.264 with these parameter sets.
    fn describe_avc(
        api: &'static Api,
        sps: &[Vec<u8>],
        pps: &[Vec<u8>],
        length: u8,
    ) -> Option<Owned> {
        if sps.is_empty() || pps.is_empty() || !matches!(length, 1 | 2 | 4) {
            return None;
        }
        let sets: Vec<&[u8]> = sps.iter().chain(pps).map(Vec::as_slice).take(32).collect();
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
        (status == 0).then_some(description)
    }

    /// The description by a sample description extension atom.
    fn describe(api: &'static Api, codec: Codec, format: &Format) -> Option<Owned> {
        if !super::fits(format.width, format.height) {
            return None;
        }
        let name = match codec {
            Codec::Hevc => c"hvcC",
            Codec::Vp9 => c"vpcC",
            Codec::Av1 => c"av1C",
        };
        // SAFETY: a C string in UTF-8, whose number is the last one.
        let name = Owned::new(api, unsafe {
            (api.string)(null(), name.as_ptr(), 0x0800_0100)
        })?;
        // SAFETY: the bytes are copied.
        let record = Owned::new(api, unsafe {
            (api.data)(null(), format.record.as_ptr(), format.record.len() as isize)
        })?;
        let atoms = dictionary(api, &[name.object], &[record.object])?;
        let matrix = format
            .matrix
            .map(|m: Matrix| api.matrices[m as usize] as Ref);
        let keys = [api.atoms_key as Ref, api.matrix_key as Ref];
        let values = [atoms.object, matrix.unwrap_or(null())];
        let known = 1 + usize::from(matrix.is_some());
        let more = dictionary(api, &keys[..known], &values[..known])?;
        let mut description = null();
        // SAFETY: the dictionary is alive; the result is a new reference.
        let status = unsafe {
            (api.describe)(
                null(),
                code(codec),
                format.width as i32,
                format.height as i32,
                more.object,
                &mut description,
            )
        };
        let description = Owned::new(api, description)?;
        (status == 0).then_some(description)
    }

    /// A decompression session of pictures of one format.
    struct Session {
        api: &'static Api,
        session: Owned,
        description: Owned,
    }

    /// Decodes the pictures of one track.
    pub struct Decoder {
        api: &'static Api,
        avc: Option<super::avc_sets::Sets>,
        codec: Option<Codec>,
        size: (u32, u32),
        session: Option<Session>,
        format: Option<Format>,
        stuck: bool,
    }

    impl Decoder {
        /// For a track that is coded like this. The pictures are given out at
        /// `width` by `height`, whatever size they have in the file.
        pub fn open(coding: &Coding, width: u32, height: u32) -> Option<Decoder> {
            if !super::fits(width, height) {
                return None;
            }
            let api = api()?;
            let mut this = Decoder {
                api,
                codec: None,
                avc: None,
                size: (width, height),
                session: None,
                format: None,
                stuck: false,
            };
            match coding {
                Coding::Avc { length, sps, pps } => {
                    if !matches!(length, 1 | 2 | 4) {
                        return None;
                    }
                    if !sps.is_empty() && !pps.is_empty() {
                        let description = describe_avc(api, sps, pps, *length)?;
                        this.session = Some(Session::open(api, description, this.size)?);
                    }
                    this.avc = Some(super::avc_sets::Sets {
                        length: *length,
                        sps: sps.clone(),
                        pps: pps.clone(),
                    });
                }
                Coding::Hevc(record) => {
                    if !decodes(Codec::Hevc) || !super::hevc_record(record) {
                        return None;
                    }
                    this.codec = Some(Codec::Hevc);
                    this.follow(Told::New(Format {
                        width,
                        height,
                        record: record.clone(),
                        matrix: None,
                    }));
                }
                Coding::Vp8 => return None,
                Coding::Vp9 => this.codec = Some(Codec::Vp9),
                Coding::Av1(record) => {
                    this.codec = Some(Codec::Av1);
                    if !decodes(Codec::Av1) {
                        return None;
                    }
                    this.follow(coding::av1(record.get(4..).unwrap_or_default()));
                }
            }
            let known = this.codec.is_none_or(decodes);
            (known && !this.stuck).then_some(this)
        }

        /// Whether nothing more will come: the system does not take pictures of
        /// this kind or size.
        pub fn is_stuck(&self) -> bool {
            self.stuck
        }

        /// Begins anew if the format is another one.
        fn follow(&mut self, told: Told) {
            let format = match told {
                Told::Nothing => return,
                Told::New(format) => Some(format),
                Told::Unfit => None,
            };
            if format.is_some() && format == self.format {
                return;
            }
            // The old one goes first: the hardware is not for many.
            self.session = None;
            self.session = self.codec.zip(format.as_ref()).and_then(|(codec, format)| {
                Session::open(self.api, describe(self.api, codec, format)?, self.size)
            });
            self.format = format;
            self.stuck = self.session.is_none();
        }

        /// The picture of one sample, `None` if it is damaged.
        pub fn decode(&mut self, sample: &[u8]) -> Option<Picture> {
            match self.codec {
                None => {
                    let sets = self.avc.as_mut()?;
                    if sets.update(sample)? {
                        self.session = None;
                        if sets.sps.is_empty() || sets.pps.is_empty() {
                            return None;
                        }
                        self.session = describe_avc(self.api, &sets.sps, &sets.pps, sets.length)
                            .and_then(|d| Session::open(self.api, d, self.size));
                        self.stuck = self.session.is_none();
                    }
                }
                Some(Codec::Hevc) => {}
                Some(Codec::Vp9) => self.follow(coding::vp9(sample)),
                Some(Codec::Av1) => self.follow(coding::av1(sample)),
            }
            self.session.as_mut()?.decode(sample)
        }
    }

    impl Session {
        fn open(
            api: &'static Api,
            description: Owned,
            (width, height): (u32, u32),
        ) -> Option<Session> {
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
            let wanted = dictionary(api, &keys, &values)?;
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
            (status == 0).then_some(Session {
                api,
                session,
                description,
            })
        }

        /// The picture of one sample, `None` if it is damaged.
        fn decode(&mut self, sample: &[u8]) -> Option<Picture> {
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

    impl Drop for Session {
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

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// The hardware has a least size. What it refuses is told, and ends nothing.
    #[test]
    fn a_film_that_is_too_small_is_stuck() {
        if !decodes(Codec::Vp9) {
            return;
        }
        let mut film = Decoder::open(&Coding::Vp9, 64, 64).expect("opens");
        assert!(!film.is_stuck());
        assert!(film.decode(&[0x86]).is_none() && !film.is_stuck());
        // The beginning of a key picture of 16 by 16.
        assert!(film
            .decode(&[0x82, 0x49, 0x83, 0x42, 0x00, 0x00, 0xf0, 0x00, 0xf0, 0x00])
            .is_none());
        assert!(film.is_stuck());
    }
}
