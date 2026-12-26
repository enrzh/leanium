//! Sound through the decoders and the output of the system: AudioToolbox on
//! macOS. The framework is opened when it is first asked for, not linked, so
//! that a page without sound never loads it. Elsewhere nothing can be opened.
//!
//! [`Decoder`] turns a file, read from a [`Source`], into 16 bit samples, [`Speaker`]
//! plays such samples. Neither is `Send`: each stays on the thread that made it.

#[cfg(target_os = "macos")]
pub use mac::Decoder;
#[cfg(target_os = "macos")]
pub(crate) use mac::Speaker as Output;
#[cfg(not(target_os = "macos"))]
pub use none::Decoder;
#[cfg(not(target_os = "macos"))]
pub(crate) use none::Speaker as Output;

/// It belongs to the page that plays; see [`crate::sound`].
pub use crate::sound::Speaker;

/// Where the bytes of a file come from. Reading may wait for them.
pub trait Source: Send + Sync {
    /// The length of the file.
    fn len(&self) -> u64;
    /// Fills `into` with the bytes at `at`; fewer only at the end or when
    /// they will never come.
    fn read_at(&self, at: u64, into: &mut [u8]) -> usize;
    /// Whether there is nothing.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Source for Vec<u8> {
    fn len(&self) -> u64 {
        Vec::len(self) as u64
    }

    fn read_at(&self, at: u64, into: &mut [u8]) -> usize {
        let from = usize::try_from(at)
            .unwrap_or(usize::MAX)
            .min(Vec::len(self));
        let rest = self.get(from..).unwrap_or_default();
        let n = rest.len().min(into.len());
        into[..n].copy_from_slice(&rest[..n]);
        n
    }
}

/// Something that makes samples for a [`Speaker`].
pub trait Samples {
    /// 1 or 2.
    fn channels(&self) -> u32;
    /// Fills `into` with interleaved samples; the number of frames, 0 if there
    /// are none for now or no more.
    fn read(&mut self, into: &mut [i16]) -> usize;
}

impl Samples for Decoder {
    fn channels(&self) -> u32 {
        Decoder::channels(self)
    }

    fn read(&mut self, into: &mut [i16]) -> usize {
        Decoder::read(self, into)
    }
}

/// Whether a file that begins like this is given to the system at all. 12 bytes
/// are enough.
pub fn is_known(head: &[u8]) -> bool {
    file_type(head).is_some()
}

/// Loads the framework, for a process that is about to be fenced in.
#[cfg(target_os = "macos")]
pub(crate) fn load() -> bool {
    mac::loaded()
}

/// The containers that are given to the system, by their first bytes. All else
/// is refused: the fewer parsers see bytes of a page, the better.
fn file_type(bytes: &[u8]) -> Option<u32> {
    let code = |name: &[u8; 4]| Some(u32::from_be_bytes(*name));
    let at = |from: usize, what: &[u8]| {
        from.checked_add(what.len())
            .and_then(|to| bytes.get(from..to))
            == Some(what)
    };
    let (first, second) = (bytes.first().copied()?, bytes.get(1).copied()?);
    if at(0, b"RIFF") && at(8, b"WAVE") {
        code(b"WAVE")
    } else if at(0, b"fLaC") {
        code(b"flac")
    } else if at(4, b"ftyp") {
        code(b"m4af")
    } else if first == 0xff && (second & 0xf6) == 0xf0 {
        code(b"adts")
    } else if at(0, b"ID3") || (first == 0xff && (second & 0xe0) == 0xe0) {
        code(b"MPG3")
    } else {
        None
    }
}

#[cfg(not(target_os = "macos"))]
mod none {
    /// No decoder on this system.
    pub struct Decoder(std::convert::Infallible);

    impl Decoder {
        /// Always `None`.
        pub fn open(source: std::sync::Arc<dyn super::Source>) -> Option<Decoder> {
            let mut head = [0; 12];
            let n = source.read_at(0, &mut head).min(head.len());
            let _ = super::file_type(&head[..n]);
            None
        }
        /// Samples per second.
        pub fn rate(&self) -> f64 {
            match self.0 {}
        }
        /// 1 or 2.
        pub fn channels(&self) -> u32 {
            match self.0 {}
        }
        /// Length in frames.
        pub fn frames(&self) -> u64 {
            match self.0 {}
        }
        /// Goes to a frame.
        pub fn seek(&mut self, _frame: u64) -> bool {
            match self.0 {}
        }
        /// Fills `into` with interleaved samples; the number of frames.
        pub fn read(&mut self, _into: &mut [i16]) -> usize {
            match self.0 {}
        }
    }

