//! A frame: a page and the browser around it in one, on a thread of its own or
//! as a guest ([`Near`]) on that of the document around it.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use lean_net::Client;
use lean_paint::{Color, Point, RasterAssets, Rect};

use super::{Inline, Mailbox, News, Order, Picture, Seat, Status, Step, Target, Wish, ACTIVATION};
use crate::bars::Bar;
use crate::controls::PlayerControls;
use crate::download::{Offer, Save};
use crate::engine::Js;
use crate::options::Viewport;
use crate::page::PageError;
use crate::security::{Embedding, Origin, PageSecurity};
use crate::session::{Arrived, Command, FullscreenAnswer, Key, Mods, MouseKind, Navigation, Overlay, PageSession, Reply, SessionOptions, Update};

mod far;
pub(crate) use far::{drop_homes, hear, near, spots, write_acts};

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

impl Handed {
    pub(super) fn split(self) -> (Birth, State, Next) {
        (self.birth, self.state, Next::Page(self.target, Box::new(self.arrived)))
    }
}

/// What became of the request for a document.
pub(super) type Outcome = Result<Reply, PageError>;

/// What follows a document.
pub(super) enum Next {
    /// Another one that has begun to arrive, and is in the history already.
    Page(Target, Box<Arrived>),
    /// Nothing, as it could not be loaded.
    Rest,
}

/// Where a frame is led. What it shows stays there until the answer comes, and
/// also afterwards if that is nothing to be shown.
struct Going {
    target: Target,
    /// The request was sent.
    sent: bool,
}

/// Shows one document after the other until the frame ends, or until one goes
/// to the engine of the document around it.
pub(super) fn live(birth: Birth, mut state: State, first: Target) {
    state.lead(first);
    live_on(birth, state, Next::Rest);
}

/// The same in the process of a far frame, for a document that is here.
pub(super) fn live_from(birth: Birth, size: Viewport, target: Target, arrived: Arrived) {
    let mut state = State { size: Some(size), ..State::default() };
    state.begin(&target);
    birth.keep(&mut state);
    live_on(birth, state, Next::Page(target, Box::new(arrived)));
}

/// The same from the middle.
pub(super) fn live_on(birth: Birth, mut state: State, mut next: Next) {
    loop {
        let (target, arrived) = match next {
            Next::Page(target, arrived) => (target, *arrived),
            Next::Rest => match birth.rest(&mut state) {
                Some((target, arrived)) => {
                    state.begin(&target);
                    birth.keep(&mut state);
                    (target, *arrived)
                }
                None => return,
            },
        };
        if let Some(far) = arrived.far() {
            next = match birth.stand_in(&mut state, target, far) {
                Some(next) => next,
                None => return,
            };
            continue;
        }
        if birth.around.takes(arrived.security().origin()) {
            let mail = birth.mail.clone();
            return mail.hand(Handed { birth, state, target, arrived });
        }
        // Only the first one can come before its size.
        let patience = if state.size.is_some() { Duration::ZERO } else { SIZE_PATIENCE };
        if let Some(size) = birth.mail.await_size(Instant::now() + patience) {
            state.size = Some(size);
        }
        let Some(mut page) = birth.open(arrived, target, &state, None) else { return };
        let after = loop {
            match page.step(&birth, &mut state) {
                Ok(until) => page.mail.sleep(until),
                Err(after) => break after,
            }
        };
        next = match page.close(after, &birth, &mut state) {
            Some(next) => next,
            None => return,
        };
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
    /// `None` if the frame has ended.
    pub next: Option<Next>,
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
        birth.keep(&mut state);
        let arrived = birth.inline(&target);
        Near { birth, state, arrived: Some((arrived, target)), adopts: false, page: None, until: None }
    }

    /// For an empty document that script of the one around it has filled. It was
    /// loaded, and has the policies `page`.
    pub fn adopt(birth: Birth, target: Target, page: Arc<PageSecurity>) -> Near {
        let mut state = State { loads: 1, ..State::default() };
        state.begin(&target);
        birth.keep(&mut state);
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
        let after = match page.step(&self.birth, &mut self.state) {
            Ok(until) => {
                self.until = until;
                return Ok(self);
            }
            Err(after) => after,
        };
        let page = self.page.take();
        let next = page.and_then(|p| p.close(after, &self.birth, &mut self.state));
        match next {
            Some(Next::Page(target, arrived)) if arrived.far().is_none() && self.birth.around.takes(arrived.security().origin()) => {
                (self.arrived, self.adopts, self.until) = (Some((*arrived, target)), false, None);
                // At once, as nobody rings for it.
                self.step(js)
            }
            next => Err(Leave { birth: self.birth, state: self.state, next }),
        }
    }

    /// Ends the document. It has a moment for its last script.
    pub fn close(mut self) {
        if let Some(page) = self.page {
            page.close(After::End, &self.birth, &mut self.state);
        }
    }
}

