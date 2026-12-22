//! Boxes with `position: fixed`, painted apart from the scrolling page.
//!
//! [`LayoutResult::display_list`] places fixed boxes relative to the corner of
//! the area it records. Two choices of that area separate them from the page:
//!
//! * For page tiles the area starts [`SHIFT`] px to the left of the page.
//!   Fixed boxes land there, and the tile is cut out of the rest.
//! * For the fixed layer the area lies far below the page. Only fixed boxes
//!   are in it, after the background of the canvas, which is skipped.
//!
//! The layer always lies on top of the page, whatever `z-index` says.

use lean_layout::LayoutResult;
use lean_paint::{
    render_region, Color, Command, DeviceRect, DisplayList, FontContext, ImageStore, Pixmap, Rect,
};
use lean_shell::Viewport;

use crate::tiles::PxRect;

/// How far the recorded area starts to the left of the page. A power of two
/// keeps the coordinates of the page exact.
pub const SHIFT: f32 = 8192.0;

/// Room around a box for its shadow and overflowing content.
const MARGIN: f32 = 24.0;

/// The fixed boxes, recorded but not painted.
pub struct Recorded {
    list: DisplayList,
    parts: Vec<PxRect>,
    scale: f32,
}

impl Recorded {
    /// Whether painting `other` gives the same pictures.
    pub fn same(&self, other: &Recorded) -> bool {
        self.parts == other.parts && self.scale == other.scale && equal(&self.list, &other.list)
    }

    /// Paints pictures that do not overlap, with their position in the
    /// viewport in device pixels.
    pub fn paint(&self, fonts: &FontContext, images: &ImageStore) -> Vec<(PxRect, Pixmap)> {
        let paint = |r: &PxRect| {
            let region = DeviceRect { x: r.x, y: r.y, width: r.w as u32, height: r.h as u32 };
            render_region(&self.list, images, fonts, self.scale, Color::TRANSPARENT, region).ok()
        };
        self.parts.iter().filter_map(|r| Some((*r, paint(r)?))).collect()
    }
}

/// Whether two lists paint the same. SEAM: `DisplayList` cannot be compared,
/// but its description is complete.
pub fn equal(a: &DisplayList, b: &DisplayList) -> bool {
    use std::fmt::Write;
    /// Accepts only a given text.
    struct Expect<'a>(&'a str);
    impl Write for Expect<'_> {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0 = self.0.strip_prefix(s).ok_or(std::fmt::Error)?;
            Ok(())
        }
    }
    if a.commands().len() != b.commands().len() || a.commands() != b.commands() {
        return false;
    }
    let text = format!("{a:?}");
    let mut rest = Expect(&text);
    write!(rest, "{b:?}").is_ok() && rest.0.is_empty()
}

/// Records the fixed boxes. `None` if there are none.
pub fn record(
    layout: &LayoutResult,
    fonts: &FontContext,
    boxes: &[Rect],
    viewport: Viewport,
) -> Option<Recorded> {
    if boxes.is_empty() {
        return None;
    }
    let scale = viewport.device_pixel_ratio;
    let screen = PxRect::new(
        0,
        0,
        (viewport.width * scale).round() as i32,
        (viewport.height * scale).round() as i32,
    );
    let below = layout.content_size().height + 100_000.0;
    let area = Rect::new(0.0, below, viewport.width, viewport.height);
    let list = without_canvas(&layout.display_list(fonts, area), area);
    Some(Recorded { list, parts: merge(boxes, scale, screen), scale })
}

/// Device rectangles that cover the boxes, joined until none overlap.
fn merge(boxes: &[Rect], scale: f32, screen: PxRect) -> Vec<PxRect> {
    let mut out: Vec<PxRect> = Vec::new();
    for b in boxes {
        let edge = |v: f32| (v * scale).clamp(-1e8, 1e8);
        let (l, t) = (
            edge(b.x - MARGIN).floor() as i32,
            edge(b.y - MARGIN).floor() as i32,
        );
        let (r, bottom) = (
            edge(b.right() + MARGIN).ceil() as i32,
            edge(b.bottom() + MARGIN).ceil() as i32,
        );
        let mut new = PxRect::new(l, t, r - l, bottom - t).intersect(&screen);
        if new.is_empty() || b.width <= 0.0 || b.height <= 0.0 {
            continue;
        }
        while let Some(i) = out.iter().position(|o| !o.intersect(&new).is_empty()) {
            let o = out.swap_remove(i);
            let (x, y) = (o.x.min(new.x), o.y.min(new.y));
            new = PxRect::new(
                x,
                y,
                (o.x + o.w).max(new.x + new.w) - x,
                (o.y + o.h).max(new.y + new.h) - y,
            );
        }
        out.push(new);
    }
    out
}

/// Copies a list without the commands at its start that paint the canvas:
/// those that fill the whole recorded area.
fn without_canvas(list: &DisplayList, area: Rect) -> DisplayList {
    let covers =
        |r: &Rect| r.x <= 0.0 && r.y <= 0.0 && r.width >= area.width && r.height >= area.height;
    let is_canvas = |c: &Command| match c {
        Command::FillRect(r, _) => covers(r),
        Command::TiledImage(i) => list
            .tiled_images()
            .get(*i as usize)
            .is_some_and(|t| covers(&t.area)),
        Command::Gradient(i) => list
            .any_gradients()
            .get(*i as usize)
            .is_some_and(|g| covers(&g.area)),
        Command::LinearGradient(i) => list
            .gradients()
            .get(*i as usize)
            .is_some_and(|g| covers(&g.rect)),
        _ => false,
    };
    let skip = list.commands().iter().take_while(|c| is_canvas(c)).count();
    let mut out = DisplayList::new();
    for command in &list.commands()[skip..] {
        copy(list, command, &mut out);
    }
    out
}

