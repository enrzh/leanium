//! The windows of a page as the script engine of one of its documents has them.
//!
//! `lean_js` keeps the documents of a page as a tree and makes the windows from
//! that: `parent`, `top`, `frames`, `closed`, names, and who may touch what. A
//! document that another engine has is in the tree as well, as an empty one
//! with the origin of the real one: a stand-in. What script posts to it is
//! passed on (`frames.js`), and so is where it is led.
//!
//! In the engine of a frame, the page at the top is a stand-in too. The frame
//! is in it, or in the one of the document around it.
//!
//! Frames of the same origin as the document around them live in its engine
//! instead ([`Windows::settle`]): their documents are in the tree themselves.
//! All real documents of an engine have one origin, and form a tree without
//! gaps below the one it was made for.
//!
//! A stand-in costs some 40 KB, and 0.3 MB more once script runs in it. That is
//! needed to hear a message, as the engine drops those to a document without
//! script. So it is done for the documents around this one, for its frames, for the
//! first [`MAX_PEERS`] frames beside it that have its origin (the parts of one form or
//! player, which talk to each other), and for those that have sent something; others
//! cannot be written to first.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_dom::{atoms as a, Document, NodeId};
use lean_style::Url;
use lean_js::{
    ContentCheck, DomView, FrameId, FrameInit, FrameOrigin, HostArg, JsError, JsHost, JsRuntime, JsValue, LogLevel,
    NavigationKind, NavigationRequest, TrustedTypes, Waker,
};

use super::blank::{self, blank};
use super::group::{Group, Letter, Spot, TOP};
use super::lead::Made;
use super::{rules_of, Asker, Inline, Lead, Step, Whom};
use crate::canvas::SharedCanvases;
use crate::clock::Clock;
use crate::engine::Js;
use crate::script_host::Services;
use crate::session::files::Lent;
use crate::security::{PageSecurity, ReferrerPolicy};
use crate::session::{js_string, random_name, resolve_link, Navigation};

/// Empty frames that are made before script asks for them. They show in
/// `window.length`.
const MAX_EMPTY: usize = 64;
/// Frames beside a document that it may write to first.
const MAX_PEERS: usize = 4;
/// Frames that are led elsewhere at the same time.
const MAX_LEADS: usize = 200;

/// What the stand-ins of an engine have to say.
#[derive(Default)]
pub(crate) struct Desk {
    leads: Vec<Lead>,
    /// The real documents of the engine.
    reals: BTreeSet<u32>,
    /// What empty documents begin with that are not made yet.
    pub blanks: BTreeMap<u32, blank::Origin>,
    /// For the console.
    pub notes: Vec<String>,
    /// Whose script runs in a frame of the engine.
    speakers: BTreeMap<FrameId, Speaker>,
    /// Documents whose script has asked for the window of an empty frame, which
    /// may not be among the speakers yet.
    opened: Vec<Weak<RefCell<Services>>>,
    /// The files that the user has chosen in the documents of the engine.
    pub lent: Lent,
    /// What was submitted and put into file controls in documents before they
    /// had a session.
    pub left: BTreeMap<u32, blank::Left>,
    /// The empty documents that may be filled.
    waiting: Vec<Waiting>,
}

/// A document that waits for something in it.
struct Waiting {
    whom: Whom,
    host: Weak<RefCell<Box<dyn JsHost>>>,
    /// Ends with the host.
    legacy: Weak<RefCell<blank::Legacy>>,
}

/// A document whose script may lead others elsewhere.
#[derive(Clone)]
struct Speaker {
    services: Weak<RefCell<Services>>,
    /// They are its own, not those of the document around an empty one.
    own: bool,
}

impl Desk {
    pub(super) fn note_blank(&mut self, whom: Whom, host: &Rc<RefCell<Box<dyn JsHost>>>, legacy: &Rc<RefCell<blank::Legacy>>) {
        self.waiting.retain(|w| w.host.strong_count() > 0);
        self.waiting.push(Waiting { whom, host: Rc::downgrade(host), legacy: Rc::downgrade(legacy) });
    }

    /// The empty document of a frame, by its number or its element.
    fn find_blank(&self, me: u32, id: u32, element: NodeId) -> Option<&Waiting> {
        let is_it = |w: &&Waiting| w.host.strong_count() > 0 && (w.whom == Whom::Window(id) || w.whom == Whom::Within(me, element));
        self.waiting.iter().rev().find(is_it)
    }

