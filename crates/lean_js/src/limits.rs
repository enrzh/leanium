//! Bounds on what one page may use. Beyond them script gets an exception; the
//! process never aborts for lack of a check here.
//!
//! A full heap ends the script that filled it, and so does machine code that
//! comes near the 256 MB of addresses that V8 has for that (see `watch_code`
//! in `ffi`).
//!
//! What stays open: V8 ends the process, without asking, when one call makes an
//! array of more than 2^27 - 1 elements in one piece. `split` and `match` do
//! with a string that long (134 MB, in 0.05 s), `replace` with a function or
//! groups, and so do `[...x]` and `f(...x)` for a typed array or an array with
//! holes, which are syntax and no functions that could be replaced. A check in
//! front of the three string methods would cost 30 to 50 ns a call, two to four
//! times what short strings take, and leave the others. The array is refused
//! before memory is asked for, so no heap limit helps. Only a V8 with another
//! limit or a process per site would.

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
    /// DOM nodes in existence, in the document or not, and those that are gone
    /// but whose place cannot be used again yet.
    pub nodes: usize,
    /// Length of one string that script hands to the engine, in UTF-16 units. Those
    /// up to 1024 always pass.
    pub string: usize,
    /// Bytes of source text compiled for the page, all scripts together.
    pub script_source: usize,
    /// Workers at a time.
    pub workers: usize,
    /// Bytes the V8 heap of a worker may grow to; one that needs more is
    /// ended. Its array buffers may take twice as much.
    pub worker_heap: usize,
    /// WebSockets at a time, those of workers included.
    pub sockets: usize,
    /// Bytes of one message on a WebSocket, in either direction.
    pub socket_message: usize,
    /// Bytes on a WebSocket that wait for script to take them, and as many
    /// that wait for the host to send them. A connection with more ends.
    pub socket_queue: usize,
    /// Canvases with pixels at a time, bitmaps and patterns included.
    pub canvases: usize,
    /// Width and height of a canvas. One that is larger, or has too many
    /// pixels, has none, as in other browsers: nothing is drawn in it.
    pub canvas_side: usize,
    /// Pixels of one canvas, at four bytes each.
    pub canvas_pixels: usize,
    /// Pixels of all canvases of a page.
    pub canvas_total_pixels: usize,
    /// Lines and curves in one path of a canvas.
    pub canvas_path: usize,
    /// Frames at a time, at all levels together.
    pub frames: usize,
    /// Bytes in all IndexedDB databases of an origin that the host keeps.
    pub databases: usize,
    /// The same for those that are in memory.
    pub databases_in_memory: usize,
    /// Bytes of changes that a transaction may collect before it commits, large
    /// values not included.
    pub transaction: usize,
    /// Bytes of one value in a database.
    pub database_value: usize,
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
            workers: 16,
            worker_heap: 256 << 20,
            sockets: 200,
            socket_message: 64 << 20,
            socket_queue: 128 << 20,
            canvases: 10_000,
            canvas_side: 32_767,
            canvas_pixels: 1 << 26,
            canvas_total_pixels: 1 << 27,
            canvas_path: 1 << 20,
            frames: 500,
            databases: 1 << 30,
            databases_in_memory: 128 << 20,
            transaction: 256 << 20,
            database_value: 256 << 20,
        }
    }
}

impl State {
    /// Whether script may make this many more nodes; counts them if so.
    #[inline]
    pub fn may_create(&mut self, nodes: usize) -> bool {
        let made = self.created.saturating_add(nodes);
        let ok = made <= self.limits.nodes_per_task
            && (self.doc.node_count() + self.doc.held_count()).saturating_add(nodes) <= self.limits.nodes;
        if ok {
            self.created = made;
        }
        ok
    }

    /// Whether markup may be parsed: not if that makes too many nodes, or
    /// takes too long, as nothing can stop the parser.
    /// Returns how many were counted.
    pub fn may_parse(&mut self, html: &str) -> Option<usize> {
        let most = self.limits.nodes_per_task;
        crate::markup::estimate(html, most).filter(|&nodes| self.may_create(nodes))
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
    let shared = ffi::shared(scope);
    if shared.state.borrow_mut().may_create(nodes) {
        return true;
    }
    // Many of them may be garbage. After a collection that did not help, the
    // condition is false until new ones have piled up.
    let worth_it = {
        let state = shared.state.borrow();
        state.wrappers.detached * 2 > state.collect_at
    };
    if worth_it {
        crate::collect::collect(scope);
        if shared.state.borrow_mut().may_create(nodes) {
            return true;
        }
    }
    throw_too_many_nodes(scope);
    false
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
