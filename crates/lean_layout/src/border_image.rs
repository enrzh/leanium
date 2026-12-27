//! `border-image`: a picture cut into nine parts that go around a box
//! (CSS Backgrounds 3 section 6).

use lean_paint::{Affine, Point, Rect, Tiling};
use lean_style::{
    BackgroundImage, BackgroundSize, BorderRepeat, ComputedStyle, ExtraStyle, ImageSide,
    ImageSlice, LengthOrAuto,
};

use crate::background::{conic, linear, radial, sampling, tile_size, Shape};
use crate::engine::{finite, Edges};
use crate::paint::Painter;
use crate::paint_box::intersect;
use crate::turn::Turn;

/// Nothing is further from its box than this, in px.
const FAR: f32 = 10_000.0;

fn extra(st: &ComputedStyle) -> Option<&ExtraStyle> {
    let extra = st.rare.extra.as_deref()?;
    (extra.border_image_source != BackgroundImage::None).then_some(extra)
}

/// Whether a style has a picture for the border.
#[inline]
pub fn has(st: &ComputedStyle) -> bool {
    st.rare.extra.is_some() && extra(st).is_some()
}

/// How far the picture sticks out of the border box: from the top, clockwise.
pub fn outset(st: &ComputedStyle) -> [f32; 4] {
    let Some(x) = extra(st) else {
        return [0.0; 4];
    };
    let v = &st.visual;
    let widths = [
        v.border_top_width,
        v.border_right_width,
        v.border_bottom_width,
        v.border_left_width,
    ];
    outsets(x, widths)
}

fn outsets(x: &ExtraStyle, widths: [f32; 4]) -> [f32; 4] {
    let mut out = [0.0; 4];
    for (i, (o, width)) in out.iter_mut().zip(widths).enumerate() {
        *o = match &x.border_image_outset[i] {
            ImageSide::Auto => 0.0,
            ImageSide::Number(n) => finite(n * width),
            ImageSide::Length(l) => finite(l.resolve(0.0)),
        }
        .clamp(0.0, FAR);
    }
    out
}

/// One of the nine parts: where in the picture it is, one tile of it, and what
/// the tiles cover.
struct Part {
    src: Rect,
    area: Rect,
    tiling: Tiling,
}

/// Along one side of a part: start and size of a tile, the space between
/// tiles, whether there are more, and what they cover.
type Along = (f32, f32, f32, bool, (f32, f32));

/// Tiles of a size on a line of a length that starts at 0.
fn along(room: f32, tile: f32, how: BorderRepeat) -> Option<Along> {
    let all = (0.0, room);
    if room <= 0.0 || tile <= 0.0 {
        return None;
    }
    Some(match how {
        BorderRepeat::Stretch => (0.0, room, 0.0, false, all),
        BorderRepeat::Repeat => ((room - tile) / 2.0, tile, 0.0, true, all),
        BorderRepeat::Round => {
            let n = (room / tile).round().max(1.0);
            (0.0, room / n, 0.0, true, all)
        }
        BorderRepeat::Space => {
            // Rounding of a few sums must not cost a tile.
            let n = (room / tile + 1e-3).floor();
            if n < 1.0 {
                return None;
            }
            let gap = ((room - n * tile) / (n + 1.0)).max(0.0);
            (gap, tile, gap, true, (gap, room - gap))
        }
    })
}

/// The parts of a picture of a size, cut at `cuts`, on borders of some widths
/// around the inside of `area`.
fn parts(
    size: (f32, f32),
    slice: &ImageSlice,
    cuts: [f32; 4],
    w: [f32; 4],
    area: Rect,
    how: [BorderRepeat; 2],
) -> Vec<Part> {
    // From left to right and from top to bottom: before, between, after.
    let line = |long: f32, a: f32, b: f32| [(0.0, a), (a, (long - a - b).max(0.0)), (long - b, b)];
    let (from_x, from_y) = (
        line(size.0, cuts[3], cuts[1]),
        line(size.1, cuts[0], cuts[2]),
    );
    let (to_x, to_y) = (line(area.width, w[3], w[1]), line(area.height, w[0], w[2]));
    // How much a part is scaled by the border that it is next to.
    let scale = |i: usize| match cuts[i] > 0.0 && w[i] > 0.0 {
        true => Some(w[i] / cuts[i]),
        false => None,
    };
    let middle = (
        scale(0).or(scale(2)).unwrap_or(1.0),
        scale(3).or(scale(1)).unwrap_or(1.0),
    );
    let mut out = Vec::with_capacity(9);
    for (row, column) in (0..3).flat_map(|row| (0..3).map(move |column| (row, column))) {
        let ((sx, sw), (sy, sh)) = (from_x[column], from_y[row]);
        let ((dx, dw), (dy, dh)) = (to_x[column], to_y[row]);
        if (row, column) == (1, 1) && !slice.fill || !(sw > 0.0 && sh > 0.0 && dw > 0.0 && dh > 0.0)
        {
            continue;
        }
        let stretch = BorderRepeat::Stretch;
        let (across, down) = match (row, column) {
            (1, 1) => ((sw * middle.0, how[0]), (sh * middle.1, how[1])),
            (_, 1) => ((sw * dh / sh, how[0]), (dh, stretch)),
            (1, _) => ((dw, stretch), (sh * dw / sw, how[1])),
            _ => ((dw, stretch), (dh, stretch)),
        };
        let (Some(x), Some(y)) = (along(dw, across.0, across.1), along(dh, down.0, down.1)) else {
            continue;
        };
        let (left, top) = (area.x + dx, area.y + dy);
        let ((x0, x1), (y0, y1)) = (x.4, y.4);
        out.push(Part {
            src: Rect::new(sx, sy, sw, sh),
            area: Rect::new(left + x0, top + y0, x1 - x0, y1 - y0),
            tiling: Tiling {
                tile: Rect::new(left + x.0, top + y.0, x.1, y.1),
                repeat_x: x.3,
                repeat_y: y.3,
                spacing: Point::new(x.2, y.2),
            },
        });
    }
    out
}

