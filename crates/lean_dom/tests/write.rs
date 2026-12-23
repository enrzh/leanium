//! `document.write`: the insertion point of the HTML standard.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use lean_dom::{parse_html_with, serialize, HtmlParser, LimitHit, NodeId, ParseLimits, ParseOptions, Progress};

const OPTIONS: ParseOptions = ParseOptions { encoding_hint: Some("utf-8"), scripting: true };

fn parser(main: &str) -> HtmlParser {
    let mut p = HtmlParser::new(&OPTIONS, &ParseLimits::default());
    p.pause_at_scripts(true);
    p.push(main.as_bytes());
    p.close();
    p
}

fn script(p: Progress) -> NodeId {
    match p {
        Progress::Script(n) => n,
        other => panic!("{other:?}"),
    }
}

/// The document so far, without what surrounds the body's contents.
fn body(p: &HtmlParser) -> String {
    let d = p.document();
    let body = d.document_element().and_then(|h| d.last_child(h)).unwrap();
    let s = serialize(&d, body);
    s.strip_prefix("<body>").unwrap().strip_suffix("</body>").unwrap().to_owned()
}

#[test]
fn only_what_was_written_is_parsed() {
    let mut p = parser("<body><script>a</script><p>main</p>");
    script(p.run(None));
    assert!(!p.has_insertion_point());
    p.enter_script();
    assert!(p.has_insertion_point());
    // Nothing was written.
    assert_eq!(p.run_inserted(None), Progress::NeedInput);
    p.write("<i>1</i>");
    assert_eq!(p.run_inserted(None), Progress::NeedInput);
    assert_eq!(body(&p), "<script>a</script><i>1</i>");
    // Unfinished markup waits for more; `run` does not run on, either.
    p.write("<b title='x");
    p.write(" y'>t");
    assert_eq!(p.run(None), Progress::NeedInput);
    p.write("wo&am");
    assert_eq!(p.run_inserted(None), Progress::NeedInput);
    assert_eq!(p.feed(b"ignored after close"), Progress::NeedInput);
    p.write("p;</b><u cla");
    assert_eq!(p.run_inserted(None), Progress::NeedInput);
    assert_eq!(body(&p), "<script>a</script><i>1</i><b title=\"x y\">two&amp;</b>");
    p.leave_script();
    // The unfinished tag goes on in the document's own text.
    assert_eq!(p.run(None), Progress::NeedInput);
    assert_eq!(
        body(&p),
        "<script>a</script><i>1</i><b title=\"x y\">two&amp;</b><u cla<p=\"\">main<p></p></u>"
    );
}

#[test]
fn written_scripts_write_at_their_own_place() {
    let mut p = parser("<body><script>a</script>end");
    script(p.run(None));
    p.enter_script();
    p.write("1<script>b</script>4");
    let b = script(p.run_inserted(None));
    assert_eq!(p.document().text_content(b), "b");
    p.enter_script();
    p.write("2");
    p.write("<script>c</script>3");
    let c = script(p.run_inserted(None));
    assert_eq!(p.document().text_content(c), "c");
    p.enter_script();
    assert_eq!(p.run_inserted(None), Progress::NeedInput);
    p.leave_script();
    assert_eq!(p.run_inserted(None), Progress::NeedInput);
    assert_eq!(body(&p), "1<script>b</script>2<script>c</script>3".replacen("1", "<script>a</script>1", 1));
    p.leave_script();
    // Back in the first script, whose text goes on and which writes more.
    p.write("5");
    assert_eq!(p.run_inserted(None), Progress::NeedInput);
    p.leave_script();
    assert_eq!(p.run(None), Progress::NeedInput);
    assert_eq!(body(&p), "<script>a</script>1<script>b</script>2<script>c</script>345end");
}

#[test]
fn a_blocking_script_holds_back_what_follows() {
    let mut p = parser("<body><script>a</script>end");
    script(p.run(None));
    p.enter_script();
    p.write("1<script src=x></script>3");
    let blocking = script(p.run_inserted(None));
    // It has to be fetched, so `document.write` returns. Further text is only
    // queued, behind the rest.
    p.write("4");
    assert_eq!(body(&p), "<script>a</script>1<script src=\"x\"></script>");
    p.leave_script();
    // Fetched: it runs with an insertion point right after its end tag.
    assert!(p.document().is_alive(blocking));
    p.enter_script();
    p.write("2");
    assert_eq!(p.run_inserted(None), Progress::NeedInput);
    assert_eq!(body(&p), "<script>a</script>1<script src=\"x\"></script>2");
    p.leave_script();
    assert_eq!(p.run(None), Progress::NeedInput);
    assert_eq!(body(&p), "<script>a</script>1<script src=\"x\"></script>234end");
}

