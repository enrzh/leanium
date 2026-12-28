//! What a document is (origin, address space) and what it allows (policies).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lean_dom::{atoms as a, Document, Namespace, NodeId};
use lean_js::ServiceNote;
use lean_net::{AddressSpace, CacheMode};
use lean_style::Url;

use super::violation::Violations;
use crate::blocker::Tally;
use crate::far::guests::FarGuest;
use crate::service::Guest;
use super::ahead::Ahead;
use super::csp::{CspSubject, CspUse, Policy};
use super::fetch::{Destination, Preflights, SubresourceRequest};
use super::frame::Framing;
use super::fullscreen::{keeps, Rights};
use super::navigate::{Confinement, FormRules, Initiator};
use super::origin::{Origin, ReferrerPolicy};
use super::preloads::Preloads;
use super::script::ScriptTables;
use super::timing::{Timings, Watch};

/// Warnings kept per page.
const MAX_WARNINGS: usize = 200;

/// The security properties of a loaded document. Everything it fetches is
/// checked against them. Clones share the warnings and the preflight cache.
#[derive(Clone, Debug)]
pub struct PageSecurity {
    pub(super) url: Url,
    pub(super) origin: Origin,
    pub(super) policies: Vec<Policy>,
    pub(super) referrer_policy: ReferrerPolicy,
    pub(super) space: AddressSpace,
    /// The page came over https, or is a local file. For a worker, what holds
    /// for the page.
    pub(super) secure: bool,
    pub(super) local: bool,
    /// The page does not hear of what is refused: it is for a worker of it, or
    /// for a frame that others have led on.
    pub(super) silent: bool,
    /// What is around the document if it is in a frame.
    pub(super) framing: Option<Arc<Framing>>,
    /// Set for a document that is in another one and has its URL here.
    pub(super) inner: Option<Arc<Inner>>,
    /// The sandbox of the tab, which is among the policies too.
    pub(super) tab: Confinement,
    /// What its headers and all around it let it do.
    pub(super) rights: Rights,
    /// Its headers let it read the clipboard, if the user does, and write to it.
    clipboard: (bool, bool),
    /// The same for hearing and seeing him.
    capture: (bool, bool),
    /// Whether it may ask for the screen.
    shares: bool,
    /// Permissions Policy for WebAuthn registration and authentication, respectively.
    pub(super) security_key: (bool, bool),
    /// `content` of the `<meta>` policies already in `policies`.
    pub(super) seen_meta: Vec<String>,
    /// In the process of a page: the number by which the browser knows the
    /// document, and with that what is in it and has its origin.
    pub(super) document: Option<u32>,
    /// What the blocker has refused on the page, with its frames and workers.
    pub(super) tally: Arc<Tally>,
    /// Who it is to the blocker, if its own address does not say so: see
    /// [`party`](Self::party).
    pub(super) party: Option<Url>,
    /// Where the time of a request goes that is for another process.
    pub(super) watch: Option<Watch>,
    shared: Arc<Shared>,
}

/// What is different in a document that comes from the one around it.
#[derive(Debug)]
pub(super) struct Inner {
    /// `document.URL`, such as `about:srcdoc`.
    pub shown: Url,
    /// What references are relative to without a `<base>`.
    pub base: Option<Url>,
}

#[derive(Debug, Default)]
struct Shared {
    warnings: Mutex<Vec<String>>,
    preflights: Mutex<Preflights>,
    violations: Mutex<Violations>,
    script: Mutex<ScriptTables>,
    /// How requests use the cache unless script says so, while the page loads.
    cache: Mutex<CacheMode>,
    /// What the server has announced before the document came.
    ahead: Mutex<Ahead>,
    /// What `<link rel=preload>` has sent for.
    preloads: Preloads,
    timings: Mutex<Timings>,
    /// What the document is to service workers, if it may have some.
    guest: Mutex<Option<Arc<Guest>>>,
    /// The same in the process of a page, where the browser has the other one.
    far_guest: Mutex<Option<Arc<FarGuest>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether an address is that of a file of an extension. Such names lead nowhere outside.
pub(crate) fn is_of_extension(url: &Url) -> bool {
    url.scheme() == "https" && url.host_str().is_some_and(|h| h.ends_with(".extension.invalid"))
}

/// A host as it is on the wire, with its port.
fn host(u: &Url) -> Option<String> {
    let host = u.host_str().filter(|h| !h.is_empty())?;
    Some(u.port().map_or_else(|| host.to_owned(), |p| format!("{host}:{p}")))
}

impl PageSecurity {
    /// The URL of the document.
    pub(crate) fn url(&self) -> &Url {
        &self.url
    }

