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
mod anchor;
#[cfg(test)]
mod anchor_tests;
mod apart;
mod transition;
pub use transition::{Snapshot, TransitionImage};
#[cfg(test)]
mod apart_tests;
mod background;
mod baseline;
mod border_image;
mod box_map;
mod boxes;
mod breaks;
mod build;
mod chosen;
mod clamp;
mod columns;
mod controls;
mod counters;
mod engine;
mod field;
mod finish;
mod flex;
#[cfg(test)]
mod flex_tests;
mod flow;
mod follow;
mod fragments;
#[cfg(test)]
mod grid_tests;
mod hit;
#[cfg(test)]
mod hit_tests;
#[cfg(test)]
mod hostile;
mod inline;
mod leads;
mod legacy_box;
mod letter;
#[cfg(test)]
mod letter_tests;
mod letters;
mod looks;
mod marked;
#[cfg(test)]
mod looks_tests;
mod nodes;
mod overflow;
#[cfg(test)]
mod overflow_tests;
mod paint;
mod paint_box;
mod projection;
pub use paint_box::{slider_thumb_height, slider_thumb_width};
mod pieces;
#[cfg(test)]
mod pieces_tests;
mod places;
#[cfg(test)]
mod random;
mod scroll;
mod sheets;
pub use sheets::{Pagination, PrintPage};
#[cfg(test)]
mod scroll_tests;
mod shape;
mod sized;
#[cfg(test)]
mod sized_tests;
mod skip;
mod slices;
mod strays;
mod subgrid;
mod table;
#[cfg(test)]
mod tests;
mod text;
pub use text::request as font_request;
#[cfg(test)]
mod top_tests;
mod trims;
mod turn;
mod under;
mod update;
mod words;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use lean_dom::{Document, NodeId};
use lean_paint::{Color, DisplayList, FontContext, ImageId, IntrinsicSize};
use lean_style::{
    AnimatedPart, ComputedStyle, ContainerSize, ContainerType, RestyleResult, StyleMap,
};

pub use apart::{Apart, Moving, Split, Stays};
pub use hit::{FieldLine, HitResult, ScrollBox, TextPosition};
pub use lean_paint::{Point, Rect};
pub use letters::{mask, shown_case, shown_lengths};
pub use marked::Mark;
pub use places::{BoxIndex, ElementBox};
pub use skip::layout_near;
pub use slices::Progress;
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

    /// Whether the picture of an `<img>` will not come. Its `alt` text then
    /// takes its place, whatever size it was to have. While that is not known
    /// the place stays free, or pages would jump as they load.
    fn has_failed(&self, _doc: &Document, _element: NodeId) -> bool {
        false
    }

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
    /// The element and what of it sticks; `None` for a part of a line.
    pub part: Option<(NodeId, AnimatedPart)>,
    /// Its border box.
    pub rect: Rect,
    /// All that is painted with it lies between this and `bottom`; infinite if
    /// that is not known.
    pub top: f32,
    /// See `top`.
    pub bottom: f32,
    /// How it moves, across and down, in page coordinates. `None` if the
    /// scroll position alone does not say where it is: inside of another
    /// sticky box, or with insets in percent of a viewport that has not the
    /// size of the layout.
    pub axes: Option<[StickAxis; 2]>,
}

/// How a `position: sticky` box moves along one axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StickAxis {
    /// Where its border box begins if it does not stick.
    pub at: f32,
    /// The size of its border box.
    pub size: f32,
    /// The distance it keeps from the start of the viewport; `None` is `auto`.
    pub start: Option<f32>,
    /// The same for the end.
    pub end: Option<f32>,
    /// Its containing block without borders, padding, scrollbars and the
    /// margins of the box, which it does not leave.
    pub hold: (f32, f32),
}

impl StickAxis {
    /// How far the box is from `at` while the viewport goes from `port.0` to
    /// `port.1`.
    pub fn offset(&self, port: (f32, f32)) -> f32 {
        let (at, size, hold) = (self.at, self.size, self.hold);
        let mut to = at;
        if let Some(v) = self.end {
            to = to.min(port.1 - v - size);
        }
        if let Some(v) = self.start {
            to = to.max(port.0 + v);
        }
        // The margins at both ends count only as far as there is room.
        to.max(hold.0.min(at)).min((hold.1 - size).max(at)) - at
    }

