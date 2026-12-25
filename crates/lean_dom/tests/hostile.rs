//! Hostile and interrupted input: every parse ends soon, within its limits,
//! and leaves a valid tree. The time bounds hold for `--release`; debug builds
//! use smaller inputs and a loose bound. `examples/hostile.rs` prints times.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_dom::{
    atoms, parse_html, parse_html_limited, serialize, Document, HtmlParser, LimitHit, NodeId,
    ParseLimits, ParseOptions, Progress,
};

const DEBUG: bool = cfg!(debug_assertions);
const BYTES: usize = if DEBUG { 100_000 } else { 2_000_000 };
const BOUND: Duration = Duration::from_millis(if DEBUG { 10_000 } else { 300 });

/// Checks all links below `root` in both directions, and that there are no
/// cycles.
fn check_tree(d: &Document, name: &str) {
    let mut seen = 0;
    for n in std::iter::once(d.root()).chain(d.descendants(d.root())) {
        seen += 1;
        assert!(seen <= d.node_count(), "{name}: cycle");
        let (mut prev, mut child) = (None, d.first_child(n));
        while let Some(c) = child {
            assert_eq!((d.parent(c), d.prev_sibling(c)), (Some(n), prev), "{name}");
            (prev, child) = (child, d.next_sibling(c));
        }
        assert_eq!(d.last_child(n), prev, "{name}");
    }
    let body = d.document_element().and_then(|h| d.last_element_child(h));
    assert!(body.is_some(), "{name}: no body");
}

/// Parses within the time bound (best of three, because tests share the
/// machine) and checks the tree.
fn parse(name: &str, src: &str) -> Document {
    let mut best = Duration::MAX;
    for _ in 0..3 {
        let start = Instant::now();
        let d = parse_html(src.as_bytes(), None);
        best = best.min(start.elapsed());
        if best < BOUND {
            check_tree(&d, name);
            return d;
        }
    }
    panic!("{name}: {best:?}");
}

fn repeat(unit: &str) -> String {
    unit.repeat(BYTES / unit.len())
}

fn numbered(f: impl Fn(usize) -> String) -> String {
    let mut s = String::new();
    let mut i = 0;
    while s.len() < BYTES {
        s.push_str(&f(i));
        i += 1;
    }
    s
}

#[test]
fn hostile_markup_ends_in_time() {
    let attributes = |n: usize| (0..n).map(|i| format!(" a{i}")).collect::<String>();
    for (name, src) in [
        ("misnested span and div", repeat("<span><div></span>")),
        ("nested div", repeat("<div>")),
        ("nested b", repeat("<b>")),
        ("nested form", repeat("<form><div></form>")),
        ("adoption agency", repeat("<a><div></a>")),
        ("adoption agency 2", repeat("<b><i><div></b></i>")),
        ("adoption agency 3", format!("{}{}", repeat("<b><p>"), "</b>".repeat(1000))),
        ("reconstruction", numbered(|i| format!("<p><b id={i}>"))),
        ("distinct formatting", numbered(|i| format!("<b id={i}>"))),
        ("closed paragraphs", numbered(|i| format!("<p><b id={i}></p>x"))),
        ("many-attribute formatting", numbered(|i| format!("<b x={i}{}>", attributes(200)))),
        ("tags with 2000 attributes", numbered(|_| format!("<a{}>", attributes(2000)))),
        ("html attributes", numbered(|i| format!("<html a{i}>"))),
        ("html and body", numbered(|i| format!("<html a{i}=1><body b{i}=2>"))),
        ("big attribute, reconstructed", format!("<p><b title='{}'>{}", repeat("x"), repeat("<p>"))),
        ("giant text", repeat("lorem ipsum ")),
        ("giant comment", format!("<!--{}", repeat("a b=c "))),
        ("nested tables", repeat("<table><tr><td>")),
        ("tables in tables", repeat("<table><table>x")),
        ("foster parenting", format!("<table>{}", repeat("a<b>"))),
        ("nested templates", repeat("<template>")),
        ("templates and cells", repeat("<template><td>")),
        ("closed templates", format!("{}{}", repeat("<template><div>"), repeat("</template>"))),
        ("nul bytes", repeat("\0")),
        ("nul bytes in svg", format!("<svg>{}", repeat("\0"))),
        ("nul bytes in a tag", format!("<a {}>", repeat("\0 "))),
        ("lone surrogates", repeat("&#xD800;&#xDFFF;&#55296")),
        ("entity prefixes", repeat("&notanentit&CounterClockwiseContourIntegra")),
        ("unterminated entity", format!("&{}", repeat("a"))),
        ("less-than signs", repeat("<")),
        ("unknown end tags", format!("{}{}", "<i>".repeat(500), repeat("</x>"))),
        ("unknown svg end tags", format!("<svg>{}{}", "<g>".repeat(500), repeat("</x>"))),
        ("nested svg", format!("<svg>{}", repeat("<g>"))),
        ("markers", repeat("<b><object>")),
        ("script escapes", format!("<script>{}", repeat("<!--<script>"))),
        ("long tag name", format!("<{}", repeat("a"))),
        ("distinct tag names", numbered(|i| format!("<x{i}>"))),
        ("quotes in a tag", format!("<a {}", repeat("\""))),
        ("select", repeat("<select><option>")),
    ] {
        parse(name, &src);
        // The same in one element of an existing document.
        let mut d = Document::new();
        let div = d.create_element("div");
        let start = Instant::now();
        for n in d.parse_fragment(div, &src) {
            d.append_child(div, n).unwrap();
        }
        assert!(start.elapsed() < 4 * BOUND, "fragment: {name}");
    }
}