    /// For a document with this final URL and these response headers that came
    /// from `space`. `None` (unknown, as behind a proxy) counts as public,
    /// which is the strictest.
    pub fn new(url: &Url, headers: &[(String, String)], space: Option<AddressSpace>) -> PageSecurity {
        let mut policies = Vec::new();
        let mut referrer_policy = ReferrerPolicy::default();
        for (name, value) in headers {
            if name.eq_ignore_ascii_case("content-security-policy") {
                policies.extend(Policy::parse(value, false, false));
            } else if name.eq_ignore_ascii_case("content-security-policy-report-only") {
                policies.extend(Policy::parse(value, true, false));
            } else if name.eq_ignore_ascii_case("referrer-policy") {
                referrer_policy = ReferrerPolicy::parse(value).unwrap_or(referrer_policy);
            }
        }
        let sandboxed = policies.iter().any(|p| p.sandboxes("allow-same-origin"));
        let space = match url.scheme() {
            "file" => AddressSpace::Loopback,
            _ => space.unwrap_or(AddressSpace::Public),
        };
        let origin = if sandboxed { Origin::opaque() } else { Origin::of(url) };
        PageSecurity {
            url: url.clone(),
            rights: Rights::new(&origin, headers),
            clipboard: (keeps("clipboard-read", &origin, headers), keeps("clipboard-write", &origin, headers)),
            security_key: (keeps("publickey-credentials-create", &origin, headers), keeps("publickey-credentials-get", &origin, headers)),
            shares: keeps("display-capture", &origin, headers),
            capture: (keeps("microphone", &origin, headers), keeps("camera", &origin, headers)),
            origin,
            policies,
            referrer_policy,
            space,
            secure: url.scheme() == "https",
            local: url.scheme() == "file",
            silent: false,
            framing: None,
            inner: None,
            tab: Confinement::default(),
            seen_meta: Vec::new(),
            document: None,
            tally: Arc::new(Tally::of(url)),
            party: None,
            watch: None,
            shared: Arc::default(),
        }
    }

    /// Whether it is a page of an extension, or in one with its origin.
    pub(crate) fn is_of_extension(&self) -> bool {
        !self.origin.is_opaque() && is_of_extension(&self.url)
    }

    /// The base for relative URLs in `doc`, unless the policies forbid it to set
    /// one.
    pub(crate) fn base(&self, doc: &Document) -> Url {
        let own = self.inner.as_ref().and_then(|i| i.base.as_ref()).unwrap_or(&self.url);
        let base = crate::css::document_base(doc, own);
        if base != *own && !self.allows_base(&base) { own.clone() } else { base }
    }

    /// The same document after script has given it another URL. `None` if that
    /// is still the same, but for its fragment.
    pub(crate) fn moved(&self, to: &Url) -> Option<PageSecurity> {
        let mut to = to.clone();
        to.set_fragment(None);
        let mut now = self.shown().0.clone();
        now.set_fragment(None);
        if to == now || !matches!(to.scheme(), "http" | "https" | "file") {
            return None;
        }
        let inner = self.inner.as_ref().map(|_| Arc::new(Inner { shown: to.clone(), base: Some(to.clone()) }));
        Some(PageSecurity { url: to, inner, ..self.clone() })
    }

