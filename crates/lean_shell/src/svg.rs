//! Inline `<svg>` elements as pictures.
//!
//! `lean_paint` draws SVG files, so an element becomes a small file: its
//! subtree as XML, with what the page decides about it written into
//! attributes. That is the colour behind `currentColor`, the paint that style
//! sheets give (`fill` and the like), and the symbols that `<use>` refers to,
//! elsewhere in the document or in a file of the same origin.
//!
//! `lean_style` does not interpret the paint properties of SVG. In style sheets
//! they are the custom properties of [`PAINT_PROPERTIES`] for it, which cascade,
//! inherit and resolve `var()` the same way. Those that say where a shape is are
//! written as attributes, see [`svg_parts::geometry`].

pub(crate) mod foreign;

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use lean_dom::{atoms as a, Atom, Document, Namespace, NodeId};
use lean_layout::{ResolvedImage, Size};
use lean_paint::{FontContext, ImageStore};
use lean_style::{
    ComputedStyle, Display, FontFamily, FontStyle, MaskType, Rgba, StyleMap, TextStyle, Url, VectorEffect, Visibility,
    PAINT_PROPERTIES,
};

use crate::security::PageSecurity;
use crate::shadow::below;
use crate::svg_parts;

/// Bytes of drawings kept that the last layout did not use.
const BUDGET: usize = 2 << 20;
/// Largest element that is drawn, as text.
const MAX_TEXT: usize = 2 << 20;
/// `lean_paint` refuses deeper files.
const MAX_DEPTH: u32 = 120;
/// Elements inlined for one drawing.
const MAX_REFERENCES: usize = 200;

// ----- values -----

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

/// Longest value that is looked at for colours.
const MAX_COLOR: usize = 4096;

/// The value with this colour in the place of `currentcolor`, which
/// `lean_style` takes for black inside of functions. `None` if it is too long.
fn with_current(value: &str, current: Rgba) -> Option<String> {
    if value.len() > MAX_COLOR {
        return None;
    }
    const WORD: &str = "currentcolor";
    let color = css_color(current);
    let mut out = String::with_capacity(value.len());
    let mut done = 0;
    for (at, _) in value.to_ascii_lowercase().match_indices(WORD) {
        out.push_str(&value[done..at]);
        out.push_str(&color);
        done = at + WORD.len();
    }
    out.push_str(&value[done..]);
    Some(out)
}

/// A colour as `lean_style` reads it. `None` if it is none, or transparent.
pub(crate) fn work_out(value: &str, current: Rgba) -> Option<Rgba> {
    if value.len() > MAX_COLOR || value.contains([';', '}']) {
        return None;
    }
    let mut doc = lean_dom::parse_html(b"<b>", None);
    let b = doc.descendants(doc.root()).find(|&n| doc.tag_name(n) == Some("b"))?;
    let css = format!("color:{};background-color:{value}", css_color(current));
    doc.set_attr(b, "style", &css).ok()?;
    let styles = lean_style::compute_styles(&doc, &lean_style::StyleContext::new(1.0, 1.0));
    let color = styles.get(b)?.visual.background_color.resolve(current);
    // Also what a value that is none leaves behind.
    (color != Rgba::TRANSPARENT).then_some(color)
}

/// What drawings of one page have in common.
#[derive(Default)]
struct Shared {
    /// Total cost of embedded blocks across drawings of one layout pass.
    foreign: foreign::Budget,
    /// The elements with an id, once someone has asked.
    ids: Option<Ids>,
    /// Colours that only `lean_style` can read, and what they are.
    colors: HashMap<(String, Rgba), Option<String>>,
}

impl Shared {
    /// `usvg` knows the colours of CSS Color 3. The others are worked out as
    /// the colour of an element.
    fn color(&mut self, value: &str, current: Rgba) -> Option<String> {
        let open = value.find('(')?;
        let name = value[..open].trim_start();
        if name.eq_ignore_ascii_case("url") || ["rgb", "rgba"].contains(&name) && value.contains(',') {
            return None;
        }
        if self.colors.len() > 2000 {
            self.colors.clear();
        }
        let work_out = |(value, current): &(String, Rgba)| work_out(value, *current).map(css_color);
        let key = (with_current(value, current)?, current);
        self.colors.entry(key).or_insert_with_key(work_out).clone()
    }
}

/// A file that `<use>` refers to.
struct File {
    doc: Document,
    styles: StyleMap,
    ids: HashMap<Atom, NodeId>,
    /// In front of its ids, which could be those of the page too.
    prefix: String,
}

impl File {
    fn new(body: &[u8], number: usize) -> File {
        let doc = lean_dom::parse_html(body, Some("utf-8"));
        let styles = lean_style::compute_styles(&doc, &lean_style::StyleContext::new(1.0, 1.0));
        let mut ids = HashMap::new();
        for n in doc.descendants(doc.root()) {
            if let Some(id) = doc.id(n) {
                ids.entry(id).or_insert(n);
            }
        }
        File { doc, styles, ids, prefix: format!("leanium{number}-") }
    }
}

