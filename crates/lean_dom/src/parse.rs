//! HTML parsing: decodes the input, feeds it to the tokenizer and that to the
//! tree builder of `html5ever`, and builds a [`Document`].

use std::cell::Ref;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

use encoding_rs::{CoderResult, Decoder};
use html5ever::interface::{QuirksMode as ParserQuirks, TreeSink};
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states;
use html5ever::tree_builder::{TreeBuilder, TreeBuilderOpts};
use html5ever::LocalName;
use lean_sys::PageVec;

use crate::atom::atoms;
use crate::document::{Document, Namespace, NodeId, NodeKind, QuirksMode, DEFAULT_MAX_DEPTH};
use crate::encoding;
use crate::guard::{work_budget, Guard};
use crate::simple;
use crate::sink::{Handle, Sink};
use crate::tokenizer::{State, Tokenizer};

/// Bytes of decoded text handed to the parser at a time. Limits and the
/// caller's clock are looked at in between; 16 KB of ordinary markup take
/// about 0.15 ms.
const CHUNK: usize = 16 * 1024;

/// Fragments shorter than this do not look for repeated attribute values.
const SHARE_FROM: usize = 4096;

/// Options for [`parse_html_with`].
#[derive(Clone, Copy, Debug, Default)]
pub struct ParseOptions<'a> {
    /// Encoding label from outside the document, such as the `charset` of the
    /// `Content-Type` header. Unknown labels are ignored.
    pub encoding_hint: Option<&'a str>,
    /// With scripting on, `<noscript>` contents are kept as one text node;
    /// with it off (the default) they are parsed as markup.
    pub scripting: bool,
}

/// Limits that protect the parser and later stages from hostile input. The
/// defaults are far above what real pages need. In every field, 0 (or `None`)
/// means no limit.
///
/// `max_depth`, `max_attributes` and `max_attribute_bytes` change what they
/// apply to and the parse goes on. When any other limit is hit, the rest of
/// the input is ignored: the document holds what was parsed up to there, with
/// `<html>`, `<head>` and `<body>` as for any input, and
/// [`Document::parse_report`] says which limit it was. Limits are checked
/// between tokens, so they can be passed by what one token creates; only the
/// copies for `<selectedcontent>` end in the middle.
///
/// All limits but `deadline` are deterministic: the same input gives the same
/// document on every machine.
#[derive(Clone, Copy, Debug)]
pub struct ParseLimits {
    /// Elements nested deeper than this are re-parented to the ancestor at
    /// this depth (see [`Document::limit_depth`]). The default is
    /// [`DEFAULT_MAX_DEPTH`] (512), which [`parse_html`] and
    /// [`parse_html_with`] use.
    pub max_depth: usize,
    /// Nodes the parse may create, including those that the parser makes
    /// itself. Default: 8 million (about 0.5 GB).
    pub max_nodes: usize,
    /// Input bytes to read. Default: 512 MB.
    pub max_bytes: usize,
    /// Attributes per element; further ones are dropped. At most 65535 are
    /// stored even without a limit. Default: 4096.
    pub max_attributes: usize,
    /// Bytes of attribute names and values per element; attributes that do not
    /// fit are dropped. Default: 64 MB, enough for images in `data:` URLs.
    pub max_attribute_bytes: usize,
    /// Units of work per input byte, on top of 60 million units that every
    /// parse may use. A unit is about 1 ns: a step in one of the parser's
    /// lists, or 1/64 of the cost of a node. Real pages use 2 to 6 units per
    /// byte. This is what ends markup that is misnested so that each tag costs
    /// thousands of steps or creates hundreds of nodes. Default: 24.
    pub max_work_per_byte: usize,
    /// When to give up. Default: `None`. To merely pause, use
    /// [`HtmlParser::run`].
    pub deadline: Option<Instant>,
}

impl Default for ParseLimits {
    fn default() -> Self {
        ParseLimits {
            max_depth: DEFAULT_MAX_DEPTH,
            max_nodes: 8_000_000,
            max_bytes: 512 << 20,
            max_attributes: 4096,
            max_attribute_bytes: 64 << 20,
            max_work_per_byte: 24,
            deadline: None,
        }
    }
}

/// Why a parse ended before the end of its input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LimitHit {
    /// [`ParseLimits::max_nodes`]
    Nodes,
    /// [`ParseLimits::max_bytes`]
    Bytes,
    /// [`ParseLimits::max_work_per_byte`]
    Work,
    /// [`ParseLimits::deadline`]
    Deadline,
    /// The flag given to [`HtmlParser::cancel_with`] was set.
    Cancelled,
}

