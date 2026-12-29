//! Images: finding the URLs a page uses, fetching them in parallel with its
//! fonts, registering them.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_dom::{atoms as a, Document, Namespace, NodeId};
use lean_layout::{layout_document, LayoutResult, NoImages, Size};
use lean_net::{Client, ProfileMode};
use lean_paint::{unpack_font, FontContext, ImageError, ImageStore};
use lean_style::{
    BackgroundImage, ComputedStyle, Content, ContentItem, FontFace, MediaQueryList, StyleContext, StyleMap, Url,
};

use crate::canvas::SharedCanvases;
use crate::fonts::{self, walk_displayed};
use crate::options::{Budget, LoadOptions};
use crate::page::{LoadedImage, LoadedImages, PendingFont, ResourceError, ResourceKind};
use crate::pictures::{is_lazy, key_of, url_of};
use crate::places::Places;
use crate::pool::{Fetcher, Job, Wake};
use crate::security::{Credentials, Destination, Origin, PageSecurity, RequestMode, SubresourceRequest, SubresourceResponse, Tainting};
use crate::shadow::{around, below};
use crate::svg::without_fragment;
use crate::urls::{parse_srcset, resolve_url, select_candidate, slot_width, Candidate, Descriptor};
use crate::warm::Known;

/// Formats the image store can decode, AVIF first where the system reads it.
pub(crate) fn accept_image() -> &'static str {
    const ALL: &str = "image/avif,image/webp,image/svg+xml,image/png,image/jpeg,image/gif,image/*;q=0.5,*/*;q=0.1";
    if lean_sys::reads_avif() {
        ALL
    } else {
        ALL.trim_start_matches("image/avif,")
    }
}

/// Image types a `<source type>` may name that the store can decode.
pub(crate) fn type_supported(mime: &str) -> bool {
    let essence = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    matches!(
        essence.as_str(),
        "image/png" | "image/apng" | "image/jpeg" | "image/jpg" | "image/pjpeg" | "image/gif" | "image/webp" | "image/svg+xml"
    ) || essence == "image/avif" && lean_sys::reads_avif()
}

/// The reference (as written) an `<img>` loads: the first matching `<source>`
/// of a parent `<picture>`, else `srcset`/`src` of the element itself.
///
/// `cx` carries the viewport and device pixel ratio for `media`, `sizes` and
/// density selection.
pub fn pick_image_source(doc: &Document, img: NodeId, cx: &StyleContext) -> Option<String> {
    pick(doc, img, cx).map(|p| p.0)
}

/// The same with the density of the choice.
fn pick(doc: &Document, img: NodeId, cx: &StyleContext) -> Option<(String, f32)> {
    let matches = |m: &str| MediaQueryList::parse(m).matches(cx);
    let slot = |sizes: Option<&str>| slot_width(sizes.unwrap_or(""), cx.viewport, &matches);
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
            let slot = slot(doc.attr(source, a::SIZES));
            if let Some(c) = select_candidate(&cands, cx.device_pixel_ratio, slot) {
                return Some((c.url.clone(), density(c, slot)));
            }
        }
    }
    let src = doc.attr(img, a::SRC).map(crate::urls::bare).filter(|s| !s.is_empty());
    let mut cands = parse_srcset(doc.attr(img, a::SRCSET).unwrap_or(""));
    if cands.is_empty() {
        return src.map(|s| (s.to_owned(), 1.0));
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
    let slot = slot(doc.attr(img, a::SIZES));
    select_candidate(&cands, cx.device_pixel_ratio, slot).map(|c| (c.url.clone(), density(c, slot)))
}

/// Whatever a page says, a picture with fewer pixels per CSS px than this
/// would be larger than any page, and sizes without an end break what adds
/// them up.
const MIN_DENSITY: f32 = 1.0 / 65536.0;

/// Pixels per CSS px of a chosen candidate.
fn density(c: &Candidate, slot: f32) -> f32 {
    let density = match c.descriptor {
        Descriptor::Density(d) => d,
        Descriptor::Width(w) => w as f32 / slot,
        Descriptor::None => 1.0,
    };
    if density.is_finite() && density > 0.0 { density.max(MIN_DENSITY) } else { 1.0 }
}

