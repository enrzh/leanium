//! The policies that `<meta>` elements set, on their way from the process of a
//! page to the browser. Only the page process reads the document, so only it
//! knows them; it tells the browser as soon as it does, before it asks for
//! anything under them. From then on the browser holds them against the page,
//! redirects included, and nothing that the page process says takes one back.
//!
//! What this cannot do. The browser takes the word of the page process for what it
//! has read, so
//! - a page process that is taken over before it has told, by a flaw in the parser
//!   for instance, or by a script before the `<meta>`, never tells;
//! - what is sent for ahead, while the parser stands still in front of a
//!   `<meta>`, is only judged by it in the page process: not where it is
//!   redirected to;
//! - what a request is for, its nonce, its integrity, and whether the parser wants
//!   it are the word of the page process, too. What the browser holds for sure are
//!   the places that no kind of request may go to, and the upgrade to https; and a
//!   form that is sent with `GET` can pass for a link;
//! - a document that comes from the one around it (`srcdoc`, `blob:`) has no record
//!   of its own in the browser, which judges by that one. What such a document sets
//!   for itself is only judged in the page process;
//! - what needs no request (inline script, `eval`, `data:` and `blob:`) is only
//!   judged in the page process.
//!
//! The policies in the headers of the response have none of the first gap: the
//! browser reads them itself.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock, PoisonError};

use lean_ipc::frame_want::FIRST;
use lean_ipc::want::{Meta, MAX_META};

use super::{Judge, PageSecurity, ReferrerPolicy};

/// Policies of one document, and their bytes, that are told and kept. What is
/// more is only judged in the page process.
const MAX_POLICIES: usize = 64;
const MAX_BYTES: usize = 256 << 10;

/// Documents of which is remembered what was told. The browser keeps no more.
const MAX_DOCUMENTS: usize = 512;

type Tell = Box<dyn Fn(u32, Meta) + Send + Sync>;

#[derive(Default)]
struct Told {
    policies: Vec<String>,
    bytes: usize,
    referrer: Option<ReferrerPolicy>,
}

impl Told {
    /// What of the document has not been told.
    fn news(&mut self, page: &PageSecurity) -> Vec<Meta> {
        let mut out = Vec::new();
        for content in &page.seen_meta {
            let fits = content.len() <= MAX_META && self.policies.len() < MAX_POLICIES && self.bytes + content.len() <= MAX_BYTES;
            if fits && !self.policies.contains(content) {
                self.bytes += content.len();
                self.policies.push(content.clone());
                out.push(Meta::Policy(content.clone()));
            }
        }
        if self.referrer != Some(page.referrer_policy) {
            self.referrer = Some(page.referrer_policy);
            out.push(Meta::Referrer(name(page.referrer_policy).to_owned()));
        }
        out
    }
}

/// In a page process: its documents by the numbers that the browser gave them.
static BROWSER: OnceLock<(Tell, Mutex<BTreeMap<u32, Told>>)> = OnceLock::new();

impl Judge {
    /// For a page process: `tell` hears of the policies that its documents set
    /// from now on, with the number of the document.
    pub fn tell_policies(&self, tell: impl Fn(u32, Meta) + Send + Sync + 'static) {
        // The first one stays.
        let _ = BROWSER.set((Box::new(tell), Mutex::default()));
    }

    /// In the browser: holds against the page what it has set itself. This only
    /// ever forbids more than before.
    pub fn restrict(&mut self, meta: &Meta) {
        let page = &mut self.security;
        match meta {
            Meta::Policy(content) => {
                let bytes: usize = page.seen_meta.iter().map(String::len).sum();
                if page.seen_meta.len() < MAX_POLICIES && bytes + content.len() <= MAX_BYTES {
                    page.add_policy(content);
                }
            }
            Meta::Referrer(content) => {
                if let Some(new) = ReferrerPolicy::parse(content).filter(|new| tells_no_more(*new, page.referrer_policy)) {
                    page.referrer_policy = new;
                }
            }
        }
    }
}

impl PageSecurity {
    /// Tells the browser of new policies, if this is a document of a page process
    /// that the browser has a record of. To be called before they are used.
    pub(crate) fn tell_browser(&self) {
        let Some((tell, told)) = BROWSER.get() else { return };
        // One that is in no frame has a record, wherever it comes from.
        let has_record = self.inner.is_none() || self.made_url().is_some();
        let Some(document) = self.document.filter(|_| has_record && !self.silent) else { return };
        let mut all = told.lock().unwrap_or_else(PoisonError::into_inner);
        if all.len() >= MAX_DOCUMENTS && !all.contains_key(&document) {
            if let Some(oldest) = all.keys().copied().find(|number| *number != FIRST) {
                all.remove(&oldest);
            }
        }
        // Told with the lock, so that another thread does not take for told what is
        // not on its way.
        all.entry(document).or_default().news(self).into_iter().for_each(|meta| tell(document, meta));
    }
}

pub(super) fn name(policy: ReferrerPolicy) -> &'static str {
    use ReferrerPolicy::*;
    match policy {
        NoReferrer => "no-referrer",
        NoReferrerWhenDowngrade => "no-referrer-when-downgrade",
        SameOrigin => "same-origin",
        Origin => "origin",
        StrictOrigin => "strict-origin",
        OriginWhenCrossOrigin => "origin-when-cross-origin",
        StrictOriginWhenCrossOrigin => "strict-origin-when-cross-origin",
        UnsafeUrl => "unsafe-url",
    }
}

