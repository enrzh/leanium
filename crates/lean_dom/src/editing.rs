//! Editing a part of a document as the user does in `contenteditable`, and as
//! `document.execCommand` does.
//!
//! All changes go through a [`Tree`]: that of scripts tells observers and ranges of them. No
//! script runs in here, so nothing changes in between. Whoever fires events has to look
//! at the selection again after each.
//!
//! - [`editing_host`] says whether a node can be edited, and what belongs to that.
//! - [`Editing`] does commands, and keeps what is needed to take them back.
//! - [`reach`] and [`step`] are for keys that delete or move.
//! - [`clean_html`] is for markup from the clipboard, [`copy_html`] for what goes there.

mod blocks;
mod clean;
mod edit;
mod flow;
mod format;
mod names;
mod undo;

pub use clean::clean_html;
pub use flow::{editing_host, Host};
pub use names::is_known as is_editing_command;

use crate::{Boundary, Document, NodeId};
use edit::Editor;
use flow::{Flow, Role, Spot, Unit};
use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::HashSet;
use undo::{Going, History, Logged};

/// What can be changed in a document. Offsets are in UTF-16 units. All return whether it was
/// possible.
pub trait Tree {
    /// The document as it is now.
    fn doc(&self) -> &Document;
    /// Puts a node in front of another one, or at the end. It may be elsewhere before.
    fn insert(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) -> bool;
    /// Takes a node out of its parent.
    fn detach(&mut self, node: NodeId) -> bool;
    /// Replaces a part of a text.
    fn replace(&mut self, node: NodeId, at: usize, count: usize, text: &str) -> bool;
    /// Sets an attribute, or removes it.
    fn set_attr(&mut self, node: NodeId, name: &str, value: Option<&str>) -> bool;
    /// Makes an element.
    fn element(&mut self, tag: &str) -> Option<NodeId>;
    /// Makes a text.
    fn text(&mut self, text: &str) -> Option<NodeId>;
    /// Copies an element without what is in it.
    fn copy(&mut self, node: NodeId) -> Option<NodeId>;
    /// Makes nodes of markup, whose scripts never run.
    fn parse(&mut self, context: NodeId, html: &str) -> Vec<NodeId>;
}

/// For pages without scripts: whoever uses it has to see to styles and the layout.
impl Tree for Document {
    fn doc(&self) -> &Document {
        self
    }

    fn insert(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) -> bool {
        self.insert_before(parent, child, before).is_ok()
    }

    fn detach(&mut self, node: NodeId) -> bool {
        Document::detach(self, node).is_ok()
    }

    fn replace(&mut self, node: NodeId, at: usize, count: usize, text: &str) -> bool {
        self.replace_data(node, at, count, text).is_ok()
    }

    fn set_attr(&mut self, node: NodeId, name: &str, value: Option<&str>) -> bool {
        match value {
            Some(value) => Document::set_attr(self, node, name, value).is_ok(),
            None => self.remove_attr(node, name).is_ok(),
        }
    }

    fn element(&mut self, tag: &str) -> Option<NodeId> {
        Some(self.create_element(tag))
    }

    fn text(&mut self, text: &str) -> Option<NodeId> {
        Some(self.create_text(text))
    }

    fn copy(&mut self, node: NodeId) -> Option<NodeId> {
        Some(self.clone_node(node, false))
    }

    fn parse(&mut self, context: NodeId, html: &str) -> Vec<NodeId> {
        self.parse_fragment(context, html)
    }
}

/// How text may look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LookKind {
    Bold,
    Italic,
    Underline,
    Strike,
    Sub,
    Super,
    Color,
    Back,
    Font,
    Size,
}

/// A look to give, or to take without a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Look {
    kind: LookKind,
    value: Option<String>,
}

/// How far a key goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// A letter with its marks, or a picture.
    Char,
    /// To the end of a word.
    Word,
    /// To the end of the line, as far as that is known without a layout.
    Line,
    /// To the end of all.
    All,
}