/// What the [`ParseLimits`] did during a parse.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ParseReport {
    /// The limit that ended the parse early. `None` if all input was read.
    pub stopped: Option<LimitHit>,
    /// Whether an element had too many or too long attributes and lost some.
    pub attributes_dropped: bool,
    /// Work done; see [`ParseLimits::max_work_per_byte`]. May end up slightly
    /// above the limit.
    pub work: u64,
}

/// Parses an HTML document with scripting disabled. Never fails: any input
/// yields a document, as the HTML specification requires.
///
/// The encoding comes from a byte order mark, else `encoding_hint`, else a
/// `<meta charset>` in the first 1024 bytes, else UTF-8.
pub fn parse_html(bytes: &[u8], encoding_hint: Option<&str>) -> Document {
    parse_html_with(
        bytes,
        &ParseOptions {
            encoding_hint,
            scripting: false,
        },
    )
}

/// Parses an HTML document with explicit options.
pub fn parse_html_with(bytes: &[u8], options: &ParseOptions<'_>) -> Document {
    parse_html_limited(bytes, options, &ParseLimits::default())
}

/// Parses an HTML document with explicit options and limits. See
/// [`ParseLimits`] for the result when a limit is hit.
pub fn parse_html_limited(
    bytes: &[u8],
    options: &ParseOptions<'_>,
    limits: &ParseLimits,
) -> Document {
    let mut parser = HtmlParser::new(options, limits);
    parser.feed(bytes);
    parser.finish()
}

/// What [`HtmlParser`] is waiting for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    /// All input so far is parsed: feed more, or finish.
    NeedInput,
    /// The time given to [`HtmlParser::run`] is over; call it again.
    Yielded,
    /// This `<script>` element is complete and in the document (only after
    /// [`HtmlParser::pause_at_scripts`]). Run it, then call
    /// [`HtmlParser::run`].
    Script(NodeId),
    /// A limit ended the parse. Further input is ignored.
    Stopped(LimitHit),
}

/// An HTML parser that takes its input in pieces and can stop between them.
///
/// ```
/// use lean_dom::{HtmlParser, ParseLimits, ParseOptions, Progress};
/// let mut parser = HtmlParser::new(&ParseOptions::default(), &ParseLimits::default());
/// for chunk in [&b"<p>Hel"[..], b"lo</", b"p>"] {
///     // To take turns with other work, use `push` and `run` instead.
///     assert_eq!(parser.feed(chunk), Progress::NeedInput);
/// }
/// let doc = parser.finish();
/// assert_eq!(doc.text_content(doc.root()), "Hello");
/// ```
///
/// The result does not depend on how the input is cut (apart from which
/// attributes are dropped if a tag has too many and repeats some). At most
/// 16 KB are parsed without a look at the clock, which takes well under a
/// millisecond for ordinary markup and some 10 ms for hostile markup.
///
/// The tokenizer can stop at any input position, also inside a tag, a comment
/// or a character reference; only `html5ever`'s handling of one token cannot
/// be interrupted.
pub struct HtmlParser {
    text: TextParser,
    /// Known once 1024 bytes, or all of the input, have arrived.
    decoder: Option<Decoder>,
    hint: Option<String>,
    /// Bytes not decoded yet: all until the encoding is known, afterwards
    /// what was pushed or is left from a pause.
    pending: PageVec<u8>,
    /// How much of `pending` is done.
    done: usize,
    received: usize,
    max_bytes: usize,
    max_depth: usize,
    pause_at_scripts: bool,
    /// No more input will come.
    closed: bool,
    /// The decoder has seen the end of the input.
    flushed: bool,
}

impl HtmlParser {
    /// A parser for one document.
    pub fn new(options: &ParseOptions<'_>, limits: &ParseLimits) -> HtmlParser {
        HtmlParser::with(options, limits, false)
    }

    /// A parser for text that is Unicode already: feed it as UTF-8. The
    /// encoding hint, a byte order mark and `<meta charset>` have no effect.
    pub(crate) fn for_text(options: &ParseOptions<'_>, limits: &ParseLimits) -> HtmlParser {
        let mut parser = HtmlParser::with(options, limits, false);
        parser.decoder = Some(encoding_rs::UTF_8.new_decoder_without_bom_handling());
        parser
    }

