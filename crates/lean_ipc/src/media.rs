//! What the decoders of the system are given and give back: the messages of
//! [`Role::Media`](crate::Role).
//!
//! The browser asks one thing after the other, about a number that counts up,
//! and all that is said about it has this number.
//!
//! ```text
//! browser                               decoder process
//!   Picture, Data ... -------------->
//!            <------------------------   Piece ... | Nothing
//!
//!   Sound -------------------------->
//!            <------------------------   Want    any number of times, also
//!   Bytes --------------------------->           during Seek and Read
//!            <------------------------   Opened | Nothing
//!   Seek --------------------------->
//!            <------------------------   Done | Nothing
//!   Read --------------------------->
//!            <------------------------   Samples, none at the end
//!
//!   Packets ------------------------>
//!            <------------------------   Done | Nothing
//!   Packet ------------------------->
//!            <------------------------   Samples | Nothing
//!
//!   Film or Coded ------------------>
//!            <------------------------   Done | Nothing
//!   Frame, Data ... ---------------->
//!            <------------------------   Done | Nothing
//!   Draw --------------------------->
//!            <------------------------   Size, Piece ... | Nothing
//!   Forget -------------------------->   (no answer)
//!
//!   Paper, Data ... ---------------->
//!            <------------------------   Sheets | Locked | Nothing
//!   Sheet -------------------------->
//!            <------------------------   Piece ... | Nothing
//!   Words -------------------------->
//!            <------------------------   Words | Nothing
//!   Fields ------------------------->
//!            <------------------------   Fields
//!   Fill --------------------------->
//!            <------------------------   Revision | Nothing
//! ```
//!
//! `Fields` is only asked if `Sheets` says that there is a form. `Revision` is what comes after
//! the bytes of the file in a copy of it that has other values.
//!
//! How many bytes belong to `Data` is said before them. How many pixels a
//! picture has is what the browser has asked for, not what comes back.

use crate::frame::{Message, Rule};
use crate::wire::{Fault, Reader, Writer};
use crate::FIRST_OWN;

pub mod fields;

/// Names these messages in the greeting; change it with them.
pub const BUILD: u64 = 0x6465_636f_0008;
/// Longest [`Order::Data`] and [`News::Piece`].
pub const MAX_DATA: usize = 256 << 10;
/// Longest file of a picture.
pub const MAX_PICTURE: usize = 64 << 20;
/// Longest PDF file.
pub const MAX_PAPER: usize = 32 << 20;
/// Most pages of one that are told of.
pub const MAX_SHEETS: usize = 5000;
/// Longest side of a page, in points.
pub const MAX_SHEET_SIDE: f32 = 200_000.0;
/// Most pixels of a page that are drawn at once.
pub const MAX_SHEET_AREA: u64 = 1 << 24;
/// Most characters that are read on a page.
pub const MAX_LETTERS: usize = 1 << 16;
/// Most links of a page.
pub const MAX_LINKS: usize = 500;
/// Longest address of a link.
pub const MAX_ADDRESS: usize = 2048;
/// Longest compressed frame of a film.
pub const MAX_FRAME: usize = 16 << 20;
/// Most bytes of a sound file that are asked for at once.
pub const MAX_WANT: usize = 32 << 10;
/// Most frames of sound that are read at once.
pub const MAX_READ: u32 = 1 << 16;
/// Longest description of a sound in packets or of a film without parameter
/// sets, and longest packet of the sound.
pub const MAX_CONFIG: usize = 64 << 10;
/// See [`MAX_CONFIG`].
pub const MAX_PACKET: usize = 64 << 10;
/// Most parameter sets of each kind, and the longest.
pub const MAX_SETS: usize = 32;
/// See [`MAX_SETS`].
pub const MAX_SET: usize = 32 << 10;
/// Longest sound, in frames: at 48 kHz it takes most of a year.
const MAX_LENGTH: u64 = 1 << 40;

const PICTURE: u16 = FIRST_OWN + 96;
const SOUND: u16 = FIRST_OWN + 97;
const BYTES: u16 = FIRST_OWN + 98;
const SEEK: u16 = FIRST_OWN + 99;
const READ: u16 = FIRST_OWN + 100;
const FILM: u16 = FIRST_OWN + 101;
const FRAME: u16 = FIRST_OWN + 102;
const DRAW: u16 = FIRST_OWN + 103;
const FORGET: u16 = FIRST_OWN + 104;
const DATA: u16 = FIRST_OWN + 105;
const PACKETS: u16 = FIRST_OWN + 106;
const PACKET: u16 = FIRST_OWN + 107;
const PAPER: u16 = FIRST_OWN + 108;
const SHEET: u16 = FIRST_OWN + 109;
const CODED: u16 = FIRST_OWN + 110;
const FILL: u16 = FIRST_OWN + 113;
const REVISION: u16 = FIRST_OWN + 107;
const FIELDS: u16 = FIRST_OWN + 112;
const CONTROLS: u16 = FIRST_OWN + 106;
const READ_SHEET: u16 = FIRST_OWN + 111;