/// The files that drawings of a page refer to.
#[derive(Default)]
struct Files {
    /// URLs without fragment, by what is written in the document.
    links: HashMap<String, String>,
    /// By URL without fragment; `None` for those that are on their way or
    /// failed.
    known: HashMap<String, Option<Rc<File>>>,
    /// The `<svg>` elements that need them.
    users: HashMap<String, HashSet<NodeId>>,
}

impl Files {
    /// The file behind a reference and the id in it.
    fn find(&self, link: &str) -> Option<(Rc<File>, String)> {
        let (_, id) = link.split_once('#')?;
        Some((self.known.get(self.links.get(link)?)?.clone()?, id.to_owned()))
    }
}

struct Writer<'a> {
    surface: Option<foreign::Surface<'a>>,
    doc: &'a Document,
    styles: &'a StyleMap,
    shared: &'a mut Shared,
    /// Whether pictures may be embedded.
    images: bool,
    out: String,
    /// Ids that others may refer to: written, and asked for.
    written: HashSet<String>,
    wanted: Vec<String>,
    /// The files of the page, unless this writes one of them.
    files: Option<&'a Files>,
    /// What is needed from there.
    elsewhere: Vec<(Rc<File>, String)>,
    /// In front of all ids.
    prefix: &'a str,
    /// How much larger the picture is than the `viewBox` says.
    scale: f32,
    /// The size that percentages refer to.
    around: (f32, f32),
    failed: bool,
}

/// What [`Writer::font`] writes.
const FONT_PROPERTIES: [&str; 6] = ["font", "font-family", "font-size", "font-weight", "font-style", "letter-spacing"];

