//! The tokenizer of the HTML standard, for the tree builder of `html5ever`.
//!
//! It takes its input in chunks and can stop at any byte: all that is
//! unfinished is in [`Tokenizer`]. Nearly all tags, however, are complete in
//! their chunk and contain nothing special. [`Tokenizer::whole_tag`] reads
//! those in one go; for others it leaves everything as it is, and the state
//! machine reads the tag again from its beginning. Text and attribute values
//! are handed on as parts of the chunk, without a copy.
//!
//! Parse errors are not reported.

use std::collections::HashSet;

use html5ever::data::NAMED_ENTITIES;
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{Doctype, Tag, TagKind, Token, TokenSink, TokenSinkResult};
use html5ever::{ns, Attribute, LocalName, QualName};
use memchr::{memchr, memchr2, memchr3, memmem};

use crate::steps;

/// What receives the tokens.
pub(crate) trait Receiver: TokenSink {
    /// Called before a comment that stands for a processing instruction with
    /// this target.
    fn processing_instruction(&self, _target: &str) {}

    /// Called before a tag for which `count` names were looked up in the table
    /// that all parsers share. The tokenizer keeps `kept` names of that table.
    fn looked_up_names(&self, _count: u64, _kept: u64) {}
}

/// Text that only ends at a certain end tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Raw {
    Rcdata,
    Rawtext,
    Script,
    /// In a `<!--` in a script.
    Escaped,
    /// In a `<script>` in that.
    DoubleEscaped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Quote {
    None,
    Single,
    Double,
}

impl Quote {
    fn byte(self) -> u8 {
        match self {
            Quote::Single => b'\'',
            _ => b'"',
        }
    }
}

/// Where in a comment, besides its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dashes {
    /// "comment start"
    Start,
    /// "comment start dash"
    StartDash,
    /// In the text.
    None,
    /// "comment end dash"
    One,
    /// "comment end"
    Two,
    /// "comment end bang"
    Bang,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InDoctype {
    BeforeName,
    Name,
    AfterName,
    /// After `PUBLIC` or `SYSTEM` (true).
    BeforeId(bool),
    Id(bool, Quote),
    AfterId(bool),
    Bogus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InReference {
    Named,
    /// After `&#`.
    NumberStart,
    HexStart,
    Decimal,
    Hex,
}

/// The states of the standard, some of them merged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Data,
    Plaintext,
    Raw(Raw),
    /// After `-` or `--` (true) in an escaped script.
    RawDash(Raw, bool),
    /// After `<`.
    RawLess(Raw),
    /// After `<!` or `<!-` (true) in a script: "script data escape start".
    EscapeStart(bool),
    /// After `</`.
    RawEndOpen(Raw),
    RawEndName(Raw),
    /// In a name in an escaped script, which switches to the other kind of
    /// escaped text if it is `script`.
    EscapeSwitch(Raw),
    TagOpen,
    EndTagOpen,
    TagName,
    BeforeAttribute,
    AttributeName,
    AfterAttributeName,
    BeforeValue,
    Value(Quote),
    AfterValue,
    SelfClosing,
    /// After `<!`.
    MarkupOpen,
    BogusComment,
    Comment(Dashes),
    Doctype(InDoctype),
    Cdata,
    /// After `]` or `]]` (true).
    CdataEnd(bool),
    /// After `<?`.
    InstructionOpen,
    InstructionTarget,
    InstructionSpace,
    Instruction,
    /// After a `?` in it.
    InstructionEnd,
    Reference(InReference),
}

/// Remembers the names seen last, as making one means to look for it in a
/// table that all threads share.
struct Names {
    slots: Box<[LocalName; Names::SIZE]>,
    /// How many were looked for in that table since the last tag.
    looked_up: u64,
    /// How many of `slots` are in that table.
    shared: u64,
}

impl Names {
    const SIZE: usize = 256;
    fn new() -> Names {
        Names {
            slots: Box::new(std::array::from_fn(|_| LocalName::default())),
            looked_up: 0,
            shared: 0,
        }
    }

    #[inline]
    fn get(&mut self, name: &str) -> LocalName {
        let b = name.as_bytes();
        let n = b.len();
        if n == 0 {
            return LocalName::default();
        }
        let hash = usize::from(b[0])
            .wrapping_mul(31)
            .wrapping_add(usize::from(b[n - 1]))
            .wrapping_mul(31)
            .wrapping_add(usize::from(b[n / 2]))
            .wrapping_mul(7)
            .wrapping_add(n);
        let slot = &mut self.slots[hash % Names::SIZE];
        if &**slot != name {
            // Short names and those of HTML are not in that table.
            self.shared -= u64::from(slot.is_dynamic());
            *slot = LocalName::from(name);
            let shared = u64::from(slot.is_dynamic());
            self.looked_up += shared;
            self.shared += shared;
        }
        slot.clone()
    }
}

/// Up to so many attributes of a tag are compared with a new one. Real tags
/// hardly ever have more.
const FEW_ATTRIBUTES: usize = 32;

/// Longest name with capitals that is lowercased on the stack.
const SHORT_NAME: usize = 64;

pub(crate) struct Tokenizer<S: Receiver> {
    pub sink: S,
    /// The rest of the chunk, from `at` on, is not read.
    chunk: StrTendril,
    at: usize,
    /// Whether it contains zero bytes, which is rare.
    nulls: bool,
    state: State,
    /// Whether the last character was a carriage return, which already stands
    /// for a line feed that may follow.
    after_cr: bool,
    /// The script that the last tag completed.
    script: Option<S::Handle>,

    // The current tag.
    end_tag: bool,
    name: String,
    self_closing: bool,
    attributes: Vec<Attribute>,
    /// The names of all `attributes` if those are more than
    /// [`FEW_ATTRIBUTES`]; else left from another tag.
    seen: HashSet<String>,
    duplicates: bool,
    /// The current attribute, if `in_attribute`.
    attribute: String,
    value: String,
    in_attribute: bool,
    /// The name of the last start tag.
    last_start: LocalName,

    /// Input that has not turned out to be one thing or the other yet; the
    /// target of a processing instruction.
    pending: String,
    /// Also the data of a processing instruction.
    comment: String,
    doctype: Doctype,

    /// The state in which a character reference stands.
    outside: State,
    /// How much of `pending` is a name with this value.
    matched: usize,
    code: (u32, u32),

