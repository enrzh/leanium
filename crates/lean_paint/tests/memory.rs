//! Peak memory of decoding. Alone in its binary, so that no other test
//! allocates at the same time.

use image::{ExtendedColorType, ImageEncoder};
use lean_paint::*;
use peak_alloc::PeakAlloc;

#[global_allocator]
static HEAP: PeakAlloc = PeakAlloc;

#[test]
fn large_images_are_not_decoded_in_full() {
    let (w, h) = (3000u32, 2000u32);
    let full = (w * h * 3) as usize;
    let rgb: Vec<u8> = (0..w * h)
        .flat_map(|i| [(i % w / 12) as u8, (i / w / 8) as u8, (i % 7) as u8])
        .collect();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .write_image(&rgb, w, h, ExtendedColorType::Rgb8)
        .unwrap();
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&rgb, w, h, ExtendedColorType::Rgb8)
        .unwrap();
    drop(rgb);
    let fonts = FontContext::without_system_fonts(FontBudget::default());
    for (name, data) in [("jpeg", jpeg), ("png", png)] {
        let images = ImageStore::default();
        let id = images.add(data).unwrap();
        let mut list = DisplayList::new();
        list.image(
            id,
            Rect::new(0.0, 0.0, 300.0, 200.0),
            None,
            Sampling::Smooth,
        );
        let before = HEAP.current_usage();
        HEAP.reset_peak_usage();
        render(&list, &images, &fonts, 300, 200, 1.0, Color::WHITE).unwrap();
        let peak = HEAP.peak_usage() - before;
        println!("{name}: peak {peak} bytes, all pixels take {full}");
        assert!(peak < full / 16, "{name}: {peak}");
    }
}