#[test]
fn a_million_attributes() {
    let mut src = String::from("<p a='1'");
    for i in 0..1_000_000 {
        src.push_str(&format!(" b{i}=\"{}\"", i % 7));
    }
    src.push_str(" z='>'>text</p><q c d>");
    let d = parse("a million attributes", &src);
    let find = |tag| d.descendants(d.root()).find(|&n| d.tag(n) == Some(tag)).unwrap();
    let p = find(atoms::P);
    assert_eq!(d.attrs(p).len(), ParseLimits::default().max_attributes);
    assert_eq!(d.attr_by_name(p, "b4094"), Some("6"));
    assert_eq!(d.text_content(p), "text");
    assert_eq!(d.attrs(find(atoms::Q)).len(), 2);
    let report = d.parse_report();
    assert!(report.attributes_dropped && report.stopped.is_none());
}

#[test]
fn ordinary_input_is_not_limited() {
    // 40,000 levels are flattened, not cut.
    let d = parse_html("<div>".repeat(40_000).as_bytes(), None);
    assert_eq!((d.node_count(), d.parse_report().stopped), (40_004, None));
    // Long values are not taken for many attributes.
    let long = "a b=c 'd' ".repeat(20_000);
    let src = format!("<p title=\"{long}\" class=x>&amp;</p><!--{long}--><textarea>{long}</texta {long}</textarea>");
    let d = parse_html(src.as_bytes(), None);
    let p = d.descendants(d.root()).find(|&n| d.tag(n) == Some(atoms::P)).unwrap();
    assert_eq!((d.attr(p, atoms::TITLE), d.attrs(p).len()), (Some(&*long), 2));
    let area = d.next_sibling(d.next_sibling(p).unwrap()).unwrap();
    assert_eq!(d.text_content(area), format!("{long}</texta {long}"));
    assert_eq!(d.parse_report().stopped, None);
    assert!(!d.parse_report().attributes_dropped);
}

#[test]
fn well_nested_markup_survives_the_depth_limit() {
    // Elements are closed early inside the parser; their end tags must not
    // close anything else.
    for depth in [500, 600, 700, 1000, 3000] {
        let src = format!(
            "<!DOCTYPE html><body>{}x{}<p>after</p>{}<p>end</p>",
            "<div><i><span>".repeat(depth),
            "</span></i></div>".repeat(depth - 10),
            "</span></i></div>".repeat(10),
        );
        let d = parse_html(src.as_bytes(), None);
        assert_eq!(d.node_count(), 4 + 3 * depth + 1 + 4 + 1, "{depth}");
        let p: Vec<NodeId> = d.descendants(d.root()).filter(|&n| d.tag(n) == Some(atoms::P)).collect();
        let level = |n| d.ancestors(n).count();
        assert_eq!((level(p[0]), level(p[1])), (33, 3), "{depth}");
    }
}

fn limited(src: &str, limits: ParseLimits) -> Document {
    let d = parse_html_limited(src.as_bytes(), &ParseOptions::default(), &limits);
    check_tree(&d, "limited");
    d
}