    /// No output on this system.
    pub struct Speaker(std::convert::Infallible);

    impl Speaker {
        /// Always `None`.
        pub fn open(_rate: f64, _channels: u32) -> Option<Speaker> {
            None
        }
        /// Between 0 and 1.
        pub fn set_volume(&mut self, _volume: f64) {
            match self.0 {}
        }
        /// How fast, and whether the pitch stays.
        pub fn set_rate(&mut self, _rate: f64, _keeps_pitch: bool) {
            match self.0 {}
        }
        /// Takes the next samples if there is room.
        pub fn fill(&mut self, _source: &mut dyn super::Samples) {
            match self.0 {}
        }
        /// Begins to play.
        pub fn start(&mut self) -> bool {
            match self.0 {}
        }
        /// Frames that have been played.
        pub fn played(&self) -> u64 {
            match self.0 {}
        }
        /// Whether nothing waits to be played.
        pub fn is_empty(&self) -> bool {
            match self.0 {}
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{c_char, c_void, CStr};
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, OnceLock, PoisonError};

    use super::Source;
    use crate::aac;

    type Status = i32;
    type Handle = *mut c_void;

    /// `AudioStreamBasicDescription`
    #[allow(dead_code)] // Read by the system.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Format {
        rate: f64,
        id: u32,
        flags: u32,
        bytes_per_packet: u32,
        frames_per_packet: u32,
        bytes_per_frame: u32,
        channels: u32,
        bits: u32,
        reserved: u32,
    }

    /// `AudioBuffer`
    #[allow(dead_code)] // Read by the system.
    #[repr(C)]
    struct Buffer {
        channels: u32,
        size: u32,
        data: *mut c_void,
    }

    /// An `AudioBufferList` with one buffer. The buffer is a struct of its own
    /// so that it begins where C puts it, after padding.
    #[allow(dead_code)] // Read by the system.
    #[repr(C)]
    struct BufferList {
        count: u32,
        buffers: [Buffer; 1],
    }

    /// `AudioStreamPacketDescription`
    #[allow(dead_code)] // Written by the system.
    #[repr(C)]
    #[derive(Default)]
    struct Packet {
        start: i64,
        frames: u32,
        size: u32,
    }

    /// `AudioQueueBuffer`
    #[allow(dead_code)] // Read by the system.
    #[repr(C)]
    struct QueueBuffer {
        capacity: u32,
        data: *mut c_void,
        size: u32,
        user: *mut c_void,
        descriptions_capacity: u32,
        descriptions: *mut c_void,
        descriptions_count: u32,
    }

    type ReadProc = unsafe extern "C" fn(Handle, i64, u32, *mut c_void, *mut u32) -> Status;
    type SizeProc = unsafe extern "C" fn(Handle) -> i64;
    type OutputProc = unsafe extern "C" fn(Handle, Handle, *mut QueueBuffer);

    /// The functions of the framework.
    struct Api {
        open: unsafe extern "C" fn(
            Handle,
            ReadProc,
            *const c_void,
            SizeProc,
            *const c_void,
            u32,
            *mut Handle,
        ) -> Status,
        close: unsafe extern "C" fn(Handle) -> Status,
        file_get: unsafe extern "C" fn(Handle, u32, *mut u32, *mut c_void) -> Status,
        packets: unsafe extern "C" fn(
            Handle,
            u8,
            *mut u32,
            *mut Packet,
            i64,
            *mut u32,
            *mut c_void,
        ) -> Status,
        wrap: unsafe extern "C" fn(Handle, u8, *mut Handle) -> Status,
        get: unsafe extern "C" fn(Handle, u32, *mut u32, *mut c_void) -> Status,
        set: unsafe extern "C" fn(Handle, u32, u32, *const c_void) -> Status,
        read: unsafe extern "C" fn(Handle, *mut u32, *mut BufferList) -> Status,
        seek: unsafe extern "C" fn(Handle, i64) -> Status,
        dispose: unsafe extern "C" fn(Handle) -> Status,
        new_output: unsafe extern "C" fn(
            *const Format,
            OutputProc,
            *mut c_void,
            *const c_void,
            *const c_void,
            u32,
            *mut Handle,
        ) -> Status,
        allocate: unsafe extern "C" fn(Handle, u32, *mut *mut QueueBuffer) -> Status,
        enqueue: unsafe extern "C" fn(Handle, *mut QueueBuffer, u32, *const c_void) -> Status,
        start: unsafe extern "C" fn(Handle, *const c_void) -> Status,
        parameter: unsafe extern "C" fn(Handle, u32, f32) -> Status,
        property: unsafe extern "C" fn(Handle, u32, *const c_void, u32) -> Status,
        queue_dispose: unsafe extern "C" fn(Handle, u8) -> Status,
    }

