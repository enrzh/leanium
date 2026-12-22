//! Renders small display lists and checks pixels. Samples for manual review
//! go to `<target dir>/tmp/*.png`.

use image::ImageFormat;
use lean_paint::*;
use std::io::Cursor;

const RED: Color = Color::rgb(255, 0, 0);
const BLUE: Color = Color::rgb(0, 0, 255);

fn paint(list: &DisplayList, w: u32, h: u32) -> Pixmap {
    paint_with(list, &ImageStore::default(), w, h)
}

fn paint_with(list: &DisplayList, images: &ImageStore, w: u32, h: u32) -> Pixmap {
    let fonts = FontContext::without_system_fonts(FontBudget::default());
    render(list, images, &fonts, w, h, 1.0, Color::WHITE).unwrap()
}

fn px(p: &Pixmap, x: u32, y: u32) -> [u8; 4] {
    let c = p.pixel(x, y).unwrap();
    [c.red(), c.green(), c.blue(), c.alpha()]
}

#[track_caller]
fn near(p: &Pixmap, x: u32, y: u32, want: [u8; 4], tolerance: u8) {
    let got = px(p, x, y);
    assert!(
        got.iter()
            .zip(want)
            .all(|(g, w)| g.abs_diff(w) <= tolerance),
        "pixel {x},{y}: got {got:?}, want {want:?}"
    );
}

fn save(name: &str, p: &Pixmap) {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::write(path, encode_png(p)).unwrap();
}

const WHITE4: [u8; 4] = [255; 4];
const RED4: [u8; 4] = [255, 0, 0, 255];
const BLUE4: [u8; 4] = [0, 0, 255, 255];

#[test]
fn solid_fill_has_exact_edges() {
    let mut l = DisplayList::new();
    l.fill_rect(Rect::new(2.0, 3.0, 4.0, 5.0), RED);
    let p = paint(&l, 10, 10);
    for y in 0..10 {
        for x in 0..10 {
            let inside = (2..6).contains(&x) && (3..8).contains(&y);
            assert_eq!(px(&p, x, y), if inside { RED4 } else { WHITE4 }, "{x},{y}");
        }
    }
}

#[test]
fn translucent_fill_blends() {
    let mut l = DisplayList::new();
    l.fill_rect(Rect::new(0.0, 0.0, 4.0, 4.0), Color::rgba(255, 0, 0, 128));
    near(&paint(&l, 4, 4), 1, 1, [255, 127, 127, 255], 1);
}

#[test]
fn scale_applies_to_everything() {
    let mut l = DisplayList::new();
    l.fill_rect(Rect::new(1.0, 1.0, 2.0, 2.0), RED);
    let fonts = FontContext::without_system_fonts(FontBudget::default());
    let p = render(&l, &ImageStore::default(), &fonts, 8, 8, 2.0, Color::WHITE).unwrap();
    assert_eq!(px(&p, 2, 2), RED4);
    assert_eq!(px(&p, 5, 5), RED4);
    assert_eq!(px(&p, 1, 1), WHITE4);
    assert_eq!(px(&p, 6, 6), WHITE4);
}

#[test]
fn rounded_corner_coverage() {
    let mut l = DisplayList::new();
    l.fill_rounded_rect(
        Rect::new(0.0, 0.0, 40.0, 40.0),
        CornerRadii::circular(20.0, 0.0, 20.0, 0.0),
        Color::BLACK,
    );
    let p = paint(&l, 40, 40);
    assert_eq!(px(&p, 0, 0), WHITE4);
    assert_eq!(px(&p, 39, 0), [0, 0, 0, 255]);
    assert_eq!(px(&p, 20, 20), [0, 0, 0, 255]);
    // Uncovered area: two corners of a circle's bounding box.
    let missing: f32 = p.pixels().iter().map(|c| f32::from(c.red()) / 255.0).sum();
    let want = 2.0 * (400.0 - std::f32::consts::PI * 100.0);
    assert!((missing - want).abs() < 4.0, "{missing} vs {want}");
    // The edge is anti-aliased.
    assert!(p.pixels().iter().any(|c| c.red() > 40 && c.red() < 215));
}

