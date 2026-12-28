//! Cameras, microphones, the shared screen and video calls of a page in a process of its own. That has no devices and no
//! network, and no encoders either: tracks and connections are at the browser, where they work as those of a page
//! without a process of its own. The page has only what script sees of them.
//!
//! What is said is about a *studio*, by a number of the page process: all that one document has, from
//! [`StudioAct::Begin`] to [`StudioAct::End`]. Tracks and connections in it have the numbers that script gave them.
//! Only the lines of sound have numbers of their own.
//!
//! Sound and pictures of a track come while the page has said [`StudioAct::Want`]. Pictures are in memory that both see and
//! only the browser writes ([`StudioNews::Sheet`]), in [`SLOTS`] places: one is used again after [`StudioAct::Taken`].
//! So a page that is slow gets fewer pictures, and nobody waits for it.

use crate::call::Word;
use crate::wire::{Fault, Reader, Writer};

/// Places for pictures of a track.
pub const SLOTS: usize = 2;
/// Most samples in one message.
pub const MAX_SAMPLES: usize = 9600;
/// Longest side of a picture.
pub const MAX_SIDE: u32 = 8192;
/// Longest name of a device or a medium.
pub const MAX_NAME: usize = 1024;
/// Most devices in a list, and qualities of a medium.
pub const MAX_DEVICES: usize = 64;
/// See [`MAX_DEVICES`].
pub const MAX_LIMITS: usize = 8;

/// The size of pictures, 0 for any, and how many come in a second.
pub type Shape = (u32, u32, f32);

/// A device as a page may know it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Device {
    /// Whether it hears.
    pub sound: bool,
    /// Its number for this origin.
    pub id: String,
    /// Its name.
    pub label: String,
    /// What it belongs to.
    pub group: String,
}

/// How a quality of a medium is sent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Limit {
    /// Its name.
    pub name: String,
    /// It is sent.
    pub active: bool,
    /// Most bits in a second, 0 for any.
    pub bits: u32,
    /// A picture is made smaller by this.
    pub scale: f32,
    /// Most pictures in a second, 0 for any.
    pub rate: f32,
}

/// What a page wants.
#[derive(Clone, Debug, PartialEq)]
pub enum StudioAct {
    /// A document has something for the first time.
    Begin {
        /// Its number.
        document: u32,
    },
    /// It is gone.
    End,
    /// Which devices are there? With a number for the answer.
    Devices(u32),
    /// Turn a device on.
    Open {
        /// The new track.
        track: u32,
        /// A microphone.
        sound: bool,
        /// The screen, and no camera.
        screen: bool,
        /// The number of the device, or empty.
        device: String,
        /// No other one will do.
        exact: bool,
        /// Its pictures.
        shape: Shape,
        /// Without echo and noise.
        clean: bool,
    },
    /// Another track of the same.
    Copy {
        /// That one.
        from: u32,
        /// The new one.
        to: u32,
    },
    /// Without, it is silent or black.
    Enable(u32, bool),
    /// Other pictures.
    Shape(u32, Shape),
    /// Nobody needs the track any more.
    Stop(u32),
    /// Whether what it carries is wanted here.
    Want(u32, bool),
    /// The track, place and publication number of a picture just read.
    Taken(u32, u8, u64),
    /// Open a connection.
    Call {
        /// Its number.
        call: u32,
        /// Only by servers that pass on.
        relayed: bool,
    },
    /// Script says something to it.
    Say(u32, Word),
    /// A track of what the other side will send.
    Receive {
        /// The connection.
        call: u32,
        /// The medium.
        line: u32,
        /// Whether it is sound.
        sound: bool,
        /// The new track.
        track: u32,
    },
    /// How a medium is sent from now on.
    Wire {
        /// The connection.
        call: u32,
        /// The medium.
        line: u32,
        /// Its name in the descriptions.
        mid: String,
        /// What is sent, 0 for nothing.
        track: u32,
        /// What comes is wanted.
        receives: bool,
        /// Its qualities.
        limits: Vec<Limit>,
    },
    /// Nobody needs the connection any more.
    Close(u32),
    /// Sound that is to be heard soon. This and the next two are about a line.
    Line,
    /// Samples for it, at a volume.
    Sound(f32, Vec<f32>),
    /// Nothing more comes.
    Hush,
}

