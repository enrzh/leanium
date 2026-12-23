//! Pictures that move. They do so where someone sees them; elsewhere they cost
//! nothing: no time, no canvas and no timer.

use std::time::{Duration, Instant};

use lean_paint::{Affine, DeviceRect, FontContext, ImageId, Rect};

use super::view::View;
use super::PageSession;

/// The shortest time between two frames.
const FRAME: Duration = Duration::from_millis(16);
/// After scrolling or a new layout, others may be in sight. That is looked up
/// this often.
const LOOK: Duration = Duration::from_millis(100);

/// The moving pictures of a page.
pub(crate) struct Plays {
    /// All of them start here.
    began: Instant,
    all: Vec<ImageId>,
    /// Those in sight, and how large they are there in device pixels.
    seen: Vec<(ImageId, (f32, f32))>,
    /// The layout and the offset that this was looked up for, and when.
    place: Option<(u64, (f32, f32))>,
    looked: Option<Instant>,
    due: Option<Instant>,
    pub damage: Vec<(ImageId, DeviceRect)>,
    paused: bool,
}

impl Default for Plays {
    fn default() -> Plays {
        let now = Instant::now();
        Plays { began: now, all: Vec::new(), seen: Vec::new(), place: None, looked: None, due: None, damage: Vec::new(), paused: false }
    }
}

/// How much larger a transform makes things.
fn growth(t: &Affine) -> f32 {
    let one = |x: f32, y: f32| x.hypot(y);
    let by = one(t.a, t.b).max(one(t.c, t.d));
    if by.is_finite() { by } else { 1.0 }
}

impl View {
    /// A picture has arrived.
    pub(super) fn may_play(&mut self, id: ImageId) {
        if !self.plays.all.contains(&id) && self.images.store.animation_info(id).is_some() {
            self.plays.all.push(id);
            self.plays.place = None;
        }
    }

    /// When a picture moves on, or it is time to look for them.
    fn plays_at(&self) -> Option<Instant> {
        let p = &self.plays;
        if p.all.is_empty() || p.paused {
            return None;
        }
        let look = match p.looked {
            _ if p.place == Some((self.generation, self.scroll)) => None,
            Some(at) => Some(at + LOOK),
            None => Some(p.began),
        };
        look.into_iter().chain(p.due).min()
    }

    /// Finds those that are painted in the window.
    fn find_plays(&mut self) {
        let (size, ratio) = (self.viewport(), self.cx.device_pixel_ratio);
        let window = Rect::new(self.scroll.0, self.scroll.1, size.width, size.height);
        self.plays.seen.clear();
        self.plays.place = Some((self.generation, self.scroll));
        let Some(layout) = &self.layout else { return };
        let fonts = self.fonts.get_or_insert_with(FontContext::new);
        let list = layout.display_list(fonts, window);
        let by = ratio * list.transforms().iter().map(growth).fold(1.0, f32::max);
        let images = list.images().iter().map(|d| (d.image, d.dest, d.dest));
        for (id, area, tile) in images.chain(list.tiled_images().iter().map(|t| (t.image, t.area, t.tiling.tile))) {
            if !self.plays.all.contains(&id) || area.width <= 0.0 || area.height <= 0.0 {
                continue;
            }
            let size = (tile.width * by, tile.height * by);
            match self.plays.seen.iter_mut().find(|s| s.0 == id) {
                Some((_, s)) => *s = (s.0.max(size.0), s.1.max(size.1)),
                None => self.plays.seen.push((id, size)),
            }
        }
    }

    /// Shows the frames that are due.
    fn play(&mut self, now: Instant) {
        if self.plays_at().is_none_or(|t| now < t) {
            return;
        }
        if self.plays.place != Some((self.generation, self.scroll)) && self.plays.looked.is_none_or(|t| now >= t + LOOK) {
            self.plays.looked = Some(now);
            self.find_plays();
        }
        let p = &mut self.plays;
        let clock = now.saturating_duration_since(p.began);
        p.due = None;
        for &id in &p.all {
            let seen = p.seen.iter().find(|s| s.0 == id).map(|s| s.1);
            let step = self.images.store.animate(id, clock, seen);
            if let Some(c) = step.changed {
                let part = DeviceRect { x: c.x as i32, y: c.y as i32, width: c.width, height: c.height };
                match p.damage.iter_mut().find(|d| d.0 == id) {
                    Some(d) => d.1 = union(d.1, part),
                    None => p.damage.push((id, part)),
                }
            }
            if let Some(next) = step.next_due {
                let at = (p.began + next).max(now + FRAME);
                p.due = Some(p.due.map_or(at, |t| t.min(at)));
            }
        }
    }
}

fn union(a: DeviceRect, b: DeviceRect) -> DeviceRect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    let end = |at: i32, size: u32| i64::from(at) + i64::from(size);
    let right = end(a.x, a.width).max(end(b.x, b.width));
    let bottom = end(a.y, a.height).max(end(b.y, b.height));
    DeviceRect { x, y, width: (right - i64::from(x)) as u32, height: (bottom - i64::from(y)) as u32 }
}

impl PageSession<'_> {
    /// When [`play`](Self::play) has something to do.
    pub(super) fn plays_at(&self) -> Option<Instant> {
        self.view.borrow().plays_at().filter(|_| self.visible)
    }

    pub(super) fn play(&mut self, now: Instant) {
        if self.visible {
            self.view.borrow_mut().play(now);
        }
    }

    /// Whether anybody sees the page, as far as moving pictures go. Those of a
    /// page that is not seen give their memory back.
    pub(crate) fn set_playing(&mut self, on: bool) {
        let v = &mut *self.view.borrow_mut();
        let p = &mut v.plays;
        if p.paused != on {
            return;
        }
        p.paused = !on;
        (p.place, p.looked, p.due) = (None, None, None);
        if !on {
            p.seen.clear();
            p.damage.clear();
            let clock = p.began.elapsed();
            for &id in &p.all {
                v.images.store.animate(id, clock, None);
            }
        }
    }
}
