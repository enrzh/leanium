//! The script engine as one document of a page uses it.
//!
//! An engine ([`JsRuntime`]) has many documents. Its methods are about the one
//! it was made for, or for the time of [`JsRuntime::in_frame`] about that of a
//! frame. [`Js`] is a handle that remembers which: what is called on it is
//! about its document, and [`Js::page`] about all documents of the engine.
//!
//! The frame may be gone before its session hears of it: script anywhere in the
//! engine can remove it, also its own. Then the engine does nothing for the
//! handle any more, and [`Left`] has the document as it was. In no case is
//! anything done to another document.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use lean_dom::{Document, NodeId};
use lean_js::{
    BlobData,
    Activity, CodeCacheStats, DomView, FetchResponse, FrameId, InterruptHandle, JsMemory, JsRuntime, Listening, MemoryPressure,
    ModuleScript, Mutations, Pending, ResourceRequest, SocketClose, SocketMessage, TopLayerKind, WorkerHandle, MediaId, MediaUpdate,
};

use crate::frames::windows::{Left, Windows};
use crate::watchdog::Watchdog;

/// What the documents of an engine share.
struct Shared {
    js: RefCell<JsRuntime>,
    watchdog: Watchdog,
    windows: RefCell<Windows>,
    left: Left,
    /// Counts the tasks that were run. Script of one document can change others.
    ran: Cell<u64>,
}

/// A document of a script engine.
#[derive(Clone)]
pub(crate) struct Js {
    page: Rc<Shared>,
    frame: FrameId,
}

impl Js {
    /// The document that the engine was made for.
    pub fn new(js: JsRuntime, windows: Windows) -> Js {
        let watchdog = Watchdog::of(js.interrupt_handle());
        let left = windows.left.clone();
        let shared = Shared { js: RefCell::new(js), watchdog, windows: RefCell::new(windows), left, ran: Cell::new(0) };
        Js { page: Rc::new(shared), frame: FrameId::MAIN }
    }

    /// Stops scripts that take too long.
    pub fn watchdog(&self) -> &Watchdog {
        &self.page.watchdog
    }

    /// The other documents of the page. Not to be held while script runs that
    /// may ask for them.
    pub fn windows(&self) -> &RefCell<Windows> {
        &self.page.windows
    }

    /// Which of the documents this is.
    pub fn frame(&self) -> FrameId {
        self.frame
    }

    /// The tasks run so far, in any of the documents.
    pub fn ran(&self) -> u64 {
        self.page.ran.get()
    }

    /// Notes that a task was run.
    pub fn stir(&self) -> u64 {
        self.page.ran.set(self.page.ran.get() + 1);
        self.page.ran.get()
    }

    /// A number that no other engine of the process has while this one lives.
    pub fn number(&self) -> usize {
        Rc::as_ptr(&self.page) as *const () as usize
    }

    /// Another one of the same engine.
    pub fn of(&self, frame: FrameId) -> Js {
        Js { page: self.page.clone(), frame }
    }

    /// The engine, about this document. `None` if the frame is gone; nothing has
    /// happened then.
    pub fn on<R>(&self, f: impl FnOnce(&mut JsRuntime) -> R) -> Option<R> {
        let js = &mut *self.page.js.borrow_mut();
        if self.frame == FrameId::MAIN { Some(f(js)) } else { js.in_frame(self.frame, f) }
    }

    /// The same for what can be done with the document alone, if need be with
    /// the one that has stayed behind.
    fn on_or<T, R>(&self, with: T, f: impl FnOnce(&mut JsRuntime, T) -> R, left: impl FnOnce(&mut Document, T) -> R) -> R {
        let mut with = Some(with);
        if let Some(r) = self.on(|js| with.take().map(|w| f(js, w))).flatten() {
            return r;
        }
        let with = with.expect("the frame is gone, so nothing has taken it");
        left(self.page.left.borrow_mut().entry(self.frame).or_default(), with)
    }

    fn on_or_default<R: Default>(&self, f: impl FnOnce(&mut JsRuntime) -> R) -> R {
        self.on(f).unwrap_or_default()
    }

    /// The session of the document has ended.
    pub fn forget(&self) {
        self.page.left.borrow_mut().remove(&self.frame);
    }

    /// The engine, about all its documents.
    pub fn page<R>(&self, f: impl FnOnce(&mut JsRuntime) -> R) -> R {
        f(&mut self.page.js.borrow_mut())
    }

    /// Runs `f` with the document. May be nested for that of the page.
    pub fn with_document<R>(&self, f: impl FnOnce(&Document) -> R) -> R {
        if self.frame == FrameId::MAIN {
            return self.page.js.borrow().with_document(f);
        }
        self.on_or(f, |js, f| js.with_document(f), |doc, f| f(doc))
    }

