//! Documents inside of a document: `<iframe>`.
//!
//! A frame has a thread of its own with a [`PageSession`] in it: a document,
//! styles, layout and script engine that share nothing with those around. That
//! holds for all frames, also those of the same origin, as `lean_js` has one
//! document and one global object for each engine. So scripts reach each other
//! with `postMessage` only, and `contentDocument` is `null`.
//!
//! ```text
//!   document around            Mailbox                 thread of the frame
//!   finds <iframe>s   -- size, input, visibility -->   PageSession
//!   shows a picture   <-- rows of pixels, news ----    paints its viewport
//!                     ---- Group: letters ----
//! ```
//!
//! The picture is kept with the canvases of the page, so what is true for them
//! is for frames: only what has changed is painted again, and what nobody sees
//! is compressed.
//!
//! There are limits for the page as a whole: [`MAX_FRAMES`], [`MAX_DEPTH`] and
//! [`MAX_BYTES`]. A frame beyond them stays empty.

mod child;
mod group;
mod mail;

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::thread::JoinHandle;

use lean_dom::{atoms as a, Document, NodeId};
use lean_net::Client;
use lean_style::Url;

pub(crate) use group::{Group, Letter, TOP};
pub(crate) use mail::{Mailbox, News, Order, Picture, Status, Target};

use crate::canvas::Canvases;
use crate::options::Viewport;
use crate::script_host::Bell;
use crate::security::{Embedding, PageSecurity, ReferrerPolicy};
use crate::session::{Navigation, SessionOptions};
use crate::shadow::below;

/// Frames with a document on one page.
pub const MAX_FRAMES: usize = 32;
/// Frames in frames.
pub const MAX_DEPTH: usize = 4;
/// What the frames of a page may take before no more are added.
pub const MAX_BYTES: usize = 96 << 20;
/// `<iframe>` elements that are looked at, with or without a document.
const MAX_ELEMENTS: usize = 500;

/// Gives scripts the windows of frames. Runs before any script of the page.
pub(crate) const HOOK: &str = include_str!("frames.js");

/// Where a document is on its page.
#[derive(Clone, Default)]
pub(crate) struct Seat {
    pub group: Arc<Group>,
    pub me: u32,
    pub depth: usize,
    /// `window.name`.
    pub name: String,
}

/// What frames are made with.
pub(crate) struct Launch {
    pub client: Arc<Client>,
    pub options: SessionOptions,
}

/// Where a frame is, as the layout has it.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Place {
    /// CSS px, and device pixels for each.
    pub size: (f32, f32),
    pub ratio: f32,
    /// Close enough for one that is lazy.
    pub near: bool,
    /// Close enough to be painted.
    pub shown: bool,
}

/// A question of script, until the element behind it is known.
enum Question {
    Element,
    /// Not one, but the document of the element is wanted again.
    Again,
    Around(u32),
    Count(u32),
    Nth(u32, usize),
    Named(u32, String),
    Exists(u32),
}

/// A script leads a frame, or the page, elsewhere.
pub(crate) struct Lead {
    pub id: u32,
    pub url: String,
}

struct Frame {
    node: NodeId,
    id: u32,
    /// What `src` and `srcdoc` were.
    source: u64,
    lazy: bool,
    /// Not sent for yet.
    waiting: Option<Target>,
    mail: Option<Arc<Mailbox>>,
    thread: Option<JoinHandle<()>>,
    size: Option<Viewport>,
    shown: bool,
    /// Size of the picture that is there.
    pixels: Option<(u32, u32)>,
    status: Status,
}

impl Frame {
    /// Its picture among the canvases.
    fn surface(&self) -> u32 {
        1 << 31 | self.id
    }
}

/// The frames of one document.
#[derive(Default)]
pub(crate) struct Frames {
    pub seat: Seat,
    pub launch: Option<Launch>,
    list: Vec<Frame>,
    /// The document may have others now.
    pub stale: bool,
    /// Starts the messages of [`HOOK`].
    secret: String,
    /// What it offers the browser, by name.
    pub api: String,
    told: Option<Question>,
    /// Elements whose document was loaded.
    loads: Vec<NodeId>,
    leads: Vec<Lead>,
    news: Vec<(NodeId, News)>,
    hidden: bool,
}