    names: Names,
    max_attributes: usize,
    /// Whether attributes were left out.
    pub dropped: bool,
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\n' | b'\t' | 0x0C)
}

/// The character for a number in a reference.
fn numbered(code: u32) -> char {
    // Bytes that were meant to be in windows-1252.
    const C1: [u16; 32] = [
        0x20AC, 0x81, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160,
        0x2039, 0x0152, 0x8D, 0x017D, 0x8F, 0x90, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013,
        0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x9D, 0x017E, 0x0178,
    ];
    let code = match code {
        0 => 0xFFFD,
        0x80..=0x9F => u32::from(C1[code as usize - 0x80]),
        c => c,
    };
    char::from_u32(code).unwrap_or('\u{FFFD}')
}

/// The characters of the reference at the start of `rest`, which follows a
/// `&`, and its length. `None` if that takes a closer look; no characters if
/// the `&` stands for itself.
fn plain_reference(rest: &str, in_attribute: bool) -> Option<((u32, u32), usize)> {
    let bytes = rest.as_bytes();
    let first = *bytes.first()?;
    if !first.is_ascii_alphanumeric() {
        return (first != b'#').then_some(((0, 0), 0));
    }
    let n = bytes.iter().take(40).position(|b| !b.is_ascii_alphanumeric())?;
    match bytes[n] {
        b';' => {
            let one = |c: char| Some(((c as u32, 0), n + 1));
            match &rest[..n] {
                "amp" => one('&'),
                "lt" => one('<'),
                "gt" => one('>'),
                "quot" => one('"'),
                "nbsp" => one('\u{A0}'),
                _ => {
                    let &code = NAMED_ENTITIES.get(&rest[..=n])?;
                    (code.0 != 0).then_some((code, n + 1))
                }
            }
        }
        // As in `?a=1&copy=2`.
        b'=' if in_attribute => Some(((0, 0), 0)),
        _ => None,
    }
}

fn push_code(code: (u32, u32), out: &mut String) {
    for c in [code.0, code.1] {
        if c != 0 {
            out.push(char::from_u32(c).unwrap_or('\u{FFFD}'));
        }
    }
}

impl<S: Receiver> Tokenizer<S> {
    /// `max_attributes` of a tag are kept; 0 means as many as can be stored.
    pub fn new(sink: S, max_attributes: usize) -> Self {
        Tokenizer {
            sink,
            chunk: StrTendril::new(),
            at: 0,
            nulls: false,
            state: State::Data,
            after_cr: false,
            script: None,
            end_tag: false,
            name: String::new(),
            self_closing: false,
            attributes: Vec::new(),
            seen: HashSet::new(),
            duplicates: false,
            attribute: String::new(),
            value: String::new(),
            in_attribute: false,
            last_start: LocalName::default(),
            pending: String::new(),
            comment: String::new(),
            doctype: Doctype::default(),
            outside: State::Data,
            matched: 0,
            code: (0, 0),
            names: Names::new(),
            max_attributes: match max_attributes {
                0 => usize::from(u16::MAX),
                n => n.min(usize::from(u16::MAX)),
            },
            dropped: false,
        }
    }

    pub fn set_state(&mut self, state: State) {
        self.state = state;
    }

    pub fn set_last_start_tag(&mut self, name: &str) {
        self.last_start = LocalName::from(name);
    }

    /// Gives the next chunk, after all of the last one is read.
    pub fn set_chunk(&mut self, chunk: StrTendril) {
        self.nulls = memchr(0, chunk.as_bytes()).is_some();
        (self.chunk, self.at) = (chunk, 0);
    }

    /// Reads the chunk. Returns the script if a tag completed one that blocks
    /// the parser; the next call reads the rest of the chunk then.
    pub fn resume(&mut self) -> Option<S::Handle> {
        let chunk = std::mem::take(&mut self.chunk);
        self.run(&chunk);
        let script = self.script.take();
        if self.at < chunk.len() {
            self.chunk = chunk;
        } else {
            self.at = 0;
        }
        script
    }

    /// Drops what is left of the chunk and returns its length in bytes.
    pub fn take_back(&mut self) -> usize {
        let left = self.chunk.len() - self.at;
        (self.chunk, self.at) = (StrTendril::new(), 0);
        left
    }

    // ----- input -----

    /// The next byte, with line ends as `\n`.
    #[inline]
    fn next(&mut self, c: &str) -> Option<u8> {
        loop {
            let b = *c.as_bytes().get(self.at)?;
            self.at += 1;
            match b {
                b'\n' if self.after_cr => self.after_cr = false,
                b'\r' => {
                    self.after_cr = true;
                    return Some(b'\n');
                }
                _ => {
                    self.after_cr = false;
                    return Some(b);
                }
            }
        }
    }

    /// Reads the last byte again.
    #[inline]
    fn again(&mut self, state: State) {
        self.at -= 1;
        self.state = state;
    }

