//! Lines that go with text and outlines of letters: where they are, what they
//! leave out, and that changes of them are painted again.

use lean_paint::*;
use std::time::Instant;

const RED: Color = Color::rgb(255, 0, 0);
const CLEAR: Color = Color::rgba(0, 0, 0, 0);

fn under(offset: Option<f32>, skip_ink: bool) -> Decoration {
    Decoration {
        lines: DecorationLines::UNDERLINE,
        color: RED,
        style: LineStyle::Solid,
        thickness: Some(2.0),
        offset,
        skip_ink,
    }
}

fn add(l: &mut DisplayList, fonts: &FontContext, text: &str, size: f32, at: (f32, f32), ink: Color, d: Decoration) {
    let request = FontRequest::new([FontFamily::Named("Helvetica".into())]);
    for run in fonts.shape(text, &request, size) {
        l.shaped_run(&run, Point::new(at.0, at.1), ink, Some(d));
    }
}

fn draw(l: &DisplayList, fonts: &FontContext, w: u32, h: u32, scale: f32) -> Pixmap {
    let (w, h) = ((w as f32 * scale) as u32, (h as f32 * scale) as u32);
    render(l, &ImageStore::default(), fonts, w, h, scale, Color::WHITE).unwrap()
}

/// The columns of a row that are red.
fn red(p: &Pixmap, y: u32) -> Vec<u32> {
    let is = |x: &u32| p.pixel(*x, y).is_some_and(|c| c.red() > 200 && c.green() < 90);
    (0..p.width()).filter(is).collect()
}

/// The parts of a row that are not red between the first and the last that is.
fn gaps(p: &Pixmap, y: u32) -> Vec<(u32, u32)> {
    let all = red(p, y);
    all.windows(2).filter(|w| w[1] > w[0] + 1).map(|w| (w[0] + 1, w[1])).collect()
}

#[test]
fn the_offset_is_from_the_baseline_to_the_upper_edge() {
    let fonts = FontContext::new();
    for (offset, scale) in [(0.0, 1.0), (7.0, 1.0), (-5.0, 1.0), (7.0, 2.0), (30.0, 1.0)] {
        let mut l = DisplayList::new();
        add(&mut l, &fonts, "nnn", 20.0, (10.0, 40.0), CLEAR, under(Some(offset), false));
        let p = draw(&l, &fonts, 80, 90, scale);
        let rows: Vec<u32> = (0..p.height()).filter(|y| !red(&p, *y).is_empty()).collect();
        let top = ((40.0 + offset) * scale) as u32;
        assert_eq!(rows, (top..top + (2.0 * scale) as u32).collect::<Vec<_>>(), "{offset}");
    }
}

#[test]
fn thick_lines_grow_away_from_the_text() {
    let fonts = FontContext::new();
    let rows = |thickness: f32| {
        let mut l = DisplayList::new();
        let d = Decoration { thickness: Some(thickness), ..under(None, true) };
        add(&mut l, &fonts, "nnn", 20.0, (10.0, 40.0), Color::BLACK, d);
        let p = draw(&l, &fonts, 80, 90, 1.0);
        (0..p.height()).filter(|y| !red(&p, *y).is_empty()).collect::<Vec<u32>>()
    };
    let (thin, thick) = (rows(1.0), rows(20.0));
    assert_eq!((thin.len(), thick.len()), (1, 20));
    assert_eq!(thin[0], thick[0]);
    assert!(thin[0] >= 40);
}

#[test]
fn lines_leave_out_descenders() {
    let fonts = FontContext::new();
    // Small letters are images, large and turned ones are paths.
    for (size, y) in [(30.0, 40.0), (260.0, 240.0)] {
        for style in [LineStyle::Solid, LineStyle::Double, LineStyle::Dashed, LineStyle::Wavy] {
            let picture = |text: &str, skip: bool| {
                let mut l = DisplayList::new();
                let d = Decoration { style, ..under(Some(size / 10.0), skip) };
                add(&mut l, &fonts, text, size, (10.0, y), Color::BLACK, d);
                draw(&l, &fonts, (size * 3.0) as u32, (y + size / 2.0) as u32, 1.0)
            };
            // Nothing reaches down to the line.
            assert_eq!(picture("nnn", true).data(), picture("nnn", false).data(), "{size} {style:?}");
            let (cut, whole) = (picture("npn", true), picture("npn", false));
            assert_ne!(cut.data(), whole.data());
            let row = (y + size / 10.0) as u32;
            if style == LineStyle::Solid {
                let gaps = gaps(&cut, row);
                assert_eq!(gaps.len(), 1, "{gaps:?}");
                // The stem and as much as the line is thick at both sides.
                let stem = size * 0.09;
                let wide = (gaps[0].1 - gaps[0].0) as f32;
                assert!(wide > stem + 2.0 && wide < stem * 2.2 + 7.0, "{size}: {wide}");
            }
        }
    }
}

