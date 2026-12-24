//! Shapes of the CSS `clip-path` property (CSS Masking 1, CSS Shapes 1).

use crate::canvas2d::{add_path, path_bounds, CanvasPath, CanvasVerb};
use crate::geometry::{Affine, CornerRadii, IRect, Point, Rect};
use crate::scan::{add_box, Outline, Rule, Scanner, SpanMask};
use svgtypes::{PathParser, PathSegment, SimplePathSegment, SimplifyingPathParser};

/// Points of one path.
const MAX_POINTS: usize = 1 << 20;

/// The largest radius of an arc in a path.
const MAX_RADIUS: f64 = 1e12;

/// Whether the arcs of a path become few curves. `svgtypes` makes more of them
/// the larger an arc is, without an end, and takes them from the front of a
/// list: one arc to 1e39 never finishes.
pub(crate) fn has_small_arcs(data: &str) -> bool {
    use PathSegment::*;
    if !data.contains(['a', 'A']) {
        return true;
    }
    let (mut at, mut start) = ([0.0f64; 2], [0.0; 2]);
    // Up to an error, as it is drawn.
    for segment in PathParser::from(data).map_while(Result::ok) {
        let from = if segment.is_abs() { [0.0; 2] } else { at };
        let to = |x: f64, y: f64| [from[0] + x, from[1] + y];
        let next = match segment {
            MoveTo { x, y, .. }
            | LineTo { x, y, .. }
            | CurveTo { x, y, .. }
            | SmoothCurveTo { x, y, .. }
            | Quadratic { x, y, .. }
            | SmoothQuadratic { x, y, .. }
            | EllipticalArc { x, y, .. } => to(x, y),
            HorizontalLineTo { x, .. } => [from[0] + x, at[1]],
            VerticalLineTo { y, .. } => [at[0], from[1] + y],
            ClosePath { .. } => start,
        };
        if let EllipticalArc { rx, ry, .. } = segment {
            let (long, short) = (rx.abs().max(ry.abs()), rx.abs().min(ry.abs()));
            // One that does not reach the end grows until it does.
            let grown = (next[0] - at[0]).hypot(next[1] - at[1]) / (2.0 * short);
            // Without a radius it is a line. Not a number is too large as well.
            if short > 0.0 && !(long * grown.max(1.0) <= MAX_RADIUS) {
                return false;
            }
        }
        if let MoveTo { .. } = segment {
            start = next;
        }
        at = next;
    }
    true
}

/// What stays visible of an element: all that any of the parts covers.
///
/// Lengths are in the coordinates of the display list. The functions that make
/// one for a basic shape take points that the reference box has been added to;
/// `inset()` is [`DisplayList::push_clip_rounded_rect`](crate::DisplayList::push_clip_rounded_rect).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClipPath {
    /// One for a basic shape; one per child for an SVG `<clipPath>`. Without
    /// any, nothing is visible.
    pub parts: Vec<ClipPart>,
}

/// A part of a [`ClipPath`].
#[derive(Clone, Debug, PartialEq)]
pub struct ClipPart {
    /// Its outline.
    pub path: CanvasPath,
    /// Whether to fill by the even-odd rule (`evenodd`, `clip-rule`).
    pub even_odd: bool,
    /// From the path to the coordinates of the list.
    pub transform: Affine,
}

impl From<CanvasPath> for ClipPath {
    fn from(path: CanvasPath) -> Self {
        Self::one(path, false)
    }
}

impl Outline for CanvasPath {
    fn move_to(&mut self, x: f32, y: f32) {
        self.verbs.push(CanvasVerb::Move);
        self.points.push([x, y]);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.verbs.push(CanvasVerb::Line);
        self.points.push([x, y]);
    }
    fn cubic_to(&mut self, a: (f32, f32), b: (f32, f32), end: (f32, f32)) {
        self.verbs.push(CanvasVerb::Cubic);
        self.points.extend([a, b, end].map(|p| [p.0, p.1]));
    }
    fn close(&mut self) {
        self.verbs.push(CanvasVerb::Close);
    }
}

