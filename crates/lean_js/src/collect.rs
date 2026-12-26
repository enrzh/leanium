//! Freeing detached trees that script can no longer reach.
//!
//! The rule is the one of the DOM standard's object graph: a detached tree
//! lives as long as any of its nodes is reachable, because script can walk
//! from that node to all others. V8 only knows the wrapper objects, so for
//! one GC the wrappers of each detached tree are linked to each other and held
//! weakly. Whatever survives was reachable.

use std::rc::Rc;

use lean_dom::{NodeId, NodeKind};

use crate::ffi::{self, Slot};
use crate::node::subtree;
use crate::state::{Shared, State, MIN_COLLECT};

struct Candidate {
    root: NodeId,
    nodes: Vec<NodeId>,
    wrapped: Vec<(NodeId, v8::Weak<v8::Object>)>,
}

/// Runs a pass if enough detached wrappers have piled up. Called where new
/// nodes are created, so that one long task cannot grow without bound.
#[inline]
pub(crate) fn maybe_collect(scope: &mut v8::PinScope) {
    let shared = ffi::shared(scope);
    let due = {
        let state = shared.state.borrow();
        state.wrappers.detached >= state.collect_at
    };
    if due {
        collect(scope);
    }
}

/// One collection pass. O(nodes in the arena) plus a full V8 GC.
pub(crate) fn collect(scope: &mut v8::PinScope) {
    let shared = ffi::shared(scope);
    let candidates = {
        // The handles made here must be gone before the GC runs.
        v8::scope!(let scope, scope);
        prepare(scope, &mut shared.state.borrow_mut())
    };
    scope.low_memory_notification();
    finish(scope, shared, candidates);
}

/// The same for several documents, with a single GC.
pub(crate) fn collect_all(scope: &mut v8::PinScope, all: &[Rc<Shared>]) {
    let candidates: Vec<_> = {
        v8::scope!(let scope, scope);
        let documents = all.iter();
        documents
            .map(|s| prepare(scope, &mut s.state.borrow_mut()))
            .collect()
    };
    scope.low_memory_notification();
    for (shared, candidates) in all.iter().zip(candidates) {
        finish(scope, shared, candidates);
    }
}

/// After the GC: frees the trees that nothing holds.
fn finish(scope: &mut v8::PinScope, shared: &Shared, candidates: Vec<Candidate>) {
    crate::canvas::sweep(shared);
    crate::media::sweep(shared);
    let state = &mut *shared.state.borrow_mut();
    state.decoders.sweep();
    let freed = state.collections.sweep();
    scope.adjust_amount_of_external_allocated_memory(-freed);
    v8::scope!(let scope, scope);
    let link = link_key(scope);
    for tree in candidates {
        let mut alive = false;
        for (node, weak) in &tree.wrapped {
            if let Some(object) = weak.to_local(scope) {
                alive = true;
                object.delete_private(scope, link);
                state.wrappers.insert(*node, Slot::new(scope, object));
                state.wrappers.detached += 1;
            }
        }
        if !alive {
            state.free(tree.root, &tree.nodes);
        }
    }
    state.wrappers.shrink();
    state.collect_at = (state.wrappers.detached * 2).max(MIN_COLLECT);
}

fn link_key<'s>(scope: &v8::PinScope<'s, '_, ()>) -> v8::Local<'s, v8::Private> {
    let name = crate::strings::js_name(scope, "lean_js.tree");
    v8::Private::for_api(scope, Some(name))
}

/// Frees unwrapped detached trees and turns the others into candidates.
fn prepare(scope: &mut v8::PinScope, state: &mut State) -> Vec<Candidate> {
    let mut candidates = Vec::new();
    state.collections.drop_caches(scope);
    let freed = state.collections.sweep();
    scope.adjust_amount_of_external_allocated_memory(-freed);
    // Computes connectedness if that has not happened yet.
    state.is_connected(state.doc.root());
    let mut listed = state.collections.listed();
    listed.extend(
        state
            .pinned
            .iter()
            .chain(&state.running)
            .chain(&state.kept)
            .chain(state.editing.held())
            .copied(),
    );
    state.observers.held_nodes(&mut listed);
    state.ranges.held_nodes(&mut state.doc, &mut listed);
    listed.extend(state.index.reactions.iter().map(|r| r.node()));
    let link = link_key(scope);
    let mut index = 0;
    while index + 1 < state.doc.node_capacity() {
        index += 1;
        let Some(root) = NodeId::from_index(index) else {
            break;
        };
        let doc = &state.doc;
        let detached_root = doc.parent(root).is_none()
            && doc.kind(root).is_some_and(|k| k != NodeKind::Document)
            && doc.template_host(root).is_none()
            // These are in the tree of their host.
            && !doc.is_shadow_root(root);
        if !detached_root {
            continue;
        }
        let mut nodes = Vec::new();
        subtree(doc, root, &mut nodes);
        if !listed.is_empty() && nodes.iter().any(|n| listed.contains(n)) {
            continue;
        }
        if state.parsing.as_ref().is_some_and(|p| p.holds_any(&nodes)) {
            continue;
        }
        let handles: Vec<_> = nodes
            .iter()
            .filter_map(|&n| Some((n, state.wrappers.take(n)?.into_global(scope))))
            .collect();
        if handles.is_empty() {
            state.free(root, &nodes);
            continue;
        }
        state.wrappers.detached = state.wrappers.detached.saturating_sub(handles.len());
        v8::scope!(let scope, scope);
        if handles.len() > 1 {
            let objects: Vec<v8::Local<v8::Value>> = handles
                .iter()
                .map(|(_, g)| v8::Local::new(scope, g).into())
                .collect();
            let all = v8::Array::new_with_elements(scope, &objects);
            for (_, g) in &handles {
                v8::Local::new(scope, g).set_private(scope, link, all.into());
            }
        }
        candidates.push(Candidate {
            root,
            nodes,
            wrapped: handles
                .into_iter()
                .map(|(n, g)| (n, v8::Weak::new(scope, g)))
                .collect(),
        });
    }
    candidates
}
