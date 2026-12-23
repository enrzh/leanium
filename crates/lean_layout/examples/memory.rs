//! What styles, layout and display lists hold, and what stays in the process
//! when they are dropped.
//!
//! - `memory parts <page>`: bytes of each part, per element, and the footprint
//!   while it is alive and after it is dropped
//! - `memory peak <page>`: the highest footprint of loading a page
//! - `memory cycles <n> <page>...`: loads and drops the pages in turn
//! - `memory churn <n>`: edits one page n times
//! - `memory time <page>`: best and median time of styles and of layout
//! - `memory first <page>`: times of the first load in this process
//!
//! A page is `paragraphs`, `cards`, `inline`, `siblings`, `table`, or a
//! directory with `page.html` and its sheets as `0.css`, `1.css`, ...

use std::cell::Cell;
use std::path::Path;
use std::time::Instant;

use lean_dom::Document;
use lean_layout::{layout_document, Change, NoImages, Rect, Size};
use lean_paint::FontContext;
use lean_style::{collect_sheets, compute_styles_with, LoadedCss, StyleChange, StyleContext};

const VIEW: Size = Size::new(1280.0, 800.0);

fn footprint() -> i64 {
    let m = lean_sys::memory();
    m.footprint_bytes.unwrap_or(m.resident_bytes) as i64
}

struct Page {
    html: Vec<u8>,
    sheets: Vec<String>,
}

fn page(name: &str) -> Page {
    let words = "the web is a system of documents linked by addresses that many people write";
    let words: Vec<&str> = words.split(' ').collect();
    let mut html = String::from("<!DOCTYPE html><title>x</title><body>");
    match name {
        "paragraphs" => {
            for i in 0..100_000 {
                html += &format!("<p>Paragraph number {i} has a few words in it.</p>\n");
            }
        }
        "cards" => {
            html += "<style>.grid{display:flex;flex-wrap:wrap;gap:12px}\
                .card{width:240px;padding:12px;border:1px solid #ccc;border-radius:8px;box-shadow:0 1px 3px #0003}\
                .card h3{margin:0 0 6px;font:600 16px sans-serif}.card p{margin:0;color:#555}\
                .tag{display:inline-block;padding:2px 6px;background:#eef;border-radius:4px}</style>\
                <div class=grid>";
            for i in 0..10_000 {
                let w = |k: usize| words[(i * 7 + k * 3) % words.len()];
                html += &format!(
                    "<div class=card><h3>Card {i} {}</h3><p>{} {} {} {} <a href=#>{}</a></p>\
                     <span class=tag>{}</span> <span class=tag>{}</span></div>\n",
                    w(0),
                    w(1),
                    w(2),
                    w(3),
                    w(4),
                    w(5),
                    w(6),
                    w(7)
                );
            }
        }
        "inline" => {
            for i in 0..50_000 {
                html += &format!(
                    "<div style='width:{}px;color:#{:06x}'>x</div>",
                    i % 977,
                    i * 331
                );
            }
        }
        "siblings" => {
            html += "<style>p:nth-child(3n+1){color:red}p:nth-last-child(2n){margin:1px}p+p{padding:1px}\
                p:first-child{color:blue}</style>";
            html += &"<p>x</p>".repeat(100_000);
        }
        "table" => {
            html += "<table>";
            for i in 0..10_000 {
                html += &format!("<tr><td>{i}<td>two words<td>3<td><a href=#>link</a>");
            }
        }
        dir => {
            let dir = Path::new(dir);
            let sheets = (0..).map_while(|i| std::fs::read(dir.join(format!("{i}.css"))).ok());
            return Page {
                sheets: sheets
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .collect(),
                html: std::fs::read(dir.join("page.html")).expect("page.html"),
            };
        }
    }
    Page {
        html: html.into_bytes(),
        sheets: Vec::new(),
    }
}

/// Runs `f` with a context whose loader hands out the page's sheets in order.
fn with_context<R>(p: &Page, f: impl FnOnce(&StyleContext) -> R) -> R {
    let next = Cell::new(0);
    let load = |_: &str| {
        let i = next.replace(next.get() + 1);
        p.sheets.get(i).map(|text| LoadedCss {
            text: text.clone(),
            final_url: None,
        })
    };
    let cx = StyleContext::new(VIEW.width, VIEW.height)
        .with_base_url("https://example.test/")
        .with_loader(&load);
    f(&cx)
}