#[test]
fn each_limit_cuts_and_says_so() {
    let src = "<p class=a>one<b>two</b></p>".repeat(20_000);
    let all = ParseLimits::default();
    assert_eq!(limited(&src, all).parse_report().stopped, None);

    let d = limited(&src, ParseLimits { max_nodes: 1000, ..all });
    assert_eq!(d.parse_report().stopped, Some(LimitHit::Nodes));
    assert!((1000..1010).contains(&d.node_count()), "{}", d.node_count());

    let d = limited(&src, ParseLimits { max_bytes: 42, ..all });
    assert_eq!(d.parse_report().stopped, Some(LimitHit::Bytes));
    assert_eq!(
        serialize(&d, d.root()),
        "<html><head></head><body><p class=\"a\">one<b>two</b></p><p class=\"a\">one</p></body></html>"
    );

    let d = limited(&src, ParseLimits { deadline: Some(Instant::now()), ..all });
    assert_eq!(d.parse_report().stopped, Some(LimitHit::Deadline));
    assert_eq!(serialize(&d, d.root()), "<html><head></head><body></body></html>");

    let deep = "<div>".repeat(200_000);
    let d = limited(&deep, all);
    assert_eq!(d.parse_report().stopped, Some(LimitHit::Work));
    assert!(d.node_count() > 40_000);
    // The same input gives the same document.
    assert_eq!(limited(&deep, all).node_count(), d.node_count());

    let d = limited(
        "<p a=1 b=22 c=333 d=4><q a=1>",
        ParseLimits { max_attributes: 3, max_attribute_bytes: 5, ..all },
    );
    assert_eq!(
        serialize(&d, d.root()),
        "<html><head></head><body><p a=\"1\" b=\"22\"><q a=\"1\"></q></p></body></html>"
    );
    assert!(d.parse_report().attributes_dropped);

    // Values that are copied by reconstruction cannot fill the memory.
    let src = format!("<p><b title='{}'>{}", "x".repeat(1_000_000), "<p>x".repeat(100_000));
    let d = limited(&src, all);
    assert_eq!(d.parse_report().stopped, Some(LimitHit::Work));
    assert!(d.memory_usage().total() < 300 << 20);
}

/// Formatting elements with 4,000 new names each.
fn many_names(tags: usize, end: &str) -> String {
    let tag = |t: usize| {
        let names = (0..4_000).map(|i| format!(" attribute{t}-{i}")).collect::<String>();
        format!("<b{names}>{end}")
    };
    (0..tags).map(tag).collect()
}

#[test]
fn names_that_are_kept_are_limited() {
    let all = ParseLimits::default();
    assert_eq!(limited(&many_names(6, "</b>"), all).parse_report().stopped, None);
    assert_eq!(limited(&many_names(12, ""), all).parse_report().stopped, Some(LimitHit::Work));
    // The same names again and again are not many.
    let same = "<b data-one=1 data-two=2><my-element/>".to_owned();
    assert_eq!(limited(&same.repeat(3_000), all).parse_report().stopped, None);
}

#[test]
fn a_page_is_not_cut_for_the_names_of_other_parsers() {
    let feed = |html: &str| {
        let mut p = HtmlParser::new(&ParseOptions::default(), &ParseLimits::default());
        p.feed(html.as_bytes());
        p
    };
    let paused: Vec<HtmlParser> = (0..40)
        .map(|i| feed(&many_names(2, "").replace("attribute", &format!("attribute-{i}-"))))
        .collect();
    // This one keeps some hundred names itself.
    let open: String = (0..400).map(|i| format!("<my-element-{i}>")).collect();
    let page = open + &"<p data-one=1 data-two=2>x</p>".repeat(2_000);
    assert_eq!(feed(&page).finish().parse_report().stopped, None);
    assert_eq!(feed(&many_names(1, "")).finish().parse_report().stopped, None);
    for p in paused {
        assert_eq!(p.finish().parse_report().stopped, None);
    }
}

#[test]
fn a_fragment_with_too_many_nodes_does_not_make_them_first() {
    let mut d = Document::new();
    let div = d.create_element("div");
    let limits = ParseLimits { max_nodes: 1_000, ..ParseLimits::default() };
    let f = d.parse_fragment_limited(div, &"<br>".repeat(50_000), &limits);
    assert_eq!(f.report.stopped, Some(LimitHit::Nodes));
    // Places of nodes that are gone stay until `shrink_to_fit`.
    assert!(d.node_capacity() < 3_000, "{}", d.node_capacity());
}

