//! How long selectors and live collections take, and how that grows.
//!
//!     cargo run --release -p lean_js --example queries [elements]
//!
//! Each case runs on lists of `elements` (20,000) and of a quarter of that. A
//! growth near 4 is linear, one near 16 quadratic.

use std::time::Instant;

use lean_js::{ConsoleHost, JsConfig, JsRuntime};

/// `n` elements: `list`, a `<ul>` with items of alternating class; `mixed`, a
/// `<div>` with `<p>` and `<b>` in turn; `deep`, sections with 100 levels each.
const SETUP: &str = "
  document.body.innerHTML = '<ul id=list>' + '<li class=\"item a\">x</li><li class=\"item b\">y</li>'.repeat(n / 2) + '</ul>'
    + '<div id=mixed>' + '<p><i></i></p><b></b>'.repeat(n / 2) + '</div><div id=deep>'
    + ('<div>'.repeat(100) + '</div>'.repeat(100)).repeat(n / 100) + '</div>';
  var list = document.getElementById('list'), mixed = document.getElementById('mixed'), deep = document.getElementById('deep');
  var items = [...list.children], all = (s, root = document) => root.querySelectorAll(s).length;
  var each = (f) => { let k = 0; for (const e of items) if (f(e)) k++; return k; }; 0";

const CASES: &[(&str, &str)] = &[
    ("li:nth-child(2)", "all('li:nth-child(2)')"),
    ("li:nth-child(odd)", "all('li:nth-child(odd)')"),
    ("li:nth-last-child(3n+1)", "all('li:nth-last-child(3n+1)')"),
    ("p:nth-of-type(2n)", "all('p:nth-of-type(2n)')"),
    ("p:nth-last-of-type(5)", "all('p:nth-last-of-type(5)')"),
    ("b:first-of-type, p:last-of-type", "all('b:first-of-type, p:last-of-type')"),
    ("i:only-of-type", "all('i:only-of-type')"),
    ("li:first-child, li:last-child", "all('li:first-child, li:last-child')"),
    (".none ~ li", "list.classList.add('q'); all('.none ~ li')"),
    (".b ~ .a", "all('.b ~ .a')"),
    ("li:has(~ .none)", "all('li:has(~ .none)')"),
    ("li:has(+ .b)", "all('li:has(+ .b)')"),
    ("#deep div:has(.none)", "all('#deep div:has(.none)')"),
    (".none div", "all('.none div')"),
    ("li:not(:nth-child(2n)):not(.b)", "all('li:not(:nth-child(2n)):not(.b)')"),
    (".item", "all('.item')"),
    (".none", "all('.none')"),
    ("[class~=a]", "all('[class~=a]')"),
    ("ul > .b", "all('ul > .b')"),
    ("li, p, .x", "all('li, p, .x')"),
    ("each: matches('li')", "each((e) => e.matches('li'))"),
    ("each: matches('.a:nth-child(odd)')", "each((e) => e.matches('.a:nth-child(odd)'))"),
    ("each: the same backwards", "items.toReversed().filter((e) => e.matches('.a:nth-child(odd)')).length"),
    ("each: matches(':nth-last-of-type(2n)')", "each((e) => e.matches(':nth-last-of-type(2n)'))"),
    ("each: matches('.none ~ li')", "each((e) => e.matches('.none ~ li'))"),
    ("each: matches('li:has(~ .none)')", "each((e) => e.matches('li:has(~ .none)'))"),
    ("each: closest('ul')", "each((e) => e.closest('ul'))"),
    ("each: closest('ul:has(> .none)')", "each((e) => e.closest('ul:has(> .none)'))"),
    ("each: matches, then new text", "each((e) => { const m = e.matches(':nth-child(odd)'); if (m) e.textContent = 'z'; return m; })"),
    ("each: length of querySelectorAll('.b')", "{ let k = 0; for (let i = 0; i < document.querySelectorAll('.b').length; i++) k++; k }"),
    ("by class: length, text changes", "{ const c = document.getElementsByClassName('b'); each((e) => { e.firstChild.data = 'w'; return c.length; }) }"),
    ("by class: length, attributes change", "{ const c = document.getElementsByClassName('b'); each((e) => { e.setAttribute('data-x', '1'); return c.length; }) }"),
    ("by class: length, other classes change", "{ const c = document.getElementsByClassName('b'); each((e) => { e.classList.add('sel'); return c.length; }) }"),
    ("by class: length, other nodes come", "{ const c = document.getElementsByClassName('b'); const r = each((e) => { e.appendChild(document.createElement('u')); return c.length; }); r }"),
    ("by tag: length, other nodes in fragments", "{ const c = document.getElementsByTagName('i'); each((e) => { const f = document.createDocumentFragment(); f.append('a', document.createElement('u')); e.append(f); return c.length; }) }"),
    ("by class: append one, length", "{ const c = document.getElementsByClassName('item'); each((e) => { const l = document.createElement('li'); l.className = 'item'; list.appendChild(l); return c.length; }) }"),
    ("by class: while (c.length) c[0] loses it", "{ const c = document.getElementsByClassName('sel'); let k = 0; while (c.length) { c[0].classList.remove('sel'); k++; } k }"),
    ("by tag: while (c.length) c[0].remove()", "{ const c = list.getElementsByTagName('li'); let k = 0; while (c.length) { c[0].remove(); k++; } k }"),
];

fn times(n: usize, rounds: usize) -> Vec<(f64, String)> {
    let mut best = vec![(f64::INFINITY, String::new()); CASES.len()];
    for _ in 0..rounds {
        let doc = lean_dom::parse_html(b"<!DOCTYPE html><body></body>", None);
        let host = Box::new(ConsoleHost);
        let mut js = JsRuntime::new(JsConfig::default(), host, doc, "https://example.com/")
            .expect("runtime");
        js.eval(&format!("var n = {n};{SETUP}"), "setup")
            .expect("setup");
        for ((name, source), best) in CASES.iter().zip(&mut best) {
            let start = Instant::now();
            let value = js
                .eval(source, name)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            let ms = start.elapsed().as_secs_f64() * 1e3;
            js.take_mutations();
            if ms < best.0 {
                *best = (ms, value.to_string());
            }
        }
    }
    best
}

fn main() {
    let n = std::env::args()
        .nth(1)
        .map_or(20_000, |a| a.parse().expect("a number"));
    let (small, large) = (times(n / 4, 3), times(n, 3));
    println!("{:<44} {:>10} {:>10} {:>7}  result", "", n / 4, n, "growth");
    for (((name, _), a), b) in CASES.iter().zip(&small).zip(&large) {
        println!(
            "{name:<44} {:>7.3} ms {:>7.3} ms {:>7.1}  {}",
            a.0,
            b.0,
            b.0 / a.0,
            b.1
        );
    }
}
