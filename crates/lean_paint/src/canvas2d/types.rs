//! What can be drawn on a canvas. The shapes mirror what the script engine
//! records, so that the shell can translate one into the other mechanically.

use crate::effects::Filter;
use crate::images::ImageId;

/// Something to draw on a canvas, or a change of the drawing state.
///
/// Lengths are in the coordinates of the current
/// [transform](CanvasCommand::Transform) unless noted. Colours are sRGB with
/// parts from 0 to 1, not premultiplied. Numbers that are not finite are
/// tolerated: what they affect is not drawn.
///
/// The state begins with, and [`Reset`](CanvasCommand::Reset) returns to: no
/// transform, no clip, black for filling and stroking, `Alpha(1.0)`,
/// [`CanvasComposite::SourceOver`], no shadow, [`CanvasLine::default`],
/// smoothing on with low quality, no filter and [`CanvasFont::default`].
#[derive(Clone, Debug, PartialEq)]
pub enum CanvasCommand {
    /// Clears the canvas to transparent, with this size in pixels and the
    /// state of a new one.
    Reset {
        /// In pixels; 0 if the canvas has none.
        width: u32,
        /// In pixels.
        height: u32,
    },
    /// Puts all of the state on a stack.
    Save,
    /// Takes it back. Without a `Save` it does nothing.
    Restore,
    /// Replaces the transform to canvas pixels, in the order of CSS `matrix()`.
    Transform([f64; 6]),
    /// Draws only inside of this path from now on, and of those before.
    Clip {
        /// The path; without parts, nothing is drawn any more.
        path: CanvasPath,
        /// Whether to fill by the even-odd rule.
        even_odd: bool,
    },
    /// How to fill.
    FillPaint(CanvasPaint),
    /// How to stroke.
    StrokePaint(CanvasPaint),
    /// Opacity of all that is drawn, pictures included.
    Alpha(f32),
    /// How what is drawn is mixed with what is there.
    Composite(CanvasComposite),
    /// A shadow under all that is drawn, unless it is transparent or neither
    /// blurred nor moved.
    Shadow {
        /// Its colour.
        color: [f32; 4],
        /// Twice the standard deviation of the blur, in canvas pixels.
        blur: f32,
        /// In canvas pixels, whatever the transform.
        offset: [f32; 2],
    },
    /// How lines look.
    Line(CanvasLine),
    /// Whether pictures are smoothed when their size is changed, and how
    /// well: 0 is low, 2 is high.
    Smoothing(bool, u8),
    /// The CSS `filter` of what is drawn, in canvas pixels; empty for none.
    Filter(Vec<Filter>),
    /// How text looks.
    Font(CanvasFont),
    /// Fills x, y, width and height, of which the last two can be negative.
    FillRect([f32; 4]),
    /// Strokes the outline of a rectangle.
    StrokeRect([f32; 4]),
    /// Makes a rectangle transparent, inside of the clip; nothing else of the
    /// state but the transform matters.
    ClearRect([f32; 4]),
    /// Fills a path.
    Fill {
        /// The path.
        path: CanvasPath,
        /// Whether by the even-odd rule.
        even_odd: bool,
    },
    /// Strokes a path.
    Stroke(CanvasPath),
    /// Draws a line of text.
    Text {
        /// The text.
        text: Box<str>,
        /// The point that alignment and baseline refer to.
        at: [f32; 2],
        /// Text that is wider is made narrower.
        max_width: Option<f32>,
        /// Whether to draw outlines, with the stroke paint and line style.
        stroke: bool,
    },
    /// Draws part of a picture.
    Image {
        /// The picture, or another canvas, or the canvas itself, by the number
        /// that [`CanvasSurface::show`](crate::CanvasSurface::show) gives.
        image: ImageId,
        /// x, y, width and height in the picture's own pixels; may reach out
        /// of it.
        from: [f32; 4],
        /// Where to; negative sizes turn it around.
        to: [f32; 4],
    },
}

/// What filling and stroking puts down.
#[derive(Clone, Debug, PartialEq)]
pub enum CanvasPaint {
    /// One colour.
    Color([f32; 4]),
    /// A gradient.
    Gradient(CanvasGradient),
    /// A picture, repeated.
    Pattern {
        /// The picture. Of a canvas, the pixels it has now are kept.
        image: ImageId,
        /// Whether it repeats along x and along y.
        repeat: [bool; 2],
        /// From the picture's pixels to the coordinates it is used in.
        transform: [f64; 6],
    },
}

/// A gradient in the coordinates it is used in.
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasGradient {
    /// Its shape.
    pub kind: CanvasGradientKind,
    /// Offsets from 0 to 1, ascending, and colours. Those between are mixed
    /// without premultiplying. With none, nothing is drawn.
    pub stops: Vec<(f32, [f32; 4])>,
}

/// The shape of a [`CanvasGradient`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CanvasGradientKind {
    /// Between two points. If they are the same, nothing is drawn.
    Linear {
        /// Offset 0.
        from: [f32; 2],
        /// Offset 1.
        to: [f32; 2],
    },
    /// Between two circles, each x, y and radius, and beyond both of them. If
    /// they are the same, nothing is drawn.
    Radial {
        /// Offset 0.
        from: [f32; 3],
        /// Offset 1.
        to: [f32; 3],
    },
    /// Clockwise around a point.
    Conic {
        /// In radians, from the x axis.
        angle: f32,
        /// The point.
        center: [f32; 2],
    },
}

