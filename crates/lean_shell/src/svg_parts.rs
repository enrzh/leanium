//! What scripts ask about the parts of inline drawings.
//!
//! `lean_layout` knows an `<svg>` element as one picture (see `svg.rs`). Where
//! the shapes in it are and how they are painted is worked out here from the
//! document, only when someone asks.
//!
//! Lengths are resolved in px and percent. Text follows horizontal runs.

mod metrics;
mod text;
use lean_paint::FontContext;

use lean_dom::{Document, Namespace, NodeId};
use lean_paint::{svg_path_bounds, Affine, Rect};
use lean_style::{Display, Rgba, StyleMap, PAINT_PROPERTIES};

use crate::svg::{matrix, paint_text, work_out};

/// Elements looked at for one box, and how deep.
const MAX_PARTS: usize = 20_000;
const MAX_DEPTH: usize = 120;

/// The numbers of a list as SVG writes it: `1,2-3.5.5` are four.
fn numbers(text: &str) -> Vec<f32> {
    let mut out = Vec::new();
    let mut one = String::new();
    let mut end = |one: &mut String| {
        if let Some(v) = one.parse::<f32>().ok().filter(|v| v.is_finite()) {
            out.push(v);
        }
        one.clear();
    };
    for c in text.chars() {
        let power = one.ends_with(['e', 'E']);
        let starts = matches!(c, '-' | '+') && !power || c == '.' && one.contains(['.', 'e', 'E']);
        let belongs = c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E');
        if starts || !belongs {
            end(&mut one);
        }
        if belongs {
            one.push(c);
        }
    }
    end(&mut one);
    out
}

/// A `transform` attribute, or what [`matrix`] writes.
fn transform(text: &str) -> Affine {
    let mut all = Affine::IDENTITY;
    for step in text.split(')').take(1000) {
        let Some((name, inside)) = step.split_once('(') else { break };
        let name = name.trim_matches(|c: char| c.is_whitespace() || c == ',');
        let tan = |v: f32| v.to_radians().tan();
        let one = match (name, &numbers(inside)[..]) {
            ("translate", [x]) => Affine::translate(*x, 0.0),
            ("translate", [x, y]) => Affine::translate(*x, *y),
            ("scale", [x]) => Affine::scale(*x, *x),
            ("scale", [x, y]) => Affine::scale(*x, *y),
            ("rotate", [a]) => Affine::rotate_degrees(*a),
            ("rotate", [a, x, y]) => {
                Affine::translate(*x, *y).concat(&Affine::rotate_degrees(*a)).concat(&Affine::translate(-x, -y))
            }
            ("skewX", [a]) => Affine::new(1.0, 0.0, tan(*a), 1.0, 0.0, 0.0),
            ("skewY", [a]) => Affine::new(1.0, tan(*a), 0.0, 1.0, 0.0, 0.0),
            ("matrix", [a, b, c, d, e, f]) => Affine::new(*a, *b, *c, *d, *e, *f),
            // One that is wrong makes all of it none.
            _ => return Affine::IDENTITY,
        };
        all = all.concat(&one);
    }
    all
}

fn is_svg(doc: &Document, node: NodeId) -> bool {
    doc.namespace(node) == Some(Namespace::Svg)
}

/// What is in these is only drawn where something refers to it.
fn is_store(tag: &str) -> bool {
    matches!(tag, "defs" | "symbol" | "clipPath" | "mask" | "marker" | "pattern" | "linearGradient" | "radialGradient")
}

/// The four numbers of a `viewBox`.
fn view_box(doc: &Document, svg: NodeId) -> Option<[f32; 4]> {
    let v: [f32; 4] = numbers(doc.attr_by_name(svg, "viewBox")?).try_into().ok()?;
    (v[2] > 0.0 && v[3] > 0.0).then_some(v)
}

/// From the units in an `<svg>` of a size to those around it.
fn view(doc: &Document, svg: NodeId, (w, h): (f32, f32)) -> Affine {
    let Some([x, y, vw, vh]) = view_box(doc, svg) else { return Affine::IDENTITY };
    let (mut sx, mut sy) = (w / vw, h / vh);
    let how = doc.attr_by_name(svg, "preserveAspectRatio").unwrap_or("").trim();
    let (mut dx, mut dy) = (0.0, 0.0);
    if !how.starts_with("none") {
        let s = if how.ends_with("slice") { sx.max(sy) } else { sx.min(sy) };
        (sx, sy) = (s, s);
        let part = |least: &str, most: &str| match () {
            _ if how.contains(least) => 0.0,
            _ if how.contains(most) => 1.0,
            _ => 0.5,
        };
        (dx, dy) = ((w - vw * s) * part("xMin", "xMax"), (h - vh * s) * part("YMin", "YMax"));
    }
    Affine::translate(dx, dy).concat(&Affine::scale(sx, sy)).concat(&Affine::translate(-x, -y))
}

