//! Surfaces, clips and the pixel loops that composite onto them.

use crate::effects::BlendMode;
use crate::geometry::{div255, Color, IRect};
use crate::scan::{mul, SpanMask};
use std::rc::Rc;
use tiny_skia::{IntSize, Pixmap};

pub(crate) const MAX_AREA: u64 = 1 << 27;

/// A premultiplied RGBA pixel.
pub(crate) type Pixel = [u8; 4];

/// The current clip: a pixel rectangle and, for rounded or rotated clips, the
/// coverage inside it.
#[derive(Clone)]
pub(crate) struct Clip {
    pub rect: IRect,
    pub mask: Option<Rc<SpanMask>>,
}

impl Clip {
    pub fn new(rect: IRect) -> Self {
        Self { rect, mask: None }
    }

    /// Calls `f(left, right, coverage)` for the visible parts of `l..r`,
    /// which must lie inside `rect`.
    #[inline]
    pub fn parts(&self, y: i32, l: i32, r: i32, mut f: impl FnMut(i32, i32, u8)) {
        match &self.mask {
            None => f(l, r, 255),
            Some(m) => m.overlap(y, l, r, f),
        }
    }
}

/// Where the colour of a shape comes from.
pub(crate) trait Shade {
    /// Fills `out` with the pixels that start at `(x, y)`.
    fn row(&mut self, x: i32, y: i32, out: &mut [Pixel]);

    /// The colour of the whole of row `y`, if it has only one.
    fn solid(&self, _y: i32) -> Option<Pixel> {
        None
    }
}

/// One colour.
pub(crate) struct Solid(pub Pixel);

impl Shade for Solid {
    fn row(&mut self, _: i32, _: i32, out: &mut [Pixel]) {
        out.fill(self.0);
    }
    fn solid(&self, _: i32) -> Option<Pixel> {
        Some(self.0)
    }
}

pub(crate) struct Surface {
    pub pixmap: Pixmap,
    /// The device area it covers.
    pub rect: IRect,
    /// Reused for rows of shaded pixels.
    scratch: Vec<Pixel>,
}

thread_local! {
    /// The memory of a picture that is not needed any more.
    static SPARE: std::cell::Cell<Vec<u8>> = const { std::cell::Cell::new(Vec::new()) };
}

/// Takes back a painted picture, so that the next one on this thread that is
/// at most as large needs no fresh memory from the system. That saves a tenth
/// of the time for a tile. The memory of one picture up to 1 MB is kept.
pub fn recycle(pixmap: Pixmap) {
    let data = pixmap.take();
    if data.capacity() <= 1 << 20 {
        SPARE.set(data);
    }
}

/// A transparent picture.
fn blank(width: u32, height: u32) -> Option<Pixmap> {
    let size = IntSize::from_wh(width, height)?;
    let bytes = width as usize * height as usize * 4;
    let mut data = SPARE.take();
    if data.capacity() < bytes || data.capacity() > bytes.saturating_mul(4) {
        SPARE.set(data);
        return Pixmap::new(width, height);
    }
    data.clear();
    data.resize(bytes, 0);
    Pixmap::from_vec(data, size)
}

impl Surface {
    pub fn new(rect: IRect) -> Option<Self> {
        if rect.is_empty() || u64::from(rect.width()) * u64::from(rect.height()) > MAX_AREA {
            return None;
        }
        Some(Self {
            pixmap: blank(rect.width(), rect.height())?,
            rect,
            scratch: Vec::new(),
        })
    }

    pub fn pixels_mut(&mut self) -> &mut [Pixel] {
        self.pixmap.data_mut().as_chunks_mut::<4>().0
    }

    /// A copy of the pixels in `rect`, which must be inside.
    pub fn part(&self, rect: &IRect) -> Option<Surface> {
        let mut out = Surface::new(*rect)?;
        let (from, to) = (self.rect.width() as usize, rect.width() as usize);
        let first = (rect.t - self.rect.t) as usize * from + (rect.l - self.rect.l) as usize;
        let rows = self.pixmap.data().as_chunks::<4>().0.get(first..)?;
        let rows = rows.chunks(from);
        for (a, b) in out.pixels_mut().chunks_exact_mut(to).zip(rows) {
            a.copy_from_slice(b.get(..to)?);
        }
        Some(out)
    }

