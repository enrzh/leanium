//! Scroll position and its movement. All lengths are CSS px.
//!
//! Trackpads send pixel deltas, momentum included, and are followed exactly.
//! Keys and wheel notches set a target that is approached smoothly.

use std::time::{Duration, Instant};

/// Time constant of the approach to a target.
const EASE: f32 = 0.045;

/// Where fingers on a trackpad are in what they do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// They have come, or the momentum begins that they have left behind.
    Began,
    /// They move, or the device does not tell of anything else.
    Moved,
    /// They are gone, or the momentum is.
    Ended,
}

#[derive(Clone, Copy, Debug)]
enum Movement {
    /// Exponential approach.
    Ease { to: (f32, f32), last: Instant },
    /// Constant speed in px per second (scripts).
    Glide {
        from: f32,
        to: f32,
        speed: f32,
        start: Instant,
    },
}

/// Scroll state of one page view.
#[derive(Clone, Copy, Debug, Default)]
pub struct Scroll {
    x: f32,
    y: f32,
    limit: (f32, f32),
    movement: Option<Movement>,
    /// Direction of the last vertical movement: -1, 0 or 1.
    direction: i8,
}

impl Scroll {
    /// Starts at an offset. Limits are zero until [`set_limits`](Self::set_limits).
    pub fn at(x: f32, y: f32, limit: (f32, f32)) -> Self {
        let mut s = Scroll::default();
        s.set_limits(limit);
        s.jump(x, y);
        s.direction = 0;
        s
    }

    /// Current offset.
    pub fn offset(&self) -> (f32, f32) {
        (self.x, self.y)
    }

    /// Largest offset.
    pub fn limits(&self) -> (f32, f32) {
        self.limit
    }

    /// Direction of the last vertical movement: -1 up, 1 down, 0 none yet.
    pub fn direction(&self) -> i8 {
        self.direction
    }

    /// Whether [`tick`](Self::tick) has work.
    pub fn moving(&self) -> bool {
        self.movement.is_some()
    }

    /// Sets the largest offset (content minus viewport) and moves inside it.
    pub fn set_limits(&mut self, limit: (f32, f32)) {
        self.limit = (limit.0.max(0.0), limit.1.max(0.0));
        (self.x, self.y) = self.clamp(self.x, self.y);
    }

    fn clamp(&self, x: f32, y: f32) -> (f32, f32) {
        let c = |v: f32, max: f32| {
            if v.is_finite() {
                v.clamp(0.0, max)
            } else {
                0.0
            }
        };
        (c(x, self.limit.0), c(y, self.limit.1))
    }

    /// Goes to an offset at once. Returns whether anything moved.
    pub fn jump(&mut self, x: f32, y: f32) -> bool {
        self.movement = None;
        self.set(x, y)
    }

    fn set(&mut self, x: f32, y: f32) -> bool {
        let (x, y) = self.clamp(x, y);
        if y != self.y {
            self.direction = if y > self.y { 1 } else { -1 };
        }
        let moved = (x, y) != (self.x, self.y);
        (self.x, self.y) = (x, y);
        moved
    }

    /// Follows a pixel delta (trackpad).
    pub fn by(&mut self, dx: f32, dy: f32) -> bool {
        self.jump(self.x + dx, self.y + dy)
    }

    /// Adds a delta to the target and eases there. Repeated calls add up.
    pub fn ease_by(&mut self, dx: f32, dy: f32, now: Instant) {
        let (tx, ty) = match self.movement {
            Some(Movement::Ease { to, .. }) => to,
            _ => (self.x, self.y),
        };
        self.ease_to(tx + dx, ty + dy, now);
    }

    /// Eases to an offset.
    pub fn ease_to(&mut self, x: f32, y: f32, now: Instant) {
        let to = self.clamp(x, y);
        let last = match self.movement {
            Some(Movement::Ease { last, .. }) => last,
            _ => now,
        };
        self.movement = (to != (self.x, self.y)).then_some(Movement::Ease { to, last });
    }

    /// Scrolls vertically at a constant speed, for measurements.
    pub fn glide(&mut self, dy: f32, speed: f32, now: Instant) {
        let to = self.clamp(self.x, self.y + dy).1;
        self.movement = (to != self.y && speed > 0.0).then_some(Movement::Glide {
            from: self.y,
            to,
            speed,
            start: now,
        });
    }

    /// Advances the movement. Returns whether the offset changed.
    pub fn tick(&mut self, now: Instant) -> bool {
        match self.movement {
            None => false,
            Some(Movement::Ease { to, last }) => {
                // After a pause (a slow frame), do not jump more than 50 ms ahead.
                let dt = now
                    .saturating_duration_since(last)
                    .min(Duration::from_millis(50));
                let k = 1.0 - (-dt.as_secs_f32() / EASE).exp();
                let (dx, dy) = (to.0 - self.x, to.1 - self.y);
                if dx.abs() < 0.5 && dy.abs() < 0.5 {
                    return self.jump(to.0, to.1);
                }
                self.movement = Some(Movement::Ease { to, last: now });
                self.set(self.x + dx * k, self.y + dy * k)
            }
            Some(Movement::Glide {
                from,
                to,
                speed,
                start,
            }) => {
                let done = speed * now.saturating_duration_since(start).as_secs_f32();
                if done >= (to - from).abs() {
                    return self.jump(self.x, to);
                }
                self.set(self.x, from + done * (to - from).signum())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Duration = Duration::from_millis(16);

    #[test]
    fn deltas_are_exact_and_clamped() {
        let mut s = Scroll::at(0.0, 0.0, (0.0, 1000.0));
        assert!(s.by(5.0, 30.0));
        assert_eq!(s.offset(), (0.0, 30.0));
        assert_eq!(s.direction(), 1);
        assert!(s.by(0.0, 5000.0));
        assert_eq!(s.offset().1, 1000.0);
        assert!(!s.by(0.0, 1.0), "nothing moves at the end");
        assert!(s.by(0.0, -1.0));
        assert_eq!(s.direction(), -1);
        s.set_limits((0.0, 100.0));
        assert_eq!(s.offset().1, 100.0);
        s.by(f32::NAN, f32::INFINITY);
        assert_eq!(s.offset(), (0.0, 0.0));
    }

    #[test]
    fn easing_arrives_and_adds_up() {
        let t = Instant::now();
        let mut s = Scroll::at(0.0, 0.0, (0.0, 1000.0));
        s.ease_by(0.0, 100.0, t);
        s.ease_by(0.0, 100.0, t);
        let mut last = 0.0;
        let mut now = t;
        let mut frames = 0;
        while s.moving() {
            now += FRAME;
            s.tick(now);
            assert!(s.offset().1 >= last && s.offset().1 <= 200.0);
            last = s.offset().1;
            frames += 1;
            assert!(frames < 60, "must settle within a second");
        }
        assert_eq!(last, 200.0);
        s.ease_to(0.0, 200.0, now);
        assert!(!s.moving(), "already there");
        s.ease_to(0.0, 5000.0, now);
        s.by(0.0, 1.0);
        assert!(!s.moving(), "the trackpad stops an animation");
    }

    #[test]
    fn glide_has_constant_speed() {
        let t = Instant::now();
        let mut s = Scroll::at(0.0, 500.0, (0.0, 1000.0));
        s.glide(-300.0, 1000.0, t);
        s.tick(t + Duration::from_millis(100));
        assert!((s.offset().1 - 400.0).abs() < 0.1);
        s.tick(t + Duration::from_millis(400));
        assert_eq!(s.offset().1, 200.0);
        assert!(!s.moving());
    }
}