fn applies(tag: &str, name: &str) -> bool {
    match name {
        "cx" | "cy" => matches!(tag, "circle" | "ellipse"),
        "r" => tag == "circle",
        "rx" | "ry" => matches!(tag, "rect" | "ellipse"),
        "x" | "y" | "width" | "height" => matches!(tag, "svg" | "rect" | "image" | "use" | "foreignObject"),
        "d" => tag == "path",
        _ => false,
    }
}

/// CSS geometry in attribute syntax, shared with the SVG image writer.
pub(crate) fn geometry(doc: &Document, styles: &StyleMap, node: NodeId, name: &str) -> Option<String> {
    if !applies(doc.tag_name(node)?, name) { return None; }
    let style = styles.get(node)?;
    if matches!(name, "width" | "height") {
        return lean_style::property_value(style, name).filter(|s| s.ends_with("px") || s.ends_with('%'));
    }
    let key = lean_style::SVG_GEOMETRY.iter().find(|p| p.0 == name)?.1;
    let v = style.custom_property(key)?.trim();
    if name == "d" {
        if v == "none" { return Some(String::new()); }
        let path = v.strip_prefix("path(")?.strip_suffix(')')?.trim();
        let quote = path.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
        return Some(path.strip_prefix(quote)?.strip_suffix(quote)?.to_owned());
    }
    if v == "auto" && matches!(name,"rx" | "ry") { return Some(v.into()); }
    let raw = v.strip_suffix("px").or_else(|| v.strip_suffix('%')).unwrap_or(v);
    let n = raw.parse::<f32>().ok()?;
    (n.is_finite() && (n >= 0.0 || matches!(name,"x" | "y" | "cx" | "cy"))).then(|| v.to_owned())
}

fn geometry_value(doc: &Document, styles: &StyleMap, node: NodeId, name: &str) -> Option<String> {
    let tag = doc.tag_name(node)?;
    if !is_svg(doc,node) || !applies(tag,name) || tag == "svg" && outermost(doc,node).is_none() {
        return None;
    }
    let css = geometry(doc,styles,node,name);
    let v = css.as_deref().or_else(|| doc.attr_by_name(node,name)).unwrap_or("").trim();
    if name == "d" {
        return Some(if v.is_empty() { "none".into() } else { format!("path(\"{v}\")") });
    }
    if v.is_empty() {
        return Some(if matches!(name,"rx" | "ry" | "width" | "height") { "auto" } else { "0px" }.into());
    }
    Some(if v.parse::<f32>().is_ok() { format!("{v}px") } else { v.into() })
}

struct Parts<'a> {
    doc: &'a Document,
    styles: &'a StyleMap,
    /// The size that percentages refer to.
    around: (f32, f32),
    left: usize,
    fonts: Option<&'a FontContext>,
    refs: Vec<NodeId>,
    ids: Option<std::collections::HashMap<&'a str, NodeId>>,
}

