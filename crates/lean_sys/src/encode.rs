//! H.264 for calls, made by the system: through VideoToolbox on macOS, by the hardware where there is
//! some. Pictures go in one by one, and come out, soon after, on a thread of the system, as NAL units with start codes. No
//! picture waits for a later one. Only our own pictures are given to it, of a camera or the screen.

/// A picture in H.264.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Coded {
    /// The time that the picture came with.
    pub time: u64,
    /// It needs no other picture; its parameter sets are in front.
    pub is_key: bool,
    /// NAL units, each behind `00 00 00 01`.
    pub bytes: Vec<u8>,
}

/// Who gets the pictures, called on a thread of the system.
pub type Out = Box<dyn Fn(Coded) + Send + Sync>;

/// Sides that are taken: even, and neither too small for the hardware nor too large.
pub fn is_side(length: u32) -> bool {
    (32..=4096).contains(&length) && length.is_multiple_of(2)
}

#[cfg(target_os = "macos")]
pub use mac::Encoder;
#[cfg(not(target_os = "macos"))]
pub use none::Encoder;

#[cfg(not(target_os = "macos"))]
mod none {
    /// No encoder on this system.
    pub struct Encoder(std::convert::Infallible);

    impl Encoder {
        /// Always `None`.
        pub fn open(_width: u32, _height: u32, _bits: u32, _out: super::Out) -> Option<Encoder> {
            None
        }
        /// Bits in a second.
        pub fn set_rate(&mut self, _bits: u32) {}
        /// No frames on this platform.
        pub fn complete(&mut self) -> bool {
            match self.0 {}
        }
        /// The next picture.
        pub fn encode(&mut self, _rgba: &[u8], _time: u64, _key: bool) -> bool {
            match self.0 {}
        }
    }
}

