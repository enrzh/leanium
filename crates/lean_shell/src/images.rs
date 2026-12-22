//! Images: finding the URLs a page uses, fetching them in parallel, registering them.

use std::collections::HashMap;
use std::sync::Arc;

use lean_dom::{atoms as a, Document, NodeId};
use lean_net::Client;
use lean_paint::{ImageError, ImageStore};
use lean_style::{BackgroundImage, Display, MediaQueryList, StyleContext, StyleMap, Url};

use crate::options::{Budget, LoadOptions};
use crate::page::{LoadedImage, LoadedImages, ResourceError, ResourceKind};
use crate::pool::{fetch_all, Job};
use crate::security::{Destination, PageSecurity, SubresourceRequest};
use crate::urls::{parse_srcset, resolve_url, select_candidate, slot_width, Candidate, Descriptor};

/// Formats the image store can decode.
pub(crate) const ACCEPT_IMAGE: &str = "image/webp,image/png,image/jpeg,image/gif,image/*;q=0.5,*/*;q=0.1";

/// Image types a `<source type>` may name that the store can decode.
fn type_supported(mime: &str) -> bool {
    let essence = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    matches!(
        essence.as_str(),
        "image/png" | "image/apng" | "image/jpeg" | "image/jpg" | "image/pjpeg" | "image/gif" | "image/webp"
    )
}

/// The reference (as written) an `<img>` loads: the first matching `<source>`
/// of a parent `<picture>`, else `srcset`/`src` of the element itself.
///
/// `cx` carries the viewport and device pixel ratio for `media`, `sizes` and
/// density selection.
pub fn pick_image_source(doc: &Document, img: NodeId, cx: &StyleContext) -> Option<String> {
    let matches = |m: &str| MediaQueryList::parse(m).matches(cx);
    let slot = |sizes: Option<&str>| slot_width(sizes.unwrap_or(""), cx.viewport.0, &matches);
    if let Some(picture) = doc.parent(img).filter(|&p| doc.tag(p) == Some(a::PICTURE)) {
        for source in doc.children(picture).take_while(|&c| c != img) {
            if doc.tag(source) != Some(a::SOURCE) {
                continue;
            }
            if doc.attr(source, a::MEDIA).is_some_and(|m| !matches(m)) {
                continue;
            }
            if doc.attr(source, a::TYPE).is_some_and(|t| !type_supported(t)) {
                continue;
            }
            let cands = parse_srcset(doc.attr(source, a::SRCSET).unwrap_or(""));
            if let Some(c) = select_candidate(&cands, cx.device_pixel_ratio, slot(doc.attr(source, a::SIZES))) {
                return Some(c.url.clone());
            }
        }
    }
    let src = doc.attr(img, a::SRC).map(str::trim).filter(|s| !s.is_empty());
    let mut cands = parse_srcset(doc.attr(img, a::SRCSET).unwrap_or(""));
    if cands.is_empty() {
        return src.map(str::to_owned);
    }
    // `src` counts as a 1x candidate unless the set uses widths or has a 1x already.
    let widths = cands.iter().any(|c| matches!(c.descriptor, Descriptor::Width(_)));
    let has_1x = cands
        .iter()
        .any(|c| matches!(c.descriptor, Descriptor::None) || c.descriptor == Descriptor::Density(1.0));
    if let (Some(src), false, false) = (src, widths, has_1x) {
        cands.push(Candidate {
            url: src.to_owned(),
            descriptor: Descriptor::None,
        });
    }
    select_candidate(&cands, cx.device_pixel_ratio, slot(doc.attr(img, a::SIZES))).map(|c| c.url.clone())
}

/// True if the element or one of its ancestors has `display: none`.
fn hidden(doc: &Document, styles: &StyleMap, node: NodeId) -> bool {
    std::iter::once(node)
        .chain(doc.ancestors(node))
        .any(|n| styles.get(n).is_some_and(|s| s.layout.display == Display::None))
}

/// Everything the page wants, in discovery order: `<img>` first, then CSS backgrounds.
struct Wanted {
    order: Vec<SubresourceRequest>,
    index: HashMap<String, usize>,
    nodes: Vec<(NodeId, usize)>,
}

impl Wanted {
    /// An image used twice is fetched as its first user asks for it.
    fn add(&mut self, request: SubresourceRequest) -> usize {
        if let Some(&i) = self.index.get(request.url.as_str()) {
            return i;
        }
        let i = self.order.len();
        self.index.insert(request.url.to_string(), i);
        self.order.push(request);
        i
    }
}

