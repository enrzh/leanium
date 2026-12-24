//! What the embedder can do while the page is alive: parse in steps, follow
//! changes during a script, slow the page down, take back memory.
#[macro_use]
mod common;
use common::*;

use std::cell::RefCell;
use std::mem::swap;
use std::rc::Rc;
use std::time::Duration;

use lean_dom::{Document, HtmlParser, NodeId, ParseLimits, ParseOptions, Progress};
use lean_js::{
    Activity, ContentCheck, ContentKind, DomChange, DomView, IdleState, JsConfig, JsHost,
    JsRuntime, LogLevel, MemoryPressure, WriteOutcome,
};

const BUDGET: Duration = Duration::from_secs(20);

// ----- changes during a script -----

/// Notes what changed between two questions about layout.
#[derive(Clone, Default)]
struct Watcher(Rc<RefCell<Vec<Option<Vec<String>>>>>, Rc<RefCell<u64>>);

fn describe(doc: &Document, change: &DomChange) -> String {
    let name = |n: NodeId| match doc.id(n) {
        Some(id) => doc.atom_str(id).to_owned(),
        None => doc.tag_name(n).unwrap_or("?").to_owned(),
    };
    match change {
        DomChange::Inserted { parent, child } => format!("+{}/{}", name(*parent), name(*child)),
        DomChange::Removed {
            parent,
            child,
            next,
        } => format!(
            "-{}/{}<{}",
            name(*parent),
            name(*child),
            next.map_or("-".to_owned(), name)
        ),
        DomChange::Attribute {
            element,
            name: attr,
            old,
        } => {
            format!("{}.{}={old:?}", name(*element), doc.atom_str(*attr))
        }
        DomChange::Text { parent, .. } => {
            format!("text in {}", parent.map_or("-".to_owned(), name))
        }
        DomChange::Freed { .. } => "freed".to_owned(),
    }
}

impl JsHost for Watcher {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, _: &str) {}
    fn layout_rect(&mut self, view: &DomView, _: NodeId) -> Option<[f64; 4]> {
        let mut last = self.1.borrow_mut();
        let changes = view
            .changes_since(*last)
            .map(|c| c.map(|c| describe(view.document, c)).collect());
        self.0.borrow_mut().push(changes);
        *last = view.version;
        None
    }
}

fn watched(html: &str) -> (JsRuntime, Watcher) {
    let host = Watcher::default();
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    let js = JsRuntime::new(
        JsConfig::default(),
        Box::new(host.clone()),
        doc,
        "about:blank",
    );
    (js.unwrap(), host)
}

#[test]
fn changes_are_visible_while_a_script_runs() {
    let (mut js, host) = watched("<div id=a class=x><b id=b>t</b><i id=c></i></div>");
    run(
        &mut js,
        "a.title = 'unseen'; a.offsetWidth;
         a.className = 'y'; a.className = 'z'; a.id = 'a2'; a2.style.color = 'red'; a2.removeAttribute('title');
         a2.offsetWidth;
         a2.className = 'w'; b.firstChild.data = 'u'; b.remove(); a2.offsetWidth; a2.offsetWidth;
         var u = document.createElement('u'); u.id = 'u'; a2.prepend(u); a2.append(u); document.body.append(...a2.children); a2.offsetWidth",
    );
    let seen = host.0.borrow();
    let list = |i: usize| seen[i].as_ref().map(|c| c.join(" "));
    assert_eq!(list(0), None, "the first view has no past");
    // Ids are those of the document as it is now.
    assert_eq!(
        list(1).unwrap(),
        "a2.class=Some(\"x\") a2.id=Some(\"a\") a2.style=None a2.title=Some(\"unseen\")"
    );
    assert_eq!(list(2).unwrap(), "a2.class=Some(\"z\") text in b -a2/b<c");
    assert_eq!(list(3).unwrap(), "");
    let moves = list(4).unwrap();
    assert!(moves.contains("+a2/u -a2/u<c +a2/u"), "{moves}");
    assert!(moves.contains("+body/c"), "{moves}");
}