#[test]
fn inserting_without_a_script_has_an_end_as_well() {
    let mut p = parser("<body><script>a</script>end");
    script(p.run(None));
    p.insert("<i>w</i><b>");
    assert_eq!(p.run_inserted(None), Progress::NeedInput);
    assert_eq!(body(&p), "<script>a</script><i>w</i><b></b>");
    p.insert("2");
    p.insert("1");
    p.write("3");
    assert_eq!(p.run_inserted(None), Progress::NeedInput);
    assert_eq!(body(&p), "<script>a</script><i>w</i><b>123</b>");
    assert_eq!(p.run_inserted(None), Progress::NeedInput);
    assert_eq!(p.run(None), Progress::NeedInput);
    assert_eq!(body(&p), "<script>a</script><i>w</i><b>123end</b>");
}

#[test]
fn a_stop_ends_written_text_too() {
    let mut p = parser("<body><script>a</script>end");
    let flag = Arc::new(AtomicBool::new(false));
    p.cancel_with(flag.clone());
    script(p.run(None));
    p.enter_script();
    p.write(&"<i>x</i>".repeat(10_000));
    // Time can run out within what was written.
    assert_eq!(p.run_inserted(Some(Instant::now())), Progress::Yielded);
    assert_eq!(p.run_inserted(Some(Instant::now())), Progress::Yielded);
    flag.store(true, Ordering::Relaxed);
    let stopped = Progress::Stopped(LimitHit::Cancelled);
    assert_eq!(p.run_inserted(None), stopped);
    p.write("<p>");
    assert_eq!(p.run_inserted(None), stopped);
    p.leave_script();
    assert_eq!(p.run(None), stopped);
    let d = p.finish();
    assert_eq!(d.parse_report().stopped, Some(LimitHit::Cancelled));
    assert!(d.node_count() < 20_000);

    // The byte limit counts what is written.
    let limits = ParseLimits { max_bytes: 100, ..ParseLimits::default() };
    let mut p = HtmlParser::new(&OPTIONS, &limits);
    p.pause_at_scripts(true);
    p.push(b"<script></script>");
    p.close();
    script(p.run(None));
    p.enter_script();
    p.write(&"x".repeat(100));
    assert_eq!(p.run_inserted(None), Progress::Stopped(LimitHit::Bytes));
}

#[test]
fn many_small_writes_take_linear_time() {
    let n = if cfg!(debug_assertions) { 20_000 } else { 300_000 };
    let start = Instant::now();
    // The rest of the document is at hand all the time.
    let mut p = parser(&format!("<body><script>a</script>{}", "end ".repeat(4000)));
    script(p.run(None));
    p.enter_script();
    for _ in 0..n {
        p.write("<i>x</i>");
        assert_eq!(p.run_inserted(None), Progress::NeedInput);
    }
    // Attributes of one tag, each in a call of its own.
    p.write("<p");
    for i in 0..n {
        p.write(&format!(" a{i}"));
        assert_eq!(p.run_inserted(None), Progress::NeedInput);
    }
    p.leave_script();
    p.run(None);
    let d = p.finish();
    assert!(d.node_count() > 2 * n);
    let limit = if cfg!(debug_assertions) { 20 } else { 2 };
    assert!(start.elapsed().as_secs() < limit, "{:?}", start.elapsed());
}

/// What the scripts of a test do, by their text: each writes some pieces.
type Writes<'a> = &'a dyn Fn(&str) -> Vec<String>;

fn run_all(main: &str, writes: Writes) -> String {
    fn run_script(p: &mut HtmlParser, s: NodeId, writes: Writes) {
        let name = p.document().text_content(s);
        p.enter_script();
        for piece in writes(&name) {
            p.write(&piece);
            while let Progress::Script(inner) = p.run_inserted(None) {
                run_script(p, inner, writes);
            }
        }
        p.leave_script();
    }
    let mut p = parser(main);
    while let Progress::Script(s) = p.run(None) {
        run_script(&mut p, s, writes);
    }
    let d = p.finish();
    serialize(&d, d.root())
}

/// The same without an insertion point: finds the place of each script by
/// feeding single bytes, and puts what it writes into the source text.
fn by_substitution(main: &str, writes: Writes) -> String {
    let mut text = main.to_owned();
    let mut done = 0;
    'again: loop {
        let mut p = HtmlParser::new(&OPTIONS, &ParseLimits::default());
        p.pause_at_scripts(true);
        // All text is inserted; none is left to tell the encoding.
        p.close();
        let mut seen = 0;
        for (i, c) in text.char_indices() {
            p.insert(c.encode_utf8(&mut [0; 4]));
            while let Progress::Script(s) = p.run(None) {
                seen += 1;
                if seen > done {
                    let name = p.document().text_content(s);
                    text.insert_str(i + c.len_utf8(), &writes(&name).concat());
                    done += 1;
                    continue 'again;
                }
            }
        }
        let d = parse_html_with(text.as_bytes(), &OPTIONS);
        return serialize(&d, d.root());
    }
}

