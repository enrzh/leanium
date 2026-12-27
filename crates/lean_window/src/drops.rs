//! Files that the user drags over the window. The window library names one after the other, and
//! does not say where they are.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use lean_window::input::Mods;
use lean_window::Browser;
use winit::window::Window;

/// How often is looked where they are.
const LOOK: Duration = Duration::from_millis(40);

#[derive(Default)]
pub struct Drops {
    over: Vec<PathBuf>,
    dropped: Vec<PathBuf>,
    /// They have left the window.
    left: bool,
}

impl Drops {
    pub fn hover(&mut self, path: PathBuf) {
        if std::mem::take(&mut self.left) {
            self.over.clear();
        }
        self.over.push(path);
    }

    pub fn drop(&mut self, path: PathBuf) {
        self.dropped.push(path);
    }

    pub fn leave(&mut self) {
        self.left = true;
    }

    /// Tells the browser where they are, once all of them are named. The window shows
    /// everything `down` points further down. Returns when to look again.
    pub fn serve(&mut self, browser: &mut Browser, window: &Window, scale: f32, down: f64, mods: Mods, now: Instant) -> Option<Instant> {
        if self.over.is_empty() && self.dropped.is_empty() {
            self.left = false;
            return None;
        }
        // Without a place they are nowhere.
        #[cfg(target_os = "macos")]
        let place = lean_sys::pointer_in(window);
        #[cfg(not(target_os = "macos"))]
        let place: Option<(f64, f64)> = None;
        let place = place.unwrap_or((-1.0, -1.0));
        let by = window.scale_factor() / f64::from(scale);
        let at = ((place.0 * by) as f32, ((place.1 - down) * by) as f32);
        if !self.dropped.is_empty() {
            browser.files_dropped(&self.dropped, at, mods, now);
            *self = Drops::default();
            return None;
        }
        if self.left {
            browser.files_left();
            *self = Drops::default();
            return None;
        }
        browser.files_over(&self.over, at, mods, now);
        Some(now + LOOK)
    }
}
