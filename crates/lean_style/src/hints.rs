//! Presentational hints: legacy attributes that act like style rules.

use std::rc::Rc;

use lean_dom::{atoms as a, Atom, Document, Namespace, NodeId};

use crate::declarations::{Block, BlockBuilder};
use crate::parse::Env;
use crate::properties::Value;
use crate::values::*;

/// Document-wide input to the hints.
pub(crate) struct HintContext {
    env: Rc<Env>,
    /// `<body link>`.
    pub link: Option<Rgba>,
}

impl HintContext {
    pub fn new(doc: &Document, env: Rc<Env>) -> Self {
        let body = doc
            .document_element()
            .and_then(|root| doc.children(root).find(|&n| doc.tag(n) == Some(a::BODY)));
        let link = body
            .and_then(|b| doc.attr_by_name(b, "link"))
            .and_then(legacy_color);
        HintContext { env, link }
    }
}

/// Presentation attributes of SVG that count for more than how a shape is
/// painted, which is not for this crate.
const SVG: [&str; 10] = [
    "cursor",
    "display",
    "font-family",
    "font-size",
    "font-style",
    "font-weight",
    "letter-spacing",
    "overflow",
    "pointer-events",
    "visibility",
];

/// Whether the attribute styles an element with this tag.
fn relevant(tag: Atom, attr: Atom) -> bool {
    match tag {
        a::TABLE => matches!(
            attr,
            a::WIDTH
                | a::HEIGHT
                | a::BGCOLOR
                | a::BACKGROUND
                | a::BORDER
                | a::BORDERCOLOR
                | a::CELLSPACING
                | a::ALIGN
        ),
        a::TD | a::TH => matches!(
            attr,
            a::WIDTH | a::HEIGHT | a::BGCOLOR | a::BACKGROUND | a::ALIGN | a::VALIGN | a::NOWRAP
        ),
        a::TR | a::TBODY | a::THEAD | a::TFOOT => {
            matches!(
                attr,
                a::HEIGHT | a::BGCOLOR | a::BACKGROUND | a::ALIGN | a::VALIGN
            )
        }
        a::COL | a::COLGROUP => attr == a::WIDTH,
        a::CAPTION => attr == a::ALIGN,
        a::BODY => matches!(
            attr,
            a::BGCOLOR
                | a::BACKGROUND
                | a::TEXT
                | a::MARGINWIDTH
                | a::MARGINHEIGHT
                | a::TOPMARGIN
                | a::BOTTOMMARGIN
                | a::LEFTMARGIN
                | a::RIGHTMARGIN
        ),
        a::FONT => matches!(attr, a::COLOR | a::FACE | a::SIZE),
        a::P | a::DIV | a::H1 | a::H2 | a::H3 | a::H4 | a::H5 | a::H6 => attr == a::ALIGN,
        a::HR => matches!(attr, a::ALIGN | a::WIDTH | a::SIZE | a::COLOR | a::NOSHADE),
        a::BR => attr == a::CLEAR,
        a::LI | a::OL | a::UL => attr == a::TYPE,
        a::IMG | a::IFRAME | a::EMBED | a::OBJECT | a::VIDEO | a::INPUT | a::MARQUEE => matches!(
            attr,
            a::WIDTH
                | a::HEIGHT
                | a::ALIGN
                | a::BORDER
                | a::HSPACE
                | a::VSPACE
                | a::FRAMEBORDER
                | a::BGCOLOR
        ),
        a::SVG => matches!(attr, a::WIDTH | a::HEIGHT),
        _ => false,
    }
}

/// Attributes of a table that also style its cells.
pub(crate) fn styles_cells(attr: Atom) -> bool {
    matches!(attr, a::CELLPADDING | a::BORDER | a::BORDERCOLOR)
}

/// The table a cell belongs to. Looks at most at the row and row group.
fn table_of(doc: &Document, cell: NodeId) -> Option<NodeId> {
    doc.ancestors(cell)
        .take(3)
        .find(|&n| doc.tag(n) == Some(a::TABLE))
}

