//! HTML is laid out in SVG user units. Only its transparent pixels enter the
//! SVG image cache, at the same position in the tree as the original element.
//! No document or image loader is passed down to the SVG decoder.

use base64::{engine::general_purpose::STANDARD, Engine};
use lean_dom::{atoms, Document, NodeId};
use lean_layout::{ImageResolver, LayoutResult, ResolvedImage, Size};
use lean_paint::{Color, FontContext, ImageId, ImageStore, IntrinsicSize, Rect};
use lean_style::{Overflow, StyleMap};

use super::Writer;

const PIXELS: usize = 16 << 20;
const OBJECTS: usize = 256;
const NODES: usize = 20_000;

#[derive(Clone, Copy)]
pub(super) struct Surface<'a> {
    pub store: &'a ImageStore,
    pub fonts: &'a FontContext,
    pub images: &'a dyn ImageResolver,
}

/// Nested inline SVG would recursively enter the drawing cache while it is
/// being filled. Ordinary HTML pictures use only already resolved page assets.
struct Pictures<'a>(&'a dyn ImageResolver);

impl ImageResolver for Pictures<'_> {
    fn element_image(&self, doc: &Document, node: NodeId) -> Option<ResolvedImage> {
        if doc.tag(node) == Some(atoms::SVG) {
            return None;
        }
        self.0.element_image(doc, node)
    }
    fn has_failed(&self, doc: &Document, node: NodeId) -> bool {
        self.0.has_failed(doc, node)
    }
    fn url_image(&self, url: &str) -> Option<ResolvedImage> {
        self.0.url_image(url)
    }
    fn intrinsic_size(&self, id: ImageId) -> Option<IntrinsicSize> {
        self.0.intrinsic_size(id)
    }
}

pub(crate) struct Block {
    pub layout: LayoutResult,
    pub area: Rect,
}

/// Keep the nested layout and its lookup index together. A use of the
/// same element in a different viewport can resolve percentages differently.
#[derive(Default)]
pub(crate) struct Blocks(std::cell::RefCell<Option<Box<Cache>>>);

#[derive(Default)]
struct Cache {
    entries: std::collections::HashMap<NodeId, std::rc::Rc<Measured>>,
    bytes: usize,
}

pub(crate) struct Measured {
    size: (f32, f32),
    pub block: Block,
    pub index: std::cell::RefCell<lean_layout::BoxIndex>,
}

impl Blocks {
    pub fn get(&self, node: NodeId, r: Rect, make: impl FnOnce() -> Option<Block>) -> Option<std::rc::Rc<Measured>> {
        let size = (r.width, r.height);
        if let Some(cache) = self.0.borrow().as_ref() {
            if let Some(old) = cache.entries.get(&node).filter(|m| m.size == size) {
                return Some(old.clone());
            }
        }
        let block = make()?;
        let bytes = block.layout.memory_usage();
        let measured = std::rc::Rc::new(Measured { size, block, index: Default::default() });
        const LIMIT: usize = 16 << 20;
        if bytes <= LIMIT {
            let mut slot = self.0.borrow_mut();
            let cache = slot.get_or_insert_with(Default::default);
            if cache.entries.len() >= OBJECTS || cache.bytes > LIMIT - bytes {
                cache.entries.clear();
                cache.bytes = 0;
            }
            cache.bytes += bytes;
            cache.entries.insert(node, measured.clone());
        }
        Some(measured)
    }
}

