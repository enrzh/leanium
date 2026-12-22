//! Finding the element under a point.
//!
//! `lean_layout` will answer this itself ([`HitTest`] is what the session
//! needs from it). Until then [`BoxHits`] goes down the document with
//! `LayoutResult::node_rect`, which looks at every box of the page; so the
//! rectangles asked for are kept until the next layout.

use std::cell::RefCell;
use std::collections::HashMap;

use lean_dom::{atoms as a, Document, NodeId};
use lean_layout::LayoutResult;
use lean_paint::{Color, FontContext, Rect};
use lean_style::{ComputedStyle, Display, Overflow, Position, StyleMap, Visibility, ZIndex};

/// A page as it is on screen.
pub(crate) struct Scene<'a> {
    pub doc: &'a Document,
    pub styles: &'a StyleMap,
    pub layout: &'a LayoutResult,
    pub fonts: &'a FontContext,
}

/// Finds elements by position. SEAM: `lean_layout::hit_test`.
pub(crate) trait HitTest {
    /// The innermost element at a point of the viewport.
    fn hit(&self, page: &Scene, point: (f32, f32), scroll: (f32, f32)) -> Option<NodeId>;
    /// The box of an element: in page coordinates, or in those of the
    /// viewport inside `position: fixed`.
    fn rect(&self, page: &Scene, node: NodeId) -> Option<Rect>;
    /// The layout has changed.
    fn reset(&mut self);
}

/// An element that is painted over the normal flow.
struct Layer {
    node: NodeId,
    fixed: bool,
    /// Stack levels from the outermost stacking context to the element, each
    /// with the position in the document.
    order: Vec<(i32, usize)>,
}

/// See the module documentation.
#[derive(Default)]
pub(crate) struct BoxHits {
    rects: RefCell<HashMap<NodeId, Option<Rect>>>,
    layers: RefCell<Option<Vec<Layer>>>,
}

/// Whether a box is transparent to the pointer. SEAM: `pointer-events` is not
/// known yet. Pages use it for invisible layers over their content, so those
/// are skipped; invisible controls under a drawn one are meant to be hit.
fn unseen(doc: &Document, node: NodeId, st: &ComputedStyle) -> bool {
    st.rare.opacity <= 0.0 && !matches!(doc.tag(node), Some(a::INPUT | a::SELECT | a::TEXTAREA))
}

fn inside(r: &Rect, (x, y): (f32, f32)) -> bool {
    x >= r.x && x < r.right() && y >= r.y && y < r.bottom()
}

/// The stack level of a box that is taken out of the normal flow.
fn level(st: &ComputedStyle) -> Option<i32> {
    let z = match st.layout.z_index {
        ZIndex::Auto => 0,
        ZIndex::Index(z) => z,
    };
    match st.layout.position {
        Position::Static => None,
        Position::Relative => (z > 0).then_some(z),
        _ => Some(z),
    }
}

impl BoxHits {
    fn find_layers(page: &Scene) -> Vec<Layer> {
        let mut out: Vec<Layer> = Vec::new();
        if !page.styles.styles().iter().any(|s| level(s).is_some()) {
            return out;
        }
        let mut known: HashMap<NodeId, usize> = HashMap::new();
        for (i, node) in page.doc.descendants(page.doc.root()).enumerate() {
            let Some(st) = page.styles.get(node) else { continue };
            let Some(z) = level(st).filter(|_| st.layout.display != Display::None) else { continue };
            let outer = page.doc.ancestors(node).find_map(|n| known.get(&n));
            let outer = outer.and_then(|i| out.get(*i));
            let mut order = outer.map(|o| o.order.clone()).unwrap_or_default();
            order.push((z, i));
            let fixed = st.layout.position == Position::Fixed || outer.is_some_and(|o| o.fixed);
            known.insert(node, out.len());
            out.push(Layer { node, fixed, order });
        }
        // Fixed boxes are composed over the page, whatever their level.
        out.sort_by(|x, y| y.fixed.cmp(&x.fixed).then_with(|| y.order.cmp(&x.order)));
        out
    }

    /// Whether an ancestor cuts off the point.
    fn clipped(&self, page: &Scene, node: NodeId, point: (f32, f32)) -> bool {
        page.doc.ancestors(node).any(|n| {
            let Some(st) = page.styles.get(n) else { return false };
            let clips = st.layout.overflow_x != Overflow::Visible || st.layout.overflow_y != Overflow::Visible;
            // The overflow of the root and the body belongs to the viewport.
            clips
                && !matches!(page.doc.tag(n), Some(a::HTML | a::BODY))
                && self.rect(page, n).is_some_and(|r| !inside(&r, point))
        })
    }