#[test]
fn clips_nest_and_pop() {
    let mut l = DisplayList::new();
    let all = Rect::new(0.0, 0.0, 20.0, 20.0);
    l.push_clip_rect(Rect::new(0.0, 0.0, 10.0, 20.0));
    l.push_clip_rect(Rect::new(5.0, 5.0, 20.0, 20.0));
    l.fill_rect(all, RED);
    l.pop_clip();
    l.fill_rect(Rect::new(0.0, 0.0, 20.0, 2.0), BLUE);
    l.pop_clip();
    l.pop_clip(); // One too many is harmless.
    l.fill_rect(Rect::new(18.0, 18.0, 2.0, 2.0), BLUE);
    let p = paint(&l, 20, 20);
    assert_eq!(px(&p, 5, 5), RED4);
    assert_eq!(px(&p, 9, 19), RED4);
    assert_eq!(px(&p, 10, 10), WHITE4);
    assert_eq!(px(&p, 4, 10), WHITE4);
    assert_eq!(px(&p, 9, 1), BLUE4);
    assert_eq!(px(&p, 10, 1), WHITE4);
    assert_eq!(px(&p, 19, 19), BLUE4);
}

#[test]
fn rounded_clip_limits_fills_paths_and_images() {
    let images = ImageStore::default();
    let id = images.add_rgba(1, 1, vec![0, 0, 255, 255]).unwrap();
    let mut l = DisplayList::new();
    let all = Rect::new(0.0, 0.0, 40.0, 40.0);
    l.push_clip_rect(Rect::new(0.0, 0.0, 30.0, 40.0));
    l.push_clip_rounded_rect(all, CornerRadii::uniform(20.0));
    l.fill_rect(all, RED);
    l.fill_rounded_rect(all, CornerRadii::uniform(1.0), RED);
    l.image(id, Rect::new(0.0, 20.0, 40.0, 20.0), None, Sampling::Smooth);
    let p = paint_with(&l, &images, 40, 40);
    assert_eq!(px(&p, 0, 0), WHITE4);
    assert_eq!(px(&p, 0, 39), WHITE4);
    assert_eq!(px(&p, 15, 10), RED4);
    assert_eq!(px(&p, 15, 30), BLUE4);
    // The rectangular clip still holds for paths and images.
    assert_eq!(px(&p, 30, 10), WHITE4);
    assert_eq!(px(&p, 30, 30), WHITE4);
}

#[test]
fn opacity_applies_to_the_group_as_a_whole() {
    let mut l = DisplayList::new();
    l.push_opacity(0.5);
    l.fill_rect(Rect::new(0.0, 0.0, 10.0, 10.0), RED);
    l.fill_rect(Rect::new(5.0, 0.0, 10.0, 10.0), BLUE);
    l.pop_layer();
    l.fill_rect(Rect::new(18.0, 0.0, 2.0, 2.0), RED);
    let p = paint(&l, 20, 10);
    near(&p, 2, 2, [255, 127, 127, 255], 1);
    // No red shows through the blue box.
    near(&p, 7, 2, [127, 127, 255, 255], 1);
    assert_eq!(px(&p, 16, 2), WHITE4);
    assert_eq!(px(&p, 19, 0), RED4);
}

#[test]
fn opacity_groups_nest_and_fold() {
    let mut l = DisplayList::new();
    l.push_opacity(0.5);
    l.push_opacity(0.5);
    l.fill_rect(Rect::new(0.0, 0.0, 4.0, 4.0), Color::BLACK);
    l.pop_layer();
    l.pop_layer();
    l.push_opacity(0.0);
    l.fill_rect(Rect::new(4.0, 0.0, 4.0, 4.0), RED);
    l.pop_layer();
    l.fill_rect(Rect::new(8.0, 0.0, 4.0, 4.0), RED);
    let p = paint(&l, 12, 4);
    near(&p, 1, 1, [191, 191, 191, 255], 1);
    assert_eq!(px(&p, 5, 1), WHITE4);
    assert_eq!(px(&p, 9, 1), RED4);
}