/// An image or a font on its way.
pub(crate) enum Asset {
    /// Speculative GET. Only the partitioned HTTP cache keeps its response.
    Prefetch,
    /// A picture, by its [key](crate::pictures::key).
    Image(String),
    /// A file that drawings in the document refer to, by URL without fragment.
    Drawing(String),
    /// The font of an `@font-face` rule, from the source with this number.
    Font {
        rule: usize,
        source: usize,
        url: String,
    },
    /// The font of a `FontFace`, by the number of that.
    ScriptFont { number: u32, source: usize },
    /// A font from a `<link rel=preload>`, by URL.
    EarlyFont(String),
    /// The picture of the tab, by URL.
    Icon(String),
}

/// The contents of a file.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Body {
    pub bytes: Vec<u8>,
    /// Whether script may see them; see [`Tainting`].
    pub readable: bool,
    /// For a picture from the web: the site of the page and its own, see
    /// [`ImageStore::add_of`].
    pub site: Option<String>,
}

/// Fetches images and fonts and hands over their contents, fonts unpacked.
pub(crate) type AssetFetcher = Fetcher<Asset, Body>;

/// What a response brings, unless the server says that it is something else.
pub(crate) fn body_of(response: SubresourceResponse) -> Result<Body, String> {
    let readable = response.tainting != Tainting::Opaque;
    let response = response.into_internal();
    if !(200..300).contains(&response.status) {
        return Err(format!("HTTP {}", response.status));
    }
    Ok(Body { bytes: response.body, readable, site: None })
}

/// The same for a picture, which counts whatever the status says: servers have
/// one that says that there is none.
fn picture_of(response: SubresourceResponse) -> Result<Body, String> {
    let readable = response.tainting != Tainting::Opaque;
    let response = response.into_internal();
    let start = &response.body[..response.body.len().min(1024)];
    let known: [&[u8]; 4] = [b"\x89PNG", b"GIF8", b"\xff\xd8\xff", b"RIFF"];
    let is_picture = known.iter().any(|k| start.starts_with(k))
        || start.get(4..12) == Some(b"ftypavif")
        || start.windows(4).any(|w| w == b"<svg");
    if !(200..300).contains(&response.status) && !is_picture {
        return Err(format!("HTTP {}", response.status));
    }
    Ok(Body { bytes: response.body, readable, site: None })
}

/// See [`AssetFetcher`].
pub(crate) fn asset_fetcher(
    client: &Arc<Client>,
    page: &Arc<PageSecurity>,
    budget: &Arc<Budget>,
    workers: usize,
    wake: &Wake,
) -> AssetFetcher {
    // What has read a picture of a private window reads none of an ordinary one after it.
    let partition = if client.profile().mode() == ProfileMode::Ephemeral { "private " } else { "" };
    Fetcher::with(client, page, budget, workers, wake, move |job, page, response| {
        let picture = job.request.destination == Destination::Image;
        // Where it comes from in the end, not where it was asked for.
        let site = match job.request.url.scheme() {
            "http" | "https" if picture => {
                Url::parse(response.final_url()).ok().map(|u| format!("{partition}{}|{}", page.cache_site(), Origin::of(&u).site()))
            }
            _ => None,
        };
        let mut body = match picture {
            true => picture_of(response),
            false => body_of(response),
        }?;
        body.site = site;
        if job.request.destination == Destination::Font {
            body.bytes = unpack_font(body.bytes).map_err(|e| e.to_string())?;
        }
        Ok(body)
    })
}

/// The job for a picture.
pub(crate) fn image_job(mut request: SubresourceRequest, opts: &LoadOptions) -> (Asset, Job) {
    request.accept = accept_image();
    let asset = Asset::Image(key_of(&request));
    (asset, Job { request, max_bytes: opts.max_image_bytes, timeout: opts.request_timeout })
}

/// The job for the font of a rule, from its first usable source from
/// `source` on.
pub(crate) fn font_job(rules: &[FontFace], rule: usize, source: usize, opts: &LoadOptions) -> Option<(Asset, Job)> {
    face_job(rules.get(rule)?, rule, source, opts)
}

