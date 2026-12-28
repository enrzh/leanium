//! `lean_js`: JavaScript for Leanium, on V8.
//!
//! A [`JsRuntime`] owns one V8 isolate and the context of one
//! [`lean_dom::Document`]. The embedder drives it: it evaluates scripts, runs
//! due tasks and drains the list of DOM changes after each of them.
//!
//! ```
//! use lean_js::{ConsoleHost, JsConfig, JsRuntime};
//! let doc = lean_dom::parse_html(b"<p id=x>Hi</p>", None);
//! let mut js = JsRuntime::new(JsConfig::default(), Box::new(ConsoleHost), doc, "about:blank").unwrap();
//! let v = js.eval("document.getElementById('x').textContent + '!'", "inline").unwrap();
//! assert_eq!(v.to_string(), "Hi!");
//! ```
//!
//! # Wrapper lifetime
//!
//! Every node that script has seen has exactly one wrapper object, found
//! through a table keyed by `NodeId`. Wrappers of nodes in the document are
//! kept alive, because script may have attached data to them (properties,
//! listeners, `WeakMap` entries) that must still be there when the node is
//! looked up again. Wrappers of detached trees are only kept while script can
//! reach some node of the tree: a collection pass turns their handles weak,
//! runs the V8 GC and then frees the trees that nothing refers to any more.
//! The pass runs when enough detached wrappers have piled up, and from
//! [`JsRuntime::collect_garbage`].
//!
//! # Frames
//!
//! An embedder that loads the documents of `<iframe>`s gives them to
//! [`JsRuntime::create_frame`]. They live in the same isolate, each with a
//! context, a [`JsHost`], tasks and timers of its own, and script reaches
//! those of its origin at once. [`JsRuntime::in_frame`] calls the methods of
//! the runtime for one of them. Windows of other origins are proxies that show
//! what the HTML standard lists and nothing else.
//!
//! # Input
//!
//! [`JsRuntime::pointer`] takes the steps of a pointer and fires what follows
//! from each, [`JsRuntime::focus`] moves the focus, and
//! [`JsRuntime::dispatch`] fires any other [`TrustedEvent`] with its fields.
//! What the browser does by itself afterwards, such as following a link, is up
//! to the embedder.
//!
//! # Databases
//!
//! IndexedDB keeps what script stores in a [`Databases`], which an embedder
//! makes from a [`DatabaseBackend`]: for each database an ordered map of bytes
//! that can read, go through a range and make a list of changes at once. The
//! rest, from versions to indexes, is done here.
//!
//! # Pictures, audio and video
//!
//! A host that fetches pictures for script takes them from
//! [`JsHost::load_image`] and answers with [`JsRuntime::image_done`]. One that
//! plays sound and films gives out players in [`JsHost::media_open`], does what
//! it is told ([`JsHost::media_play`] and the like) and reports with
//! [`JsRuntime::media_update`]; the states and events that the HTML standard
//! has for `<audio>` and `<video>` follow from that here.
//!
//! # Bootstrap
//!
//! What an embedder evaluates in every document before the scripts of the page
//! costs parsing and compiling each time. The files listed in `bootstrap.list`
//! of this crate become a part of the built-in JavaScript, and so of the
//! startup snapshot, instead: each holds a function, which
//! [`JsRuntime::bootstrap`] calls with what differs from page to page, such as
//! a secret. It runs in strict mode and in the scope of the built-in
//! JavaScript, so it should take what it needs from `globalThis`, before a page
//! can change it. There, `tellHost(name, ...values)` calls [`JsHost::told`]:
//! what the embedder has to know should go that way, not through `console`,
//! which belongs to the page.
#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

mod animations;
mod bindings;
mod canvas;
use lean_dom::canvas_color;
mod canvas_path;
mod calls;
mod capture;
mod codecache;
mod collect;
mod collections;
mod compiles;
mod crypto;
mod css_selectors;
mod databases;
mod desk;
mod editing;
mod error;
mod event_loop;
mod events;
mod fastmap;
mod ffi;
mod files;
mod frames;
mod highlights;
mod host;
mod html;
mod idb;
mod layout;
mod limits;
mod link_sheets;
mod audio;
mod locks;
mod script_fonts;
mod markup;
mod media;
mod memo;
mod messages;
mod modules;
mod mutation;
mod names;
mod node;
mod observer;
mod parsing;
mod desktop;
mod protocol;
mod platform;
mod policy;
mod quick;
mod own_files;
mod ranges;
mod relay;
mod remotes;
mod runtime;
mod scripts;
mod selector;
mod shadow;
mod snapshot;
mod sockets;
mod state;
mod states;
mod stores;
mod streams;
mod strings;
mod timing;
mod urls;
mod web;
mod webgl;
mod worker_canvas;
mod workers;
mod writing;

