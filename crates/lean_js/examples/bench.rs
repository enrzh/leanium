//! Measurements for the memory and speed goals of `lean_js`.
//!
//!     cargo run --release -p lean_js --example bench
//!
//! Every configuration runs in a process of its own, because V8's flags are
//! process-wide and so that memory numbers do not mix. Run with
//! `one <jit|jitless> <default|small> <startup|micro|dom|framed> [rounds]` for a
//! single one (`framed` is `dom` in a page with a frame that has script), or with `html` for a page that runs the suites in a browser.

#[macro_use]
#[path = "../tests/common/free.rs"]
mod free;

use std::process::Command;
use std::time::{Duration, Instant};

use lean_js::{ConsoleHost, FrameId, FrameInit, JsConfig, JsHost, JsMode, JsRuntime, LogLevel, WorkerRequest};

const MICRO: &[(&str, &str)] = &[
    (
        "numeric loop",
        "let s = 0; for (let i = 0; i < 3e7; i++) s = (s + i * 3) % 1000003; s",
    ),
    (
        "string building",
        "let s = ''; for (let i = 0; i < 1e6; i++) s += String.fromCharCode(97 + i % 26); s.length + s.charCodeAt(5e5)",
    ),
    (
        "array sort",
        "let x = 1; const a = Array.from({ length: 2e5 }, () => (x = x * 16807 % 2147483647)); a.sort((p, q) => p - q); a[0]",
    ),
    (
        "property access",
        "const o = { a: 1, b: 2, c: { d: 3 } }; let s = 0; for (let i = 0; i < 1e7; i++) { o.a = i & 7; s += o.a + o.b + o.c.d; } s",
    ),
    (
        "json",
        "const d = Array.from({ length: 2e4 }, (_, i) => ({ id: i, name: 'n' + i, tags: ['a', 'b'], v: i / 3 })); let n = 0; for (let i = 0; i < 5; i++) n += JSON.parse(JSON.stringify(d)).length; n",
    ),
    (
        "regex",
        "const t = 'the quick brown fox 12345 jumps over 67 lazy dogs '.repeat(2e4); let n = 0; for (const m of t.matchAll(/([a-z]+) (\\d+)/g)) n += m[2].length; n + t.replace(/o/g, '0').length",
    ),
];

const DOM: &[(&str, &str)] = &[
    (
        "create+append 10k",
        "const r = document.createElement('div'); document.body.appendChild(r); for (let i = 0; i < 1e4; i++) r.appendChild(document.createElement('div')); r.remove(); r.childNodes.length",
    ),
    (
        "create+append 100k",
        "var root = document.createElement('div'); document.body.appendChild(root); for (let i = 0; i < 1e5; i++) { root.appendChild(document.createElement(i % 10 ? 'div' : 'span')); } root.childNodes.length",
    ),
    (
        "setAttribute 100k",
        "for (let e = root.firstChild, i = 0; e; e = e.nextSibling, i++) e.setAttribute('class', i % 2 ? 'odd' : 'even'); 1",
    ),
    (
        "getAttribute 1M (one element)",
        "{ const e = root.firstChild; e.setAttribute('data-k', 'value'); let n = 0; for (let i = 0; i < 1e6; i++) n += e.getAttribute('data-k').length; n }",
    ),
    (
        "getAttribute 1M (100k elements)",
        "{ let n = 0; for (let j = 0; j < 10; j++) for (let e = root.firstChild; e; e = e.nextSibling) n += e.getAttribute('class').length; n }",
    ),
    (
        "walk 1M nextSibling",
        "{ let n = 0; for (let j = 0; j < 10; j++) for (let e = root.firstChild; e; e = e.nextSibling) n++; n }",
    ),
    ("querySelectorAll('span') of 100k", "document.querySelectorAll('span').length"),
    ("querySelectorAll('div > .odd') of 100k", "document.querySelectorAll('div > .odd').length"),
    (
        "textContent write 100k",
        "for (let e = root.firstChild, i = 0; e; e = e.nextSibling, i++) e.textContent = 'text ' + i; 1",
    ),
    (
        "textContent rewrite 100k",
        "for (let e = root.firstChild, i = 0; e; e = e.nextSibling, i++) e.textContent = 'next ' + i; 1",
    ),
    (
        "dispatchEvent 100k",
        "{ let n = 0; const e = root.firstChild; e.addEventListener('x', () => n++); for (let i = 0; i < 1e5; i++) e.dispatchEvent(new Event('x', { bubbles: true })); n }",
    ),
];

