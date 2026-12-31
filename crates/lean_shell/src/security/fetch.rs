//! The gate every sub-resource and script request goes through, after "main
//! fetch" and "HTTP fetch" of the Fetch standard.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::{Duration, Instant};

use lean_dom::{atoms as a, Document, NodeId};
use lean_js::{FetchCache, FetchOptions, FetchRedirect};
use lean_net::{
    AddressPolicy, CacheMode, CancelHandle, Client, CookieContext, IdleTimeout, NetError, Priority, RedirectMode, Request,
    RequestCookies, Response, MAX_REDIRECTS,
};
use lean_style::Url;

use super::csp::{declared_type, CspSubject, CspUse};
use super::integrity::{integrity_matches, parse_integrity};
use super::navigate::redirect_target;
use super::origin::{is_trustworthy, Origin, ReferrerPolicy};
use super::timing::allows_timing;
use super::page::{element_nonce, is_of_extension, short, PageSecurity};
use super::preloads::Claim;
use crate::service::Asked;

mod broker;
mod served;
mod upload;

pub(crate) use served::fetch_for_service;

pub use broker::{Pieces, StreamPart};
pub use upload::Upload;
pub(crate) use broker::{ask_for_frame, ask_plainly, document_of, installed as is_in_page_process};

/// Lifetime of a preflight result without `Access-Control-Max-Age`, and the
/// longest one accepted.
const PREFLIGHT_SECS: (u64, u64) = (5, 7200);
const MAX_PREFLIGHTS: usize = 256;

/// What a response is used for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Destination {
    /// A classic script.
    Script,
    /// A module script or one of its imports.
    Module,
    /// A style sheet.
    Style,
    /// An image.
    Image,
    /// A font of an `@font-face` rule.
    Font,
    /// What `<audio>` or `<video>` plays.
    Media,
    /// What `<object>` or `<embed>` shows.
    Object,
    /// `fetch` and `XMLHttpRequest`: the page's own code reads it.
    Connect,
    /// The script or module a worker consists of.
    Worker,
    /// What a worker imports.
    WorkerImport,
    /// A module of an AudioWorklet.
    AudioWorklet,
}

impl Destination {
    /// The smaller, the sooner a page needs it to be seen.
    pub(crate) fn urgency(self) -> u8 {
        match self {
            Destination::Style => 0,
            Destination::Font => 1,
            Destination::Script | Destination::Module | Destination::Worker | Destination::AudioWorklet | Destination::WorkerImport | Destination::Connect => 2,
            Destination::Image | Destination::Media | Destination::Object => 3,
        }
    }

    /// What is told to the server about how soon it is needed.
    fn priority(self) -> Priority {
        match self {
            Destination::Script | Destination::Module | Destination::Worker | Destination::AudioWorklet | Destination::WorkerImport => Priority::Script,
            Destination::Style => Priority::Style,
            Destination::Font => Priority::Font,
            Destination::Image => Priority::Image,
            Destination::Media | Destination::Object | Destination::Connect => Priority::Default,
        }
    }

    fn csp(self) -> CspUse {
        match self {
            Destination::Script | Destination::Module | Destination::AudioWorklet | Destination::WorkerImport => CspUse::Script,
            Destination::Style => CspUse::Style,
            Destination::Image => CspUse::Image,
            Destination::Font => CspUse::Font,
            Destination::Media => CspUse::Media,
            Destination::Object => CspUse::Object,
            Destination::Connect => CspUse::Connect,
            Destination::Worker => CspUse::Worker,
        }
    }
}

/// Whether other origins may be asked, and whether they have to agree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestMode {
    /// Any origin; the page cannot read what comes from others.
    NoCors,
    /// Other origins have to allow it (CORS).
    Cors,
    /// Only the page's own origin.
    SameOrigin,
}

/// When cookies are sent and stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Credentials {
    /// Never.
    Omit,
    /// To the page's own origin only.
    SameOrigin,
    /// Always, as far as the `SameSite` rules allow.
    Include,
}

/// A request made on behalf of a page.
#[derive(Clone, Debug)]
pub struct SubresourceRequest {
    /// The absolute URL.
    pub url: Url,
    /// What it is for.
    pub destination: Destination,
    /// More specific Fetch destination known to the loader (e.g. audio or video).
    pub(crate) detail: Option<&'static str>,
    /// Only for an unchanged navigation passed through a service worker.
    pub(crate) navigation: Option<super::NavigationMetadata>,
    /// Its CORS mode.
    pub mode: RequestMode,
    /// Its credentials mode.
    pub credentials: Credentials,
    /// The method, `GET` by default.
    pub method: String,
    /// Headers chosen by script. Those it may not set are left out.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
    /// `integrity` attributes, each of which has to match.
    pub integrity: Vec<String>,
    /// The `nonce` for content security policies.
    pub nonce: String,
    /// Whether the element was in the document, not inserted by script.
    pub parser_inserted: bool,
    /// The policy of the element, if it has one of its own.
    pub referrer_policy: Option<ReferrerPolicy>,
    /// The `Accept` header, unless script sets one.
    pub accept: &'static str,
    /// A style sheet wants it, which may be one that the page cannot read.
    pub of_sheet: bool,
    /// It is that of a `<link rel=preload>` with this number: the answer is kept for the
    /// real request, see [`super::preloads`].
    #[doc(hidden)]
    pub preload: Option<u64>,
    /// In the browser: the body, if the page process hands it over in pieces. `body` is empty then.
    pub upload: Option<Upload>,
    /// The browser wants it for itself, as the icon of a tab: script hears nothing of it.
    pub(crate) unseen: bool,
}

impl SubresourceRequest {
    /// A `GET` with the mode and credentials that elements without a
    /// `crossorigin` attribute, or `fetch()` without options, use. Images, fonts and
    /// style sheets count as those of a style sheet.
    pub fn new(url: Url, destination: Destination) -> SubresourceRequest {
        let cors = matches!(destination, Destination::AudioWorklet | Destination::Module | Destination::Font | Destination::Connect);
        SubresourceRequest {
            url,
            destination,
            detail: None,
            navigation: None,
            mode: if cors { RequestMode::Cors } else { RequestMode::NoCors },
            credentials: if cors { Credentials::SameOrigin } else { Credentials::Include },
            method: "GET".into(),
            headers: Vec::new(),
            body: Vec::new(),
            integrity: Vec::new(),
            nonce: String::new(),
            parser_inserted: true,
            referrer_policy: None,
            accept: "*/*",
            of_sheet: matches!(destination, Destination::Style | Destination::Image | Destination::Font),
            preload: None,
            upload: None,
            unseen: false,
        }
    }

