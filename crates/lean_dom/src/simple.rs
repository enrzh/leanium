//! A fast parser for ordinary fragments.
//!
//! Nearly all markup that pages pass to `innerHTML` is well nested: every end
//! tag closes the current element, give or take a `</li>` or `</p>` that may
//! be left out. For such markup the parsing algorithm of the HTML standard
//! needs none of its lists, only the open elements and a few facts about them
//! that are known without a search ([`Open::flags`]). This module covers that
//! subset in one pass, without tokens in between, and writes to the document
//! directly.
//!
//! It never guesses: where the standard would do anything that is not covered
//! here, [`parse`] gives up and frees what it made since the last point at
//! which no element was open. There the full parser is in the state in which it
//! starts, so the caller runs `html5ever` on the markup from that point on. So
//! the result is always that of the full parser, which `tests/simple.rs` checks
//! with random markup.
//!
//! Covered: flow and phrasing content, formatting elements that are closed in
//! order, lists, tables without captions and column groups, forms, `<select>`,
//! elements with text content only, SVG without HTML inside, comments and
//! character references.

use html5ever::data::NAMED_ENTITIES;

use crate::atom::{atoms, Atom};
use crate::document::{Document, Namespace, NodeId, QuirksMode};
use crate::parse::ParseLimits;

/// The most open elements. Each costs the full parser a step per tag.
const MAX_OPEN: usize = 400;
/// The most attributes of a tag; duplicates are found by comparing all.
const MAX_ATTRIBUTES: usize = 32;
/// The longest name that is lowercased or looked up here.
const MAX_NAME: usize = 64;

/// What a start tag does, by element name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Nothing special.
    Ordinary,
    /// Closes an open `<p>`.
    Block,
    /// `<ul>`, `<ol>`, `<menu>`: a block that starts a new list.
    List,
    /// `<dl>`
    Definitions,
    Paragraph,
    Heading,
    /// A line feed after the tag is dropped.
    Pre,
    Form,
    Item,
    /// `<dt>`, `<dd>`
    Definition,
    Button,
    Anchor,
    Formatting,
    Table,
    /// `<tbody>`, `<thead>`, `<tfoot>`
    Section,
    Row,
    Cell,
    /// Has no contents.
    Void,
    /// The same, and may stand before the first tag that says what a
    /// `<template>` is for.
    HeadVoid,
    Rule,
    Input,
    /// Text in which character references count.
    Textarea,
    Title,
    /// Text in which they do not.
    RawText,
    Frame,
    Script,
    Select,
    Choice,
    ChoiceGroup,
    Svg,
    /// Not covered.
    Odd,
}

fn kind_of(tag: Atom) -> Kind {
    use atoms::*;
    match tag {
        ADDRESS | ARTICLE | ASIDE | BLOCKQUOTE | CENTER | DETAILS | DIALOG | DIR | DIV | FIELDSET
        | FIGCAPTION | FIGURE | FOOTER | HEADER | HGROUP | MAIN | NAV | SEARCH | SECTION
        | SUMMARY => Kind::Block,
        UL | OL | MENU => Kind::List,
        DL => Kind::Definitions,
        P => Kind::Paragraph,
        H1 | H2 | H3 | H4 | H5 | H6 => Kind::Heading,
        PRE | LISTING => Kind::Pre,
        FORM => Kind::Form,
        LI => Kind::Item,
        DD | DT => Kind::Definition,
        BUTTON => Kind::Button,
        A => Kind::Anchor,
        B | BIG | CODE | EM | FONT | I | S | SMALL | STRIKE | STRONG | TT | U => Kind::Formatting,
        TABLE => Kind::Table,
        TBODY | THEAD | TFOOT => Kind::Section,
        TR => Kind::Row,
        TD | TH => Kind::Cell,
        AREA | BR | EMBED | IMG | KEYGEN | WBR | PARAM | SOURCE | TRACK => Kind::Void,
        BASE | BASEFONT | BGSOUND | LINK | META => Kind::HeadVoid,
        HR => Kind::Rule,
        INPUT => Kind::Input,
        TEXTAREA => Kind::Textarea,
        TITLE => Kind::Title,
        STYLE => Kind::RawText,
        IFRAME => Kind::Frame,
        SCRIPT => Kind::Script,
        SELECT => Kind::Select,
        OPTION => Kind::Choice,
        OPTGROUP => Kind::ChoiceGroup,
        SVG => Kind::Svg,
        HTML | HEAD | BODY | FRAMESET | FRAME | CAPTION | COLGROUP | COL | PLAINTEXT | IMAGE
        | NOBR | APPLET | MARQUEE | OBJECT | TEMPLATE | NOFRAMES | NOSCRIPT | NOEMBED | XMP
        | MATH | RB | RTC | RP | RT => Kind::Odd,
        _ => Kind::Ordinary,
    }
}

