//! Script elements: when they run, `document.currentScript`, and the
//! resources that inserted elements ask for. After the HTML standard's
//! "prepare the script element".

use lean_dom::{atoms, Document, NodeId, NodeKind};

use crate::error::{JsError, JsErrorKind};
use crate::event_loop;
use crate::ffi;
use crate::node::Reaction;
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
        settle_now(scope);
    }
}

fn settle_now(scope: &mut v8::PinScope) {
    let shared = ffi::shared(scope);
    loop {
        let (arrived, reactions) = {
            let index = &mut shared.state.borrow_mut().index;
            (
                std::mem::take(&mut index.arrived),
                std::mem::take(&mut index.reactions),
            )
        };
        if arrived.is_empty() && reactions.is_empty() {
            return;
        }
        for reaction in reactions {
            react(scope, reaction);
        }
        for node in arrived {
            if let Some(source) = prepare(scope, node) {
                run_inline(scope, node, &source);
            }
        }
        if scope.is_execution_terminating() {
            return;
        }
    }
}

/// Decides about an inserted `<script>` or `<link>`. Returns the source of an
/// inline script to run now.
fn prepare(scope: &mut v8::PinScope, node: NodeId) -> Option<String> {
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    if !state.doc.is_html_element(node) || !state.is_connected(node) {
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
        let href = state.doc.attr(node, atoms::HREF)?.to_owned();
        (ResourceKind::Stylesheet, href)
    } else {
        if state.doc.tag(node) != Some(atoms::SCRIPT) || state.started_scripts.contains(&node) {
            return None;
        }
        let kind = script_kind(&state.doc, node);
        let src = state.doc.attr(node, atoms::SRC).map(str::to_owned);
        let text = state.doc.text_content(node);
        if src.is_none() && text.is_empty() {
            // Not started: it may get a source later.
            return None;
        }
        state.started_scripts.insert(node);
        match (kind, src) {
            (ScriptKind::Classic, None) => return Some(text),
            (ScriptKind::Classic, Some(src)) => (ResourceKind::Script, src),
            (ScriptKind::Module, src) => (ResourceKind::Module, src.unwrap_or_default()),
            _ => return None,
        }
    };
    let url = if reference.is_empty() {
        String::new()
    } else {
        state.resolve(&reference).map(String::from)?
    };
    state.pinned.insert(node);
    state.requests.push(ResourceRequest { node, kind, url });
    None
}

/// Runs an inline script inside the script that inserted it.
fn run_inline(scope: &mut v8::PinScope, node: NodeId, source: &str) {
    let url = ffi::shared(scope).state.borrow().url.clone();
    if let Err(error) = run(scope, node, source, &url, false) {
        event_loop::report(scope, error);
    }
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
    let before = shared.state.borrow_mut().current_script.replace(node);
    let result = {
        v8::scope!(let scope, scope);
        v8::tc_scope!(let tc, scope);
        match crate::runtime::compile(tc, source, url) {
            Some(script) => match script.run(tc) {
                Some(_) => Ok(()),
                None => Err(event_loop::caught(tc)),
            },
            None => {
                let mut error = event_loop::caught(tc);
                if error.kind == JsErrorKind::Exception {
                    error.kind = JsErrorKind::Compile;
                }
                Err(error)
            }
        }
    };
    if outermost {
        // The microtasks of a script still see it as the current one.
        event_loop::checkpoint(scope);
    }
    shared.state.borrow_mut().current_script = before;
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
        if state.wrappers.get(node).is_none() && !matches!(reaction, Reaction::Connected(_)) {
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
            Reaction::Attribute(_, name, old) => {
                args.push(kind(2));
                args.push(js_str(scope, state.doc.atom_str(name)).into());
                args.push(match old {
                    Some(old) => js_str(scope, &old).into(),
                    None => v8::null(scope).into(),
                });
            }
        }
        (function, args)
    };
    event_loop::call(scope, &function, &args);
}
