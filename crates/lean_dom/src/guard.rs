//! Keeps hostile markup from blocking the parser.
//!
//! `html5ever` follows the specification's algorithms literally. Some of them
//! walk the stack of open elements or the list of active formatting elements
//! for every tag, and the check for duplicate attributes walks the attributes
//! of the tag, so all three are quadratic if the page makes those lists long.
//! Nothing in the parser bounds them, and it cannot be interrupted while it
//! works on a chunk. This module bounds them from outside:
//!
//! - [`Guard`] sits between the tokenizer and the tree builder. It closes
//!   elements when the stack grows past the depth limit, adds up an estimate of
//!   the work done, and drops all further tokens once a limit is hit.
//! - [`TagScan`] follows a tag that is longer than a chunk and finds the place
//!   from which its attributes are too many to pass on.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use html5ever::tokenizer::{BufferQueue, Tag, TagKind, Token, TokenSink, TokenSinkResult};
use html5ever::tree_builder::{Tracer, TreeBuilder};
use html5ever::{local_name, LocalName};

use crate::document::NodeId;
use crate::parse::{LimitHit, ParseLimits};
use crate::sink::{Handle, Sink, TOO_MANY_NODES};

/// Start tags between two looks at the tree builder's lists and the clock.
const CHECK_EVERY: u32 = 128;
/// Work every parse may do regardless of its input size; one unit is about 1 ns.
const BASE_WORK: u64 = 60_000_000;

/// The work a parse of `bytes` of input may do.
pub(crate) fn work_budget(limits: &ParseLimits, bytes: usize) -> u64 {
    match limits.max_work_per_byte {
        0 => TOO_MANY_NODES - 1,
        n => (bytes as u64)
            .saturating_mul(n as u64)
            .saturating_add(BASE_WORK)
            .min(TOO_MANY_NODES - 1),
    }
}

pub(crate) struct Guard {
    pub builder: TreeBuilder<Handle, Sink>,
    /// The tokenizer's input, to see how far it has read.
    queue: Rc<BufferQueue>,
    /// Tokens seen, not counting parse errors.
    tokens: Cell<u64>,
    /// Bytes of the current chunk that were unread at the last such token.
    unread: Cell<usize>,
    until_check: Cell<u32>,
    /// About how many active formatting elements there are.
    formatting: Cell<u32>,
    /// About how many attributes those have together.
    formatting_attributes: Cell<u32>,
    /// `formatting` at the last check.
    measured: Cell<u32>,
    /// Names of elements that were closed to bound the stack, innermost last.
    /// Their end tags are still to come and must not close anything else.
    closed: RefCell<Vec<LocalName>>,
    /// Whether elements were closed for that. At which depth they were depends
    /// on how many start tags came before.
    pub flattened: Cell<bool>,
    budget: Cell<u64>,
    stopped: Cell<Option<LimitHit>>,
    limits: ParseLimits,
    cancel: Option<Arc<AtomicBool>>,
}

impl Guard {
    pub fn new(
        builder: TreeBuilder<Handle, Sink>,
        queue: Rc<BufferQueue>,
        limits: ParseLimits,
    ) -> Guard {
        let guard = Guard {
            builder,
            queue,
            tokens: Cell::new(0),
            unread: Cell::new(0),
            until_check: Cell::new(CHECK_EVERY),
            formatting: Cell::new(0),
            formatting_attributes: Cell::new(0),
            measured: Cell::new(0),
            closed: RefCell::default(),
            flattened: Cell::new(false),
            budget: Cell::new(0),
            stopped: Cell::new(None),
            limits,
            cancel: None,
        };
        guard.allow_bytes(0);
        guard
    }

    pub fn set_cancel(&mut self, flag: Arc<AtomicBool>) {
        self.cancel = Some(flag);
    }

    /// Why the parse was cut off, if it was.
    pub fn stopped(&self) -> Option<LimitHit> {
        self.stopped.get()
    }

    pub fn stop(&self, why: LimitHit) {
        if self.stopped.get().is_none() {
            self.stopped.set(Some(why));
        }
    }

    pub fn tokens(&self) -> u64 {
        self.tokens.get()
    }

    pub fn unread(&self) -> usize {
        self.unread.get()
    }

    fn used(&self) -> u64 {
        self.builder.sink.work.get()
    }

    /// Work done so far.
    pub fn work(&self) -> u64 {
        self.used() & !TOO_MANY_NODES
    }

    /// Sets the budget for an input of `total` bytes so far.
    pub fn allow_bytes(&self, total: usize) {
        self.budget.set(work_budget(&self.limits, total));
    }

