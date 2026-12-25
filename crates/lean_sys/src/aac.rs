//! AAC, packet by packet, through AudioToolbox on macOS: for sound that does
//! not come as a file, as in Media Source Extensions. As in
//! [`audio`](crate::audio), the framework is opened when it is first asked for.
//! Elsewhere nothing can be opened.
//!
//! What a page says about its sound is read here first ([`Config::parse`]) and
//! only what is known goes on to the system, in a description made here. Any
//! process may do that; a [`Decoder`] is only for one behind
//! [`confine_decoder`](crate::confine_decoder), all others use `lean_decode`.

#[cfg(target_os = "macos")]
pub use mac::Decoder;
#[cfg(not(target_os = "macos"))]
pub use none::Decoder;

/// The longest description that is looked at.
pub const MAX_CONFIG: usize = 64;
/// A packet has at most 6144 bits for each of its channels.
pub const MAX_PACKET: usize = 8192;

/// The kinds of AAC that are decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Low complexity.
    Lc,
    /// With spectral band replication.
    He,
    /// And with parametric stereo.
    HeV2,
}

/// An `AudioSpecificConfig` (ISO/IEC 14496-3, 1.6.2.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    kind: Kind,
    /// Of what comes out.
    rate: u32,
    /// Of what goes in.
    channels: u32,
    raw: Vec<u8>,
}

/// Reads bits, highest first.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn take(&mut self, n: usize) -> Option<u32> {
        let mut out = 0;
        for _ in 0..n {
            let byte = self.data.get(self.at / 8)?;
            out = out << 1 | u32::from(byte >> (7 - self.at % 8) & 1);
            self.at += 1;
        }
        Some(out)
    }

    fn object(&mut self) -> Option<u32> {
        match self.take(5)? {
            31 => Some(32 + self.take(6)?),
            n => Some(n),
        }
    }

    fn rate(&mut self) -> Option<u32> {
        const RATES: [u32; 13] = [
            96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
        ];
        let rate = match self.take(4)? {
            15 => self.take(24)?,
            n => *RATES.get(n as usize)?,
        };
        (7350..=96000).contains(&rate).then_some(rate)
    }
}

impl Config {
    /// `None` for what is damaged or no AAC that is decoded here.
    pub fn parse(raw: &[u8]) -> Option<Config> {
        if raw.len() > MAX_CONFIG {
            return None;
        }
        let mut bits = Bits { data: raw, at: 0 };
        let mut object = bits.object()?;
        let mut rate = bits.rate()?;
        let channels = match bits.take(4)? {
            n @ 1..=6 => n,
            7 => 8,
            _ => return None,
        };
        let mut kind = Kind::Lc;
        if object == 5 || object == 29 {
            kind = if object == 5 { Kind::He } else { Kind::HeV2 };
            rate = bits.rate()?;
            object = bits.object()?;
        }
        // Low complexity, in packets of 1024 frames, on its own.
        if object != 2 || bits.take(1)? != 0 || bits.take(1)? != 0 || bits.take(1)? != 0 {
            return None;
        }
        // The replication can also be told afterwards, for old decoders.
        if kind == Kind::Lc
            && bits.take(11) == Some(0x2b7)
            && bits.object() == Some(5)
            && bits.take(1) == Some(1)
        {
            if let Some(more) = bits.rate() {
                (kind, rate) = (Kind::He, more);
                if bits.take(11) == Some(0x548) && bits.take(1) == Some(1) {
                    kind = Kind::HeV2;
                }
            }
        }
        if kind == Kind::HeV2 && channels != 1 {
            return None;
        }
        Some(Config {
            kind,
            rate,
            channels,
            raw: raw.to_vec(),
        })
    }

    /// The description as it came.
    pub fn raw(&self) -> &[u8] {
        &self.raw
    }

    /// Samples per second.
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Of what is given out: 1 or 2.
    pub fn channels(&self) -> u32 {
        self.inner_channels().min(2)
    }

    /// Of what the system gives.
    fn inner_channels(&self) -> u32 {
        match self.kind {
            Kind::HeV2 => 2,
            _ => self.channels,
        }
    }