impl Drop for Frames {
    fn drop(&mut self) {
        // All at once, then the wait for each is short.
        self.list.iter().filter_map(|f| f.mail.as_ref()).for_each(|m| m.end());
        for f in &mut self.list {
            self.seat.group.remove(f.id);
            let _ = f.thread.take().map(JoinHandle::join);
        }
    }
}

fn is_frame(doc: &Document, node: NodeId) -> bool {
    doc.tag(node) == Some(a::IFRAME) && doc.is_html_element(node)
}

fn source_of(doc: &Document, node: NodeId) -> u64 {
    let mut h = DefaultHasher::new();
    (doc.attr(node, a::SRC), doc.attr_by_name(node, "srcdoc")).hash(&mut h);
    h.finish()
}

impl Frames {
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// The script that gives the page its windows.
    pub fn hook(&mut self) -> String {
        self.secret = crate::session::random_name();
        self.api = crate::session::random_name();
        let s = &self.seat;
        let around = s.group.around(s.me).unwrap_or(TOP);
        let name = crate::session::js_string(&s.name);
        format!("{}(\"{}\", \"{}\", {}, {around}, {name})", crate::scripts::without_comments(HOOK), self.secret, self.api, s.me)
    }

    /// The document of this seat has begun.
    pub fn enter(&self, page: &PageSecurity, bell: &Bell) {
        let origin = (!page.origin().is_opaque()).then(|| page.origin().to_string());
        self.seat.group.enter(self.seat.me, origin, bell.clone());
    }

    // ----- what the document has -----

    /// Looks which frames the document has now. `base` is for relative URLs.
    /// Returns whether there are others.
    pub fn follow(&mut self, doc: &Document, base: &Url, page: &PageSecurity, canvases: &mut Canvases) -> bool {
        self.stale = false;
        if self.launch.is_none() {
            return false;
        }
        let nodes: Vec<NodeId> = below(doc, doc.root()).filter(|&n| is_frame(doc, n)).take(MAX_ELEMENTS).collect();
        let mut changed = false;
        let group = self.seat.group.clone();
        self.list.retain_mut(|f| {
            let stays = nodes.contains(&f.node);
            if !stays {
                changed = true;
                if let Some(mail) = &f.mail {
                    mail.end();
                }
                // It has nothing to say any more, so nobody waits for it.
                group.remove(f.id);
                canvases.close_frame(f.node, f.surface());
            }
            stays
        });
        for &node in &nodes {
            let source = source_of(doc, node);
            let name = doc.attr(node, a::NAME).unwrap_or("");
            let known = self.list.iter().position(|f| f.node == node);
            let index = match known {
                Some(i) => {
                    group.rename(self.list[i].id, name);
                    if self.list[i].source == source {
                        continue;
                    }
                    self.list[i].source = source;
                    i
                }
                None => {
                    self.list.push(Frame {
                        node,
                        id: group.add(self.seat.me, name),
                        source,
                        lazy: doc.attr_by_name(node, "loading").is_some_and(|l| l.trim().eq_ignore_ascii_case("lazy")),
                        waiting: None,
                        mail: None,
                        thread: None,
                        size: None,
                        shown: false,
                        pixels: None,
                        status: Status::default(),
                    });
                    self.list.len() - 1
                }
            };
            changed = true;
            match self.target_of(doc, node, base, page) {
                Some(target) => self.send(index, target),
                None => {
                    if let Some(mail) = self.list[index].mail.take() {
                        mail.end();
                        canvases.close_frame(node, self.list[index].surface());
                        self.list[index].pixels = None;
                    }
                    self.list[index].waiting = None;
                    self.loads.push(node);
                }
            }
        }
        if changed {
            self.list.sort_by_key(|f| nodes.iter().position(|n| *n == f.node));
            group.arrange(self.seat.me, self.list.iter().map(|f| f.id).collect());
        }
        changed
    }

