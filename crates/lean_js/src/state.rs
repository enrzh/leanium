//! The state shared between the runtime and its V8 callbacks.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use lean_dom::{Atom, Document, NodeId};

use crate::bindings::Templates;
use crate::codecache::CodeCaches;
use crate::canvas::Canvases;
use crate::collections::Collections;
use crate::event_loop::Queues;
use crate::fastmap::FastSet;
use crate::frames::Place;
use crate::ffi::{self, Slot};
use crate::host::JsHost;
use crate::html::Interfaces;
use crate::layout::LayoutObservers;
use crate::limits::JsLimits;
use crate::messages::{Mailbox, Ports};
use crate::modules::ModuleMap;
use crate::mutation::{ChangeLog, MutationRecord, Mutations, ShadowChange};
use crate::node::TreeIndex;
use crate::observer::Observers;
use crate::parsing::Parsing;
use crate::policy::Policy;
use crate::scripts::ResourceRequest;
use crate::selector::SelectorList;
use crate::shadow::AdoptedSheets;
use crate::sockets::Sockets;
use crate::strings::StringCaches;
use crate::workers::{Inside, Workers};

/// The host, which `matches()` asks from the middle of a search, too.
pub(crate) type HostCell = RefCell<Box<dyn JsHost>>;

/// Everything callbacks can reach. Borrow rule: never hold a borrow of a cell
/// while calling into JavaScript.
pub(crate) struct Shared {
    pub state: RefCell<State>,
    pub queues: RefCell<Queues>,
    pub host: Rc<HostCell>,
    /// Shared with the frames of the page.
    pub templates: OnceCell<Rc<Templates>>,
    /// `HTMLDivElement` and its siblings, made on first use.
    pub interfaces: RefCell<Interfaces>,
    pub modules: RefCell<ModuleMap>,
    pub caches: RefCell<CodeCaches>,
    /// What came from other threads.
    pub mail: Arc<Mailbox>,
    pub online: Cell<bool>,
    pub _network: Option<lean_sys::NetworkWatch>,
    pub ports: RefCell<Ports>,
    pub workers: RefCell<Workers>,
    pub sockets: RefCell<Sockets>,
    pub idb: RefCell<crate::idb::Idb>,
    pub highlights: RefCell<crate::highlights::Highlights>,
    pub pointers: RefCell<crate::events::Pointers>,
    pub players: RefCell<crate::media::Players>,
    /// Whether transactions wait for the end of the microtasks.
    pub settle: Cell<bool>,
    /// Whether a task is queued for what an interrupt has cut off, see
    /// `event_loop::put_off`.
    pub put_off: Cell<bool>,
    /// Set in the runtime of a worker.
    pub inside: Option<Rc<Inside>>,
    /// The heap is that of the page and all its frames.
    pub heap: Rc<Heap>,
    /// The context of the document. A frame has none until script needs it.
    pub context: RefCell<Option<v8::Global<v8::Context>>>,
    /// Whether the page has frames with script, see `frames.rs`.
    pub multi: Cell<bool>,
    /// How many native functions are at work on this document, see
    /// [`Shared::working`], and whether its ids stay unused meanwhile.
    pub working: Cell<u32>,
    pub holds_ids: Cell<bool>,
    /// What the document is in the tree of frames.
    pub place: Place,
    /// `now()` when the document was loaded.
    pub time_origin: Cell<f64>,
    /// How far the runtime's clock is ahead of the host's, because the
    /// embedder skipped the time until a timer.
    pub skipped: Rc<Cell<f64>>,
    /// Whether the isolate was made from a snapshot, so that contexts come
    /// from it too and the templates are the ones it holds.
    pub from_snapshot: Cell<bool>,
    /// Whether an HTML interface waits for its members, see `html::complete`.
    pub undecorated: Cell<bool>,
    /// Whether the document has a content security policy.
    pub policed: Cell<bool>,
    /// What the document says about trusted types.
    pub trusted: Cell<crate::host::TrustedTypes>,
    /// `null`, `true` and the like, for callbacks on the quick path.
    pub roots: Cell<ffi::Roots>,
    /// Set while an `error` event is dispatched: what fails in its listeners
    /// must not cause another one.
    pub reporting: Cell<bool>,
    /// Whether the document is `interactive` and script has not heard of it.
    pub unannounced: Cell<bool>,
    /// How many scripts of `document.write` are on the stack.
    pub writing: Cell<u32>,
    /// The document between `document.open` and its `load`.
    pub written: RefCell<crate::writing::Writing>,
    pub limits: JsLimits,
}

