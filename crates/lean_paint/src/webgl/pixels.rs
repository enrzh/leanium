//! Pixels that script gives to textures and reads from what was drawn.

use lean_sys::metal::Pixels;

use super::formats::Format;
use super::names::*;

/// How pixels lie in memory, and what `pixelStorei` wants to happen on the way.
#[derive(Clone, Copy, Debug)]
pub struct Unpack {
    pub alignment: u32,
    /// Pixels in a row and rows in a picture, if they are not as many as are taken.
    pub row: u32,
    pub rows: u32,
    /// Pixels, rows and pictures that are left out before.
    pub skip: [u32; 3],
    pub flip: bool,
    pub premultiply: bool,
}

impl Unpack {
    pub const PLAIN: Unpack = Unpack { alignment: 4, row: 0, rows: 0, skip: [0; 3], flip: false, premultiply: false };
}

/// Bytes of a pixel, or `None` if the two do not go together.
pub fn size_of(format: u32, kind: u32) -> Option<usize> {
    let parts = match format {
        RGBA | RGBA_INTEGER => 4,
        RGB | RGB_INTEGER => 3,
        RG | RG_INTEGER | LUMINANCE_ALPHA => 2,
        RED | RED_INTEGER | LUMINANCE | ALPHA | DEPTH_COMPONENT => 1,
        DEPTH_STENCIL => return matches!(kind, UNSIGNED_INT_24_8).then_some(4),
        _ => return None,
    };
    Some(match kind {
        UNSIGNED_BYTE | BYTE => parts,
        UNSIGNED_SHORT | SHORT | HALF_FLOAT | HALF_FLOAT_OES => parts * 2,
        UNSIGNED_INT | INT | FLOAT => parts * 4,
        UNSIGNED_SHORT_5_6_5 if parts == 3 => 2,
        UNSIGNED_SHORT_4_4_4_4 | UNSIGNED_SHORT_5_5_5_1 if parts == 4 => 2,
        UNSIGNED_INT_2_10_10_10_REV if parts == 4 => 4,
        UNSIGNED_INT_10F_11F_11F_REV | UNSIGNED_INT_5_9_9_9_REV if parts == 3 => 4,
        _ => return None,
    })
}

/// Bytes from one row to the next, from one picture to the next, before the first pixel, and in all.
pub(super) fn layout(size: usize, [w, h, d]: [usize; 3], how: &Unpack, deep: bool) -> Option<(usize, usize, usize, usize)> {
    let in_row = if how.row > 0 { how.row as usize } else { w };
    let stride = in_row.checked_mul(size)?.checked_next_multiple_of(how.alignment.max(1) as usize)?;
    let rows = if how.rows > 0 { how.rows as usize } else { h };
    let picture = stride.checked_mul(rows)?;
    let [x, y, z] = how.skip.map(|v| v as usize);
    if x.checked_add(w)? > in_row || (deep && y.checked_add(h)? > rows) { return None; }
    let start = z.checked_mul(picture)?.checked_add(y.checked_mul(stride)?)?.checked_add(x.checked_mul(size)?)?;
    let last = picture.checked_mul(d.checked_sub(1)?)?.checked_add(stride.checked_mul(h.checked_sub(1)?)?)?;
    Some((stride, picture, start, start.checked_add(last)?.checked_add(w.checked_mul(size)?)?))
}

/// The number of a half float.
pub fn from_half(v: u16) -> f32 {
    let (sign, exponent, rest) = (u32::from(v >> 15) << 31, u32::from(v >> 10 & 31), u32::from(v & 0x3ff));
    let bits = match exponent {
        0 => return f32::from_bits(sign | (rest as f32 / 16_777_216.0).to_bits()),
        31 => 0x7f80_0000 | rest << 13,
        e => (e + 112) << 23 | rest << 13,
    };
    f32::from_bits(sign | bits)
}

