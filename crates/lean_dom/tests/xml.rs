//! The XML parser and serializer, `srcdoc` documents and `DOMParser`.

use std::time::{Duration, Instant};

use lean_dom::{
    atoms, parse_document, parse_xml, parse_xml_text, serialize_xml, serialize_xml_checked,
    Document, DocumentType, HtmlParser, LimitHit, MutationKind, Namespace, NodeId, NodeKind,
    ParseLimits, ParseOptions, QuirksMode, ShadowRootInit,
};

const HTML: &str = "http://www.w3.org/1999/xhtml";

fn good(xml: &str) -> Document {
    let out = parse_xml_text(xml, &ParseLimits::default());
    assert_eq!(out.error, None, "{xml}");
    assert_eq!(out.document.parse_report().stopped, None);
    out.document
}

fn error(xml: &str) -> String {
    let out = parse_xml_text(xml, &ParseLimits::default());
    out.error.unwrap_or_else(|| panic!("no error in {xml}")).to_string()
}

fn root(doc: &Document) -> NodeId {
    doc.document_element().unwrap()
}

/// Nodes with expanded names, but without prefixes and their declarations.
fn canonical(doc: &Document, id: NodeId) -> String {
    let mut out = String::new();
    for n in std::iter::once(id).chain(doc.descendants(id)) {
        out += &format!("{}:", doc.ancestors(n).count());
        match doc.kind(n) {
            Some(NodeKind::Element) => {
                let local = doc.tag_name(n).unwrap();
                out += &format!("{{{}}}{local}", doc.namespace_uri(n).unwrap_or(""));
                let mut attrs: Vec<String> = doc
                    .attrs(n)
                    .filter(|a| a.namespace != Namespace::XmlNs)
                    .map(|a| {
                        let uri = doc.attr_namespace_uri(n, a.namespace, a.name).unwrap_or("");
                        let name = doc.atom_str(a.name);
                        let name = name.split_once(':').map_or(name, |(_, l)| l);
                        format!(" {{{uri}}}{name}={:?}", a.value)
                    })
                    .collect();
                attrs.sort();
                out += &attrs.concat();
            }
            _ => out += &format!("{:?} {:?}", doc.node_type(n), doc.text(n)),
        }
        out.push('\n');
    }
    out
}

#[test]
fn documents() {
    let doc = good(
        "\u{FEFF}<?xml version='1.0' encoding=\"utf-8\"?>\r\n<!DOCTYPE html PUBLIC 'a' \"b\">\n\
         <?xml-stylesheet href=\"a.css\"?><!--c-->\n\
         <html xmlns='http://www.w3.org/1999/xhtml' lang='de'><body class='a  b'>x&lt;&#x41;&#66;\
         <![CDATA[<&]]>\r\n<BR/><svg:svg xmlns:svg='http://www.w3.org/2000/svg' xlink:href='#' \
          xmlns:xlink='http://www.w3.org/1999/xlink' viewBox='0 0 1 1'/></body></html>\n<?end?>",
    );
    assert!(!doc.is_html_document());
    assert_eq!(doc.quirks_mode(), QuirksMode::NoQuirks);
    let kinds: Vec<u32> = doc.children(doc.root()).map(|n| doc.node_type(n)).collect();
    assert_eq!(kinds, [10, 7, 8, 1, 7]);
    let html = root(&doc);
    assert!(doc.is_html_element(html));
    let body = doc.first_child(html).unwrap();
    assert!(doc.has_class(body, doc.atom("b").unwrap()));
    let inside: Vec<NodeId> = doc.children(body).collect();
    assert_eq!(doc.text(inside[0]), Some("x<AB"));
    assert!(doc.is_cdata(inside[1]) && doc.text(inside[1]) == Some("<&"));
    assert_eq!(doc.text(inside[2]), Some("\n"));
    assert_eq!(doc.tag_name(inside[3]), Some("BR"));
    let svg = inside[4];
    assert_eq!((doc.namespace(svg), doc.prefix(svg)), (Some(Namespace::Svg), Some("svg")));
    assert_eq!(doc.attr_by_name(svg, "viewBox"), Some("0 0 1 1"));
    assert_eq!(doc.attr_ns(svg, Namespace::XLink, atoms::HREF), Some("#"));
}