/// Whether a start tag inside `<svg>` is an ordinary SVG element: not one that
/// ends the SVG, may contain HTML or runs.
fn is_plain_in_svg(tag: Atom) -> bool {
    use atoms::*;
    !matches!(
        tag,
        B | BIG
            | BLOCKQUOTE
            | BODY
            | BR
            | CENTER
            | CODE
            | DD
            | DIV
            | DL
            | DT
            | EM
            | EMBED
            | H1
            | H2
            | H3
            | H4
            | H5
            | H6
            | HEAD
            | HR
            | I
            | IMG
            | LI
            | LISTING
            | MENU
            | META
            | NOBR
            | OL
            | P
            | PRE
            | RUBY
            | S
            | SMALL
            | SPAN
            | STRONG
            | STRIKE
            | SUB
            | SUP
            | TABLE
            | TT
            | U
            | UL
            | VAR
            | FONT
            | FOREIGN_OBJECT
            | DESC
            | TITLE
            | SCRIPT
    )
}

/// Names that SVG spells with capitals, as the standard lists them.
const SVG_TAGS: &[&str] = &[
    "altGlyph", "altGlyphDef", "altGlyphItem", "animateColor", "animateMotion", "animateTransform",
    "clipPath", "feBlend", "feColorMatrix", "feComponentTransfer", "feComposite",
    "feConvolveMatrix", "feDiffuseLighting", "feDisplacementMap", "feDistantLight", "feDropShadow",
    "feFlood", "feFuncA", "feFuncB", "feFuncG", "feFuncR", "feGaussianBlur", "feImage", "feMerge",
    "feMergeNode", "feMorphology", "feOffset", "fePointLight", "feSpecularLighting", "feSpotLight",
    "feTile", "feTurbulence", "foreignObject", "glyphRef", "linearGradient", "radialGradient",
    "textPath",
];

const SVG_ATTRIBUTES: &[&str] = &[
    "attributeName", "attributeType", "baseFrequency", "baseProfile", "calcMode", "clipPathUnits",
    "diffuseConstant", "edgeMode", "filterUnits", "glyphRef", "gradientTransform", "gradientUnits",
    "kernelMatrix", "kernelUnitLength", "keyPoints", "keySplines", "keyTimes", "lengthAdjust",
    "limitingConeAngle", "markerHeight", "markerUnits", "markerWidth", "maskContentUnits",
    "maskUnits", "numOctaves", "pathLength", "patternContentUnits", "patternTransform",
    "patternUnits", "pointsAtX", "pointsAtY", "pointsAtZ", "preserveAlpha", "preserveAspectRatio",
    "primitiveUnits", "refX", "refY", "repeatCount", "repeatDur", "requiredExtensions",
    "requiredFeatures", "specularConstant", "specularExponent", "spreadMethod", "startOffset",
    "stdDeviation", "stitchTiles", "surfaceScale", "systemLanguage", "tableValues", "targetX",
    "targetY", "textLength", "viewBox", "viewTarget", "xChannelSelector", "yChannelSelector",
    "zoomAndPan",
];

/// `name` with the capitals it has in `list`.
fn respell<'a>(list: &[&'static str], name: &'a str) -> &'a str {
    let same = |s: &&&str| s.len() == name.len() && s.eq_ignore_ascii_case(name);
    list.iter().find(same).copied().unwrap_or(name)
}

/// The namespace and local name of an attribute in foreign content.
fn split_foreign(name: &str) -> (Namespace, &str) {
    match name {
        "xlink:actuate" | "xlink:arcrole" | "xlink:href" | "xlink:role" | "xlink:show"
        | "xlink:title" | "xlink:type" => (Namespace::XLink, &name[6..]),
        "xml:lang" | "xml:space" => (Namespace::Xml, &name[4..]),
        "xmlns" => (Namespace::XmlNs, name),
        "xmlns:xlink" => (Namespace::XmlNs, "xlink"),
        _ => (Namespace::None, name),
    }
}

/// What may stand in an element: the insertion modes that are covered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// "in body" and "in cell"
    Body,
    Table,
    Section,
    Row,
    /// "in template", until a tag decides about the mode.
    Template,
    Svg,
}

// Whether there is an open element of a kind that a tag may close, without one
// in between that keeps it from being found.
const P_OPEN: u8 = 1;
const BUTTON_OPEN: u8 = 2;
const SELECT_OPEN: u8 = 4;
const A_OPEN: u8 = 8;
const LI_OPEN: u8 = 16;
const DD_OPEN: u8 = 32;

