//! Raster tiles: which ones a view needs, the cache that holds them, and
//! copying them into the window.
//!
//! A tile is a square of the page in device pixels. Its key names what it
//! shows, so a tile stays useful when the page is laid out again and looks the
//! same there; see [`crate::scene`].
//!
//! Tiles that are not on screen are kept packed: pages compress 12 to 44 times
//! with LZ4, which takes 0.05 ms per tile on a raster thread, and 0.1 ms to
//! unpack when the tile comes into view.
//!
//! Both are on memory of their own ([`PageVec`]), so that dropping a tile gives
//! its memory back to the system and not to the allocator.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

use lean_mem::{decompress, BudgetedCache, Codec, Compressor, PageVec};
use lean_paint::{Affine, Pixmap};

use crate::scene::Spot;

/// Side of a tile in device pixels.
pub const TILE: u32 = 256;

/// Names a tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TileKey {
    /// Tiles with the same one look the same; unique in the process.
    pub stamp: u64,
    /// Column, counted from the left edge of the page.
    pub col: u32,
    /// Row, counted from the top edge of the page.
    pub row: u32,
}

impl TileKey {
    /// Names a part of the page that does not scroll.
    pub fn layer(stamp: u64) -> TileKey {
        TileKey { stamp, col: u32::MAX, row: u32::MAX }
    }

    /// Whether it was made with [`layer`](Self::layer).
    pub fn is_layer(&self) -> bool {
        self.col == u32::MAX
    }
}

/// Pixels as `0xAARRGGBB`.
pub enum Pixels {
    /// All pixels are equal; blank parts of pages cost nothing.
    Solid(u32),
    /// Row by row.
    Bitmap(PageVec<u32>),
    /// Premultiplied RGBA bytes, compressed.
    Packed(Codec, PageVec<u8>),
}

/// A painted tile.
pub struct Tile {
    /// Width; less than [`TILE`] at the right edge of the page.
    pub width: u32,
    /// Height; less than [`TILE`] at the bottom edge.
    pub height: u32,
    /// Contents.
    pub pixels: Pixels,
    /// Packing was tried and does not save much.
    pub dense: bool,
    /// Names its look: another tile with the same key can have another one.
    pub id: u64,
}

/// Converts premultiplied RGBA bytes to `0xAARRGGBB` words.
pub(crate) fn to_argb(rgba: &[u8]) -> PageVec<u32> {
    let from = rgba.as_chunks::<4>().0;
    let mut out = PageVec::<u32>::zeroed(from.len());
    for (to, &[r, g, b, a]) in out.iter_mut().zip(from) {
        *to = u32::from_be_bytes([a, r, g, b]);
    }
    out
}

impl Tile {
    /// Takes over a rendered region, packed if there is a compressor and it
    /// saves at least half.
    pub fn new(pixmap: &Pixmap, packer: Option<&mut Compressor>) -> Tile {
        let data = pixmap.data().as_chunks::<4>().0;
        let first = data.first().copied().unwrap_or_default();
        let mut dense = false;
        let pixels = if data.iter().all(|p| *p == first) {
            let [r, g, b, a] = first;
            Pixels::Solid(u32::from_be_bytes([a, r, g, b]))
        } else if let Some(packer) = packer {
            let mut out = Vec::new();
            let codec = packer.compress(Codec::Fast, pixmap.data(), &mut out);
            dense = out.len() > pixmap.data().len() / 2;
            if dense {
                Pixels::Bitmap(to_argb(pixmap.data()))
            } else {
                Pixels::Packed(codec, PageVec::from(out.as_slice()))
            }
        } else {
            Pixels::Bitmap(to_argb(pixmap.data()))
        };
        Tile {
            dense,
            width: pixmap.width(),
            height: pixmap.height(),
            pixels,
            id: new_id(),
        }
    }

    /// Of premultiplied pixels. `None` if they are not as many as that.
    pub fn of(rgba: &[u8], width: u32, height: u32) -> Option<Tile> {
        let data = rgba.as_chunks::<4>().0;
        let first = *data.first()?;
        if data.len() as u64 != u64::from(width) * u64::from(height) || !rgba.len().is_multiple_of(4) {
            return None;
        }
        let [r, g, b, a] = first;
        let solid = data.iter().all(|p| *p == first);
        let pixels = if solid { Pixels::Solid(u32::from_be_bytes([a, r, g, b])) } else { Pixels::Bitmap(to_argb(rgba)) };
        Some(Tile { width, height, pixels, dense: false, id: new_id() })
    }

