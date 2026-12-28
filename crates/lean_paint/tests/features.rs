//! Backgrounds, SVG images, inset shadows, mixed borders, tiles and timing.
//! The samples for manual review go to `<target dir>/tmp/*.png`.

use image::{ExtendedColorType, ImageEncoder};
use lean_paint::*;
use std::time::Instant;

const ORIGIN: Point = Point { x: 0.0, y: 0.0 };
const RED: Color = Color::rgb(255, 0, 0);
const GREEN: Color = Color::rgb(0, 160, 0);
const BLUE: Color = Color::rgb(0, 0, 255);
const WHITE4: [u8; 4] = [255; 4];
const RED4: [u8; 4] = [255, 0, 0, 255];
const BLUE4: [u8; 4] = [0, 0, 255, 255];

fn center(r: &Rect) -> Point {
    Point::new(r.x + r.width / 2.0, r.y + r.height / 2.0)
}

fn no_fonts() -> FontContext {
    FontContext::without_system_fonts(FontBudget::default())
}

fn paint_with(list: &DisplayList, images: &ImageStore, w: u32, h: u32) -> Pixmap {
    render(list, images, &no_fonts(), w, h, 1.0, Color::WHITE).unwrap()
}

fn paint(list: &DisplayList, w: u32, h: u32) -> Pixmap {
    paint_with(list, &ImageStore::default(), w, h)
}

fn px(p: &Pixmap, x: u32, y: u32) -> [u8; 4] {
    let c = p.pixel(x, y).unwrap();
    [c.red(), c.green(), c.blue(), c.alpha()]
}

#[track_caller]
fn near(p: &Pixmap, x: u32, y: u32, want: [u8; 4], tolerance: u8) {
    let got = px(p, x, y);
    let ok = got
        .iter()
        .zip(want)
        .all(|(g, w)| g.abs_diff(w) <= tolerance);
    assert!(ok, "pixel {x},{y}: got {got:?}, want {want:?}");
}

fn save(name: &str, p: &Pixmap) {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::write(path, encode_png(p)).unwrap();
}

fn stop(offset: f32, color: Color) -> GradientStop {
    GradientStop { offset, color }
}

fn svg(images: &ImageStore, text: &str) -> ImageId {
    images.add(text.as_bytes()).unwrap()
}

/// Left half red, right half blue.
fn two_tone(images: &ImageStore, w: u32, h: u32) -> ImageId {
    let rgba = (0..w * h)
        .flat_map(|i| if i % w < w / 2 { RED4 } else { BLUE4 })
        .collect();
    images.add_rgba(w, h, rgba).unwrap()
}

// --- Tiled images ---

#[test]
fn tiles_repeat_where_asked() {
    use BackgroundRepeat::*;
    let images = ImageStore::default();
    let id = two_tone(&images, 4, 4);
    let area = Rect::new(2.0, 2.0, 18.0, 18.0);
    let draw = |x, y| {
        let tiling = background_tiling(area, (4.0, 4.0), Point::new(6.0, 6.0), x, y);
        let mut l = DisplayList::new();
        l.tiled_image(id, area, tiling, Sampling::Smooth);
        paint_with(&l, &images, 22, 22)
    };
    for (rx, ry) in [
        (Repeat, Repeat),
        (Repeat, NoRepeat),
        (NoRepeat, Repeat),
        (NoRepeat, NoRepeat),
    ] {
        let p = draw(rx, ry);
        for y in 0..22u32 {
            for x in 0..22u32 {
                let inside = (2..20).contains(&x) && (2..20).contains(&y);
                let shown = inside
                    && (rx == Repeat || (8..12).contains(&x))
                    && (ry == Repeat || (8..12).contains(&y));
                let want = match (shown, x % 4 < 2) {
                    (false, _) => WHITE4,
                    (_, true) => RED4,
                    (_, false) => BLUE4,
                };
                assert_eq!(px(&p, x, y), want, "{rx:?} {ry:?} {x},{y}");
            }
        }
    }
}

#[test]
fn space_and_round_fit_whole_tiles() {
    use BackgroundRepeat::*;
    let images = ImageStore::default();
    let id = two_tone(&images, 4, 4);
    let area = Rect::new(0.0, 0.0, 14.0, 4.0);
    let draw = |repeat| {
        let tiling = background_tiling(area, (4.0, 4.0), ORIGIN, repeat, NoRepeat);
        let mut l = DisplayList::new();
        l.tiled_image(id, area, tiling, Sampling::Pixelated);
        paint_with(&l, &images, 14, 4)
    };
    // Three tiles with gaps of one pixel.
    let p = draw(Space);
    let row: Vec<_> = (0..14).map(|x| px(&p, x, 1)).collect();
    let (r, b, w) = (RED4, BLUE4, WHITE4);
    assert_eq!(row, [r, r, b, b, w, r, r, b, b, w, r, r, b, b]);
    // Four tiles of 3.5 pixels.
    let p = draw(Round);
    assert_eq!((px(&p, 0, 1), px(&p, 13, 1)), (r, b));
    assert!((0..14).all(|x| px(&p, x, 1) != w));
}

#[test]
fn transformed_and_huge_tilings_work() {
    let images = ImageStore::default();
    let id = two_tone(&images, 8, 8);
    let area = Rect::new(0.0, 0.0, 40.0, 40.0);
    let tiling = |w: f32| Tiling {
        tile: Rect::new(0.0, 0.0, w, w),
        repeat_x: true,
        repeat_y: true,
        spacing: ORIGIN,
    };
    let mut l = DisplayList::new();
    l.push_transform(Affine::translate(40.0, 0.0).concat(&Affine::rotate_degrees(90.0)));
    l.tiled_image(id, area, tiling(8.0), Sampling::Smooth);
    let p = paint_with(&l, &images, 40, 40);
    // Turned a quarter: the stripes now go down.
    near(&p, 20, 2, RED4, 3);
    near(&p, 20, 6, BLUE4, 3);
    near(&p, 20, 34, RED4, 3);
    // Tiny, empty and infinite tiles and gaps.
    let mut l = DisplayList::new();
    for w in [1e-20, 0.0, -1.0, f32::NAN, f32::INFINITY, 1e30] {
        for gap in [0.0, -5.0, f32::NAN, f32::INFINITY] {
            let mut t = tiling(w);
            t.spacing = Point::new(gap, gap);
            l.tiled_image(id, area, t, Sampling::Smooth);
            let kind = GradientKind::Linear {
                start: ORIGIN,
                end: Point::new(0.0, w),
            };
            l.tiled_gradient(area, t, kind, true, &[stop(0.0, RED), stop(1.0, BLUE)]);
        }
    }
    paint_with(&l, &images, 40, 40);
}

