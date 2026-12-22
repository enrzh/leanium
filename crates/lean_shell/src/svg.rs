//! Inline `<svg>` elements as pictures.
//!
//! `lean_paint` draws SVG files, so an element becomes a small file: its
//! subtree as XML, with what the page decides about it written into
//! attributes. That is the colour behind `currentColor`, the paint that style
//! sheets give (`fill` and the like), and the symbols elsewhere in the document
//! that `<use>` refers to.
//!
//! `lean_style` does not know the paint properties of SVG. [`expose`] repeats
//! them in the text of a style sheet as custom properties, which cascade,
//! inherit and resolve `var()` the same way.
//! SEAM: goes away once `lean_style` has `fill`. Until then `<style>` elements
//! of the page are not seen, only linked sheets.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use lean_dom::{atoms as a, Atom, Document, Namespace, NodeId};
use lean_layout::{ResolvedImage, Size};
use lean_paint::ImageStore;
use lean_style::{ComputedStyle, Display, Rgba, StyleMap, Visibility};

use crate::security::PageSecurity;

/// Inherited paint properties and the custom properties that carry them.
const PAINT: [(&str, &str); 9] = [
    ("fill", "--lean-fill"),
    ("fill-opacity", "--lean-fill-opacity"),
    ("fill-rule", "--lean-fill-rule"),
    ("stroke", "--lean-stroke"),
    ("stroke-dasharray", "--lean-stroke-dasharray"),
    ("stroke-linecap", "--lean-stroke-linecap"),
    ("stroke-linejoin", "--lean-stroke-linejoin"),
    ("stroke-opacity", "--lean-stroke-opacity"),
    ("stroke-width", "--lean-stroke-width"),
];
/// Bytes of drawings kept that the last layout did not use.
const BUDGET: usize = 2 << 20;
/// Largest element that is drawn, as text.
const MAX_TEXT: usize = 2 << 20;
/// `lean_paint` refuses deeper files.
const MAX_DEPTH: u32 = 120;
/// Elements inlined for one drawing.
const MAX_REFERENCES: usize = 200;

// ----- style sheets -----

/// The end of what starts at `i`: a comment, a string, an escape, a group in
/// parentheses, or one byte.
fn skip(b: &[u8], i: usize) -> usize {
    let until = |from: usize, end: u8| {
        let mut i = from;
        while let Some(&c) = b.get(i) {
            i += 1;
            match c {
                b'\\' => i += 1,
                c if c == end => break,
                _ => {}
            }
        }
        i.min(b.len())
    };
    match b[i] {
        b'/' if b.get(i + 1) == Some(&b'*') => {
            let rest = &b[i + 2..];
            rest.windows(2).position(|w| w == b"*/").map_or(b.len(), |p| i + p + 4)
        }
        q @ (b'"' | b'\'') => until(i + 1, q),
        b'\\' => (i + 2).min(b.len()),
        b'(' => {
            let url = i >= 3 && b[i - 3..i].eq_ignore_ascii_case(b"url");
            let first = b[i + 1..].iter().find(|c| !c.is_ascii_whitespace());
            if url && !matches!(first, Some(b'"' | b'\'')) {
                return until(i + 1, b')');
            }
            // Not recursive: the text decides how deep it goes.
            let (mut depth, mut i) = (1u32, i + 1);
            while i < b.len() && depth > 0 {
                match b[i] {
                    b'(' if b[i - 1].eq_ignore_ascii_case(&b'l') => i = until(i + 1, b')'),
                    b'(' => (depth, i) = (depth + 1, i + 1),
                    b')' => (depth, i) = (depth - 1, i + 1),
                    b'{' | b'}' => return i,
                    b'"' | b'\'' => i = until(i + 1, b[i]),
                    b'\\' => i += 2,
                    _ => i += 1,
                }
            }
            i.min(b.len())
        }
        _ => i + 1,
    }
}

