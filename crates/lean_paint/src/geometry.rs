//! Small value types shared by the display list and the rasteriser.

/// A straight-alpha sRGB colour, 8 bits per channel.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Color {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
    /// Alpha; 255 is opaque.
    pub a: u8,
}

impl Color {
    /// Fully transparent black.
    pub const TRANSPARENT: Self = Self::rgba(0, 0, 0, 0);
    /// Opaque black.
    pub const BLACK: Self = Self::rgb(0, 0, 0);
    /// Opaque white.
    pub const WHITE: Self = Self::rgb(255, 255, 255);

    /// An opaque colour.
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self::rgba(r, g, b, 255)
    }

    /// A colour with alpha.
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// The same colour with its alpha multiplied by `factor` (0 to 1).
    pub(crate) fn fade(self, factor: f32) -> Self {
        if factor >= 1.0 {
            return self;
        }
        let a = (f32::from(self.a) * factor.max(0.0)).round() as u8;
        Self { a, ..self }
    }

    pub(crate) fn premultiplied(self) -> [u8; 4] {
        let a = u32::from(self.a);
        [
            div255(u32::from(self.r) * a),
            div255(u32::from(self.g) * a),
            div255(u32::from(self.b) * a),
            self.a,
        ]
    }

    pub(crate) fn to_skia(self) -> tiny_skia::Color {
        tiny_skia::Color::from_rgba8(self.r, self.g, self.b, self.a)
    }
}

/// `x / 255`, rounded, for `x <= 255 * 255`.
#[inline]
pub(crate) fn div255(x: u32) -> u8 {
    (((x + 128) * 257) >> 16) as u8
}

/// A point in CSS pixels.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Point {
    /// Distance from the left.
    pub x: f32,
    /// Distance from the top.
    pub y: f32,
}

impl Point {
    /// Creates a point.
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// A rectangle in CSS pixels.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Rect {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width; a rectangle with a width of zero or less is empty.
    pub width: f32,
    /// Height; a rectangle with a height of zero or less is empty.
    pub height: f32,
}

impl Rect {
    /// Creates a rectangle from its top left corner and size.
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// The right edge.
    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    /// The bottom edge.
    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    pub(crate) fn from_edges(l: f32, t: f32, r: f32, b: f32) -> Self {
        Self::new(l, t, r - l, b - t)
    }

    /// True if there is nothing to paint, including for NaN and infinity.
    pub(crate) fn is_empty(&self) -> bool {
        !(self.width > 0.0
            && self.height > 0.0
            && self.x.is_finite()
            && self.y.is_finite()
            && self.right().is_finite()
            && self.bottom().is_finite())
    }

    /// The rectangle with all edges moved outwards by `d`.
    pub fn inflate(&self, d: f32) -> Self {
        Self::new(
            self.x - d,
            self.y - d,
            self.width + 2.0 * d,
            self.height + 2.0 * d,
        )
    }

    /// The nearest whole-pixel rectangle.
    pub(crate) fn snap(&self) -> IRect {
        IRect {
            l: self.x.round() as i32,
            t: self.y.round() as i32,
            r: self.right().round() as i32,
            b: self.bottom().round() as i32,
        }
    }

    /// The smallest whole-pixel rectangle containing this one.
    pub(crate) fn round_out(&self) -> IRect {
        IRect {
            l: self.x.floor() as i32,
            t: self.y.floor() as i32,
            r: self.right().ceil() as i32,
            b: self.bottom().ceil() as i32,
        }
    }
}

/// Elliptical corner radii as `(horizontal, vertical)` pairs, in CSS pixels.
///
/// Radii that do not fit their box are scaled down when painting, as CSS
/// Backgrounds 3 section 5.5 requires.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct CornerRadii {
    /// Top left corner.
    pub top_left: (f32, f32),
    /// Top right corner.
    pub top_right: (f32, f32),
    /// Bottom right corner.
    pub bottom_right: (f32, f32),
    /// Bottom left corner.
    pub bottom_left: (f32, f32),
}

impl CornerRadii {
    /// Square corners.
    pub const ZERO: Self = Self::uniform(0.0);

    /// The same circular radius on each corner.
    pub const fn uniform(r: f32) -> Self {
        Self::circular(r, r, r, r)
    }

    /// One circular radius per corner, in CSS order.
    pub const fn circular(tl: f32, tr: f32, br: f32, bl: f32) -> Self {
        Self {
            top_left: (tl, tl),
            top_right: (tr, tr),
            bottom_right: (br, br),
            bottom_left: (bl, bl),
        }
    }

    /// True if no corner is rounded.
    pub fn is_zero(&self) -> bool {
        self.corners().iter().all(|c| !(c.0 > 0.0 && c.1 > 0.0))
    }

    pub(crate) fn corners(&self) -> [(f32, f32); 4] {
        [
            self.top_left,
            self.top_right,
            self.bottom_right,
            self.bottom_left,
        ]
    }

