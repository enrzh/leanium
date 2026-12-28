//! What a document and the thread of a frame in it tell each other.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use lean_ipc::far_frame::Place;
use lean_mem::MemoryPressure;
use lean_net::CancelHandle;
use lean_style::Cursor;

use lean_paint::{DisplayList, Point, RasterAssets, Rect};

use super::child::{Handed, Outcome};
use super::group::Group;
use lean_js::BlobData;
use lean_style::Url;

use crate::bars::Bar;
use crate::controls::PlayerControls;
use crate::download::Save;
use crate::options::Viewport;
use crate::security::{Embedding, PageSecurity};
use crate::session::{
    Cancel, Command, Found, FullscreenAsk, FullscreenName, Key, Menu, Mods, Navigation, Popup,
};

/// News kept until the document around takes them.
const MAX_NEWS: usize = 500;
/// Orders kept until the frame obeys. It may wait for a server.
const MAX_ORDERS: usize = 1000;

/// A document that is in the page.
#[derive(Debug)]
pub(crate) enum Inline {
    /// The value of `srcdoc`, and what references in it are relative to.
    Srcdoc(String, Url),
    /// What script has made a `blob:` URL for. Many frames may show it.
    Blob(Url, Arc<BlobData>),
}

impl Inline {
    /// What it takes, more or less.
    pub fn bytes(&self) -> usize {
        match self {
            Inline::Srcdoc(text, _) => text.len(),
            Inline::Blob(_, data) => data.bytes.len(),
        }
    }
}

/// What happens to the history of a frame when it shows something else.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Step {
    #[default]
    New,
    /// The current entry is replaced.
    Same,
    /// It goes to the entry with this number, which is not its place: the
    /// history may be another one by then.
    To(u64),
}

/// Where a frame is led, by itself or by others.
pub(crate) struct Wish {
    pub to: Navigation,
    pub inline: Option<Arc<Inline>>,
    /// See [`Target::maker`].
    pub maker: Option<Arc<PageSecurity>>,
    pub step: Step,
    /// When, see [`Group::tick`].
    pub at: u64,
    /// Which document of the frame wants it, if that is itself or one inside of
    /// it. With that document, the wish is gone too. `None` for others.
    pub by: Option<u64>,
}

/// What a frame is to show.
#[derive(Clone)]
pub(crate) struct Target {
    pub to: Navigation,
    /// The document, instead of what is at the URL.
    pub inline: Option<Arc<Inline>>,
    /// The document that has made `inline`, if that is not the one around the
    /// frame: a document has led itself to a `blob:` URL of its own. What is
    /// there has the origin and the policies of this one.
    pub maker: Option<Arc<PageSecurity>>,
    pub step: Step,
    /// With a maker, it is by that.
    pub embedding: Embedding,
}

/// What a frame is told.
pub(crate) enum Order {
    /// Input, and what else a page is told.
    Command(Command),
    Login(u64, Command),
    /// A permission reply belongs to one document, even across a queue drain.
    Permission(u64, u32, Option<String>),
    Size(Viewport),
    EmbedderDark(bool),
    /// Whether it is close to what the user sees.
    Shown(bool),
    /// Record a parked frame once without resuming its animations.
    ForPrint(std::sync::mpsc::Sender<()>),
    /// The tab went to the back or came to the front.
    Visible(bool),
    /// The window was covered or uncovered.
    Covered(bool),
    DarkMode(bool),
    Freeze,
    ReduceMotion(bool),
    /// It gives back what it can make again.
    Relieve(MemoryPressure),
    /// The number of the input that comes next, see `PageSession::set_turn`.
    Turn(u64),
    /// The keyboard comes with Tab, and whether backwards; or it leaves.
    Focus(bool),
    Blur,
    /// Script around the frame gives it the keyboard.
    Take,
    Go(Box<Target>),
}

