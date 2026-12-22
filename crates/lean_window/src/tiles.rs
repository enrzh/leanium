//! Raster tiles: which ones a view needs, the cache that holds them, and
//! copying them into the window.
//!
//! A tile is a square of the page in device pixels. Its key names the layout
//! it was painted from. Every relayout, and so every change of width or scale
//! factor, gets a new layout id, and tiles of different layouts never mix.

use lean_mem::BudgetedCache;
use lean_paint::Pixmap;

/// Side of a tile in device pixels.
pub const TILE: u32 = 256;

/// Names a tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TileKey {
    /// The layout it shows; ids are unique in the process.
    pub layout: u64,
    /// Column, counted from the left edge of the page.
    pub col: u32,
    /// Row, counted from the top edge of the page.
    pub row: u32,
}

/// Pixels as `0xAARRGGBB`.
pub enum Pixels {
    /// All pixels are equal; blank parts of pages cost nothing.
    Solid(u32),
    /// Row by row.
    Bitmap(Box<[u32]>),
}

/// A painted tile.
pub struct Tile {
    /// Width; less than [`TILE`] at the right edge of the page.
    pub width: u32,
    /// Height; less than [`TILE`] at the bottom edge.
    pub height: u32,
    /// Contents.
    pub pixels: Pixels,
}

/// Converts premultiplied RGBA bytes to `0xAARRGGBB` words.
pub fn to_argb(pixmap: &Pixmap) -> Box<[u32]> {
    pixmap
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&[r, g, b, a]| u32::from_be_bytes([a, r, g, b]))
        .collect()
}

impl Tile {
    /// Takes over a rendered region.
    pub fn new(pixmap: &Pixmap) -> Tile {
        let data = pixmap.data().as_chunks::<4>().0;
        let first = data.first().copied().unwrap_or_default();
        let pixels = if data.iter().all(|p| *p == first) {
            let [r, g, b, a] = first;
            Pixels::Solid(u32::from_be_bytes([a, r, g, b]))
        } else {
            Pixels::Bitmap(to_argb(pixmap))
        };
        Tile {
            width: pixmap.width(),
            height: pixmap.height(),
            pixels,
        }
    }