#[test]
fn many_nested_groups_stay_cheap() {
    let mut l = DisplayList::new();
    for _ in 0..100_000 {
        l.push_opacity(0.999_99);
    }
    l.fill_rect(Rect::new(0.0, 0.0, 4.0, 4.0), RED);
    l.fill_rect(Rect::new(0.0, 0.0, 4.0, 4.0), RED);
    for _ in 0..100_000 {
        l.pop_layer();
    }
    let p = paint(&l, 4, 4);
    assert!(px(&p, 1, 1)[0] == 255);
}

#[test]
fn transforms_compose() {
    let mut l = DisplayList::new();
    l.push_transform(Affine::translate(10.0, 0.0));
    l.push_transform(Affine::scale(2.0, 2.0));
    l.fill_rect(Rect::new(1.0, 1.0, 2.0, 2.0), RED);
    l.pop_transform();
    l.pop_transform();
    l.push_transform(Affine::translate(10.0, 20.0).concat(&Affine::rotate_degrees(45.0)));
    l.fill_rect(Rect::new(-5.0, -5.0, 10.0, 10.0), BLUE);
    l.pop_transform();
    let p = paint(&l, 30, 30);
    assert_eq!(px(&p, 12, 2), RED4);
    assert_eq!(px(&p, 15, 5), RED4);
    assert_eq!(px(&p, 16, 6), WHITE4);
    // The rotated square is a diamond with a half diagonal of about 7.
    assert_eq!(px(&p, 10, 20), BLUE4);
    assert_eq!(px(&p, 10, 14), BLUE4);
    assert_eq!(px(&p, 5, 15), WHITE4);
}

fn sides(w: [f32; 4], c: [Color; 4], style: LineStyle) -> [BorderSide; 4] {
    [0, 1, 2, 3].map(|i| BorderSide::new(w[i], c[i], style))
}

#[test]
fn borders_have_the_right_widths_and_colours() {
    let green = Color::rgb(0, 128, 0);
    let mut l = DisplayList::new();
    l.border(Border {
        rect: Rect::new(0.0, 0.0, 30.0, 30.0),
        radii: CornerRadii::ZERO,
        sides: sides(
            [2.0, 4.0, 6.0, 8.0],
            [RED, BLUE, green, Color::BLACK],
            LineStyle::Solid,
        ),
    });
    let p = paint(&l, 30, 30);
    assert_eq!(px(&p, 15, 1), RED4);
    assert_eq!(px(&p, 15, 2), WHITE4);
    assert_eq!(px(&p, 26, 15), BLUE4);
    assert_eq!(px(&p, 25, 15), WHITE4);
    assert_eq!(px(&p, 15, 24), [0, 128, 0, 255]);
    assert_eq!(px(&p, 15, 23), WHITE4);
    assert_eq!(px(&p, 7, 15), [0, 0, 0, 255]);
    assert_eq!(px(&p, 8, 15), WHITE4);
}

#[test]
fn border_corners_have_no_seam() {
    // Three sides of one colour take the per-side path.
    for radius in [0.0, 6.0] {
        let mut l = DisplayList::new();
        l.border(Border {
            rect: Rect::new(0.0, 0.0, 30.0, 30.0),
            radii: CornerRadii::uniform(radius),
            sides: sides([5.0, 5.0, 0.0, 5.0], [Color::BLACK; 4], LineStyle::Solid),
        });
        let p = paint(&l, 30, 30);
        for i in 2..5 {
            near(&p, i, i, [0, 0, 0, 255], 2);
            near(&p, 29 - i, i, [0, 0, 0, 255], 2);
        }
        assert_eq!(px(&p, 15, 15), WHITE4);
        assert_eq!(px(&p, 15, 29), WHITE4);
    }
}

