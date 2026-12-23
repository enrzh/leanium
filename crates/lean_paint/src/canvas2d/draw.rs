//! Items (shapes, text, pictures) and how they get into pixels.

use super::ink::InkShade;
use super::text::Placed;
use super::types::{CanvasComposite as Op, CanvasPath, Step};
use crate::canvas::{blend, blend_coverage, blend_row, blend_solid, Clip, Pixel, Shade};
use crate::effects::BlendMode;
use crate::fonts::FontContext;
use crate::geometry::{div255, Affine, CornerRadii, IRect, Point, Rect};
use crate::glyphs::{Fonts, GlyphImage, GlyphKey, MAX_CACHED_PPEM, SUBPIXELS};
use crate::images::Pixels;
use crate::scan::{add_box, mul, scan_box, Outline, Rule, Scanner, Sink};
use crate::shade::{Axis, ImageShade, Map, Period};
use std::sync::Arc;
use tiny_skia::{LineCap, LineJoin, Path, PathBuilder, PixmapRef, Stroke};

/// Pixels of a canvas or a layer, and the area they stand for.
pub(super) struct Raster<'a> {
    pub px: &'a mut [Pixel],
    pub rect: IRect,
}

impl Raster<'_> {
    #[inline]
    fn row(&mut self, y: i32, l: i32, r: i32) -> &mut [Pixel] {
        let w = self.rect.width() as usize;
        let start = (y - self.rect.t) as usize * w;
        let range = start + (l - self.rect.l) as usize..start + (r - self.rect.l) as usize;
        self.px.get_mut(range).unwrap_or_default()
    }
}

/// Whether pixels that a shape does not cover change, too.
pub(super) fn is_unbounded(op: Op) -> bool {
    matches!(
        op,
        Op::SourceIn | Op::SourceOut | Op::DestinationIn | Op::DestinationAtop | Op::Copy
    )
}

fn blend_mode(op: Op) -> Option<BlendMode> {
    Some(match op {
        Op::Multiply => BlendMode::Multiply,
        Op::Screen => BlendMode::Screen,
        Op::Overlay => BlendMode::Overlay,
        Op::Darken => BlendMode::Darken,
        Op::Lighten => BlendMode::Lighten,
        Op::ColorDodge => BlendMode::ColorDodge,
        Op::ColorBurn => BlendMode::ColorBurn,
        Op::HardLight => BlendMode::HardLight,
        Op::SoftLight => BlendMode::SoftLight,
        Op::Difference => BlendMode::Difference,
        Op::Exclusion => BlendMode::Exclusion,
        Op::Hue => BlendMode::Hue,
        Op::Saturation => BlendMode::Saturation,
        Op::Color => BlendMode::Color,
        Op::Luminosity => BlendMode::Luminosity,
        _ => return None,
    })
}

/// Porter-Duff: the source times one factor plus the destination times
/// another (Compositing and Blending 1, section 9).
#[inline(always)]
fn porter_duff(op: Op, d: Pixel, s: Pixel) -> Pixel {
    let (sa, da) = (u32::from(s[3]), u32::from(d[3]));
    let (fs, fd) = match op {
        Op::SourceIn => (da, 0),
        Op::SourceOut => (255 - da, 0),
        Op::SourceAtop => (da, 255 - sa),
        Op::DestinationOver => (255 - da, 255),
        Op::DestinationIn => (0, sa),
        Op::DestinationOut => (0, 255 - sa),
        Op::DestinationAtop => (255 - da, sa),
        Op::Lighter => (255, 255),
        Op::Copy => (255, 0),
        Op::Xor => (255 - da, 255 - sa),
        _ => (255, 255 - sa),
    };
    std::array::from_fn(|i| div255((u32::from(s[i]) * fs + u32::from(d[i]) * fd).min(255 * 255)))
}

/// Composites a row of the source. Only for operations that leave what the
/// source does not cover.
fn mix_row(op: Op, dst: &mut [Pixel], src: impl Iterator<Item = (Pixel, u8)>) {
    if let Some(mode) = blend_mode(op) {
        for (d, (s, c)) in dst.iter_mut().zip(src) {
            mode.blend(d, s, c);
        }
        return;
    }
    for (d, (s, c)) in dst.iter_mut().zip(src) {
        *d = porter_duff(op, *d, s.map(|v| mul(v, c)));
    }
}

