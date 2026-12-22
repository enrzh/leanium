//! Prints the border box of every element with an `id` (or `data-rect`), for
//! comparing the geometry of pages with another browser. `RECTS_WIDTH` is the
//! width of the viewport (800 without it), which is three quarters as high.
//!
//! `cargo run --release -p lean_layout --example rects -- page.html...`

use lean_layout::{layout_document, NoImages, Size};
use lean_style::StyleContext;

fn main() {
    let width = std::env::var("RECTS_WIDTH").ok();
    let width = width.and_then(|w| w.parse().ok()).unwrap_or(800.0);
    let size = Size::new(width, width * 0.75);
    let fonts = lean_paint::FontContext::new();
    for path in std::env::args().skip(1) {
        let html = match std::fs::read(&path) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("{path}: {e}");
                continue;
            }
        };
        println!("# {path}");
        let doc = lean_dom::parse_html(&html, Some("utf-8"));
        let styles = lean_style::compute_styles(&doc, &StyleContext::new(size.width, size.height));
        let page = layout_document(&doc, &styles, &fonts, &NoImages, size);
        for n in doc.descendants(doc.root()) {
            let id = doc
                .attr_by_name(n, "data-rect")
                .or(doc.attr_by_name(n, "id"));
            let Some(id) = id else {
                continue;
            };
            match page.node_rect(n) {
                Some(r) => println!("{id} {:.1} {:.1} {:.1} {:.1}", r.x, r.y, r.width, r.height),
                None => println!("{id} -"),
            }
        }
    }
}