#[test]
fn thin_borders_stay_visible() {
    let mut l = DisplayList::new();
    l.border(Border {
        rect: Rect::new(0.0, 0.0, 10.0, 10.0),
        radii: CornerRadii::ZERO,
        sides: sides([0.3; 4], [Color::BLACK; 4], LineStyle::Solid),
    });
    let p = paint(&l, 10, 10);
    assert_eq!(px(&p, 5, 0), [0, 0, 0, 255]);
    assert_eq!(px(&p, 5, 1), WHITE4);
}

#[test]
fn double_and_dashed_borders_have_gaps() {
    let mut l = DisplayList::new();
    l.border(Border {
        rect: Rect::new(0.0, 0.0, 60.0, 30.0),
        radii: CornerRadii::ZERO,
        sides: sides([9.0; 4], [Color::BLACK; 4], LineStyle::Double),
    });
    let p = paint(&l, 60, 30);
    assert_eq!(px(&p, 30, 1), [0, 0, 0, 255]);
    assert_eq!(px(&p, 30, 4), WHITE4);
    assert_eq!(px(&p, 30, 7), [0, 0, 0, 255]);

    let mut l = DisplayList::new();
    let mut s = sides([0.0; 4], [Color::BLACK; 4], LineStyle::Dashed);
    s[0].width = 4.0;
    l.border(Border {
        rect: Rect::new(0.0, 0.0, 100.0, 30.0),
        radii: CornerRadii::ZERO,
        sides: s,
    });
    let p = paint(&l, 100, 30);
    let dark = (0..100).filter(|x| px(&p, *x, 1)[0] < 128).count();
    assert!((40..=65).contains(&dark), "{dark}");
    assert!(px(&p, 0, 1)[0] < 10 && px(&p, 99, 1)[0] < 10);
}

#[test]
fn gradient_runs_from_start_to_end() {
    let mut l = DisplayList::new();
    let r = Rect::new(0.0, 0.0, 100.0, 10.0);
    let (start, end) = linear_gradient_line(r, 90.0);
    let stop = |offset, color| GradientStop { offset, color };
    l.linear_gradient(r, start, end, &[stop(0.0, RED), stop(1.0, BLUE)]);
    let p = paint(&l, 100, 10);
    near(&p, 0, 5, RED4, 4);
    near(&p, 50, 5, [127, 0, 127, 255], 4);
    near(&p, 99, 5, BLUE4, 4);
}

#[test]
fn shadow_is_outside_the_box_and_fades() {
    let mut l = DisplayList::new();
    l.box_shadow(BoxShadow {
        rect: Rect::new(20.0, 20.0, 40.0, 40.0),
        radii: CornerRadii::ZERO,
        offset: Point::new(0.0, 0.0),
        blur: 10.0,
        spread: 0.0,
        color: Color::BLACK,
    });
    let p = paint(&l, 80, 80);
    // Not painted under the box, since the box may be translucent.
    assert_eq!(px(&p, 40, 40), WHITE4);
    let at = |x| px(&p, x, 40)[0];
    // Half strength at the edge, then falling to nothing.
    assert!((120..175).contains(&at(19)), "{}", at(19));
    assert!(at(19) < at(15) && at(15) < at(11));
    assert_eq!(at(5), 255);
    // Symmetric.
    assert!(at(15).abs_diff(at(64)) <= 1);
}

#[test]
fn sharp_shadow_with_offset_and_spread() {
    let mut l = DisplayList::new();
    l.box_shadow(BoxShadow {
        rect: Rect::new(10.0, 10.0, 10.0, 10.0),
        radii: CornerRadii::ZERO,
        offset: Point::new(5.0, 5.0),
        blur: 0.0,
        spread: 2.0,
        color: RED,
    });
    let p = paint(&l, 40, 40);
    assert_eq!(px(&p, 26, 26), RED4);
    assert_eq!(px(&p, 27, 27), WHITE4);
    assert_eq!(px(&p, 15, 15), WHITE4);
    assert_eq!(px(&p, 21, 13), RED4);
    assert_eq!(px(&p, 21, 12), WHITE4);
}