/// What to draw.
pub(super) enum Item<'a> {
    Shape(Shape<'a>, Rule),
    Text {
        glyphs: &'a [Placed],
        /// Where the line starts, and how much narrower it is made.
        at: (f32, f32),
        squeeze: f32,
        /// Outlines instead of filled letters.
        stroke: Option<&'a Stroke>,
    },
    Image {
        pixels: Arc<Pixels>,
        /// From its pixels to the user's coordinates.
        place: Affine,
        /// The part to draw.
        part: Rect,
        smooth: bool,
        alpha: u8,
    },
    /// Finished pixels of an area.
    Layer(Vec<Pixel>, IRect),
}

pub(super) enum Shape<'a> {
    Path(&'a CanvasPath),
    Outline(Path),
    Rect([f32; 4]),
}

/// Adds a path to a scanner or another path.
pub(crate) fn add_path(out: &mut impl Outline, path: &CanvasPath) {
    let (mut at, mut start) = ([0.0f32; 2], [0.0f32; 2]);
    let mut closed = false;
    for step in path.steps() {
        // After a `Close` the next part starts where the last one did.
        if closed && !matches!(step, Step::Move(_) | Step::Close) {
            out.move_to(start[0], start[1]);
        }
        closed = false;
        match step {
            Step::Move(p) => {
                out.move_to(p[0], p[1]);
                (at, start) = (p, p);
            }
            Step::Line(p) => {
                out.line_to(p[0], p[1]);
                at = p;
            }
            Step::Quad(c, p) => {
                let near = |a: [f32; 2]| {
                    (
                        a[0] + (c[0] - a[0]) * (2.0 / 3.0),
                        a[1] + (c[1] - a[1]) * (2.0 / 3.0),
                    )
                };
                out.cubic_to(near(at), near(p), (p[0], p[1]));
                at = p;
            }
            Step::Cubic(a, b, p) => {
                out.cubic_to((a[0], a[1]), (b[0], b[1]), (p[0], p[1]));
                at = p;
            }
            Step::Close => {
                out.close();
                (at, closed) = (start, true);
            }
        }
    }
}

/// A path for the stroker, without lines of no length, which must not show,
/// and without parts that have no lines.
pub(super) fn stroke_path(path: &CanvasPath) -> Option<Path> {
    let mut out = PathBuilder::new();
    let (mut at, mut start) = ([0.0f32; 2], [0.0f32; 2]);
    // The part has been started in `out`.
    let mut open = false;
    for step in path.steps() {
        let points: &[[f32; 2]] = match &step {
            Step::Move(p) => {
                (at, start, open) = (*p, *p, false);
                continue;
            }
            Step::Close => {
                if open {
                    out.close();
                }
                (at, open) = (start, false);
                continue;
            }
            Step::Line(p) => &[*p],
            Step::Quad(a, p) => &[*a, *p],
            Step::Cubic(a, b, p) => &[*a, *b, *p],
        };
        if points.iter().all(|p| *p == at) {
            continue;
        }
        if !open {
            out.move_to(at[0], at[1]);
            open = true;
        }
        match *points {
            [p] => out.line_to(p[0], p[1]),
            [c, p] => out.quad_to(c[0], c[1], p[0], p[1]),
            [a, b, p] => out.cubic_to(a[0], a[1], b[0], b[1], p[0], p[1]),
            _ => {}
        }
        at = points[points.len() - 1];
    }
    out.finish()
}

/// The outline of a line along a path.
pub(super) fn outline(path: &Path, stroke: &Stroke, scale: f32) -> Option<Path> {
    let scale = scale.clamp(1e-3, 1e3);
    let dashed = stroke.dash.as_ref().and_then(|d| path.dash(d, scale));
    dashed.as_ref().unwrap_or(path).stroke(stroke, scale)
}

pub(super) fn cap(n: u8) -> LineCap {
    match n {
        1 => LineCap::Round,
        2 => LineCap::Square,
        _ => LineCap::Butt,
    }
}