    /// A parser for the document of an `<iframe srcdoc>`. Feed it the value of
    /// the attribute as UTF-8 and close it; `<meta charset>` and
    /// [`ParseOptions::encoding_hint`] have no effect. The document is in
    /// standards mode whatever its doctype is, also without one.
    ///
    /// Everything else about such a document is up to the caller, and comes
    /// from the document with the `<iframe>`, the container:
    /// - its URL is `about:srcdoc` (`location.href`, `document.URL`);
    /// - its *about base URL* is the base URL of the container at the time of
    ///   the navigation, and stays that: relative URLs are resolved against it
    ///   until the document has a `<base href>`, which is resolved against it
    ///   itself. `about:srcdoc` is never a base;
    /// - its origin is that of the container, unless the frame has `sandbox`
    ///   without `allow-same-origin`;
    /// - referrer policy and content security policies are copied from the
    ///   container; `document.referrer` is as for any navigation;
    /// - declarative shadow roots are on, as for all pages: call
    ///   [`HtmlParser::allow_shadow_roots`].
    ///
    /// ```
    /// use lean_dom::{HtmlParser, ParseLimits, ParseOptions, QuirksMode};
    /// let mut parser = HtmlParser::for_srcdoc(&ParseOptions::default(), &ParseLimits::default());
    /// parser.feed("<p>Grüße".as_bytes());
    /// assert_eq!(parser.finish().quirks_mode(), QuirksMode::NoQuirks);
    /// ```
    pub fn for_srcdoc(options: &ParseOptions<'_>, limits: &ParseLimits) -> HtmlParser {
        let mut parser = HtmlParser::with(options, limits, true);
        parser.decoder = Some(encoding_rs::UTF_8.new_decoder_without_bom_handling());
        parser
    }

    fn with(options: &ParseOptions<'_>, limits: &ParseLimits, srcdoc: bool) -> HtmlParser {
        let mut doc = Document::new();
        doc.set_max_depth(limits.max_depth);
        doc.set_scripting_enabled(options.scripting);
        doc.share_repeated_values(true);
        let mut sink = Sink::new(doc, NodeId::DOCUMENT, None, limits);
        sink.srcdoc = srcdoc;
        let builder = TreeBuilder::new(
            sink,
            TreeBuilderOpts {
                scripting_enabled: options.scripting,
                iframe_srcdoc: srcdoc,
                ..Default::default()
            },
        );
        HtmlParser {
            text: TextParser::new(builder, State::Data, limits),
            decoder: None,
            hint: options.encoding_hint.map(str::to_owned),
            pending: PageVec::new(),
            done: 0,
            received: 0,
            max_bytes: match limits.max_bytes {
                0 => usize::MAX,
                n => n,
            },
            max_depth: limits.max_depth,
            pause_at_scripts: false,
            closed: false,
            flushed: false,
        }
    }

    /// Ends the parse with [`LimitHit::Cancelled`] soon after `flag` becomes
    /// true. It is looked at every 16 KB and every 128 start tags.
    pub fn cancel_with(&mut self, flag: Arc<AtomicBool>) {
        self.text.guard_mut().set_cancel(flag);
    }

    /// Whether to return [`Progress::Script`] after each `</script>` that
    /// blocks the parser. Off by default. [`HtmlParser::finish`] never pauses.
    pub fn pause_at_scripts(&mut self, on: bool) {
        self.pause_at_scripts = on;
    }

    /// Whether `<template shadowrootmode>` attaches a shadow root to the element
    /// it is in, as when a page is loaded or for `Document.parseHTMLUnsafe`.
    /// Off by default, as for `DOMParser`: then such a template is an ordinary
    /// one.
    pub fn allow_shadow_roots(&mut self, on: bool) {
        self.text.guard_mut().builder.sink.shadow_roots = on;
    }