    fn embedding(&self, doc: &Document, node: NodeId, page: &PageSecurity) -> Embedding {
        Embedding::new(page, doc.attr_by_name(node, "sandbox"), &self.seat.group.jar)
    }

    /// What an `<iframe>` asks for; `None` for an empty document.
    fn target_of(&self, doc: &Document, node: NodeId, base: &Url, page: &PageSecurity) -> Option<Target> {
        let mut initiator = page.as_initiator();
        if let Some(p) = doc.attr(node, a::REFERRERPOLICY).and_then(ReferrerPolicy::parse) {
            initiator.referrer_policy = p;
        }
        let inline = doc.attr_by_name(node, "srcdoc").map(str::to_owned);
        let url = match &inline {
            Some(_) => page.url().clone(),
            None => {
                let src = doc.attr(node, a::SRC).map(str::trim).filter(|s| !s.is_empty())?;
                base.join(src).ok().filter(|u| !matches!(u.scheme(), "about" | "javascript"))?
            }
        };
        let to = Navigation { url: url.into(), initiator: Some(initiator), ..Navigation::default() };
        Some(Target { to, inline, embedding: self.embedding(doc, node, page) })
    }

    /// Has a frame show something, now or when it comes close.
    fn send(&mut self, index: usize, target: Target) {
        let f = &mut self.list[index];
        match &f.mail {
            Some(mail) => {
                f.status.busy = true;
                mail.order(Order::Go(Box::new(target)));
            }
            None if f.lazy => f.waiting = Some(target),
            None => self.start(index, target),
        }
    }

    /// Starts the thread of a frame, unless the page has enough of them.
    fn start(&mut self, index: usize, target: Target) {
        let Some(launch) = &self.launch else { return };
        let group = &self.seat.group;
        let (frames, bytes) = group.weight();
        let limit = match () {
            _ if self.seat.depth >= MAX_DEPTH => Some("it is too deep inside of others"),
            _ if frames >= MAX_FRAMES => Some("the page has too many frames"),
            _ if bytes >= MAX_BYTES => Some("the frames of the page take too much memory"),
            _ => None,
        };
        let f = &mut self.list[index];
        if let Some(why) = limit {
            target.embedding.warn(&target.to.url, why);
            self.loads.push(f.node);
            return;
        }
        let mail = Arc::new(Mailbox::new(group.clone(), self.seat.me));
        group.set_mail(f.id, mail.clone());
        if let Some(size) = f.size {
            mail.order(Order::Size(size));
            mail.order(Order::Shown(f.shown));
        }
        if self.hidden {
            mail.order(Order::Visible(false));
        }
        let birth = child::Birth {
            client: launch.client.clone(),
            options: launch.options.clone(),
            seat: Seat { group: group.clone(), me: f.id, depth: self.seat.depth + 1, name: group.name(f.id) },
            mail: mail.clone(),
        };
        f.status = mail.status();
        match std::thread::Builder::new().name("frame".into()).stack_size(8 << 20).spawn(move || child::live(birth, target)) {
            Ok(thread) => (f.thread, f.mail) = (Some(thread), Some(mail)),
            Err(_) => self.loads.push(f.node),
        }
    }

    pub fn nodes(&self) -> Vec<NodeId> {
        self.list.iter().map(|f| f.node).collect()
    }

    /// Whether script leads a window elsewhere.
    pub fn has_leads(&self) -> bool {
        !self.leads.is_empty()
    }

    /// Whether the size of a frame is not known yet.
    pub fn wants_places(&self) -> bool {
        self.list.iter().any(|f| f.size.is_none())
    }

    /// Tells all frames where they are.
    pub fn place(&mut self, canvases: &mut Canvases, place: impl Fn(NodeId) -> Place) {
        for i in 0..self.list.len() {
            let at = place(self.list[i].node);
            let f = &mut self.list[i];
            let size = Viewport { width: at.size.0.max(1.0), height: at.size.1.max(1.0), device_pixel_ratio: at.ratio };
            if f.size != Some(size) {
                f.size = Some(size);
                if let Some(mail) = &f.mail {
                    mail.order(Order::Size(size));
                }
            }
            if f.shown != at.shown {
                f.shown = at.shown;
                canvases.hide_frame(f.surface(), !at.shown || self.hidden);
                if let Some(mail) = &f.mail {
                    mail.order(Order::Shown(at.shown));
                }
            }
            if at.near {
                if let Some(target) = f.waiting.take() {
                    self.start(i, target);
                }
            }
        }
    }