/// Puts start codes in place of lengths of four bytes. `None` for what is no list of NAL units.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn with_starts(mut units: &[u8], out: &mut Vec<u8>) -> Option<bool> {
    let mut is_key = false;
    while let Some((length, rest)) = units.split_first_chunk::<4>() {
        let (unit, rest) = rest.split_at_checked(u32::from_be_bytes(*length) as usize)?;
        is_key |= unit.first().is_some_and(|b| b & 31 == 5);
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(unit);
        units = rest;
    }
    units.is_empty().then_some(is_key)
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{c_char, c_void, CStr};
    use std::ptr::{null, null_mut};
    use std::sync::OnceLock;

    use super::{is_side, with_starts, Coded, Out};

    type Ref = *const c_void;
    type Status = i32;

    /// `CMTime`
    #[allow(dead_code)] // Read by the system.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Time {
        value: i64,
        scale: i32,
        flags: u32,
        epoch: i64,
    }

    type Output = unsafe extern "C" fn(*mut c_void, *mut c_void, Status, u32, Ref);

    /// The functions and constants of the frameworks.
    struct Api {
        release: unsafe extern "C" fn(Ref),
        number: unsafe extern "C" fn(Ref, isize, *const c_void) -> Ref,
        dictionary: unsafe extern "C" fn(Ref, *const Ref, *const Ref, isize, Ref, Ref) -> Ref,
        key_callbacks: usize,
        value_callbacks: usize,
        yes: usize,
        no: usize,
        format_key: usize,
        create: unsafe extern "C" fn(Ref, i32, i32, u32, Ref, Ref, Ref, Output, *mut c_void, *mut Ref) -> Status,
        set: unsafe extern "C" fn(Ref, Ref, Ref) -> Status,
        prepare: unsafe extern "C" fn(Ref) -> Status,
        pool: unsafe extern "C" fn(Ref) -> Ref,
        encode: unsafe extern "C" fn(Ref, Ref, Time, Time, Ref, *mut c_void, *mut u32) -> Status,
        complete: unsafe extern "C" fn(Ref, Time) -> Status,
        invalidate: unsafe extern "C" fn(Ref),
        real_time: usize,
        profile: usize,
        baseline: usize,
        rate: usize,
        reorder: usize,
        interval: usize,
        frames: usize,
        force: usize,
        buffer: unsafe extern "C" fn(Ref, Ref, *mut Ref) -> i32,
        lock: unsafe extern "C" fn(Ref, u64) -> i32,
        unlock: unsafe extern "C" fn(Ref, u64) -> i32,
        base: unsafe extern "C" fn(Ref) -> *mut u8,
        row: unsafe extern "C" fn(Ref) -> usize,
        height: unsafe extern "C" fn(Ref) -> usize,
        data: unsafe extern "C" fn(Ref) -> Ref,
        length: unsafe extern "C" fn(Ref) -> usize,
        copy: unsafe extern "C" fn(Ref, usize, usize, *mut c_void) -> Status,
        description: unsafe extern "C" fn(Ref) -> Ref,
        sets: unsafe extern "C" fn(Ref, usize, *mut *const u8, *mut usize, *mut usize, *mut i32) -> Status,
    }

    fn api() -> Option<&'static Api> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(load).as_ref()
    }

    fn open_framework(path: &CStr) -> Option<*mut c_void> {
        // SAFETY: the path is a C string of a framework of the system, which is never closed.
        let library = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        (!library.is_null()).then_some(library)
    }

    fn load() -> Option<Api> {
        let cf = open_framework(c"/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")?;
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
                // SAFETY: the field it goes to has the signature that the headers of the system give the
                // function of this name.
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
            number: function!(cf, "CFNumberCreate"),
            dictionary: function!(cf, "CFDictionaryCreate"),
            key_callbacks: address!(cf, "kCFTypeDictionaryKeyCallBacks") as usize,
            value_callbacks: address!(cf, "kCFTypeDictionaryValueCallBacks") as usize,
            yes: constant!(cf, "kCFBooleanTrue"),
            no: constant!(cf, "kCFBooleanFalse"),
            format_key: constant!(cv, "kCVPixelBufferPixelFormatTypeKey"),
            create: function!(vt, "VTCompressionSessionCreate"),
            set: function!(vt, "VTSessionSetProperty"),
            prepare: function!(vt, "VTCompressionSessionPrepareToEncodeFrames"),
            pool: function!(vt, "VTCompressionSessionGetPixelBufferPool"),
            encode: function!(vt, "VTCompressionSessionEncodeFrame"),
            complete: function!(vt, "VTCompressionSessionCompleteFrames"),
            invalidate: function!(vt, "VTCompressionSessionInvalidate"),
            real_time: constant!(vt, "kVTCompressionPropertyKey_RealTime"),
            profile: constant!(vt, "kVTCompressionPropertyKey_ProfileLevel"),
            baseline: constant!(vt, "kVTProfileLevel_H264_Baseline_AutoLevel"),
            rate: constant!(vt, "kVTCompressionPropertyKey_AverageBitRate"),
            reorder: constant!(vt, "kVTCompressionPropertyKey_AllowFrameReordering"),
            interval: constant!(vt, "kVTCompressionPropertyKey_MaxKeyFrameInterval"),
            frames: constant!(vt, "kVTCompressionPropertyKey_ExpectedFrameRate"),
            force: constant!(vt, "kVTEncodeFrameOptionKey_ForceKeyFrame"),
            buffer: function!(cv, "CVPixelBufferPoolCreatePixelBuffer"),
            lock: function!(cv, "CVPixelBufferLockBaseAddress"),
            unlock: function!(cv, "CVPixelBufferUnlockBaseAddress"),
            base: function!(cv, "CVPixelBufferGetBaseAddress"),
            row: function!(cv, "CVPixelBufferGetBytesPerRow"),
            height: function!(cv, "CVPixelBufferGetHeight"),
            data: function!(cm, "CMSampleBufferGetDataBuffer"),
            length: function!(cm, "CMBlockBufferGetDataLength"),
            copy: function!(cm, "CMBlockBufferCopyDataBytes"),
            description: function!(cm, "CMSampleBufferGetFormatDescription"),
            sets: function!(cm, "CMVideoFormatDescriptionGetH264ParameterSetAtIndex"),
        })
    }

    /// One reference to an object.
    struct Owned(&'static Api, Ref);

    impl Owned {
        /// `object` is null or a reference that the caller has to release.
        fn new(api: &'static Api, object: Ref) -> Option<Owned> {
            (!object.is_null()).then(|| Owned(api, object))
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: the one reference that this holds.
            unsafe { (self.0.release)(self.1) };
        }
    }

    fn number(api: &'static Api, value: i32) -> Option<Owned> {
        // SAFETY: 3 is `kCFNumberSInt32Type`, the type of `value`.
        Owned::new(api, unsafe { (api.number)(null(), 3, (&value as *const i32).cast()) })
    }

    fn dictionary(api: &'static Api, key: Ref, value: Ref) -> Option<Owned> {
        // SAFETY: one key and one value, which are alive and which the dictionary keeps.
        Owned::new(api, unsafe { (api.dictionary)(null(), &key, &value, 1, api.key_callbacks as Ref, api.value_callbacks as Ref) })
    }

    /// The bytes of a sample of the encoder.
    fn coded(api: &Api, sample: Ref, time: u64) -> Option<Coded> {
        // SAFETY: `sample` is a sample buffer that lives as long as this; what is asked of it is not ours, and may be null.
        let (block, description) = unsafe { ((api.data)(sample), (api.description)(sample)) };
        if block.is_null() || description.is_null() {
            return None;
        }
        // SAFETY: a block buffer.
        let length = unsafe { (api.length)(block) };
        if length > 8 << 20 {
            return None;
        }
        let mut units = vec![0u8; length];
        // SAFETY: there is room for all of its bytes.
        if unsafe { (api.copy)(block, 0, length, units.as_mut_ptr().cast()) } != 0 {
            return None;
        }
        let mut bytes = Vec::with_capacity(length + 100);
        let is_key = with_starts(&units, &mut bytes)?;
        if is_key {
            let mut front = Vec::new();
            for index in 0..2 {
                let (mut set, mut size) = (null(), 0);
                // SAFETY: the two results are written; the bytes are those of the description, which lives longer than this.
                let status = unsafe { (api.sets)(description, index, &mut set, &mut size, null_mut(), null_mut()) };
                if status != 0 || set.is_null() || size > 1024 {
                    return None;
                }
                front.extend_from_slice(&[0, 0, 0, 1]);
                // SAFETY: as told, `size` bytes.
                front.extend_from_slice(unsafe { std::slice::from_raw_parts(set, size) });
            }
            bytes.splice(0..0, front);
        }
        Some(Coded { time, is_key, bytes })
    }

    unsafe extern "C" fn output(out: *mut c_void, time: *mut c_void, status: Status, _flags: u32, sample: Ref) {
        if status != 0 || sample.is_null() || out.is_null() {
            return;
        }
        // SAFETY: the `Out` of the encoder, which goes only after the session has ended.
        let out = unsafe { &*out.cast::<Out>() };
        if let Some(coded) = api().and_then(|api| coded(api, sample, time as u64)) {
            out(coded);
        }
    }

    const NEVER: Time = Time { value: 0, scale: 0, flags: 0, epoch: 0 };

    /// Encodes pictures of one size.
    pub struct Encoder {
        api: &'static Api,
        session: Owned,
        /// Of `output`.
        out: *mut Out,
        size: (u32, u32),
        key: Owned,
    }

    // SAFETY: a session belongs to no thread; all here takes `&mut`, and `Out` can be called on any thread.
    unsafe impl Send for Encoder {}

    impl Encoder {
        /// For pictures of this size, see [`is_side`], at so many bits in a second. `None` if the system cannot.
        pub fn open(width: u32, height: u32, bits: u32, out: Out) -> Option<Encoder> {
            if !is_side(width) || !is_side(height) {
                return None;
            }
            let api = api()?;
            let key = dictionary(api, api.force as Ref, api.yes as Ref)?;
            let format = number(api, i32::from_be_bytes(*b"BGRA"))?;
            let source = dictionary(api, api.format_key as Ref, format.1)?;
            let out = Box::into_raw(Box::new(out));
            let mut session = null();
            // SAFETY: the dictionary is alive; `out` lives until the session has ended, see `drop`.
            let status = unsafe {
                (api.create)(null(), width as i32, height as i32, u32::from_be_bytes(*b"avc1"), null(), source.1, null(), output, out.cast(), &mut session)
            };
            let Some(session) = Owned::new(api, session).filter(|_| status == 0) else {
                // SAFETY: made above, and nobody has it.
                drop(unsafe { Box::from_raw(out) });
                return None;
            };
            // From here on `drop` ends it.
            let mut encoder = Encoder { api, session, out, size: (width, height), key };
            encoder.set(api.real_time, api.yes as Ref);
            encoder.set(api.reorder, api.no as Ref);
            // Key pictures are made when somebody needs one.
            encoder.set(api.interval, number(api, 3600)?.1);
            encoder.set(api.frames, number(api, 30)?.1);
            encoder.set_rate(bits);
            if !encoder.set(api.profile, api.baseline as Ref) {
                return None;
            }
            // SAFETY: a session.
            (unsafe { (api.prepare)(encoder.session.1) } == 0).then_some(encoder)
        }

        fn set(&mut self, key: usize, value: Ref) -> bool {
            // SAFETY: a session, a constant and an object that is alive.
            unsafe { (self.api.set)(self.session.1, key as Ref, value) == 0 }
        }

        /// Bits in a second from now on.
        pub fn set_rate(&mut self, bits: u32) {
            if let Some(bits) = number(self.api, bits.min(50_000_000) as i32) {
                self.set(self.api.rate, bits.1);
            }
        }

        /// Drain submitted frames even if no more are coming, for a recorder
        /// that takes one picture at a time. Only on the encoding thread.
        pub fn complete(&mut self) -> bool {
            // SAFETY: the session and its output callback are alive until drop.
            unsafe { (self.api.complete)(self.session.1, NEVER) == 0 }
        }

        /// The next picture: opaque RGBA rows from the top, and its time in 1/90000 s, which only grows. With `key` it
        /// needs no other one. `false` if it is not taken.
        pub fn encode(&mut self, rgba: &[u8], time: u64, key: bool) -> bool {
            let (width, height) = (self.size.0 as usize, self.size.1 as usize);
            if rgba.len() != width * height * 4 {
                return false;
            }
            let api = self.api;
            // SAFETY: a session; the pool is its own, and may be null.
            let pool = unsafe { (api.pool)(self.session.1) };
            if pool.is_null() {
                return false;
            }
            let mut buffer = null();
            // SAFETY: a pool; the result is a new reference.
            let status = unsafe { (api.buffer)(null(), pool, &mut buffer) };
            let Some(buffer) = Owned::new(api, buffer).filter(|_| status == 0) else { return false };
            // SAFETY: a pixel buffer, locked for writing.
            if unsafe { (api.lock)(buffer.1, 0) } != 0 {
                return false;
            }
            // SAFETY: the buffer is locked.
            let (base, row, rows) = unsafe { ((api.base)(buffer.1), (api.row)(buffer.1), (api.height)(buffer.1)) };
            let fits = !base.is_null() && row >= width * 4 && rows >= height;
            if fits {
                for (y, from) in rgba.chunks_exact(width * 4).enumerate() {
                    // SAFETY: a BGRA buffer has `rows` rows of `row` bytes; nobody else has it yet.
                    let to = unsafe { std::slice::from_raw_parts_mut(base.add(y * row), width * 4) };
                    for (to, from) in to.as_chunks_mut::<4>().0.iter_mut().zip(from.as_chunks::<4>().0) {
                        *to = [from[2], from[1], from[0], 255];
                    }
                }
            }
            // SAFETY: locked above with the same flag.
            unsafe { (api.unlock)(buffer.1, 0) };
            let at = Time { value: time as i64, scale: 90_000, flags: 1, epoch: 0 };
            let options = if key { self.key.1 } else { null() };
            // SAFETY: all objects are alive, and the session keeps what it needs; the time comes back as a number.
            fits && unsafe { (api.encode)(self.session.1, buffer.1, at, NEVER, options, time as *mut c_void, null_mut()) } == 0
        }
    }

    impl Drop for Encoder {
        fn drop(&mut self) {
            // SAFETY: the session is open. After these `output` is not called any more, so that what it uses can go.
            unsafe {
                (self.api.complete)(self.session.1, NEVER);
                (self.api.invalidate)(self.session.1);
                drop(Box::from_raw(self.out));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_become_starts() {
        let mut out = Vec::new();
        assert_eq!(with_starts(&[0, 0, 0, 2, 0x41, 7, 0, 0, 0, 1, 0x65], &mut out), Some(true));
        assert_eq!(out, [0, 0, 0, 1, 0x41, 7, 0, 0, 0, 1, 0x65]);
        for bad in [&[0, 0, 0, 2, 1][..], &[0, 0], &[255, 255, 255, 255]] {
            assert_eq!(with_starts(bad, &mut Vec::new()), None);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn pictures_there_and_back() {
        use std::sync::mpsc::channel;
        let (tell, told) = channel();
        let tell = std::sync::Mutex::new(tell);
        assert!(Encoder::open(3, 64, 1, Box::new(|_| {})).is_none());
        let mut encoder = Encoder::open(320, 240, 500_000, Box::new(move |c| drop(tell.lock().unwrap().send(c)))).unwrap();
        let red: Vec<u8> = [200, 30, 40, 255].repeat(320 * 240);
        assert!(!encoder.encode(&red[4..], 0, false));
        for i in 0..10 {
            assert!(encoder.encode(&red, i * 3000, i == 6));
            if i == 0 {
                assert!(encoder.complete());
            }
        }
        drop(encoder);
        let all: Vec<Coded> = told.try_iter().collect();
        assert_eq!(all.iter().map(|c| c.time).collect::<Vec<_>>(), (0..10).map(|i| i * 3000).collect::<Vec<_>>());
        assert_eq!(all.iter().map(|c| c.is_key).collect::<Vec<_>>(), (0..10).map(|i| i == 0 || i == 6).collect::<Vec<_>>());
        assert!(all[0].bytes.starts_with(&[0, 0, 0, 1]) && all[0].bytes[4] & 31 == 7);
    }
}
