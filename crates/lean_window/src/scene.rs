//! What a layout looks like, as immutable display lists.
//!
//! The page thread records the page in [`Band`]s, one per row of tiles, and
//! puts them into the [`Scene`] of the layout. The UI thread looks up there
//! which tiles it needs and hands the bands to the raster threads. So scrolling
//! needs no page thread as far as bands are recorded.
//!
//! Tiles are named by a stamp, and tiles with one stamp look the same. When a
//! new band shows the same as the one before it, or only differs in some
//! columns, the other tiles keep their stamps and need no painting. That works
//! across layouts: a new scene starts with the bands of the one before, marked
//! as stale. They are shown where the page has not recorded the new ones yet.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use lean_dom::NodeId;
use lean_layout::StickAxis;
use lean_paint::{Affine, Color, DeviceRect, DisplayList, FontContext, ImageId, ImageStore, RasterAssets, Rect};
use lean_style::AnimatedPart;

use crate::raster::Job;
use crate::tiles::{tile_size, PxRect, TileKey, TILE};

/// Most that the display lists of a page may take. Beyond that, the rows
/// farthest from the view go.
const BUDGET: usize = 2 << 20;

fn stamp() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// A recorded part of a page.
pub struct Band {
    /// The commands; the origin is the top left of the recorded area.
    pub list: Arc<DisplayList>,
    /// Its fonts and images.
    pub assets: RasterAssets,
    /// Device pixels per CSS pixel.
    pub scale: f32,
    /// The job of its page, for threads that paint it.
    pub page: u64,
}

impl Band {
    /// The same as it looks if it is larger. The list is shared.
    pub fn at_scale(&self, scale: f32) -> Arc<Band> {
        Arc::new(Band { list: self.list.clone(), assets: self.assets.clone(), scale, page: self.page })
    }
}

/// The size of everything in a scene. Tiles only carry over between scenes
/// with the same width, scale and shift.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    /// Size of the page in device pixels.
    pub content: (u32, u32),
    /// Device pixels per CSS pixel.
    pub scale: f32,
    /// How far the recorded area starts to the left of the page, in device
    /// pixels. Boxes that do not scroll end up there.
    pub shift: i32,
}

struct Row {
    /// `None` if all that was needed of it is painted: a picture is larger than the
    /// tiles made of it. The page is asked again for it then.
    band: Option<Arc<Band>>,
    /// One per column.
    stamps: Box<[u64]>,
    /// Those of the band that this one has replaced, as something to show
    /// until the new tiles are painted.
    before: Box<[u64]>,
    /// Recorded from an earlier layout.
    stale: bool,
    /// What it looks like, one number per column, if the page sends pictures.
    looks: Box<[u64]>,
    /// Bytes of such a picture.
    bytes: usize,
    /// The band is gone, and a tile is missing.
    wanted: bool,
    /// The UI thread has not seen this band.
    unseen: bool,
}

impl Row {
    fn drop_band(&mut self) -> Option<Arc<Band>> {
        self.bytes = 0;
        self.band.take()
    }
}

/// A part that does not scroll.
#[derive(Clone)]
struct Layer {
    rect: PxRect,
    key: TileKey,
    /// What to show until that one is painted.
    before: Option<TileKey>,
    band: Arc<Band>,
}

/// A part that is moved or faded without painting its tiles again, such as one
/// with an animation. The window draws it over the rows.
#[derive(Clone)]
pub struct MovingLayer {
    /// Its name in [`Scene::move_layer`].
    pub id: u64,
    /// What it looks like.
    pub band: Arc<Band>,
    /// All that the band shows, in its own coordinates: before `matrix`, in CSS
    /// px of the page, or of the window if it is `fixed`.
    pub area: Rect,
    /// Where it is now.
    pub matrix: Affine,
    /// It sticks to the window, which moves it by this, across and down, after
    /// `matrix`.
    pub stick: Option<[StickAxis; 2]>,
    /// How much of it is seen, up to 1.
    pub opacity: f32,
    /// What is seen of it at most. The matrix does not move this.
    pub clip: Option<Rect>,
    /// It does not scroll.
    pub fixed: bool,
}

#[derive(Default)]
struct Content {
    rows: BTreeMap<u32, Row>,
    /// `None` until they are recorded.
    layers: Option<Vec<Layer>>,
    /// In the order of painting.
    moving: Vec<MovingLayer>,
}