    pub fn with_document_mut<R>(&self, f: impl FnOnce(&mut Document) -> R) -> R {
        self.on_or(f, |js, f| js.with_document_mut(f), |doc, f| f(doc))
    }

    /// `None` if the frame is gone, as for [`on`](Self::on).
    pub fn with_view<R>(&self, f: impl FnOnce(&DomView) -> R) -> Option<R> {
        self.on(|js| js.with_view(f))
    }

    /// Runs `f` with the document, and with what script has to say about it if
    /// the frame is still there.
    pub fn look<R>(&self, f: impl FnOnce(&Document, Option<&DomView>) -> R) -> R {
        self.on_or(f, |js, f| js.with_view(|v| f(v.document, Some(v))), |doc, f| f(doc, None))
    }

    /// Whether the frame is gone, and with it the document.
    pub fn is_gone(&self) -> bool {
        self.frame != FrameId::MAIN && self.on(|_| ()).is_none()
    }

    pub fn run_parser<R>(&self, f: impl FnOnce(&mut Document) -> R) -> R {
        self.on_or(f, |js, f| js.run_parser(f), |doc, f| f(doc))
    }

    /// Takes the document. The engine ends if nobody else has it.
    pub fn into_document(self) -> Document {
        let Js { page, frame } = self;
        let left = page.left.clone();
        match Rc::try_unwrap(page).map(|p| p.js.into_inner()) {
            Ok(js) if frame == FrameId::MAIN => js.into_document(),
            Ok(mut js) => js.drop_frame(frame).unwrap_or_else(|| left.borrow_mut().remove(&frame).unwrap_or_default()),
            Err(page) => Js { page, frame }.with_document_mut(std::mem::take),
        }
    }
}

/// Methods of the engine as they are.
macro_rules! pass {
    ($how:ident: $($name:ident($($arg:ident: $t:ty),*) $(-> $r:ty)?;)*) => {
        impl Js {
            $(pub fn $name(&self $(, $arg: $t)*) $(-> $r)? { self.$how(|js| js.$name($($arg),*)) })*
        }
    };
}

// About the document. Nothing is there and nothing is wanted if its frame is
// gone.
pass! { on_or_default:
    has_context() -> bool;
    set_encoding(label: &str) -> bool;
    set_pointed(hovered: Option<NodeId>, active: Option<NodeId>);
    user_activated();
    is_design_mode() -> bool;
    edit_pause(host: NodeId);
    // For the document of the page, these are about all of the engine.
    wants_animation_frame() -> bool;
    wants_layout_delivery() -> bool;
    observes_layout() -> bool;
    set_activity(activity: Activity);
    popover_invokers() -> Vec<(NodeId, NodeId)>;
    pending(within: Duration) -> Pending;
    top_layer() -> Vec<(NodeId, TopLayerKind)>;
    take_mutations() -> Mutations;
    take_resource_requests() -> Vec<ResourceRequest>;
    take_module_requests() -> Vec<lean_js::ModuleRequest>;
    script_text(node: NodeId) -> String;
    blob(url: &str) -> Option<BlobData>;
    is_module_ready(script: &ModuleScript) -> bool;
    mark_script_started(node: NodeId);
    is_script_touched(node: NodeId) -> bool;
    hide_unslotted();
    begin_parsing();
    end_parsing();
    complete_fetch(id: u32, result: Result<FetchResponse, String>);
    end_response(id: u32, result: Result<(), String>);
    response_backlog(id: u32) -> usize;
    socket_backlog(id: u32) -> usize;
    socket_opened(id: u32, protocol: &str, extensions: &str);
    socket_message(id: u32, message: SocketMessage) -> usize;
    socket_sent(id: u32, count: usize);
    socket_closed(id: u32, close: SocketClose);
    socket_failed(id: u32, reason: &str);
    media_update(id: MediaId, update: &MediaUpdate);
}

impl Js {
    pub fn listening(&self, name: &str) -> Listening {
        self.on(|js| js.listening(name)).unwrap_or(Listening::No)
    }

    pub fn add_module_script(&self, node: NodeId, url: &str, text: Option<&str>) -> Option<ModuleScript> {
        self.on(|js| js.add_module_script(node, url, text))
    }
}

// About all documents.
pass! { page:
    now() -> f64;
    low_memory(pressure: MemoryPressure);
    memory_usage() -> JsMemory;
    workers() -> Vec<WorkerHandle>;
    interrupt_handle() -> InterruptHandle;
    clear_interrupt();
    store_code_caches(most: Duration) -> bool;
    code_cache_stats() -> CodeCacheStats;
}
