//! The documents of a page's `<iframe>`s, each with a context of its own in
//! the page's isolate.
//!
//! Script of one origin reaches the documents of all frames with the same
//! origin at once, so they have to share a heap. A frame is a [`Shared`] like
//! that of the page: its document, its wrapper table, its queues. Which of them
//! a native function works on is a question of the context it belongs to and of
//! the objects it is given:
//!
//! - Every context carries the number of its frame, or [`DEAD`] once its
//!   document is gone. That is the frame that acts ("here").
//! - A node belongs to the frame whose wrapper table has it. A function called
//!   on a node works on the state of that frame, in its context ([`routed`]).
//!
//! What keeps origins apart, from the outside in:
//!
//! - Script gets a window of another frame only as a proxy of the prelude
//!   (`prelude_frames.js`), made in its own context. The proxy asks
//!   `native.peer` on each access, which hands out a global object only within
//!   an origin. For others, the proxy knows a short list of names, and what
//!   crosses the border natively is numbers and text.
//! - `routed` refuses an object that belongs to a frame of another origin.
//! - The contexts have security tokens, so V8 itself refuses access to the
//!   global object of another origin, should one ever leak.
//!
//! A frame costs its document and some tables until script needs its context,
//! see [`realise`].

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use lean_dom::{atoms, Document, NodeId};

use crate::bindings::{add_native, node_arg, throw_dom, wrap, Args, Ret, Scope, Natives};
use crate::error::{JsError, JsErrorKind};
use crate::event_loop;
use crate::fastmap::FastMap;
use crate::ffi;
use crate::host::{DialogKind, JsHost, LogLevel, NavigationKind, NavigationRequest, TrustedTypes};
use crate::messages::{self, Mail, Packet, Waker};
use crate::remotes::{self, Remote, Remotes, WindowMessage};
use crate::runtime::JsConfig;
use crate::state::{Heap, Shared, State};
use crate::strings::{js_name, js_str, to_text};

/// Where a context keeps the number of its frame. 0 is V8's.
const FRAME_DATA: i32 = 1;
/// The number of a context whose document is gone.
const DEAD: i32 = -1;
/// Stands for a frame that is no more. No frame ever has this number.
const GONE: u32 = i32::MAX as u32;
/// How much of the stack is looked at for the script that calls.
const STACK: usize = 32;
/// The same while a listener runs that another document has asked for.
const WHOLE_STACK: usize = 20_000;

/// Names a frame of a [`JsRuntime`](crate::JsRuntime). Numbers are not used
/// again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FrameId(pub(crate) u32);

impl FrameId {
    /// The document the runtime was made for.
    pub const MAIN: FrameId = FrameId(0);
}

/// Whose origin the document of a frame has. Those of `about:`, `data:` and
/// other URLs without a server are opaque: equal to no other.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FrameOrigin {
    /// That of its URL.
    #[default]
    Url,
    /// That of the parent: for `about:blank`, `srcdoc` and `blob:` documents.
    Parent,
    /// A new opaque one.
    Opaque,
}

/// What a sandboxed document may do; the names are those of the `sandbox`
/// attribute.
///
/// The runtime itself acts on [`scripts`](Sandbox::scripts),
/// [`same_origin`](Sandbox::same_origin), [`forms`](Sandbox::forms),
/// [`popups`](Sandbox::popups) and the two about top navigation. The embedder
/// sees to the others, and to all of them for what the user does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sandbox {
    /// `allow-scripts`
    pub scripts: bool,
    /// `allow-same-origin`: without it, the origin is opaque.
    pub same_origin: bool,
    /// `allow-forms`
    pub forms: bool,
    /// `allow-popups`
    pub popups: bool,
    /// `allow-popups-to-escape-sandbox`
    pub popups_escape: bool,
    /// `allow-modals`
    pub modals: bool,
    /// `allow-top-navigation`
    pub top_navigation: bool,
    /// `allow-top-navigation-by-user-activation`: the host decides, see
    /// [`NavigationRequest::needs_activation`].
    pub top_navigation_by_user: bool,
    /// `allow-downloads`
    pub downloads: bool,
    /// `allow-pointer-lock`
    pub pointer_lock: bool,
    /// `allow-presentation`
    pub presentation: bool,
}

impl Sandbox {
    /// Reads the value of a `sandbox` attribute, or of the directive of a
    /// content security policy. Nothing is allowed by an empty one.
    pub fn parse(tokens: &str) -> Sandbox {
        let mut s = Sandbox::default();
        for token in tokens.split_ascii_whitespace() {
            match token.to_ascii_lowercase().as_str() {
                "allow-scripts" => s.scripts = true,
                "allow-same-origin" => s.same_origin = true,
                "allow-forms" => s.forms = true,
                "allow-popups" => s.popups = true,
                "allow-popups-to-escape-sandbox" => s.popups_escape = true,
                "allow-modals" => s.modals = true,
                "allow-top-navigation" => s.top_navigation = true,
                "allow-top-navigation-by-user-activation" => s.top_navigation_by_user = true,
                "allow-downloads" => s.downloads = true,
                "allow-pointer-lock" => s.pointer_lock = true,
                "allow-presentation" => s.presentation = true,
                _ => {}
            }
        }
        s
    }

    /// What both allow.
    pub fn and(self, o: Sandbox) -> Sandbox {
        Sandbox {
            scripts: self.scripts && o.scripts,
            same_origin: self.same_origin && o.same_origin,
            forms: self.forms && o.forms,
            popups: self.popups && o.popups,
            popups_escape: self.popups_escape && o.popups_escape,
            modals: self.modals && o.modals,
            top_navigation: self.top_navigation && o.top_navigation,
            top_navigation_by_user: self.top_navigation_by_user && o.top_navigation_by_user,
            downloads: self.downloads && o.downloads,
            pointer_lock: self.pointer_lock && o.pointer_lock,
            presentation: self.presentation && o.presentation,
        }
    }
}

/// A document for a frame, see [`JsRuntime::create_frame`](crate::JsRuntime::create_frame).
pub struct FrameInit {
    /// The document, which may still be empty: see
    /// [`JsRuntime::begin_parsing`](crate::JsRuntime::begin_parsing).
    pub document: Document,
    /// Its URL.
    pub url: String,
    /// What references in it are resolved against if the URL is an `about:`
    /// one. `None` takes the base URL of the parent.
    pub base_url: Option<String>,
    /// Whose origin it has.
    pub origin: FrameOrigin,
    /// Trust of all ancestors, including those outside this runtime, if known.
    pub safe_ancestors: Option<bool>,
    /// The restrictions of the `sandbox` attribute; those of the parent apply
    /// in any case.
    pub sandbox: Option<Sandbox>,
    /// `window.name`. `None` takes the `name` attribute of the element, or
    /// when navigating leaves the name.
    pub name: Option<String>,
    /// `innerWidth` and `innerHeight`; by default 300 by 150.
    pub viewport: Option<(u32, u32)>,
    /// Answers for this document. Its clock is not asked: all frames follow
    /// that of the page.
    pub host: Box<dyn JsHost>,
}

impl FrameInit {
    /// A frame with a document and nothing special.
    pub fn new(host: Box<dyn JsHost>, document: Document, url: &str) -> FrameInit {
        // A `blob:` URL tells whose it is.
        let own = url.starts_with("about:");
        FrameInit {
            document,
            url: url.to_owned(),
            base_url: None,
            origin: if own {
                FrameOrigin::Parent
            } else {
                FrameOrigin::Url
            },
            sandbox: None,
            safe_ancestors: None,
            name: None,
            viewport: None,
            host,
        }
    }
}

/// An origin. Opaque ones have a number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Origin {
    key: String,
    opaque: bool,
}

impl Origin {
    fn new_opaque() -> Origin {
        static LAST: AtomicU64 = AtomicU64::new(0);
        // No tuple origin looks like this.
        Origin {
            key: format!("opaque {}", LAST.fetch_add(1, Ordering::Relaxed)),
            opaque: true,
        }
    }

    fn of(url: &str) -> Origin {
        match url::Url::parse(url).map(|u| u.origin()) {
            Ok(origin) if origin.is_tuple() => Origin {
                key: origin.ascii_serialization(),
                opaque: false,
            },
            _ => Origin::new_opaque(),
        }
    }

    /// As script sees it.
    pub fn text(&self) -> &str {
        if self.opaque {
            "null"
        } else {
            &self.key
        }
    }

    /// Differs for all that are not equal.
    pub fn key(&self) -> &str {
        &self.key
    }
}

/// What a document is in the tree of frames.
#[derive(Default)]
pub(crate) struct Place {
    pub id: u32,
    pub parent: u32,
    /// The `<iframe>`, in the document of the parent.
    pub element: Option<NodeId>,
    pub name: RefCell<String>,
    pub sandbox: Cell<Option<Sandbox>>,
    pub safe_ancestors: Cell<Option<bool>>,
    origin: RefCell<Option<Origin>>,
    /// Of a page: see [`JsConfig::opaque_origin`].
    pub opaque: Cell<bool>,
    /// Not set while a snapshot is made.
    pub frames: OnceCell<Rc<Frames>>,
    /// Stands for all documents that are gone.
    dead: bool,
    /// Messages of other windows, for the tasks that deliver them.
    pub posted: RefCell<std::collections::VecDeque<Posted>>,
}

pub(crate) struct Posted {
    pub packet: Packet,
    pub origin: String,
    pub source: Option<u32>,
}

impl Place {
    /// Whether the document is gone, and this only stands for it.
    pub(crate) fn is_dead(&self) -> bool {
        self.dead
    }

    pub fn is_main(&self) -> bool {
        self.id == 0 && !self.dead
    }

    /// The page, if this is not it.
    pub fn main(&self) -> Option<Rc<Shared>> {
        if self.id == 0 && !self.dead {
            return None;
        }
        self.frames.get()?.get(0)
    }

    pub fn allows_scripts(&self) -> bool {
        self.sandbox.get().is_none_or(|s| s.scripts)
    }

    /// For a new document.
    pub fn renew(&self) {
        *self.origin.borrow_mut() = None;
        self.posted.borrow_mut().clear();
    }
}