    // ----- what frames send -----

    /// Whether a frame has sent something.
    pub fn has_mail(&self) -> bool {
        self.list.iter().any(|f| f.mail.as_ref().is_some_and(|m| m.is_full()))
    }

    /// Takes what frames have sent, pictures right to the canvases. Returns
    /// whether there was anything.
    pub fn receive(&mut self, canvases: &mut Canvases) -> bool {
        let mut any = false;
        for f in &mut self.list {
            let Some(mail) = &f.mail else { continue };
            if canvases.has_lost_frame(1 << 31 | f.id) {
                mail.order(Order::Again);
            }
            let Some(parcel) = mail.take() else { continue };
            any = true;
            if parcel.status.loads != f.status.loads {
                self.loads.push(f.node);
            }
            f.status = parcel.status;
            self.news.extend(parcel.news.into_iter().map(|n| (f.node, n)));
            let surface = f.surface();
            if parcel.blank {
                canvases.close_frame(f.node, surface);
                f.pixels = None;
            }
            if let Some(p) = parcel.picture {
                let size = (p.width, p.height);
                if f.pixels != Some(size) {
                    f.pixels = Some(size);
                    canvases.open_frame(f.node, surface, size, !f.shown || self.hidden);
                }
                canvases.write_frame(surface, &p);
            }
        }
        any
    }

    /// Whether there is something for the scripts of this document.
    pub fn has_post(&self) -> bool {
        !self.loads.is_empty() || self.seat.group.has_letters(self.seat.me)
    }

    pub fn take_loads(&mut self) -> Vec<NodeId> {
        std::mem::take(&mut self.loads)
    }

    pub fn take_news(&mut self) -> Vec<(NodeId, News)> {
        std::mem::take(&mut self.news)
    }

    pub fn take_leads(&mut self) -> Vec<Lead> {
        std::mem::take(&mut self.leads)
    }

    pub fn take_letters(&self) -> Vec<Letter> {
        self.seat.group.letters(self.seat.me)
    }

    /// Whether `load` of the document has to wait for a frame.
    pub fn is_loading(&self) -> bool {
        !self.loads.is_empty() || self.list.iter().any(|f| {
                f.mail.as_ref().is_some_and(|m| m.status().loads == 0 || m.status().loads != f.status.loads)
            })
    }

    /// Whether something may still change in a frame soon.
    pub fn is_busy(&self) -> bool {
        self.list.iter().any(|f| f.mail.as_ref().is_some_and(|m| m.status().busy || m.is_full())) || self.seat.group.is_writing()
    }

    /// Whether a frame must not be thrown away.
    pub fn is_held(&self) -> bool {
        self.list.iter().any(|f| f.status.held)
    }

    /// Bytes of all frames of the page, if this is its document.
    pub fn bytes(&self) -> usize {
        if self.seat.me == TOP { self.seat.group.weight().1 } else { 0 }
    }

    // ----- what frames are told -----

    /// How the frame of an element is, if it has a document.
    pub fn status(&self, node: NodeId) -> Option<Status> {
        self.list.iter().find(|f| f.node == node && f.mail.is_some()).map(|f| f.status)
    }

    pub fn order(&self, node: NodeId, order: Order) {
        if let Some(mail) = self.list.iter().find(|f| f.node == node).and_then(|f| f.mail.as_ref()) {
            mail.order(order);
        }
    }

    /// The tab went to the back or came to the front.
    pub fn set_hidden(&mut self, hidden: bool) {
        self.hidden = hidden;
        for mail in self.list.iter().filter_map(|f| f.mail.as_ref()) {
            mail.order(Order::Visible(!hidden));
        }
    }

    pub fn freeze(&self) {
        for mail in self.list.iter().filter_map(|f| f.mail.as_ref()) {
            mail.order(Order::Freeze);
        }
    }