impl Writer<'_> {
    /// A value of a paint property as `usvg` reads it.
    fn paint(&mut self, property: &str, value: &str, style: Option<&ComputedStyle>) -> String {
        let value = substitute(value, style);
        let value = plain(&value);
        if matches!(property, "fill" | "stroke" | "stop-color") {
            let current = style.map_or(Rgba::BLACK, |s| s.text.color);
            if let Some(color) = self.shared.color(value, current) {
                return color;
            }
        }
        value.to_owned()
    }

    /// The font, as far as it is not that of the element `above`. What
    /// attributes say about it is part of the style.
    fn font(&self, s: &ComputedStyle, above: Option<&ComputedStyle>, css: &mut String) {
        let t = &s.text;
        let new = |same: fn(&TextStyle, &TextStyle) -> bool| above.is_none_or(|p| !same(&p.text, t));
        if new(|a, b| a.font_family == b.font_family) && !t.font_family.is_empty() {
            css.push_str("font-family:");
            for (i, family) in t.font_family.iter().enumerate() {
                css.push_str(if i > 0 { "," } else { "" });
                let generic = match family {
                    FontFamily::Named(name) => {
                        let _ = write!(css, "'{}'", name.replace(['\'', '\\', ';'], ""));
                        continue;
                    }
                    FontFamily::Serif => "serif",
                    FontFamily::Monospace => "monospace",
                    FontFamily::Cursive => "cursive",
                    FontFamily::Fantasy => "fantasy",
                    FontFamily::SystemUi => "system-ui",
                    _ => "sans-serif",
                };
                css.push_str(generic);
            }
            css.push(';');
        }
        if new(|a, b| a.font_size == b.font_size) {
            let _ = write!(css, "font-size:{}px;", t.font_size);
        }
        if new(|a, b| a.font_weight == b.font_weight) {
            let _ = write!(css, "font-weight:{};", t.font_weight);
        }
        if new(|a, b| a.font_style == b.font_style) {
            css.push_str(if t.font_style == FontStyle::Normal { "font-style:normal;" } else { "font-style:italic;" });
        }
        if new(|a, b| a.letter_spacing == b.letter_spacing) && (t.letter_spacing != 0.0 || above.is_some()) {
            let _ = write!(css, "letter-spacing:{}px;", t.letter_spacing);
        }
    }

    /// `usvg` does not know `vector-effect: non-scaling-stroke`: writes the
    /// lengths of a stroke smaller by what they are going to be scaled.
    /// SEAM: where both directions are scaled differently, or a `<use>` scales
    /// too, the line has another width than it should.
    fn fixed_stroke(&self, node: NodeId, css: &mut String) {
        let mut scale = self.scale;
        for n in std::iter::once(node).chain(self.doc.ancestors(node)) {
            if self.doc.namespace(n) != Some(Namespace::Svg) || self.doc.tag_name(n) == Some("svg") {
                break;
            }
            let own = self.styles.get(n).and_then(|s| matrix(s));
            let own = own.as_deref().or_else(|| self.doc.attr_by_name(n, "transform"));
            scale *= own.map_or(1.0, growth);
        }
        if !(scale > 1e-6 && scale.is_finite()) || (scale - 1.0).abs() < 1e-4 {
            return;
        }
        for (property, usual) in [("stroke-width", Some("1")), ("stroke-dasharray", None), ("stroke-dashoffset", None)] {
            let Some(value) = paint_text(self.doc, self.styles, node, property).or(usual.map(str::to_owned)) else { continue };
            let lengths = value.split([' ', ',']).filter(|v| !v.is_empty()).map(|v| {
                let v = v.strip_suffix("px").unwrap_or(v).parse::<f32>().ok()?;
                Some(format!("{}", v / scale))
            });
            if let Some(lengths) = lengths.take(1000).collect::<Option<Vec<_>>>() {
                let _ = write!(css, "{property}:{};", lengths.join(" "));
            }
        }
    }

    fn in_text(&self, node: NodeId) -> bool {
        self.doc.ancestors(node).any(|n| self.doc.tag_name(n) == Some("text"))
    }

    /// The declarations of a `style` attribute.
    fn declarations(&mut self, text: &str, style: Option<&ComputedStyle>, css: &mut String) {
        let (b, mut at) = (text.as_bytes(), 0);
        while at < b.len() {
            let mut end = at;
            while end < b.len() && b[end] != b';' {
                end = skip(b, end);
            }
            if let Some((name, value)) = text.get(at..end).and_then(|d| d.split_once(':')) {
                let name = name.trim();
                // These are part of the computed style.
                let done = ["color", "transform", "translate", "rotate", "scale", "transform-origin"].contains(&name)
                    || style.is_some() && FONT_PROPERTIES.contains(&name);
                if is_name(name.trim_start_matches('-')) && !name.starts_with("--") && !done {
                    let (value, important) = match value.rsplit_once('!') {
                        Some((v, i)) if i.trim().eq_ignore_ascii_case("important") => (v, true),
                        _ => (value, false),
                    };
                    let value = self.paint(name, value, style);
                    let _ = write!(css, "{name}:{value}{};", if important { "!important" } else { "" });
                }
            }
            at = end + 1;
        }
    }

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
        if !self.prefix.is_empty() && value.contains("url(") {
            let mut value = value.to_owned();
            for open in ["url(#", "url('#", "url(\"#"] {
                value = value.replace(open, &format!("{open}{}", self.prefix));
            }
            escape(&value, &mut self.out);
        } else {
            escape(value, &mut self.out);
        }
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
        let mute = [
            "script",
            "title",
            "desc",
            "metadata",
            "animate",
            "animateTransform",
            "set",
        ];
        if doc.namespace(node) != Some(Namespace::Svg) || mute.contains(&name) {
            return;
        }
        let style = self.styles.get(node).map(|s| &**s);
        let shape = matches!(
            name,
            "foreignObject"
                | "g"
                | "path"
                | "rect"
                | "circle"
                | "ellipse"
                | "line"
                | "polyline"
                | "polygon"
                | "use"
                | "image"
                | "a"
                | "text"
                | "tspan"
                | "textPath"
        );
        if shape && style.is_some_and(|s| s.layout.display == Display::None) {
            return;
        }
        let embedded = if name == "foreignObject" {
            let Some(image) = self.foreign(node) else {
                return;
            };
            Some(image)
        } else {
            None
        };
        let name = if embedded.is_some() { "g" } else { name };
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
            match (name, above) {
                ("text", _) => self.font(s, None, &mut css),
                ("tspan" | "textPath" | "a", Some(_)) => self.font(s, above, &mut css),
                _ => {}
            }
            for (property, custom) in PAINT_PROPERTIES {
                let Some(value) = s.custom_property(custom) else { continue };
                // The same value as around it is inherited, and an attribute
                // of the element wins over that.
                let inherited = above.and_then(|p| p.custom_property(custom)) == Some(value);
                let outer = doc.parent(node).and_then(|p| self.styles.get(p)).and_then(|p| p.custom_property(custom));
                let own = doc.attr_by_name(node, property).is_some() && outer == Some(value);
                if !inherited && !own {
                    let value = self.paint(property, value, style);
                    let _ = write!(css, "{property}:{value};");
                }
            }
        }
        let mut replaced = Vec::new();
        if !root && embedded.is_none() {
            for property in ["cx", "cy", "r", "rx", "ry", "x", "y", "width", "height", "d"] {
                if let Some(mut value) = svg_parts::geometry(doc, self.styles, node, property) {
                    // `usvg` does not calculate.
                    if value.starts_with("calc(") {
                        let v = svg_parts::length(&value, svg_parts::whole(property, self.around), 0.0);
                        value = v.unwrap_or(0.0).to_string();
                    }
                    self.attribute(property, &value);
                    replaced.push(property);
                }
            }
        }
        let moved = style.filter(|_| !root).and_then(matrix);
        if let Some(m) = &moved {
            self.attribute("transform", m);
        }
        for attr in doc.attrs(node) {
            let name = doc.atom_str(attr.name);
            // Scripts can set `xmlns` like any other attribute, and the root
            // has it. Twice would be no XML.
            let skipped = attr.namespace == Namespace::None && replaced.contains(&name)
                || embedded.is_some() && matches!(name, "width" | "height" | "x" | "y" | "href")
                || name.starts_with("on")
                || name == "xmlns"
                || moved.is_some() && name == "transform"
                || root && matches!(name, "width" | "height" | "x" | "y" | "transform")
                || !is_name(name);
            match attr.namespace {
                _ if skipped => continue,
                Namespace::None if name == "style" => self.declarations(attr.value, style, &mut css),
                Namespace::None if name == "id" => {
                    self.written.insert(attr.value.to_owned());
                    self.attribute(name, &format!("{}{}", self.prefix, attr.value));
                }
                Namespace::None | Namespace::XLink => {
                    if name == "href" {
                        let value = attr.value.trim();
                        if let Some((file, id)) = self.files.and_then(|f| f.find(value)) {
                            self.attribute("href", &format!("#{}{id}", file.prefix));
                            self.elsewhere.push((file, id));
                            continue;
                        }
                        let embedded = value.get(..5).is_some_and(|v| v.eq_ignore_ascii_case("data:"));
                        if !(value.starts_with('#') || embedded && self.images) {
                            continue;
                        }
                        if let Some(id) = value.strip_prefix('#') {
                            self.wanted.push(id.to_owned());
                            self.attribute("href", &format!("#{}{id}", self.prefix));
                            continue;
                        }
                    }
                    let name = if attr.namespace == Namespace::XLink { &*format!("xlink:{name}") } else { name };
                    let value = if PAINT_PROPERTIES.iter().any(|p| p.0 == name) {
                        self.paint(name, attr.value, style)
                    } else {
                        substitute(attr.value, style)
                    };
                    self.attribute(name, &value);
                }
                _ => {}
            }
        }
        // The SVG decoder sees only this subtree, not the page's sheets.
        // Keep local references on the group around embedded HTML as well.
        if let Some(s) = style {
            let mut reference = |name: &str, url: &str| {
                if let Some(id) = url.strip_prefix('#') {
                    if !id.is_empty()
                        && id
                            .chars()
                            .all(|c| c.is_alphanumeric() || "-_.:".contains(c))
                    {
                        let _ = write!(css, "{name}:url(#{id});");
                    }
                }
            };
            if let Some(lean_style::ClipPath::Fragment(url)) = s.rare.clip_path.as_deref() {
                reference("clip-path", url);
            }
            if let [lean_style::BackgroundImage::Url(url, _)] = &s.rare.mask_image[..] {
                reference("mask", url);
            }
        }
        if let Some(x) = style.and_then(|s| s.rare.extra.as_deref()) {
            if name == "mask" && x.mask_type == MaskType::Alpha {
                css.push_str("mask-type:alpha;");
            }
            if x.vector_effect == VectorEffect::NonScalingStroke {
                self.fixed_stroke(node, &mut css);
            }
        }
        if !css.is_empty() {
            self.attribute("style", &css);
        }
        self.out.push('>');
        if let Some(image) = embedded {
            self.out.push_str(&image);
            self.close(name);
            return;
        }
        if name == "style" {
            escape(&doc.text_content(node), &mut self.out);
        }
        let is_text = matches!(name, "text" | "tspan" | "textPath") || name == "a" && self.in_text(node);
        for child in doc.children(node) {
            if doc.is_element(child) {
                self.element(child, None, depth + 1);
            } else if let Some(text) = doc.text(child).filter(|_| is_text) {
                escape(text, &mut self.out);
            }
        }
        if !root {
            self.close(name);
        }
    }

    fn close(&mut self, name: &str) {
        let _ = write!(self.out, "</{name}>");
    }
}