impl Parts<'_> {
    fn length(&self, node: NodeId, name: &str, whole: f32) -> Option<f32> {
        let css = geometry(self.doc,self.styles,node,name);
        let v = css.as_deref().or_else(|| self.doc.attr_by_name(node, name))?.trim();
        let v = match v.strip_suffix('%') {
            Some(v) => v.trim().parse::<f32>().ok()? / 100.0 * whole,
            None => v.strip_suffix("px").unwrap_or(v).trim().parse::<f32>().ok()?,
        };
        v.is_finite().then_some(v)
    }

    fn data(&self, node: NodeId) -> std::borrow::Cow<'_, str> {
        geometry(self.doc,self.styles,node,"d").map_or_else(
            || self.doc.attr_by_name(node,"d").unwrap_or("").into(), std::borrow::Cow::Owned)
    }

    fn across(&self, node: NodeId, name: &str) -> f32 {
        self.length(node, name, self.around.0).unwrap_or(0.0)
    }

    fn down(&self, node: NodeId, name: &str) -> f32 {
        self.length(node, name, self.around.1).unwrap_or(0.0)
    }

    /// From the units of an element to those of its parent.
    fn placed(&self, node: NodeId) -> Affine {
        if self.doc.tag_name(node) == Some("svg") {
            let size = |name, whole| self.length(node, name, whole).unwrap_or(whole);
            let size = (size("width", self.around.0), size("height", self.around.1));
            let at = Affine::translate(self.across(node, "x"), self.down(node, "y"));
            return at.concat(&view(self.doc, node, size));
        }
        let own = self.styles.get(node).and_then(|s| matrix(s));
        let own = own.as_deref().or_else(|| self.doc.attr_by_name(node, "transform"));
        own.map_or(Affine::IDENTITY, transform)
    }

    /// The box of a shape or a group in its own units, without its line. `None`
    /// for what has none, or one that nobody knows here.
    fn own(&mut self, node: NodeId, depth: usize) -> Option<Rect> {
        self.left = self.left.checked_sub(1)?;
        if depth > MAX_DEPTH || !is_svg(self.doc, node) {
            return None;
        }
        let round = |x: f32, y: f32, rx: f32, ry: f32| {
            let (rx, ry) = (rx.max(0.0), ry.max(0.0));
            Rect::new(x - rx, y - ry, rx * 2.0, ry * 2.0)
        };
        Some(match self.doc.tag_name(node)? {
            "rect" | "image" | "foreignObject" => Rect::new(
                self.across(node, "x"),
                self.down(node, "y"),
                self.across(node, "width").max(0.0),
                self.down(node, "height").max(0.0),
            ),
            "circle" => {
                let (w, h) = self.around;
                let r = self.length(node, "r", ((w * w + h * h) / 2.0).sqrt()).unwrap_or(0.0);
                round(self.across(node, "cx"), self.down(node, "cy"), r, r)
            }
            "ellipse" => {
                let rx = self.length(node, "rx", self.around.0);
                let ry = self.length(node, "ry", self.around.1);
                let (rx, ry) = (rx.or(ry).unwrap_or(0.0), ry.or(rx).unwrap_or(0.0));
                round(self.across(node, "cx"), self.down(node, "cy"), rx, ry)
            }
            "line" => {
                let (x1, y1) = (self.across(node, "x1"), self.down(node, "y1"));
                let (x2, y2) = (self.across(node, "x2"), self.down(node, "y2"));
                Rect::new(x1.min(x2), y1.min(y2), (x2 - x1).abs(), (y2 - y1).abs())
            }
            "polyline" | "polygon" => {
                let all = numbers(self.doc.attr_by_name(node, "points").unwrap_or(""));
                let points = all.chunks_exact(2).map(|p| Rect::new(p[0], p[1], 0.0, 0.0));
                points.reduce(|a, b| union(&a, &b)).unwrap_or_default()
            }
            "path" => svg_path_bounds(&self.data(node)).unwrap_or_default(),
            "text" | "tspan" | "textPath" => self.text(node)?.bounds(),
            "use" => self.instance(node, depth)?,
            "g" | "a" | "switch" | "svg" | "defs" | "symbol" => {
                let doc = self.doc;
                let mut all: Option<Rect> = None;
                for n in doc.children(node) {
                    if self.left == 0 { break; }
                    let hidden = self.styles.get(n).is_some_and(|s| s.layout.display == Display::None);
                    if hidden || doc.tag_name(n).is_none_or(is_store) {
                        continue;
                    }
                    let empty = matches!(doc.tag_name(n), Some("g" | "a" | "switch" | "svg")) && doc.first_child(n).is_none();
                    let Some(r) = self.own(n, depth + 1).filter(|_| !empty) else { continue };
                    let r = self.placed(n).map_rect(&r);
                    all = Some(all.map_or(r, |a| union(&a, &r)));
                }
                all.unwrap_or_default()
            }
            _ => return None,
        })
    }
}

/// The box around both, also if they have no area.
fn union(a: &Rect, b: &Rect) -> Rect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Rect::new(x, y, a.right().max(b.right()) - x, a.bottom().max(b.bottom()) - y)
}

/// The `<svg>` that is a box of the page, for something inside of it.
fn outermost(doc: &Document, node: NodeId) -> Option<NodeId> {
    let inside = doc.ancestors(node).take_while(|n| is_svg(doc, *n));
    inside.last().filter(|n| is_svg(doc, node) && doc.tag_name(*n) == Some("svg"))
}

