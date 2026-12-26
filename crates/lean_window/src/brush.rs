//! What paints in a process of pages, and what that keeps from one picture to the next.
//! Pages without a process have threads for that, which end when nothing is to be painted
//! for some time; the process here has only the thread of the page, so it lets go by itself.

use std::cell::Cell;
use std::time::{Duration, Instant};

use lean_paint::{DecodedImages, Rasterizer};

/// Glyph images that are kept.
const GLYPHS: usize = 1 << 20;
/// Bytes of decoded pictures.
const IMAGES: usize = 16 << 20;
/// How long after the last picture: as long as the threads wait (`raster::PATIENCE`).
const PATIENCE: Duration = Duration::from_secs(3);

/// Paints, and knows when it did.
pub struct Brush {
    rasterizer: Rasterizer,
    images: DecodedImages,
    /// The last time, as long as something may be left of it.
    used: Cell<Option<Instant>>,
}

impl Default for Brush {
    fn default() -> Brush {
        let images = DecodedImages::new(IMAGES);
        Brush { rasterizer: Rasterizer::new(GLYPHS, images.clone()), images, used: Cell::new(None) }
    }
}

impl Brush {
    /// To paint something now.
    pub fn take(&self) -> &Rasterizer {
        self.used.set(Some(Instant::now()));
        &self.rasterizer
    }

    /// When to call [`rest`](Self::rest).
    pub fn due(&self) -> Option<Instant> {
        self.used.get().map(|at| at + PATIENCE)
    }

    /// Lets go of glyphs and working memory if nothing was painted for a while. The next
    /// row draws its glyphs again; decoded pictures stay.
    pub fn rest(&self, now: Instant) {
        if self.due().is_some_and(|due| due <= now) {
            self.let_go(false);
        }
    }

    /// The same at once, and with `all` the decoded pictures too.
    pub fn let_go(&self, all: bool) {
        self.used.set(None);
        self.rasterizer.purge();
        lean_paint::release_scratch();
        if all {
            self.images.trim(0);
        }
        lean_sys::release_free_memory();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_paint::{Color, DeviceRect, DisplayList, FontContext, FontRequest, ImageStore, Point, RasterAssets};

    fn text(brush: &Brush) -> Vec<u8> {
        let (fonts, images, mut list) = (FontContext::new(), ImageStore::new(0), DisplayList::new());
        for run in fonts.shape("Some words", &FontRequest::default(), 15.0) {
            list.shaped_run(&run, Point::new(2.0, 20.0), Color::BLACK, None);
        }
        let assets = RasterAssets::new(&list, &fonts, &images);
        let region = DeviceRect { x: 0, y: 0, width: 100, height: 30 };
        brush.take().render_region(&list, &assets, 1.0, Color::WHITE, region).unwrap().data().to_vec()
    }

    #[test]
    fn a_brush_at_rest_keeps_no_glyphs() {
        let brush = Brush::default();
        assert_eq!(brush.due(), None);
        let painted = text(&brush);
        assert!(brush.rasterizer.glyph_bytes() > 0);
        let due = brush.due().unwrap();
        // Not yet: the user may be scrolling.
        brush.rest(due - Duration::from_millis(1));
        assert!(brush.rasterizer.glyph_bytes() > 0 && brush.due() == Some(due));
        brush.rest(due);
        assert_eq!((brush.rasterizer.glyph_bytes(), brush.due()), (0, None));
        assert!(text(&brush) == painted);
    }
}
