//! From a loaded page to what is painted of it.
//!
//! [`default_renderer`] is the layout engine: `lean_layout` places the boxes and
//! records the display list. It gets the pictures of the page through
//! [`ImageResolver`](lean_layout::ImageResolver): those of elements by their node, those of `url(...)` by their
//! URL. The binary, [`capture`](crate::capture) and the tests go through a [`Renderer`], so
//! that a test can put [`placeholder_renderer`] in its place, which draws the
//! title and the text without any layout.
//!
//! Live pages do not come here: [`session`](crate::session) keeps the layout
//! and updates it.

use lean_dom::{atoms as a, Document, NodeId, NodeKind};
use lean_paint::{Color, DisplayList, FontContext, FontFamily, FontRequest, GenericFamily, Point, Rect};
use lean_style::{Display, StyleMap};

use crate::loader::context;
use crate::options::Viewport;
use crate::page::LoadedPage;

/// What a renderer produces.
pub struct RenderOutput {
    /// The page in CSS px, y down.
    pub list: DisplayList,
    /// Height of the whole document in CSS px (for `--full-page`).
    pub content_height: f32,
    /// Width of the whole document in CSS px.
    pub content_width: f32,
}

/// Turns a styled page into a display list: layout plus recording.
///
/// The styles are mutable because `@container` rules depend on the layout.
pub type Renderer = fn(&LoadedPage, &mut StyleMap, &mut FontContext, Viewport) -> RenderOutput;

/// The renderer the shell uses: `lean_layout`.
pub fn default_renderer() -> Renderer {
    layout_renderer
}

/// Resolves images of the loaded page for `lean_layout`.
struct PageImages<'a>(&'a LoadedPage, &'a StyleMap, &'a FontContext);

impl lean_layout::ImageResolver for PageImages<'_> {
    fn element_image(&self, doc: &Document, element: NodeId) -> Option<lean_layout::ResolvedImage> {
        let images = &self.0.images;
        if doc.tag(element) == Some(a::SVG) {
            return images.drawings.borrow_mut().picture(
                doc,
                self.1,
                &images.store,
                self.2,
                element,
                self,
            );
        }
        if matches!(doc.tag(element), Some(a::CANVAS | a::IFRAME)) {
            return images.canvases.borrow().picture(doc, element);
        }
        // A film that has begun is before the poster.
        if doc.tag(element) == Some(a::VIDEO) {
            if let Some(frame) = images.canvases.borrow().picture(doc, element) {
                return Some(frame);
            }
        }
        images.for_node(element).map(|i| resolved(i, images.density(element)))
    }

    fn has_failed(&self, _: &Document, element: NodeId) -> bool {
        self.0.images.by_node.get(&element).is_some_and(|u| self.0.images.failed.contains(&u.0))
    }

    fn url_image(&self, url: &str) -> Option<lean_layout::ResolvedImage> {
        self.0.images.get(url).map(|i| resolved(i, 1.0))
    }

    fn intrinsic_size(&self, id: lean_paint::ImageId) -> Option<lean_paint::IntrinsicSize> {
        self.0.images.store.intrinsic_size(id)
    }
}

pub(crate) fn resolved(image: &crate::page::LoadedImage, density: f32) -> lean_layout::ResolvedImage {
    lean_layout::ResolvedImage {
        id: image.id,
        size: lean_layout::Size { width: image.width as f32 / density, height: image.height as f32 / density },
    }
}

/// The page laid out with its pictures.
pub(crate) fn lay_out(
    page: &LoadedPage,
    styles: &mut StyleMap,
    fonts: &mut FontContext,
    viewport: Viewport,
) -> lean_layout::LayoutResult {
    let size = lean_layout::Size { width: viewport.width, height: viewport.height };
    page.images.register_fonts(&page.url.origin().ascii_serialization(), fonts);
    for (_, image) in page.images.iter() {
        page.images.store.load_svg_fonts(image.id, fonts);
    }
    page.images.drawings.borrow_mut().begin();
    let doc = &page.document;
    let mut result = lean_layout::layout_document(doc, styles, fonts, &PageImages(page, styles, fonts), size);
    if styles.has_containers() {
        let defined = |n: NodeId| page.is_defined(n);
        let cx = page.sheets_of_trees(&defined).dress(&context(&page.url, viewport), Some(&page.states));
        lean_layout::settle_containers(
            &mut result,
            styles,
            fonts,
            |styles, sizes| styles.resize_containers(doc, &cx, &page.sheets, sizes),
            |result, styles, changes| {
                result.update(doc, styles, fonts, &PageImages(page, styles, fonts), changes);
            },
        );
    }
    page.images.drawings.borrow_mut().html_effects(doc, styles, &page.images.store, fonts, &mut result);
    page.images.drawings.borrow_mut().end(&page.images.store);
    for (&node, &to) in &page.scrolls {
        result.scroll_to(node, to);
    }
    result
}

