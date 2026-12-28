//! What the pictures of a film are coded in, and what the system has to be told
//! of it. H.264 brings its parameter sets with the file. VP9 and AV1 say all in
//! front of a key picture, which is read here: only what is known goes on to the
//! system, in a description made here, and a film may change its size on the way.

use crate::aac::Bits;

/// How the pictures of a track are coded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Coding {
    /// H.264, in NAL units.
    Avc {
        /// Bytes of the length in front of each NAL unit.
        length: u8,
        /// The sequence parameter sets.
        sps: Vec<Vec<u8>>,
        /// The picture parameter sets.
        pps: Vec<Vec<u8>>,
    },
    /// HEVC with a complete hvcC configuration record.
    Hevc(Vec<u8>),
    /// VP9, in frames or superframes.
    Vp9,
    /// AV1, in temporal units. With the `av1C` record of the file, which may be
    /// empty: it is only needed if the pictures do not say the same.
    Av1(Vec<u8>),
    /// VP8. The system does not take it: `lean_decode` has a decoder of its own.
    Vp8,
}

/// A kind of film that only some machines decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    /// VP9.
    Vp9,
    /// AV1.
    Av1,
    /// HEVC.
    Hevc,
}

/// By what the colours are made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) enum Matrix {
    Bt601,
    Bt709,
    Bt2020,
}

impl Matrix {
    /// By the number of ISO/IEC 23091-2; `None` leaves it to the system.
    fn of(number: u32) -> Option<Matrix> {
        match number {
            1 => Some(Matrix::Bt709),
            5 | 6 => Some(Matrix::Bt601),
            9 => Some(Matrix::Bt2020),
            _ => None,
        }
    }
}

/// What the system is told of VP9 or AV1.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) struct Format {
    pub width: u32,
    pub height: u32,
    /// A `vpcC` or `av1C` record.
    pub record: Vec<u8>,
    pub matrix: Option<Matrix>,
}

/// What a sample says about its format.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) enum Told {
    /// Nothing: it goes on as before.
    Nothing,
    New(Format),
    /// It is of a kind that is not decoded.
    Unfit,
}

/// Of a VP9 frame (the "uncompressed header" of its bitstream, 6.2).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn vp9(frame: &[u8]) -> Told {
    vp9_header(frame).unwrap_or(Told::Nothing)
}

fn vp9_header(frame: &[u8]) -> Option<Told> {
    let mut bits = Bits { data: frame, at: 0 };
    if bits.take(2)? != 2 {
        return None;
    }
    let profile = bits.take(1)? | bits.take(1)? << 1;
    if profile == 3 && bits.take(1)? != 0 {
        return None;
    }
    // An old picture once more, or one that builds on others.
    if bits.take(1)? == 1 || bits.take(1)? == 1 {
        return None;
    }
    bits.take(2)?;
    if bits.take(24)? != 0x49_8342 {
        return None;
    }
    // Only 4:2:0.
    if profile != 0 && profile != 2 {
        return Some(Told::Unfit);
    }
    let depth = match profile {
        2 if bits.take(1)? == 1 => 12,
        2 => 10,
        _ => 8,
    };
    let space = bits.take(3)?;
    if space == 7 {
        return Some(Told::Unfit);
    }
    let full = bits.take(1)? as u8;
    let width = bits.take(16)? + 1;
    let height = bits.take(16)? + 1;
    let matrix = match space {
        1 | 3 => 6,
        2 => 1,
        4 => 7,
        5 => 9,
        _ => 2,
    };
    // Version 1, no flags; the level is not checked by the system. The primaries
    // and the curve are not told.
    let mut record = vec![1, 0, 0, 0, profile as u8, 51];
    record.extend([depth << 4 | 1 << 1 | full, 2, 2, matrix, 0, 0]);
    Some(Told::New(Format {
        width,
        height,
        record,
        matrix: Matrix::of(matrix.into()),
    }))
}

/// Units of a temporal unit that are looked at.
const MAX_UNITS: usize = 64;

/// Of an AV1 temporal unit, or of what follows the first four bytes of an
/// `av1C` record.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn av1(mut data: &[u8]) -> Told {
    for _ in 0..MAX_UNITS {
        let Some((kind, body, rest)) = unit(data) else {
            break;
        };
        if kind == 1 {
            return sequence(body).unwrap_or(Told::Nothing);
        }
        data = rest;
    }
    Told::Nothing
}

/// The first open bitstream unit: its kind, its content, and what follows.
fn unit(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let head = *data.first()?;
    let mut at = 1 + usize::from(head >> 2 & 1);
    if head & 0x80 != 0 {
        return None;
    }
    let kind = head >> 3 & 15;
    if head & 2 == 0 {
        return Some((kind, data.get(at..)?, &[]));
    }
    let mut size = 0usize;
    for i in 0..5 {
        let byte = *data.get(at)?;
        at += 1;
        size |= usize::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            let end = at.checked_add(size)?;
            return Some((kind, data.get(at..end)?, data.get(end..)?));
        }
    }
    None
}

