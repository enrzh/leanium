//! What a server tells about a document while it prepares it (`103 Early
//! Hints`): connections, and files that the document will ask for.
//!
//! The files are fetched through [`fetch_subresource`] like those of a page
//! with the policies that came with the hint. Whether they may be used is
//! decided when the document asks for them, with its own policies: they only
//! take the place of the bytes from the network. As the address of the server
//! is not known yet, nothing but public addresses is contacted.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lean_net::{AddressPolicy, AddressSpace, CacheMode, Client, EarlyHints, Response};
use lean_style::Url;

use super::fetch::{fetch_subresource, Credentials, Destination, RequestMode, SubresourceRequest};
use super::origin::{Origin, ReferrerPolicy};
use super::page::PageSecurity;
use crate::blocker::Kind;

/// Most hosts connected to before the document is here.
const MAX_HOSTS: usize = 4;
/// Most files, and the most bytes of each.
const MAX_FILES: usize = 8;
const MAX_BYTES: usize = 4 << 20;
const PATIENCE: Duration = Duration::from_secs(10);

/// A file on its way, or here.
#[derive(Default)]
struct Slot {
    /// `Some(None)` if there is nothing that could be used.
    result: Mutex<Option<Option<Response>>>,
    done: Condvar,
}

// Early responses bypass HTTP Vary matching. Only hand one out to the
// same origin, mode and destination (and never across a redirect).
#[derive(PartialEq, Eq)]
struct Context {
    origin: Origin,
    mode: RequestMode,
    destination: Option<&'static str>,
}

impl Context {
    fn new(page: &PageSecurity, request: &SubresourceRequest) -> Self {
        Self { origin: page.origin().clone(), mode: request.mode, destination: request.fetch_destination() }
    }
}

/// The files that were sent for before the document was here.
#[derive(Clone, Default)]
pub(crate) struct Ahead(Arc<Mutex<Vec<(String, String, Context, Arc<Slot>)>>>, Arc<Mutex<Option<String>>>);

impl std::fmt::Debug for Ahead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ahead")
    }
}

impl Ahead {
    /// Notes the `Referer` of the request for the document.
    pub(super) fn refer(&self, referer: Option<&str>) {
        *self.1.lock().unwrap_or_else(PoisonError::into_inner) = referer.map(str::to_owned);
    }

    /// The `Referer` that the last request for the document had.
    pub fn referrer(&self) -> String {
        self.1.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or_default()
    }

    /// Forgets all that nobody has asked for.
    pub fn clear(&self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }

    /// The answer to a request that was sent ahead. Waits for it if it is on
    /// its way. Each is used once.
    pub(super) fn take(&self, url: &str, partition: &str, page: &PageSecurity, request: &SubresourceRequest, patience: Duration) -> Option<Response> {
        let slot = {
            let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            let at = all.iter().position(|(u, p, context, _)| u == url && p == partition && *context == Context::new(page, request))?;
            all.swap_remove(at).3
        };
        let end = Instant::now() + patience;
        let mut result = slot.result.lock().unwrap_or_else(PoisonError::into_inner);
        while result.is_none() {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            result = slot.done.wait_timeout(result, left).unwrap_or_else(PoisonError::into_inner).0;
        }
        result.take().flatten()
    }

    /// Sends for a file unless that was done.
    fn send(&self, client: &Arc<Client>, page: &Arc<PageSecurity>, request: SubresourceRequest) {
        let slot = Arc::new(Slot::default());
        {
            let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            let (url, partition) = (request.url.to_string(), page.partition_of(&request));
            let context = Context::new(page, &request);
            if all.len() >= MAX_FILES || all.iter().any(|(u, p, c, _)| *u == url && *p == partition && *c == context) {
                return;
            }
            all.push((url, partition, context, slot.clone()));
        }
        let (client, page) = (client.clone(), page.clone());
        let work = move || {
            let result = fetch_subresource(&client, &page, &request, PATIENCE, MAX_BYTES).ok();
            // Where a redirect leads is for the policies of the document.
            let usable = result.filter(|r| !r.redirected).map(|r| r.into_internal());
            *slot.result.lock().unwrap_or_else(PoisonError::into_inner) = Some(usable);
            slot.done.notify_all();
        };
        if std::thread::Builder::new().name("early".into()).spawn(lean_sys::same_job(work)).is_err() {
            self.clear();
        }
    }