    /// The request of an element: heeds `crossorigin`, `integrity`, `nonce`
    /// and `referrerpolicy`. Once scripts have run, use
    /// [`with_nonce`](Self::with_nonce) too, as the document no longer shows
    /// its nonces; without it, the request has none.
    pub(crate) fn of_element(url: Url, destination: Destination, doc: &Document, node: NodeId) -> SubresourceRequest {
        let mut request = SubresourceRequest { of_sheet: false, ..SubresourceRequest::new(url, destination) };
        if destination == Destination::Object {
            request.detail = match doc.tag(node) {
                Some(a::EMBED) => Some("embed"),
                Some(a::OBJECT) => Some("object"),
                _ => None,
            };
        }
        if let Some(value) = doc.attr(node, a::CROSSORIGIN) {
            request.mode = RequestMode::Cors;
            request.credentials = if value.trim().eq_ignore_ascii_case("use-credentials") {
                Credentials::Include
            } else {
                Credentials::SameOrigin
            };
        }
        if destination != Destination::Image {
            let integrity = doc.attr(node, a::INTEGRITY).unwrap_or("");
            if !integrity.trim().is_empty() {
                request.integrity.push(integrity.to_owned());
            }
            request.nonce = element_nonce(doc, node).to_owned();
        }
        request.referrer_policy = doc.attr(node, a::REFERRERPOLICY).and_then(ReferrerPolicy::parse);
        request
    }

    /// The value sent for Accept. Do not share preloads across repeated fields.
    pub(super) fn effective_accept(&self) -> Option<&str> {
        let simple = self.destination == Destination::Connect && self.mode == RequestMode::NoCors;
        let mut values = self.headers.iter().filter(|(k, v)| k.eq_ignore_ascii_case("accept") && (!simple || is_safelisted_header(k, v)));
        let value = values.next().map_or(self.accept, |(_, v)| v.as_str());
        values.next().is_none().then_some(value)
    }

    /// Whether both ask the network for the same and accept the same.
    pub(crate) fn is_like(&self, other: &SubresourceRequest) -> bool {
        let what = |r: &SubresourceRequest| (r.destination, r.detail, r.mode, r.credentials, r.referrer_policy, r.parser_inserted, r.of_sheet);
        self.url == other.url
            && what(self) == what(other)
            && self.nonce == other.nonce
            && self.integrity == other.integrity
            && self.method == other.method
            && self.accept == other.accept
            && self.headers == other.headers
            && self.body == other.body
    }
}

/// How much of a response the page may see.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tainting {
    /// Everything but `Set-Cookie`: it is from the page's own origin.
    Basic,
    /// Body, status and the headers that the server exposes.
    Cors,
    /// Nothing.
    Opaque,
}

/// A response that passed all checks.
#[derive(Clone, Debug)]
pub struct SubresourceResponse {
    response: Response,
    /// What script may see of it.
    pub tainting: Tainting,
    /// Whether there was a redirect on the way.
    pub redirected: bool,
    exposed: Vec<String>,
}

impl SubresourceResponse {
    /// Size of the body.
    pub(crate) fn body_len(&self) -> usize {
        self.response.body.len()
    }

    pub(crate) fn status(&self) -> u16 {
        self.response.status
    }

    /// Says that there was an answer, and nothing else about it.
    pub(crate) fn hollow(status: u16) -> SubresourceResponse {
        let response = Response { status, headers: Vec::new(), body: Vec::new(), final_url: String::new(), mime: String::new(), charset: None };
        SubresourceResponse { response, tainting: Tainting::Opaque, redirected: false, exposed: Vec::new() }
    }

    /// Where it came from after redirects. Not for script either.
    pub(crate) fn final_url(&self) -> &str {
        &self.response.final_url
    }

    /// The whole response, for the engine's own use (drawing, running). Must
    /// not be handed to script; that is what [`filtered`](Self::filtered) is for.
    pub fn into_internal(self) -> Response {
        self.response
    }

    /// The response as script may see it.
    pub fn filtered(self) -> Response {
        let mut r = self.response;
        match self.tainting {
            Tainting::Opaque => Response {
                status: 0,
                headers: Vec::new(),
                body: Vec::new(),
                final_url: String::new(),
                mime: String::new(),
                charset: None,
            },
            tainting => {
                r.headers.retain(|(name, _)| {
                    let name = name.to_ascii_lowercase();
                    !matches!(name.as_str(), "set-cookie" | "set-cookie2")
                        && (tainting == Tainting::Basic
                            || is_safelisted_response_header(&name)
                            || self.exposed.iter().any(|e| *e == name || e == "*"))
                });
                r
            }
        }
    }
}

fn is_safelisted_response_header(name: &str) -> bool {
    matches!(
        name,
        "cache-control" | "content-language" | "content-length" | "content-type" | "expires" | "last-modified" | "pragma"
    )
}

/// Opens a connection that the page will probably need. As for its requests,
/// the address must not be less public than the page. Nothing is sent, so there
/// are no cookies and nothing that a content security policy covers. `files`
/// is how many will be wanted from there at once.
pub(crate) fn preconnect(client: &Client, page: &PageSecurity, url: &Url, files: usize) {
    if page.is_blocked(client.profile(), url, crate::blocker::Kind::Script) {
        return;
    }
    client.preconnect_many_for(url.as_str(), files, Some(&page.cache_site()), AddressPolicy::AtLeast(page.space));
}

/// Which answers from the cache a request may get.
fn partition(page: &PageSecurity, cors_for: Option<&str>, include: bool) -> String {
    format!("{}|{}|{include}", page.cache_site(), cors_for.unwrap_or("-"))
}

impl PageSecurity {
    /// The one of the first request for something that is on the web.
    pub(super) fn partition_of(&self, request: &SubresourceRequest) -> String {
        let same = self.origin.is_origin_of(&request.url);
        let origin = self.origin.to_string();
        let include = request.credentials == Credentials::Include || request.credentials == Credentials::SameOrigin && same;
        let cors = request.mode == RequestMode::Cors && !same;
        partition(self, cors.then_some(origin.as_str()), include)
    }
}

pub(super) enum Failure {
    /// A rule forbids it.
    Refused(String),
    /// The response MIME type cannot be used for this destination.
    Mime(String),
    /// The network's fault.
    Network(String),
}

impl From<NetError> for Failure {
    fn from(e: NetError) -> Failure {
        match e {
            NetError::Blocked(_) => Failure::Refused(e.to_string()),
            _ => Failure::Network(e.to_string()),
        }
    }
}

fn refuse<T>(why: impl Into<String>) -> Result<T, Failure> {
    Err(Failure::Refused(why.into()))
}

