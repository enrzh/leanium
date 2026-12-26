//! What a link says when script clicks it. The click is followed once the script is
//! done, which may have given the link another address by then, for its next click.

use lean_dom::{atoms as a, Document, NodeId};

/// Most bytes of links that wait to be followed. A click beyond that is lost.
pub(super) const MAX_WAITING: usize = 256 << 20;

/// A link as it was when it was clicked.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Clicked {
    pub link: NodeId,
    pub href: String,
    pub download: Option<String>,
    pub target: String,
    pub rel: String,
    pub policy: Option<String>,
}

impl Clicked {
    /// `link` is an `<a>` or `<area>` with an address.
    pub fn read(doc: &Document, link: NodeId) -> Clicked {
        let text = |value: Option<&str>| value.unwrap_or("").to_owned();
        Clicked {
            link,
            href: text(doc.attr(link, a::HREF)),
            download: doc.attr_by_name(link, "download").map(str::to_owned),
            target: text(doc.attr_by_name(link, "target")),
            rel: text(doc.attr(link, a::REL)),
            policy: doc.attr(link, a::REFERRERPOLICY).map(str::to_owned),
        }
    }

    /// The bytes that it takes.
    pub fn weight(&self) -> usize {
        let optional = |text: &Option<String>| text.as_ref().map_or(0, String::len);
        self.href.len() + self.target.len() + self.rel.len() + optional(&self.download) + optional(&self.policy)
    }
}