    /// `document.URL`, and what it says about references in the document.
    pub(crate) fn shown(&self) -> (&Url, Option<&Url>) {
        self.inner.as_ref().map_or((&self.url, None), |i| (&i.shown, i.base.as_ref()))
    }

    /// Whether elements of the document may fill the screen.
    pub(crate) fn allows_fullscreen(&self) -> bool {
        self.rights.fullscreen.allowed
    }

    /// Whether the headers of the document let it read the clipboard, and write to it.
    pub(super) fn allows_clipboard(&self) -> (bool, bool) {
        self.clipboard
    }

    /// Whether the headers of the document let it hear the user, and see him.
    pub(super) fn allows_capture(&self) -> (bool, bool) {
        self.capture
    }

    /// What the document may turn on at all, once the user has said yes: nothing in a frame, for
    /// which nobody asks the user.
    pub(crate) fn devices(&self) -> lean_sys::capture::Live {
        match self.framing {
            Some(_) => lean_sys::capture::Live::default(),
            None => lean_sys::capture::Live { microphone: self.capture.0, camera: self.capture.1, screen: self.shares },
        }
    }

    /// Whether they let it see what the user chooses of the screen.
    pub(super) fn allows_sharing(&self) -> bool {
        self.shares
    }

    /// Whether it may keep the screen on.
    pub(super) fn allows_waking(&self) -> bool {
        self.rights.wakes.allowed
    }

    /// Whether it may ask where the user is.
    pub(super) fn allows_place(&self) -> bool {
        self.rights.places.allowed
    }

    /// What to call the document in front of the user: its host as it is on the
    /// wire, so that no letter looks like another one. A document without a host
    /// goes by the one around it.
    pub(crate) fn name(&self) -> String {
        let outer = || self.framing.as_ref().and_then(|f| f.hosts().find_map(host));
        let local = || self.local.then(|| "A file on this computer".to_owned());
        host(&self.url).or_else(outer).or_else(local).unwrap_or_else(|| "This page".to_owned())
    }

    /// The same for the document and all around it, the innermost first.
    pub(crate) fn names(&self) -> Vec<String> {
        let around: Vec<&Url> = self.framing.as_ref().map(|f| f.hosts().collect()).unwrap_or_default();
        let known = |at: usize| around.iter().skip(at).find_map(|u| host(u)).unwrap_or_else(|| "This page".to_owned());
        std::iter::once(self.name()).chain((0..around.len()).map(known)).collect()
    }

    /// Whether a `blob:` URL may be played.
    pub(crate) fn allows_media(&self, url: &Url) -> bool {
        self.check_url(CspUse::Media, url, CspSubject::default()).is_ok()
    }

    /// Whether the picture of a `blob:` URL may be shown.
    pub(crate) fn allows_blob(&self, url: &Url, what: Destination) -> bool {
        let what = match what {
            Destination::Object => CspUse::Object,
            Destination::Font => CspUse::Font,
            _ => CspUse::Image,
        };
        self.check_url(what, url, CspSubject::default()).is_ok()
    }

    /// For another document that is like this one, with notes of its own.
    pub(super) fn twin(&self) -> PageSecurity {
        PageSecurity { shared: Arc::default(), ..self.clone() }
    }

    /// For a worker of the page, whose notes are among those of the page.
    pub(crate) fn beside(self, page: &PageSecurity) -> PageSecurity {
        PageSecurity { shared: page.shared.clone(), silent: true, document: page.document, tally: page.tally.clone(), ..self }
    }

    /// The same rules, but the page does not hear of what they refuse.
    pub(crate) fn silent(&self) -> PageSecurity {
        PageSecurity { silent: true, ..self.clone() }
    }

    /// For the requests that a worker of this page makes with `fetch`,
    /// `XMLHttpRequest`, `EventSource` and `WebSocket`, if its script came from
    /// the network: the policies that came with it hold, not those of the page.
    /// If it has none, those of the page do, which is stricter than the standard.
    pub(crate) fn of_worker(&self, url: &Url, headers: &[(String, String)]) -> PageSecurity {
        let own = PageSecurity::new(url, headers, Some(self.space));
        let ruled = self.ruled_by(&own);
        PageSecurity { url: own.url, silent: true, ..ruled }
    }

