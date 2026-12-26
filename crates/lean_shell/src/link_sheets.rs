//! Which style sheets of `<link>` scripts may read, and what they have changed in them.
//!
//! A page may read what is of its own origin or came with the consent of the other one
//! (CORS). The answer from the network says that, in a page process too, where it comes from
//! the browser; what is not known to be readable is not. A change belongs to one element: the
//! text by its URL stays what the server has sent.

use std::collections::HashMap;

use lean_dom::{atoms as a, Document, NodeId};
use lean_js::LinkSheet;
use lean_style::LoadedCss;

use crate::script_host::Services;
use crate::security::{SubresourceResponse, Tainting};

/// Most bytes of changed sheets in a document.
const MAX_CHANGED: usize = 64 << 20;

struct Changed {
    url: String,
    css: LoadedCss,
    stamp: u32,
}

#[derive(Default)]
pub(crate) struct LinkSheets {
    /// Those that can be read, with a number for each text.
    open: HashMap<String, u32>,
    changed: HashMap<NodeId, Changed>,
    last: u32,
}

impl LinkSheets {
    /// What script has made of the sheet of this element.
    pub fn changed(&self, link: NodeId, url: &str) -> Option<LoadedCss> {
        self.changed.get(&link).filter(|c| c.url == url).map(|c| c.css.clone())
    }

    fn stamp(&mut self) -> u32 {
        self.last = self.last.wrapping_add(1).max(1);
        self.last
    }
}

/// Whether script may read what has come.
pub(crate) fn is_open(result: &Result<SubresourceResponse, String>) -> bool {
    result.as_ref().is_ok_and(|r| r.tainting != Tainting::Opaque)
}

impl Services {
    /// A sheet is here, or has failed. `open`: see [`is_open`].
    pub fn put_sheet(&mut self, url: String, css: Option<LoadedCss>, open: bool) {
        self.links.open.remove(&url);
        if open && css.is_some() {
            let stamp = self.links.stamp();
            self.links.open.insert(url.clone(), stamp);
        }
        self.css.insert(url, css);
    }

    /// The sheet is not to be used, or comes anew.
    pub fn drop_sheet(&mut self, url: &str) {
        self.links.open.remove(url);
        self.css.remove(url);
    }

    /// The URL of the sheet of an element, if that is here.
    fn sheet_url(&self, doc: &Document, link: NodeId) -> Option<String> {
        if doc.tag(link) != Some(a::LINK) || !doc.is_html_element(link) || !doc.is_connected(link) {
            return None;
        }
        let href = doc.attr(link, a::HREF).map(crate::urls::bare).filter(|h| !h.is_empty())?;
        let url = self.page.security.base(doc).join(href).ok()?.to_string();
        // One that was fetched on a guess is nobody's yet.
        let is_here = matches!(self.css.get(&url), Some(Some(_))) && !self.guessed.contains(&url);
        is_here.then_some(url)
    }

    /// The text for `cssRules`, unless it is that of the stamp.
    pub fn link_sheet(&mut self, doc: &Document, link: NodeId, known: u32) -> LinkSheet {
        let Some(url) = self.sheet_url(doc, link) else { return LinkSheet::Missing };
        let Some(&stamp) = self.links.open.get(&url) else { return LinkSheet::Foreign };
        let changed = self.links.changed.get(&link).filter(|c| c.url == url);
        let stamp = changed.map_or(stamp, |c| c.stamp);
        if stamp == known {
            return LinkSheet::Same;
        }
        if let Some(changed) = changed {
            return LinkSheet::Text { stamp, text: changed.css.text.clone() };
        }
        self.unpack_sheets();
        let text = self.css.get(&url).and_then(Option::as_ref).map(|css| css.text.clone());
        LinkSheet::Text { stamp, text: text.unwrap_or_default() }
    }

    /// Script has changed the rules. Returns the stamp of the text, 0 if it is not taken.
    pub fn set_link_sheet(&mut self, doc: &Document, link: NodeId, text: String) -> u32 {
        let Some(url) = self.sheet_url(doc, link).filter(|url| self.links.open.contains_key(url)) else { return 0 };
        self.links.changed.retain(|n, _| *n != link && doc.is_connected(*n));
        let others: usize = self.links.changed.values().map(|c| c.css.text.len()).sum();
        if others.saturating_add(text.len()) > MAX_CHANGED {
            // The old change is gone as well: the page has what the server has sent.
            self.arrivals += 1;
            return 0;
        }
        // Its URLs are relative to where it came from.
        let final_url = self.css.get(&url).and_then(Option::as_ref).and_then(|css| css.final_url.clone());
        let stamp = self.links.stamp();
        self.links.changed.insert(link, Changed { url, css: LoadedCss { text, final_url }, stamp });
        // The sheets are collected again, as if one had arrived.
        self.arrivals += 1;
        stamp
    }
}
