//! Draws a page that is magnified with two fingers, see [`Look`].
//!
//! While the fingers move, the tiles there are put together as without a magnification,
//! and that picture is drawn larger. When they rest, what is seen is painted again in
//! [`Part`]s as sharp as the display is, and the picture goes. Parts are only kept for
//! what is seen, so that takes about as much as the window does, at any scale. Parts of
//! the page that move or stick are drawn through their own matrix and are painted
//! larger by [`Moving`](crate::moving::Moving).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use lean_mem::PageVec;
use lean_paint::DeviceRect;

use super::{moving_in, sight_of, zoom, LayoutInfo, Plan, Seen, Shown, Tiles};
use crate::look::Look;
use crate::moving::{Moving, Sight};
use crate::page::Sharp;
use crate::raster::Job;
use crate::scene::Spot;
use crate::tiles::{changes, compose_layer, compose_page, new_id, tile_size, visible, Frame, Gaps, Image, Mark, Pixels, PxRect, Tile, TileKey, TILE};

/// Size of a sharp part in device pixels.
const WIDE: i32 = 512;
const HIGH: i32 = 256;
/// Most bytes of them, in windows. More is only needed if much is fixed.
const ROOM: usize = 3;

/// Names a sharp part. It never is the name of a layer or of something that moves.
fn stamp() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(3 << 62);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Where a page is in the window, in device pixels.
#[derive(Clone, Copy)]
pub(super) struct Place {
    /// What of the window is the page's.
    pub area: PxRect,
    /// How much larger the page is seen.
    by: f64,
    /// How far the page is scrolled, seen that large.
    shift: (i32, i32),
    /// How far its window is.
    fixed: (i32, i32),
}

impl Place {
    /// Of a page that shows `view` in `area`.
    pub fn of(s: &Shown, area: PxRect, view: PxRect) -> Place {
        let look = s.lens.as_ref().map_or_else(Look::default, |l| l.look);
        let by = f64::from(look.scale);
        let px = by * f64::from(zoom::density(s));
        let whole = |v: f64| v.round().clamp(-1e9, 1e9) as i32;
        let (left, top) = (f64::from(look.left) * px, f64::from(look.top) * px);
        let shift = (whole(f64::from(view.x) * by + left), whole(f64::from(view.y) * by + top));
        Place { area, by, shift, fixed: (whole(left), whole(top)) }
    }

    /// Where the window of the page would be if all of it were seen.
    pub fn window(&self) -> PxRect {
        let large = |v: i32| (f64::from(v) * self.by).round() as i32;
        PxRect::new(self.area.x - self.fixed.0, self.area.y - self.fixed.1, large(self.area.w), large(self.area.h))
    }

    /// How far the page is scrolled in that.
    pub fn scroll(&self) -> (i32, i32) {
        (self.shift.0 - self.fixed.0, self.shift.1 - self.fixed.1)
    }

    /// Device pixels for each of the CSS pixels of the page, which has `density` of them.
    pub fn density(&self, density: f32) -> f32 {
        density * self.by as f32
    }

    /// For what moves on the page.
    fn sight(&self, info: &LayoutInfo) -> Sight {
        Sight { area: self.window(), scroll: self.scroll(), scale: self.density(info.viewport.device_pixel_ratio) }
    }

    fn edge(&self, v: i32) -> i32 {
        (f64::from(v) * self.by).round() as i32
    }

    /// The sharp parts of something that is at `rect` on the page or in its window.
    fn cut(&self, of: TileKey, before: Option<TileKey>, rect: PxRect, fixed: bool, parts: &mut Vec<Part>) {
        let (x0, y0) = (self.edge(rect.x), self.edge(rect.y));
        let (x1, y1) = (self.edge(rect.x + rect.w), self.edge(rect.y + rect.h));
        let by = if fixed { self.fixed } else { self.shift };
        let (left, top) = (self.area.x - by.0, self.area.y - by.1);
        // Which of them are seen: only those are counted out.
        let some = |from: i32, to: i32, at: i32, start: i32, size: i32, step: i32| {
            let first = (start - at - from).max(0) / step;
            let last = (start + size - at).min(to) - from;
            first..(last + step - 1).max(0) / step
        };
        for j in some(y0, y1, top, self.area.y, self.area.h, HIGH) {
            for i in some(x0, x1, left, self.area.x, self.area.w, WIDE) {
                let (x, y) = (x0 + i * WIDE, y0 + j * HIGH);
                let (w, h) = ((x1 - x).min(WIDE), (y1 - y).min(HIGH));
                if w > 0 && h > 0 {
                    parts.push(Part { of, before, at: (i, j), rect: PxRect::new(x, y, w, h), on: (left + x, top + y), above: y0, fixed });
                }
            }
        }
    }
}