pub use animations::{
    AnimationClock, AnimationComposite, AnimationDirection, AnimationEvent, AnimationEventKind,
    AnimationFill, AnimationInfo, AnimationKeyframe, AnimationNumber, AnimationPlayState,
    AnimationRequest, AnimationSource, AnimationTiming, CssValue,
};
pub use canvas::{
    CanvasCommand, CanvasComposite, CanvasFont, CanvasGradient, CanvasGradientKind, CanvasId,
    CanvasLine, CanvasPaint, CanvasSource, CanvasTextMetrics,
};
pub use canvas_path::{CanvasPath, PathVerb};
pub use webgl::{GlAnswer, GlAttributes, GlData};
pub use worker_canvas::{CanvasHost, WorkerCanvases};
pub use timing::{PerformanceRecord, RequestTiming};
pub use codecache::{CodeCache, CodeCacheKey, CodeCacheStats};
pub use databases::{DatabaseBackend, DatabaseStore, Databases, Entry as DatabaseEntry, StoreChange, StoreError};
pub use desk::{
    DatabaseAnswer, DatabaseAsk, DatabaseDesk, DatabaseEnd, DatabaseEvent, DatabaseFail, DatabaseLine, MAX_DESCRIPTION,
    DatabaseSaid,
};
pub use error::{JsError, JsErrorKind};
pub use own_files::{FileAsk, FileDeed, FILES as OWN_FILES};
pub use event_loop::{Activity, IdleState, Pending};
pub use events::{
    EventData, EventOutcome, EventTarget, FormEntry, FormState, FormValue, KeyFields, Listening,
    Modifiers, MouseFields, PointerAction, PointerFields, PointerInput, PointerKind,
    PointerOutcome, TopLayerKind, Transfer, TransferAccess, TrustedEvent,
};
pub use frames::{FrameId, FrameInit, FrameOrigin, Sandbox};
pub use files::{ChosenFile, InputFile};
pub use highlights::Highlight;
pub use host::UserState;
pub use host::{
    ClipArea, ConsoleHost, FontOrder, FontText, FoundFont, SheetFont, ContentCheck, ContentKind, DialogKind, PolicyViolation, TrustedTypes, DomView, ElementLayout, FetchCache,
    HostArg, FetchCredentials, FetchMode, FetchOptions, FetchRedirect, FetchRequest, FetchResponse,
    FetchWorker, FieldEdit, JsHost, LinkSheet, LogLevel, NavigationKind, NavigationRequest, Permission, PermissionAsk, POINTER_HELD, ResponseInfo, ResponseKind,
    ScrollAlign, ScrollBehavior, ScrollBox, ScrollIntoView, WriteOutcome,
};
pub use limits::JsLimits;
pub use markup::estimate as estimate_markup;
pub use media::{
    BlobData, BlobMaker, BufferSettings, ImageRequest, ImageState, MediaAppended, MediaArtwork, MediaControl, MediaFailure, MediaId,
    MediaPlayback, MediaPreload, MediaReadiness, MediaRequest, MediaSessionInfo, MediaSupport,
    MediaUpdate, SourceAnswer, SourceOrder,
};
pub use audio::{AudioClip, AudioHost, AudioOutput, AudioTap};
pub use calls::{CallEar, CallHost, CallLimit, CallLine, CallWire, CallWord};
pub use capture::{RecordCommand, RecordEar, RecordEvent, Recorder, Recording, TrackFeed, TrackDevice, TrackEar, TrackHost, TrackNews, TrackWish};
pub use locks::{LockAnswer, LockBook, LockEar};
pub use messages::{BroadcastGroup, BroadcastLine, CastEar, Waker};
pub use modules::{ModuleRequest, ModuleScript, ModuleSource, ModuleType};
pub use mutation::{DomChange, MutationRecord, Mutations, ShadowChange};
pub use platform::{use_lean_malloc, JsMode};
pub use relay::{Given, ParcelRoom};
pub use remotes::WindowMessage;
pub use runtime::{InterruptHandle, JsConfig, JsMemory, JsRuntime, JsValue, MemoryPressure};
pub use scripts::{script_kind, ResourceKind, ResourceRequest, ScriptKind};
#[doc(hidden)]
pub use snapshot::{
    build as build_snapshot, staleness as snapshot_staleness, Staleness as SnapshotStaleness,
};
pub use sockets::{SocketClose, SocketEvent, SocketMessage, SocketOrder, SocketRequest};
pub use workers::service::{Parcel, ServiceNote, ServiceReport, ServiceStart, ServiceTransfer, ServiceWorker};
pub use workers::{WorkerHandle, WorkerRequest, WorkerScriptKind, WorkerSource};
