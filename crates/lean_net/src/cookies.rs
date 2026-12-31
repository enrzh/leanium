//! An in-memory cookie jar after RFC 6265bis (draft "Cookies: HTTP State Management
//! Mechanism"): `Set-Cookie` parsing, domain and path matching, expiry, `Secure`,
//! `HttpOnly`, `SameSite`, the `__Secure-` and `__Host-` prefixes, and a byte budget.
//!
//! Simplifications, all documented here so they are easy to find later:
//!
//! * The public-suffix check uses the list compiled into the `psl` crate, so it is as old as
//!   the locked version of that crate.
//! * A `Set-Cookie` without `=` or with an empty name is ignored (the draft allows
//!   nameless cookies; browsers differ and nobody needs them).
//! * `Secure` cookies can be set from `https:` only (no loopback exception).
//! * [`CookieJar::cookies_for`] has no information about the initiating site, so
//!   the trait path treats every request as same-site. Callers that know better use
//!   [`MemoryCookieJar::cookie_header`] with a [`CookieContext`].
//! * Third-party cookie policy is the embedder's job; what it needs is here: every cookie may
//!   carry a partition (the top-level site it was set under, [`CookieInfo::partition`]), and a
//!   [`CookiePartition`] says which part of the jar a request sees. `Partitioned` cookies (CHIPS)
//!   are always keyed that way. There is no "ancestor bit": `a.com` inside `b.com` inside `a.com`
//!   shares the partition of `a.com`, unless the embedder treats it as a third party.

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use url::{Host, Url};

use crate::cache::civil_to_unix;
use crate::CookieJar;

/// Largest `name=value` accepted, in bytes (RFC 6265bis section 5.6).
const MAX_NAME_VALUE: usize = 4096;
/// Largest single attribute value kept, in bytes.
const MAX_ATTR_VALUE: usize = 1024;
/// Cookies kept per cookie domain (a host for host-only cookies).
const MAX_PER_DOMAIN: usize = 50;
/// Cookies kept per registrable domain (site): subdomains cannot multiply the per-domain limit
/// to push the cookies of other sites out of the jar.
const MAX_PER_SITE: usize = 180;
/// Bytes of partitioned cookies one site may keep under one top-level site (the CHIPS proposal's
/// limit): an embedded site could otherwise multiply its share of the jar by the pages it is on.
const MAX_PARTITION_BYTES: usize = 10 * 1024;
/// Longest `Set-Cookie` header looked at, in bytes (name and value 4096, the attributes the rest).
/// A longer one is refused without being parsed, whatever it contains.
const MAX_SET_COOKIE: usize = 16 * 1024;
/// Longest lifetime granted, 400 days (RFC 6265bis section 5.5).
const MAX_LIFETIME: Duration = Duration::from_secs(400 * 86_400);

/// `SameSite` attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameSite {
    /// Only sent in a same-site context.
    Strict,
    /// Also sent on top-level cross-site navigations (default when unspecified).
    Lax,
    /// Always sent. Requires `Secure`; without it the cookie is refused.
    None,
}

/// The kind of request a cookie header is built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookieContext {
    /// Same-site request (the default of the [`CookieJar`] trait path).
    SameSite,
    /// Cross-site top-level navigation. For header retrieval the client narrows
    /// this to `CrossSiteSubresource` on unsafe methods, withholding `Lax`.
    CrossSiteNavigation,
    /// Any other cross-site request: only `SameSite=None` cookies are sent.
    CrossSiteSubresource,
}

/// A stored cookie as seen by callers of [`MemoryCookieJar::snapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookieInfo {
    /// Cookie name.
    pub name: String,
    /// Cookie value.
    pub value: String,
    /// Domain (the request host for host-only cookies).
    pub domain: String,
    /// True when the cookie matches only the exact host.
    pub host_only: bool,
    /// Path.
    pub path: String,
    /// `Secure` flag.
    pub secure: bool,
    /// `HttpOnly` flag.
    pub http_only: bool,
    /// `SameSite` policy.
    pub same_site: SameSite,
    /// Expiry; `None` for a session cookie.
    pub expires: Option<SystemTime>,
    /// The top-level site (`https://example.com`) this cookie exists under, for cookies set with
    /// `Partitioned` or by a third party whose cookies are partitioned; `None` for ordinary ones.
    pub partition: Option<String>,
}

/// Which cookies take part, by the top-level site of the page a request belongs to.
///
/// | | ordinary cookies | `Partitioned` cookies (CHIPS) |
/// |---|---|---|
/// | [`first_party`](Self::first_party) | shared, as ever | those of this top-level site |
/// | [`third_party`](Self::third_party) | only those set under this top-level site | those of this top-level site |
/// | [`top_level`](Self::top_level) | shared | those of the requested URL's own site |
///
/// So a third-party frame gets a cookie jar of its own per top-level site with `third_party`, and
/// a `Partitioned` cookie that `b.com` sets inside `a.com` is never seen inside `c.com` with any.
/// Only the scheme and the registrable domain of a site count, and a partition key of the cache
/// (`https://a.com|frame|...`) is read up to its first `|`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CookiePartition(Part);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Part {
    TopLevel,
    FirstParty(String),
    ThirdParty(String),
}

impl CookiePartition {
    /// For the navigation of a page itself: each redirect hop is its own top-level site.
    pub fn top_level() -> CookiePartition {
        CookiePartition(Part::TopLevel)
    }

    /// For requests that may use ordinary cookies on a page of `top_level_site`.
    pub fn first_party(top_level_site: &str) -> CookiePartition {
        CookiePartition(Part::FirstParty(partition_key(top_level_site)))
    }

    /// For third parties on a page of `top_level_site`: every cookie they set is kept for this
    /// site only, whether or not it says `Partitioned`.
    pub fn third_party(top_level_site: &str) -> CookiePartition {
        CookiePartition(Part::ThirdParty(partition_key(top_level_site)))
    }

    /// Whether ordinary cookies are out of reach ([`third_party`](Self::third_party)).
    pub fn is_third_party(&self) -> bool {
        matches!(self.0, Part::ThirdParty(_))
    }

    /// The top-level site in the form [`CookieInfo::partition`] has, for a request to `url`.
    pub fn key(&self, url: &Url) -> String {
        match &self.0 {
            Part::TopLevel => partition_key(url.as_str()),
            Part::FirstParty(k) | Part::ThirdParty(k) => k.clone(),
        }
    }

    fn view(&self, url: &Url) -> View {
        View { key: Some(self.key(url)), ordinary: !self.is_third_party() }
    }
}

/// `scheme://registrable-domain` of a URL, an origin or a cache partition key. What is none of
/// these (an opaque name) stands for itself.
fn partition_key(site: &str) -> String {
    let s = site.split('|').next().unwrap_or("").trim();
    match Url::parse(s).ok().and_then(|u| host_of(&u).map(|h| (u.scheme().to_string(), h))) {
        Some((scheme, h)) => format!("{scheme}://{}", registrable_domain(&h).unwrap_or(&h)),
        None => s.to_ascii_lowercase(),
    }
}

/// The part of the jar an operation works on.
struct View {
    /// Partition whose cookies are visible, and that new partitioned cookies get. `None`: none are,
    /// and `Partitioned` cookies are refused.
    key: Option<String>,
    /// Cookies without a partition are visible, and new ones without `Partitioned` become such.
    ordinary: bool,
}

impl View {
    /// What a request sees whose top-level site nobody told us: its own site if it is same-site.
    fn unknown(url: &Url, ctx: CookieContext) -> View {
        View { key: (ctx == CookieContext::SameSite).then(|| partition_key(url.as_str())), ordinary: true }
    }

    fn sees(&self, c: &CookieInfo) -> bool {
        if c.partition.is_none() { self.ordinary } else { c.partition == self.key }
    }
}