/// A piece of a tile of the page, or of something fixed, as it is seen larger.
struct Part {
    of: TileKey,
    /// What was shown in place of that.
    before: Option<TileKey>,
    at: (i32, i32),
    /// In pixels of the magnified page, or of its window.
    rect: PxRect,
    /// Where it is in the frame.
    on: (i32, i32),
    /// Where that tile starts.
    above: i32,
    fixed: bool,
}

/// Names what a part looks like: the tile it is of, which part, and the scale.
type Name = (TileKey, (i32, i32), u32);

struct Held {
    key: TileKey,
    /// The page cannot paint it.
    blank: bool,
}

/// A page that is magnified. Without a magnification there is none.
#[derive(Default)]
pub(super) struct Lens {
    pub look: Look,
    /// It does not change at the moment.
    pub rests: bool,
    /// How large it was when it rested last.
    sharp: f32,
    /// The page as it is without, if not all sharp parts are there.
    plain: PageVec<u32>,
    size: (i32, i32),
    marks: Vec<Mark>,
    gaps: Gaps,
    /// Names what that looks like.
    id: u64,
    parts: HashMap<Name, Held>,
}

impl Lens {
    /// The scale of sharp parts is the one that it rests at.
    pub fn sharpen(&mut self) {
        (self.rests, self.sharp) = (true, self.look.scale);
    }

    /// Bytes besides the parts, which are among the tiles.
    pub fn bytes(&self) -> usize {
        self.plain.len() * 4
    }

    fn name(&self, of: TileKey, at: (i32, i32)) -> Name {
        (of, at, self.look.scale.to_bits())
    }

