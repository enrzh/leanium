//! Memory-pressure adapters: plug the caches into a
//! [`lean_mem::PressureController`].
//!
//! ```ignore
//! let fonts = Rc::new(FontContext::new());
//! let images = Rc::new(ImageStore::default());
//! let glyphs = Rc::new(FontReclaim::new(fonts.clone()));
//! let pixels = Rc::new(ImageReclaim::new(images.clone()));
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
pub struct FontReclaim(Rc<FontContext>);

impl FontReclaim {
    /// Wraps a context. Keep your own `Rc` of it for painting.
    pub fn new(fonts: Rc<FontContext>) -> Self {
        FontReclaim(fonts)
    }
}

impl Reclaimable for FontReclaim {
    /// Moderate: halves the glyph cache. Critical: [`FontContext::purge`].
    fn reclaim(&self, level: MemoryPressure) -> usize {
        match level {
            MemoryPressure::None => 0,
            MemoryPressure::Moderate => {
                let held = self.0.memory_usage().glyph_cache_bytes;
                self.0.trim_glyphs(held / 2)
            }
            MemoryPressure::Critical => self.0.purge(),
        }
    }
}

/// Frees decoded pixels of an [`ImageStore`]. Encoded files stay, because
/// they cannot be rebuilt.
pub struct ImageReclaim(Rc<ImageStore>);

impl ImageReclaim {
    /// Wraps a store. Keep your own `Rc` of it for painting.
    pub fn new(images: Rc<ImageStore>) -> Self {
        ImageReclaim(images)
    }
}

impl Reclaimable for ImageReclaim {
    /// Moderate: keeps the most recently used quarter. Critical: all of it.
    fn reclaim(&self, level: MemoryPressure) -> usize {
        match level {
            MemoryPressure::None => 0,
            MemoryPressure::Moderate => {
                let held = self.0.memory_usage().decoded_bytes;
                self.0.trim_decoded(held / 4)
            }
            MemoryPressure::Critical => self.0.purge_decoded(),
        }
    }
}
