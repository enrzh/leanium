//! Markup from elsewhere, before it gets into a page that one edits: what is known to be
//! harmless stays, and nothing else. It is parsed in a document of its own, so that nothing
//! runs and nothing is loaded.

use super::flow::name;
use crate::{Document, Namespace, NodeId, NodeKind, ParseLimits};
use std::fmt::Write;

const ELEMENTS: &[&str] = &[
    "a", "abbr", "address", "article", "aside", "b", "bdi", "bdo", "big", "blockquote", "br", "caption", "center", "cite",
    "code", "col", "colgroup", "dd", "del", "dfn", "div", "dl", "dt", "em", "figcaption", "figure", "font", "footer", "h1",
    "h2", "h3", "h4", "h5", "h6", "header", "hr", "i", "img", "ins", "kbd", "li", "main", "mark", "nav", "ol", "p", "pre",
    "q", "s", "samp", "section", "small", "span", "strike", "strong", "sub", "sup", "table", "tbody", "td", "tfoot", "th",
    "thead", "time", "tr", "tt", "u", "ul", "var", "wbr",
];
/// These go with all that is in them.
const GONE: &[&str] = &[
    "applet", "audio", "base", "button", "canvas", "datalist", "embed", "frame", "frameset", "head", "iframe", "input",
    "link", "math", "meta", "noembed", "noframes", "noscript", "object", "param", "plaintext", "script", "select", "slot",
    "source", "style", "svg", "template", "textarea", "title", "track", "video", "xmp",
];
const VOID: &[&str] = &["br", "col", "hr", "img", "wbr"];
const PROPERTIES: &[&str] = &[
    "background-color", "border", "border-bottom", "border-collapse", "border-color", "border-left", "border-right",
    "border-spacing", "border-style", "border-top", "border-width", "color", "direction", "font", "font-family",
    "font-size", "font-style", "font-variant", "font-weight", "height", "letter-spacing", "line-height",
    "list-style-type", "margin", "margin-bottom", "margin-left", "margin-right", "margin-top", "padding",
    "padding-bottom", "padding-left", "padding-right", "padding-top", "text-align", "text-decoration",
    "text-decoration-line", "text-indent", "text-transform", "vertical-align", "white-space", "width",
];

/// Whether an attribute may stay on an element, addresses and styles aside.
fn takes(tag: &str, attribute: &str) -> bool {
    match attribute {
        "dir" | "lang" | "title" | "align" => true,
        "alt" | "width" | "height" => matches!(tag, "img" | "td" | "th" | "table" | "col"),
        "colspan" | "rowspan" | "valign" | "bgcolor" => matches!(tag, "td" | "th" | "tr" | "table"),
        "border" | "cellpadding" | "cellspacing" => tag == "table",
        "span" => matches!(tag, "col" | "colgroup"),
        "start" | "reversed" => tag == "ol",
        "type" => matches!(tag, "ol" | "ul" | "li"),
        "value" => tag == "li",
        "color" | "face" | "size" => tag == "font",
        "datetime" => matches!(tag, "time" | "del" | "ins"),
        _ => false,
    }
}

/// Whether an address does no harm where it is put. One without a scheme is of the page.
fn is_safe(address: &str, image: bool) -> bool {
    // As browsers read it: these do not count, wherever they are.
    let read = address.chars().filter(|c| !matches!(c, '\t' | '\n' | '\r')).skip_while(|c| *c <= ' ');
    let read: String = read.take(64).collect::<String>().to_ascii_lowercase();
    let end = read.find(['/', '?', '#']).unwrap_or(read.len());
    let Some(scheme) = read[..end].find(':').map(|i| &read[..i]) else {
        // A scheme that is longer than this is none that is known.
        return end < read.len() || read.len() < 60 || !address.contains(':');
    };
    match scheme {
        "http" | "https" => true,
        "mailto" | "tel" | "sms" => !image,
        "data" => image && ["png", "jpeg", "jpg", "gif", "webp", "avif", "bmp"].iter().any(|t| {
            read.strip_prefix("data:image/").and_then(|r| r.strip_prefix(t)).is_some_and(|r| r.starts_with([';', ',']))
        }),
        _ => false,
    }
}

