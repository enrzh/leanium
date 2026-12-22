//! Finding the link under a point.
//!
//! `lean_layout` has no hit testing yet, only [`LayoutResult::node_rect`],
//! which looks at every box and gives one box around an element. So links are
//! collected once per layout, in small steps while the page thread is idle,
//! and a hit is a search through their rectangles. The smallest one wins.
//!
//! The box around a link that wraps over several lines also covers text next
//! to it. For those, what is painted under the point decides: text in another
//! colour, or nothing, is not part of the link.

use std::collections::HashMap;
use std::time::Instant;

use lean_dom::{atoms as a, Document, NodeId};
use lean_layout::LayoutResult;
use lean_paint::{Color, FontContext, Rect};
use lean_style::{Display, Overflow, Position, StyleMap, Visibility};

/// Part of a link's area.
struct Area {
    rect: Rect,
    node: NodeId,
    color: Color,
    font_size: f32,
    /// In viewport instead of page coordinates.
    fixed: bool,
    /// The box around several lines of an inline element.
    wrapped: bool,
}

/// What ancestors do to an element.
#[derive(Clone, Copy)]
struct Context {
    clip: Option<Rect>,
    hidden: bool,
    fixed: bool,
}

/// The links of a laid out page.
#[derive(Default)]
pub struct Links {
    todo: Vec<NodeId>,
    started: bool,
    areas: Vec<Area>,
    contexts: HashMap<NodeId, Context>,
}

/// Most descendants of one link that are looked at (images, blocks).
const MAX_PARTS: usize = 8;

fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let (l, t) = (a.x.max(b.x), a.y.max(b.y));
    let (r, bottom) = (a.right().min(b.right()), a.bottom().min(b.bottom()));
    (r > l && bottom > t).then(|| Rect::new(l, t, r - l, bottom - t))
}

fn inside(r: &Rect, x: f32, y: f32) -> bool {
    x >= r.x && x < r.right() && y >= r.y && y < r.bottom()
}

impl Links {
    /// Collects links until `until`. Returns true when all are known.
    pub fn collect(
        &mut self,
        doc: &Document,
        styles: &StyleMap,
        layout: &LayoutResult,
        until: Instant,
    ) -> bool {
        if !self.started {
            self.started = true;
            self.todo = doc
                .descendants(doc.root())
                .filter(|&n| {
                    matches!(doc.tag(n), Some(a::A | a::AREA))
                        && doc.is_html_element(n)
                        && doc.attr(n, a::HREF).is_some()
                })
                .collect();
            self.todo.reverse();
        }
        while let Some(node) = self.todo.pop() {
            self.add(doc, styles, layout, node);
            if Instant::now() >= until {
                break;
            }
        }
        if self.todo.is_empty() {
            self.todo = Vec::new();
            self.contexts = HashMap::new();
            self.areas.shrink_to_fit();
        }
        self.todo.is_empty()
    }

    /// Whether every link was collected.
    pub fn complete(&self) -> bool {
        self.started && self.todo.is_empty()
    }

    /// Heap bytes.
    pub fn memory_usage(&self) -> usize {
        self.areas.capacity() * size_of::<Area>() + self.todo.capacity() * size_of::<NodeId>()
    }

    fn context(
        &mut self,
        doc: &Document,
        styles: &StyleMap,
        layout: &LayoutResult,
        node: NodeId,
    ) -> Context {
        // Ancestors not known yet, innermost first.
        let mut chain = Vec::new();
        let mut cx = Context {
            clip: None,
            hidden: false,
            fixed: false,
        };
        for n in doc.ancestors(node) {
            if let Some(known) = self.contexts.get(&n) {
                cx = *known;
                break;
            }
            chain.push(n);
        }
        for n in chain.into_iter().rev() {
            if let Some(st) = styles.get(n) {
                cx.hidden |= st.rare.opacity <= 0.0;
                if st.layout.position == Position::Fixed {
                    cx.fixed = true;
                    cx.clip = None;
                }
                let clips = st.layout.overflow_y != Overflow::Visible
                    || st.layout.overflow_x != Overflow::Visible;
                // The overflow of the root and the body belongs to the viewport.
                if clips && !matches!(doc.tag(n), Some(a::HTML | a::BODY)) {
                    if let Some(r) = layout.node_rect(n) {
                        let none = Rect::new(0.0, 0.0, 0.0, 0.0);
                        cx.clip =
                            Some(cx.clip.map_or(Some(r), |c| intersect(c, r)).unwrap_or(none));
                    }
                }
            }
            self.contexts.insert(n, cx);
        }
        cx
    }

