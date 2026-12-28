//! Documents inside of a document: `<iframe>`.
//!
//! A frame whose document has another origin than the one around it has a thread
//! of its own with a [`PageSession`] in it: a document, styles, layout and
//! script engine that share nothing with those around. So has one that a
//! `sandbox` or a `data:` URL gives an origin like no other.
//!
//! One of the same origin is a guest: its session belongs to that of the
//! document around it, and its scripts run in the same engine, as script of
//! one origin may touch all of its documents. Which of the two it is, is decided
//! for each document anew once its head has arrived, by the URL after all
//! redirects ([`Around::takes`]). Until then the thread of the frame waits, and
//! the document before has ended.
//!
//! Script sees the windows of the page as [`windows`] has them.
//!
//! ```text
//!   document around            Mailbox                 thread of the frame
//!   finds <iframe>s   -- size, input, visibility -->   PageSession
//!   shows a picture   <-- display list, news ------    records its viewport
//!                     ---- Group: letters ----
//! ```
//!
//! The picture is a display list, which the page has in the lists of its own at
//! the place of the frame ([`Canvases::nest_frames`]). So no pixels are copied,
//! and what has changed in it is found as with everything else. Some more than
//! can be seen is recorded: scrolling only moves the list.
//!
//! There are limits for the page as a whole: [`MAX_FRAMES`], [`MAX_DEPTH`] and
//! [`MAX_BYTES`]. A frame beyond them stays empty.

mod blank;
mod child;
mod group;
pub(crate) mod host;
mod lead;
mod mail;
mod relay;
pub(crate) mod windows;

use std::cell::RefCell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lean_dom::{atoms as a, Document, NodeId};
use lean_js::{BlobData, BlobMaker};
use lean_mem::MemoryPressure;
use lean_net::Client;
use lean_style::Url;

use crate::urls::bare;

pub(crate) use group::{Group, Letter, Spot, TOP};
pub(crate) use blank::{blank, Origin as BlankOrigin};
pub(crate) use lead::{Asker, Lead, Whom};
pub(crate) use mail::{Inline, Mailbox, News, Order, Picture, Status, Step, Target, Wish};

pub(crate) use child::{drop_homes, hear, write_acts, LINE};
use child::{Around, Birth, Leave, Near, State};
use lead::Made;
use windows::Desk;

use crate::bars::Bar;
use crate::canvas::Canvases;
use crate::controls::PlayerControls;
use crate::options::Viewport;
use crate::engine::Js;
use crate::script_host::{Bell, Services};
use crate::security::{Embedding, Origin, PageSecurity, ReferrerPolicy};
use crate::session::{Navigation, SessionOptions};
use crate::shadow::below;

/// Frames with a document on one page.
pub const MAX_FRAMES: usize = 32;
/// Frames in frames.
pub const MAX_DEPTH: usize = 4;
/// What the frames of a page may take before no more are added.
pub const MAX_BYTES: usize = 96 << 20;
/// The heap of the scripts of a frame, and its decoded pictures.
const MAX_HEAP: usize = 128 << 20;
const MAX_IMAGES: usize = 16 << 20;
/// `<iframe>` elements that are looked at, with or without a document.
const MAX_ELEMENTS: usize = 500;
/// How long after a click or a key a document may open a tab, or lead the page
/// elsewhere if it may not do that by itself.
pub(crate) const ACTIVATION: Duration = Duration::from_secs(5);

/// Where a document is on its page.
#[derive(Clone, Default)]
pub(crate) struct Seat {
    pub group: Arc<Group>,
    pub me: u32,
    /// Which one of the documents that its frame shows one after the other, see
    /// [`Mailbox::document`]. 0 for the page.
    pub document: u64,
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
    pub embedder_dark: bool,
    /// Close enough for one that is lazy.
    pub near: bool,
    /// Close enough to be painted.
    pub shown: bool,
}

/// Where a link or form leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Goal {
    Here,
    NewTab,
    /// Another document of the page.
    Window(u32),
}

struct Frame {
    node: NodeId,
    id: u32,
    /// What `src` and `srcdoc` were.
    source: u64,
    lazy: bool,
    /// Not sent for yet, as it is lazy and far away.
    waiting: Option<Wish>,
    /// When that was asked for which it shows, or will, see [`Group::tick`].
    asked: u64,
    mail: Option<Arc<Mailbox>>,
    thread: Option<JoinHandle<()>>,
    /// Its document, if that is a guest.
    near: Option<Box<Near>>,
    size: Option<Viewport>,
    embedder_dark: bool,
    shown: bool,
    status: Status,
    /// No session for what script writes into its empty document.
    refused: bool,
}

impl Frame {
    /// Its picture among the canvases.
    fn surface(&self) -> u32 {
        1 << 31 | self.id
    }