fn parts<'a>(doc: &'a Document, styles: &'a StyleMap, svg: NodeId, size: (f32, f32)) -> Parts<'a> {
    let around = view_box(doc, svg).map_or(size, |v| (v[2], v[3]));
    Parts { doc, styles, around, left: MAX_PARTS, fonts: None, refs: Vec::new(), ids: None }
}

/// Where a part of a drawing is, for `getBoundingClientRect`. `place` tells
/// where the content box of the `<svg>` begins, how much larger it is shown than
/// it is, and its size.
pub(crate) fn seen(
    fonts: Option<&FontContext>,
    doc: &Document,
    styles: &StyleMap,
    node: NodeId,
    place: impl FnOnce(NodeId) -> Option<([f32; 4], (f32, f32))>,
) -> Option<Rect> {
    let svg = outermost(doc, node)?;
    let ([x, y, sx, sy], size) = place(svg)?;
    let mut p = parts(doc, styles, svg, size);
    p.fonts = fonts;
    let mut all = Affine::IDENTITY;
    for n in std::iter::once(node).chain(doc.ancestors(node)).take_while(|n| *n != svg) {
        let hidden = styles.get(n).is_none_or(|s| s.layout.display == Display::None);
        if hidden || doc.tag_name(n).is_none_or(is_store) {
            return None;
        }
        all = p.placed(n).concat(&all);
    }
    let own = p.own(node, 0)?;
    let from = Affine::new(sx, 0.0, 0.0, sy, x, y).concat(&view(doc, svg, size));
    Some(from.concat(&all).map_rect(&own))
}

/// Resolve text cells and instances inside the layout image in paint order.
pub(crate) fn hits(
    doc: &Document, styles: &StyleMap, fonts: &FontContext, svg: NodeId,
    ([x,y,sx,sy],size): ([f32;4],(f32,f32)), point: (f32,f32),
) -> Vec<NodeId> {
    let mut p = parts(doc,styles,svg,size);
    p.fonts = Some(fonts);
    let from = Affine::new(sx,0.0,0.0,sy,x,y).concat(&view(doc,svg,size));
    let mut hits = Vec::new();
    for n in doc.descendants(svg).take(MAX_PARTS) {
        if p.left == 0 { break; }
        if !matches!(doc.tag_name(n), Some("text" | "use")) { continue; }
        let mut m = Affine::IDENTITY;
        let mut shown = true;
        for a in std::iter::once(n).chain(doc.ancestors(n)).take_while(|a| *a != svg) {
            if p.left == 0 || doc.tag_name(a).is_none_or(is_store) || styles.get(a).is_none_or(|s| s.layout.display == Display::None) {
                shown = false;
                break;
            }
            p.left -= 1;
            m = p.placed(a).concat(&m);
        }
        if !shown { continue; }
        let m = from.concat(&m);
        let det = m.a*m.d-m.b*m.c;
        if det == 0.0 { continue; }
        let (u,v) = (point.0-m.e,point.1-m.f);
        let (x,y) = ((m.d*u-m.c*v)/det,(m.a*v-m.b*u)/det);
        let hit = if doc.tag_name(n) == Some("text") {
            p.text(n).and_then(|t| t.hit(x,y))
        } else {
            p.own(n,0).filter(|r| x >= r.x && x < r.right() && y >= r.y && y < r.bottom()).map(|_| n)
        };
        if let Some(h) = hit.filter(|h| styles.get(*h).is_some_and(|s| s.text.visibility == lean_style::Visibility::Visible
            && s.text.pointer_events != lean_style::PointerEvents::None)) {
            hits.push(h);
        }
    }
    hits
}

