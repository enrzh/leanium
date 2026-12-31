//! What the script engine and the security model tell each other about one
//! page. The engine asks before it runs or inserts something; the network
//! layer looks up what script asked for beyond URL, method and headers.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use lean_dom::{Document, NodeId};
use lean_js::{
    BlobData, TrustedTypes, WorkerRequest, WorkerScriptKind,
    ContentCheck, ContentKind, FetchCredentials, FetchMode, FetchOptions, FetchRequest, ResponseInfo, ResponseKind,
};
use lean_net::{CookieContext, MemoryCookieJar};
use lean_style::Url;

use super::csp::{CspSubject, CspUse, Policy};
use super::integrity::{integrity_matches, parse_integrity};
use super::fetch::{is_javascript, Credentials, Destination, RequestMode, SubresourceRequest, SubresourceResponse, Tainting};
use super::origin::ReferrerPolicy;
use super::origin::Origin;
use super::page::{request_nonce, PageSecurity};
use super::document_of;
use super::violation;

/// Carries the number of a request of script to where it is sent. Not a name
/// script could use, and never sent.
const ID_HEADER: &str = ":leanium-request";

/// Entries of the tables where a missing one means a refusal. The others are
/// not limited, as forgetting would allow something; the engine's limits on
/// source text and requests bound them.
const MAX_ENTRIES: usize = 10_000;

/// Shared by all clones of a [`PageSecurity`], on whatever thread.
#[derive(Debug, Default)]
pub(super) struct ScriptTables {
    /// Options of requests not yet sent, by number.
    options: HashMap<u32, FetchOptions>,
    /// How requests ended, until the engine asks.
    infos: HashMap<u32, ResponseInfo>,
    /// Final URLs of scripts whose errors the page may not read.
    opaque_scripts: HashSet<String>,
    /// How modules are fetched.
    modules: HashMap<String, ModuleOptions>,
    /// Nonces the engine has taken out of the document.
    nonces: HashMap<NodeId, String>,
    /// Inline modules that may run because of such a nonce.
    admitted: HashSet<String>,
}

#[derive(Clone, Debug, Default)]
struct ModuleOptions {
    nonce: Option<(String, bool)>,
    integrity: String,
}

/// What a document has at hand for its scripts, for as long as they run.
#[derive(Clone)]
pub(crate) struct ScriptContext {
    /// Replaced when the document gets another policy.
    pub security: Arc<PageSecurity>,
    pub cookies: Option<Arc<MemoryCookieJar>>,
}

impl ScriptContext {
    /// `document.cookie`. `None` without a jar: the engine then keeps them.
    /// Opaque origins have none.
    pub fn cookie(&self, url: &str) -> Option<String> {
        let Some(url) = self.cookie_url(url) else { return Some(String::new()) };
        if let Some(document) = document_of(&self.security) {
            return Some(crate::far::keep::cookie(document, url.as_str()).unwrap_or_default());
        }
        let jar = self.cookies.as_ref()?;
        let cookies = match self.security.partition() {
            Some(third) => jar.cookies_for_script_in(&url, CookieContext::CrossSiteSubresource, &third.cookies),
            None => jar.cookies_for_script(&url),
        };
        Some(cookies.unwrap_or_default())
    }

    pub fn set_cookie(&self, url: &str, cookie: &str) {
        if let Some(document) = document_of(&self.security) {
            if let Some(url) = self.cookie_url(url) {
                crate::far::keep::set_cookie(document, url.as_str(), cookie);
            }
            return;
        }
        if let (Some(jar), Some(url)) = (&self.cookies, self.cookie_url(url)) {
            match self.security.partition() {
                Some(third) => jar.set_from_script_in(&url, cookie, CookieContext::CrossSiteSubresource, &third.cookies),
                None => jar.set_from_script(&url, cookie),
            };
        }
    }

    /// The document can change its path, but its cookies are those of its origin.
    fn cookie_url(&self, url: &str) -> Option<Url> {
        let origin: &Origin = &self.security.origin;
        Url::parse(url).ok().filter(|u| !origin.is_opaque() && origin.is_origin_of(u))
    }
}

impl SubresourceRequest {
    /// With the nonce of its element, also if the script engine has taken that
    /// out of the document.
    pub(crate) fn with_nonce(mut self, page: &PageSecurity, doc: &Document, node: NodeId) -> SubresourceRequest {
        self.nonce = request_nonce(page, doc, node);
        self
    }
}

