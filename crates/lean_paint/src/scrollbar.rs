//! Scrollbars that lie over what they scroll.

use crate::display_list::DisplayList;
use crate::geometry::{Color, CornerRadii, Rect};

/// Distance from the edges of the area.
const GAP: f32 = 2.0;
const THIN: f32 = 6.0;
const WIDE: f32 = 10.0;
/// Shortest thumb, so that it can be seen and caught.
const SHORT: f32 = 28.0;
/// How long a bar stays after the last movement, and how long it fades.
const STAY_MS: f32 = 800.0;
const FADE_MS: f32 = 300.0;

/// A scrollbar at the right or bottom edge of a scrolled area. It takes no
/// room. [`DisplayList::scrollbar`] draws it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Scrollbar {
    /// What is seen of the content, without borders.
    pub area: Rect,
    /// At the right edge, or else at the bottom one.
    pub vertical: bool,
    /// Size of the content along the bar.
    pub content: f32,
    /// How far it is scrolled. Outside of the content the thumb stays at the
    /// end.
    pub offset: f32,
    /// There is another bar at the other edge; the corner stays free.
    pub both: bool,
    /// The pointer is on it: a wider bar, and its track shows.
    pub wide: bool,
    /// CSS requests a narrower bar.
    pub thin: bool,
    /// Vertical width and horizontal height. Zero uses the default.
    pub sizes: [u8; 2],
    /// The content is dark, so the bar is bright.
    pub dark: bool,
    /// 1 is opaque. [`opacity_after`](Self::opacity_after) has the fading.
    pub opacity: f32,
}

impl Scrollbar {
    /// A thin bar for bright content that is there in full.
    pub fn new(area: Rect, vertical: bool, content: f32, offset: f32) -> Self {
        Self {
            area,
            vertical,
            content,
            offset,
            both: false,
            wide: false,
            thin: false,
            sizes: [0; 2],
            dark: false,
            opacity: 1.0,
        }
    }

    /// The opacity some time after the last movement: 1 at first, 0 at the end.
    pub fn opacity_after(ms: f32) -> f32 {
        (1.0 - (ms - STAY_MS) / FADE_MS).clamp(0.0, 1.0)
    }

    fn thickness(&self) -> f32 {
        let custom = self.sizes[usize::from(!self.vertical)];
        if custom > 0 {
            let room = if self.vertical {
                self.area.width
            } else {
                self.area.height
            };
            return f32::from(custom).min((room - GAP).max(0.0));
        }
        let normal = if self.wide { WIDE } else { THIN };
        if self.thin {
            normal / 2.0
        } else {
            normal
        }
    }

    /// Start and length of the room for the thumb.
    fn room(&self) -> (f32, f32) {
        let (start, size) = match self.vertical {
            true => (self.area.y, self.area.height),
            false => (self.area.x, self.area.width),
        };
        let other = self.sizes[usize::from(self.vertical)];
        let corner = if self.both {
            GAP + if other == 0 { WIDE } else { f32::from(other) }
        } else {
            0.0
        };
        (start + GAP, (size - 2.0 * GAP - corner).max(0.0))
    }

    fn seen(&self) -> f32 {
        match self.vertical {
            true => self.area.height,
            false => self.area.width,
        }
    }

    /// Length of the thumb and how far it can move. `None` if all of the
    /// content is seen, or there is no room.
    fn length(&self) -> Option<(f32, f32)> {
        let (_, room) = self.room();
        let seen = self.seen();
        if !(self.content > seen && seen > 0.0 && room > 0.0) {
            return None;
        }
        let length = (room * seen / self.content).max(SHORT).min(room);
        Some((length, room - length))
    }

    fn across(&self, start: f32, length: f32, thickness: f32) -> Rect {
        let a = &self.area;
        match self.vertical {
            true => Rect::new(a.x + a.width - GAP - thickness, start, thickness, length),
            false => Rect::new(start, a.y + a.height - GAP - thickness, length, thickness),
        }
    }

    /// Where the thumb is. `None` if there is nothing to scroll.
    pub fn thumb(&self) -> Option<Rect> {
        let (length, way) = self.length()?;
        let part = self.offset / (self.content - self.seen());
        // NaN becomes 0.
        let at = way * part.max(0.0).min(1.0);
        Some(self.across(self.room().0 + at, length, self.thickness()))
    }