fn clean_style(css: &str) -> String {
    let mut out = String::new();
    for (property, value) in super::format::declarations(css) {
        let property = property.to_ascii_lowercase();
        // Functions but for colours could load something, and escapes could hide them.
        let lower = value.to_ascii_lowercase();
        let calls = lower.match_indices('(').any(|(i, _)| {
            let front = &lower[..i];
            !["rgb", "rgba", "hsl", "hsla", "calc", "color"].iter().any(|f| {
                front.strip_suffix(f).is_some_and(|r| !r.ends_with(|c: char| c.is_alphanumeric() || c == '-' || c == '_'))
            })
        });
        let strange = calls || lower.contains(['\\', '<', '>', '{', '}', '@', ';']) || lower.contains("/*");
        if !strange && value.len() <= 512 && PROPERTIES.binary_search(&property.as_str()).is_ok() {
            if !out.is_empty() {
                out.push(' ');
            }
            let _ = write!(out, "{property}: {value};");
        }
    }
    out
}

pub(crate) fn escape(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            NBSP => out.push_str("&nbsp;"),
            c => out.push(c),
        }
    }
}

const NBSP: char = super::edit::NBSP;

/// Markup of the harmless part of `html`. `resolve` makes addresses complete, or returns
/// `None` for those that go.
pub fn clean_html(html: &str, resolve: &dyn Fn(&str) -> Option<String>) -> String {
    let mut doc = Document::new();
    let context = doc.create_element("div");
    let limits = ParseLimits { max_depth: 128, max_nodes: 100_000, ..ParseLimits::default() };
    let nodes = doc.parse_fragment_limited(context, html, &limits).nodes;
    let mut out = String::with_capacity(html.len());
    for n in nodes {
        write_node(&doc, n, resolve, &mut out, 0);
    }
    out
}

fn write_node(doc: &Document, node: NodeId, resolve: &dyn Fn(&str) -> Option<String>, out: &mut String, depth: usize) {
    if doc.kind(node) == Some(NodeKind::Text) {
        return escape(doc.text(node).unwrap_or(""), out);
    }
    if !doc.is_html_element(node) || depth > 200 {
        return;
    }
    let tag = name(doc, node);
    if GONE.binary_search(&tag).is_ok() {
        return;
    }
    let known = ELEMENTS.binary_search(&tag).is_ok();
    if known {
        let _ = write!(out, "<{tag}");
        for a in doc.attrs(node).filter(|a| a.namespace == Namespace::None) {
            let name = doc.atom_str(a.name);
            let value = match name {
                "style" => Some(clean_style(a.value)).filter(|v| !v.is_empty()),
                "href" if tag == "a" => address(a.value, false, resolve),
                "src" if tag == "img" => address(a.value, true, resolve),
                _ => takes(tag, name).then(|| a.value.to_owned()),
            };
            if let Some(value) = value {
                let _ = write!(out, " {name}=\"");
                escape(&value, out);
                out.push('"');
            }
        }
        out.push('>');
        // The parser takes the first line break away.
        if tag == "pre" && doc.first_child(node).and_then(|n| doc.text(n)).is_some_and(|t| t.starts_with('\n')) {
            out.push('\n');
        }
    }
    for n in doc.children(node) {
        write_node(doc, n, resolve, out, depth + 1);
    }
    if known && VOID.binary_search(&tag).is_err() {
        let _ = write!(out, "</{tag}>");
    }
}

fn address(value: &str, image: bool, resolve: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if !is_safe(value, image) {
        return None;
    }
    let value = value.trim();
    let whole = if value.starts_with('#') || value.starts_with("data:") { value.to_owned() } else { resolve(value)? };
    is_safe(&whole, image).then_some(whole)
}