/// Fetches a resource for a page. The error says why it cannot be used; script
/// must be told no more than that there was one.
pub fn fetch_subresource(
    client: &Client,
    page: &PageSecurity,
    request: &SubresourceRequest,
    timeout: Duration,
    max_bytes: usize,
) -> Result<SubresourceResponse, String> {
    run(client, page, request, timeout, max_bytes, None, None).map_err(|failure| failure.tell(page, request))
}

/// How an answer is taken that is used while it arrives.
#[derive(Clone, Debug, Default)]
pub(crate) struct Carriage {
    /// Ends the request, also while nothing arrives.
    pub cancel: CancelHandle,
    /// Whether the server may be silent for as long as it likes once it has
    /// begun to answer.
    pub patient: bool,
    /// Nobody waits for the answer.
    pub unhurried: bool,
}

/// A part of a response that passed all checks.
pub(crate) enum Part<'a> {
    /// The response, with the first part of its body or none.
    Head(SubresourceResponse),
    /// The next bytes.
    Data(&'a [u8]),
}

/// The same as [`fetch_subresource`] for a response that is used while it
/// arrives. If its integrity has to be checked, it comes in one piece. `false`
/// from `sink` ends the request.
pub(crate) fn stream_subresource(
    client: &Client,
    page: &PageSecurity,
    request: &SubresourceRequest,
    (timeout, max_bytes): (Duration, usize),
    how: &Carriage,
    sink: &mut dyn FnMut(Part) -> bool,
) -> Result<(), String> {
    run(client, page, request, timeout, max_bytes, Some((how, sink)), None).map(drop).map_err(|failure| failure.tell(page, request))
}

impl Failure {
    /// Notes for the developer what a rule has forbidden.
    fn tell(self, page: &PageSecurity, request: &SubresourceRequest) -> String {
        match self {
            Failure::Refused(why) | Failure::Mime(why) => {
                page.warn(format!("{}: {why}", short(request.url.as_str())));
                why
            }
            Failure::Network(why) => why,
        }
    }
}

fn run(
    client: &Client,
    page: &PageSecurity,
    request: &SubresourceRequest,
    timeout: Duration,
    max_bytes: usize,
    sink: Option<(&Carriage, &mut dyn FnMut(Part) -> bool)>,
    // What script has asked for, if another process has read it from there, and whether a
    // service worker may answer it.
    told: Option<(FetchOptions, bool)>,
) -> Result<SubresourceResponse, Failure> {
    let (how, sink) = sink.unzip();
    let deadline = Instant::now() + timeout;
    let mut request = request.clone();
    // A service worker is not asked for what is for service workers.
    let ours = told.as_ref().is_none_or(|(_, ours)| *ours);
    // What a page process wants was looked for in its own process.
    let here = told.is_none();
    let (id, options) = match told {
        Some((options, _)) => (None, Some(options)),
        None => page.complete_request(&mut request).unzip(),
    };
    let options: FetchOptions = options.unwrap_or_default();
    let call = Call { client, page, request: &request, options: &options, id, ours, deadline, limits: (timeout, max_bytes) };
    if !here {
        return ask(&call, how, sink);
    }
    if let Some(number) = request.preload {
        return page.preloads().fill(number, &request, deadline, || ask(&call, how, sink));
    }
    match page.preloads().claim(page, &request, &options, deadline, how.map(|how| &how.cancel)) {
        Claim::None => ask(&call, how, sink),
        Claim::Lent(number) => {
            let result = ask(&call, how, sink);
            let cancelled = how.is_some_and(|how| how.cancel.is_cancelled());
            page.preloads().give_back(number, result.as_ref().ok().map(|r| r.status()), cancelled);
            result
        }
        Claim::Here(kept) => {
            // The rules for the request itself, as if it was sent now. Where a redirect has led
            // was judged by the same policies, see `claim`.
            let mut url = request.url.clone();
            upgrade(client, page, &mut url, request.destination)?;
            page.check_url(request.destination.csp(), &url, subject_of(&request, None)).map_err(Failure::Refused)?;
            if kept.body_len() > max_bytes {
                return Err(Failure::Network(format!("response larger than {max_bytes} bytes")));
            }
            complete(page, &request, id, *kept, false, sink)
        }
    }
}

/// A request with all that is known about it.
struct Call<'a> {
    client: &'a Client,
    page: &'a PageSecurity,
    request: &'a SubresourceRequest,
    options: &'a FetchOptions,
    /// Its number if script has made it.
    id: Option<u32>,
    /// Whether a service worker may answer it.
    ours: bool,
    deadline: Instant,
    limits: (Duration, usize),
}

/// What the policies are asked about.
fn subject_of<'a>(request: &'a SubresourceRequest, redirected_from: Option<&'a Url>) -> CspSubject<'a> {
    CspSubject {
        nonce: &request.nonce,
        integrity: request.integrity.first().map_or("", String::as_str),
        parser_inserted: request.parser_inserted,
        redirected_from,
        of_sheet: request.of_sheet,
    }
}