#[test]
fn the_change_log_is_bounded() {
    let (mut js, host) = watched("<div id=a></div><p id=p></p>");
    run(
        &mut js,
        "a.offsetWidth; for (let i = 0; i < 20000; i++) (i % 2 ? a : p).title = i; a.offsetWidth;
         a.title = 1; a.offsetWidth;
         for (let i = 0; i < 40; i++) (i % 2 ? a : p).title = 'x'.repeat(1e5) + i; a.offsetWidth",
    );
    {
        let seen = host.0.borrow();
        assert!(seen[1].is_none(), "too many");
        assert_eq!(seen[2].as_ref().unwrap().len(), 1);
        assert!(seen[3].is_none(), "too large");
    }
    // One attribute over and over is one change.
    run(
        &mut js,
        "for (let i = 0; i < 50000; i++) a.title = i; a.offsetWidth",
    );
    assert_eq!(host.0.borrow()[4].as_ref().unwrap().len(), 1);
    // Changes that nobody listed.
    js.with_document_mut(|_| ());
    run(&mut js, "a.offsetWidth");
    assert!(host.0.borrow()[5].is_none());
    // The embedder can ask between scripts, too.
    let version = js.with_view(|v| v.version);
    run(&mut js, "a.title = 'z'");
    let n = js.with_view(|v| v.changes_since(version).map(|c| c.len()));
    assert_eq!(n, Some(1));
    js.replace_document(lean_dom::parse_html(b"<p>", None), "about:blank")
        .unwrap();
    assert_eq!(js.with_view(|v| v.changes_since(version).is_none()), true);
}

// ----- parsing in steps -----

/// A host with a parser that `document.write` feeds.
#[derive(Clone)]
struct ParserHost {
    parser: Rc<RefCell<Option<HtmlParser>>>,
    log: Rc<RefCell<Vec<String>>>,
    policy: bool,
}

impl JsHost for ParserHost {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, message: &str) {
        self.log.borrow_mut().push(message.to_owned());
    }
    fn has_content_policy(&mut self) -> bool {
        self.policy
    }
    fn allows(&mut self, check: &ContentCheck) -> bool {
        check.kind != ContentKind::Script || check.nonce == "n" && check.parser_inserted
    }
    fn element_nonce(&mut self, _: NodeId, nonce: &str) {
        self.log.borrow_mut().push(format!("nonce {nonce}"));
    }
    fn document_write(&mut self, document: &mut Document, markup: &str) -> WriteOutcome {
        let mut parser = self.parser.borrow_mut();
        let Some(parser) = parser.as_mut() else {
            return WriteOutcome::Unhandled;
        };
        swap(parser.document_mut(), document);
        parser.insert(markup);
        let progress = parser.run(None);
        swap(parser.document_mut(), document);
        match progress {
            Progress::Script(node) => WriteOutcome::Script(node),
            _ => WriteOutcome::Parsed,
        }
    }
}