    /// Has another document of the page show something else. The caller has
    /// checked whether it may.
    pub fn lead(&mut self, id: u32, to: Navigation, doc: &Document, page: &PageSecurity) {
        let group = self.seat.group.clone();
        if id == TOP {
            return group.leave(to);
        }
        if let Some(i) = self.list.iter().position(|f| f.id == id) {
            let embedding = self.embedding(doc, self.list[i].node, page);
            self.list[i].lazy = false;
            self.send(i, Target { to, inline: None, embedding });
        } else if let Some(mail) = group.mail(id) {
            mail.order(Order::Lead(to));
        }
    }

    // ----- script -----

    /// Takes a message of [`HOOK`]. Returns whether it is one.
    pub fn hear(&mut self, message: &str, page: &PageSecurity) -> bool {
        if self.secret.is_empty() {
            return false;
        }
        let Some(rest) = message.strip_prefix(self.secret.as_str()) else { return false };
        let Some(kind) = rest.chars().next().filter(char::is_ascii) else { return true };
        let mut parts = rest[1..].splitn(3, ' ');
        let id = parts.next().and_then(|n| n.parse::<u32>().ok()).unwrap_or(TOP);
        let mut part = || parts.next().unwrap_or("");
        let plain = |t: &str| crate::session::decode(t, false);
        let group = &self.seat.group;
        self.told = match kind {
            'e' => Some(Question::Element),
            's' => Some(Question::Again),
            'p' => Some(Question::Around(id)),
            'n' => Some(Question::Count(id)),
            'x' => Some(Question::Exists(id)),
            'i' => Some(Question::Nth(id, part().parse().unwrap_or(usize::MAX))),
            'k' => Some(Question::Named(id, plain(part()))),
            'P' | 'M' => {
                let origin = page.origin().to_string();
                let name = plain(part());
                let (target, port) = match name.as_str() {
                    _ if kind == 'M' => ("*".to_owned(), Some(name)),
                    // `/` is the own origin, which nobody else has if it is opaque.
                    "/" => (origin.clone(), None),
                    _ => (name, None),
                };
                let letter = Letter { from: self.seat.me, origin, target, port, text: part().to_owned() };
                if !group.post(id, letter) {
                    page.warn("a message to another frame was lost, as it does not read them".into());
                }
                None
            }
            'L' => {
                self.leads.push(Lead { id, url: plain(part()) });
                None
            }
            _ => None,
        };
        true
    }

    /// Whether the next question for a rectangle belongs to a message.
    pub fn is_asked(&self) -> bool {
        self.told.is_some()
    }

    /// Answers it.
    pub fn answer(&mut self, node: NodeId) -> [f64; 4] {
        let group = &self.seat.group;
        let window = |id: Option<u32>| id.map_or(0.0, |id| f64::from(id) + 1.0);
        let answer = match self.told.take() {
            Some(Question::Element) => window(self.list.iter().find(|f| f.node == node).map(|f| f.id)),
            Some(Question::Again) => {
                if let Some(f) = self.list.iter_mut().find(|f| f.node == node) {
                    (f.source, self.stale) = (0, true);
                }
                0.0
            }
            Some(Question::Around(id)) => window(group.around(id)),
            Some(Question::Count(id)) => group.count(id) as f64,
            Some(Question::Nth(id, n)) => window(group.nth(id, n)),
            Some(Question::Named(id, name)) => window(group.named(id, &name)),
            Some(Question::Exists(id)) => f64::from(u8::from(group.exists(id))),
            None => 0.0,
        };
        [answer, 0.0, 0.0, 0.0]
    }

    /// What brings a letter to the scripts of this document.
    pub fn delivery(&self, letter: &Letter) -> String {
        use crate::session::js_string as quote;
        let (api, text) = (&self.api, quote(&letter.text));
        match &letter.port {
            Some(port) => format!("{api}.port({},{},{text})", letter.from, quote(port)),
            None => format!("{api}.deliver({},{},{text})", letter.from, quote(&letter.origin)),
        }
    }
}
