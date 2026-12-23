//! `lean_layout`: from styled DOM to positioned boxes and a display list.
//!
//! [`layout_document`] builds the box tree of a
//! [`Document`](lean_dom::Document), lays it out for a viewport and returns a
//! [`LayoutResult`]. That owns everything needed to paint:
//! [`LayoutResult::display_list`] records any visible part of the page without
//! another layout.
//!
//! Glyphs are not kept. Lines store text ranges, and the visible ones are
//! shaped again when they are painted (through a small cache), so a long page
//! costs a few dozen bytes per line.
//!
//! ```
//! use lean_layout::{layout_document, NoImages, Rect, Size};
//! let doc = lean_dom::parse_html(b"<body style='margin:0'><p>Hello</p>", None);
//! let styles = lean_style::compute_styles(&doc, &lean_style::StyleContext::new(800.0, 600.0));
//! let fonts = lean_paint::FontContext::new();
//! let page = layout_document(&doc, &styles, &fonts, &NoImages, Size::new(800.0, 600.0));
//! let list = page.display_list(&fonts, Rect::new(0.0, 0.0, 800.0, 600.0));
//! assert_eq!(page.content_size().width, 800.0);
//! # let _ = list;
//! ```
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod abs;
mod background;
mod box_map;
mod boxes;
mod breaks;
mod build;
mod columns;
mod engine;
mod finish;
mod flex;
mod flow;
mod hit;
#[cfg(test)]
mod hit_tests;
mod inline;
mod nodes;
mod paint;
mod paint_box;
#[cfg(test)]
mod random;
mod table;
#[cfg(test)]
mod tests;
mod text;
mod update;
mod words;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use lean_dom::{Document, NodeId};
use lean_paint::{Color, DisplayList, FontContext, ImageId, IntrinsicSize};
use lean_style::{ComputedStyle, ContainerSize, ContainerType, RestyleResult, StyleMap};

pub use hit::{HitResult, ScrollBox, TextPosition};
pub use lean_paint::{Point, Rect};
pub use update::{Change, Updated};

/// A width and height in CSS px.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    /// Width.
    pub width: f32,
    /// Height.
    pub height: f32,
}

impl Size {
    /// Creates a size.
    pub const fn new(width: f32, height: f32) -> Self {
        Size { width, height }
    }
}

/// An image that is registered with the caller's
/// [`ImageStore`](lean_paint::ImageStore).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedImage {
    /// Its id.
    pub id: ImageId,
    /// Natural size in CSS px.
    pub size: Size,
}

/// Maps images of the document to loaded pictures. `None` means "not
/// available (yet)"; layout then uses the size from attributes and CSS.
pub trait ImageResolver {
    /// The picture of an `<img>`, `<input type=image>`, `<svg>`, `<canvas>`,
    /// `<video>` (poster), `<object>` or `<embed>` element. The caller picks
    /// the source (`src`, `srcset`, `<picture>`).
    fn element_image(&self, doc: &Document, element: NodeId) -> Option<ResolvedImage>;

    /// The picture for a URL in a style (`background-image`, `mask-image`,
    /// `list-style-image`, `content`), already absolute.
    fn url_image(&self, url: &str) -> Option<ResolvedImage>;

    /// Which dimensions an image really has. SVG documents may have only a
    /// ratio, or nothing at all, and backgrounds then fit the box. The caller
    /// answers with [`ImageStore::intrinsic_size`](lean_paint::ImageStore);
    /// without an answer [`ResolvedImage::size`] is all there is to know.
    fn intrinsic_size(&self, _id: ImageId) -> Option<IntrinsicSize> {
        None
    }
}

/// An [`ImageResolver`] without any images.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoImages;

impl ImageResolver for NoImages {
    fn element_image(&self, _: &Document, _: NodeId) -> Option<ResolvedImage> {
        None
    }
    fn url_image(&self, _: &str) -> Option<ResolvedImage> {
        None
    }
}