    /// The page under the policies of a worker of it, given what came with the
    /// script of that. For what the worker has made; as with its requests.
    pub(crate) fn ruled_by(&self, worker: &PageSecurity) -> PageSecurity {
        let mut new = self.clone();
        if worker.enforced().next().is_some() {
            new.policies.clear();
            // What a document sets again holds again.
            new.seen_meta.clear();
        }
        new.policies.extend(worker.policies.iter().cloned());
        new.referrer_policy = worker.referrer_policy;
        new
    }

    /// For a worker made from a `data:` URL: it has an origin of its own, which
    /// is nobody's, and the policies of the page.
    pub(crate) fn of_opaque_worker(&self) -> PageSecurity {
        let url = Url::parse("data:,").unwrap_or(self.url.clone());
        PageSecurity { origin: Origin::opaque(), document: None, url, party: Some(self.party().clone()), ..self.silent() }
    }

    /// Has the requests of the page use the cache like this from now on.
    pub(crate) fn set_cache_mode(&self, mode: CacheMode) {
        *lock(&self.shared.cache) = mode;
    }

    /// Has the page use what was sent for before it was here.
    pub(crate) fn set_ahead(&self, ahead: Ahead) {
        *lock(&self.shared.ahead) = ahead;
    }

    pub(super) fn ahead(&self) -> Ahead {
        lock(&self.shared.ahead).clone()
    }

    /// The `load` event was fired: what the page asks for now is not part of it.
    pub(crate) fn end_load(&self) {
        self.set_cache_mode(CacheMode::Default);
        self.ahead().clear();
    }

    pub(super) fn cache_mode(&self) -> CacheMode {
        *lock(&self.shared.cache)
    }

    /// For what a worker of this page imports, given where its script came from
    /// and with which headers. The policies of the page go on to hold, which is
    /// stricter than the standard.
    pub(crate) fn for_worker(&self, url: &Url, headers: &[(String, String)]) -> PageSecurity {
        let own = PageSecurity::new(url, headers, Some(self.space));
        let mut new = self.clone();
        new.url = own.url;
        new.referrer_policy = own.referrer_policy;
        new.policies.extend(own.policies);
        new.silent = true;
        new
    }

    /// The origin of the document.
    pub fn origin(&self) -> &Origin {
        &self.origin
    }

    /// The content security policies, report-only ones included.
    pub fn policies(&self) -> &[Policy] {
        &self.policies
    }

    /// The referrer policy of the document.
    pub fn referrer_policy(&self) -> ReferrerPolicy {
        self.referrer_policy
    }

    /// Whether the document may run scripts (`sandbox` directive).
    pub fn allows_scripts(&self) -> bool {
        !self.policies.iter().any(|p| p.sandboxes("allow-scripts"))
    }

    /// Whether scripts may compile strings.
    pub fn allows_eval(&self) -> bool {
        self.enforced().all(Policy::allows_eval)
    }

    /// Whether scripts may compile WebAssembly.
    pub fn allows_wasm(&self) -> bool {
        self.enforced().all(Policy::allows_wasm)
    }

    fn enforced(&self) -> impl Iterator<Item = &Policy> {
        self.policies.iter().filter(|p| !p.report_only)
    }

    pub(super) fn upgrades_requests(&self) -> bool {
        self.enforced().any(Policy::upgrades_requests)
    }

    pub(super) fn is_secure(&self) -> bool {
        self.secure
    }

    /// Notes a decision for the developer.
    pub(crate) fn warn(&self, message: String) {
        let mut warnings = lock(&self.shared.warnings);
        if warnings.len() < MAX_WARNINGS && !warnings.contains(&message) {
            warnings.push(message);
        }
    }

