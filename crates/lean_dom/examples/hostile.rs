//! Parse times of hostile inputs of at most 2 MB each, as a document and as a
//! fragment.
use lean_dom::{parse_html, Document};
use std::time::Instant;

fn main() {
    let only = std::env::args().nth(1);
    const N: usize = 2_000_000;
    let fill = |unit: &str| unit.repeat(N / unit.len());
    let counted = |f: &dyn Fn(usize) -> String| {
        let mut s = String::new();
        let mut i = 0;
        while s.len() < N - 100 {
            s.push_str(&f(i));
            i += 1;
        }
        s
    };
    let cases: Vec<(&str, String)> = vec![
        ("div 40k", "<div>".repeat(40_000)),
        ("span-div misnested", fill("<span><div></span>")),
        ("nested div", fill("<div>")),
        ("nested ul", fill("<ul>")),
        ("nested b", fill("<b>")),
        ("a-div misnested", fill("<a><div></a>")),
        ("b-i-div misnested", fill("<b><i><div></b></i>")),
        ("unclosed b per p", counted(&|i| format!("<p><b id={i}>"))),
        ("unclosed distinct b", counted(&|i| format!("<b id={i}>"))),
        ("closed p, open b", counted(&|i| format!("<p><b id={i}></p>x"))),
        ("one tag, many attributes", format!("<a{}>", counted(&|i| format!(" a{i}")))),
        ("tags with 2k attributes", counted(&|_| format!("<a{}>", (0..2000).map(|i| format!(" a{i}")).collect::<String>()))),
        ("b with 200 attributes", counted(&|j| format!("<b x={j}{}>", (0..200).map(|i| format!(" a{i}")).collect::<String>()))),
        ("html attributes", counted(&|i| format!("<html a{i}>"))),
        ("reconstructed big attribute", format!("<p><b title='{}'>{}", "x".repeat(N / 2), "<p>".repeat(N / 6))),
        ("big attribute value", format!("<a title='{}'>", "x y ".repeat(N / 4))),
        ("giant text", fill("lorem ipsum ")),
        ("giant comment", format!("<!--{}", fill("a b=c "))),
        ("nested tables", fill("<table><tr><td>")),
        ("table text", fill("<table>x")),
        ("foster", format!("<table>{}", fill("a<b>"))),
        ("nested templates", fill("<template>")),
        ("template tables", fill("<template><td>")),
        ("null bytes", fill("\0")),
        ("nulls in svg", format!("<svg>{}", fill("\0"))),
        ("surrogates", fill("&#xD800;")),
        ("entity prefix", fill("&notanentit")),
        ("long entity", format!("&{}", fill("a"))),
        ("less-than", fill("<")),
        ("end tags", fill("</p>")),
        ("br end tags", fill("</br>")),
        ("unknown end tags", format!("{}{}", "<i>".repeat(500), fill("</x>"))),
        ("svg nested", format!("<svg>{}", fill("<g>"))),
        ("svg end tags", format!("<svg>{}{}", "<g>".repeat(500), fill("</x>"))),
        ("math", fill("<math><mi>")),
        ("select", fill("<select><option>")),
        ("form", fill("<form><div></form>")),
        ("nobr", fill("<nobr>a")),
        ("li", fill("<li><div>")),
        ("script escapes", format!("<script>{}", fill("<!--<script>"))),
        ("cdata", format!("<svg><![CDATA[{}", fill("]]"))),
        ("doctype", format!("<!DOCTYPE {}", fill("a "))),
        ("long tag name", format!("<{}", fill("a"))),
        ("distinct tags", counted(&|i| format!("<x{i}>"))),
        ("object markers", fill("<b><object>")),
        ("carriage returns", fill("\r")),
        ("newlines", fill("\n")),
        ("spaces in table", format!("<table>{}", fill(" \0"))),
        ("frameset", fill("<frameset>")),
        ("button", fill("<button><p>")),
        ("ruby", fill("<ruby><rt>")),
        ("quotes in tag", format!("<a {}", fill("\""))),
        ("duplicate attributes", format!("<a {}", fill("x "))),
    ];
    let mut worst = 0.0f64;
    for (name, src) in cases {
        if only.as_deref().is_some_and(|o| !name.contains(o)) {
            continue;
        }
        let t = Instant::now();
        let d = parse_html(src.as_bytes(), None);
        let ms = t.elapsed().as_secs_f64() * 1e3;
        worst = worst.max(ms);
        let mut doc = Document::new();
        let div = doc.create_element("div");
        let t = Instant::now();
        doc.parse_fragment(div, &src);
        let fragment = t.elapsed().as_secs_f64() * 1e3;
        worst = worst.max(fragment);
        println!("{ms:8.1} ms {fragment:8.1} ms  {:>8} nodes {:>5} MB  {name}", d.node_count(), d.memory_usage().total() >> 20);
    }
    println!("worst {worst:.1} ms");
}