/// Workloads that look like what UI frameworks do to a table of rows. They
/// share their variables (`var`) and run in the order given.
const FRAMEWORK: &[(&str, &str)] = &[
    (
        "rows: create 10k x 3 cells + attrs",
        "var table = document.createElement('table'), tbody = document.createElement('tbody'); table.appendChild(tbody); document.body.appendChild(table); \
         var makeRows = (n, from) => { const f = document.createDocumentFragment(); for (let i = 0; i < n; i++) { const tr = document.createElement('tr'); tr.setAttribute('data-id', String(from + i)); tr.className = i % 2 ? 'odd' : 'even'; for (let c = 0; c < 3; c++) { const td = document.createElement('td'); td.setAttribute('data-c', c); td.textContent = 'cell ' + (from + i) + ':' + c; tr.appendChild(td); } f.appendChild(tr); } return f; }; \
         tbody.appendChild(makeRows(10000, 0)); tbody.childNodes.length",
    ),
    (
        "rows: replace all 10k",
        "const fresh = makeRows(10000, 10000); tbody.textContent = ''; tbody.appendChild(fresh); tbody.firstChild.getAttribute('data-id') + tbody.children.length",
    ),
    (
        "rows: toggle class on every 10th x20",
        "{ const rows = tbody.children; let on = 0; for (let r = 0; r < 20; r++) for (let i = 0; i < rows.length; i += 10) { rows[i].classList.toggle('sel'); on += rows[i].classList.contains('sel') ? 1 : 0; } on }",
    ),
    (
        "rows: attribute + dataset reads 10k x 5",
        "{ let n = 0; for (let r = 0; r < 5; r++) for (let e = tbody.firstChild; e; e = e.nextSibling) n += e.getAttribute('data-id').length + e.dataset.id.length + e.className.length + (e.hasAttribute('data-x') ? 1 : 0); n }",
    ),
    (
        "keyed reorder of 1k rows x10",
        "{ const ul = document.createElement('ul'); document.body.appendChild(ul); const byKey = new Map(); const keys = []; for (let i = 0; i < 1000; i++) { const li = document.createElement('li'); li.textContent = 'row ' + i; byKey.set(i, li); keys.push(i); ul.appendChild(li); } \
         let seed = 7, moved = 0; for (let round = 0; round < 10; round++) { for (let i = keys.length - 1; i > 0; i--) { seed = seed * 16807 % 2147483647; const j = seed % (i + 1); [keys[i], keys[j]] = [keys[j], keys[i]]; } \
         for (let i = 0; i < keys.length; i++) { const el = byKey.get(keys[i]); const at = ul.childNodes[i]; if (at !== el) { ul.insertBefore(el, at); moved++; } } } ul.remove(); moved > 0 && ul.childNodes.length }",
    ),
    (
        "innerHTML of a 1k-row table x10",
        "{ let html = ''; for (let i = 0; i < 1000; i++) html += '<tr class=\"r\"><td>' + i + '</td><td>name ' + i + '</td><td><a href=\"#' + i + '\">link</a></td></tr>'; const t = document.createElement('tbody'); for (let r = 0; r < 10; r++) t.innerHTML = html; t.rows ? 0 : t.children.length }",
    ),
    (
        "dispatch through 20 ancestors x10k",
        "{ let leaf = document.body; const chain = []; for (let i = 0; i < 20; i++) { const d = document.createElement('div'); leaf.appendChild(d); chain.push(d); leaf = d; } let n = 0; for (const d of chain) d.addEventListener('ping', () => n++); for (let i = 0; i < 1e4; i++) leaf.dispatchEvent(new Event('ping', { bubbles: true })); n }",
    ),
    (
        "rows: remove all 10k one by one",
        "{ let n = 0; while (tbody.firstChild) { tbody.removeChild(tbody.firstChild); n++; } n }",
    ),
];