    /// The input up to a zero byte, a carriage return or one that `stop`
    /// agrees to. Such are always ASCII, so this cuts no character.
    #[inline]
    fn until<'c>(&mut self, c: &'c str, stop: impl Fn(u8) -> bool) -> &'c str {
        if std::mem::take(&mut self.after_cr) && c.as_bytes().get(self.at) == Some(&b'\n') {
            self.at += 1;
        }
        let from = self.at;
        let rest = &c.as_bytes()[from..];
        let n = rest.iter().position(|&b| b == 0 || b == b'\r' || stop(b));
        self.at += n.unwrap_or(rest.len());
        &c[from..self.at]
    }

    /// The first `a`, `b`, carriage return or zero byte from here on, or the
    /// end.
    #[inline]
    fn find(&self, bytes: &[u8], a: u8, b: u8) -> usize {
        let rest = &bytes[self.at..];
        let found = if self.nulls {
            rest.iter().position(|&x| x == a || x == b || x == b'\r' || x == 0)
        } else {
            memchr3(a, b, b'\r', rest)
        };
        found.map_or(bytes.len(), |n| self.at + n)
    }

    // ----- output -----

    fn send(&mut self, token: Token) {
        match self.sink.process_token(token, 1) {
            TokenSinkResult::Continue | TokenSinkResult::EncodingIndicator(_) => {}
            TokenSinkResult::Script(script) => {
                self.state = State::Data;
                self.script = Some(script);
            }
            TokenSinkResult::Plaintext => self.state = State::Plaintext,
            TokenSinkResult::RawData(kind) => self.state = State::Raw(Raw::from(kind)),
        }
    }

    fn send_text(&mut self, text: StrTendril) {
        if !text.is_empty() {
            self.send(Token::CharacterTokens(text));
        }
    }

    fn send_str(&mut self, text: &str) {
        self.send_text(StrTendril::from_slice(text));
    }

    fn send_part(&mut self, c: &StrTendril, from: usize, to: usize) {
        if to > from {
            self.send_text(c.subtendril(from as u32, (to - from) as u32));
        }
    }

    fn send_comment(&mut self) {
        self.state = State::Data;
        let text = StrTendril::from_slice(&self.comment);
        self.comment.clear();
        self.send(Token::CommentToken(text));
    }

    fn send_instruction(&mut self) {
        self.sink.processing_instruction(&self.pending);
        self.send_comment();
    }

    fn send_doctype(&mut self) {
        self.state = State::Data;
        let doctype = std::mem::take(&mut self.doctype);
        self.send(Token::DoctypeToken(doctype));
    }

    // ----- tags -----

    fn begin_tag(&mut self, end: bool) {
        self.end_tag = end;
        self.name.clear();
        self.self_closing = false;
        self.attributes.clear();
        self.duplicates = false;
        self.in_attribute = false;
        self.state = State::TagName;
    }

    fn begin_attribute(&mut self) {
        self.end_attribute();
        self.in_attribute = true;
        self.attribute.clear();
        self.value.clear();
        self.state = State::AttributeName;
    }

    fn end_attribute(&mut self) {
        if !std::mem::take(&mut self.in_attribute) || self.end_tag {
            return;
        }
        if self.attributes.len() >= self.max_attributes {
            self.dropped = true;
            return;
        }
        if self.attributes.len() > FEW_ATTRIBUTES && self.seen.contains(&self.attribute) {
            self.duplicates = true;
            return;
        }
        let name = self.names.get(&self.attribute);
        let value = StrTendril::from_slice(&self.value);
        self.add_attribute(name, value);
    }

    #[inline]
    fn add_attribute(&mut self, name: LocalName, value: StrTendril) {
        let n = self.attributes.len();
        // If there are more, the caller has looked.
        if n <= FEW_ATTRIBUTES {
            steps::add(n);
            if self.attributes.iter().any(|a| a.name.local == name) {
                self.duplicates = true;
                return;
            }
        }
        let name = QualName::new(None, ns!(), name);
        self.attributes.push(Attribute { name, value });
        if n >= FEW_ATTRIBUTES {
            self.remember_name();
        }
    }

    /// Keeps `seen` up to date after an attribute was added.
    #[cold]
    fn remember_name(&mut self) {
        let mut new = &self.attributes[..];
        if new.len() == FEW_ATTRIBUTES + 1 {
            self.seen.clear();
        } else {
            new = &new[new.len() - 1..];
        }
        self.seen.extend(new.iter().map(|a| a.name.local.to_string()));
    }

    /// Whether a tag with many attributes has one with this name, in any case.
    #[cold]
    fn is_repeated(&self, name: &str) -> bool {
        if name.bytes().any(|b| b.is_ascii_uppercase()) {
            self.seen.contains(&name.to_ascii_lowercase())
        } else {
            self.seen.contains(name)
        }
    }

    /// At the `>`.
    fn send_tag(&mut self) {
        self.end_attribute();
        let name = self.names.get(&self.name);
        self.send_tag_named(name);
    }

    #[inline]
    fn send_tag_named(&mut self, name: LocalName) {
        self.state = State::Data;
        let looked_up = std::mem::take(&mut self.names.looked_up);
        if looked_up > 0 {
            self.sink.looked_up_names(looked_up, self.names.shared);
        }
        let kind = if self.end_tag {
            TagKind::EndTag
        } else {
            self.last_start = name.clone();
            TagKind::StartTag
        };
        let tag = Tag {
            kind,
            name,
            self_closing: self.self_closing,
            attrs: std::mem::take(&mut self.attributes),
            had_duplicate_attributes: self.duplicates,
        };
        self.send(Token::TagToken(tag));
    }

    #[inline]
    fn lowercase_name(&mut self, name: &str) -> Option<LocalName> {
        if !name.bytes().any(|b| b.is_ascii_uppercase()) {
            return Some(self.names.get(name));
        }
        let mut buffer = [0; SHORT_NAME];
        let buffer = buffer.get_mut(..name.len())?;
        buffer.copy_from_slice(name.as_bytes());
        buffer.make_ascii_lowercase();
        Some(self.names.get(std::str::from_utf8(buffer).ok()?))
    }

    /// Reads a tag that begins at `self.at` if it is ordinary and complete in
    /// the chunk. `None` if not; then nothing was read.
    #[inline]
    fn whole_tag(&mut self, c: &StrTendril) -> Option<()> {
        let bytes = c.as_bytes();
        let mut i = self.at + 1;
        let end_tag = *bytes.get(i)? == b'/';
        i += usize::from(end_tag);
        let from = i;
        if !bytes.get(i)?.is_ascii_alphabetic() {
            return None;
        }
        loop {
            match *bytes.get(i)? {
                b'>' | b'/' | b' ' | b'\n' | b'\t' | 0x0C | b'\r' => break,
                0 => return None,
                _ => i += 1,
            }
        }
        let name = self.lowercase_name(&c[from..i])?;
        self.attributes.clear();
        self.duplicates = false;
        let mut self_closing = false;
        loop {
            match *bytes.get(i)? {
                b'>' => break,
                b' ' | b'\n' | b'\t' | 0x0C | b'\r' => i += 1,
                b'/' => {
                    i += 1;
                    self_closing = *bytes.get(i)? == b'>';
                }
                b'=' | 0 => return None,
                _ => {
                    let from = i;
                    loop {
                        match *bytes.get(i)? {
                            b'=' | b'>' | b'/' | b' ' | b'\n' | b'\t' | 0x0C | b'\r' => break,
                            0 => return None,
                            _ => i += 1,
                        }
                    }
                    let name = &c[from..i];
                    while matches!(*bytes.get(i)?, b' ' | b'\n' | b'\t' | 0x0C | b'\r') {
                        i += 1;
                    }
                    let mut value = StrTendril::new();
                    if bytes[i] == b'=' {
                        i += 1;
                        while matches!(*bytes.get(i)?, b' ' | b'\n' | b'\t' | 0x0C | b'\r') {
                            i += 1;
                        }
                        let from;
                        let to;
                        match bytes[i] {
                            b'>' => return None,
                            quote @ (b'"' | b'\'') => {
                                from = i + 1;
                                to = from + memchr(quote, &bytes[from..])?;
                                i = to + 1;
                            }
                            _ => {
                                from = i;
                                while !matches!(
                                    *bytes.get(i)?,
                                    b'>' | b' ' | b'\n' | b'\t' | 0x0C | b'\r'
                                ) {
                                    i += 1;
                                }
                                to = i;
                            }
                        }
                        value = self.whole_value(c, from, to)?;
                    }
                    if end_tag {
                        continue;
                    }
                    if self.attributes.len() >= self.max_attributes {
                        self.dropped = true;
                        continue;
                    }
                    if self.attributes.len() > FEW_ATTRIBUTES && self.is_repeated(name) {
                        self.duplicates = true;
                        continue;
                    }
                    let name = self.lowercase_name(name)?;
                    self.add_attribute(name, value);
                }
            }
        }
        self.at = i + 1;
        (self.end_tag, self.self_closing) = (end_tag, self_closing);
        self.send_tag_named(name);
        Some(())
    }

    #[inline]
    fn whole_value(&self, c: &StrTendril, from: usize, to: usize) -> Option<StrTendril> {
        let value = &c[from..to];
        let special = value
            .bytes()
            .fold(0u8, |s, b| s | u8::from(b == 0 || b == b'\r') | u8::from(b == b'&') << 1);
        match special {
            0 => Some(c.subtendril(from as u32, (to - from) as u32)),
            2 => {
                let mut out = StrTendril::with_capacity(value.len() as u32);
                let mut rest = value;
                while let Some(n) = memchr(b'&', rest.as_bytes()) {
                    out.push_slice(&rest[..n]);
                    rest = &rest[n + 1..];
                    if rest.is_empty() {
                        out.push_char('&');
                        break;
                    }
                    let (code, used) = plain_reference(rest, true)?;
                    if used == 0 {
                        out.push_char('&');
                    }
                    for c in [code.0, code.1] {
                        if c != 0 {
                            out.push_char(char::from_u32(c)?);
                        }
                    }
                    rest = &rest[used..];
                }
                out.push_slice(rest);
                Some(out)
            }
            _ => None,
        }
    }

    // ----- states -----

    /// Reads to the end of the chunk or of a script.
    fn run(&mut self, c: &StrTendril) {
        while self.at < c.len() && self.script.is_none() {
            match self.state {
                State::Data => self.data(c),
                State::Plaintext => {
                    let text = self.until(c, |_| false);
                    self.send_str(text);
                    self.replace_null(c);
                }
                State::Raw(raw) => self.raw(c, raw),
                State::Reference(at) => self.reference(c, at),
                State::Doctype(at) => self.doctype(c, at),
                State::Comment(at) => self.comment(c, at),
                State::TagOpen | State::EndTagOpen | State::TagName => self.tag(c),
                State::BeforeAttribute
                | State::AttributeName
                | State::AfterAttributeName
                | State::BeforeValue
                | State::Value(_)
                | State::AfterValue
                | State::SelfClosing => self.in_tag(c),
                State::RawDash(..)
                | State::RawLess(_)
                | State::EscapeStart(_)
                | State::RawEndOpen(_)
                | State::RawEndName(_)
                | State::EscapeSwitch(_) => self.in_raw(c),
                _ => self.markup(c),
            }
        }
    }

    fn data(&mut self, c: &StrTendril) {
        let bytes = c.as_bytes();
        if std::mem::take(&mut self.after_cr) && bytes[self.at] == b'\n' {
            self.at += 1;
            return;
        }
        let from = self.at;
        let to = self.find(bytes, b'<', b'&');
        self.at = to;
        self.send_part(c, from, to);
        if to == bytes.len() {
            return;
        }
        match bytes[to] {
            b'<' => {
                if self.whole_tag(c).is_some() || self.whole_comment(c).is_some() {
                    return;
                }
                self.at += 1;
                self.state = State::TagOpen;
            }
            b'&' => self.begin_reference(c),
            b'\r' if bytes.get(to + 1) == Some(&b'\n') => self.at += 1,
            b'\r' => {
                self.at += 1;
                self.after_cr = true;
                self.send_str("\n");
            }
            _ => {
                self.at += 1;
                self.send(Token::NullCharacterToken);
            }
        }
    }

    /// The same as [`Tokenizer::whole_tag`], for comments.
    fn whole_comment(&mut self, c: &StrTendril) -> Option<()> {
        let rest = c[self.at..].strip_prefix("<!--")?;
        let text = &rest[..memmem::find(rest.as_bytes(), b"-->")?];
        if text.starts_with('>')
            || text.starts_with("->")
            || text.contains("--!>")
            || memchr2(0, b'\r', text.as_bytes()).is_some()
        {
            return None;
        }
        let from = self.at + 4;
        self.at = from + text.len() + 3;
        self.send(Token::CommentToken(c.subtendril(from as u32, text.len() as u32)));
        Some(())
    }

    /// After [`Tokenizer::until`] in text without special meaning for zero
    /// bytes and line ends.
    fn replace_null(&mut self, c: &str) {
        match self.next(c) {
            Some(0) => self.send_str("\u{FFFD}"),
            Some(b) => self.send_str(char::from(b).encode_utf8(&mut [0; 4])),
            None => {}
        }
    }

    /// The end of the text that has nothing special for an element with raw
    /// text, or of the chunk.
    fn raw(&mut self, c: &StrTendril, raw: Raw) {
        let bytes = c.as_bytes();
        let from = self.at;
        if std::mem::take(&mut self.after_cr) && bytes[from] == b'\n' {
            self.at += 1;
            return;
        }
        let other = match raw {
            Raw::Rcdata => b'&',
            Raw::Rawtext | Raw::Script => b'<',
            Raw::Escaped | Raw::DoubleEscaped => b'-',
        };
        let to = self.find(bytes, b'<', other);
        self.send_part(c, from, to);
        self.at = to;
        match self.next(c) {
            Some(b'<') => self.state = State::RawLess(raw),
            Some(b'&') => {
                self.at -= 1;
                self.begin_reference(c);
            }
            Some(b'-') => {
                self.state = State::RawDash(raw, false);
                self.send_str("-");
            }
            Some(0) => self.send_str("\u{FFFD}"),
            Some(_) => self.send_str("\n"),
            None => {}
        }
    }

    fn in_raw(&mut self, c: &str) {
        let Some(b) = self.next(c) else { return };
        match self.state {
            State::RawDash(raw, two) => match b {
                b'-' => {
                    self.state = State::RawDash(raw, true);
                    self.send_str("-");
                }
                b'<' => self.state = State::RawLess(raw),
                b'>' if two => {
                    self.state = State::Raw(Raw::Script);
                    self.send_str(">");
                }
                _ => self.again(State::Raw(raw)),
            },
            State::RawLess(Raw::DoubleEscaped) => {
                if b == b'/' {
                    self.pending.clear();
                    self.state = State::EscapeSwitch(Raw::DoubleEscaped);
                    self.send_str("</");
                } else {
                    self.again(State::Raw(Raw::DoubleEscaped));
                    self.send_str("<");
                }
            }
            State::RawLess(raw) => match b {
                b'/' => self.state = State::RawEndOpen(raw),
                b'!' if raw == Raw::Script => {
                    self.state = State::EscapeStart(false);
                    self.send_str("<!");
                }
                _ if raw == Raw::Escaped && b.is_ascii_alphabetic() => {
                    self.pending.clear();
                    self.again(State::EscapeSwitch(Raw::Escaped));
                    self.send_str("<");
                }
                _ => {
                    self.again(State::Raw(raw));
                    self.send_str("<");
                }
            },
            State::EscapeStart(dash) => {
                if b == b'-' {
                    self.state = if dash {
                        State::RawDash(Raw::Escaped, true)
                    } else {
                        State::EscapeStart(true)
                    };
                    self.send_str("-");
                } else {
                    self.again(State::Raw(Raw::Script));
                }
            }
            State::RawEndOpen(raw) => {
                if b.is_ascii_alphabetic() {
                    self.pending.clear();
                    self.again(State::RawEndName(raw));
                } else {
                    self.again(State::Raw(raw));
                    self.send_str("</");
                }
            }
            State::RawEndName(raw) => {
                if b.is_ascii_alphabetic() {
                    if self.pending.len() <= self.last_start.len() {
                        self.pending.push(char::from(b));
                        return;
                    }
                } else if (is_space(b) || b == b'/' || b == b'>')
                    && self.pending.eq_ignore_ascii_case(&self.last_start)
                {
                    self.begin_tag(true);
                    self.pending.make_ascii_lowercase();
                    std::mem::swap(&mut self.name, &mut self.pending);
                    match b {
                        b'>' => self.send_tag(),
                        b'/' => self.state = State::SelfClosing,
                        _ => self.state = State::BeforeAttribute,
                    }
                    return;
                }
                // No such tag, so it is text.
                self.again(State::Raw(raw));
                self.send_pending("</");
            }
            State::EscapeSwitch(raw) => {
                if b.is_ascii_alphabetic() {
                    if self.pending.len() < 7 {
                        self.pending.push(char::from(b.to_ascii_lowercase()));
                    }
                } else if is_space(b) || b == b'/' || b == b'>' {
                    self.state = State::Raw(match raw {
                        _ if self.pending != "script" => raw,
                        Raw::Escaped => Raw::DoubleEscaped,
                        _ => Raw::Escaped,
                    });
                } else {
                    return self.again(State::Raw(raw));
                }
                self.send_str(char::from(b).encode_utf8(&mut [0; 4]));
            }
            _ => {}
        }
    }

    /// Sends `before` and what is pending as text.
    fn send_pending(&mut self, before: &str) {
        let mut text = StrTendril::from_slice(before);
        text.push_slice(&self.pending);
        self.pending.clear();
        self.send_text(text);
    }

    fn tag(&mut self, c: &str) {
        if self.state == State::TagName {
            let part = self.until(c, |b| is_space(b) || b == b'/' || b == b'>');
            let from = self.name.len();
            self.name.push_str(part);
            self.name[from..].make_ascii_lowercase();
        }
        let Some(b) = self.next(c) else { return };
        match self.state {
            State::TagOpen => match b {
                b'!' => {
                    self.pending.clear();
                    self.state = State::MarkupOpen;
                }
                b'/' => self.state = State::EndTagOpen,
                b'?' => {
                    self.pending.clear();
                    self.state = State::InstructionOpen;
                }
                _ if b.is_ascii_alphabetic() => {
                    self.begin_tag(false);
                    self.at -= 1;
                }
                _ => {
                    self.again(State::Data);
                    self.send_str("<");
                }
            },
            State::EndTagOpen => match b {
                b'>' => self.state = State::Data,
                _ if b.is_ascii_alphabetic() => {
                    self.begin_tag(true);
                    self.at -= 1;
                }
                _ => {
                    self.comment.clear();
                    self.again(State::BogusComment);
                }
            },
            _ => match b {
                0 => self.name.push('\u{FFFD}'),
                b'/' => self.state = State::SelfClosing,
                b'>' => self.send_tag(),
                _ => self.state = State::BeforeAttribute,
            },
        }
    }

    fn in_tag(&mut self, c: &str) {
        match self.state {
            State::AttributeName => {
                let part = self.until(c, |b| is_space(b) || matches!(b, b'/' | b'>' | b'='));
                let from = self.attribute.len();
                self.attribute.push_str(part);
                self.attribute[from..].make_ascii_lowercase();
            }
            State::Value(Quote::None) => {
                let part = self.until(c, |b| is_space(b) || matches!(b, b'&' | b'>'));
                self.value.push_str(part);
            }
            State::Value(quote) => {
                let end = quote.byte();
                let part = self.until(c, |b| b == end || b == b'&');
                self.value.push_str(part);
            }
            _ => {}
        }
        let Some(b) = self.next(c) else { return };
        match self.state {
            State::BeforeAttribute | State::AfterAttributeName => match b {
                b'/' => self.state = State::SelfClosing,
                b'>' => self.send_tag(),
                b'=' if self.state == State::AfterAttributeName => self.state = State::BeforeValue,
                b'=' => {
                    self.begin_attribute();
                    self.attribute.push('=');
                }
                _ if is_space(b) => {}
                _ => {
                    self.begin_attribute();
                    self.at -= 1;
                }
            },
            State::AttributeName => match b {
                0 => self.attribute.push('\u{FFFD}'),
                b'=' => self.state = State::BeforeValue,
                _ => self.again(State::AfterAttributeName),
            },
            State::BeforeValue => match b {
                b'"' => self.state = State::Value(Quote::Double),
                b'\'' => self.state = State::Value(Quote::Single),
                b'>' => self.send_tag(),
                _ if is_space(b) => {}
                _ => self.again(State::Value(Quote::None)),
            },
            State::Value(quote) => match b {
                0 => self.value.push('\u{FFFD}'),
                b'&' => {
                    self.at -= 1;
                    self.begin_reference(c);
                }
                b'>' if quote == Quote::None => self.send_tag(),
                _ if quote == Quote::None => self.state = State::BeforeAttribute,
                b'\n' => self.value.push('\n'),
                _ => self.state = State::AfterValue,
            },
            State::AfterValue => match b {
                b'/' => self.state = State::SelfClosing,
                b'>' => self.send_tag(),
                _ if is_space(b) => self.state = State::BeforeAttribute,
                _ => self.again(State::BeforeAttribute),
            },
            _ => {
                if b == b'>' {
                    self.self_closing = true;
                    self.send_tag();
                } else {
                    self.again(State::BeforeAttribute);
                }
            }
        }
    }

    fn markup(&mut self, c: &str) {
        match self.state {
            State::BogusComment => {
                let text = self.until(c, |b| b == b'>');
                self.comment.push_str(text);
            }
            State::Instruction => {
                let text = self.until(c, |b| b == b'>' || b == b'?');
                self.comment.push_str(text);
            }
            State::Cdata => {
                let text = self.until(c, |b| b == b']');
                self.send_str(text);
            }
            _ => {}
        }
        let Some(b) = self.next(c) else { return };
        match self.state {
            State::MarkupOpen => {
                self.pending.push(char::from(b));
                let is = |s: &str| {
                    let n = self.pending.len();
                    n <= s.len() && self.pending.eq_ignore_ascii_case(&s[..n])
                };
                let (comment, doctype) = (is("--"), is("doctype"));
                let cdata = "[CDATA[".starts_with(&self.pending[..]);
                match self.pending.len() {
                    2 if comment => {
                        self.comment.clear();
                        self.state = State::Comment(Dashes::Start);
                    }
                    7 if doctype => {
                        self.doctype = Doctype::default();
                        self.state = State::Doctype(InDoctype::BeforeName);
                    }
                    7 if cdata && self.sink.adjusted_current_node_present_but_not_in_html_namespace() => {
                        self.state = State::Cdata;
                    }
                    7 if cdata => self.pending_to_comment(""),
                    _ if comment || doctype || cdata => {}
                    _ => {
                        self.pending.pop();
                        self.at -= 1;
                        self.pending_to_comment("");
                    }
                }
            }
            State::BogusComment => match b {
                b'>' => self.send_comment(),
                0 => self.comment.push('\u{FFFD}'),
                _ => self.comment.push('\n'),
            },
            State::Cdata => match b {
                b']' => self.state = State::CdataEnd(false),
                0 => self.send(Token::NullCharacterToken),
                _ => self.send_str("\n"),
            },
            State::CdataEnd(two) => match b {
                b']' if two => self.send_str("]"),
                b']' => self.state = State::CdataEnd(true),
                b'>' if two => self.state = State::Data,
                _ => {
                    self.again(State::Cdata);
                    self.send_str(if two { "]]" } else { "]" });
                }
            },
            State::InstructionOpen => {
                self.at -= 1;
                if b.is_ascii_alphabetic() || b == b'_' {
                    self.state = State::InstructionTarget;
                } else {
                    self.pending_to_comment("?");
                }
            }
            State::InstructionTarget => {
                if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
                    self.pending.push(char::from(b));
                    return;
                }
                self.at -= 1;
                let reserved = ["xml", "xml-stylesheet"]
                    .iter()
                    .any(|s| self.pending.eq_ignore_ascii_case(s));
                if reserved || !(is_space(b) || b == b'?' || b == b'>') {
                    self.pending_to_comment("?");
                } else {
                    self.comment.clear();
                    self.state = State::InstructionSpace;
                }
            }
            State::InstructionSpace => {
                if !is_space(b) {
                    self.again(State::Instruction);
                }
            }
            State::Instruction => match b {
                b'?' => self.state = State::InstructionEnd,
                b'>' => self.send_instruction(),
                _ => self.comment.push(char::from(b)),
            },
            State::InstructionEnd => {
                if b == b'>' {
                    self.send_instruction();
                } else {
                    self.comment.push('?');
                    self.again(State::Instruction);
                }
            }
            _ => {}
        }
    }

    /// What is pending turns out to be the beginning of a bogus comment.
    fn pending_to_comment(&mut self, before: &str) {
        self.comment.clear();
        self.comment.push_str(before);
        self.comment.push_str(&self.pending);
        self.state = State::BogusComment;
    }

    fn comment(&mut self, c: &str, at: Dashes) {
        if at == Dashes::None {
            let text = self.until(c, |b| b == b'-');
            self.comment.push_str(text);
        }
        let Some(b) = self.next(c) else { return };
        // The states about `<` in a comment only serve to report errors.
        self.state = State::Comment(match (at, b) {
            (Dashes::Start | Dashes::StartDash | Dashes::Two | Dashes::Bang, b'>') => {
                return self.send_comment();
            }
            (Dashes::Start, b'-') => Dashes::StartDash,
            (Dashes::StartDash, b'-') => Dashes::Two,
            (Dashes::None, b'-') => Dashes::One,
            (Dashes::One, b'-') => Dashes::Two,
            (Dashes::Two, b'-') => {
                self.comment.push('-');
                Dashes::Two
            }
            (Dashes::Two, b'!') => Dashes::Bang,
            (Dashes::Bang, b'-') => {
                self.comment.push_str("--!");
                Dashes::One
            }
            (Dashes::None, 0) => {
                self.comment.push('\u{FFFD}');
                Dashes::None
            }
            (Dashes::None, _) => {
                self.comment.push('\n');
                Dashes::None
            }
            _ => {
                self.comment.push_str(match at {
                    Dashes::StartDash | Dashes::One => "-",
                    Dashes::Two => "--",
                    Dashes::Bang => "--!",
                    _ => "",
                });
                self.at -= 1;
                Dashes::None
            }
        });
    }

    fn doctype(&mut self, c: &str, at: InDoctype) {
        fn push(to: &mut Option<StrTendril>, part: &str) {
            to.get_or_insert_with(StrTendril::new).push_slice(part);
        }
        match at {
            InDoctype::Name => {
                let part = self.until(c, |b| is_space(b) || b == b'>');
                push(&mut self.doctype.name, &part.to_ascii_lowercase());
            }
            InDoctype::Id(system, quote) => {
                let end = quote.byte();
                let part = self.until(c, |b| b == end || b == b'>');
                push(self.doctype_id(system), part);
            }
            InDoctype::Bogus => {
                self.until(c, |b| b == b'>');
            }
            _ => {}
        }
        let Some(b) = self.next(c) else { return };
        let quote = match b {
            b'"' => Some(Quote::Double),
            b'\'' => Some(Quote::Single),
            _ => None,
        };
        let next = match at {
            InDoctype::Bogus if b == b'>' => return self.send_doctype(),
            InDoctype::Bogus => at,
            InDoctype::BeforeName if is_space(b) => at,
            InDoctype::BeforeName if b != b'>' => {
                self.at -= 1;
                InDoctype::Name
            }
            InDoctype::Name if b == 0 => {
                push(&mut self.doctype.name, "\u{FFFD}");
                at
            }
            InDoctype::Id(system, _) if b == 0 => {
                push(self.doctype_id(system), "\u{FFFD}");
                at
            }
            InDoctype::Id(system, _) if b == b'\n' => {
                push(self.doctype_id(system), "\n");
                at
            }
            InDoctype::Id(system, _) if b != b'>' => InDoctype::AfterId(system),
            _ if b == b'>' => {
                // Fine after the name and after an identifier.
                self.doctype.force_quirks |= !matches!(
                    at,
                    InDoctype::Name | InDoctype::AfterName | InDoctype::AfterId(_)
                ) || !self.pending.is_empty() && at == InDoctype::AfterName;
                return self.send_doctype();
            }
            InDoctype::Name => {
                self.pending.clear();
                InDoctype::AfterName
            }
            InDoctype::AfterName if self.pending.is_empty() && is_space(b) => at,
            InDoctype::AfterName => {
                // Six characters make the keyword.
                self.pending.push(char::from(b.to_ascii_uppercase()));
                match &self.pending[..] {
                    "PUBLIC" => InDoctype::BeforeId(false),
                    "SYSTEM" => InDoctype::BeforeId(true),
                    p if b.is_ascii() && ("PUBLIC".starts_with(p) || "SYSTEM".starts_with(p)) => at,
                    _ => self.bogus_doctype(),
                }
            }
            InDoctype::BeforeId(_) | InDoctype::AfterId(_) if is_space(b) => at,
            InDoctype::BeforeId(system) => match quote {
                Some(q) => {
                    push(self.doctype_id(system), "");
                    InDoctype::Id(system, q)
                }
                None => self.bogus_doctype(),
            },
            InDoctype::AfterId(false) => match quote {
                Some(q) => {
                    push(self.doctype_id(true), "");
                    InDoctype::Id(true, q)
                }
                None => self.bogus_doctype(),
            },
            // What follows the system identifier does not matter.
            InDoctype::AfterId(true) => {
                self.at -= 1;
                InDoctype::Bogus
            }
            _ => at,
        };
        self.state = State::Doctype(next);
    }

    fn doctype_id(&mut self, system: bool) -> &mut Option<StrTendril> {
        if system {
            &mut self.doctype.system_id
        } else {
            &mut self.doctype.public_id
        }
    }

    /// Reads the last byte again as part of a bogus doctype.
    fn bogus_doctype(&mut self) -> InDoctype {
        self.at -= 1;
        self.doctype.force_quirks = true;
        InDoctype::Bogus
    }

    // ----- character references -----

    /// At a `&`.
    fn begin_reference(&mut self, c: &str) {
        let in_attribute = matches!(self.state, State::Value(_));
        self.at += 1;
        if let Some((code, used)) = plain_reference(&c[self.at..], in_attribute) {
            self.at += used;
            if used == 0 {
                self.add_referenced("&");
            } else {
                self.add_code(code);
            }
            return;
        }
        self.outside = self.state;
        self.pending.clear();
        (self.matched, self.code) = (0, (0, 0));
        self.state = State::Reference(InReference::Named);
    }

    /// Adds to the text or attribute in which the reference stands.
    fn add_referenced(&mut self, text: &str) {
        if matches!(self.state, State::Value(_)) {
            self.value.push_str(text);
        } else {
            self.send_str(text);
        }
    }

    fn add_code(&mut self, code: (u32, u32)) {
        let mut text = String::new();
        push_code(code, &mut text);
        self.add_referenced(&text);
    }

    fn reference(&mut self, c: &str, at: InReference) {
        let Some(b) = self.next(c) else { return };
        match at {
            InReference::Named => {
                if b == b'#' && self.pending.is_empty() {
                    self.pending.push('#');
                    self.state = State::Reference(InReference::NumberStart);
                    return;
                }
                if b.is_ascii_alphanumeric() || b == b';' {
                    self.pending.push(char::from(b));
                    if let Some(&code) = NAMED_ENTITIES.get(&self.pending[..]) {
                        if code.0 != 0 {
                            (self.matched, self.code) = (self.pending.len(), code);
                        }
                        return;
                    }
                    self.pending.pop();
                }
                self.at -= 1;
                self.end_name(Some(b));
            }
            InReference::NumberStart if b == b'x' || b == b'X' => {
                self.pending.push(char::from(b));
                self.state = State::Reference(InReference::HexStart);
            }
            InReference::NumberStart | InReference::Decimal if b.is_ascii_digit() => {
                self.code.0 = self.code.0.saturating_mul(10).saturating_add(u32::from(b - b'0'));
                self.state = State::Reference(InReference::Decimal);
            }
            InReference::HexStart | InReference::Hex if b.is_ascii_hexdigit() => {
                let digit = char::from(b).to_digit(16).unwrap_or(0);
                self.code.0 = self.code.0.saturating_mul(16).saturating_add(digit);
                self.state = State::Reference(InReference::Hex);
            }
            _ => {
                if b != b';' || matches!(at, InReference::NumberStart | InReference::HexStart) {
                    self.at -= 1;
                }
                self.end_number(at);
            }
        }
    }

    /// Ends a reference by name before `next`.
    fn end_name(&mut self, next: Option<u8>) {
        self.state = self.outside;
        let pending = std::mem::take(&mut self.pending);
        let after = pending.as_bytes().get(self.matched).copied().or(next);
        let complete = pending[..self.matched].ends_with(';');
        let no_reference = matches!(self.state, State::Value(_))
            && !complete
            && after.is_some_and(|b| b == b'=' || b.is_ascii_alphanumeric());
        let mut text = String::new();
        if self.matched == 0 || no_reference {
            text.push('&');
            text.push_str(&pending);
        } else {
            push_code(self.code, &mut text);
            text.push_str(&pending[self.matched..]);
        }
        self.add_referenced(&text);
        self.pending = pending;
    }

    fn end_number(&mut self, at: InReference) {
        self.state = self.outside;
        if matches!(at, InReference::NumberStart | InReference::HexStart) {
            let text = format!("&{}", self.pending);
            self.add_referenced(&text);
        } else {
            self.add_referenced(numbered(self.code.0).encode_utf8(&mut [0; 4]));
        }
    }

    /// Ends the input.
    pub fn end(&mut self) {
        if let State::Reference(at) = self.state {
            match at {
                InReference::Named => self.end_name(None),
                _ => self.end_number(at),
            }
        }
        match self.state {
            State::TagOpen | State::RawLess(_) => self.send_str("<"),
            State::EndTagOpen | State::RawEndOpen(_) => self.send_str("</"),
            State::RawEndName(_) => self.send_pending("</"),
            State::MarkupOpen => {
                self.pending_to_comment("");
                self.send_comment();
            }
            State::BogusComment | State::Comment(_) => self.send_comment(),
            State::Doctype(at) => {
                self.doctype.force_quirks |= at != InDoctype::Bogus;
                self.send_doctype();
            }
            State::CdataEnd(two) => self.send_str(if two { "]]" } else { "]" }),
            _ => {}
        }
        self.send(Token::EOFToken);
        self.sink.end();
    }
}

