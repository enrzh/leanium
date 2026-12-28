//! From an encoded file to pixels, at the size that is needed.
//!
//! Where a format allows it, rows go straight from the decoder into a
//! [`Shrink`], so that no more than some rows exist at the size of the file:
//! sequential JPEG, PNG that are not interlaced, and lossy WebP without alpha
//! (see [`crate::vp8`]). A GIF frame is read whole (one byte per pixel).
//! Interlaced files need one buffer in the format of the file, and
//! progressive JPEG its coefficients, of which [`crate::jpeg`] keeps only a
//! part. Damage in the middle of a file leaves the rows before it. AVIF files
//! are read by the system (see [`crate::avif`]), whole.
//!
//! All threads together hold a limited amount of such buffers; see [`Live`].

use crate::avif;
use crate::color::{to_srgb, Profile};
use crate::images::{ImageError, Pixels, MAX_DECODE_BYTES, MAX_SIDE};
use crate::isobmff;
use crate::jpeg;
use crate::shrink::{Scale, Shrink};
use crate::vp8;
use image::metadata::Orientation;
use lean_sys::PageVec;
use std::io::Cursor;
use std::sync::{Condvar, Mutex};
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;
use zune_jpeg::ScanlineReadStatus;

/// Pictures that are decoded at the same time.
const MAX_DECODES: usize = 4;
/// The largest profile or Exif data of a WebP file that counts.
const MAX_METADATA: usize = 4 << 20;
/// Bytes that they may take together, unless one alone needs more.
const MAX_LIVE: u64 = 64 << 20;

/// The part of the budget for decoding that one picture uses. Taking it waits
/// until there is room.
pub(crate) struct Live(u64);

static BUDGET: Mutex<(usize, u64)> = Mutex::new((0, 0));
static ROOM: Condvar = Condvar::new();

impl Live {
    pub(crate) fn new(bytes: u64) -> Live {
        let mut now = BUDGET.lock().unwrap_or_else(|e| e.into_inner());
        while now.0 > 0 && (now.0 >= MAX_DECODES || now.1 + bytes > MAX_LIVE) {
            now = ROOM.wait(now).unwrap_or_else(|e| e.into_inner());
        }
        now.0 += 1;
        now.1 += bytes;
        Live(bytes)
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        let mut now = BUDGET.lock().unwrap_or_else(|e| e.into_inner());
        now.0 -= 1;
        now.1 -= self.0;
        ROOM.notify_all();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Jpeg,
    Png,
    Gif,
    WebP,
    Avif,
}

fn format(data: &[u8]) -> Option<Format> {
    match data {
        [0xff, 0xd8, 0xff, ..] => Some(Format::Jpeg),
        [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', ..] => Some(Format::Png),
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some(Format::Gif),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some(Format::WebP),
        _ if isobmff::is_avif(data) => Some(Format::Avif),
        _ => None,
    }
}

type Jpeg<'a> = zune_jpeg::JpegDecoder<ZCursor<&'a [u8]>>;
type Png<'a> = png::Reader<Cursor<&'a [u8]>>;
type WebP<'a> = image_webp::WebPDecoder<Cursor<&'a [u8]>>;

fn unsupported(e: impl ToString) -> ImageError {
    ImageError::Unsupported(e.to_string())
}

fn open_jpeg(data: &[u8]) -> Result<Jpeg<'_>, ImageError> {
    open_jpeg_as(data, false)
}

/// With `inks`, four-colour files come out as the four inks, not as RGB.
fn open_jpeg_as(data: &[u8], inks: bool) -> Result<Jpeg<'_>, ImageError> {
    let options = DecoderOptions::default().set_strict_mode(false).set_max_width(usize::MAX).set_max_height(usize::MAX);
    let mut d = Jpeg::new_with_options(ZCursor::new(data), options);
    d.decode_headers().map_err(|e| unsupported(format!("{e:?}")))?;
    let color = match d.input_colorspace() {
        Some(ColorSpace::Luma) => ColorSpace::Luma,
        Some(ColorSpace::CMYK | ColorSpace::YCCK) if inks => ColorSpace::CMYK,
        // It converts all others.
        _ => ColorSpace::RGB,
    };
    d.set_options(options.jpeg_set_out_colorspace(color));
    Ok(d)
}

