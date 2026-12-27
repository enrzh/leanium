//! Two fingers on the trackpad that spread or close: the page is magnified about them, see
//! [`Look`]. A page may want that for itself, as maps and editors do. It gets a movement of
//! the wheel with Ctrl for it, and what it makes of the first one decides who has the
//! fingers until they are gone.

use std::time::{Duration, Instant};

use lean_paint::{Point, Rect};
use lean_shell::session::Command;

use super::lens::Lens;
use super::{Browser, Shown, HOVER_DELAY, WHEEL_PATIENCE};
use crate::input::Mods;
use crate::look::Look;
use crate::page::PageId;
use crate::scroll::Phase;
use crate::ui;

/// So long the fingers are still before the page is painted sharp.
const STILL: Duration = Duration::from_millis(200);
/// How long a double tap takes.
const GLIDE: Duration = Duration::from_millis(250);
/// How far the wheel would turn for a page seen 2.7 times as large.
const TURN: f32 = 100.0;
/// How long a page may think about what is under a double tap.
const TAP_PATIENCE: Duration = Duration::from_millis(400);
/// When the page is asked again whether it is done with the last look.
const AGAIN: Duration = Duration::from_millis(30);

/// Who has the fingers.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Whose {
    #[default]
    Nobody,
    /// They have just come.
    New,
    /// The page looks at it, as the command with this number, until then.
    Asked(u64, Instant),
    Ours,
    Pages,
}

/// What the fingers do, and what the page in front knows of it.
#[derive(Default)]
pub(super) struct State {
    whose: Whose,
    /// The page they are on.
    page: PageId,
    /// Where they are, as seen on screen.
    at: (f32, f32),
    /// How much larger they have made it while the page was asked.
    waits: f32,
    /// They are gone already.
    over: bool,
    /// When the page is painted sharp.
    rests_at: Option<Instant>,
    /// A double tap: how it looked before, how after, and since when.
    glide: Option<(Look, Look, Instant)>,
    /// A double tap that the page was asked about.
    tapped: Option<(PageId, (f32, f32), Instant)>,
    /// What the page was told last, and the number of that.
    told: (PageId, Look, u64),
    /// It has more to hear.
    late: Option<Instant>,
}

impl Browser {
    /// How the page in front is seen.
    pub fn look(&self) -> Look {
        self.shown().and_then(|s| s.lens.as_ref()).map_or_else(Look::default, |l| l.look)
    }

    /// The pointer on the page as it is seen, in CSS px of the page.
    fn screen_point(&self) -> (f32, f32) {
        let enlarged = self.enlarged();
        (self.pointer.0 / enlarged, (self.pointer.1 - self.top()) / enlarged)
    }

    /// The pointer relative to the window of the page.
    pub(super) fn page_point(&self) -> Point {
        let (x, y) = self.look().to_page(self.screen_point());
        Point::new(x, y)
    }

    /// Where something of the page is in the window (CSS px of that).
    pub(super) fn on_screen(&self, r: Rect, fixed: bool) -> Rect {
        let (dx, dy) = self.shown().filter(|_| !fixed).map_or((0.0, 0.0), |s| s.scroll.offset());
        let r = self.look().to_screen(Rect::new(r.x - dx, r.y - dy, r.width, r.height));
        let by = self.enlarged();
        Rect::new(r.x * by, r.y * by + self.top(), r.width * by, r.height * by)
    }

    fn can_pinch(&self) -> bool {
        let page = self.shown().is_some_and(|s| s.live.popup.is_none());
        page && self.in_page() && self.asked().is_none() && !self.has_menu()
    }

    /// Two fingers have spread by a part of their distance; less than 0 if they close.
    pub fn pinch(&mut self, by: f32, phase: Phase, now: Instant) {
        if let Some(b) = self.pane_over() {
            return b.pinch(by, phase, now);
        }
        self.input_at.get_or_insert(now);
        if phase == Phase::Began {
            self.pinch.whose = Whose::Nobody;
            let Some(page) = self.shown().filter(|_| self.can_pinch()).map(|s| s.page.id) else { return };
            let at = self.screen_point();
            self.stop_glide(now);
            let p = &mut self.pinch;
            (p.whose, p.page, p.at, p.waits, p.over) = (Whose::New, page, at, 1.0, false);
        }
        if self.shown().is_none_or(|s| s.page.id != self.pinch.page) {
            self.pinch.whose = Whose::Nobody;
        }
        let by = if by.is_finite() { (1.0 + by).clamp(0.5, 2.0) } else { 1.0 };
        if by != 1.0 {
            match self.pinch.whose {
                Whose::Nobody => {}
                Whose::New => self.decide(by, now),
                Whose::Asked(..) => self.pinch.waits *= by,
                Whose::Ours => self.magnify(by, now),
                Whose::Pages => {
                    self.turn(by);
                }
            }
        }
        if phase == Phase::Ended {
            self.pinch.over = true;
            match self.pinch.whose {
                Whose::Asked(..) => {}
                Whose::Ours => self.rest(now),
                _ => self.pinch.whose = Whose::Nobody,
            }
        }
    }

