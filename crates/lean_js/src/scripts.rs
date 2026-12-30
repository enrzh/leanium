//! Script elements: when they run, `document.currentScript`, and the
//! resources that inserted elements ask for. After the HTML standard's
//! "prepare the script element".

use std::collections::VecDeque;
use std::rc::Rc;

use lean_dom::{atoms, Document, NodeId, NodeKind};

use crate::error::{JsError, JsErrorKind};
use crate::event_loop;
use crate::ffi;
use crate::frames;
use crate::host::ContentKind;
use crate::node::Reaction;
use crate::policy;
use crate::state::{Shared, State};
use crate::strings::js_str;

/// What a `<script>` element is, from its `type` and `language`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptKind {
    /// JavaScript, as a classic script.
    Classic,
    /// `type=module`
    Module,
    /// `type=importmap`
    ImportMap,
    /// Anything else, such as JSON or a template. Never runs.
    Data,
}

/// Determines what a script element is.
pub fn script_kind(doc: &Document, element: NodeId) -> ScriptKind {
    let kind = match (
        doc.attr(element, atoms::TYPE),
        doc.attr_by_name(element, "language"),
    ) {
        (Some(""), _) => return ScriptKind::Classic,
        (Some(t), _) => t
            .trim_matches([' ', '\t', '\n', '\x0c', '\r'])
            .to_ascii_lowercase(),
        (None, Some(l)) if !l.is_empty() => format!("text/{}", l.to_ascii_lowercase()),
        (None, _) => return ScriptKind::Classic,
    };
    match kind.as_str() {
        "module" => ScriptKind::Module,
        "importmap" => ScriptKind::ImportMap,
        // The JavaScript MIME types of the MIME Sniffing standard.
        "text/javascript"
        | "application/javascript"
        | "application/x-javascript"
        | "application/ecmascript"
        | "application/x-ecmascript"
        | "text/ecmascript"
        | "text/jscript"
        | "text/livescript"
        | "text/x-javascript"
        | "text/x-ecmascript"
        | "text/javascript1.0"
        | "text/javascript1.1"
        | "text/javascript1.2"
        | "text/javascript1.3"
        | "text/javascript1.4"
        | "text/javascript1.5" => ScriptKind::Classic,
        _ => ScriptKind::Data,
    }
}

/// What an inserted element wants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceKind {
    /// Fetch a classic script, then call [`JsRuntime::run_script`](crate::JsRuntime::run_script).
    Script,
    /// Load a module graph with [`JsRuntime::add_module_script`](crate::JsRuntime::add_module_script).
    Module,
    /// Fetch a style sheet.
    Stylesheet,
}

/// A resource of an element that script put into the document. When it is
/// dealt with, call
/// [`JsRuntime::resource_done`](crate::JsRuntime::resource_done).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceRequest {
    /// The element.
    pub node: NodeId,
    /// What it wants.
    pub kind: ResourceKind,
    /// External classic on the list to execute in order as soon as possible.
    pub ordered: bool,
    /// The absolute URL; empty for an inline module.
    pub url: String,
}

/// Runs what a DOM change set off: inserted inline scripts, requests for
/// external ones, custom element callbacks. Called at the end of every native
/// function that changes the tree, with nothing borrowed.
#[inline]
pub(crate) fn settle(scope: &mut v8::PinScope) {
    let idle = {
        let index = &ffi::shared(scope).state.borrow().index;
        index.arrived.is_empty() && index.reactions.is_empty()
    };
    if !idle {
        ffi::shared(scope).working(|| settle_now(scope));
    }
}