    fn api() -> Option<&'static Api> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(load).as_ref()
    }

    pub(super) fn loaded() -> bool {
        api().is_some()
    }

    fn load() -> Option<Api> {
        const PATH: &CStr = c"/System/Library/Frameworks/AudioToolbox.framework/AudioToolbox";
        // SAFETY: the path is a C string; the framework is one of the system and
        // is never closed, so what is looked up in it stays valid.
        let library = unsafe { libc::dlopen(PATH.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if library.is_null() {
            return None;
        }
        macro_rules! symbol {
            ($name:literal) => {{
                let name: *const c_char = concat!($name, "\0").as_ptr().cast();
                // SAFETY: `library` is open and `name` ends with a zero.
                let found = unsafe { libc::dlsym(library, name) };
                if found.is_null() {
                    return None;
                }
                // SAFETY: the field it goes to has the signature that the
                // headers of AudioToolbox give the function of this name.
                unsafe { std::mem::transmute::<*mut c_void, _>(found) }
            }};
        }
        Some(Api {
            open: symbol!("AudioFileOpenWithCallbacks"),
            close: symbol!("AudioFileClose"),
            file_get: symbol!("AudioFileGetProperty"),
            packets: symbol!("AudioFileReadPacketData"),
            wrap: symbol!("ExtAudioFileWrapAudioFileID"),
            get: symbol!("ExtAudioFileGetProperty"),
            set: symbol!("ExtAudioFileSetProperty"),
            read: symbol!("ExtAudioFileRead"),
            seek: symbol!("ExtAudioFileSeek"),
            dispose: symbol!("ExtAudioFileDispose"),
            new_output: symbol!("AudioQueueNewOutput"),
            allocate: symbol!("AudioQueueAllocateBuffer"),
            enqueue: symbol!("AudioQueueEnqueueBuffer"),
            start: symbol!("AudioQueueStart"),
            parameter: symbol!("AudioQueueSetParameter"),
            property: symbol!("AudioQueueSetProperty"),
            queue_dispose: symbol!("AudioQueueDispose"),
        })
    }

    const fn code(name: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*name)
    }

    /// Signed, packed, native 16 bit PCM.
    fn pcm(rate: f64, channels: u32) -> Format {
        let bytes = channels.saturating_mul(2);
        Format {
            rate,
            id: code(b"lpcm"),
            flags: 4 | 8,
            bytes_per_packet: bytes,
            frames_per_packet: 1,
            bytes_per_frame: bytes,
            channels,
            bits: 16,
            reserved: 0,
        }
    }

    unsafe extern "C" fn read_file(
        data: Handle,
        position: i64,
        wanted: u32,
        into: *mut c_void,
        got: *mut u32,
    ) -> Status {
        // SAFETY: `data` is the boxed source of the decoder, which outlives the
        // file that calls this.
        let source: &Arc<dyn Source> = unsafe { &*data.cast::<Arc<dyn Source>>() };
        let wanted = wanted as usize;
        // SAFETY: the caller has room for `wanted` bytes at `into`, which are
        // ours until this returns; they are set before a slice is made of them.
        let room = unsafe {
            std::ptr::write_bytes(into.cast::<u8>(), 0, wanted);
            std::slice::from_raw_parts_mut(into.cast::<u8>(), wanted)
        };
        let count = match u64::try_from(position) {
            Ok(at) => source.read_at(at, room).min(wanted),
            Err(_) => 0,
        };
        // SAFETY: `got` points to a number.
        unsafe { *got = count as u32 };
        0
    }

    unsafe extern "C" fn file_size(data: Handle) -> i64 {
        // SAFETY: as in `read_file`.
        let source: &Arc<dyn Source> = unsafe { &*data.cast::<Arc<dyn Source>>() };
        i64::try_from(source.len()).unwrap_or(i64::MAX)
    }

    /// Frames of Opus that are decoded in front of a place: 80 ms, as RFC 7845
    /// has it.
    const BEFORE: u64 = 3840;

    /// Where a file of Opus is read.
    struct Opus {
        decoder: aac::Decoder,
        /// Frames of a packet.
        each: usize,
        /// The packet that is next, and room for it.
        next: u64,
        data: Vec<u8>,
        /// Decoded, and how much of it has been given out.
        ready: Vec<i16>,
        used: usize,
    }

    /// A sound file.
    pub struct Decoder {
        api: &'static Api,
        file: Handle,
        ext: Handle,
        rate: f64,
        channels: u32,
        frames: u64,
        /// Instead of `ext`, for that codec.
        opus: Option<Opus>,
        /// What `file` reads; the file holds the address of the box.
        source: Box<Arc<dyn Source>>,
    }

    impl Decoder {
        /// Opens a file of one of the kinds that are allowed.
        pub fn open(source: Arc<dyn Source>) -> Option<Decoder> {
            let mut head = [0; 12];
            let n = source.read_at(0, &mut head).min(head.len());
            let kind = super::file_type(&head[..n])?;
            let api = api()?;
            let mut this = Decoder {
                api,
                file: null_mut(),
                ext: null_mut(),
                rate: 0.0,
                channels: 0,
                frames: 0,
                opus: None,
                source: Box::new(source),
            };
            // SAFETY: the callbacks match the types; `this.source` lives until
            // the file is closed in `drop`.
            let status = unsafe {
                (api.open)(
                    std::ptr::from_ref::<Arc<dyn Source>>(&this.source)
                        .cast_mut()
                        .cast(),
                    read_file,
                    null(),
                    file_size,
                    null(),
                    kind,
                    &mut this.file,
                )
            };
            if status != 0 || this.file.is_null() {
                return None;
            }
            // SAFETY: `file` is open; `ext` receives the wrapper.
            if unsafe { (api.wrap)(this.file, 0, &mut this.ext) } != 0 || this.ext.is_null() {
                return None;
            }
            let mut own = Format::default();
            let mut size = std::mem::size_of::<Format>() as u32;
            // SAFETY: `own` has the size that `size` says.
            let status = unsafe {
                (api.get)(
                    this.ext,
                    code(b"ffmt"),
                    &mut size,
                    (&mut own as *mut Format).cast(),
                )
            };
            if status != 0 || !(own.rate >= 3000.0 && own.rate <= 384_000.0) || own.channels == 0 {
                return None;
            }
            this.rate = own.rate;
            this.channels = own.channels.min(2);
            if own.id == code(b"opus") {
                // Of more channels nobody tells the order here.
                return (own.channels <= 2).then(|| this.open_opus()).flatten();
            }
            let client = pcm(this.rate, this.channels);
            // SAFETY: `client` is a format of the size given.
            let status = unsafe {
                (api.set)(
                    this.ext,
                    code(b"cfmt"),
                    std::mem::size_of::<Format>() as u32,
                    (&client as *const Format).cast(),
                )
            };
            if status != 0 {
                return None;
            }
            let mut frames = 0i64;
            let mut size = 8u32;
            // SAFETY: the property is an `SInt64`.
            let status = unsafe {
                (api.get)(
                    this.ext,
                    code(b"#frm"),
                    &mut size,
                    (&mut frames as *mut i64).cast(),
                )
            };
            if status != 0 || frames <= 0 {
                return None;
            }
            this.frames = frames as u64;
            Some(this)
        }

        /// Reads a packet into `into`, from its start on.
        fn packet(&self, number: u64, into: &mut Vec<u8>) -> bool {
            into.resize(aac::MAX_PACKET, 0);
            let (mut size, mut one) = (into.len() as u32, 1);
            let mut told = Packet::default();
            let number = i64::try_from(number).unwrap_or(i64::MAX);
            // SAFETY: there is room for `size` bytes and for one description.
            let status = unsafe {
                let to = into.as_mut_ptr().cast();
                (self.api.packets)(self.file, 0, &mut size, &mut told, number, &mut one, to)
            };
            into.truncate(size as usize);
            status == 0 && one == 1
        }

        /// Opus in an MP4 file, of which the system neither tells the length nor
        /// finds a place: so it is read packet by packet, as if all were as long
        /// as the first.
        fn open_opus(mut self) -> Option<Decoder> {
            let mut packets = 0u64;
            let mut size = 8;
            // SAFETY: the property is a `UInt64`.
            let status = unsafe {
                let to = (&mut packets as *mut u64).cast();
                (self.api.file_get)(self.file, code(b"pcnt"), &mut size, to)
            };
            let mut data = Vec::new();
            if status != 0 || !self.packet(0, &mut data) {
                return None;
            }
            let each = aac::opus_frames(&data)?;
            let mut head = b"OpusHead\x01".to_vec();
            head.extend([self.channels as u8, 0, 0, 0x80, 0xbb, 0, 0, 0, 0, 0]);
            let config = aac::Config::of(aac::Codec::Opus, &head)?;
            self.rate = f64::from(config.rate());
            self.frames = packets.checked_mul(each as u64).filter(|&f| f > 0)?;
            self.opus = Some(Opus {
                decoder: aac::Decoder::open(&config)?,
                each,
                next: 0,
                data,
                ready: Vec::new(),
                used: 0,
            });
            Some(self)
        }

        /// Goes to a frame of Opus. What is before it is decoded, too, as each
        /// packet needs some before it.
        fn seek_opus(&mut self, frame: u64) -> bool {
            let channels = self.channels as usize;
            let Some(opus) = &mut self.opus else {
                return false;
            };
            let first = frame.saturating_sub(BEFORE) / opus.each as u64;
            let skip = frame - first * opus.each as u64;
            (opus.next, opus.used) = (first, 0);
            opus.ready.clear();
            let mut left = skip as usize * channels;
            while left > 0 {
                let mut some = [0; 4096];
                let n = left.min(some.len());
                match self.read_opus(&mut some[..n]) {
                    0 => return true,
                    frames => left -= (frames * channels).min(left),
                }
            }
            true
        }

        fn read_opus(&mut self, into: &mut [i16]) -> usize {
            let channels = self.channels as usize;
            let mut done = 0;
            // Out of `self`, whose file is read meanwhile.
            let Some(mut opus) = self.opus.take() else {
                return 0;
            };
            while done < into.len() {
                let rest = opus.ready.get(opus.used..).unwrap_or_default();
                let n = rest.len().min(into.len() - done);
                if n > 0 {
                    into[done..done + n].copy_from_slice(&rest[..n]);
                    (done, opus.used) = (done + n, opus.used + n);
                    continue;
                }
                opus.ready.clear();
                opus.used = 0;
                let more = opus.next.saturating_mul(opus.each as u64) < self.frames;
                if !more || !self.packet(opus.next, &mut opus.data) {
                    break;
                }
                opus.next += 1;
                opus.decoder.decode(&opus.data, &mut opus.ready);
            }
            self.opus = Some(opus);
            done / channels.max(1)
        }

        /// Samples per second.
        pub fn rate(&self) -> f64 {
            self.rate
        }

        /// 1 or 2.
        pub fn channels(&self) -> u32 {
            self.channels
        }

        /// Length in frames, for some files an estimate.
        pub fn frames(&self) -> u64 {
            self.frames
        }

        /// Goes to a frame.
        pub fn seek(&mut self, frame: u64) -> bool {
            let frame = frame.min(self.frames);
            if self.opus.is_some() {
                return self.seek_opus(frame);
            }
            let frame = i64::try_from(frame).unwrap_or(0);
            // SAFETY: `ext` is open.
            unsafe { (self.api.seek)(self.ext, frame) == 0 }
        }

        /// Fills `into` with interleaved samples and returns the number of
        /// frames; 0 at the end and for damaged data.
        pub fn read(&mut self, into: &mut [i16]) -> usize {
            let room = into.len() / self.channels.max(1) as usize;
            if self.opus.is_some() {
                return self.read_opus(&mut into[..room * self.channels as usize]);
            }
            let mut frames = u32::try_from(room).unwrap_or(0).min(1 << 16);
            if frames == 0 {
                return 0;
            }
            let mut list = BufferList {
                count: 1,
                buffers: [Buffer {
                    channels: self.channels,
                    size: frames * self.channels * 2,
                    data: into.as_mut_ptr().cast(),
                }],
            };
            // SAFETY: the list names `size` bytes, which are within `into`.
            if unsafe { (self.api.read)(self.ext, &mut frames, &mut list) } != 0 {
                return 0;
            }
            (frames as usize).min(room)
        }
    }

    impl Drop for Decoder {
        fn drop(&mut self) {
            // SAFETY: each handle is closed once, the wrapper first; the
            // source is freed after this, when nothing reads it any more.
            unsafe {
                if !self.ext.is_null() {
                    (self.api.dispose)(self.ext);
                }
                if !self.file.is_null() {
                    (self.api.close)(self.file);
                }
            }
        }
    }

    /// What the thread of the queue shares with the owner.
    #[derive(Default)]
    struct Shared {
        /// Addresses of the buffers that are free.
        free: Mutex<Vec<usize>>,
        played: AtomicU64,
    }

    unsafe extern "C" fn done(data: *mut c_void, _queue: Handle, buffer: *mut QueueBuffer) {
        // SAFETY: `data` is the box of the speaker, which lives until the queue
        // is disposed of; `buffer` is one of that queue.
        unsafe {
            let shared = &*data.cast::<Shared>();
            shared
                .played
                .fetch_add(u64::from((*buffer).size), Ordering::Relaxed);
            let mut free = shared.free.lock().unwrap_or_else(PoisonError::into_inner);
            free.push(buffer as usize);
        }
    }

    const BUFFERS: usize = 4;

    /// An output queue of the system.
    pub struct Speaker {
        api: &'static Api,
        queue: Handle,
        shared: *mut Shared,
        channels: u32,
        /// Samples of one buffer.
        scratch: Vec<i16>,
    }

    impl Speaker {
        /// Opens the default output, silent until [`start`](Self::start).
        pub fn open(rate: f64, channels: u32) -> Option<Speaker> {
            let api = api()?;
            let channels = channels.clamp(1, 2);
            // A tenth of a second.
            let frames = (rate / 10.0).clamp(1024.0, 38_400.0) as usize;
            let mut this = Speaker {
                api,
                queue: null_mut(),
                shared: Box::into_raw(Box::default()),
                channels,
                scratch: vec![0; frames * channels as usize],
            };
            let format = pcm(rate, channels);
            // SAFETY: the callback matches the type and its data lives until
            // the queue is gone, see `drop`. Without a run loop the queue calls
            // on a thread of its own.
            let status = unsafe {
                (api.new_output)(
                    &format,
                    done,
                    this.shared.cast(),
                    null(),
                    null(),
                    0,
                    &mut this.queue,
                )
            };
            if status != 0 || this.queue.is_null() {
                return None;
            }
            let bytes = u32::try_from(this.scratch.len() * 2).ok()?;
            for _ in 0..BUFFERS {
                let mut buffer = null_mut();
                // SAFETY: the queue is open; it owns the buffer.
                if unsafe { (api.allocate)(this.queue, bytes, &mut buffer) } != 0 {
                    return None;
                }
                // SAFETY: the box is alive.
                let shared = unsafe { &*this.shared };
                let mut free = shared.free.lock().unwrap_or_else(PoisonError::into_inner);
                free.push(buffer as usize);
            }
            Some(this)
        }

        /// Between 0 and 1.
        pub fn set_volume(&mut self, volume: f64) {
            // SAFETY: the queue is open. 1 is the volume.
            unsafe { (self.api.parameter)(self.queue, 1, volume.clamp(0.0, 1.0) as f32) };
        }

        /// How fast, and whether the pitch stays. Call before
        /// [`start`](Self::start).
        pub fn set_rate(&mut self, rate: f64, keeps_pitch: bool) {
            if rate == 1.0 {
                return;
            }
            let on = 1u32;
            let how = code(if keeps_pitch { b"spec" } else { b"vspd" });
            // SAFETY: both properties are of 4 bytes; 2 is the play rate.
            unsafe {
                (self.api.property)(self.queue, code(b"q_tp"), (&on as *const u32).cast(), 4);
                (self.api.property)(self.queue, code(b"qtpa"), (&how as *const u32).cast(), 4);
                (self.api.parameter)(self.queue, 2, rate.clamp(1.0 / 32.0, 32.0) as f32);
            }
        }

        /// Gives the queue the next samples while it has room.
        pub fn fill(&mut self, source: &mut dyn super::Samples) {
            loop {
                let buffer = {
                    // SAFETY: the box is alive.
                    let shared = unsafe { &*self.shared };
                    let mut free = shared.free.lock().unwrap_or_else(PoisonError::into_inner);
                    free.pop()
                };
                let Some(buffer) = buffer else { return };
                let frames = if source.channels() == self.channels {
                    let most = self.scratch.len() / self.channels as usize;
                    source.read(&mut self.scratch).min(most)
                } else {
                    0
                };
                let bytes = frames * self.channels as usize * 2;
                let buffer = buffer as *mut QueueBuffer;
                // SAFETY: a free buffer belongs to nobody but us, and has room
                // for all of `scratch`, of which `bytes` are copied.
                let queued = frames > 0
                    && unsafe {
                        std::ptr::copy_nonoverlapping(
                            self.scratch.as_ptr().cast::<u8>(),
                            (*buffer).data.cast::<u8>(),
                            bytes,
                        );
                        (*buffer).size = bytes as u32;
                        (self.api.enqueue)(self.queue, buffer, 0, null()) == 0
                    };
                if !queued {
                    // SAFETY: the box is alive.
                    let shared = unsafe { &*self.shared };
                    let mut free = shared.free.lock().unwrap_or_else(PoisonError::into_inner);
                    free.push(buffer as usize);
                    return;
                }
            }
        }

        /// Begins to play.
        pub fn start(&mut self) -> bool {
            // SAFETY: the queue is open; as soon as possible.
            unsafe { (self.api.start)(self.queue, null()) == 0 }
        }

        /// Frames that have been played.
        pub fn played(&self) -> u64 {
            // SAFETY: the box is alive.
            let shared = unsafe { &*self.shared };
            shared.played.load(Ordering::Relaxed) / u64::from(self.channels * 2)
        }

        /// Whether nothing waits to be played.
        pub fn is_empty(&self) -> bool {
            // SAFETY: the box is alive.
            let shared = unsafe { &*self.shared };
            let free = shared.free.lock().unwrap_or_else(PoisonError::into_inner);
            free.len() == BUFFERS
        }
    }

    impl Drop for Speaker {
        fn drop(&mut self) {
            // SAFETY: disposing at once ends all calls to `done` before it
            // returns, so the box can go after it.
            unsafe {
                if !self.queue.is_null() {
                    (self.api.queue_dispose)(self.queue, 1);
                }
                drop(Box::from_raw(self.shared));
            }
        }
    }

    #[cfg(test)]
    mod layouts {
        use super::*;
        use std::mem::{offset_of, size_of};

        /// As the headers of the SDK have them on a machine of 64 bits.
        #[test]
        fn structs_are_those_of_c() {
            assert_eq!(offset_of!(BufferList, buffers), 8);
            assert_eq!(offset_of!(Buffer, size), 4);
            assert_eq!(offset_of!(Buffer, data), 8);
            assert_eq!(size_of::<BufferList>(), 24);
            assert_eq!(size_of::<Format>(), 40);
            assert_eq!(size_of::<Packet>(), 16);
            assert_eq!(offset_of!(QueueBuffer, data), 8);
            assert_eq!(offset_of!(QueueBuffer, size), 16);
            assert_eq!(offset_of!(QueueBuffer, descriptions_count), 48);
            assert_eq!(size_of::<QueueBuffer>(), 56);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_containers_reach_the_system() {
        assert!(file_type(b"RIFF\0\0\0\0WAVEfmt ").is_some());
        assert!(file_type(b"ID3\x04\0\0").is_some());
        assert!(file_type(b"\xff\xfb\x90\0").is_some());
        assert!(file_type(b"\0\0\0\x20ftypM4A ").is_some());
        assert_eq!(file_type(b"OggS\0\0"), None);
        assert_eq!(file_type(b"caff\0\x01"), None);
        assert_eq!(file_type(b""), None);
    }
}