/// Same job when the caller already knows the face and its session index.
pub(crate) fn face_job(face: &FontFace, rule: usize, source: usize, opts: &LoadOptions) -> Option<(Asset, Job)> {
    let (source, request) = fonts::source(face, source)?;
    let asset = Asset::Font { rule, source, url: request.url.to_string() };
    Some((asset, Job { request, max_bytes: opts.max_font_bytes, timeout: opts.font_deadline }))
}

/// An element that shows a picture from a URL.
pub(crate) struct Element {
    pub node: NodeId,
    /// What it loads, or the reference that does not resolve.
    pub request: Result<SubresourceRequest, String>,
    /// Pixels of the picture per CSS px.
    pub density: f32,
    /// Whether it may wait until it is near the viewport.
    pub lazy: bool,
}

/// A `<use>` or `<image>` that refers to another file.
pub(crate) struct Use {
    /// The `<svg>` element around everything.
    pub svg: NodeId,
    /// The reference as written.
    pub link: String,
    pub request: SubresourceRequest,
}

/// The request for the file of a [`Use`].
fn external_use(doc: &Document, node: NodeId, base: &Url) -> Option<Use> {
    let href = |namespace| doc.attrs(node).find(|a| a.namespace == namespace && doc.atom_str(a.name) == "href");
    let link = href(Namespace::None).or_else(|| href(Namespace::XLink))?.value;
    let link = crate::urls::bare(link);
    if link.is_empty() || link.starts_with('#') || (doc.tag_name(node) == Some("image") && link.contains('#')) {
        return None;
    }
    let url = resolve_url(Some(base), link).filter(|u| !matches!(u.scheme(), "data" | "blob"))?;
    // Whole documents go only to the SVG reader. Do not start requests
    // for arbitrary image formats or for extensionless document URLs.
    if !link.contains('#') && !url.path().rsplit_once('.').is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("svg")) {
        return None;
    }
    let svg = around(doc, node).filter(|n| doc.tag(*n) == Some(a::SVG)).last()?;
    // Other origins may not be used, whatever they say.
    let mut request = SubresourceRequest { of_sheet: false, ..SubresourceRequest::new(url, Destination::Image) };
    request.mode = RequestMode::SameOrigin;
    request.credentials = Credentials::SameOrigin;
    Some(Use { svg, link: link.to_owned(), request })
}

/// The job for the file of a [`Use`].
pub(crate) fn drawing_job(mut request: SubresourceRequest, opts: &LoadOptions) -> (Asset, Job) {
    request.accept = accept_image();
    request.url.set_fragment(None);
    let asset = Asset::Drawing(without_fragment(&request.url));
    (asset, Job { request, max_bytes: opts.max_image_bytes, timeout: opts.request_timeout })
}

/// The pictures that a page shows.
#[derive(Default)]
pub(crate) struct Found {
    pub elements: Vec<Element>,
    /// Those that styles name.
    pub styles: Vec<SubresourceRequest>,
    /// The places in other files that drawings refer to.
    pub uses: Vec<Use>,
}

/// The reference of an element that shows a picture, with its density and
/// what it is requested as.
fn reference(doc: &Document, node: NodeId, cx: &StyleContext) -> Option<(String, f32, Destination)> {
    let attr = |name| doc.attr(node, name).map(crate::urls::bare).filter(|v| !v.is_empty());
    // Other contents are fetched for nothing.
    let picture = |href: &str| match attr(a::TYPE) {
        Some(kind) => type_supported(kind),
        None => {
            let path = href.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
            [".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg"].iter().any(|e| path.ends_with(e))
                || path.ends_with(".avif") && lean_sys::reads_avif()
                || path.starts_with("data:image/")
        }
    };
    let plain = |href: &str, destination| Some((href.to_owned(), 1.0, destination));
    match doc.tag(node)? {
        a::IMG => pick(doc, node, cx).map(|(href, density)| (href, density, Destination::Image)),
        a::INPUT if attr(a::TYPE).is_some_and(|t| t.eq_ignore_ascii_case("image")) => {
            plain(attr(a::SRC)?, Destination::Image)
        }
        a::VIDEO => plain(attr(a::POSTER)?, Destination::Image),
        a::OBJECT => attr(a::DATA).filter(|h| picture(h)).and_then(|h| plain(h, Destination::Object)),
        a::EMBED => attr(a::SRC).filter(|h| picture(h)).and_then(|h| plain(h, Destination::Object)),
        _ => None,
    }
}

