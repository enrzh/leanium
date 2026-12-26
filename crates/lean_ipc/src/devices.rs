//! Decoders and loudspeakers of a page in a process of its own, which can reach
//! neither: the browser starts the one and opens the other.
//!
//! A decoder is started with [`DecoderAct::Start`] and is there after
//! [`DecoderNews::Started`], or not, after [`DecoderNews::Refused`]. From then on the page speaks to it as the browser
//! does, see [`media`](crate::media): each of these messages is about
//! [`question`]`(decoder, number)`. After [`DecoderNews::Ended`] it is gone, and
//! after [`DecoderNews::Dismissed`] too, but then it may be started again.
//!
//! A loudspeaker gets samples of 16 bits, little-endian and interleaved, and
//! says how many frames it has played. The page sends no more than
//! [`AHEAD`] pieces of [`piece`] frames before that.

use crate::wire::{Fault, Reader, Writer};

/// Longest [`SpeakerAct::Samples`]: a tenth of a second at the highest rate.
pub const MAX_SAMPLES: usize = 38_400 * 4;
/// Pieces that a page may be ahead of what is played.
pub const AHEAD: u64 = 4;

/// Frames of one piece of sound at this rate, a tenth of a second.
pub fn piece(rate: f64) -> usize {
    (rate / 10.0).clamp(1024.0, 38_400.0) as usize
}

/// What a message is about: a decoder, and the number of the question to it.
/// `None` when the numbers are used up.
pub fn question(decoder: u32, number: u64) -> Option<u64> {
    u32::try_from(number).ok().map(|n| u64::from(decoder) << 32 | u64::from(n))
}

/// The decoder and the number again.
pub fn asked(about: u64) -> (u32, u64) {
    ((about >> 32) as u32, about & u64::from(u32::MAX))
}

/// What a page wants of a decoder, by [`question`]`(decoder, 0)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecoderAct {
    /// Start one: for pictures, films, sound or PDF files, as `lean_decode` numbers them.
    Start(u8),
    /// Nobody needs it any more.
    End,
}

/// What becomes of a decoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecoderNews {
    /// It is there.
    Started,
    /// It is gone, or there is none.
    Ended,
    /// The browser has ended it while it had nothing to do. A question that was
    /// on its way has not been looked at.
    Dismissed,
    /// There will be none.
    Refused(Refusal),
}

/// Why a decoder is not started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// There are none here.
    Unfit,
    /// The page has as many as it may have, or there are too many.
    Busy,
    /// Its process did not start.
    Lost,
}

/// What a page wants of a loudspeaker; `about` is its number.
#[derive(Clone, Debug, PartialEq)]
pub enum SpeakerAct {
    /// Open the output.
    Open {
        /// Samples per second.
        rate: f64,
        /// 1 or 2.
        channels: u32,
        /// How loud, from 0 to 1.
        volume: f32,
        /// How fast.
        speed: f32,
        /// The pitch stays at any speed.
        keeps_pitch: bool,
    },
    /// How loud from now on.
    Volume(f32),
    /// Play these after the others.
    Samples(Vec<u8>),
    /// Be silent at once.
    End,
}

/// What a loudspeaker says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeakerNews {
    /// It is open.
    Opened,
    /// So many frames have been played.
    Played(u64),
    /// It is gone, or there is none.
    Ended,
}

impl DecoderAct {
    /// Longest body.
    pub const MAX: usize = 2;

    pub(crate) fn write(&self, to: &mut Writer) {
        match self {
            DecoderAct::Start(what) => {
                to.bool(true);
                to.u8(*what);
            }
            DecoderAct::End => to.bool(false),
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<DecoderAct, Fault> {
        Ok(if from.bool()? { DecoderAct::Start(from.u8()?) } else { DecoderAct::End })
    }
}

impl DecoderNews {
    /// Longest body.
    pub const MAX: usize = 1;

    pub(crate) fn write(&self, to: &mut Writer) {
        to.u8(match self {
            DecoderNews::Ended => 0,
            DecoderNews::Started => 1,
            DecoderNews::Refused(Refusal::Unfit) => 2,
            DecoderNews::Refused(Refusal::Busy) => 3,
            DecoderNews::Refused(Refusal::Lost) => 4,
            DecoderNews::Dismissed => 5,
        });
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<DecoderNews, Fault> {
        Ok(match from.u8()? {
            0 => DecoderNews::Ended,
            1 => DecoderNews::Started,
            2 => DecoderNews::Refused(Refusal::Unfit),
            3 => DecoderNews::Refused(Refusal::Busy),
            4 => DecoderNews::Refused(Refusal::Lost),
            5 => DecoderNews::Dismissed,
            _ => return Err(Fault::Value("news of a decoder")),
        })
    }
}

impl SpeakerAct {
    /// Longest body.
    pub const MAX: usize = MAX_SAMPLES + 32;

    pub(crate) fn write(&self, to: &mut Writer) {
        match self {
            SpeakerAct::Open { rate, channels, volume, speed, keeps_pitch } => {
                to.u8(0);
                to.u64(rate.to_bits());
                to.u32(*channels);
                to.f32(*volume);
                to.f32(*speed);
                to.bool(*keeps_pitch);
            }
            SpeakerAct::Volume(volume) => {
                to.u8(1);
                to.f32(*volume);
            }
            SpeakerAct::Samples(bytes) => {
                to.u8(2);
                to.bytes(bytes);
            }
            SpeakerAct::End => to.u8(3),
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<SpeakerAct, Fault> {
        let volume = |v: f32| if (0.0..=1.0).contains(&v) { Ok(v) } else { Err(Fault::Value("volume")) };
        Ok(match from.u8()? {
            0 => {
                let (rate, channels) = (f64::from_bits(from.u64()?), from.u32()?);
                let (volume, speed) = (volume(from.f32()?)?, from.f32()?);
                // Not a number is in no range.
                if !(3000.0..=384_000.0).contains(&rate) || !(1..=2).contains(&channels) || !(0.0..=64.0).contains(&speed) {
                    return Err(Fault::Value("sound"));
                }
                SpeakerAct::Open { rate, channels, volume, speed, keeps_pitch: from.bool()? }
            }
            1 => SpeakerAct::Volume(volume(from.f32()?)?),
            2 => SpeakerAct::Samples(from.bytes(MAX_SAMPLES, "samples")?.to_vec()),
            3 => SpeakerAct::End,
            _ => return Err(Fault::Value("loudspeaker")),
        })
    }
}

impl SpeakerNews {
    /// Longest body.
    pub const MAX: usize = 9;

    pub(crate) fn write(&self, to: &mut Writer) {
        match self {
            SpeakerNews::Opened => to.u8(0),
            SpeakerNews::Played(frames) => {
                to.u8(1);
                to.u64(*frames);
            }
            SpeakerNews::Ended => to.u8(2),
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<SpeakerNews, Fault> {
        Ok(match from.u8()? {
            0 => SpeakerNews::Opened,
            1 => SpeakerNews::Played(from.u64()?),
            2 => SpeakerNews::Ended,
            _ => return Err(Fault::Value("news of a loudspeaker")),
        })
    }
}
