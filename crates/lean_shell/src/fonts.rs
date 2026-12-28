//! Web fonts: which faces of the page's `@font-face` rules its text needs, and
//! from where.
//!
//! A face is fetched only if some displayed text asks for its family with a
//! weight and slant it is the best match for, and its `unicode-range` has a
//! character of that text. `lean_paint` ranks the faces the same way when it
//! draws.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use lean_dom::{atoms as a, Document, NodeId, NodeKind};
use lean_js::CanvasFont;
use lean_paint::{font_width, width_rank, FontContext, FontFaceStyle};
use lean_style::{
    ComputedStyle, Content, ContentItem, Display, FontFace, FontFamily, FontSource, FontStyle, StyleMap,
    TextTransform, Url,
};

use crate::security::{Destination, PageSecurity, SubresourceRequest};

pub(crate) const ACCEPT_FONT: &str = "font/woff2,font/woff;q=0.9,*/*;q=0.8";
/// Unpacked fonts that stay registered from one page of a site to the next.
const KEEP: usize = 12 << 20;

/// Calls `visit` for `root` and every element below it that is not inside
/// `display: none`. What is around `root` is not looked at.
pub(crate) fn walk_displayed<'a>(
    doc: &'a Document,
    styles: &'a StyleMap,
    root: NodeId,
    mut visit: impl FnMut(NodeId, Option<&'a Rc<ComputedStyle>>),
) {
    if doc.has_shadow_roots() {
        let mut open = vec![root];
        while let Some(node) = open.pop() {
            let style = if doc.is_element(node) { styles.get(node) } else { None };
            if style.is_none_or(|s| s.layout.display != Display::None) {
                if doc.is_element(node) {
                    visit(node, style);
                }
                let first = open.len();
                open.extend(doc.flat_children(node));
                open[first..].reverse();
            }
        }
        return;
    }
    let mut node = root;
    loop {
        let element = doc.is_element(node);
        let style = if element { styles.get(node) } else { None };
        let shown = style.is_none_or(|s| s.layout.display != Display::None);
        if element && shown {
            visit(node, style);
        }
        if let Some(child) = doc.first_child(node).filter(|_| shown) {
            node = child;
            continue;
        }
        loop {
            if node == root {
                return;
            }
            if let Some(next) = doc.next_sibling(node) {
                node = next;
                break;
            }
            let Some(parent) = doc.parent(node) else { return };
            node = parent;
        }
    }
}

/// A set of characters.
#[derive(Default)]
struct Characters {
    /// One bit for each of the first 65,536, in blocks of 64.
    basic: Vec<u64>,
    other: HashSet<char>,
}

impl Characters {
    fn add(&mut self, text: &str, transform: TextTransform) {
        if self.basic.is_empty() {
            self.basic = vec![0; 1024];
        }
        for c in text.chars() {
            if c.is_whitespace() || c.is_control() {
                continue;
            }
            self.insert(c);
            if transform != TextTransform::None && c.is_alphabetic() {
                c.to_uppercase().chain(c.to_lowercase()).for_each(|c| self.insert(c));
            }
        }
    }

    fn insert(&mut self, c: char) {
        match self.basic.get_mut(c as usize >> 6) {
            Some(block) => *block |= 1 << (c as u32 & 63),
            None => {
                self.other.insert(c);
            }
        }
    }

    /// The bits of the block starting at `64 * i` that lie in the ranges.
    fn mask(ranges: &[(u32, u32)], i: usize) -> u64 {
        if ranges.is_empty() {
            return u64::MAX;
        }
        let start = i as u32 * 64;
        let mut mask = 0;
        for &(low, high) in ranges {
            if low > start + 63 || high < start {
                continue;
            }
            let (from, to) = (low.max(start) - start, high.min(start + 63) - start);
            mask |= (u64::MAX >> (63 - to)) & (u64::MAX << from);
        }
        mask
    }

    fn intersects(&self, ranges: &[(u32, u32)]) -> bool {
        self.basic.iter().enumerate().any(|(i, b)| *b != 0 && b & Self::mask(ranges, i) != 0)
            || self.other.iter().any(|c| in_ranges(ranges, *c as u32))
    }