/// Parses in steps, running inline scripts as they come. A `|` in the markup
/// is where a piece from the network ends.
fn parse_page(html: &str, policy: bool, before: &str) -> (JsRuntime, ParserHost) {
    let options = ParseOptions {
        scripting: true,
        ..Default::default()
    };
    let mut parser = HtmlParser::new(&options, &ParseLimits::default());
    parser.pause_at_scripts(true);
    let host = ParserHost {
        parser: Rc::new(RefCell::new(Some(parser))),
        log: Rc::default(),
        policy,
    };
    let config = JsConfig::default();
    let mut js = JsRuntime::new(
        config,
        Box::new(host.clone()),
        Document::new(),
        "about:blank",
    )
    .unwrap();
    js.begin_parsing();
    js.eval(before, "before.js").unwrap();
    // `HtmlParser::run` does not stop where `insert` ended, so nothing may
    // follow a script until it has run.
    let html = html.replace("</script>", "</script>|");
    let pieces: Vec<&str> = html.split('|').collect();
    for (i, piece) in pieces.iter().enumerate() {
        {
            let mut parser = host.parser.borrow_mut();
            let parser = parser.as_mut().unwrap();
            // Enough for the parser to settle on an encoding.
            if i == 0 {
                parser.push(format!("<!--{}-->", " ".repeat(1100)).as_bytes());
            }
            parser.push(piece.as_bytes());
            if i + 1 == pieces.len() {
                parser.close();
            }
        }
        loop {
            let progress = js.run_parser(|doc| {
                let mut parser = host.parser.borrow_mut();
                let parser = parser.as_mut().unwrap();
                swap(parser.document_mut(), doc);
                let progress = parser.run(None);
                swap(parser.document_mut(), doc);
                progress
            });
            let Progress::Script(script) = progress else {
                break;
            };
            js.mark_script_started(script);
            let text = js.script_text(script);
            // Hostile ones may throw.
            let _ = js.run_script(script, &text, "about:blank");
            js.resource_done(script, true);
        }
    }
    host.parser.borrow_mut().take();
    js.end_parsing();
    (js, host)
}

/// The tree as `parse_html` makes it, with scripting on.
fn body_of(js: &mut JsRuntime) -> String {
    run(js, "document.body.innerHTML")
}

#[test]
fn scripts_see_what_is_parsed_so_far() {
    let (mut js, _) = parse_page(
        "<title>t</title><body class=k><p id=a>one<script>var n = document.querySelectorAll('p, b').length + a.textContent.slice(0, 3) + !!document.getElementById('b')</script><p id=b>two",
        false,
        "",
    );
    check(
        &mut js,
        &[
            ("n", "1onefalse"),
            (
                "b.textContent + document.getElementById('b').isConnected + document.title",
                "twotruet",
            ),
            (
                "document.body.className + document.querySelectorAll('.k').length",
                "k1",
            ),
        ],
    );
}

#[test]
fn written_markup_goes_through_the_parser() {
    let (mut js, host) = parse_page(
        "<body><p>1<script>document.write('<i>2<b>'); document.write('3</b>4'); var seen = document.querySelector('i').textContent</script>5</i>6",
        false,
        "",
    );
    assert_eq!(run(&mut js, "seen"), "234");
    assert_eq!(
        run(
            &mut js,
            "document.scripts[0].remove(); document.body.innerHTML"
        ),
        "<p>1<i>2<b>3</b>45</i>6</p>"
    );
    assert!(host.log.borrow().is_empty(), "{:?}", host.log);

    // Scripts in it run at once, inside of each other.
    let (mut js, _) = parse_page(
        "<body><script>var log = []; document.write('<u></u><script>log.push(1, !!document.querySelector(\"s\")); document.write(\"<s></s>\"); log.push(!!document.querySelector(\"s\"))</scr' + 'ipt><q></q>'); log.push(!!document.querySelector('q'), document.currentScript === document.scripts[0])</script>",
        false,
        "",
    );
    assert_eq!(run(&mut js, "log.join()"), "1,false,true,true,true");
    assert_eq!(
        run(
            &mut js,
            "[...document.body.children].map((e) => e.localName).join()"
        ),
        "script,u,script,s,q"
    );

    // One that writes itself ends.
    let (mut js, _) = parse_page(
        "<body><script>var n = (window.n ?? 0) + 1; document.write(document.currentScript.outerHTML)</script><p>",
        false,
        "",
    );
    assert_eq!(run(&mut js, "n < 50"), "true");
    // After the parse, the runtime does it itself.
    assert_eq!(
        run(
            &mut js,
            "document.write('<em>x</em>'); document.querySelector('em').textContent"
        ),
        "x"
    );
}