/// A heap limit, or none, that any thread may read and set.
#[derive(Default)]
pub(crate) struct Limit(AtomicUsize);

impl Limit {
    pub fn get(&self) -> Option<usize> {
        Some(self.0.load(Ordering::Acquire)).filter(|&limit| limit != 0)
    }

    pub fn set(&self, limit: Option<usize>) {
        self.0.store(limit.unwrap_or(0), Ordering::Release);
    }

    pub fn take(&self) -> Option<usize> {
        Some(self.0.swap(0, Ordering::AcqRel)).filter(|&limit| limit != 0)
    }
}

/// The part of [`Heap`] that V8 leads to when a heap is full. That may be on a
/// thread that compiles, while the page runs on its own.
#[derive(Default)]
pub(crate) struct Alarm {
    pub interrupt: OnceLock<v8::IsolateHandle>,
    /// Set to the original heap limit when the limit was hit.
    pub out_of_memory: Limit,
    /// Set by the allocator when an array buffer is refused. V8 then collects
    /// garbage as if the heap were full and reports that it is.
    pub buffer_refused: Arc<AtomicBool>,
    /// The heap limit to restore after such a false alarm.
    pub limit_raised: Limit,
}

const _: () = {
    const fn for_all_threads<T: Send + Sync>() {}
    for_all_threads::<Alarm>();
};

/// What the heap limit of an isolate needs to know.
#[derive(Default)]
pub(crate) struct Heap {
    pub alarm: Alarm,
    /// The heap limit to go back to, if the present one is higher since more
    /// than that was in use when the heap was cleaned up.
    pub limit_above: Cell<Option<usize>>,
    /// Whether the page holds on to far more than it may have. None of
    /// its scripts runs then: each could only fill the heap further, until
    /// there is nothing left of the 4 GB that all heaps of a process share.
    pub lost: Cell<bool>,
    /// Whether the machine code is about to be looked at.
    pub code_checked: Cell<bool>,
    /// Lets each document sweep weak prelude references after a collection.
    pub collections: Cell<u64>,
    /// The number of the run of script, see `event_loop::runs`. There is none
    /// before a prelude has asked for it.
    pub runs: OnceCell<v8::SharedRef<v8::BackingStore>>,
    /// How often script was stopped, see `event_loop::Batch`.
    pub cuts: Cell<u32>,
    /// Whether script of the prelude was stopped that has to be run again, see
    /// `event_loop::make_up`.
    pub unfinished: Cell<bool>,
    /// The types of events that script has listened to, and whether it could
    /// prevent something.
    pub listened: RefCell<HashMap<String, bool>>,
    /// Whether there is a world of an extension, see `frames::in_world`.
    pub worlds: Cell<bool>,
    /// Modules of WebAssembly that are being read.
    pub compiles: crate::compiles::Compiles,
}

impl Heap {
    pub fn new(buffer_refused: Arc<AtomicBool>) -> Heap {
        let alarm = Alarm { buffer_refused, ..Alarm::default() };
        Heap { alarm, ..Heap::default() }
    }

    /// Whether script has filled the heap in this task, or the page is
    /// [lost](Heap::lost). What is left of the task is dropped then and not put
    /// off, as each callback could fill the heap once more.
    pub fn is_full(&self) -> bool {
        self.lost.get() || self.out_of_memory.get().is_some()
    }
}

impl Deref for Heap {
    type Target = Alarm;
    fn deref(&self) -> &Alarm {
        &self.alarm
    }
}

