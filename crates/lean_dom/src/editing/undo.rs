//! What has been changed, so that it can be taken back: a list of steps for each host. The
//! nodes in it stay the same ones, so what a page knows about them stays true.

use super::Tree;
use crate::{Boundary, Document, NodeId};
use std::collections::{HashSet, VecDeque};

/// Commands that can be taken back, for one host.
const ENTRIES: usize = 200;
/// Bytes that they take together, about. The last one stays in any case.
const BYTES: usize = 16 << 20;
const HOSTS: usize = 8;

#[derive(Debug)]
enum Op {
    Insert { parent: NodeId, child: NodeId, before: Option<NodeId> },
    /// `size` is for all that goes with it, as only this keeps it. 0 if it is only moved.
    Remove { parent: NodeId, child: NodeId, before: Option<NodeId>, size: usize },
    /// `old` was at a place in UTF-16 units, and now it is `new`.
    Text { node: NodeId, at: usize, old: String, new: String },
    Attr { node: NodeId, name: String, old: Option<String>, new: Option<String> },
}

impl Op {
    fn bytes(&self) -> usize {
        64 + match self {
            Op::Insert { .. } => 0,
            Op::Remove { size, .. } => *size,
            Op::Text { old, new, .. } => old.len() + new.len(),
            Op::Attr { name, old, new, .. } => name.len() + [old, new].into_iter().flatten().map(String::len).sum::<usize>(),
        }
    }
}

/// The bytes of a node with all in it, about.
fn size_of(doc: &Document, node: NodeId) -> usize {
    let own = |n: NodeId| 64 + doc.text(n).map_or(0, str::len) + doc.attrs(n).map(|a| 16 + a.value.len()).sum::<usize>();
    std::iter::once(node).chain(doc.descendants(node)).map(own).fold(0, usize::saturating_add)
}

/// Writes down what is done to a tree.
pub(crate) struct Logged<'t, T: Tree> {
    pub tree: &'t mut T,
    ops: Vec<Op>,
    /// Something that was taken from its place could not go where it should.
    lost: bool,
}

impl<'t, T: Tree> Logged<'t, T> {
    pub fn new(tree: &'t mut T) -> Self {
        Logged { tree, ops: Vec::new(), lost: false }
    }

    /// If something is lost, all is made as it was before. Returns whether that was so.
    pub fn restore_lost(&mut self) -> bool {
        if self.lost {
            let ops = std::mem::take(&mut self.ops);
            all_or_none(self.tree, ops.iter().rev(), true);
        }
        std::mem::take(&mut self.lost)
    }

    pub fn has_changed(&self) -> bool {
        !self.ops.is_empty()
    }

    fn take(&mut self, child: NodeId, moves: bool) -> bool {
        let Some(parent) = self.doc().parent(child) else { return true };
        let before = self.doc().next_sibling(child);
        let size = if moves { 0 } else { size_of(self.doc(), child) };
        let done = self.tree.detach(child);
        if done {
            self.ops.push(Op::Remove { parent, child, before, size });
        }
        done
    }
}

impl<T: Tree> Tree for Logged<'_, T> {
    fn doc(&self) -> &Document {
        self.tree.doc()
    }

    fn insert(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) -> bool {
        if before == Some(child) {
            return true;
        }
        let moves = self.doc().parent(child).is_some();
        if moves && !self.take(child, true) {
            return false;
        }
        let done = self.tree.insert(parent, child, before);
        self.lost |= moves && !done;
        if done {
            self.ops.push(Op::Insert { parent, child, before });
        }
        done
    }

    fn detach(&mut self, child: NodeId) -> bool {
        self.take(child, false)
    }

    fn replace(&mut self, node: NodeId, at: usize, count: usize, text: &str) -> bool {
        let Ok(old) = self.doc().substring_data(node, at, count) else { return false };
        let done = self.tree.replace(node, at, count, text);
        if done {
            self.ops.push(Op::Text { node, at, old, new: text.to_owned() });
        }
        done
    }

    fn set_attr(&mut self, node: NodeId, name: &str, value: Option<&str>) -> bool {
        let old = self.doc().attr_by_name(node, name).map(str::to_owned);
        if old.as_deref() == value {
            return true;
        }
        let done = self.tree.set_attr(node, name, value);
        if done {
            self.ops.push(Op::Attr { node, name: name.to_owned(), old, new: value.map(str::to_owned) });
        }
        done
    }

    fn element(&mut self, tag: &str) -> Option<NodeId> {
        self.tree.element(tag)
    }

    fn text(&mut self, text: &str) -> Option<NodeId> {
        self.tree.text(text)
    }

    fn copy(&mut self, node: NodeId) -> Option<NodeId> {
        self.tree.copy(node)
    }

    fn parse(&mut self, context: NodeId, html: &str) -> Vec<NodeId> {
        self.tree.parse(context, html)
    }
}