pub(super) fn join(n: u8) -> LineJoin {
    match n {
        1 => LineJoin::Round,
        2 => LineJoin::Bevel,
        _ => LineJoin::Miter,
    }
}

/// What drawing needs besides the item.
pub(super) struct Tools<'a> {
    pub scanner: &'a mut Scanner,
    pub scratch: &'a mut Vec<Pixel>,
    pub fonts: &'a FontContext,
    pub ts: Affine,
}

/// The box around mapped points, and a pixel more.
fn hull(ts: &Affine, points: impl Iterator<Item = [f32; 2]>) -> IRect {
    let mut b = [
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    ];
    for p in points {
        let p = ts.apply(Point::new(p[0], p[1]));
        b = [b[0].min(p.x), b[1].min(p.y), b[2].max(p.x), b[3].max(p.y)];
    }
    if b[0] > b[2] {
        return IRect::EMPTY;
    }
    Rect::from_edges(b[0], b[1], b[2], b[3])
        .round_out()
        .inflate(1)
}

/// The pixels a path can touch.
pub(crate) fn path_bounds(path: &CanvasPath, ts: &Affine) -> IRect {
    hull(ts, path.points.iter().copied())
}

impl Item<'_> {
    /// The canvas pixels it can touch.
    pub fn bounds(&self, ts: &Affine) -> IRect {
        let corners = |r: &Rect| {
            [
                [r.x, r.y],
                [r.right(), r.y],
                [r.x, r.bottom()],
                [r.right(), r.bottom()],
            ]
        };
        match self {
            Item::Shape(Shape::Path(p), _) => path_bounds(p, ts),
            Item::Shape(Shape::Outline(p), _) => hull(ts, p.points().iter().map(|p| [p.x, p.y])),
            Item::Shape(Shape::Rect([x, y, w, h]), _) => {
                hull(ts, corners(&Rect::new(*x, *y, *w, *h)).into_iter())
            }
            Item::Text {
                glyphs,
                at,
                squeeze,
                stroke,
            } => {
                // Few fonts have letters that leave this box.
                let pad = stroke.map_or(0.0, |s| s.width * s.miter_limit.max(1.0));
                let points = glyphs.iter().flat_map(|g| {
                    let r = g.size * 2.0 + pad;
                    let (x, y) = (at.0 + g.x * squeeze, at.1 + g.y);
                    corners(&Rect::from_edges(x - r, y - r, x + r, y + r))
                });
                hull(ts, points)
            }
            Item::Image { place, part, .. } => hull(&ts.concat(place), corners(part).into_iter()),
            Item::Layer(_, rect) => *rect,
        }
    }

    /// Draws it. The operation must be one that is bounded.
    pub fn draw(
        &self,
        tools: &mut Tools,
        to: &mut Raster,
        clip: &Clip,
        ink: Option<&mut InkShade>,
        op: Op,
    ) {
        let area = clip.rect.intersect(&to.rect);
        if area.is_empty() {
            return;
        }
        let ts = tools.ts;
        match self {
            Item::Layer(px, rect) => {
                let a = area.intersect(rect);
                let w = rect.width() as usize;
                for y in a.rows() {
                    let row = (y - rect.t) as usize * w;
                    clip.parts(y, a.l, a.r, |l, r, c| {
                        let range = row + (l - rect.l) as usize..row + (r - rect.l) as usize;
                        let src = px.get(range).unwrap_or_default();
                        put_row(to.row(y, l, r), src, c, op);
                    });
                }
            }
            Item::Image {
                pixels,
                place,
                part,
                smooth,
                alpha,
            } => draw_image(
                tools,
                to,
                clip,
                (pixels, &ts.concat(place), part),
                (*smooth, *alpha),
                op,
            ),
            Item::Shape(shape, rule) => {
                let Some(ink) = ink else { return };
                if let Shape::Rect(r) = shape {
                    if let Some(r) = whole_rect(&ts, r) {
                        let a = r.intersect(&area);
                        for y in a.rows() {
                            span(tools.scratch, to, clip, (y, a.l, a.r), 255, ink, op);
                        }
                        return;
                    }
                    if ts.b == 0.0 && ts.c == 0.0 {
                        let [x, y, w, h] = *r;
                        let a = ts.apply(Point::new(x, y));
                        let b = ts.apply(Point::new(x + w, y + h));
                        let (a, b) = ((a.x, a.y), (b.x, b.y));
                        return match Plain::new(to, clip, ink, op) {
                            Some(mut plain) => scan_box(a, b, &area, &mut plain),
                            None => scan_box(
                                a,
                                b,
                                &area,
                                &mut Shaded {
                                    scratch: tools.scratch,
                                    to,
                                    clip,
                                    alpha: 255,
                                    shade: ink,
                                    op,
                                },
                            ),
                        };
                    }
                }
                tools.scanner.begin(&ts, &area);
                match shape {
                    Shape::Path(p) => add_path(tools.scanner, p),
                    Shape::Outline(p) => tools.scanner.add_path(p),
                    Shape::Rect([x, y, w, h]) => {
                        let (r, b) = (x + w, y + h);
                        crate::scan::add_polygon(
                            tools.scanner,
                            &[(*x, *y), (r, *y), (r, b), (*x, b)],
                        );
                    }
                }
                fill(tools, to, clip, &area, *rule, ink, op);
            }
            Item::Text {
                glyphs,
                at,
                squeeze,
                stroke,
            } => {
                let Some(ink) = ink else { return };
                let upright = ts.is_scale_translate() && ts.a == ts.d && *squeeze == 1.0;
                for g in *glyphs {
                    let pos = Point::new(at.0 + g.x * squeeze, at.1 + g.y);
                    let ppem = g.size * ts.a;
                    if upright && stroke.is_none() && ppem <= MAX_CACHED_PPEM {
                        cached_glyph(tools, to, clip, (g, ts.apply(pos), ppem), ink, op);
                    } else {
                        let place = Affine::new(*squeeze, 0.0, 0.0, 1.0, pos.x, pos.y);
                        free_glyph(tools, to, clip, &area, (g, &place, *stroke), ink, op);
                    }
                }
            }
        }
    }
}

