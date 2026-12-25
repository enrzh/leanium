//! ICO files, as `/favicon.ico` is one: the best picture of the file as a PNG,
//! which all the rest can read.

use std::io::Cursor;

use image::{ImageFormat, ImageReader, Limits};

/// Pixels per side that a picture in an ICO file can have.
const SIDE: u32 = 256;

/// Whether these are the first bytes of an ICO file.
pub fn is_ico(data: &[u8]) -> bool {
    data.starts_with(&[0, 0, 1, 0])
}

/// The largest picture of an ICO file as a PNG file. `None` if that is not
/// what it is, or it cannot be read.
pub fn ico_to_png(data: &[u8]) -> Option<Vec<u8>> {
    if !is_ico(data) {
        return None;
    }
    let mut reader = ImageReader::with_format(Cursor::new(data), ImageFormat::Ico);
    let mut limits = Limits::default();
    limits.max_image_width = Some(SIDE);
    limits.max_image_height = Some(SIDE);
    limits.max_alloc = Some(4 << 20);
    reader.limits(limits);
    let picture = reader.decode().ok()?;
    let mut out = Vec::new();
    picture.write_to(&mut Cursor::new(&mut out), ImageFormat::Png).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_of_one_pixel_becomes_a_png() {
        // Directory, one entry, a bitmap header, the pixel and its mask.
        let mut file = vec![0, 0, 1, 0, 1, 0, 1, 1, 0, 0, 1, 0, 32, 0, 48, 0, 0, 0, 22, 0, 0, 0];
        for v in [40_u32, 1, 2, 0x0020_0001, 0, 0, 0, 0, 0, 0] {
            file.extend_from_slice(&v.to_le_bytes());
        }
        file.extend_from_slice(&[0, 0, 255, 255, 0, 0, 0, 0]);
        assert!(ico_to_png(&file).is_some_and(|p| p.starts_with(b"\x89PNG")));
        assert!(ico_to_png(b"<html>").is_none());
        assert!(ico_to_png(&file[..20]).is_none());
    }
}
