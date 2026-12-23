//! The thread of a frame: a page and the browser around it in one.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::Client;
use lean_paint::{render, Color, Rect};

use super::{Mailbox, News, Order, Picture, Seat, Status, Target};
use crate::options::Viewport;
use crate::session::{Arrived, Command, Key, Mods, MouseKind, Navigation, Overlay, PageSession, SessionOptions, Update};

const FRAME: Duration = Duration::from_micros(16_667);
/// A document waits this long for the size it is shown at.
const SIZE_PATIENCE: Duration = Duration::from_millis(500);
/// A frame that never comes to rest is not waited for longer than this after it
/// was loaded.
const RESTLESS: Duration = Duration::from_millis(1500);
/// Timers this close may change what is seen.
const SOON: Duration = Duration::from_millis(100);
/// A new tab may be opened for so long after a click.
const ACTIVATION: Duration = Duration::from_secs(5);
/// Most device pixels of a picture. Larger frames are painted more coarsely.
const MAX_PIXELS: f32 = (8 << 20) as f32;
/// The heap of the scripts of a frame, and its decoded pictures.
const MAX_HEAP: usize = 128 << 20;
const MAX_IMAGES: usize = 16 << 20;
/// What an arrow key moves.
const LINE: f32 = 40.0;

/// What a frame is made from.
pub(super) struct Birth {
    pub client: Arc<Client>,
    pub options: SessionOptions,
    pub seat: Seat,
    pub mail: Arc<Mailbox>,
}

/// Shows one document after the other until the frame ends.
pub(super) fn live(mut birth: Birth, first: Target) {
    let load = &mut birth.options.load;
    load.scripts.max_heap = load.scripts.max_heap.min(MAX_HEAP);
    load.image_decoded_budget = load.image_decoded_budget.min(MAX_IMAGES);
    let mut state = State::default();
    let mut next = Some((first, false));
    while let Some((target, replace)) = next.take() {
        state.next += 1;
        state.note(Entry { target: target.clone(), document: state.next, state: 0 }, replace);
        next = birth.show(target, &mut state);
    }
}

/// What stays from one document to the next.
struct State {
    size: Option<Viewport>,
    shown: bool,
    visible: bool,
    loads: u32,
    /// The documents that were here, and which of them is.
    past: Vec<Entry>,
    at: usize,
    /// The number of the next document.
    next: u32,
}

/// Most entries of the history of a frame.
const MAX_PAST: usize = 50;

/// An entry in the history of a frame.
struct Entry {
    target: Target,
    /// The document that it belongs to, by number, and which one of its
    /// entries it is. Entries of a document that is gone load it again.
    document: u32,
    state: u32,
}

impl State {
    /// There is another entry, after the current one or instead of it.
    fn note(&mut self, entry: Entry, replace: bool) {
        if !replace || self.past.is_empty() {
            if !self.past.is_empty() {
                self.at += 1;
            }
            self.past.truncate(self.at);
            self.past.push(entry);
            if self.past.len() > MAX_PAST {
                self.past.remove(0);
                self.at -= 1;
            }
        } else if let Some(e) = self.past.get_mut(self.at) {
            *e = entry;
        }
    }
}

impl Default for State {
    fn default() -> Self {
        State { size: None, shown: true, visible: true, loads: 0, past: Vec::new(), at: 0, next: 0 }
    }
}

/// What was painted last.
#[derive(Default)]
struct Painted {
    size: (u32, u32),
    /// Of each row.
    hashes: Vec<u64>,
    generation: u64,
    scroll: (f32, f32),
    overlay: Overlay,
}

fn hash(row: &[u8]) -> u64 {
    row.chunks(8).fold(0xcbf2_9ce4_8422_2325, |h: u64, c| {
        let mut word = [0; 8];
        word[..c.len()].copy_from_slice(c);
        (h ^ u64::from_le_bytes(word)).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29)
    })
}

