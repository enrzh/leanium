//! Parsing and serialization round trips.

use lean_dom::{
    atoms, parse_html, parse_html_with, serialize, Document, Namespace, NodeId, NodeKind,
    ParseOptions, QuirksMode,
};

fn html(input: &str) -> String {
    let d = parse_html(input.as_bytes(), None);
    serialize(&d, d.root())
}

/// Parses `body` as body content and returns the serialized body contents.
fn body(input: &str) -> String {
    let out = html(&format!("<!DOCTYPE html><body>{input}"));
    let out = out
        .strip_prefix("<!DOCTYPE html><html><head></head><body>")
        .unwrap();
    out.strip_suffix("</body></html>").unwrap().to_owned()
}

fn find(d: &Document, name: &str) -> NodeId {
    d.descendants(d.root())
        .find(|&n| d.tag_name(n) == Some(name))
        .unwrap()
}

#[test]
fn whole_document() {
    let src = "<!DOCTYPE html><html lang=\"en\"><head><title>T &amp; t</title></head>\
               <body class=\"x\"><p id=\"a\">Hi <b>there</b><br>you</p><!-- c --></body></html>";
    assert_eq!(html(src), src);
    assert_eq!(html(""), "<html><head></head><body></body></html>");
}

#[test]
fn structures_round_trip() {
    for src in [
        "<ul><li>a</li><li>b<ol><li>c</li></ol></li></ul>",
        "<table><caption>c</caption><tbody><tr><td>1</td><th>2</th></tr></tbody></table>",
        "<p>a<b>b<i>c</i></b></p>",
        "<img src=\"a.png\" alt=\"\"><input disabled=\"\">",
        "<script>if (a < b && c > d) {}</script>",
        "<style>a > b { }</style>",
        "<template><tr><td>x</td></tr><template><p>y</p></template></template><p>z</p>",
        "<svg viewBox=\"0 0 1 1\"><a xlink:href=\"#a\"></a><foreignObject><p>x</p></foreignObject></svg>",
        "<math><mi>x</mi></math>",
        "<pre>x\n  y</pre>",
    ] {
        assert_eq!(body(src), src);
    }
}

#[test]
fn implied_and_misnested_markup() {
    assert_eq!(
        body("<table><tr><td>1<td>2"),
        "<table><tbody><tr><td>1</td><td>2</td></tr></tbody></table>"
    );
    assert_eq!(body("<p>a<p>b"), "<p>a</p><p>b</p>");
    assert_eq!(
        body("<p>1<b>2<i>3</b>4</i>5</p>"),
        "<p>1<b>2<i>3</i></b><i>4</i>5</p>"
    );
    assert_eq!(body("<b>1<p>2</b>3</p>"), "<b>1</b><p><b>2</b>3</p>");
    assert_eq!(
        body("<table>a<tr>b<td>c</td>d</table>e"),
        "abd<table><tbody><tr><td>c</td></tr></tbody></table>e"
    );
    assert_eq!(
        body("<table><p>x</p><tr></table>"),
        "<p>x</p><table><tbody><tr></tr></tbody></table>"
    );
}

#[test]
fn entities() {
    let d = parse_html(
        b"<p title='&lt;&quot;&eacute;'>&copy; &#x1F600; &nbsp;&notanentity; &amp",
        None,
    );
    let p = find(&d, "p");
    assert_eq!(d.attr(p, atoms::TITLE), Some("<\"é"));
    assert_eq!(d.text_content(p), "© 😀 \u{A0}¬anentity; &");
    assert!(serialize(&d, p).starts_with("<p title=\"&lt;&quot;é\">© 😀 &nbsp;"));
    assert_eq!(d.children(p).count(), 1, "adjacent text must merge");
}

#[test]
fn template_contents_live_outside_the_tree() {
    let d = parse_html(b"<template id=t><td>x</td></template>", None);
    let t = find(&d, "template");
    assert_eq!(d.first_child(t), None);
    let f = d.template_contents(t).unwrap();
    assert_eq!(
        (d.kind(f), d.parent(f)),
        (Some(NodeKind::DocumentFragment), None)
    );
    assert_eq!(d.template_host(f), Some(t));
    assert_eq!(serialize(&d, f), "<td>x</td>");
    assert!(!d.descendants(d.root()).any(|n| d.tag(n) == Some(atoms::TD)));
}

#[test]
fn quirks_and_doctype() {
    assert_eq!(parse_html(b"<p>", None).quirks_mode(), QuirksMode::Quirks);
    assert_eq!(
        parse_html(b"<!doctype html>", None).quirks_mode(),
        QuirksMode::NoQuirks
    );
    let d = parse_html(
        b"<!DOCTYPE HTML PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \"http://x/\"><p>",
        None,
    );
    assert_eq!(d.quirks_mode(), QuirksMode::LimitedQuirks);
    let dt = d.doctype(d.first_child(d.root()).unwrap()).unwrap();
    assert_eq!(
        (dt.name.as_str(), dt.system_id.as_str()),
        ("html", "http://x/")
    );
}

#[test]
fn namespaces() {
    let d = parse_html(
        b"<svg><title>t</title></svg><math></math><DIV CLASS=q>",
        None,
    );
    assert_eq!(d.namespace(find(&d, "svg")), Some(Namespace::Svg));
    assert_eq!(d.namespace(find(&d, "math")), Some(Namespace::MathMl));
    let div = find(&d, "div");
    assert!(d.is_html_element(div) && d.has_class(div, d.atom("q").unwrap()));
}

