//! Glyph outlines, rasterisation and the glyph cache.

use crate::decode;
use crate::fonts::{clean_size, scaled_metrics, FontContext, FontId, FontMetrics, SharedFont};
use crate::images::decode_rgba;
use crate::shared::FontSnapshot;
use image::imageops::FilterType;
use lean_mem::BudgetedCache;
use skrifa::font::glyph::bitmap::{BitmapSource, Origin, Pixels};
use skrifa::{DrawMemory, Font, GlyphId, PathSink, ScalerFont};
use std::cell::{Cell, RefCell};
use std::hash::{BuildHasherDefault, Hash, Hasher};
use tiny_skia::{Path, PathBuilder, PathSegment, Point};

/// Horizontal subpixel positions per pixel.
pub(crate) const SUBPIXELS: u8 = 4;
/// Larger glyphs are filled as paths instead of being cached.
pub(crate) const MAX_CACHED_PPEM: f32 = 200.0;
/// Largest side of a glyph image.
const MAX_SIDE: f32 = 1024.0;
/// Largest side of a picture that a glyph is made from. Those of emoji have
/// up to some hundred pixels.
const MAX_SOURCE: u32 = 2048;

/// The fonts of a display list, as the painter sees them. The context of the
/// page thread and the snapshot of a raster thread both provide it.
pub(crate) trait Fonts {
    /// Calls `f` with the image of a glyph, from the cache if possible.
    fn glyph(&self, key: GlyphKey, f: &mut dyn FnMut(&GlyphImage));
    /// The shared parts of a font, for what is not cached.
    fn face(&self, id: FontId) -> Option<SharedFont>;
    /// Metrics of a font at a size.
    fn font_metrics(&self, id: FontId, size_px: f32) -> FontMetrics;
    /// The cache, for the fonts of a nested list.
    fn cache(&self) -> &RefCell<GlyphCache>;
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct GlyphKey {
    /// A [`FontId`], or the number of the face in the cache of a raster thread.
    pub font: u32,
    pub ppem_bits: u32,
    pub glyph: u16,
    pub subpixel: u8,
}

impl Hash for GlyphKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let size = u64::from(self.ppem_bits) ^ u64::from(self.font).rotate_left(20);
        let glyph = u64::from(self.glyph) << 8 | u64::from(self.subpixel);
        state.write_u64(size << 32 | (size >> 32) << 24 | glyph);
    }
}

/// Hashes one integer with a multiplication, several times faster than the
/// default. For small tables whose keys a page does not choose freely.
#[derive(Clone, Copy, Default)]
pub(crate) struct QuickHasher(u64);

impl Hasher for QuickHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.write_u64(u64::from(*b));
        }
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(u64::from(v));
    }
    fn write_u64(&mut self, v: u64) {
        let product = u128::from(self.0 ^ v ^ 0x9E37_79B9_7F4A_7C15) * 0xD6E8_FEB8_6659_FD93;
        self.0 = product as u64 ^ (product >> 64) as u64;
    }
}

pub(crate) type QuickState = BuildHasherDefault<QuickHasher>;
type GlyphHasher = BuildHasherDefault<QuickHasher>;

/// A rasterised glyph. `left` and `top` place it relative to the pen, y down.
pub(crate) struct GlyphImage {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    /// True for premultiplied RGBA data, false for one coverage byte per pixel.
    pub color: bool,
    /// The rows last asked for by [`GlyphImage::ink`] and the columns there.
    /// The lines of a text are at the same height for all of its glyphs.
    pub band: Cell<[u8; 4]>,
    pub data: Box<[u8]>,
}

impl GlyphImage {
    fn empty() -> Self {
        Self {
            left: 0,
            top: 0,
            width: 0,
            height: 0,
            color: false,
            band: Cell::default(),
            data: Box::default(),
        }
    }
}

/// Rasterised glyphs on a [`BudgetedCache`] (clock eviction, byte budget).
///
/// A hit takes `&self`: one hash, one probe and a flag write. The cache is
/// small and its keys come from the page's own text, so the multiplicative
/// [`QuickHasher`] stays.
pub(crate) struct GlyphCache {
    cache: BudgetedCache<GlyphKey, GlyphImage, GlyphHasher>,
}