/// The image URLs of a style.
pub(crate) fn style_urls(style: &ComputedStyle) -> impl Iterator<Item = &str> {
    let border = style.rare.extra.as_deref().map(|x| &x.border_image_source);
    // A fragment-only mask names an element here, not an image to fetch.
    let masks = style.rare.mask_image.iter().filter(|layer| {
        !matches!(layer, BackgroundImage::Url(u, _) if u.starts_with('#'))
    });
    let layers = style.visual.background_image.iter().chain(masks).chain(border);
    let layers = layers.filter_map(|layer| match layer {
        BackgroundImage::Url(u, _) => Some(&**u),
        _ => None,
    });
    let items = match &style.rare.content {
        Content::Items(items) => &items[..],
        _ => &[],
    };
    let items = items.iter().filter_map(|item| match item {
        ContentItem::Url(u) => Some(&**u),
        _ => None,
    });
    layers.chain(items).chain(style.text.list_style_image.as_deref())
}

// Keep the pseudo-style search off ordinary elements.
fn can_have_parts(doc: &Document, node: NodeId) -> bool {
    matches!(doc.tag(node), Some(a::INPUT | a::PROGRESS))
}

/// Finds the pictures of all displayed elements below `roots`.
pub(crate) fn find(doc: &Document, styles: &StyleMap, base: &Url, cx: &StyleContext, roots: &[NodeId]) -> Found {
    let mut found = Found::default();
    let mut left: HashSet<*const ComputedStyle> =
        styles.styles().iter().filter(|s| style_urls(s).next().is_some()).map(Rc::as_ptr).collect();
    let mut look = |node: NodeId, style: Option<&Rc<ComputedStyle>>| {
        if doc.is_html_element(node) {
            if let Some((href, density, destination)) = reference(doc, node, cx) {
                let request = match resolve_url(Some(base), &href) {
                    Some(url) => Ok(SubresourceRequest::of_element(url, destination, doc, node)),
                    None => Err(href),
                };
                let lazy = doc.tag(node) == Some(a::IMG) && is_lazy(doc, node);
                found.elements.push(Element { node, request, density, lazy });
            } else if doc.tag(node) == Some(a::IMG)
                && (doc.attr(node, a::SRCSET).is_some() || doc.parent(node).and_then(|p| doc.tag(p)) == Some(a::PICTURE))
            {
                // No usable candidate. Layout cannot decide this from the attributes alone.
                found.elements.push(Element { node, request: Err(String::new()), density: 1.0, lazy: false });
            }
        }
        if doc.namespace(node) == Some(Namespace::Svg) && matches!(doc.tag_name(node), Some("use" | "image")) {
            found.uses.extend(external_use(doc, node, base));
        }
        if left.is_empty() {
            return;
        }
        let parts = if can_have_parts(doc, node) {
            styles.control_parts(node)
        } else {
            [None; 2]
        };
        for style in [style, styles.before(node), styles.after(node)]
            .into_iter()
            .chain(parts)
            .flatten()
        {
            if left.remove(&Rc::as_ptr(style)) {
                let urls = style_urls(style).filter_map(|u| resolve_url(Some(base), u));
                found.styles.extend(urls.map(|u| SubresourceRequest::new(u, Destination::Image)));
            }
        }
    };
    for &root in roots {
        walk_displayed(doc, styles, root, &mut look);
    }
    found
}

