//! Measurements for the memory and speed goals of `lean_js`.
//!
//!     cargo run --release -p lean_js --example bench
//!
//! Every configuration runs in a process of its own, because V8's flags are
//! process-wide and so that memory numbers do not mix. Run with
//! `one <jit|jitless> <default|small> <startup|micro|dom> [rounds]` for a
//! single one, or with `html` for a page that runs the suites in a browser.

use std::process::Command;
use std::time::Instant;

use lean_js::{ConsoleHost, JsConfig, JsMode, JsRuntime};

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

/// Runs each script `rounds` times in fresh runtimes and prints the best.
fn suite(config: JsConfig, cases: &[(&str, &str)], rounds: usize) {
    let mut best = vec![f64::INFINITY; cases.len()];
    let mut last = None;
    let mut values = Vec::new();
    for _ in 0..rounds {
        drop(last.take());
        let mut js = new_runtime(config.clone());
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
    for (name, cases) in [("micro", MICRO), ("dom", DOM)] {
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
            "micro" => suite(config, MICRO, rounds),
            _ => suite(config, DOM, rounds),
        }
        return;
    }
    let exe = std::env::current_exe().expect("own path");
    for what in ["startup", "micro", "dom"] {
        for mode in ["jit", "jitless"] {
            for heap in ["default", "small"] {
                let status = Command::new(&exe).args(["one", mode, heap, what]).status();
                assert!(status.is_ok_and(|s| s.success()));
            }
        }
    }
}
