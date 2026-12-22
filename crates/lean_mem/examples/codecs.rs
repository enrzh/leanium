//! Compares compressors on the kinds of data the engine keeps.
//!
//! `cargo run --release -p lean_mem --features codec-bench --example codecs [-- file...]`
//! Without the feature the two zstd implementations are left out.
//! With files as arguments, those are measured too.

mod support;

use std::hint::black_box;
use std::time::Instant;

type Pack = Box<dyn Fn(&[u8]) -> Vec<u8>>;
type Unpack = Box<dyn Fn(&[u8], usize) -> Vec<u8>>;

const CHUNK: usize = 64 * 1024;

/// Best of several runs, in MB/s.
fn speed(bytes: usize, mut f: impl FnMut()) -> f64 {
    let mut best = f64::MAX;
    let start = Instant::now();
    for _ in 0..12 {
        let t = Instant::now();
        f();
        best = best.min(t.elapsed().as_secs_f64());
        if start.elapsed().as_millis() > 1500 {
            break;
        }
    }
    bytes as f64 / best / 1e6
}

/// Node links and tags as a snapshot holds them before compression.
fn snapshot_columns(doc: &lean_dom::Document) -> Vec<u8> {
    use lean_mem::{Codec, Column, SnapshotWriter, Tag};
    let nodes: Vec<_> = (1..doc.node_capacity())
        .filter_map(lean_dom::NodeId::from_index)
        .collect();
    let mut w = SnapshotWriter::with_codec(Vec::new(), Codec::Stored, 1 << 20).unwrap();
    let mut s = w.section(Tag(*b"NODE"), 1).unwrap();
    for link in [
        lean_dom::Document::parent,
        lean_dom::Document::next_sibling,
        lean_dom::Document::first_child,
    ] {
        let ids = nodes
            .iter()
            .map(|&n| link(doc, n).map_or(0, |l| l.index() as u32));
        s.column(&mut w, Column::DeltaIndex, ids).unwrap();
    }
    let tags = nodes
        .iter()
        .map(|&n| doc.tag(n).map_or(0, |t| t.index() + 1));
    s.column(&mut w, Column::Varint, tags).unwrap();
    s.finish(&mut w).unwrap();
    w.finish().unwrap()
}

fn main() {
    let mut codecs: Vec<(&str, Pack, Unpack)> = vec![(
        "lz4_flex",
        Box::new(lz4_flex::block::compress),
        Box::new(|d, n| lz4_flex::block::decompress(d, n).unwrap()),
    )];
    for (name, level) in [
        ("miniz 1", 1u8),
        ("miniz 3", 3),
        ("miniz 6", 6),
        ("miniz 9", 9),
    ] {
        codecs.push((
            name,
            Box::new(move |d| miniz_oxide::deflate::compress_to_vec(d, level)),
            Box::new(|d, n| miniz_oxide::inflate::decompress_to_vec_with_limit(d, n).unwrap()),
        ));
    }
    #[cfg(feature = "codec-bench")]
    {
        codecs.push((
            "ruzstd fastest",
            Box::new(|d| {
                ruzstd::encoding::compress_to_vec(d, ruzstd::encoding::CompressionLevel::Fastest)
            }),
            Box::new(|d, n| {
                let mut out = Vec::with_capacity(n);
                ruzstd::decoding::FrameDecoder::new()
                    .decode_all_to_vec(d, &mut out)
                    .unwrap();
                out
            }),
        ));
        for (name, level) in [("zstd(C) 1", 1), ("zstd(C) 3", 3), ("zstd(C) 9", 9)] {
            codecs.push((
                name,
                Box::new(move |d| zstd::bulk::compress(d, level).unwrap()),
                Box::new(|d, n| zstd::bulk::decompress(d, n).unwrap()),
            ));
        }
    }

    let page = support::big_page(20_000);
    let doc = lean_dom::parse_html(page.as_bytes(), None);
    let text = doc.text_content(doc.root());
    let columns = snapshot_columns(&doc);
    let mut inputs: Vec<(String, Vec<u8>)> = vec![
        ("html article".into(), support::article(1500).into_bytes()),
        ("html app".into(), page.into_bytes()),
        ("css".into(), support::css(12_000).into_bytes()),
        ("json".into(), support::json(8_000).into_bytes()),
        ("dom text".into(), text.into_bytes()),
        ("snapshot node columns".into(), columns),
        ("rgba tiles".into(), support::tiles(8)),
    ];
    for path in std::env::args().skip(1) {
        match std::fs::read(&path) {
            Ok(d) if !d.is_empty() => {
                let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
                inputs.push((name, d));
            }
            _ => eprintln!("cannot read {path}"),
        }
    }
    println!(
        "independent {} KB chunks; ratio, compress MB/s, decompress MB/s",
        CHUNK / 1024
    );
    for (name, data) in &inputs {
        println!("\n{name} ({} KB)", data.len() / 1024);
        for (codec, pack, unpack) in &codecs {
            let packed: Vec<(Vec<u8>, usize)> =
                data.chunks(CHUNK).map(|c| (pack(c), c.len())).collect();
            let size: usize = packed.iter().map(|p| p.0.len()).sum();
            let c = speed(data.len(), || {
                for chunk in data.chunks(CHUNK) {
                    black_box(pack(chunk));
                }
            });
            let d = speed(data.len(), || {
                for (p, n) in &packed {
                    black_box(unpack(p, *n));
                }
            });
            println!(
                "  {codec:15} {:6.2}x {c:8.0} {d:8.0}",
                data.len() as f64 / size as f64
            );
        }
    }
}
