//! The engine's side of Content Security Policy: where content comes into
//! being, the host is asked. What the policy says is the host's business.
//!
//! Nothing here costs anything for a document without a policy.

use lean_dom::{atoms, Document, NodeId};

use crate::fastmap::{FastMap, FastSet};
use crate::ffi;
use crate::bindings::{Args, Ret, Scope};
use crate::events::{call_prelude, Answer, Arg, Call};
use crate::host::{ContentCheck, ContentKind, TrustedTypes};
use crate::modules::{ModuleRequest, ModuleType};
use crate::strings::{js_str, to_text};
use crate::mutation::MutationRecord;
use crate::state::{Shared, State};

/// What is known about elements beyond their attributes. Empty, and never
/// looked at, without a policy.
#[derive(Default)]
pub(crate) struct Policy {
    pub on: bool,
    /// The nonces of elements in the document. Their attributes are blank, so
    /// that no selector can guess them (HTML, "nonce hiding").
    nonces: FastMap<NodeId, Box<str>>,
    /// Scripts that `document.write` made. They count as made by the parser.
    written: FastSet<NodeId>,
    /// Scripts that script made.
    scripted: FastSet<NodeId>,
    /// `<style>` elements with rules from the CSS object model, which no
    /// policy restricts.
    trusted: FastSet<NodeId>,
    /// The text of scripts as a trusted type has given it. Only with
    /// `require-trusted-types-for`.
    texts: FastMap<NodeId, Box<str>>,
    /// Scripts whose text script has changed: what the parser put there is no
    /// longer all there is. Also without a policy, which may come later.
    touched: FastSet<NodeId>,
    /// Those of the embedder's document that were like this when it took them.
    doubtful: FastSet<NodeId>,
    /// What `Function` is about to compile, made of nothing but trusted types.
    source: Option<Box<str>>,
}

impl Policy {
    /// The text of a copy is as good as that of the original.
    #[inline]
    pub fn copy_touched(&mut self, node: NodeId, copy: NodeId) {
        if self.touched.contains(&node) {
            self.touched.insert(copy);
        }
    }

    /// Drops what is known about a freed node: its id may be used again.
    #[inline]
    pub fn forget(&mut self, node: NodeId) {
        if !self.touched.is_empty() {
            self.touched.remove(&node);
        }
        if self.on {
            self.nonces.remove(&node);
            self.written.remove(&node);
            self.scripted.remove(&node);
            self.trusted.remove(&node);
            self.texts.remove(&node);
            self.doubtful.remove(&node);
        }
    }
}

/// How the modules that a script imports are fetched: with its nonce, and
/// trusted as much as it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ScriptMeta {
    pub nonce: String,
    pub parser_inserted: bool,
}

impl ScriptMeta {
    /// The form in which V8 keeps it with the compiled script and hands it to
    /// the `import()` callback.
    pub fn to_options<'s>(&self, scope: &v8::PinScope<'s, '_>) -> v8::Local<'s, v8::Data> {
        let options = v8::PrimitiveArray::new(scope, 3);
        let nonce = crate::strings::js_str(scope, &self.nonce);
        options.set(scope, 0, nonce.into());
        options.set(
            scope,
            1,
            v8::Boolean::new(scope, self.parser_inserted).into(),
        );
        // For `frames::note_script`: scripts of two frames are never the same.
        let frame = ffi::shared(scope).place.id;
        options.set(scope, 2, v8::Integer::new_from_unsigned(scope, frame).into());
        options.into()
    }
}

/// Reads the settings of a new document. Called with nothing borrowed.
pub(crate) fn start(scope: &v8::PinScope<'_, '_, ()>, context: v8::Local<v8::Context>) {
    let shared = ffi::shared(scope);
    let on = shared.host.borrow_mut().has_content_policy();
    shared.policed.set(on);
    let types = if on { shared.host.borrow_mut().trusted_types() } else { TrustedTypes::Free };
    shared.trusted.set(types);
    let state = &mut *shared.state.borrow_mut();
    state.policy = Policy {
        on,
        ..Policy::default()
    };
    if on {
        // From now on V8 asks `may_generate` for every string.
        context.set_allow_generation_from_strings(false);
        let doc = &state.doc;
        let with_nonce: Vec<NodeId> = doc
            .descendants(doc.root())
            .filter(|&n| doc.attr(n, atoms::NONCE).is_some_and(|v| !v.is_empty()))
            .collect();
        for node in with_nonce {
            hide_nonce(shared, state, node);
        }
    }
}

