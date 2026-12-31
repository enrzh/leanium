//! What the runtime needs from its embedder.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use lean_dom::{Document, NodeId};

use crate::animations::{
    AnimationClock, AnimationComposite, AnimationInfo, AnimationKeyframe, AnimationNumber,
    AnimationRequest, AnimationTiming, CssValue,
};
use crate::files::{ChosenFile, InputFile};
use crate::canvas::{CanvasCommand, CanvasFont, CanvasId, CanvasTextMetrics};
use crate::worker_canvas::WorkerCanvases;
use crate::webgl::{GlAnswer, GlAttributes, GlData};
use crate::codecache::{CodeCache, CodeCacheKey};
use crate::databases::Databases;
use crate::error::JsError;
use crate::events::{Live, TopLayerKind};
use crate::frames::{FrameId, FrameInit};
use crate::media::{BlobData, ImageRequest, ImageState, MediaId, MediaRequest, MediaSessionInfo, MediaSupport, SourceAnswer, SourceOrder};
use crate::messages::{BroadcastGroup, Waker};
use crate::mutation::{ChangeLog, DomChange, ShadowChange};
use crate::node::TreeIndex;
use crate::remotes::WindowMessage;
use crate::runtime::JsValue;
use crate::shadow::AdoptedSheets;
use crate::sockets::{SocketMessage, SocketRequest};
use crate::workers::WorkerRequest;

/// Severity of a console message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    /// `console.debug`
    Debug,
    /// `console.log`
    Log,
    /// `console.info`
    Info,
    /// `console.warn`
    Warn,
    /// `console.error`
    Error,
}

/// A request made with `fetch()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchRequest {
    /// Identifies the request in [`JsRuntime::complete_fetch`](crate::JsRuntime::complete_fetch).
    pub id: u32,
    /// The absolute URL.
    pub url: String,
    /// The method, uppercase.
    pub method: String,
    /// Request headers in order.
    pub headers: Vec<(String, String)>,
    /// The body, if there is one.
    pub body: Option<String>,
    /// The worker that asks, or `None` if it is the page itself.
    pub worker: Option<FetchWorker>,
}

/// On whose behalf a [`FetchRequest`] is made that comes from a worker. The
/// content policy that came with the worker's script applies to it, not that of
/// the page (`blob:` and `data:` workers have the page's).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchWorker {
    /// The worker, as in [`WorkerHandle::id`](crate::WorkerHandle::id).
    pub id: u32,
    /// The URL of its script after redirects.
    pub url: String,
    /// Its origin, serialized: that of the page for a worker from the network
    /// or from a `blob:` URL, `null` for one from a `data:` URL.
    pub origin: String,
}

impl FetchWorker {
    /// Whether its origin is the same as no other, not even that of the page.
    pub fn is_opaque(&self) -> bool {
        self.origin == "null"
    }
}

/// The answer to a [`FetchRequest`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FetchResponse {
    /// HTTP status code.
    pub status: u16,
    /// The final URL.
    pub url: String,
    /// Response headers in order.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
}

/// The `mode` of a request made by script.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FetchMode {
    /// Other origins have to allow it.
    #[default]
    Cors,
    /// Any origin; script learns nothing about the answer of another one.
    NoCors,
    /// Only the page's own origin.
    SameOrigin,
}

/// The `credentials` of a request made by script.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FetchCredentials {
    /// Cookies go to the page's own origin only.
    #[default]
    SameOrigin,
    /// Never any cookies.
    Omit,
    /// Cookies go to all origins.
    Include,
}

/// The `redirect` mode of a request made by script.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FetchRedirect {
    /// Redirects are followed.
    #[default]
    Follow,
    /// A redirect is an error.
    Error,
    /// A redirect is the answer, as [`ResponseKind::OpaqueRedirect`].
    Manual,
}

/// The `cache` mode of a request made by script.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FetchCache {
    /// The usual rules of HTTP.
    #[default]
    Default,
    /// Neither read nor written.
    NoStore,
    /// Not read, but written.
    Reload,
    /// Stored answers are checked with the server first.
    NoCache,
    /// Stored answers are used even if stale.
    ForceCache,
    /// Only a stored answer will do.
    OnlyIfCached,
}

/// What a page asked for beyond the fields of [`FetchRequest`]. The host has to
/// enforce all of it: the runtime knows neither CORS nor cookies.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FetchOptions {
    /// Whether other origins may be asked.
    pub mode: FetchMode,
    /// When cookies are sent and stored.
    pub credentials: FetchCredentials,
    /// What happens on a redirect.
    pub redirect: FetchRedirect,
    /// How the HTTP cache is used.
    pub cache: FetchCache,
    /// Subresource integrity metadata the body has to match, or empty.
    pub integrity: String,
    /// An absolute URL, the empty string for no referrer, `None` for the page.
    pub referrer: Option<String>,
    /// A referrer policy, or empty for that of the page.
    pub referrer_policy: String,
    /// Whether the request may outlive the page.
    pub keepalive: bool,
    /// Service worker fetch event from which this Request was copied, or zero.
    pub fetch_event: u32,
    /// The body, if it is not UTF-8. [`FetchRequest::body`] is then only an
    /// approximation of it.
    pub body: Option<Vec<u8>>,
}

/// The `type` of a response, as `Response.type` shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseKind {
    /// From the page's own origin.
    Basic,
    /// From another origin that allowed reading it.
    Cors,
    /// From another origin that did not. Script sees nothing of it.
    Opaque,
    /// A redirect that was not followed. Script sees nothing of it.
    OpaqueRedirect,
}

/// What a host knows about a finished request beyond [`FetchResponse`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResponseInfo {
    /// How much script may see.
    pub kind: ResponseKind,
    /// Whether there was a redirect on the way.
    pub redirected: bool,
}

/// Something a content security policy has a say in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentKind {
    /// Source text for `eval`, `new Function` or a string timer.
    Eval,
    /// Compiling WebAssembly.
    Wasm,
    /// An inline `<script>` that script inserted.
    Script,
    /// An inline module that script inserted.
    InlineModule,
    /// A `<script src>` that `document.write` made. Those inserted in other
    /// ways become [`ResourceRequest`](crate::ResourceRequest)s without a
    /// question; the embedder checks them when it loads them.
    ScriptUrl,
    /// A module, before it is asked for with
    /// [`JsRuntime::take_module_requests`](crate::JsRuntime::take_module_requests).
    ModuleUrl,
    /// The same for a module of the type `json`. It is data: `connect-src`
    /// decides.
    JsonUrl,
    /// The same for one of the type `css`: `style-src` decides.
    StyleUrl,
    /// The text of an event handler attribute, such as `onclick`.
    Handler,
    /// A `javascript:` URL. The text is the whole URL.
    JavascriptUrl,
    /// The text of a `<style>` element.
    Style,
    /// The text of a `style` attribute.
    StyleAttribute,
    /// The `href` of a `<base>` element.
    BaseUrl,
}

/// The question [`JsHost::allows`] answers.
#[derive(Clone, Copy, Debug)]
pub struct ContentCheck<'a> {
    /// What it is about.
    pub kind: ContentKind,
    /// The source text, or the absolute URL for the kinds that have one.
    pub text: &'a str,
    /// The nonce of the element, or empty.
    pub nonce: &'a str,
    /// The `integrity` attribute of the element, or empty.
    pub integrity: &'a str,
    /// Whether the parser made the element, which `'strict-dynamic'` does not
    /// trust. `document.write` counts as the parser.
    pub parser_inserted: bool,
}

/// What `require-trusted-types-for 'script'` in the policies of a document
/// comes to, see [`JsHost::trusted_types`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TrustedTypes {
    /// No policy has it.
    #[default]
    Free,
    /// Only policies that report have it.
    Reported,
    /// Text that would become script is refused.
    Required,
}

/// What `securitypolicyviolation` tells, see
/// [`JsRuntime::policy_violated`](crate::JsRuntime::policy_violated).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PolicyViolation {
    /// Whether the policy is enforced and not only reported.
    pub enforced: bool,
    /// The URL of the document, without its fragment.
    pub document: String,
    /// The referrer of the document.
    pub referrer: String,
    /// What was refused: a URL, as far as script may know it, or a word such as
    /// `inline`, `eval`, `trusted-types-sink`.
    pub blocked: String,
    /// The directive that refused it, such as `script-src-elem`.
    pub directive: String,
    /// The policy as it was given.
    pub policy: String,
    /// The script that did it, or empty.
    pub source: String,
    /// The start of the text, if the policy asks for samples, else empty.
    pub sample: String,
    /// The status of the document.
    pub status: u16,
    /// Where in `source`, from 1, or 0.
    pub line: u32,
    /// Where in the line, from 1, or 0.
    pub column: u32,
}

/// How a navigation shows in the session history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavigationKind {
    /// A new entry.
    Push,
    /// It takes the place of the current one.
    Replace,
    /// The current document is loaded again.
    Reload,
}

/// A navigation that script asks for, see [`JsHost::navigate`].
#[derive(Clone, Copy, Debug)]
pub struct NavigationRequest<'a> {
    /// The absolute URL.
    pub url: &'a str,
    /// What happens to the history.
    pub kind: NavigationKind,
    /// The frame whose script it is, which may be another one than that which
    /// navigates.
    pub initiator: FrameId,
    /// Its URL, for the referrer and the origin of the request.
    pub initiator_url: &'a str,
    /// Whether it is only allowed right after an action of the user in that
    /// frame (`allow-top-navigation-by-user-activation`).
    pub needs_activation: bool,
    /// What a `blob:` URL stands for at this moment for the initiator; script
    /// may take it back at once. `None` for other URLs, for one that the
    /// initiator does not know, and if a document is loaded again.
    pub blob: Option<&'a BlobData>,
}