impl PageSecurity {
    /// Whether a worker may be made from a blob of the page, or import one. It is
    /// not requested. JSON is data, for which the policies of the worker count.
    pub(crate) fn allows_worker(&self, kind: WorkerScriptKind, url: &str) -> Result<(), String> {
        let used = match kind {
            WorkerScriptKind::AudioWorklet => CspUse::Script,
            WorkerScriptKind::JsonImport => CspUse::Connect,
            _ => CspUse::Worker,
        };
        let subject = CspSubject::default();
        let result = Url::parse(url).map_err(|e| e.to_string()).and_then(|u| self.check_url(used, &u, subject));
        result.inspect_err(|why| self.warn(format!("{}: {why}", super::page::short(url))))
    }

    /// The request for a script that a worker needs. Its first one has to be
    /// from the page's origin, also after redirects.
    pub(crate) fn worker_request(request: &WorkerRequest, url: Url) -> SubresourceRequest {
        let credentials = match request.credentials {
            FetchCredentials::SameOrigin => Credentials::SameOrigin,
            FetchCredentials::Omit => Credentials::Omit,
            FetchCredentials::Include => Credentials::Include,
        };
        let (destination, mode, credentials) = match request.kind {
            WorkerScriptKind::AudioWorklet => (Destination::AudioWorklet, RequestMode::Cors, credentials),
            WorkerScriptKind::Classic => (Destination::Worker, RequestMode::SameOrigin, Credentials::SameOrigin),
            WorkerScriptKind::Module => (Destination::Worker, RequestMode::SameOrigin, credentials),
            WorkerScriptKind::Import => (Destination::WorkerImport, RequestMode::NoCors, Credentials::SameOrigin),
            WorkerScriptKind::ModuleImport => (Destination::WorkerImport, RequestMode::Cors, credentials),
            WorkerScriptKind::JsonImport => (Destination::Connect, RequestMode::Cors, credentials),
        };
        let detail = matches!(request.kind, WorkerScriptKind::JsonImport).then_some("json");
        SubresourceRequest { mode, credentials, detail, parser_inserted: false, ..SubresourceRequest::new(url, destination) }
    }

    /// Whether scripts have to ask about anything.
    pub(crate) fn has_policies(&self) -> bool {
        !self.policies.is_empty()
    }

    /// What text must be to become script.
    pub(crate) fn trusted_types(&self) -> TrustedTypes {
        let need = |report_only| self.policies().iter().any(|p| p.report_only == report_only && p.needs_trusted_types());
        match () {
            () if !super::has_trusted_types() => TrustedTypes::Free,
            () if need(false) => TrustedTypes::Required,
            () if need(true) => TrustedTypes::Reported,
            () => TrustedTypes::Free,
        }
    }

    /// Whether script may make a policy for trusted types; `again` if it has one
    /// with this name.
    pub(crate) fn allows_trusted_policy(&self, name: &str, again: bool) -> bool {
        let mut allowed = true;
        for policy in self.policies().iter().filter(|_| super::has_trusted_types()) {
            if !policy.allows_trusted_policy(name, again) {
                self.violated_by_type(policy, "trusted-types", "trusted-types-policy", violation::sample(name));
                let verb = if policy.report_only { "would be" } else { "was" };
                self.warn(format!("the policy '{}' {verb} refused by the content security policy (trusted-types)", super::page::short(name)));
                allowed &= policy.report_only;
            }
        }
        allowed
    }

    /// Notes that a text was no trusted type, once for each policy that asks for them.
    pub(crate) fn trusted_types_violated(&self, sink: &str, text: &str) {
        let sample = format!("{sink}|{}", violation::sample(text));
        for policy in self.policies().iter().filter(|p| p.needs_trusted_types()) {
            let verb = if policy.report_only { "would be" } else { "was" };
            self.violated_by_type(policy, "require-trusted-types-for", "trusted-types-sink", sample.clone());
            self.warn(format!("{sample}: {verb} refused by the content security policy (require-trusted-types-for)"));
        }
    }