// --- Gradients ---

#[test]
fn radial_gradients_follow_the_ellipse() {
    let rect = Rect::new(0.0, 0.0, 80.0, 40.0);
    let c = center(&rect);
    let radii = radial_gradient_radii(rect, c, false, RadialExtent::ClosestSide);
    assert_eq!(radii, (40.0, 20.0));
    let mut l = DisplayList::new();
    let kind = GradientKind::Radial { center: c, radii };
    l.gradient(rect, kind, false, &[stop(0.0, RED), stop(1.0, BLUE)]);
    let p = paint(&l, 80, 40);
    near(&p, 40, 20, RED4, 8);
    // Half way on both axes.
    near(&p, 60, 20, [127, 0, 128, 255], 6);
    near(&p, 40, 30, [127, 0, 128, 255], 6);
    assert_eq!(px(&p, 0, 0), BLUE4);
}

#[test]
fn gradients_repeat() {
    let rect = Rect::new(0.0, 0.0, 40.0, 40.0);
    // Hard stripes of five pixels.
    let stops = [
        stop(0.0, RED),
        stop(0.5, RED),
        stop(0.5, BLUE),
        stop(1.0, BLUE),
    ];
    let mut l = DisplayList::new();
    let kind = GradientKind::Linear {
        start: Point::new(10.0, 0.0),
        end: Point::new(20.0, 0.0),
    };
    l.gradient(rect, kind, true, &stops);
    let p = paint(&l, 40, 40);
    for x in 0..40 {
        let want = if x % 10 < 5 { RED4 } else { BLUE4 };
        assert_eq!(px(&p, x, 7), want, "{x}");
    }
    let mut l = DisplayList::new();
    let kind = GradientKind::Radial {
        center: Point::new(0.0, 0.0),
        radii: (10.0, 10.0),
    };
    l.gradient(rect, kind, true, &stops);
    let p = paint(&l, 40, 40);
    assert_eq!(px(&p, 2, 0), RED4);
    assert_eq!(px(&p, 7, 0), BLUE4);
    assert_eq!(px(&p, 12, 0), RED4);
    assert_eq!(px(&p, 0, 37), BLUE4);
}

#[test]
fn conic_gradients_turn_clockwise_from_the_top() {
    let quarter = [
        stop(0.0, RED),
        stop(0.25, RED),
        stop(0.25, BLUE),
        stop(0.5, BLUE),
        stop(0.5, GREEN),
        stop(1.0, GREEN),
    ];
    let mut l = DisplayList::new();
    let kind = GradientKind::Conic {
        center: Point::new(20.0, 20.0),
        from_degrees: 0.0,
    };
    l.gradient(Rect::new(0.0, 0.0, 40.0, 40.0), kind, false, &quarter);
    let p = paint(&l, 40, 40);
    assert_eq!(px(&p, 30, 10), RED4);
    assert_eq!(px(&p, 30, 30), BLUE4);
    assert_eq!(px(&p, 10, 30), [0, 160, 0, 255]);
    assert_eq!(px(&p, 10, 10), [0, 160, 0, 255]);
}

#[test]
fn tiled_gradients_restart_in_each_tile() {
    let mut l = DisplayList::new();
    let area = Rect::new(0.0, 0.0, 30.0, 10.0);
    let tiling = background_tiling(
        area,
        (10.0, 10.0),
        ORIGIN,
        BackgroundRepeat::Repeat,
        BackgroundRepeat::NoRepeat,
    );
    let kind = GradientKind::Linear {
        start: ORIGIN,
        end: Point::new(10.0, 0.0),
    };
    l.tiled_gradient(
        area,
        tiling,
        kind,
        false,
        &[stop(0.0, RED), stop(1.0, BLUE)],
    );
    let p = paint(&l, 30, 10);
    for x in 0..10 {
        assert_eq!(px(&p, x, 5), px(&p, x + 10, 5));
        assert_eq!(px(&p, x, 5), px(&p, x + 20, 5));
    }
    near(&p, 0, 5, RED4, 14);
    near(&p, 9, 5, BLUE4, 14);
}

// --- Shadows and borders ---

#[test]
fn inset_shadows_stay_inside() {
    let shadow = |blur, spread, offset| BoxShadow {
        rect: Rect::new(10.0, 10.0, 60.0, 60.0),
        radii: CornerRadii::ZERO,
        offset,
        blur,
        spread,
        color: Color::BLACK,
    };
    let black = [0, 0, 0, 255];
    // Sharp: a frame, wider at the top and left.
    let mut l = DisplayList::new();
    l.inset_box_shadow(shadow(0.0, 4.0, Point::new(3.0, 2.0)));
    let p = paint(&l, 80, 80);
    for (x, y, want) in [
        (9, 40, WHITE4),
        (10, 40, black),
        (16, 40, black),
        (17, 40, WHITE4),
        (40, 15, black),
        (40, 16, WHITE4),
        (68, 40, WHITE4),
        (69, 40, black),
        (70, 40, WHITE4),
    ] {
        assert_eq!(px(&p, x, y), want, "{x},{y}");
    }
    // Blurred: half dark at the edge, gone in the middle.
    let mut l = DisplayList::new();
    l.inset_box_shadow(shadow(16.0, 0.0, ORIGIN));
    let p = paint(&l, 80, 80);
    assert_eq!(px(&p, 9, 40), WHITE4);
    near(&p, 10, 40, [130, 130, 130, 255], 14);
    assert!(px(&p, 14, 40)[0] > px(&p, 10, 40)[0]);
    assert_eq!(px(&p, 40, 40), WHITE4);
    // More spread than box: all of it.
    let mut l = DisplayList::new();
    l.inset_box_shadow(shadow(5.0, 40.0, ORIGIN));
    let p = paint(&l, 80, 80);
    assert_eq!(px(&p, 40, 40), black);
    assert_eq!(px(&p, 9, 9), WHITE4);
}

