//! What scripts ask about the parts of inline drawings.
//!
//! `lean_layout` knows an `<svg>` element as one picture (see `svg.rs`). Where
//! the shapes in it are and how they are painted is worked out here from the
//! document, only when someone asks.
//!
//! Lengths are in `lengths`, how far a shape reaches in `metrics`, characters in
//! `text`, and what is under the pointer in `hits`.

mod hits;
mod lengths;
mod metrics;
mod text;

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::BuildHasher;

use lean_dom::{Document, Namespace, NodeId};
use lean_layout::{ImageResolver, NoImages};
use lean_paint::{svg_path_bounds, Affine, FontContext, Rect};
use lean_style::{Display, Rgba, StyleMap, PAINT_PROPERTIES};

use crate::svg::{matrix, paint_text, paint_text_checked, work_out, Work};

pub(crate) use hits::hits;
pub(crate) use lengths::{geometry, length, whole};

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

struct Parts<'a> {
    doc: &'a Document,
    styles: &'a StyleMap,
    /// The size that percentages refer to.
    around: (f32, f32),
    /// How much may still be looked at.
    left: usize,
    /// Without them, texts have no box.
    fonts: Option<&'a FontContext>,
    images: &'a dyn ImageResolver,
    blocks: Option<&'a crate::svg::foreign::Blocks>,
    blocks_left: usize,
    /// What the instances around the element show.
    refs: Vec<NodeId>,
    /// The elements with an id, once someone has asked.
    ids: Option<HashMap<&'a str, NodeId>>,
}

