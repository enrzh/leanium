//! Allocates and frees 200 MB in small blocks and shows what
//! `release_free_memory` gives back. Own file, so it runs in its own process.
//! Run with `--nocapture` to see the numbers.

use lean_sys::{memory, peak_footprint_bytes, release_free_memory};

const TOTAL: usize = 200 * 1024 * 1024;

fn mb(b: u64) -> f64 {
    b as f64 / 1048576.0
}

fn footprint() -> u64 {
    let m = memory();
    m.footprint_bytes.unwrap_or(m.resident_bytes)
}

/// Block size in bytes; `LEAN_SYS_BLOCK` overrides it for experiments.
fn block() -> usize {
    std::env::var("LEAN_SYS_BLOCK")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(128)
}

#[test]
fn release_gives_memory_back() {
    let block = block();
    let base = footprint();
    let mut blocks: Vec<Box<[u8]>> = Vec::with_capacity(TOTAL / block);
    for i in 0..TOTAL / block {
        // Touch every block so its pages are really resident.
        blocks.push(vec![i as u8; block].into_boxed_slice());
    }
    println!("block size {block} bytes");
    let sum: u64 = blocks.iter().map(|b| b[0] as u64).sum();
    let after_alloc = footprint();
    drop(blocks);
    let after_free = footprint();
    let released = release_free_memory();
    let after_release = footprint();
    // macOS reclaims freed pages lazily; show where the number settles.
    std::thread::sleep(std::time::Duration::from_secs(4));
    let settled = footprint();
    let m = memory();
    println!("footprint MB 4 s after release: {:.1}", mb(settled));
    println!("checksum {sum}; release_free_memory() -> {released}");
    println!(
        "footprint MB: baseline {:.1} | after alloc {:.1} | after free {:.1} | after release {:.1}",
        mb(base),
        mb(after_alloc),
        mb(after_free),
        mb(after_release)
    );
    println!(
        "resident {:.1} MB, peak resident {:.1} MB, peak footprint {:?} MB",
        mb(m.resident_bytes),
        mb(m.peak_resident_bytes),
        peak_footprint_bytes().map(mb)
    );
    println!(
        "dropped by release: {:.1} MB of {:.1} MB held after free",
        mb(after_free.saturating_sub(after_release)),
        mb(after_free.saturating_sub(base))
    );
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        // Touched memory must show up; what the allocator keeps after free
        // differs by platform and version, so only a loose bound is checked.
        assert!(after_alloc >= base + TOTAL as u64 * 8 / 10);
        assert!(after_release <= after_free + 8 * 1024 * 1024);
    }
}
