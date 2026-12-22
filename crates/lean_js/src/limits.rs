//! Bounds on what one page may use. Beyond them script gets an exception; the
//! process never aborts for lack of a check here.

use crate::bindings::throw_dom;
use crate::ffi;
use crate::state::State;

/// Limits of a page. All are far above what real pages need.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JsLimits {
    /// Timers waiting at a time, and as many animation frame callbacks.
    pub timers: usize,
    /// Requests of `fetch` and `XMLHttpRequest` in flight.
    pub fetches: usize,
    /// DOM nodes that one task may make.
    pub nodes_per_task: usize,
    /// DOM nodes in existence, in the document or not.
    pub nodes: usize,
    /// Length of one string that script hands to the engine, in UTF-16 units.
    pub string: usize,
    /// Bytes of source text compiled for the page, all scripts together.
    pub script_source: usize,
}

impl Default for JsLimits {
    fn default() -> Self {
        JsLimits {
            timers: 50_000,
            fetches: 1_000,
            nodes_per_task: 2_000_000,
            nodes: 8_000_000,
            string: 64 << 20,
            script_source: 256 << 20,
        }
    }
}

impl State {
    /// Whether script may make this many more nodes; counts them if so.
    #[inline]
    pub fn may_create(&mut self, nodes: usize) -> bool {
        let made = self.created.saturating_add(nodes);
        let ok = made <= self.limits.nodes_per_task
            && self.doc.node_count().saturating_add(nodes) <= self.limits.nodes;
        if ok {
            self.created = made;
        }
        ok
    }

    /// Whether markup may be parsed. No tag makes more than an element and the
    /// text after it, so this counts the tags; what misnested formatting
    /// elements add is counted afterwards.
    pub fn may_parse(&mut self, html: &str) -> bool {
        // Short markup, by far the most common, is not worth counting twice.
        let tags = if html.len() < 256 {
            html.len() / 4
        } else {
            html.bytes().filter(|&b| b == b'<').count()
        };
        self.may_create(tags * 2 + 1)
    }
}

/// Throws because [`State::may_create`] said no.
#[cold]
pub(crate) fn throw_too_many_nodes(scope: &mut v8::PinScope) {
    throw_dom(scope, "QuotaExceededError", "too many DOM nodes");
}

/// Reserves nodes; throws and returns false if there are too many.
#[inline]
pub(crate) fn reserve_nodes(scope: &mut v8::PinScope, nodes: usize) -> bool {
    let ok = ffi::shared(scope).state.borrow_mut().may_create(nodes);
    if !ok {
        throw_too_many_nodes(scope);
    }
    ok
}

/// Counts source text about to be compiled; false if the page had its share.
pub(crate) fn may_compile(isolate: &v8::Isolate, bytes: usize) -> bool {
    let state = &mut *ffi::shared(isolate).state.borrow_mut();
    let total = state.source_bytes.saturating_add(bytes);
    let ok = total <= state.limits.script_source;
    if ok {
        state.source_bytes = total;
    }
    ok
}

/// The message for source text over the limit.
pub(crate) const TOO_MUCH_SOURCE: &str = "the page has loaded too much script";