/// One of [`PAINT_PROPERTIES`] as written, from the element or what it inherits
/// from.
pub(crate) fn paint_text(doc: &Document, styles: &StyleMap, node: NodeId, property: &str) -> Option<String> {
    let custom = PAINT_PROPERTIES.iter().find(|p| p.0 == property)?.1;
    let of = |n: NodeId| styles.get(n).and_then(|s| s.custom_property(custom));
    // These are not inherited.
    let most = if property.starts_with("stop-") { 1 } else { usize::MAX };
    for n in std::iter::once(node).chain(doc.ancestors(node)).take(most) {
        let style = styles.get(n).map(|s| &**s);
        let text = doc.attr_by_name(n, "style").unwrap_or("");
        let written = text.split(';').filter_map(|d| d.split_once(':')).rfind(|d| d.0.trim() == property);
        let sheet = of(n).filter(|v| doc.parent(n).and_then(of) != Some(*v));
        // Attributes of other elements mean something else.
        let attribute = || doc.attr_by_name(n, property).filter(|_| doc.namespace(n) == Some(Namespace::Svg));
        let value = written.map(|d| d.1).or(sheet).or_else(attribute);
        if let Some(v) = value.filter(|v| v.trim() != "inherit") {
            return Some(substitute(v, style).trim().to_owned());
        }
    }
    None
}