fn open_png(data: &[u8]) -> Result<Png<'_>, ImageError> {
    let limits = png::Limits { bytes: MAX_DECODE_BYTES as usize };
    let mut d = png::Decoder::new_with_limits(Cursor::new(data), limits);
    d.set_ignore_text_chunk(true);
    d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    d.read_info().map_err(unsupported)
}

fn open_gif(data: &[u8]) -> Result<gif::Decoder<Cursor<&[u8]>>, ImageError> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::Indexed);
    options.read_info(Cursor::new(data)).map_err(unsupported)
}

enum AnyWebP<'a> {
    Whole(Box<WebP<'a>>),
    CutOff(CutOff<'a>),
}

fn open_webp(data: &[u8]) -> Result<AnyWebP<'_>, ImageError> {
    match WebP::new(Cursor::new(data)) {
        Ok(mut d) => {
            d.set_memory_limit(MAX_DECODE_BYTES as usize);
            Ok(AnyWebP::Whole(Box::new(d)))
        }
        // What is wrong in another way is refused.
        Err(e @ image_webp::DecodingError::ChunkMissing) => CutOff::new(data).map(AnyWebP::CutOff).ok_or_else(|| unsupported(e)),
        Err(e) => Err(unsupported(e)),
    }
}

/// The size of a picture as it is shown.
pub(crate) fn size(data: &[u8]) -> Result<(u32, u32), ImageError> {
    let exif = |e: Option<&[u8]>| e.and_then(Orientation::from_exif_chunk).unwrap_or(Orientation::NoTransforms);
    let (size, orientation) = match format(data).ok_or_else(|| unsupported("unknown format"))? {
        Format::Jpeg => {
            let d = open_jpeg(data)?;
            let (w, h) = d.dimensions().ok_or(ImageError::BadSize)?;
            ((w as u32, h as u32), exif(d.exif().map(|e| &e[..])))
        }
        Format::Png => {
            let d = open_png(data)?;
            let info = d.info();
            ((info.width, info.height), exif(info.exif_metadata.as_deref()))
        }
        Format::Gif => {
            let d = open_gif(data)?;
            ((d.width().into(), d.height().into()), Orientation::NoTransforms)
        }
        Format::WebP => {
            match open_webp(data)? {
                AnyWebP::Whole(mut d) => {
                    d.set_memory_limit(MAX_METADATA);
                    (d.dimensions(), exif(d.exif_metadata().ok().flatten().as_deref()))
                }
                AnyWebP::CutOff(c) => (c.size, exif(c.exif)),
            }
        }
        Format::Avif => {
            if !lean_sys::reads_avif() {
                return Err(unsupported("no AVIF decoder"));
            }
            (isobmff::avif(data).ok_or(ImageError::BadSize)?.size, Orientation::NoTransforms)
        }
    };
    let size = if swaps_axes(orientation) { (size.1, size.0) } else { size };
    if size.0 == 0 || size.1 == 0 || size.0 > MAX_SIDE || size.1 > MAX_SIDE {
        return Err(ImageError::BadSize);
    }
    Ok(size)
}

fn swaps_axes(o: Orientation) -> bool {
    matches!(
        o,
        Orientation::Rotate90 | Orientation::Rotate270 | Orientation::Rotate90FlipH | Orientation::Rotate270FlipH
    )
}

/// Decodes to premultiplied RGBA in sRGB. Blocks while too much is decoded on
/// other threads.
pub(crate) fn decode(data: &[u8], scale: Scale) -> Option<Pixels> {
    decode_of(data, scale, None)
}

/// The same for a picture of a known site, see [`ImageStore::add_of`](crate::ImageStore::add_of).
pub(crate) fn decode_of(data: &[u8], scale: Scale, site: Option<&str>) -> Option<Pixels> {
    size(data).ok()?;
    let (mut pixels, profile, exif) = match format(data)? {
        Format::Jpeg => read_jpeg(data, scale)?,
        Format::Png => read_png(data, scale)?,
        Format::Gif => (read_gif(data, scale)?, None, None),
        Format::WebP => read_webp(data, scale)?,
        // Turned and in sRGB already.
        Format::Avif => (avif::read(data, scale, site)?, None, None),
    };
    if let Some(profile) = profile {
        to_srgb(&mut pixels.data, &profile);
    }
    match exif.as_deref().and_then(Orientation::from_exif_chunk) {
        None | Some(Orientation::NoTransforms) => Some(pixels),
        // Its columns are others.
        Some(_) if pixels.cut.is_some() => decode_of(data, scale.whole(), site),
        Some(o) => Some(turn(&pixels, o)),
    }
}

