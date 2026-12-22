//! Cost of the steps behind a scrolled frame, without a window:
//! `cargo run --release -p lean_window --example tile_bench -- URL [SCALE]`.
use lean_layout::{layout_document, Size};
use lean_paint::{recycle, render_region, Color, DeviceRect, FontContext, Rect};
use lean_shell::{style, LoadOptions, PageLoader, Viewport};
use std::time::Instant;

struct Images<'a>(&'a lean_shell::LoadedPage);
impl lean_layout::ImageResolver for Images<'_> {
    fn element_image(
        &self,
        _: &lean_dom::Document,
        n: lean_dom::NodeId,
    ) -> Option<lean_layout::ResolvedImage> {
        self.0
            .images
            .for_node(n)
            .map(|i| lean_layout::ResolvedImage {
                id: i.id,
                size: Size::new(i.width as f32, i.height as f32),
            })
    }
    fn url_image(&self, u: &str) -> Option<lean_layout::ResolvedImage> {
        self.0.images.get(u).map(|i| lean_layout::ResolvedImage {
            id: i.id,
            size: Size::new(i.width as f32, i.height as f32),
        })
    }
}

fn mb() -> f64 {
    lean_sys::memory().footprint_bytes.unwrap_or(0) as f64 / 1048576.0
}

fn main() {
    let mut args = std::env::args().skip(1);
    let url = args.next().expect("URL");
    let scale: f32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(1.0);
    println!("start {:.1} MB", mb());
    let t = Instant::now();
    let f1 = FontContext::new();
    println!("FontContext::new {:?} {:.1} MB", t.elapsed(), mb());
    let vp = Viewport {
        width: 1280.0,
        height: 720.0,
        device_pixel_ratio: scale,
    };
    let opts = LoadOptions {
        viewport: vp,
        ..Default::default()
    };
    let t = Instant::now();
    let page = PageLoader::new().load(&url, &opts).unwrap();
    println!("load {:?} {:.1} MB", t.elapsed(), mb());
    let t = Instant::now();
    let styles = style(&page, vp);
    let l = layout_document(
        &page.document,
        &styles,
        &f1,
        &Images(&page),
        Size::new(vp.width, vp.height),
    );
    println!(
        "layout {:?} {:?} {:?} {:.1} MB",
        t.elapsed(),
        l.content_size(),
        l.stats(),
        mb()
    );
    let t = Instant::now();
    let r = page
        .document
        .document_element()
        .and_then(|n| l.node_rect(n));
    println!("node_rect {:?} {r:?}", t.elapsed());
    let tile = lean_window::tiles::TILE;
    let rows = (l.content_size().height * scale / tile as f32).ceil() as i32;
    let (mut rec, mut ras) = (Vec::new(), Vec::new());
    for row in 0..rows {
        let t = Instant::now();
        let y = (row * tile as i32) as f32 / scale;
        let list = l.display_list(&f1, Rect::new(0.0, y, vp.width, tile as f32 / scale));
        rec.push(t.elapsed().as_secs_f64() * 1e3);
        for col in 0..(vp.width * scale / tile as f32).ceil() as i32 {
            let t = Instant::now();
            let p = render_region(
                &list,
                &page.images.store,
                &f1,
                scale,
                Color::WHITE,
                DeviceRect {
                    x: col * tile as i32,
                    y: 0,
                    width: tile,
                    height: tile,
                },
            )
            .unwrap();
            std::hint::black_box(p.data().len());
            recycle(p);
            ras.push(t.elapsed().as_secs_f64() * 1e3);
        }
    }
    for (name, v) in [("record row", &mut rec), ("raster tile", &mut ras)] {
        v.sort_by(f64::total_cmp);
        println!(
            "{name}: n={} median {:.2} p95 {:.2} max {:.2} sum {:.0} ms",
            v.len(),
            v[v.len() / 2],
            v[v.len() * 95 / 100],
            v[v.len() - 1],
            v.iter().sum::<f64>()
        );
    }
    println!("end {:.1} MB", mb());
}