    fn remove(&mut self, ranges: &[(u32, u32)]) {
        for (i, b) in self.basic.iter_mut().enumerate().filter(|(_, b)| **b != 0) {
            *b &= !Self::mask(ranges, i);
        }
        self.other.retain(|c| !in_ranges(ranges, *c as u32));
    }

    /// Leaves only characters without a meaning of their own, which icon fonts
    /// use: no system font has them.
    fn keep_private(&mut self) {
        for (i, b) in self.basic.iter_mut().enumerate() {
            *b &= Self::mask(&[(0xe000, 0xf8ff)], i);
        }
        self.other.retain(|c| *c as u32 >= 0xf0000);
    }

    fn is_empty(&self) -> bool {
        self.basic.iter().all(|b| *b == 0) && self.other.is_empty()
    }
}

fn in_ranges(ranges: &[(u32, u32)], c: u32) -> bool {
    ranges.is_empty() || ranges.iter().any(|r| (r.0..=r.1).contains(&c))
}

fn slant(face: &FontFace) -> FontFaceStyle {
    match face.style {
        Some(FontStyle::Italic) => FontFaceStyle::Italic,
        Some(FontStyle::Oblique) => FontFaceStyle::Oblique,
        _ => FontFaceStyle::Normal,
    }
}

/// Weight, whether it is slanted, and the width as `lean_paint` counts it.
type Look = (u16, bool, u16);

fn widths(face: &FontFace) -> (u16, u16) {
    (font_width(face.stretch.0), font_width(face.stretch.1))
}

/// How well a face fits, best first: width, slant, side of the weight, distance.
fn rank(face: &FontFace, (weight, italic, width): Look) -> ((u8, u16), u8, u8, u16) {
    let width = width_rank(widths(face), width);
    let style = match (italic, slant(face)) {
        (true, FontFaceStyle::Italic) | (false, FontFaceStyle::Normal) => 0,
        (_, FontFaceStyle::Oblique) => 1,
        _ => 2,
    };
    let (low, high) = face.weight;
    if low > weight {
        // Up to 500 counts as regular; light text prefers lighter faces.
        let side = match weight {
            0..400 => 2,
            400..=500 if low > 500 => 3,
            _ => 1,
        };
        (width, style, side, low - weight)
    } else if high < weight {
        (width, style, if weight < 400 { 1 } else { 2 }, weight - high)
    } else {
        (width, style, 0, 0)
    }
}

/// Text that asks for the same font.
struct Use {
    families: Rc<ComputedStyle>,
    look: Look,
    characters: Characters,
}