    /// The smallest and the largest [`offset`](Self::offset) there can be.
    pub fn range(&self) -> (f32, f32) {
        let up = self.end.map_or(0.0, |_| self.hold.0 - self.at);
        let down = self
            .start
            .map_or(0.0, |_| self.hold.1 - self.size - self.at);
        (up.min(0.0), down.max(0.0))
    }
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

/// Local SVG effects in border-box coordinates.
#[derive(Clone, Default)]
pub struct SvgEffects {
    /// Geometry shared by painting and hit testing.
    pub clip: Option<Rc<lean_paint::ClipPath>>,
    /// Alpha image of a single SVG mask.
    pub mask: Option<ImageId>,
}

/// A laid out page. Independent of the document and style map it came from.
pub struct LayoutResult {
    pub(crate) tree: boxes::Tree,
    pub(crate) styles: Vec<Rc<ComputedStyle>>,
    fragments: HashMap<u32, SvgEffects>,
    pub(crate) images: HashMap<Rc<str>, (ResolvedImage, IntrinsicSize)>,
    pub(crate) texts: RefCell<text::TextCache>,
    font_faces: Rc<Vec<lean_style::FontFace>>,
    pub(crate) viewport: Size,
    pub(crate) content: Size,
    pub(crate) canvas: finish::Canvas,
    /// Boxes of the root element and the body.
    pub(crate) root: (u32, u32),
    pub(crate) derived: build::Derived,
    pub(crate) shown: build::Shown,
    /// Scroll offsets of elements, by arena index.
    pub(crate) scrolled: HashMap<u32, Point>,
    /// That of the page, as far as anybody told.
    pub(crate) page_scroll: Point,
    /// Something has to go to another place, see `follow.rs`.
    pub(crate) stale: bool,
    /// Built by the first update.
    pub(crate) index: Option<Box<update::Index>>,
    pub(crate) rebuilt: Option<&'static str>,
    /// The boxes are those of the flat tree.
    pub(crate) flat: bool,
    /// Only during a session paint call.
    pub(crate) transition: Option<Rc<[TransitionImage]>>,
    /// What is known about elements that move.
    pub(crate) moves: apart::Moves,
    /// The styles are not those of the map: something has a `zoom`.
    pub(crate) zoomed: bool,
    /// The next version of the page, if it is not finished.
    pub(crate) pending: Option<Box<slices::Pending>>,
    /// Selected text with a look of its own.
    pub(crate) chosen: Option<Box<chosen::Chosen>>,
    /// Text that script has marked.
    pub(crate) marked: Option<Box<marked::Marked>>,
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
    let skips = Default::default();
    let before = Default::default();
    lay_out(doc, styles, fonts, images, viewport, false, skips, before).0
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
/// boxes is worth keeping. `before` is how the page was before that, for one
/// that has anchors.
#[allow(clippy::too_many_arguments)]
pub(crate) fn lay_out(
    doc: &Document,
    styles: &StyleMap,
    fonts: &FontContext,
    images: &dyn ImageResolver,
    viewport: Size,
    keep: bool,
    skips: skip::Skips,
    before: follow::Before,
) -> (LayoutResult, engine::Memory) {
    let zoomed = styles.zoomed(doc);
    let styles = zoomed.as_ref().unwrap_or(styles);
    let mut page = build_boxes(doc, styles, images, clean(viewport), skips);
    page.zoomed = zoomed.is_some();
    let anchored = page.tree.anchored;
    let mut memory = {
        let mut engine = engine::Engine::new(
            &mut page.tree,
            &page.styles,
            page.texts.get_mut(),
            fonts,
            page.viewport,
            doc.quirks_mode(),
        );
        engine.memory.all = keep;
        match anchored {
            false => engine.run(),
            true => {
                engine.collapse_borders(0);
                engine.run_flow();
            }
        }
        std::mem::take(&mut engine.memory)
    };
    if anchored {
        memory = anchor::settle(&mut page, doc, fonts, memory, &before);
    }
    (page.scrolled, page.page_scroll) = (before.scrolled, before.page);
    page.content = finish::finish(&mut page.tree, &page.styles, page.viewport, false);
    page.complete(false);
    page.tree.shrink();
    // Now it is known how far everything can be scrolled.
    page.follow(false);
    (page, memory)
}

/// A page whose boxes have no places yet.
pub(crate) fn build_boxes(
    doc: &Document,
    styles: &StyleMap,
    images: &dyn ImageResolver,
    viewport: Size,
    skips: skip::Skips,
) -> LayoutResult {
    let built = build::build(doc, styles, images, skips);
    from_boxes(doc, styles, viewport, built)
}

/// Lay out the contents of an embedded block on a transparent surface.
/// Coordinates are local to the block. The result is for painting and
/// geometry queries only, and must be rebuilt when the subtree changes.
pub fn layout_block(
    doc: &Document,
    styles: &StyleMap,
    fonts: &FontContext,
    images: &dyn ImageResolver,
    node: NodeId,
    viewport: Size,
) -> LayoutResult {
    let viewport = clean(viewport);
    let built = build::build_tree(
        doc,
        styles,
        images,
        Default::default(),
        Some((node, viewport.height)),
    );
    let mut page = from_boxes(doc, styles, viewport, built);
    engine::Engine::new(
        &mut page.tree,
        &page.styles,
        page.texts.get_mut(),
        fonts,
        viewport,
        doc.quirks_mode(),
    )
    .run();
    page.content = finish::finish(&mut page.tree, &page.styles, viewport, false);
    page.canvas.color = Color::TRANSPARENT;
    page.follow(false);
    page
}

fn from_boxes(
    doc: &Document,
    styles: &StyleMap,
    viewport: Size,
    built: build::Built,
) -> LayoutResult {
    let mut tree = built.tree;
    if doc.quirks_mode() == lean_dom::QuirksMode::Quirks {
        (tree.root, tree.body) = (built.root, built.body);
    }
    LayoutResult {
        images: built.images,
        fragments: HashMap::new(),
        tree,
        font_faces: styles.font_face_snapshot(),
        texts: RefCell::new(text::TextCache::for_page(
            built.styles.len(),
            styles.font_faces(),
        )),
        styles: built.styles,
        viewport,
        content: viewport,
        canvas: finish::Canvas {
            dark: false,
            color: Color::WHITE,
            source: boxes::NONE,
        },
        root: (built.root, built.body),
        derived: built.derived,
        shown: built.shown,
        scrolled: HashMap::new(),
        page_scroll: Point::new(0.0, 0.0),
        stale: false,
        index: None,
        rebuilt: None,
        flat: styles.is_flat(),
        transition: None,
        moves: Default::default(),
        pending: None,
        zoomed: false,
        chosen: None,
        marked: None,
    }
}

impl LayoutResult {
    /// Resolve local SVG references after container queries and sizing.
    /// The same fragment can have different geometry for different boxes.
    pub fn resolve_svg_effects(
        &mut self,
        mut resolve: impl FnMut(NodeId, &ComputedStyle, Size) -> SvgEffects,
    ) {
        let local = |st: &ComputedStyle| {
            matches!(st.rare.clip_path.as_deref(), Some(lean_style::ClipPath::Fragment(_)))
                || matches!(&st.rare.mask_image[..], [lean_style::BackgroundImage::Url(u, _)] if u.starts_with('#'))
        };
        self.fragments.clear();
        if !self.styles.iter().any(|st| local(st)) {
            return;
        }
        for (i, b) in self.tree.boxes.iter().enumerate() {
            if b.node == 0 || b.extra & boxes::DEAD != 0 || !(b.w > 0.0 && b.h > 0.0) {
                continue;
            }
            let st = &self.styles[b.style as usize];
            if !local(st) {
                continue;
            }
            let Some(node) = NodeId::from_index(b.node as usize) else { continue };
            let size = match turn::Turn::around(st) {
                turn::Turn::None => Size::new(b.w, b.h),
                _ => Size::new(b.h, b.w),
            };
            let effect = resolve(node, st, size);
            if effect.clip.is_some() || effect.mask.is_some() {
                self.fragments.insert(i as u32, effect);
            }
        }
    }