struct Stored {
    info: CookieInfo,
    created: u64,
    last_access: u64,
    cost: usize,
}

struct Jar {
    cookies: Vec<Stored>,
    used: usize,
    budget: usize,
    seq: u64,
    /// Most cookies kept in total (`usize::MAX`: only the byte budget limits).
    max_count: usize,
}

/// Called after a change that affects cookies with an expiry (the ones a profile persists).
pub(crate) type ChangeHook = std::sync::Arc<dyn Fn() + Send + Sync>;

/// Who hears of cookies that were set, replaced or removed, see [`MemoryCookieJar::watch`].
pub trait CookieWatch: Send + Sync {
    /// Called on any thread, after the change and without a lock of the jar. `site` is the
    /// registrable domain of the cookies, or the host if it has none; `None` for all sites. What
    /// ends by its time, or makes room for others, is not told.
    fn changed(&self, site: Option<&str>);
}

/// A thread-safe in-memory cookie jar with a byte budget (default 256 KiB).
///
/// ```
/// use lean_net::{CookieJar, MemoryCookieJar};
/// let jar = MemoryCookieJar::new();
/// let url = url::Url::parse("https://example.com/a/b").unwrap();
/// jar.store(&url, &["sid=1; Path=/; Secure; HttpOnly".to_string()]);
/// assert_eq!(jar.cookies_for(&url).as_deref(), Some("sid=1"));
/// ```
pub struct MemoryCookieJar {
    jar: Mutex<Jar>,
    /// Set by a [`crate::Profile`] that persists this jar.
    on_change: Option<ChangeHook>,
    watches: Mutex<Vec<std::sync::Weak<dyn CookieWatch>>>,
}

impl Default for MemoryCookieJar {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryCookieJar {
    /// A jar with the default budget of 256 KiB.
    pub fn new() -> Self {
        Self::with_budget(256 * 1024)
    }

    /// A jar that keeps at most about `bytes` bytes of cookie data.
    pub fn with_budget(bytes: usize) -> Self {
        MemoryCookieJar { jar: Mutex::new(Jar { cookies: Vec::new(), used: 0, budget: bytes, seq: 0, max_count: usize::MAX }), on_change: None, watches: Mutex::default() }
    }

    /// A jar for a profile: limits of `budget` bytes and `max_count` cookies, and a hook that is
    /// called after every change that touches a cookie with an expiry.
    pub(crate) fn persistent(budget: usize, max_count: usize, on_change: ChangeHook) -> Self {
        MemoryCookieJar {
            jar: Mutex::new(Jar { cookies: Vec::new(), used: 0, budget, seq: 0, max_count }),
            on_change: Some(on_change),
            watches: Mutex::default(),
        }
    }

    fn changed(&self) {
        if let Some(h) = &self.on_change {
            h();
        }
    }

    /// Has someone hear of changes for as long as it is there.
    pub fn watch(&self, who: std::sync::Weak<dyn CookieWatch>) {
        let mut all = self.watches.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|w| w.strong_count() > 0);
        all.push(who);
    }

    fn tell(&self, site: Option<&str>) {
        let all: Vec<_> = {
            let all = self.watches.lock().unwrap_or_else(|e| e.into_inner());
            all.iter().filter_map(std::sync::Weak::upgrade).collect()
        };
        for w in all {
            w.changed(site);
        }
    }

    /// Loads cookies read from a profile file, oldest first. Expired cookies, session cookies,
    /// and what does not fit the limits are skipped. Does not call the change hook.
    pub(crate) fn load_bulk(&self, items: Vec<CookieInfo>, now: SystemTime) {
        let mut j = self.jar();
        let mut per_domain: std::collections::HashMap<(Option<String>, String), usize> = std::collections::HashMap::new();
        for info in items {
            if expired(&info, now) || info.expires.is_none() || info.name.is_empty() {
                continue;
            }
            let n = per_domain.entry((info.partition.clone(), info.domain.clone())).or_insert(0);
            if *n >= MAX_PER_DOMAIN {
                continue;
            }
            let cost = cost_of(&info);
            if j.used + cost > j.budget || j.cookies.len() >= j.max_count {
                continue;
            }
            *n += 1;
            j.seq += 1;
            let seq = j.seq;
            j.used += cost;
            j.cookies.push(Stored { info, created: seq, last_access: seq, cost });
        }
    }

    /// The cookies a profile writes to disk: unexpired ones with an expiry (session cookies
    /// are never persisted), in creation order.
    pub(crate) fn persistent_cookies(&self) -> Vec<CookieInfo> {
        let now = SystemTime::now();
        let j = self.jar();
        let mut v: Vec<&Stored> = j.cookies.iter().filter(|c| c.info.expires.is_some() && !expired(&c.info, now)).collect();
        v.sort_by_key(|c| c.created);
        v.into_iter().map(|c| c.info.clone()).collect()
    }

    /// Removes the cookies of `site` (a registrable domain, also matching its subdomains), and what
    /// others stored under it as the top-level site.
    pub(crate) fn remove_site(&self, site: &str) {
        let mut j = self.jar();
        let mut removed_persistent = false;
        let mut used = j.used;
        j.cookies.retain(|c| {
            let d = c.info.domain.trim_start_matches('.');
            let hit = d == site
                || d.ends_with(&format!(".{site}"))
                || c.info.partition.as_deref().is_some_and(|p| crate::profile::site_of_key(p) == site);
            if hit {
                used -= c.cost;
                removed_persistent |= c.info.expires.is_some();
            }
            !hit
        });
        j.used = used;
        drop(j);
        if removed_persistent {
            self.changed();
        }
        // Also those of others below it.
        self.tell(None);
    }

    fn jar(&self) -> MutexGuard<'_, Jar> {
        self.jar.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Number of stored cookies (expired ones are removed lazily).
    pub fn len(&self) -> usize {
        self.jar().cookies.len()
    }

    /// True when no cookie is stored.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Approximate bytes held.
    pub fn used_bytes(&self) -> usize {
        self.jar().used
    }

    /// Remove all cookies.
    pub fn clear(&self) {
        let mut j = self.jar();
        let had_persistent = j.cookies.iter().any(|c| c.info.expires.is_some());
        j.cookies.clear();
        j.used = 0;
        drop(j);
        if had_persistent {
            self.changed();
        }
        self.tell(None);
    }

    /// Copies of all unexpired cookies, oldest first.
    pub fn snapshot(&self) -> Vec<CookieInfo> {
        let now = SystemTime::now();
        let j = self.jar();
        let mut v: Vec<&Stored> = j.cookies.iter().filter(|c| !expired(&c.info, now)).collect();
        v.sort_by_key(|c| c.created);
        v.into_iter().map(|c| c.info.clone()).collect()
    }

    /// The `Cookie` header value for `url` in the given request context.
    pub fn cookie_header(&self, url: &Url, ctx: CookieContext) -> Option<String> {
        self.header_at(url, ctx, false, SystemTime::now())
    }

    /// The `Cookie` header value for a request on a page with a known top-level site.
    pub fn cookie_header_in(&self, url: &Url, ctx: CookieContext, partition: &CookiePartition) -> Option<String> {
        self.header_view(url, ctx, false, &partition.view(url), SystemTime::now())
    }

    /// What `document.cookie` would return: like [`cookie_header`](Self::cookie_header)
    /// for a same-site context, without `HttpOnly` cookies.
    pub fn cookies_for_script(&self, url: &Url) -> Option<String> {
        self.header_at(url, CookieContext::SameSite, true, SystemTime::now())
    }

    /// [`cookies_for_script`](Self::cookies_for_script) for a document in a frame: `ctx` is
    /// [`CookieContext::CrossSiteSubresource`] when an ancestor is of another site.
    pub fn cookies_for_script_in(&self, url: &Url, ctx: CookieContext, partition: &CookiePartition) -> Option<String> {
        self.header_view(url, ctx, true, &partition.view(url), SystemTime::now())
    }