/// Whether an element is a `<meta>` that can set a policy.
pub(crate) fn may_be_set_by(doc: &Document, node: NodeId) -> bool {
    doc.is_alive(node)
        && doc.tag(node) == Some(atoms::META)
        && (doc.attr(node, atoms::HTTP_EQUIV).is_some()
            || doc
                .attr(node, atoms::NAME)
                .is_some_and(|n| n.trim().eq_ignore_ascii_case("referrer")))
}

/// Has the host read the policies of `<meta>` elements again. With the first
/// one, the questions begin.
pub(crate) fn meta_changed(scope: &mut v8::PinScope) {
    let shared = ffi::shared(scope);
    shared
        .host
        .borrow_mut()
        .meta_changed(&shared.state.borrow().doc);
    if !shared.policed.get() {
        let context = scope.get_current_context();
        start(scope, context);
    } else {
        let types = shared.host.borrow_mut().trusted_types();
        shared.trusted.set(types);
    }
    tell_types(scope);
}

/// If the document asks for trusted types, has the prelude make `Function` take
/// them. That is all it is told: it asks here what is required, so nothing is
/// let through if script is stopped in the middle of it, or before.
pub(crate) fn tell_types(scope: &mut v8::PinScope) {
    if ffi::shared(scope).trusted.get() == TrustedTypes::Free {
        return;
    }
    // Nothing can be called while an interrupt goes through what waits.
    if scope.is_execution_terminating() || !call_prelude(scope, Call::TrustedTypes, &[]).is_true() {
        ffi::shared(scope).heap.unfinished.set(true);
    }
}

/// `typesLevel()`: 0 if this document does not ask for trusted types, 1 if it
/// only wants to hear of text without, 2 if that is refused.
pub(crate) fn types_level(scope: Scope, _args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    // Of a document that is gone, functions may be left, and what they make can
    // get into one that is there.
    let level = if shared.place.is_dead() {
        crate::frames::strictest(scope)
    } else {
        shared.trusted.get()
    };
    rv.set_uint32(match level {
        TrustedTypes::Free => 0,
        TrustedTypes::Reported => 1,
        TrustedTypes::Required => 2,
    });
}

/// What the default policy makes of source text without a trusted type; `None`
/// if it must not run. Called with nothing borrowed.
fn trusted_code(scope: &mut v8::PinScope, text: &str, sink: &str) -> Option<String> {
    match call_prelude(scope, Call::TrustedCode, &[Arg::Text(text), Arg::Text(sink)]) {
        Answer::Text(text) => Some(text),
        _ => None,
    }
}

/// The source text of a `javascript:` URL that may run, or `None`.
pub(crate) fn admit_url_source(scope: &mut v8::PinScope, source: String) -> Option<String> {
    if ffi::shared(scope).trusted.get() == TrustedTypes::Free {
        return Some(source);
    }
    trusted_code(scope, &source, "Location href")
}