impl Shared {
    pub fn origin(&self) -> Origin {
        let origin = &mut *self.place.origin.borrow_mut();
        origin
            .get_or_insert_with(|| match self.place.opaque.get() {
                true => Origin::new_opaque(),
                false => Origin::of(&self.state.borrow().url),
            })
            .clone()
    }

    pub fn same_origin(&self, other: &Shared) -> bool {
        std::ptr::eq(self, other) || self.origin() == other.origin()
    }

    pub fn is_realised(&self) -> bool {
        self.context.borrow().is_some()
    }
}

/// All frames of a page. Holds each one, and each one holds it; `clear` ends
/// that.
#[derive(Default)]
pub(crate) struct Frames {
    all: RefCell<BTreeMap<u32, Rc<Shared>>>,
    last: Cell<u32>,
    /// The frame that ran a task last, so that each has its turn.
    turn: Cell<u32>,
    /// The frame that was interrupted as each had its turn in a frame of
    /// animation or layout, see `JsRuntime::each_in_turn`.
    pub cut_in: Cell<Option<u32>>,
    dead: RefCell<Option<Rc<Shared>>>,
    config: JsConfig,
    /// The frame of each script by the number that V8 gives it, see
    /// [`initiator`].
    scripts: RefCell<FastMap<i32, u32>>,
    /// For each listener that runs and that another document has asked for: how
    /// deep the stack was, and who answered before.
    askers: RefCell<Vec<(usize, Option<u32>)>>,
    /// Windows in other runtimes. Their numbers are not those of frames.
    pub remotes: Remotes,
}

impl Frames {
    /// Starts the tree with the page.
    pub fn plant(main: &Rc<Shared>, config: &JsConfig) {
        let frames = Rc::new(Frames {
            all: RefCell::new(BTreeMap::from([(0, main.clone())])),
            last: Cell::new(0),
            turn: Cell::new(0),
            cut_in: Cell::new(None),
            dead: RefCell::default(),
            config: config.clone(),
            scripts: RefCell::default(),
            askers: RefCell::default(),
            remotes: Remotes::default(),
        });
        let _ = main.place.frames.set(frames);
    }

    pub fn get(&self, id: u32) -> Option<Rc<Shared>> {
        self.all.borrow().get(&id).cloned()
    }

    /// All frames, or those with a context.
    pub fn list(&self, realised: bool) -> Vec<Rc<Shared>> {
        let all = self.all.borrow();
        let wanted = all.values().filter(|s| !realised || s.is_realised());
        wanted.cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.all.borrow().len()
    }

    pub fn remove(&self, id: u32) {
        self.all.borrow_mut().remove(&id);
    }

    pub fn clear(&self) -> Vec<Rc<Shared>> {
        *self.dead.borrow_mut() = None;
        self.remotes.clear();
        std::mem::take(&mut *self.all.borrow_mut())
            .into_values()
            .collect()
    }

    /// The ids of a frame and all below it, parents first.
    pub fn below(&self, id: u32) -> Vec<u32> {
        let all = self.all.borrow();
        let mut found = vec![id];
        // A child has a higher number than its parent.
        for (id, shared) in all.range(id + 1..) {
            if found.contains(&shared.place.parent) {
                found.push(*id);
            }
        }
        found
    }

    /// The frame of an element of `parent`.
    pub fn of(&self, parent: u32, element: NodeId) -> Option<Rc<Shared>> {
        let all = self.all.borrow();
        let mut below = all.range(1..).map(|(_, s)| s);
        below
            .find(|s| s.place.parent == parent && s.place.element == Some(element))
            .cloned()
    }

    /// The frames in a document, in the order of their elements.
    fn children(&self, parent: &Shared) -> Vec<u32> {
        let id = parent.place.id;
        let mut found: Vec<(u32, NodeId)> = {
            let all = self.all.borrow();
            let below = all.range(id + 1..);
            let below = below.filter(|(_, s)| s.place.parent == id);
            below
                .filter_map(|(&n, s)| Some((n, s.place.element?)))
                .collect()
        };
        found.extend(self.remotes.children(id));
        if found.is_empty() {
            return Vec::new();
        }
        let state = parent.state.borrow();
        let doc = &state.doc;
        let mut ordered = Vec::new();
        for n in doc.descendants(doc.root()) {
            if let Some(i) = found.iter().position(|f| f.1 == n) {
                ordered.push(found.swap_remove(i).0);
                if found.is_empty() {
                    break;
                }
            }
        }
        ordered
    }

    /// Adds a stand-in. Returns its number.
    pub fn add_remote(&self, remote: Remote) -> u32 {
        let id = self.last.get() + 1;
        self.last.set(id);
        self.remotes.add(id, remote);
        id
    }

    fn dead(self: &Rc<Self>) -> Rc<Shared> {
        if let Some(made) = self.dead.borrow().as_ref() {
            return made.clone();
        }
        let made = {
            let place = Place {
                id: 0,
                dead: true,
                ..Place::default()
            };
            let main = self.get(0);
            let shared = self.shared(
                Box::new(Nobody),
                Document::new(),
                "about:blank",
                place,
                main.as_deref(),
            );
            let _ = shared.place.frames.set(self.clone());
            shared
        };
        *self.dead.borrow_mut() = Some(made.clone());
        made
    }

    fn shared(
        &self,
        host: Box<dyn JsHost>,
        document: Document,
        url: &str,
        place: Place,
        main: Option<&Shared>,
    ) -> Rc<Shared> {
        let heap = main.map_or_else(|| Rc::new(Heap::default()), |m| m.heap.clone());
        let family = main.map(|m| m.ports.borrow().family.clone());
        let link = (Arc::default(), family.unwrap_or_default());
        let mut made =
            crate::runtime::shared_parts(&self.config, host, document, url, heap, None, link);
        if let Some(main) = main {
            made.skipped = main.skipped.clone();
            made.time_origin.set(main.now());
            made.from_snapshot.set(main.from_snapshot.get());
            made.roots.set(main.roots.get());
            if let Some(templates) = main.templates.get() {
                let _ = made.templates.set(templates.clone());
            }
        }
        made.multi.set(true);
        made.place = place;
        Rc::new(made)
    }

    /// Adds a frame.
    pub fn open(
        self: &Rc<Self>,
        parent: u32,
        element: NodeId,
        init: FrameInit,
    ) -> Result<FrameId, JsError> {
        let refuse = |why: &str| Err(JsError::new(JsErrorKind::Config, why.to_owned()));
        let (Some(above), Some(main)) = (self.get(parent), self.get(0)) else {
            return refuse("there is no such parent frame");
        };
        // The page itself is one of them.
        if self.len() + self.remotes.len() > above.limits.frames {
            return refuse("the page has too many frames");
        }
        if self.of(parent, element).is_some() || self.remotes.of(parent, element).is_some() {
            return refuse("the element has a frame already");
        }
        let base = {
            let state = &mut *above.state.borrow_mut();
            let tag = state.doc.tag(element).filter(|_| state.doc.is_alive(element));
            let holds = [atoms::IFRAME, atoms::FRAME, atoms::OBJECT, atoms::EMBED];
            if !tag.is_some_and(|t| holds.contains(&t)) {
                return refuse("there is no such element");
            }
            state.kept.insert(element);
            state.base_url().map(String::from)
        };
        let id = self.last.get() + 1;
        self.last.set(id);
        let name = init.name.unwrap_or_else(|| {
            let state = above.state.borrow();
            let name = state.doc.attr(element, atoms::NAME);
            name.unwrap_or("").to_owned()
        });
        let place = Place {
            id,
            parent,
            element: Some(element),
            safe_ancestors: Cell::new(init.safe_ancestors),
            name: RefCell::new(name),
            ..Place::default()
        };
        let shared = self.shared(init.host, init.document, &init.url, place, Some(&main));
        let _ = shared.place.frames.set(self.clone());
        settle_place(&above, &shared, init.origin, init.sandbox);
        {
            let state = &mut *shared.state.borrow_mut();
            state.inherited_base = init.base_url.or(base);
            state.viewport = init.viewport.unwrap_or((300, 150));
        }
        let activity = main.queues.borrow().activity;
        shared.queues.borrow_mut().set_activity(activity);
        set_waker(&shared);
        self.all.borrow_mut().insert(id, shared);
        Ok(FrameId(id))
    }
}

/// The restrictions and the origin of a new document.
pub(crate) fn settle_place(
    above: &Shared,
    shared: &Shared,
    origin: FrameOrigin,
    sandbox: Option<Sandbox>,
) {
    let sandbox = match (above.place.sandbox.get(), sandbox) {
        (Some(a), Some(b)) => Some(a.and(b)),
        (a, b) => a.or(b),
    };
    shared.place.sandbox.set(sandbox);
    // No parser fills it, so it is complete from the start; see
    // `begin_parsing` for one that is filled all the same.
    {
        let state = &mut *shared.state.borrow_mut();
        if state.url.split(['#', '?']).next() == Some("about:blank") {
            state.ready_state = "complete";
        }
    }
    let origin = match origin {
        _ if sandbox.is_some_and(|s| !s.same_origin) => Origin::new_opaque(),
        FrameOrigin::Opaque => Origin::new_opaque(),
        FrameOrigin::Parent => above.origin(),
        FrameOrigin::Url => Origin::of(&shared.state.borrow().url),
    };
    *shared.place.origin.borrow_mut() = Some(origin);
}

/// Has the embedder woken when something arrives in the mailbox. That of a
/// frame leaves a note in that of the page, on which the embedder waits.
pub(crate) fn set_waker(shared: &Shared) {
    let Some(main) = shared.place.main() else {
        let waker = shared.host.borrow_mut().waker();
        return shared.mail.set_waker(waker);
    };
    let waker = main.host.borrow_mut().waker();
    main.mail.set_waker(waker);
    let target = Arc::downgrade(&main.mail);
    let wake: Waker = Arc::new(move || {
        if let Some(mail) = target.upgrade().filter(|m| !m.has_mail()) {
            mail.push(Mail::Frame);
        }
    });
    shared.mail.set_waker(Some(wake));
}

/// The host of documents that are gone.
struct Nobody;

