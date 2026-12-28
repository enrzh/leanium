//! Documents inside of others (`<iframe>`): who may embed whom, what `sandbox`
//! takes away, and what third parties get to see.
//!
//! * The page around it decides with `frame-src` and `sandbox`; a secure page
//!   has no insecure frames, and a public one none from a private network.
//! * The document decides with `frame-ancestors` or `X-Frame-Options`; all
//!   documents around it count, not only the innermost.
//! * A document of another site than the page at the top, or below one, is a
//!   third party. What it caches and its cookies are its own on this page: they
//!   are neither those it has as a page itself nor those on pages of other sites.

use std::sync::Arc;

use lean_ipc::frame_want::Lent;
use lean_js::Sandbox;
use lean_net::{AddressPolicy, AddressSpace, Client, CookieContext, CookiePartition, Profile, Request, RequestCookies, Response};
use lean_style::Url;

use super::csp::{CspSubject, CspUse, Policy};
use crate::blocker::{Kind, Seen};
use super::fullscreen::Grants;
use super::navigate::Confinement;
use super::origin::{is_trustworthy, Origin};
use super::page::{is_of_extension, short, Inner, PageSecurity};

/// A document around another one.
#[derive(Clone, Debug)]
struct Around {
    url: Url,
    origin: Origin,
}

/// What is around a document that is in a frame.
#[derive(Clone, Debug)]
pub(crate) struct Framing {
    /// The innermost comes first.
    around: Vec<Around>,
    /// One of them is of another site than the page.
    foreign: bool,
    /// The site of the page.
    top: String,
    /// One of them is secure.
    secure: bool,
    /// There is one that is not trustworthy and not known here: in the process of a far
    /// frame, the browser says so.
    unsafe_beyond: bool,
    space: AddressSpace,
    /// What the frame, and those around it, take away.
    sandbox: Vec<Policy>,
}

/// What a third party has for itself: its site as a key for caches, and its
/// cookies.
pub(crate) struct Partition {
    pub key: String,
    pub cookies: CookiePartition,
}

/// Who asks for the document of a frame.
#[derive(Clone, Debug)]
pub(crate) struct Embedding {
    /// The document that the frame is in.
    by: PageSecurity,
    pub framing: Arc<Framing>,
    grants: Grants,
    /// Whether this request replaces the current frame history entry.
    pub replace: bool,
}

impl Embedding {
    /// The URL of the document around the frame.
    pub fn url(&self) -> Url {
        self.by.url.clone()
    }

    /// Whether what is around the document that is known here is safe, too.
    pub(crate) fn in_safe_page(mut self, safe: bool) -> Embedding {
        Arc::make_mut(&mut self.framing).unsafe_beyond = !safe;
        self
    }

    /// `document.referrer` of a frame with `srcdoc`.
    pub fn referrer(&self) -> String {
        self.by.referrer_policy().referer(&self.by.url, &self.by.url).unwrap_or_default()
    }

    /// For a frame in the document `by`, with its attributes.
    pub fn new(by: &PageSecurity, sandbox: Option<&str>) -> Embedding {
        let own = Around { url: by.url.clone(), origin: by.origin.clone() };
        let mut framing = match &by.framing {
            Some(outer) => {
                let mut f = (**outer).clone();
                f.foreign |= by.is_third_party();
                f.around.insert(0, own);
                f
            }
            None => Framing {
                around: vec![own],
                foreign: false,
                top: by.origin.site(),
                secure: false,
                unsafe_beyond: false,
                space: by.space,
                sandbox: Vec::new(),
            },
        };
        framing.secure |= by.secure;
        framing.space = framing.space.max(by.space);
        // A sandbox that the document has by its own header holds for what is in
        // it too, and so do those of all frames around.
        framing.sandbox = by.policies.iter().filter(|p| p.is_sandbox()).map(Policy::only_sandbox).collect();
        if let Some(flags) = sandbox {
            let known = |t: &&str| t.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-');
            let flags: Vec<&str> = flags.split_ascii_whitespace().filter(known).collect();
            framing.sandbox.extend(Policy::parse(&format!("sandbox {}", flags.join(" ")), false, false));
        }
        Embedding { by: by.clone(), framing: Arc::new(framing), grants: Grants::default(), replace: false }
    }