    /// Stops the parse if its time is up or it was cancelled.
    pub fn check_clock(&self) {
        if self.cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
            self.stop(LimitHit::Cancelled);
        } else if self.limits.deadline.is_some_and(|d| Instant::now() >= d) {
            self.stop(LimitHit::Deadline);
        }
    }

    fn charge(&self, units: u64) {
        self.builder.sink.charge(units);
    }

    /// The tree builder's open elements, preceded by the document and followed
    /// by its active formatting elements and at most three others, and the
    /// number of open elements.
    fn lists(&self) -> (Vec<Handle>, usize) {
        let sink = &self.builder.sink;
        let all = Collector(RefCell::new(sink.scratch.take()));
        self.builder.trace_handles(&all);
        let handles = all.0.into_inner();
        self.charge(2 * handles.len() as u64);
        // Asking for the current element tells where the open elements end.
        sink.last_named.set(NodeId::DOCUMENT);
        let _ = self.builder.adjusted_current_node_present_but_not_in_html_namespace();
        let current = sink.last_named.get();
        let open = match handles.iter().position(|h| h.id == current) {
            Some(0) | None => 0,
            // Only the root is open, so the context element was named.
            Some(_) if sink.context == Some(current) => 1,
            Some(at) => at,
        };
        (handles, open)
    }

    fn keep_scratch(&self, mut handles: Vec<Handle>) {
        handles.clear();
        self.builder.sink.scratch.replace(handles);
    }

    /// The most elements to leave open.
    fn max_open(&self) -> usize {
        match self.limits.max_depth {
            0 => usize::MAX,
            n => n + 1,
        }
    }

    /// Measures the tree builder's lists, and closes elements if too many are
    /// open. Called before a start tag, when that is always possible.
    #[cold]
    fn check(&self, line: u64) {
        self.until_check.set(CHECK_EVERY);
        self.check_clock();
        let sink = &self.builder.sink;
        let (handles, open) = self.lists();
        let pointers = 1 + usize::from(sink.context.is_some());
        let formatting = handles.len().saturating_sub(1 + open + pointers);
        self.formatting.set(formatting as u32);
        self.measured.set(formatting as u32);
        let doc = sink.doc.borrow();
        let active = handles.iter().skip(1 + open).take(formatting);
        let attributes: usize = active.map(|h| doc.attrs(h.id).len()).sum();
        self.formatting_attributes.set(attributes as u32);
        drop(doc);

        let limit = self.max_open();
        if open > limit {
            self.flattened.set(true);
            let excess = &handles[1 + limit..1 + open];
            for h in excess.iter().rev() {
                // An end tag for the current element always closes it.
                let _ = self.builder.process_token(
                    Token::TagToken(Tag {
                        kind: TagKind::EndTag,
                        name: h.local.clone(),
                        self_closing: false,
                        attrs: Vec::new(),
                        had_duplicate_attributes: false,
                    }),
                    line,
                );
            }
            let names = excess.iter().map(|h| h.local.clone());
            self.closed.borrow_mut().extend(names);
        }
        self.keep_scratch(handles);
    }

    /// Accounts for a start tag before the tree builder sees it.
    fn start_tag(&self, tag: &Tag, line: u64) {
        let attrs = tag.attrs.len() as u64;
        if attrs > 16 {
            // The tokenizer compared each attribute with all before it.
            self.charge(attrs * attrs / 8);
        }
        match self.until_check.get() {
            0 => self.check(line),
            n => self.until_check.set(n - 1),
        }
        if is_formatting(&tag.name) {
            // The estimate misses what the tree builder drops from the list by
            // itself, so look again when it has grown a lot.
            if self.formatting.get() > 2 * self.measured.get() + 16 {
                self.check(line);
            }
            // The tag is compared with the active ones, by copying and sorting
            // the attributes of both.
            let active = self.formatting.get();
            let others = self.formatting_attributes.get();
            self.charge(u64::from(active) * (4 + 48 * attrs) + 16 * u64::from(others));
            self.formatting.set(active + 1);
            self.formatting_attributes.set(others.saturating_add(attrs as u32));
        }
    }

    /// Returns whether the end tag belongs to an element that is closed
    /// already.
    fn end_tag(&self, tag: &Tag) -> bool {
        if is_formatting(&tag.name) {
            let (active, attributes) = (self.formatting.get(), self.formatting_attributes.get());
            self.formatting.set(active.saturating_sub(1));
            self.formatting_attributes
                .set(attributes - attributes.checked_div(active).unwrap_or(attributes));
        }
        !self.closed.borrow().is_empty() && self.was_closed(&tag.name)
    }

    #[cold]
    fn was_closed(&self, name: &LocalName) -> bool {
        let (handles, open) = self.lists();
        self.keep_scratch(handles);
        if open > self.max_open() {
            // Elements opened later are to be closed first.
            return false;
        }
        let mut closed = self.closed.borrow_mut();
        if closed.last() == Some(name) {
            closed.pop();
            return true;
        }
        closed.clear();
        false
    }
}

