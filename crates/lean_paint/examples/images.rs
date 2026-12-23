//! What decoding a picture costs, and pages with many pictures.
//!
//! `images -- FILE WIDTH` draws one picture WIDTH pixels wide and prints the
//! time, the peak of the footprint above what there was before, and what stays
//! decoded. The peak is that of the process, so each case needs a run of its own.
//!
//! `images -- gen DIR` writes pictures in all formats, and pages with 8, 50
//! and 200 of them.

use image::{DynamicImage, ExtendedColorType, ImageEncoder, ImageFormat, RgbImage};
use lean_paint::*;
use std::path::Path;
use std::time::Instant;

/// Something like a photo: smooth parts, edges and some noise.
fn photo(w: u32, h: u32, seed: u32) -> RgbImage {
    let mut noise = seed.wrapping_mul(2_654_435_761) | 1;
    let k = 1000.0 / w as f32;
    let turn = seed as f32 * 0.7;
    RgbImage::from_fn(w, h, |x, y| {
        noise ^= noise << 13;
        noise ^= noise >> 17;
        noise ^= noise << 5;
        let (u, v) = (x as f32 * k, y as f32 * k);
        let waves = (u * 0.02 + turn).sin() * (v * 0.03).cos();
        let hill = if v > 400.0 + 80.0 * (u * 0.01 + turn).sin() { 60.0 } else { 0.0 };
        let grain = (noise % 9) as f32;
        let c = |base: f32, f: f32| (base + f * waves * 60.0 - hill + grain).clamp(0.0, 255.0) as u8;
        image::Rgb([c(120.0, 1.0), c(140.0, 0.6), c(170.0 - v * 0.05, -0.8)])
    })
}

fn progressive(name: &str) -> bool {
    name.ends_with("-prog.jpg")
}

fn write(path: &Path, image: &RgbImage) {
    let (w, h) = image.dimensions();
    let mut out = Vec::new();
    match path.extension().and_then(|e| e.to_str()) {
        Some("jpg") => image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 82)
            .write_image(image, w, h, ExtendedColorType::Rgb8)
            .expect("encodes"),
        Some("webp") => {
            let mut params = image_webp::EncoderParams::default();
            params.use_lossy = true;
            params.lossy_quality = 80;
            let mut e = image_webp::WebPEncoder::new(&mut out);
            e.set_params(params);
            e.encode(image, w, h, image_webp::ColorType::Rgb8).expect("encodes");
        }
        Some("gif") => {
            let mut e = image::codecs::gif::GifEncoder::new_with_speed(&mut out, 30);
            for i in 0..4 {
                let frame = DynamicImage::ImageRgb8(photo(w, h, i)).into_rgba8();
                e.encode_frame(image::Frame::new(frame)).expect("encodes");
            }
        }
        _ => {
            let mut c = std::io::Cursor::new(Vec::new());
            DynamicImage::ImageRgb8(image.clone()).write_to(&mut c, ImageFormat::Png).expect("encodes");
            out = c.into_inner();
        }
    }
    std::fs::write(path, out).expect("can write");
}

fn generate(dir: &Path) {
    std::fs::create_dir_all(dir).expect("can write");
    let large = photo(6000, 4000, 1);
    for ext in ["jpg", "png", "webp"] {
        write(&dir.join(format!("large.{ext}")), &large);
    }
    write(&dir.join("large.gif"), &photo(2000, 1500, 1));
    // Sizes as they come out of cameras, shops and content systems.
    let sizes = [(1200, 800), (1600, 1067), (1024, 683), (900, 600), (2000, 1333), (1280, 853)];
    for count in [8usize, 50, 200] {
        let mut html = String::from(
            "<!doctype html><style>body{margin:20px;width:1200px;font:14px sans-serif}\
             figure{float:left;margin:10px;width:280px}img{width:280px;height:187px;display:block}</style>",
        );
        for i in 0..count {
            let ext = ["jpg", "png", "webp", "jpg", "jpg", "webp", "gif", "jpg"][i % 8];
            let name = format!("p{i}.{ext}");
            let path = dir.join(&name);
            if !path.exists() {
                let (w, h) = if ext == "gif" { (480, 320) } else { sizes[i % sizes.len()] };
                write(&path, &photo(w, h, i as u32));
            }
            html += &format!("<figure><img src={name}>Picture {i}</figure>");
        }
        std::fs::write(dir.join(format!("page{count}.html")), html).expect("can write");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args[0] == "gen" {
        return generate(Path::new(&args[1]));
    }
    let width: f32 = args[1].parse().expect("a width");
    let file = std::fs::read(&args[0]).expect("a picture");
    let images = ImageStore::new(256 << 20);
    let fonts = FontContext::without_system_fonts(FontBudget::default());
    let id = images.add(file).expect("a picture");
    let (w, h) = images.size(id).expect("just added");
    let height = (width * h as f32 / w as f32).round();
    let mut list = DisplayList::new();
    list.image(id, Rect::new(0.0, 0.0, width, height), None, Sampling::Smooth);
    let tile = DeviceRect { x: 0, y: 0, width: 256, height: 256 };
    let footprint = || lean_sys::memory().footprint_bytes.unwrap_or(0) as f64;
    let before = footprint();
    let start = Instant::now();
    let page = render_region(&list, &images, &fonts, 1.0, Color::WHITE, tile).expect("valid size");
    let first = start.elapsed().as_secs_f64() * 1e3;
    let peak = lean_sys::peak_footprint_bytes().unwrap_or(0) as f64 - before;
    drop(page);
    let mut best = first;
    for _ in 0..4 {
        images.purge_decoded();
        let start = Instant::now();
        render_region(&list, &images, &fonts, 1.0, Color::WHITE, tile).expect("valid size");
        best = best.min(start.elapsed().as_secs_f64() * 1e3);
    }
    let mb = |v: f64| v / 1048576.0;
    let kind = if progressive(&args[0]) { " (progressive)" } else { "" };
    println!(
        "{:<16} {w}x{h}{kind} at {width}: {best:.1} ms, peak +{:.1} MB, held {:.2} MB",
        Path::new(&args[0]).file_name().and_then(|n| n.to_str()).unwrap_or(""),
        mb(peak),
        mb(images.memory_usage().decoded_bytes as f64),
    );
}