/// Cost of single native calls, 1M each, to see what a binding call costs.
const NATIVES: &[(&str, &str)] = &[
    (
        "setup",
        "var e = document.createElement('div'); e.setAttribute('data-k', 'value'); e.setAttribute('class', 'a b c'); e.id = 'x'; e.appendChild(document.createElement('span')); document.body.appendChild(e); var s = 0; 1",
    ),
    ("nodeType getter 1M", "for (let i = 0; i < 1e6; i++) s += e.nodeType; s"),
    ("hasAttributes() 1M", "for (let i = 0; i < 1e6; i++) s += e.hasAttributes() ? 1 : 0; s"),
    ("getAttribute hit 1M", "for (let i = 0; i < 1e6; i++) s += e.getAttribute('data-k').length; s"),
    ("getAttribute miss 1M", "for (let i = 0; i < 1e6; i++) s += e.getAttribute('data-none') === null ? 1 : 0; s"),
    ("getAttribute built name 1M", "for (let i = 0; i < 1e6; i++) s += e.getAttribute('data-' + 'k').length; s"),
    ("id getter 1M", "for (let i = 0; i < 1e6; i++) s += e.id.length; s"),
    ("className getter 1M", "for (let i = 0; i < 1e6; i++) s += e.className.length; s"),
    ("firstChild 1M", "for (let i = 0; i < 1e6; i++) s += e.firstChild.nodeType; s"),
    ("classList.contains 1M", "for (let i = 0; i < 1e6; i++) s += e.classList.contains('b') ? 1 : 0; s"),
    ("dataset read 1M", "for (let i = 0; i < 1e6; i++) s += e.dataset.k.length; s"),
    ("getElementById 1M", "for (let i = 0; i < 1e6; i++) s += document.getElementById('x').nodeType; s"),
    ("querySelector('#x') 100k", "for (let i = 0; i < 1e5; i++) s += document.querySelector('#x').nodeType; s"),
    ("setAttribute same value 1M", "for (let i = 0; i < 1e6; i++) e.setAttribute('data-k', 'value'); 1"),
    ("textContent set 1M", "for (let i = 0; i < 1e6; i++) e.firstChild.textContent = 'text'; 1"),
];

/// Physical footprint of this process in MB, as Activity Monitor shows it.
fn footprint() -> f64 {
    let out = Command::new("/usr/bin/footprint")
        .args(["-f", "bytes", &std::process::id().to_string()])
        .output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    text.ok()
        .and_then(|t| {
            let at = t.find("Footprint: ")? + 11;
            t[at..].split(' ').next()?.parse::<f64>().ok()
        })
        .map_or(f64::NAN, |b| b / 1048576.0)
}

fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1e3
}

fn config(mode: &str, heap: &str) -> JsConfig {
    let base = if heap == "small" {
        JsConfig::small()
    } else {
        JsConfig::default()
    };
    JsConfig {
        mode: if mode == "jitless" {
            JsMode::Jitless
        } else {
            JsMode::Jit
        },
        ..base
    }
}

fn new_runtime(config: JsConfig) -> JsRuntime {
    let doc = lean_dom::parse_html(b"<!DOCTYPE html><body></body>", None);
    JsRuntime::new(config, Box::new(ConsoleHost), doc, "https://example.com/").expect("runtime")
}