/// Asks the network, or the browser if that has it.
fn ask(call: &Call, how: Option<&Carriage>, mut sink: Option<&mut dyn FnMut(Part) -> bool>) -> Result<SubresourceResponse, Failure> {
    let Call { client, page, request, options, id, ours, deadline, limits: (timeout, max_bytes) } = *call;
    let own = &page.origin;
    if broker::installed() && matches!(request.url.scheme(), "http" | "https") {
        return broker::through(client, page, request, options, id, (timeout, max_bytes), how, sink);
    }
    let cache_mode = match options.cache {
        FetchCache::Default => page.cache_mode(),
        FetchCache::NoStore => CacheMode::NoStore,
        FetchCache::Reload => CacheMode::Reload,
        FetchCache::NoCache => CacheMode::NoCache,
        FetchCache::ForceCache => CacheMode::ForceCache,
        FetchCache::OnlyIfCached if request.mode != RequestMode::SameOrigin => {
            return refuse("only-if-cached needs the mode same-origin");
        }
        FetchCache::OnlyIfCached => CacheMode::OnlyIfCached,
    };
    let mut url = request.url.clone();
    let mut method = request.method.clone();
    if ["CONNECT", "TRACE", "TRACK"].iter().any(|m| method.eq_ignore_ascii_case(m)) {
        return refuse("the method is not allowed");
    }
    let connect = request.destination == Destination::Connect;
    if connect && request.mode == RequestMode::NoCors && !matches!(method.as_str(), "GET" | "HEAD" | "POST") {
        return refuse("the method needs CORS");
    }
    let mut body = request.body.clone();
    let mut upload = request.upload.clone();
    let mut headers: Vec<(String, String)> =
        request.headers.iter().filter(|(k, v)| !is_forbidden(k, v)).cloned().collect();
    if connect && request.mode == RequestMode::NoCors {
        headers.retain(|(k, v)| !k.eq_ignore_ascii_case("range") && is_safelisted_header(k, v));
    }
    // `None` for no referrer at all.
    let mut referrer = match options.referrer.as_deref() {
        None => Some(page.url.clone()),
        // Script can only name URLs of its own origin.
        Some(url) => Url::parse(url).ok().filter(|u| own.is_origin_of(u)),
    };
    let mut referrer_policy = request.referrer_policy.unwrap_or(page.referrer_policy);
    let mut tainting = Tainting::Basic;
    let mut tainted_origin = false;
    let mut site = super::metadata::Site::SameOrigin;
    let mut cross_site = false;
    let mut redirects = 0;
    let began = Instant::now();
    let own_name = own.to_string();
    // Whether every answer so far lets the page see its times.
    let timed = Cell::new(true);

    let asked = url.clone();
    let mut unfollowed = false;
    let mut seen = page.begin_request(client.profile(), &url, request.destination.kind(how.is_some_and(|how| how.unhurried)), &method);
    let (response, exposed) = loop {
        // A file of an extension is for its own pages, and for those of others that it names.
        let lent = is_of_extension(&url) && !own.is_origin_of(&url);
        if lent && (redirects > 0 || !is_lent(client, page, &url)) {
            return refuse("the extension does not let this page have the file");
        }
        // Asked for each address that a redirect leads to: only what is allowed counts as its own.
        let granted = is_granted(client, page, request, &url);
        if granted {
            url = client.profile().hsts_upgrade(&url).unwrap_or(url);
        } else {
            upgrade(client, page, &mut url, request.destination)?;
        }
        let subject = subject_of(request, (redirects > 0).then_some(&asked));
        page.check_url(request.destination.csp(), &url, subject).map_err(Failure::Refused)?;
        let last = how.is_some_and(|how| how.unhurried);
        page.check_blocker(client.profile(), &url, request.destination.kind(last)).map_err(Failure::Refused)?;

        match url.scheme() {
            "data" => {}
            "file" => {
                // A page in a file may show others next to it, but not read them.
                if !page.local || own.is_opaque() && page.url.scheme() != "file" || request.mode != RequestMode::NoCors || connect {
                    return refuse("files cannot be read from here");
                }
                // The player may decode the file, but Web Audio must not expose its samples.
                if request.destination == Destination::Media {
                    tainting = Tainting::Opaque;
                }
            }
            "http" | "https" => {
                if page.local && connect {
                    return refuse("scripts of a local file may not use the network");
                }
                let same = own.is_origin_of(&url);
                if !same && has_credentials(&url) {
                    return refuse("the URL contains a user name or password");
                }
                if !((same || granted || lent) && tainting == Tainting::Basic) {
                    tainting = match request.mode {
                        RequestMode::SameOrigin => return refuse("the resource is on another origin"),
                        RequestMode::NoCors => Tainting::Opaque,
                        RequestMode::Cors => Tainting::Cors,
                    };
                }
            }
            _ => return refuse("the URL is not allowed"),
        }

        referrer = referrer.filter(|_| !page.is_of_extension()).and_then(|r| referrer_policy.reduce(r, &url));
        // A service worker gets a body as a whole, and none that is longer than it takes.
        let long = upload.as_ref().filter(|_| ours && redirects == 0);
        let may_ask = long.is_none_or(|u| crate::service::may_answer(page, u.len()));
        if ours && redirects == 0 && may_ask {
            let whole = long.map(Upload::whole).transpose().map_err(Failure::Network)?;
            let body = whole.as_deref().unwrap_or(&body);
            let asked = Asked {
                request, options, url: &url, method: &method, headers: &headers, body, until: deadline,
                referrer: referrer.as_ref(), cancel: how.map(|how| &how.cancel),
            };
            if let Some(reply) = crate::service::ask(page, &asked).map_err(Failure::Network)? {
                seen.ends(200);
                return served::check(page, request, id, reply, &url, max_bytes, sink);
            }
        }

        let left = deadline.saturating_duration_since(Instant::now());
        let mut req = Request::get(url.as_str());
        req.timeout = Some(left);
        req.max_response_bytes = Some(max_bytes);
        if matches!(url.scheme(), "data" | "file") {
            break (client.fetch(&req)?, Vec::new());
        }

        let origin = if tainted_origin { "null".to_owned() } else { own.to_string() };
        let include = match request.credentials {
            Credentials::Omit => false,
            Credentials::SameOrigin => tainting == Tainting::Basic && own.is_origin_of(&url),
            Credentials::Include => true,
        };
        // For a server that the user has let an extension read, it asks like the user himself.
        cross_site |= !granted && !own.same_site(&Origin::of(&url));
        let referer = referrer.as_ref().map(Url::as_str);
        let cors = tainting == Tainting::Cors;
        if cors {
            let call = Preflight { url: &url, origin: &origin, method: &method, headers: &headers, include };
            call.ensure(client, page, referer, left)?;
        }

        req.method.clone_from(&method);
        req.headers.clone_from(&headers);
        site.visit(own, &url);
        // The worker still fetches under its own CORS and credential rules.
        // Navigation redirects are manual and return to fetch_document.
        let navigation = request.navigation.filter(|_| redirects == 0 && url == request.url);
        if let Some(nav) = navigation {
            nav.apply(&mut req, &url);
        } else {
            site.resource(&mut req, &url, request);
        }
        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("accept")) {
            req.headers.push(("Accept".into(), request.accept.into()));
        }
        if cors || !matches!(method.as_str(), "GET" | "HEAD") {
            req.headers.push(("Origin".into(), origin.clone()));
        }
        req.headers.extend(referer.map(|r| ("Referer".into(), r.to_owned())));
        // Ranges count the bytes of the file, not of a packed form of it.
        if request.destination == Destination::Media {
            req.headers.push(("Accept-Encoding".into(), "identity".into()));
        }
        req.body.clone_from(&body);
        req.body_stream = upload.as_ref().map(Upload::body);
        req.redirects = RedirectMode::Manual;
        req.login = seen.login();
        req.cookies = match (include, cross_site) {
            (false, _) => RequestCookies::Omit,
            (true, false) => RequestCookies::Send(CookieContext::SameSite),
            (true, true) => RequestCookies::Send(CookieContext::CrossSiteSubresource),
        };
        // Only narrow a credentialed same-site worker fetch. Omission and
        // third-party partitions still take precedence over the navigation.
        if let Some(nav) = navigation.filter(|_| include && !cross_site) {
            nav.apply_cookies(&mut req);
        }
        if let Some(third) = page.partition() {
            third.apply(&mut req);
        }
        // The server of a password manager may be at home.
        req.addresses = if granted { AddressPolicy::Any } else { AddressPolicy::AtLeast(page.space) };
        // A copy fetched for one site, origin or credentials mode is not for another.
        let mut partition = partition(page, cors.then_some(origin.as_str()), include);
        if navigation.is_some() {
            // A cached response obtained with Strict cookies must not serve
            // a cross-site navigation, even without Vary: Cookie.
            partition.push_str(match req.cookies {
                RequestCookies::Send(CookieContext::SameSite) => "|navigation|same-site",
                RequestCookies::Send(CookieContext::CrossSiteNavigation) => "|navigation|lax",
                RequestCookies::Send(CookieContext::CrossSiteSubresource) => "|navigation|restricted",
                RequestCookies::Omit => "|navigation|omit",
            });
        }
        req.cache_partition = Some(partition.clone());
        // Nobody finds what is kept for an origin that ends with the page.
        req.disk_cache = !own.is_opaque();
        req.cache_mode = cache_mode;
        req.priority = request.destination.priority();
        if let Some(how) = how {
            req.cancel = Some(how.cancel.clone());
            if how.patient {
                req.idle_timeout = IdleTimeout::Never;
            }
            if how.unhurried {
                req.priority = Priority::Low;
            }
        }

        // Decides by the status and the headers.
        let judge = |response: &Response| {
            answers_for(response, &url)?;
            timed.set(timed.get() && allows_timing(response, own, &own_name));
            if cors {
                cors_check(response, &origin, include).map_err(Failure::Refused)?;
            } else if tainting == Tainting::Opaque {
                resource_policy_check(response, own, &url).map_err(Failure::Refused)?;
            }
            let Some(next) = redirect_target(response.status, response.header("location"), &url) else {
                let mut exposed = Vec::new();
                if cors {
                    exposed = tokens(response, "access-control-expose-headers").unwrap_or_default();
                    exposed.iter_mut().for_each(|e| e.make_ascii_lowercase());
                    // With credentials the star is only a name.
                    exposed.retain(|e| e != "*" || request.credentials != Credentials::Include);
                }
                return Ok(Verdict::Last { exposed, unfollowed: false });
            };
            match options.redirect {
                FetchRedirect::Follow => Ok(Verdict::Leads(next)),
                FetchRedirect::Error => refuse("redirected, which the request does not allow"),
                FetchRedirect::Manual => Ok(Verdict::Last { exposed: Vec::new(), unfollowed: true }),
            }
        };
        let (response, verdict) = match sink.as_deref_mut().filter(|_| !checks_integrity(request)) {
            None => {
                let plain = redirects == 0 && method == "GET" && request.headers.is_empty();
                let early = plain.then(|| page.ahead().take(url.as_str(), &partition, page, request, left)).flatten();
                let response = match early {
                    Some(response) => response,
                    None => {
                        let done = client.fetch_detailed(&req)?;
                        if !request.unseen && redirect_target(done.response.status, done.response.header("location"), &url).is_none() {
                            let timed = timed.get() && allows_timing(&done.response, own, &own_name);
                            page.note_timing(request.url.as_str(), request.destination, began, &done, timed);
                        }
                        done.response
                    }
                };
                let verdict = judge(&response)?;
                (response, verdict)
            }
            Some(sink) => {
                let sink = RefCell::new(sink);
                let (verdict, passes) = (Cell::new(None), Cell::new(false));
                let on_head = |head: &Response, _| {
                    let judged = judge(head).and_then(|v| {
                        let Verdict::Last { exposed, unfollowed } = &v else { return Ok(v) };
                        if (200..300).contains(&head.status) {
                            type_check(head, request.destination).map_err(Failure::Mime)?;
                        }
                        let tainting = if *unfollowed { Tainting::Opaque } else { tainting };
                        let first = SubresourceResponse {
                            response: head.clone(),
                            tainting,
                            redirected: redirects > 0,
                            exposed: exposed.clone(),
                        };
                        page.note_response(request.destination, id, &first, &first.response.final_url, *unfollowed);
                        passes.set((sink.borrow_mut())(Part::Head(first)));
                        Ok(v)
                    });
                    let go_on = passes.get() || matches!(judged, Ok(Verdict::Leads(_)));
                    verdict.set(Some(judged));
                    go_on
                };
                let on_data = |data: &[u8]| !passes.get() || (sink.borrow_mut())(Part::Data(data));
                let end = client.fetch_streaming(&req, on_head, on_data);
                match (verdict.take(), end) {
                    (Some(Err(refused)), _) => return Err(refused),
                    (_, Err(e)) => return Err(e.into()),
                    (None, _) => return Err(Failure::Network("there was no answer".into())),
                    (Some(Ok(Verdict::Last { exposed, .. })), Ok(end)) => {
                        // All of it was passed on.
                        if !request.unseen {
                            page.note_timing(request.url.as_str(), request.destination, began, &end, timed.get());
                        }
                        seen.ends(end.response.status);
                        return Ok(SubresourceResponse { response: end.response, tainting, redirected: redirects > 0, exposed });
                    }
                    (Some(Ok(v)), Ok(end)) => (end.response, v),
                }
            }
        };
        let next = match verdict {
            Verdict::Leads(next) => next,
            Verdict::Last { exposed, unfollowed: true } => {
                unfollowed = true;
                tainting = Tainting::Opaque;
                break (response, exposed);
            }
            Verdict::Last { exposed, .. } => break (response, exposed),
        };
        let mut next = next.map_err(Failure::Network)?;
        redirects += 1;
        if redirects > MAX_REDIRECTS {
            return Err(NetError::TooManyRedirects.into());
        }
        if !matches!(next.scheme(), "http" | "https") {
            return refuse(format!("redirected to a {}: URL", next.scheme()));
        }
        // What goes along is decided by where it really goes.
        if !is_granted(client, page, request, &next) {
            upgrade(client, page, &mut next, request.destination)?;
        }
        if has_credentials(&next) && (cors || (request.mode == RequestMode::Cors && !own.is_origin_of(&next))) {
            return refuse("redirected to a URL with a user name or password");
        }
        let status = response.status;
        seen.leads(&next, status);
        if (matches!(status, 301 | 302) && method == "POST")
            || (status == 303 && !matches!(method.as_str(), "GET" | "HEAD"))
        {
            method = "GET".into();
            body.clear();
            upload = None;
            headers.retain(|(k, _)| {
                let k = k.to_ascii_lowercase();
                !matches!(k.as_str(), "content-type" | "content-encoding" | "content-language" | "content-location")
            });
        }
        let here = Origin::of(&url);
        if !here.is_origin_of(&next) {
            headers.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
            tainted_origin |= here != *own;
        }
        if let Some(policy) = response.header("referrer-policy").and_then(ReferrerPolicy::parse) {
            referrer_policy = policy;
        }
        url = next;
    };
    seen.ends(response.status);
    let result = SubresourceResponse { response, tainting, redirected: redirects > 0, exposed };
    complete(page, request, id, result, unfollowed, sink)
}

