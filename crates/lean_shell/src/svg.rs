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

use base64::{engine::general_purpose::STANDARD, Engine};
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

fn escape(text: &str, out: &mut impl Write) -> std::fmt::Result {
    for c in text.chars() {
        match c {
            '&' => out.write_str("&amp;"),
            '<' => out.write_str("&lt;"),
            '>' => out.write_str("&gt;"),
            '"' => out.write_str("&quot;"),
            '\t' | '\n' | '\r' => out.write_char(' '),
            // XML knows no way to write these.
            c if c < ' ' || matches!(c, '\u{fffe}' | '\u{ffff}') => continue,
            c => out.write_char(c),
        }?;
    }
    Ok(())
}

fn is_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Puts the values of custom properties in place of `var()`.
fn substitute(text: &str, style: Option<&ComputedStyle>) -> String {
    substitute_checked(text, style, &mut Work::Unlimited).unwrap_or_default()
}

/// Only HTML clips replay these values against a shared geometry budget.
pub(crate) enum Work<'a> {
    Unlimited,
    Limited(&'a mut usize),
}

impl Work<'_> {
    pub(crate) fn charge(&mut self, cost: usize) -> Option<()> {
        if let Self::Limited(left) = self {
            let enough = **left >= cost;
            **left = left.saturating_sub(cost);
            enough.then_some(())?;
        }
        Some(())
    }

    pub(crate) fn bytes(&mut self, len: usize) -> Option<()> {
        self.charge(len.div_ceil(4))
    }

    pub(crate) fn property(&mut self, style: &ComputedStyle, name: &str) -> Option<()> {
        if matches!(self, Self::Limited(_)) {
            self.bytes(style.custom_property_bytes(name))?;
        }
        Some(())
    }
}

fn substitute_checked(text: &str, style: Option<&ComputedStyle>, work: &mut Work<'_>) -> Option<String> {
    let mut text = text.to_owned();
    for _ in 0..16 {
        let Some(at) = text.find("var(") else { break };
        let end = skip(text.as_bytes(), at + 3);
        let inner = text.get(at + 4..end.saturating_sub(1)).unwrap_or("");
        let (name, other) = inner.split_once(',').unwrap_or((inner, ""));
        if let Some(style) = style {
            work.property(style, name.trim())?;
        }
        let value = style.and_then(|s| s.custom_property(name.trim())).unwrap_or(other).trim().to_owned();
        if text.len() + value.len() > 1 << 16 {
            break;
        }
        work.bytes(text.len() + value.len())?;
        text.replace_range(at..end, &value);
    }
    Some(text)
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

/// A same-origin SVG file that a drawing refers to.
struct File {
    #[cfg(test)]
    image_attempts: std::cell::Cell<usize>,
    root: Option<NodeId>,
    generated_id: Option<String>,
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
        let root = doc
            .document_element()
            .and_then(|h| doc.children(h).find(|&n| doc.tag(n) == Some(a::BODY)))
            .and_then(|body| doc.first_element_child(body))
            .filter(|&n| doc.tag(n) == Some(a::SVG) && doc.namespace(n) == Some(Namespace::Svg));
        // A whole-file alias lives outside the namespace of local references
        // (leaniumN-...). Never install it in the source document or its id map.
        let generated_id = root.filter(|&n| doc.id(n).is_none()).map(|_| {
            let mut id = format!("leanium{number}");
            while doc.peek_atom(&id).is_some() {
                id.push('_');
            }
            id
        });
        File {
            #[cfg(test)]
            image_attempts: Default::default(),
            root, generated_id, doc, styles, ids, prefix: format!("leanium{number}-"),
        }
    }

    fn target<'a>(&'a self, link: &'a str) -> Option<&'a str> {
        if let Some((_, id)) = link.split_once('#') {
            // A generated name must not make a missing fragment resolve.
            if self.generated_id.as_deref() == Some(id) {
                return None;
            }
            return Some(id);
        }
        // A short link may repeat a long root id many times.
        self.generated_id.as_deref().or_else(|| self.doc.attr_by_name(self.root?, "id")).filter(|id| id.len() <= 4096)
    }

    fn fragment(&self, id: &str) -> Option<NodeId> {
        self.ids.get(&self.doc.peek_atom(id)?).copied()
    }

    /// Stage complete definitions. A substituted group must fit with all
    /// its dependencies, while direct requests retain their own graphics.
    fn definitions(
        &self,
        id: &str,
        stem: &ImportStem,
        known: &mut HashSet<String>,
        plan: &mut FragmentPlan<'_>,
        shared: &mut Shared,
        images: bool,
        size: (f32, f32),
        room: usize,
        inlined: &mut usize,
    ) -> Option<String> {
        // A discarded substitution has its own bounded planning allowance.
        // Only the chosen stack (including a failed direct import) is charged.
        let start = *inlined;
        let prefix = stem.name(&self.prefix);
        let probe_limit = MAX_REFERENCES - plan.discarded;
        let mut stage = |grouped: bool, promoted: &mut bool, used: &mut usize| {
            let mut w = Writer {
                surface: None,
                doc: &self.doc,
                styles: &self.styles,
                shared,
                images,
                out: String::new(),
                left: room,
                written: HashSet::new(),
                wanted: vec![id.to_owned()],
                files: None,
                links: Vec::new(),
                image_count: 0,
                prefix: &prefix,
                alias: self.root.zip(self.generated_id.as_deref()).map(|(node, id)| (node, id, stem)),
                scale: 1.0,
                around: size,
                imported: Some(known),
                has_graphics: false,
                failed: false,
            };
            let mut visited = HashSet::new();
            // Only the initial request may name the alias. Dependencies
            // always resolve against real ids, including on the direct retry.
            let mut initial = self.root.filter(|_| self.generated_id.as_deref() == Some(id));
            while let Some(next) = w.wanted.pop() {
                if known.contains(&next) || w.written.contains(&next) {
                    continue;
                }
                let Some(node) = initial.take().or_else(|| self.fragment(&next)) else { continue };
                // A skipped element can be requested again but publishes no id.
                if !visited.insert(node) {
                    continue;
                }
                if *used >= MAX_REFERENCES {
                    // The preceding definitions are closed and paid for.
                    // Keep them on the direct walk, but never commit a
                    // speculative owner or a dangling chain of aliases.
                    if !*promoted && w.has_graphics {
                        break;
                    }
                    return None;
                }
                let target = if grouped { plan.owner(&self.prefix, node) } else { node };
                *promoted |= target != node;
                if *promoted && *used - start >= probe_limit {
                    return None;
                }
                *used += 1;
                let _ = w.write_str("<defs>");
                w.element(target, None, 1);
                w.close("defs");
                if w.failed || (target != node && !w.written.contains(&next)) {
                    return None;
                }
            }
            Some((w.out, w.written))
        };
        // Retry the entire stack at most once, without substitutions.
        // Never mix partial definitions or retry each nested group separately.
        let mut promoted = false;
        let mut used = start;
        let candidate = stage(probe_limit != 0, &mut promoted, &mut used);
        let (out, written) = if promoted && candidate.is_none() {
            let direct = stage(false, &mut false, inlined);
            plan.discarded += (used - start).min(probe_limit);
            direct?
        } else {
            plan.promoted |= promoted;
            *inlined = used;
            candidate?
        };
        known.extend(written);
        Some(out)
    }
}

/// The files that drawings of a page refer to.
#[derive(Default)]
struct Files {
    #[cfg(test)]
    reference_limit: Option<u64>,
    next_prefix: usize,
    /// URLs without fragment, by what is written in the document.
    links: HashMap<String, String>,
    /// By URL without fragment; `None` for those that are on their way or
    /// failed.
    known: HashMap<String, Option<Rc<File>>>,
    /// The `<svg>` elements that need them.
    users: HashMap<String, HashSet<NodeId>>,
}

impl Files {
    fn find(&self, link: &str) -> Option<&Rc<File>> {
        self.known.get(self.links.get(link)?)?.as_ref()
    }
}

