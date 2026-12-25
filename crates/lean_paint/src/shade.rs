//! Shades: gradients and images as pixel sources.
//!
//! Every pixel is a function of its absolute position alone, so a tile gets
//! the same colours as a full render.

use crate::canvas::{gather, mix, spread, Pixel, Shade};
use crate::display_list::{GradientKind, GradientStop};
use crate::geometry::Affine;
use tiny_skia::PixmapRef;

/// An affine map in `f64`, exact enough for positions far down a page.
#[derive(Clone, Copy)]
pub(crate) struct Map {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Map {
    /// The inverse of a transform, or `None` if it has none.
    pub fn inverse(ts: &Affine) -> Option<Self> {
        let [a, b, c, d, e, f] = [ts.a, ts.b, ts.c, ts.d, ts.e, ts.f].map(f64::from);
        let det = a * d - b * c;
        let map = Self {
            a: d / det,
            b: -b / det,
            c: -c / det,
            d: a / det,
            e: (c * f - d * e) / det,
            f: (b * e - a * f) / det,
        };
        let finite = [map.a, map.b, map.c, map.d, map.e, map.f]
            .iter()
            .all(|v| v.is_finite());
        (det != 0.0 && finite).then_some(map)
    }

    /// `x * dx + y * dy + c` for the mapped point, as the same kind of sum
    /// for the point itself.
    pub fn linear(&self, dx: f64, dy: f64, c: f64) -> (f64, f64, f64) {
        (
            self.a * dx + self.b * dy,
            self.c * dx + self.d * dy,
            self.e * dx + self.f * dy + c,
        )
    }

    /// Maps the centre of a pixel.
    #[inline]
    pub fn pixel(&self, x: i32, y: i32) -> (f64, f64) {
        let (x, y) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }
}

/// Repetition along one axis.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Period {
    /// Start of one tile.
    pub origin: f64,
    /// Size of a tile.
    pub size: f64,
    /// Distance between tile starts, or `None` for a single tile.
    pub step: Option<f64>,
}

impl Period {
    /// The position inside its tile, or `None` between tiles.
    #[inline]
    fn local(&self, p: f64) -> Option<f64> {
        let mut at = p - self.origin;
        if let Some(step) = self.step {
            at -= (at / step).floor() * step;
        }
        (at >= 0.0 && at < self.size).then_some(at)
    }

    /// Tiles touch each other, so filters may read across the seam.
    fn wraps(&self) -> bool {
        self.step
            .is_some_and(|s| (s - self.size).abs() <= self.size * 1e-6)
    }
}

// --- Gradients ---

struct Stop {
    at: f32,
    color: [f32; 4],
    /// Change per unit up to the next stop.
    slope: [f32; 4],
}

/// The last of `n` stops at or before `t`, or the first one. They are in
/// order, and it is mostly the one at `near` or next to it.
pub(crate) fn last_stop(n: usize, near: usize, t: f32, mut at: impl FnMut(usize) -> f32) -> usize {
    for i in [near, near + 1] {
        if i < n && (i == 0 || at(i) <= t) && (i + 1 == n || at(i + 1) > t) {
            return i;
        }
    }
    let (mut low, mut high) = (0, n);
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        match at(middle) <= t {
            true => low = middle,
            false => high = middle,
        }
    }
    low
}

enum Field {
    /// `t = x * a + y * b + c`, over pixel centres in device space or, if the
    /// gradient is tiled, in local coordinates.
    Linear(f64, f64, f64),
    /// Local coordinates, then centre and inverse radii.
    Radial(Map, (f64, f64), (f64, f64)),
    /// Local coordinates, then centre and start as a fraction of a turn.
    Conic(Map, (f64, f64), f64),
}

pub(crate) struct GradientShade {
    stops: Vec<Stop>,
    field: Field,
    repeating: bool,
    tile: Option<(Map, [Period; 2])>,
    /// Set if all pixels have this colour.
    flat: Option<Pixel>,
    /// The last stop used; a hint only.
    near: usize,
}