/// A float without a sign, with 5 bits for the exponent and so many for the rest.
fn small(v: f32, rest: u32) -> u32 {
    if v.is_nan() {
        return (1 << (rest + 5)) - 1;
    }
    if v <= 0.0 {
        return 0;
    }
    let bits = v.to_bits();
    let exponent = (bits >> 23) as i32 - 112;
    if exponent > 30 {
        return 31 << rest;
    }
    if exponent <= 0 {
        // Small ones have no leading 1.
        return (v * 16384.0 * (1 << rest) as f32).round_ties_even() as u32;
    }
    let shift = 23 - rest;
    let cut = (exponent as u32) << rest | (bits & 0x7f_ffff) >> shift;
    let left = bits & ((1 << shift) - 1);
    let half = 1 << (shift - 1);
    let up = left > half || left == half && cut & 1 == 1;
    cut.saturating_add(u32::from(up))
}

pub fn to_half(v: f32) -> u16 {
    let sign = if v.is_sign_negative() { 0x8000 } else { 0 };
    sign | small(v.abs(), 10).min(0x7fff) as u16
}

/// Three floats with one exponent.
fn shared([r, g, b]: [f32; 3]) -> u32 {
    let held = [r, g, b].map(|v| if v > 0.0 { v.min(65408.0) } else { 0.0 });
    let most = held[0].max(held[1]).max(held[2]);
    let mut exponent = ((most.to_bits() >> 23) as i32 - 127).max(-16) + 16;
    let scale = |e: i32| 2f32.powi(e - 24);
    if (most / scale(exponent) + 0.5) as u32 == 512 {
        exponent += 1;
    }
    let [r, g, b] = held.map(|v| ((v / scale(exponent) + 0.5) as u32).min(511));
    r | g << 9 | b << 18 | (exponent as u32) << 27
}

fn half_at(b: &[u8], i: usize) -> f32 {
    from_half(short_at(b, i))
}

fn short_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b.get(i * 2).copied().unwrap_or(0), b.get(i * 2 + 1).copied().unwrap_or(0)])
}

fn word_at(b: &[u8], i: usize) -> u32 {
    u32::from(short_at(b, i * 2)) | u32::from(short_at(b, i * 2 + 1)) << 16
}

/// A part of a word as 0 to 1.
fn cut(word: u32, shift: u32, bits: u32) -> f32 {
    let most = (1u32 << bits) - 1;
    (word >> shift & most) as f32 / most as f32
}

/// One pixel of memory as four numbers. For depths only the first one counts.
fn decode(format: u32, kind: u32, p: &[u8]) -> [f32; 4] {
    let word = word_at(p, 0);
    let one = |i: usize| match kind {
        UNSIGNED_BYTE => f32::from(p.get(i).copied().unwrap_or(0)) / 255.0,
        BYTE => (f32::from(p.get(i).copied().unwrap_or(0) as i8) / 127.0).max(-1.0),
        UNSIGNED_SHORT => f32::from(short_at(p, i)) / 65535.0,
        UNSIGNED_INT => (f64::from(word_at(p, i)) / f64::from(u32::MAX)) as f32,
        HALF_FLOAT | HALF_FLOAT_OES => half_at(p, i),
        _ => f32::from_bits(word_at(p, i)),
    };
    match (kind, format) {
        (UNSIGNED_SHORT_5_6_5, _) => [cut(word, 11, 5), cut(word, 5, 6), cut(word, 0, 5), 1.0],
        (UNSIGNED_SHORT_4_4_4_4, _) => [cut(word, 12, 4), cut(word, 8, 4), cut(word, 4, 4), cut(word, 0, 4)],
        (UNSIGNED_SHORT_5_5_5_1, _) => [cut(word, 11, 5), cut(word, 6, 5), cut(word, 1, 5), cut(word, 0, 1)],
        (UNSIGNED_INT_2_10_10_10_REV, _) => [cut(word, 0, 10), cut(word, 10, 10), cut(word, 20, 10), cut(word, 30, 2)],
        (_, RGBA) => [one(0), one(1), one(2), one(3)],
        (_, RGB) => [one(0), one(1), one(2), 1.0],
        (_, RG) => [one(0), one(1), 0.0, 1.0],
        (_, LUMINANCE_ALPHA) => [one(0), one(0), one(0), one(1)],
        (_, LUMINANCE) => [one(0), one(0), one(0), 1.0],
        (_, ALPHA) => [0.0, 0.0, 0.0, one(0)],
        _ => [one(0), 0.0, 0.0, 1.0],
    }
}