/// A tile of the page and what there is to show for it.
#[derive(Clone, Copy, Debug)]
pub struct Spot {
    /// Column.
    pub col: u32,
    /// Row.
    pub row: u32,
    /// The tile to show, if the row is recorded.
    pub key: Option<TileKey>,
    /// What to show until that one is painted.
    pub before: Option<TileKey>,
    /// The row was recorded from the current layout.
    pub fresh: bool,
}

/// The display lists of one layout.
pub struct Scene {
    geometry: Geometry,
    content: Mutex<Content>,
    /// The page has recorded something that the UI thread has asked for.
    news: AtomicBool,
    /// Pictures have changed since the window last showed all of it.
    behind: AtomicBool,
}

/// A part of a band in CSS px, with a pixel more on each side for smooth edges.
fn css(r: PxRect, scale: f32) -> Rect {
    let px = |v: i32| (f64::from(v) / f64::from(scale)) as f32;
    Rect::new(px(r.x - 1), px(r.y - 1), px(r.w + 2), px(r.h + 2))
}

impl MovingLayer {
    /// Its name for a part of an element.
    pub fn id_of(node: NodeId, part: AnimatedPart) -> u64 {
        (node.index() as u64) << 3 | part as u64
    }

    /// The same where it is in a window that shows this part of the page. It
    /// goes by whole pixels, of which there are `scale` to a CSS px, so that it
    /// looks as sharp everywhere.
    pub fn seen_from(mut self, window: Rect, scale: f32) -> MovingLayer {
        if let Some([x, y]) = self.stick {
            let by = (x.offset((window.x, window.right())), y.offset((window.y, window.bottom())));
            let whole = |v: f32| (v * scale).round() / scale;
            self.matrix = Affine::translate(whole(by.0), whole(by.1)).concat(&self.matrix);
        }
        self
    }
}

impl Scene {
    /// An empty scene.
    pub fn new(geometry: Geometry) -> Scene {
        Scene { geometry, content: Mutex::default(), news: AtomicBool::new(false), behind: AtomicBool::new(false) }
    }

    /// A scene that starts with the rows of another one, marked as stale.
    pub fn after(previous: &Scene, geometry: Geometry) -> Scene {
        let (old, new) = (previous.geometry, geometry);
        let scene = Scene::new(geometry);
        if old.content.0 != new.content.0 || old.scale != new.scale || old.shift != new.shift {
            return scene;
        }
        {
            let from = previous.lock();
            let mut to = scene.lock();
            to.layers.clone_from(&from.layers);
            to.moving.clone_from(&from.moving);
            for (&row, r) in &from.rows {
                // The last row can have another height now.
                if tile_size(old.content, 0, row) == tile_size(new.content, 0, row) {
                    let (stamps, before, looks) = (r.stamps.clone(), r.before.clone(), r.looks.clone());
                    // Pictures are not kept twice. What is painted is shown until there are others.
                    let band = r.band.clone().filter(|_| looks.is_empty());
                    to.rows.insert(row, Row { band, stamps, before, stale: true, looks, bytes: 0, wanted: r.wanted, unseen: false });
                }
            }
        }
        scene
    }

    fn lock(&self) -> MutexGuard<'_, Content> {
        self.content.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Its size.
    pub fn geometry(&self) -> Geometry {
        self.geometry
    }

    // ----- for the page thread -----

    /// Whether a row is recorded from the current layout, and nothing more is needed of it.
    pub fn is_fresh(&self, row: u32) -> bool {
        self.lock().rows.get(&row).is_some_and(|r| !r.stale && !(r.wanted && r.band.is_none()))
    }

    /// The fonts and images of some band. New bands mostly use the same.
    pub fn some_assets(&self, near: u32) -> RasterAssets {
        let c = self.lock();
        let before = c.rows.range(..=near).next_back();
        before.or(c.rows.iter().next()).and_then(|(_, r)| Some(r.band.as_ref()?.assets.clone())).unwrap_or_default()
    }