    /// Heap bytes.
    pub fn bytes(&self) -> usize {
        match &self.pixels {
            Pixels::Solid(_) => 0,
            Pixels::Bitmap(p) => p.len() * 4,
            Pixels::Packed(_, p) => p.len(),
        }
    }

    /// Whether `unpack` has something to do.
    pub fn is_packed(&self) -> bool {
        matches!(self.pixels, Pixels::Packed(..))
    }

    /// Makes packed pixels ready to draw. `scratch` is working memory.
    fn unpack(&mut self, scratch: &mut Vec<u8>) {
        if let Pixels::Packed(codec, data) = &self.pixels {
            scratch.resize((self.width * self.height * 4) as usize, 0);
            // The data never left the process, so this cannot fail.
            if decompress(*codec, data, scratch).is_ok() {
                self.pixels = Pixels::Bitmap(to_argb(scratch));
            }
        }
    }
}

/// A rectangle in device pixels; the origin may be negative.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PxRect {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width.
    pub w: i32,
    /// Height.
    pub h: i32,
}

impl PxRect {
    /// Creates a rectangle.
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        PxRect { x, y, w, h }
    }

    /// The common part, possibly empty.
    pub fn intersect(&self, o: &PxRect) -> PxRect {
        let (x, y) = (self.x.max(o.x), self.y.max(o.y));
        PxRect {
            x,
            y,
            w: ((self.x + self.w).min(o.x + o.w) - x).max(0),
            h: ((self.y + self.h).min(o.y + o.h) - y).max(0),
        }
    }

    /// The smallest one with both in it.
    pub fn around(&self, o: &PxRect) -> PxRect {
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        PxRect { x, y, w: (self.x + self.w).max(o.x + o.w) - x, h: (self.y + self.h).max(o.y + o.h) - y }
    }

    /// How many pixels it has.
    pub fn pixels(&self) -> i64 {
        i64::from(self.w) * i64::from(self.h)
    }

    /// True if it has no pixels.
    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
}

/// Size in device pixels of the tile at a position, for a page of `content` pixels.
pub fn tile_size(content: (u32, u32), col: u32, row: u32) -> (u32, u32) {
    let side = |len: u32, i: u32| len.saturating_sub(i.saturating_mul(TILE)).min(TILE);
    (side(content.0, col), side(content.1, row))
}

/// The tiles that a view of the page touches: `(columns, rows)`.
fn span(view: PxRect, content: (u32, u32)) -> (std::ops::Range<u32>, std::ops::Range<u32>) {
    let page = PxRect::new(0, 0, content.0 as i32, content.1 as i32);
    let v = view.intersect(&page);
    if v.is_empty() {
        return (0..0, 0..0);
    }
    let range = |start: i32, len: i32| start as u32 / TILE..((start + len) as u32).div_ceil(TILE);
    (range(v.x, v.w), range(v.y, v.h))
}

/// The tiles a view shows as column and row, top to bottom.
pub fn visible(view: PxRect, content: (u32, u32)) -> Vec<(u32, u32)> {
    let (cols, rows) = span(view, content);
    rows.flat_map(|row| cols.clone().map(move |col| (col, row)))
        .collect()
}

/// Tiles worth painting before they are visible, most urgent first: one view
/// ahead in the scroll direction and half a view behind. Stops at `limit` tiles.
pub fn ahead(
    view: PxRect,
    content: (u32, u32),
    direction: i8,
    limit: usize,
) -> Vec<(u32, u32)> {
    let (cols, rows) = span(view, content);
    let page_rows = content.1.div_ceil(TILE);
    let per_view = (view.h.max(0) as u32).div_ceil(TILE);
    let (down, up) = match direction {
        0 => (per_view.div_ceil(2), per_view.div_ceil(2)),
        d if d > 0 => (per_view, per_view.div_ceil(2)),
        _ => (per_view.div_ceil(2), per_view),
    };
    let mut wanted: Vec<u32> = Vec::new();
    let below = (rows.end..page_rows).take(down as usize);
    let above = (0..rows.start).rev().take(up as usize);
    if direction < 0 {
        wanted.extend(above.chain(below));
    } else {
        wanted.extend(below.chain(above));
    }
    wanted
        .into_iter()
        .flat_map(|row| cols.clone().map(move |col| (col, row)))
        .take(limit)
        .collect()
}