/// Keeps of a whole color what a format has.
fn reduce(base: u32, [r, g, b, a]: [f32; 4]) -> [f32; 4] {
    match base {
        RGB => [r, g, b, 1.0],
        LUMINANCE_ALPHA => [r, r, r, a],
        LUMINANCE => [r, r, r, 1.0],
        ALPHA => [0.0, 0.0, 0.0, a],
        _ => [r, g, b, a],
    }
}

fn unsigned(v: f32, most: f32) -> u32 {
    (v.clamp(0.0, 1.0) * most).round() as u32
}

/// Writes four numbers as a pixel is kept. Those with whole numbers are not for this.
fn encode(pixels: Pixels, v: [f32; 4], out: &mut Vec<u8>) {
    use Pixels::*;
    let parts = match pixels {
        R8 | R8S | R16F | R32F => 1,
        Rg8 | Rg8S | Rg16F | Rg32F => 2,
        _ => 4,
    };
    let v = &v[..parts];
    match pixels {
        R8 | Rg8 | Rgba8 | Srgb8 => out.extend(v.iter().map(|v| unsigned(*v, 255.0) as u8)),
        R8S | Rg8S | Rgba8S => out.extend(v.iter().map(|v| (v.clamp(-1.0, 1.0) * 127.0).round() as i8 as u8)),
        R16F | Rg16F | Rgba16F => out.extend(v.iter().flat_map(|v| to_half(*v).to_le_bytes())),
        Rgb10A2 => {
            let [r, g, b, a] = [v[0], v[1], v[2], v[3]];
            let word = unsigned(r, 1023.0) | unsigned(g, 1023.0) << 10 | unsigned(b, 1023.0) << 20 | unsigned(a, 3.0) << 30;
            out.extend(word.to_le_bytes());
        }
        Rg11B10F => out.extend((small(v[0], 6) | small(v[1], 6) << 11 | small(v[2], 5) << 22).to_le_bytes()),
        Rgb9E5F => out.extend(shared([v[0], v[1], v[2]]).to_le_bytes()),
        Depth16 => out.extend((unsigned(v[0], 65535.0) as u16).to_le_bytes()),
        Depth32F => out.extend(v[0].clamp(0.0, 1.0).to_le_bytes()),
        _ => out.extend(v.iter().flat_map(|v| v.to_le_bytes())),
    }
}

/// Whether pixels of script are kept as they are.
fn is_same(format: u32, kind: u32, to: &Format) -> bool {
    use Pixels::*;
    match (format, kind) {
        (RGBA | RG | RED, UNSIGNED_BYTE) => matches!(to.pixels, R8 | Rg8 | Rgba8 | Srgb8),
        (RGBA | RG | RED, BYTE) => matches!(to.pixels, R8S | Rg8S | Rgba8S),
        (RGBA | RG | RED, HALF_FLOAT | HALF_FLOAT_OES) => matches!(to.pixels, R16F | Rg16F | Rgba16F),
        (RGBA | RG | RED, FLOAT) => matches!(to.pixels, R32F | Rg32F | Rgba32F),
        (_, UNSIGNED_INT_2_10_10_10_REV) => matches!(to.pixels, Rgb10A2 | Rgb10A2U),
        (_, UNSIGNED_INT_10F_11F_11F_REV) => to.pixels == Rg11B10F,
        (_, UNSIGNED_INT_5_9_9_9_REV) => to.pixels == Rgb9E5F,
        (DEPTH_COMPONENT, UNSIGNED_SHORT) => to.pixels == Depth16,
        (RGBA_INTEGER | RG_INTEGER | RED_INTEGER, _) => true,
        _ => false,
    }
}