const NOTHING: u16 = FIRST_OWN + 96;
const DONE: u16 = FIRST_OWN + 97;
const WANT: u16 = FIRST_OWN + 98;
const OPENED: u16 = FIRST_OWN + 99;
const SAMPLES: u16 = FIRST_OWN + 100;
const SIZE: u16 = FIRST_OWN + 101;
const PIECE: u16 = FIRST_OWN + 102;
const SHEETS: u16 = FIRST_OWN + 103;
const LOCKED: u16 = FIRST_OWN + 104;
const WORDS: u16 = FIRST_OWN + 105;

/// What can be read on a page of a PDF file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Words {
    /// Its characters. The only control characters are line breaks.
    pub text: String,
    /// Where each of them is.
    pub boxes: Vec<Area>,
    /// Its links.
    pub links: Vec<Link>,
}

/// Left, top, right and bottom of something on a page as it is seen: 0 is one end of
/// it and `u16::MAX` the other.
pub type Area = [u16; 4];

/// A link on a page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// Where it is.
    pub area: Area,
    /// Where it leads.
    pub to: To,
}

/// Where a link leads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum To {
    /// To an address with `http` or `https`, or for another program.
    Web(String),
    /// To a page of the file, counted from 0. Whether there is such a page is not
    /// known here. If the file says a place on it, how far down that is: as in [`Area`].
    Sheet(u32, Option<u16>),
}

fn area(from: &mut Reader<'_>) -> Result<Area, Fault> {
    let area = [from.u16()?, from.u16()?, from.u16()?, from.u16()?];
    if area[0] <= area[2] && area[1] <= area[3] { Ok(area) } else { Err(Fault::Value("place on a page")) }
}

/// Whether this can be the address of a link: of the web, or what another program may open.
fn is_web(address: &str) -> bool {
    let begins = |s: &str| address.get(..s.len()).is_some_and(|a| a.eq_ignore_ascii_case(s));
    (begins("http://") || begins("https://") || lean_sys::outside_scheme(address).is_some()) && address.bytes().all(|b| b.is_ascii_graphic())
}

impl Words {
    fn write(&self, to: &mut Writer) {
        to.text(&self.text);
        to.list(&self.boxes, |to, area| area.iter().for_each(|v| to.u16(*v)));
        to.list(&self.links, |to, link| {
            link.area.iter().for_each(|v| to.u16(*v));
            match &link.to {
                To::Web(address) => {
                    to.bool(true);
                    to.text(address);
                }
                To::Sheet(number, down) => {
                    to.bool(false);
                    to.u32(*number);
                    to.bool(down.is_some());
                    to.u16(down.unwrap_or(0));
                }
            }
        });
    }

    fn read(from: &mut Reader<'_>) -> Result<Words, Fault> {
        let text = from.text(4 * MAX_LETTERS, "text of a page")?.to_owned();
        let boxes = from.list(MAX_LETTERS, "characters", area)?;
        if text.chars().count() != boxes.len() || text.chars().any(|c| c.is_control() && c != '\n') {
            return Err(Fault::Value("text of a page"));
        }
        let links = from.list(MAX_LINKS, "links", |from| {
            let area = area(from)?;
            let to = match from.bool()? {
                true => To::Web(from.text(MAX_ADDRESS, "address")?.to_owned()),
                false => {
                    let (number, has, down) = (from.u32()?, from.bool()?, from.u16()?);
                    To::Sheet(number, has.then_some(down))
                }
            };
            if matches!(&to, To::Web(address) if !is_web(address)) {
                return Err(Fault::Value("address"));
            }
            Ok(Link { area, to })
        })?;
        Ok(Words { text, boxes, links })
    }
}

/// What a film is coded in that needs no parameter sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FilmCodec {
    /// By the system.
    Vp9 = 0,
    /// By the system.
    Av1 = 1,
    /// By the decoder of `lean_decode`.
    Vp8 = 2,
    /// HEVC with hvcC.
    Hevc = 3,
}

