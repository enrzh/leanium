//! What is done to whole lines: headings, lists, how far they are in, and their side.

use super::edit::Editor;
use super::flow::{is_cell, is_list, Role, Spot};
use super::format::style_of;
use super::Tree;
use crate::NodeId;
use std::cmp::Ordering;

/// Lines that one command goes through at most, as each is compared with the end. More stay as
/// they are.
const LINES: usize = 5000;

/// A place that is found again when the nodes around it are others.
#[derive(Clone, Copy)]
pub(crate) enum Mark {
    Text(NodeId, usize),
    Before(NodeId),
    After(NodeId),
    Inside(NodeId),
}

impl<T: Tree> Editor<'_, T> {
    pub fn mark(&self, at: Spot) -> Mark {
        match at {
            Spot::Text(n, i) => Mark::Text(n, i),
            Spot::In(_, Some(n)) => Mark::Before(n),
            Spot::In(p, None) => self.doc().last_child(p).map_or(Mark::Inside(p), Mark::After),
        }
    }

    pub fn find(&self, mark: Mark) -> Spot {
        let doc = self.doc();
        let spot = match mark {
            Mark::Text(n, i) => Some(Spot::Text(n, i)),
            Mark::Before(n) => doc.parent(n).map(|p| Spot::In(p, Some(n))),
            Mark::After(n) => doc.parent(n).map(|p| Spot::In(p, doc.next_sibling(n))),
            Mark::Inside(p) => Some(Spot::In(p, doc.first_child(p))),
        };
        let inside = |s: &Spot| match *s {
            Spot::Text(n, _) | Spot::In(n, _) => self.flow().is_inside(n),
        };
        spot.filter(inside).map_or_else(|| self.flow().outer(true), |s| self.flow().enter(s))
    }

    fn item_of(&self, block: NodeId) -> Option<NodeId> {
        let doc = self.doc();
        let around = std::iter::once(block).chain(doc.ancestors(block)).take_while(|&n| n != self.host.node);
        let mut around = around.take_while(|&n| !is_cell(self.tag(n)));
        around.find(|&n| self.tag(n) == "li" && doc.parent(n).is_some_and(|l| is_list(self.tag(l)) && l != self.host.node))
    }

    fn beside(&self, node: NodeId, back: bool) -> Option<NodeId> {
        let doc = self.doc();
        let step = |n: NodeId| if back { doc.prev_sibling(n) } else { doc.next_sibling(n) };
        let blank = |n: NodeId| {
            self.flow().role(n) == Role::Nothing || doc.is_text(n) && doc.text(n).is_some_and(|t| t.chars().all(super::flow::is_space))
        };
        std::iter::successors(step(node), |&n| step(n)).find(|&n| !blank(n))
    }

    /// The blocks between two places. Lines that are in none get one.
    pub fn lines(&mut self, start: Spot, end: Spot) -> Vec<NodeId> {
        if self.doc().children(self.host.node).all(|n| self.flow().role(n) == Role::Nothing) {
            self.fill(Spot::In(self.host.node, None));
        }
        let last = self.mark(end);
        let mut out: Vec<NodeId> = Vec::new();
        let mut at = self.flow().enter(start);
        for _ in 0..LINES {
            let block = self.flow().block(at);
            let simple = matches!(
                self.tag(block),
                "p" | "div" | "li" | "dt" | "dd" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "address" | "center" | "pre"
            );
            let mixed = self.tag(block) != "li" && self.doc().children(block).any(|n| self.is_block(n));
            let mut own = block;
            if block == self.host.node || !simple || mixed {
                let nodes = self.line_around(at, block);
                if !nodes.is_empty() {
                    let Some(new) = self.tree.element(self.separator) else { break };
                    self.wrap(&nodes, new);
                    if let Spot::In(p, before) = at {
                        if p == block {
                            at = Spot::In(new, before.filter(|&b| self.doc().parent(b) == Some(new)));
                        }
                    }
                    own = new;
                }
            }
            if own != self.host.node && !out.contains(&own) && (simple && !mixed || own != block) {
                out.push(own);
            }
            // On to the next one.
            let next = loop {
                if let Spot::Text(n, _) = at {
                    at = Spot::Text(n, self.doc().text(n).map_or(0, str::len));
                }
                match self.flow().ahead(at) {
                    None => break false,
                    Some((_, to)) => {
                        at = to;
                        if self.flow().block(to) != own {
                            break true;
                        }
                    }
                }
            };
            let flow = self.flow();
            let order = self.doc().compare_boundaries(flow.boundary(at), flow.boundary(self.find(last)));
            if !next || !matches!(order, Some(Ordering::Less)) {
                break;
            }
        }
        out
    }

    pub fn format_block(&mut self, lines: &[NodeId], tag: &str) {
        for &b in lines {
            if self.tag(b) == "li" {
                let line = self.line_run(b);
                if let Some(new) = self.tree.element(tag) {
                    self.wrap(&line, new);
                }
            } else {
                self.rename(b, tag);
            }
        }
    }

    pub fn justify(&mut self, lines: &[NodeId], side: &str) {
        for &b in lines {
            self.tree.set_attr(b, "align", None);
            self.set_style(b, "text-align", Some(side));
        }
    }

    /// Whether all of the lines are in lists of a kind.
    pub fn all_in(&self, lines: &[NodeId], list: &str) -> bool {
        let is = |&b: &NodeId| self.item_of(b).and_then(|li| self.doc().parent(li)).is_some_and(|l| self.tag(l) == list);
        !lines.is_empty() && lines.iter().all(is)
    }

    pub fn toggle_list(&mut self, lines: &[NodeId], list: &str) {
        if self.all_in(lines, list) {
            let mut done = Vec::new();
            for &b in lines {
                if let Some(li) = self.item_of(b).filter(|li| !done.contains(li)) {
                    done.push(li);
                    self.leave_list(li);
                }
            }
            return;
        }
        for &b in lines {
            if let Some(old) = self.item_of(b).and_then(|li| self.doc().parent(li)) {
                self.rename(old, list);
                continue;
            }
            let Some(li) = self.tree.element("li") else { return };
            let before = self.beside(b, true).filter(|&n| self.tag(n) == list);
            let into = match before {
                Some(l) => l,
                None => {
                    let (Some(new), Some(up)) = (self.tree.element(list), self.doc().parent(b)) else { return };
                    self.tree.insert(up, new, Some(b));
                    new
                }
            };
            self.tree.insert(into, li, None);
            if matches!(self.tag(b), "p" | "div") {
                if let Some(side) = style_of(self.doc(), b, "text-align").map(str::to_owned) {
                    self.set_style(li, "text-align", Some(&side));
                }
                while let Some(n) = self.doc().first_child(b) {
                    if !self.tree.insert(li, n, None) {
                        break;
                    }
                }
                self.tree.detach(b);
            } else {
                self.tree.insert(li, b, None);
            }
            self.fill(Spot::In(li, None));
            if let Some(next) = self.beside(into, false).filter(|&n| self.tag(n) == list && !lines.contains(&n)) {
                while let Some(n) = self.doc().first_child(next) {
                    if !self.tree.insert(into, n, None) {
                        break;
                    }
                }
                self.tree.detach(next);
            }
        }
    }

    pub fn indent(&mut self, lines: &[NodeId]) {
        let mut made: Option<NodeId> = None;
        let mut done = Vec::new();
        for &b in lines {
            if let Some(li) = self.item_of(b) {
                let Some(list) = self.doc().parent(li).filter(|_| !done.contains(&li)) else { continue };
                done.push(li);
                let kind = self.tag(list).to_owned();
                let above = self.beside(li, true).filter(|&n| self.tag(n) == "li");
                let known = above.and_then(|a| self.doc().last_child(a)).filter(|&n| self.tag(n) == kind);
                let into = match known {
                    Some(l) => l,
                    None => {
                        let Some(new) = self.tree.element(&kind) else { return };
                        match above {
                            Some(a) => self.tree.insert(a, new, None),
                            None => self.tree.insert(list, new, Some(li)),
                        };
                        new
                    }
                };
                self.tree.insert(into, li, None);
                continue;
            }
            let before = self.beside(b, true);
            if let Some(quote) = made.filter(|_| before == made) {
                self.tree.insert(quote, b, None);
                continue;
            }
            let Some(quote) = self.tree.element("blockquote") else { return };
            self.tree.set_attr(quote, "style", Some("margin: 0 0 0 40px; border: none; padding: 0px;"));
            self.wrap(&[b], quote);
            made = Some(quote);
        }
    }

    pub fn outdent(&mut self, lines: &[NodeId]) {
        let mut done = Vec::new();
        for &b in lines {
            if let Some(li) = self.item_of(b) {
                if !done.contains(&li) {
                    done.push(li);
                    self.leave_list(li);
                }
                continue;
            }
            let doc = self.doc();
            let mut around = doc.ancestors(b).take_while(|&n| n != self.host.node);
            if let Some(quote) = around.find(|&n| self.tag(n) == "blockquote") {
                let part = self.isolate(b, quote);
                self.unwrap(part);
            }
        }
    }
}
