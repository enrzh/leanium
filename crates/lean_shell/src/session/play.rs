//! Pictures that move. They do so where someone sees them; elsewhere they cost
//! nothing: no time, no canvas and no timer.

use std::time::{Duration, Instant};

use lean_paint::{Affine, Command, DeviceRect, DisplayList, Filter, FontContext, ImageId, Rect};
use lean_style::{ComputedStyle, FilterFunction};

use super::view::View;
use super::PageSession;
use std::collections::{HashMap, HashSet};

/// The shortest time between two frames.
const FRAME: Duration = Duration::from_millis(16);
/// After scrolling or a new layout, others may be in sight. That is looked up
/// this often.
const LOOK: Duration = Duration::from_millis(100);
/// While nobody fetches what has changed, as with a window that is covered,
/// pictures move this often.
const UNSEEN: Duration = Duration::from_millis(250);
/// Bytes of all canvases of a page. What does not fit stands still.
const MOST: u64 = 64 << 20;

/// The moving pictures of a page.
pub(crate) struct Plays {
    /// All of them start here.
    began: Instant,
    all: HashSet<ImageId>,
    /// Those in sight that may move, and how large they are there in device
    /// pixels.
    seen: HashMap<ImageId, (f32, f32)>,
    /// Bytes of the canvas of each that has one. It never gets smaller while
    /// the picture is in sight.
    held: HashMap<ImageId, u64>,
    /// The layout and the offset that this was looked up for, and when.
    place: Option<(u64, (f32, f32))>,
    looked: Option<Instant>,
    due: Option<Instant>,
    /// When something has changed last.
    moved: Option<Instant>,
    pub damage: Vec<(ImageId, DeviceRect)>,
    paused: bool,
}

impl Default for Plays {
    fn default() -> Plays {
        let now = Instant::now();
        Plays { began: now, all: HashSet::new(), seen: HashMap::new(), held: HashMap::new(), place: None, looked: None, due: None, moved: None, damage: Vec::new(), paused: false }
    }
}

/// How much larger a transform makes things.
fn growth(t: &Affine) -> f32 {
    let one = |x: f32, y: f32| x.hypot(y);
    let by = one(t.a, t.b).max(one(t.c, t.d));
    if by.is_finite() { by } else { 1.0 }
}

/// About the bytes of the canvas for a picture that is painted as large as
/// `shown`.
fn cost((w, h): (u32, u32), shown: (f32, f32)) -> u64 {
    let part = (shown.0 / w.max(1) as f32).max(shown.1 / h.max(1) as f32);
    // At the next larger one of 1, 1/2, 1/3, ..., or a smaller one that fits.
    let mut part = (1.0 / part.clamp(1e-3, 1.0)).floor() as u32;
    loop {
        let bytes = u64::from(w.div_ceil(part)) * u64::from(h.div_ceil(part)) * 4;
        if bytes <= MOST {
            return bytes;
        }
        part += part / 4 + 1;
    }
}

/// How far a blur of this standard deviation, moved by this much, is seen
/// outside of what it is made from.
fn beyond(x: f32, y: f32, sigma: f32) -> f32 {
    let far = x.abs().max(y.abs()) + 3.0 * sigma;
    if far.is_finite() { far.max(0.0) } else { 0.0 }
}

/// How far shadows and filters are seen outside of the box of an element.
pub(super) fn room_around(s: &ComputedStyle) -> f32 {
    let filters = s.rare.filter.iter().map(|f| match *f {
        FilterFunction::Blur(sigma) => beyond(0.0, 0.0, sigma),
        FilterFunction::DropShadow { x, y, blur, .. } => beyond(x, y, blur),
        _ => 0.0,
    });
    let v = &*s.rare;
    let shadows = v.box_shadow.iter().map(|b| beyond(b.x, b.y, b.blur / 2.0) + b.spread.max(0.0)).fold(0.0, f32::max);
    filters.sum::<f32>() + shadows.max((v.outline_width + v.outline_offset).max(0.0))
}

fn overlap(a: &Rect, b: &Rect) -> Rect {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    Rect::new(x, y, a.right().min(b.right()) - x, a.bottom().min(b.bottom()) - y)
}