    /// Puts in a newly recorded row.
    pub fn put(&self, row: u32, band: Band) {
        let geometry = self.geometry;
        let columns = geometry.content.0.div_ceil(TILE) as usize;
        let known = self.lock().rows.get(&row).and_then(|r| r.band.clone());
        // Compared without the lock. Nobody else puts rows in.
        let part = |i: usize| {
            let (width, height) = tile_size(geometry.content, i as u32, row);
            css(PxRect::new((i as u32 * TILE) as i32 + geometry.shift, 0, width as i32, height as i32), geometry.scale)
        };
        let changed = known.map(|k| band.list.changed_parts(&k.list, &(0..columns).map(part).collect::<Vec<_>>()));
        let mut c = self.lock();
        let old = c.rows.remove(&row);
        let row_now = match (changed, old) {
            (Some(changed), Some(old)) if !changed.contains(&true) => Row { stale: false, ..old },
            (Some(changed), Some(old)) => {
                let mut stamps = old.stamps.clone();
                stamps.iter_mut().zip(changed).filter(|(_, c)| *c).for_each(|(s, _)| *s = stamp());
                Row { band: Some(Arc::new(band)), stamps, before: old.stamps, stale: false, ..old }
            }
            _ => Row {
                band: Some(Arc::new(band)),
                stamps: (0..columns).map(|_| stamp()).collect(),
                before: Box::default(),
                stale: false,
                looks: Box::default(),
                bytes: 0,
                wanted: false,
                unseen: false,
            },
        };
        c.rows.insert(row, row_now);
    }

    // ----- the same for pictures of rows from another process -----

    /// Whether a row is the one that was put in last, for this layout.
    pub fn is_current(&self, row: u32) -> bool {
        self.lock().rows.get(&row).is_some_and(|r| !r.stale)
    }

    /// Whether it is enough to know that a row looks as it did.
    pub fn knows(&self, row: u32) -> bool {
        self.lock().rows.get(&row).is_some_and(|r| !r.looks.is_empty() && !r.wanted)
    }

    /// The row still looks like this. Returns false if it does not, or if its picture is
    /// needed.
    pub fn keep(&self, row: u32, looks: Option<&[u64]>) -> bool {
        let mut c = self.lock();
        let Some(r) = c.rows.get_mut(&row).filter(|r| !r.wanted && looks.is_none_or(|l| *r.looks == *l)) else { return false };
        r.stale = false;
        true
    }

    /// Puts in the picture of a row of `bytes` bytes. Tiles that look the same keep their
    /// stamps.
    pub fn put_picture(&self, row: u32, band: Band, bytes: usize, looks: Vec<u64>) {
        let mut c = self.lock();
        let old = c.rows.remove(&row).filter(|r| r.looks.len() == looks.len());
        let known = old.as_ref().map(|r| (&r.stamps, &r.looks));
        let same = |(i, look): (usize, &u64)| known.and_then(|(stamps, looks)| stamps.get(i).filter(|_| looks.get(i) == Some(look)).copied());
        let stamps: Box<[u64]> = looks.iter().enumerate().map(|l| same(l).unwrap_or_else(stamp)).collect();
        let before = old.map_or_else(Box::default, |old| if old.stamps == stamps { old.before } else { old.stamps });
        let row_now = Row { band: Some(Arc::new(band)), stamps, before, stale: false, looks: looks.into(), bytes, wanted: false, unseen: true };
        let gone = c.rows.insert(row, row_now);
        drop(c);
        drop(gone);
    }

    /// Makes room for the picture of a row: those that are farther from `view` go, until all
    /// have at most `most` bytes. Returns false if there are none.
    pub fn make_room(&self, row: u32, bytes: usize, most: usize, view: &std::ops::Range<u32>) -> bool {
        let gap = |r: u32| view.start.saturating_sub(r).max(r.saturating_sub(view.end.saturating_sub(1)));
        let mut c = self.lock();
        let mut gone = Vec::new();
        let mut all: usize = c.rows.iter().filter(|(r, _)| **r != row).map(|(_, r)| r.bytes).sum();
        while all > 0 && all.saturating_add(bytes) > most {
            let far = c.rows.iter_mut().filter(|(r, now)| **r != row && now.bytes > 0).max_by_key(|(r, _)| gap(**r));
            let Some((_, r)) = far.filter(|(r, _)| gap(**r) > gap(row)) else { return false };
            all = all.saturating_sub(r.bytes);
            gone.extend(r.drop_band());
        }
        drop(c);
        true
    }

    /// The page has to paint this row again.
    pub fn forget(&self, row: u32) {
        if let Some(r) = self.lock().rows.get_mut(&row) {
            (r.stale, r.wanted) = (true, true);
        }
    }

    /// Bytes of the pictures.
    pub fn picture_bytes(&self) -> usize {
        self.lock().rows.values().map(|r| r.bytes).sum()
    }

