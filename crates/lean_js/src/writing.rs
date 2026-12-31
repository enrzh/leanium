//! `document.open`, `write` and `close` on a document that the embedder does
//! not parse: an empty frame, or one that has loaded. The runtime then has a
//! parser of its own, from `open` to `close`.
//!
//! While the embedder parses, `write` goes to its parser, see `web.rs`.

use std::mem::swap;

use lean_dom::{atoms, Document, HtmlParser, Namespace, NodeId, ParseLimits, ParseOptions, Progress, QuirksMode};

use crate::bindings::{add_native, has_handler, wrap, Args, Ret, Scope, Natives};
use crate::event_loop;
use crate::fastmap::FastSet;
use crate::ffi;
use crate::frames;
use crate::limits::throw_too_many_nodes;
use crate::parsing::{Parsing, MAX_WRITE_DEPTH};
use crate::policy;
use crate::scripts::{run_written, script_kind, settle, ScriptKind};
use crate::state::Shared;
use crate::strings::{js_str, to_text};

/// The parser of a document that script writes.
struct Writer {
    parser: HtmlParser,
    /// How many scripts of the written text are running.
    depth: u32,
    /// The external script that the parser waits for.
    blocked: Option<NodeId>,
    /// Scripts with `defer`, for the end.
    deferred: Vec<NodeId>,
    /// `close` has been called.
    closing: bool,
    /// An interrupt came before the parser was through with the text it has,
    /// see [`go_on`].
    cut: bool,
}

/// How far a document is that script has opened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    /// Script has not opened it. The embedder says when it has loaded.
    #[default]
    Unopened,
    /// `close` has yet to come.
    Open,
    /// It is parsed; `DOMContentLoaded` waits for deferred scripts.
    Parsed,
    /// `load` waits for scripts and style sheets.
    Ready,
    Loaded,
}

/// What a document knows about being written.
#[derive(Default)]
pub(crate) struct Writing {
    writer: Option<Writer>,
    stage: Stage,
    /// Whether a task for the next stage is queued.
    queued: bool,
    /// Changes with each `open`, so that what was going on before ends.
    stamp: u32,
    /// What the embedder was loading at `open`, which nobody waits for.
    before: FastSet<NodeId>,
}

impl Writing {
    /// For another document.
    pub fn clear(&mut self) {
        let stamp = self.stamp.wrapping_add(1);
        *self = Writing {
            stamp,
            ..Writing::default()
        };
    }

    /// Whether the embedder's word on loading does not count, as the document
    /// it is about is gone.
    pub fn is_opened(&self) -> bool {
        self.stage != Stage::Unopened
    }
}

/// Whether nothing that was requested since `open` is still loading.
fn is_settled(shared: &Shared) -> bool {
    let state = shared.state.borrow();
    let writing = shared.written.borrow();
    state.pinned.iter().all(|n| writing.before.contains(n))
}

/// Whether the first argument is the document that the current state is of; an
/// exception if not. These functions change the whole document, so they are
/// told which one, and the check of a text is that of the same document.
pub(crate) fn is_told(scope: &mut v8::PinScope, args: &Args) -> bool {
    let told = crate::bindings::node_arg(scope, args.get(0));
    let right = told == Some(ffi::shared(scope).state.borrow().doc.root());
    if !right {
        crate::bindings::throw_type_error(scope, "Illegal invocation");
    }
    right
}

/// `mayOpen(document)`: whether `document.open` has an effect, and the URL that the
/// document gets then: that of the document whose script calls. `null` while a
/// parser waits for the running script.
fn may_open(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_null();
    if !is_told(scope, &args) {
        return;
    }
    let shared = ffi::shared(scope);
    {
        let state = shared.state.borrow();
        let writing = shared.written.borrow();
        let waits = match &writing.writer {
            Some(writer) => writer.depth > 0,
            // A page that an embedder loads without a parser that stops still
            // counts as being parsed.
            None => {
                state.parsing.is_some()
                    || state.ready_state == "loading" && state.current_script.is_some()
            }
        };
        if waits {
            return;
        }
    }
    let other = frames::caller(scope).filter(|c| c.place.id != shared.place.id);
    let url = match other {
        None => shared.state.borrow().url.clone(),
        Some(other) => {
            let url = other.state.borrow().url.clone();
            url.split('#').next().unwrap_or_default().to_owned()
        }
    };
    rv.set(js_str(scope, &url).into());
}