/// Writes a key that determines the element's hints. Returns false if it has
/// none. `link` is whether the body gives links a colour.
pub(crate) fn hint_key(link: bool, doc: &Document, id: NodeId, key: &mut String) -> bool {
    key.clear();
    let Some(tag) = doc.tag(id) else { return false };
    let mut add = |name: &str, value: &str| {
        key.push_str(name);
        key.push('=');
        key.push_str(value);
        key.push('\0');
    };
    let space = doc.namespace(id) == Some(Namespace::MathMl) && doc.tag_name(id) == Some("mspace");
    let is_svg = doc.namespace(id) == Some(Namespace::Svg);
    for attr in doc.attrs(id) {
        if attr.namespace != Namespace::None {
            continue;
        }
        let name = doc.atom_str(attr.name);
        if space && matches!(name, "width" | "height" | "depth") || relevant(tag, attr.name) || is_svg && SVG.contains(&name) {
            add(name, attr.value);
        }
    }
    match tag {
        a::TD | a::TH => {
            if let Some(t) = table_of(doc, id) {
                for (name, short) in [
                    (a::CELLPADDING, "t-pad"),
                    (a::BORDER, "t-border"),
                    (a::BORDERCOLOR, "t-color"),
                ] {
                    if let Some(v) = doc.attr(t, name) {
                        add(short, v);
                    }
                }
            }
        }
        a::A if link && doc.attr(id, a::HREF).is_some() => add("link", ""),
        a::INPUT
            if !doc
                .attr(id, a::TYPE)
                .is_some_and(|t| t.eq_ignore_ascii_case("image")) =>
        {
            key.clear()
        }
        _ => {}
    }
    if let Some(l) = doc.attr(id, a::LANG) {
        key.push_str("lang=");
        key.push_str(l);
        key.push('\0');
    }
    if key.is_empty() {
        return false;
    }
    key.push_str(doc.atom_str(tag));
    true
}