/// Script queries, with layout dimensions even for percentage lengths.
pub(crate) fn query(
    fonts: Option<&FontContext>,
    doc: &Document, styles: &StyleMap, node: NodeId, property: &str,
    place: impl FnOnce(NodeId) -> Option<([f32; 4], (f32, f32))>,
) -> Option<String> {
    if !is_svg(doc, node) { return None; }
    let svg = outermost(doc, node).unwrap_or(node);
    let drawing = place(svg);
    let size = drawing.map_or((300.0, 150.0), |d| d.1);
    let mut p = parts(doc, styles, svg, size);
    p.fonts = fonts;
    if property == "-lean-bbox" {
        let r = p.own(node, 0)?;
        return Some(format!("{} {} {} {}", r.x, r.y, r.width, r.height));
    }
    let q = property.strip_prefix("-lean-svg ")?;
    if let Some(args) = q.strip_prefix("text ") {
        return p.text(node)?.answer(args);
    }
    if !matches!(q, "ctm" | "screen") {
        return p.measure(node, q);
    }
    let ([x,y,sx,sy], _) = drawing?;
    let mut m = Affine::IDENTITY;
    let mut viewport = svg;
    for n in std::iter::once(node).chain(doc.ancestors(node)).take_while(|n| *n != svg) {
        if q == "ctm" && doc.tag_name(n) == Some("svg") {
            viewport = n;
            break;
        }
        m = p.placed(n).concat(&m);
    }
    let size = if viewport == svg { size } else {
        (p.length(viewport,"width",p.around.0).unwrap_or(p.around.0),
         p.length(viewport,"height",p.around.1).unwrap_or(p.around.1))
    };
    m = view(doc, viewport, size).concat(&m);
    if q == "screen" {
        m = Affine::new(sx,0.0,0.0,sy,x,y).concat(&m);
    }
    Some(format!("{} {} {} {} {} {}",m.a,m.b,m.c,m.d,m.e,m.f))
}

/// `getBBox`, as four numbers.
pub(crate) fn own_box(doc: &Document, styles: &StyleMap, node: NodeId) -> Option<String> {
    let svg = outermost(doc, node).unwrap_or(node);
    // SEAM: without a `viewBox`, percentages would refer to the size of the
    // box.
    let r = parts(doc, styles, svg, (300.0, 150.0)).own(node, 0)?;
    Some(format!("{} {} {} {}", r.x, r.y, r.width, r.height))
}

fn color(c: Rgba) -> String {
    if c.a == 255 {
        return format!("rgb({}, {}, {})", c.r, c.g, c.b);
    }
    let a = f32::from(c.a) / 255.0;
    let short = (a * 100.0).round() / 100.0;
    let same = (short * 255.0).round() as u8 == c.a;
    let a = if same { short } else { (a * 1000.0).round() / 1000.0 };
    format!("rgba({}, {}, {}, {a})", c.r, c.g, c.b)
}