fn startup(config: JsConfig) {
    let before = footprint();
    let t = Instant::now();
    let mut first = new_runtime(config.clone());
    let cold = ms(t);
    let after = footprint();
    let m = first.memory_usage();
    let rounds = 20;
    let (mut create, mut drop_time) = (f64::INFINITY, f64::INFINITY);
    let t = Instant::now();
    for _ in 0..rounds {
        let t = Instant::now();
        let js = new_runtime(config.clone());
        create = create.min(ms(t));
        let t = Instant::now();
        drop(js);
        drop_time = drop_time.min(ms(t));
    }
    let create_drop = ms(t) / f64::from(rounds);
    let before_more = footprint();
    let more: Vec<_> = (0..10).map(|_| new_runtime(config.clone())).collect();
    let each = (footprint() - before_more) / more.len() as f64;
    println!(
        "  first runtime {cold:.2} ms (with V8 start), later ones {create_drop:.2} ms incl. drop (best create {create:.2}, best drop {drop_time:.2})\n  \
         footprint {before:.1} -> {after:.1} MB (+{:.1}); each further runtime +{each:.2} MB\n  \
         V8 heap used {} KB, total {} KB, malloc {} KB, handles {} KB",
        after - before,
        m.heap_used >> 10,
        m.heap_total >> 10,
        m.malloced >> 10,
        m.global_handles >> 10,
    );
}

struct WorkerHost;

impl JsHost for WorkerHost {
    no_trusted_types!();
    fn log(&mut self, _level: LogLevel, message: &str) {
        println!("{message}");
    }
    fn worker_script(&mut self, _request: &WorkerRequest) -> Result<(), String> {
        Ok(())
    }
}

/// What a worker costs, idle and at work.
fn workers(config: JsConfig) {
    let doc = lean_dom::parse_html(b"<p>", None);
    let mut js =
        JsRuntime::new(config, Box::new(WorkerHost), doc, "https://example.com/").expect("runtime");
    js.eval(
        "var url = URL.createObjectURL(new Blob(['onmessage = (e) => postMessage(e.data, e.data.buffer ? [e.data.buffer] : []); postMessage(0)'])), all = [], got = 0, left = 0;
         function open(n) { got = 0; for (let i = 0; i < n; i++) { const w = new Worker(url); w.onmessage = () => got++; all.push(w); } }
         function ping(n) { left = n; all[0].onmessage = () => { if (--left > 0) all[0].postMessage(left) }; all[0].postMessage(n) }
         function flood(n) { left = n; all[0].onmessage = () => left--; for (let i = 0; i < n; i++) all[0].postMessage({ id: i, text: 'some text', list: [1, 2, 3] }) }
         function move(n) { left = n; all[0].onmessage = (e) => { if (--left > 0) all[0].postMessage(e.data, [e.data.buffer]) }; const b = new Uint8Array(64 << 20); all[0].postMessage(b, [b.buffer]) }
         function here(n) { left = n; const c = new MessageChannel(); c.port1.onmessage = () => { if (--left > 0) c.port2.postMessage(left) }; c.port2.postMessage(n) }",
        "bench",
    )
    .expect("bench");
    let measure = |js: &mut JsRuntime, source: &str, done: &str| {
        let t = Instant::now();
        js.eval(source, "bench").expect("bench");
        loop {
            js.run_until_idle(Duration::from_millis(50));
            if js.eval(done, "bench").expect("bench").to_string() == "true" {
                return ms(t);
            }
            js.wait_for_messages(Duration::from_millis(10));
        }
    };
    let base = footprint();
    let first = measure(&mut js, "open(1)", "got === 1");
    let one = footprint();
    let more = measure(&mut js, "open(10)", "got === 10");
    std::thread::sleep(Duration::from_millis(200));
    let many = footprint();
    let heaps = js.memory_usage().worker_heaps / 11;
    std::thread::sleep(Duration::from_millis(2500));
    let rested = footprint();
    println!(
        "  first worker {first:.2} ms until it answers, +{:.2} MB; ten more {more:.2} ms, +{:.2} MB each (V8 heap {} KB), +{:.2} MB each after a rest",
        one - base,
        (many - one) / 10.0,
        heaps >> 10,
        (rested - base) / 11.0,
    );
    let ping = measure(&mut js, "ping(5000)", "left === 0");
    let flood = measure(&mut js, "flood(50000)", "left === 0");
    let moved = measure(&mut js, "move(1000)", "left === 0");
    let here = measure(&mut js, "here(50000)", "left === 0");
    println!(
        "  round trip {:.1} us; 50k small objects there and back {flood:.1} ms; 64 MB buffer there and back {:.1} us; MessageChannel in the page {:.2} us",
        ping / 5.0,
        moved,
        here / 50.0,
    );
    let ended = measure(&mut js, "all.forEach((w) => w.terminate())", "true");
    std::thread::sleep(Duration::from_millis(200));
    println!(
        "  ending all {ended:.2} ms, footprint then +{:.2} MB",
        footprint() - base
    );
}

