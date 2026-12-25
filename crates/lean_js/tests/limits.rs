//! A page that asks for too much gets errors; the process and the runtime
//! live on.
mod common;
use std::time::{Duration, Instant};

use common::{check, page, page_with, run, TestHost};
use lean_js::{JsConfig, JsErrorKind, JsLimits, JsRuntime};

const LONG: Duration = Duration::from_secs(5);

fn limited(limits: JsLimits, html: &str) -> (JsRuntime, TestHost) {
    page_with(
        JsConfig {
            limits,
            ..JsConfig::default()
        },
        html,
    )
}

/// Stops the runtime from another thread after a moment.
fn stop_soon(js: &JsRuntime) -> std::thread::JoinHandle<()> {
    let handle = js.interrupt_handle();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        handle.interrupt();
    })
}

#[test]
fn endless_scripts_can_be_stopped() {
    let sources = [
        "for (;;) {}",
        // Microtasks that make microtasks.
        "(function f() { Promise.resolve().then(f) })()",
        // Inside native functions that call back.
        "document.body.onclick = () => { for (;;) {} }; document.body.click()",
        "for (;;) document.createElement('p').innerHTML = '<b>x'",
        "for (;;) try { throw 1 } catch {} finally { continue }",
        "new Proxy({}, { get() { for (;;) {} } }).x",
        "new MutationObserver(() => { document.body.append('x') }).observe(document.body, { childList: true });
         document.body.append('y'); for (;;) {}",
        "eval('for (;;) {}')",
        "onerror = () => { for (;;) {} }; setTimeout(() => { throw 1 })",
        "addEventListener('unhandledrejection', () => { for (;;) {} }); Promise.reject(1)",
    ];
    for source in sources {
        let (mut js, host) = page("<body>");
        assert!(js.uses_snapshot());
        let thread = stop_soon(&js);
        let start = Instant::now();
        let result = js.eval(source, "loop.js");
        js.run_until_idle(LONG);
        thread.join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(4), "{source}");
        let kinds: Vec<_> = host.0.borrow().errors.iter().map(|e| e.kind).collect();
        let stopped = matches!(&result, Err(e) if e.kind == JsErrorKind::Terminated)
            || kinds.contains(&JsErrorKind::Terminated);
        assert!(stopped, "{source}: {result:?} {kinds:?}");
        js.clear_interrupt();
        check(&mut js, &[("1 + 1", "2")]);
    }
}

/// An interrupt ends all script that waits for the one that hung, and the host
/// hears of it once.
#[test]
fn an_interrupt_goes_through_all_levels() {
    let hangs = [
        "document.body.click()",
        "document.body.append(document.createElement('x-h'))",
        "document.body.innerHTML = '<x-h></x-h>'",
        "document.body.dispatchEvent(new Event('click'))",
        "document.createTreeWalker(document, 1, () => { for (;;) {} }).nextNode()",
        "[1].forEach(() => document.body.click())",
        "document.body.title = { toString() { document.body.click(); return '' } }",
    ];
    for hang in hangs {
        let (mut js, host) = page("<body>");
        run(&mut js, "on = 0; customElements.define('x-h', class extends HTMLElement { connectedCallback() { for (;;) {} } }); document.body.onclick = () => { for (;;) {} }");
        let thread = stop_soon(&js);
        let result = js.eval(&format!("{hang}; on = 1; for (let i = 0; i < 1e6; i++) on++"), "page.js");
        thread.join().unwrap();
        assert!(matches!(&result, Err(e) if e.kind == JsErrorKind::Terminated), "{hang}: {result:?}");
        assert_eq!(host.0.borrow().errors.len(), 0, "{hang}");
        check(&mut js, &[("on", "0"), ("1 + 1", "2")]);
        // From the loop there is nobody to tell but the host.
        run(&mut js, &format!("setTimeout(() => {{ {hang}; on = 1 }})"));
        host.0.borrow_mut().now += 10.0;
        let thread = stop_soon(&js);
        js.run_until_idle(Duration::from_secs(10));
        thread.join().unwrap();
        let kinds: Vec<_> = host.0.borrow().errors.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, [JsErrorKind::Terminated], "{hang}");
        check(&mut js, &[("on", "0")]);
        // Nothing that was under way counts as such any more.
        check(&mut js, &[
            ("document.body.onclick = () => on++; document.body.click(); on + String(window.event)", "1undefined"),
            ("customElements.define('x-n', class extends HTMLElement {}); new (customElements.get('x-n'))().localName", "x-n"),
        ]);
    }
}