    /// The document as it is now. While the parser runs, elements that are
    /// still open and the depth limit's re-parenting are not final.
    pub fn document(&self) -> Ref<'_, Document> {
        self.text.guard().builder.sink.doc.borrow()
    }

    /// Mutable access, for scripts that run during a pause.
    ///
    /// The parser refers to the elements that are still open by id. Take nodes
    /// out with [`Document::detach`]; do not free them with
    /// [`Document::remove`] and do not call [`Document::shrink_to_fit`] before
    /// the parser is finished.
    pub fn document_mut(&mut self) -> &mut Document {
        self.text.guard_mut().builder.sink.doc.get_mut()
    }

    /// Parses `bytes` after all earlier input. Returns early, keeping a copy
    /// of the rest, when a script is to be run; [`HtmlParser::run`] goes on.
    pub fn feed(&mut self, bytes: &[u8]) -> Progress {
        let idle = self.done == self.pending.len() && !self.has_insertion_point();
        if !idle || (self.decoder.is_none() && bytes.len() < encoding::PRESCAN_BYTES) {
            self.push(bytes);
            return self.run(None);
        }
        // Parsed in place, without a copy.
        let mut rest = self.admit(bytes);
        if self.decoder.is_none() {
            rest = &rest[self.choose_encoding(rest)..];
        }
        let progress = self.drive(&mut rest, None, self.closed);
        self.pending.clear();
        self.done = 0;
        self.pending.extend_from_slice(rest);
        progress
    }

    /// Says that no more input will come. Without this, [`HtmlParser::run`]
    /// holds back up to 1024 bytes in which the encoding may be declared, so
    /// the last scripts would only be seen by [`HtmlParser::finish`]. Input
    /// after this is ignored.
    pub fn close(&mut self) {
        self.closed = true;
    }

    /// Queues `bytes` without parsing them.
    pub fn push(&mut self, bytes: &[u8]) {
        if self.done == self.pending.len() {
            self.pending.clear();
            self.done = 0;
        }
        let bytes = self.admit(bytes);
        self.pending.extend_from_slice(bytes);
    }

    /// Parses queued input until it is used up, or until about the time
    /// `until`. Between [`HtmlParser::enter_script`] and
    /// [`HtmlParser::leave_script`] this is [`HtmlParser::run_inserted`].
    pub fn run(&mut self, until: Option<Instant>) -> Progress {
        self.run_pending(until, self.closed)
    }

    /// Inserts text right after the input parsed so far, before the rest. Of
    /// two calls without a [`HtmlParser::run`] in between, the second text
    /// comes first; `document.write` is [`HtmlParser::write`].
    pub fn insert(&mut self, text: &str) {
        if self.admit_text(text) {
            self.text.insert(text);
        }
    }

    /// Says that a script which the parser waits for begins to run: the
    /// *insertion point* of the HTML standard is now where the parser stands,
    /// right after the script's end tag. [`HtmlParser::write`] inserts there,
    /// and no text behind it is parsed before [`HtmlParser::leave_script`].
    ///
    /// Calls nest. Markup that a script writes may contain a script; when that
    /// one runs, still inside the call of `document.write`, it has an insertion
    /// point of its own, and the outer one is back when it is done:
    ///
    /// ```
    /// # use lean_dom::{serialize, Document, HtmlParser, ParseLimits, ParseOptions, Progress};
    /// /// Stands for the script engine: "runs" a script whose text is what it
    /// /// passes to `document.write`.
    /// fn run_script(parser: &mut HtmlParser, script: lean_dom::NodeId) {
    ///     let markup = parser.document().text_content(script);
    ///     parser.enter_script();
    ///     document_write(parser, &markup);
    ///     parser.leave_script();
    /// }
    ///
    /// fn document_write(parser: &mut HtmlParser, markup: &str) {
    ///     parser.write(markup);
    ///     // A script that has to be fetched first would end this loop: then the
    ///     // rest of what was written waits until that script has run.
    ///     while let Progress::Script(inner) = parser.run_inserted(None) {
    ///         run_script(parser, inner);
    ///     }
    /// }
    ///
    /// let options = ParseOptions { scripting: true, ..Default::default() };
    /// let mut parser = HtmlParser::new(&options, &ParseLimits::default());
    /// parser.pause_at_scripts(true);
    /// parser.push(b"<body><script><i>1</i></script><p>2");
    /// parser.close();
    /// while let Progress::Script(script) = parser.run(None) {
    ///     run_script(&mut parser, script);
    /// }
    /// let doc = parser.finish();
    /// let body = doc.last_child(doc.document_element().unwrap()).unwrap();
    /// assert_eq!(
    ///     serialize(&doc, body),
    ///     "<body><script><i>1</i></script><i>1</i><p>2</p></body>"
    /// );
    /// ```
    pub fn enter_script(&mut self) {
        self.text.enter_script();
    }

    /// Ends the last [`HtmlParser::enter_script`]: the insertion point is the
    /// one from before. What was written and not parsed yet, because a script
    /// in it blocks the parser, is next for [`HtmlParser::run`], or for
    /// [`HtmlParser::run_inserted`] if an outer script is still running.
    pub fn leave_script(&mut self) {
        self.text.leave_script();
    }

    /// Whether [`HtmlParser::enter_script`] was called and not ended. Only
    /// then does `document.write` insert into the document that is parsed.
    pub fn has_insertion_point(&self) -> bool {
        !self.text.points.is_empty()
    }

    /// Inserts text at the insertion point, after all that was written there
    /// before, as `document.write` does. Does not parse it: unless a script
    /// blocks the parser, call [`HtmlParser::run_inserted`] next.
    ///
    /// Without [`HtmlParser::enter_script`] the insertion point is the end of
    /// what was inserted last, or else where the parser stands.
    pub fn write(&mut self, text: &str) {
        if self.admit_text(text) {
            self.text.write(text);
        }
    }

    /// Parses up to the insertion point: exactly the text that was inserted.
    /// Returns [`Progress::NeedInput`] when it is there. What the text leaves
    /// unfinished, such as a tag without its `>`, is continued by what is
    /// written next, or else by the rest of the document.
    pub fn run_inserted(&mut self, until: Option<Instant>) -> Progress {
        self.text.run_inserted(until, self.pause_at_scripts)
    }

    /// Parses what is left, closes all elements and returns the document.
    /// Also call it when a limit was hit or to give up on the rest of the
    /// input; [`Document::parse_report`] then says why the parse stopped.
    pub fn finish(mut self) -> Document {
        self.pause_at_scripts = false;
        self.text.points.clear();
        self.run_pending(None, true);
        // Before anything else is allocated.
        self.pending = PageVec::new();
        let (sink, report) = self.text.end();
        let mut doc = sink.finish();
        doc.set_parse_report(report);
        doc.share_repeated_values(false);
        doc.limit_depth(NodeId::DOCUMENT, self.max_depth);
        doc.shrink_to_fit();
        doc
    }

    /// Counts inserted text. Returns whether it is within the byte limit.
    fn admit_text(&mut self, text: &str) -> bool {
        let grown = self.received.saturating_add(text.len());
        if grown > self.max_bytes {
            self.text.guard().stop(LimitHit::Bytes);
            return false;
        }
        self.received = grown;
        self.text.guard().allow_bytes(grown);
        true
    }

    /// Counts new input and cuts it at the byte limit.
    fn admit<'b>(&mut self, bytes: &'b [u8]) -> &'b [u8] {
        if self.closed {
            return &[];
        }
        let n = bytes.len().min(self.max_bytes - self.received);
        self.received += n;
        self.text.guard().allow_bytes(self.received);
        &bytes[..n]
    }

    /// Returns the length of the byte order mark to skip.
    fn choose_encoding(&mut self, start: &[u8]) -> usize {
        let (encoding, bom) = encoding::detect(start, self.hint.as_deref());
        self.decoder = Some(encoding.new_decoder_without_bom_handling());
        bom
    }

    fn run_pending(&mut self, until: Option<Instant>, last: bool) -> Progress {
        if self.has_insertion_point() {
            return self.run_inserted(until);
        }
        if self.decoder.is_none() {
            if self.pending.len() < encoding::PRESCAN_BYTES && !last {
                return Progress::NeedInput;
            }
            let pending = std::mem::take(&mut self.pending);
            self.done = self.choose_encoding(&pending);
            self.pending = pending;
        }
        let pending = std::mem::take(&mut self.pending);
        let mut rest = &pending[self.done..];
        let progress = self.drive(&mut rest, until, last);
        self.done = pending.len() - rest.len();
        self.pending = pending;
        progress
    }

    /// Decodes and parses from `input`, which it moves forward.
    fn drive(&mut self, input: &mut &[u8], until: Option<Instant>, last: bool) -> Progress {
        loop {
            match self.text.run(until, self.pause_at_scripts) {
                Progress::NeedInput => {}
                Progress::Stopped(why) => {
                    *input = &[];
                    return Progress::Stopped(why);
                }
                other => return other,
            }
            if self.flushed || (input.is_empty() && !last) {
                break;
            }
            let Some(decoder) = &mut self.decoder else { break };
            let buffer = self.text.buffer(CHUNK);
            let (result, read, _) = decoder.decode_to_string(input, buffer, last);
            *input = &input[read..];
            self.flushed = last && result == CoderResult::InputEmpty;
        }
        if self.received == self.max_bytes {
            // Exactly at the limit there may be nothing left to ignore, but
            // the caller cannot feed more either.
            self.text.guard().stop(LimitHit::Bytes);
            return Progress::Stopped(LimitHit::Bytes);
        }
        Progress::NeedInput
    }
}