#[test]
fn stretched_shadow_masks_match_whole_ones() {
    // Under a rotation by nothing worth mentioning the whole mask is drawn.
    let shadow = BoxShadow {
        rect: Rect::new(30.0, 30.0, 140.0, 90.0),
        radii: CornerRadii::circular(20.0, 5.0, 0.0, 12.0),
        offset: ORIGIN,
        blur: 14.0,
        spread: 3.0,
        color: Color::BLACK,
    };
    let draw = |t: Affine, inset: bool| {
        let mut l = DisplayList::new();
        l.push_transform(t);
        if inset {
            l.inset_box_shadow(shadow);
        } else {
            l.box_shadow(shadow);
        }
        paint(&l, 200, 150)
    };
    for inset in [false, true] {
        let a = draw(Affine::IDENTITY, inset);
        let b = draw(Affine::rotate_degrees(1e-5), inset);
        let worst = a
            .data()
            .iter()
            .zip(b.data())
            .map(|(a, b)| a.abs_diff(*b))
            .max();
        assert!(worst <= Some(3), "{inset} {worst:?}");
    }
}

#[test]
fn mixed_border_styles_follow_the_corners() {
    let side = |width, color, style| BorderSide {
        width,
        color,
        style,
    };
    let border = Border {
        rect: Rect::new(10.0, 10.0, 120.0, 80.0),
        radii: CornerRadii::uniform(24.0),
        sides: [
            side(8.0, RED, LineStyle::Solid),
            side(8.0, BLUE, LineStyle::Dashed),
            side(8.0, GREEN, LineStyle::Double),
            side(8.0, Color::BLACK, LineStyle::Dotted),
        ],
    };
    let mut l = DisplayList::new();
    l.border(border);
    let p = paint(&l, 140, 100);
    save("borders.png", &p);
    // Outside the round corners and in the middle there is nothing.
    for (x, y) in [(11, 11), (128, 11), (11, 88), (128, 88), (70, 50)] {
        assert_eq!(px(&p, x, y), WHITE4, "{x},{y}");
    }
    // Solid top, also in its half of the corner.
    assert_eq!(px(&p, 70, 14), RED4);
    assert_eq!(px(&p, 24, 17), RED4);
    // The dashed side is blue with gaps, and nothing else.
    let right: Vec<_> = (36..64).map(|y| px(&p, 126, y)).collect();
    assert!(
        right.contains(&BLUE4) && right.contains(&WHITE4),
        "{right:?}"
    );
    // Double: line, gap, line.
    assert_eq!(px(&p, 70, 89), [0, 160, 0, 255]);
    assert_eq!(px(&p, 70, 85), WHITE4);
    assert_eq!(px(&p, 70, 83), [0, 160, 0, 255]);
    // Dots on the left.
    let left: Vec<_> = (36..64).map(|y| px(&p, 13, y)[0]).collect();
    assert!(left.contains(&0) && left.contains(&255), "{left:?}");
}

// --- SVG ---

#[test]
fn svg_is_crisp_at_every_size() {
    let images = ImageStore::default();
    let id = svg(
        &images,
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
        <defs><rect id="r" width="5" height="10"/></defs>
        <use href="#r" fill="#f00"/><use href="#r" x="5" fill="#00f"/></svg>"##,
    );
    let size = images.intrinsic_size(id).unwrap();
    assert_eq!((size.width, size.ratio), (None, Some(1.0)));
    for side in [10u32, 64, 1400] {
        let mut l = DisplayList::new();
        l.image(
            id,
            Rect::new(0.0, 0.0, side as f32, side as f32),
            None,
            Sampling::Smooth,
        );
        let p = paint_with(&l, &images, side, side);
        for y in [0, side / 2, side - 1] {
            assert_eq!(px(&p, side / 2 - 1, y), RED4, "{side}");
            assert_eq!(px(&p, side / 2, y), BLUE4, "{side}");
        }
    }
    // Part of it, enlarged.
    let mut l = DisplayList::new();
    let (w, _) = images.size(id).unwrap();
    let half = Rect::new(w as f32 / 2.0, 0.0, w as f32 / 2.0, w as f32);
    l.image(
        id,
        Rect::new(0.0, 0.0, 20.0, 40.0),
        Some(half),
        Sampling::Smooth,
    );
    let p = paint_with(&l, &images, 30, 40);
    assert_eq!((px(&p, 0, 20), px(&p, 19, 20)), (BLUE4, BLUE4));
    assert_eq!(px(&p, 20, 20), WHITE4);
}

#[test]
fn svg_keeps_its_aspect_ratio_as_told() {
    let images = ImageStore::default();
    let draw = |attribute: &str| {
        let id = svg(
            &images,
            &format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10" {attribute}>
                <rect width="10" height="10" fill="#f00"/></svg>"##
            ),
        );
        let mut l = DisplayList::new();
        l.image(id, Rect::new(0.0, 0.0, 40.0, 20.0), None, Sampling::Smooth);
        let p = paint_with(&l, &images, 40, 20);
        [2, 20, 37].map(|x| px(&p, x, 10) == RED4)
    };
    assert_eq!(draw(""), [false, true, false]);
    let of = |v: &str| draw(&format!("preserveAspectRatio=\"{v}\""));
    assert_eq!(of("xMinYMid"), [true, false, false]);
    assert_eq!(of("none"), [true, true, true]);
    assert_eq!(of("xMidYMid slice"), [true, true, true]);
}