    /// Heap bytes.
    pub fn bytes(&self) -> usize {
        match &self.pixels {
            Pixels::Solid(_) => 0,
            Pixels::Bitmap(p) => p.len() * 4,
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

/// The tiles a view shows, top to bottom.
pub fn visible(view: PxRect, content: (u32, u32), layout: u64) -> Vec<TileKey> {
    let (cols, rows) = span(view, content);
    rows.flat_map(|row| cols.clone().map(move |col| TileKey { layout, col, row }))
        .collect()
}

/// Tiles worth painting before they are visible, most urgent first: one view
/// ahead in the scroll direction and half a view behind. Stops at `limit` tiles.
pub fn ahead(
    view: PxRect,
    content: (u32, u32),
    layout: u64,
    direction: i8,
    limit: usize,
) -> Vec<TileKey> {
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
        .flat_map(|row| cols.clone().map(move |col| TileKey { layout, col, row }))
        .take(limit)
        .collect()
}

/// A budget with room for three views of this size: what is visible, and the
/// tiles [`ahead`], or the next layout while it replaces the current one.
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
}

impl TileCache {
    /// An empty cache.
    pub fn new(budget: usize) -> Self {
        TileCache {
            cache: BudgetedCache::new(budget),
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

    /// Moves tiles that look the same to another layout.
    pub fn rename(&mut self, from: u64, to: u64, same: &std::collections::HashSet<(u32, u32)>) {
        for &(col, row) in same {
            if let Some(tile) = self.cache.remove(&TileKey { layout: from, col, row }) {
                let cost = tile.bytes();
                // Fits, as it was there before.
                let _ = self.cache.insert(TileKey { layout: to, col, row }, tile, cost);
            }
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

/// A frame being composed, as `0x??RRGGBB` rows.
pub struct Frame<'a> {
    /// `width * height` pixels.
    pub pixels: &'a mut [u32],
    /// Width.
    pub width: i32,
    /// Height.
    pub height: i32,
}

impl Frame<'_> {
    /// The whole frame.
    pub fn bounds(&self) -> PxRect {
        PxRect::new(0, 0, self.width, self.height)
    }

    fn row(&mut self, x: i32, y: i32, w: i32) -> &mut [u32] {
        let start = y as usize * self.width as usize + x as usize;
        &mut self.pixels[start..start + w as usize]
    }

    /// Fills the part of `r` inside `clip`.
    pub fn fill(&mut self, r: PxRect, clip: PxRect, color: u32) {
        let r = r.intersect(&clip).intersect(&self.bounds());
        if r.is_empty() {
            return;
        }
        for y in r.y..r.y + r.h {
            self.row(r.x, y, r.w).fill(color);
        }
    }

    /// Copies an opaque image to `(x, y)`.
    pub fn copy(&mut self, x: i32, y: i32, image: &[u32], w: u32, clip: PxRect) {
        self.each_row(x, y, image, w, clip, |dst, src| dst.copy_from_slice(src));
    }

    /// Draws a premultiplied image over what is there.
    pub fn blend(&mut self, x: i32, y: i32, image: &[u32], w: u32, clip: PxRect) {
        self.each_row(x, y, image, w, clip, |dst, src| {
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
        let r = r.intersect(&clip).intersect(&self.bounds());
        if r.is_empty() {
            return;
        }
        let keep = 255 - (color >> 24);
        for y in r.y..r.y + r.h {
            for d in self.row(r.x, y, r.w) {
                *d = color.wrapping_add(scale(*d, keep));
            }
        }
    }

    fn each_row(
        &mut self,
        x: i32,
        y: i32,
        image: &[u32],
        w: u32,
        clip: PxRect,
        f: impl Fn(&mut [u32], &[u32]),
    ) {
        if w == 0 {
            return;
        }
        let h = (image.len() / w as usize) as i32;
        let r = PxRect::new(x, y, w as i32, h)
            .intersect(&clip)
            .intersect(&self.bounds());
        if r.is_empty() {
            return;
        }
        for row in r.y..r.y + r.h {
            let from = (row - y) as usize * w as usize + (r.x - x) as usize;
            f(self.row(r.x, row, r.w), &image[from..from + r.w as usize]);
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

/// Draws the page into the part `area` of the frame, scrolled by `scroll`
/// device pixels. Where tiles are missing, or outside the page, `background`
/// shows. Returns the number of missing tiles.
pub fn compose_page(
    frame: &mut Frame,
    area: PxRect,
    tiles: &TileCache,
    layout: u64,
    content: (u32, u32),
    scroll: (i32, i32),
    background: u32,
) -> usize {
    let view = PxRect::new(scroll.0, scroll.1, area.w, area.h);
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
    let mut missing = 0;
    for key in visible(view, content, layout) {
        let (x, y) = (dx + (key.col * TILE) as i32, dy + (key.row * TILE) as i32);
        match tiles.get(&key) {
            Some(t) => match &t.pixels {
                Pixels::Solid(c) => {
                    frame.fill(PxRect::new(x, y, t.width as i32, t.height as i32), area, *c)
                }
                Pixels::Bitmap(p) => frame.copy(x, y, p, t.width, area),
            },
            None => {
                missing += 1;
                let (w, h) = tile_size(content, key.col, key.row);
                frame.fill(PxRect::new(x, y, w as i32, h as i32), area, background);
            }
        }
    }
    missing
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: (u32, u32) = (1280, 10_000);

    fn rows(keys: &[TileKey]) -> Vec<u32> {
        let mut r: Vec<u32> = keys.iter().map(|k| k.row).collect();
        r.dedup();
        r
    }

    fn bitmap(value: u32) -> Tile {
        Tile {
            width: TILE,
            height: TILE,
            pixels: Pixels::Bitmap(vec![value; (TILE * TILE) as usize].into()),
        }
    }

    #[test]
    fn visible_tiles() {
        let v = visible(PxRect::new(0, 250, 1290, 520), PAGE, 1);
        assert_eq!(rows(&v), [0, 1, 2, 3]);
        assert_eq!(v.len(), 20);
        assert_eq!(rows(&visible(PxRect::new(0, 256, 1280, 256), PAGE, 1)), [1]);
        assert!(visible(PxRect::new(0, 10_000, 1280, 720), PAGE, 1).is_empty());
        assert!(visible(PxRect::new(0, 0, 0, 0), PAGE, 1).is_empty());
        assert_eq!(tile_size((1000, PAGE.1), 3, 39), (232, 16));
    }

    #[test]
    fn tiles_ahead_follow_the_direction() {
        let view = PxRect::new(0, 2560, 256, 512);
        assert_eq!(rows(&ahead(view, PAGE, 1, 1, 99)), [12, 13, 9]);
        assert_eq!(rows(&ahead(view, PAGE, 1, -1, 99)), [9, 8, 12]);
        assert_eq!(rows(&ahead(view, PAGE, 1, 0, 99)), [12, 9]);
        assert_eq!(ahead(view, PAGE, 1, 1, 2).len(), 2);
        let end = PxRect::new(0, 10_000 - 512, 256, 512);
        assert_eq!(rows(&ahead(end, PAGE, 1, 1, 99)), [36]);
    }

    #[test]
    fn far_tiles_go_first() {
        let key = |row| TileKey {
            layout: 1,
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
        let t = Tile::new(&p);
        assert!(matches!(t.pixels, Pixels::Solid(0xff0a_141e)));
        p.data_mut()[4] = 99;
        assert_eq!(Tile::new(&p).bytes(), 256);
    }

    #[test]
    fn composing_places_and_clips() {
        let mut buf = vec![0u32; 100 * 100];
        let mut f = Frame {
            pixels: &mut buf,
            width: 100,
            height: 100,
        };
        let area = PxRect::new(0, 20, 100, 80);
        let mut tiles = TileCache::new(1 << 24);
        let page = (512, 264);
        let key = |col, row| TileKey {
            layout: 7,
            col,
            row,
        };
        tiles.insert(key(0, 0), bitmap(1), area);
        // Scrolled so that all four tiles and the end of the page are visible.
        let missing = compose_page(&mut f, area, &tiles, 7, page, (206, 244), 5);
        assert_eq!(missing, 3);
        let at = |x: usize, y: usize| buf[y * 100 + x];
        assert_eq!(at(0, 19), 0, "outside the area");
        assert_eq!(at(0, 20), 1);
        assert_eq!(at(49, 31), 1);
        assert_eq!(at(50, 20), 5, "missing tile");
        assert_eq!(at(0, 99), 5, "below the page");
    }

    #[test]
    fn blending() {
        let mut buf = vec![0xff00_00ffu32; 4];
        let mut f = Frame {
            pixels: &mut buf,
            width: 4,
            height: 1,
        };
        let clip = f.bounds();
        f.blend(0, 0, &[0, 0xffff_0000, 0x8080_0000], 3, clip);
        f.blend_rect(PxRect::new(3, 0, 9, 9), clip, 0);
        assert_eq!(buf[0], 0xff00_00ff);
        assert_eq!(buf[1], 0xffff_0000);
        assert_eq!(buf[2], 0xff80_007f);
        assert_eq!(buf[3], 0xff00_00ff);
    }
}
