//! The shortcut for ordinary fragments gives what the full parser gives.

use lean_dom::{serialize, Document, Fragment, NodeId, NodeKind, ParseLimits, QuirksMode};

const DEBUG: bool = cfg!(debug_assertions);

/// All there is to know about a tree, in document order. Unlike markup, this
/// tells `<b>x` from two texts and SVG from HTML.
fn dump(d: &Document, nodes: &[NodeId]) -> String {
    let mut out = String::new();
    let mut todo: Vec<(NodeId, usize)> = nodes.iter().rev().map(|&n| (n, 0)).collect();
    while let Some((n, depth)) = todo.pop() {
        out.push_str(&format!("{depth} "));
        match d.kind(n).unwrap() {
            NodeKind::Element => {
                out.push_str(&format!("{:?} {} id={:?} ", d.namespace(n).unwrap(), d.tag_name(n).unwrap(), d.id(n).map(|a| d.atom_str(a))));
                for a in d.attrs(n) {
                    out.push_str(&format!("{:?}:{}={:?} ", a.namespace, d.atom_str(a.name), a.value));
                }
                for &c in d.classes(n) {
                    out.push_str(&format!(".{}", d.atom_str(c)));
                }
            }
            kind => out.push_str(&format!("{kind:?} {:?}", d.text(n))),
        }
        out.push('\n');
        // Links in both directions.
        let (mut prev, mut child) = (None, d.first_child(n));
        while let Some(c) = child {
            assert_eq!((d.parent(c), d.prev_sibling(c)), (Some(n), prev));
            (prev, child) = (child, d.next_sibling(c));
        }
        assert_eq!(d.last_child(n), prev);
        if let Some(c) = d.template_contents(n) {
            out.push_str("contents\n");
            todo.push((c, depth + 1));
        }
        todo.extend(d.children(n).rev().map(|c| (c, depth + 1)));
    }
    out
}

struct Pair {
    fast: Document,
    full: Document,
    contexts: Vec<NodeId>,
}

const CONTEXTS: &[&str] = &[
    "div", "div", "div", "body", "p", "ul", "li", "a", "b", "button", "form", "table", "tbody", "tr", "td",
    "template", "template", "select", "option", "textarea", "style", "script", "title", "svg", "caption",
    "colgroup", "html", "head", "noscript", "x-thing", "span",
];

impl Pair {
    fn new(quirks: bool) -> Pair {
        let make = || {
            let mut d = Document::new();
            if quirks {
                d.set_quirks_mode(QuirksMode::Quirks);
            }
            let mut contexts: Vec<NodeId> = CONTEXTS.iter().map(|t| d.create_element(t)).collect();
            let form = d.create_element("form");
            let inside = d.create_element("div");
            d.append_child(form, inside).unwrap();
            contexts.push(inside);
            let svg = d.intern("svg");
            contexts.push(d.create_element_ns(lean_dom::Namespace::Svg, svg));
            (d, contexts)
        };
        let (fast, contexts) = make();
        let (full, same) = make();
        assert_eq!(contexts, same);
        Pair { fast, full, contexts }
    }

    /// Returns the number of nodes.
    fn check(&mut self, context: usize, html: &str, limits: &ParseLimits) -> usize {
        let at = self.contexts[context % self.contexts.len()];
        let before = (self.fast.node_count(), self.full.node_count());
        let a = self.fast.parse_fragment_limited(at, html, limits);
        let b = self.full.parse_fragment_fully(at, html, limits);
        let what = || format!("{html:?} in {:?}", CONTEXTS.get(context % self.contexts.len()));
        assert_eq!(dump(&self.fast, &a.nodes), dump(&self.full, &b.nodes), "{}", what());
        assert_eq!(a.report.stopped, b.report.stopped, "{}", what());
        assert_eq!(a.report.attributes_dropped, b.report.attributes_dropped, "{}", what());
        assert!(a.nodes.iter().all(|&n| self.fast.parent(n).is_none()));
        let made = self.fast.node_count() - before.0;
        assert_eq!(made, self.full.node_count() - before.1, "{}", what());
        let free = |d: &mut Document, f: Fragment| f.nodes.into_iter().for_each(|n| d.remove(n).unwrap());
        free(&mut self.fast, a);
        free(&mut self.full, b);
        assert_eq!((self.fast.node_count(), self.full.node_count()), before, "{}", what());
        made
    }
}

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 20) % n as u64) as usize
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.below(from.len())]
    }
}