/// Decodes at full size if there are at most `most` pixels.
pub(crate) fn decode_within(data: &[u8], most: u64) -> Option<Pixels> {
    let (w, h) = size(data).ok()?;
    let fits = u64::from(w) * u64::from(h) <= most;
    fits.then(|| decode(data, Scale::FULL)).flatten()
}

/// Pixels, their colours, and the Exif data.
type Picture = (Pixels, Option<Profile>, Option<Vec<u8>>);

/// Bytes of the result, and of what is needed besides.
pub(crate) fn cost((w, h): (u32, u32), scale: Scale, besides: u64) -> Option<u64> {
    let all = scale.columns(scale.of(w)).len() as u64 * u64::from(scale.of(h)) * 4 + besides;
    (all <= MAX_DECODE_BYTES).then_some(all)
}

fn buffer(len: usize) -> PageVec<u8> {
    let mut v = PageVec::with_capacity(len);
    v.resize(len, 0);
    v
}

/// Only ordinary, unoriented JPEGs need no conversion for a PDF image.
pub(crate) fn pdf_jpeg(data: &[u8]) -> Option<&'static str> {
    if !data.starts_with(&[255, 216, 255]) || !data.ends_with(&[255, 217]) {
        return None;
    }
    let d = open_jpeg(data).ok()?;
    if d.icc_profile().is_some()
        || d.exif()
            .and_then(|e| Orientation::from_exif_chunk(e))
            .is_some_and(|o| o != Orientation::NoTransforms)
    {
        return None;
    }
    match d.input_colorspace()? {
        ColorSpace::Luma => Some("DeviceGray"),
        ColorSpace::YCbCr | ColorSpace::RGB => Some("DeviceRGB"),
        _ => None,
    }
}

fn read_jpeg(data: &[u8], scale: Scale) -> Option<Picture> {
    let mut d = open_jpeg(data).ok()?;
    let size = d.dimensions()?;
    let size = (size.0 as u32, size.1 as u32);
    let profile = d.icc_profile().map(Profile::Icc);
    let exif = d.exif().cloned();
    let area = u64::from(size.0) * u64::from(size.1);
    let progressive = is_progressive(data);
    // The pixels per block that are enough.
    let n = [1, 2, 4].into_iter().find(|n| scale.num * 8 <= scale.den * n);
    if let Some(n) = n {
        // Low frequencies as 16 bits and a mark for each coefficient, for up
        // to three samples per pixel.
        let kept = if progressive { area / 64 * 3 * (u64::from(n * n) * 2 + 8) } else { 0 };
        let _live = Live::new(cost(size, scale, kept)?);
        if let Some(p) = jpeg::decode(data, n as usize, scale, MAX_DECODE_BYTES as usize) {
            return Some((p, profile, exif));
        }
    }
    // Four inks with a profile of their own: made into sRGB by it.
    let inks = match (d.input_colorspace(), d.icc_profile()) {
        (Some(ColorSpace::CMYK | ColorSpace::YCCK), Some(icc)) => crate::color::cmyk_to_srgb(&icc),
        _ => None,
    };
    let (profile, inks) = match inks {
        Some(t) => match open_jpeg_as(data, true) {
            Ok(again) => {
                d = again;
                (None, Some(t))
            }
            Err(_) => (profile, None),
        },
        None => (profile, None),
    };
    let channels = if inks.is_some() { 4 } else if d.options().jpeg_get_out_colorspace() == ColorSpace::Luma { 1 } else { 3 };
    let _live = Live::new(cost(size, scale, if progressive { area * 6 } else { 0 })?);
    let row = size.0 as usize * channels;
    let mut out = Shrink::new(size, if inks.is_some() { 3 } else { channels }, scale);
    let mut rows = vec![0; row * 40];
    let mut done = 0;
    let mut lines = d.scanline_output();
    let mut rgb = vec![0; size.0 as usize * 3];
    while let Ok(ScanlineReadStatus::RowsProcessed { rows: n @ 1.. }) = lines.read_scanlines(&mut rows, row) {
        for r in rows.chunks_exact(row).take(n) {
            match &inks {
                Some(t) => {
                    if !crate::color::inks_row(&**t, r, &mut rgb) {
                        return None;
                    }
                    out.push(&rgb);
                }
                None => out.push(r),
            }
        }
        done += n;
    }
    if done == 0 {
        // Its height may only come at the end.
        let mut d = open_jpeg(data).ok()?;
        let mut all = buffer(row * size.1 as usize);
        d.decode_into(&mut all).ok()?;
        all.chunks_exact(row).for_each(|r| out.push(r));
    }
    Some((out.finish(), profile, exif))
}