    /// The script in a frame is that of a document.
    pub fn speak(&mut self, frame: FrameId, services: &Rc<RefCell<Services>>) {
        self.speakers.insert(frame, Speaker { services: Rc::downgrade(services), own: true });
    }

    /// Whether script of the document itself asks.
    pub fn is_own(&self, request: &NavigationRequest, services: &Rc<RefCell<Services>>) -> bool {
        let speaker = self.speakers.get(&request.initiator);
        speaker.is_some_and(|s| s.own && s.services.as_ptr() == Rc::as_ptr(services))
    }

    /// Script has asked for the window of a new empty frame in a document.
    pub fn open(&mut self, services: &Rc<RefCell<Services>>) {
        self.opened.retain(|o| o.strong_count() > 0 && o.as_ptr() != Rc::as_ptr(services));
        self.opened.push(Rc::downgrade(services));
    }

    /// The documents of which one asks, and whether it is script of its own.
    fn askers(&self, request: &NavigationRequest) -> (bool, Vec<Rc<RefCell<Services>>>) {
        match self.speakers.get(&request.initiator) {
            Some(s) => (s.own, s.services.upgrade().into_iter().collect()),
            // Without a number yet, it is an empty document that script has just
            // made in one of these.
            None => (false, self.opened.iter().filter_map(Weak::upgrade).collect()),
        }
    }

    /// Where a script leads another document: with the referrer of its own, and
    /// only if that may do so now. What the script engine has checked are the
    /// sandboxes; what else counts is known here, for each document on its own.
    pub fn judge(&self, whom: Whom, request: &NavigationRequest) -> Option<Lead> {
        let (own, askers) = self.askers(request);
        let step = if request.kind == NavigationKind::Push { Step::New } else { Step::Same };
        let mut lead = None;
        for services in &askers {
            let services = services.borrow();
            let asker = if own { Asker::of(&services) } else { Asker::within(&services) };
            let page = &services.page.security;
            let mut initiator = page.as_initiator();
            // It may have given itself another one of its origin.
            if let Some(url) = Url::parse(request.initiator_url).ok().filter(|u| own && !matches!(u.scheme(), "about" | "data")) {
                initiator.url = url;
            }
            if askers.len() > 1 {
                // Nobody knows which. All of them must be allowed to, and none
                // is named.
                initiator.referrer_policy = ReferrerPolicy::NoReferrer;
            }
            // Another document may not even know of a `blob:` URL.
            let itself = own && whom == Whom::Window(services.frames.seat.me);
            let blob = || Url::parse(request.url).ok().filter(|u| itself && u.scheme() == "blob");
            let url = resolve_link(page.url(), page.url(), request.url).or_else(blob)?;
            // Script may take the URL back at once, so what counts is what it
            // stands for now.
            let made = (url.scheme() == "blob").then(|| Made {
                maker: request.blob.and_then(|b| rules_of(&services, b)).unwrap_or_else(|| page.clone()),
                inline: request.blob.map(|b| Arc::new(Inline::Blob(url.clone(), Arc::new(b.clone())))),
            });
            let to = Navigation { url: url.into(), initiator: Some(initiator), ..Navigation::default() };
            lead = Some(Lead { made, ..asker.lead(whom, to, step, request.needs_activation)? });
        }
        lead
    }

    /// Keeps a lead until the session of a document looks. Only the last one for
    /// each frame counts.
    pub fn post(&mut self, lead: Lead) {
        self.leads.retain(|l| l.whom != lead.whom);
        if self.leads.len() >= MAX_LEADS {
            self.leads.remove(0);
        }
        self.leads.push(lead);
    }

    /// Whether a document, by its number, has led its own frame elsewhere since
    /// `at`. A `blob:` URL that stands for nothing leads nowhere.
    pub fn is_led(&self, id: u32, document: u64, at: u64) -> bool {
        let somewhere = |l: &Lead| l.made.as_ref().is_none_or(|m| m.inline.is_some());
        self.leads.iter().any(|l| l.whom == Whom::Window(id) && l.by == Some(document) && l.at > at && somewhere(l))
    }

    fn is_for(lead: &Lead, me: u32) -> bool {
        !matches!(lead.whom, Whom::Within(around, _) if around != me)
    }

    pub fn has_leads(&self, me: u32) -> bool {
        self.leads.iter().any(|l| Desk::is_for(l, me))
    }

    /// Takes the leads that the session of `me` can pass on. Which frame is that
    /// of an element is only known to the document around it.
    pub fn take_leads(&mut self, me: u32) -> Vec<Lead> {
        let (mine, others) = std::mem::take(&mut self.leads).into_iter().partition(|l| Desk::is_for(l, me));
        self.leads = others;
        mine
    }
}