    /// With what the frame says about filling the screen, and about what else its `allow` can
    /// name. `src` is what it is
    /// meant to show, `None` for a document that is in the page.
    pub fn with_fullscreen(mut self, allow: Option<&str>, allowfullscreen: bool, src: impl Fn() -> Option<Url>) -> Embedding {
        let own = &self.by.origin;
        let src = || Some(src().map_or_else(|| own.clone(), |u| Origin::of(&u)));
        self.grants = Grants::new(allow, allowfullscreen, own, src);
        self
    }

    /// The same with what is known of that already.
    pub(super) fn with_grants(self, grants: Grants) -> Embedding {
        Embedding { grants, ..self }
    }

    /// What the frame lets whom do, for the browser. Nothing that the document that it is in
    /// may not itself.
    pub(super) fn lent(&self) -> Lent {
        self.by.rights.hand_on(self.grants.lent(&self.by.origin))
    }

    /// The same frame for what `maker` has made (a `blob:` URL): that has the
    /// origin and the policies of its maker, but the sandbox of this frame. And
    /// whether it may fill the screen is for this frame to say, and the document
    /// that it is in, as they are now. What the maker was allowed when it came
    /// means nothing; its own header holds.
    ///
    /// `stranger` is the URL if that is not known to be the maker's, but may be
    /// that of a worker from a `data:` URL. Then what is there is as a document
    /// from such a URL: with the policies, but an origin like no other, and
    /// without the files that a local page can load.
    pub fn made_by(self, maker: &PageSecurity, stranger: Option<&Url>) -> Embedding {
        let mut by = maker.clone();
        if let Some(url) = stranger {
            by.party = Some(by.party().clone());
            (by.url, by.origin, by.local, by.document) = (url.clone(), Origin::opaque(), false, None);
        }
        // It may have been made in another tab, but is on this page.
        by.tally = self.by.tally.clone();
        let mut shown = by.twin();
        shown.confine(&self.framing.sandbox);
        shown.rights.enclose(&shown.origin, (&self.by.rights, &self.by.origin), &self.grants);
        by.rights.allow_as(&shown.rights);
        // That was all there is to ask, see `enclose`.
        Embedding { by, framing: self.framing, grants: Grants::open(), replace: self.replace }
    }

    /// The same frame in these sandboxes too.
    pub(super) fn within(mut self, sandboxes: &Confinement) -> Embedding {
        Arc::make_mut(&mut self.framing).sandbox.extend(sandboxes.policies().iter().cloned());
        self
    }

    /// What takes something away from what the frame shows: what each allows.
    pub(super) fn sandbox_words(&self) -> Vec<String> {
        self.framing.sandbox.iter().filter_map(Policy::sandbox_words).collect()
    }

    /// The number of the document that the frame is in.
    pub(super) fn document_around(&self) -> Option<u32> {
        self.by.document
    }

    /// Whether a sandbox takes something away from what the frame shows.
    pub fn sandboxes(&self, allowance: &str) -> bool {
        self.framing.sandbox.iter().any(|p| p.sandboxes(allowance))
    }

    /// Whether a document of `origin` may as well be the page that the frame is in.
    pub(super) fn is_led_by(&self, origin: &Origin) -> bool {
        self.by.origin == *origin
    }

    /// The same, but the page does not hear of what its policies refuse.
    pub(super) fn silent(&self) -> Embedding {
        Embedding { by: self.by.silent(), ..self.clone() }
    }

    /// Notes why the frame stays empty.
    pub fn warn(&self, url: &str, why: &str) {
        self.by.warn(format!("a frame with {}: {why}", short(url)));
    }

    /// Whether the frame may show what is at `url`; it is changed if the page
    /// has its requests upgraded, or the host is known in `profile` to want that.
    /// Asked again after each redirect, with the URL that it came `from` at first.
    pub(super) fn admit(&self, profile: &Profile, url: &mut Url, from: Option<&Url>) -> Result<(), String> {
        let asked = url.clone();
        self.judge(profile, url, from).inspect_err(|why| {
            self.by.warn(format!("a frame with {}: {why}", short(asked.as_str())));
        })
    }

