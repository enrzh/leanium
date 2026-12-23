//! The XML parser, for XHTML and SVG documents and for `DOMParser`.
//!
//! It checks well-formedness and namespaces, does not validate, and never
//! loads anything: of a DTD it reads the internal subset, for entities and
//! default attributes. All that these add to the document counts against one
//! budget, so nested entities cannot blow it up. Nothing here recurses with
//! the input: entities, elements and parameter entities have stacks.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::rc::Rc;
use std::time::Instant;

use encoding_rs::{Encoding, UTF_16BE, UTF_16LE, UTF_8};
use html5ever::data::NAMED_ENTITIES;
use memchr::{memchr, memchr3};

use crate::atom::atoms;
use crate::document::{Doctype, Document, Namespace, NodeId, QuirksMode};
use crate::parse::{floor_char_boundary, LimitHit, ParseLimits, ParseOptions, ParseReport};

/// Text that entities and default attributes may add: this much, and this many
/// times the size of the document.
const EXPANSION: usize = 2 << 20;
const EXPANSION_PER_BYTE: usize = 4;
/// What a reference costs on top of its text.
const REFERENCE: usize = 16;

/// Why a document is not well-formed, and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XmlError {
    /// What is wrong.
    pub message: String,
    /// The line, from 1. In an entity, that of the reference to it.
    pub line: usize,
    /// The character in the line, from 1.
    pub column: usize,
}

impl fmt::Display for XmlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "error on line {} at column {}: {}", self.line, self.column, self.message)
    }
}

impl std::error::Error for XmlError {}

/// The result of [`parse_xml`].
#[derive(Debug)]
pub struct XmlDocument {
    /// The document, or what came before the error or limit.
    /// [`Document::parse_report`] tells about limits.
    pub document: Document,
    /// Set if the input is not well-formed.
    pub error: Option<XmlError>,
}

/// The types that `DOMParser` takes, and in which documents come.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DocumentType {
    /// `text/html`
    Html,
    /// `text/xml`
    TextXml,
    /// `application/xml`, also for other types that end in `+xml`.
    Xml,
    /// `application/xhtml+xml`
    Xhtml,
    /// `image/svg+xml`
    Svg,
}

impl DocumentType {
    /// The type for a MIME type, whose parameters are ignored. `None` if it is
    /// neither HTML nor XML. `DOMParser` takes only the exact names, which are
    /// those for which [`DocumentType::mime`] gives the same back.
    pub fn from_mime(mime: &str) -> Option<DocumentType> {
        let essence = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        Some(match &essence[..] {
            "text/html" => DocumentType::Html,
            "text/xml" => DocumentType::TextXml,
            "application/xml" => DocumentType::Xml,
            "application/xhtml+xml" => DocumentType::Xhtml,
            "image/svg+xml" => DocumentType::Svg,
            other if other.ends_with("+xml") && other.contains('/') => DocumentType::Xml,
            _ => return None,
        })
    }

    /// `document.contentType`
    pub fn mime(self) -> &'static str {
        match self {
            DocumentType::Html => "text/html",
            DocumentType::TextXml => "text/xml",
            DocumentType::Xml => "application/xml",
            DocumentType::Xhtml => "application/xhtml+xml",
            DocumentType::Svg => "image/svg+xml",
        }
    }
}

/// `new DOMParser().parseFromString(text, mime)`: `None` if the type is not one
/// of the five that are allowed there (a `TypeError`). Scripting is off for the
/// document; the caller gives it the URL of its own document. XML that is not
/// well-formed gives a document with a `parsererror` element.
///
/// ```
/// let doc = lean_dom::parse_document("<a><b/></a>", "text/xml").unwrap();
/// assert_eq!(doc.tag_name(doc.document_element().unwrap()), Some("a"));
/// assert!(lean_dom::parse_document("", "text/plain").is_none());
/// ```
pub fn parse_document(text: &str, mime: &str) -> Option<Document> {
    parse_document_limited(text, mime, &ParseLimits::default())
}

/// [`parse_document`] with explicit limits.
pub fn parse_document_limited(text: &str, mime: &str, limits: &ParseLimits) -> Option<Document> {
    let kind = DocumentType::from_mime(mime).filter(|k| k.mime() == mime)?;
    if kind == DocumentType::Html {
        // The text is Unicode already.
        let mut parser = crate::parse::HtmlParser::for_text(&ParseOptions::default(), limits);
        parser.insert(text);
        return Some(parser.finish());
    }
    let XmlDocument { document, error } = parse_xml_text(text, limits);
    Some(match error {
        Some(e) => error_document(&e),
        None => document,
    })
}

/// The document that stands for one that is not well-formed.
fn error_document(e: &XmlError) -> Document {
    let mut doc = Document::new();
    doc.set_html_document(false);
    let uri = "http://www.mozilla.org/newlayout/xml/parsererror.xml";
    let root = doc.create_element_qualified(uri, "parsererror");
    let text = doc.create_text(&e.to_string());
    // Cannot fail: both are new.
    let _ = doc.append_child(root, text);
    let _ = doc.append_child(doc.root(), root);
    doc
}

/// Parses an XML document as it comes from the network. The encoding is that of
/// a byte order mark, else `options.encoding_hint`, else that of the XML
/// declaration, else UTF-8. With an error, the document has what came before.
///
/// Elements in the HTML and SVG namespaces are the same as from the HTML
/// parser. [`Document::is_html_document`] is false.
pub fn parse_xml(bytes: &[u8], options: &ParseOptions<'_>, limits: &ParseLimits) -> XmlDocument {
    let cut = &bytes[..bytes.len().min(or_unlimited(limits.max_bytes))];
    let (encoding, bom) = detect(cut, options.encoding_hint);
    let (text, malformed) = encoding.decode_without_bom_handling(&cut[bom..]);
    let mut out = parse(&text, limits, cut.len() < bytes.len());
    if malformed && out.error.is_none() && out.document.parse_report().stopped.is_none() {
        let message = format!("the text is not valid {}", encoding.name());
        out.error = Some(XmlError { message, line: 1, column: 1 });
    }
    out.document.set_scripting_enabled(options.scripting);
    out
}

