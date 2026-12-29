//! The quick path of hot getters and methods.
//!
//! A call from JavaScript into an ordinary V8 callback opens a scope, looks up
//! the isolate's data through the API and makes a handle for each value it
//! touches; the work itself, a few loads, is the smaller part. The functions
//! here answer straight from the call frame when everything they need exists
//! already: the result has a wrapper, the name and the value are in the string
//! caches. Otherwise they return `None` and [`ffi::quick`](crate::ffi::quick)
//! calls the full callback in `bindings`, which also fills the caches.
//!
//! They cannot reach the isolate, so they can neither allocate nor run
//! script, and there are no interfaces to complete afterwards.
//!
//! Each is used in one place, [`ffi::quick`](crate::ffi::quick), and always
//! inlined there: left to itself, the compiler decides anew with every change
//! elsewhere in the crate, which made some a fifth slower.

use lean_dom::{atoms, Atom, NodeId, NodeKind};

use crate::collections::{self, Key, Kind};
use crate::ffi::Quick;
use crate::state::State;

type Answer = Option<()>;

/// Returns a node that has a wrapper, or `null`.
#[inline(always)]
fn node_answer(q: Quick, state: &State, node: Option<NodeId>) -> Answer {
    match node {
        Some(node) => q.set(state.wrappers.get(node)?),
        None => q.set_null(),
    }
    Some(())
}

macro_rules! nodes {
    ($($name:ident = |$doc:ident, $node:ident| $body:expr;)*) => {$(
        #[inline(always)]
        pub(crate) fn $name(q: Quick) -> Answer {
            let $node = q.node()?;
            let state = &*q.shared().state.try_borrow().ok()?;
            let $doc = &state.doc;
            node_answer(q, state, $body)
        }
    )*};
}

nodes! {
    parent = |doc, n| doc.parent(n);
    parent_element = |doc, n| doc.parent_element(n);
    first_child = |doc, n| doc.first_child(n);
    last_child = |doc, n| doc.last_child(n);
    previous_sibling = |doc, n| doc.prev_sibling(n);
    next_sibling = |doc, n| doc.next_sibling(n);
    first_element_child = |doc, n| doc.first_element_child(n);
    last_element_child = |doc, n| doc.last_element_child(n);
    next_element_sibling = |doc, n| doc.next_element_sibling(n);
    previous_element_sibling = |doc, n| doc.prev_element_sibling(n);
}

/// Of the document of the window, as long as there are no others.
#[inline(always)]
fn of_document(q: Quick, find: impl Fn(&State) -> Option<NodeId>) -> Answer {
    q.node()?;
    let state = &*q.shared().state.try_borrow().ok()?;
    if !state.inert.is_empty() {
        return None;
    }
    node_answer(q, state, find(state))
}

#[inline(always)]
pub(crate) fn document_element(q: Quick) -> Answer {
    of_document(q, |s| s.doc.document_element())
}

#[inline(always)]
pub(crate) fn body(q: Quick) -> Answer {
    of_document(q, |s| crate::bindings::section(s, s.doc.root(), &[atoms::BODY, atoms::FRAMESET]))
}

#[inline(always)]
pub(crate) fn owner_document(q: Quick) -> Answer {
    let node = q.node()?;
    let state = &*q.shared().state.try_borrow().ok()?;
    if !state.inert.is_empty() {
        return None;
    }
    let root = state.doc.root();
    node_answer(q, state, Some(root).filter(|&d| d != node))
}

#[inline(always)]
pub(crate) fn node_type(q: Quick) -> Answer {
    let node = q.node()?;
    let state = q.shared().state.try_borrow().ok()?;
    if !state.inert.is_empty() && state.inert.contains_key(&node) {
        return None;
    }
    q.set_int(state.doc.node_type(node) as i32);
    Some(())
}

#[inline(always)]
pub(crate) fn node_name(q: Quick) -> Answer {
    let node = q.node()?;
    let state = q.shared().state.try_borrow().ok()?;
    if !state.doc.is_html_element(node) || state.doc.prefix(node).is_some() || state.keeps_case(node) {
        return None;
    }
    q.set(state.strings.known_tag(state.doc.tag(node)?)?);
    Some(())
}

#[inline(always)]
pub(crate) fn local_name(q: Quick) -> Answer {
    let node = q.node()?;
    let state = q.shared().state.try_borrow().ok()?;
    q.set(state.strings.known_value(state.doc.tag_name(node)?)?);
    Some(())
}

