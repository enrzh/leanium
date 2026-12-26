//! Going through what one can edit, by what the user sees as one step: a letter, a picture,
//! the end of a line or of a block. White space that is folded away is no step.
//!
//! No styles are known here. Blocks are told by their names, and the caller says whether
//! white space is kept.

use crate::{Boundary, Document, NodeId, NodeKind};

/// A place in the tree. In a text it is a byte offset, elsewhere in front of a child of the
/// node or behind the last one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Spot {
    Text(NodeId, usize),
    In(NodeId, Option<NodeId>),
}

/// What is between two places.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unit {
    Char(char),
    /// Something that is there as a whole: a picture, or what cannot be edited.
    Atom(NodeId),
    Br(NodeId),
    /// The start or the end of a block.
    Edge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Text,
    Br,
    Atom,
    Block,
    Inline,
    /// Comments, and elements that are never shown.
    Nothing,
}

const BLOCKS: &[&str] = &[
    "address", "article", "aside", "blockquote", "body", "caption", "center", "dd", "details", "dialog", "dir", "div",
    "dl", "dt", "fieldset", "figcaption", "figure", "footer", "form", "h1", "h2", "h3", "h4", "h5", "h6", "header",
    "hgroup", "html", "legend", "li", "listing", "main", "menu", "nav", "ol", "p", "plaintext", "pre", "search",
    "section", "summary", "table", "tbody", "td", "tfoot", "th", "thead", "tr", "ul", "xmp",
];
const WHOLE: &[&str] = &[
    "audio", "button", "canvas", "embed", "hr", "iframe", "img", "input", "math", "meter", "object", "progress",
    "select", "svg", "textarea", "video",
];
const UNSEEN: &[&str] =
    &["base", "datalist", "head", "link", "meta", "noscript", "param", "script", "style", "template", "title"];

/// What the browser itself folds. A no-break space is none of them.
pub(crate) fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{c}')
}

/// The name of an HTML element.
pub(crate) fn name(doc: &Document, node: NodeId) -> &str {
    doc.tag_name(node).filter(|_| doc.is_html_element(node)).unwrap_or("")
}

pub(crate) fn is_list(name: &str) -> bool {
    matches!(name, "ul" | "ol" | "menu" | "dir")
}

pub(crate) fn is_cell(name: &str) -> bool {
    matches!(name, "td" | "th" | "caption")
}

pub(crate) fn is_block_name(name: &str) -> bool {
    BLOCKS.binary_search(&name).is_ok()
}

/// What `contenteditable` of this element says: `Some(None)` for `false`, and whether only
/// plain text is allowed.
fn says(doc: &Document, node: NodeId) -> Option<Option<bool>> {
    let value = doc.attr(node, crate::atoms::CONTENTEDITABLE).filter(|_| doc.is_html_element(node))?;
    if value.eq_ignore_ascii_case("false") {
        Some(None)
    } else if value.is_empty() || value.eq_ignore_ascii_case("true") {
        Some(Some(false))
    } else if value.eq_ignore_ascii_case("plaintext-only") {
        Some(Some(true))
    } else {
        None
    }
}

/// Where a node can be edited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Host {
    /// The outermost element around the node that can be edited with it.
    pub node: NodeId,
    /// Only plain text may be put in: `contenteditable=plaintext-only`.
    pub plain: bool,
}

/// The editing host of a node, or `None` if it cannot be edited. With `design`, the whole
/// document can be, see `document.designMode`.
pub fn editing_host(doc: &Document, node: NodeId, design: bool) -> Option<Host> {
    let mut plain = None;
    let mut host = None;
    for n in std::iter::once(node).chain(doc.ancestors(node)) {
        match says(doc, n) {
            Some(None) => return host.map(|node| Host { node, plain: plain.unwrap_or(false) }),
            Some(Some(only)) => {
                plain.get_or_insert(only);
                host = Some(n);
            }
            None => {}
        }
    }
    if design {
        let html = doc.document_element().filter(|_| doc.is_connected_plainly(node));
        let body = html.and_then(|html| doc.children(html).find(|&n| name(doc, n) == "body"));
        host = body.or(host);
    }
    host.map(|node| Host { node, plain: plain.unwrap_or(false) })
}

