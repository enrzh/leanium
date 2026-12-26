//! The controls of `<video controls>` and `<audio controls>`: a bar over the
//! lower end of the element with play, the time line and the volume. The window
//! draws it over the page, as it does scrollbars, so nothing is laid out or
//! painted again while the time goes on; the session finds out what a click
//! on it is for.

use lean_dom::{atoms as a, Document, NodeId};
use lean_paint::Rect;

/// Height of the bar, and the widths of what is on it, in CSS pixels.
const BAR: f32 = 36.0;
const BUTTON: f32 = 36.0;
const GAP: f32 = 8.0;
const VOLUME: f32 = 56.0;

// Premultiplied ARGB.
const BACK: u32 = 0xcc00_0000;
const INK: u32 = 0xffff_ffff;
const FAINT: u32 = 0x5050_5050;

/// What a player is doing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct State {
    pub playing: bool,
    pub at: f64,
    /// 0 while unknown.
    pub duration: f64,
    /// 0 while muted.
    pub volume: f64,
}

impl Default for State {
    fn default() -> State {
        State {
            playing: false,
            at: 0.0,
            duration: 0.0,
            volume: 1.0,
        }
    }
}

/// Whether the element is one that plays and has controls.
pub(crate) fn is_shown(doc: &Document, node: NodeId) -> bool {
    matches!(doc.tag(node), Some(a::VIDEO | a::AUDIO))
        && doc.attr_by_name(node, "controls").is_some()
}

/// Whether the element is to load without any script asking for it.
pub(crate) fn is_wanted(doc: &Document, node: NodeId) -> bool {
    matches!(doc.tag(node), Some(a::VIDEO | a::AUDIO))
        && (doc.attr_by_name(node, "controls").is_some()
            || doc.attr_by_name(node, "autoplay").is_some())
}

/// Whether such an element has nothing to do before the user or a script wants
/// something of it: `preload=none`, and no sound that is off, which the bar
/// would have to show.
pub(crate) fn can_wait(doc: &Document, node: NodeId) -> bool {
    doc.attr_by_name(node, "preload").is_some_and(|v| v.eq_ignore_ascii_case("none"))
        && doc.attr_by_name(node, "autoplay").is_none()
        && doc.attr_by_name(node, "muted").is_none()
}

/// What a point of the element is for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Part {
    /// The picture above the bar.
    Picture,
    PlayPause,
    /// The share of the duration.
    Seek(f64),
    Mute,
    Volume(f64),
    /// The bar between them.
    Bar,
}

/// The controls of one element.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayerControls {
    /// The box of the element.
    pub rect: Rect,
    /// It does not scroll with the page.
    pub fixed: bool,
    pub(crate) state: State,
}

struct Places {
    bar: Rect,
    play: Rect,
    line: Rect,
    speaker: Rect,
    /// Not where there is no room.
    volume: Option<Rect>,
}

/// The same as plain numbers, for the way between two processes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Playing {
    /// It plays.
    pub playing: bool,
    /// Where it is, in seconds.
    pub at: f64,
    /// How long it is; 0 while unknown.
    pub duration: f64,
    /// 0 while muted.
    pub volume: f64,
}

impl PlayerControls {
    /// The controls of an element of which only this is known. They can be
    /// drawn.
    pub fn of(rect: Rect, fixed: bool, now: Playing) -> PlayerControls {
        let Playing { playing, at, duration, volume } = now;
        PlayerControls { rect, fixed, state: State { playing, at, duration, volume } }
    }

    /// What the player does.
    pub fn now(&self) -> Playing {
        let State { playing, at, duration, volume } = self.state;
        Playing { playing, at, duration, volume }
    }

    /// The same elsewhere.
    pub fn moved(mut self, dx: f32, dy: f32) -> PlayerControls {
        (self.rect.x, self.rect.y) = (self.rect.x + dx, self.rect.y + dy);
        self
    }

    /// Whether all of the bar is in `area`. Nothing cuts it where a frame ends, so it is
    /// not drawn there else.
    pub fn is_within(&self, area: &Rect) -> bool {
        let bar = self.places().bar;
        bar.x >= area.x && bar.y >= area.y && bar.right() <= area.right() && bar.bottom() <= area.bottom()
    }

    fn places(&self) -> Places {
        let r = self.rect;
        let height = r.height.min(BAR);
        let bar = Rect::new(r.x, r.y + r.height - height, r.width, height);
        let play = Rect::new(bar.x, bar.y, BUTTON.min(bar.width), height);
        let volume = (bar.width >= 220.0)
            .then(|| Rect::new(bar.right() - VOLUME - GAP, bar.y, VOLUME, height));
        let right = volume.map_or(bar.right(), |v| v.x);
        let speaker = Rect::new(right - BUTTON, bar.y, BUTTON, height);
        let from = play.right() + GAP;
        let line = Rect::new(from, bar.y, (speaker.x - GAP - from).max(0.0), height);
        Places {
            bar,
            play,
            line,
            speaker,
            volume,
        }
    }

