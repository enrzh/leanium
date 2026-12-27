//! Shared named properties and the legacy caller of HTMLAllCollection.

use super::*;

/// An array index is a canonical decimal string strictly below 2^32 - 1.
pub(super) fn index(name: &str) -> Option<u32> {
    if name.len() > 10 || name.starts_with('+') || (name.len() > 1 && name.starts_with('0')) {
        return None;
    }
    name.parse::<u32>().ok().filter(|&i| i != u32::MAX)
}

pub(super) enum Entry {
    One(NodeId),
    Several(Key),
}

pub(super) fn entry_named(state: &mut State, key: Key, name: &str) -> Option<Entry> {
    if name.is_empty() {
        return None;
    }
    collections::with_document_nodes(state, key, |doc, nodes| {
        let mut hits = nodes
            .iter()
            .copied()
            .filter(|&n| collections::matches_name(doc, n, key.kind, name));
        let first = hits.next()?;
        Some(if key.kind == Kind::All && hits.next().is_some() {
            Entry::Several(key)
        } else {
            Entry::One(first)
        })
    })
}

/// Only intern names that actually need a live subcollection. Queries and
/// failed lookups should never grow the table.
pub(super) fn return_entry(
    scope: Scope,
    holder: v8::Local<v8::Object>,
    name: v8::Local<v8::String>,
    entry: Option<Entry>,
    mut rv: Ret,
) {
    match entry {
        Some(Entry::Several(key)) => {
            let Some(root) = holder
                .get_internal_field(scope, collections::FIELDS - 1)
                .and_then(|v| v8::Local::<v8::Value>::try_from(v).ok())
            else {
                return;
            };
            let arg = {
                let state = &mut *ffi::shared(scope).state.borrow_mut();
                with_str(scope, name, |s| collections::arg(state, s))
            };
            let Some(arg) = arg else {
                return throw_too_many_names(scope);
            };
            return_collection_of(
                scope,
                root,
                rv,
                Key {
                    kind: Kind::AllNamed,
                    arg,
                    ..key
                },
            );
        }
        Some(Entry::One(node)) => {
            let state = &mut *ffi::shared(scope).state.borrow_mut();
            return_node(scope, &mut rv, state, Some(node));
        }
        None => rv.set_null(),
    }
}

/// Both the legacy caller and item take an optional DOMString. namedItem
/// always looks up a name, even for "0".
pub(super) fn item(scope: Scope, args: Args, mut rv: Ret) {
    if args.is_construct_call() {
        return illegal_constructor(scope, args, rv);
    }
    let holder = args.this();
    if !ffi::is_collection(holder) {
        return throw_type_error(scope, "Illegal invocation");
    }
    if args.get(0).is_undefined() {
        return rv.set_null();
    }
    let Some(name) = to_js_string(scope, args.get(0)) else {
        return;
    };
    let Some(key) = Key::load(holder) else {
        return;
    };
    let found = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        with_str(scope, name, |s| match index(s) {
            Some(i) => collections::item(state, key, i).map(Entry::One),
            None => entry_named(state, key, s),
        })
    };
    return_entry(scope, holder, name, found, rv);
}