    /// Answers the engine. Refusals are noted for the developer, except those
    /// of `eval`, which script sees itself and often only tries out.
    pub(crate) fn allows_content(&self, check: &ContentCheck) -> bool {
        let inline = |kind, what| self.allows_inline(kind, check.nonce, check.text, what);
        let url_for = |used| {
            let Ok(url) = Url::parse(check.text) else { return false };
            let subject = CspSubject {
                nonce: check.nonce,
                integrity: check.integrity,
                parser_inserted: check.parser_inserted,
                ..CspSubject::default()
            };
            let result = self.check_url(used, &url, subject);
            if let Err(why) = &result {
                self.warn(format!("{}: {why}", super::page::short(check.text)));
            }
            result.is_ok()
        };
        let script_url = || url_for(CspUse::Script);
        let compiles = |blocked: &str, allows: fn(&Policy) -> bool| {
            let mut allowed = true;
            for policy in self.policies().iter().filter(|p| !allows(p)) {
                self.violated_by_code(policy, blocked, check.text);
                allowed &= policy.report_only;
            }
            allowed
        };
        match check.kind {
            ContentKind::Eval => compiles("eval", Policy::allows_eval),
            ContentKind::Wasm => compiles("wasm-eval", Policy::allows_wasm),
            ContentKind::Script => inline(CspUse::Script, "an inline script"),
            ContentKind::InlineModule => {
                let allowed = inline(CspUse::Script, "an inline module");
                let mut tables = self.script_tables();
                if allowed && tables.admitted.len() < MAX_ENTRIES {
                    tables.admitted.insert(check.text.to_owned());
                }
                allowed
            }
            ContentKind::ScriptUrl => script_url(),
            ContentKind::ModuleUrl => {
                let allowed = script_url();
                if allowed {
                    let tables = &mut *self.script_tables();
                    let mut options = tables.modules.get(check.text).cloned().unwrap_or_default();
                    options.nonce = Some((check.nonce.to_owned(), check.parser_inserted));
                    tables.modules.insert(check.text.to_owned(), options);
                }
                allowed
            }
            ContentKind::JsonUrl => url_for(CspUse::Connect),
            ContentKind::StyleUrl => url_for(CspUse::Style),
            ContentKind::Handler => inline(CspUse::ScriptAttribute, "an inline event handler"),
            ContentKind::JavascriptUrl => inline(CspUse::JavascriptUrl, "a javascript: URL"),
            ContentKind::Style => inline(CspUse::Style, "an inline style sheet"),
            ContentKind::StyleAttribute => inline(CspUse::StyleAttribute, "an inline 'style' attribute"),
            ContentKind::BaseUrl => Url::parse(check.text).is_ok_and(|url| self.allows_base(&url)),
        }
    }

    /// Whether the engine has found this inline module to be allowed. Counts
    /// once: the text alone is no permission.
    pub(super) fn was_admitted(&self, text: &str) -> bool {
        self.script_tables().admitted.remove(text)
    }

    /// The nonce the engine took from an element.
    pub(super) fn hidden_nonce(&self, node: NodeId) -> Option<String> {
        self.script_tables().nonces.get(&node).cloned()
    }

    pub(crate) fn set_nonce(&self, node: NodeId, nonce: &str) {
        let tables = &mut *self.script_tables();
        if nonce.is_empty() {
            tables.nonces.remove(&node);
        } else if tables.nonces.len() < MAX_ENTRIES || tables.nonces.contains_key(&node) {
            tables.nonces.insert(node, nonce.to_owned());
        }
    }

    pub(crate) fn set_module_integrity(&self, url: &str, integrity: &str) {
        let tables = &mut *self.script_tables();
        let mut options = tables.modules.get(url).cloned().unwrap_or_default();
        options.integrity = integrity.to_owned();
        tables.modules.insert(url.to_owned(), options);
    }

    /// Whether errors of the script at `url` are none of the page's business.
    pub(crate) fn mutes_errors(&self, url: &str) -> bool {
        self.script_tables().opaque_scripts.contains(url)
    }

    /// Remembers the options of a request that is about to be queued.
    pub(crate) fn note_options(&self, request: &mut FetchRequest, options: FetchOptions) -> Result<(), String> {
        let mut tables = self.script_tables();
        if tables.options.len() >= MAX_ENTRIES {
            return Err("too many requests".into());
        }
        tables.options.insert(request.id, options);
        request.headers.push((ID_HEADER.into(), request.id.to_string()));
        Ok(())
    }

    /// How a request ended. Forgets it.
    pub(crate) fn take_info(&self, id: u32) -> Option<ResponseInfo> {
        let mut tables = self.script_tables();
        tables.options.remove(&id);
        tables.infos.remove(&id)
    }

    /// The source of a module that a `blob:` URL of the document stands for, if
    /// `script-src` allows the URL or the nonce of the script that wants it.
    pub(crate) fn module_of_blob(&self, url: Url, blob: impl FnOnce() -> Option<BlobData>) -> Result<String, String> {
        let mut request = SubresourceRequest::new(url, Destination::Module);
        self.complete_request(&mut request);
        let subject = CspSubject {
            nonce: &request.nonce,
            integrity: "",
            parser_inserted: request.parser_inserted,
            ..CspSubject::default()
        };
        self.check_url(CspUse::Script, &request.url, subject)?;
        let blob = blob().ok_or("there is no such blob")?;
        if !request.integrity.iter().all(|i| parse_integrity(i).is_empty() || integrity_matches(i, &blob.bytes)) {
            return Err("the content does not match the integrity attribute".into());
        }
        let kind = blob.mime.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
        if !is_javascript(&kind) {
            return Err(format!("the type is {:?}, which is no script", super::page::short(&blob.mime)));
        }
        Ok(encoding_rs::UTF_8.decode(&blob.bytes).0.into_owned())
    }