impl HintContext {
    /// The declarations for an element that has a key.
    pub fn build(&self, doc: &Document, id: NodeId) -> Block {
        let mut b = BlockBuilder::new(self.env.clone());
        let Some(tag) = doc.tag(id) else {
            return b.finish();
        };
        if let Some(l) = doc.attr(id, a::LANG) {
            let l = l.trim();
            b.push(Value::Lang((!l.is_empty()).then(|| Rc::new(l.into()))));
        }
        if doc.namespace(id) == Some(Namespace::MathMl) && doc.tag_name(id) == Some("mspace") {
            if let Some(width) = doc.attr_by_name(id, "width") {
                b.add("width", width);
            }
            let height = doc.attr_by_name(id, "height").unwrap_or("0px");
            b.add("height", height);
            if let Some(depth) = doc.attr_by_name(id, "depth") {
                b.add("height", &format!("calc({height} + {depth})"));
                b.add("vertical-align", &format!("calc(0px - {depth})"));
            }
            return b.finish();
        }
        if doc.namespace(id) == Some(Namespace::Svg) {
            for name in SVG {
                let Some(v) = doc.attr_by_name(id, name).map(str::trim) else {
                    continue;
                };
                // Lengths need no unit here.
                match v.parse::<f32>() {
                    Ok(n) if n.is_finite() && matches!(name, "font-size" | "letter-spacing") => {
                        b.add(name, &format!("{n}px"))
                    }
                    _ => b.add(name, v),
                };
            }
        }
        let picture = |t: &str| t.eq_ignore_ascii_case("image");
        if tag == a::INPUT && !doc.attr(id, a::TYPE).is_some_and(picture) {
            return b.finish();
        }
        let attr = |name: Atom| doc.attr(id, name).filter(|_| relevant(tag, name));
        let is = |v: &str, k: &str| v.trim().eq_ignore_ascii_case(k);

        // Dimensions.
        let width = attr(a::WIDTH);
        let height = attr(a::HEIGHT);
        if tag == a::SVG {
            for (name, v) in [("width", width), ("height", height)] {
                let Some(v) = v else { continue };
                match v.trim().parse::<f32>() {
                    Ok(n) if n >= 0.0 => b.add(name, &format!("{n}px")),
                    _ => b.add(name, v),
                };
            }
        } else {
            // A zero width on table parts means "not given".
            let keep_zero = !matches!(tag, a::TABLE | a::TD | a::TH | a::COL | a::COLGROUP | a::TR);
            let dim = |v: Option<&str>| {
                v.and_then(dimension).filter(|d| keep_zero || !matches!(d, LengthPercentage::Px(v) | LengthPercentage::Percent(v) if *v == 0.0))
            };
            let (w, h) = (dim(width), dim(height));
            if let (
                a::IMG | a::VIDEO | a::INPUT,
                Some(LengthPercentage::Px(w)),
                Some(LengthPercentage::Px(h)),
            ) = (tag, &w, &h)
            {
                if *w > 0.0 && *h > 0.0 {
                    b.push(Value::AspectRatio(AspectRatio {
                        auto: true,
                        ratio: Some(w / h),
                    }));
                }
            }
            if let Some(w) = w {
                b.push(Value::Width(Size::Length(w)));
            }
            if let Some(h) = h {
                b.push(Value::Height(Size::Length(h)));
            }
        }

        // Colours and backgrounds.
        if let Some(c) = attr(a::BGCOLOR).and_then(legacy_color) {
            b.push(Value::BackgroundColor(Color::Rgba(c)));
        }
        if let Some(url) = attr(a::BACKGROUND).map(str::trim).filter(|u| !u.is_empty()) {
            let cx = Default::default();
            let url = crate::parse::Cx::probe(&self.env, &cx).url(url);
            b.push(Value::BackgroundImage(
                vec![BackgroundImage::Url(url, 1.0)].into(),
            ));
        }
        let color = match tag {
            a::BODY => attr(a::TEXT),
            a::FONT | a::HR => attr(a::COLOR),
            _ => None,
        };
        if let Some(c) = color.and_then(legacy_color) {
            b.push(Value::Color(c));
        }

        match tag {
            a::TABLE => {
                if let Some(n) = attr(a::CELLSPACING).and_then(integer) {
                    b.push(Value::BorderSpacing(BorderSpacing { x: n, y: n }));
                }
                if let Some(v) = attr(a::BORDER) {
                    b.add("border-width", &format!("{}px", border_px(v)));
                    b.add("border-style", "outset");
                }
                if let Some(c) = attr(a::BORDERCOLOR).and_then(legacy_color) {
                    border_color(&mut b, c);
                }
            }
            a::TD | a::TH => {
                if attr(a::NOWRAP).is_some() {
                    b.push(Value::WhiteSpace(WhiteSpace::Nowrap));
                    b.push(Value::TextWrapMode(TextWrapMode::Nowrap));
                }
                if let Some(t) = table_of(doc, id) {
                    if let Some(p) = doc.attr(t, a::CELLPADDING).and_then(integer) {
                        sides(&mut b, "padding", p);
                    }
                    if doc.attr(t, a::BORDER).is_some_and(|v| border_px(v) > 0.0) {
                        b.add("border-width", "1px");
                        b.add("border-style", "inset");
                    }
                    if let Some(c) = doc.attr(t, a::BORDERCOLOR).and_then(legacy_color) {
                        border_color(&mut b, c);
                    }
                }
            }
            a::A => {
                if let Some(c) = self.link {
                    b.push(Value::Color(c));
                }
            }
            a::BODY => {
                let side = |both, one| attr(both).or(attr(one)).and_then(integer).map(px);
                let margins = [
                    side(a::MARGINWIDTH, a::LEFTMARGIN).map(Value::MarginLeft),
                    side(a::MARGINWIDTH, a::LEFTMARGIN).map(Value::MarginRight),
                    side(a::RIGHTMARGIN, a::RIGHTMARGIN).map(Value::MarginRight),
                    side(a::MARGINHEIGHT, a::TOPMARGIN).map(Value::MarginTop),
                    side(a::MARGINHEIGHT, a::TOPMARGIN).map(Value::MarginBottom),
                    side(a::BOTTOMMARGIN, a::BOTTOMMARGIN).map(Value::MarginBottom),
                ];
                margins.into_iter().flatten().for_each(|v| b.push(v));
            }
            a::FONT => {
                if let Some(face) = attr(a::FACE) {
                    b.add("font-family", face);
                }
                if let Some(k) = attr(a::SIZE).and_then(font_size) {
                    b.add("font-size", k);
                }
            }
            a::BR => {
                if let Some(v) = attr(a::CLEAR) {
                    let v = if is(v, "all") { "both" } else { v };
                    b.add("clear", v);
                }
            }
            a::LI | a::OL | a::UL => {
                let kind = attr(a::TYPE).map(str::trim).and_then(|t| {
                    Some(match t {
                        "1" => ListStyleType::Decimal,
                        "a" => ListStyleType::LowerAlpha,
                        "A" => ListStyleType::UpperAlpha,
                        "i" => ListStyleType::LowerRoman,
                        "I" => ListStyleType::UpperRoman,
                        _ if is(t, "none") => ListStyleType::None,
                        _ if is(t, "disc") => ListStyleType::Disc,
                        _ if is(t, "circle") => ListStyleType::Circle,
                        _ if is(t, "square") => ListStyleType::Square,
                        _ => return None,
                    })
                });
                if let Some(k) = kind {
                    b.push(Value::ListStyleType(k));
                }
            }
            a::HR => {
                if let Some(v) = attr(a::ALIGN) {
                    let (l, r) = match () {
                        _ if is(v, "left") => ("0", "auto"),
                        _ if is(v, "right") => ("auto", "0"),
                        _ => ("auto", "auto"),
                    };
                    b.add("margin-left", l);
                    b.add("margin-right", r);
                }
                let solid = attr(a::COLOR).is_some() || attr(a::NOSHADE).is_some();
                if solid {
                    b.add("border-style", "solid");
                }
                match attr(a::SIZE).and_then(integer) {
                    Some(n) if solid => {
                        b.add("border-width", &format!("{}px", n / 2.0));
                    }
                    Some(n) if n <= 1.0 => {
                        b.add("border-bottom-width", "0");
                    }
                    Some(n) => b.push(Value::Height(Size::Length(LengthPercentage::Px(n - 2.0)))),
                    None => {}
                }
            }
            a::IMG | a::IFRAME | a::EMBED | a::OBJECT | a::VIDEO | a::INPUT | a::MARQUEE => {
                if let Some(v) = attr(a::HSPACE).and_then(dimension) {
                    b.push(Value::MarginLeft(LengthOrAuto::Length(v.clone())));
                    b.push(Value::MarginRight(LengthOrAuto::Length(v)));
                }
                if let Some(v) = attr(a::VSPACE).and_then(dimension) {
                    b.push(Value::MarginTop(LengthOrAuto::Length(v.clone())));
                    b.push(Value::MarginBottom(LengthOrAuto::Length(v)));
                }
                if let Some(n) = attr(a::BORDER).and_then(integer) {
                    b.add("border-width", &format!("{n}px"));
                    b.add("border-style", "solid");
                }
                if attr(a::FRAMEBORDER).is_some_and(|v| is(v, "0") || is(v, "no")) {
                    b.add("border", "none");
                }
            }
            _ => {}
        }

        if let Some(v) = attr(a::ALIGN) {
            align(&mut b, tag, v.trim());
        }
        if let Some(v) = attr(a::VALIGN) {
            if ["top", "middle", "bottom", "baseline"]
                .iter()
                .any(|k| is(v, k))
            {
                b.add("vertical-align", v);
            }
        }
        b.finish()
    }
}