    /// The innermost element below `node` at the point.
    fn descend(&self, page: &Scene, node: NodeId, point: (f32, f32)) -> Option<NodeId> {
        let doc = page.doc;
        let mut child = doc.last_child(node);
        while let Some(c) = child {
            child = doc.prev_sibling(c);
            let Some(st) = page.styles.get(c) else { continue };
            if st.layout.display == Display::None || unseen(doc, c, st) || level(st).is_some() {
                continue;
            }
            let Some(r) = self.rect(page, c) else {
                // No box of its own, but its children may have one.
                if let Some(found) = self.descend(page, c, point) {
                    return Some(found);
                }
                continue;
            };
            let empty = r.width <= 0.0 || r.height <= 0.0;
            if !inside(&r, point) && !(empty && st.layout.overflow_y == Overflow::Visible) {
                continue;
            }
            if let Some(found) = self.descend(page, c, point) {
                return Some(found);
            }
            let wrapped = st.layout.display == Display::Inline
                && !matches!(doc.tag(c), Some(a::IMG | a::SVG | a::VIDEO | a::CANVAS))
                && r.height > 2.0 * st.text.font_size;
            let hidden = st.text.visibility != Visibility::Visible;
            if empty || hidden || (wrapped && !paints_text(page, point, st)) {
                continue;
            }
            return Some(c);
        }
        None
    }
}

impl HitTest for BoxHits {
    fn hit(&self, page: &Scene, point: (f32, f32), scroll: (f32, f32)) -> Option<NodeId> {
        if self.layers.borrow().is_none() {
            let found = Self::find_layers(page);
            self.layers.replace(Some(found));
        }
        let on_page = (point.0 + scroll.0, point.1 + scroll.1);
        let layers = self.layers.borrow();
        let layers = layers.as_deref().unwrap_or_default();
        let try_layer = |l: &Layer| {
            let p = if l.fixed { point } else { on_page };
            let st = page.styles.get(l.node)?;
            if unseen(page.doc, l.node, st) || self.clipped(page, l.node, p) {
                return None;
            }
            let own = self.rect(page, l.node).is_some_and(|r| inside(&r, p));
            // Content of an empty box can stick out; other overflow is rare.
            let empty = self.rect(page, l.node).is_none_or(|r| r.width <= 0.0 || r.height <= 0.0);
            if !own && !empty {
                return None;
            }
            self.descend(page, l.node, p)
                .or_else(|| (own && st.text.visibility == Visibility::Visible).then_some(l.node))
        };
        let below = |l: &&Layer| !l.fixed && l.order.iter().any(|o| o.0 < 0);
        layers
            .iter()
            .filter(|l| !below(l))
            .find_map(try_layer)
            .or_else(|| self.descend(page, page.doc.root(), on_page).filter(|&n| page.doc.tag(n) != Some(a::HTML)))
            .or_else(|| layers.iter().filter(below).find_map(try_layer))
            .or_else(|| page.doc.document_element())
    }

    fn rect(&self, page: &Scene, node: NodeId) -> Option<Rect> {
        if let Some(known) = self.rects.borrow().get(&node) {
            return *known;
        }
        let rect = page.layout.node_rect(node);
        self.rects.borrow_mut().insert(node, rect);
        rect
    }

    fn reset(&mut self) {
        self.rects = RefCell::default();
        self.layers = RefCell::default();
    }
}