/// Of a sequence header (AV1, 5.5).
fn sequence(body: &[u8]) -> Option<Told> {
    let mut bits = Bits { data: body, at: 0 };
    let profile = bits.take(3)?;
    bits.take(1)?;
    let reduced = bits.take(1)? == 1;
    let (mut level, mut tier) = (0, 0);
    if reduced {
        level = bits.take(5)?;
    } else {
        let mut delay = None;
        if bits.take(1)? == 1 {
            bits.take(64)?;
            if bits.take(1)? == 1 {
                // A number with as many bits as there are zeros before it.
                let mut zeros = 0;
                while bits.take(1)? == 0 {
                    zeros += 1;
                    if zeros >= 32 {
                        return None;
                    }
                }
                bits.take(zeros)?;
            }
            if bits.take(1)? == 1 {
                delay = Some(bits.take(5)? as usize + 1);
                bits.take(32 + 10)?;
            }
        }
        let shown_later = bits.take(1)? == 1;
        for i in 0..=bits.take(5)? {
            bits.take(12)?;
            let own = bits.take(5)?;
            let high = if own > 7 { bits.take(1)? } else { 0 };
            if i == 0 {
                (level, tier) = (own, high);
            }
            if let Some(n) = delay {
                if bits.take(1)? == 1 {
                    bits.take(2 * n + 1)?;
                }
            }
            if shown_later && bits.take(1)? == 1 {
                bits.take(4)?;
            }
        }
    }
    let (wide, high) = (bits.take(4)? as usize + 1, bits.take(4)? as usize + 1);
    let width = bits.take(wide)? + 1;
    let height = bits.take(high)? + 1;
    if !reduced && bits.take(1)? == 1 {
        bits.take(7)?;
    }
    bits.take(3)?;
    if !reduced {
        bits.take(4)?;
        let ordered = bits.take(1)? == 1;
        if ordered {
            bits.take(2)?;
        }
        // Tools for what is on a screen: by each picture, or for all.
        let screen = bits.take(1)? == 1 || bits.take(1)? == 1;
        if screen && bits.take(1)? == 0 {
            bits.take(1)?;
        }
        if ordered {
            bits.take(3)?;
        }
    }
    bits.take(3)?;
    // Colours. Only the main profile: 4:2:0 or grey, 8 or 10 bits.
    if profile != 0 {
        return Some(Told::Unfit);
    }
    let deep = bits.take(1)? as u8;
    let grey = bits.take(1)? as u8;
    let mut matrix = 2;
    if bits.take(1)? == 1 {
        bits.take(16)?;
        matrix = bits.take(8)?;
    }
    if matrix == 0 {
        return Some(Told::Unfit);
    }
    bits.take(1)?;
    let place = if grey == 0 { bits.take(2)? as u8 } else { 0 };

    let mut record = vec![0x81, level as u8, 0, 0];
    record[2] = (tier as u8) << 7 | deep << 6 | grey << 4 | 0b1100 | place;
    // The header once more, with its length.
    record.push(1 << 3 | 2);
    let mut left = body.len();
    while left > 0x7f {
        record.push(left as u8 | 0x80);
        left >>= 7;
    }
    record.push(left as u8);
    record.extend_from_slice(body);
    Some(Told::New(Format {
        width,
        height,
        record,
        matrix: Matrix::of(matrix),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sequence header of a picture of 640 by 360, as an `av1C` record.
    const AV1: &[u8] = &[
        0x81, 0x01, 0x0c, 0, 0x0a, 0x0c, 0x02, 0, 0, 0x0d, 0x66, 0x27, 0xfb, 0x38, 0x05, 0xf0, 0,
        0x80,
    ];

    #[test]
    fn a_sequence_header_becomes_the_same_record() {
        let Told::New(format) = av1(&AV1[4..]) else {
            panic!("nothing")
        };
        assert_eq!(
            (format.width, format.height, format.matrix),
            (640, 360, None)
        );
        assert_eq!(format.record, AV1);
        // After a delimiter, and not for another unit.
        assert_eq!(av1(&[&[0x12, 0], &AV1[4..]].concat()), Told::New(format));
        assert_eq!(av1(&[0x12, 0, 0x32, 1, 0]), Told::Nothing);
    }

    /// A key picture of profile 0: 640 by 360 in the colours of BT.709.
    fn key() -> Vec<u8> {
        let mut bits = String::from("10" /* mark */);
        bits += "00" /* profile */;
        bits += "0" /* not an old one */;
        bits += "0" /* key */;
        bits += "10" /* shown */;
        bits += &format!("{:024b}{:03b}0{:016b}{:016b}", 0x49_8342, 2, 639, 359);
        bits += "0000";
        let bytes = bits.as_bytes().chunks(8);
        bytes
            .map(|b| b.iter().fold(0, |v, b| v << 1 | (b - b'0')))
            .collect()
    }

    #[test]
    fn what_a_key_picture_says() {
        let Told::New(format) = vp9(&key()) else {
            panic!("nothing")
        };
        assert_eq!((format.width, format.height), (640, 360));
        assert_eq!(format.matrix, Some(Matrix::Bt709));
        assert_eq!(format.record, [1, 0, 0, 0, 0, 51, 0x82, 2, 2, 1, 0, 0]);
        let mut other = key();
        other[0] |= 0b100;
        assert_eq!(vp9(&other), Told::Nothing, "it is no key picture");
        let mut other = key();
        other[0] |= 0b10_0000;
        assert_eq!(vp9(&other), Told::Unfit, "profile 1");
    }

    #[test]
    fn damage_never_panics() {
        for good in [&AV1[4..], &key()] {
            for i in 0..good.len() {
                for flip in 0..=255 {
                    let mut data = good.to_vec();
                    data[i] ^= flip;
                    (av1(&data), vp9(&data));
                }
                (av1(&good[..i]), vp9(&good[..i]));
            }
        }
    }
}