/// What to record of a page: a part of it, as seen in a window that is
/// scrolled to some place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// The window in page coordinates: the scroll offset and the size.
    /// `position: sticky` boxes stay inside of it and `position: fixed` ones
    /// are placed in it.
    pub viewport: Rect,
    /// The part of the page to record. Its top left corner is the origin of
    /// the list.
    pub clip: Rect,
    /// Whether to record the boxes that are fixed to the viewport.
    pub fixed: bool,
}

/// A `position: sticky` box at some scroll position, in page coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StickyBox {
    /// Its border box.
    pub rect: Rect,
    /// All that is painted with it lies between this and `bottom`; infinite if
    /// that is not known.
    pub top: f32,
    /// See `top`.
    pub bottom: f32,
}

impl View {
    /// All that a window shows.
    pub fn of(viewport: Rect) -> View {
        View {
            viewport,
            clip: viewport,
            fixed: true,
        }
    }
}

/// Lets container queries and layout settle: `@container` rules and units like
/// `cqw` depend on sizes that only layout knows, and layout depends on the
/// styles. Call this after every layout and update; it returns whether
/// anything changed. Without an element that has a `container-type` it does
/// nothing.
///
/// `restyle` has to call [`StyleMap::resize_containers`], and `relayout`
/// [`LayoutResult::update`]. A container does not depend on what is in it, so
/// one round is enough unless containers are nested; there are at most two.
///
/// ```
/// use lean_layout::*;
/// use lean_style::*;
/// let doc = lean_dom::parse_html(
///     b"<style>div { container-type: inline-size; width: 300px } p { height: 9px }
///       @container (max-width: 400px) { p { height: 50px } }</style><div><p></p></div>", None);
/// let cx = StyleContext::new(800.0, 600.0);
/// let sheets = collect_sheets(&doc, &cx);
/// let fonts = lean_paint::FontContext::new();
/// let mut styles = compute_styles_with(&doc, &cx, &sheets);
/// let mut page = layout_document(&doc, &styles, &fonts, &NoImages, lean_layout::Size::new(800.0, 600.0));
/// settle_containers(&mut page, &mut styles, &fonts,
///     |styles, sizes| styles.resize_containers(&doc, &cx, &sheets, sizes),
///     |page, styles, changes| { page.update(&doc, styles, &fonts, &NoImages, changes); });
/// let p = doc.descendants(doc.root()).find(|n| doc.tag_name(*n) == Some("p")).unwrap();
/// assert_eq!(page.node_rect(p).unwrap().height, 50.0);
/// ```
pub fn settle_containers(
    layout: &mut LayoutResult,
    styles: &mut StyleMap,
    fonts: &FontContext,
    mut restyle: impl FnMut(&mut StyleMap, &[ContainerSize]) -> RestyleResult,
    mut relayout: impl FnMut(&mut LayoutResult, &StyleMap, &[Change]),
) -> bool {
    let mut any = false;
    for _ in 0..2 {
        if !styles.has_containers() {
            break;
        }
        let result = restyle(styles, &layout.container_sizes(fonts));
        if result.changed.is_empty() {
            break;
        }
        relayout(layout, styles, &Change::list(&[], &result));
        any = true;
    }
    any
}

/// Counts of what layout produced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayoutStats {
    /// Boxes, anonymous ones included.
    pub boxes: usize,
    /// Line boxes.
    pub lines: usize,
    /// Pieces of text on lines.
    pub text_runs: usize,
}

/// A laid out page. Independent of the document and style map it came from.
pub struct LayoutResult {
    pub(crate) tree: boxes::Tree,
    pub(crate) styles: Vec<Rc<ComputedStyle>>,
    pub(crate) images: HashMap<Rc<str>, (ResolvedImage, IntrinsicSize)>,
    pub(crate) texts: RefCell<text::TextCache>,
    pub(crate) viewport: Size,
    pub(crate) content: Size,
    pub(crate) canvas: finish::Canvas,
    /// Boxes of the root element and the body.
    pub(crate) root: (u32, u32),
    pub(crate) derived: build::Derived,
    pub(crate) shown: build::Shown,
    /// Scroll offsets of elements, by arena index.
    pub(crate) scrolled: HashMap<u32, Point>,
    /// Built by the first update.
    pub(crate) index: Option<Box<update::Index>>,
    pub(crate) rebuilt: Option<&'static str>,
    /// The boxes are those of the flat tree.
    pub(crate) flat: bool,
}

