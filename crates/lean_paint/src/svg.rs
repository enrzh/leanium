//! SVG images: size, and rasterising at the size they are painted at.
//!
//! Parsing and drawing are done by `usvg` and `resvg`. Scripts and links to
//! other files are never followed. Text needs the fonts that
//! [`SvgFonts`] has found for it.

use crate::clip_path::has_small_arcs;
use crate::geometry::Color;
use crate::images::Pixels;
use crate::svg_cost::is_modest;
use crate::svg_css::sheets_are_whole;
use crate::svg_depth::is_shallow;
use crate::svg_text::SvgFonts;
use crate::svg_work::{measure, Load, MAX_WORK};
use std::borrow::Cow;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use tiny_skia::{Pixmap, Transform};
use usvg::roxmltree::{Document, Node, ParsingOptions};
use usvg::{FontResolver, ImageHrefResolver, Options, Resolvers, Tree};

/// Large images are drawn in square pieces of this size, as needed.
pub(crate) const PIECE: u32 = 1024;
/// Nesting allowed in a file. Parsing and drawing recurse.
const MAX_DEPTH: u32 = 128;
const MAX_NODES: u32 = 500_000;
/// Nesting of drawings embedded in drawings.
const MAX_EMBEDDED: u32 = 2;
/// Pixels of an embedded photo; `resvg` always decodes all of them.
const MAX_EMBEDDED_PIXELS: u64 = 64 << 20;

/// What to draw: the image scaled to `width` x `height` device pixels and
/// moved by `shift`, as `f32` bits, and which piece of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Request {
    size: [u32; 2],
    shift: [u32; 2],
    /// Column and row in units of [`PIECE`], or `None` to draw all of it.
    piece: Option<[u32; 2]>,
}

impl Request {
    pub fn piece(size: (f32, f32), shift: (f32, f32), column: u32, row: u32) -> Self {
        Self {
            size: [size.0.to_bits(), size.1.to_bits()],
            shift: [shift.0.to_bits(), shift.1.to_bits()],
            piece: Some([column, row]),
        }
    }

    /// The whole image at a whole number of pixels.
    pub fn whole(width: u32, height: u32) -> Self {
        Self {
            size: [(width as f32).to_bits(), (height as f32).to_bits()],
            shift: [0; 2],
            piece: None,
        }
    }

    /// The numbers in it. `None` if there is nothing to draw.
    pub fn area(&self) -> Option<Area> {
        let [w, h] = self.size.map(f32::from_bits);
        let [dx, dy] = self.shift.map(f32::from_bits);
        if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
            return None;
        }
        let (all_w, all_h) = ((dx + w).ceil() as u32, (dy + h).ceil() as u32);
        let (x, y, width, height) = match self.piece {
            None => (0, 0, all_w, all_h),
            Some([column, row]) => {
                let (x, y) = (column.checked_mul(PIECE)?, row.checked_mul(PIECE)?);
                let side = |all: u32, at: u32| all.saturating_sub(at).min(PIECE);
                (x, y, side(all_w, x), side(all_h, y))
            }
        };
        (width > 0 && height > 0).then_some(Area { size: (w, h), shift: (dx, dy), x, y, width, height })
    }
}

/// What a [`Request`] is about, in device pixels.
pub(crate) struct Area {
    /// Of the whole image.
    pub size: (f32, f32),
    /// Where the image begins, seen from where the pieces do.
    pub shift: (f32, f32),
    /// The piece.
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// The dimensions a file declares, in CSS pixels.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct IntrinsicSize {
    /// Natural width, if there is one.
    pub width: Option<f32>,
    /// Natural height, if there is one.
    pub height: Option<f32>,
    /// Width divided by height, if known.
    pub ratio: Option<f32>,
}