/// The pixels of a rectangle, if its edges are between pixels.
fn whole_rect(ts: &Affine, [x, y, w, h]: &[f32; 4]) -> Option<IRect> {
    if ts.b != 0.0 || ts.c != 0.0 {
        return None;
    }
    let edge = |a: f32, b: f32| {
        let (a, b) = (a.min(b).clamp(-1e6, 1e6), a.max(b).clamp(-1e6, 1e6));
        let whole = |v: f32| (v - v.round()).abs() < 1.0 / 512.0;
        (whole(a) && whole(b)).then_some((a.round() as i32, b.round() as i32))
    };
    let (l, r) = edge(ts.a * x + ts.e, ts.a * (x + w) + ts.e)?;
    let (t, b) = edge(ts.d * y + ts.f, ts.d * (y + h) + ts.f)?;
    Some(IRect { l, t, r, b })
}

/// Composites a stretch of a row of pixels.
fn put_row(dst: &mut [Pixel], src: &[Pixel], cover: u8, op: Op) {
    match op {
        Op::SourceOver => blend_row(dst, src, cover),
        _ => mix_row(op, dst, src.iter().map(|s| (*s, cover))),
    }
}

/// Composites one colour, or a shade, with a constant coverage.
#[inline]
fn span(
    scratch: &mut Vec<Pixel>,
    to: &mut Raster,
    clip: &Clip,
    (y, l, r): (i32, i32, i32),
    cover: u8,
    shade: &mut impl Shade,
    op: Op,
) {
    clip.parts(y, l, r, |l, r, c| {
        let cover = mul(cover, c);
        let dst = to.row(y, l, r);
        if let Some(color) = shade.solid(y) {
            match op {
                Op::SourceOver => blend_solid(dst, color, cover),
                _ => mix_row(op, dst, std::iter::repeat((color, cover))),
            }
            return;
        }
        scratch.resize((r - l) as usize, [0; 4]);
        shade.row(l, y, scratch);
        put_row(dst, scratch, cover, op);
    });
}

/// One colour over what is there, which nearly everything is. Nothing is
/// clipped but by a box.
pub(super) struct Plain<'a, 'b> {
    pub to: &'a mut Raster<'b>,
    pub color: Pixel,
}