#[test]
fn parts_of_a_page_fit_together() {
    let fonts = FontContext::new();
    let images = ImageStore::default();
    let mut l = DisplayList::new();
    for (i, style) in [LineStyle::Solid, LineStyle::Dashed, LineStyle::Dotted, LineStyle::Wavy].into_iter().enumerate() {
        let d = Decoration { style, ..under(Some(3.0), true) };
        let y = 30.3 + 45.0 * i as f32;
        add(&mut l, &fonts, "jumping gypsy (quay)", 24.4, (5.6, y), Color::BLACK, d);
        l.set_text_stroke(1.5);
        add(&mut l, &fonts, "Outline", 24.4, (240.0, y), Color::BLACK, d);
        l.set_text_stroke(0.0);
    }
    let at = |x, y, width, height| DeviceRect { x, y, width, height };
    let (w, h) = (350, 200);
    for scale in [1.0, 2.0] {
        let part = |r| render_region(&l, &images, &fonts, scale, Color::WHITE, r).unwrap();
        let whole = part(at(0, 0, w, h));
        for size in [16, 37] {
            for (x, y) in (0..h).step_by(size).flat_map(|y| (0..w).step_by(size).map(move |x| (x, y))) {
                let p = part(at(x as i32, y as i32, size as u32, size as u32));
                for (dx, dy) in (0..size as u32).flat_map(|a| (0..size as u32).map(move |b| (a, b))) {
                    if x + dx < w && y + dy < h {
                        assert_eq!(p.pixel(dx, dy), whole.pixel(x + dx, y + dy), "{scale} {size} {x}+{dx} {y}+{dy}");
                    }
                }
            }
        }
    }
}

#[test]
fn changes_are_inside_of_the_changed_area() {
    let fonts = FontContext::new();
    let mut seed = 7u64;
    let mut next = move |n: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) % n
    };
    for round in 0..400 {
        let mut make = || {
            let mut l = DisplayList::new();
            l.fill_rect(Rect::new(0.0, 0.0, 200.0, 200.0), Color::rgb(250, 250, 250));
            let styles = [LineStyle::Solid, LineStyle::Double, LineStyle::Wavy, LineStyle::Dashed];
            let d = Decoration {
                style: styles[next(4) as usize],
                thickness: [None, Some(1.0), Some(9.0), Some(30.0)][next(4) as usize],
                ..under([None, Some(0.0), Some(70.0), Some(-90.0)][next(4) as usize], next(2) == 0)
            };
            l.set_text_stroke([0.0, 0.0, 1.0, 40.0][next(4) as usize]);
            add(&mut l, &fonts, "Agy", 24.0, (70.0, 110.0), Color::BLACK, d);
            l
        };
        let (a, b) = (make(), make());
        let (p, q) = (draw(&a, &fonts, 200, 200, 1.0), draw(&b, &fonts, 200, 200, 1.0));
        let area = b.changed_area(&a);
        for (x, y) in (0..200).flat_map(|y| (0..200).map(move |x| (x, y))) {
            if p.pixel(x, y) != q.pixel(x, y) {
                let r = area.expect("something changed");
                let (x, y) = (x as f32, y as f32);
                let inside = x + 2.0 > r.x && x < r.right() + 1.0 && y + 2.0 > r.y && y < r.bottom() + 1.0;
                assert!(inside, "round {round}: {x},{y} is not in {r:?}");
            }
        }
    }
}

#[test]
fn outlines_are_half_inside() {
    let fonts = FontContext::new();
    let picture = |stroke: f32| {
        let mut l = DisplayList::new();
        l.set_text_stroke(stroke);
        let none = Decoration::default();
        add(&mut l, &fonts, "I", 100.0, (20.0, 100.0), Color::BLACK, none);
        draw(&l, &fonts, 70, 120, 1.0)
    };
    // The runs of dark pixels across the middle of the letter.
    let dark = |p: &Pixmap| {
        let is: Vec<bool> = (0..70).map(|x| p.pixel(x, 60).unwrap().red() < 128).collect();
        let starts = (0..70).filter(|x| is[*x] && !is[x - 1]).count();
        (starts, is.iter().filter(|d| **d).count() as i32)
    };
    let (whole, thin, wide) = (dark(&picture(0.0)), dark(&picture(2.0)), dark(&picture(40.0)));
    assert_eq!((whole.0, thin.0, wide.0), (1, 2, 1));
    assert!((thin.1 - 4).abs() <= 1, "{thin:?}");
    assert!((wide.1 - whole.1 - 40).abs() <= 1, "{whole:?} {wide:?}");
}

#[test]
fn odd_values_are_cheap_and_harmless() {
    let fonts = FontContext::new();
    let start = Instant::now();
    let long = "gypsy ".repeat(5000);
    for v in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, f32::MIN, 1e9, -0.0] {
        for style in [LineStyle::Solid, LineStyle::Dotted, LineStyle::Wavy] {
            let mut l = DisplayList::new();
            l.set_text_stroke(v);
            let d = Decoration { style, thickness: Some(v), ..under(Some(v), true) };
            add(&mut l, &fonts, &long[..600], 20.0, (0.0, 50.0), Color::BLACK, d);
            l.set_text_stroke(0.0);
            add(&mut l, &fonts, &long, 20.0, (-3000.0, 50.0), Color::BLACK, d);
            let _ = draw(&l, &fonts, 300, 100, 1.0);
            let _ = l.changed_area(&DisplayList::new());
        }
    }
    let limit = if cfg!(debug_assertions) { 60 } else { 5 };
    assert!(start.elapsed().as_secs() < limit, "{:?}", start.elapsed());
}