type Selected = (Boundary, Boundary);

#[derive(Debug)]
struct Entry {
    ops: Vec<Op>,
    before: Selected,
    after: Selected,
    /// What goes on with it is one step with it.
    kind: Option<Going>,
    bytes: usize,
}

/// What the user does letter by letter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Going {
    Typing,
    Deleting,
}

#[derive(Debug)]
struct Stack {
    host: NodeId,
    back: VecDeque<Entry>,
    ahead: Vec<Entry>,
}

#[derive(Debug, Default)]
pub(crate) struct History {
    all: Vec<Stack>,
    /// Every node in there.
    held: HashSet<NodeId>,
    /// One more, where the next letter has a look of its own.
    more: Option<NodeId>,
}

impl History {
    pub fn held(&self) -> &HashSet<NodeId> {
        &self.held
    }

    /// Holds one more node, in place of the last one.
    pub fn hold(&mut self, more: Option<NodeId>) {
        if self.more != more {
            self.more = more;
            self.count();
        }
    }

    pub fn has(&self, host: NodeId, redo: bool) -> bool {
        let stack = self.all.iter().find(|s| s.host == host);
        stack.is_some_and(|s| if redo { !s.ahead.is_empty() } else { !s.back.is_empty() })
    }

    /// Where the last command ended, if letters may still go on there.
    pub fn last_place(&self, host: NodeId) -> Option<Selected> {
        let last = self.all.iter().find(|s| s.host == host)?.back.back()?;
        last.kind.map(|_| last.after)
    }

    /// The next command is a step of its own.
    pub fn pause(&mut self, host: NodeId) {
        if let Some(last) = self.all.iter_mut().find(|s| s.host == host).and_then(|s| s.back.back_mut()) {
            last.kind = None;
        }
    }

    pub fn push<T: Tree>(&mut self, host: NodeId, log: Logged<'_, T>, before: Selected, after: Selected, kind: Option<Going>) {
        let ops = log.ops;
        if ops.is_empty() {
            return;
        }
        let bytes: usize = ops.iter().map(Op::bytes).sum();
        let index = match self.all.iter().position(|s| s.host == host) {
            Some(i) => i,
            None => {
                if self.all.len() >= HOSTS {
                    self.all.remove(0);
                    self.count();
                }
                self.held.insert(host);
                self.all.push(Stack { host, back: VecDeque::new(), ahead: Vec::new() });
                self.all.len() - 1
            }
        };
        let stack = &mut self.all[index];
        let mut lost = !stack.ahead.is_empty();
        stack.ahead.clear();
        for op in &ops {
            match op {
                Op::Insert { parent, child, before } | Op::Remove { parent, child, before, .. } => {
                    self.held.extend([*parent, *child]);
                    self.held.extend(before);
                }
                Op::Text { node, .. } | Op::Attr { node, .. } => {
                    self.held.insert(*node);
                }
            }
        }
        self.held.extend([before.0.node, before.1.node, after.0.node, after.1.node]);
        match stack.back.back_mut() {
            Some(last) if kind.is_some() && last.kind == kind && last.after == before && last.ops.len() < 2000 => {
                for op in ops {
                    merge(&mut last.ops, op);
                }
                last.after = after;
                last.bytes = last.ops.iter().map(Op::bytes).sum();
            }
            _ => stack.back.push_back(Entry { ops, before, after, kind, bytes }),
        }
        let mut sum: usize = stack.back.iter().map(|e| e.bytes).sum();
        while stack.back.len() > ENTRIES || sum > BYTES && stack.back.len() > 1 {
            let Some(old) = stack.back.pop_front() else { break };
            sum -= old.bytes.min(sum);
            lost = true;
        }
        if lost {
            self.count();
        }
    }

