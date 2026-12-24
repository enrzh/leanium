//! A frame: a page and the browser around it in one, on a thread of its own or
//! as a guest ([`Near`]) on that of the document around it.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::Client;
use lean_paint::{Color, Point, RasterAssets, Rect};

use super::{Inline, Mailbox, News, Order, Picture, Seat, Status, Step, Target, Wish, ACTIVATION};
use crate::bars::Bar;
use crate::download::{Offer, Save};
use crate::engine::Js;
use crate::options::Viewport;
use crate::page::PageError;
use crate::security::{Origin, PageSecurity};
use crate::session::{Arrived, Command, Key, Mods, MouseKind, Navigation, Overlay, PageSession, Reply, SessionOptions, Update};

const FRAME: Duration = Duration::from_micros(16_667);
/// A document waits this long for the size it is shown at.
const SIZE_PATIENCE: Duration = Duration::from_millis(500);
/// A frame that never comes to rest is not waited for longer than this after it
/// was loaded.
const RESTLESS: Duration = Duration::from_millis(1500);
/// Timers this close may change what is seen.
const SOON: Duration = Duration::from_millis(100);
/// What an arrow key moves.
pub(crate) const LINE: f32 = 40.0;

/// What a frame is made from.
pub(super) struct Birth {
    pub client: Arc<Client>,
    pub options: SessionOptions,
    pub seat: Seat,
    pub mail: Arc<Mailbox>,
    /// The document around it, if that takes guests.
    pub around: Around,
}

/// What decides whether a document lives in the engine of the one around it:
/// that one must have an engine, and both the same origin.
#[derive(Clone)]
pub(super) struct Around {
    pub origin: Origin,
    pub hosts: Arc<AtomicBool>,
}

impl Around {
    pub fn takes(&self, origin: &Origin) -> bool {
        self.origin == *origin && self.hosts.load(Ordering::Acquire)
    }
}

/// A document that has begun to arrive on the thread of a frame, and belongs
/// into the engine of the one around it. The thread ends with that.
pub(crate) struct Handed {
    birth: Birth,
    state: State,
    target: Target,
    arrived: Arrived,
}

/// Shows one document after the other until the frame ends, or until one goes
/// to the engine of the document around it.
pub(super) fn live(birth: Birth, state: State, first: Target) {
    go_on(birth, state, Some(first), None);
}

/// The same for one that has begun to arrive, and cannot be a guest any more.
pub(super) fn live_after(handed: Handed) {
    let Handed { birth, state, target, arrived } = handed;
    go_on(birth, state, None, Some((target, arrived)));
}

fn go_on(birth: Birth, mut state: State, mut next: Option<Target>, mut here: Option<(Target, Arrived)>) {
    loop {
        let (target, arrived) = match (here.take(), next.take()) {
            (Some((target, arrived)), _) => (target, Ok(Reply::Page(Box::new(arrived)))),
            (None, Some(target)) => {
                let arrived = birth.fetch(&target);
                if birth.mail.is_led() {
                    // Nobody sees this one.
                    next = birth.rest(&mut state);
                    continue;
                }
                state.begin(&target);
                (target, arrived)
            }
            (None, None) => return,
        };
        let arrived = match arrived {
            Ok(Reply::Page(arrived)) => *arrived,
            other => {
                if birth.mail.is_ended() {
                    return;
                }
                match other {
                    Ok(Reply::File(file)) => birth.mail.news(News::Save(Save::Take(Offer::from(*file)))),
                    Err(error) => birth.mail.news(News::Console(format!("Warn: a frame shows nothing: {error}"))),
                    Ok(_) => {}
                }
                birth.mail.clear();
                state.loads += 1;
                next = birth.rest(&mut state);
                continue;
            }
        };
        if birth.around.takes(arrived.security().origin()) {
            let mail = birth.mail.clone();
            return mail.hand(Handed { birth, state, target, arrived });
        }
        if let Some(size) = birth.mail.await_size(Instant::now() + SIZE_PATIENCE) {
            state.size = Some(size);
        }
        let Some(mut page) = birth.open(arrived, target, &state, None) else { return };
        let after = loop {
            match page.step(&mut state) {
                Ok(until) => page.mail.sleep(until),
                Err(after) => break after,
            }
        };
        next = page.close(after);
    }
}