#[test]
fn namespaces() {
    let doc = good("<a xmlns='u:1' xmlns:p='u:2' p:x='1' x='2'><p:b xmlns=''><c/></p:b><d/></a>");
    let a = root(&doc);
    let names: Vec<_> = std::iter::once(a)
        .chain(doc.descendants(a))
        .map(|n| (doc.tag_name(n).unwrap(), doc.namespace_uri(n).unwrap_or("-")))
        .collect();
    assert_eq!(names, [("a", "u:1"), ("b", "u:2"), ("c", "-"), ("d", "u:1")]);
    let attrs: Vec<_> = doc
        .attrs(a)
        .map(|x| (doc.atom_str(x.name), doc.attr_namespace_uri(a, x.namespace, x.name)))
        .collect();
    assert_eq!(attrs[2..], [("p:x", Some("u:2")), ("x", None)]);
    for bad in [
        "<p:a/>",
        "<a p:x='1'/>",
        "<a xmlns:p=''/>",
        "<a xmlns:xml='u:1'/>",
        "<a xmlns:p='http://www.w3.org/2000/xmlns/'/>",
        "<a xmlns:xmlns='u:1'/>",
        "<a xmlns='http://www.w3.org/XML/1998/namespace'/>",
        "<a xmlns:p='u:1' xmlns:q='u:1' p:x='' q:x=''/>",
        "<a:b:c xmlns:a='u:1'/>",
        "<:a/>",
        "<a:/>",
        "<xmlns:a/>",
        "<a:1 xmlns:a='u:1'/>",
        "<a><b xmlns:p='u:1'/><p:c/></a>",
    ] {
        error(bad);
    }
}

#[test]
fn errors() {
    for bad in [
        "", " ", "<!--x-->", "x<a/>", "<a/>x", "<a/><b/>", "<a>", "<a><b></a></b>", "</a>",
        "<a b/>", "<a b=c/>", "<a b='1' b='2'/>", "<a b='1'c='2'/>", "<a b='<'/>", "<a b='",
        "<a>&lt</a>", "<a>&nope;</a>", "<a>&#0;</a>", "<a>&#xD800;</a>", "<a>&#x+41;</a>",
        "<a>&</a>", "<a>]]></a>", "<a><!-- -- --></a>", "<a><!--->", "<a><!-- x --->",
        "<a><![CDATA[x</a>", "<![CDATA[x]]><a/>", "<a><?xml ?></a>", "<a><?x", " <?xml version='1.0'?><a/>",
        "<?xml encoding='utf-8'?><a/>", "<?xml version='1.0' x='y'?><a/>", "<a>\u{1}</a>",
        "<a>\u{FFFF}</a>", "<a><!DOCTYPE a></a>", "<!DOCTYPE a><!DOCTYPE a><a/>", "<1/>", "< a/>",
        "<a / >", "&#32;<a/>", "<!doctype a><a/>", "<!DOCTYPE a [<!FOO>]><a/>",
        "<!DOCTYPE a [<!ENTITY e 'x'><a/>", "<!DOCTYPE a [<!ATTLIST a b FOO 'x'>]><a/>",
    ] {
        error(bad);
    }
    assert_eq!(error("<a>\r\n<b>\u{e9}</c></a>"), "error on line 2 at column 7: expected the end tag `b`");
    // What came before is there.
    let out = parse_xml_text("<a>x<b/>y<c></a>", &ParseLimits::default());
    assert!(out.error.is_some());
    assert_eq!(serialize_xml(&out.document, out.document.root()), "<a>x<b/>y<c/></a>");
}

