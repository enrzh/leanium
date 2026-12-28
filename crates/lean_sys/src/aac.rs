//! AAC, MP3, Opus and Vorbis, packet by packet, through AudioToolbox on macOS: for
//! sound that does not come as a file that the system reads, as in Media Source
//! Extensions and in WebM. As in
//! [`audio`](crate::audio), the framework is opened when it is first asked for.
//! Elsewhere nothing can be opened.
//!
//! What a page says about its sound is read here first ([`Config::parse`]) and
//! only what is known goes on to the system, in a description made here. Any
//! process may do that; a [`Decoder`] is only for one behind
//! [`confine_decoder`](crate::confine_decoder), all others use `lean_decode`.

#[cfg(target_os = "macos")]
pub use mac::{Decoder, OpusEncoder};
#[cfg(not(target_os = "macos"))]
pub use none::{Decoder, OpusEncoder};

/// The longest description of AAC that is looked at.
const MAX_AAC: usize = 64;
/// The longest description of all: that of Vorbis has tables.
pub const MAX_CONFIG: usize = 64 << 10;
/// The longest packet. One of AAC has at most 6144 bits for each of its
/// channels, and usual ones of the others have less.
pub const MAX_PACKET: usize = 64 << 10;
/// The most frames that a packet gives: two blocks of Vorbis of the largest
/// kind, or 120 ms of Opus.
pub const MAX_FRAMES: usize = 8192;

/// The codecs, as they are named between processes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Codec {
    /// By an `AudioSpecificConfig`.
    Aac = 0,
    /// By an `OpusHead` (RFC 7845, 5.1).
    Opus = 1,
    /// By its three headers, as Matroska keeps them.
    Vorbis = 2,
    /// MPEG Layer III, described by a frame header.
    Mp3 = 3,
}

impl Codec {
    /// By its number.
    pub fn of(number: u8) -> Option<Codec> {
        [Codec::Aac, Codec::Opus, Codec::Vorbis, Codec::Mp3]
            .into_iter()
            .find(|c| *c as u8 == number)
    }
}

/// Whether the system decodes Vorbis. No header says since when: it was tried on
/// macOS 27.2, and does so from 27 on. Read from a file, as a page in its fence
/// cannot ask the sound service.
pub fn decodes_vorbis() -> bool {
    static KNOWN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *KNOWN.get_or_init(|| macos().is_some_and(|v| v >= 27))
}

/// The version of macOS, the first number of it.
pub(crate) fn macos() -> Option<u32> {
    let told = "/System/Library/CoreServices/SystemVersion.plist";
    std::fs::read_to_string(told).ok().filter(|_| cfg!(target_os = "macos")).and_then(|t| major(&t))
}

/// The first number of the version of the system.
fn major(plist: &str) -> Option<u32> {
    let (_, rest) = plist.split_once("<key>ProductVersion</key>")?;
    let (_, rest) = rest.split_once("<string>")?;
    rest.split(['.', '<']).next()?.trim().parse().ok()
}

/// The kinds that are decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Low complexity.
    Lc,
    /// With spectral band replication.
    He,
    /// And with parametric stereo.
    HeV2,
    Opus,
    Vorbis,
    Mp3,
}

/// What a page says about its sound: for AAC an `AudioSpecificConfig` (ISO/IEC
/// 14496-3, 1.6.2.1), see [`Codec`] for the others.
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
pub(crate) struct Bits<'a> {
    pub data: &'a [u8],
    pub at: usize,
}