    fn add(&mut self, doc: &Document, styles: &StyleMap, layout: &LayoutResult, node: NodeId) {
        let Some(st) = styles.get(node) else { return };
        let mut cx = self.context(doc, styles, layout, node);
        cx.fixed |= st.layout.position == Position::Fixed;
        cx.hidden |= st.rare.opacity <= 0.0;
        if cx.hidden {
            return;
        }
        let parts = doc
            .descendants(node)
            .filter(|&n| doc.is_element(n))
            .take(MAX_PARTS);
        for part in std::iter::once(node).chain(parts) {
            let Some(ps) = styles.get(part) else { continue };
            if ps.text.visibility != Visibility::Visible {
                continue;
            }
            let Some(rect) = layout.node_rect(part) else {
                continue;
            };
            let rect = match cx.clip {
                Some(c) => intersect(rect, c),
                None => (rect.width > 0.0 && rect.height > 0.0).then_some(rect),
            };
            let Some(rect) = rect else { continue };
            let c = ps.text.color;
            let size = ps.text.font_size;
            self.areas.push(Area {
                rect,
                node,
                color: Color::rgba(c.r, c.g, c.b, c.a),
                font_size: size,
                fixed: cx.fixed,
                wrapped: ps.layout.display == Display::Inline
                    && !matches!(doc.tag(part), Some(a::IMG | a::SVG | a::VIDEO | a::CANVAS))
                    && rect.height > 2.0 * size,
            });
        }
    }

    /// The link at a point of the viewport, given the scroll offset.
    pub fn hit(
        &self,
        layout: &LayoutResult,
        fonts: &FontContext,
        point: (f32, f32),
        scroll: (f32, f32),
    ) -> Option<NodeId> {
        let at = |area: &Area| {
            if area.fixed {
                point
            } else {
                (point.0 + scroll.0, point.1 + scroll.1)
            }
        };
        let mut found: Vec<&Area> = self
            .areas
            .iter()
            .filter(|a| inside(&a.rect, at(a).0, at(a).1))
            .collect();
        // Fixed boxes lie on top. Of equal ones, the last is on top.
        found.reverse();
        let size = |a: &Area| a.rect.width * a.rect.height;
        found.sort_by(|a, b| b.fixed.cmp(&a.fixed).then(size(a).total_cmp(&size(b))));
        found
            .into_iter()
            .find(|a| {
                !a.wrapped || a.fixed || paints_text(layout, fonts, at(a), a.color, a.font_size)
            })
            .map(|a| a.node)
    }

    /// The first area of a link, for scripted clicks.
    pub fn rect_of(&self, node: NodeId) -> Option<Rect> {
        self.areas.iter().find(|a| a.node == node).map(|a| a.rect)
    }

    /// All links that have an area, in document order, possibly repeated.
    pub fn nodes(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.areas.iter().map(|a| a.node)
    }
}