#[test]
fn nodes_of_the_parser_are_detached_but_not_freed() {
    // Open elements go away while the parser is inside of them.
    let (mut js, _) = parse_page(
        "<body><div id=x><p>1<script>x.remove(); for (let i = 0; i < 100; i++) document.body.innerHTML = '<a><b></b></a>'.repeat(9)</script><b>2</b><script>document.body.innerHTML = '<h1></h1>'</script><b>3</b></div><h2>4",
        false,
        "",
    );
    // What went into the lost element is lost with it, as in other browsers.
    assert_eq!(body_of(&mut js), "<h1></h1><h2>4</h2>");
    let nodes = js.with_document(|d| d.node_count());
    js.collect_garbage();
    assert!(js.with_document(|d| d.node_count()) <= nodes);
    assert_eq!(js.with_document(|d| d.node_count()) < 20, true);

    // The body goes, then the root.
    for script in [
        "document.body.remove()",
        "document.documentElement.remove()",
        "document.documentElement.innerHTML = ''",
        "document.body.replaceWith(document.createElement('body'))",
    ] {
        let html = format!("<body><table><tr><td>a<script>{script}</script>b<td>c</table>d<p>e");
        let (mut js, _) = parse_page(&html, false, "");
        run(&mut js, "document.documentElement?.outerHTML");
        js.collect_garbage();
    }

    // A pin holds one node, and lets go.
    let (mut js, _) = page("<div id=x><p></p></div>");
    let x = js.with_document(|d| {
        d.descendants(d.root())
            .find(|&n| d.tag_name(n) == Some("div"))
            .unwrap()
    });
    js.pin_node(x);
    let html = "document.body.innerHTML = ''";
    run(&mut js, html);
    js.collect_garbage();
    assert!(js.with_document(|d| d.is_alive(x) && d.parent(x).is_none()));
    js.unpin_node(x);
    assert!(!js.with_document(|d| d.is_alive(x)));
}

#[test]
fn the_parser_works_like_script() {
    let before = "var log = [];
        customElements.define('x-a', class extends HTMLElement {
            constructor() { super(); log.push('new ' + this.id); }
            connectedCallback() { log.push('in ' + this.id + this.children.length); }
        });
        new MutationObserver((list) => { for (const r of list) log.push(r.type[0] + ':' + r.target.nodeName + '+' + [...r.addedNodes].map((n) => n.nodeName).join('/') + (r.oldValue ?? '')); })
            .observe(document, { subtree: true, childList: true, characterData: true, characterDataOldValue: true, attributes: true })";
    let (mut js, _) = parse_page(
        "<body><x-a id=1><b></b></x-a><p>te|xt</p><x-a id=2>",
        false,
        before,
    );
    assert_eq!(
        run(
            &mut js,
            "log.filter((s) => !/HEAD|comment|^c:#doc|^c:HTML/.test(s)).join(' ')"
        ),
        "new 1 in 11 c:BODY+X-A/P c:X-A+B c:P+#text new 2 in 20 c:#text+te c:BODY+X-A"
    );
    let mutations = js.take_mutations();
    assert!(!mutations.is_empty());

    // Misnested tags move what is there; text that was cut goes on.
    let (mut js, _) = parse_page(
        "<body><b id=b><p id=p><i>1</i>|</b>2|3</p><script></script><html lang=x><body class=y>|4",
        false,
        before,
    );
    assert_eq!(
        run(
            &mut js,
            "document.querySelector('script').remove(); document.body.outerHTML"
        ),
        "<body class=\"y\"><b id=\"b\"></b><p id=\"p\"><b id=\"b\"><i>1</i></b>23</p>4</body>"
    );
    let log = run(&mut js, "log.join(' ')");
    for want in ["c:P+B", "c:B+I", "c:BODY+P", "a:HTML+", "a:BODY+"] {
        assert!(format!("{log} ").contains(want), "{want} in {log}");
    }
    check(&mut js, &[
        ("[document.querySelector('.y') === document.body, p.isConnected, document.querySelector('i').isConnected, p.parentNode === document.body].join()", "true,true,true,true"),
        ("document.querySelectorAll('#b').length", "2"),
    ]);
}

