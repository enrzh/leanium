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
use crate::strings::with_str;

/// What a name of a document takes beside its text, see
/// `lean_dom::Document::name_bytes`.
pub(crate) const NAME_COST: usize = 16;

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
    /// Bytes of different names of elements and attributes, of ids and classes,
    /// and of what live collections were asked for. Script gets no new names
    /// beyond that. The document forgets ids and classes that are not in use
    /// before, but no other names.
    pub names: usize,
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
            names: 256 << 20,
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
    /// Nor if there are too many names already, as it may bring more.
    /// Returns how many were counted.
    pub fn may_parse(&mut self, html: &str) -> Option<usize> {
        if !self.has_name_room() {
            return None;
        }
        let most = self.limits.nodes_per_task;
        crate::markup::estimate(html, most).filter(|&nodes| self.may_create(nodes))
    }

    /// Bytes that new names may still take.
    #[inline]
    pub fn name_room(&self) -> usize {
        let used = self.doc.name_bytes().saturating_add(self.collections.arg_bytes());
        self.limits.names.saturating_sub(used)
    }

    /// Has the document forget the names that are not in use, before one is
    /// refused. Atoms from `peek_atom` are of no use after that. As it is a walk
    /// over the whole document, the next is only after there are more names by
    /// an eighth of the limit. Returns whether it is worth another look.
    #[cold]
    fn forget_names(&mut self) -> bool {
        let (left, sweeps) = self.names_left;
        // If it has forgotten some by itself since, that says nothing.
        let left = if sweeps == self.doc.name_sweeps() { left } else { 0 };
        if self.doc.name_bytes() < left.saturating_add(self.limits.names / 8) {
            return false;
        }
        self.doc.forget_names();
        self.names_left = (self.doc.name_bytes(), self.doc.name_sweeps());
        true
    }

    /// Whether there is room for `bytes` of new names, or can be made.
    #[inline]
    pub fn has_room_for(&mut self, bytes: usize) -> bool {
        bytes <= self.name_room() || self.forget_names() && bytes <= self.name_room()
    }

    /// Whether there is any room for names, for what may bring some.
    #[inline]
    pub fn has_name_room(&mut self) -> bool {
        self.has_room_for(1)
    }

    /// Whether the document may get these names, which it then keeps. It may if
    /// it has them.
    pub fn may_name(&mut self, names: &[&str]) -> bool {
        self.fits_names(names) || self.forget_names() && self.fits_names(names)
    }

    fn fits_names(&self, names: &[&str]) -> bool {
        let size = |name: &&str| name.len() + NAME_COST;
        let room = self.name_room();
        names.iter().map(size).sum::<usize>() <= room || {
            let new = names.iter().filter(|name| self.doc.peek_atom(name).is_none());
            new.map(size).sum::<usize>() <= room
        }
    }
}

/// The exception if [`State::may_name`] says no.
pub(crate) const TOO_MANY_NAMES: (&str, &str) = ("QuotaExceededError", "the document has too many names");

#[cold]
pub(crate) fn throw_too_many_names(scope: &mut v8::PinScope) {
    throw_dom(scope, TOO_MANY_NAMES.0, TOO_MANY_NAMES.1);
}

/// [`State::may_name`] for a string of script; throws if not. `lower` tells
/// whether the name will be in lower case.
#[inline]
pub(crate) fn may_name(
    scope: &mut v8::PinScope,
    name: v8::Local<v8::String>,
    lower: impl FnOnce(&State) -> bool,
) -> bool {
    let ok = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        // A unit of UTF-16 is at most three bytes.
        name.length() * 3 + NAME_COST <= state.name_room() || {
            let lower = lower(state);
            with_str(scope, name, |name| match lower {
                true => state.may_name(&[&name.to_ascii_lowercase()]),
                false => state.may_name(&[name]),
            })
        }
    };
    if !ok {
        throw_too_many_names(scope);
    }
    ok
}

/// Throws because [`State::may_create`] or [`State::may_parse`] said no.
#[cold]
pub(crate) fn throw_too_many_nodes(scope: &mut v8::PinScope) {
    let names = ffi::shared(scope).state.try_borrow().is_ok_and(|s| s.name_room() == 0);
    if names {
        return throw_too_many_names(scope);
    }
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