/// The host of a stand-in.
struct StandIn {
    id: u32,
    /// The document that the engine is there for.
    me: u32,
    /// Who may read what is sent there: an origin, or `*`.
    target: String,
    group: Arc<Group>,
    desk: Rc<RefCell<Desk>>,
    /// Those of the engine, if this stands for the page.
    clock: Option<(Clock, Waker)>,
}

impl JsHost for StandIn {
    // No script of a page runs in it, only `frames.js`: all that could become
    // some is refused, first of all `javascript:` URLs.
    fn has_content_policy(&mut self) -> bool {
        true
    }

    fn allows(&mut self, _: &ContentCheck) -> bool {
        false
    }

    /// As [`allows`](JsHost::allows) refuses it all, nothing is left to ask for.
    /// The engine takes the strictest of its documents for those that are gone,
    /// and this one must not decide that.
    fn trusted_types(&mut self) -> TrustedTypes {
        TrustedTypes::Free
    }

    fn allows_trusted_policy(&mut self, _: &str, _: bool) -> bool {
        false
    }

    fn trusted_types_violated(&mut self, _: &str, _: &str) {}

    fn worker_trusted_types(&mut self, _: u32, _: &str) -> Option<TrustedTypes> {
        Some(TrustedTypes::Required)
    }

    fn worker_types_violated(&mut self, _: u32, _: &str, _: &str) {}

    fn worker_allows_policy(&mut self, _: u32, _: &str, _: bool) -> bool {
        false
    }

    /// `frames.js` has a letter for the document that this stands for.
    fn told(&mut self, _: &DomView, name: &str, values: &[HostArg]) -> JsValue {
        let texts = values.iter().filter_map(|v| match v {
            HostArg::Value(JsValue::String(s)) => Some(s.as_str()),
            _ => None,
        });
        let desk = &mut *self.desk.borrow_mut();
        // The path of the window that has written, if it has one.
        let (path, origin, target, port, text) = match (name, &texts.collect::<Vec<_>>()[..]) {
            ("message", &[path, origin, text]) => (path, origin.to_owned(), self.target.clone(), None, text),
            ("port", &[port, text]) => ("", String::new(), "*".to_owned(), Some(port.to_owned()), text),
            _ => return JsValue::Undefined,
        };
        // They all have one origin, so a wrong one of them would be no harm.
        let path = path.split('.').map_while(|i| i.parse().ok());
        let from = Some(()).filter(|()| desk.reals.len() > 1).and_then(|()| self.group.at(path));
        let from = from.filter(|id| desk.reals.contains(id)).unwrap_or(self.me);
        let letter = Letter { from, origin, target, port, text: text.to_owned() };
        if !self.group.post(self.id, letter) {
            desk.notes.push("a message to another frame was lost, as it does not read them".into());
        }
        JsValue::Undefined
    }

    fn log(&mut self, _: LogLevel, _: &str) {}

    fn uncaught(&mut self, _: &JsError) {}

    fn navigate(&mut self, request: &NavigationRequest) -> bool {
        let desk = &mut *self.desk.borrow_mut();
        let lead = desk.judge(Whom::Window(self.id), request);
        lead.into_iter().for_each(|l| desk.post(l));
        true
    }

    fn now(&mut self) -> f64 {
        self.clock.as_ref().map_or(0.0, |(c, _)| c.now().as_secs_f64() * 1000.0)
    }

    fn unix_time_origin(&mut self) -> Option<f64> {
        self.clock.as_ref()?.0.unix_origin()
    }

    fn waker(&mut self) -> Option<Waker> {
        self.clock.as_ref().map(|(_, w)| w.clone())
    }
}

/// Whether there is more in a document than in an empty one.
fn is_filled(doc: &Document) -> bool {
    let is_bare = |n: &NodeId| doc.is_element(*n) && doc.attrs(*n).next().is_none();
    let known = [a::HTML, a::HEAD, a::BODY];
    doc.descendants(doc.root()).any(|n| {
        (doc.is_element(n) || doc.text(n).is_some()) && !(is_bare(&n) && doc.tag(n).is_some_and(|t| known.contains(&t)))
    })
}

fn empty() -> Document {
    lean_dom::parse_html(b"", None)
}

/// Whether script may ask for the window of an element.
pub(crate) fn may_open(view: &DomView, element: NodeId) -> bool {
    view.document.tag(element) == Some(a::IFRAME) && view.document.is_html_element(element)
}

