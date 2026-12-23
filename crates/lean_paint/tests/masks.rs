//! Masks, inline SVG elements and comparing lists. The samples for manual
//! review go to `<target dir>/tmp/*.png`.

use lean_paint::*;

const RED: Color = Color::rgb(255, 0, 0);
const BLUE: Color = Color::rgb(0, 0, 255);
const WHITE4: [u8; 4] = [255; 4];
const RED4: [u8; 4] = [255, 0, 0, 255];
const BLUE4: [u8; 4] = [0, 0, 255, 255];

fn paint(list: &DisplayList, images: &ImageStore, w: u32, h: u32, scale: f32) -> Pixmap {
    let fonts = FontContext::without_system_fonts(FontBudget::default());
    render(list, images, &fonts, w, h, scale, Color::WHITE).unwrap()
}

fn px(p: &Pixmap, x: u32, y: u32) -> [u8; 4] {
    let c = p.pixel(x, y).unwrap();
    [c.red(), c.green(), c.blue(), c.alpha()]
}

#[track_caller]
fn near(p: &Pixmap, x: u32, y: u32, want: [u8; 4]) {
    let got = px(p, x, y);
    let ok = got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 3);
    assert!(ok, "pixel {x},{y}: got {got:?}, want {want:?}");
}

fn save(name: &str, p: &Pixmap) {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::write(path, encode_png(p)).unwrap();
}

fn once(tile: Rect) -> Tiling {
    Tiling {
        tile,
        repeat_x: false,
        repeat_y: false,
        spacing: Point::default(),
    }
}

fn stop(offset: f32, color: Color) -> GradientStop {
    GradientStop { offset, color }
}

/// The left half opaque white, the right half opaque black.
fn halves(images: &ImageStore, alpha: [u8; 2]) -> ImageId {
    let rgba = (0..100u32)
        .flat_map(|i| match i % 10 < 5 {
            true => [255, 255, 255, alpha[0]],
            false => [0, 0, 0, alpha[1]],
        })
        .collect();
    images.add_rgba(10, 10, rgba).unwrap()
}

#[test]
fn images_mask_by_alpha_and_by_brightness() {
    let images = ImageStore::default();
    let id = halves(&images, [255, 255]);
    let area = Rect::new(10.0, 10.0, 40.0, 40.0);
    for (mode, right) in [(MaskMode::Alpha, RED4), (MaskMode::Luminance, WHITE4)] {
        let mut l = DisplayList::new();
        l.push_mask(
            MaskImage::Image(id, Sampling::Pixelated),
            area,
            once(area),
            mode,
        );
        l.fill_rect(Rect::new(0.0, 0.0, 100.0, 100.0), RED);
        l.pop_mask();
        l.fill_rect(Rect::new(90.0, 90.0, 10.0, 10.0), BLUE);
        let p = paint(&l, &images, 100, 100, 1.0);
        near(&p, 15, 30, RED4);
        near(&p, 45, 30, right);
        // Nothing shows outside of the mask, and later commands are free of it.
        near(&p, 5, 30, WHITE4);
        near(&p, 55, 30, WHITE4);
        near(&p, 95, 95, BLUE4);
    }
}

#[test]
fn gradients_mask_softly_and_groups_nest() {
    let images = ImageStore::default();
    let area = Rect::new(0.0, 0.0, 100.0, 20.0);
    let fade = MaskImage::Gradient {
        kind: GradientKind::Linear {
            start: Point::new(0.0, 0.0),
            end: Point::new(100.0, 0.0),
        },
        repeating: false,
        stops: &[stop(0.0, Color::BLACK), stop(1.0, Color::TRANSPARENT)],
    };
    let mut l = DisplayList::new();
    l.push_opacity(0.5);
    l.push_mask(fade, area, once(area), MaskMode::Alpha);
    l.fill_rect(area, RED);
    l.fill_rect(area, BLUE);
    l.pop_mask();
    l.pop_layer();
    let p = paint(&l, &images, 100, 20, 1.0);
    near(&p, 0, 10, [128, 128, 255, 255]);
    near(&p, 50, 10, [192, 192, 255, 255]);
    near(&p, 99, 10, WHITE4);
}