fn elements(d: &Document) -> usize {
    d.descendants(d.root()).filter(|&n| d.is_element(n)).count()
}

/// What every process needs once: fonts, the built-in sheet.
fn warm(fonts: &FontContext) {
    let doc = lean_dom::parse_html(
        b"<p>a <b>b</b> <i>c</i> <code>d</code><h3 style='font-family:sans-serif'>e</h3>",
        None,
    );
    let cx = StyleContext::new(VIEW.width, VIEW.height);
    let sheets = collect_sheets(&doc, &cx);
    let styles = compute_styles_with(&doc, &cx, &sheets);
    let page = layout_document(&doc, &styles, fonts, &NoImages, VIEW);
    page.display_list(fonts, Rect::new(0.0, 0.0, 1280.0, 800.0));
}

fn mb(b: i64) -> f64 {
    b as f64 / 1048576.0
}

fn parts(p: &Page, fonts: &FontContext) {
    let doc = lean_dom::parse_html(&p.html, None);
    let n = elements(&doc);
    with_context(p, |cx| {
        let sheets = collect_sheets(&doc, cx);
        let base = footprint();
        let styles = compute_styles_with(&doc, cx, &sheets);
        let with_styles = footprint() - base;
        let m = styles.memory_usage();
        let page = layout_document(&doc, &styles, fonts, &NoImages, VIEW);
        let with_layout = footprint() - base;
        let screen = Rect::new(0.0, page.content_size().height / 2.0, 1280.0, 800.0);
        let list = page.display_list(fonts, screen);
        let all = page.display_list(
            fonts,
            Rect::new(0.0, 0.0, 1280.0, page.content_size().height),
        );
        println!(
            "{n} elements; {} styles, {} groups",
            m.distinct_styles, m.distinct_groups
        );
        let part = |name: &str, bytes: usize| {
            println!(
                "  {name:<28} {:>10.1} KB {:>8.2} B/element",
                bytes as f64 / 1024.0,
                bytes as f64 / n as f64
            );
        };
        part("style: index", m.index_bytes);
        part("style: records", m.style_bytes);
        part("style: groups", m.group_bytes);
        part("style: custom properties", m.custom_bytes);
        part("style: other", m.other_bytes);
        part("layout", page.memory_usage());
        println!("    {:?}", page.stats());
        part("display list, screen", list.memory_usage());
        part("display list, page", all.memory_usage());
        drop((list, all));
        let lists = footprint() - base;
        drop(page);
        let no_layout = footprint() - base;
        drop(styles);
        let nothing = footprint() - base;
        lean_sys::release_free_memory();
        println!(
            "  footprint: styles {:+.2} MB, layout {:+.2}, lists dropped {:+.2}, layout dropped {:+.2}, \
             styles dropped {:+.2}, after release {:+.2}",
            mb(with_styles), mb(with_layout), mb(lists), mb(no_layout), mb(nothing),
            mb(footprint() - base)
        );
    });
}

/// Loads a page as a tab does and drops everything.
fn load(p: &Page, fonts: &FontContext) {
    let doc = lean_dom::parse_html(&p.html, None);
    with_context(p, |cx| {
        let sheets = collect_sheets(&doc, cx);
        let styles = compute_styles_with(&doc, cx, &sheets);
        let page = layout_document(&doc, &styles, fonts, &NoImages, VIEW);
        page.display_list(fonts, Rect::new(0.0, 0.0, 1280.0, 1600.0));
    });
}