/// Looks at an inline script that script has put into the document. `Err` if
/// it must not run, else the text to run instead of its own, if anyone was
/// asked for it.
pub(crate) fn admit_text(scope: &mut v8::PinScope, node: NodeId) -> Result<Option<String>, ()> {
    let shared = ffi::shared(scope);
    if shared.trusted.get() == TrustedTypes::Free {
        return Ok(None);
    }
    let text = {
        let state = &*shared.state.borrow();
        let runs = state.doc.is_alive(node)
            && state.doc.tag(node) == Some(atoms::SCRIPT)
            && state.doc.is_html_element(node)
            && state.doc.attr(node, atoms::SRC).is_none()
            && !state.started_scripts.contains(&node)
            && (!state.policy.written.contains(&node) || state.policy.touched.contains(&node))
            && crate::scripts::is_script(&state.doc, node);
        if !runs {
            return Ok(None);
        }
        crate::scripts::script_text(&state.doc, node)
    };
    let known = shared.state.borrow().policy.texts.get(&node).is_some_and(|t| **t == *text);
    if known || text.is_empty() {
        return Ok(None);
    }
    match trusted_code(scope, &text, "HTMLScriptElement text") {
        Some(new) => Ok(Some(new)),
        None => Err(()),
    }
}

/// Notes that the embedder has taken a script out of the document it parsed.
pub(crate) fn note_taken(shared: &Shared, state: &mut State, node: NodeId) {
    if shared.trusted.get() != TrustedTypes::Free
        && state.policy.touched.contains(&node)
        && state.doc.attr(node, atoms::SRC).is_none()
    {
        state.policy.doubtful.insert(node);
    }
}

/// The same for a script that the embedder found in the document it parsed,
/// and whose text it hands over now.
pub(crate) fn admit_taken(scope: &mut v8::PinScope, node: NodeId, text: &str) -> Result<Option<String>, ()> {
    let shared = ffi::shared(scope);
    let known = {
        let policy = &mut shared.state.borrow_mut().policy;
        !policy.doubtful.remove(&node) || policy.texts.get(&node).is_some_and(|t| **t == *text)
    };
    if known {
        return Ok(None);
    }
    trusted_code(scope, text, "HTMLScriptElement text").map(Some).ok_or(())
}

/// `allowsTypes(name, again)`: whether a policy for trusted types may be made.
pub(crate) fn allows_types(scope: Scope, args: Args, mut rv: Ret) {
    let name = to_text(scope, args.get(0)).unwrap_or_default();
    let again = args.get(1).is_true();
    let shared = ffi::shared(scope);
    let allowed = !shared.policed.get() || shared.host.borrow_mut().allows_trusted_policy(&name, again);
    rv.set_bool(allowed);
}

/// `typesViolated(sink, text)`: a text was no trusted type.
pub(crate) fn types_violated(scope: Scope, args: Args, _rv: Ret) {
    let sink = to_text(scope, args.get(0)).unwrap_or_default();
    let text = to_text(scope, args.get(1)).unwrap_or_default();
    ffi::shared(scope).host.borrow_mut().trusted_types_violated(&sink, &text);
}

/// Notes that the text of a script came from a trusted type.
pub(crate) fn trust_script(shared: &Shared, node: NodeId, text: String) {
    shared.state.borrow_mut().policy.texts.insert(node, text.into());
}

/// Which trusted type a text has to be, by its number in the prelude.
#[derive(Clone, Copy)]
pub(crate) enum Trusted {
    Html = 0,
    Script = 1,
}

/// What to use of a value that was given to a `sink`, for the document the
/// current state is that of. `None` if it is refused, with an exception
/// pending. `about` is the node it is for, if any. Called with nothing
/// borrowed, and may call script: what was looked up before has to be looked up
/// again, but the node is still one of this document.
///
/// Everything that makes script or markup of a text of script has to come
/// through here or [`admit_attribute`]. That is so in the functions
/// themselves, as a page may have kept them from before there was a policy, or
/// have those of another document.
pub(crate) fn admit<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    kind: Trusted,
    sink: &str,
    about: Option<v8::Local<'s, v8::Value>>,
    value: v8::Local<'s, v8::Value>,
) -> Option<v8::Local<'s, v8::Value>> {
    if ffi::shared(scope).trusted.get() == TrustedTypes::Free {
        return Some(value);
    }
    let kind = v8::Integer::new(scope, kind as i32).into();
    let sink = js_str(scope, sink).into();
    ask_prelude(scope, Call::TrustedSink, about, &[kind, value, sink])
}

