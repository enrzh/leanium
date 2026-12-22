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
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod atom;
mod document;
mod encoding;
mod guard;
mod iter;
mod mutation;
mod parse;
mod serialize;
mod simple;
mod sink;
mod storage;

pub use atom::{atoms, Atom};
pub use document::{
    Node as NodeRecord, DEFAULT_MAX_DEPTH, AttrRef, Doctype, Document, DomError, MemoryReport, Namespace, NodeId, NodeKind, QuirksMode,
};
pub use iter::{Ancestors, Children, Descendants, SiblingIndexer};
pub use mutation::{Mutation, MutationKind};
pub use parse::{
    parse_html, parse_html_limited, parse_html_with, Fragment, HtmlParser, LimitHit, ParseLimits,
    ParseOptions, ParseReport, Progress,
};
pub use serialize::serialize;