impl Document {
    /// In the document itself, and not in a shadow tree.
    fn is_connected_plainly(&self, node: NodeId) -> bool {
        node == self.root() || self.ancestors(node).last() == Some(self.root())
    }
}

/// The start of the last cluster of `text`: a letter with its marks, a flag, a face with its
/// colour, all that are one for the user.
pub(crate) fn cluster_back(text: &str) -> usize {
    let mut all = text.char_indices().rev().peekable();
    let Some((mut at, mut c)) = all.next() else { return 0 };
    if c == '\n' && all.peek().is_some_and(|p| p.1 == '\r') {
        return at - 1;
    }
    if is_flag(c) {
        // They come in pairs, counted from the first one.
        let row = 1 + text[..at].chars().rev().take(4096).take_while(|c| is_flag(*c)).count();
        return if row % 2 == 0 { at - c.len_utf8() } else { at };
    }
    for (i, before) in all.take(64) {
        if !joins(c) && before != '\u{200d}' || is_space(before) {
            break;
        }
        (at, c) = (i, before);
    }
    at
}

/// The end of the first cluster of `text`.
pub(crate) fn cluster_ahead(text: &str) -> usize {
    let mut all = text.char_indices();
    let Some((_, first)) = all.next() else { return 0 };
    let mut last = first;
    for (i, c) in all.take(64) {
        let flags = is_flag(first) && is_flag(c) && i == first.len_utf8();
        let lines = first == '\r' && c == '\n';
        let held = !is_space(last) && (joins(c) || last == '\u{200d}');
        if !flags && !lines && !held {
            return i;
        }
        last = c;
    }
    text.char_indices().nth(65).map_or(text.len(), |c| c.0)
}

fn is_flag(c: char) -> bool {
    matches!(c, '\u{1f1e6}'..='\u{1f1ff}')
}

/// Whether it belongs to the letter in front of it.
fn joins(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}' | '\u{483}'..='\u{489}' | '\u{591}'..='\u{5bd}' | '\u{64b}'..='\u{65f}'
        | '\u{e31}' | '\u{e34}'..='\u{e3a}' | '\u{e47}'..='\u{e4e}' | '\u{93c}' | '\u{94d}' | '\u{1ab0}'..='\u{1aff}'
        | '\u{1dc0}'..='\u{1dff}' | '\u{200d}' | '\u{20d0}'..='\u{20ff}' | '\u{3099}' | '\u{309a}'
        | '\u{fe00}'..='\u{fe0f}' | '\u{fe20}'..='\u{fe2f}' | '\u{1f3fb}'..='\u{1f3ff}' | '\u{e0020}'..='\u{e007f}'
        | '\u{e0100}'..='\u{e01ef}')
}

fn to_units(text: &str, bytes: usize) -> usize {
    text.get(..bytes).unwrap_or(text).chars().map(char::len_utf16).sum()
}

fn to_bytes(text: &str, units: usize) -> usize {
    let mut left = units;
    for (i, c) in text.char_indices() {
        if left < c.len_utf16() {
            return i;
        }
        left -= c.len_utf16();
    }
    text.len()
}

/// The way through a host.
#[derive(Clone, Copy)]
pub(crate) struct Flow<'a> {
    pub doc: &'a Document,
    pub host: NodeId,
    /// White space is shown as it is.
    pub keeps: bool,
}

impl<'a> Flow<'a> {
    pub fn role(&self, node: NodeId) -> Role {
        match self.doc.kind(node) {
            Some(NodeKind::Text) => return Role::Text,
            Some(NodeKind::Element) => {}
            _ => return Role::Nothing,
        }
        if !self.doc.is_html_element(node) {
            return Role::Atom;
        }
        let name = name(self.doc, node);
        let within = |list: &[&str]| list.binary_search(&name).is_ok();
        if name == "br" {
            Role::Br
        } else if within(UNSEEN) {
            Role::Nothing
        } else if within(WHOLE) || node != self.host && says(self.doc, node) == Some(None) {
            Role::Atom
        } else if within(BLOCKS) || node == self.host {
            Role::Block
        } else {
            Role::Inline
        }
    }

    /// Whether something that is there as a whole has lines of its own.
    pub fn is_block_atom(&self, node: NodeId) -> bool {
        let name = name(self.doc, node);
        self.role(node) == Role::Atom && (name == "hr" || BLOCKS.binary_search(&name).is_ok())
    }