fn is_progressive(data: &[u8]) -> bool {
    let mut at = 2;
    while let Some(&[0xff, marker, high, low]) = data.get(at..).and_then(|d| d.first_chunk::<4>()) {
        match marker {
            0xc2 | 0xc6 | 0xca | 0xce => return true,
            0xc0..=0xcf if !matches!(marker, 0xc4 | 0xc8 | 0xcc) => return false,
            0xff => at += 1,
            _ => at += 2 + usize::from(u16::from_be_bytes([high, low])),
        }
    }
    false
}

fn read_png(data: &[u8], scale: Scale) -> Option<Picture> {
    use png::{BitDepth, ColorType};
    let mut d = open_png(data).ok()?;
    let info = d.info();
    let size = (info.width, info.height);
    let interlaced = info.interlaced;
    let profile = png_profile(info);
    let exif = info.exif_metadata.as_ref().map(|e| e.to_vec());
    let channels = match d.output_color_type() {
        (ColorType::Grayscale, BitDepth::Eight) => 1,
        (ColorType::GrayscaleAlpha, BitDepth::Eight) => 2,
        (ColorType::Rgb, BitDepth::Eight) => 3,
        (ColorType::Rgba, BitDepth::Eight) => 4,
        _ => return None,
    };
    let row = size.0 as usize * channels;
    let all = if interlaced { row * size.1 as usize } else { 0 };
    let _live = Live::new(cost(size, scale, all as u64)?);
    let mut out = Shrink::new(size, channels, scale);
    if interlaced {
        let mut all = buffer(all);
        // What is damaged stays transparent, or black without alpha.
        if d.next_frame(&mut all).is_err() && all.iter().all(|b| *b == 0) {
            return None;
        }
        all.chunks_exact(row).for_each(|r| out.push(r));
    } else {
        let mut done = 0;
        while let Ok(Some(r)) = d.next_row() {
            out.push(r.data());
            done += 1;
        }
        if done == 0 {
            return None;
        }
    }
    Some((out.finish(), profile, exif))
}

/// The colours of a PNG. The first of these chunks that is there counts
/// (PNG 3, section 4.3): cICP, iCCP, sRGB, gAMA with cHRM.
fn png_profile(info: &png::Info) -> Option<Profile> {
    // Pixels in the narrow range of video are not for a PNG; browsers show
    // them as if nothing was said.
    if let Some(c) = info.coding_independent_code_points.filter(|c| c.is_video_full_range_image) {
        return Some(Profile::Codes(c.color_primaries, c.transfer_function));
    }
    if let Some(icc) = &info.icc_profile {
        return Some(Profile::Icc(icc.to_vec()));
    }
    let gamma = info.gama_chunk.filter(|_| info.srgb.is_none())?.into_scaled();
    let places = info.chrm_chunk.map(|c| [c.white, c.red, c.green, c.blue].map(|p| (p.0.into_scaled(), p.1.into_scaled())));
    Some(Profile::Gamma(gamma, places))
}