fn settle_now(scope: &mut v8::PinScope) {
    let shared = ffi::shared(scope);
    let batch = event_loop::Batch::begin(scope);
    let mut level = VecDeque::new();
    loop {
        let mut idle = true;
        loop {
            let next = shared.state.borrow_mut().index.next_reaction(&mut level);
            let Some(reaction) = next else { break };
            idle = false;
            react(scope, reaction);
            if batch.is_cut(scope) {
                shared.state.borrow_mut().index.put_back(level);
                return settle_later(scope);
            }
        }
        let arrived = std::mem::take(&mut shared.state.borrow_mut().index.arrived);
        if idle && arrived.is_empty() {
            return;
        }
        // Before anything that came with it. Once for all, as reading the
        // policies takes a walk through the document.
        if arrived
            .iter()
            .any(|&n| policy::may_be_set_by(&shared.state.borrow().doc, n))
        {
            policy::meta_changed(scope);
        }
        let mut arrived = arrived.into_iter();
        while let Some(node) = arrived.next() {
            if shared.state.borrow().doc.tag(node) == Some(atoms::IFRAME) {
                crate::writing::frame_arrived(scope, node);
            } else if let Some(source) = prepare(scope, node) {
                run_inline(scope, node, &source);
            }
            if batch.is_cut(scope) {
                {
                    let state = &mut *shared.state.borrow_mut();
                    let left: Vec<_> = arrived.filter(|&n| state.doc.is_alive(n)).collect();
                    state.index.arrived.splice(0..0, left);
                }
                return settle_later(scope);
            }
        }
    }
}

/// An interrupt has cut [`settle`] off. What is left is done by the next native
/// function that changes the tree, or in a task of its own. Only a policy counts
/// from now on.
fn settle_later(scope: &mut v8::PinScope) {
    let shared = ffi::shared(scope);
    let (left, policy) = {
        let state = shared.state.borrow();
        let index = &state.index;
        let policy = index.arrived.iter().any(|&n| policy::may_be_set_by(&state.doc, n));
        (!index.arrived.is_empty() || !index.reactions.is_empty(), policy)
    };
    if policy {
        policy::meta_changed(scope);
    }
    if left {
        event_loop::put_off(scope);
    }
}

/// Whether the type of a `<script>` is one that runs.
pub(crate) fn is_script(doc: &Document, node: NodeId) -> bool {
    matches!(script_kind(doc, node), ScriptKind::Classic | ScriptKind::Module)
}