    /// `document.cookie = value`: like a `Set-Cookie` header but cookies with the
    /// `HttpOnly` attribute are refused, and an existing `HttpOnly` cookie is never replaced.
    pub fn set_from_script(&self, url: &Url, set_cookie: &str) -> bool {
        self.store_at(url, set_cookie, true, SystemTime::now())
    }

    /// [`set_from_script`](Self::set_from_script) for a document in a frame, see
    /// [`cookies_for_script_in`](Self::cookies_for_script_in).
    pub fn set_from_script_in(&self, url: &Url, set_cookie: &str, ctx: CookieContext, partition: &CookiePartition) -> bool {
        self.store_view(url, set_cookie, true, ctx, &partition.view(url), SystemTime::now())
    }

    /// Store one `Set-Cookie` value as if received at `now`. Returns whether it was accepted.
    pub fn store_at(&self, url: &Url, set_cookie: &str, from_script: bool, now: SystemTime) -> bool {
        let ctx = CookieContext::SameSite;
        self.store_view(url, set_cookie, from_script, ctx, &View::unknown(url, ctx), now)
    }

    fn store_view(&self, url: &Url, set_cookie: &str, from_script: bool, ctx: CookieContext, view: &View, now: SystemTime) -> bool {
        let done = self.put(url, set_cookie, from_script, ctx, view, now);
        if let Some(host) = host_of(url) {
            // Also if it was refused: the old one may be gone.
            self.tell(Some(registrable_domain(&host).unwrap_or(&host)));
        }
        done
    }

    fn put(&self, url: &Url, set_cookie: &str, from_script: bool, ctx: CookieContext, view: &View, now: SystemTime) -> bool {
        let Some(parsed) = parse_set_cookie(set_cookie, url, now) else { return false };
        if from_script && parsed.http_only {
            return false;
        }
        let secure_origin = url.scheme() == "https";
        if parsed.secure && !secure_origin {
            return false;
        }
        // RFC 6265bis section 5.7: a cross-site sub-resource sets `SameSite=None` cookies only.
        if ctx == CookieContext::CrossSiteSubresource && parsed.same_site != SameSite::None {
            return false;
        }
        let partition = if parsed.partitioned || !view.ordinary {
            // Without a top-level site it would become global third-party state.
            let Some(k) = &view.key else { return false };
            Some(k.clone())
        } else {
            None
        };
        let mut j = self.jar();
        // RFC 6265bis section 5.7: an insecure origin must not set a cookie that overwrites a
        // `Secure` one, or stands beside it wherever it is sent.
        if !secure_origin {
            let shadows = |k: &CookieInfo| {
                k.secure
                    && k.name == parsed.name
                    && k.partition == partition
                    && (domain_match(&parsed.domain, &k.domain, false) || domain_match(&k.domain, &parsed.domain, false))
                    && path_match(&parsed.path, &k.path)
            };
            if j.cookies.iter().any(|c| shadows(&c.info) && !expired(&c.info, now)) {
                return false;
            }
        }
        let same = |c: &Stored| {
            c.info.partition == partition && c.info.name == parsed.name && c.info.domain == parsed.domain && c.info.host_only == parsed.host_only && c.info.path == parsed.path
        };
        let existing = j.cookies.iter().position(same);
        let mut dirty = parsed.expires.is_some();
        if let Some(i) = existing {
            // Scripts must not overwrite HttpOnly.
            if from_script && j.cookies[i].info.http_only {
                return false;
            }
        }
        // Remove the old cookie (keeping its creation order), then add the new one unless it is already expired.
        let created = match existing {
            Some(i) => {
                let old = j.cookies.remove(i);
                j.used -= old.cost;
                dirty |= old.info.expires.is_some();
                old.created
            }
            None => {
                j.seq += 1;
                j.seq
            }
        };
        let info = CookieInfo {
            name: parsed.name,
            value: parsed.value,
            domain: parsed.domain,
            host_only: parsed.host_only,
            path: parsed.path,
            secure: parsed.secure,
            http_only: parsed.http_only,
            same_site: parsed.same_site,
            expires: parsed.expires,
            partition: partition.clone(),
        };
        if expired(&info, now) {
            drop(j);
            if dirty {
                self.changed();
            }
            return true; // accepted: it deleted the cookie
        }
        let cost = cost_of(&info);
        if j.budget == 0 || cost > j.budget / 2 {
            drop(j);
            if dirty {
                self.changed();
            }
            return false;
        }
        j.seq += 1;
        let last_access = j.seq;
        j.used += cost;
        let domain = info.domain.clone();
        j.cookies.push(Stored { info, created, last_access, cost });
        // Per-domain limit (of this partition, like the next two).
        let in_domain = |c: &Stored| c.info.domain == domain && c.info.partition == partition;
        while j.cookies.iter().filter(|c| in_domain(c)).count() > MAX_PER_DOMAIN {
            dirty |= evict_scoped(&mut j, now, &in_domain);
        }
        // Per registrable domain.
        let site = registrable_domain(&domain).unwrap_or(&domain).to_string();
        let in_site = |c: &Stored| c.info.partition == partition && registrable_domain(&c.info.domain).unwrap_or(&c.info.domain) == site;
        let max_bytes = if partition.is_some() { MAX_PARTITION_BYTES } else { usize::MAX };
        loop {
            let (n, bytes) = j.cookies.iter().filter(|c| in_site(c)).fold((0, 0usize), |(n, b), c| (n + 1, b + c.cost));
            if n <= MAX_PER_SITE && bytes <= max_bytes {
                break;
            }
            dirty |= evict_scoped(&mut j, now, &in_site);
        }
        // Total count and byte budget.
        while (j.used > j.budget || j.cookies.len() > j.max_count) && !j.cookies.is_empty() {
            dirty |= evict_scoped(&mut j, now, &|_| true);
        }
        drop(j);
        if dirty {
            self.changed();
        }
        true
    }

    fn header_at(&self, url: &Url, ctx: CookieContext, script: bool, now: SystemTime) -> Option<String> {
        self.header_view(url, ctx, script, &View::unknown(url, ctx), now)
    }

    fn header_view(&self, url: &Url, ctx: CookieContext, script: bool, view: &View, now: SystemTime) -> Option<String> {
        if !matches!(url.scheme(), "http" | "https") {
            return None;
        }
        let host = host_of(url)?;
        let is_ip = !matches!(url.host(), Some(Host::Domain(_)));
        let https = url.scheme() == "https";
        let path = if url.path().is_empty() { "/" } else { url.path() };
        let mut j = self.jar();
        j.cookies.retain(|c| !expired(&c.info, now));
        let used: usize = j.cookies.iter().map(|c| c.cost).sum();
        j.used = used;
        let mut hits: Vec<usize> = Vec::new();
        for (i, c) in j.cookies.iter().enumerate() {
            let k = &c.info;
            let domain_ok = if k.host_only { host == k.domain } else { domain_match(&host, &k.domain, is_ip) };
            if !view.sees(k) || !domain_ok || !path_match(path, &k.path) || (k.secure && !https) || (script && k.http_only) {
                continue;
            }
            let site_ok = matches!(
                (ctx, k.same_site),
                (CookieContext::SameSite, _) | (_, SameSite::None) | (CookieContext::CrossSiteNavigation, SameSite::Lax)
            );
            if site_ok {
                hits.push(i);
            }
        }
        if hits.is_empty() {
            return None;
        }
        // Longer paths first, then earlier creation (RFC 6265bis section 5.8.3 step 2).
        hits.sort_by(|&a, &b| {
            let (x, y) = (&j.cookies[a], &j.cookies[b]);
            y.info.path.len().cmp(&x.info.path.len()).then(x.created.cmp(&y.created))
        });
        j.seq += 1;
        let stamp = j.seq;
        let mut out = String::new();
        for i in hits {
            let c = &mut j.cookies[i];
            c.last_access = stamp;
            if !out.is_empty() {
                out.push_str("; ");
            }
            out.push_str(&c.info.name);
            out.push('=');
            out.push_str(&c.info.value);
        }
        Some(out)
    }
}

