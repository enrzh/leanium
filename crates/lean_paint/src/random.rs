//! Image files with odd numbers in their heads. A page decides about every
//! byte of them, and a panic would end the browser. In a debug build,
//! overflows show as well. PNG files get new checksums, or nothing behind
//! those would ever see a changed number.

use std::cell::Cell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::Duration;

use crate::anim::tests::{apng_file, gif_file, specs, webp_file};
use crate::*;

thread_local! {
    /// Where the last panic was.
    static PLACE: Cell<String> = const { Cell::new(String::new()) };
}

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }

    fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())]
    }

    fn number(&mut self) -> u64 {
        let edges = [
            0,
            1,
            2,
            0x7f,
            0x80,
            0xff,
            0x7fff,
            0x8000,
            0xffff,
            0x7f_ffff,
            0xff_ffff,
            0x7fff_ffff,
            0x8000_0000,
            0xffff_ffff,
            u64::MAX >> 1,
            u64::MAX,
        ];
        match self.below(4) {
            0..=1 => self.of(&edges),
            2 => 1 << self.below(64),
            _ => self.below(70_000) as u64,
        }
    }

    fn change(&mut self, file: &mut Vec<u8>) {
        for _ in 0..1 + self.below(4) {
            // Most of what counts is at the beginning.
            let most = self.of(&[40, 120, 800, usize::MAX]);
            let at = self.below(file.len().min(most));
            match self.below(12) {
                0 => file.truncate(at),
                1 => drop(file.drain(at..(at + self.below(20)).min(file.len()))),
                2 => {
                    let part = file[at..(at + self.below(60)).min(file.len())].to_vec();
                    file.splice(at..at, part);
                }
                3 if !file.is_empty() => file[at] ^= 1 << self.below(8),
                _ => {
                    let (n, value) = (self.of(&[1, 2, 2, 3, 4, 4, 4, 8]), self.number());
                    let bytes = match self.below(2) {
                        0 => value.to_le_bytes()[..n].to_vec(),
                        _ => value.to_be_bytes()[8 - n..].to_vec(),
                    };
                    for (to, from) in file.iter_mut().skip(at).zip(bytes) {
                        *to = from;
                    }
                }
            }
        }
    }
}

fn crc(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |c, b| {
        (0..8).fold(c ^ u32::from(*b), |c, _| {
            if c & 1 == 1 {
                c >> 1 ^ 0xedb8_8320
            } else {
                c >> 1
            }
        })
    })
}

fn sign(png: &mut [u8]) {
    let mut at = 8;
    while let Some(len) = png.get(at..at + 4) {
        let len = u32::from_be_bytes(len.try_into().unwrap()) as usize;
        let end = at + 8 + len;
        if end + 4 > png.len() {
            break;
        }
        let sum = crc(&png[at + 4..end]);
        png[end..end + 4].copy_from_slice(&sum.to_be_bytes());
        at = end + 4;
    }
}

/// Little-endian TIFF data that turns the picture.
const TURNED: &[u8] = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";