/// [`parse_xml`] for text.
pub fn parse_xml_text(text: &str, limits: &ParseLimits) -> XmlDocument {
    let max = or_unlimited(limits.max_bytes);
    let cut = &text[..floor_char_boundary(text, max)];
    parse(cut, limits, cut.len() < text.len())
}

fn detect(bytes: &[u8], hint: Option<&str>) -> (&'static Encoding, usize) {
    if let Some(found) = Encoding::for_bom(bytes) {
        return found;
    }
    if let Some(e) = hint.and_then(|h| Encoding::for_label(h.as_bytes())) {
        return (e, 0);
    }
    if bytes.starts_with(b"<\0?\0") {
        return (UTF_16LE, 0);
    }
    if bytes.starts_with(b"\0<\0?") {
        return (UTF_16BE, 0);
    }
    (declared(bytes).unwrap_or(UTF_8), 0)
}

/// The encoding in the XML declaration.
fn declared(bytes: &[u8]) -> Option<&'static Encoding> {
    let rest = bytes.strip_prefix(b"<?xml")?;
    let head = &rest[..memchr(b'>', &rest[..rest.len().min(1024)])?];
    let at = head.windows(8).position(|w| w == b"encoding")? + 8;
    let value = head[at..].trim_ascii_start().strip_prefix(b"=")?.trim_ascii_start();
    let quote = *value.first().filter(|q| matches!(q, b'"' | b'\''))?;
    let value = &value[1..];
    let e = Encoding::for_label(&value[..memchr(quote, value)?])?;
    // It has been read as ASCII, so it cannot be that.
    Some(if e == UTF_16LE || e == UTF_16BE { UTF_8 } else { e })
}

impl Document {
    /// The XML version of [`Document::parse_fragment`], which the `innerHTML`
    /// setter uses in documents that are not HTML documents. Prefixes and the
    /// default namespace are those in scope at `context`. An error is a
    /// `SyntaxError`; there are no nodes then.
    pub fn parse_xml_fragment(
        &mut self,
        context: NodeId,
        xml: &str,
        limits: &ParseLimits,
    ) -> Result<Vec<NodeId>, XmlError> {
        if !self.is_element(context) {
            return Ok(Vec::new());
        }
        let tracking = self.mutation_tracking();
        let mut doc = std::mem::take(self);
        doc.suspend_tracking();
        let cut = &xml[..floor_char_boundary(xml, or_unlimited(limits.max_bytes))];
        let (text, bad) = clean(cut);
        let holder = doc.create_fragment();
        let mut parser = Parser::new(doc, limits, cut.len());
        parser.scope_of(context);
        parser.open.push(Open { node: holder, bound: parser.bound.len() });
        parser.fragment = true;
        let stop = parser.run(&text, bad);
        let mut doc = parser.doc;
        doc.limit_depth(holder, limits.max_depth);
        let nodes: Vec<NodeId> = doc.children(holder).collect();
        let result = match stop {
            Err(Stop::Error(e)) => Err(e),
            _ => {
                for &n in &nodes {
                    doc.unlink(n);
                }
                Ok(nodes)
            }
        };
        // Cannot fail: it is a plain fragment.
        let _ = doc.remove(holder);
        doc.resume_tracking(tracking);
        *self = doc;
        result
    }
}

fn or_unlimited(limit: usize) -> usize {
    if limit == 0 {
        usize::MAX
    } else {
        limit
    }
}

/// Text with one kind of line ends, up to the first character that XML does
/// not allow, and whether there is one.
fn clean(text: &str) -> (Cow<'_, str>, bool) {
    let allowed = |(i, b): (usize, u8)| match b {
        b'\t' | b'\n' | b'\r' => false,
        0..=0x1F => true,
        // U+FFFE and U+FFFF
        0xEF => matches!(text.as_bytes().get(i + 1..i + 3), Some([0xBF, 0xBE | 0xBF])),
        _ => false,
    };
    let bad = text.bytes().enumerate().position(allowed);
    let text = &text[..bad.unwrap_or(text.len())];
    let clean = if memchr(b'\r', text.as_bytes()).is_some() {
        Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Cow::Borrowed(text)
    };
    (clean, bad.is_some())
}

fn parse(text: &str, limits: &ParseLimits, cut: bool) -> XmlDocument {
    let mut doc = Document::new();
    doc.set_html_document(false);
    doc.set_quirks_mode(QuirksMode::NoQuirks);
    doc.set_max_depth(limits.max_depth);
    doc.share_repeated_values(true);
    let (clean, bad) = clean(text);
    let mut parser = Parser::new(doc, limits, text.len());
    let stop = parser.run(&clean, bad);
    let (mut error, mut stopped) = (None, None);
    match stop {
        Err(Stop::Limit(why)) => stopped = Some(why),
        Err(Stop::Error(_)) if cut => {}
        Err(Stop::Error(e)) => error = Some(e),
        Ok(()) => {}
    }
    if cut {
        stopped = stopped.or(Some(LimitHit::Bytes));
    }
    let report = ParseReport {
        stopped,
        attributes_dropped: parser.dropped,
        work: (text.len() + parser.expanded) as u64,
    };
    let mut doc = parser.doc;
    doc.set_parse_report(report);
    doc.share_repeated_values(false);
    doc.limit_depth(NodeId::DOCUMENT, limits.max_depth);
    doc.shrink_to_fit();
    XmlDocument { document: doc, error }
}

enum Stop {
    Error(XmlError),
    Limit(LimitHit),
}

/// An error without a place, which is where the main text is at.
enum Fault {
    Wrong(Cow<'static, str>),
    Limit(LimitHit),
}

impl From<&'static str> for Fault {
    fn from(s: &'static str) -> Fault {
        Fault::Wrong(s.into())
    }
}

type Res<T> = Result<T, Fault>;

fn wrong<T>(message: String) -> Res<T> {
    Err(Fault::Wrong(message.into()))
}

