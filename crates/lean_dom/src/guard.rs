//! Keeps hostile markup from blocking the parser.
//!
//! `html5ever`'s tree builder follows the specification's algorithms literally.
//! Some of them walk the stack of open elements or the list of active
//! formatting elements for every tag, so they are quadratic if the page makes
//! those lists long. Nothing in the tree builder bounds them. [`Guard`] sits
//! between it and the tokenizer: it closes elements when the stack grows past
//! the depth limit, adds up an estimate of the work done, and drops all further
//! tokens once a limit is hit.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use html5ever::tokenizer::{Tag, TagKind, Token, TokenSink, TokenSinkResult};
use html5ever::tree_builder::{Tracer, TreeBuilder};
use html5ever::{local_name, Attribute, LocalName};

use crate::document::NodeId;
use crate::parse::{LimitHit, ParseLimits};
use crate::sink::{Handle, NameCache, Sink, TOO_MANY_NODES};
use crate::tokenizer::Receiver;

/// Start tags between two looks at the tree builder's lists and the clock.
const CHECK_EVERY: u32 = 128;
/// Work every parse may do regardless of its input size; one unit is about 1 ns.
const BASE_WORK: u64 = 60_000_000;

/// `html5ever` keeps names in a hash table of fixed size with a known hash, one
/// for the whole process, so a page can have all its names in one chain. Then
/// each new name of any parser is looked for behind all that are kept. This many
/// a parser may always keep; that is more than real pages do.
const KEPT_NAMES: usize = 256;
/// A parser that keeps more is stopped when all together keep more than this.
const ALL_KEPT_NAMES: usize = 8192;

/// How many names all parsers keep.
static KEPT: AtomicUsize = AtomicUsize::new(0);

/// The names in that table that a parser keeps, or a few more: those of
/// elements that are open or were closed early, and of the attributes of active
/// formatting elements.
#[derive(Default)]
struct KeptNames {
    names: RefCell<HashSet<LocalName>>,
    /// How many there were after the last look at the tree builder's lists.
    measured: Cell<usize>,
}

impl KeptNames {
    fn len(&self) -> usize {
        self.names.borrow().len()
    }

    fn add(&self, name: &LocalName) {
        // Short names and those of HTML are not in the table.
        if name.is_dynamic() && self.names.borrow_mut().insert(name.clone()) {
            KEPT.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn clear(&self) {
        KEPT.fetch_sub(self.names.take().len(), Ordering::Relaxed);
    }
}

impl Drop for KeptNames {
    fn drop(&mut self) {
        self.clear();
    }
}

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
    kept: KeptNames,
    /// Whether elements were closed for that. At which depth they were depends
    /// on how many start tags came before.
    pub flattened: Cell<bool>,
    /// Whether the context element is a `<select>`, in which `<input>` is
    /// ignored.
    pub select_context: bool,
    stopped: Cell<Option<LimitHit>>,
    limits: ParseLimits,
    cancel: Option<Arc<AtomicBool>>,
}

impl Guard {
    pub fn new(
        builder: TreeBuilder<Handle, Sink>,
        limits: ParseLimits,
    ) -> Guard {
        let guard = Guard {
            builder,
            until_check: Cell::new(CHECK_EVERY),
            formatting: Cell::new(0),
            formatting_attributes: Cell::new(0),
            measured: Cell::new(0),
            closed: RefCell::default(),
            kept: KeptNames::default(),
            flattened: Cell::new(false),
            select_context: false,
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
            // The options that are still open are not complete.
            self.builder.sink.selected_content.set(false);
        }
    }

    /// Stops the parse because the budget is used up.
    fn stop_over_budget(&self) {
        self.stop(if self.builder.sink.too_many_nodes() {
            LimitHit::Nodes
        } else {
            LimitHit::Work
        });
    }

    /// Called at the very end: closing the last elements can still pass a
    /// limit, and no token comes after that.
    pub fn check_end(&self) {
        if self.builder.sink.cut.get() {
            self.stop_over_budget();
        }
    }

    /// Work done so far.
    pub fn work(&self) -> u64 {
        self.builder.sink.work.get() & !TOO_MANY_NODES
    }

    /// Sets the budget for an input of `total` bytes so far.
    pub fn allow_bytes(&self, total: usize) {
        self.builder.sink.budget.set(work_budget(&self.limits, total));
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
        if formatting == 0 && self.closed.borrow().is_empty() && self.kept.len() > KEPT_NAMES {
            self.kept.clear();
            for h in &handles {
                self.kept.add(&h.local);
            }
        }
        self.kept.measured.set(self.kept.len());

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

    /// Accounts for the names of a start tag that the tree builder may keep.
    fn keep_names(&self, tag: &Tag, line: u64) {
        let attrs: &[Attribute] = if is_formatting(&tag.name) { &tag.attrs } else { &[] };
        let names = || std::iter::once(&tag.name).chain(attrs.iter().map(|a| &a.name.local));
        let new = names().filter(|n| n.is_dynamic()).count();
        if new == 0 {
            return;
        }
        let kept = self.kept.len() + new;
        if kept > KEPT_NAMES {
            // Perhaps none of the old ones are kept any more.
            let too_many = KEPT.load(Ordering::Relaxed) + new > ALL_KEPT_NAMES;
            if too_many || kept > 2 * self.kept.measured.get() {
                self.check(line);
            }
        }
        names().for_each(|n| self.kept.add(n));
        if self.kept.len() > KEPT_NAMES && KEPT.load(Ordering::Relaxed) > ALL_KEPT_NAMES {
            self.stop(LimitHit::Work);
        }
    }

    /// Accounts for a start tag before the tree builder sees it.
    fn start_tag(&self, tag: &Tag, line: u64) {
        let attrs = tag.attrs.len() as u64;
        if attrs > 16 {
            // The names can be such that they are all in one chain of the table
            // in which `html5ever` keeps them; then each was compared with all
            // before it.
            self.charge(attrs * attrs / 8);
        }
        self.keep_names(tag, line);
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
        if self.builder.sink.is_over() {
            self.stop_over_budget();
        }
        if self.stopped.get().is_some() {
            // The end of the file still creates `<html>` and `<body>`.
            return match token {
                Token::EOFToken => self.builder.process_token(token, line),
                _ => TokenSinkResult::Continue,
            };
        }
        match &token {
            Token::TagToken(tag) if tag.kind == TagKind::StartTag => {
                if self.select_context
                    && tag.name == local_name!("input")
                    && !self.adjusted_current_node_present_but_not_in_html_namespace()
                {
                    return TokenSinkResult::Continue;
                }
                self.start_tag(tag, line)
            }
            Token::TagToken(tag) if self.end_tag(tag) => return TokenSinkResult::Continue,
            _ => {}
        }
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

impl Receiver for Guard {
    /// Each look may go past all names that this parser keeps, see
    /// [`KEPT_NAMES`]; the sink remembers some as well. For those of others it
    /// does not pay, or a page could have another one cut.
    fn looked_up_names(&self, count: u64, kept: u64) {
        let kept = self.kept.len() as u64 + kept + NameCache::SIZE as u64;
        self.charge(count * kept / 4);
    }

    fn processing_instruction(&self, target: &str) {
        if self.stopped.get().is_none() {
            self.builder.sink.target.replace(Some(target.to_owned()));
        }
    }
}