impl CanvasPath {
    /// Reads the data of an SVG path. An error ends the path there, as SVG
    /// wants it; the flag tells whether there was one. CSS `path()` is invalid
    /// then. With an arc of astronomical size there is no path.
    pub fn from_svg(data: &str) -> (Self, bool) {
        let mut out = Self::default();
        if !has_small_arcs(data) {
            return (out, true);
        }
        for segment in SimplifyingPathParser::from(data) {
            let Ok(segment) = segment else {
                return (out, true);
            };
            if out.points.len() > MAX_POINTS {
                return (out, true);
            }
            let p = |x: f64, y: f64| (x as f32, y as f32);
            match segment {
                SimplePathSegment::MoveTo { x, y } => {
                    let at = p(x, y);
                    out.move_to(at.0, at.1);
                }
                SimplePathSegment::LineTo { x, y } => {
                    let at = p(x, y);
                    out.line_to(at.0, at.1);
                }
                SimplePathSegment::CurveTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => {
                    out.cubic_to(p(x1, y1), p(x2, y2), p(x, y));
                }
                SimplePathSegment::Quadratic { x1, y1, x, y } => {
                    out.verbs.push(CanvasVerb::Quad);
                    out.points.extend([p(x1, y1), p(x, y)].map(|p| [p.0, p.1]));
                }
                SimplePathSegment::ClosePath => out.close(),
            }
        }
        (out, false)
    }
}

impl ClipPath {
    fn one(path: CanvasPath, even_odd: bool) -> Self {
        Self {
            parts: vec![ClipPart {
                path,
                even_odd,
                transform: Affine::IDENTITY,
            }],
        }
    }

    /// `circle()` with a resolved radius.
    pub fn circle(center: Point, radius: f32) -> Self {
        Self::ellipse(center, radius, radius)
    }

    /// `ellipse()` with resolved radii.
    pub fn ellipse(center: Point, rx: f32, ry: f32) -> Self {
        let mut path = CanvasPath::default();
        let r = Rect::new(center.x - rx, center.y - ry, rx * 2.0, ry * 2.0);
        let radii = CornerRadii::ZERO.map(|_, _| (rx, ry));
        add_box(&mut path, &r, &radii);
        Self::one(path, false)
    }

    /// `polygon()`.
    pub fn polygon(points: &[Point], even_odd: bool) -> Self {
        let mut path = CanvasPath::default();
        for (i, p) in points.iter().take(MAX_POINTS).enumerate() {
            match i {
                0 => path.move_to(p.x, p.y),
                _ => path.line_to(p.x, p.y),
            }
        }
        Self::one(path, even_odd)
    }

    /// `path()`, whose coordinates start at `origin`, the corner of the
    /// reference box. `None` if the data has an error, which makes the
    /// property invalid.
    pub fn svg_path(data: &str, origin: Point, even_odd: bool) -> Option<Self> {
        let (path, error) = CanvasPath::from_svg(data);
        let mut out = Self::one(path, even_odd);
        out.parts[0].transform = Affine::translate(origin.x, origin.y);
        (!error).then_some(out)
    }

    /// Whether a point is inside, for hit testing.
    pub fn contains(&self, p: Point) -> bool {
        // The pixel at 0, 0 is a small square around the point.
        const FINE: f32 = 64.0;
        let ts = Affine::new(FINE, 0.0, 0.0, FINE, 0.5 - p.x * FINE, 0.5 - p.y * FINE);
        let pixel = IRect {
            l: 0,
            t: 0,
            r: 1,
            b: 1,
        };
        self.mask(&mut Scanner::default(), &ts, &pixel, None)
            .is_some_and(|m| m.row(0).first().is_some_and(|s| s.cover >= 128))
    }

    /// The box around all parts in device pixels.
    pub(crate) fn bounds(&self, ts: &Affine) -> IRect {
        self.parts
            .iter()
            .filter(|p| usable(p, ts))
            .map(|p| path_bounds(&p.path, &ts.concat(&p.transform)))
            .fold(IRect::EMPTY, |a, b| a.union(&b))
    }

