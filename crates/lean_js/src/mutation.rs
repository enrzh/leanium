//! The record of DOM changes made by script.

use std::cell::Cell;
use std::collections::VecDeque;

use lean_dom::{Atom, Document, NodeId};

/// One change. Ids name nodes as they were at that moment; see
/// [`MutationRecord::Freed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MutationRecord {
    /// `child` was inserted into `parent`.
    ChildInserted {
        /// The new parent.
        parent: NodeId,
        /// The inserted node.
        child: NodeId,
    },
    /// `child` was taken out of `parent`.
    ChildRemoved {
        /// The former parent.
        parent: NodeId,
        /// The removed node.
        child: NodeId,
    },
    /// An attribute was set to a new value or removed.
    Attribute {
        /// The element.
        element: NodeId,
        /// The attribute name.
        name: Atom,
    },
    /// The data of a text or comment node changed.
    Text {
        /// The node.
        node: NodeId,
    },
    /// The node was freed. Drop side-table entries for it; the id may name a
    /// different node in later records and in the document.
    Freed {
        /// The freed id.
        node: NodeId,
    },
}

const _: () = assert!(std::mem::size_of::<MutationRecord>() == 12);

/// Changes since the last [`JsRuntime::take_mutations`](crate::JsRuntime::take_mutations).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mutations {
    /// The changes in order. Changes inside detached trees are included.
    pub records: Vec<MutationRecord>,
    /// Too much changed to list it (3 MB of records): treat the whole
    /// document as new. `records` is empty then.
    pub overflowed: bool,
    /// The nodes that are gone, also if `overflowed`, but for those that
    /// [`JsHost::nodes_freed`](crate::JsHost::nodes_freed) was told of. Whatever
    /// is known by their ids has to go before the changes are looked at, as
    /// others may have them by now.
    pub freed: Vec<NodeId>,
    /// How long that may get before the ids that are in it twice go.
    room: usize,
}

/// Records kept before giving up: 3 MB.
const MAX_RECORDS: usize = 1 << 18;

impl Mutations {
    /// Whether nothing changed.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty() && !self.overflowed
    }

    pub(crate) fn note_freed(&mut self, nodes: &[NodeId]) {
        self.freed.extend_from_slice(nodes);
        if self.freed.len() > self.room.max(MAX_RECORDS) {
            self.freed.sort_unstable();
            self.freed.dedup();
            self.room = self.freed.len() * 2;
        }
    }

    pub(crate) fn push(&mut self, record: MutationRecord) {
        if self.overflowed || self.records.last() == Some(&record) {
            return;
        }
        if self.records.len() == MAX_RECORDS {
            self.records = Vec::new();
            self.overflowed = true;
            return;
        }
        self.records.push(record);
    }
}

/// One change as [`DomView::changes_since`](crate::DomView::changes_since)
/// reports it: like a [`MutationRecord`], with what it replaced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DomChange {
    /// `child` was inserted into `parent`.
    Inserted {
        /// The new parent.
        parent: NodeId,
        /// The inserted node.
        child: NodeId,
    },
    /// `child` was taken out of `parent`.
    Removed {
        /// The former parent.
        parent: NodeId,
        /// The removed node.
        child: NodeId,
        /// The sibling that followed it. `None` if it was the last child, and
        /// for the children of a fragment that was inserted.
        next: Option<NodeId>,
    },
    /// An attribute was set to a new value or removed.
    Attribute {
        /// The element.
        element: NodeId,
        /// The attribute name.
        name: Atom,
        /// The value before, `None` if there was none.
        old: Option<Box<str>>,
    },
    /// The data of a text or comment node changed.
    Text {
        /// The node.
        node: NodeId,
        /// Its parent at that moment.
        parent: Option<NodeId>,
    },
    /// The node was freed; its id may name another one from now on.
    Freed {
        /// The freed id.
        node: NodeId,
    },
}