    /// Whether the page gets to see it first.
    fn decide(&mut self, by: f32, now: Instant) {
        let Some(listens) = self.shown().map(|s| s.live.listens) else { return };
        if listens.no_pinch {
            self.pinch.whose = Whose::Pages;
            self.turn(by);
        } else if listens.blocking_wheel {
            self.pinch.waits = by;
            self.pinch.whose = self.turn(by).map_or(Whose::Ours, |number| Whose::Asked(number, now + WHEEL_PATIENCE));
        } else {
            self.pinch.whose = Whose::Ours;
            self.magnify(by, now);
        }
    }

    /// Tells the page of it, as of a wheel.
    fn turn(&mut self, by: f32) -> Option<u64> {
        let point = self.page_point();
        let s = self.shown().filter(|s| s.live.listens.wheel)?;
        let mods = Mods { ctrl: true, ..Mods::default() };
        let delta = (0.0, -TURN * by.ln());
        Some(s.page.send(Command::Wheel { point: (point.x, point.y), delta, mods, notched: false }))
    }

    /// The page leaves the command with this number to the browser. Returns whether that was
    /// about two fingers.
    pub(super) fn pinch_left(&mut self, number: u64, now: Instant) -> bool {
        let is_it = matches!(self.pinch.whose, Whose::Asked(n, _) if n == number);
        if is_it {
            self.take_pinch(now);
        }
        is_it
    }

    fn take_pinch(&mut self, now: Instant) {
        self.pinch.whose = Whose::Ours;
        self.magnify(self.pinch.waits, now);
        if self.pinch.over {
            self.rest(now);
        }
    }

    /// The page in front is done with commands up to `done`, and has said what it leaves.
    pub(super) fn settle_pinch(&mut self, done: Option<(PageId, u64)>, now: Instant) {
        let Whose::Asked(number, until) = self.pinch.whose else { return };
        if done.is_some_and(|d| d.0 == self.pinch.page && d.1 >= number) {
            // It has used the first one itself; the others are for it as well.
            self.pinch.whose = if self.pinch.over { Whose::Nobody } else { Whose::Pages };
        } else if now >= until {
            self.take_pinch(now);
        }
    }

    fn magnify(&mut self, by: f32, now: Instant) {
        let at = self.pinch.at;
        let look = self.look();
        let Some(size) = self.shown().map(|s| (s.info.viewport.width, s.info.viewport.height)) else { return };
        let mut to = look;
        to.zoom_to(look.scale * by, at, size);
        self.pinch.rests_at = Some(now + STILL);
        self.show_look(to);
    }

    /// Shows the page like this, for the moment.
    fn show_look(&mut self, to: Look) {
        let Some(s) = self.shown_mut() else { return };
        if s.lens.is_none() && to.is_plain() {
            return;
        }
        let lens = s.lens.get_or_insert_default();
        (lens.look, lens.rests) = (to, false);
        self.dirty = true;
    }

    /// The fingers are gone or do not move: what is seen is painted sharp.
    fn rest(&mut self, now: Instant) {
        if self.pinch.over {
            self.pinch.whose = Whose::Nobody;
        }
        self.pinch.rests_at = None;
        let Some(s) = self.shown_mut() else { return };
        let size = (s.info.viewport.width, s.info.viewport.height);
        let Some(lens) = &mut s.lens else { return };
        lens.look.rest(size);
        lens.sharpen();
        if lens.look.is_plain() {
            s.lens = None;
            s.page.want_sharp(s.info.layout, Vec::new());
        }
        self.dirty = true;
        self.hover_at = Some(now + HOVER_DELAY);
        self.refresh_tiles();
    }

    /// The window of the page has another size.
    pub(super) fn fit_look(s: &mut Shown) {
        let size = (s.info.viewport.width, s.info.viewport.height);
        if let Some(lens) = &mut s.lens {
            lens.look.fit(size);
        }
    }

