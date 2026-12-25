//! AVIF files: the header is read by [`crate::isobmff`], the pixels come from
//! the decoder of the system, in a fenced process. It gives whole pictures, so no rows go through a
//! [`Shrink`](crate::shrink::Shrink); it draws at the wanted size itself.

use crate::decode::{cost, Live};
use crate::images::Pixels;
use crate::isobmff;
use crate::shrink::Scale;
use lean_sys::PageVec;

pub(crate) fn read(data: &[u8], scale: Scale, site: Option<&str>) -> Option<Pixels> {
    let header = isobmff::avif(data)?;
    let (width, height) = (scale.of(header.size.0), scale.of(header.size.1));
    // The planes of the decoder, at the size of the file, and what it turns
    // them into.
    let _live = Live::new(cost(header.size, scale, header.coded.saturating_mul(6))?);
    let all = lean_decode::decode_avif(data, width, height, header.coded, site)?;
    let columns = scale.columns(width);
    if columns == (0..width) {
        return Some(Pixels { cut: None, width, height, data: all });
    }
    let (from, to) = (columns.start as usize * 4, columns.end as usize * 4);
    let mut part = PageVec::with_capacity((to - from).saturating_mul(height as usize));
    for row in all.chunks_exact(width as usize * 4) {
        part.extend_from_slice(row.get(from..to)?);
    }
    Some(Pixels { cut: Some((columns.start, width)), width: columns.end - columns.start, height, data: part })
}

/// These need the program `leanium-decode`: `cargo build -p lean_decode` first.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{decode, size};

    const RED_BLUE: &[u8] = include_bytes!("../tests/data/red-blue.avif");
    const HALF_GREEN: &[u8] = include_bytes!("../tests/data/half-green.avif");

    fn at(p: &Pixels, x: u32, y: u32) -> [u8; 4] {
        let at = (y * p.width + x) as usize * 4;
        [p.data[at], p.data[at + 1], p.data[at + 2], p.data[at + 3]]
    }

    fn near(got: [u8; 4], want: [u8; 4]) {
        assert!(got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 4), "{got:?} {want:?}");
    }

    /// The file with other bytes `after` bytes behind the name of a box.
    fn changed(data: &[u8], name: &[u8], after: usize, bytes: &[u8]) -> Vec<u8> {
        let at = data.windows(name.len()).position(|w| w == name).unwrap() + name.len() + after;
        let mut out = data.to_vec();
        out[at..at + bytes.len()].copy_from_slice(bytes);
        out
    }

    #[test]
    fn pictures_of_odd_size() {
        if !lean_sys::reads_avif() {
            return;
        }
        assert_eq!(size(RED_BLUE), Ok((33, 17)));
        let p = decode(RED_BLUE, Scale::FULL).unwrap();
        assert_eq!((p.width, p.height, p.data.len()), (33, 17, 33 * 17 * 4));
        near(at(&p, 0, 0), [255, 0, 0, 255]);
        near(at(&p, 32, 16), [0, 0, 255, 255]);
        let small = decode(RED_BLUE, Scale::new(1, 4)).unwrap();
        assert_eq!((small.width, small.height), (9, 5));
        near(at(&small, 0, 0), [255, 0, 0, 255]);
        near(at(&small, 8, 4), [0, 0, 255, 255]);
    }

    #[test]
    fn alpha_is_premultiplied_once() {
        if !lean_sys::reads_avif() {
            return;
        }
        let p = decode(HALF_GREEN, Scale::FULL).unwrap();
        near(at(&p, 3, 0), [0, 128, 0, 128]);
        near(at(&p, 3, 15), [0, 0, 0, 0]);
    }

    #[test]
    fn a_turned_picture() {
        if !lean_sys::reads_avif() {
            return;
        }
        // A quarter turn against the clock: the left side goes down.
        let turned = changed(RED_BLUE, b"irot", 0, &[1]);
        assert_eq!(size(&turned), Ok((17, 33)));
        let p = decode(&turned, Scale::FULL).unwrap();
        assert_eq!((p.width, p.height), (17, 33));
        near(at(&p, 0, 0), [0, 0, 255, 255]);
        near(at(&p, 16, 32), [255, 0, 0, 255]);
    }

    #[test]
    fn what_is_wrong_is_refused_or_clear() {
        // Sizes that are too large never reach the system.
        let huge = changed(HALF_GREEN, b"ispe", 4, &[0, 1, 0, 0]);
        assert!(size(&huge).is_err() && decode(&huge, Scale::FULL).is_none());
        // Nor another type of file.
        assert!(size(include_bytes!("../tests/data/red-blue.heic")).is_err());
        // A lying size and cut off data give nothing, or a picture of the
        // size that the header says.
        let lying = changed(HALF_GREEN, b"ispe", 4, &[0, 0, 0, 80, 0, 0, 0, 64]);
        let cut = RED_BLUE[..RED_BLUE.len() - 30].to_vec();
        for data in [lying, cut, RED_BLUE[..200].to_vec()] {
            if let Some(p) = decode(&data, Scale::FULL) {
                assert_eq!((p.width, p.height), size(&data).unwrap());
            }
        }
    }
}