/// The same for an attribute, by its name as script gives it. Without `ns` it
/// is the name for `setAttribute`.
pub(crate) fn admit_attribute<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    element: v8::Local<'s, v8::Value>,
    ns: Option<&str>,
    name: v8::Local<'s, v8::String>,
    value: v8::Local<'s, v8::Value>,
) -> Option<v8::Local<'s, v8::Value>> {
    if ffi::shared(scope).trusted.get() == TrustedTypes::Free {
        return Some(value);
    }
    let ns = match ns {
        Some(ns) => js_str(scope, ns).into(),
        None => v8::undefined(scope).into(),
    };
    ask_prelude(scope, Call::TrustedAttribute, Some(element), &[element, ns, name.into(), value])
}

fn ask_prelude<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    call: Call,
    about: Option<v8::Local<'s, v8::Value>>,
    args: &[v8::Local<'s, v8::Value>],
) -> Option<v8::Local<'s, v8::Value>> {
    let hook = ffi::shared(scope).state.borrow().hooks.host.clone()?;
    let node = about.and_then(|node| crate::bindings::node_arg(scope, node));
    let mut list = vec![v8::Integer::new(scope, call as i32).into()];
    list.extend(args);
    crate::html::complete(scope);
    let hook = v8::Local::new(scope, &hook);
    let this = v8::undefined(scope).into();
    let found = hook.call(scope, this, &list)?;
    if about.and_then(|node| crate::bindings::node_arg(scope, node)) != node {
        // Script has taken it to another document. It may be back, and yet
        // what was asked about is gone.
        crate::bindings::throw_dom(scope, "InvalidStateError", "the node is in another document now");
        return None;
    }
    Some(found)
}

/// `trustSource(text)`: `Function` was called with trusted types only, which
/// make this text.
pub(crate) fn trust_source(scope: Scope, args: Args, _rv: Ret) {
    let text = to_text(scope, args.get(0));
    ffi::shared(scope).state.borrow_mut().policy.source = text.map(Into::into);
}

/// Asks the host.
fn ask(shared: &Shared, check: ContentCheck) -> bool {
    shared.host.borrow_mut().allows(&check)
}

/// Asks about content that does not belong to an element.
pub(crate) fn allows(shared: &Shared, kind: ContentKind, text: &str) -> bool {
    !shared.policed.get()
        || ask(
            shared,
            ContentCheck {
                kind,
                text,
                nonce: "",
                integrity: "",
                parser_inserted: false,
            },
        )
}

fn code_key<'s>(scope: &v8::PinScope<'s, '_, ()>) -> v8::Local<'s, v8::Private> {
    v8::Private::for_api(scope, Some(crate::strings::js_name(scope, "lean_js:code")))
}

/// `codeLike(object, text)`: `eval` of the object compiles the text.
pub(crate) fn code_like(
    scope: crate::bindings::Scope,
    args: crate::bindings::Args,
    _rv: crate::bindings::Ret,
) {
    if let Ok(object) = v8::Local::<v8::Object>::try_from(args.get(0)) {
        let key = code_key(scope);
        object.set_private(scope, key, args.get(1));
    }
}