/// Returns a text whose V8 string is cached.
#[inline(always)]
fn text_answer(q: Quick, state: &State, text: &str) -> Answer {
    if text.is_empty() {
        q.set_empty_string();
    } else {
        q.set(state.strings.known_value(text)?);
    }
    Some(())
}

#[inline(always)]
pub(crate) fn data(q: Quick) -> Answer {
    let node = q.node()?;
    let state = &*q.shared().state.try_borrow().ok()?;
    if state.doc.raw_data(node).is_some() {
        return None;
    }
    match state.doc.text(node) {
        Some(text) => text_answer(q, state, text),
        None => {
            q.set_null();
            Some(())
        }
    }
}

#[inline(always)]
pub(crate) fn text_content(q: Quick) -> Answer {
    let node = q.node()?;
    let state = &*q.shared().state.try_borrow().ok()?;
    let doc = &state.doc;
    if state.is_document(node) {
        return None;
    }
    let target = match doc.kind(node)? {
        NodeKind::Text | NodeKind::Comment => node,
        NodeKind::Element | NodeKind::DocumentFragment => match doc.first_child(node) {
            None => return text_answer(q, state, ""),
            Some(only) if doc.is_text(only) && doc.next_sibling(only).is_none() => only,
            Some(_) => return None,
        },
        NodeKind::Document | NodeKind::Doctype => return None,
    };
    if doc.raw_data(target).is_some() {
        return None;
    }
    let text = doc.text(target)?;
    text_answer(q, state, text)
}

/// Setting the text that is there already, which user interfaces do a lot.
#[inline(always)]
pub(crate) fn set_text_content(q: Quick) -> Answer {
    let node = q.node()?;
    let state = &*q.shared().state.try_borrow().ok()?;
    // Not worth a look if the last text was a new one. Others may have to
    // hear of it.
    if !state.strings.same_text || state.observers.active() || !state.ranges.is_empty() {
        return None;
    }
    let target = state.reusable_text(node)?;
    if state.doc.raw_data(target).is_some() {
        return None;
    }
    let old = state.doc.text(target)?;
    let same = state.strings.known_value(old)?;
    (same.word(&q) == q.arg(0)?).then_some(())
}

#[inline(always)]
pub(crate) fn is_connected(q: Quick) -> Answer {
    let node = q.node()?;
    let state = q.shared().state.try_borrow().ok()?;
    let connected = state.index.known_connected(node)?;
    if !connected && !state.inert.is_empty() {
        return None;
    }
    q.set_bool(connected);
    Some(())
}

#[inline(always)]
pub(crate) fn has_child_nodes(q: Quick) -> Answer {
    let node = q.node()?;
    let state = q.shared().state.try_borrow().ok()?;
    q.set_bool(state.doc.first_child(node).is_some());
    Some(())
}

#[inline(always)]
pub(crate) fn has_attributes(q: Quick) -> Answer {
    let node = q.node()?;
    let state = q.shared().state.try_borrow().ok()?;
    q.set_bool(state.doc.attrs(node).len() > 0);
    Some(())
}

#[inline(always)]
fn reflect(q: Quick, name: Atom) -> Answer {
    let node = q.node()?;
    let state = &*q.shared().state.try_borrow().ok()?;
    if name == atoms::ID && state.doc.raw_id(node).is_some() {
        return None;
    }
    text_answer(q, state, state.doc.attr(node, name).unwrap_or(""))
}

#[inline(always)]
pub(crate) fn id(q: Quick) -> Answer {
    reflect(q, atoms::ID)
}

#[inline(always)]
pub(crate) fn class_name(q: Quick) -> Answer {
    reflect(q, atoms::CLASS)
}

/// The attribute the first argument names, or `Some(None)` if there is none.
#[inline(always)]
fn attribute<'s>(q: Quick, state: &'s State) -> Option<Option<&'s str>> {
    let node = q.node()?;
    let name = state.strings.known_atom(&q, &state.doc, q.arg(0)?)?;
    if name == atoms::ID && state.doc.raw_id(q.node()?).is_some() {
        return None;
    }
    let value = state.doc.attr(node, name);
    // Another may have this name too, and outside HTML also one with a prefix.
    let sure = !state.doc.has_rare_names(node) && (value.is_some() || state.doc.is_html_element(node));
    sure.then_some(value)
}