fn copy(list: &DisplayList, command: &Command, out: &mut DisplayList) {
    match *command {
        Command::FillRect(r, c) => out.fill_rect(r, c),
        Command::FillRoundedRect(i, c) => {
            if let Some(r) = list.rounded_rects().get(i as usize) {
                out.fill_rounded_rect(r.rect, r.radii, c);
            }
        }
        Command::Border(i) => {
            if let Some(b) = list.borders().get(i as usize) {
                out.border(*b);
            }
        }
        Command::TextRun(i) => {
            if let Some(t) = list.text_runs().get(i as usize) {
                let glyphs = list.glyphs(t).iter().copied();
                out.text_run(
                    t.font,
                    t.size,
                    t.color,
                    t.origin,
                    t.width,
                    glyphs,
                    list.decoration(t).copied(),
                );
            }
        }
        Command::Image(i) => {
            if let Some(d) = list.images().get(i as usize) {
                out.image(d.image, d.dest, d.src, d.sampling);
            }
        }
        Command::LinearGradient(i) => {
            if let Some(g) = list.gradients().get(i as usize) {
                out.linear_gradient(g.rect, g.start, g.end, list.stops(g));
            }
        }
        Command::BoxShadow(i) => {
            if let Some(s) = list.shadows().get(i as usize) {
                out.box_shadow(*s);
            }
        }
        Command::InsetShadow(i) => {
            if let Some(s) = list.inset_shadows().get(i as usize) {
                out.inset_box_shadow(*s);
            }
        }
        Command::PushClipRect(r) => out.push_clip_rect(r),
        Command::PushClipRoundedRect(i) => match list.rounded_rects().get(i as usize) {
            Some(r) => out.push_clip_rounded_rect(r.rect, r.radii),
            // Keep clips balanced.
            None => out.push_clip_rect(Rect::new(0.0, 0.0, 0.0, 0.0)),
        },
        Command::PopClip => out.pop_clip(),
        Command::PushOpacity(o) => out.push_opacity(o),
        Command::PopLayer => out.pop_layer(),
        Command::PushTransform(i) => out.push_transform(
            list.transforms()
                .get(i as usize)
                .copied()
                .unwrap_or(lean_paint::Affine::scale(1.0, 1.0)),
        ),
        Command::PopTransform => out.pop_transform(),
        Command::Gradient(i) => {
            if let Some(g) = list.any_gradients().get(i as usize) {
                let stops = list.gradient_stops(g);
                match g.tile {
                    Some(t) => out.tiled_gradient(g.area, t, g.kind, g.repeating, stops),
                    None => out.gradient(g.area, g.kind, g.repeating, stops),
                }
            }
        }
        Command::TiledImage(i) => {
            if let Some(t) = list.tiled_images().get(i as usize) {
                out.tiled_image(t.image, t.area, t.tiling, t.sampling);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_boxes_are_joined() {
        let screen = PxRect::new(0, 0, 1000, 800);
        let header = Rect::new(0.0, 0.0, 1000.0, 50.0);
        let button = Rect::new(900.0, 700.0, 50.0, 50.0);
        let menu = Rect::new(100.0, 40.0, 50.0, 100.0);
        assert_eq!(merge(&[header, button], 1.0, screen).len(), 2);
        assert_eq!(merge(&[header, button, menu], 1.0, screen).len(), 2);
        let outside = Rect::new(-500.0, 0.0, 100.0, 100.0);
        assert!(merge(&[outside], 1.0, screen).is_empty());
    }

    #[test]
    fn fixed_boxes_are_separated_from_the_page() {
        use lean_layout::{layout_document, NoImages, Size};
        let doc = lean_dom::parse_html(
            b"<!doctype html><body style='margin:0;background:#00ff00'>\
              <div style='position:fixed;top:0;left:0;width:200px;height:20px;background:#ff0000'></div>\
              <div style='height:3000px'></div>",
            None,
        );
        let styles = lean_style::compute_styles(&doc, &lean_style::StyleContext::new(200.0, 100.0));
        let fonts = FontContext::new();
        let layout = layout_document(&doc, &styles, &fonts, &NoImages, Size::new(200.0, 100.0));
        let images = ImageStore::default();
        let viewport = Viewport {
            width: 200.0,
            height: 100.0,
            device_pixel_ratio: 1.0,
        };
        let boxes = [Rect::new(0.0, 0.0, 200.0, 20.0)];
        let recorded = record(&layout, &fonts, &boxes, viewport).unwrap();
        assert!(recorded.same(&record(&layout, &fonts, &boxes, viewport).unwrap()));
        assert!(!recorded.same(&record(&layout, &fonts, &[Rect::new(0.0, 9.0, 90.0, 9.0)], viewport).unwrap()));
        let layers = recorded.paint(&fonts, &images);
        assert_eq!(layers.len(), 1);
        let (rect, pixmap) = &layers[0];
        assert_eq!((rect.w, rect.h), (200, 44));
        assert_eq!(pixmap.data()[..4], [255, 0, 0, 255]);
        assert_eq!(
            pixmap.data()[200 * 30 * 4..][..4],
            [0, 0, 0, 0],
            "no canvas below the box"
        );
        // A tile at the top of the page does not show the fixed box.
        let list = layout.display_list(&fonts, Rect::new(-SHIFT, 0.0, 200.0 + SHIFT, 100.0));
        let region = DeviceRect {
            x: SHIFT as i32,
            y: 0,
            width: 200,
            height: 100,
        };
        let tile = render_region(&list, &images, &fonts, 1.0, Color::WHITE, region).unwrap();
        assert!(tile
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| *p == [0, 255, 0, 255]));
    }
}
