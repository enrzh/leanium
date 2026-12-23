//! `PageVec` gives memory back when it is dropped. Own file, so it runs in its
//! own process.
use lean_sys::PageVec;

#[cfg(target_os = "macos")]
#[test]
fn dropping_returns_memory_at_once() {
    let footprint = || lean_sys::memory().footprint_bytes.unwrap_or(0) as i64;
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

#[test]
fn zeroed_arrays_can_be_filled_by_several_threads() {
    use std::sync::atomic::Ordering;
    for n in [0usize, 1, 100, 300_000] {
        let mut v = PageVec::<u32>::zeroed(n);
        assert!(v.len() == n && v.iter().all(|x| *x == 0));
        assert!(PageVec::<u8>::zeroed(n).iter().all(|x| *x == 0));
        let cells = v.as_atomic();
        std::thread::scope(|s| {
            for t in 0..4 {
                s.spawn(move || {
                    for i in (t..n).step_by(4) {
                        cells[i].store(i as u32 + 1, Ordering::Relaxed);
                    }
                });
            }
        });
        v.push(7);
        assert!(v[..n].iter().enumerate().all(|(i, x)| *x == i as u32 + 1));
    }
}