/// The first frame.
fn read_gif(data: &[u8], scale: Scale) -> Option<Pixels> {
    let mut d = open_gif(data).ok()?;
    let size = (u32::from(d.width()), u32::from(d.height()));
    let frame = d.next_frame_info().ok()??;
    let (left, top) = (usize::from(frame.left), u32::from(frame.top));
    let (width, height) = (usize::from(frame.width), u32::from(frame.height));
    let (clear, interlaced) = (frame.transparent, frame.interlaced);
    if width == 0 || height == 0 {
        return None;
    }
    let mut colors = [[0u8; 4]; 256];
    for (i, (to, c)) in colors.iter_mut().zip(d.palette().ok()?.as_chunks::<3>().0).enumerate() {
        if clear.map(usize::from) != Some(i) {
            *to = [c[0], c[1], c[2], 255];
        }
    }
    // Reading the frame in one piece: `fill_buffer` of the `gif` crate stops
    // early on some streams if the buffer is a row (found with a 10 x 11
    // frame of random colours).
    let all = width * height as usize;
    let _live = Live::new(cost(size, scale, all as u64)?);
    let mut all = buffer(all);
    let mut rows = None;
    if d.read_into_buffer(&mut all).is_err() {
        if interlaced {
            return None;
        }
        // Damage: the rows that come before it are still good.
        let mut again = open_gif(data).ok()?;
        again.next_frame_info().ok()??;
        rows = Some(again);
    }
    let whole = clear.is_none() && left == 0 && top == 0 && (width as u32, height) == size;
    let mut out = Shrink::new(size, if whole { 3 } else { 4 }, scale);
    let mut opaque = vec![[0u8; 3]; if whole { width } else { 0 }];
    let mut indices = vec![0u8; width];
    let mut line = vec![[0u8; 4]; size.0 as usize];
    for y in 0..size.1 {
        if y < top || y - top >= height {
            line.fill([0; 4]);
        } else {
            let row = if let Some(d) = rows.as_mut() {
                match d.fill_buffer(&mut indices) {
                    Ok(true) => {}
                    _ if y == top => return None,
                    _ => break,
                }
                &indices[..]
            } else {
                let at = (y - top) as usize * width;
                &all[at..at + width]
            };
            if whole {
                for (px, i) in opaque.iter_mut().zip(row) {
                    let [r, g, b, _] = colors[usize::from(*i)];
                    *px = [r, g, b];
                }
                out.push(opaque.as_flattened());
                continue;
            }
            for (px, i) in line.iter_mut().skip(left).zip(row) {
                *px = colors[usize::from(*i)];
            }
        }
        out.push(line.as_flattened());
    }
    Some(out.finish())
}

fn read_webp(data: &[u8], scale: Scale) -> Option<Picture> {
    let mut d = match open_webp(data).ok()? {
        AnyWebP::Whole(d) => d,
        AnyWebP::CutOff(c) => {
            let profile = c.profile.map(|p| Profile::Icc(p.to_vec()));
            return Some((read_vp8(c.picture, c.size, scale)?, profile, c.exif.map(<[u8]>::to_vec)));
        }
    };
    let size = d.dimensions();
    let area = u64::from(size.0) * u64::from(size.1);
    d.set_memory_limit(MAX_METADATA);
    let profile = d.icc_profile().ok().flatten().map(Profile::Icc);
    let exif = d.exif_metadata().ok().flatten();
    d.set_memory_limit(MAX_DECODE_BYTES as usize);
    if d.is_lossy() && !d.is_animated() && !d.has_alpha() {
        return Some((read_vp8(chunk(data, b"VP8 ")?.0, size, scale)?, profile, exif));
    }
    let channels = if d.has_alpha() { 4 } else { 3 };
    let _live = Live::new(cost(size, scale, area * 6)?);
    let row = size.0 as usize * channels;
    let mut all = buffer(row * size.1 as usize);
    d.read_image(&mut all).ok()?;
    let mut out = Shrink::new(size, channels, scale);
    all.chunks_exact(row).for_each(|r| out.push(r));
    Some((out.finish(), profile, exif))
}

fn read_vp8(data: &[u8], size: (u32, u32), scale: Scale) -> Option<Pixels> {
    // Some rows of blocks, and little for each of them.
    let _live = Live::new(cost(size, scale, u64::from(size.0) * 48)?);
    let d = vp8::Decoder::new(data)?;
    if (d.width as u32, d.height as u32) != size {
        return None;
    }
    lines_to_rgb(d, scale)
}

/// A file with a `VP8X` head that ends in its lossy picture, or in the chunks
/// after it. The decoder of the other files wants all chunks that the head
/// names before it opens one.
struct CutOff<'a> {
    size: (u32, u32),
    picture: &'a [u8],
    profile: Option<&'a [u8]>,
    exif: Option<&'a [u8]>,
}

impl<'a> CutOff<'a> {
    fn new(data: &'a [u8]) -> Option<Self> {
        const ALPHA_OR_ANIMATION: u8 = 0x12;
        let len = u32::from_le_bytes(*data.get(4..)?.first_chunk()?) as usize;
        let head = data.get(12..)?.strip_prefix(b"VP8X\x0a\0\0\0")?.first_chunk::<10>()?;
        let ends_early = len > data.len() - 8;
        if !ends_early || head[0] & ALPHA_OR_ANIMATION != 0 || chunk(data, b"VP8L").is_some() {
            return None;
        }
        let side = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], 0]) + 1;
        let whole = |name| chunk(data, name).filter(|c| c.1 && c.0.len() <= MAX_METADATA).map(|c| c.0);
        Some(Self {
            size: (side(4), side(7)),
            picture: chunk(data, b"VP8 ")?.0,
            profile: whole(b"ICCP"),
            exif: whole(b"EXIF"),
        })
    }
}