    /// Moves what is seen of the page before that scrolls. Returns how far it still has to.
    pub(super) fn pan(&mut self, by: (f32, f32), now: Instant) -> (f32, f32) {
        let Some(s) = self.shown_mut() else { return by };
        let size = (s.info.viewport.width, s.info.viewport.height);
        let Some(lens) = &mut s.lens else { return by };
        let old = lens.look;
        let left = lens.look.pan(by, size);
        if lens.look != old {
            self.stop_glide(now);
            self.dirty = true;
            self.hover_at = Some(now + HOVER_DELAY);
            self.refresh_tiles();
        }
        left
    }

    /// Two fingers have tapped twice: the block under them gets as wide as the window, or
    /// the page is as large as before.
    pub fn smart_zoom(&mut self, now: Instant) {
        if let Some(b) = self.pane_over() {
            return b.smart_zoom(now);
        }
        if !self.can_pinch() {
            return;
        }
        let (at, look) = (self.screen_point(), self.look());
        if !look.is_plain() {
            return self.glide_to(Look::default(), now);
        }
        let point = self.page_point();
        if let Some(s) = self.shown() {
            s.page.send(Command::Block((point.x, point.y)));
            self.pinch.tapped = Some((s.page.id, at, now + TAP_PATIENCE));
        }
    }

    /// The page says where the block is, in its window.
    pub(super) fn on_block(&mut self, page: PageId, block: Option<Rect>, now: Instant) {
        let Some((_, at, _)) = self.pinch.tapped.take().filter(|t| t.0 == page && now < t.2) else { return };
        let Some(size) = self.shown().map(|s| (s.info.viewport.width, s.info.viewport.height)) else { return };
        let look = self.look();
        let to = block.and_then(|b| look.onto(b, at, size)).unwrap_or_else(|| {
            // It is as wide as the window already.
            let mut to = look;
            to.zoom_to(1.5, at, size);
            to
        });
        self.glide_to(to, now);
    }

    fn glide_to(&mut self, to: Look, now: Instant) {
        let from = self.look();
        self.pinch.over = true;
        self.pinch.glide = (from != to).then_some((from, to, now));
        self.dirty = true;
    }

    fn stop_glide(&mut self, now: Instant) {
        if self.pinch.glide.take().is_some() {
            self.pinch.rests_at = Some(now + STILL);
        }
    }

    /// Whether what is seen changes by itself.
    pub(super) fn glides(&self) -> bool {
        self.pinch.glide.is_some() && self.shown().is_some()
    }

    /// Moves it on. Returns whether anything has changed.
    pub(super) fn tick_glide(&mut self, now: Instant) -> bool {
        let Some((from, to, since)) = self.pinch.glide else { return false };
        let part = now.saturating_duration_since(since).as_secs_f32() / GLIDE.as_secs_f32();
        if part >= 1.0 {
            self.pinch.glide = None;
            self.show_look(to);
            self.rest(now);
        } else {
            // Slower towards the end.
            self.show_look(from.towards(&to, 1.0 - (1.0 - part).powi(3)));
        }
        true
    }

    /// Paints it sharp when it is time, and tells the page what is seen of it, one after the
    /// other.
    pub(super) fn tend_pinch(&mut self, now: Instant) {
        if self.pinch.rests_at.is_some_and(|t| now >= t) {
            self.rest(now);
        }
        self.pinch.late = None;
        let look = self.look();
        let Some(s) = self.shown() else { return };
        let (page, old, number) = self.pinch.told;
        let old = if page == s.page.id { old } else { Look::default() };
        if old == look {
            return;
        }
        if page == s.page.id && s.page.done() < number {
            self.pinch.late = Some(now + AGAIN);
            return;
        }
        let number = s.page.send(Command::Look { scale: look.scale, left: look.left, top: look.top });
        self.pinch.told = (s.page.id, look, number);
    }

    /// The page in front is another one or is not in front any more.
    pub(super) fn end_pinch(&mut self) {
        let told = self.pinch.told;
        self.pinch = State { told, ..State::default() };
        // The parts went with the other tiles, but the way it is seen stays.
        if let Some(lens) = self.shown_mut().and_then(|s| s.lens.as_mut()) {
            let look = lens.look;
            **lens = Lens::default();
            lens.look = look;
            lens.sharpen();
        }
    }

    pub(super) fn pinch_wakes(&self) -> Option<Instant> {
        let asked = match self.pinch.whose {
            Whose::Asked(_, until) => Some(until),
            _ => None,
        };
        [self.pinch.rests_at, asked, self.pinch.late].into_iter().flatten().min()
    }
}