enum Link {
    Image(Rc<File>),
    Use(Rc<File>, String),
}

impl Link {
    fn whole(&self) -> bool {
        matches!(self, Link::Use(_, value) if !value.contains('#'))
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
    left: usize,
    /// Ids that others may refer to: written, and asked for.
    written: HashSet<String>,
    wanted: Vec<String>,
    /// The files of the page, unless this writes one of them.
    files: Option<&'a Files>,
    /// Optional attributes in document order, after the drawing itself fits.
    links: Vec<(usize, Link)>,
    image_count: usize,
    /// In front of all ids.
    prefix: &'a str,
    alias: Option<(NodeId, &'a str, &'a ImportStem)>,
    /// How much larger the picture is than the `viewBox` says.
    scale: f32,
    /// The size that percentages refer to.
    around: (f32, f32),
    /// Earlier definitions in the same file can draw through a local use.
    imported: Option<&'a HashSet<String>>,
    has_graphics: bool,
    failed: bool,
}

/// What [`Writer::font`] writes.
const FONT_PROPERTIES: [&str; 6] = ["font", "font-family", "font-size", "font-weight", "font-style", "letter-spacing"];

// Charge every chunk, including escapes and closing tags, even when a
// later depth or size check discards the entire attempt.
impl Write for Writer<'_> {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        if self.failed {
            return Err(std::fmt::Error);
        }
        let Some(left) = self.left.checked_sub(text.len()) else {
            self.left = 0;
            self.failed = true;
            return Err(std::fmt::Error);
        };
        self.left = left;
        self.out.push_str(text);
        Ok(())
    }
}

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
        // A rejected path in an imported definition must not invalidate
        // the document. Use the same arc check as the final decoder.
        if !self.prefix.is_empty() && matches!(name, "d" | "xlink:d") && !lean_paint::has_small_arcs(value) {
            return;
        }
        self.refer(value);
        let _ = write!(self, " {name}=\"");
        if !self.prefix.is_empty() && value.contains("url(") {
            let mut value = value.to_owned();
            for open in ["url(#", "url('#", "url(\"#"] {
                value = value.replace(open, &format!("{open}{}", self.prefix));
            }
            let _ = escape(&value, self);
        } else {
            let _ = escape(value, self);
        }
        let _ = self.write_char('"');
    }

    /// Writes an element with everything inside. `size` is for the outermost
    /// one.
    fn element(&mut self, node: NodeId, size: Option<(f32, f32)>, depth: u32) {
        let doc = self.doc;
        if self.failed || depth > MAX_DEPTH {
            self.failed = true;
            return;
        }
        let Some(name) = doc.tag_name(node).filter(|n| is_name(n)) else { return };
        // Imported sheets already contributed to the source's computed
        // styles. Replaying them here would also style unrelated siblings.
        if name == "style" && !self.prefix.is_empty() {
            return;
        }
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
        // Containers and aliases alone provide no independent drawing.
        self.has_graphics |= shape && !matches!(name, "g" | "a" | "use");
        let name = if embedded.is_some() { "g" } else { name };
        let root = size.is_some();
        // What inline symbols inherit comes from their `<use>`.
        let above = doc.parent(node).filter(|_| !root).and_then(|p| self.styles.get(p)).map(|s| &**s);

        let _ = self.write_char('<');
        let _ = self.write_str(name);
        if let Some((w, h)) = size {
            let _ = write!(
                self,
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
        let alias = self.alias.filter(|&(n, _, _)| n == node);
        if let Some((_, id, stem)) = alias {
            self.written.insert(id.to_owned());
            self.attribute("id", &stem.name(id));
        }
        let external = self.files.filter(|_| matches!(name, "image" | "use"));
        let is_image = name == "image";
        let is_use = name == "use";
        for attr in doc.attrs(node) {
            if self.failed {
                return;
            }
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
                Namespace::None if name == "id" && alias.is_some() => continue,
                Namespace::None if name == "id" => {
                    self.written.insert(attr.value.to_owned());
                    self.attribute(name, &format!("{}{}", self.prefix, attr.value));
                }
                Namespace::None | Namespace::XLink => {
                    if name == "href" {
                        // Both spellings can become href in the output. SVG prefers
                        // the unqualified attribute even when empty or unresolved.
                        if attr.namespace == Namespace::XLink && doc.attr(node, attr.name).is_some() {
                            continue;
                        }
                        let value = attr.value.trim();
                        if let Some(file) = external.and_then(|f| f.find(value)) {
                            if is_image {
                                if !value.contains('#') && self.image_count < MAX_REFERENCES {
                                    self.image_count += 1;
                                    self.links.push((self.out.len(), Link::Image(file.clone())));
                                }
                            } else {
                                // Keep the short link, not a copy of a potentially long root id.
                                self.links.push((self.out.len(), Link::Use(file.clone(), value.to_owned())));
                            }
                            continue;
                        }
                        let embedded = value.get(..5).is_some_and(|v| v.eq_ignore_ascii_case("data:"));
                        if !(value.starts_with('#') || embedded && self.images) {
                            continue;
                        }
                        if let Some(id) = value.strip_prefix('#') {
                            self.has_graphics |= is_use && !self.alias.is_some_and(|(_, alias, _)| alias == id)
                                && self.imported.is_some_and(|ids| ids.contains(id));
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
        let _ = self.write_char('>');
        if let Some(image) = embedded {
            let _ = self.write_str(&image);
            self.close(name);
            return;
        }
        if name == "style" {
            let _ = escape(&doc.text_content(node), self);
        }
        let is_text = matches!(name, "text" | "tspan" | "textPath") || name == "a" && self.in_text(node);
        for child in doc.children(node) {
            if self.failed {
                return;
            }
            if doc.is_element(child) {
                self.element(child, None, depth + 1);
            } else if let Some(text) = doc.text(child).filter(|_| is_text) {
                let _ = escape(text, self);
            }
        }
        if !root {
            self.close(name);
        }
    }

    fn close(&mut self, name: &str) {
        let _ = write!(self, "</{name}>");
    }
}

/// One of [`PAINT_PROPERTIES`] as written, from the element or what it inherits
/// from.
pub(crate) fn paint_text(doc: &Document, styles: &StyleMap, node: NodeId, property: &str) -> Option<String> {
    paint_text_checked(doc, styles, node, property, &mut Work::Unlimited).flatten()
}

/// The outer option reports exhaustion, the inner one a missing declaration.
pub(crate) fn paint_text_checked(
    doc: &Document,
    styles: &StyleMap,
    node: NodeId,
    property: &str,
    work: &mut Work<'_>,
) -> Option<Option<String>> {
    let custom = PAINT_PROPERTIES.iter().find(|p| p.0 == property)?.1;
    let of = |n: NodeId| styles.get(n).and_then(|s| s.custom_property(custom));
    // These are not inherited.
    let most = if property.starts_with("stop-") { 1 } else { usize::MAX };
    for n in std::iter::once(node).chain(doc.ancestors(node)).take(most) {
        let style = styles.get(n).map(|s| &**s);
        if n != node && matches!(work, Work::Limited(_)) {
            work.charge(1 + doc.attrs(n).len())?;
        }
        let text = doc.attr_by_name(n, "style").unwrap_or("");
        // The shape itself was charged before placement. Ancestors are
        // consulted only as far as inheritance requires.
        if let Work::Limited(_) = work {
            if n != node {
                work.bytes(text.len())?;
                work.bytes(doc.attr_by_name(n, property).map_or(0, str::len))?;
            }
            if let Some(style) = style {
                work.property(style, custom)?;
                if let Some(parent) = doc.parent(n).and_then(|p| styles.get(p)) {
                    work.property(parent, custom)?;
                }
            }
        }
        let written = text.split(';').filter_map(|d| d.split_once(':')).rfind(|d| d.0.trim() == property);
        let sheet = of(n).filter(|v| doc.parent(n).and_then(of) != Some(*v));
        // Attributes of other elements mean something else.
        let attribute = || doc.attr_by_name(n, property).filter(|_| doc.namespace(n) == Some(Namespace::Svg));
        let value = written.map(|d| d.1).or(sheet).or_else(attribute);
        if let Some(v) = value.filter(|v| v.trim() != "inherit") {
            return Some(Some(substitute_checked(v, style, work)?.trim().to_owned()));
        }
    }
    Some(None)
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

fn local_references(w: &mut Writer<'_>, svg: NodeId) -> usize {
    let doc = w.doc;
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
            let _ = w.write_str("<defs>");
            w.element(target, None, 1);
            w.close("defs");
        }
        w.written.insert(id);
    }
    inlined
}

/// Render the mask on an opaque rectangle. The SVG renderer applies
/// maskUnits, maskContentUnits and luminance/alpha to that rectangle.
fn mask_text(
    doc: &Document,
    styles: &StyleMap,
    mask: NodeId,
    (width, height): (f32, f32),
    images: bool,
    shared: &mut Shared,
    budget: &mut usize,
) -> Option<String> {
    if *budget == 0 {
        return None;
    }
    let id = doc.atom_str(doc.id(mask)?);
    if id.is_empty() || id.len() > MAX_COLOR || !id.chars().all(|c| c.is_alphanumeric() || "-_.:".contains(c)) {
        return None;
    }
    let mut w = Writer {
        doc, styles, shared,
        surface: None,
        files: None,
        images,
        out: String::new(),
        left: *budget,
        written: HashSet::new(),
        wanted: Vec::new(),
        links: Vec::new(),
        image_count: 0,
        prefix: "",
        alias: None,
        scale: 1.0,
        around: (width, height),
        imported: None,
        has_graphics: false,
        failed: false,
    };
    let _ = write!(w, r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="{width}" height="{height}"><defs>"#);
    w.element(mask, None, 1);
    w.close("defs");
    local_references(&mut w, mask);
    let _ = write!(w, r#"<rect width="{width}" height="{height}" fill="white" mask="url(#{id})"/></svg>"#);
    *budget = w.left;
    (!w.failed).then_some(w.out)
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
        left: MAX_TEXT,
        written: HashSet::new(),
        wanted: Vec::new(),
        files: Some(files),
        links: Vec::new(),
        image_count: 0,
        prefix: "",
        alias: None,
        scale: view_scale(doc, svg, size),
        around: view_box(doc, svg).unwrap_or(size),
        imported: None,
        has_graphics: false,
        failed: false,
    };
    w.element(svg, Some(size), 0);
    let inlined = local_references(&mut w, svg);
    let Writer { mut out, links, failed, .. } = w;
    if failed || out.len() + END.len() > MAX_TEXT {
        return None;
    }
    if links.is_empty() {
        out.push_str(END);
        return Some((out, size));
    }
    let fits = |text: &str| {
        let work = lean_paint::svg_reference_work(text);
        #[cfg(test)]
        let work = work.filter(|&cost| files.reference_limit.is_none_or(|limit| cost <= limit));
        work.is_some()
    };
    Some((embed_checked(&mut out, &links, shared, images, size, inlined, fits), size))
}

const END: &str = "</svg>";

#[cfg(test)]
fn embed(
    out: &mut String,
    links: &[(usize, Link)],
    shared: &mut Shared,
    images: bool,
    size: (f32, f32),
    inlined: usize,
) -> String {
    // The unit fixture is a sequence of tags without an enclosing SVG document.
    embed_checked(out, links, shared, images, size, inlined, |text| {
        lean_paint::svg_reference_work(&format!("<svg>{text}")).is_some()
    })
}

/// Keep the request stack independent of discovery order. Only containment
/// lets one import publish another id. A use pointing at that id still needs
/// its own slot and must wait for its own turn.
#[derive(Default)]
struct FragmentPlan<'a> {
    promoted: bool,
    discarded: usize,
    owners: HashMap<&'a str, HashMap<NodeId, NodeId>>,
}

impl<'a> FragmentPlan<'a> {
    fn visit(&mut self, file: &'a File, root: NodeId, left: &mut usize) {
        let doc = &file.doc;
        let owners = self.owners.entry(&file.prefix).or_default();
        if *left == 0 || owners.contains_key(&root) {
            return;
        }
        let mut stack = vec![(root, root)];
        while let Some((node, owner)) = stack.pop() {
            if *left == 0 {
                break;
            }
            if let Some(previous) = owners.get_mut(&node) {
                // A subtree seen independently can later acquire a containing
                // group. Only DOM edges join groups, so href cycles stop here.
                if node != owner {
                    *previous = owner;
                }
                continue;
            }
            owners.insert(node, owner);
            // Account for scanning attribute slots as well as the href text.
            *left = left.saturating_sub(std::mem::size_of::<NodeId>() + doc.attrs(node).len());
            if *left == 0 {
                continue;
            }
            let href = doc.attr(node, a::HREF).or_else(|| doc.attr_ns(node, Namespace::XLink, a::HREF));
            *left = left.saturating_sub(href.map_or(0, str::len));
            if *left == 0 {
                continue;
            }
            if let Some(target) = href.and_then(|s| s.trim().strip_prefix('#')).and_then(|id| file.fragment(id)) {
                stack.push((target, target));
            }
            let start = stack.len();
            for child in doc.children(node) {
                if *left == 0 {
                    break;
                }
                *left -= 1;
                if doc.is_element(child) {
                    stack.push((child, owner));
                }
            }
            stack[start..].reverse();
        }
    }

    fn owner(&mut self, prefix: &str, mut node: NodeId) -> NodeId {
        let Some(owners) = self.owners.get_mut(prefix) else { return node };
        // Shorten chains of nested groups discovered from the inside out.
        while let Some(&parent) = owners.get(&node) {
            if parent == node {
                break;
            }
            let outer = owners.get(&parent).copied().unwrap_or(parent);
            owners.insert(node, outer);
            node = outer;
        }
        node
    }

    fn order(&mut self, links: &'a [(usize, Link)]) -> Vec<usize> {
        let mut left = MAX_TEXT;
        let mut requests = Vec::new();
        for (i, (_, link)) in links.iter().enumerate().rev() {
            let Link::Use(file, value) = link else { continue };
            if link.whole() {
                continue;
            }
            if let Some(root) = file.target(value).and_then(|id| file.fragment(id)) {
                self.visit(file, root, &mut left);
            }
            requests.push(i);
        }
        requests
    }
}

/// Reserve a namespace for the entire drawing, including unresolved hrefs,
/// paint URLs and definitions added by local_references. The host XML is
/// already bounded by MAX_TEXT. Keep all generated names the same length
/// so a collision cannot displace a later import at the byte limit.
#[derive(Clone, Default)]
struct ImportStem(Option<String>);

impl ImportStem {
    fn for_host(host: &str) -> Self {
        if !host.contains("leanium") {
            return Self::default();
        }
        // Each candidate occupies seven non-overlapping ASCII bytes.
        // One more candidate than can occur is enough, even in a dense host.
        let mut used = vec![false; host.len() / 7 + 1];
        for part in host.split('l').skip(1) {
            if let Some(slot) = part.get(..6).and_then(|s| s.parse::<usize>().ok())
                .and_then(|n| used.get_mut(n))
            {
                *slot = true;
            }
        }
        let free = used.iter().take_while(|&&taken| taken).count();
        Self(Some(format!("l{free:06}")))
    }

    // Only the emitted name changes. Planning and lookup keep source ids.
    fn name<'a>(&self, name: &'a str) -> std::borrow::Cow<'a, str> {
        match &self.0 {
            Some(stem) => name.replacen("leanium", stem, 1).into(),
            None => name.into(),
        }
    }
}

// A complete candidate, including the cost of unsuccessful direct requests.
// Until a candidate is selected, neither offsets nor budgets escape it.
struct Imports<'a> {
    stem: ImportStem,
    room: usize,
    used: usize,
    defs: String,
    attrs: String,
    ranges: Vec<std::ops::Range<usize>>,
    written: HashMap<&'a str, HashSet<String>>,
    rejected: HashSet<(&'a str, &'a str)>,
}

impl<'a> Imports<'a> {
    fn request(
        &mut self, i: usize, file: &'a File, value: &'a str, plan: &mut FragmentPlan<'_>,
        shared: &mut Shared, images: bool, size: (f32, f32),
    ) {
        let start = self.attrs.len();
        let Some(id) = file.target(value) else { return };
        if self.rejected.contains(&(file.prefix.as_str(), id)) {
            return;
        }
        let mut href = String::from(" href=\"#");
        if file.generated_id.as_deref() == Some(id) {
            href.push_str(&self.stem.name(id));
        } else {
            href.push_str(&self.stem.name(&file.prefix));
            let _ = escape(id, &mut href);
        }
        href.push('"');
        if href.len() > self.room {
            self.rejected.insert((file.prefix.as_str(), id));
            return;
        }
        let known = self.written.entry(&file.prefix).or_default();
        if !known.contains(id) {
            if self.used >= MAX_REFERENCES {
                return;
            }
            let Some(defs) = file.definitions(
                id, &self.stem, known, plan, shared, images, size, self.room - href.len(), &mut self.used,
            ) else {
                self.rejected.insert((file.prefix.as_str(), id));
                return;
            };
            self.room -= defs.len();
            self.defs.push_str(&defs);
        }
        self.room -= href.len();
        self.attrs.push_str(&href);
        self.ranges[i] = start..self.attrs.len();
    }
}

fn embed_checked(
    out: &mut String,
    links: &[(usize, Link)],
    shared: &mut Shared,
    images: bool,
    size: (f32, f32),
    inlined: usize,
    fits: impl Fn(&str) -> bool,
) -> String {
    // Reserve all siblings first. Append definitions only once they fit with
    // their href. Offsets into the original markup stay valid throughout.
    const HREF: &str = " href=\"data:image/svg+xml;base64,";
    let mut plan = FragmentPlan::default();
    let fragments = plan.order(links);
    let stem = ImportStem::for_host(out);
    let mut stage = |plan: &mut FragmentPlan<'_>| {
        let mut imports = Imports {
            stem: stem.clone(),
            room: MAX_TEXT - out.len() - END.len(),
            used: inlined,
            defs: String::new(),
            attrs: String::new(),
            ranges: vec![0..0; links.len()],
            written: HashMap::new(),
            rejected: HashSet::new(),
        };
        for &i in &fragments {
            if let Link::Use(file, value) = &links[i].1 {
                imports.request(i, file, value, plan, shared, images, size);
            }
        }
        imports
    };
    let mut imports = stage(&mut plan);
    // A direct import can keep its own graphics when the reference budget
    // runs out. Even a full set of outer hrefs can therefore hide a missing
    // dependency. Compare the ids actually emitted by the two bounded walks
    // per source file, without traversing the dependency graph again.
    if plan.promoted {
        let direct = stage(&mut FragmentPlan::default());
        let loses = |a: &Imports<'_>, b: &Imports<'_>| {
            fragments.iter().any(|&i| a.ranges[i].is_empty() && !b.ranges[i].is_empty())
                || b.written.iter().any(|(prefix, ids)| {
                    !ids.is_empty() && a.written.get(prefix).is_none_or(|known| !ids.is_subset(known))
                })
        };
        // At equal coverage, avoid paying for an unused containing group.
        if loses(&imports, &direct) || (direct.used < imports.used && !loses(&direct, &imports)) {
            imports = direct;
            plan = FragmentPlan::default();
        }
    }
    out.push_str(&imports.defs);
    imports.defs.clear();
    let fragment_end = out.len();
    let fragment_attrs = imports.attrs.len();
    let mut image_attrs = 0;
    let mut rejected_images = HashSet::new();
    for (i, (_, link)) in links.iter().enumerate() {
        let Link::Image(file) = link else { continue };
        let start = imports.attrs.len();
        let Some(root) = file.root else { continue };
        // One prefix per file. Its image is fixed and room can only shrink.
        // A use of the same file may still fit, as may a later drawing.
        if rejected_images.contains(file.prefix.as_str()) {
            continue;
        }
        #[cfg(test)]
        file.image_attempts.set(file.image_attempts.get() + 1);
        // Its own viewport, without files or a foreign surface: no further links.
        let Some((text, _)) = serialize(
            &file.doc, &file.styles, root, images, &Files::default(), &mut Shared::default(), None,
        ) else {
            rejected_images.insert(file.prefix.as_str());
            continue;
        };
        let cost = HREF.len() + text.len().div_ceil(3) * 4 + 1;
        if cost > imports.room {
            rejected_images.insert(file.prefix.as_str());
            continue;
        }
        imports.room -= cost;
        imports.attrs.push_str(HREF);
        STANDARD.encode_string(text, &mut imports.attrs);
        imports.attrs.push('"');
        imports.ranges[i] = start..imports.attrs.len();
        image_attrs = imports.attrs.len();
    }
    for (i, (_, link)) in links.iter().enumerate() {
        if let Link::Use(file, value) = link {
            if link.whole() {
                imports.request(i, file, value, &mut plan, shared, images, size);
            }
        }
    }
    let Imports { defs, attrs, ranges, .. } = imports;
    out.push_str(&defs);
    // Attributes are staged in priority order, but spliced at their original
    // offsets. Roll back a whole class without repeating any import work.
    let assemble = |end: usize, limit: usize| {
        let mut result = String::with_capacity(end + limit + END.len());
        let mut start = 0;
        for ((at, _), range) in links.iter().zip(&ranges) {
            if range.end <= limit {
                result.push_str(&out[start..*at]);
                result.push_str(&attrs[range.clone()]);
                start = *at;
            }
        }
        result.push_str(&out[start..end]);
        result.push_str(END);
        result
    };
    // A local use can multiply even an image's data URL. Check at most
    // once per optional class, never once per link.
    let mut result = assemble(out.len(), attrs.len());
    let without_roots = fragment_attrs.max(image_attrs);
    if attrs.len() > without_roots {
        if fits(&result) {
            return result;
        }
        drop(result);
        result = assemble(fragment_end, without_roots);
    }
    if image_attrs != 0 && !fits(&result) {
        drop(result);
        return assemble(fragment_end, fragment_attrs);
    }
    result
}