impl From<RawKind> for Raw {
    fn from(kind: RawKind) -> Raw {
        match kind {
            RawKind::Rcdata => Raw::Rcdata,
            RawKind::Rawtext => Raw::Rawtext,
            RawKind::ScriptData | RawKind::ScriptDataEscaped(_) => Raw::Script,
        }
    }
}

/// A token for tests of the tokenizer alone.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TestToken {
    /// Name, public and system identifier, and whether quirks are forced.
    Doctype(Option<String>, Option<String>, Option<String>, bool),
    /// Name, attributes and whether it closes itself.
    Start(String, Vec<(String, String)>, bool),
    End(String),
    Comment(String),
    Instruction(String, String),
    Text(String),
}

struct TestSink {
    tokens: std::cell::RefCell<Vec<TestToken>>,
    target: std::cell::RefCell<Option<String>>,
}

impl TokenSink for TestSink {
    type Handle = ();

    fn process_token(&self, token: Token, _line: u64) -> TokenSinkResult<()> {
        let mut out = self.tokens.borrow_mut();
        let string = |s: Option<StrTendril>| s.map(String::from);
        let token = match token {
            Token::CharacterTokens(s) => TestToken::Text(s.into()),
            Token::NullCharacterToken => TestToken::Text("\0".into()),
            Token::CommentToken(s) => match self.target.take() {
                Some(target) => TestToken::Instruction(target, s.into()),
                None => TestToken::Comment(s.into()),
            },
            Token::DoctypeToken(d) => TestToken::Doctype(
                string(d.name),
                string(d.public_id),
                string(d.system_id),
                d.force_quirks,
            ),
            Token::TagToken(t) if t.kind == TagKind::EndTag => TestToken::End(t.name.to_string()),
            Token::TagToken(t) => TestToken::Start(
                t.name.to_string(),
                t.attrs.into_iter().map(|a| (a.name.local.to_string(), a.value.into())).collect(),
                t.self_closing,
            ),
            Token::EOFToken | Token::ParseError(_) => return TokenSinkResult::Continue,
        };
        match (out.last_mut(), token) {
            (Some(TestToken::Text(all)), TestToken::Text(s)) => all.push_str(&s),
            (_, token) => out.push(token),
        }
        TokenSinkResult::Continue
    }
}