/// An open element.
#[derive(Clone, Copy)]
struct Open {
    /// `None` for the root, whose children are the result.
    node: Option<NodeId>,
    tag: Atom,
    kind: Kind,
    mode: Mode,
    flags: u8,
    /// Open formatting elements.
    formatting: u16,
}

struct Attribute {
    namespace: Namespace,
    /// The name before it is taken apart.
    whole: Atom,
    name: Atom,
    start: usize,
    end: usize,
    /// Whether the value is in `scratch` instead of the source.
    decoded: bool,
}

/// The markup is not covered.
struct GiveUp;

type Covered<T = ()> = Result<T, GiveUp>;

struct Parser<'d, 'h> {
    doc: &'d mut Document,
    html: &'h str,
    at: usize,
    stack: Vec<Open>,
    top: Vec<NodeId>,
    attributes: Vec<Attribute>,
    scratch: String,
    context: NodeId,
    form_open: bool,
    max_open: usize,
    nodes: usize,
    max_nodes: usize,
    /// No less than what the full parser would count.
    work: u64,
    budget: u64,
    start_mode: Mode,
    /// The number of nodes in `top` and the position when the state was last
    /// that of the start.
    safe: (usize, usize),
}

/// What [`parse`] did.
#[derive(Default)]
pub(crate) struct Parsed {
    /// The new top-level nodes, detached.
    pub nodes: Vec<NodeId>,
    /// How much of the markup they stand for: all of it, or up to a point from
    /// which it is as if the rest were a fragment of its own.
    pub read: usize,
    /// How many nodes were made, including those freed again.
    pub made: usize,
    pub work: u64,
}

/// Parses `html`, or the beginning of it, in the context of a live HTML
/// element.
pub(crate) fn parse(
    doc: &mut Document,
    context: NodeId,
    html: &str,
    limits: &ParseLimits,
    budget: u64,
) -> Parsed {
    let mode = match doc.tag(context) {
        Some(atoms::TABLE) => Mode::Table,
        Some(atoms::TBODY | atoms::THEAD | atoms::TFOOT) => Mode::Section,
        Some(atoms::TR) => Mode::Row,
        Some(atoms::TEMPLATE) => Mode::Template,
        Some(atoms::BODY | atoms::OBJECT) => Mode::Body,
        tag => match tag.map_or(Kind::Odd, kind_of) {
            Kind::Odd | Kind::Textarea | Kind::Title | Kind::RawText | Kind::Frame
            | Kind::Script | Kind::Select => return Parsed::default(),
            _ => Mode::Body,
        },
    };
    let within = |limit: usize, n: usize| limit == 0 || n <= limit;
    if !within(limits.max_bytes, html.len())
        || !within(limits.max_attribute_bytes, html.len().saturating_mul(2))
        || !within(limits.max_attributes, MAX_ATTRIBUTES)
        || limits.deadline.is_some()
        || html.bytes().fold(false, |odd, b| odd | (b == 0) | (b == b'\r'))
    {
        return Parsed::default();
    }
    let or_unlimited = |n: usize| if n == 0 { usize::MAX } else { n };
    let mut stack = Vec::with_capacity(16);
    stack.push(Open {
        node: None,
        tag: Atom::EMPTY,
        kind: Kind::Odd,
        mode,
        flags: 0,
        formatting: 0,
    });
    let mut parser = Parser {
        doc,
        html,
        at: 0,
        stack,
        top: Vec::new(),
        attributes: Vec::new(),
        scratch: String::new(),
        context,
        form_open: false,
        max_open: or_unlimited(limits.max_depth).min(MAX_OPEN),
        // The full parser makes a root element as well.
        nodes: 1,
        max_nodes: or_unlimited(limits.max_nodes),
        work: 0,
        budget,
        start_mode: mode,
        safe: (0, 0),
    };
    let done = parser.run().is_ok();
    let over = parser.is_over();
    let (mut top, made, work) = (parser.top, parser.nodes - 1, parser.work);
    if over {
        // Where exactly the limits cut is for the full parser to say.
        parser.safe = (0, 0);
    } else if done {
        return Parsed {
            nodes: top,
            read: html.len(),
            made,
            work,
        };
    }
    let (kept, read) = parser.safe;
    for &n in top[kept..].iter().rev() {
        // Cannot fail: these are live and not the document.
        let _ = doc.remove(n);
    }
    top.truncate(kept);
    Parsed {
        nodes: top,
        read,
        made,
        work,
    }
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\n' | b'\t' | 0x0C)
}