/// The document as a host sees it when script asks about style or layout.
pub struct DomView<'a> {
    /// The document.
    pub document: &'a Document,
    /// Grows with every change script makes. Answers computed for a version
    /// stay valid until it changes.
    pub version: u64,
    /// Reading boxes for observers. False inside their script callbacks.
    pub measuring_observers: bool,
    pub(crate) log: &'a ChangeLog,
    pub(crate) index: &'a TreeIndex,
    pub(crate) sheets: &'a AdoptedSheets,
    pub(crate) live: &'a Live,
    pub(crate) time: Option<f64>,
    pub(crate) apart: crate::node::Apart<'a>,
}

impl DomView<'_> {
    /// Whether a node belongs to a document without a window: one of
    /// `DOMParser`, `createHTMLDocument()` or `responseXML`, or what a
    /// `<template>` holds. Nothing in it loads, and no handler of its markup
    /// runs. O(depth).
    pub fn is_windowless(&self, node: NodeId) -> bool {
        self.apart.has(self.document, node)
    }

    /// The elements in the top layer, the last one above all others, see
    /// [`JsRuntime::top_layer`](crate::JsRuntime::top_layer).
    pub fn top_layer(&self) -> Vec<(NodeId, TopLayerKind)> {
        self.live.top()
    }

    /// The element with the focus.
    pub fn focused(&self) -> Option<NodeId> {
        self.live.focused()
    }

    /// Whether an element matches `:defined`: all do but those with the name of
    /// a custom element that has no definition yet. See
    /// [`ShadowChange::Defined`] and [`definitions`](DomView::definitions).
    pub fn is_defined(&self, element: NodeId) -> bool {
        crate::selector::is_defined(self.document, element, &self.index.custom)
    }

    /// The `adoptedStyleSheets` of a shadow root in order: a number that names
    /// the sheet, which many roots may share, and its text. Those of the
    /// document are `<style>` elements in it. Empty unless the host
    /// [styles shadow trees](JsHost::styles_shadow_trees).
    pub fn adopted_sheets(&self, root: NodeId) -> impl Iterator<Item = (u32, &str)> {
        self.sheets.of(root)
    }

    /// Grows whenever some [`adopted_sheets`](DomView::adopted_sheets) change.
    pub fn adopted_version(&self) -> u64 {
        self.sheets.version
    }

    /// How many custom elements are defined. It only grows, and
    /// [`is_defined`](DomView::is_defined) has changed for some elements if it
    /// has.
    pub fn definitions(&self) -> usize {
        self.index.custom.len()
    }

    /// What script changed after `version`, that of an earlier view, oldest
    /// first. `None` means that it is not known, because it was too much or
    /// too long ago: treat the whole document as new.
    ///
    /// With this, an answer that needs layout can update the last one instead
    /// of starting over. The records describe each change at its time, the
    /// document is the result of all of them: a node that is named may since
    /// have moved, or been freed. Changes inside detached trees are listed as
    /// well. The first view has no past, so remember its version.
    ///
    /// Recording starts with the first view, so pages that never measure do not
    /// pay for it, and is bounded to 16,384 changes and 1 MB of old values.
    pub fn changes_since(&self, version: u64) -> Option<impl ExactSizeIterator<Item = &DomChange>> {
        self.log.since(version)
    }

    /// The nodes that were freed after `version`, that of an earlier view: their
    /// ids may name others now. Known in most cases in which
    /// [`changes_since`](DomView::changes_since) is not, as there is room for
    /// 100,000 of them. `None` if it is not known: at the first call, which
    /// turns this on, after even more, and for another document.
    ///
    /// For one reader, as what was freed before `version` is forgotten then.
    pub fn freed_since(&self, version: u64) -> Option<impl ExactSizeIterator<Item = NodeId> + '_> {
        self.log.freed_since(version).map(|all| all.iter().copied())
    }

    /// The other half of [`changes_since`](DomView::changes_since), for hosts
    /// that render shadow trees: shadow roots, slots, definitions and adopted
    /// sheets, under the same conditions and in an order of their own. Changes
    /// of `part`, `exportparts`, `slot` and `name` are attributes, and listed
    /// there.
    pub fn shadow_changes_since(
        &self,
        version: u64,
    ) -> Option<impl ExactSizeIterator<Item = &ShadowChange>> {
        self.log.shadow_since(version)
    }
}

/// What a host made of the markup of a `document.write` while it parses, see
/// [`JsHost::document_write`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteOutcome {
    /// The host does not feed a parser. The runtime inserts the markup itself,
    /// behind the running script.
    Unhandled,
    /// The markup is in the parser, which has parsed as much of it as it can
    /// for now.
    Parsed,
    /// The parser has completed this inline classic script, which has to run
    /// before it goes on. The runtime runs it, if the content policy agrees,
    /// and calls [`document_write`](JsHost::document_write) again with empty
    /// markup.
    Script(NodeId),
}

/// The boxes of an element, in CSS px; see [`JsHost::element_layout`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ElementLayout {
    /// What `getBoundingClientRect` says: x, y, width and height of the border
    /// box, transforms included, from the corner of the viewport.
    pub bounds: [f64; 4],
    /// Inline and block size of the border box, without transforms.
    pub border_size: [f64; 2],
    /// The content box, without transforms: left and top padding, then width
    /// and height.
    pub content: [f64; 4],
    /// Whether lines run from top to bottom, so that the height is the inline
    /// size.
    pub vertical: bool,
}

/// See [`JsHost::clip_area`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ClipArea {
    /// x, y, width and height of what is shown, usually the padding box less
    /// scroll bars, in the coordinates of [`ElementLayout::bounds`].
    pub area: [f64; 4],
    /// Whether the content can be scrolled.
    pub scrolls: bool,
}

/// See [`JsHost::scroll_box`]. All in CSS px.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScrollBox {
    /// `scrollLeft` and `scrollTop`
    pub offset: [f64; 2],
    /// `scrollWidth` and `scrollHeight`
    pub content: [f64; 2],
    /// `clientLeft`, `clientTop`, `clientWidth` and `clientHeight`
    pub client: [f64; 4],
}

/// The `behavior` of scrolling by script.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScrollBehavior {
    /// As the CSS property `scroll-behavior` says.
    #[default]
    Auto,
    /// At once.
    Instant,
    /// With an animation.
    Smooth,
}

/// Where in what scrolls it an element ends up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScrollAlign {
    /// At the start.
    #[default]
    Start,
    /// In the middle.
    Center,
    /// At the end.
    End,
    /// Wherever is closest: nowhere else, if it is seen already.
    Nearest,
}

/// The options of `scrollIntoView`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrollIntoView {
    /// Along the block axis, usually vertical.
    pub block: ScrollAlign,
    /// Along the inline axis.
    pub inline: ScrollAlign,
    /// How to get there.
    pub behavior: ScrollBehavior,
}

/// See [`JsHost::user_state`]. An element is in a state if the pointer or what
/// is active is in it, too.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct UserState {
    pub hover: bool,
    pub active: bool,
    pub focus_visible: bool,
    pub user_valid: bool,
    pub user_invalid: bool,
    /// The fragment of the URL leads to it.
    pub target: bool,
    pub fullscreen: bool,
}

/// Which of the simple dialogs script asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogKind {
    /// `alert`
    Alert,
    /// `confirm`
    Confirm,
    /// `prompt`
    Prompt,
}

/// Services the embedder provides to scripts.
///
/// Methods are called while the runtime is on the stack; they must return
/// quickly, except [`dialog`](JsHost::dialog) and [`fetch_sync`](JsHost::fetch_sync), and cannot call back into it.
pub trait JsHost {
    /// Starts a request. Return `Ok(())` and later call
    /// [`JsRuntime::complete_fetch`](crate::JsRuntime::complete_fetch), or
    /// return an error to reject the promise. The default refuses everything.
    fn fetch(&mut self, request: FetchRequest) -> Result<(), String> {
        let _ = request;
        Err("networking is not available in this embedder".to_owned())
    }

    /// Starts a request with all that script asked for. This is what the
    /// runtime calls; a host that overrides it need not implement
    /// [`fetch`](JsHost::fetch). The default ignores the options.
    fn fetch_with(&mut self, request: FetchRequest, options: FetchOptions) -> Result<(), String> {
        let _ = options;
        self.fetch(request)
    }