/// An upgrade that hangs leaves no element behind for another constructor.
#[test]
fn a_stopped_constructor() {
    let (mut js, _) = page("<body><x-a id=a></x-a>");
    let thread = stop_soon(&js);
    let result = js.eval("customElements.define('x-a', class extends HTMLElement { constructor() { for (;;) {} } })", "t.js");
    thread.join().unwrap();
    assert!(matches!(result, Err(e) if e.kind == JsErrorKind::Terminated));
    check(&mut js, &[("customElements.define('x-b', class extends HTMLElement {}); b = new (customElements.get('x-b'))(); (b === a) + b.localName", "falsex-b")]);
}

#[test]
fn memory_bombs_hit_the_limit() {
    let sources = [
        "const a = []; for (;;) a.push(new Array(1000).fill(1.5))",
        "let s = 'x'; const keep = []; for (;;) { s += s + Math.random(); keep.push(s.slice(1) + 'y') }",
        "const m = new Map(); for (let i = 0; ; i++) m.set(i, { i })",
        "function f() { Promise.resolve().then(f); Promise.resolve(new Array(1000).fill(0.5)).then((x) => keep.push(x)) }
         var keep = []; f()",
        "const b = []; for (;;) b.push(new Uint8Array(1 << 24))",
        "const s = new Set(); for (let i = 0; ; i++) s.add(i)",
        "var kept = []; const a = new Array(4e6).fill(1.5); for (;;) kept.push(a.slice())",
        "const o = {}; for (let i = 0; ; i++) o['k' + i] = i",
        "[...'x'.repeat(1 << 23)].map((x) => [x])",
        "JSON.parse('[' + '[],'.repeat(1 << 22) + '[]]')",
    ];
    for source in sources {
        let (mut js, _) = page_with(
            JsConfig {
                max_old_space: Some(64 << 20),
                ..JsConfig::default()
            },
            "",
        );
        assert!(js.uses_snapshot());
        // The last resort, should one of these end in an exception the source
        // does not stop at.
        let result = js.eval(source, "bomb.js");
        js.run_until_idle(LONG);
        println!("{result:?}");
        check(&mut js, &[("1 + 1", "2")]);
    }
}

#[test]
fn every_task_may_run_into_the_limit() {
    let (mut js, host) = page_with(
        JsConfig {
            max_old_space: Some(32 << 20),
            ..JsConfig::default()
        },
        "",
    );
    js.eval(
        "for (let i = 0; i < 12; i++) setTimeout(() => { const m = new Map(); for (let i = 0; ; i++) m.set(i, i) })",
        "a",
    )
    .unwrap();
    js.run_until_idle(Duration::from_secs(60));
    assert_eq!(host.0.borrow().errors.len(), 12);
    check(&mut js, &[("1 + 1", "2")]);
}