    /// Puts in the parts that do not scroll, given as rectangles of `band`.
    pub fn put_layers(&self, parts: &[PxRect], band: Option<Band>) {
        let mut c = self.lock();
        let old = c.layers.take().unwrap_or_default();
        let Some(band) = band else {
            c.layers = Some(Vec::new());
            return;
        };
        let changed = old.first().map(|l| {
            let places: Vec<Rect> = parts.iter().map(|r| css(*r, band.scale)).collect();
            band.list.changed_parts(&l.band.list, &places)
        });
        let band = Arc::new(band);
        let same = |(i, rect): (usize, &PxRect)| {
            let l = old.iter().find(|l| l.rect == *rect && l.band.scale == band.scale)?;
            let touched = changed.as_ref()?.get(i).copied()?;
            (!touched).then_some(l.key)
        };
        let layer = |(i, rect): (usize, &PxRect)| Layer {
            rect: *rect,
            key: same((i, rect)).unwrap_or_else(|| TileKey::layer(stamp())),
            before: None,
            band: band.clone(),
        };
        c.layers = Some(parts.iter().enumerate().map(layer).collect());
    }

    /// Puts in the parts that move, in the order of painting, in place of all
    /// before. The tiles stay as they are.
    pub fn put_moving(&self, layers: Vec<MovingLayer>) {
        let old = std::mem::replace(&mut self.lock().moving, layers);
        // Without the lock: it can be the last use of a list.
        drop(old);
    }

    /// Moves or fades one of them. `false` if there is none with this name. No
    /// tile has to be painted for it, so nobody has to wait.
    pub fn move_layer(&self, id: u64, matrix: Affine, opacity: f32) -> bool {
        let mut c = self.lock();
        let Some(l) = c.moving.iter_mut().find(|l| l.id == id) else { return false };
        (l.matrix, l.opacity) = (matrix, opacity);
        true
    }

    /// Pictures have other pixels now, in these parts; see
    /// [`lean_paint::CanvasStore::take_damage`]. Tiles that show them are
    /// painted again, the others stay. Returns whether there are any.
    pub fn repaint(&self, damage: &[(ImageId, DeviceRect)], fonts: &FontContext, images: &ImageStore) -> bool {
        // The area of a list that looks different.
        let area = |list: &DisplayList| {
            let parts = damage.iter().filter(|(id, _)| list.images().iter().any(|d| d.image == *id) || !list.tiled_images().is_empty());
            let areas = parts.filter_map(|(id, part)| list.image_area(*id, images.size(*id)?, *part));
            areas.reduce(|a, b| {
                let (right, bottom) = (a.right().max(b.right()), a.bottom().max(b.bottom()));
                let (x, y) = (a.x.min(b.x), a.y.min(b.y));
                Rect::new(x, y, right - x, bottom - y)
            })
        };
        let fresh = |old: &Band| {
            let assets = RasterAssets::like(&old.assets, &old.list, fonts, images);
            Arc::new(Band { list: old.list.clone(), assets, scale: old.scale, page: old.page })
        };
        let mut any = false;
        let mut c = self.lock();
        for (&row, r) in &mut c.rows {
            let Some(band) = &r.band else { continue };
            let Some(area) = area(&band.list) else { continue };
            r.band = Some(fresh(band));
            let edge = |v: f32| f64::from(v) * f64::from(self.geometry.scale);
            let height = f64::from(tile_size(self.geometry.content, 0, row).1);
            if edge(area.y) - 1.0 >= height || edge(area.bottom()) + 1.0 <= 0.0 {
                continue;
            }
            let shift = f64::from(self.geometry.shift);
            let (left, right) = (edge(area.x) - shift - 1.0, edge(area.right()) - shift + 1.0);
            r.before = r.stamps.clone();
            for (i, s) in r.stamps.iter_mut().enumerate() {
                let start = i as f64 * f64::from(TILE);
                if left < start + f64::from(TILE) && right > start {
                    *s = stamp();
                    any = true;
                }
            }
        }
        let layers = c.layers.iter_mut().flatten();
        let mut new: Option<(Arc<Band>, Option<Rect>)> = None;
        for l in layers {
            // All of them share one list.
            let (band, area) = new.get_or_insert_with(|| {
                let area = area(&l.band.list);
                (if area.is_some() { fresh(&l.band) } else { l.band.clone() }, area)
            });
            let Some(a) = area else { break };
            l.band = band.clone();
            let edge = |v: f32| f64::from(v) * f64::from(band.scale);
            if edge(a.x) - 1.0 < f64::from(l.rect.x + l.rect.w)
                && edge(a.right()) + 1.0 > f64::from(l.rect.x)
                && edge(a.y) - 1.0 < f64::from(l.rect.y + l.rect.h)
                && edge(a.bottom()) + 1.0 > f64::from(l.rect.y)
            {
                l.before = Some(l.key);
                l.key = TileKey::layer(stamp());
                any = true;
            }
        }
        // These are not made of tiles that the page would have to wait for.
        let mut moving = false;
        for l in c.moving.iter_mut().filter(|l| area(&l.band.list).is_some()) {
            l.band = fresh(&l.band);
            moving = true;
        }
        drop(c);
        if any {
            self.behind.store(true, Ordering::Release);
        }
        any || moving
    }

