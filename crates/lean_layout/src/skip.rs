//! `content-visibility`: boxes whose content is not laid out.
//!
//! What is `hidden` never is. What is `auto` is only left out if the owner of
//! the page asked for that with [`layout_near`] or
//! [`LayoutResult::show_near`], and says where the user is looking.

use std::collections::{HashMap, HashSet};

use lean_dom::{Document, NodeId};
use lean_paint::FontContext;
use lean_style::{ComputedStyle, ContentVisibility, Display, Position, StyleMap};

use crate::boxes::{Kind, DEAD, NONE};
use crate::slices::Inputs;
use crate::update::{self, Change, Updated};
use crate::{build, ImageResolver, LayoutResult, Rect, Size, View};

/// Which elements with `content-visibility: auto` have no content now.
#[derive(Clone, Default)]
pub struct Skips {
    /// All of them, but for `shown`.
    pub on: bool,
    /// By arena index.
    shown: HashSet<u32>,
    /// How large the content was when it was laid out last.
    sizes: HashMap<u32, (f32, f32)>,
}

impl Skips {
    /// Whether the content of a box that can be without is left out.
    #[inline]
    pub fn skips(&self, st: &ComputedStyle, node: u32) -> bool {
        match st.rare.content_visibility {
            ContentVisibility::Visible => false,
            ContentVisibility::Hidden => true,
            ContentVisibility::Auto => self.on && !self.shown.contains(&node),
        }
    }

    /// The size of the content of a box that is as large as if it had none.
    pub fn size(&self, st: &ComputedStyle, node: u32) -> (f32, f32) {
        let r = &*st.rare;
        let (w, h) = (r.contain_intrinsic_width, r.contain_intrinsic_height);
        let mut out = (w.px().unwrap_or(0.0), h.px().unwrap_or(0.0));
        if !(w.is_auto() || h.is_auto()) || !self.skips(st, node) {
            return out;
        }
        if let Some(last) = self.sizes.get(&node) {
            if w.is_auto() {
                out.0 = last.0;
            }
            if h.is_auto() {
                out.1 = last.1;
            }
        }
        out
    }

    pub fn memory(&self) -> usize {
        self.shown.capacity() * 8 + self.sizes.capacity() * 16
    }
}

/// Whether a box of this kind can be laid out without its content.
pub fn can_skip(kind: Kind) -> bool {
    matches!(kind, Kind::Block | Kind::Flex | Kind::Grid)
}

/// So often it is looked again what is near once other things have moved.
const ROUNDS: usize = 6;

/// [`layout_document`](crate::layout_document) without the content of elements
/// with `content-visibility: auto` that are not near the rectangle; see
/// [`LayoutResult::show_near`], which must be called whenever that moves.
#[allow(clippy::too_many_arguments)]
pub fn layout_near(
    doc: &Document,
    styles: &StyleMap,
    fonts: &FontContext,
    images: &dyn ImageResolver,
    viewport: Size,
    near: Rect,
    relevant: &[NodeId],
) -> LayoutResult {
    let auto = |s: &std::rc::Rc<ComputedStyle>| is_auto(s);
    // With `zoom` or anchors, all of the page is laid out with every change
    // anyway.
    if styles.has_zoom() || styles.has_anchors() {
        return crate::layout_document(doc, styles, fonts, images, viewport);
    }
    let any = styles.styles().iter().any(auto);
    let skips = Skips {
        on: any,
        ..Default::default()
    };
    let before = Default::default();
    let mut page = crate::lay_out(doc, styles, fonts, images, viewport, any, skips, before).0;
    page.show_near(doc, styles, fonts, images, near, relevant);
    page
}

fn is_auto(st: &ComputedStyle) -> bool {
    st.rare.content_visibility == ContentVisibility::Auto
}

impl LayoutResult {
    /// Lays out the content of elements with `content-visibility: auto` that
    /// are in or next to `near`, in page coordinates, and drops that of the
    /// others. Without such elements it costs next to nothing.
    ///
    /// `near` is what the window shows and a good margin around it, about half
    /// of its height: what comes closer than that is ready before it is seen.
    /// What is shown already stays until it is further away than half the
    /// height of `near`. Elements with one of the `relevant` nodes inside are
    /// shown wherever they are: the focused one, the ends of the selection, or
    /// one whose position a script asks for.
    ///
    /// Until the first call (or [`layout_near`]) everything is shown. After it
    /// this must be called again after scrolling, updates and changes of the
    /// size, before painting; what is new and `auto` is empty until then.
    /// While [`resize_until`](Self::resize_until) has not finished, it does
    /// nothing.
    ///
    /// Content above the window can have another size than it was thought to
    /// have, `contain-intrinsic-size`. To keep what is seen in its place,
    /// compare the [`node_rect`](Self::node_rect) of an element there before
    /// and after this, and scroll by the difference.
    pub fn show_near(
        &mut self,
        doc: &Document,
        styles: &StyleMap,
        fonts: &FontContext,
        images: &dyn ImageResolver,
        near: Rect,
        relevant: &[NodeId],
    ) -> Updated {
        let mut out = Updated::Nothing;
        let whole = self.zoomed || self.tree.anchored;
        if self.pending.is_some() || whole || !styles.styles().iter().any(|s| is_auto(s)) {
            return out;
        }
        let all = Inputs {
            doc,
            map: styles,
            fonts,
            images,
        };
        let mut keep = HashSet::new();
        for &n in relevant.iter().chain(styles.top_layer()) {
            let nodes = self.nodes(doc);
            keep.extend(nodes.ancestors(n).map(|n| n.index() as u32));
        }
        self.tree.skips.sizes.retain(|n, _| {
            let n = NodeId::from_index(*n as usize);
            n.is_some_and(|n| doc.is_alive(n))
        });
        for _ in 0..ROUNDS {
            let changed = self.look(fonts, near, &keep);
            if changed.is_empty() {
                break;
            }
            let changes: Vec<Change> = changed.into_iter().map(Change::Children).collect();
            out = out.max(update::update(self, &all, &changes, self.viewport));
        }
        out
    }