/// Something to do where the selection is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Types text in place of what is selected. A line break in it is as Enter.
    Text(String),
    /// The same, while an input method composes: it is one step to undo with what it
    /// has sent before.
    Compose(String),
    /// Enter.
    Paragraph,
    /// Shift+Enter.
    Break,
    /// Deletes what is selected, or a step.
    Delete {
        /// How far, if nothing is selected.
        step: Step,
        /// Towards the start.
        back: bool,
    },
    /// Puts in markup as it is: [`clean_html`] is up to the caller.
    Html(String),
    #[doc(hidden)]
    Format(Format),
}

/// What only `execCommand` does.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum Format {
    /// Bold and the like, by its name: on or off.
    Toggle(&'static str),
    Color(String),
    Back(String),
    Font(String),
    Size(String),
    Link(String),
    Unlink,
    Clear,
    Block(String),
    List(&'static str),
    Indent,
    Outdent,
    Justify(&'static str),
}

/// What a command did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Done {
    /// What is selected now: where that began, and where the caret is.
    pub selected: (Boundary, Boundary),
    /// Whether anything in the document is different.
    pub changed: bool,
}

/// What belongs to the editing of one document.
#[derive(Debug, Default)]
pub struct Editing {
    history: History,
    /// How the next letter will look, if it comes where that was asked for.
    pending: Option<(Boundary, Vec<Look>)>,
    /// `styleWithCSS`
    css: bool,
    /// `defaultParagraphSeparator` is `p`.
    paragraphs: bool,
    /// `document.designMode` is `on`.
    pub design: bool,
}

/// The two ends in the order of the document, if one can edit both together.
fn ordered(doc: &Document, at: (Boundary, Boundary), design: bool) -> Option<(Host, Boundary, Boundary)> {
    doc.check_boundary(at.0).ok()?;
    doc.check_boundary(at.1).ok()?;
    let host = editing_host(doc, at.0.node, design)?;
    let other = editing_host(doc, at.1.node, design)?;
    if host.node != other.node {
        return None;
    }
    Some(match doc.compare_boundaries(at.0, at.1)? {
        Ordering::Greater => (host, at.1, at.0),
        _ => (host, at.0, at.1),
    })
}

/// What a key that deletes would take out from a place on: start and end. `None` if there is
/// nothing. With `keeps`, white space is shown as it is.
pub fn reach(doc: &Document, at: Boundary, step: Step, back: bool, design: bool, keeps: bool) -> Option<(Boundary, Boundary)> {
    let host = editing_host(doc, at.node, design)?;
    doc.check_boundary(at).ok()?;
    let flow = Flow { doc, host: host.node, keeps };
    let from = flow.enter(flow.spot(at)?);
    let next = if back { flow.back(from) } else { flow.ahead(from) };
    let (unit, to) = next?;
    if unit == Unit::Edge {
        // A line or a table between two blocks goes by itself.
        let beside = if back { flow.prev(to) } else { flow.next(to) };
        if let Some((Unit::Atom(n), _)) = beside.filter(|b| matches!(b.0, Unit::Atom(n) if flow.is_block_atom(n))) {
            let parent = doc.parent(n)?;
            let i = doc.node_index(n);
            return Some((Boundary::new(parent, i), Boundary::new(parent, i + 1)));
        }
    }
    let to = match step {
        // To delete a word or a line at its end takes the end.
        _ if unit == Unit::Edge => to,
        Step::Char => to,
        Step::Word => flow.word(from, back),
        Step::Line => match flow.line(from, back) {
            end if end == from => to,
            end => end,
        },
        Step::All => flow.outer(!back),
    };
    let (start, end) = if back { (to, flow.hug(from)) } else { (flow.hug_ahead(from), to) };
    Some((flow.boundary(start), flow.boundary(end)))
}

/// Where the caret gets from a place with a key. It stays at the ends.
pub fn step(doc: &Document, at: Boundary, step: Step, back: bool, design: bool, keeps: bool) -> Option<Boundary> {
    let host = editing_host(doc, at.node, design)?;
    doc.check_boundary(at).ok()?;
    let flow = Flow { doc, host: host.node, keeps };
    let from = flow.enter(flow.spot(at)?);
    let to = match step {
        Step::Char => {
            let next = if back { flow.back(from) } else { flow.ahead(from) };
            next.map_or(from, |s| s.1)
        }
        Step::Word => flow.word(from, back),
        Step::Line => flow.line(from, back),
        Step::All => flow.outer(!back),
    };
    // `enter` never leaves an empty line, but it could go to the block behind a gap.
    Some(flow.boundary(flow.enter(to)))
}

/// The place for a caret at or near a place in a host: not between two blocks.
pub fn caret_near(doc: &Document, at: Boundary, design: bool, keeps: bool) -> Option<Boundary> {
    let host = editing_host(doc, at.node, design)?;
    doc.check_boundary(at).ok()?;
    let flow = Flow { doc, host: host.node, keeps };
    Some(flow.boundary(flow.enter(flow.spot(at)?)))
}

/// All that `selectAll` selects in a host.
pub fn all_of(doc: &Document, host: NodeId, keeps: bool) -> (Boundary, Boundary) {
    let flow = Flow { doc, host, keeps };
    (flow.boundary(flow.outer(false)), flow.boundary(flow.outer(true)))
}

impl Editing {
    /// Nodes that must not be freed, as undo may need them.
    pub fn held(&self) -> &HashSet<NodeId> {
        self.history.held()
    }

    /// Whether there is something to take back, or to do again.
    pub fn can_undo(&self, host: NodeId, redo: bool) -> bool {
        self.history.has(host, redo)
    }

    /// The next letter is a step of its own to undo, as after a click.
    pub fn pause(&mut self, host: NodeId) {
        self.history.pause(host);
    }

    /// Takes the last command in a host back, or does it again. `None` if there is none, or if
    /// the page has changed what it was about.
    pub fn undo<T: Tree>(&mut self, tree: &mut T, host: NodeId, redo: bool) -> Option<Done> {
        self.pending = None;
        self.history.hold(None);
        let selected = self.history.travel(tree, host, redo)?;
        Some(Done { selected, changed: true })
    }

    /// Does a command where `at` is, from an end of the selection to the caret. `None` if that
    /// cannot be edited, or if there is nothing to do. With `keeps`, white space is
    /// shown as it is.
    pub fn run<T: Tree>(&mut self, tree: &mut T, at: (Boundary, Boundary), command: &Command, keeps: bool) -> Option<Done> {
        let (host, first, last) = ordered(tree.doc(), at, self.design)?;
        let pending = self.pending.take().filter(|p| p.0 == first && first == last).map(|p| p.1);
        self.history.hold(None);
        if host.plain && matches!(command, Command::Format(_)) {
            return None;
        }
        let collapsed = first == last;
        let mut log = Logged::new(tree);
        let separator = if self.paragraphs { "p" } else { "div" };
        let mut e = Editor { tree: &mut log, host, keeps, separator };
        let (mut start, mut end) = (e.flow().spot(first)?, e.flow().spot(last)?);
        let mut kind = None;
        let mut selected = None;
        match command {
            Command::Text(text) | Command::Compose(text) => {
                let mut at = start;
                if !collapsed {
                    // It looks like the first letter that it replaces.
                    start = e.flow().hug_ahead(start);
                    at = e.delete(start, end, !text.is_empty());
                }
                if !text.contains(['\n', '\r']) && text.chars().take(65).count() < 65 {
                    kind = Some(Going::Typing);
                }
                let text = text.replace("\r\n", "\n").replace('\r', "\n");
                // What is more than that is one line.
                for (i, line) in text.splitn(edit::MOST, '\n').enumerate() {
                    if i > 0 {
                        at = e.insert_paragraph(at);
                    }
                    at = e.insert_text(at, line);
                    if let (Some(looks), Spot::Text(n, end)) = (pending.as_ref().filter(|_| !line.is_empty()), at) {
                        let text = e.doc().text(n).and_then(|t| t.get(..end)).unwrap_or("");
                        let from = text.char_indices().rev().take(line.chars().count()).last().map_or(end, |c| c.0);
                        let pieces = e.pieces(Spot::Text(n, from), at);
                        for look in looks {
                            e.apply(&pieces, look, self.css);
                        }
                        if let Some(&last) = pieces.last() {
                            at = Spot::Text(last, e.doc().text(last).map_or(0, str::len));
                        }
                    }
                }
                end = at;
            }
            Command::Html(html) => {
                // First, as nothing is to be lost if it is refused.
                let block = e.flow().block(start);
                let nodes = e.tree.parse(block, html);
                if nodes.is_empty() && !html.trim().is_empty() {
                    return None;
                }
                let at = if collapsed { start } else { e.delete(start, end, false) };
                end = e.insert_nodes(at, nodes);
            }
            Command::Paragraph | Command::Break => {
                let at = if collapsed { start } else { e.delete(start, end, false) };
                end = match command {
                    Command::Paragraph => e.insert_paragraph(at),
                    _ => e.insert_break(at),
                };
            }
            Command::Delete { step, back } => {
                if collapsed {
                    let item = e.flow().block(start);
                    let doc = e.doc();
                    let first = flow::name(doc, item) == "li" && item != host.node && !doc.children(doc.parent(item)?).take_while(|&n| n != item).any(|n| doc.is_element(n));
                    let begins = e.flow().back(start).is_none_or(|b| b.0 == Unit::Edge && e.flow().block(b.1) != item);
                    if *back && first && begins {
                        end = e.leave_list(item);
                    } else {
                        let (a, b) = reach(e.doc(), at.1, *step, *back, self.design, keeps)?;
                        (start, end) = (e.flow().spot(a)?, e.flow().spot(b)?);
                        kind = Some(Going::Deleting);
                        end = e.delete(start, end, false);
                    }
                } else {
                    end = e.delete(start, end, false);
                }
            }
            Command::Format(format) => {
                if collapsed {
                    if let Some(look) = wanted(&e, format, start, end, pending.as_deref()) {
                        let mut looks = pending.unwrap_or_default();
                        looks.retain(|l| l.kind != look.kind);
                        looks.push(look);
                        self.pending = Some((first, looks));
                        self.history.hold(Some(first.node));
                        return Some(Done { selected: at, changed: false });
                    }
                }
                let (a, b) = e.format(format, start, end, collapsed, self.css)?;
                let flow = e.flow();
                selected = Some((flow.boundary(a), flow.boundary(b)));
            }
        }
        let caret = e.flow().boundary(end);
        let selected = selected.unwrap_or((caret, caret));
        if log.restore_lost() {
            return None;
        }
        let changed = log.has_changed();
        let before = match command {
            // It goes on where it was.
            Command::Compose(_) => self.history.last_place(host.node).unwrap_or(at),
            _ => at,
        };
        self.history.push(host.node, log, before, selected, kind);
        Some(Done { selected, changed })
    }
}

/// The look that a command stands for: with bold and the like, the other of what is there.
fn wanted<T: Tree>(e: &Editor<'_, T>, format: &Format, start: Spot, end: Spot, pending: Option<&[Look]>) -> Option<Look> {
    let look = |kind, value: &str| Some(Look { kind, value: Some(value.to_owned()) });
    match format {
        Format::Toggle(name) => {
            let kind = names::toggle(name)?;
            let on = is_on(&e.flow(), kind, start, end, pending);
            Some(Look { kind, value: (!on).then(String::new) })
        }
        Format::Color(v) => look(LookKind::Color, v),
        Format::Back(v) => look(LookKind::Back, v),
        Format::Font(v) => look(LookKind::Font, v),
        Format::Size(v) => look(LookKind::Size, v),
        _ => None,
    }
}

fn node_at(at: Spot) -> NodeId {
    match at {
        Spot::Text(n, _) | Spot::In(n, _) => n,
    }
}

/// Whether all of a selection has a look.
fn is_on(flow: &Flow, kind: LookKind, start: Spot, end: Spot, pending: Option<&[Look]>) -> bool {
    if let Some(look) = pending.and_then(|p| p.iter().find(|l| l.kind == kind)) {
        return look.value.is_some();
    }
    if start == end {
        return format::look_at(flow, node_at(flow.hug(start)), kind).is_some();
    }
    let texts = format::texts(flow, start, end);
    !texts.is_empty() && texts.iter().all(|&t| format::look_at(flow, t, kind).is_some())
}

impl<T: Tree> Editor<'_, T> {
    fn format(&mut self, format: &Format, start: Spot, end: Spot, collapsed: bool, css: bool) -> Option<(Spot, Spot)> {
        if let Some(look) = wanted(self, format, start, end, None) {
            let texts = self.pieces(start, end);
            self.apply(&texts, &look, css);
            return Some(self.around_texts(&texts, start, end));
        }
        let text = |f: &Format| matches!(f, Format::Link(_) | Format::Unlink | Format::Clear);
        if text(format) {
            if collapsed {
                // The whole link that the caret is in.
                let link = self.link_at(node_at(self.flow().hug(start))).filter(|_| *format == Format::Unlink)?;
                let mark = self.mark(start);
                self.unwrap(link);
                let at = self.find(mark);
                return Some((at, at));
            }
            let texts = self.pieces(start, end);
            match format {
                Format::Link(href) => self.link(&texts, href),
                Format::Unlink => self.unlink(&texts),
                _ => self.remove_format(&texts),
            }
            return Some(self.around_texts(&texts, start, end));
        }
        let lines = self.lines(start, end);
        let marks = match (self.flow().is_inside(node_at(start)), self.flow().is_inside(node_at(end))) {
            (true, true) => (self.mark(self.flow().enter(start)), self.mark(self.flow().enter(end))),
            _ => return None,
        };
        match format {
            Format::Block(tag) => self.format_block(&lines, tag),
            Format::List(list) => self.toggle_list(&lines, list),
            Format::Indent => self.indent(&lines),
            Format::Outdent => self.outdent(&lines),
            Format::Justify(side) => self.justify(&lines, side),
            _ => {}
        }
        Some((self.find(marks.0), self.find(marks.1)))
    }

    /// Joins texts again after a command, and selects them.
    fn around_texts(&mut self, texts: &[NodeId], start: Spot, end: Spot) -> (Spot, Spot) {
        let (Some(&first), Some(&last)) = (texts.first(), texts.last()) else { return (start, end) };
        let mut spots = [Spot::Text(first, 0), Spot::Text(last, self.doc().text(last).map_or(0, str::len))];
        self.join_texts(texts, &mut spots);
        (spots[0], spots[1])
    }
}

