//! What two fingers on the trackpad do beyond scrolling: they stay on the way they began,
//! pull the page a bit beyond its end, and go back and forward where it cannot scroll to
//! the side. The other page is seen beside this one as it was when it was left.
//!
//! Only what is drawn moves for that. The page hears nothing of it and is not waited for.

use std::time::{Duration, Instant};

use lean_mem::PageVec;

use lean_shell::session::{Command, Mods, MouseKind};

use super::{lens, view_of, Browser, Seen, Tab};
use crate::colors;
use crate::lifecycle::Picture;
use crate::pull::{Lock, Stretch, Way};
use crate::scroll::Phase;
use crate::tiles::{Frame, Image, PxRect};

/// Momentum follows this soon after the fingers are gone, or not at all.
const FOLLOWS: Duration = Duration::from_millis(60);
/// How long the page takes to its place after a swipe.
const SLIDE: Duration = Duration::from_millis(220);
/// A swipe counts from this part of the width on,
const FAR: f32 = 0.4;
/// or if it is this fast (px per second) and has got so far (px).
const FAST: (f32, f32) = (500.0, 20.0);
/// How long the picture of a page stands for it while that loads.
const STANDS: Duration = Duration::from_secs(3);
/// The same if the document is the same and only changes.
const CHANGES: Duration = Duration::from_millis(250);
/// Pictures kept for each tab, and the bytes of all but the last.
const SIGHTS: usize = 4;
const SIGHTS_BYTES: usize = 4 << 20;
/// Documents that change their address at every turn are not pictured each time.
const SIGHT_AGAIN: Duration = Duration::from_secs(1);
/// The edge of the upper page.
const EDGE: u32 = 0x3000_0000;

/// Where the fingers are.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Fingers {
    /// Nowhere; what comes has no phases, as from a mouse.
    #[default]
    Away,
    Down,
    /// They have just let go.
    Gone(Instant),
    /// What comes is momentum.
    Momentum,
    /// What still comes is of a movement that is over.
    Over,
}

/// A window full of pixels.
struct Sheet {
    pixels: PageVec<u32>,
    size: (i32, i32),
    id: u64,
}

impl Sheet {
    fn of(p: &Picture, area: PxRect) -> Option<Sheet> {
        let area = PxRect::new(0, 0, area.w, area.h);
        if !p.can_draw(area) {
            return None;
        }
        let mut pixels = PageVec::<u32>::zeroed(area.w.max(0) as usize * area.h.max(0) as usize);
        let drawn = p.draw(&mut Frame::new(&mut pixels, area.w, area.h), area);
        let id = Image::of(&pixels, area.w as u32).id;
        drawn.then_some(Sheet { pixels, size: (area.w, area.h), id })
    }
}

/// Draws the page that is not there, or nothing.
fn draw_sheet(sheet: Option<&Sheet>, f: &mut Frame, area: PxRect, unknown: u32) {
    match sheet.filter(|s| s.size == (area.w, area.h)) {
        Some(s) => f.copy(area.x, area.y, Image { pixels: &s.pixels, width: area.w as u32, id: s.id }, area),
        None => f.fill(area, area, unknown),
    }
}

/// The user goes to another page.
struct Swipe {
    // Keep a gesture through the commit of this load only.
    pending: Option<crate::page::PageId>,
    cancel_load: bool,
    target: (u64, u32, String),
    /// -1 is back.
    way: isize,
    /// How far, up to 1.
    part: f32,
    /// The fingers are gone: from where, to where and since when.
    slides: Option<(f32, f32, Instant)>,
    sheet: Option<Sheet>,
}

/// What stands for the page that comes.
struct Cover {
    sheet: Option<Sheet>,
    until: Instant,
    /// It goes as soon as the page is there.
    loads: bool,
}