#[test]
fn encodings() {
    let limits = ParseLimits::default();
    let text = |bytes: &[u8], hint: Option<&str>| {
        let options = ParseOptions { encoding_hint: hint, ..Default::default() };
        let out = parse_xml(bytes, &options, &limits);
        (out.document.text_content(out.document.root()), out.error.is_some())
    };
    let utf16: Vec<u8> = "<?xml version='1.0'?><a>é</a>".encode_utf16().flat_map(u16::to_le_bytes).collect();
    assert_eq!(text("<a>é</a>".as_bytes(), None), ("é".into(), false));
    assert_eq!(text(&utf16, None), ("é".into(), false));
    let latin = b"<?xml version='1.0' encoding='iso-8859-1'?><a>\xE9</a>";
    assert_eq!(text(latin, None), ("é".into(), false));
    assert_eq!(text(b"<a>\xE9</a>", Some("latin1")), ("é".into(), false));
    assert_eq!(text(b"<a>\xE9</a>", None), ("\u{FFFD}".into(), true));
}

#[test]
fn entities() {
    let doc = good(
        "<!DOCTYPE a [
         <!ENTITY e 'x&#38;amp;<b c=\"&f;\">&f;</b>'><!ENTITY f \"F'\"> <!ENTITY e 'second'>
         <!ENTITY % decl '<!ENTITY g \"from g\">'> %decl; <?x y?> <!-- ' -->
         <!ELEMENT a (#PCDATA|b)*> <!NOTATION n SYSTEM 'n>'>
         <!ENTITY out SYSTEM 'file:///etc/passwd'> <!ENTITY pic SYSTEM 'p' NDATA n>
         <!ATTLIST a k NMTOKENS ' 1  2 ' l CDATA #IMPLIED m (x|y) 'x' xmlns CDATA #FIXED 'u:1'>
         ]><a m=' y '>&e;-&g;-&out;-</a>",
    );
    let xml = serialize_xml(&doc, root(&doc));
    let want = "<a m=\"y\" k=\"1 2\" xmlns=\"u:1\">x&amp;<b c=\"F'\">F'</b>-from g--</a>";
    assert_eq!(xml, want);
    let with = |dtd: &str, rest: &str| format!("<!DOCTYPE a [{dtd}]>{rest}");
    for bad in [
        with("<!ENTITY e '&e;'>", "<a>&e;</a>"),
        with("<!ENTITY e '&f;'><!ENTITY f 'x&e;'>", "<a>&e;</a>"),
        with("<!ENTITY e '&f;'><!ENTITY f 'x&e;'>", "<a b='&e;'/>"),
        with("<!ENTITY e '<b>'>", "<a>&e;</b></a>"),
        with("<!ENTITY e '</a>'>", "<a>&e;"),
        with("<!ENTITY e '<b/>'>", "<a c='&e;'/>"),
        with("<!ENTITY e SYSTEM 'x'>", "<a b='&e;'/>"),
        with("<!ENTITY e SYSTEM 'x' NDATA n>", "<a>&e;</a>"),
        with("<!ENTITY % p '%p;'>", "<a/>"),
        with("<!ENTITY % p '<!ENTITY'> %p; e 'x'>", "<a/>"),
        with("<!ENTITY e 'x'>", "<a>&g;</a>"),
    ] {
        error(&bad);
    }
    // The declaration may be in what is not read.
    assert_eq!(good("<!DOCTYPE a SYSTEM 'a.dtd'><a>1&g;2</a>").text_content(NodeId::DOCUMENT), "12");
    let xhtml = "<!DOCTYPE html PUBLIC '-//W3C//DTD XHTML 1.0 Strict//EN' 'x'>";
    let doc = good(&format!("{xhtml}<html xmlns='{HTML}'>&nbsp;&copy;&auml;</html>"));
    assert_eq!(doc.text_content(doc.root()), "\u{A0}©ä");
}