/// See [`CanvasCommand::Line`].
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasLine {
    /// More than 0.
    pub width: f32,
    /// 0: butt, 1: round, 2: square.
    pub cap: u8,
    /// 0: miter, 1: round, 2: bevel.
    pub join: u8,
    /// More than 0.
    pub miter_limit: f32,
    /// Lengths of dashes and gaps, an even number of them; empty for none.
    pub dash: Box<[f32]>,
    /// Where in the dashes a line starts.
    pub dash_offset: f32,
}

impl Default for CanvasLine {
    fn default() -> Self {
        Self {
            width: 1.0,
            cap: 0,
            join: 0,
            miter_limit: 10.0,
            dash: Box::default(),
            dash_offset: 0.0,
        }
    }
}

/// See [`CanvasCommand::Font`].
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasFont {
    /// In px.
    pub size: f32,
    /// 1 to 1000.
    pub weight: u16,
    /// Italic or oblique.
    pub italic: bool,
    /// Small capitals.
    pub small_caps: bool,
    /// Reduce uppercase letters too.
    pub all_small_caps: bool,
    /// OpenType tags for petite, unicase and titling capitals.
    pub caps_features: &'static [[u8; 4]],
    /// Enable pair kerning.
    pub kerning: bool,
    /// Enable standard ligatures.
    pub ligatures: bool,
    /// The value of `font-family`, as in CSS.
    pub families: Box<str>,
    /// Added after each letter, in px.
    pub letter_spacing: f32,
    /// Added to each space, in px.
    pub word_spacing: f32,
    /// 0: start, 1: end, 2: left, 3: right, 4: center.
    pub align: u8,
    /// 0: alphabetic, 1: top, 2: hanging, 3: middle, 4: ideographic,
    /// 5: bottom.
    pub baseline: u8,
    /// Whether text runs from right to left.
    pub rtl: bool,
    /// `font-stretch` as a fraction, 1 for normal.
    pub stretch: f32,
}

impl Default for CanvasFont {
    fn default() -> Self {
        Self {
            size: 10.0,
            weight: 400,
            italic: false,
            small_caps: false,
            all_small_caps: false,
            caps_features: &[],
            kerning: true,
            ligatures: true,
            families: "sans-serif".into(),
            letter_spacing: 0.0,
            word_spacing: 0.0,
            align: 0,
            baseline: 0,
            rtl: false,
            stretch: 1.0,
        }
    }
}

/// The measures of a line of text in px. All distances are from the left end
/// of the alphabetic baseline.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CanvasTextMetrics {
    /// The advance of all glyphs.
    pub width: f64,
    /// To the left, to the right, up and down to the edges of the ink.
    pub ink: [f64; 4],
    /// Ascent and descent of the font.
    pub font: [f64; 2],
}

/// The `globalCompositeOperation`, named as in CSS and Porter-Duff.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum CanvasComposite {
    #[default]
    SourceOver,
    SourceIn,
    SourceOut,
    SourceAtop,
    DestinationOver,
    DestinationIn,
    DestinationOut,
    DestinationAtop,
    Lighter,
    Copy,
    Xor,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

/// How the points of a [`CanvasPath`] belong together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CanvasVerb {
    /// Starts a part of the path; one point.
    Move,
    /// A line; one point.
    Line,
    /// A quadratic curve; its control point and end.
    Quad,
    /// A cubic curve; two control points and its end.
    Cubic,
    /// A line back to the start of the part; no points.
    Close,
}

/// A path of lines and curves, in the coordinates of the transform that is in
/// force where it is used.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CanvasPath {
    /// What to do in order. Starts with a `Move`, if not empty; after a
    /// `Close`, a new part starts at the same point unless a `Move` follows.
    pub verbs: Vec<CanvasVerb>,
    /// The points of all verbs, one after the other.
    pub points: Vec<[f32; 2]>,
}

/// A step of a [`CanvasPath`].
#[derive(Clone, Copy)]
pub(crate) enum Step {
    Move([f32; 2]),
    Line([f32; 2]),
    Quad([f32; 2], [f32; 2]),
    Cubic([f32; 2], [f32; 2], [f32; 2]),
    Close,
}

impl CanvasPath {
    /// The steps of the path. Ends early if points are missing.
    pub(crate) fn steps(&self) -> impl Iterator<Item = Step> + '_ {
        let mut points = self.points.iter().copied();
        self.verbs.iter().map_while(move |v| {
            Some(match v {
                CanvasVerb::Move => Step::Move(points.next()?),
                CanvasVerb::Line => Step::Line(points.next()?),
                CanvasVerb::Quad => Step::Quad(points.next()?, points.next()?),
                CanvasVerb::Cubic => Step::Cubic(points.next()?, points.next()?, points.next()?),
                CanvasVerb::Close => Step::Close,
            })
        })
    }

    /// Whether all numbers are finite.
    pub(crate) fn is_finite(&self) -> bool {
        // The sum of products with zero is NaN if any number is not finite.
        self.points
            .iter()
            .fold(0.0f32, |s, p| s + p[0] * 0.0 + p[1] * 0.0)
            == 0.0
    }
}
