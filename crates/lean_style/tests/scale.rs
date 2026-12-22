//! Sharing, memory and running time on large documents.

use std::time::Instant;

use lean_dom::{parse_html, Document};
use lean_style::{compute_styles, StyleContext};

fn cx() -> StyleContext<'static> {
    StyleContext::new(1280.0, 720.0)
}

#[test]
fn siblings_share_one_style() {
    let mut html = String::from(
        "<!doctype html><style>.x { color: red; margin: 1em } p { padding: 2px }</style>",
    );
    for i in 0..10_000 {
        // Different inline text with an equal result is shared as well.
        let extra = ["", " style='top:0'", " style='top: 0px'"][i % 3];
        html.push_str(&format!("<p class=x{extra}>t"));
    }
    let doc = parse_html(html.as_bytes(), None);
    let map = compute_styles(&doc, &cx());
    let m = map.memory_usage();
    println!("10k siblings: {m:?}");
    // html, body, head+style, p, p with `top`
    assert!(m.distinct_styles <= 6, "{m:?}");
    assert_eq!(m.elements, 10_004);
    let first: Vec<_> = doc
        .descendants(doc.root())
        .filter(|&n| doc.tag_name(n) == Some("p"))
        .collect();
    assert!(std::rc::Rc::ptr_eq(
        map.get(first[0]).unwrap(),
        map.get(first[3]).unwrap()
    ));
    assert_eq!(map.style_index(first[1]), map.style_index(first[2]));
}

#[test]
fn nested_equal_elements_share() {
    let doc = parse_html("<div>".repeat(400).as_bytes(), None);
    let m = compute_styles(&doc, &cx()).memory_usage();
    assert!(m.distinct_styles <= 4, "{m:?}");
}

/// Nested lists, tables and paragraphs with ~200 rules of varied shape.
fn generated(elements: usize) -> Document {
    let mut css = String::from("<!doctype html><style>:root{--accent:#36c;--gap:4px}");
    for i in 0..50 {
        css.push_str(&format!(
            ".c{i}{{color:rgb({i},0,0);padding:{}px var(--gap)}}",
            i % 7
        ));
        css.push_str(&format!(
            "#root .c{i} > a{{margin-left:{}em;color:var(--accent)}}",
            i % 5
        ));
        css.push_str(&format!(
            "ul li.c{i}:nth-child(2n+1) span{{font-size:{}%}}",
            90 + i % 20
        ));
        css.push_str(&format!(
            "div.k{} .c{i}:hover, .c{i}:not(.c1):last-child{{border:1px solid}}",
            i % 9
        ));
    }
    css.push_str("</style><body><div id=root>");
    let mut html = css;
    let mut n = 0;
    while n < elements {
        let c = n / 10 % 50;
        html.push_str(&format!(
            "<div class='k{} box'><ul><li class=c{c}><span>a</span><a href=#>b</a><li class='c{} item'><span>c</span>\
             <i>d</i></ul><p class=c{c}>text <b>bold</b></p></div>",
            n % 9,
            (c + 1) % 50,
        ));
        n += 10;
    }
    parse_html(html.as_bytes(), Some("utf-8"))
}

fn timed(doc: &Document) -> (f64, lean_style::StyleMap) {
    let start = Instant::now();
    let map = compute_styles(doc, &cx());
    (start.elapsed().as_secs_f64() * 1000.0, map)
}

#[test]
fn styling_is_linear() {
    let small = generated(25_000);
    let large = generated(100_000);
    let best = |d: &Document| (0..3).map(|_| timed(d).0).fold(f64::INFINITY, f64::min);
    let (a, b) = (best(&small), best(&large));
    let m = timed(&large).1.memory_usage();
    println!("{} elements: {b:.1} ms (25k: {a:.1} ms)", m.elements);
    println!(
        "{m:?} total {} bytes, {:.2} per element",
        m.total(),
        m.total() as f64 / m.elements as f64
    );
    assert!(m.elements >= 100_000);
    assert!(b < a * 8.0 + 20.0, "4x the elements took {a} -> {b} ms");
    assert!(m.distinct_styles < 2000, "{m:?}");
    assert!(m.total() < 2 << 20, "{m:?}");
}

#[test]
fn many_siblings_with_structural_selectors() {
    let mut html = String::from(
        "<!doctype html><style>li:nth-child(3n){color:red} li:nth-last-child(2){color:blue} li:first-of-type{top:0}\
         li:last-child{left:0} li:has(b){right:0}</style><ul>",
    );
    // In debug builds `selectors` recomputes every index to check its cache.
    let n = if cfg!(debug_assertions) {
        2_000
    } else {
        100_000
    };
    html.push_str(&"<li>x".repeat(n));
    let doc = parse_html(html.as_bytes(), None);
    let (ms, map) = timed(&doc);
    println!("{n} siblings with structural selectors: {ms:.1} ms");
    assert!(ms < 5_000.0);
    assert!(map.memory_usage().distinct_styles < 12);
}

#[test]
fn deep_trees_do_not_overflow() {
    let mut doc = parse_html(
        b"<style>div div .x, div:has(p) { color: red } div { --a: 1; font-size: 101%; width: 1em }</style>",
        None,
    );
    let mut parent = doc.document_element().unwrap();
    let n = 20_000;
    for _ in 0..n {
        let d = doc.create_element("div");
        doc.append_child(parent, d).unwrap();
        parent = d;
    }
    let (ms, map) = timed(&doc);
    println!("depth {n}: {ms:.1} ms");
    let s = map.get(parent).unwrap();
    assert!(s.text.font_size.is_finite());
    assert_eq!(s.custom_property("--a"), Some("1"));
}

#[test]
fn all_different_inline_styles() {
    let n = 50_000;
    let mut html = String::from("<!doctype html>");
    for i in 0..n {
        html.push_str(&format!("<b style='left:{i}px'></b>"));
    }
    let doc = parse_html(html.as_bytes(), None);
    let (ms, map) = timed(&doc);
    let m = map.memory_usage();
    println!("{n} unique inline styles: {ms:.1} ms, {} bytes", m.total());
    // Only the box group differs.
    assert!(m.distinct_groups < n + 20);
}