    /// Synchronous XHR. Return only a filtered response, within the given time.
    /// Errors are DOM exception names.
    fn fetch_sync(&mut self, request: FetchRequest, options: FetchOptions, timeout: std::time::Duration) -> Result<FetchResponse, &'static str> {
        let _ = (request, options, timeout);
        Err("NetworkError")
    }

    /// Script does not want the answer to a request any more, or not the rest
    /// of it: the host may drop the connection. What it still says about the
    /// request is ignored. Not called for the requests of a page that is
    /// replaced or dropped.
    fn abort_fetch(&mut self, id: u32) {
        let _ = id;
    }

    /// How a request ended, asked during
    /// [`JsRuntime::complete_fetch`](crate::JsRuntime::complete_fetch) and
    /// [`JsRuntime::begin_response`](crate::JsRuntime::begin_response).
    /// Without an answer, the runtime goes by the origins of the URLs.
    fn response_info(&mut self, id: u32) -> Option<ResponseInfo> {
        let _ = id;
        None
    }

    /// Whether the host goes by [`FetchRequest::worker`]: that it sends the
    /// requests of a worker with an opaque origin as `Origin: null` and lets no
    /// answer pass that is not for that origin.
    ///
    /// Without this, the runtime makes up for it. Such a worker then has only
    /// plain `GET` and `HEAD` requests without cookies, and gets an answer from
    /// the page's origin only if `Access-Control-Allow-Origin` has it for all.
    fn knows_worker_origins(&mut self) -> bool {
        false
    }

    /// `new WebSocket()`: starts to connect. Later calls
    /// [`JsRuntime::socket_opened`](crate::JsRuntime::socket_opened), or
    /// [`socket_failed`](crate::JsRuntime::socket_failed); an error here does
    /// the same as the latter. It is up to the host to apply the content
    /// policy (`connect-src`), to refuse `ws:` for secure pages and to keep
    /// pages away from private networks, also after a look at the address. The
    /// runtime has checked the URL and the names of the protocols.
    ///
    /// The default refuses everything.
    fn open_socket(&mut self, request: SocketRequest) -> Result<(), String> {
        let _ = request;
        Err("WebSockets are not available in this embedder".to_owned())
    }

    /// Sends a message on an open WebSocket. The host answers with
    /// [`JsRuntime::socket_sent`](crate::JsRuntime::socket_sent) once it is on
    /// its way; until then it counts for `bufferedAmount` and the
    /// [limit](crate::JsLimits::socket_queue).
    fn send_socket(&mut self, id: u32, message: SocketMessage) {
        let _ = (id, message);
    }

    /// Script closes an open WebSocket: the host sends what is still to be
    /// sent, then a close frame, with the code and the reason if there is a
    /// code. Messages may go on to come until
    /// [`JsRuntime::socket_closed`](crate::JsRuntime::socket_closed). A host
    /// should not wait for the server for ever.
    fn close_socket(&mut self, id: u32, code: Option<u16>, reason: &str) {
        let _ = (id, code, reason);
    }

    /// Nobody needs a WebSocket any more: script has closed it before it was
    /// open, a limit was exceeded, or the page or worker is gone. The host ends
    /// the connection at once and forgets the id. Also called while the
    /// runtime is dropped.
    fn drop_socket(&mut self, id: u32) {
        let _ = id;
    }

    /// Whether the document has a content security policy. Asked at the start
    /// of a document and after [`meta_changed`](JsHost::meta_changed); while
    /// there is none, the runtime never calls [`allows`](JsHost::allows), and
    /// nonces stay readable.
    fn has_content_policy(&mut self) -> bool {
        false
    }

    /// Script has put a `<meta>` into the document, or changed one there, that
    /// may set a content security policy or a referrer policy. What it says
    /// counts from now on, also for the rest of the running script.
    fn meta_changed(&mut self, document: &Document) {
        let _ = document;
    }

    /// Whether the policy allows some content. The host reports violations.
    fn allows(&mut self, check: &ContentCheck) -> bool {
        let _ = check;
        true
    }

    /// Whether text has to be a trusted type to become script. Asked with
    /// [`has_content_policy`](JsHost::has_content_policy), if there is one, and
    /// after [`meta_changed`](JsHost::meta_changed).
    ///
    /// This and the five below have no default: a host that wraps another and
    /// forgets them would free the page.
    fn trusted_types(&mut self) -> TrustedTypes;

    /// Whether the `trusted-types` directives allow a policy with this name;
    /// `again` if there is one with it. The host reports violations. Only
    /// asked with a content policy.
    fn allows_trusted_policy(&mut self, name: &str, again: bool) -> bool;

    /// Text that is not a trusted type was given to a `sink`, such as
    /// `Element innerHTML`, and no default policy has taken it. The host
    /// reports it for each policy with `require-trusted-types-for`; whether it
    /// is refused has been decided by [`trusted_types`](JsHost::trusted_types).
    /// A sample is the sink, `|`, and the first 40 characters of the text.
    fn trusted_types_violated(&mut self, sink: &str, text: &str);

    /// Like [`trusted_types`](JsHost::trusted_types), for the script a worker
    /// starts with; `url` is that after redirects. With `None`, one made from a
    /// blob or a `data:` URL goes by the page, and others are free. The answer
    /// may be `Reported` for what the policy of the page or the worker reports.
    fn worker_trusted_types(&mut self, worker: u32, url: &str) -> Option<TrustedTypes>;

    /// Like [`trusted_types_violated`](JsHost::trusted_types_violated), in a
    /// worker, whose policy counts. `text` is the start of it.
    fn worker_types_violated(&mut self, worker: u32, sink: &str, text: &str);

    /// Like [`allows_trusted_policy`](JsHost::allows_trusted_policy), in a
    /// worker, whose policy counts. The worker waits for the answer.
    fn worker_allows_policy(&mut self, worker: u32, name: &str, again: bool) -> bool;

    /// Tells the nonce of an element that is about to be named in a
    /// [`ResourceRequest`](crate::ResourceRequest). With a content policy, the
    /// document no longer has it: nonces are hidden from style sheets. An
    /// empty one replaces what was told about an earlier node with this id.
    fn element_nonce(&mut self, node: NodeId, nonce: &str) {
        let _ = (node, nonce);
    }

    /// The cookies script may see at `url`, as `document.cookie` shows them.
    /// `None` means that the host has no cookies; the runtime then keeps those
    /// of script to itself.
    fn document_cookie(&mut self, url: &str) -> Option<String> {
        let _ = url;
        None
    }

    /// Takes a cookie that script set at `url`. Only called if
    /// [`document_cookie`](JsHost::document_cookie) knows cookies.
    fn set_document_cookie(&mut self, url: &str, cookie: &str) {
        let _ = (url, cookie);
    }

    /// Whether errors in the script at `url` have to be hidden from the page,
    /// because it came from another origin without CORS.
    fn mutes_errors(&mut self, url: &str) -> bool {
        let _ = url;
        false
    }

    /// Whether the host renders shadow trees, with their own style sheets.
    ///
    /// While it does not, it is not asked with a
    /// [`ResourceRequest`](crate::ResourceRequest) for style sheets of `<link>`
    /// elements in them, and script hears that these are loaded;
    /// [`DomView::adopted_sheets`] knows nothing; and
    /// [`JsRuntime::hide_unslotted`](crate::JsRuntime::hide_unslotted) makes
    /// do with the children of the hosts.
    fn styles_shadow_trees(&mut self) -> bool {
        false
    }

    /// Tells the integrity metadata the import map has for a module.
    fn module_integrity(&mut self, url: &str, integrity: &str) {
        let _ = (url, integrity);
    }

    /// A worker needs a script: the one it consists of, one it imports, or a
    /// module. Return `Ok(())` if the request is allowed (`worker-src` of the
    /// content policy, `script-src` for what it imports, and `connect-src` for
    /// [`JsonImport`](crate::WorkerScriptKind::JsonImport)) and has been
    /// started, and answer it later with
    /// [`JsRuntime::complete_worker_script`](crate::JsRuntime::complete_worker_script),
    /// or return why not.
    ///
    /// The default refuses, and so there are no workers: `new Worker()` makes
    /// an object that fires `error`, for which pages have a way out.
    fn worker_script(&mut self, request: &WorkerRequest) -> Result<(), String> {
        let _ = request;
        Err("workers are not supported".to_owned())
    }

    /// Returns a callback for mail arriving while the page is idle, including
    /// network changes and V8 tasks. It can run on other threads and should
    /// only ask the host to call [`JsRuntime::run_until_idle`](crate::JsRuntime::run_until_idle) soon.
    /// The page asks at runtime creation and again when it adds message sources.
    fn waker(&mut self) -> Option<Waker> {
        None
    }

    /// The pages that hear each other on `BroadcastChannel`s, best one group
    /// for all pages of a profile; the runtime separates origins. Without one,
    /// a page only talks to its workers.
    fn broadcast_group(&mut self) -> Option<BroadcastGroup> {
        None
    }

    /// Whether the host keeps code caches at all. Without, nothing is hashed
    /// and [`code_cache`](JsHost::code_cache) is not called.
    fn keeps_code_cache(&mut self) -> bool {
        false
    }

    /// Asks for the code cache of a script that is about to be compiled. The
    /// host answers from memory or a quick read from disk: the page waits. It
    /// is not asked for scripts under 2 KB. Return [`CodeCache::Wanted`] to
    /// have one made, best when a script is seen for the second time, as most
    /// are never seen again.
    fn code_cache(&mut self, key: &CodeCacheKey) -> CodeCache {
        let _ = key;
        CodeCache::Skip
    }

    /// Takes a code cache to be kept under `key`, in place of an earlier one,
    /// which was no good. Called from
    /// [`JsRuntime::store_code_caches`](crate::JsRuntime::store_code_caches),
    /// and with those of workers, which make them when they have come to rest,
    /// from [`JsRuntime::run_until_idle`](crate::JsRuntime::run_until_idle).
    /// A cache is usually about as large as the source it is for.
    fn store_code_cache(&mut self, key: &CodeCacheKey, bytes: Vec<u8>) {
        let _ = (key, bytes);
    }

    /// A function of `bootstrap.list` has called `tellHost(name, ...values)`:
    /// a way from the embedder's own script to the embedder that no script of a
    /// page can see, call or change, unlike `console`. `tellHost` is a variable
    /// in the scope of these functions. It returns what this method returns.
    ///
    /// Nodes keep their identity; `view` is the document they are in, which is
    /// another one of the origin if script has borrowed a function, and then
    /// the host of that document is told. What is neither a node nor a
    /// primitive value comes as `Null`. Script waits, so nothing that runs
    /// script may be called from here.
    ///
    /// See [the crate's documentation](crate#bootstrap).
    fn told(&mut self, view: &DomView, name: &str, values: &[HostArg]) -> JsValue {
        let _ = (view, name, values);
        JsValue::Undefined
    }

    /// Whether script of the document finds `navigator.serviceWorker`. Asked
    /// when the document starts. A host that says so has to answer
    /// [`service`](JsHost::service); the default does not.
    fn offers_services(&mut self) -> bool {
        false
    }

    /// Script wants something that has to do with service workers, see
    /// [`ServiceNote`](crate::ServiceNote). Script gets the text, or the reason
    /// as an exception. Other answers come with
    /// [`JsRuntime::service_note`](crate::JsRuntime::service_note).
    ///
    /// # Errors
    ///
    /// If that is not possible.
    fn service(&mut self, note: crate::ServiceNote) -> Result<String, String> {
        let _ = note;
        Err("there are no service workers here".to_owned())
    }

    /// Like [`JsHost::service`] for a message moving buffers or ports.
    /// Call [`crate::ServiceTransfer::accept`] only once the message has a destination.
    ///
    /// # Errors
    ///
    /// Reject before accepting if the destination cannot take the message.
    fn service_transfer(
        &mut self,
        _: crate::ServiceNote,
        _: crate::ServiceTransfer<'_>,
    ) -> Result<String, String> {
        Err("the host cannot transfer service messages".into())
    }

    /// The files in an `<input type=file>` that the user has chosen there.
    /// Empty if there are none, also after the user has taken them back or has
    /// reset the form. `None` if the host does not know better than script:
    /// what [`files_set`](JsHost::files_set) said last still holds, or there
    /// never was anything. The same files must have the same numbers each time.
    /// Script gets no path, only what is in here. The host fires `input` and
    /// `change` itself. The default knows no files.
    fn chosen_files(&mut self, view: &DomView, input: NodeId) -> Option<Vec<ChosenFile>> {
        let _ = (view, input);
        None
    }

    /// Fills `into` with the bytes of a chosen file from `start` on. Returns
    /// whether that worked; it must not if the file is gone or no longer the one
    /// that was chosen. Script may read a file as long as the document is there,
    /// also when no control has it any more. Script waits for this.
    fn read_file(&mut self, id: u64, start: u64, into: &mut [u8]) -> bool {
        let _ = (id, start, into);
        false
    }

    /// Script has put these files into an `<input type=file>` in the place of
    /// what was there: none after `input.value = ''` and `form.reset()`, others
    /// after `input.files = list`. The form sends them and nothing else. From
    /// now on [`chosen_files`](JsHost::chosen_files) is `None` for the control,
    /// until the user chooses again or resets the form.
    fn files_set(&mut self, view: &DomView, input: NodeId, files: Vec<InputFile>) {
        let _ = (view, input, files);
    }

    /// Files in the edited entry list of the current form submission.
    fn post_files(&mut self, _files: Vec<InputFile>) -> bool {
        false
    }

    /// Receives `console` output.
    fn log(&mut self, level: LogLevel, message: &str);

    /// Receives exceptions nobody caught in timers, listeners and promises.
    /// The default logs them.
    fn uncaught(&mut self, error: &JsError) {
        self.log(LogLevel::Error, &error.to_string());
    }

    /// The border box of an element in viewport coordinates, as `[x, y, width,
    /// height]` in CSS px. The host may compute styles and layout now (the
    /// view has all it needs) or return `None`, which script sees as an empty
    /// box. The default knows no layout.
    fn layout_rect(&mut self, view: &DomView, node: NodeId) -> Option<[f64; 4]> {
        let _ = (view, node);
        None
    }

    /// Like [`layout_rect`](JsHost::layout_rect), but where layout has put the
    /// element: `offsetLeft` and its like know nothing of transforms.
    fn flat_rect(&mut self, view: &DomView, node: NodeId) -> Option<[f64; 4]> {
        self.layout_rect(view, node)
    }

    /// Whether what the node is in is left out as it is far away
    /// (`content-visibility: auto`), for `checkVisibility`. Asking does not lay
    /// it out. The default leaves nothing out.
    fn is_skipped(&mut self, view: &DomView, node: NodeId) -> bool {
        let _ = (view, node);
        false
    }

    /// The boxes of the text and the elements in a range, for
    /// `Range.getClientRects`, in viewport coordinates as `[x, y, width,
    /// height]`: one for each line box that a text in it takes part in, cut to
    /// the characters in the range, and those of the elements that are in it as
    /// a whole. A collapsed range in a text has one box of width 0, that of the
    /// caret. `None`, the default, makes script get the box of the element
    /// around the range instead.
    fn range_rects(
        &mut self,
        view: &DomView,
        range: &lean_dom::StaticRange,
    ) -> Option<Vec<[f64; 4]>> {
        let _ = (view, range);
        None
    }

    /// Whether the host calls
    /// [`JsRuntime::deliver_layout`](crate::JsRuntime::deliver_layout) with
    /// each frame, and answers the questions about boxes below. While it does
    /// not, `IntersectionObserver` and `ResizeObserver` report each target
    /// once, as fully visible.
    fn observes_layout(&mut self) -> bool {
        false
    }

    /// The boxes of an element, with styles and layout as of `view`. `None` if
    /// it has none, as with `display: none`.
    fn element_layout(&mut self, view: &DomView, node: NodeId) -> Option<ElementLayout> {
        let _ = (view, node);
        None
    }

    /// Script has changed what `CSS.highlights` marks, or a range that may be marked. `any`:
    /// something is. See [`JsRuntime::highlights`](crate::JsRuntime::highlights).
    fn highlights(&mut self, any: bool) {
        let _ = any;
    }

    /// How much larger an element is because of the `zoom` of it and of what is
    /// around it: `offsetWidth` and the like are told without that.
    fn zoom(&mut self, view: &DomView, node: NodeId) -> f64 {
        let _ = (view, node);
        1.0
    }

    /// The next element that clips `node` because of its `overflow`,
    /// `clip-path` or paint containment, along the chain of containing blocks:
    /// a `position: fixed` element has none, and an absolutely positioned one
    /// leaves out those between it and what it is positioned in. Not the
    /// viewport, nor the element whose `overflow` the viewport has taken.
    fn clipping_ancestor(&mut self, view: &DomView, node: NodeId) -> Option<NodeId> {
        let _ = (view, node);
        None
    }

    /// The elements at a place in the viewport, the one on top first, for
    /// `document.elementsFromPoint`. `None` makes script guess from
    /// [`layout_rect`](JsHost::layout_rect): what comes later in the document
    /// counts as being on top.
    fn elements_at(&mut self, view: &DomView, x: f64, y: f64) -> Option<Vec<NodeId>> {
        let _ = (view, x, y);
        None
    }

    /// Only the first of [`elements_at`](JsHost::elements_at) counts, for
    /// `document.elementFromPoint`; what is below it need not be looked for.
    fn element_at(&mut self, view: &DomView, x: f64, y: f64) -> Option<Vec<NodeId>> {
        self.elements_at(view, x, y)
    }

    /// How an element clips its content; `None` if it does not.
    fn clip_area(&mut self, view: &DomView, node: NodeId) -> Option<ClipArea> {
        let _ = (view, node);
        None
    }

    /// The scroll position and sizes of an element, or of the viewport, for
    /// `None`. For an element that does not scroll, the offset is 0. `None`
    /// makes script guess from [`layout_rect`](JsHost::layout_rect).
    fn scroll_box(&mut self, view: &DomView, node: Option<NodeId>) -> Option<ScrollBox> {
        let _ = (view, node);
        None
    }

    /// The same if nobody asks for `content`, which may be anything then: to
    /// measure that takes a look at everything in the element.
    fn scroll_frame(&mut self, view: &DomView, node: Option<NodeId>) -> Option<ScrollBox> {
        self.scroll_box(view, node)
    }

    /// Script scrolls an element, or the viewport, for `None`. The host limits
    /// `to`, which is finite, to what there is, and answers with the result in
    /// [`scroll_box`](JsHost::scroll_box) at once, also while script goes on;
    /// only [smooth](ScrollBehavior::Smooth) scrolling takes time. With the
    /// next frame it fires `scroll`, with
    /// [`JsRuntime::dispatch_event`](crate::JsRuntime::dispatch_event): at the
    /// element, or at the document with `bubbles`.
    fn scroll_to(
        &mut self,
        view: &DomView,
        node: Option<NodeId>,
        to: [f64; 2],
        behavior: ScrollBehavior,
    ) {
        let _ = (view, node, to, behavior);
    }

    /// Script wants an element to be seen: scrolls all that scrolls it, from
    /// the innermost one to the viewport.
    fn scroll_into_view(&mut self, view: &DomView, node: NodeId, how: ScrollIntoView) {
        let _ = (view, node, how);
    }

    /// The text of the sheet of a `<link>`, for its `cssRules`. Asked each time that script
    /// looks at them: `known` is the stamp of the text that it has, or 0.
    fn link_sheet(&mut self, view: &DomView, link: NodeId, known: u32) -> LinkSheet {
        let _ = (view, link, known);
        LinkSheet::Missing
    }

    /// Script has changed the rules of such a sheet, for this element only. Returns the stamp
    /// of the text; 0 if it is not taken, as when the page may not read the sheet.
    fn set_link_sheet(&mut self, view: &DomView, link: NodeId, text: String) -> u32 {
        let _ = (view, link, text);
        0
    }

    /// What to do with the `FontFace` of this number. Returns whether that was done, or `None`
    /// if [`JsRuntime::font_answered`](crate::JsRuntime::font_answered) says that later.
    fn script_font(&mut self, view: &DomView, number: u32, order: FontOrder) -> Option<bool> {
        let _ = (view, number, order);
        Some(false)
    }

    /// CSS-connected faces in rule order. With a rule index, also request that face.
    fn sheet_fonts(&mut self, view: &DomView, load: Option<usize>) -> Vec<SheetFont> {
        let _ = (view, load);
        Vec::new()
    }

    /// The web fonts that a text needs, for `document.fonts`: those of style sheets, and those
    /// of script that are shown. With `load`, those that are missing are fetched: `None` if
    /// [`JsRuntime::font_answered`](crate::JsRuntime::font_answered) is called with that number
    /// once nothing more comes.
    fn fonts_for(&mut self, view: &DomView, font: &CanvasFont, text: &str, load: Option<u32>) -> Option<Vec<FoundFont>> {
        let _ = (view, font, text, load);
        Some(Vec::new())
    }

    /// Capture the old or new view, sample a frame (milliseconds), or end.
    /// Old returns capture success. New and frame return whether more frames
    /// are needed, or None if capture failed.
    fn view_transition(&mut self, _view: &DomView, phase: &str, _elapsed: f64) -> Option<bool> {
        Some(phase == "old")
    }

    /// The value of a CSS property for `getComputedStyle`. `None` reads as
    /// the empty string.
    ///
    /// That of a pseudo-element has its name in front, as in `::before color`.
    /// `-lean-bbox` is what `getBBox` says, four numbers. `-lean-svg ` and a
    /// question is about a shape or a text of a drawing, which can be outside of
    /// the document.
    fn computed_style(&mut self, view: &DomView, node: NodeId, property: &str) -> Option<String> {
        let _ = (view, node, property);
        None
    }

    /// What the user does with an element, for `matches()` and the like: it
    /// counts besides what [`JsRuntime::pointer`](crate::JsRuntime::pointer),
    /// [`JsRuntime::set_pointed`](crate::JsRuntime::set_pointed) and
    /// [`JsRuntime::focus`](crate::JsRuntime::focus) have told already. Asked
    /// for each element that such a selector looks at.
    fn user_state(&mut self, node: NodeId) -> UserState {
        let _ = node;
        UserState::default()
    }

    /// Whether elements of this document may fill the screen:
    /// `document.fullscreenEnabled`. In a frame that takes `allowfullscreen`.
    fn allows_fullscreen(&mut self) -> bool {
        false
    }

    /// `requestFullscreen()`, once the rules are kept and an activation by the
    /// user is used up, or `exitFullscreen()` for `None`. Returns whether it
    /// will happen; then
    /// [`JsRuntime::fullscreen_changed`](crate::JsRuntime::fullscreen_changed)
    /// says so.
    fn request_fullscreen(&mut self, view: &DomView, element: Option<NodeId>) -> bool {
        let _ = (view, element);
        false
    }

    /// Script asks for what a control shows to choose from (a file, a date, a
    /// colour, the options of a `<select>`), after an activation by the user
    /// has been used up. The host need not have any.
    fn show_picker(&mut self, view: &DomView, element: NodeId) {
        let _ = (view, element);
    }

    /// Whether the host knows a value of a CSS property or a custom property:
    /// what `element.style` and keyframes take, and how they show it. `property`
    /// is in lower case, a longhand or a shorthand, and `value` comes without
    /// `!important`. With [`CssValue::Unchecked`], the default, all of them stay
    /// as script has written them.
    fn css_value(&mut self, property: &str, value: &str) -> CssValue {
        let _ = (property, value);
        CssValue::Unchecked
    }

    /// `CSS.registerProperty` for the document: from now on the custom property
    /// `name` has a syntax, is inherited or not, and has an initial value.
    /// Returns whether both the syntax and the value are valid; script gets a
    /// `SyntaxError` if not. A name comes only once. By default it has no
    /// effect.
    fn register_property(&mut self, name: &str, syntax: &str, inherits: bool, initial: Option<&str>) -> bool {
        let _ = (name, syntax, inherits, initial);
        true
    }

    /// Whether the host moves what [`animate`](JsHost::animate) tells it to,
    /// and calls
    /// [`JsRuntime::deliver_animations`](crate::JsRuntime::deliver_animations)
    /// with each frame. While it does not, animations of script have all their
    /// times, promises and events, but nothing is seen of them. Asked when a
    /// page first uses animations.
    fn animates(&mut self) -> bool {
        false
    }

    /// Sample an anonymous timeline, or attach it to the given animation.
    fn scroll_timeline(
        &mut self,
        view: &DomView,
        node: NodeId,
        text: &str,
        id: AnimationNumber,
        start: f64,
    ) -> Option<f64> {
        let _ = (view, node, text, id, start);
        None
    }

    /// Nearest scrolling ancestor of a view timeline subject.
    fn view_source(&mut self, view: &DomView, node: NodeId) -> Option<NodeId> {
        let _ = (view, node);
        None
    }

    /// Script starts an animation. It comes above all others of the element and
    /// has an effect at once: styles that script asks for afterwards are those
    /// at the time of [`DomView::timeline`]. Its clock counts, not when this is
    /// called. Returns its number, or `None` if there are too many.
    ///
    /// The host reports an
    /// [`AnimationEventKind::Finish`](crate::AnimationEventKind::Finish) once
    /// it is over, and keeps it until
    /// [`drop_animation`](JsHost::drop_animation) or until the element is freed.
    fn animate(&mut self, view: &DomView, request: AnimationRequest) -> Option<AnimationNumber> {
        let _ = (view, request);
        None
    }

    /// An animation starts, stops, or goes on elsewhere: from now on it has
    /// this clock. Also for those of style sheets, whose `animation-play-state`
    /// does not count any more then.
    fn set_animation_clock(&mut self, view: &DomView, id: AnimationNumber, clock: AnimationClock) {
        let _ = (view, id, clock);
    }

    /// `effect.updateTiming()`
    fn set_animation_timing(
        &mut self,
        view: &DomView,
        id: AnimationNumber,
        timing: AnimationTiming,
    ) {
        let _ = (view, id, timing);
    }

    /// `effect.setKeyframes()`, or another `effect.composite`.
    fn set_animation_keyframes(
        &mut self,
        view: &DomView,
        id: AnimationNumber,
        keyframes: Vec<AnimationKeyframe>,
        composite: AnimationComposite,
    ) {
        let _ = (view, id, keyframes, composite);
    }

    /// The keyframes of an animation of a style sheet, for
    /// `effect.getKeyframes()`.
    fn animation_keyframes(
        &mut self,
        view: &DomView,
        id: AnimationNumber,
    ) -> Vec<AnimationKeyframe> {
        let _ = (view, id);
        Vec::new()
    }

    /// What there is to know about an animation at the time of
    /// [`DomView::timeline`]. `None` if it is gone.
    fn animation(&mut self, view: &DomView, id: AnimationNumber) -> Option<AnimationInfo> {
        let _ = (view, id);
        None
    }

    /// The animations and transitions of an element, or of the document for
    /// `None`, that run or still have an effect, in the order in which they are
    /// applied. With `below`, also those of its pseudo-elements and of what is
    /// in it. The host brings the styles up to date before.
    fn animations(
        &mut self,
        view: &DomView,
        node: Option<NodeId>,
        below: bool,
    ) -> Vec<AnimationNumber> {
        let _ = (view, node, below);
        Vec::new()
    }

    /// `commitStyles()`: names and values of the properties the animation
    /// changes, as its element has them now with it and those below it.
    fn animation_styles(
        &mut self,
        view: &DomView,
        id: AnimationNumber,
    ) -> Option<Vec<(String, String)>> {
        let _ = (view, id);
        None
    }

    /// `persist()`: the host never removes this animation because others hide
    /// it, and if it has done so, the animation has its effect again.
    fn persist_animation(&mut self, view: &DomView, id: AnimationNumber) {
        let _ = (view, id);
    }

    /// An animation is cancelled, or is over and nobody can ask for it any more:
    /// it has no effect from now on and is forgotten. Nothing is reported for
    /// it. Also called for one of a style sheet that script cancels; it comes
    /// back only with another `animation-name`.
    fn drop_animation(&mut self, id: AnimationNumber) {
        let _ = id;
    }

    /// `document.write` was called while the embedder parses the document,
    /// that is between [`JsRuntime::begin_parsing`](crate::JsRuntime::begin_parsing)
    /// and [`JsRuntime::end_parsing`](crate::JsRuntime::end_parsing). The host
    /// puts `markup` into its parser at the insertion point and lets it run up
    /// to there:
    ///
    /// ```ignore
    /// std::mem::swap(parser.document_mut(), document);
    /// parser.insert(markup);
    /// let progress = parser.run(None);
    /// std::mem::swap(parser.document_mut(), document);
    /// ```
    ///
    /// The runtime finds out what is new in `document` by itself. An external
    /// script that the markup contains blocks the parser as usual; the host
    /// runs it once the current one has returned.
    fn document_write(&mut self, document: &mut Document, markup: &str) -> WriteOutcome {
        let _ = (document, markup);
        WriteOutcome::Unhandled
    }

    /// Whether a media query list matches, for `matchMedia`.
    fn match_media(&mut self, query: &str) -> bool {
        let _ = query;
        false
    }

    /// The natural size of the picture of an `<img>`, once loaded.
    fn image_size(&mut self, node: NodeId) -> Option<(u32, u32)> {
        let _ = node;
        None
    }

    /// These nodes are gone, and others may have their ids by now. Says so
    /// before the next call that is about a node by itself, such as
    /// [`load_image`](JsHost::load_image); what is left is in
    /// [`Mutations::freed`](crate::Mutations::freed).
    fn nodes_freed(&mut self, nodes: &[NodeId]) {
        let _ = nodes;
    }

    /// Script has set `src` or `srcset` of an `<img>`, which need not be in the
    /// document: `new Image()`. A host that fetches the picture now, or has it
    /// already, returns true and calls
    /// [`JsRuntime::image_done`](crate::JsRuntime::image_done) for the last
    /// request of the element, but not from here. With false, `src` of a
    /// picture whose [`state`](JsHost::image_state) is not known either seems
    /// to have loaded at once: for hosts that load none.
    ///
    /// Of pictures in markup the host hears by itself, and calls the same.
    fn load_image(&mut self, view: &DomView, request: ImageRequest) -> bool {
        let _ = (view, request);
        false
    }

    /// How far the picture of an `<img>` is, for `complete` and `decode()`.
    /// `None` if the host does not keep track, or if the element asks for no
    /// picture. If it is [`Loading`](ImageState::Loading),
    /// [`JsRuntime::image_done`](crate::JsRuntime::image_done) is to follow.
    fn image_state(&mut self, view: &DomView, node: NodeId) -> Option<ImageState> {
        let _ = (view, node);
        None
    }

    /// The URL that an `<img>` has chosen from `srcset` and `<picture>`, for
    /// `currentSrc`. `None` if the host does not know: then it is that of `src`.
    fn image_source(&mut self, node: NodeId) -> Option<String> {
        let _ = node;
        None
    }

    /// Script has set the `src` of an `<iframe>` in the document, perhaps to
    /// what it was already, which loads it again. Called at once, so that the
    /// host knows the order of this and of navigations by script.
    fn frame_source_set(&mut self, view: &DomView, element: NodeId) {
        let _ = (view, element);
    }

    /// `document.referrer`: the URL that was sent as the referrer when the
    /// document was fetched. `None` if the host does not know: it is empty
    /// then, and in a frame the URL of the document around it if that has the
    /// same origin.
    fn referrer(&mut self) -> Option<String> {
        None
    }

    /// Whether the host can play a type, such as `video/mp4;
    /// codecs="avc1.42E01E"`.
    fn can_play_type(&mut self, mime: &str) -> MediaSupport {
        let _ = mime;
        MediaSupport::No
    }

    /// Whether an `<audio>` or `<video>` may begin to play without the user:
    /// from `autoplay` or `play()`. `silent` if it is muted, `gesture` if the
    /// user has done something in the document before. If not, `play()` fails
    /// with a `NotAllowedError`.
    fn media_may_play(&mut self, view: &DomView, element: NodeId, silent: bool, gesture: bool) -> bool {
        let _ = (view, element, silent, gesture);
        true
    }

    /// An `<audio>` or `<video>` needs a player. It is paused, at the
    /// beginning and at full volume until the host is told otherwise. What the
    /// player does goes to
    /// [`JsRuntime::media_update`](crate::JsRuntime::media_update), but not from
    /// here. Returns false if it cannot play this, which is an error with the
    /// code `MEDIA_ERR_SRC_NOT_SUPPORTED` for the page.
    fn media_open(&mut self, view: &DomView, request: MediaRequest) -> bool {
        let _ = (view, request);
        false
    }

    /// Whether script can feed media of this type through a `MediaSource`. The
    /// answer has to be right: what is claimed here is decoded.
    fn media_source_supports(&mut self, mime: &str) -> bool {
        let _ = mime;
        false
    }

    /// Script changes, or asks about, the `MediaSource` of a player that was
    /// opened with [`MediaRequest::feeds`]. Unlike with the other calls, script
    /// waits for the answer.
    fn media_source(&mut self, id: MediaId, order: SourceOrder) -> SourceAnswer {
        let _ = (id, order);
        SourceAnswer::Refused
    }

    /// Play from the current position as soon as possible.
    fn media_play(&mut self, id: MediaId) {
        let _ = id;
    }

    /// Stop, but stay there.
    fn media_pause(&mut self, id: MediaId) {
        let _ = id;
    }

    /// Go to a time in seconds, then report
    /// [`MediaUpdate::Seeked`](crate::MediaUpdate::Seeked). It plays on if it
    /// did.
    fn media_seek(&mut self, id: MediaId, seconds: f64) {
        let _ = (id, seconds);
    }

    /// How fast to play, from 0 to 16, and whether the pitch stays the same.
    fn media_rate(&mut self, id: MediaId, rate: f64, keeps_pitch: bool) {
        let _ = (id, rate, keeps_pitch);
    }

    /// How loud to play, from 0 to 1.
    fn media_volume(&mut self, id: MediaId, volume: f64) {
        let _ = (id, volume);
    }

    /// The player is not needed any more: the element loads something else or is
    /// gone, or the document is. When the runtime is dropped, the host goes with
    /// it and hears nothing.
    fn media_close(&mut self, id: MediaId) {
        let _ = id;
    }

    /// The loudspeakers and decoders for Web Audio, asked for once by each document that
    /// uses it. Without, contexts run by a clock and nothing can be decoded.
    fn audio_host(&mut self) -> Option<std::sync::Arc<dyn crate::AudioHost>> {
        None
    }

    /// The cameras and microphones, asked for once by each document that uses them. Without, there are
    /// none.
    fn track_host(&mut self) -> Option<std::sync::Arc<dyn crate::TrackHost>> {
        None
    }

    /// The network for `RTCPeerConnection`, asked for once by each document that uses it.
    /// Without, no connection can be made.
    fn call_host(&mut self) -> Option<std::sync::Arc<dyn crate::CallHost>> {
        None
    }

    /// The sound of a player goes to an `AudioContext` from now on, and no longer to a
    /// loudspeaker.
    fn media_tap(&mut self, id: MediaId) -> Option<std::sync::Arc<dyn crate::AudioTap>> {
        let _ = id;
        None
    }

    /// What the page says it plays has changed, for the controls of the system.
    /// Their buttons go to
    /// [`JsRuntime::media_session_action`](crate::JsRuntime::media_session_action).
    fn media_session(&mut self, info: &MediaSessionInfo) {
        let _ = info;
    }

    /// Milliseconds until the host has something to do for the page: the next
    /// frame, or input that waits. That long `requestIdleCallback` callbacks
    /// are told they have, 50 at most. With 0, only those run whose timeout has
    /// passed, and the others are tried again soon.
    fn idle_time(&mut self) -> f64 {
        50.0
    }

    /// Whether the host reports how the page loads, with
    /// [`JsRuntime::record_performance`](crate::JsRuntime::record_performance).
    /// Otherwise `PerformanceObserver` knows marks and measures only.
    fn reports_performance(&mut self) -> bool {
        false
    }

    /// Whether an `<img>` may be drawn in a canvas that script reads: it is
    /// from the page's origin, a `data:` or `blob:` URL, or came with CORS.
    /// Script gets a `SecurityError` for a canvas that has seen another one.
    fn image_is_readable(&mut self, node: NodeId) -> bool {
        let _ = node;
        false
    }

    /// Whether the host has canvases. While it does not, `getContext` returns
    /// null, and the interfaces of canvases do not exist. Asked when a document
    /// starts.
    ///
    /// A host that does keeps the pixels of each canvas between
    /// [`canvas_open`](JsHost::canvas_open) and
    /// [`canvas_close`](JsHost::canvas_close), and shows those of a `<canvas>`
    /// as the picture of the element. What script draws arrives with
    /// [`canvas_draw`](JsHost::canvas_draw) by the end of the call that ran it.
    fn draws_canvas(&mut self) -> bool {
        false
    }

    /// Script draws in a canvas for the first time. It is transparent and has
    /// this size in pixels, which can be 0; the size is within
    /// [`JsLimits`](crate::JsLimits). `node` is the `<canvas>`, unless it is
    /// one that is not shown. Returns false to refuse.
    fn canvas_open(
        &mut self,
        id: CanvasId,
        node: Option<NodeId>,
        width: u32,
        height: u32,
    ) -> bool {
        let _ = (id, node, width, height);
        false
    }

    /// Draws. The host can do it at once, or keep the commands until the canvas
    /// is seen or read; but pictures of elements have to be looked up now, as
    /// their nodes may be gone later, and other canvases drawn as they are
    /// now. The commands of one call take about a megabyte at most.
    fn canvas_draw(&mut self, id: CanvasId, commands: Vec<CanvasCommand>) {
        let _ = (id, commands);
    }

    /// Script cannot reach a canvas any more, nor is it in the document.
    fn canvas_close(&mut self, id: CanvasId) {
        let _ = id;
    }

    /// The pixels of an area, which lies within the canvas: x, y, width and
    /// height. RGBA with 8 bits each, not premultiplied, line by line. Script
    /// waits for it, so all that was drawn so far has to be done now. Anything
    /// but the right number of bytes reads as transparent.
    fn canvas_read(&mut self, id: CanvasId, area: [u32; 4]) -> Option<Vec<u8>> {
        let _ = (id, area);
        None
    }

    /// Replaces the pixels of an area within the canvas, in the form that
    /// [`canvas_read`](JsHost::canvas_read) returns, after what was drawn so
    /// far. No part of the state matters.
    fn canvas_write(&mut self, id: CanvasId, area: [u32; 4], pixels: &[u8]) {
        let _ = (id, area, pixels);
    }

    /// Makes a file of a canvas: `image/png`, or of type `kind` with a quality
    /// from 0 to 1. Returns its type and content. `None` makes the runtime
    /// write a PNG that is not compressed.
    fn canvas_encode(
        &mut self,
        id: CanvasId,
        kind: &str,
        quality: Option<f64>,
    ) -> Option<(String, Vec<u8>)> {
        let _ = (id, kind, quality);
        None
    }

    /// Gives a new, empty canvas the size and the pixels of the picture in a
    /// file, for `createImageBitmap(blob)`. Returns the size, or `None` if it
    /// is no picture or has more than `max_pixels`.
    fn canvas_decode(
        &mut self,
        id: CanvasId,
        file: &[u8],
        max_pixels: usize,
    ) -> Option<(u32, u32)> {
        let _ = (id, file, max_pixels);
        None
    }

    /// What a worker that starts now draws with, if it can have canvases.
    fn worker_canvases(&mut self) -> Option<WorkerCanvases> {
        None
    }

    /// Whether pages can have WebGL. While they cannot, `getContext('webgl')`
    /// returns null, and its interfaces do not exist. Asked when a document
    /// starts, so nothing should be loaded for it.
    fn draws_webgl(&mut self) -> bool {
        false
    }

    /// Makes a WebGL context for a canvas that was opened, or a new one after
    /// the last was lost. Returns the size of its drawing buffer, or `None` if
    /// there is none to be had. It goes with
    /// [`canvas_close`](JsHost::canvas_close).
    fn webgl_open(&mut self, id: CanvasId, width: u32, height: u32, attributes: GlAttributes) -> Option<[u32; 2]> {
        let _ = (id, width, height, attributes);
        None
    }

    /// Does what script asks of a context. `call` counts the names in
    /// `prelude_webgl.js`. Nothing of it is checked yet but its types; what is
    /// wrong is for `getError`.
    fn webgl(&mut self, id: CanvasId, call: u32, numbers: &[f64], data: GlData) -> GlAnswer {
        let _ = (id, call, numbers, data);
        GlAnswer::None
    }

    /// Puts what a context has drawn on its canvas. Returns false on loss
    /// or if a picture still needs to be copied.
    fn webgl_show(&mut self, id: CanvasId) -> bool {
        let _ = id;
        true
    }

    /// Measures a line of text. Without it, script gets an estimate.
    fn measure_text(&mut self, text: &str, font: &CanvasFont) -> Option<CanvasTextMetrics> {
        let _ = (text, font);
        None
    }

    /// Another element has the focus, or none. The events for that are still to
    /// come. Not told if the element was taken out of the document.
    fn focus_changed(&mut self, view: &DomView, element: Option<NodeId>) {
        let _ = (view, element);
    }

    /// A modal dialog or a popover was opened or closed by script or by a
    /// function of the runtime. These are the elements in the top layer now,
    /// the last one above all others. Not told if one was taken out of the
    /// document.
    fn top_layer_changed(&mut self, view: &DomView, top: &[(NodeId, TopLayerKind)]) {
        let _ = (view, top);
    }

    /// The databases (IndexedDB) of the document this host belongs to, asked for
    /// when script first uses them or starts a worker. All documents and tabs
    /// with the same origin below the same top-level site get the same object;
    /// for others, or a private window, it must be another one. Workers use
    /// those of their page. With `None`, there are databases in memory that are
    /// gone with the page.
    fn databases(&mut self) -> Option<Arc<Databases>> {
        None
    }

    /// Script asks for the window or the document of an `<iframe>` that has no
    /// frame yet, such as one it has just inserted. A host that loads frames
    /// returns an empty document for it, which takes the place of the one that
    /// is being loaded until
    /// [`navigate_frame`](crate::JsRuntime::navigate_frame) replaces it. Its
    /// [`FrameId`](crate::FrameId) is that of
    /// [`JsRuntime::frame_of`](crate::JsRuntime::frame_of) afterwards. With
    /// `None`, script sees `null`.
    fn open_frame(&mut self, view: &DomView, element: NodeId) -> Option<FrameInit> {
        let _ = (view, element);
        None
    }

    /// Script calls `document.open()`, or `document.write()` after loading: the
    /// document is emptied and gets its content from script. A host that is
    /// still loading something for it, or for its frame, stops that; answers
    /// for [resources](crate::JsRuntime::take_resource_requests) are welcome
    /// still. From now on the runtime itself fires `DOMContentLoaded` and
    /// `load`, also `load` at the `<iframe>`, once `document.close()` was
    /// called and the scripts and style sheets of the new content are done;
    /// [`JsRuntime::fire_load`](crate::JsRuntime::fire_load) and its siblings
    /// do nothing.
    fn document_opened(&mut self) {}

    /// Script has inserted an `<iframe>` whose document is `about:blank`.
    /// Returns whether the runtime shall fire `load` at it now, before script
    /// goes on, as the HTML standard wants it; the host must not do it as well
    /// then. By default, that is left to the host.
    fn empty_frame_inserted(&mut self, view: &DomView, element: NodeId) -> bool {
        let _ = (view, element);
        false
    }

    /// Script navigates the document this host belongs to: `location.href = …`,
    /// `reload()`, or the same from another window that may do so. Not asked
    /// for a change of the fragment only, nor for `javascript:` URLs. Returns
    /// whether it will happen; script goes on in any case, so the host does it
    /// when the task is over.
    fn navigate(&mut self, request: &NavigationRequest) -> bool {
        let _ = request;
        false
    }

    /// Script of this document posts a message to a window that lives in
    /// another runtime, see
    /// [`JsRuntime::create_remote_frame`](crate::JsRuntime::create_remote_frame).
    /// The host takes it there, to
    /// [`JsRuntime::deliver_message`](crate::JsRuntime::deliver_message).
    fn post_to_remote(&mut self, frame: FrameId, message: WindowMessage) {
        let _ = (frame, message);
    }

    /// Like [`JsHost::navigate`] for a window that lives in another runtime.
    /// Whether the document may navigate it has been checked. Called for the
    /// document whose script it is.
    fn navigate_remote(&mut self, frame: FrameId, request: &NavigationRequest) -> bool {
        let _ = (frame, request);
        false
    }

    /// `history.go(delta)` and its siblings; not called with 0. Returns whether
    /// there is a session history. If the entry has the same document, the host
    /// calls [`JsRuntime::restore_history`](crate::JsRuntime::restore_history).
    fn history_go(&mut self, delta: i32) -> bool {
        let _ = delta;
        false
    }

    /// `history.pushState` and `replaceState`, or a new fragment: there is a
    /// new entry with this URL and state, or the current one gets them. The
    /// state is opaque and only good for this runtime's version.
    fn push_history(&mut self, url: &str, replace: bool, state: &[u8]) {
        let _ = (url, replace, state);
    }

    /// Like [`push_history`](JsHost::push_history), for a place in this
    /// document: a script or the user went to another fragment. The view scrolls
    /// there once the script is over, and `:target` is another element.
    fn push_fragment(&mut self, url: &str, replace: bool, state: &[u8]) {
        self.push_history(url, replace, state);
    }

    /// A new fragment came with something for the browser alone, after `:~:`,
    /// such as `text=some%20words`. Called right before
    /// [`push_fragment`](JsHost::push_fragment), whose URL is without it, and
    /// not known to script. Whether to follow it is for the host to say. Script
    /// may have asked for it, of this document or another.
    fn fragment_directive(&mut self, directive: &str) {
        let _ = directive;
    }

    /// `history.length`. With `None`, the runtime counts for itself.
    fn history_length(&mut self) -> Option<u32> {
        None
    }

    /// `Notification.permission`. The page may be told more by the answer to
    /// [`ask_permission`](JsHost::ask_permission) later.
    fn notifications(&mut self) -> Permission {
        Permission::Denied
    }

    /// The page of a tab wants something that needs a word of the user. All that is not
    /// [free](PermissionAsk::is_free) comes after an activation by the user, which has been
    /// used up but for [`PermissionAsk::WriteClipboard`]. Returns whether there will be an answer, with
    /// [`JsRuntime::permission_answered`](crate::JsRuntime::permission_answered)
    /// and this number; if not, it is refused.
    fn ask_permission(&mut self, number: u32, ask: PermissionAsk) -> bool {
        let _ = (number, ask);
        false
    }

    /// Only a visible tab may poll controllers.
    fn desktop_visible(&mut self) -> bool { false }

    /// Ask before registering a same-origin URL for links with this scheme.
    fn protocol_handler(&mut self, _scheme: &str, _template: &str, _remove: bool) {}

    /// `alert`, `confirm` and `prompt`: asks the user and returns only with the
    /// answer, so script waits. `Some(None)`: dismissed or refused;
    /// `Some(Some(text))`: accepted, with the text of a prompt. `None`: there is
    /// nobody to ask, which is the default; script goes on at once. Not called
    /// where a sandbox forbids it.
    fn dialog(&mut self, kind: DialogKind, message: &str, default: &str) -> Option<Option<String>> {
        let _ = (kind, message, default);
        None
    }

    /// A top-level window request. None means this host has no window channel.
    /// An empty answer is a refusal or a window opened without a reference.
    fn window_contact(&mut self, _action: &str, _key: &str, _target: &str, _data: &str) -> Option<String> {
        None
    }

    /// `window.open(url, name, features)` for a window that is no frame of this
    /// page. `url` is absolute, or empty for `about:blank`. Script gets no
    /// access to the new window. Returns whether it is opened; not called where
    /// a sandbox forbids it.
    fn open_window(&mut self, url: &str, name: &str, features: &str) -> bool {
        let _ = (url, name, features);
        false
    }

    /// The same for a `blob:` URL that stands for this at the moment; script may take
    /// it back at once.
    fn open_made(&mut self, url: &str, name: &str, features: &str, blob: &BlobData) -> bool {
        let _ = blob;
        self.open_window(url, name, features)
    }

    /// Script submits a form, or a `submit` event that script caused was not
    /// canceled. `submitter` is the button. Returns whether the host does it;
    /// not called where a sandbox forbids it.
    fn submit_form(&mut self, view: &DomView, form: NodeId, submitter: Option<NodeId>) -> bool {
        let _ = (view, form, submitter);
        false
    }

    /// Script has changed the text field with the focus by `document.execCommand`, or wants its
    /// last change taken back. Returns whether the host sees to that; what is taken back is
    /// another value of the field later.
    fn field_edited(&mut self, field: NodeId, edit: FieldEdit) -> bool {
        let _ = (field, edit);
        false
    }

    /// Milliseconds on a monotonic clock. All times of the page derive from it:
    /// timers, `performance.now()`, the time stamps of events and the argument
    /// of animation frame callbacks. So a host can supply virtual time, which
    /// need not pass while script runs.
    ///
    /// To make time pass without waiting, a host either advances this clock to
    /// [`JsRuntime::next_timer_due`](crate::JsRuntime::next_timer_due) itself,
    /// or leaves it alone and calls
    /// [`JsRuntime::run_timers_at`](crate::JsRuntime::run_timers_at).
    /// `Date` follows only with [`unix_time_origin`](JsHost::unix_time_origin).
    fn now(&mut self) -> f64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1e3
    }

    /// The Unix time in milliseconds at which [`now`](JsHost::now) was or would
    /// be 0. With it, `Date.now()`, `new Date()` and `performance.timeOrigin`
    /// follow the runtime's clock. The default, `None`, leaves `Date` to the
    /// system's clock, which is a little faster and right as long as no time is
    /// skipped. Whether there is an origin is asked when a document starts.
    fn unix_time_origin(&mut self) -> Option<f64> {
        None
    }
}

