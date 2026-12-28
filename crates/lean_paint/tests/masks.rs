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
fn masked_backdrop_samples_only_below_its_own_groups() {
    let images = ImageStore::default();
    let area = Rect::new(0.0, 0.0, 100.0, 20.0);
    let mask = MaskImage::Image(halves(&images, [255, 0]), Sampling::Pixelated);
    let mut list = DisplayList::new();
    list.fill_rect(area, BLUE);
    list.push_opacity(0.5);
    list.fill_rect(area, RED);
    list.push_opacity(0.5);
    list.push_mask(mask, area, once(area), MaskMode::Alpha);
    list.group_backdrop(area, CornerRadii::ZERO, 1.0, &[Filter::Invert(1.0)], 2);
    list.pop_mask();
    list.pop_layer();
    list.pop_layer();
    let p = paint(&list, &images, 100, 20, 1.0);
    // Invert red to cyan at half opacity, then composite over blue.
    near(&p, 25, 10, [64, 64, 191, 255]);
    near(&p, 75, 10, [128, 0, 127, 255]);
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

/// Random lists, the same in every run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % sides
    }

    fn rect(&mut self) -> [u8; 4] {
        [self.roll(50) as u8, self.roll(50) as u8, 1 + self.roll(14) as u8, 1 + self.roll(14) as u8]
    }
}

/// One call of a [`DisplayList`]. Lists of these can also be wrong.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Op {
    Fill([u8; 4], u8),
    Round([u8; 4], u8),
    Backdrop([u8; 4], u8),
    Clip([u8; 4]),
    RoundClip([u8; 4]),
    PathClip([u8; 4]),
    Opacity(u8),
    Blur(u8),
    Shadow([u8; 4]),
    Blend(u8),
    Mask([u8; 4]),
    Move([u8; 4]),
    Scale([u8; 4]),
    Turn([u8; 4]),
    PopClip,
    PopLayer,
    PopTransform,
}

impl Op {
    fn drawing(dice: &mut Dice) -> Self {
        let (rect, color) = (dice.rect(), dice.roll(4) as u8);
        match dice.roll(8) {
            0 => Self::Backdrop(rect, color),
            1 | 2 => Self::Round(rect, color),
            _ => Self::Fill(rect, color),
        }
    }

    fn opening(dice: &mut Dice) -> Self {
        let (rect, number) = (dice.rect(), dice.roll(16) as u8);
        match dice.roll(11) {
            0 => Self::Clip(rect),
            1 => Self::RoundClip(rect),
            2 => Self::PathClip(rect),
            3 => Self::Opacity(number),
            4 => Self::Blur(number % 4),
            5 => Self::Shadow(rect),
            6 => Self::Blend(number),
            7 => Self::Mask(rect),
            8 => Self::Move(rect),
            9 => Self::Scale(rect),
            _ => Self::Turn(rect),
        }
    }

    /// What ends it.
    fn end(self) -> Option<Self> {
        match self {
            Self::Clip(_) | Self::RoundClip(_) | Self::PathClip(_) => Some(Self::PopClip),
            Self::Opacity(_) | Self::Blur(_) | Self::Shadow(_) | Self::Blend(_) | Self::Mask(_) => Some(Self::PopLayer),
            Self::Move(_) | Self::Scale(_) | Self::Turn(_) => Some(Self::PopTransform),
            _ => None,
        }
    }