#[test]
fn nonces_of_parsed_elements_are_hidden() {
    let (mut js, host) = parse_page(
        "<body><script nonce=n>document.write('<script nonce=n>var a = 1</scr' + 'ipt><script nonce=x>var b = 1</scr' + 'ipt><p nonce=q>')</script>",
        true,
        "",
    );
    check(
        &mut js,
        &[
            ("typeof a + typeof b", "numberundefined"),
            (
                "document.querySelectorAll('[nonce=n], [nonce=q]').length",
                "0",
            ),
            (
                "document.scripts[0].nonce + document.querySelector('p').nonce",
                "nq",
            ),
        ],
    );
    assert!(host.log.borrow().iter().any(|l| l == "nonce q"));
}

/// However script treats the tree, the parser and the indexes stay sound.
#[test]
fn hostile_scripts_between_the_steps() {
    let scripts = [
        "document.documentElement.append(...document.querySelectorAll('*'))",
        "document.body?.append(document.querySelector('b') ?? '')",
        "for (const e of [...document.querySelectorAll('*')].reverse()) e.remove()",
        "document.querySelector('table')?.replaceWith(...document.querySelectorAll('td'))",
        "document.documentElement.textContent = ''",
        "document.write('</b></p><table><b>x<tr></b>'); document.body.innerHTML += ''",
        "document.normalize(); for (const e of document.querySelectorAll('p, b, i')) e.id = 'q' + e.id",
        "document.write('<' ); document.write('b id=q>'); document.write('<!--')",
        "document.currentScript.parentNode.innerHTML = ''; document.write('<i>')",
        "",
    ];
    let markup = [
        "<b><p>",
        "<i id=q>",
        "</b>",
        "<table>t<tr><td>",
        "</table>",
        "</p>x",
        "<div><b>",
        "</div>",
        "<template><p>",
        "</template>",
        "<html a=b><body c=d>",
        "<select><option>",
        "-->",
    ];
    let mut seed = 1u32;
    let mut random = |n: usize| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (seed >> 16) as usize % n
    };
    for _ in 0..1500 {
        let mut html = String::new();
        for _ in 0..12 {
            html += markup[random(markup.len())];
            if random(3) == 0 {
                html += &format!("<script>{}</script>", scripts[random(scripts.len())]);
            }
            if random(4) == 0 {
                html += "|";
            }
        }
        let html = html.replace("var ", "");
        let (mut js, _) = parse_page(
            &html,
            false,
            "new MutationObserver(() => {}).observe(document, { subtree: true, childList: true })",
        );
        // The index agrees with a walk.
        let ok = run(
            &mut js,
            "{ const all = [...document.querySelectorAll('*')]; all.every((e) => e.isConnected && (!e.id || document.getElementById(e.id) === all.find((f) => f.id === e.id))) }",
        );
        assert_eq!(ok, "true", "{html}\n{}", run(&mut js, "[...document.querySelectorAll('*')].map((e) => [e.nodeName, e.id, e.isConnected, !e.id || document.getElementById(e.id) === [...document.querySelectorAll('*')].find((f) => f.id === e.id)]).join(' ') + document.documentElement?.outerHTML"));
        js.collect_garbage();
        let detached = js.with_document(|d| {
            let live = 1 + d.descendants(d.root()).count();
            d.node_count() - live
        });
        assert!(detached < 200, "{detached} {html}");
    }
}

// ----- activity -----