struct Known {
    frame: FrameId,
    /// The frame it is in, and its element there.
    parent: FrameId,
    element: NodeId,
    name: String,
    origin: Option<Option<String>>,
    /// Script runs in it.
    stirs: bool,
    /// See [`hollow`].
    hollow: bool,
}

/// An empty document in the place of one that has ended, until the next one is
/// there. It has the origin of the document around it, but nobody finds
/// anything in it, and no script runs there: which sandbox and which policies
/// hold for the frame now is not known here.
fn hollow(desk: &Rc<RefCell<Desk>>, id: u32) -> FrameInit {
    blank(None, desk.clone(), Whom::Window(id))
}

/// Documents of frames that are gone, whose sessions have not heard of it yet.
pub(crate) type Left = Rc<RefCell<BTreeMap<FrameId, Document>>>;

/// The documents of the page in one engine.
pub(crate) struct Windows {
    group: Arc<Group>,
    me: u32,
    pub desk: Rc<RefCell<Desk>>,
    pub left: Left,
    /// What `frames.js` offers.
    api: String,
    version: Option<u64>,
    known: BTreeMap<u32, Known>,
    /// Documents that have written.
    wanted: BTreeSet<u32>,
    /// The elements in real documents that have a frame, and which.
    own: BTreeMap<u32, Vec<(NodeId, u32)>>,
}

impl Windows {
    pub fn new(group: Arc<Group>, me: u32) -> Windows {
        let desk = Desk { reals: BTreeSet::from([me]), ..Desk::default() };
        Windows {
            group,
            me,
            desk: Rc::new(RefCell::new(desk)),
            left: Left::default(),
            api: random_name(),
            version: None,
            known: BTreeMap::new(),
            wanted: BTreeSet::new(),
            own: BTreeMap::new(),
        }
    }

    /// The host of an engine that is made for a frame, its document and URL.
    pub fn top(&self, clock: Clock, waker: Waker) -> (Box<dyn JsHost>, Document, String) {
        let (_, all) = self.group.sight(self.me, &self.wanted);
        let origin = all.first().and_then(|s| s.origin.clone());
        let (url, target) = place_of(&origin);
        let host = StandIn {
            id: TOP,
            me: self.me,
            target,
            group: self.group.clone(),
            desk: self.desk.clone(),
            clock: Some((clock, waker)),
        };
        (Box::new(host), empty(), url)
    }

    /// Whether the documents of the page are others than at the last
    /// [`sync`](Self::sync).
    pub fn is_stale(&self) -> bool {
        self.version != Some(self.group.version())
    }

    /// Puts the document of the engine in its place.
    ///
    /// # Errors
    ///
    /// If there is no such place any more.
    pub fn enter(&mut self, js: &mut JsRuntime, init: FrameInit) -> Result<FrameId, String> {
        self.version = None;
        let mut init = init;
        let is_strange = |around| self.group.origin(around) != self.group.origin(self.me);
        if init.url.starts_with("blob:") && init.origin == FrameOrigin::Parent && self.group.around(self.me).is_none_or(is_strange) {
            // Not the one around has made it, but the document that was here
            // before. The URL has the origin of that.
            init.origin = FrameOrigin::Url;
        }
        let mut init = Some(init);
        let known = self.follow(js, &mut init);
        known.ok_or_else(|| "the frame is gone".to_owned())
    }

    fn is_real(&self, id: u32) -> bool {
        id == self.me || self.desk.borrow().reals.contains(&id)
    }

    /// Says which elements of a real document have a frame.
    pub fn set_own(&mut self, id: u32, own: Vec<(NodeId, u32)>) {
        if self.is_real(id) && self.own.get(&id).map_or(!own.is_empty(), |o| *o != own) {
            self.own.insert(id, own);
            self.version = None;
        }
    }

    /// Whether a frame needs an empty document. `idle` says that none is on its
    /// way.
    pub fn wants_blank(&self, id: u32, idle: bool) -> bool {
        self.known.get(&id).is_none_or(|k| idle && (k.hollow || k.origin.is_some()))
    }