/// The pictures that the document shows from `blob:` URLs, which only the
/// engine knows. `has` says which are at hand.
pub(crate) fn blobs(
    js: &crate::engine::Js,
    styles: Option<&StyleMap>,
    page: &PageSecurity,
    store: &ImageStore,
    has: &dyn Fn(&str) -> bool,
) -> Vec<(String, LoadedImage)> {
    let is_blob = |u: &str| crate::urls::bare(u).starts_with("blob:");
    let mut urls: HashSet<(String, Destination)> = js.with_document(|doc| {
        let own = |n| {
            let what = if matches!(doc.tag(n), Some(a::OBJECT | a::EMBED)) { Destination::Object } else { Destination::Image };
            [a::SRC, a::SRCSET, a::POSTER, a::DATA].into_iter().filter_map(move |name| Some((doc.attr(n, name)?, what)))
        };
        let all = below(doc, doc.root()).filter(|n| doc.tag(*n) != Some(a::IFRAME)).flat_map(own).filter(|v| is_blob(v.0));
        all.filter_map(|(v, what)| Some((v.split_ascii_whitespace().next()?.to_owned(), what))).collect()
    });
    let named = styles.into_iter().flat_map(|s| s.styles()).flat_map(|s| style_urls(s));
    urls.extend(named.filter(|u| is_blob(u)).map(|u| (u.to_owned(), Destination::Image)));
    let find = |(url, what): (String, Destination)| {
        let url = url.split('#').next()?.trim_end_matches(',');
        let key = crate::pictures::key(url, false, what);
        if has(&key) || !page.allows_blob(&Url::parse(url).ok()?, what) {
            return None;
        }
        let image = add(store, Body { bytes: js.blob(url)?.bytes, readable: true, site: None }).ok()?;
        Some((key, image))
    };
    urls.into_iter().filter_map(find).collect()
}

/// Whether there are pictures that depend on the layout.
pub(crate) fn has_lazy(doc: &Document) -> bool {
    below(doc, doc.root()).any(|n| doc.tag(n) == Some(a::IMG) && is_lazy(doc, n))
}

/// The requests that [`load_images`] would make now.
pub(crate) fn ahead(
    doc: &Document,
    styles: &StyleMap,
    layout: Option<(&LayoutResult, &FontContext)>,
    base: &Url,
    cx: &StyleContext,
    opts: &LoadOptions,
) -> Vec<(Asset, Job)> {
    let mut jobs = Vec::new();
    if opts.load_fonts {
        let rules = fonts::needed(doc, styles, &[doc.root()]);
        for (_, job) in rules.into_iter().filter_map(|rule| font_job(styles.font_faces(), rule, 0, opts)) {
            jobs.push((Asset::EarlyFont(job.request.url.to_string()), job));
        }
    }
    if opts.load_images {
        let found = find(doc, styles, base, cx, &[doc.root()]);
        let near = layout.map(|(l, fonts)| near(doc, styles, l, fonts, opts.lazy_margin));
        for element in found.elements {
            if !element.lazy || !opts.lazy_margin.is_finite() || near.as_ref().is_some_and(|near| near(element.node)) {
                jobs.extend(element.request.ok().map(|r| image_job(r, opts)));
            }
        }
        jobs.extend(found.styles.into_iter().map(|r| image_job(r, opts)));
    }
    jobs.retain(|j| !matches!(j.1.request.url.scheme(), "data" | "blob"));
    jobs
}

/// Which elements are near what is seen when nothing is scrolled, see
/// [`Places::is_near`].
fn near<'a>(doc: &'a Document, styles: &'a StyleMap, layout: &'a LayoutResult, fonts: &'a FontContext, margin: f32) -> impl Fn(NodeId) -> bool + 'a {
    let (index, scrolls) = (crate::places::Index::default(), HashMap::new());
    move |node| {
        let start = lean_paint::Point::new(0.0, 0.0);
        Places {
            doc,
            styles,
            layout,
            fonts,
            images: &lean_layout::NoImages,
            index: &index,
            scroll: (0.0, 0.0),
            start,
            scrolls: &scrolls,
        }
        .is_near(node, margin)
    }
}

/// The picture that an element shows, if it does not wait for being near the
/// viewport, with its density and what it is requested as.
pub(crate) fn shown(doc: &Document, node: NodeId, base: &Url, cx: &StyleContext) -> Option<(Url, f32, Destination)> {
    let (href, density, what) = reference(doc, node, cx)?;
    Some((resolve_url(Some(base), &href)?, density, what))
}

/// What was asked for already, so that nobody does it again.
#[derive(Default)]
pub(crate) struct Tried {
    /// Of pictures, their [keys](crate::pictures::key).
    pub urls: HashSet<String>,
    pub faces: Vec<FontFace>,
    /// Scripts still run, so what is under way for them is not dropped.
    pub goes_on: bool,
}