fn px(v: f32) -> LengthOrAuto {
    LengthOrAuto::Length(LengthPercentage::Px(v))
}

fn sides(b: &mut BlockBuilder, name: &str, v: f32) {
    b.add(name, &format!("{v}px"));
}

fn border_color(b: &mut BlockBuilder, c: Rgba) {
    let c = Color::Rgba(c);
    b.push(Value::BorderTopColor(c));
    b.push(Value::BorderRightColor(c));
    b.push(Value::BorderBottomColor(c));
    b.push(Value::BorderLeftColor(c));
}

/// `<table border>`: a missing or unreadable number means 1.
fn border_px(v: &str) -> f32 {
    integer(v).unwrap_or(1.0)
}

fn align(b: &mut BlockBuilder, tag: Atom, v: &str) {
    let is = |k: &str| v.eq_ignore_ascii_case(k);
    match tag {
        a::TABLE | a::IMG | a::IFRAME | a::EMBED | a::OBJECT | a::VIDEO | a::INPUT | a::MARQUEE => {
            match () {
                _ if is("left") => {
                    b.push(Value::Float(Float::Left));
                }
                _ if is("right") => {
                    b.push(Value::Float(Float::Right));
                }
                _ if tag == a::TABLE && is("center") => {
                    b.push(Value::MarginLeft(LengthOrAuto::Auto));
                    b.push(Value::MarginRight(LengthOrAuto::Auto));
                }
                _ if tag == a::TABLE => {}
                _ if is("top") => b.push(Value::VerticalAlign(VerticalAlign::Top)),
                _ if is("middle") || is("center") || is("absmiddle") || is("abscenter") => {
                    b.push(Value::VerticalAlign(VerticalAlign::Middle))
                }
                _ if is("texttop") => b.push(Value::VerticalAlign(VerticalAlign::TextTop)),
                _ if is("absbottom") => b.push(Value::VerticalAlign(VerticalAlign::Bottom)),
                _ if is("bottom") || is("baseline") => {
                    b.push(Value::VerticalAlign(VerticalAlign::Baseline))
                }
                _ => {}
            }
        }
        a::CAPTION if is("bottom") => b.push(Value::CaptionSide(CaptionSide::Bottom)),
        a::HR => {}
        _ => {
            // Divisions and table parts also align their block children.
            let block = !matches!(tag, a::P | a::H1 | a::H2 | a::H3 | a::H4 | a::H5 | a::H6);
            let value = match () {
                _ if is("left") => [TextAlign::Left, TextAlign::LegacyLeft][block as usize],
                _ if is("right") => [TextAlign::Right, TextAlign::LegacyRight][block as usize],
                _ if is("center") || is("middle") => {
                    [TextAlign::Center, TextAlign::LegacyCenter][block as usize]
                }
                _ if is("justify") => TextAlign::Justify,
                _ => return,
            };
            b.push(Value::TextAlign(value));
        }
    }
}