    fn judge(&self, profile: &Profile, url: &mut Url, from: Option<&Url>) -> Result<(), String> {
        if url.scheme() == "http" && !is_trustworthy(url) {
            if self.by.upgrades_requests() {
                url.set_scheme("https").map_err(|()| "mixed content".to_owned())?;
            } else if self.framing.secure {
                return Err("mixed content: the page is secure, the frame is not".into());
            }
        }
        // After the rule for mixed content, as for other requests.
        if let Some(secure) = profile.hsts_upgrade(url) {
            *url = secure;
        }
        match url.scheme() {
            "http" | "https" | "data" => {}
            "file" if self.by.local => {}
            other => return Err(format!("a frame may not show {other}: URLs")),
        }
        // A document in itself in itself, and so on.
        let bare = |u: &Url| u.as_str().split('#').next().unwrap_or("").to_owned();
        let own = bare(url);
        if url.scheme() != "data" && self.framing.around.iter().filter(|a| bare(&a.url) == own).count() > 1 {
            return Err("the document contains itself".into());
        }
        let subject = CspSubject { redirected_from: from, ..CspSubject::default() };
        self.by.check_url(CspUse::Frame, url, subject)?;
        self.by.check_blocker(profile, url, Kind::Frame)
    }

    /// Whether this is a page of an extension that it lets the document around show. Then what is
    /// around that has no say.
    pub(super) fn is_lent(&self, client: &Client, url: &Url) -> bool {
        is_of_extension(url) && self.framing.around.first().is_some_and(|a| client.lends(&a.origin.to_string(), url.as_str()))
    }

    /// Whether the document wants to be shown there. `X-Frame-Options` only
    /// counts without `frame-ancestors`.
    pub(super) fn accepts(&self, url: &Url, head: &Response) -> Result<(), String> {
        let refused = |why: String| {
            self.by.warn(format!("a frame with {}: {why}", short(url.as_str())));
            Err(why)
        };
        let own = Origin::of(url);
        let policies: Vec<Policy> = head
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("content-security-policy"))
            .flat_map(|(_, v)| Policy::parse(v, false, false))
            .collect();
        let mut governed = false;
        for policy in &policies {
            for a in &self.framing.around {
                match policy.allows_ancestor(&a.url, &a.origin, &own) {
                    None => break,
                    Some(true) => governed = true,
                    Some(false) => return refused("it does not want to be shown there (frame-ancestors)".into()),
                }
            }
        }
        if governed {
            return Ok(());
        }
        let options = head.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("x-frame-options"));
        let mut options: Vec<String> =
            options.flat_map(|(_, v)| v.split(',')).map(|v| v.trim().to_ascii_lowercase()).collect();
        options.sort();
        options.dedup();
        let ok = match options.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            [] => true,
            ["deny"] => false,
            ["sameorigin"] => self.framing.around.iter().all(|a| !own.is_opaque() && a.origin == own),
            [_] => true,
            // Contradictions count as the strictest, if any of them is known.
            ref all => !all.iter().any(|o| matches!(*o, "deny" | "sameorigin" | "allowall")),
        };
        if ok { Ok(()) } else { refused("it does not want to be shown there (X-Frame-Options)".into()) }
    }

    /// Tells an extension that looks at requests of this one.
    pub(super) fn begin_request(&self, profile: &Profile, url: &Url, method: &str) -> Seen {
        self.by.begin_request(profile, url, Kind::Frame, method)
    }

    /// Fills in what the request may contact, and cookies and cache if the
    /// document is a third party there.
    pub(super) fn prepare(&self, request: &mut Request, url: &Url, asker: Option<AddressSpace>) {
        let space = asker.map_or(self.framing.space, |s| s.max(self.framing.space));
        request.addresses = AddressPolicy::AtLeast(space);
        if let Some(p) = self.framing.partition(&Origin::of(url)) {
            request.cache_partition = Some(format!("{}|document", p.key));
            p.apply(request);
        }
    }

    /// The document at `url` as the frame has it.
    pub fn document(&self, url: &Url, headers: &[(String, String)], space: Option<AddressSpace>) -> PageSecurity {
        if url.scheme() != "data" {
            return self.enclose(PageSecurity::new(url, headers, space));
        }
        // No server has sent it, so it has the policies of the page. Nobody else
        // can lead a frame there.
        let mut page = PageSecurity::new(url, headers, Some(self.framing.space));
        page.confine(&self.by.policies);
        self.enclose(page)
    }

    /// A document that is in the page: it is of the same origin and under the
    /// same policies, apart from the sandbox. `shown` is its URL, `base` what
    /// references in it are relative to.
    pub fn inline(&self, shown: Url, base: Url) -> PageSecurity {
        let mut page = self.by.twin();
        page.inner = Some(Arc::new(Inner { shown, base: Some(base) }));
        self.enclose(page)
    }

    /// Whether the policies let the frame show a `blob:` URL.
    pub fn admits_blob(&self, url: &Url) -> bool {
        let answer = self.by.check_url(CspUse::Frame, url, CspSubject::default());
        answer.inspect_err(|why| self.by.warn(format!("a frame with {}: {why}", short(url.as_str())))).is_ok()
    }

    /// Whether the sandbox leaves documents their origin.
    pub fn keeps_origin(&self) -> bool {
        !self.framing.sandbox.iter().any(|p| p.sandboxes("allow-same-origin"))
    }

    fn enclose(&self, mut page: PageSecurity) -> PageSecurity {
        page.confine(&self.framing.sandbox);
        // Only now is the origin the real one.
        page.rights.enclose(&page.origin, (&self.by.rights, &self.by.origin), &self.grants);
        page.tab = self.by.tab.clone();
        page.secure |= self.framing.secure;
        page.framing = Some(self.framing.clone());
        page.tally = self.by.tally.clone();
        page
    }
}

