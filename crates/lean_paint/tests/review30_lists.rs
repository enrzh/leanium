//! Review of `changed_area` and of painting in parts, with all kinds of
//! commands, nested lists and pictures. `REVIEW30_ROUNDS` sets how many lists.

use lean_paint::*;
use std::sync::Arc;

const SIZE: u32 = 80;

struct Dice(u64);
impl Dice {
    fn roll(&mut self, sides: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) % u64::from(sides)) as u32
    }
    /// Also places that are not whole pixels.
    fn part(&mut self, most: u32) -> f32 {
        self.roll(most) as f32 + [0.0, 0.0, 0.25, 0.5, 0.7][self.roll(5) as usize]
    }
}

#[derive(Clone, PartialEq, Debug)]
enum Op {
    Fill(Rect, Color),
    Round(Rect, f32, Color),
    Border(Rect, f32, f32, Color),
    Shadow(Rect, Point, f32, f32, Color, bool),
    Gradient(Rect, f32),
    Image(Rect, usize),
    Tiled(Rect, Rect, usize),
    Backdrop(Rect, f32, Vec<Filter>),
    /// A list with its clip and its origin.
    List(Rect, Point, Vec<Op>),
    Clip(Rect, Vec<Op>),
    RoundClip(Rect, f32, Vec<Op>),
    PathClip(Rect, Vec<Op>),
    Opacity(f32, Vec<Op>),
    Filter(Vec<Filter>, Vec<Op>),
    Blend(BlendMode, Vec<Op>),
    Mask(Rect, Vec<Op>),
    Transform(Affine, Vec<Op>),
}

fn rect(d: &mut Dice, most: u32) -> Rect {
    // Half of them close together, so that much is on top of each other.
    let places = [64, 24][d.roll(2) as usize];
    Rect::new(d.part(places), d.part(places), 0.5 + d.part(most), 0.5 + d.part(most))
}

fn color(d: &mut Dice) -> Color {
    let v = |d: &mut Dice| d.roll(256) as u8;
    let a = [255, 255, 128, 40][d.roll(4) as usize];
    Color::rgba(v(d), v(d), v(d), a)
}

fn filters(d: &mut Dice) -> Vec<Filter> {
    (0..1 + d.roll(2))
        .map(|_| match d.roll(6) {
            0..3 => Filter::Blur(d.part(4)),
            3 => Filter::DropShadow { offset: Point::new(d.part(20) - 10.0, d.part(20) - 10.0), sigma: d.part(3), color: color(d) },
            4 => Filter::Invert(1.0),
            _ => Filter::Opacity(0.6),
        })
        .collect()
}

fn leaf(d: &mut Dice) -> Op {
    match d.roll(12) {
        0..3 => Op::Fill(rect(d, 16), color(d)),
        3 => Op::Round(rect(d, 16), d.part(8), color(d)),
        4 => Op::Border(rect(d, 20), d.part(6), d.part(3) + 0.3, color(d)),
        5 | 6 => {
            let offset = Point::new(d.part(12) - 6.0, d.part(12) - 6.0);
            Op::Shadow(rect(d, 16), offset, d.part(8), d.part(5) - 2.0, color(d), d.roll(2) == 0)
        }
        7 => Op::Gradient(rect(d, 20), d.roll(360) as f32),
        8 => Op::Image(rect(d, 20), d.roll(3) as usize),
        9 => Op::Tiled(rect(d, 24), rect(d, 6), d.roll(3) as usize),
        _ => Op::Backdrop(rect(d, 24), d.part(6), filters(d)),
    }
}

fn ops(d: &mut Dice, depth: u32) -> Vec<Op> {
    let n = 1 + d.roll(3);
    (0..n).map(|_| op(d, depth)).collect()
}