/// A budget with room for three views of this size: what is visible, and the
/// tiles [`ahead`], or the next layout while it replaces the current one. Most
/// of it stays unused, as hidden tiles are packed.
pub fn budget_for(width: u32, height: u32) -> usize {
    let tiles = (width.div_ceil(TILE) as usize + 1) * (height.div_ceil(TILE) as usize + 1);
    3 * tiles * tile_cost()
}

/// Most that one tile counts towards the budget.
pub fn tile_cost() -> usize {
    (TILE * TILE * 4) as usize + BudgetedCache::<TileKey, Tile>::OVERHEAD
}

/// The tiles of the active tab, within a byte budget.
pub struct TileCache {
    cache: BudgetedCache<TileKey, Tile>,
    scratch: Vec<u8>,
}

impl TileCache {
    /// An empty cache.
    pub fn new(budget: usize) -> Self {
        TileCache {
            cache: BudgetedCache::new(budget),
            scratch: Vec::new(),
        }
    }

    /// Changes the budget.
    pub fn set_budget(&mut self, budget: usize) {
        self.cache.set_budget(budget);
    }

    /// The budget in bytes.
    pub fn budget(&self) -> usize {
        self.cache.budget()
    }

    /// Bytes held.
    pub fn bytes(&self) -> usize {
        self.cache.bytes()
    }

    /// Number of tiles.
    pub fn len(&self) -> usize {
        self.cache.len()
    }

    /// True if no tile is held.
    pub fn is_empty(&self) -> bool {
        self.cache.is_empty()
    }

    /// A tile, if it was painted.
    pub fn get(&self, key: &TileKey) -> Option<&Tile> {
        self.cache.get(key)
    }

    /// Whether a tile was painted.
    pub fn contains(&self, key: &TileKey) -> bool {
        self.cache.contains(key)
    }

    /// Gives a new tile the name of an older one if both look the same, so
    /// that nothing on screen is different. Ends at the first other pixel.
    pub fn name(old: &Tile, new: &mut Tile) {
        if let (Pixels::Bitmap(a), Pixels::Bitmap(b)) = (&old.pixels, &new.pixels) {
            if (old.width, old.height) == (new.width, new.height) && a[..] == b[..] {
                new.id = old.id;
            }
        }
    }

    /// Stores a tile. To stay within the budget, the tiles farthest from
    /// `view` go first, so what is on screen is never replaced by what is not.
    /// Returns false if the new tile itself is the farthest and was dropped.
    pub fn insert(&mut self, key: TileKey, tile: Tile, view: PxRect) -> bool {
        let cost = tile.bytes();
        let need = cost + BudgetedCache::<TileKey, Tile>::OVERHEAD;
        let own = distance(&key, view);
        while self.cache.bytes() + need > self.cache.budget() {
            let far = self
                .cache
                .iter()
                .map(|(k, _)| (distance(k, view), *k))
                .max_by_key(|(d, _)| *d);
            match far {
                Some((d, k)) if d >= own && k != key => self.cache.remove(&k),
                _ => return false,
            };
        }
        self.cache.insert(key, tile, cost).is_ok()
    }

    /// Makes a tile that comes into view ready to draw.
    pub fn unpack(&mut self, key: &TileKey) {
        if !self.cache.get(key).is_some_and(Tile::is_packed) {
            return;
        }
        if let Some(mut tile) = self.cache.remove(key) {
            tile.unpack(&mut self.scratch);
            let cost = tile.bytes();
            // Prefetching leaves room for the whole view.
            let _ = self.cache.insert(*key, tile, cost);
        }
    }

    /// Drops the tiles for which `keep` is false.
    pub fn retain(&mut self, keep: impl Fn(&TileKey) -> bool) {
        let gone: Vec<TileKey> = self
            .cache
            .iter()
            .map(|(k, _)| *k)
            .filter(|k| !keep(k))
            .collect();
        for k in gone {
            self.cache.remove(&k);
        }
    }