/// A namespace URL.
#[derive(Clone)]
struct Uri {
    text: Rc<str>,
    known: Option<Namespace>,
}

impl Uri {
    fn new(text: &str) -> Uri {
        Uri { text: text.into(), known: Namespace::from_url(text) }
    }
}

enum Entity {
    Internal(Rc<str>),
    /// Never loaded.
    External,
    /// Not text (`NDATA`).
    Unparsed,
}

/// What an `ATTLIST` says about an attribute.
struct Declared {
    /// Whether white space at the ends is dropped and runs of it are one space.
    tokens: bool,
    default: Option<Rc<str>>,
}

struct Open {
    /// Where children go: the element, or the contents of a template.
    node: NodeId,
    /// The length of `bound` before the element.
    bound: usize,
}

/// Text that is being read: the document or an entity.
#[derive(Clone)]
enum Text<'a> {
    Main(&'a str),
    Entity(Rc<str>, Rc<str>),
}

struct Input<'a> {
    text: Text<'a>,
    at: usize,
    /// Elements that were open when it began.
    depth: usize,
}

struct Parser {
    doc: Document,
    fragment: bool,
    open: Vec<Open>,
    /// The namespaces of each prefix, innermost last. The default one has the
    /// prefix "".
    scope: HashMap<Rc<str>, Vec<Uri>>,
    /// The prefixes bound by the open elements.
    bound: Vec<Rc<str>>,
    entities: HashMap<Rc<str>, Entity>,
    parameters: HashMap<Rc<str>, Entity>,
    /// By element name and attribute name.
    declared: HashMap<String, BTreeMap<String, Declared>>,
    /// The doctype stands for a DTD with the character references of HTML.
    html_names: bool,
    /// There are declarations that were not read, so an unknown entity need
    /// not be an error.
    unread: bool,
    /// Entities that are being read.
    active: HashSet<Rc<str>>,
    /// Text that has not been made a node.
    text: String,
    seen_doctype: bool,
    seen_root: bool,
    expanded: usize,
    max_expanded: usize,
    nodes: usize,
    max_nodes: usize,
    max_attributes: usize,
    max_attribute_bytes: usize,
    dropped: bool,
    deadline: Option<Instant>,
    ticks: u32,
}

/// A position in a text.
struct Cursor<'b> {
    s: &'b str,
    at: usize,
}

impl<'b> Cursor<'b> {
    fn rest(&self) -> &'b str {
        &self.s[self.at..]
    }

    fn peek(&self) -> Option<u8> {
        self.s.as_bytes().get(self.at).copied()
    }

    fn eat(&mut self, what: &str) -> bool {
        let found = self.rest().starts_with(what);
        if found {
            self.at += what.len();
        }
        found
    }

    /// Skips white space and returns whether there was some.
    fn space(&mut self) -> bool {
        let from = self.at;
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
        self.at > from
    }

    fn need_space(&mut self) -> Res<()> {
        if self.space() {
            Ok(())
        } else {
            Err("white space is missing".into())
        }
    }

    fn need(&mut self, what: &'static str) -> Res<()> {
        if self.eat(what) {
            Ok(())
        } else {
            wrong(format!("expected `{what}`"))
        }
    }

    /// The text before `end`, which is skipped.
    fn until(&mut self, end: &str, message: &'static str) -> Res<&'b str> {
        let rest = self.rest();
        let Some(n) = memchr::memmem::find(rest.as_bytes(), end.as_bytes()) else {
            // Errors at the end of the input are about the end.
            self.at = self.s.len();
            return Err(message.into());
        };
        self.at += n + end.len();
        Ok(&rest[..n])
    }

    fn name(&mut self) -> Res<&'b str> {
        let rest = self.rest();
        let n = name_length(rest);
        if n == 0 {
            return Err("expected a name".into());
        }
        self.at += n;
        Ok(&rest[..n])
    }

    fn quoted(&mut self) -> Res<&'b str> {
        let quote = match self.peek() {
            Some(b'"') => "\"",
            Some(b'\'') => "'",
            _ => return Err("expected a value in quotes".into()),
        };
        self.at += 1;
        self.until(quote, "the value has no end")
    }
}

/// The length of the name at the start of `s`; 0 if there is none.
fn name_length(s: &str) -> usize {
    let ascii = |b: u8, first: bool| {
        b.is_ascii_alphabetic()
            || matches!(b, b'_' | b':')
            || !first && (b.is_ascii_digit() || matches!(b, b'-' | b'.'))
    };
    let bytes = s.as_bytes();
    let mut n = 0;
    loop {
        while n < bytes.len() && ascii(bytes[n], n == 0) {
            n += 1;
        }
        match s[n..].chars().next() {
            Some(c) if !c.is_ascii() && is_name_char(c, n == 0) => n += c.len_utf8(),
            _ => return n,
        }
    }
}

/// `NameStartChar` and `NameChar` outside ASCII.
fn is_name_char(c: char, first: bool) -> bool {
    matches!(c,
        '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}' | '\u{370}'..='\u{37D}'
        | '\u{37F}'..='\u{1FFF}' | '\u{200C}'..='\u{200D}' | '\u{2070}'..='\u{218F}'
        | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}' | '\u{F900}'..='\u{FDCF}'
        | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
        || !first && matches!(c, '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
}

/// Whether `s` is an XML name.
pub(crate) fn is_name(s: &str) -> bool {
    !s.is_empty() && name_length(s) == s.len()
}

/// Whether XML allows a character.
pub(crate) fn is_xml_char(c: char) -> bool {
    !matches!(c, '\0'..='\u{8}' | '\u{B}' | '\u{C}' | '\u{E}'..='\u{1F}' | '\u{FFFE}' | '\u{FFFF}')
}

/// Splits a qualified name.
fn split(name: &str) -> Res<(&str, &str)> {
    let (prefix, local) = name.split_once(':').unwrap_or(("", name));
    let fine = name.len() == local.len() || !prefix.is_empty();
    // What comes after the colon must be a name, too.
    if !fine || local.contains(':') || name_length(local) != local.len() || local.is_empty() {
        return wrong(format!("`{name}` is not a qualified name"));
    }
    Ok((prefix, local))
}

/// A reference, from behind the `&` to its `;`.
enum Reference<'b> {
    Char(char),
    Entity(&'b str),
}

fn reference<'b>(c: &mut Cursor<'b>) -> Res<Reference<'b>> {
    let number = if c.eat("#x") {
        16
    } else if c.eat("#") {
        10
    } else {
        let name = c.name()?;
        c.need(";")?;
        return Ok(Reference::Entity(name));
    };
    let digits = c.until(";", "the character reference has no end")?;
    let valid = digits.bytes().all(|b| (b as char).is_digit(number));
    let code = u32::from_str_radix(digits, number).ok().filter(|_| valid);
    match code.and_then(char::from_u32).filter(|&c| is_xml_char(c)) {
        Some(c) => Ok(Reference::Char(c)),
        None => Err("the character reference is not valid".into()),
    }
}