/// The transform that style sheets give an element inside a drawing. It
/// replaces the attribute.
pub(crate) fn matrix(style: &ComputedStyle) -> Option<String> {
    use lean_style::TransformOp as T;
    if !style.is_transformed() {
        return None;
    }
    let mut all = String::new();
    // SEAM: percentages refer to the box of the shape, which nobody knows
    // here. `lean_style` cannot tell its default origin, the centre, from one
    // that was set; for shapes the default is the origin of the drawing.
    let (x, y) = (style.rare.transform_origin.x.to_px(), style.rare.transform_origin.y.to_px());
    let (x, y) = (x.unwrap_or(0.0), y.unwrap_or(0.0));
    let _ = write!(all, "translate({x} {y})");
    for step in style.transforms() {
        let _ = match step {
            T::Matrix([a, b, c, d, e, f]) => write!(all, " matrix({a} {b} {c} {d} {e} {f})"),
            T::Translate(x, y) => write!(all, " translate({} {})", x.resolve(0.0), y.resolve(0.0)),
            T::Scale(x, y) => write!(all, " scale({x} {y})"),
            T::Rotate(angle) => write!(all, " rotate({angle})"),
            T::Skew(x, y) => {
                write!(all, " matrix(1 {} {} 1 0 0)", y.to_radians().tan(), x.to_radians().tan())
            }
        };
    }
    let _ = write!(all, " translate({} {})", -x, -y);
    Some(all)
}

/// How much a `transform` attribute makes things larger, as the mean of both
/// directions.
fn growth(transform: &str) -> f32 {
    let mut area = 1.0f32;
    for step in transform.split(')') {
        let Some((name, inside)) = step.split_once('(') else { break };
        let v: Vec<f32> = inside.split([' ', ',']).filter_map(|v| v.trim().parse().ok()).take(6).collect();
        area *= match (name.trim_matches([' ', ',']), &v[..]) {
            ("scale", [x]) => x * x,
            ("scale", [x, y, ..]) => x * y,
            ("matrix", [a, b, c, d, ..]) => a * d - b * c,
            _ => 1.0,
        };
    }
    area.abs().sqrt()
}