const TAGS: &[&str] = &[
    "div", "p", "span", "a", "b", "i", "ul", "ol", "li", "dl", "dt", "dd", "table", "tbody", "thead",
    "tr", "td", "th", "h1", "h2", "button", "form", "select", "option", "optgroup", "svg", "path", "g",
    "lineargradient", "clipPath", "section", "nav", "pre", "x-thing", "code", "font", "menu", "label",
    "address", "search", "dialog", "center", "details", "summary", "em", "strong", "nobr", "template",
    "object", "ruby", "rt", "rb", "math", "mi", "foreignObject", "desc", "caption", "colgroup", "noscript",
    "DIV", "Table", "listing", "marquee", "u", "small", "video", "fieldset", "legend", "slot",
];
/// Elements that may stand in each other; what the shortcut is for.
const TAME: &[&str] = &[
    "div", "span", "b", "i", "ul", "table", "svg", "section", "x-thing", "em", "DIV", "label", "small", "slot",
    "details", "code", "ol", "dl", "select", "p", "a", "h3", "button", "pre", "form", "Strong",
];
const VOIDS: &[&str] = &[
    "br", "img", "input", "hr", "wbr", "link", "meta", "source", "param", "track", "embed", "area", "col",
    "base", "image", "frame", "keygen", "bgsound",
];
const RAW: &[&str] = &["textarea", "title", "style", "script", "iframe", "xmp", "noembed", "noframes", "plaintext"];
const TEXTS: &[&str] = &[
    "text", " ", "\n", "a b\n c", "&amp;", "&lt;b&gt;", "&nbsp;", "é", "&#65;", "&#x1F600;", "&hellip;", "x & y",
    "&&", "&", "&copy", "&notit;", "&bogus;", "&#0;", "&#128;", "&#xD800;", "&#;", "&#x;", "&amp", "a < b", "\r\n",
    "\0", "&NotEqualTilde;", "&#10;", "\u{feff}", "&#99999999999;", "&=", "&AMP;", "\u{a0}", ">", "\"", "]]>",
];
const VALUES: &[&str] = &[
    "=x", "=\"a b\"", "='q'", "", "=\"\"", "=\"?a=1&b=2&copy=3\"", "=\"&quot;&#39;\"", "=&amp;x", " = y", "=a/b", "=\"x>y\"",
    "='<'", "=\"a  b a\"", "=\"&\"", "=\"&copy\"", "=\"&lt\"", "=", "=a&b", "=\"&b;\"",
];
/// So many of them are not odd.
const PLAIN_VALUES: usize = 14;
const NAMES: &[&str] = &[
    "class", "id", "href", "title", "data-x", "viewBox", "xlink:href", "xml:lang", "xmlns", "xmlns:xlink", "CLASS",
    "gradientunits", "type", "slot", "name", "color", "a\"b", "é", "hidden", "x:y", "definitionurl", "shadowrootmode",
];
const ODDS: &[&str] = &[
    "<!---->", "<!-- c -->", "<!-->", "<!--->", "<!-- a -- b --!> c -->", "<!--x", "<!doctype html>", "<![CDATA[x]]>",
    "<?php ?>", "</>", "</ x>", "<", "</", "<a", "<a b='", "</br>", "</p>", "</body>", "</html>", "<html x=1>",
    "<body y>", "<head>", "<frameset>", "<!--a--->", "<!-- a", "</form>", "</div x='>'>", "</template>", "<!-", "<p/",
];