/// The real renderer: `lean_layout` lays the page out and records it.
pub fn layout_renderer(
    page: &LoadedPage,
    styles: &mut StyleMap,
    fonts: &mut FontContext,
    viewport: Viewport,
) -> RenderOutput {
    let result = lay_out(page, styles, fonts, viewport);
    let content = result.content_size();
    let width = content.width.max(viewport.width);
    let height = content.height.max(viewport.height);
    let part = match page.scroll.get() {
        (0.0, 0.0) => Rect::new(0.0, 0.0, width, height),
        // Now that pictures are there, the page may have another size.
        (x, y) => {
            let (x, y) = (x.min(width - viewport.width), y.min(height - viewport.height));
            Rect::new(x, y, viewport.width, viewport.height)
        }
    };
    let mut list = result.display_list(fonts, part);
    page.images.canvases.borrow().nest_frames(&mut list, false);
    RenderOutput { list, content_height: content.height, content_width: content.width }
}

const MARGIN: f32 = 24.0;
const MAX_LINES: usize = 20_000;

/// A stand-in for layout: a white page with the title and the body text,
/// shaped and wrapped word by word. No boxes, colours or images.
pub fn placeholder_renderer(
    page: &LoadedPage,
    styles: &mut StyleMap,
    fonts: &mut FontContext,
    viewport: Viewport,
) -> RenderOutput {
    let mut list = DisplayList::new();
    let width = viewport.width.max(64.0);
    let text_width = (width - 2.0 * MARGIN).max(32.0);
    let regular = FontRequest::new([FontFamily::Generic(GenericFamily::SansSerif)]);
    let bold = regular.clone().with_weight(700);
    let mut y = MARGIN;
    let mut lines = 0;

    if let Some(title) = page.title() {
        y = flow(&mut list, fonts, &bold, 24.0, &title, MARGIN, y, text_width, &mut lines);
        list.fill_rect(Rect::new(MARGIN, y + 4.0, text_width, 1.0), Color::rgb(200, 200, 200));
        y += 20.0;
    }
    for paragraph in body_paragraphs(&page.document, styles) {
        y = flow(&mut list, fonts, &regular, 14.0, &paragraph, MARGIN, y, text_width, &mut lines);
        y += 8.0;
        if lines >= MAX_LINES {
            break;
        }
    }
    list.shrink_to_fit();
    RenderOutput {
        list,
        content_height: y + MARGIN,
        content_width: width,
    }
}

/// Lays `text` out in lines at `(x, y)`; returns the y below the last line.
#[allow(clippy::too_many_arguments)]
fn flow(
    list: &mut DisplayList,
    fonts: &FontContext,
    request: &FontRequest,
    size: f32,
    text: &str,
    x: f32,
    mut y: f32,
    max_width: f32,
    lines: &mut usize,
) -> f32 {
    let metrics = fonts.primary_metrics(request, size);
    let line_height = ((metrics.ascent + metrics.descent + metrics.line_gap) * 1.15).max(size * 1.2);
    let space = fonts
        .shape(" ", request, size)
        .iter()
        .map(|r| r.advance)
        .sum::<f32>()
        .max(size * 0.25);
    let mut pen = 0.0f32;
    let mut started = false;
    for word in text.split_whitespace() {
        let runs = fonts.shape(word, request, size);
        let advance: f32 = runs.iter().map(|r| r.advance).sum();
        if started && pen + space + advance > max_width {
            pen = 0.0;
            y += line_height;
            *lines += 1;
            if *lines >= MAX_LINES {
                return y + line_height;
            }
            started = false;
        }
        if started {
            pen += space;
        }
        let mut at = pen;
        for run in &runs {
            list.shaped_run(run, Point::new(x + at, y + metrics.ascent), Color::BLACK, None);
            at += run.advance;
        }
        pen += advance;
        started = true;
    }
    if started {
        *lines += 1;
        y += line_height;
    }
    y
}

/// Visible text of `<body>`, one string per block.
fn body_paragraphs(doc: &Document, styles: &StyleMap) -> Vec<String> {
    let Some(body) = doc
        .descendants(doc.root())
        .find(|&n| doc.tag(n) == Some(a::BODY) && doc.is_html_element(n))
    else {
        return Vec::new();
    };
    let mut paragraphs = Vec::new();
    let mut current = String::new();
    let mut current_block: Option<NodeId> = None;
    for node in doc.descendants(body) {
        if doc.kind(node) != Some(NodeKind::Text) {
            continue;
        }
        let Some(text) = doc.text(node).filter(|t| !t.trim().is_empty()) else { continue };
        let mut block = None;
        let mut skip = false;
        for anc in doc.ancestors(node) {
            if !doc.is_element(anc) {
                continue;
            }
            if matches!(
                doc.tag(anc),
                Some(a::SCRIPT | a::STYLE | a::NOSCRIPT | a::TEMPLATE | a::HEAD | a::TITLE)
            ) {
                skip = true;
                break;
            }
            let display = styles.get(anc).map(|s| s.layout.display);
            if display == Some(Display::None) {
                skip = true;
                break;
            }
            if block.is_none() && !matches!(display, Some(Display::Inline | Display::Contents) | None) {
                block = Some(anc);
            }
        }
        if skip {
            continue;
        }
        if block != current_block && !current.is_empty() {
            paragraphs.push(std::mem::take(&mut current));
        }
        current_block = block;
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(text.trim());
    }
    if !current.is_empty() {
        paragraphs.push(current);
    }
    paragraphs
}
