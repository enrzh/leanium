//! Review of whole WebP files through the public interface: cut off, changed
//! at random, and at all sizes that the painter asks for.

use lean_paint::*;

struct Dice(u64);
impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) % sides as u64) as usize
    }
}

/// A picture without a white or a magenta pixel.
fn lossy(w: u32, h: u32, quality: u8) -> Vec<u8> {
    let rgb: Vec<u8> = (0..w * h).flat_map(|i| [(i % w * 2 % 200) as u8, (i / w * 3 % 120) as u8, (i * 7 % 60) as u8]).collect();
    let mut out = Vec::new();
    let mut e = image_webp::WebPEncoder::new(&mut out);
    let mut params = image_webp::EncoderParams::default();
    (params.use_lossy, params.lossy_quality) = (true, quality);
    e.set_params(params);
    e.encode(&rgb, w, h, image_webp::ColorType::Rgb8).unwrap();
    out
}

/// The same with a `VP8X` chunk and other chunks around the picture.
fn extended(simple: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut body = b"WEBPVP8X\x0a\0\0\0\x08\0\0\0".to_vec();
    body.extend(&(w - 1).to_le_bytes()[..3]);
    body.extend(&(h - 1).to_le_bytes()[..3]);
    body.extend(&simple[12..]);
    body.extend(b"EXIF\x05\0\0\0junk!\0");
    let mut out = b"RIFF".to_vec();
    out.extend((body.len() as u32).to_le_bytes());
    out.extend(body);
    out
}

const MARK: Color = Color::rgb(255, 0, 255);

/// Draws a file on a colour that is not in it. `None` if it is refused.
fn draw(data: &[u8], side: (u32, u32)) -> Option<((u32, u32), Vec<u8>)> {
    let images = ImageStore::default();
    let fonts = FontContext::without_system_fonts(FontBudget::default());
    let id = images.add(data.to_vec()).ok()?;
    let mut l = DisplayList::new();
    l.image(id, Rect::new(0.0, 0.0, side.0 as f32, side.1 as f32), None, Sampling::Smooth);
    let p = render(&l, &images, &fonts, side.0, side.1, 1.0, MARK).unwrap();
    Some((images.size(id).unwrap(), p.data().to_vec()))
}

/// The number of rows from the top without the mark, and that all below is it.
fn rows(px: &[u8], w: u32) -> Option<usize> {
    let marked = |p: &[u8]| p == [255, 0, 255, 255];
    let n = px.chunks(w as usize * 4).take_while(|r| !r.chunks(4).any(marked)).count();
    px[n * w as usize * 4..].chunks(4).all(marked).then_some(n)
}

/// What there is of a file that was cut off is the top of the picture, the
/// rest shows what is below it, and the size stays the same.
#[test]
fn cut_off_files_show_their_top() {
    for (w, h) in [(1, 1), (33, 50), (70, 90)] {
        let simple = lossy(w, h, 70);
        for file in [simple.clone(), extended(&simple, w, h)] {
            let (size, whole) = draw(&file, (w, h)).unwrap();
            assert_eq!((size, rows(&whole, w)), ((w, h), Some(h as usize)));
            let (mut most, mut refused, mut empty) = (0, 0, 0);
            for len in 0..file.len() {
                let Some((size, px)) = draw(&file[..len], (w, h)) else {
                    refused += 1;
                    continue;
                };
                assert_eq!(size, (w, h));
                let n = rows(&px, w).unwrap_or_else(|| panic!("{w} x {h}, {len}: not only the top"));
                empty += usize::from(n == 0);
                most = most.max(n);
                let sure = n.saturating_sub(24) * w as usize * 4;
                assert!(px[..sure] == whole[..sure], "{len}");
                // The same again: nothing of other pictures gets in.
                assert!(draw(&file[..len], (w, h)).unwrap().1 == px, "{len}");
                // Smaller, the rest is clear as well.
                if w > 8 {
                    let small = draw(&file[..len], (w / 4, h / 4)).unwrap().1;
                    let last = &small[small.len() - 4..];
                    assert!(n > h as usize - 8 || last == [255, 0, 255, 255], "{len}: {n}, {last:?}");
                }
            }
            println!("{w} x {h}, {} bytes: {refused} refused, {empty} without a row, up to {most} rows", file.len());
        }
    }
}

/// What comes before the cut still counts, as it does in a whole file.
#[test]
fn cut_off_files_keep_their_orientation() {
    let (w, h) = (30, 12);
    let file = |exif: &[u8], cut: usize| {
        let mut f = extended(&lossy(w, h, 70), w, h);
        f.truncate(f.len() - 14);
        f.extend(b"EXIF");
        f.extend((exif.len() as u32).to_le_bytes());
        f.extend(exif);
        f.extend(b"XMP \x02\0\0\0ab");
        // Exif data and XMP are announced.
        f[20] = 0x0c;
        let len = f.len() as u32 - 8;
        f[4..8].copy_from_slice(&len.to_le_bytes());
        f.truncate(f.len() - cut);
        f
    };
    // Little-endian TIFF with one entry: orientation 6, a quarter turn.
    let turned = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
    let whole = draw(&file(turned, 0), (h, w)).unwrap();
    assert_eq!(whole.0, (h, w));
    assert!(draw(&file(turned, 5), (h, w)).unwrap() == whole);
    // Without all of the Exif data it is not used.
    assert_eq!(draw(&file(turned, 12), (w, h)).unwrap().0, (w, h));
}

