//! Large inputs: these would take minutes if any path were quadratic.
//! Run with `--release -- --nocapture` to see times and sizes.

use std::fmt::Write;
use std::time::Instant;

use lean_dom::{parse_html, serialize, Document};

#[test]
fn append_and_remove_200k_children() {
    const N: usize = 200_000;
    let mut d = Document::new();
    let parent = d.create_element("div");
    d.append_child(d.root(), parent).unwrap();
    let start = Instant::now();
    let kids: Vec<_> = (0..N)
        .map(|_| {
            let c = d.create_element("p");
            d.append_child(parent, c).unwrap();
            c
        })
        .collect();
    println!("append {N}: {:?}, {:?}", start.elapsed(), d.memory_usage());

    let start = Instant::now();
    let mut ix = d.sibling_indexer();
    for (i, &k) in kids.iter().enumerate() {
        assert_eq!((ix.index(k), ix.index_from_end(k)), (i + 1, N - i));
    }
    println!("index {N}: {:?}", start.elapsed());

    // From the front, the back and the middle.
    let start = Instant::now();
    for i in 0..N / 4 {
        d.remove(kids[i]).unwrap();
        d.remove(kids[N - 1 - i]).unwrap();
    }
    for &k in &kids[N / 4..N - N / 4] {
        d.remove(k).unwrap();
    }
    println!("remove {N}: {:?}", start.elapsed());
    assert_eq!((d.first_child(parent), d.node_count()), (None, 2));

    let start = Instant::now();
    for _ in 0..N {
        let c = d.create_text("x");
        d.insert_before(parent, c, d.first_child(parent)).unwrap();
    }
    assert_eq!(d.node_capacity(), N + 3, "removed slots must be reused");
    d.remove(parent).unwrap();
    println!("prepend {N} and drop the parent: {:?}", start.elapsed());
}

#[test]
fn parse_100k_elements() {
    let mut src = String::from("<!DOCTYPE html><title>big</title><body>\n");
    for i in 0..25_000 {
        // Four elements, and text in and between them.
        writeln!(
            src,
            "<div class=\"row item-{}\" id=\"r{i}\"><a href=\"/item/{i}\">Item {i}</a> <span class=\"score\">{} points</span><br></div>",
            i % 10,
            i % 500
        )
        .unwrap();
    }
    let start = Instant::now();
    let d = parse_html(src.as_bytes(), None);
    let time = start.elapsed();
    let m = d.memory_usage();
    let n = d.node_count();
    println!(
        "parse {} bytes, {n} nodes: {time:?}; {:.1} bytes/node; {m:?}",
        src.len(),
        m.total() as f64 / n as f64
    );
    assert_eq!(
        d.descendants(d.root()).filter(|&e| d.is_element(e)).count(),
        100_004
    );
    assert!(m.total() / n < 80, "{m:?}");
}

#[test]
fn foster_parented_text_is_linear() {
    // Each cell is preceded by text that moves in front of the table, so one
    // text node grows while others are created in between.
    let src = format!(
        "<!DOCTYPE html><table>{}",
        "<tr>ab<td>c</td></tr>".repeat(50_000)
    );
    let start = Instant::now();
    let d = parse_html(src.as_bytes(), None);
    println!("foster parenting 50k: {:?}", start.elapsed());
    let body = d.last_child(d.document_element().unwrap()).unwrap();
    assert_eq!(d.text(d.first_child(body).unwrap()).unwrap().len(), 100_000);
}

#[test]
fn deep_trees_do_not_overflow_the_stack() {
    let mut d = Document::new();
    let top = d.create_element("div");
    let mut cur = top;
    for _ in 0..200_000 {
        let c = d.create_element("i");
        d.append_child(cur, c).unwrap();
        cur = c;
    }
    assert_eq!(serialize(&d, top).len(), 11 + 200_000 * 7);
    assert_eq!(d.descendants(top).count(), 200_000);
    d.remove(top).unwrap();
    assert_eq!(d.node_count(), 1);

    let start = Instant::now();
    let d = parse_html("<div>".repeat(5_000).as_bytes(), None);
    println!("parse 5k nested: {:?}", start.elapsed());
    assert_eq!(d.node_count(), 5_004);
}
