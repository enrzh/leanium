//! Shapes as lines: how long they are, and whether a point is in them.

use lean_dom::NodeId;
use lean_paint::{CanvasPath, CanvasVerb};

use super::lengths::length;
use super::{paint_value, Parts};

type Pair = [f64; 2];
/// From where to where.
type Line = (Pair, Pair);

/// Lines made of one path, about.
const MAX_LINES: usize = 400_000;
/// The longest list of points that is read.
const MAX_POINTS: usize = 2 << 20;

#[derive(Clone, Copy, PartialEq)]
enum Cap {
    Butt,
    Round,
    Square,
}

/// Follows the outline of a shape.
/// SEAM: gaps of a dashed line count as part of it.
pub(super) struct Trace {
    /// What is asked for: a point, and how far along the outline.
    point: Pair,
    distance: f64,
    /// How the line is drawn.
    half: f64,
    cap: Cap,
    /// The square of the miter limit, for corners that have one.
    miter: Option<f64>,
    even: bool,
    /// What was found: the whole length, the place at the distance, and how
    /// the point lies.
    length: f64,
    at: Pair,
    winding: i32,
    on_edge: bool,
    in_stroke: bool,
    /// The first and the last line of this part of the path.
    first: Option<Line>,
    last: Option<Line>,
}

impl Trace {
    pub fn in_fill(&self) -> bool {
        self.on_edge || if self.even { self.winding % 2 != 0 } else { self.winding != 0 }
    }

    pub fn in_stroke(&self) -> bool {
        self.in_stroke
    }

    /// How far the point is along a line from its start, and beside it.
    fn beside(&self, (a, b): Line) -> (f64, f64) {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let (px, py) = (self.point[0] - a[0], self.point[1] - a[1]);
        let len = dx.hypot(dy);
        ((px * dx + py * dy) / len, (dx * py - dy * px).abs() / len)
    }

    fn is_close(&self, at: Pair) -> bool {
        self.half > 0.0 && (self.point[0] - at[0]).hypot(self.point[1] - at[1]) <= self.half
    }