#[test]
fn deep_recursion_is_an_exception() {
    let (mut js, _) = page("<body><div id=d></div>");
    assert!(js.uses_snapshot());
    for source in [
        "(function f() { f() })()",
        "(function f(x) { return JSON.stringify({ toJSON: () => f(x) }) })()",
        "document.body.onclick = () => document.body.click(); document.body.click(); throw 1",
        "class X extends HTMLElement { connectedCallback() { document.body.append(new X()) } }
         customElements.define('x-deep', X); document.body.append(new X()); throw 1",
        // Inline scripts run inside the call that inserts them.
        "window.nest = () => { const s = document.createElement('script'); s.textContent = 'nest()';
           document.body.append(s) }; nest(); throw 1",
        "window.write = () => { document.write('<script>write()</' + 'script>') }; write(); throw 1",
        "let o = {}; for (let i = 0; i < 1e5; i++) o = { o }; structuredClone(o)",
        "let a = []; for (let i = 0; i < 1e5; i++) a = [a]; a.flat(Infinity)",
        "(function f() { setAttribute = 1; document.getElementById('d').innerHTML = '<p>'; [1].forEach(f) })()",
        "const e = {}; e.toString = () => document.createElement(e); document.createElement(e)",
    ] {
        let result = js.eval(source, "deep.js");
        assert!(result.is_err(), "{source}: {result:?}");
        js.run_until_idle(LONG);
        js.replace_document(lean_dom::parse_html(b"<body><div id=d></div>", None), "https://example.com/")
            .unwrap();
    }
    check(&mut js, &[("1 + 1", "2")]);
}

#[test]
fn deep_trees_do_not_use_the_stack() {
    let (mut js, _) = page("<body><div id=d></div>");
    check(
        &mut js,
        &[
            (
                "var d = document.getElementById('d'), n = d;
                 for (let i = 0; i < 50000; i++) n = n.appendChild(document.createElement('i'));
                 d.cloneNode(true).getElementsByTagName('i').length",
                "50000",
            ),
            ("d.textContent.length + d.innerHTML.length", "350000"),
            ("d.innerHTML = '<b>'.repeat(5000); d.textContent", ""),
            ("d.querySelectorAll('b').length > 0", "true"),
            ("d.innerHTML = '<div>'.repeat(5000); d.remove(); 1", "1"),
            ("d.innerHTML = '<template>'.repeat(2000); 1", "1"),
        ],
    );
    js.collect_garbage();
}

#[test]
fn timers_and_requests_are_counted() {
    let limits = JsLimits {
        timers: 10,
        fetches: 3,
        ..JsLimits::default()
    };
    let (mut js, host) = limited(limits, "");
    host.0.borrow_mut().online = true;
    let flood = |f: &str| {
        format!("{{ let n = 0; try {{ for (; n < 100; n++) {f} }} catch (e) {{ n += e.name }} n }}")
    };
    check(
        &mut js,
        &[
            (&flood("setTimeout(() => {}, 1000)"), "10QuotaExceededError"),
            (
                &flood("requestAnimationFrame(() => {})"),
                "10QuotaExceededError",
            ),
            // Those that are gone do not count.
            ("for (let i = 0; i < 1000; i++) clearTimeout(i); 0", "0"),
            (&flood("clearTimeout(setTimeout(() => {}, 1000))"), "100"),
            (
                &flood("setInterval(() => {}, 1000)"),
                "10QuotaExceededError",
            ),
        ],
    );
    js.eval(
        "var why = []; for (let i = 0; i < 5; i++) fetch('/' + i).catch((e) => why.push(e.message))",
        "a",
    )
    .unwrap();
    js.run_until_idle(LONG);
    check(
        &mut js,
        &[(
            "why.length + why[0]",
            "2Failed to fetch: too many requests at a time",
        )],
    );
    let id = host.0.borrow().fetches[0].id;
    js.complete_fetch(id, Err("gone".into()));
    js.eval("fetch('/again')", "a").unwrap();
    js.run_until_idle(LONG);
    assert_eq!(host.0.borrow().fetches.len(), 4);
}