    /// The picture of a part, or of what was there before it.
    fn tile<'t>(&self, p: &Part, tiles: &'t Tiles) -> Option<(&'t Tile, bool)> {
        let get = |of: TileKey| tiles.layers.get(&self.parts.get(&self.name(of, p.at))?.key);
        let old = || get(p.before?).filter(|t| (t.width as i32, t.height as i32) == (p.rect.w, p.rect.h));
        get(p.of).map(|t| (t, true)).or_else(|| Some((old()?, false)))
    }

    /// Whether the page has said that it cannot paint this.
    fn is_blank(&self, p: &Part) -> bool {
        self.parts.get(&self.name(p.of, p.at)).is_some_and(|h| h.blank)
    }

    /// The page cannot paint the part with this name.
    pub fn give_up(&mut self, key: TileKey) {
        self.parts.values_mut().filter(|h| h.key == key).for_each(|h| h.blank = true);
    }

    fn page_parts(place: &Place, info: &LayoutInfo, spots: &[Spot]) -> Vec<Part> {
        let mut parts = Vec::new();
        for spot in spots {
            let Some(key) = spot.key else { continue };
            let (w, h) = tile_size(info.content_px, spot.col, spot.row);
            let rect = PxRect::new((spot.col * TILE) as i32, (spot.row * TILE) as i32, w as i32, h as i32);
            place.cut(key, spot.before, rect, false, &mut parts);
        }
        parts
    }

    /// Asks for what is seen and not there: of the threads that paint, or of the page if
    /// only that has what is on it. `keep` of the plan gets all that is of use.
    pub fn want(&mut self, place: &Place, plan: &mut Plan, moving: &mut Moving, have: &Tiles, info: &LayoutInfo, view: PxRect) -> Vec<Sharp> {
        let pictures = info.scene.is_pictures();
        let base = sight_of(info, view);
        // A picture does not become sharper by being painted larger.
        let scale = if pictures { base.scale } else { base.scale * self.sharp.max(1.0) };
        let ready = |k: &TileKey| have.layers.contains_key(k);
        moving.want(&moving_in(info, view), &Sight { scale, ..base }, ready, &mut plan.jobs, |k| {
            plan.keep.insert(k);
        });
        if !self.rests {
            // What there is may be of use again if the fingers come back.
            self.parts.retain(|_, h| {
                let stays = ready(&h.key);
                if stays {
                    plan.keep.insert(h.key);
                }
                stays
            });
            return Vec::new();
        }
        let mut parts = Self::page_parts(place, info, &info.scene.spots(&visible(view, info.content_px)));
        for (rect, key, before) in info.scene.layers().into_iter().flatten() {
            place.cut(key, before, rect, true, &mut parts);
        }
        let scale = place.density(info.viewport.device_pixel_ratio);
        let window = (place.area.w.max(1) as usize).saturating_mul(place.area.h.max(1) as usize).saturating_mul(4);
        let (mut room, mut asked) = (window.saturating_mul(ROOM), Vec::new());
        let mut keep = std::collections::HashSet::new();
        for p in &parts {
            let Some(left) = room.checked_sub(p.rect.w as usize * p.rect.h as usize * 4) else { break };
            room = left;
            let name = self.name(p.of, p.at);
            let held = self.parts.entry(name).or_insert_with(|| Held { key: TileKey::layer(stamp()), blank: false });
            let (key, blank) = (held.key, held.blank);
            keep.insert(key);
            if blank || ready(&key) {
                continue;
            }
            if let Some(old) = p.before.and_then(|b| self.parts.get(&self.name(b, p.at))) {
                keep.insert(old.key);
            }
            let mut region = DeviceRect { x: p.rect.x, y: p.rect.y, width: p.rect.w as u32, height: p.rect.h as u32 };
            if pictures {
                asked.push(Sharp { key, fixed: p.fixed, scale, region });
            } else if let Some(band) = info.scene.band_of(&p.of) {
                if !p.fixed {
                    // The band starts where its row does.
                    region.y -= p.above;
                }
                let background = if p.fixed { lean_paint::Color::TRANSPARENT } else { lean_paint::Color::WHITE };
                plan.jobs.push(Job { key, band: band.at_scale(scale), region, background, pack: false });
            }
        }
        self.parts.retain(|_, h| keep.contains(&h.key));
        plan.keep.extend(keep);
        asked
    }

    /// Makes the picture that is drawn larger, or drops it if nobody needs it.
    pub fn prepare(&mut self, place: &Place, tiles: &Tiles, info: &LayoutInfo, seen: &Seen) {
        let parts = Self::page_parts(place, info, &seen.spots);
        let recorded = seen.spots.iter().all(|s| s.key.is_some());
        if self.rests && recorded && parts.iter().all(|p| self.tile(p, tiles).is_some()) {
            (self.plain, self.marks, self.size) = (PageVec::default(), Vec::new(), (0, 0));
            let stale = parts.iter().filter(|p| self.tile(p, tiles).is_some_and(|t| !t.1)).count();
            self.gaps = Gaps { missing: 0, stale };
            return;
        }
        let (w, h) = (place.area.w, place.area.h);
        let mut marks = Vec::with_capacity(self.marks.len());
        self.gaps = plain(&mut Frame::marking(&mut marks, w, h), (w, h), tiles, info, seen);
        if self.size != (w, h) {
            self.plain = PageVec::<u32>::zeroed(w.max(0) as usize * h.max(0) as usize);
            (self.size, self.marks) = ((w, h), Vec::new());
        }
        let parts = changes(&self.marks, &marks);
        if !parts.is_empty() {
            for part in parts {
                plain(&mut Frame::part(&mut self.plain, w as usize, part), (w, h), tiles, info, seen);
            }
            (self.marks, self.id) = (marks, new_id());
        }
        if self.rests && !recorded {
            self.gaps.missing += 1;
        }
    }

    /// Draws the page as it is seen, in place of `compose`. Does the same each time, see
    /// there.
    pub fn compose(&self, f: &mut Frame, place: &Place, tiles: &Tiles, info: &LayoutInfo, seen: &Seen) -> Gaps {
        let (area, mut gaps) = (place.area, self.gaps);
        if self.size.0 > 0 {
            self.enlarge(f, place, seen);
        } else {
            // Beside and below the page.
            f.fill(area, area, info.background);
        }
        for p in Self::page_parts(place, info, &seen.spots) {
            let Some((tile, is_new)) = self.tile(&p, tiles) else {
                gaps.stale += usize::from(self.rests && !self.is_blank(&p));
                continue;
            };
            // An old one is less than the picture, which has the new.
            if !is_new && self.size.0 > 0 {
                gaps.stale += usize::from(self.rests);
                continue;
            }
            match &tile.pixels {
                Pixels::Solid(c) => f.fill(PxRect::new(p.on.0, p.on.1, p.rect.w, p.rect.h), area, *c),
                Pixels::Bitmap(pixels) => f.copy(p.on.0, p.on.1, Image { pixels, width: tile.width, id: tile.id }, area),
                Pixels::Packed(..) => {}
            }
        }
        let sight = place.sight(info);
        tiles.moving.draw(f, seen.moving.iter().filter(|l| !l.fixed), &sight, |k| tiles.layers.get(k), &mut gaps);
        let Some(all) = &seen.layers else {
            gaps.missing += 1;
            return gaps;
        };
        for (rect, key, before) in all {
            let mut parts = Vec::new();
            place.cut(*key, *before, *rect, true, &mut parts);
            let sharp: Option<Vec<_>> = parts.iter().map(|p| self.tile(p, tiles)).collect();
            if let Some(sharp) = sharp.filter(|_| !parts.is_empty()) {
                for (p, (tile, is_new)) in parts.iter().zip(sharp) {
                    gaps.stale += usize::from(!is_new);
                    let at = PxRect::new(p.on.0 - area.x, p.on.1 - area.y, p.rect.w, p.rect.h);
                    compose_layer(f, area, at, tile);
                }
                continue;
            }
            gaps.stale += usize::from(self.rests && parts.iter().any(|p| !self.is_blank(p)));
            let Some(tile) = tiles.layers.get(key).or_else(|| tiles.layers.get(before.as_ref()?)) else {
                gaps.missing += usize::from(!parts.is_empty());
                continue;
            };
            let (by, window) = (place.by as f32, place.window());
            let at = |v: i32, from: i32| from as f32 + v as f32 * by;
            let m = lean_paint::Affine::new(by, 0.0, 0.0, by, at(rect.x, window.x), at(rect.y, window.y));
            // One colour has no edges that could be smooth.
            match &tile.pixels {
                Pixels::Solid(c) => {
                    let (x, y) = (place.edge(rect.x), place.edge(rect.y));
                    let r = PxRect::new(window.x + x, window.y + y, place.edge(rect.x + rect.w) - x, place.edge(rect.y + rect.h) - y);
                    f.blend_rect(r, area, *c);
                }
                _ => f.blend_through(tile, &m, area, 255),
            }
        }
        tiles.moving.draw(f, seen.moving.iter().filter(|l| l.fixed), &sight, |k| tiles.layers.get(k), &mut gaps);
        gaps
    }

    /// Draws the picture of the page larger, with smooth pixels.
    fn enlarge(&self, f: &mut Frame, place: &Place, seen: &Seen) {
        let (by, (w, h)) = (place.by, self.size);
        // Where the picture starts in the frame.
        let x0 = f64::from(place.area.x) + f64::from(seen.view.x) * by - f64::from(place.shift.0);
        let y0 = f64::from(place.area.y) + f64::from(seen.view.y) * by - f64::from(place.shift.1);
        let look = (9u8, self.id, by.to_bits(), x0.to_bits(), y0.to_bits());
        let Some(part) = f.place(place.area, look) else { return };
        if self.plain.len() != w as usize * h as usize || w < 1 || h < 1 {
            return;
        }
        // The two pixels around a place, and how much there is of the second.
        let around = |at: f64, size: i32| {
            let v = ((at + 0.5) / by - 0.5).clamp(0.0, f64::from(size - 1));
            let first = v as usize;
            (first, (first + 1).min(size as usize - 1), ((v - v.floor()) * 256.0) as u32)
        };
        let columns: Vec<_> = (part.x..part.x + part.w).map(|x| around(f64::from(x) - x0, w)).collect();
        let wide = |row: usize, out: &mut Vec<u32>| {
            let row = &self.plain[row * w as usize..(row + 1) * w as usize];
            out.clear();
            out.extend(columns.iter().map(|&(a, b, k)| mix(row[a], row[b], k)));
        };
        // Each row of the picture is used for some rows of the frame.
        let (mut upper, mut lower) = ((usize::MAX, Vec::new()), (usize::MAX, Vec::new()));
        let mut line = vec![0; part.w as usize];
        for y in part.y..part.y + part.h {
            let (a, b, k) = around(f64::from(y) - y0, h);
            if upper.0 != a {
                std::mem::swap(&mut upper, &mut lower);
                if upper.0 != a {
                    wide(a, &mut upper.1);
                    upper.0 = a;
                }
            }
            if lower.0 != b {
                wide(b, &mut lower.1);
                lower.0 = b;
            }
            for ((out, p), q) in line.iter_mut().zip(&upper.1).zip(&lower.1) {
                *out = mix(*p, *q, k);
            }
            f.copy(part.x, y, Image { pixels: &line, width: part.w as u32, id: 0 }, part);
        }
    }
}