#[test]
fn names_of_html_are_not_dearer_when_others_are_kept() {
    // Nearly all of the elements are closed early, and their names are kept.
    let open: String = (0..6_000).map(|i| format!("<x-name{i}>")).collect();
    let page = |tag: &dyn Fn(usize) -> String| {
        open.clone() + &(0..50_000).map(tag).collect::<String>()
    };
    let all = ParseLimits::default();
    // These two share a place in the tokenizer's cache, so each is looked up
    // every time, but not in the table with the names that are kept.
    let known = page(&|_| "<br maxlength=1 minlength=2>".to_owned());
    assert_eq!(limited(&known, all).parse_report().stopped, None);
    let new = page(&|i| format!("<br data-a{i} data-b{i}>"));
    assert_eq!(limited(&new, all).parse_report().stopped, Some(LimitHit::Work));
}

#[test]
fn classes_of_elements_that_are_made_again_are_work() {
    // The `<b>` is made again in each paragraph.
    let page = |name: &str| {
        let list: String = (0..2_000).map(|i| format!("{i:x} ")).collect();
        format!("<!DOCTYPE html><p><b {name}='{list}'></p>{}", "<p>x</p>".repeat(1_000))
    };
    let all = ParseLimits::default();
    assert_eq!(limited(&page("title"), all).parse_report().stopped, None);
    assert_eq!(limited(&page("class"), all).parse_report().stopped, Some(LimitHit::Work));
    // A long list that comes once is fine, even with the shortest names.
    let once = format!("<!DOCTYPE html><p class='{}'>x", "a b ".repeat(1_000_000));
    assert_eq!(limited(&once, all).parse_report().stopped, None);
    let many: String = (0..500_000).map(|i| format!("{i:x} ")).collect();
    let once = format!("<!DOCTYPE html><p class='{many}'>x");
    assert_eq!(limited(&once, all).parse_report().stopped, None);
}

/// Options that are open at the end of the input are all closed at once, and
/// each is copied with all that is in it, including the options after it.
fn open_options(options: usize, content: &str) -> String {
    let options = "<option selected><div>".repeat(options);
    format!("<select><button><selectedcontent></selectedcontent></button>{options}{content}")
}

#[test]
fn copies_of_open_options_have_limits() {
    let all = ParseLimits::default();
    let page = |options, content: &str| format!("<!DOCTYPE html>{}", open_options(options, content));

    // Without limits: 15 nodes, and copies of 2, 4 and 6.
    let d = limited(&page(3, "<br>"), all);
    assert_eq!((d.node_count(), d.parse_report().stopped), (27, None));

    // Many nodes, many times.
    let many = "<br>".repeat(20_000);
    let d = limited(&page(100, &many), ParseLimits { max_nodes: 100_000, ..all });
    assert_eq!(d.parse_report().stopped, Some(LimitHit::Nodes));
    assert!((99_000..100_010).contains(&d.node_count()), "{}", d.node_count());

    // One copy, which ends in the middle.
    let d = limited(&page(1, &many), ParseLimits { max_nodes: 30_000, ..all });
    assert_eq!(d.parse_report().stopped, Some(LimitHit::Nodes));
    assert!((29_000..30_010).contains(&d.node_count()), "{}", d.node_count());

    // Few nodes, but a long text.
    let long = "x".repeat(1_000_000);
    let d = limited(&page(100, &long), all);
    assert_eq!(d.parse_report().stopped, Some(LimitHit::Work));
    assert!(d.memory_usage().total() < 32 << 20, "{:?}", d.memory_usage());

    // The same for `innerHTML`.
    let mut d = Document::new();
    let div = d.create_element("div");
    let limits = ParseLimits { max_nodes: 100_000, ..all };
    let f = d.parse_fragment_limited(div, &open_options(100, &many), &limits);
    assert_eq!(f.report.stopped, Some(LimitHit::Nodes));
    assert!(d.node_count() < 100_010, "{}", d.node_count());
    let f = d.parse_fragment_limited(div, &open_options(100, &long), &all);
    assert_eq!(f.report.stopped, Some(LimitHit::Work));
}