    /// Gives a frame of a real document a real one, with the same origin.
    ///
    /// # Errors
    ///
    /// If there is no such frame, or the engine has too many.
    pub fn settle(&mut self, js: &mut JsRuntime, id: u32, init: FrameInit) -> Result<FrameId, String> {
        let gone = || "the frame is gone".to_owned();
        let around = self.group.around(id).filter(|a| *a != id && self.is_real(*a)).ok_or_else(gone)?;
        let parent = if around == self.me { self.home() } else { self.known.get(&around).map(|k| k.frame) };
        let parent = parent.ok_or_else(gone)?;
        let own = self.own.get(&around).ok_or_else(gone)?;
        let element = own.iter().find(|o| o.1 == id).ok_or_else(gone)?.0;
        let name = self.group.name(id);
        let frame = match self.known.get(&id).map(|k| k.frame).or_else(|| js.frame_of(parent, element)) {
            Some(frame) => {
                self.clear(js, frame);
                js.navigate_frame(frame, init).map(|_| frame)
            }
            None => js.create_frame(parent, element, init),
        };
        let frame = frame.map_err(|e| e.to_string())?;
        let origin = self.group.origin(id);
        self.known.insert(id, Known { frame, parent, element, name, origin, stirs: true, hollow: false });
        self.desk.borrow_mut().reals.insert(id);
        self.version = None;
        Ok(frame)
    }

    /// The document of a frame if it is in this engine itself, with its own
    /// policies. There may be a stand-in for others, of which only the origin is
    /// known.
    pub fn document(&self, js: &mut JsRuntime, id: u32) -> Option<FrameId> {
        if id == self.me {
            return self.home();
        }
        if self.is_real(id) {
            return self.known.get(&id).map(|k| k.frame);
        }
        let around = self.group.around(id).filter(|a| *a != id && self.is_real(*a))?;
        let parent = if around == self.me { self.home() } else { self.known.get(&around).map(|k| k.frame) }?;
        let element = self.own.get(&around)?.iter().find(|o| o.1 == id)?.0;
        // An empty one that has the policies of the one around it.
        self.desk.borrow().find_blank(around, id, element)?.legacy.upgrade()?;
        js.frame_of(parent, element)
    }

    /// The policies of the empty document in an element of the document `me`, if
    /// script has put something into it.
    pub fn filled(&self, js: &mut JsRuntime, parent: FrameId, me: u32, id: u32, element: NodeId) -> Option<Arc<PageSecurity>> {
        let legacy = self.desk.borrow().find_blank(me, id, element)?.legacy.upgrade()?;
        let page = legacy.borrow().page.clone();
        let frame = js.frame_of(parent, element)?;
        js.in_frame(frame, |js| js.with_document(is_filled))?.then_some(page)
    }

    /// What script has drawn on in the empty document of a frame, before
    /// [`adopt`](Self::adopt).
    pub fn canvases(&self, id: u32) -> Option<SharedCanvases> {
        let around = self.group.around(id)?;
        let element = self.own.get(&around)?.iter().find(|o| o.1 == id)?.0;
        let legacy = self.desk.borrow().find_blank(around, id, element)?.legacy.upgrade()?;
        let canvases = legacy.borrow().canvases.clone();
        canvases
    }

    /// Makes the empty document of a frame a real one, as it is: from now on
    /// `host` answers for it. The forms that were submitted in it go to
    /// [`Desk::left`].
    ///
    /// # Errors
    ///
    /// If there is no such document any more.
    pub fn adopt(&mut self, js: &mut JsRuntime, id: u32, host: Box<dyn JsHost>) -> Result<FrameId, String> {
        let gone = || "the frame is gone".to_owned();
        let around = self.group.around(id).filter(|a| *a != id && self.is_real(*a)).ok_or_else(gone)?;
        let parent = if around == self.me { self.home() } else { self.known.get(&around).map(|k| k.frame) };
        let parent = parent.ok_or_else(gone)?;
        let element = self.own.get(&around).and_then(|own| own.iter().find(|o| o.1 == id)).ok_or_else(gone)?.0;
        let frame = js.frame_of(parent, element).ok_or_else(gone)?;
        let place = self.desk.borrow().find_blank(around, id, element).and_then(|w| {
            let left = std::mem::take(&mut w.legacy.upgrade()?.borrow_mut().left);
            Some((w.host.upgrade()?, left))
        });
        let (place, left) = place.ok_or_else(gone)?;
        self.desk.borrow_mut().left.insert(id, left);
        // The old one may hold what is borrowed here.
        let old = place.replace(host);
        drop(old);
        let (name, origin) = (self.group.name(id), self.group.origin(id));
        self.known.insert(id, Known { frame, parent, element, name, origin, stirs: true, hollow: false });
        self.desk.borrow_mut().reals.insert(id);
        self.version = None;
        Ok(frame)
    }