fn op(d: &mut Dice, depth: u32) -> Op {
    if depth == 0 || d.roll(2) == 0 {
        return leaf(d);
    }
    let inner = ops(d, depth - 1);
    match d.roll(9) {
        0 => Op::List(rect(d, 50), Point::new(d.part(30) - 15.0, d.part(30) - 15.0), inner),
        1 => Op::Clip(rect(d, 50), inner),
        2 => Op::RoundClip(rect(d, 50), d.part(9), inner),
        3 => Op::PathClip(rect(d, 50), inner),
        4 => Op::Opacity(d.roll(11) as f32 / 10.0, inner),
        5 => Op::Filter(filters(d), inner),
        6 => Op::Blend([BlendMode::Multiply, BlendMode::Screen, BlendMode::Normal][d.roll(3) as usize], inner),
        7 => Op::Mask(rect(d, 50), inner),
        _ => {
            let (x, y) = (d.part(20) - 10.0, d.part(20) - 10.0);
            let t = match d.roll(3) {
                0 => Affine::translate(x, y),
                1 => Affine::scale(0.4 + d.part(2), 0.4 + d.part(2)),
                _ => {
                    let (sin, cos) = (d.roll(628) as f32 / 100.0).sin_cos();
                    let k = 0.5 + d.part(1);
                    let turn = Affine { a: cos * k, b: sin * k, c: -sin * k, d: cos * k, e: 0.0, f: 0.0 };
                    Affine::translate(40.0, 40.0).concat(&turn).concat(&Affine::translate(-40.0, -40.0))
                }
            };
            Op::Transform(t, inner)
        }
    }
}

/// Changes one command somewhere.
fn change(d: &mut Dice, all: &mut Vec<Op>) {
    let at = d.roll(all.len() as u32 + 1) as usize;
    let inner = all.get_mut(at).and_then(|o| match o {
        Op::List(.., v) | Op::Clip(_, v) | Op::RoundClip(.., v) | Op::PathClip(_, v) | Op::Opacity(_, v) => Some(v),
        Op::Filter(_, v) | Op::Blend(_, v) | Op::Mask(_, v) | Op::Transform(_, v) => Some(v),
        _ => None,
    });
    if let Some(v) = inner.filter(|_| d.roll(4) > 0) {
        return change(d, v);
    }
    match d.roll(4) {
        0 if at < all.len() => drop(all.remove(at)),
        1 if at < all.len() => all[at] = op(d, 1),
        2 if at < all.len() => {
            // The scroll position of a list, or something around the same.
            match &mut all[at] {
                Op::List(_, origin, _) => origin.y += 3.0,
                Op::Clip(r, _) | Op::Mask(r, _) => r.x += 2.0,
                Op::Opacity(o, _) => *o = 1.0 - *o,
                Op::Transform(t, _) => t.e += 1.5,
                other => *other = op(d, 1),
            }
        }
        _ => all.insert(at, op(d, 1)),
    }
}

struct Pictures {
    store: ImageStore,
    ids: Vec<ImageId>,
    fonts: FontContext,
}

fn pictures() -> Pictures {
    let store = ImageStore::default();
    let ids = [(4u32, 4u32), (30, 20), (64, 64)].map(|(w, h)| {
        let px: Vec<u8> = (0..w * h).flat_map(|i| [(i * 37) as u8, (i / w * 23) as u8, (i % w * 9) as u8, 255]).collect();
        store.add_rgba(w, h, px).unwrap()
    });
    Pictures { store, ids: ids.to_vec(), fonts: FontContext::without_system_fonts(FontBudget::default()) }
}