/// Text of which a part has been handed to the tokenizer.
#[derive(Default)]
struct Source {
    text: String,
    /// What is before this has been handed over.
    at: usize,
}

impl Source {
    fn left(&self) -> usize {
        self.text.len() - self.at
    }
}

/// Feeds text to the tokenizer chunk by chunk. Shared by documents and
/// fragments.
struct TextParser {
    tokenizer: Tokenizer<Guard>,
    /// Decoded text of the document.
    main: Source,
    /// Inserted text. It comes before what is left of `main`.
    inserted: Source,
    /// The insertion points of the scripts that are running, innermost last.
    /// Each is the number of bytes of `inserted` that come after it, which
    /// neither parsing nor inserting in front of it changes.
    points: Vec<usize>,
    /// The same for text that was inserted while no script was running.
    loose: Option<usize>,
    /// Whether the chunk that the tokenizer works on is from `inserted`. It
    /// ends at `at` of its source.
    chunk_inserted: bool,
    /// Whether the tokenizer has a chunk that is not finished.
    busy: bool,
}

impl TextParser {
    fn new(
        builder: TreeBuilder<Handle, Sink>,
        state: State,
        limits: &ParseLimits,
    ) -> TextParser {
        let mut tokenizer = Tokenizer::new(Guard::new(builder, *limits), limits.max_attributes);
        tokenizer.set_state(state);
        TextParser {
            tokenizer,
            main: Source::default(),
            inserted: Source::default(),
            points: Vec::new(),
            loose: None,
            chunk_inserted: false,
            busy: false,
        }
    }

