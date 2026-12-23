//! The script engine as one document of a page uses it.
//!
//! An engine ([`JsRuntime`]) has many documents. Its methods are about the one
//! it was made for, or for the time of [`JsRuntime::in_frame`] about that of a
//! frame. [`Js`] is a handle that remembers which: what is called on it is
//! about its document, and [`Js::page`] about all documents of the engine.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use lean_dom::{Document, NodeId};
use lean_js::{
    BlobData,
    Activity, CodeCacheStats, DomView, FetchResponse, FrameId, InterruptHandle, JsMemory, JsRuntime, Listening, MemoryPressure,
    ModuleScript, Mutations, Pending, ResourceRequest, SocketClose, SocketMessage, TopLayerKind, WorkerHandle,
};

use crate::frames::windows::Windows;
use crate::scripts::Watchdog;

/// What the documents of an engine share.
struct Shared {
    js: RefCell<JsRuntime>,
    watchdog: Watchdog,
    windows: RefCell<Windows>,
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
        let watchdog = Watchdog::new(js.interrupt_handle());
        let shared = Shared { js: RefCell::new(js), watchdog, windows: RefCell::new(windows), ran: Cell::new(0) };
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

    /// The engine, about this document. It has to be there.
    pub fn on<R>(&self, f: impl FnOnce(&mut JsRuntime) -> R) -> R {
        let js = &mut *self.page.js.borrow_mut();
        if self.frame == FrameId::MAIN {
            return f(js);
        }
        // Without the frame, everything is about a document that is empty: that
        // happens only while a page ends.
        let mut f = Some(f);
        let found = js.in_frame(self.frame, |js| f.take().map(|f| f(js))).flatten();
        match (found, f) {
            (Some(r), _) => r,
            (None, Some(f)) => f(js),
            (None, None) => unreachable!("called once"),
        }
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
        self.on(|js| js.with_document(f))
    }

    pub fn with_document_mut<R>(&self, f: impl FnOnce(&mut Document) -> R) -> R {
        self.on(|js| js.with_document_mut(f))
    }

    pub fn with_view<R>(&self, f: impl FnOnce(&DomView) -> R) -> R {
        self.on(|js| js.with_view(f))
    }

    pub fn run_parser<R>(&self, f: impl FnOnce(&mut Document) -> R) -> R {
        self.on(|js| js.run_parser(f))
    }

    /// Takes the document. The engine ends if nobody else has it.
    pub fn into_document(self) -> Document {
        let Js { page, frame } = self;
        match Rc::try_unwrap(page).map(|p| p.js.into_inner()) {
            Ok(js) if frame == FrameId::MAIN => js.into_document(),
            Ok(mut js) => js.drop_frame(frame).unwrap_or_default(),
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

// About the document.
pass! { on:
    has_context() -> bool;
    // For the document of the page, these are about all of the engine.
    wants_animation_frame() -> bool;
    wants_layout_delivery() -> bool;
    observes_layout() -> bool;
    set_activity(activity: Activity);
    pending(within: Duration) -> Pending;
    listening(name: &str) -> Listening;
    top_layer() -> Vec<(NodeId, TopLayerKind)>;
    take_mutations() -> Mutations;
    take_resource_requests() -> Vec<ResourceRequest>;
    take_module_requests() -> Vec<String>;
    script_text(node: NodeId) -> String;
    blob(url: &str) -> Option<BlobData>;
    add_module_script(node: NodeId, url: &str, text: Option<&str>) -> ModuleScript;
    is_module_ready(script: &ModuleScript) -> bool;
    mark_script_started(node: NodeId);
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
