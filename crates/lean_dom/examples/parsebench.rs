//! Parse time and memory of real and synthetic documents.
//!
//! - `parsebench time <file>...`: median and best parse time, bytes per element
//! - `parsebench memory <file|N>`: footprint before, alive and after the drop
//!   (`N` = a synthetic page of N elements)
//! - `parsebench cycles <file|N>...`: 20 parse/drop cycles over the documents
use lean_dom::{parse_html, Document};
use std::fmt::Write;
use std::time::{Duration, Instant};

fn footprint() -> i64 {
    let m = lean_sys::memory();
    m.footprint_bytes.unwrap_or(m.resident_bytes) as i64
}

/// `n` elements like those of a list page, with text, classes and links.
/// `salt` makes the names of two documents differ.
fn synthetic(n: usize, salt: usize) -> Vec<u8> {
    let mut s = String::from("<!DOCTYPE html><title>big</title><body>\n");
    for i in 0..n / 4 {
        let _ = writeln!(
            s,
            "<div class=\"row item-{}\" id=\"r{salt}-{i}\"><a href=\"/item/{i}\">Item {i}</a> <span class=\"score\">{} points</span><br></div>",
            i % 10,
            i % 500
        );
    }
    s.into_bytes()
}

fn input(arg: &str, salt: usize) -> Vec<u8> {
    match arg.parse() {
        Ok(n) => synthetic(n, salt),
        Err(_) => std::fs::read(arg).expect("input file"),
    }
}

fn elements(d: &Document) -> usize {
    d.descendants(d.root()).filter(|&n| d.is_element(n)).count()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((mode, rest)) = args.split_first() else {
        eprintln!("usage: parsebench time|memory|cycles <file|N>...");
        return;
    };
    match mode.as_str() {
        "time" => {
            for a in rest {
                let src = input(a, 0);
                let mut t: Vec<Duration> = (0..15)
                    .map(|_| {
                        let s = Instant::now();
                        let d = parse_html(&src, None);
                        let e = s.elapsed();
                        drop(d);
                        e
                    })
                    .collect();
                t.sort();
                let d = parse_html(&src, None);
                let (n, m) = (elements(&d), d.memory_usage());
                println!(
                    "{a}: {} bytes, {n} elements, {} nodes: median {:.2?} best {:.2?}; {:.1} bytes/element {m:?}",
                    src.len(),
                    d.node_count(),
                    t[t.len() / 2],
                    t[0],
                    m.total() as f64 / n as f64,
                );
            }
        }
        "memory" => {
            // Everything the parser needs once per process.
            drop(parse_html(&synthetic(200, 9), None));
            let src = input(&rest[0], 0);
            let base = footprint();
            let d = parse_html(&src, None);
            let alive = footprint() - base;
            let held = d.memory_usage().total();
            drop(d);
            let after = footprint() - base;
            lean_sys::release_free_memory();
            let released = footprint() - base;
            let kb = |b: i64| b / 1024;
            println!(
                "{}: held {} KB; footprint alive +{} KB, after drop {:+} KB, after release {:+} KB, peak {} KB over base",
                rest[0],
                held / 1024,
                kb(alive),
                kb(after),
                kb(released),
                kb(lean_sys::peak_footprint_bytes().unwrap_or(0) as i64 - base),
            );
        }
        "cycles" => {
            drop(parse_html(&synthetic(200, 9), None));
            // The sources stay, so that only documents come and go.
            let sources: Vec<_> = (0..20).map(|i| input(&rest[i % rest.len()], i)).collect();
            let base = footprint();
            for src in &sources {
                let d = parse_html(src, None);
                let alive = footprint() - base;
                drop(d);
                print!("{}/{} ", alive / 1024, (footprint() - base) / 1024);
            }
            println!("KB alive/after");
        }
        _ => eprintln!("unknown mode {mode}"),
    }
}