/// What the page decides for an inline `<svg>` element; see
/// [`ImageStore::add_svg_with`](crate::ImageStore::add_svg_with).
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct InlineSvg {
    /// The computed `color`, which `currentColor` stands for.
    pub color: Color,
    /// The computed `fill` of the element if a style sheet sets it. `None`
    /// leaves the one in the text, or else black.
    pub fill: Option<Color>,
    /// The size of the content box in CSS pixels. `None` leaves the one in the
    /// text. The image is drawn sharply at any size; this is what its natural
    /// size and ratio become.
    pub size: Option<(f32, f32)>,
}

/// Makes a document of its own from a serialised `<svg>` element.
pub(crate) fn inline_document(text: &str, style: &InlineSvg) -> Option<String> {
    let text = text.trim();
    let name_end = 1 + text
        .strip_prefix('<')?
        .find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')?;
    // Without its namespaces the text cannot be parsed, so they come first.
    // The tag ends at the first `>` outside of quotes.
    let mut quote = None;
    let tag_end = text.char_indices().find_map(|(i, c)| match quote {
        Some(q) => {
            if c == q {
                quote = None;
            }
            None
        }
        None if c == '"' || c == '\'' => {
            quote = Some(c);
            None
        }
        None => (c == '>').then_some(i),
    })?;
    let tag = &text[..tag_end];
    let mut out = String::with_capacity(text.len() + 128);
    out.push_str(&text[..name_end]);
    if !text[1..name_end].contains(':') && !tag.contains("xmlns=") {
        out.push_str(" xmlns=\"http://www.w3.org/2000/svg\"");
    }
    if text.contains("xlink:") && !tag.contains("xmlns:xlink") {
        out.push_str(" xmlns:xlink=\"http://www.w3.org/1999/xlink\"");
    }
    out.push_str(&text[name_end..]);

    let doc = parse(&out)?;
    let root = doc.root_element();
    let css = |c: Color| {
        let alpha = f32::from(c.a) / 255.0;
        format!("rgba({},{},{},{alpha})", c.r, c.g, c.b)
    };
    // A style attribute wins over all other ways to set a property.
    let mut rules = root.attribute("style").unwrap_or_default().to_owned();
    if !rules.trim_end().is_empty() && !rules.trim_end().ends_with(';') {
        rules.push(';');
    }
    rules.push_str(&format!("color:{}", css(style.color)));
    if let Some(fill) = style.fill {
        rules.push_str(&format!(";fill:{}", css(fill)));
    }
    let mut set = vec![("style", escape(&rules))];
    if let Some((w, h)) = style.size {
        if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
            return None;
        }
        set.push(("width", w.to_string()));
        set.push(("height", h.to_string()));
    }
    with_attributes(&out, &root, &set)
}

/// Escapes the value of an attribute.
fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('"', "&quot;")
}

/// Cheap test for something that could be an SVG document.
pub(crate) fn looks_like_svg(data: &[u8]) -> bool {
    let data = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(data);
    let data = data.trim_ascii_start();
    // Comments and a document type can come before the root element.
    let head = &data[..data.len().min(1 << 16)];
    data.starts_with(b"<") && head.windows(4).any(|w| w == b"<svg" || w == b":svg")
}

pub(crate) fn parse(text: &str) -> Option<Document<'_>> {
    let options = ParsingOptions {
        allow_dtd: true,
        nodes_limit: MAX_NODES,
        ..ParsingOptions::default()
    };
    let doc = Document::parse_with_options(text, options).ok()?;
    (doc.root_element().tag_name().name() == "svg").then_some(doc)
}

/// How much there is to do for a document, or `None` if `usvg` may not get
/// through it, with its stack and in time.
fn harmless(doc: &Document) -> Option<Load> {
    // By their local names: `usvg` takes them with a prefix as well.
    let all = doc.descendants().flat_map(|n| n.attributes());
    let mut paths = all.filter(|a| a.name() == "d");
    let fine = sheets_are_whole(doc) && is_shallow(doc) && paths.all(|a| has_small_arcs(a.value()));
    if fine {
        measure(doc)
    } else {
        None
    }
}