impl Parts<'_> {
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
                let r = self.length(node, "r", whole("r", (w, h))).unwrap_or(0.0);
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
                let points = self.doc.attr_by_name(node, "points").unwrap_or("");
                self.left = self.left.saturating_sub(points.len() / 1000);
                let all = numbers(points);
                let points = all.chunks_exact(2).map(|p| Rect::new(p[0], p[1], 0.0, 0.0));
                points.reduce(|a, b| union(&a, &b)).unwrap_or_default()
            }
            "path" => {
                let data = self.data(node);
                // Long ones can be shown many times.
                self.left = self.left.saturating_sub(data.len() / 1000);
                path_box(&data)
            }
            "text" | "tspan" | "textPath" => self.text(node)?.bounds(),
            "use" => self.instance(node, depth)?,
            "g" | "a" | "switch" | "svg" | "defs" | "symbol" => {
                let doc = self.doc;
                let mut all: Option<Rect> = None;
                for n in doc.children(node) {
                    if self.left == 0 {
                        break;
                    }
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

/// The box around the data of a path: 12 ms for 2 MB. The pointer asks for those of a whole map each time it
/// moves, so those of long ones are kept. They are found by what the data is, so that a change
/// needs no word here.
fn path_box(data: &str) -> Rect {
    /// Shorter ones are read as fast as they are looked up.
    const LONG: usize = 200;
    const MOST: usize = 16_384;
    thread_local! {
        static KNOWN: RefCell<HashMap<(u64, usize), Rect>> = RefCell::default();
    }
    let read = || svg_path_bounds(data).unwrap_or_default();
    if data.len() < LONG {
        return read();
    }
    KNOWN.with_borrow_mut(|known| {
        let key = (known.hasher().hash_one(data), data.len());
        if known.len() >= MOST && !known.contains_key(&key) {
            known.clear();
        }
        *known.entry(key).or_insert_with(read)
    })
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
    in_view(doc, styles, around)
}

fn in_view<'a>(doc: &'a Document, styles: &'a StyleMap, around: (f32, f32)) -> Parts<'a> {
    Parts {
        doc,
        styles,
        around,
        left: MAX_PARTS,
        fonts: None,
        images: &NoImages,
        blocks_left: 64,
        blocks: None,
        refs: Vec::new(),
        ids: None,
    }
}

/// Account for each visit before any attribute is trimmed, copied or
/// parsed. Include empty slots (attribute lookup is linear), stylesheet
/// geometry and the computed operations that matrix() will serialize.
fn clip_input(doc: &Document, styles: &StyleMap, node: NodeId, work: &mut Work<'_>) -> Option<()> {
    for attr in doc.attrs(node) {
        work.charge(attr.value.len().div_ceil(4).max(1))?;
    }
    if let Some(style) = styles.get(node) {
        for (_, key) in lean_style::SVG_GEOMETRY {
            work.property(style, key)?;
        }
        for step in style.transforms() {
            work.bytes(std::mem::size_of_val(step))?;
        }
    }
    Some(())
}

fn has_clip_text(doc: &Document, styles: &StyleMap, node: NodeId, work: &mut Work<'_>, depth: usize) -> Option<bool> {
    if depth > MAX_DEPTH {
        return None;
    }
    // Visibility is inherited but can be overridden on a descendant.
    let visible = !styles.get(node).is_some_and(|s| s.text.visibility != lean_style::Visibility::Visible);
    for child in doc.children(node) {
        work.charge(1)?;
        if visible && doc.is_text(child) {
            let text = doc.text(child)?;
            work.bytes(text.len())?;
            if text.contains(|c| !matches!(c, ' ' | '\t' | '\n' | '\r')) {
                return Some(true);
            }
        } else if matches!(doc.tag_name(child), Some("tspan" | "a" | "textPath"))
            && !styles.get(child).is_some_and(|s| s.layout.display == Display::None)
            && has_clip_text(doc, styles, child, work, depth + 1)?
        {
            return Some(true);
        }
    }
    Some(false)
}

/// Geometry of an HTML box's SVG clip, before placement on the page.
pub(crate) fn html_clip(
    doc: &Document,
    styles: &StyleMap,
    clip: NodeId,
    size: (f32, f32),
    budget: &mut usize,
    find: impl Fn(&str) -> Option<NodeId>,
) -> Option<lean_paint::ClipPath> {
    let mut work = Work::Limited(budget);
    clip_input(doc, styles, clip, &mut work)?;
    let relative = doc.attr_by_name(clip, "clipPathUnits") == Some("objectBoundingBox");
    let mut p = in_view(doc, styles, if relative { (1.0, 1.0) } else { size });
    let mut base = p.placed(clip);
    if relative {
        base = Affine::scale(size.0, size.1).concat(&base);
    }
    let mut path = lean_paint::ClipPath::default();
    for child in doc.children(clip) {
        work.charge(1)?;
        let visible = |n| is_svg(doc, n) && !styles.get(n).is_some_and(|s| {
            s.layout.display == Display::None
                || doc.tag_name(n) != Some("text") && s.text.visibility != lean_style::Visibility::Visible
        });
        if !visible(child) {
            continue;
        }
        clip_input(doc, styles, child, &mut work)?;
        let mut transform = base.concat(&p.placed(child));
        // A clip's use may reference a shape directly, never another use.
        let shape = if doc.tag_name(child) == Some("use") {
            let href = doc.attr_by_name(child, "href")
                .or_else(|| doc.attr_ns(child, Namespace::XLink, lean_dom::atoms::HREF));
            let Some(target) = href.and_then(|s| s.trim().strip_prefix('#')).and_then(&find).filter(|&n| visible(n)) else {
                continue;
            };
            clip_input(doc, styles, target, &mut work)?;
            let at = Affine::translate(p.across(child, "x"), p.down(child, "y"));
            transform = transform.concat(&at).concat(&p.placed(target));
            target
        } else {
            child
        };
        // A missing glyph outline is not an empty clip. A partial union
        // would also hide the text, so fall back for both paint and hits.
        if doc.tag_name(shape) == Some("text") && has_clip_text(doc, styles, shape, &mut work, 0)? {
            return None;
        }
        // A zero-area shape can legitimately have no outline. Never call
        // own() with no parts left: its None would discard just this child.
        if p.left == 0 {
            return None;
        }
        let data = match p.outline_data(shape) {
            Some(metrics::Outline::Path(data)) => data,
            Some(metrics::Outline::Overflow) => return None,
            None => continue,
        };
        let (outline, error) = lean_paint::CanvasPath::from_svg(&data);
        // SVG keeps the prefix on syntax errors. An arc rejected by the
        // renderer instead invalidates the entire union, even for hits.
        if error && !lean_paint::has_small_arcs(&data) {
            return None;
        }
        work.charge(outline.points.len() + outline.verbs.len())?;
        let mut rule = paint_text_checked(doc, styles, shape, "clip-rule", &mut work)?;
        if shape != child && rule.is_none() {
            rule = paint_text_checked(doc, styles, child, "clip-rule", &mut work)?;
        }
        path.parts.push(lean_paint::ClipPart {
            path: outline,
            even_odd: rule.as_deref() == Some("evenodd"),
            transform,
        });
    }
    Some(path)
}

/// The same geometry as for SVG shape queries, in the writer's viewport.
pub(crate) fn foreign_box(
    doc: &Document,
    styles: &StyleMap,
    node: NodeId,
    around: (f32, f32),
) -> Option<Rect> {
    in_view(doc, styles, around).own(node, 0)
}

/// Where a part of a drawing is, for `getBoundingClientRect`. `place` tells
/// where the content box of the `<svg>` begins, how much larger it is shown than
/// it is, and its size.
pub(crate) fn seen(
    blocks: &crate::svg::foreign::Blocks,
    images: &dyn ImageResolver,
    fonts: Option<&FontContext>,
    doc: &Document,
    styles: &StyleMap,
    node: NodeId,
    place: impl FnOnce(NodeId) -> Option<([f32; 4], (f32, f32))>,
) -> Option<Rect> {
    let target = node;
    let node = if is_svg(doc, node) {
        node
    } else {
        doc.ancestors(node)
            .find(|n| is_svg(doc, *n))
            .filter(|n| doc.tag_name(*n) == Some("foreignObject"))?
    };
    let svg = outermost(doc, node)?;
    let ([x, y, sx, sy], size) = place(svg)?;
    let mut p = parts(doc, styles, svg, size);
    p.fonts = fonts;
    let mut all = Affine::IDENTITY;
    for (depth, n) in std::iter::once(node)
        .chain(doc.ancestors(node))
        .take_while(|n| *n != svg)
        .enumerate()
    {
        if depth >= MAX_DEPTH {
            return None;
        }
        let hidden = styles.get(n).is_none_or(|s| s.layout.display == Display::None);
        if hidden || doc.tag_name(n).is_none_or(is_store) {
            return None;
        }
        all = p.placed(n).concat(&all);
    }
    let mut own = p.own(node, 0)?;
    if target != node {
        let fonts = fonts?;
        let measured = blocks.get(node, own, || crate::svg::foreign::block(doc, styles, fonts, images, node, own, &mut p.left))?;
        let mut index = measured.index.borrow_mut();
        let block = &measured.block;
        let r = block
            .layout
            .element_rect(doc, styles, fonts, target, &mut index)?;
        let r = block.layout.transformed(target, r, &mut index);
        own = Rect::new(own.x + r.x, own.y + r.y, r.width, r.height);
    }
    let from = Affine::new(sx, 0.0, 0.0, sy, x, y).concat(&view(doc, svg, size));
    Some(from.concat(&all).map_rect(&own))
}

/// What scripts ask about an element of a drawing: `-lean-bbox`, or
/// `-lean-svg ` with `ctm`, `screen`, `text` and a question for its characters,
/// or one for the outline of a shape.
pub(crate) fn query(
    fonts: Option<&FontContext>,
    doc: &Document,
    styles: &StyleMap,
    node: NodeId,
    property: &str,
    place: impl FnOnce(NodeId) -> Option<([f32; 4], (f32, f32))>,
) -> Option<String> {
    if !is_svg(doc, node) {
        return None;
    }
    let svg = outermost(doc, node).unwrap_or(node);
    let drawing = place(svg);
    let size = drawing.map_or((300.0, 150.0), |d| d.1);
    let mut p = parts(doc, styles, svg, size);
    p.fonts = fonts;
    if property == "-lean-bbox" {
        let r = p.own(node, 0)?;
        return Some(format!("{} {} {} {}", r.x, r.y, r.width, r.height));
    }
    let question = property.strip_prefix("-lean-svg ")?;
    if let Some(question) = question.strip_prefix("text ") {
        return p.text(node)?.answer(question);
    }
    let all = question == "screen";
    if !all && question != "ctm" {
        return p.measure(node, question);
    }
    let ([x, y, sx, sy], _) = drawing?;
    let mut m = Affine::IDENTITY;
    for n in std::iter::once(node).chain(doc.ancestors(node)) {
        if n == svg {
            m = view(doc, svg, size).concat(&m);
            break;
        }
        m = p.placed(n).concat(&m);
        // The next drawing around it.
        if !all && n != node && doc.tag_name(n) == Some("svg") {
            break;
        }
    }
    if all {
        m = Affine::new(sx, 0.0, 0.0, sy, x, y).concat(&m);
    }
    // Zero without a sign.
    let [a, b, c, d, e, f] = [m.a, m.b, m.c, m.d, m.e, m.f].map(|v| v + 0.0);
    Some(format!("{a} {b} {c} {d} {e} {f}"))
}

/// The same for an element that is not in the document. It has no style, and no
/// place.
pub(crate) fn query_loose(doc: &Document, node: NodeId, property: &str) -> Option<String> {
    query(None, doc, &StyleMap::default(), node, property, |_| None)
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
        return lengths::geometry_value(doc, styles, node, property);
    }
    let usual = match property {
        "fill" | "stop-color" => "rgb(0, 0, 0)",
        "stroke" | "stroke-dasharray" | "marker-start" | "marker-mid" | "marker-end" => "none",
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
        // The name of the marker is as written.
        "marker-start" | "marker-mid" | "marker-end" => Some(text),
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

    #[test]
    fn the_box_of_a_long_path_is_that_of_its_data() {
        let long = |to: u32| format!("M0 0{}L{to} 20", "L1 1".repeat(100));
        for to in [30, 40, 30] {
            assert_eq!(path_box(&long(to)), Rect::new(0.0, 0.0, to as f32, 20.0));
        }
    }

    /// Measured in Chrome with an `<svg>` at 10, 20 with 5 px of edges.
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
                let r = seen(&Default::default(), &NoImages, None, doc, styles, find(id), place).unwrap();
                let got = [r.x, r.y, r.width, r.height];
                assert!(got.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.02), "{id}: {got:?}");
            }
            for id in ["dr", "t", "s"] {
                assert!(
                    seen(&Default::default(), &NoImages, None, doc, styles, find(id), place).is_none(),
                    "{id}"
                );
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
            let r = seen(&Default::default(), &NoImages, None, doc, styles, find("q"), |_| {
                Some(([300.0, 20.0, 1.0, 1.0], (50.0, 50.0)))
            })
            .unwrap();
            assert_eq!([r.x, r.y, r.width, r.height], [300.0, 20.0, 50.0, 50.0]);
        });
    }

    /// The `<svg>` of [`DRAWING`] is at 15, 25.
    fn asked(html: &str, f: impl FnOnce(&dyn Fn(&str, &str) -> String, &dyn Fn(f32, f32) -> Vec<String>)) {
        with(html, |doc, styles, find| {
            let fonts = FontContext::new();
            let drawing = ([15.0, 25.0, 1.0, 1.0], (200.0, 100.0));
            let ask = |id: &str, question: &str| {
                query(Some(&fonts), doc, styles, find(id), question, |_| Some(drawing)).unwrap_or_default()
            };
            let at = |x: f32, y: f32| {
                let all = hits(
                    &Default::default(),
                    doc,
                    styles,
                    &NoImages,
                    &fonts,
                    find("s"),
                    drawing,
                    (x, y),
                    true,
                );
                let top = hits(
                    &Default::default(),
                    doc,
                    styles,
                    &NoImages,
                    &fonts,
                    find("s"),
                    drawing,
                    (x, y),
                    false,
                );
                assert_eq!(top.last(), all.last());
                all.into_iter().map(|n| doc.attr_by_name(n, "id").unwrap_or("").to_owned()).collect()
            };
            f(&ask, &at);
        });
    }

    /// The one on top is hit however many there are, and if it is too far down, the drawing is.
    #[test]
    fn what_is_on_top_of_many_is_hit() {
        for (below, above, want) in [(MAX_PARTS + 10, 0, vec!["b"]), (0, MAX_PARTS + 10, vec![])] {
            let many = |n: usize| "<rect id=a width=9 height=9 />".repeat(n);
            // Those above the wanted one are somewhere else.
            let html = format!("<svg id=s>{}<rect id=b width=9 height=9 /><g transform='translate(50 0)'>{}</g></svg>", many(below), many(above));
            with(&html, |doc, styles, find| {
                let place = ([0.0, 0.0, 1.0, 1.0], (200.0, 100.0));
                let top = hits(&Default::default(), doc, styles, &NoImages, &FontContext::new(), find("s"), place, (5.0, 5.0), false);
                let top: Vec<_> = top.into_iter().filter_map(|n| doc.attr_by_name(n, "id")).collect();
                assert_eq!(top, want);
            });
        }
    }

    #[test]
    fn scripts_measure_shapes() {
        asked(DRAWING, |ask, _| {
            for (id, question, want) in [
                ("r", "ctm", "1 0 0 1 60 5"),
                ("r", "screen", "1 0 0 1 75 30"),
                ("s", "ctm", "1 0 0 1 50 0"),
                ("r", "length", "60"),
                ("l", "length", "50"),
                ("l", "point 20", "20 90"),
                ("l", "point -3", "0 90"),
                ("l", "point 99", "50 90"),
                ("r", "point 25", "21 7"),
                ("r", "fill 4 5", "true"),
                ("r", "fill 1 2", "true"),
                ("r", "fill 22 5", "false"),
                // The corner has a miter, and the end of a line nothing.
                ("r", "stroke -0.9 0.1", "true"),
                ("r", "stroke 5 6", "false"),
                ("l", "stroke 25 90.5", "true"),
                ("l", "stroke 25 92", "false"),
                ("l", "stroke 50.5 90", "false"),
                ("e", "length", ""),
            ] {
                assert_eq!(ask(id, &format!("-lean-svg {question}")), want, "{id} {question}");
            }
            let length = |id| ask(id, "-lean-svg length").parse::<f64>().unwrap();
            assert!((length("pa") - 60.0).abs() < 0.01);
            assert!((length("c") - 31.416).abs() < 0.01);
            assert_eq!(ask("pc", "-lean-bbox"), "0 0 50 10");
        });
    }

    #[test]
    fn holes_and_nested_drawings() {
        let html = "<svg id=s><path id=n d='M0 0h9v9h-9zM3 3h3v3h-3z' /><path id=o fill-rule=evenodd d='M0 0h9v9h-9zM3 3h3v3h-3z' />
            <svg x=10 y=20 width=20 height=20 viewBox='0 0 10 10'><g transform='translate(1)'><rect id=i transform='scale(3)' width=1 height=1 /></g></svg></svg>";
        asked(html, |ask, _| {
            assert_eq!(ask("n", "-lean-svg fill 4 4"), "true");
            assert_eq!(ask("o", "-lean-svg fill 4 4"), "false");
            assert_eq!(ask("n", "-lean-svg length"), "48");
            assert_eq!(ask("i", "-lean-svg ctm"), "6 0 0 6 12 20");
            assert_eq!(ask("i", "-lean-svg screen"), "6 0 0 6 27 45");
        });
    }

    #[test]
    fn texts_and_instances_have_boxes() {
        let html = "<svg id=s><defs><rect id=r width=10 height=8 /></defs><use id=u href='#r' x=5 y=6 />
            <symbol id=y viewBox='0 0 10 10'><rect id=q width=5 height=5 /></symbol><use id=v xlink:href='#y' x=50 width=20 height=20 />
            <text id=t x=20 y=40 font-size=10> Wi  <tspan id=b x=90 dy='1em'>ab</tspan> </text><text id=e text-anchor=end x=90 y=80>ab</text></svg>";
        asked(html, |ask, at| {
            assert_eq!(ask("u", "-lean-bbox"), "5 6 10 8");
            assert_eq!(ask("v", "-lean-bbox"), "50 0 10 10");
            assert_eq!(ask("t", "-lean-svg text count"), "5");
            assert!(ask("b", "-lean-svg text cell 0").starts_with("90 50 "));
            let numbers = |id, question: &str| numbers(&ask(id, question));
            let width = numbers("b", "-lean-svg text length 0 2")[0];
            let one = numbers("b", "-lean-svg text length 1 9")[0];
            let bounds = numbers("b", "-lean-bbox");
            assert!(one > 0.0 && one < width && (bounds[2] - width).abs() < 0.01 && bounds[0] == 90.0, "{bounds:?}");
            assert_eq!(ask("b", "-lean-svg text cell 2"), "");
            let end = numbers("e", "-lean-bbox");
            assert!((end[0] + end[2] - 90.0).abs() < 0.01 && end[1] < 80.0, "{end:?}");
            assert_eq!(at(22.0, 35.0), ["u"]);
            assert_eq!(at(67.0, 27.0), ["v"]);
            assert_eq!(at(106.0, 72.0), ["b"]);
        });
    }

    #[test]
    fn the_pointer_hits_what_is_drawn() {
        let html = "<style>.off{pointer-events:none}</style><svg id=s><clipPath id=k><rect width=50 height=50 /></clipPath>
            <rect id=a width=60 height=60 /><circle id=b cx=30 cy=30 r=10 /><rect id=c class=off width=60 height=60 />
            <path id=d d='M0 80h60' stroke=red stroke-width=4 /><rect id=e x=100 width=20 height=20 fill=none />
            <rect id=f x=100 y=30 width=20 height=20 fill=none pointer-events=all /><g clip-path='url(#k)'><rect id=g x=40 y=40 width=40 height=20 /></g>
            <rect id=h x=150 width=20 height=20 display=none /><rect id=i x=150 width=20 height=20 visibility=hidden /></svg>";
        asked(html, |_, at| {
            let at = |x: f32, y: f32| at(x + 15.0, y + 25.0).join(" ");
            assert_eq!(at(5.0, 5.0), "a");
            assert_eq!(at(30.0, 30.0), "a b");
            // In the box of the circle, but not in it.
            assert_eq!(at(21.0, 21.0), "a");
            assert_eq!(at(30.0, 81.0), "d");
            assert_eq!(at(110.0, 10.0), "");
            assert_eq!(at(110.0, 40.0), "f");
            assert_eq!(at(45.0, 45.0), "a g");
            assert_eq!(at(55.0, 55.0), "a");
            assert_eq!(at(160.0, 10.0), "");
        });
    }

    #[test]
    fn hostile_drawings_come_to_an_end() {
        // Each shows the next one twice, and the last one the first.
        let mut html = String::from("<svg id=s><path id=p d='M0 0a1e30 1e-30 0 0 1 1 1e38' /><polygon id=q points='nan,1 e' />");
        for i in 0..60 {
            let next = (i + 1) % 60;
            html += &format!("<g id=g{i}><use href='#g{next}' /><use href='#g{next}' /></g>");
        }
        html += "<use id=u href='#u' /></svg>";
        asked(&html, |ask, at| {
            for id in ["g0", "g59", "u", "p", "q"] {
                for question in ["-lean-bbox", "-lean-svg length", "-lean-svg fill 1 1", "-lean-svg point NaN"] {
                    ask(id, question);
                }
            }
            at(20.0, 30.0);
        });
    }

    #[test]
    fn style_sheets_give_shapes_their_place() {
        let html = "<style>g{r:30px}circle{cx:var(--x);cy:4px}#c{r:2px}ellipse{rx:4px;ry:.5em;font-size:4px}#b{r:-1px}
            #p{d:path('M1 1h4v5')}#k{x:calc(50% - 10px);width:10%}</style>
            <svg id=s style='--x:10px'><g><circle id=c r=3 /><circle id=b r=1 /><ellipse id=e /><path id=p d='M0 0' /><rect id=k height=5 /></g></svg>";
        with(html, |doc, styles, find| {
            assert_eq!(own_box(doc, styles, find("c")).as_deref(), Some("8 2 4 4"));
            assert_eq!(own_box(doc, styles, find("b")).as_deref(), Some("9 3 2 2"));
            assert_eq!(own_box(doc, styles, find("e")).as_deref(), Some("-4 -2 8 4"));
            assert_eq!(own_box(doc, styles, find("p")).as_deref(), Some("1 1 4 5"));
            assert_eq!(own_box(doc, styles, find("k")).as_deref(), Some("140 0 30 5"));
            for (id, property, want) in [
                ("c", "r", "2px"),
                ("c", "cx", "10px"),
                ("b", "r", "1px"),
                ("e", "ry", "2px"),
                ("p", "d", "path(\"M1 1h4v5\")"),
                ("k", "x", "calc(50% - 10px)"),
                ("k", "height", "5px"),
                ("k", "rx", "auto"),
                ("k", "cx", "0px"),
            ] {
                assert_eq!(paint_value(doc, styles, find(id), property).as_deref(), Some(want), "{id} {property}");
            }
            assert_eq!(paint_value(doc, styles, find("s"), "width"), None);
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