/// What becomes of it.
#[derive(Clone, Debug, PartialEq)]
pub enum StudioNews {
    /// The answer to [`StudioAct::Devices`].
    Devices(u32, Vec<Device>),
    /// The device of a track is on.
    Open(u32, Device),
    /// It is not, for one of the reasons that both sides have in a list.
    Failed(u32, u8),
    /// Nothing more comes of a track.
    Ended(u32),
    /// Nothing comes for now, or something again.
    Muted(u32, bool),
    /// The size of its pictures.
    Size(u32, u32, u32),
    /// Samples of a track.
    Sound(u32, Vec<f32>),
    /// Memory for its pictures, with an open file. So many bytes are for each place.
    Sheet(u32, u32),
    /// A picture is there: the track, the place, width, height and publication number.
    Picture(u32, u8, u32, u32, u64),
    /// A connection says something.
    Said(u32, Word),
}

fn name(from: &mut Reader<'_>) -> Result<String, Fault> {
    from.text(MAX_NAME, "name in a studio").map(str::to_owned)
}

fn shape_out(to: &mut Writer, shape: Shape) {
    to.u32(shape.0);
    to.u32(shape.1);
    to.f32(shape.2);
}

fn shape_in(from: &mut Reader<'_>) -> Result<Shape, Fault> {
    Ok((from.u32()?, from.u32()?, from.f32()?.clamp(0.0, 1000.0)))
}

fn samples_out(to: &mut Writer, samples: &[f32]) {
    to.bytes(&samples.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>());
}

fn samples_in(from: &mut Reader<'_>) -> Result<Vec<f32>, Fault> {
    let bytes = from.bytes(MAX_SAMPLES * 4, "samples")?;
    let (all, []) = bytes.as_chunks::<4>() else { return Err(Fault::Value("half a sample")) };
    // Whatever it is, it is a sound.
    Ok(all.iter().map(|b| f32::from_le_bytes(*b)).map(|s| if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 }).collect())
}

fn device_out(to: &mut Writer, device: &Device) {
    to.bool(device.sound);
    [&device.id, &device.label, &device.group].into_iter().for_each(|t| to.text(&t[..t.floor_char_boundary(MAX_NAME)]));
}

fn device_in(from: &mut Reader<'_>) -> Result<Device, Fault> {
    Ok(Device { sound: from.bool()?, id: name(from)?, label: name(from)?, group: name(from)? })
}

impl StudioAct {
    /// Longest body.
    pub const MAX: usize = Word::MAX + 16;

