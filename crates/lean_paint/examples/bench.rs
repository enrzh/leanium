//! Timings and peak heap use of the rasteriser on synthetic pages.
//!
//! `cargo run --release -p lean_paint --example bench`

use image::{ExtendedColorType, ImageEncoder};
use lean_paint::*;
use peak_alloc::PeakAlloc;
use std::time::Instant;

#[global_allocator]
static HEAP: PeakAlloc = PeakAlloc;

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

fn photo(w: u32, h: u32) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let v = (x * 7 + y * 3) ^ (x * y / 64);
            rgb.extend([(x * 255 / w) as u8, (y * 255 / h) as u8, v as u8 / 4]);
        }
    }
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)
        .write_image(&rgb, w, h, ExtendedColorType::Rgb8)
        .expect("encoding works");
    out
}

fn box_page(images: &ImageStore) -> DisplayList {
    let ids: Vec<ImageId> = (0..50u32)
        .map(|i| {
            let rgba = (0..96 * 96u32)
                .flat_map(|p| [(p % 96) as u8 * 2, (p / 96) as u8 * 2, i as u8 * 5, 255])
                .collect();
            images.add_rgba(96, 96, rgba).expect("valid size")
        })
        .collect();
    let mut list = DisplayList::new();
    for i in 0..5000u32 {
        let (x, y) = ((i % 25) as f32 * 51.0 + 3.0, (i / 25) as f32 * 40.0 + 2.0);
        let color = Color::rgb((i % 200) as u8, 120, 200);
        let rect = Rect::new(x, y, 46.0, 34.0);
        list.fill_rounded_rect(rect, CornerRadii::uniform(8.0), color);
        if i % 10 == 0 {
            let rect = rect.width.min(rect.height);
            let at = Rect::new(x + 4.0, y + 2.0, rect - 4.0, rect - 4.0);
            let clip = i % 20 == 0;
            if clip {
                list.push_clip_rounded_rect(at, CornerRadii::uniform(6.0));
            }
            list.image(ids[(i / 10) as usize % 50], at, None, Sampling::Smooth);
            if clip {
                list.pop_clip();
            }
        }
    }
    list
}

fn main() {
    let fonts = FontContext::new();
    let images = ImageStore::default();
    let paint = |list: &DisplayList| {
        render(list, &images, &fonts, 1280, 8000, 1.0, Color::WHITE).expect("valid size")
    };
    let tiles = |list: &DisplayList| {
        for y in (0..8000).step_by(256) {
            for x in (0..1280).step_by(256) {
                let region = DeviceRect {
                    x,
                    y,
                    width: 256,
                    height: 256,
                };
                render_region(list, &images, &fonts, 1.0, Color::WHITE, region).expect("valid");
            }
        }
    };
    let empty = DisplayList::new();
    let text = text_page(&fonts);
    let boxes = box_page(&images);
    // Endless loops for a profiler.
    match std::env::args().nth(1).as_deref() {
        Some("text") => loop {
            paint(&text);
        },
        Some("boxes") => loop {
            paint(&boxes);
        },
        Some("tiles") => loop {
            tiles(&boxes);
        },
        _ => {}
    }
    let glyphs: usize = text.text_runs().iter().map(|r| text.glyphs(r).len()).sum();
    println!(
        "empty 1280x8000: {:.1} ms",
        best(20, || drop(paint(&empty)))
    );
    println!(
        "text ({glyphs} glyphs): {:.1} ms",
        best(20, || drop(paint(&text)))
    );
    println!("  in 256 px tiles: {:.1} ms", best(5, || tiles(&text)));
    println!(
        "5k rounded rects + 500 images: {:.1} ms",
        best(20, || drop(paint(&boxes)))
    );
    println!("  in 256 px tiles: {:.1} ms", best(5, || tiles(&boxes)));

    let jpeg = photo(6000, 4000);
    println!("6000x4000 JPEG, {} kB", jpeg.len() / 1000);
    let id = images.add(jpeg).expect("valid file");
    for width in [600.0f32, 2000.0] {
        let mut list = DisplayList::new();
        let at = Rect::new(0.0, 0.0, width, width * 2.0 / 3.0);
        list.image(id, at, None, Sampling::Smooth);
        images.purge_decoded();
        let base = HEAP.current_usage();
        HEAP.reset_peak_usage();
        let start = Instant::now();
        let page = render(&list, &images, &fonts, 600, 400, 1.0, Color::WHITE);
        let time = start.elapsed().as_secs_f64() * 1000.0;
        let peak = (HEAP.peak_usage() - base) as f64 / 1e6;
        println!("  drawn {width} wide: {time:.1} ms, peak heap +{peak:.1} MB");
        drop(page);
    }
}