/// V8 wants to compile a string for `eval` or `Function`. Only called for
/// contexts that [`start`] has restricted.
pub(crate) fn may_generate<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: v8::Local<'s, v8::Value>,
    _is_code_like: bool,
) -> v8::ModifyCodeGenerationFromStringsResult<'s> {
    // `eval` of something else than a string returns it, unless it is a
    // `TrustedScript`: that has its text where script cannot get at it.
    let mut modified_source = None;
    let mut source = source;
    if let Ok(object) = v8::Local::<v8::Object>::try_from(source) {
        let key = code_key(scope);
        let text = object.get_private(scope, key);
        modified_source = text.and_then(|t| v8::Local::<v8::String>::try_from(t).ok());
        if let Some(text) = modified_source {
            source = text.into();
        }
    }
    let codegen_allowed = v8::Local::<v8::String>::try_from(source).map_or(true, |s| {
        crate::frames::at_home(scope, |scope| {
            // The policy of a document that is gone is gone with it.
            if ffi::shared(scope).place.is_dead()
                || !ffi::shared(scope).place.allows_scripts()
                || s.length() > ffi::shared(scope).limits.string
            {
                return false;
            }
            let text = s.to_rust_string_lossy(scope);
            let known = ffi::shared(scope).state.borrow_mut().policy.source.take();
            let known = modified_source.is_some() || known.is_some_and(|t| *t == *text);
            if !known && ffi::shared(scope).trusted.get() != TrustedTypes::Free {
                let head: String = text.chars().take(40).collect();
                let sink = if head.starts_with('(') && head.contains("anonymous(") { "Function" } else { "eval" };
                // What the default policy gives has to be the same text.
                if trusted_code(scope, &text, sink).as_ref() != Some(&text) {
                    return false;
                }
            }
            crate::limits::may_compile(scope, text.len())
                && allows(ffi::shared(scope), ContentKind::Eval, &text)
        })
    });
    v8::ModifyCodeGenerationFromStringsResult {
        codegen_allowed,
        modified_source,
    }
}

/// Moves the nonce of an element out of reach of selectors.
fn hide_nonce(shared: &Shared, state: &mut State, node: NodeId) {
    let Some(nonce) = state.doc.attr(node, atoms::NONCE).filter(|n| !n.is_empty()) else {
        // The host may remember one of an earlier node with this id, or one
        // that was since removed.
        if !state.policy.nonces.contains_key(&node) {
            shared.host.borrow_mut().element_nonce(node, "");
        }
        return;
    };
    let nonce: Box<str> = nonce.into();
    if state.log.is_on() {
        state.log.old = Some(nonce.clone());
    }
    shared.host.borrow_mut().element_nonce(node, &nonce);
    state.policy.nonces.insert(node, nonce);
    // Cannot fail: the element is alive.
    let _ = state
        .doc
        .set_attr_ns(node, lean_dom::Namespace::None, atoms::NONCE, "");
    state.record(MutationRecord::Attribute {
        element: node,
        name: atoms::NONCE,
    });
}

/// The nonce of an element, hidden or not.
pub(crate) fn nonce(state: &State, node: NodeId) -> &str {
    match state.policy.nonces.get(&node) {
        Some(nonce) => nonce,
        None => state.doc.attr(node, atoms::NONCE).unwrap_or(""),
    }
}

/// The nonce as far as a policy may rely on it: not if markup injected before
/// the element may have swallowed it (CSP3, "is element nonceable").
fn usable_nonce(state: &State, node: NodeId) -> String {
    let doc = &state.doc;
    let suspicious = |s: &str| {
        let s = s.to_ascii_lowercase();
        s.contains("<script") || s.contains("<style")
    };
    if doc
        .attrs(node)
        .any(|a| suspicious(doc.atom_str(a.name)) || suspicious(a.value))
    {
        return String::new();
    }
    nonce(state, node).to_owned()
}

/// The `nonce` setter: the attribute of an element in the document stays blank.
pub(crate) fn set_nonce(shared: &Shared, state: &mut State, node: NodeId, value: &str) {
    if state.policy.on && state.is_connected(node) {
        shared.host.borrow_mut().element_nonce(node, value);
        state.policy.nonces.insert(node, value.into());
    } else {
        let _ = state.set_attribute(node, atoms::NONCE, value);
    }
}

/// An attribute was set or removed by script, which also decides the nonce.
#[inline]
pub(crate) fn nonce_changed(state: &mut State, node: NodeId) {
    if state.policy.on {
        state.policy.nonces.remove(&node);
    }
}

/// What a script element passes on to the modules it imports.
pub(crate) fn script_meta(state: &State, node: NodeId) -> ScriptMeta {
    if !state.policy.on {
        return ScriptMeta::default();
    }
    ScriptMeta {
        nonce: usable_nonce(state, node),
        parser_inserted: !state.policy.scripted.contains(&node),
    }
}

/// Whether script made the element, so that nobody has checked it yet.
pub(crate) fn is_scripted(state: &State, node: NodeId) -> bool {
    state.policy.scripted.contains(&node) || state.policy.written.contains(&node)
}

