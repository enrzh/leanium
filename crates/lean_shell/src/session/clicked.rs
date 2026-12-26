//! What a link says when script clicks it. The click is followed once the script is
//! done, which may have given the link another address by then, for its next click, or
//! the document another base. If the address is a `blob:` URL, script takes it back at
//! once as a rule, so the engine holds what it stands for, see `holdBlob` in the prelude.

use encoding_rs::Encoding;
use lean_dom::{atoms as a, Document, NodeId};
use lean_style::Url;

use super::resolve_link_in;
use crate::security::ReferrerPolicy;

/// Most bytes of links that wait to be followed, with the blobs that they lead to. A
/// click beyond that is lost, but for a single one.
pub(super) const MAX_WAITING: usize = 256 << 20;

/// A link as it was when it was clicked.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Clicked {
    pub link: NodeId,
    /// Where it leads to, as far as links may.
    pub url: Option<Url>,
    /// Its address, whatever that is.
    pub whole: Option<Url>,
    pub download: Option<String>,
    pub target: String,
    pub rel: String,
    pub policy: Option<String>,
    /// By what the engine finds the blob that it leads to, and the size of that.
    pub held: Option<(String, usize)>,
}

impl Clicked {
    /// `link` is an `<a>` or `<area>` with an address, in the document of `page`.
    pub fn read(doc: &Document, link: NodeId, page: &Url, base: &Url, encoding: &'static Encoding) -> Clicked {
        let text = |value: Option<&str>| value.unwrap_or("").to_owned();
        let href = doc.attr(link, a::HREF);
        Clicked {
            link,
            url: href.and_then(|h| resolve_link_in(page, base, h, encoding)),
            whole: href.and_then(|h| base.join(h).ok()),
            download: doc.attr_by_name(link, "download").map(str::to_owned),
            target: text(doc.attr_by_name(link, "target")),
            rel: text(doc.attr(link, a::REL)),
            policy: doc.attr(link, a::REFERRERPOLICY).map(str::to_owned),
            held: None,
        }
    }

    /// The `blob:` URL that it leads to.
    pub fn blob(&self) -> Option<&Url> {
        self.whole.as_ref().filter(|u| u.scheme() == "blob")
    }

    /// What it says about the referrer.
    pub fn referrer(&self) -> Option<ReferrerPolicy> {
        if self.rel.split_ascii_whitespace().any(|r| r.eq_ignore_ascii_case("noreferrer")) {
            Some(ReferrerPolicy::NoReferrer)
        } else {
            self.policy.as_deref().and_then(ReferrerPolicy::parse)
        }
    }

    /// The bytes that it takes.
    pub fn weight(&self) -> usize {
        let optional = |text: &Option<String>| text.as_ref().map_or(0, String::len);
        let url = |url: &Option<Url>| url.as_ref().map_or(0, |u| u.as_str().len());
        let held = self.held.as_ref().map_or(0, |h| h.1);
        let own = url(&self.url) + url(&self.whole) + self.target.len() + self.rel.len();
        (own + optional(&self.download) + optional(&self.policy)).saturating_add(held)
    }
}