/// From the browser. All go the same lane, so that they stay in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Order {
    /// Draw the AVIF picture that follows at this size, if it has no more than
    /// `most` pixels.
    Picture {
        /// In pixels.
        width: u32,
        /// In pixels.
        height: u32,
        /// Pixels of the file.
        most: u64,
        /// Bytes that follow.
        length: u32,
    },
    /// Open a sound file with so many bytes.
    Sound(u64),
    /// The bytes of the file that were wanted; fewer if there are no more.
    Bytes(Vec<u8>),
    /// Go to this frame of the sound.
    Seek(u64),
    /// Decode so many frames of the sound.
    Read(u32),
    /// Open a sound that comes in packets, by the number of its codec
    /// (`lean_sys::aac::Codec`) and with its description.
    Packets(u8, Vec<u8>),
    /// Decode the next one.
    Packet(Vec<u8>),
    /// Open a film in H.264.
    Film {
        /// Its sequence parameter sets.
        sps: Vec<Vec<u8>>,
        /// Its picture parameter sets.
        pps: Vec<Vec<u8>>,
        /// Bytes of the length in front of each NAL unit.
        prefix: u8,
        /// Of the pictures that come out.
        width: u32,
        /// Of the pictures that come out.
        height: u32,
    },
    /// Open a film that needs no parameter sets.
    Coded {
        /// In what.
        codec: FilmCodec,
        /// What the file says about it.
        config: Vec<u8>,
        /// Of the pictures that come out.
        width: u32,
        /// Of the pictures that come out.
        height: u32,
    },
    /// Decode the frame that follows, with so many bytes, and keep its picture
    /// under the number that this is about.
    Frame(u32),
    /// The pixels of the picture with this number.
    Draw(u64),
    /// Nobody wants the picture with this number any more.
    Forget(u64),
    /// Open the PDF file that follows, with so many bytes.
    Paper(u32),
    /// Draw a part of one of its pages.
    Sheet {
        /// Counted from 0.
        number: u32,
        /// The size of the whole page in pixels, as the bits of an `f32`.
        page: [u32; 2],
        /// Where its upper left corner is in the picture, in the same way.
        corner: [u32; 2],
        /// The size of the picture.
        size: [u32; 2],
    },
    /// Read the text of one of its pages, counted from 0.
    Words(u32),
    /// Tell the fields of its form.
    Fields,
    /// Make a copy with these values, one for each field that was told.
    Fill(Vec<String>),
    /// Bytes of a picture, a frame or a PDF file.
    Data(Vec<u8>),
}

fn sets(from: &mut Reader<'_>) -> Result<Vec<Vec<u8>>, Fault> {
    from.list(MAX_SETS, "parameter sets", |r| r.bytes(MAX_SET, "parameter set").map(<[u8]>::to_vec))
}

impl Message for Order {
    fn kind(&self) -> u16 {
        match self {
            Order::Picture { .. } => PICTURE,
            Order::Sound(_) => SOUND,
            Order::Bytes(_) => BYTES,
            Order::Seek(_) => SEEK,
            Order::Read(_) => READ,
            Order::Packets(..) => PACKETS,
            Order::Packet(_) => PACKET,
            Order::Film { .. } => FILM,
            Order::Coded { .. } => CODED,
            Order::Frame(_) => FRAME,
            Order::Draw(_) => DRAW,
            Order::Forget(_) => FORGET,
            Order::Paper(_) => PAPER,
            Order::Sheet { .. } => SHEET,
            Order::Fill(_) => FILL,
            Order::Fields => FIELDS,
            Order::Words(_) => READ_SHEET,
            Order::Data(_) => DATA,
        }
    }

    fn write(&self, to: &mut Writer) {
        match self {
            Order::Fill(values) => to.list(values, |w, v| w.text(v)),
            Order::Fields => (),
            Order::Picture { width, height, most, length } => {
                to.u32(*width);
                to.u32(*height);
                to.u64(*most);
                to.u32(*length);
            }
            Order::Sound(v) | Order::Seek(v) | Order::Draw(v) | Order::Forget(v) => to.u64(*v),
            Order::Read(v) | Order::Frame(v) | Order::Paper(v) | Order::Words(v) => to.u32(*v),
            Order::Sheet { number, page, corner, size } => {
                to.u32(*number);
                [page, corner, size].into_iter().flatten().for_each(|v| to.u32(*v));
            }
            Order::Film { sps, pps, prefix, width, height } => {
                to.list(sps, |to, set| to.bytes(set));
                to.list(pps, |to, set| to.bytes(set));
                to.u8(*prefix);
                to.u32(*width);
                to.u32(*height);
            }
            Order::Coded { codec, config, width, height } => {
                to.u8(*codec as u8);
                to.bytes(config);
                to.u32(*width);
                to.u32(*height);
            }
            Order::Packets(codec, config) => {
                to.u8(*codec);
                to.bytes(config);
            }
            Order::Bytes(bytes) | Order::Data(bytes) | Order::Packet(bytes) => to.bytes(bytes),
        }
    }

