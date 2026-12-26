//! Walk local contours, keeping moves separate and closing open contours for fill alone.
use super::*;
use lean_paint::{CanvasPath, CanvasVerb};

type Pair = [f64; 2];

struct Measure {
    point: Pair,
    distance: f64,
    length: f64,
    at: Pair,
    winding: i32,
    edge: bool,
    stroke: bool,
    half: f64,
    round: bool,
}

impl Measure {
    fn line(&mut self, [x, y]: Pair, [u, v]: Pair, implicit: bool) {
        let (dx, dy) = (u - x, v - y);
        let len = dx.hypot(dy);
        if len == 0.0 { return; }
        let [px, py] = self.point;
        let cross = dx * (py - y) - dy * (px - x);
        if (y <= py && py < v && cross > 0.0) || (v <= py && py < y && cross < 0.0) {
            self.winding += if v > y { 1 } else { -1 };
        }
        let t = ((px - x) * dx + (py - y) * dy) / (len * len);
        let near = t.clamp(0.0, 1.0);
        let gap = (px - x - near * dx).hypot(py - y - near * dy);
        self.edge |= gap < 1e-6;
        if implicit { return; }
        self.stroke |= self.half > 0.0 && gap <= self.half && (self.round || t == near);
        if self.length < self.distance || self.length == 0.0 {
            let f = ((self.distance - self.length) / len).clamp(0.0, 1.0);
            self.at = [x + dx * f, y + dy * f];
        }
        self.length += len;
    }

    fn walk(&mut self, path: CanvasPath) -> Option<()> {
        let mut points = path.points.into_iter().map(|p| p.map(f64::from));
        let mut pen = [0.0; 2];
        let mut start = pen;
        let mut budget = 500_000usize;
        for verb in path.verbs {
            let n = match verb {
                CanvasVerb::Move => {
                    self.line(pen, start, true);
                    pen = points.next()?;
                    start = pen;
                    if self.length == 0.0 { self.at = pen; }
                    continue;
                }
                CanvasVerb::Close => {
                    self.line(pen, start, false);
                    pen = start;
                    continue;
                }
                CanvasVerb::Line => 1,
                CanvasVerb::Quad => 2,
                CanvasVerb::Cubic => 3,
            };
            let mut curve = [pen; 4];
            for p in curve.iter_mut().skip(1).take(n) { *p = points.next()?; }
            let steps = if n == 1 { 1 } else { 96 };
            budget = budget.checked_sub(steps)?;
            for i in 1..=steps {
                let t = i as f64 / steps as f64;
                let mut q = curve;
                for k in (1..=n).rev() {
                    for j in 0..k {
                        for axis in 0..2 {
                            q[j][axis] = q[j][axis] * (1.0 - t) + q[j + 1][axis] * t;
                        }
                    }
                }
                self.line(pen, q[0], false);
                pen = q[0];
            }
        }
        self.line(pen, start, true);
        Some(())
    }
}

impl Parts<'_> {
    fn contour(&mut self, node: NodeId) -> Option<CanvasPath> {
        let tag = self.doc.tag_name(node)?;
        let data = match tag {
            "path" => return Some(CanvasPath::from_svg(&self.data(node)).0),
            "polygon" | "polyline" => {
                let points = self.doc.attr_by_name(node, "points")?;
                if points.len() > 2_000_000 { return None; }
                format!("M{points}{}", if tag == "polygon" { "Z" } else { "" })
            }
            "line" => format!("M{} {}L{} {}", self.across(node,"x1"), self.down(node,"y1"), self.across(node,"x2"), self.down(node,"y2")),
            "rect" | "circle" | "ellipse" => {
                let r = self.own(node, 0)?;
                let (x,y,w,h) = (r.x,r.y,r.width,r.height);
                if w <= 0.0 || h <= 0.0 { return None; }
                if tag != "rect" {
                    let (a,b) = (w/2.0,h/2.0);
                    format!("M{} {}a{a} {b} 0 0 1 -{w} 0a{a} {b} 0 0 1 {w} 0Z", x+w,y+b)
                } else {
                    let a = self.length(node,"rx",self.around.0);
                    let b = self.length(node,"ry",self.around.1);
                    let (a,b) = (a.or(b).unwrap_or_default().min(w/2.0), b.or(a).unwrap_or_default().min(h/2.0));
                    if a <= 0.0 || b <= 0.0 {
                        format!("M{x} {y}h{w}v{h}h-{w}Z")
                    } else {
                        let arc = format!("a{a} {b} 0 0 1");
                        let (u,v) = (w-2.0*a,h-2.0*b);
                        format!("M{} {y}h{u}{arc} {a} {b}v{v}{arc} -{a} {b}h-{u}{arc} -{a} -{b}v-{v}{arc} {a} -{b}Z",x+a)
                    }
                }
            }
            _ => return None,
        };
        Some(CanvasPath::from_svg(&data).0)
    }

    pub(super) fn measure(&mut self, node: NodeId, query: &str) -> Option<String> {
        let mut args = query.split_ascii_whitespace();
        let kind = args.next()?;
        let mut number = || args.next().and_then(|v| v.parse::<f64>().ok()).unwrap_or_default();
        let point = [number(), number()];
        let paint = |key| paint_value(self.doc, self.styles, node, key);
        let mut m = Measure {
            point, distance: point[0], length: 0.0, at: [0.0;2], winding: 0, edge: false, stroke: false,
            half: paint("stroke-width")?.trim_end_matches("px").parse::<f64>().unwrap_or(1.0)/2.0,
            round: paint("stroke-linecap").as_deref() == Some("round"),
        };
        let even = paint("fill-rule").as_deref() == Some("evenodd");
        m.walk(self.contour(node)?)?;
        Some(match kind {
            "length" => m.length.to_string(),
            "point" => format!("{} {}",m.at[0],m.at[1]),
            "fill" => (m.edge || if even { m.winding % 2 != 0 } else { m.winding != 0 }).to_string(),
            "stroke" => m.stroke.to_string(),
            _ => return None,
        })
    }
}