    /// The real document of a frame has ended, with all that it was doing. What
    /// comes next has not begun yet.
    pub fn unsettle(&mut self, js: &mut JsRuntime, id: u32) {
        if id == self.me || !self.desk.borrow_mut().reals.remove(&id) {
            return;
        }
        self.own.remove(&id);
        self.version = None;
        if let Some(frame) = self.known.get(&id).map(|k| k.frame) {
            self.clear(js, frame);
        }
        if let Some(k) = self.known.get_mut(&id) {
            // An empty document is as it was with the first one.
            (k.origin, k.stirs, k.hollow) = (None, false, true);
            self.desk.borrow_mut().speakers.remove(&k.frame);
            let _ = js.navigate_frame(k.frame, hollow(&self.desk, id));
        }
    }

    /// Ends the documents below a frame, and keeps those that have a session.
    fn clear(&self, js: &mut JsRuntime, frame: FrameId) {
        for below in js.frames_below(frame).into_iter().rev() {
            self.let_go(js, below);
        }
    }

    fn let_go(&self, js: &mut JsRuntime, frame: FrameId) {
        let is_real = self.desk.borrow().reals.iter().any(|id| self.known.get(id).is_some_and(|k| k.frame == frame));
        if let Some(document) = js.drop_frame(frame).filter(|_| is_real) {
            self.left.borrow_mut().insert(frame, document);
        }
    }

    /// The frame of the document that the engine was made for.
    fn home(&self) -> Option<FrameId> {
        if self.me == TOP { Some(FrameId::MAIN) } else { self.known.get(&self.me).map(|k| k.frame) }
    }

    /// Makes the engine know the documents of the page as they are now.
    pub fn sync(&mut self, js: &Js) {
        if self.is_stale() {
            js.page(|js| self.follow(js, &mut None));
        }
    }

    fn follow(&mut self, js: &mut JsRuntime, enters: &mut Option<FrameInit>) -> Option<FrameId> {
        let reals = self.desk.borrow().reals.clone();
        let open: BTreeSet<u32> = self.wanted.union(&reals).copied().collect();
        let (version, all) = self.group.sight(self.me, &open);
        self.version = Some(version);
        self.wanted.retain(|id| all.iter().any(|s| s.id == *id));
        // Those in a frame that is gone are gone with it.
        let gone: Vec<u32> = self.known.keys().copied().filter(|id| !all.iter().any(|s| s.id == *id)).collect();
        for id in gone {
            if let Some(frame) = self.known.get(&id).map(|k| k.frame) {
                self.clear(js, frame);
                self.let_go(js, frame);
            }
            if let Some(k) = self.known.remove(&id) {
                {
                    let desk = &mut *self.desk.borrow_mut();
                    desk.reals.remove(&id);
                    desk.speakers.remove(&k.frame);
                }
                self.own.remove(&id);
            }
        }
        let mut entered = None;
        let mut around: BTreeMap<u32, FrameId> = BTreeMap::from([(TOP, FrameId::MAIN)]);
        let mut empties = 0;
        // The elements of stand-ins, in order.
        let mut orders: BTreeMap<FrameId, Vec<NodeId>> = BTreeMap::new();
        for spot in &all {
            if spot.id == TOP {
                self.note_top(spot);
                continue;
            }
            let Some(parent) = spot.around.and_then(|id| around.get(&id).copied()) else { continue };
            let mine = spot.around.is_some_and(|a| reals.contains(&a));
            if mine && spot.origin.is_none() {
                empties += 1;
                if empties > MAX_EMPTY && !self.known.contains_key(&spot.id) {
                    continue;
                }
            }
            let element = match self.known.get(&spot.id).map(|k| k.element) {
                Some(element) => element,
                None if mine => match spot.around.and_then(|a| self.own.get(&a)).and_then(|o| o.iter().find(|o| o.1 == spot.id)) {
                    Some(o) => o.0,
                    None => continue,
                },
                None => js.in_frame(parent, |js| js.with_document_mut(|d| add_element(d, &spot.name)))?,
            };
            if !mine {
                orders.entry(parent).or_default().push(element);
            }
            if spot.id == self.me {
                if let Some(init) = enters.take() {
                    let frame = js.create_frame(parent, element, init).ok()?;
                    let known = Known {
                        frame,
                        parent,
                        element,
                        name: spot.name.clone(),
                        origin: spot.origin.clone(),
                        stirs: true,
                        hollow: false,
                    };
                    self.known.insert(spot.id, known);
                    entered = Some(frame);
                }
            } else if !reals.contains(&spot.id) {
                self.stand_in(js, spot, parent, element, mine);
            }
            if let Some(k) = self.known.get(&spot.id) {
                around.insert(spot.id, k.frame);
            }
        }
        for (frame, elements) in orders {
            js.in_frame(frame, |js| js.with_document_mut(|d| arrange(d, &elements)));
        }
        let live: Vec<u32> = all.iter().filter(|s| self.must_hear(s, &all)).map(|s| s.id).collect();
        for id in live {
            self.wake(js, id);
        }
        entered
    }