#[derive(Default)]
pub(super) struct State {
    fingers: Fingers,
    lock: Lock,
    /// To the side, and up and down.
    beyond: (Stretch, Stretch),
    /// px per second.
    speed: (f32, f32),
    last: Option<Instant>,
    /// The page has scrolled to the side since the fingers are there.
    went: bool,
    /// Momentum has reached an end.
    struck: bool,
    swipe: Option<Swipe>,
    cover: Option<Cover>,
    ticked: Option<Instant>,
    sight_at: Option<Instant>,
}

/// Pages of a tab as they were left: the document, its state and the picture.
#[derive(Default)]
pub(super) struct Sights(Vec<((u64, u32), Picture)>);

impl Sights {
    fn add(&mut self, of: (u64, u32), picture: Picture) {
        self.0.retain(|s| s.0 != of);
        // The others are compressed by now.
        let mut room = SIGHTS_BYTES;
        let mut kept = 0;
        for (_, p) in self.0.iter().rev().take(SIGHTS - 1) {
            let Some(left) = room.checked_sub(p.bytes()) else { break };
            (room, kept) = (left, kept + 1);
        }
        self.0.drain(..self.0.len() - kept);
        self.0.push((of, picture));
    }

    pub(super) fn bytes(&self) -> usize {
        self.0.iter().map(|s| s.1.bytes()).sum()
    }

    pub(super) fn clear(&mut self) {
        self.0 = Vec::new();
    }
}

impl State {
    // A gesture that moved the visual viewport stays a pan even after reaching the edge.
    pub(super) fn panned(&mut self, dx: f32) {
        self.went |= dx.abs() > 0.01;
    }
}

impl Browser {
    /// Trackpad movement in CSS px of the window, with what is known of the fingers;
    /// positive is further down the page.
    pub fn scroll_phase(&mut self, dx: f32, dy: f32, phase: Phase, now: Instant) {
        if let Some(b) = self.pane_over() {
            return b.scroll_phase(dx, dy, phase, now);
        }
        let (dx, dy) = (if dx.is_finite() { dx } else { 0.0 }, if dy.is_finite() { dy } else { 0.0 });
        let moves = (dx, dy) != (0.0, 0.0);
        let size = self.page_size();
        let p = &mut self.pulls;
        if phase == Phase::Began {
            let follows = matches!(p.fingers, Fingers::Gone(at) if now.saturating_duration_since(at) < FOLLOWS);
            p.last = None;
            if follows && moves {
                p.fingers = Fingers::Momentum;
                p.struck = p.beyond != (Stretch::None, Stretch::None);
            } else if p.swipe.is_some() {
                // It is on its way already.
                p.fingers = Fingers::Over;
            } else {
                (p.fingers, p.lock, p.speed, p.went) = (Fingers::Down, Lock::default(), (0.0, 0.0), false);
                p.beyond.0.grab(size.0);
                p.beyond.1.grab(size.1);
            }
        }
        // One without phases, as from a mouse, says nothing of its end.
        let idle = p.last.is_none_or(|t| now.saturating_duration_since(t) > Duration::from_millis(300));
        if phase == Phase::Moved && p.fingers == Fingers::Over && idle && p.swipe.is_none() {
            p.fingers = Fingers::Away;
        }
        if moves {
            let by = if p.fingers == Fingers::Away { (dx, dy) } else { p.lock.hold((dx, dy)) };
            let time = p.last.map_or(1.0 / 60.0, |t| now.saturating_duration_since(t).as_secs_f32().clamp(0.004, 0.1));
            let mix = |old: f32, d: f32| old * 0.4 + d / time * 0.6;
            p.speed = (mix(p.speed.0, by.0), mix(p.speed.1, by.1));
            p.last = Some(now);
            // A second deliberate swipe can overtake a slow history traversal.
            if p.fingers == Fingers::Down && p.lock.way == Way::Across && p.cover.as_ref().is_some_and(|c| c.loads) {
                p.cover = None;
                self.dirty = true;
            }
            match (&mut p.swipe, p.fingers) {
                (_, Fingers::Over) => {}
                (Some(s), Fingers::Down) => {
                    let part = by.0 * s.way as f32 / size.0.max(1.0);
                    s.part = (s.part + part).clamp(0.0, 1.0);
                    self.dirty = true;
                }
                // It slides.
                (Some(_), _) => {}
                (None, _) if by != (0.0, 0.0) => self.scroll_pixels(by.0, by.1, now),
                (None, _) => {}
            }
        }
        if phase == Phase::Ended {
            self.let_go(size, now);
        }
    }

