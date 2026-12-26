//! Where the window was, so that it is there again the next time.

use lean_net::Profile;

const HEAD: &str = "leanium-window 1";
const FILE: &str = "window";
/// So much of the bar at the top has to be on a screen, to take hold of it.
const HOLD: f64 = 100.0;
/// Smaller windows do not come back, in points.
const LEAST: (f64, f64) = (300.0, 200.0);
const MOST: f64 = 16_384.0;

/// A place on the screens and the size of what is in the window, in points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    /// The left end of the window.
    pub x: f64,
    /// Its top.
    pub y: f64,
    /// The width of its contents.
    pub width: f64,
    /// And their height.
    pub height: f64,
}

impl From<[f64; 4]> for Placement {
    fn from([x, y, width, height]: [f64; 4]) -> Placement {
        Placement { x, y, width, height }
    }
}

impl From<Placement> for [f64; 4] {
    fn from(p: Placement) -> [f64; 4] {
        [p.x, p.y, p.width, p.height]
    }
}

impl Placement {
    /// The one that was kept last.
    pub fn read(profile: &Profile) -> Option<Placement> {
        Placement::parse(&profile.read_own(FILE, 1000)?)
    }

    /// Keeps it in the profile, if that keeps anything.
    pub fn keep(&self, profile: &Profile) {
        let _ = profile.write_own(FILE, &self.to_bytes());
    }

    fn to_bytes(self) -> Vec<u8> {
        format!("{HEAD}\n{} {} {} {}\n", self.x, self.y, self.width, self.height).into_bytes()
    }

    fn parse(bytes: &[u8]) -> Option<Placement> {
        let rest = std::str::from_utf8(bytes).ok()?.strip_prefix(HEAD)?;
        let all: Vec<f64> = rest.split_whitespace().map(|n| n.parse().ok().filter(|n: &f64| n.is_finite())).collect::<Option<_>>()?;
        let &[x, y, width, height] = &all[..] else { return None };
        Some(Placement { x, y, width, height }).filter(Placement::is_good)
    }

    /// Whether it is of a size that comes back.
    pub fn is_good(&self) -> bool {
        (LEAST.0..=MOST).contains(&self.width) && (LEAST.1..=MOST).contains(&self.height)
    }

    /// Whether the user can take hold of the window there: a screen may be gone since. Those are
    /// `[x, y, width, height]`.
    pub fn is_on(&self, screens: &[[f64; 4]]) -> bool {
        screens.iter().any(|&[x, y, width, height]| {
            let seen = (self.x + self.width).min(x + width) - self.x.max(x);
            seen >= HOLD && self.y >= y && self.y + HOLD <= y + height
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_comes_back_if_it_can_be_seen() {
        let p = Placement { x: -1500.0, y: 40.5, width: 1200.0, height: 800.0 };
        assert_eq!(Placement::parse(&p.to_bytes()), Some(p));
        let (own, left) = ([0.0, 0.0, 1440.0, 900.0], [-1920.0, 0.0, 1920.0, 1080.0]);
        assert!(p.is_on(&[own, left]));
        assert!(!p.is_on(&[own]), "the screen on the left is gone");
        assert!(!Placement { x: 10.0, y: -30.0, ..p }.is_on(&[own]) && !Placement { x: 10.0, y: 850.0, ..p }.is_on(&[own]));
        assert!(!p.is_on(&[]));
        for bad in ["", "leanium-window 1\n1 2 3", "leanium-window 1\n1 2 NaN 400", "leanium-window 1\n1 2 5 400", "x\n1 2 900 400"] {
            assert_eq!(Placement::parse(bad.as_bytes()), None, "{bad}");
        }
    }
}
