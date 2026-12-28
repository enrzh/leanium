//! ES modules: the module map, graph loading and dynamic `import()`.
//!
//! The runtime never fetches. It lists the URLs it needs
//! ([`JsRuntime::take_module_requests`](crate::JsRuntime::take_module_requests)),
//! the embedder answers each, and once a graph is complete it can run.

use std::collections::{HashMap, HashSet};

use lean_dom::NodeId;
use url::Url;

use crate::error::{JsError, JsErrorKind};
use crate::event_loop;
use crate::ffi;
use crate::policy::{self, ScriptMeta};
use crate::state::Shared;
use crate::strings::{js_name, js_str};

/// What a module is: the `type` of the import attributes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ModuleType {
    /// Without one.
    #[default]
    JavaScript,
    /// `json`: its `default` is the value. Nothing in it runs.
    Json,
    /// `css`: its `default` is a `CSSStyleSheet`. Not in workers.
    Css,
}

/// A module to be fetched, and what it is known by: one URL may stand for
/// modules of several types.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ModuleRequest {
    /// The absolute URL.
    pub url: String,
    /// What the import says it is.
    pub kind: ModuleType,
}

/// A module that has come.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleSource {
    /// The URL after redirects.
    pub url: String,
    /// The `Content-Type`. What is not JavaScript is refused here if it is of
    /// the wrong kind; for JavaScript the embedder has to look.
    pub mime: String,
    /// The source, decoded as UTF-8.
    pub text: String,
}

impl ModuleRequest {
    /// One of JavaScript.
    pub fn script(url: impl Into<String>) -> ModuleRequest {
        let kind = ModuleType::JavaScript;
        ModuleRequest { url: url.into(), kind }
    }
}

impl ModuleSource {
    /// JavaScript, whose `Content-Type` was looked at before.
    pub fn script(url: impl Into<String>, text: impl Into<String>) -> ModuleSource {
        ModuleSource {
            url: url.into(),
            mime: String::new(),
            text: text.into(),
        }
    }
}

impl ModuleType {
    /// Whether an answer of this type can be such a module.
    fn takes(self, mime: &str) -> bool {
        let essence = mime.split(';').next().unwrap_or("").trim_ascii().to_ascii_lowercase();
        match self {
            ModuleType::JavaScript => true,
            ModuleType::Json => {
                let is_name = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic() && b != b'/');
                let parts = essence.split_once('/').filter(|(a, b)| is_name(a) && is_name(b));
                matches!(essence.as_str(), "application/json" | "text/json") || parts.is_some_and(|(_, b)| b.ends_with("+json"))
            }
            ModuleType::Css => essence == "text/css",
        }
    }
}

enum Entry {
    Fetching,
    Failed(String),
    /// JSON that is none.
    Invalid(String),
    Ready(v8::Global<v8::Module>),
}

/// An `import()` that waits for its graph.
struct Dynamic {
    key: ModuleRequest,
    resolver: v8::Global<v8::PromiseResolver>,
}

#[derive(Default)]
pub(crate) struct ModuleMap {
    entries: HashMap<ModuleRequest, Entry>,
    /// Identity hash -> modules with what belongs to them.
    made: HashMap<i32, Vec<Made>>,
    requests: Vec<ModuleRequest>,
    dynamic: Vec<Dynamic>,
    /// Set when one of those may not have to wait for the network.
    pub dynamic_ready: bool,
    /// An interrupt has cut off a delivery. What arrives with it waits for
    /// the next task, or each module could take as long.
    pub held: bool,
    /// `imports` of the import map: specifier or prefix ending in `/`.
    imports: HashMap<String, Option<String>>,
    /// `integrity` of the import map, by URL.
    integrity: HashMap<String, String>,
    /// How each module was fetched, which is how its imports are.
    meta: HashMap<ModuleRequest, ScriptMeta>,
    inline_count: u32,
}

struct Made {
    module: v8::Global<v8::Module>,
    /// Its base URL.
    base: String,
    /// The `default` of one that is not JavaScript.
    value: Option<v8::Global<v8::Value>>,
}

/// A module script of the document, to be run with
/// [`JsRuntime::run_module`](crate::JsRuntime::run_module).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleScript {
    pub(crate) key: ModuleRequest,
    /// The script element.
    pub node: NodeId,
}

impl ModuleMap {
    pub fn take_requests(&mut self) -> Vec<ModuleRequest> {
        std::mem::take(&mut self.requests)
    }