/// Whether text in the colour of `st` is painted at a point. The box around an
/// inline element that wraps over several lines also covers what stands next
/// to it; the painted text tells them apart.
fn paints_text(page: &Scene, (x, y): (f32, f32), st: &ComputedStyle) -> bool {
    let c = st.text.color;
    let color = Color::rgba(c.r, c.g, c.b, c.a);
    let pad = st.text.font_size.clamp(1.0, 200.0);
    let area = Rect::new(x - pad, y - pad, 2.0 * pad, 2.0 * pad);
    let list = page.layout.display_list(page.fonts, area);
    list.text_runs()
        .iter()
        .rev()
        .find(|r| {
            let (dx, dy) = (pad - r.origin.x, pad - r.origin.y);
            dx >= 0.0 && dx < r.width && dy > -r.size && dy < 0.35 * r.size
        })
        .is_some_and(|r| r.color == color)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_layout::{layout_document, NoImages, Size};

    struct Page {
        doc: Document,
        styles: StyleMap,
        layout: LayoutResult,
        fonts: FontContext,
        hits: BoxHits,
    }

    fn page(html: &str) -> Page {
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let styles = lean_style::compute_styles(&doc, &lean_style::StyleContext::new(400.0, 300.0));
        let fonts = FontContext::new();
        let layout = layout_document(&doc, &styles, &fonts, &NoImages, Size::new(400.0, 300.0));
        Page { doc, styles, layout, fonts, hits: BoxHits::default() }
    }

    impl Page {
        fn scene(&self) -> Scene<'_> {
            Scene { doc: &self.doc, styles: &self.styles, layout: &self.layout, fonts: &self.fonts }
        }
        /// The id of the element, or of the closest ancestor that has one.
        fn hit(&self, x: f32, y: f32, scroll: f32) -> &str {
            let n = self.hits.hit(&self.scene(), (x, y), (0.0, scroll)).unwrap();
            std::iter::once(n)
                .chain(self.doc.ancestors(n))
                .find_map(|n| self.doc.id(n))
                .map_or("", |id| self.doc.atom_str(id))
        }
        fn rect(&self, id: &str) -> Rect {
            let id = self.doc.atom(id);
            let n = self.doc.descendants(self.doc.root()).find(|&n| self.doc.id(n) == id).unwrap();
            self.layout.node_rect(n).unwrap()
        }
    }

    #[test]
    fn nested_scrolled_and_positioned() {
        let p = page(
            "<!doctype html><body style='margin:0'><div style='height:100px'></div>\
             <span id=one>one <b id=b>bold</b></span> text\
             <div id=box style='position:relative;height:50px'>\
             <p id=under>under</p><a id=big style='position:absolute;top:0;left:0;width:100px;height:50px'></a></div>",
        );
        let (one, b) = (p.rect("one"), p.rect("b"));
        assert_eq!(p.hit(one.x + 3.0, one.y + 5.0, 0.0), "one");
        assert_eq!(p.hit(b.x + 3.0, b.y + 5.0, 0.0), "b");
        assert_eq!(p.hit(one.right() + 10.0, one.y + 5.0, 0.0), "");
        assert_eq!(p.hit(one.x + 3.0, one.y + 5.0 - 80.0, 80.0), "one");
        assert_eq!(p.hit(90.0, p.rect("box").y + 20.0, 0.0), "big");
        assert_eq!(p.hit(200.0, p.rect("box").y + 45.0, 0.0), "box");
    }

    #[test]
    fn stacking_fixed_and_hidden() {
        let p = page(
            "<!doctype html><body style='margin:0'>\
             <div id=low style='position:absolute;z-index:1;top:0;left:0;width:50px;height:50px'></div>\
             <div id=high style='position:absolute;z-index:2;top:0;left:0;width:20px;height:20px'></div>\
             <div id=gone style='position:absolute;z-index:3;opacity:0;top:0;left:0;width:90px;height:90px'></div>\
             <div id=none style='position:absolute;z-index:3;display:none;top:0;left:0;width:90px;height:90px'></div>\
             <div id=bar style='position:fixed;top:60px;left:0;width:100px;height:20px'><i id=in>x</i></div>\
             <input id=box style='position:absolute;opacity:0;top:130px;left:300px;width:30px;height:30px'>\
             <div id=back style='position:absolute;z-index:-1;top:0;left:0;width:200px;height:200px'></div>\
             <div id=flow style='height:120px;width:120px'></div><div style='height:2000px'></div>",
        );
        assert_eq!(p.hit(10.0, 10.0, 0.0), "high");
        assert_eq!(p.hit(40.0, 40.0, 0.0), "low");
        assert_eq!(p.hit(80.0, 10.0, 0.0), "flow");
        assert_eq!(p.hit(190.0, 10.0, 0.0), "", "a block spans the width");
        assert_eq!(p.hit(310.0, 140.0, 0.0), "box");
        assert_eq!(p.hit(2.0, 70.0, 700.0), "in");
        assert_eq!(p.hit(80.0, 70.0, 700.0), "bar");
    }

    #[test]
    fn wrapped_inline_elements_do_not_cover_their_neighbours() {
        let p = page(
            "<!doctype html><body style='margin:0;font-size:20px'><p id=p style='margin:0;width:200px'>plain words here then \
             <a href=wrap id=wrap>a link that wraps over lines</a> and more plain text",
        );
        let r = p.rect("wrap");
        assert!(r.height > 40.0, "{r:?}");
        assert_eq!(p.hit(5.0, r.y + 5.0, 0.0), "p");
        assert_eq!(p.hit(5.0, r.y + 32.0, 0.0), "wrap");
    }

    #[test]
    fn clipped_and_zero_height_boxes() {
        let p = page(
            "<!doctype html><body style='margin:0'>\
             <div style='height:0;overflow:hidden'><a id=c>cccc</a></div>\
             <div style='height:0'><div id=f style='float:left;width:50px;height:50px'></div></div>",
        );
        assert_eq!(p.hit(5.0, 5.0, 0.0), "f");
        assert_eq!(p.hit(45.0, 45.0, 0.0), "f");
    }
}
