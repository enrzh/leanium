//! Footprint after freeing blocks with and without `release_free_memory`.
//! `release_probe <block bytes> <keep 1 of N, 0 = free all> <rel|norel>`.
use lean_sys::*;
fn fp() -> f64 { memory().footprint_bytes.unwrap() as f64 / 1048576.0 }
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let size: usize = a[1].parse().unwrap();
    let keep_every: usize = a[2].parse().unwrap(); // keep 1 of N (0 = free all)
    let rel = a[3] == "rel";
    let n = 200 * 1024 * 1024 / size;
    let mut v: Vec<Option<Box<[u8]>>> = (0..n).map(|i| Some(vec![i as u8; size].into_boxed_slice())).collect();
    let alloc = fp();
    let mut kept = Vec::new();
    for (i, b) in v.iter_mut().enumerate() {
        let b = b.take();
        if keep_every != 0 && i % keep_every == 0 { kept.push(b); }
    }
    drop(v);
    let free = fp();
    if rel { release_free_memory(); }
    let after = fp();
    let mut s = String::new();
    for k in 1..=6 { std::thread::sleep(std::time::Duration::from_millis(1000)); s += &format!(" {:.0}", fp()); let _ = k; }
    println!("size {size} keep1/{keep_every} {a3}: alloc {alloc:.0} free {free:.0} release {after:.0} then/s:{s}  (kept {})", kept.len(), a3 = a[3]);
}