impl JsHost for Nobody {
    // Nothing runs any more.
    fn trusted_types(&mut self) -> crate::TrustedTypes {
        crate::TrustedTypes::Required
    }
    fn allows_trusted_policy(&mut self, _: &str, _: bool) -> bool {
        false
    }
    fn trusted_types_violated(&mut self, _: &str, _: &str) {}
    fn worker_trusted_types(&mut self, _: u32, _: &str) -> Option<crate::TrustedTypes> {
        Some(crate::TrustedTypes::Required)
    }
    fn worker_types_violated(&mut self, _: u32, _: &str, _: &str) {}
    fn worker_allows_policy(&mut self, _: u32, _: &str, _: bool) -> bool {
        false
    }
    fn log(&mut self, _: LogLevel, _: &str) {}
}

// ----- contexts -----

/// Ties a new context to its frame, before anything runs in it.
pub(crate) fn mark(
    scope: &v8::PinScope<'_, '_, ()>,
    context: v8::Local<v8::Context>,
    shared: &Shared,
) {
    if shared.place.frames.get().is_none() {
        return;
    }
    set_number(scope, context, shared.place.id as i32);
    // Native functions look for it while the prelude sets it up.
    *shared.context.borrow_mut() = Some(v8::Global::new(scope, context));
    if shared.multi.get() {
        secure(scope, context, shared);
    }
    if !shared.place.allows_scripts() {
        context.set_allow_generation_from_strings(false);
    }
}

fn set_number(scope: &v8::PinScope<'_, '_, ()>, context: v8::Local<v8::Context>, number: i32) {
    context.set_embedder_data(FRAME_DATA, v8::Integer::new(scope, number).into());
    // The binding makes a place for data of its own with it, which it frees when the isolate goes,
    // before V8 ends a collection that would have told it of the end of the context.
    context.clear_all_slots();
}

fn secure(scope: &v8::PinScope<'_, '_, ()>, context: v8::Local<v8::Context>, shared: &Shared) {
    // V8 compares tokens by identity, which is that of the text for a name.
    context.set_security_token(js_name(scope, shared.origin().key()).into());
}

/// Cuts a context off from its frame, for good. Script that still has some of
/// its functions may call them; those that are native then are about nothing.
pub(crate) fn retire(scope: &v8::PinScope<'_, '_, ()>, shared: &Shared) {
    if let Some(frames) = shared.place.frames.get() {
        let scripts = &mut *frames.scripts.borrow_mut();
        if shared.place.is_main() {
            scripts.clear();
        } else {
            // They may still run, but for nobody.
            let own = scripts.values_mut().filter(|of| **of == shared.place.id);
            own.for_each(|of| *of = GONE);
        }
    }
    if let Some(context) = shared.context.borrow_mut().take() {
        let context = v8::Local::new(scope, context);
        if shared.place.frames.get().is_some() {
            set_number(scope, context, DEAD);
        }
    }
}

/// Makes the context of a document if it has none. The isolate's current state
/// is that of the document already.
pub(crate) fn realise(scope: &mut v8::PinScope<'_, '_, ()>, shared: &Shared) {
    if shared.is_realised() || shared.place.dead {
        return;
    }
    if let Some(main) = shared.place.main().filter(|m| !m.multi.get()) {
        // From now on, functions have to look where they are.
        main.multi.set(true);
        if let Some(context) = main.context.borrow().as_ref() {
            let context = v8::Local::new(scope, context);
            secure(scope, context, &main);
        }
    }
    let context = crate::runtime::make_context(scope).unwrap_or_else(|_| {
        // Out of memory, or the like. In an empty context, nothing works.
        let context = v8::Context::new(scope, v8::ContextOptions::default());
        context.set_allow_generation_from_strings(false);
        set_number(scope, context, DEAD);
        v8::Global::new(scope, context)
    });
    *shared.context.borrow_mut() = Some(context);
}

/// Runs `f` with the state and the context of another document.
pub(crate) fn enter<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    to: &Shared,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>) -> R,
) -> R {
    let before = ffi::shared(scope);
    ffi::set_current(scope, to);
    realise(scope, to);
    let context = {
        let context = to.context.borrow();
        context.as_ref().map(|c| v8::Local::new(scope, c))
    };
    let result = match context {
        Some(context) if context != scope.get_current_context() => {
            let scope = &mut v8::ContextScope::new(scope, context);
            f(scope)
        }
        _ => f(scope),
    };
    ffi::set_current(scope, before);
    result
}

/// The same for what the runtime starts by itself in another document, which
/// then answers for it.
pub(crate) fn enter_task<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    to: &Rc<Shared>,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>) -> R,
) -> R {
    let before = answer_for(scope, Some(to.place.id));
    let result = enter(scope, to, f);
    answer_for(scope, before);
    result
}

/// Notes whose script this is, by V8's number for it.
pub(crate) fn note_script(scope: &v8::PinScope, script: i32) {
    let shared = ffi::shared(scope);
    if let Some(frames) = shared.place.frames.get() {
        let of = shared.place.id;
        frames.scripts.borrow_mut().insert(script, of);
    }
}

/// Says which frame answers for what runs now, if no script on the stack does.
/// V8 keeps that with each promise reaction as well. Returns what it was.
pub(crate) fn answer_for(scope: &v8::PinScope, frame: Option<u32>) -> Option<u32> {
    let before = scope.get_continuation_preserved_embedder_data();
    let before = v8::Local::<v8::Integer>::try_from(before).ok();
    let before = before.and_then(|n| u32::try_from(n.value()).ok());
    if before != frame {
        scope.set_continuation_preserved_embedder_data(match frame {
            Some(frame) => v8::Integer::new_from_unsigned(scope, frame).into(),
            None => v8::undefined(scope).into(),
        });
    }
    before
}

/// The frame whose script calls: the *incumbent settings object* of the HTML
/// standard. Functions such as `location.assign` are those of the document they
/// act on, but it is the caller that needs the right to do so, and whose
/// referrer counts.
///
/// V8 knows it, but the binding crate does not give it away, so this is the
/// innermost script on the stack that belongs to a document: not the prelude,
/// nor what `eval` made, which belongs to the script around it. Without any, as
/// when a bound function is a callback, it is the frame that asked for the
/// call.
fn initiator(scope: &mut v8::PinScope, home: &Rc<Shared>) -> Rc<Shared> {
    let Some(frames) = home.place.frames.get().filter(|f| f.len() > 1) else {
        return home.clone();
    };
    v8::scope!(let scope, scope);
    let of = {
        let scripts = frames.scripts.borrow();
        // What is below a listener has not asked for it.
        let below = frames.askers.borrow().last().map(|a| a.0);
        let limit = below.map_or(STACK, |_| WHOLE_STACK);
        let trace = v8::StackTrace::current_stack_trace(scope, limit);
        let mut found = None;
        if let Some(trace) = trace {
            let count = trace.get_frame_count().saturating_sub(below.unwrap_or(0));
            found = (0..count)
                .filter_map(|i| trace.get_frame(scope, i))
                .filter_map(|f| i32::try_from(f.get_script_id()).ok())
                .find_map(|id| scripts.get(&id).copied());
        }
        found
    };
    let of = of.or_else(|| {
        let answers = scope.get_continuation_preserved_embedder_data();
        let answers = v8::Local::<v8::Integer>::try_from(answers).ok()?;
        u32::try_from(answers.value()).ok()
    });
    match of {
        Some(of) => frames.get(of).unwrap_or_else(|| frames.dead()),
        None => of_context(scope, frames, scope.get_entered_or_microtask_context()),
    }
}

/// The document whose script calls the running function, if it still exists.
pub(crate) fn caller(scope: &mut v8::PinScope) -> Option<Rc<Shared>> {
    let (_, home) = here(scope)?;
    Some(initiator(scope, &home)).filter(|c| !c.place.dead)
}

/// The frame that asks for a callback, if that is another one than the frame
/// whose function it asks, and the callback is no script that says itself whose
/// it is: a bound function, or one of the prelude.
pub(crate) fn stranger(scope: &mut v8::PinScope, callback: v8::Local<v8::Object>) -> Option<u32> {
    if !ffi::shared(scope).multi.get() {
        return None;
    }
    let (frames, home) = here(scope)?;
    // An object whose function is looked up later may have any.
    if let Ok(callback) = v8::Local::<v8::Function>::try_from(callback) {
        if frames.scripts.borrow().contains_key(&callback.script_id()) {
            return None;
        }
    }
    let from = initiator(scope, &home);
    (!Rc::ptr_eq(&from, &home)).then_some(if from.place.dead { GONE } else { from.place.id })
}

/// Where [`asker`] keeps the number of a frame in an object. Script has no way
/// to it, not even with the object in its hands.
fn asker_key<'s>(scope: &v8::PinScope<'s, '_, ()>) -> v8::Local<'s, v8::Private> {
    v8::Private::for_api(scope, Some(js_name(scope, "lean_js:asker")))
}

/// `asker(callback, noted)`: notes in the second object what [`stranger`] says,
/// for [`set_answer`]. Returns whether there was anything to note; with the
/// callback alone, only that.
fn asker(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_bool(false);
    let callback = v8::Local::<v8::Object>::try_from(args.get(0));
    if let Ok(callback) = callback {
        if let Some(from) = stranger(scope, callback) {
            rv.set_bool(true);
            let Ok(noted) = v8::Local::<v8::Object>::try_from(args.get(1)) else {
                return;
            };
            let key = asker_key(scope);
            let from = v8::Integer::new_from_unsigned(scope, from);
            noted.set_private(scope, key, from.into());
        }
    }
}

/// The frame that [`asker`] has noted in an object. A value without such a note
/// proves nothing, and what comes of it is in the name of nobody.
fn noted_asker(scope: &mut v8::PinScope, noted: v8::Local<v8::Value>) -> u32 {
    let Ok(noted) = v8::Local::<v8::Object>::try_from(noted) else {
        return GONE;
    };
    let key = asker_key(scope);
    let from = noted.get_private(scope, key);
    let from = from.and_then(|n| v8::Local::<v8::Integer>::try_from(n).ok());
    from.and_then(|n| u32::try_from(n.value()).ok()).unwrap_or(GONE)
}

