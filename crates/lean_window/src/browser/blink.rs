//! The caret in the page blinks while the keyboard rests. It begins again wherever it goes,
//! and stays after a while: nobody is there, and the window can sleep.

use std::time::{Duration, Instant};

use lean_shell::session::Overlay;

/// It is seen for so long, and then as long not.
const HALF: Duration = Duration::from_millis(530);
/// So many of these, and it stays.
const MOST: u128 = 20;

#[derive(Default)]
pub(super) struct Blink {
    /// Where it was drawn last, and since when it is there.
    at: Option<([f32; 4], Instant)>,
    /// When it comes or goes.
    next: Option<Instant>,
}

impl Blink {
    /// Whether the caret is drawn now.
    pub(super) fn shows(&mut self, o: &Overlay, now: Instant) -> bool {
        let Some(place) = o.caret.map(|r| [r.x, r.y, r.width, r.height]) else {
            *self = Blink::default();
            return false;
        };
        let since = match self.at {
            Some((old, since)) if old == place => since,
            _ => now,
        };
        self.at = Some((place, since));
        let halves = now.saturating_duration_since(since).as_millis() / HALF.as_millis();
        if halves >= MOST {
            self.next = None;
            return true;
        }
        // Less than `MOST` of them.
        self.next = Some(since + HALF * (halves as u32 + 1));
        halves % 2 == 0
    }

    pub(super) fn wake_at(&self) -> Option<Instant> {
        self.next
    }

    /// Whether it is to be drawn again.
    pub(super) fn is_due(&mut self, now: Instant) -> bool {
        self.next.take_if(|t| now >= *t).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_paint::Rect;

    #[test]
    fn it_comes_and_goes_and_stays() {
        let (mut b, start) = (Blink::default(), Instant::now());
        let at = |x: f32| Overlay { caret: Some(Rect::new(x, 0.0, 1.0, 9.0)), ..Overlay::default() };
        assert!(b.shows(&at(1.0), start) && !b.is_due(start));
        assert!(b.is_due(start + HALF) && !b.shows(&at(1.0), start + HALF));
        // Elsewhere it is seen at once.
        assert!(b.shows(&at(2.0), start + HALF));
        assert!(b.shows(&at(2.0), start + HALF * 40) && b.wake_at().is_none());
        assert!(!b.shows(&Overlay::default(), start + HALF * 41) && b.wake_at().is_none());
    }
}