    /// Drops everything.
    pub fn clear(&mut self) {
        self.cache.purge();
        self.scratch = Vec::new();
    }
}

/// Vertical and horizontal gap between a tile and the view; 0 if it is visible.
fn distance(key: &TileKey, view: PxRect) -> u64 {
    let gap = |i: u32, start: i32, len: i32| {
        let a = i64::from(i) * i64::from(TILE);
        let (s, e) = (i64::from(start), i64::from(start) + i64::from(len));
        (a - e + 1).max(s - a - i64::from(TILE) + 1).max(0) as u64
    };
    gap(key.row, view.y, view.h) + gap(key.col, view.x, view.w)
}

/// A name for pixels. Different ones never have the same.
pub(crate) fn new_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn hash(what: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    what.hash(&mut h);
    h.finish()
}

/// Pixels to draw.
#[derive(Clone, Copy)]
pub struct Image<'a> {
    /// Row by row.
    pub pixels: &'a [u32],
    /// Pixels per row.
    pub width: u32,
    /// Others with the same one look the same.
    pub id: u64,
}

impl<'a> Image<'a> {
    /// An image that nobody has given a name. Reads all of it.
    pub fn of(pixels: &'a [u32], width: u32) -> Image<'a> {
        Image { pixels, width, id: hash(pixels) }
    }
}

/// Something that was drawn: where, and a hash of what it looks like there.
pub type Mark = (PxRect, u64);

/// Where two frames may look different, given all that was drawn in them, in
/// its order.
pub fn changes(old: &[Mark], new: &[Mark]) -> Vec<PxRect> {
    let (mut old, mut new) = (old, new);
    if old.len() != new.len() {
        // Something was added or removed. What is around it stays.
        let same = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        (old, new) = (&old[same..], &new[same..]);
        let same = old.iter().rev().zip(new.iter().rev()).take_while(|(a, b)| a == b).count();
        (old, new) = (&old[..old.len() - same], &new[..new.len() - same]);
        return joined(old.iter().chain(new).map(|m| m.0));
    }
    joined(old.iter().zip(new).filter(|(a, b)| a != b).flat_map(|(a, b)| [a.0, b.0]))
}

/// A few rectangles that cover all of these.
pub fn joined(rects: impl IntoIterator<Item = PxRect>) -> Vec<PxRect> {
    const MOST: usize = 8;
    let mut out: Vec<PxRect> = Vec::new();
    for mut r in rects.into_iter().filter(|r| !r.is_empty()) {
        // Together with another one if that is not more to draw.
        while let Some(i) = out.iter().position(|o| o.around(&r).pixels() <= o.pixels() + r.pixels()) {
            r = out.swap_remove(i).around(&r);
        }
        out.push(r);
    }
    if out.len() > MOST {
        out = out.into_iter().reduce(|a, b| a.around(&b)).into_iter().collect();
    }
    out
}

/// A frame being composed, as `0x??RRGGBB` rows.
///
/// All that draws does it through this, so that the same code can also tell
/// [what it draws](Self::marking), and draw [a part](Self::part) of it.
pub struct Frame<'a> {
    pixels: &'a mut [u32],
    /// Pixels from one row to the next.
    stride: usize,
    /// Nothing outside is touched.
    clip: PxRect,
    /// Nothing is drawn, only noted.
    marks: Option<&'a mut Vec<Mark>>,
}

