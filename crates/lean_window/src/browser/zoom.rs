//! The size of pages: a page of twice the size has a window of half as many CSS
//! pixels, with twice the device pixels for each. So all of the engine follows by
//! itself; here points of the window become points of the page and back.

use std::time::{Duration, Instant};

use lean_shell::Viewport;

use super::{Browser, Shown, TIDY_DELAY};
use crate::zoom::{Way, USUAL};

/// So long the bar tells the size.
const NOTICE: Duration = Duration::from_secs(2);

/// Device pixels for each CSS pixel of the page as it is shown.
pub(super) fn density(s: &Shown) -> f32 {
    Some(s.info.viewport.device_pixel_ratio).filter(|r| r.is_finite() && *r > 0.0).unwrap_or(1.0)
}

impl Browser {
    fn default_zoom(&self) -> u16 {
        self.default_zoom.unwrap_or(USUAL)
    }

    fn zoom_of(&self, url: &str) -> u16 {
        let default = self.default_zoom();
        self.store().zooms.of(url, default)
    }

    /// What a page at this address is laid out for.
    pub(super) fn viewport_for(&self, url: &str) -> Viewport {
        let a = self.page_area();
        let ratio = self.scale * (f32::from(self.zoom_of(url)) / f32::from(USUAL));
        Viewport { width: a.w as f32 / ratio, height: a.h as f32 / ratio, device_pixel_ratio: ratio }
    }

    /// What the page that a tab shows is laid out for.
    pub(super) fn viewport_of(&self, index: usize) -> Viewport {
        let shown = self.tabs.get(index).and_then(|t| t.shown.as_ref());
        self.viewport_for(shown.map_or("", |s| s.info.url.as_str()))
    }

    /// The same for the tab in front.
    pub(super) fn viewport(&self) -> Viewport {
        self.viewport_of(self.active)
    }

    /// How much larger the page in front is drawn than the bars. It is that of the
    /// layout on screen, which can be older than the last change.
    pub fn enlarged(&self) -> f32 {
        self.shown().map_or(1.0, |s| density(s) / self.scale)
    }

    /// How large the user wants the page in front, in percent.
    pub fn zoom(&self) -> u32 {
        self.tab().map_or(USUAL, |t| self.zoom_of(t.url())).into()
    }

    /// Changes the size of all pages of the site in front.
    pub(super) fn change_zoom(&mut self, way: Way, now: Instant) {
        let Some(url) = self.tab().map(|t| t.url().to_owned()) else { return };
        let default = self.default_zoom();
        {
            let mut store = self.store();
            let old = store.zooms.of(&url, default);
            let new = if way == Way::Usual {
                default
            } else {
                way.from(old)
            };
            if (way == Way::Usual || new != old) && store.zooms.set(&url, new, default) {
                // A private window keeps it for itself.
                store.zooms.keep(self.shared.client.profile());
            }
        }
        self.zoom_until = Some(now + NOTICE);
        self.toolbar_dirty = true;
        self.follow_zoom(now);
    }

    /// Tells the page in front, as when the window has another size. Those behind
    /// hear of it when they are shown.
    pub(super) fn follow_zoom(&mut self, now: Instant) {
        self.resize_at.get_or_insert(now);
        self.settling = Some(now);
        self.raster.hurry(true);
        self.tidy_at = Some(now + TIDY_DELAY);
        self.refresh_tiles();
    }

    /// The size, while the bar tells it.
    pub(super) fn zoom_notice(&self) -> Option<u32> {
        self.zoom_until.map(|_| self.zoom())
    }
}
