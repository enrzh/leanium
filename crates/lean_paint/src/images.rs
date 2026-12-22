//! Image storage and decoding.
//!
//! The store keeps the encoded file and decodes when an image is painted, at
//! a size that suits the destination. Decoded pixels are a cache with a byte
//! budget: evicted ones are decoded again when needed.
//!
//! Reduced sizes avoid a full-size copy where the format allows it: JPEG skips
//! the high frequencies of its blocks, and PNG is averaged row by row.

use crate::svg::{self, IntrinsicSize, Request};
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageReader, Limits};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::io::Cursor;
use std::sync::Arc;
use tiny_skia::PixmapRef;

/// Identifies an image in an [`ImageStore`]. Ids are never reused.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ImageId(pub(crate) u32);

/// Why an image was rejected.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ImageError {
    /// The data is in no supported format, or its header is damaged.
    Unsupported(String),
    /// Width or height is zero or above the limit.
    BadSize,
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(why) => write!(f, "unsupported image: {why}"),
            Self::BadSize => f.write_str("image has an invalid size"),
        }
    }
}

impl std::error::Error for ImageError {}

/// Bytes held by an [`ImageStore`].
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ImageMemory {
    /// Encoded files. The buffers are shared with whoever passed them in.
    pub encoded_bytes: usize,
    /// Decoded pixels that count towards the budget.
    pub decoded_bytes: usize,
    /// Pixels added with [`ImageStore::add_rgba`], which cannot be evicted.
    pub raw_bytes: usize,
}

const MAX_SIDE: u32 = 32_767;
/// Bound on what one decode may allocate.
const MAX_DECODE_BYTES: u64 = 512 << 20;

/// Premultiplied RGBA pixels.
pub(crate) struct Pixels {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

struct Entry {
    /// `None` for images added as raw pixels.
    encoded: Option<Arc<[u8]>>,
    /// Size after applying the EXIF orientation.
    width: u32,
    height: u32,
    pixels: Option<Pixels>,
    /// Set for SVG documents.
    vector: Option<IntrinsicSize>,
    /// Drawings of an SVG document, oldest first.
    drawings: Vec<(Request, Pixels)>,
    /// The body is damaged; do not try again.
    failed: bool,
    used: u64,
}

impl Entry {
    fn new(encoded: Option<Arc<[u8]>>, width: u32, height: u32) -> Self {
        Self {
            encoded,
            width,
            height,
            pixels: None,
            vector: None,
            drawings: Vec::new(),
            failed: false,
            used: 0,
        }
    }

    fn pixel_bytes(&self) -> usize {
        let drawings: usize = self.drawings.iter().map(|d| d.1.data.len()).sum();
        self.pixels.as_ref().map_or(0, |p| p.data.len()) + drawings
    }
}

struct Inner {
    entries: HashMap<ImageId, Entry>,
    next: u32,
    clock: u64,
    memory: ImageMemory,
    budget: usize,
}

/// Holds images and decodes them on demand.
///
/// Methods take `&self`; the cache uses interior mutability.
pub struct ImageStore {
    inner: RefCell<Inner>,
}

impl Default for ImageStore {
    fn default() -> Self {
        Self::new(32 << 20)
    }
}

impl ImageStore {
    /// Creates a store that keeps up to `decoded_budget` bytes of decoded
    /// pixels. The image being painted always stays, even if it is larger.
    pub fn new(decoded_budget: usize) -> Self {
        Self {
            inner: RefCell::new(Inner {
                entries: HashMap::new(),
                next: 0,
                clock: 0,
                memory: ImageMemory::default(),
                budget: decoded_budget,
            }),
        }
    }

    /// Adds a PNG, JPEG, GIF (first frame), WebP or SVG file. Only the header
    /// is read; damage further on shows up as an image that paints nothing.
    ///
    /// SVG documents are drawn at the size they are painted at, so they stay
    /// sharp at any scale. Text in them is not drawn.
    pub fn add(&self, encoded: impl Into<Arc<[u8]>>) -> Result<ImageId, ImageError> {
        let encoded = encoded.into();
        if svg::looks_like_svg(&encoded) {
            return self.add_svg(encoded);
        }
        let mut decoder = open(&encoded)?;
        let (mut width, mut height) = decoder.dimensions();
        if swaps_axes(decoder.orientation().unwrap_or(Orientation::NoTransforms)) {
            (width, height) = (height, width);
        }
        drop(decoder);
        check_size(width, height)?;
        let inner = &mut *self.inner.borrow_mut();
        inner.memory.encoded_bytes += encoded.len();
        Ok(inner.insert(Entry::new(Some(encoded), width, height)))
    }