    /// What was blocked, changed or would have been reported so far, each once.
    pub fn warnings(&self) -> Vec<String> {
        lock(&self.shared.warnings).clone()
    }

    pub(crate) fn guest(&self) -> Option<Arc<Guest>> {
        lock(&self.shared.guest).clone()
    }

    pub(crate) fn set_guest(&self, guest: Arc<Guest>) {
        *lock(&self.shared.guest) = Some(guest);
    }

    /// The document is gone, whoever still knows it.
    pub(crate) fn leave_services(&self) {
        // Dropped without the lock: others may have to be told.
        let guest = lock(&self.shared.guest).take();
        drop(guest);
    }

    pub(crate) fn far_guest(&self) -> Option<Arc<FarGuest>> {
        lock(&self.shared.far_guest).clone()
    }

    pub(crate) fn set_far_guest(&self, guest: Arc<FarGuest>) {
        *lock(&self.shared.far_guest) = Some(guest);
    }

    /// Whether service workers have something for the document.
    pub(crate) fn has_service_news(&self) -> bool {
        self.guest().is_some_and(|g| g.has_news()) || self.far_guest().is_some_and(|g| g.post().has_news())
    }

    pub(crate) fn service_news(&self) -> VecDeque<ServiceNote> {
        let mut news = self.guest().map(|g| g.news()).unwrap_or_default();
        news.extend(self.far_guest().into_iter().flat_map(|g| g.post().news()));
        news
    }

    pub(super) fn violations(&self) -> MutexGuard<'_, Violations> {
        lock(&self.shared.violations)
    }

    pub(super) fn preloads(&self) -> &Preloads {
        &self.shared.preloads
    }