    pub fn has_requests(&self) -> bool {
        !self.requests.is_empty()
    }

    /// Modules that were asked for and have not come.
    pub fn loading(&self) -> usize {
        let waiting = |e: &&Entry| matches!(e, Entry::Fetching);
        self.entries.values().filter(waiting).count()
    }

    /// Asks for a module unless the map knows it. `meta` is that of the
    /// importing script, and `checked` says that the embedder has already
    /// decided to load it.
    fn want(&mut self, shared: &Shared, key: &ModuleRequest, meta: &ScriptMeta, checked: bool) {
        if self.entries.contains_key(key) {
            return;
        }
        let url = key.url.as_str();
        let integrity = self.integrity.get(url).map_or("", String::as_str);
        if !checked && !policy::admit_module(shared, key, integrity, meta) {
            let why = "refused by the content security policy".to_owned();
            self.entries.insert(key.clone(), Entry::Failed(why));
            return;
        }
        if !integrity.is_empty() {
            shared.host.borrow_mut().module_integrity(url, integrity);
        }
        if *meta != ScriptMeta::default() {
            self.meta.insert(key.clone(), meta.clone());
        }
        self.entries.insert(key.clone(), Entry::Fetching);
        self.requests.push(key.clone());
    }

    /// Resolves a module specifier.
    fn resolve(&self, specifier: &str, base: &str) -> Result<String, String> {
        let base = Url::parse(base).ok();
        let relative = ["/", "./", "../"].iter().any(|p| specifier.starts_with(p));
        let direct = if relative {
            base.as_ref().and_then(|b| b.join(specifier).ok())
        } else {
            Url::parse(specifier).ok()
        };
        let key = direct.as_ref().map_or(specifier, |u| u.as_str());
        let prefix_allowed = direct.as_ref().is_none_or(|url| {
            matches!(
                url.scheme(),
                "ftp" | "file" | "http" | "https" | "ws" | "wss"
            )
        });
        let mapped = self
            .imports
            .iter()
            .filter(|(from, _)| {
                from.as_str() == key
                    || (prefix_allowed && from.ends_with('/') && key.starts_with(from.as_str()))
            })
            .max_by_key(|(from, _)| from.len());
        if let Some((from, to)) = mapped {
            let blocked = || format!("Import map blocked module specifier \"{specifier}\"");
            let to = to.as_ref().ok_or_else(blocked)?;
            if from == key {
                return Ok(to.clone());
            }
            // Resolve the suffix as a URL and reject backtracking above the
            // package, including percent-encoded dot segments.
            let url = Url::parse(to)
                .and_then(|base| base.join(&key[from.len()..]))
                .map_err(|_| blocked())?;
            if !url.as_str().starts_with(to.as_str()) {
                return Err(blocked());
            }
            return Ok(url.into());
        }
        direct
            .map(String::from)
            .ok_or_else(|| format!("Failed to resolve module specifier \"{specifier}\""))
    }

    fn made(&self, module: v8::Local<v8::Module>) -> Option<&Made> {
        let all = self.made.get(&module.get_identity_hash().get())?;
        all.iter().find(|made| module == made.module)
    }

    fn url_of(&self, module: v8::Local<v8::Module>) -> &str {
        self.made(module).map_or("", |made| &made.base)
    }

    fn keep(
        &mut self,
        scope: &v8::PinScope,
        key: &ModuleRequest,
        module: v8::Local<v8::Module>,
        base: &str,
        value: Option<v8::Global<v8::Value>>,
    ) {
        let made = Made {
            module: v8::Global::new(scope, module),
            base: base.to_owned(),
            value,
        };
        self.entries.insert(key.clone(), Entry::Ready(made.module.clone()));
        let all = self.made.entry(module.get_identity_hash().get());
        all.or_default().push(made);
    }
}