#[test]
fn a_timer_flood_is_over_soon() {
    let (mut js, _) = page("");
    let start = Instant::now();
    let source =
        "var n = 0; try { for (;;) { setTimeout(() => {}); n++ } } catch (e) { e.name + n }";
    check(&mut js, &[(source, "QuotaExceededError50000")]);
    js.run_until_idle(LONG);
    assert!(!js.has_pending_timers());
    // A promise that nobody handles costs the same, however many there are.
    js.eval(
        "for (let i = 0; i < 100000; i++) { const p = Promise.reject(i); p.catch(() => {}) }",
        "a",
    )
    .unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn nodes_are_counted() {
    let limits = JsLimits {
        nodes_per_task: 1000,
        nodes: 3000,
        ..JsLimits::default()
    };
    let (mut js, _) = limited(limits, "<body><div id=d></div>");
    let flood = |f: &str| {
        format!("{{ let n = 0; try {{ for (; n < 5000; n++) {f} }} catch (e) {{ n = e.name }} n }}")
    };
    for f in [
        "document.createElement('p')",
        "document.createElementNS('a', 'p')",
        "document.createTextNode('p')",
        "document.createComment('p')",
        "document.createDocumentFragment()",
        "document.body.append('x')",
        "document.body.cloneNode(true)",
        "document.getElementById('d').textContent = n",
        "document.getElementById('d').innerHTML = '<p>x'",
        "document.getElementById('d').insertAdjacentHTML('beforeend', '<p>x')",
        "document.write('<p>x')",
        "document.createRange().createContextualFragment('<p>x')",
        "new DOMParser().parseFromString('<p>x', 'text/html')",
    ] {
        check(&mut js, &[(&flood(f), "QuotaExceededError")]);
        js.collect_garbage();
        js.run_until_idle(LONG);
    }
    // One long piece of markup is refused before it is parsed.
    js.eval("document.body.innerHTML = '<div id=d></div>'", "a")
        .unwrap();
    check(
        &mut js,
        &[(
            "try { d.innerHTML = '<p>x'.repeat(2000) } catch (e) { e.name + d.childNodes.length }",
            "QuotaExceededError0",
        )],
    );
    // Small tasks add up to the other limit.
    let mut last = String::new();
    for _ in 0..10 {
        last = run(&mut js, "try { for (let i = 0; i < 500; i++) document.body.append(document.createElement('p')); 'ok' } catch (e) { e.name }");
    }
    assert_eq!(last, "QuotaExceededError");
    assert!(js.with_document(|d| d.node_count()) <= 3000);
    check(&mut js, &[("document.body.replaceChildren(); 1", "1")]);
    js.collect_garbage();
    check(&mut js, &[("document.createElement('p').tagName", "P")]);
}

#[test]
fn misnested_formatting_does_not_explode() {
    let (mut js, _) = page("<body><div id=d></div>");
    let start = Instant::now();
    js.eval(
        "document.getElementById('d').innerHTML = '<b><i><u><s><em>'.repeat(200) + '<p>x</b></i>'.repeat(2000)",
        "a",
    )
    .unwrap();
    let nodes = js.with_document(|d| d.node_count());
    println!("{nodes} nodes in {:?}", start.elapsed());
    assert!(nodes < 2_000_000);
    // A few hundred kilobytes that would become a hundred million nodes, and
    // some that would keep the parser busy for minutes.
    check(
        &mut js,
        &[
            (
                "var d = document.getElementById('d'), open = ''; for (let i = 0; i < 10000; i++) open += `<b id=${i}>`;
                 try { d.innerHTML = `<p>${open}</p>` + '<p>x</p>'.repeat(10000) } catch (e) { e.name }",
                "QuotaExceededError",
            ),
            ("try { d.innerHTML = '<div>'.repeat(1e6) } catch (e) { e.name }", "QuotaExceededError"),
        ],
    );
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn strings_and_source_text_are_counted() {
    let limits = JsLimits {
        string: 2000,
        script_source: 10_000,
        ..JsLimits::default()
    };
    let (mut js, _) = limited(limits, "<body>");
    check(
        &mut js,
        &[
            ("var long = 'x'.repeat(2001), t = (f) => { try { f(); return 'ok' } catch (e) { return e.name } }; 0", "0"),
            ("t(() => { document.body.title = 'x'.repeat(2000) })", "ok"),
            ("t(() => { document.body.title = long })", "RangeError"),
            ("t(() => document.createTextNode(long))", "RangeError"),
            ("t(() => { document.body.textContent = long })", "RangeError"),
            ("t(() => { document.body.innerHTML = long })", "RangeError"),
            ("t(() => document.querySelector(long))", "RangeError"),
            ("t(() => atob(long))", "RangeError"),
            ("t(() => new URL(long, location.href))", "RangeError"),
            ("t(() => { location.hash = long })", "RangeError"),
        ],
    );
    js.eval(
        "var n = 0, why; function add() { const s = document.createElement('script'); s.textContent = 'n++;' + ' '.repeat(900);
           document.body.append(s) } onerror = (m) => { why = m; return true }",
        "a",
    )
    .unwrap();
    js.eval("for (let i = 0; i < 20; i++) add()", "a").unwrap();
    // The embedder's evaluation has had its share as well.
    let n: u32 = run(&mut js, "n").replace('!', "").parse().unwrap_or(0);
    println!("{n}");
    assert!(js.eval("1", "a").is_err() || (1..12).contains(&n));
}

/// V8 asks for memory only once before it ends the process, and it used to get
/// too little if an array buffer had been refused before.
#[test]
fn a_full_heap_after_a_refused_buffer_ends_only_the_script() {
    let bomb = || {
        let config = JsConfig {
            max_old_space: Some(64 << 20),
            // Much comes into the old space at a time.
            semi_space: Some(16 << 20),
            max_array_buffers: 1 << 20,
            ..JsConfig::default()
        };
        let (mut js, _) = page_with(config, "");
        let limit = js.memory_usage().heap_limit;
        let refused = "var n = 0; for (let i = 0; i < 40; i++) try { new ArrayBuffer(1e8) } catch (e) { n += e instanceof RangeError } n";
        for _ in 0..3 {
            check(&mut js, &[(refused, "40")]);
            let full = js.eval("var a = []; for (;;) a.push(new Array(1e4).fill({}))", "");
            assert_eq!(full.unwrap_err().kind, JsErrorKind::OutOfMemory);
            check(&mut js, &[("a = null; 1 + 1", "2")]);
        }
        // Refusals do not make the heap larger, nor do they end a script.
        check(&mut js, &[(&format!("{refused}; for (let i = 0; i < 1e6; i++) n += [i].length; n"), "1000040")]);
        assert!(js.memory_usage().heap_limit <= limit + (16 << 20));
    };
    // Busy machines are where it happens.
    std::thread::scope(|scope| (0..12).for_each(|_| _ = scope.spawn(bomb)));
}

/// One callback after the other fills the heap, inside of one call.
#[test]
fn nothing_runs_after_the_script_that_filled_the_heap() {
    const FILL: &str = "for (;;) a.push(new Array(1e4).fill({}))";
    let sources = [
        format!("class X extends HTMLElement {{ connectedCallback() {{ calls++; {FILL} }} }}
                 customElements.define('x-x', X); document.body.innerHTML = '<x-x></x-x>'.repeat(50)"),
        format!("for (let i = 0; i < 50; i++) document.addEventListener('x', () => {{ calls++; {FILL} }});
                 document.dispatchEvent(new Event('x'))"),
        format!("for (let i = 0; i < 50; i++) queueMicrotask(() => {{ calls++; {FILL} }})"),
        format!("function f() {{ calls++; try {{ {FILL} }} finally {{ f() }} }} f()"),
    ];
    for source in &sources {
        let config = JsConfig {
            max_old_space: Some(32 << 20),
            ..JsConfig::default()
        };
        let (mut js, _) = page_with(config, "<body>");
        js.eval("var a = [], calls = 0", "").unwrap();
        _ = js.eval(source, "");
        js.run_until_idle(LONG);
        check(&mut js, &[("a = null; calls", "1")]);
        // The page goes on.
        check(&mut js, &[("var p = 0; Promise.resolve().then(() => p = 1); 0", "0"), ("p", "1")]);
    }
}

/// V8 needs memory for the buffers of small typed arrays, or ends the process.
#[test]
fn small_arrays_have_a_buffer_when_none_is_left() {
    let config = JsConfig {
        max_array_buffers: 1 << 20,
        ..JsConfig::default()
    };
    let (mut js, _) = page_with(config, "");
    let source = "const all = []; for (const n of [1 << 16, 1 << 8, 65]) try { for (;;) all.push(new ArrayBuffer(n)) } catch {}
         for (let i = 0; i < 100; i++) { const a = new Uint8Array(60).fill(7); structuredClone(a); crypto.getRandomValues(a); all.push(a.buffer) }
         let over; try { new ArrayBuffer(1000) } catch (e) { over = e.name }
         all.at(-1).byteLength + over";
    assert_eq!(js.eval(source, "").unwrap().to_string(), "60RangeError");
}

/// V8 has 256 MB of addresses for machine code, and ends the process if a
/// regular expression finds no room there.
#[test]
fn much_machine_code_ends_only_the_script() {
    let kinds = [
        // Just over the size from which each takes 256 KB of addresses.
        "new RegExp('(?:' + '(?:ab|c){1,9}'.repeat(300) + i + ')')",
        "new RegExp('(?:(?:(?:ab|cd|ef){1,9}x){1,9}y){1,9}' + i)",
        "new RegExp('(?:' + 'ab|'.repeat(1e4) + i + ')')",
    ];
    // Other things in the heap make collections rare.
    for (kind, others) in kinds.iter().zip([1000, 0, 3000]) {
        let config = JsConfig {
            max_old_space: Some(512 << 20),
            semi_space: Some(2 << 20),
            ..JsConfig::default()
        };
        let (mut js, _) = page_with(config, "");
        let fill = format!("var a = [], f = []; for (let i = 0; i < {others}; i++) f.push(new Array(1e4).fill(i)); 0");
        js.eval(&fill, "").unwrap();
        // Those that nobody needs any more are no reason to stop.
        let garbage = format!("for (let i = 0; i < 300; i++) {kind}.test('ab'); 1");
        check(&mut js, &[(&garbage, "1")]);
        let full = js.eval(&format!("for (let i = 0;; i++) {{ a.push({kind}); a[i].test('ab') }}"), "");
        assert_eq!(full.unwrap_err().kind, JsErrorKind::OutOfMemory, "{kind}");
        check(&mut js, &[("a = f = null; /a+/.test('caat')", "true")]);
    }
}

/// The heap is cleaned up after a script that filled it, while V8 still
/// compiles functions of that script on other threads.
#[test]
fn a_heap_fills_while_functions_are_compiled() {
    let fill = || {
        for round in 0..12 {
            let config = JsConfig {
                max_old_space: Some(32 << 20),
                ..JsConfig::default()
            };
            let (mut js, _) = page_with(config, "");
            for part in 0..3 {
                let source = format!(
                    "var a = [], s = 0;
                     for (let i = 0; i < {}; i++) {{
                         const f = new Function('n', `let t = {part}; for (let k = 0; k < n; k++) t = (t * 31 + k + ${{i}}) | 0; return t`);
                         for (let k = 0; k < 40; k++) s += f(100);
                         a.push(f);
                     }}
                     for (;;) a.push(new Array(1e4).fill({{}}))",
                    20 + round * 40
                );
                let full = js.eval(&source, "");
                assert_eq!(full.unwrap_err().kind, JsErrorKind::OutOfMemory);
                js.memory_usage();
                check(&mut js, &[("a = null; 1 + 1", "2")]);
            }
        }
    };
    std::thread::scope(|scope| (0..4).for_each(|_| _ = scope.spawn(fill)));
}

/// Several pages of a process have their heap full at once, and keep it. V8 has
/// two threads for all of them, so what it does there takes long.
#[test]
fn several_heaps_are_full_at_once() {
    // Arrays alone, and functions that all three compilers are busy with.
    const ARRAYS: &str = "for (;;) a.push(new Array(1e4).fill({}))";
    const FUNCTIONS: &str = "for (let i = a.length;; i++) {
        const f = new Function('n', `let t = ${i}; for (let k = 0; k < n; k++) t = (t * 31 + k) | 0; return t`);
        for (let k = 0; k < 60; k++) f(300);
        a.push(f, new Array(1e4).fill({}));
    }";
    let live = |fill: &str| {
        for _ in 0..3 {
            let config = JsConfig {
                max_old_space: Some(48 << 20),
                ..JsConfig::default()
            };
            let (mut js, _) = page_with(config, "");
            js.eval("var a = []", "").unwrap();
            for _ in 0..5 {
                let full = js.eval(fill, "");
                assert_eq!(full.unwrap_err().kind, JsErrorKind::OutOfMemory);
                // What handles are for: they would show if they were overwritten.
                js.memory_usage();
                js.with_document(|d| assert!(d.is_alive(d.root())));
            }
            js.replace_document(lean_dom::Document::new(), "https://example.com/").unwrap();
            check(&mut js, &[("var b = [1, { c: 'x' }]; b.push(typeof a); JSON.stringify(b)", "[1,{\"c\":\"x\"},\"undefined\"]")]);
        }
    };
    let live = &live;
    std::thread::scope(|scope| {
        for fill in [ARRAYS, FUNCTIONS, FUNCTIONS] {
            scope.spawn(move || live(fill));
        }
    });
}

/// V8 gives a heap that is still full after it was cleaned up a higher limit.
/// All heaps of a process share 4 GB, and it ends when they are used up.
#[test]
fn a_page_cannot_raise_its_limit() {
    const FILL: &str = "for (;;) a.push(new Array(1e4).fill({}))";
    let config = || JsConfig {
        max_old_space: Some(32 << 20),
        ..JsConfig::default()
    };
    // By filling the heap time and again,
    let (mut js, _) = page_with(config(), "");
    for i in 0..15 {
        let full = js.eval(&format!("var a = []; {FILL}"), "");
        assert_eq!(full.unwrap_err().kind, JsErrorKind::OutOfMemory);
        let m = js.memory_usage();
        assert!(m.heap_used < 200 << 20, "{i}: {} MB", m.heap_used >> 20);
        check(&mut js, &[("a = null; 1 + 1", "2")]);
    }
    js.collect_garbage();
    js.collect_garbage();
    assert!(js.memory_usage().heap_limit < 200 << 20);
    // nor by keeping all of it: no script runs any more then.
    let (mut js, _) = page_with(config(), "");
    js.eval("var a = [], ran = 0; setInterval(() => ran++, 1)", "").unwrap();
    let mut most = 0;
    for _ in 0..40 {
        assert_eq!(js.eval(FILL, "").unwrap_err().kind, JsErrorKind::OutOfMemory);
        most = js.memory_usage().heap_used >> 20;
    }
    assert!((500..900).contains(&most), "{most} MB");
    assert_eq!(js.eval("1", "").unwrap_err().kind, JsErrorKind::OutOfMemory);
    js.run_until_idle(Duration::from_millis(50));
    js.collect_garbage();
    // The next document has nothing to do with it.
    js.replace_document(lean_dom::Document::new(), "https://example.com/").unwrap();
    check(&mut js, &[("1 + 1", "2")]);
    assert!(js.eval(&format!("var a = []; {FILL}"), "").is_err());
    check(&mut js, &[("a = null; 1 + 1", "2")]);
}