#[test]
fn svg_stays_within_the_budget() {
    let budget = 6 << 20;
    let images = ImageStore::new(budget);
    let id = svg(
        &images,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">
        <linearGradient id="g"><stop stop-color="#f00"/><stop offset="1" stop-color="#00f"/>
        </linearGradient><circle cx="50" cy="50" r="50" fill="url(#g)"/></svg>"##,
    );
    let mut l = DisplayList::new();
    // 400 MB at full size. Only the visible part is made.
    l.image(
        id,
        Rect::new(-4000.0, -4000.0, 10_000.0, 10_000.0),
        None,
        Sampling::Smooth,
    );
    let p = paint_with(&l, &images, 300, 300);
    assert!(px(&p, 150, 150)[0] > 100 && px(&p, 150, 150)[1] == 0);
    assert!(images.memory_usage().decoded_bytes <= budget);
    let mut l = DisplayList::new();
    l.push_transform(Affine::rotate_degrees(30.0));
    l.image(
        id,
        Rect::new(0.0, -5000.0, 10_000.0, 10_000.0),
        None,
        Sampling::Smooth,
    );
    paint_with(&l, &images, 300, 300);
    assert!(images.memory_usage().decoded_bytes <= budget);
    images.purge_decoded();
    assert_eq!(images.memory_usage().decoded_bytes, 0);
}

