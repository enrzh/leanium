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
        let (Some(kind), Some((name, text))) = (rest.chars().next(), rest.get(1..).and_then(|r| r.split_once(' '))) else {
            return;
        };
        let name = decode(name, false);
        let (origin, port) = if kind == 'M' { (String::new(), Some(name)) } else { (name, None) };
        let target = if port.is_some() { "*".to_owned() } else { self.target.clone() };
        let letter = Letter { from: self.me, origin, target, port, text: text.to_owned() };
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
}

impl Windows {
    pub fn new(group: Arc<Group>, me: u32) -> Windows {
        let desk = Rc::new(RefCell::new(Desk { secret: random_name(), ..Desk::default() }));
        Windows { group, me, desk, api: random_name(), version: None, known: BTreeMap::new(), wanted: BTreeSet::new() }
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
        let known = self.follow(js, &[], &mut init);
        known.ok_or_else(|| "the frame is gone".to_owned())
    }

    /// Makes the engine know the documents of the page as they are now. `own`
    /// are the elements in this one that have a frame.
    pub fn sync(&mut self, js: &Js, own: &[(NodeId, u32)]) {
        if self.is_stale() {
            js.page(|js| self.follow(js, own, &mut None));
        }
    }

    fn follow(&mut self, js: &mut JsRuntime, own: &[(NodeId, u32)], enters: &mut Option<FrameInit>) -> Option<FrameId> {
        let (version, all) = self.group.sight(self.me, &self.wanted);
        self.version = Some(version);
        self.wanted.retain(|id| all.iter().any(|s| s.id == *id));
        // Those in a frame that is gone are gone with it.
        let gone: Vec<u32> = self.known.keys().copied().filter(|id| !all.iter().any(|s| s.id == *id)).collect();
        for id in gone {
            if let Some(k) = self.known.remove(&id) {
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
            let mine = spot.around == Some(self.me);
            if mine && spot.origin.is_none() {
                empties += 1;
                if empties > MAX_EMPTY && !self.known.contains_key(&spot.id) {
                    continue;
                }
            }
            let element = match self.known.get(&spot.id).map(|k| k.element) {
                Some(element) => element,
                None if mine => match own.iter().find(|o| o.1 == spot.id) {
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
            } else {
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
        if spot.id == self.me || spot.origin.is_none() {
            return false;
        }
        let mut at = Some(self.me);
        while let Some(id) = at {
            if id == spot.id {
                return true;
            }
            at = all.iter().find(|s| s.id == id).and_then(|s| s.around);
        }
        spot.around == Some(self.me) || self.wanted.contains(&spot.id)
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

    /// Brings a letter to the script of this document.
    pub fn deliver(&mut self, js: &mut JsRuntime, own: &[(NodeId, u32)], letter: &Letter) -> Result<(), JsError> {
        if self.wanted.insert(letter.from) || self.is_stale() {
            self.follow(js, own, &mut None);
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
            None => format!("{api}.deliver({:?},{text})", self.path(js, self.me)),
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