#[test]
fn masks_tile_add_up_and_can_be_missing() {
    let images = ImageStore::default();
    let id = halves(&images, [255, 0]);
    let area = Rect::new(0.0, 0.0, 40.0, 40.0);
    let layer = |y: f32| MaskLayer {
        image: MaskImage::Image(id, Sampling::Pixelated),
        area: Rect::new(0.0, y, 40.0, 10.0),
        tiling: Tiling {
            repeat_x: true,
            ..once(Rect::new(0.0, y, 10.0, 10.0))
        },
        mode: MaskMode::Alpha,
        composite: MaskComposite::Add,
    };
    let mut l = DisplayList::new();
    l.push_mask_layers(&[layer(0.0), layer(20.0)]);
    l.fill_rect(area, RED);
    l.pop_mask();
    let p = paint(&l, &images, 40, 40, 1.0);
    for (x, y, want) in [
        (2, 5, RED4),
        (7, 5, WHITE4),
        (32, 5, RED4),
        (12, 25, RED4),
        (12, 15, WHITE4),
        (12, 35, WHITE4),
    ] {
        near(&p, x, y, want);
    }
    images.remove(id);
    assert!(paint(&l, &images, 40, 40, 1.0)
        .data()
        .iter()
        .all(|v| *v == 255));
    let mut l = DisplayList::new();
    l.push_mask_layers(&[]);
    l.fill_rect(area, RED);
    l.pop_mask();
    assert!(paint(&l, &images, 40, 40, 1.0)
        .data()
        .iter()
        .all(|v| *v == 255));
}

#[test]
fn odd_masks_do_not_panic() {
    let images = ImageStore::default();
    let id = halves(&images, [255, 128]);
    for tile in [
        Rect::default(),
        Rect::new(f32::NAN, 0.0, 1.0, 1.0),
        Rect::new(0.0, 0.0, 1e30, 1e-30),
        Rect::new(-1e9, 0.0, f32::INFINITY, 5.0),
    ] {
        let mut l = DisplayList::new();
        l.push_transform(Affine::scale(1.0, -1.0));
        for _ in 0..40 {
            let image = MaskImage::Image(id, Sampling::Smooth);
            l.push_mask(image, tile, once(tile), MaskMode::Luminance);
            l.fill_rect(Rect::new(0.0, -10.0, 20.0, 20.0), RED);
        }
        // Left open on purpose.
        paint(&l, &images, 20, 20, 1.0);
    }
}

const STAR: &str = "<svg viewBox='0 0 16 16' width='16' height='16' fill='currentColor'>\
    <path d='M8 .25a.75.75 0 0 1 .67.42l1.88 3.81 4.21.62a.75.75 0 0 1 .42 1.27l-3.05 2.98\
    .72 4.19a.75.75 0 0 1-1.09.79L8 12.35l-3.77 1.98a.75.75 0 0 1-1.08-.79l.72-4.19L.82 6.37a\
    .75.75 0 0 1 .41-1.27l4.21-.62L7.33.67A.75.75 0 0 1 8 .25z'/></svg>";