/// Whether text of this colour is painted around a point.
fn paints_text(
    layout: &LayoutResult,
    fonts: &FontContext,
    (x, y): (f32, f32),
    color: Color,
    size: f32,
) -> bool {
    let pad = size.clamp(1.0, 200.0);
    let list = layout.display_list(fonts, Rect::new(x - pad, y - pad, 2.0 * pad, 2.0 * pad));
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
    use std::time::Duration;

    struct Page {
        doc: Document,
        layout: LayoutResult,
        fonts: FontContext,
        links: Links,
    }

    fn page(html: &str) -> Page {
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let styles = lean_style::compute_styles(&doc, &lean_style::StyleContext::new(400.0, 300.0));
        let fonts = FontContext::new();
        let layout = layout_document(&doc, &styles, &fonts, &NoImages, Size::new(400.0, 300.0));
        let mut links = Links::default();
        while !links.collect(
            &doc,
            &styles,
            &layout,
            Instant::now() + Duration::from_millis(1),
        ) {}
        assert!(links.complete());
        Page {
            doc,
            layout,
            fonts,
            links,
        }
    }

    impl Page {
        fn hit(&self, x: f32, y: f32, scroll: f32) -> Option<&str> {
            let n = self
                .links
                .hit(&self.layout, &self.fonts, (x, y), (0.0, scroll))?;
            self.doc.attr(n, a::HREF)
        }
        fn rect(&self, id: &str) -> Rect {
            let id = self.doc.atom(id).unwrap();
            let n = self
                .doc
                .descendants(self.doc.root())
                .find(|&n| self.doc.id(n) == Some(id));
            self.layout.node_rect(n.unwrap()).unwrap()
        }
    }

    #[test]
    fn plain_nested_and_scrolled() {
        let p = page(
            "<!doctype html><body style='margin:0'><div style='height:100px'></div>\
             <a href=one id=one>one <b>bold</b></a> text\
             <div style='position:relative;height:50px'><a href=big style='position:absolute;inset:0;top:0;left:0;width:100px;height:50px'></a></div>",
        );
        let r = p.rect("one");
        assert_eq!(p.hit(r.x + 3.0, r.y + 5.0, 0.0), Some("one"));
        assert_eq!(p.hit(r.right() - 3.0, r.y + 5.0, 0.0), Some("one"));
        assert_eq!(p.hit(r.right() + 10.0, r.y + 5.0, 0.0), None);
        assert_eq!(p.hit(r.x + 3.0, r.y + 5.0 - 80.0, 80.0), Some("one"));
        assert_eq!(p.hit(90.0, r.bottom() + 20.0, 0.0), Some("big"));
        assert_eq!(p.hit(3.0, 3.0, 0.0), None);
    }

    #[test]
    fn wrapped_links_do_not_cover_their_neighbours() {
        let p = page(
            "<!doctype html><body style='margin:0;font-size:20px'><p style='margin:0;width:200px'>plain words here then \
             <a href=wrap id=wrap>a link that wraps over lines</a> and more plain text",
        );
        let r = p.rect("wrap");
        assert!(r.height > 40.0, "{r:?}");
        assert_eq!(
            p.hit(5.0, r.y + 5.0, 0.0),
            None,
            "plain text on the link's first line"
        );
        assert_eq!(p.hit(5.0, r.y + 32.0, 0.0), Some("wrap"));
    }

    #[test]
    fn hidden_and_clipped_links() {
        let p = page(
            "<!doctype html><body style='margin:0'>\
             <div style='opacity:0'><a href=a>aaaa</a></div>\
             <div style='visibility:hidden'><a href=b>bbbb</a></div>\
             <div style='height:0;overflow:hidden'><a href=c>cccc</a></div>\
             <div style='display:none'><a href=d>dddd</a></div>",
        );
        for y in 0..60 {
            assert_eq!(p.hit(5.0, y as f32, 0.0), None);
        }
    }

    #[test]
    fn fixed_links_stay_in_place() {
        let p = page(
            "<!doctype html><body style='margin:0'><div style='position:fixed;top:0;left:0;width:100px;height:20px'>\
             <a href=nav>nav</a></div><div style='height:2000px'></div>",
        );
        assert_eq!(p.hit(5.0, 8.0, 1000.0), Some("nav"));
        assert_eq!(p.hit(5.0, 100.0, 1000.0), None);
    }

    #[test]
    fn images_inside_links() {
        let p = page(
            "<!doctype html><body style='margin:0'><a href=pic><img width=100 height=80 alt=''></a>",
        );
        assert_eq!(p.hit(90.0, 10.0, 0.0), Some("pic"));
    }
}