    fn let_go(&mut self, size: (f32, f32), now: Instant) {
        let p = &mut self.pulls;
        p.fingers = match p.fingers {
            Fingers::Down if p.swipe.is_none() => Fingers::Gone(now),
            Fingers::Down => Fingers::Over,
            // Another one may follow what is over.
            Fingers::Over => Fingers::Over,
            _ => Fingers::Away,
        };
        p.beyond.0.release(size.0);
        p.beyond.1.release(size.1);
        // The fingers may have stopped before.
        let still = p.last.is_none_or(|t| now.saturating_duration_since(t) > Duration::from_millis(80));
        if let Some(s) = p.swipe.as_mut().filter(|s| s.slides.is_none()) {
            let speed = if still { 0.0 } else { p.speed.0 * s.way as f32 };
            let fast = speed > FAST.0 && s.part * size.0 > FAST.1;
            let to = if fast || s.part > FAR && speed > -FAST.0 { 1.0 } else { 0.0 };
            s.slides = Some((s.part, to, now));
        }
        self.dirty = true;
    }

    /// The size of the page as it is seen, in CSS px of the window.
    fn page_size(&self) -> (f32, f32) {
        let area = self.page_area();
        (area.w as f32 / self.scale, area.h as f32 / self.scale)
    }

    /// The page goes back to its end before it scrolls. Takes and returns CSS px of the page.
    pub(super) fn ease_pull(&mut self, by: (f32, f32)) -> (f32, f32) {
        if self.pulls.fingers != Fingers::Down {
            return by;
        }
        let k = self.enlarged() * self.look().scale;
        let p = &mut self.pulls;
        if p.beyond == (Stretch::None, Stretch::None) {
            return by;
        }
        self.dirty = true;
        (p.beyond.0.ease(by.0 * k) / k, p.beyond.1.ease(by.1 * k) / k)
    }

    /// The page has scrolled by `went` and could not scroll by `left`.
    pub(super) fn pull_on(&mut self, went: (f32, f32), left: (f32, f32), now: Instant) {
        let fingers = self.pulls.fingers;
        if !matches!(fingers, Fingers::Down | Fingers::Momentum) {
            return;
        }
        let k = self.enlarged() * self.look().scale;
        // Less is rounding.
        let left = [left.0, left.1].map(|d| if d.abs() < 0.01 { 0.0 } else { d * k });
        self.pulls.went |= went.0 != 0.0;
        if left == [0.0, 0.0] {
            return;
        }
        let Some((listens, across)) = self.shown().map(|s| (s.live.listens, s.scroll.limits().0 > 0.5)) else { return };
        let begins = fingers == Fingers::Down && self.pulls.lock.way == Way::Across && !self.pulls.went && !listens.no_swipe;
        if begins && left[0] != 0.0 && self.begin_swipe(if left[0] < 0.0 { -1 } else { 1 }, now) {
            return;
        }
        let p = &mut self.pulls;
        let across = across && !listens.no_swipe;
        if fingers == Fingers::Down {
            if across {
                p.beyond.0.pull(left[0]);
            }
            if !listens.no_bounce {
                p.beyond.1.pull(left[1]);
            }
        } else if !std::mem::replace(&mut p.struck, true) {
            if across && left[0] != 0.0 {
                p.beyond.0.hit(p.speed.0);
            }
            if !listens.no_bounce && left[1] != 0.0 {
                p.beyond.1.hit(p.speed.1);
            }
        }
        self.dirty = true;
    }