#[test]
fn inline_svg_takes_the_colour_and_size_of_the_page() {
    let images = ImageStore::default();
    let add = |text: &str, style: InlineSvg| images.add_svg_with(text, &style).unwrap();
    let red = InlineSvg {
        color: RED,
        ..InlineSvg::default()
    };
    let fill = "<svg viewBox='0 0 4 4'><path fill='currentColor' d='M0 0h4v4H0z'/></svg>";
    let id = add(fill, red);
    assert_eq!(id, add(fill, red), "equal fragments share an image");
    assert_ne!(id, add(fill, InlineSvg::default()));
    let used = "<svg viewBox='0 0 8 4' style='color:green'><defs><g id='a'>\
        <rect width='4' height='4' fill='currentColor'/></g></defs>\
        <use href='#a'/><use xlink:href='#a' x='4' color='blue'/></svg>";
    let twice = add(
        used,
        InlineSvg {
            size: Some((40.0, 20.0)),
            ..red
        },
    );
    assert_eq!(images.size(twice), Some((40, 20)));
    let styled = add(
        "<svg:svg xmlns:svg='http://www.w3.org/2000/svg' viewBox='0 0 4 4' data-x='a>b'>\
         <svg:path d='M0 0h4v4H0z'/></svg:svg>",
        InlineSvg {
            fill: Some(BLUE),
            ..red
        },
    );
    let mut l = DisplayList::new();
    for (id, x, w) in [(id, 0.0, 20.0), (twice, 20.0, 40.0), (styled, 60.0, 20.0)] {
        l.image(id, Rect::new(x, 0.0, w, 20.0), None, Sampling::Smooth);
    }
    let p = paint(&l, &images, 80, 20, 1.0);
    near(&p, 10, 10, RED4);
    near(&p, 30, 10, RED4);
    near(&p, 50, 10, BLUE4);
    near(&p, 70, 10, BLUE4);
    for bad in [
        "",
        "svg",
        "<svg",
        "<svg><g></svg>",
        "<p/>",
        "<svg a='",
        "<é",
    ] {
        assert!(images.add_svg_with(bad, &red).is_err(), "{bad}");
    }
}

#[test]
fn old_inline_fragments_are_forgotten() {
    let images = ImageStore::new(64 << 10);
    let keep = images.add_svg_with(STAR, &InlineSvg::default()).unwrap();
    for i in 0..500 {
        let style = InlineSvg {
            size: Some((i as f32 + 1.0, 10.0)),
            ..InlineSvg::default()
        };
        images.add_svg_with(STAR, &style).unwrap();
        assert_eq!(images.add_svg_with(STAR, &InlineSvg::default()), Ok(keep));
    }
    let held = images.memory_usage().encoded_bytes;
    assert!(held > 0 && held <= (16 << 10) + 1024, "{held}");
}