/// Fetches the page's images and fonts in parallel. The images join those
/// that scripts have loaded, the fonts kept for the first renderer.
#[allow(clippy::too_many_arguments)]
pub(crate) fn load_images(
    client: &Arc<Client>,
    page: &Arc<PageSecurity>,
    doc: &Document,
    styles: &StyleMap,
    known: Option<&LayoutResult>,
    base: &Url,
    cx: &StyleContext,
    opts: &LoadOptions,
    budget: &Arc<Budget>,
    context: &mut Option<FontContext>,
    errors: &mut Vec<ResourceError>,
    (canvases, by_url): (SharedCanvases, HashMap<String, LoadedImage>),
    tried: &mut Tried,
) -> LoadedImages {
    let started = Instant::now();
    let mut images = LoadedImages::new(canvases, page);
    images.by_url = by_url;
    let rules = styles.font_faces();
    let mut jobs: Vec<(Asset, Job)> = Vec::new();
    if opts.load_fonts {
        let origin = page.url().origin().ascii_serialization();
        let here = |rule: &usize| context.as_ref().is_some_and(|c| fonts::is_here(c, &origin, &rules[*rule]));
        let needed = fonts::needed(doc, styles, &[doc.root()]).into_iter().filter(|rule| !here(rule) && !tried.faces.contains(&rules[*rule]));
        let needed: Vec<usize> = needed.collect();
        tried.faces.extend(needed.iter().map(|rule| rules[*rule].clone()));
        jobs.extend(needed.into_iter().filter_map(|rule| font_job(rules, rule, 0, opts)));
    }
    let found = if opts.load_images { find(doc, styles, base, cx, &[doc.root()]) } else { Found::default() };
    let seen = &mut tried.urls;
    seen.extend(images.by_url.keys().cloned());
    let mut later = Vec::new();
    for element in found.elements {
        let request = match element.request {
            Ok(request) => request,
            Err(href) => {
                // It has failed already, under a key that no address has.
                images.by_node.insert(element.node, (String::new(), 1.0));
                images.failed.insert(String::new());
                // Relative references in a `data:` document have nothing to
                // resolve against.
                if !href.is_empty() && base.cannot_be_a_base() && Url::parse(&href).is_err() && seen.insert(href.clone()) {
                    errors.push(ResourceError {
                        url: href.trim().chars().take(120).collect(),
                        kind: ResourceKind::Image,
                        message: "relative URL in a document without a base".into(),
                    });
                }
                continue;
            }
        };
        let key = key_of(&request);
        images.by_node.insert(element.node, (key.clone(), element.density));
        if element.lazy && opts.lazy_margin.is_finite() {
            later.push((element.node, request));
        } else if seen.insert(key) {
            // An image used twice is fetched as its first user asks for it.
            jobs.push(image_job(request, opts));
        }
    }
    for u in found.uses {
        if images.drawings.borrow_mut().refers(u.svg, &u.link, &u.request.url) {
            jobs.push(drawing_job(u.request, opts));
        }
    }
    for request in found.styles {
        if seen.insert(request.url.to_string()) {
            jobs.push(image_job(request, opts));
        }
    }
    seen.extend(jobs.iter().filter(|j| matches!(j.0, Asset::Font { .. })).map(|j| j.1.request.url.to_string()));
    // Only the engine knows what they are.
    jobs.retain(|j| j.1.request.url.scheme() != "blob");
    let mut fonts = Vec::new();
    let mut early_fonts = Default::default();
    let mut early_images = HashSet::new();
    // Fonts that arrived before anybody asked.
    let mut here = VecDeque::new();
    if jobs.is_empty() && later.is_empty() && tried.goes_on {
        return images;
    }
    let mut early = budget.take_early();
    if let Some(e) = &mut early {
        e.follow(page);
        early_images.extend(std::mem::take(&mut e.images));
        early_fonts = std::mem::take(&mut e.fonts);
    }
    if jobs.is_empty() && later.is_empty() {
        return images;
    }

    let fetcher = asset_fetcher(client, page, budget, opts.workers.min(jobs.len() + later.len()), &Wake::default());
    // Images whose results count: others were sent for ahead of time in vain.
    let mut wanted: HashSet<String> = HashSet::new();
    let mut in_flight = 0;
    let mut early_in_flight = 0;
    let mut submit = |fetcher: &AssetFetcher, asset: Asset, job: Job, in_flight: &mut usize, early_in_flight: &mut usize| {
        let known = match &asset {
            Asset::Image(url) => {
                wanted.insert(url.clone());
                early_images.contains(url)
            }
            Asset::Font { rule, source, url } => match early_fonts.want(url, *rule, *source) {
                Known::Flying => true,
                Known::No => false,
                Known::Here(result) => {
                    *in_flight += 1;
                    here.push_back((asset, result.map(|bytes| Body { bytes, readable: false, site: None })));
                    return;
                }
            },
            Asset::EarlyFont(_) | Asset::ScriptFont { .. } | Asset::Drawing(_) | Asset::Prefetch | Asset::Icon(_) => false,
        };
        *in_flight += 1;
        if known {
            *early_in_flight += 1;
        } else {
            fetcher.submit(asset, job);
        }
    };
    for (asset, job) in jobs {
        submit(&fetcher, asset, job, &mut in_flight, &mut early_in_flight);
    }
    if !later.is_empty() {
        // The other images have no size yet, so this page is rather too short
        // and lets in some more than needed.
        let size = Size::new(cx.viewport.0, cx.viewport.1);
        let mut own = None;
        let layout = known.unwrap_or_else(|| {
            let context = context.get_or_insert_with(FontContext::new);
            own.insert(layout_document(doc, styles, context, &NoImages, size))
        });
        let fonts = context.get_or_insert_with(FontContext::new);
        let near = near(doc, styles, layout, fonts, opts.lazy_margin);
        for (node, request) in later {
            if near(node) && seen.insert(key_of(&request)) {
                let (asset, job) = image_job(request, opts);
                submit(&fetcher, asset, job, &mut in_flight, &mut early_in_flight);
            }
        }
    }
    let mut fail = |url: &str, kind: ResourceKind, message: String| {
        errors.push(ResourceError { url: url_of(url).chars().take(160).collect(), kind, message });
    };
    let give_up = Instant::now() + opts.overall_deadline;
    while in_flight > 0 {
        // Two sources of results: look at one while waiting for the other.
        let ready = here.pop_front().map(|r| (r, false));
        let ahead = early.as_ref().filter(|_| ready.is_none() && early_in_flight > 0);
        let both = early_in_flight < in_flight;
        let next = match ahead {
            None if ready.is_some() => ready,
            Some(e) => e.fetcher.next(if both { Duration::ZERO } else { opts.overall_deadline }).map(|r| (r, true)),
            None => None,
        };
        let next = next.or_else(|| {
            // Every request has a limit of its own; this is for a lost thread.
            let wait = if ahead.is_some() { Duration::from_millis(2) } else { opts.overall_deadline };
            fetcher.next(wait).map(|r| (r, false))
        });
        let ((asset, result), was_early) = match next {
            Some(next) => next,
            None if Instant::now() < give_up => continue,
            None => break,
        };
        let (asset, result) = match asset {
            Asset::EarlyFont(url) => match early_fonts.arrived(&url, result.map(|b| b.bytes)) {
                Some((rule, source, result)) => (Asset::Font { rule, source, url }, result.map(|bytes| Body { bytes, readable: false, site: None })),
                None => continue,
            },
            Asset::Image(url) if was_early && !wanted.contains(&url) => {
                early_images.remove(&url);
                // Without pictures this time, the next round needs it. Nor is
                // it lost for an element that is not shown.
                let needed = !opts.load_images || tried.goes_on;
                if let Some(image) = result.ok().filter(|_| needed).and_then(|body| add(&images.store, body).ok()) {
                    images.by_url.insert(url, image);
                }
                continue;
            }
            other => (other, result),
        };
        in_flight -= 1;
        early_in_flight -= usize::from(was_early);
        if let (true, Asset::Image(url)) = (was_early, &asset) {
            early_images.remove(url);
        }
        match asset {
            Asset::EarlyFont(_) | Asset::ScriptFont { .. } | Asset::Prefetch | Asset::Icon(_) => {}
            Asset::Drawing(url) => match result {
                Ok(body) => drop(images.drawings.borrow_mut().arrived(&url, &body.bytes)),
                Err(why) => fail(&url, ResourceKind::Image, why),
            },
            Asset::Image(url) => match result.map(|body| add(&images.store, body)) {
                Ok(Ok(image)) => {
                    images.by_url.insert(url, image);
                }
                Ok(Err(why)) => fail(&url, ResourceKind::Image, why),
                Err(why) => fail(&url, ResourceKind::Image, why),
            },
            Asset::Font { rule, source, url } => match result {
                Ok(data) => fonts.push(PendingFont { rule, face: rules[rule].clone(), url, data: data.bytes }),
                Err(why) => {
                    fail(&url, ResourceKind::Font, why);
                    let more = started.elapsed() < opts.font_deadline;
                    if let Some((asset, job)) = font_job(rules, rule, source + 1, opts).filter(|_| more) {
                        in_flight += 1;
                        fetcher.submit(asset, job);
                    }
                }
            },
        }
    }
    if let Some(mut early) = early.filter(|_| !opts.load_images || tried.goes_on) {
        early.images.extend(early_images);
        early.fonts = early_fonts;
        budget.keep_early(Some(early));
    }
    fonts.sort_by_key(|f| f.rule);
    images.fonts = RefCell::new(fonts);
    images
}