/// `answerFor(noted)`: a listener comes that the frame has asked for which
/// [`asker`] has noted there; without an argument, it is done.
fn set_answer(scope: Scope, args: Args, _rv: Ret) {
    let Some((frames, _)) = here(scope) else {
        return;
    };
    if args.length() == 0 {
        let last = frames.askers.borrow_mut().pop();
        if let Some((_, before)) = last {
            answer_for(scope, before);
        }
        return;
    }
    let trace = v8::StackTrace::current_stack_trace(scope, WHOLE_STACK);
    let depth = trace.map_or(0, |t| t.get_frame_count());
    let from = noted_asker(scope, args.get(0));
    let before = answer_for(scope, Some(from));
    frames.askers.borrow_mut().push((depth, before));
}

/// Script that was stopped may have left some.
pub(crate) fn forget_askers(scope: &v8::PinScope) {
    if let Some(frames) = ffi::shared(scope).place.frames.get() {
        frames.askers.borrow_mut().clear();
    }
}

/// `callsFor()`: the number of the frame whose script calls.
fn calls_for(scope: Scope, _args: Args, mut rv: Ret) {
    if let Some((_, home)) = here(scope) {
        let from = initiator(scope, &home);
        rv.set_uint32(if from.place.dead { GONE } else { from.place.id });
    }
}

/// `resolveFor(text)`: a URL for the script that calls.
fn resolve_for(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_null();
    let (Some(text), Some((_, home))) = (to_text(scope, args.get(0)), here(scope)) else {
        return;
    };
    let from = initiator(scope, &home);
    let url = from.state.borrow_mut().resolve_link(&text);
    if let Some(url) = url {
        rv.set(js_str(scope, url.as_str()).into());
    }
}

/// `maySteer()`: throws if the script that calls may not navigate this window,
/// for what happens without the host.
fn may_steer(scope: Scope, _args: Args, _rv: Ret) {
    let Some((frames, home)) = here(scope).filter(|_| ffi::shared(scope).multi.get()) else {
        return;
    };
    let from = initiator(scope, &home);
    if from.place.dead || may_navigate(&frames, &from, &home) != Ok(false) {
        throw_dom(scope, "SecurityError", "the document may not navigate this window");
    }
}

/// Script navigates the current document to a `javascript:` URL. The caller has
/// asked `maySteer`.
pub(crate) fn steer_to_script(scope: &mut v8::PinScope, url: &str) {
    let Some((_, home)) = here(scope) else { return };
    let from = initiator(scope, &home);
    crate::scripts::run_javascript_url(scope, &from, &home, url);
}

/// Whether a document is still that of its frame.
pub(crate) fn is_there(shared: &Rc<Shared>) -> bool {
    let frames = shared.place.frames.get();
    !shared.place.dead && frames.is_none_or(|f| f.get(shared.place.id).is_some_and(|s| Rc::ptr_eq(&s, shared)))
}

/// The frame of a context.
fn of_context(
    scope: &v8::PinScope<'_, '_, ()>,
    frames: &Rc<Frames>,
    context: v8::Local<v8::Context>,
) -> Rc<Shared> {
    let number = context
        .get_embedder_data(scope, FRAME_DATA)
        .and_then(|v| v8::Local::<v8::Integer>::try_from(v).ok())
        .map_or(DEAD.into(), |n| n.value());
    let found = u32::try_from(number).ok().and_then(|id| frames.get(id));
    found.unwrap_or_else(|| frames.dead())
}

/// The frames, and the one whose code is running.
fn here(scope: &v8::PinScope) -> Option<(Rc<Frames>, Rc<Shared>)> {
    let frames = ffi::shared(scope).place.frames.get()?.clone();
    let here = of_context(scope, &frames, scope.get_current_context());
    Some((frames, here))
}

/// Runs `f` with the state of the frame whose context is the current one. For
/// what V8 calls by itself.
pub(crate) fn at_home<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>) -> R,
) -> R {
    if !ffi::shared(scope).multi.get() {
        return f(scope);
    }
    match here(scope) {
        Some((_, home)) => enter(scope, &home, f),
        None => f(scope),
    }
}

/// The same for a property of the window that V8 asks for: `holder` says whose.
pub(crate) fn at_home_of<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    holder: v8::Local<v8::Object>,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>) -> R,
) -> R {
    if !ffi::shared(scope).multi.get() {
        return f(scope);
    }
    let frames = ffi::shared(scope).place.frames.get().cloned();
    match frames.zip(holder.get_creation_context(scope)) {
        Some((frames, context)) => {
            let home = of_context(scope, &frames, context);
            enter(scope, &home, f)
        }
        None => f(scope),
    }
}

/// The frame that a node or a collection belongs to. Looks at `first` first.
fn owner(
    frames: &Frames,
    scope: &v8::PinScope,
    first: &Rc<Shared>,
    value: v8::Local<v8::Value>,
) -> Option<Rc<Shared>> {
    let mut object = v8::Local::<v8::Object>::try_from(value).ok()?;
    if ffi::is_collection(object) {
        // The last field has the wrapper of the node it is about.
        let root = object.get_internal_field(scope, crate::collections::FIELDS - 1)?;
        let root = v8::Local::<v8::Value>::try_from(root).ok()?;
        let root = v8::Local::<v8::Object>::try_from(root).ok()?;
        if !ffi::is_wrapper(root) {
            return None;
        }
        let (own, now) = (ffi::field(object, 0), ffi::field(root, 0));
        if own != now {
            // The node has moved to another document. What a static list has
            // is known by number there, and none has this one.
            ffi::set_field(scope, object, 0, now);
            ffi::set_field(scope, object, 2, (1 << 30) - 1);
        }
        object = root;
    } else if !ffi::is_wrapper(object) {
        return None;
    }
    let node = ffi::wrapper_node(object)?;
    let has = |s: &Shared| {
        let state = s.state.try_borrow();
        state.is_ok_and(|s| s.wrappers.get(node).is_some_and(|w| w.is(object)))
    };
    if has(first) {
        return Some(first.clone());
    }
    let all = frames.all.borrow();
    all.values().find(|s| has(s)).cloned()
}

/// The user has done something in a document: see
/// [`JsRuntime::user_activated`](crate::JsRuntime::user_activated).
pub(crate) fn activate(frames: &Frames, shared: &Shared, now: f64) {
    let below = frames.below(shared.place.id);
    let mut above = Vec::new();
    let mut id = shared.place.id;
    while id != 0 {
        let Some(frame) = frames.get(id) else { break };
        id = frame.place.parent;
        above.push(id);
    }
    for other in frames.list(false) {
        let id = other.place.id;
        if above.contains(&id) || (below.contains(&id) && other.same_origin(shared)) {
            other.state.borrow().live.activate(now);
        }
    }
}

/// Uses up the activation in all documents of the page.
pub(crate) fn use_activation(shared: &Shared) {
    shared.state.borrow().live.use_activation();
    for other in shared.place.frames.get().map(|f| f.list(false)).unwrap_or_default() {
        other.state.borrow().live.use_activation();
    }
}

/// The document of this origin that a node of another frame is in.
pub(crate) fn node_elsewhere(
    scope: &v8::PinScope,
    value: v8::Local<v8::Value>,
) -> Option<(Rc<Shared>, NodeId)> {
    let (frames, home) = here(scope).filter(|(frames, _)| frames.len() > 1)?;
    let of = owner(&frames, scope, &home, value)?;
    let node = ffi::wrapper_node(v8::Local::<v8::Object>::try_from(value).ok()?)?;
    (!Rc::ptr_eq(&of, &home) && of.same_origin(&home)).then_some((of, node))
}

/// Whether frames of these two may touch each other's objects; throws if not.
fn may_touch(scope: &mut v8::PinScope, here: &Rc<Shared>, there: &Rc<Shared>) -> bool {
    if here.same_origin(there) {
        return true;
    }
    enter(scope, here, |scope| {
        throw_dom(scope, "SecurityError", "the object belongs to another origin");
    });
    false
}

/// Whether script of the current document is running.
fn is_home(scope: &v8::PinScope) -> bool {
    let context = ffi::shared(scope).context.borrow();
    context
        .as_ref()
        .is_some_and(|c| *c == scope.get_current_context())
}

/// Whether a node or a collection belongs to the current document. `None` if
/// the value is neither.
fn is_own(scope: &v8::PinScope, value: v8::Local<v8::Value>) -> Option<bool> {
    let mut object = v8::Local::<v8::Object>::try_from(value).ok()?;
    if ffi::is_collection(object) {
        let root = object.get_internal_field(scope, crate::collections::FIELDS - 1)?;
        let root = v8::Local::<v8::Value>::try_from(root).ok()?;
        let root = v8::Local::<v8::Object>::try_from(root).ok()?;
        // Else the node has moved, see `owner`.
        if !ffi::is_wrapper(root) || ffi::field(object, 0) != ffi::field(root, 0) {
            return Some(false);
        }
        object = root;
    } else if !ffi::is_wrapper(object) {
        return None;
    }
    let node = ffi::wrapper_node(object)?;
    let state = ffi::shared(scope).state.try_borrow();
    Some(state.is_ok_and(|s| s.wrappers.get(node).is_some_and(|w| w.is(object))))
}

/// Calls a native function with the state and the context of the document it
/// is about: that of the receiver or of the first argument if they are nodes,
/// else that of the function. One that has `true` as its data is about its own
/// document only; see `ABOUT_A_NODE` in `bindings.rs`.
#[inline(never)]
pub(crate) fn routed<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: Args<'s>,
    rv: Ret<'s>,
    callback: &dyn for<'a, 'b, 'c> Fn(Scope<'a, 'b, 'c>, Args<'b>, Ret<'b>),
) {
    // Script is nearly always about its own document, or none: then there is
    // nothing to switch.
    let only_home = args.data().is_true();
    let own = |scope: &v8::PinScope| {
        if only_home {
            return true;
        }
        is_own(scope, args.this().into())
            .or_else(|| is_own(scope, args.get(0)))
            .unwrap_or(true)
    };
    if is_home(scope) && own(scope) {
        ffi::shared(scope).working(|| callback(scope, args, rv));
        return crate::html::complete(scope);
    }
    let Some((frames, home)) = here(scope) else {
        return;
    };
    let about = match only_home {
        true => None,
        false => owner(&frames, scope, &home, args.this().into()).or_else(|| owner(&frames, scope, &home, args.get(0))),
    };
    let target = about.unwrap_or_else(|| home.clone());
    if may_touch(scope, &home, &target) {
        enter(scope, &target, |scope| {
            target.working(|| callback(scope, args, rv));
            crate::html::complete(scope);
        });
    }
}