/// The computed value of one of the [`PAINT_PROPERTIES`]. `None` if the
/// property is another one.
pub(crate) fn paint_value(doc: &Document, styles: &StyleMap, node: NodeId, property: &str) -> Option<String> {
    if !PAINT_PROPERTIES.iter().any(|p| p.0 == property) {
        return geometry_value(doc, styles, node, property);
    }
    let usual = match property {
        "fill" | "stop-color" => "rgb(0, 0, 0)",
        "stroke" | "stroke-dasharray" => "none",
        "stroke-width" => "1px",
        "stroke-dashoffset" => "0px",
        "stroke-miterlimit" => "4",
        "stroke-linecap" => "butt",
        "stroke-linejoin" => "miter",
        "fill-rule" | "clip-rule" => "nonzero",
        "text-anchor" => "start",
        "dominant-baseline" => "auto",
        _ => "1",
    };
    let text = paint_text(doc, styles, node, property).unwrap_or_default();
    let low = text.to_ascii_lowercase();
    let px = |v: &str| {
        let v = v.trim();
        match v.parse::<f32>() {
            Ok(n) if n.is_finite() => format!("{n}px"),
            _ => v.to_owned(),
        }
    };
    let value = match property {
        "fill" | "stroke" | "stop-color" => match &*low {
            "" => None,
            "none" if property != "stop-color" => Some("none".into()),
            "transparent" => Some("rgba(0, 0, 0, 0)".into()),
            _ if low.starts_with("url(") => text[4..].split(')').next().map(|link| {
                let link = link.trim().trim_matches(['"', '\'']);
                format!("url(\"{link}\")")
            }),
            _ => {
                let current = styles.get(node).map_or(Rgba::BLACK, |s| s.text.color);
                match &*low {
                    "currentcolor" => Some(current),
                    _ => work_out(&text, current),
                }
                .map(color)
            }
        },
        "stroke-width" | "stroke-dashoffset" => Some(px(&low)),
        "stroke-dasharray" => {
            let all = low.split(|c: char| c.is_whitespace() || c == ',').filter(|v| !v.is_empty());
            Some(all.take(1000).map(|v| if v == "none" { v.to_owned() } else { px(v) }).collect::<Vec<_>>().join(", "))
        }
        "fill-opacity" | "stroke-opacity" | "stop-opacity" => {
            let v = match low.strip_suffix('%') {
                Some(v) => v.parse::<f32>().ok().map(|v| v / 100.0),
                None => low.parse::<f32>().ok(),
            };
            v.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0).to_string())
        }
        _ => Some(low),
    };
    Some(value.filter(|v| !v.is_empty()).unwrap_or_else(|| usual.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with<R>(html: &str, f: impl FnOnce(&Document, &StyleMap, &dyn Fn(&str) -> NodeId) -> R) -> R {
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let styles = lean_style::compute_styles(&doc, &lean_style::StyleContext::new(800.0, 600.0));
        let find = |id: &str| doc.descendants(doc.root()).find(|n| doc.attr_by_name(*n, "id") == Some(id)).unwrap();
        f(&doc, &styles, &find)
    }

    const DRAWING: &str = "<style>.s{stroke:rgb(1,2,3)}</style>
        <svg id=s width=200 height=100 viewBox='0 0 100 100'><g id=g transform='translate(10 5)'>
        <rect id=r x=1 y=2 width=20 height=10 fill=red stroke-width=4 class=s /><circle id=c cx=40 cy=40 r=5 transform='scale(2)' />
        <path id=pa d='M0 0C0 30 30 30 30 0' fill='url(#a)' stroke-dasharray='2 3'/></g>
        <line id=l x1=0 y1=90 x2=50 y2=90 stroke=currentColor stroke-width=2 />
        <polygon id=po points='1,1 5,9 2,20' transform='rotate(45)' style='fill:none'/><g id=e></g>
        <defs><rect id=dr width=5 height=5 /></defs><rect id=pc width='50%' height='10%' fill-opacity=.5 /><text id=t>x</text></svg>";

    /// Measured in Chrome with an `<svg>` at 10, 20 with 5 px of edges.
    #[test]
    fn metrics_in_user_and_screen_units() {
        with(DRAWING, |doc, styles, find| {
            let ask = |id, q| query(None, doc, styles, find(id), q, |_| Some(([15.0,25.0,1.0,1.0],(200.0,100.0)))).unwrap();
            assert_eq!(ask("r","-lean-svg ctm"), "1 0 0 1 60 5");
            assert_eq!(ask("r","-lean-svg screen"), "1 0 0 1 75 30");
            assert_eq!(ask("r","-lean-svg length"), "60");
            assert_eq!(ask("l","-lean-svg point 55"), "50 90");
            assert_eq!(ask("r","-lean-svg fill 4 5"), "true");
            assert_eq!(ask("l","-lean-svg stroke 25 90"), "true");
            assert_eq!(ask("l","-lean-svg stroke 25 92"), "false");
            assert!((ask("pa","-lean-svg length").parse::<f64>().unwrap()-60.0).abs()<0.01);
        });
    }

    #[test]
    fn shapes_have_a_place() {
        with(DRAWING, |doc, styles, find| {
            let place = |_| Some(([15.0, 25.0, 1.0, 1.0], (200.0, 100.0)));
            for (id, want) in [
                ("g", [75.0, 30.0, 90.0, 90.0]),
                ("r", [76.0, 32.0, 20.0, 10.0]),
                ("c", [145.0, 100.0, 20.0, 20.0]),
                ("pa", [75.0, 30.0, 30.0, 22.5]),
                ("l", [65.0, 115.0, 50.0, 0.0]),
                ("po", [51.56, 26.41, 16.26, 16.26]),
                ("e", [65.0, 25.0, 0.0, 0.0]),
                ("pc", [65.0, 25.0, 50.0, 10.0]),
            ] {
                let r = seen(None, doc, styles, find(id), place).unwrap();
                let got = [r.x, r.y, r.width, r.height];
                assert!(got.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.02), "{id}: {got:?}");
            }
            for id in ["dr", "t", "s"] {
                assert!(seen(None, doc, styles, find(id), place).is_none(), "{id}");
            }
            assert_eq!(own_box(doc, styles, find("r")).unwrap(), "1 2 20 10");
            assert_eq!(own_box(doc, styles, find("dr")).unwrap(), "0 0 5 5");
            assert_eq!(own_box(doc, styles, find("g")).unwrap(), "0 0 90 90");
        });
    }

    #[test]
    fn views_are_cut_or_fit() {
        let html = "<svg id=s viewBox='5 5 20 10' preserveAspectRatio='xMinYMax slice'><rect id=q x=5 y=5 width=10 height=10 /></svg>";
        with(html, |doc, styles, find| {
            let r = seen(None, doc, styles, find("q"), |_| Some(([300.0, 20.0, 1.0, 1.0], (50.0, 50.0)))).unwrap();
            assert_eq!([r.x, r.y, r.width, r.height], [300.0, 20.0, 50.0, 50.0]);
        });
    }

    #[test]
    fn text_and_instances_share_layout_and_hits() {
        with("<svg id=s><defs><rect id=r width=10 height=8 /></defs><use id=u href='#r' x=5 y=6 /><text id=t x=20 y=40>Wi<tspan id=b x=90>ab</tspan></text></svg>", |doc,styles,find| {
            let fonts = FontContext::new();
            let drawing = ([1.0,2.0,1.0,1.0],(200.0,100.0));
            let ask = |id,q| query(Some(&fonts),doc,styles,find(id),q,|_| Some(drawing)).unwrap();
            assert_eq!(ask("u","-lean-bbox"), "5 6 10 8");
            assert_eq!(ask("t","-lean-svg text count"), "4");
            assert_eq!(ask("b","-lean-svg text start 0"), "90 40");
            let width = ask("b","-lean-svg text length 0 2").parse::<f32>().unwrap();
            let r = seen(Some(&fonts),doc,styles,find("b"),|_| Some(drawing)).unwrap();
            assert!(width>0.0 && (r.width-width).abs()<0.01 && r.x == 91.0);
            let at = |xy| hits(doc,styles,&fonts,find("s"),drawing,xy);
            assert_eq!(at((8.0,10.0)), [find("u")]);
            assert_eq!(at((92.0,41.0)), [find("b")]);
        });
    }

    #[test]
    fn geometry_cascades_without_inheritance() {
        with("<style>g{r:30px}circle{cx:var(--x);cy:4px}#c{r:2px}ellipse{rx:4px;ry:2px}</style><svg style='--x:10px'><g><circle id=c r=3 /><circle id=b r=1 /><ellipse id=e /></g></svg>", |doc,styles,find| {
            assert_eq!(own_box(doc,styles,find("c")).as_deref(), Some("8 2 4 4"));
            assert_eq!(own_box(doc,styles,find("e")).as_deref(), Some("-4 -2 8 4"));
            assert_eq!(paint_value(doc,styles,find("b"),"r").as_deref(), Some("1px"));
        });
    }

    #[test]
    fn paint_is_told_as_computed() {
        with(DRAWING, |doc, styles, find| {
            for (id, property, want) in [
                ("r", "fill", "rgb(255, 0, 0)"),
                ("r", "stroke", "rgb(1, 2, 3)"),
                ("r", "stroke-width", "4px"),
                ("c", "fill", "rgb(0, 0, 0)"),
                ("c", "stroke", "none"),
                ("pa", "fill", "url(\"#a\")"),
                ("pa", "stroke-dasharray", "2px, 3px"),
                ("l", "stroke", "rgb(0, 0, 0)"),
                ("po", "fill", "none"),
                ("pc", "fill-opacity", "0.5"),
                ("pc", "stroke-linejoin", "miter"),
                ("pc", "stop-color", "rgb(0, 0, 0)"),
            ] {
                assert_eq!(paint_value(doc, styles, find(id), property).as_deref(), Some(want), "{id} {property}");
            }
            assert_eq!(paint_value(doc, styles, find("r"), "color"), None);
        });
    }

    #[test]
    fn numbers_and_transforms_are_read() {
        assert_eq!(numbers("1,2-3.5.5 1e-2x"), [1.0, 2.0, -3.5, 0.5, 0.01]);
        assert!(numbers("").is_empty());
        let r = transform("translate(3) , scale(2 4)\nrotate(90 1 1)").map_rect(&Rect::new(0.0, 0.0, 1.0, 1.0));
        assert!([r.x - 5.0, r.y, r.width - 2.0, r.height - 4.0].iter().all(|v| v.abs() < 1e-3), "{r:?}");
        assert_eq!(transform("scale(2) nonsense(1)"), Affine::IDENTITY);
    }
}