/// What a frame tells once.
pub(crate) enum News {
    Hover(Cursor, Option<String>),
    /// In coordinates of its viewport.
    Popup(Option<Popup>),
    Login(u64, Option<crate::session::LoginField>),
    Menu(Box<Menu>),
    /// It wants files from the user: the number of the question, and whether it
    /// may be several, and a folder.
    Files(u64, bool, bool),
    /// The document with this number wants to fill the screen, or does not any
    /// more.
    Fullscreen(u64, Option<FullscreenAsk>),
    /// Another document in it does.
    FullscreenName(FullscreenName),
    /// The document with this number would like something, see
    /// [`Update::Permission`](crate::session::Update::Permission).
    Permission(u64, Box<crate::security::WantsPermission>),
    Clipboard(String),
    /// The same with markup.
    Copied(Box<(String, String)>),
    /// A key that nobody wanted.
    Key(Key, Mods),
    /// The keyboard leaves it with Tab, and whether backwards. With the number of that
    /// key, or 0.
    Out(u64, bool),
    /// See [`Update::Kept`](crate::session::Update::Kept).
    Kept(u64, bool),
    /// Nothing in it scrolls with the wheel of this number: the distance, and whether
    /// that has notches.
    Wheel(u64, (f32, f32), bool),
    /// So far beyond the ends of its history. In a frame of the page, that would be the
    /// history of the page.
    Travel(i32),
    /// A new tab.
    Open(Navigation),
    /// Something to be saved.
    Save(Save),
    Console(String),
    /// See [`Update::ExtensionIn`](crate::session::Update::ExtensionIn).
    Extension(Box<crate::session::FrameSaid>),
    /// What the user looks for. Only a far frame is asked.
    Found(Found),
    /// See [`Update::Outside`](crate::session::Update::Outside).
    Outside(Box<Navigation>, String),
    /// The user begins to drag something in it.
    Drag(Box<lean_ipc::drag::Start>),
    /// See [`Update::DragTold`](crate::session::Update::DragTold).
    DragTold(u8, bool),
}

/// How a frame is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Status {
    /// Documents that were loaded so far, those that failed included.
    pub loads: u32,
    /// What it was to show first came to nothing, so nobody waits for it.
    pub settled: bool,
    /// Something may still change soon.
    pub busy: bool,
    pub scroll: (f32, f32),
    pub most: (f32, f32),
    /// The wheel may be for something in it.
    pub wheel: bool,
    /// Its document has a layout, so that the above can be believed.
    pub laid: bool,
    pub editing: bool,
    /// It must not be thrown away.
    pub held: bool,
    /// The frame has stopped running scripts.
    pub frozen: bool,
}

/// What a frame looks like: the commands that paint a part of its document. The
/// page paints them where the frame is, so nobody copies any pixels.
#[derive(Clone)]
pub(crate) struct Picture {
    pub list: Arc<DisplayList>,
    pub assets: RasterAssets,
    /// The point of the list at the top left corner of the frame.
    pub at: Point,
    /// If another process has the document, `list` is only a black box. This is a
    /// white one: painted with both, the page shows what covers the frame.
    pub white: Option<Arc<DisplayList>>,
    /// The whole picture stands for a far frame, as opposed to containing one.
    pub placeholder: bool,
}

#[derive(Default)]
struct Box_ {
    orders: VecDeque<Order>,
    ended: bool,
    poked: bool,
    status: Status,
    news: Vec<News>,
    bars: Vec<Bar>,
    players: Vec<PlayerControls>,
    /// See [`Mailbox::found`].
    found: [Vec<Rect>; 2],
    /// See [`Mailbox::places`].
    places: Vec<Place>,
    picture: Option<Picture>,
    /// There was one, and now there is nothing to see.
    blank: bool,
    handed: Option<Box<Handed>>,
    near: bool,
    /// The number of the document that is there; no two in the process have the
    /// same. 0 for none.
    document: u64,
    /// Of the document that is under way.
    request: Option<CancelHandle>,
    /// The number of the last request that was sent beside a document, and
    /// whether its thread still runs.
    asked: u64,
    asking: bool,
    /// See [`Mailbox::far`].
    far: Option<u32>,
    /// What became of it.
    answer: Option<Outcome>,
}

/// What there is from a frame.
pub(crate) struct Parcel {
    pub status: Status,
    pub news: Vec<News>,
    pub picture: Option<Picture>,
    pub blank: bool,
    /// A document that belongs into the engine of the owner.
    pub handed: Option<Box<Handed>>,
}