fn encode(format: ImageFormat, w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let img = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba(f(x, y)));
    let mut out = Cursor::new(Vec::new());
    let img = image::DynamicImage::ImageRgba8(img);
    match format {
        ImageFormat::Jpeg => {
            image::DynamicImage::ImageRgb8(img.into_rgb8()).write_to(&mut out, format)
        }
        _ => img.write_to(&mut out, format),
    }
    .unwrap();
    out.into_inner()
}

#[test]
fn all_formats_decode() {
    for format in [
        ImageFormat::Png,
        ImageFormat::Jpeg,
        ImageFormat::Gif,
        ImageFormat::WebP,
    ] {
        let images = ImageStore::default();
        let data = encode(format, 16, 8, |x, _| if x < 8 { RED4 } else { BLUE4 });
        let id = images.add(data).unwrap();
        assert_eq!(images.size(id), Some((16, 8)));
        let mut l = DisplayList::new();
        l.image(id, Rect::new(0.0, 0.0, 32.0, 16.0), None, Sampling::Smooth);
        let p = paint_with(&l, &images, 32, 16);
        near(&p, 3, 8, RED4, 12);
        near(&p, 28, 8, BLUE4, 12);
    }
}

#[test]
fn source_rects_pick_parts() {
    let images = ImageStore::default();
    let id = images
        .add(encode(ImageFormat::Png, 4, 1, |x, _| {
            [
                [255, 0, 0, 255],
                [0, 255, 0, 255],
                [0, 0, 255, 255],
                [0, 0, 0, 0],
            ][x as usize]
        }))
        .unwrap();
    let mut l = DisplayList::new();
    let src = Rect::new(2.0, 0.0, 2.0, 1.0);
    l.image(
        id,
        Rect::new(0.0, 0.0, 8.0, 4.0),
        Some(src),
        Sampling::Pixelated,
    );
    let p = paint_with(&l, &images, 8, 4);
    assert_eq!(px(&p, 0, 0), BLUE4);
    assert_eq!(px(&p, 3, 3), BLUE4);
    assert_eq!(px(&p, 4, 0), WHITE4);
}

#[test]
fn small_destinations_decode_small_and_grow_again() {
    let images = ImageStore::default();
    let id = images
        .add(encode(ImageFormat::Png, 512, 512, |x, _| {
            if x < 256 {
                RED4
            } else {
                BLUE4
            }
        }))
        .unwrap();
    assert_eq!(images.memory_usage().decoded_bytes, 0);
    let draw = |size: f32| {
        let mut l = DisplayList::new();
        l.image(id, Rect::new(0.0, 0.0, size, size), None, Sampling::Smooth);
        paint_with(&l, &images, 512, 512)
    };
    let p = draw(60.0);
    assert_eq!(images.memory_usage().decoded_bytes, 64 * 64 * 4);
    near(&p, 10, 10, RED4, 1);
    near(&p, 50, 50, BLUE4, 1);
    assert_eq!(px(&p, 60, 10), WHITE4);
    draw(512.0);
    assert_eq!(images.memory_usage().decoded_bytes, 512 * 512 * 4);
    images.purge_decoded();
    assert_eq!(images.memory_usage().decoded_bytes, 0);
    images.remove(id);
    assert_eq!(images.memory_usage(), ImageMemory::default());
}

#[test]
fn decoded_images_respect_the_budget() {
    let images = ImageStore::new(3 * 32 * 32 * 4);
    let mut l = DisplayList::new();
    for i in 0..10 {
        let id = images
            .add(encode(ImageFormat::Png, 32, 32, |_, _| RED4))
            .unwrap();
        l.image(
            id,
            Rect::new(32.0 * i as f32, 0.0, 32.0, 32.0),
            None,
            Sampling::Smooth,
        );
    }
    let p = paint_with(&l, &images, 320, 32);
    assert!(images.memory_usage().decoded_bytes <= 3 * 32 * 32 * 4);
    assert!((0..320).all(|x| px(&p, x, 16) == RED4));
}