/// A frame in the engine of the document around it.
pub(super) struct Near {
    birth: Birth,
    state: State,
    /// Not begun yet.
    arrived: Option<(Arrived, Target)>,
    /// It is there already, see [`adopt`](Self::adopt).
    adopts: bool,
    page: Option<Page>,
    until: Option<Instant>,
}

/// What a frame needs that shows something else, or nothing.
pub(super) struct Leave {
    pub birth: Birth,
    pub state: State,
    pub next: Option<Target>,
}

impl Near {
    pub fn mail(&self) -> &Arc<Mailbox> {
        &self.birth.mail
    }

    pub fn of(handed: Handed) -> Near {
        let Handed { birth, state, target, arrived } = handed;
        Near { birth, state, arrived: Some((arrived, target)), adopts: false, page: None, until: None }
    }

    /// For a document whose text is here.
    pub fn inline(birth: Birth, mut state: State, target: Target) -> Near {
        state.begin(&target);
        let arrived = birth.inline(&target);
        Near { birth, state, arrived: Some((arrived, target)), adopts: false, page: None, until: None }
    }

    /// For an empty document that script of the one around it has filled. It was
    /// loaded, and has the policies `page`.
    pub fn adopt(birth: Birth, target: Target, page: Arc<PageSecurity>) -> Near {
        let mut state = State { loads: 1, ..State::default() };
        state.begin(&target);
        let mut arrived = birth.inline(&target);
        arrived.confine(&page);
        birth.mail.set_near(true);
        birth.mail.set_status(Status { loads: 1, busy: true, ..Status::default() });
        Near { birth, state, arrived: Some((arrived, target)), adopts: true, page: None, until: None }
    }

    /// When [`step`](Self::step) has something to do.
    pub fn due(&self, now: Instant) -> Option<Instant> {
        let Some(page) = &self.page else { return Some(now) };
        if page.mail.is_waiting() {
            return Some(now);
        }
        [self.until, page.session.wake_at(now)].into_iter().flatten().min()
    }

    /// Does what is due. `js` is the document around it.
    pub fn step(mut self, js: &Js) -> Result<Near, Leave> {
        if let Some((arrived, target)) = self.arrived.take() {
            self.state.size = self.birth.mail.await_size(Instant::now()).or(self.state.size);
            self.page = self.birth.open(arrived, target, &self.state, Some((js, self.adopts)));
            if let Some(page) = self.page.as_mut().filter(|_| self.adopts) {
                page.loaded = Some(Instant::now());
            }
        }
        let Some(page) = &mut self.page else {
            self.birth.mail.clear();
            return Err(Leave { birth: self.birth, state: self.state, next: None });
        };
        page.mail.wake_up();
        let after = match page.step(&mut self.state) {
            Ok(until) => {
                self.until = until;
                return Ok(self);
            }
            Err(after) => after,
        };
        let next = self.page.take().and_then(|p| p.close(after));
        Err(Leave { birth: self.birth, state: self.state, next })
    }

    /// Ends the document. It has a moment for its last script.
    pub fn close(self) {
        if let Some(page) = self.page {
            page.close(After::End);
        }
    }
}

/// What stays from one document to the next.
pub(super) struct State {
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
    to: Navigation,
    inline: Option<Arc<Inline>>,
    /// The document that it belongs to, by number, and which one of its
    /// entries it is. Entries of a document that is gone load it again.
    document: u32,
    state: u32,
}

impl State {
    /// Another document begins.
    fn begin(&mut self, target: &Target) {
        self.next += 1;
        if let Step::To(at) = target.step {
            self.at = at.min(self.past.len().saturating_sub(1));
        }
        let entry = Entry { to: target.to.clone(), inline: target.inline.clone(), document: self.next, state: 0 };
        self.note(entry, target.step != Step::New);
    }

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

/// What was recorded last.
#[derive(Default)]
struct Painted {
    picture: Option<Picture>,
    /// The part of the document that is in the list.
    area: Rect,
    /// Something in it does not scroll.
    bound: bool,
    size: (f32, f32),
    generation: u64,
    scroll: (f32, f32),
    overlay: Overlay,
}

impl Birth {
    fn inline(&self, target: &Target) -> Arrived {
        Arrived::inline(&self.client, target.inline.as_deref(), self.options.clone(), &target.embedding)
    }