pub(crate) fn block(
    doc: &Document,
    styles: &StyleMap,
    fonts: &FontContext,
    images: &dyn ImageResolver,
    node: NodeId,
    r: Rect,
    left: &mut usize,
) -> Option<Block> {
    let (w, h) = (r.width, r.height);
    if !(w > 0.0 && h > 0.0 && w <= 1e6 && h <= 1e6) {
        return None;
    }
    let style = styles.get(node)?;
    let limit = (*left).min(NODES);
    let count = doc.flat_descendants(node).take(limit).count();
    *left = left.saturating_sub(count + 1);
    if count == limit {
        return None;
    }
    let layout =
        lean_layout::layout_block(doc, styles, fonts, &Pictures(images), node, Size::new(w, h));
    let mut area = Rect::new(0.0, 0.0, w, h);
    // Include negative overflow, too. Bound the extra margins even for
    // positioned children millions of units away.
    let extent = layout.content_size();
    let margin = |side: f32| side.clamp(64.0, 512.0);
    if style.layout.overflow_x == Overflow::Visible {
        area.x = -margin(w);
        area.width = extent.width.min(w + 4096.0) - 2.0 * area.x;
    }
    if style.layout.overflow_y == Overflow::Visible {
        area.y = -margin(h);
        area.height = extent.height.min(h + 4096.0) - 2.0 * area.y;
    }
    Some(Block { layout, area })
}

pub(super) struct Budget {
    nodes: usize,
    pixels: usize,
    objects: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            nodes: 4 * NODES,
            pixels: PIXELS,
            objects: OBJECTS,
        }
    }
}

