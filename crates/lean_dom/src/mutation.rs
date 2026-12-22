//! The mutation log: compact records of what changed in a [`Document`](crate::Document).

use crate::atom::Atom;
use crate::document::NodeId;

/// What a [`Mutation`] describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MutationKind {
    /// `node` was inserted as a child of `target`.
    ChildInserted,
    /// `node` was removed from `target`, its former parent. When a node is
    /// freed with [`Document::remove`](crate::Document::remove), one record
    /// is logged for the subtree root only; the ids of the freed subtree may
    /// be recycled by later creations.
    ChildRemoved,
    /// The attribute `attr` of the element `target` was set or removed.
    AttributeChanged,
    /// The data of the text or comment node `target` changed.
    TextChanged,
    /// The element `target` got the shadow root `node`: its children are no
    /// longer in the flat tree unless a slot shows them.
    ShadowAttached,
    /// The slot `target` shows other nodes than before, or the same in another
    /// order. May be logged more than once, and comes after the changes that
    /// caused it.
    SlotChanged,
}

/// One logged change; 16 bytes. See
/// [`Document::set_mutation_tracking`](crate::Document::set_mutation_tracking).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mutation {
    /// The kind of change.
    pub kind: MutationKind,
    /// The parent for child changes, else the changed element or text node.
    pub target: NodeId,
    /// The child for child changes, the shadow root for
    /// [`MutationKind::ShadowAttached`], else `None`.
    pub node: Option<NodeId>,
    /// The attribute name for attribute changes, else [`Atom::EMPTY`].
    pub attr: Atom,
}