fn record(l: &mut DisplayList, all: &[Op], p: &Pictures) {
    let linear = |r: Rect, angle: f32| {
        let (start, end) = linear_gradient_line(r, angle);
        GradientKind::Linear { start, end }
    };
    let once = |tile| Tiling { tile, repeat_x: false, repeat_y: false, spacing: Point::default() };
    let stops = |a: Color, b: Color| [GradientStop { offset: 0.0, color: a }, GradientStop { offset: 1.0, color: b }];
    for op in all {
        match op {
            Op::Fill(r, c) => l.fill_rect(*r, *c),
            Op::Round(r, k, c) => l.fill_rounded_rect(*r, CornerRadii::uniform(*k), *c),
            Op::Border(r, k, w, c) => {
                let side = BorderSide { width: *w, color: *c, style: LineStyle::Solid };
                l.border(Border { rect: *r, radii: CornerRadii::uniform(*k), sides: [side; 4] });
            }
            Op::Shadow(r, offset, blur, spread, color, inset) => {
                let s = BoxShadow { rect: *r, radii: CornerRadii::uniform(2.0), offset: *offset, blur: *blur, spread: *spread, color: *color };
                if *inset { l.inset_box_shadow(s) } else { l.box_shadow(s) }
            }
            Op::Gradient(r, angle) => l.gradient(*r, linear(*r, *angle), false, &stops(Color::BLACK, Color::rgb(255, 200, 0))),
            Op::Image(r, i) => l.image(p.ids[*i], *r, None, Sampling::Smooth),
            Op::Tiled(area, tile, i) => {
                let tile = Rect::new(area.x, area.y, tile.width, tile.height);
                l.tiled_image(p.ids[*i], *area, Tiling { tile, repeat_x: true, repeat_y: true, spacing: Point::default() }, Sampling::Smooth);
            }
            Op::Backdrop(r, k, f) => l.backdrop(*r, CornerRadii::uniform(*k), 1.0, f),
            Op::List(clip, origin, inner) => {
                let mut n = DisplayList::new();
                record(&mut n, inner, p);
                n.shrink_to_fit();
                let assets = RasterAssets::new(&n, &p.fonts, &p.store);
                l.nested_list(NestedList { list: Arc::new(n), assets, clip: *clip, origin: *origin });
            }
            Op::Clip(r, inner) => {
                l.push_clip_rect(*r);
                record(l, inner, p);
                l.pop_clip();
            }
            Op::RoundClip(r, k, inner) => {
                l.push_clip_rounded_rect(*r, CornerRadii::uniform(*k));
                record(l, inner, p);
                l.pop_clip();
            }
            Op::PathClip(r, inner) => {
                let corners = [Point::new(r.x, r.y), Point::new(r.right(), r.y + 3.0), Point::new(r.x + 5.0, r.bottom())];
                l.push_clip_path(ClipPath::polygon(&corners, false));
                record(l, inner, p);
                l.pop_clip();
            }
            Op::Opacity(o, inner) => {
                l.push_opacity(*o);
                record(l, inner, p);
                l.pop_layer();
            }
            Op::Filter(f, inner) => {
                l.push_filter(f);
                record(l, inner, p);
                l.pop_layer();
            }
            Op::Blend(m, inner) => {
                l.push_blend(*m);
                record(l, inner, p);
                l.pop_layer();
            }
            Op::Mask(r, inner) => {
                let s = stops(Color::BLACK, Color::rgba(0, 0, 0, 0));
                l.push_mask(MaskImage::Gradient { kind: linear(*r, 90.0), repeating: false, stops: &s }, *r, once(*r), MaskMode::Alpha);
                record(l, inner, p);
                l.pop_layer();
            }
            Op::Transform(t, inner) => {
                l.push_transform(*t);
                record(l, inner, p);
                l.pop_transform();
            }
        }
    }
}

fn list(all: &[Op], p: &Pictures) -> DisplayList {
    let mut l = DisplayList::new();
    record(&mut l, all, p);
    l.shrink_to_fit();
    l
}

fn region(l: &DisplayList, p: &Pictures, scale: f32, at: DeviceRect) -> Vec<u8> {
    render_region(l, &p.store, &p.fonts, scale, Color::WHITE, at).unwrap().data().to_vec()
}

const ALL: DeviceRect = DeviceRect { x: 0, y: 0, width: SIZE, height: SIZE };