impl GlyphCache {
    pub fn new(budget: usize) -> Self {
        Self {
            cache: BudgetedCache::with_hasher(budget, GlyphHasher::default()),
        }
    }

    /// Bytes held, including the cache's per-entry overhead.
    pub fn bytes(&self) -> usize {
        self.cache.bytes()
    }

    /// Drops all glyphs and returns the table memory. Returns the bytes freed.
    pub fn clear(&mut self) -> usize {
        self.cache.purge()
    }

    /// Evicts down to `bytes`; returns the bytes freed.
    pub fn trim_to(&mut self, bytes: usize) -> usize {
        self.cache.trim_to(bytes)
    }

    /// Calls `f` with a cached image, or with a new one that is then cached.
    /// A hit costs no lock and no reference count.
    #[inline]
    pub fn with(
        cache: &RefCell<Self>,
        key: GlyphKey,
        make: impl FnOnce() -> Option<GlyphImage>,
        f: &mut dyn FnMut(&GlyphImage),
    ) {
        if let Some(hit) = cache.borrow().cache.get(&key) {
            return f(hit);
        }
        let image = make().unwrap_or_else(GlyphImage::empty);
        f(&image);
        cache.borrow_mut().insert(key, image);
    }

    fn insert(&mut self, key: GlyphKey, image: GlyphImage) {
        let cost = image.data.len();
        // A glyph that does not fit is simply not cached.
        let _ = self.cache.insert(key, image, cost);
    }
}

impl Fonts for FontContext {
    fn glyph(&self, key: GlyphKey, f: &mut dyn FnMut(&GlyphImage)) {
        let make = || self.share(FontId(key.font))?.rasterize(&key);
        GlyphCache::with(&self.glyphs, key, make, f);
    }

    fn face(&self, id: FontId) -> Option<SharedFont> {
        self.share(id)
    }

    fn font_metrics(&self, id: FontId, size_px: f32) -> FontMetrics {
        // The shaped run already includes size-adjust.
        self.share(id).map_or_else(FontMetrics::default, |f| {
            scaled_metrics(&f.font, clean_size(size_px))
        })
    }

    fn cache(&self) -> &RefCell<GlyphCache> {
        &self.glyphs
    }
}

/// A snapshot with the glyph cache of the thread that paints.
pub(crate) struct SharedFonts<'a> {
    pub fonts: &'a FontSnapshot,
    pub glyphs: &'a RefCell<GlyphCache>,
}

impl Fonts for SharedFonts<'_> {
    fn glyph(&self, key: GlyphKey, f: &mut dyn FnMut(&GlyphImage)) {
        let Some(font) = self.fonts.get(FontId(key.font)) else {
            return;
        };
        let key = GlyphKey {
            font: font.face,
            ..key
        };
        GlyphCache::with(self.glyphs, key, || font.rasterize(&key), f);
    }

    fn face(&self, id: FontId) -> Option<SharedFont> {
        self.fonts.get(id).cloned()
    }

    fn font_metrics(&self, id: FontId, size_px: f32) -> FontMetrics {
        let font = self.fonts.get(id);
        font.map_or_else(FontMetrics::default, |f| {
            scaled_metrics(&f.font, clean_size(size_px))
        })
    }

    fn cache(&self) -> &RefCell<GlyphCache> {
        self.glyphs
    }
}

impl SharedFont {
    fn rasterize(&self, key: &GlyphKey) -> Option<GlyphImage> {
        let ppem = f32::from_bits(key.ppem_bits);
        if let Some(image) = bitmap_glyph(&self.font, key.glyph, ppem) {
            return Some(image);
        }
        let shift = f32::from(key.subpixel) / f32::from(SUBPIXELS);
        rasterize_path(&self.outline(key.glyph, ppem, shift)?)
    }

    fn outline(&self, glyph: u16, ppem: f32, shift: f32) -> Option<Path> {
        outline(&self.font, glyph, ppem, shift, self.embolden, self.skew)
    }