    /// The last steps of every layout.
    pub(crate) fn complete(&mut self, resized: bool) {
        self.canvas = finish::canvas(&mut self.tree, &self.styles, self.root.0, self.root.1);
        self.texts.get_mut().trim(resized);
    }

    /// The viewport it was laid out for.
    pub fn viewport(&self) -> Size {
        self.viewport
    }

    /// The scrollable size of the page, at least the viewport's.
    pub fn content_size(&self) -> Size {
        self.content
    }

    /// Where a window begins to show the page: at the top left corner, unless
    /// the lines of the page follow each other to the left (`vertical-rl`) or
    /// up. The scroll offset that scripts see is the difference to this.
    pub fn initial_scroll(&self) -> Point {
        let first = self.tree.b(0).first;
        let none = Point::new(0.0, 0.0);
        if first == boxes::NONE || self.tree.b(0).kind != boxes::Kind::Flex {
            return none;
        }
        let style = self.tree.b(first).style as usize;
        let (c, v) = (self.content, self.viewport);
        match turn::Turn::inside(&self.styles[style]) {
            turn::Turn::RightLeft => Point::new((c.width - v.width).max(0.0), 0.0),
            turn::Turn::Up => Point::new(0.0, (c.height - v.height).max(0.0)),
            _ => none,
        }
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
        paint::paint(self, fonts, visible, None)
    }