impl Shared {
    /// Runs a native function on this document. It may hold the ids of nodes
    /// while it calls script, as to read an argument, and script may have
    /// another frame take these nodes. So the ids of nodes that go meanwhile
    /// are given out again only when no function is at work any more: an old
    /// one names its node or none.
    #[inline(always)]
    pub fn working<R>(&self, f: impl FnOnce() -> R) -> R {
        let depth = self.working.get();
        self.working.set(depth + 1);
        // Without other documents, nodes do not go away.
        if depth > 0 && self.multi.get() && !self.holds_ids.get() {
            self.hold_ids(&mut self.state.borrow_mut());
        }
        let result = f();
        self.working.set(depth);
        if depth == 0 && self.holds_ids.get() {
            self.holds_ids.set(false);
            self.state.borrow_mut().doc.hold_ids(false);
        }
        result
    }

    /// Keeps the ids of nodes that go from now on, if a native function is at
    /// work. To be called before script can make any go.
    #[cold]
    pub fn hold_ids(&self, state: &mut State) {
        if self.working.get() > 0 {
            state.doc.hold_ids(true);
            self.holds_ids.set(true);
        }
    }

    /// Milliseconds on the clock that all of the page's times come from.
    pub fn now(&self) -> f64 {
        let now = match self.place.main() {
            Some(main) => main.host.borrow_mut().now(),
            None => self.host.borrow_mut().now(),
        };
        now + self.skipped.get()
    }

    /// Whether this is a worker that has to end.
    pub fn ended(&self) -> bool {
        self.mail.is_stopped() || self.inside.as_ref().is_some_and(|i| i.closing.get())
    }

    /// The same as Unix time, if the host says how they relate.
    pub fn unix_time(&self) -> Option<f64> {
        let origin = match self.place.main() {
            Some(main) => main.host.borrow_mut().unix_time_origin()?,
            None => self.host.borrow_mut().unix_time_origin()?,
        };
        Some(origin + self.now())
    }
}

pub(crate) struct State {
    pub speech: lean_sys::desktop::Speech,
    pub pad_active: bool,
    pub doc: Document,
    pub url: String,
    pub ready_state: &'static str,
    /// `characterSet`: the name of the encoding the document came in.
    pub encoding: &'static str,
    pub user_agent: String,
    /// Those of the user, with commas.
    pub languages: String,
    /// Whether the browser shows PDF files itself.
    pub pdf_viewer: bool,
    pub viewport: (u32, u32),
    pub device_pixel_ratio: f64,
    pub wrappers: WrapperTable,
    pub index: TreeIndex,
    pub mutations: Mutations,
    /// Counts DOM changes, for the embedder's caches.
    pub version: u64,
    /// The latest changes with old values, for hosts that ask during a script.
    pub log: ChangeLog,
    pub observers: Observers,
    pub layout: LayoutObservers,
    pub canvases: Canvases,
    pub decoders: crate::web::Decoders,
    /// Slots with other nodes that script has to hear of still.
    pub slot_signals: Vec<NodeId>,
    /// The script element that runs, for `document.currentScript`.
    pub current_script: Option<NodeId>,
    /// The elements of all scripts on the stack; they must not be freed.
    pub running: Vec<NodeId>,
    /// Script elements that ran or never will ("already started").
    pub started_scripts: HashSet<NodeId>,
    /// HTML "force async" for scripts created by DOM calls or explicitly
    /// configured. Parser-created scripts need no entry by default.
    pub force_async: HashMap<NodeId, bool>,
    /// What elements were made with as `is`, where the attribute does not tell:
    /// because it was changed since, or because script named it.
    pub made_as: HashMap<NodeId, Option<Box<str>>>,
    /// Resources of inserted elements, for the embedder to load.
    pub requests: Vec<ResourceRequest>,
    /// Nodes the embedder still has a request for; they must not be freed.
    pub pinned: HashSet<NodeId>,
    /// The text of inline modules that script inserted, until the embedder has
    /// dealt with them.
    pub module_texts: HashMap<NodeId, Box<str>>,
    /// Nodes the embedder asked to keep, see `JsRuntime::pin_node`.
    pub kept: HashSet<NodeId>,
    /// What the embedder's parser may still refer to, while it is not done.
    pub parsing: Option<Box<Parsing>>,
    /// What `about:` documents resolve references against: the base URL of
    /// their creator.
    pub inherited_base: Option<String>,
    /// The document base URL and the tree version it was computed for.
    pub base: Option<(u64, url::Url)>,
    pub strings: StringCaches,
    pub collections: Collections,
    pub selectors: SelectorCache,
    /// What matching them found out about the document.
    pub memo: crate::memo::Memo,
    /// Ranges, the selection and node iterators of the page.
    pub ranges: crate::ranges::Ranges,
    /// What the user has changed where the page can be edited.
    pub editing: lean_dom::Editing,
    /// Fragments that script takes for documents, and whether they are XML
    /// documents.
    /// The names that properties of the document have, with the versions they
    /// are from. Made when somebody asks for what the document lacks.
    pub names: RefCell<Option<((u64, u64), std::collections::HashSet<String>)>>,
    /// Counts changes of names and ids.
    pub name_version: u64,
    /// Documents without a window: fragments that look like documents.
    pub inert: crate::fastmap::FastMap<NodeId, Inert>,
    /// Which of those the roots of detached trees belong to.
    pub made: crate::fastmap::FastMap<NodeId, NodeId>,
    /// Roots of other detached trees that belong to no window: they come from
    /// what a template holds, or their document is gone.
    pub loose: FastSet<NodeId>,
    /// Functions the prelude hands back to native code.
    pub hooks: Hooks,
    /// Detached wrappers that trigger the next collection pass.
    pub collect_at: usize,
    /// What a content security policy needs to know about elements.
    pub policy: Policy,
    /// Style sheets that shadow roots have adopted.
    pub sheets: AdoptedSheets,
    pub live: Rc<crate::events::Live>,
    pub limits: JsLimits,
    /// The size of the names after the document last had to make room for
    /// more, and how often it had forgotten names by then.
    pub names_left: (usize, u32),
    /// Nodes made by the running task.
    pub created: usize,
    /// The time of `document.timeline`, on the clock of the host. It stands
    /// still during a task or a frame, once somebody has asked for it.
    pub timeline: Option<f64>,
    /// The time the host has moved animations to for the next frame.
    pub frame_time: Option<f64>,
    /// Whether the host moves animations of script.
    pub animates: bool,
    /// Events of animations that an interrupt has cut off, for the next frame.
    pub late_animations: Vec<crate::animations::AnimationEvent>,
    /// Bytes of source text compiled so far.
    pub source_bytes: usize,
    /// An empty list, kept for its memory.
    pub scratch: Vec<NodeId>,
}