/// Whether a page may do something.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Permission {
    /// No.
    #[default]
    Denied,
    /// The user has not been asked.
    Ask,
    /// Yes.
    Granted,
}

/// See [`JsHost::script_font`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontOrder {
    /// Fetches the font, or takes it from these bytes, without showing it.
    Load {
        /// What the page has said about it.
        text: FontText,
        /// The file, if there is no source.
        data: Option<Vec<u8>>,
    },
    /// Text of the document may use it from now on. If the host does not have it any more, it
    /// says `false`, and is asked to load it again.
    Show,
    /// Not any more. The host may forget it if it needs the room.
    Hide,
}

/// The arguments of `new FontFace()`, as descriptors of `@font-face`. All of it is written by
/// the page; empty means the default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FontText {
    /// `font-family`, with or without quotes.
    pub family: String,
    /// `src`
    pub source: String,
    /// `font-style`
    pub style: String,
    /// `font-weight`
    pub weight: String,
    /// `font-stretch`
    pub stretch: String,
    /// `unicode-range`
    pub unicode_range: String,
    /// `font-display`
    pub display: String,
}

/// One CSS-connected face. The source URL is deliberately not exposed.
pub struct SheetFont {
    /// Index among the document's font rules.
    pub rule: usize,
    /// Opaque identity of the rule, independent of its position.
    pub key: String,
    /// CSS family name.
    pub family: String,
    /// Serialized font style.
    pub style: &'static str,
    /// Weight or variable weight interval.
    pub weight: String,
    /// Inclusive ranges in CSS notation.
    pub range: String,
    /// CSS Font Loading status.
    pub status: &'static str,
}