    /// Records a frame over the embedding element's used colour scheme.
    pub fn frame_display_list(
        &self,
        fonts: &FontContext,
        visible: Rect,
        embedder_dark: bool,
    ) -> DisplayList {
        paint::paint(self, fonts, visible, Some(embedder_dark))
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
        // Fixed boxes with something over them are painted with the page, too.
        let under = self.under_place(viewport);
        if self.tree.layers.is_empty() || !self.styles.iter().any(sticky) {
            return under.into_iter().collect();
        }
        let view = View {
            viewport,
            clip: Rect::new(0.0, 0.0, 0.0, 0.0),
            fixed: false,
        };
        let all = paint::painter(self, fonts, &view, None).sticky_boxes();
        all.into_iter().map(|b| b.1).chain(under).collect()
    }

    /// The colour behind the page: the root or body background over white.
    pub fn canvas_color(&self) -> Color {
        self.canvas.color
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
                let (w, h) = ((b.w - e.x()).max(0.0), (b.h - e.y()).max(0.0));
                let turn = turn::Turn::around(&self.styles[b.style as usize]);
                let (width, height) = match turn {
                    turn::Turn::None => (w, h),
                    _ => (h, w),
                };
                out.push(ContainerSize {
                    node,
                    width,
                    height,
                });
            }
        }
        out.sort_unstable_by_key(|s| s.node.index());
        out.dedup_by_key(|s| s.node);
        out
    }

    /// Heap bytes held, without the styles shared with the [`StyleMap`].
    pub fn memory_usage(&self) -> usize {
        let mut seen = std::collections::HashSet::new();
        let geometry = self.fragments.values().filter_map(|f| f.clip.as_ref())
            .filter(|path| seen.insert(Rc::as_ptr(path)))
            .map(|path| {
                path.parts.capacity() * size_of::<lean_paint::ClipPart>()
                    + path.parts.iter().map(|p| {
                        p.path.verbs.capacity() + p.path.points.capacity() * size_of::<[f32; 2]>()
                    }).sum::<usize>()
            }).sum::<usize>();
        self.tree.memory()
            + self.fragments.capacity() * size_of::<(u32, SvgEffects)>()
            + geometry
            + self.styles.capacity() * size_of::<Rc<ComputedStyle>>()
            + self.shown.memory()
            + self.moves.memory()
            + self.texts.borrow().memory()
            + self.index.as_ref().map_or(0, |i| i.memory())
            + self.pending.as_ref().map_or(0, |p| p.memory())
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
        // One that is pending has the newest size.
        let viewport = self.pending_viewport().unwrap_or(self.viewport);
        self.resize(doc, styles, fonts, images, viewport, changes)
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
        let all = slices::Inputs {
            doc,
            map: styles,
            fonts,
            images,
        };
        let viewport = clean(viewport);
        if let Some(u) = self.full_update(&all, changes, viewport) {
            return u;
        }
        while self.pending.is_some() {
            let never = &mut || false;
            if let Progress::Done(u) = slices::advance(self, &all, changes, viewport, 0, never) {
                return u;
            }
        }
        update::update(self, &all, changes, viewport)
    }