    pub(super) fn preflights(&self) -> MutexGuard<'_, Preflights> {
        lock(&self.shared.preflights)
    }

    pub(super) fn timings(&self) -> MutexGuard<'_, Timings> {
        lock(&self.shared.timings)
    }

    pub(super) fn script_tables(&self) -> MutexGuard<'_, ScriptTables> {
        lock(&self.shared.script)
    }

    /// Adds the policy that a `<meta>` element sets, once.
    pub(super) fn add_policy(&mut self, content: &str) {
        if !self.seen_meta.iter().any(|s| s == content) {
            self.seen_meta.push(content.to_owned());
            self.policies.extend(Policy::parse(content, false, true));
        }
    }

    /// Adds the policies that `<meta>` elements in the head set. They count
    /// for the whole document, also for what stands before them.
    pub(crate) fn add_meta(&mut self, doc: &Document) {
        for node in doc.descendants(doc.root()) {
            let in_head = || doc.parent(node).is_some_and(|p| doc.tag(p) == Some(a::HEAD));
            if doc.tag(node) != Some(a::META) || !doc.is_html_element(node) || !in_head() {
                continue;
            }
            let Some(content) = doc.attr(node, a::CONTENT) else { continue };
            let is = |name, value: &str| doc.attr(node, name).is_some_and(|v| v.trim().eq_ignore_ascii_case(value));
            if is(a::HTTP_EQUIV, "content-security-policy") {
                self.add_policy(content);
            } else if is(a::NAME, "referrer") {
                self.referrer_policy = ReferrerPolicy::parse(content).unwrap_or(self.referrer_policy);
            }
        }
    }

    /// With what `<meta>` elements have set since, if there is anything. They
    /// can add policies, but not take any away.
    pub(crate) fn with_meta(&self, doc: &Document) -> Option<PageSecurity> {
        let mut new = self.clone();
        new.add_meta(doc);
        let what = |s: &PageSecurity| (s.policies.len(), s.referrer_policy);
        (what(&new) != what(self)).then_some(new)
    }

    pub(super) fn check_url(&self, kind: CspUse, url: &Url, subject: CspSubject) -> Result<(), String> {
        // A page has no say about what extensions put into it. Whether this one lends the file is
        // asked where that comes from.
        if is_of_extension(url) && !self.origin.is_origin_of(url) {
            return Ok(());
        }
        let mut blocked = Ok(());
        for policy in &self.policies {
            if let Err(directive) = policy.allows_url(kind, url, &self.origin, subject) {
                self.violated_by_url(policy, kind, subject.redirected_from.unwrap_or(url), subject.of_sheet);
                if policy.report_only {
                    self.warn(format!("{}: would be refused by the report-only policy ({directive})", short(url.as_str())));
                } else if blocked.is_ok() {
                    blocked = Err(format!("refused by the content security policy ({directive})"));
                }
            }
        }
        blocked
    }

    /// Whether an element may have a style sheet that is here already.
    pub(crate) fn allows_sheet(&self, request: &SubresourceRequest) -> Result<(), String> {
        let subject = CspSubject {
            nonce: &request.nonce,
            integrity: "",
            parser_inserted: request.parser_inserted,
            redirected_from: None,
            of_sheet: request.of_sheet,
        };
        self.check_url(CspUse::Style, &request.url, subject)
    }

    /// Whether the page may use a font that another page of its site has fetched.
    pub(crate) fn allows_kept_font(&self, url: &str) -> bool {
        !self.origin.is_opaque() && self.would_allow(CspUse::Font, url)
    }

    /// Whether drawings in the document may have pictures inside (`data:`).
    pub(crate) fn allows_embedded_images(&self) -> bool {
        self.would_allow(CspUse::Image, "data:image/png,")
    }

    /// The answer of the policies without a note about it.
    pub(crate) fn would_allow(&self, kind: CspUse, url: &str) -> bool {
        let allows = |u: Url| self.enforced().all(|p| p.allows_url(kind, &u, &self.origin, CspSubject::default()).is_ok());
        Url::parse(url).is_ok_and(allows)
    }

    /// Whether inline code or style may be used. `what` names it in warnings.
    pub(crate) fn allows_inline(&self, kind: CspUse, nonce: &str, text: &str, what: &str) -> bool {
        if what == "an inline module" && nonce.is_empty() && self.was_admitted(text) {
            // The engine has asked before, with the nonce that is no longer
            // in the document.
            return true;
        }
        let mut allowed = true;
        for policy in &self.policies {
            if let Err(directive) = policy.allows_inline(kind, nonce, text) {
                self.violated_by_text(policy, kind, text);
                let verb = if policy.report_only { "would be" } else { "was" };
                self.warn(format!("{what} {verb} refused by the content security policy ({directive})"));
                allowed &= policy.report_only;
            }
        }
        allowed
    }

    /// Whether a request that was made under the rules of `then` need not be
    /// repeated: all that is forbidden now was forbidden already.
    pub(crate) fn asks_no_more_than(&self, then: &PageSecurity) -> bool {
        self.referrer_policy == then.referrer_policy && self.adds_nothing_to(&then.policies)
    }

    /// Whether all that the policies forbid was forbidden by these already.
    pub(super) fn adds_nothing_to(&self, then: &[Policy]) -> bool {
        self.policies.iter().all(|p| then.contains(p))
    }

    /// Takes out of a parsed document what its policies forbid: event handler
    /// and `style` attributes, `<style>` content, and `<base href>`.
    /// (Scripts are dealt with where they are listed to run.)
    pub(crate) fn sanitize(&self, doc: &mut Document) {
        // All nodes, as the contents of templates are not below the root.
        let all: Vec<NodeId> = (0..doc.node_capacity()).filter_map(NodeId::from_index).collect();
        self.sanitize_nodes(doc, all.into_iter());
    }

    /// The same for some nodes. Does not free any.
    pub(crate) fn sanitize_nodes(&self, doc: &mut Document, nodes: impl Iterator<Item = NodeId>) {
        if self.policies.is_empty() {
            return;
        }
        let mut strip: Vec<(NodeId, String)> = Vec::new();
        let mut empty: Vec<NodeId> = Vec::new();
        {
            for node in nodes.filter(|n| doc.is_element(*n)) {
                for attr in doc.attrs(node).filter(|x| x.namespace == Namespace::None) {
                    let name = doc.atom_str(attr.name);
                    let kind = match name {
                        "style" => CspUse::StyleAttribute,
                        _ if name.starts_with("on") => CspUse::ScriptAttribute,
                        _ => continue,
                    };
                    if !self.allows_inline(kind, "", attr.value, &format!("an inline '{name}' attribute")) {
                        strip.push((node, name.to_owned()));
                    }
                }
                match doc.tag(node) {
                    Some(a::STYLE) => {
                        let (nonce, text) = (element_nonce(doc, node), doc.text_content(node));
                        if !self.allows_inline(CspUse::Style, nonce, &text, "an inline style sheet") {
                            empty.push(node);
                        }
                    }
                    Some(a::BASE) if doc.is_html_element(node) => {
                        let target = doc.attr(node, a::HREF).and_then(|h| self.url.join(h).ok());
                        if target.is_some_and(|t| !self.allows_base(&t)) {
                            strip.push((node, "href".into()));
                        }
                    }
                    _ => {}
                }
            }
        }
        // The nodes were just listed, so none of this fails.
        for (node, name) in strip {
            let _ = doc.remove_attr(node, &name);
        }
        for node in empty {
            let texts: Vec<NodeId> = doc.children(node).filter(|n| doc.is_text(*n)).collect();
            for text in texts {
                let _ = doc.set_text(text, "");
            }
        }
    }

    /// Whether `<base href>` may lead to `url`.
    pub(crate) fn allows_base(&self, url: &Url) -> bool {
        let mut allowed = true;
        for policy in self.policies.iter().filter(|p| !p.allows_base(url, &self.origin)) {
            let verb = if policy.report_only { "would be" } else { "was" };
            self.violated_by_place(policy, "base-uri", None);
            self.warn(format!("a <base href> {verb} refused by the content security policy (base-uri)"));
            allowed &= policy.report_only;
        }
        allowed
    }

    /// Whether a form of this page may be sent to `url`.
    pub(crate) fn allows_form_action(&self, url: &Url) -> bool {
        let mut allowed = true;
        for policy in self.policies.iter().filter(|p| !p.allows_form_action(url, &self.origin, false)) {
            let verb = if policy.report_only { "would be" } else { "was" };
            let place = Origin::of(url);
            self.violated_by_place(policy, "form-action", Some(url));
            self.warn(format!("sending a form to {place} {verb} refused by the content security policy (form-action)"));
            allowed &= policy.report_only;
        }
        allowed
    }

    /// Where the document came from.
    pub fn space(&self) -> AddressSpace {
        self.space
    }

    /// For a load that a link or script of this page starts.
    pub fn as_initiator(&self) -> Initiator {
        // One that script has made is no address to name to others.
        let url = self.made_url().unwrap_or(&self.url).clone();
        Initiator { url, origin: self.origin.clone(), referrer_policy: self.referrer_policy, space: self.space, form: None, sandbox: self.tab.clone(), may_save: !self.is_sandboxed("allow-downloads"), rewritten: false, document: self.document, made: None }
    }

    /// For a load that a form of this page starts. The policies of the page
    /// apply to every address it leads to.
    pub fn as_form_initiator(&self) -> Initiator {
        let policies = self.policies.iter().filter(|p| !p.report_only).cloned().collect();
        Initiator { form: Some(FormRules { origin: self.origin.clone(), policies }), ..self.as_initiator() }
    }
}