impl GradientShade {
    /// `ts` maps the gradient's coordinates to device pixels.
    pub fn new(
        kind: &GradientKind,
        stops: &[GradientStop],
        repeating: bool,
        ts: &Affine,
        tile: Option<[Period; 2]>,
        alpha: f32,
    ) -> Option<Self> {
        let map = Map::inverse(ts)?;
        let mut last = f32::NEG_INFINITY;
        let mut table: Vec<Stop> = Vec::with_capacity(stops.len());
        for s in stops {
            // CSS: a stop placed before its predecessor moves up to it.
            last = match s.offset.is_finite() {
                true => last.max(s.offset),
                false => last.max(0.0),
            };
            let color = s.color.fade(alpha);
            let a = f32::from(color.a);
            table.push(Stop {
                at: last,
                color: [
                    f32::from(color.r) * a / 255.0,
                    f32::from(color.g) * a / 255.0,
                    f32::from(color.b) * a / 255.0,
                    a,
                ],
                slope: [0.0; 4],
            });
        }
        for i in 1..table.len() {
            let (a, b) = (&table[i - 1], &table[i]);
            let width = b.at - a.at;
            if width > 0.0 {
                let slope = [0, 1, 2, 3].map(|c| (b.color[c] - a.color[c]) / width);
                table[i - 1].slope = slope;
            }
        }
        let (first, end) = (table.first()?, table.last()?);
        let mut flat = None;
        if repeating && end.at - first.at < 1e-6 {
            flat = Some(end.color);
        }
        let field = match *kind {
            GradientKind::Linear { start, end: to } => {
                let (dx, dy) = (
                    f64::from(to.x) - f64::from(start.x),
                    f64::from(to.y) - f64::from(start.y),
                );
                let len = dx * dx + dy * dy;
                // CSS: a line without length paints the last colour.
                if len.is_nan() || len < 1e-8 {
                    flat = Some(end.color);
                }
                let (dx, dy) = (dx / len, dy / len);
                let c = -(f64::from(start.x) * dx + f64::from(start.y) * dy);
                if tile.is_some() {
                    Field::Linear(dx, dy, c)
                } else {
                    let (a, b, c) = map.linear(dx, dy, c);
                    Field::Linear(a, b, c)
                }
            }
            GradientKind::Radial { center, radii } => {
                let inverse = |r: f32| 1.0 / f64::from(r).max(1e-5);
                Field::Radial(
                    map,
                    (center.x.into(), center.y.into()),
                    (inverse(radii.0), inverse(radii.1)),
                )
            }
            GradientKind::Conic {
                center,
                from_degrees,
            } => Field::Conic(
                map,
                (center.x.into(), center.y.into()),
                f64::from(from_degrees) / 360.0,
            ),
        };
        if table.len() == 1 {
            flat = Some(first.color);
        }
        let flat = flat.map(quantize);
        Some(Self {
            field,
            repeating,
            tile: tile.map(|t| (map, t)),
            flat,
            near: 0,
            stops: table,
        })
    }

    fn color(&mut self, t: f64) -> Pixel {
        let mut t = t as f32;
        let n = self.stops.len();
        if self.repeating {
            let first = self.stops[0].at;
            t = first + (t - first).rem_euclid(self.stops[n - 1].at - first);
        }
        if t.is_nan() {
            t = 0.0;
        }
        // The last stop at or before `t`.
        let i = last_stop(n, self.near, t, |i| self.stops[i].at);
        self.near = i;
        let s = &self.stops[i];
        let d = (t - s.at).max(0.0);
        if i + 1 == n || d == 0.0 {
            return quantize(s.color);
        }
        quantize([0, 1, 2, 3].map(|c| s.color[c] + s.slope[c] * d))
    }

    /// The position along the gradient for a pixel, given its local point if
    /// the gradient is tiled.
    #[inline]
    fn position(&self, x: i32, y: i32, local: Option<(f64, f64)>) -> f64 {
        match &self.field {
            Field::Linear(a, b, c) => {
                let (x, y) = local.unwrap_or((f64::from(x) + 0.5, f64::from(y) + 0.5));
                x * a + (y * b + c)
            }
            Field::Radial(map, center, inverse) => {
                let p = local.unwrap_or_else(|| map.pixel(x, y));
                ((p.0 - center.0) * inverse.0).hypot((p.1 - center.1) * inverse.1)
            }
            Field::Conic(map, center, from) => {
                let p = local.unwrap_or_else(|| map.pixel(x, y));
                let turn = (p.0 - center.0).atan2(center.1 - p.1) / std::f64::consts::TAU;
                (turn - from).rem_euclid(1.0)
            }
        }
    }
}