/// Draws the page as large as it is, without what lies above it.
fn plain(f: &mut Frame, size: (i32, i32), tiles: &Tiles, info: &LayoutInfo, seen: &Seen) -> Gaps {
    let area = PxRect::new(0, 0, size.0, size.1);
    compose_page(f, area, &tiles.cache, &seen.spots, info.content_px, (seen.view.x, seen.view.y), info.background)
}

/// `k` parts of 256 of the colour `q`, and the rest of `p`.
fn mix(p: u32, q: u32, k: u32) -> u32 {
    const HALF: u32 = 0x00ff_00ff;
    let low = ((p & HALF) * (256 - k) + (q & HALF) * k) >> 8 & HALF;
    let high = ((p >> 8 & HALF) * (256 - k) + (q >> 8 & HALF) * k) & !HALF;
    low | high
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(by: f64, shift: (i32, i32)) -> Place {
        Place { area: PxRect::new(0, 80, 1000, 600), by, shift, fixed: (10, 20) }
    }

    #[test]
    fn colours_are_mixed() {
        assert_eq!(mix(0xff00_ff00, 0xffff_00ff, 0), 0xff00_ff00);
        assert_eq!(mix(0xff00_ff00, 0xffff_00ff, 256), 0xffff_00ff);
        assert_eq!(mix(0xffff_ffff, 0xffff_ffff, 77), 0xffff_ffff);
        assert_eq!(mix(0xff00_0000, 0xffff_ffff, 128), 0xff7f_7f7f);
    }

    #[test]
    fn only_what_is_seen_is_cut_out() {
        let of = TileKey { stamp: 1, col: 0, row: 0 };
        for (by, shift) in [(1.5, (0, 0)), (2.0, (300, 500)), (5.0, (700, 900)), (5.0, (0, 100_000))] {
            let p = place(by, shift);
            let mut parts = Vec::new();
            for row in 0..200 {
                for col in 0..5 {
                    p.cut(of, None, PxRect::new(col * 256, row * 256, 256, 256), false, &mut parts);
                }
            }
            let on: Vec<PxRect> = parts.iter().map(|p| PxRect::new(p.on.0, p.on.1, p.rect.w, p.rect.h)).collect();
            assert!(on.iter().all(|r| !r.intersect(&p.area).is_empty()), "{by}");
            // They cover the window once.
            let covered: i64 = on.iter().map(|r| r.intersect(&p.area).pixels()).sum();
            let right = (f64::from(5 * 256) * by) as i32 - shift.0;
            assert_eq!(covered, PxRect::new(0, 80, right.min(1000), 600).pixels(), "{by}");
        }
    }
}