/// Extra visits in ordinary element units, including nested references.
/// Check a staged import before it can invalidate the surrounding drawing.
/// The decoder still checks the final document independently.
pub fn svg_reference_work(text: &str) -> Option<u64> {
    Some(harmless(&parse(text)?)?.reference_visits())
}

/// Reads the declared size. Gives `None` for documents that cannot be drawn.
pub(crate) fn intrinsic_size(data: &[u8]) -> Option<IntrinsicSize> {
    let doc = parse(std::str::from_utf8(data).ok()?)?;
    harmless(&doc)?;
    let root = doc.root_element();
    let side = |name| root.attribute(name).and_then(length);
    let (width, height) = (side("width"), side("height"));
    let ratio = match (width, height, view_box(&root)) {
        (Some(w), Some(h), _) => Some(w / h),
        (_, _, Some((w, h))) => Some(w / h),
        _ => None,
    };
    let ratio = ratio.filter(|r| r.is_finite() && *r > 0.0);
    Some(IntrinsicSize {
        width: width.or(height.zip(ratio).map(|(h, r)| h * r)),
        height: height.or(width.zip(ratio).map(|(w, r)| w / r)),
        ratio,
    })
}

/// The size to use where one is required: the declared one, else that of the
/// `viewBox`, else the CSS default of 300 x 150.
pub(crate) fn natural_size(data: &[u8], size: &IntrinsicSize) -> (f32, f32) {
    if let (Some(w), Some(h)) = (size.width, size.height) {
        return (w, h);
    }
    let text = std::str::from_utf8(data).unwrap_or_default();
    let view = parse(text).and_then(|d| view_box(&d.root_element()));
    let (w, h) = view.unwrap_or((300.0, 150.0));
    (size.width.unwrap_or(w), size.height.unwrap_or(h))
}

fn view_box(root: &Node) -> Option<(f32, f32)> {
    let mut numbers = root
        .attribute("viewBox")?
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<f32>().ok());
    let size = (numbers.nth(2)??, numbers.next()??);
    let ok = |v: f32| v.is_finite() && v > 0.0;
    (ok(size.0) && ok(size.1)).then_some(size)
}

/// An absolute CSS length in pixels. Percentages give `None`.
fn length(text: &str) -> Option<f32> {
    let text = text.trim();
    let digits = text.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '%');
    let factor = match text[digits.len()..].to_ascii_lowercase().as_str() {
        "" | "px" => 1.0,
        "pt" => 96.0 / 72.0,
        "pc" => 16.0,
        "in" => 96.0,
        "cm" => 96.0 / 2.54,
        "mm" => 96.0 / 25.4,
        "q" => 96.0 / 101.6,
        "em" | "rem" => 16.0,
        "ex" | "ch" => 8.0,
        _ => return None,
    };
    let value = digits.trim_end().parse::<f32>().ok()? * factor;
    (value.is_finite() && value > 0.0).then_some(value)
}

/// Stack for documents with references. Longest is a chain of about 200
/// definitions with 128 elements inside of each other, which `measure` lets
/// through; that is 25,000 elements. Only what is used of it takes memory.
const STACK: usize = 256 << 20;

/// Runs `f`, which reads or draws a document and drops what it made of it. It
/// has room for chains that [`is_shallow`] should have refused: that looks at
/// the text, so it can miss a reference that `usvg` follows.
pub(crate) fn with_stack<R>(text: &str, f: impl FnOnce() -> R) -> R {
    // Without references there is only nesting, which is limited, and the
    // drawings in an image have some of their own.
    if text.contains('#') || text.contains("data:") {
        stacker::maybe_grow(STACK / 2, STACK, f)
    } else {
        f()
    }
}

