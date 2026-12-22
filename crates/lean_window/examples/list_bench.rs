//! Display lists of whole pages: size, recording and replay time, and a hash
//! of the pixels to compare two builds.
//! `cargo run --release -p lean_window --example list_bench -- SCALE URL...`
use lean_layout::{layout_document, Size};
use lean_paint::{recycle, render_region, Color, DeviceRect, FontContext, Rect};
use lean_shell::{style, LoadOptions, PageLoader, Viewport};
use std::time::Instant;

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

fn main() {
    let mut args = std::env::args().skip(1);
    let scale: f32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let vp = Viewport { width: 1280.0, height: 720.0, device_pixel_ratio: scale };
    println!("elements  kB  B/element  record ms  replay ms  pixels  page");
    for url in args {
        let fonts = FontContext::new();
        let page = PageLoader::new().load(&url, &LoadOptions { viewport: vp, ..Default::default() }).expect("page loads");
        let styles = style(&page, vp);
        let l = layout_document(&page.document, &styles, &fonts, &Images(&page), Size::new(vp.width, vp.height));
        let elements = page.document.descendants(page.document.root()).filter(|n| page.document.is_element(*n)).count();
        let size = l.content_size();
        let whole = Rect::new(0.0, 0.0, vp.width.max(size.width), vp.height.max(size.height));
        let mut record = f64::INFINITY;
        let mut bytes = 0;
        let runs = if elements > 100_000 { 9 } else { 25 };
        let mut list = l.display_list(&fonts, whole);
        for _ in 0..runs {
            let t = Instant::now();
            list = l.display_list(&fonts, whole);
            list.shrink_to_fit();
            record = record.min(t.elapsed().as_secs_f64() * 1e3);
            bytes = list.memory_usage();
        }
        // Up to 6,000 px from each end, in tiles.
        let height = (size.height * scale).ceil() as i32;
        let rows: Vec<i32> = (0..height).step_by(256).filter(|y| *y < 6000 || *y > height - 6000).collect();
        let (mut replay, mut hash) = (f64::INFINITY, 0u64);
        for _ in 0..runs.min(7) {
            hash = 0xcbf2_9ce4_8422_2325;
            let mut time = 0.0;
            for &y in &rows {
                for x in (0..(vp.width * scale) as i32).step_by(256) {
                    let region = DeviceRect { x, y, width: 256, height: 256 };
                    let t = Instant::now();
                    let p = render_region(&list, &page.images.store, &fonts, scale, Color::WHITE, region).expect("valid size");
                    time += t.elapsed().as_secs_f64() * 1e3;
                    for c in p.data().chunks_exact(8) {
                        hash = (hash ^ u64::from_le_bytes(c.try_into().unwrap_or_default())).wrapping_mul(0x100_0000_01b3).rotate_left(23);
                    }
                    recycle(p);
                }
            }
            replay = replay.min(time);
        }
        let name = url.trim_end_matches('/').rsplit('/').next().unwrap_or(&url);
        println!("{elements}  {:.0}  {:.1}  {record:.3}  {replay:.2}  {hash:016x}  {name}", bytes as f64 / 1e3, bytes as f64 / elements.max(1) as f64);
    }
}