/// Runs `f` in the document of the first node in the list, which is of another
/// one if script has taken it from there; without a node, in the current one.
pub(crate) fn about_node<R>(
    scope: &mut v8::PinScope,
    values: &[v8::Local<v8::Value>],
    f: impl FnOnce(&mut v8::PinScope) -> R,
) -> Option<R> {
    let Some((frames, home)) = here(scope).filter(|_| ffi::shared(scope).multi.get()) else {
        return Some(f(scope));
    };
    let target = values.iter().find_map(|&v| owner(&frames, scope, &home, v));
    let target = target.unwrap_or_else(|| home.clone());
    may_touch(scope, &home, &target).then(|| enter(scope, &target, |scope| f(scope)))
}

/// The same for what V8 asks about a collection.
pub(crate) fn about<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    holder: v8::Local<v8::Object>,
    refused: R,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>) -> R,
) -> R {
    if !ffi::shared(scope).multi.get() {
        return f(scope);
    }
    if is_home(scope) && is_own(scope, holder.into()) == Some(true) {
        return f(scope);
    }
    let Some((frames, home)) = here(scope) else {
        return refused;
    };
    let Some(target) = owner(&frames, scope, &home, holder.into()) else {
        return refused;
    };
    if may_touch(scope, &home, &target) {
        enter(scope, &target, f)
    } else {
        refused
    }
}

/// Takes a node of another document of the same origin into the current one,
/// where it is detached afterwards. `None` if the value is no such node.
pub(crate) fn adopt(scope: &mut v8::PinScope, value: v8::Local<v8::Value>) -> Option<NodeId> {
    let to = ffi::shared(scope);
    if !to.multi.get() {
        return None;
    }
    let frames = to.place.frames.get()?.clone();
    let to = frames.get(to.place.id).filter(|s| std::ptr::eq(&**s, to))?;
    let from = owner(&frames, scope, &to, value)?;
    if Rc::ptr_eq(&from, &to) || !from.same_origin(&to) {
        return None;
    }
    let object = v8::Local::<v8::Object>::try_from(value).ok()?;
    let node = ffi::wrapper_node(object)?;
    {
        let state = &mut *from.state.borrow_mut();
        if node == state.doc.root() || state.doc.is_shadow_root(node) {
            return None;
        }
        if state.doc.parent(node).is_some() {
            state.detach(node);
        }
    }
    enter(scope, &from, crate::scripts::settle);
    let (source, target) = (&mut *from.state.borrow_mut(), &mut *to.state.borrow_mut());
    // Reactions may have changed anything.
    if !source.doc.is_alive(node) || source.doc.parent(node).is_some() {
        return None;
    }
    let mut nodes = Vec::new();
    crate::node::subtree(&source.doc, node, &mut nodes);
    if !target.has_name_room() || !target.may_create(nodes.len()) {
        return None;
    }
    // A native function of the source that waits for script may know them.
    from.hold_ids(source);
    // Before the source forgets the nodes.
    let started: std::collections::HashSet<NodeId> = nodes.iter().copied().filter(|n| source.started_scripts.contains(n)).collect();
    let force_async: std::collections::HashMap<_, _> = nodes.iter()
        .filter_map(|n| Some((*n, *source.force_async.get(n)?)))
        .collect();
    let mut made_as: std::collections::HashMap<_, _> = nodes.iter().filter_map(|n| Some((*n, source.made_as.get(n)?.clone()))).collect();
    let held = |n: &NodeId| {
        source.pinned.contains(n)
            || source.running.contains(n)
            || source.kept.contains(n)
            || source.parsing.as_ref().is_some_and(|p| p.holds_any(&[*n]))
    };
    let pairs = if nodes.iter().any(held) {
        // The embedder or a running script refers to a node by its number, so
        // the nodes stay, and what moves is a copy that gets the wrappers.
        let copy = source.doc.clone_node(node, true);
        let mut copies = Vec::new();
        crate::node::subtree(&source.doc, copy, &mut copies);
        let moved = target.doc.adopt_node(&mut source.doc, copy).ok()?;
        if copies.len() != nodes.len() || moved.len() != nodes.len() {
            // A shadow root that cannot be cloned.
            target.doc.remove(moved.first()?.1).ok()?;
            return None;
        }
        let moved: std::collections::HashMap<NodeId, NodeId> = moved.into_iter().collect();
        let pairs = nodes.iter().zip(&copies);
        pairs
            .filter_map(|(&old, copy)| Some((old, *moved.get(copy)?)))
            .collect()
    } else {
        source.let_go(&nodes);
        target.doc.adopt_node(&mut source.doc, node).ok()?
    };
    let mut first = None;
    for (old, new) in pairs {
        first = first.or(Some(new));
        if let Some(wrapper) = source.wrappers.take(old) {
            source.wrappers.detached = source.wrappers.detached.saturating_sub(1);
            ffi::set_field(scope, wrapper.local(scope), 0, new.index() as u32);
            target.wrappers.insert(new, wrapper);
            target.wrappers.detached += 1;
        }
        if target.doc.tag(new) == Some(lean_dom::atoms::SCRIPT) {
            // Nothing is known of its text here.
            crate::policy::text_changed(target, new);
        }
        if started.contains(&old) {
            target.started_scripts.insert(new);
        }
        if let Some(&force) = force_async.get(&old) {
            target.force_async.insert(new, force);
        }
        if let Some(is) = made_as.remove(&old) {
            target.made_as.insert(new, is);
        }
        if target.doc.tag(new) == Some(atoms::IMG) {
            // It loads here, also if nobody inserts it.
            target.record(crate::mutation::MutationRecord::Attribute { element: new, name: atoms::SRC });
        }
    }
    source.index.invalidate();
    target.index.invalidate();
    source.changed_unseen();
    first
}

// ----- messages between windows -----

/// `post(target, value, buffers, ports, origin)`: `postMessage` to the window
/// of another frame. `origin` is `*`, `/` for that of the sender or an origin.
fn post(scope: Scope, args: Args, _rv: Ret) {
    let Some((frames, home)) = here(scope) else {
        return;
    };
    let home = initiator(scope, &home);
    if home.place.dead {
        return;
    }
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    let remote = frames.remotes.look(&frames, id).is_some();
    let target = frame_arg(scope, &frames, args.get(0));
    if target.is_none() && !remote {
        return;
    }
    let Some(wanted) = to_text(scope, args.get(4)) else {
        return;
    };
    // Reject a full queue before taking ownership of transferred endpoints.
    if target.as_ref().is_some_and(|t| t.queues.borrow().tasks.len() >= t.limits.timers) {
        return throw_dom(scope, "QuotaExceededError", "too many tasks are waiting");
    }
    let Some(prepared) = messages::prepare(scope, args.get(1), args.get(2), args.get(3), args.get(5).is_true()) else {
        return;
    };
    let Some(target) = target else {
        let packet = prepared.finish();
        let origin = home.origin().text().to_owned();
        let target = if wanted == "/" { origin.clone() } else { wanted };
        // An opaque origin, or one that is none, is equal to no other.
        if target != "null" && !target.is_empty() {
            let message = WindowMessage {
                packet,
                origin,
                target,
            };
            home.host.borrow_mut().post_to_remote(FrameId(id), message);
        }
        return;
    };
    // Decided now, so that a document that comes meanwhile gets nothing meant
    // for this one. Script that has not run yet does not listen.
    let origin = target.origin();
    let fits = match wanted.as_str() {
        "*" => true,
        "/" => home.origin() == origin,
        _ => wanted == origin.text() && wanted != "null",
    };
    if !fits || !target.is_realised() {
        drop(prepared.finish());
        return;
    }
    let message = || Posted {
        packet: prepared.finish(),
        origin: home.origin().text().to_owned(),
        source: Some(home.place.id),
    };
    if !remotes::queue(scope, &target, message) {
        throw_dom(scope, "QuotaExceededError", "too many tasks are waiting");
    }
}

/// `posted()`: the next message from another window: `[value, ports, origin,
/// source]`.
fn posted(scope: Scope, _args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    let next = shared.place.posted.borrow_mut().pop_front();
    let Some(Posted {
        packet,
        origin,
        source,
    }) = next
    else {
        return;
    };
    if let Some((value, ports)) = messages::unpack(scope, packet) {
        let list = [
            value,
            ports,
            js_str(scope, &origin).into(),
            match source {
                Some(id) => v8::Integer::new_from_unsigned(scope, id).into(),
                None => v8::null(scope).into(),
            },
        ];
        rv.set(v8::Array::new_with_elements(scope, &list).into());
    } else {
        rv.set_bool(false);
    }
}

// ----- the tree of windows -----

fn frame_arg(
    scope: &v8::PinScope,
    frames: &Frames,
    value: v8::Local<v8::Value>,
) -> Option<Rc<Shared>> {
    let id = value.uint32_value(scope)?;
    let found = frames.get(id)?;
    is_shown(frames, &found).then_some(found)
}

/// The parent and the number of frames of a window in another runtime.
fn remote_arg(
    scope: &v8::PinScope,
    frames: &Frames,
    value: v8::Local<v8::Value>,
) -> Option<(u32, u32)> {
    if frames.remotes.is_empty() {
        return None;
    }
    frames.remotes.look(frames, value.uint32_value(scope)?)
}

/// Whether the element of a frame is still in the document of its parent.
pub(crate) fn is_shown(frames: &Frames, shared: &Shared) -> bool {
    let Some(element) = shared.place.element else {
        return true;
    };
    let parent = frames.get(shared.place.parent);
    parent.is_some_and(|p| {
        let shown = p.state.borrow_mut().is_connected(element);
        shown && is_shown(frames, &p)
    })
}

/// The mark on the global object of a world.
fn world_key<'s>(scope: &v8::PinScope<'s, '_, ()>) -> v8::Local<'s, v8::Private> {
    v8::Private::for_api(scope, Some(js_name(scope, "leanium world")))
}

/// Whether the current context is a world, see [`world`]. What goes wrong there is nothing
/// for the page: an event about it would lead the page to an object of the world.
pub(crate) fn in_world(scope: &v8::PinScope) -> bool {
    if !ffi::shared(scope).heap.worlds.get() {
        return false;
    }
    let global = scope.get_current_context().global(scope);
    global.has_private(scope, world_key(scope)) == Some(true)
}