/// Builds the box tree and lays it out for a viewport.
///
/// Use the same `fonts` for painting. Never fails: a document without a root
/// element gives an empty page.
pub fn layout_document(
    doc: &Document,
    styles: &StyleMap,
    fonts: &FontContext,
    images: &dyn ImageResolver,
    viewport: Size,
) -> LayoutResult {
    lay_out(doc, styles, fonts, images, viewport, false).0
}

/// A size that can be computed with.
fn clean(viewport: Size) -> Size {
    let clean = |v: f32| match v.is_finite() {
        true => v.clamp(0.0, 1e6),
        false => 0.0,
    };
    Size::new(clean(viewport.width), clean(viewport.height))
}

/// [`layout_document`]; if there will be updates, what it found out about the
/// boxes is worth keeping.
pub(crate) fn lay_out(
    doc: &Document,
    styles: &StyleMap,
    fonts: &FontContext,
    images: &dyn ImageResolver,
    viewport: Size,
    keep: bool,
) -> (LayoutResult, engine::Memory) {
    let viewport = clean(viewport);
    let flat = styles.is_flat();
    let built = build::build(doc, styles, images);
    let mut tree = built.tree;
    let styles = built.styles;
    let mut texts = text::TextCache::new(styles.len());
    if doc.quirks_mode() == lean_dom::QuirksMode::Quirks {
        (tree.root, tree.body) = (built.root, built.body);
    }
    let (content, memory) = {
        let mut engine = engine::Engine::new(
            &mut tree,
            &styles,
            &mut texts,
            fonts,
            viewport,
            doc.quirks_mode(),
        );
        engine.memory.all = keep;
        engine.run();
        let memory = std::mem::take(&mut engine.memory);
        let content = finish::finish(&mut tree, &styles, viewport, false);
        (content, memory)
    };
    let canvas = finish::canvas(&mut tree, &styles, built.root, built.body);
    tree.shrink();
    texts.trim();
    let page = LayoutResult {
        images: built.images,
        tree,
        styles,
        texts: RefCell::new(texts),
        viewport,
        content,
        canvas,
        root: (built.root, built.body),
        derived: built.derived,
        shown: built.shown,
        scrolled: HashMap::new(),
        index: None,
        rebuilt: None,
        flat,
    };
    (page, memory)
}

impl LayoutResult {
    /// The viewport it was laid out for.
    pub fn viewport(&self) -> Size {
        self.viewport
    }

    /// The scrollable size of the page, at least the viewport's.
    pub fn content_size(&self) -> Size {
        self.content
    }

    /// Records the part of the page inside `visible`, given in page
    /// coordinates (the scroll offset and the viewport size). The list's
    /// origin is the top left corner of `visible`; `position: fixed` boxes
    /// move along with it and `position: sticky` ones stay inside of it.
    /// Elements are scrolled as set by [`scroll_to`](Self::scroll_to).
    ///
    /// For a picture of the whole page pass its [`content_size`](Self::content_size).
    /// If `visible` is larger than the viewport of the layout, fixed and sticky
    /// boxes are where they are in a window at its corner. To record a part of
    /// what a window shows, use [`display_view`](Self::display_view).
    /// The list starts by filling the canvas if the page has a background.
    pub fn display_list(&self, fonts: &FontContext, visible: Rect) -> DisplayList {
        paint::paint(self, fonts, visible)
    }

    /// Records a part of the page for a window that is scrolled to some place.
    /// Lists for neighbouring parts and one viewport fit together.
    pub fn display_view(&self, fonts: &FontContext, view: &View) -> DisplayList {
        paint::run(self, fonts, view, None).list
    }