impl Bits<'_> {
    pub fn take(&mut self, n: usize) -> Option<u32> {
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
    /// The description of a sound of this codec, `None` for what is damaged or
    /// not decoded here.
    pub fn of(codec: Codec, raw: &[u8]) -> Option<Config> {
        match codec {
            Codec::Mp3 => Self::mp3(raw).map(|p| p.0),
            Codec::Aac => Config::parse(raw),
            Codec::Opus => Config::opus(raw),
            Codec::Vorbis => Config::vorbis(raw),
        }
    }

    /// MPEG-1, 2 or 2.5 Layer III. Return the complete packet size, including padding.
    pub fn mp3(header: &[u8]) -> Option<(Self, usize)> {
        let &[sync, flags, info, mode] = header.first_chunk::<4>()?;
        let version = (flags >> 3) & 3;
        if sync != 255 || flags & 0xe6 != 0xe2 || version == 1 || info >> 4 == 0 || mode & 3 == 2 {
            return None;
        }
        let rates = if version == 3 {
            [
                0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
            ]
        } else {
            [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160]
        };
        let kbps: u32 = *rates.get(usize::from(info >> 4))?;
        let rate =
            *[44100u32, 48000, 32000].get(usize::from(info >> 2 & 3))? >> (3 - version).min(2);
        let size =
            (if version == 3 { 144000 } else { 72000 }) * kbps / rate + u32::from(info >> 1 & 1);
        let channels = if mode >> 6 == 3 { 1 } else { 2 };
        // Bitrate, padding and stereo coding may change on every packet.
        let raw = vec![
            255,
            flags | 1,
            (info & 12) | 0x80,
            if channels == 1 { 192 } else { 0 },
        ];
        Some((
            Self {
                kind: Kind::Mp3,
                rate,
                channels,
                raw,
            },
            size as usize,
        ))
    }

    /// Of Opus, which always gives 48000 frames in a second.
    fn opus(raw: &[u8]) -> Option<Config> {
        let channels = u32::from(*raw.get(9)?);
        let mapped = 21 + channels as usize;
        let len = match (raw.get(18)?, channels) {
            (0, 1 | 2) => 19,
            (1, 1..=8) => mapped,
            _ => return None,
        };
        if !raw.starts_with(b"OpusHead") || *raw.get(8)? > 15 {
            return None;
        }
        Some(Config {
            kind: Kind::Opus,
            rate: 48000,
            channels,
            raw: raw.get(..len)?.to_vec(),
        })
    }

    /// Of Vorbis: the number of headers less one, the lengths of the first two,
    /// and all three.
    fn vorbis(raw: &[u8]) -> Option<Config> {
        if raw.len() > MAX_CONFIG || *raw.first()? != 2 {
            return None;
        }
        let mut at = 1;
        let mut lengths = [0; 2];
        for length in &mut lengths {
            loop {
                let byte = *raw.get(at)?;
                at += 1;
                *length += usize::from(byte);
                if byte != 255 {
                    break;
                }
            }
        }
        let first = raw.get(at..at.checked_add(lengths[0])?)?;
        let third = raw.get(at.checked_add(lengths[0])?.checked_add(lengths[1])?..)?;
        if first.len() != 30 || !first.starts_with(b"\x01vorbis\0\0\0\0") {
            return None;
        }
        let channels = u32::from(*first.get(11)?);
        let rate = u32::from_le_bytes(first.get(12..16)?.try_into().ok()?);
        let blocks = *first.get(28)?;
        let (short, long) = (blocks & 15, blocks >> 4);
        let good = (1..=8).contains(&channels)
            && (6000..=192_000).contains(&rate)
            && 6 <= short
            && short <= long
            && long <= 13
            && third.starts_with(b"\x05vorbis");
        good.then(|| Config {
            kind: Kind::Vorbis,
            rate,
            channels,
            raw: raw.to_vec(),
        })
    }

    /// Of AAC: `None` for what is damaged or no AAC that is decoded here.
    pub fn parse(raw: &[u8]) -> Option<Config> {
        if raw.len() > MAX_AAC {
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

    /// Which codec it is of.
    pub fn codec(&self) -> Codec {
        match self.kind {
            Kind::Mp3 => Codec::Mp3,
            Kind::Opus => Codec::Opus,
            Kind::Vorbis => Codec::Vorbis,
            _ => Codec::Aac,
        }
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

    /// Frames that a packet gives, by the packet itself; `None` for Vorbis,
    /// where they depend on the one before.
    pub fn frames(&self, packet: &[u8]) -> Option<usize> {
        match self.kind {
            Kind::Mp3 => Some(if self.rate > 24000 { 1152 } else { 576 }),
            Kind::Lc => Some(1024),
            Kind::He | Kind::HeV2 => Some(2048),
            // For damage what most of them have.
            Kind::Opus => Some(opus_frames(packet).unwrap_or(960)),
            Kind::Vorbis => None,
        }
    }

    /// An `ES_Descriptor` (ISO/IEC 14496-1, 7.2.6.5) around the description:
    /// the form in which the system wants it.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn cookie(&self) -> Vec<u8> {
        if self.codec() != Codec::Aac {
            return self.raw.clone();
        }
        // At most MAX_AAC bytes, so every length fits in seven bits.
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

/// Frames of a packet of Opus, by its first two bytes (RFC 6716, 3.1).
pub(crate) fn opus_frames(packet: &[u8]) -> Option<usize> {
    let first = *packet.first()?;
    let each = match first >> 3 {
        n @ 0..=11 => [480, 960, 1920, 2880][usize::from(n & 3)],
        n @ 12..=15 => [480, 960][usize::from(n & 1)],
        n => 120 << (n & 3),
    };
    let count = match first & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => usize::from(packet.get(1)? & 63),
    };
    (1..=5760).contains(&(each * count)).then_some(each * count)
}

/// Where the left, right, centre, left rear and right rear channel are, if there
/// are any.
type Places = [Option<usize>; 5];

/// The order of AAC: centre, left, right, left and right behind, ...; and of the
/// other two: left, centre, right, left and right behind, ...
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn places(kind: Kind, channels: usize) -> Places {
    let behind = |at| (channels >= 5).then_some(at);
    match (kind, channels) {
        (Kind::Opus | Kind::Vorbis, 4) => [Some(0), Some(1), None, Some(2), Some(3)],
        (Kind::Opus | Kind::Vorbis, _) => [Some(0), Some(2), Some(1), behind(3), behind(4)],
        _ => [Some(1), Some(2), Some(0), behind(3), behind(4)],
    }
}

/// Brings `channels` of `from` to one or two in `to`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn mix(from: &[i16], channels: usize, places: Places, to: &mut Vec<i16>) {
    if channels <= 2 {
        return to.extend_from_slice(from);
    }
    let [left, right, centre, left_rear, right_rear] = places;
    for frame in from.chunks_exact(channels) {
        let at = |i: Option<usize>| i.and_then(|i| frame.get(i)).map_or(0.0, |&s| f32::from(s));
        let side = |front, behind| {
            // Together never more than the loudest one could be.
            ((at(front) + 0.707 * at(centre) + 0.707 * at(behind)) / 2.414) as i16
        };
        to.extend([side(left, left_rear), side(right, right_rear)]);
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

    /// No encoder either.
    pub struct OpusEncoder(std::convert::Infallible);

    impl OpusEncoder {
        /// Samples that make a packet.
        pub const FRAMES: usize = 960;
        /// Always `None`.
        pub fn open() -> Option<OpusEncoder> {
            None
        }
        /// No stereo encoder either.
        pub fn stereo(_webm: bool) -> Option<Self> {
            None
        }
        /// No AAC encoder either.
        pub fn aac() -> Option<Self> {
            None
        }
        /// Bits in a second.
        pub fn set_rate(&mut self, _bits: u32) -> bool {
            match self.0 {}
        }
        /// The next packet.
        pub fn encode(&mut self, _samples: &[f32]) -> Option<Vec<u8>> {
            match self.0 {}
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{c_char, c_void, CStr};
    use std::ptr::{null, null_mut};
    use std::sync::OnceLock;

    use super::{Config, Kind, MAX_FRAMES, MAX_PACKET};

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
                    Kind::Mp3 => code(b".mp3"),
                    Kind::Lc => code(b"aac "),
                    Kind::He => code(b"aach"),
                    Kind::HeV2 => code(b"aacp"),
                    Kind::Opus => code(b"opus"),
                    Kind::Vorbis => code(b"vorb"),
                },
                // Told only if all have the same: then the system refuses
                // others.
                frames_per_packet: match config.kind {
                    Kind::Mp3 => config.frames(&[])? as u32,
                    Kind::Lc => 1024,
                    Kind::He | Kind::HeV2 => 2048,
                    Kind::Opus | Kind::Vorbis => 0,
                },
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
            let most = match config.kind {
                Kind::Vorbis => MAX_FRAMES,
                Kind::Opus => 5760,
                _ => 2048,
            };
            // From here on `drop` disposes of it.
            let this = Decoder {
                api,
                converter,
                config: config.clone(),
                packets: Default::default(),
                scratch: vec![0; 2 * MAX_FRAMES.min(most) * channels as usize],
            };
            if config.kind == Kind::Mp3 {
                return Some(this);
            }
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

        /// Adds the samples of the next packet to `out`: always as many as
        /// [`Config::frames`] says, so that times stay right. What is missing,
        /// as at the beginning or for damage, is silence. `false` if it is
        /// damaged.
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
            let frames = frames as usize;
            let whole = self.config.frames(packet).unwrap_or(frames);
            // More than one packet would come only of a wrong description.
            let have = frames.min(whole).min(MAX_FRAMES);
            let whole = whole.min(MAX_FRAMES);
            let silent = (whole - have) * self.config.channels() as usize;
            out.resize(out.len() + silent, 0);
            let used = have * channels as usize;
            let made = self.scratch.get(..used).unwrap_or_default();
            let channels = channels as usize;
            super::mix(
                made,
                channels,
                super::places(self.config.kind, channels),
                out,
            );
            good
        }
    }

    impl Drop for Decoder {
        fn drop(&mut self) {
            // SAFETY: open since `open`, and gone after this.
            unsafe { (self.api.dispose)(self.converter) };
        }
    }

    /// Makes 48 kHz packets of Opus, or AAC-LC for MP4 recordings.
    pub struct OpusEncoder {
        frames: usize,
        channels: u32,
        api: &'static Api,
        converter: Handle,
        /// Of the last two calls, as for the decoder.
        samples: [Vec<f32>; 2],
        scratch: Vec<u8>,
    }

    // SAFETY: a converter belongs to no thread, and is used by one at a time as all here takes `&mut`.
    unsafe impl Send for OpusEncoder {}

    unsafe extern "C" fn sound(
        _converter: Handle,
        count: *mut u32,
        list: *mut BufferList,
        _packets: *mut *mut Packet,
        user: *mut c_void,
    ) -> Status {
        // SAFETY: as for `input`; a packet of plain samples is one frame, and all of them are given.
        unsafe {
            let feed = &mut *user.cast::<Feed>();
            let buffer = &mut (*list).buffers[0];
            if feed.given {
                *count = 0;
                (buffer.size, buffer.data) = (0, null_mut());
                return NO_MORE;
            }
            feed.given = true;
            *count = feed.size / (4 * feed.channels);
            (*list).count = 1;
            (buffer.channels, buffer.size, buffer.data) =
                (feed.channels, feed.size, feed.data.cast_mut().cast());
        }
        0
    }

    impl OpusEncoder {
        /// Samples that make a packet.
        pub const FRAMES: usize = 960;

        /// `None` if the system has none.
        pub fn open() -> Option<OpusEncoder> {
            Self::packet_encoder(code(b"opus"), Self::FRAMES, 1)
        }

        /// MPEG-4 AAC-LC, 1024 samples per packet.
        pub fn aac() -> Option<Self> {
            Self::packet_encoder(code(b"aac "), 1024, 1)
        }

        /// Two interleaved channels of Opus for WebM or AAC-LC for MP4.
        pub fn stereo(webm: bool) -> Option<Self> {
            if webm {
                Self::packet_encoder(code(b"opus"), Self::FRAMES, 2)
            } else {
                Self::packet_encoder(code(b"aac "), 1024, 2)
            }
        }

        fn packet_encoder(id: u32, frames: usize, channels: u32) -> Option<Self> {
            let api = api()?;
            // Native floats, packed.
            let from = Format {
                rate: 48000.0,
                id: code(b"lpcm"),
                flags: 1 | 8,
                bytes_per_packet: 4 * channels,
                frames_per_packet: 1,
                bytes_per_frame: 4 * channels,
                channels,
                bits: 32,
                reserved: 0,
            };
            let to = Format {
                rate: 48000.0,
                id,
                frames_per_packet: frames as u32,
                channels,
                ..Format::default()
            };
            let mut converter = null_mut();
            // SAFETY: both formats are alive; the result is ours.
            let status = unsafe { (api.new)(&from, &to, &mut converter) };
            (status == 0 && !converter.is_null()).then(|| OpusEncoder {
                frames,
                channels,
                api,
                converter,
                samples: Default::default(),
                scratch: vec![0; 4096],
            })
        }

        /// Bits in a second from now on. `false` if the system does not take that.
        pub fn set_rate(&mut self, bits: u32) -> bool {
            // SAFETY: the property is a number of 32 bits, which is copied.
            unsafe { (self.api.set)(self.converter, code(b"brat"), 4, (&bits as *const u32).cast()) == 0 }
        }

        /// The next packet of 960 (Opus) or 1024 (AAC) samples. `None` if there is none yet, as at the beginning.
        pub fn encode(&mut self, samples: &[f32]) -> Option<Vec<u8>> {
            if samples.len() != self.frames * self.channels as usize {
                return None;
            }
            self.samples.swap(0, 1);
            let [held, _] = &mut self.samples;
            held.clear();
            held.extend_from_slice(samples);
            let size = (held.len() * 4) as u32;
            let mut feed = Feed {
                data: held.as_ptr().cast(),
                size,
                channels: self.channels,
                given: false,
                packet: Packet {
                    start: 0,
                    frames: 0,
                    size: 0,
                },
            };
            let mut list = BufferList {
                count: 1,
                buffers: [Buffer {
                    channels: self.channels,
                    size: self.scratch.len() as u32,
                    data: self.scratch.as_mut_ptr().cast(),
                }],
            };
            let mut packets = 1u32;
            let mut packet = Packet { start: 0, frames: 0, size: 0 };
            // SAFETY: the list names bytes within `scratch`; there is room for one description, as `packets`
            // says; the feed lives until this returns and its samples until the call after the next one.
            let status = unsafe {
                (self.api.fill)(self.converter, sound, (&mut feed as *mut Feed).cast(), &mut packets, &mut list, &mut packet)
            };
            if status != 0 && status != NO_MORE || packets == 0 {
                return None;
            }
            let start = usize::try_from(packet.start).ok()?;
            let made = self.scratch.get(start..start.checked_add(packet.size as usize)?)?;
            (!made.is_empty()).then(|| made.to_vec())
        }
    }

    impl Drop for OpusEncoder {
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

        #[test]
        fn recorder_aac_packets() {
            let mut encoder = OpusEncoder::aac().unwrap();
            assert!(encoder.encode(&[0.0; 960]).is_none());
            let mut decoder = Decoder::open(&Config::parse(&[0x11, 0x88]).unwrap()).unwrap();
            let mut out = Vec::new();
            for _ in 0..16 {
                if let Some(packet) = encoder.encode(&[0.0; 1024]) {
                    assert!(decoder.decode(&packet, &mut out));
                }
            }
            assert!(out.len() >= 10 * 1024);
        }

        /// A tone goes in, and comes out as loud.
        #[test]
        fn opus_there_and_back() {
            let mut encoder = OpusEncoder::open().unwrap();
            assert!(encoder.set_rate(32000));
            let mut decoder = Decoder::open(&Config::of(super::super::Codec::Opus, b"OpusHead\x01\x01\0\0\x80\xbb\0\0\0\0\0").unwrap()).unwrap();
            let (mut out, mut bytes, mut packets) = (Vec::new(), 0, 0);
            for i in 0..50 {
                let samples: Vec<f32> = (0..960).map(|n| ((i * 960 + n) as f32 * 440.0 * std::f32::consts::TAU / 48000.0).sin() * 0.5).collect();
                if let Some(packet) = encoder.encode(&samples) {
                    assert_eq!(super::super::opus_frames(&packet), Some(960));
                    (bytes, packets) = (bytes + packet.len(), packets + 1);
                    decoder.decode(&packet, &mut out);
                }
            }
            assert!(packets >= 48 && bytes < 8000, "{packets} {bytes}");
            assert_eq!(out.len(), packets * 960);
            let last = &out[out.len() - 9600..];
            let power = (last.iter().map(|s| (f64::from(*s) / 32768.0).powi(2)).sum::<f64>() / last.len() as f64).sqrt();
            assert!((0.25..0.45).contains(&power), "{power}");
            assert!(encoder.encode(&[0.0; 3]).is_none());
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
        mix(&[i16::MAX; 6], 6, places(Kind::Lc, 6), &mut out);
        assert!(
            out.len() == 2 && out[0] > 32_000 && out[0] == out[1],
            "{out:?}"
        );
        out.clear();
        mix(&[1, 2, 3], 1, places(Kind::Lc, 1), &mut out);
        assert_eq!(out, [1, 2, 3]);
        // Left alone, in the order of Opus and in that of AAC.
        for (kind, frame) in [(Kind::Opus, [2414, 0, 0]), (Kind::Lc, [0, 2414, 0])] {
            out.clear();
            mix(&frame, 3, places(kind, 3), &mut out);
            assert!(out[0].abs_diff(1000) < 2 && out[1] == 0, "{out:?}");
        }
    }

    #[test]
    fn opus_and_vorbis() {
        let head = b"OpusHead\x01\x02\x38\x01\x80\xbb\0\0\0\0\0";
        let config = Config::of(Codec::Opus, head).unwrap();
        assert_eq!((config.rate(), config.channels()), (48000, 2));
        assert_eq!(config.codec(), Codec::Opus);
        assert_eq!(config.cookie(), head);
        for i in 0..head.len() {
            assert!(Config::of(Codec::Opus, &head[..i]).is_none());
            for flip in 0..=255 {
                let mut bad = head.to_vec();
                bad[i] ^= flip;
                Config::of(Codec::Opus, &bad);
            }
        }
        // 20 ms, twice 20 ms, 3 of 2.5 ms, and damage.
        let frames = |packet: &[u8]| config.frames(packet).unwrap();
        assert_eq!(frames(&[0x78]), 960);
        assert_eq!(frames(&[0x79]), 1920);
        assert_eq!(frames(&[0xe3, 3]), 360);
        assert_eq!((frames(&[]), frames(&[0x1b, 63])), (960, 960));

        let mut vorbis = vec![2, 30, 8];
        vorbis.extend(b"\x01vorbis\0\0\0\0\x02\x44\xac\0\0");
        vorbis.extend([0; 12]);
        vorbis.extend([0xb8, 1]);
        vorbis.extend(b"\x03vorbis\0\x05vorbis and tables");
        let config = Config::of(Codec::Vorbis, &vorbis).unwrap();
        assert_eq!((config.rate(), config.channels()), (44100, 2));
        assert_eq!(config.frames(&[0]), None);
        for i in 0..vorbis.len() {
            Config::of(Codec::Vorbis, &vorbis[..i]);
            for flip in 0..=255 {
                let mut bad = vorbis.clone();
                bad[i] ^= flip;
                Config::of(Codec::Vorbis, &bad);
            }
        }
    }

    #[test]
    fn the_version_of_the_system() {
        let plist = "<key>ProductVersion</key>\n\t<string>27.2.1</string>";
        assert_eq!(major(plist), Some(27));
        assert_eq!(major("<key>ProductVersion</key>"), None);
    }

    #[test]
    fn mp3_packets() {
        for (h, size, rate, frames) in [
            ([255, 251, 144, 0], 417, 44100, 1152),
            ([255, 243, 130, 192], 209, 22050, 576),
            ([255, 227, 128, 0], 417, 11025, 576),
        ] {
            let (c, n) = Config::mp3(&h).unwrap();
            assert_eq!((n, c.rate(), c.frames(&[])), (size, rate, Some(frames)));
            assert_eq!(Config::of(c.codec(), c.raw()), Some(c));
        }
        assert!(Config::mp3(&[255, 251, 252, 0]).is_none());
    }

    #[test]
    fn the_cookie_tells_its_lengths() {
        let c = Config::parse(&[0x12, 0x10]).unwrap().cookie();
        assert_eq!(usize::from(c[1]), c.len() - 2);
        assert_eq!(&c[c.len() - 7..], [5, 2, 0x12, 0x10, 6, 1, 2]);
    }
}
