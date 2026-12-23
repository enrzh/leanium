//! Memory goes back to the system. One test, so that nothing else in the
//! process moves the footprint.
mod common;
use common::*;
use lean_js::MemoryPressure;

/// The footprint in MB. Zero on systems that do not know it.
fn footprint() -> f64 {
    lean_sys::memory().footprint_bytes.unwrap_or(0) as f64 / 1048576.0
}

#[test]
fn closed_pages_leave_nothing() {
    const OBJECTS: &str = "var kept = Array.from({ length: 2e5 }, (_, i) => ({ i, next: [i] })); kept.length";
    const BUFFERS: &str = "var buffers = Array.from({ length: 16 }, () => new Uint8Array(1 << 20).fill(1)); 1";
    let (mut first, _) = page("");
    run(&mut first, OBJECTS);
    run(&mut first, "kept = null");
    first.low_memory(MemoryPressure::Critical);
    let one = footprint();
    // Twice, as the second time must do with what is there.
    for _ in 0..2 {
        let mut others: Vec<_> = (0..6).map(|_| page("").0).collect();
        for js in &mut others {
            assert_eq!(run(js, OBJECTS), "200000");
            assert_eq!(run(js, BUFFERS), "1");
            js.run_until_idle(std::time::Duration::from_millis(5));
        }
        let all = footprint();
        drop(others);
        let left = footprint();
        assert!(one == 0.0 || all > one + 100.0, "{one} {all}");
        assert!(left < one + 12.0, "one page {one}, seven {all}, then {left}");
    }
    // A live page gives back what it no longer uses.
    run(&mut first, OBJECTS);
    run(&mut first, BUFFERS);
    let full = footprint();
    run(&mut first, "kept = buffers = null");
    first.low_memory(MemoryPressure::Critical);
    let left = footprint();
    assert!(left < one + 12.0, "one page {one}, full {full}, then {left}");
    assert_eq!(run(&mut first, "1 + 1"), "2");
}