/// Repeats the paint properties of a style sheet as custom properties.
pub(crate) fn expose(css: String) -> String {
    if !css.contains("fill") && !css.contains("stroke") {
        return css;
    }
    let b = css.as_bytes();
    let mut out = String::new();
    let (mut copied, mut i) = (0, 0);
    // At the start of a declaration.
    let mut fresh = true;
    while i < b.len() {
        let c = b[i];
        match c {
            b'{' | b'}' | b';' => (fresh, i) = (true, i + 1),
            c if c.is_ascii_whitespace() => i += 1,
            b'/' if b.get(i + 1) == Some(&b'*') => i = skip(b, i),
            b'f' | b's' if fresh => {
                fresh = false;
                let len = b[i..].iter().take_while(|c| c.is_ascii_lowercase() || **c == b'-').count();
                let known = PAINT.iter().find(|p| p.0.as_bytes() == &b[i..i + len]);
                let colon = i + len + b[i + len..].iter().take_while(|c| c.is_ascii_whitespace()).count();
                let Some((_, name)) = known.filter(|_| b.get(colon) == Some(&b':')) else {
                    i += len;
                    continue;
                };
                let mut end = colon + 1;
                while end < b.len() && !matches!(b[end], b';' | b'{' | b'}') {
                    end = skip(b, end);
                }
                // With a block behind it, it was a selector.
                if b.get(end) != Some(&b'{') {
                    out.push_str(&css[copied..i]);
                    let _ = write!(out, "{name}:{};", &css[colon + 1..end]);
                    copied = i;
                }
                i = end;
            }
            _ => (fresh, i) = (false, skip(b, i)),
        }
    }
    out.push_str(&css[copied..]);
    out
}

// ----- elements -----

fn escape(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' | '\n' | '\r' => out.push(' '),
            // XML knows no way to write these.
            c if c < ' ' || matches!(c, '\u{fffe}' | '\u{ffff}') => {}
            c => out.push(c),
        }
    }
}

fn is_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Puts the values of custom properties in place of `var()`.
fn substitute(text: &str, style: Option<&ComputedStyle>) -> String {
    let mut text = text.to_owned();
    for _ in 0..16 {
        let Some(at) = text.find("var(") else { break };
        let end = skip(text.as_bytes(), at + 3);
        let inner = text.get(at + 4..end.saturating_sub(1)).unwrap_or("");
        let (name, other) = inner.split_once(',').unwrap_or((inner, ""));
        let value = style.and_then(|s| s.custom_property(name.trim())).unwrap_or(other).trim().to_owned();
        if text.len() + value.len() > 1 << 16 {
            break;
        }
        text.replace_range(at..end, &value);
    }
    text
}

/// A paint value as `usvg` reads it.
fn plain(value: &str) -> &str {
    match value.trim() {
        v if v.eq_ignore_ascii_case("currentcolor") => "currentColor",
        v if v.eq_ignore_ascii_case("transparent") => "none",
        v => v,
    }
}

fn css_color(c: Rgba) -> String {
    match c.a {
        255 => format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b),
        a => format!("rgba({},{},{},{:.3})", c.r, c.g, c.b, f32::from(a) / 255.0),
    }
}

struct Writer<'a> {
    doc: &'a Document,
    styles: &'a StyleMap,
    /// Whether pictures may be embedded.
    images: bool,
    out: String,
    /// Ids that others may refer to: written, and asked for.
    written: HashSet<String>,
    wanted: Vec<String>,
    failed: bool,
}

