//! Tiles of a text page on 1, 2 and 4 threads, and what a glyph lookup costs
//! with one cache per thread or one locked cache for all.
//!
//! `cargo run --release -p lean_paint --example threads`

use lean_mem::BudgetedCache;
use lean_paint::*;
use std::hint::black_box;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::Instant;

fn best(runs: usize, mut f: impl FnMut()) -> f64 {
    (0..runs)
        .map(|_| {
            let start = Instant::now();
            f();
            start.elapsed().as_secs_f64() * 1000.0
        })
        .fold(f64::INFINITY, f64::min)
}

fn text_page(fonts: &FontContext) -> DisplayList {
    let request = FontRequest::new([FontFamily::Generic(GenericFamily::SansSerif)]);
    let line = "The quick brown fox jumps over the lazy dog, 0123456789 times; \
                while Pack my box with five dozen liquor jugs keeps running. ";
    let mut list = DisplayList::new();
    for i in 0..400 {
        let text: String = line.chars().cycle().skip(i * 7 % 120).take(170).collect();
        for run in fonts.shape(&text, &request, 14.0) {
            let at = Point::new(20.0, 20.0 * i as f32 + 15.0);
            list.shaped_run(&run, at, Color::rgb(30, 30, 30), None);
        }
    }
    list
}

type Cache = BudgetedCache<(u32, u32), Vec<u8>>;
const SHARDS: u32 = 16;
const LOOKUPS: u32 = 2_000_000;

fn cache(shards: u32) -> Vec<Mutex<Cache>> {
    let caches: Vec<_> = (0..shards)
        .map(|_| Mutex::new(Cache::new(2 << 20)))
        .collect();
    for i in 0..300u32 {
        let mut c = caches[(i % shards) as usize].lock().unwrap();
        let _ = c.insert((i % 3, i), vec![7; 80], 80);
    }
    caches
}

fn main() {
    let (fonts, images) = (FontContext::new(), ImageStore::default());
    let list = text_page(&fonts);
    let assets = RasterAssets::new(&list, &fonts, &images);
    let tile = |i: u32| DeviceRect {
        x: (i % 5 * 256) as i32,
        y: (i / 5 * 256) as i32,
        width: 256,
        height: 256,
    };
    const TILES: u32 = 5 * 8000u32.div_ceil(256);
    let own = best(20, || {
        for i in 0..TILES {
            let _ = black_box(render_region(
                &list,
                &images,
                &fonts,
                1.0,
                Color::WHITE,
                tile(i),
            ));
        }
    });
    println!("{TILES} tiles, single-threaded API: {own:.2} ms");
    let decoded = DecodedImages::new(32 << 20);
    for threads in [1, 2, 4] {
        let rasterizers: Vec<_> = (0..threads)
            .map(|_| Rasterizer::new(2 << 20, decoded.clone()))
            .collect();
        let mut rasterizers = rasterizers;
        let time = best(20, || {
            let next = AtomicU32::new(0);
            std::thread::scope(|s| {
                for r in &mut rasterizers {
                    let (next, list, assets) = (&next, &list, &assets);
                    s.spawn(move || loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= TILES {
                            break;
                        }
                        let _ =
                            black_box(r.render_region(list, assets, 1.0, Color::WHITE, tile(i)));
                    });
                }
            });
        });
        let glyphs: usize = rasterizers.iter().map(Rasterizer::glyph_bytes).sum();
        println!(
            "  {threads} rasterisers: {time:.2} ms, {} kB of glyphs",
            glyphs >> 10
        );
    }

    for threads in [1u32, 2, 4] {
        let locked = |shards: u32| {
            let caches = cache(shards);
            best(5, || {
                std::thread::scope(|s| {
                    for t in 0..threads {
                        let caches = &caches;
                        s.spawn(move || {
                            let mut sum = 0u64;
                            for i in 0..LOOKUPS {
                                let i = (i * 7 + t) % 300;
                                let c = caches[(i % shards) as usize].lock().unwrap();
                                sum += c.get(&(i % 3, i)).map_or(0, |v| u64::from(v[40]));
                            }
                            black_box(sum);
                        });
                    }
                });
            }) * 1e6
                / f64::from(LOOKUPS)
        };
        let own = best(5, || {
            std::thread::scope(|s| {
                for t in 0..threads {
                    s.spawn(move || {
                        let caches = cache(1);
                        let c = caches[0].lock().unwrap();
                        let mut sum = 0u64;
                        for i in 0..LOOKUPS {
                            let i = (i * 7 + t) % 300;
                            sum += c.get(&(i % 3, i)).map_or(0, |v| u64::from(v[40]));
                        }
                        black_box(sum);
                    });
                }
            });
        }) * 1e6
            / f64::from(LOOKUPS);
        println!(
            "{threads} threads, ns per lookup: own cache {own:.1}, {SHARDS} locked shards {:.1}, one lock {:.1}",
            locked(SHARDS),
            locked(1)
        );
    }
}
