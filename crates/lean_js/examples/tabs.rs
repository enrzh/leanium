//! What closing tabs gives back to the system.
//!
//!     cargo run --release -p lean_js --example tabs -- [tabs] [hog MB] [seconds]
//!
//! Opens one page, notes the footprint of the process, opens the others, drops
//! them again and compares. With a hog, another process takes that much memory
//! while all tabs are open, so that the system compresses the pages of this
//! one; memory that is only marked as unused stays in its compressor then.
//! `LEAN_MALLOC=0` leaves the system's `malloc` as it is by default, to see
//! what [`lean_js::use_lean_malloc`] is good for.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use lean_js::{ConsoleHost, JsConfig, JsRuntime, MemoryPressure};

/// Some of everything: rows, classes, closures, strings, buffers, hot code.
const PAGE: &str = r#"
class Row {
  constructor(i) { this.id = i; this.name = 'row ' + i; this.tags = [i % 3, i % 5, String(i)]; }
  render() {
    const tr = document.createElement('tr');
    tr.className = this.id % 2 ? 'odd' : 'even';
    for (const v of [this.id, this.name, this.tags.join()]) {
      const td = document.createElement('td');
      td.textContent = v;
      tr.appendChild(td);
    }
    tr.addEventListener('click', () => this.name += '!');
    return tr;
  }
}
var rows = Array.from({ length: 4000 }, (_, i) => new Row(i));
var table = document.createElement('table');
document.body.appendChild(table);
for (const row of rows) table.appendChild(row.render());
var store = JSON.parse(JSON.stringify(rows.map((r) => ({ ...r, text: r.name.repeat(20) }))));
var index = new Map(store.map((r) => [r.name, r]));
var pixels = new Uint8Array(1 << 20).fill(7);
let sum = 0;
for (let round = 0; round < 200; round++) for (const r of rows) sum += r.id * round + index.get(r.name).id;
setInterval(() => rows.length, 1000);
sum
"#;

fn open() -> JsRuntime {
    let doc = lean_dom::parse_html(b"<!DOCTYPE html><title>Tab</title><body>", None);
    let mut js = JsRuntime::new(
        JsConfig::default(),
        Box::new(ConsoleHost),
        doc,
        "https://example.com/",
    )
    .expect("runtime");
    js.eval(PAGE, "page.js").expect("page");
    js.run_until_idle(Duration::from_millis(20));
    js
}

/// The footprint in MB, once `malloc` has given back what it can.
fn footprint() -> f64 {
    lean_sys::release_free_memory();
    lean_sys::memory().footprint_bytes.unwrap_or(0) as f64 / 1048576.0
}

/// Takes memory that does not compress, says so and keeps it in use.
fn hog(mb: usize) {
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut all = vec![0u64; mb << 17];
    for word in &mut all {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        *word = seed;
    }
    println!("ready");
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(60) {
        for page in all.chunks_mut(2048) {
            page[0] = page[0].wrapping_add(1);
        }
    }
}

fn start_hog(mb: usize) -> Child {
    let mut child = Command::new(std::env::current_exe().expect("own path"))
        .args(["hog", &mb.to_string()])
        .stdout(Stdio::piped())
        .spawn()
        .expect("hog");
    let mut said = [0; 5];
    let out = child.stdout.as_mut().expect("pipe");
    let _ = out.read_exact(&mut said);
    std::thread::sleep(Duration::from_secs(3));
    child
}

fn main() {
    if std::env::var_os("LEAN_MALLOC").is_none_or(|v| v != "0") {
        lean_js::use_lean_malloc();
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let number = |i: usize, default| args.get(i).map_or(default, |a| a.parse().expect("number"));
    if args.first().is_some_and(|a| a == "hog") {
        return hog(number(1, 0));
    }
    let (tabs, hog_mb, wait) = (number(0, 20), number(1, 0), number(2, 0));
    let empty = footprint();
    let mut first = open();
    first.low_memory(MemoryPressure::Critical);
    let one = footprint();
    let mut others: Vec<_> = (1..tabs).map(|_| open()).collect();
    let all = footprint();
    let hog = (hog_mb > 0).then(|| start_hog(hog_mb));
    let resident = lean_sys::memory().resident_bytes as f64 / 1048576.0;
    println!("empty {empty:.1} MB, one tab {one:.1}, {tabs} tabs {all:.1} (resident {resident:.1})");
    let say = |what: &str| {
        let now = footprint();
        println!("  {what:<34} {now:>7.1} MB, {:+.1} to one tab", now - one);
    };
    if let Some(js) = others.last_mut() {
        js.low_memory(MemoryPressure::Critical);
        say("one of them under pressure");
    }
    let t = Instant::now();
    let closed = others.len().max(1) as f64;
    drop(others);
    println!("  closing took {:.2} ms each", t.elapsed().as_secs_f64() * 1e3 / closed);
    say("others closed");
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(wait as u64) {
        first.run_until_idle(Duration::from_millis(1));
        std::thread::sleep(Duration::from_millis(100));
    }
    if wait > 0 {
        say("after a rest");
    }
    first.low_memory(MemoryPressure::Critical);
    say("first under pressure");
    drop(first);
    let none = footprint();
    println!("  last closed {none:.1} MB, {:+.1} to the start", none - empty);
    if let Some(mut hog) = hog {
        let _ = hog.kill();
        let _ = hog.wait();
        say("without the hog");
    }
}
