//! `lean_dom`: the arena DOM and HTML parsing for Leanium.
//!
//! A [`Document`] owns every node in one arena; nodes are addressed by the
//! 4-byte [`NodeId`]. The fixed part of a node is 32 bytes. Names, ids and
//! classes are interned as [`Atom`]s, and text lives in shared byte arenas.
//! See `ARCHITECTURE.md` for the memory rules this crate follows.
//!
//! ```
//! use lean_dom::{atoms, parse_html};
//! let doc = parse_html(b"<p class='a b'>Hi</p>", None);
//! let p = doc.descendants(doc.root()).find(|&n| doc.tag(n) == Some(atoms::P)).unwrap();
//! assert_eq!(doc.text_content(p), "Hi");
//! assert!(doc.has_class(p, doc.atom("b").unwrap()));
//! ```
//!
//! # Shadow trees: what the other crates call
//!
//! A shadow root is a node of kind [`NodeKind::DocumentFragment`] without a
//! parent; [`Document::is_shadow_root`] tells it from other fragments, and
//! [`Document::template_host`] is `None` for it. [`Document::children`],
//! [`Document::descendants`], [`Document::parent`] and [`serialize`] never
//! cross from a host to its shadow root or back. In a document without shadow
//! roots ([`Document::has_shadow_roots`]) the flat tree is the tree, and the
//! `flat_` functions cost one comparison more than the plain ones.
//!
//! ```
//! use lean_dom::{atoms, Document, ShadowRootInit};
//! let mut doc = Document::new();
//! let host = doc.create_element("x-card");
//! let title = doc.create_element("b");
//! doc.set_attr(title, "slot", "title").unwrap();
//! doc.append_child(host, title).unwrap();
//! let root = doc.attach_shadow(host, ShadowRootInit::default()).unwrap();
//! for n in doc.parse_fragment(host, "<h1><slot name=title>Untitled</slot></h1>") {
//!     doc.append_child(root, n).unwrap();
//! }
//! doc.update_slots();
//! let tags: Vec<_> = doc.flat_descendants(host).map(|n| doc.tag_name(n).unwrap()).collect();
//! assert_eq!(tags, ["h1", "slot", "b"]);
//! assert_eq!(doc.flat_parent(title), doc.assigned_slot(title));
//! ```
//!
//! **Before each style and layout pass**, and once after parsing:
//! `Document::update_slots(&mut self)`. Without it every answer is still
//! right, but each question about a slot costs a walk over its shadow tree.
//!
//! **`lean_style`**
//! - Traversal and inheritance: `flat_children(&self, NodeId) ->
//!   FlatChildren<'_>` (reversible) and `flat_parent_element(&self, NodeId) ->
//!   Option<NodeId>` instead of `children` and `parent_element`. Combinators
//!   and `:nth-child` stay with the plain functions.
//! - Which style sheets apply to an element: those of its own tree,
//!   `containing_shadow_root(&self, NodeId) -> Option<NodeId>` (`None`: the
//!   document's). It is O(depth), so keep it during the traversal: it changes
//!   only from a host to a child whose parent is the shadow root, and from a
//!   slot to a node assigned to it.
//! - `:host`, `:host()`: in the sheets of the tree `root`, the element
//!   `shadow_host(&self, root) -> Option<NodeId>`; so an element also matches
//!   the sheets of `shadow_root(&self, element) -> Option<NodeId>`.
//!   `:host-context()` goes on along `flat_parent_element`.
//! - `::slotted()`: an element also matches the sheets of the trees of the
//!   slots that show it: `assigned_slot(&self, NodeId) -> Option<NodeId>`,
//!   then the assigned slot of that slot, and so on. The compound before
//!   `::slotted()` is matched against the slot.
//! - `::part()`: `part_names_at(&self, element, host) -> Vec<&str>` has the
//!   names under which `host::part()` finds the element, `exportparts`
//!   included. `part_names` and `exported_parts` are the raw lists.
//! - Invalidation: [`MutationKind::ShadowAttached`] (restyle the host and all
//!   below), [`MutationKind::SlotChanged`] (restyle the slot's flat subtree),
//!   and [`MutationKind::AttributeChanged`] for `part` and `exportparts`. The
//!   target of any other record can be in a shadow tree.
//!
//! **`lean_layout`**
//! - `flat_children` wherever boxes are made, `flat_parent` wherever the walk
//!   goes up. A `<slot>` has `display: contents` from the user agent sheet.
//! - Nodes for which `flat_parent` is `None` have no box.
//! - The flat tree may be far deeper than [`Document::max_depth`], since
//!   light and shadow trees interleave. Recursion needs a depth counter of its
//!   own.
//!
//! **`lean_js`**
//! - `attachShadow`: `attach_shadow(&mut self, host, ShadowRootInit) ->
//!   Result<NodeId, DomError>`; both errors are a `NotSupportedError`.
//!   `element.shadowRoot`: `shadow_root`, null if
//!   `shadow_root_info(root).init.mode` is closed. `ShadowRoot.host`,
//!   `.mode` and so on: `shadow_root_info(&self, root) ->
//!   Option<ShadowRootInfo>`.
//! - `innerHTML` of a shadow root: [`Document::parse_fragment`] with the host
//!   as the context, then insert into the root. `setHTMLUnsafe`:
//!   `parse_fragment_with_shadow_roots(&mut self, context, &str,
//!   &ParseLimits) -> Fragment`. `getHTML`: `get_html(&self, node,
//!   &HtmlOptions) -> String`.
//! - Pages: `HtmlParser::allow_shadow_roots(&mut self, bool)`, on for
//!   documents that are loaded, off for `DOMParser`.
//! - Slots: `open_assigned_slot(&self, node)`, `assigned_nodes(&self, slot) ->
//!   Cow<'_, [NodeId]>`, `flattened_assigned_nodes(&self, slot) ->
//!   Vec<NodeId>`, `assign_slot_nodes(&mut self, slot, &[NodeId]) ->
//!   Result<(), DomError>`.
//! - `slotchange`: when the tree has changed, queue the mutation observer
//!   microtask; in it, `take_slot_changes(&mut self) -> Vec<NodeId>` and fire
//!   a bubbling event at each.
//! - Events: `event_path(&self, target, composed: bool, related:
//!   Option<NodeId>) -> EventPath`. For each entry set `target` (from the
//!   nearest entry at or before it that has one) and `relatedTarget`; entries
//!   with a target are `AT_TARGET`. `EventPath::composed_path(index)` is
//!   `composedPath()`.
//! - `getRootNode`: `root_node` and `composed_root_node`; `isConnected`:
//!   `is_connected`; `elementFromPoint`, `activeElement` and the like:
//!   `retarget(&self, node, against) -> NodeId`.
//! - `cloneNode`: [`Document::clone_node`] copies clonable shadow roots.
//!   Between documents: `import_node(&mut self, &Document, node, deep) ->
//!   NodeId`, `adopt_node(&mut self, &mut Document, node) ->
//!   Result<Vec<(NodeId, NodeId)>, DomError>` with old and new ids.
//! - Not known here: custom element states, so `disabledFeatures`, and
//!   whether `ElementInternals.shadowRoot` may return the root.
//!
//! # Nested documents (design note, not implemented)
//!
//! An `<iframe>` needs nothing in the arena. Each nested document is a
//! [`Document`] of its own, with its own ids, atoms and mutation log:
//!
//! - *Ownership.* The embedder keeps a tree of frames: `Frame { document,
//!   url, origin, container: Option<(FrameId, NodeId)>, children }`. The parent
//!   document does not own the child, so that a navigation replaces the
//!   document in the frame, and dropping the frame gives its memory back at
//!   once (every store is a mapping of its own). `contentDocument` is a lookup
//!   by `(FrameId, NodeId)`; a [`NodeId`] alone never says which document it is
//!   from, so wrappers in scripts must have the frame with it.
//! - *Life cycle.* A frame is made when an `<iframe>` becomes connected and
//!   dropped when it is removed. The records [`MutationKind::ChildInserted`]
//!   and [`MutationKind::ChildRemoved`] name only the top of a subtree, so the
//!   embedder looks for `<iframe>` elements below it (also in shadow trees)
//!   while it is still alive: for removals use [`Document::detach`], not
//!   [`Document::remove`]. Moving an `<iframe>` reloads it.
//! - *`srcdoc`.* The attribute's value goes to [`HtmlParser::for_srcdoc`],
//!   which says what the embedder has to take from the container.
//! - *Limits.* [`ParseLimits`] are per document; the embedder has to cap the
//!   number of frames and how deep they nest, and should share one budget of
//!   nodes among the frames of a page.
//! - *Moving nodes* between frames is [`Document::adopt_node`].
//! - *Style and layout* treat the element as replaced; the nested document is
//!   laid out on its own with the content box as its viewport. Events do not
//!   cross, so event paths need no change.
//!
//! # XML
//!
//! [`parse_xml`] is for documents that come with an XML type
//! ([`DocumentType::from_mime`]); it reads them at once, so scripts in them run
//! afterwards, in document order. [`parse_document`] is `DOMParser`,
//! [`serialize_xml`] `XMLSerializer`. In a document for which
//! [`Document::is_html_document`] is false, `innerHTML` is
//! [`Document::parse_xml_fragment`] and [`serialize_xml_checked`].
//!
//! # Ranges, iterators and walkers
//!
//! Live ranges ([`Document::create_range`]), node iterators
//! ([`Document::create_node_iterator`]) and the selection
//! ([`Document::selection`]) belong to the document, which keeps them right
//! when nodes move or go away. Who makes them must drop them, for instance
//! when the wrapper of a script is collected. Change parts of a text with
//! [`Document::replace_data`], not [`Document::set_text`], or their points in
//! it are lost. Filters are asked by the caller; see [`TreeWalk`] and
//! [`IteratorWalk`].
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod atom;
pub mod canvas_color;
mod range;
pub use range::fit_step;
mod child_text;
pub mod constraints;
mod document;
mod encoding;
mod guard;
mod iter;
mod editing;
mod live;
mod mutation;
mod parse;
mod serialize;
mod shadow;
mod simple;
mod sink;
mod steps;
mod storage;
mod tokenizer;
mod walk;
mod xml;
mod xml_write;