    /// Frames look different. Returns the rows that show one of them, which have
    /// to be recorded again, and whether the parts that do not scroll do so too.
    pub fn outdate(&self, frames: &[ImageId]) -> (Vec<u32>, bool) {
        // They stand in the list, also with a list in their place.
        let has = |list: &DisplayList| list.images().iter().any(|d| frames.contains(&d.image));
        let mut c = self.lock();
        let rows = c.rows.iter_mut().filter(|(_, r)| r.band.as_ref().is_some_and(|b| has(&b.list)));
        let rows = rows.map(|(row, r)| {
            r.stale = true;
            *row
        });
        let rows = rows.collect();
        let layers = c.layers.iter().flatten().next().is_some_and(|l| has(&l.band.list)) || c.moving.iter().any(|l| has(&l.band.list));
        (rows, layers)
    }

    /// Something was recorded again in the scene that is on screen.
    pub fn fall_behind(&self) {
        self.behind.store(true, Ordering::Release);
    }

    /// Whether the window has not shown yet what was repainted.
    pub fn is_behind(&self) -> bool {
        self.behind.load(Ordering::Acquire)
    }

    /// Drops rows far from `near` when all of them take too much memory.
    /// Returns whether there is room for more.
    pub fn trim(&self, near: std::ops::RangeInclusive<u32>) -> bool {
        let mut c = self.lock();
        let size = |r: &Row| r.band.as_ref().map_or(0, |b| b.list.memory_usage());
        let mut bytes: usize = c.rows.values().map(size).sum();
        let room = bytes < BUDGET;
        while bytes > BUDGET {
            let gap = |r: u32| near.start().saturating_sub(r).max(r.saturating_sub(*near.end()));
            let ends = [c.rows.keys().next(), c.rows.keys().next_back()];
            let far = ends.into_iter().flatten().copied().max_by_key(|r| gap(*r));
            let Some(far) = far.filter(|r| gap(*r) > 0) else { break };
            if let Some(r) = c.rows.remove(&far) {
                bytes -= size(&r);
            }
        }
        room
    }

    /// Drops everything; the page is not visible.
    pub fn clear(&self) {
        let old = std::mem::take(&mut *self.lock());
        drop(old);
        self.behind.store(false, Ordering::Release);
    }

    /// Tells the UI thread to look again. The caller wakes it.
    pub fn announce(&self) {
        self.news.store(true, Ordering::Release);
    }

    // ----- for the UI thread -----

    /// Whether something was announced since the last call.
    pub fn take_news(&self) -> bool {
        self.news.swap(false, Ordering::Acquire)
    }

    /// Whether something was announced that was not looked at.
    pub fn has_news(&self) -> bool {
        self.news.load(Ordering::Acquire)
    }

    /// Everything in view is painted. Returns whether that is news.
    pub fn catch_up(&self) -> bool {
        self.behind.swap(false, Ordering::AcqRel)
    }

    /// What there is for tiles given as column and row.
    pub fn spots(&self, tiles: &[(u32, u32)]) -> Vec<Spot> {
        let c = self.lock();
        let key = |stamps: &[u64], col: u32, row: u32| {
            stamps.get(col as usize).map(|&stamp| TileKey { stamp, col, row })
        };
        let spot = |&(col, row): &(u32, u32)| {
            let r = c.rows.get(&row);
            Spot {
                col,
                row,
                key: r.and_then(|r| key(&r.stamps, col, row)),
                before: r.and_then(|r| key(&r.before, col, row)),
                fresh: r.is_some_and(|r| !r.stale),
            }
        };
        tiles.iter().map(spot).collect()
    }