/// Work for one token of a fragment from which on it is a walk over the open
/// elements.
const LONG_WALK: u64 = 256;

struct Collector(RefCell<Vec<Handle>>);

impl Tracer for Collector {
    type Handle = Handle;

    fn trace_handle(&self, node: &Handle) {
        self.0.borrow_mut().push(node.clone());
    }
}

fn is_formatting(name: &LocalName) -> bool {
    matches!(
        *name,
        local_name!("a")
            | local_name!("b")
            | local_name!("big")
            | local_name!("code")
            | local_name!("em")
            | local_name!("font")
            | local_name!("i")
            | local_name!("nobr")
            | local_name!("s")
            | local_name!("small")
            | local_name!("strike")
            | local_name!("strong")
            | local_name!("tt")
            | local_name!("u")
    )
}

impl TokenSink for Guard {
    type Handle = Handle;

    fn process_token(&self, token: Token, line: u64) -> TokenSinkResult<Handle> {
        if self.used() > self.budget.get() {
            self.stop(if self.builder.sink.too_many_nodes() {
                LimitHit::Nodes
            } else {
                LimitHit::Work
            });
        }
        if self.stopped.get().is_some() {
            // The end of the file still creates `<html>` and `<body>`.
            return match token {
                Token::EOFToken => self.builder.process_token(token, line),
                _ => TokenSinkResult::Continue,
            };
        }
        match &token {
            Token::ParseError(_) => {
                // The tokenizer formats a message for each.
                self.charge(64);
                return self.builder.process_token(token, line);
            }
            Token::TagToken(tag) if tag.kind == TagKind::StartTag => self.start_tag(tag, line),
            Token::TagToken(tag) if self.end_tag(tag) => {
                self.note_position();
                return TokenSinkResult::Continue;
            }
            _ => {}
        }
        self.note_position();
        let sink = &self.builder.sink;
        if sink.context.is_none() {
            return self.builder.process_token(token, line);
        }
        let before = sink.work.get();
        let result = self.builder.process_token(token, line);
        let steps = sink.work.get() - before;
        // Not if this token was one node too many: that is a bit of the sum.
        if steps > LONG_WALK && steps < TOO_MANY_NODES {
            // Measured: in foreign content a step costs twice as much as in a
            // document.
            self.charge(steps);
        }
        result
    }

    fn end(&self) {
        self.builder.end();
    }

    fn adjusted_current_node_present_but_not_in_html_namespace(&self) -> bool {
        self.builder
            .adjusted_current_node_present_but_not_in_html_namespace()
    }
}

impl Guard {
    #[inline]
    fn note_position(&self) {
        self.tokens.set(self.tokens.get() + 1);
        let front = self.queue.peek_front_chunk_mut();
        self.unread.set(front.map_or(0, |b| b.len()));
    }
}

/// Where in a tag a [`TagScan`] is; the tokenizer states of the specification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum At {
    /// After `<`.
    Open,
    /// After `</`.
    EndOpen,
    TagName,
    BeforeName,
    Name,
    AfterName,
    BeforeValue,
    Quoted(u8),
    Unquoted,
    AfterValue,
}

/// What to do with the next piece of input inside a long tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Give this many bytes to the tokenizer.
    Feed(usize),
    /// Leave this many bytes out.
    Skip(usize),
}

/// Follows a tag that did not end in the chunk in which it began, to stop
/// attributes from piling up: the tokenizer does not report them before the
/// tag ends, and compares each new one with all others.
#[derive(Debug)]
pub(crate) struct TagScan {
    at: At,
    attributes: usize,
    max: usize,
    ended: bool,
}

impl TagScan {
    /// Starts at `tail`, the input since the last token. `None` if that is not
    /// the beginning of a tag.
    pub fn begin(tail: &str, max: usize) -> Option<TagScan> {
        let rest = tail.strip_prefix('<')?;
        let mut scan = TagScan {
            at: At::Open,
            attributes: 0,
            max: if max == 0 { usize::MAX } else { max },
            ended: false,
        };
        // What the tokenizer has already read cannot be left out any more.
        scan.run(rest.as_bytes(), usize::MAX);
        // Cut before the next attribute at the earliest, never inside one.
        scan.attributes = scan.attributes.min(scan.max);
        (!scan.ended).then_some(scan)
    }

    fn in_name(&self) -> bool {
        matches!(self.at, At::Open | At::EndOpen | At::TagName)
    }