    /// What is to be done with the hints for the document at `page`. Without
    /// the cache mode of the document, no files are fetched.
    pub(super) fn listen(&self, client: &Arc<Client>, page: &Url, mode: Option<CacheMode>) -> EarlyHints {
        self.clear();
        // The client holds this as long as the request, not longer than itself.
        let (client, page, ahead) = (Arc::downgrade(client), page.clone(), self.clone());
        EarlyHints(Arc::new(move |fields| {
            let Some(client) = client.upgrade() else { return };
            let site = Origin::of(&page).site();
            let security = PageSecurity::new(&page, fields, Some(AddressSpace::Public));
            security.set_cache_mode(mode.map(crate::options::cache_mode_of_parts).unwrap_or_default());
            let security = Arc::new(security);
            let mut hosts: Vec<Url> = Vec::new();
            for hint in links(fields, &page) {
                let new = hint.url.origin() != page.origin() && hosts.iter().all(|h| h.origin() != hint.url.origin());
                if let Some(request) = hint.request.filter(|_| mode.is_some()) {
                    ahead.send(&client, &security, request);
                } else if new && hint.url.scheme() == "https" && hosts.len() < MAX_HOSTS && !security.is_blocked(client.profile(), &hint.url, Kind::Script) {
                    client.preconnect_for(hint.url.as_str(), Some(&site), AddressPolicy::AtLeast(AddressSpace::Public));
                    hosts.push(hint.url);
                }
            }
        }))
    }
}

struct Hint {
    url: Url,
    /// To be fetched, not only connected to.
    request: Option<SubresourceRequest>,
}

/// What `Link` fields announce.
fn links(fields: &[(String, String)], page: &Url) -> Vec<Hint> {
    let mut hints = Vec::new();
    for (_, value) in fields.iter().filter(|(name, _)| name.eq_ignore_ascii_case("link")) {
        for link in value.split('<').skip(1).take(100) {
            let Some((target, params)) = link.split_once('>') else { continue };
            let Ok(url) = page.join(target) else { continue };
            let params: Vec<(String, &str)> = params
                .split(';')
                .map(|p| p.split_once('=').unwrap_or((p, "")))
                .map(|(k, v)| (k.trim_matches([' ', ',']).to_ascii_lowercase(), v.trim_matches([' ', '"', ','])))
                .collect();
            let param = |name: &str| params.iter().find(|(k, _)| k == name).map(|(_, v)| *v);
            let rel = param("rel").unwrap_or("").to_ascii_lowercase();
            let has = |name| rel.split_ascii_whitespace().any(|r| r == name);
            let what = match param("as").unwrap_or("").to_ascii_lowercase().as_str() {
                _ if has("modulepreload") => Some(Destination::Module),
                _ if !has("preload") => None,
                "style" => Some(Destination::Style),
                "script" => Some(Destination::Script),
                // Others than anonymous requests for fonts are of no use.
                "font" if param("crossorigin").is_some() => Some(Destination::Font),
                _ => None,
            };
            if !(has("preconnect") || has("preload") || has("modulepreload")) {
                continue;
            }
            // Nobody knows the size of the window here.
            let request = what.filter(|_| param("media").is_none()).map(|what| {
                let mut request = SubresourceRequest::new(url.clone(), what);
                if let Some(cors) = param("crossorigin") {
                    request.mode = RequestMode::Cors;
                    let all = cors.eq_ignore_ascii_case("use-credentials");
                    request.credentials = if all { Credentials::Include } else { Credentials::SameOrigin };
                }
                request.nonce = param("nonce").unwrap_or("").to_owned();
                request.integrity.extend(param("integrity").filter(|i| !i.is_empty()).map(str::to_owned));
                request.referrer_policy = param("referrerpolicy").and_then(ReferrerPolicy::parse);
                request
            });
            hints.push(Hint { url, request });
        }
    }
    hints
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints() {
        let page = Url::parse("https://example.com/a/").unwrap();
        let fields = [
            ("link".to_owned(), "<https://cdn.example.net/a.css>; rel=preload; as=style, </b.js>; rel=preload; as=\"script\"; nonce=x".to_owned()),
            ("link".to_owned(), "<https://fonts.example.net>; crossorigin; rel=\"dns-prefetch preconnect\"".to_owned()),
            ("link".to_owned(), "</f.woff2>;rel=preload;as=font;crossorigin, </g.woff2>; rel=preload; as=font".to_owned()),
            ("link".to_owned(), "<https://x.example>; rel=next, <nonsense, </m.css>; rel=preload; as=style; media=print".to_owned()),
            ("link".to_owned(), "</m.mjs>; rel=modulepreload".to_owned()),
            ("link".to_owned(), ">; rel=preload <>".to_owned()),
            ("x-link".to_owned(), "<https://y.example>; rel=preconnect".to_owned()),
        ];
        let found: Vec<String> = links(&fields, &page)
            .iter()
            .map(|h| format!("{} {:?}", h.url.path(), h.request.as_ref().map(|r| (r.destination, r.mode, r.nonce.as_str()))))
            .collect();
        assert_eq!(
            found,
            [
                "/a.css Some((Style, NoCors, \"\"))",
                "/b.js Some((Script, NoCors, \"x\"))",
                "/ None",
                "/f.woff2 Some((Font, Cors, \"\"))",
                "/g.woff2 None",
                "/m.css None",
                "/m.mjs Some((Module, Cors, \"\"))",
            ]
        );
    }
}