    fn add_svg(&self, encoded: Arc<[u8]>) -> Result<ImageId, ImageError> {
        let intrinsic = svg::intrinsic_size(&encoded)
            .ok_or_else(|| ImageError::Unsupported("damaged SVG document".into()))?;
        let (w, h) = svg::natural_size(&encoded, &intrinsic);
        let side = |v: f32| v.round().max(1.0) as u32;
        check_size(side(w), side(h))?;
        let inner = &mut *self.inner.borrow_mut();
        inner.memory.encoded_bytes += encoded.len();
        Ok(inner.insert(Entry {
            vector: Some(intrinsic),
            ..Entry::new(Some(encoded), side(w), side(h))
        }))
    }

    /// Adds straight-alpha RGBA pixels, four bytes each, row by row.
    pub fn add_rgba(
        &self,
        width: u32,
        height: u32,
        mut rgba: Vec<u8>,
    ) -> Result<ImageId, ImageError> {
        check_size(width, height)?;
        if rgba.len() as u64 != u64::from(width) * u64::from(height) * 4 {
            return Err(ImageError::BadSize);
        }
        premultiply(&mut rgba);
        let inner = &mut *self.inner.borrow_mut();
        inner.memory.raw_bytes += rgba.len();
        Ok(inner.insert(Entry {
            pixels: Some(Pixels {
                width,
                height,
                data: rgba,
            }),
            ..Entry::new(None, width, height)
        }))
    }

    /// Natural size in pixels, with the EXIF orientation applied.
    pub fn size(&self, id: ImageId) -> Option<(u32, u32)> {
        let inner = self.inner.borrow();
        inner.entries.get(&id).map(|e| (e.width, e.height))
    }

    /// The size an image declares, for layout (CSS Images 3 section 4.1). An
    /// SVG document may have only some of the parts, for example a ratio but
    /// no width; [`size`](Self::size) then fills in the size of its `viewBox`.
    pub fn intrinsic_size(&self, id: ImageId) -> Option<IntrinsicSize> {
        let inner = self.inner.borrow();
        let e = inner.entries.get(&id)?;
        let (w, h) = (e.width as f32, e.height as f32);
        Some(e.vector.unwrap_or(IntrinsicSize {
            width: Some(w),
            height: Some(h),
            ratio: Some(w / h),
        }))
    }

    /// Whether an image is an SVG document.
    pub(crate) fn is_vector(&self, id: ImageId) -> bool {
        let inner = self.inner.borrow();
        inner.entries.get(&id).is_some_and(|e| e.vector.is_some())
    }

    /// The limit for decoded pixels.
    pub(crate) fn budget(&self) -> usize {
        self.inner.borrow().budget
    }

    /// Forgets an image. Display lists that still use it paint nothing there.
    pub fn remove(&self, id: ImageId) {
        let inner = &mut *self.inner.borrow_mut();
        let Some(entry) = inner.entries.remove(&id) else {
            return;
        };
        let pixels = entry.pixel_bytes();
        match entry.encoded {
            Some(e) => {
                inner.memory.encoded_bytes -= e.len();
                inner.memory.decoded_bytes -= pixels;
            }
            None => inner.memory.raw_bytes -= pixels,
        }
    }

    /// Drops all decoded pixels; they come back on the next paint.
    pub fn purge_decoded(&self) {
        let inner = &mut *self.inner.borrow_mut();
        inner.evict(0, None);
    }

    /// Bytes held, by category.
    pub fn memory_usage(&self) -> ImageMemory {
        self.inner.borrow().memory
    }