impl Writer<'_> {
    /// Notes `url(#id)`.
    fn refer(&mut self, value: &str) {
        for part in value.split("url(").skip(1) {
            let part = part.trim_start_matches([' ', '"', '\'']);
            if let Some(id) = part.strip_prefix('#') {
                let end = id.find([')', '"', '\'', ' ']).unwrap_or(id.len());
                self.wanted.push(id[..end].to_owned());
            }
        }
    }

    fn attribute(&mut self, name: &str, value: &str) {
        self.refer(value);
        let _ = write!(self.out, " {name}=\"");
        escape(value, &mut self.out);
        self.out.push('"');
    }

    /// Writes an element with everything inside. `size` is for the outermost
    /// one.
    fn element(&mut self, node: NodeId, size: Option<(f32, f32)>, depth: u32) {
        let doc = self.doc;
        if depth > MAX_DEPTH || self.out.len() > MAX_TEXT {
            self.failed = true;
            return;
        }
        let Some(name) = doc.tag_name(node).filter(|n| is_name(n)) else { return };
        // Never drawn, or not by `lean_paint`.
        let mute = ["script", "foreignObject", "title", "desc", "metadata", "text", "animate", "animateTransform", "set"];
        if doc.namespace(node) != Some(Namespace::Svg) || mute.contains(&name) {
            return;
        }
        let style = self.styles.get(node).map(|s| &**s);
        let shape = matches!(
            name,
            "g" | "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" | "use" | "image" | "a"
        );
        if shape && style.is_some_and(|s| s.layout.display == Display::None) {
            return;
        }
        let root = size.is_some();
        // What inline symbols inherit comes from their `<use>`.
        let above = doc.parent(node).filter(|_| !root).and_then(|p| self.styles.get(p)).map(|s| &**s);

        self.out.push('<');
        self.out.push_str(name);
        if let Some((w, h)) = size {
            let _ = write!(
                self.out,
                " xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"{w}\" height=\"{h}\""
            );
        }
        let mut css = String::new();
        if let Some(s) = style {
            if root || above.is_some_and(|p| p.text.color != s.text.color) {
                let _ = write!(css, "color:{};", css_color(s.text.color));
            }
            if !root && s.rare.opacity < 1.0 {
                let _ = write!(css, "opacity:{};", s.rare.opacity);
            }
            if s.text.visibility != Visibility::Visible
                && (root || above.is_none_or(|p| p.text.visibility == Visibility::Visible))
            {
                css.push_str("visibility:hidden;");
            }
            for (property, custom) in PAINT {
                let Some(value) = s.custom_property(custom) else { continue };
                // The same value as around it is inherited, and an attribute
                // of the element wins over that.
                let inherited = above.and_then(|p| p.custom_property(custom)) == Some(value);
                let outer = doc.parent(node).and_then(|p| self.styles.get(p)).and_then(|p| p.custom_property(custom));
                let own = doc.attr_by_name(node, property).is_some() && outer == Some(value);
                if !inherited && !own {
                    let _ = write!(css, "{property}:{};", plain(value));
                }
            }
        }
        for attr in doc.attrs(node) {
            let name = doc.atom_str(attr.name);
            let skipped = name.starts_with("on")
                || root && matches!(name, "width" | "height" | "x" | "y" | "transform")
                || !is_name(name);
            match attr.namespace {
                _ if skipped => continue,
                Namespace::None if name == "style" => css.push_str(&substitute(attr.value, style)),
                Namespace::None if name == "id" => {
                    self.written.insert(attr.value.to_owned());
                    self.attribute(name, attr.value);
                }
                Namespace::None | Namespace::XLink => {
                    if name == "href" {
                        // Only what is part of the document is drawn: other
                        // files would have to be asked for first.
                        let value = attr.value.trim();
                        let embedded = value.get(..5).is_some_and(|v| v.eq_ignore_ascii_case("data:"));
                        if !(value.starts_with('#') || embedded && self.images) {
                            continue;
                        }
                        self.wanted.extend(value.strip_prefix('#').map(str::to_owned));
                    }
                    let name = if attr.namespace == Namespace::XLink { &*format!("xlink:{name}") } else { name };
                    let value = substitute(attr.value, style);
                    self.attribute(name, if PAINT.iter().any(|p| p.0 == name) { plain(&value) } else { &value });
                }
                _ => {}
            }
        }
        if !css.is_empty() {
            self.attribute("style", &css);
        }
        self.out.push('>');
        if name == "style" {
            escape(&doc.text_content(node), &mut self.out);
        }
        for child in doc.children(node).filter(|&c| doc.is_element(c)) {
            self.element(child, None, depth + 1);
        }
        if !root {
            self.close(name);
        }
    }

    fn close(&mut self, name: &str) {
        let _ = write!(self.out, "</{name}>");
    }
}

/// The numbers of a `viewBox` that give a size.
fn view_box(doc: &Document, svg: NodeId) -> Option<(f32, f32)> {
    let mut n = doc
        .attr(svg, a::VIEW_BOX)?
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<f32>().ok().filter(|v| v.is_finite()));
    Some((n.nth(2)??, n.next()??)).filter(|s| s.0 > 0.0 && s.1 > 0.0)
}

/// The size to draw for: as declared, else in the proportions of the
/// `viewBox`. The attributes `width` and `height` are part of the style.
fn size_of(doc: &Document, style: Option<&ComputedStyle>, svg: NodeId) -> (f32, f32) {
    let px = |s: &lean_style::Size| match s {
        lean_style::Size::Length(lean_style::LengthPercentage::Px(v)) if *v > 0.0 && v.is_finite() => Some(*v),
        _ => None,
    };
    let (w, h) = style.map_or((None, None), |s| (px(&s.layout.width), px(&s.layout.height)));
    let view = view_box(doc, svg);
    match (w, h, view) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some(v)) => (w, w * v.1 / v.0),
        (None, Some(h), Some(v)) => (h * v.0 / v.1, h),
        // SEAM: such an element fills its container; `lean_layout` does that
        // only for one without a picture.
        (None, None, Some(v)) => (300.0, 300.0 * v.1 / v.0),
        (w, h, None) => (w.unwrap_or(300.0), h.unwrap_or(150.0)),
    }
}

type Ids = HashMap<Atom, NodeId>;

fn ids_of(doc: &Document) -> Ids {
    let mut ids = Ids::new();
    for n in doc.descendants(doc.root()) {
        if let Some(id) = doc.id(n) {
            ids.entry(id).or_insert(n);
        }
    }
    ids
}