/// What stays from one document to the next.
pub(super) struct State {
    size: Option<Viewport>,
    embedder_dark: bool,
    shown: bool,
    visible: bool,
    loads: u32,
    /// See [`Status::settled`].
    settled: bool,
    going: Option<Going>,
    /// The documents that were here, and which of them is.
    past: Vec<Entry>,
    at: usize,
    /// What `inline` of the current entry is. The others are with the group,
    /// see [`State::kept`],
    inline: Option<Arc<Inline>>,
    /// but for those that it has not been told of yet.
    left: Vec<Arc<Inline>>,
    /// The number of the next document.
    next: u32,
    /// How many entries there were.
    entries: u64,
}

/// Most entries of the history of a frame.
const MAX_PAST: usize = 50;

/// An entry in the history of a frame.
struct Entry {
    /// No other entry of the frame ever has the same, see [`Step::To`].
    number: u64,
    to: Navigation,
    /// It is gone if there was no room for it, see [`Group::keep`].
    ///
    /// [`Group::keep`]: super::Group::keep
    inline: Option<Weak<Inline>>,
    /// See [`Target::maker`].
    maker: Option<Arc<PageSecurity>>,
    /// The document that it belongs to, by number, and which one of its
    /// entries it is. Entries of a document that is gone load it again.
    document: u32,
    state: u32,
}

impl State {
    /// The frame is to show something else than what it shows, or was about to.
    fn lead(&mut self, mut target: Target) {
        target.embedding.replace = target.step == Step::Same;
        self.going = Some(Going { target, sent: false });
        self.settled = false;
    }

    /// Where the entry with a number is, if it is still in the history.
    fn place(&self, number: u64) -> Option<usize> {
        self.past.iter().position(|e| e.number == number)
    }

    /// Whether there is still what a target leads to. A document may change the
    /// history at any time, and what is not there any more is no place to go to.
    fn has(&self, target: &Target) -> bool {
        !matches!(target.step, Step::To(number) if self.place(number).is_none())
    }

    /// What leads to another entry, if it is still there. Nothing is sent twice.
    fn back(&self, by: i32, embedding: &Embedding) -> Option<Target> {
        let at = usize::try_from(self.at as i64 + i64::from(by)).ok()?;
        let entry = self.past.get(at).filter(|_| by != 0)?;
        let inline = match &entry.inline {
            Some(kept) => Some(kept.upgrade()?),
            None => None,
        };
        let embedding = match entry.maker.as_ref().filter(|_| inline.is_some()) {
            Some(maker) => embedding.clone().made_by(maker, None),
            None => embedding.clone(),
        };
        let to = Navigation { post: None, ..entry.to.clone() };
        Some(Target { to, inline, maker: entry.maker.clone(), step: Step::To(entry.number), embedding })
    }

    /// Another document begins.
    fn begin(&mut self, target: &Target) {
        self.next += 1;
        if let Step::To(number) = target.step {
            self.at = self.place(number).unwrap_or(self.at);
        }
        let (to, inline, maker) = (target.to.clone(), target.inline.clone(), target.maker.clone());
        self.note(to, inline, maker, self.next, 0, target.step != Step::New);
    }