    /// Frames of a packet.
    pub fn frames(&self) -> usize {
        match self.kind {
            Kind::Lc => 1024,
            _ => 2048,
        }
    }

    /// An `ES_Descriptor` (ISO/IEC 14496-1, 7.2.6.5) around the description:
    /// the form in which the system wants it.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn cookie(&self) -> Vec<u8> {
        // At most MAX_CONFIG bytes, so every length fits in seven bits.
        let n = self.raw.len() as u8;
        let mut out = vec![3, 3 + 2 + 13 + 2 + n + 3, 0, 0, 0];
        // MPEG-4 audio, an audio stream; no sizes and rates are told.
        out.extend([4, 13 + 2 + n, 0x40, 0x15]);
        out.extend([0; 11]);
        out.extend([5, n]);
        out.extend(&self.raw);
        out.extend([6, 1, 2]);
        out
    }
}

/// Brings `channels` of `from`, in the order of AAC (centre, left, right, left
/// and right behind, ...), to one or two in `to`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn mix(from: &[i16], channels: usize, to: &mut Vec<i16>) {
    if channels <= 2 {
        return to.extend_from_slice(from);
    }
    for frame in from.chunks_exact(channels) {
        let at = |i: usize| frame.get(i).map_or(0.0, |&s| f32::from(s));
        let side = |front: usize, back: usize| {
            let behind = if channels >= 5 { at(back) } else { 0.0 };
            // Together never more than the loudest one could be.
            ((at(front) + 0.707 * at(0) + 0.707 * behind) / 2.414) as i16
        };
        to.extend([side(1, 3), side(2, 4)]);
    }
}