/// Whether the user has let the extension whose page this is read what is at `url`. Only what script
/// asks for with `fetch` counts, and only in the browser: a page process knows of no permissions.
fn is_granted(client: &Client, page: &PageSecurity, request: &SubresourceRequest, url: &Url) -> bool {
    request.destination == Destination::Connect
        && request.mode == RequestMode::Cors
        && page.is_of_extension()
        && matches!(url.scheme(), "http" | "https")
        && client.reaches(&page.origin.to_string(), url.as_str())
}

/// Whether a file of an extension is for this page, which has another origin: the extension names
/// it, or it is one of its own that a sandbox has taken the origin from.
fn is_lent(client: &Client, page: &PageSecurity, url: &Url) -> bool {
    is_of_extension(&page.url) && page.url.host_str() == url.host_str() || client.lends(&page.origin.to_string(), url.as_str())
}

/// The checks of an answer that is here as a whole, before anybody gets it.
fn complete(
    page: &PageSecurity,
    request: &SubresourceRequest,
    id: Option<u32>,
    result: SubresourceResponse,
    unfollowed: bool,
    sink: Option<&mut dyn FnMut(Part) -> bool>,
) -> Result<SubresourceResponse, Failure> {
    let (response, tainting) = (&result.response, result.tainting);
    // Other statuses are errors for the caller anyway.
    if (200..300).contains(&response.status) {
        type_check(response, request.destination).map_err(Failure::Mime)?;
        for integrity in request.integrity.iter().filter(|i| !parse_integrity(i).is_empty()) {
            if tainting == Tainting::Opaque {
                return refuse("integrity can only be checked with CORS; the element needs a crossorigin attribute");
            }
            if !integrity_matches(integrity, &response.body) {
                return refuse("the content does not match the integrity attribute");
            }
        }
    }
    page.note_response(request.destination, id, &result, &result.response.final_url, unfollowed);
    if let Some(sink) = sink {
        sink(Part::Head(result.clone()));
    }
    Ok(result)
}