impl Painter<'_> {
    /// Paints the picture of a border around the border box `r`. Returns
    /// whether it takes the place of the lines.
    pub fn border_image(&mut self, st: &ComputedStyle, r: Rect, e: &Edges) -> bool {
        let Some(x) = extra(st) else {
            return false;
        };
        let turn = Turn::around(st);
        let (on_page, edges) = (turn.page_rect(r), turn.page_edges(e));
        let out = outsets(x, edges.border);
        let area = Rect::new(
            on_page.x - out[3],
            on_page.y - out[0],
            on_page.width + out[1] + out[3],
            on_page.height + out[0] + out[2],
        );
        let source = &x.border_image_source;
        let picture = match source {
            BackgroundImage::Url(url, _) => match self.r.images.get(url) {
                Some(p) => Some(*p),
                None => return false,
            },
            _ => None,
        };
        // As large as the area without a size of its own.
        let auto = BackgroundSize::Size(LengthOrAuto::Auto, LengthOrAuto::Auto);
        let size = tile_size(&auto, picture.map(|p| p.1), area);
        if !(size.0 > 0.0 && size.1 > 0.0 && size.0.is_finite() && size.1.is_finite()) {
            return false;
        }
        let long = |i: usize, (w, h): (f32, f32)| if i % 2 == 0 { h } else { w };
        let mut cuts = [0.0; 4];
        let mut widths = [0.0; 4];
        for i in 0..4 {
            let most = long(i, size);
            cuts[i] = match &x.border_image_slice.sides[i] {
                ImageSide::Auto => 0.0,
                ImageSide::Number(n) => finite(*n),
                ImageSide::Length(l) => finite(l.resolve(most)),
            }
            .clamp(0.0, most);
            widths[i] = match &x.border_image_width[i] {
                ImageSide::Auto if picture.is_some() => cuts[i],
                ImageSide::Auto => edges.border[i],
                ImageSide::Number(n) => finite(n * edges.border[i]),
                ImageSide::Length(l) => finite(l.resolve(long(i, (area.width, area.height)))),
            }
            .max(0.0);
        }
        // Opposite sides do not overlap.
        let fits = |room: f32, a: f32, b: f32| if a + b > room { room / (a + b) } else { 1.0 };
        let shrink =
            fits(area.width, widths[1], widths[3]).min(fits(area.height, widths[0], widths[2]));
        let widths = widths.map(|w| w * shrink);
        let place = match turn {
            Turn::None => area,
            _ => turn.back_about(r).map_rect(&area),
        };
        if intersect(place, self.visible).is_none() {
            return true;
        }
        let how = [x.border_image_repeat.x, x.border_image_repeat.y];
        let parts = parts(size, &x.border_image_slice, cuts, widths, area, how);
        if turn != Turn::None {
            self.list.push_transform(turn.back_about(r));
        }
        let whole = Rect::new(0.0, 0.0, size.0, size.1);
        let shape: Option<(Shape, bool)> = match source {
            BackgroundImage::LinearGradient(g) => Some((linear(g, whole, st), g.repeating)),
            BackgroundImage::RadialGradient(g) => Some((radial(g, whole, st), g.repeating)),
            BackgroundImage::ConicGradient(g) => Some((conic(g, whole, st), g.repeating)),
            _ => None,
        };
        for p in &parts {
            if let Some((image, _)) = picture {
                // The parts are in pixels of the picture.
                let (kx, ky) = (image.size.width / size.0, image.size.height / size.1);
                let src = Rect::new(
                    p.src.x * kx,
                    p.src.y * ky,
                    p.src.width * kx,
                    p.src.height * ky,
                );
                if p.tiling.repeat_x || p.tiling.repeat_y {
                    self.list
                        .tiled_part(image.id, Some(src), p.area, p.tiling, sampling(st));
                } else {
                    self.list
                        .image(image.id, p.tiling.tile, Some(src), sampling(st));
                }
            } else if let Some(((kind, stops), repeating)) = &shape {
                // The gradient is that of the whole picture, moved and scaled.
                let tile = p.tiling.tile;
                let (kx, ky) = (tile.width / p.src.width, tile.height / p.src.height);
                let place = Affine::translate(tile.x, tile.y)
                    .concat(&Affine::scale(kx, ky))
                    .concat(&Affine::translate(-p.src.x, -p.src.y));
                let back = |v: Rect| {
                    let (x, y) = ((v.x - tile.x) / kx + p.src.x, (v.y - tile.y) / ky + p.src.y);
                    Rect::new(x, y, v.width / kx, v.height / ky)
                };
                self.list.push_transform(place);
                let tiling = Tiling {
                    tile: p.src,
                    spacing: Point::new(p.tiling.spacing.x / kx, p.tiling.spacing.y / ky),
                    ..p.tiling
                };
                match tiling.repeat_x || tiling.repeat_y {
                    true => {
                        self.list
                            .tiled_gradient(back(p.area), tiling, *kind, *repeating, stops)
                    }
                    false => self.list.gradient(p.src, *kind, *repeating, stops),
                }
                self.list.pop_transform();
            }
        }
        if turn != Turn::None {
            self.list.pop_transform();
        }
        true
    }
}
