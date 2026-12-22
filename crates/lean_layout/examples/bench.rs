//! Timings of layout and display list recording:
//! `cargo run --release -p lean_layout --example bench [name] [rounds]`

use std::time::{Duration, Instant};

use lean_layout::{layout_document, LayoutResult, NoImages, Rect, Size};
use lean_paint::FontContext;
use lean_style::{compute_styles, StyleContext, StyleMap};

const VIEW: Size = Size::new(1000.0, 800.0);

const WORDS: &str = "the web is a system of documents and other resources linked by \
    addresses that a browser fetches parses styles lays out and paints on screen while the \
    reader scrolls through pages of text pictures and tables written by many people";

fn paragraphs(n: usize) -> String {
    let mut html = String::from("<!DOCTYPE html><body>");
    for i in 0..n {
        html += &format!("<p>Paragraph number {i} has a few words in it.</p>\n");
    }
    html
}

fn article(n: usize) -> String {
    let words: Vec<&str> = WORDS.split_whitespace().collect();
    let mut html = String::from("<!DOCTYPE html><body style='font-family:sans-serif'>");
    let mut at = 7;
    for i in 0..n {
        html += "<p>";
        for k in 0..80 {
            at = (at * 31 + 17 + i + k) % 7919;
            let w = words[at % words.len()];
            match at % 23 {
                0 => html += &format!("<a href='#{k}'>{w}</a> "),
                1 => html += &format!("<b>{w}</b>, "),
                _ => html += &format!("{w} "),
            }
        }
        html += "</p>\n";
    }
    html
}

fn best<T>(rounds: usize, mut f: impl FnMut() -> T) -> (Duration, T) {
    let mut run = || {
        let t = Instant::now();
        let out = f();
        (t.elapsed(), out)
    };
    let mut all = run();
    for _ in 1..rounds {
        let next = run();
        if next.0 < all.0 {
            all = next;
        }
    }
    all
}

fn measure(name: &str, html: &str, rounds: usize) {
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    let styles: StyleMap = compute_styles(&doc, &StyleContext::new(VIEW.width, VIEW.height));
    let fonts = FontContext::new();
    let (time, page): (_, LayoutResult) = best(rounds, || {
        layout_document(&doc, &styles, &fonts, &NoImages, VIEW)
    });
    let middle = page.content_size().height / 2.0;
    let screen = Rect::new(0.0, middle, VIEW.width, VIEW.height);
    let (paint, list) = best(rounds * 4, || page.display_list(&fonts, screen));
    println!(
        "{name}: layout {time:?}, screenful {paint:?} ({} commands), {} KB, {:?}",
        list.commands().len(),
        page.memory_usage() / 1024,
        page.stats(),
    );
}

fn main() {
    let only = std::env::args().nth(1).filter(|n| n != "all");
    let rounds = std::env::args().nth(2).and_then(|n| n.parse().ok());
    let rounds = rounds.unwrap_or(5);
    type Case = (&'static str, fn() -> String);
    let cases: [Case; 6] = [
        ("paragraphs", || paragraphs(100_000)),
        ("same text", || {
            "<p>The same few words again.</p>\n".repeat(100_000)
        }),
        ("article", || article(5_000)),
        ("table", || {
            let row = "<tr><td>one<td>two words<td>3<td><a href=#>link</a>";
            format!("<table>{}</table>", row.repeat(10_000))
        }),
        ("flex", || {
            let row = "<div style='display:flex;gap:8px'><b>name</b><p>some text</p><i>x</i></div>";
            row.repeat(5_000)
        }),
        ("positioned", || {
            "<p style='position:relative'>word</p>".repeat(50_000)
        }),
    ];
    for (name, make) in cases {
        if only.as_ref().is_none_or(|o| name.starts_with(o.as_str())) {
            measure(name, &make(), rounds);
        }
    }
}