/// What the head of a response means.
enum Verdict {
    /// A redirect to be followed.
    Leads(Result<Url, String>),
    Last { exposed: Vec<String>, unfollowed: bool },
}

/// Whether nothing of the body may be used before all of it was looked at.
fn checks_integrity(request: &SubresourceRequest) -> bool {
    request.integrity.iter().any(|i| !parse_integrity(i).is_empty())
}

fn has_credentials(url: &Url) -> bool {
    !url.username().is_empty() || url.password().is_some()
}

/// Mixed Content: on a secure page, images and media are fetched over https instead, and
/// everything else that is not secure is refused. With
/// `upgrade-insecure-requests` all of it is upgraded.
///
/// What remains goes over https too if the host has asked for that (HSTS), and from
/// here on counts as what it is then: of another origin than an insecure page.
/// Mixed content is judged before that, as in the Fetch standard, so that a
/// secure page cannot find out which hosts have asked.
fn upgrade(client: &Client, page: &PageSecurity, url: &mut Url, destination: Destination) -> Result<(), Failure> {
    if url.scheme() != "http" {
        return Ok(());
    }
    let mixed = page.is_secure() && !is_trustworthy(url);
    let named = url.domain().is_some();
    if page.upgrades_requests() && !is_trustworthy(url) || (mixed && named && matches!(destination, Destination::Image | Destination::Media)) {
        if url.set_scheme("https").is_err() {
            return refuse("mixed content: the page is secure, the resource is not");
        }
        page.warn(format!("{}: fetched over https instead of http", short(url.as_str())));
    } else if mixed && destination == Destination::Connect && page.is_of_extension() && broker::installed() {
        // The browser knows what the extension may read, and refuses the rest.
    } else if mixed {
        return refuse("mixed content: the page is secure, the resource is not");
    } else if let Some(secure) = client.profile().hsts_upgrade(url) {
        *url = secure;
    }
    Ok(())
}

/// Refuses an answer over https to a request that was judged as one over http:
/// the client has just learned that the host wants that.
fn answers_for(response: &Response, url: &Url) -> Result<(), Failure> {
    if url.scheme() == "http" && response.final_url.starts_with("https:") {
        return refuse("the host is only to be asked over https");
    }
    Ok(())
}

/// All values of a header as one; `None` if it is missing.
fn combined(response: &Response, name: &str) -> Option<String> {
    let values: Vec<&str> =
        response.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim()).collect();
    (!values.is_empty()).then(|| values.join(", "))
}

/// A comma-separated list of tokens. `None` if the header is malformed.
fn tokens(response: &Response, name: &str) -> Option<Vec<String>> {
    let Some(value) = combined(response, name) else { return Some(Vec::new()) };
    let items = value.split(',').map(str::trim).filter(|t| !t.is_empty());
    items.map(|t| t.bytes().all(is_token_byte).then(|| t.to_owned())).collect()
}

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

/// The CORS check.
fn cors_check(response: &Response, origin: &str, include: bool) -> Result<(), String> {
    let Some(allowed) = combined(response, "access-control-allow-origin") else {
        return Err("CORS: the server does not allow it (no Access-Control-Allow-Origin)".into());
    };
    if allowed == "*" && !include {
        return Ok(());
    }
    if allowed != origin {
        return Err(format!("CORS: the server allows '{}', not '{origin}'", short(&allowed)));
    }
    if include && combined(response, "access-control-allow-credentials").as_deref() != Some("true") {
        return Err("CORS: the server does not allow credentials".into());
    }
    Ok(())
}

/// `Cross-Origin-Resource-Policy`, for responses the page did not have to be allowed to read.
fn resource_policy_check(response: &Response, own: &Origin, url: &Url) -> Result<(), String> {
    let ok = match combined(response, "cross-origin-resource-policy").as_deref() {
        Some("same-origin") => own.is_origin_of(url),
        Some("same-site") => {
            let secure = matches!(own, Origin::Tuple { scheme, .. } if scheme == "https");
            own.same_site_any_scheme(&Origin::of(url)) && (secure || url.scheme() != "https")
        }
        _ => true,
    };
    ok.then_some(()).ok_or_else(|| "refused by the server's Cross-Origin-Resource-Policy".into())
}