/// The "rules for parsing dimension values": a number and maybe `%`.
fn dimension(s: &str) -> Option<LengthPercentage> {
    let s = s.trim_start().trim_start_matches('+');
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let mut end = digits;
    if s.as_bytes().get(digits) == Some(&b'.') {
        end += 1 + s
            .bytes()
            .skip(digits + 1)
            .take_while(u8::is_ascii_digit)
            .count();
    }
    let v = crate::parse::finite(s.get(..end)?.parse().ok()?);
    Some(if s.as_bytes().get(end) == Some(&b'%') {
        LengthPercentage::Percent(v / 100.0)
    } else {
        LengthPercentage::Px(v)
    })
}

/// The "rules for parsing non-negative integers", as px.
fn integer(s: &str) -> Option<f32> {
    let s = s.trim_start().trim_start_matches('+');
    let end = s.bytes().take_while(u8::is_ascii_digit).count();
    s.get(..end)?.parse().ok().map(crate::parse::finite)
}

/// The "rules for parsing a legacy font size".
fn font_size(s: &str) -> Option<&'static str> {
    let s = s.trim_start();
    let (sign, rest) = match s.as_bytes().first()? {
        b'+' => (1, &s[1..]),
        b'-' => (-1, &s[1..]),
        _ => (0, s),
    };
    let n = integer(rest)?.min(100.0) as i32;
    let n = if sign == 0 { n } else { 3 + sign * n };
    const SIZES: [&str; 7] = [
        "x-small",
        "small",
        "medium",
        "large",
        "x-large",
        "xx-large",
        "xxx-large",
    ];
    SIZES.get(n.clamp(1, 7) as usize - 1).copied()
}