/// A change that shows in no attribute or child list but matters for the
/// styles of shadow trees, see
/// [`DomView::shadow_changes_since`](crate::DomView::shadow_changes_since).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ShadowChange {
    /// An element got a shadow root: its children are no longer in the flat
    /// tree unless a slot shows them. Not reported for elements that came with
    /// one, such as clones; a [`DomChange::Inserted`] names those.
    Attached {
        /// The element.
        host: NodeId,
        /// The shadow root.
        root: NodeId,
    },
    /// A slot shows other nodes than before, or the same in another order. It
    /// may have been taken out of its tree or been freed since.
    SlotChanged {
        /// The `<slot>`.
        slot: NodeId,
    },
    /// An element is in the top layer now, or not any more: `:modal` and
    /// `:popover-open` match others, see
    /// [`DomView::top_layer`](crate::DomView::top_layer).
    TopLayer {
        /// The dialog or popover.
        element: NodeId,
        /// Whether it is in there.
        open: bool,
    },
    /// Elements with this name are defined now, which `:defined` matches.
    Defined {
        /// The local name.
        name: Atom,
    },
    /// The [`adopted_sheets`](crate::DomView::adopted_sheets) of a shadow root
    /// are others, or in another order.
    Adopted {
        /// The shadow root.
        root: NodeId,
    },
    /// An adopted sheet has another text, in all roots that have it.
    SheetText {
        /// Its number, as in [`adopted_sheets`](crate::DomView::adopted_sheets).
        sheet: u32,
    },
}

/// Changes kept in the log: about 700 KB.
const MAX_LOGGED: usize = 1 << 14;
/// Bytes of old attribute values kept in the log.
const MAX_LOGGED_BYTES: usize = 1 << 20;

/// Ids of freed nodes kept for the host, and four for each view between them.
const MAX_FREED: usize = 100_000;

/// The nodes that were freed since the host last asked: more of them, and in
/// less room, than the log of all changes has. Off until it asks.
#[derive(Default)]
struct FreedNodes {
    on: Cell<bool>,
    ids: Vec<NodeId>,
    /// Where in `ids` those begin that were freed after a view, with its
    /// version. Hosts know no other versions.
    views: Vec<(u64, u32)>,
    /// All that were freed after this version are in `ids`.
    base: Cell<u64>,
    /// The latest version the host has asked with: it knows what was before.
    read: Cell<u64>,
}

impl FreedNodes {
    /// `seen` is the version of the last view, `version` that of this change.
    fn push(&mut self, seen: u64, version: u64, node: NodeId) {
        if self.views.last().is_none_or(|v| v.0 != seen) {
            let old = self.views.partition_point(|v| v.0 < self.read.get());
            let start = self.views.get(old).map_or(self.ids.len(), |v| v.1 as usize);
            if start > 0 {
                self.base.set(self.base.get().max(self.read.get()));
                self.ids.drain(..start);
                self.views.drain(..old);
                for view in &mut self.views {
                    view.1 -= start as u32;
                }
                if self.ids.is_empty() {
                    (self.ids, self.views) = Default::default();
                }
            }
            self.views.push((seen, self.ids.len() as u32));
        }
        self.ids.push(node);
        if self.ids.len() + 4 * self.views.len() > MAX_FREED {
            (self.ids, self.views) = Default::default();
            self.base.set(version);
        }
    }

    fn since(&self, now: u64, version: u64) -> Option<&[NodeId]> {
        if !self.on.replace(true) {
            self.base.set(now);
        }
        self.read.set(self.read.get().max(version));
        if version < self.base.get() {
            return None;
        }
        let at = self.views.partition_point(|v| v.0 < version);
        Some(self.views.get(at).map_or(&[], |v| &self.ids[v.1 as usize..]))
    }
}

/// The latest changes, for hosts that keep style or layout up to date while a
/// script runs. It is off, and costs a branch per change, until a host is
/// asked about layout or style for the first time, and it goes off again when
/// what the host saw last is too far back to be of use.
#[derive(Default)]
pub(crate) struct ChangeLog {
    on: bool,
    /// With the version each change led to, in ascending order.
    entries: VecDeque<(u64, DomChange)>,
    /// The same for these.
    shadow: VecDeque<(u64, ShadowChange)>,
    /// All changes after this version are in `entries`.
    base: u64,
    /// The version of the last view that was handed out.
    seen: u64,
    /// Bytes of old values in `entries`.
    bytes: usize,
    freed: FreedNodes,
    /// What the next record needs to know from before the change.
    pub old: Option<Box<str>>,
    pub next: Option<NodeId>,
}

impl ChangeLog {
    #[inline(always)]
    pub fn is_on(&self) -> bool {
        self.on
    }

    /// Notes that a host sees `version` now.
    pub fn show(&mut self, version: u64) {
        if !self.on {
            (self.on, self.base) = (true, version);
        }
        self.seen = version;
    }