    pub fn is_inside(&self, node: NodeId) -> bool {
        node == self.host || self.doc.ancestors(node).any(|n| n == self.host)
    }

    fn keeps_in(&self, node: NodeId) -> bool {
        self.keeps
            || self.doc.ancestors(node).take_while(|&n| n != self.host).any(|n| name(self.doc, n) == "pre")
            || name(self.doc, self.host) == "pre"
    }

    // ----- places -----

    pub fn spot(&self, at: Boundary) -> Option<Spot> {
        if !self.doc.is_alive(at.node) || !self.is_inside(at.node) {
            return None;
        }
        // From the inside of something that is there as a whole to the front of it.
        let mut out = None;
        for n in std::iter::once(at.node).chain(self.doc.ancestors(at.node)) {
            if n == self.host {
                break;
            }
            if matches!(self.role(n), Role::Atom | Role::Br | Role::Nothing) {
                out = Some(Spot::In(self.doc.parent(n)?, Some(n)));
            }
        }
        Some(out.unwrap_or_else(|| match self.doc.text(at.node).filter(|_| self.doc.is_text(at.node)) {
            Some(text) => Spot::Text(at.node, to_bytes(text, at.offset)),
            None => Spot::In(at.node, self.doc.children(at.node).nth(at.offset)),
        }))
    }

    pub fn boundary(&self, at: Spot) -> Boundary {
        match at {
            Spot::Text(n, i) => Boundary::new(n, to_units(self.doc.text(n).unwrap_or(""), i)),
            Spot::In(p, Some(b)) => Boundary::new(p, self.doc.node_index(b)),
            Spot::In(p, None) => Boundary::new(p, self.doc.children(p).count()),
        }
    }

    pub fn start(&self) -> Spot {
        Spot::In(self.host, self.doc.first_child(self.host))
    }

    pub fn end(&self) -> Spot {
        Spot::In(self.host, None)
    }

    /// The innermost block around a place.
    pub fn block(&self, at: Spot) -> NodeId {
        let node = match at {
            Spot::Text(n, _) | Spot::In(n, _) => n,
        };
        self.block_of(node)
    }

    /// The same for a node, itself if it is one.
    pub fn block_of(&self, node: NodeId) -> NodeId {
        let mut all = std::iter::once(node).chain(self.doc.ancestors(node));
        all.find(|&n| n == self.host || self.role(n) == Role::Block).unwrap_or(self.host)
    }

    // ----- steps in the tree -----

    /// What is in front of a place, and the place in front of that.
    pub fn prev(&self, mut at: Spot) -> Option<(Unit, Spot)> {
        let doc = self.doc;
        loop {
            at = match at {
                Spot::Text(n, i) => match doc.text(n)?.get(..i)?.chars().next_back() {
                    Some(c) => return Some((Unit::Char(c), Spot::Text(n, i - c.len_utf8()))),
                    None => Spot::In(doc.parent(n)?, Some(n)),
                },
                Spot::In(p, before) => {
                    let child = match before {
                        Some(b) => doc.prev_sibling(b),
                        None => doc.last_child(p),
                    };
                    let Some(c) = child else {
                        if p == self.host {
                            return None;
                        }
                        let up = Spot::In(doc.parent(p)?, Some(p));
                        if self.role(p) == Role::Block {
                            return Some((Unit::Edge, up));
                        }
                        at = up;
                        continue;
                    };
                    let front = Spot::In(p, Some(c));
                    match self.role(c) {
                        Role::Text => Spot::Text(c, doc.text(c)?.len()),
                        Role::Nothing => front,
                        Role::Br => return Some((Unit::Br(c), front)),
                        Role::Atom => return Some((Unit::Atom(c), front)),
                        Role::Block => return Some((Unit::Edge, Spot::In(c, None))),
                        Role::Inline => Spot::In(c, None),
                    }
                }
            }
        }
    }