    fn guard(&self) -> &Guard {
        &self.tokenizer.sink
    }

    fn guard_mut(&mut self) -> &mut Guard {
        &mut self.tokenizer.sink
    }

    /// The buffer for text of the document, emptied, with room for `room`
    /// bytes. Only call this after `run` returned `NeedInput`.
    fn buffer(&mut self, room: usize) -> &mut String {
        self.main.text.clear();
        self.main.text.reserve(room);
        self.main.at = 0;
        &mut self.main.text
    }

    /// The source of the current chunk.
    fn source(&mut self) -> &mut Source {
        if self.chunk_inserted {
            &mut self.inserted
        } else {
            &mut self.main
        }
    }

    /// Takes back what the tokenizer has not read of its chunk, after a pause
    /// at a script.
    fn take_back(&mut self) {
        if !self.busy {
            return;
        }
        let unread = self.tokenizer.take_back();
        self.source().at -= unread;
        self.busy = false;
    }

    /// Puts `text` in front of everything the tokenizer has not read yet.
    fn insert(&mut self, text: &str) {
        self.take_back();
        let left = self.inserted.left();
        if self.points.is_empty() && self.loose.is_none_or(|p| p >= left) {
            self.loose = Some(left);
        }
        self.insert_before(left, text);
    }

    /// Puts `text` at the insertion point.
    fn write(&mut self, text: &str) {
        self.take_back();
        let left = self.inserted.left();
        let point = self.points.last().copied().or(self.loose).unwrap_or(left).min(left);
        if self.points.is_empty() {
            self.loose = Some(point);
        }
        self.insert_before(point, text);
    }

    /// Inserts where `after` bytes of the inserted text follow.
    fn insert_before(&mut self, after: usize, text: &str) {
        let Source { text: all, at } = &mut self.inserted;
        if *at > 0 && (*at == all.len() || *at >= CHUNK) {
            all.drain(..*at);
            *at = 0;
        }
        all.insert_str(all.len() - after, text);
    }

    fn enter_script(&mut self) {
        self.take_back();
        self.loose = None;
        self.points.push(self.inserted.left());
    }

    fn leave_script(&mut self) {
        self.points.pop();
    }

    /// Parses inserted text up to the insertion point.
    fn run_inserted(&mut self, until: Option<Instant>, pause_at_scripts: bool) -> Progress {
        let end = self.points.last().copied().or(self.loose);
        let end = end.unwrap_or(usize::MAX);
        if self.busy && (!self.chunk_inserted || self.inserted.left() < end) {
            // The chunk goes further than that.
            self.take_back();
        }
        self.run_to(Some(end), until, pause_at_scripts)
    }

    /// Parses all text there is.
    fn run(&mut self, until: Option<Instant>, pause_at_scripts: bool) -> Progress {
        self.loose = None;
        self.run_to(None, until, pause_at_scripts)
    }

    /// Parses up to where `end` bytes of the inserted text are left, or all.
    fn run_to(
        &mut self,
        end: Option<usize>,
        until: Option<Instant>,
        pause_at_scripts: bool,
    ) -> Progress {
        loop {
            if self.busy {
                if let Some(script) = self.tokenizer.resume() {
                    // The next call goes on with the rest of the chunk.
                    if pause_at_scripts && self.guard().stopped().is_none() {
                        return Progress::Script(script.id);
                    }
                    continue;
                }
                self.busy = false;
            }
            self.guard().check_clock();
            if let Some(why) = self.guard().stopped() {
                return Progress::Stopped(why);
            }
            let inserted = self.inserted.left().saturating_sub(end.unwrap_or(0));
            if inserted == 0 && (end.is_some() || self.main.left() == 0) {
                return Progress::NeedInput;
            }
            if until.is_some_and(|t| Instant::now() >= t) {
                return Progress::Yielded;
            }
            self.next_chunk(inserted);
        }
    }