/// What the user sees of an element, and may select.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// Nothing, and nothing of what is in it, as with `display: none`.
    Nothing,
    /// Not itself, but an element in it may be, as with `visibility: hidden` and
    /// `user-select: none`.
    Below,
    /// It is seen.
    All,
}

/// Markup of what is between two places, with the elements around it that say how it looks.
/// It still has all attributes that a page put there, see [`clean_html`], but only what `seen`
/// says is seen.
pub fn copy_html(doc: &Document, from: Boundary, to: Boundary, seen: &dyn Fn(NodeId) -> Seen) -> String {
    copy(doc, from, to, seen, false)
}

/// The texts between two places, as far as they are seen, with a line for every block.
pub fn copy_text(doc: &Document, from: Boundary, to: Boundary, seen: &dyn Fn(NodeId) -> Seen) -> String {
    copy(doc, from, to, seen, true)
}

fn copy(doc: &Document, from: Boundary, to: Boundary, seen: &dyn Fn(NodeId) -> Seen, plain: bool) -> String {
    let (start, end) = match doc.compare_boundaries(from, to) {
        Some(Ordering::Greater) => (to, from),
        Some(Ordering::Less) => (from, to),
        // Nor the elements around a caret.
        Some(Ordering::Equal) | None => return String::new(),
    };
    let Some(root) = doc.document_element() else { return String::new() };
    let flow = Flow { doc, host: root, keeps: true };
    let (Some(start), Some(end)) = (flow.spot(start), flow.spot(end)) else { return String::new() };
    let path = |at: Spot| -> Vec<NodeId> {
        let n = node_at(at);
        std::iter::once(n).chain(doc.ancestors(n)).collect()
    };
    let copy = Copy { doc, start, end, starts: path(start), ends: path(end), seen, plain, edge: Cell::new(false) };
    let Some(&common) = copy.starts.iter().find(|n| copy.ends.contains(n)) else { return String::new() };
    let mut top = common;
    while let Some(up) = doc.parent(top).filter(|&u| u != root) {
        let part = |n: NodeId| matches!(flow::name(doc, n), "li" | "tr" | "td" | "th" | "tbody" | "thead" | "tfoot");
        let whole = part(top) && top == common && copy.ends.first() != copy.starts.first();
        let more = matches!(flow.role(top), Role::Text | Role::Inline) && flow.role(up) == Role::Inline;
        if !whole && !more && !(part(top) && top != common) {
            break;
        }
        top = up;
    }
    // What is around it may hide all of it.
    if doc.ancestors(top).any(|n| doc.is_element(n) && seen(n) == Seen::Nothing) {
        return String::new();
    }
    let mut out = String::new();
    let shown = flow.role(top) != Role::Block || flow::is_list(flow::name(doc, top)) || flow::name(doc, top) == "table";
    copy.write(top, (true, true), shown, 0, &mut out);
    out
}

