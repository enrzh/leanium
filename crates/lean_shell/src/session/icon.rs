//! The icon that the document names for itself, for the tab it is in.
//!
//! `<link rel=icon>` with a picture that the store can decode, an ICO file or an SVG
//! document, and `/favicon.ico` of the origin if the document names none. A drawing is
//! painted here, small, with our own code for SVG: that runs no scripts and fetches
//! nothing, and the window never gets the document.

use std::sync::Arc;

use lean_dom::{atoms as a, Document};
use lean_paint::{encode_png, render, Color, DisplayList, FontContext, ImageStore, Rect, Sampling};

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
/// Pixels per side of a drawing: it is shown 16 CSS px large.
const DRAWN: u32 = lean_ipc::icon::SIDE;
/// Nodes looked at.
const FAR: usize = 3000;

/// The reference of the icon: the last one that is not a drawing, or one that
/// says it has the size of a tab icon. If there are only drawings, the last of them.
fn declared(doc: &Document) -> Option<String> {
    let (mut found, mut drawn) = (None, None);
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
        let path = href.split(['?', '#']).next().unwrap_or(href);
        if drawing || path.ends_with(".svg") || href.starts_with("data:image/svg+xml") {
            drawn = Some(href.to_owned());
            continue;
        }
        let fits = doc.attr_by_name(node, "sizes").is_some_and(|s| s.split_ascii_whitespace().any(|s| s == "32x32"));
        found = Some(href.to_owned());
        if fits {
            break;
        }
    }
    found.or(drawn)
}

/// The first byte that is not white space or a mark of the encoding.
fn begins(bytes: &[u8]) -> Option<u8> {
    bytes.iter().copied().find(|b| !b.is_ascii_whitespace() && !matches!(b, 0xef | 0xbb | 0xbf))
}

/// Paints an SVG document as a PNG file with [`DRAWN`] pixels on each side.
fn draw(file: Arc<[u8]>, fonts: &FontContext) -> Option<Vec<u8>> {
    let images = ImageStore::new(0);
    let id = images.add(file).ok()?;
    images.load_svg_fonts(id, fonts);
    let (w, h) = images.size(id).map(|(w, h)| (w.max(1) as f32, h.max(1) as f32))?;
    let side = DRAWN as f32;
    let scale = (side / w).min(side / h);
    let (w, h) = (w * scale, h * scale);
    let mut list = DisplayList::new();
    list.image(id, Rect::new((side - w) / 2.0, (side - h) / 2.0, w, h), None, Sampling::default());
    let pixels = render(&list, &images, fonts, DRAWN, DRAWN, 1.0, Color::TRANSPARENT).ok()?;
    Some(encode_png(&pixels))
}

impl PageSession<'_> {
    /// Sends for the icon if the document names another one now. It comes as
    /// [`Update::Icon`]. For who shows tabs; nobody else needs it. Returns
    /// whether there is an update to take already.
    pub fn follow_icon(&mut self) -> bool {
        if self.frozen || self.is_gone() || self.is_parsing() || !self.options.load.load_images {
            return false;
        }
        // Asked for with every frame.
        let at = self.known_version();
        if at.is_some() && self.view.borrow().presence.icon_at == at {
            return false;
        }
        self.view.borrow_mut().presence.icon_at = at;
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
        let request = request.map(|u| SubresourceRequest { of_sheet: false, unseen: true, ..SubresourceRequest::new(u, Destination::Image) });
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
            } else if begins(&body.bytes) == Some(b'<') {
                let v = &mut *self.view.borrow_mut();
                draw(body.bytes.into(), v.fonts.get_or_insert_with(FontContext::new))
            } else {
                Some(body.bytes)
            }
        });
        let icon = file.map(Arc::<[u8]>::from).filter(|bytes| {
            if bytes.len() > MOST_BYTES || begins(bytes) == Some(b'<') {
                return false;
            }
            let store = ImageStore::new(0);
            let size = store.add(bytes.clone()).ok().and_then(|id| store.size(id));
            size.is_some_and(|(w, h)| w <= MOST_SIDE && h <= MOST_SIDE)
        });
        self.updates.push(Update::Icon(icon));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drawing_is_painted_small() {
        let fonts = FontContext::new();
        let svg = "<?xml version='1.0'?><svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 400 200'><script>x()</script>\
            <image href='http://127.0.0.1:1/x.png' width='400' height='200'/><rect width='400' height='200' fill='red'/></svg>";
        let png = draw(svg.as_bytes().into(), &fonts).unwrap();
        let store = ImageStore::new(0);
        let id = store.add(png).unwrap();
        assert_eq!(store.size(id), Some((DRAWN, DRAWN)));
        let mut list = DisplayList::new();
        list.image(id, Rect::new(0.0, 0.0, DRAWN as f32, DRAWN as f32), None, Sampling::default());
        let shown = render(&list, &store, &fonts, DRAWN, DRAWN, 1.0, Color::TRANSPARENT).unwrap();
        let at = |x: u32, y: u32| shown.data()[((y * DRAWN + x) * 4) as usize..][..4].to_vec();
        // As wide as there is room, and not stretched.
        assert_eq!((at(16, 16), at(16, 2)), (vec![255, 0, 0, 255], vec![0; 4]));
        for bad in ["<html><svg></svg></html>", "<svg", "<!doctype html>no"] {
            assert!(draw(bad.as_bytes().into(), &fonts).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_drawing_is_taken_if_there_is_nothing_else() {
        let of = |html: &str| declared(&lean_dom::parse_html(html.as_bytes(), None));
        assert_eq!(of("<link rel=icon type=image/svg+xml href=a><link rel=icon href='b.svg?v=1'>").as_deref(), Some("b.svg?v=1"));
        assert_eq!(of("<link rel=icon href=a.png><link rel=icon href=b.svg>").as_deref(), Some("a.png"));
        assert_eq!(of("<link rel=mask-icon href=b.svg>"), None);
    }
}