    /// [`resize`](Self::resize) in slices, for pages that take longer than a
    /// frame: when `should_yield` says so, this stops and returns
    /// [`Progress::Pending`]. Until the layout is finished, this is the page
    /// as it was before, for its old [`viewport`](Self::viewport), and can be
    /// painted, scrolled and asked like that.
    ///
    /// To go on, call it again with whatever happened since: with no changes
    /// and the same viewport, or with new `changes`, or for a newer viewport.
    /// What was found out for an older one is used where it still fits, and
    /// the page never shows a size that is out of date. `changes` must not be
    /// given twice. After [`Progress::Done`] everything is as `resize` would
    /// have left it.
    ///
    /// `should_yield` is asked about every ten microseconds; comparing the
    /// time with a deadline is all it should do. Each call gets a little
    /// further even if the answer is always yes. Small pages and changes are
    /// done at once and not interrupted. [`update`](Self::update) and
    /// [`resize`](Self::resize) also finish what is pending.
    ///
    /// ```
    /// use lean_layout::*;
    /// use std::time::{Duration, Instant};
    /// # let doc = lean_dom::parse_html(b"<p>Hello</p>", None);
    /// # let styles = lean_style::compute_styles(&doc, &lean_style::StyleContext::new(800.0, 600.0));
    /// # let fonts = lean_paint::FontContext::new();
    /// # let mut page = layout_document(&doc, &styles, &fonts, &NoImages, Size::new(800.0, 600.0));
    /// let size = Size::new(700.0, 600.0);
    /// loop {
    ///     let deadline = Instant::now() + Duration::from_millis(6);
    ///     let mut late = || Instant::now() >= deadline;
    ///     match page.resize_until(&doc, &styles, &fonts, &NoImages, size, &[], &mut late) {
    ///         Progress::Done(_) => break,
    ///         Progress::Pending => { /* paint the old page, handle input, take a newer size */ }
    ///     }
    /// }
    /// assert_eq!(page.viewport(), size);
    /// ```
    #[allow(clippy::too_many_arguments)]
    pub fn resize_until(
        &mut self,
        doc: &Document,
        styles: &StyleMap,
        fonts: &FontContext,
        images: &dyn ImageResolver,
        viewport: Size,
        changes: &[Change],
        should_yield: &mut dyn FnMut() -> bool,
    ) -> Progress {
        let all = slices::Inputs {
            doc,
            map: styles,
            fonts,
            images,
        };
        slices::advance(
            self,
            &all,
            changes,
            clean(viewport),
            slices::LONG,
            should_yield,
        )
    }

    /// Full updates for zoom, anchors or new font rules, before either resize path.
    pub(crate) fn full_update(
        &mut self,
        all: &slices::Inputs,
        changes: &[Change],
        size: Size,
    ) -> Option<Updated> {
        let zoomed = self.zoomed || all.map.has_zoom();
        let faces = all.map.font_faces();
        let new_faces =
            !std::ptr::eq(self.font_faces.as_slice(), faces) && self.font_faces.as_slice() != faces;
        if !new_faces && !zoomed && !self.tree.anchored && !all.map.has_anchors() {
            return None;
        }
        let done = self.pending.take().is_none() && changes.is_empty();
        if !new_faces && done && size == self.viewport && !self.stale {
            return Some(Updated::Nothing);
        }
        let before = follow::Before {
            scrolled: std::mem::take(&mut self.scrolled),
            page: self.page_scroll,
            picks: std::mem::take(&mut self.tree.ties.picks),
        };
        let skips = Default::default();
        let page = lay_out(
            all.doc, all.map, all.fonts, all.images, size, false, skips, before,
        );
        *self = page.0;
        self.rebuilt = Some(if new_faces {
            "font faces"
        } else if zoomed {
            "zoom"
        } else {
            "anchors"
        });
        Some(Updated::Rebuilt)
    }

    /// The viewport of the layout that [`resize_until`](Self::resize_until)
    /// has not finished, if there is one.
    pub fn pending_viewport(&self) -> Option<Size> {
        self.pending.as_ref().map(|p| p.viewport())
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