/// `heardNodes()`: the nodes of the document that can have listeners, which are
/// those with a wrapper, and those with an attribute for a handler. The events
/// of such attributes follow each as text.
fn heard_nodes(scope: Scope, _args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    let state = &mut *shared.state.borrow_mut();
    let mut nodes: Vec<(NodeId, Vec<String>)> = Vec::new();
    crate::node::each(&state.doc, state.doc.root(), false, |n, _| {
        let handlers = state.doc.attrs(n).filter(|a| a.namespace == Namespace::None);
        let handlers = handlers.filter_map(|a| state.doc.atom_str(a.name).strip_prefix("on"));
        let handlers: Vec<_> = handlers.filter(|kind| has_handler(kind)).map(str::to_owned).collect();
        if !handlers.is_empty() || state.wrappers.get(n).is_some() {
            nodes.push((n, handlers));
        }
    });
    let mut found: Vec<v8::Local<v8::Value>> = Vec::new();
    for (node, handlers) in nodes {
        let Some(wrapper) = wrap(scope, state, node) else { continue };
        found.push(wrapper.into());
        for kind in handlers {
            found.push(js_str(scope, &kind).into());
        }
    }
    rv.set(v8::Array::new_with_elements(scope, &found).into());
}

/// `openDocument(document, url)`: empties the document and gets a parser ready.
fn open_document(scope: Scope, args: Args, _rv: Ret) {
    let Some(url) = to_text(scope, args.get(1)).filter(|_| is_told(scope, &args)) else {
        return;
    };
    let shared = ffi::shared(scope);
    shared.host.borrow_mut().document_opened();
    // Comes from the URL if nobody has asked yet, and stays.
    shared.origin();
    let options = ParseOptions {
        encoding_hint: None,
        scripting: shared.place.allows_scripts(),
    };
    let mut parser = HtmlParser::new(&options, &ParseLimits::default());
    parser.pause_at_scripts(true);
    // No bytes will come that it had to guess an encoding for, only text.
    parser.close();
    // An insertion point at the very end, for all that is not written by one of
    // the scripts in the text: it waits behind what is not parsed yet.
    parser.enter_script();
    {
        let state = &mut *shared.state.borrow_mut();
        let writing = &mut *shared.written.borrow_mut();
        writing.clear();
        writing.stage = Stage::Open;
        writing.before = state.pinned.iter().copied().collect();
        writing.writer = Some(Writer {
            parser,
            depth: 0,
            blocked: None,
            deferred: Vec::new(),
            closing: false,
            cut: false,
        });
        state.end_parsing();
        state.requests.clear();
        let root = state.doc.root();
        state.clear_children(root);
        state.doc.set_quirks_mode(QuirksMode::NoQuirks);
        if state.url != url {
            state.url = url;
            state.base = None;
            state.inherited_base = None;
        }
        state.ready_state = "loading";
        shared.unannounced.set(false);
        state.parsing = Some(Box::new(Parsing::empty(&state.doc)));
    }
    settle(scope);
}

/// `writeKind(document)`: what `document.write` has to do: 0 to go on with the parser
/// there is, 1 to open the document first, 2 nothing.
fn write_kind(scope: Scope, args: Args, mut rv: Ret) {
    if !is_told(scope, &args) {
        return;
    }
    let shared = ffi::shared(scope);
    let state = shared.state.borrow();
    let blank = !shared.place.is_main() && state.current_script.is_none() && {
        let url = state.url.split(['#', '?']).next();
        url == Some("about:blank")
    };
    let written = shared.written.borrow();
    let goes_on = written.writer.is_some()
        || state.parsing.is_some()
        || state.ready_state != "complete" && !blank && !written.is_opened();
    let external = |n| state.doc.attr(n, atoms::SRC).is_some();
    rv.set_uint32(if goes_on {
        0
    } else if state.current_script.is_some_and(external) {
        // It came too late, and must not destroy the page.
        2
    } else {
        1
    });
}