    /// Whether attributes of this tag are being left out.
    pub fn is_skipping(&self) -> bool {
        self.attributes > self.max
    }

    /// Decides about the beginning of `input` and moves past it.
    pub fn step(&mut self, input: &str) -> Step {
        let bytes = input.as_bytes();
        if self.ended || bytes.is_empty() {
            return Step::Feed(bytes.len());
        }
        if self.in_name() {
            // Inside `<textarea>` and the like, `</x` may turn out to be text.
            // Let the tokenizer decide before anything is counted.
            let end = bytes
                .iter()
                .position(|b| matches!(b, b'\t' | b'\n' | 0x0C | b'\r' | b' ' | b'/' | b'>'))
                .map_or(bytes.len(), |i| i + 1);
            self.run(&bytes[..end], usize::MAX);
            return Step::Feed(end);
        }
        let skipping = self.is_skipping();
        let n = self.run(bytes, self.max);
        if skipping {
            Step::Skip(n)
        } else if self.ended {
            Step::Feed(bytes.len())
        } else {
            Step::Feed(n)
        }
    }

    /// Moves over `bytes` up to the `>` that ends the tag, or up to the first
    /// attribute that is more than `max`. Returns how far it came.
    fn run(&mut self, bytes: &[u8], max: usize) -> usize {
        let counting = self.attributes <= max;
        let mut i = 0;
        while let Some(&b) = bytes.get(i) {
            let space = matches!(b, b'\t' | b'\n' | 0x0C | b'\r' | b' ');
            self.at = match (self.at, b) {
                (At::Open, b'/') => At::EndOpen,
                (At::Open | At::EndOpen, _) if b.is_ascii_alphabetic() => At::TagName,
                (At::Open | At::EndOpen, _) => {
                    // A comment, a doctype or text.
                    self.ended = true;
                    return i;
                }
                (At::Quoted(q), _) => {
                    let Some(n) = bytes[i..].iter().position(|&b| b == q) else {
                        return bytes.len();
                    };
                    i += n;
                    At::AfterValue
                }
                (At::BeforeValue, b'"' | b'\'') => At::Quoted(b),
                (_, b'>') => {
                    self.ended = true;
                    return i;
                }
                (At::BeforeValue, _) if space => At::BeforeValue,
                (At::BeforeValue, _) => At::Unquoted,
                (At::Name | At::AfterName, b'=') => At::BeforeValue,
                (At::Name, _) if space => At::AfterName,
                (At::AfterName, _) if space => At::AfterName,
                (At::Unquoted, _) if !space => At::Unquoted,
                (At::TagName | At::Name, _) if !space && b != b'/' => self.at,
                (_, b'/') => At::BeforeName,
                _ if space => At::BeforeName,
                (At::BeforeName | At::AfterName | At::AfterValue, _) => {
                    self.attributes += 1;
                    if counting && self.attributes > max {
                        // The state stays, to resume with this very byte.
                        return i;
                    }
                    At::Name
                }
                (at, _) => at,
            };
            i += 1;
        }
        i
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `input` in pieces of `size` bytes and returns what is kept.
    fn kept(input: &str, size: usize, max: usize) -> String {
        let mut scan = TagScan::begin("<", max).unwrap();
        let mut out = String::new();
        for piece in input.as_bytes().chunks(size) {
            let mut piece = std::str::from_utf8(piece).unwrap();
            while !piece.is_empty() {
                match scan.step(piece) {
                    Step::Feed(n) => {
                        out.push_str(&piece[..n]);
                        piece = &piece[n..];
                    }
                    Step::Skip(n) => piece = &piece[n..],
                }
            }
        }
        out
    }

    #[test]
    fn excess_attributes_are_cut_out() {
        for size in [1, 2, 3, 7, 1000] {
            for (input, expected) in [
                ("p a b c d>x<q e f g>", "p a b >x<q e f g>"),
                ("p a=1 b='c d e f>' g h=\">\" i>x", "p a=1 b='c d e f>' >x"),
                ("p a=x/y=z>b c d", "p a=x/y=z>b c d"),
                ("p a/b/c/>", "p a/b/>"),
                ("p a = b c = d e = >", "p a = b c = d >"),
                ("p a=\"1\"b=\"2\"c=\"3\">", "p a=\"1\"b=\"2\">"),
                ("/p a b c>d", "/p a b >d"),
                ("!-- a b c d e", "!-- a b c d e"),
                // The second `=` gives the attribute `=a` a value.
                ("p =a =b =c =d>", "p =a =b =c =d>"),
                ("p a=1 =b c>", "p a=1 =b >"),
            ] {
                assert_eq!(kept(input, size, 2), expected, "{input} by {size}");
            }
        }
    }
}