/// Memory held by nodes and their wrappers: 100k elements made, touched and
/// dropped in three ways, with the wrapper count and heap after each step.
fn memory(config: JsConfig) {
    let scenarios: [(&str, &str); 3] = [
        (
            "100k detached elements, no reference kept",
            "for (let i = 0; i < 100000; i++) { const e = document.createElement('div'); e.id = 'n' + i; } 0",
        ),
        (
            "100k elements in the document, wrapper dropped",
            "{ const f = document.createElement('div'); document.body.append(f); for (let i = 0; i < 100000; i++) f.append(document.createElement('div')); } 0",
        ),
        (
            "100k attached elements each touched once",
            "{ const f = document.createElement('div'); f.id = 'f'; document.body.append(f); for (let i = 0; i < 100000; i++) f.append(document.createElement('div')); } for (const c of document.getElementById('f').children) c.nodeType; 0",
        ),
    ];
    for (name, source) in scenarios {
        let mut js = new_runtime(config.clone());
        let base = footprint();
        let base_heap = js.memory_usage().heap_used;
        let t = Instant::now();
        js.eval(source, "memory").unwrap();
        let run = ms(t);
        let m = js.memory_usage();
        let nodes = js.with_document(|d| d.node_count());
        let before = footprint();
        println!("  {name}\n    run {run:.1} ms; nodes {nodes}, wrappers {}, footprint +{:.1} MB, heap +{:.1} MB, wrapper table {:.2} MB",
            m.wrappers, before - base, (m.heap_used - base_heap.min(m.heap_used)) as f64 / 1048576.0, m.wrapper_table as f64 / 1048576.0);
        let t = Instant::now();
        js.collect_garbage();
        let c = js.memory_usage();
        let nodes = js.with_document(|d| d.node_count());
        println!("    after collect_garbage ({:.1} ms): nodes {nodes}, wrappers {}, footprint +{:.1} MB, heap +{:.1} MB",
            ms(t), c.wrappers, footprint() - base, (c.heap_used.saturating_sub(base_heap)) as f64 / 1048576.0);
    }
}

/// Gives the page a frame of the same origin in which script runs, so that
/// native functions have to find out which document they are about.
fn add_frame(js: &mut JsRuntime) {
    let element = js.with_document_mut(|doc| {
        let element = doc.create_element("iframe");
        let body = doc.descendants(doc.root()).find(|&n| doc.tag_name(n) == Some("body"));
        doc.append_child(body.expect("body"), element).expect("room");
        element
    });
    let doc = lean_dom::parse_html(b"<p>inside", None);
    let init = FrameInit::new(Box::new(ConsoleHost), doc, "https://example.com/inside");
    let id = js.create_frame(FrameId::MAIN, element, init).expect("frame");
    js.in_frame(id, |js| js.eval("document.body.id = 'inside'", "bench").map(drop))
        .expect("frame")
        .expect("script");
}

