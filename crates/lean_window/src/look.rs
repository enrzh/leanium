//! What is seen of a page that the user has magnified with two fingers.
//!
//! The page does not get to know another size: its window stays as large as it is, and
//! the user sees a part of that, enlarged. Here is only the arithmetic. Lengths are CSS
//! px of the page, and places in its window go from the top left of that. Places on
//! screen are the same without a magnification.

use lean_paint::Rect;

/// The page is never seen larger than this.
pub const MOST: f32 = 5.0;
/// What is as good as not magnified.
const NEARLY: f32 = 1.02;
/// The scale of sharp pictures is so many times a whole number: rows of tiles then end on
/// whole pixels at every scale.
const STEPS: f32 = 256.0;

/// Which part of its window is seen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// How much larger, from 1 to [`MOST`].
    pub scale: f32,
    /// Where the part starts in the window of the page.
    pub left: f32,
    /// The same from the top.
    pub top: f32,
}

impl Default for Look {
    fn default() -> Look {
        Look { scale: 1.0, left: 0.0, top: 0.0 }
    }
}

/// `v`, or 0 if it is no number.
fn number(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

impl Look {
    /// Whether the page is seen as it is.
    pub fn is_plain(&self) -> bool {
        self.scale <= 1.0
    }

    /// Puts it inside of a window of this size.
    pub fn fit(&mut self, size: (f32, f32)) {
        self.scale = if self.scale.is_finite() { self.scale.clamp(1.0, MOST) } else { 1.0 };
        let most = |size: f32| (number(size) - number(size) / self.scale).max(0.0);
        self.left = number(self.left).clamp(0.0, most(size.0));
        self.top = number(self.top).clamp(0.0, most(size.1));
    }

    /// Goes to a scale; what is at `at` on screen stays there.
    pub fn zoom_to(&mut self, scale: f32, at: (f32, f32), size: (f32, f32)) {
        let scale = if scale.is_finite() { scale.clamp(1.0, MOST) } else { self.scale };
        let under = self.to_page(at);
        self.scale = scale;
        (self.left, self.top) = (under.0 - at.0 / scale, under.1 - at.1 / scale);
        self.fit(size);
    }

    /// Moves the part by a distance on the page. Returns what is left of it for the page to
    /// scroll by.
    pub fn pan(&mut self, by: (f32, f32), size: (f32, f32)) -> (f32, f32) {
        let (dx, dy) = (number(by.0), number(by.1));
        let (left, top) = (self.left, self.top);
        (self.left, self.top) = (left + dx, top + dy);
        self.fit(size);
        let rest = |by: f32, done: f32| if (by - done).abs() < 1e-3 { 0.0 } else { by - done };
        (rest(dx, self.left - left), rest(dy, self.top - top))
    }

    /// The fingers are gone. A scale that sharp pictures can have, and 1 if it is about that.
    pub fn rest(&mut self, size: (f32, f32)) {
        self.scale = if self.scale < NEARLY { 1.0 } else { (self.scale * STEPS).round() / STEPS };
        self.fit(size);
    }

    /// From a place on screen to one in the window of the page.
    pub fn to_page(&self, (x, y): (f32, f32)) -> (f32, f32) {
        (self.left + x / self.scale, self.top + y / self.scale)
    }

    /// The other way round.
    pub fn to_screen(&self, r: Rect) -> Rect {
        Rect::new((r.x - self.left) * self.scale, (r.y - self.top) * self.scale, r.width * self.scale, r.height * self.scale)
    }

    /// Where to look to see a block of the page as wide as possible, for a tap at `at` on
    /// screen: `None` if that would change next to nothing.
    pub fn onto(&self, block: Rect, at: (f32, f32), size: (f32, f32)) -> Option<Look> {
        let sound = [block.x, block.y, block.width, block.height].iter().all(|v| v.is_finite());
        if !sound || block.width < 1.0 || size.0 < 1.0 || size.1 < 1.0 {
            return None;
        }
        // Some room on both sides.
        let scale = (size.0 / (block.width + 16.0)).clamp(1.0, 3.0);
        if scale < 1.1 {
            return None;
        }
        let under = self.to_page(at).1;
        let high = size.1 / scale;
        // All of it if it fits, else what was tapped is in the middle.
        let top = if block.height <= high { block.y - (high - block.height) / 2.0 } else { under - high / 2.0 };
        let mut to = Look { scale, left: block.x - (size.0 / scale - block.width) / 2.0, top };
        to.rest(size);
        Some(to)
    }

    /// Between this one and another, for a movement; `part` goes from 0 to 1.
    pub fn towards(&self, to: &Look, part: f32) -> Look {
        let part = number(part).clamp(0.0, 1.0);
        let mix = |a: f32, b: f32| a + (b - a) * part;
        // The point that both show at the same place stays there: what goes evenly is the
        // width of what is seen.
        let wide = mix(1.0 / self.scale, 1.0 / to.scale);
        Look { scale: 1.0 / wide, left: mix(self.left, to.left), top: mix(self.top, to.top) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (f32, f32) = (1000.0, 800.0);

    fn near(a: (f32, f32), b: (f32, f32)) -> bool {
        (a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01
    }

    #[test]
    fn what_is_between_the_fingers_stays_there() {
        let mut l = Look::default();
        let at = (300.0, 200.0);
        for scale in [1.5, 2.0, 4.0, 3.0] {
            l.zoom_to(scale, at, SIZE);
            assert!(near(l.to_page(at), at), "{l:?}");
        }
        let r = l.to_screen(Rect::new(300.0, 200.0, 10.0, 20.0));
        assert!(near((r.x, r.y), at) && near((r.width, r.height), (30.0, 60.0)), "{r:?}");
        l.zoom_to(1.0, at, SIZE);
        assert_eq!(l, Look::default());
    }

    #[test]
    fn it_stays_inside_and_has_limits() {
        let mut l = Look::default();
        l.zoom_to(100.0, (1000.0, 800.0), SIZE);
        assert_eq!((l.scale, l.left, l.top), (5.0, 800.0, 640.0));
        l.zoom_to(f32::NAN, (0.0, 0.0), SIZE);
        assert_eq!(l.scale, 5.0);
        l.zoom_to(2.0, (f32::NAN, f32::INFINITY), SIZE);
        assert!(l.left.is_finite() && l.top.is_finite());
        l.zoom_to(0.01, (3.0, 4.0), SIZE);
        assert!(l.is_plain());
        // The window has become smaller.
        l.zoom_to(5.0, (1000.0, 800.0), SIZE);
        l.fit((100.0, 100.0));
        assert_eq!((l.left, l.top), (80.0, 80.0));
    }

    #[test]
    fn the_page_scrolls_by_what_is_left() {
        let mut l = Look::default();
        assert_eq!(l.pan((0.0, 30.0), SIZE), (0.0, 30.0));
        l.zoom_to(2.0, (0.0, 0.0), SIZE);
        assert_eq!(l.pan((0.0, 350.0), SIZE), (0.0, 0.0));
        assert_eq!((l.left, l.top), (0.0, 350.0));
        assert_eq!(l.pan((-5.0, 100.0), SIZE), (-5.0, 50.0));
        assert_eq!((l.left, l.top), (0.0, 400.0));
    }

    #[test]
    fn it_comes_to_rest_at_a_scale_for_sharp_pictures() {
        let mut l = Look::default();
        l.zoom_to(1.01, (0.0, 0.0), SIZE);
        l.rest(SIZE);
        assert!(l.is_plain());
        l.zoom_to(2.7182, (0.0, 0.0), SIZE);
        l.rest(SIZE);
        assert_eq!((l.scale * 256.0).fract(), 0.0);
        assert!((l.scale - 2.7182).abs() < 0.01);
    }

    #[test]
    fn a_double_tap_shows_a_block() {
        let l = Look::default();
        let to = l.onto(Rect::new(500.0, 100.0, 384.0, 200.0), (600.0, 150.0), SIZE).unwrap();
        assert!((to.scale - 2.5).abs() < 0.01, "{to:?}");
        let r = to.to_screen(Rect::new(500.0, 100.0, 384.0, 200.0));
        assert!(r.x > 0.0 && r.x + r.width < SIZE.0, "{r:?}");
        assert_eq!(l.onto(Rect::new(0.0, 0.0, 1000.0, 9000.0), (0.0, 0.0), SIZE), None);
        assert_eq!(l.onto(Rect::new(0.0, f32::NAN, 100.0, 90.0), (0.0, 0.0), SIZE), None);
        let half = l.towards(&to, 0.5);
        assert!(half.scale > 1.0 && half.scale < to.scale);
        assert_eq!(l.towards(&to, 0.0), l);
    }
}