/// Fetches the page's images in parallel and registers them in a new store.
#[allow(clippy::too_many_arguments)]
pub(crate) fn load_images(
    client: &Client,
    page: &PageSecurity,
    doc: &Document,
    styles: &StyleMap,
    base: &Url,
    cx: &StyleContext,
    opts: &LoadOptions,
    budget: &Budget,
    errors: &mut Vec<ResourceError>,
) -> LoadedImages {
    let mut images = LoadedImages::new(ImageStore::new(opts.image_decoded_budget));
    if !opts.load_images {
        return images;
    }
    let mut wanted = Wanted {
        order: Vec::new(),
        index: HashMap::new(),
        nodes: Vec::new(),
    };
    let unresolved = |href: &str, errors: &mut Vec<ResourceError>| {
        // Relative references in a `data:` document have nothing to resolve against.
        if base.cannot_be_a_base() && Url::parse(href.trim()).is_err() {
            errors.push(ResourceError {
                url: href.trim().chars().take(120).collect(),
                kind: ResourceKind::Image,
                message: "relative URL in a document without a base".into(),
            });
        }
    };
    for node in doc.descendants(doc.root()) {
        if doc.tag(node) != Some(a::IMG) || !doc.is_html_element(node) || hidden(doc, styles, node) {
            continue;
        }
        let Some(href) = pick_image_source(doc, node, cx) else { continue };
        match resolve_url(Some(base), &href) {
            Some(url) => {
                let i = wanted.add(SubresourceRequest::of_element(url, Destination::Image, doc, node));
                wanted.nodes.push((node, i));
            }
            None => unresolved(&href, errors),
        }
    }
    for style in styles.styles() {
        for layer in style.visual.background_image.iter() {
            if let BackgroundImage::Url(u) = layer {
                if let Some(url) = resolve_url(Some(base), u) {
                    wanted.add(SubresourceRequest::new(url, Destination::Image));
                }
            }
        }
    }

    let jobs: Vec<Job> = wanted
        .order
        .into_iter()
        .map(|mut request| {
            request.accept = ACCEPT_IMAGE;
            Job {
                request,
                max_bytes: opts.max_image_bytes,
                timeout: opts.request_timeout,
            }
        })
        .collect();
    let results = fetch_all(client, page, &jobs, opts.workers, budget);
    let mut fail = |url: &str, message: String| {
        errors.push(ResourceError {
            url: url.chars().take(160).collect(),
            kind: ResourceKind::Image,
            message,
        });
    };
    for (job, res) in jobs.iter().zip(results) {
        let url = job.request.url.as_str();
        let resp = match res.map(|r| r.into_internal()) {
            Ok(r) if (200..300).contains(&r.status) => r,
            Ok(r) => {
                fail(url, format!("HTTP {}", r.status));
                continue;
            }
            Err(m) => {
                fail(url, m);
                continue;
            }
        };
        let bytes = resp.body.len();
        match images.store.add(Arc::<[u8]>::from(resp.body)) {
            Ok(id) => {
                let (width, height) = images.store.size(id).unwrap_or((0, 0));
                images.by_url.insert(url.to_owned(), LoadedImage { id, width, height, bytes });
            }
            Err(ImageError::Unsupported(why)) => fail(url, format!("unsupported image: {why}")),
            Err(e) => fail(url, e.to_string()),
        }
    }
    for (node, i) in wanted.nodes {
        images.by_node.insert(node, jobs[i].request.url.to_string());
    }
    images
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(html: &str, dpr: f32) -> Option<String> {
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let img = doc
            .descendants(doc.root())
            .find(|&n| doc.tag(n) == Some(a::IMG))
            .unwrap();
        let mut cx = StyleContext::new(1000.0, 800.0);
        cx.device_pixel_ratio = dpr;
        pick_image_source(&doc, img, &cx)
    }

    #[test]
    fn plain_src_and_srcset() {
        assert_eq!(pick("<img src=a.png>", 1.0).as_deref(), Some("a.png"));
        assert_eq!(pick("<img>", 1.0), None);
        let h = "<img src=a.png srcset='b.png 2x, c.png 3x'>";
        assert_eq!(pick(h, 1.0).as_deref(), Some("a.png"));
        assert_eq!(pick(h, 2.0).as_deref(), Some("b.png"));
        assert_eq!(pick(h, 5.0).as_deref(), Some("c.png"));
        let w = "<img src=fallback.png srcset='s.png 500w, l.png 2000w' sizes='50vw'>";
        // 50vw of 1000 is 500px: s = 1x, l = 4x.
        assert_eq!(pick(w, 1.0).as_deref(), Some("s.png"));
        assert_eq!(pick(w, 2.0).as_deref(), Some("l.png"));
    }

    #[test]
    fn picture_sources() {
        let h = "<picture><source srcset=x.avif type=image/avif><source srcset='n.png' media='(max-width: 400px)'>\
                 <source srcset='w.webp' type='image/webp'><img src=f.png></picture>";
        assert_eq!(pick(h, 1.0).as_deref(), Some("w.webp"));
        let h = "<picture><source srcset=x.svg type=image/svg+xml><img src=f.png></picture>";
        assert_eq!(pick(h, 1.0).as_deref(), Some("f.png"));
    }
}