impl<'a, 'b> Plain<'a, 'b> {
    fn new(to: &'a mut Raster<'b>, clip: &Clip, ink: &InkShade, op: Op) -> Option<Self> {
        match ink {
            InkShade::Solid(color) if op == Op::SourceOver && clip.mask.is_none() => {
                Some(Self { to, color: *color })
            }
            _ => None,
        }
    }
}

impl Sink for Plain<'_, '_> {
    #[inline]
    fn run(&mut self, y: i32, l: i32, r: i32, cover: u8) {
        blend_solid(self.to.row(y, l, r), self.color, cover);
    }
    #[inline]
    fn pixels(&mut self, y: i32, x: i32, cover: &[u8]) {
        let color = self.color;
        let dst = self.to.row(y, x, x + cover.len() as i32);
        for (d, c) in dst.iter_mut().zip(cover) {
            if *c > 0 {
                blend(d, color, u32::from(*c));
            }
        }
    }
}

/// Everything else.
struct Shaded<'a, 'b, S> {
    scratch: &'a mut Vec<Pixel>,
    to: &'a mut Raster<'b>,
    clip: &'a Clip,
    alpha: u8,
    shade: &'a mut S,
    op: Op,
}

impl<S: Shade> Sink for Shaded<'_, '_, S> {
    fn run(&mut self, y: i32, l: i32, r: i32, cover: u8) {
        let cover = mul(cover, self.alpha);
        span(
            self.scratch,
            self.to,
            self.clip,
            (y, l, r),
            cover,
            self.shade,
            self.op,
        );
    }
    fn pixels(&mut self, y: i32, x: i32, cover: &[u8]) {
        for (x, c) in (x..).zip(cover) {
            if *c > 0 {
                self.run(y, x, x + 1, *c);
            }
        }
    }
}

/// Fills the shape in the scanner with ink.
fn fill(
    tools: &mut Tools,
    to: &mut Raster,
    clip: &Clip,
    area: &IRect,
    rule: Rule,
    ink: &mut InkShade,
    op: Op,
) {
    match Plain::new(to, clip, ink, op) {
        Some(mut plain) => tools.scanner.scan_into(area, rule, &mut plain),
        None => scan(tools, to, clip, area, rule, 255, ink, op),
    }
}

/// Fills the shape in the scanner.
#[allow(clippy::too_many_arguments)]
fn scan(
    tools: &mut Tools,
    to: &mut Raster,
    clip: &Clip,
    area: &IRect,
    rule: Rule,
    alpha: u8,
    shade: &mut impl Shade,
    op: Op,
) {
    let scratch = &mut *tools.scratch;
    tools.scanner.scan(area, rule, |y, l, r, cover| {
        span(scratch, to, clip, (y, l, r), mul(cover, alpha), shade, op);
    });
}

/// Draws a part of a picture through a map from its pixels to those here.
fn draw_image(
    tools: &mut Tools,
    to: &mut Raster,
    clip: &Clip,
    (pixels, map, part): (&Pixels, &Affine, &Rect),
    (smooth, alpha): (bool, u8),
    op: Op,
) {
    let area = clip.rect.intersect(&to.rect);
    let Some(view) = pixels.view().filter(|_| alpha > 0) else {
        return;
    };
    let upright = map.is_scale_translate();
    let axis = |start: f32, end: f32, have: u32, origin: f32, scale: f32| {
        let (origin, scale) = match upright {
            true => (f64::from(origin), f64::from(scale)),
            false => (0.0, 1.0),
        };
        let last = have.max(1) - 1;
        let low = (start.floor().max(0.0) as u32).min(last);
        // Pixels at the edge are centred outside of the picture.
        let pad = match upright {
            true => 2.0,
            false => 2.0 / f64::from(map.mean_scale().max(1e-6)),
        };
        Axis {
            period: Period {
                origin: origin + f64::from(start) * scale - pad,
                size: f64::from(end - start) * scale + 2.0 * pad,
                step: None,
            },
            start: f64::from(start) - pad / scale,
            scale: 1.0 / scale,
            low,
            high: (end.ceil().max(1.0) as u32 - 1).clamp(low, last),
            smooth,
        }
    };
    let x = axis(part.x, part.right(), pixels.width, map.e, map.a);
    let y = axis(part.y, part.bottom(), pixels.height, map.f, map.d);
    if upright {
        let device = map.map_rect(part);
        let seen = device.round_out().intersect(&area);
        if seen.is_empty() {
            return;
        }
        let mut shade = ImageShade::upright(view, x, y, seen.l, seen.r);
        if let Some(r) = whole_rect(map, &[part.x, part.y, part.width, part.height]) {
            let r = r.intersect(&seen);
            for y in r.rows() {
                span(
                    tools.scratch,
                    to,
                    clip,
                    (y, r.l, r.r),
                    alpha,
                    &mut shade,
                    op,
                );
            }
            return;
        }
        tools.scanner.begin(&Affine::IDENTITY, &seen);
        add_box(tools.scanner, &device, &CornerRadii::ZERO);
        return scan(tools, to, clip, &seen, Rule::NonZero, alpha, &mut shade, op);
    }
    let Some(inverse) = Map::inverse(map) else {
        return;
    };
    let mut shade = ImageShade::mapped(view, x, y, inverse);
    tools.scanner.begin(map, &area);
    add_box(tools.scanner, part, &CornerRadii::ZERO);
    scan(tools, to, clip, &area, Rule::NonZero, alpha, &mut shade, op);
}