#[test]
fn writing_is_like_having_the_text_in_the_source() {
    const PARTS: &[&str] = &[
        "<p>", "</p>", "<b", " a=1", ">", "<i>", "</i>", "x", "&am", "p;", "<!--", "-->", "<scr", "ipt>", "</b>", "é",
        "<table>", "<td>", "'", "=", "</scr", "\r", "\n", "<title>", "</title>", "<", "/", "<script>5</script>",
        "<script>6</script>", "<script>7</script>y", "&#12", "0", ";", "<template>", "</template>",
    ];
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut random = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        ((seed >> 20) % n as u64) as usize
    };
    for _ in 0..if cfg!(debug_assertions) { 300 } else { 6000 } {
        let mut text = |most: usize| -> String { (0..random(most)).map(|_| PARTS[random(PARTS.len())]).collect() };
        // Script n writes text with scripts of lower numbers only.
        let by_name: Vec<Vec<String>> = (0..8)
            .map(|n| {
                (0..3)
                    .map(|_| {
                        let mut t = text(5);
                        for high in n..8 {
                            t = t.replace(&format!("<script>{high}"), "<script>");
                        }
                        t
                    })
                    .collect()
            })
            .collect();
        let writes = |name: &str| -> Vec<String> {
            name.parse::<usize>().ok().and_then(|n| by_name.get(n).cloned()).unwrap_or_default()
        };
        let main = format!("{}<script>7</script>{}<script>6</script>{}", text(6), text(6), text(6));
        assert_eq!(run_all(&main, &writes), by_substitution(&main, &writes), "{main:?} {by_name:?}");
    }
}

/// Every node must reach the end of its chain of parents, and be among the
/// children of its parent.
fn assert_is_a_tree(p: &HtmlParser, ids: &[NodeId], case: &str) {
    let d = p.document();
    let count = d.node_count();
    for &id in ids {
        let steps = std::iter::successors(Some(id), |&n| d.parent(n)).take(count + 2).count();
        assert!(steps <= count + 1, "a cycle: {case}");
        if let Some(up) = d.parent(id) {
            assert_eq!(d.children(up).take(count + 1).filter(|&c| c == id).count(), 1, "{case}");
        }
    }
}

/// Web Platform Test html/syntax/parsing/adoption-agency-reparenting-cycle:
/// a script moves the common ancestor into the block that the adoption agency
/// then puts into that ancestor.
#[test]
fn a_script_cannot_make_the_parser_close_a_cycle() {
    for inner in ["", "<i>"] {
        let mut p = parser(&format!("<body><div><b>{inner}<p><script>s</script></b></div>after"));
        let s = script(p.run(None));
        let (block, ancestor, body_id) = {
            let d = p.document();
            let block = d.parent(s).unwrap();
            let up: Vec<NodeId> = std::iter::successors(d.parent(block), |&n| d.parent(n)).collect();
            let depth = 1 + usize::from(!inner.is_empty());
            (block, up[depth], up[depth + 1])
        };
        p.enter_script();
        p.document_mut().append_child(body_id, block).unwrap();
        p.document_mut().append_child(block, ancestor).unwrap();
        p.leave_script();
        assert_eq!(p.run(None), Progress::NeedInput);
        assert_is_a_tree(&p, &[s, block, ancestor, body_id], inner);
        assert!(!body(&p).contains("<div>"), "{}", body(&p));
    }
}

/// Scripts move nodes at random while the parser is in the middle of
/// misnested formatting and tables.
#[test]
fn the_tree_stays_a_tree_whatever_scripts_move() {
    const PIECES: [&str; 16] = [
        "<div>", "</div>", "<b>", "</b>", "<i>", "</i>", "<p>", "</p>", "<table>", "<tr><td>", "</table>", "<a>",
        "</a>", "text", "<select><option>", "<template>",
    ];
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    for _ in 0..3000 {
        let mut text = String::from("<body>");
        for _ in 0..12 {
            text.push_str(PIECES[random(PIECES.len())]);
            if random(3) == 0 {
                text.push_str("<script>s</script>");
            }
        }
        let mut p = parser(&text);
        let mut known: Vec<NodeId> = Vec::new();
        while let Progress::Script(s) = p.run(None) {
            {
                let d = p.document();
                let up = std::iter::successors(Some(s), |&n| d.parent(n)).filter(|&n| n != d.root());
                for n in up {
                    if !known.contains(&n) {
                        known.push(n);
                    }
                }
            }
            p.enter_script();
            for _ in 0..3 {
                let (to, what) = (known[random(known.len())], known[random(known.len())]);
                // Refused when it would be a cycle; that is the point.
                let _ = p.document_mut().append_child(to, what);
            }
            p.leave_script();
            assert_is_a_tree(&p, &known, &text);
        }
        assert_is_a_tree(&p, &known, &text);
    }
}