    /// Hands the next part of the text to the tokenizer: of the next
    /// `inserted` bytes of the inserted text, or of the document if that is 0.
    fn next_chunk(&mut self, inserted: usize) {
        self.chunk_inserted = inserted > 0;
        let (source, most) = if self.chunk_inserted {
            (&mut self.inserted, inserted.min(CHUNK))
        } else {
            (&mut self.main, CHUNK)
        };
        let mut end = floor_char_boundary(&source.text, source.at + most);
        if end == source.at {
            // Cannot happen: insertion points are between characters.
            end = source.text.len();
        }
        let chunk = StrTendril::from_slice(&source.text[source.at..end]);
        source.at = end;
        if !chunk.is_empty() {
            self.tokenizer.set_chunk(chunk);
            self.busy = true;
        }
    }

    /// Ends the input.
    fn end(mut self) -> (Sink, ParseReport) {
        self.tokenizer.end();
        let dropped = self.tokenizer.dropped;
        let guard = self.tokenizer.sink;
        guard.check_end();
        let stopped = guard.stopped();
        let work = guard.work();
        let sink = guard.builder.sink;
        let report = ParseReport {
            stopped,
            attributes_dropped: dropped || sink.dropped.get(),
            work,
        };
        (sink, report)
    }
}

pub(crate) fn floor_char_boundary(s: &str, mut i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The result of [`Document::parse_fragment_limited`].
#[derive(Clone, Debug, Default)]
pub struct Fragment {
    /// The new top-level nodes, detached and in order.
    pub nodes: Vec<NodeId>,
    /// What the limits did.
    pub report: ParseReport,
}

impl Document {
    /// Parses `html` with the HTML fragment parsing algorithm, as the
    /// `innerHTML` setter does, in the context of the element `context`.
    /// Returns the new nodes, detached and in order; insert them with
    /// [`Document::append_child`] or [`Document::insert_before`]. The nodes
    /// are created in this document, so its atoms are shared. A `context` that
    /// is not a live element yields an empty list. Nesting is capped at
    /// [`Document::max_depth`]; the other limits are the defaults of
    /// [`ParseLimits`]. The mutation log is not written during the parse.
    pub fn parse_fragment(&mut self, context: NodeId, html: &str) -> Vec<NodeId> {
        let limits = ParseLimits {
            max_depth: self.max_depth(),
            ..ParseLimits::default()
        };
        self.parse_fragment_limited(context, html, &limits).nodes
    }

    /// [`Document::parse_fragment`] with explicit limits. They apply to this
    /// parse alone: `max_nodes` does not count the nodes the document has.
    pub fn parse_fragment_limited(
        &mut self,
        context: NodeId,
        html: &str,
        limits: &ParseLimits,
    ) -> Fragment {
        if self.kind(context) != Some(NodeKind::Element) {
            return Fragment::default();
        }
        self.sweep_names_if_worthwhile();
        if self.is_html_element(context) {
            let budget = work_budget(limits, html.len());
            self.share_repeated_values(html.len() > SHARE_FROM);
            let mut simple = simple::parse(self, context, html, limits, budget);
            self.share_repeated_values(false);
            let mut report = ParseReport { work: simple.work, ..ParseReport::default() };
            if simple.read == html.len() && !html.is_empty() {
                return Fragment { nodes: simple.nodes, report };
            }
            if simple.read > 0 {
                let left = ParseLimits {
                    max_nodes: limits.max_nodes.saturating_sub(simple.made),
                    ..*limits
                };
                let (rest, flattened) = self.run_fragment(context, &html[simple.read..], &left, false);
                report.work += rest.report.work;
                if rest.report.stopped.is_none() && !flattened && report.work <= budget {
                    simple.nodes.extend(rest.nodes);
                    report.attributes_dropped = rest.report.attributes_dropped;
                    return Fragment { nodes: simple.nodes, report };
                }
                // Where a limit takes effect depends on all that came before.
                for n in simple.nodes.into_iter().chain(rest.nodes) {
                    // Cannot fail: these are live and not the document.
                    let _ = self.remove(n);
                }
            }
        }
        self.parse_fragment_fully(context, html, limits)
    }

    /// [`Document::parse_fragment_limited`] without the shortcut for ordinary
    /// markup, which gives the same nodes. Exported for tests that compare
    /// the two.
    #[doc(hidden)]
    pub fn parse_fragment_fully(
        &mut self,
        context: NodeId,
        html: &str,
        limits: &ParseLimits,
    ) -> Fragment {
        self.run_fragment(context, html, limits, false).0
    }

    /// [`Document::parse_fragment_limited`] for `setHTMLUnsafe`: a
    /// `<template shadowrootmode>` in another element attaches a shadow root to
    /// that. At the top level it stays a template. Slower, as it always uses
    /// the full parser.
    pub fn parse_fragment_with_shadow_roots(
        &mut self,
        context: NodeId,
        html: &str,
        limits: &ParseLimits,
    ) -> Fragment {
        self.run_fragment(context, html, limits, true).0
    }

    /// Also returns whether the parser closed elements because of the depth
    /// limit.
    fn run_fragment(
        &mut self,
        context: NodeId,
        html: &str,
        limits: &ParseLimits,
        shadow_roots: bool,
    ) -> (Fragment, bool) {
        let (Some(tag), Some(ns)) = (self.tag(context), self.namespace(context)) else {
            return Default::default();
        };
        let handle = Handle {
            id: context,
            ns: html5ever::Namespace::from(ns.url()),
            local: LocalName::from(self.atom_str(tag)),
        };
        // A `<form>` around the place keeps others from being opened in it.
        let form = std::iter::once(context)
            .chain(self.ancestors(context))
            .find(|&n| self.is_html_element(n) && self.tag(n) == Some(atoms::FORM))
            .map(|id| Handle {
                id,
                ns: html5ever::ns!(html),
                local: html5ever::local_name!("form"),
            });
        let tracking = self.mutation_tracking();
        let scripting = self.scripting_enabled();
        let quirks = match self.quirks_mode() {
            QuirksMode::Quirks => ParserQuirks::Quirks,
            QuirksMode::LimitedQuirks => ParserQuirks::LimitedQuirks,
            QuirksMode::NoQuirks => ParserQuirks::NoQuirks,
        };
        // The tree builder appends its root `<html>` to the "document"; a
        // scratch fragment takes that role so the real tree is untouched.
        let scratch = self.create_fragment();
        let mut doc = std::mem::take(self);
        doc.suspend_tracking();
        doc.share_repeated_values(html.len() > SHARE_FROM);
        let mut sink = Sink::new(doc, scratch, Some(context), limits);
        sink.shadow_roots = shadow_roots;
        let builder = TreeBuilder::new_for_fragment(
            sink,
            handle,
            form,
            TreeBuilderOpts {
                scripting_enabled: scripting,
                quirks_mode: quirks,
                ..Default::default()
            },
        );
        let state = match builder.tokenizer_state_for_context_elem(scripting) {
            states::RawData(kind) => State::Raw(kind.into()),
            states::Plaintext => State::Plaintext,
            _ => State::Data,
        };
        let mut parser = TextParser::new(builder, state, limits);
        parser.guard_mut().select_context = ns == Namespace::Html && tag == atoms::SELECT;
        let max_bytes = match limits.max_bytes {
            0 => usize::MAX,
            n => n,
        };
        let input = &html[..floor_char_boundary(html, max_bytes)];
        parser.guard().allow_bytes(input.len());
        let mut at = 0;
        while at < input.len() {
            let end = floor_char_boundary(input, at + CHUNK);
            parser.buffer(end - at).push_str(&input[at..end]);
            at = end;
            if parser.run(None, false) != Progress::NeedInput {
                break;
            }
        }
        if input.len() < html.len() {
            parser.guard().stop(LimitHit::Bytes);
        }
        let flattened = parser.guard().flattened.get();
        let (sink, report) = parser.end();
        let replaced = sink.replaced.get();
        let mut doc = sink.finish();
        if let Some(body) = replaced.filter(|&b| doc.parent(b).is_none()) {
            let _ = doc.remove(body);
        }
        let root = doc.first_child(scratch);
        let mut nodes: Vec<NodeId> = root.map(|r| doc.children(r).collect()).unwrap_or_default();
        for &n in &nodes {
            doc.unlink(n);
        }
        // Frees the scratch fragment and the empty root element.
        let _ = doc.remove(scratch);
        if limits.max_depth != 0 {
            // Counted from the fragment: the results are level 1.
            let holder = doc.create_fragment();
            for &n in &nodes {
                doc.link(holder, n, None);
            }
            doc.limit_depth(holder, limits.max_depth);
            nodes = doc.children(holder).collect();
            for &n in &nodes {
                doc.unlink(n);
            }
            let _ = doc.remove(holder);
        }
        doc.resume_tracking(tracking);
        doc.share_repeated_values(false);
        *self = doc;
        (Fragment { nodes, report }, flattened)
    }
}