    /// What is behind a place, and the place behind that.
    pub fn next(&self, mut at: Spot) -> Option<(Unit, Spot)> {
        let doc = self.doc;
        loop {
            at = match at {
                Spot::Text(n, i) => match doc.text(n)?.get(i..)?.chars().next() {
                    Some(c) => return Some((Unit::Char(c), Spot::Text(n, i + c.len_utf8()))),
                    None => Spot::In(doc.parent(n)?, doc.next_sibling(n)),
                },
                Spot::In(p, None) => {
                    if p == self.host {
                        return None;
                    }
                    let up = Spot::In(doc.parent(p)?, doc.next_sibling(p));
                    if self.role(p) == Role::Block {
                        return Some((Unit::Edge, up));
                    }
                    up
                }
                Spot::In(p, Some(c)) => {
                    let behind = Spot::In(p, doc.next_sibling(c));
                    match self.role(c) {
                        Role::Text => Spot::Text(c, 0),
                        Role::Nothing => behind,
                        Role::Br => return Some((Unit::Br(c), behind)),
                        Role::Atom => return Some((Unit::Atom(c), behind)),
                        Role::Block => return Some((Unit::Edge, Spot::In(c, doc.first_child(c)))),
                        Role::Inline => Spot::In(c, doc.first_child(c)),
                    }
                }
            }
        }
    }

    /// Whether the white space from `from` to `to` is seen, which are next to each other.
    pub fn shows(&self, from: Spot, to: Spot) -> bool {
        if let Spot::Text(n, _) = from {
            if self.keeps_in(n) {
                return true;
            }
        }
        let first = match self.prev(from) {
            Some((Unit::Char(c), _)) => !is_space(c),
            Some((Unit::Atom(n), _)) => !self.is_block_atom(n),
            _ => false,
        };
        first && self.has_more(to)
    }

    /// Whether anything is seen between a place and the end of its line.
    fn has_more(&self, mut at: Spot) -> bool {
        loop {
            match self.next(at) {
                Some((Unit::Char(c), to)) if is_space(c) => at = to,
                Some((Unit::Char(_), _)) => return true,
                Some((Unit::Atom(n), _)) => return !self.is_block_atom(n),
                _ => return false,
            }
        }
    }

    /// Whether a `<br>` only holds the line open that it is the last of.
    pub fn is_filler(&self, br: NodeId) -> bool {
        let Some(parent) = self.doc.parent(br) else { return false };
        let mut at = Spot::In(parent, self.doc.next_sibling(br));
        loop {
            match self.next(at) {
                Some((Unit::Char(c), to)) => {
                    let kept = matches!(to, Spot::Text(n, _) if self.keeps_in(n));
                    if !is_space(c) || kept {
                        return false;
                    }
                    at = to;
                }
                Some((Unit::Atom(n), _)) => return self.is_block_atom(n),
                Some((Unit::Br(_), _)) => return false,
                Some((Unit::Edge, _)) | None => return true,
            }
        }
    }

    // ----- steps of the user -----

    /// The place as close to a letter as it gets, so that what is typed there looks like it.
    pub fn hug(&self, at: Spot) -> Spot {
        if let Some((Unit::Char(c), Spot::Text(n, i))) = self.prev(at) {
            return Spot::Text(n, i + c.len_utf8());
        }
        match self.next(at) {
            Some((Unit::Char(c), Spot::Text(n, i))) => Spot::Text(n, i - c.len_utf8()),
            _ => at,
        }
    }

    /// The same, but rather to what is behind the place.
    pub fn hug_ahead(&self, at: Spot) -> Spot {
        match self.next(at) {
            Some((Unit::Char(c), Spot::Text(n, i))) if !is_space(c) || self.shows(Spot::Text(n, i - c.len_utf8()), Spot::Text(n, i)) => {
                Spot::Text(n, i - c.len_utf8())
            }
            Some((Unit::Char(_), _)) => {
                // Over white space that is folded away.
                let mut at = at;
                while let Some((Unit::Char(c), Spot::Text(n, i))) = self.next(at) {
                    if !is_space(c) {
                        return Spot::Text(n, i - c.len_utf8());
                    }
                    at = Spot::Text(n, i);
                }
                at
            }
            _ => at,
        }
    }

    /// An empty element of a list or a table has a line all the same.
    fn is_bare(&self, at: Spot) -> bool {
        let Spot::In(p, None) = at else { return false };
        let name = name(self.doc, p);
        self.doc.first_child(p).is_none() && (name == "li" || is_cell(name))
    }

