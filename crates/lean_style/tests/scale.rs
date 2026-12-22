//! Sharing, memory and running time on large documents.

use std::time::Instant;

use lean_dom::{parse_html, Document};
use lean_style::*;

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

fn best(mut f: impl FnMut()) -> f64 {
    let run = |_| {
        let start = Instant::now();
        f();
        start.elapsed().as_secs_f64() * 1000.0
    };
    let runs = if cfg!(debug_assertions) { 1 } else { 9 };
    (0..runs).map(run).fold(f64::INFINITY, f64::min)
}

#[test]
fn threads_give_the_same_map() {
    let doc = generated(100_000);
    let base = cx();
    let sheets = collect_sheets(&doc, &base);
    let with = |threads| StyleContext { threads, ..cx() };
    let one = compute_styles_with(&doc, &with(1), &sheets);
    for threads in [1, 2, 4, 8, 0] {
        let cx = with(threads);
        let ms = best(|| drop(compute_styles_with(&doc, &cx, &sheets)));
        let map = compute_styles_with(&doc, &cx, &sheets);
        let m = map.memory_usage();
        println!("threads {threads}: {ms:.2} ms, {} bytes kept", m.total());
        assert_eq!(m.distinct_styles, one.memory_usage().distinct_styles);
        for n in doc.descendants(doc.root()) {
            assert_eq!(map.get(n), one.get(n));
        }
    }
}

#[test]
fn toggling_a_class_is_cheap() {
    let mut doc = generated(100_000);
    let cx = cx();
    let sheets = collect_sheets(&doc, &cx);
    let mut map = compute_styles_with(&doc, &cx, &sheets);
    println!("before: {} bytes", map.memory_usage().total());
    let start = Instant::now();
    map.restyle(&doc, &cx, &sheets, &[]);
    println!(
        "first call: {:.3} ms",
        start.elapsed().as_secs_f64() * 1000.0
    );
    let nodes: Vec<_> = doc.descendants(doc.root()).collect();
    let middle = &nodes[nodes.len() / 2..];
    let find = |tag| {
        let mut all = middle.iter().copied();
        all.find(|&n| doc.tag_name(n) == Some(tag)).unwrap()
    };
    let targets = [
        ("p", find("p")),
        ("li", find("li")),
        ("div", find("div")),
        ("body", {
            nodes
                .iter()
                .copied()
                .find(|&n| doc.tag_name(n) == Some("body"))
                .unwrap()
        }),
    ];
    for (tag, node) in targets {
        let old = doc.attr_by_name(node, "class").unwrap_or("").to_owned();
        let mut times = Vec::new();
        let mut last = RestyleResult::default();
        for i in 0..if cfg!(debug_assertions) { 4 } else { 200 } {
            let change = StyleChange::attribute(&doc, node, "class");
            let class = if i % 2 == 0 { "c7 k3" } else { &old };
            doc.set_attr(node, "class", class).unwrap();
            let start = Instant::now();
            last = map.restyle(&doc, &cx, &sheets, &[change]);
            times.push(start.elapsed().as_secs_f64() * 1e6);
        }
        times.sort_by(f64::total_cmp);
        println!(
            "class on <{tag}>: median {:.1} us, max {:.1} us, {} matched, {} changed",
            times[times.len() / 2],
            times[times.len() - 1],
            last.restyled,
            last.changed.len()
        );
        // For `body` it may be done with several threads.
        assert!(!last.full || tag == "body");
        if !cfg!(debug_assertions) && tag != "body" {
            assert!(
                times[times.len() / 2] < 1000.0,
                "{tag}: {} us",
                times[times.len() / 2]
            );
        }
    }
    let m = map.memory_usage();
    println!("after: {m:?} total {}", m.total());
    let fresh = compute_styles_with(&doc, &cx, &sheets);
    for &n in &nodes {
        assert_eq!(map.get(n), fresh.get(n));
    }
    map.release_caches();
    println!("caches released: {} bytes", map.memory_usage().total());
    assert_eq!(map.memory_usage().cache_bytes, 0);
}

/// Run alone with `STYLE_THREADS` set to compare the peak memory of a process.
#[test]
#[ignore]
fn one_run_for_peak_memory() {
    let threads = std::env::var("STYLE_THREADS").map_or(0, |v| v.parse().unwrap());
    let doc = generated(100_000);
    let map = compute_styles(&doc, &StyleContext { threads, ..cx() });
    assert!(map.element_count() >= 100_000);
}