    /// Calls `f` with pixels at least `min_width` x `min_height` large, or at
    /// natural size if that is smaller. They may be a reduced version of the
    /// image, whose size depends only on the arguments. Not for SVG documents.
    pub(crate) fn with_pixels<R>(
        &self,
        id: ImageId,
        min_width: f32,
        min_height: f32,
        f: impl FnOnce(PixmapRef<'_>) -> R,
    ) -> Option<R> {
        let inner = &mut *self.inner.borrow_mut();
        let entry = inner.touch(id)?;
        let factor = reduction(entry.width, entry.height, min_width, min_height);
        let known = entry.pixels.as_ref();
        // Keeping to one size, even if there is a finer one, makes the result
        // independent of what was painted before.
        let usable = entry.encoded.is_none()
            || known.is_some_and(|p| {
                p.width == entry.width.div_ceil(factor) && p.height == entry.height.div_ceil(factor)
            });
        if !usable {
            if entry.failed {
                return None;
            }
            let encoded = entry.encoded.clone()?;
            let old = entry.pixels.take().map_or(0, |p| p.data.len());
            inner.memory.decoded_bytes -= old;
            let decoded = decode(&encoded, factor);
            let entry = inner.entries.get_mut(&id)?;
            let Some(pixels) = decoded else {
                entry.failed = true;
                return None;
            };
            let bytes = pixels.data.len();
            entry.pixels = Some(pixels);
            inner.memory.decoded_bytes += bytes;
            inner.evict(inner.budget, Some(id));
        }
        let pixels = inner.entries.get(&id)?.pixels.as_ref()?;
        PixmapRef::from_bytes(&pixels.data, pixels.width, pixels.height).map(f)
    }

    /// Calls `f` with a drawing of an SVG document.
    pub(crate) fn with_drawing<R>(
        &self,
        id: ImageId,
        request: Request,
        f: impl FnOnce(PixmapRef<'_>) -> R,
    ) -> Option<R> {
        let inner = &mut *self.inner.borrow_mut();
        let entry = inner.touch(id)?;
        if !entry.drawings.iter().any(|d| d.0 == request) {
            if entry.failed {
                return None;
            }
            let Some(pixels) = svg::rasterize(entry.encoded.as_ref()?, &request) else {
                entry.failed = true;
                return None;
            };
            let bytes = pixels.data.len();
            entry.drawings.push((request, pixels));
            inner.memory.decoded_bytes += bytes;
            inner.evict(inner.budget, Some(id));
            // Still too much: older drawings of the same document go as well.
            while inner.memory.decoded_bytes > inner.budget {
                let entry = inner.entries.get_mut(&id)?;
                if entry.drawings.len() < 2 {
                    break;
                }
                inner.memory.decoded_bytes -= entry.drawings.remove(0).1.data.len();
            }
        }
        let drawings = &inner.entries.get(&id)?.drawings;
        let pixels = &drawings.iter().find(|d| d.0 == request)?.1;
        PixmapRef::from_bytes(&pixels.data, pixels.width, pixels.height).map(f)
    }
}

impl Inner {
    fn insert(&mut self, entry: Entry) -> ImageId {
        let id = ImageId(self.next);
        self.next += 1;
        self.entries.insert(id, entry);
        id
    }

    /// Looks an image up and marks it as used.
    fn touch(&mut self, id: ImageId) -> Option<&mut Entry> {
        self.clock += 1;
        let entry = self.entries.get_mut(&id)?;
        entry.used = self.clock;
        Some(entry)
    }

    /// Drops least recently used pixels until `limit` holds, sparing `keep`.
    fn evict(&mut self, limit: usize, keep: Option<ImageId>) {
        if self.memory.decoded_bytes <= limit {
            return;
        }
        let mut victims: Vec<(u64, ImageId)> = self
            .entries
            .iter()
            .filter(|(id, e)| e.encoded.is_some() && e.pixel_bytes() > 0 && Some(**id) != keep)
            .map(|(id, e)| (e.used, *id))
            .collect();
        victims.sort_unstable_by_key(|v| v.0);
        for (_, id) in victims {
            if self.memory.decoded_bytes <= limit {
                break;
            }
            if let Some(e) = self.entries.get_mut(&id) {
                self.memory.decoded_bytes -= e.pixel_bytes();
                e.pixels = None;
                e.drawings = Vec::new();
            }
        }
    }
}

fn check_size(width: u32, height: u32) -> Result<(), ImageError> {
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
        return Err(ImageError::BadSize);
    }
    Ok(())
}

/// Largest power of two to divide the size by, up to 16, that still gives
/// at least the wanted size.
fn reduction(width: u32, height: u32, min_width: f32, min_height: f32) -> u32 {
    let mut factor = 1;
    while factor < 16 {
        let next = (factor * 2) as f32;
        if width as f32 / next < min_width.max(1.0) || height as f32 / next < min_height.max(1.0) {
            break;
        }
        factor *= 2;
    }
    factor
}

fn open(data: &[u8]) -> Result<impl ImageDecoder + '_, ImageError> {
    let mut reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(|e| ImageError::Unsupported(e.to_string()))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    reader
        .into_decoder()
        .map_err(|e| ImageError::Unsupported(e.to_string()))
}

fn swaps_axes(o: Orientation) -> bool {
    matches!(
        o,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

/// Decodes to premultiplied RGBA at full size.
pub(crate) fn decode_rgba(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let p = decode(data, 1)?;
    Some((p.width, p.height, p.data))
}

fn decode(data: &[u8], factor: u32) -> Option<Pixels> {
    let mut decoder = open(data).ok()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    // The special paths give up on anything unusual, including damage.
    let reduced = match factor {
        1 => None,
        _ if data.starts_with(&[0xFF, 0xD8]) => reduce_jpeg(data, factor),
        _ if data.starts_with(b"\x89PNG") => reduce_png(data, factor),
        _ => None,
    };
    let pixels = match reduced {
        Some(p) => p,
        None => {
            if decoder.total_bytes() > MAX_DECODE_BYTES {
                return None;
            }
            convert(DynamicImage::from_decoder(decoder).ok()?, factor)
        }
    };
    if orientation == Orientation::NoTransforms {
        return Some(pixels);
    }
    let raw = image::RgbaImage::from_raw(pixels.width, pixels.height, pixels.data)?;
    let mut turned = DynamicImage::ImageRgba8(raw);
    turned.apply_orientation(orientation);
    Some(Pixels {
        width: turned.width(),
        height: turned.height(),
        data: turned.into_rgba8().into_raw(),
    })
}

fn convert(image: DynamicImage, factor: u32) -> Pixels {
    let (width, height) = (image.width(), image.height());
    // Reducing from the decoder's own layout avoids a full-size RGBA copy.
    match image {
        DynamicImage::ImageRgba8(i) if factor == 1 => {
            let mut data = i.into_raw();
            premultiply(&mut data);
            Pixels {
                width,
                height,
                data,
            }
        }
        DynamicImage::ImageRgba8(i) => reduce(i.as_raw(), 4, width, height, factor),
        DynamicImage::ImageRgb8(i) => reduce(i.as_raw(), 3, width, height, factor),
        DynamicImage::ImageLuma8(i) => reduce(i.as_raw(), 1, width, height, factor),
        other => reduce(other.into_rgba8().as_raw(), 4, width, height, factor),
    }
}

/// Decodes a JPEG at an eighth, a quarter or half of its size by using only
/// the low frequencies of each block.
fn reduce_jpeg(data: &[u8], factor: u32) -> Option<Pixels> {
    use jpeg_decoder::PixelFormat;
    let mut decoder = jpeg_decoder::Decoder::new(data);
    decoder.set_max_decoding_buffer_size(MAX_DECODE_BYTES as usize);
    decoder.read_info().ok()?;
    let info = decoder.info()?;
    let channels = match info.pixel_format {
        PixelFormat::L8 => 1,
        PixelFormat::RGB24 => 3,
        // The usual decoder knows the inverted colours of CMYK files.
        PixelFormat::L16 | PixelFormat::CMYK32 => return None,
    };
    let scale = factor.min(8) as u16;
    let (w, h) = (info.width.div_ceil(scale), info.height.div_ceil(scale));
    if decoder.scale(w, h).ok()? != (w, h) {
        return None;
    }
    let pixels = decoder.decode().ok()?;
    if pixels.len() != usize::from(w) * usize::from(h) * channels {
        return None;
    }
    let rest = factor / u32::from(scale);
    Some(reduce(&pixels, channels, w.into(), h.into(), rest))
}

/// Decodes a PNG row by row, keeping only the reduced rows.
fn reduce_png(data: &[u8], factor: u32) -> Option<Pixels> {
    use png::{BitDepth, ColorType, Transformations};
    let limits = png::Limits {
        bytes: MAX_DECODE_BYTES as usize,
    };
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(data), limits);
    decoder.set_transformations(Transformations::EXPAND | Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    if info.interlaced || info.is_animated() {
        return None;
    }
    let (width, height) = (info.width, info.height);
    let channels = match reader.output_color_type() {
        (ColorType::Grayscale, BitDepth::Eight) => 1,
        (ColorType::GrayscaleAlpha, BitDepth::Eight) => 2,
        (ColorType::Rgb, BitDepth::Eight) => 3,
        (ColorType::Rgba, BitDepth::Eight) => 4,
        _ => return None,
    };
    let mut reducer = Reducer::new(width, height, channels, factor);
    while let Some(row) = reader.next_row().ok()? {
        reducer.push(row.data());
    }
    Some(reducer.finish())
}

/// Averages `factor` x `factor` blocks into premultiplied RGBA. `channels` is
/// 1 (grey), 2 (grey and alpha), 3 (RGB) or 4 (RGBA).
fn reduce(src: &[u8], channels: usize, width: u32, height: u32, factor: u32) -> Pixels {
    let mut reducer = Reducer::new(width, height, channels, factor);
    for row in src.chunks_exact(width as usize * channels) {
        reducer.push(row);
    }
    reducer.finish()
}

struct Reducer {
    channels: usize,
    factor: usize,
    width: u32,
    height: u32,
    /// Sums per output pixel: colour times alpha, alpha, count.
    sums: Vec<[u32; 5]>,
    /// Rows in `sums`.
    rows: usize,
    data: Vec<u8>,
}

impl Reducer {
    fn new(width: u32, height: u32, channels: usize, factor: u32) -> Self {
        let (width, height) = (width.div_ceil(factor), height.div_ceil(factor));
        Self {
            channels,
            factor: factor as usize,
            width,
            height,
            sums: vec![[0; 5]; width as usize],
            rows: 0,
            data: Vec::with_capacity(width as usize * height as usize * 4),
        }
    }

    fn push(&mut self, row: &[u8]) {
        let blocks = row.chunks(self.channels * self.factor);
        for (s, block) in self.sums.iter_mut().zip(blocks) {
            for px in block.chunks_exact(self.channels) {
                let (r, g, b, a) = match *px {
                    [l] => (l, l, l, 255),
                    [l, a] => (l, l, l, a),
                    [r, g, b] => (r, g, b, 255),
                    [r, g, b, a] => (r, g, b, a),
                    _ => (0, 0, 0, 0),
                };
                let a = u32::from(a);
                s[0] += u32::from(r) * a;
                s[1] += u32::from(g) * a;
                s[2] += u32::from(b) * a;
                s[3] += a;
                s[4] += 1;
            }
        }
        self.rows += 1;
        if self.rows == self.factor {
            self.flush();
        }
    }

    fn flush(&mut self) {
        for s in &mut self.sums {
            let n = s[4].max(1);
            let alpha = (s[3] + n / 2) / n;
            let channel = |c: u32| ((c + n * 255 / 2) / (n * 255)).min(alpha) as u8;
            self.data
                .extend([channel(s[0]), channel(s[1]), channel(s[2]), alpha as u8]);
            *s = [0; 5];
        }
        self.rows = 0;
    }

    fn finish(mut self) -> Pixels {
        if self.rows > 0 {
            self.flush();
        }
        let size = self.width as usize * self.height as usize * 4;
        self.data.resize(size, 0);
        Pixels {
            width: self.width,
            height: self.height,
            data: self.data,
        }
    }
}

fn premultiply(rgba: &mut [u8]) {
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = u32::from(px[3]);
        if a < 255 {
            for c in &mut px[..3] {
                *c = crate::geometry::div255(u32::from(*c) * a);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reduction_never_goes_below_the_wanted_size() {
        assert_eq!(reduction(1000, 1000, 500.0, 500.0), 2);
        assert_eq!(reduction(1000, 1000, 501.0, 501.0), 1);
        assert_eq!(reduction(1000, 100, 100.0, 100.0), 1);
        assert_eq!(reduction(100_000, 100_000, 1.0, 1.0), 16);
        assert_eq!(reduction(10, 10, f32::NAN, f32::NAN), 8);
    }

    #[test]
    fn reduce_averages_premultiplied() {
        // Opaque red and transparent green average to half-transparent red.
        let p = reduce(&[255, 0, 0, 255, 0, 255, 0, 0], 4, 2, 1, 2);
        assert_eq!((p.width, p.height), (1, 1));
        assert_eq!(p.data, [128, 0, 0, 128]);
        // An odd width keeps its last column.
        let p = reduce(&[10, 20, 30], 1, 3, 1, 2);
        assert_eq!(p.data, [15, 15, 15, 255, 30, 30, 30, 255]);
    }
}
