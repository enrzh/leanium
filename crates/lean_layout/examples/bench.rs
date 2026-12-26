//! Timings of layout and display list recording:
//! `cargo run --release -p lean_layout --example bench [name or file] [rounds]`
//!
//! With a class or an element after that it times small changes to one of
//! them in the file.

use std::time::{Duration, Instant};

use lean_dom::{Document, NodeId};
use lean_layout::{layout_document, Change, LayoutResult, NoImages, Rect, Size, Updated};
use lean_paint::FontContext;
use lean_style::{
    collect_sheets, compute_styles, compute_styles_with, StyleChange, StyleContext, StyleMap,
};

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

/// Edits a paragraph in the middle of a long page, again and again. Prints
/// the time of the restyle, of the layout update and of painting a screenful.
/// Small changes to the element with this name or class in the middle of a
/// page.
fn updates(html: &str, what: &str, rounds: usize) {
    let fonts = FontContext::new();
    let cx = StyleContext::new(VIEW.width, VIEW.height);
    type Edit = fn(&mut Document, NodeId, usize) -> Vec<StyleChange>;
    let text: Edit = |doc, p, i| {
        let is_text = |n: &NodeId| doc.text(*n).is_some_and(|t| !t.trim().is_empty());
        let node = doc.descendants(p).find(is_text).expect("text");
        let more = " and more".repeat(i % 2 * 20);
        doc.set_text(node, &format!("Changed {i} times{more}"))
            .expect("text");
        vec![StyleChange::text(node)]
    };
    let word: Edit = |doc, p, i| {
        let is_text = |n: &NodeId| doc.text(*n).is_some_and(|t| !t.trim().is_empty());
        let node = doc.descendants(p).find(is_text).expect("text");
        doc.set_text(node, ["6", "9"][i % 2]).expect("text");
        vec![StyleChange::text(node)]
    };
    fn style(doc: &mut Document, p: NodeId, style: &str) -> Vec<StyleChange> {
        let change = StyleChange::attribute(doc, p, "style");
        doc.set_attr(p, "style", style).expect("element");
        vec![change]
    }
    let color: Edit = |doc, p, i| style(doc, p, ["color:red", "color:blue"][i % 2]);
    let width: Edit = |doc, p, i| style(doc, p, ["width:150px", "width:170px"][i % 2]);
    let around: Edit = |doc, p, i| {
        let parent = doc.parent(p).expect("parent");
        style(doc, parent, ["width:900px", "width:850px"][i % 2])
    };
    let insert: Edit = |doc, p, _| {
        let new = doc.clone_node(p, true);
        let parent = doc.parent(p).expect("parent");
        doc.insert_before(parent, new, Some(p)).expect("insert");
        vec![StyleChange::inserted(new)]
    };
    let remove: Edit = |doc, p, _| {
        let next = doc.next_sibling(p).expect("next");
        let change = StyleChange::removed(doc, next).expect("removed");
        doc.remove(next).expect("remove");
        vec![change]
    };
    let edits = [
        ("word", word),
        ("text", text),
        ("color", color),
        ("width", width),
        ("width around", around),
        ("insert", insert),
        ("remove", remove),
    ];
    let only = std::env::var("EDIT").ok();
    for (name, edit) in edits {
        if only.as_ref().is_some_and(|o| o != name) {
            continue;
        }
        let mut doc = lean_dom::parse_html(html.as_bytes(), None);
        let sheets = collect_sheets(&doc, &cx);
        let mut styles = compute_styles_with(&doc, &cx, &sheets);
        let mut page = layout_document(&doc, &styles, &fonts, &NoImages, VIEW);
        let all: Vec<NodeId> = doc
            .descendants(doc.root())
            .filter(|n| {
                doc.attr_by_name(*n, "class") == Some(what)
                    || doc.tag_name(*n).is_some_and(|t| t == what)
            })
            .collect();
        let p = all[all.len() / 2];
        let y = page.node_rect(p).expect("rect").y;
        let screen = Rect::new(0.0, y - 100.0, VIEW.width, VIEW.height);
        // The first one also builds the index.
        let mut times = Vec::new();
        let mut last = Updated::Nothing;
        for i in 0..rounds * 4 + 1 {
            let changes = edit(&mut doc, p, i);
            let t = Instant::now();
            let done = styles.restyle(&doc, &cx, &sheets, &changes);
            let restyle = t.elapsed();
            let list = Change::list(&changes, &done);
            let t = Instant::now();
            last = page.update(&doc, &styles, &fonts, &NoImages, &list);
            times.push((t.elapsed(), restyle));
        }
        let (paint, _) = best(rounds, || page.display_list(&fonts, screen));
        let first = times.remove(0);
        times.sort();
        let (typical, restyle) = times[times.len() / 2];
        println!(
            "{name}: update {typical:?} ({last:?}, first {:?}, restyle {restyle:?}), screenful {paint:?}, {} KB",
            first.0,
            page.memory_usage() / 1024,
        );
    }
}

fn main() {
    let only = std::env::args().nth(1).filter(|n| n != "all");
    let rounds = std::env::args().nth(2).and_then(|n| n.parse().ok());
    let rounds = rounds.unwrap_or(5);
    if let Some(html) = only.as_ref().and_then(|f| std::fs::read_to_string(f).ok()) {
        if let Some(what) = std::env::args().nth(3) {
            return updates(&html, &what, rounds);
        }
        return measure("page", &html, rounds);
    }
    type Case = (&'static str, fn() -> String);
    let cases: [Case; 7] = [
        ("paragraphs", || paragraphs(100_000)),
        ("same text", || {
            "<p>The same few words again.</p>\n".repeat(100_000)
        }),
        ("article", || article(5_000)),
        // Fonts that stand in for the first one.
        ("mixed", || {
            let line = "<p>The word \u{6f22}\u{5b57} and \u{4eee}\u{540d} in a line of words.</p>\n";
            line.repeat(50_000)
        }),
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
    if only
        .as_ref()
        .is_none_or(|o| "updates".starts_with(o.as_str()))
    {
        updates(&paragraphs(100_000), "p", rounds);
    }
}
