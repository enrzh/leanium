//! Time and memory must grow in step with the document.

use std::time::{Duration, Instant};

use lean_layout::{layout_document, LayoutResult, NoImages, Rect, Size};
use lean_paint::FontContext;

fn layout(html: &str, fonts: &FontContext) -> (LayoutResult, Duration) {
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    let styles = lean_style::compute_styles(&doc, &lean_style::StyleContext::new(1000.0, 800.0));
    let start = Instant::now();
    let page = layout_document(&doc, &styles, fonts, &NoImages, Size::new(1000.0, 800.0));
    (page, start.elapsed())
}

/// Compares a document with one four times as long.
fn assert_linear(name: &str, make: impl Fn(usize) -> String, n: usize) {
    let fonts = FontContext::new();
    layout(&make(100), &fonts);
    let best = |n| {
        let html = make(n);
        (0..3).map(|_| layout(&html, &fonts).1).min().unwrap()
    };
    let (small, large) = (best(n), best(4 * n));
    println!("{name}: {n} in {small:?}, {} in {large:?}", 4 * n);
    let limit = small.max(Duration::from_millis(5)) * 10;
    assert!(large < limit, "{name}: {small:?} then {large:?}");
}

#[test]
fn hundred_thousand_paragraphs() {
    let mut html = String::from("<!DOCTYPE html><body>");
    for i in 0..100_000 {
        html.push_str(&format!(
            "<p>Paragraph number {i} has a few words in it.</p>\n"
        ));
    }
    let fonts = FontContext::new();
    let (page, time) = layout(&html, &fonts);
    let stats = page.stats();
    let bytes = page.memory_usage();
    let start = Instant::now();
    let middle = page.content_size().height / 2.0;
    let list = page.display_list(&fonts, Rect::new(0.0, middle, 1000.0, 800.0));
    println!(
        "100k paragraphs: layout {time:?}, {:.1} MB ({} bytes per paragraph), {stats:?}, screenful {:?}",
        bytes as f64 / 1e6,
        bytes / 100_000,
        start.elapsed(),
    );
    assert_eq!(stats.lines, 100_000);
    assert_eq!(list.text_runs().len() / 10, 2);
    // Two boxes, a line, a fragment and the text, plus the text cache.
    assert!(bytes < 32_000_000, "{bytes}");
}

#[test]
fn growth_is_linear() {
    assert_linear("paragraphs", |n| "<p>some words</p>".repeat(n), 10_000);
    assert_linear(
        "one long text",
        |n| "many words in one line ".repeat(n),
        5_000,
    );
    assert_linear("spans", |n| "<b>a</b> <i>b</i> ".repeat(n), 5_000);
    assert_linear(
        "unbreakable",
        |n| {
            format!(
                "<p style='overflow-wrap:anywhere;width:min-content'>{}",
                "xyz".repeat(n)
            )
        },
        10_000,
    );
    assert_linear(
        "table rows",
        |n| format!("<table>{}</table>", "<tr><td>a<td>b".repeat(n)),
        5_000,
    );
    assert_linear(
        "floats",
        |n| "<i style='float:left;width:90px;height:9px'></i>".repeat(n),
        5_000,
    );
    assert_linear(
        "flex items",
        |n| {
            format!(
                "<div style='display:flex;flex-wrap:wrap'>{}</div>",
                "<p>word</p>".repeat(n)
            )
        },
        3_000,
    );
    assert_linear(
        "layers",
        |n| "<p style='position:relative'>word</p>".repeat(n),
        5_000,
    );
}

/// Scripts and style sheets leave many elements behind that have nothing in
/// them. Each one has a place, which is a box and nothing else.
#[test]
fn empty_elements_are_small() {
    const N: usize = 100_000;
    let fonts = FontContext::new();
    let make = |empty: &str| format!("<p>{}x</p>", empty.repeat(50)).repeat(N / 50);
    let (without, _) = layout(&make(""), &fonts);
    let (with, time) = layout(&make("<b></b>"), &fonts);
    let each = with.memory_usage().saturating_sub(without.memory_usage()) / N;
    println!("{N} empty elements: {time:?}, {each} bytes each");
    assert_eq!(with.stats().lines, without.stats().lines);
    assert!(each <= 64, "{each}");
    assert_linear("empty elements", make_empty, 20_000);
}

fn make_empty(n: usize) -> String {
    "<b></b>".repeat(n)
}