/// Indices of the rules in `styles.font_faces()` that the text below `roots`
/// needs, in their order.
pub(crate) fn needed(doc: &Document, styles: &StyleMap, roots: &[NodeId]) -> Vec<usize> {
    let faces = styles.font_faces();
    if faces.is_empty() {
        return Vec::new();
    }
    let families = by_family(faces);

    let mut uses: Vec<Use> = Vec::new();
    // By style; `None` if it names no family that has rules.
    let mut known: HashMap<*const ComputedStyle, Option<usize>> = HashMap::new();
    let mut add = |style: &Rc<ComputedStyle>, text: &str| {
        if text.trim_ascii().is_empty() {
            return;
        }
        let slot = *known.entry(Rc::as_ptr(style)).or_insert_with(|| {
            let t = &style.text;
            let named = |f: &FontFamily| matches!(f, FontFamily::Named(n) if families.contains_key(&n.trim().to_lowercase()));
            if !t.font_family.iter().any(named) {
                return None;
            }
            let look = (t.font_weight, t.font_style != FontStyle::Normal, font_width(t.font_stretch));
            let same = |u: &Use| u.look == look && u.families.text.font_family == t.font_family;
            Some(uses.iter().position(same).unwrap_or_else(|| {
                uses.push(Use { families: style.clone(), look, characters: Characters::default() });
                uses.len() - 1
            }))
        });
        if let Some(i) = slot {
            uses[i].characters.add(text, style.text.text_transform);
            if let Some(mask) = lean_layout::mask(style) {
                uses[i].characters.insert(mask);
            }
        }
    };
    let mut look = |node: NodeId, style: Option<&Rc<ComputedStyle>>| {
        let Some(style) = style else { return };
        for child in doc.children(node).filter(|&c| doc.kind(c) == Some(NodeKind::Text)) {
            add(style, doc.text(child).unwrap_or(""));
        }
        if matches!(doc.tag(node), Some(a::INPUT | a::TEXTAREA)) {
            for text in [doc.current_value(node), doc.attr(node, a::PLACEHOLDER)] {
                add(style, text.unwrap_or(""));
            }
        }
        if style.layout.display == Display::ListItem {
            add(style, "0123456789.");
        }
        for pseudo in [styles.before(node), styles.after(node)].into_iter().flatten() {
            let Content::Items(items) = &pseudo.rare.content else { continue };
            for item in items.iter() {
                match item {
                    ContentItem::String(s) => add(pseudo, s),
                    ContentItem::Attr(name) => add(pseudo, doc.attr_by_name(node, name).unwrap_or("")),
                    ContentItem::Url(_) => {}
                    _ => add(pseudo, "0123456789\u{201c}\u{201d}\u{2018}\u{2019}"),
                }
            }
        }
    };
    for &root in roots {
        walk_displayed(doc, styles, root, &mut look);
    }

    let mut out = vec![false; faces.len()];
    for u in uses {
        choose(faces, &families, &u.families.text.font_family, u.look, u.characters, &mut out);
    }
    (0..faces.len()).filter(|i| out[*i]).collect()
}

/// The faces that a canvas needs for some text, as [`needed`].
pub(crate) fn needed_by(faces: &[FontFace], font: &CanvasFont, text: &str) -> Vec<usize> {
    let names: Vec<FontFamily> = font
        .families
        .split(',')
        .map(|n| n.trim().trim_matches(['"', '\'']))
        .map(|n| match n.to_ascii_lowercase().as_str() {
            "serif" => FontFamily::Serif,
            "sans-serif" | "system-ui" => FontFamily::SansSerif,
            "monospace" => FontFamily::Monospace,
            _ => FontFamily::Named(n.into()),
        })
        .collect();
    let mut characters = Characters::default();
    characters.add(text, TextTransform::None);
    // FontFaceSet uses a space by default, including for unicode-range matching.
    for c in text.chars().filter(|c| c.is_whitespace()) {
        characters.insert(c);
    }
    let mut out = vec![false; faces.len()];
    choose(faces, &by_family(faces), &names, (font.weight, font.italic, font_width(font.stretch)), characters, &mut out);
    (0..faces.len()).filter(|i| out[*i]).collect()
}

/// The rules of each family by its name in small letters.
fn by_family(faces: &[FontFace]) -> HashMap<String, Vec<usize>> {
    let mut families: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, face) in faces.iter().enumerate() {
        families.entry(face.family.trim().to_lowercase()).or_default().push(i);
    }
    families
}

/// Marks the faces that some text needs.
fn choose(
    faces: &[FontFace],
    families: &HashMap<String, Vec<usize>>,
    names: &[FontFamily],
    look: Look,
    mut characters: Characters,
    out: &mut [bool],
) {
    for family in names {
        let FontFamily::Named(name) = family else {
            // The system has every character that is not private.
            characters.keep_private();
            continue;
        };
        let Some(list) = families.get(&name.trim().to_lowercase()) else { continue };
        // A better weight for one script cannot satisfy a different script.
        // Consider equal-ranked subsets together, then only missing characters.
        let mut order = list.clone();
        let score = |i: &usize| rank(&faces[*i], look);
        order.sort_unstable_by_key(score);
        for group in order.chunk_by(|a, b| score(a) == score(b)) {
            for &i in group {
                out[i] |= characters.intersects(&faces[i].unicode_range);
            }
            for &i in group {
                characters.remove(&faces[i].unicode_range);
            }
            if characters.is_empty() {
                return;
            }
        }
    }
}