    /// There is another entry, after the current one or instead of it.
    fn note(&mut self, to: Navigation, inline: Option<Arc<Inline>>, maker: Option<Arc<PageSecurity>>, document: u32, state: u32, replace: bool) {
        self.entries += 1;
        let entry = Entry { number: self.entries, to, inline: inline.as_ref().map(Arc::downgrade), maker, document, state };
        self.left.extend(std::mem::replace(&mut self.inline, inline));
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

    /// The documents that were in the page and can be shown again, but for the
    /// one that is shown now: the closest first, each of them once.
    fn kept(&self) -> Vec<Arc<Inline>> {
        let mut order: Vec<usize> = (0..self.past.len()).collect();
        order.sort_by_key(|i| i.abs_diff(self.at));
        let mut kept: Vec<Arc<Inline>> = Vec::new();
        for inline in order.into_iter().filter_map(|i| self.past[i].inline.as_ref()?.upgrade()) {
            // Entries of one document have the same.
            if !self.inline.iter().chain(&kept).any(|k| Arc::ptr_eq(k, &inline)) {
                kept.push(inline);
            }
        }
        kept
    }
}

impl Default for State {
    fn default() -> Self {
        State { size: None, embedder_dark: false, shown: true, visible: true, loads: 0, settled: false, going: None, past: Vec::new(), at: 0, inline: None, left: Vec::new(), next: 0, entries: 0 }
    }
}

/// What was recorded last.
#[derive(Default)]
struct Painted {
    embedder_dark: bool,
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
                let reply = Arrived::fetch_for(&self.client, &target.to, self.options.clone(), embedding, cancel);
                self.mail.end_request();
                reply
            }
        }
    }

    /// Looks after the request for the document that follows the one that is
    /// shown. Returns what became of it.
    fn pursue(&self, state: &mut State) -> Option<(Target, Outcome)> {
        if state.going.as_ref().is_some_and(|g| !state.has(&g.target)) {
            self.mail.give_up();
            return Some((state.going.take()?.target, Ok(Reply::Nothing)));
        }
        let going = state.going.as_mut()?;
        let outcome = if going.target.inline.is_some() {
            self.mail.give_up();
            Ok(Reply::Page(Box::new(self.inline(&going.target))))
        } else if going.sent {
            self.mail.take_answer()?
        } else {
            let (number, cancel) = self.mail.ask()?;
            going.sent = true;
            let errand = Errand { mail: self.mail.clone(), number, outcome: None };
            let (client, options) = (self.client.clone(), self.options.clone());
            let (to, embedding) = (going.target.to.clone(), going.target.embedding.clone());
            let run = move || errand.done(Arrived::fetch_for(&client, &to, options, Some(&embedding), cancel));
            let thread = std::thread::Builder::new().name("frame request".into());
            // If there is no thread, the errand is dropped, and that is the answer.
            drop(thread.spawn(lean_sys::same_job(run)));
            return None;
        };
        Some((state.going.take()?.target, outcome))
    }

    /// Passes on what is no page. Returns whether the frame is empty now.
    fn note(&self, outcome: Outcome) -> bool {
        match outcome {
            // A picture that Leanium cannot draw is not offered as a file either,
            // and the frame has loaded. The others are documents.
            Ok(Reply::File(file)) if file.is_picture() => return true,
            Ok(Reply::File(file)) => self.mail.news(News::Save(Save::Take(Offer::from(*file)))),
            Ok(_) => {}
            Err(error) => {
                let stays = matches!(error, PageError::Unsaved { .. });
                let what = if stays { "stays as it is" } else { "shows nothing" };
                self.mail.news(News::Console(format!("Warn: a frame {what}: {error}")));
                return !stays;
            }
        }
        false
    }

    /// Hands what the history holds to the group: it may be more than one page
    /// has room for in all of its frames.
    fn keep(&self, state: &mut State) {
        let shown = state.inline.as_ref().map_or(0, |i| i.bytes());
        self.seat.group.keep(self.seat.me, &self.mail, shown, state.kept());
        state.left.clear();
    }

    /// The frame shows nothing, as that could not be loaded.
    fn fail(&self) {
        self.mail.clear();
        self.seat.group.fail(self.seat.me, &self.mail);
    }

    /// Begins to show a document, in an engine of its own or as a guest.
    fn open(&self, mut arrived: Arrived, target: Target, state: &State, host: Option<(&Js, bool)>) -> Option<Page> {
        if host.is_some() && !self.around.takes(arrived.security().origin()) {
            return None;
        }
        let mail = self.mail.clone();
        if mail.is_ended() {
            return None;
        }
        if let Some(size) = state.size {
            arrived.set_viewport(size);
        }
        let fragment = target.to.url.split_once('#').map(|(_, f)| f.to_owned());
        // Its scripts may ask for something right away.
        let number = DOCUMENTS.fetch_add(1, Ordering::Relaxed);
        mail.set_document(number);
        let seat = Seat { document: number, ..self.seat.clone() };
        arrived.sit(seat.clone());
        let session = match host {
            Some((js, adopts)) => PageSession::open_guest(arrived, fragment.as_deref(), state.visible, js, adopts),
            None => PageSession::open_whole(arrived, fragment.as_deref(), state.visible, &mail.cancel),
        };
        let Some(mut session) = session else {
            mail.set_document(0);
            return None;
        };
        let poke = mail.clone();
        session.set_waker(Arc::new(move || poke.poke()));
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
            rolled: None,
            weighed: false,
            held: false,
            posted: target.to.post.is_some(),
            seat,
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

    /// Nothing is shown. Waits for a page.
    fn rest(&self, state: &mut State) -> Option<(Target, Box<Arrived>)> {
        loop {
            if let Some(Going { target, .. }) = state.going.take() {
                let outcome = if state.has(&target) { self.fetch(&target) } else { Ok(Reply::Nothing) };
                match outcome {
                    _ if self.mail.is_ended() => return None,
                    // Nobody sees this one.
                    _ if self.mail.is_led() => {}
                    Ok(Reply::Page(arrived)) => return Some((target, arrived)),
                    other => {
                        if self.note(other) {
                            state.begin(&target);
                            self.fail();
                            self.keep(state);
                            state.loads += 1;
                        }
                        state.settled = true;
                    }
                }
            }
            if !self.mail.is_waiting() {
                self.mail.set_status(Status { loads: state.loads, settled: state.settled, ..Status::default() });
                self.seat.group.set_bytes(self.seat.me, 0);
                self.mail.sleep(None);
            }
            self.mail.wake_up();
            if self.mail.is_ended() {
                return None;
            }
            while let Some(order) = self.mail.next() {
                match order {
                    Order::Go(target) => state.lead(*target),
                    Order::Size(size) => state.size = Some(size),
                    Order::EmbedderDark(on) => state.embedder_dark = on,
                    Order::Shown(on) => state.shown = on,
                    Order::Visible(on) => state.visible = on,
                    // Nothing here has a use for it.
                    Order::Turn(turn) => self.mail.news(News::Kept(turn, false)),
                    _ => {}
                }
            }
        }
    }
}

