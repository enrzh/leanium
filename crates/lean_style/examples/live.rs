//! Styles a saved page and waits for a line of input, for tools that count
//! live memory: `(sleep 9) | target/release/examples/live PAGE & heap live`

use lean_style::{collect_sheets, compute_styles_with, StyleContext};

fn main() {
    let page = std::fs::read(std::env::args().nth(1).expect("a page")).expect("a file");
    let doc = lean_dom::parse_html(&page, None);
    let cx = StyleContext::new(1280.0, 720.0);
    let sheets = collect_sheets(&doc, &cx);
    let map = compute_styles_with(&doc, &cx, &sheets);
    println!(
        "{:?} total {}",
        map.memory_usage(),
        map.memory_usage().total()
    );
    let _ = std::io::stdin().read_line(&mut String::new());
    drop((map, sheets));
}