/// The pixels of an area, as `to` has them. With `whole`, `bytes` are RGBA without gaps, from a picture of the page.
/// Check the destination budget before converting even a single row.
pub fn unpack(to: &Format, format: u32, kind: u32, size: [u32; 3], bytes: &[u8], how: &Unpack, whole: bool, deep: bool, budget: usize) -> Result<Vec<u8>, u32> {
    let [w, h, d] = size.map(|v| v as usize);
    if w == 0 || h == 0 || d == 0 {
        return Ok(Vec::new());
    }
    let how = &if whole { Unpack { flip: how.flip, premultiply: how.premultiply, ..Unpack::PLAIN } } else { *how };
    let (format, kind) = if whole { (RGBA, UNSIGNED_BYTE) } else { (format, kind) };
    let one = size_of(format, kind).ok_or(INVALID_OPERATION)?;
    let (stride, picture, start, end) = layout(one, [w, h, d], how, deep).ok_or(INVALID_OPERATION)?;
    let need = size.into_iter().try_fold(to.pixels.bytes() as usize, |n, side| n.checked_mul(side as usize)).ok_or(OUT_OF_MEMORY)?;
    if need > budget { return Err(OUT_OF_MEMORY); }
    if bytes.len() < end || to.pixels.has_stencil() || to.pixels.is_packed() {
        return Err(INVALID_OPERATION);
    }
    let mut out = Vec::new();
    out.try_reserve_exact(need).map_err(|_| OUT_OF_MEMORY)?;
    let is_whole_number = matches!(format, RGBA_INTEGER | RGB_INTEGER | RG_INTEGER | RED_INTEGER);
    if whole && matches!(to.pixels.base(), lean_sys::shader::Base::Int | lean_sys::shader::Base::Uint) {
        return whole_numbers(to, w * one, h, bytes, how.flip, out).ok_or(INVALID_OPERATION);
    }
    let premultiply = how.premultiply && !is_whole_number && matches!(format, RGBA | LUMINANCE_ALPHA | ALPHA);
    let same = is_same(format, kind, to) && !premultiply && (!whole || matches!(to.base, RGBA | DEPTH_COMPONENT));
    let small = matches!(to.pixels, Pixels::Rgba8 | Pixels::Srgb8) && kind == UNSIGNED_BYTE;
    let blank = to.blank();
    for z in 0..d {
        for y in 0..h {
            let line = if how.flip { h - 1 - y } else { y };
            let at = start + z * picture + line * stride;
            let from = bytes.get(at..at + w * one).ok_or(INVALID_OPERATION)?;
            if same {
                out.extend_from_slice(from);
                continue;
            }
            if is_whole_number {
                // Three of them, and the place of a fourth is 1.
                let alpha = blank.as_deref().and_then(|b| b.get(one..)).ok_or(INVALID_OPERATION)?;
                from.chunks_exact(one).for_each(|p| {
                    out.extend_from_slice(p);
                    out.extend_from_slice(alpha);
                });
                continue;
            }
            for p in from.chunks_exact(one) {
                if small && !premultiply {
                    // The most common ones, without floats.
                    let v = match (format, to.base) {
                        (RGB, _) => Some([p[0], p[1], p[2], 255]),
                        (RGBA, RGB) => Some([p[0], p[1], p[2], 255]),
                        (LUMINANCE, _) => Some([p[0], p[0], p[0], 255]),
                        (LUMINANCE_ALPHA, _) => Some([p[0], p[0], p[0], p[1]]),
                        (ALPHA, _) => Some([0, 0, 0, p[0]]),
                        _ => None,
                    };
                    if let Some(v) = v {
                        out.extend_from_slice(&v);
                        continue;
                    }
                }
                let mut v = decode(format, kind, p);
                if premultiply {
                    let a = v[3];
                    v[..3].iter_mut().for_each(|v| *v *= a);
                }
                encode(to.pixels, if whole { reduce(to.base, v) } else { v }, &mut out);
            }
        }
    }
    Ok(out)
}