/// The `nonce` of an element, unless injected markup may have swallowed it
/// (CSP3, "is element nonceable").
pub(crate) fn element_nonce(doc: &Document, node: NodeId) -> &str {
    let nonce = doc.attr(node, a::NONCE).unwrap_or("");
    if nonce.is_empty() || !is_nonceable(doc, node) {
        return "";
    }
    nonce
}

/// [`element_nonce`], also if the script engine has taken it out of the
/// document.
pub(super) fn request_nonce(page: &PageSecurity, doc: &Document, node: NodeId) -> String {
    match doc.attr(node, a::NONCE) {
        Some("") if is_nonceable(doc, node) => page.hidden_nonce(node).unwrap_or_default(),
        _ => element_nonce(doc, node).to_owned(),
    }
}

fn is_nonceable(doc: &Document, node: NodeId) -> bool {
    let suspicious = |s: &str| {
        let s = s.to_ascii_lowercase();
        s.contains("<script") || s.contains("<style")
    };
    !doc.attrs(node).any(|x| suspicious(doc.atom_str(x.name)) || suspicious(x.value))
}

/// A URL for messages.
pub(super) fn short(url: &str) -> String {
    let mut s: String = url.chars().take(160).collect();
    if s.len() < url.len() {
        s.push_str("...");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(csp: &str) -> PageSecurity {
        let headers = [("Content-Security-Policy".to_owned(), csp.to_owned())];
        PageSecurity::new(&Url::parse("https://a.test/dir/").unwrap(), &headers, None)
    }

    const HTML: &[u8] = br#"<head><base href="https://evil.test/"><style>p{}</style><style nonce=n>b{}</style>
        <style nonce=n title="<script">i{}</style></head>
        <body onload="x()"><p style="color:red" id=p onclick=y()>t</p><template><b onclick=z()></b></template>"#;

    #[test]
    fn inline_content_is_taken_out() {
        let render = |csp: &str| {
            let mut doc = lean_dom::parse_html(HTML, None);
            let page = page(csp);
            page.sanitize(&mut doc);
            let mut found = Vec::new();
            let mut roots = vec![doc.root()];
            while let Some(root) = roots.pop() {
                for n in doc.descendants(root) {
                    roots.extend(doc.template_contents(n));
                    found.extend(doc.attrs(n).map(|x| doc.atom_str(x.name).to_owned()));
                    if doc.tag(n) == Some(a::STYLE) {
                        found.push(doc.text_content(n));
                    }
                }
            }
            found.retain(|f| ["href", "style", "onload", "onclick"].contains(&f.as_str()) || f.ends_with("{}"));
            found.sort();
            (found.join(" "), page.warnings().len())
        };
        assert_eq!(render("img-src *").0, "b{} href i{} onclick onclick onload p{} style");
        assert_eq!(render("script-src 'self'").0, "b{} href i{} p{} style");
        assert_eq!(render("style-src 'nonce-n'").0, "b{} href onclick onclick onload");
        let (left, warnings) = render("default-src 'self'; base-uri 'self'");
        assert_eq!(left, "");
        assert!(warnings >= 4);
    }

    #[test]
    fn meta_and_headers() {
        let html = br#"<head><meta http-equiv=content-security-policy content="script-src 'none'">
            <meta name=referrer content=no-referrer></head><body>
            <meta http-equiv=content-security-policy content="img-src 'none'">"#;
        let doc = lean_dom::parse_html(html, None);
        let mut p = page("font-src 'self'");
        p.add_meta(&doc);
        p.add_meta(&doc);
        assert_eq!(p.policies().len(), 2);
        assert_eq!(p.referrer_policy(), ReferrerPolicy::NoReferrer);
        assert!(!p.allows_eval() && p.allows_scripts());
        let boxed = page("sandbox");
        assert!(boxed.origin().is_opaque() && !boxed.allows_scripts());
        let own = page("sandbox allow-scripts allow-same-origin");
        assert!(!own.origin().is_opaque() && own.allows_scripts());
    }

    #[test]
    fn report_only_reports() {
        let headers = [("content-security-policy-report-only".to_owned(), "default-src 'none'".to_owned())];
        let url = Url::parse("https://a.test/").unwrap();
        let p = PageSecurity::new(&url, &headers, None);
        assert!(p.check_url(CspUse::Image, &url, CspSubject::default()).is_ok());
        assert!(p.allows_inline(CspUse::Script, "", "x", "an inline script") && p.allows_eval());
        assert_eq!(p.warnings().len(), 2);
    }
}