    pub(crate) fn map(&self, mut f: impl FnMut(usize, (f32, f32)) -> (f32, f32)) -> Self {
        Self {
            top_left: f(0, self.top_left),
            top_right: f(1, self.top_right),
            bottom_right: f(2, self.bottom_right),
            bottom_left: f(3, self.bottom_left),
        }
    }

    pub(crate) fn scale(&self, sx: f32, sy: f32) -> Self {
        self.map(|_, (x, y)| (x * sx, y * sy))
    }

    /// Drops invalid radii and shrinks the rest until they fit `rect`.
    pub(crate) fn fit(&self, rect: &Rect) -> Self {
        let clean = self.map(|_, (x, y)| {
            if x > 0.0 && y > 0.0 {
                (x.min(1e6), y.min(1e6))
            } else {
                (0.0, 0.0)
            }
        });
        let [tl, tr, br, bl] = clean.corners();
        let mut f = 1.0f32;
        for (sum, side) in [
            (tl.0 + tr.0, rect.width),
            (bl.0 + br.0, rect.width),
            (tl.1 + bl.1, rect.height),
            (tr.1 + br.1, rect.height),
        ] {
            if sum > side && sum > 0.0 {
                f = f.min(side / sum);
            }
        }
        clean.scale(f, f)
    }
}

/// A 2D affine transform in CSS `matrix(a, b, c, d, e, f)` order:
/// `x' = a x + c y + e`, `y' = b x + d y + f`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Affine {
    /// Horizontal scale.
    pub a: f32,
    /// Vertical skew.
    pub b: f32,
    /// Horizontal skew.
    pub c: f32,
    /// Vertical scale.
    pub d: f32,
    /// Horizontal translation.
    pub e: f32,
    /// Vertical translation.
    pub f: f32,
}

impl Affine {
    /// The transform that changes nothing.
    pub const IDENTITY: Self = Self::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0);

    /// Creates a transform from CSS `matrix()` arguments.
    pub const fn new(a: f32, b: f32, c: f32, d: f32, e: f32, f: f32) -> Self {
        Self { a, b, c, d, e, f }
    }

    /// Moves by `(x, y)`.
    pub const fn translate(x: f32, y: f32) -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0, x, y)
    }

    /// Scales around the origin.
    pub const fn scale(x: f32, y: f32) -> Self {
        Self::new(x, 0.0, 0.0, y, 0.0, 0.0)
    }

    /// Rotates clockwise on screen around the origin.
    pub fn rotate_degrees(degrees: f32) -> Self {
        let (s, c) = degrees.to_radians().sin_cos();
        Self::new(c, s, -s, c, 0.0, 0.0)
    }

    /// The transform that applies `inner` first and then `self`.
    pub fn concat(&self, inner: &Self) -> Self {
        Self::new(
            self.a * inner.a + self.c * inner.b,
            self.b * inner.a + self.d * inner.b,
            self.a * inner.c + self.c * inner.d,
            self.b * inner.c + self.d * inner.d,
            self.a * inner.e + self.c * inner.f + self.e,
            self.b * inner.e + self.d * inner.f + self.f,
        )
    }

    /// Maps a point.
    pub fn apply(&self, p: Point) -> Point {
        Point::new(
            self.a * p.x + self.c * p.y + self.e,
            self.b * p.x + self.d * p.y + self.f,
        )
    }

    /// The bounding box of the mapped rectangle.
    pub fn map_rect(&self, r: &Rect) -> Rect {
        if self.is_scale_translate() {
            return Rect::from_edges(
                self.a * r.x + self.e,
                self.d * r.y + self.f,
                self.a * r.right() + self.e,
                self.d * r.bottom() + self.f,
            );
        }
        let points = [
            self.apply(Point::new(r.x, r.y)),
            self.apply(Point::new(r.right(), r.y)),
            self.apply(Point::new(r.x, r.bottom())),
            self.apply(Point::new(r.right(), r.bottom())),
        ];
        let mut out = (points[0].x, points[0].y, points[0].x, points[0].y);
        for p in &points[1..] {
            out = (
                out.0.min(p.x),
                out.1.min(p.y),
                out.2.max(p.x),
                out.3.max(p.y),
            );
        }
        Rect::from_edges(out.0, out.1, out.2, out.3)
    }

    /// True for a translation plus positive scaling, which keeps boxes boxes
    /// and corners in place.
    pub(crate) fn is_scale_translate(&self) -> bool {
        self.b == 0.0 && self.c == 0.0 && self.a > 0.0 && self.d > 0.0
    }

    pub(crate) fn is_finite(&self) -> bool {
        [self.a, self.b, self.c, self.d, self.e, self.f]
            .iter()
            .all(|v| v.is_finite())
    }

    /// The most that a length grows along one of the axes.
    pub(crate) fn max_scale(&self) -> f32 {
        self.a.hypot(self.b).max(self.c.hypot(self.d))
    }

    /// How far at most something ends up that was one away.
    pub(crate) fn reach(&self) -> f32 {
        let sum = self.a * self.a + self.b * self.b + self.c * self.c + self.d * self.d;
        let area = 2.0 * (self.a * self.d - self.b * self.c);
        ((sum + ((sum - area) * (sum + area)).max(0.0).sqrt()) / 2.0).sqrt().max(self.max_scale())
    }

    /// A size along the axes.
    pub(crate) fn stretch(&self, (w, h): (f32, f32)) -> (f32, f32) {
        (w * self.a.hypot(self.b), h * self.c.hypot(self.d))
    }

    /// How far a blur spreads across and down in the result, for one that
    /// spreads by one in all directions.
    pub(crate) fn spreads(&self) -> (f32, f32) {
        let (x, y) = (self.a.hypot(self.c), self.b.hypot(self.d));
        // For one that only turns and scales evenly all three are the same but
        // for the last bits. Others can have equal rows as well.
        let mean = self.mean_scale();
        match (x - mean).abs().max((y - mean).abs()) <= mean * 1e-3 {
            true => (mean, mean),
            false => (x, y),
        }
    }

    /// The square root of the area scale.
    pub(crate) fn mean_scale(&self) -> f32 {
        (self.a * self.d - self.b * self.c).abs().sqrt()
    }
}