/// See [`JsHost::fonts_for`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundFont {
    /// Index of the matching rule, for CSS-connected faces.
    pub rule: usize,
    /// That of the `FontFace`, or 0 for a face of a style sheet.
    pub number: u32,
    /// Whether text uses it already.
    pub here: bool,
    /// Its name.
    pub family: String,
    /// `normal`, `italic` or `oblique`.
    pub style: &'static str,
    /// From and to.
    pub weight: (u16, u16),
}

/// What there is of the sheet of a `<link>`, see [`JsHost::link_sheet`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkSheet {
    /// None, or none yet.
    Missing,
    /// It is of another origin, which has not agreed that the page reads it.
    Foreign,
    /// Its text is the one that script has.
    Same,
    /// This one.
    Text {
        /// Another one for each text, and never 0.
        stamp: u32,
        /// The text.
        text: String,
    },
}

/// What `document.execCommand` has done in a text field, or is to do there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldEdit {
    /// `new` has taken the place of `old`, so many bytes of UTF-8 from the start. `kind` is the
    /// `inputType`.
    Changed { kind: String, at: usize, old: String, new: String },
    /// The last change is to be taken back.
    Undo,
    /// The last one that was taken back is to be made again.
    Redo,
}

/// What a page wants that needs a word of the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PermissionAsk {
    /// The text on the clipboard. It is the answer.
    ReadClipboard,
    /// Read the supported clipboard representations with the same grant as text.
    ReadRich,
    /// One item, encoded as three base64 fields for text, markup and PNG.
    WriteRich(String),
    /// To put this text on it. No question for the user, but he must just have done something
    /// in the page. Any answer says that it is there.
    WriteClipboard(String),
    /// To keep the screen on from now on, or not any more, with the number of the first. The
    /// answer comes when it is over, and at once if it is refused.
    StayAwake(bool),
    /// To show the film of this element in a small window of its own from now on, or, without
    /// one, not any more, with the number of the first. The answer comes when it is over, and at once if
    /// it is refused.
    Small(Option<NodeId>),
    /// To keep the pointer where it is and out of sight from now on, so that this element hears
    /// how far the user moves the mouse, or, without one, not any more, with the number of the first.
    /// The first answer is [`POINTER_HELD`], the next one comes when it is over; there is only
    /// that if it is refused.
    Pointer(Option<NodeId>),
    /// To hand something to another program that the user chooses: the title, the address and the
    /// text, with a line for each of the first two. The answer is `+`, or `-` if he has
    /// chosen none.
    Share(String),
    /// USB WebAuthn options, or cancellation of the same numbered request.
    SecurityKey {
        /// Browser document number, filled by the shell for IPC.
        by: u32,
        /// Whether an ancestor has a different origin, determined by the host.
        cross: bool,
        /// Registration rather than assertion.
        create: bool,
        /// Bounded JSON without an origin, the read-only `passkey-capabilities` probe, or None to cancel.
        options: Option<String>,
    },
    /// To know where the user is. The answer has the latitude, longitude, accuracy, altitude and
    /// its accuracy, heading, speed and time in milliseconds, with a space between them and `-`
    /// for what is not known. It is empty if nothing is.
    Place,
    /// Something about files and folders that the user has chosen, or is to choose now: the words of
    /// `prelude_handles.js`, one on each line. The answer begins with `+`, or with `-` and the name
    /// of an error.
    Files(String),
    /// To show notifications. The answer is `granted`, `denied`, or `default` if the user
    /// has not decided.
    Notifications,
    /// To hear and to see the user, by one device each or more. Any answer says that he allows it. That holds
    /// as long as the page is there, but for him.
    Capture {
        /// A microphone.
        sound: bool,
        /// A camera.
        pictures: bool,
    },
    /// To see what the user chooses of his screen, one time. Any answer says that he may be asked for that by the
    /// system.
    Screen,
    /// Withdraw this document's notification of the given request number.
    CloseNotice,
    /// The browser menu chose this video with a one-use ticket.
    MenuPicture(NodeId, u32),
    /// To show this one now. Any answer says that it is shown.
    Notify {
        /// Its title.
        title: String,
        /// Its text.
        body: String,
    },
}

