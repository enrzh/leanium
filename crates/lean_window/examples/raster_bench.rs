//! Raster threads on real pages: time from the first request until a view and
//! one more below it are painted by new threads, and until 10,000 px are.
//! `cargo run --release -p lean_window --example raster_bench -- SCALE URL...`
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::Instant;

use lean_layout::{layout_document, Size};
use lean_paint::{FontContext, RasterAssets};
use lean_shell::{style, LoadOptions, PageLoader, Viewport};
use lean_window::raster::Raster;
use lean_window::scene::{row_area, Band, Geometry, Scene};
use lean_window::tiles::TILE;

struct Images<'a>(&'a lean_shell::LoadedPage);
impl lean_layout::ImageResolver for Images<'_> {
    fn element_image(&self, _: &lean_dom::Document, n: lean_dom::NodeId) -> Option<lean_layout::ResolvedImage> {
        let i = self.0.images.for_node(n)?;
        Some(lean_layout::ResolvedImage { id: i.id, size: Size::new(i.width as f32, i.height as f32) })
    }
    fn url_image(&self, u: &str) -> Option<lean_layout::ResolvedImage> {
        let i = self.0.images.get(u)?;
        Some(lean_layout::ResolvedImage { id: i.id, size: Size::new(i.width as f32, i.height as f32) })
    }
}

fn mb() -> f64 {
    lean_sys::memory().footprint_bytes.unwrap_or(0) as f64 / 1048576.0
}

fn main() {
    let mut args = std::env::args().skip(1);
    let scale: f32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let vp = Viewport { width: 1280.0, height: 720.0, device_pixel_ratio: scale };
    for url in args {
        let fonts = FontContext::new();
        let page = PageLoader::new().load(&url, &LoadOptions { viewport: vp, ..Default::default() }).expect("page loads");
        let styles = style(&page, vp);
        let l = layout_document(&page.document, &styles, &fonts, &Images(&page), Size::new(vp.width, vp.height));
        let px = |v: f32| (v * scale) as u32;
        let g = Geometry { content: (px(vp.width), px(l.content_size().height).max(1)), scale, shift: 0 };
        let scene = Scene::new(g);
        let rows = g.content.1.min(px(10_000.0)).div_ceil(TILE);
        for row in 0..rows {
            let mut list = l.display_list(&fonts, row_area(&g, row));
            list.shrink_to_fit();
            let assets = RasterAssets::like(&scene.some_assets(row), &list, &fonts, &page.images.store);
            scene.put(row, Band { list: std::sync::Arc::new(list), assets, scale, page: 0 });
        }
        println!("{} at {scale}x, {} kB of images", url.rsplit('/').nth(1).unwrap_or(&url), page.images.store.memory_usage().encoded_bytes >> 10);
        let first = px(2.0 * vp.height).div_ceil(TILE).min(rows);
        for threads in [1, 2, 4] {
            let (mut start, mut all, mut memory) = (f64::INFINITY, f64::INFINITY, 0f64);
            for _ in 0..8 {
                let before = mb();
                let (tx, rx) = channel();
                let raster = Raster::new(threads, 32 << 20, Arc::new(move || { let _ = tx.send(()); }));
                let run = |rows: std::ops::Range<u32>| {
                    let cols = g.content.0.div_ceil(TILE);
                    let tiles: Vec<_> = rows.flat_map(|r| (0..cols).map(move |c| (c, r))).collect();
                    let keys = scene.spots(&tiles).into_iter().filter_map(|s| s.key);
                    let jobs: Vec<_> = keys.filter_map(|k| scene.job(k, false)).collect();
                    let (count, mut done) = (jobs.len(), 0);
                    let t = Instant::now();
                    raster.want(jobs, &Default::default());
                    while done < count {
                        let _ = rx.recv();
                        done += raster.take().len();
                    }
                    t.elapsed().as_secs_f64() * 1e3
                };
                start = start.min(run(0..first));
                all = all.min(run(0..rows));
                memory = memory.max(mb() - before);
            }
            println!("  {threads} threads: two views {start:.2} ms, 10,000 px {all:.1} ms, footprint +{memory:.1} MB");
        }
    }
}