    fn begin_swipe(&mut self, way: isize, now: Instant) -> bool {
        if self.fullscreen().is_some() || self.pulls.cover.is_some() {
            return false;
        }
        let area = self.page_area();
        let Some(t) = self.tab() else { return false };
        // A new entry doesn't exist until it commits. Back returns to the still visible document.
        let pending = t.loading.as_ref().map(|l| l.kind);
        let cancel_load = way < 0 && pending == Some(super::Kind::New) && t.history.current().is_some_and(|e| e.url != t.url());
        let from = match pending {
            Some(super::Kind::Traverse(i)) => i,
            _ => t.history.position(),
        };
        let to = if cancel_load { Some(from) } else { t.history.offset(from, way) }.and_then(|i| t.history.get(i));
        let Some(to) = to else { return false };
        let of = (to.document, to.state);
        let target = (to.document, to.state, to.url.clone());
        let sheet = t.sights.0.iter().find(|s| s.0 == of).and_then(|s| Sheet::of(&s.1, area));
        let pending = t.loading.as_ref().map(|l| l.page.id);
        self.pulls.beyond = (Stretch::None, Stretch::None);
        self.pulls.swipe = Some(Swipe {
            pending,
            cancel_load,
            target,
            way,
            part: 0.0,
            slides: None,
            sheet,
        });
        self.pulls.last = Some(now);
        self.close_over_page();
        self.dirty = true;
        true
    }

    /// Whether what is seen moves by itself.
    pub(super) fn pulls_back(&self) -> bool {
        let p = &self.pulls;
        p.beyond.0.is_back() || p.beyond.1.is_back() || p.swipe.as_ref().is_some_and(|s| s.slides.is_some())
    }