impl CookieJar for MemoryCookieJar {
    fn cookies_in(&self, url: &Url, ctx: CookieContext) -> Option<String> {
        self.cookie_header(url, ctx)
    }

    fn store_in(&self, url: &Url, set_cookie: &[String], ctx: CookieContext) {
        let (now, view) = (SystemTime::now(), View::unknown(url, ctx));
        for sc in set_cookie {
            self.store_view(url, sc, false, ctx, &view, now);
        }
    }

    fn cookies_partitioned(&self, url: &Url, ctx: CookieContext, partition: &CookiePartition) -> Option<String> {
        self.cookie_header_in(url, ctx, partition)
    }

    fn store_partitioned(&self, url: &Url, set_cookie: &[String], ctx: CookieContext, partition: &CookiePartition) {
        let (now, view) = (SystemTime::now(), partition.view(url));
        for sc in set_cookie {
            self.store_view(url, sc, false, ctx, &view, now);
        }
    }

    fn cookies_for(&self, url: &Url) -> Option<String> {
        self.cookie_header(url, CookieContext::SameSite)
    }

    fn store(&self, url: &Url, set_cookie: &[String]) {
        let now = SystemTime::now();
        for sc in set_cookie {
            self.store_at(url, sc, false, now);
        }
    }
}

impl std::fmt::Debug for MemoryCookieJar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let j = self.jar();
        f.debug_struct("MemoryCookieJar").field("cookies", &j.cookies.len()).field("bytes", &j.used).finish()
    }
}

fn expired(c: &CookieInfo, now: SystemTime) -> bool {
    c.expires.is_some_and(|e| e <= now)
}

/// What a cookie counts against the budgets.
fn cost_of(c: &CookieInfo) -> usize {
    c.name.len() + c.value.len() + c.domain.len() + c.path.len() + c.partition.as_ref().map_or(0, String::len) + 96
}

/// Drop one cookie of a scope: an expired one first, else the least recently used. Returns whether
/// it had an expiry.
fn evict_scoped(j: &mut Jar, now: SystemTime, in_scope: &dyn Fn(&Stored) -> bool) -> bool {
    let victim = j
        .cookies
        .iter()
        .enumerate()
        .filter(|(_, c)| in_scope(c))
        .min_by_key(|(_, c)| (!expired(&c.info, now), c.last_access))
        .map(|(i, _)| i);
    if let Some(i) = victim {
        let c = j.cookies.remove(i);
        j.used -= c.cost;
        return c.info.expires.is_some();
    }
    false
}

fn host_of(url: &Url) -> Option<String> {
    match url.host()? {
        Host::Domain(d) => Some(d.trim_end_matches('.').to_ascii_lowercase()),
        Host::Ipv4(a) => Some(a.to_string()),
        Host::Ipv6(a) => Some(a.to_string()),
    }
}

/// RFC 6265bis section 5.1.3.
fn domain_match(host: &str, domain: &str, host_is_ip: bool) -> bool {
    if host == domain {
        return true;
    }
    !host_is_ip && host.len() > domain.len() && host.ends_with(domain) && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
}

/// RFC 6265bis section 5.1.4.
fn path_match(request_path: &str, cookie_path: &str) -> bool {
    if request_path == cookie_path {
        return true;
    }
    request_path.starts_with(cookie_path)
        && (cookie_path.ends_with('/') || request_path.as_bytes().get(cookie_path.len()) == Some(&b'/'))
}

/// RFC 6265bis section 5.1.4, default-path.
fn default_path(request_path: &str) -> String {
    if !request_path.starts_with('/') {
        return "/".into();
    }
    match request_path.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => request_path[..i].to_string(),
    }
}

/// Whether nobody owns `domain` as a whole (`com`, `co.uk`, `github.io`), after the Public
/// Suffix List. Expects a lower-case ASCII name without a trailing dot.
pub fn is_public_suffix(domain: &str) -> bool {
    !domain.is_empty() && psl::suffix_str(domain).is_some_and(|s| s == domain)
}

/// The part of a host name that one party owns: its public suffix plus one label
/// (`a.b.example.co.uk` gives `example.co.uk`). `None` for public suffixes and IP addresses.
pub fn registrable_domain(host: &str) -> Option<&str> {
    if host.starts_with('[') || host.parse::<std::net::IpAddr>().is_ok() {
        return None;
    }
    psl::domain_str(host.trim_end_matches('.'))
}

struct Parsed {
    name: String,
    value: String,
    domain: String,
    host_only: bool,
    path: String,
    secure: bool,
    http_only: bool,
    same_site: SameSite,
    expires: Option<SystemTime>,
    /// `Partitioned` (CHIPS).
    partitioned: bool,
}

fn has_forbidden_control(s: &str) -> bool {
    s.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7f)
}

fn parse_set_cookie(header: &str, url: &Url, now: SystemTime) -> Option<Parsed> {
    if header.len() > MAX_SET_COOKIE || has_forbidden_control(header) || !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = host_of(url)?;
    let is_ip = !matches!(url.host(), Some(Host::Domain(_)));
    let (pair, attrs) = match header.split_once(';') {
        Some((p, a)) => (p, a),
        None => (header, ""),
    };
    let (name, value) = pair.split_once('=')?;
    let (name, value) = (name.trim(), value.trim());
    if name.is_empty() || name.len() + value.len() > MAX_NAME_VALUE {
        return None;
    }
    let mut domain_attr: Option<String> = None;
    let mut path_attr = None;
    let mut secure = false;
    let mut http_only = false;
    let mut partitioned = false;
    let mut same_site = SameSite::Lax;
    let mut expires: Option<SystemTime> = None;
    let mut max_age: Option<i64> = None;
    for raw in attrs.split(';') {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let (k, v) = match raw.split_once('=') {
            Some((k, v)) => (k.trim(), v.trim()),
            None => (raw, ""),
        };
        if v.len() > MAX_ATTR_VALUE {
            continue;
        }
        match k.to_ascii_lowercase().as_str() {
            "expires" => {
                if let Some(t) = parse_cookie_date(v) {
                    expires = Some(t);
                }
            }
            "max-age" => {
                let digits = v.strip_prefix('-').unwrap_or(v);
                if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                    max_age = Some(match v.parse::<i64>() {
                        Ok(n) => n,
                        Err(_) => {
                            if v.starts_with('-') {
                                i64::MIN
                            } else {
                                i64::MAX
                            }
                        }
                    });
                }
            }
            "domain" => {
                let d = v.strip_prefix('.').unwrap_or(v).to_ascii_lowercase();
                domain_attr = if d.is_empty() { None } else { Some(d) };
            }
            "path" => path_attr = Some(v),
            "secure" => secure = true,
            "httponly" => http_only = true,
            "partitioned" => partitioned = true,
            "samesite" => {
                same_site = match v.to_ascii_lowercase().as_str() {
                    "strict" => SameSite::Strict,
                    "none" => SameSite::None,
                    _ => SameSite::Lax,
                }
            }
            _ => {}
        }
    }
    // Max-Age wins over Expires; both capped to 400 days.
    let expires = match max_age {
        Some(n) if n <= 0 => Some(SystemTime::UNIX_EPOCH),
        Some(n) => Some(now + Duration::from_secs((n as u64).min(MAX_LIFETIME.as_secs()))),
        None => expires.map(|e| e.min(now + MAX_LIFETIME)),
    };
    let has_domain_attr = domain_attr.is_some();
    let (domain, host_only) = match domain_attr {
        // RFC 6265bis 5.7: a public suffix equal to the host is treated as no Domain attribute.
        Some(d) if d == host && (is_ip || is_public_suffix(&d)) => (host.clone(), true),
        Some(d) => {
            if is_ip || is_public_suffix(&d) || !domain_match(&host, &d, false) {
                return None;
            }
            (d, false)
        }
        None => (host.clone(), true),
    };
    let path = match path_attr {
        Some(v) if v.starts_with('/') => v.to_string(),
        _ => default_path(url.path()),
    };
    if (same_site == SameSite::None || partitioned) && !secure {
        return None;
    }
    // Name prefixes (RFC 6265bis section 4.1.3).
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("__secure-") && !secure {
        return None;
    }
    // RFC 6265bis 5.7 step 21 requires both a Path attribute and an effective path of "/".
    if lower.starts_with("__host-") && (!secure || has_domain_attr || path_attr.is_none() || path != "/") {
        return None;
    }
    Some(Parsed { name: name.to_string(), value: value.to_string(), domain, host_only, path, secure, http_only, same_site, expires, partitioned })
}