/// The "rules for parsing a legacy color value".
fn legacy_color(s: &str) -> Option<Rgba> {
    let s = s.trim_matches(|c: char| c.is_ascii_whitespace());
    if s.is_empty() || s.eq_ignore_ascii_case("transparent") {
        return None;
    }
    if let Ok((r, g, b)) = cssparser::color::parse_named_color(s) {
        return Some(Rgba::rgb(r, g, b));
    }
    let hex = |b: u8| (b as char).to_digit(16).unwrap_or(0) as u8;
    let bytes = s.as_bytes();
    if let [b'#', r, g, b] = bytes {
        if [r, g, b].iter().all(|c| c.is_ascii_hexdigit()) {
            return Some(Rgba::rgb(hex(*r) * 17, hex(*g) * 17, hex(*b) * 17));
        }
    }
    // Anything else becomes hex digits: strangers turn into zeros, then the
    // string is cut into three equal parts.
    let mut digits: Vec<u8> = Vec::new();
    for c in s.chars().take(128) {
        // Characters beyond the BMP count as two UTF-16 units.
        digits.extend(std::iter::repeat_n(
            if c.is_ascii() { c as u8 } else { b'0' },
            c.len_utf16(),
        ));
    }
    digits.truncate(128);
    if digits.first() == Some(&b'#') {
        digits.remove(0);
    }
    for d in &mut digits {
        if !d.is_ascii_hexdigit() {
            *d = b'0';
        }
    }
    while digits.is_empty() || !digits.len().is_multiple_of(3) {
        digits.push(b'0');
    }
    let mut parts: Vec<&[u8]> = digits.chunks(digits.len() / 3).collect();
    if parts[0].len() > 8 {
        parts.iter_mut().for_each(|p| *p = &p[p.len() - 8..]);
    }
    while parts[0].len() > 2 && parts.iter().all(|p| p[0] == b'0') {
        parts.iter_mut().for_each(|p| *p = &p[1..]);
    }
    let value = |p: &[u8]| {
        p.iter()
            .take(2)
            .fold(0u8, |v, &d| v.wrapping_mul(16) | hex(d))
    };
    Some(Rgba::rgb(value(parts[0]), value(parts[1]), value(parts[2])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreign_object_overflow_cascades() {
        let doc = lean_dom::parse_html(
            b"<svg><foreignObject/><foreignObject overflow='visible'/><foreignObject overflow='visible' style='overflow:hidden'/></svg>",
            None,
        );
        let styles = crate::compute_styles(&doc, &crate::StyleContext::new(100.0, 100.0));
        let overflow: Vec<_> = doc
            .descendants(doc.root())
            .filter(|&n| doc.tag_name(n) == Some("foreignObject"))
            .map(|n| styles.get(n).unwrap().layout.overflow_x)
            .collect();
        assert_eq!(
            overflow,
            [Overflow::Hidden, Overflow::Visible, Overflow::Hidden]
        );
    }

    #[test]
    fn legacy_colors() {
        assert_eq!(legacy_color("#ff6600"), Some(Rgba::rgb(255, 102, 0)));
        assert_eq!(legacy_color("#f60"), Some(Rgba::rgb(255, 102, 0)));
        assert_eq!(legacy_color("ff6600"), Some(Rgba::rgb(255, 102, 0)));
        assert_eq!(legacy_color(" Red "), Some(Rgba::rgb(255, 0, 0)));
        assert_eq!(legacy_color("chucknorris"), Some(Rgba::rgb(0xc0, 0, 0)));
        assert_eq!(legacy_color("#"), Some(Rgba::rgb(0, 0, 0)));
        assert_eq!(legacy_color(""), None);
        assert_eq!(legacy_color("\u{1f600}zz"), Some(Rgba::rgb(0, 0, 0)));
    }

    #[test]
    fn dimensions() {
        assert_eq!(dimension("85%"), Some(LengthPercentage::Percent(0.85)));
        assert_eq!(dimension(" 12.5px"), Some(LengthPercentage::Px(12.5)));
        assert_eq!(dimension("x"), None);
        assert_eq!(font_size("+1"), Some("large"));
        assert_eq!(font_size("-9"), Some("x-small"));
    }
}
