//! Tiles of a picture of a page: how many are equal, what sharing saves, what
//! hashing costs, and whether a pass for rows of one colour helps LZ4.
//!
//! `tilebench PAGE.png [TILE]` cuts the picture into squares of TILE pixels
//! (256) like `lean_window`, and packs them as it does.

use lean_mem::{Codec, Compressor};
use lean_paint::{content_hash, TileStore};
use std::collections::HashSet;
use std::time::Instant;

/// Rows that have one colour are written as a marker and the colour, the other
/// rows as they are: what a pre-pass before LZ4 would make.
fn one_colour_rows(tile: &[u8], width: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(tile.len());
    for row in tile.chunks(width * 4) {
        let first = &row[..4];
        if row.chunks(4).all(|p| p == first) {
            out.push(1);
            out.extend_from_slice(first);
        } else {
            out.push(0);
            out.extend_from_slice(row);
        }
    }
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let side: usize = args.get(2).map_or(256, |s| s.parse().unwrap());
    let image = image::open(&args[1]).unwrap().into_rgba8();
    let (w, h) = (image.width() as usize, image.height() as usize);
    let mut tiles = Vec::new();
    for ty in (0..h).step_by(side) {
        for tx in (0..w).step_by(side) {
            let (tw, th) = ((w - tx).min(side), (h - ty).min(side));
            let mut t = Vec::with_capacity(tw * th * 4);
            for y in ty..ty + th {
                t.extend_from_slice(&image.as_raw()[(y * w + tx) * 4..(y * w + tx + tw) * 4]);
            }
            tiles.push((tw, th, t));
        }
    }
    let solid = |t: &[u8]| t.chunks(4).all(|p| p == &t[..4]);
    let non_solid: Vec<_> = tiles.iter().filter(|t| !solid(&t.2)).collect();
    let mut seen = HashSet::new();
    let equal = non_solid.iter().filter(|t| !seen.insert(&t.2)).count();
    println!("{} tiles, {} solid, {} not solid, {} of those equal to an earlier one", tiles.len(), tiles.len() - non_solid.len(), non_solid.len(), equal);

    let mut packer = Compressor::new();
    let mut out = Vec::new();
    let (mut packed_all, mut packed_rows) = (0usize, 0usize);
    let (mut pack_ns, mut hash_ns, mut hash_raw_ns) = (0u128, 0u128, 0u128);
    let mut hashes = Vec::new();
    for (_, _, t) in &non_solid {
        let started = Instant::now();
        packer.compress(Codec::Fast, t, &mut out);
        pack_ns += started.elapsed().as_nanos();
        packed_all += out.len();
        let started = Instant::now();
        hashes.push(std::hint::black_box(content_hash(&out)));
        hash_ns += started.elapsed().as_nanos();
        let started = Instant::now();
        std::hint::black_box(content_hash(t));
        hash_raw_ns += started.elapsed().as_nanos();
    }
    for (tw, _, t) in &non_solid {
        let rows = one_colour_rows(t, *tw);
        packer.compress(Codec::Fast, &rows, &mut out);
        packed_rows += out.len();
    }
    let n = non_solid.len() as u128;
    println!("LZ4 per tile {} us, hash of packed bytes {} us (avg {} bytes), hash of raw pixels {} us", pack_ns / n / 1000, hash_ns / n / 1000, packed_all / non_solid.len(), hash_raw_ns / n / 1000);
    println!("hash of one packed tile {} ns", hash_ns / n);

    let store = TileStore::new();
    let held: Vec<_> = non_solid.iter().filter_map(|(tw, th, t)| store.pack(*tw as u32, *th as u32, t, &mut packer)).collect();
    let s = store.stats();
    println!("without sharing {} bytes, with sharing {} bytes in {} distinct ({} hits, {} collisions)", held.iter().map(|t| t.bytes().len()).sum::<usize>(), s.bytes, s.distinct, s.hits, s.collisions);
    println!("one-colour rows: {packed_all} bytes packed plainly, {packed_rows} with the pass ({:+.2} %)", (packed_rows as f64 / packed_all as f64 - 1.0) * 100.0);
    // Unpacking: LZ4 alone and with the rows put back.
    let plain: Vec<(usize, Vec<u8>)> = non_solid
        .iter()
        .map(|(_, _, t)| {
            let mut out = Vec::new();
            packer.compress(Codec::Fast, t, &mut out);
            (t.len(), out)
        })
        .collect();
    let mut buf = Vec::new();
    let started = Instant::now();
    for _ in 0..20 {
        for (len, p) in &plain {
            buf.resize(*len, 0);
            lean_mem::decompress(Codec::Fast, p, &mut buf).unwrap();
            std::hint::black_box(&buf);
        }
    }
    let plain_ns = started.elapsed().as_nanos() / 20 / n;
    let started = Instant::now();
    for _ in 0..20 {
        for t in &held {
            buf.resize(t.width() as usize * t.height() as usize * 4, 0);
            assert!(t.unpack(&mut buf));
            std::hint::black_box(&buf);
        }
    }
    println!("unpack per tile: LZ4 {} us, folded {} us", plain_ns / 1000, started.elapsed().as_nanos() / 20 / held.len() as u128 / 1000);
    let different: HashSet<_> = hashes.iter().collect();
    println!("{} different hashes of {}", different.len(), hashes.len());
}