    /// Whether script has to run in a stand-in.
    fn must_hear(&self, spot: &Spot, all: &[Spot]) -> bool {
        if self.is_real(spot.id) || spot.origin.is_none() {
            return false;
        }
        let mut at = Some(self.me);
        while let Some(id) = at {
            if id == spot.id {
                return true;
            }
            at = all.iter().find(|s| s.id == id).and_then(|s| s.around);
        }
        spot.around.is_some_and(|a| self.is_real(a)) || self.wanted.contains(&spot.id) || self.is_peer(spot, all)
    }

    /// Whether this is one of the first frames beside the document of the engine that
    /// have its origin, or none as it has none: those in a sandbox write to each other, too.
    fn is_peer(&self, spot: &Spot, all: &[Spot]) -> bool {
        let Some(me) = all.iter().find(|s| s.id == self.me).filter(|me| me.around.is_some()) else { return false };
        let is_beside = |s: &&Spot| s.id != me.id && s.around == me.around && s.origin.is_some() && s.origin == me.origin;
        all.iter().filter(is_beside).take(MAX_PEERS).any(|s| s.id == spot.id)
    }

    /// Notes the page at the top, in the engine of a frame.
    fn note_top(&mut self, spot: &Spot) {
        if self.me == TOP || self.known.contains_key(&TOP) {
            return;
        }
        // It has no element.
        let element = empty().root();
        let (frame, parent) = (FrameId::MAIN, FrameId::MAIN);
        let known =
            Known { frame, parent, element, name: String::new(), origin: spot.origin.clone(), stirs: false, hollow: false };
        self.known.insert(TOP, known);
    }

    /// Makes a stand-in, or gives it the origin that its document has now.
    fn stand_in(&mut self, js: &mut JsRuntime, spot: &Spot, parent: FrameId, element: NodeId, mine: bool) {
        let origin = self.desk.borrow_mut().blanks.remove(&spot.id).filter(|_| spot.origin.is_none() && mine);
        let is_blank = origin.is_some();
        let init = || {
            if spot.origin.is_none() && mine {
                return blank(origin, self.desk.clone(), Whom::Window(spot.id));
            }
            let (url, target) = place_of(&spot.origin);
            let host = StandIn {
                id: spot.id,
                me: self.me,
                target,
                group: self.group.clone(),
                desk: self.desk.clone(),
                clock: None,
            };
            FrameInit { origin: FrameOrigin::Url, ..FrameInit::new(Box::new(host), empty(), &url) }
        };
        let frame = match self.known.get(&spot.id) {
            Some(k) if k.origin == spot.origin && k.name == spot.name && !(k.hollow && is_blank) => return,
            Some(k) => Some(k.frame),
            // Script may have asked for it.
            None => js.frame_of(parent, element),
        };
        let named = || FrameInit { name: Some(spot.name.clone()), ..init() };
        // What script has done to an empty one stays.
        let kept = frame.is_some() && spot.origin.is_none() && !self.known.contains_key(&spot.id);
        let frame = match frame {
            Some(frame) if kept => Some(frame),
            Some(frame) => js.navigate_frame(frame, named()).is_ok().then_some(frame),
            None => js.create_frame(parent, element, named()).ok(),
        };
        if let Some(frame) = frame {
            let known = Known {
                frame,
                parent,
                element,
                name: spot.name.clone(),
                origin: spot.origin.clone(),
                stirs: false,
                hollow: spot.origin.is_none() && mine && !is_blank && !kept,
            };
            self.known.insert(spot.id, known);
            let desk = &mut *self.desk.borrow_mut();
            let around = desk.speakers.get(&parent).filter(|_| spot.origin.is_none() && mine);
            if let Some(around) = around.map(|s| Speaker { own: false, ..s.clone() }) {
                desk.speakers.insert(frame, around);
            } else {
                desk.speakers.remove(&frame);
            }
        }
    }