/// A request on a thread of its own. It answers in any case.
struct Errand {
    mail: Arc<Mailbox>,
    number: u64,
    outcome: Option<Outcome>,
}

impl Errand {
    fn done(mut self, outcome: Outcome) {
        self.outcome = Some(outcome);
    }
}

impl Drop for Errand {
    fn drop(&mut self) {
        let lost = || Err(PageError::Fetch { url: String::new(), message: "the request was lost".into() });
        self.mail.answer(self.number, self.outcome.take().unwrap_or_else(lost));
    }
}

/// The numbers of documents.
/// Movements of the wheel closer than this belong together.
const GESTURE: Duration = Duration::from_millis(200);

static DOCUMENTS: AtomicU64 = AtomicU64::new(1);

enum After {
    End,
    Page(Target, Box<Arrived>),
    /// The next one could not be loaded.
    Fail(Target),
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
    /// When the wheel was last left to it, and whether it scrolled then.
    rolled: Option<(Instant, bool)>,
    weighed: bool,
    held: bool,
    posted: bool,
    seat: Seat,
    /// When the next picture is due.
    frame_at: Instant,
}

impl Page {
    /// Ends the document. Returns what follows it, `None` if the frame ends too.
    fn close(self, after: After, birth: &Birth, state: &mut State) -> Option<Next> {
        if self.session.has_screen() {
            self.mail.news(News::Fullscreen(self.number, None));
        }
        // If the frame goes as well, the document around it says so.
        if !matches!(after, After::End) && self.seat.group.takes_world(self.seat.me) {
            self.mail.news(News::Extension(Box::new(crate::session::FrameSaid::gone(self.seat.me))));
        }
        self.mail.set_document(0);
        self.mail.set_places(Vec::new());
        self.session.close();
        match after {
            After::End => None,
            After::Page(target, arrived) => {
                state.begin(&target);
                birth.keep(state);
                Some(Next::Page(target, arrived))
            }
            After::Fail(target) => {
                state.begin(&target);
                state.loads += 1;
                birth.fail();
                birth.keep(state);
                Some(Next::Rest)
            }
        }
    }