#[test]
fn malformed_images_are_errors_or_blank() {
    let images = ImageStore::default();
    assert!(images.add(&b"not an image"[..]).is_err());
    assert!(images.add(Vec::new()).is_err());
    assert!(images.add_rgba(2, 2, vec![0; 3]).is_err());
    assert!(images.add_rgba(0, 2, vec![]).is_err());
    // Every truncation and many bit flips must be handled.
    for format in [
        ImageFormat::Png,
        ImageFormat::Jpeg,
        ImageFormat::Gif,
        ImageFormat::WebP,
    ] {
        let good = encode(format, 9, 9, |x, y| [x as u8 * 20, y as u8 * 20, 7, 255]);
        for i in 0..good.len() {
            let mut flipped = good.clone();
            flipped[i] ^= 0x55;
            for data in [good[..i].to_vec(), flipped] {
                if let Ok(id) = images.add(data) {
                    let mut l = DisplayList::new();
                    l.image(id, Rect::new(0.0, 0.0, 9.0, 9.0), None, Sampling::Smooth);
                    paint_with(&l, &images, 9, 9);
                    images.remove(id);
                }
            }
        }
    }
}

#[test]
fn hostile_geometry_does_not_panic() {
    let images = ImageStore::default();
    let image = images.add_rgba(1, 1, vec![1, 2, 3, 200]).unwrap();
    let values = [
        f32::NAN,
        f32::INFINITY,
        -1e30,
        1e30,
        -5.0,
        0.0,
        1e-30,
        1e7,
        7.5,
    ];
    let mut l = DisplayList::new();
    for a in values {
        for b in values {
            let r = Rect::new(a, b, b, 1e9);
            let radii = CornerRadii::uniform(b);
            l.fill_rect(r, RED);
            l.fill_rounded_rect(Rect::new(1.0, 1.0, b, 1e7), CornerRadii::uniform(a), RED);
            l.image(image, r, Some(Rect::new(a, 0.0, b, 1.0)), Sampling::Smooth);
            for style in [LineStyle::Solid, LineStyle::Dashed, LineStyle::Dotted] {
                l.border(Border {
                    rect: Rect::new(1.0, 1.0, b, 50.0),
                    radii,
                    sides: sides([a, b, 1.0, 3.0], [RED, BLUE, RED, RED], style),
                });
                l.border(Border {
                    rect: Rect::new(-9.0, 1.0, b, b),
                    radii,
                    sides: sides([a; 4], [RED; 4], style),
                });
            }
            l.box_shadow(BoxShadow {
                rect: Rect::new(0.0, 0.0, 20.0, 20.0),
                radii,
                offset: Point::new(a, 0.0),
                blur: b,
                spread: a,
                color: BLUE,
            });
            let stop = |offset, color| GradientStop { offset, color };
            l.linear_gradient(
                Rect::new(0.0, 0.0, 9.0, 9.0),
                Point::new(a, b),
                Point::new(b, 1.0),
                &[stop(b, RED), stop(a, BLUE)],
            );
            l.push_opacity(a);
            l.push_transform(Affine::new(a, b, 0.5, 1.0, b, 0.0));
            l.push_clip_rounded_rect(Rect::new(0.0, 0.0, b, 9.0), radii);
            l.fill_rect(Rect::new(0.0, 0.0, 9.0, 9.0), RED);
            l.fill_rounded_rect(
                Rect::new(0.0, 0.0, 9.0, 9.0),
                CornerRadii::uniform(2.0),
                RED,
            );
            l.pop_clip();
            l.pop_transform();
            l.pop_layer();
        }
    }
    paint_with(&l, &images, 64, 64);
}