/// Between the document `owner` and one of its frames.
pub(crate) struct Mailbox {
    state: Mutex<Box_>,
    wake: Condvar,
    /// There is something for the owner.
    full: AtomicBool,
    /// Ends the frame, also in the middle of a script or a request.
    pub cancel: Cancel,
    group: Arc<Group>,
    owner: u32,
}

impl Mailbox {
    pub fn new(group: Arc<Group>, owner: u32) -> Mailbox {
        let state = Box_ { status: Status { busy: true, ..Status::default() }, ..Box_::default() };
        Mailbox {
            state: Mutex::new(state),
            wake: Condvar::new(),
            full: AtomicBool::new(false),
            cancel: Cancel::default(),
            group,
            owner,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Box_> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // ----- the document around -----

    pub fn order(&self, order: Order) {
        let mut s = self.lock();
        // Only the last one of these counts,
        let same = |old: &Order| {
            matches!(
                (old, &order),
                (Order::Size(_), Order::Size(_))
                    | (Order::EmbedderDark(_), Order::EmbedderDark(_))
                    | (Order::Shown(_), Order::Shown(_))
                    | (Order::ReduceMotion(_), Order::ReduceMotion(_))
                    | (Order::Covered(_), Order::Covered(_))
                    | (Order::DarkMode(_), Order::DarkMode(_))
                    | (Order::Go(_), Order::Go(_))
            )
        };
        if let Some(i) = s.orders.iter().rposition(same) {
            s.orders.remove(i);
        }
        // and the last place of the pointer.
        let same = |old: &Order| match (old, &order) {
            (Order::Command(Command::Mouse { kind: a, .. }), Order::Command(Command::Mouse { kind: b, .. })) => {
                a == b && *a == crate::session::MouseKind::Move
            }
            _ => false,
        };
        if s.orders.back().is_some_and(same) {
            s.orders.pop_back();
        }
        if s.orders.len() >= MAX_ORDERS {
            // Of the others, there are only a few.
            let input = |o: &Order| !matches!(o, Order::Size(_) | Order::EmbedderDark(_) | Order::Shown(_) | Order::Visible(_) | Order::Covered(_) | Order::DarkMode(_) | Order::ReduceMotion(_) | Order::Go(_) | Order::Command(Command::Fullscreen(_)));
            if let Some(i) = s.orders.iter().position(input) {
                s.orders.remove(i);
            }
        }
        if matches!(order, Order::Go(_)) {
            if let Some(request) = &s.request {
                request.cancel();
            }
            s.status.settled = false;
        }
        s.orders.push_back(order);
        s.status.busy = true;
        drop(s);
        self.wake.notify_all();
    }

    /// Ends the frame.
    pub fn end(&self) {
        let rest = {
            let mut s = self.lock();
            s.ended = true;
            if let Some(request) = &s.request {
                request.cancel();
            }
            (s.handed.take(), s.answer.take())
        };
        // The first holds this mailbox.
        drop(rest);
        self.cancel.cancel();
        self.wake.notify_all();
    }

    pub fn is_full(&self) -> bool {
        self.full.load(Ordering::Acquire)
    }

    pub fn take(&self) -> Option<Parcel> {
        if !self.full.swap(false, Ordering::AcqRel) {
            return None;
        }
        let mut s = self.lock();
        let parcel = Parcel {
            status: s.status,
            news: std::mem::take(&mut s.news),
            picture: s.picture.take(),
            blank: std::mem::take(&mut s.blank),
            handed: s.handed.take(),
        };
        drop(s);
        if parcel.picture.is_some() {
            // It may paint the next one.
            self.wake.notify_all();
        }
        Some(parcel)
    }

    /// For the process of a far frame: what [`take`](Self::take) takes, one after
    /// the other.
    pub fn take_news(&self) -> Vec<News> {
        std::mem::take(&mut self.lock().news)
    }

    /// The same for the picture, and whether there is nothing to see any more.
    pub fn take_picture(&self) -> (Option<Picture>, bool) {
        let taken = {
            let mut s = self.lock();
            (s.picture.take(), std::mem::take(&mut s.blank))
        };
        if taken.0.is_some() {
            // It may paint the next one.
            self.wake.notify_all();
        }
        taken
    }

    /// The scrollbars in the frame, relative to it.
    pub fn bars(&self) -> Vec<Bar> {
        self.lock().bars.clone()
    }

    /// The controls of players in the frame, relative to it.
    pub fn players(&self) -> Vec<PlayerControls> {
        self.lock().players.clone()
    }

    /// What the user looks for: the matches in sight, and the one that he has gone to.
    pub fn found(&self) -> [Vec<Rect>; 2] {
        self.lock().found.clone()
    }

    /// Where the far frames in it are, relative to it, those in frames in it included.
    pub fn places(&self) -> Vec<Place> {
        self.lock().places.clone()
    }

    /// See [`places`](Self::places).
    pub fn set_places(&self, places: Vec<Place>) {
        if self.lock().places != places {
            self.tell(|s| s.places = places);
        }
    }

    /// The browser checks stand-ins in their own processes. A live local
    /// document must have acknowledged the stop and have no work in transit.
    pub fn may_discard(&self) -> bool {
        let s = self.lock();
        s.ended || s.far.is_some() || (!s.status.busy && !s.status.held && (s.document == 0 || s.status.frozen))
    }

    /// How the frame is right now.
    pub fn status(&self) -> Status {
        self.lock().status
    }

    /// The number of the document in the frame, 0 without one.
    pub fn document(&self) -> u64 {
        let s = self.lock();
        if s.ended { 0 } else { s.document }
    }

    /// The number by which the browser knows the frame, if another process has its
    /// document.
    pub fn far(&self) -> Option<u32> {
        let s = self.lock();
        s.far.filter(|_| !s.ended)
    }

    // ----- the frame -----

    /// See [`far`](Self::far).
    pub fn set_far(&self, number: Option<u32>) {
        self.lock().far = number;
    }

    /// Another document is there from now on, or none.
    pub fn set_document(&self, number: u64) {
        self.lock().document = number;
    }

    fn tell(&self, f: impl FnOnce(&mut Box_)) {
        f(&mut self.lock());
        self.full.store(true, Ordering::Release);
        self.group.ring(self.owner);
    }

    /// Something has arrived for the frame from elsewhere.
    pub fn poke(&self) {
        let near = {
            let mut s = self.lock();
            s.poked = true;
            s.near
        };
        self.wake.notify_all();
        if near {
            self.group.ring(self.owner);
        }
    }

    /// Whether the owner itself looks after the frame.
    pub fn set_near(&self, on: bool) {
        self.lock().near = on;
    }

    /// Gives a document to the owner, unless the frame has ended.
    pub fn hand(&self, handed: Handed) {
        if !self.is_ended() {
            self.tell(|s| s.handed = Some(Box::new(handed)).filter(|_| !s.ended));
        }
    }

    /// Whether there are orders, or something has arrived. For a frame that
    /// does not [`sleep`](Self::sleep).
    pub fn is_waiting(&self) -> bool {
        let s = self.lock();
        s.ended || s.poked || !s.orders.is_empty()
    }

    /// The frame looks for what there is.
    pub fn wake_up(&self) {
        let s = &mut *self.lock();
        s.status.busy |= std::mem::take(&mut s.poked) || !s.orders.is_empty();
    }

    /// For the request of the next document. Ends if the frame is told to show
    /// something else.
    pub fn begin_request(&self) -> CancelHandle {
        self.begin(&mut self.lock())
    }

    fn begin(&self, s: &mut Box_) -> CancelHandle {
        let request = CancelHandle::new();
        if s.ended || s.orders.iter().any(|o| matches!(o, Order::Go(_))) {
            request.cancel();
        }
        s.request = Some(request.clone());
        request
    }

    /// The answer is there: what still comes of it belongs to a document or a
    /// file, and goes on when the frame is led elsewhere.
    pub fn end_request(&self) {
        self.lock().request = None;
    }

    /// For a request that somebody else waits for, while the frame goes on with
    /// what it shows. `None` as long as the one before has not come back. Who
    /// asks has to [`answer`](Self::answer), whatever happens.
    pub fn ask(&self) -> Option<(u64, CancelHandle)> {
        let (old, asked) = {
            let s = &mut *self.lock();
            if s.asking {
                return None;
            }
            s.asked += 1;
            s.asking = true;
            let request = self.begin(s);
            (s.answer.take(), (s.asked, request))
        };
        drop(old);
        Some(asked)
    }

    /// Nobody waits for the answer any more.
    pub fn give_up(&self) {
        let old = {
            let mut s = self.lock();
            if let Some(request) = s.request.take() {
                request.cancel();
            }
            s.asked += 1;
            s.answer.take()
        };
        drop(old);
    }

    /// The answer to the request with a number.
    pub fn answer(&self, number: u64, answer: Outcome) {
        let late = {
            let mut s = self.lock();
            s.asking = false;
            if s.ended || s.asked != number {
                Some(answer)
            } else {
                s.request = None;
                s.answer.replace(answer)
            }
        };
        drop(late);
        self.poke();
    }

    /// Takes the answer, unless the frame is to show something else by now.
    pub fn take_answer(&self) -> Option<Outcome> {
        let mut s = self.lock();
        if s.ended || s.orders.iter().any(|o| matches!(o, Order::Go(_))) {
            return None;
        }
        s.answer.take()
    }

    /// Whether the frame is to show something else.
    pub fn is_led(&self) -> bool {
        self.lock().orders.iter().any(|o| matches!(o, Order::Go(_)))
    }

    pub fn is_ended(&self) -> bool {
        self.lock().ended
    }

    pub fn next(&self) -> Option<Order> {
        let mut s = self.lock();
        loop {
            match s.orders.pop_front()? {
                Order::Permission(document, number, answer) => {
                    if document != 0 && document == s.document && !s.ended {
                        return Some(Order::Command(Command::Permission { number, answer }));
                    }
                }
                order => return Some(order),
            }
        }
    }

    /// Takes the last size that was asked for, waiting for one until `until`.
    pub fn await_size(&self, until: Instant) -> Option<Viewport> {
        let mut s = self.lock();
        loop {
            let size = s.orders.iter().rev().find_map(|o| if let Order::Size(v) = o { Some(*v) } else { None });
            let left = until.saturating_duration_since(Instant::now());
            if size.is_some() || s.ended || left.is_zero() {
                return size;
            }
            s = self.wake.wait_timeout(s, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    pub fn has_room(&self) -> bool {
        self.lock().picture.is_none()
    }

    pub fn show(&self, picture: Picture) {
        self.tell(|s| (s.picture, s.blank) = (Some(picture), false));
    }

    pub fn clear(&self) {
        self.tell(|s| (s.picture, s.blank) = (None, true));
    }

    pub fn news(&self, news: News) {
        self.tell(|s| {
            // Few, and the page would wait for them.
            if s.news.len() < MAX_NEWS || matches!(news, News::Fullscreen(..) | News::FullscreenName(_) | News::Kept(..) | News::Out(..)) {
                s.news.push(news);
            }
        });
    }

    pub fn set_status(&self, mut status: Status) {
        {
            let mut s = self.lock();
            // It has not looked at them yet.
            status.busy |= !s.orders.is_empty();
            status.settled &= !s.orders.iter().any(|o| matches!(o, Order::Go(_)));
            if s.status == status {
                return;
            }
            s.status = status;
        }
        self.tell(|_| {});
    }

    pub fn set_bars(&self, bars: Vec<Bar>) {
        if self.lock().bars != bars {
            self.tell(|s| s.bars = bars);
        }
    }

    pub fn set_found(&self, found: [Vec<Rect>; 2]) {
        if self.lock().found != found {
            self.tell(|s| s.found = found);
        }
    }

    pub fn set_players(&self, players: Vec<PlayerControls>) {
        if self.lock().players != players {
            self.tell(|s| s.players = players);
        }
    }

    /// Waits for something to do. The frame counts as busy after that, until it
    /// says otherwise.
    pub fn sleep(&self, until: Option<Instant>) {
        let mut s = self.lock();
        while !(s.ended || s.poked || !s.orders.is_empty()) {
            let Some(until) = until else {
                s = self.wake.wait(s).unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            s = self.wake.wait_timeout(s, left).unwrap_or_else(PoisonError::into_inner).0;
            if s.picture.is_none() {
                // The last one was taken.
                break;
            }
        }
        if s.poked || !s.orders.is_empty() {
            s.status.busy = true;
        }
        s.poked = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::MouseKind;

    #[test]
    fn permission_replies_cannot_follow_a_navigation() {
        let mail = Mailbox::new(Arc::default(), 0);
        mail.set_document(1);
        mail.order(Order::Permission(1, 7, Some("old".into())));
        mail.set_document(2);
        mail.order(Order::Permission(1, 7, None));
        mail.order(Order::Permission(2, 7, Some("new".into())));
        assert!(matches!(mail.next(), Some(Order::Command(Command::Permission { number: 7, answer: Some(a) })) if a == "new"));
        assert!(mail.next().is_none());
    }

    #[test]
    fn a_frame_that_does_not_obey() {
        let mail = Mailbox::new(Arc::default(), 0);
        let page = crate::security::PageSecurity::new(&Url::parse("http://a.test/").unwrap(), &[], None);
        let go = |url: &str| {
            let embedding = Embedding::new(&page, None);
            mail.order(Order::Go(Box::new(Target { to: Navigation::to(url), inline: None, maker: None, step: Step::New, embedding })));
        };
        let request = mail.begin_request();
        go("http://a.test/1");
        assert!(request.is_cancelled() && mail.is_led());
        mail.order(Order::Visible(false));
        for _ in 0..2 * MAX_ORDERS {
            for kind in [MouseKind::Down(1), MouseKind::Up(1)] {
                mail.order(Order::Command(Command::Mouse { kind, point: (0.0, 0.0), mods: Mods::default() }));
            }
        }
        go("http://a.test/2");
        mail.set_status(Status::default());
        assert!(mail.status().busy);
        let orders: Vec<Order> = std::iter::from_fn(|| mail.next()).collect();
        assert!(orders.len() <= MAX_ORDERS);
        assert!(orders.iter().any(|o| matches!(o, Order::Visible(false))));
        let led: Vec<&str> = orders.iter().filter_map(|o| if let Order::Go(t) = o { Some(t.to.url.as_str()) } else { None }).collect();
        assert_eq!(led, ["http://a.test/2"]);
        assert!(!mail.begin_request().is_cancelled());
    }

    /// There is one request at a time beside a document, and only its answer
    /// counts.
    #[test]
    fn answers_that_nobody_waits_for() {
        let mail = Mailbox::new(Arc::default(), 0);
        let page = crate::security::PageSecurity::new(&Url::parse("http://a.test/").unwrap(), &[], None);
        let go = || {
            let embedding = Embedding::new(&page, None);
            mail.order(Order::Go(Box::new(Target { to: Navigation::to("http://a.test/"), inline: None, maker: None, step: Step::New, embedding })));
        };
        let nothing = || Ok(crate::session::Reply::Nothing);
        let (first, request) = mail.ask().unwrap();
        assert!(mail.ask().is_none() && !request.is_cancelled());
        // A document that is in the page takes its place.
        mail.give_up();
        assert!(request.is_cancelled() && mail.ask().is_none());
        mail.answer(first, nothing());
        assert!(mail.take_answer().is_none() && mail.is_waiting());
        let (second, request) = mail.ask().unwrap();
        mail.answer(second, nothing());
        // Led elsewhere in the meantime; what has arrived is not cut off.
        go();
        assert!(mail.take_answer().is_none() && !request.is_cancelled());
        assert!(matches!(mail.next(), Some(Order::Go(_))));
        let (third, request) = mail.ask().unwrap();
        assert!(mail.take_answer().is_none(), "the second is not the third");
        mail.end();
        assert!(request.is_cancelled());
        mail.answer(third, nothing());
        assert!(mail.take_answer().is_none());
    }
}