/// `document.write` between `open` and `close`. Returns false if there is no
/// such document.
pub(crate) fn write(scope: &mut v8::PinScope, text: &str) -> bool {
    let shared = ffi::shared(scope);
    let (counted, before) = {
        let state = &mut *shared.state.borrow_mut();
        match &shared.written.borrow().writer {
            None => return false,
            // What comes after `close` waits for the same script as the rest.
            Some(_) => (state.may_parse(text), state.doc.node_count()),
        }
    };
    let Some(counted) = counted else {
        throw_too_many_nodes(scope);
        return true;
    };
    if let Some(writer) = &mut shared.written.borrow_mut().writer {
        writer.parser.write(text);
        if writer.blocked.is_some() {
            return true;
        }
    }
    run(scope);
    let state = &mut *shared.state.borrow_mut();
    let made = state.doc.node_count().saturating_sub(before);
    state.created = state.created.saturating_add(made.saturating_sub(counted));
    true
}

/// `closeDocument(document)`: `document.close`.
fn close_document(scope: Scope, args: Args, _rv: Ret) {
    if !is_told(scope, &args) {
        return;
    }
    let shared = ffi::shared(scope);
    match &mut shared.written.borrow_mut().writer {
        Some(writer) => writer.closing = true,
        None => return,
    }
    end_if_done(scope);
}

/// Lets the parser of the document with this stamp work, for the DOM as well.
fn step<R>(
    shared: &Shared,
    f: impl FnOnce(&mut Writer, &mut Document) -> R,
) -> Option<R> {
    let state = &mut *shared.state.borrow_mut();
    let writing = &mut *shared.written.borrow_mut();
    let writer = writing.writer.as_mut()?;
    Some(crate::parsing::step(shared, state, |doc| f(writer, doc)))
}

/// Parses what is there, and runs the scripts in it.
fn run(scope: &mut v8::PinScope) {
    let shared = ffi::shared(scope);
    let stamp = shared.written.borrow().stamp;
    // Script may open the document anew at any time.
    let is_same = || {
        let writing = shared.written.borrow();
        writing.stamp == stamp && writing.writer.is_some()
    };
    if let Some(writer) = &mut shared.written.borrow_mut().writer {
        writer.cut = false;
    }
    let batch = event_loop::Batch::begin(scope);
    let cut_off = |scope: &v8::Isolate| {
        if batch.is_cut(scope) && is_same() {
            if let Some(writer) = &mut shared.written.borrow_mut().writer {
                writer.cut = true;
            }
            event_loop::put_off(scope);
        }
        batch.is_cut(scope)
    };
    loop {
        let progress = step(shared, |writer, doc| {
            swap(writer.parser.document_mut(), doc);
            let progress = writer.parser.run_inserted(None);
            swap(writer.parser.document_mut(), doc);
            progress
        });
        settle(scope);
        if cut_off(scope) || !is_same() {
            return;
        }
        let Some(Progress::Script(node)) = progress else {
            return;
        };
        let goes_on = script(scope, node);
        if cut_off(scope) || !goes_on || !is_same() {
            return;
        }
    }
}

/// Deals with a script that the parser has completed. Returns whether it can
/// go on.
fn script(scope: &mut v8::PinScope, node: NodeId) -> bool {
    let shared = ffi::shared(scope);
    let (inline, waits) = {
        let state = &mut *shared.state.borrow_mut();
        let has = |name| state.doc.attr(node, name).is_some();
        let kind = script_kind(&state.doc, node);
        let classic = kind == ScriptKind::Classic;
        if classic && has(atoms::NOMODULE) {
            return true;
        }
        let outside = has(atoms::SRC);
        let later = classic && outside && !has(atoms::ASYNC) && has(atoms::DEFER);
        let waits = classic && outside && !has(atoms::ASYNC) && !later;
        policy::note_written_script(state, node);
        if later {
            if let Some(writer) = &mut shared.written.borrow_mut().writer {
                writer.deferred.push(node);
            }
            return true;
        }
        if !classic || outside {
            state.index.arrived.push(node);
        }
        (classic && !outside, waits)
    };
    if !inline {
        // Asks the embedder for it, if the policy agrees.
        settle(scope);
        if waits && shared.state.borrow().pinned.contains(&node) {
            if let Some(writer) = &mut shared.written.borrow_mut().writer {
                writer.blocked = Some(node);
            }
            return false;
        }
        return true;
    }
    if let Some(stamp) = enter(shared) {
        run_written(scope, node);
        leave(shared, stamp);
    }
    true
}

/// A script of the written text begins: what it writes comes right after it.
/// `None` if there are too many inside of each other.
fn enter(shared: &Shared) -> Option<u32> {
    let writing = &mut *shared.written.borrow_mut();
    let writer = writing.writer.as_mut()?;
    if writer.depth >= MAX_WRITE_DEPTH {
        return None;
    }
    writer.depth += 1;
    writer.parser.enter_script();
    Some(writing.stamp)
}

