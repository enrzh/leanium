//! Renders a local HTML file to a PNG, without network access:
//! `cargo run -p lean_layout --example render -- page.html out.png [width] [height]`
//!
//! Without a height the picture shows the whole page. Only inline styles are
//! used, and images are drawn as placeholders.

use std::error::Error;
use std::time::Instant;

use lean_dom::{Document, NodeId};
use lean_layout::{layout_document, ImageResolver, Rect, ResolvedImage, Size};
use lean_paint::{encode_png, render, FontContext, ImageId, ImageStore};
use lean_style::{compute_styles, StyleContext};

/// Shows the same picture for every image.
struct Placeholder {
    id: ImageId,
}

impl ImageResolver for Placeholder {
    fn element_image(&self, doc: &Document, element: NodeId) -> Option<ResolvedImage> {
        let img = doc.tag(element) == Some(lean_dom::atoms::IMG);
        img.then_some(ResolvedImage {
            id: self.id,
            size: Size::new(160.0, 120.0),
        })
    }
    fn url_image(&self, _: &str) -> Option<ResolvedImage> {
        Some(ResolvedImage {
            id: self.id,
            size: Size::new(160.0, 120.0),
        })
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [input, output, rest @ ..] = &args[..] else {
        return Err("usage: render <file.html> <out.png> [width] [height]".into());
    };
    let width: f32 = rest.first().map_or(Ok(1000.0), |v| v.parse())?;
    let height: Option<f32> = rest.get(1).map(|v| v.parse()).transpose()?;

    let bytes = std::fs::read(input)?;
    let doc = lean_dom::parse_html(&bytes, None);
    let view = Size::new(width, height.unwrap_or(800.0));
    let styles = compute_styles(&doc, &StyleContext::new(view.width, view.height));
    let fonts = FontContext::new();
    let store = ImageStore::new(16 << 20);
    let mut pixels = Vec::new();
    for y in 0..12u32 {
        for x in 0..16u32 {
            let c = if y * 16 > (x as i32 - 8).unsigned_abs() * 12 + 60 {
                [104, 143, 104, 255]
            } else {
                [168, 196, 222, 255]
            };
            pixels.extend_from_slice(&c);
        }
    }
    let images = Placeholder {
        id: store.add_rgba(16, 12, pixels)?,
    };

    let start = Instant::now();
    let page = layout_document(&doc, &styles, &fonts, &images, view);
    let laid = start.elapsed();
    let size = page.content_size();
    let shown = Size::new(width, height.unwrap_or(size.height));
    let start = Instant::now();
    let list = page.display_list(&fonts, Rect::new(0.0, 0.0, shown.width, shown.height));
    println!(
        "layout {laid:?}, display list {:?}, page {}x{}, {:?}, {} KB",
        start.elapsed(),
        size.width,
        size.height,
        page.stats(),
        page.memory_usage() / 1024,
    );
    let (w, h) = (shown.width.ceil() as u32, shown.height.ceil() as u32);
    let picture = render(&list, &store, &fonts, w, h, 1.0, page.canvas_color())?;
    std::fs::write(output, encode_png(&picture))?;
    Ok(())
}