    fn call(self, l: &mut DisplayList) {
        let rect = |r: [u8; 4]| Rect::new(r[0].into(), r[1].into(), r[2].into(), r[3].into());
        let wide = |r: [u8; 4]| Rect::new(r[0].into(), r[1].into(), 34.0, 34.0);
        let color = |c: u8| [RED, BLUE, Color::rgba(0, 0, 0, 128), Color::rgb(0, 200, 90)][usize::from(c)];
        match self {
            Self::Fill(r, c) => l.fill_rect(rect(r), color(c)),
            Self::Round(r, c) => l.fill_rounded_rect(rect(r), CornerRadii::uniform(3.0), color(c)),
            Self::Backdrop(r, c) => {
                let filters = [[Filter::Blur(2.0)], [Filter::Invert(1.0)]][usize::from(c % 2)];
                l.backdrop(rect(r), CornerRadii::uniform(2.0), 1.0, &filters);
            }
            Self::Clip(r) => l.push_clip_rect(wide(r)),
            Self::RoundClip(r) => l.push_clip_rounded_rect(wide(r), CornerRadii::uniform(6.0)),
            Self::PathClip(r) => {
                let (r, w) = (rect(r), wide(r));
                let corners = [Point::new(r.x, r.y), Point::new(w.right(), r.bottom()), Point::new(r.x, w.bottom())];
                l.push_clip_path(ClipPath::polygon(&corners, false));
            }
            Self::Opacity(n) => l.push_opacity(f32::from(n) / 15.0),
            Self::Blur(n) => l.push_filter(&[Filter::Blur(f32::from(n))]),
            Self::Shadow(r) => l.push_filter(&[Filter::DropShadow {
                offset: Point::new(f32::from(r[0] % 13) - 6.0, f32::from(r[1] % 13) - 6.0),
                sigma: f32::from(r[2] % 3),
                color: Color::BLACK,
            }]),
            Self::Blend(n) => l.push_blend([BlendMode::Normal, BlendMode::Multiply, BlendMode::Screen][usize::from(n % 3)]),
            Self::Mask(r) => {
                let stops = [stop(0.0, Color::BLACK), stop(1.0, Color::rgba(0, 0, 0, 0))];
                let (start, end) = linear_gradient_line(wide(r), 90.0);
                let kind = GradientKind::Linear { start, end };
                let image = MaskImage::Gradient { kind, repeating: false, stops: &stops };
                l.push_mask(image, wide(r), once(wide(r)), MaskMode::Alpha);
            }
            Self::Move(r) => l.push_transform(Affine::translate(f32::from(r[2]) - 7.0, f32::from(r[3]) - 7.0)),
            Self::Scale(r) => l.push_transform(Affine::scale(f32::from(r[2]) / 7.0, f32::from(r[3]) / 7.0)),
            Self::Turn(r) => {
                let (sin, cos) = f32::from(r[2]).sin_cos();
                let (x, y) = (f32::from(r[0]), f32::from(r[1]));
                let turn = Affine { a: cos, b: sin, c: -sin, d: cos, e: 0.0, f: 0.0 };
                l.push_transform(Affine::translate(x, y).concat(&turn).concat(&Affine::translate(-x, -y)));
            }
            Self::PopClip => l.pop_clip(),
            Self::PopLayer => l.pop_layer(),
            Self::PopTransform => l.pop_transform(),
        }
    }
}

impl Dice {
    /// Well nested ones.
    fn ops(&mut self, depth: u32, out: &mut Vec<Op>) {
        for _ in 0..1 + self.roll(4) {
            if depth == 0 || self.roll(2) == 0 {
                out.push(Op::drawing(self));
                continue;
            }
            let open = Op::opening(self);
            out.push(open);
            self.ops(depth - 1, out);
            out.extend(open.end());
        }
    }

    /// Makes another list. Unless `crossed`, all stays well nested.
    fn change_ops(&mut self, ops: &mut Vec<Op>, crossed: bool) {
        let at = self.roll(ops.len() as u64 + 1) as usize;
        let old = ops.get(at).copied();
        let ends = |op: Op| matches!(op, Op::PopClip | Op::PopLayer | Op::PopTransform);
        match (self.roll(6), old) {
            (0, _) if crossed => {
                let op = Op::opening(self);
                let ops_now = [op, op.end().unwrap_or(op)];
                ops.insert(at, ops_now[self.roll(2) as usize]);
            }
            (1, Some(_)) if crossed => drop(ops.remove(at)),
            (2, Some(op)) if op.end().is_none() && !ends(op) => drop(ops.remove(at)),
            (3, _) | (_, None) => {
                let mut more = Vec::new();
                self.ops(2, &mut more);
                ops.splice(at..at, more);
            }
            (_, Some(op)) if op.end().is_some() => {
                // One of the same kind, with other numbers.
                let other = std::iter::repeat_with(|| Op::opening(self)).find(|o| o.end() == op.end());
                ops[at] = other.unwrap_or(op);
            }
            (_, Some(op)) if !ends(op) => ops[at] = Op::drawing(self),
            _ => ops.insert(at, Op::drawing(self)),
        }
    }
}

