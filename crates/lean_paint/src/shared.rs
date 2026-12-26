//! Painting on other threads.
//!
//! A display list only holds ids. [`RasterAssets`] resolves them once, on the
//! thread that owns the [`FontContext`] and the [`ImageStore`], into handles
//! that share the font files and the encoded images. They never change, so
//! using them needs no lock, and they stay valid if the page goes away.

use crate::display_list::DisplayList;
use crate::fonts::{FontContext, FontId, SharedFont};
use crate::geometry::{Color, DeviceRect};
use crate::glyphs::{Fonts, GlyphCache, SharedFonts};
use crate::images::{DecodedImages, Entry, ImageId, ImageStore, Images, Pixels, Undecoded};
use crate::raster::{paint, RenderError};
use crate::shrink::Need;
use crate::svg::Request;
use std::cell::RefCell;
use std::sync::Arc;
use tiny_skia::Pixmap;

/// The fonts of a display list, sorted by id.
#[derive(Clone, Default)]
pub(crate) struct FontSnapshot(Arc<[(FontId, SharedFont)]>);

impl FontSnapshot {
    #[inline]
    pub fn get(&self, id: FontId) -> Option<&SharedFont> {
        // Pages use a handful of fonts.
        self.0.iter().find(|f| f.0 == id).map(|f| &f.1)
    }
}

/// Everything a display list refers to, for use on any thread.
///
/// Font files stay mapped, and encoded images stay in memory, as long as a
/// clone of this exists. Nothing is copied.
#[derive(Clone, Default)]
pub struct RasterAssets {
    fonts: FontSnapshot,
    images: Arc<[(ImageId, Entry)]>,
}

impl RasterAssets {
    /// Collects the fonts and images of a list.
    pub fn new(list: &DisplayList, fonts: &FontContext, images: &ImageStore) -> Self {
        Self::like(&Self::default(), list, fonts, images)
    }

    /// The same as [`new`](Self::new), but returns a clone of `previous` if it
    /// has what the list needs. Parts of a page mostly use the same fonts.
    pub fn like(
        previous: &Self,
        list: &DisplayList,
        fonts: &FontContext,
        images: &ImageStore,
    ) -> Self {
        let mut ids: Vec<FontId> = Vec::new();
        for font in list.fonts() {
            if !ids.contains(&font) {
                ids.push(font);
            }
        }
        // The same id can mean another face in another context.
        let known = |id: &FontId| {
            let face = previous.fonts.get(*id).map(|f| f.face);
            face.is_some() && face == fonts.face_number(*id)
        };
        let font_snapshot = if ids.iter().all(known) {
            previous.fonts.clone()
        } else {
            let share = |id: FontId| Some((id, fonts.share(id)?));
            FontSnapshot(ids.into_iter().filter_map(share).collect())
        };

        let mut ids: Vec<ImageId> = list.images().iter().map(|d| d.image).collect();
        ids.extend(list.tiled_images().iter().map(|d| d.image));
        ids.sort_unstable_by_key(|i| i.0);
        ids.dedup();
        let entries: Vec<(ImageId, Entry)> = ids
            .into_iter()
            .filter_map(|id| Some((id, images.share(id)?)))
            .collect();
        let same =
            |a: &(ImageId, Entry), b: &(ImageId, Entry)| a.0 == b.0 && a.1.serial() == b.1.serial();
        let image_snapshot = if entries.len() == previous.images.len()
            && entries
                .iter()
                .zip(&*previous.images)
                .all(|(a, b)| same(a, b))
        {
            previous.images.clone()
        } else {
            entries.into()
        };
        Self {
            fonts: font_snapshot,
            images: image_snapshot,
        }
    }

    /// Whether no id means another face or image in `other`.
    pub(crate) fn agrees(&self, other: &Self) -> bool {
        let fonts = Arc::ptr_eq(&self.fonts.0, &other.fonts.0) || {
            let same = |f: &(FontId, SharedFont)| other.fonts.get(f.0).is_none_or(|o| o.face == f.1.face);
            self.fonts.0.iter().all(same)
        };
        fonts && (Arc::ptr_eq(&self.images, &other.images) || {
            let find = |id: ImageId| other.images.iter().find(|o| o.0 == id);
            self.images.iter().all(|i| find(i.0).is_none_or(|o| o.1.serial() == i.1.serial()))
        })
    }

    /// Calls `f` with these fonts and images, and the caches of others.
    pub(crate) fn with(&self, fonts: &dyn Fonts, images: &dyn Images, f: &mut dyn FnMut(&dyn Fonts, &dyn Images)) {
        let (decoded, missing) = images.shared();
        let fonts = SharedFonts {
            fonts: &self.fonts,
            glyphs: fonts.cache(),
        };
        let images = SharedImages {
            entries: &self.images,
            decoded,
            missing,
        };
        f(&fonts, &images);
    }
}