#[test]
fn a_long_select_next_to_a_selected_content_is_no_work() {
    let options = "<option>x</option>".repeat(5_000);
    let d = limited(&format!("{}</div></option></select><select>{options}", open_options(1, "y")), ParseLimits::default());
    let report = d.parse_report();
    assert_eq!(report.stopped, None);
    // With a walk through the list for each option it would be 25 million more.
    assert!(report.work < 5_000_000, "{}", report.work);
}

#[test]
fn fragments_have_limits_too() {
    let mut d = Document::new();
    let div = d.create_element("div");
    for _ in 0..50 {
        d.create_comment("");
    }
    let limits = ParseLimits { max_nodes: 20, ..ParseLimits::default() };
    let f = d.parse_fragment_limited(div, &"<i></i>".repeat(100), &limits);
    assert_eq!(f.report.stopped, Some(LimitHit::Nodes));
    assert!((19..23).contains(&f.nodes.len()), "{}", f.nodes.len());
    let f = d.parse_fragment_limited(div, "<i></i>é", &ParseLimits { max_bytes: 8, ..limits });
    assert_eq!((f.nodes.len(), f.report.stopped), (1, Some(LimitHit::Bytes)));
    let f = d.parse_fragment_limited(div, "<i></i>é", &limits);
    assert_eq!((f.nodes.len(), f.report.stopped), (2, None));
}

#[test]
fn parsing_can_pause_and_be_cancelled() {
    let src = "<p class=a>one<b>two</b></p>".repeat(20_000);
    let whole = parse_html(src.as_bytes(), None);

    let mut p = HtmlParser::new(&ParseOptions::default(), &ParseLimits::default());
    p.push(src.as_bytes());
    let mut pauses = 0;
    while p.run(Some(Instant::now())) == Progress::Yielded {
        pauses += 1;
        // What is there so far can be shown.
        let _ = p.document().document_element();
        p.push(b"");
        assert!(pauses < 1000);
        // Always some progress, even though the time is already over.
        if pauses % 2 == 0 {
            p.run(Some(Instant::now() + Duration::from_micros(200)));
        }
    }
    assert!(pauses > 3, "{pauses}");
    let d = p.finish();
    assert_eq!(serialize(&d, d.root()), serialize(&whole, whole.root()));

    let stop = Arc::new(AtomicBool::new(false));
    let mut p = HtmlParser::new(&ParseOptions::default(), &ParseLimits::default());
    p.cancel_with(stop.clone());
    assert_eq!(p.feed(&src.as_bytes()[..100_000]), Progress::NeedInput);
    stop.store(true, Ordering::Relaxed);
    let cancelled = Progress::Stopped(LimitHit::Cancelled);
    assert_eq!(p.feed(&src.as_bytes()[100_000..]), cancelled);
    assert_eq!(p.feed(b"<p>"), cancelled);
    let d = p.finish();
    check_tree(&d, "cancelled");
    assert!(d.node_count() < whole.node_count() / 3);
}

#[test]
fn scripts_can_block_the_parser() {
    let options = ParseOptions { scripting: true, ..Default::default() };
    let mut p = HtmlParser::new(&options, &ParseLimits::default());
    p.pause_at_scripts(true);
    let src = b"<body><p>1</p><script>a</script><p id=later>2</p><script>b</script>3";
    p.push(src);
    p.push(b"'>4");
    p.close();
    let Progress::Script(s) = p.run(None) else { panic!() };
    assert_eq!(p.document().text_content(s), "a");
    assert!(p.document().atom("later").is_none(), "nothing after the script is parsed");
    // `document.write`, with a tag and a script of its own.
    p.insert("<i>w</i><script>c</script><b title='");
    let attr = p.document_mut().set_attr(s, "seen", "1");
    assert!(attr.is_ok());
    let Progress::Script(s) = p.run(None) else { panic!() };
    assert_eq!(p.document().text_content(s), "c");
    p.insert("<u>");
    // The unfinished `<b title='` runs on into the document's own text.
    assert_eq!(p.run(None), Progress::NeedInput);
    assert_eq!(p.feed(b"ignored after close"), Progress::NeedInput);
    let d = p.finish();
    assert_eq!(
        serialize(&d, d.root()),
        "<html><head></head><body><p>1</p><script seen=\"1\">a</script><i>w</i><script>c</script>\
         <u><b title=\"&lt;p id=later&gt;2&lt;/p&gt;&lt;script&gt;b&lt;/script&gt;3\">4</b></u></body></html>"
    );
}

