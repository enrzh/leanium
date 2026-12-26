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

use lean_layout::{LayoutResult, View};
use lean_paint::{DisplayList, FontContext, Rect};
use lean_shell::Viewport;

use crate::tiles::PxRect;

/// How far the recorded area starts to the left of the page. A power of two
/// keeps the coordinates of the page exact.
pub const SHIFT: f32 = 8192.0;

/// Room around a box for its shadow and overflowing content.
const MARGIN: f32 = 24.0;

/// Records the fixed boxes. Returns the device rectangles of the viewport that
/// they are in, which do not overlap, and the list for all of them.
pub fn record(
    layout: &LayoutResult,
    fonts: &FontContext,
    boxes: &[Rect],
    viewport: Viewport,
) -> Option<(Vec<PxRect>, DisplayList)> {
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
    let mut list = layout.display_list(fonts, area);
    // Without the fixed boxes there is only the canvas. How a command looks does not
    // tell: a box may fill the window as well.
    let canvas = layout.display_view(fonts, &View { viewport: area, clip: area, fixed: false });
    list.skip_commands(canvas.commands().len());
    list.shrink_to_fit();
    Some((merge(boxes, scale, screen), list))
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
        use lean_paint::{render_region, Color, DeviceRect, ImageStore};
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
        let (parts, list) = record(&layout, &fonts, &boxes, viewport).unwrap();
        assert_eq!(parts.len(), 1);
        let rect = parts[0];
        let region = DeviceRect { x: rect.x, y: rect.y, width: rect.w as u32, height: rect.h as u32 };
        let pixmap = render_region(&list, &images, &fonts, 1.0, Color::TRANSPARENT, region).unwrap();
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

    #[test]
    fn a_box_that_fills_the_window_is_not_the_canvas() {
        use lean_layout::{layout_document, NoImages, Size};
        let markup = b"<!doctype html><body style='background:#00ff00'><div style='position:fixed;inset:0;background:#ff0000'></div>";
        let doc = lean_dom::parse_html(markup, None);
        let styles = lean_style::compute_styles(&doc, &lean_style::StyleContext::new(200.0, 100.0));
        let fonts = FontContext::new();
        let layout = layout_document(&doc, &styles, &fonts, &NoImages, Size::new(200.0, 100.0));
        let viewport = Viewport { width: 200.0, height: 100.0, device_pixel_ratio: 1.0 };
        let (parts, list) = record(&layout, &fonts, &[Rect::new(0.0, 0.0, 200.0, 100.0)], viewport).unwrap();
        assert_eq!((parts.len(), list.commands().len()), (1, 1));
    }
}