/// Paints a change twice: all of the new picture, and only the changed area
/// of it over the old one. Returns that area.
#[track_caller]
fn paint_change(old: &[Op], new: &[Op], scale: f32) -> Option<Rect> {
    const SIZE: u32 = 72;
    let images = ImageStore::default();
    let fonts = FontContext::without_system_fonts(FontBudget::default());
    let list = |ops: &[Op]| {
        let mut l = DisplayList::new();
        ops.iter().for_each(|o| o.call(&mut l));
        l
    };
    let (a, b) = (list(old), list(new));
    let area = a.changed_area(&b);
    // The same in both directions, but for rounding.
    let edges = |r: Rect| [r.x, r.y, r.right(), r.bottom()];
    let alike = match (area, b.changed_area(&a)) {
        (Some(r), Some(s)) => edges(r).iter().zip(edges(s)).all(|(x, y)| (x - y).abs() < 0.01),
        (r, s) => r == s,
    };
    assert!(alike, "{old:?}\n{new:?}");
    let all = |l: &DisplayList| render(l, &images, &fonts, SIZE, SIZE, scale, Color::WHITE).unwrap();
    let (mut shown, want) = (all(&a), all(&b));
    if let Some(r) = area {
        // A pixel more on each side for smooth edges, as in the window.
        let low = |v: f32| (v * scale - 1.0).floor().clamp(0.0, SIZE as f32) as u32;
        let high = |v: f32| (v * scale + 1.0).ceil().clamp(0.0, SIZE as f32) as u32;
        let (x, y) = (low(r.x), low(r.y));
        let (width, height) = (high(r.right()).saturating_sub(x), high(r.bottom()).saturating_sub(y));
        if width > 0 && height > 0 {
            let region = DeviceRect { x: x as i32, y: y as i32, width, height };
            let part = render_region(&b, &images, &fonts, scale, Color::WHITE, region).unwrap();
            for (row, line) in part.data().chunks_exact(width as usize * 4).enumerate() {
                let to = ((y as usize + row) * SIZE as usize + x as usize) * 4;
                shown.data_mut()[to..to + line.len()].copy_from_slice(line);
            }
        }
    }
    // A group of one box is painted without a surface, which rounds once less.
    let wrong = shown.data().iter().zip(want.data()).position(|(s, w)| s.abs_diff(*w) > 1);
    if let Some(i) = wrong {
        let (x, y) = (i as u32 / 4 % SIZE, i as u32 / 4 / SIZE);
        let (is, want) = (px(&shown, x, y), px(&want, x, y));
        panic!("{x},{y} at {scale} is {is:?}, not {want:?}; {area:?}\n{old:?}\n{new:?}");
    }
    area
}

fn random_changes(seed: u64, rounds: usize, crossed: bool) {
    let mut dice = Dice(seed);
    let mut parts = 0;
    for _ in 0..rounds {
        let mut old = Vec::new();
        dice.ops(3, &mut old);
        if crossed {
            for _ in 0..1 + dice.roll(4) {
                let (i, j) = (dice.roll(old.len() as u64), dice.roll(old.len() as u64));
                old.swap(i as usize, j as usize);
            }
        }
        let mut new = old.clone();
        for _ in 0..1 + dice.roll(2) {
            dice.change_ops(&mut new, crossed);
        }
        let area = paint_change(&old, &new, 1.0 + dice.roll(2) as f32);
        assert!(crossed || area.is_none_or(|r| r.width < 1e6), "{old:?}\n{new:?}");
        parts += usize::from(area.is_some_and(|r| r.width < 30.0));
    }
    assert!(crossed || parts > rounds / 8, "{parts}");
}

#[test]
fn a_change_can_be_painted_alone() {
    random_changes(1, 4000, false);
}

#[test]
fn a_change_in_crossed_ranges_can_be_painted_alone() {
    random_changes(2, 4000, true);
    // The clip ends before the transform that starts in it.
    let list = |x| [Op::Clip([0, 0, 1, 1]), Op::Move([0, 0, x, 7]), Op::PopClip, Op::Fill([9, 9, 9, 9], 0), Op::PopTransform];
    assert!(paint_change(&list(7), &list(14), 1.0).is_some_and(|r| r.width > 1e6));
}

/// Cases that once were wrong.
#[test]
fn groups_and_filters_do_not_depend_on_the_rest() {
    let around = |open: &[Op], inner: &[Op]| -> Vec<Op> {
        let ends = open.iter().rev().filter_map(|o| o.end());
        open.iter().chain(inner).copied().chain(ends).collect()
    };
    let one = Op::Fill([26, 26, 10, 10], 1);
    let blurred = [Op::Blur(3), one, Op::PopLayer];
    let black = Op::Fill([26, 26, 10, 10], 2);
    let far = Op::Fill([2, 2, 3, 3], 0);
    for (open, inner) in [
        // The blur goes on outside of the box.
        (vec![Op::Opacity(13)], &blurred[..]),
        (vec![Op::Blend(1)], &blurred),
        // What a group with one box in it shows of the page below.
        (vec![Op::Opacity(13)], &[Op::Backdrop([20, 20, 20, 20], 1)]),
        (vec![Op::Opacity(13), Op::Blend(2)], &[black]),
        // Shadows further away than either offset, and than the mean scale.
        (vec![Op::Turn([20, 20, 4, 0]), Op::Shadow([12, 12, 0, 0])], &[one]),
        (vec![Op::Scale([0, 0, 3, 14]), Op::Shadow([6, 12, 0, 0])], &[one]),
    ] {
        let below = Op::Fill([10, 10, 30, 30], 3);
        let old: Vec<Op> = [below].into_iter().chain(around(&open, inner)).collect();
        let more: Vec<Op> = inner.iter().copied().chain([far]).collect();
        let new: Vec<Op> = [below].into_iter().chain(around(&open, &more)).collect();
        for scale in [1.0, 2.0] {
            paint_change(&old, &new, scale);
        }
    }
}