/// The index of the first byte that is `a` or `b`, or the length.
#[inline]
fn find_either(bytes: &[u8], a: u8, b: u8) -> usize {
    const LOW: u64 = u64::from_le_bytes([1; 8]);
    const HIGH: u64 = u64::from_le_bytes([0x80; 8]);
    let (many_a, many_b) = (LOW * u64::from(a), LOW * u64::from(b));
    let mut chunks = bytes.chunks_exact(8);
    let mut i = 0;
    for chunk in &mut chunks {
        let word = u64::from_le_bytes(chunk.try_into().unwrap_or([0; 8]));
        let (x, y) = (word ^ many_a, word ^ many_b);
        // The lowest high bit marks the first zero byte.
        let zero = (x.wrapping_sub(LOW) & !x | y.wrapping_sub(LOW) & !y) & HIGH;
        if zero != 0 {
            return i + zero.trailing_zeros() as usize / 8;
        }
        i += 8;
    }
    let rest = chunks.remainder();
    i + rest.iter().position(|&c| c == a || c == b).unwrap_or(rest.len())
}

/// Appends `text` to `out` with its character references replaced.
fn decode(text: &str, in_attribute: bool, out: &mut String) -> Covered {
    let mut rest = text;
    loop {
        let plain = find_either(rest.as_bytes(), b'&', b'&');
        out.push_str(&rest[..plain]);
        let Some(after) = rest.get(plain + 1..) else {
            return Ok(());
        };
        let bytes = after.as_bytes();
        let used = match bytes.first() {
            Some(b'#') => {
                let (hex, digits) = match bytes.get(1) {
                    Some(b'x' | b'X') => (true, 2),
                    _ => (false, 1),
                };
                let is_digit = |b: &u8| if hex { b.is_ascii_hexdigit() } else { b.is_ascii_digit() };
                let n = bytes[digits..].iter().take(8).take_while(|b| is_digit(b)).count();
                let end = digits + n;
                if n == 0 || bytes.get(end) != Some(&b';') {
                    return Err(GiveUp);
                }
                let radix = if hex { 16 } else { 10 };
                let code = u32::from_str_radix(&after[digits..end], radix).map_err(|_| GiveUp)?;
                if code == 0 || (0x80..0xA0).contains(&code) {
                    return Err(GiveUp);
                }
                out.push(char::from_u32(code).ok_or(GiveUp)?);
                end + 1
            }
            Some(b) if b.is_ascii_alphanumeric() => {
                let n = bytes.iter().take(MAX_NAME).take_while(|b| b.is_ascii_alphanumeric()).count();
                match bytes.get(n) {
                    Some(b';') => {
                        match &after[..=n] {
                            "amp;" => out.push('&'),
                            "lt;" => out.push('<'),
                            "gt;" => out.push('>'),
                            "quot;" => out.push('"'),
                            "nbsp;" => out.push('\u{A0}'),
                            name => {
                                let &(a, b) = NAMED_ENTITIES.get(name).ok_or(GiveUp)?;
                                if a == 0 {
                                    return Err(GiveUp);
                                }
                                out.push(char::from_u32(a).ok_or(GiveUp)?);
                                if b != 0 {
                                    out.push(char::from_u32(b).ok_or(GiveUp)?);
                                }
                            }
                        }
                        n + 1
                    }
                    // `?a=1&copy=2`: no reference, whatever the name.
                    Some(b'=') if in_attribute => {
                        out.push('&');
                        0
                    }
                    _ => return Err(GiveUp),
                }
            }
            _ => {
                out.push('&');
                0
            }
        };
        rest = &after[used..];
    }
}

impl Parser<'_, '_> {
    /// Whether the parse reaches a limit. Once it does, that stays so.
    fn is_over(&self) -> bool {
        self.nodes > self.max_nodes || self.work > self.budget
    }

    fn run(&mut self) -> Covered {
        while self.at < self.html.len() {
            if self.is_over() {
                return Err(GiveUp);
            }
            // Text could still grow if what follows is left out.
            if self.stack.len() == 1
                && self.stack[0].mode == self.start_mode
                && !self.top.last().is_some_and(|&n| self.doc.is_text(n))
            {
                self.safe = (self.top.len(), self.at);
            }
            let rest = &self.html.as_bytes()[self.at..];
            if rest[0] != b'<' {
                self.text()?;
                continue;
            }
            match rest.get(1) {
                Some(b'/') => self.end_tag()?,
                Some(b'!') => self.comment()?,
                Some(b) if b.is_ascii_alphabetic() => self.start_tag()?,
                _ => return Err(GiveUp),
            }
        }
        Ok(())
    }

