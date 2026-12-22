//! What the script engine and the security model tell each other about one
//! page. The engine asks before it runs or inserts something; the network
//! layer looks up what script asked for beyond URL, method and headers.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use lean_dom::NodeId;
use lean_js::{
    ContentCheck, ContentKind, FetchCredentials, FetchMode, FetchOptions, FetchRequest, ResponseInfo, ResponseKind,
};
use lean_net::MemoryCookieJar;
use lean_style::Url;

use super::csp::{CspSubject, CspUse};
use super::fetch::{Credentials, Destination, RequestMode, SubresourceRequest, SubresourceResponse, Tainting};
use super::origin::ReferrerPolicy;
use super::page::PageSecurity;

/// Carries the number of a request of script to where it is sent. Not a name
/// script could use, and never sent.
const ID_HEADER: &str = ":leanium-request";

/// Entries per table. Past it, requests simply get no special treatment
/// beyond the strictest one.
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

/// What a page load has at hand for its scripts.
#[derive(Clone)]
pub(crate) struct ScriptContext {
    pub security: PageSecurity,
    pub cookies: Option<Arc<MemoryCookieJar>>,
}

thread_local! {
    /// The page being loaded on this thread. The loader sets it, as the parts
    /// in between do not pass it on.
    static CURRENT: RefCell<Option<ScriptContext>> = const { RefCell::new(None) };
}

/// Makes a context the current one while it lives.
pub(crate) struct ScriptContextGuard(Option<ScriptContext>);

impl ScriptContext {
    pub fn enter(self) -> ScriptContextGuard {
        ScriptContextGuard(CURRENT.with(|c| c.replace(Some(self))))
    }

    pub fn current() -> Option<ScriptContext> {
        CURRENT.with(|c| c.borrow().clone())
    }

    /// `document.cookie`. `None` without a jar: the engine then keeps them.
    /// Opaque origins have none.
    pub fn cookie(&self, url: &str) -> Option<String> {
        if self.security.origin.is_opaque() {
            return Some(String::new());
        }
        let jar = self.cookies.as_ref()?;
        let url = Url::parse(url).ok()?;
        Some(jar.cookies_for_script(&url).unwrap_or_default())
    }

    pub fn set_cookie(&self, url: &str, cookie: &str) {
        if let (Some(jar), Ok(url), false) = (&self.cookies, Url::parse(url), self.security.origin.is_opaque()) {
            jar.set_from_script(&url, cookie);
        }
    }
}

impl Drop for ScriptContextGuard {
    fn drop(&mut self) {
        let before = self.0.take();
        CURRENT.with(|c| *c.borrow_mut() = before);
    }
}

/// The nonce the engine took from an element of the page being loaded.
pub(super) fn hidden_nonce(node: NodeId) -> Option<String> {
    CURRENT.with(|c| {
        let current = c.borrow();
        let tables = current.as_ref()?.security.script_tables();
        tables.nonces.get(&node).cloned()
    })
}

fn put<K: std::hash::Hash + Eq, V>(map: &mut HashMap<K, V>, key: K, value: V) {
    if map.len() < MAX_ENTRIES || map.contains_key(&key) {
        map.insert(key, value);
    }
}

impl PageSecurity {
    /// Whether scripts have to ask about anything.
    pub(crate) fn has_policies(&self) -> bool {
        !self.policies.is_empty()
    }

    /// Answers the engine. Refusals are noted for the developer, except those
    /// of `eval`, which script sees itself and often only tries out.
    pub(crate) fn allows_content(&self, check: &ContentCheck) -> bool {
        let inline = |kind, what| self.allows_inline(kind, check.nonce, check.text, what);
        let script_url = || {
            let Ok(url) = Url::parse(check.text) else { return false };
            let subject = CspSubject {
                nonce: check.nonce,
                integrity: check.integrity,
                parser_inserted: check.parser_inserted,
                redirected: false,
            };
            let result = self.check_url(CspUse::Script, &url, subject);
            if let Err(why) = &result {
                self.warn(format!("{}: {why}", super::page::short(check.text)));
            }
            result.is_ok()
        };
        match check.kind {
            ContentKind::Eval => self.allows_eval(),
            ContentKind::Wasm => self.allows_wasm(),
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
                    put(&mut tables.modules, check.text.to_owned(), options);
                }
                allowed
            }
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

    pub(crate) fn set_nonce(&self, node: NodeId, nonce: &str) {
        let tables = &mut *self.script_tables();
        if nonce.is_empty() {
            tables.nonces.remove(&node);
        } else {
            put(&mut tables.nonces, node, nonce.to_owned());
        }
    }

    pub(crate) fn set_module_integrity(&self, url: &str, integrity: &str) {
        let tables = &mut *self.script_tables();
        let mut options = tables.modules.get(url).cloned().unwrap_or_default();
        options.integrity = integrity.to_owned();
        put(&mut tables.modules, url.to_owned(), options);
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
            put(&mut tables.infos, id, ResponseInfo { kind, redirected: response.redirected });
        }
        if destination == Destination::Script {
            // Once hidden, always hidden: the same file may be there twice.
            if response.tainting == Tainting::Opaque && tables.opaque_scripts.len() < MAX_ENTRIES {
                tables.opaque_scripts.insert(url.to_owned());
            }
        }
    }
}