    /// All that the bar can cover, wide or not: the area to paint again when
    /// it changes, and the one where the pointer makes it wide.
    pub fn track(&self) -> Rect {
        let (start, room) = self.room();
        self.across(
            start,
            room,
            Self {
                wide: true,
                ..*self
            }
            .thickness(),
        )
    }

    /// The offset that puts the start of the thumb at `at`, while it is
    /// dragged.
    pub fn offset_at(&self, at: f32) -> f32 {
        match self.length() {
            Some((_, way)) if way > 0.0 => {
                let part = ((at - self.room().0) / way).max(0.0).min(1.0);
                part * (self.content - self.seen())
            }
            _ => 0.0,
        }
    }
}

impl DisplayList {
    /// Draws a scrollbar: a thumb with round ends, and its track if it is
    /// wide. Nothing if there is nothing to scroll.
    pub fn scrollbar(&mut self, bar: &Scrollbar) {
        let Some(thumb) = bar.thumb() else { return };
        let ink = match bar.dark {
            true => Color::rgb(0xd0, 0xd0, 0xd0),
            false => Color::rgb(0x30, 0x30, 0x30),
        };
        let shade = |a: f32| Color {
            a: (a * bar.opacity.max(0.0).min(1.0)).round() as u8,
            ..ink
        };
        let round = CornerRadii::uniform(bar.thickness() / 2.0);
        let (track, thumb_ink) = (shade(28.0), shade(if bar.wide { 150.0 } else { 112.0 }));
        if bar.wide && track.a > 0 {
            self.fill_rounded_rect(bar.track(), round, track);
        }
        if thumb_ink.a > 0 {
            self.fill_rounded_rect(thumb, round, thumb_ink);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_thumb_shows_place_and_size() {
        let area = Rect::new(10.0, 20.0, 300.0, 204.0);
        let bar = |content, offset| Scrollbar::new(area, true, content, offset);
        assert_eq!(bar(204.0, 0.0).thumb(), None);
        assert_eq!(bar(408.0, 0.0).thumb(), Some(Rect::new(302.0, 22.0, 6.0, 100.0)));
        assert_eq!(bar(408.0, 204.0).thumb(), Some(Rect::new(302.0, 122.0, 6.0, 100.0)));
        // Never too short, and never outside.
        let end = bar(1e6, 2e6).thumb().unwrap();
        assert_eq!((end.height, end.bottom()), (28.0, 222.0));
        assert_eq!(bar(408.0, f32::NAN).thumb(), bar(408.0, 0.0).thumb());
        assert_eq!(bar(408.0, 0.0).offset_at(72.0), 102.0);
        let normal = bar(408.0, 0.0);
        let custom = Scrollbar {
            sizes: [12, 8],
            both: true,
            ..normal
        };
        assert_eq!(custom.track().width, 12.0);
        assert_eq!(custom.track().height, 190.0);
        assert_eq!(custom.thumb().unwrap().width, 12.0);
        let thin = Scrollbar {
            thin: true,
            ..normal
        };
        assert_eq!(thin.thumb().unwrap().width, 3.0);
        assert_eq!(thin.track().width, normal.track().width / 2.0);
        assert_eq!(thin.offset_at(72.0), normal.offset_at(72.0));
        let flat = Scrollbar {
            both: true,
            ..Scrollbar::new(area, false, 600.0, 300.0)
        };
        assert_eq!(flat.thumb().unwrap().right(), 310.0 - 14.0);
        assert!(flat.track().bottom() == 222.0);
    }

    #[test]
    fn it_fades() {
        let at = Scrollbar::opacity_after;
        assert_eq!((at(0.0), at(800.0), at(950.0), at(5000.0)), (1.0, 1.0, 0.5, 0.0));
        let mut bar = Scrollbar::new(Rect::new(0.0, 0.0, 50.0, 50.0), true, 500.0, 0.0);
        let mut list = DisplayList::new();
        bar.opacity = 0.0;
        list.scrollbar(&bar);
        assert!(list.is_empty());
        (bar.opacity, bar.wide) = (0.5, true);
        list.scrollbar(&bar);
        assert_eq!(list.commands().len(), 2);
    }
}