    pub(crate) fn write(&self, to: &mut Writer) {
        match self {
            StudioAct::Begin { document } => {
                to.u8(0);
                to.u32(*document);
            }
            StudioAct::End => to.u8(1),
            StudioAct::Devices(number) => {
                to.u8(2);
                to.u32(*number);
            }
            StudioAct::Open { track, sound, screen, device, exact, shape, clean } => {
                to.u8(3);
                to.u32(*track);
                [*sound, *screen, *exact, *clean].into_iter().for_each(|b| to.bool(b));
                to.text(device);
                shape_out(to, *shape);
            }
            StudioAct::Copy { from, to: new } => {
                to.u8(4);
                to.u32(*from);
                to.u32(*new);
            }
            StudioAct::Enable(track, on) => {
                to.u8(5);
                to.u32(*track);
                to.bool(*on);
            }
            StudioAct::Shape(track, shape) => {
                to.u8(6);
                to.u32(*track);
                shape_out(to, *shape);
            }
            StudioAct::Stop(track) => {
                to.u8(7);
                to.u32(*track);
            }
            StudioAct::Want(track, on) => {
                to.u8(8);
                to.u32(*track);
                to.bool(*on);
            }
            StudioAct::Taken(track, slot, serial) => {
                to.u8(9);
                to.u32(*track);
                to.u8(*slot);
                to.u64(*serial);
            }
            StudioAct::Call { call, relayed } => {
                to.u8(10);
                to.u32(*call);
                to.bool(*relayed);
            }
            StudioAct::Say(call, word) => {
                to.u8(11);
                to.u32(*call);
                word.write_into(to);
            }
            StudioAct::Receive { call, line, sound, track } => {
                to.u8(12);
                [*call, *line, *track].into_iter().for_each(|n| to.u32(n));
                to.bool(*sound);
            }
            StudioAct::Wire { call, line, mid, track, receives, limits } => {
                to.u8(13);
                [*call, *line, *track].into_iter().for_each(|n| to.u32(n));
                to.text(mid);
                to.bool(*receives);
                to.list(limits, |to, l| {
                    to.text(&l.name);
                    to.bool(l.active);
                    to.u32(l.bits);
                    to.f32(l.scale);
                    to.f32(l.rate);
                });
            }
            StudioAct::Close(call) => {
                to.u8(14);
                to.u32(*call);
            }
            StudioAct::Line => to.u8(15),
            StudioAct::Sound(volume, samples) => {
                to.u8(16);
                to.f32(*volume);
                samples_out(to, samples);
            }
            StudioAct::Hush => to.u8(17),
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<StudioAct, Fault> {
        Ok(match from.u8()? {
            0 => StudioAct::Begin { document: from.u32()? },
            1 => StudioAct::End,
            2 => StudioAct::Devices(from.u32()?),
            3 => {
                let track = from.u32()?;
                let (sound, screen, exact, clean) = (from.bool()?, from.bool()?, from.bool()?, from.bool()?);
                StudioAct::Open { track, sound, screen, device: name(from)?, exact, shape: shape_in(from)?, clean }
            }
            4 => StudioAct::Copy { from: from.u32()?, to: from.u32()? },
            5 => StudioAct::Enable(from.u32()?, from.bool()?),
            6 => StudioAct::Shape(from.u32()?, shape_in(from)?),
            7 => StudioAct::Stop(from.u32()?),
            8 => StudioAct::Want(from.u32()?, from.bool()?),
            9 => StudioAct::Taken(from.u32()?, from.u8()?, from.u64()?),
            10 => StudioAct::Call { call: from.u32()?, relayed: from.bool()? },
            11 => StudioAct::Say(from.u32()?, Word::read_from(from)?),
            12 => {
                let (call, line, track) = (from.u32()?, from.u32()?, from.u32()?);
                StudioAct::Receive { call, line, sound: from.bool()?, track }
            }
            13 => {
                let (call, line, track) = (from.u32()?, from.u32()?, from.u32()?);
                let (mid, receives) = (name(from)?, from.bool()?);
                let limits = from.list(MAX_LIMITS, "qualities", |from| {
                    Ok(Limit { name: name(from)?, active: from.bool()?, bits: from.u32()?, scale: from.f32()?, rate: from.f32()? })
                })?;
                StudioAct::Wire { call, line, mid, track, receives, limits }
            }
            14 => StudioAct::Close(from.u32()?),
            15 => StudioAct::Line,
            16 => StudioAct::Sound(from.f32()?.clamp(0.0, 1.0), samples_in(from)?),
            17 => StudioAct::Hush,
            _ => return Err(Fault::Value("act in a studio")),
        })
    }
}

impl StudioNews {
    /// Longest body.
    pub const MAX: usize = Word::MAX + 16;

    /// Whether a file comes with it.
    pub(crate) fn has_file(&self) -> bool {
        matches!(self, StudioNews::Sheet(..))
    }

    pub(crate) fn write(&self, to: &mut Writer) {
        match self {
            StudioNews::Devices(number, all) => {
                to.u8(0);
                to.u32(*number);
                to.list(all, device_out);
            }
            StudioNews::Open(track, device) => {
                to.u8(1);
                to.u32(*track);
                device_out(to, device);
            }
            StudioNews::Failed(track, why) => {
                to.u8(2);
                to.u32(*track);
                to.u8(*why);
            }
            StudioNews::Ended(track) => {
                to.u8(3);
                to.u32(*track);
            }
            StudioNews::Muted(track, on) => {
                to.u8(4);
                to.u32(*track);
                to.bool(*on);
            }
            StudioNews::Size(track, width, height) => {
                to.u8(5);
                [*track, *width, *height].into_iter().for_each(|n| to.u32(n));
            }
            StudioNews::Sound(track, samples) => {
                to.u8(6);
                to.u32(*track);
                samples_out(to, samples);
            }
            // The only one of its kind.
            StudioNews::Sheet(track, each) => {
                to.u32(*track);
                to.u32(*each);
            }
            StudioNews::Picture(track, slot, width, height, serial) => {
                to.u8(7);
                to.u32(*track);
                to.u8(*slot);
                to.u32(*width);
                to.u32(*height);
                to.u64(*serial);
            }
            StudioNews::Said(call, word) => {
                to.u8(8);
                to.u32(*call);
                word.write_into(to);
            }
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<StudioNews, Fault> {
        Ok(match from.u8()? {
            0 => StudioNews::Devices(from.u32()?, from.list(MAX_DEVICES, "devices", device_in)?),
            1 => StudioNews::Open(from.u32()?, device_in(from)?),
            2 => StudioNews::Failed(from.u32()?, from.u8()?),
            3 => StudioNews::Ended(from.u32()?),
            4 => StudioNews::Muted(from.u32()?, from.bool()?),
            5 => StudioNews::Size(from.u32()?, from.u32()?, from.u32()?),
            6 => StudioNews::Sound(from.u32()?, samples_in(from)?),
            7 => {
                let (track, slot, width, height) = (from.u32()?, from.u8()?, from.u32()?, from.u32()?);
                if usize::from(slot) >= SLOTS || !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
                    return Err(Fault::Value("picture of a track"));
                }
                StudioNews::Picture(track, slot, width, height, from.u64()?)
            }
            8 => StudioNews::Said(from.u32()?, Word::read_from(from)?),
            _ => return Err(Fault::Value("news of a studio")),
        })
    }

    pub(crate) fn read_sheet(from: &mut Reader<'_>) -> Result<StudioNews, Fault> {
        Ok(StudioNews::Sheet(from.u32()?, from.u32()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_of_it_comes_back_as_it_was() {
        let word = Word { what: 7, numbers: vec![3], texts: vec!["a".into()], bytes: vec![1] };
        let limit = Limit { name: "h".into(), active: true, bits: 9, scale: 2.0, rate: 30.0 };
        let acts = [
            StudioAct::Begin { document: 1 },
            StudioAct::End,
            StudioAct::Devices(4),
            StudioAct::Open { track: 1, sound: false, screen: true, device: "d".into(), exact: false, shape: (640, 0, 30.0), clean: true },
            StudioAct::Copy { from: 1, to: 2 },
            StudioAct::Enable(1, false),
            StudioAct::Shape(1, (1, 2, 3.0)),
            StudioAct::Stop(1),
            StudioAct::Want(1, true),
            StudioAct::Taken(1, 1, u64::MAX),
            StudioAct::Call { call: 1, relayed: true },
            StudioAct::Say(1, word.clone()),
            StudioAct::Receive { call: 1, line: 2, sound: true, track: 3 },
            StudioAct::Wire { call: 1, line: 2, mid: "0".into(), track: 3, receives: true, limits: vec![limit] },
            StudioAct::Close(1),
            StudioAct::Line,
            StudioAct::Sound(0.5, vec![0.25, -1.0]),
            StudioAct::Hush,
        ];
        for act in acts {
            let mut to = Writer::default();
            act.write(&mut to);
            let bytes = to.finish();
            assert_eq!(StudioAct::read(&mut Reader::new(&bytes)), Ok(act));
            (0..bytes.len()).for_each(|cut| assert!(StudioAct::read(&mut Reader::new(&bytes[..cut])).is_err()));
        }
        let device = Device { sound: true, id: "i".into(), label: "l".into(), group: "g".into() };
        let news = [
            StudioNews::Devices(1, vec![device.clone()]),
            StudioNews::Open(1, device),
            StudioNews::Failed(1, 2),
            StudioNews::Ended(1),
            StudioNews::Muted(1, true),
            StudioNews::Size(1, 2, 3),
            StudioNews::Sound(1, vec![0.5]),
            StudioNews::Picture(1, 1, 640, 480, u64::MAX),
            StudioNews::Said(1, word),
        ];
        for news in news {
            let mut to = Writer::default();
            news.write(&mut to);
            assert_eq!(StudioNews::read(&mut Reader::new(&to.finish())), Ok(news));
        }
    }

    #[test]
    fn samples_are_sound_whatever_they_are() {
        let mut to = Writer::default();
        samples_out(&mut to, &[f32::NAN, f32::INFINITY, 7.0, -7.0]);
        assert_eq!(samples_in(&mut Reader::new(&to.finish())), Ok(vec![0.0, 0.0, 1.0, -1.0]));
    }
}
