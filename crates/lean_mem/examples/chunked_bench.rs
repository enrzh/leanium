//! Random and sequential reads of `ChunkedVec` against `Vec`, and growth by
//! pushing. Median of 15 runs.
//!
//! `cargo run --release -p lean_mem --example chunked_bench`

use lean_mem::ChunkedVec;
use std::hint::black_box;
use std::time::Instant;

fn median(mut f: impl FnMut() -> f64) -> f64 {
    let mut t: Vec<f64> = (0..15).map(|_| f()).collect();
    t.sort_by(f64::total_cmp);
    t[7]
}

/// xorshift, so every run reads the same indices.
fn indices(n: usize, count: usize) -> Vec<u32> {
    let mut s = 0x9E37_79B9_7F4A_7C15u64;
    (0..count)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s % n as u64) as u32
        })
        .collect()
}

fn run<T: Copy + Default + Sum>(name: &str, n: usize) {
    let idx = indices(n, 4_000_000);
    let vec: Vec<T> = (0..n).map(T::from_index).collect();
    let chunked: ChunkedVec<T> = vec.iter().copied().collect();
    let per = |ms: f64, count: usize| ms * 1e6 / count as f64;
    let rand_vec = median(|| {
        let t = Instant::now();
        let mut acc = 0u64;
        for &i in &idx {
            acc = acc.wrapping_add(vec[i as usize].sum());
        }
        black_box(acc);
        per(t.elapsed().as_secs_f64() * 1e3, idx.len())
    });
    let rand_chunked = median(|| {
        let t = Instant::now();
        let mut acc = 0u64;
        for &i in &idx {
            acc = acc.wrapping_add(chunked[i as usize].sum());
        }
        black_box(acc);
        per(t.elapsed().as_secs_f64() * 1e3, idx.len())
    });
    let seq_vec = median(|| {
        let t = Instant::now();
        let mut acc = 0u64;
        for i in 0..n {
            acc = acc.wrapping_add(vec[i].sum());
        }
        black_box(acc);
        per(t.elapsed().as_secs_f64() * 1e3, n)
    });
    let seq_idx = median(|| {
        let t = Instant::now();
        let mut acc = 0u64;
        for i in 0..n {
            acc = acc.wrapping_add(chunked[i].sum());
        }
        black_box(acc);
        per(t.elapsed().as_secs_f64() * 1e3, n)
    });
    let seq_iter = median(|| {
        let t = Instant::now();
        let mut acc = 0u64;
        for v in chunked.iter() {
            acc = acc.wrapping_add(v.sum());
        }
        black_box(acc);
        per(t.elapsed().as_secs_f64() * 1e3, n)
    });
    let push_vec = median(|| {
        let t = Instant::now();
        let mut v = Vec::new();
        for i in 0..n {
            v.push(T::from_index(i));
        }
        black_box(&v);
        per(t.elapsed().as_secs_f64() * 1e3, n)
    });
    let push_chunked = median(|| {
        let t = Instant::now();
        let mut v = ChunkedVec::new();
        for i in 0..n {
            v.push(T::from_index(i));
        }
        black_box(&v);
        per(t.elapsed().as_secs_f64() * 1e3, n)
    });
    println!(
        "{name:>9} x {n:>9}: random read ns/op Vec {rand_vec:5.2} Chunked {rand_chunked:5.2} ({:+.0}%) | \
         sequential [i] {seq_vec:4.2} vs {seq_idx:4.2}, iter() {seq_iter:4.2} | push Vec {push_vec:5.2} Chunked {push_chunked:5.2}",
        (rand_chunked / rand_vec - 1.0) * 100.0
    );
}

trait Sum {
    fn from_index(i: usize) -> Self;
    fn sum(&self) -> u64;
}
impl Sum for u32 {
    fn from_index(i: usize) -> Self {
        i as u32
    }
    fn sum(&self) -> u64 {
        u64::from(*self)
    }
}
impl Sum for [u32; 8] {
    fn from_index(i: usize) -> Self {
        [i as u32; 8]
    }
    fn sum(&self) -> u64 {
        u64::from(self[0]) + u64::from(self[7])
    }
}
impl Sum for [u64; 32] {
    fn from_index(i: usize) -> Self {
        [i as u64; 32]
    }
    fn sum(&self) -> u64 {
        self[0] + self[31]
    }
}

fn main() {
    for n in [10_000, 1_000_000, 8_000_000] {
        run::<u32>("u32", n);
    }
    for n in [10_000, 1_000_000, 4_000_000] {
        run::<[u32; 8]>("32 bytes", n);
    }
    run::<[u64; 32]>("256 bytes", 500_000);
}