/// An `<svg>` element as a file, and its size. `None` if there is nothing to
/// draw or too much.
fn serialize(
    doc: &Document,
    styles: &StyleMap,
    svg: NodeId,
    images: bool,
    ids: &mut Option<Ids>,
) -> Option<(String, (f32, f32))> {
    let size = size_of(doc, styles.get(svg).map(|s| &**s), svg);
    let mut w =
        Writer { doc, styles, images, out: String::new(), written: HashSet::new(), wanted: Vec::new(), failed: false };
    w.element(svg, Some(size), 0);
    let mut inlined = 0;
    while let Some(id) = w.wanted.pop() {
        if w.failed || inlined >= MAX_REFERENCES || w.written.contains(&id) {
            continue;
        }
        let ids = ids.get_or_insert_with(|| ids_of(doc));
        let target = doc.atom(&id).and_then(|id| ids.get(&id)).copied();
        // An element around this one would contain itself.
        if let Some(target) = target.filter(|&t| t != svg && !doc.ancestors(svg).any(|n| n == t)) {
            inlined += 1;
            w.out.push_str("<defs>");
            w.element(target, None, 1);
            w.close("defs");
        }
        w.written.insert(id);
    }
    w.close("svg");
    (!w.failed).then_some((w.out, size))
}

struct Drawing {
    image: Option<ResolvedImage>,
    bytes: usize,
    /// When it was asked for last.
    used: u64,
}

/// The inline drawings of a page. Equal ones share a picture.
pub(crate) struct Drawings {
    /// Whether the page allows pictures inside them.
    images: bool,
    known: HashMap<u64, Drawing>,
    ids: Option<Ids>,
    bytes: usize,
    pass: u64,
}

impl Drawings {
    pub fn new(page: &PageSecurity) -> Drawings {
        Drawings { images: page.allows_embedded_images(), known: HashMap::new(), ids: None, bytes: 0, pass: 0 }
    }

    /// The page has other policies now.
    pub fn set_page(&mut self, page: &PageSecurity) {
        self.images = page.allows_embedded_images();
    }

    /// The picture of an `<svg>` element.
    pub fn picture(
        &mut self,
        doc: &Document,
        styles: &StyleMap,
        store: &ImageStore,
        svg: NodeId,
    ) -> Option<ResolvedImage> {
        let (text, (width, height)) = serialize(doc, styles, svg, self.images, &mut self.ids)?;
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        let (pass, total) = (self.pass, &mut self.bytes);
        let drawing = self.known.entry(hasher.finish()).or_insert_with(|| {
            let bytes = text.len();
            *total += bytes;
            let id = add(store, text);
            let image = id.map(|id| ResolvedImage { id, size: Size::new(width, height) });
            Drawing { image, bytes, used: pass }
        });
        drawing.used = pass;
        drawing.image
    }

    /// The document has changed.
    pub fn changed(&mut self) {
        self.ids = None;
    }

    /// Before the whole page is laid out.
    pub fn begin(&mut self) {
        self.pass += 1;
        self.ids = None;
    }

    /// After the whole page was laid out: forgets what it does not use, if
    /// that has become much.
    pub fn end(&mut self, store: &ImageStore) {
        self.ids = None;
        if self.bytes <= BUDGET {
            return;
        }
        let (pass, total) = (self.pass, &mut self.bytes);
        self.known.retain(|_, d| {
            let keep = d.used == pass;
            if !keep {
                *total -= d.bytes;
                if let Some(image) = d.image {
                    store.remove(image.id);
                }
            }
            keep
        });
    }
}