fn quantize(c: [f32; 4]) -> Pixel {
    let a = (c[3] + 0.5) as u8;
    [
        ((c[0] + 0.5) as u8).min(a),
        ((c[1] + 0.5) as u8).min(a),
        ((c[2] + 0.5) as u8).min(a),
        a,
    ]
}

impl Shade for GradientShade {
    fn row(&mut self, x: i32, y: i32, out: &mut [Pixel]) {
        if let Some(c) = self.flat.filter(|_| self.tile.is_none()) {
            out.fill(c);
            return;
        }
        let Some((map, tile)) = self.tile else {
            if let Field::Linear(a, _, _) = self.field {
                if a == 0.0 {
                    let c = self.color(self.position(x, y, None));
                    out.fill(c);
                    return;
                }
            }
            for (x, px) in (x..).zip(out) {
                *px = self.color(self.position(x, y, None));
            }
            return;
        };
        for (x, px) in (x..).zip(out) {
            let p = map.pixel(x, y);
            *px = match (tile[0].local(p.0), tile[1].local(p.1)) {
                (Some(u), Some(v)) => match self.flat {
                    Some(c) => c,
                    None => {
                        let at = (u + tile[0].origin, v + tile[1].origin);
                        self.color(self.position(x, y, Some(at)))
                    }
                },
                _ => [0; 4],
            };
        }
    }

    fn solid(&self, _: i32) -> Option<Pixel> {
        self.flat.filter(|_| self.tile.is_none())
    }
}

// --- Images ---

/// Which texels of a row or column a position reads.
#[derive(Clone, Copy, PartialEq)]
struct Tap {
    /// `NONE` outside of the image.
    first: u32,
    second: u32,
    /// Weight of the second, up to 256.
    weight: u32,
}

const NONE: u32 = u32::MAX;

/// Maps positions along one axis to texels.
#[derive(Clone, Copy)]
pub(crate) struct Axis {
    pub period: Period,
    /// Texel at the start of a tile, and texels per unit.
    pub start: f64,
    pub scale: f64,
    /// Texels that may be read.
    pub low: u32,
    pub high: u32,
    pub smooth: bool,
}

impl Axis {
    #[inline]
    fn tap(&self, p: f64) -> Tap {
        let Some(at) = self.period.local(p) else {
            return Tap {
                first: NONE,
                second: NONE,
                weight: 0,
            };
        };
        let u = self.start + at * self.scale;
        let (low, high) = (i64::from(self.low), i64::from(self.high));
        if !self.smooth {
            let i = (u.floor() as i64).clamp(low, high) as u32;
            return Tap {
                first: i,
                second: i,
                weight: 0,
            };
        }
        // Texel centres are at one half.
        let u = ((u - 0.5) * 256.0).round();
        let (i, weight) = ((u / 256.0).floor(), u.rem_euclid(256.0) as u32);
        let i = i as i64;
        let place = |i: i64| {
            if self.period.wraps() {
                (low + (i - low).rem_euclid(high - low + 1)) as u32
            } else {
                i.clamp(low, high) as u32
            }
        };
        let first = place(i);
        let second = if weight == 0 { first } else { place(i + 1) };
        Tap {
            first,
            second,
            weight: if first == second { 0 } else { weight },
        }
    }
}

/// An image, placed or tiled.
pub(crate) struct ImageShade<'a> {
    texels: &'a [Pixel],
    width: usize,
    x: Axis,
    y: Axis,
    /// Device to image space; `None` if the axes are in device pixels.
    map: Option<Map>,
    /// Taps for the columns from `left` on.
    columns: Vec<Tap>,
    left: i32,
    /// The columns are neighbours and need no filter.
    plain: bool,
}