/// Appends one tag, with attributes now and then.
fn open_tag(r: &mut Random, name: &str, tame: bool, out: &mut String) {
    out.push('<');
    out.push_str(name);
    for _ in 0..[0, 0, 0, 1, 1, 2, 4][r.below(7)] {
        out.push_str(r.pick(&[" ", " ", " ", "\n", "/", "  "]));
        out.push_str(r.pick(NAMES));
        out.push_str(r.pick(if tame { &VALUES[..PLAIN_VALUES] } else { VALUES }));
    }
    out.push_str(r.pick(&[">", ">", ">", ">", ">", ">", "/>", " >"]));
}

/// Markup that is mostly well nested; `odd` in 100 pieces are not.
fn markup(r: &mut Random, pieces: usize, odd: usize) -> String {
    let mut out = String::new();
    let mut open: Vec<&str> = Vec::new();
    // Few names, so that they meet.
    let tame = r.below(3) > 0;
    let tags = if tame { TAME } else { TAGS };
    let few: Vec<&str> = (0..4).map(|_| r.pick(tags)).collect();
    let structured = tame || r.below(3) == 0;
    for _ in 0..pieces {
        if r.below(100) < odd {
            match r.below(3) {
                0 => out.push_str(r.pick(ODDS)),
                1 => out.push_str(&format!("</{}>", r.pick(TAGS))),
                _ => {
                    open.pop();
                }
            }
            continue;
        }
        match r.below(10) {
            0..=3 => {
                let name = match open.last().copied() {
                    Some("table") if structured => r.pick(&["tbody", "thead", "tr"]),
                    Some("tbody" | "thead") if structured => "tr",
                    Some("tr") if structured => r.pick(&["td", "th"]),
                    Some("select") if structured => r.pick(&["option", "optgroup"]),
                    Some("ul" | "ol") if structured => "li",
                    Some("svg" | "g") if structured => r.pick(&["path", "g", "clipPath"]),
                    Some("dl") if structured => r.pick(&["dt", "dd"]),
                    Some("optgroup") if structured => "option",
                    Some("path" | "clipPath") if structured => "g",
                    // Text only.
                    Some("option") if structured => "span",
                    // Phrasing content.
                    Some("p" | "h3" | "button" | "a") if tame => r.pick(&["span", "b", "x-thing", "svg"]),
                    _ if r.below(2) == 0 => few[r.below(4)],
                    _ => r.pick(tags),
                };
                open_tag(r, name, tame, &mut out);
                if !out.ends_with("/>") || !matches!(name, "path" | "g" | "clipPath" | "svg") {
                    open.push(name);
                }
            }
            4..=6 => {
                if let Some(name) = open.pop() {
                    if r.below(12) > 0 || !matches!(name, "li" | "p" | "option" | "dd" | "dt" | "td" | "tr") {
                        out.push_str(&format!("</{name}>"));
                    }
                }
            }
            7 | 8 if structured && matches!(open.last(), Some(&("table" | "tbody" | "thead" | "tr"))) => {
                out.push_str(r.pick(&[" ", "\n", "", "<!--t-->"]))
            }
            7 => {
                // The later ones are odd.
                let n = if tame { 12 } else { TEXTS.len() };
                out.push_str(TEXTS[r.below(n)])
            }
            8 => {
                let name = r.pick(if tame { &VOIDS[..11] } else { VOIDS });
                open_tag(r, name, tame, &mut out);
            }
            _ => match r.below(4) {
                0 => {
                    let name = r.pick(if tame { &RAW[..5] } else { RAW });
                    open_tag(r, name, tame, &mut out);
                    out.push_str(r.pick(&["", "x", "\ny", "a<b>c</b>", "&amp;", "<!-- </x> -->", "</"]));
                    out.push_str(&format!("</{name}>"));
                }
                1 => out.push_str("<!-- c -->"),
                _ => out.push_str(TEXTS[r.below(7)]),
            },
        }
    }
    if r.below(3) > 0 {
        while let Some(name) = open.pop() {
            out.push_str(&format!("</{name}>"));
        }
    }
    out
}