/// The opacity of an ink, for glyphs that are pictures.
fn opacity(ink: &InkShade) -> u8 {
    match ink {
        InkShade::Solid(c) => c[3],
        _ => 255,
    }
}

fn cached_glyph(
    tools: &mut Tools,
    to: &mut Raster,
    clip: &Clip,
    (g, at, ppem): (&Placed, Point, f32),
    ink: &mut InkShade,
    op: Op,
) {
    let near = |v: f32| v.abs() < 1e6;
    if !near(at.x) || !near(at.y) {
        return;
    }
    let area = clip.rect.intersect(&to.rect);
    let reach = ppem * 4.0;
    if at.x + reach < area.l as f32 || at.x - reach > area.r as f32 {
        return;
    }
    let steps = i32::from(SUBPIXELS);
    let x = (at.x * steps as f32).round() as i32;
    let key = GlyphKey {
        font: g.font.0,
        ppem_bits: ppem.to_bits(),
        glyph: g.id,
        subpixel: x.rem_euclid(steps) as u8,
    };
    let (x, y) = (x.div_euclid(steps), at.y.round() as i32);
    let scratch = &mut *tools.scratch;
    tools.fonts.glyph(key, &mut |image: &GlyphImage| {
        if image.width == 0 {
            return;
        }
        let (l, t) = (x + image.left, y + image.top);
        let rect = IRect {
            l,
            t,
            r: l + image.width as i32,
            b: t + image.height as i32,
        };
        let a = rect.intersect(&area);
        let w = image.width as usize;
        for y in a.rows() {
            let row = (y - t) as usize * w;
            clip.parts(y, a.l, a.r, |x0, x1, c| {
                let range = row + (x0 - l) as usize..row + (x1 - l) as usize;
                let dst = to.row(y, x0, x1);
                if image.color {
                    let src = image.data.as_chunks::<4>().0.get(range).unwrap_or_default();
                    return put_row(dst, src, mul(opacity(ink), c), op);
                }
                let cover = image.data.get(range).unwrap_or_default();
                if let (InkShade::Solid(color), Op::SourceOver) = (&*ink, op) {
                    return blend_coverage(dst, cover, *color, c);
                }
                scratch.resize(dst.len(), [0; 4]);
                ink.row(x0, y, scratch);
                let src = scratch.iter().zip(cover).map(|(s, v)| (*s, mul(*v, c)));
                if op == Op::SourceOver {
                    for (d, (s, v)) in dst.iter_mut().zip(src) {
                        blend(d, s, v.into());
                    }
                } else {
                    mix_row(op, dst, src);
                }
            });
        }
    });
}

