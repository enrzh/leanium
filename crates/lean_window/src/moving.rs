//! Parts of a page that move without being painted again: each is one picture
//! that every frame draws somewhere else.
//!
//! Where a part is comes from [`MovingLayer::matrix`]. It does not matter here
//! who has set it: an animation on the page thread, or the window itself, from
//! how far it has scrolled.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use lean_paint::{Affine, Color, DeviceRect, Point, Rect};

use crate::raster::Job;
use crate::scene::{Band, MovingLayer};
use crate::tiles::{Frame, Gaps, PxRect, Tile, TileKey};

/// Most that the picture of one part takes. Larger ones are less sharp.
const MOST: f32 = (16 << 20) as f32;

/// What the window shows of a page.
#[derive(Clone, Copy, Debug)]
pub struct Sight {
    /// Where the page is in the window.
    pub area: PxRect,
    /// How far it is scrolled, in device pixels.
    pub scroll: (i32, i32),
    /// Device pixels per CSS px.
    pub scale: f32,
}

/// Bytes of the picture of a part that is as large as `area`.
pub fn cost(area: Rect, scale: f32) -> usize {
    let r = region(area, scale);
    r.width as usize * r.height as usize * 4
}

/// The whole pixels around `area`, as those of its band.
fn region(area: Rect, scale: f32) -> DeviceRect {
    // Less than a hundredth of a pixel comes from rounding.
    let one = |from: f32, to: f32| {
        let start = (from * scale + 0.01).floor().clamp(-1e8, 1e8);
        (start as i32, ((to * scale - 0.01).ceil() - start).clamp(1.0, 32_768.0) as u32)
    };
    let ((x, width), (y, height)) = (one(area.x, area.right()), one(area.y, area.bottom()));
    DeviceRect { x, y, width, height }
}

/// The picture of a part.
struct Held {
    /// Keeps the address, which is a part of the name, from being used again.
    band: Arc<Band>,
    key: TileKey,
    /// Pixels per CSS px.
    scale: f32,
    /// Somebody has asked for it since the last round.
    used: bool,
}

/// A part in a frame.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Placed {
    id: u64,
    key: TileKey,
    /// From pixels of its picture to those of the window.
    matrix: Affine,
    /// Up to 255.
    opacity: u32,
    /// What can be seen of it.
    rect: PxRect,
}

/// The pictures of all parts that move, and where the last frame had them.
#[derive(Default)]
pub struct Moving {
    held: HashMap<(u64, usize), Held>,
    now: Vec<Placed>,
    last: Vec<Placed>,
    damage: Vec<PxRect>,
}

fn name(l: &MovingLayer) -> (u64, usize) {
    (l.id, Arc::as_ptr(&l.band) as usize)
}