type MaskImages = HashMap<Arc<[u8]>, lean_paint::ImageId>;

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
    // Only the last layout's HTML masks. The key shares its bytes with the store.
    mask_images: MaskImages,
    shared: Shared,
    bytes: usize,
    pass: u64,
}

impl Drawings {
    pub fn new(page: &PageSecurity) -> Drawings {
        Drawings {
            images: page.allows_embedded_images(),
            files: Files::default(),
            known: HashMap::new(),
            mask_images: MaskImages::new(),
            shared: Shared::default(),
            bytes: 0,
            pass: 0,
        }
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
        let file = File::new(body, self.files.next_prefix);
        self.files.next_prefix += 1;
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
        self.cached(store, fonts, text, (width, height))
    }

    /// Bind fragment effects to sized HTML boxes in this layout pass.
    pub fn html_effects(
        &mut self,
        doc: &Document,
        styles: &StyleMap,
        store: &ImageStore,
        fonts: &FontContext,
        layout: &mut lean_layout::LayoutResult,
    ) {
        let mut clips = HashMap::new();
        let mut masks = HashMap::new();
        let mut previous = std::mem::take(&mut self.mask_images);
        // Geometry is shared here, but copied into each display list.
        let mut clip_budget = 100_000usize;
        let mut placement_budget = 1_000_000usize;
        let mut mask_budget = MAX_TEXT;
        layout.resolve_svg_effects(|node, style, size| {
            let mut effects = lean_layout::SvgEffects::default();
            if !doc.is_html_element(node) {
                return effects;
            }
            let tree = doc.containing_shadow_root(node);
            let key = |target| (target, size.width.to_bits(), size.height.to_bits());
            let size = (size.width, size.height);
            let target = |shared: &mut Shared, url: &str, tag: &str| {
                let atom = doc.atom(url.strip_prefix('#')?)?;
                let ids = shared.ids.get_or_insert_with(|| ids_of(doc));
                let n = *ids.get(&(tree, atom))?;
                (doc.namespace(n) == Some(Namespace::Svg) && doc.tag_name(n) == Some(tag)).then_some(n)
            };
            if let Some(lean_style::ClipPath::Fragment(url)) = style.rare.clip_path.as_deref() {
                if let Some(n) = target(&mut self.shared, url, "clipPath") {
                    let k = key(n);
                    if clips.len() < MAX_REFERENCES || clips.contains_key(&k) {
                        let (path, cost) = clips.entry(k).or_insert_with(|| {
                            let before = clip_budget;
                            let ids = self.shared.ids.as_ref();
                            let path = svg_parts::html_clip(doc, styles, n, size, &mut clip_budget, |id| {
                                ids?.get(&(tree, doc.atom(id)?)).copied()
                            });
                            (path.map(Rc::new), before - clip_budget)
                        });
                        if *cost <= placement_budget {
                            placement_budget -= *cost;
                            effects.clip = path.clone();
                        }
                    }
                }
            }
            if let [lean_style::BackgroundImage::Url(url, _)] = &style.rare.mask_image[..] {
                if let Some(n) = target(&mut self.shared, url, "mask") {
                    let k = key(n);
                    if masks.len() < MAX_REFERENCES || masks.contains_key(&k) {
                        effects.mask = *masks.entry(k).or_insert_with(|| {
                            let text = mask_text(doc, styles, n, size, self.images, &mut self.shared, &mut mask_budget)?;
                            self.mask_image(&mut previous, store, fonts, text)
                        });
                    }
                }
            }
            effects
        });
        // Even incremental layout visits every live box here. Ordinary SVG
        // pictures may not have been revisited, so leave their cache alone.
        for id in previous.into_values() {
            store.remove(id);
        }
    }