/// The first usable source from `from` on, and its position. `format()` rules
/// out what cannot be read without fetching it.
///
/// Local-only aliases are handled by layout and need no download.
pub(crate) fn source(face: &FontFace, from: usize) -> Option<(usize, SubresourceRequest)> {
    face.sources.iter().enumerate().skip(from).find_map(|(i, source)| {
        let FontSource::Url { url, format } = source else { return None };
        let format = format.as_deref().unwrap_or("");
        let known = matches!(
            format.strip_suffix("-variations").unwrap_or(format),
            "" | "woff2" | "woff" | "truetype" | "opentype" | "collection"
        );
        let url = Url::parse(url).ok().filter(|_| known)?;
        // Old pages list files that no engine reads any more.
        let old = [".eot", ".svg", ".svgz"].iter().any(|e| url.path().to_ascii_lowercase().ends_with(e));
        let mut request = SubresourceRequest::new(url, Destination::Font);
        request.accept = ACCEPT_FONT;
        (!old).then_some((i, request))
    })
}

/// The descriptors as `lean_paint` takes them.
pub(crate) fn descriptors(face: &FontFace) -> lean_paint::FontFace {
    lean_paint::FontFace {
        metrics: lean_paint::FaceMetrics::new(face.metrics),
        family: face.family.trim().to_owned(),
        weight: face.weight,
        width: widths(face),
        style: slant(face),
        unicode_range: face.unicode_range.clone(),
    }
}

// ----- from page to page -----

/// A registered face: what the page's rule said, and where it came from.
#[derive(Clone, PartialEq)]
struct Kept {
    face: lean_paint::FontFace,
    url: String,
}

#[derive(Default)]
struct Registry {
    /// The origin of the pages that may use them.
    origin: String,
    faces: Vec<Kept>,
    /// What the context reports for exactly these.
    bytes: usize,
}

thread_local! {
    /// What is registered in the font context of this thread. A context has no
    /// list of its own; the number of bytes tells whether this is the one.
    static REGISTRY: RefCell<Registry> = RefCell::default();
}

/// Registers the font of a rule, fetched for a page of `origin`.
pub(crate) fn register(fonts: &FontContext, origin: &str, rule: &FontFace, url: &str, data: Vec<u8>) -> bool {
    if has(fonts, origin, rule, url) {
        return false;
    }
    let face = descriptors(rule);
    let before = fonts.memory_usage().registered_font_bytes;
    if fonts.register_font_face(data, face.clone()).is_err() {
        return false;
    }
    REGISTRY.with_borrow_mut(|r| {
        if r.origin != origin || r.bytes != before {
            *r = Registry { origin: origin.to_owned(), ..Registry::default() };
        }
        r.faces.push(Kept { face, url: url.to_owned() });
        r.bytes = fonts.memory_usage().registered_font_bytes;
    });
    true
}

/// Takes the font of a rule away again.
pub(crate) fn unregister(fonts: &FontContext, rule: &FontFace, url: &str) {
    let face = descriptors(rule);
    REGISTRY.with_borrow_mut(|r| {
        if r.bytes != fonts.memory_usage().registered_font_bytes {
            return;
        }
        let Some(at) = r.faces.iter().position(|k| k.url == url && k.face == face) else { return };
        let nth = r.faces[..at].iter().filter(|k| k.face == face).count();
        if fonts.remove_font_face(&face, nth) {
            r.faces.remove(at);
            r.bytes = fonts.memory_usage().registered_font_bytes;
        }
    });
}

/// Whether the font of a rule is registered for a page of `origin`.
fn has(fonts: &FontContext, origin: &str, rule: &FontFace, url: &str) -> bool {
    let bytes = fonts.memory_usage().registered_font_bytes;
    let face = descriptors(rule);
    REGISTRY.with_borrow(|r| r.origin == origin && r.bytes == bytes && bytes > 0 && r.faces.iter().any(|k| k.url == url && k.face == face))
}