/// The same for one without a namespace.
#[inline(always)]
fn own<'s>(q: Quick, state: &'s State) -> Option<Option<&'s str>> {
    let name = state.strings.known_atom(&q, &state.doc, q.arg(0)?)?;
    if name == atoms::ID && state.doc.raw_id(q.node()?).is_some() {
        return None;
    }
    Some(state.doc.attr(q.node()?, name))
}

#[inline(always)]
pub(crate) fn get_attribute(q: Quick) -> Answer {
    let state = &*q.shared().state.try_borrow().ok()?;
    nullable(q, state, attribute(q, state)?)
}

#[inline(always)]
pub(crate) fn own_attribute(q: Quick) -> Answer {
    let state = &*q.shared().state.try_borrow().ok()?;
    nullable(q, state, own(q, state)?)
}

#[inline(always)]
fn nullable(q: Quick, state: &State, value: Option<&str>) -> Answer {
    match value {
        Some(value) => text_answer(q, state, value),
        None => {
            q.set_null();
            Some(())
        }
    }
}

/// Setting the value that is there already.
#[inline(always)]
pub(crate) fn set_attribute(q: Quick) -> Answer {
    let state = &*q.shared().state.try_borrow().ok()?;
    set_same(q, state, attribute(q, state)??)
}

#[inline(always)]
pub(crate) fn set_own_attribute(q: Quick) -> Answer {
    let state = &*q.shared().state.try_borrow().ok()?;
    set_same(q, state, own(q, state)??)
}

#[inline(always)]
fn set_same(q: Quick, state: &State, old: &str) -> Answer {
    // Not worth a look if the last value was a new one. A policy may have to
    // refuse what is there.
    if !state.strings.same_attribute || state.policy.on || state.hears_of_attributes() {
        return None;
    }
    let same = state.strings.known_value(old)?;
    if same.word(&q) != q.arg(1)? {
        return None;
    }
    // What an element loads is loaded again.
    let name = state.strings.known_atom(&q, &state.doc, q.arg(0)?)?;
    (!state.clears_target(name, old) && !crate::media::is_source(state.doc.tag(q.node()?), name)).then_some(())
}

#[inline(always)]
pub(crate) fn has_attribute(q: Quick) -> Answer {
    let state = q.shared().state.try_borrow().ok()?;
    q.set_bool(attribute(q, &state)?.is_some());
    Some(())
}

#[inline(always)]
pub(crate) fn get_element_by_id(q: Quick) -> Answer {
    let node = q.node()?;
    let state = &*q.shared().state.try_borrow().ok()?;
    let id = state.strings.known_atom(&q, &state.doc, q.arg(0)?)?;
    if node != state.doc.root() || id == Atom::EMPTY || state.doc.atom_str(id).contains(char::REPLACEMENT_CHARACTER) {
        return None;
    }
    node_answer(q, state, state.index.known_id(id)?)
}

#[inline(always)]
fn collection(q: Quick, kind: Kind) -> Answer {
    let key = Key {
        root: q.node()?,
        kind,
        arg: 0,
    };
    let state = q.shared().state.try_borrow().ok()?;
    q.set(state.collections.cached_object(key)?);
    Some(())
}

#[inline(always)]
pub(crate) fn child_nodes(q: Quick) -> Answer {
    collection(q, Kind::ChildNodes)
}

#[inline(always)]
pub(crate) fn children(q: Quick) -> Answer {
    collection(q, Kind::Children)
}

#[inline(always)]
pub(crate) fn length(q: Quick) -> Answer {
    let key = Key::from_fields(|i| q.field(i))?;
    let state = q.shared().state.try_borrow().ok()?;
    q.set_int(
        i32::try_from(collections::known_length(&state, key)?)
            .ok()
            .filter(|&n| n < 1 << 30)?,
    );
    Some(())
}

/// `classToken(element, token, 0)`: whether the element has the class.
#[inline(always)]
pub(crate) fn class_token(q: Quick) -> Answer {
    if q.arg(2)?.small_integer() != Some(0) {
        return None;
    }
    let state = q.shared().state.try_borrow().ok()?;
    let node = q.node_arg(&state, 0)?;
    let class = state.strings.known_atom(&q, &state.doc, q.arg(1)?)?;
    q.set_bool(state.doc.has_class(node, class));
    Some(())
}