#[test]
fn hostile_svg_is_an_error_or_blank() {
    let images = ImageStore::default();
    let file = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("secret.png");
    let mut red = Vec::new();
    image::codecs::png::PngEncoder::new(&mut red)
        .write_image(&RED4, 1, 1, ExtendedColorType::Rgba8)
        .unwrap();
    std::fs::write(&file, red).unwrap();
    let head = r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="20" height="20">"#;
    let mut bombs = String::from(r#"<g id="a0"><rect width="1" height="1"/></g>"#);
    for i in 1..40 {
        let use_ = format!("<use href=\"#a{}\"/>", i - 1);
        bombs += &format!("<g id=\"a{i}\">{}</g>", use_.repeat(10));
    }
    let deep = 100_000;
    let bodies = [
        format!(
            "<image width=\"20\" height=\"20\" xlink:href=\"{}\"/>",
            file.display()
        ),
        format!("{}{}", "<g>".repeat(deep), "</g>".repeat(deep)),
        r##"<g id="a"><use href="#a"/></g>"##.into(),
        r##"<pattern id="p" width="1" height="1"><rect width="9" height="9" fill="url(#p)"/></pattern><rect width="9" height="9" fill="url(#p)"/>"##.into(),
        bombs,
        r#"<path d="M0 0 L nan 1e99 C 1 2 3"/><rect width="1e38" height="1e38" stroke-width="1e38"/>"#.into(),
        r#"<filter id="f" x="-1e9" y="-1e9" width="1e18" height="1e18"><feGaussianBlur stdDeviation="1e9"/></filter><rect width="9" height="9" filter="url(#f)"/>"#.into(),
    ];
    for body in bodies {
        let start = Instant::now();
        let id = images.add(format!("{head}{body}</svg>").into_bytes());
        let Ok(id) = id else {
            println!("rejected: {id:?}");
            continue;
        };
        let mut l = DisplayList::new();
        l.image(id, Rect::new(0.0, 0.0, 20.0, 20.0), None, Sampling::Smooth);
        let p = paint_with(&l, &images, 20, 20);
        assert_ne!(px(&p, 10, 10), RED4, "read a local file");
        let name: String = body.chars().take(40).collect();
        println!("{name}: {:?}", start.elapsed());
        assert!(start.elapsed().as_secs() < 20, "{name}");
    }
    // Drawings in drawings.
    let mut nested = String::from("<rect width='20' height='20' fill='red'/>");
    for level in 0..200 {
        if nested.len() > 4 << 20 {
            break;
        }
        let inner = format!("{head}{nested}</svg>").replace('&', "&amp;");
        let inner = inner.replace('<', "&lt;").replace('"', "&quot;");
        nested =
            format!("<image width=\"20\" height=\"20\" href=\"data:image/svg+xml;utf8,{inner}\"/>");
        let id = svg(&images, &format!("{head}{nested}</svg>"));
        let mut l = DisplayList::new();
        l.image(id, Rect::new(0.0, 0.0, 20.0, 20.0), None, Sampling::Smooth);
        let shown = px(&paint_with(&l, &images, 20, 20), 10, 10) == RED4;
        assert_eq!(shown, level < 2, "{level}");
    }
    // Depths around every limit of the parsers, on a stack of 2 MB.
    for deep in [100, 127, 129, 190, 300, 1000, 1023, 1025, 3000, 10_000] {
        let chain = |open: &dyn Fn(usize) -> String, close: &str| {
            let parts: String = (0..deep).map(open).collect();
            format!(
                "{parts}<rect width=\"9\" height=\"9\"/>{}",
                close.repeat(deep)
            )
        };
        let refer = |tag: &str, by: &str| -> String {
            (0..deep)
                .map(|i| {
                    format!(
                        "<{tag} id=\"n{i}\"><g {by}=\"url(#n{})\"><rect width=\"9\" height=\"9\"/></g></{tag}>",
                        i + 1
                    )
                })
                .collect::<String>()
                + &format!("<rect width=\"9\" height=\"9\" {by}=\"url(#n0)\"/>")
        };
        let line =
            |i: usize| format!("<path d=\"M1 1L9 9\" stroke=\"red\" marker-end=\"url(#n{i})\"/>");
        let markers = (0..deep)
            .map(|i| format!("<marker id=\"n{i}\">{}</marker>", line(i + 1)))
            .collect::<String>()
            + &line(0);
        let effects = (0..deep)
            .map(|i| {
                format!(
                    "<filter id=\"f{i}\"><feImage href=\"#n{i}\"/></filter><rect id=\"n{i}\" width=\"9\" height=\"9\" filter=\"url(#f{})\"/>",
                    i + 1
                )
            })
            .collect::<String>();
        let uses: String = (0..deep)
            .map(|i| format!("<g id=\"u{i}\"><use href=\"#u{}\"/></g>", i + 1))
            .collect();
        for body in [
            chain(&|_| "<g opacity=\".9\">".into(), "</g>"),
            chain(&|_| "<svg>".into(), "</svg>"),
            refer("mask", "mask"),
            refer("clipPath", "clip-path"),
            refer("pattern", "fill"),
            markers,
            effects,
            uses,
        ] {
            let start = Instant::now();
            if let Ok(id) = images.add(format!("{head}{body}</svg>").into_bytes()) {
                let mut l = DisplayList::new();
                l.image(id, Rect::new(0.0, 0.0, 20.0, 20.0), None, Sampling::Smooth);
                paint_with(&l, &images, 20, 20);
            }
            let name: String = body.chars().take(20).collect();
            println!("{deep} {name}: {:?}", start.elapsed());
        }
    }
    // Truncations and flips of a document that uses many features.
    let good = format!(
        r##"{head}<defs><radialGradient id="g"><stop stop-color="red"/></radialGradient>
        <clipPath id="c"><circle r="9"/></clipPath></defs><style>.k{{fill:#0f0}}</style>
        <path class="k" clip-path="url(#c)" transform="rotate(9)" d="M1 1h9v9a3 3 0 0 1-3 3z"/>
        <ellipse rx="4" ry="9" stroke="url(#g)" stroke-dasharray="2 1"/></svg>"##
    )
    .into_bytes();
    for i in (0..good.len()).step_by(3) {
        let mut flipped = good.clone();
        flipped[i] ^= 0x15;
        for data in [good[..i].to_vec(), flipped] {
            if let Ok(id) = images.add(data) {
                let mut l = DisplayList::new();
                l.image(id, Rect::new(0.0, 0.0, 20.0, 20.0), None, Sampling::Smooth);
                paint_with(&l, &images, 20, 20);
                images.remove(id);
            }
        }
    }
}

// --- Decoding at a reduced size ---

#[test]
fn reduced_decoding_keeps_the_picture() {
    let (w, h) = (640u32, 400u32);
    // Smooth, so that the exact filter does not matter.
    let rgb: Vec<u8> = (0..w * h)
        .flat_map(|i| [(i % w * 255 / w) as u8, (i / w * 255 / h) as u8, 90])
        .collect();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
        .write_image(&rgb, w, h, ExtendedColorType::Rgb8)
        .unwrap();
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&rgb, w, h, ExtendedColorType::Rgb8)
        .unwrap();
    for (name, data) in [("jpeg", jpeg), ("png", png)] {
        for shrink in [2, 4, 8, 16] {
            let images = ImageStore::default();
            let id = images.add(data.clone()).unwrap();
            let (dw, dh) = (w / shrink, h / shrink);
            let mut l = DisplayList::new();
            l.image(
                id,
                Rect::new(0.0, 0.0, dw as f32, dh as f32),
                None,
                Sampling::Smooth,
            );
            let p = paint_with(&l, &images, dw, dh);
            let held = images.memory_usage().decoded_bytes;
            assert!(
                held <= (dw * dh * 4 * 4) as usize,
                "{name} {shrink}: {held}"
            );
            for (x, y) in [(1, 1), (dw / 2, dh / 2), (dw - 2, dh - 2), (dw - 2, 1)] {
                let v = |a: u32, n: u32| ((2 * a + 1) * 255 / (2 * n)) as u8;
                near(&p, x, y, [v(x, dw), v(y, dh), 90, 255], 6);
            }
        }
    }
}

// --- Everything together ---

/// One of everything that is new.
fn showcase(fonts: &FontContext, images: &ImageStore) -> DisplayList {
    let mut l = DisplayList::new();
    let label = |l: &mut DisplayList, text: &str, x: f32, y: f32| {
        let request = FontRequest::new([FontFamily::Generic(GenericFamily::SansSerif)]);
        for run in fonts.shape(text, &request, 10.0) {
            l.shaped_run(&run, Point::new(x, y), Color::rgb(80, 80, 80), None);
        }
    };
    let drawing = svg(
        images,
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
        <defs><radialGradient id="g" cx=".35" cy=".3"><stop stop-color="#fff"/>
        <stop offset="1" stop-color="#e91e63"/></radialGradient>
        <path id="p" d="M50 8 L58 30 L42 30 Z" fill="#3f51b5"/></defs>
        <circle cx="50" cy="50" r="24" fill="url(#g)" stroke="#333" stroke-width="2"/>
        <use href="#p"/><use href="#p" transform="rotate(90 50 50)"/>
        <use href="#p" transform="rotate(180 50 50)"/><use href="#p" transform="rotate(270 50 50)"/>
        </svg>"##,
    );
    let photo = {
        let rgb: Vec<u8> = (0..200 * 200u32)
            .flat_map(|i| [(i % 200) as u8, (i / 200) as u8, 140])
            .collect();
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
            .write_image(&rgb, 200, 200, ExtendedColorType::Rgb8)
            .unwrap();
        images.add(jpeg).unwrap()
    };
    let cell = |i: usize| {
        let (x, y) = ((i % 6) as f32 * 100.0 + 10.3, (i / 6) as f32 * 105.0 + 18.2);
        Rect::new(x, y, 80.0, 80.0)
    };
    let names = [
        "svg",
        "svg 20 deg",
        "svg tiles",
        "repeat",
        "repeat-x",
        "space",
        "radial",
        "repeat radial",
        "repeat linear",
        "conic",
        "tiled gradient",
        "inset",
        "inset round",
        "outer round",
        "mixed border",
        "dashed+dotted",
        "jpeg reduced",
        "group",
    ];
    for (i, name) in names.iter().enumerate() {
        let r = cell(i);
        label(&mut l, name, r.x, r.y - 4.0);
    }
    let rainbow = [
        stop(0.0, Color::rgb(255, 0, 128)),
        stop(0.5, Color::rgb(255, 200, 0)),
        stop(1.0, Color::rgb(0, 120, 220)),
    ];
    l.image(drawing, cell(0), None, Sampling::Smooth);
    let r = cell(1);
    let c = center(&r);
    l.push_transform(
        Affine::translate(c.x, c.y)
            .concat(&Affine::rotate_degrees(20.0))
            .concat(&Affine::translate(-c.x, -c.y)),
    );
    l.image(drawing, r, None, Sampling::Smooth);
    l.pop_transform();
    use BackgroundRepeat::*;
    for (i, id, x, y, size) in [
        (2, drawing, Repeat, Repeat, 26.7),
        (3, photo, Repeat, Repeat, 24.0),
        (4, photo, Repeat, NoRepeat, 24.0),
        (5, photo, Space, Space, 24.0),
    ] {
        let tiling = background_tiling(cell(i), (size, size), Point::new(8.0, 8.0), x, y);
        l.tiled_image(id, cell(i), tiling, Sampling::Smooth);
    }
    let radial = |r: Rect, extent| {
        let center = Point::new(r.x + 30.0, r.y + 30.0);
        GradientKind::Radial {
            center,
            radii: radial_gradient_radii(r, center, false, extent),
        }
    };
    let (r6, r7, r8, r9, r10) = (cell(6), cell(7), cell(8), cell(9), cell(10));
    l.gradient(
        r6,
        radial(r6, RadialExtent::FarthestCorner),
        false,
        &rainbow,
    );
    let small = GradientKind::Radial {
        center: center(&r7),
        radii: (16.0, 10.0),
    };
    l.gradient(r7, small, true, &rainbow);
    let (start, _) = linear_gradient_line(r8, 45.0);
    let kind = GradientKind::Linear {
        start,
        end: Point::new(start.x + 10.0, start.y - 10.0),
    };
    let stripes = [
        stop(0.0, RED),
        stop(0.5, RED),
        stop(0.5, Color::WHITE),
        stop(1.0, Color::WHITE),
    ];
    l.gradient(r8, kind, true, &stripes);
    let kind = GradientKind::Conic {
        center: center(&r9),
        from_degrees: 45.0,
    };
    l.push_clip_rounded_rect(r9, CornerRadii::uniform(40.0));
    l.gradient(r9, kind, false, &rainbow);
    l.pop_clip();
    let tiling = background_tiling(r10, (20.0, 20.0), ORIGIN, Repeat, Repeat);
    let kind = GradientKind::Radial {
        center: center(&tiling.tile),
        radii: (8.0, 8.0),
    };
    let dot = [
        stop(0.0, BLUE),
        stop(0.9, BLUE),
        stop(1.0, Color::TRANSPARENT),
    ];
    l.tiled_gradient(r10, tiling, kind, false, &dot);
    for (i, radius, offset) in [(11, 0.0, 0.0), (12, 24.0, 5.0), (13, 24.0, 5.0)] {
        let rect = cell(i);
        let radii = CornerRadii::uniform(radius);
        let shadow = BoxShadow {
            rect,
            radii,
            offset: Point::new(offset, offset),
            blur: 14.0,
            spread: 2.0,
            color: Color::rgba(0, 0, 0, 170),
        };
        let fill = Color::rgb(255, 224, 130);
        if i == 13 {
            l.box_shadow(shadow);
            l.fill_rounded_rect(rect, radii, fill);
        } else {
            l.fill_rounded_rect(rect, radii, fill);
            l.inset_box_shadow(shadow);
        }
    }
    let side = |width, color, style| BorderSide {
        width,
        color,
        style,
    };
    use LineStyle::*;
    l.border(Border {
        rect: cell(14),
        radii: CornerRadii::circular(30.0, 10.0, 40.0, 0.0),
        sides: [
            side(8.0, RED, Solid),
            side(4.0, BLUE, Dashed),
            side(9.0, GREEN, Double),
            side(6.0, Color::BLACK, Dotted),
        ],
    });
    l.border(Border {
        rect: cell(15),
        radii: CornerRadii::uniform(40.0),
        sides: [
            side(6.0, RED, Dashed),
            side(6.0, BLUE, Dotted),
            side(6.0, RED, Dashed),
            side(6.0, BLUE, Dotted),
        ],
    });
    l.image(photo, cell(16), None, Sampling::Smooth);
    l.push_opacity(0.4);
    l.push_clip_rounded_rect(cell(17), CornerRadii::uniform(20.0));
    l.image(photo, cell(17), None, Sampling::Smooth);
    l.image(drawing, cell(17), None, Sampling::Smooth);
    l.pop_clip();
    l.pop_layer();
    l
}

#[test]
fn tiles_are_identical_to_the_full_render() {
    let fonts = FontContext::new();
    for (scale, tile) in [(2.0, 200), (1.0, 64), (1.37, 101)] {
        let images = ImageStore::default();
        let list = showcase(&fonts, &images);
        let (w, h) = ((610.0 * scale) as u32, (320.0 * scale) as u32);
        let full = render(&list, &images, &fonts, w, h, scale, Color::WHITE).unwrap();
        if scale == 2.0 {
            save("features.png", &full);
        }
        // A new store, so that nothing comes from the full render.
        let images = ImageStore::default();
        let list = showcase(&fonts, &images);
        for ty in (0..h).step_by(tile) {
            for tx in (0..w).step_by(tile) {
                let region = DeviceRect {
                    x: tx as i32,
                    y: ty as i32,
                    width: (tile as u32).min(w - tx),
                    height: (tile as u32).min(h - ty),
                };
                let part =
                    render_region(&list, &images, &fonts, scale, Color::WHITE, region).unwrap();
                for y in 0..region.height {
                    for x in 0..region.width {
                        let (a, b) = (px(&part, x, y), px(&full, tx + x, ty + y));
                        assert_eq!(a, b, "scale {scale}, pixel {},{}", tx + x, ty + y);
                    }
                }
            }
        }
    }
}

/// Bounds far above the measured times, to notice something quadratic. The
/// real numbers come from `cargo run --release --example bench`.
#[test]
fn large_pages_paint_in_reasonable_time() {
    let fonts = FontContext::new();
    let images = ImageStore::default();
    let request = FontRequest::new([FontFamily::Generic(GenericFamily::Serif)]);
    let mut text = DisplayList::new();
    let runs = fonts.shape(&"The quick brown fox jumps. ".repeat(7), &request, 16.0);
    for i in 0..400 {
        for run in &runs {
            text.shaped_run(
                run,
                Point::new(10.0, 20.0 + i as f32 * 20.0),
                Color::BLACK,
                None,
            );
        }
    }
    let mut boxes = DisplayList::new();
    let id = two_tone(&images, 64, 64);
    for i in 0..5000 {
        let r = Rect::new((i % 20) as f32 * 64.0, (i / 20) as f32 * 32.0, 60.0, 28.0);
        boxes.fill_rounded_rect(r, CornerRadii::uniform(6.0), BLUE);
        if i % 10 == 0 {
            boxes.image(id, r, None, Sampling::Smooth);
        }
    }
    for (name, list) in [("text", text), ("boxes", boxes)] {
        let start = Instant::now();
        render(&list, &images, &fonts, 1280, 8000, 1.0, Color::WHITE).unwrap();
        let time = start.elapsed();
        println!("{name}: {time:?}");
        assert!(time.as_secs() < 15, "{name}: {time:?}");
    }
}

/// A list with everything there is, wrapped for other threads.
fn shared_showcase() -> (FontContext, ImageStore, DisplayList) {
    let (fonts, images) = (FontContext::new(), ImageStore::default());
    let mut list = showcase(&fonts, &images);
    let icon = "<svg viewBox='0 0 24 24'><path d='M12 2l10 20H2z'/></svg>";
    let icon = images.add_svg_with(icon, &InlineSvg::default()).unwrap();
    let area = Rect::new(300.0, 20.0, 200.0, 120.0);
    let tiling = Tiling {
        tile: Rect::new(300.0, 20.0, 31.0, 29.0),
        repeat_x: true,
        repeat_y: true,
        spacing: ORIGIN,
    };
    let image = MaskImage::Image(icon, Sampling::Smooth);
    list.push_mask(image, area, tiling, MaskMode::Alpha);
    list.fill_rect(area, GREEN);
    list.pop_mask();
    (fonts, images, list)
}

#[test]
fn threads_paint_the_same_pixels() {
    use std::sync::Arc;
    const TILE: u32 = 64;
    let (scale, w, h) = (2.0, 1220, 640);
    let (fonts, images, list) = shared_showcase();
    let full = render(&list, &images, &fonts, w, h, scale, Color::WHITE).unwrap();
    let assets = RasterAssets::new(&list, &fonts, &images);
    // Nothing of the page is needed any more, not even the store.
    drop((fonts, images));
    let list = Arc::new(list);
    let decoded = DecodedImages::new(32 << 20);
    // Both threads visit neighbouring tiles, so they use the same images and
    // glyphs at the same time.
    let threads: Vec<_> = (0..2u32)
        .map(|n| {
            let (list, assets) = (list.clone(), assets.clone());
            let rasterizer = Rasterizer::new(1 << 20, decoded.clone());
            std::thread::spawn(move || {
                let mut out = Vec::new();
                for i in (0..w.div_ceil(TILE) * h.div_ceil(TILE)).filter(|i| i % 2 == n) {
                    let (x, y) = (i % w.div_ceil(TILE) * TILE, i / w.div_ceil(TILE) * TILE);
                    let region = DeviceRect {
                        x: x as i32,
                        y: y as i32,
                        width: TILE.min(w - x),
                        height: TILE.min(h - y),
                    };
                    let tile = rasterizer
                        .render_region(&list, &assets, scale, Color::WHITE, region)
                        .unwrap();
                    out.push((x, y, tile));
                }
                assert!(rasterizer.glyph_bytes() > 0);
                out
            })
        })
        .collect();
    let mut seen = 0;
    for thread in threads {
        for (x, y, tile) in thread.join().unwrap() {
            for ty in 0..tile.height() {
                for tx in 0..tile.width() {
                    let (a, b) = (px(&tile, tx, ty), px(&full, x + tx, y + ty));
                    assert_eq!(a, b, "pixel {},{}", x + tx, y + ty);
                }
            }
            seen += tile.width() * tile.height();
        }
    }
    assert_eq!(seen, w * h);
    assert!(decoded.bytes() > 0);
    decoded.trim(0);
    assert_eq!(decoded.bytes(), 0);
}

#[test]
fn assets_are_reused_and_survive_the_page() {
    let (fonts, images, list) = shared_showcase();
    let first = RasterAssets::new(&list, &fonts, &images);
    // Another context uses the same ids for other faces.
    let (other_fonts, other_images, other) = shared_showcase();
    let like = RasterAssets::like(&first, &other, &other_fonts, &other_images);
    let rasterizer = Rasterizer::new(1 << 20, DecodedImages::new(1 << 20));
    let region = DeviceRect {
        x: 0,
        y: 0,
        width: 610,
        height: 320,
    };
    let paint = |list: &DisplayList, assets: &RasterAssets| {
        rasterizer
            .render_region(list, assets, 1.0, Color::WHITE, region)
            .unwrap()
    };
    let a = paint(&list, &first);
    assert!(a == paint(&other, &like));
    // Without assets there is no text, but the shapes are there.
    assert!(a != paint(&list, &RasterAssets::default()));
}

/// Large images do not hold up a tile: it is painted without at first.
#[test]
fn drafts_leave_out_large_images() {
    let (fonts, images) = (no_fonts(), ImageStore::default());
    let mut list = DisplayList::new();
    for (side, x) in [(1200, 0.0), (20, 50.0)] {
        let mut p = Pixmap::new(side, side).unwrap();
        p.data_mut().as_chunks_mut::<4>().0.fill(RED4);
        let id = images.add(encode_png(&p)).unwrap();
        list.image(id, Rect::new(x, 0.0, 40.0, 40.0), None, Sampling::Smooth);
    }
    let assets = RasterAssets::new(&list, &fonts, &images);
    let decoded = DecodedImages::new(32 << 20);
    let rasterizer = Rasterizer::new(1 << 20, decoded.clone());
    let region = DeviceRect { x: 0, y: 0, width: 100, height: 50 };
    let draft = || rasterizer.render_draft(&list, &assets, 1.0, Color::WHITE, region).unwrap();
    let (first, missing) = draft();
    assert_eq!((px(&first, 20, 20), px(&first, 70, 20)), (WHITE4, RED4));
    assert_eq!(missing.len(), 1);
    let waiting = missing[0].clone();
    std::thread::spawn(move || decoded.decode(&waiting)).join().unwrap();
    let (second, missing) = draft();
    assert!(missing.is_empty());
    let whole = rasterizer.render_region(&list, &assets, 1.0, Color::WHITE, region).unwrap();
    assert!(second == whole && px(&second, 20, 20) == RED4);

    // At another size the old pixels are better than none.
    let zoomed = DeviceRect { x: 0, y: 0, width: 200, height: 100 };
    let (third, missing) = rasterizer.render_draft(&list, &assets, 2.0, Color::WHITE, zoomed).unwrap();
    assert_eq!((px(&third, 40, 40), missing.len()), (RED4, 1));
}

/// A picture of 600 x 500 with noise, so that a wrong column shows.
fn noisy() -> Vec<u8> {
    let mut seed = 7u32;
    let rgb: Vec<u8> = (0..600 * 500 * 3)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        })
        .collect();
    let mut file = Vec::new();
    image::codecs::png::PngEncoder::new(&mut file).write_image(&rgb, 600, 500, ExtendedColorType::Rgb8).unwrap();
    file
}