/// SEAM: `ImageStore::add_svg_with` will take the element without the parts
/// written here for the root.
fn add(store: &ImageStore, text: String) -> Option<lean_paint::ImageId> {
    store.add(Arc::<[u8]>::from(text.into_bytes())).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_style::StyleContext;

    fn draw(html: &str) -> (String, (f32, f32)) {
        // As if every sheet was a linked one.
        let html = html.replace("<style>", "\0").replace("</style>", "\0");
        let parts: Vec<&str> = html.split('\0').collect();
        let html: String = match parts[..] {
            [a, css, b] => format!("{a}<style>{}</style>{b}", expose(css.into())),
            _ => html.clone(),
        };
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let styles = lean_style::compute_styles(&doc, &StyleContext::new(400.0, 300.0));
        let svg = doc.descendants(doc.root()).filter(|&n| doc.tag(n) == Some(a::SVG)).last().unwrap();
        let out = serialize(&doc, &styles, svg, true, &mut None).unwrap();
        assert!(add(&ImageStore::new(1 << 20), out.0.clone()).is_some(), "{}", out.0);
        out
    }

    #[test]
    fn paint_properties_are_repeated() {
        let e = |s: &str| expose(s.to_owned());
        assert_eq!(e("a{color:red}"), "a{color:red}");
        assert_eq!(e("a{fill:red}"), "a{--lean-fill:red;fill:red}");
        assert_eq!(e("a{x:y;stroke : var(--a, b)!important;}"), "a{x:y;--lean-stroke: var(--a, b)!important;stroke : var(--a, b)!important;}");
        // Not declarations of these.
        for s in [
            "a{object-fit:fill;background:url(data:x;fill:red)}",
            "a{content:';fill:red'}",
            "/*;fill:red*/ a{}",
            ".fill{} fill:hover{color:red}",
            "a{-webkit-text-fill-color:red;fills:1}",
        ] {
            assert_eq!(e(s), s);
        }
        // Damaged text must not hang or panic.
        for s in ["a{fill:", "a{fill:(((", "fill", "a{fill:url(", "a{fill:'\\", "\u{e9};stroke:\u{e9}", "a{fill:/*"] {
            e(s);
        }
    }

    #[test]
    fn colors_come_from_the_page() {
        let (text, size) = draw(
            "<style>.icon{fill:currentColor} .icon .b{fill:var(--c)} :root{--c:#123456}</style><p style='color:#ff0000'>\
             <svg class=icon width=16 height=16 viewBox='0 0 32 32'><path d='M0 0h9v9z'/><path class=b d='M0 0h9v9z'/>\
             <path fill=none stroke=currentcolor d='M0 0h9'/><g style='fill:var(--c)'></g></svg>",
        );
        assert_eq!(size, (16.0, 16.0));
        assert!(text.contains("color:#ff0000;fill:currentColor;"), "{text}");
        assert_eq!(text.matches("fill:#123456").count(), 2, "{text}");
        assert!(text.contains("fill=\"none\" stroke=\"currentColor\""), "{text}");
    }

    #[test]
    fn symbols_are_inlined_once() {
        let (text, size) = draw(
            "<svg style='display:none'><symbol id=s viewBox='0 0 8 8'><path fill='url(#g)' d='M0 0h8v8z'/><use href='#s'/></symbol>\
             <linearGradient id=g><stop offset=0 stop-color=red /></linearGradient></svg>\
             <svg width=20 viewBox='0 0 8 4'><use xlink:href='#s'/><use href='#s'/><use href='#nothing'/></svg>",
        );
        assert_eq!(size, (20.0, 10.0));
        assert_eq!(text.matches("<symbol").count(), 1, "{text}");
        assert_eq!(text.matches("<linearGradient").count(), 1, "{text}");
    }

    #[test]
    fn anything_goes_into_xml() {
        let (text, _) = draw(
            "<svg onload=x a:b=1 1x=2 data-x='<&\"\u{1}'><title>&nbsp;</title><!-- -- --><path d='M0 0h1v1z' id='a&b'>\
             <foreignObject><div>x</div></foreignObject><style>.a > .b{fill:red}</style></svg>",
        );
        assert!(!text.contains("onload") && !text.contains("div"), "{text}");
        let deep = format!("<svg>{}</svg>", "<g>".repeat(500));
        let doc = lean_dom::parse_html(deep.as_bytes(), None);
        let styles = lean_style::compute_styles(&doc, &StyleContext::new(400.0, 300.0));
        let svg = doc.descendants(doc.root()).find(|&n| doc.tag(n) == Some(a::SVG)).unwrap();
        assert!(serialize(&doc, &styles, svg, true, &mut None).is_none());
    }

    #[test]
    fn unused_drawings_go_when_there_are_many() {
        let store = ImageStore::new(1 << 20);
        let mut drawings = Drawings::new(&PageSecurity::new(&lean_style::Url::parse("http://a.test/").unwrap(), &[], None));
        let big = "M0 0h1".repeat(1000);
        for i in 0..500 {
            let html = format!("<svg width=5 height=5><path id=i{i} d='{big}'/></svg>");
            let doc = lean_dom::parse_html(html.as_bytes(), None);
            let styles = lean_style::compute_styles(&doc, &StyleContext::new(400.0, 300.0));
            let svg = doc.descendants(doc.root()).find(|&n| doc.tag(n) == Some(a::SVG)).unwrap();
            drawings.begin();
            assert!(drawings.picture(&doc, &styles, &store, svg).is_some());
            drawings.end(&store);
            assert!(drawings.bytes <= BUDGET);
            assert_eq!(store.memory_usage().encoded_bytes, drawings.bytes);
        }
    }
}
