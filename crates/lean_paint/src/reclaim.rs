//! Memory-pressure adapters: plug the caches into a
//! [`lean_mem::PressureController`].
//!
//! ```ignore
//! let fonts = Rc::new(FontContext::new());
//! let images = Rc::new(ImageStore::default());
//! let glyphs = Rc::new(FontReclaim::new(fonts.clone()));
//! let pixels = Rc::new(ImageReclaim::new(images.clone()));
//! // An owner that holds the store inside something bigger implements
//! // `AsRef<ImageStore>` for that type and passes an `Rc` of it.
//! controller.register("paint.glyphs", ReclaimStage::TrimCaches, 10, Visibility::Foreground, &glyphs);
//! controller.register("paint.images", ReclaimStage::TrimCaches, 20, Visibility::Foreground, &pixels);
//! ```
//!
//! The controller keeps only a weak reference; the owner keeps the `Rc`s.
//! Both handlers run in well under a millisecond: they free what is cached,
//! and the next paint rebuilds what it needs.

use crate::{FontContext, ImageStore};
use lean_mem::{MemoryPressure, Reclaimable};
use std::rc::Rc;

/// Frees the glyph cache and, under critical pressure, mapped fonts and
/// fallback tables of a [`FontContext`].
///
/// `T` is the [`FontContext`] itself or anything that exposes one through
/// `AsRef`, for owners that keep it inside a larger struct.
pub struct FontReclaim<T = FontContext>(Rc<T>);

impl<T: AsRef<FontContext>> FontReclaim<T> {
    /// Wraps the owner of a context. Keep your own `Rc` of it for painting.
    pub fn new(fonts: Rc<T>) -> Self {
        FontReclaim(fonts)
    }
}

impl<T: AsRef<FontContext>> FontReclaim<T> {
    fn fonts(&self) -> &FontContext {
        (*self.0).as_ref()
    }
}

impl<T: AsRef<FontContext>> Reclaimable for FontReclaim<T> {
    /// Moderate: halves the glyph cache. Critical: [`FontContext::purge`].
    fn reclaim(&self, level: MemoryPressure) -> usize {
        match level {
            MemoryPressure::None => 0,
            MemoryPressure::Moderate => {
                let held = self.fonts().memory_usage().glyph_cache_bytes;
                self.fonts().trim_glyphs(held / 2)
            }
            MemoryPressure::Critical => self.fonts().purge(),
        }
    }
}

/// Frees decoded pixels of an [`ImageStore`]. Encoded files stay, because
/// they cannot be rebuilt.
///
/// `T` is the [`ImageStore`] itself or anything that exposes one through
/// `AsRef`.
pub struct ImageReclaim<T = ImageStore>(Rc<T>);

impl<T: AsRef<ImageStore>> ImageReclaim<T> {
    /// Wraps the owner of a store. Keep your own `Rc` of it for painting.
    pub fn new(images: Rc<T>) -> Self {
        ImageReclaim(images)
    }
}

impl<T: AsRef<ImageStore>> ImageReclaim<T> {
    fn images(&self) -> &ImageStore {
        (*self.0).as_ref()
    }
}

impl<T: AsRef<ImageStore>> Reclaimable for ImageReclaim<T> {
    /// Moderate: keeps the most recently used quarter. Critical: all of it.
    fn reclaim(&self, level: MemoryPressure) -> usize {
        match level {
            MemoryPressure::None => 0,
            MemoryPressure::Moderate => {
                let held = self.images().memory_usage().decoded_bytes;
                self.images().trim_decoded(held / 4)
            }
            MemoryPressure::Critical => self.images().purge_decoded(),
        }
    }
}

impl AsRef<FontContext> for FontContext {
    fn as_ref(&self) -> &FontContext {
        self
    }
}

impl AsRef<ImageStore> for ImageStore {
    fn as_ref(&self) -> &ImageStore {
        self
    }
}