    fn current(&self) -> Open {
        // The root is never popped.
        self.stack[self.stack.len() - 1]
    }

    fn pop(&mut self) {
        self.stack.pop();
    }

    /// Accounts for a new node, in excess of what the full parser would.
    fn count(&mut self) {
        self.nodes += 1;
        self.work += 512 + 16 * self.stack.len() as u64;
    }

    fn add_text(&mut self, decoded: bool, start: usize, end: usize) {
        let parent = self.current().node;
        let text = if decoded { &self.scratch[start..end] } else { &self.html[start..end] };
        let node = self.doc.append_new_text(parent, text);
        if parent.is_none() {
            self.top.push(node);
        }
        self.count();
    }

    /// Text up to the next tag.
    fn text(&mut self) -> Covered {
        let bytes = &self.html.as_bytes()[self.at..];
        let mut n = find_either(bytes, b'<', b'&');
        let start = self.at;
        let decoded = bytes.get(n) == Some(&b'&');
        if decoded {
            n += find_either(&bytes[n..], b'<', b'<');
        }
        self.at += n;
        let (mut from, mut to) = (start, self.at);
        if decoded {
            self.scratch.clear();
            decode(&self.html[from..to], false, &mut self.scratch)?;
            (from, to) = (0, self.scratch.len());
        }
        let open = self.current();
        if matches!(open.mode, Mode::Table | Mode::Section | Mode::Row) {
            let text = if decoded { &self.scratch[..] } else { &self.html[from..to] };
            if !text.bytes().all(is_space) {
                return Err(GiveUp);
            }
        }
        // Each line is a token, for which the full parser may look for the
        // last formatting element.
        let per_byte = if open.formatting > 0 { 8 + self.stack.len() } else { 8 };
        self.work += (n * per_byte) as u64;
        self.add_text(decoded, from, to);
        Ok(())
    }

    fn comment(&mut self) -> Covered {
        let rest = self.html[self.at..].strip_prefix("<!--").ok_or(GiveUp)?;
        let end = rest.find("-->").ok_or(GiveUp)?;
        let text = &rest[..end];
        if text.starts_with('>') || text.starts_with("->") || text.contains("--!") {
            return Err(GiveUp);
        }
        self.at += 4 + end + 3;
        let parent = self.current().node;
        let node = self.doc.append_new_comment(parent, text);
        if parent.is_none() {
            self.top.push(node);
        }
        self.count();
        Ok(())
    }

    /// The end of the tag name that starts at `from`.
    fn name_end(&self, from: usize) -> Covered<usize> {
        let ends = |b: &u8| matches!(b, b'>' | b'/') || is_space(*b);
        let n = self.html.as_bytes()[from..].iter().position(ends).ok_or(GiveUp)?;
        Ok(from + n)
    }

    /// Calls `f` with the lowercase form of a name.
    fn lowercase<R>(name: &str, f: impl FnOnce(&str) -> R) -> Covered<R> {
        if !name.bytes().any(|b| b.is_ascii_uppercase()) {
            return Ok(f(name));
        }
        let mut buffer = [0; MAX_NAME];
        let buffer = buffer.get_mut(..name.len()).ok_or(GiveUp)?;
        buffer.copy_from_slice(name.as_bytes());
        buffer.make_ascii_lowercase();
        std::str::from_utf8(buffer).map(f).map_err(|_| GiveUp)
    }

    fn end_tag(&mut self) -> Covered {
        let from = self.at + 2;
        let end = self.name_end(from)?;
        // Attributes of end tags do not matter, but may contain a `>`.
        if self.html.as_bytes()[end] != b'>' || self.stack.len() == 1 {
            return Err(GiveUp);
        }
        let name = &self.html[from..end];
        self.at = end + 1;
        self.work += 128 + 8 * self.stack.len() as u64;
        let open = self.current();
        let is_current = name == self.doc.atom_str(open.tag);
        if is_current || name.eq_ignore_ascii_case(self.doc.atom_str(open.tag)) {
            self.close();
            return Ok(());
        }
        if open.mode == Mode::Svg && open.kind == Kind::Svg {
            return Err(GiveUp);
        }
        // The end tag of an element whose last child's may be left out.
        let tag = Self::lowercase(name, |n| self.doc.peek_atom(n))?.ok_or(GiveUp)?;
        match kind_of(tag) {
            Kind::Block | Kind::List | Kind::Definitions | Kind::Pre | Kind::Form | Kind::Item
            | Kind::Definition | Kind::Button | Kind::Cell | Kind::Select => {
                while matches!(
                    self.current().kind,
                    Kind::Paragraph | Kind::Item | Kind::Definition | Kind::Choice | Kind::ChoiceGroup
                ) && self.current().tag != tag
                {
                    self.pop();
                }
            }
            Kind::Table if self.current().kind == Kind::Section => self.pop(),
            _ => return Err(GiveUp),
        }
        if self.current().tag != tag {
            return Err(GiveUp);
        }
        self.close();
        Ok(())
    }

