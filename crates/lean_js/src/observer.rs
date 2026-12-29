//! The queueing half of `MutationObserver`: which observers want a change,
//! decided when it happens, as the DOM standard asks. Delivery is in the
//! prelude.

use std::collections::HashSet;
use std::rc::Rc;

use lean_dom::{Atom, Document, NodeId};

/// Bits of the options of `observe()`; the prelude uses the same values.
pub(crate) const CHILD_LIST: u32 = 1;
pub(crate) const ATTRIBUTES: u32 = 2;
pub(crate) const CHARACTER_DATA: u32 = 4;
pub(crate) const SUBTREE: u32 = 8;
pub(crate) const OLD_ATTRIBUTE: u32 = 16;
pub(crate) const OLD_DATA: u32 = 32;

/// Records kept per runtime; script that never returns to the event loop
/// cannot grow the queue beyond this.
const MAX_RECORDS: usize = 200_000;

struct Registration {
    observer: u32,
    node: NodeId,
    options: u32,
    /// Lowercase attribute names, if filtered.
    filter: Option<Vec<Atom>>,
}

pub(crate) enum Change {
    Children {
        added: Box<[NodeId]>,
        removed: Box<[NodeId]>,
        previous: Option<NodeId>,
        next: Option<NodeId>,
    },
    /// Its local name, and its namespace.
    Attribute(Atom, Option<Atom>),
    Text,
}

pub(crate) enum OldValue {
    Text(String),
    Units(Vec<u16>),
}

pub(crate) struct Record {
    pub target: NodeId,
    pub change: Change,
}

#[derive(Default)]
pub(crate) struct Observers {
    registrations: Vec<Registration>,
    /// `(observer, record, old value if wanted)`
    queue: Vec<(u32, Rc<Record>, Option<Rc<OldValue>>)>,
    /// Several changes are about to become one record.
    pub quiet: bool,
}

impl Observers {
    /// Whether anything is observed. All other costs hide behind this.
    #[inline]
    pub fn active(&self) -> bool {
        !self.registrations.is_empty()
    }

    /// Whether somebody wants to know about the children of a node.
    pub fn hears_children(&self, doc: &Document, node: NodeId) -> bool {
        self.active()
            && std::iter::once(node).chain(doc.ancestors(node)).any(|n| {
                let near = |r: &Registration| n == node || r.options & SUBTREE != 0;
                let mut all = self.registrations.iter().filter(|r| r.node == n);
                all.any(|r| r.options & CHILD_LIST != 0 && near(r))
            })
    }

    pub fn has_records(&self) -> bool {
        !self.queue.is_empty()
    }

    /// Starts or replaces an observation.
    pub fn observe(
        &mut self,
        observer: u32,
        node: NodeId,
        options: u32,
        filter: Option<Vec<Atom>>,
    ) {
        self.registrations
            .retain(|r| (r.observer, r.node) != (observer, node));
        self.registrations.push(Registration {
            observer,
            node,
            options,
            filter,
        });
    }

    /// Ends all observations of an observer and drops its records.
    pub fn disconnect(&mut self, observer: u32) {
        self.registrations.retain(|r| r.observer != observer);
        self.queue.retain(|q| q.0 != observer);
    }

    /// Takes the queued records of one observer.
    pub fn take(&mut self, observer: u32) -> Vec<(Rc<Record>, Option<Rc<OldValue>>)> {
        let mut out = Vec::new();
        self.queue.retain(|(o, record, old)| {
            if *o != observer {
                return true;
            }
            out.push((record.clone(), old.clone()));
            false
        });
        out
    }

    /// Observers with records, in order of their first record.
    pub fn waiting(&self) -> Vec<u32> {
        let mut seen = HashSet::new();
        let ids = self.queue.iter().map(|q| q.0);
        ids.filter(|o| seen.insert(*o)).collect()
    }

    /// Nodes that queued records mention.
    pub fn held_nodes(&self, out: &mut HashSet<NodeId>) {
        for (_, record, _) in &self.queue {
            out.insert(record.target);
            if let Change::Children {
                added,
                removed,
                previous,
                next,
            } = &record.change
            {
                out.extend(
                    added
                        .iter()
                        .chain(removed.iter())
                        .chain(previous)
                        .chain(next),
                );
            }
        }
    }

    /// Drops observations of freed nodes.
    pub fn forget(&mut self, freed: impl Fn(NodeId) -> bool) {
        if self.active() {
            self.registrations.retain(|r| !freed(r.node));
        }
    }

    pub fn children(
        &mut self,
        doc: &Document,
        target: NodeId,
        added: &[NodeId],
        removed: &[NodeId],
        siblings: (Option<NodeId>, Option<NodeId>),
    ) {
        self.queue(
            doc,
            target,
            None,
            |options, _| options & CHILD_LIST != 0,
            0,
            || Change::Children {
                added: added.into(),
                removed: removed.into(),
                previous: siblings.0,
                next: siblings.1,
            },
        );
    }

    pub fn attribute(
        &mut self,
        doc: &Document,
        target: NodeId,
        name: Atom,
        space: Option<Atom>,
        old: Option<String>,
    ) {
        let wanted = |options, filter: Option<&Vec<Atom>>| {
            options & ATTRIBUTES != 0 && filter.is_none_or(|f| space.is_none() && f.contains(&name))
        };
        self.queue(doc, target, old, wanted, OLD_ATTRIBUTE, || {
            Change::Attribute(name, space)
        });
    }

    pub fn text(&mut self, doc: &Document, target: NodeId, old: String) {
        let wanted = |options, _: Option<&Vec<Atom>>| options & CHARACTER_DATA != 0;
        self.queue(doc, target, Some(old), wanted, OLD_DATA, || Change::Text);
    }

    fn queue(
        &mut self,
        doc: &Document,
        target: NodeId,
        old: Option<String>,
        wanted: impl Fn(u32, Option<&Vec<Atom>>) -> bool,
        wants_old: u32,
        change: impl FnOnce() -> Change,
    ) {
        if self.quiet || self.queue.len() >= MAX_RECORDS {
            return;
        }
        // Few registrations and shallow trees: a plain scan per ancestor.
        let mut interested: Vec<(u32, bool)> = Vec::new();
        for node in std::iter::once(target).chain(doc.ancestors(target)) {
            for r in &self.registrations {
                if r.node == node
                    && (node == target || r.options & SUBTREE != 0)
                    && wanted(r.options, r.filter.as_ref())
                {
                    let old = r.options & wants_old != 0;
                    match interested.iter_mut().find(|i| i.0 == r.observer) {
                        Some(i) => i.1 |= old,
                        None => interested.push((r.observer, old)),
                    }
                }
            }
        }
        if interested.is_empty() {
            return;
        }
        let record = Rc::new(Record {
            target,
            change: change(),
        });
        let old = old.filter(|_| interested.iter().any(|&(_, keep)| keep)).map(|text| {
            Rc::new(match doc.raw_data(target) {
                Some(units) => OldValue::Units(units.to_vec()),
                None => OldValue::Text(text),
            })
        });
        for (observer, with_old) in interested {
            self.queue
                .push((observer, record.clone(), old.clone().filter(|_| with_old)));
        }
    }
}
