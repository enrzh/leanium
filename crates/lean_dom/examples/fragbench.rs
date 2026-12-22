//! Time of `Document::parse_fragment` as the `innerHTML` setter uses it: the
//! new nodes replace the old children of an element, which are freed.
//!
//! `fragbench [rounds]`; prints the best and the median time per call.
use lean_dom::{Document, NodeId};
use std::time::Instant;

/// The markup of the `innerHTML` benchmark of `lean_js`.
fn table_rows() -> String {
    (0..1000)
        .map(|i| format!("<tr class=\"r\"><td>{i}</td><td>name {i}</td><td><a href=\"#{i}\">link</a></td></tr>"))
        .collect()
}

fn cards() -> String {
    (0..500)
        .map(|i| {
            format!(
                "<div class=\"card item-{}\" data-key=\"k{i}\">\n  <h3>Title {i} &amp; more</h3>\n  <p>Some text, <b>bold</b> and <a href=\"/i/{i}?a=1&b=2\" class=\"link\">a link</a>.</p>\n  <img src=\"/img/{i}.png\" alt=\"\">\n  <ul><li>one</li><li>two</li></ul>\n</div>\n",
                i % 10
            )
        })
        .collect()
}

fn icons() -> String {
    (0..500)
        .map(|i| {
            format!("<button type=\"button\" class=\"btn\"><svg viewBox=\"0 0 24 24\" width=\"24\"><path d=\"M{i} 3l4 4z\"/></svg><span>{i}</span></button>")
        })
        .collect()
}

fn replace(doc: &mut Document, host: NodeId, html: &str) {
    while let Some(c) = doc.first_child(host) {
        doc.remove(c).unwrap();
    }
    for n in doc.parse_fragment(host, html) {
        doc.append_child(host, n).unwrap();
    }
}

fn main() {
    let rounds: usize = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(100);
    let cases: Vec<(&str, &str, String, usize)> = vec![
        ("table rows, 1000", "tbody", table_rows(), 1),
        ("cards, 500", "div", cards(), 1),
        ("buttons with icons, 500", "div", icons(), 1),
        ("misnested, 2000", "div", "<b><i>x</b></i>".repeat(2000), 1),
        ("simple and odd at the end", "div", cards() + "<b><i>x</b></i>", 1),
        ("small: span", "div", "<span>hello</span>".into(), 1000),
        ("small: item", "ul", "<li class=\"item\"><a href=\"/x\">Item</a></li>".into(), 1000),
        ("small: text &amp;", "div", "Fish &amp; chips".into(), 1000),
        ("small: card", "div", "<div class=\"card\"><h3>Title</h3><p>Some text, <b>bold</b> and more.</p><img src=\"/a.png\" alt=\"\"></div>".into(), 1000),
        ("small: icon", "div", "<svg viewBox=\"0 0 24 24\" width=\"24\"><path d=\"M4 3l4 4z\"/></svg>".into(), 1000),
        ("small: template", "template", "<div class=\"row\"><!--?--> <span></span></div>".into(), 1000),
        ("small: misnested", "div", "<b><i>x</b></i>".into(), 1000),
    ];
    for (name, tag, html, calls) in cases {
        let mut doc = Document::new();
        let host = doc.create_element(tag);
        doc.append_child(doc.root(), host).unwrap();
        replace(&mut doc, host, &html);
        let nodes = doc.node_count() - 2;
        let mut times: Vec<f64> = (0..rounds)
            .map(|_| {
                let start = Instant::now();
                for _ in 0..calls {
                    replace(&mut doc, host, &html);
                }
                start.elapsed().as_secs_f64() * 1e6 / calls as f64
            })
            .collect();
        times.sort_by(f64::total_cmp);
        println!(
            "{name:26} {:6} bytes {nodes:5} nodes: best {:9.3} us, median {:9.3} us",
            html.len(),
            times[0],
            times[times.len() / 2]
        );
    }
}