/// Parses with the default limits, quickly and with little memory.
fn bounded(name: &str, xml: &str) -> LimitHit {
    let start = Instant::now();
    let out = parse_xml_text(xml, &ParseLimits::default());
    let time = start.elapsed();
    assert!(out.error.is_none(), "{name}: {:?}", out.error);
    let bytes = out.document.memory_usage().total();
    assert!(bytes < 200 << 20, "{name}: {bytes} bytes");
    assert!(time < Duration::from_secs(10), "{name}: {time:?}");
    out.document.parse_report().stopped.unwrap_or_else(|| panic!("{name}: not stopped"))
}

#[test]
fn entity_bombs_are_bounded() {
    let nested = |levels: usize, times: usize, seed: &str, sign: &str| {
        let mut dtd = format!("<!ENTITY {sign}e0 '{seed}'>");
        for i in 1..=levels {
            let refs = format!("&e{};", i - 1).repeat(times);
            dtd += &format!("<!ENTITY {sign}e{i} '{refs}'>");
        }
        dtd
    };
    let laughs = nested(10, 10, "lol", "");
    let doc = |dtd: &str, rest: &str| format!("<!DOCTYPE a [{dtd}]>{rest}");
    assert_eq!(bounded("laughs", &doc(&laughs, "<a>&e10;</a>")), LimitHit::Work);
    assert_eq!(bounded("in attribute", &doc(&laughs, "<a b='&e10;'/>")), LimitHit::Work);
    let default = laughs.clone() + "<!ATTLIST a b CDATA '&e10;'>";
    assert_eq!(bounded("in default", &doc(&default, "<a/>")), LimitHit::Work);
    let elements = nested(10, 10, "<b/>", "");
    assert_eq!(bounded("elements", &doc(&elements, "<a>&e10;</a>")), LimitHit::Work);
    let empty = nested(12, 10, "", "");
    assert_eq!(bounded("empty", &doc(&empty, "<a>&e12;</a>")), LimitHit::Work);
    // Quadratic blowup: one long entity, many references.
    let long = format!("<!ENTITY e '{}'>", "x".repeat(100_000));
    let refs = format!("<a>{}</a>", "&e;".repeat(100_000));
    assert_eq!(bounded("quadratic", &doc(&long, &refs)), LimitHit::Work);
    let long = format!("<!ATTLIST b c CDATA '{}'>", "x".repeat(100_000));
    let tags = format!("<a>{}</a>", "<b/>".repeat(100_000));
    assert_eq!(bounded("defaults", &doc(&long, &tags)), LimitHit::Work);
    // Parameter entities that hold references to others.
    let mut dtd = "<!ENTITY % p0 '<!--x-->'>".to_owned();
    for i in 1..=10 {
        let refs = format!("&#37;p{};", i - 1).repeat(10);
        dtd += &format!("<!ENTITY % p{i} '{refs}'>");
    }
    assert_eq!(bounded("parameters", &doc(&(dtd + "%p10;"), "<a/>")), LimitHit::Work);
}

#[test]
fn attribute_lists_for_one_element_add_up() {
    let doc = good(
        "<!DOCTYPE a [<!ATTLIST a x CDATA '1' y NMTOKENS #IMPLIED><!ATTLIST b x CDATA '2'>\
         <!ATTLIST a x CDATA '3' z CDATA '4'>]><a y=' 5  6 '><b/></a>",
    );
    assert_eq!(serialize_xml(&doc, root(&doc)), "<a y=\"5 6\" x=\"1\" z=\"4\"><b x=\"2\"/></a>");
}