    /// One step back: what it goes over, and where it leads. `Edge` is the way to another
    /// block.
    pub fn back(&self, from: Spot) -> Option<(Unit, Spot)> {
        let (mut at, mut crossed) = (from, false);
        loop {
            let (unit, to) = self.prev(at)?;
            match unit {
                Unit::Edge => {
                    crossed = true;
                    if self.is_bare(to) {
                        return Some((Unit::Edge, to));
                    }
                }
                Unit::Char(c) if is_space(c) && !self.shows(to, self.behind(c, to)) => {}
                Unit::Char(_) if crossed => return Some((Unit::Edge, self.hug(at))),
                Unit::Char(c) => {
                    let Spot::Text(n, i) = to else { return None };
                    let start = cluster_back(self.doc.text(n)?.get(..i + c.len_utf8())?);
                    return Some((unit, Spot::Text(n, start)));
                }
                Unit::Br(_) if crossed => return Some((Unit::Edge, to)),
                Unit::Br(n) if self.is_filler(n) => {}
                Unit::Atom(_) if crossed => return Some((Unit::Edge, at)),
                Unit::Br(_) | Unit::Atom(_) => return Some((unit, to)),
            }
            at = to;
        }
    }

    fn behind(&self, c: char, at: Spot) -> Spot {
        match at {
            Spot::Text(n, i) => Spot::Text(n, i + c.len_utf8()),
            other => other,
        }
    }

    /// One step ahead.
    pub fn ahead(&self, from: Spot) -> Option<(Unit, Spot)> {
        let (mut at, mut crossed) = (from, false);
        loop {
            let (unit, to) = self.next(at)?;
            match unit {
                Unit::Edge => {
                    crossed = true;
                    if self.is_bare(to) {
                        return Some((Unit::Edge, to));
                    }
                }
                Unit::Char(c) => {
                    let Spot::Text(n, end) = to else { return None };
                    let start = end - c.len_utf8();
                    let shown = !is_space(c) || self.shows(Spot::Text(n, start), to);
                    if shown && crossed {
                        return Some((Unit::Edge, Spot::Text(n, start)));
                    }
                    if shown {
                        let mut end = start + cluster_ahead(self.doc.text(n)?.get(start..)?);
                        // All that is folded into this one goes with it.
                        if is_space(c) && !self.keeps_in(n) {
                            end = start + self.doc.text(n)?[start..].find(|c| !is_space(c)).unwrap_or(end - start);
                        }
                        return Some((unit, Spot::Text(n, end)));
                    }
                }
                Unit::Br(_) | Unit::Atom(_) if crossed => return Some((Unit::Edge, at)),
                Unit::Br(n) if self.is_filler(n) => {}
                Unit::Br(_) | Unit::Atom(_) => return Some((unit, to)),
            }
            at = to;
        }
    }

    fn step(&self, at: Spot, back: bool) -> Option<(Unit, Spot)> {
        if back {
            self.back(at)
        } else {
            self.ahead(at)
        }
    }

    /// To the end of a word, over what is in front of that. It stays in the line, unless
    /// that has nothing more.
    pub fn word(&self, from: Spot, back: bool) -> Spot {
        let (mut at, mut inside) = (from, false);
        while let Some((unit, to)) = self.step(at, back) {
            let word = match unit {
                Unit::Char(c) => c.is_alphanumeric() || c == '_' || joins(c) || inside && matches!(c, '\'' | '\u{2019}'),
                _ if at == from => return to,
                _ => return at,
            };
            if inside && !word {
                return at;
            }
            inside |= word;
            at = to;
        }
        at
    }

    /// To the end of the line, as far as no style tells where lines are wrapped.
    pub fn line(&self, from: Spot, back: bool) -> Spot {
        let mut at = from;
        while let Some((unit, to)) = self.step(at, back) {
            if matches!(unit, Unit::Edge | Unit::Br(_) | Unit::Char('\n')) {
                break;
            }
            at = to;
        }
        at
    }

    /// The first place where the user can type, or the last one.
    pub fn outer(&self, last: bool) -> Spot {
        let at = if last { self.end() } else { self.start() };
        self.enter(at)
    }