/// The same for the context that an object was made in.
pub(crate) fn from_world(scope: &mut v8::PinScope, object: v8::Local<v8::Object>) -> bool {
    if !ffi::shared(scope).heap.worlds.get() {
        return false;
    }
    let Some(context) = object.get_creation_context(scope) else { return false };
    let scope = &mut v8::ContextScope::new(scope, context);
    in_world(scope)
}

/// `world(source)`: runs a script in a new context that has nothing but the language, and
/// returns its value. Nothing leads there from the page but what the caller lets out. With
/// an object of such a world as well, the script runs in the global scope of that one, and with
/// `true` in that of the page, whatever its policies say of `eval`.
fn world(scope: Scope, args: Args, mut rv: Ret) {
    let Ok(source) = v8::Local::<v8::String>::try_from(args.get(0)) else { return };
    if args.get(1).is_true() {
        // An error is that of the caller.
        if let Some(value) = v8::Script::compile(scope, source, None).and_then(|script| script.run(scope)) {
            rv.set(value);
        }
        return;
    }
    let shared = ffi::shared(scope);
    let context = match v8::Local::<v8::Object>::try_from(args.get(1)) {
        Ok(inside) => inside.get_creation_context(scope),
        Err(_) => {
            let context = v8::Context::new(scope, v8::ContextOptions::default());
            if shared.place.frames.get().is_some() {
                set_number(scope, context, shared.place.id as i32);
            }
            shared.heap.worlds.set(true);
            let scope = &mut v8::ContextScope::new(scope, context);
            let yes = v8::Boolean::new(scope, true).into();
            context.global(scope).set_private(scope, world_key(scope), yes);
            Some(context)
        }
    };
    let Some(context) = context else { return };
    let value = {
        let scope = &mut v8::ContextScope::new(scope, context);
        if !in_world(scope) {
            return;
        }
        let value = v8::Script::compile(scope, source, None).and_then(|script| script.run(scope));
        value.map(|v| v8::Global::new(scope, v))
    };
    if let Some(value) = value {
        rv.set(v8::Local::new(scope, value));
    }
}

/// `peer(id)`: the global object of a frame of the same origin, `null` for
/// that of another one, `undefined` if there is no such frame any more.
fn peer(scope: Scope, args: Args, mut rv: Ret) {
    let Some((frames, home)) = here(scope) else {
        return;
    };
    let Some(target) = frame_arg(scope, &frames, args.get(0)) else {
        if remote_arg(scope, &frames, args.get(0)).is_some() {
            rv.set_null();
        }
        return;
    };
    if !home.same_origin(&target) {
        return rv.set_null();
    }
    let global = enter(scope, &target, |scope| {
        let context = scope.get_current_context();
        v8::Global::new(scope, context.global(scope))
    });
    rv.set(v8::Local::new(scope, global).into());
}

/// `frameDocument(iframe)`: the document in it if it has the same origin, else
/// `null`.
fn frame_document(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_null();
    let shared = ffi::shared(scope);
    let (Some(node), Some(frames)) = (node_arg(scope, args.get(0)), shared.place.frames.get())
    else {
        return;
    };
    let found = find_or_open(scope, node).and_then(|id| frames.get(id));
    let Some(found) = found.filter(|f| f.same_origin(shared)) else {
        return;
    };
    let document = enter(scope, &found, |scope| {
        let state = &mut *found.state.borrow_mut();
        let root = state.doc.root();
        wrap(scope, state, root).map(|o| v8::Global::new(scope, o))
    });
    if let Some(document) = document {
        rv.set(v8::Local::new(scope, document).into());
    }
}

/// The frame of an element of the current document. Asks the host for one if
/// there is none.
fn find_or_open(scope: &mut v8::PinScope, node: NodeId) -> Option<u32> {
    let shared = ffi::shared(scope);
    let frames = shared.place.frames.get()?;
    if !shared.state.borrow_mut().is_connected(node) {
        return None;
    }
    if let Some(found) = frames.of(shared.place.id, node) {
        return Some(found.place.id);
    }
    if let Some(remote) = frames.remotes.of(shared.place.id, node) {
        return Some(remote);
    }
    if frames.len() > shared.limits.frames {
        return None;
    }
    let init = {
        let state = &mut *shared.state.borrow_mut();
        shared.host.borrow_mut().open_frame(&state.view(), node)
    };
    let id = frames.open(shared.place.id, node, init?).ok()?;
    Some(id.0)
}

/// `frameAt(id, key)`: the child of a frame with an index or a name, or 0.
fn frame_at(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_uint32(0);
    let Some((frames, _)) = here(scope) else {
        return;
    };
    if frames.len() < 2 && frames.remotes.is_empty() {
        return;
    }
    let Some(parent) = frame_arg(scope, &frames, args.get(0)) else {
        return;
    };
    let children = frames.children(&parent);
    let found = if args.get(1).is_number() {
        let index = args.get(1).uint32_value(scope).unwrap_or(u32::MAX);
        children.get(index as usize)
    } else {
        let Some(name) = to_text(scope, args.get(1)) else {
            return;
        };
        let named = |&&id: &&u32| {
            !name.is_empty()
                && match frames.get(id) {
                    Some(s) => *s.place.name.borrow() == name,
                    None => frames.remotes.is_named(id, &name),
                }
        };
        children.iter().find(named)
    };
    if let Some(found) = found {
        rv.set_uint32(*found);
    }
}

/// `frameCount(id)`: `window.length`
fn frame_count(scope: Scope, args: Args, mut rv: Ret) {
    let count = here(scope).and_then(|(frames, _)| {
        if let Some((_, length)) = remote_arg(scope, &frames, args.get(0)) {
            return Some(length);
        }
        let parent = frame_arg(scope, &frames, args.get(0))?;
        Some(frames.children(&parent).len() as u32)
    });
    rv.set_uint32(count.unwrap_or(0));
}

/// `frameParent(id)`: the number of the parent; that of the page is its own.
/// With true, the parent origin. With false, the embedder's verdict for all ancestors.
fn frame_parent(scope: Scope, args: Args, mut rv: Ret) {
    let Some((frames, _)) = here(scope) else {
        return;
    };
    if let Some(found) = frame_arg(scope, &frames, args.get(0)) {
        if args.get(1).is_false() {
            if let Some(safe) = found.place.safe_ancestors.get() {
                rv.set_bool(safe);
            }
            return;
        }
        let above = frames.remotes.above().filter(|_| found.place.is_main());
        let parent = above.unwrap_or(found.place.parent);
        if args.get(1).is_true() {
            if let Some(ancestor) = frames.get(parent) {
                rv.set(js_str(scope, ancestor.origin().text()).into());
            }
        } else {
            rv.set_uint32(parent);
        }
    } else if args.get(1).is_true() {
        return;
    } else if let Some((parent, _)) = remote_arg(scope, &frames, args.get(0)) {
        rv.set_uint32(parent);
    }
}

/// `frameSelf()`: the number of the frame whose code this is.
fn frame_self(scope: Scope, _args: Args, mut rv: Ret) {
    rv.set_uint32(here(scope).map_or(0, |(_, home)| home.place.id));
}

/// `frameElement()`: the element of this frame, if its document has the same
/// origin.
fn frame_element(scope: Scope, _args: Args, mut rv: Ret) {
    rv.set_null();
    let Some((frames, home)) = here(scope) else {
        return;
    };
    let (Some(element), Some(parent)) = (home.place.element, frames.get(home.place.parent)) else {
        return;
    };
    if !home.same_origin(&parent) || !is_shown(&frames, &home) {
        return;
    }
    let found = enter(scope, &parent, |scope| {
        let object = wrap(scope, &mut parent.state.borrow_mut(), element);
        crate::html::complete(scope);
        object.map(|o| v8::Global::new(scope, o))
    });
    if let Some(found) = found {
        rv.set(v8::Local::new(scope, found).into());
    }
}

/// `frameName(name)`: `window.name`; sets it if there is an argument.
fn frame_name(scope: Scope, args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    if args.length() == 0 {
        return rv.set(js_str(scope, &shared.place.name.borrow()).into());
    }
    if let Some(name) = to_text(scope, args.get(0)) {
        *shared.place.name.borrow_mut() = name;
    }
}

/// What `prelude_frames.js` of a document shares with those of its origin.
fn kin_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    shared: &Shared,
) -> Option<v8::Local<'s, v8::Value>> {
    let hook = shared.state.borrow().hooks.kin.clone()?;
    let found = enter(scope, shared, |scope| {
        let hook = v8::Local::new(scope, hook);
        let this = v8::undefined(scope).into();
        let found = hook.call(scope, this, &[])?;
        Some(v8::Global::new(scope, found))
    })?;
    Some(v8::Local::new(scope, found))
}

/// What `document.referrer` says if the host does not know: a document in a
/// frame comes from the one around it. One of another origin is not told, as
/// that one may have a policy against it.
pub(crate) fn referrer(shared: &Shared) -> String {
    let above = shared.place.frames.get().and_then(|f| f.get(shared.place.parent));
    let above = above.filter(|a| !shared.place.is_main() && a.same_origin(shared));
    let from = above.and_then(|a| url::Url::parse(&a.state.borrow().url).ok());
    let Some(mut from) = from.filter(|u| matches!(u.scheme(), "http" | "https")) else {
        return String::new();
    };
    from.set_fragment(None);
    let _ = from.set_username("");
    let _ = from.set_password(None);
    from.into()
}

/// `kin()`: that of any other document of this origin; `kin(true)`: a list of
/// all of them.
fn kin(scope: Scope, args: Args, mut rv: Ret) {
    let Some((frames, home)) = here(scope).filter(|(frames, _)| frames.len() > 1) else {
        return;
    };
    let mut all = Vec::new();
    for other in frames.list(true) {
        if !Rc::ptr_eq(&other, &home) && other.same_origin(&home) {
            if let Some(found) = kin_of(scope, &other) {
                if !args.get(0).is_true() {
                    return rv.set(found);
                }
                all.push(found);
            }
        }
    }
    if args.get(0).is_true() {
        rv.set(v8::Array::new_with_elements(scope, &all).into());
    }
}