    /// Closes the current element for its end tag.
    fn close(&mut self) {
        if self.current().kind == Kind::Form {
            self.form_open = false;
        }
        self.pop();
    }

    /// Closes an open `<p>`, as most blocks do.
    fn close_paragraph(&mut self) -> Covered {
        let open = self.current();
        if open.flags & P_OPEN != 0 {
            if open.kind != Kind::Paragraph {
                return Err(GiveUp);
            }
            self.pop();
        }
        Ok(())
    }

    fn start_tag(&mut self) -> Covered {
        let from = self.at + 1;
        let end = self.name_end(from)?;
        let name = &self.html[from..end];
        if self.current().mode == Mode::Svg {
            return self.svg_tag(name, end);
        }
        let tag = Self::lowercase(name, |n| self.doc.intern(n))?;
        if tag == Atom::EMPTY {
            return Err(GiveUp);
        }
        let mut kind = kind_of(tag);
        // Filled when an option ends.
        if kind == Kind::Ordinary && self.doc.atom_str(tag) == "selectedcontent" {
            kind = Kind::Odd;
        }
        self.place(kind)?;
        let self_closing = self.attributes(end, false)?;

        let is_svg = kind == Kind::Svg;
        let node = self.element(if is_svg { Namespace::Svg } else { Namespace::Html }, tag);
        let parent = self.current();
        let mut open = Open {
            node: Some(node),
            tag,
            kind,
            mode: Mode::Body,
            flags: parent.flags,
            formatting: parent.formatting,
        };
        const SCOPED: u8 = P_OPEN | BUTTON_OPEN | SELECT_OPEN;
        const LISTS: u8 = LI_OPEN | DD_OPEN;
        match kind {
            Kind::Void | Kind::HeadVoid | Kind::Rule | Kind::Input => return Ok(()),
            Kind::Textarea | Kind::Title | Kind::RawText | Kind::Frame | Kind::Script => {
                self.stack.push(open);
                self.raw_text(name, kind)?;
                self.pop();
                return Ok(());
            }
            Kind::Svg if self_closing => return Ok(()),
            Kind::Svg => open.mode = Mode::Svg,
            Kind::Paragraph => open.flags |= P_OPEN,
            Kind::List | Kind::Definitions => open.flags &= !LISTS,
            Kind::Item => open.flags |= LI_OPEN,
            Kind::Definition => open.flags |= DD_OPEN,
            Kind::Button => open.flags = open.flags & !P_OPEN | BUTTON_OPEN,
            Kind::Select => open.flags = open.flags & !(SCOPED | LISTS) | SELECT_OPEN,
            Kind::Table => {
                open.mode = Mode::Table;
                open.flags &= !(SCOPED | LISTS);
            }
            Kind::Section => open.mode = Mode::Section,
            Kind::Row => open.mode = Mode::Row,
            Kind::Cell => open.flags &= !(SCOPED | LISTS | A_OPEN),
            Kind::Anchor | Kind::Formatting => {
                if kind == Kind::Anchor {
                    open.flags |= A_OPEN;
                }
                // The full parser compares it with all others that are open.
                let n = self.attributes.len() as u64;
                self.work += u64::from(open.formatting) * (4 + 48 * n + 16 * MAX_ATTRIBUTES as u64);
                open.formatting += 1;
            }
            Kind::Form => self.form_open = true,
            Kind::Pre => {
                // The line feed may also be written as a reference.
                if matches!(self.html.as_bytes().get(self.at), Some(b'\n' | b'&')) {
                    return Err(GiveUp);
                }
            }
            _ => {}
        }
        self.push(open)
    }

    fn push(&mut self, open: Open) -> Covered {
        self.stack.push(open);
        if self.stack.len() > self.max_open {
            return Err(GiveUp);
        }
        Ok(())
    }