    /// A tile is missing for which there is no job. Returns whether the page has to be asked
    /// for the row again.
    pub fn want(&self, row: u32) -> bool {
        let mut c = self.lock();
        let Some(r) = c.rows.get_mut(&row).filter(|r| r.band.is_none()) else { return false };
        r.wanted = true;
        true
    }

    /// The UI thread has asked for what it needs of these rows.
    pub fn saw(&self, rows: impl Iterator<Item = u32>) {
        let mut c = self.lock();
        for row in rows {
            if let Some(r) = c.rows.get_mut(&row) {
                r.unseen = false;
            }
        }
    }

    /// Drops the pictures of rows that no tile has to be made of any more: `done` says so
    /// of each. Returns whether there were any.
    pub fn shed(&self, done: impl Fn(&TileKey) -> bool) -> bool {
        let mut c = self.lock();
        let mut gone = Vec::new();
        for (&row, r) in c.rows.iter_mut().filter(|(_, r)| r.bytes > 0 && !r.unseen) {
            if (0..).zip(r.stamps.iter()).all(|(col, &stamp)| done(&TileKey { stamp, col, row })) {
                gone.extend(r.drop_band());
            }
        }
        drop(c);
        !gone.is_empty()
    }

    /// The parts that do not scroll, where they are in the page area, and what
    /// to show of them until they are painted.
    /// `None` if the page has not recorded them yet.
    pub fn layers(&self) -> Option<Vec<(PxRect, TileKey, Option<TileKey>)>> {
        let c = self.lock();
        Some(c.layers.as_ref()?.iter().map(|l| (l.rect, l.key, l.before)).collect())
    }

    /// The parts that move, in the order of painting.
    pub fn moving(&self) -> Vec<MovingLayer> {
        self.lock().moving.clone()
    }

    /// Whether what is recorded are pictures from another process, not commands that can be
    /// painted at any scale.
    pub fn is_pictures(&self) -> bool {
        self.lock().rows.values().any(|r| !r.looks.is_empty())
    }

    /// What the tile of a row or a part that does not scroll is made of.
    pub fn band_of(&self, key: &TileKey) -> Option<Arc<Band>> {
        let c = self.lock();
        if key.is_layer() {
            return c.layers.iter().flatten().find(|l| l.key == *key).map(|l| l.band.clone());
        }
        let r = c.rows.get(&key.row)?;
        r.band.clone().filter(|_| r.stamps.get(key.col as usize) == Some(&key.stamp))
    }

    /// The jobs that paint some layers.
    pub fn layer_jobs(&self, keep: impl Fn(&TileKey) -> bool) -> Vec<Job> {
        let c = self.lock();
        let layers = c.layers.iter().flatten().filter(|l| keep(&l.key));
        let job = |l: &Layer| Job {
            key: l.key,
            band: l.band.clone(),
            region: DeviceRect { x: l.rect.x, y: l.rect.y, width: l.rect.w as u32, height: l.rect.h as u32 },
            background: Color::TRANSPARENT,
            pack: false,
        };
        layers.map(job).collect()
    }

    /// The job that paints a tile. `None` if the row was replaced just now, or if its
    /// picture is gone; see [`Scene::want`].
    pub fn job(&self, key: TileKey, pack: bool) -> Option<Job> {
        let (width, height) = tile_size(self.geometry.content, key.col, key.row);
        let c = self.lock();
        let r = c.rows.get(&key.row)?;
        if r.stamps.get(key.col as usize) != Some(&key.stamp) {
            return None;
        }
        Some(Job {
            key,
            band: r.band.clone()?,
            region: DeviceRect { x: (key.col * TILE) as i32 + self.geometry.shift, y: 0, width, height },
            background: Color::WHITE,
            pack,
        })
    }
}