/// Notes a script element that the parser made out of what `document.write`
/// gave it.
pub(crate) fn note_written_script(state: &mut State, node: NodeId) {
    if state.policy.on {
        state.policy.written.insert(node);
    }
}

/// Notes where the script elements among parsed nodes come from.
pub(crate) fn note_written(state: &mut State, nodes: &[NodeId]) {
    if !state.policy.on {
        return;
    }
    for &root in nodes {
        for n in std::iter::once(root).chain(state.doc.descendants(root)) {
            if state.doc.tag(n) == Some(atoms::SCRIPT) {
                state.policy.written.insert(n);
            }
        }
    }
}

/// Decides about a script element that is about to run or load. `inline` is
/// its text, `url` its source. Returns whether it may go on.
pub(crate) fn admit_script(
    shared: &Shared,
    state: &mut State,
    node: NodeId,
    module: bool,
    inline: Option<&str>,
    url: Option<&str>,
) -> bool {
    if !state.policy.on {
        return true;
    }
    hide_nonce(shared, state, node);
    let written = state.policy.written.contains(&node);
    if !written {
        state.policy.scripted.insert(node);
    }
    let (kind, text) = match (inline, url) {
        (Some(text), _) if module => (ContentKind::InlineModule, text),
        (Some(text), _) => (ContentKind::Script, text),
        // The embedder checks what script inserted, but it cannot know that
        // this one is not to be trusted.
        (_, Some(url)) if written => (ContentKind::ScriptUrl, url),
        _ => return true,
    };
    let nonce = usable_nonce(state, node);
    let integrity = state.doc.attr(node, atoms::INTEGRITY).unwrap_or("");
    ask(
        shared,
        ContentCheck {
            kind,
            text,
            nonce: &nonce,
            integrity,
            parser_inserted: written,
        },
    )
}

/// Whether a module may be fetched for a script with `meta`.
pub(crate) fn admit_module(shared: &Shared, module: &ModuleRequest, integrity: &str, meta: &ScriptMeta) -> bool {
    !shared.policed.get()
        || ask(
            shared,
            ContentCheck {
                kind: match module.kind {
                    ModuleType::JavaScript => ContentKind::ModuleUrl,
                    ModuleType::Json => ContentKind::JsonUrl,
                    ModuleType::Css => ContentKind::StyleUrl,
                },
                text: &module.url,
                nonce: &meta.nonce,
                integrity,
                parser_inserted: meta.parser_inserted,
            },
        )
}

/// Hides the nonce of an element that came into the document.
pub(crate) fn hide_arrived_nonce(shared: &Shared, state: &mut State, node: NodeId) {
    if state.policy.on {
        hide_nonce(shared, state, node);
    }
}

/// Checks a `<style>` element that entered the document or whose text was
/// changed. Refused style sheets are emptied, as that is what keeps them from
/// being applied.
pub(crate) fn check_style(shared: &Shared, state: &mut State, node: NodeId) {
    hide_nonce(shared, state, node);
    let text = state.doc.text_content(node);
    if text.is_empty() || state.policy.trusted.contains(&node) {
        return;
    }
    let nonce = usable_nonce(state, node);
    let check = ContentCheck {
        kind: ContentKind::Style,
        text: &text,
        nonce: &nonce,
        integrity: "",
        parser_inserted: false,
    };
    if !ask(shared, check) {
        state.clear_children(node);
    }
}

/// Checks the `href` of a `<base>` and takes it away if it is refused.
pub(crate) fn check_base(shared: &Shared, state: &mut State, node: NodeId) {
    let Some(href) = state.doc.attr(node, atoms::HREF) else {
        return;
    };
    let own = url::Url::parse(&state.url);
    let Some(target) = own.ok().and_then(|u| u.join(href).ok()) else {
        return;
    };
    if !allows(shared, ContentKind::BaseUrl, target.as_str()) {
        let _ = state.remove_attribute(node, atoms::HREF);
        state.base = None;
    }
}