    /// The boxes that stick to the viewport, where they are when that is
    /// `viewport`, in page coordinates. While these are the same, scrolling
    /// changes nothing about the page itself. The order only depends on the
    /// layout. Costs next to nothing if there are none.
    pub fn sticky_boxes(&self, fonts: &FontContext, viewport: Rect) -> Vec<StickyBox> {
        let sticky = |s: &Rc<ComputedStyle>| s.layout.position == lean_style::Position::Sticky;
        if self.tree.layers.is_empty() || !self.styles.iter().any(sticky) {
            return Vec::new();
        }
        let view = View {
            viewport,
            clip: Rect::new(0.0, 0.0, 0.0, 0.0),
            fixed: false,
        };
        paint::painter(self, fonts, &view, None).sticky_boxes()
    }

    /// The colour behind the page: the root or body background over white.
    pub fn canvas_color(&self) -> Color {
        self.canvas.color
    }

    /// The border box of an element in page coordinates; for an element split
    /// over several boxes or lines, the box around them. `None` if it has no
    /// box. Looks at every box.
    pub fn node_rect(&self, node: NodeId) -> Option<Rect> {
        let mut out: Option<Rect> = None;
        for (i, b) in self.tree.boxes.iter().enumerate() {
            let other = b.node as usize != node.index() || b.extra & boxes::DEAD != 0;
            if other || b.kind == boxes::Kind::Text {
                continue;
            }
            let (x, y) = self.tree.offset_to(i as u32, boxes::NONE);
            let r = Rect::new(x, y, b.w, b.h);
            out = Some(match out {
                None => r,
                Some(o) => {
                    let (l, t) = (o.x.min(r.x), o.y.min(r.y));
                    let (right, bottom) = (o.right().max(r.right()), o.bottom().max(r.bottom()));
                    Rect::new(l, t, right - l, bottom - t)
                }
            });
        }
        out
    }

    /// What [`node_rect`](Self::node_rect) gives, with the blocks inside of an
    /// inline element: they belong to it, as wide as what is around it. For
    /// scripts, which measure components that way.
    pub fn element_rect(&self, doc: &Document, styles: &StyleMap, fonts: &FontContext, node: NodeId) -> Option<Rect> {
        use lean_style::{Display, Float, Position};
        let own = self.node_rect(node);
        let is_inline = |n: NodeId| styles.get(n).is_some_and(|s| s.layout.display == Display::Inline);
        if !is_inline(node) {
            return own;
        }
        let mut blocks = std::collections::HashSet::new();
        let mut open = vec![node];
        while let Some(n) = open.pop() {
            for child in doc.flat_children(n) {
                let Some(l) = styles.get(child).map(|s| &s.layout) else { continue };
                match l.display {
                    Display::None => {}
                    Display::Inline | Display::Contents => open.push(child),
                    d if d.is_inline_level() => {}
                    _ if l.float != Float::None || matches!(l.position, Position::Absolute | Position::Fixed) => {}
                    _ => drop(blocks.insert(child.index() as u32)),
                }
            }
        }
        if blocks.is_empty() {
            return own;
        }
        let view = View::of(Rect::new(0.0, 0.0, 0.0, 0.0));
        let painter = paint::painter(self, fonts, &view, None);
        let mut out = own;
        for (i, b) in self.tree.boxes.iter().enumerate() {
            if !blocks.contains(&b.node) || b.extra & boxes::DEAD != 0 || b.parent == boxes::NONE {
                continue;
            }
            let (_, y) = self.tree.offset_to(i as u32, boxes::NONE);
            let (left, _) = self.tree.offset_to(b.parent, boxes::NONE);
            let e = painter.edges(b.parent);
            let width = (self.tree.b(b.parent).w - e.x()).max(0.0);
            let r = Rect::new(left + e.left(), y, width, b.h);
            out = Some(out.map_or(r, |o| {
                let (l, t) = (o.x.min(r.x), o.y.min(r.y));
                Rect::new(l, t, o.right().max(r.right()) - l, o.bottom().max(r.bottom()) - t)
            }));
        }
        out
    }