/// What there is of a chunk of a RIFF file, and whether that is all of it.
fn chunk<'a>(data: &'a [u8], name: &[u8; 4]) -> Option<(&'a [u8], bool)> {
    let mut rest = data.get(12..)?;
    loop {
        let (head, body) = rest.split_first_chunk::<8>()?;
        let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        if head.starts_with(name) {
            return Some((&body[..len.min(body.len())], len <= body.len()));
        }
        rest = body.get(len.checked_add(len % 2)?..)?;
    }
}

/// Converts lines with a quarter of the chroma samples (RFC 6386), smoothly
/// enlarged: each pixel takes 9, 3, 3 and 1 parts of the four around it.
fn lines_to_rgb(d: vp8::Decoder, scale: Scale) -> Option<Pixels> {
    let (w, h) = (d.width, d.height);
    let half = w.div_ceil(2);
    let mut out = Shrink::new((w as u32, h as u32), 3, scale);
    let mut line = vec![0u8; w * 3];
    // Averaged as they are, and each sample of chroma for four pixels.
    // Averaging makes that as smooth.
    let coarse = scale.num * 2 <= scale.den;
    // Each pixel has a sample on its own side and one further away.
    let far = |i: usize| if i.is_multiple_of(2) { (i / 2).saturating_sub(1) } else { (i / 2 + 1).min(half - 1) };
    let mut sums = [vec![0u16; half], vec![0u16; half]];
    let count = d.lines(|l| {
        if coarse {
            let chroma = l.blue[0].iter().zip(l.red[0]);
            for ((px, l), (u, v)) in line.chunks_mut(6).zip(l.luma.chunks(2)).zip(chroma) {
                for (px, l) in px.as_chunks_mut::<3>().0.iter_mut().zip(l) {
                    *px = [*l, *u, *v];
                }
            }
            return out.push(&line);
        }
        for (sums, [near, far]) in sums.iter_mut().zip([l.blue, l.red]) {
            for ((s, a), b) in sums.iter_mut().zip(near).zip(far) {
                *s = 3 * u16::from(*a) + u16::from(*b);
            }
        }
        for (x, (px, l)) in line.as_chunks_mut::<3>().0.iter_mut().zip(l.luma).enumerate() {
            let (near, far) = (x / 2, far(x));
            let chroma = |s: &[u16]| i32::from((3 * s[near] + s[far] + 8) / 16);
            *px = studio_to_rgb(i32::from(*l), chroma(&sums[0]), chroma(&sums[1]));
        }
        out.push(&line);
    });
    if count == 0 {
        return None;
    }
    let mut out = out.finish();
    if coarse {
        // What is missing of a damaged picture stays clear.
        for px in out.data.as_chunks_mut::<4>().0.iter_mut().filter(|px| px[3] > 0) {
            let [r, g, b] = studio_to_rgb(px[0].into(), px[1].into(), px[2].into());
            *px = [r, g, b, 255];
        }
    }
    Some(out)
}

/// ITU-R BT.601 with luma from 16 to 235 and chroma from 16 to 240. Factors in
/// 1/16384, sums in 1/64.
#[inline]
fn studio_to_rgb(y: i32, u: i32, v: i32) -> [u8; 3] {
    let part = |v: i32, factor: i32| (v * factor) >> 8;
    let byte = |v: i32| (v >> 6).clamp(0, 255) as u8;
    let y = part(y, 19_077);
    [
        byte(y + part(v, 26_149) - 14_234),
        byte(y - part(u, 6_419) - part(v, 13_320) + 8_708),
        byte(y + part(u, 33_050) - 17_685),
    ]
}

