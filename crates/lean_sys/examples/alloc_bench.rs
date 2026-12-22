//! Allocator comparison: many small DOM-like allocations from several
//! threads, then free most of them.
//!
//! Run one process per allocator, in release mode; the argument picks which
//! 10% survive: `random` (scattered over every page) or `clustered` (the
//! oldest blocks, so most pages become entirely free).
//!   cargo run --release -p lean_sys --example alloc_bench -- clustered
//!   cargo run --release -p lean_sys --example alloc_bench --features mimalloc -- clustered

use std::time::{Duration, Instant};

#[cfg(feature = "mimalloc")]
#[global_allocator]
static ALLOC: lean_sys::MiMalloc = lean_sys::MiMalloc;

/// Sizes of nodes, attribute blocks, strings and style records, in bytes.
const SIZES: [usize; 8] = [16, 24, 32, 48, 64, 96, 160, 384];
const PER_THREAD: usize = 400_000;
const THREADS: usize = 8;

fn mb(b: u64) -> f64 {
    b as f64 / 1048576.0
}

fn footprint() -> u64 {
    lean_sys::memory().footprint_bytes.unwrap_or(0)
}

/// xorshift, so every run does the same work.
fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn worker(seed: u64, clustered: bool) -> (Vec<Box<[u8]>>, Duration, Duration) {
    let mut rng = seed;
    let t = Instant::now();
    let mut blocks: Vec<Box<[u8]>> = Vec::with_capacity(PER_THREAD);
    for _ in 0..PER_THREAD {
        let size = SIZES[(next(&mut rng) % SIZES.len() as u64) as usize];
        blocks.push(vec![size as u8; size].into_boxed_slice());
    }
    let alloc = t.elapsed();
    // Free 90% in random order and keep the rest alive, as a page that was
    // loaded and then mostly discarded would.
    let t = Instant::now();
    let mut kept = Vec::with_capacity(PER_THREAD / 10 + 1);
    if clustered {
        let tail = blocks.split_off(PER_THREAD / 10);
        kept = blocks;
        for b in tail.into_iter().rev() {
            drop(b);
        }
    } else {
        while let Some(b) = blocks.pop() {
            if next(&mut rng).is_multiple_of(10) {
                kept.push(b);
            } else {
                drop(b);
            }
        }
    }
    (kept, alloc, t.elapsed())
}

fn main() {
    let name = if cfg!(feature = "mimalloc") { "mimalloc" } else { "system" };
    let clustered = std::env::args().nth(1).as_deref() == Some("clustered");
    let base = footprint();
    let start = Instant::now();
    let handles: Vec<_> = (0..THREADS)
        .map(|i| std::thread::spawn(move || worker(0x9E37_79B9_7F4A_7C15 ^ ((i as u64 + 1) * 0x1234_5679), clustered)))
        .collect();
    let mut kept = Vec::new();
    let (mut alloc, mut free) = (Duration::ZERO, Duration::ZERO);
    for h in handles {
        let (k, a, f) = h.join().unwrap();
        kept.push(k);
        alloc = alloc.max(a);
        free = free.max(f);
    }
    let total = start.elapsed();
    let peak = lean_sys::peak_footprint_bytes().unwrap_or(0);
    let after_free = footprint();
    lean_sys::release_free_memory();
    let after_release = footprint();
    std::thread::sleep(Duration::from_secs(4));
    let settled = footprint();
    let live: usize = kept.iter().flatten().map(|b| b.len()).sum();
    println!(
        "{name:9} {} total {:6.0} ms (alloc {:5.0}, free {:5.0}) | footprint MB: peak {:6.1} after-free {:6.1} after-release {:6.1} settled-4s {:6.1} | live data {:.1} MB",
        if clustered { "clustered" } else { "random   " },
        total.as_secs_f64() * 1e3,
        alloc.as_secs_f64() * 1e3,
        free.as_secs_f64() * 1e3,
        mb(peak.saturating_sub(base)),
        mb(after_free.saturating_sub(base)),
        mb(after_release.saturating_sub(base)),
        mb(settled.saturating_sub(base)),
        live as f64 / 1048576.0,
    );
}