/// The answer to [`PermissionAsk::Pointer`] when it begins.
pub const POINTER_HELD: &str = "\u{1}held";

impl PermissionAsk {
    /// Whether it leaves the last click for something else, such as filling the screen too.
    pub fn spares_click(&self) -> bool {
        matches!(self, PermissionAsk::WriteClipboard(_) | PermissionAsk::WriteRich(_) | PermissionAsk::Pointer(_))
    }

    /// Whether it may be asked for although the user has not just done something.
    pub fn is_free(&self) -> bool {
        match self {
            PermissionAsk::CloseNotice
            | PermissionAsk::SecurityKey { .. }
            | PermissionAsk::MenuPicture(..)
            | PermissionAsk::Capture { .. }
            | PermissionAsk::Notify { .. }
            | PermissionAsk::StayAwake(_)
            | PermissionAsk::Place
            | PermissionAsk::Small(None)
            | PermissionAsk::Pointer(None) => true,
            // Only the dialogs need a click.
            PermissionAsk::Files(text) => !matches!(text.split('\n').next(), Some("open" | "save" | "folder")),
            _ => false,
        }
    }
}

/// What a function of the embedder has told: see [`JsHost::told`].
#[derive(Clone, Debug, PartialEq)]
pub enum HostArg {
    /// A node of the document that [`JsHost::told`] gets.
    Node(NodeId),
    /// A primitive value.
    Value(JsValue),
}

/// A host that prints console output to standard error.
#[derive(Clone, Copy, Debug, Default)]
pub struct ConsoleHost;

impl JsHost for ConsoleHost {
    // No policy.
    fn trusted_types(&mut self) -> TrustedTypes {
        TrustedTypes::Free
    }
    fn allows_trusted_policy(&mut self, _: &str, _: bool) -> bool {
        true
    }
    fn trusted_types_violated(&mut self, _: &str, _: &str) {}
    fn worker_trusted_types(&mut self, _: u32, _: &str) -> Option<TrustedTypes> {
        None
    }
    fn worker_types_violated(&mut self, _: u32, _: &str, _: &str) {}
    fn worker_allows_policy(&mut self, _: u32, _: &str, _: bool) -> bool {
        true
    }
    fn log(&mut self, level: LogLevel, message: &str) {
        eprintln!("[{level:?}] {message}");
    }
}