/// Pieces that open, close and cut every kind of construct.
const PARTS: &[&str] = &[
    "<", "</", ">", "<p>", "</p>", "<b>", "</b>", "<i id=1>", "</i>", "<a href=x>", "</a>",
    "<table>", "</table>", "<tr>", "<td>", "</td>", "<template>", "</template>", "text", " ", "\n",
    "\r", "<select>", "<option>", "</select>", "<svg>", "</svg>", "<foreignObject>",
    "<math><annotation-xml encoding=text/html>", "<!--", "-->", "<!doctype", "<![CDATA[", "]]>",
    "&#0;", "&", "&amp;", "&no", "t;", "&#xD800;", "\0", "é", "\"", "'", "=", "<script>",
    "</script>", "</scr", "ipt>", "<!--<script>", "<style>", "</style>", "<textarea>",
    "</textarea>", "</texta a b c d e", "<title>", "</title>", "<frameset>", "<body x=1>",
    "<html y=2>", "<form>", "</form>", "<nobr>", "<caption>", "<col>", "</body>", "</html>",
    "<div class=\"a b\" id='q>' x=1/>", "<x a b c d e f g h=1 i='2'", "<pre>", "<button>", "<li>",
    "<object>", "</object>", "<plaintext>", "<input type=hidden>", "</br>", "a b c d",
];

#[test]
fn the_result_does_not_depend_on_the_cuts() {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut random = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        ((seed >> 20) % n as u64) as usize
    };
    for round in 0..if DEBUG { 1500 } else { 20_000 } {
        let few = [random(PARTS.len()), random(PARTS.len()), random(PARTS.len())];
        let mut src = String::new();
        for _ in 0..random(60) {
            let i = if round % 4 == 0 { few[random(3)] } else { random(PARTS.len()) };
            src.push_str(PARTS[i]);
        }
        let options = ParseOptions { encoding_hint: Some("utf-8"), scripting: round % 2 == 0 };
        // Now and then with limits that such small inputs reach.
        let limits = ParseLimits {
            max_depth: if round % 3 == 0 { 6 } else { 512 },
            max_nodes: if round % 5 == 0 { 30 } else { 0 },
            ..ParseLimits::default()
        };
        let whole = parse_html_limited(src.as_bytes(), &options, &limits);
        check_tree(&whole, &src);
        let mut p = HtmlParser::new(&options, &limits);
        p.pause_at_scripts(true);
        for piece in src.as_bytes().chunks(1 + random(7)) {
            p.feed(piece);
            while let Progress::Script(_) = p.run(None) {}
        }
        let cut = p.finish();
        assert_eq!(serialize(&cut, cut.root()), serialize(&whole, whole.root()), "{src:?}");

        let mut d = Document::new();
        let context = d.create_element(["div", "table", "template", "textarea", "tr"][round % 5]);
        let f = d.parse_fragment_limited(context, &src, &limits);
        assert!(f.nodes.iter().all(|&n| d.is_alive(n) && d.parent(n).is_none()));
    }
}

/// A list of classes as text.
fn class_text(d: &Document, id: NodeId) -> Vec<&str> {
    d.classes(id).iter().map(|&c| d.atom_str(c)).collect()
}