/// The type that import attributes ask for: a list of names and values, each
/// followed by `step - 2` things more. An error if there is one that nobody
/// knows, with whether it is the name.
fn type_of(
    scope: &mut v8::PinScope,
    attributes: v8::Local<v8::FixedArray>,
    step: usize,
) -> Result<ModuleType, (bool, String)> {
    let mut kind = ModuleType::JavaScript;
    let text = |i: usize| {
        let value = attributes.get(scope, i).and_then(|v| v8::Local::<v8::Value>::try_from(v).ok());
        value.map_or(String::new(), |v| v.to_rust_string_lossy(scope))
    };
    let inside = |shared: &Shared| shared.inside.is_some();
    let mut found = Vec::new();
    for i in (0..attributes.length()).step_by(step) {
        found.push((text(i), text(i + 1)));
    }
    if let Some((name, _)) = found.iter().find(|(name, _)| name != "type") {
        return Err((true, format!("the import attribute '{name}' is not supported")));
    }
    for (_, value) in found {
        kind = match value.as_str() {
            "json" => ModuleType::Json,
            "css" if !inside(ffi::shared(scope)) => ModuleType::Css,
            _ => return Err((false, format!("'{value}' is not a type of module"))),
        };
    }
    Ok(kind)
}

/// The modules a module asks for: specifiers and types.
fn specifiers(
    scope: &mut v8::PinScope,
    module: v8::Local<v8::Module>,
) -> Vec<(String, Result<ModuleType, (bool, String)>)> {
    let requests = module.get_module_requests();
    (0..requests.length())
        .filter_map(|i| {
            let request = requests.get(scope, i)?;
            let request = v8::Local::<v8::ModuleRequest>::try_from(request).ok()?;
            let kind = type_of(scope, request.get_import_attributes(), 3);
            Some((request.get_specifier().to_rust_string_lossy(scope), kind))
        })
        .collect()
}

/// Compiles a module and asks for its dependencies.
fn compile(scope: &mut v8::PinScope, key: &ModuleRequest, base: &str, source: &str) -> Result<(), String> {
    if !crate::limits::may_compile(scope, source.len()) {
        return Err(crate::limits::TOO_MUCH_SOURCE.to_owned());
    }
    v8::scope!(let scope, scope);
    v8::tc_scope!(let tc, scope);
    let shared = ffi::shared(tc);
    let meta = shared
        .modules
        .borrow()
        .meta
        .get(key)
        .cloned()
        .unwrap_or_default();
    let inside = !shared.place.is_main();
    let options = (inside || shared.policed.get()).then(|| meta.to_options(tc));
    let text = js_str(tc, source);
    let name = js_str(tc, base).into();
    let origin =
        v8::ScriptOrigin::new(tc, name, 0, 0, false, -1, None, false, false, true, options);
    let Some(module) = crate::codecache::module(tc, source, text, &origin) else {
        return Err(event_loop::caught(tc).error.to_string());
    };
    if let Some(id) = module.script_id() {
        crate::frames::note_script(tc, id);
    }
    let mut wanted = Vec::new();
    for (specifier, kind) in specifiers(tc, module) {
        let kind = kind.map_err(|(name, why)| format!("{}: {why}", if name { "SyntaxError" } else { "TypeError" }))?;
        wanted.push((specifier, kind));
    }
    let map = &mut *shared.modules.borrow_mut();
    map.keep(tc, key, module, base, None);
    for (specifier, kind) in wanted {
        // One that does not resolve fails when the graph is linked.
        if let Ok(url) = map.resolve(&specifier, base) {
            map.want(shared, &ModuleRequest { url, kind }, &meta, false);
        }
    }
    Ok(())
}

/// Makes a module of a value that is no script. `Err` with `true` if it is
/// JSON that cannot be read.
fn wrap_value(scope: &mut v8::PinScope, key: &ModuleRequest, source: &ModuleSource) -> Result<(), (bool, String)> {
    if !key.kind.takes(&source.mime) {
        return Err((false, format!("'{}' is the wrong type of content", source.mime)));
    }
    if !crate::limits::may_compile(scope, source.text.len()) {
        return Err((false, crate::limits::TOO_MUCH_SOURCE.to_owned()));
    }
    v8::scope!(let scope, scope);
    v8::tc_scope!(let tc, scope);
    let text = js_str(tc, source.text.strip_prefix('\u{feff}').unwrap_or(&source.text));
    let from = js_str(tc, &source.url);
    let value = match key.kind {
        ModuleType::Css => crate::events::made_by_prelude(tc, crate::events::Call::StyleSheet, &[text, from]),
        _ => v8::json::parse(tc, text),
    };
    let Some(value) = value else {
        let thrown = event_loop::caught(tc);
        return Err((key.kind == ModuleType::Json, thrown.error.message));
    };
    let export = js_name(tc, "default");
    let module = v8::Module::create_synthetic_module(tc, from, &[export], ffi::evaluate_value);
    let value = v8::Global::new(tc, value);
    ffi::shared(tc).modules.borrow_mut().keep(tc, key, module, &source.url, Some(value));
    Ok(())
}