    /// The coverage in an area, multiplied by an outer mask. `None` if there
    /// is none.
    pub(crate) fn mask(
        &self,
        scanner: &mut Scanner,
        ts: &Affine,
        area: &IRect,
        outer: Option<&SpanMask>,
    ) -> Option<SpanMask> {
        let single = self.parts.len() == 1;
        let mut all: Option<SpanMask> = None;
        for part in self.parts.iter().filter(|p| usable(p, ts)) {
            scanner.begin(&ts.concat(&part.transform), area);
            add_path(scanner, &part.path);
            let rule = match part.even_odd {
                true => Rule::EvenOdd,
                false => Rule::NonZero,
            };
            let mask = SpanMask::new(scanner, area, rule, outer.filter(|_| single));
            all = Some(match all {
                Some(a) => a.union(&mask, area),
                None => mask,
            });
        }
        match outer {
            Some(o) if !single => all.map(|a| a.within(o, area)),
            _ => all,
        }
    }

    pub(crate) fn memory(&self) -> usize {
        let part = |p: &ClipPart| {
            size_of::<ClipPart>() + p.path.verbs.capacity() + p.path.points.capacity() * 8
        };
        size_of::<Self>() + self.parts.iter().map(part).sum::<usize>()
    }
}

fn usable(part: &ClipPart, ts: &Affine) -> bool {
    part.path.is_finite() && ts.concat(&part.transform).is_finite()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn huge_arcs_end_at_once() {
        for data in [
            "M0 0a1 1 0 0 1 1e39 0",
            "M0 0a1e300 5 0 1 1 9 0",
            "M1e200 0A1 1 0 0 1 0 0",
            "M0 0a1e9 1 0 1 1 1e9 1e9",
            "M5 5h1e30z m1 1 A1 1 0 0 1 1e13 0",
        ] {
            assert_eq!(CanvasPath::from_svg(data), (CanvasPath::default(), true));
            assert!(ClipPath::svg_path(data, Point::default(), false).is_none());
            for name in ["d", "s:d"] {
                let ns = "http://www.w3.org/2000/svg";
                let svg = format!("<svg xmlns='{ns}' xmlns:s='{ns}'><path {name}='{data}'/></svg>");
                assert!(crate::ImageStore::default().add(svg.into_bytes()).is_err());
            }
        }
        // The largest that there may be, and large numbers without arcs.
        for data in [
            "M0 0a1e12 1e12 0 1 1 1e9 1e9",
            "M1e30 0zM0 0a1 .01 9 0 1 100 5",
            "M0 0a0 5 0 0 1 1e39 0",
            "M1e30 0h1zl0 1M3 3a1 1 0 0 1 9 9",
        ] {
            let (path, error) = CanvasPath::from_svg(data);
            assert!(
                !error && path.verbs.len() < 200,
                "{data}: {}",
                path.verbs.len()
            );
        }
        assert!(!CanvasPath::from_svg("M0 0L1e39 5").1);
    }

    #[test]
    fn path_data() {
        let (p, error) =
            CanvasPath::from_svg("M10 20 h30 v-5 q1 1 2 2 t3 3 c1,1 2,2 3,3 z m1 1 l1 1");
        assert!(!error);
        use CanvasVerb::*;
        assert_eq!(
            p.verbs,
            [Move, Line, Line, Quad, Quad, Cubic, Close, Move, Line]
        );
        assert_eq!(p.points[1..3], [[40.0, 20.0], [40.0, 15.0]]);
        assert_eq!(p.points[p.points.len() - 1], [12.0, 22.0]);
        // What comes before an error is there.
        let (p, error) = CanvasPath::from_svg("M1 2 L3 4 x");
        assert!(error && p.verbs == [Move, Line]);
        assert!(CanvasPath::from_svg("").0.verbs.is_empty());
        assert!(ClipPath::svg_path("nonsense", Point::default(), false).is_none());
    }

    #[test]
    fn hits() {
        let p = |x, y| Point::new(x, y);
        let c = ClipPath::circle(p(10.0, 10.0), 5.0);
        assert!(c.contains(p(10.0, 10.0)) && c.contains(p(13.4, 13.4)));
        assert!(!c.contains(p(13.7, 13.7)) && !c.contains(p(15.1, 10.0)));
        assert!(!ClipPath::default().contains(p(0.0, 0.0)));
        assert!(!ClipPath::circle(p(10.0, 10.0), 0.0).contains(p(10.0, 10.0)));
        assert!(!c.contains(p(f32::NAN, 0.0)));
    }
}