/// Paints the new list as the window does: only tiles that the changed area
/// touches, with one more pixel. Returns the largest difference and its place.
fn repaint(old: &[Op], new: &[Op], p: &Pictures, scale: f32, tile: u32) -> (u8, (u32, u32), Option<Rect>) {
    let (a, b) = (list(old, p), list(new, p));
    let area = b.changed_area(&a);
    let (mut shown, want) = (region(&a, p, scale, ALL), region(&b, p, scale, ALL));
    if let Some(r) = area {
        for (ty, tx) in (0..SIZE).step_by(tile as usize).flat_map(|y| (0..SIZE).step_by(tile as usize).map(move |x| (y, x))) {
            let edge = |v: f32| f64::from(v) * f64::from(scale);
            let (w, h) = (tile.min(SIZE - tx), tile.min(SIZE - ty));
            let touched = edge(r.x) - 1.0 < f64::from(tx + w)
                && edge(r.right()) + 1.0 > f64::from(tx)
                && edge(r.y) - 1.0 < f64::from(ty + h)
                && edge(r.bottom()) + 1.0 > f64::from(ty);
            if !touched {
                continue;
            }
            // From the whole picture, so that only the area is on trial.
            for y in ty..ty + h {
                let at = ((y * SIZE + tx) * 4) as usize;
                shown[at..][..w as usize * 4].copy_from_slice(&want[at..][..w as usize * 4]);
            }
        }
    }
    let (i, off) = shown.iter().zip(&want).map(|(s, w)| s.abs_diff(*w)).enumerate().max_by_key(|d| d.1).unwrap();
    (off, (i as u32 / 4 % SIZE, i as u32 / 4 / SIZE), area)
}

/// The same with the tiles that `changed_parts` names.
fn repaint_parts(old: &[Op], new: &[Op], p: &Pictures, scale: f32, tile: u32) -> (u8, (u32, u32)) {
    let (a, b) = (list(old, p), list(new, p));
    let (mut shown, want) = (region(&a, p, scale, ALL), region(&b, p, scale, ALL));
    let tiles: Vec<(u32, u32)> = (0..SIZE).step_by(tile as usize).flat_map(|y| (0..SIZE).step_by(tile as usize).map(move |x| (x, y))).collect();
    let part = |&(x, y): &(u32, u32)| {
        let side = tile as f32 + 2.0;
        Rect::new((x as f32 - 1.0) / scale, (y as f32 - 1.0) / scale, side / scale, side / scale)
    };
    let changed = b.changed_parts(&a, &tiles.iter().map(part).collect::<Vec<_>>());
    for ((x, y), _) in tiles.iter().zip(changed).filter(|t| t.1) {
        for y in *y..(y + tile).min(SIZE) {
            let at = ((y * SIZE + x) * 4) as usize;
            let len = tile.min(SIZE - x) as usize * 4;
            shown[at..][..len].copy_from_slice(&want[at..][..len]);
        }
    }
    let (i, off) = shown.iter().zip(&want).map(|(s, w)| s.abs_diff(*w)).enumerate().max_by_key(|d| d.1).unwrap();
    (off, (i as u32 / 4 % SIZE, i as u32 / 4 / SIZE))
}