/// A document without a window.
pub(crate) struct Inert {
    /// Its content type, one that `DOMParser` takes.
    pub mime: &'static str,
    pub url: Box<str>,
}

pub(crate) const HTML: &str = "text/html";

impl Inert {
    pub fn new(mime: &str, url: &str) -> Inert {
        let known = [HTML, "text/xml", "application/xhtml+xml", "image/svg+xml"];
        Inert {
            mime: known.into_iter().find(|&k| k == mime).unwrap_or("application/xml"),
            url: url.into(),
        }
    }
}

/// Detached wrappers tolerated before a collection pass is considered. A pass
/// runs a full GC, so it must not interrupt a script that builds a table of
/// 10,000 rows with 3 cells in a fragment (40,000 wrappers that are all still
/// reachable); the price is up to this many wrappers, and about twice as many
/// nodes, kept until the pass.
pub(crate) const MIN_COLLECT: usize = 45_000;

#[derive(Default)]
pub(crate) struct Hooks {
    /// `(name, message) -> DOMException`
    pub dom_exception: Option<v8::Global<v8::Function>>,
    /// `(target, type, bubbles, cancelable)`: dispatches a trusted event.
    pub fire: Option<v8::Global<v8::Function>>,
    /// Settles a `fetch()` promise or an `XMLHttpRequest`.
    pub fetch_done: Option<v8::Global<v8::Function>>,
    /// Delivers queued mutation records.
    pub deliver: Option<v8::Global<v8::Function>>,
    /// `(node, kind, ...)`: runs custom element reactions.
    pub reactions: Option<v8::Global<v8::Function>>,
    /// `(name, prototype)`: adds the members of an HTML interface.
    pub decorate: Option<v8::Global<v8::Function>>,
    /// `(new.target) -> element`: the `HTMLElement` constructor.
    pub construct: Option<v8::Global<v8::Function>>,
    /// Prepares the document for being shown without its shadow trees.
    pub finish: Option<v8::Global<v8::Function>>,
    /// Applies the page's URL and the embedder's settings to a context that
    /// came from a snapshot.
    pub configure: Option<v8::Global<v8::Function>>,
    /// `(message, url, line, column, error) -> handled`: fires `error` at the
    /// window.
    pub error: Option<v8::Global<v8::Function>>,
    /// `(promise, reason) -> handled`: fires `unhandledrejection`.
    pub rejection: Option<v8::Global<v8::Function>>,
    /// `(event, id, ...)`: what came for a port, a channel or a worker, see
    /// `messages::Event`.
    pub receive: Option<v8::Global<v8::Function>>,
    /// The `blob:` URLs of the page and its workers: `(url) -> [type, bytes]`,
    /// `(url, worker, type, bytes)` to add one, `(url, worker)` to remove it.
    pub blob: Option<v8::Global<v8::Function>>,
    /// `()`: the next event of a WebSocket, see `sockets::next_event`.
    pub socket: Option<v8::Global<v8::Function>>,
    /// `()`: there is more of a body, see `streams::arrived`.
    pub arrived: Option<v8::Global<v8::Function>>,
    /// `(id, entries)`: news for an observer, see `layout::tell`.
    pub layout: Option<v8::Global<v8::Function>>,
    /// `()`: hands over what was drawn, see `canvas::flush`.
    pub draw: Option<v8::Global<v8::Function>>,
    /// `(name)` or `(kind, element, texts and numbers)`, see `timing.rs`.
    pub timing: Option<v8::Global<v8::Function>>,
    /// `(name)`: the value of a global that is made on first use, see
    /// `html::provide`.
    pub provide: Option<v8::Global<v8::Function>>,
    /// `()`: what documents of one origin share, see `prelude_frames.js`.
    pub kin: Option<v8::Global<v8::Function>>,
    /// `(call, ...)`: what the browser wants, see `events.rs`.
    pub host: Option<v8::Global<v8::Function>>,
}