    /// The type and text of a `blob:` that a module wants as data.
    pub(crate) fn data_of_blob(
        &self,
        url: &Url,
        destination: Destination,
        blob: impl FnOnce() -> Option<BlobData>,
    ) -> Result<(String, String), String> {
        let used = if destination == Destination::Style { CspUse::Style } else { CspUse::Connect };
        self.check_url(used, url, CspSubject::default())?;
        let blob = blob().ok_or("there is no such blob")?;
        let text = encoding_rs::UTF_8.decode_with_bom_removal(&blob.bytes).0.into_owned();
        Ok((blob.mime, text))
    }

    /// Completes a request with what script said about it. Returns its number
    /// and options if it was made with `fetch` or `XMLHttpRequest`.
    pub(super) fn complete_request(&self, request: &mut SubresourceRequest) -> Option<(u32, FetchOptions)> {
        if request.destination == Destination::Module {
            let known = self.script_tables().modules.get(request.url.as_str()).cloned().unwrap_or_default();
            if let Some((nonce, parser_inserted)) = known.nonce {
                (request.nonce, request.parser_inserted) = (nonce, parser_inserted);
            }
            if !known.integrity.trim().is_empty() && !request.integrity.contains(&known.integrity) {
                request.integrity.push(known.integrity);
            }
            return None;
        }
        let at = request.headers.iter().position(|(name, _)| name == ID_HEADER)?;
        let id = request.headers.remove(at).1.parse().ok()?;
        let mut options = self.script_tables().options.remove(&id)?;
        request.mode = match options.mode {
            FetchMode::Cors => RequestMode::Cors,
            FetchMode::NoCors => RequestMode::NoCors,
            FetchMode::SameOrigin => RequestMode::SameOrigin,
        };
        request.credentials = match options.credentials {
            FetchCredentials::SameOrigin => Credentials::SameOrigin,
            FetchCredentials::Omit => Credentials::Omit,
            FetchCredentials::Include => Credentials::Include,
        };
        if !options.integrity.trim().is_empty() {
            request.integrity.push(std::mem::take(&mut options.integrity));
        }
        request.referrer_policy = ReferrerPolicy::parse(&options.referrer_policy).or(request.referrer_policy);
        if let Some(body) = options.body.take() {
            request.body = body;
        }
        Some((id, options))
    }

    /// Notes what the engine will want to know about a response.
    pub(super) fn note_response(
        &self,
        destination: Destination,
        id: Option<u32>,
        response: &SubresourceResponse,
        url: &str,
        unfollowed: bool,
    ) {
        let tables = &mut *self.script_tables();
        if let Some(id) = id {
            let kind = match response.tainting {
                _ if unfollowed => ResponseKind::OpaqueRedirect,
                Tainting::Basic => ResponseKind::Basic,
                Tainting::Cors => ResponseKind::Cors,
                Tainting::Opaque => ResponseKind::Opaque,
            };
            tables.infos.insert(id, ResponseInfo { kind, redirected: response.redirected });
        }
        if destination == Destination::Script {
            // Once hidden, always hidden: the same file may be there twice.
            if response.tainting == Tainting::Opaque {
                tables.opaque_scripts.insert(url.to_owned());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_worklet_uses_script_policy_and_cors() {
        let headers = [("content-security-policy".into(), "worker-src *; script-src 'none'".into())];
        let page = PageSecurity::new(&Url::parse("https://a.test/").unwrap(), &headers, None);
        let url = Url::parse("https://b.test/m.js").unwrap();
        let kind = WorkerScriptKind::AudioWorklet;
        assert!(page.allows_worker(kind, url.as_str()).is_err());
        let request = WorkerRequest { id: 1, worker: 1, kind, url: url.to_string(), referrer: String::new(), credentials: FetchCredentials::Omit, known: false };
        let r = PageSecurity::worker_request(&request, url);
        assert_eq!((r.destination, r.mode, r.credentials), (Destination::AudioWorklet, RequestMode::Cors, Credentials::Omit));
    }

    /// Until the engine has passed its second review.
    #[test]
    fn trusted_types_are_off() {
        let headers = [("content-security-policy".to_owned(), "require-trusted-types-for 'script'; trusted-types 'none'".to_owned())];
        let page = PageSecurity::new(&Url::parse("https://a.test/").unwrap(), &headers, None);
        assert_eq!((page.trusted_types(), page.allows_trusted_policy("a", false)), (TrustedTypes::Free, true));
    }
}