    /// A line around the area, also one that is not drawn.
    fn edge(&mut self, a: Pair, b: Pair) {
        if a == b {
            return;
        }
        let [x, y] = self.point;
        let side = (b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0]);
        if a[1] <= y && y < b[1] && side > 0.0 {
            self.winding += 1;
        } else if b[1] <= y && y < a[1] && side < 0.0 {
            self.winding -= 1;
        }
        let (along, gap) = self.beside((a, b));
        let len = (b[0] - a[0]).hypot(b[1] - a[1]);
        self.on_edge |= gap < 1e-6 && (0.0..=len).contains(&along);
    }

    fn line(&mut self, a: Pair, b: Pair) {
        self.edge(a, b);
        let len = (b[0] - a[0]).hypot(b[1] - a[1]);
        // Not a number is no line either.
        if !(len > 0.0 && len.is_finite()) {
            return;
        }
        if let Some(last) = self.last {
            self.corner(last, (a, b));
        }
        self.first.get_or_insert((a, b));
        self.last = Some((a, b));
        let (along, gap) = self.beside((a, b));
        self.in_stroke |= self.half > 0.0 && gap <= self.half && (0.0..=len).contains(&along);
        if self.length < self.distance || self.length == 0.0 {
            let part = ((self.distance - self.length) / len).clamp(0.0, 1.0);
            self.at = [a[0] + (b[0] - a[0]) * part, a[1] + (b[1] - a[1]) * part];
        }
        self.length += len;
    }

    /// Where two lines meet. SEAM: a bevel is as large as a round corner.
    fn corner(&mut self, one: Line, two: Line) {
        self.in_stroke |= self.is_close(two.0);
        let Some(limit) = self.miter else { return };
        let way = |(a, b): Line| {
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let len = dx.hypot(dy);
            (dx / len, dy / len)
        };
        let (u, v) = (way(one), way(two));
        // Twice the square of the cosine of half the angle.
        let open = 1.0 + u.0 * v.0 + u.1 * v.1;
        if open * limit < 2.0 {
            return;
        }
        // In the tip, the point is beside what continues both.
        let ((_, near), (behind, next)) = (self.beside(one), self.beside(two));
        let past = (self.point[0] - two.0[0]) * u.0 + (self.point[1] - two.0[1]) * u.1;
        self.in_stroke |= past >= 0.0 && behind <= 0.0 && near.max(next) <= self.half && self.half > 0.0;
    }

    /// The end of a line whose last piece goes from `from` to `tip`.
    fn tip(&mut self, from: Pair, tip: Pair) {
        self.in_stroke |= match self.cap {
            Cap::Butt => false,
            Cap::Round => self.is_close(tip),
            Cap::Square => {
                let (back, gap) = self.beside((tip, from));
                self.half > 0.0 && gap <= self.half && (-self.half..=0.0).contains(&back)
            }
        };
    }

    /// The end of a part of the path.
    fn finish(&mut self, closed: bool) {
        let (Some(first), Some(last)) = (self.first.take(), self.last.take()) else { return };
        if closed {
            self.corner(last, first);
        } else {
            self.tip(first.1, first.0);
            self.tip(last.0, last.1);
        }
    }

    fn follow(&mut self, path: &CanvasPath) -> Option<()> {
        let mut points = path.points.iter().map(|p| p.map(f64::from));
        let (mut pen, mut start) = ([0.0; 2], [0.0; 2]);
        let steps = (MAX_LINES / path.verbs.len().max(1)).clamp(4, 96);
        for verb in &path.verbs {
            let n = match verb {
                CanvasVerb::Move => {
                    self.edge(pen, start);
                    self.finish(false);
                    pen = points.next()?;
                    start = pen;
                    if self.length == 0.0 {
                        self.at = pen;
                    }
                    continue;
                }
                CanvasVerb::Close => {
                    self.line(pen, start);
                    self.finish(true);
                    pen = start;
                    continue;
                }
                CanvasVerb::Line => 1,
                CanvasVerb::Quad => 2,
                CanvasVerb::Cubic => 3,
            };
            let mut curve = [pen; 4];
            for p in curve.iter_mut().skip(1).take(n) {
                *p = points.next()?;
            }
            // The last one ends where the curve does.
            let between = if n == 1 { 1 } else { steps };
            for i in 1..between {
                let t = i as f64 / steps as f64;
                let mut q = curve;
                for k in (1..=n).rev() {
                    for j in 0..k {
                        let (a, b) = (q[j], q[j + 1]);
                        q[j] = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
                    }
                }
                self.line(pen, q[0]);
                pen = q[0];
            }
            self.line(pen, curve[n]);
            pen = curve[n];
        }
        self.edge(pen, start);
        self.finish(false);
        Some(())
    }
}

/// Overflow invalidates a clip union, while an absent outline adds nothing.
pub(super) enum Outline {
    Overflow,
    Path(String),
}

