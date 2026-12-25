//! What a document and the thread of a frame in it tell each other.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use lean_net::CancelHandle;
use lean_style::Cursor;

use lean_paint::{DisplayList, Point, RasterAssets};

use super::child::Handed;
use super::group::Group;
use lean_js::BlobData;
use lean_style::Url;

use crate::bars::Bar;
use crate::download::Save;
use crate::options::Viewport;
use crate::security::Embedding;
use crate::session::{Cancel, Command, FullscreenAsk, FullscreenName, Key, Mods, Navigation, Popup};

/// News kept until the document around takes them.
const MAX_NEWS: usize = 500;
/// Orders kept until the frame obeys. It may wait for a server.
const MAX_ORDERS: usize = 1000;

/// A document that is in the page.
#[derive(Debug)]
pub(crate) enum Inline {
    /// The value of `srcdoc`, and what references in it are relative to.
    Srcdoc(String, Url),
    /// What script has made a `blob:` URL for.
    Blob(Url, BlobData),
}

/// What happens to the history of a frame when it shows something else.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Step {
    #[default]
    New,
    /// The current entry is replaced.
    Same,
    /// It goes to another entry.
    To(usize),
}

/// Where a frame is led, by itself or by others.
pub(crate) struct Wish {
    pub to: Navigation,
    pub inline: Option<Arc<Inline>>,
    pub step: Step,
    /// When, see [`Group::tick`].
    pub at: u64,
}

/// What a frame is to show.
#[derive(Clone)]
pub(crate) struct Target {
    pub to: Navigation,
    /// The document, instead of what is at the URL.
    pub inline: Option<Arc<Inline>>,
    pub step: Step,
    pub embedding: Embedding,
}

/// What a frame is told.
pub(crate) enum Order {
    /// Input, and what else a page is told.
    Command(Command),
    Size(Viewport),
    /// Whether it is close to what the user sees.
    Shown(bool),
    /// The tab went to the back or came to the front.
    Visible(bool),
    /// The window was covered or uncovered.
    Covered(bool),
    DarkMode(bool),
    Freeze,
    ReduceMotion(bool),
    /// The keyboard comes with Tab, and whether backwards; or it leaves.
    Focus(bool),
    Blur,
    Go(Box<Target>),
}

/// What a frame tells once.
pub(crate) enum News {
    Hover(Cursor, Option<String>),
    /// In coordinates of its viewport.
    Popup(Option<Popup>),
    /// It wants files from the user: the number of the question, and whether it
    /// may be several.
    Files(u64, bool),
    /// The document with this number wants to fill the screen, or does not any
    /// more.
    Fullscreen(u64, Option<FullscreenAsk>),
    /// Another document in it does.
    FullscreenName(FullscreenName),
    Clipboard(String),
    /// A key that nobody wanted.
    Key(Key, Mods),
    /// The keyboard leaves it with Tab, and whether backwards.
    Out(bool),
    /// A new tab.
    Open(Navigation),
    /// Something to be saved.
    Save(Save),
    Console(String),
}

/// How a frame is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Status {
    /// Documents that were loaded so far, those that failed included.
    pub loads: u32,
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
}

/// What a frame looks like: the commands that paint a part of its document. The
/// page paints them where the frame is, so nobody copies any pixels.
#[derive(Clone)]
pub(crate) struct Picture {
    pub list: Arc<DisplayList>,
    pub assets: RasterAssets,
    /// The point of the list at the top left corner of the frame.
    pub at: Point,
}

#[derive(Default)]
struct Box_ {
    orders: VecDeque<Order>,
    ended: bool,
    poked: bool,
    status: Status,
    news: Vec<News>,
    bars: Vec<Bar>,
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
            let input = |o: &Order| !matches!(o, Order::Size(_) | Order::Shown(_) | Order::Visible(_) | Order::Covered(_) | Order::DarkMode(_) | Order::ReduceMotion(_) | Order::Go(_) | Order::Command(Command::Fullscreen(_)));
            if let Some(i) = s.orders.iter().position(input) {
                s.orders.remove(i);
            }
        }
        if let (Order::Go(_), Some(request)) = (&order, &s.request) {
            request.cancel();
        }
        s.orders.push_back(order);
        s.status.busy = true;
        drop(s);
        self.wake.notify_all();
    }

    /// Ends the frame.
    pub fn end(&self) {
        let handed = {
            let mut s = self.lock();
            s.ended = true;
            if let Some(request) = &s.request {
                request.cancel();
            }
            s.handed.take()
        };
        // It holds this mailbox.
        drop(handed);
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

    /// The scrollbars in the frame, relative to it.
    pub fn bars(&self) -> Vec<Bar> {
        self.lock().bars.clone()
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

    // ----- the frame -----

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
        let request = CancelHandle::new();
        let mut s = self.lock();
        if s.ended || s.orders.iter().any(|o| matches!(o, Order::Go(_))) {
            request.cancel();
        }
        s.request = Some(request.clone());
        request
    }

    /// Whether the frame is to show something else.
    pub fn is_led(&self) -> bool {
        self.lock().orders.iter().any(|o| matches!(o, Order::Go(_)))
    }

    pub fn is_ended(&self) -> bool {
        self.lock().ended
    }

    pub fn next(&self) -> Option<Order> {
        self.lock().orders.pop_front()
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
            if s.news.len() < MAX_NEWS || matches!(news, News::Fullscreen(..) | News::FullscreenName(_)) {
                s.news.push(news);
            }
        });
    }

    pub fn set_status(&self, mut status: Status) {
        let differs = {
            let s = self.lock();
            // It has not looked at them yet.
            status.busy |= !s.orders.is_empty();
            s.status != status
        };
        if differs {
            self.tell(|s| s.status = status);
        }
    }

    pub fn set_bars(&self, bars: Vec<Bar>) {
        if self.lock().bars != bars {
            self.tell(|s| s.bars = bars);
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
    fn a_frame_that_does_not_obey() {
        let mail = Mailbox::new(Arc::default(), 0);
        let page = crate::security::PageSecurity::new(&Url::parse("http://a.test/").unwrap(), &[], None);
        let go = |url: &str| {
            let embedding = Embedding::new(&page, None);
            mail.order(Order::Go(Box::new(Target { to: Navigation::to(url), inline: None, step: Step::New, embedding })));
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
}