/// Loads the framework, for a process that is about to be fenced in.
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
        pub fn open(_config: &super::Config) -> Option<Decoder> {
            None
        }
        /// Adds the samples of a packet.
        pub fn decode(&mut self, _packet: &[u8], _out: &mut Vec<i16>) -> bool {
            match self.0 {}
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{c_char, c_void, CStr};
    use std::ptr::{null, null_mut};
    use std::sync::OnceLock;

    use super::{Config, Kind, MAX_PACKET};

    type Status = i32;
    type Handle = *mut c_void;

    /// `AudioStreamBasicDescription`
    #[allow(dead_code)] // Read by the system.
    #[repr(C)]
    #[derive(Default)]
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
    #[repr(C)]
    struct Buffer {
        channels: u32,
        size: u32,
        data: *mut c_void,
    }

    /// An `AudioBufferList` with one buffer.
    #[repr(C)]
    struct BufferList {
        count: u32,
        buffers: [Buffer; 1],
    }

    /// `AudioStreamPacketDescription`
    #[allow(dead_code)] // Read by the system.
    #[repr(C)]
    struct Packet {
        start: i64,
        frames: u32,
        size: u32,
    }

    type Input = unsafe extern "C" fn(
        Handle,
        *mut u32,
        *mut BufferList,
        *mut *mut Packet,
        *mut c_void,
    ) -> Status;

    /// The functions of the framework.
    struct Api {
        new: unsafe extern "C" fn(*const Format, *const Format, *mut Handle) -> Status,
        set: unsafe extern "C" fn(Handle, u32, u32, *const c_void) -> Status,
        fill: unsafe extern "C" fn(
            Handle,
            Input,
            *mut c_void,
            *mut u32,
            *mut BufferList,
            *mut Packet,
        ) -> Status,
        dispose: unsafe extern "C" fn(Handle) -> Status,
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
            new: symbol!("AudioConverterNew"),
            set: symbol!("AudioConverterSetProperty"),
            fill: symbol!("AudioConverterFillComplexBuffer"),
            dispose: symbol!("AudioConverterDispose"),
        })
    }

    const fn code(name: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*name)
    }

    /// Says that there is no more for now, which is not the end.
    const NO_MORE: Status = code(b"none") as Status;

    /// What the converter is given in one call.
    struct Feed {
        data: *const u8,
        size: u32,
        channels: u32,
        given: bool,
        packet: Packet,
    }

    unsafe extern "C" fn input(
        _converter: Handle,
        count: *mut u32,
        list: *mut BufferList,
        packets: *mut *mut Packet,
        user: *mut c_void,
    ) -> Status {
        // SAFETY: `user` is the feed of `decode`, which waits for this; the
        // other pointers are those of the converter for its answer. `packets`
        // may be null.
        unsafe {
            let feed = &mut *user.cast::<Feed>();
            let buffer = &mut (*list).buffers[0];
            if feed.given {
                *count = 0;
                (buffer.size, buffer.data) = (0, null_mut());
                return NO_MORE;
            }
            feed.given = true;
            *count = 1;
            (*list).count = 1;
            buffer.channels = feed.channels;
            buffer.size = feed.size;
            buffer.data = feed.data.cast_mut().cast();
            if !packets.is_null() {
                *packets = &mut feed.packet;
            }
        }
        0
    }

    /// Decodes the packets of one description in their order.
    pub struct Decoder {
        api: &'static Api,
        converter: Handle,
        config: Config,
        /// Of the last two calls: the converter may still look at the one
        /// before while it asks for the next.
        packets: [Vec<u8>; 2],
        scratch: Vec<i16>,
    }

    impl Decoder {
        /// `None` if the system does not take it.
        pub fn open(config: &Config) -> Option<Decoder> {
            let api = api()?;
            let channels = config.inner_channels();
            let from = Format {
                rate: f64::from(config.rate),
                id: match config.kind {
                    Kind::Lc => code(b"aac "),
                    Kind::He => code(b"aach"),
                    Kind::HeV2 => code(b"aacp"),
                },
                frames_per_packet: config.frames() as u32,
                channels,
                ..Format::default()
            };
            // Signed, packed, native 16 bit PCM.
            let to = Format {
                rate: from.rate,
                id: code(b"lpcm"),
                flags: 4 | 8,
                bytes_per_packet: channels * 2,
                frames_per_packet: 1,
                bytes_per_frame: channels * 2,
                channels,
                bits: 16,
                reserved: 0,
            };
            let mut converter = null_mut();
            // SAFETY: both formats are alive; the result is ours.
            let status = unsafe { (api.new)(&from, &to, &mut converter) };
            if status != 0 || converter.is_null() {
                return None;
            }
            // From here on `drop` disposes of it.
            let this = Decoder {
                api,
                converter,
                config: config.clone(),
                packets: Default::default(),
                scratch: vec![0; config.frames() * 2 * channels as usize],
            };
            let cookie = config.cookie();
            // SAFETY: the property is the bytes of `cookie`, which are copied.
            let status = unsafe {
                (api.set)(
                    converter,
                    code(b"dmgc"),
                    cookie.len() as u32,
                    cookie.as_ptr().cast(),
                )
            };
            (status == 0).then_some(this)
        }

        /// Adds the samples of the next packet to `out`: always as many as a
        /// packet has, so that times stay right. What is missing, as at the
        /// beginning or for damage, is silence. `false` if it is damaged.
        pub fn decode(&mut self, packet: &[u8], out: &mut Vec<i16>) -> bool {
            let channels = self.config.inner_channels();
            let mut frames = 0u32;
            let mut good = false;
            if (1..=MAX_PACKET).contains(&packet.len()) {
                self.packets.swap(0, 1);
                let [held, _] = &mut self.packets;
                held.clear();
                held.extend_from_slice(packet);
                let size = held.len() as u32;
                let mut feed = Feed {
                    data: held.as_ptr(),
                    size,
                    channels,
                    given: false,
                    packet: Packet {
                        start: 0,
                        frames: 0,
                        size,
                    },
                };
                // There is room for two packets.
                frames = (self.scratch.len() / channels as usize) as u32;
                let mut list = BufferList {
                    count: 1,
                    buffers: [Buffer {
                        channels,
                        size: frames * channels * 2,
                        data: self.scratch.as_mut_ptr().cast(),
                    }],
                };
                // SAFETY: the list names bytes within `scratch`; the feed
                // lives until this returns and its bytes until the call after
                // the next one.
                let status = unsafe {
                    (self.api.fill)(
                        self.converter,
                        input,
                        (&mut feed as *mut Feed).cast(),
                        &mut frames,
                        &mut list,
                        null::<Packet>().cast_mut(),
                    )
                };
                good = status == 0 || status == NO_MORE;
                if !good {
                    frames = 0;
                }
            }
            let whole = self.config.frames();
            // More than one packet would come only of a wrong description.
            let have = (frames as usize).min(whole);
            let silent = (whole - have) * self.config.channels() as usize;
            out.resize(out.len() + silent, 0);
            let used = have * channels as usize;
            let made = self.scratch.get(..used).unwrap_or_default();
            super::mix(made, channels as usize, out);
            good
        }
    }

    impl Drop for Decoder {
        fn drop(&mut self) {
            // SAFETY: open since `open`, and gone after this.
            unsafe { (self.api.dispose)(self.converter) };
        }
    }

    #[cfg(test)]
    mod layouts {
        use super::*;
        use std::mem::{offset_of, size_of};

        /// As the headers of the SDK have them on a machine of 64 bits.
        #[test]
        fn structs_are_those_of_c() {
            assert_eq!(size_of::<Format>(), 40);
            assert_eq!(offset_of!(BufferList, buffers), 8);
            assert_eq!(size_of::<BufferList>(), 24);
            assert_eq!(size_of::<Packet>(), 16);
            assert_eq!(offset_of!(Packet, frames), 8);
            assert_eq!(offset_of!(Packet, size), 12);
        }

        /// The sound of a sine is not checked, only that packets give what
        /// they have to and that damage is no harm.
        #[test]
        fn damage_is_silence_of_the_right_length() {
            let config = Config::parse(&[0x12, 0x10]).unwrap();
            let mut decoder = Decoder::open(&config).unwrap();
            let mut out = Vec::new();
            assert!(!decoder.decode(&[], &mut out));
            assert_eq!(out, vec![0; 2048]);
            for i in 0..64u8 {
                decoder.decode(&vec![i.wrapping_mul(37); 1 + usize::from(i)], &mut out);
            }
            assert_eq!(out.len(), 65 * 2048);
            assert!(!decoder.decode(&vec![0; MAX_PACKET + 1], &mut out));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(raw: &[u8]) -> Option<(Kind, u32, u32)> {
        Config::parse(raw).map(|c| (c.kind, c.rate, c.channels))
    }

    #[test]
    fn what_a_description_says() {
        assert_eq!(config(&[0x12, 0x10]), Some((Kind::Lc, 44100, 2)));
        // As ffmpeg writes it, saying that there is no replication.
        assert_eq!(
            config(&[0x12, 0x10, 0x56, 0xe5, 0]),
            Some((Kind::Lc, 44100, 2))
        );
        // As the encoder of the system writes HE-AAC: told afterwards.
        assert_eq!(
            config(&[0x13, 0x90, 0x56, 0xe5, 0xa0]),
            Some((Kind::He, 44100, 2))
        );
        // Told at once: object 5, 24 kHz, 2 channels, 48 kHz, object 2.
        assert_eq!(config(&[0x2b, 0x11, 0x88, 0]), Some((Kind::He, 48000, 2)));
        for bad in [&[][..], &[0x12], &[0xff; 20], &[0x0a, 0x10], &[0x12, 0x14]] {
            assert_eq!(config(bad), None, "{bad:?}");
        }
        assert_eq!(config(&[0x12; 65]), None);
        for a in 0..=255 {
            for b in 0..=255 {
                config(&[a, b]);
                config(&[a, b, 0x56, 0xe5, a, b]);
            }
        }
    }

    #[test]
    fn six_channels_become_two() {
        let mut out = Vec::new();
        mix(&[i16::MAX; 6], 6, &mut out);
        assert!(
            out.len() == 2 && out[0] > 32_000 && out[0] == out[1],
            "{out:?}"
        );
        out.clear();
        mix(&[1, 2, 3], 1, &mut out);
        assert_eq!(out, [1, 2, 3]);
    }

    #[test]
    fn the_cookie_tells_its_lengths() {
        let c = Config::parse(&[0x12, 0x10]).unwrap().cookie();
        assert_eq!(usize::from(c[1]), c.len() - 2);
        assert_eq!(&c[c.len() - 7..], [5, 2, 0x12, 0x10, 6, 1, 2]);
    }
}
