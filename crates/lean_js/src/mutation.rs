//! The record of DOM changes made by script.

use lean_dom::{Atom, NodeId};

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
}

/// Records kept before giving up: 3 MB.
const MAX_RECORDS: usize = 1 << 18;

impl Mutations {
    /// Whether nothing changed.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty() && !self.overflowed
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