#[test]
fn background_timers_run_in_batches() {
    let (mut js, host) = page("");
    host.0.borrow_mut().unix_origin = Some(1e12);
    run(&mut js, "var n = 0, m = 0; setInterval(() => n++, 10); setTimeout(() => m++, 50); requestAnimationFrame(() => m += 10)");
    js.set_activity(Activity::Background {
        min_interval: 1000.0,
    });
    assert!(!js.wants_animation_frame());
    js.run_animation_frame();
    let mut wakes = Vec::new();
    while let Some(due) = js.next_timer_due().filter(|&t| t < 5000.0) {
        host.0.borrow_mut().now = due;
        js.run_until_idle(BUDGET);
        wakes.push(due);
    }
    assert_eq!(wakes, [10.0, 1010.0, 2010.0, 3010.0, 4010.0]);
    assert_eq!(run(&mut js, "n + ',' + m"), "5,1");
    // Requests and messages are not held up.
    run(
        &mut js,
        "const c = new MessageChannel(); c.port1.onmessage = () => m++; c.port2.postMessage(1)",
    );
    js.run_until_idle(BUDGET);
    assert_eq!(run(&mut js, "m"), "2");

    js.set_activity(Activity::Frozen);
    run(&mut js, "c.port2.postMessage(1); setTimeout(() => m++, 0)");
    host.0.borrow_mut().now = 60_000.0;
    assert_eq!(js.next_timer_due(), None);
    assert_eq!(js.run_until_idle(BUDGET), IdleState::Idle);
    assert_eq!(js.run_timers_at(70_000.0, BUDGET), IdleState::Idle);
    assert_eq!(run(&mut js, "n + ',' + m"), "5,2");

    js.set_activity(Activity::Active);
    assert!(js.wants_animation_frame());
    js.run_until_idle(BUDGET);
    js.run_animation_frame();
    // The interval does not catch up.
    assert_eq!(run(&mut js, "n + ',' + m"), "6,14");
}

#[test]
fn a_page_says_what_it_waits_for() {
    let (mut js, host) = page("");
    host.0.borrow_mut().online = true;
    let second = Duration::from_secs(1);
    assert!(js.pending(second).can_freeze());
    run(
        &mut js,
        "setInterval(() => {}, 60000); setTimeout(() => {}, 5000); requestAnimationFrame(() => {})",
    );
    let p = js.pending(second);
    assert!(p.can_freeze() && p.frames == 1);
    assert_eq!(js.pending(10 * second).timers, 1);
    assert_eq!(js.pending(100 * second).timers, 2);
    run(
        &mut js,
        "fetch('/x'); import('/m.js'); setInterval(() => {}, 500)",
    );
    let p = js.pending(second);
    assert_eq!((p.fetches, p.resources, p.timers), (1, 1, 1));
    assert!(!p.can_freeze());
    let id = host.0.borrow().fetches[0].id;
    js.complete_fetch(id, Err("no".into()));
    let p = js.pending(second);
    assert_eq!((p.tasks, p.fetches), (1, 0));
}

#[test]
fn low_memory_changes_nothing_for_the_page() {
    let (mut js, _) = page("<p class=a>x</p>");
    run(&mut js, "var l = document.getElementsByClassName('a'), g = new Array(1e6).fill(1.5); l.length; g = null; document.querySelector('p').title = 'long enough to be cached'");
    let before = js.memory_usage();
    assert!(before.heap_limit > before.heap_used);
    for pressure in [MemoryPressure::Moderate, MemoryPressure::Critical] {
        js.low_memory(pressure);
        assert_eq!(
            run(&mut js, "l.length + document.querySelector('.a').title"),
            "1long enough to be cached"
        );
    }
    assert!(js.memory_usage().heap_used + (4 << 20) < before.heap_used);
}

// ----- clocks -----