    /// Waits for the head of a document.
    fn fetch(&self, target: &Target) -> Result<Reply, PageError> {
        match &target.inline {
            Some(_) => Ok(Reply::Page(Box::new(self.inline(target)))),
            None => {
                let (embedding, cancel) = (Some(&target.embedding), self.mail.begin_request());
                Arrived::fetch_for(&self.client, &target.to, self.options.clone(), embedding, cancel)
            }
        }
    }

    /// Begins to show a document, in an engine of its own or as a guest.
    fn open(&self, mut arrived: Arrived, target: Target, state: &State, host: Option<(&Js, bool)>) -> Option<Page> {
        if host.is_some() && !self.around.takes(arrived.security().origin()) {
            return None;
        }
        let mail = self.mail.clone();
        arrived.sit(self.seat.clone());
        if let Some(size) = state.size {
            arrived.set_viewport(size);
        }
        let fragment = target.to.url.split_once('#').map(|(_, f)| f.to_owned());
        let mut session = match host {
            Some((js, adopts)) => PageSession::open_guest(arrived, fragment.as_deref(), state.visible, js, adopts)?,
            None => PageSession::open_whole(arrived, fragment.as_deref(), state.visible, &mail.cancel)?,
        };
        let poke = mail.clone();
        session.set_waker(Arc::new(move || poke.poke()));
        let number = DOCUMENTS.fetch_add(1, Ordering::Relaxed);
        mail.set_document(number);
        let mut page = Page {
            number,
            shown: true,
            session,
            mail,
            painted: Painted::default(),
            loaded: None,
            touched: None,
            status: Status { loads: state.loads, busy: true, ..Status::default() },
            focused: false,
            weighed: false,
            held: false,
            seat: self.seat.clone(),
            frame_at: Instant::now(),
        };
        if let Some(y) = page.session.anchor() {
            page.scroll_to(page.session.scroll().0, y);
        }
        if !state.shown {
            page.set_shown(false);
        }
        Some(page)
    }

    /// Nothing is shown. Waits for something else.
    fn rest(&self, state: &mut State) -> Option<Target> {
        loop {
            self.mail.set_status(Status { loads: state.loads, ..Status::default() });
            self.seat.group.set_bytes(self.seat.me, 0);
            self.mail.sleep(None);
            if self.mail.is_ended() {
                return None;
            }
            while let Some(order) = self.mail.next() {
                match order {
                    Order::Go(target) => return Some(*target),
                    Order::Size(size) => state.size = Some(size),
                    Order::Shown(on) => state.shown = on,
                    Order::Visible(on) => state.visible = on,
                    _ => {}
                }
            }
        }
    }
}

/// The numbers of documents.
static DOCUMENTS: AtomicU64 = AtomicU64::new(1);

pub(super) enum After {
    End,
    Go(Box<Target>),
}

struct Page {
    /// See [`Mailbox::document`].
    number: u64,
    session: PageSession<'static>,
    mail: Arc<Mailbox>,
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
    seat: Seat,
    /// When the next picture is due.
    frame_at: Instant,
}

impl Page {
    /// Ends the document. Returns what follows it, `None` for nothing.
    fn close(self, after: After) -> Option<Target> {
        if self.session.has_screen() {
            self.mail.news(News::Fullscreen(self.number, None));
        }
        self.mail.set_document(0);
        self.session.close();
        match after {
            After::End => None,
            After::Go(target) => Some(*target),
        }
    }

    /// Wants to show something else. The document around has the last word: its
    /// element and policies may be others by now.
    fn ask(&self, to: Navigation, inline: Option<Arc<Inline>>, step: Step) {
        self.seat.group.ask(self.seat.me, Wish { to, inline, step, at: self.seat.group.tick() });
    }