/// Cookie date parsing, RFC 6265bis section 5.1.1 (lenient token algorithm).
pub(crate) fn parse_cookie_date(s: &str) -> Option<SystemTime> {
    let is_delim = |c: char| matches!(c, '\t' | ' '..='/' | ';'..='@' | '['..='`' | '{'..='~');
    type Hms = (u32, u32, u32);
    let (mut time, mut day, mut month, mut year): (Option<Hms>, Option<u32>, Option<u32>, Option<i64>) = (None, None, None, None);
    for tok in s.split(is_delim).filter(|t| !t.is_empty()) {
        if time.is_none() {
            if let Some(t) = parse_hms(tok) {
                time = Some(t);
                continue;
            }
        }
        if day.is_none() {
            if let Some(d) = leading_digits(tok, 1, 2) {
                day = Some(d as u32);
                continue;
            }
        }
        if month.is_none() && tok.len() >= 3 && tok.is_char_boundary(3) {
            let m = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"]
                .iter()
                .position(|m| tok[..3].eq_ignore_ascii_case(m));
            if let Some(m) = m {
                month = Some(m as u32 + 1);
                continue;
            }
        }
        if year.is_none() {
            if let Some(y) = leading_digits(tok, 2, 4) {
                year = Some(y as i64);
            }
        }
    }
    let ((h, mi, se), day, month, mut year) = (time?, day?, month?, year?);
    if (70..=99).contains(&year) {
        year += 1900;
    } else if (0..=69).contains(&year) {
        year += 2000;
    }
    if !(1..=31).contains(&day) || year < 1601 || h > 23 || mi > 59 || se > 59 {
        return None;
    }
    let secs = civil_to_unix(year, month as i64, day as i64, h as u64, mi as u64, se as u64);
    match secs {
        Some(s) => Some(SystemTime::UNIX_EPOCH + Duration::from_secs(s)),
        // Before 1970: already expired.
        None => Some(SystemTime::UNIX_EPOCH),
    }
}

/// `n` to `max` leading ASCII digits (the token may continue with a non-digit).
fn leading_digits(tok: &str, min: usize, max: usize) -> Option<u64> {
    let n = tok.bytes().take_while(u8::is_ascii_digit).count();
    if n < min || n > max {
        return None;
    }
    tok[..n].parse().ok()
}