fn leave(shared: &Shared, stamp: u32) {
    let writing = &mut *shared.written.borrow_mut();
    if writing.stamp == stamp {
        if let Some(writer) = &mut writing.writer {
            writer.depth -= 1;
            writer.parser.leave_script();
        }
    }
}

/// The embedder runs a script. If the parser waits for it, it can write.
pub(crate) fn script_begins(shared: &Shared, node: NodeId) -> Option<u32> {
    {
        let writing = &mut *shared.written.borrow_mut();
        let writer = writing.writer.as_mut()?;
        if writer.blocked != Some(node) {
            return None;
        }
        writer.blocked = None;
    }
    enter(shared)
}

/// The script is done. The parser goes on once its element has heard so.
pub(crate) fn script_ended(shared: &Shared, node: NodeId, stamp: u32) {
    leave(shared, stamp);
    let writing = &mut *shared.written.borrow_mut();
    if writing.stamp == stamp {
        if let Some(writer) = &mut writing.writer {
            // Or it has written another one that it waits for: then that is
            // where the text goes on.
            writer.blocked.get_or_insert(node);
        }
    }
}

/// Goes on with a text after an interrupt, unless its parser waits for a script
/// meanwhile, or somebody else has gone on with it.
pub(crate) fn go_on(scope: &mut v8::PinScope) {
    let cut = match &mut ffi::shared(scope).written.borrow_mut().writer {
        Some(writer) if writer.blocked.is_none() && writer.depth == 0 => writer.cut,
        _ => return,
    };
    if cut {
        run(scope);
    }
    end_if_done(scope);
    proceed(scope);
}

/// The embedder is done with a resource, whether it came or not.
pub(crate) fn resource_done(scope: &mut v8::PinScope, node: NodeId) {
    let shared = ffi::shared(scope);
    if !shared.written.borrow().is_opened() {
        return;
    }
    let goes_on = match &mut shared.written.borrow_mut().writer {
        Some(writer) if writer.blocked == Some(node) => {
            writer.blocked = None;
            true
        }
        _ => false,
    };
    if goes_on {
        run(scope);
        end_if_done(scope);
        event_loop::checkpoint(scope);
    }
    proceed(scope);
}

/// Ends the parse after `close`, once no script holds it up.
fn end_if_done(scope: &mut v8::PinScope) {
    let shared = ffi::shared(scope);
    let done = |w: &Writer| w.closing && w.depth == 0 && w.blocked.is_none() && !w.cut;
    if !shared.written.borrow().writer.as_ref().is_some_and(done) {
        return;
    }
    // What is new at the end is found before the document gives back memory,
    // after which nothing can be compared.
    step(shared, |writer, doc| {
        swap(writer.parser.document_mut(), doc);
        writer.parser.run(None);
        swap(writer.parser.document_mut(), doc);
    });
    settle(scope);
    let Some(writer) = shared.written.borrow_mut().writer.take() else {
        return;
    };
    let Writer {
        mut parser,
        deferred,
        ..
    } = writer;
    {
        let state = &mut *shared.state.borrow_mut();
        crate::parsing::step(shared, state, |doc| {
            swap(parser.document_mut(), doc);
            *doc = parser.finish();
        });
        state.end_parsing();
        state.ready_state = "interactive";
        state.index.arrived.extend(deferred);
        shared.written.borrow_mut().stage = Stage::Parsed;
    }
    let stamp = shared.written.borrow().stamp;
    settle(scope);
    fire(scope, None, "readystatechange", false);
    if shared.written.borrow().stamp == stamp {
        proceed(scope);
    }
}

/// Queues the task for the next stage if nothing holds it up.
fn proceed(scope: &mut v8::PinScope) {
    let shared = ffi::shared(scope);
    let stamp = {
        let writing = shared.written.borrow();
        if writing.queued || !matches!(writing.stage, Stage::Parsed | Stage::Ready) {
            return;
        }
        writing.stamp
    };
    if !is_settled(shared) {
        return;
    }
    v8::scope!(let scope, scope);
    v8::tc_scope!(let tc, scope);
    let stamp = v8::Integer::new_from_unsigned(tc, stamp);
    let Some(function) = v8::Function::builder(advance).data(stamp.into()).build(tc) else {
        return;
    };
    let call = event_loop::Call {
        function: v8::Global::new(tc, function),
        args: Vec::new(),
        from: None,
    };
    shared.written.borrow_mut().queued = true;
    shared.queues.borrow_mut().tasks.push_back(call);
}