    /// Does what is due. Returns when there is more to do, or what comes after
    /// this document.
    fn step(&mut self, state: &mut State) -> Result<Option<Instant>, After> {
        if self.mail.is_ended() {
            return Err(After::End);
        }
        let now = Instant::now();
        while let Some(order) = self.mail.next() {
            if let Some(after) = self.obey(order, state, now) {
                return Err(after);
            }
        }
        if self.session.wake_at(now).is_some_and(|t| t <= now) {
            self.session.run(now);
        }
        let paints = state.visible && self.shown;
        self.session.set_playing(paints);
        let mut framed = false;
        if paints && now >= self.frame_at && (self.session.wants_animation() || self.session.is_dirty()) {
            self.frame_at = now + FRAME;
            self.session.animate();
            if self.session.generation() != self.painted.generation {
                // A script has measured in this frame. It does not wait for more
                // of the document then, or that would be seen.
                self.session.hurry();
            }
            self.session.refresh();
            framed = true;
        }
        self.follow(state);
        let blocked = paints && !self.mail.has_room();
        // A script has asked for a layout. If the document has changed since,
        // that is nothing to be seen: the next frame shows what became of it.
        let ahead = !framed && self.session.generation() != self.painted.generation;
        if paints && ahead {
            self.session.hurry();
        }
        if paints && !blocked && !(ahead && self.session.is_dirty()) {
            // A document that got shorter does not stay beyond its end.
            let (at, most) = (self.session.scroll(), self.session.limits());
            if at.0 > most.0 || at.1 > most.1 {
                self.scroll_to(at.0, at.1);
            }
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
            again.then_some(self.frame_at),
            // Somebody waits to hear that it is at rest.
            busy.then(|| now + Duration::from_millis(50)),
        ];
        Ok(until.into_iter().flatten().min())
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
            laid: self.session.is_laid(),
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
                self.focused |= matches!(command, Command::Mouse { kind: MouseKind::Down(_), .. } | Command::Key { down: true, .. });
                if command.is_activation() {
                    self.touched = Some(now);
                }
                self.session.command(command, now);
            }
            Order::Size(size) => {
                state.size = Some(size);
                self.session.command(Command::Resize(size), now);
            }
            Order::ReduceMotion(on) => self.session.command(Command::ReduceMotion(on), now),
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
            Order::Go(target) => return Some(After::Go(target)),
        }
        None
    }

    /// Does what the page wants from its browser.
    fn follow(&mut self, state: &mut State) {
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
                        self.session.show_bars((delta.0 != 0.0, delta.1 != 0.0), Instant::now());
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
                    Update::Navigate { to, replace, .. } => {
                        self.ask(to, None, if replace { Step::Same } else { Step::New });
                    }
                    Update::SameDocument { url, state: number, push } => {
                        let Some(now) = state.past.get(state.at) else { continue };
                        let mut to = Navigation { url, ..now.to.clone() };
                        if let Some(by) = &mut to.initiator {
                            by.rewritten |= by.origin != *self.session.security().origin();
                        }
                        state.note(Entry { to, inline: now.inline.clone(), document: state.next, state: number }, !push);
                    }
                    Update::Travel(by) => {
                        // Not beyond the first one: that is the history of the page.
                        let to = usize::try_from(state.at as i64 + i64::from(by)).ok();
                        let Some((to, entry)) = to.and_then(|i| Some((i, state.past.get(i)?))) else { continue };
                        if entry.document != state.next {
                            // Nothing is sent twice.
                            let target = Navigation { post: None, ..entry.to.clone() };
                            self.ask(target, entry.inline.clone(), Step::To(to));
                            continue;
                        }
                        let travel = Command::Travel { url: entry.to.url.clone(), state: entry.state };
                        state.at = to;
                        self.session.command(travel, Instant::now());
                    }
                    Update::Reload(_) => {
                        let Some(now) = state.past.get(state.at) else { continue };
                        let to = Navigation { cache_mode: lean_net::CacheMode::NoCache, ..now.to.clone() };
                        self.ask(to, now.inline.clone(), Step::Same);
                    }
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
                    Update::Fullscreen(ask) => self.mail.news(News::Fullscreen(self.number, ask)),
                    Update::FullscreenName(name) => self.mail.news(News::FullscreenName(name)),
                    Update::Files { ask, multiple } => self.mail.news(News::Files(ask, multiple)),
                    Update::Save(what) => self.mail.news(News::Save(what)),
                    Update::Clipboard(text) => self.mail.news(News::Clipboard(text)),
                    Update::Console(text) => self.mail.news(News::Console(text)),
                    _ => {}
                }
            }
        }
        self.session.take_exit().map(|back| self.mail.news(News::Out(back)));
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
        self.session.show_bars((to.0 != x, to.1 != y), Instant::now());
        self.scroll_to(to.0, to.1);
        self.session.scroll() != (x, y)
    }

    /// Records the document if anything looks different, and sends that. What
    /// has only been scrolled within the recorded part is sent as it is.
    fn paint(&mut self) {
        let mut overlay = self.session.overlay();
        // The page draws them over the frame, so they can fade without it.
        let (dx, dy) = self.session.scroll();
        let still = |b: Bar| if b.fixed { b } else { b.moved(-dx, -dy) };
        let bars = std::mem::take(&mut overlay.bars).into_iter().map(still).collect();
        self.paint_with(overlay);
        // After the picture, so that both are seen at once.
        self.mail.set_bars(bars);
    }

    fn paint_with(&mut self, mut overlay: Overlay) {
        if !self.focused {
            // With `autofocus`, for example.
            (overlay.caret, overlay.ring) = (None, None);
        }
        let (scroll, generation) = (self.session.scroll(), self.session.generation());
        let v = self.session.viewport();
        let size = (v.width, v.height);
        let window = Rect::new(scroll.0, scroll.1, v.width, v.height);
        let framed = self.session.has_framed() && !self.session.take_framed().is_empty();
        let drawn = self.session.has_drawn() && !self.session.take_canvas_damage().is_empty() || framed;
        let old = &self.painted;
        let moved = old.scroll != scroll;
        let known = !drawn && (old.generation, old.size) == (generation, size) && old.overlay == overlay;
        if let Some(p) = old.picture.as_ref().filter(|_| known) {
            if !moved {
                return;
            }
            let has = |a: &Rect| a.x == window.x && a.y <= window.y && a.bottom() >= window.bottom();
            if !old.bound && has(&old.area) {
                let at = Point::new(window.x - old.area.x, window.y - old.area.y);
                self.mail.show(Picture { at, ..p.clone() });
                self.painted.scroll = scroll;
                return;
            }
        }
        let bound = overlay.fixed || !self.session.fixed_boxes().is_empty();
        let assets = old.picture.as_ref().map(|p| p.assets.clone()).unwrap_or_default();
        let session = &self.session;
        let recorded = session.paint(|layout, fonts, images| {
            let bound = bound || !layout.sticky_boxes(fonts, window).is_empty();
            let area = if bound {
                window
            } else {
                let end = layout.content_size().height.max(window.bottom());
                let top = (window.y - v.height).max(0.0);
                Rect::new(window.x, top, v.width, (window.bottom() + v.height).min(end) - top)
            };
            let mut list = layout.display_list(fonts, area);
            session.nest_frames(&mut list);
            let (dx, dy) = if overlay.fixed { (0.0, 0.0) } else { (area.x, area.y) };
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
                let [red, green, blue, alpha] = overlay.caret_ink;
                list.fill_rect(at(r), Color::rgba(red, green, blue, alpha));
            }
            for r in &overlay.composed {
                let [red, green, blue] = overlay.ink;
                list.fill_rect(at(r), Color::rgb(red, green, blue));
            }
            list.shrink_to_fit();
            let assets = RasterAssets::like(&assets, &list, fonts, images);
            (list, assets, area, bound)
        });
        let Some((list, assets, area, bound)) = recorded else { return };
        let old = self.painted.picture.take();
        // A page that changes all the time may still look the same.
        let same = old.filter(|p| !drawn && self.painted.area == area && list.changed_area(&p.list).is_none());
        let still = same.is_some() && !moved;
        let at = Point::new(window.x - area.x, window.y - area.y);
        let picture = same.unwrap_or_else(|| Picture { list: Arc::new(list), assets, at });
        let picture = Picture { at, ..picture };
        if !still {
            self.mail.show(picture.clone());
        }
        self.painted = Painted { picture: Some(picture), area, bound, size, generation, scroll, overlay };
    }
}