/// Refuses scripts and style sheets that say they are something else.
fn type_check(response: &Response, destination: Destination) -> Result<(), String> {
    let declared = declared_type(&response.headers);
    let kind = declared.as_deref().unwrap_or("");
    let nosniff = combined(response, "x-content-type-options")
        .is_some_and(|v| v.split(',').next().is_some_and(|v| v.trim().eq_ignore_ascii_case("nosniff")));
    let bad = match destination {
        // Files have the type their name suggests, or none.
        Destination::Module | Destination::AudioWorklet | Destination::WorkerImport => !is_javascript(kind),
        Destination::Worker => !is_javascript(kind) && response.final_url.starts_with("http"),
        Destination::Script => {
            let never = ["image/", "audio/", "video/"].iter().any(|p| kind.starts_with(p)) || kind == "text/csv";
            never || (nosniff && !is_javascript(kind))
        }
        Destination::Style => nosniff && kind != "text/css",
        Destination::Image | Destination::Media | Destination::Font | Destination::Object | Destination::Connect => false,
    };
    if !bad {
        return Ok(());
    }
    let what = if destination == Destination::Style { "style sheet" } else { "script" };
    let kind = if kind.is_empty() { "no type" } else { kind };
    Err(format!("not a {what} ({kind}{})", if nosniff { ", nosniff" } else { "" }))
}

pub(crate) fn is_javascript(mime: &str) -> bool {
    matches!(
        mime,
        "text/javascript"
            | "application/javascript"
            | "application/x-javascript"
            | "text/ecmascript"
            | "application/ecmascript"
            | "application/x-ecmascript"
            | "text/x-javascript"
            | "text/x-ecmascript"
            | "text/jscript"
            | "text/livescript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
    )
}

/// Headers script may not set ("forbidden request-header").
fn is_forbidden(name: &str, value: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let overrides = matches!(name.as_str(), "x-http-method" | "x-http-method-override" | "x-method-override");
    matches!(
        name.as_str(),
        "accept-charset"
            | "accept-encoding"
            | "access-control-request-headers"
            | "access-control-request-method"
            | "access-control-request-private-network"
            | "connection"
            | "content-length"
            | "cookie"
            | "cookie2"
            | "date"
            | "dnt"
            | "expect"
            | "host"
            | "keep-alive"
            | "origin"
            | "referer"
            | "set-cookie"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "via"
    ) || name.starts_with("proxy-")
        || name.starts_with("sec-")
        || (overrides
            && value.split(',').any(|m| {
                let m = m.trim();
                ["connect", "trace", "track"].iter().any(|bad| m.eq_ignore_ascii_case(bad))
            }))
}

/// Whether a header may go to another origin without asking first.
fn is_safelisted_header(name: &str, value: &str) -> bool {
    let unsafe_byte = |b: u8| (b < 0x20 && b != b'\t') || b"\"():<>?@[\\]{}\x7f".contains(&b);
    if value.len() > 128 {
        return false;
    }
    match name.to_ascii_lowercase().as_str() {
        "accept" => !value.bytes().any(unsafe_byte),
        "accept-language" | "content-language" => {
            value.bytes().all(|b| b.is_ascii_alphanumeric() || b" *,-.;=".contains(&b))
        }
        "content-type" => {
            let essence = value.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            !value.bytes().any(unsafe_byte)
                && matches!(
                    essence.as_str(),
                    "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
                )
        }
        "range" => value.strip_prefix("bytes=").and_then(|r| r.split_once('-')).is_some_and(|(from, to)| {
            let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
            !from.is_empty() && digits(from) && digits(to)
        }),
        _ => false,
    }
}

/// Lower-case names of the headers that need a preflight, sorted.
fn unsafe_headers(headers: &[(String, String)]) -> Vec<String> {
    let (safe, other): (Vec<_>, Vec<_>) = headers.iter().partition(|(k, v)| is_safelisted_header(k, v));
    let mut names: Vec<String> = other.iter().map(|(k, _)| k.to_ascii_lowercase()).collect();
    if safe.iter().map(|(_, v)| v.len()).sum::<usize>() > 1024 {
        names.extend(safe.iter().map(|(k, _)| k.to_ascii_lowercase()));
    }
    names.sort_unstable();
    names.dedup();
    names
}

/// What servers have said about requests with side effects, by origin, URL and
/// credentials mode.
pub(super) type Preflights = HashMap<(String, String, bool), Grant>;

/// The answer to a preflight.
#[derive(Clone, Debug)]
pub(super) struct Grant {
    until: Instant,
    methods: Vec<String>,
    headers: Vec<String>,
}

impl Grant {
    fn covers(&self, method: &str, names: &[String], include: bool) -> Result<(), String> {
        let star = |list: &[String]| !include && list.iter().any(|x| x == "*");
        let method_ok = matches!(method, "GET" | "HEAD" | "POST")
            || self.methods.iter().any(|m| m == method)
            || star(&self.methods);
        if !method_ok {
            return Err(format!("CORS: the server does not allow the method {method}"));
        }
        for name in names {
            let listed = self.headers.iter().any(|h| h.eq_ignore_ascii_case(name));
            if !listed && (name == "authorization" || !star(&self.headers)) {
                return Err(format!("CORS: the server does not allow the header '{name}'"));
            }
        }
        Ok(())
    }
}

/// A cross-origin request that may need to be announced.
struct Preflight<'a> {
    url: &'a Url,
    origin: &'a str,
    method: &'a str,
    headers: &'a [(String, String)],
    include: bool,
}