pub use atom::{atoms, Atom};
pub use document::{
    Node as NodeRecord, DEFAULT_MAX_DEPTH, AttrRef, Doctype, Document, DomError, MemoryReport, Namespace, NodeId, NodeKind, QuirksMode, ValueMode,
};
pub use iter::{Ancestors, Children, Descendants, SiblingIndexer};
pub use editing::{
    all_of, caret_near, clean_html, copy_html, editing_host, is_editing_command, reach, step, copy_text, Command as EditCommand,
    Done as Edited, Editing, Host as EditingHost, Seen, Step as EditStep, Tree as EditTree,
};
pub use live::{
    Boundary, IteratorId, IteratorWalk, RangeError, RangeId, Selection, SelectionDirection, StaticRange,
};
pub use mutation::{Mutation, MutationKind};
pub use parse::{
    parse_html, parse_html_limited, parse_html_with, Fragment, HtmlParser, LimitHit, ParseLimits,
    ParseOptions, ParseReport, Progress,
};
pub use serialize::{serialize, HtmlOptions};
pub use shadow::{
    EventPath, EventPathEntry, FlatChildren, FlatDescendants, ShadowRootInfo, ShadowRootInit,
    ShadowRootMode, SlotAssignment,
};
pub use walk::{position, Filter, Go, Step, TreeWalk};
pub use xml::{
    parse_document, parse_document_limited, parse_xml, parse_xml_text, DocumentType, XmlDocument,
    XmlError,
};
pub use xml_write::{serialize_xml, serialize_xml_checked, NotWellFormed};
#[doc(hidden)]
pub use tokenizer::{tokenize_for_tests, TestToken};