    /// Closes what a start tag closes, so that the element can be appended to
    /// the current one.
    fn place(&mut self, kind: Kind) -> Covered {
        let open = self.current();
        let mut mode = open.mode;
        if mode == Mode::Template {
            // The first tag decides, except for those that belong anywhere.
            mode = match kind {
                Kind::HeadVoid | Kind::RawText | Kind::Script | Kind::Title => Mode::Template,
                Kind::Section => Mode::Table,
                Kind::Row => Mode::Section,
                Kind::Cell => Mode::Row,
                _ => Mode::Body,
            };
            self.stack[0].mode = mode;
        }
        match (mode, kind) {
            (Mode::Table, Kind::Section) | (Mode::Section, Kind::Row) | (Mode::Row, Kind::Cell) => {
                return Ok(())
            }
            (Mode::Table, Kind::Row) => {
                self.attributes.clear();
                let node = self.element(Namespace::Html, atoms::TBODY);
                return self.push(Open {
                    node: Some(node),
                    tag: atoms::TBODY,
                    kind: Kind::Section,
                    mode: Mode::Section,
                    ..self.current()
                });
            }
            (Mode::Body | Mode::Template, _) => {}
            _ => return Err(GiveUp),
        }
        let has = |flag: u8| open.flags & flag != 0;
        match kind {
            Kind::Odd | Kind::Section | Kind::Row | Kind::Cell => return Err(GiveUp),
            Kind::Block | Kind::List | Kind::Definitions | Kind::Paragraph | Kind::Pre => {
                self.close_paragraph()?
            }
            Kind::Heading => {
                self.close_paragraph()?;
                if self.current().kind == Kind::Heading {
                    return Err(GiveUp);
                }
            }
            Kind::Form => {
                let doc = &*self.doc;
                let is_form = |n: NodeId| doc.is_html_element(n) && doc.tag(n) == Some(atoms::FORM);
                if self.form_open
                    || is_form(self.context)
                    || doc.ancestors(self.context).any(is_form)
                {
                    return Err(GiveUp);
                }
                self.close_paragraph()?;
            }
            Kind::Item | Kind::Definition => {
                let flag = if kind == Kind::Item { LI_OPEN } else { DD_OPEN };
                if has(flag) {
                    if open.kind != kind {
                        return Err(GiveUp);
                    }
                    self.pop();
                }
                self.close_paragraph()?;
            }
            Kind::Button if has(BUTTON_OPEN) => return Err(GiveUp),
            Kind::Anchor if has(A_OPEN) => return Err(GiveUp),
            Kind::Select | Kind::Rule | Kind::Input if has(SELECT_OPEN) => return Err(GiveUp),
            Kind::Rule => self.close_paragraph()?,
            Kind::Table => {
                if self.doc.quirks_mode() != QuirksMode::Quirks {
                    self.close_paragraph()?;
                }
            }
            Kind::Choice | Kind::ChoiceGroup => {
                if open.kind == Kind::Choice {
                    self.pop();
                }
                if has(SELECT_OPEN) {
                    if kind == Kind::ChoiceGroup && self.current().kind == Kind::ChoiceGroup {
                        self.pop();
                    }
                    match self.current().kind {
                        Kind::Paragraph | Kind::Item | Kind::Definition | Kind::Choice => {
                            return Err(GiveUp)
                        }
                        Kind::ChoiceGroup if kind == Kind::ChoiceGroup => return Err(GiveUp),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Creates an element with `attributes` in the current one.
    fn element(&mut self, namespace: Namespace, tag: Atom) -> NodeId {
        let parent = self.current().node;
        let node = self.doc.append_new_element(parent, namespace, tag);
        if parent.is_none() {
            self.top.push(node);
        }
        if !self.attributes.is_empty() {
            let (html, scratch) = (self.html, &self.scratch[..]);
            let attributes = self.attributes.iter().map(|a| {
                let from = if a.decoded { scratch } else { html };
                (a.namespace, a.name, &from[a.start..a.end])
            });
            let class_work = self.doc.class_work;
            self.doc.init_attrs(node, attributes, |_, name| name);
            self.work += self.doc.class_work - class_work;
        }
        self.count();
        node
    }

    /// A start tag inside `<svg>`.
    fn svg_tag(&mut self, name: &str, end: usize) -> Covered {
        let tag = Self::lowercase(name, |n| self.doc.intern(respell(SVG_TAGS, n)))?;
        if tag == Atom::EMPTY || !is_plain_in_svg(tag) {
            return Err(GiveUp);
        }
        let self_closing = self.attributes(end, true)?;
        let node = self.element(Namespace::Svg, tag);
        if self_closing {
            return Ok(());
        }
        self.push(Open {
            node: Some(node),
            tag,
            kind: Kind::Svg,
            ..self.current()
        })
    }

    /// Reads attributes from `i` on and moves past the tag. Returns whether it
    /// ends with `/>`.
    fn attributes(&mut self, mut i: usize, in_svg: bool) -> Covered<bool> {
        self.attributes.clear();
        let bytes = self.html.as_bytes();
        if bytes[i] == b'>' {
            self.at = i + 1;
            return Ok(false);
        }
        self.scratch.clear();
        let in_svg = in_svg || bytes[self.at + 1..i].eq_ignore_ascii_case(b"svg");
        let byte = |i: usize| bytes.get(i).copied().ok_or(GiveUp);
        loop {
            match byte(i)? {
                b'>' => {
                    self.at = i + 1;
                    return Ok(false);
                }
                b'/' if byte(i + 1)? == b'>' => {
                    self.at = i + 2;
                    return Ok(true);
                }
                b'/' => i += 1,
                b if is_space(b) => i += 1,
                b'=' => return Err(GiveUp),
                _ => {
                    let start = i;
                    while !matches!(byte(i)?, b'=' | b'>' | b'/') && !is_space(bytes[i]) {
                        i += 1;
                    }
                    let name = &self.html[start..i];
                    while is_space(byte(i)?) {
                        i += 1;
                    }
                    let (mut from, mut to) = (i, i);
                    if bytes[i] == b'=' {
                        i += 1;
                        while is_space(byte(i)?) {
                            i += 1;
                        }
                        match bytes[i] {
                            b'>' => return Err(GiveUp),
                            quote @ (b'"' | b'\'') => {
                                from = i + 1;
                                to = from + find_either(&bytes[from..], quote, quote);
                                // At the end of the input if there is no quote.
                                byte(to)?;
                                i = to + 1;
                            }
                            _ => {
                                from = i;
                                while byte(i)? != b'>' && !is_space(bytes[i]) {
                                    i += 1;
                                }
                                to = i;
                            }
                        }
                    }
                    self.attribute(name, from, to, in_svg)?;
                }
            }
        }
    }

    fn attribute(&mut self, name: &str, start: usize, end: usize, in_svg: bool) -> Covered {
        let whole = Self::lowercase(name, |n| self.doc.intern(n))?;
        if whole == Atom::EMPTY || self.attributes.len() == MAX_ATTRIBUTES {
            return Err(GiveUp);
        }
        self.work += 64 + (name.len() + end - start) as u64;
        if self.attributes.iter().any(|a| a.whole == whole) {
            return Ok(());
        }
        let (mut namespace, mut local) = (Namespace::None, whole);
        if in_svg {
            (namespace, local) = Self::lowercase(name, |n| {
                let (ns, n) = split_foreign(respell(SVG_ATTRIBUTES, n));
                (ns, self.doc.intern(n))
            })?;
        }
        let (mut start, mut end) = (start, end);
        let value = &self.html[start..end];
        let decoded = find_either(value.as_bytes(), b'&', b'&') < value.len();
        if decoded {
            start = self.scratch.len();
            decode(value, true, &mut self.scratch)?;
            end = self.scratch.len();
        }
        self.attributes.push(Attribute {
            namespace,
            whole,
            name: local,
            start,
            end,
            decoded,
        });
        Ok(())
    }

    /// The contents and end tag of an element that contains only text.
    fn raw_text(&mut self, name: &str, kind: Kind) -> Covered {
        let from = self.at;
        let rest = &self.html[from..];
        let mut n = 0;
        let after = loop {
            n += rest[n..].find("</").ok_or(GiveUp)?;
            let tail = &rest.as_bytes()[n + 2..];
            if tail.get(..name.len()).is_some_and(|t| t.eq_ignore_ascii_case(name.as_bytes())) {
                match tail.get(name.len()) {
                    Some(b'>') => break n + 2 + name.len() + 1,
                    Some(&b) if b == b'/' || is_space(b) => return Err(GiveUp),
                    _ => {}
                }
            }
            n += 2;
        };
        self.at += after;
        self.work += 16 * after as u64;
        let mut text = &rest[..n];
        let mut start = from;
        if kind == Kind::Script && text.contains("<!--") {
            return Err(GiveUp);
        }
        if kind == Kind::Textarea {
            if text.starts_with('&') {
                return Err(GiveUp);
            }
            if let Some(t) = text.strip_prefix('\n') {
                (text, start) = (t, from + 1);
            }
        }
        let decoded = matches!(kind, Kind::Textarea | Kind::Title) && text.contains('&');
        let mut end = start + text.len();
        if decoded {
            self.scratch.clear();
            decode(text, false, &mut self.scratch)?;
            (start, end) = (0, self.scratch.len());
        }
        if end > start {
            self.add_text(decoded, start, end);
        }
        Ok(())
    }
}