/// Decides about an inserted `<script>` or `<link>`. Returns the source of an
/// inline script to run now.
fn prepare(scope: &mut v8::PinScope, node: NodeId) -> Option<String> {
    let approved = policy::admit_text(scope, node).ok()?;
    let shared = ffi::shared(scope);
    let state = &mut *shared.state.borrow_mut();
    if !state.is_connected(node) {
        return None;
    }
    if state.policy.on && state.doc.tag(node) == Some(atoms::STYLE) {
        policy::check_style(shared, state, node);
        return None;
    }
    if !state.doc.is_html_element(node) {
        return None;
    }
    if state.policy.on && state.doc.tag(node) == Some(atoms::BASE) {
        policy::check_base(shared, state, node);
        return None;
    }
    let (kind, reference) = if state.doc.tag(node) == Some(atoms::LINK) {
        let rel = state.doc.attr(node, atoms::REL).unwrap_or("");
        let sheet = rel
            .split_ascii_whitespace()
            .any(|r| r.eq_ignore_ascii_case("stylesheet"));
        if !sheet || state.doc.attr(node, atoms::DISABLED).is_some() {
            return None;
        }
        policy::hide_arrived_nonce(shared, state, node);
        let href = state.doc.attr(node, atoms::HREF)?.to_owned();
        if crate::node::in_shadow_tree(&state.doc, node)
            && !shared.host.borrow_mut().styles_shadow_trees()
        {
            queue_event(scope, state, node, "load");
            return None;
        }
        (ResourceKind::Stylesheet, href)
    } else {
        if state.doc.tag(node) == Some(atoms::SCRIPT) {
            // Also of one that does not run, now or ever.
            policy::hide_arrived_nonce(shared, state, node);
        }
        if state.doc.tag(node) != Some(atoms::SCRIPT) || state.started_scripts.contains(&node) {
            return None;
        }
        if !shared.place.allows_scripts() {
            return None;
        }
        let kind = script_kind(&state.doc, node);
        let src = state.doc.attr(node, atoms::SRC).map(str::to_owned);
        // Not what is there now: whoever was asked may have changed it.
        let text = approved.unwrap_or_else(|| script_text(&state.doc, node));
        if src.is_none() && text.is_empty() {
            // Not started: it may get a source later.
            return None;
        }
        state.started_scripts.insert(node);
        if matches!(kind, ScriptKind::Classic | ScriptKind::Module) {
            let url = src
                .as_deref()
                .and_then(|s| state.resolve(s))
                .map(String::from);
            let inline = src.is_none().then_some(text.as_str());
            let module = kind == ScriptKind::Module;
            if !policy::admit_script(shared, state, node, module, inline, url.as_deref()) {
                if src.is_some() {
                    queue_event(scope, state, node, "error");
                }
                return None;
            }
        }
        match (kind, src) {
            (ScriptKind::Classic, None) => return Some(text),
            (ScriptKind::Classic, Some(src)) => (ResourceKind::Script, src),
            (ScriptKind::Module, None) => {
                // The embedder asks for it later, when it may have changed.
                state.module_texts.insert(node, text.into());
                (ResourceKind::Module, String::new())
            }
            (ScriptKind::Module, Some(src)) => (ResourceKind::Module, src),
            _ => return None,
        }
    };
    let url = if reference.is_empty() {
        String::new()
    } else {
        state.resolve(&reference).map(String::from)?
    };
    state.pinned.insert(node);
    // Capture this at preparation, before another script can change async.
    let ordered = kind == ResourceKind::Script
        && state.force_async.get(&node) == Some(&false)
        && state.doc.attr(node, atoms::ASYNC).is_none();
    state.requests.push(ResourceRequest { node, kind, url, ordered });
    None
}

/// Runs an inline script that the embedder's parser has completed while
/// `document.write` fed it.
pub(crate) fn run_written(scope: &mut v8::PinScope, node: NodeId) {
    if ffi::shared(scope).place.allows_scripts() {
        policy::note_written_script(&mut ffi::shared(scope).state.borrow_mut(), node);
    }
    // Script can reach it while it is written, and add to it.
    let Ok(approved) = policy::admit_text(scope, node) else {
        return;
    };
    let source = {
        let shared = ffi::shared(scope);
        // Others may write into a document whose own script may not run.
        if !shared.place.allows_scripts() {
            return;
        }
        let state = &mut *shared.state.borrow_mut();
        if !state.doc.is_alive(node) || state.started_scripts.contains(&node) {
            return;
        }
        let text = approved.unwrap_or_else(|| script_text(&state.doc, node));
        if script_kind(&state.doc, node) != ScriptKind::Classic || text.is_empty() {
            return;
        }
        state.started_scripts.insert(node);
        if !policy::admit_script(shared, state, node, false, Some(&text), None) {
            return;
        }
        text
    };
    run_inline(scope, node, &source);
}

/// Runs an inline script inside the script that inserted it.
fn run_inline(scope: &mut v8::PinScope, node: NodeId, source: &str) {
    let url = ffi::shared(scope).state.borrow().url.clone();
    // Errors have been reported to the window already.
    if let Err(error) = run(scope, node, source, &url, false) {
        ffi::shared(scope).host.borrow_mut().uncaught(&error);
    }
}

/// Queues a task that fires an event at an element.
fn queue_event(scope: &mut v8::PinScope, state: &mut State, node: NodeId, name: &str) {
    v8::scope!(let scope, scope);
    let Some(function) = state.hooks.fire.clone() else {
        return;
    };
    let Some(element) = crate::bindings::wrap(scope, state, node) else {
        return;
    };
    let no: v8::Local<v8::Value> = v8::Boolean::new(scope, false).into();
    let args = [element.into(), js_str(scope, name).into(), no, no];
    let args = args
        .into_iter()
        .map(|a| v8::Global::new(scope, a))
        .collect();
    let call = event_loop::Call { function, args, from: None };
    ffi::shared(scope).queues.borrow_mut().tasks.push_back(call);
}