    /// Only the pixels in `rect`, which must be inside, without a copy.
    pub fn cut(self, rect: &IRect) -> Option<Pixmap> {
        let size = tiny_skia::IntSize::from_wh(rect.width(), rect.height())?;
        let (from, to) = (self.rect.width() as usize * 4, rect.width() as usize * 4);
        let first = (rect.t - self.rect.t) as usize * from + (rect.l - self.rect.l) as usize * 4;
        let mut data = self.pixmap.take();
        for y in 0..rect.height() as usize {
            let start = first + y * from;
            data.copy_within(start..start + to, y * to);
        }
        data.truncate(rect.height() as usize * to);
        data.shrink_to_fit();
        Pixmap::from_vec(data, size)
    }

    /// The same with its edge pixels repeated `by` pixels outwards.
    pub fn framed(&self, by: i32) -> Option<Surface> {
        let mut out = Surface::new(self.rect.inflate(by))?;
        let (w, h) = (self.rect.width() as i32, self.rect.height() as i32);
        let wide = out.rect.width() as i32;
        let from = self.pixmap.data().as_chunks::<4>().0;
        for (i, p) in out.pixels_mut().iter_mut().enumerate() {
            let (x, y) = (i as i32 % wide - by, i as i32 / wide - by);
            *p = from[(y.clamp(0, h - 1) * w + x.clamp(0, w - 1)) as usize];
        }
        Some(out)
    }

    /// Calls `f` with the pixels of `other` over those here, and the coverage.
    fn pairs(&mut self, clip: &Clip, other: &Surface, mut f: impl FnMut(&mut Pixel, Pixel, u8)) {
        let area = other.rect;
        let a = area.intersect(&clip.rect).intersect(&self.rect);
        if a.is_empty() {
            return;
        }
        let w = area.width() as usize;
        let data = other.pixmap.data().as_chunks::<4>().0;
        for y in a.t..a.b {
            let row = (y - area.t) as usize * w;
            clip.parts(y, a.l, a.r, |l, r, c| {
                let range = row + (l - area.l) as usize..row + (r - area.l) as usize;
                let src = data.get(range).unwrap_or_default();
                for (d, s) in self.pixels(y, l, r).iter_mut().zip(src) {
                    f(d, *s, c);
                }
            });
        }
    }

    /// Puts other pixels in place of those here.
    pub fn replace(&mut self, clip: &Clip, other: &Surface, alpha: u8) {
        self.pairs(clip, other, |d, s, c| {
            let c = u32::from(mul(c, alpha));
            for (d, s) in d.iter_mut().zip(s) {
                *d = div255(u32::from(s) * c + u32::from(*d) * (255 - c));
            }
        });
    }

    /// Composites other pixels with a blend mode.
    pub fn mix(&mut self, clip: &Clip, other: &Surface, alpha: u8, mode: BlendMode) {
        self.pairs(clip, other, |d, s, c| mode.blend(d, s, mul(c, alpha)));
    }

    /// Pixels `l..r` of row `y`, which must be inside the surface.
    #[inline]
    fn pixels(&mut self, y: i32, l: i32, r: i32) -> &mut [Pixel] {
        let w = self.rect.width() as usize;
        let start = (y - self.rect.t) as usize * w;
        let range = start + (l - self.rect.l) as usize..start + (r - self.rect.l) as usize;
        let data = self.pixmap.data_mut().as_chunks_mut::<4>().0;
        data.get_mut(range).unwrap_or_default()
    }

    /// Composites `l..r` of row `y` with a constant coverage. The span must be
    /// inside the clip rectangle and the surface.
    pub fn span(
        &mut self,
        clip: &Clip,
        (y, l, r): (i32, i32, i32),
        cover: u8,
        shade: &mut impl Shade,
    ) {
        clip.parts(y, l, r, |l, r, c| {
            let cover = mul(cover, c);
            if let Some(color) = shade.solid(y) {
                blend_solid(self.pixels(y, l, r), color, cover);
                return;
            }
            let mut scratch = std::mem::take(&mut self.scratch);
            scratch.resize((r - l) as usize, [0; 4]);
            shade.row(l, y, &mut scratch);
            blend_row(self.pixels(y, l, r), &scratch, cover);
            self.scratch = scratch;
        });
    }

    /// Fills a pixel rectangle.
    pub fn fill(&mut self, clip: &Clip, area: &IRect, shade: &mut impl Shade) {
        self.fill_faded(clip, area, 255, shade);
    }

    /// Fills a pixel rectangle with some opacity.
    pub fn fill_faded(&mut self, clip: &Clip, area: &IRect, alpha: u8, shade: &mut impl Shade) {
        let a = area.intersect(&clip.rect).intersect(&self.rect);
        if a.is_empty() {
            return;
        }
        for y in a.t..a.b {
            self.span(clip, (y, a.l, a.r), alpha, shade);
        }
    }