fn parse_hms(tok: &str) -> Option<(u32, u32, u32)> {
    let mut parts = tok.splitn(3, ':');
    let h = leading_digits(parts.next()?, 1, 2)?;
    let m = leading_digits(parts.next()?, 1, 2)?;
    let s = leading_digits(parts.next()?, 1, 2)?;
    Some((h as u32, m as u32, s as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn t(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    const NOW: u64 = 1_800_000_000;

    fn header(jar: &MemoryCookieJar, url: &str) -> Option<String> {
        jar.header_at(&u(url), CookieContext::SameSite, false, t(NOW))
    }

    #[test]
    fn date_formats() {
        assert_eq!(parse_cookie_date("Sun, 06 Nov 1994 08:49:37 GMT"), Some(t(784_111_777)));
        assert_eq!(parse_cookie_date("Sunday, 06-Nov-94 08:49:37 GMT"), Some(t(784_111_777)));
        assert_eq!(parse_cookie_date("Sun Nov  6 08:49:37 1994"), Some(t(784_111_777)));
        assert_eq!(parse_cookie_date("6 nov 2094 8:9:7"), Some(t(civil(2094, 11, 6, 8, 9, 7))));
        assert_eq!(parse_cookie_date("nonsense"), None);
        assert_eq!(parse_cookie_date("Sun, 32 Nov 1994 08:49:37 GMT"), None);
        assert_eq!(parse_cookie_date("Sun, 06 Nov 1994 25:49:37 GMT"), None);
    }

    fn civil(y: i64, m: i64, d: i64, h: u64, mi: u64, s: u64) -> u64 {
        civil_to_unix(y, m, d, h, mi, s).unwrap()
    }

    #[test]
    fn basic_set_and_get_with_path_and_domain_matching() {
        let jar = MemoryCookieJar::new();
        let url = u("http://www.example.com/a/b/c");
        assert!(jar.store_at(&url, "a=1", false, t(NOW)));
        assert!(jar.store_at(&url, "b=2; Path=/", false, t(NOW)));
        assert!(jar.store_at(&url, "c=3; Domain=example.com; Path=/a", false, t(NOW)));
        // Default path of /a/b/c is /a/b.
        // Order: longer path first (a: /a/b, c: /a, b: /).
        assert_eq!(header(&jar, "http://www.example.com/a/b/x").as_deref(), Some("a=1; c=3; b=2"));
        // /a/bc does not path-match /a/b.
        assert_eq!(header(&jar, "http://www.example.com/a/bc").as_deref(), Some("c=3; b=2"));
        // Domain cookie reaches sibling hosts, host-only ones do not.
        assert_eq!(header(&jar, "http://other.example.com/a/").as_deref(), Some("c=3"));
        assert_eq!(header(&jar, "http://example.com/a/").as_deref(), Some("c=3"));
        assert_eq!(header(&jar, "http://notexample.com/a/"), None);
        assert_eq!(header(&jar, "ftp://www.example.com/"), None);
    }

    #[test]
    fn rejects_foreign_and_public_suffix_domains() {
        let jar = MemoryCookieJar::new();
        let url = u("https://www.example.co.uk/");
        for bad in [
            "a=1; Domain=other.com",
            "a=1; Domain=com",
            "a=1; Domain=co.uk",
            "a=1; Domain=uk",
            "a=1; Domain=ample.co.uk",
            "=novalue",
            "novalue",
            "a=1\u{1}2",
        ] {
            assert!(!jar.store_at(&url, bad, false, t(NOW)), "{bad}");
        }
        assert!(jar.is_empty());
        assert!(jar.store_at(&url, "a=1; Domain=example.co.uk", false, t(NOW)));
        // IP hosts: a Domain attribute is only allowed if it is the host itself.
        let ip = u("http://127.0.0.1/");
        assert!(!jar.store_at(&ip, "x=1; Domain=0.0.1", false, t(NOW)));
        assert!(jar.store_at(&ip, "x=1; Domain=127.0.0.1", false, t(NOW)));
        // A Domain equal to a bare-label host (localhost) is accepted as host-only.
        assert!(jar.store_at(&u("http://localhost/"), "y=1; Domain=localhost", false, t(NOW)));
        assert!(jar.snapshot().iter().find(|c| c.name == "y").unwrap().host_only);
    }

    #[test]
    fn domain_equal_to_the_request_host_still_reaches_subdomains() {
        let jar = MemoryCookieJar::new();
        assert!(jar.store_at(&u("https://example.com/"), "d=1; Domain=example.com", false, t(NOW)));
        assert!(jar.store_at(&u("https://example.com/"), "h=1", false, t(NOW)));
        let c = jar.snapshot();
        assert!(!c.iter().find(|c| c.name == "d").unwrap().host_only);
        assert!(c.iter().find(|c| c.name == "h").unwrap().host_only);
        assert_eq!(header(&jar, "https://www.example.com/").as_deref(), Some("d=1"));
        assert_eq!(header(&jar, "https://example.com/").as_deref(), Some("d=1; h=1"));
        // A leading dot is ignored.
        assert!(jar.store_at(&u("https://example.com/"), "e=1; Domain=.example.com", false, t(NOW)));
        assert_eq!(header(&jar, "https://a.b.example.com/").as_deref(), Some("d=1; e=1"));
    }

    #[test]
    fn expiry_max_age_and_deletion() {
        let jar = MemoryCookieJar::new();
        let url = u("http://a.test/");
        assert!(jar.store_at(&url, "s=1", false, t(NOW)));
        assert!(jar.store_at(&url, "e=1; Expires=Sun, 06 Nov 1994 08:49:37 GMT", false, t(NOW)));
        assert!(jar.store_at(&url, "m=1; Max-Age=100", false, t(NOW)));
        // Max-Age beats Expires.
        assert!(jar.store_at(&url, "w=1; Max-Age=100; Expires=Sun, 06 Nov 1994 08:49:37 GMT", false, t(NOW)));
        assert_eq!(jar.len(), 3);
        assert_eq!(jar.header_at(&url, CookieContext::SameSite, false, t(NOW + 50)).as_deref(), Some("s=1; m=1; w=1"));
        assert_eq!(jar.header_at(&url, CookieContext::SameSite, false, t(NOW + 101)).as_deref(), Some("s=1"));
        assert_eq!(jar.len(), 1);
        // Max-Age=0 and negative delete.
        assert!(jar.store_at(&url, "s=gone; Max-Age=0", false, t(NOW)));
        assert!(jar.is_empty());
        assert!(jar.store_at(&url, "z=1; Max-Age=-5", false, t(NOW)));
        assert!(jar.is_empty());
        // Huge lifetimes are capped at 400 days.
        assert!(jar.store_at(&url, "big=1; Max-Age=99999999999999999999", false, t(NOW)));
        let e = jar.snapshot()[0].expires.unwrap();
        assert_eq!(e, t(NOW + 400 * 86_400));
    }

    #[test]
    fn secure_httponly_and_prefixes() {
        let jar = MemoryCookieJar::new();
        let https = u("https://a.test/");
        let http = u("http://a.test/");
        assert!(!jar.store_at(&http, "a=1; Secure", false, t(NOW)));
        assert!(jar.store_at(&https, "a=1; Secure; HttpOnly", false, t(NOW)));
        assert_eq!(header(&jar, "https://a.test/").as_deref(), Some("a=1"));
        assert_eq!(header(&jar, "http://a.test/"), None);
        assert_eq!(jar.cookies_for_script(&https), None);
        // An insecure origin cannot clobber a Secure cookie of the same name.
        assert!(!jar.store_at(&http, "a=evil", false, t(NOW)));
        assert_eq!(header(&jar, "https://a.test/").as_deref(), Some("a=1"));
        // Scripts cannot set or replace HttpOnly cookies.
        assert!(!jar.store_at(&https, "h=1; HttpOnly", true, t(NOW)));
        assert!(!jar.store_at(&https, "a=2; Secure", true, t(NOW)));
        // Prefixes.
        assert!(!jar.store_at(&https, "__Secure-x=1", false, t(NOW)));
        assert!(jar.store_at(&https, "__Secure-x=1; Secure", false, t(NOW)));
        assert!(!jar.store_at(&https, "__Host-y=1; Secure; Domain=a.test; Path=/", false, t(NOW)));
        assert!(!jar.store_at(&https, "__Host-z=1; Secure; Path=/x", false, t(NOW)));
        assert!(jar.store_at(&https, "__Host-z=1; Secure; Path=/", false, t(NOW)));
        // Script-visible view excludes HttpOnly.
        assert_eq!(jar.cookies_for_script(&https).as_deref(), Some("__Secure-x=1; __Host-z=1"));
    }

    #[test]
    fn host_prefix_requires_a_path_attribute() {
        let jar = MemoryCookieJar::new();
        let start = u("https://a.test/start");
        assert!(jar.store_at(&start, "plain=1; Secure", false, t(NOW)));
        assert_eq!(header(&jar, "https://a.test/").as_deref(), Some("plain=1"));
        assert!(jar.store_at(&start, "__Host-a=1; Secure; Path=/", false, t(NOW)));
        assert!(!jar.store_at(&start, "__Host-b=1; Secure; Path=/dir", false, t(NOW)));
        assert!(jar.store_at(&start, "__Host-c=1; Secure; Path=/dir; pAtH=/", false, t(NOW)));
        assert!(!jar.store_at(&start, "__Host-d=1; Secure; Path=/; Path=/dir", false, t(NOW)));
        assert!(!jar.store_at(&u("https://a.test/"), "__Host-e=1; Secure", false, t(NOW)));
        assert!(!jar.store_at(&start, "__hOsT-f=1; Secure", false, t(NOW)));
    }

    #[test]
    fn host_prefix_uses_the_effective_value_of_a_present_path() {
        let jar = MemoryCookieJar::new();
        for line in ["__Host-a=1; Secure; Path=", "__Host-b=1; Secure; Path=relative"] {
            assert!(jar.store_at(&u("https://a.test/start"), line, false, t(NOW)));
            assert!(!jar.store_at(&u("https://a.test/dir/start"), line, false, t(NOW)));
        }
    }

    #[test]
    fn missing_path_cannot_replace_or_delete_a_host_cookie() {
        let url = "https://a.test/start";
        for line in ["__Host-id=new; Secure", "__Host-id=; Secure; Max-Age=0"] {
            let jar = MemoryCookieJar::new();
            assert!(jar.store_at(&u(url), "__Host-id=old; Secure; Path=/", false, t(NOW)));
            let accepted = jar.store_at(&u(url), line, false, t(NOW));
            assert_eq!(header(&jar, url).as_deref(), Some("__Host-id=old"), "{line}");
            assert!(!accepted, "{line}");
            assert!(jar.store_at(&u(url), "__Host-id=; Secure; Path=/; Max-Age=0", false, t(NOW)));
            assert!(jar.snapshot().is_empty());
        }
    }

    #[test]
    fn scripts_also_need_a_path_attribute_for_host_cookies() {
        let jar = MemoryCookieJar::new();
        let start = u("https://a.test/start");
        assert!(jar.set_from_script(&start, "__Host-ok=1; Secure; Path=/"));
        assert!(!jar.set_from_script(&start, "__HOST-bad=1; Secure"));
        assert_eq!(jar.cookies_for_script(&start).as_deref(), Some("__Host-ok=1"));
    }

    #[test]
    fn insecure_origins_cannot_shadow_secure_cookies() {
        // Set over https, set over http, whether that is allowed.
        let cases = [
            // The other way round between host and domain, up and down.
            (("https://a.test/", "s=1; Secure; Path=/"), ("http://a.test/", "s=2; Domain=a.test; Path=/"), false),
            (("https://a.test/", "s=1; Secure; Domain=a.test; Path=/"), ("http://a.test/", "s=2; Path=/"), false),
            (("https://a.test/", "s=1; Secure; Domain=a.test; Path=/"), ("http://b.a.test/", "s=2; Path=/"), false),
            (("https://b.a.test/", "s=1; Secure; Path=/"), ("http://c.a.test/", "s=2; Domain=a.test; Path=/"), false),
            (("https://b.a.test/", "s=1; Secure; Path=/"), ("http://c.a.test/", "s=2; Path=/"), true),
            (("https://a.test/", "s=1; Secure; Path=/"), ("http://ba.test/", "s=2; Path=/"), true),
            // The paths of the draft.
            (("https://a.test/", "s=1; Secure; Path=/login"), ("http://a.test/", "s=2; Path=/login"), false),
            (("https://a.test/", "s=1; Secure; Path=/login"), ("http://a.test/", "s=2; Path=/login/en"), false),
            (("https://a.test/", "s=1; Secure; Path=/login"), ("http://a.test/", "s=2; Path=/"), true),
            (("https://a.test/", "s=1; Secure; Path=/login"), ("http://a.test/", "s=2; Path=/foo"), true),
            // Another name, no `Secure`, a secure origin.
            (("https://a.test/", "s=1; Secure; Path=/"), ("http://a.test/", "S=2; Path=/x"), true),
            (("https://a.test/", "s=1; Path=/"), ("http://a.test/", "s=2; Path=/x"), true),
            (("https://a.test/", "s=1; Secure; Path=/"), ("https://a.test/", "s=2; Path=/x"), true),
        ];
        for ((at, first), (by, second), allowed) in cases {
            for script in [false, true] {
                let jar = MemoryCookieJar::new();
                assert!(jar.store_at(&u(at), first, false, t(NOW)));
                assert_eq!(jar.store_at(&u(by), second, script, t(NOW)), allowed, "{first} at {at}, then {second} at {by}");
            }
        }
        // Not to delete it either, but one that has ended is none.
        let jar = MemoryCookieJar::new();
        assert!(jar.store_at(&u("https://a.test/"), "s=1; Secure; Path=/; Max-Age=10", false, t(NOW)));
        assert!(!jar.store_at(&u("http://a.test/"), "s=; Path=/x; Max-Age=0", false, t(NOW)));
        assert!(jar.store_at(&u("http://a.test/"), "s=2; Path=/", false, t(NOW + 11)));
    }

    #[test]
    fn same_site_contexts() {
        let jar = MemoryCookieJar::new();
        let url = u("https://a.test/");
        for c in ["strict=1; SameSite=Strict", "lax=1; SameSite=Lax", "def=1", "none=1; SameSite=None; Secure"] {
            assert!(jar.store_at(&url, c, false, t(NOW)));
        }
        let h = |ctx| jar.header_at(&url, ctx, false, t(NOW)).unwrap_or_default();
        assert_eq!(h(CookieContext::SameSite), "strict=1; lax=1; def=1; none=1");
        assert_eq!(h(CookieContext::CrossSiteNavigation), "lax=1; def=1; none=1");
        assert_eq!(h(CookieContext::CrossSiteSubresource), "none=1");
    }

    #[test]
    fn cross_site_responses_and_insecure_none() {
        let jar = MemoryCookieJar::new();
        let url = u("https://a.test/");
        assert!(!jar.store_at(&url, "n=1; SameSite=None", false, t(NOW)));
        let all = ["a=1".to_string(), "b=1; SameSite=Lax".into(), "c=1; SameSite=None; Secure".into()];
        jar.store_in(&url, &all, CookieContext::CrossSiteSubresource);
        assert_eq!(jar.cookies_for(&url).as_deref(), Some("c=1"));
        jar.store_in(&url, &all, CookieContext::CrossSiteNavigation);
        assert_eq!(jar.len(), 3);
    }

    #[test]
    fn public_suffixes() {
        for s in ["com", "co.uk", "github.io", "uk", "unknowntld", "x.kawasaki.jp", "xn--p1ai"] {
            assert!(is_public_suffix(s), "{s}");
            assert_eq!(registrable_domain(s), None, "{s}");
        }
        for (host, site) in [
            ("a.b.example.co.uk", Some("example.co.uk")),
            ("example.com", Some("example.com")),
            ("me.github.io", Some("me.github.io")),
            ("a.test", Some("a.test")),
            ("www.a.test.", Some("a.test")),
            ("127.0.0.1", None),
            ("[::1]", None),
            ("", None),
        ] {
            assert_eq!(registrable_domain(host), site, "{host}");
            assert!(!is_public_suffix(host) || host.starts_with('['), "{host}");
        }
    }

    #[test]
    fn replacing_keeps_order_and_updates_value() {
        let jar = MemoryCookieJar::new();
        let url = u("http://a.test/");
        for c in ["a=1", "b=1", "a=2"] {
            assert!(jar.store_at(&url, c, false, t(NOW)));
        }
        assert_eq!(header(&jar, "http://a.test/").as_deref(), Some("a=2; b=1"));
        assert_eq!(jar.len(), 2);
    }

    #[test]
    fn budget_and_per_domain_limit() {
        let jar = MemoryCookieJar::with_budget(2_000);
        let url = u("http://a.test/");
        for i in 0..100 {
            jar.store_at(&url, &format!("c{i}=v"), false, t(NOW));
            assert!(jar.used_bytes() <= 2_000);
        }
        assert!(jar.len() <= MAX_PER_DOMAIN && jar.len() > 5);
        // Newest survive; the oldest were evicted.
        let names: Vec<String> = jar.snapshot().into_iter().map(|c| c.name).collect();
        assert!(names.contains(&"c99".to_string()) && !names.contains(&"c0".to_string()));
        // One huge cookie does not fit.
        assert!(!jar.store_at(&url, &format!("big={}", "x".repeat(3_000)), false, t(NOW)));
        // Oversized name/value and attribute values.
        let big = MemoryCookieJar::new();
        assert!(!big.store_at(&url, &format!("n={}", "x".repeat(5_000)), false, t(NOW)));
        assert!(big.store_at(&url, &format!("n=1; Path=/{}", "p".repeat(2_000)), false, t(NOW)));
        assert_eq!(big.snapshot()[0].path, "/"); // oversize attribute ignored, default path used
    }

    #[test]
    fn hostile_set_cookie_input() {
        let jar = MemoryCookieJar::new();
        let url = u("https://a.test/");
        // Huge headers are refused unparsed, whatever they hold: one long value, many attributes,
        // many separators.
        let t0 = std::time::Instant::now();
        for h in [
            format!("n={}", "x".repeat(10 << 20)),
            format!("n=1{}", "; A=b".repeat(2 << 20)),
            format!("n=1{}", ";".repeat(10 << 20)),
            format!("n=1; Path=/{}", "p".repeat(MAX_SET_COOKIE)),
        ] {
            assert!(!jar.store_at(&url, &h, false, t(NOW)));
        }
        assert!(t0.elapsed() < Duration::from_secs(1), "{:?}", t0.elapsed());
        assert!(jar.is_empty());
        // Control characters anywhere: refused; a tab is allowed.
        for h in ["a=1\r\nSet-Cookie: b=2", "a=1\u{0}", "a=\u{7f}", "a=1; Path=/\u{1b}", "a\u{8}b=1"] {
            assert!(!jar.store_at(&url, h, false, t(NOW)), "{h:?}");
        }
        assert!(jar.store_at(&url, "a=1\t2", false, t(NOW)));
        // Prefixes are case-insensitive and need Secure (and, for __Host-, no Domain and Path=/).
        for h in ["__SECURE-a=1", "__secure-a=1; Path=/", "__HOST-a=1; Secure; Domain=a.test; Path=/", "__host-a=1; Secure; Path=/x", "__Host-a=1; Path=/"] {
            assert!(!jar.store_at(&url, h, false, t(NOW)), "{h:?}");
        }
        assert!(jar.store_at(&url, "__HOST-ok=1; Secure; Path=/", false, t(NOW)));
        // A Secure cookie cannot be set from an insecure origin, so neither can a prefixed one.
        assert!(!jar.store_at(&u("http://a.test/"), "__Secure-x=1; Secure", false, t(NOW)));
        // SameSite defaults to Lax; unknown values too; None needs Secure.
        assert!(jar.store_at(&url, "d=1", false, t(NOW)));
        assert!(jar.store_at(&url, "e=1; SameSite=bogus", false, t(NOW)));
        assert!(!jar.store_at(&url, "f=1; SameSite=None", false, t(NOW)));
        let same = |n: &str| jar.snapshot().into_iter().find(|c| c.name == n).map(|c| c.same_site);
        assert_eq!((same("d"), same("e")), (Some(SameSite::Lax), Some(SameSite::Lax)));
        // Many attributes of the same kind: the last one wins, nothing breaks.
        assert!(jar.store_at(&url, "g=1; Path=/a; Path=/b; Max-Age=5; Max-Age=999999999999999999999999", false, t(NOW)));
        // Partitioned needs Secure, and (with no top-level site given) a same-site request.
        assert!(!jar.store_at(&url, "p=1; Partitioned", false, t(NOW)));
        let all = ["p=1; Secure; SameSite=None; Partitioned".to_string()];
        jar.store_in(&url, &all, CookieContext::CrossSiteSubresource);
        jar.store_in(&url, &all, CookieContext::CrossSiteNavigation);
        assert!(same("p").is_none(), "a partitioned cookie from a cross-site context must not become global");
        jar.store_in(&url, &all, CookieContext::SameSite);
        assert_eq!(same("p"), Some(SameSite::None));
    }

    #[test]
    fn partitioned_cookies_exist_under_one_top_level_site() {
        use CookieContext::{CrossSiteSubresource as Cross, SameSite as Same};
        let jar = MemoryCookieJar::new();
        let b = u("https://widget.b.com/");
        let (a, c) = (CookiePartition::first_party("https://www.a.com|https://widget.b.com|x"), CookiePartition::first_party("https://c.com/page"));
        jar.store_partitioned(&b, &["p=1; Secure; SameSite=None; Partitioned".into(), "g=1; Secure; SameSite=None".into()], Cross, &a);
        assert_eq!(jar.cookies_partitioned(&b, Cross, &a).as_deref(), Some("p=1; g=1"));
        assert_eq!(jar.cookies_partitioned(&b, Cross, &c).as_deref(), Some("g=1"));
        assert_eq!(jar.cookies_in(&b, Same).as_deref(), Some("g=1"), "b.com as the page itself is another partition");
        assert_eq!(jar.cookies_partitioned(&b, Same, &CookiePartition::top_level()).as_deref(), Some("g=1"));
        assert_eq!(jar.snapshot()[0].partition.as_deref(), Some("https://a.com"));
        // The scheme belongs to the site; the same name under two partitions is two cookies.
        assert_eq!(jar.cookies_partitioned(&b, Cross, &CookiePartition::first_party("http://a.com")).as_deref(), Some("g=1"));
        jar.store_partitioned(&b, &["p=2; Secure; SameSite=None; Partitioned".into()], Cross, &c);
        assert_eq!(jar.cookies_partitioned(&b, Cross, &a).as_deref(), Some("p=1; g=1"));
        assert_eq!(jar.cookies_partitioned(&b, Cross, &c).as_deref(), Some("g=1; p=2"));
        // Clearing the top-level site takes what others kept under it; clearing b.com takes all of it.
        jar.remove_site("a.com");
        assert_eq!(jar.cookies_partitioned(&b, Cross, &a).as_deref(), Some("g=1"));
        jar.remove_site("b.com");
        assert!(jar.is_empty());
    }

    #[test]
    fn third_parties_get_a_jar_per_top_level_site() {
        let jar = MemoryCookieJar::new();
        let b = u("https://b.com/");
        assert!(jar.set_from_script(&b, "own=1"));
        let (a, c) = (CookiePartition::third_party("https://a.com"), CookiePartition::third_party("https://c.com"));
        // The frame's own requests are same-site for the frame: any cookie works, none leaks.
        jar.store_partitioned(&b, &["sid=a".into()], CookieContext::SameSite, &a);
        assert!(jar.set_from_script_in(&b, "js=1", CookieContext::SameSite, &a));
        assert!(!jar.set_from_script_in(&b, "lax=1", CookieContext::CrossSiteSubresource, &a));
        assert_eq!(jar.cookies_for_script_in(&b, CookieContext::SameSite, &a).as_deref(), Some("sid=a; js=1"));
        assert_eq!(jar.cookies_for_script_in(&b, CookieContext::SameSite, &c), None);
        assert_eq!(jar.cookies_for_script(&b).as_deref(), Some("own=1"));
        assert!(a.is_third_party() && !CookiePartition::top_level().is_third_party());
        // Its share of the jar is bounded per top-level site.
        for i in 0..200 {
            jar.store_partitioned(&u(&format!("https://s{i}.b.com/")), &[format!("n{i}={}", "x".repeat(500))], CookieContext::SameSite, &a);
        }
        let bytes: usize = jar.snapshot().iter().filter(|c| c.partition.is_some()).map(cost_of).sum();
        assert!(bytes <= MAX_PARTITION_BYTES, "{bytes}");
        assert_eq!(jar.cookies_for(&b).as_deref(), Some("own=1"));
    }

    #[test]
    fn subdomains_do_not_multiply_the_per_site_limit() {
        let jar = MemoryCookieJar::new();
        let keep = u("https://victim.test/");
        assert!(jar.store_at(&keep, "keep=1", false, t(NOW)));
        // A site with unlimited subdomains tries to fill the jar.
        for i in 0..400 {
            jar.store_at(&u(&format!("https://s{i}.evil.test/")), "x=1; Domain=evil.test", false, t(NOW));
            jar.store_at(&u(&format!("https://s{i}.evil.test/")), &format!("h{i}=1"), false, t(NOW));
        }
        let evil = jar.snapshot().into_iter().filter(|c| c.domain.ends_with("evil.test")).count();
        assert!(evil <= MAX_PER_SITE, "{evil}");
        assert!(jar.snapshot().iter().any(|c| c.name == "keep"));
    }

    #[test]
    fn changes_are_told_by_site() {
        struct Heard(Mutex<Vec<Option<String>>>);
        impl CookieWatch for Heard {
            fn changed(&self, site: Option<&str>) {
                self.0.lock().unwrap().push(site.map(str::to_owned));
            }
        }
        let jar = MemoryCookieJar::new();
        let heard = std::sync::Arc::new(Heard(Mutex::default()));
        let weak = std::sync::Arc::downgrade(&heard);
        jar.watch(weak);
        jar.store(&u("https://a.b.example.com/"), &["s=1".to_string()]);
        jar.set_from_script(&u("http://127.0.0.1/"), "t=1");
        jar.clear();
        let told = std::mem::take(&mut *heard.0.lock().unwrap());
        assert_eq!(told, [Some("example.com".to_owned()), Some("127.0.0.1".to_owned()), None]);
        drop(heard);
        jar.clear();
    }

    #[test]
    fn trait_path_and_garbage_do_not_panic() {
        let jar = MemoryCookieJar::new();
        let url = u("https://a.test/x");
        jar.store(&url, &["a=1".into(), ";;;".into(), "=".into(), "b=2; Expires=; Max-Age=; Domain=; Path=; SameSite=".into(), "\u{0}".into()]);
        assert_eq!(jar.cookies_for(&url).as_deref(), Some("a=1; b=2"));
        let _ = parse_cookie_date("\u{1F600}\u{1F600}\u{1F600}:::");
        let _ = format!("{jar:?}");
    }
}