    /// Moves it on. Returns whether anything has changed.
    pub(super) fn tick_pull(&mut self, now: Instant) -> bool {
        if !self.pulls_back() {
            self.pulls.ticked = None;
            return false;
        }
        let p = &mut self.pulls;
        let time = p.ticked.replace(now).map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f32());
        p.beyond.0.tick(time);
        p.beyond.1.tick(time);
        self.dirty = true;
        let Some(s) = &mut p.swipe else { return true };
        let Some((from, to, since)) = s.slides else { return true };
        let part = now.saturating_duration_since(since).as_secs_f32() / SLIDE.as_secs_f32();
        if part < 1.0 {
            s.part = to + (from - to) * (1.0 - part).powi(3);
        } else if let Some(s) = p.swipe.take().filter(|_| to > 0.0) {
            self.arrive(s, now);
        }
        true
    }

    /// The other page is where this one was: now it has to come.
    fn arrive(&mut self, s: Swipe, now: Instant) {
        if let Some(page) = s.pending {
            let Some(t) = self.tab() else { return };
            if let Some(load) = &t.loading {
                if load.page.id != page {
                    return;
                }
                if s.cancel_load {
                    self.stop();
                    return;
                }
            } else if t.shown.as_ref().is_none_or(|shown| shown.page.id != page) {
                return;
            }
        }
        let Some(t) = self.tab() else { return };
        let from = match t.loading.as_ref().map(|l| l.kind) {
            Some(super::Kind::Traverse(i)) => i,
            _ => t.history.position(),
        };
        if !s.still_points_to(&t.history, from) {
            return;
        }
        self.traverse(s.way, now);
        let loads = self.loading();
        // What the page has not let go of is seen again at once.
        let moved = loads || self.asked().is_none();
        self.pulls.cover = moved.then_some(Cover { sheet: s.sheet, until: now + if loads { STANDS } else { CHANGES }, loads });
    }

    /// Takes the picture away when the page is there.
    pub(super) fn tend_cover(&mut self, now: Instant) {
        let Some(c) = &self.pulls.cover else { return };
        let area = self.page_area();
        let whole = |t: &Tab| {
            let s = t.shown.as_ref().filter(|_| t.loading.is_none());
            s.is_some_and(|s| self.tiles.complete(&s.info, view_of(&s.info, s.scroll.offset(), area)))
        };
        if now >= c.until || c.loads && self.tab().is_none_or(whole) || self.asked().is_some() {
            self.pulls.cover = None;
            self.dirty = true;
        }
    }

    /// Whether another page is seen than the one that is there.
    pub(super) fn is_covered(&self) -> bool {
        self.pulls.cover.is_some() || self.pulls.swipe.is_some()
    }

    /// What the window shows for a page goes when another one is seen in its place: nobody
    /// chooses there for a page that is not seen.
    pub(super) fn close_over_page(&mut self) {
        self.close_menu();
        self.close_offer();
        self.choose(None);
        // What is held is let go outside of the page, where it presses nothing, and not as
        // something that the user does to it now.
        if let Some((button, mods)) = self.pressed.take() {
            let point = (-1.0, -1.0);
            if let Some(s) = self.shown() {
                s.page.send(Command::Mouse { kind: MouseKind::Up(button), point, mods });
                s.page.send(Command::Mouse { kind: MouseKind::Leave, point, mods });
            }
        }
    }

    pub(super) fn cover_wakes(&self) -> Option<Instant> {
        self.pulls.cover.as_ref().map(|c| c.until)
    }

    /// Whether the page is not at its place in the window.
    pub(super) fn is_pulled(&self) -> bool {
        self.is_covered() || self.pulled() != (0, 0)
    }

    /// How far it is from there, in device pixels.
    fn pulled(&self) -> (i32, i32) {
        let p = &self.pulls;
        let size = self.page_size();
        let px = |v: f32| (v * self.scale).round() as i32;
        let across = match &p.swipe {
            Some(s) if s.way < 0 => (s.part * size.0 * self.scale).round() as i32,
            Some(_) => 0,
            None => -px(p.beyond.0.now(size.0)),
        };
        (across, -px(p.beyond.1.now(size.1)))
    }

    /// Where the page is drawn.
    pub(super) fn pulled_area(&self) -> PxRect {
        let (area, by) = (self.page_area(), self.pulled());
        PxRect::new(area.x + by.0, area.y + by.1, area.w, area.h)
    }

    /// Draws what is seen where the page is not. Returns whether that is all.
    pub(super) fn draw_below(&self, f: &mut Frame, background: u32) -> bool {
        let unknown = colors::pixel(self.toolbar.colors.unknown);
        let area = self.page_area();
        if let Some(c) = &self.pulls.cover {
            draw_sheet(c.sheet.as_ref(), f, area, unknown);
            return true;
        }
        match &self.pulls.swipe {
            Some(s) if s.way < 0 => draw_sheet(s.sheet.as_ref(), f, area, unknown),
            Some(_) => {}
            None if self.pulled() != (0, 0) => f.fill(area, area, background),
            None => {}
        }
        false
    }

    /// Draws what is seen over the page.
    pub(super) fn draw_beside(&self, f: &mut Frame) {
        let Some(s) = &self.pulls.swipe else { return };
        let unknown = colors::pixel(self.toolbar.colors.unknown);
        let area = self.page_area();
        let x = if s.way < 0 { self.pulled_area().x } else { area.x + area.w - (s.part * area.w as f32).round() as i32 };
        if s.way > 0 {
            draw_sheet(s.sheet.as_ref(), f, PxRect::new(x, area.y, area.w, area.h), unknown);
        }
        let wide = self.scale.ceil().max(1.0) as i32;
        f.blend_rect(PxRect::new(x - wide, area.y, wide, area.h), area, EDGE);
    }

    /// Another page is in front, or this tab is not any more.
    pub(super) fn end_pulls(&mut self, covered: bool) {
        if covered {
            if let Some(id) = self.tab().and_then(|t| t.loading.as_ref()).map(|l| l.page.id) {
                if self.pulls.swipe.as_ref().is_some_and(|s| s.pending == Some(id)) {
                    return;
                }
            }
        }
        let cover = self.pulls.cover.take().filter(|_| covered);
        // What still comes of the movement scrolls the next page as well.
        let fingers = if self.pulls.swipe.is_some() { Fingers::Over } else { self.pulls.fingers };
        self.pulls = State { cover, fingers, lock: self.pulls.lock, went: true, struck: true, ..State::default() };
        self.dirty = true;
    }

    /// Keeps what the page in front looks like, for when the user goes back to it. `again`
    /// says that its document stays.
    pub(super) fn keep_sight(&mut self, again: bool, now: Instant) {
        let recent = self.pulls.sight_at.is_some_and(|t| now.saturating_duration_since(t) < SIGHT_AGAIN);
        if again && recent {
            return;
        }
        let Some(of) = self.tab().and_then(|t| t.history.current()).map(|e| (e.document, e.state)) else { return };
        let Some(picture) = self.picture_now() else { return };
        self.pulls.sight_at = Some(now);
        if let Some(t) = self.tabs.get_mut(self.active) {
            t.sights.add(of, picture);
        }
    }

    /// What the page in front looks like, if all of it is painted.
    pub(super) fn picture_now(&mut self) -> Option<Picture> {
        let area = self.page_area();
        let s = self.tabs.get_mut(self.active)?.shown.as_mut()?;
        let view = view_of(&s.info, s.scroll.offset(), area);
        if !self.tiles.complete(&s.info, view) {
            return None;
        }
        let area = PxRect::new(0, 0, area.w, area.h);
        let mut pixels = PageVec::<u32>::zeroed(area.w as usize * area.h as usize);
        let seen = Seen::new(&mut self.tiles, &s.info, view);
        let place = lens::Place::of(s, area, view);
        if let Some(lens) = &mut s.lens {
            lens.prepare(&place, &self.tiles, &s.info, &seen);
        }
        let mut f = Frame::new(&mut pixels, area.w, area.h);
        let _ = match &s.lens {
            Some(lens) => lens.compose(&mut f, &place, &self.tiles, &s.info, &seen),
            None => super::compose(&mut f, area, &self.tiles, &s.info, &seen),
        };
        Some(Picture::new(pixels, (area.w, area.h), (view.x, view.y)))
    }
}

impl Swipe {
    fn still_points_to(&self, history: &crate::history::History, from: usize) -> bool {
        history
            .offset(from, self.way)
            .and_then(|i| history.get(i))
            .is_some_and(|e| {
                (e.document, e.state, &e.url) == (self.target.0, self.target.1, &self.target.2)
            })
    }
}

#[test]
fn redirect_replacing_the_swipe_target_does_not_skip_back() {
    let mut history = crate::history::History::default();
    let entry = |document, url: &str| crate::history::Entry {
        document,
        url: url.into(),
        state: 0,
        scroll: (0.0, 0.0),
        title: String::new(),
        initiator: None,
        posted: false,
        drafts: Default::default(),
    };
    history.push(entry(1, "a"));
    history.push(entry(2, "b"));
    let swipe = Swipe {
        target: (2, 0, "b".into()),
        pending: Some(3),
        cancel_load: true,
        way: -1,
        part: 1.0,
        slides: None,
        sheet: None,
    };
    *history.current_mut().unwrap() = entry(3, "b");
    assert!(!swipe.still_points_to(&history, history.position()));
    *history.current_mut().unwrap() = entry(2, "b");
    history.push(entry(3, "c"));
    assert!(swipe.still_points_to(&history, history.position()));
}