impl Preflight<'_> {
    fn ensure(
        &self,
        client: &Client,
        page: &PageSecurity,
        referer: Option<&str>,
        timeout: Duration,
    ) -> Result<(), Failure> {
        let names = unsafe_headers(self.headers);
        if names.is_empty() && matches!(self.method, "GET" | "HEAD" | "POST") {
            return Ok(());
        }
        let key = (self.origin.to_owned(), self.url.to_string(), self.include);
        let known = page.preflights().get(&key).cloned();
        if known.is_some_and(|g| g.until > Instant::now() && g.covers(self.method, &names, self.include).is_ok()) {
            return Ok(());
        }
        let mut req = Request::get(self.url.as_str());
        req.method = "OPTIONS".into();
        req.timeout = Some(timeout);
        req.max_response_bytes = Some(1 << 20);
        req.redirects = RedirectMode::Manual;
        req.cookies = RequestCookies::Omit;
        req.addresses = AddressPolicy::AtLeast(page.space);
        let mut header = |name: &str, value: &str| req.headers.push((name.into(), value.into()));
        header("Accept", "*/*");
        header("Origin", self.origin);
        header("Access-Control-Request-Method", self.method);
        if !names.is_empty() {
            header("Access-Control-Request-Headers", &names.join(","));
        }
        if let Some(r) = referer {
            header("Referer", r);
        }
        let response = client.fetch(&req)?;
        answers_for(&response, self.url)?;
        cors_check(&response, self.origin, self.include).map_err(|e| Failure::Refused(format!("preflight: {e}")))?;
        if !(200..300).contains(&response.status) {
            return refuse(format!("preflight: CORS: HTTP {}", response.status));
        }
        let list = |name| tokens(&response, name).ok_or_else(|| Failure::Refused(format!("preflight: malformed {name}")));
        let secs = combined(&response, "access-control-max-age").and_then(|v| v.parse::<u64>().ok());
        let secs = secs.unwrap_or(PREFLIGHT_SECS.0).min(PREFLIGHT_SECS.1);
        let grant = Grant {
            until: Instant::now() + Duration::from_secs(secs),
            methods: list("access-control-allow-methods")?,
            headers: list("access-control-allow-headers")?,
        };
        grant.covers(self.method, &names, self.include).map_err(|e| Failure::Refused(format!("preflight: {e}")))?;
        let mut cache = page.preflights();
        if cache.len() >= MAX_PREFLIGHTS {
            cache.clear();
        }
        cache.insert(key, grant);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_that_want_https() {
        let url = |s: &str| Url::parse(s).unwrap();
        let client = Client::new(lean_net::ClientConfig::default());
        client.profile().hsts_note(&url("https://a.test/"), "max-age=100");
        // page, policy, destination, URL, what becomes of it
        let cases = [
            ("http://a.test/", "", Destination::Connect, "http://a.test/x", Some("https://a.test/x")),
            ("http://a.test/", "", Destination::Connect, "http://b.test/x", Some("http://b.test/x")),
            // As if nobody knew the host.
            ("https://c.test/", "", Destination::Connect, "http://a.test/x", None),
            ("https://c.test/", "", Destination::Image, "http://a.test/x", Some("https://a.test/x")),
            ("https://c.test/", "upgrade-insecure-requests", Destination::Connect, "http://b.test/x", Some("https://b.test/x")),
        ];
        for (page, policy, destination, to, want) in cases {
            let headers = [("content-security-policy".to_owned(), policy.to_owned())];
            let page = PageSecurity::new(&url(page), &headers, None);
            let mut to = url(to);
            let got = upgrade(&client, &page, &mut to, destination).ok().map(|()| to.to_string());
            assert_eq!(got.as_deref(), want);
        }
        let from = |s: &str| Response { status: 200, headers: vec![], body: vec![], final_url: s.into(), mime: String::new(), charset: None };
        assert!(answers_for(&from("https://a.test/"), &url("http://a.test/")).is_err());
        assert!(answers_for(&from("http://a.test/"), &url("http://a.test/")).is_ok());
        assert!(answers_for(&from("https://a.test/"), &url("https://a.test/")).is_ok());
    }

    #[test]
    fn header_rules() {
        let long = "x".repeat(129);
        // name, value, forbidden, safelisted
        let cases = [
            ("Cookie", "a=1", true, false),
            ("Sec-Fetch-Site", "none", true, false),
            ("Proxy-X", "1", true, false),
            ("X-HTTP-Method-Override", "GET, trace", true, false),
            ("X-HTTP-Method-Override", "PUT", false, false),
            ("Accept", "text/html", false, true),
            ("Accept", "text/{html}", false, false),
            ("Accept", long.as_str(), false, false),
            ("Accept-Language", "de, en;q=0.5", false, true),
            ("Accept-Language", "de/x", false, false),
            ("Content-Type", "Text/Plain; charset=utf-8", false, true),
            ("Content-Type", "application/json", false, false),
            ("Range", "bytes=0-10", false, true),
            ("Range", "bytes=-10", false, false),
            ("Authorization", "x", false, false),
            ("X-Own", "", false, false),
        ];
        for (name, value, forbidden, safe) in cases {
            assert_eq!(is_forbidden(name, value), forbidden, "{name}: {value}");
            assert_eq!(is_safelisted_header(name, value), safe, "{name}: {value}");
        }
        let many: Vec<_> = (0..9).map(|_| ("Accept".to_owned(), "x".repeat(120))).collect();
        assert_eq!(unsafe_headers(&many), ["accept"]);
    }

    #[test]
    fn grants() {
        let grant = |methods: &str, headers: &str| Grant {
            until: Instant::now(),
            methods: methods.split(' ').map(str::to_owned).collect(),
            headers: headers.split(' ').map(str::to_owned).collect(),
        };
        // methods, headers, method, unsafe headers, with credentials, allowed
        let cases = [
            ("PUT", "", "PUT", "", false, true),
            ("PUT", "", "DELETE", "", false, false),
            ("put", "", "PUT", "", false, false),
            ("*", "", "DELETE", "", false, true),
            ("*", "", "DELETE", "", true, false),
            ("", "X-A", "POST", "x-a", false, true),
            ("", "X-A", "POST", "x-a x-b", false, false),
            ("", "*", "GET", "x-a", false, true),
            ("", "*", "GET", "x-a", true, false),
            ("", "*", "GET", "authorization", false, false),
            ("", "* authorization", "GET", "authorization x-b", false, true),
        ];
        for (methods, headers, method, names, include, want) in cases {
            let names: Vec<String> = names.split_whitespace().map(str::to_owned).collect();
            let got = grant(methods, headers).covers(method, &names, include);
            assert_eq!(got.is_ok(), want, "{methods}|{headers} for {method} {names:?} {include}");
        }
    }

    #[test]
    fn declared_types() {
        // destination, type, nosniff, allowed
        use Destination::*;
        let cases = [
            (Script, "text/javascript", true, true),
            (Script, "TEXT/JavaScript; charset=x", true, true),
            (Script, "text/plain", false, true),
            (Script, "text/plain", true, false),
            (Script, "", false, true),
            (Script, "", true, false),
            (Script, "image/png", false, false),
            (Script, "audio/x", false, false),
            (Script, "video/mp4", false, false),
            (Script, "text/csv", false, false),
            (Module, "text/plain", false, false),
            (Module, "application/javascript", false, true),
            (Style, "text/plain", true, false),
            (Style, "text/css", true, true),
            (Image, "text/plain", true, true),
            (Connect, "image/png", true, true),
        ];
        for (destination, mime, nosniff, want) in cases {
            let mut headers = Vec::new();
            if !mime.is_empty() {
                headers.push(("Content-Type".to_owned(), mime.to_owned()));
            }
            if nosniff {
                headers.push(("X-Content-Type-Options".to_owned(), "NoSniff".to_owned()));
            }
            let r = Response {
                status: 200,
                headers,
                body: vec![],
                final_url: String::new(),
                mime: String::new(),
                charset: None,
            };
            assert_eq!(type_check(&r, destination).is_ok(), want, "{destination:?} {mime} {nosniff}");
        }
    }
}