impl Hooks {
    /// The hooks from the values `native.hooks` was called with.
    pub fn from_values<'s>(
        scope: &v8::PinScope<'s, '_, ()>,
        get: impl Fn(u32) -> v8::Local<'s, v8::Value>,
    ) -> Hooks {
        let function = |i| {
            v8::Local::<v8::Function>::try_from(get(i))
                .ok()
                .map(|f| v8::Global::new(scope, f))
        };
        Hooks {
            dom_exception: function(0),
            fire: function(1),
            fetch_done: function(2),
            deliver: function(3),
            reactions: function(4),
            decorate: function(5),
            construct: function(6),
            finish: function(7),
            configure: function(8),
            error: function(9),
            rejection: function(10),
            receive: function(11),
            blob: function(12),
            socket: function(13),
            arrived: function(14),
            layout: function(15),
            draw: function(16),
            timing: function(17),
            provide: function(18),
            kin: function(19),
            host: function(20),
        }
    }
}

impl State {
    pub fn new(doc: Document, url: &str) -> State {
        State {
            doc,
            url: url.to_owned(),
            speech: Default::default(),
            pad_active: false,
            ready_state: "loading",
            encoding: "UTF-8",
            user_agent: String::new(),
            pdf_viewer: false,
            languages: String::new(),
            viewport: (0, 0),
            device_pixel_ratio: 1.0,
            wrappers: WrapperTable::default(),
            index: TreeIndex::default(),
            mutations: Mutations::default(),
            version: 0,
            log: ChangeLog::default(),
            observers: Observers::default(),
            layout: LayoutObservers::default(),
            canvases: Canvases::default(),
            decoders: Default::default(),
            slot_signals: Vec::new(),
            current_script: None,
            running: Vec::new(),
            started_scripts: HashSet::new(),
            force_async: HashMap::new(),
            made_as: HashMap::new(),
            requests: Vec::new(),
            pinned: HashSet::new(),
            module_texts: HashMap::new(),
            kept: HashSet::new(),
            parsing: None,
            inherited_base: None,
            base: None,
            strings: StringCaches::new(),
            collections: Collections::default(),
            selectors: SelectorCache::default(),
            memo: Default::default(),
            ranges: Default::default(),
            editing: Default::default(),
            names: Default::default(),
            name_version: 0,
            inert: Default::default(),
            made: Default::default(),
            loose: Default::default(),
            hooks: Hooks::default(),
            collect_at: MIN_COLLECT,
            sheets: AdoptedSheets::default(),
            policy: Policy::default(),
            limits: JsLimits::default(),
            live: Rc::default(),
            names_left: (0, 0),
            created: 0,
            timeline: None,
            frame_time: None,
            animates: false,
            late_animations: Vec::new(),
            source_bytes: 0,
            scratch: Vec::new(),
        }
    }