    /// From between two blocks into one of them, and as close to a letter as it gets.
    pub fn enter(&self, mut at: Spot) -> Spot {
        if let Spot::Text(n, _) = at {
            // White space between two blocks.
            let beside = [self.doc.prev_sibling(n), self.doc.next_sibling(n)];
            let blank = self.doc.text(n).is_some_and(|t| t.chars().all(is_space)) && !self.keeps_in(n);
            if blank && beside.into_iter().flatten().any(|n| self.role(n) == Role::Block) {
                if let Some(p) = self.doc.parent(n) {
                    at = Spot::In(p, Some(n));
                }
            }
        }
        while let Spot::In(p, before) = at {
            let previous = match before {
                Some(b) => self.doc.prev_sibling(b),
                None => self.doc.last_child(p),
            };
            // A gap between two blocks often has white space in it.
            let blank = |n: &NodeId| {
                self.role(*n) == Role::Nothing || !self.keeps && self.doc.text(*n).is_some_and(|t| t.chars().all(is_space))
            };
            let next = std::iter::successors(before, |&n| self.doc.next_sibling(n)).find(|n| !blank(n));
            let previous = std::iter::successors(previous, |&n| self.doc.prev_sibling(n)).find(|n| !blank(n));
            let block = |n: &NodeId| self.role(*n) == Role::Block;
            // A filler belongs to the line that ends there.
            let is_line = previous.is_some_and(|n| !block(&n) && !self.is_block_atom(n));
            at = match (next.filter(block), previous.filter(block)) {
                (Some(n), _) if !is_line => Spot::In(n, self.doc.first_child(n)),
                (_, Some(n)) if next.is_none() => Spot::In(n, None),
                _ if next.is_none() && previous.is_some_and(|n| self.role(n) == Role::Br && self.is_filler(n)) => {
                    return Spot::In(p, previous);
                }
                _ => break,
            };
        }
        self.hug(at)
    }

    /// Whether nothing is seen in a node but perhaps the line that a filler holds open.
    pub fn is_blank(&self, node: NodeId) -> bool {
        let mut at = Spot::In(node, self.doc.first_child(node));
        let end = self.doc.parent(node).map(|p| Spot::In(p, self.doc.next_sibling(node)));
        let mut lines = 0;
        while let Some((unit, to)) = self.next(at) {
            match unit {
                Unit::Char(c) if is_space(c) && !matches!(to, Spot::Text(n, _) if self.keeps_in(n)) => {}
                Unit::Char('\n') => {}
                Unit::Char(_) | Unit::Atom(_) => {
                    // It may be behind the node.
                    return end.is_some() && node != self.host && !self.is_before_end(to, node);
                }
                Unit::Br(n) => {
                    if !self.doc.ancestors(n).any(|a| a == node) {
                        return true;
                    }
                    lines += 1;
                    if lines > 1 {
                        return false;
                    }
                }
                Unit::Edge => {
                    if Some(to) == end {
                        return true;
                    }
                }
            }
            at = to;
        }
        true
    }

    fn is_before_end(&self, at: Spot, node: NodeId) -> bool {
        match at {
            Spot::Text(n, _) => self.doc.ancestors(n).any(|a| a == node),
            Spot::In(p, _) => p == node || self.doc.ancestors(p).any(|a| a == node),
        }
    }

    /// Whether the line at a place has nothing in it, and whether a `<br>` holds it open.
    pub fn is_open(&self, mut at: Spot) -> (bool, Option<NodeId>) {
        // Behind the `<br>` is in the same line.
        if let Some((Unit::Br(n), front)) = self.prev(at) {
            if self.is_filler(n) {
                at = front;
            }
        }
        let mut before = at;
        let empty = loop {
            match self.prev(before) {
                Some((Unit::Char(c), to)) if is_space(c) && !matches!(to, Spot::Text(n, _) if self.keeps_in(n)) => before = to,
                Some((Unit::Char(c), _)) => break c == '\n',
                Some((Unit::Atom(n), _)) => break self.is_block_atom(n),
                _ => break true,
            }
        };
        let mut after = at;
        loop {
            match self.next(after) {
                Some((Unit::Char(c), to)) if is_space(c) && !matches!(to, Spot::Text(n, _) if self.keeps_in(n)) => after = to,
                Some((Unit::Char(_), _)) => return (false, None),
                Some((Unit::Atom(n), _)) => return (empty && self.is_block_atom(n), None),
                Some((Unit::Br(n), _)) => return (empty, Some(n)),
                _ => return (empty, None),
            }
        }
    }
}
