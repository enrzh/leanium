//! Prints the border box of every element with an `id`, for comparing the
//! geometry of small pages with another browser.
//!
//! `cargo run --release -p lean_layout --example rects -- page.html...`

use lean_layout::{layout_document, NoImages, Size};
use lean_style::StyleContext;

fn main() {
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
        let styles = lean_style::compute_styles(&doc, &StyleContext::new(800.0, 600.0));
        let page = layout_document(&doc, &styles, &fonts, &NoImages, Size::new(800.0, 600.0));
        for n in doc.descendants(doc.root()) {
            let Some(id) = doc.attr_by_name(n, "id") else {
                continue;
            };
            match page.node_rect(n) {
                Some(r) => println!("{id} {:.1} {:.1} {:.1} {:.1}", r.x, r.y, r.width, r.height),
                None => println!("{id} -"),
            }
        }
    }
}