/// Applies the Exif orientation.
fn turn(from: &Pixels, orientation: Orientation) -> Pixels {
    let (w, h) = (from.width as usize, from.height as usize);
    let swap = swaps_axes(orientation);
    let (width, height) = if swap { (h, w) } else { (w, h) };
    // Where the first pixel of the result comes from, and what is one to the
    // right and one down.
    let (w1, h1) = (w as isize - 1, h as isize - 1);
    let (first, right, down): ((isize, isize), (isize, isize), (isize, isize)) = match orientation {
        Orientation::NoTransforms => ((0, 0), (1, 0), (0, 1)),
        Orientation::FlipHorizontal => ((w1, 0), (-1, 0), (0, 1)),
        Orientation::Rotate180 => ((w1, h1), (-1, 0), (0, -1)),
        Orientation::FlipVertical => ((0, h1), (1, 0), (0, -1)),
        Orientation::Rotate90 => ((0, h1), (0, -1), (1, 0)),
        Orientation::Rotate270 => ((w1, 0), (0, 1), (-1, 0)),
        Orientation::Rotate90FlipH => ((0, 0), (0, 1), (1, 0)),
        Orientation::Rotate270FlipH => ((w1, h1), (0, -1), (-1, 0)),
    };
    let place = |(x, y): (isize, isize)| y * w as isize + x;
    let (first, right, down) = (place(first), place(right), place(down));
    let source = from.data.as_chunks::<4>().0;
    let mut data = PageVec::with_capacity(from.data.len());
    let mut line = Vec::with_capacity(width * 4);
    for y in 0..height as isize {
        line.clear();
        for x in 0..width as isize {
            let at = first + y * down + x * right;
            line.extend_from_slice(&source.get(at as usize).copied().unwrap_or_default());
        }
        data.extend_from_slice(&line);
    }
    Pixels { cut: None, width: width as u32, height: height as u32, data }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, ImageFormat, RgbaImage};

    fn picture(w: u32, h: u32, alpha: bool) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, y| {
            let a = if alpha { (x * 9 + y) as u8 } else { 255 };
            image::Rgba([(x * 5) as u8, (y * 3) as u8, ((x ^ y) * 4) as u8, a])
        })
    }

    fn encode(image: &RgbaImage, format: ImageFormat, alpha: bool) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        let image = DynamicImage::ImageRgba8(image.clone());
        let image = if alpha { image } else { DynamicImage::ImageRgb8(image.into_rgb8()) };
        image.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    fn lossy(image: &RgbaImage) -> Vec<u8> {
        let mut out = Vec::new();
        let mut e = image_webp::WebPEncoder::new(&mut out);
        let mut params = image_webp::EncoderParams::default();
        params.use_lossy = true;
        params.lossy_quality = 80;
        e.set_params(params);
        let rgb = DynamicImage::ImageRgba8(image.clone()).into_rgb8();
        e.encode(&rgb, image.width(), image.height(), image_webp::ColorType::Rgb8).unwrap();
        out
    }

    /// What the `image` crate makes of it, premultiplied.
    fn whole(data: &[u8]) -> Vec<u8> {
        let mut all = image::load_from_memory(data).unwrap().into_rgba8().into_raw();
        crate::images::premultiply(&mut all);
        all
    }

    #[test]
    fn rows_give_the_same_pixels_as_whole_pictures() {
        for (w, h) in [(1, 1), (2, 3), (33, 17), (64, 80), (131, 97)] {
            for alpha in [false, true] {
                let image = picture(w, h, alpha);
                let mut files = vec![lossy(&image)];
                for f in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::Gif, ImageFormat::WebP] {
                    files.push(encode(&image, f, alpha && f != ImageFormat::Jpeg));
                }
                for (i, data) in files.iter().enumerate() {
                    let p = decode(data, Scale::FULL).unwrap();
                    assert_eq!((p.width, p.height), (w, h));
                    assert!(*p.data == whole(data), "file {i} of {w}x{h}, alpha {alpha}");
                }
            }
        }
    }

    #[test]
    fn small_pictures_look_like_large_ones() {
        // Smooth, so that all ways of averaging give about the same.
        let image = RgbaImage::from_fn(512, 384, |x, y| image::Rgba([(x / 2) as u8, (y / 2) as u8, 90, 255]));
        let mut files = vec![lossy(&image)];
        for f in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::WebP] {
            files.push(encode(&image, f, false));
        }
        for data in files {
            let full = decode(&data, Scale::FULL).unwrap();
            for (num, den) in [(3, 4), (1, 2), (3, 8), (1, 3), (1, 5), (1, 8), (9, 128), (1, 16)] {
                let scale = Scale::new(num, den);
                let p = decode(&data, scale).unwrap();
                assert_eq!((p.width, p.height), (scale.of(512), scale.of(384)));
                let mut want = Shrink::new((512, 384), 4, scale);
                full.data.chunks_exact(512 * 4).for_each(|r| want.push(r));
                let off = p.data.iter().zip(&*want.finish().data).map(|(a, b)| a.abs_diff(*b)).max();
                assert!(off <= Some(3), "{num}/{den}: {off:?}");
            }
        }
    }

    /// A CMYK file with the Generic CMYK profile of macOS, made from (0, 170, 0).
    /// Chrome 158 shows it as (80, 167, 72); without the profile it is (77, 240, 3).
    #[test]
    fn cmyk_with_a_profile_uses_it() {
        let data = include_bytes!("../tests/data/cmyk-profile-green.jpg");
        let p = decode(data, Scale::FULL).unwrap();
        let at = (4 * p.width as usize + 4) * 4;
        let px = &p.data[at..at + 4];
        for (got, want) in px.iter().zip([80, 167, 72, 255]) {
            assert!(got.abs_diff(want) <= 6, "{px:?}");
        }
        // Reduced sizes take the same way.
        let small = decode(data, Scale::new(1, 4)).unwrap();
        assert_eq!((small.width, small.height), (8, 8));
        assert!(small.data[0].abs_diff(80) <= 6 && small.data[1].abs_diff(167) <= 6);
    }

    #[test]
    fn orientations_turn_like_the_image_crate() {
        let from = picture(5, 3, false);
        let pixels = Pixels { cut: None, width: 5, height: 3, data: from.as_raw().as_slice().into() };
        for i in 1..=8 {
            let o = Orientation::from_exif(i).unwrap();
            let mut want = DynamicImage::ImageRgba8(from.clone());
            want.apply_orientation(o);
            let got = turn(&pixels, o);
            assert_eq!((got.width, got.height), (want.width(), want.height()));
            assert!(*got.data == *want.into_rgba8().as_raw(), "{o:?}");
        }
    }

    #[test]
    fn damage_leaves_what_came_before() {
        let image = picture(64, 64, false);
        let mut files = vec![lossy(&image)];
        files.extend([ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::Gif].map(|f| encode(&image, f, false)));
        for (f, data) in files.iter().enumerate() {
            let good = decode(data, Scale::FULL).unwrap();
            let cut = decode(&data[..data.len() * 3 / 4], Scale::FULL).unwrap();
            assert_eq!(good.data[..64 * 4 * 8], cut.data[..64 * 4 * 8], "{f}");
            assert_eq!(cut.data[64 * 4 * 63..], [0; 64 * 4], "{f}");
        }
    }

    #[test]
    fn damage_never_panics() {
        let image = picture(40, 23, false);
        let mut files = vec![lossy(&image)];
        for f in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::Gif, ImageFormat::WebP] {
            files.push(encode(&image, f, false));
        }
        for good in files {
            for i in 0..good.len() {
                let mut flipped = good.clone();
                flipped[i] ^= 1 << (i % 8);
                for data in [&good[..i], &flipped] {
                    for (num, den) in [(1, 1), (1, 2), (11, 64), (1, 8)] {
                        let scale = Scale::new(num, den);
                        if let Some(p) = decode(data, scale) {
                            let (w, h) = size(data).unwrap();
                            let size = (p.width, p.height);
                            assert!(size == (scale.of(w), scale.of(h)), "{:?} {i} {} {num}/{den} {size:?} {w}x{h}", &good[..4], data.len());
                            assert_eq!(p.data.len(), size.0 as usize * size.1 as usize * 4);
                        }
                    }
                }
            }
        }
    }

    /// Sizes in headers cost nothing before there are pixels for them.
    #[test]
    fn huge_sizes_are_refused() {
        let mut png = encode(&picture(8, 8, false), ImageFormat::Png, false);
        for side in [30_000u32, 32_767, 40_000] {
            png[16..20].copy_from_slice(&side.to_be_bytes());
            png[20..24].copy_from_slice(&side.to_be_bytes());
            let crc = crc(&png[12..29]);
            png[29..33].copy_from_slice(&crc.to_be_bytes());
            assert_eq!(size(&png).is_ok(), side <= MAX_SIDE);
            assert!(decode(&png, Scale::FULL).is_none());
            // Small enough, but there is not a single row.
            assert!(decode(&png, Scale::new(1, 64)).is_none());
        }
    }

    fn crc(data: &[u8]) -> u32 {
        !data.iter().fold(!0u32, |c, b| {
            (0..8).fold(c ^ u32::from(*b), |c, _| if c & 1 == 1 { c >> 1 ^ 0xedb8_8320 } else { c >> 1 })
        })
    }
}