/// Icons as Wikipedia (colour behind a mask) and GitHub (inline) draw them.
#[test]
fn sample() {
    let (fonts, images) = (FontContext::new(), ImageStore::default());
    let mut l = DisplayList::new();
    let sheet = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 20 20'><path d='M12.2 \
        13.6a7 7 0 1 1 1.4-1.4l5.4 5.4-1.4 1.4zM3 8a5 5 0 1 0 10 0A5 5 0 0 0 3 8'/></svg>";
    let search = images.add(sheet.as_bytes()).unwrap();
    for (i, color) in [Color::rgb(32, 33, 34), Color::rgb(51, 102, 204), RED]
        .iter()
        .enumerate()
    {
        let cell = Rect::new(10.0 + 40.0 * i as f32, 10.0, 32.0, 32.0);
        let image = MaskImage::Image(search, Sampling::Smooth);
        l.push_mask(image, cell, once(cell), MaskMode::Alpha);
        l.fill_rect(cell, *color);
        l.pop_mask();
    }
    for (i, color) in [Color::rgb(89, 99, 110), Color::rgb(227, 179, 65)]
        .iter()
        .enumerate()
    {
        let style = InlineSvg {
            color: *color,
            ..InlineSvg::default()
        };
        let id = images.add_svg_with(STAR, &style).unwrap();
        let cell = Rect::new(140.0 + 40.0 * i as f32, 10.0, 32.0, 32.0);
        l.image(id, cell, None, Sampling::Smooth);
    }
    // Text that fades out, and a photo-like box behind a radial mask.
    let request = FontRequest::new([FontFamily::Generic(GenericFamily::SansSerif)]);
    let area = Rect::new(10.0, 55.0, 220.0, 24.0);
    let fade = MaskImage::Gradient {
        kind: GradientKind::Linear {
            start: Point::new(10.0, 0.0),
            end: Point::new(230.0, 0.0),
        },
        repeating: false,
        stops: &[stop(0.5, Color::BLACK), stop(1.0, Color::TRANSPARENT)],
    };
    l.push_mask(fade, area, once(area), MaskMode::Alpha);
    let mut at = Point::new(10.0, 72.0);
    for run in fonts.shape("A headline that fades out at the end", &request, 14.0) {
        l.shaped_run(&run, at, Color::BLACK, None);
        at.x += run.advance;
    }
    l.pop_mask();
    let area = Rect::new(10.0, 90.0, 220.0, 60.0);
    let dots = MaskImage::Gradient {
        kind: GradientKind::Radial {
            center: Point::new(20.0, 100.0),
            radii: (9.0, 9.0),
        },
        repeating: false,
        stops: &[stop(0.8, Color::WHITE), stop(1.0, Color::BLACK)],
    };
    let tiling = Tiling {
        repeat_x: true,
        repeat_y: true,
        ..once(Rect::new(10.0, 90.0, 20.0, 20.0))
    };
    l.push_mask(dots, area, tiling, MaskMode::Luminance);
    let (start, end) = linear_gradient_line(area, 90.0);
    l.linear_gradient(area, start, end, &[stop(0.0, RED), stop(1.0, BLUE)]);
    l.pop_mask();
    let p = render(&l, &images, &fonts, 720, 480, 3.0, Color::WHITE).unwrap();
    save("masks.png", &p);
}

#[test]
fn changed_areas_are_found() {
    let rect = |i: i32| Rect::new(10.0 * i as f32, 0.0, 8.0, 8.0);
    let list = |colors: &[Color], shift: f32| {
        let mut l = DisplayList::new();
        l.push_clip_rounded_rect(rect(50), CornerRadii::uniform(2.0));
        l.push_transform(Affine::translate(shift, 5.0));
        for (i, c) in colors.iter().enumerate() {
            l.fill_rounded_rect(rect(i as i32), CornerRadii::uniform(2.0), *c);
        }
        l.pop_transform();
        l.pop_clip();
        l
    };
    let a = list(&[RED, RED, RED, RED], 0.0);
    assert_eq!(a.changed_area(&a.clone()), None);
    let b = list(&[RED, BLUE, BLUE, RED], 0.0);
    assert_eq!(a.changed_area(&b), Some(Rect::new(10.0, 5.0, 18.0, 8.0)));
    // One more in between, although all later entries have other numbers.
    let mut c = list(&[RED, RED, BLUE, RED, RED], 0.0);
    assert_eq!(b.changed_area(&b), None);
    let area = a.changed_area(&c).unwrap();
    assert!(area.x >= 10.0 && area.right() <= 48.0, "{area:?}");
    // Another transform moves everything inside.
    assert_eq!(a.changed_area(&list(&[RED; 4], 1.0)), Some(Rect::new(0.0, 5.0, 39.0, 8.0)));
    c.push_opacity(0.5);
    assert!(a.changed_area(&c).unwrap().width > 1e6);
}

/// A box, or a group of others.
#[derive(Clone, PartialEq, Debug)]
enum Node {
    Fill([u8; 4], u8),
    Group(u8, [u8; 4], Vec<Node>),
}