/// Loads images embedded as `data:` URLs, with limits that `usvg` lacks. Each
/// may be drawn `repeats` times.
fn embedded_images(repeats: u64) -> ImageHrefResolver<'static> {
    let load = ImageHrefResolver::default_data_resolver();
    let depth = AtomicU32::new(0);
    let repeats = AtomicU64::new(repeats);
    // The work for all drawings so far. Each user of one reads it again.
    let spent = AtomicU64::new(0);
    ImageHrefResolver {
        resolve_data: Box::new(move |mime, data, options, resolvers| {
            if let Ok(text) = std::str::from_utf8(&data) {
                // A drawing, which may embed further ones.
                if depth.load(Relaxed) >= MAX_EMBEDDED || spent.load(Relaxed) > MAX_WORK {
                    return None;
                }
                let inner = harmless(&parse(text)?)?;
                spent.fetch_add(inner.work, Relaxed);
                let times = repeats.load(Relaxed);
                if inner.work.saturating_mul(times) > MAX_WORK.max(inner.work) {
                    return None;
                }
                depth.fetch_add(1, Relaxed);
                repeats.store(times.saturating_mul(inner.repeats), Relaxed);
                let image = load("image/svg+xml", data, options, resolvers);
                repeats.store(times, Relaxed);
                depth.fetch_sub(1, Relaxed);
                return image;
            }
            let reader = image::ImageReader::new(std::io::Cursor::new(&data[..]));
            let (w, h) = reader.with_guessed_format().ok()?.into_dimensions().ok()?;
            if u64::from(w) * u64::from(h) > MAX_EMBEDDED_PIXELS {
                return None;
            }
            load(mime, data, options, resolvers)
        }),
        // Never read files.
        resolve_string: Box::new(|_, _, _| None),
    }
}

/// Reads a document with the fonts of a resolver.
pub(crate) fn tree(doc: &Document, font: &dyn FontResolver) -> Option<Tree> {
    let options = Options {
        default_size: usvg::Size::from_wh(300.0, 150.0)?,
        max_depth: MAX_DEPTH,
        ..Options::default()
    };
    // Most documents have no images, not even in the name of an element.
    let repeats = match doc.input_text().contains("mage") {
        true => measure(doc)?.repeats,
        false => 1,
    };
    let resolvers = Resolvers {
        image_href: embedded_images(repeats),
        font,
    };
    Tree::from_xmltree(doc, &options, &resolvers).ok()
}

/// Draws one piece of an image that passed [`intrinsic_size`].
pub(crate) fn rasterize(
    data: &[u8],
    request: &Request,
    fonts: Option<&SvgFonts>,
) -> Option<Pixels> {
    let text = std::str::from_utf8(data).ok()?;
    with_stack(text, || draw(text, request, fonts))
}

fn draw(text: &str, request: &Request, fonts: Option<&SvgFonts>) -> Option<Pixels> {
    let Area { size: (w, h), shift: (dx, dy), x, y, width, height } = request.area()?;
    let text = with_viewport(text, w, h)?;
    let doc = parse(&text)?;
    let none = SvgFonts::default();
    let tree = tree(&doc, fonts.unwrap_or(&none))?;
    drop(doc);
    let scale = (w / tree.size().width(), h / tree.size().height());
    let mut pixmap = Pixmap::new(width, height)?;
    let ts = Transform::from_row(scale.0, 0.0, 0.0, scale.1, dx - x as f32, dy - y as f32);
    if !is_modest(&tree, ts, (width, height)) {
        return None;
    }
    resvg::render(&tree, ts, &mut pixmap.as_mut());
    Some(Pixels {
        cut: None,
        width,
        height,
        data: pixmap.data().into(),
    })
}