/// `Date`, `performance`, events, timers and frames agree, whether time is
/// skipped or passes.
#[test]
fn all_clocks_agree() {
    const AGREE: &str = "(() => { const p = performance.now(), d = Date.now(), e = new Event('x').timeStamp;
        return Math.abs(performance.timeOrigin + p - d) < TOLERANCE && Math.abs(e - p) < TOLERANCE && Math.abs(new Date() - d) < TOLERANCE; })()";
    let agree = AGREE.replace("TOLERANCE", "3");
    let (mut js, host) = page("");
    // The origin is asked for when a document starts.
    host.0.borrow_mut().unix_origin = Some(1.7e12);
    js.replace_document(Document::new(), "about:blank").unwrap();
    run(&mut js, &format!("var ok = [], frame; const f = () => ok.push({agree}); f(); setTimeout(f, 5e6); requestAnimationFrame((t) => {{ f(); frame = Math.abs(t - performance.now()) < 3; }})"));
    js.run_animation_frame();
    let due = js.next_timer_due().unwrap();
    js.run_timers_at(due, BUDGET);
    assert_eq!(run(&mut js, "ok.join() + frame"), "true,true,truetrue");
    assert_eq!(run(&mut js, "Math.round((Date.now() - 1.7e12) / 1e6)"), "5");

    // Real time, with the system's clock behind `Date`.
    let doc = Document::new();
    let agree = AGREE.replace("TOLERANCE", "50"); // the thread may have to wait
    let mut js = JsRuntime::new(
        JsConfig::default(),
        Box::new(lean_js::ConsoleHost),
        doc,
        "about:blank",
    )
    .unwrap();
    run(
        &mut js,
        &format!("var ok = []; const f = () => ok.push({agree}); f(); setTimeout(f, 20)"),
    );
    std::thread::sleep(Duration::from_millis(25));
    js.run_until_idle(BUDGET);
    assert_eq!(run(&mut js, "ok.join()"), "true,true");
}

#[test]
fn freed_nodes_are_known_for_longer() {
    let (mut js, _) = common::page("<body><div id=d></div>");
    let freed = |js: &mut JsRuntime, at: u64| js.with_view(|v| (v.version, v.freed_since(at).map(|f| f.collect::<Vec<_>>())));
    let fill = "d = document.getElementById('d'); d.innerHTML = '<i></i>'.repeat(6000)";
    run(&mut js, fill);
    let (at, first) = freed(&mut js, 0);
    assert_eq!(first, None, "nothing was noted before the first question");
    assert_eq!(freed(&mut js, at).1, Some(vec![]));
    let old = js.with_view(|v| v.document.descendants(v.document.root()).filter(|&n| v.document.tag_name(n) == Some("i")).collect::<Vec<_>>());
    run(&mut js, &fill.replace("i>", "b>"));
    run(&mut js, &format!("{fill}; d.innerHTML = ''; {fill}"));
    assert!(js.with_view(|v| v.changes_since(at).is_none()));
    let (next, gone) = freed(&mut js, at);
    let gone = gone.expect("known");
    assert!(old.iter().all(|n| gone.contains(n)));
    // What came after, without what was before.
    run(&mut js, "d.firstChild.remove()");
    js.collect_garbage();
    let (last, one) = freed(&mut js, next);
    assert_eq!(one.map(|f| f.len()), Some(1));
    run(&mut js, "d.firstChild.remove()");
    js.collect_garbage();
    assert_eq!(freed(&mut js, last).1.map(|f| f.len()), Some(1));
    assert_eq!(freed(&mut js, at).1, None, "read, and so forgotten");
    // Too many, and then it goes on.
    for _ in 0..18 {
        run(&mut js, fill);
    }
    let (at, all) = freed(&mut js, next);
    assert_eq!(all, None);
    run(&mut js, "d.innerHTML = ''");
    assert_eq!(freed(&mut js, at).1.map(|f| f.len()), Some(6000));
    js.replace_document(lean_dom::parse_html(b"<p>", None), "about:blank")
        .unwrap();
    assert_eq!(freed(&mut js, at).1, None);
}
