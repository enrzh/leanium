//! Median timings of the cache-sensitive paths: warm glyph cache, cold glyph
//! cache, warm image store, cold (re-decoded) image.
//!
//! `cargo run --release -p lean_paint --example cachebench`

use image::{ExtendedColorType, ImageEncoder};
use lean_paint::*;
use std::time::Instant;

fn median(runs: usize, mut f: impl FnMut()) -> (f64, f64, f64) {
    let mut t: Vec<f64> = (0..runs)
        .map(|_| {
            let start = Instant::now();
            f();
            start.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    t.sort_by(f64::total_cmp);
    (t[t.len() / 2], t[0], t[t.len() - 1])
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

fn photo(w: u32, h: u32) -> Vec<u8> {
    let rgb: Vec<u8> = (0..w * h)
        .flat_map(|p| {
            let (x, y) = (p % w, p / w);
            [(x * 255 / w) as u8, (y * 255 / h) as u8, ((x * 7 + y * 3) ^ (x * y / 64)) as u8 / 4]
        })
        .collect();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)
        .write_image(&rgb, w, h, ExtendedColorType::Rgb8)
        .expect("encoding works");
    out
}

fn main() {
    let fonts = FontContext::new();
    let images = ImageStore::default();
    let paint = |list: &DisplayList, w, h| {
        drop(render(list, &images, &fonts, w, h, 1.0, Color::WHITE).expect("valid size"))
    };
    let text = text_page(&fonts);
    // Many small images, drawn repeatedly: the image-store lookup path.
    let mut boxes = DisplayList::new();
    let ids: Vec<ImageId> = (0..50u32)
        .map(|i| {
            let rgba = (0..96 * 96u32)
                .flat_map(|p| [(p % 96) as u8 * 2, (p / 96) as u8 * 2, i as u8 * 5, 255])
                .collect();
            images.add_rgba(96, 96, rgba).expect("valid size")
        })
        .collect();
    let jpegs: Vec<ImageId> = (0..40u32).map(|i| images.add(photo(400 + i, 300)).unwrap()).collect();
    for i in 0..4000 {
        let r = Rect::new((i % 20) as f32 * 64.0, (i / 20) as f32 * 32.0, 60.0, 28.0);
        boxes.image(ids[i % 50], r, None, Sampling::Smooth);
        boxes.image(jpegs[i % 40], r, None, Sampling::Smooth);
    }
    let big = images.add(photo(4000, 3000)).unwrap();
    let mut one = DisplayList::new();
    one.image(big, Rect::new(0.0, 0.0, 1200.0, 900.0), None, Sampling::Smooth);

    paint(&text, 1280, 8000);
    paint(&boxes, 1280, 8000);
    let n = 41;
    let show = |name: &str, (m, lo, hi): (f64, f64, f64)| {
        println!("{name:<22} median {m:8.2} ms   range {lo:.2}..{hi:.2}");
    };
    show("text warm", median(n, || paint(&text, 1280, 8000)));
    show(
        "text cold glyphs",
        median(n, || {
            fonts.purge();
            paint(&text, 1280, 8000)
        }),
    );
    show("images warm", median(n, || paint(&boxes, 1280, 8000)));
    show(
        "images cold",
        median(n, || {
            images.purge_decoded();
            paint(&boxes, 1280, 8000)
        }),
    );
    show(
        "big jpeg cold",
        median(11, || {
            images.purge_decoded();
            paint(&one, 1200, 900)
        }),
    );
    let m = (fonts.memory_usage(), images.memory_usage());
    println!("fonts {:?}\nimages {:?}", m.0, m.1);
}
