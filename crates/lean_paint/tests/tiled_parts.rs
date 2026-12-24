//! Tiles that show a part of an image, as borders made of pictures need them.

use lean_paint::*;

/// 30 x 30 in nine squares, each with its own colour.
fn nine(images: &ImageStore) -> ImageId {
    let pixel = |i: usize| {
        let (x, y) = (i % 30 / 10, i / 30 / 10);
        [40 + 80 * x as u8, 40 + 80 * y as u8, 0, 255]
    };
    images.add_rgba(30, 30, (0..900).flat_map(pixel).collect::<Vec<u8>>()).unwrap()
}

fn draw(images: &ImageStore, src: Option<Rect>, tiling: Tiling, turn: Option<Affine>, sampling: Sampling) -> Pixmap {
    let mut l = DisplayList::new();
    if let Some(t) = turn {
        l.push_transform(t);
    }
    let id = nine(images);
    l.tiled_part(id, src, Rect::new(5.0, 5.0, 60.0, 40.0), tiling, sampling);
    if turn.is_some() {
        l.pop_transform();
    }
    render(&l, images, &FontContext::new(), 80, 80, 1.0, Color::WHITE).unwrap()
}

#[test]
fn only_the_part_is_on_the_tiles() {
    for sampling in [Sampling::Smooth, Sampling::Pixelated] {
        for (turn, repeat) in [(None, true), (None, false), (Some(Affine::rotate_degrees(3.0)), true)] {
            let images = ImageStore::default();
            let tiling = Tiling {
                tile: Rect::new(10.0, 5.0, 7.0, 40.0),
                repeat_x: repeat,
                repeat_y: false,
                spacing: Point::new(1.0, 0.0),
            };
            let p = draw(&images, Some(Rect::new(10.0, 20.0, 10.0, 10.0)), tiling, turn, sampling);
            let mut seen = 0;
            for c in p.pixels() {
                let c = c.demultiply();
                // The middle one of the last row on white, or white.
                let part = |v: u8, ink: i32| (255 - i32::from(v)) as f32 / (255 - ink) as f32;
                let (r, g, b) = (part(c.red(), 120), part(c.green(), 200), part(c.blue(), 0));
                assert!((r - b).abs() < 0.03 && (g - b).abs() < 0.05, "{c:?}");
                seen += u32::from(b > 0.9);
            }
            let want = if repeat { 50 * 40 } else { 7 * 40 };
            assert!(seen > want && seen < want + 500 || seen == want, "{seen} of {want}");
        }
    }
}

#[test]
fn the_whole_image_as_a_part_is_the_image() {
    let images = ImageStore::default();
    for size in [13.0, 30.0, 47.0] {
        let tiling = Tiling { tile: Rect::new(9.0, 8.0, size, size), repeat_x: true, repeat_y: true, spacing: Point::default() };
        let whole = draw(&images, None, tiling, None, Sampling::Smooth);
        let part = draw(&images, Some(Rect::new(0.0, 0.0, 30.0, 30.0)), tiling, None, Sampling::Smooth);
        let far = whole.data().iter().zip(part.data()).map(|(a, b)| a.abs_diff(*b)).max();
        assert!(far <= Some(1), "{size}: {far:?}");
    }
}

#[test]
fn odd_parts_are_harmless() {
    let images = ImageStore::default();
    let start = std::time::Instant::now();
    let odd = [f32::NAN, f32::INFINITY, -1e30, -5.0, 0.0, 1e-20, 29.0, 1e30];
    for a in odd {
        for b in odd {
            for tile in [1e-6, 3.0, 1e9] {
                let tiling = Tiling { tile: Rect::new(a, 5.0, tile, 4.0), repeat_x: true, repeat_y: b > 0.0, spacing: Point::default() };
                draw(&images, Some(Rect::new(a, b, 10.0, 10.0)), tiling, None, Sampling::Smooth);
                draw(&images, Some(Rect::new(0.0, 0.0, a, b)), tiling, None, Sampling::Smooth);
            }
        }
    }
    assert!(start.elapsed().as_secs() < 60);
}

#[test]
fn parts_of_drawings_are_stretched() {
    let images = ImageStore::default();
    // Only the left half is blue, and there is no size but the proportions.
    let svg = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 100 100'><path fill='#f00' d='M0 0h100v100H0z'/><path fill='#00f' d='M0 0h50v100H0z'/></svg>";
    let id = images.add(svg.as_bytes().to_vec()).unwrap();
    let tiling = Tiling { tile: Rect::new(0.0, 40.0, 80.0, 20.0), repeat_x: true, repeat_y: false, spacing: Point::default() };
    let mut l = DisplayList::new();
    l.image(id, Rect::new(0.0, 0.0, 80.0, 20.0), Some(Rect::new(0.0, 0.0, 50.0, 50.0)), Sampling::Smooth);
    l.tiled_part(id, Some(Rect::new(50.0, 0.0, 50.0, 100.0)), Rect::new(0.0, 40.0, 80.0, 20.0), tiling, Sampling::Smooth);
    let p = render(&l, &images, &FontContext::new(), 80, 80, 1.0, Color::WHITE).unwrap();
    for (i, c) in p.pixels().iter().enumerate() {
        let c = c.demultiply();
        let want = match i / 80 {
            0..20 => (0, 0, 255),
            40..60 => (255, 0, 0),
            _ => (255, 255, 255),
        };
        assert_eq!((c.red(), c.green(), c.blue()), want, "{} {}", i % 80, i / 80);
    }
}