    /// Logs a change for the embedder.
    pub fn record(&mut self, record: MutationRecord) {
        self.version += 1;
        self.mutations.push(record);
        if self.log.is_on() {
            self.log.push(&self.doc, self.version, record);
        }
        if let MutationRecord::Freed { node } = record {
            self.log.note_freed(self.version, node);
        }
    }

    /// Logs a change that shows in no record.
    pub fn record_shadow(&mut self, change: ShadowChange) {
        self.version += 1;
        if self.log.is_on() {
            self.log.push_shadow(self.version, change);
        }
    }

    /// The document changed in ways nobody has listed.
    pub fn changed_unseen(&mut self) {
        self.version += 1;
        self.log.reset();
        if !self.ranges.is_empty() {
            self.ranges.recheck(&self.doc);
        }
    }

    /// Finds slots with other nodes: for the host now, for script at the next
    /// checkpoint. `lean_dom` names a slot once until it is asked, so the host
    /// would miss the next change of the same one if script were asked first.
    pub fn note_slots(&mut self) {
        if !self.doc.has_shadow_roots() {
            return;
        }
        let mut seen: Option<HashSet<NodeId>> = None;
        for slot in self.doc.take_slot_changes() {
            self.record_shadow(ShadowChange::SlotChanged { slot });
            let signals = &mut self.slot_signals;
            let seen = seen.get_or_insert_with(|| signals.iter().copied().collect());
            if seen.insert(slot) {
                signals.push(slot);
            }
        }
    }

    /// Another task begins.
    #[inline]
    pub fn new_task(&mut self) {
        self.canvases.gl_task = self.canvases.gl_task.wrapping_add(1);
        self.created = 0;
        self.timeline = None;
    }

    /// The document for a host that answers a question about it.
    pub fn view(&mut self) -> crate::host::DomView<'_> {
        self.note_slots();
        self.log.show(self.version);
        crate::host::DomView {
            document: &self.doc,
            index: &self.index,
            sheets: &self.sheets,
            live: &self.live,
            version: self.version,
            measuring_observers: false,
            log: &self.log,
            time: self.timeline,
            apart: crate::node::Apart { inert: &self.inert, made: &self.made, loose: &self.loose },
        }
    }

    /// The URL relative references are resolved against.
    pub fn base_url(&mut self) -> Option<url::Url> {
        let version = self.index.tree_version;
        if let Some((at, url)) = &self.base {
            if *at == version {
                return Some(url.clone());
            }
        }
        let mut own = url::Url::parse(&self.url).ok()?;
        if own.scheme() == "about" {
            if let Some(base) = &self.inherited_base {
                own = url::Url::parse(base).ok()?;
            }
        }
        let doc = &self.doc;
        let base = doc
            .descendants(doc.root())
            .filter(|&n| doc.tag(n) == Some(lean_dom::atoms::BASE) && doc.is_html_element(n))
            .find_map(|n| doc.attr(n, lean_dom::atoms::HREF))
            .and_then(|href| own.join(href).ok())
            .filter(|u| !matches!(u.scheme(), "data" | "javascript"))
            .unwrap_or(own);
        self.base = Some((version, base.clone()));
        Some(base)
    }

    /// Resolves a reference as written in an attribute or passed by script.
    pub fn resolve(&mut self, href: &str) -> Option<url::Url> {
        match self.base_url() {
            Some(base) => crate::urls::join(&base, href),
            None => crate::urls::parse(href, None),
        }
    }

    /// The same for a link, a form and where script navigates: in a document of
    /// another encoding than UTF-8, the query is written in that one. `URL`,
    /// `fetch` and sockets use UTF-8 and `resolve`.
    pub fn resolve_link(&mut self, href: &str) -> Option<url::Url> {
        // Most pages, and every attribute read of theirs comes here.
        if self.encoding == "UTF-8" {
            return self.resolve(href);
        }
        match encoding_rs::Encoding::for_label(self.encoding.as_bytes()) {
            // ISO-2022-JP has no way to write some ASCII controls.
            Some(encoding)
                if encoding.output_encoding() != encoding_rs::UTF_8
                    && (!href.is_ascii() || encoding == encoding_rs::ISO_2022_JP) =>
            {
                crate::urls::join_in(self.base_url().as_ref(), href, encoding)
            }
            _ => self.resolve(href),
        }
    }
}