/// Undoes the multiplication with alpha.
fn straight(pixels: &mut [u8]) {
    for p in pixels.chunks_exact_mut(4).filter(|p| p[3] != 255 && p[3] != 0) {
        let alpha = u32::from(p[3]);
        for c in &mut p[..3] {
            *c = ((u32::from(*c) * 255 + alpha / 2) / alpha).min(255) as u8;
        }
    }
}

impl Birth {
    /// Shows a document. Returns what follows it, `None` for nothing, and
    /// whether that takes its place in the history.
    fn show(&mut self, target: Target, state: &mut State) -> Option<(Target, bool)> {
        let mail = self.mail.clone();
        let Target { to, inline, embedding } = target;
        let seat = self.seat.clone();
        let result = match &inline {
            Some(text) => Ok(Arrived::inline(&self.client, text, self.options.clone(), &embedding)),
            None => Arrived::fetch_for(&self.client, &to, self.options.clone(), Some(&embedding), mail.request.clone()),
        };
        let next = |to: Navigation| Target { to, inline: None, embedding: embedding.clone() };
        let mut arrived = match result {
            Ok(arrived) => arrived,
            Err(error) => {
                if mail.is_ended() {
                    return None;
                }
                mail.news(News::Console(format!("Warn: a frame shows nothing: {error}")));
                mail.clear();
                state.loads += 1;
                return self.rest(state, next);
            }
        };
        arrived.sit(seat);
        if let Some(size) = mail.await_size(Instant::now() + SIZE_PATIENCE) {
            state.size = Some(size);
        }
        if let Some(size) = state.size {
            arrived.set_viewport(size);
        }
        let fragment = to.url.split_once('#').map(|(_, f)| f.to_owned());
        let again = Navigation { cache_mode: lean_net::CacheMode::NoCache, ..to.clone() };
        let mut session = PageSession::open(&mut arrived, fragment.as_deref(), None, state.visible, &mail.cancel)?;
        let poke = mail.clone();
        session.set_waker(Arc::new(move || poke.poke()));
        let mut page = Page {
            shown: true,
            session,
            mail: &mail,
            painted: Painted::default(),
            loaded: None,
            touched: None,
            status: Status { loads: state.loads, busy: true, ..Status::default() },
            focused: false,
            weighed: false,
            held: false,
            seat: &self.seat,
        };
        if let Some(y) = page.session.anchor() {
            page.scroll_to(page.session.scroll().0, y);
        }
        if !state.shown {
            page.set_shown(false);
        }
        let after = page.serve(state);
        page.session.close();
        match after {
            After::End => None,
            After::Go(target) => Some((*target, false)),
            After::Lead(to, replace) => Some((next(to), replace)),
            After::Again => Some((Target { to: again, inline, embedding: embedding.clone() }, true)),
            After::Back(target) => Some((*target, true)),
        }
    }

    /// Nothing is shown. Waits for something else.
    fn rest(&self, state: &mut State, next: impl Fn(Navigation) -> Target) -> Option<(Target, bool)> {
        loop {
            self.mail.set_status(Status { loads: state.loads, ..Status::default() });
            self.seat.group.set_bytes(self.seat.me, 0);
            self.mail.sleep(None);
            if self.mail.is_ended() {
                return None;
            }
            while let Some(order) = self.mail.next() {
                match order {
                    Order::Go(target) => return Some((*target, false)),
                    Order::Lead(to) => return Some((next(to), false)),
                    Order::Size(size) => state.size = Some(size),
                    Order::Shown(on) => state.shown = on,
                    Order::Visible(on) => state.visible = on,
                    _ => {}
                }
            }
        }
    }
}

enum After {
    End,
    Go(Box<Target>),
    /// Whether it replaces the current entry of the history.
    Lead(Navigation, bool),
    Again,
    /// Another entry of the history.
    Back(Box<Target>),
}