struct Copy<'a> {
    doc: &'a Document,
    start: Spot,
    end: Spot,
    starts: Vec<NodeId>,
    ends: Vec<NodeId>,
    seen: &'a dyn Fn(NodeId) -> Seen,
    /// Only the texts.
    plain: bool,
    /// The same: a block has begun or ended since the last one.
    edge: Cell<bool>,
}

impl Copy<'_> {
    /// Text without markup, in a line of its own if a block begins or ends in front of it.
    fn write_plain(&self, text: &str, out: &mut String) {
        // White space between two blocks is none.
        if text.is_empty() || self.edge.get() && text.chars().all(flow::is_space) {
            return;
        }
        self.end_line(out);
        out.push_str(text);
    }

    fn end_line(&self, out: &mut String) {
        if self.edge.take() && !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
    }

    fn write(&self, node: NodeId, (left, right): (bool, bool), shown: bool, depth: usize, out: &mut String) {
        let doc = self.doc;
        // What has no slot is not shown either.
        if out.len() > 4 << 20 || depth > 400 || doc.has_shadow_roots() && doc.flat_parent(node).is_none() {
            return;
        }
        if doc.is_text(node) {
            // The elements on the way here have been looked at, but not the one around the first.
            if depth == 0 && doc.parent(node).is_some_and(|p| doc.is_element(p) && (self.seen)(p) != Seen::All) {
                return;
            }
            let text = doc.text(node).unwrap_or("");
            let from = match self.start {
                Spot::Text(n, i) if n == node => i,
                _ => 0,
            };
            let to = match self.end {
                Spot::Text(n, i) if n == node => i,
                _ => text.len(),
            };
            let part = text.get(from..to).unwrap_or("");
            return if self.plain { self.write_plain(part, out) } else { clean::escape(part, out) };
        }
        let name = flow::name(doc, node);
        if !doc.is_element(node) || name.is_empty() || matches!(name, "script" | "style" | "template") {
            return;
        }
        let seen = (self.seen)(node);
        if seen == Seen::Nothing {
            return;
        }
        if self.plain && name == "br" && seen == Seen::All {
            self.end_line(out);
            out.push('\n');
        }
        let block = self.plain && flow::is_block_name(name);
        if block {
            self.edge.set(true);
        }
        let shown = shown && seen == Seen::All && !self.plain;
        if shown {
            out.push('<');
            out.push_str(name);
            for a in doc.attrs(node).filter(|a| a.namespace == crate::Namespace::None) {
                let own = doc.atom_str(a.name);
                // Names that the parser would read as something else are of no use here.
                if own.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) {
                    out.extend([" ", own, "=\""]);
                    clean::escape(a.value, out);
                    out.push('"');
                }
            }
            out.push('>');
        }
        let child = |path: &[NodeId]| path.iter().copied().find(|&n| doc.parent(n) == Some(node));
        let (mut at, first) = match self.start {
            Spot::In(p, before) if left && p == node => (before, None),
            _ if left => {
                let c = child(&self.starts);
                (c.or(doc.first_child(node)), c)
            }
            _ => (doc.first_child(node), None),
        };
        let (stop, last) = match self.end {
            Spot::In(p, before) if right && p == node => (before, None),
            _ if right => (None, child(&self.ends)),
            _ => (None, None),
        };
        while let Some(n) = at.filter(|_| at != stop) {
            if seen == Seen::All || !doc.is_text(n) {
                self.write(n, (first == Some(n), last == Some(n)), true, depth + 1, out);
            }
            if last == Some(n) {
                break;
            }
            at = doc.next_sibling(n);
        }
        if block {
            self.edge.set(true);
        }
        if shown && !matches!(name, "br" | "hr" | "img" | "input" | "col" | "wbr" | "embed" | "source" | "track" | "link" | "meta" | "base" | "area" | "param") {
            out.extend(["</", name, ">"]);
        }
    }
}
