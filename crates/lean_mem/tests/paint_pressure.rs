//! End to end: a laid out document and some images are painted, the pressure
//! controller is driven to Critical, and the paint caches give their bytes
//! back. Painting again afterwards gives the same pixels.
//!
//! `cargo test -p lean_mem --release --test paint_pressure -- --nocapture`
//! prints the table.

use std::rc::Rc;

use lean_dom::parse_html;
use lean_layout::{layout_document, NoImages, Size};
use lean_mem::{
    MemoryPressure, PressureConfig, PressureController, PressureSource, ReclaimStage, Visibility,
};
use lean_paint::{
    encode_png, render, Color, DisplayList, FontContext, FontReclaim, ImageReclaim, ImageStore,
    Pixmap, Rect, Sampling,
};
use lean_style::{compute_styles, StyleContext};

struct Fixed(MemoryPressure);

impl PressureSource for Fixed {
    fn poll(&mut self) -> MemoryPressure {
        self.0
    }
}

fn page() -> String {
    let mut html = String::from(
        "<!doctype html><html><body style='font-family:sans-serif;margin:8px'><h1>Pressure</h1>",
    );
    for i in 0..300 {
        let size = 11 + i % 9;
        html.push_str(&format!(
            "<p style='font-size:{size}px;font-weight:{}'>Paragraph {i}: the quick brown fox jumps over \
             the lazy dog, 0123456789, PACK MY BOX with five dozen liquor jugs, &eacute;&uuml;&szlig;.</p>",
            if i % 5 == 0 { 700 } else { 400 }
        ));
    }
    html.push_str("</body></html>");
    html
}

/// A noisy picture, encoded as PNG so the store has to decode it.
fn png(seed: u32) -> Vec<u8> {
    let mut pixmap = Pixmap::new(300, 200).expect("valid size");
    for (i, px) in pixmap.data_mut().chunks_exact_mut(4).enumerate() {
        let (x, y) = (i as u32 % 300, i as u32 / 300);
        px.copy_from_slice(&[(x + seed) as u8, (y * 2) as u8, (x ^ y ^ seed) as u8, 255]);
    }
    encode_png(&pixmap)
}

fn paint(list: &DisplayList, images: &ImageStore, fonts: &FontContext) -> Vec<u8> {
    render(list, images, fonts, 900, 1600, 1.0, Color::WHITE)
        .expect("valid size")
        .data()
        .to_vec()
}

#[test]
fn critical_pressure_empties_paint_caches_and_pixels_stay_the_same() {
    let fonts = Rc::new(FontContext::new());
    let images = Rc::new(ImageStore::default());
    let doc = parse_html(page().as_bytes(), None);
    let styles = compute_styles(&doc, &StyleContext::new(900.0, 800.0));
    let layout = layout_document(&doc, &styles, &fonts, &NoImages, Size::new(900.0, 800.0));
    let mut list = layout.display_list(&fonts, Rect::new(0.0, 0.0, 900.0, 1600.0));
    for i in 0..12u32 {
        let id = images.add(png(i * 17)).expect("a PNG");
        let at = Rect::new((i % 4) as f32 * 220.0, (i / 4) as f32 * 160.0, 200.0, 140.0);
        list.image(id, at, None, Sampling::Smooth);
    }

    let first = paint(&list, &images, &fonts);
    let before = (
        fonts.memory_usage().glyph_cache_bytes,
        images.memory_usage().decoded_bytes,
    );
    assert!(before.0 > 0 && before.1 > 0, "{before:?}");

    let glyphs = Rc::new(FontReclaim::new(fonts.clone()));
    let pixels = Rc::new(ImageReclaim::new(images.clone()));
    let mut controller = PressureController::new(Fixed(MemoryPressure::Critical), PressureConfig::default());
    controller.register("paint.glyphs", ReclaimStage::TrimCaches, 10, Visibility::Foreground, &glyphs);
    controller.register("paint.images", ReclaimStage::TrimCaches, 20, Visibility::Foreground, &pixels);

    // Moderate pressure leaves the foreground alone.
    assert_eq!(controller.reclaim_all(MemoryPressure::Moderate).freed, 0);
    let report = controller.reclaim_all(MemoryPressure::Critical);
    let after = (
        fonts.memory_usage().glyph_cache_bytes,
        images.memory_usage().decoded_bytes,
    );

    println!("| cache | bytes before | freed | bytes after | time |");
    println!("|---|---|---|---|---|");
    for (a, (b, a2)) in report.actions.iter().zip([(before.0, after.0), (before.1, after.1)]) {
        println!("| {} | {b} | {} | {a2} | {:?} |", a.name, a.freed, a.elapsed);
        assert!(a.freed > 0 && a2 == 0, "{a:?}");
    }
    assert_eq!(report.actions.len(), 2);
    // Glyphs carry per-entry bookkeeping that `freed` counts and the figure
    // for the cache bytes does too; mapped fonts come on top.
    assert!(report.actions[0].freed >= before.0);
    assert!(report.actions[1].freed >= before.1);

    // Everything is rebuilt on demand, with the same result.
    let second = paint(&list, &images, &fonts);
    assert!(first == second, "pixels changed after the caches were purged");
    let rebuilt = (
        fonts.memory_usage().glyph_cache_bytes,
        images.memory_usage().decoded_bytes,
    );
    assert_eq!(rebuilt, before, "the caches fill to the same size again");
}

#[test]
fn moderate_pressure_trims_background_caches_partly() {
    let fonts = Rc::new(FontContext::new());
    let images = Rc::new(ImageStore::default());
    let mut list = DisplayList::new();
    for i in 0..8u32 {
        let id = images.add(png(i * 31)).expect("a PNG");
        list.image(id, Rect::new(i as f32 * 100.0, 0.0, 90.0, 60.0), None, Sampling::Smooth);
    }
    let first = paint(&list, &images, &fonts);
    let held = images.memory_usage().decoded_bytes;
    let pixels = Rc::new(ImageReclaim::new(images.clone()));
    let mut controller = PressureController::new(Fixed(MemoryPressure::Moderate), PressureConfig::default());
    controller.register("paint.images", ReclaimStage::TrimCaches, 0, Visibility::Background, &pixels);
    let report = controller.reclaim_all(MemoryPressure::Moderate);
    let left = images.memory_usage().decoded_bytes;
    println!("moderate: {held} -> {left} decoded bytes, {} freed", report.freed);
    assert!(left <= held / 4 && left > 0, "{held} -> {left}");
    assert!(first == paint(&list, &images, &fonts));
}