/// The task that [`proceed`] queues.
fn advance(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    _rv: v8::ReturnValue<v8::Value>,
) {
    let stamp = args.data().uint32_value(scope);
    frames::at_home(scope, |scope| {
        let shared = ffi::shared(scope);
        let stage = {
            let writing = &mut *shared.written.borrow_mut();
            if Some(writing.stamp) != stamp {
                return;
            }
            writing.queued = false;
            writing.stage = match writing.stage {
                Stage::Parsed => Stage::Ready,
                Stage::Ready => Stage::Loaded,
                _ => return,
            };
            writing.stage
        };
        if stage == Stage::Ready {
            fire(scope, None, "DOMContentLoaded", true);
            return proceed(scope);
        }
        shared.state.borrow_mut().ready_state = "complete";
        fire(scope, None, "readystatechange", false);
        let is_same = || Some(shared.written.borrow().stamp) == stamp;
        if !is_same() {
            return;
        }
        let context = scope.get_current_context();
        let window = context.global(scope).into();
        fire(scope, Some(window), "load", false);
        if is_same() {
            fire(scope, Some(window), "pageshow", true);
        }
        if is_same() {
            fire_at_frame(scope, shared);
        }
    });
}

/// Fires `load` at the `<iframe>` of a document.
fn fire_at_frame(scope: &mut v8::PinScope, shared: &Shared) {
    let Some(element) = shared.place.element else {
        return;
    };
    let frames = shared.place.frames.get();
    if let Some(parent) = frames.and_then(|f| f.get(shared.place.parent)) {
        frames::enter(scope, &parent, |scope| fire_load(scope, element));
    }
}

/// Fires `load` at an element that is still in the document.
fn fire_load(scope: &mut v8::PinScope, element: NodeId) {
    v8::scope!(let scope, scope);
    let target = {
        let state = &mut *ffi::shared(scope).state.borrow_mut();
        if !state.doc.is_alive(element) || !state.is_connected(element) {
            return;
        }
        wrap(scope, state, element)
    };
    if let Some(target) = target {
        fire(scope, Some(target.into()), "load", false);
    }
}

/// Dispatches a trusted event, by default at the document.
pub(crate) fn fire(
    scope: &mut v8::PinScope,
    target: Option<v8::Local<v8::Value>>,
    name: &str,
    bubbles: bool,
) {
    v8::scope!(let scope, scope);
    let target = match target {
        Some(target) => v8::Local::new(scope, target),
        None => {
            let state = &mut *ffi::shared(scope).state.borrow_mut();
            let root = state.doc.root();
            match wrap(scope, state, root) {
                Some(document) => document.into(),
                None => return,
            }
        }
    };
    crate::html::complete(scope);
    let hook = ffi::shared(scope).state.borrow().hooks.fire.clone();
    if let Some(hook) = hook {
        let no = v8::Boolean::new(scope, false).into();
        let bubbles = v8::Boolean::new(scope, bubbles).into();
        event_loop::call(scope, &hook, &[target, js_str(scope, name).into(), bubbles, no]);
    }
}

/// An `<iframe>` came into the document. One with an empty document has loaded
/// at once, if the host leaves it to the runtime to say so.
pub(crate) fn frame_arrived(scope: &mut v8::PinScope, node: NodeId) {
    let shared = ffi::shared(scope);
    let loaded = {
        let state = &mut *shared.state.borrow_mut();
        if !state.is_connected(node) || state.doc.attr(node, atoms::SRCDOC).is_some() {
            return;
        }
        let src = state.doc.attr(node, atoms::SRC).unwrap_or("").trim_matches(|c| c <= ' ').to_owned();
        let blank = src.is_empty() || {
            let url = state.resolve(&src);
            url.is_some_and(|u| u.scheme() == "about" && u.path() == "blank")
        };
        blank && shared.host.borrow_mut().empty_frame_inserted(&state.view(), node)
    };
    if loaded {
        fire_load(scope, node);
    }
}

pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    add_native(s, natives, "mayOpen", may_open);
    add_native(s, natives, "heardNodes", heard_nodes);
    add_native(s, natives, "openDocument", open_document);
    add_native(s, natives, "writeKind", write_kind);
    add_native(s, natives, "closeDocument", close_document);
}