/// V8 evaluates one of these modules: gives it its value.
pub(crate) fn on_evaluate<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    module: v8::Local<'s, v8::Module>,
) -> Option<v8::Local<'s, v8::Value>> {
    let shared = ffi::shared(scope);
    let value = {
        let map = shared.modules.borrow();
        let value = map.made(module).and_then(|made| made.value.as_ref());
        value.map(|v| v8::Local::new(scope, v))
    };
    let value = value.unwrap_or_else(|| v8::undefined(scope).into());
    let name = js_name(scope, "default");
    module.set_synthetic_module_export(scope, name, value)?;
    let resolver = v8::PromiseResolver::new(scope)?;
    let nothing = v8::undefined(scope).into();
    resolver.resolve(scope, nothing)?;
    Some(resolver.get_promise(scope).into())
}

/// Adds a module script; `inline` is its text if it has no `src`.
pub(crate) fn add_script(
    scope: &mut v8::PinScope,
    node: NodeId,
    url: &str,
    inline: Option<&str>,
) -> ModuleScript {
    let shared = ffi::shared(scope);
    let (meta, scripted) = {
        let state = shared.state.borrow();
        (
            policy::script_meta(&state, node),
            policy::is_scripted(&state, node),
        )
    };
    let key = match inline {
        None => {
            let map = &mut *shared.modules.borrow_mut();
            let key = ModuleRequest::script(url);
            map.want(shared, &key, &meta, !scripted);
            key
        }
        Some(source) => {
            let key = {
                let map = &mut *shared.modules.borrow_mut();
                map.inline_count += 1;
                let key = ModuleRequest::script(format!("inline:{}", map.inline_count));
                if meta != ScriptMeta::default() {
                    map.meta.insert(key.clone(), meta);
                }
                key
            };
            let made = match policy::admit_taken(scope, node, source) {
                Ok(other) => compile(scope, &key, url, other.as_deref().unwrap_or(source)),
                Err(()) => Err("TypeError: the text of the module is no trusted type".to_owned()),
            };
            if let Err(message) = made {
                let mut map = shared.modules.borrow_mut();
                map.entries.insert(key.clone(), Entry::Failed(message));
            }
            key
        }
    };
    ModuleScript { key, node }
}

/// Takes the answer to a request. After an interrupt, those that arrive before
/// the next task only wait.
pub(crate) fn complete(
    scope: &mut v8::PinScope,
    key: &ModuleRequest,
    result: Result<ModuleSource, String>,
) {
    let shared = ffi::shared(scope);
    let outcome = result.map_err(|why| (false, why)).and_then(|source| match key.kind {
        ModuleType::JavaScript => compile(scope, key, &source.url, &source.text).map_err(|why| (false, why)),
        _ => wrap_value(scope, key, &source),
    });
    if let Err((invalid, why)) = outcome {
        let mut map = shared.modules.borrow_mut();
        let entry = if invalid { Entry::Invalid(why) } else { Entry::Failed(why) };
        map.entries.insert(key.clone(), entry);
    }
    if shared.modules.borrow().held {
        hold(scope);
        return;
    }
    let batch = event_loop::Batch::begin(scope);
    settle_dynamic(scope);
    event_loop::checkpoint(scope);
    if batch.is_cut(scope) {
        hold(scope);
    }
}

/// Puts off all `import()` calls of the current document to a task.
fn hold(scope: &v8::Isolate) {
    let shared = ffi::shared(scope);
    let map = &mut *shared.modules.borrow_mut();
    map.held = true;
    map.dynamic_ready = !shared.heap.is_full();
}

/// Whether every module below `key` has arrived or failed.
pub(crate) fn is_complete(scope: &mut v8::PinScope, key: &ModuleRequest) -> bool {
    let shared = ffi::shared(scope);
    let mut seen = HashSet::from([key.clone()]);
    let mut todo = vec![key.clone()];
    while let Some(key) = todo.pop() {
        v8::scope!(let scope, scope);
        let module = match shared.modules.borrow().entries.get(&key) {
            Some(Entry::Fetching) | None => return false,
            Some(Entry::Failed(_) | Entry::Invalid(_)) => continue,
            Some(Entry::Ready(m)) => v8::Local::new(scope, m),
        };
        let wanted = specifiers(scope, module);
        let map = shared.modules.borrow();
        let base = map.url_of(module).to_owned();
        for (specifier, kind) in wanted {
            if let (Ok(url), Ok(kind)) = (map.resolve(&specifier, &base), kind) {
                let key = ModuleRequest { url, kind };
                if seen.insert(key.clone()) {
                    todo.push(key);
                }
            }
        }
    }
    true
}