    /// The frame is led elsewhere, by whomever. Leaving begins now for what is
    /// not in the frame alone: it does not fill the screen any more.
    fn lead(&mut self, target: Target, state: &mut State) {
        if self.session.has_screen() {
            self.mail.news(News::Fullscreen(self.number, None));
            self.session.leave_screen();
        }
        state.lead(target);
    }

    /// Wants to show something else. The document around has the last word: its
    /// element and policies may be others by now.
    fn ask(&self, to: Navigation, inline: Option<Arc<Inline>>, maker: Option<Arc<PageSecurity>>, step: Step) {
        self.seat.group.ask(self.seat.me, Wish { to, inline, maker, step, at: self.seat.group.tick(), by: Some(self.number) });
    }

    /// Does what is due. Returns when there is more to do, or what comes after
    /// this document.
    fn step(&mut self, birth: &Birth, state: &mut State) -> Result<Option<Instant>, After> {
        if self.mail.is_ended() {
            return Err(After::End);
        }
        let now = Instant::now();
        while let Some(order) = self.mail.next() {
            self.obey(order, state, now);
        }
        match birth.pursue(state) {
            None => {}
            Some((target, Ok(Reply::Page(arrived)))) => return Err(After::Page(target, arrived)),
            Some((target, other)) => {
                if birth.note(other) {
                    return Err(After::Fail(target));
                }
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
        self.follow(birth, state);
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
            self.paint(state.embedder_dark);
        }
        // While it is being left, nobody hears that it was loaded; if it stays
        // after all, they do then.
        let going = state.going.is_some();
        if self.loaded.is_none() && !going && self.session.is_loaded() {
            self.loaded = Some(Instant::now());
            state.loads += 1;
        }
        (self.status.loads, self.status.settled) = (state.loads, state.settled);
        let busy = self.is_busy(paints, now) || blocked;
        self.tell(busy || going);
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
            held: self.posted || (self.held && !self.session.is_frozen()),
            frozen: self.session.is_frozen(),
            ..self.status
        };
        self.mail.set_status(self.status);
    }

    fn set_shown(&mut self, on: bool) {
        self.shown = on;
        self.session.set_parked(!on);
    }