/// How much larger a drawing of a size is than its `viewBox`.
fn view_scale(doc: &Document, svg: NodeId, (w, h): (f32, f32)) -> f32 {
    let Some(view) = view_box(doc, svg) else { return 1.0 };
    let (x, y) = (w / view.0, h / view.1);
    match doc.attr_by_name(svg, "preserveAspectRatio") {
        Some(v) if v.trim() == "none" => (x * y).sqrt(),
        Some(v) if v.trim().ends_with("slice") => x.max(y),
        _ => x.min(y),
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

/// Elements by shadow root and id.
type Ids = HashMap<(Option<NodeId>, Atom), NodeId>;

fn ids_of(doc: &Document) -> Ids {
    let mut ids = Ids::new();
    for n in below(doc, doc.root()) {
        if let Some(id) = doc.id(n) {
            ids.entry((doc.containing_shadow_root(n), id)).or_insert(n);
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
    files: &Files,
    shared: &mut Shared,
    surface: Option<foreign::Surface<'_>>,
) -> Option<(String, (f32, f32))> {
    let size = size_of(doc, styles.get(svg).map(|s| &**s), svg);
    let mut w = Writer {
        surface,
        doc,
        styles,
        shared,
        images,
        out: String::new(),
        written: HashSet::new(),
        wanted: Vec::new(),
        files: Some(files),
        elsewhere: Vec::new(),
        prefix: "",
        scale: view_scale(doc, svg, size),
        around: view_box(doc, svg).unwrap_or(size),
        failed: false,
    };
    w.element(svg, Some(size), 0);
    let tree = doc.containing_shadow_root(svg);
    let mut inlined = 0;
    while let Some(id) = w.wanted.pop() {
        if w.failed || inlined >= MAX_REFERENCES || w.written.contains(&id) {
            continue;
        }
        let ids = w.shared.ids.get_or_insert_with(|| ids_of(doc));
        let target = doc.atom(&id).and_then(|id| ids.get(&(tree, id))).copied();
        // An element around this one would contain itself.
        if let Some(target) = target.filter(|&t| t != svg && !doc.ancestors(svg).any(|n| n == t)) {
            inlined += 1;
            w.out.push_str("<defs>");
            w.element(target, None, 1);
            w.close("defs");
        }
        w.written.insert(id);
    }
    let Writer { mut out, mut elsewhere, mut failed, .. } = w;
    let mut written: HashMap<String, HashSet<String>> = HashMap::new();
    while let Some((file, id)) = elsewhere.pop().filter(|_| !failed) {
        let mut w = Writer {
            surface: None,
            doc: &file.doc,
            styles: &file.styles,
            shared: &mut *shared,
            images,
            out,
            written: written.remove(&file.prefix).unwrap_or_default(),
            wanted: vec![id],
            files: None,
            elsewhere: Vec::new(),
            prefix: &file.prefix,
            scale: 1.0,
            around: size,
            failed,
        };
        while let Some(id) = w.wanted.pop() {
            if w.failed || inlined >= MAX_REFERENCES || w.written.contains(&id) {
                continue;
            }
            if let Some(&target) = file.doc.atom(&id).and_then(|id| file.ids.get(&id)) {
                inlined += 1;
                w.out.push_str("<defs>");
                w.element(target, None, 1);
                w.close("defs");
            }
            w.written.insert(id);
        }
        (out, failed) = (w.out, w.failed);
        written.insert(file.prefix.clone(), w.written);
    }
    out.push_str("</svg>");
    (!failed).then_some((out, size))
}

struct Drawing {
    image: Option<ResolvedImage>,
    bytes: usize,
    /// When it was asked for last.
    used: u64,
    has_text: bool,
}

/// The inline drawings of a page. Equal ones share a picture.
pub(crate) struct Drawings {
    /// Whether the page allows pictures inside them.
    images: bool,
    files: Files,
    known: HashMap<u64, Drawing>,
    shared: Shared,
    bytes: usize,
    pass: u64,
}

impl Drawings {
    pub fn new(page: &PageSecurity) -> Drawings {
        Drawings { images: page.allows_embedded_images(), files: Files::default(), known: HashMap::new(), shared: Shared::default(), bytes: 0, pass: 0 }
    }

    /// The page has other policies now.
    pub fn set_page(&mut self, page: &PageSecurity) {
        self.images = page.allows_embedded_images();
    }

    /// A `<use>` in the drawing `svg` refers to a place in another file, as
    /// written and as a URL. Returns whether that has to be asked for.
    pub fn refers(&mut self, svg: NodeId, link: &str, url: &Url) -> bool {
        let files = &mut self.files;
        let file = without_fragment(url);
        files.links.insert(link.to_owned(), file.clone());
        files.users.entry(file.clone()).or_default().insert(svg);
        let new = !files.known.contains_key(&file);
        if new {
            files.known.insert(file, None);
        }
        new
    }

    /// The file of a URL is here. Returns the `<svg>` elements to draw again.
    pub fn arrived(&mut self, url: &str, body: &[u8]) -> Vec<NodeId> {
        if body.len() > MAX_TEXT {
            return Vec::new();
        }
        let file = File::new(body, self.files.known.len());
        self.files.known.insert(url.to_owned(), Some(Rc::new(file)));
        self.files.users.remove(url).into_iter().flatten().collect()
    }

    /// The picture of an `<svg>` element.
    pub fn picture(
        &mut self,
        doc: &Document,
        styles: &StyleMap,
        store: &ImageStore,
        fonts: &FontContext,
        svg: NodeId,
        images: &dyn lean_layout::ImageResolver,
    ) -> Option<ResolvedImage> {
        let surface = foreign::Surface {
            store,
            fonts,
            images,
        };
        let (text, (width, height)) = serialize(
            doc,
            styles,
            svg,
            self.images,
            &self.files,
            &mut self.shared,
            Some(surface),
        )?;
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        let (pass, total) = (self.pass, &mut self.bytes);
        let drawing = self.known.entry(hasher.finish()).or_insert_with(|| {
            let bytes = text.len();
            *total += bytes;
            let has_text = text.contains("<text");
            let id = add(store, text);
            if let Some(id) = id.filter(|_| has_text) {
                store.load_svg_fonts(id, fonts);
            }
            let image = id.map(|id| ResolvedImage { id, size: Size::new(width, height) });
            Drawing { image, bytes, used: pass, has_text }
        });
        drawing.used = pass;
        drawing.image
    }

    /// There are other fonts than before.
    pub fn use_fonts(&self, store: &ImageStore, fonts: &FontContext) {
        for image in self.known.values().filter(|d| d.has_text).filter_map(|d| d.image) {
            store.load_svg_fonts(image.id, fonts);
        }
    }

    /// The document has changed.
    pub fn changed(&mut self) {
        self.shared.foreign = Default::default();
        self.shared.ids = None;
    }

    /// Before the whole page is laid out.
    pub fn begin(&mut self) {
        self.pass += 1;
        self.changed();
    }

    /// After the whole page was laid out: forgets what it does not use, if
    /// that has become much.
    pub fn end(&mut self, store: &ImageStore) {
        self.shared.ids = None;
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

/// A URL as files are known by.
pub(crate) fn without_fragment(url: &Url) -> String {
    url.as_str().split('#').next().unwrap_or("").to_owned()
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
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let cx = StyleContext::new(400.0, 300.0);
        let sheets = lean_style::collect_sheets(&doc, &cx);
        let styles = lean_style::compute_styles_with(&doc, &cx, &sheets);
        let svg = doc.descendants(doc.root()).filter(|&n| doc.tag(n) == Some(a::SVG)).last().unwrap();
        let out = serialize(&doc, &styles, svg, true, &Files::default(), &mut Shared::default(), None).unwrap();
        assert!(add(&ImageStore::new(1 << 20), out.0.clone()).is_some(), "{}", out.0);
        out
    }

    #[test]
    fn geometry_overrides_presentation_attributes() {
        let (xml, _) = draw("<style>rect{x:5px;width:7px}path{d:path('M0 0L5 6')}</style><svg><rect x=1 width=2 height=3 /><path d='M1 1'/></svg>");
        assert!(xml.contains(r#"x="5px""#) && xml.contains(r#"width="7px""#), "{xml}");
        assert!(xml.contains(r#"d="M0 0L5 6""#), "{xml}");
        assert!(!xml.contains(r#"x="1""#) && !xml.contains("M1 1") && xml.contains(r#"height="3""#), "{xml}");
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
    fn current_colors_are_replaced_once() {
        let red = Rgba { r: 255, g: 0, b: 0, a: 255 };
        let with = |v: &str| with_current(v, red);
        assert_eq!(with("color-mix(in srgb, CurrentColor, é currentcolor)").as_deref(), Some("color-mix(in srgb, #ff0000, é #ff0000)"));
        assert_eq!(with("lab(1 2 3)").as_deref(), Some("lab(1 2 3)"));
        assert!(with(&"currentcolor ".repeat(300)).is_some_and(|v| v == "#ff0000 ".repeat(300)));
        assert_eq!(with(&"currentcolor ".repeat(100_000)), None);
    }

    /// Classes as Tailwind makes them, with colours that `usvg` cannot read.
    #[test]
    fn strokes_can_keep_their_width() {
        let svg = |inside: &str| {
            let html = format!("<style>.n{{vector-effect:non-scaling-stroke}} mask{{mask-type:alpha}}</style><svg width=80 height=40 viewBox='0 0 8 4'>{inside}</svg>");
            draw(&html).0
        };
        let has = |inside: &str, want: &str| {
            let out = svg(inside);
            assert!(out.contains(want), "{want} in {out}");
        };
        has("<path class=n d='M0 0h1' stroke-width=2 />", "stroke-width:0.2;");
        has("<path class=n d='M0 0h1'/>", "stroke-width:0.1;");
        has("<g stroke-width=3 transform='scale(2)'><path class=n transform='rotate(9) scale(1.5,1.5)' style='stroke-dasharray:3px,6' d='M0 0h1'/></g>", "stroke-width:0.1;stroke-dasharray:0.1 0.2;");
        assert!(!svg("<path d='M0 0h1' stroke-width=2 />").contains("stroke-width:"));
        has("<mask id=m><path d='M0 0h1'/></mask>", "mask-type:alpha");
    }

    #[test]
    fn any_color_works() {
        let (text, _) = draw(
            "<style>@layer theme{:root{--sky:oklch(74.6% .16 232.661)}} @layer u{.a{fill:var(--sky)} .b{stroke:hsl(120deg 100% 50% / .5)}
             .c{fill:#0006;fill:color-mix(in srgb,currentColor 50%,transparent)} .w{stroke-width:3} .n{fill:nonsense(1)}}
             .t{transform:translate(2px,3px) rotate(90deg);transform-origin:4px 0} .h{display:none} .o{opacity:.5} stop{stop-color:lab(0% 0 0)}</style>
             <svg width=8 height=8 style='color:#fff'><path class=a d='M0 0h9v9z'/><path class='b w' fill=none d='M0 0h9'/>
             <path class=c d='M0 0h1v1z'/><path class='n' d='M0 0h1v1z'/><g class=t transform='scale(9)'><rect class=o width=1 height=1 style='fill:hwb(0 0% 0%)!important;--x:1'/></g>
             <path class=h id=gone d=''/><path fill='oklab(1 0 0)' stroke='url(#g)'/><linearGradient id=g><stop/></linearGradient></svg>",
        );
        for part in [
            "style=\"fill:#00bc", "stroke:rgba(0,255,0,0.502);stroke-width:3;", "fill:rgba(255,255,255,0.502);",
            "transform=\"translate(4 0) translate(2 3) rotate(90) translate(-4 -0)\"", "opacity:0.5;fill:#ff0000!important;\"",
            "fill=\"#ffffff\"", "stop-color:#000000;",
        ] {
            assert!(text.contains(part), "{part} is not in {text}");
        }
        assert!(!text.contains("gone") && !text.contains("scale(9)") && !text.contains("--x"), "{text}");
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
    fn places_in_other_files_are_inlined() {
        let html = "<svg width=20 height=20><path id=p d='M0 0h1v1z'/><use href='i.svg#a'/><use xlink:href='i.svg#a'/><use href='i.svg#none'/><use href='j.svg#a'/></svg>";
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let styles = lean_style::compute_styles(&doc, &StyleContext::new(400.0, 300.0));
        let svg = doc.descendants(doc.root()).find(|&n| doc.tag(n) == Some(a::SVG)).unwrap();
        let page = Url::parse("http://a.test/x").unwrap();
        let store = ImageStore::new(1 << 20);
        let mut drawings = Drawings::new(&PageSecurity::new(&page, &[], None));
        for (link, new) in [("i.svg#a", true), ("i.svg#none", false), ("j.svg#a", true)] {
            assert_eq!(drawings.refers(svg, link, &page.join(link).unwrap()), new);
        }
        let before = drawings
            .picture(
                &doc,
                &styles,
                &store,
                &FontContext::new(),
                svg,
                &lean_layout::NoImages,
            )
            .unwrap()
            .id;
        let file = "<?xml version='1.0'?><svg xmlns='http://www.w3.org/2000/svg'><style>.k{fill:lime}</style>\
            <linearGradient id='p'><stop/></linearGradient><symbol id='a' viewBox='0 0 8 8'><path class='k' d='M0 0h8v8z'/>\
            <path fill='url(#p)' d='M0 0h1'/><script>x</script></symbol></svg>";
        assert_eq!(drawings.arrived("http://a.test/i.svg", file.as_bytes()), [svg]);
        assert_ne!(drawings.picture(&doc, &styles, &store, &FontContext::new(), svg, &lean_layout::NoImages).unwrap().id, before);
        let (text, _) = serialize(&doc, &styles, svg, true, &drawings.files, &mut Shared::default(), None).unwrap();
        for (part, count) in [("<symbol id=\"leanium0-a\"", 0), ("<symbol", 1), ("href=\"#", 3), ("fill:lime", 1), ("url(#leanium", 1), ("<linearGradient", 1), ("script", 0), (" id=\"p\"", 1)] {
            if count > 0 {
                assert_eq!(text.matches(part).count(), count, "{part} in {text}");
            } else {
                assert!(part.contains("leanium0") || !text.contains(part), "{part} in {text}");
            }
        }
    }

    #[test]
    fn anything_goes_into_xml() {
        let (text, _) = draw(
            "<svg onload=x a:b=1 1x=2 data-x='<&\"\u{1}'><title>&nbsp;</title><!-- -- --><path d='M0 0h1v1z' id='a&b'>\
             <foreignObject><div>x</div></foreignObject><style>.a > .b{fill:red}</style></svg>",
        );
        assert!(!text.contains("onload") && !text.contains("div"), "{text}");
        // As scripts make drawings, without a namespace for the name.
        let mut doc = lean_dom::parse_html(b"<svg><g><path d='M0 0h1v1z'/></g></svg>", None);
        let parts: Vec<_> = doc.descendants(doc.root()).filter(|&n| doc.namespace(n) == Some(Namespace::Svg)).collect();
        for &node in &parts {
            doc.set_attr(node, "xmlns", "http://www.w3.org/2000/svg").unwrap();
        }
        let styles = lean_style::compute_styles(&doc, &StyleContext::new(400.0, 300.0));
        let (text, _) = serialize(&doc, &styles, parts[0], true, &Files::default(), &mut Shared::default(), None).unwrap();
        assert!(add(&ImageStore::new(1 << 20), text.clone()).is_some(), "{text}");
        let deep = format!("<svg>{}</svg>", "<g>".repeat(500));
        let doc = lean_dom::parse_html(deep.as_bytes(), None);
        let styles = lean_style::compute_styles(&doc, &StyleContext::new(400.0, 300.0));
        let svg = doc.descendants(doc.root()).find(|&n| doc.tag(n) == Some(a::SVG)).unwrap();
        assert!(serialize(&doc, &styles, svg, true, &Files::default(), &mut Shared::default(), None).is_none());
    }

    #[test]
    fn text_has_the_font_of_the_page() {
        let html = "<style>svg{font:italic 20px/1 Menlo,monospace} .b{font-weight:700} text{text-anchor:middle}</style>\
            <svg width=90 height=30 font-size=9><text y=20>a<tspan class=b>b &amp;</tspan><a href='#'>c</a></text><g font-size=7><text>d</text></g></svg>";
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let styles = lean_style::compute_styles(&doc, &StyleContext::new(400.0, 300.0));
        let svg = doc.descendants(doc.root()).find(|&n| doc.tag(n) == Some(a::SVG)).unwrap();
        let (text, _) = serialize(&doc, &styles, svg, true, &Files::default(), &mut Shared::default(), None).unwrap();
        let twice = ["font-family:'Menlo',monospace;", "font-style:italic", "text-anchor:middle"];
        for part in twice.into_iter().chain(["font-weight:700", ">a<tspan", "b &amp;</tspan><a", ">c</a></text>"]) {
            assert_eq!(text.matches(part).count(), 1 + twice.contains(&part) as usize, "{part} in {text}");
        }
        // An attribute wins over what is inherited, and a rule over that.
        assert_eq!((text.matches("font-size:20px").count(), text.matches("font-size:7px").count()), (1, 1), "{text}");
        let store = ImageStore::new(1 << 20);
        let fonts = FontContext::new();
        let mut drawings = Drawings::new(&PageSecurity::new(&Url::parse("http://a.test/").unwrap(), &[], None));
        let id = drawings.picture(&doc, &styles, &store, &fonts, svg, &lean_layout::NoImages).unwrap().id;
        assert!(!store.load_svg_fonts(id, &fonts), "it has them");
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
            assert!(drawings
                .picture(
                    &doc,
                    &styles,
                    &store,
                    &FontContext::new(),
                    svg,
                    &lean_layout::NoImages
                )
                .is_some());
            drawings.end(&store);
            assert!(drawings.bytes <= BUDGET);
            assert_eq!(store.memory_usage().encoded_bytes, drawings.bytes);
        }
    }
}
