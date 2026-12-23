//! What fonts cost a page: `cargo run --release -p lean_layout --example fontcache -- FILE`
//!
//! Lays a page out with a new font context each time, as in a new tab, and
//! again and again with the same one, as when a page changes.

use lean_layout::{layout_document, NoImages, Size};
use lean_paint::FontContext;
use lean_style::{compute_styles, StyleContext};
use std::time::Instant;

fn main() {
    let file = std::env::args().nth(1).expect("a page");
    let html = std::fs::read(file).expect("a page");
    let doc = lean_dom::parse_html(&html, None);
    let view = Size::new(1000.0, 800.0);
    let styles = compute_styles(&doc, &StyleContext::new(view.width, view.height));
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
    let held = || lean_sys::memory().footprint_bytes.unwrap_or(0) / 1024;
    let mut contexts = Vec::new();
    for i in 0..4 {
        let before = held();
        let t = Instant::now();
        let fonts = FontContext::new();
        let new = ms(t);
        let t = Instant::now();
        let first = layout_document(&doc, &styles, &fonts, &NoImages, view);
        let cold = ms(t);
        let mut warm = f64::INFINITY;
        for _ in 0..100 {
            let t = Instant::now();
            drop(layout_document(&doc, &styles, &fonts, &NoImages, view));
            warm = warm.min(ms(t));
        }
        println!(
            "context {i}: new {new:.2} ms, first layout {cold:.2} ms, then {warm:.2} ms, {} KB more, {:?}",
            held().saturating_sub(before),
            fonts.memory_usage(),
        );
        contexts.push((fonts, first));
    }
    let before = held();
    let freed: usize = contexts.iter().map(|c| c.0.purge()).sum();
    println!(
        "purge: {} KB of {before} KB less, {} KB said",
        before.saturating_sub(held()),
        freed / 1024
    );
}