#[test]
fn tall_rounded_boxes_keep_their_edges() {
    // Far beyond the fixed-point range of the path rasteriser.
    let height = 200_000.0;
    let mut l = DisplayList::new();
    let rect = Rect::new(4.0, 10.0, 40.0, height);
    l.border(Border {
        rect,
        radii: CornerRadii::uniform(12.0),
        sides: sides([2.0; 4], [RED; 4], LineStyle::Solid),
    });
    let mut clipped = DisplayList::new();
    clipped.push_clip_rounded_rect(rect, CornerRadii::uniform(12.0));
    clipped.fill_rect(Rect::new(0.0, 0.0, 60.0, 2.0 * height), BLUE);
    let (images, fonts) = (
        ImageStore::default(),
        FontContext::without_system_fonts(FontBudget::default()),
    );
    for y in [0, 5_000, 9_000, 40_000, 100_000, 199_960] {
        let region = DeviceRect {
            x: 0,
            y,
            width: 60,
            height: 60,
        };
        let tile = |l| render_region(l, &images, &fonts, 1.0, Color::WHITE, region).unwrap();
        let (p, c) = (tile(&l), tile(&clipped));
        assert_eq!(px(&p, 4, 30), RED4, "{y}");
        assert_eq!(px(&p, 43, 30), RED4, "{y}");
        assert_eq!(px(&p, 3, 30), WHITE4, "{y}");
        assert_eq!(px(&p, 20, 30), WHITE4, "{y}");
        assert_eq!(px(&c, 4, 30), BLUE4, "{y}");
        assert_eq!(px(&c, 44, 30), WHITE4, "{y}");
    }
}

#[test]
fn bad_sizes_are_errors() {
    let l = DisplayList::new();
    let (i, f) = (
        ImageStore::default(),
        FontContext::without_system_fonts(FontBudget::default()),
    );
    let r = |w, h, s| render(&l, &i, &f, w, h, s, Color::WHITE).err();
    assert_eq!(r(0, 1, 1.0), Some(RenderError::BadSize));
    assert_eq!(r(u32::MAX, u32::MAX, 1.0), Some(RenderError::BadSize));
    assert_eq!(r(1, 1, f32::NAN), Some(RenderError::BadScale));
    assert_eq!(r(1, 1, 0.0), Some(RenderError::BadScale));
}

fn request(family: &str) -> FontRequest {
    FontRequest::new([FontFamily::from_css(family)])
}

/// A list that uses every command.
fn showcase(fonts: &FontContext, images: &ImageStore) -> DisplayList {
    let mut l = DisplayList::new();
    let grey = Color::rgb(90, 90, 90);
    let card = Rect::new(20.0, 20.0, 160.0, 90.0);
    l.box_shadow(BoxShadow {
        rect: card,
        radii: CornerRadii::uniform(16.0),
        offset: Point::new(0.0, 6.0),
        blur: 18.0,
        spread: 0.0,
        color: Color::rgba(0, 0, 0, 110),
    });
    l.fill_rounded_rect(card, CornerRadii::uniform(16.0), Color::rgb(66, 133, 244));
    l.shaped_run(
        &fonts.shape("Card, AV fi", &request("sans-serif").with_weight(700), 22.0)[0],
        Point::new(36.0, 72.0),
        Color::WHITE,
        None,
    );
    let mut x = 200.0;
    for (style, radius) in [
        (LineStyle::Solid, 14.0),
        (LineStyle::Double, 14.0),
        (LineStyle::Dashed, 14.0),
        (LineStyle::Dotted, 0.0),
    ] {
        l.border(Border {
            rect: Rect::new(x, 20.0, 80.0, 60.0),
            radii: CornerRadii::uniform(radius),
            sides: sides([6.0; 4], [grey; 4], style),
        });
        x += 95.0;
    }
    l.border(Border {
        rect: Rect::new(200.0, 95.0, 120.0, 60.0),
        radii: CornerRadii::circular(30.0, 8.0, 30.0, 0.0),
        sides: sides(
            [4.0, 10.0, 4.0, 10.0],
            [RED, BLUE, Color::rgb(0, 150, 0), Color::rgb(250, 170, 0)],
            LineStyle::Solid,
        ),
    });
    let g = Rect::new(340.0, 95.0, 120.0, 60.0);
    let (start, end) = linear_gradient_line(g, 45.0);
    let stop = |offset, color| GradientStop { offset, color };
    l.push_clip_rounded_rect(g, CornerRadii::uniform(30.0));
    l.linear_gradient(
        g,
        start,
        end,
        &[
            stop(0.0, Color::rgb(255, 0, 128)),
            stop(0.5, Color::rgb(255, 200, 0)),
            stop(1.0, Color::rgb(0, 200, 180)),
        ],
    );
    l.pop_clip();
    let image = images
        .add(encode(ImageFormat::Png, 64, 64, |x, y| {
            [x as u8 * 4, y as u8 * 4, 128, 255]
        }))
        .unwrap();
    l.push_clip_rounded_rect(
        Rect::new(480.0, 95.0, 60.0, 60.0),
        CornerRadii::uniform(30.0),
    );
    l.image(
        image,
        Rect::new(480.0, 95.0, 60.0, 60.0),
        None,
        Sampling::Smooth,
    );
    l.pop_clip();
    l.push_opacity(0.5);
    l.fill_rect(Rect::new(20.0, 130.0, 60.0, 40.0), RED);
    l.fill_rect(Rect::new(50.0, 145.0, 60.0, 40.0), BLUE);
    l.pop_layer();
    l.push_transform(Affine::translate(150.0, 175.0).concat(&Affine::rotate_degrees(-20.0)));
    l.fill_rounded_rect(
        Rect::new(-25.0, -15.0, 50.0, 30.0),
        CornerRadii::uniform(6.0),
        Color::rgb(0, 150, 0),
    );
    for run in fonts.shape("tilt", &request("serif"), 20.0) {
        l.shaped_run(&run, Point::new(-14.0, 6.0), Color::WHITE, None);
    }
    l.pop_transform();
    l
}