impl<'a> Frame<'a> {
    /// All of a frame without gaps between its rows.
    pub fn new(pixels: &'a mut [u32], width: i32, height: i32) -> Frame<'a> {
        Frame::part(pixels, width as usize, PxRect::new(0, 0, width, height))
    }

    /// Draws only what is in `clip`, which lies in the frame.
    pub fn part(pixels: &'a mut [u32], stride: usize, clip: PxRect) -> Frame<'a> {
        Frame { pixels, stride, clip, marks: None }
    }

    /// Draws nothing and notes what would be.
    pub fn marking(marks: &'a mut Vec<Mark>, width: i32, height: i32) -> Frame<'a> {
        Frame { pixels: &mut [], stride: 0, clip: PxRect::new(0, 0, width, height), marks: Some(marks) }
    }
}

impl Frame<'_> {
    /// What can be drawn on.
    pub fn bounds(&self) -> PxRect {
        self.clip
    }

    /// The pixels of `r` to draw. `look` is all that decides how they look.
    pub fn place(&mut self, r: PxRect, look: impl Hash) -> Option<PxRect> {
        let r = r.intersect(&self.clip);
        if r.is_empty() {
            return None;
        }
        if let Some(marks) = &mut self.marks {
            marks.push((r, hash(look)));
            return None;
        }
        Some(r)
    }

    fn row(&mut self, x: i32, y: i32, w: i32) -> &mut [u32] {
        let start = y as usize * self.stride + x as usize;
        &mut self.pixels[start..start + w as usize]
    }

    /// Fills the part of `r` inside `clip`.
    pub fn fill(&mut self, r: PxRect, clip: PxRect, color: u32) {
        let Some(r) = self.place(r.intersect(&clip), (0u8, color)) else { return };
        for y in r.y..r.y + r.h {
            self.row(r.x, y, r.w).fill(color);
        }
    }

    /// Copies an opaque image to `(x, y)`.
    pub fn copy(&mut self, x: i32, y: i32, image: Image, clip: PxRect) {
        self.each_row(x, y, image, 1, clip, |dst, src| dst.copy_from_slice(src));
    }

    /// Draws a premultiplied image over what is there.
    pub fn blend(&mut self, x: i32, y: i32, image: Image, clip: PxRect) {
        self.each_row(x, y, image, 2, clip, |dst, src| {
            for (d, s) in dst.iter_mut().zip(src) {
                *d = match s >> 24 {
                    0 => *d,
                    255 => *s,
                    a => s.wrapping_add(scale(*d, 255 - a)),
                };
            }
        });
    }

    /// Draws a rectangle of one premultiplied colour over what is there.
    pub fn blend_rect(&mut self, r: PxRect, clip: PxRect, color: u32) {
        let Some(r) = self.place(r.intersect(&clip), (3u8, color)) else { return };
        let keep = 255 - (color >> 24);
        for y in r.y..r.y + r.h {
            for d in self.row(r.x, y, r.w) {
                *d = color.wrapping_add(scale(*d, keep));
            }
        }
    }

    /// Draws a premultiplied image where `m` brings it, with smooth edges, over
    /// what is there. `opacity` is up to 255.
    pub fn blend_through(&mut self, tile: &Tile, m: &Affine, clip: PxRect, opacity: u32) {
        let clip = clip.intersect(&self.bounds());
        let (w, h) = (tile.width as i32, tile.height as i32);
        let whole = |v: f32| (v - v.round()).abs() < 1.0 / 64.0;
        if (m.a, m.b, m.c, m.d) == (1.0, 0.0, 0.0, 1.0) && whole(m.e) && whole(m.f) && opacity == 255 {
            let (x, y) = (m.e.round() as i32, m.f.round() as i32);
            return match &tile.pixels {
                Pixels::Solid(c) => self.blend_rect(PxRect::new(x, y, w, h), clip, *c),
                Pixels::Bitmap(p) => self.blend(x, y, Image { pixels: p, width: tile.width, id: tile.id }, clip),
                Pixels::Packed(..) => {}
            };
        }
        let det = f64::from(m.a) * f64::from(m.d) - f64::from(m.b) * f64::from(m.c);
        // It is seen from the side, or is nowhere.
        if !det.is_finite() || det.abs() < 1e-9 {
            return;
        }
        let place = [m.a, m.b, m.c, m.d, m.e, m.f].map(f32::to_bits);
        let Some(clip) = self.place(clip, (4u8, place, opacity, tile.id)) else { return };
        let [a, b, c, d] = [m.d, -m.b, -m.c, m.a].map(|v| f64::from(v) / det);
        let texel = |x: i32, y: i32| match &tile.pixels {
            _ if x < 0 || y < 0 || x >= w || y >= h => 0,
            Pixels::Solid(c) => *c,
            Pixels::Bitmap(p) => p[(y * w + x) as usize],
            Pixels::Packed(..) => 0,
        };
        for y in clip.y..clip.y + clip.h {
            // Where the middle of the first pixel is in the image, as the
            // distance from the middle of its first one.
            let (px, py) = (f64::from(clip.x) + 0.5 - f64::from(m.e), f64::from(y) + 0.5 - f64::from(m.f));
            let (u, v) = (a * px + c * py - 0.5, b * px + d * py - 0.5);
            // Which part of the row can show something of it.
            let (mut from, mut to) = (0.0, f64::from(clip.w));
            for (start, step, size) in [(u, a, w), (v, b, h)] {
                let (low, high) = (-1.0 - start, f64::from(size) - start);
                if step.abs() < 1e-12 {
                    if low > 0.0 || high < 0.0 {
                        to = 0.0;
                    }
                    continue;
                }
                let (s, e) = (low / step, high / step);
                from = f64::max(from, s.min(e));
                to = f64::min(to, s.max(e).floor() + 1.0);
            }
            let (from, to) = (from.ceil() as i32, to as i32);
            if from >= to {
                continue;
            }
            for (i, out) in (from..to).zip(self.row(clip.x + from, y, to - from)) {
                let (u, v) = (u + a * f64::from(i), v + b * f64::from(i));
                let (x, y) = (u.floor(), v.floor());
                let (right, down) = (((u - x) * 255.0).round() as u32, ((v - y) * 255.0).round() as u32);
                let (x, y) = (x as i32, y as i32);
                let mix = |p: u32, q: u32, k: u32| match k {
                    0 => p,
                    _ if p == q => p,
                    _ => scale(p, 255 - k).wrapping_add(scale(q, k)),
                };
                let top = mix(texel(x, y), texel(x + 1, y), right);
                let mut s = if down == 0 { top } else { mix(top, mix(texel(x, y + 1), texel(x + 1, y + 1), right), down) };
                if opacity < 255 {
                    s = scale(s, opacity);
                }
                *out = match s >> 24 {
                    0 => *out,
                    255 => s,
                    k => s.wrapping_add(scale(*out, 255 - k)),
                };
            }
        }
    }

    fn each_row(
        &mut self,
        x: i32,
        y: i32,
        image: Image,
        kind: u8,
        clip: PxRect,
        f: impl Fn(&mut [u32], &[u32]),
    ) {
        let Image { pixels, width: w, id } = image;
        if w == 0 {
            return;
        }
        let h = (pixels.len() / w as usize) as i32;
        let Some(r) = self.place(PxRect::new(x, y, w as i32, h).intersect(&clip), (kind, x, y, w, id)) else { return };
        for row in r.y..r.y + r.h {
            let from = (row - y) as usize * w as usize + (r.x - x) as usize;
            f(self.row(r.x, row, r.w), &pixels[from..from + r.w as usize]);
        }
    }
}

/// Multiplies all four channels by `k / 255`, rounded.
fn scale(c: u32, k: u32) -> u32 {
    let part = |c: u32| {
        let v = c * k + 0x0080_0080;
        ((v + ((v >> 8) & 0x00ff_00ff)) >> 8) & 0x00ff_00ff
    };
    part(c & 0x00ff_00ff) | part((c >> 8) & 0x00ff_00ff) << 8
}

/// Tiles that a frame could not show as they should be.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gaps {
    /// Nothing there; the background shows.
    pub missing: usize,
    /// An older version was shown.
    pub stale: usize,
}

/// Draws the page into the part `area` of the frame, scrolled by `scroll`
/// device pixels. `spots` are the visible tiles. Where tiles are missing, or
/// outside the page, `background` shows.
pub fn compose_page(
    frame: &mut Frame,
    area: PxRect,
    tiles: &TileCache,
    spots: &[Spot],
    content: (u32, u32),
    scroll: (i32, i32),
    background: u32,
) -> Gaps {
    let (dx, dy) = (area.x - scroll.0, area.y - scroll.1);
    let (cw, ch) = (content.0 as i32, content.1 as i32);
    // Beside and below the page.
    frame.fill(
        PxRect::new(dx + cw, area.y, area.w, area.h),
        area,
        background,
    );
    frame.fill(
        PxRect::new(area.x, dy + ch, area.w, area.h),
        area,
        background,
    );
    let mut gaps = Gaps::default();
    for spot in spots {
        let (x, y) = (dx + (spot.col * TILE) as i32, dy + (spot.row * TILE) as i32);
        let tile = spot.key.and_then(|k| tiles.get(&k));
        let shown = tile.or_else(|| tiles.get(&spot.before?));
        match shown.map(|t| (&t.pixels, t)) {
            Some((Pixels::Solid(c), t)) => {
                frame.fill(PxRect::new(x, y, t.width as i32, t.height as i32), area, *c)
            }
            Some((Pixels::Bitmap(p), t)) => frame.copy(x, y, Image { pixels: p, width: t.width, id: t.id }, area),
            _ => {
                gaps.missing += 1;
                let (w, h) = tile_size(content, spot.col, spot.row);
                frame.fill(PxRect::new(x, y, w as i32, h as i32), area, background);
                continue;
            }
        }
        if tile.is_none() || !spot.fresh {
            gaps.stale += 1;
        }
    }
    gaps
}

/// Draws a part that does not scroll.
pub fn compose_layer(frame: &mut Frame, area: PxRect, rect: PxRect, tile: &Tile) {
    let at = PxRect::new(area.x + rect.x, area.y + rect.y, rect.w, rect.h);
    match &tile.pixels {
        Pixels::Solid(c) => frame.blend_rect(at, area, *c),
        Pixels::Bitmap(p) => frame.blend(at.x, at.y, Image { pixels: p, width: tile.width, id: tile.id }, area),
        // Layers are always visible and never packed.
        Pixels::Packed(..) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: (u32, u32) = (1280, 10_000);

    fn rows(keys: &[(u32, u32)]) -> Vec<u32> {
        let mut r: Vec<u32> = keys.iter().map(|k| k.1).collect();
        r.dedup();
        r
    }

    fn bitmap(value: u32) -> Tile {
        Tile {
            width: TILE,
            height: TILE,
            dense: false,
            id: new_id(),
            pixels: Pixels::Bitmap((0..TILE * TILE).map(|_| value).collect()),
        }
    }

    #[test]
    fn visible_tiles() {
        let v = visible(PxRect::new(0, 250, 1290, 520), PAGE);
        assert_eq!(rows(&v), [0, 1, 2, 3]);
        assert_eq!(v.len(), 20);
        assert_eq!(rows(&visible(PxRect::new(0, 256, 1280, 256), PAGE)), [1]);
        assert!(visible(PxRect::new(0, 10_000, 1280, 720), PAGE).is_empty());
        assert!(visible(PxRect::new(0, 0, 0, 0), PAGE).is_empty());
        assert_eq!(tile_size((1000, PAGE.1), 3, 39), (232, 16));
    }

    #[test]
    fn tiles_ahead_follow_the_direction() {
        let view = PxRect::new(0, 2560, 256, 512);
        assert_eq!(rows(&ahead(view, PAGE, 1, 99)), [12, 13, 9]);
        assert_eq!(rows(&ahead(view, PAGE, -1, 99)), [9, 8, 12]);
        assert_eq!(rows(&ahead(view, PAGE, 0, 99)), [12, 9]);
        assert_eq!(ahead(view, PAGE, 1, 2).len(), 2);
        let end = PxRect::new(0, 10_000 - 512, 256, 512);
        assert_eq!(rows(&ahead(end, PAGE, 1, 99)), [36]);
    }

    #[test]
    fn far_tiles_go_first() {
        let key = |row| TileKey {
            stamp: 1,
            col: 0,
            row,
        };
        let mut c = TileCache::new(4 * tile_cost());
        let view = PxRect::new(0, 0, 256, 512);
        for row in 0..4 {
            assert!(c.insert(key(row), bitmap(0), view));
        }
        // Too far away to replace anything.
        assert!(!c.insert(key(9), bitmap(0), view));
        assert_eq!(c.len(), 4);
        // The view moves down: the top row is now the farthest.
        assert!(c.insert(key(4), bitmap(0), PxRect::new(0, 768, 256, 512)));
        assert!(!c.contains(&key(0)) && c.contains(&key(3)));
        assert!(c.bytes() <= c.budget());
        c.retain(|k| k.row == 3);
        assert_eq!(c.len(), 1);
        c.clear();
        assert_eq!(c.bytes(), 0);
    }

    #[test]
    fn blank_tiles_hold_no_pixels() {
        let mut p = Pixmap::new(8, 8).unwrap();
        for px in p.data_mut().as_chunks_mut::<4>().0 {
            *px = [10, 20, 30, 255];
        }
        let t = Tile::new(&p, None);
        assert!(matches!(t.pixels, Pixels::Solid(0xff0a_141e)));
        p.data_mut()[4] = 99;
        assert_eq!(Tile::new(&p, None).bytes(), 256);
        let mut packed = Tile::new(&p, Some(&mut Compressor::new()));
        assert!(packed.is_packed() && packed.bytes() < 128);
        packed.unpack(&mut Vec::new());
        let (Pixels::Bitmap(a), Pixels::Bitmap(b)) = (&packed.pixels, &Tile::new(&p, None).pixels) else {
            panic!("not unpacked");
        };
        assert_eq!(a[..], b[..]);
        // Noise stays as it is.
        for (i, v) in p.data_mut().iter_mut().enumerate() {
            *v = (i * i * 31 % 251) as u8;
        }
        let noise = Tile::new(&p, Some(&mut Compressor::new()));
        assert!(noise.dense && !noise.is_packed());
    }

    #[test]
    fn composing_places_and_clips() {
        let mut buf = vec![0u32; 100 * 100];
        let mut f = Frame::new(&mut buf, 100, 100);
        let area = PxRect::new(0, 20, 100, 80);
        let mut tiles = TileCache::new(1 << 24);
        let page = (512, 264);
        let key = |col, row| TileKey {
            stamp: 7,
            col,
            row,
        };
        tiles.insert(key(0, 0), bitmap(1), area);
        // Scrolled so that all four tiles and the end of the page are visible.
        let spots: Vec<Spot> = visible(PxRect::new(206, 244, 100, 80), page)
            .into_iter()
            .map(|(col, row)| Spot { col, row, key: Some(key(col, row)), before: None, fresh: true })
            .collect();
        let gaps = compose_page(&mut f, area, &tiles, &spots, page, (206, 244), 5);
        assert_eq!(gaps, Gaps { missing: 3, stale: 0 });
        let older = Spot { key: None, before: spots[0].key, ..spots[0] };
        let gaps = compose_page(&mut f, area, &tiles, &[older], page, (206, 244), 5);
        assert_eq!(gaps, Gaps { missing: 0, stale: 1 });
        let at = |x: usize, y: usize| buf[y * 100 + x];
        assert_eq!(at(0, 19), 0, "outside the area");
        assert_eq!(at(0, 20), 1);
        assert_eq!(at(49, 31), 1);
        assert_eq!(at(50, 20), 5, "missing tile");
        assert_eq!(at(0, 99), 5, "below the page");
    }

    #[test]
    fn only_what_differs_is_drawn_again() {
        let r = |x: i32| PxRect::new(x, 0, 10, 10);
        let frame = |all: &[(i32, u64)]| all.iter().map(|&(x, look)| (r(x), look)).collect::<Vec<Mark>>();
        let old = frame(&[(0, 1), (50, 2), (90, 3)]);
        assert!(changes(&old, &old).is_empty());
        // Moved, added, removed, in another order.
        assert_eq!(changes(&old, &frame(&[(0, 1), (70, 2), (90, 3)])), [r(50), r(70)]);
        assert_eq!(changes(&old, &frame(&[(0, 1), (50, 2), (20, 7), (90, 3)])), [r(20)]);
        assert_eq!(changes(&old, &frame(&[(0, 1), (90, 3)])), [r(50)]);
        assert_eq!(changes(&old, &frame(&[(50, 2), (0, 1), (90, 3)])).len(), 2);
        // Those beside each other are one, and many are one, too.
        assert_eq!(joined([r(0), r(10), r(20), PxRect::default()]), [PxRect::new(0, 0, 30, 10)]);
        assert_eq!(joined((0..9).map(|i| r(i * 100))), [PxRect::new(0, 0, 810, 10)]);
    }

    #[test]
    fn blending() {
        let mut buf = vec![0xff00_00ffu32; 4];
        let mut f = Frame::new(&mut buf, 4, 1);
        let clip = f.bounds();
        f.blend(0, 0, Image::of(&[0, 0xffff_0000, 0x8080_0000], 3), clip);
        f.blend_rect(PxRect::new(3, 0, 9, 9), clip, 0);
        assert_eq!(buf[0], 0xff00_00ff);
        assert_eq!(buf[1], 0xffff_0000);
        assert_eq!(buf[2], 0xff80_007f);
        assert_eq!(buf[3], 0xff00_00ff);
    }
}