/// Columns that nobody sees are not kept, and that changes nothing.
#[test]
fn cut_pictures_look_like_whole_ones() {
    let file = noisy();
    let mut seed = 3u32;
    let mut roll = |n: i32| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        ((seed >> 8) % n as u32) as f32
    };
    let mut cut = 0;
    for round in 0..400 {
        let (cut_store, whole_store) = (ImageStore::default(), ImageStore::default());
        let id = cut_store.add(file.clone()).unwrap();
        assert_eq!(id, whole_store.add(file.clone()).unwrap());
        let mut l = DisplayList::new();
        // One of it is as large as the picture, so that enough is decoded.
        for part in 0..1 + roll(2) as i32 {
            let zoom = if part == 0 { 1.0 } else { 0.5 + roll(100) / 100.0 };
            let dest = Rect::new(roll(500) - 450.0, roll(300) - 250.0, 600.0 * zoom + roll(3) / 4.0, 500.0 * zoom);
            let seen = Rect::new(roll(100) + roll(4) / 4.0, roll(50), 20.0 + roll(120) + roll(4) / 4.0, 100.0);
            let turned = roll(6) == 0.0;
            let blurred = roll(4) == 0.0;
            if turned {
                l.push_transform(Affine::rotate_degrees(roll(40)));
            }
            match roll(4) as i32 {
                0 => l.push_clip_rounded_rect(seen, CornerRadii::uniform(9.0)),
                _ => l.push_clip_rect(seen),
            }
            if blurred {
                l.push_filter(&[Filter::Blur(1.0 + roll(5))]);
            }
            let src = (roll(3) == 0.0).then(|| Rect::new(roll(300), roll(200), 40.0 + roll(260), 30.0 + roll(270)));
            let moved = roll(3) == 0.0;
            if moved {
                l.push_transform(Affine::translate(roll(50) + 0.3, 0.0));
            }
            let dest = if src.is_some() { Rect::new(roll(80), roll(40), 60.0 + roll(500), 90.0) } else { dest };
            l.image(id, dest, src, if roll(4) == 0.0 { Sampling::Pixelated } else { Sampling::Smooth });
            if moved {
                l.pop_transform();
            }
            if blurred {
                l.pop_layer();
            }
            l.pop_clip();
            if turned {
                l.pop_transform();
            }
        }
        let a = paint_with(&l, &cut_store, 250, 160);
        // The same, but with all of it far away.
        l.image(id, Rect::new(5000.0, 0.0, 1.0, 1.0), None, Sampling::Smooth);
        let b = paint_with(&l, &whole_store, 250, 160);
        assert!(a.data() == b.data(), "round {round}");
        let bytes = [&cut_store, &whole_store].map(|s| s.memory_usage().decoded_bytes);
        assert!(bytes[0] <= bytes[1], "round {round}: {bytes:?}");
        cut += usize::from(bytes[0] < bytes[1]);
    }
    assert!(cut > 100, "{cut}");
}

