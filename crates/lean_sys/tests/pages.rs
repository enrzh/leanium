//! `PageVec` gives memory back when it is dropped. Own file, so it runs in its
//! own process.
use lean_sys::{memory, PageVec};

#[cfg(target_os = "macos")]
#[test]
fn dropping_returns_memory_at_once() {
    let footprint = || memory().footprint_bytes.unwrap_or(0) as i64;
    let base = footprint();
    for round in 0..20u64 {
        let v: PageVec<u64> = (0..4_000_000 + round * 1000).collect();
        let alive = footprint() - base;
        assert!(alive > 30 << 20, "{alive}");
        drop(v);
        let after = footprint() - base;
        assert!(after < 1 << 20, "round {round}: {after} bytes stay");
    }
}