/// Navigates `target` to a `javascript:` URL in the name of `from`: queues the
/// script as a task. Its result, which would replace the document, is dropped.
/// Returns whether it may run, which both documents have to agree to: the one
/// that navigates could not run it itself either.
pub(crate) fn run_javascript_url(scope: &mut v8::PinScope, from: &Rc<Shared>, target: &Rc<Shared>, url: &str) -> bool {
    let Some(source) = javascript_source(url) else {
        return false;
    };
    // It runs with the origin of the target.
    if !frames::is_there(from) || !from.same_origin(target) {
        return false;
    }
    if !from.place.allows_scripts() || !target.place.allows_scripts() {
        return false;
    }
    let mut admitted = Some(source);
    if !Rc::ptr_eq(from, target) {
        admitted = admitted.and_then(|s| frames::enter_task(scope, from, |scope| admit_javascript_url(scope, url, s)));
        // The default policy is script, which can do anything to a frame.
        if !frames::is_there(target) {
            return false;
        }
    }
    let Some(source) = admitted else { return false };
    frames::enter_task(scope, target, |scope| {
        let source = admit_javascript_url(scope, url, source);
        source.is_some_and(|source| queue_source(scope, &source))
    })
}

/// What the current document makes of the source text of such a URL.
fn admit_javascript_url(scope: &mut v8::PinScope, url: &str, source: String) -> Option<String> {
    let shared = ffi::shared(scope);
    let allowed = policy::allows(shared, ContentKind::JavascriptUrl, url);
    allowed.then(|| policy::admit_url_source(scope, source)).flatten()
}

fn queue_source(scope: &mut v8::PinScope, source: &str) -> bool {
    let shared = ffi::shared(scope);
    v8::scope!(let scope, scope);
    v8::tc_scope!(let tc, scope);
    let page = shared.state.borrow().url.clone();
    // A function from the start, so that the queue needs no second kind of
    // task. A script in it would see the same scope.
    let run = v8::Function::builder(run_javascript_source).data(js_str(tc, source).into());
    if let Some(function) = run.build(tc) {
        let call = event_loop::Call {
            function: v8::Global::new(tc, function),
            args: vec![v8::Global::new(
                tc,
                v8::Local::<v8::Value>::from(js_str(tc, &page)),
            )],
            from: None,
        };
        shared.queues.borrow_mut().tasks.push_back(call);
        return true;
    }
    false
}

/// The task of [`run_javascript_url`].
fn run_javascript_source(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    _rv: v8::ReturnValue<v8::Value>,
) {
    let source = args.data().to_rust_string_lossy(scope);
    let url = args.get(0).to_rust_string_lossy(scope);
    crate::frames::at_home(scope, |scope| {
        if let Some(script) = crate::runtime::compile(scope, &source, &url) {
            script.run(scope);
        }
    });
}