#[test]
fn changed_files_never_panic() {
    let n: usize = std::env::var("REVIEW30_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(2000);
    let mut good = Vec::new();
    for (w, h) in [(1, 1), (16, 16), (47, 31), (90, 20)] {
        let simple = lossy(w, h, 60);
        good.push(extended(&simple, w, h));
        good.push(simple);
    }
    let mut d = Dice(31);
    let (mut shown, mut slowest) = (0, std::time::Duration::ZERO);
    for i in 0..n {
        let mut data = good[d.roll(good.len())].clone();
        for _ in 0..1 + d.roll(4) {
            let len = data.len();
            let at = if d.roll(2) == 0 { d.roll(len.min(80)) } else { d.roll(len) };
            match d.roll(5) {
                0 => data.truncate(at.max(1)),
                1 => data[at] = [0, 1, 127, 255][d.roll(4)],
                _ => data[at] ^= 1 << d.roll(8),
            }
        }
        let start = std::time::Instant::now();
        let side = [(47, 31), (12, 9), (100, 100), (3, 200)][d.roll(4)];
        shown += usize::from(draw(&data, side).is_some());
        let took = start.elapsed();
        slowest = slowest.max(took);
        assert!(took.as_secs() < 20, "{i}: {took:?}");
    }
    println!("{shown} of {n} are not refused, the slowest took {slowest:?}");
}

/// A file drawn at a second, larger size elsewhere: the pixels of the first
/// one change if it is decoded at another scale, so the area has them as well.
#[test]
fn a_larger_copy_of_a_file_changes_the_small_one() {
    let images = ImageStore::default();
    let fonts = FontContext::without_system_fonts(FontBudget::default());
    let rgb: Vec<u8> = (0..128 * 128 * 3u32).map(|i| (i.wrapping_mul(i).wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    let mut file = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_raw(128, 128, rgb).unwrap().write_to(&mut file, image::ImageFormat::Png).unwrap();
    let id = images.add(file.into_inner()).unwrap();
    let mut old = DisplayList::new();
    old.image(id, Rect::new(0.0, 0.0, 16.0, 16.0), None, Sampling::Smooth);
    let mut new = old.clone();
    new.image(id, Rect::new(40.0, 0.0, 128.0, 128.0), None, Sampling::Smooth);
    let area = new.changed_area(&old).unwrap();
    let paint = |l: &DisplayList| render(l, &images, &fonts, 170, 130, 1.0, Color::WHITE).unwrap().data().to_vec();
    let (a, b) = (paint(&old), paint(&new));
    let inside = |i: usize| {
        let (x, y) = ((i % 170) as f32, (i / 170) as f32);
        x >= area.x && x < area.right() && y >= area.y && y < area.bottom()
    };
    let off = (0..130 * 170).filter(|i| !inside(*i)).map(|i| a[i * 4].abs_diff(b[i * 4])).max().unwrap_or(0);
    assert!(off <= 2, "off by {off} outside of {area:?}");
    // One of the same size changes nothing about the first.
    let mut same = old.clone();
    same.image(id, Rect::new(40.0, 0.0, 16.0, 16.0), None, Sampling::Smooth);
    assert!(same.changed_area(&old).unwrap().x >= 39.0);
}

/// Another place of the larger one, where rounding to whole pixels gives it
/// another size, must not change the small one, or the area has it as well.
#[test]
fn a_copy_that_moves_by_a_part_of_a_pixel_changes_no_other() {
    let images = ImageStore::default();
    let fonts = FontContext::without_system_fonts(FontBudget::default());
    let rgb: Vec<u8> = (0..128 * 128 * 3u32).map(|i| (i.wrapping_mul(i).wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    let mut file = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_raw(128, 128, rgb).unwrap().write_to(&mut file, image::ImageFormat::Png).unwrap();
    let id = images.add(file.into_inner()).unwrap();
    for (width, x) in [(64.4, 40.3), (63.6, 40.2), (32.5, 40.5)] {
        let list = |x| {
            let mut l = DisplayList::new();
            l.image(id, Rect::new(0.0, 0.0, 16.0, 16.0), None, Sampling::Smooth);
            l.image(id, Rect::new(x, 40.0, width, width), None, Sampling::Smooth);
            l
        };
        let (old, new) = (list(40.0), list(x));
        let small = |l| render(l, &images, &fonts, 16, 16, 1.0, Color::WHITE).unwrap().data().to_vec();
        let area = new.changed_area(&old).unwrap();
        assert!(small(&old) == small(&new) || area.x < 16.0, "{width}: {area:?}");
    }
}

/// Only a file that ends early may lack chunks. One that is all there and wrong
/// is refused, also if there is a picture in it.
#[test]
fn whole_files_that_are_wrong_are_refused() {
    let (w, h) = (30, 12);
    let good = extended(&lossy(w, h, 70), w, h);
    let with = |more: &[u8], flags: u8, missing: usize| {
        let mut f = good.clone();
        f.extend(more);
        f[20] = flags;
        let len = (f.len() + missing - 8) as u32;
        f[4..8].copy_from_slice(&len.to_le_bytes());
        f
    };
    assert!(draw(&with(b"", 8, 0), (w, h)).is_some());
    // XMP that is announced and not there: only if something is missing.
    assert!(draw(&with(b"", 12, 0), (w, h)).is_none());
    assert!(draw(&with(b"", 12, 10), (w, h)).is_some());
    // Two pictures.
    let two = b"VP8L\x06\0\0\0\x2f\0\0\0\0\0";
    assert!(draw(&with(two, 8, 0), (w, h)).is_none());
    assert!(draw(&with(two, 8, 10), (w, h)).is_none());
}