/// The most that a document of the page requires of text that becomes script.
pub(crate) fn strictest(scope: &v8::PinScope) -> TrustedTypes {
    let all = ffi::shared(scope).place.frames.get().map_or_else(Vec::new, |f| f.list(true));
    all.iter().map(|s| s.trusted.get()).max_by_key(|t| *t as u8).unwrap_or(TrustedTypes::Required)
}

/// `kinOf(0, object)`: that of the document an object was made in, if it is
/// another one of this origin.
fn kin_of_object(scope: Scope, args: Args, mut rv: Ret) {
    let Ok(object) = v8::Local::<v8::Object>::try_from(args.get(1)) else {
        return;
    };
    let Some((frames, home)) = here(scope).filter(|_| ffi::shared(scope).multi.get()) else {
        return;
    };
    // Any object may be made in one document and belong to another; nodes are
    // known better.
    let of = owner(&frames, scope, &home, object.into()).or_else(|| {
        let context = object.get_creation_context(scope)?;
        Some(of_context(scope, &frames, context))
    });
    let Some(of) = of.filter(|of| !Rc::ptr_eq(of, &home) && of.same_origin(&home)) else {
        return;
    };
    if let Some(found) = kin_of(scope, &of) {
        rv.set(found);
    }
}

/// The window of a frame for script of `home`.
fn window_for<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    home: &Shared,
    id: u32,
) -> Option<v8::Local<'s, v8::Value>> {
    let hook = home.state.borrow().hooks.kin.clone()?;
    let found = enter(scope, home, |scope| {
        if home.place.id == id {
            let context = scope.get_current_context();
            let global: v8::Local<v8::Value> = context.global(scope).into();
            return Some(v8::Global::new(scope, global));
        }
        let hook = v8::Local::new(scope, hook);
        let this = v8::undefined(scope).into();
        let id = v8::Integer::new_from_unsigned(scope, id).into();
        let found = hook.call(scope, this, &[id])?;
        Some(v8::Global::new(scope, found))
    })?;
    Some(v8::Local::new(scope, found))
}

/// Prototype getters run in the context of their function. Return the proxy
/// of the calling document, even for a getter borrowed from another frame.
pub(crate) fn window_of(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_null();
    let holder = args.this();
    let Some((frames, home)) = here(scope) else {
        // While a snapshot is made.
        return rv.set(scope.get_current_context().global(scope).into());
    };
    let home = initiator(scope, &home);
    if home.place.dead {
        return;
    }
    if holder.internal_field_count() != 1 || !ffi::is_wrapper(holder) {
        return crate::bindings::throw_type_error(scope, "Illegal invocation");
    }
    let Some(target) = owner(&frames, scope, &home, holder.into()) else {
        return crate::bindings::throw_type_error(scope, "Illegal invocation");
    };
    let Some(node) = ffi::wrapper_node(holder).filter(|_| may_touch(scope, &home, &target)) else {
        return;
    };
    if args.data().is_boolean() {
        let tag = if args.data().is_true() {
            atoms::IFRAME
        } else {
            atoms::FRAME
        };
        let state = target.state.borrow();
        if !state.doc.is_html_element(node) || state.doc.tag(node) != Some(tag) {
            return crate::bindings::throw_type_error(scope, "Illegal invocation");
        }
    }
    let is_document = node == target.state.borrow().doc.root();
    if !is_document && target.state.borrow().is_document(node) {
        // One without a window.
        return;
    }
    let id = if is_document {
        Some(target.place.id)
    } else {
        enter(scope, &target, |scope| find_or_open(scope, node))
    };
    if let Some(window) = id.and_then(|id| window_for(scope, &home, id)) {
        rv.set(window);
    }
}

/// `globalOf(node)`: the window of a node that is the document of a frame.
fn global_of(scope: Scope, args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    if node == shared.state.borrow().doc.root() {
        // The function runs in the context of the document.
        rv.set(scope.get_current_context().global(scope).into());
    }
}

/// With a second argument, return only the dirty value, without falling back to markup.
fn current_value(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = node_arg(scope, args.get(0)) else { return rv.set_null() };
    let State { doc, strings, .. } = &mut *ffi::shared(scope).state.borrow_mut();
    match doc.typed_value(node) {
        Some(typed) => rv.set(js_str(scope, typed).into()),
        None if args.length() > 1 => rv.set_null(),
        None => match strings.attr_value(scope, doc, node, lean_dom::atoms::VALUE) {
            Some(value) => rv.set(value.into()),
            None => rv.set_null(),
        },
    }
}

/// `setCurrentValue(input, text)`; with `null` the attribute counts again. That is no change
/// of an attribute: observers and custom elements do not hear of it.
fn set_current_value(scope: Scope, args: Args, _rv: Ret) {
    let Some(node) = node_arg(scope, args.get(0)) else { return };
    if args.length() == 3 {
        let error = args.get(2).is_true();
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        if error != state.doc.has_custom_error(node) {
            state.doc.set_custom_error(node, error);
            state.record(crate::mutation::MutationRecord::Attribute { element: node, name: lean_dom::atoms::VALUE });
        }
        return;
    }
    let text = args.get(1);
    let text = if text.is_null_or_undefined() { None } else { to_text(scope, text) };
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    if state.doc.typed_value(node) == text.as_deref() {
        return;
    }
    let before = state.doc.current_value(node).map(str::to_owned);
    // The default of a <textarea> is its text, so there is nothing to compare with.
    let area = matches!(state.doc.tag(node), Some(lean_dom::atoms::TEXTAREA | lean_dom::atoms::SELECT));
    if state.doc.set_typed_value(node, text.as_deref()).is_ok()
        && (area || state.doc.current_value(node) != before.as_deref())
    {
        // Styles and the layout follow as if it was the attribute.
        state.record(crate::mutation::MutationRecord::Attribute { element: node, name: lean_dom::atoms::VALUE });
    }
}

/// `nodeKind(value)`: the `nodeType` of a node of any document, or 0.
fn node_kind(scope: Scope, args: Args, mut rv: Ret) {
    use lean_dom::NodeKind;
    let node = node_arg(scope, args.get(0));
    let state = ffi::shared(scope).state.borrow();
    if node.is_some_and(|n| state.is_document(n)) {
        return rv.set_uint32(9);
    }
    rv.set_uint32(match node.and_then(|n| state.doc.kind(n)) {
        Some(NodeKind::Element) => 1,
        Some(NodeKind::Text) => 3,
        Some(NodeKind::Comment) => 8,
        Some(NodeKind::Document) => 9,
        Some(NodeKind::Doctype) => 10,
        Some(NodeKind::DocumentFragment) => 11,
        None => 0,
    });
}

/// `adopt(document, node)`: takes a node of another frame into a document.
/// Returns whether it was one.
fn adopt_node(scope: Scope, args: Args, mut rv: Ret) {
    let done = adopt(scope, args.get(1)).is_some();
    rv.set_bool(done);
}

// ----- navigation -----

/// Whether `home` may navigate `target`: itself, what is below it, what is
/// below a frame of its origin, and the page unless a sandbox forbids it.
fn may_navigate(frames: &Frames, home: &Rc<Shared>, target: &Rc<Shared>) -> Result<bool, ()> {
    let mut at = target.clone();
    loop {
        if Rc::ptr_eq(&at, home) {
            return Ok(false);
        }
        match at.place.element.and_then(|_| frames.get(at.place.parent)) {
            Some(parent) => at = parent,
            None => break,
        }
    }
    let sandbox = home.place.sandbox.get();
    if target.place.is_main() {
        return match sandbox {
            None => Ok(false),
            Some(s) if s.top_navigation => Ok(false),
            Some(s) if s.top_navigation_by_user => Ok(true),
            Some(_) => Err(()),
        };
    }
    if sandbox.is_some() {
        return Err(());
    }
    // The target itself or a frame around it has the origin of the source.
    let mut at = target.clone();
    loop {
        if at.same_origin(home) {
            return Ok(false);
        }
        match at.place.element.and_then(|_| frames.get(at.place.parent)) {
            Some(parent) => at = parent,
            None => return Err(()),
        }
    }
}

/// `navigate(id, url, kind)`: 0 with a new entry in the history, 1 without, 2
/// to load it again. Returns whether the host does it. Throws if it is not
/// allowed.
fn navigate(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_bool(false);
    let Some((frames, mut home)) = here(scope) else {
        return;
    };
    let Some(url) = to_text(scope, args.get(1)) else {
        return;
    };
    let target = frame_arg(scope, &frames, args.get(0));
    let kind = match args.get(2).uint32_value(scope) {
        Some(0) => NavigationKind::Push,
        Some(1) => NavigationKind::Replace,
        _ => NavigationKind::Reload,
    };
    // To load a document again is its own business.
    if kind != NavigationKind::Reload {
        home = initiator(scope, &home);
    }
    if home.place.dead {
        return;
    }
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    let allowed = match &target {
        Some(target) => may_navigate(&frames, &home, target),
        None if remote_arg(scope, &frames, args.get(0)).is_none() => return,
        None => remotes::may_navigate(&frames, &home, id),
    };
    let Ok(needs_activation) = allowed else {
        let message = "the document may not navigate this window";
        return throw_dom(scope, "SecurityError", message);
    };
    if url.starts_with("javascript:") {
        // It would run with the origin of the target.
        let Some(target) = target else {
            return rv.set_bool(true);
        };
        crate::scripts::run_javascript_url(scope, &home, &target, &url);
        // Nothing else has to be done about it.
        return rv.set_bool(true);
    }
    if leads_to_files(&home, &url) {
        return rv.set_bool(true);
    }
    let mut blob = None;
    if kind != NavigationKind::Reload && url.starts_with("blob:") {
        blob = enter_task(scope, &home, |scope| crate::media::blob_of(scope, &url));
    }
    let request = NavigationRequest {
        url: &url,
        kind,
        initiator: FrameId(home.place.id),
        initiator_url: &home.state.borrow().url.clone(),
        needs_activation,
        blob: blob.as_ref(),
    };
    rv.set_bool(match target {
        Some(target) => target.host.borrow_mut().navigate(&request),
        None => {
            let mut host = home.host.borrow_mut();
            host.navigate_remote(FrameId(id), &request)
        }
    });
}

