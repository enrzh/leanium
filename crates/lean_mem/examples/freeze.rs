//! Freezes and thaws the stores of a document: size, time, and what other
//! codecs would do.
//!
//! `cargo run --release -p lean_mem --example freeze [page.html...]`
//!
//! `lean_dom` keeps its arrays private, so this copies them through its public
//! API into arrays of the same shape. When `Document` implements `Freeze` (see
//! the crate documentation), `Stores` is no longer needed.

mod support;

use std::time::Instant;

use lean_dom::{parse_html, Document, NodeId, NodeKind};
use lean_mem::{decompress, Arena, Codec, Compressor, Freeze, Frozen, PageString, PageVec};

/// The arrays of `lean_dom::Document` that grow with the page.
#[derive(Default)]
struct Stores {
    /// Links, kind and payload.
    nodes: PageVec<[u32; 8]>,
    /// Tag, attributes, classes.
    elements: PageVec<[u32; 4]>,
    attrs: PageVec<[u32; 2]>,
    values: PageString,
    text: PageString,
}

impl Freeze for Stores {
    fn arenas(&mut self, visit: &mut dyn FnMut(&mut dyn Arena)) {
        visit(&mut self.nodes);
        visit(&mut self.elements);
        visit(&mut self.attrs);
        visit(&mut self.values);
        visit(&mut self.text);
    }
}

impl Stores {
    fn new(doc: &Document) -> Stores {
        let mut s = Stores::default();
        s.nodes.push([0; 8]);
        s.elements.push([0; 4]);
        for id in (1..doc.node_capacity()).filter_map(NodeId::from_index) {
            let link = |n: Option<NodeId>| n.map_or(0, |n| n.index() as u32);
            let (kind, a, b) = match doc.kind(id) {
                Some(NodeKind::Element) => {
                    let first = s.attrs.len() as u32;
                    for attr in doc.attrs(id) {
                        s.attrs.push([attr.name.index(), s.values.len() as u32]);
                        s.values.push_str(attr.value);
                    }
                    let tag = doc.tag(id).map_or(0, |t| t.index());
                    s.elements.push([tag, first, doc.attrs(id).len() as u32, 0]);
                    (1, s.elements.len() as u32 - 1, 0)
                }
                Some(NodeKind::Text | NodeKind::Comment) => {
                    let (at, text) = (s.text.len() as u32, doc.text(id).unwrap_or(""));
                    s.text.push_str(text);
                    (2, at, text.len() as u32)
                }
                _ => (3, 0, 0),
            };
            s.nodes.push([
                link(doc.parent(id)),
                link(doc.first_child(id)),
                link(doc.last_child(id)),
                link(doc.prev_sibling(id)),
                link(doc.next_sibling(id)),
                kind,
                a,
                b,
            ]);
        }
        s
    }

    /// Everything one after the other, for the other codecs.
    fn bytes(&self) -> Vec<u8> {
        let numbers = self.nodes.iter().flatten();
        let numbers = numbers.chain(self.elements.iter().flatten()).chain(self.attrs.iter().flatten());
        let mut out: Vec<u8> = numbers.flat_map(|n| n.to_le_bytes()).collect();
        out.extend_from_slice(self.values.as_bytes());
        out.extend_from_slice(self.text.as_bytes());
        out
    }
}

fn footprint() -> f64 {
    lean_sys::memory().footprint_bytes.unwrap_or(0) as f64 / 1048576.0
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

fn median(mut t: Vec<f64>) -> f64 {
    t.sort_by(f64::total_cmp);
    t[t.len() / 2]
}

fn page(name: &str, html: &[u8]) {
    let doc = parse_html(html, None);
    let mut stores = Stores::new(&doc);
    drop(doc);
    let plain = stores.bytes();
    let mut c = Compressor::new();
    for codec in [Codec::Fast, Codec::Dense] {
        let t = Instant::now();
        let packed: Vec<(Codec, usize, Vec<u8>)> = plain
            .chunks(64 * 1024)
            .map(|chunk| {
                let mut out = Vec::new();
                (c.compress(codec, chunk, &mut out), chunk.len(), out)
            })
            .collect();
        let pack = ms(t);
        let size: usize = packed.iter().map(|p| p.2.len()).sum();
        let mut out = vec![0; 64 * 1024];
        let t = Instant::now();
        for (codec, n, data) in &packed {
            decompress(*codec, data, &mut out[..*n]).unwrap();
        }
        println!(
            "  {codec:?} without columns: ratio {:.2}, pack {pack:.2} ms, unpack {:.2} ms",
            plain.len() as f64 / size as f64,
            ms(t)
        );
    }
    let at = stores.nodes.as_ptr();
    let before = footprint();
    let frozen = Frozen::new(stores);
    let (after, raw, packed) = (footprint(), frozen.raw_bytes(), frozen.bytes());
    stores = frozen.thaw().unwrap();
    let (mut freeze, mut thaw) = (Vec::new(), Vec::new());
    for _ in 0..15 {
        let t = Instant::now();
        let frozen = Frozen::new(stores);
        freeze.push(ms(t));
        let t = Instant::now();
        stores = frozen.thaw().unwrap();
        thaw.push(ms(t));
    }
    assert!(stores.bytes() == plain);
    assert_eq!(stores.nodes.as_ptr(), at);
    let mb = |n: usize| n as f64 / 1048576.0;
    println!(
        "  frozen: {:.2} MB -> {:.2} MB, ratio {:.2}; footprint {before:.2} -> {after:.2} MB; freeze {:.2} ms, thaw {:.2} ms ({name})",
        mb(raw),
        mb(packed),
        raw as f64 / packed as f64,
        median(freeze),
        median(thaw)
    );
}

fn main() {
    let files: Vec<String> = std::env::args().skip(1).collect();
    for name in &files {
        page(name, &std::fs::read(name).expect("a readable file"));
    }
    if files.is_empty() {
        page("article", support::article(2_000).as_bytes());
        page("cards, 100k elements", support::big_page(100_000).as_bytes());
    }
}
