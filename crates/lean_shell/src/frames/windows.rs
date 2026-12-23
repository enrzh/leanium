//! The windows of a page as the script engine of one of its documents has them.
//!
//! `lean_js` keeps the documents of a page as a tree and makes the windows from
//! that: `parent`, `top`, `frames`, `closed`, names, and who may touch what. A
//! document that another engine has is in the tree as well, as an empty one
//! with the origin of the real one: a stand-in. What script posts to it is
//! passed on ([`HOOK`]), and so is where it is led.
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
//! script. So it is done for the documents around this one, for its frames, and
//! for those that have sent something; others cannot be written to first.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;

use lean_dom::{atoms as a, Document, NodeId};
use lean_js::{
    DomView, FrameId, FrameInit, FrameOrigin, JsError, JsHost, JsRuntime, LogLevel, NavigationRequest, Waker,
};

use super::group::{Group, Letter, Spot, TOP};
use super::Lead;
use crate::clock::Clock;
use crate::engine::Js;
use crate::session::{decode, js_string, random_name};

/// Runs in the stand-ins.
const HOOK: &str = include_str!("../frames.js");
/// Empty frames that are made before script asks for them. They show in
/// `window.length`.
const MAX_EMPTY: usize = 64;

/// What the stand-ins of an engine have to say.
#[derive(Default)]
pub(crate) struct Desk {
    /// Starts the messages of [`HOOK`].
    secret: String,
    pub leads: Vec<Lead>,
    /// The real documents of the engine.
    reals: BTreeSet<u32>,
    /// For the console.
    pub notes: Vec<String>,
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
    fn log(&mut self, _: LogLevel, message: &str) {
        let desk = &mut *self.desk.borrow_mut();
        let Some(rest) = message.strip_prefix(desk.secret.as_str()) else { return };
        // The path of the window that has written, if it has one.
        let Some((path, rest)) = rest.split_once('|') else { return };
        let (Some(kind), Some((name, text))) = (rest.chars().next(), rest.get(1..).and_then(|r| r.split_once(' '))) else {
            return;
        };
        let name = decode(name, false);
        let (origin, port) = if kind == 'M' { (String::new(), Some(name)) } else { (name, None) };
        let target = if port.is_some() { "*".to_owned() } else { self.target.clone() };
        // They all have one origin, so a wrong one of them would be no harm.
        let path = path.split('.').map_while(|i| i.parse().ok());
        let from = Some(()).filter(|()| desk.reals.len() > 1).and_then(|()| self.group.at(path));
        let from = from.filter(|id| desk.reals.contains(id)).unwrap_or(self.me);
        let letter = Letter { from, origin, target, port, text: text.to_owned() };
        if !self.group.post(self.id, letter) {
            desk.notes.push("a message to another frame was lost, as it does not read them".into());
        }
    }

    fn uncaught(&mut self, _: &JsError) {}

    fn navigate(&mut self, request: &NavigationRequest) -> bool {
        self.desk.borrow_mut().leads.push(Lead { id: self.id, url: request.url.to_owned() });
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

/// The host of an empty document that script of the page fills.
struct Blank;

impl JsHost for Blank {
    fn log(&mut self, _: LogLevel, _: &str) {}
}

/// An empty frame, which has the origin of the document around it.
pub(crate) fn blank() -> FrameInit {
    FrameInit::new(Box::new(Blank), empty(), "about:blank")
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
}

/// An empty document in the place of one that has ended. It has the origin of
/// the document around it, but nobody finds anything in it.
fn hollow() -> FrameInit {
    FrameInit::new(Box::new(Blank), empty(), "about:blank")
}

/// The documents of the page in one engine.
pub(crate) struct Windows {
    group: Arc<Group>,
    me: u32,
    pub desk: Rc<RefCell<Desk>>,
    /// What [`HOOK`] offers.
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
        let desk = Desk { secret: random_name(), reals: BTreeSet::from([me]), ..Desk::default() };
        Windows {
            group,
            me,
            desk: Rc::new(RefCell::new(desk)),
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
            Some(frame) => js.navigate_frame(frame, init).map(|_| frame),
            None => js.create_frame(parent, element, init),
        };
        let frame = frame.map_err(|e| e.to_string())?;
        let origin = self.group.origin(id);
        self.known.insert(id, Known { frame, parent, element, name, origin, stirs: true });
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
        if let Some(k) = self.known.get_mut(&id) {
            // An empty document is as it was with the first one.
            (k.origin, k.stirs) = (None, false);
            let _ = js.navigate_frame(k.frame, hollow());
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
            if let Some(k) = self.known.remove(&id) {
                self.desk.borrow_mut().reals.remove(&id);
                self.own.remove(&id);
                js.drop_frame(k.frame);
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
        spot.around.is_some_and(|a| self.is_real(a)) || self.wanted.contains(&spot.id)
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
            Known { frame, parent, element, name: String::new(), origin: spot.origin.clone(), stirs: false };
        self.known.insert(TOP, known);
    }

    /// Makes a stand-in, or gives it the origin that its document has now.
    fn stand_in(&mut self, js: &mut JsRuntime, spot: &Spot, parent: FrameId, element: NodeId, mine: bool) {
        let init = || {
            if spot.origin.is_none() && mine {
                return blank();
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
            Some(k) if k.origin == spot.origin && k.name == spot.name => return,
            Some(k) => Some(k.frame),
            // Script may have asked for it.
            None => js.frame_of(parent, element),
        };
        let named = || FrameInit { name: Some(spot.name.clone()), ..init() };
        let frame = match frame {
            // What script has done to an empty one stays.
            Some(frame) if spot.origin.is_none() && !self.known.contains_key(&spot.id) => Some(frame),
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
            };
            self.known.insert(spot.id, known);
        }
    }

    /// Has a stand-in listen.
    fn wake(&mut self, js: &mut JsRuntime, id: u32) {
        let Some(k) = self.known.get_mut(&id).filter(|k| !k.stirs) else { return };
        let hook = crate::scripts::without_comments(HOOK);
        let secret = &self.desk.borrow().secret.clone();
        let source = format!("{hook}(\"{secret}\", \"{}\", \"{}>{id}\")", self.api, self.me);
        // A sandbox without scripts does not have it; nobody could write.
        let _ = js.in_frame(k.frame, |js| js.eval(&source, "leanium:frames"));
        k.stirs = true;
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