/// Whether one policy never tells more of the address than another.
fn tells_no_more(new: ReferrerPolicy, old: ReferrerPolicy) -> bool {
    use ReferrerPolicy::*;
    // Nothing, the origin, or all of it.
    let tells = |policy: ReferrerPolicy, same: bool, downgrade: bool| match policy {
        NoReferrer => 0,
        SameOrigin if !same => 0,
        NoReferrerWhenDowngrade | StrictOrigin | StrictOriginWhenCrossOrigin if downgrade => 0,
        Origin | StrictOrigin => 1,
        OriginWhenCrossOrigin | StrictOriginWhenCrossOrigin if !same => 1,
        _ => 2,
    };
    // The same origin is never less secure.
    [(true, false), (false, false), (false, true)].into_iter().all(|(same, down)| tells(new, same, down) <= tells(old, same, down))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::{CspSubject, CspUse, Documents};
    use lean_style::Url;

    fn page(url: &str, headers: &[(String, String)]) -> PageSecurity {
        PageSecurity::new(&Url::parse(url).unwrap(), headers, None)
    }

    fn judge(headers: &[(String, String)]) -> Judge {
        let client = std::sync::Arc::new(lean_net::Client::new(lean_net::ClientConfig::default()));
        Judge { security: page("https://a.test/", headers), client }
    }

    fn allows(judge: &Judge, url: &str) -> bool {
        judge.security.check_url(CspUse::Image, &Url::parse(url).unwrap(), CspSubject::default()).is_ok()
    }

    fn policy(content: &str) -> Meta {
        Meta::Policy(content.to_owned())
    }

    #[test]
    fn what_is_told_only_forbids_more() {
        let mut judge = judge(&[("Content-Security-Policy".into(), "img-src a.test b.test".into())]);
        assert!(allows(&judge, "https://b.test/") && !allows(&judge, "https://c.test/"));
        judge.restrict(&policy("img-src *"));
        assert!(allows(&judge, "https://b.test/") && !allows(&judge, "https://c.test/"));
        // A request that is under way keeps what it has begun with.
        let before = judge.clone();
        judge.restrict(&policy("img-src a.test; upgrade-insecure-requests"));
        assert!(allows(&judge, "https://a.test/") && !allows(&judge, "https://b.test/"));
        assert!(allows(&before, "https://b.test/"));
        for looser in ["", "img-src *", "default-src * 'unsafe-inline'", "sandbox allow-scripts"] {
            judge.restrict(&policy(looser));
        }
        assert!(!allows(&judge, "https://b.test/") && judge.security.upgrades_requests());
        // Nor does a `<meta>` change who the document is.
        assert!(!judge.security.origin().is_opaque() && judge.security.allows_scripts());
    }

    #[test]
    fn forms_go_where_the_page_lets_them() {
        let all = Documents::new(judge(&[]));
        all.restrict(FIRST, &policy("form-action 'self'"));
        let post = || Some(("text/plain".to_owned(), Vec::new()));
        let ruled = |to: Option<crate::session::Navigation>| to.unwrap().initiator.unwrap().form.is_some_and(|f| f.policies.len() == 1);
        assert!(ruled(all.navigation(FIRST, "https://b.test/", None, true, false)));
        // Only a form has a body, whatever is said.
        assert!(ruled(all.navigation(FIRST, "https://b.test/", post(), false, false)));
        assert!(!ruled(all.navigation(FIRST, "https://b.test/", None, false, false)));
    }

    #[test]
    fn the_referrer_only_gets_shorter() {
        let mut judge = judge(&[]);
        for (told, then) in [
            ("unsafe-url", ReferrerPolicy::StrictOriginWhenCrossOrigin),
            ("strict-origin", ReferrerPolicy::StrictOrigin),
            // It would tell more within the site.
            ("same-origin", ReferrerPolicy::StrictOrigin),
            ("nonsense", ReferrerPolicy::StrictOrigin),
            ("no-referrer", ReferrerPolicy::NoReferrer),
            ("strict-origin", ReferrerPolicy::NoReferrer),
        ] {
            judge.restrict(&Meta::Referrer(told.into()));
            assert_eq!(judge.security.referrer_policy(), then, "{told}");
        }
        assert!(tells_no_more(ReferrerPolicy::SameOrigin, ReferrerPolicy::StrictOriginWhenCrossOrigin));
    }

    #[test]
    fn each_policy_is_told_once_and_not_without_end() {
        let mut told = Told::default();
        let mut security = page("https://a.test/", &[]);
        security.add_policy("img-src 'none'");
        let first = told.news(&security);
        assert_eq!(first, [policy("img-src 'none'"), Meta::Referrer("strict-origin-when-cross-origin".into())]);
        assert!(told.news(&security).is_empty());
        security.add_policy(&"x".repeat(MAX_META + 1));
        assert!(told.news(&security).is_empty(), "too long to be sent");
        let mut judge = judge(&[]);
        for i in 0..2 * MAX_POLICIES {
            security.add_policy(&format!("img-src host{i}.test"));
            judge.restrict(&policy(&format!("img-src host{i}.test")));
        }
        assert_eq!(told.news(&security).len(), MAX_POLICIES - 1);
        assert_eq!(judge.security.policies().len(), MAX_POLICIES);
        for policy in ["no-referrer", "same-origin", "origin", "unsafe-url", "no-referrer-when-downgrade"] {
            assert_eq!(ReferrerPolicy::parse(policy).map(name), Some(policy));
        }
    }
}