/// A picture of the page for a texture with whole numbers of 8 bits, as they are.
fn whole_numbers(to: &Format, row: usize, h: usize, bytes: &[u8], flip: bool, mut out: Vec<u8>) -> Option<Vec<u8>> {
    let parts = match to.pixels {
        Pixels::R8U => 1,
        Pixels::Rg8U => 2,
        Pixels::Rgba8U => 4,
        _ => return None,
    };
    for y in 0..h {
        let y = if flip { h - 1 - y } else { y };
        for p in bytes.get(y * row..(y + 1) * row)?.chunks_exact(4) {
            out.extend_from_slice(if to.base == RGB { &p[..3] } else { &p[..parts] });
            if to.base == RGB {
                out.push(1);
            }
        }
    }
    Some(out)
}

/// The numbers of a pixel as it is kept.
fn parts_of(pixels: Pixels, p: &[u8]) -> [f32; 4] {
    use Pixels::*;
    let word = word_at(p, 0);
    // One of 5 bits for the exponent.
    let float = |v: u32, rest: u32| from_half((v << (10 - rest)) as u16);
    match pixels {
        R8 => decode(RED, UNSIGNED_BYTE, p),
        Rg8 => decode(RG, UNSIGNED_BYTE, p),
        Rgba8 | Srgb8 => decode(RGBA, UNSIGNED_BYTE, p),
        R16F => decode(RED, HALF_FLOAT, p),
        Rg16F => decode(RG, HALF_FLOAT, p),
        Rgba16F => decode(RGBA, HALF_FLOAT, p),
        R32F => decode(RED, FLOAT, p),
        Rg32F => decode(RG, FLOAT, p),
        Rgba32F => decode(RGBA, FLOAT, p),
        Rgb10A2 => decode(RGBA, UNSIGNED_INT_2_10_10_10_REV, p),
        Rg11B10F => [float(word & 0x7ff, 6), float(word >> 11 & 0x7ff, 6), float(word >> 22, 5), 1.0],
        _ => [0.0, 0.0, 0.0, 1.0],
    }
}

/// The whole numbers of a pixel as it is kept, as words.
fn words_of(pixels: Pixels, p: &[u8]) -> [u32; 4] {
    use Pixels::*;
    let word = word_at(p, 0);
    if pixels == Rgb10A2U {
        return [word & 1023, word >> 10 & 1023, word >> 20 & 1023, word >> 30];
    }
    let mut out = [0, 0, 0, 1];
    let one = match pixels {
        R8U | R8I | Rg8U | Rg8I | Rgba8U | Rgba8I => 1,
        R16U | R16I | Rg16U | Rg16I | Rgba16U | Rgba16I => 2,
        _ => 4,
    };
    let signed = pixels.base() == lean_sys::shader::Base::Int;
    for (to, i) in out.iter_mut().zip(0..p.len() / one) {
        *to = match (one, signed) {
            (1, false) => p[i].into(),
            (1, true) => i32::from(p[i] as i8) as u32,
            (2, false) => short_at(p, i).into(),
            (2, true) => i32::from(short_at(p, i) as i16) as u32,
            _ => word_at(p, i),
        };
    }
    out
}