/// Registers a picture.
pub(crate) fn add(store: &ImageStore, body: Body) -> Result<LoadedImage, String> {
    let (bytes, readable) = (body.bytes.len(), body.readable);
    let id = store.add_of(Arc::<[u8]>::from(body.bytes), body.site.as_deref()).map_err(|e| match e {
        ImageError::Unsupported(why) => format!("unsupported image: {why}"),
        e => e.to_string(),
    })?;
    let (width, height) = store.size(id).unwrap_or((0, 0));
    Ok(LoadedImage { id, width, height, bytes, readable })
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
    fn only_controls_need_the_part_lookup() {
        let doc = lean_dom::parse_html(b"<div><input><p></p><progress></progress></div>", None);
        let owners: Vec<_> = doc
            .descendants(doc.root())
            .filter(|&n| can_have_parts(&doc, n))
            .filter_map(|n| doc.tag(n))
            .collect();
        assert_eq!(owners, [a::INPUT, a::PROGRESS]);
    }

    #[test]
    fn all_kinds_of_pictures_are_found() {
        let html = "<!doctype html><style>::-webkit-slider-thumb{background:url(knob.png)} ::-webkit-progress-value{background:url(fill.png)} .m{mask-image:url(m.svg)} li{list-style-image:url(l.png)} .c::before{content:url(c.png)}\
             .s{background-image:image-set('s.png' 1x,'s2.png' 2x)} .gone{background-image:url(gone.png)} .no{display:none}</style>\
             <div></div><progress></progress><input type=range><video poster=v.png></video><input type=image src=i.png><object data=o.svg></object><object data=o.pdf></object>\
             <embed src=e type=image/png><embed src=f.swf><img src=a.png loading=lazy><img srcset='w.png 2x'>\
             <ul><li class=m></ul><p class=c></p><p class=s></p><div class='gone no'><img src=x.png></div>";
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let base = Url::parse("https://a.test/").unwrap();
        let cx = StyleContext::new(1000.0, 800.0).with_base_url("https://a.test/");
        let found = find(&doc, &lean_style::compute_styles(&doc, &cx), &base, &cx, &[doc.root()]);
        let name = |r: &SubresourceRequest| r.url.path()[1..].to_owned();
        let elements: Vec<_> = found.elements.iter().map(|e| name(e.request.as_ref().unwrap())).collect();
        assert_eq!(elements, ["v.png", "i.png", "o.svg", "e", "a.png", "w.png"]);
        assert_eq!(found.elements.iter().map(|e| e.lazy).collect::<Vec<_>>(), [false, false, false, false, true, false]);
        assert_eq!(found.elements[5].density, 2.0);
        assert_eq!(found.elements[2].request.as_ref().unwrap().destination, Destination::Object);
        let mut styles: Vec<_> = found.styles.iter().map(name).collect();
        styles.sort();
        assert_eq!(
            styles,
            ["c.png", "fill.png", "knob.png", "l.png", "m.svg", "s.png"]
        );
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
        let first = if lean_sys::reads_avif() { "x.avif" } else { "w.webp" };
        assert_eq!(pick(h, 1.0).as_deref(), Some(first));
        let h = "<picture><source srcset=x.svg type=image/svg+xml><img src=f.png></picture>";
        assert_eq!(pick(h, 1.0).as_deref(), Some("x.svg"));
    }
}
