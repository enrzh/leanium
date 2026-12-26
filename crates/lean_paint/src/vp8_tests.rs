//! The tests of `vp8`, beside it as `lean_decode` takes that module by its path.

use crate::vp8::*;
use image_webp::vp8::Vp8Decoder;

/// Compares with a decoder that keeps the whole picture. Returns whether
/// there is one at all.
fn compare(data: &[u8], what: &dyn std::fmt::Display) -> bool {
    // It has asserts for some broken streams.
    let Ok(Ok(whole)) = std::panic::catch_unwind(|| Vp8Decoder::decode_frame(data)) else {
        return false;
    };
    let d = Decoder::new(data).unwrap_or_else(|| panic!("{what}: nothing"));
    let (w, h) = (d.width, d.height);
    assert_eq!((w, h), (whole.width.into(), whole.height.into()), "{what}");
    let stride = w.next_multiple_of(16);
    let mut y = 0;
    let count = d.lines(|l| {
        assert!(l.luma == &whole.ybuf[y * stride..][..w], "{what}: luma {y}");
        let far = if y % 2 == 0 { (y / 2).max(1) - 1 } else { (y / 2 + 1).min(h.div_ceil(2) - 1) };
        for (line, at) in [y / 2, far].into_iter().enumerate() {
            let row = at * stride / 2..(at + 1) * stride / 2;
            assert!(l.blue[line] == &whole.ubuf[row.clone()], "{what}: blue {y} {line}");
            assert!(l.red[line] == &whole.vbuf[row], "{what}: red {y} {line}");
        }
        y += 1;
    });
    assert_eq!((count, y), (h, h), "{what}");
    true
}

fn encoded(w: u32, h: u32, quality: u8, noise: u32) -> Vec<u8> {
    let mut seed = w * 31 + h;
    let mut roll = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        seed >> 8
    };
    let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i / 3 % w * 3 + i / 3 / w * 2 + i % 3 * 40 + roll() % noise) as u8).collect();
    let mut out = Vec::new();
    let mut e = image_webp::WebPEncoder::new(&mut out);
    let mut params = image_webp::EncoderParams::default();
    (params.use_lossy, params.lossy_quality) = (true, quality);
    e.set_params(params);
    e.encode(&rgb, w, h, image_webp::ColorType::Rgb8).unwrap();
    out.split_off(20)
}

#[test]
fn rows_are_those_of_the_whole_picture() {
    for (w, h) in [(1, 1), (16, 16), (17, 8), (33, 49), (150, 97)] {
        for (quality, noise) in [(5, 1), (50, 60), (95, 255)] {
            assert!(compare(&encoded(w, h, quality, noise), &format!("{w} x {h}, {quality}")));
        }
    }
}

#[test]
fn random_streams_give_the_same() {
    let (mut seed, mut same) = (5u32, 0);
    let mut roll = |sides: usize| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as usize % sides
    };
    for round in 0..4000 {
        let good = encoded(20 + roll(50) as u32, 20 + roll(40) as u32, 30 + roll(60) as u8, 1 + roll(200) as u32);
        let mut data = good.clone();
        // Mostly the head, where the modes, filters and steps are.
        for _ in 0..1 + roll(3) {
            let most = if roll(4) == 0 { data.len() } else { 40.min(data.len()) };
            data[10 + roll(most - 10)] ^= 1 << roll(8);
        }
        // So that it does not end too soon.
        data.extend((0..4000).map(|_| roll(256) as u8));
        same += usize::from(compare(&data, &round));
    }
    assert!(same > 1000, "{same}");
}