impl Receiver for TestSink {
    fn processing_instruction(&self, target: &str) {
        self.target.replace(Some(target.to_owned()));
    }
}

/// The tokens of `input`, read in pieces of about `piece` bytes, starting in
/// the state with this name in the standard.
#[doc(hidden)]
pub fn tokenize_for_tests(input: &str, state: &str, last_start_tag: Option<&str>, piece: usize) -> Vec<TestToken> {
    let sink = TestSink { tokens: Default::default(), target: Default::default() };
    let mut tokenizer = Tokenizer::new(sink, 0);
    tokenizer.set_state(match state {
        "PLAINTEXT state" => State::Plaintext,
        "RCDATA state" => State::Raw(Raw::Rcdata),
        "RAWTEXT state" => State::Raw(Raw::Rawtext),
        "Script data state" => State::Raw(Raw::Script),
        "CDATA section state" => State::Cdata,
        _ => State::Data,
    });
    tokenizer.set_last_start_tag(last_start_tag.unwrap_or(""));
    let mut rest = input;
    while !rest.is_empty() {
        let mut n = piece.clamp(1, rest.len());
        while !rest.is_char_boundary(n) {
            n += 1;
        }
        tokenizer.set_chunk(StrTendril::from_slice(&rest[..n]));
        let _ = tokenizer.resume();
        rest = &rest[n..];
    }
    tokenizer.end();
    tokenizer.sink.tokens.into_inner()
}