/// A rectangle in device pixels, used to choose what [`crate::render_region`] paints.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DeviceRect {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// Internal device rectangle, stored as edges.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct IRect {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
}

impl IRect {
    pub(crate) fn is_empty(&self) -> bool {
        self.l >= self.r || self.t >= self.b
    }

    /// The rows in which it has pixels.
    pub(crate) fn rows(&self) -> std::ops::Range<i32> {
        if self.is_empty() {
            return 0..0;
        }
        self.t..self.b
    }

    pub(crate) fn intersect(&self, o: &Self) -> Self {
        Self {
            l: self.l.max(o.l),
            t: self.t.max(o.t),
            r: self.r.min(o.r),
            b: self.b.min(o.b),
        }
    }

    pub(crate) fn union(&self, o: &Self) -> Self {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        Self {
            l: self.l.min(o.l),
            t: self.t.min(o.t),
            r: self.r.max(o.r),
            b: self.b.max(o.b),
        }
    }

    pub(crate) const EMPTY: Self = Self {
        l: 0,
        t: 0,
        r: 0,
        b: 0,
    };

    pub(crate) fn inflate(&self, d: i32) -> Self {
        Self {
            l: self.l.saturating_sub(d),
            t: self.t.saturating_sub(d),
            r: self.r.saturating_add(d),
            b: self.b.saturating_add(d),
        }
    }

    /// Width, or zero if empty.
    pub(crate) fn width(&self) -> u32 {
        (i64::from(self.r) - i64::from(self.l)).max(0) as u32
    }

    /// Height, or zero if empty.
    pub(crate) fn height(&self) -> u32 {
        (i64::from(self.b) - i64::from(self.t)).max(0) as u32
    }

    pub(crate) fn to_rect(self) -> Rect {
        Rect::from_edges(self.l as f32, self.t as f32, self.r as f32, self.b as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn div255_is_exact_rounding() {
        for x in 0..=255u32 * 255 {
            assert_eq!(u32::from(div255(x)), (x * 2 + 255) / 510, "{x}");
        }
    }

    #[test]
    fn oversized_radii_shrink_together() {
        let r = CornerRadii::uniform(100.0).fit(&Rect::new(0.0, 0.0, 50.0, 20.0));
        assert_eq!(r, CornerRadii::uniform(10.0));
    }

    #[test]
    fn concat_applies_inner_first() {
        let t = Affine::translate(10.0, 0.0).concat(&Affine::scale(2.0, 2.0));
        assert_eq!(t.apply(Point::new(3.0, 1.0)), Point::new(16.0, 2.0));
    }

    #[test]
    fn hostile_rects_are_empty() {
        assert!(Rect::new(f32::NAN, 0.0, 1.0, 1.0).is_empty());
        assert!(Rect::new(0.0, 0.0, f32::INFINITY, 1.0).is_empty());
        assert!(Rect::new(0.0, 0.0, -1.0, 1.0).is_empty());
    }

    #[test]
    fn a_blur_spreads_by_the_rows() {
        let of = |a, b, c, d| Affine { a, b, c, d, e: 0.0, f: 0.0 }.spreads();
        let (s, c) = 0.7f32.sin_cos();
        assert_eq!(of(2.0, 0.0, 0.0, 2.0), (2.0, 2.0));
        let turned = of(2.0 * c, 2.0 * s, -2.0 * s, 2.0 * c);
        assert!(turned.0 == turned.1 && (turned.0 - 2.0).abs() < 1e-3);
        // Equal rows, but another area: skewed, and scaled unevenly and then
        // turned by an eighth.
        for (m, want) in [((1.0, 0.9, 0.9, 1.0), 1.81f32.sqrt()), ((2.0, 2.0, -0.5, 0.5), 4.25f32.sqrt())] {
            let (x, y) = of(m.0, m.1, m.2, m.3);
            assert!((x - want).abs() < 1e-3 && (y - want).abs() < 1e-3, "{x} {y} {want}");
        }
    }
}