impl Framing {
    /// The most public place that a document around came from.
    pub(super) fn space(&self) -> AddressSpace {
        self.space
    }

    /// The URLs around, the innermost first.
    pub(crate) fn hosts(&self) -> impl Iterator<Item = &Url> {
        self.around.iter().map(|a| &a.url)
    }

    /// Whether all that is around is trustworthy.
    pub(crate) fn is_safe(&self) -> bool {
        !self.unsafe_beyond && self.hosts().all(is_trustworthy)
    }

    /// The one for a document of this origin, if it is a third party.
    pub(super) fn partition(&self, own: &Origin) -> Option<Partition> {
        let site = own.site();
        (self.foreign || site != self.top).then(|| Partition {
            key: format!("{}|{site}", self.top),
            cookies: CookiePartition::third_party(&self.top),
        })
    }
}

impl Partition {
    /// Sends the cookies of the partition instead of ordinary ones, and keeps
    /// those that are set there. Requests that go without cookies stay so.
    pub fn apply(self, request: &mut Request) {
        if request.cookies != RequestCookies::Omit {
            request.cookies = RequestCookies::Send(CookieContext::CrossSiteSubresource);
        }
        request.cookie_partition = Some(self.cookies);
    }
}

impl PageSecurity {
    /// WebAuthn also counts a cross-origin intermediate frame.
    pub(crate) fn cross_origin_frame(&self) -> bool {
        self.framing.as_ref().is_some_and(|f| f.around.iter().any(|a| a.origin != self.origin))
    }

    /// Whether the document is part of a page of another site.
    pub(crate) fn is_third_party(&self) -> bool {
        self.partition().is_some()
    }

    pub(crate) fn partition(&self) -> Option<Partition> {
        self.framing.as_ref()?.partition(&self.origin)
    }

    /// Begins the keys of what is cached for this document.
    pub(crate) fn cache_site(&self) -> String {
        self.partition().map_or_else(|| self.origin.site(), |p| p.key)
    }