    pub(crate) fn nodes<'a>(&self, doc: &'a Document) -> crate::nodes::Nodes<'a> {
        crate::nodes::Nodes {
            doc,
            flat: self.flat,
        }
    }

    /// Decides again what is shown and returns the elements with another
    /// answer.
    fn look(&mut self, fonts: &FontContext, near: Rect, keep: &HashSet<u32>) -> Vec<NodeId> {
        let auto: Vec<bool> = self.styles.iter().map(|s| is_auto(s)).collect();
        let (mut shown, mut changed) = (HashSet::new(), Vec::new());
        let first = !self.tree.skips.on;
        let mut sizes = Vec::new();
        for (i, b) in self.tree.boxes.iter().enumerate() {
            let fits = auto[b.style as usize] && can_skip(b.kind) && b.node != 0;
            if !fits || b.extra & DEAD != 0 {
                continue;
            }
            let was = first || self.tree.skips.shown.contains(&b.node);
            // Once it is there it stays a bit longer.
            let more = if was { near.height / 2.0 } else { 0.0 };
            let is = keep.contains(&b.node) || self.is_near(i as u32, near, more);
            if is {
                shown.insert(b.node);
            }
            if is != was {
                changed.extend(NodeId::from_index(b.node as usize));
                if was {
                    sizes.push((i as u32, b.node));
                }
            }
        }
        let view = View::of(Rect::new(0.0, 0.0, 0.0, 0.0));
        let painter = crate::paint::painter(self, fonts, &view, None);
        let sizes = sizes.into_iter().map(|(id, node)| {
            let (b, e) = (self.tree.b(id), painter.edges(id));
            (node, ((b.w - e.x()).max(0.0), (b.h - e.y()).max(0.0)))
        });
        let sizes: Vec<_> = sizes.collect();
        drop(painter);
        self.tree.skips.sizes.extend(sizes);
        self.tree.skips.shown = shown;
        self.tree.skips.on = true;
        changed
    }

    /// Whether a box is at most `more` away from a part of the page. If that
    /// cannot be told from its position, it is.
    fn is_near(&self, id: u32, near: Rect, more: f32) -> bool {
        let t = &self.tree;
        let own = t.b(id);
        let (mut x, mut y, mut at) = (0.0, 0.0, id);
        while at != NONE {
            let b = t.b(at);
            let st = &self.styles[b.style as usize];
            let moves = matches!(st.layout.position, Position::Fixed | Position::Sticky);
            if moves || st.is_transformed() {
                return true;
            }
            if let Some(by) = self.scrolled.get(&b.node).filter(|_| at != id) {
                x -= by.x;
                y -= by.y;
            }
            x += b.x;
            y += b.y;
            at = t.frame_of(at);
        }
        x <= near.right() + more
            && x + own.w >= near.x - more
            && y <= near.bottom() + more
            && y + own.h >= near.y - more
    }

    /// If the node is in the content of an element that is left out because of
    /// `content-visibility`: that element, and whether it is `hidden` or
    /// `auto`. For `checkVisibility()`: nothing in a `hidden` one is visible,
    /// and what is in an `auto` one is not if `contentVisibilityAuto` is set.
    pub fn skipped_by(
        &self,
        doc: &Document,
        styles: &StyleMap,
        node: NodeId,
    ) -> Option<(NodeId, ContentVisibility)> {
        let mut out = None;
        for n in self.nodes(doc).ancestors(node) {
            let Some(st) = styles.get(n) else { continue };
            if !self.skips(st, n) {
                continue;
            }
            let how = st.rare.content_visibility;
            out = Some((n, how));
            if how == ContentVisibility::Hidden {
                break;
            }
        }
        out
    }

    /// Whether an element has a box that is laid out without its content.
    pub(crate) fn skips(&self, st: &ComputedStyle, node: NodeId) -> bool {
        let own = !matches!(st.layout.display, Display::None | Display::Contents);
        own && self.tree.skips.skips(st, node.index() as u32) && can_skip(build::box_kind(st))
    }
}
