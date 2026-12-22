//! What it costs to keep a tile: painting it again, or packing it with LZ4.
//! `cargo run --release -p lean_window --example tile_pack -- SCALE URL...`
use lean_layout::{layout_document, Size};
use lean_mem::{decompress, Codec, Compressor};
use lean_paint::{render_region, Color, DeviceRect, FontContext, Rect};
use lean_shell::{style, LoadOptions, PageLoader, Viewport};
use lean_window::tiles::{Pixels, Tile, TILE};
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

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

fn stats(v: &mut [f64]) -> String {
    v.sort_by(f64::total_cmp);
    let at = |p: usize| v.get(v.len() * p / 100).copied().unwrap_or(0.0);
    format!("{:.3}/{:.3}/{:.2}", at(50), at(95), v.last().copied().unwrap_or(0.0))
}

fn main() {
    let mut args = std::env::args().skip(1);
    let scale: f32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let vp = Viewport { width: 1280.0, height: 720.0, device_pixel_ratio: scale };
    println!("ms as median/p95/max");
    for url in args {
        let fonts = FontContext::new();
        let page = PageLoader::new().load(&url, &LoadOptions { viewport: vp, ..Default::default() }).expect("page loads");
        let styles = style(&page, vp);
        let l = layout_document(&page.document, &styles, &fonts, &Images(&page), Size::new(vp.width, vp.height));
        let mut packer = Compressor::new();
        let (mut paint, mut pack, mut unpack) = (Vec::new(), Vec::new(), Vec::new());
        let (mut tiles, mut solid, mut packed) = (0, 0, 0);
        let rows = ((l.content_size().height * scale / TILE as f32).ceil() as i32).min(200);
        for row in 0..rows {
            let y = (row * TILE as i32) as f32 / scale;
            let list = l.display_list(&fonts, Rect::new(0.0, y, vp.width, TILE as f32 / scale));
            for col in 0..(vp.width * scale / TILE as f32).ceil() as i32 {
                let region = DeviceRect { x: col * TILE as i32, y: 0, width: TILE, height: TILE };
                let t = Instant::now();
                let p = render_region(&list, &page.images.store, &fonts, scale, Color::WHITE, region).expect("valid size");
                let tile = Tile::new(&p, None);
                paint.push(ms(t));
                tiles += 1;
                let Pixels::Bitmap(_) = &tile.pixels else {
                    solid += 1;
                    continue;
                };
                let (mut small, mut back) = (Vec::new(), vec![0; p.data().len()]);
                let t = Instant::now();
                let codec = packer.compress(Codec::Fast, p.data(), &mut small);
                pack.push(ms(t));
                packed += small.len();
                let t = Instant::now();
                decompress(codec, &small, &mut back).expect("own data");
                unpack.push(ms(t));
            }
        }
        let raw = (tiles - solid) * (TILE * TILE * 4) as usize;
        println!(
            "{}: {tiles} tiles, {solid} of one colour, LZ4 {:.1}x; paint {} pack {} unpack {}",
            url.rsplit('/').nth(1).unwrap_or(&url),
            raw as f64 / packed.max(1) as f64,
            stats(&mut paint),
            stats(&mut pack),
            stats(&mut unpack)
        );
    }
}