    /// Whether the glyph is an embedded colour bitmap.
    pub fn has_bitmap(&self, glyph: u16) -> bool {
        let strikes = self.font.bitmap_strikes();
        matches!(
            strikes.source(),
            Some(BitmapSource::Sbix | BitmapSource::Cbdt)
        ) && strikes
            .select_bitmap(GlyphId::from(glyph), None)
            .is_some_and(|b| !matches!(b.pixels(), Pixels::Mask(_)))
    }

    /// The outline of a glyph at the origin, y down.
    pub fn glyph_path(&self, glyph: u16, ppem: f32) -> Option<Path> {
        self.outline(glyph, ppem, 0.0)
    }
}

/// Receives an outline in font orientation and builds a y-down path.
struct Sink {
    path: PathBuilder,
    dx: f32,
    /// Horizontal shift per unit of height, for fake italics.
    slant: f32,
}

impl Sink {
    fn map(&self, x: f32, y: f32) -> (f32, f32) {
        (x + self.dx + y * self.slant, -y)
    }
}

impl PathSink for Sink {
    fn move_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.map(x, y);
        self.path.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.map(x, y);
        self.path.line_to(x, y);
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let ((cx, cy), (x, y)) = (self.map(cx, cy), self.map(x, y));
        self.path.quad_to(cx, cy, x, y);
    }
    fn curve_to(&mut self, ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
        let ((ax, ay), (bx, by), (x, y)) = (self.map(ax, ay), self.map(bx, by), self.map(x, y));
        self.path.cubic_to(ax, ay, bx, by, x, y);
    }
    fn close(&mut self) {
        self.path.close();
    }
}

fn outline(font: &Font, glyph: u16, ppem: f32, dx: f32, bold: bool, skew: i8) -> Option<Path> {
    let scaler = ScalerFont::unhinted(font.clone(), Some(ppem));
    let outline = scaler.outline(GlyphId::from(glyph))?;
    let mut sink = Sink {
        path: PathBuilder::new(),
        dx,
        slant: f32::from(skew).to_radians().tan(),
    };
    // Fake bold smears the glyph to the right: under the non-zero rule,
    // overlapping copies less than a stem apart form one wider shape.
    let smear = if bold { ppem / 24.0 } else { 0.0 };
    let copies = if bold { 3 } else { 1 };
    for i in 0..copies {
        sink.dx = dx + smear * i as f32 / 2.0;
        outline.draw(DrawMemory::Scratch, &mut sink).ok()?;
    }
    sink.path.finish()
}

/// Rasterises a path with exact area coverage.
///
/// Each edge adds its signed area to the pixels it crosses, and the rest of
/// its height to the pixel right of them. A running sum along each row then
/// gives the winding-weighted coverage.
fn rasterize_path(path: &Path) -> Option<GlyphImage> {
    let bounds = path.bounds();
    let (left, top) = (bounds.left().floor(), bounds.top().floor());
    let (w, h) = (bounds.right().ceil() - left, bounds.bottom().ceil() - top);
    if !(w >= 1.0 && h >= 1.0 && w <= MAX_SIDE && h <= MAX_SIDE) {
        return None;
    }
    let (width, height) = (w as usize, h as usize);
    let mut acc = Accumulator {
        stride: width + 2,
        height,
        cells: vec![0.0; (width + 2) * height],
        left: Some(MAX_CROSSED),
    };
    let rel = |p: Point| (p.x - left, p.y - top);
    let (mut start, mut at) = ((0.0, 0.0), (0.0, 0.0));
    for segment in path.segments() {
        match segment {
            PathSegment::MoveTo(p) => {
                acc.line(at, start);
                start = rel(p);
                at = start;
            }
            PathSegment::LineTo(p) => {
                acc.line(at, rel(p));
                at = rel(p);
            }
            PathSegment::QuadTo(c, p) => {
                at = flatten_quad(at, rel(c), rel(p), |a, b| acc.line(a, b));
            }
            PathSegment::CubicTo(b, c, p) => {
                at = flatten_cubic(at, rel(b), rel(c), rel(p), |a, b| acc.line(a, b));
            }
            PathSegment::Close => {
                acc.line(at, start);
                at = start;
            }
        }
    }
    acc.line(at, start);
    acc.left?;
    Some(GlyphImage {
        left: left as i32,
        top: top as i32,
        width: width as u32,
        height: height as u32,
        color: false,
        band: Cell::default(),
        data: acc.finish(width),
    })
}