    fn rule(kind: u16) -> Option<Rule> {
        Some(Rule::bulk(match kind {
            FILL => fields::REVISION,
            FIELDS => 0,
            PICTURE => 20,
            SOUND | SEEK | DRAW | FORGET => 8,
            READ | FRAME | PAPER | READ_SHEET => 4,
            SHEET => 28,
            BYTES => 4 + MAX_WANT,
            FILM => 2 * (4 + MAX_SETS * (4 + MAX_SET)) + 9,
            DATA => 4 + MAX_DATA,
            PACKETS => 5 + MAX_CONFIG,
            CODED => 13 + MAX_CONFIG,
            PACKET => 4 + MAX_PACKET,
            _ => return None,
        }))
    }

    fn read(kind: u16, from: &mut Reader<'_>) -> Result<Self, Fault> {
        let up_to = |v: u32, most: usize, what| if v as usize <= most { Ok(v) } else { Err(Fault::Long(what)) };
        Ok(match kind {
            PICTURE => Order::Picture {
                width: from.u32()?,
                height: from.u32()?,
                most: from.u64()?,
                length: up_to(from.u32()?, MAX_PICTURE, "picture")?,
            },
            SOUND => Order::Sound(from.u64()?),
            BYTES => Order::Bytes(from.bytes(MAX_WANT, "bytes")?.to_vec()),
            SEEK => Order::Seek(from.u64()?),
            READ => Order::Read(up_to(from.u32()?, MAX_READ as usize, "samples")?),
            FILM => Order::Film { sps: sets(from)?, pps: sets(from)?, prefix: from.u8()?, width: from.u32()?, height: from.u32()? },
            CODED => Order::Coded {
                codec: match from.u8()? {
                    0 => FilmCodec::Vp9,
                    1 => FilmCodec::Av1,
                    2 => FilmCodec::Vp8,
                    3 => FilmCodec::Hevc,
                    _ => return Err(Fault::Value("codec")),
                },
                config: from.bytes(MAX_CONFIG, "description")?.to_vec(),
                width: from.u32()?,
                height: from.u32()?,
            },
            FRAME => Order::Frame(up_to(from.u32()?, MAX_FRAME, "frame")?),
            PAPER => Order::Paper(up_to(from.u32()?, MAX_PAPER, "file")?),
            SHEET => {
                let number = from.u32()?;
                let mut pair = || Ok::<_, Fault>([from.u32()?, from.u32()?]);
                Order::Sheet { number, page: pair()?, corner: pair()?, size: pair()? }
            }
            FILL => Order::Fill(from.list(fields::COUNT, "values", |r| Ok(r.text(fields::BYTES, "value")?.to_owned()))?),
            FIELDS => Order::Fields,
            READ_SHEET => Order::Words(from.u32()?),
            DRAW => Order::Draw(from.u64()?),
            FORGET => Order::Forget(from.u64()?),
            DATA => Order::Data(from.bytes(MAX_DATA, "data")?.to_vec()),
            PACKETS => Order::Packets(from.u8()?, from.bytes(MAX_CONFIG, "description")?.to_vec()),
            PACKET => Order::Packet(from.bytes(MAX_PACKET, "packet")?.to_vec()),
            _ => return Err(Fault::Kind(kind)),
        })
    }
}

/// From the decoder process.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    /// It cannot be decoded.
    Nothing,
    /// It is done.
    Done,
    /// Asks for bytes of the sound file.
    Want {
        /// The first.
        at: u64,
        /// How many.
        length: u32,
    },
    /// The sound file is open.
    Opened {
        /// Samples per second.
        rate: f64,
        /// 1 or 2.
        channels: u32,
        /// Its length.
        frames: u64,
    },
    /// Samples of 16 bits, little-endian, interleaved.
    Samples(Vec<u8>),
    /// The size of the picture that follows.
    Size(u32, u32),
    /// Its pixels: RGBA, row by row.
    Piece(Vec<u8>),
    /// The PDF file is open.
    Sheets {
        /// How many pages it says it has.
        all: u32,
        /// The width and the height of the first ones in points, up to
        /// [`MAX_SHEETS`].
        sizes: Vec<(f32, f32)>,
        /// Whether it has a form.
        form: bool,
    },
    /// The PDF file wants a password.
    Locked,
    /// What is on the page.
    Words(Words),
    /// The fields of the form, in the order in which one goes through them.
    Fields(fields::Notes, Vec<fields::Field>),
    /// What a copy with other values has after the bytes of the file.
    Revision(Vec<u8>),
}