/// The format and type that `readPixels` can always give for a picture, and the ones that are the nearest to it.
pub fn reads(format: &Format) -> [(u32, u32); 2] {
    use Pixels::*;
    let base = match format.base {
        RED => RED,
        RG => RG,
        _ => RGBA,
    };
    let whole = |kind: u32, own: u32| {
        let base = match base {
            RED => RED_INTEGER,
            RG => RG_INTEGER,
            _ => RGBA_INTEGER,
        };
        [(RGBA_INTEGER, kind), (base, own)]
    };
    match format.pixels {
        Rgba8 | Srgb8 | R8 | Rg8 => [(RGBA, UNSIGNED_BYTE), (base, UNSIGNED_BYTE)],
        Rgb10A2 => [(RGBA, UNSIGNED_BYTE), (RGBA, UNSIGNED_INT_2_10_10_10_REV)],
        R16F | Rg16F | Rgba16F => [(RGBA, FLOAT), (base, HALF_FLOAT)],
        Rg11B10F => [(RGBA, FLOAT), (RGBA, HALF_FLOAT)],
        R32F | Rg32F | Rgba32F => [(RGBA, FLOAT), (base, FLOAT)],
        R8U | Rg8U | Rgba8U => whole(UNSIGNED_INT, UNSIGNED_BYTE),
        R8I | Rg8I | Rgba8I => whole(INT, BYTE),
        R16U | Rg16U | Rgba16U => whole(UNSIGNED_INT, UNSIGNED_SHORT),
        R16I | Rg16I | Rgba16I => whole(INT, SHORT),
        R32U | Rg32U | Rgba32U => whole(UNSIGNED_INT, UNSIGNED_INT),
        R32I | Rg32I | Rgba32I => whole(INT, INT),
        Rgb10A2U => [(RGBA_INTEGER, UNSIGNED_INT), (RGBA_INTEGER, UNSIGNED_INT)],
        _ => [(RGBA, UNSIGNED_BYTE); 2],
    }
}

/// A line of pixels as script wants them. The format and type are among those of [`reads`], or floats of the same base.
pub fn give(from: &Format, format: u32, kind: u32, line: &[u8], out: &mut Vec<u8>) {
    if format == RGBA && kind == UNSIGNED_BYTE && matches!(from.pixels, Pixels::Rgba8 | Pixels::Srgb8) {
        return out.extend_from_slice(line);
    }
    let parts = match format {
        RED | RED_INTEGER => 1,
        RG | RG_INTEGER => 2,
        _ => 4,
    };
    for p in line.chunks_exact(from.pixels.bytes().max(1) as usize) {
        if matches!(format, RGBA_INTEGER | RG_INTEGER | RED_INTEGER) {
            for v in &words_of(from.pixels, p)[..parts] {
                match kind {
                    UNSIGNED_BYTE | BYTE => out.push(*v as u8),
                    UNSIGNED_SHORT | SHORT => out.extend((*v as u16).to_le_bytes()),
                    _ => out.extend(v.to_le_bytes()),
                }
            }
            continue;
        }
        let v = parts_of(from.pixels, p);
        match kind {
            UNSIGNED_BYTE => out.extend(v[..parts].iter().map(|v| unsigned(*v, 255.0) as u8)),
            HALF_FLOAT | HALF_FLOAT_OES => out.extend(v[..parts].iter().flat_map(|v| to_half(*v).to_le_bytes())),
            UNSIGNED_INT_2_10_10_10_REV => encode(Pixels::Rgb10A2, v, out),
            _ => out.extend(v[..parts].iter().flat_map(|v| v.to_le_bytes())),
        }
    }
}

