//! The `leanium` headless pipeline (load, style, layout, paint, PNG) with a
//! switchable global allocator and memory readings at four points.
//!
//! `allocbench <url-or-file> [hold_ms]` prints one line of `key=value`.
//! Build twice: without and with `--features mimalloc`.
//! Peak footprint comes from `/usr/bin/time -l` around the whole process.

use std::time::{Duration, Instant};

use lean_paint::{Color, FontContext};
use lean_shell::{
    capture, default_renderer, style, CaptureOptions, LoadOptions, PageLoader, Viewport,
};

#[cfg(feature = "mimalloc")]
#[global_allocator]
static ALLOC: lean_sys::MiMalloc = lean_sys::MiMalloc;

fn mb(b: u64) -> f64 {
    b as f64 / 1048576.0
}

fn footprint() -> u64 {
    let m = lean_sys::memory();
    m.footprint_bytes.unwrap_or(m.resident_bytes)
}

fn main() {
    if std::env::var_os("ALLOCBENCH_TUNE").is_some() {
        lean_sys::tune_allocator();
    }
    let mut args = std::env::args().skip(1);
    let url = args.next().expect("url");
    let hold = Duration::from_millis(args.next().and_then(|s| s.parse().ok()).unwrap_or(300));
    let started = Instant::now();
    let viewport = Viewport { width: 1280.0, height: 720.0, device_pixel_ratio: 1.0 };
    let opts = LoadOptions { viewport, ..LoadOptions::default() };

    let t = Instant::now();
    let loader = PageLoader::new();
    let page = loader.load(&url, &opts).unwrap_or_else(|e| panic!("{e}"));
    let load = t.elapsed();

    let t = Instant::now();
    let mut styles = style(&page, viewport);
    let styled = t.elapsed();

    let mut fonts = FontContext::new();
    let cap = capture(
        &page,
        &mut styles,
        default_renderer(),
        &mut fonts,
        &CaptureOptions { viewport, full_page: false, background: Color::WHITE },
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let work = started.elapsed();
    let rendered = footprint();

    // Caches purged, free memory handed back, then let the OS settle.
    let freed = fonts.purge() + page.images.store.purge_decoded();
    let t = Instant::now();
    let _ = lean_sys::release_free_memory();
    let release = t.elapsed();
    std::thread::sleep(hold);
    let purged = footprint();

    // Page gone as well (a closed tab).
    drop(cap.png);
    drop(styles);
    drop(page);
    drop(loader);
    drop(fonts);
    let _ = lean_sys::release_free_memory();
    std::thread::sleep(hold);
    let closed = footprint();

    println!(
        "work_ms={:.0} load_ms={:.0} style_ms={:.0} release_ms={:.1} rendered_mb={:.1} purged_mb={:.1} closed_mb={:.1} cache_freed_mb={:.1}",
        work.as_secs_f64() * 1e3,
        load.as_secs_f64() * 1e3,
        styled.as_secs_f64() * 1e3,
        release.as_secs_f64() * 1e3,
        mb(rendered),
        mb(purged),
        mb(closed),
        mb(freed as u64),
    );
}