#[test]
fn hostile_shapes() {
    let n = 200_000;
    let doc = good(&format!("{}{}", "<a>".repeat(n), "</a>".repeat(n)));
    assert_eq!(doc.descendants(doc.root()).count(), n);
    // Each binds a prefix again.
    let doc = good(&format!("{}{}", "<p:a xmlns:p='u:1'>".repeat(n), "</p:a>".repeat(n)));
    assert_eq!(doc.descendants(doc.root()).count(), n);
    assert!(serialize_xml(&doc, doc.root()).len() > n);
    // A long chain of entities.
    let mut dtd = "<!ENTITY e0 'x'>".to_owned();
    for i in 1..20_000 {
        dtd += &format!("<!ENTITY e{i} '&e{};'>", i - 1);
    }
    let doc = good(&format!("<!DOCTYPE a [{dtd}]><a b='&e19999;'>&e19999;</a>"));
    assert_eq!(doc.text_content(doc.root()), "x");
    let many: String = (0..100_000).map(|i| format!(" a{i}=''")).collect();
    let out = parse_xml_text(&format!("<a{many}/>"), &ParseLimits::default());
    assert!(out.error.is_none() && out.document.parse_report().attributes_dropped);
    let limits = ParseLimits { max_nodes: 10, ..Default::default() };
    let out = parse_xml_text(&format!("<a>{}</a>", "<b/>".repeat(20)), &limits);
    assert_eq!(out.document.parse_report().stopped, Some(LimitHit::Nodes));
    let limits = ParseLimits { max_bytes: 8, ..Default::default() };
    let out = parse_xml_text("<a><b/><c/></a>", &limits);
    assert_eq!(out.document.parse_report().stopped, Some(LimitHit::Bytes));
    assert!(out.error.is_none());
    let limits = ParseLimits { deadline: Some(Instant::now()), ..Default::default() };
    let out = parse_xml_text("<a/>", &limits);
    assert_eq!(out.document.parse_report().stopped, Some(LimitHit::Deadline));
}

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % n
    }
}

#[test]
fn random_input_never_panics() {
    const PIECES: [&str; 44] = [
        "<", ">", "/", "a", "b", ":", "=", "'", "\"", " ", "<a>", "</a>", "<a b='c'>", "&", ";",
        "&e;", "&#x41;", "&lt;", "<!DOCTYPE a [", "]>", "]", "<!ENTITY e '", "'>", "%", "%p;",
        "<!ENTITY % p '", "<!ATTLIST a c CDATA '", "<!--", "-->", "<![CDATA[", "]]>", "<?x ", "?>",
        "é", "😀", "\r\n", "xmlns='u'", " xmlns:p='u'", "<p:a>", "\u{1}", "<?xml version='1.0'?>",
        "<a/>", "SYSTEM 'x'", "PUBLIC",
    ];
    let mut random = Random(99);
    for _ in 0..100_000 {
        let n = random.below(16);
        let xml: String = (0..n).map(|_| PIECES[random.below(PIECES.len())]).collect();
        let out = parse_xml_text(&xml, &ParseLimits::default());
        let doc = &out.document;
        if out.error.is_none() {
            let again = good(&serialize_xml(doc, doc.root()));
            assert_eq!(canonical(&again, again.root()), canonical(doc, doc.root()), "{xml}");
        }
    }
}