/// Sets the size of the viewport if its proportions differ from the declared
/// ones, so that `preserveAspectRatio` decides how the content is placed.
/// Without a `viewBox` the content is stretched instead.
fn with_viewport(text: &str, w: f32, h: f32) -> Option<Cow<'_, str>> {
    let doc = parse(text)?;
    let root = doc.root_element();
    let Some(view) = view_box(&root) else {
        return Some(Cow::Borrowed(text));
    };
    let side = |name| root.attribute(name).and_then(length);
    let declared = match (side("width"), side("height")) {
        (Some(w), Some(h)) => w / h,
        _ => view.0 / view.1,
    };
    // Less than half a pixel of difference comes from snapping the box.
    let fits = |a: f32, b: f32| (a / b - declared).abs() <= declared * 0.5 / w.min(h).max(1.0);
    if fits(w, h) {
        return Some(Cow::Borrowed(text));
    }
    let set = [("width", w.to_string()), ("height", h.to_string())];
    with_attributes(text, &root, &set).map(Cow::Owned)
}

/// The text of a document with some attributes of its root element replaced.
/// The values must be escaped.
fn with_attributes(text: &str, root: &Node, set: &[(&str, String)]) -> Option<String> {
    // Replaces from the back, so that ranges stay valid.
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    let start = root.range().start;
    let name = text.get(start..)?;
    let name_end = start + name.find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')?;
    for (name, value) in set {
        let attribute = root
            .attributes()
            .find(|a| a.name() == *name && a.namespace().is_none());
        let new = format!("{name}=\"{value}\"");
        edits.push(match attribute {
            Some(a) => (a.range(), new),
            None => (name_end..name_end, format!(" {new}")),
        });
    }
    edits.sort_by_key(|e| std::cmp::Reverse(e.0.start));
    let mut out = text.to_owned();
    for (range, new) in edits {
        if !out.is_char_boundary(range.start) || !out.is_char_boundary(range.end) {
            return None;
        }
        out.replace_range(range, &new);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each of these made `tiny-skia-path` panic; `third_party` has a changed one.
    #[test]
    fn odd_boxes_do_not_panic() {
        let draw = |content: &str| {
            let head = "<svg xmlns='http://www.w3.org/2000/svg' width='2000' height='2000'>";
            let text = format!("{head}{content}<rect width='900' height='900'/></svg>");
            // `is_modest` may refuse it.
            if let Some(pixels) = rasterize(text.as_bytes(), &Request::whole(20, 20), None) {
                assert_eq!(pixels.data[..4], [0, 0, 0, 255], "{content}");
            }
        };
        draw("<pattern id='p' width='.1' height='.1'><rect width='2' height='2'/></pattern><path d='M1500 10L1500.0002 90L1500 95z' fill='url(#p)'/>");
        for (w, h, fit) in [
            ("1e-30", "1e30", "slice"),
            ("1e30", "1e-30", "meet"),
            ("1e30", "1e-30", "slice"),
            ("1e-30", "1e30", "meet"),
        ] {
            draw(&format!("<image width='30' height='20' preserveAspectRatio='xMidYMid {fit}' href=\"data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='{w}' height='{h}'%3E%3Crect width='4' height='4'/%3E%3C/svg%3E\"/>"));
        }
        let mut path = tiny_skia::PathBuilder::new();
        path.move_to(-2e-14, 4.5);
        path.quad_to(1e38, 5.7, 0.5, 3.4e38);
        path.finish()
            .unwrap()
            .stroke(&tiny_skia::Stroke::default(), 1.0);
    }

    /// Each of these ended the process or took many seconds in `resvg`.
    #[test]
    fn immodest_drawings_are_left_out() {
        let draw = |content: &str| {
            let head = "<svg xmlns='http://www.w3.org/2000/svg' width='90' height='90'";
            let text = format!("{head}{content}</svg>");
            assert!(intrinsic_size(text.as_bytes()).is_some(), "{text}");
            rasterize(text.as_bytes(), &Request::whole(33, 21), None)
        };
        for bad in [
            " viewBox='0 0 4 1e-30' preserveAspectRatio='xMidYMid slice'><circle r='23' cx='16'/>",
            "><circle r='99999999999999999999' cx='1e9'/>",
            "><clipPath id='c' transform='scale(1e9)'><circle r='7'/></clipPath><rect width='9' height='9' clip-path='url(#c)'/>",
            "><mask id='m'><circle r='1e9' fill='red'/></mask><rect width='9' height='9' mask='url(#m)'/>",
            "><pattern id='p' width='3e4' height='1e9' patternUnits='userSpaceOnUse'><circle r='2'/></pattern><rect width='9' height='9' fill='url(#p)'/>",
            "><path d='M0 9h1e5' stroke='red' stroke-width='1e4' stroke-dasharray='1'/>",
        ] {
            assert!(draw(bad).is_none(), "{bad}");
        }
        for good in [
            "><circle r='5e4' cx='9'/>",
            "><path d='M0 9h1e4' stroke='red' stroke-width='1' stroke-dasharray='2 1'/>",
            "><clipPath id='c' transform='scale(9)'><circle r='7'/></clipPath><rect width='9' height='9' clip-path='url(#c)'/>",
            "><pattern id='p' width='30' height='10' patternUnits='userSpaceOnUse'><circle r='2'/></pattern><rect width='9' height='9' fill='url(#p)'/>",
        ] {
            assert!(draw(good).is_some(), "{good}");
        }
    }

    /// 10 KB that are 10^14 visits. They must be refused before `usvg` reads
    /// them, which happens first on the thread of the page.
    #[test]
    fn endless_references_are_refused() {
        let file = |levels: usize, open: &str, close: &str, user: &str| {
            let one = |i: usize| {
                let user = user.replace('@', &(i + 1).to_string());
                let inside = format!("<rect width='9' height='9' {user}/>").repeat(10);
                format!("<{open} id='d{i}'>{inside}</{close}>")
            };
            let body: String = (0..levels).map(one).collect();
            let first = user.replace('@', "0");
            format!("<svg xmlns='http://www.w3.org/2000/svg' width='20' height='20'>{body}<rect width='9' height='9' {first}/></svg>")
        };
        for (open, close, user) in [
            (
                "pattern width='9' height='9' patternUnits='userSpaceOnUse'",
                "pattern",
                "fill='url(#d@)'",
            ),
            ("clipPath", "clipPath", "clip-path='url(#d@)'"),
            ("mask fill='white'", "mask", "mask='url(#d@)'"),
        ] {
            let bad = file(14, open, close, user);
            assert!(intrinsic_size(bad.as_bytes()).is_none(), "{open}");
            let good = file(2, open, close, user);
            assert!(intrinsic_size(good.as_bytes()).is_some(), "{open}");
            assert!(
                rasterize(good.as_bytes(), &Request::whole(20, 20), None).is_some(),
                "{open}"
            );
            // The same inside of an image is left out.
            let inside = bad
                .replace('#', "%23")
                .replace('<', "%3C")
                .replace('"', "%22");
            let outer = format!("<svg xmlns='http://www.w3.org/2000/svg' width='9' height='9'><image width='9' height='9' href=\"data:image/svg+xml,{inside}\"/></svg>");
            assert!(
                rasterize(outer.as_bytes(), &Request::whole(9, 9), None).is_some(),
                "{open}"
            );
        }
    }

    /// A chain that [`is_shallow`] refuses, drawn all the same: on a stack of
    /// the size that raster threads have it would end the process. So this
    /// happens in a process of its own.
    #[test]
    fn a_chain_that_gets_through_does_not_end_the_process() {
        const CHILD: &str = "LEAN_PAINT_TEST_CHAIN";
        const DONE: &str = "the chain is drawn";
        if std::env::var_os(CHILD).is_some() {
            let (open, close) = ("<g>".repeat(120), "</g>".repeat(120));
            let one = |i: usize| {
                format!("<pattern id='a{i}' width='9' height='9' patternUnits='userSpaceOnUse'>{open}<rect width='9' height='9' fill='url(#a{})'/>{close}</pattern>", i + 1)
            };
            let body: String = (0..80).map(one).collect();
            let text = format!("<svg xmlns='http://www.w3.org/2000/svg' width='20' height='20'>{body}<rect width='9' height='9' fill='url(#a0)'/></svg>");
            assert!(!is_shallow(&parse(&text).unwrap()));
            let draw = move || {
                rasterize(text.as_bytes(), &Request::whole(20, 20), None);
            };
            let small = std::thread::Builder::new().stack_size(2 << 20);
            small.spawn(draw).unwrap().join().unwrap();
            println!("{DONE}");
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "svg::tests::a_chain_that_gets_through_does_not_end_the_process",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains(DONE), "{out:?}");
    }

    /// The two ways around the check of the depth that a review found. Nothing
    /// is drawn here.
    #[test]
    fn hidden_chains_are_refused() {
        let (open, close) = ("<g>".repeat(120), "</g>".repeat(120));
        let file = |make: &dyn Fn(usize) -> String| {
            let body: String = (0..150).map(make).collect();
            format!("<svg xmlns='http://www.w3.org/2000/svg' width='20' height='20'>{body}</svg>")
        };
        let spaces = file(&|i| {
            format!("<pattern id='a{i} b' width='9' height='9' patternUnits='userSpaceOnUse'>{open}<rect width='9' height='9' fill=\"url('#a{} b')\"/>{close}</pattern>", i + 1)
        });
        let twice = file(&|i| {
            format!("<pattern id='a{i}' width='9' height='9' patternUnits='userSpaceOnUse'>{open}<rect width='9' height='9' fill='url(#a{})'/>{close}</pattern><foo id='a{i}'/>", i + 1)
        });
        for bad in [spaces, twice] {
            assert!(intrinsic_size(bad.as_bytes()).is_none());
        }
    }

    #[test]
    fn sizes_are_read() {
        let size = |attributes: &str| {
            let svg = format!("<svg xmlns='http://www.w3.org/2000/svg' {attributes}/>");
            let i = intrinsic_size(svg.as_bytes()).unwrap();
            (i, natural_size(svg.as_bytes(), &i))
        };
        let (i, n) = size("width='1in' height='48'");
        assert_eq!(
            (i.width, i.height, i.ratio),
            (Some(96.0), Some(48.0), Some(2.0))
        );
        assert_eq!(n, (96.0, 48.0));
        let (i, n) = size("viewBox='0 0 24 12' width='100%'");
        assert_eq!((i.width, i.height, i.ratio), (None, None, Some(2.0)));
        assert_eq!(n, (24.0, 12.0));
        let (i, n) = size("viewBox='0,0,24,12' height='6px'");
        assert_eq!((i.width, i.height), (Some(12.0), Some(6.0)));
        assert_eq!(n, (12.0, 6.0));
        assert_eq!(size("").1, (300.0, 150.0));
        assert_eq!(size("width='-3' viewBox='0 0 x 1'").1, (300.0, 150.0));
    }

    #[test]
    fn viewport_edits_keep_the_document_valid() {
        for (open, close) in [
            ("<svg xmlns='a' viewBox='0 0 2 1'>", "</svg>"),
            (
                "<svg width='4' xmlns='a' viewBox='0 0 2 1' height = '2'>",
                "</svg>",
            ),
            (
                "<x:svg\nxmlns:x='a' height='3' viewBox='0 0 2 1'>",
                "</x:svg>",
            ),
        ] {
            let text = format!("<!-- <svg> -->{open}ü{close}");
            let out = with_viewport(&text, 100.0, 90.0).unwrap();
            let doc = Document::parse(&out).unwrap();
            assert_eq!(doc.root_element().attribute("width"), Some("100"));
            assert_eq!(doc.root_element().attribute("height"), Some("90"));
            let same = with_viewport(&text, 100.0, 50.0);
            assert!(matches!(same, Some(Cow::Borrowed(_))) || open.contains("height='3'"));
        }
    }
}