/// The images of a snapshot with the cache of the raster threads.
struct SharedImages<'a> {
    entries: &'a [(ImageId, Entry)],
    decoded: &'a DecodedImages,
    /// Large images that were left out, if they may be.
    missing: Option<&'a RefCell<Vec<Undecoded>>>,
}

impl SharedImages<'_> {
    fn entry(&self, id: ImageId) -> Option<&Entry> {
        let i = self.entries.binary_search_by_key(&id.0, |e| e.0 .0).ok()?;
        self.entries.get(i).map(|e| &e.1)
    }
}

impl Images for SharedImages<'_> {
    fn natural(&self, id: ImageId) -> Option<(u32, u32)> {
        self.entry(id).map(|e| (e.width, e.height))
    }
    fn is_vector(&self, id: ImageId) -> bool {
        self.entry(id).is_some_and(|e| e.vector.is_some())
    }
    fn budget(&self) -> usize {
        self.decoded.budget()
    }
    fn pixels(&self, id: ImageId, need: Need) -> Option<Arc<Pixels>> {
        let entry = self.entry(id)?;
        if let Some(missing) = self.missing {
            if let Some(image) = self.decoded.slow(entry, need) {
                let mut missing = missing.borrow_mut();
                if !missing.contains(&image) {
                    missing.push(image);
                }
                // Another size is better than nothing until then.
                return self.decoded.stand_in(entry);
            }
        }
        self.decoded.pixels(entry, need)
    }
    fn drawing(&self, id: ImageId, request: Request) -> Option<Arc<Pixels>> {
        let entry = self.entry(id)?;
        if let Some(missing) = self.missing {
            if let Some(image) = self.decoded.slow_drawing(entry, request) {
                let mut missing = missing.borrow_mut();
                if !missing.contains(&image) {
                    missing.push(image);
                }
                return None;
            }
        }
        self.decoded.drawing(entry, request)
    }
    fn shared(&self) -> (&DecodedImages, Option<&RefCell<Vec<Undecoded>>>) {
        (self.decoded, self.missing)
    }
}

/// Paints display lists on the thread it is on. Make one per thread.
///
/// It can paint for several pages in turn: glyphs are cached by font face, not
/// by [`FontId`].
pub struct Rasterizer {
    /// Its own, so that drawing a glyph takes no lock.
    glyphs: RefCell<GlyphCache>,
    images: DecodedImages,
}

impl Rasterizer {
    /// Creates a rasteriser that keeps up to `glyph_budget` bytes of glyph
    /// images. Clones of one [`DecodedImages`] are shared by all threads.
    pub fn new(glyph_budget: usize, images: DecodedImages) -> Self {
        Self {
            glyphs: RefCell::new(GlyphCache::new(glyph_budget)),
            images,
        }
    }

    /// Paints a region, like [`render_region`](crate::render_region) and with
    /// the same pixels. `assets` must have been made for `list`; what is
    /// missing in it is not painted.
    pub fn render_region(
        &self,
        list: &DisplayList,
        assets: &RasterAssets,
        scale: f32,
        background: Color,
        region: DeviceRect,
    ) -> Result<Pixmap, RenderError> {
        self.render(list, assets, scale, background, region, None).map(|r| r.0)
    }

    /// The same, but leaves out large images that are not decoded yet, or
    /// paints them from another size, and returns them. After [`DecodedImages::decode`], which any thread can
    /// call, the region has to be painted again.
    pub fn render_draft(
        &self,
        list: &DisplayList,
        assets: &RasterAssets,
        scale: f32,
        background: Color,
        region: DeviceRect,
    ) -> Result<(Pixmap, Vec<Undecoded>), RenderError> {
        self.render(list, assets, scale, background, region, Some(RefCell::default()))
    }

    fn render(
        &self,
        list: &DisplayList,
        assets: &RasterAssets,
        scale: f32,
        background: Color,
        region: DeviceRect,
        missing: Option<RefCell<Vec<Undecoded>>>,
    ) -> Result<(Pixmap, Vec<Undecoded>), RenderError> {
        let images = SharedImages {
            entries: &assets.images,
            decoded: &self.images,
            missing: missing.as_ref(),
        };
        let fonts = SharedFonts {
            fonts: &assets.fonts,
            glyphs: &self.glyphs,
        };
        let painted = paint(list, &images, &fonts, scale, background, region)?;
        Ok((painted, missing.map(RefCell::into_inner).unwrap_or_default()))
    }

    /// Bytes in the glyph cache.
    pub fn glyph_bytes(&self) -> usize {
        self.glyphs.borrow().bytes()
    }

    /// Empties the glyph cache. The decoded images are shared and stay.
    pub fn purge(&self) {
        self.glyphs.borrow_mut().trim_to(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_can_move_to_other_threads() {
        fn send<T: Send>() {}
        fn sync<T: Send + Sync>() {}
        send::<Rasterizer>();
        sync::<RasterAssets>();
        sync::<DisplayList>();
        sync::<DecodedImages>();
    }
}