#[test]
fn serialization() {
    let same = |xml: &str| {
        let doc = good(xml);
        assert_eq!(serialize_xml_checked(&doc, doc.root(), true).unwrap(), xml);
    };
    same("<a xmlns=\"u:1\" b=\"&quot;&lt;&gt;&amp;&#9;&#xA;&#xD;\">&lt;&gt;&amp;\"<b/><![CDATA[<]]></a>");
    same("<!DOCTYPE a PUBLIC \"p\" \"s\"><!--x--><?t d?><a/>");
    same("<!DOCTYPE a SYSTEM \"s\"><p:a xmlns:p=\"u:1\" p:c=\"\"><p:b/></p:a>");
    same(&format!("<p xmlns=\"{HTML}\"><br /><i></i><template><b></b></template></p>"));
    let mut doc = Document::new();
    let a = doc.create_element_qualified("u:1", "p:a");
    let b = doc.create_element_qualified("u:2", "p:b");
    let c = doc.create_element_qualified("", "c");
    doc.append_child(a, b).unwrap();
    doc.append_child(b, c).unwrap();
    doc.set_attr_qualified(b, "u:1", "p:x", "1").unwrap();
    doc.set_attr_qualified(b, "u:3", "p:y", "2").unwrap();
    doc.set_attr_qualified(b, Namespace::Xml.url(), "xml:lang", "de").unwrap();
    let xml = serialize_xml(&doc, a);
    let back = good(&xml);
    assert_eq!(canonical(&back, root(&back)).replace("1:{u:1}", "0:{u:1}").lines().next(),
        canonical(&doc, a).lines().next());
    let own = canonical(&doc, a);
    doc.append_child(doc.root(), a).unwrap();
    assert_eq!(canonical(&back, root(&back)), canonical(&doc, a), "{xml} {own}");
    // Not well-formed.
    let comment = doc.create_comment("a--b");
    doc.append_child(c, comment).unwrap();
    assert!(serialize_xml_checked(&doc, a, true).is_err());
    assert!(serialize_xml(&doc, a).contains("<!--a--b-->"));
    // An HTML document as XML.
    let doc = lean_dom::parse_html(b"<!doctype html><p id=x>a<br><svg xlink:href=y /></p>", None);
    assert_eq!(
        serialize_xml(&doc, doc.root()),
        format!(
            "<!DOCTYPE html><html xmlns=\"{HTML}\"><head></head><body><p id=\"x\">a<br />\
             <svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" \
             xlink:href=\"y\"/></p></body></html>"
        )
    );
}

#[test]
fn random_trees_survive_a_round_trip() {
    const URIS: [&str; 5] = ["", "u:1", "u:2", HTML, "http://www.w3.org/1999/xlink"];
    const PREFIXES: [&str; 5] = ["", "", "p:", "q:", "ns1:"];
    let mut random = Random(5);
    for _ in 0..20_000 {
        let mut doc = Document::new();
        let mut all: Vec<NodeId> = Vec::new();
        for i in 0..1 + random.below(7) {
            let uri = URIS[random.below(5)];
            // A prefix without a namespace cannot be made with the DOM.
            let prefix = if uri.is_empty() { "" } else { PREFIXES[random.below(5)] };
            let new = doc.create_element_qualified(uri, &format!("{prefix}e{i}"));
            for k in 0..random.below(4) {
                let uri = URIS[random.below(5)];
                let prefix = if uri.is_empty() { "" } else { PREFIXES[random.below(5)] };
                doc.set_attr_qualified(new, uri, &format!("{prefix}a{k}"), "v\n").unwrap();
            }
            if random.below(3) == 0 {
                let name = ["xmlns:p", "xmlns:q", "xmlns:ns1"][random.below(3)];
                let uri = URIS[1 + random.below(4)];
                doc.set_attr_qualified(new, Namespace::XmlNs.url(), name, uri).unwrap();
            }
            let parent = match all.len() {
                0 => doc.root(),
                n => all[random.below(n)],
            };
            doc.append_child(parent, new).unwrap();
            all.push(new);
        }
        let xml = serialize_xml(&doc, doc.root());
        let out = parse_xml_text(&xml, &ParseLimits::default());
        assert_eq!(out.error, None, "{xml}");
        let back = out.document;
        assert_eq!(canonical(&back, back.root()), canonical(&doc, doc.root()), "{xml}");
    }
}

