//! The icon that the document names for itself, for the tab it is in.
//!
//! `<link rel=icon>` with a picture that the store can decode or an ICO file,
//! and `/favicon.ico` of the origin if the document names none.

use std::sync::Arc;

use lean_dom::{atoms as a, Document};
use lean_paint::ImageStore;

use super::{PageSession, Update};
use crate::images::{self, Asset, Body};
use crate::pool::Job;
use crate::security::{Destination, SubresourceRequest};
use lean_style::Url;

/// Bytes and pixels per side that an icon may have: the window decodes it.
const MOST_BYTES: usize = 128 << 10;
const MOST_SIDE: u32 = 256;
/// Bytes of the file on the way: an ICO file has several pictures.
const MOST_FETCHED: usize = 512 << 10;
/// Nodes looked at.
const FAR: usize = 3000;

/// The reference of the icon: the last one that is not a drawing, or one that
/// says it has the size of a tab icon.
fn declared(doc: &Document) -> Option<String> {
    let mut found = None;
    for node in doc.descendants(doc.root()).take(FAR) {
        if doc.tag(node) != Some(a::LINK) || !doc.is_html_element(node) {
            continue;
        }
        let rel = doc.attr(node, a::REL).unwrap_or("");
        if !rel.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("icon")) {
            continue;
        }
        let Some(href) = doc.attr(node, a::HREF).map(str::trim).filter(|h| !h.is_empty()) else { continue };
        let drawing = doc.attr_by_name(node, "type").is_some_and(|t| t.contains("svg"));
        if drawing || href.ends_with(".svg") {
            continue;
        }
        let fits = doc.attr_by_name(node, "sizes").is_some_and(|s| s.split_ascii_whitespace().any(|s| s == "32x32"));
        found = Some(href.to_owned());
        if fits {
            break;
        }
    }
    found
}

impl PageSession<'_> {
    /// Sends for the icon if the document names another one now. It comes as
    /// [`Update::Icon`]. For who shows tabs; nobody else needs it. Returns
    /// whether there is an update to take already.
    pub fn follow_icon(&mut self) -> bool {
        if self.frozen || self.is_gone() || self.is_parsing() || !self.options.load.load_images {
            return false;
        }
        let href = self.engine.doc(declared);
        let url = match href {
            Some(h) => self.base.join(&h).ok(),
            // Of the document, not of what `<base>` says.
            None => Some(self.security.url()).filter(|u| matches!(u.scheme(), "http" | "https")).and_then(|u| u.join("/favicon.ico").ok()),
        };
        let url = url.filter(|u| matches!(u.scheme(), "http" | "https" | "data"));
        let key = url.as_ref().map(|u| u.as_str().to_owned());
        if key == self.view.borrow().presence.icon {
            return false;
        }
        self.view.borrow_mut().presence.icon.clone_from(&key);
        let request = key.as_deref().and_then(|k| Url::parse(k).ok());
        let request = request.map(|u| SubresourceRequest { of_sheet: false, ..SubresourceRequest::new(u, Destination::Image) });
        let (Some(key), Some(mut request)) = (key, request) else {
            self.updates.push(Update::Icon(None));
            return true;
        };
        request.accept = images::accept_image();
        let opts = &self.options.load;
        let job = Job { request, max_bytes: MOST_FETCHED, timeout: opts.request_timeout };
        self.fetch(Asset::Icon(key), job);
        false
    }

    pub(crate) fn icon_arrived(&mut self, url: &str, result: Result<Body, String>) {
        if self.view.borrow().presence.icon.as_deref() != Some(url) {
            return;
        }
        let file = result.ok().and_then(|body| {
            if lean_paint::is_ico(&body.bytes) {
                lean_paint::ico_to_png(&body.bytes)
            } else {
                Some(body.bytes)
            }
        });
        let icon = file.map(Arc::<[u8]>::from).filter(|bytes| {
            let start = bytes.iter().find(|b| !b.is_ascii_whitespace() && !matches!(b, 0xef | 0xbb | 0xbf));
            if bytes.len() > MOST_BYTES || start == Some(&b'<') {
                return false;
            }
            let store = ImageStore::new(0);
            let size = store.add(bytes.clone()).ok().and_then(|id| store.size(id));
            size.is_some_and(|(w, h)| w <= MOST_SIDE && h <= MOST_SIDE)
        });
        self.updates.push(Update::Icon(icon));
    }
}