/// Whether a `style` attribute may get this value.
pub(crate) fn admit_style_attribute(shared: &Shared, text: &str) -> bool {
    text.trim().is_empty() || allows(shared, ContentKind::StyleAttribute, text)
}

/// Parses markup and takes out the `style` attributes that are refused.
pub(crate) fn parse_markup(
    shared: &Shared,
    state: &mut State,
    context: NodeId,
    html: &str,
    (scripts, shadows): (bool, bool),
    counted: usize,
) -> Vec<NodeId> {
    let before = state.doc.node_count();
    let nodes = state.parse_markup(context, html, scripts, shadows);
    // In case it was more than the estimate, which `counted` nodes are for.
    let made = state.doc.node_count().saturating_sub(before);
    state.created = state.created.saturating_add(made.saturating_sub(counted));
    strip_styles(shared, state, &nodes);
    if scripts && shared.trusted.get() != TrustedTypes::Free {
        // The markup was a trusted type, or has been let through.
        let mut all = Vec::new();
        for &n in &nodes {
            crate::node::subtree(&state.doc, n, &mut all);
        }
        for n in all.into_iter().filter(|&n| state.doc.tag(n) == Some(atoms::SCRIPT)) {
            let text = crate::scripts::script_text(&state.doc, n);
            state.policy.texts.insert(n, text.into());
        }
    }
    nodes
}

/// Takes the `style` attributes that are refused out of parsed trees.
pub(crate) fn strip_styles(shared: &Shared, state: &mut State, nodes: &[NodeId]) {
    if state.policy.on {
        let mut all = Vec::new();
        for &n in nodes {
            crate::node::subtree(&state.doc, n, &mut all);
        }
        strip_own_styles(shared, state, all.into_iter());
    }
}

/// The same for these nodes, without what is in them.
pub(crate) fn strip_own_styles(shared: &Shared, state: &mut State, nodes: impl Iterator<Item = NodeId>) {
    let refused = |&n: &NodeId| {
        let text = state.doc.attr(n, atoms::STYLE);
        text.is_some_and(|text| !admit_style_attribute(shared, text))
    };
    let styled: Vec<NodeId> = nodes.filter(refused).collect();
    for n in styled {
        let _ = state
            .doc
            .remove_attr_ns(n, lean_dom::Namespace::None, atoms::STYLE);
    }
}

/// Runs a change that comes from the CSS object model on a `<style>` element.
pub(crate) fn trusted_style(state: &mut State, node: NodeId, change: impl FnOnce(&mut State)) {
    let on = std::mem::replace(&mut state.policy.on, false);
    change(state);
    state.policy.on = on;
    if on {
        state.policy.trusted.insert(node);
    }
}

/// Whether the text of a script is not what the parser put there, nor what a
/// trusted type has given it since.
pub(crate) fn is_touched(state: &State, node: NodeId) -> bool {
    state.policy.touched.contains(&node)
        && state.policy.texts.get(&node).is_none_or(|t| **t != *crate::scripts::script_text(&state.doc, node))
}

/// The children or the text of `parent` changed.
#[inline]
pub(crate) fn text_changed(state: &mut State, parent: NodeId) {
    if matches!(state.doc.tag(parent), Some(atoms::STYLE | atoms::SCRIPT)) {
        note_text(state, parent);
    }
}

fn note_text(state: &mut State, parent: NodeId) {
    if state.doc.tag(parent) == Some(atoms::STYLE) {
        if !state.policy.on {
            return;
        }
        state.policy.trusted.remove(&parent);
        if state.is_connected(parent) {
            state.index.arrived.push(parent);
        }
    } else if state.doc.tag(parent) == Some(atoms::SCRIPT) {
        state.policy.touched.insert(parent);
    }
}

/// Whether elements with this tag are looked at when they arrive.
#[inline]
pub(crate) fn is_watched(doc: &Document, node: NodeId) -> bool {
    matches!(doc.tag(node), Some(atoms::STYLE | atoms::BASE))
}