    fn mask_image(
        &mut self,
        previous: &mut MaskImages,
        store: &ImageStore,
        fonts: &FontContext,
        text: String,
    ) -> Option<lean_paint::ImageId> {
        if let Some(&id) = self.mask_images.get(text.as_bytes()) {
            return Some(id);
        }
        let (key, id) = match previous.remove_entry(text.as_bytes()) {
            Some(pair) => pair,
            None => {
                let has_text = text.contains("<text");
                let key = Arc::<[u8]>::from(text.into_bytes());
                let id = store.add(key.clone()).ok()?;
                if has_text {
                    store.load_svg_fonts(id, fonts);
                }
                (key, id)
            }
        };
        self.mask_images.insert(key, id);
        Some(id)
    }

    fn cached(
        &mut self,
        store: &ImageStore,
        fonts: &FontContext,
        text: String,
        (width, height): (f32, f32),
    ) -> Option<ResolvedImage> {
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
        for &id in self.mask_images.values() {
            store.load_svg_fonts(id, fonts);
        }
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

    fn check_local_image_budget(fragment: bool, whole: bool) {
        let mut files = Files::default();
        for url in ["a.svg", "a.svg#p"] {
            files.links.insert(url.into(), "a.svg".into());
        }
        let icon = b"<svg><rect id='p' width='1' height='1'/></svg>";
        files.known.insert("a.svg".into(), Some(Rc::new(File::new(icon, 0))));
        let write = |files: &Files, root: bool, copies: usize| {
            let html = format!(
                "<svg><rect fill='red' width='2' height='2'/>{}<image id='i' href='a.svg'/>{}{}</svg>",
                if root { "<use href='a.svg'/>" } else { "" },
                "<use href='#i'/>".repeat(copies),
                if fragment { "<use href='a.svg#p'/>" } else { "" },
            );
            let doc = lean_dom::parse_html(html.as_bytes(), None);
            let styles = lean_style::compute_styles(&doc, &StyleContext::new(400.0, 300.0));
            let svg = doc.descendants(doc.root()).find(|&n| doc.tag(n) == Some(a::SVG)).unwrap();
            serialize(&doc, &styles, svg, true, files, &mut Shared::default(), None).unwrap().0
        };
        let work = |text: &str| lean_paint::svg_reference_work(text).unwrap();
        let limit = work(&write(&files, false, 3));
        assert!(work(&write(&files, false, 1)) < limit);
        files.reference_limit = Some(limit);
        assert!(write(&files, whole, 3).contains("data:image/"));
        files.reference_limit = Some(limit - 1);
        let text = write(&files, whole, 3);
        assert!(work(&text) < limit, "over budget: {text}");
        assert!(!text.contains("data:image/"));
        assert!(text.contains(r#"fill="red""#));
        assert_eq!(text.matches(r##"href="#i""##).count(), 3);
        assert_eq!(text.contains("#leanium0-p"), fragment);
        assert!(add(&ImageStore::new(1 << 20), text).is_some());
    }

    #[test]
    fn svg_local_image_budget_alone() {
        check_local_image_budget(false, false);
    }

    #[test]
    fn svg_local_image_budget_with_whole_file() {
        check_local_image_budget(false, true);
    }

    #[test]
    fn svg_local_image_budget_with_fragment() {
        check_local_image_budget(true, false);
        check_local_image_budget(true, true);
    }

    #[test]
    fn svg_fragment_survives_repeated_image_work() {
        let mut files = Files::default();
        files.links.insert("a.svg".into(), "a.svg".into());
        files.links.insert("a.svg#p".into(), "a.svg".into());
        let icon = b"<svg><rect id='p' width='1' height='1'/></svg>";
        files.known.insert("a.svg".into(), Some(Rc::new(File::new(icon, 0))));
        // The local use also copies the cost of the image's data URL.
        let write = |root: &str, files: &Files| {
            let html = format!("<svg>{root}<image id='i' href='a.svg'/><use href='#i'/><use href='a.svg#p'/></svg>");
            let doc = lean_dom::parse_html(html.as_bytes(), None);
            let styles = lean_style::compute_styles(&doc, &StyleContext::new(400.0, 300.0));
            let svg = doc.descendants(doc.root()).find(|&n| doc.tag(n) == Some(a::SVG)).unwrap();
            serialize(&doc, &styles, svg, true, files, &mut Shared::default(), None).unwrap().0
        };
        let full = write("", &files);
        assert!(full.contains("data:image/"));
        let work = lean_paint::svg_reference_work(&full).unwrap();
        files.reference_limit = Some(work);
        assert_eq!(write("<use href='a.svg'/>", &files).matches("data:image/").count(), 1);
        files.reference_limit = Some(work - 1);
        for root in ["", "<use href='a.svg'/>"] {
            let text = write(root, &files);
            assert!(text.contains("#leanium0-p") && text.contains("#i"));
            assert!(!text.contains("data:image/"));
            assert!(lean_paint::svg_reference_work(&text).unwrap() < work);
        }
    }

    #[test]
    fn svg_budget_counts_expanded_whole_files() {
        let mut files = Files::default();
        files.links.insert("a.svg".into(), "a.svg".into());
        let file = format!("<svg>{}</svg>", "<rect width='1' height='1'/>".repeat(8));
        files.known.insert("a.svg".into(), Some(Rc::new(File::new(file.as_bytes(), 0))));
        files.reference_limit = Some(32);
        let write = |count: usize| {
            let html = format!("<svg>{}<rect fill='red' width='2' height='2'/></svg>", "<use href='a.svg'/>".repeat(count));
            let doc = lean_dom::parse_html(html.as_bytes(), None);
            let styles = lean_style::compute_styles(&doc, &StyleContext::new(400.0, 300.0));
            let svg = doc.descendants(doc.root()).find(|&n| doc.tag(n) == Some(a::SVG)).unwrap();
            serialize(&doc, &styles, svg, true, &files, &mut Shared::default(), None).unwrap().0
        };
        assert_eq!(write(2).matches("href=").count(), 2);
        let over = write(5);
        assert!(over.contains("fill=\"red\"") && over.ends_with("</svg>"), "{over}");
        assert_eq!(over.matches("href=").count(), 0);
        assert!(!over.contains("<defs>"));
        assert!(add(&ImageStore::new(1 << 20), over).is_some());
    }

    #[test]
    fn svg_budget_mask_escapes_and_exact_fit() {
        let html = format!("<svg><mask id='m' data-x='{}'><rect/></mask></svg>", "\"".repeat(80));
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let styles = lean_style::compute_styles(&doc, &StyleContext::new(400.0, 300.0));
        let mask = doc.descendants(doc.root()).find(|&n| doc.tag_name(n) == Some("mask")).unwrap();
        let write = |budget: &mut usize| {
            mask_text(&doc, &styles, mask, (10.0, 10.0), true, &mut Shared::default(), budget)
        };
        let mut budget = 1024;
        let xml = write(&mut budget).unwrap();
        assert_eq!(xml.matches("&quot;").count(), 80);
        assert_eq!(budget, 1024 - xml.len());
        // The second attempt runs out inside the escaped attribute.
        assert!(write(&mut budget).is_none());
        assert_eq!(budget, 0);
        let mut exact = xml.len();
        assert_eq!(write(&mut exact), Some(xml));
        assert_eq!(exact, 0);
    }

    #[test]
    fn svg_budget_charges_failed_masks_across_sizes() {
        let html = format!("<svg><mask id='m' data-x='{}'>{}{}</mask></svg>",
            "\"".repeat(80), "<g>".repeat(122), "</g>".repeat(122));
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let styles = lean_style::compute_styles(&doc, &StyleContext::new(400.0, 300.0));
        let mask = doc.descendants(doc.root()).find(|&n| doc.tag_name(n) == Some("mask")).unwrap();
        let mut budget = 4096;
        let mut attempts = 0;
        for width in 1..=12 {
            if budget > 0 {
                attempts += 1;
            }
            assert!(mask_text(&doc, &styles, mask, (width as f32, 10.0), true,
                &mut Shared::default(), &mut budget).is_none());
        }
        assert_eq!(budget, 0);
        assert!((1..=8).contains(&attempts));
    }

    #[test]
    fn svg_group_cost_preserves_reverse_direct_priority() {
        // Compare every permutation against the ungrouped stack. A group
        // taken directly costs one slot plus its external dependencies.
        for extra in 0..=3 {
            let mut xml = String::from("<svg><rect id='b'/><rect id='c'/><g id='g'><rect id='p'/>");
            for i in 0..extra {
                xml.push_str(&format!("<use href='#q{i}'/>"));
            }
            xml.push_str("</g>");
            for i in 0..extra {
                xml.push_str(&format!("<rect id='q{i}'/>"));
            }
            xml.push_str("</svg>");
            let file = Rc::new(File::new(xml.as_bytes(), 0));
            for rank in 0..24 {
                let mut pool = vec!["p", "g", "b", "c"];
                let mut n = rank;
                let ids = [4, 3, 2, 1].map(|len| {
                    let id = pool.remove(n % len);
                    n /= len;
                    id
                });
                let links: Vec<_> = ids.iter().enumerate().map(|(i, id)| {
                    (6 * i + 4, Link::Use(file.clone(), format!("a.svg#{id}")))
                }).collect();
                for slots in 1..=4 + extra {
                    let mut left = slots;
                    let mut expected = HashSet::new();
                    for id in ids.into_iter().rev() {
                        if expected.contains(id) {
                            continue;
                        }
                        let cost = if id == "g" { 1 + extra } else { 1 };
                        if cost > left {
                            break;
                        }
                        left -= cost;
                        expected.insert(id);
                        if id == "g" {
                            expected.insert("p");
                        }
                    }
                    let mut out = "<use/>".repeat(4);
                    let text = embed(&mut out, &links, &mut Shared::default(), true,
                        (10.0, 10.0), MAX_REFERENCES - slots);
                    let requests = text.split("<defs>").next().unwrap();
                    for id in expected {
                        assert!(requests.contains(&format!(r##"href="#leanium0-{id}""##)),
                            "{ids:?} extra={extra} slots={slots}: {text}");
                    }
                    assert!(text.matches("<defs>").count() <= slots);
                    if slots >= 3 + extra {
                        assert_eq!(requests.matches("href=").count(), 4);
                        assert_eq!(text.matches("<defs>").count(), 3 + extra);
                    }
                }
            }
        }
    }

    #[test]
    fn svg_group_preserves_partial_dependencies() {
        let file = Rc::new(File::new(b"<svg><g id='g'><rect id='p'/><use href='#q'/></g>
            <g id='b'><rect/><use href='#s'/></g><rect id='q'/><rect id='s'/></svg>", 0));
        let links = [
            (4, Link::Use(file.clone(), "a.svg#g".into())),
            (10, Link::Use(file.clone(), "a.svg#b".into())),
            (16, Link::Use(file, "a.svg#p".into())),
        ];
        let mut out = "<use/>".repeat(3);
        let text = embed(&mut out, &links, &mut Shared::default(), true, (10.0, 10.0), MAX_REFERENCES - 3);
        assert!(text.contains(r#"id="leanium0-s""#), "{text}");
        assert!(text.contains(r##"href="#leanium0-s""##));
        assert_eq!(text.matches("<defs>").count(), 3);
    }

    #[test]
    fn svg_direct_child_and_sibling_share_one_slot_when_group_succeeds() {
        let file = Rc::new(File::new(b"<svg><g id='g'><use id='p' href='#q'/><rect id='q'/></g>
            <rect id='b'/></svg>", 0));
        let links = [
            (4, Link::Use(file.clone(), "a.svg#g".into())),
            (10, Link::Use(file.clone(), "a.svg#b".into())),
            (16, Link::Use(file, "a.svg#p".into())),
        ];
        let mut out = "<use/>".repeat(3);
        let text = embed(&mut out, &links, &mut Shared::default(), true, (10.0, 10.0), MAX_REFERENCES - 2);
        assert!(text.starts_with(r##"<use href="#leanium0-g"/><use href="#leanium0-b"/><use href="#leanium0-p"/>"##));
        assert_eq!(text.matches("<defs>").count(), 2);
    }

    #[test]
    fn svg_missing_local_root_does_not_import_unrelated_depth() {
        let source = format!("<svg><g id='p'><rect width='2' height='2'/><use href='#root'/></g>{}{}</svg>",
            "<g>".repeat(121), "</g>".repeat(121));
        let file = Rc::new(File::new(source.as_bytes(), 0));
        let links = [(4, Link::Use(file, "a.svg#p".into()))];
        let text = embed(&mut "<use/>".to_owned(), &links, &mut Shared::default(), true, (10.0, 10.0), 0);
        assert!(text.contains(r##"href="#leanium0-p""##) && text.contains("<rect"), "{text}");
    }

    #[test]
    fn svg_only_real_local_ids_can_target_a_root() {
        for (attr, expected) in [("", 1), ("id='root'", 2)] {
            let source = format!("<svg {attr}><rect/><use href='#root'/></svg>");
            let file = Rc::new(File::new(source.as_bytes(), 0));
            let links = [(4, Link::Use(file, "a.svg".into()))];
            let text = embed(&mut "<use/>".to_owned(), &links, &mut Shared::default(), true, (10.0, 10.0), 0);
            let id = text.split_once("id=\"").unwrap().1.split('"').next().unwrap();
            assert_eq!(text.matches(&format!("href=\"#{id}\"")).count(), expected, "{text}");
        }
    }

    #[test]
    fn svg_import_names_cover_paint_and_nested_references_per_drawing() {
        let file = Rc::new(File::new(b"<svg><g id='p'><use href='#q'/></g>
            <rect id='q' fill='url(#paint)'/><linearGradient id='paint'/></svg>", 0));
        let links = [(4, Link::Use(file.clone(), "a.svg#p".into())), (10, Link::Use(file, "a.svg".into()))];
        let draw = |tail: &str| {
            let mut out = format!("<use/><use/>{tail}");
            embed(&mut out, &links, &mut Shared::default(), true, (10.0, 10.0), 0)
        };
        let plain = draw("");
        let tail = r##"<rect fill="url(#leanium0-paint)"/><g id="l0000000-q"/><use href="#l0000010"/>"##;
        let text = draw(tail);
        assert!(text.contains(tail), "{text}");
        for name in ["leanium0-paint", "l0000000-q", "l0000010"] {
            let id = format!(r#"id="{name}""#);
            assert_eq!(text.matches(&id).count(), tail.matches(&id).count(), "{text}");
        }
        let stem = text.split_once("href=\"#").unwrap().1.split_once("0-p\"").unwrap().0;
        assert_eq!(stem.len(), "leanium".len());
        assert_eq!(text, plain.replace("leanium", stem).replacen("<defs>", &format!("{tail}<defs>"), 1));
        assert_eq!(draw(tail), text);
        assert_eq!(draw(""), plain);
    }

    #[test]
    fn svg_whole_file_alias_is_never_a_fragment() {
        let alias = File::new(b"<svg/>", 0).target("a.svg").unwrap().to_owned();
        let source = format!("<svg id=''><rect/><use href='#{alias}'/></svg>");
        let file = Rc::new(File::new(source.as_bytes(), 0));
        assert_eq!(file.target("a.svg"), Some(alias.as_str()));
        assert!(file.fragment(&alias).is_none());
        assert!(file.target(&format!("a.svg#{alias}")).is_none());
        let links = [(4, Link::Use(file, "a.svg".into()))];
        let text = embed(&mut "<use/>".to_owned(), &links, &mut Shared::default(), true, (10.0, 10.0), 0);
        assert_eq!(text.matches(" id=").count(), 1, "{text}");
        assert_eq!(text.matches(&format!("href=\"#{alias}\"")).count(), 1, "{text}");
    }

    #[test]
    fn svg_direct_child_keeps_its_dependencies_when_the_group_fails() {
        let file = Rc::new(File::new(b"<svg><g id='g'><use id='p' href='#q'/><use href='#other'/></g>
            <rect id='q'/><rect id='other'/><use id='alias' href='#p'/></svg>", 0));
        let links = [
            (4, Link::Use(file.clone(), "a.svg#g".into())),
            (10, Link::Use(file, "a.svg#alias".into())),
        ];
        for slots in 2..=4 {
            let mut out = "<use/>".repeat(2);
            let text = embed(&mut out, &links, &mut Shared::default(), true, (10.0, 10.0),
                MAX_REFERENCES - slots);
            for (id, needed) in [("alias", 3), ("p", 3), ("q", 3), ("g", 4), ("other", 4)] {
                let attr = format!(r#"id="leanium0-{id}""#);
                assert_eq!(text.matches(&attr).count(), usize::from(slots >= needed), "{text}");
            }
        }
    }

    #[test]
    fn svg_direct_child_survives_group_byte_limit_without_publishing_skipped_ids() {
        let file = File::new(b"<svg><g id='g'><rect id='p'/><rect id='extra'/></g>
            <g id='hidden' style='display:none'><rect id='absent'/></g></svg>", 0);
        let mut plan = FragmentPlan::default();
        plan.visit(&file, file.fragment("g").unwrap(), &mut { MAX_TEXT });
        let mut known = HashSet::new();
        let mut count = MAX_REFERENCES - 2;
        for id in ["hidden", "p"] {
            file.definitions(id, &ImportStem::default(), &mut known, &mut plan, &mut Shared::default(), true,
                (10.0, 10.0), 64, &mut count).unwrap();
        }
        assert_eq!(known, HashSet::from(["p".to_owned()]));
        assert_eq!(count, MAX_REFERENCES);
    }

    #[test]
    fn svg_fragment_cycle_shares_the_group_with_its_children() {
        let file = Rc::new(File::new(b"<svg><g id='all'><rect id='p'/></g>
            <g id='alias'><use href='#middle'/></g>
            <g id='middle'><use href='#alias'/><use href='#all'/></g></svg>", 0));
        let links = [
            (4, Link::Use(file.clone(), "a.svg#p".into())),
            (10, Link::Use(file, "a.svg#alias".into())),
        ];
        let mut out = String::from("<use/><use/>");
        // Test the import plan independently of the rasterizer's cycle check.
        let text = embed_checked(&mut out, &links, &mut Shared::default(), true, (10.0, 10.0),
            MAX_REFERENCES - 3, |_| true);
        assert!(text.starts_with(r##"<use href="#leanium0-p"/><use href="#leanium0-alias"/>"##));
        assert_eq!(text.matches("<defs>").count(), 3);
    }

    #[test]
    fn svg_unrelated_fragments_keep_last_requested_priority() {
        let file = Rc::new(File::new(b"<svg><rect id='a'/><rect id='b'/></svg>", 0));
        let links = [
            (4, Link::Use(file.clone(), "a.svg#a".into())),
            (10, Link::Use(file, "a.svg#b".into())),
        ];
        let mut out = String::from("<use/><use/>");
        let text = embed(&mut out, &links, &mut Shared::default(), true, (10.0, 10.0), MAX_REFERENCES - 1);
        assert!(text.starts_with(r##"<use/><use href="#leanium0-b"/>"##));
        assert_eq!(text.matches("<defs>").count(), 1);
    }

    #[test]
    fn svg_alias_priority_matches_stack_for_small_budgets() {
        let file = Rc::new(File::new(b"<svg><rect id='a'/><rect id='b'/>
            <g id='alias'><use href='#a'/></g>
            <g id='nested'><use href='#alias'/></g></svg>", 0));
        // All four-letter words include permutations and repeated requests.
        // Each list is the stack walk of one target, including itself.
        let paths: [&[&str]; 4] = [&["a"], &["b"], &["alias", "a"], &["nested", "alias", "a"]];
        for word in 0usize..256 {
            let requests = [0usize, 2, 4, 6].map(|shift| paths[(word >> shift) & 3]);
            let links: Vec<_> = requests.iter().enumerate().map(|(i, path)| {
                (6 * i + 4, Link::Use(file.clone(), format!("a.svg#{}", path[0])))
            }).collect();
            for slots in 1..=4 {
                let mut known: HashSet<&str> = HashSet::new();
                for path in requests.iter().rev() {
                    let missing = path.iter().filter(|&&id| !known.contains(id)).count();
                    if known.len() + missing > slots {
                        break; // An incomplete chain consumes the remaining slots.
                    }
                    known.extend(path.iter().copied());
                }
                let mut out = "<use/>".repeat(4);
                let text = embed(&mut out, &links, &mut Shared::default(), true, (10.0, 10.0),
                    MAX_REFERENCES - slots);
                let mut expected = String::new();
                for path in requests {
                    if known.contains(path[0]) {
                        expected.push_str(&format!(r##"<use href="#leanium0-{}"/>"##, path[0]));
                    } else {
                        expected.push_str("<use/>");
                    }
                }
                assert!(text.starts_with(&expected), "{requests:?} slots={slots}: {text}");
                assert_eq!(text.matches("<defs>").count(), known.len(), "{requests:?} slots={slots}");
            }
        }
    }

    #[test]
    fn svg_alias_priority_shares_transitive_group_at_the_last_child() {
        let file = Rc::new(File::new(b"<svg><g id='all'><g><rect id='p'/><rect id='q'/></g></g>
            <g id='alias'><use href='#middle'/></g><g id='middle'><use href='#all'/></g>
            <rect id='b'/></svg>", 0));
        for ids in [["alias", "p", "b", "q"], ["p", "alias", "b", "q"], ["q", "alias", "b", "p"]] {
            let links: Vec<_> = ids.iter().enumerate().map(|(i, id)| {
                (6 * i + 4, Link::Use(file.clone(), format!("a.svg#{id}")))
            }).collect();
            for slots in 1..=4 {
                let mut out = "<use/>".repeat(4);
                let text = embed(&mut out, &links, &mut Shared::default(), true, (10.0, 10.0),
                    MAX_REFERENCES - slots);
                assert!(text.contains(r##"href="#leanium0-p""##) && text.contains(r##"href="#leanium0-q""##));
                assert_eq!(text.contains(r##"href="#leanium0-b""##), slots >= 2);
                assert_eq!(text.contains(r##"href="#leanium0-alias""##), slots == 4);
                assert_eq!(text.matches("<defs>").count(), if slots == 3 { 2 } else { slots });
            }
        }
    }

    #[test]
    fn svg_repeated_fragment_keeps_both_links_with_one_slot() {
        let file = Rc::new(File::new(b"<svg><rect id='a'/><rect id='b'/></svg>", 0));
        let links = [
            (4, Link::Use(file.clone(), "a.svg#a".into())),
            (10, Link::Use(file.clone(), "a.svg#b".into())),
            (16, Link::Use(file, "a.svg#a".into())),
        ];
        let mut out = String::from("<use/><use/><use/>");
        let text = embed(&mut out, &links, &mut Shared::default(), true, (10.0, 10.0), MAX_REFERENCES - 1);
        assert!(text.starts_with(r##"<use href="#leanium0-a"/><use/><use href="#leanium0-a"/>"##));
        assert_eq!(text.matches("<defs>").count(), 1);
    }

    #[test]
    fn svg_fragments_take_priority_over_optional_roots() {
        let deep = format!("<svg>{}{}</svg>", "<g>".repeat(121), "</g>".repeat(121));
        let bad = Rc::new(File::new(deep.as_bytes(), 0));
        let root = Rc::new(File::new(b"<svg id='ok'/>", 1));
        let part = Rc::new(File::new(b"<svg><rect id='p'/></svg>", 2));
        let write = |first: Rc<File>, slots| {
            let links = [
                (4, Link::Use(first, "a.svg".into())),
                (10, Link::Use(part.clone(), "b.svg#p".into())),
                (16, Link::Use(root.clone(), "c.svg".into())),
            ];
            let mut out = String::from("<use/><use/><use/>");
            embed(&mut out, &links, &mut Shared::default(), true, (10.0, 10.0), MAX_REFERENCES - slots)
        };
        let only_part = r##"<use/><use href="#leanium2-p"/><use/>"##;
        assert!(write(root.clone(), 0).starts_with("<use/><use/><use/></svg>"));
        assert!(write(root.clone(), 1).starts_with(only_part));
        assert!(write(root.clone(), 2).starts_with(
            r##"<use href="#leanium1-ok"/><use href="#leanium2-p"/><use href="#leanium1-ok"/>"##
        ));
        // The rejected root still consumes the second slot.
        assert!(write(bad.clone(), 2).starts_with(only_part));
        assert!(write(bad, 3).starts_with(r##"<use/><use href="#leanium2-p"/><use href="#leanium1-ok"/>"##));
    }

    #[test]
    fn svg_external_use_reserves_href_and_closing_tag() {
        let mut files = Files::default();
        files.links.insert("a.svg".into(), "a.svg".into());
        files.known.insert("a.svg".into(), Some(Rc::new(File::new(b"<svg id='a&amp;b'><rect/></svg>", 0))));
        let write = |count: usize, padding: usize| {
            let html = format!("<svg>{}<rect data-tail='{}'/></svg>",
                "<use href='a.svg'/>".repeat(count), "x".repeat(padding));
            let doc = lean_dom::parse_html(html.as_bytes(), None);
            let styles = lean_style::compute_styles(&doc, &StyleContext::new(400.0, 300.0));
            let svg = doc.descendants(doc.root()).find(|&n| doc.tag(n) == Some(a::SVG)).unwrap();
            serialize(&doc, &styles, svg, true, &files, &mut Shared::default(), None).unwrap().0
        };
        let href = r##"href="#leanium0-a&amp;b""##;
        let twice = write(2, 0);
        assert_eq!(twice.matches(href).count(), 2);
        assert_eq!(twice.matches("<defs>").count(), 1);
        let room = MAX_TEXT - write(1, 0).len();
        let exact = write(1, room);
        assert!(exact.contains(href) && exact.len() == MAX_TEXT);
        let over = write(1, room + 1);
        assert!(!over.contains("href=") && !over.contains("<defs>") && over.ends_with("</svg>"));
    }

    #[test]
    fn svg_rejection_skips_repeated_images_only_for_this_drawing() {
        // Too large after Base64 encoding, then already after XML escaping.
        for label in ["x".repeat(1_600_000), "\"".repeat(400_000)] {
            let body = format!("<svg><rect data-label='{label}'/></svg>");
            let big = Rc::new(File::new(body.as_bytes(), 0));
            let small = Rc::new(File::new(b"<svg><rect width='1' height='1'/></svg>", 1));
            let mut files = Files::default();
            for (name, file) in [("a.svg", &big), ("b.svg", &small)] {
                files.links.insert(name.into(), name.into());
                files.known.insert(name.into(), Some(file.clone()));
            }
            let html = format!("<svg>{}<image href='b.svg'/></svg>", "<image href='a.svg'/>".repeat(MAX_REFERENCES - 1));
            let doc = lean_dom::parse_html(html.as_bytes(), None);
            let styles = lean_style::compute_styles(&doc, &StyleContext::new(400.0, 300.0));
            let svg = doc.descendants(doc.root()).find(|&n| doc.tag(n) == Some(a::SVG)).unwrap();
            for pass in 1..=2 {
                let (out, _) = serialize(&doc, &styles, svg, true, &files, &mut Shared::default(), None).unwrap();
                assert_eq!(out.matches("data:image/svg+xml;base64,").count(), 1);
                assert_eq!(big.image_attempts.get(), pass);
                assert_eq!(small.image_attempts.get(), pass);
            }
        }
    }

    #[test]
    fn svg_limit_reserves_the_tail_before_embedding() {
        let mut files = Files::default();
        files.links.insert("a.svg".into(), "a.svg".into());
        files.known.insert("a.svg".into(), Some(Rc::new(File::new(b"<svg><rect width='1' height='1'/></svg>", 0))));
        let write = |count: usize, padding: usize| {
            let html = format!("<svg>{}<rect data-tail='{}'/></svg>",
                "<image href='a.svg' width='1' height='1'/>".repeat(count), "x".repeat(padding));
            let doc = lean_dom::parse_html(html.as_bytes(), None);
            let styles = lean_style::compute_styles(&doc, &StyleContext::new(400.0, 300.0));
            let svg = doc.descendants(doc.root()).find(|&n| doc.tag(n) == Some(a::SVG)).unwrap();
            serialize(&doc, &styles, svg, true, &files, &mut Shared::default(), None).unwrap().0
        };
        let href = "data:image/svg+xml;base64,";
        assert_eq!(write(MAX_REFERENCES + 1, 0).matches(href).count(), MAX_REFERENCES);
        let room = MAX_TEXT - write(1, 0).len();
        let exact = write(1, room);
        assert!(exact.contains(href) && exact.len() == MAX_TEXT);
        let over = write(1, room + 1);
        assert!(!over.contains(href) && over.len() <= MAX_TEXT && over.ends_with("</svg>"));
    }

    #[test]
    fn dual_href_is_serialized_once() {
        let (xml, _) = draw(
            "<svg width='8' height='8'><defs><rect id='r' width='8' height='8'/></defs>\
             <use xlink:href='#other' href='#r'/><use href='#r' xlink:href='#r'/></svg>",
        );
        assert_eq!(xml.matches(" href=\"#r\"").count(), 2, "{xml}");
        assert!(!xml.contains("#other") && !xml.contains("xlink:href"), "{xml}");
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
