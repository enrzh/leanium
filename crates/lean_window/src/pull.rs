//! What a trackpad does at the edge of a page: which way two fingers are held to, how far a
//! page follows beyond its end, and how it comes back. Only arithmetic; lengths are CSS px
//! of the window, and more than 0 is towards the end of the page.

/// Movements up to this long do not say yet where the fingers go.
const UNSURE: f32 = 4.0;
/// So many times as far as to the other side is straight.
const STRAIGHT: f32 = 2.0;
/// How much of a pull the page follows at first.
const YIELDS: f32 = 0.55;
/// How fast it comes back: per second.
const STIFF: f32 = 14.0;
/// Fastest momentum that it is hit with, in px per second.
const FASTEST: f32 = 4000.0;

/// Which way fingers are held to.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Way {
    /// Not known yet.
    #[default]
    Unsure,
    /// Only to the sides.
    Across,
    /// Only up and down.
    Down,
    /// Wherever they go.
    Free,
}

/// Holds a movement to the way it began.
#[derive(Clone, Copy, Debug, Default)]
pub struct Lock {
    /// Where it goes.
    pub way: Way,
    sum: (f32, f32),
}

impl Lock {
    /// What is left of a movement.
    pub fn hold(&mut self, (dx, dy): (f32, f32)) -> (f32, f32) {
        if self.way == Way::Unsure {
            self.sum = (self.sum.0 + dx.abs(), self.sum.1 + dy.abs());
            let (x, y) = self.sum;
            if x + y > UNSURE {
                self.way = if y >= x * STRAIGHT {
                    Way::Down
                } else if x >= y * STRAIGHT {
                    Way::Across
                } else {
                    Way::Free
                };
            }
        }
        match self.way {
            Way::Across => (dx, 0.0),
            Way::Down => (0.0, dy),
            Way::Free => (dx, dy),
            Way::Unsure if self.sum.0 > self.sum.1 => (dx, 0.0),
            Way::Unsure => (0.0, dy),
        }
    }
}

/// How far a page of this size follows a pull.
pub fn follows(pull: f32, size: f32) -> f32 {
    if !pull.is_finite() || size < 1.0 {
        return 0.0;
    }
    (1.0 - 1.0 / (pull.abs() * YIELDS / size + 1.0)) * size * pull.signum()
}

/// The pull that it has followed so far.
fn pulled(by: f32, size: f32) -> f32 {
    let part = (by.abs() / size.max(1.0)).min(0.95);
    (1.0 / (1.0 - part) - 1.0) * size.max(1.0) / YIELDS * by.signum()
}

/// How far a page is beyond its end on one axis.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Stretch {
    /// It is not.
    #[default]
    None,
    /// Fingers pull it so far.
    Held(f32),
    /// It comes back: from where, how fast it went then, and since how many seconds.
    Back(f32, f32, f32),
}

impl Stretch {
    /// How far that is to be seen.
    pub fn now(&self, size: f32) -> f32 {
        match *self {
            Stretch::None => 0.0,
            Stretch::Held(pull) => follows(pull, size),
            Stretch::Back(from, speed, t) => (from + (speed + STIFF * from) * t) * (-STIFF * t).exp(),
        }
    }

    /// Whether it comes back.
    pub fn is_back(&self) -> bool {
        matches!(self, Stretch::Back(..))
    }

    /// Fingers are there again.
    pub fn grab(&mut self, size: f32) {
        if self.is_back() {
            *self = Stretch::Held(pulled(self.now(size), size));
        }
    }

    /// Fingers move by `by`. Returns what the page is to scroll by.
    pub fn ease(&mut self, by: f32) -> f32 {
        let Stretch::Held(pull) = *self else { return by };
        let to = pull + by;
        if to * pull > 0.0 {
            *self = Stretch::Held(to);
            return 0.0;
        }
        *self = Stretch::None;
        to
    }

    /// The page cannot scroll on, and fingers pull.
    pub fn pull(&mut self, by: f32) {
        let old = if let Stretch::Held(pull) = *self { pull } else { 0.0 };
        if by != 0.0 && by.is_finite() {
            *self = Stretch::Held(old + by);
        }
    }

    /// The fingers let go.
    pub fn release(&mut self, size: f32) {
        if let Stretch::Held(_) = self {
            *self = Stretch::Back(self.now(size), 0.0, 0.0);
        }
    }

    /// Momentum of this speed has reached the end.
    pub fn hit(&mut self, speed: f32) {
        if *self == Stretch::None && speed.is_finite() && speed != 0.0 {
            *self = Stretch::Back(0.0, speed.clamp(-FASTEST, FASTEST), 0.0);
        }
    }

    /// Some time has passed.
    pub fn tick(&mut self, seconds: f32) {
        if let Stretch::Back(from, speed, t) = *self {
            let t = t + seconds.clamp(0.0, 0.1);
            let next = Stretch::Back(from, speed, t);
            // Momentum starts from nothing.
            *self = if t > 0.15 && next.now(1.0).abs() < 0.5 { Stretch::None } else { next };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_straight_movement_stays_straight() {
        let mut l = Lock::default();
        assert_eq!(l.hold((0.5, 2.0)), (0.0, 2.0));
        assert_eq!(l.hold((0.5, 5.0)), (0.0, 5.0));
        assert_eq!(l.way, Way::Down);
        assert_eq!(l.hold((9.0, 5.0)), (0.0, 5.0));
        let mut l = Lock::default();
        l.hold((10.0, 1.0));
        assert_eq!(l.hold((10.0, 8.0)), (10.0, 0.0));
        let mut l = Lock::default();
        assert_eq!(l.hold((10.0, 8.0)), (10.0, 8.0));
    }

    #[test]
    fn a_page_follows_less_and_less() {
        let at = |p| follows(p, 800.0);
        assert!(at(10.0) > 5.0 && at(10.0) < 6.0);
        assert!(at(200.0) - at(100.0) > at(1100.0) - at(1000.0));
        assert!(at(1e9) <= 800.0 && at(-50.0) == -at(50.0) && at(f32::NAN) == 0.0);
        assert!((pulled(at(300.0), 800.0) - 300.0).abs() < 1.0);
    }

    #[test]
    fn it_comes_back() {
        let mut s = Stretch::None;
        assert_eq!(s.ease(5.0), 5.0);
        s.pull(-100.0);
        assert_eq!(s.ease(-20.0), 0.0);
        assert_eq!(s.ease(150.0), 30.0);
        assert_eq!(s, Stretch::None);
        for start in [true, false] {
            if start {
                s.pull(120.0);
                s.release(800.0);
            } else {
                s.hit(2000.0);
            }
            let mut most: f32 = 0.0;
            for _ in 0..120 {
                s.tick(1.0 / 60.0);
                most = most.max(s.now(800.0));
            }
            assert!(most > 20.0 && most < 200.0, "{most}");
            assert_eq!(s, Stretch::None);
        }
    }
}