fn predefined(name: &str) -> Option<char> {
    Some(match name {
        "lt" => '<',
        "gt" => '>',
        "amp" => '&',
        "quot" => '"',
        "apos" => '\'',
        _ => return None,
    })
}

/// Drops white space at the ends and makes one space of each run.
fn collapse(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split(' ').filter(|w| !w.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// Public identifiers that stand for the character references of HTML; the HTML
/// standard lists them. Nothing is loaded for them.
const HTML_NAMES: [&str; 9] = [
    "-//W3C//DTD XHTML 1.0 Transitional//EN",
    "-//W3C//DTD XHTML 1.1//EN",
    "-//W3C//DTD XHTML 1.0 Strict//EN",
    "-//W3C//DTD XHTML 1.0 Frameset//EN",
    "-//W3C//DTD XHTML Basic 1.0//EN",
    "-//W3C//DTD XHTML 1.1 plus MathML 2.0//EN",
    "-//W3C//DTD XHTML 1.1 plus MathML 2.0 plus SVG 1.1//EN",
    "-//W3C//DTD MathML 2.0//EN",
    "-//WAPFORUM//DTD XHTML Mobile 1.0//EN",
];

impl Parser {
    fn new(doc: Document, limits: &ParseLimits, length: usize) -> Parser {
        let mut parser = Parser {
            doc,
            fragment: false,
            open: Vec::new(),
            scope: HashMap::new(),
            bound: Vec::new(),
            entities: HashMap::new(),
            parameters: HashMap::new(),
            declared: HashMap::new(),
            html_names: false,
            unread: false,
            active: HashSet::new(),
            text: String::new(),
            seen_doctype: false,
            seen_root: false,
            expanded: 0,
            max_expanded: EXPANSION.saturating_add(length.saturating_mul(EXPANSION_PER_BYTE)),
            nodes: 0,
            max_nodes: or_unlimited(limits.max_nodes),
            max_attributes: or_unlimited(limits.max_attributes).min(u16::MAX as usize),
            max_attribute_bytes: or_unlimited(limits.max_attribute_bytes),
            dropped: false,
            deadline: limits.deadline,
            ticks: 0,
        };
        parser.bind("", Uri::new(""));
        parser.bind("xml", Uri::new(Namespace::Xml.url()));
        parser
    }

    fn bind(&mut self, prefix: &str, uri: Uri) {
        let prefix = match self.scope.get_key_value(prefix) {
            Some((p, _)) => p.clone(),
            None => prefix.into(),
        };
        self.scope.entry(prefix.clone()).or_default().push(uri);
        self.bound.push(prefix);
    }

    /// Takes back all bindings after the first `n`.
    fn unbind(&mut self, n: usize) {
        for prefix in self.bound.drain(n..) {
            if let Some(list) = self.scope.get_mut(&prefix) {
                list.pop();
            }
        }
    }

    fn lookup(&self, prefix: &str) -> Res<Uri> {
        match self.scope.get(prefix).and_then(|l| l.last()) {
            Some(uri) => Ok(uri.clone()),
            None => wrong(format!("the prefix `{prefix}` has no namespace")),
        }
    }

    /// Binds the prefixes that are in scope at an element of the document.
    fn scope_of(&mut self, context: NodeId) {
        let mut path: Vec<NodeId> =
            std::iter::once(context).chain(self.doc.ancestors(context)).collect();
        path.retain(|&n| self.doc.is_element(n));
        for &n in path.iter().rev() {
            let doc = &self.doc;
            let mut found: Vec<(String, String)> = doc
                .attrs(n)
                .filter(|a| a.namespace == Namespace::XmlNs)
                .map(|a| {
                    let default = a.name == atoms::XMLNS;
                    let prefix = if default { "" } else { doc.atom_str(a.name) };
                    (prefix.to_owned(), a.value.to_owned())
                })
                .collect();
            let own = |s: Option<&str>| s.unwrap_or("").to_owned();
            found.push((own(doc.prefix(n)), own(doc.namespace_uri(n))));
            for (prefix, uri) in found {
                self.bind(&prefix, Uri::new(&uri));
            }
        }
    }

    // ----- limits -----

    /// Counts text that is not in the document itself.
    fn expand(&mut self, bytes: usize) -> Res<()> {
        self.expanded = self.expanded.saturating_add(bytes);
        if self.expanded > self.max_expanded {
            return Err(Fault::Limit(LimitHit::Work));
        }
        self.tick()
    }

    fn count_node(&mut self) -> Res<()> {
        if self.nodes >= self.max_nodes {
            return Err(Fault::Limit(LimitHit::Nodes));
        }
        self.nodes += 1;
        self.tick()
    }

    fn tick(&mut self) -> Res<()> {
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks % 128 == 1 && self.deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(Fault::Limit(LimitHit::Deadline));
        }
        Ok(())
    }

    // ----- the document -----

    fn run(&mut self, text: &str, bad: bool) -> Result<(), Stop> {
        let mut inputs = vec![Input { text: Text::Main(text), at: 0, depth: self.open.len() }];
        let result = self.read(&mut inputs, bad);
        // The nodes before an error stay.
        let flushed = self.flush();
        let fault = match (result, flushed) {
            (Ok(()), Ok(())) => return Ok(()),
            (Err(f), _) | (_, Err(f)) => f,
        };
        Err(match fault {
            Fault::Limit(why) => Stop::Limit(why),
            Fault::Wrong(message) => {
                let at = inputs.first().map_or(text.len(), |i| i.at);
                let before = &text[..floor_char_boundary(text, at)];
                let line = before.bytes().filter(|&b| b == b'\n').count() + 1;
                let last = before.rfind('\n').map_or(0, |n| n + 1);
                let column = before[last..].chars().count() + 1;
                Stop::Error(XmlError { message: message.into(), line, column })
            }
        })
    }

    fn read<'a>(&mut self, inputs: &mut Vec<Input<'a>>, bad: bool) -> Res<()> {
        while let Some(input) = inputs.last_mut() {
            let text = input.text.clone();
            let s = match &text {
                Text::Main(s) => s,
                Text::Entity(s, _) => &s[..],
            };
            let mut c = Cursor { s, at: input.at };
            if inputs.len() == 1 && c.at == 0 && !self.fragment {
                c.eat("\u{FEFF}");
                if c.rest().starts_with("<?xml") && name_length(&c.rest()[2..]) == 3 {
                    let result = declaration(&mut c);
                    inputs[0].at = c.at;
                    result?;
                }
            }
            let depth = inputs.last().map_or(0, |i| i.depth);
            let result = self.content(&mut c, depth);
            if let Some(input) = inputs.last_mut() {
                input.at = c.at;
            }
            if let Some((name, text)) = result? {
                self.active.insert(name.clone());
                let depth = self.open.len();
                inputs.push(Input { text: Text::Entity(text, name), at: 0, depth });
                continue;
            }
            // The end of this text.
            if inputs.len() == 1 {
                break;
            }
            if self.open.len() != depth {
                return Err("an element begins in an entity and does not end there".into());
            }
            if let Some(Input { text: Text::Entity(_, name), .. }) = inputs.pop() {
                self.active.remove(&name);
            }
        }
        if bad {
            return Err("there is a character that XML does not allow".into());
        }
        if self.open.len() > usize::from(self.fragment) {
            let name = self.open.last().map_or(String::new(), |o| self.open_name(o));
            return wrong(format!("the element `{name}` has no end tag"));
        }
        if !self.fragment && !self.seen_root {
            return Err("there is no element".into());
        }
        Ok(())
    }

    /// Reads up to the end of the text, or to a reference to an entity, which
    /// it returns.
    fn content(&mut self, c: &mut Cursor<'_>, depth: usize) -> Res<Option<(Rc<str>, Rc<str>)>> {
        loop {
            let rest = c.rest();
            let n = memchr3(b'<', b'&', b']', rest.as_bytes()).unwrap_or(rest.len());
            if n > 0 {
                if self.open.is_empty() && !rest[..n].bytes().all(|b| b.is_ascii_whitespace()) {
                    return Err("there is text outside of the root element".into());
                }
                if !self.open.is_empty() {
                    self.text.push_str(&rest[..n]);
                }
                c.at += n;
            }
            let Some(b) = c.peek() else { return Ok(None) };
            if b != b'<' && self.open.is_empty() {
                return Err("there is text outside of the root element".into());
            }
            match b {
                b']' => {
                    if c.rest().starts_with("]]>") {
                        return Err("`]]>` is not allowed in text".into());
                    }
                    self.text.push(']');
                    c.at += 1;
                }
                b'&' => {
                    let from = c.at;
                    c.at += 1;
                    let name = match reference(c)? {
                        Reference::Char(x) => {
                            self.text.push(x);
                            continue;
                        }
                        Reference::Entity(name) => name,
                    };
                    if let Some(entity) = self.entity(name, false).inspect_err(|_| c.at = from)? {
                        return Ok(Some(entity));
                    }
                }
                _ => self.markup(c, depth)?,
            }
        }
    }

    /// Looks an entity up. Characters are added to the text; returns what is to
    /// be read as content.
    fn entity(&mut self, name: &str, attribute: bool) -> Res<Option<(Rc<str>, Rc<str>)>> {
        // A declared one with such a name must mean the same.
        if let Some(x) = predefined(name) {
            self.text.push(x);
            return Ok(None);
        }
        if let Some((name, entity)) = self.entities.get_key_value(name) {
            let (name, text) = match entity {
                Entity::Internal(text) => (name.clone(), text.clone()),
                Entity::External if attribute => {
                    return wrong(format!("the value refers to the external entity `{name}`"));
                }
                Entity::External => return Ok(None),
                Entity::Unparsed => return wrong(format!("the entity `{name}` is not text")),
            };
            if self.active.contains(&name) {
                return wrong(format!("the entity `{name}` refers to itself"));
            }
            self.expand(text.len() + REFERENCE)?;
            return Ok(Some((name, text)));
        }
        if self.html_names {
            if let Some(&(a, b)) = NAMED_ENTITIES.get(&format!("{name};")[..]) {
                let found: String = [a, b].iter().filter(|&&x| x != 0).filter_map(|&x| char::from_u32(x)).collect();
                if !found.is_empty() {
                    self.text.push_str(&found);
                    return Ok(None);
                }
            }
        }
        if self.unread {
            return Ok(None);
        }
        wrong(format!("the entity `{name}` is not declared"))
    }

    /// Makes a node of the text so far.
    fn flush(&mut self) -> Res<()> {
        if self.text.is_empty() {
            return Ok(());
        }
        let Some(parent) = self.open.last().map(|o| o.node) else {
            self.text.clear();
            return Ok(());
        };
        self.count_node()?;
        self.doc.append_new_text(Some(parent), &self.text);
        self.text.clear();
        Ok(())
    }

    fn append(&mut self, node: NodeId) {
        let parent = self.open.last().map_or(NodeId::DOCUMENT, |o| o.node);
        self.doc.link(parent, node, None);
    }

    /// At a `<`.
    fn markup(&mut self, c: &mut Cursor<'_>, depth: usize) -> Res<()> {
        self.flush()?;
        if c.eat("<!--") {
            let text = comment(c)?;
            self.count_node()?;
            let node = self.doc.create_comment(text);
            self.append(node);
        } else if c.eat("<![CDATA[") {
            if self.open.is_empty() {
                return Err("there is text outside of the root element".into());
            }
            let text = c.until("]]>", "the CDATA section has no end")?;
            self.count_node()?;
            let node = self.doc.create_cdata(text);
            self.append(node);
        } else if c.eat("<?") {
            let (target, data) = instruction(c)?;
            self.count_node()?;
            let node = self.doc.create_processing_instruction(target, data);
            self.append(node);
        } else if c.eat("</") {
            let from = c.at;
            let name = c.name()?;
            let Some(open) = self.open.last().filter(|_| self.open.len() > depth) else {
                c.at = from;
                return wrong(format!("the end tag `{name}` has no start tag"));
            };
            if !self.is_name_of(open, name) {
                c.at = from;
                return wrong(format!("expected the end tag `{}`", self.open_name(open)));
            }
            c.space();
            c.need(">")?;
            let bound = open.bound;
            self.open.pop();
            self.unbind(bound);
        } else if c.rest().starts_with("<!") {
            if self.fragment || self.seen_root || self.seen_doctype || !c.eat("<!DOCTYPE") {
                return Err("this declaration is not allowed here".into());
            }
            self.doctype(c)?;
        } else {
            c.at += 1;
            self.start_tag(c)?;
        }
        Ok(())
    }

    fn element_of(&self, open: &Open) -> NodeId {
        self.doc.template_host(open.node).unwrap_or(open.node)
    }

    fn open_name(&self, open: &Open) -> String {
        let id = self.element_of(open);
        let local = self.doc.tag_name(id).unwrap_or("");
        match self.doc.prefix(id) {
            Some(p) => format!("{p}:{local}"),
            None => local.to_owned(),
        }
    }

    fn is_name_of(&self, open: &Open, name: &str) -> bool {
        let id = self.element_of(open);
        let local = self.doc.tag_name(id).unwrap_or("");
        match self.doc.prefix(id) {
            Some(p) => name.split_once(':') == Some((p, local)),
            None => name == local,
        }
    }

    /// Behind the `<` of a start tag.
    fn start_tag(&mut self, c: &mut Cursor<'_>) -> Res<()> {
        if self.open.is_empty() && self.seen_root {
            return Err("there is a second root element".into());
        }
        let name = c.name()?;
        let mut attrs: Vec<(Cow<'_, str>, String)> = Vec::new();
        let mut size = 0usize;
        let empty = loop {
            let space = c.space();
            match c.peek() {
                Some(b'>') => {
                    c.at += 1;
                    break false;
                }
                Some(b'/') => {
                    c.need("/>")?;
                    break true;
                }
                None => return wrong(format!("the start tag `{name}` has no end")),
                Some(_) if !space => return Err("white space is missing".into()),
                Some(_) => {}
            }
            let key = c.name()?;
            c.space();
            c.need("=")?;
            c.space();
            let raw = c.quoted()?;
            let mut value = self.attribute_value(raw)?;
            let declared = self.declared.get(name).and_then(|d| d.get(key));
            if declared.is_some_and(|d| d.tokens) {
                value = collapse(&value);
            }
            size = size.saturating_add(key.len() + value.len());
            if attrs.len() >= self.max_attributes || size > self.max_attribute_bytes {
                self.dropped = true;
                continue;
            }
            attrs.push((Cow::Borrowed(key), value));
        };
        distinct(attrs.iter().map(|a| ("", &a.0[..])))?;
        self.add_defaults(name, &mut attrs)?;

        let bound = self.bound.len();
        for (key, value) in &attrs {
            let prefix = match key.strip_prefix("xmlns") {
                Some("") => "",
                Some(p) if p.starts_with(':') => split(key)?.1,
                _ => continue,
            };
            let uri = Uri::new(value);
            let fine = match uri.known {
                Some(Namespace::XmlNs) => false,
                Some(Namespace::Xml) => prefix == "xml",
                Some(Namespace::None) => prefix.is_empty(),
                _ => prefix != "xml",
            };
            if !fine || prefix == "xmlns" {
                return wrong(format!("`{key}` cannot have this namespace"));
            }
            self.bind(prefix, uri);
        }
        let (prefix, local) = split(name)?;
        if prefix == "xmlns" {
            return Err("the prefix `xmlns` is not for elements".into());
        }
        let uri = self.lookup(prefix)?;
        let mut names = Vec::with_capacity(attrs.len());
        for (key, _) in &attrs {
            let (prefix, local) = split(key)?;
            let uri = match prefix {
                _ if key == "xmlns" || prefix == "xmlns" => Uri::new(Namespace::XmlNs.url()),
                "" => Uri { text: Rc::from(""), known: Some(Namespace::None) },
                p => self.lookup(p)?,
            };
            names.push((uri, local));
        }
        distinct(names.iter().map(|(uri, local)| (&uri.text[..], *local)))?;

        self.count_node()?;
        let id = match uri.known {
            Some(known) if prefix.is_empty() => {
                let tag = self.doc.intern(local);
                self.doc.create_element_ns(known, tag)
            }
            _ => self.doc.create_element_qualified(&uri.text, name),
        };
        for ((uri, local), (key, value)) in names.iter().zip(&attrs) {
            // Cannot fail: the element is live.
            let _ = match uri.known {
                Some(known) => {
                    let name = self.doc.intern(local);
                    self.doc.set_attr_ns(id, known, name, value)
                }
                None => self.doc.set_attr_qualified(id, &uri.text, key, value),
            };
        }
        self.append(id);
        self.seen_root = true;
        if empty {
            self.unbind(bound);
        } else {
            let node = self.doc.template_contents(id).unwrap_or(id);
            self.open.push(Open { node, bound });
        }
        Ok(())
    }

    /// Adds the default attributes that the element does not have.
    fn add_defaults(&mut self, name: &str, attrs: &mut Vec<(Cow<'_, str>, String)>) -> Res<()> {
        let Some(declared) = self.declared.get(name) else { return Ok(()) };
        let have: HashSet<&str> = attrs.iter().map(|a| &a.0[..]).collect();
        let mut new = Vec::new();
        let mut cost = declared.len();
        for (key, d) in declared {
            if let Some(value) = d.default.as_ref().filter(|_| !have.contains(&key[..])) {
                cost += key.len() + value.len();
                if self.expanded.saturating_add(cost) > self.max_expanded {
                    return Err(Fault::Limit(LimitHit::Work));
                }
                new.push((Cow::Owned(key.clone()), value.to_string()));
            }
        }
        self.expand(cost)?;
        new.truncate(self.max_attributes.saturating_sub(attrs.len()));
        attrs.append(&mut new);
        Ok(())
    }

    /// Replaces references and white space in an attribute value.
    fn attribute_value(&mut self, raw: &str) -> Res<String> {
        let plain = |b: u8| !matches!(b, b'<' | b'&' | b'\t' | b'\n' | b'\r');
        if raw.bytes().all(plain) {
            return Ok(raw.to_owned());
        }
        let before = std::mem::take(&mut self.text);
        let mut names: Vec<Rc<str>> = Vec::new();
        let result = self.expand_value(raw, &mut names);
        for name in names {
            self.active.remove(&name);
        }
        let value = std::mem::replace(&mut self.text, before);
        result.map(|()| value)
    }

    fn expand_value(&mut self, raw: &str, names: &mut Vec<Rc<str>>) -> Res<()> {
        let mut stack: Vec<(Rc<str>, usize)> = vec![(raw.into(), 0)];
        while let Some((text, at)) = stack.pop() {
            let mut c = Cursor { s: &text, at };
            loop {
                let Some(x) = c.rest().chars().next() else {
                    names.pop().map(|n| self.active.remove(&n));
                    break;
                };
                c.at += x.len_utf8();
                match x {
                    '<' => return Err("`<` is not allowed in attribute values".into()),
                    '\t' | '\n' | '\r' => self.text.push(' '),
                    '&' => match reference(&mut c)? {
                        Reference::Char(x) => self.text.push(x),
                        Reference::Entity(name) => {
                            if let Some((name, inner)) = self.entity(name, true)? {
                                self.active.insert(name.clone());
                                names.push(name);
                                let at = c.at;
                                stack.push((text.clone(), at));
                                stack.push((inner, 0));
                                break;
                            }
                        }
                    },
                    x => self.text.push(x),
                }
            }
        }
        Ok(())
    }

    // ----- the DTD -----

    /// Behind `<!DOCTYPE`.
    fn doctype(&mut self, c: &mut Cursor<'_>) -> Res<()> {
        self.seen_doctype = true;
        c.need_space()?;
        let mut doctype = Doctype { name: c.name()?.to_owned(), ..Doctype::default() };
        c.space();
        if let Some((public, system)) = external_id(c)? {
            self.html_names = HTML_NAMES.contains(&public);
            self.unread = true;
            doctype.public_id = public.to_owned();
            doctype.system_id = system.to_owned();
        }
        self.count_node()?;
        let node = self.doc.create_doctype(doctype);
        self.append(node);
        c.space();
        if c.eat("[") {
            self.subset(c)?;
            c.space();
        }
        c.need(">")
    }

    /// The internal subset, up to its `]`.
    fn subset(&mut self, c: &mut Cursor<'_>) -> Res<()> {
        // Parameter entities that are being read, with what comes after them.
        let mut stack: Vec<(Rc<str>, Rc<str>, usize)> = Vec::new();
        loop {
            let next = match stack.last_mut() {
                None => {
                    if c.eat("]") {
                        return Ok(());
                    }
                    self.declarations(c)?
                }
                Some((_, text, at)) => {
                    let text = text.clone();
                    let mut inner = Cursor { s: &text, at: *at };
                    let next = self.declarations(&mut inner)?;
                    if next.is_none() && inner.at < text.len() {
                        return Err("the declaration is not valid".into());
                    }
                    if let Some(top) = stack.last_mut() {
                        top.2 = inner.at;
                    }
                    if next.is_none() {
                        stack.pop();
                        continue;
                    }
                    next
                }
            };
            let Some(name) = next else {
                if c.peek() == Some(b']') {
                    continue;
                }
                return Err("the declaration is not valid".into());
            };
            match self.parameters.get(&name) {
                Some(Entity::Internal(text)) => {
                    let text = text.clone();
                    if stack.iter().any(|s| s.0 == name) || stack.len() > 100 {
                        return wrong(format!("the entity `%{name}` refers to itself"));
                    }
                    self.expand(text.len() + REFERENCE)?;
                    stack.push((name, text, 0));
                }
                // What is in it might have been declarations.
                _ => self.unread = true,
            }
        }
    }

    /// Reads declarations up to something else or a reference to a parameter
    /// entity, whose name it returns.
    fn declarations(&mut self, c: &mut Cursor<'_>) -> Res<Option<Rc<str>>> {
        loop {
            c.space();
            if c.eat("%") {
                let name = c.name()?;
                c.need(";")?;
                return Ok(Some(name.into()));
            }
            if c.eat("<!--") {
                comment(c)?;
            } else if c.eat("<?") {
                instruction(c)?;
            } else if c.eat("<!ENTITY") {
                self.declare_entity(c)?;
            } else if c.eat("<!ATTLIST") {
                self.declare_attributes(c)?;
            } else if c.eat("<!ELEMENT") || c.eat("<!NOTATION") {
                c.need_space()?;
                c.name()?;
                c.need_space()?;
                while c.peek().is_some_and(|b| b != b'>') {
                    if matches!(c.peek(), Some(b'"' | b'\'')) {
                        c.quoted()?;
                    } else if c.peek() == Some(b'<') {
                        return Err("the declaration is not valid".into());
                    } else {
                        c.at += c.rest().chars().next().map_or(1, char::len_utf8);
                    }
                }
                c.need(">")?;
            } else {
                return Ok(None);
            }
            self.tick()?;
        }
    }

    fn declare_entity(&mut self, c: &mut Cursor<'_>) -> Res<()> {
        c.need_space()?;
        let parameter = c.eat("%");
        if parameter {
            c.need_space()?;
        }
        let name = c.name()?;
        if name.contains(':') {
            return wrong(format!("`{name}` is not a name for an entity"));
        }
        c.need_space()?;
        let entity = if external_id(c)?.is_some() {
            let space = c.space();
            if !parameter && c.eat("NDATA") {
                if !space {
                    return Err("white space is missing".into());
                }
                c.need_space()?;
                c.name()?;
                Entity::Unparsed
            } else {
                Entity::External
            }
        } else {
            Entity::Internal(entity_text(c.quoted()?)?.into())
        };
        c.space();
        c.need(">")?;
        let to = if parameter { &mut self.parameters } else { &mut self.entities };
        // The first declaration counts.
        to.entry(name.into()).or_insert(entity);
        Ok(())
    }

    fn declare_attributes(&mut self, c: &mut Cursor<'_>) -> Res<()> {
        c.need_space()?;
        let element = c.name()?;
        loop {
            let space = c.space();
            if c.eat(">") {
                return Ok(());
            }
            if !space {
                return Err("white space is missing".into());
            }
            let name = c.name()?;
            c.need_space()?;
            let tokens = if c.eat("NOTATION") {
                c.need_space()?;
                c.need("(")?;
                c.until(")", "the list has no end")?;
                true
            } else if c.eat("(") {
                c.until(")", "the list has no end")?;
                true
            } else {
                match c.name()? {
                    "CDATA" => false,
                    "ID" | "IDREF" | "IDREFS" | "ENTITY" | "ENTITIES" | "NMTOKEN" | "NMTOKENS" => {
                        true
                    }
                    other => return wrong(format!("`{other}` is not a type of attribute")),
                }
            };
            c.need_space()?;
            let default = if c.eat("#REQUIRED") || c.eat("#IMPLIED") {
                None
            } else {
                if c.eat("#FIXED") {
                    c.need_space()?;
                }
                let value = self.attribute_value(c.quoted()?)?;
                Some(if tokens { collapse(&value) } else { value }.into())
            };
            let of = self.declared.entry(element.to_owned()).or_default();
            of.entry(name.to_owned()).or_insert(Declared { tokens, default });
        }
    }
}

/// `SYSTEM "…"` or `PUBLIC "…" "…"`, if there is one.
fn external_id<'b>(c: &mut Cursor<'b>) -> Res<Option<(&'b str, &'b str)>> {
    let mut public = "";
    if c.eat("PUBLIC") {
        c.need_space()?;
        public = c.quoted()?;
    } else if !c.eat("SYSTEM") {
        return Ok(None);
    }
    c.need_space()?;
    Ok(Some((public, c.quoted()?)))
}

/// Behind `<!--`.
fn comment<'b>(c: &mut Cursor<'b>) -> Res<&'b str> {
    let text = c.until("--", "the comment has no end")?;
    if !c.eat(">") {
        return Err("`--` is not allowed in comments".into());
    }
    Ok(text)
}