/// Makes pixels of one picture into those of another one with fewer parts. Both have floats, or both the same whole numbers.
pub fn convert(from: &Format, to: &Format, bytes: &[u8]) -> Option<Vec<u8>> {
    if from.pixels.base() != to.pixels.base() {
        return None;
    }
    let one = from.pixels.bytes().max(1) as usize;
    let mut out = Vec::with_capacity(bytes.len() / one * to.pixels.bytes() as usize);
    if from.pixels.base() != lean_sys::shader::Base::Float {
        let bytes_of = |p: Pixels| words_of(p, &[0xff; 16]);
        // The same numbers, though there may be more or fewer of them.
        if bytes_of(from.pixels)[0] != bytes_of(to.pixels)[0] {
            return None;
        }
        let parts = match to.base {
            RED => 1,
            RG => 2,
            _ => 4,
        };
        let size = to.pixels.bytes() as usize / parts;
        for p in bytes.chunks_exact(one) {
            let mut v = words_of(from.pixels, p);
            if to.base == RGB {
                v[3] = 1;
            }
            v[..parts].iter().for_each(|v| out.extend_from_slice(&v.to_le_bytes()[..size]));
        }
        return Some(out);
    }
    for p in bytes.chunks_exact(one) {
        encode(to.pixels, reduce(to.base, parts_of(from.pixels, p)), &mut out);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::super::formats::Rights;
    use super::*;

    fn take(internal: u32, format: u32, kind: u32, size: [u32; 3], bytes: &[u8], how: &Unpack, whole: bool) -> Option<Vec<u8>> {
        let to = Rights { is_two: true, extensions: 0 }.image(internal, format, kind).unwrap();
        unpack(to, format, kind, size, bytes, how, whole, size[2] > 1, usize::MAX).ok()
    }

    #[test]
    fn overlapping_or_excessive_uploads_fail_before_conversion() {
        let to = Rights { is_two: true, extensions: 0 }.image(RGBA32F, RGBA, FLOAT).unwrap();
        for (row, rows) in [(1, 2), (2, 1)] {
            let how = Unpack { row, rows, ..Unpack::PLAIN };
            assert_eq!(unpack(to, RGBA, FLOAT, [2; 3], &[0; 128], &how, false, true, 128), Err(INVALID_OPERATION));
        }
        let overlap = Unpack { row: 1, rows: 1, ..Unpack::PLAIN };
        let large = [8192, 8192, 2048];
        assert_eq!(unpack(to, RGBA, FLOAT, large, &[], &overlap, false, true, 128 << 20), Err(INVALID_OPERATION));
        assert_eq!(unpack(to, RGBA, FLOAT, large, &[], &Unpack::PLAIN, false, true, 128 << 20), Err(OUT_OF_MEMORY));
        assert_eq!(unpack(to, RGBA, FLOAT, [2; 3], &[0; 128], &Unpack::PLAIN, false, true, 127), Err(OUT_OF_MEMORY));
    }

    #[test]
    fn rows_have_gaps() {
        let from = [1, 2, 3, 0, 4, 5, 6];
        assert_eq!(take(RGB, RGB, UNSIGNED_BYTE, [1, 2, 1], &from, &Unpack::PLAIN, false).unwrap(), [1, 2, 3, 255, 4, 5, 6, 255]);
        assert_eq!(take(RGB, RGB, UNSIGNED_BYTE, [1, 2, 1], &from[..6], &Unpack::PLAIN, false), None);
        let flip = Unpack { flip: true, ..Unpack::PLAIN };
        assert_eq!(take(ALPHA, ALPHA, UNSIGNED_BYTE, [1, 2, 1], &[9, 0, 0, 0, 7], &flip, false).unwrap(), [0, 0, 0, 7, 0, 0, 0, 9]);
        // A part of a larger picture, two of them.
        let part = Unpack { alignment: 1, row: 3, rows: 2, skip: [1, 1, 0], ..Unpack::PLAIN };
        let from: Vec<u8> = (0..12).collect();
        assert_eq!(take(R8, RED, UNSIGNED_BYTE, [2, 1, 2], &from, &part, false).unwrap(), [4, 5, 10, 11]);
        assert_eq!(take(R8, RED, UNSIGNED_BYTE, [2, 1, 2], &from[..11], &part, false), None);
        let far = Unpack { skip: [u32::MAX; 3], row: u32::MAX, rows: u32::MAX, ..Unpack::PLAIN };
        assert_eq!(take(R8, RED, UNSIGNED_BYTE, [2, 1, 2], &from, &far, false), None);
    }

    #[test]
    fn small_formats_get_all_bits() {
        let one = |kind, v: u16| take(RGBA, RGBA, kind, [1, 1, 1], &v.to_le_bytes(), &Unpack::PLAIN, false).unwrap();
        assert_eq!(one(UNSIGNED_SHORT_4_4_4_4, 0xf08f), [255, 0, 136, 255]);
        assert_eq!(one(UNSIGNED_SHORT_5_5_5_1, 0xf801), [255, 0, 0, 255]);
        let premultiply = Unpack { premultiply: true, ..Unpack::PLAIN };
        assert_eq!(take(RGBA, RGBA, UNSIGNED_BYTE, [1, 1, 1], &[200, 100, 0, 128], &premultiply, true).unwrap(), [100, 50, 0, 128]);
    }

    #[test]
    fn floats_change_their_size() {
        for v in [0.0f32, 1.0, -2.5, 65504.0, 0.000_061_035_156, 5.960_464_5e-8, f32::INFINITY] {
            assert_eq!(from_half(to_half(v)), v);
        }
        assert_eq!((to_half(1e9), to_half(-1e9), to_half(1.0 + 1.0 / 4096.0)), (0x7c00, 0xfc00, 0x3c00));
        assert!(from_half(to_half(f32::NAN)).is_nan());
        let words: Vec<u8> = [1.0f32, 0.5, 2.0].iter().flat_map(|v| v.to_le_bytes()).collect();
        let packed = take(R11F_G11F_B10F, RGB, FLOAT, [1, 1, 1], &words, &Unpack::PLAIN, false).unwrap();
        assert_eq!(parts_of(Pixels::Rg11B10F, &packed), [1.0, 0.5, 2.0, 1.0]);
        // 1, 0.5 and 2 with the exponent of 2: 256 of 512 is the half of 4.
        assert_eq!(shared([1.0, 0.5, 2.0]), 128 | 64 << 9 | 256 << 18 | 17 << 27);
        let halves = take(RGBA16F, RGBA, FLOAT, [1, 1, 1], &[words, 1f32.to_le_bytes().to_vec()].concat(), &Unpack::PLAIN, false).unwrap();
        assert_eq!(halves, [0, 0x3c, 0, 0x38, 0, 0x40, 0, 0x3c]);
        let whole = take(RGB16UI, RGB_INTEGER, UNSIGNED_SHORT, [1, 1, 1], &[1, 0, 2, 0, 3, 0], &Unpack::PLAIN, false).unwrap();
        assert_eq!(whole, [1, 0, 2, 0, 3, 0, 1, 0]);
    }

    #[test]
    fn what_is_read_has_the_parts_that_script_wants() {
        let rights = Rights { is_two: true, extensions: 0 };
        let mut out = Vec::new();
        give(rights.sized(RG16I).unwrap(), RGBA_INTEGER, INT, &[0xff, 0xff, 5, 0], &mut out);
        assert_eq!(out, [255, 255, 255, 255, 5, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]);
        out.clear();
        give(rights.sized(R8).unwrap(), RGBA, UNSIGNED_BYTE, &[9], &mut out);
        assert_eq!(out, [9, 0, 0, 255]);
        let to_rgb = convert(rights.sized(RGBA8).unwrap(), rights.sized(RGB8).unwrap(), &[1, 2, 3, 4]).unwrap();
        assert_eq!(to_rgb, [1, 2, 3, 255]);
        assert!(convert(rights.sized(RGBA8UI).unwrap(), rights.sized(RGBA8).unwrap(), &[0; 4]).is_none());
        assert!(convert(rights.sized(RGBA8UI).unwrap(), rights.sized(R32UI).unwrap(), &[0; 4]).is_none());
        assert_eq!(convert(rights.sized(RGBA8UI).unwrap(), rights.sized(RG8UI).unwrap(), &[1, 2, 3, 4]).unwrap(), [1, 2]);
    }
}