fn files() -> Vec<Vec<u8>> {
    let rgb: Vec<u8> = (0..33 * 21 * 3u32).map(|i| (i * i >> 5) as u8).collect();
    let icc = moxcms::ColorProfile::new_display_p3().encode().unwrap();
    let mut out = Vec::new();
    for format in [
        image::ImageFormat::Png,
        image::ImageFormat::Jpeg,
        image::ImageFormat::WebP,
    ] {
        let mut file = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_raw(33, 21, rgb.clone())
            .unwrap()
            .write_to(&mut file, format)
            .unwrap();
        out.push(file.into_inner());
    }
    let mut png = Vec::new();
    let mut info = ::png::Info::with_size(33, 21);
    (info.color_type, info.bit_depth) = (::png::ColorType::Indexed, ::png::BitDepth::Two);
    (info.palette, info.trns) = (Some((0..12).collect()), Some(vec![0, 9].into()));
    (info.icc_profile, info.exif_metadata) = (Some(icc.clone().into()), Some(TURNED.into()));
    let mut w = ::png::Encoder::with_info(&mut png, info)
        .unwrap()
        .write_header()
        .unwrap();
    w.write_image_data(&[0x1b; 9 * 21]).unwrap();
    w.finish().unwrap();
    out.push(png);
    // The JPEG file with a profile and turned.
    let mut jpeg = out[1].clone();
    let mut exif = b"Exif\0\0".to_vec();
    exif.extend_from_slice(TURNED);
    let mut profile = b"ICC_PROFILE\0\x01\x01".to_vec();
    profile.extend_from_slice(&icc);
    for (kind, data) in [(0xe1, exif), (0xe2, profile)] {
        let mut part = vec![0xff, kind];
        part.extend_from_slice(&(data.len() as u16 + 2).to_be_bytes());
        part.extend_from_slice(&data);
        jpeg.splice(2..2, part);
    }
    out.push(jpeg);
    for name in ["progressive-420.jpg", "progressive-grey.jpg"] {
        out.push(
            std::fs::read(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap(),
        );
    }
    let mut lossy = Vec::new();
    let mut e = image_webp::WebPEncoder::new(&mut lossy);
    let mut params = image_webp::EncoderParams::default();
    (params.use_lossy, params.lossy_quality) = (true, 60);
    e.set_params(params);
    (e.set_icc_profile(icc), e.set_exif_metadata(TURNED.to_vec()));
    e.encode(&rgb, 33, 21, image_webp::ColorType::Rgb8).unwrap();
    out.push(lossy);
    let mut moving = specs(3, 4, true, true);
    out.extend([
        gif_file(&moving, Some(0), true),
        gif_file(&moving, Some(3), false),
        webp_file(&moving, 2),
    ]);
    moving[0].over = false;
    out.push(apng_file(&moving, 5));
    out
}

fn svg(r: &mut Random) -> Vec<u8> {
    let pattern = r.of(&[
        "<svg xmlns='http://www.w3.org/2000/svg' width='#' height='#' viewBox='# # # #'><rect x='#' width='#' height='#'/></svg>",
        "<svg xmlns='http://www.w3.org/2000/svg' width='#%' viewBox='0 0 # #' preserveAspectRatio='xMidYMid slice'><circle r='#' cx='#'/></svg>",
        "<svg xmlns='http://www.w3.org/2000/svg' height='#em' viewBox='#,#,#'><g transform='scale(#) translate(# #) rotate(#)'><path d='M# #h#v#a# # # 0 1 # #z' stroke='red' stroke-width='#' stroke-dasharray='# #'/></g></svg>",
"<svg xmlns='http://www.w3.org/2000/svg' width='90' height='90'><image x='#' width='#' height='#' preserveAspectRatio='xMidYMid slice' href=\"data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='#' height='#'%3E%3Ccircle r='#'/%3E%3C/svg%3E\"/><path d='M# #Q# # # #T# #' stroke='red' stroke-width='#'/></svg>",
"<svg xmlns='http://www.w3.org/2000/svg' width='90' height='90'><filter id='f' x='#' y='#' width='#' height='#' primitiveUnits='objectBoundingBox'><feMorphology operator='dilate' radius='# #'/><feTile x='#' width='#' height='#'/><feConvolveMatrix order='# 3' kernelMatrix='# # # # # # # # #' divisor='#' targetX='#'/></filter><rect filter='url(#f)' width='#' height='#' fill='red'/></svg>",
"<svg xmlns='http://www.w3.org/2000/svg' width='90' height='90'><filter id='f' x='#%' width='#%' filterUnits='userSpaceOnUse'><feTurbulence baseFrequency='# #' numOctaves='#' seed='#' stitchTiles='stitch'/><feDisplacementMap in2='SourceGraphic' scale='#' xChannelSelector='R'/><feDropShadow dx='#' dy='#' stdDeviation='# #'/></filter><rect filter='url(#f)' width='#' height='#' fill='red'/></svg>",
"<svg xmlns='http://www.w3.org/2000/svg' width='90' height='90'><filter id='f'><feDiffuseLighting surfaceScale='#' diffuseConstant='#'><fePointLight x='#' y='#' z='#'/></feDiffuseLighting><feSpecularLighting specularExponent='#'><feSpotLight x='#' z='#' pointsAtX='#' limitingConeAngle='#'/></feSpecularLighting><feComponentTransfer><feFuncR type='gamma' amplitude='#' exponent='#' offset='#'/><feFuncG type='table' tableValues='# # #'/></feComponentTransfer></filter><rect filter='url(#f)' width='#' height='#' fill='red'/></svg>",
"<svg xmlns='http://www.w3.org/2000/svg' width='90' height='90' font-family='x'><text x='# #' y='#' dx='# #' rotate='#' font-size='#' letter-spacing='#' word-spacing='#' textLength='#' stroke='red' stroke-width='#' text-decoration='underline'>A b<tspan dy='#' baseline-shift='#%' font-size='#%' dominant-baseline='no-change'>cd</tspan></text></svg>",
"<svg xmlns='http://www.w3.org/2000/svg' width='90' height='90' font-family='x'><path id='g' d='M# #Q# # # #L# #'/><text font-size='#' text-anchor='middle' textLength='#' lengthAdjust='spacingAndGlyphs'><textPath href='#g' startOffset='#%'>A b<tspan dy='#' baseline-shift='super'>cd</tspan></textPath></text><text writing-mode='tb' x='#' font-size='#'>ef</text></svg>",
"<svg xmlns='http://www.w3.org/2000/svg' width='90' height='90'><clipPath id='f' transform='scale(#) rotate(#)'><path d='M# #h#v#z'/><rect x='#' width='#' height='#'/></clipPath><rect clip-path='url(#f)' width='#' height='#'/></svg>",
"<svg xmlns='http://www.w3.org/2000/svg' width='90' height='90'><mask id='f' x='#' width='#' maskUnits='userSpaceOnUse' maskContentUnits='objectBoundingBox'><rect x='#' width='#' height='#' fill='red'/></mask><g transform='scale(#)'><rect mask='url(#f)' width='#' height='#' rx='#'/></g></svg>",
"<svg xmlns='http://www.w3.org/2000/svg' width='90' height='90'><pattern id='f' x='#' width='#' height='#' patternUnits='userSpaceOnUse' patternTransform='scale(#) rotate(#)' viewBox='0 # # #'><circle r='#'/></pattern><rect fill='url(#f)' stroke='url(#f)' stroke-width='#' stroke-miterlimit='#' width='#' height='#'/></svg>",
"<svg xmlns='http://www.w3.org/2000/svg' width='90' height='90'><radialGradient id='f' r='#' fx='#' cx='#%' gradientTransform='scale(#)'><stop offset='#' stop-color='red'/><stop offset='#%'/></radialGradient><marker id='g' markerWidth='#' refX='#' viewBox='0 0 # #'><circle r='#'/></marker><path d='M# #L# #' marker-end='url(#g)' stroke-width='#' stroke='url(#f)'/><rect fill='url(#f)' width='#' height='#'/></svg>",
        "<svg xmlns='http://www.w3.org/2000/svg' width='9' height='9'><filter id='f' x='#' width='#'><feGaussianBlur stdDeviation='#'/><feOffset dx='#'/></filter><rect filter='url(#f)' width='#' height='#' rx='#'/></svg>",
    ]);
    let mut out = String::new();
    for (i, part) in pattern.split('#').enumerate() {
        if i > 0 && !part.starts_with(['f', 'g']) {
            let odd = [
                "",
                "-1",
                "0",
                "1e-30",
                "1e4",
                "3e4",
                "1e6",
                "3e7",
                "1e9",
                "1e30",
                "1e-3",
                "1e-6",
                "1e38",
                "1e39",
                "-1e38",
                "1e400",
                "NaN",
                "inf",
                "0.0001",
                "2147483648",
                "99999999999999999999",
                ".",
            ];
            out += &match r.below(4) {
                0 => r.of(&odd).into(),
                _ => r.below(40).to_string(),
            };
        } else if i > 0 {
            out.push('#');
        }
        out += part;
    }
    out.into_bytes()
}

#[test]
fn heads_with_odd_numbers() {
    let number = |name| {
        std::env::var(name)
            .ok()
            .and_then(|v: String| v.parse::<u64>().ok())
    };
    let (rounds, first) = (
        number("ROUNDS").unwrap_or(3000),
        number("SEED").unwrap_or(1),
    );
    let files = files();
    let fonts = FontContext::without_system_fonts(FontBudget::default());
    for path in [
        "/System/Library/Fonts/Supplemental/Georgia.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSerif.ttf",
    ] {
        if let Ok(font) = std::fs::read(path) {
            fonts
                .register_font_face(font, crate::FontFace::new("x"))
                .unwrap();
            let text =
                "<svg xmlns='http://www.w3.org/2000/svg' font-family='x'><text>A</text></svg>";
            assert!(crate::svg_text::SvgFonts::find(text.as_bytes(), &fonts).is_some());
        }
    }
    let paint = |file: &[u8], r: &mut Random| {
        let images = ImageStore::new(1 << 22);
        let Ok(id) = images.add(file.to_vec()) else {
            return false;
        };
        let size = images.size(id).unwrap();
        images.intrinsic_size(id);
        let mut times = vec![Duration::ZERO, Duration::from_millis(70)];
        times.extend(images.animation_info(id).map(|i| i.loop_duration));
        times.extend([Duration::from_secs(3), Duration::from_secs(1 << 26)]);
        let (w, h) = r.of(&[(20.0, 9.0), (33.0, 21.0), (1.0, 40.0), (0.3, 300.0)]);
        for t in times {
            if images.animate(id, t, Some((w, h))).next_due.is_none() {
                break;
            }
        }
        let mut l = DisplayList::new();
        let part = Rect::new(size.0 as f32 * 0.4, 0.0, size.0 as f32 * 0.5, size.1 as f32);
        l.image(
            id,
            Rect::new(1.0, 1.0, w, h),
            (r.below(2) == 0).then_some(part),
            Sampling::Smooth,
        );
        render(&l, &images, &fonts, 40, 30, 1.0, Color::WHITE).unwrap();
        true
    };
    let mut r = Random(1);
    for (i, f) in files.iter().enumerate() {
        assert!(paint(f, &mut r), "file {i} is good");
    }
    let mut shown = vec![0; files.len() + 1];
    let mut foreign = 0;
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        PLACE.set(p.location().map(|l| l.to_string()).unwrap_or_default());
        usual(p);
    }));
    let mut slowest = (Duration::ZERO, 0);
    for seed in first..first + rounds {
        let mut r = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let kind = number("KIND").map_or(r.below(files.len() + 1), |k| files.len().min(k as usize));
        let file = match files.get(kind) {
            None => svg(&mut r),
            Some(f) => {
                let mut f = f.clone();
                r.change(&mut f);
                if f.starts_with(b"\x89PNG") && r.below(8) > 0 {
                    sign(&mut f);
                }
                f
            }
        };
        println!("seed {seed}, kind {kind}, {} bytes", file.len());
        if kind == files.len() {
            println!("{}", String::from_utf8_lossy(&file));
        }
        let start = std::time::Instant::now();
        let done = catch_unwind(AssertUnwindSafe(|| paint(&file, &mut r)));
        shown[kind] += usize::from(done.unwrap_or_else(|_| {
            let place = PLACE.take();
            // Known, and nothing else: in debug builds `image-webp` asserts
            // `255 < 255` where it blends with an alpha of 1.
            let known = place.contains("image-webp-0.2.5/src/alpha_blending.rs:23:");
            assert!(cfg!(debug_assertions) && known, "seed {seed}: {place}");
            foreign += 1;
            true
        }));
        slowest = slowest.max((start.elapsed(), seed));
        assert!(slowest.0 < Duration::from_secs(20), "seed {seed}");
    }
    println!("{foreign} times, a dependency complained");
    println!("{shown:?} of {rounds} are not refused, the slowest: {slowest:?}");
    assert!(
        rounds < 2000 || number("KIND").is_some() || shown.iter().all(|n| *n > 5),
        "{shown:?}"
    );
}