/// Links and evaluates a complete graph. Returns the module and the promise
/// of its evaluation, or `None` with an exception pending.
fn evaluate<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    key: &ModuleRequest,
) -> Option<(v8::Local<'s, v8::Module>, v8::Local<'s, v8::Value>)> {
    let shared = ffi::shared(scope);
    let found = match shared.modules.borrow().entries.get(key) {
        Some(Entry::Ready(m)) => Ok(v8::Local::new(scope, m)),
        Some(entry) => Err(entry.why(&key.url)),
        None => Err((false, "module is not loaded".to_owned())),
    };
    let module = match found {
        Ok(module) => module,
        Err(why) => {
            throw_why(scope, &why);
            return None;
        }
    };
    if module.get_status() == v8::ModuleStatus::Uninstantiated {
        module.instantiate_module(scope, ffi::resolve_module)?;
    }
    let promise = module.evaluate(scope)?;
    Some((module, promise))
}

impl Entry {
    /// Why this is no module, and whether that is a `SyntaxError`.
    fn why(&self, url: &str) -> (bool, String) {
        match self {
            Entry::Failed(why) => (false, format!("Failed to load module {url}: {why}")),
            Entry::Invalid(why) => (true, format!("{url}: {why}")),
            Entry::Fetching | Entry::Ready(_) => (false, format!("Module {url} is not loaded")),
        }
    }
}

fn throw_why(scope: &mut v8::PinScope, (syntax, message): &(bool, String)) {
    if !syntax {
        return throw(scope, message);
    }
    let message = js_str(scope, message);
    let error = v8::Exception::syntax_error(scope, message);
    scope.throw_exception(error);
}

fn throw(scope: &mut v8::PinScope, message: &str) {
    let message = js_str(scope, message);
    let error = v8::Exception::type_error(scope, message);
    scope.throw_exception(error);
}

/// Runs a module script whose graph is complete.
pub(crate) fn run(scope: &mut v8::PinScope, script: &ModuleScript) -> Result<(), JsError> {
    v8::scope!(let scope, scope);
    v8::tc_scope!(let tc, scope);
    // A module that did not arrive is an `error` event at the script element,
    // which is up to the embedder; what goes wrong later is an exception.
    let arrived = matches!(
        ffi::shared(tc).modules.borrow().entries.get(&script.key),
        Some(Entry::Ready(_))
    );
    let Some((_, promise)) = evaluate(tc, &script.key) else {
        let mut thrown = event_loop::caught(tc);
        // None of it has run, which whoever made a worker is to hear.
        if ffi::shared(tc).inside.is_some() && thrown.error.kind == JsErrorKind::Exception {
            thrown.error.kind = JsErrorKind::Compile;
        }
        if arrived && event_loop::fire_error(tc, &thrown) {
            return Ok(());
        }
        return Err(thrown.error);
    };
    let Ok(promise) = v8::Local::<v8::Promise>::try_from(promise) else {
        return Ok(());
    };
    if promise.state() == v8::PromiseState::Rejected {
        // Reported here, not as an unhandled rejection.
        promise.mark_as_handled();
        let reason = promise.result(tc);
        let thrown = event_loop::describe(tc, reason, "Uncaught");
        if !event_loop::fire_error(tc, &thrown) {
            return Err(thrown.error);
        }
    }
    Ok(())
}

/// The callback of `Module::instantiate_module`.
pub(crate) fn on_resolve<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    specifier: v8::Local<'s, v8::String>,
    attributes: v8::Local<'s, v8::FixedArray>,
    referrer: v8::Local<'s, v8::Module>,
) -> Option<v8::Local<'s, v8::Module>> {
    let kind = type_of(scope, attributes, 3);
    let shared = ffi::shared(scope);
    let specifier = specifier.to_rust_string_lossy(scope);
    let found = {
        let map = shared.modules.borrow();
        let base = map.url_of(referrer).to_owned();
        let url = map.resolve(&specifier, &base).map_err(|why| (false, why));
        url.and_then(|url| {
            let key = ModuleRequest { url, kind: kind? };
            match map.entries.get(&key) {
                Some(Entry::Ready(m)) => Ok(v8::Local::new(scope, m)),
                Some(entry) => Err(entry.why(&key.url)),
                None => Err(Entry::Fetching.why(&key.url)),
            }
        })
    };
    match found {
        Ok(module) => Some(module),
        Err(why) => {
            throw_why(scope, &why);
            None
        }
    }
}

