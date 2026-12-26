//! Pixels that script gives to textures, which all become RGBA with 8 bits.

use super::names::*;

/// How rows lie in memory, and what `pixelStorei` wants to happen on the way.
#[derive(Clone, Copy, Debug)]
pub struct Unpack {
    pub alignment: u32,
    pub flip: bool,
    pub premultiply: bool,
}

/// Bytes of a pixel, or `None` if the two do not go together.
pub fn size_of(format: u32, kind: u32) -> Option<usize> {
    Some(match (format, kind) {
        (RGBA, UNSIGNED_BYTE) => 4,
        (RGB, UNSIGNED_BYTE) => 3,
        (LUMINANCE_ALPHA, UNSIGNED_BYTE) => 2,
        (LUMINANCE | ALPHA, UNSIGNED_BYTE) => 1,
        (RGB, UNSIGNED_SHORT_5_6_5) | (RGBA, UNSIGNED_SHORT_4_4_4_4 | UNSIGNED_SHORT_5_5_5_1) => 2,
        _ => return None,
    })
}

/// Whether a format keeps an alpha. All others read as 1.
pub fn has_alpha(format: u32) -> bool {
    !matches!(format, RGB | LUMINANCE | RGB565)
}

/// One pixel of memory as RGBA.
fn pixel(format: u32, kind: u32, p: &[u8]) -> [u8; 4] {
    let b = |i: usize| p.get(i).copied().unwrap_or(0);
    let short = u16::from_le_bytes([b(0), b(1)]);
    let wide = |shift: u16, bits: u32| {
        let most = (1u32 << bits) - 1;
        ((u32::from(short >> shift) & most) * 255 / most) as u8
    };
    match (format, kind) {
        (_, UNSIGNED_SHORT_5_6_5) => [wide(11, 5), wide(5, 6), wide(0, 5), 255],
        (_, UNSIGNED_SHORT_4_4_4_4) => [wide(12, 4), wide(8, 4), wide(4, 4), wide(0, 4)],
        (_, UNSIGNED_SHORT_5_5_5_1) => [wide(11, 5), wide(6, 5), wide(1, 5), wide(0, 1)],
        (RGBA, _) => [b(0), b(1), b(2), b(3)],
        (RGB, _) => [b(0), b(1), b(2), 255],
        (LUMINANCE_ALPHA, _) => [b(0), b(0), b(0), b(1)],
        (LUMINANCE, _) => [b(0), b(0), b(0), 255],
        _ => [0, 0, 0, b(0)],
    }
}

/// Keeps of a whole color what a format has.
pub fn reduce(format: u32, [r, g, b, a]: [u8; 4]) -> [u8; 4] {
    match format {
        RGBA => [r, g, b, a],
        RGB => [r, g, b, 255],
        LUMINANCE_ALPHA => [r, r, r, a],
        LUMINANCE => [r, r, r, 255],
        _ => [0, 0, 0, a],
    }
}

/// Turns an area of `width` by `height` into RGBA. With `whole`, `bytes` are RGBA without gaps, from a
/// picture of the page. `None` if there are not enough of them.
pub fn unpack(format: u32, kind: u32, width: u32, height: u32, bytes: &[u8], how: Unpack, whole: bool) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 {
        return Some(Vec::new());
    }
    let size = if whole { 4 } else { size_of(format, kind)? };
    let row = w.checked_mul(size)?;
    let stride = if whole { row } else { row.checked_next_multiple_of(how.alignment.max(1) as usize)? };
    let need = stride.checked_mul(h - 1)?.checked_add(row)?;
    if bytes.len() < need {
        return None;
    }
    let mut out = Vec::with_capacity(w.checked_mul(h)?.checked_mul(4)?);
    for line in 0..h {
        let line = if how.flip { h - 1 - line } else { line };
        let from = bytes.get(line * stride..line * stride + row)?;
        if format == RGBA && size == 4 && !how.premultiply {
            out.extend_from_slice(from);
            continue;
        }
        for p in from.chunks_exact(size) {
            let mut c = if whole { [p[0], p[1], p[2], p[3]] } else { pixel(format, kind, p) };
            if how.premultiply {
                let a = u32::from(c[3]);
                for v in &mut c[..3] {
                    *v = ((u32::from(*v) * a + 127) / 255) as u8;
                }
            }
            out.extend_from_slice(&if whole { reduce(format, c) } else { c });
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: Unpack = Unpack { alignment: 4, flip: false, premultiply: false };

    #[test]
    fn rows_have_gaps() {
        let from = [1, 2, 3, 0, 4, 5, 6];
        assert_eq!(unpack(RGB, UNSIGNED_BYTE, 1, 2, &from, PLAIN, false).unwrap(), [1, 2, 3, 255, 4, 5, 6, 255]);
        assert_eq!(unpack(RGB, UNSIGNED_BYTE, 1, 2, &from[..6], PLAIN, false), None);
        let flip = Unpack { flip: true, ..PLAIN };
        assert_eq!(unpack(ALPHA, UNSIGNED_BYTE, 1, 2, &[9, 0, 0, 0, 7], flip, false).unwrap(), [0, 0, 0, 7, 0, 0, 0, 9]);
    }

    #[test]
    fn small_formats_get_all_bits() {
        let one = |kind, v: u16| unpack(RGBA, kind, 1, 1, &v.to_le_bytes(), PLAIN, false).unwrap();
        assert_eq!(one(UNSIGNED_SHORT_4_4_4_4, 0xf08f), [255, 0, 136, 255]);
        assert_eq!(one(UNSIGNED_SHORT_5_5_5_1, 0xf801), [255, 0, 0, 255]);
        let premultiply = Unpack { premultiply: true, ..PLAIN };
        assert_eq!(unpack(RGBA, UNSIGNED_BYTE, 1, 1, &[200, 100, 0, 128], premultiply, true).unwrap(), [100, 50, 0, 128]);
    }
}