    fn obey(&mut self, order: Order, state: &mut State, now: Instant) {
        self.weighed = false;
        match order {
            Order::Login(document, command) => {
                if document == self.number && self.focused && state.going.is_none() && !self.mail.is_led() {
                    self.session.command(command, now);
                }
            }
            Order::Permission(..) => {} // Resolved by Mailbox::next.
            Order::Command(command) => {
                self.focused |= matches!(command, Command::Mouse { kind: MouseKind::Down(_), .. } | Command::Key { down: true, .. } | Command::Paste { .. });
                self.session.hold_keyboard(self.focused);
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
            Order::EmbedderDark(on) => state.embedder_dark = on,
            Order::DarkMode(on) => self.session.command(Command::DarkMode(on), now),
            Order::Covered(on) => self.session.command(Command::Covered(on), now),
            Order::Shown(on) => {
                state.shown = on;
                self.set_shown(on);
            }
            Order::ForPrint(done) => {
                if !self.session.is_frozen() {
                    self.session.hurry();
                    self.session.refresh();
                    self.paint(state.embedder_dark);
                }
                let _ = done.send(());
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
            Order::Freeze => {
                self.session.command(Command::Freeze, now);
                self.held = !self.session.is_frozen();
            }
            Order::Relieve(pressure) => {
                crate::relieve(pressure, None, Some(&mut self.session));
            }
            Order::Turn(turn) => self.session.set_turn(turn),
            Order::Focus(back) => {
                self.focused = true;
                self.session.hold_keyboard(true);
                self.session.enter(back);
            }
            Order::Take => {
                self.focused = true;
                self.session.hold_keyboard(true);
                self.session.take_keyboard();
            }
            Order::Blur => {
                self.focused = false;
                self.session.hold_keyboard(false);
                self.session.unfocus();
            }
            Order::Go(target) => self.lead(*target, state),
        }
    }

    /// Does what the page wants from its browser.
    fn follow(&mut self, birth: &Birth, state: &mut State) {
        // Scrolling can lead to more.
        for _ in 0..10 {
            let updates = self.session.take_updates();
            if updates.is_empty() {
                break;
            }
            for update in updates {
                match update {
                    Update::ScrollTo(x, y) => self.scroll_to(x, y),
                    // At its end it is for what is around the frame, which cannot know
                    // that beforehand: the wheel may have been for a frame in this one.
                    Update::WheelDefault { delta, notched } => self.roll(0, delta, notched),
                    Update::WheelBack { turn, delta, notched } => self.roll(turn, delta, notched),
                    Update::Kept(turn, stays) => self.mail.news(News::Kept(turn, stays)),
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
                        self.ask(to, None, None, if replace { Step::Same } else { Step::New });
                    }
                    Update::SameDocument { url, state: number, push } => {
                        let Some(now) = state.past.get(state.at) else { continue };
                        let mut to = Navigation { url, ..now.to.clone() };
                        if let Some(by) = &mut to.initiator {
                            by.rewritten |= by.origin != *self.session.security().origin();
                        }
                        let (inline, maker) = (state.inline.clone(), now.maker.clone());
                        state.note(to, inline, maker, state.next, number, !push);
                        birth.keep(state);
                    }
                    Update::Travel(by) => {
                        let to = state.at as i64 + i64::from(by);
                        let at = usize::try_from(to).ok();
                        let Some((to, entry)) = at.and_then(|i| Some((i, state.past.get(i)?))) else {
                            // As far as it goes here, and the rest elsewhere.
                            let beyond = if to < 0 { to } else { to - state.past.len() as i64 + 1 };
                            self.mail.news(News::Travel(i32::try_from(beyond).unwrap_or(by)));
                            continue;
                        };
                        let inline = entry.inline.as_ref().map(Weak::upgrade);
                        if entry.document != state.next && matches!(inline, Some(None)) {
                            self.mail.news(News::Console("Warn: a frame stays as it is: what was there before took too much room to be kept".into()));
                            continue;
                        }
                        if entry.document != state.next {
                            // Nothing is sent twice.
                            let target = Navigation { post: None, ..entry.to.clone() };
                            self.ask(target, inline.flatten(), entry.maker.clone(), Step::To(entry.number));
                            continue;
                        }
                        let travel = Command::Travel { url: entry.to.url.clone(), state: entry.state };
                        state.at = to;
                        self.session.command(travel, Instant::now());
                    }
                    Update::Reload(_) => {
                        let Some(now) = state.past.get(state.at) else { continue };
                        let to = Navigation { cache_mode: lean_net::CacheMode::NoCache, ..now.to.clone() };
                        self.ask(to, state.inline.clone(), now.maker.clone(), Step::Same);
                    }
                    Update::Hover { cursor, link } => self.mail.news(News::Hover(cursor, link)),
                    Update::LoginField(field) => {
                        let (dx, dy) = self.session.scroll();
                        self.mail.news(News::Login(self.number, field.map(|mut f| {
                            if !f.fixed {
                                f.rect.x -= dx;
                                f.rect.y -= dy;
                            }
                            f
                        })));
                    }
                    Update::Popup(popup) => {
                        let (dx, dy) = self.session.scroll();
                        self.mail.news(News::Popup(popup.map(|mut p| {
                            if !p.fixed {
                                p.rect = Rect::new(p.rect.x - dx, p.rect.y - dy, p.rect.width, p.rect.height);
                            }
                            p
                        })));
                    }
                    Update::Menu(menu) => self.mail.news(News::Menu(menu)),
                    Update::Fullscreen(Some(ask)) if state.going.is_some() => {
                        let answer = FullscreenAnswer::Refused(ask.number);
                        self.session.command(Command::Fullscreen(answer), Instant::now());
                    }
                    Update::Fullscreen(ask) => self.mail.news(News::Fullscreen(self.number, ask)),
                    Update::FullscreenName(name) => self.mail.news(News::FullscreenName(name)),
                    Update::Files { ask, multiple, folder } => self.mail.news(News::Files(ask, multiple, folder)),
                    Update::Permission(wish) => self.mail.news(News::Permission(self.number, wish)),
                    Update::Save(what) => self.mail.news(News::Save(what)),
                    Update::Clipboard(text) => self.mail.news(News::Clipboard(text)),
                    Update::Copied(both) => self.mail.news(News::Copied(both)),
                    Update::Console(text) => self.mail.news(News::Console(text)),
                    Update::ExtensionIn(said) => self.mail.news(News::Extension(said)),
                    Update::Found(found) => self.mail.news(News::Found(found)),
                    // As for a tab: it takes a click or a key in this frame.
                    Update::Outside { to, origin } => {
                        if self.touched.take().is_some_and(|at| at.elapsed() < ACTIVATION) {
                            self.mail.news(News::Outside(to, origin));
                        }
                    }
                    Update::Drag(start) => self.mail.news(News::Drag(start)),
                    Update::DragTold { effect, dropped } => self.mail.news(News::DragTold(effect, dropped)),
                    _ => {}
                }
            }
        }
        self.session.take_exit().map(|(turn, back)| self.mail.news(News::Out(turn, back)));
    }

    /// Scrolls with the wheel of this number (0: it has none), or leaves it to what is around the frame.
    fn roll(&mut self, turn: u64, delta: (f32, f32), notched: bool) {
        let (now, before) = (Instant::now(), self.session.scroll());
        self.session.show_bars((delta.0 != 0.0, delta.1 != 0.0), now);
        self.scroll_to(before.0 + delta.0, before.1 + delta.1);
        // One movement stays with what it began to scroll, also at its end.
        let begun = self.rolled.filter(|r| now.saturating_duration_since(r.0) < GESTURE).map(|r| r.1);
        let own = begun.unwrap_or_else(|| self.session.scroll() != before);
        self.rolled = Some((now, own));
        if !own {
            self.mail.news(News::Wheel(turn, delta, notched));
        }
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
    fn paint(&mut self, embedder_dark: bool) {
        // Before the picture, which leaves room for them.
        let places = self.session.far_places();
        let has_far = !places.is_empty();
        self.mail.set_places(places);
        let mut overlay = self.session.overlay();
        // The page draws them over the frame, so they can fade without it.
        let (dx, dy) = self.session.scroll();
        let still = |b: Bar| if b.fixed { b } else { b.moved(-dx, -dy) };
        let bars = std::mem::take(&mut overlay.bars).into_iter().map(still).collect();
        // Neither do these need another picture.
        let still = |r: Rect| Rect::new(r.x - dx, r.y - dy, r.width, r.height);
        let found = [&mut overlay.found, &mut overlay.found_now].map(|all| std::mem::take(all).into_iter().map(still).collect());
        // These the same, which would else be painted again as the time goes on.
        let area = Rect::new(0.0, 0.0, self.session.viewport().width, self.session.viewport().height);
        let still = |p: PlayerControls| if p.fixed { PlayerControls { fixed: false, ..p } } else { p.moved(-dx, -dy) };
        let players = std::mem::take(&mut overlay.players).into_iter().map(still).filter(|p| p.is_within(&area)).collect();
        self.paint_with(overlay, has_far, embedder_dark);
        self.mail.set_players(players);
        self.mail.set_found(found);
        // After the picture, so that both are seen at once.
        self.mail.set_bars(bars);
    }

    fn paint_with(&mut self, mut overlay: Overlay, has_far: bool, embedder_dark: bool) {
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
        let known = !drawn && old.embedder_dark == embedder_dark && (old.generation, old.size) == (generation, size) && old.overlay == overlay;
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
            let draw = |white: bool| {
                let mut list = layout.frame_display_list(fonts, area, embedder_dark);
                if white {
                    session.nest_frames_on_white(&mut list);
                } else {
                    session.nest_frames(&mut list);
                }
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
                list
            };
            let list = draw(false);
            let white = has_far.then(|| Arc::new(draw(true)));
            let assets = RasterAssets::like(&assets, &list, fonts, images);
            (list, white, assets, area, bound)
        });
        let Some((list, white, assets, area, bound)) = recorded else { return };
        let old = self.painted.picture.take();
        // A page that changes all the time may still look the same.
        let same = old.filter(|p| !drawn && self.painted.area == area && white.is_some() == p.white.is_some() && list.changed_area(&p.list).is_none());
        let still = same.is_some() && !moved;
        let at = Point::new(window.x - area.x, window.y - area.y);
        let picture = same.unwrap_or_else(|| Picture { list: Arc::new(list), assets, at, white, placeholder: false });
        let picture = Picture { at, ..picture };
        if !still {
            self.mail.show(picture.clone());
        }
        self.painted = Painted { embedder_dark, picture: Some(picture), area, bound, size, generation, scroll, overlay };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(step: Step) -> Target {
        let page = PageSecurity::new(&lean_style::Url::parse("http://a.test/").unwrap(), &[], None);
        Target { to: Navigation::to("http://a.test/"), inline: None, maker: None, step, embedding: crate::security::Embedding::new(&page, None) }
    }

    #[test]
    fn only_a_replacement_tells_the_broker_to_replace() {
        let mut state = State::default();
        for step in [Step::Same, Step::New, Step::To(1)] {
            state.lead(target(step));
            assert_eq!(state.going.as_ref().unwrap().target.embedding.replace, step == Step::Same);
        }
    }

    /// A place in the history is that of an entry, not of a number of steps.
    #[test]
    fn an_entry_is_itself() {
        let mut state = State::default();
        for _ in 0..3 {
            state.begin(&target(Step::New));
        }
        let [first, second, last] = [0, 1, 2].map(|i| target(Step::To(state.past[i].number)));
        state.begin(&first);
        assert_eq!((state.at, state.past.len()), (0, 3));
        assert!(state.has(&second) && state.has(&last) && !state.has(&first), "the first was loaded again");
        // As with `pushState`: it is where the second was.
        state.note(Navigation::to("http://a.test/pushed"), None, None, state.next, 1, false);
        assert_eq!((state.at, state.past.len()), (1, 2));
        assert!(!state.has(&second) && !state.has(&last) && state.has(&target(Step::New)));
        state.begin(&second);
        assert_eq!((state.at, state.past.len()), (1, 2));
    }

    /// What is not shown is only there as long as the group keeps it. The one that
    /// is shown stays.
    #[test]
    fn old_blobs_are_let_go() {
        let mut state = State::default();
        let url = lean_style::Url::parse("blob:http://a.test/1").unwrap();
        for bytes in [30, 40, 50, 1000] {
            let data = lean_js::BlobData { bytes: vec![0; bytes], ..Default::default() };
            let inline = Some(Arc::new(Inline::Blob(url.clone(), Arc::new(data))));
            state.begin(&Target { inline: inline.clone(), ..target(Step::New) });
            // As with a fragment: this costs nothing more.
            state.note(Navigation::to(url.as_str()), inline, None, state.next, 1, false);
        }
        let bytes = |kept: &[Arc<Inline>]| kept.iter().map(|i| i.bytes()).collect::<Vec<_>>();
        let mut kept = state.kept();
        assert_eq!(bytes(&kept), [50, 40, 30]);
        state.left.clear();
        // The group has let go of the furthest one.
        kept.pop();
        assert_eq!(bytes(&state.kept()), [50, 40]);
        let there = |s: &State| s.past.iter().step_by(2).map(|e| e.inline.as_ref().unwrap().upgrade().is_some()).collect::<Vec<_>>();
        assert_eq!(there(&state), [false, true, true, true]);
        // Back at a smaller one, the large one is old.
        let back = Target { inline: Some(kept[0].clone()), ..target(Step::To(state.past[4].number)) };
        state.begin(&back);
        assert_eq!((state.at, bytes(&state.kept())), (4, vec![40, 1000]));
        drop((back, kept));
        state.left.clear();
        assert_eq!(state.inline.as_ref().map(|i| i.bytes()), Some(50));
        assert_eq!(there(&state), [false, false, true, false]);
    }
}
