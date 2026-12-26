//! What script has made and leads a tab to: a document under a `blob:` address
//! ([`MadePage`]).
//!
//! It is a document of its maker: it has the origin of that, its policies, its
//! referrer policy and its sandboxes, whoever looks at it. All of that is fixed when
//! the navigation is made, so loading it again later can neither loosen nor lose it.
//! No server has sent it, so nothing is asked of one: who has the navigation has the
//! bytes, and an address alone leads nowhere.
//!
//! The bytes stay with the entry of the history, so that the user can come back and load
//! it again. They count in the budget of what players hold, and take no more than half
//! of that; where there is no room they are there for one time.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use lean_style::Url;

use super::csp::Policy;
use super::meta;
use super::navigate::Confinement;
use super::origin::Origin;
use super::page::{Inner, PageSecurity};
use crate::blocker::Tally;
use crate::held::Held;
use crate::stream::HELD;

/// Most bytes of one document or file.
const MAX_MADE: usize = 128 << 20;
/// Most bytes that all that is held may take before a document is not kept.
const MAX_KEPT: usize = 128 << 20;

/// A document that script has made. Clones are the same one.
#[derive(Clone)]
pub struct MadePage(Arc<Content>);

struct Content {
    /// Without a fragment.
    url: Url,
    mime: String,
    security: PageSecurity,
    bytes: Mutex<Option<Vec<u8>>>,
    /// Room for the bytes, if they are kept.
    room: Option<Held>,
}

impl fmt::Debug for MadePage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("MadePage").field(&self.0.url.as_str()).finish()
    }
}

impl PartialEq for MadePage {
    fn eq(&self, other: &MadePage) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

fn bare(url: &Url) -> &str {
    url.as_str().split('#').next().unwrap_or("")
}

/// The origin that an address tells: a `blob:` one names that of its maker.
pub(super) fn origin_at(url: &Url) -> Origin {
    match url.scheme() {
        "blob" => Url::parse(url.path()).map_or_else(|_| Origin::opaque(), |maker| Origin::of(&maker)),
        _ => Origin::of(url),
    }
}

/// Whether a `blob:` address can be one that the document has made. It says whose it
/// is; a document with an origin like no other makes ones of nobody, or, where a
/// sandbox has taken the origin away, of who it was.
fn is_made_by(url: &Url, by: &PageSecurity) -> bool {
    if url.scheme() != "blob" {
        return false;
    }
    // Opaque ones are like no other, so they never fit.
    let owner = origin_at(url);
    if by.origin.is_opaque() {
        return url.path().starts_with("null/") || owner == Origin::of(&by.url);
    }
    owner == by.origin
}

impl MadePage {
    /// What the document `by` has made under `url`.
    pub(crate) fn new(by: &PageSecurity, url: &Url, mime: &str, bytes: Vec<u8>) -> Result<MadePage, String> {
        if !is_made_by(url, by) {
            return Err("a blob: address of another origin leads nowhere".into());
        }
        if bytes.len() > MAX_MADE {
            return Err("what script has made is too large to be shown".into());
        }
        let mut url = url.clone();
        url.set_fragment(None);
        let mut security = by.twin().showing(&url);
        // In a tab there is nothing around it.
        (security.framing, security.document, security.silent) = (None, None, false);
        let mut room = HELD.share();
        let fits = HELD.used().saturating_add(bytes.len()) <= MAX_KEPT && room.grow_to(bytes.len());
        let content = Content { url, mime: mime.to_owned(), security, bytes: Mutex::new(Some(bytes)), room: fits.then_some(room) };
        Ok(MadePage(Arc::new(content)))
    }

    /// Whether this is what is at an address, whatever its fragment.
    pub fn is_at(&self, url: &str) -> bool {
        url.split('#').next() == Some(self.0.url.as_str())
    }

    /// The type that script has given it, which may be empty.
    pub fn mime(&self) -> &str {
        &self.0.mime
    }

    /// The bytes; `None` if they were not kept and somebody has had them.
    pub fn bytes(&self) -> Option<Vec<u8>> {
        let mut bytes = self.0.bytes.lock().unwrap_or_else(PoisonError::into_inner);
        if self.0.room.is_some() { bytes.clone() } else { bytes.take() }
    }

    /// The document in a tab with these sandboxes, with notes of its own.
    pub(crate) fn document(&self, tab: &Confinement) -> PageSecurity {
        let mut page = self.0.security.twin();
        page.confine_tab(tab);
        // To the blocker it is a page of its maker's site, but counted by itself.
        page.tally = Arc::new(Tally::of(page.party()));
        // Its maker was in the same tab, perhaps, and one may lead to the next for ever.
        let mut seen: Vec<Policy> = Vec::with_capacity(page.policies.len());
        for policy in std::mem::take(&mut page.policies) {
            if !seen.contains(&policy) {
                seen.push(policy);
            }
        }
        page.policies = seen;
        page
    }
}

impl PageSecurity {
    /// A document of this one's origin with an address of its own.
    pub(crate) fn showing(mut self, url: &Url) -> PageSecurity {
        self.inner = Some(Arc::new(Inner { shown: url.clone(), base: Some(url.clone()) }));
        self
    }

    /// Its own address, if it is one that script has made and it is in no frame.
    pub(crate) fn made_url(&self) -> Option<&Url> {
        let inner = self.inner.as_ref().filter(|_| self.framing.is_none())?;
        (inner.shown.scheme() == "blob").then_some(&inner.shown)
    }