    /// Forgets everything: the next answer is "all of it changed".
    pub fn reset(&mut self) {
        *self = ChangeLog::default();
    }

    /// There were too many changes. What was freed is known nevertheless.
    fn lose(&mut self) {
        *self = ChangeLog {
            freed: std::mem::take(&mut self.freed),
            seen: self.seen,
            ..ChangeLog::default()
        };
    }

    /// Notes a freed node, also while the log is off.
    #[inline]
    pub fn note_freed(&mut self, version: u64, node: NodeId) {
        if self.freed.on.get() {
            self.freed.push(self.seen, version, node);
        }
    }

    pub fn freed_since(&self, version: u64) -> Option<&[NodeId]> {
        self.freed.since(self.seen, version)
    }

    fn weight(change: &DomChange) -> usize {
        match change {
            DomChange::Attribute { old: Some(old), .. } => old.len(),
            _ => 0,
        }
    }

    /// Adds the change that led to `version`. Called while the log is on.
    pub fn push(&mut self, doc: &Document, version: u64, record: MutationRecord) {
        let (old, next) = (self.old.take(), self.next.take());
        let change = match record {
            MutationRecord::ChildInserted { parent, child } => {
                DomChange::Inserted { parent, child }
            }
            MutationRecord::ChildRemoved { parent, child } => DomChange::Removed {
                parent,
                child,
                next,
            },
            MutationRecord::Attribute { element, name } => {
                DomChange::Attribute { element, name, old }
            }
            MutationRecord::Text { node } => DomChange::Text {
                node,
                parent: doc.parent(node),
            },
            MutationRecord::Freed { node } => DomChange::Freed { node },
        };
        // Animations by script set one style over and over. The first old value
        // counts, unless a host has seen the state in between.
        if let Some((at, last)) = self.entries.back() {
            let same = match (last, &change) {
                (
                    DomChange::Attribute { element, name, .. },
                    DomChange::Attribute {
                        element: e,
                        name: n,
                        ..
                    },
                ) => element == e && name == n,
                (DomChange::Text { .. }, DomChange::Text { .. }) => *last == change,
                _ => false,
            };
            if same && *at > self.seen {
                return;
            }
        }
        self.bytes += Self::weight(&change);
        self.entries.push_back((version, change));
        while self.entries.len() > MAX_LOGGED || self.bytes > MAX_LOGGED_BYTES {
            let Some((at, dropped)) = self.entries.pop_front() else {
                break;
            };
            if at > self.seen {
                self.lose();
                return;
            }
            self.bytes -= Self::weight(&dropped);
            self.base = at;
        }
    }

    /// As [`push`](ChangeLog::push).
    pub fn push_shadow(&mut self, version: u64, change: ShadowChange) {
        if self.shadow.back().is_some_and(|last| last.1 == change && last.0 > self.seen) {
            return;
        }
        self.shadow.push_back((version, change));
        if self.shadow.len() > MAX_LOGGED {
            // What the host has seen may go; is it more than that, all does.
            let old = self.shadow.partition_point(|e| e.0 <= self.seen);
            self.shadow.drain(..old);
            self.base = self.base.max(self.seen);
            if old == 0 {
                self.lose();
            }
        }
    }

    pub fn shadow_since(
        &self,
        version: u64,
    ) -> Option<impl ExactSizeIterator<Item = &ShadowChange>> {
        (self.on && version >= self.base).then(|| {
            let start = self.shadow.partition_point(|e| e.0 <= version);
            self.shadow.range(start..).map(|e| &e.1)
        })
    }

    pub fn since(&self, version: u64) -> Option<impl ExactSizeIterator<Item = &DomChange>> {
        (self.on && version >= self.base).then(|| {
            let start = self.entries.partition_point(|e| e.0 <= version);
            self.entries.range(start..).map(|e| &e.1)
        })
    }

    pub fn heap_bytes(&self) -> usize {
        self.entries.capacity() * std::mem::size_of::<(u64, DomChange)>()
            + self.shadow.capacity() * std::mem::size_of::<(u64, ShadowChange)>()
            + self.bytes
            + self.freed.ids.capacity() * std::mem::size_of::<NodeId>()
            + self.freed.views.capacity() * std::mem::size_of::<(u64, u32)>()
    }
}