/// A picture that moves is not decoded for each step.
#[test]
fn a_moving_picture_is_decoded_twice() {
    let images = ImageStore::default();
    let id = images.add(noisy()).unwrap();
    let mut sizes = Vec::new();
    for x in 0..50 {
        let mut l = DisplayList::new();
        l.push_clip_rect(Rect::new(0.0, 0.0, 100.0, 100.0));
        l.image(id, Rect::new(-10.0 * x as f32, 0.0, 600.0, 500.0), None, Sampling::Smooth);
        l.pop_clip();
        paint_with(&l, &images, 100, 100);
        sizes.push(images.memory_usage().decoded_bytes);
    }
    sizes.dedup();
    assert_eq!(sizes.len(), 2, "{sizes:?}");
    assert!(sizes[0] < sizes[1] / 3 && sizes[1] == 600 * 500 * 4, "{sizes:?}");
}

#[test]
fn svg_color_matrix_desaturates_the_source() {
    let images = ImageStore::default();
    let id = svg(&images, r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20">
        <filter id="gray"><feColorMatrix type="saturate" values="0"/></filter>
        <rect width="20" height="20" fill="red" filter="url(#gray)"/></svg>"#);
    let mut list = DisplayList::new();
    list.image(id, Rect::new(0., 0., 20., 20.), None, Sampling::Smooth);
    let picture = paint_with(&list, &images, 20, 20);
    let pixel = px(&picture, 10, 10);
    assert!(pixel[0] > 0 && pixel[0] < 255);
    assert_eq!(pixel[0], pixel[1]);
    assert_eq!(pixel[1], pixel[2]);
}
