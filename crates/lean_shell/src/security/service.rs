//! What service workers are to the rules.

use std::sync::Arc;

use lean_net::AddressSpace;
use lean_style::Url;

use super::frame::{Embedding, Framing};
use super::navigate::Initiator;
use super::origin::Origin;
use super::page::PageSecurity;
use crate::blocker::Tally;

impl PageSecurity {
    /// For the requests of a service worker: under the policies that came with
    /// its script, and below the same site as its documents.
    pub(crate) fn of_service(url: &Url, headers: &[(String, String)], space: AddressSpace, framing: Option<Arc<Framing>>) -> PageSecurity {
        let mut page = PageSecurity::new(url, headers, Some(space));
        if let Some(top) = framing.as_ref().and_then(|f| f.hosts().last()) {
            page.tally = Arc::new(Tally::of(top));
        }
        page.framing = framing;
        page.silent = true;
        page
    }

    /// The same rules for what does not belong to the document any more.
    pub(crate) fn apart(&self) -> PageSecurity {
        let mut page = self.twin();
        page.silent = true;
        page
    }

    pub(crate) fn framing(&self) -> Option<Arc<Framing>> {
        self.framing.clone()
    }
}

/// Whose service workers may answer when a document is asked for: the site that
/// its storage is for, and the most public of those who ask. `None` if a sandbox
/// takes the origin from it.
pub(crate) fn asks_for(origin: &Origin, frame: Option<&Embedding>, by: Option<&Initiator>) -> Option<(String, AddressSpace)> {
    if frame.is_some_and(|f| !f.keeps_origin()) || by.is_some_and(|i| i.sandbox.sandboxes("allow-same-origin")) {
        return None;
    }
    let site = frame.and_then(|f| f.framing.partition(origin)).map_or_else(|| origin.site(), |p| p.key);
    let spaces = frame.map(|f| f.framing.space()).into_iter().chain(by.map(|i| i.space));
    Some((site, spaces.max().unwrap_or(AddressSpace::Loopback)))
}