/// Whether a document from elsewhere wants to go to a local file. The prelude
/// says so too, but script can change what that relies on.
fn leads_to_files(from: &Shared, url: &str) -> bool {
    let is_file = |url: &str| url.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:"));
    let refused = is_file(url) && !is_file(&from.state.borrow().url);
    if refused {
        let message = format!("Not allowed to load local resource: {url}");
        from.host.borrow_mut().log(LogLevel::Error, &message);
    }
    refused
}

/// `dialog(kind, message, default)`: `alert` (0), `confirm` (1) and `prompt`.
/// Returns the text if it was accepted, `null` if not or if it must not be
/// shown, and `undefined` if there is nobody to ask.
fn dialog(scope: Scope, args: Args, mut rv: Ret) {
    let Some((_, home)) = here(scope) else {
        return;
    };
    let from = initiator(scope, &home);
    let kind = match args.get(0).uint32_value(scope) {
        Some(1) => DialogKind::Confirm,
        Some(2) => DialogKind::Prompt,
        _ => DialogKind::Alert,
    };
    let (Some(message), Some(default)) = (to_text(scope, args.get(1)), to_text(scope, args.get(2))) else {
        return;
    };
    let boxed = |s: &Rc<Shared>| s.place.dead || s.place.sandbox.get().is_some_and(|b| !b.modals);
    // Nor may a frame from elsewhere speak for the page around it.
    let foreign = home.place.main().is_some_and(|top| !home.same_origin(&top));
    if boxed(&home) || boxed(&from) || foreign {
        let message = "a sandboxed or cross-origin frame may not show dialogs";
        home.host.borrow_mut().log(LogLevel::Error, message);
        return rv.set_null();
    }
    let answer = home.host.borrow_mut().dialog(kind, &message, &default);
    match answer {
        None => {}
        Some(None) => rv.set_null(),
        Some(Some(text)) => rv.set(js_str(scope, &text).into()),
    }
}

// Only the calling top-level realm can use a reference. A function borrowed
// by another frame must never send as the top-level document.
fn window_contact(scope: Scope, args: Args, mut rv: Ret) {
    let Some((_, home)) = here(scope) else { return };
    let from = initiator(scope, &home);
    if !Rc::ptr_eq(&from, &home) || home.place.parent != home.place.id || !is_there(&home) {
        return;
    }
    let (Some(action), Some(key), Some(target), Some(data)) = (
        to_text(scope, args.get(0)), to_text(scope, args.get(1)),
        to_text(scope, args.get(2)), to_text(scope, args.get(3)),
    ) else { return };
    if let Some(answer) = home.host.borrow_mut().window_contact(&action, &key, &target, &data) {
        rv.set(js_str(scope, &answer).into());
    };
}

/// `openWindow(url, name, features)`: `window.open` for another window.
fn open_window(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_bool(false);
    let Some((_, home)) = here(scope) else {
        return;
    };
    let shared = initiator(scope, &home);
    let (Some(url), Some(name), Some(features)) = (
        to_text(scope, args.get(0)),
        to_text(scope, args.get(1)),
        to_text(scope, args.get(2)),
    ) else {
        return;
    };
    if shared.place.sandbox.get().is_some_and(|s| !s.popups) {
        let message = "a sandboxed document may not open windows";
        return shared.host.borrow_mut().log(LogLevel::Error, message);
    }
    if leads_to_files(&shared, &url) {
        return rv.set_bool(true);
    }
    if Rc::ptr_eq(&shared, &home) && home.place.id == home.place.parent && is_there(&home)
        && (url.is_empty() || url == "about:blank" || url.starts_with("https://") || url.starts_with("http://"))
    {
        let to = if url.is_empty() { "about:blank" } else { &url };
        let reply = shared.host.borrow_mut().window_contact("open", &name, to, &features);
        if let Some(key) = reply {
            use_activation(&shared);
            return rv.set(js_str(scope, &key).into());
        }
    }
    let blob = url
        .starts_with("blob:")
        .then(|| enter_task(scope, &shared, |scope| crate::media::blob_of(scope, &url)))
        .flatten();
    let opened = {
        let mut host = shared.host.borrow_mut();
        match &blob {
            Some(blob) => host.open_made(&url, &name, &features, blob),
            None => host.open_window(&url, &name, &features),
        }
    };
    if opened {
        use_activation(&shared);
    }
    rv.set_bool(opened);
}

/// `submitForm(form, submitter)`: returns whether the host does it.
fn submit_form(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_bool(false);
    let shared = ffi::shared(scope);
    let Some(form) = node_arg(scope, args.get(0)) else {
        return;
    };
    let submitter = node_arg(scope, args.get(1));
    if shared.place.sandbox.get().is_some_and(|s| !s.forms) {
        let message = "a sandboxed document may not submit forms";
        shared.host.borrow_mut().log(LogLevel::Error, message);
        return rv.set_bool(true);
    }
    let state = &mut *shared.state.borrow_mut();
    let mut host = shared.host.borrow_mut();
    rv.set_bool(host.submit_form(&state.view(), form, submitter));
}

/// `historyGo(delta)`
fn history_go(scope: Scope, args: Args, mut rv: Ret) {
    let delta = args.get(0).int32_value(scope).unwrap_or(0);
    let shared = ffi::shared(scope);
    // Script of a document that may not lead this window away gets no way
    // around that. Whether there was a click cannot be asked for here.
    if let Some((frames, home)) = here(scope).filter(|_| shared.multi.get()) {
        let from = initiator(scope, &home);
        if from.place.dead || may_navigate(&frames, &from, &home) != Ok(false) {
            let message = "the document may not navigate this window";
            return shared.host.borrow_mut().log(LogLevel::Error, message);
        }
    }
    rv.set_bool(shared.host.borrow_mut().history_go(delta));
}

/// `historyPush(url, replace, state, fragment, directive)`: tells the host of a
/// new entry, which for a fragment is a place to scroll to.
fn history_push(scope: Scope, args: Args, _rv: Ret) {
    let Some(url) = to_text(scope, args.get(0)) else {
        return;
    };
    let Some(state) = messages::write(scope, args.get(2), &Vec::new()) else {
        return;
    };
    let replace = args.get(1).is_true();
    let directive = to_text(scope, args.get(4)).filter(|_| args.get(4).is_string());
    let shared = ffi::shared(scope);
    let mut host = shared.host.borrow_mut();
    if args.get(3).is_true() {
        if let Some(directive) = directive {
            host.fragment_directive(&directive);
        }
        host.push_fragment(&url, replace, &state);
    } else {
        host.push_history(&url, replace, &state);
    }
}

/// `historyLength()`: `undefined` if the host does not know.
fn history_length(scope: Scope, _args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    if let Some(length) = shared.host.borrow_mut().history_length() {
        rv.set_uint32(length);
    }
}

pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    add_native(s, natives, "post", post);
    add_native(s, natives, "posted", posted);
    add_native(s, natives, "peer", peer);
    add_native(s, natives, "world", world);
    add_native(s, natives, "frameDocument", frame_document);
    add_native(s, natives, "frameAt", frame_at);
    add_native(s, natives, "frameCount", frame_count);
    add_native(s, natives, "frameParent", frame_parent);
    add_native(s, natives, "frameSelf", frame_self);
    add_native(s, natives, "frameElement", frame_element);
    add_native(s, natives, "frameName", frame_name);
    add_native(s, natives, "kin", kin);
    add_native(s, natives, "kinOf", kin_of_object);
    add_native(s, natives, "globalOf", global_of);
    add_native(s, natives, "nodeKind", node_kind);
    add_native(s, natives, "currentValue", current_value);
    add_native(s, natives, "setCurrentValue", set_current_value);
    add_native(s, natives, "adopt", adopt_node);
    add_native(s, natives, "navigate", navigate);
    add_native(s, natives, "callsFor", calls_for);
    add_native(s, natives, "asker", asker);
    add_native(s, natives, "answerFor", set_answer);
    add_native(s, natives, "resolveFor", resolve_for);
    add_native(s, natives, "maySteer", may_steer);
    add_native(s, natives, "windowContact", window_contact);
    add_native(s, natives, "openWindow", open_window);
    add_native(s, natives, "dialog", dialog);
    add_native(s, natives, "desktop", crate::desktop::device);
    add_native(s, natives, "protocol", crate::protocol::change);
    add_native(s, natives, "submitForm", submit_form);
    add_native(s, natives, "historyGo", history_go);
    add_native(s, natives, "historyPush", history_push);
    add_native(s, natives, "historyLength", history_length);
}

// ----- the loop -----

/// All documents that can run something.
fn running(scope: &v8::Isolate) -> Vec<Rc<Shared>> {
    let frames = ffi::shared(scope).place.frames.get();
    frames.map_or_else(Vec::new, |f| f.list(true))
}

/// Runs `f` for each document with a context.
pub(crate) fn each(scope: &mut v8::PinScope, mut f: impl FnMut(&mut v8::PinScope)) {
    if !ffi::shared(scope).multi.get() {
        return f(scope);
    }
    for shared in running(scope) {
        enter_task(scope, &shared, &mut f);
    }
}

/// Runs the next task of any document; they take turns. Called with the page
/// current.
pub(crate) fn run_one(scope: &mut v8::PinScope) -> bool {
    let shared = ffi::shared(scope);
    let frames = shared.place.frames.get();
    let Some(frames) = frames.filter(|_| shared.multi.get() && shared.place.is_main()) else {
        return event_loop::run_one(scope);
    };
    let turn = frames.turn.get();
    let mut list = frames.list(true);
    let after = list.iter().position(|s| s.place.id > turn).unwrap_or(0);
    list.rotate_left(after);
    for shared in list {
        if enter_task(scope, &shared, event_loop::run_one) {
            frames.turn.set(shared.place.id);
            return true;
        }
    }
    false
}

/// When the next timer of the documents that [`run_one`] looks after is due.
pub(crate) fn next_due(scope: &v8::Isolate) -> Option<f64> {
    let shared = ffi::shared(scope);
    if !shared.multi.get() || !shared.place.is_main() {
        return shared.queues.borrow_mut().next_due();
    }
    let due = running(scope);
    let due = due.iter().filter_map(|s| s.queues.borrow_mut().next_due());
    due.min_by(f64::total_cmp)
}
