//! Changing what one can edit: text goes in and out, blocks are split and joined.

use super::flow::{is_cell, is_list, is_space, name, Flow, Role, Spot, Unit};
use super::{Host, Tree};
use crate::{Document, NodeId};

pub(crate) const NBSP: char = '\u{a0}';
/// What one command goes through at most. More than that stays as it is.
pub(crate) const MOST: usize = 50_000;

pub(crate) struct Editor<'t, T: Tree> {
    pub tree: &'t mut T,
    pub host: Host,
    /// White space is shown as it is.
    pub keeps: bool,
    /// What a new block is, next to text that is in none.
    pub separator: &'static str,
}

pub(crate) fn units(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// Whether Enter splits a block of this name in two.
fn splits(name: &str) -> bool {
    matches!(name, "p" | "div" | "li" | "dt" | "dd" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "address" | "center")
}

fn is_heading(name: &str) -> bool {
    matches!(name, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
}

impl<T: Tree> Editor<'_, T> {
    pub fn doc(&self) -> &Document {
        self.tree.doc()
    }

    pub fn flow(&self) -> Flow<'_> {
        Flow { doc: self.tree.doc(), host: self.host.node, keeps: self.keeps }
    }

    pub fn tag(&self, node: NodeId) -> &str {
        name(self.doc(), node)
    }

    pub fn is_block(&self, node: NodeId) -> bool {
        self.flow().role(node) == Role::Block
    }

    fn len(&self, text: NodeId) -> usize {
        self.doc().text(text).map_or(0, str::len)
    }

    /// Changes a part of a text, given in bytes.
    fn splice(&mut self, node: NodeId, from: usize, to: usize, new: &str) -> bool {
        let Some(text) = self.doc().text(node) else { return false };
        let (Some(front), Some(old)) = (text.get(..from), text.get(from..to)) else { return false };
        if old == new {
            return true;
        }
        let (at, count) = (units(front), units(old));
        self.tree.replace(node, at, count, new)
    }

    /// In front of a node.
    fn front(&self, node: NodeId) -> Spot {
        Spot::In(self.doc().parent(node).unwrap_or(self.host.node), Some(node))
    }

    /// Behind a node.
    fn behind(&self, node: NodeId) -> Spot {
        Spot::In(self.doc().parent(node).unwrap_or(self.host.node), self.doc().next_sibling(node))
    }

    /// Puts nodes at a place between nodes, and says where they end.
    fn put(&mut self, at: Spot, nodes: &[NodeId]) -> Spot {
        let Spot::In(parent, before) = at else { return at };
        for &n in nodes {
            self.tree.insert(parent, n, before);
        }
        at
    }

    /// Splits a text at a place in it, if it has something on both sides. The result is a
    /// place between two nodes.
    fn split_text(&mut self, at: Spot) -> Spot {
        let Spot::Text(n, i) = at else { return at };
        if i == 0 {
            return self.front(n);
        }
        let len = self.len(n);
        if i >= len {
            return self.behind(n);
        }
        let Some(rest) = self.doc().text(n).and_then(|t| t.get(i..)).map(str::to_owned) else { return self.front(n) };
        let Some(new) = self.tree.text(&rest) else { return self.front(n) };
        self.splice(n, i, len, "");
        let Spot::In(parent, before) = self.behind(n) else { return at };
        self.tree.insert(parent, new, before);
        Spot::In(parent, Some(new))
    }

    /// Splits all that is around a place up to `top`, so that it is directly in that. With
    /// `open`, there is a copy of what was around it behind it even if that is empty, but
    /// not of a link.
    pub fn split_to(&mut self, at: Spot, top: NodeId, open: bool) -> Spot {
        let mut at = self.split_text(at);
        while let Spot::In(p, before) = at {
            if p == top || p == self.host.node {
                break;
            }
            let Some(up) = self.doc().parent(p) else { break };
            at = match before {
                None if !open || self.tag(p) == "a" => Spot::In(up, self.doc().next_sibling(p)),
                Some(b) if !open && self.doc().first_child(p) == Some(b) => Spot::In(up, Some(p)),
                _ => {
                    let Some(copy) = self.tree.copy(p) else { return Spot::In(up, self.doc().next_sibling(p)) };
                    self.tree.set_attr(copy, "id", None);
                    let next = self.doc().next_sibling(p);
                    self.tree.insert(up, copy, next);
                    let rest = self.run_from(before);
                    for n in rest {
                        self.tree.insert(copy, n, None);
                    }
                    Spot::In(up, Some(copy))
                }
            };
        }
        at
    }

    /// A node and all siblings behind it.
    fn run_from(&self, first: Option<NodeId>) -> Vec<NodeId> {
        std::iter::successors(first, |&n| self.doc().next_sibling(n)).collect()
    }

    /// Splits `around` so that `node` is alone in it, and returns the part with that.
    pub fn isolate(&mut self, node: NodeId, around: NodeId) -> NodeId {
        let Some(up) = self.doc().parent(around) else { return around };
        let start = self.front(node);
        self.split_to(start, up, false);
        let end = self.behind(node);
        self.split_to(end, up, false);
        let doc = self.doc();
        doc.ancestors(node).find(|&n| doc.parent(n) == Some(up)).unwrap_or(around)
    }

    /// Takes an element away, and leaves what is in it.
    pub fn unwrap(&mut self, el: NodeId) {
        let Some(up) = self.doc().parent(el) else { return };
        for n in self.run_from(self.doc().first_child(el)) {
            self.tree.insert(up, n, Some(el));
        }
        self.tree.detach(el);
    }

    pub fn wrap(&mut self, nodes: &[NodeId], el: NodeId) {
        let Some(&first) = nodes.first() else { return };
        let at = self.front(first);
        self.put(at, &[el]);
        for &n in nodes {
            self.tree.insert(el, n, None);
        }
    }

    /// Makes an element another one, with the same attributes.
    pub fn rename(&mut self, el: NodeId, tag: &str) -> NodeId {
        if self.tag(el) == tag {
            return el;
        }
        let Some(new) = self.tree.element(tag) else { return el };
        let doc = self.doc();
        let own = |a: crate::AttrRef<'_>| {
            (a.namespace == crate::Namespace::None).then(|| (doc.atom_str(a.name).to_owned(), a.value.to_owned()))
        };
        let attrs: Vec<_> = doc.attrs(el).filter_map(own).collect();
        for (name, value) in attrs {
            self.tree.set_attr(new, &name, Some(&value));
        }
        let at = self.front(el);
        self.put(at, &[new]);
        for n in self.run_from(self.doc().first_child(el)) {
            self.tree.insert(new, n, None);
        }
        self.tree.detach(el);
        new
    }

    /// Takes out empty elements from a place on upwards; blocks as well with `blocks`.
    /// Returns where they were.
    fn prune(&mut self, mut at: Spot, blocks: bool) -> Spot {
        while let Spot::In(p, None) = at {
            let name = self.tag(p);
            let part = is_cell(name) || matches!(name, "tr" | "tbody" | "thead" | "tfoot" | "table");
            let block = self.is_block(p);
            if p == self.host.node || self.doc().first_child(p).is_some() || part || block && !blocks {
                break;
            }
            let up = self.front(p);
            let next = self.doc().next_sibling(p);
            self.tree.detach(p);
            let Spot::In(up, _) = up else { break };
            at = Spot::In(up, next);
        }
        at
    }

    /// Removes a node, but keeps the cells of a table that is not removed as a whole.
    fn erase(&mut self, node: NodeId) {
        let name = self.tag(node);
        if is_cell(name) {
            for n in self.run_from(self.doc().first_child(node)) {
                self.tree.detach(n);
            }
            if let Some(br) = self.tree.element("br") {
                self.tree.insert(node, br, None);
            }
        } else if matches!(name, "tr" | "tbody" | "thead" | "tfoot") {
            for n in self.run_from(self.doc().first_child(node)) {
                self.erase(n);
            }
        } else {
            self.tree.detach(node);
        }
    }

    // ----- deleting -----

    /// Takes out what is between two places, of which `start` is the first one, and joins
    /// the blocks there. With `open`, an element that gets empty at the start stays, as
    /// something will be put there.
    pub fn delete(&mut self, start: Spot, end: Spot, open: bool) -> Spot {
        let spaces = self.spaces(start, end);
        let flow = self.flow();
        let (first, last) = (flow.block(start), flow.block(end));
        let doc = flow.doc;
        let nested = doc.ancestors(first).any(|n| n == last) || doc.ancestors(last).any(|n| n == first);
        let blank = first != last && !nested && first != self.host.node && flow.is_blank(first);
        let table = |n: NodeId| {
            let all = std::iter::once(n).chain(doc.ancestors(n)).take_while(|&n| n != self.host.node);
            all.into_iter().find(|&n| is_cell(name(doc, n)))
        };
        let joins = first != last && table(first) == table(last);

        let (mut at, end) = self.cut(start, end);
        if joins && blank && self.doc().parent(first).is_some() {
            // Nothing is lost with the empty one, and the other keeps what it is.
            for n in self.run_from(self.doc().first_child(first)) {
                self.tree.detach(n);
            }
            self.prune(Spot::In(first, None), true);
            at = self.flow().hug(end);
        } else if joins {
            self.join(first, last, at, end);
        }
        if let Spot::Text(n, _) = at {
            if self.len(n) == 0 && !open {
                let next = self.doc().next_sibling(n);
                let up = self.front(n);
                self.tree.detach(n);
                if let Spot::In(up, _) = up {
                    at = self.prune(Spot::In(up, next), false);
                }
            }
        } else if !open {
            at = self.prune(at, false);
        }
        at = self.tidy(at, spaces);
        if !open {
            self.fill(at);
            at = self.flow().enter(at);
        }
        at
    }

    /// Whether there is white space that one sees in front of `start` and behind `end`.
    fn spaces(&self, start: Spot, end: Spot) -> (bool, bool) {
        let flow = self.flow();
        let before = matches!(flow.prev(start), Some((Unit::Char(' '), to)) if flow.shows(to, start));
        let behind = matches!(flow.next(end), Some((Unit::Char(' '), to)) if flow.shows(end, to));
        (before, behind)
    }

    /// Takes out all between two places, and says where they are then.
    fn cut(&mut self, start: Spot, end: Spot) -> (Spot, Spot) {
        if let (Spot::Text(a, i), Spot::Text(b, j)) = (start, end) {
            if a == b {
                self.splice(a, i, j.max(i), "");
                return (start, start);
            }
        }
        let doc = self.doc();
        let of = |at: Spot| match at {
            Spot::Text(n, _) | Spot::In(n, _) => n,
        };
        let path = |n: NodeId| -> Vec<NodeId> { std::iter::once(n).chain(doc.ancestors(n)).collect() };
        let (ours, theirs) = (path(of(start)), path(of(end)));
        let Some(&common) = ours.iter().find(|n| theirs.contains(n)) else { return (start, start) };
        // What is in front of the start stays.
        let kept = match start {
            Spot::In(_, Some(b)) => doc.prev_sibling(b),
            Spot::In(p, None) => doc.last_child(p),
            Spot::Text(..) => None,
        };
        // From the start up to the common parent, all that is behind it.
        let mut gone = Vec::new();
        let (mut n, mut next) = match start {
            Spot::Text(n, _) => (n, None),
            Spot::In(p, before) => (p, before),
        };
        let mut rest: Option<NodeId> = None;
        let mut reached = n == common;
        if !reached {
            gone.extend(self.run_from(next.take()));
        } else {
            rest = next;
        }
        while !reached {
            let sibling = self.doc().next_sibling(n);
            let Some(up) = self.doc().parent(n) else { break };
            n = up;
            if n == common {
                rest = sibling;
                reached = true;
            } else {
                gone.extend(self.run_from(sibling));
            }
        }
        // The same from the end, all that is in front of it.
        let (mut n, mut until) = match end {
            Spot::Text(n, _) => (n, None),
            Spot::In(p, before) => (p, before),
        };
        if n != common {
            if matches!(end, Spot::In(..)) {
                let doc = self.doc();
                gone.extend(doc.children(n).take_while(|c| Some(*c) != until));
            }
            while let Some(up) = self.doc().parent(n) {
                until = Some(n);
                if up == common {
                    break;
                }
                let doc = self.doc();
                gone.extend(doc.children(up).take_while(|c| *c != n));
                n = up;
            }
        }
        // And what is between the two.
        let between: Vec<_> = self.run_from(rest).into_iter().take_while(|n| Some(*n) != until).collect();
        gone.extend(between);

        if let Spot::Text(n, i) = start {
            let len = self.len(n);
            self.splice(n, i, len, "");
        }
        let mut end = end;
        if let Spot::Text(n, i) = end {
            self.splice(n, 0, i, "");
            end = Spot::Text(n, 0);
            if self.len(n) == 0 {
                end = self.behind(n);
                gone.push(n);
            }
        }
        for n in gone {
            self.erase(n);
        }
        if let Spot::In(p, None) = end {
            if !ours.contains(&p) {
                end = self.prune(end, false);
            }
        }
        let start = match start {
            Spot::In(p, _) => {
                let doc = self.doc();
                Spot::In(p, kept.map_or_else(|| doc.first_child(p), |k| doc.next_sibling(k)))
            }
            text => text,
        };
        (start, end)
    }

    /// Moves the rest of the line at `end`, in the block `last`, to `at` in `first`.
    fn join(&mut self, first: NodeId, last: NodeId, at: Spot, end: Spot) {
        let child = |doc: &Document, node: NodeId, of: NodeId| {
            std::iter::once(node).chain(doc.ancestors(node)).find(|&n| doc.parent(n) == Some(of))
        };
        let doc = self.doc();
        let begin = match end {
            Spot::Text(n, _) => child(doc, n, last),
            Spot::In(p, before) if p == last => before,
            Spot::In(p, _) => child(doc, p, last),
        };
        let all = self.tag(first) == "li" && self.tag(last) == "li" && !doc.ancestors(last).any(|n| n == first);
        let run: Vec<NodeId> =
            self.run_from(begin).into_iter().take_while(|&n| n != first && (all || !self.is_block(n) && !self.flow().is_block_atom(n))).collect();
        // All of it, or one of the blocks in it holds the start.
        let run: Vec<NodeId> = run.into_iter().filter(|&n| !self.doc().ancestors(first).any(|a| a == n)).collect();
        // Nor is the `<br>` of an empty line of any use here.
        let lone = {
            let mut shown = run.iter().filter(|&&n| !self.is_nothing(n));
            let one = shown.next().copied().filter(|&n| self.flow().role(n) == Role::Br && self.flow().is_filler(n));
            one.filter(|_| shown.next().is_none())
        };
        if let Some(br) = lone {
            self.tree.detach(br);
        }
        let run: Vec<NodeId> = run.into_iter().filter(|&n| Some(n) != lone).collect();
        let doc = self.doc();
        let place = match at {
            Spot::Text(n, _) => child(doc, n, first).and_then(|n| doc.next_sibling(n)),
            Spot::In(p, before) if p == first => before,
            Spot::In(p, _) => child(doc, p, first).and_then(|n| doc.next_sibling(n)),
        };
        let shown = run.iter().any(|&n| !self.is_nothing(n));
        if shown {
            if let (_, Some(br)) = self.flow().is_open(at) {
                if self.flow().is_filler(br) && place != Some(br) {
                    self.tree.detach(br);
                }
            }
        }
        for n in run {
            if Some(n) != place {
                self.tree.insert(first, n, place);
            }
        }
        // What is left of the other block has nothing in it, or other blocks.
        let blank = |n: &NodeId| self.is_nothing(*n);
        if last != self.host.node && self.doc().children(last).all(|n| blank(&n)) {
            for n in self.run_from(self.doc().first_child(last)) {
                self.tree.detach(n);
            }
            self.prune(Spot::In(last, None), true);
        }
    }

    /// White space, a comment and the like.
    fn is_nothing(&self, node: NodeId) -> bool {
        match self.flow().role(node) {
            Role::Text => !self.keeps && self.doc().text(node).is_some_and(|t| t.chars().all(is_space)),
            Role::Nothing => true,
            _ => false,
        }
    }

    /// White space that was seen next to a place stays that way. Returns where the place is then.
    fn tidy(&mut self, mut at: Spot, spaces: (bool, bool)) -> Spot {
        if self.keeps {
            return at;
        }
        let nbsp = NBSP.to_string();
        for (seen, ahead) in [(spaces.0, false), (spaces.1, true)] {
            if !seen {
                continue;
            }
            let flow = self.flow();
            let found = if ahead { flow.next(at) } else { flow.prev(at) };
            let Some((Unit::Char(' '), Spot::Text(n, i))) = found else { continue };
            let (from, to) = if ahead { (i.saturating_sub(1), i) } else { (i, i + 1) };
            if !flow.shows(Spot::Text(n, from), Spot::Text(n, to)) {
                let done = self.splice(n, from, to, &nbsp);
                // The new one has more bytes.
                if let Spot::Text(own, end) = &mut at {
                    if done && *own == n && *end >= to {
                        *end += nbsp.len() - (to - from);
                    }
                }
            }
        }
        at
    }

    /// An empty line gets a `<br>`, as nobody would see it.
    pub fn fill(&mut self, at: Spot) {
        if self.flow().is_open(at) != (true, None) {
            return;
        }
        let name = self.tag(self.host.node);
        if self.flow().block(at) == self.host.node && !super::flow::is_block_name(name) {
            return;
        }
        if let Spot::In(p, before) = at {
            // Between two blocks there is no line.
            let last = before.map_or_else(|| self.doc().last_child(p), |b| self.doc().prev_sibling(b));
            let gap = |n: Option<NodeId>| n.is_none_or(|n| self.is_block(n) || self.is_nothing(n));
            let first = last.is_none() && self.tag(p) == "li";
            let doc = self.doc();
            if !first && gap(last) && gap(before) && doc.children(p).any(|n| !self.is_nothing(n)) {
                return;
            }
        }
        let at = self.split_text(at);
        if let Some(br) = self.tree.element("br") {
            self.put(at, &[br]);
        }
    }

    // ----- typing -----

    /// Puts text at a place, in one line, and returns where it ends.
    pub fn insert_text(&mut self, at: Spot, text: &str) -> Spot {
        let at = match at {
            // This one was left for it, for the elements around it.
            Spot::Text(n, 0) if self.len(n) == 0 => at,
            at => self.flow().enter(at),
        };
        if text.is_empty() {
            return at;
        }
        let (empty, filler) = self.flow().is_open(at);
        let filler = filler.filter(|&br| empty && self.flow().is_filler(br));
        let (node, i) = match at {
            Spot::Text(n, i) => (n, i),
            Spot::In(..) => {
                let Some(new) = self.tree.text("") else { return at };
                self.put(at, &[new]);
                (new, 0)
            }
        };
        let own = self.doc().text(node).unwrap_or("").to_owned();
        let (Some(front), Some(back)) = (own.get(..i), own.get(i..)) else { return at };
        let (mut from, mut to) = (i, i);
        let mut new = String::with_capacity(text.len() + 2);
        if self.keeps {
            new.push_str(text);
        } else {
            let mut before = match front.chars().next_back() {
                Some(c) => Some(c),
                None => match self.flow().prev(Spot::Text(node, 0)) {
                    Some((Unit::Char(c), _)) => Some(c),
                    Some((Unit::Atom(_), _)) => Some('x'),
                    _ => None,
                },
            };
            // One that only had to be seen at the end of the line is a space again.
            let starts = !text.starts_with(|c: char| is_space(c) || c == NBSP);
            if before == Some(NBSP) && starts {
                let ahead = front.strip_suffix(NBSP).and_then(|f| f.chars().next_back());
                if ahead.is_some_and(|c| !is_space(c)) {
                    from -= NBSP.len_utf8();
                    new.push(' ');
                    before = Some(' ');
                }
            }
            for c in text.chars() {
                let c = if is_space(c) { ' ' } else { c };
                let c = if c == ' ' && before.is_none_or(|b| is_space(b)) { NBSP } else { c };
                new.push(c);
                before = Some(c);
            }
            let next = match back.chars().next() {
                Some(c) => Some(c),
                None => match self.flow().next(Spot::Text(node, own.len())) {
                    Some((Unit::Char(c), _)) => Some(c),
                    Some((Unit::Atom(_), _)) => Some('x'),
                    _ => None,
                },
            };
            // White space at the end is folded away.
            if new.ends_with(' ') && next.is_none_or(is_space) {
                new.pop();
                new.push(NBSP);
            }
            // So is what comes next, or it no longer needs to be a special one.
            let more = back.strip_prefix(NBSP).and_then(|b| b.chars().next());
            if back.starts_with(NBSP) && more.is_some_and(|c| !is_space(c)) && !new.ends_with([' ', NBSP]) {
                to += NBSP.len_utf8();
            }
        }
        let end = from + new.len();
        if to > i {
            new.push(' ');
        }
        self.splice(node, from, to, &new);
        if let Some(br) = filler {
            self.tree.detach(br);
        }
        Spot::Text(node, end)
    }

    /// Shift+Enter: a new line in the same block.
    pub fn insert_break(&mut self, at: Spot) -> Spot {
        let at = self.flow().enter(at);
        let spaces = self.spaces(at, at);
        let at = self.split_text(at);
        let Some(br) = self.tree.element("br") else { return at };
        self.put(at, &[br]);
        let front = self.front(br);
        self.tidy(front, (spaces.0, false));
        let at = self.behind(br);
        let at = self.tidy(at, (false, spaces.1));
        if self.flow().is_filler(br) {
            // The last one of a block opens no line.
            if let Some(filler) = self.tree.element("br") {
                self.put(at, &[filler]);
                return self.front(filler);
            }
        }
        self.flow().hug_ahead(at)
    }

    /// Enter: a new block.
    pub fn insert_paragraph(&mut self, at: Spot) -> Spot {
        if self.host.plain || !super::flow::is_block_name(self.tag(self.host.node)) {
            return self.insert_break(at);
        }
        let at = self.flow().enter(at);
        let mut block = self.flow().block(at);
        if matches!(self.tag(block), "pre" | "listing" | "xmp") {
            return self.insert_break(at);
        }
        if self.tag(block) == "p" && self.host.node == block {
            return self.insert_break(at);
        }
        if self.tag(block) == "li" && block != self.host.node && self.flow().is_blank(block) {
            return self.leave_list(block);
        }
        if block == self.host.node || !splits(self.tag(block)) {
            // The text is in no block of its own yet.
            let (empty, _) = self.flow().is_open(at);
            if !empty && self.separator != "p" {
                let spaces = self.spaces(at, at);
                let place = self.split_to(at, block, true);
                let Spot::In(_, before) = place else { return at };
                let run = self.line_from(before);
                let Some(new) = self.tree.element(self.separator) else { return at };
                self.put(place, &[new]);
                for n in run {
                    self.tree.insert(new, n, None);
                }
                let start = self.inmost(new);
                let start = self.tidy(start, (false, spaces.1));
                self.fill(start);
                // The line in front may have nothing in it.
                let front = self.front(new);
                let front = self.tidy(front, (spaces.0, false));
                let open = match self.flow().prev(front) {
                    None | Some((Unit::Edge, _)) => self.tree.element(self.separator),
                    Some((Unit::Br(_), _)) => self.tree.element("br"),
                    _ => None,
                };
                if let Some(open) = open {
                    self.put(front, &[open]);
                    if self.is_block(open) {
                        self.fill(Spot::In(open, None));
                    }
                }
                return self.flow().hug_ahead(self.inmost(new));
            }
            let nodes = self.line_around(at, block);
            let Some(new) = self.tree.element(self.separator) else { return at };
            if nodes.is_empty() {
                let place = self.split_to(at, block, false);
                self.put(place, &[new]);
                let inside = Spot::In(new, None);
                self.fill(inside);
                return self.split_block(Spot::In(new, self.doc().first_child(new)), new);
            }
            self.wrap(&nodes, new);
            let at = match at {
                Spot::In(p, before) if p == block => Spot::In(new, before),
                at => at,
            };
            block = new;
            return self.split_block(at, block);
        }
        self.split_block(at, block)
    }

    /// Splits a block, and returns the start of the second one.
    fn split_block(&mut self, at: Spot, block: NodeId) -> Spot {
        let Some(up) = self.doc().parent(block) else { return at };
        let blank = self.flow().is_blank(block);
        let at = if blank { Spot::In(block, None) } else { at };
        let spaces = self.spaces(at, at);
        let at = self.split_to(at, up, true);
        let Spot::In(_, Some(mut new)) = at else { return at };
        if is_heading(self.tag(new)) && self.flow().is_blank(new) {
            let tag = self.separator;
            new = self.rename(new, tag);
        }
        if let Some(old) = self.doc().prev_sibling(new) {
            let end = self.last_in(old);
            let end = self.tidy(end, (spaces.0, false));
            self.fill(end);
        }
        let start = self.inmost(new);
        let start = self.tidy(start, (false, spaces.1));
        self.fill(start);
        self.flow().hug_ahead(self.inmost(new))
    }

    /// The end of a node, inside of the inline elements there.
    fn last_in(&self, node: NodeId) -> Spot {
        let mut p = node;
        while let Some(n) = self.doc().last_child(p).filter(|&n| self.flow().role(n) == Role::Inline) {
            p = n;
        }
        self.flow().hug(Spot::In(p, None))
    }

    /// The start of a node, inside of the elements there.
    fn inmost(&self, node: NodeId) -> Spot {
        let mut p = node;
        while let Some(n) = self.doc().first_child(p).filter(|&n| matches!(self.flow().role(n), Role::Inline | Role::Block)) {
            p = n;
        }
        Spot::In(p, self.doc().first_child(p))
    }

    /// Siblings from one on until the line ends that they are in.
    fn line_from(&self, first: Option<NodeId>) -> Vec<NodeId> {
        let mut out = Vec::new();
        for n in std::iter::successors(first, |&n| self.doc().next_sibling(n)) {
            if self.is_block(n) || self.flow().is_block_atom(n) {
                break;
            }
            out.push(n);
            if self.flow().role(n) == Role::Br {
                break;
            }
        }
        while out.last().is_some_and(|&n| self.is_nothing(n)) {
            out.pop();
        }
        out
    }

    /// The children of `block` that make up the line at a place in it.
    pub fn line_around(&self, at: Spot, block: NodeId) -> Vec<NodeId> {
        let doc = self.doc();
        let child = match at {
            Spot::In(p, before) if p == block => before.or(doc.last_child(block)),
            Spot::In(n, _) | Spot::Text(n, _) => {
                std::iter::once(n).chain(doc.ancestors(n)).find(|&n| doc.parent(n) == Some(block))
            }
        };
        let ends = |n: NodeId| self.is_block(n) || self.flow().is_block_atom(n);
        let Some(mut first) = child else { return Vec::new() };
        if ends(first) {
            // Behind the last one of a line, perhaps.
            match doc.prev_sibling(first).filter(|&n| !ends(n) && self.flow().role(n) != Role::Br && !self.is_nothing(n)) {
                Some(n) => first = n,
                None => return Vec::new(),
            }
        }
        while let Some(n) = doc.prev_sibling(first).filter(|&n| !ends(n) && self.flow().role(n) != Role::Br) {
            first = n;
        }
        while self.is_nothing(first) {
            match doc.next_sibling(first).filter(|&n| !ends(n)) {
                Some(n) => first = n,
                None => return Vec::new(),
            }
        }
        self.line_from(Some(first))
    }

    // ----- lists -----

    /// Takes an item out of its list: one level up, or to a block of its own. Returns the
    /// start of it.
    pub fn leave_list(&mut self, li: NodeId) -> Spot {
        let at = Spot::In(li, self.doc().first_child(li));
        let Some(list) = self.doc().parent(li).filter(|&l| is_list(self.tag(l)) && l != self.host.node) else { return at };
        let Some(up) = self.doc().parent(list) else { return at };
        // Items that follow stay below this one if it only moves up.
        let nested = self.tag(up) == "li" && up != self.host.node;
        if nested || is_list(self.tag(up)) {
            let after = self.run_from(self.doc().next_sibling(li));
            if after.iter().any(|&n| !self.is_nothing(n)) {
                if let Some(below) = self.tree.copy(list) {
                    self.tree.set_attr(below, "id", None);
                    self.tree.insert(li, below, None);
                    for n in after {
                        self.tree.insert(below, n, None);
                    }
                }
            }
            let place = self.behind(if nested { up } else { list });
            self.put(place, &[li]);
            if self.doc().children(list).all(|n| self.is_nothing(n)) {
                self.tree.detach(list);
                if nested {
                    let end = Spot::In(up, None);
                    self.fill(end);
                }
            }
            return self.start_in(li);
        }
        let list = self.isolate(li, list);
        let loose = self.doc().children(li).any(|n| !self.is_block(n) && !self.is_nothing(n));
        let place = self.front(list);
        let start = if loose || self.doc().first_child(li).is_none() {
            let line = self.line_run(li);
            let Some(new) = self.tree.element(self.separator) else { return at };
            self.put(place, &[new]);
            for n in line {
                self.tree.insert(new, n, None);
            }
            let end = Spot::In(new, None);
            self.fill(end);
            new
        } else {
            self.doc().first_child(li).unwrap_or(li)
        };
        for n in self.run_from(self.doc().first_child(li)) {
            self.put(place, &[n]);
        }
        self.tree.detach(list);
        self.start_in(start)
    }

    /// All in front of the first block in a node.
    pub fn line_run(&self, node: NodeId) -> Vec<NodeId> {
        self.run_from(self.doc().first_child(node)).into_iter().take_while(|&n| !self.is_block(n)).collect()
    }

    pub fn start_in(&self, node: NodeId) -> Spot {
        self.flow().hug_ahead(self.inmost(node))
    }

    // ----- markup -----

    /// Puts nodes at a place, and returns where they end.
    pub fn insert_nodes(&mut self, at: Spot, mut nodes: Vec<NodeId>) -> Spot {
        let at = self.flow().enter(at);
        nodes.retain(|&n| !matches!(self.flow().role(n), Role::Nothing));
        let simple = |e: &Self, n: NodeId| {
            matches!(e.tag(n), "p" | "div") && e.doc().children(n).all(|c| !e.has_block(c))
        };
        // White space between blocks is none.
        if nodes.iter().any(|&n| self.has_block(n)) {
            nodes.retain(|&n| !self.is_nothing(n));
        }
        if nodes.is_empty() {
            return at;
        }
        if nodes.len() == 1 && simple(self, nodes[0]) {
            nodes = self.run_from(self.doc().first_child(nodes[0]));
        }
        let Some(&last) = nodes.last() else { return at };
        let filler = self.flow().is_open(at).1.filter(|&br| self.flow().is_filler(br));
        if !nodes.iter().any(|&n| self.has_block(n)) {
            let place = self.split_text(at);
            let whole = self.flow().role(last) == Role::Br;
            self.put(place, &nodes);
            if let Some(br) = filler {
                if whole {
                    return self.front(br);
                }
                self.tree.detach(br);
            }
            let end = self.behind(last);
            self.fill(end);
            return self.end_of(last);
        }
        let block = self.flow().block(at);
        let in_item = self.tag(block) == "li" && block != self.host.node;
        // Items go between items.
        if in_item && nodes.len() == 1 && is_list(self.tag(nodes[0])) {
            nodes = self.doc().children(nodes[0]).filter(|&n| self.tag(n) == "li").collect();
        }
        let own_items = in_item && !nodes.is_empty() && nodes.iter().all(|&n| self.tag(n) == "li");
        let Some(&last) = nodes.last() else { return at };
        let free = block != self.host.node && splits(self.tag(block)) && (!in_item || own_items);
        let empty = self.flow().is_open(at).0;
        // The place may be in front of the filler, which has done its work.
        let mut at = at;
        if let Some(br) = filler {
            if at == self.front(br) {
                at = self.behind(br);
            }
            self.tree.detach(br);
        }
        let next = self.doc().next_sibling(block);
        let place = if free {
            if empty && self.flow().is_blank(block) {
                let place = self.front(block);
                self.put(place, &nodes);
                self.tree.detach(block);
                return self.end_of(last);
            }
            let Some(up) = self.doc().parent(block) else { return at };
            self.split_to(at, up, false)
        } else {
            self.split_to(at, block, false)
        };
        // The second half of the block, if there is any.
        let rest = match place {
            Spot::In(_, rest) if free && rest != next => rest,
            _ => None,
        };
        self.put(place, &nodes);
        // The ends go on in the lines that are there.
        let Some(&first) = nodes.first() else { return at };
        let mut end = self.end_of(last);
        let mergeable = |e: &Self, n: NodeId| simple(e, n) || own_items;
        if free && nodes.len() > 1 && mergeable(self, first) {
            if let Some(before) = self.doc().prev_sibling(first).filter(|&n| n == block) {
                let (a, b) = (self.last_in(before), Spot::In(first, self.doc().first_child(first)));
                if !self.flow().is_blank(before) {
                    self.join(before, first, a, b);
                }
            }
        }
        if free && mergeable(self, last) {
            if let Some(after) = rest {
                if !self.flow().is_blank(after) {
                    let b = Spot::In(after, self.doc().first_child(after));
                    self.join(last, after, end, b);
                }
            }
        }
        if !self.flow().is_inside(self.node_of(end)) {
            end = self.flow().outer(true);
        }
        end
    }

    fn node_of(&self, at: Spot) -> NodeId {
        match at {
            Spot::Text(n, _) | Spot::In(n, _) => n,
        }
    }

    /// The last place in a node, or behind it if it is there as a whole.
    fn end_of(&self, node: NodeId) -> Spot {
        let mut n = node;
        loop {
            match self.flow().role(n) {
                Role::Text => return Spot::Text(n, self.len(n)),
                Role::Inline | Role::Block => match self.doc().last_child(n) {
                    Some(c) => n = c,
                    None => return Spot::In(n, None),
                },
                _ => return self.behind(n),
            }
        }
    }

    fn has_block(&self, node: NodeId) -> bool {
        let is = |n: NodeId| self.is_block(n) || self.flow().is_block_atom(n);
        is(node) || self.flow().role(node) == Role::Inline && self.doc().descendants(node).take(MOST).any(is)
    }
}