impl Message for News {
    fn kind(&self) -> u16 {
        match self {
            News::Nothing => NOTHING,
            News::Done => DONE,
            News::Want { .. } => WANT,
            News::Opened { .. } => OPENED,
            News::Samples(_) => SAMPLES,
            News::Size(..) => SIZE,
            News::Piece(_) => PIECE,
            News::Sheets { .. } => SHEETS,
            News::Locked => LOCKED,
            News::Revision(_) => REVISION,
            News::Fields(..) => CONTROLS,
            News::Words(_) => WORDS,
        }
    }

    fn write(&self, to: &mut Writer) {
        match self {
            News::Nothing | News::Done | News::Locked => {}
            News::Revision(bytes) => to.bytes(bytes),
            News::Fields(notes, items) => {
                notes.write(to);
                to.list(items, |w, v| v.write(w));
            }
            News::Words(words) => words.write(to),
            News::Sheets { all, sizes, form } => {
                to.bool(*form);
                to.u32(*all);
                to.list(sizes, |to, (width, height)| {
                    to.u32(width.to_bits());
                    to.u32(height.to_bits());
                });
            }
            News::Want { at, length } => {
                to.u64(*at);
                to.u32(*length);
            }
            News::Opened { rate, channels, frames } => {
                to.u64(rate.to_bits());
                to.u32(*channels);
                to.u64(*frames);
            }
            News::Size(width, height) => {
                to.u32(*width);
                to.u32(*height);
            }
            News::Samples(bytes) | News::Piece(bytes) => to.bytes(bytes),
        }
    }

    fn rule(kind: u16) -> Option<Rule> {
        Some(Rule::bulk(match kind {
            NOTHING | DONE | LOCKED => 0,
            SHEETS => 9 + 8 * MAX_SHEETS,
            REVISION => 4 + fields::REVISION,
            CONTROLS => 8 + fields::BUDGET,
            WORDS => 12 + 12 * MAX_LETTERS + MAX_LINKS * (13 + MAX_ADDRESS),
            WANT => 12,
            OPENED => 20,
            SAMPLES => 4 + MAX_READ as usize * 4,
            SIZE => 8,
            PIECE => 4 + MAX_DATA,
            _ => return None,
        }))
    }

    fn read(kind: u16, from: &mut Reader<'_>) -> Result<Self, Fault> {
        Ok(match kind {
            NOTHING => News::Nothing,
            DONE => News::Done,
            LOCKED => News::Locked,
            REVISION => News::Revision(from.bytes(fields::REVISION, "revision")?.to_vec()),
            CONTROLS => News::Fields(fields::Notes::read(from)?, from.list(fields::COUNT, "fields", fields::Field::read)?),
            WORDS => News::Words(Words::read(from)?),
            SHEETS => {
                let form = from.bool()?;
                let all = from.u32()?;
                let sizes = from.list(MAX_SHEETS, "pages", |r| Ok((f32::from_bits(r.u32()?), f32::from_bits(r.u32()?))))?;
                // Not a number is no side.
                let side = |v: f32| v > 0.0 && v <= MAX_SHEET_SIDE;
                if sizes.is_empty() || sizes.len() > all as usize || !sizes.iter().all(|s| side(s.0) && side(s.1)) {
                    return Err(Fault::Value("pages"));
                }
                News::Sheets { all, sizes, form }
            }
            WANT => {
                let (at, length) = (from.u64()?, from.u32()?);
                if length == 0 || length as usize > MAX_WANT {
                    return Err(Fault::Value("wanted bytes"));
                }
                News::Want { at, length }
            }
            OPENED => {
                let (rate, channels, frames) = (f64::from_bits(from.u64()?), from.u32()?, from.u64()?);
                // Not a number is in no range.
                if !(3000.0..=384_000.0).contains(&rate) || !(1..=2).contains(&channels) || !(1..=MAX_LENGTH).contains(&frames) {
                    return Err(Fault::Value("sound"));
                }
                News::Opened { rate, channels, frames }
            }
            SAMPLES => News::Samples(from.bytes(MAX_READ as usize * 4, "samples")?.to_vec()),
            SIZE => News::Size(from.u32()?, from.u32()?),
            PIECE => {
                let bytes = from.bytes(MAX_DATA, "piece")?;
                // Else one could go on without end.
                if bytes.is_empty() {
                    return Err(Fault::Value("empty piece"));
                }
                News::Piece(bytes.to_vec())
            }
            _ => return Err(Fault::Kind(kind)),
        })
    }
}