    /// Whether it is at this address, but for the fragment, and script has made it.
    pub(super) fn is_made_at(&self, url: &Url) -> bool {
        self.made_url().is_some_and(|own| bare(own) == bare(url))
    }

    /// Its rules as the headers that would have set them, for another process. What
    /// comes from a sandbox around it is in [`all_sandboxes`](Self::all_sandboxes).
    pub(crate) fn as_headers(&self) -> Vec<(String, String)> {
        let of = |report_only: bool| {
            let some = self.policies.iter().filter(|p| p.report_only == report_only).map(as_header).filter(|t| !t.is_empty());
            some.collect::<Vec<_>>().join(", ")
        };
        let policy = |name: &str, text: String| (!text.is_empty()).then(|| (name.to_owned(), text));
        let referrer = ("referrer-policy".to_owned(), meta::name(self.referrer_policy).to_owned());
        let policies = [policy("content-security-policy", of(false)), policy("content-security-policy-report-only", of(true))];
        policies.into_iter().flatten().chain([referrer]).collect()
    }

    /// All sandboxes that hold for it, whether it or its tab is in them: what each allows.
    pub(crate) fn all_sandboxes(&self) -> Vec<String> {
        let mut all: Vec<String> = Vec::new();
        for words in self.policies.iter().filter_map(Policy::sandbox_words) {
            if !all.contains(&words) {
                all.push(words);
            }
        }
        all
    }
}

/// The text of a policy. That of a `<meta>` element says nothing about a few things,
/// which a header would.
fn as_header(policy: &Policy) -> String {
    let only_in_headers = |directive: &&str| {
        let name = directive.split_ascii_whitespace().next().unwrap_or("");
        ["sandbox", "frame-ancestors", "report-uri", "report-to"].iter().any(|n| name.eq_ignore_ascii_case(n))
    };
    if !policy.from_meta {
        return policy.text.to_string();
    }
    policy.text.split(';').filter(|d| !only_in_headers(d)).collect::<Vec<_>>().join(";").trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    fn page(at: &str, csp: &str) -> PageSecurity {
        let headers = [("content-security-policy".to_owned(), csp.to_owned()), ("referrer-policy".to_owned(), "origin".to_owned())];
        PageSecurity::new(&url(at), &headers, None)
    }

    fn made(by: &PageSecurity, at: &str) -> Result<MadePage, String> {
        MadePage::new(by, &url(at), "text/html", b"x".to_vec())
    }

    #[test]
    fn only_what_the_document_has_made() {
        let own = page("https://a.test/shop", "");
        assert!(made(&own, "blob:https://a.test/1").is_ok());
        for other in ["blob:https://b.test/1", "blob:http://a.test/1", "blob:https://a.test:8443/1", "blob:null/1", "https://a.test/1", "blob:x"] {
            assert!(made(&own, other).is_err(), "{other}");
        }
        let boxed = page("https://a.test/", "sandbox allow-scripts");
        assert!(made(&boxed, "blob:null/1").is_ok() && made(&boxed, "blob:https://a.test/1").is_ok());
        assert!(made(&boxed, "blob:https://b.test/1").is_err());
    }

    #[test]
    fn it_has_the_rules_of_its_maker() {
        let own = page("https://a.test/shop", "img-src 'none', script-src 'self'");
        let doc = made(&own, "blob:https://a.test/1#there").unwrap().document(&Confinement::default());
        assert_eq!(doc.origin(), own.origin());
        assert_eq!((doc.policies(), doc.referrer_policy()), (own.policies(), own.referrer_policy()));
        assert_eq!(doc.shown().0.as_str(), "blob:https://a.test/1");
        assert_eq!(doc.as_initiator().url.as_str(), "blob:https://a.test/1");
        // As another process gets it.
        let there = PageSecurity::new(doc.url(), &doc.as_headers(), None).showing(doc.shown().0);
        assert_eq!((there.origin(), there.policies(), there.referrer_policy()), (doc.origin(), doc.policies(), doc.referrer_policy()));
        // One like no other stays that one.
        let boxed = page("https://a.test/", "sandbox allow-scripts");
        let doc = made(&boxed, "blob:null/1").unwrap().document(&Confinement::default());
        assert!(doc.origin().is_opaque() && doc.origin() == boxed.origin());
        assert_eq!(doc.all_sandboxes(), ["allow-scripts"]);
        // The sandbox of a tab comes on top.
        let tab = Confinement::from_words(&["allow-scripts".to_owned()]);
        assert!(made(&own, "blob:https://a.test/1").unwrap().document(&tab).origin().is_opaque());
    }

    #[test]
    fn a_policy_of_an_element_is_no_stricter_as_a_header() {
        let mut own = page("https://a.test/", "");
        own.add_policy("sandbox; img-src 'none'; frame-ancestors 'none'");
        let headers = own.as_headers();
        assert_eq!(headers[0], ("content-security-policy".to_owned(), "img-src 'none'".to_owned()));
        assert_eq!(headers[1], ("referrer-policy".to_owned(), "origin".to_owned()));
    }

    #[test]
    fn the_bytes_are_there_again_if_there_is_room() {
        let own = page("https://a.test/", "");
        let kept = made(&own, "blob:https://a.test/1").unwrap();
        assert!(kept.bytes().is_some() && kept.bytes().is_some());
        assert!(kept.is_at("blob:https://a.test/1#x") && !kept.is_at("blob:https://a.test/2"));
        assert!(MadePage::new(&own, &url("blob:https://a.test/1"), "", vec![0; MAX_MADE + 1]).is_err());
    }
}