#[test]
fn noscript_depends_on_scripting() {
    let src = b"<body><noscript><p>x</p></noscript>";
    let d = parse_html(src, None);
    assert_eq!(
        serialize(&d, find(&d, "noscript")),
        "<noscript><p>x</p></noscript>"
    );
    assert_eq!(
        d.first_child(find(&d, "p")).and_then(|t| d.text(t)),
        Some("x")
    );
    let d = parse_html_with(
        src,
        &ParseOptions {
            encoding_hint: None,
            scripting: true,
        },
    );
    let n = find(&d, "noscript");
    assert_eq!(d.text(d.first_child(n).unwrap()), Some("<p>x</p>"));
    assert_eq!(serialize(&d, n), "<noscript><p>x</p></noscript>");
}

#[test]
fn encodings() {
    let text = |bytes: &[u8], hint| {
        let d = parse_html(bytes, hint);
        d.text_content(d.root())
    };
    assert_eq!(text(b"\xE9", Some("iso-8859-1")), "é");
    assert_eq!(text(b"<meta charset=windows-1251>\xCF", None), "П");
    assert_eq!(text(b"\xEF\xBB\xBF\xC3\xA9", Some("iso-8859-1")), "é");
    assert_eq!(text(b"\xFE\xFF\x00h\x00i", None), "hi");
    assert_eq!(text(b"a\xFFb", None), "a\u{FFFD}b");
    // Characters that straddle the decoder's chunk boundary.
    let long = "aé".repeat(50_000);
    assert_eq!(text(long.as_bytes(), None), long);
}

#[test]
fn repeated_html_and_body_tags_merge_attributes() {
    let d = parse_html(
        b"<html a=1><body class=x><html a=2 b=3><body class=y id=z>",
        None,
    );
    let (h, b) = (find(&d, "html"), find(&d, "body"));
    assert_eq!(
        (d.attr_by_name(h, "a"), d.attr_by_name(h, "b")),
        (Some("1"), Some("3"))
    );
    assert_eq!((d.attr(b, atoms::CLASS), d.id(b)), (Some("x"), d.atom("z")));
}

/// Walks every link and checks both directions agree.
fn check_links(d: &Document) {
    for n in std::iter::once(d.root()).chain(d.descendants(d.root())) {
        let mut prev = None;
        for c in d.children(n) {
            assert_eq!((d.parent(c), d.prev_sibling(c)), (Some(n), prev));
            prev = Some(c);
        }
        assert_eq!(d.last_child(n), prev);
    }
}

#[test]
fn arbitrary_markup_never_panics() {
    let parts: &[&[u8]] = &[
        b"<",
        b">",
        b"</",
        b"<p>",
        b"</p>",
        b"<b>",
        b"</b>",
        b"<i>",
        b"</i>",
        b"<a href=x>",
        b"</a>",
        b"<table>",
        b"</table>",
        b"<tr>",
        b"<td>",
        b"</td>",
        b"<template>",
        b"</template>",
        b"text",
        b"<select>",
        b"<option>",
        b"</select>",
        b"<svg>",
        b"</svg>",
        b"<math><annotation-xml encoding=text/html>",
        b"<!--",
        b"-->",
        b"<!doctype",
        b"<![CDATA[",
        b"]]>",
        b"&#0;",
        b"&",
        b"\0",
        b"\xFF",
        b"\"",
        b"<script>",
        b"</script>",
        b"<frameset>",
        b"<body x=1>",
        b"<html y=2>",
        b"<form>",
        b"</form>",
        b"<nobr>",
        b"=",
        b" ",
        b"<?xml ?>",
        b"<template shadowrootmode=open>",
        b"<caption>",
        b"<col>",
        b"<head>",
        b"</body>",
        b"</html>",
    ];
    // Small deterministic generator (xorshift) so failures reproduce.
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    for _ in 0..3000 {
        let mut input = Vec::new();
        for _ in 0..40 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            input.extend_from_slice(parts[(seed % parts.len() as u64) as usize]);
        }
        let d = parse_html(&input, None);
        check_links(&d);
        serialize(&d, d.root());
    }
}

#[test]
fn processing_instructions_in_html_fragments_keep_their_target() {
    let mut doc = parse_html(b"<!doctype html><div></div>", None);
    let host = find(&doc, "div");
    let nodes = doc.parse_fragment(host, "<?note key='value'><!--note-->");
    assert_eq!(nodes.len(), 2);
    assert_eq!(doc.instruction_target(nodes[0]), Some("note"));
    assert_eq!(doc.instruction_target(nodes[1]), None);
}

#[test]
fn noscript_in_template_contents_uses_inert_document() {
    let mut d = parse_html_with(
        b"<body><template><section><noscript><b>&</b></noscript></section></template>",
        &ParseOptions { scripting: true, ..Default::default() },
    );
    let template = find(&d, "template");
    let content = d.template_contents(template).unwrap();
    let n = d.descendants(content).find(|&n| d.tag(n) == Some(atoms::NOSCRIPT)).unwrap();
    assert_eq!(d.text_content(n), "<b>&</b>");
    assert_eq!(d.get_html(n, &Default::default()), "&lt;b&gt;&amp;&lt;/b&gt;");
    assert_eq!(
        serialize(&d, template),
        "<template><section><noscript>&lt;b&gt;&amp;&lt;/b&gt;</noscript></section></template>"
    );
    let body = find(&d, "body");
    d.append_child(body, n).unwrap();
    assert_eq!(d.get_html(n, &Default::default()), "<b>&</b>");
}