/// Whether one of the files that a rule names is registered.
pub(crate) fn is_here(fonts: &FontContext, origin: &str, rule: &FontFace) -> bool {
    rule.sources.iter().any(|s| matches!(s, FontSource::Url { url, .. } if has(fonts, origin, rule, url)))
}

/// Before a page is drawn with a context that another page has used: keeps the
/// faces registered if the rules of this page ask for all of them too, else
/// drops them, so that they cannot stand in for other fonts. Returns the rules
/// that have their font. A page whose policy would refuse to fetch one of them
/// gets none.
pub(crate) fn reuse(fonts: &FontContext, page: &PageSecurity, origin: &str, rules: &[FontFace]) -> Vec<usize> {
    let bytes = fonts.memory_usage().registered_font_bytes;
    if bytes == 0 {
        return Vec::new();
    }
    let found = REGISTRY.with_borrow(|r| {
        if r.origin != origin || r.bytes != bytes || bytes > KEEP || !r.faces.iter().all(|k| page.allows_kept_font(&k.url)) {
            return None;
        }
        let names = |rule: &FontFace, url: &str| {
            rule.sources.iter().any(|s| matches!(s, FontSource::Url { url: u, .. } if **u == *url))
        };
        let position =
            |k: &Kept| rules.iter().position(|rule| names(rule, &k.url) && descriptors(rule) == k.face);
        r.faces.iter().map(position).collect::<Option<Vec<usize>>>()
    });
    found.unwrap_or_else(|| {
        fonts.clear_font_faces();
        REGISTRY.take();
        Vec::new()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_style::StyleContext;

    fn needs(css: &str, body: &str) -> Vec<usize> {
        let html = format!("<!doctype html><style>{css}</style><body>{body}");
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let cx = StyleContext::new(400.0, 300.0).with_base_url("https://a.test/");
        needed(&doc, &lean_style::compute_styles(&doc, &cx), &[doc.root()])
    }

    const FACES: &str = "@font-face{font-family:A;src:url(0)} \
         @font-face{font-family:A;font-weight:700;src:url(1)} \
         @font-face{font-family:A;font-style:italic;src:url(2)} \
         @font-face{font-family:B;src:url(3);unicode-range:U+0-ff} \
         @font-face{font-family:B;src:url(4);unicode-range:U+400-4ff} \
         @font-face{font-family:C;src:url(5)} \
         @font-face{font-family:Icons;src:url(6)}";

    #[test]
    fn only_faces_with_text() {
        assert_eq!(needs(FACES, "nothing uses them"), []);
        assert_eq!(needs(FACES, "<p style='font-family:a'> </p><p style='font-family:A;display:none'>x</p>"), []);
        assert_eq!(needs(FACES, "<p style='font-family:a'>x</p>"), [0]);
        assert_eq!(needs(FACES, "<p style='font-family:A'>x <b>y</b> <i>z</i></p>"), [0, 1, 2]);
        // 500 falls back to 400, 600 to 700.
        assert_eq!(needs(FACES, "<p style='font-family:A;font-weight:500'>x</p>"), [0]);
        assert_eq!(needs(FACES, "<p style='font-family:A;font-weight:600'>x</p>"), [1]);
    }

    #[test]
    fn weight_ranges_match_only_the_characters_they_cover() {
        let css = "@font-face{font-family:V;src:url(a);font-weight:100 900;unicode-range:U+0-FF}\
                   @font-face{font-family:V;src:url(b);font-weight:400;unicode-range:U+400-4FF}\
                   @font-face{font-family:V;src:url(c);font-weight:700;font-style:italic}\
                   @font-face{font-family:V;src:url(d);font-weight:500;unicode-range:U+400-4FF}";
        let needs_text = |style: &str, text: &str| {
            needs(css, &format!("<p style='font:{style} 20px V'>{text}</p>"))
        };
        assert_eq!(needs_text("650", "abc"), [0]);
        assert_eq!(needs_text("650", "aЖ"), [0, 3]);
        assert_eq!(needs_text("400", "Ж"), [1]);
        assert_eq!(needs_text("italic 650", "aЖ"), [2]);
    }

    #[test]
    fn faces_by_width() {
        let css = "@font-face{font-family:W;src:url(0)} \
             @font-face{font-family:W;font-stretch:condensed;src:url(1)} \
             @font-face{font-family:W;font-width:125% 150%;src:url(2)} \
             @font-face{font-family:V;font-stretch:50% 200%;src:url(3)}";
        assert_eq!(needs(css, "<p style='font-family:W'>x</p>"), [0]);
        assert_eq!(needs(css, "<p style='font-family:W;font-stretch:75%'>x</p>"), [1]);
        assert_eq!(needs(css, "<p style='font-family:W;font-stretch:50%'>x</p>"), [1]);
        assert_eq!(needs(css, "<p style='font:condensed 700 20px W'>x</p>"), [1]);
        assert_eq!(needs(css, "<p style='font-family:W;font-stretch:expanded'>x</p>"), [2]);
        assert_eq!(needs(css, "<p style='font-family:W;font-stretch:110%'>x</p>"), [2]);
        assert_eq!(needs(css, "<p style='font-family:V;font-stretch:condensed'>x</p>"), [3]);
    }

    #[test]
    fn ranges_and_fallbacks() {
        assert_eq!(needs(FACES, "<p style='font-family:B'>latin</p>"), [3]);
        assert_eq!(needs(FACES, "<p style='font-family:B'>\u{416}</p>"), [4]);
        assert_eq!(needs(FACES, "<p style='font-family:B'>x\u{416}</p>"), [3, 4]);
        // C is for what B lacks, but not behind a system font.
        assert_eq!(needs(FACES, "<p style='font-family:B,C'>x</p>"), [3]);
        assert_eq!(needs(FACES, "<p style='font-family:B,C'>x\u{4e00}</p>"), [3, 5]);
        assert_eq!(needs(FACES, "<p style='font-family:sans-serif,C'>x\u{4e00}</p>"), []);
        assert_eq!(needs(FACES, "<p style='font-family:sans-serif,Icons'>x\u{e001}\u{f0001}</p>"), [6]);
        assert_eq!(needs(FACES, "<p style='font-family:B;text-transform:uppercase'>\u{ff}</p>"), [3]);
    }

    #[test]
    fn generated_text_and_forms_count() {
        let css = format!("{FACES} .i::before{{content:'\\e001';font-family:Icons}} .e::before{{font-family:C}}");
        assert_eq!(needs(&css, "<i class=i></i><i class=e></i>"), [6]);
        assert_eq!(needs(FACES, "<input placeholder=x style='font-family:C'>"), [5]);
    }

    #[test]
    fn sources_in_order() {
        let css = "@font-face{font-family:A;size-adjust:125%;src:local(A),url(a.eot),url(a.x) format('embedded-opentype'),\
                   url(a.woff2) format('woff2'),url(a.ttf)}";
        let html = format!("<style>{css}</style>");
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let cx = StyleContext::new(400.0, 300.0).with_base_url("https://a.test/");
        let styles = lean_style::compute_styles(&doc, &cx);
        let face = &styles.font_faces()[0];
        assert_eq!(
            descriptors(face).metrics,
            lean_paint::FaceMetrics::new([Some(1.25), None, None, None])
        );
        let (i, first) = source(face, 0).unwrap();
        assert_eq!(first.url.as_str(), "https://a.test/a.woff2");
        let (i, second) = source(face, i + 1).unwrap();
        assert_eq!(second.url.as_str(), "https://a.test/a.ttf");
        assert!(source(face, i + 1).is_none());
    }

    #[test]
    fn masks() {
        assert_eq!(Characters::mask(&[], 3), u64::MAX);
        assert_eq!(Characters::mask(&[(0, 0)], 0), 1);
        assert_eq!(Characters::mask(&[(63, 64)], 0), 1 << 63);
        assert_eq!(Characters::mask(&[(63, 64)], 1), 1);
        assert_eq!(Characters::mask(&[(0, u32::MAX)], 1023), u64::MAX);
    }
}