/// Much faster than `hypot`, which guards against overflow.
fn length(x: f32, y: f32) -> f32 {
    (x * x + y * y).sqrt()
}

/// Passes a quadratic curve to `line` as (from, to) pairs. Returns its end.
pub(crate) fn flatten_quad(
    a: (f32, f32),
    b: (f32, f32),
    c: (f32, f32),
    line: impl FnMut((f32, f32), (f32, f32)),
) -> (f32, f32) {
    let bend = length(a.0 - 2.0 * b.0 + c.0, a.1 - 2.0 * b.1 + c.1);
    flatten(a, c, bend / 4.0, line, |t| {
        let u = 1.0 - t;
        let f = |a: f32, b: f32, c: f32| u * u * a + 2.0 * u * t * b + t * t * c;
        (f(a.0, b.0, c.0), f(a.1, b.1, c.1))
    })
}

/// Passes a cubic curve to `line` as (from, to) pairs. Returns its end.
pub(crate) fn flatten_cubic(
    a: (f32, f32),
    b: (f32, f32),
    c: (f32, f32),
    d: (f32, f32),
    line: impl FnMut((f32, f32), (f32, f32)),
) -> (f32, f32) {
    let bend1 = length(a.0 - 2.0 * b.0 + c.0, a.1 - 2.0 * b.1 + c.1);
    let bend2 = length(b.0 - 2.0 * c.0 + d.0, b.1 - 2.0 * c.1 + d.1);
    flatten(a, d, bend1.max(bend2) * 0.75, line, |t| {
        let u = 1.0 - t;
        let f = |a: f32, b: f32, c: f32, d: f32| {
            u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d
        };
        (f(a.0, b.0, c.0, d.0), f(a.1, b.1, c.1, d.1))
    })
}

/// `deviation` is how far the curve can be from its chord; splitting it into
/// n parts divides that by n².
fn flatten(
    start: (f32, f32),
    end: (f32, f32),
    deviation: f32,
    mut line: impl FnMut((f32, f32), (f32, f32)),
    at: impl Fn(f32) -> (f32, f32),
) -> (f32, f32) {
    const TOLERANCE: f32 = 0.05;
    let n = (deviation / TOLERANCE).sqrt().ceil().clamp(1.0, 256.0) as u32;
    let mut prev = start;
    for i in 1..n {
        let next = at(i as f32 / n as f32);
        line(prev, next);
        prev = next;
    }
    line(prev, end);
    end
}

/// Pixels that the lines of a glyph may cross. A letter with a hundred lines
/// as high as [`MAX_SIDE`] crosses 100,000.
const MAX_CROSSED: usize = 1 << 22;

struct Accumulator {
    /// Pixels that may still be crossed.
    left: Option<usize>,
    /// Row length; two more than the width, to catch spill on the right.
    stride: usize,
    height: usize,
    cells: Vec<f32>,
}

impl Accumulator {
    fn line(&mut self, a: (f32, f32), b: (f32, f32)) {
        if a.1 == b.1 {
            return;
        }
        let (sign, a, b) = if a.1 < b.1 { (1.0, a, b) } else { (-1.0, b, a) };
        let slope = (b.0 - a.0) / (b.1 - a.1);
        let max_x = (self.stride - 2) as f32;
        let first = a.1.max(0.0) as usize;
        let last = (b.1.ceil().max(0.0) as usize).min(self.height);
        // At most all columns, and one more in each row.
        let across = (b.0 - a.0).abs().min(max_x) as usize;
        let crossed = last.saturating_sub(first) + across;
        self.left = self.left.and_then(|left| left.checked_sub(crossed));
        if self.left.is_none() {
            return;
        }
        for row in first..last {
            let y0 = a.1.max(row as f32);
            let y1 = b.1.min((row + 1) as f32);
            if y1 <= y0 {
                continue;
            }
            let xa = (a.0 + (y0 - a.1) * slope).clamp(0.0, max_x);
            let xb = (a.0 + (y1 - a.1) * slope).clamp(0.0, max_x);
            let (x0, x1) = if xa < xb { (xa, xb) } else { (xb, xa) };
            let cells = &mut self.cells[row * self.stride..(row + 1) * self.stride];
            let height = (y1 - y0) * sign;
            let mut add = |column: usize, part: f32, x_mid: f32| {
                let right_of_edge = 1.0 - (x_mid - column as f32);
                cells[column] += part * right_of_edge;
                cells[column + 1] += part * (1.0 - right_of_edge);
            };
            let (c0, c1) = (x0 as usize, x1 as usize);
            if c0 == c1 {
                add(c0, height, (x0 + x1) / 2.0);
                continue;
            }
            let per_x = height / (x1 - x0);
            for column in c0..=c1 {
                let l = x0.max(column as f32);
                let r = x1.min((column + 1) as f32);
                add(column, per_x * (r - l), (l + r) / 2.0);
            }
        }
    }