    fn count(&mut self) {
        self.held.clear();
        self.held.extend(self.more);
        for s in &self.all {
            self.held.insert(s.host);
            for e in s.back.iter().chain(&s.ahead) {
                self.held.extend([e.before.0.node, e.before.1.node, e.after.0.node, e.after.1.node]);
                for op in &e.ops {
                    match op {
                        Op::Insert { parent, child, before } | Op::Remove { parent, child, before, .. } => {
                            self.held.extend([*parent, *child]);
                            self.held.extend(before);
                        }
                        Op::Text { node, .. } | Op::Attr { node, .. } => {
                            self.held.insert(*node);
                        }
                    }
                }
            }
        }
    }

    /// Takes the last command back, or does it again. Returns what is selected then. If the
    /// page has changed what it was about, there is nothing more to take back.
    pub fn travel<T: Tree>(&mut self, tree: &mut T, host: NodeId, redo: bool) -> Option<Selected> {
        let stack = self.all.iter_mut().find(|s| s.host == host)?;
        let mut entry = if redo { stack.ahead.pop()? } else { stack.back.pop_back()? };
        entry.kind = None;
        let done = if redo {
            all_or_none(tree, entry.ops.iter(), false)
        } else {
            all_or_none(tree, entry.ops.iter().rev(), true)
        };
        if !done {
            self.all.retain(|s| s.host != host);
            self.count();
            return None;
        }
        let at = if redo { entry.after } else { entry.before };
        if redo {
            stack.back.push_back(entry);
        } else {
            stack.ahead.push(entry);
        }
        Some(at)
    }
}

/// Adds a step to others; letters that follow each other are one.
fn merge(ops: &mut Vec<Op>, op: Op) {
    if let (Some(Op::Text { node: a, at, new, old }), Op::Text { node: b, at: from, old: gone, new: more }) = (ops.last_mut(), &op) {
        if a == b && gone.is_empty() && *from == *at + super::edit::units(new) {
            new.push_str(more);
            return;
        }
        // The same letters again, as while something is composed.
        if a == b && from == at && gone == new {
            new.clone_from(more);
            return;
        }
        // Backspace after Backspace.
        if a == b && more.is_empty() && new.is_empty() && *from + super::edit::units(gone) == *at {
            old.insert_str(0, gone);
            *at = *from;
            return;
        }
    }
    ops.push(op);
}

/// Does these steps, or takes them back. If one is not possible, those before it are undone
/// again: none of them has left anything that would be in the way of that.
fn all_or_none<'o, T: Tree>(tree: &mut T, ops: impl Iterator<Item = &'o Op>, back: bool) -> bool {
    let mut done = Vec::new();
    for op in ops {
        if !run(tree, op, back) {
            // One that fails here as well would leave the others without their ground.
            let _ = done.into_iter().rev().all(|op| run(tree, op, !back));
            return false;
        }
        done.push(op);
    }
    true
}

fn run<T: Tree>(tree: &mut T, op: &Op, back: bool) -> bool {
    let doc = tree.doc();
    match op {
        Op::Insert { parent, child, before } | Op::Remove { parent, child, before, .. } => {
            if matches!(op, Op::Insert { .. }) == back {
                doc.parent(*child) == Some(*parent) && tree.detach(*child)
            } else {
                let fits = doc.is_alive(*parent) && doc.is_alive(*child) && doc.parent(*child).is_none();
                let there = before.is_none_or(|b| doc.parent(b) == Some(*parent));
                fits && there && tree.insert(*parent, *child, *before)
            }
        }
        Op::Text { node, at, old, new } => {
            let (from, to) = if back { (new, old) } else { (old, new) };
            let count = super::edit::units(from);
            doc.substring_data(*node, *at, count).is_ok_and(|t| t == *from) && tree.replace(*node, *at, count, to)
        }
        Op::Attr { node, name, old, new } => {
            let (from, to) = if back { (new, old) } else { (old, new) };
            doc.attr_by_name(*node, name) == from.as_deref() && tree.set_attr(*node, name, to.as_deref())
        }
    }
}