/// Behind `<?`.
fn instruction<'b>(c: &mut Cursor<'b>) -> Res<(&'b str, &'b str)> {
    let target = c.name()?;
    if target.eq_ignore_ascii_case("xml") || target.contains(':') {
        return wrong(format!("`{target}` is not allowed as a target"));
    }
    if c.eat("?>") {
        return Ok((target, ""));
    }
    c.need_space()?;
    Ok((target, c.until("?>", "the processing instruction has no end")?))
}

/// The declaration at the start of the document.
fn declaration(c: &mut Cursor<'_>) -> Res<()> {
    c.need("<?xml")?;
    let inside = c.until("?>", "the XML declaration has no end")?;
    let mut c = Cursor { s: inside, at: 0 };
    let mut order = 0;
    loop {
        let space = c.space();
        if c.peek().is_none() {
            break;
        }
        let name = c.name()?;
        c.space();
        c.need("=")?;
        c.space();
        let value = c.quoted()?;
        let (place, fine) = match name {
            "version" => (1, value.starts_with("1.")),
            "encoding" => (2, value.starts_with(|c: char| c.is_ascii_alphabetic())),
            "standalone" => (3, matches!(value, "yes" | "no")),
            _ => (0, false),
        };
        if !space || !fine || place <= order || (order == 0 && place != 1) {
            return Err("the XML declaration is not valid".into());
        }
        order = place;
    }
    if order == 0 {
        return Err("the XML declaration has no version".into());
    }
    Ok(())
}

/// The text of an entity: its value with character references replaced.
fn entity_text(value: &str) -> Res<String> {
    let mut c = Cursor { s: value, at: 0 };
    let mut out = String::with_capacity(value.len());
    while let Some(x) = c.rest().chars().next() {
        let from = c.at;
        c.at += x.len_utf8();
        match x {
            '%' => return Err("`%` is not allowed in this value".into()),
            '&' => match reference(&mut c)? {
                Reference::Char(x) => out.push(x),
                Reference::Entity(_) => out.push_str(&value[from..c.at]),
            },
            x => out.push(x),
        }
    }
    Ok(out)
}

/// Checks that no name comes twice.
fn distinct<'b>(names: impl ExactSizeIterator<Item = (&'b str, &'b str)> + Clone) -> Res<()> {
    let twice = |name: &str| wrong(format!("there are two attributes `{name}`"));
    if names.len() <= 8 {
        for (i, a) in names.clone().enumerate() {
            if names.clone().take(i).any(|b| a == b) {
                return twice(a.1);
            }
        }
        return Ok(());
    }
    let mut seen = HashSet::with_capacity(names.len());
    for a in names {
        if !seen.insert(a) {
            return twice(a.1);
        }
    }
    Ok(())
}
