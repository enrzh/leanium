//! Image storage and decoding.
//!
//! The store keeps the encoded file and decodes when an image is painted, at
//! a size that suits the destination. Decoded pixels are a cache with a byte
//! budget: evicted ones are decoded again when needed.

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
struct Pixels {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

struct Entry {
    /// `None` for images added as raw pixels.
    encoded: Option<Arc<[u8]>>,
    /// Size after applying the EXIF orientation.
    width: u32,
    height: u32,
    pixels: Option<Pixels>,
    /// The body is damaged; do not try again.
    failed: bool,
    used: u64,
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

    /// Adds a PNG, JPEG, GIF (first frame) or WebP file. Only the header is
    /// read; damage further on shows up as an image that paints nothing.
    pub fn add(&self, encoded: impl Into<Arc<[u8]>>) -> Result<ImageId, ImageError> {
        let encoded = encoded.into();
        let mut decoder = open(&encoded)?;
        let (mut width, mut height) = decoder.dimensions();
        if swaps_axes(decoder.orientation().unwrap_or(Orientation::NoTransforms)) {
            (width, height) = (height, width);
        }
        drop(decoder);
        check_size(width, height)?;
        let inner = &mut *self.inner.borrow_mut();
        inner.memory.encoded_bytes += encoded.len();
        Ok(inner.insert(Entry {
            encoded: Some(encoded),
            width,
            height,
            pixels: None,
            failed: false,
            used: 0,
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
            encoded: None,
            width,
            height,
            pixels: Some(Pixels {
                width,
                height,
                data: rgba,
            }),
            failed: false,
            used: 0,
        }))
    }

    /// Natural size in pixels, with the EXIF orientation applied.
    pub fn size(&self, id: ImageId) -> Option<(u32, u32)> {
        let inner = self.inner.borrow();
        inner.entries.get(&id).map(|e| (e.width, e.height))
    }

    /// Forgets an image. Display lists that still use it paint nothing there.
    pub fn remove(&self, id: ImageId) {
        let inner = &mut *self.inner.borrow_mut();
        let Some(entry) = inner.entries.remove(&id) else {
            return;
        };
        let pixels = entry.pixels.map_or(0, |p| p.data.len());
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
    /// natural size if that is smaller. They may be a reduced version of the image.
    pub(crate) fn with_pixels<R>(
        &self,
        id: ImageId,
        min_width: f32,
        min_height: f32,
        f: impl FnOnce(PixmapRef<'_>) -> R,
    ) -> Option<R> {
        let inner = &mut *self.inner.borrow_mut();
        inner.clock += 1;
        let clock = inner.clock;
        let entry = inner.entries.get_mut(&id)?;
        entry.used = clock;
        let factor = reduction(entry.width, entry.height, min_width, min_height);
        // Something finer than needed is fine; something coarser is not.
        let usable = entry
            .pixels
            .as_ref()
            .is_some_and(|p| p.width >= entry.width.div_ceil(factor));
        if !usable {
            if entry.failed {
                return None;
            }
            let encoded = entry.encoded.clone()?;
            if let Some(old) = entry.pixels.take() {
                inner.memory.decoded_bytes -= old.data.len();
            }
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
}

impl Inner {
    fn insert(&mut self, entry: Entry) -> ImageId {
        let id = ImageId(self.next);
        self.next += 1;
        self.entries.insert(id, entry);
        id
    }

    /// Drops least recently used pixels until `limit` holds, sparing `keep`.
    fn evict(&mut self, limit: usize, keep: Option<ImageId>) {
        if self.memory.decoded_bytes <= limit {
            return;
        }
        let mut victims: Vec<(u64, ImageId)> = self
            .entries
            .iter()
            .filter(|(id, e)| e.encoded.is_some() && e.pixels.is_some() && Some(**id) != keep)
            .map(|(id, e)| (e.used, *id))
            .collect();
        victims.sort_unstable_by_key(|v| v.0);
        for (_, id) in victims {
            if self.memory.decoded_bytes <= limit {
                break;
            }
            if let Some(p) = self.entries.get_mut(&id).and_then(|e| e.pixels.take()) {
                self.memory.decoded_bytes -= p.data.len();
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

fn decode_dynamic(data: &[u8]) -> Option<(DynamicImage, Orientation)> {
    let mut decoder = open(data).ok()?;
    if decoder.total_bytes() > MAX_DECODE_BYTES {
        return None;
    }
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    Some((DynamicImage::from_decoder(decoder).ok()?, orientation))
}

/// Decodes to premultiplied RGBA at full size.
pub(crate) fn decode_rgba(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let p = decode(data, 1)?;
    Some((p.width, p.height, p.data))
}

fn decode(data: &[u8], factor: u32) -> Option<Pixels> {
    let (image, orientation) = decode_dynamic(data)?;
    let (width, height) = (image.width(), image.height());
    // Reducing from the decoder's own layout avoids a full-size RGBA copy.
    let mut pixels = match image {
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
    };
    if orientation != Orientation::NoTransforms {
        let raw = image::RgbaImage::from_raw(pixels.width, pixels.height, pixels.data)?;
        let mut turned = DynamicImage::ImageRgba8(raw);
        turned.apply_orientation(orientation);
        pixels = Pixels {
            width: turned.width(),
            height: turned.height(),
            data: turned.into_rgba8().into_raw(),
        };
    }
    Some(pixels)
}

/// Averages `factor` x `factor` blocks into premultiplied RGBA. `channels` is
/// 1 (grey), 3 (RGB) or 4 (RGBA).
fn reduce(src: &[u8], channels: usize, width: u32, height: u32, factor: u32) -> Pixels {
    let (w, h, k) = (width as usize, height as usize, factor as usize);
    let (out_w, out_h) = (w.div_ceil(k), h.div_ceil(k));
    let mut data = Vec::with_capacity(out_w * out_h * 4);
    let mut sums = vec![[0u32; 5]; out_w];
    for rows in src.chunks(w * channels * k).take(out_h) {
        sums.fill([0; 5]);
        for row in rows.chunks_exact(w * channels) {
            for (x, px) in row.chunks_exact(channels).enumerate() {
                let s = &mut sums[x / k];
                let (r, g, b, a) = match *px {
                    [l] => (l, l, l, 255),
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
        for s in &sums {
            let n = s[4].max(1);
            let alpha = (s[3] + n / 2) / n;
            let channel = |c: u32| ((c + n * 255 / 2) / (n * 255)).min(alpha) as u8;
            data.extend([channel(s[0]), channel(s[1]), channel(s[2]), alpha as u8]);
        }
    }
    data.resize(out_w * out_h * 4, 0);
    Pixels {
        width: out_w as u32,
        height: out_h as u32,
        data,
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
