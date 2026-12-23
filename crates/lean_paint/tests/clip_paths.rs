//! `clip-path` shapes on the page.

use lean_paint::*;

const RED: Color = Color::rgb(255, 0, 0);

fn paint(list: &DisplayList) -> Pixmap {
    let fonts = FontContext::without_system_fonts(FontBudget::default());
    render(
        list,
        &ImageStore::default(),
        &fonts,
        100,
        100,
        1.0,
        Color::WHITE,
    )
    .unwrap()
}

/// How red a pixel is, from 0 to 255.
fn red(p: &Pixmap, x: u32, y: u32) -> u8 {
    255 - p.pixel(x, y).unwrap().green()
}

fn clipped(path: ClipPath) -> Pixmap {
    let mut list = DisplayList::new();
    list.push_clip_path(path);
    list.fill_rect(Rect::new(0.0, 0.0, 100.0, 100.0), RED);
    list.pop_clip();
    list.fill_rect(Rect::new(99.0, 99.0, 1.0, 1.0), RED);
    let p = paint(&list);
    assert_eq!(red(&p, 99, 99), 255, "the clip has ended");
    p
}

fn p(x: f32, y: f32) -> Point {
    Point::new(x, y)
}

#[test]
fn circles_and_ellipses() {
    let c = clipped(ClipPath::circle(p(50.0, 50.0), 20.0));
    assert_eq!(
        [
            red(&c, 50, 50),
            red(&c, 31, 50),
            red(&c, 28, 50),
            red(&c, 34, 34)
        ],
        [255, 255, 0, 0]
    );
    // Its area, with smooth edges.
    let sum: u32 = (0..99)
        .flat_map(|y| (0..99).map(move |x| (x, y)))
        .map(|(x, y)| u32::from(red(&c, x, y)))
        .sum();
    let area = sum as f32 / 255.0;
    assert!((area - 400.0 * std::f32::consts::PI).abs() < 4.0, "{area}");
    let e = clipped(ClipPath::ellipse(p(50.0, 50.0), 40.0, 10.0));
    assert_eq!(
        [red(&e, 12, 50), red(&e, 50, 38), red(&e, 50, 42)],
        [255, 0, 255]
    );
    // Nothing is left of an element with a radius of 0.
    assert_eq!(
        red(&clipped(ClipPath::circle(p(50.0, 50.0), 0.0)), 50, 50),
        0
    );
}

#[test]
fn polygons_with_both_rules() {
    let star: Vec<Point> = (0..5)
        .map(|i| (i as f32 * 144.0 - 90.0).to_radians())
        .map(|a| p(50.0 + 40.0 * a.cos(), 50.0 + 40.0 * a.sin()))
        .collect();
    let a = clipped(ClipPath::polygon(&star, false));
    let b = clipped(ClipPath::polygon(&star, true));
    assert_eq!(
        [red(&a, 50, 50), red(&a, 50, 20), red(&a, 20, 80)],
        [255, 255, 0]
    );
    assert_eq!([red(&b, 50, 50), red(&b, 50, 20)], [0, 255]);
    assert_eq!(red(&clipped(ClipPath::polygon(&[], false)), 50, 50), 0);
}

#[test]
fn paths_start_at_the_reference_box() {
    let c = ClipPath::svg_path("M0 0h20v20h-20z", p(30.0, 40.0), false).unwrap();
    assert!(c.contains(p(31.0, 41.0)) && !c.contains(p(29.0, 41.0)));
    let c = clipped(c);
    assert_eq!(
        [
            red(&c, 30, 40),
            red(&c, 49, 59),
            red(&c, 29, 40),
            red(&c, 50, 59)
        ],
        [255, 255, 0, 0]
    );
}

#[test]
fn parts_add_up_whatever_their_direction() {
    let square = |data: &str| {
        ClipPath::svg_path(data, p(0.0, 0.0), false)
            .unwrap()
            .parts
            .remove(0)
    };
    // One runs clockwise, the other one does not.
    let mut b = square("M10 10v20h20v-20z");
    b.transform = Affine::translate(10.0, 0.0);
    let c = clipped(ClipPath {
        parts: vec![square("M10 10h20v20h-20z"), b],
    });
    assert_eq!(
        [
            red(&c, 10, 20),
            red(&c, 25, 20),
            red(&c, 39, 20),
            red(&c, 40, 20)
        ],
        [255, 255, 255, 0]
    );
    assert_eq!(red(&clipped(ClipPath::default()), 50, 50), 0);
}

#[test]
fn shapes_nest_and_turn() {
    let mut list = DisplayList::new();
    list.push_clip_rounded_rect(
        Rect::new(10.0, 10.0, 80.0, 80.0),
        CornerRadii::uniform(20.0),
    );
    list.push_transform(Affine::translate(50.0, 10.0).concat(&Affine::rotate_degrees(45.0)));
    let half = ClipPath::polygon(
        &[p(0.0, 0.0), p(200.0, 0.0), p(200.0, 200.0), p(0.0, 200.0)],
        false,
    );
    let mut two = half.clone();
    two.parts.extend(half.parts.clone());
    list.push_clip_path(half);
    list.push_clip_path(two);
    list.fill_rect(Rect::new(-200.0, -200.0, 500.0, 500.0), RED);
    list.pop_clip();
    list.pop_clip();
    list.pop_transform();
    list.pop_clip();
    let c = paint(&list);
    assert_eq!(
        [
            red(&c, 50, 50),
            red(&c, 50, 88),
            red(&c, 20, 20),
            red(&c, 11, 88),
            red(&c, 5, 95)
        ],
        [255, 255, 0, 0, 0]
    );
    // Tiles have the same pixels.
    let fonts = FontContext::without_system_fonts(FontBudget::default());
    for (x, y) in [(0, 0), (33, 17), (60, 60)] {
        let region = DeviceRect {
            x,
            y,
            width: 40,
            height: 40,
        };
        let tile = render_region(
            &list,
            &ImageStore::default(),
            &fonts,
            1.0,
            Color::WHITE,
            region,
        )
        .unwrap();
        for (i, px) in tile.pixels().iter().enumerate() {
            let at = (x as u32 + i as u32 % 40, y as u32 + i as u32 / 40);
            assert_eq!(Some(*px), c.pixel(at.0, at.1), "{at:?}");
        }
    }
}

#[test]
fn lists_compare_shapes_and_bad_numbers_hide() {
    let list = |r| {
        let mut l = DisplayList::new();
        l.push_clip_path(ClipPath::circle(p(50.0, 50.0), r));
        for i in 0..100 {
            l.fill_rect(Rect::new(i as f32, 0.0, 1.0, 100.0), RED);
        }
        l.pop_clip();
        l.shrink_to_fit();
        l
    };
    assert_eq!(list(10.0).changed_area(&list(10.0)), None);
    assert!(list(10.0).changed_area(&list(11.0)).is_some());
    assert!(list(10.0).memory_usage() > 0);
    assert_eq!(list(10.0).commands()[0], Command::PushClipPath(0));
    let c = paint(&list(10.0));
    assert_eq!([red(&c, 50, 50), red(&c, 50, 30)], [255, 0]);
    for r in [f32::NAN, f32::INFINITY, -5.0] {
        assert_eq!(red(&paint(&list(r)), 50, 50), 0);
    }
    assert_eq!(red(&paint(&list(1e30)), 50, 50), 255);
}