fn stamp() -> u64 {
    // Never one of a scene, which start at 1.
    static NEXT: AtomicU64 = AtomicU64::new(1 << 63);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// How many pixels per CSS px the picture of a part needs.
fn sharpness(l: &MovingLayer, scale: f32) -> f32 {
    let m = &l.matrix;
    let growth = m.a.hypot(m.b).max(m.c.hypot(m.d));
    // In large steps, as each of them paints it again. A little larger than
    // life does not show.
    let step = if growth.is_nan() || growth <= 1.25 { 1.0 } else { growth.min(4.0).log2().ceil().exp2() };
    let most = (MOST / (4.0 * l.area.width * l.area.height).max(1.0)).sqrt();
    (scale * step).min(most)
}

impl Sight {
    /// From CSS px of a part, before its matrix, to pixels of the window.
    fn base(&self, fixed: bool) -> Affine {
        let (x, y) = if fixed { (0, 0) } else { self.scroll };
        Affine::new(self.scale, 0.0, 0.0, self.scale, (self.area.x - x) as f32, (self.area.y - y) as f32)
    }

    /// What can be seen of a part.
    fn rect(&self, l: &MovingLayer) -> PxRect {
        let base = self.base(l.fixed);
        let edge = |v: f32| v.clamp(-1e6, 1e6) as i32;
        let outer = |r: Rect| {
            let (x, y) = (edge(r.x.floor()), edge(r.y.floor()));
            PxRect::new(x, y, edge(r.right().ceil()) - x, edge(r.bottom().ceil()) - y)
        };
        let shown = base.concat(&l.matrix).map_rect(&l.area);
        if ![shown.x, shown.y, shown.width, shown.height].into_iter().all(f32::is_finite) {
            return PxRect::default();
        }
        let shown = outer(shown);
        // Smooth edges, and the place on whole pixels.
        let shown = PxRect::new(shown.x - 1, shown.y - 1, shown.w + 2, shown.h + 2);
        l.clip.map_or(shown, |c| {
            let c = base.map_rect(&c);
            let (x, y) = (edge(c.x.round()), edge(c.y.round()));
            shown.intersect(&PxRect::new(x, y, edge(c.right().round()) - x, edge(c.bottom().round()) - y))
        })
    }

    /// From pixels of a picture with `scale` pixels per CSS px to the window.
    fn matrix(&self, l: &MovingLayer, scale: f32) -> Affine {
        let base = self.base(l.fixed);
        // What does not move is as sharp as the page around it: its corner is on
        // a whole pixel.
        let r = region(l.area, scale);
        let (x, y) = (r.x as f32 / scale, r.y as f32 / scale);
        let at = base.apply(Point::new(x, y));
        let snap = Affine::translate(at.x.round() - at.x, at.y.round() - at.y);
        let into = Affine::translate(x, y).concat(&Affine::scale(1.0 / scale, 1.0 / scale));
        snap.concat(&base).concat(&l.matrix).concat(&into)
    }

    /// Whether a part is in the window, or can be soon.
    fn is_near(&self, l: &MovingLayer) -> bool {
        let (a, r) = (self.area, self.rect(l));
        !r.intersect(&PxRect::new(a.x - a.w / 2, a.y - a.h, 2 * a.w, 3 * a.h)).is_empty()
    }
}

impl Moving {
    /// Asks for the pictures of these parts, of one layout. Those that are not
    /// `ready` have to be painted; `keep` gets the names of what is of use.
    pub fn want(&mut self, layers: &[MovingLayer], sight: &Sight, ready: impl Fn(&TileKey) -> bool, jobs: &mut Vec<Job>, mut keep: impl FnMut(TileKey)) {
        for l in layers.iter().filter(|l| l.opacity > 0.0 && sight.is_near(l)) {
            let name = name(l);
            let sharp = sharpness(l, sight.scale);
            let is_new = self.held.get(&name).is_none_or(|h| h.scale < sharp || h.scale > 4.0 * sharp);
            if is_new {
                let old = self.held.remove(&name);
                // One that looks the same is as good. With the same list it is
                // the pictures in it that are others.
                let same = |h: &&Held| h.scale == sharp && !Arc::ptr_eq(&h.band.list, &l.band.list) && l.band.list.changed_area(&h.band.list).is_none();
                let like = self.held.iter().filter(|(n, _)| n.0 == l.id).map(|(_, h)| h).find(same);
                let key = like.map_or_else(|| TileKey::layer(stamp()), |h| h.key);
                if let Some(old) = old.filter(|o| !ready(&key) && ready(&o.key)) {
                    // Shown until the other one is painted.
                    let address = Arc::as_ptr(&old.band) as usize;
                    self.held.insert((l.id, !address), old);
                }
                self.held.insert(name, Held { band: l.band.clone(), key, scale: sharp, used: true });
            }
            let Some(h) = self.held.get_mut(&name) else { continue };
            h.used = true;
            let (key, scale) = (h.key, h.scale);
            keep(key);
            if ready(&key) {
                continue;
            }
            for (_, h) in self.held.iter_mut().filter(|(n, h)| n.0 == l.id && ready(&h.key)) {
                h.used = true;
                keep(h.key);
            }
            if jobs.iter().any(|j| j.key == key) {
                continue;
            }
            let band = if scale == l.band.scale {
                l.band.clone()
            } else {
                Arc::new(Band { list: l.band.list.clone(), assets: l.band.assets.clone(), scale, page: l.band.page })
            };
            jobs.push(Job { key, band, region: region(l.area, scale), background: Color::TRANSPARENT, pack: false });
        }
    }

    /// Forgets what nobody has asked for since the last time.
    pub fn tidy(&mut self) {
        self.held.retain(|_, h| std::mem::take(&mut h.used));
    }

    /// Whether a part has become so large that its picture has to be another.
    pub fn is_blurred(&self, layers: &[MovingLayer], sight: &Sight) -> bool {
        layers.iter().any(|l| match self.held.get(&name(l)) {
            Some(h) => h.scale < sharpness(l, sight.scale),
            None => l.opacity > 0.0 && sight.is_near(l),
        })
    }

    /// Whether the pictures of all that can be seen are ready.
    pub fn complete(&self, layers: &[MovingLayer], sight: &Sight, ready: impl Fn(&TileKey) -> bool) -> bool {
        let seen = |l: &&MovingLayer| l.opacity > 0.0 && !sight.rect(l).intersect(&sight.area).is_empty();
        layers.iter().filter(seen).all(|l| self.held.get(&name(l)).is_some_and(|h| ready(&h.key)))
    }

    /// Begins a new frame.
    pub fn begin(&mut self) {
        self.now.clear();
    }

    /// Draws some parts, in their order.
    pub fn draw<'l, 't>(
        &mut self,
        f: &mut Frame,
        layers: impl Iterator<Item = &'l MovingLayer>,
        sight: &Sight,
        tile: impl Fn(&TileKey) -> Option<&'t Tile>,
        gaps: &mut Gaps,
    ) {
        for l in layers {
            let rect = sight.rect(l).intersect(&sight.area).intersect(&f.bounds());
            let opacity = (l.opacity.clamp(0.0, 1.0) * 255.0).round() as u32;
            if rect.is_empty() || opacity == 0 {
                continue;
            }
            let own = self.held.get(&name(l)).and_then(|h| Some((h, tile(&h.key)?)));
            let other = || self.held.iter().filter(|(n, _)| n.0 == l.id).find_map(|(_, h)| Some((h, tile(&h.key)?)));
            gaps.stale += usize::from(own.is_none());
            let Some((h, picture)) = own.or_else(other) else {
                gaps.missing += 1;
                continue;
            };
            let matrix = sight.matrix(l, h.scale);
            f.blend_through(picture, &matrix, rect, opacity);
            self.now.push(Placed { id: l.id, key: h.key, matrix, opacity, rect });
        }
    }

    /// Ends a frame: finds out what has moved since the one before.
    pub fn end(&mut self) {
        self.damage.clear();
        // In another order, all of them can look different.
        let ids = |all: &[Placed]| all.iter().map(|p| p.id).collect::<Vec<_>>();
        if ids(&self.now) == ids(&self.last) {
            let pairs = self.last.iter().zip(&self.now).filter(|(old, new)| old != new);
            self.damage.extend(pairs.flat_map(|(old, new)| [old.rect, new.rect]));
        } else {
            self.damage.extend(self.last.iter().chain(&self.now).map(|p| p.rect));
        }
        std::mem::swap(&mut self.last, &mut self.now);
    }

    /// What looks different in the last frame because parts have moved, in
    /// pixels of the window: the place of each before and after.
    pub fn damage(&self) -> &[PxRect] {
        &self.damage
    }

    /// Forgets the pictures, as with another page.
    pub fn clear(&mut self) {
        self.held = HashMap::new();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tiles::Pixels;
    use lean_mem::PageVec;
    use lean_paint::{DisplayList, FontContext, ImageStore, RasterAssets};

    const SIGHT: Sight = Sight { area: PxRect::new(0, 10, 60, 50), scroll: (0, 0), scale: 1.0 };

    fn band(color: Color) -> Arc<Band> {
        let mut list = DisplayList::new();
        list.fill_rect(Rect::new(5.0, 5.0, 10.0, 10.0), color);
        let assets = RasterAssets::new(&list, &FontContext::new(), &ImageStore::new(0));
        Arc::new(Band { list: Arc::new(list), assets, scale: 1.0, page: 0 })
    }

    fn layer(id: u64, matrix: Affine) -> MovingLayer {
        let area = Rect::new(5.0, 5.0, 10.0, 10.0);
        MovingLayer { id, band: band(Color::BLACK), area, matrix, stick: None, opacity: 1.0, clip: None, fixed: false }
    }

    /// Red on the left, blue on the right.
    fn halves(key: TileKey, w: u32, h: u32) -> (TileKey, Tile) {
        let pixels = (0..w * h).map(|i| if i % w < w / 2 { 0xffff_0000 } else { 0xff00_00ff }).collect::<PageVec<u32>>();
        (key, Tile { width: w, height: h, pixels: Pixels::Bitmap(pixels), dense: false })
    }

    struct Window {
        moving: Moving,
        tiles: HashMap<TileKey, Tile>,
        pixels: Vec<u32>,
    }

    impl Window {
        fn new() -> Window {
            Window { moving: Moving::default(), tiles: HashMap::new(), pixels: Vec::new() }
        }

        fn wanted(&mut self, layers: &[MovingLayer], sight: &Sight) -> Vec<Job> {
            let mut jobs = Vec::new();
            let tiles = &self.tiles;
            self.moving.want(layers, sight, |k| tiles.contains_key(k), &mut jobs, |_| {});
            self.moving.tidy();
            jobs
        }

        fn paint(&mut self, jobs: Vec<Job>) {
            self.tiles.extend(jobs.iter().map(|j| halves(j.key, j.region.width, j.region.height)));
        }

        fn frame(&mut self, layers: &[MovingLayer], sight: &Sight) -> Gaps {
            self.pixels = vec![0xffff_ffff; 60 * 60];
            let mut f = Frame { pixels: &mut self.pixels, width: 60, height: 60 };
            let mut gaps = Gaps::default();
            self.moving.begin();
            let tiles = &self.tiles;
            self.moving.draw(&mut f, layers.iter(), sight, |k| tiles.get(k), &mut gaps);
            self.moving.end();
            gaps
        }

        fn at(&self, x: usize, y: usize) -> u32 {
            self.pixels[y * 60 + x] & 0xff_ffff
        }
    }

    #[test]
    fn a_part_moves_turns_and_fades_without_paint() {
        let mut w = Window::new();
        let mut all = vec![layer(1, Affine::IDENTITY)];
        assert_eq!(w.frame(&all, &SIGHT).missing, 1);
        let jobs = w.wanted(&all, &SIGHT);
        assert_eq!((jobs.len(), jobs[0].region.width), (1, 10));
        w.paint(jobs);
        assert_eq!(w.frame(&all, &SIGHT), Gaps::default());
        // It is at (5, 15) in the window, exactly.
        assert_eq!([w.at(4, 15), w.at(5, 15), w.at(9, 24), w.at(10, 15), w.at(14, 24), w.at(15, 24), w.at(5, 14)], [0xff_ffff, 0xff_0000, 0xff_0000, 0xff, 0xff, 0xff_ffff, 0xff_ffff]);
        w.frame(&all, &SIGHT);
        assert!(w.moving.damage().is_empty(), "nothing has moved");
        // Turned about its middle, blue is at the bottom.
        all[0].matrix = Affine::translate(10.0, 10.0).concat(&Affine::rotate_degrees(90.0)).concat(&Affine::translate(-10.0, -10.0));
        w.frame(&all, &SIGHT);
        assert_eq!([w.at(10, 17), w.at(10, 23)], [0xff_0000, 0xff]);
        assert_eq!(w.moving.damage().len(), 2);
        all[0].matrix = Affine::translate(20.0, 0.0);
        all[0].opacity = 0.5;
        w.frame(&all, &SIGHT);
        assert_eq!([w.at(6, 16), w.at(26, 16)], [0xff_ffff, 0xff_7f7f]);
        let [old, new] = w.moving.damage() else { panic!() };
        assert!(old.x <= 5 && old.x + old.w >= 15 && new.x <= 25 && new.x + new.w >= 35);
        assert!(w.wanted(&all, &SIGHT).is_empty(), "nothing to paint for all that");
        // Gone: its old place has to be drawn again.
        w.frame(&[], &SIGHT);
        assert_eq!(w.moving.damage().len(), 1);
    }

    #[test]
    fn scrolling_clips_and_places_in_the_window() {
        let mut w = Window::new();
        let mut all = vec![layer(1, Affine::IDENTITY), MovingLayer { fixed: true, ..layer(2, Affine::translate(30.0, 0.0)) }];
        let jobs = w.wanted(&all, &SIGHT);
        w.paint(jobs);
        let down = Sight { scroll: (0, 10), ..SIGHT };
        w.frame(&all, &down);
        // The toolbar above the page stays free.
        assert_eq!([w.at(6, 9), w.at(6, 10), w.at(6, 14), w.at(6, 15), w.at(36, 16)], [0xff_ffff, 0xff_0000, 0xff_0000, 0xff_ffff, 0xff_0000]);
        all[1].clip = Some(Rect::new(0.0, 0.0, 38.0, 8.0));
        w.frame(&all, &down);
        assert_eq!([w.at(37, 17), w.at(38, 17), w.at(37, 18)], [0xff_0000, 0xff_ffff, 0xff_ffff]);
        // Far away it takes no picture, and one that cannot be seen neither.
        let far = Sight { scroll: (0, 5000), ..SIGHT };
        assert!(!w.moving.is_blurred(&all[..1], &far));
        w.moving.clear();
        w.tiles.clear();
        assert_eq!(w.wanted(&all, &far).len(), 1);
        all[1].matrix = Affine::scale(0.0, 0.0);
        all[0].matrix = Affine::new(f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0);
        w.frame(&all, &SIGHT);
    }

    #[test]
    fn pictures_follow_size_and_looks() {
        let mut w = Window::new();
        let mut all = vec![layer(1, Affine::IDENTITY)];
        let jobs = w.wanted(&all, &SIGHT);
        let first = jobs[0].key;
        w.paint(jobs);
        // The same look in a new layout.
        all[0].band = band(Color::BLACK);
        assert!(w.wanted(&all, &SIGHT).is_empty());
        assert!(w.moving.complete(&all, &SIGHT, |k| *k == first));
        // Another one: the old is shown until it is there.
        all[0].band = band(Color::WHITE);
        let jobs = w.wanted(&all, &SIGHT);
        assert_eq!(jobs.len(), 1);
        assert_eq!(w.frame(&all, &SIGHT), Gaps { missing: 0, stale: 1 });
        w.paint(jobs);
        assert_eq!(w.frame(&all, &SIGHT), Gaps::default());
        // Much larger, it is painted again, and shown until then.
        all[0].matrix = Affine::scale(3.0, 3.0);
        assert!(w.moving.is_blurred(&all, &SIGHT));
        let jobs = w.wanted(&all, &SIGHT);
        assert_eq!(jobs[0].region.width, 40);
        assert_eq!(w.frame(&all, &SIGHT), Gaps { missing: 0, stale: 1 });
        w.paint(jobs);
        assert_eq!(w.frame(&all, &SIGHT), Gaps::default());
        assert!(!w.moving.is_blurred(&all, &SIGHT));
        // No part takes more than its share, however large.
        let huge = MovingLayer { area: Rect::new(0.0, 0.0, 30_000.0, 30_000.0), ..layer(9, Affine::IDENTITY) };
        let r = w.wanted(&[huge], &SIGHT)[0].region;
        assert!(r.width as f32 * r.height as f32 * 4.0 <= MOST * 1.01, "{r:?}");
    }
}