    /// Has a stand-in listen.
    fn wake(&mut self, js: &mut JsRuntime, id: u32) {
        let Some(k) = self.known.get_mut(&id).filter(|k| !k.stirs) else { return };
        let args = [self.api.clone(), format!("{}>{id}", self.me)].map(JsValue::String);
        // A sandbox without scripts does not have it; nobody could write.
        let _ = js.in_frame(k.frame, |js| js.bootstrap("frames", &args));
        k.stirs = true;
    }

    /// Has the stand-ins pass on what was posted to them. No task or timer of a
    /// real document runs meanwhile; microtasks that are left over do, as
    /// documents that can reach each other have one queue for these.
    pub fn hear_out(&self, js: &mut JsRuntime, most: Duration) {
        let end = Instant::now() + most;
        for (id, k) in &self.known {
            if k.stirs && k.origin.is_some() && !self.is_real(*id) {
                js.in_frame(k.frame, |js| js.run_alone(end.saturating_duration_since(Instant::now())));
            }
        }
    }

    /// Where a document is, as indices from the page on.
    fn path(&self, js: &mut JsRuntime, id: u32) -> Vec<usize> {
        let mut path = Vec::new();
        let mut at = self.known.get(&id);
        while let Some(k) = at.filter(|k| k.frame != FrameId::MAIN) {
            let all = js.in_frame(k.parent, |js| {
                js.with_document(|d| d.descendants(d.root()).filter(|&n| d.tag(n) == Some(a::IFRAME)).collect::<Vec<_>>())
            });
            let before = all.unwrap_or_default().into_iter().take_while(|n| *n != k.element);
            path.push(before.filter(|n| js.frame_of(k.parent, *n).is_some()).count());
            at = self.known.values().find(|p| p.frame == k.parent);
        }
        path.reverse();
        path
    }

    /// Brings a letter to the script of `me`, a real document.
    pub fn deliver(&mut self, js: &mut JsRuntime, me: u32, letter: &Letter) -> Result<(), JsError> {
        if self.wanted.insert(letter.from) || self.is_stale() {
            self.follow(js, &mut None);
        }
        if !self.is_real(me) {
            return Ok(());
        }
        let Some(k) = self.known.get(&letter.from) else { return Ok(()) };
        // It would have the origin of what the frame shows now.
        let origin = k.origin.clone().flatten().unwrap_or_else(|| "null".into());
        if letter.port.is_none() && letter.origin != origin {
            return Ok(());
        }
        let from = k.frame;
        let (api, text) = (&self.api, js_string(&letter.text));
        let source = match &letter.port {
            Some(port) => format!("{api}.port({},{text})", js_string(port)),
            None => format!("{api}.deliver({:?},{text})", self.path(js, me)),
        };
        js.in_frame(from, |js| js.eval(&source, "leanium:frames").map(drop)).unwrap_or(Ok(()))
    }
}

/// The URL that a stand-in has, which says no more than its origin, and who may
/// read what is sent to it.
fn place_of(origin: &Option<Option<String>>) -> (String, String) {
    match origin {
        Some(Some(origin)) => (format!("{origin}/"), origin.clone()),
        // Like no other.
        _ => ("data:,".into(), "*".into()),
    }
}

/// Adds the element of a frame to a stand-in.
fn add_element(d: &mut Document, name: &str) -> NodeId {
    let node = d.create_element("iframe");
    let _ = d.set_attr(node, "name", name);
    let root = d.document_element().unwrap_or(d.root());
    let _ = d.append_child(root, node);
    node
}

fn arrange(d: &mut Document, elements: &[NodeId]) {
    let root = d.document_element().unwrap_or(d.root());
    let now: Vec<NodeId> = d.children(root).filter(|&n| d.tag(n) == Some(a::IFRAME)).collect();
    if now == elements {
        return;
    }
    for &n in elements {
        let _ = d.append_child(root, n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_js::ContentKind;

    /// Whoever gets a `javascript:` URL to a stand-in runs nothing there.
    #[test]
    fn no_script_of_a_page_in_a_stand_in() {
        let windows = Windows::new(Arc::default(), TOP);
        let (mut host, ..) = windows.top(Clock::skipping(), Arc::new(|| {}));
        assert!(host.has_content_policy());
        for kind in [ContentKind::JavascriptUrl, ContentKind::Eval, ContentKind::Handler, ContentKind::Script] {
            let check = ContentCheck { kind, text: "javascript:1", nonce: "", integrity: "", parser_inserted: false };
            assert!(!host.allows(&check), "{kind:?}");
        }
    }
}