fn churn(rounds: usize, fonts: &FontContext) {
    let p = page("cards");
    let mut doc = lean_dom::parse_html(&p.html, None);
    let cx = StyleContext::new(VIEW.width, VIEW.height);
    let sheets = collect_sheets(&doc, &cx);
    let mut styles = compute_styles_with(&doc, &cx, &sheets);
    let mut page = layout_document(&doc, &styles, fonts, &NoImages, VIEW);
    let all: Vec<_> = doc
        .descendants(doc.root())
        .filter(|n| doc.is_element(*n))
        .collect();
    let base = footprint();
    // The same few elements over and over, so that the page stays as it is.
    let mut added = std::collections::VecDeque::new();
    for i in 0..=rounds {
        let node = all[(i % 299 * 7919 + 20) % all.len()];
        let mut changes = Vec::new();
        match (i % 3, doc.first_child(node).filter(|c| doc.is_text(*c))) {
            (0, Some(text)) => {
                doc.set_text(text, &format!("Changed {i}{}", " more".repeat(i % 5)))
                    .expect("text");
                changes.push(StyleChange::text(text));
            }
            (1, _) => {
                let new = doc.create_element("b");
                doc.append_child(node, new).expect("append");
                changes.push(StyleChange::inserted(new));
                added.push_back(new);
                if added.len() > 100 {
                    let old = added.pop_front().expect("many");
                    changes.extend(StyleChange::removed(&doc, old));
                    doc.remove(old).expect("attached");
                }
            }
            _ => {
                changes.push(StyleChange::attribute(&doc, node, "style"));
                doc.set_attr(node, "style", &format!("color:#{:06x}", i * 77 % 0xFF_FFFF))
                    .expect("element");
            }
        }
        let done = styles.restyle(&doc, &cx, &sheets, &changes);
        page.update(
            &doc,
            &styles,
            fonts,
            &NoImages,
            &Change::list(&changes, &done),
        );
        if i % (rounds / 10).max(1) == 0 {
            println!(
                "{i}: layout {} KB, styles {} KB, footprint {:+.2} MB",
                page.memory_usage() / 1024,
                styles.memory_usage().total() / 1024,
                mb(footprint() - base)
            );
        }
    }
}

fn time(p: &Page, fonts: &FontContext) {
    let doc = lean_dom::parse_html(&p.html, None);
    with_context(p, |cx| {
        let sheets = collect_sheets(&doc, cx);
        let sorted = |f: &mut dyn FnMut()| {
            let mut t: Vec<_> = (0..15)
                .map(|_| {
                    let s = Instant::now();
                    f();
                    s.elapsed().as_secs_f64() * 1e3
                })
                .collect();
            t.sort_by(f64::total_cmp);
            format!("{:.2} ms (median {:.2})", t[0], t[7])
        };
        let styles = compute_styles_with(&doc, cx, &sheets);
        let one = StyleContext {
            threads: 1,
            ..cx.clone()
        };
        println!(
            "  styles, 1 thread {}",
            sorted(&mut || drop(compute_styles_with(&doc, &one, &sheets)))
        );
        println!(
            "  styles           {}",
            sorted(&mut || drop(compute_styles_with(&doc, cx, &sheets)))
        );
        println!(
            "  layout           {}",
            sorted(&mut || drop(layout_document(&doc, &styles, fonts, &NoImages, VIEW)))
        );
    });
}

fn first(p: &Page, fonts: &FontContext) {
    let doc = lean_dom::parse_html(&p.html, None);
    with_context(p, |cx| {
        let sheets = collect_sheets(&doc, cx);
        let start = Instant::now();
        let styles = compute_styles_with(&doc, cx, &sheets);
        let styled = start.elapsed();
        let page = layout_document(&doc, &styles, fonts, &NoImages, VIEW);
        let laid = start.elapsed() - styled;
        drop((page, styles));
        let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
        println!(
            "styles {:.2} ms, layout {:.2} ms, both with drop {:.2} ms",
            ms(styled),
            ms(laid),
            ms(start.elapsed())
        );
    });
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let fonts = FontContext::new();
    warm(&fonts);
    match args[..] {
        ["parts", name] => parts(&page(name), &fonts),
        ["first", name] => first(&page(name), &fonts),
        ["time", name] => time(&page(name), &fonts),
        ["peak", name] => {
            let p = page(name);
            let base = footprint();
            load(&p, &fonts);
            let left = footprint() - base;
            let peak = lean_sys::peak_footprint_bytes().unwrap_or(0) as i64 - base;
            lean_sys::release_free_memory();
            println!(
                "{name}: peak {:.2} MB over the start, left {:+.2} MB, after release {:+.2} MB",
                mb(peak),
                mb(left),
                mb(footprint() - base)
            );
        }
        ["cycles", n, ref names @ ..] => {
            let pages: Vec<Page> = names.iter().map(|n| page(n)).collect();
            let base = footprint();
            for i in 0..n.parse().expect("number") {
                load(&pages[i % pages.len()], &fonts);
                print!("{:+.2} ", mb(footprint() - base));
            }
            lean_sys::release_free_memory();
            println!("MB, after release {:+.2}", mb(footprint() - base));
        }
        ["churn", n] => churn(n.parse().expect("number"), &fonts),
        _ => {
            eprintln!("usage: memory parts|peak|time|first <page>, cycles <n> <page>..., churn <n>")
        }
    }
}