    /// The content boxes of the elements with a `container-type`.
    pub fn container_sizes(&self, fonts: &FontContext) -> Vec<ContainerSize> {
        use boxes::Kind;
        let is = |s: &Rc<ComputedStyle>| s.rare.container_type != ContainerType::Normal;
        let container: Vec<bool> = self.styles.iter().map(is).collect();
        if !container.contains(&true) {
            return Vec::new();
        }
        let view = View::of(Rect::new(0.0, 0.0, 0.0, 0.0));
        let painter = paint::painter(self, fonts, &view, None);
        let mut out: Vec<ContainerSize> = Vec::new();
        for (i, b) in self.tree.boxes.iter().enumerate() {
            let fits = matches!(b.kind, Kind::Block | Kind::Flex | Kind::Grid);
            if !fits || !container[b.style as usize] || b.extra & boxes::DEAD != 0 {
                continue;
            }
            if let Some(node) = NodeId::from_index(b.node as usize).filter(|_| b.node != 0) {
                let e = painter.edges(i as u32);
                out.push(ContainerSize {
                    node,
                    width: (b.w - e.x()).max(0.0),
                    height: (b.h - e.y()).max(0.0),
                });
            }
        }
        out.sort_unstable_by_key(|s| s.node.index());
        out.dedup_by_key(|s| s.node);
        out
    }

    /// Heap bytes held, without the styles shared with the [`StyleMap`].
    pub fn memory_usage(&self) -> usize {
        self.tree.memory()
            + self.styles.capacity() * size_of::<Rc<ComputedStyle>>()
            + self.shown.memory()
            + self.texts.borrow().memory()
            + self.index.as_ref().map_or(0, |i| i.memory())
    }

    /// Drops the cache of shaped text, for pages in the background.
    pub fn purge_caches(&self) {
        self.texts.borrow_mut().purge();
    }

    /// Lays out again what `changes` affect, for the same viewport. `doc` and
    /// `styles` are the current ones, and `changes` must list everything that
    /// happened to them since the last layout or update; the order does not
    /// matter.
    ///
    /// The result is the same as that of [`layout_document`], which this
    /// falls back to when a change reaches too far. Changes to one block of a
    /// long page only cost the layout of that block and moving the ones after
    /// it; changes that only need painting do not cause any layout.
    pub fn update(
        &mut self,
        doc: &Document,
        styles: &StyleMap,
        fonts: &FontContext,
        images: &dyn ImageResolver,
        changes: &[Change],
    ) -> Updated {
        update::update(self, doc, styles, fonts, images, changes, self.viewport)
    }

    /// [`update`](Self::update) for a viewport of another size: `changes` then
    /// also has what [`StyleMap::restyle`] found for that. Only boxes whose
    /// surroundings have another size than before, or percentages and the like
    /// that refer to it, are laid out again. The first call for a page lays
    /// all of it out.
    pub fn resize(
        &mut self,
        doc: &Document,
        styles: &StyleMap,
        fonts: &FontContext,
        images: &dyn ImageResolver,
        viewport: Size,
        changes: &[Change],
    ) -> Updated {
        update::update(self, doc, styles, fonts, images, changes, clean(viewport))
    }

    /// Drops what makes the next [`update`](Self::update) fast; the one after
    /// that is again. For pages that are not in use.
    pub fn release_caches(&mut self) {
        self.index = None;
    }

    /// Why the last [`update`](Self::update) that laid out the whole page did
    /// so, for logs. `None` if there was none.
    pub fn rebuilt_because(&self) -> Option<&'static str> {
        self.rebuilt
    }

    /// Counts of boxes, lines and text runs.
    pub fn stats(&self) -> LayoutStats {
        let live = |b: &&boxes::BoxRec| b.extra & boxes::DEAD == 0;
        LayoutStats {
            boxes: self.tree.boxes.iter().filter(live).count(),
            lines: self.tree.lines.len(),
            text_runs: self
                .tree
                .frags
                .iter()
                .filter(|f| f.kind == boxes::FragKind::Text)
                .count(),
        }
    }
}