#[test]
fn tiles_match_the_full_render() {
    let fonts = FontContext::new();
    let images = ImageStore::default();
    let list = showcase(&fonts, &images);
    let (w, h) = (600u32, 210u32);
    let full = render(&list, &images, &fonts, w * 2, h * 2, 2.0, Color::WHITE).unwrap();
    save("showcase.png", &full);
    let tile = 128;
    let (mut worst, mut visible) = (0, 0);
    for ty in (0..h * 2).step_by(tile) {
        for tx in (0..w * 2).step_by(tile) {
            let region = DeviceRect {
                x: tx as i32,
                y: ty as i32,
                width: (tile as u32).min(w * 2 - tx),
                height: (tile as u32).min(h * 2 - ty),
            };
            let part = render_region(&list, &images, &fonts, 2.0, Color::WHITE, region).unwrap();
            for y in 0..region.height {
                for x in 0..region.width {
                    let (a, b) = (px(&part, x, y), px(&full, tx + x, ty + y));
                    let diff = a.iter().zip(b).map(|(a, b)| a.abs_diff(b)).max();
                    worst = worst.max(diff.unwrap_or(0));
                    visible += usize::from(diff > Some(8));
                }
            }
        }
    }
    // tiny-skia samples path edges on a 4x4 grid, and a sample can fall on the
    // other side when a curve is cut at a tile edge. Nothing else may differ.
    assert!(
        worst <= 64 && visible < 400,
        "{visible} pixels, up to {worst}"
    );
}

#[test]
fn encoded_png_round_trips() {
    let mut l = DisplayList::new();
    l.fill_rect(
        Rect::new(0.0, 0.0, 1.0, 1.0),
        Color::rgba(200, 100, 50, 128),
    );
    let fonts = FontContext::without_system_fonts(FontBudget::default());
    let images = ImageStore::default();
    for (background, corner) in [
        (Color::TRANSPARENT, [0, 0, 0, 0]),
        (Color::WHITE, [255, 255, 255, 255]),
    ] {
        let p = render(&l, &images, &fonts, 2, 2, 1.0, background).unwrap();
        let back = image::load_from_memory(&encode_png(&p))
            .unwrap()
            .into_rgba8();
        assert_eq!(back.get_pixel(1, 1).0, corner);
        if background.a == 0 {
            let got = back.get_pixel(0, 0).0;
            assert!(got
                .iter()
                .zip([200, 100, 50, 128])
                .all(|(a, b)| a.abs_diff(b) <= 2));
        }
    }
}