    /// The same as if no sandbox took its origin away: by its address. `None` for one that
    /// tells of no site.
    pub(super) fn site_of_address(&self) -> Option<String> {
        let own = Some(Origin::of(self.url())).filter(|own| !own.is_opaque())?;
        let partition = self.framing.as_ref().and_then(|f| f.partition(&own));
        Some(partition.map_or_else(|| own.site(), |p| p.key))
    }

    /// Puts the document into sandboxes, or under other policies.
    fn confine(&mut self, sandboxes: &[Policy]) {
        for s in sandboxes {
            if !self.policies.contains(s) {
                self.policies.push(s.clone());
            }
        }
        if !self.origin.is_opaque() && self.is_sandboxed("allow-same-origin") {
            self.origin = Origin::opaque();
            // The browser knows it with its origin.
            self.document = None;
        }
    }

    /// The same for a page in a tab that a sandboxed document has opened.
    pub(crate) fn confine_tab(&mut self, tab: &Confinement) {
        self.confine(&tab.0);
        self.tab = tab.clone();
    }

    /// The sandbox of the tab that the document is in.
    pub(crate) fn tab(&self) -> &Confinement {
        &self.tab
    }

    /// The sandbox of the tabs that the document opens.
    pub(crate) fn sandbox_of_popups(&self) -> Confinement {
        if !self.is_sandboxed("allow-popups-to-escape-sandbox") {
            return Confinement::default();
        }
        Confinement(self.policies.iter().filter(|p| p.is_sandbox()).map(Policy::only_sandbox).collect())
    }

    /// Whether the document is in a sandbox, or is one. What it may lead
    /// elsewhere then is only what is in it, and the page if that is allowed.
    pub(crate) fn is_boxed(&self) -> bool {
        self.policies.iter().any(Policy::is_sandbox)
    }

    /// Whether a sandbox around or of this document takes something away.
    pub(crate) fn is_sandboxed(&self, allowance: &str) -> bool {
        self.policies.iter().any(|p| p.sandboxes(allowance))
    }

    /// What sandboxes leave the document, for the script engine; `None` without
    /// one.
    pub(crate) fn sandbox(&self) -> Option<Sandbox> {
        const ALL: [&str; 11] = [
            "allow-scripts", "allow-same-origin", "allow-forms", "allow-popups", "allow-popups-to-escape-sandbox",
            "allow-modals", "allow-top-navigation", "allow-top-navigation-by-user-activation", "allow-downloads",
            "allow-pointer-lock", "allow-presentation",
        ];
        let left = || ALL.iter().filter(|a| !self.is_sandboxed(a)).copied().collect::<Vec<_>>().join(" ");
        self.policies.iter().any(Policy::is_sandbox).then(|| Sandbox::parse(&left()))
    }