const PAGE: usize = 256;
type Page = [Option<Slot<v8::Object>>; PAGE];

/// Node -> wrapper object. Pages are allocated when first used, so a large
/// document of which script touches little costs little.
#[derive(Default)]
pub(crate) struct WrapperTable {
    pages: Vec<Option<Box<Page>>>,
    len: usize,
    /// Wrappers whose node is not in the document.
    pub detached: usize,
}

impl WrapperTable {
    #[inline]
    pub fn get(&self, node: NodeId) -> Option<&Slot<v8::Object>> {
        let i = node.index();
        self.pages.get(i / PAGE)?.as_ref()?[i % PAGE].as_ref()
    }

    pub fn insert(&mut self, node: NodeId, wrapper: Slot<v8::Object>) {
        let i = node.index();
        if self.pages.len() <= i / PAGE {
            self.pages.resize_with(i / PAGE + 1, || None);
        }
        let page = self.pages[i / PAGE].get_or_insert_with(|| Box::new([const { None }; PAGE]));
        self.len += page[i % PAGE].replace(wrapper).is_none() as usize;
    }

    pub fn take(&mut self, node: NodeId) -> Option<Slot<v8::Object>> {
        let i = node.index();
        let taken = self.pages.get_mut(i / PAGE)?.as_mut()?[i % PAGE].take();
        self.len = self.len.saturating_sub(taken.is_some() as usize);
        taken
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// Empties the table and returns what it held.
    pub fn drain(&mut self) -> Vec<Slot<v8::Object>> {
        let pages = std::mem::take(&mut self.pages);
        (self.len, self.detached) = (0, 0);
        pages
            .into_iter()
            .flatten()
            .flat_map(|p| p.into_iter().flatten())
            .collect()
    }

    /// Frees pages without wrappers.
    pub fn shrink(&mut self) {
        for page in &mut self.pages {
            if page.as_ref().is_some_and(|p| p.iter().all(Option::is_none)) {
                *page = None;
            }
        }
        while self.pages.last().is_some_and(Option::is_none) {
            self.pages.pop();
        }
        self.pages.shrink_to_fit();
    }

    /// Bytes on the Rust side.
    pub fn bytes(&self) -> usize {
        self.pages.capacity() * std::mem::size_of::<Option<Box<Page>>>()
            + self.pages.iter().flatten().count() * std::mem::size_of::<Page>()
    }
}

/// Parsed selectors by source text.
#[derive(Default)]
pub(crate) struct SelectorCache(crate::fastmap::FastMap<Box<str>, Rc<SelectorList>>);

impl SelectorCache {
    pub fn get(
        &mut self,
        src: &str,
        doc: &Document,
        custom: &FastSet<Atom>,
        live: &Rc<crate::events::Live>,
    ) -> Result<Rc<SelectorList>, String> {
        if let Some(hit) = self.0.get(src) {
            hit.look_up(doc);
            return Ok(hit.clone());
        }
        let list = Rc::new(crate::selector::parse(src, doc, custom, live)?);
        if self.0.len() >= 256 {
            self.0.clear();
        }
        if src.len() <= 1024 {
            self.0.insert(src.into(), list.clone());
        }
        Ok(list)
    }

    /// Forgets those that a new custom element makes a difference to.
    pub fn element_defined(&mut self) {
        self.0.retain(|src, _| !src.contains("defined"));
    }

    pub fn clear(&mut self) {
        self.0 = Default::default();
    }
}
