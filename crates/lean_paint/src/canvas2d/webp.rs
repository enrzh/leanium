//! WebP files from canvases.

use image_webp::{ColorType, EncoderParams, WebPEncoder};

/// Sides of the blocks that a picture with loss is made of.
const BLOCK: usize = 16;
/// `RIFF`, the size of the rest, and `WEBP`.
const HEAD: usize = 12;

fn write(pixels: &[u8], w: u32, h: u32, color: ColorType, lossy: Option<u8>) -> Option<Vec<u8>> {
    let mut params = EncoderParams::default();
    params.use_lossy = lossy.is_some();
    params.lossy_quality = lossy.unwrap_or(100);
    let mut out = Vec::new();
    let mut encoder = WebPEncoder::new(&mut out);
    encoder.set_params(params);
    encoder.encode(pixels, w, h, color).ok()?;
    Some(out)
}

/// The names and contents of the chunks of a file.
fn chunks(file: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut rest = file.get(HEAD..).unwrap_or_default();
    std::iter::from_fn(move || {
        let size = u32::from_le_bytes(*rest.get(4..)?.first_chunk()?) as usize;
        let chunk = (rest.get(..4)?, rest.get(8..8 + size)?);
        rest = rest.get(8 + size + size % 2..).unwrap_or_default();
        Some(chunk)
    })
}

/// Makes a file from straight RGBA. `quality` goes up to 100, which means no
/// loss. `None` if the format has no room for the size.
pub(super) fn encode(pixels: &[u8], w: u32, h: u32, quality: u8) -> Option<Vec<u8>> {
    const LARGEST: u32 = 16383;
    if w > LARGEST || h > LARGEST {
        return None;
    }
    let lossy = (quality < 100).then(|| with_loss(pixels, w, h, quality)).flatten();
    lossy.or_else(|| write(pixels, w, h, ColorType::Rgba8, None))
}

fn with_loss(pixels: &[u8], w: u32, h: u32, quality: u8) -> Option<Vec<u8>> {
    // The encoder steps its quality evenly through the quantisers, and most
    // of them are too coarse to be of use. This gives files about as large as
    // those of other browsers.
    let quality = 50 + (u32::from(quality) * 9 / 20) as u8;

    // It has wrong colours in the last row and column of odd sizes, so it gets
    // whole blocks, filled up with the colours at the edge. The number of
    // blocks stays the same, and `finished` writes the real size.
    let (width, height) = (w as usize, h as usize);
    let (wide, high) = (width.next_multiple_of(BLOCK), height.next_multiple_of(BLOCK));
    let mut rgb = Vec::with_capacity(wide * high * 3);
    for row in pixels.chunks_exact(width * 4) {
        let row = row.as_chunks::<4>().0;
        let last = row.last()?;
        let fill = std::iter::repeat_n(last, wide - width);
        rgb.extend(row.iter().chain(fill).flat_map(|p| [p[0], p[1], p[2]]));
    }
    for _ in height..high {
        rgb.extend_from_within(rgb.len() - wide * 3..);
    }
    let file = write(&rgb, wide as u32, high as u32, ColorType::Rgb8, Some(quality))?;
    drop(rgb);
    let picture = finished(chunks(&file).find(|c| c.0 == b"VP8 ")?.1, w as u16, h as u16)?;
    drop(file);

    let mut out = b"RIFF\0\0\0\0WEBP".to_vec();
    if pixels.as_chunks::<4>().0.iter().any(|p| p[3] < 255) {
        // The transparency has no loss and is a chunk of its own. A black
        // picture of the real size provides it, and the chunk that announces
        // it.
        let black: Vec<u8> = pixels.as_chunks::<4>().0.iter().flat_map(|p| [0, 0, 0, p[3]]).collect();
        let other = write(&black, w, h, ColorType::Rgba8, Some(0))?;
        for (name, content) in chunks(&other).filter(|c| c.0 != b"VP8 ") {
            add(&mut out, name, content);
        }
    }
    add(&mut out, b"VP8 ", &picture);
    let size = (out.len() - 8) as u32;
    out.get_mut(4..8)?.copy_from_slice(&size.to_le_bytes());
    Some(out)
}

fn add(out: &mut Vec<u8>, name: &[u8], content: &[u8]) {
    out.extend_from_slice(name);
    out.extend_from_slice(&(content.len() as u32).to_le_bytes());
    out.extend_from_slice(content);
    if content.len() % 2 == 1 {
        out.push(0);
    }
}

/// Gives a frame its real size, and both of its parts two more bytes: the
/// encoder ends them so early that some decoders see a file that was cut off.
fn finished(frame: &[u8], w: u16, h: u16) -> Option<Vec<u8>> {
    // Flags in 5 bits and the size of the first part in 19, a mark, and the
    // two sides.
    const START: usize = 10;
    const MORE: usize = 2;
    let [a, b, c, 0x9d, 0x01, 0x2a, ..] = *frame.first_chunk::<START>()? else {
        return None;
    };
    let flags = u32::from_le_bytes([a, b, c, 0]);
    let first = (flags >> 5) as usize;
    let (one, two) = frame.get(START..)?.split_at_checked(first)?;
    let first = first + MORE;
    if first >= 1 << 19 {
        return None;
    }
    let mut out = Vec::with_capacity(frame.len() + 2 * MORE);
    out.extend_from_slice(&(flags & 31 | (first as u32) << 5).to_le_bytes()[..3]);
    out.extend_from_slice(&[0x9d, 0x01, 0x2a]);
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    for part in [one, two] {
        out.extend_from_slice(part);
        out.extend_from_slice(&[0; MORE]);
    }
    Some(out)
}