    pub(crate) fn part_at(&self, x: f32, y: f32) -> Option<Part> {
        let within = |r: Rect| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height;
        let p = self.places();
        let share = |r: Rect| f64::from(((x - r.x) / r.width.max(1.0)).clamp(0.0, 1.0));
        Some(if !within(p.bar) {
            within(self.rect).then_some(Part::Picture)?
        } else if within(p.play) {
            Part::PlayPause
        } else if within(p.speaker) {
            Part::Mute
        } else if p.volume.is_some_and(within) {
            Part::Volume(p.volume.map_or(0.0, share))
        } else if within(p.line) {
            Part::Seek(share(p.line))
        } else {
            Part::Bar
        })
    }

    /// The rectangles to fill, in CSS pixels, with premultiplied colours.
    pub fn draw(&self, mut fill: impl FnMut(Rect, u32)) {
        let p = self.places();
        if p.bar.width < BUTTON * 2.0 || p.bar.height < 16.0 {
            return;
        }
        fill(p.bar, BACK);
        let middle = p.bar.y + p.bar.height / 2.0;
        let x = p.play.x + 13.0;
        if self.state.playing {
            fill(Rect::new(x, middle - 7.0, 4.0, 14.0), INK);
            fill(Rect::new(x + 8.0, middle - 7.0, 4.0, 14.0), INK);
        } else {
            for row in 0..14u8 {
                let off = (f32::from(row) - 6.5).abs() / 7.0;
                let y = middle - 7.0 + f32::from(row);
                fill(Rect::new(x, y, 12.0 * (1.0 - off), 1.0), INK);
            }
        }
        let share = |v: f64| {
            if v.is_finite() {
                v.clamp(0.0, 1.0) as f32
            } else {
                0.0
            }
        };
        let done = share(self.state.at / self.state.duration.max(f64::MIN_POSITIVE));
        let mut slider = |r: Rect, part: f32| {
            fill(Rect::new(r.x, middle - 2.0, r.width, 4.0), FAINT);
            fill(Rect::new(r.x, middle - 2.0, r.width * part, 4.0), INK);
            let knob = r.x + (r.width - 4.0).max(0.0) * part;
            fill(Rect::new(knob, middle - 6.0, 4.0, 12.0), INK);
        };
        slider(p.line, done);
        if let Some(v) = p.volume {
            slider(v, share(self.state.volume));
        }
        let s = p.speaker.x + 10.0;
        fill(Rect::new(s, middle - 3.0, 4.0, 6.0), INK);
        for column in 0..6u8 {
            let half = 3.0 + f32::from(column);
            fill(
                Rect::new(s + 4.0 + f32::from(column), middle - half, 1.0, half * 2.0),
                INK,
            );
        }
        if self.state.volume > 0.0 {
            fill(Rect::new(s + 13.0, middle - 5.0, 2.0, 10.0), INK);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_can_wait() {
        for (attributes, wanted) in [
            ("controls preload=none", true),
            ("controls preload=NONE", true),
            ("controls", false),
            ("controls preload=metadata", false),
            ("controls preload=none autoplay", false),
            ("controls preload=none muted", false),
        ] {
            let doc = lean_dom::parse_html(format!("<video {attributes}></video>").as_bytes(), None);
            let film = doc.descendants(doc.root()).find(|&n| is_wanted(&doc, n)).unwrap();
            assert_eq!(can_wait(&doc, film), wanted, "{attributes}");
        }
    }

    #[test]
    fn the_parts_of_a_bar() {
        let c = PlayerControls {
            rect: Rect::new(0.0, 0.0, 300.0, 150.0),
            fixed: false,
            state: State::default(),
        };
        assert_eq!(c.part_at(10.0, 10.0), Some(Part::Picture));
        assert_eq!(c.part_at(10.0, 130.0), Some(Part::PlayPause));
        assert!(matches!(c.part_at(100.0, 130.0), Some(Part::Seek(s)) if s > 0.0 && s < 1.0));
        // The slider is from 236 to 292.
        assert_eq!(c.part_at(264.0, 130.0), Some(Part::Volume(0.5)));
        assert_eq!(c.part_at(236.0, 130.0), Some(Part::Volume(0.0)));
        assert_eq!(c.part_at(400.0, 130.0), None);
        let mut filled = 0;
        c.draw(|r, _| {
            assert!(r.x >= 0.0 && r.right() <= 300.0 && r.y >= 114.0);
            filled += 1;
        });
        assert!(filled > 10);
    }
}