struct Page<'a> {
    session: PageSession<'a>,
    mail: &'a Mailbox,
    painted: Painted,
    shown: bool,
    /// When it was loaded.
    loaded: Option<Instant>,
    /// When the user did something in it.
    touched: Option<Instant>,
    status: Status,
    /// The keyboard is here.
    focused: bool,
    weighed: bool,
    held: bool,
    seat: &'a Seat,
}

impl Page<'_> {
    fn serve(&mut self, state: &mut State) -> After {
        let mut frame_at = Instant::now();
        loop {
            if self.mail.is_ended() {
                return After::End;
            }
            let now = Instant::now();
            while let Some(order) = self.mail.next() {
                if let Some(after) = self.obey(order, state, now) {
                    return after;
                }
            }
            if self.session.wake_at(now).is_some_and(|t| t <= now) {
                self.session.run(now);
            }
            let paints = state.visible && self.shown;
            if paints && now >= frame_at && (self.session.wants_animation() || self.session.is_dirty()) {
                frame_at = now + FRAME;
                self.session.animate();
                self.session.refresh();
            }
            if let Some(after) = self.follow(state) {
                return after;
            }
            let blocked = paints && !self.mail.has_room();
            if paints && !blocked {
                self.paint();
            }
            if self.loaded.is_none() && self.session.is_loaded() {
                self.loaded = Some(Instant::now());
                state.loads += 1;
                self.status.loads = state.loads;
            }
            let busy = self.is_busy(paints, now) || blocked;
            self.tell(busy);
            if !busy && !std::mem::replace(&mut self.weighed, true) {
                self.seat.group.set_bytes(self.seat.me, self.session.memory().total());
            }
            let again = paints && (self.session.wants_animation() || self.session.is_dirty());
            let until = [
                self.session.wake_at(Instant::now()),
                again.then_some(frame_at),
                // Somebody waits to hear that it is at rest.
                busy.then(|| now + Duration::from_millis(50)),
            ];
            self.mail.sleep(until.into_iter().flatten().min());
        }
    }

    fn is_busy(&self, paints: bool, now: Instant) -> bool {
        let Some(loaded) = self.loaded else { return true };
        let p = self.session.pending(SOON);
        let works = p.tasks + p.fetches + p.resources + p.timers > 0;
        now < loaded + RESTLESS && (works || self.session.is_fetching() || paints && self.session.is_dirty())
    }

    fn tell(&mut self, busy: bool) {
        let listens = self.session.listens();
        self.status = Status {
            busy,
            scroll: self.session.scroll(),
            most: self.session.limits(),
            wheel: listens.blocking_wheel,
            editing: listens.editing,
            held: self.held,
            ..self.status
        };
        self.mail.set_status(self.status);
    }

    fn set_shown(&mut self, on: bool) {
        self.shown = on;
        self.session.set_parked(!on);
    }

    fn obey(&mut self, order: Order, state: &mut State, now: Instant) -> Option<After> {
        self.weighed = false;
        match order {
            Order::Command(command) => {
                if matches!(command, Command::Mouse { kind: MouseKind::Down(_), .. } | Command::Key { down: true, .. }) {
                    self.touched = Some(now);
                    self.focused = true;
                    self.session.touch(now);
                }
                self.session.command(command, now);
            }
            Order::Size(size) => {
                state.size = Some(size);
                self.session.command(Command::Resize(size), now);
            }
            Order::Shown(on) => {
                state.shown = on;
                self.set_shown(on);
            }
            Order::Visible(on) => {
                state.visible = on;
                if !on {
                    self.held = self.session.is_worth_keeping();
                    // The document around may drop the pixels.
                    self.painted = Painted::default();
                }
                self.session.command(Command::Visible(on), now);
            }
            Order::Freeze => self.session.command(Command::Freeze, now),
            Order::Focus(back) => {
                self.focused = true;
                self.session.enter(back);
            }
            Order::Blur => {
                self.focused = false;
                self.session.unfocus();
            }
            Order::Again => self.painted = Painted::default(),
            Order::Go(target) => return Some(After::Go(target)),
            Order::Lead(to) => return Some(After::Lead(to, false)),
        }
        None
    }

    /// Does what the page wants from its browser.
    fn follow(&mut self, state: &mut State) -> Option<After> {
        // Scrolling can lead to more.
        for _ in 0..10 {
            let updates = self.session.take_updates();
            if updates.is_empty() {
                break;
            }
            for update in updates {
                match update {
                    Update::ScrollTo(x, y) => self.scroll_to(x, y),
                    Update::WheelDefault { delta, .. } => {
                        let (x, y) = self.session.scroll();
                        self.scroll_to(x + delta.0, y + delta.1);
                    }
                    Update::KeyDefault(key, mods) => {
                        if !self.scroll_key(&key, mods) {
                            self.mail.news(News::Key(key, mods));
                        }
                    }
                    Update::Navigate { to, new_tab: true, .. } => {
                        // The rule for tabs of the page, for this frame alone.
                        if self.touched.take().is_some_and(|at| at.elapsed() < ACTIVATION) {
                            self.mail.news(News::Open(to));
                        }
                    }
                    Update::Navigate { to, replace, .. } => return Some(After::Lead(to, replace)),
                    Update::SameDocument { url, state: number, push } => {
                        let Some(now) = state.past.get(state.at) else { continue };
                        let mut target = now.target.clone();
                        target.to.url = url;
                        state.note(Entry { target, document: state.next, state: number }, !push);
                    }
                    Update::Travel(by) => {
                        // Not beyond the first one: that is the history of the page.
                        let to = usize::try_from(state.at as i64 + i64::from(by)).ok();
                        let Some((to, entry)) = to.and_then(|i| Some((i, state.past.get(i)?))) else { continue };
                        state.at = to;
                        if entry.document != state.next {
                            let mut target = entry.target.clone();
                            // Nothing is sent twice.
                            target.to.post = None;
                            return Some(After::Back(Box::new(target)));
                        }
                        let travel = Command::Travel { url: entry.target.to.url.clone(), state: entry.state };
                        self.session.command(travel, Instant::now());
                    }
                    Update::Reload(_) => return Some(After::Again),
                    Update::Hover { cursor, link } => self.mail.news(News::Hover(cursor, link)),
                    Update::Popup(popup) => {
                        let (dx, dy) = self.session.scroll();
                        self.mail.news(News::Popup(popup.map(|mut p| {
                            if !p.fixed {
                                p.rect = Rect::new(p.rect.x - dx, p.rect.y - dy, p.rect.width, p.rect.height);
                            }
                            p
                        })));
                    }
                    Update::Clipboard(text) => self.mail.news(News::Clipboard(text)),
                    Update::Console(text) => self.mail.news(News::Console(text)),
                    _ => {}
                }
            }
        }
        self.session.take_exit().map(|back| self.mail.news(News::Out(back)));
        None
    }

    fn scroll_to(&mut self, x: f32, y: f32) {
        let most = self.session.limits();
        let to = (x.clamp(0.0, most.0), y.clamp(0.0, most.1));
        // Also if it has not moved: script may have meant a place that is not there.
        self.session.command(Command::Scroll(to.0, to.1), Instant::now());
    }

    /// Scrolls with the keyboard. Returns whether anything has moved.
    fn scroll_key(&mut self, key: &Key, mods: Mods) -> bool {
        if mods.primary() || mods.ctrl || mods.alt {
            return false;
        }
        let (x, y) = self.session.scroll();
        let most = self.session.limits();
        let page = self.session.height() * 0.875;
        let to = match key {
            Key::Up => (x, y - LINE),
            Key::Down => (x, y + LINE),
            Key::Left => (x - LINE, y),
            Key::Right => (x + LINE, y),
            Key::PageUp => (x, y - page),
            Key::PageDown => (x, y + page),
            Key::Home => (x, 0.0),
            Key::End => (x, most.1),
            Key::Text(t) if t == " " => (x, if mods.shift { y - page } else { y + page }),
            _ => return false,
        };
        self.scroll_to(to.0, to.1);
        self.session.scroll() != (x, y)
    }

    /// Paints if anything looks different, and sends the rows that do.
    fn paint(&mut self) {
        let mut overlay = self.session.overlay();
        if !self.focused {
            // With `autofocus`, for example.
            (overlay.caret, overlay.ring) = (None, None);
        }
        let (scroll, generation) = (self.session.scroll(), self.session.generation());
        let drawn = self.session.has_drawn() && !self.session.take_canvas_damage().is_empty();
        let old = &self.painted;
        let same = !old.hashes.is_empty() && !drawn && old.generation == generation && old.scroll == scroll && old.overlay == overlay;
        if same {
            return;
        }
        let v = self.session.viewport();
        let area = v.width * v.height * v.device_pixel_ratio * v.device_pixel_ratio;
        let scale = v.device_pixel_ratio * (MAX_PIXELS / area.max(1.0)).sqrt().min(1.0);
        let side = |css: f32| (css * scale).round().max(1.0) as u32;
        let size = (side(v.width), side(v.height));
        let pixmap = self.session.paint(|layout, fonts, images| {
            let mut list = layout.display_list(fonts, Rect::new(scroll.0, scroll.1, v.width, v.height));
            let (dx, dy) = if overlay.fixed { (0.0, 0.0) } else { scroll };
            let at = |r: &Rect| Rect::new(r.x - dx, r.y - dy, r.width, r.height);
            for r in &overlay.selection {
                list.fill_rect(at(r), Color::rgba(26, 115, 232, 90));
            }
            if let Some(r) = overlay.ring.as_ref().map(at) {
                let blue = Color::rgb(26, 115, 232);
                for edge in [
                    Rect::new(r.x - 2.0, r.y - 2.0, r.width + 4.0, 2.0),
                    Rect::new(r.x - 2.0, r.y + r.height, r.width + 4.0, 2.0),
                    Rect::new(r.x - 2.0, r.y, 2.0, r.height),
                    Rect::new(r.x + r.width, r.y, 2.0, r.height),
                ] {
                    list.fill_rect(edge, blue);
                }
            }
            if let Some(r) = &overlay.caret {
                let [red, green, blue] = overlay.ink;
                list.fill_rect(at(r), Color::rgb(red, green, blue));
            }
            render(&list, images, fonts, size.0, size.1, scale, Color::rgba(0, 0, 0, 0))
        });
        let Some(Ok(pixmap)) = pixmap else { return };
        let stride = size.0 as usize * 4;
        let rows = || pixmap.data().chunks_exact(stride);
        let hashes: Vec<u64> = rows().map(hash).collect();
        let fresh = self.painted.size != size || self.painted.hashes.len() != hashes.len();
        let differs = |i: &usize| fresh || self.painted.hashes[*i] != hashes[*i];
        let first = (0..hashes.len()).find(differs);
        let last = (0..hashes.len()).rev().find(differs);
        if let Some((first, last)) = first.zip(last) {
            let mut pixels = pixmap.data()[first * stride..(last + 1) * stride].to_vec();
            straight(&mut pixels);
            self.mail.show(Picture { width: size.0, height: size.1, top: first as u32, pixels });
        }
        self.painted = Painted { size, hashes, generation, scroll, overlay };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_and_pixels() {
        let (a, mut b) = (vec![7u8; 40], vec![7u8; 40]);
        assert_eq!(hash(&a), hash(&b));
        b[39] = 8;
        assert_ne!(hash(&a), hash(&b));
        let mut p = vec![50, 100, 0, 128, 1, 2, 3, 255, 0, 0, 0, 0];
        straight(&mut p);
        assert_eq!(p, [100, 199, 0, 128, 1, 2, 3, 255, 0, 0, 0, 0]);
    }
}