    /// Whether a wish still counts: nothing else was asked for since, and if a
    /// document of the frame itself wants it, that is still there.
    fn heeds(&self, wish: &Wish) -> bool {
        let lives = |by| by != 0 && self.mail.as_ref().is_some_and(|m| m.document() == by);
        wish.at >= self.asked && wish.by.is_none_or(lives)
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
    /// What script wants of other documents.
    pub desk: Rc<RefCell<Desk>>,
    /// What the `blob:` URLs of new frames stand for, for the next
    /// [`follow`](Self::follow).
    pub blobs: Vec<(String, Arc<BlobData>, Option<Arc<PageSecurity>>)>,
    /// When script has set the sources of frames, since the last
    /// [`follow`](Self::follow).
    set: Vec<(NodeId, u64)>,
    /// Elements whose document was loaded.
    loads: Vec<NodeId>,
    news: Vec<(NodeId, News)>,
    /// Frames that are gone, and that the browser knows as some with extensions.
    pub lost: Vec<u32>,
    hidden: bool,
    /// See [`cover`](Self::cover).
    covered: bool,
    /// The origin of the document, and whether it has an engine for guests.
    origin: Option<Origin>,
    hosts: Arc<AtomicBool>,
    /// Guests whose frame is gone. They still have to end.
    dying: Vec<Near>,
    /// Elements whose empty document was told of already.
    told: Vec<NodeId>,
    /// The task after which the empty documents were looked at.
    looked: Option<u64>,
    /// Frames whose address is a script that has not run yet.
    code: Vec<(u32, Url)>,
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

/// The script that a frame has for its address.
fn code_of(doc: &Document, node: NodeId, base: &Url) -> Option<Url> {
    let src = doc.attr(node, a::SRC).filter(|_| doc.attr_by_name(node, "srcdoc").is_none())?;
    crate::session::code_in(base, src)
}

/// Whether what a `blob:` URL stands for has the origin of the document `by`,
/// which knows the URL. A worker from a `data:` URL has an origin of its own, and
/// so has what it makes. What a sandboxed document makes gets another one in each
/// frame, as the sandbox holds there too.
fn is_blob_of(url: &Url, maker: &BlobMaker, by: &PageSecurity) -> bool {
    match maker {
        BlobMaker::Document => !by.is_sandboxed("allow-same-origin"),
        BlobMaker::Worker(w) => !w.is_opaque() && Url::parse(url.path()).is_ok_and(|made| by.origin().is_origin_of(&made)),
    }
}

/// What holds for a blob if that is not simply what holds for the document that
/// knows it: a worker whose script came from the network has policies of its own.
pub(crate) fn rules_of(services: &Services, blob: &BlobData) -> Option<Arc<PageSecurity>> {
    let BlobMaker::Worker(worker) = &blob.maker else { return None };
    let own = services.worker_pages.get(&worker.id)?;
    Some(Arc::new(services.page.security.ruled_by(own)))
}

/// Whether what is in the page itself has this origin in such a frame.
fn has_origin(embedding: &Embedding, origin: &Origin) -> bool {
    let url = embedding.url();
    embedding.keeps_origin() && embedding.inline(url.clone(), url).origin() == origin
}

fn is_lazy(doc: &Document, node: NodeId) -> bool {
    doc.attr_by_name(node, "loading").is_some_and(|l| l.trim().eq_ignore_ascii_case("lazy"))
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

    /// The document of this seat has begun.
    pub fn enter(&mut self, page: &PageSecurity, bell: &Bell) {
        let origin = (!page.origin().is_opaque()).then(|| page.origin().to_string());
        self.seat.group.enter(self.seat.me, self.seat.document, origin, bell.clone());
        self.seat.group.number(self.seat.me, page.document_number());
        // Sandboxed or not is decided, and does not change.
        self.origin = Some(page.origin().clone());
    }

    /// The document has an engine now, which others can share.
    pub fn host(&self) {
        self.hosts.store(true, Ordering::Release);
    }

    /// The document takes no more guests; those that are there stay.
    pub fn unhost(&self) {
        self.hosts.store(false, Ordering::Release);
    }

    pub fn has_guests(&self) -> bool {
        self.list.iter().any(|f| f.near.is_some())
    }

    /// Whether the document has a frame that could be a guest, if only there was
    /// an engine.
    pub fn wants_engine(&self, doc: &Document, base: &Url, page: &PageSecurity) -> bool {
        let guest = |node| {
            let Some(target) = self.wish_of(doc, node, base, page).map(|w| self.target(doc, node, page, w)) else { return false };
            let url = || Url::parse(&target.to.url).ok();
            match target.inline {
                Some(_) => has_origin(&target.embedding, page.origin()),
                None => target.embedding.keeps_origin() && url().is_some_and(|u| Origin::of(&u) == *page.origin()),
            }
        };
        self.launch.is_some() && below(doc, doc.root()).filter(|&n| is_frame(doc, n)).take(MAX_ELEMENTS).any(guest)
    }

    // ----- what the document has -----

    /// Looks which frames the document has now. `base` is for relative URLs.
    /// Returns whether there are others.
    pub fn follow(&mut self, doc: &Document, base: &Url, page: &PageSecurity, canvases: &mut Canvases) -> bool {
        self.stale = false;
        let changed = self.follow_known(doc, base, page, canvases);
        self.blobs.clear();
        self.set.clear();
        self.told.clear();
        changed
    }

    fn follow_known(&mut self, doc: &Document, base: &Url, page: &PageSecurity, canvases: &mut Canvases) -> bool {
        if self.launch.is_none() {
            return false;
        }
        self.origin.get_or_insert_with(|| page.origin().clone());
        let nodes: Vec<NodeId> = below(doc, doc.root()).filter(|&n| is_frame(doc, n)).take(MAX_ELEMENTS).collect();
        let mut changed = false;
        let group = self.seat.group.clone();
        let (dying, lost) = (&mut self.dying, &mut self.lost);
        self.list.retain_mut(|f| {
            let stays = nodes.contains(&f.node);
            if !stays {
                changed = true;
                if let Some(mail) = &f.mail {
                    mail.end();
                }
                dying.extend(f.near.take().map(|n| *n));
                // It has nothing to say any more, so nobody waits for it.
                lost.extend(group.remove(f.id));
                canvases.close_frame(f.node, f.surface());
            }
            stays
        });
        let mut wanted = Vec::new();
        for &node in &nodes {
            let source = source_of(doc, node);
            let name = doc.attr(node, a::NAME).unwrap_or("");
            let known = self.list.iter().position(|f| f.node == node);
            match known {
                Some(i) => {
                    group.rename(self.list[i].id, name);
                    if self.list[i].source == source {
                        continue;
                    }
                    self.list[i].source = source;
                    // Without a time, it is the last that was asked for.
                    let at = self.set_at(node).unwrap_or_else(|| group.tick());
                    if at < self.list[i].asked {
                        continue;
                    }
                    self.list[i].asked = at;
                }
                None => {
                    self.list.push(Frame {
                        node,
                        id: group.add_to(self.seat.me, self.seat.document, name),
                        source,
                        lazy: is_lazy(doc, node),
                        waiting: None,
                        // Nobody has led it before it was there.
                        asked: self.set_at(node).unwrap_or(0),
                        mail: None,
                        thread: None,
                        near: None,
                        size: None,
                        embedder_dark: false,
                        shown: false,
                        status: Status::default(),
                        refused: false,
                    });
                }
            }
            changed = true;
            wanted.push(node);
        }
        if changed {
            self.list.sort_by_key(|f| nodes.iter().position(|n| *n == f.node));
            group.arrange(self.seat.me, self.seat.document, self.list.iter().map(|f| f.id).collect());
        }
        for node in wanted {
            let Some(index) = self.list.iter().position(|f| f.node == node) else { continue };
            if let Some(code) = code_of(doc, node, base) {
                let f = &mut self.list[index];
                self.code.retain(|c| c.0 != f.id);
                self.code.push((f.id, code));
                f.waiting = None;
                // It runs in what is there.
                if f.mail.is_some() {
                    continue;
                }
            }
            match self.wish_of(doc, node, base, page) {
                Some(wish) if self.list[index].lazy && self.list[index].mail.is_none() => self.list[index].waiting = Some(wish),
                Some(wish) => {
                    let target = self.target(doc, node, page, wish);
                    self.send(index, target);
                }
                None => {
                    // Script of the page has called one of the frame after that,
                    // which leads it on: the later word counts. As long as the
                    // document is there, that is; so it stays until then. The
                    // session of a guest may have passed that on already.
                    let f = &mut self.list[index];
                    let document = f.mail.as_ref().map_or(0, |m| m.document());
                    if document != 0 && (self.desk.borrow().is_led(f.id, document, f.asked) || group.is_led(f.id, document, f.asked)) {
                        f.waiting = None;
                        continue;
                    }
                    if let Some(mail) = self.list[index].mail.take() {
                        mail.end();
                        let near = self.list[index].near.take();
                        self.dying.extend(near.map(|n| *n));
                        canvases.close_frame(node, self.list[index].surface());
                        group.empty(self.list[index].id);
                    }
                    self.list[index].waiting = None;
                    if let Some(i) = self.told.iter().position(|t| *t == node) {
                        self.told.swap_remove(i);
                    } else {
                        self.loads.push(node);
                    }
                }
            }
        }
        changed
    }

    pub fn has_code(&self) -> bool {
        !self.code.is_empty()
    }

    /// Takes the scripts that frames have for their addresses.
    pub fn take_code(&mut self) -> Vec<(u32, Url)> {
        std::mem::take(&mut self.code)
    }

    pub fn embedding(&self, doc: &Document, node: NodeId, page: &PageSecurity) -> Embedding {
        let attr = |name| doc.attr_by_name(node, name);
        let src = || {
            let src = attr("src").filter(|_| attr("srcdoc").is_none())?;
            page.base(doc).join(src).ok()
        };
        Embedding::new(page, attr("sandbox")).with_fullscreen(attr("allow"), attr("allowfullscreen").is_some(), src)
    }

    fn set_at(&self, node: NodeId) -> Option<u64> {
        self.set.iter().rev().find(|s| s.0 == node).map(|s| s.1)
    }

    /// What a frame is to show, under what its element and the document allow
    /// at this moment. Whoever asks for it, nothing is shown but through here.
    fn target(&self, doc: &Document, node: NodeId, page: &PageSecurity, wish: Wish) -> Target {
        let Wish { to, inline, maker, step, .. } = wish;
        let embedding = self.embedding(doc, node, page);
        let admits = |url: &Url| match &maker {
            // Where others lead the frame is not for this document to know.
            Some(by) if by.origin() != page.origin() => self.embedding(doc, node, &page.silent()).admits_blob(url),
            _ => embedding.admits_blob(url),
        };
        let inline = inline.filter(|i| !matches!(&**i, Inline::Blob(url, _) if !admits(url)));
        let maker = maker.filter(|_| inline.is_some());
        let by = maker.as_deref().unwrap_or(page);
        let stranger = match inline.as_deref() {
            Some(Inline::Blob(url, data)) if !is_blob_of(url, &data.maker, by) => Some(url),
            _ => None,
        };
        // In this frame, with its sandbox, but not of this document.
        let embedding = if maker.is_some() || stranger.is_some() { embedding.made_by(by, stranger) } else { embedding };
        Target { to, inline, maker, step, embedding }
    }

    /// What a `blob:` URL stands for, and its [`rules_of`].
    fn blob(&self, url: &Url) -> Option<(Inline, Option<Arc<PageSecurity>>)> {
        let known = self.blobs.iter().find(|b| b.0 == url.as_str().split('#').next().unwrap_or(""))?;
        Some((Inline::Blob(url.clone(), known.1.clone()), known.2.clone()))
    }

    /// The `blob:` URLs that frames are to show which are not known yet, each of
    /// them once, as each is copied out of the engine. Of the frames without a
    /// document no more count than can get one; those that wait until they are
    /// seen take no place from the others.
    pub fn lacking_blobs(&self, doc: &Document) -> Vec<String> {
        let mut room = [MAX_FRAMES; 2];
        let mut urls: Vec<String> = Vec::new();
        for node in below(doc, doc.root()).filter(|&n| is_frame(doc, n)).take(MAX_ELEMENTS) {
            let Some(src) = doc.attr(node, a::SRC).map(bare).filter(|s| s.starts_with("blob:")) else { continue };
            let known = self.list.iter().find(|f| f.node == node);
            if doc.attr_by_name(node, "srcdoc").is_some() || known.is_some_and(|f| f.source == source_of(doc, node)) {
                continue;
            }
            if known.is_none_or(|f| f.mail.is_none()) {
                let room = &mut room[usize::from(is_lazy(doc, node))];
                if *room == 0 {
                    continue;
                }
                *room -= 1;
            }
            let url = src.split('#').next().unwrap_or("");
            if !urls.iter().any(|u| u == url) {
                urls.push(url.to_owned());
            }
        }
        urls
    }

    /// What an `<iframe>` asks for; `None` for an empty document.
    fn wish_of(&self, doc: &Document, node: NodeId, base: &Url, page: &PageSecurity) -> Option<Wish> {
        let mut initiator = page.as_initiator();
        if let Some(p) = doc.attr(node, a::REFERRERPOLICY).and_then(ReferrerPolicy::parse) {
            initiator.referrer_policy = p;
        }
        let (url, (inline, maker)) = match doc.attr_by_name(node, "srcdoc") {
            Some(text) => (page.url().clone(), (Some(Inline::Srcdoc(text.to_owned(), base.clone())), None)),
            None => {
                let src = doc.attr(node, a::SRC).map(bare).filter(|s| !s.is_empty())?;
                let url = base.join(src).ok().filter(|u| !matches!(u.scheme(), "about" | "javascript"))?;
                let blob = if url.scheme() == "blob" { self.blob(&url) } else { None };
                (url, blob.map_or((None, None), |(inline, maker)| (Some(inline), maker)))
            }
        };
        let to = Navigation { url: url.into(), initiator: Some(initiator), ..Navigation::default() };
        let at = self.list.iter().find(|f| f.node == node).map_or(0, |f| f.asked);
        Some(Wish { to, inline: inline.map(Arc::new), maker, step: Step::New, at, by: None })
    }

    /// Has a frame show something.
    fn send(&mut self, index: usize, target: Target) {
        let f = &mut self.list[index];
        match &f.mail {
            Some(mail) => {
                f.status.busy = true;
                mail.order(Order::Go(Box::new(target)));
            }
            None => self.start(index, target, None),
        }
    }

    /// Starts the thread of a frame, unless the page has enough of them.
    fn start(&mut self, index: usize, target: Target, adopts: Option<Arc<PageSecurity>>) {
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
            f.refused = true;
            if adopts.is_some() {
                return;
            }
            self.loads.push(f.node);
            return;
        }
        let mail = Arc::new(Mailbox::new(group.clone(), self.seat.me));
        group.set_mail(f.id, mail.clone());
        // Before the next one asks how much there is.
        group.keep(f.id, &mail, target.inline.as_ref().map_or(0, |i| i.bytes()), Vec::new());
        if let Some(size) = f.size {
            mail.order(Order::EmbedderDark(f.embedder_dark));
            mail.order(Order::Size(size));
            mail.order(Order::Shown(f.shown));
        }
        if self.hidden {
            mail.order(Order::Visible(false));
        }
        if self.covered {
            mail.order(Order::Covered(true));
        }
        let Some(origin) = self.origin.clone() else { return };
        let mut options = launch.options.clone();
        // Nobody tells a frame.
        options.painted_is_told = false;
        let load = &mut options.load;
        load.scripts.max_heap = load.scripts.max_heap.min(MAX_HEAP);
        load.image_decoded_budget = load.image_decoded_budget.min(MAX_IMAGES);
        let birth = Birth {
            client: launch.client.clone(),
            options,
            seat: Seat { group: group.clone(), me: f.id, document: 0, depth: self.seat.depth + 1, name: group.name(f.id) },
            mail: mail.clone(),
            around: Around { origin, hosts: self.hosts.clone() },
        };
        f.status = mail.status();
        f.mail = Some(mail);
        if let Some(page) = adopts {
            f.near = Some(Box::new(Near::adopt(birth, target, page)));
            f.status = f.mail.as_ref().map(|m| m.status()).unwrap_or_default();
            return;
        }
        self.show(index, birth, State::default(), target);
    }

    /// Has a frame show a document: here if it is known to be a guest, else on a
    /// thread that waits for it.
    fn show(&mut self, index: usize, birth: Birth, state: State, target: Target) {
        let f = &mut self.list[index];
        let guest = target.inline.is_some() && target.maker.is_none() && self.origin.as_ref().is_some_and(|o| has_origin(&target.embedding, o)) && self.hosts.load(Ordering::Acquire);
        birth.mail.set_near(guest);
        if guest {
            f.near = Some(Box::new(Near::inline(birth, state, target)));
            return;
        }
        self.spawn(index, move || child::live(birth, state, target));
    }

    fn spawn(&mut self, index: usize, live: impl FnOnce() + Send + 'static) {
        let f = &mut self.list[index];
        let thread = std::thread::Builder::new().name("frame".into()).stack_size(8 << 20);
        match thread.spawn(lean_sys::same_job(live)) {
            Ok(thread) => {
                // The one before has nothing to do any more.
                let _ = f.thread.replace(thread).map(JoinHandle::join);
            }
            Err(_) => {
                f.mail = None;
                self.seat.group.empty(f.id);
                self.loads.push(f.node);
            }
        }
    }

    // ----- guests -----

    /// The runtime has fired `load` at a new element with an empty document.
    /// Returns whether it may do so.
    pub fn tell_empty(&mut self, node: NodeId) -> bool {
        let may = self.launch.is_some() && self.list.iter().all(|f| f.node != node);
        if may {
            self.told.push(node);
        }
        may
    }

    /// The frames without a document of their own that script may have filled
    /// since `ran`.
    fn unlooked(&mut self, ran: u64) -> Vec<(NodeId, u32)> {
        if self.looked.replace(ran) == Some(ran) {
            return Vec::new();
        }
        let is_empty = |f: &&Frame| f.mail.is_none() && f.waiting.is_none() && !f.refused;
        self.list.iter().filter(is_empty).map(|f| (f.node, f.id)).collect()
    }

    /// Gives the empty document of a frame a session of its own, as script has
    /// put something into it. It stays as it is, with the policies `page` that
    /// it has.
    fn adopt(&mut self, doc: &Document, node: NodeId, page: Arc<PageSecurity>, around: &PageSecurity) {
        let Some(index) = self.list.iter().position(|f| f.node == node && f.mail.is_none()) else { return };
        let to = Navigation { initiator: Some(around.as_initiator()), ..Navigation::to("about:blank") };
        let target = Target { to, inline: None, maker: None, step: Step::New, embedding: self.embedding(doc, node, around) };
        self.start(index, target, Some(page));
    }

    /// When a guest has something to do.
    pub fn due(&self, now: Instant) -> Option<Instant> {
        if !self.dying.is_empty() {
            return Some(now);
        }
        self.list.iter().filter_map(|f| f.near.as_ref()?.due(now)).min()
    }

    /// Takes the guests that have something to do.
    fn take_due(&mut self, now: Instant) -> Vec<(u32, Box<Near>)> {
        let due = |f: &Frame| f.near.as_ref().is_some_and(|n| n.due(now).is_some_and(|at| at <= now));
        self.list.iter_mut().filter(|f| due(f)).filter_map(|f| Some((f.id, f.near.take()?))).collect()
    }

    /// Takes all guests, as the document ends, or those that have to end.
    fn take_guests(&mut self, all: bool) -> Vec<Near> {
        let mut out = std::mem::take(&mut self.dying);
        if all {
            for f in &mut self.list {
                f.mail.iter().for_each(|m| m.end());
                out.extend(f.near.take().map(|n| *n));
            }
        }
        out
    }

    fn put_back(&mut self, id: u32, result: Result<Near, Leave>) {
        // It may show something else by now.
        let index = self.list.iter().position(|f| {
            let mail = match &result {
                Ok(near) => near.mail(),
                Err(leave) => &leave.birth.mail,
            };
            f.id == id && f.mail.as_ref().is_some_and(|m| Arc::ptr_eq(m, mail))
        });
        match (result, index) {
            (Ok(near), Some(i)) => self.list[i].near = Some(Box::new(near)),
            (Ok(near), None) => self.dying.push(near),
            (Err(Leave { birth, state, next: Some(next) }), Some(i)) if !birth.mail.is_ended() => {
                birth.mail.set_near(false);
                self.spawn(i, move || child::live_on(birth, state, next));
            }
            (Err(_), Some(i)) => {
                // There is nothing to wait for.
                if self.list[i].mail.take().is_some() {
                    self.seat.group.empty(self.list[i].id);
                    self.loads.push(self.list[i].node);
                }
            }
            (Err(_), None) => {}
        }
    }

    /// Script has just set `src` of an element, perhaps to what it was: its
    /// document is loaded again.
    pub fn renew(&mut self, node: NodeId) {
        if let Some(f) = self.list.iter_mut().find(|f| f.node == node) {
            f.source = 0;
        }
        self.stale = true;
        self.set.retain(|s| s.0 != node);
        self.set.push((node, self.seat.group.tick()));
    }

    /// The elements that have a frame, and which.
    pub fn own(&self) -> Vec<(NodeId, u32)> {
        self.list.iter().map(|f| (f.node, f.id)).collect()
    }

    /// Those of them without a document of their own, and whether none is on its
    /// way.
    pub fn empties(&self) -> Vec<(NodeId, u32, bool)> {
        let idle = |f: &Frame| f.mail.is_none() && f.waiting.is_none();
        let group = &self.seat.group;
        self.list.iter().filter(|f| idle(f) || group.origin(f.id).is_none()).map(|f| (f.node, f.id, idle(f))).collect()
    }

    pub fn nodes(&self) -> Vec<NodeId> {
        self.list.iter().map(|f| f.node).collect()
    }

    /// Whether the size of a frame is not known yet.
    pub fn wants_places(&self) -> bool {
        self.list.iter().any(|f| f.size.is_none())
    }

    /// Tells all frames where they are.
    pub fn place(&mut self, place: impl Fn(NodeId) -> Place) {
        for i in 0..self.list.len() {
            let at = place(self.list[i].node);
            let f = &mut self.list[i];
            let size = Viewport { width: at.size.0.max(1.0), height: at.size.1.max(1.0), device_pixel_ratio: at.ratio };
            // Until it knows its place a frame takes itself to be seen.
            let is_first = f.size.is_none();
            if f.embedder_dark != at.embedder_dark {
                f.embedder_dark = at.embedder_dark;
                if let Some(mail) = &f.mail {
                    mail.order(Order::EmbedderDark(at.embedder_dark));
                }
            }
            if f.size != Some(size) {
                f.size = Some(size);
                if let Some(mail) = &f.mail {
                    mail.order(Order::Size(size));
                }
            }
            if f.shown != at.shown || is_first {
                f.shown = at.shown;
                if let Some(mail) = &f.mail {
                    mail.order(Order::Shown(at.shown));
                }
            }
            if at.near {
                // As with others, the document decides now what may be shown.
                if let Some(wish) = f.waiting.take() {
                    self.seat.group.ask(f.id, wish);
                }
            }
        }
    }

    /// Which window a `target` means. A name that nobody has means this one, though
    /// by the standard it is that of a new tab.
    pub fn goal(&self, name: &str) -> Goal {
        self.known_goal(name).unwrap_or(Goal::Here)
    }

    /// The same; `None` for a name that nobody has.
    pub fn known_goal(&self, name: &str) -> Option<Goal> {
        let seat = &self.seat;
        let window = |id: u32| if id == seat.me { Goal::Here } else { Goal::Window(id) };
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "" | "_self" => Goal::Here,
            "_blank" => Goal::NewTab,
            "_top" => window(TOP),
            "_parent" => window(seat.group.around(seat.me).unwrap_or(seat.me)),
            _ => window(seat.group.find(seat.me, name.trim())?),
        })
    }

    /// The elements whose frame another process shows, and the numbers of these.
    pub fn far(&self) -> Vec<(NodeId, u32)> {
        self.list.iter().filter_map(|f| Some((f.node, f.mail.as_ref()?.far()?))).collect()
    }

    /// The elements whose frame this process shows and that have such frames in them, and
    /// where these are, relative to the frame of the element.
    pub fn far_within(&self) -> Vec<(NodeId, Vec<lean_ipc::far_frame::Place>)> {
        let near = self.list.iter().filter_map(|f| Some((f.node, f.mail.as_ref().filter(|m| m.far().is_none())?.places())));
        near.filter(|(_, places)| !places.is_empty()).collect()
    }

    // ----- what frames send -----

    /// Whether a frame has sent something.
    pub fn has_mail(&self) -> bool {
        self.list.iter().any(|f| f.mail.as_ref().is_some_and(|m| m.is_full())) || self.is_asking()
    }

    /// Whether a frame is to be led elsewhere.
    pub fn is_asking(&self) -> bool {
        !self.list.is_empty() && self.seat.group.is_asking(self.seat.me)
    }

    /// Frames outside the screen may never have painted. The browser
    /// collects pictures from other processes separately.
    pub fn request_print_pictures(&self, done: &std::sync::mpsc::Sender<()>) -> bool {
        let mut guests = false;
        for frame in &self.list {
            let Some(mail) = &frame.mail else { continue };
            if !frame.shown && mail.document() != 0 && mail.far().is_none() {
                guests |= frame.near.is_some();
                mail.order(Order::ForPrint(done.clone()));
            }
        }
        guests
    }

    /// Takes what frames have sent, pictures right to the canvases. Returns
    /// whether there was anything.
    pub fn receive(&mut self, canvases: &mut Canvases) -> bool {
        let mut any = false;
        let mut late = Vec::new();
        for (index, f) in self.list.iter_mut().enumerate() {
            let Some(mail) = &f.mail else { continue };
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
            }
            if let Some(handed) = parcel.handed {
                if self.hosts.load(Ordering::Acquire) {
                    let _ = f.thread.take().map(JoinHandle::join);
                    mail.set_near(true);
                    f.near = Some(Box::new(Near::of(*handed)));
                } else {
                    late.push((index, handed));
                }
            }
            if let Some(p) = parcel.picture {
                canvases.show_frame(f.node, surface, p);
            }
        }
        for (index, handed) in late {
            let (birth, state, here) = handed.split();
            self.spawn(index, move || child::live_on(birth, state, here));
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

    pub fn take_letters(&self) -> Vec<Letter> {
        self.seat.group.letters(self.seat.me, self.seat.document)
    }

    /// Whether `load` of the document has to wait for a frame.
    pub fn is_loading(&self) -> bool {
        !self.loads.is_empty() || self.list.iter().any(|f| {
                let status = f.mail.as_ref().map(|m| m.status());
                status.is_some_and(|s| s.loads == 0 && !s.settled || s.loads != f.status.loads)
            })
    }

    /// Whether something may still change in a frame soon.
    pub fn is_busy(&self) -> bool {
        self.list.iter().any(|f| f.mail.as_ref().is_some_and(|m| m.status().busy || m.is_full())) || self.is_asking() || self.seat.group.is_writing()
    }

    /// Whether a frame must not be thrown away.
    pub fn is_held(&self) -> bool {
        self.list.iter().any(|f| f.mail.as_ref().is_some_and(|mail| mail.status().held))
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

    /// The number of the document in a frame, if there is one.
    pub fn document(&self, node: NodeId) -> Option<u64> {
        let mail = self.list.iter().find(|f| f.node == node)?.mail.as_ref()?;
        Some(mail.document()).filter(|d| *d != 0)
    }

    /// The scrollbars seen in frames.
    pub fn bars(&self) -> Vec<(NodeId, Vec<Bar>)> {
        let of = |f: &Frame| f.mail.as_ref().filter(|_| f.shown).map(|m| (f.node, m.bars()));
        self.list.iter().filter_map(of).filter(|b| !b.1.is_empty()).collect()
    }

    /// The controls of players seen in frames.
    pub fn players(&self) -> Vec<(NodeId, Vec<PlayerControls>)> {
        let of = |f: &Frame| f.mail.as_ref().filter(|_| f.shown).map(|m| (f.node, m.players()));
        self.list.iter().filter_map(of).filter(|p| !p.1.is_empty()).collect()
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

    pub fn cover(&mut self, on: bool) {
        self.covered = on;
        for mail in self.list.iter().filter_map(|f| f.mail.as_ref()) {
            mail.order(Order::Covered(on));
        }
    }

    pub fn dark_mode(&mut self, on: bool) {
        if let Some(launch) = &mut self.launch {
            launch.options.dark = on;
        }
        for mail in self.list.iter().filter_map(|f| f.mail.as_ref()) {
            mail.order(Order::DarkMode(on));
        }
    }

    pub fn reduce_motion(&mut self, on: bool) {
        if let Some(launch) = &mut self.launch {
            launch.options.reduced_motion = on;
        }
        for mail in self.list.iter().filter_map(|f| f.mail.as_ref()) {
            mail.order(Order::ReduceMotion(on));
        }
    }

    pub fn freeze(&self) {
        for mail in self.list.iter().filter_map(|f| f.mail.as_ref()) {
            mail.order(Order::Freeze);
        }
    }

    /// The same for memory that they can do without.
    pub fn relieve(&self, pressure: MemoryPressure) {
        for mail in self.list.iter().filter_map(|f| f.mail.as_ref()) {
            mail.order(Order::Relieve(pressure));
        }
    }

    /// Whether script leads another document elsewhere.
    pub fn has_leads(&self) -> bool {
        self.desk.borrow().has_leads(self.seat.me)
    }

    /// Passes on that a document is led elsewhere. If it is the page itself,
    /// and this is its document, returns where.
    pub fn lead(&self, lead: Lead) -> Option<(Navigation, Step)> {
        let Lead { whom, to, step, at, by, made } = lead;
        let id = match whom {
            Whom::Window(id) => id,
            Whom::Within(_, node) => self.list.iter().find(|f| f.node == node)?.id,
        };
        if id != TOP {
            let (inline, maker) = match made {
                Some(Made { inline: Some(inline), maker }) => (Some(inline), Some(maker)),
                // It may be there for others of the origin. Nothing is lost for
                // that.
                Some(_) => {
                    self.desk.borrow_mut().notes.push("a frame stays as it is: its document has no such blob: URL".into());
                    return None;
                }
                None => (None, None),
            };
            self.seat.group.ask(id, Wish { to, inline, maker, step, at, by });
        } else if self.seat.me == TOP {
            return Some((to, step));
        } else {
            self.seat.group.leave(self.seat.me, self.seat.document, to);
        }
        None
    }

    /// Has the frames of this document show what they are led to, unless
    /// something else was asked for since or who wanted it is gone.
    pub fn grant(&mut self, doc: &Document, page: &PageSecurity) {
        let mut last: Vec<(usize, Wish)> = Vec::new();
        for (id, wish) in self.seat.group.wishes(self.seat.me) {
            let Some(i) = self.list.iter().position(|f| f.id == id && f.heeds(&wish)) else { continue };
            last.retain(|l| l.0 != i);
            last.push((i, wish));
        }
        for (i, wish) in last {
            let f = &mut self.list[i];
            (f.asked, f.lazy, f.waiting) = (wish.at, false, None);
            let node = f.node;
            let target = self.target(doc, node, page, wish);
            self.send(i, target);
        }
    }
}

/// Gives those empty documents in a document a session that script has filled,
/// by `document.write` or otherwise. `js` is the document around them.
pub(crate) fn adopt_filled(services: &RefCell<Services>, js: &Js) {
    let empty = services.borrow_mut().frames.unlooked(js.ran());
    if empty.is_empty() {
        return;
    }
    let me = services.borrow().frames.seat.me;
    for (node, id) in empty {
        let Some(page) = js.page(|rt| js.windows().borrow().filled(rt, js.frame(), me, id, node)) else { continue };
        js.with_document(|doc| {
            let services = &mut *services.borrow_mut();
            let around = services.page.security.clone();
            services.frames.adopt(doc, node, page, &around);
        });
    }
}

/// Has the guests of a document do what is due. `js` is that document.
pub(crate) fn step_guests(services: &RefCell<Services>, js: &Js, now: Instant) {
    adopt_filled(services, js);
    end_guests(services, false);
    let due = services.borrow_mut().frames.take_due(now);
    // Their scripts may ask for anything of this document.
    for (id, near) in due {
        let result = near.step(js);
        services.borrow_mut().frames.put_back(id, result);
    }
    end_guests(services, false);
}

/// Ends the guests whose frame is gone, or all of them.
pub(crate) fn end_guests(services: &RefCell<Services>, all: bool) {
    let guests = services.borrow_mut().frames.take_guests(all);
    guests.into_iter().for_each(Near::close);
}

#[cfg(test)]
mod blob_tests {
    use super::*;

    /// A page can have many frames with one large blob, or with one each.
    #[test]
    fn blobs_are_looked_up_once_and_for_few() {
        let lacking = |url: &dyn Fn(usize) -> String| {
            let page: String = (0..400).map(|i| format!("<iframe src='{}'></iframe>", url(i))).collect();
            Frames::default().lacking_blobs(&lean_dom::parse_html(page.as_bytes(), None))
        };
        assert_eq!(lacking(&|i| format!("blob:http://a.test/1#{i}")), ["blob:http://a.test/1"]);
        assert_eq!(lacking(&|i| format!("blob:http://a.test/{i}")).len(), MAX_FRAMES);
        assert!(lacking(&|i| format!("/{i}")).is_empty());
        assert!(lacking(&|_| "blob:http://a.test/1' srcdoc='".into()).is_empty());
    }
}