#[test]
fn random_fragments_are_parsed_as_by_the_full_parser() {
    // `LEAN_DOM_FRAGMENTS` sets another number.
    let rounds: usize = std::env::var("LEAN_DOM_FRAGMENTS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(if DEBUG { 20_000 } else { 300_000 });
    let seed = std::env::var("LEAN_DOM_SEED").ok().and_then(|n| n.parse().ok()).unwrap_or(1u64);
    let workers = 3;
    let threads: Vec<_> = (0..workers)
        .map(|w| {
            std::thread::spawn(move || {
                let mut r = Random(0x9E37_79B9_7F4A_7C15 ^ (seed * 64 + w) << 32);
                let mut pairs = [Pair::new(false), Pair::new(true)];
                for i in 0..rounds / workers as usize {
                    // Documents keep the names they have seen.
                    if i % 20_000 == 19_999 {
                        pairs = [Pair::new(false), Pair::new(true)];
                    }
                    let odd = [0, 0, 2, 5, 30][r.below(5)];
                    let most = [4, 12, 40][r.below(3)];
                    let pieces = 1 + r.below(most);
                    let html = markup(&mut r, pieces, odd);
                    let limits = match r.below(12) {
                        0 => ParseLimits { max_depth: 1 + r.below(6), ..ParseLimits::default() },
                        1 => ParseLimits { max_nodes: 1 + r.below(20), ..ParseLimits::default() },
                        2 => ParseLimits { max_bytes: 1 + r.below(100), ..ParseLimits::default() },
                        3 => ParseLimits { max_attributes: 1 + r.below(3), ..ParseLimits::default() },
                        _ => ParseLimits::default(),
                    };
                    let any = [3, CONTEXTS.len() + 2][r.below(2)];
                    let context = r.below(any);
                    pairs[i % 2].check(context, &html, &limits);
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
}

#[test]
fn small_fragments_in_every_context() {
    let mut pair = Pair::new(false);
    let limits = ParseLimits::default();
    let mut pieces: Vec<String> = ODDS.iter().chain(TEXTS).map(|s| s.to_string()).collect();
    for t in TAGS.iter().chain(VOIDS).chain(RAW) {
        pieces.extend([format!("<{t}>"), format!("</{t}>")]);
    }
    for context in 0..CONTEXTS.len() + 2 {
        for a in &pieces {
            pair.check(context, a, &limits);
            pair.check(context, &format!("<p>{a}x"), &limits);
            if !DEBUG && context % 3 == 0 {
                for b in &pieces {
                    pair.check(context, &format!("{a}{b}x"), &limits);
                }
            }
        }
    }
}

#[test]
fn long_and_deep_fragments() {
    let mut pair = Pair::new(false);
    let limits = ParseLimits::default();
    let n = if DEBUG { 20_000 } else { 400_000 };
    for unit in [
        "<div>", "<b>", "<b id=1></b>", "<p>x", "<li>x", "<ul><li>", "<table><tr><td>", "<svg><g>", "&amp;", "a&b=c ",
        "<option>x", "<br>", "x\n", "<!---->", "<select><option>", "<i>\n", "<textarea></textarea>", "<p></p>\n",
    ] {
        let body = unit.repeat(n / unit.len());
        pair.check(0, &body, &limits);
        // Work that the full parser refuses is refused here, too.
        pair.check(0, &format!("<b>{}{body}", "<div>".repeat(390)), &limits);
        pair.check(0, &format!("<b class='a b'>{}</b>{body}<i><u></i>x", "<u></u>".repeat(100)), &limits);
    }
    // What was parsed before something odd turns up is kept.
    let cards = "<div class=card><p>a<p>b</div>text<!--c-->".repeat(1000);
    let made = pair.check(0, &format!("{cards}<b><i></b></i>{cards}"), &limits);
    assert!(made > 12_000);
}

#[test]
fn a_form_around_the_context_counts() {
    let mut d = lean_dom::parse_html(b"<form><div></div></form>", None);
    let div = d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("div")).unwrap();
    for n in d.parse_fragment(div, "<form><p>x</p></form>y") {
        d.append_child(div, n).unwrap();
    }
    assert_eq!(serialize(&d, div), "<div><p>x</p>y</div>");
    // U+FEFF is an ordinary character in a string.
    let text = d.parse_fragment(div, "\u{feff}x");
    assert_eq!(d.text(text[0]), Some("\u{feff}x"));
}
