//! Review of the blur: the pixels of many sizes and radii as one number, for a
//! comparison with another version, and the division with `f32`.

use lean_paint::*;

/// All sums that a box can have, up to the largest box (a sigma of 250).
#[test]
fn averages_are_exact_for_all_sums() {
    for size in 1..=520u32 {
        for sum in 0..=255 * size {
            let s = sum + size / 2;
            assert_eq!((s as f32 / size as f32) as u8, (s / size) as u8, "{sum} / {size}");
        }
    }
}

/// Made with the blur that did one row or column at a time (f80e81a).
const BEFORE: u64 = 0x6c39_106e_67cd_4678;

#[test]
fn blurs_have_the_pixels_of_before() {
    let images = ImageStore::default();
    let fonts = FontContext::without_system_fonts(FontBudget::default());
    let (mut hash, mut seed, mut count) = (0xcbf2_9ce4_8422_2325u64, 9u32, 0);
    for (w, h) in [(1, 1), (1, 40), (40, 1), (15, 17), (16, 16), (17, 15), (33, 70), (130, 31)] {
        let px: Vec<u8> = (0..w * h)
            .flat_map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let a = (seed >> 24) as u8;
                [(seed >> 8) as u8, (seed >> 13) as u8, (seed >> 18) as u8, if a < 60 { 0 } else { a }]
            })
            .collect();
        let id = images.add_rgba(w, h, px).unwrap();
        for sigma in [0.0, 0.05, 0.1, 0.3, 0.5, 0.9, 1.0, 2.0, 3.3, 8.0, 21.0, 60.0, 249.0, 250.0, 1e4, 1e30, f32::INFINITY, f32::NAN, -1.0] {
            for shadow in [false, true] {
                let color = Color::rgba(20, 90, 200, 230);
                let filter = match shadow {
                    true => Filter::DropShadow { offset: Point::new(3.0, -2.0), sigma, color },
                    false => Filter::Blur(sigma),
                };
                let mut l = DisplayList::new();
                l.push_filter(&[filter]);
                l.image(id, Rect::new(20.0, 20.0, w as f32, h as f32), None, Sampling::Pixelated);
                l.pop_layer();
                l.box_shadow(BoxShadow {
                    rect: Rect::new(60.0, 70.0, w as f32, h as f32),
                    radii: CornerRadii::uniform(4.0),
                    offset: Point::new(0.0, 0.0),
                    blur: sigma,
                    spread: 0.0,
                    color,
                });
                let p = render(&l, &images, &fonts, 180, 130, 1.0, Color::WHITE).unwrap();
                p.data().iter().for_each(|b| hash = (hash ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3));
                count += 1;
            }
        }
    }
    println!("{count} pictures: {hash:#x}");
    assert_eq!(hash, BEFORE);
}