    /// Composites premultiplied pixels that cover `area`, but only inside `limit`.
    pub fn blit(&mut self, clip: &Clip, data: &[u8], area: &IRect, limit: &IRect, alpha: u8) {
        let a = area
            .intersect(limit)
            .intersect(&clip.rect)
            .intersect(&self.rect);
        if a.is_empty() || alpha == 0 {
            return;
        }
        let w = area.width() as usize;
        let data = data.as_chunks::<4>().0;
        for y in a.t..a.b {
            let row = (y - area.t) as usize * w;
            clip.parts(y, a.l, a.r, |l, r, c| {
                let range = row + (l - area.l) as usize..row + (r - area.l) as usize;
                if let Some(src) = data.get(range) {
                    blend_row(self.pixels(y, l, r), src, mul(alpha, c));
                }
            });
        }
    }

    /// Composites one colour through a coverage mask that covers `area`.
    pub fn blit_coverage(&mut self, clip: &Clip, data: &[u8], area: &IRect, color: Pixel) {
        let a = area.intersect(&clip.rect).intersect(&self.rect);
        if a.is_empty() {
            return;
        }
        let w = area.width() as usize;
        for y in a.t..a.b {
            let row = (y - area.t) as usize * w;
            clip.parts(y, a.l, a.r, |l, r, c| {
                let range = row + (l - area.l) as usize..row + (r - area.l) as usize;
                if let Some(cover) = data.get(range) {
                    blend_coverage(self.pixels(y, l, r), cover, color, c);
                }
            });
        }
    }

    /// Composites one colour into `l..r` of row `y`. `cover` writes the
    /// coverage of a stretch that starts at the given x.
    pub fn coverage_span(
        &mut self,
        clip: &Clip,
        (y, l, r): (i32, i32, i32),
        color: Pixel,
        scale: u8,
        mut cover: impl FnMut(i32, &mut [u8]),
    ) {
        // Rows are handled in pieces so that the buffer can live on the stack.
        const PIECE: i32 = 512;
        clip.parts(y, l, r, |l, r, c| {
            let c = mul(scale, c);
            let mut at = l;
            while at < r {
                let to = r.min(at + PIECE);
                let mut buffer = [0u8; PIECE as usize];
                let piece = &mut buffer[..(to - at) as usize];
                cover(at, piece);
                blend_coverage(self.pixels(y, at, to), piece, color, c);
                at = to;
            }
        });
    }
}

/// The low byte of each 16-bit lane.
const LANES: u64 = 0x00FF_00FF_00FF_00FF;
/// One in each lane.
const ONES: u64 = 0x0001_0001_0001_0001;

/// Spreads the channels of a pixel over four 16-bit lanes, so that one
/// multiplication handles all of them.
#[inline(always)]
pub(crate) fn spread(px: Pixel) -> u64 {
    let v = u64::from(u32::from_le_bytes(px));
    let v = (v | v << 16) & 0x0000_FFFF_0000_FFFF;
    (v | v << 8) & LANES
}

/// The high bytes of all lanes, as a pixel.
#[inline(always)]
fn high_bytes(v: u64) -> Pixel {
    let v = (v >> 8) & LANES;
    let v = (v | v >> 8) & 0x0000_FFFF_0000_FFFF;
    ((v | v >> 16) as u32).to_le_bytes()
}

/// `a` to `b` by `weight` out of 256, in each lane.
#[inline(always)]
pub(crate) fn mix(a: u64, b: u64, weight: u32) -> u64 {
    let weight = u64::from(weight);
    ((a * (256 - weight) + b * weight + 128 * ONES) >> 8) & LANES
}

/// Undoes [`spread`].
#[inline(always)]
pub(crate) fn gather(v: u64) -> Pixel {
    high_bytes(v << 8)
}

/// Source-over with a premultiplied source scaled by `coverage` (0 to 255).
#[inline(always)]
pub(crate) fn blend(dst: &mut Pixel, src: Pixel, coverage: u32) {
    let keep = 255 - u32::from(div255(u32::from(src[3]) * coverage));
    *dst = over(*dst, spread(src) * u64::from(coverage), keep);
}

/// Adds a source, already multiplied by its coverage, to `keep` parts of 255
/// of the destination. Divides by 255 with rounding. One rounding for the sum
/// keeps it at or below 255: at worst it is 127 above 255 * 255, which still
/// fits the lanes and gives 255.
#[inline(always)]
fn over(dst: Pixel, src: u64, keep: u32) -> Pixel {
    let sum = src + spread(dst) * u64::from(keep) + 128 * ONES;
    high_bytes(sum + ((sum >> 8) & LANES))
}