impl Parts<'_> {
    /// The outline of a shape in its own units, from where SVG lets it start.
    pub(super) fn outline_data(&mut self, node: NodeId) -> Option<Outline> {
        let doc = self.doc;
        let tag = doc.tag_name(node)?;
        let data = match tag {
            "path" => self.data(node),
            "polygon" | "polyline" => {
                let points = doc.attr_by_name(node, "points").filter(|p| p.len() <= MAX_POINTS)?;
                format!("M{points}{}", if tag == "polygon" { "Z" } else { "" })
            }
            "line" => {
                let (x1, y1) = (self.across(node, "x1"), self.down(node, "y1"));
                let (x2, y2) = (self.across(node, "x2"), self.down(node, "y2"));
                format!("M{x1} {y1}L{x2} {y2}")
            }
            "rect" | "circle" | "ellipse" => {
                let r = self.own(node, 0)?;
                let (x, y, w, h) = (r.x, r.y, r.width, r.height);
                if !(w > 0.0 && h > 0.0) {
                    return None;
                }
                // A finite radius can overflow when doubled. Formatting an
                // infinite move would stop parsing before the arc is checked.
                if ![x, y, w, h, r.right(), r.bottom()].into_iter().all(f32::is_finite) {
                    return Some(Outline::Overflow);
                }
                let (rx, ry) = if tag == "rect" { self.radii(node, w, h) } else { (w / 2.0, h / 2.0) };
                if tag != "rect" {
                    format!("M{} {}a{rx} {ry} 0 0 1 -{w} 0a{rx} {ry} 0 0 1 {w} 0Z", x + w, y + ry)
                } else if rx <= 0.0 || ry <= 0.0 {
                    format!("M{x} {y}h{w}v{h}h-{w}Z")
                } else {
                    let (u, v) = (w - 2.0 * rx, h - 2.0 * ry);
                    let arc = format!("a{rx} {ry} 0 0 1");
                    format!("M{} {y}h{u}{arc} {rx} {ry}v{v}{arc} -{rx} {ry}h-{u}{arc} -{rx} -{ry}v-{v}{arc} {rx} -{ry}Z", x + rx)
                }
            }
            _ => return None,
        };
        Some(Outline::Path(data))
    }

    /// The radii of the corners of a rectangle.
    fn radii(&self, node: NodeId, w: f32, h: f32) -> (f32, f32) {
        let rx = self.length(node, "rx", self.around.0).filter(|v| *v >= 0.0);
        let ry = self.length(node, "ry", self.around.1).filter(|v| *v >= 0.0);
        (rx.or(ry).unwrap_or(0.0).min(w / 2.0), ry.or(rx).unwrap_or(0.0).min(h / 2.0))
    }

    /// Half the width of the line around a shape.
    pub(super) fn half_stroke(&self, node: NodeId) -> f32 {
        let width = paint_value(self.doc, self.styles, node, "stroke-width");
        let em = self.styles.get(node).map_or(16.0, |s| s.text.font_size);
        width.and_then(|w| length(&w, self.around.0, em)).unwrap_or(1.0).max(0.0) / 2.0
    }

    pub(super) fn trace(&mut self, node: NodeId, point: Pair, distance: f64) -> Option<Trace> {
        let Outline::Path(data) = self.outline_data(node)? else { return None };
        let path = CanvasPath::from_svg(&data).0;
        // Long ones can be shown many times.
        self.left = self.left.saturating_sub(path.verbs.len() / 100);
        let (doc, styles) = (self.doc, self.styles);
        let paint = |property| paint_value(doc, styles, node, property).unwrap_or_default();
        let limit = paint("stroke-miterlimit").parse::<f64>().unwrap_or(4.0);
        let mut trace = Trace {
            point,
            distance,
            half: f64::from(self.half_stroke(node)),
            cap: match &*paint("stroke-linecap") {
                "round" => Cap::Round,
                "square" => Cap::Square,
                _ => Cap::Butt,
            },
            miter: (paint("stroke-linejoin") == "miter").then_some(limit * limit),
            even: paint("fill-rule") == "evenodd",
            length: 0.0,
            at: [0.0; 2],
            winding: 0,
            on_edge: false,
            in_stroke: false,
            first: None,
            last: None,
        };
        trace.follow(&path)?;
        Some(trace)
    }

    /// `length`, `point` with a distance, `fill` or `stroke` with a point.
    pub(super) fn measure(&mut self, node: NodeId, query: &str) -> Option<String> {
        let mut words = query.split_ascii_whitespace();
        let kind = words.next()?;
        let mut number = || words.next().and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
        let point = [number(), number()];
        let t = self.trace(node, point, point[0])?;
        Some(match kind {
            "length" => t.length.to_string(),
            "point" => format!("{} {}", t.at[0], t.at[1]),
            "fill" => t.in_fill().to_string(),
            "stroke" => t.in_stroke().to_string(),
            _ => return None,
        })
    }
}