/// The callback behind `import(specifier)`.
pub(crate) fn on_dynamic_import<'s, 'i>(
    scope: &mut v8::PinScope<'s, 'i>,
    options: v8::Local<'s, v8::Data>,
    referrer: v8::Local<'s, v8::Value>,
    specifier: v8::Local<'s, v8::String>,
    attributes: v8::Local<'s, v8::FixedArray>,
) -> Option<v8::Local<'s, v8::Promise>> {
    let resolver = v8::PromiseResolver::new(scope)?;
    let promise = resolver.get_promise(scope);
    if crate::frames::in_world(scope) {
        // The module would run in the page.
        let why = js_str(scope, "content scripts cannot import modules");
        let error = v8::Exception::type_error(scope, why);
        resolver.reject(scope, error);
        return Some(promise);
    }
    crate::frames::at_home(scope, |scope| {
        let kind = type_of(scope, attributes, 2);
        import(scope, resolver, options, referrer, (specifier, kind));
    });
    Some(promise)
}

/// Fetches what `import(specifier)` needs, or rejects it.
fn import(
    scope: &mut v8::PinScope,
    resolver: v8::Local<v8::PromiseResolver>,
    options: v8::Local<v8::Data>,
    referrer: v8::Local<v8::Value>,
    (specifier, kind): (v8::Local<v8::String>, Result<ModuleType, (bool, String)>),
) {
    let shared = ffi::shared(scope);
    let specifier = specifier.to_rust_string_lossy(scope);
    let mut base = if referrer.is_string() {
        referrer.to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    if Url::parse(&base).is_err() {
        // Code from `eval` or a timer string has no URL of its own.
        let own = shared.state.borrow_mut().base_url();
        base = own.map(String::from).unwrap_or_default();
    }
    let key = {
        let map = &mut *shared.modules.borrow_mut();
        let key = kind.map_err(|(_, why)| why).and_then(|kind| {
            let url = map.resolve(&specifier, &base)?;
            Ok(ModuleRequest { url, kind })
        });
        if let Ok(key) = &key {
            let meta = if shared.policed.get() {
                ffi::script_meta(scope, options)
            } else {
                ScriptMeta::default()
            };
            map.want(shared, key, &meta, false);
        }
        key
    };
    match key {
        Ok(key) => {
            let resolver = v8::Global::new(scope, resolver);
            let map = &mut *shared.modules.borrow_mut();
            map.dynamic_ready |= !matches!(map.entries.get(&key), Some(Entry::Fetching));
            map.dynamic.push(Dynamic { key, resolver });
        }
        Err(why) => {
            let message = js_str(scope, &why);
            let error = v8::Exception::type_error(scope, message);
            resolver.reject(scope, error);
        }
    }
}

/// Settles the `import()` calls whose graphs are complete.
pub(crate) fn settle_dynamic(scope: &mut v8::PinScope) {
    let shared = ffi::shared(scope);
    let waiting = {
        let map = &mut *shared.modules.borrow_mut();
        map.dynamic_ready = false;
        std::mem::take(&mut map.dynamic)
    };
    let mut left = Vec::new();
    let batch = event_loop::Batch::begin(scope);
    for d in waiting {
        if batch.is_cut(scope) {
            // The others have a task of their own.
            shared.modules.borrow_mut().dynamic_ready = !shared.heap.is_full();
            left.push(d);
            continue;
        }
        if !is_complete(scope, &d.key) {
            left.push(d);
            continue;
        }
        v8::scope!(let scope, scope);
        v8::tc_scope!(let tc, scope);
        let resolver = v8::Local::new(tc, &d.resolver);
        match evaluate(tc, &d.key) {
            Some((module, promise)) => {
                let namespace = module.get_module_namespace();
                match v8::Local::<v8::Promise>::try_from(promise) {
                    // `evaluation.then(() => namespace)`
                    Ok(evaluation) => {
                        let then = v8::Function::builder(return_data).data(namespace).build(tc);
                        if let Some(p) = then.and_then(|f| evaluation.then(tc, f)) {
                            resolver.resolve(tc, p.into());
                        }
                    }
                    Err(_) => {
                        resolver.resolve(tc, namespace);
                    }
                }
            }
            None if tc.has_terminated() => {
                let thrown = event_loop::caught(tc);
                event_loop::report(tc, thrown);
            }
            None => {
                let error = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                tc.reset();
                resolver.reject(tc, error);
            }
        }
    }
    shared.modules.borrow_mut().dynamic.append(&mut left);
}

fn return_data(
    _scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
) {
    rv.set(args.data());
}

/// Fills in `import.meta`.
pub(crate) fn on_import_meta(
    scope: &mut v8::PinScope,
    module: v8::Local<v8::Module>,
    meta: v8::Local<v8::Object>,
) {
    let shared = ffi::shared(scope);
    let url = {
        let map = shared.modules.borrow();
        map.url_of(module).to_owned()
    };
    let (key, value) = (js_name(scope, "url"), js_str(scope, &url));
    meta.create_data_property(scope, key.into(), value.into());
    if let Some(resolve) = v8::Function::builder(meta_resolve)
        .data(value.into())
        .build(scope)
    {
        let key = js_name(scope, "resolve");
        meta.create_data_property(scope, key.into(), resolve.into());
    }
}

fn meta_resolve(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
) {
    let specifier = args.get(0).to_rust_string_lossy(scope);
    let base = args.data().to_rust_string_lossy(scope);
    let found = crate::frames::at_home(scope, |scope| {
        let modules = ffi::shared(scope).modules.borrow();
        modules.resolve(&specifier, &base)
    });
    match found {
        Ok(url) => rv.set(js_str(scope, &url).into()),
        Err(why) => throw(scope, &why),
    }
}

/// Reads an import map. Only `imports` and `integrity` are supported, not
/// `scopes`.
pub(crate) fn set_import_map(
    scope: &mut v8::PinScope,
    json: &str,
    base: &str,
) -> Result<(), JsError> {
    v8::scope!(let scope, scope);
    v8::tc_scope!(let tc, scope);
    let text = js_str(tc, json);
    let Some(map) = v8::json::parse(tc, text) else {
        return Err(event_loop::caught(tc).error);
    };
    let Ok(map) = v8::Local::<v8::Object>::try_from(map) else {
        return Ok(());
    };
    let base = Url::parse(base).ok();
    let absolute = |s: &str| match &base {
        Some(b) if ["/", "./", "../"].iter().any(|p| s.starts_with(p)) => {
            b.join(s).ok().map(String::from)
        }
        _ => Url::parse(s).ok().map(String::from),
    };
    for (from, target) in string_entries(tc, map, "imports") {
        if from.is_empty() {
            continue;
        }
        let from = absolute(&from).unwrap_or(from);
        let target = target
            .and_then(|s| absolute(&s))
            .filter(|s| !from.ends_with('/') || s.ends_with('/'));
        let map = &mut *ffi::shared(tc).modules.borrow_mut();
        map.imports.entry(from).or_insert(target);
    }
    for (url, integrity) in string_entries(tc, map, "integrity") {
        if let (Some(url), Some(integrity)) = (absolute(&url), integrity) {
            let map = &mut *ffi::shared(tc).modules.borrow_mut();
            // The first map that names a module counts.
            map.integrity.entry(url).or_insert(integrity);
        }
    }
    Ok(())
}

/// Non-string import targets block the corresponding specifier.
fn string_entries(
    scope: &mut v8::PinScope,
    map: v8::Local<v8::Object>,
    key: &str,
) -> Vec<(String, Option<String>)> {
    let mut found = Vec::new();
    let key = js_name(scope, key);
    let object = map
        .get(scope, key.into())
        .and_then(|i| v8::Local::<v8::Object>::try_from(i).ok());
    let Some(object) = object else { return found };
    let Some(names) = object.get_own_property_names(scope, Default::default()) else {
        return found;
    };
    for i in 0..names.length() {
        let Some(name) = names.get_index(scope, i) else {
            continue;
        };
        let Some(value) = object.get(scope, name) else {
            continue;
        };
        found.push((
            name.to_rust_string_lossy(scope),
            value.is_string().then(|| value.to_rust_string_lossy(scope)),
        ));
    }
    found
}