impl Writer<'_> {
    pub(super) fn foreign(&mut self, node: NodeId) -> Option<String> {
        let surface = self.surface?;
        let budget = &mut self.shared.foreign;
        budget.objects = budget.objects.checked_sub(1)?;
        let r = crate::svg_parts::foreign_box(self.doc, self.styles, node, self.around)?;
        let Block { layout, area } = block(
            self.doc,
            self.styles,
            surface.fonts,
            surface.images,
            node,
            r,
            &mut budget.nodes,
        )?;
        let (w, h) = (area.width, area.height);
        let scale = self
            .scale
            .clamp(1.0, 16.0)
            .min(2048.0 / w.max(h))
            .min((1048576.0 / (w * h)).sqrt());
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        let (pw, ph) = ((w * scale).ceil() as u32, (h * scale).ceil() as u32);
        budget.pixels = budget
            .pixels
            .checked_sub((pw as usize).saturating_mul(ph as usize))?;
        let list = layout.display_list(surface.fonts, area);
        let pixmap = lean_paint::render(
            &list,
            surface.store,
            surface.fonts,
            pw,
            ph,
            scale,
            Color::TRANSPARENT,
        )
        .ok()?;
        let png = lean_paint::encode_png(&pixmap);
        if png.is_empty() || self.out.len() + png.len() * 4 / 3 + 256 > super::MAX_TEXT {
            return None;
        }
        let (x, y) = (r.x + area.x, r.y + area.y);
        let data = STANDARD.encode(png);
        Some(format!(
            r#"<image x="{x}" y="{y}" width="{w}" height="{h}" preserveAspectRatio="none" xlink:href="data:image/png;base64,{data}"/>"#
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::PageSecurity;
    use crate::svg::Drawings;
    use lean_layout::NoImages;
    use lean_paint::{DisplayList, Pixmap, Sampling};
    use lean_style::{StyleContext, Url};

    fn paint(html: &str, store: &ImageStore, images: &dyn ImageResolver) -> Pixmap {
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let styles = lean_style::compute_styles(&doc, &StyleContext::new(400.0, 300.0));
        let svg = doc
            .descendants(doc.root())
            .find(|&n| doc.tag(n) == Some(atoms::SVG))
            .unwrap();
        let fonts = FontContext::new();
        let page = PageSecurity::new(&Url::parse("https://example.test/").unwrap(), &[], None);
        let mut drawings = Drawings::new(&page);
        let image = drawings
            .picture(&doc, &styles, store, &fonts, svg, images)
            .unwrap();
        let mut list = DisplayList::new();
        list.image(
            image.id,
            Rect::new(0.0, 0.0, 100.0, 100.0),
            None,
            Sampling::Smooth,
        );
        lean_paint::render(&list, store, &fonts, 100, 100, 1.0, Color::TRANSPARENT).unwrap()
    }

    #[test]
    fn foreign_gradient_under_svg_effects_and_later_rect() {
        let html = "<svg width=100 height=100 viewBox='0 0 50 50'>
          <clipPath id=c><circle cx=25 cy=25 r=20 /></clipPath>
          <filter id=f><feGaussianBlur stdDeviation='1'/></filter>
          <g style='clip-path:url(#c)' opacity='.5'>
          <foreignObject width=54 height=54 transform='translate(-2 -2)' style='filter:url(#f)'>
          <div style='height:100%;width:100%;background:conic-gradient(red 0deg,red 180deg,blue 180deg,blue 360deg)'></div>
          </foreignObject></g><rect x=20 y=20 width=10 height=10 fill='lime'/></svg>";
        let p = paint(html, &ImageStore::default(), &NoImages);
        assert_eq!(p.pixel(10, 10).unwrap().alpha(), 0);
        let left = p.pixel(25, 50).unwrap();
        let right = p.pixel(75, 50).unwrap();
        assert!((120..=135).contains(&left.alpha()));
        assert!(left.blue() > 100 && right.red() > 100);
        let blur = p.pixel(50, 25).unwrap();
        assert!(blur.blue() > 10 && blur.red() > 10);
        assert_eq!(p.pixel(50, 50).unwrap().green(), 255);
    }

    #[test]
    fn foreign_pictures_and_overflow() {
        struct Photo(ImageId);
        impl ImageResolver for Photo {
            fn element_image(&self, doc: &Document, node: NodeId) -> Option<ResolvedImage> {
                assert_eq!(doc.tag(node), Some(atoms::IMG));
                Some(ResolvedImage {
                    id: self.0,
                    size: Size::new(1.0, 1.0),
                })
            }
            fn url_image(&self, _: &str) -> Option<ResolvedImage> {
                None
            }
        }
        let store = ImageStore::default();
        let photo = Photo(store.add_rgba(1, 1, vec![255, 0, 0, 255]).unwrap());
        for (attr, alpha) in [
            ("", 0),
            ("overflow='visible'", 255),
            ("style='overflow:visible'", 255),
        ] {
            let html = format!(
                "<svg width=100 height=100><foreignObject x=10 y=10 width=20 height=20 {attr}>
                <div><img src='photo' width=60 height=40></div></foreignObject></svg>"
            );
            let p = paint(&html, &store, &photo);
            assert_eq!(p.pixel(20, 20).unwrap().red(), 255);
            assert_eq!(p.pixel(50, 20).unwrap().alpha(), alpha, "{attr}");
        }
    }

    #[test]
    fn foreign_pixels_are_part_of_the_cache_key() {
        let store = ImageStore::default();
        let fonts = FontContext::new();
        let page = PageSecurity::new(&Url::parse("https://example.test/").unwrap(), &[], None);
        let mut drawings = Drawings::new(&page);
        let mut draw = |color: &str| {
            let html = format!("<svg width=32 height=32><foreignObject width=32 height=32><div style='height:100%;background:{color}'></div></foreignObject></svg>");
            let doc = lean_dom::parse_html(html.as_bytes(), None);
            let styles = lean_style::compute_styles(&doc, &StyleContext::new(400.0, 300.0));
            let svg = doc
                .descendants(doc.root())
                .find(|&n| doc.tag(n) == Some(atoms::SVG))
                .unwrap();
            drawings.changed();
            drawings
                .picture(&doc, &styles, &store, &fonts, svg, &NoImages)
                .unwrap()
                .id
        };
        let red = draw("red");
        assert_eq!(red, draw("red"));
        assert_ne!(red, draw("blue"));
    }

    #[test]
    fn foreign_in_a_picture_stays_inert() {
        let store = ImageStore::default();
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">
          <foreignObject width="100" height="100"><div xmlns="http://www.w3.org/1999/xhtml" style="background:red;width:100%;height:100%">
          <script>throw 1</script><img src="https://example.invalid/photo"/></div></foreignObject>
          <rect width="10" height="10" fill="blue"/></svg>"#;
        let id = store.add(svg.to_vec()).unwrap();
        let mut list = DisplayList::new();
        list.image(
            id,
            Rect::new(0.0, 0.0, 100.0, 100.0),
            None,
            Sampling::Smooth,
        );
        let p = lean_paint::render(
            &list,
            &store,
            &FontContext::new(),
            100,
            100,
            1.0,
            Color::TRANSPARENT,
        )
        .unwrap();
        assert_eq!(p.pixel(5, 5).unwrap().blue(), 255);
        assert_eq!(p.pixel(50, 50).unwrap().alpha(), 0);
    }

    #[test]
    fn foreign_limits_leave_the_rest_of_the_drawing_intact() {
        let html = format!("<svg width=100 height=100>
            <foreignObject width=1e30 height=1e30><div style='background:red;height:100%'></div></foreignObject>
            <foreignObject width=100 height=100><div style='background:red;height:100%'>{}</div></foreignObject>
            <rect width=10 height=10 fill='blue'/></svg>", "<br>".repeat(NODES));
        let p = paint(&html, &ImageStore::default(), &NoImages);
        assert_eq!(p.pixel(5, 5).unwrap().blue(), 255);
        assert_eq!(p.pixel(50, 50).unwrap().alpha(), 0);
    }

    #[test]
    fn foreign_sheet_masks_and_clips() {
        let html = "<style>.part {clip-path:url(#clip); mask:url(#fade)}</style>
          <svg width=100 height=100>
          <clipPath id=clip><rect width=60 height=100 /></clipPath>
          <mask id=fade><rect width=100 height=60 fill=white /></mask>
          <foreignObject class=part width=100 height=100>
            <div style='height:100%;background:red'></div>
          </foreignObject></svg>";
        let p = paint(html, &ImageStore::default(), &NoImages);
        assert_eq!(p.pixel(25, 25).unwrap().red(), 255);
        assert_eq!(p.pixel(75, 25).unwrap().alpha(), 0);
        assert_eq!(p.pixel(25, 75).unwrap().alpha(), 0);
    }

    #[test]
    fn foreign_geometry_and_hits_use_the_same_space() {
        let html = "<style>.cut{clip-path:url(#c)}</style><svg id=s viewBox='0 0 50 50'><clipPath id=c><rect width=22 height=50 /></clipPath>
          <g class=cut transform='translate(5 0)'><foreignObject x=5 y=10 width='40%' height=20>
          <div style='margin-left:5px;height:100%'><div id=h style='height:100%'></div></div>
          </foreignObject></g><rect id=top x=16 y=12 width=3 height=3 /></svg>";
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let styles = lean_style::compute_styles(&doc, &StyleContext::new(400.0, 300.0));
        let fonts = FontContext::new();
        let find = |id| {
            doc.descendants(doc.root())
                .find(|&n| doc.attr_by_name(n, "id") == Some(id))
                .unwrap()
        };
        let place = ([10.0, 20.0, 1.0, 1.0], (100.0, 100.0));
        let mut index = crate::places::Index::default();
        let blocks = &index.foreign;
        let r = crate::svg_parts::seen(blocks, &NoImages, Some(&fonts), &doc, &styles, find("h"), |_| {
            Some(place)
        })
        .unwrap();
        assert_eq!([r.x, r.y, r.width, r.height], [40.0, 40.0, 30.0, 40.0]);
        let at = |x, y| {
            crate::svg_parts::hits(
                blocks,
                &doc,
                &styles,
                &NoImages,
                &fonts,
                find("s"),
                place,
                (x, y),
                false,
            )
            .pop()
        };
        let first = blocks.0.borrow().as_ref().unwrap().entries.values().next().unwrap().clone();
        assert_eq!(at(50.0, 60.0), Some(find("h")));
        assert_eq!(std::rc::Rc::strong_count(&first), 2);
        assert_eq!(at(44.0, 46.0), Some(find("top")));
        assert_eq!(at(68.0, 60.0), None);
        index.clear();
        assert_eq!(std::rc::Rc::strong_count(&first), 1);
    }
}