    fn finish(self, width: usize) -> Box<[u8]> {
        let mut out = Vec::with_capacity(width * self.height);
        for row in self.cells.chunks_exact(self.stride) {
            let mut sum = 0.0f32;
            out.extend(row[..width].iter().map(|cell| {
                sum += cell;
                (sum.abs().min(1.0) * 255.0 + 0.5) as u8
            }));
        }
        out.into_boxed_slice()
    }
}

/// The size of a scaled picture, unless it or the picture is too large or too
/// small.
fn drawn_size((w, h): (u32, u32), (sx, sy): (f32, f32)) -> Option<(u32, u32)> {
    let (dw, dh) = ((w as f32 * sx).round(), (h as f32 * sy).round());
    let fits = dw >= 1.0 && dh >= 1.0 && dw <= MAX_SIDE && dh <= MAX_SIDE;
    (fits && w <= MAX_SOURCE && h <= MAX_SOURCE).then_some((dw as u32, dh as u32))
}

/// Decodes and scales an embedded colour bitmap.
fn bitmap_glyph(font: &Font, glyph: u16, ppem: f32) -> Option<GlyphImage> {
    let strikes = font.bitmap_strikes();
    if !matches!(
        strikes.source(),
        Some(BitmapSource::Sbix | BitmapSource::Cbdt)
    ) {
        return None;
    }
    let bitmap = strikes.select_bitmap(GlyphId::from(glyph), Some(ppem))?;
    let source = bitmap.pixels();
    let (w, h) = match &source {
        Pixels::Png(data) => decode::size(data).ok()?,
        Pixels::Bgra(p) => (p.width(), p.height()),
        Pixels::Mask(_) => return None,
    };
    let sx = ppem / f32::from(bitmap.ppem_x());
    let sy = ppem / f32::from(bitmap.ppem_y());
    let em = ppem / f32::from(font.units_per_em().max(1));
    let height_above = match bitmap.origin() {
        Origin::TopLeft => 0.0,
        Origin::BottomLeft => h as f32,
    };
    let left = bitmap.x_bearing() as f32 * em + bitmap.inner_x_bearing() as f32 * sx;
    let up = bitmap.y_bearing() as f32 * em + (bitmap.inner_y_bearing() as f32 + height_above) * sy;
    let (width, height) = drawn_size((w, h), (sx, sy))?;
    // Only now, as it may be much larger than what is drawn.
    let pixels = match source {
        Pixels::Png(data) => {
            let (wide, high, pixels) = decode_rgba(data)?;
            ((wide, high) == (w, h)).then_some(pixels)?
        }
        Pixels::Bgra(p) => {
            let mut data = p.data().to_vec();
            for px in data.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
            data
        }
        Pixels::Mask(_) => return None,
    };
    let source = image::RgbaImage::from_raw(w, h, pixels)?;
    let scaled = image::imageops::resize(&source, width, height, FilterType::Triangle);
    Some(GlyphImage {
        left: left.round() as i32,
        top: (-up).round() as i32,
        width,
        height,
        color: true,
        band: Cell::default(),
        data: scaled.into_raw().into_boxed_slice(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoration_metrics_use_the_run_size_once() {
        let fonts = FontContext::new();
        let name = if cfg!(target_os = "macos") {
            "Arial"
        } else {
            "DejaVu Sans"
        };
        let metrics = crate::FaceMetrics::new([Some(1.5), None, None, None]);
        let request = crate::FontRequest::new([crate::FontFamily::Local(name.into(), metrics)]);
        let Some(id) = fonts.primary_font(&request, 20.0) else {
            return;
        };
        if fonts.family_name(id).as_deref() != Some(name) {
            return;
        }
        let expected = fonts.metrics(id, 20.0);
        let actual = fonts.font_metrics(id, 30.0);
        assert_eq!(actual.underline_thickness, expected.underline_thickness);
        assert_eq!(actual.strikeout_offset, expected.strikeout_offset);
    }

    fn polygon(points: &[(f32, f32)]) -> Path {
        let mut b = PathBuilder::new();
        b.move_to(points[0].0, points[0].1);
        for p in &points[1..] {
            b.line_to(p.0, p.1);
        }
        b.close();
        b.finish().unwrap()
    }

    #[test]
    fn coverage_is_exact_area() {
        // Covers x 0.5..2.25 and y 0..1.5.
        let g = rasterize_path(&polygon(&[
            (0.5, 0.0),
            (2.25, 0.0),
            (2.25, 1.5),
            (0.5, 1.5),
        ]))
        .unwrap();
        assert_eq!((g.width, g.height), (3, 2));
        assert_eq!(&g.data[..], [128, 255, 64, 64, 128, 32]);
    }

    #[test]
    fn diagonal_covers_half_a_pixel() {
        let g = rasterize_path(&polygon(&[(0.0, 0.0), (2.0, 2.0), (0.0, 2.0)])).unwrap();
        assert_eq!(&g.data[..], [128, 0, 255, 128]);
    }

    #[test]
    fn overlapping_contours_do_not_cancel() {
        let mut b = PathBuilder::new();
        for x in [0.0, 1.0] {
            b.move_to(x, 0.0);
            b.line_to(x + 2.0, 0.0);
            b.line_to(x + 2.0, 1.0);
            b.line_to(x, 1.0);
            b.close();
        }
        let g = rasterize_path(&b.finish().unwrap()).unwrap();
        assert_eq!(&g.data[..], [255, 255, 255]);
    }

    /// A font can have a million lines in a glyph, each as high as it.
    #[test]
    fn glyphs_with_endless_lines_are_left_out() {
        let zigzag = |lines: usize| {
            let points: Vec<_> = (0..lines)
                .map(|i| (i as f32 % 7.0, if i % 2 == 0 { 0.0 } else { 1000.0 }))
                .collect();
            rasterize_path(&polygon(&points))
        };
        assert!(zigzag(4000).is_some());
        assert!(zigzag(5000).is_none());
    }

    /// It is asked with the size in the header, before anything is decoded.
    #[test]
    fn pictures_of_glyphs_have_a_size_limit() {
        assert_eq!(drawn_size((160, 136), (0.5, 0.5)), Some((80, 68)));
        assert_eq!(drawn_size((2048, 2048), (0.5, 0.5)), Some((1024, 1024)));
        // 1 GB of pixels for a small glyph.
        assert_eq!(drawn_size((16384, 16384), (0.001, 0.001)), None);
        assert_eq!(drawn_size((160, 160), (7.0, 1.0)), None);
        assert_eq!(drawn_size((160, 160), (f32::NAN, 1.0)), None);
        assert_eq!(drawn_size((160, 160), (0.001, 1.0)), None);
    }

    #[test]
    fn cache_stays_inside_its_budget() {
        let mut cache = GlyphCache::new(10_000);
        for i in 0..1000u16 {
            let key = GlyphKey {
                font: 0,
                ppem_bits: 0,
                glyph: i,
                subpixel: 0,
            };
            let mut image = GlyphImage::empty();
            image.data = vec![0; 100].into_boxed_slice();
            cache.insert(key, image);
            assert!(cache.bytes() <= 10_000);
            assert!(cache.cache.get(&key).is_some());
        }
    }
}