/// A glyph that is large, turned, stretched or an outline.
fn free_glyph(
    tools: &mut Tools,
    to: &mut Raster,
    clip: &Clip,
    area: &IRect,
    (g, place, stroke): (&Placed, &Affine, Option<&Stroke>),
    ink: &mut InkShade,
    op: Op,
) {
    let fonts = tools.fonts;
    let map = tools.ts.concat(place);
    if !map.is_finite() {
        return;
    }
    let Some(font) = fonts.face(g.font) else {
        return;
    };
    if !font.has_bitmap(g.id) {
        let Some(path) = font.glyph_path(g.id, g.size) else {
            return;
        };
        match stroke {
            None => {
                tools.scanner.begin(&map, area);
                tools.scanner.add_path(&path);
            }
            Some(stroke) => {
                // The line is as wide as elsewhere, however narrow the text.
                let skia = tiny_skia::Transform::from_row(place.a, 0.0, 0.0, 1.0, place.e, place.f);
                let path = path.transform(skia);
                let Some(path) = path.and_then(|p| outline(&p, stroke, tools.ts.mean_scale()))
                else {
                    return;
                };
                tools.scanner.begin(&tools.ts, area);
                tools.scanner.add_path(&path);
            }
        }
        return fill(tools, to, clip, area, Rule::NonZero, ink, op);
    }
    if stroke.is_some() {
        return;
    }
    let ppem = (g.size * map.mean_scale()).clamp(1.0, MAX_CACHED_PPEM);
    let key = GlyphKey {
        font: g.font.0,
        ppem_bits: ppem.to_bits(),
        glyph: g.id,
        subpixel: 0,
    };
    let k = g.size / ppem;
    fonts.glyph(key, &mut |image: &GlyphImage| {
        if PixmapRef::from_bytes(&image.data, image.width, image.height).is_none() {
            return;
        }
        let pixels = Pixels {
            cut: None,
            width: image.width,
            height: image.height,
            data: (&*image.data).into(),
        };
        let map = map
            .concat(&Affine::scale(k, k))
            .concat(&Affine::translate(image.left as f32, image.top as f32));
        let part = Rect::new(0.0, 0.0, image.width as f32, image.height as f32);
        draw_image(
            tools,
            to,
            clip,
            (&pixels, &map, &part),
            (true, opacity(ink)),
            op,
        );
    });
}

/// Composites a layer onto all of the clip: where the layer has no pixels,
/// the source is transparent.
pub(super) fn put_layer(to: &mut Raster, clip: &Clip, px: &[Pixel], rect: &IRect, op: Op) {
    let a = clip.rect.intersect(&to.rect);
    let w = rect.width() as usize;
    for y in a.rows() {
        let inside = y >= rect.t && y < rect.b;
        let row = inside.then(|| (y - rect.t) as usize * w);
        let row = row.and_then(|s| px.get(s..s + w)).unwrap_or_default();
        clip.parts(y, a.l, a.r, |l, r, c| {
            for (x, d) in (l..r).zip(to.row(y, l, r)) {
                let s = usize::try_from(x - rect.l).ok();
                let s = s.and_then(|i| row.get(i)).copied().unwrap_or_default();
                let new = porter_duff(op, *d, s);
                *d = match c {
                    255 => new,
                    _ => {
                        let c = u32::from(c);
                        std::array::from_fn(|i| {
                            div255(u32::from(new[i]) * c + u32::from(d[i]) * (255 - c))
                        })
                    }
                };
            }
        });
    }
}

/// Makes a shape transparent.
pub(super) fn clear(tools: &mut Tools, to: &mut Raster, clip: &Clip, rect: [f32; 4]) {
    let item = Item::Shape(Shape::Rect(rect), Rule::NonZero);
    let mut ink = InkShade::Solid([0, 0, 0, 255]);
    // Whole pixels need no arithmetic.
    if clip.mask.is_none() {
        if let Some(r) = whole_rect(&tools.ts, &rect) {
            let a = r.intersect(&clip.rect).intersect(&to.rect);
            for y in a.rows() {
                to.row(y, a.l, a.r).fill([0; 4]);
            }
            return;
        }
    }
    item.draw(tools, to, clip, Some(&mut ink), Op::DestinationOut);
}

/// Adds a path for a clip.
pub(super) fn scan_path(scanner: &mut Scanner, ts: &Affine, area: &IRect, path: &CanvasPath) {
    scanner.begin(ts, area);
    add_path(scanner, path);
}