pub(crate) fn blend_solid(dst: &mut [Pixel], src: Pixel, cover: u8) {
    if src[3] == 0 || cover == 0 {
        return;
    }
    if cover == 255 && src[3] == 255 {
        dst.fill(src);
        return;
    }
    let cover = u32::from(cover);
    let keep = 255 - u32::from(div255(u32::from(src[3]) * cover));
    let add = spread(src) * u64::from(cover);
    for px in dst {
        *px = over(*px, add, keep);
    }
}

pub(crate) fn blend_row(dst: &mut [Pixel], src: &[Pixel], cover: u8) {
    if cover == 255 && src.iter().all(|s| s[3] == 255) {
        if dst.len() == src.len() {
            dst.copy_from_slice(src);
        }
        return;
    }
    for (d, s) in dst.iter_mut().zip(src) {
        if s[3] > 0 {
            blend(d, *s, u32::from(cover));
        }
    }
}

/// Composites one colour through a row of coverages.
#[inline]
pub(crate) fn blend_coverage(dst: &mut [Pixel], cover: &[u8], color: Pixel, scale: u8) {
    // Sixteen channels at once. Everything is 16 bits wide and done lane by
    // lane, so that it becomes vector code whatever is around it.
    let by_255 = |v: u16| (v + 128 + ((v + 128) >> 8)) >> 8;
    let colors: [u16; 16] = std::array::from_fn(|i| u16::from(color[i % 4]));
    let (alpha, factor) = (u16::from(color[3]), u16::from(scale));
    let (blocks, rest) = dst.as_chunks_mut::<4>();
    let (covers, rest_covers) = cover.as_chunks::<4>();
    for (d, c) in blocks.iter_mut().zip(covers) {
        // Mostly the space around and inside of letters.
        if *c == [0; 4] {
            continue;
        }
        let mut c = c.map(u16::from);
        if scale != 255 {
            c = c.map(|c| by_255(c * factor));
        }
        let keep = c.map(|c| 255 - by_255(alpha * c));
        let below = d.as_flattened_mut();
        let mut sums = [0u16; 16];
        for (i, s) in sums.iter_mut().enumerate() {
            // At most 255 * 255 + 127, see `over`.
            *s = colors[i] * c[i / 4] + u16::from(below[i]) * keep[i / 4];
        }
        for (d, s) in below.iter_mut().zip(sums) {
            *d = by_255(s) as u8;
        }
    }
    for (d, c) in rest.iter_mut().zip(rest_covers) {
        if *c > 0 {
            blend(d, color, u32::from(mul(*c, scale)));
        }
    }
}

/// Fully transparent colours need no work at all.
pub(crate) fn visible(color: Color) -> Option<Pixel> {
    (color.a > 0).then(|| color.premultiplied())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lanes_round_like_div255() {
        for d in 0..=255u8 {
            for keep in 0..=255u8 {
                let want = div255(u32::from(d) * u32::from(keep));
                assert_eq!(over([d, 0, d, d], 0, keep.into()), [want, 0, want, want]);
            }
        }
        assert_eq!(gather(spread([1, 2, 3, 4])), [1, 2, 3, 4]);
        let mid = mix(spread([0, 255, 10, 0]), spread([255, 255, 20, 1]), 128);
        assert_eq!(gather(mid), [128, 255, 15, 1]);
    }

    #[test]
    fn blending_never_exceeds_alpha() {
        for a in 0..=255u8 {
            for cover in [1u8, 100, 254, 255] {
                let src = Color::rgba(255, 255, 255, a).premultiplied();
                let mut px = [200, 200, 200, 200];
                blend(&mut px, src, u32::from(cover));
                assert!(px[0] <= px[3] && px[3] >= 200 - 1, "{a} {cover} {px:?}");
                let slow = |d: u32, s: u8| {
                    let keep = 255 - u32::from(div255(u32::from(a) * u32::from(cover)));
                    div255((u32::from(s) * u32::from(cover) + d * keep).min(255 * 255))
                };
                assert_eq!(px, src.map(|s| slow(200, s)), "{a} {cover}");
                let mut same = [[200, 200, 200, 200]];
                blend_solid(&mut same, src, cover);
                assert_eq!(same[0], px, "{a} {cover}");
                let mut row = [[200, 200, 200, 200]; 5];
                blend_coverage(&mut row, &[cover; 5], src, 255);
                assert_eq!(row, [px; 5], "{a} {cover}");
            }
        }
    }
}