fn rounds(small: u64) -> u64 {
    std::env::var("REVIEW30_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(small)
}

fn has(all: &[Op], what: &dyn Fn(&Op) -> bool) -> bool {
    all.iter().any(|o| {
        what(o)
            || match o {
                Op::List(.., v) | Op::Clip(_, v) | Op::RoundClip(.., v) | Op::PathClip(_, v) | Op::Opacity(_, v) => has(v, what),
                Op::Filter(_, v) | Op::Blend(_, v) | Op::Mask(_, v) | Op::Transform(_, v) => has(v, what),
                _ => false,
            }
    })
}

/// Counts the changes after which old pixels stay, and shows the shortest.
fn stale(seed: u64, n: u64, use_it: &dyn Fn(&[Op], &[Op]) -> bool) -> usize {
    let p = pictures();
    let (mut bad, mut worst, mut tried) = (0, String::new(), 0);
    for i in 0..n {
        let mut d = Dice(seed ^ (i + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let old = ops(&mut d, 3);
        let mut new = old.clone();
        change(&mut d, &mut new);
        if new.is_empty() || !use_it(&old, &new) {
            continue;
        }
        tried += 1;
        let scale = [1.0, 1.25, 2.0, 0.5][d.roll(4) as usize];
        let (off, at, area) = repaint(&old, &new, &p, scale, [8, 1, 32][d.roll(3) as usize]);
        let parts = repaint_parts(&old, &new, &p, scale, [10, 16, 32][d.roll(3) as usize]);
        let (off, at) = if parts.0 > off { parts } else { (off, at) };
        if off > 2 {
            bad += 1;
            let text = format!("{i}: {off} at {at:?}, scale {scale}, {area:?}\n  {old:?}\n  {new:?}");
            if worst.is_empty() || text.len() < worst.len() {
                worst = text;
            }
        }
    }
    println!("{bad} of {tried} leave old pixels\n{worst}");
    bad
}

fn nested_backdrop(all: &[Op]) -> bool {
    has(all, &|o| matches!(o, Op::List(.., v) if has(v, &|o| matches!(o, Op::Backdrop(..)))))
}
fn picture(all: &[Op]) -> bool {
    has(all, &|o| matches!(o, Op::Image(..) | Op::Tiled(..)))
}

#[test]
fn no_old_pixels_stay() {
    assert_eq!(stale(1, rounds(3000), &|a, b| ![a, b].iter().any(|l| nested_backdrop(l) || picture(l))), 0);
}

#[test]
fn no_old_pixels_stay_with_pictures() {
    assert_eq!(stale(2, rounds(3000), &|a, b| ![a, b].iter().any(|l| nested_backdrop(l)) && (picture(a) || picture(b))), 0);
}

#[test]
fn no_old_pixels_stay_with_backdrops_in_nested_lists() {
    assert_eq!(stale(3, rounds(3000), &|a, b| nested_backdrop(a) || nested_backdrop(b)), 0);
}

/// Tiles together are the whole picture.
#[test]
fn tiles_fit_together() {
    seams(99, 0..rounds(2000), &|d| ops(d, 3));
}

/// Up to four blurred boxes on top of each other, over tile borders, some of
/// them in groups, lists and transforms, with sharp things in between.
#[test]
fn tiles_fit_together_under_chains_of_backdrops() {
    // Three that did not fit once, and some more.
    seams(5, [411, 900, 1411].into_iter().chain(0..rounds(150)), &|d| {
        let mut all = Vec::new();
        for _ in 0..2 + d.roll(3) {
            for _ in 0..1 + d.roll(3) {
                all.push(Op::Fill(rect(d, 30), color(d)));
            }
            let place = Rect::new(d.part(20), d.part(20), 30.0 + d.part(30), 30.0 + d.part(30));
            let glass = Op::Backdrop(place, d.part(6), vec![Filter::Blur(1.0 + d.part(5))]);
            let whole = Rect::new(0.0, 0.0, 80.0, 80.0);
            all.push(match d.roll(8) {
                0 => Op::List(whole, Point::new(0.0, 0.0), vec![glass]),
                1 => Op::Transform(Affine::scale(1.3, 0.8), vec![glass]),
                2 => Op::Opacity(0.8, vec![Op::Fill(rect(d, 40), color(d)), glass]),
                3 => Op::Filter(vec![Filter::Blur(2.0)], vec![Op::Fill(rect(d, 40), color(d)), glass]),
                4 => Op::Clip(rect(d, 60), vec![glass]),
                _ => glass,
            });
        }
        all
    });
}

fn seams(seed: u64, which: impl Iterator<Item = u64>, make: &dyn Fn(&mut Dice) -> Vec<Op>) {
    let p = pictures();
    let (mut bad, mut worst) = (0, String::new());
    for i in which {
        let mut d = Dice(seed ^ (i + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let all = make(&mut d);
        let l = list(&all, &p);
        let scale = [1.0, 1.25, 2.0, 0.5][d.roll(4) as usize];
        let whole = region(&l, &p, scale, ALL);
        let tile = [16u32, 40][d.roll(2) as usize];
        let mut off = 0;
        for (ty, tx) in (0..SIZE).step_by(tile as usize).flat_map(|y| (0..SIZE).step_by(tile as usize).map(move |x| (y, x))) {
            let part = region(&l, &p, scale, DeviceRect { x: tx as i32, y: ty as i32, width: tile, height: tile });
            for (y, line) in part.chunks_exact(tile as usize * 4).enumerate() {
                let at = (((ty + y as u32) * SIZE + tx) * 4) as usize;
                off = line.iter().zip(&whole[at..]).map(|(a, b)| a.abs_diff(*b)).max().unwrap().max(off);
            }
        }
        if off > 3 {
            bad += 1;
            let text = format!("{i}: {off}, tile {tile}, scale {scale}\n  {all:?}");
            if worst.is_empty() || text.len() < worst.len() {
                worst = text;
            }
        }
    }
    println!("{bad} have seams\n{worst}");
    assert_eq!(bad, 0);
}

/// Pixels that a filter in a nested list takes from a box outside of it.
#[test]
fn a_nested_backdrop_spreads_what_changes_below_it() {
    let p = pictures();
    let all = |c| {
        let glass = Op::Backdrop(Rect::new(10.0, 10.0, 50.0, 50.0), 0.0, vec![Filter::Blur(4.0)]);
        vec![
            Op::Fill(Rect::new(30.0, 30.0, 8.0, 8.0), c),
            Op::List(Rect::new(0.0, 0.0, 80.0, 80.0), Point::new(0.0, 0.0), vec![glass]),
        ]
    };
    let (off, at, area) = repaint(&all(Color::BLACK), &all(Color::rgb(255, 0, 0)), &p, 1.0, 1);
    assert!(off <= 2, "{off} at {at:?}, {area:?}");
}

/// The same picture drawn a second time, larger, somewhere else.
#[test]
fn a_larger_copy_changes_the_small_picture() {
    let p = pictures();
    let small = Op::Image(Rect::new(2.0, 2.0, 9.0, 9.0), 2);
    let large = Op::Image(Rect::new(16.0, 16.0, 60.0, 60.0), 2);
    let (off, at, area) = repaint(&[small.clone()], &[small, large], &p, 1.0, 1);
    assert!(off <= 2, "{off} at {at:?}, {area:?}");
}

/// The box in a translucent group sees nothing below, whatever is next to it.
#[test]
fn a_backdrop_in_a_group_does_not_depend_on_its_neighbours() {
    let p = pictures();
    let glass = Op::Backdrop(Rect::new(10.0, 10.0, 20.0, 20.0), 0.0, vec![Filter::Invert(1.0)]);
    let far = Op::Fill(Rect::new(60.0, 60.0, 4.0, 4.0), Color::BLACK);
    let below = Op::Fill(Rect::new(0.0, 0.0, 40.0, 40.0), Color::rgb(0, 90, 0));
    let old = [below.clone(), Op::Opacity(0.8, vec![glass.clone()])];
    let new = [below, Op::Opacity(0.8, vec![glass, far])];
    let (off, at, area) = repaint(&old, &new, &p, 1.0, 1);
    assert!(off <= 2, "{off} at {at:?}, {area:?}");
}

/// The painter blurs a shadow by the mean scale, its bounds go by each axis.
#[test]
fn a_shadow_under_an_uneven_scale_stays_in_its_area() {
    let p = pictures();
    let shadow = Op::Shadow(Rect::new(5.0, 140.0, 10.0, 40.0), Point::new(0.0, 0.0), 12.0, 0.0, Color::BLACK, false);
    let below = Op::Fill(Rect::new(0.0, 0.0, 80.0, 1.0), Color::BLACK);
    let old = [below.clone()];
    let new = [below, Op::Transform(Affine::scale(4.0, 0.25), vec![shadow])];
    let (off, at, area) = repaint(&old, &new, &p, 1.0, 1);
    assert!(off <= 2, "{off} at {at:?}, {area:?}");
}

/// Rows of equal length do not make a scale even. A blur that is too narrow
/// is seen where the shadow of a skewed box has to be soft.
#[test]
fn a_shadow_under_a_skew_is_as_soft_as_it_has_to_be() {
    let p = pictures();
    let far = |k: f32, blur: f32| {
        let skew = Affine { a: 1.0, b: k, c: k, d: 1.0, e: 0.0, f: 0.0 };
        let shadow = Op::Shadow(Rect::new(-200.0, -200.0, 400.0, 400.0), Point::new(0.0, 0.0), blur, 0.0, Color::BLACK, false);
        let place = Affine::translate(40.0, 40.0).concat(&skew).concat(&Affine::translate(-200.0, 0.0));
        let l = list(&[Op::Transform(place, vec![shadow])], &p);
        let px = region(&l, &p, 1.0, ALL);
        // How many pixels of a row are neither black nor white.
        px[40 * 80 * 4..41 * 80 * 4].chunks(4).filter(|c| (5..250).contains(&c[0])).count()
    };
    let (even, skewed) = (far(0.0, 10.0), far(0.9, 10.0));
    assert!(skewed > even, "{even} {skewed}");
}

/// How much of a path clip a tile sees must not move the edges that a
/// backdrop in a group repeats.
#[test]
fn a_backdrop_in_a_group_does_not_depend_on_the_tile() {
    let p = pictures();
    let shadow = Op::Shadow(Rect::new(14.0, 19.0, 1.5, 16.2), Point::new(5.25, -4.0), 6.7, 2.7, Color::rgb(242, 209, 146), false);
    let glass = Op::Backdrop(Rect::new(9.7, 19.5, 12.2, 16.0), 3.25, vec![Filter::Blur(2.25), Filter::Invert(1.0)]);
    let all = [Op::PathClip(Rect::new(15.0, 2.0, 11.75, 43.0), vec![Op::Blend(BlendMode::Normal, vec![shadow, glass])])];
    let l = list(&all, &p);
    let whole = region(&l, &p, 2.0, ALL);
    let part = region(&l, &p, 2.0, DeviceRect { x: 0, y: 40, width: 40, height: 40 });
    for (y, line) in part.chunks_exact(160).enumerate() {
        let at = ((40 + y) * SIZE as usize) * 4;
        assert!(line.iter().zip(&whole[at..]).all(|(a, b)| a.abs_diff(*b) <= 3), "line {y}");
    }
}

/// Large blurs over each other reach farther than one of them alone, whether
/// they are in several boxes or in one, in a group or not.
#[test]
fn chains_of_large_blurs_have_no_limit_of_one() {
    let p = pictures();
    let page = Rect::new(0.0, 0.0, 2.0, 1200.0);
    let glass = |n| Op::Backdrop(page, 0.0, vec![Filter::Blur(240.0); n]);
    let below = [Op::Fill(page, Color::WHITE), Op::Fill(Rect::new(0.0, 0.0, 2.0, 400.0), Color::BLACK)];
    let boxes = |g: Vec<Op>| below.iter().cloned().chain(g).collect::<Vec<Op>>();
    let group = vec![Op::Clip(page, vec![Op::Opacity(0.9, boxes(vec![glass(1); 4]))])];
    for (i, all) in [group, boxes(vec![glass(4)])].into_iter().enumerate() {
        let l = list(&all, &p);
        let at = |y, height| region(&l, &p, 1.0, DeviceRect { x: 0, y, width: 2, height });
        let (whole, part) = (at(0, 1200), at(1150, 50));
        let off = part.iter().zip(&whole[1150 * 8..]).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(off <= 3, "{off} in {i}");
    }
}

type How = Box<dyn Fn() -> Vec<Op>>;

/// Blurs of groups and of what is below a box follow uneven scales and skews.
#[test]
fn filters_are_as_soft_as_their_transform_makes_them() {
    let p = pictures();
    let square = || Op::Fill(Rect::new(-200.0, -200.0, 200.0, 400.0), Color::BLACK);
    // How many pixels of a row, or of a column, are neither black nor white.
    let soft = |m: Affine, down: bool, how: &dyn Fn() -> Vec<Op>| {
        let l = list(&[Op::Transform(Affine::translate(40.0, 40.0).concat(&m), how())], &p);
        let px = region(&l, &p, 1.0, ALL);
        let at = |i: usize| if down { i * 80 + 40 } else { 40 * 80 + i };
        (0..80).filter(|i| (5..250).contains(&px[at(*i) * 4])).count() as f32
    };
    let blur = |s| vec![Filter::Blur(s)];
    let group = |s: f32| -> How { Box::new(move || vec![Op::Filter(blur(s), vec![square()])]) };
    let glass = |s: f32| -> How { Box::new(move || vec![square(), Op::Backdrop(Rect::new(-300.0, -300.0, 600.0, 600.0), 0.0, blur(s))]) };
    let shadow = |s: f32| -> How {
        let f = Filter::DropShadow { offset: Point::new(100.0, 0.0), sigma: s, color: Color::BLACK };
        Box::new(move || vec![Op::Filter(vec![f], vec![Op::Fill(Rect::new(-300.0, -200.0, 200.0, 400.0), Color::BLACK)])])
    };
    let turn = Affine { a: 0.0, b: 1.0, c: -1.0, d: 0.0, e: 0.0, f: 0.0 };
    for (i, how) in [&group as &dyn Fn(f32) -> How, &glass, &shadow].iter().enumerate() {
        let near = |a: f32, b: f32, what: &str| assert!((a - b).abs() <= 2.0, "{what} of {i}: {a} {b}");
        // Across the edge the scale is 1, along it 0.25 or 4.
        let even = soft(Affine::IDENTITY, false, &how(4.0));
        near(soft(Affine::scale(1.0, 0.25), false, &how(4.0)), even, "flat");
        near(soft(Affine::scale(1.0, 4.0), false, &how(4.0)), even, "tall");
        near(soft(Affine::scale(4.0, 1.0), false, &how(1.0)), even, "wide");
        near(soft(turn.concat(&Affine::scale(4.0, 1.0)), true, &how(1.0)), even, "turned");
    }
}

/// Two boxes at both sides move, as those with `position: sticky` do.
#[test]
fn what_is_between_two_changes_stays() {
    let p = pictures();
    let column = |x: f32| Rect::new(x, 0.0, 20.0, 80.0);
    let page = |y: f32, inner: Color| {
        let side = |x: f32| Op::Clip(column(x), vec![Op::Fill(Rect::new(x + 5.0, y, 8.0, 8.0), Color::BLACK)]);
        let middle = Op::List(column(40.0), Point::new(40.0, 0.0), vec![Op::Fill(Rect::new(5.0, 5.0, 5.0, 5.0), inner)]);
        list(&[side(0.0), Op::Opacity(0.5, vec![middle, Op::Fill(Rect::new(25.0, 9.0, 9.0, 9.0), Color::BLACK)]), side(60.0)], &p)
    };
    let red = Color::rgb(255, 0, 0);
    let parts = [0.0, 20.0, 40.0, 60.0].map(|x| Rect::new(x + 1.0, 0.0, 18.0, 80.0));
    let changed = |a: &DisplayList, b: &DisplayList| b.changed_parts(a, &parts);
    assert_eq!(changed(&page(3.0, red), &page(3.0, red)), [false; 4]);
    assert_eq!(changed(&page(3.0, red), &page(9.0, red)), [true, false, false, true]);
    assert_eq!(changed(&page(3.0, red), &page(9.0, Color::BLACK)), [true, false, true, true]);
}