/// The source text in a `javascript:` URL, with escapes decoded.
fn javascript_source(url: &str) -> Option<String> {
    let url = url::Url::parse(url)
        .ok()
        .filter(|u| u.scheme() == "javascript")?;
    let encoded = url.as_str().get("javascript:".len()..)?.as_bytes();
    let hex = |b: Option<&u8>| b.and_then(|&b| char::from(b).to_digit(16));
    let mut out = Vec::with_capacity(encoded.len());
    let mut i = 0;
    while let Some(&b) = encoded.get(i) {
        match (b, hex(encoded.get(i + 1)), hex(encoded.get(i + 2))) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                i += 3;
            }
            _ => {
                out.push(b);
                i += 1;
            }
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// Runs a classic script with `document.currentScript` set.
pub(crate) fn run(
    scope: &mut v8::PinScope,
    node: NodeId,
    source: &str,
    url: &str,
    outermost: bool,
) -> Result<(), JsError> {
    let shared = ffi::shared(scope);
    let muted = shared.host.borrow_mut().mutes_errors(url);
    let (before, meta) = {
        let state = &mut *shared.state.borrow_mut();
        // The script may take its element out and drop it; the id must not
        // name something else meanwhile.
        state.running.push(node);
        (
            state.current_script.replace(node),
            policy::script_meta(state, node),
        )
    };
    let result = {
        v8::scope!(let scope, scope);
        v8::tc_scope!(let tc, scope);
        let failed = match crate::runtime::compile_with(tc, source, url, muted, &meta) {
            Some(script) => match script.run(tc) {
                Some(_) => None,
                None => Some(event_loop::caught(tc)),
            },
            None => {
                let mut thrown = event_loop::caught(tc);
                if thrown.error.kind == JsErrorKind::Exception {
                    thrown.error.kind = JsErrorKind::Compile;
                }
                Some(thrown)
            }
        };
        match failed {
            Some(thrown) if !event_loop::fire_error(tc, &thrown) => Err(thrown.error),
            _ => Ok(()),
        }
    };
    if outermost {
        // The microtasks of a script still see it as the current one.
        event_loop::checkpoint(scope);
    }
    let state = &mut *shared.state.borrow_mut();
    state.running.pop();
    state.current_script = before;
    result
}

/// The text of a script element: its text children, joined.
pub(crate) fn script_text(doc: &Document, node: NodeId) -> String {
    doc.children(node)
        .filter(|&c| doc.kind(c) == Some(NodeKind::Text))
        .filter_map(|c| doc.text(c))
        .collect()
}

/// Calls the custom element callback for one change.
fn react(scope: &mut v8::PinScope, reaction: Reaction) {
    v8::scope!(let scope, scope);
    let shared = ffi::shared(scope);
    let (function, args) = {
        let state = &mut *shared.state.borrow_mut();
        let Some(function) = state.hooks.reactions.clone() else {
            return;
        };
        let node = reaction.node();
        if !state.doc.is_alive(node) {
            return;
        }
        // An element script never saw has no callbacks yet, unless it just
        // came in and needs its upgrade.
        if state.wrappers.get(node).is_none()
            && !matches!(reaction, Reaction::Connected(_) | Reaction::Copied(_))
        {
            return;
        }
        let Some(element) = crate::bindings::wrap(scope, state, node) else {
            return;
        };
        let kind = |n| v8::Integer::new(scope, n).into();
        let mut args: Vec<v8::Local<v8::Value>> = vec![element.into()];
        match reaction {
            Reaction::Connected(_) => args.push(kind(0)),
            Reaction::Disconnected(_) => args.push(kind(1)),
            Reaction::Copied(_) => args.push(kind(3)),
            Reaction::Moved(_) => args.push(kind(4)),
            Reaction::Adopted(_, from, to) => {
                args.push(kind(5));
                for document in [from, to] {
                    if !state.doc.is_alive(document) {
                        return;
                    }
                    args.push(match crate::bindings::wrap(scope, state, document) {
                        Some(document) => document.into(),
                        None => return,
                    });
                }
            }
            Reaction::Attribute(_, name, old, space) => {
                args.push(kind(2));
                args.push(js_str(scope, state.doc.atom_str(name)).into());
                args.push(match old {
                    Some(old) => js_str(scope, &old).into(),
                    None => v8::null(scope).into(),
                });
                args.push(match space {
                    Some(space) => js_str(scope, state.doc.atom_str(space)).into(),
                    None => v8::null(scope).into(),
                });
            }
        }
        (function, args)
    };
    crate::html::complete(scope);
    event_loop::call(scope, &function, &args);
}