/// The part of the page in a row of tiles, in CSS px.
pub fn row_area(g: &Geometry, row: u32) -> Rect {
    let (_, height) = tile_size(g.content, 0, row);
    let shift = g.shift as f32 / g.scale;
    let y = (row * TILE) as f32 / g.scale;
    Rect::new(-shift, y, g.content.0 as f32 / g.scale + shift, height as f32 / g.scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: Geometry = Geometry { content: (600, 1000), scale: 2.0, shift: 100 };

    fn band(x: &[f32]) -> Band {
        let mut list = DisplayList::new();
        for x in x {
            list.fill_rect(Rect::new(*x, 0.0, 10.0, 10.0), Color::BLACK);
        }
        Band { list: Arc::new(list), assets: RasterAssets::default(), scale: 2.0, page: 0 }
    }

    fn stamps(s: &Scene, row: u32) -> Vec<Option<u64>> {
        s.spots(&[(0, row), (1, row), (2, row)]).iter().map(|s| s.key.map(|k| k.stamp)).collect()
    }

    #[test]
    fn unchanged_tiles_keep_their_stamps() {
        let first = Scene::new(G);
        assert!(stamps(&first, 0)[0].is_none());
        // The page starts 50 CSS px into the recorded area.
        first.put(0, band(&[60.0, 310.0]));
        first.put(1, band(&[60.0]));
        let next = Scene::after(&first, G);
        assert!(!next.is_fresh(0) && !next.spots(&[(0, 0)])[0].fresh);
        assert_eq!(stamps(&next, 0), stamps(&first, 0));
        next.put(0, band(&[60.0, 330.0]));
        next.put(1, band(&[60.0]));
        let (a, b) = (stamps(&first, 0), stamps(&next, 0));
        assert_eq!((a[0], a[1]), (b[0], b[1]));
        assert_ne!(a[2], b[2]);
        assert_eq!(next.spots(&[(2, 0)])[0].before.map(|k| k.stamp), a[2]);
        assert_eq!(stamps(&next, 1), stamps(&first, 1));
        assert!(next.is_fresh(0) && next.is_fresh(1));
        // Jobs are only made for what is there now.
        let key = |stamp: Option<u64>| TileKey { stamp: stamp.unwrap(), col: 2, row: 0 };
        assert!(next.job(key(a[2]), false).is_none());
        assert_eq!(next.job(key(b[2]), false).unwrap().region.width, 88);
        // Another width: nothing carries over.
        let wide = Scene::after(&next, Geometry { content: (700, 1000), ..G });
        assert!(stamps(&wide, 0)[0].is_none());
        // The last row has another height.
        first.put(3, band(&[]));
        let longer = Scene::after(&first, Geometry { content: (600, 1010), ..G });
        assert!(stamps(&longer, 3)[0].is_none() && stamps(&longer, 0)[0].is_some());
    }

    #[test]
    fn far_rows_go_first() {
        let s = Scene::new(Geometry { content: (100, 1_000_000), ..G });
        let long: Vec<f32> = (0..10_000).map(|i| i as f32).collect();
        for row in 0..12 {
            s.put(row, band(&long));
        }
        assert!(!s.trim(2..=3));
        assert!(s.is_fresh(0) && s.is_fresh(3) && !s.is_fresh(11));
        s.clear();
        assert!(s.trim(0..=0) && !s.is_fresh(3));
    }

    #[test]
    fn pictures_go_once_they_are_painted() {
        let s = Scene::new(G);
        s.put_picture(0, band(&[1.0]), 100, vec![1, 2, 3]);
        let first = stamps(&s, 0);
        let key = |i: usize| TileKey { stamp: first[i].unwrap(), col: i as u32, row: 0 };
        // Not before somebody has looked at it, and not while a tile is missing.
        assert!(!s.shed(|_| true));
        s.saw([0, 7].into_iter());
        assert!(!s.shed(|k| k.col != 1) && s.job(key(1), false).is_some());
        assert!(s.shed(|_| true) && s.picture_bytes() == 0 && s.job(key(1), false).is_none());
        // The tiles are still what is shown. If one is lost, the page is asked.
        assert!(s.is_fresh(0) && s.knows(0) && stamps(&s, 0) == first);
        assert!(s.want(0) && !s.want(9) && !s.is_fresh(0) && !s.knows(0) && !s.keep(0, None));
        s.put_picture(0, band(&[1.0]), 100, vec![1, 5, 3]);
        let now = stamps(&s, 0);
        assert!(s.is_fresh(0) && now[0] == first[0] && now[1] != first[1] && now[2] == first[2]);
        assert_eq!(s.spots(&[(1, 0)])[0].before.map(|k| k.stamp), first[1]);
        assert!(!s.want(0));
        // The next layout looks the same, or not.
        let next = Scene::after(&s, G);
        assert!(!next.is_fresh(0) && next.knows(0) && next.picture_bytes() == 0 && stamps(&next, 0) == now);
        assert!(!next.keep(0, Some(&[1, 2, 3])) && next.keep(0, Some(&[1, 5, 3])) && next.is_fresh(0));
        next.forget(0);
        assert!(!next.is_fresh(0) && !next.is_current(0) && !next.knows(0));
    }

    #[test]
    fn pictures_far_from_the_view_make_room() {
        let s = Scene::new(Geometry { content: (100, 1_000_000), ..G });
        let put = |row: u32, view: std::ops::Range<u32>| {
            let room = s.make_room(row, 10, 30, &view);
            if room {
                s.put_picture(row, band(&[]), 10, vec![1]);
            }
            room
        };
        assert!((0..3).all(|r| put(r, 0..2)));
        assert!(!put(3, 0..2), "it is the farthest");
        assert!(put(9, 8..10) && s.picture_bytes() == 30);
        assert!(s.want(0) && !s.want(1) && !s.want(9), "the first one went");
        // One that is too large for all is let in alone.
        assert!(s.make_room(9, 99, 30, &(9..10)) && s.picture_bytes() == 10);
    }

    #[test]
    fn layers_move_without_new_tiles() {
        let s = Scene::new(G);
        s.put(0, band(&[60.0]));
        let before = stamps(&s, 0);
        let layer = |id| MovingLayer {
            id,
            band: Arc::new(band(&[0.0])),
            area: Rect::new(0.0, 0.0, 10.0, 10.0),
            matrix: Affine::IDENTITY,
            stick: None,
            opacity: 1.0,
            clip: None,
            fixed: false,
        };
        assert!(s.moving().is_empty() && !s.move_layer(7, Affine::IDENTITY, 1.0));
        s.put_moving(vec![layer(7), layer(3)]);
        let to = Affine::translate(5.0, 0.0);
        assert!(s.move_layer(3, to, 0.5) && !s.move_layer(4, to, 0.5));
        let now = |s: &Scene| s.moving().iter().map(|l| (l.id, l.matrix, l.opacity)).collect::<Vec<_>>();
        assert_eq!(now(&s), [(7, Affine::IDENTITY, 1.0), (3, to, 0.5)]);
        assert!(!s.is_behind() && stamps(&s, 0) == before);
        // The next layout shows them until it has its own.
        let next = Scene::after(&s, G);
        assert_eq!(now(&next), now(&s));
        next.put_moving(vec![layer(1)]);
        assert_eq!((next.moving().len(), s.moving().len()), (1, 2));
        s.clear();
        assert!(s.moving().is_empty());
    }

    #[test]
    fn layers_are_kept_if_nothing_near_changed() {
        let s = Scene::new(G);
        assert!(s.layers().is_none());
        let parts = [PxRect::new(0, 0, 100, 20), PxRect::new(400, 0, 100, 20)];
        s.put_layers(&parts, Some(band(&[10.0, 210.0])));
        let before = s.layers().unwrap();
        s.put_layers(&parts, Some(band(&[10.0, 220.0])));
        let after = s.layers().unwrap();
        assert_eq!(before[0], after[0]);
        assert_ne!(before[1].1, after[1].1);
        assert_eq!(s.layer_jobs(|_| true).len(), 2);
        s.put_layers(&[], None);
        assert!(s.layers().unwrap().is_empty());
    }

    #[test]
    fn a_part_sticks_to_the_window() {
        let axis = |start| StickAxis { at: 300.0, size: 50.0, start, end: None, hold: (300.0, 1000.0) };
        let layer = MovingLayer {
            id: 1,
            band: Arc::new(band(&[0.0])),
            area: Rect::new(300.0, 300.0, 50.0, 50.0),
            matrix: Affine::scale(2.0, 2.0),
            stick: Some([axis(None), axis(Some(10.0))]),
            opacity: 1.0,
            clip: None,
            fixed: false,
        };
        let at = |y: f32| layer.clone().seen_from(Rect::new(0.0, y, 800.0, 600.0), 2.0).matrix;
        for (y, by) in [(0.0, 0.0), (290.0, 0.0), (400.0, 110.0), (400.6, 110.5), (5000.0, 650.0)] {
            assert_eq!(at(y), Affine::translate(0.0, by).concat(&Affine::scale(2.0, 2.0)), "at {y}");
        }
    }
}