impl<'a> ImageShade<'a> {
    /// Samples along device rows, for columns `left..right`.
    pub fn upright(pixels: PixmapRef<'a>, x: Axis, y: Axis, left: i32, right: i32) -> Self {
        let columns: Vec<Tap> = (left..right).map(|i| x.tap(f64::from(i) + 0.5)).collect();
        let plain = columns.iter().all(|t| t.weight == 0 && t.first != NONE)
            && columns.windows(2).all(|w| w[1].first == w[0].first + 1);
        Self {
            texels: pixels.data().as_chunks::<4>().0,
            width: pixels.width() as usize,
            x,
            y,
            map: None,
            columns,
            left,
            plain,
        }
    }

    /// Samples through any transform.
    pub fn mapped(pixels: PixmapRef<'a>, x: Axis, y: Axis, map: Map) -> Self {
        Self {
            map: Some(map),
            ..Self::upright(pixels, x, y, 0, 0)
        }
    }

    fn texel_row(&self, y: u32) -> &'a [Pixel] {
        let start = y as usize * self.width;
        self.texels
            .get(start..start + self.width)
            .unwrap_or_default()
    }
}

/// Four texels, weighted by the taps of a column and a row.
#[inline(always)]
fn filter(top: &[Pixel], bottom: &[Pixel], x: &Tap, y: &Tap) -> Pixel {
    // `NONE` is outside of any row, which gives a transparent pixel.
    let texel = |row: &[Pixel], x: u32| row.get(x as usize).copied().unwrap_or_default();
    if x.weight == 0 && y.weight == 0 {
        return texel(top, x.first);
    }
    let across = |row: &[Pixel]| {
        let first = spread(texel(row, x.first));
        mix(first, spread(texel(row, x.second)), x.weight)
    };
    gather(mix(across(top), across(bottom), y.weight))
}

impl Shade for ImageShade<'_> {
    fn row(&mut self, x: i32, y: i32, out: &mut [Pixel]) {
        if let Some(map) = &self.map {
            for (x, px) in (x..).zip(out) {
                let p = map.pixel(x, y);
                let (u, v) = (self.x.tap(p.0), self.y.tap(p.1));
                *px = match v.first {
                    NONE => [0; 4],
                    _ => filter(self.texel_row(v.first), self.texel_row(v.second), &u, &v),
                };
            }
            return;
        }
        let v = self.y.tap(f64::from(y) + 0.5);
        if v.first == NONE {
            out.fill([0; 4]);
            return;
        }
        let (top, bottom) = (self.texel_row(v.first), self.texel_row(v.second));
        let start = (x - self.left) as usize;
        let Some(columns) = self.columns.get(start..start + out.len()) else {
            return;
        };
        if self.plain && v.weight == 0 {
            if let Some(src) = columns
                .first()
                .and_then(|c| top.get(c.first as usize..c.first as usize + out.len()))
            {
                out.copy_from_slice(src);
                return;
            }
        }
        for (px, u) in out.iter_mut().zip(columns) {
            *px = filter(top, bottom, u, &v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each pixel may be in another turn of a repeating gradient, far away
    /// from the stop of the last one.
    #[test]
    fn stops_are_found_without_a_walk() {
        const N: usize = 100_000;
        let mut looks = 0;
        for i in 0..1000 {
            let want = i * 7919 % N;
            let t = want as f32 + 0.25;
            let got = last_stop(N, (i * 31) % N, t, |i| {
                looks += 1;
                i as f32
            });
            assert_eq!(got, want);
        }
        assert!(looks < 25_000, "{looks}");
        // The last of those in the same place, and the ends.
        let at = [0.2f32, 0.5, 0.5, 0.5, 0.9];
        for near in 0..at.len() {
            for (t, want) in [
                (0.1, 0),
                (0.2, 0),
                (0.4, 0),
                (0.5, 3),
                (0.8, 3),
                (0.9, 4),
                (7.0, 4),
            ] {
                assert_eq!(last_stop(at.len(), near, t, |i| at[i]), want, "{near} {t}");
            }
        }
        assert_eq!(last_stop(1, 0, -1.0, |_| 0.0), 0);
    }
}