/// The pictures of `list` that may be seen in `window`, a part of it, in the order in which
/// they are painted, and how much larger than their boxes.
fn in_sight(list: &DisplayList, window: Rect, mut found: impl FnMut(ImageId, (f32, f32))) {
    let mut around = vec![Affine::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0)];
    let mut clips = vec![window];
    // How many groups are open since one that lets nothing through.
    let mut unseen = 0;
    // Whether a group is a filter: what is outside of the clip can come in.
    let mut filters = Vec::new();
    for c in list.commands() {
        let (at, clip) = (around[around.len() - 1], clips[clips.len() - 1]);
        let mut see = |id, area: &Rect, tile: &Rect| {
            let part = overlap(&at.map_rect(area), &clip);
            // Written this way, so that what is no number is not seen.
            if unseen == 0 && part.width > 0.0 && part.height > 0.0 {
                let by = growth(&at);
                found(id, (tile.width * by, tile.height * by));
            }
        };
        match *c {
            Command::Image(i) => {
                let d = &list.images()[i as usize];
                see(d.image, &d.dest, &d.dest);
            }
            Command::TiledImage(i) => {
                let t = &list.tiled_images()[i as usize];
                see(t.image, &t.area, &t.tiling.tile);
            }
            Command::PushClipRect(r) => clips.push(overlap(&at.map_rect(&r), &clip)),
            Command::PushClipRoundedRect(i) => clips.push(overlap(&at.map_rect(&list.rounded_rects()[i as usize].rect), &clip)),
            Command::PushClipPath(_) => clips.push(clip),
            Command::PopClip if clips.len() > 1 => drop(clips.pop()),
            Command::PushTransform(i) => around.push(at.concat(&list.transforms()[i as usize])),
            Command::PopTransform if around.len() > 1 => drop(around.pop()),
            Command::PushOpacity(o) if unseen > 0 || o <= 0.0 => unseen += 1,
            Command::PushOpacity(_) | Command::PushMask(_) | Command::PushFilter(_) | Command::PushBlend(_) if unseen > 0 => unseen += 1,
            Command::PopLayer if unseen > 0 => unseen -= 1,
            Command::PushFilter(i) => {
                let room = list.filters(i).iter().map(|f| match *f {
                    Filter::Blur(sigma) => beyond(0.0, 0.0, sigma),
                    Filter::DropShadow { offset, sigma, .. } => beyond(offset.x, offset.y, sigma),
                    _ => 0.0,
                });
                let room = room.sum::<f32>() * growth(&at);
                clips.push(Rect::new(clip.x - room, clip.y - room, clip.width + 2.0 * room, clip.height + 2.0 * room));
                filters.push(true);
            }
            Command::PushOpacity(_) | Command::PushMask(_) | Command::PushBlend(_) => filters.push(false),
            Command::PopLayer if filters.pop() == Some(true) && clips.len() > 1 => drop(clips.pop()),
            _ => {}
        }
    }
}

impl View {
    /// Nobody sees the page.
    pub(super) fn is_paused(&self) -> bool {
        self.plays.paused
    }

    /// A picture has arrived.
    pub(super) fn may_play(&mut self, id: ImageId) {
        if !self.plays.all.contains(&id) && self.images.store.animation_info(id).is_some() {
            self.plays.all.insert(id);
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
        let due = p.due.map(|t| match p.moved.filter(|_| !p.damage.is_empty()) {
            Some(at) => t.max(at + UNSEEN),
            None => t,
        });
        look.into_iter().chain(due).min()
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
        let (all, seen) = (&self.plays.all, &mut self.plays.seen);
        let mut order = Vec::new();
        // Its origin is the corner of the window.
        in_sight(&list, Rect::new(0.0, 0.0, size.width, size.height), |id, size| {
            if all.contains(&id) {
                let s = seen.entry(id).or_insert_with(|| {
                    order.push(id);
                    (0.0, 0.0)
                });
                *s = (s.0.max(size.0 * ratio), s.1.max(size.1 * ratio));
            }
        });
        let (held, store) = (&mut self.plays.held, &self.images.store);
        held.retain(|id, _| seen.contains_key(id));
        let mut room = MOST;
        for id in order {
            let cost = cost(store.size(id).unwrap_or_default(), seen[&id]);
            let cost = held.get(&id).map_or(cost, |&h| h.max(cost));
            if cost <= room {
                room -= cost;
                held.insert(id, cost);
            } else {
                held.remove(&id);
                seen.remove(&id);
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
            let step = self.images.store.animate(id, clock, p.seen.get(&id).copied());
            if let Some(c) = step.changed {
                p.moved = Some(now);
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
            p.held.clear();
            p.damage.clear();
            let clock = p.began.elapsed();
            for &id in &p.all {
                v.images.store.animate(id, clock, None);
            }
        }
    }
}