/// Runs each script `rounds` times in fresh runtimes and prints the best.
fn suite(config: JsConfig, cases: &[(&str, &str)], rounds: usize, framed: bool) {
    // `BENCH_ONLY=a,b` keeps the cases whose name contains one of the texts, for
    // profiling one of them; cases that need earlier ones then fail.
    let only = std::env::var("BENCH_ONLY").ok();
    let cases: Vec<(&str, &str)> = cases
        .iter()
        .copied()
        .filter(|(name, _)| {
            only.as_deref()
                .is_none_or(|o| o.split(',').any(|o| name.contains(o)))
        })
        .collect();
    let cases = &cases[..];
    let mut best = vec![f64::INFINITY; cases.len()];
    let mut last = None;
    let mut values = Vec::new();
    for _ in 0..rounds {
        drop(last.take());
        let mut js = new_runtime(config.clone());
        if framed {
            add_frame(&mut js);
        }
        values.clear();
        for (i, (name, source)) in cases.iter().enumerate() {
            // A block keeps `const` out of the global scope; `var` survives.
            let source = format!("{{{source}}}");
            let t = Instant::now();
            let result = js.eval(&source, name);
            best[i] = best[i].min(ms(t));
            let value = result.unwrap_or_else(|e| panic!("{name}: {e}"));
            values.push(value.to_string());
            js.take_mutations();
        }
        last = Some(js);
    }
    for (((name, _), ms), value) in cases.iter().zip(&best).zip(&values) {
        println!("  {name:<40} {ms:>9.2} ms  = {value}");
    }
    println!("  {:<40} {:>9.2} ms", "total", best.iter().sum::<f64>());
    if let Some(mut js) = last {
        let full = footprint();
        let m = js.memory_usage();
        let t = Instant::now();
        js.collect_garbage();
        let gc = ms(t);
        let c = js.memory_usage();
        println!(
            "  after: footprint {full:.1} MB, heap used {:.1} MB, {} wrappers, tables {:.1} MB, handles {:.1} MB",
            m.heap_used as f64 / 1048576.0,
            m.wrappers,
            m.wrapper_table as f64 / 1048576.0,
            m.global_handles as f64 / 1048576.0,
        );
        println!(
            "  after collect_garbage ({gc:.1} ms): footprint {:.1} MB, heap used {:.1} MB",
            footprint(),
            c.heap_used as f64 / 1048576.0,
        );
    }
}

/// Prints a page that runs the same suites, to compare with a browser. Like
/// here, each round is a fresh global (an iframe) and the best one counts.
fn html() {
    println!("<!DOCTYPE html><body><pre id=out></pre><script>const suites = {{");
    for (name, cases) in [
        ("micro", MICRO),
        ("dom", DOM),
        ("frameworks", FRAMEWORK),
        ("natives", NATIVES),
    ] {
        println!("{name}: [");
        for (case, source) in cases {
            println!("[{case:?}, {:?}],", format!("{{{source}}}"));
        }
        println!("],");
    }
    println!(
        "}};
let text = '';
for (const [suite, cases] of Object.entries(suites)) {{
  const best = cases.map(() => Infinity), values = [];
  for (let round = 0; round < 5; round++) {{
    const frame = document.createElement('iframe');
    frame.style.display = 'none';
    document.body.append(frame);
    cases.forEach(([, source], i) => {{
      const start = performance.now();
      values[i] = frame.contentWindow.eval(source);
      best[i] = Math.min(best[i], performance.now() - start);
    }});
    frame.remove();
  }}
  text += suite + '\\n';
  cases.forEach(([name], i) => {{ text += `  ${{name}}: ${{best[i].toFixed(2)}} ms = ${{values[i]}}\\n`; }});
  text += `  total: ${{best.reduce((a, b) => a + b).toFixed(2)}} ms\\n`;
}}
document.getElementById('out').textContent = text;
</script>"
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let ["html"] = args[..] {
        return html();
    }
    if let ["one", mode, heap, what, ref rest @ ..] = args[..] {
        let rounds = rest.first().map_or(5, |r| r.parse().expect("rounds"));
        println!("{what}: {mode}, {heap} heap");
        let config = config(mode, heap);
        match what {
            "startup" => startup(config),
            "micro" => suite(config, MICRO, rounds, false),
            "frameworks" => suite(config, FRAMEWORK, rounds, false),
            "natives" => suite(config, NATIVES, rounds, false),
            "framed" => suite(config, DOM, rounds, true),
            "memory" => memory(config),
            "workers" => workers(config),
            _ => suite(config, DOM, rounds, false),
        }
        return;
    }
    let exe = std::env::current_exe().expect("own path");
    for what in [
        "startup",
        "micro",
        "dom",
        "frameworks",
        "natives",
        "workers",
    ] {
        for mode in ["jit", "jitless"] {
            for heap in ["default", "small"] {
                let status = Command::new(&exe).args(["one", mode, heap, what]).status();
                assert!(status.is_ok_and(|s| s.success()));
            }
        }
    }
}