#[test]
fn values_set_one_after_the_other_do_not_stay() {
    const MAX: usize = 1 << 20;
    let mut d = Document::new();
    d.set_max_name_bytes(MAX);
    let [el, other, quiet] = [(); 3].map(|_| d.create_element("p"));
    d.set_attr(other, "id", "known").unwrap();
    let known = d.atom("known").unwrap();
    // Of these nobody but the elements knows.
    d.set_attr(quiet, "id", "quiet").unwrap();
    d.set_attr(quiet, "class", "one two one").unwrap();
    let id = d.id(quiet);
    // Asked for by a script, and then on no element.
    let kept = d.intern("asked-for");
    // 10 MB each, as an id, in a class list and in markup.
    let long = "x".repeat(50_000);
    for i in 0..200 {
        let (id, class) = (format!("{i}{long}"), format!("known {i}-{long} known {long}-{i}"));
        d.set_attr(el, "id", &id).unwrap();
        d.set_attr(el, "class", &class).unwrap();
        // All are complete and found, however many there were.
        assert!(d.id(el).is_some() && d.id(el) == d.peek_atom(&id));
        assert!(class_text(&d, el) == d.class_names(el) && d.classes(el).len() == 3);
        for n in d.parse_fragment(el, &format!("<i id={i}_{long}>")) {
            assert!(d.id(n).is_some());
            d.remove(n).unwrap();
        }
    }
    let sweeps = d.name_sweeps();
    assert!((20..200).contains(&sweeps), "{sweeps}");
    // And many short ones, as an application makes them all day.
    for i in 0..300_000 {
        d.set_attr(el, "id", &format!("an-id-like-others-{i}")).unwrap();
        assert!(d.id(el).is_some());
    }
    assert!(d.name_bytes() <= 4 * MAX, "{}", d.name_bytes());
    assert!(d.memory_usage().total() < 16 * MAX, "{:?}", d.memory_usage());
    assert_eq!(d.id(el).map(|a| d.atom_str(a)), Some("an-id-like-others-299999"));
    assert_eq!((d.id(quiet), d.peek_atom("quiet")), (id, id));
    assert_eq!((d.atom_str(id.unwrap()), class_text(&d, quiet)), ("quiet", vec!["one", "two"]));
    assert_eq!((d.id(other), d.atom("known")), (Some(known), Some(known)));
    assert_eq!((d.peek_atom("asked-for"), d.atom_str(kept)), (Some(kept), "asked-for"));
    assert_eq!(d.peek_atom("an-id-like-others-7"), None);
}

#[test]
fn many_names_in_use_are_not_looked_through_again_and_again() {
    let mut d = Document::new();
    d.set_max_name_bytes(10_000);
    for i in 0..50_000 {
        let el = d.create_element("p");
        d.set_attr(el, "id", &format!("name-{i}")).unwrap();
    }
    // After each doubling.
    assert!((5..15).contains(&d.name_sweeps()), "{}", d.name_sweeps());
    let ids = (1..d.node_capacity()).filter_map(NodeId::from_index).filter_map(|n| d.id(n));
    assert_eq!(ids.filter(|&a| d.atom_str(a).starts_with("name-")).count(), 50_000);
}

#[test]
fn values_of_copies_do_not_become_names_at_once() {
    let mut d = Document::new();
    let el = d.create_element("p");
    let before = d.name_bytes();
    for i in 0..1_000 {
        d.set_attr(el, "style", &format!("top:{i}px")).unwrap();
        let copy = d.clone_node(el, false);
        assert_eq!(d.attr_by_name(copy, "style"), d.attr_by_name(el, "style"));
        d.remove(copy).unwrap();
    }
    assert_eq!(d.name_bytes(), before);
    // Many copies share one.
    let long = "y".repeat(250);
    d.set_attr(el, "data-x", &long).unwrap();
    let before = d.memory_usage().total();
    let copies: Vec<NodeId> = (0..10_000).map(|_| d.clone_node(el, false)).collect();
    assert!(copies.iter().all(|&n| d.attr_by_name(n, "data-x") == Some(&long[..])));
    let more = d.memory_usage().total() - before;
    assert!(more < 2_200_000, "{more}");
}

#[test]
fn names_can_be_forgotten_before_it_is_time() {
    let mut d = Document::new();
    let [el, other] = [(); 2].map(|_| d.create_element("p"));
    d.set_attr(other, "id", "in-use").unwrap();
    let (id, kept) = (d.id(other), d.intern("asked-for"));
    for i in 0..10_000 {
        d.set_attr(el, "id", &format!("an-id-like-others-{i}")).unwrap();
    }
    // Far from the limit nothing happens by itself.
    assert_eq!(d.name_sweeps(), 0);
    let before = d.name_bytes();
    d.forget_names();
    assert_eq!(d.name_sweeps(), 1);
    // Only the 4 bytes for each place stay.
    assert!(d.name_bytes() < 41_000 && before > 300_000, "{before} {}", d.name_bytes());
    assert_eq!((d.id(other), d.peek_atom("in-use")), (id, id));
    assert_eq!((d.peek_atom("asked-for"), d.atom_str(kept)), (Some(kept), "asked-for"));
    assert_eq!(d.id(el).map(|a| d.atom_str(a)), Some("an-id-like-others-9999"));
    assert_eq!(d.peek_atom("an-id-like-others-1"), None);
    // One that comes back is found again.
    d.set_attr(el, "id", "an-id-like-others-1").unwrap();
    assert!(d.id(el).is_some() && d.id(el) == d.peek_atom("an-id-like-others-1"));
}
