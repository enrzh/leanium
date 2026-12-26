//! The document of a frame whose address is that of a picture: a body with one
//! `<img>` ("loading a media document" in the HTML standard).
//!
//! The picture is what the request for the document has brought. It is not sent
//! for again, so the policies of its own response do not keep it away. A tab
//! has such documents only for what script has made (`blob:`); a picture from the
//! network is a file to be saved there.

use lean_style::Url;

use crate::images::{self, Body};
use crate::pictures;
use crate::script_host::Services;
use crate::security::{Destination, Origin};
use crate::urls::resolve_url;

/// Whether a type is that of a picture which such a document can show. SVG is a
/// document itself.
pub(crate) fn takes(mime: &str) -> bool {
    let essence = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    essence.starts_with("image/") && !essence.ends_with("+xml") && images::type_supported(&essence)
}

/// Puts the picture where the element looks for it, and returns the markup of
/// the document. One that has more than `most` bytes is broken.
pub(crate) fn make(services: &mut Services, url: &Url, bytes: Vec<u8>, most: usize) -> String {
    if let (true, Some(at)) = (services.pictures.is_on(), resolve_url(None, url.as_str())) {
        let page = &services.page.security;
        // Whom it may share a process for decoding with, as for other pictures.
        let site = matches!(at.scheme(), "http" | "https").then(|| format!("{}|{}", page.cache_site(), Origin::of(&at).site()));
        let body = Body { bytes, readable: !page.origin().is_opaque(), site };
        let store = services.canvases.borrow().images.clone();
        let image = if body.bytes.len() <= most { images::add(&store, body).ok() } else { None };
        let key = pictures::key(at.as_str(), false, Destination::Image);
        services.pictures.begin(&key);
        services.pictures.landed(&key, image);
    }
    markup(url.as_str())
}

fn markup(url: &str) -> String {
    let src = url.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
    format!("<html><head></head><body topmargin=0 leftmargin=0><img src=\"{src}\"></body></html>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_a_picture() {
        for mime in ["image/png", "image/jpeg", "IMAGE/GIF; a=b", "image/webp"] {
            assert!(takes(mime), "{mime}");
        }
        for mime in ["image/svg+xml", "image/x-unknown", "text/html", "video/mp4", ""] {
            assert!(!takes(mime), "{mime}");
        }
    }

    #[test]
    fn an_address_stays_in_its_attribute() {
        let url = "https://a.test/a.png?x=1&lt;y\"><script>";
        let doc = lean_dom::parse_html(markup(url).as_bytes(), None);
        let img = doc.descendants(doc.root()).find(|n| doc.tag(*n) == Some(lean_dom::atoms::IMG)).unwrap();
        assert_eq!(doc.attr(img, lean_dom::atoms::SRC), Some(url));
        assert!(!doc.descendants(doc.root()).any(|n| doc.tag(n) == Some(lean_dom::atoms::SCRIPT)));
    }
}