/// Random trees, the same in every run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % sides
    }

    fn rect(&mut self) -> [u8; 4] {
        [self.roll(50) as u8, self.roll(50) as u8, 1 + self.roll(14) as u8, 1 + self.roll(14) as u8]
    }

    fn nodes(&mut self, depth: u32) -> Vec<Node> {
        (0..1 + self.roll(4)).map(|_| self.node(depth)).collect()
    }

    fn node(&mut self, depth: u32) -> Node {
        if depth == 0 || self.roll(2) == 0 {
            return Node::Fill(self.rect(), self.roll(4) as u8);
        }
        Node::Group(self.roll(5) as u8, self.rect(), self.nodes(depth - 1))
    }

    /// Changes, adds or removes something somewhere.
    fn change(&mut self, nodes: &mut Vec<Node>, depth: u32) {
        let at = self.roll(nodes.len() as u64 + 1) as usize;
        match (self.roll(5), nodes.get_mut(at)) {
            (0, _) | (_, None) => nodes.insert(at, self.node(depth)),
            (1, _) => drop(nodes.remove(at)),
            (2, Some(Node::Group(_, rect, _)) | Some(Node::Fill(rect, _))) => *rect = self.rect(),
            (_, Some(Node::Group(_, _, inner))) => self.change(inner, depth.saturating_sub(1)),
            (_, Some(Node::Fill(_, color))) => *color = (*color + 1) % 4,
        }
    }
}

fn draw(nodes: &[Node], l: &mut DisplayList) {
    let rect = |r: &[u8; 4]| Rect::new(r[0].into(), r[1].into(), r[2].into(), r[3].into());
    for n in nodes {
        match n {
            Node::Fill(r, color) => {
                l.fill_rect(rect(r), [RED, BLUE, Color::BLACK, Color::rgb(0, 200, 90)][usize::from(*color)]);
            }
            Node::Group(kind, r, inner) => {
                let wide = Rect::new(r[0].into(), r[1].into(), 40.0, 40.0);
                match kind {
                    0 => l.push_clip_rect(wide),
                    1 => l.push_clip_rounded_rect(wide, CornerRadii::uniform(6.0)),
                    2 => l.push_opacity(f32::from(r[2]) / 16.0),
                    3 => l.push_filter(&[Filter::Blur(f32::from(r[2] % 3))]),
                    _ => l.push_transform(Affine::translate(f32::from(r[2]) - 7.0, f32::from(r[3]) - 7.0)),
                }
                draw(inner, l);
                match kind {
                    0 | 1 => l.pop_clip(),
                    2 | 3 => l.pop_layer(),
                    _ => l.pop_transform(),
                }
            }
        }
    }
}

#[test]
fn nothing_changes_outside_of_the_changed_area() {
    let images = ImageStore::default();
    let mut dice = Dice(20);
    let list = |nodes: &[Node]| {
        let mut l = DisplayList::new();
        draw(nodes, &mut l);
        l
    };
    let mut parts = 0;
    for round in 0..3000 {
        let old = dice.nodes(3);
        let mut new = old.clone();
        for _ in 0..1 + dice.roll(2) {
            dice.change(&mut new, 3);
        }
        let (a, b) = (list(&old), list(&new));
        let area = a.changed_area(&b);
        assert!(area.is_none_or(|r| r.width < 1e6), "{round}: {old:?} {new:?}");
        assert_eq!(b.changed_area(&a), area, "{round}");
        parts += usize::from(area.is_some_and(|r| r.width < 40.0));
        let (p, q) = (paint(&a, &images, 72, 72, 1.0), paint(&b, &images, 72, 72, 1.0));
        for (x, y) in (0..72).flat_map(|y| (0..72).map(move |x| (x, y))) {
            // A pixel more on each side for smooth edges, as in the window.
            let (fx, fy) = (x as f32, y as f32);
            let inside = area.is_some_and(|r| {
                fx + 1.0 > r.x - 1.0 && fx < r.right() + 1.0 && fy + 1.0 > r.y - 1.0 && fy < r.bottom() + 1.0
            });
            assert!(inside || px(&p, x, y) == px(&q, x, y), "{round}: {x},{y} {area:?}\n{old:?}\n{new:?}");
        }
    }
    assert!(parts > 1000, "{parts}");
}