#[test]
fn xml_fragments() {
    let mut doc = good(&format!("<html xmlns='{HTML}' xmlns:s='u:1'><body/></html>"));
    let body = doc.first_child(root(&doc)).unwrap();
    doc.set_mutation_tracking(true);
    let limits = ParseLimits::default();
    let nodes = doc.parse_xml_fragment(body, "a<s:b/><DIV>x</DIV>", &limits).unwrap();
    for n in nodes {
        doc.append_child(body, n).unwrap();
    }
    assert_eq!(doc.take_mutations().len(), 3);
    let want = "a<s:b xmlns:s=\"u:1\"/><DIV xmlns=\"http://www.w3.org/1999/xhtml\">x</DIV>";
    assert_eq!(serialize_xml_checked(&doc, body, false).unwrap(), want);
    let count = doc.node_count();
    for bad in ["<a>", "</body>", "<p:a/>", "<!DOCTYPE a>", "&nbsp;"] {
        assert!(doc.parse_xml_fragment(body, bad, &limits).is_err(), "{bad}");
    }
    assert_eq!(doc.node_count(), count);
}

#[test]
fn dom_parser() {
    for (mime, wanted) in [
        ("text/html", true), ("text/xml", true), ("application/xml", true),
        ("application/xhtml+xml", true), ("image/svg+xml", true), ("text/plain", false),
        ("TEXT/HTML", false), ("application/rss+xml", false),
    ] {
        assert_eq!(parse_document("<a/>", mime).is_some(), wanted, "{mime}");
    }
    assert_eq!(DocumentType::from_mime("application/rss+xml; x=y"), Some(DocumentType::Xml));
    let doc = parse_document("<meta charset=latin1><noscript><p>é</noscript>", "text/html").unwrap();
    assert!(doc.is_html_document());
    assert_eq!(doc.text_content(doc.root()), "é");
    assert_eq!(doc.quirks_mode(), QuirksMode::Quirks);
    let doc = parse_document("<a><b></a>", "text/xml").unwrap();
    let e = root(&doc);
    assert_eq!(doc.tag_name(e), Some("parsererror"));
    assert!(doc.namespace_uri(e).unwrap().ends_with("parsererror.xml"));
    assert!(doc.text_content(e).contains("line 1"));
}

#[test]
fn srcdoc() {
    let quirks = |mut parser: HtmlParser, html: &str| {
        parser.feed(html.as_bytes());
        let doc = parser.finish();
        (doc.quirks_mode(), doc.text_content(doc.root()))
    };
    let options = ParseOptions { encoding_hint: Some("latin1"), ..Default::default() };
    for html in ["é", "<!DOCTYPE foo>é", "<!DOCTYPE>é", "<meta charset=latin1>é",
        "<!DOCTYPE html PUBLIC '-//W3C//DTD HTML 3.2//EN'>é"]
    {
        let parser = HtmlParser::for_srcdoc(&options, &ParseLimits::default());
        assert_eq!(quirks(parser, html), (QuirksMode::NoQuirks, "é".to_owned()), "{html}");
    }
}

/// Who reads the log without asking for slot changes learns of all of them.
#[test]
fn slot_changes_are_logged_before_the_event() {
    let mut doc = Document::new();
    let host = doc.create_element("div");
    doc.append_child(doc.root(), host).unwrap();
    let root = doc.attach_shadow(host, ShadowRootInit::default()).unwrap();
    let slot = doc.create_element("slot");
    doc.append_child(root, slot).unwrap();
    let [a, b] = ["a", "b"].map(|name| {
        let n = doc.create_element("i");
        doc.set_attr(n, "slot", name).unwrap();
        doc.append_child(host, n).unwrap();
        n
    });
    doc.set_mutation_tracking(true);
    let changed = |doc: &mut Document, name: &str| {
        doc.set_attr(slot, "name", name).unwrap();
        doc.take_mutations().iter().any(|m| m.kind == MutationKind::SlotChanged && m.target == slot)
    };
    assert!(changed(&mut doc, "a"));
    assert!(changed(&mut doc, "b"));
    assert!(changed(&mut doc, "c"));
    assert!(!changed(&mut doc, "d"));
    assert_eq!(doc.take_slot_changes(), [slot]);
    let _ = (a, b);
}