    /// Whether the document may lead the whole page elsewhere. `touched` is
    /// whether the user has just done something in it.
    pub(crate) fn may_leave_page(&self, touched: bool) -> bool {
        let Some(framing) = &self.framing else { return true };
        let boxed = |a| self.is_sandboxed(a);
        if boxed("allow-top-navigation") && (boxed("allow-top-navigation-by-user-activation") || !touched) {
            return false;
        }
        touched || framing.around.last().is_some_and(|top| top.origin == self.origin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn page(at: &str, csp: &str) -> PageSecurity {
        let headers = [("content-security-policy".to_owned(), csp.to_owned())];
        PageSecurity::new(&url(at), &headers, Some(AddressSpace::Public))
    }

    fn head(headers: &[(&str, &str)]) -> Response {
        Response {
            status: 200,
            headers: headers.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(),
            body: Vec::new(),
            final_url: String::new(),
            mime: String::new(),
            charset: None,
        }
    }

    #[test]
    fn who_may_be_in_a_frame() {
        let inside = |at: &str, csp: &str, to: &str| {
            let mut to = url(to);
            let e = Embedding::new(&page(at, csp), None);
            let known = Profile::ephemeral();
            known.hsts_note(&url("https://safe.test/"), "max-age=100");
            e.admit(&known, &mut to, None).map(|()| to.to_string()).unwrap_or_default()
        };
        assert_eq!(inside("https://a.test/", "", "https://b.test/"), "https://b.test/");
        assert_eq!(inside("https://a.test/", "", "http://b.test/"), "");
        assert_eq!(inside("https://a.test/", "", "http://safe.test/"), "", "nor does the page learn that it is known");
        assert_eq!(inside("http://a.test/", "", "http://safe.test/x"), "https://safe.test/x");
        assert_eq!(inside("http://a.test/", "frame-src https:", "http://safe.test/x"), "https://safe.test/x");
        assert_eq!(inside("https://a.test/", "upgrade-insecure-requests", "http://b.test/"), "https://b.test/");
        assert_eq!(inside("https://a.test/", "", "file:///etc/passwd"), "");
        assert_eq!(inside("https://a.test/", "", "javascript:x"), "");
        assert_eq!(inside("https://a.test/", "frame-src 'self'", "https://b.test/"), "");
        assert_eq!(inside("https://a.test/", "frame-src 'self'", "https://a.test/x"), "https://a.test/x");
        assert_eq!(inside("https://a.test/", "default-src 'none'", "https://a.test/x"), "");
    }

    #[test]
    fn who_wants_to_be_in_a_frame() {
        let outer = page("https://a.test/", "");
        let middle = Embedding::new(&outer, None).document(&url("https://b.test/"), &[], None);
        let shown = |by: &PageSecurity, to: &str, headers: &[(&str, &str)]| {
            Embedding::new(by, None).accepts(&url(to), &head(headers)).is_ok()
        };
        const XFO: &str = "x-frame-options";
        const CSP: &str = "content-security-policy";
        assert!(shown(&outer, "https://b.test/", &[]));
        assert!(!shown(&outer, "https://a.test/", &[(XFO, "DENY")]));
        assert!(shown(&outer, "https://a.test/", &[(XFO, "SameOrigin")]));
        assert!(!shown(&outer, "https://b.test/", &[(XFO, "sameorigin")]));
        assert!(!shown(&middle, "https://b.test/", &[(XFO, "sameorigin")]), "all around count");
        assert!(!shown(&outer, "https://b.test/", &[(XFO, "sameorigin"), (XFO, "deny")]));
        assert!(shown(&outer, "https://b.test/", &[(XFO, "allow-from https://a.test")]), "unknown");
        assert!(!shown(&outer, "https://b.test/", &[(CSP, "frame-ancestors 'none'")]));
        assert!(!shown(&outer, "https://b.test/", &[(CSP, "frame-ancestors 'self'")]));
        assert!(shown(&outer, "https://b.test/", &[(CSP, "frame-ancestors https://a.test"), (XFO, "deny")]));
        assert!(!shown(&middle, "https://c.test/", &[(CSP, "frame-ancestors https://b.test")]));
        assert!(shown(&middle, "https://c.test/", &[(CSP, "frame-ancestors https://b.test https://a.test")]));
        let boxed = Embedding::new(&outer, Some("allow-scripts")).document(&url("https://b.test/"), &[], None);
        assert!(!shown(&boxed, "https://c.test/", &[(CSP, "frame-ancestors https:")]), "an opaque origin is nobody");
    }

    #[test]
    fn a_sandbox_holds_for_all_inside() {
        let outer = page("https://a.test/", "");
        let frame = |by: &PageSecurity, flags| {
            Embedding::new(by, flags).document(&url("https://a.test/in"), &[], None)
        };
        let free = frame(&outer, None);
        assert!(free.allows_scripts() && free.origin() == outer.origin() && !free.is_third_party());
        let bare = frame(&outer, Some(""));
        assert!(!bare.allows_scripts() && bare.origin().is_opaque() && bare.is_third_party());
        let some = frame(&outer, Some("allow-scripts; script-src *, x"));
        assert!(some.origin().is_opaque() && some.policies().iter().all(|p| p.sandboxes("allow-forms")));
        let some = frame(&outer, Some("allow-scripts allow-same-origin"));
        assert!(some.allows_scripts() && !some.origin().is_opaque());
        let inner = frame(&frame(&outer, Some("allow-scripts")), None);
        assert!(inner.origin().is_opaque() && inner.is_sandboxed("allow-popups") && inner.allows_scripts());
        // A right comes and goes with the frame, not with the maker.
        let made = |maker: &PageSecurity, right, sandbox| {
            let e = Embedding::new(&outer, sandbox).with_fullscreen(None, right, || None).made_by(maker, None);
            e.inline(url("blob:https://b.test/1"), url("blob:https://b.test/1"))
        };
        let b = |right| Embedding::new(&outer, None).with_fullscreen(None, right, || None).document(&url("https://b.test/"), &[], None);
        for before in [true, false] {
            assert_eq!(b(before).allows_fullscreen(), before);
            for now in [true, false] {
                let doc = made(&b(before), now, None);
                assert_eq!((doc.allows_fullscreen(), doc.origin()), (now, b(before).origin()));
            }
        }
        assert!(made(&b(true), true, Some("allow-scripts")).origin().is_opaque());
        let forbids = [("Permissions-Policy".to_owned(), "fullscreen=()".to_owned())];
        let forbids = Embedding::new(&outer, None).with_fullscreen(None, true, || None).document(&url("https://b.test/"), &forbids, None);
        assert!(!made(&forbids, true, None).allows_fullscreen(), "its own header");
        // Who made it is not known: it is of nobody, but the policies hold.
        let file = PageSecurity::new(&url("file:///x/index.html"), &[("content-security-policy".into(), "img-src 'none'".into())], None);
        let blob = url("blob:null/1");
        for (around, maker) in [(&file, &file), (&outer, &file), (&outer, &b(true))] {
            let e = Embedding::new(around, None).made_by(maker, Some(&blob));
            assert!(e.admit(&Profile::ephemeral(), &mut url("file:///x/secret.html"), None).is_err());
            let doc = e.inline(blob.clone(), blob.clone());
            assert!(doc.origin().is_opaque() && doc.origin() != maker.origin() && doc.origin() != around.origin() && !doc.local);
            assert_eq!(doc.policies().len(), maker.policies().len());
        }
        let doc = Embedding::new(&page("https://a.test/", "img-src 'none'"), Some("allow-same-origin")).inline(url("about:srcdoc"), url("https://a.test/"));
        assert!(!doc.allows_embedded_images() && !doc.allows_scripts() && !doc.origin().is_opaque());
    }

    #[test]
    fn leaving_the_page() {
        let outer = page("https://a.test/", "");
        let may = |to: &str, flags: Option<&str>| {
            let d = Embedding::new(&outer, flags).document(&url(to), &[], None);
            (d.may_leave_page(false), d.may_leave_page(true))
        };
        assert_eq!(may("https://a.test/", None), (true, true));
        assert_eq!(may("https://b.test/", None), (false, true));
        assert_eq!(may("https://b.test/", Some("allow-scripts")), (false, false));
        assert_eq!(may("https://b.test/", Some("allow-top-navigation-by-user-activation")), (false, true));
        assert_eq!(may("https://a.test/", Some("allow-same-origin allow-top-navigation")), (true, true));
    }

    #[test]
    fn third_parties_keep_to_themselves() {
        let e = Embedding::new(&page("https://a.test/", ""), None);
        let site = |to: &str| e.document(&url(to), &[], None).cache_site();
        assert_eq!(site("https://www.a.test/"), "https://a.test");
        assert_eq!(site("https://b.test/"), "https://a.test|https://b.test");
        // Of the page's site again, but inside of a third party.
        let b = e.document(&url("https://b.test/"), &[], None);
        let again = Embedding::new(&b, None).document(&url("https://a.test/"), &[], None);
        assert!(again.is_third_party());
        assert_eq!(again.cache_site(), "https://a.test|https://a.test");
        // Their sockets have the cookies that their requests have.
        let socket = b.socket_request(&Profile::ephemeral(), "wss://b.test/", Vec::new()).unwrap();
        assert_eq!(socket.cookie_partition, Some(CookiePartition::third_party("https://a.test")));
        let own = page("https://b.test/", "").socket_request(&Profile::ephemeral(), "wss://b.test/", Vec::new()).unwrap();
        assert_eq!(own.cookie_partition, None);
    }
}
