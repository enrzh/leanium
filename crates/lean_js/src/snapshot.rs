//! Startup snapshots: a context with all templates and the built-in
//! JavaScript already run, made once and embedded in the binary.
//!
//! Making a runtime then means deserialising that heap instead of building
//! the templates, parsing and running about 4,000 lines of JavaScript. What
//! depends on the page (URL, user agent, viewport) is set afterwards by the
//! prelude's `configure` function.
//!
//! Two files are embedded, one per [`JsMode`], because the global object of a
//! jitless context lacks `WebAssembly`. Each starts with a header that says
//! what it was made from; a snapshot of other sources, another target or
//! another pointer width is not used and the runtime builds its context the
//! slow way. `cargo run --release -p lean_js --example snapshot` makes both,
//! and the test `snapshot_is_current` fails while they are stale.

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};

use crate::bindings::Templates;
use crate::error::{JsError, JsErrorKind};
use crate::ffi;
use crate::platform::{self, JsMode};
use crate::state::Heap;

thread_local! {
    static RECORDING: RefCell<Option<Vec<v8::ExternalReference>>> = const { RefCell::new(None) };
}

fn record(reference: v8::ExternalReference) {
    RECORDING.with(|list| {
        if let Some(list) = list.borrow_mut().as_mut() {
            list.push(reference);
        }
    });
}

/// Notes a native function that goes into a template, while the list of
/// external references is being collected.
#[inline]
pub(crate) fn record_function(callback: impl v8::MapFnTo<v8::FunctionCallback>) {
    record_raw(callback.map_fn_to());
}

/// [`record_function`] for one from [`ffi::quick`].
pub(crate) fn record_raw(function: v8::FunctionCallback) {
    record(v8::ExternalReference { function });
}

/// Notes the callbacks of an indexed property handler.
pub(crate) fn record_indexed(
    getter: impl v8::MapFnTo<v8::IndexedPropertyGetterCallback>,
    query: impl v8::MapFnTo<v8::IndexedPropertyQueryCallback>,
    enumerator: impl v8::MapFnTo<v8::IndexedPropertyEnumeratorCallback>,
) {
    record(v8::ExternalReference {
        indexed_getter: getter.map_fn_to(),
    });
    record(v8::ExternalReference {
        indexed_query: query.map_fn_to(),
    });
    record(v8::ExternalReference {
        enumerator: enumerator.map_fn_to(),
    });
}

/// The same for one that writes and names nothing.
pub(crate) fn record_indexed_writing(
    getter: impl v8::MapFnTo<v8::IndexedPropertyGetterCallback>,
    query: impl v8::MapFnTo<v8::IndexedPropertyQueryCallback>,
    setter: impl v8::MapFnTo<v8::IndexedPropertySetterCallback>,
) {
    let all = [
        v8::ExternalReference { indexed_getter: getter.map_fn_to() },
        v8::ExternalReference { indexed_query: query.map_fn_to() },
        v8::ExternalReference { indexed_setter: setter.map_fn_to() },
    ];
    all.into_iter().for_each(record);
}

/// The same for one that only reads.
pub(crate) fn record_named_reading(
    getter: impl v8::MapFnTo<v8::NamedPropertyGetterCallback>,
    query: impl v8::MapFnTo<v8::NamedPropertyQueryCallback>,
) {
    record(v8::ExternalReference {
        named_getter: getter.map_fn_to(),
    });
    record(v8::ExternalReference {
        named_query: query.map_fn_to(),
    });
}

/// Notes the callbacks of a named property handler.
pub(crate) fn record_named(
    getter: impl v8::MapFnTo<v8::NamedPropertyGetterCallback>,
    setter: impl v8::MapFnTo<v8::NamedPropertySetterCallback>,
    query: impl v8::MapFnTo<v8::NamedPropertyQueryCallback>,
    deleter: impl v8::MapFnTo<v8::NamedPropertyDeleterCallback>,
    enumerator: impl v8::MapFnTo<v8::NamedPropertyEnumeratorCallback>,
    definer: impl v8::MapFnTo<v8::NamedPropertyDefinerCallback>,
) {
    let all = [
        v8::ExternalReference { named_getter: getter.map_fn_to() },
        v8::ExternalReference { named_setter: setter.map_fn_to() },
        v8::ExternalReference { named_query: query.map_fn_to() },
        v8::ExternalReference { named_deleter: deleter.map_fn_to() },
        v8::ExternalReference { enumerator: enumerator.map_fn_to() },
        v8::ExternalReference { named_definer: definer.map_fn_to() },
    ];
    all.into_iter().for_each(record);
}

/// Notes the getter of a lazily resolved global.
pub(crate) fn record_lazy(getter: impl v8::MapFnTo<v8::AccessorNameGetterCallback>) {
    record(v8::ExternalReference {
        pointer: getter.map_fn_to() as usize as *mut std::ffi::c_void,
    });
}

/// The addresses V8 may meet in a serialised heap, in a fixed order. A
/// snapshot stores positions in this list, so the list must be the same when
/// the snapshot is made and when it is read.
///
/// It is found by building the templates once in a scratch isolate with
/// recording switched on, which costs a fraction of a millisecond per process.
pub(crate) fn references() -> &'static [v8::ExternalReference] {
    static LIST: OnceLock<ffi::References> = OnceLock::new();
    &LIST
        .get_or_init(|| {
            RECORDING.with(|list| *list.borrow_mut() = Some(Vec::new()));
            let mut isolate = v8::Isolate::new(v8::CreateParams::default());
            {
                v8::scope!(let scope, &mut isolate);
                let _ = Templates::new(scope);
                crate::html::record_references();
                record(v8::ExternalReference {
                    pointer: std::ptr::from_ref(&crate::runtime::PRELUDE)
                        .cast_mut()
                        .cast(),
                });
            }
            platform::close_tasks(&isolate);
            let forget = platform::Forget::new(&isolate);
            drop(isolate);
            drop(forget);
            let all = RECORDING
                .with(|list| list.borrow_mut().take())
                .unwrap_or_default();
            ffi::References::new(all)
        })
        .list()
}

// ----- the embedded files -----

/// Forces the alignment V8 expects for its data.
#[repr(C, align(16))]
struct Aligned<T: ?Sized>(T);

static JIT: &Aligned<[u8]> = &Aligned(*include_bytes!("snapshot_jit.bin"));
static JITLESS: &Aligned<[u8]> = &Aligned(*include_bytes!("snapshot_jitless.bin"));

const MAGIC: &[u8; 8] = b"LEANJSS1";
const HEADER: usize = 32;

/// What a snapshot must have been made from to be used here.
fn fingerprint() -> u64 {
    let hash = u64::from_str_radix(env!("LEAN_JS_SOURCE_HASH"), 16).unwrap_or(0);
    let mut extra = 0u64;
    if cfg!(feature = "pointer-compression") {
        extra |= 1;
    }
    if cfg!(target_arch = "aarch64") {
        extra |= 2;
    }
    if cfg!(target_os = "macos") {
        extra |= 4;
    }
    hash ^ (extra.wrapping_mul(0x9E37_79B9_7F4A_7C15))
}

/// The start of the file: magic and fingerprint, what [`staleness`] compares.
fn identity() -> [u8; 16] {
    let mut h = [0u8; 16];
    h[..8].copy_from_slice(MAGIC);
    h[8..16].copy_from_slice(&fingerprint().to_le_bytes());
    h
}

/// The whole header; V8 must be running, as the list of references is made
/// in a scratch isolate.
fn header() -> [u8; HEADER] {
    let mut h = [0u8; HEADER];
    h[..16].copy_from_slice(&identity());
    h[16..20].copy_from_slice(&(references().len() as u32).to_le_bytes());
    h
}

/// Whether snapshots may be used: `LEAN_JS_SNAPSHOT=0` switches them off.
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEAN_JS_SNAPSHOT").is_none_or(|v| v != "0"))
}

fn file(mode: JsMode) -> &'static [u8] {
    match mode {
        JsMode::Jit => &JIT.0,
        JsMode::Jitless => &JITLESS.0,
    }
}

/// How an embedded snapshot compares with this build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Staleness {
    /// Usable.
    Current,
    /// The file is empty.
    Missing,
    /// Made from other sources or for another target.
    Stale,
}

/// Whether the snapshot embedded for `mode` fits this build.
pub fn staleness(mode: JsMode) -> Staleness {
    let data = file(mode);
    if data.len() <= HEADER {
        Staleness::Missing
    } else if data[..16] == identity() {
        Staleness::Current
    } else {
        Staleness::Stale
    }
}

/// Whether this thread is making a snapshot.
pub(crate) fn is_made() -> bool {
    REHEARSAL.with(|r| r.borrow().is_some())
}

/// The snapshot to start an isolate from, if one is current.
fn blob(mode: JsMode) -> Option<v8::StartupData> {
    if !enabled() || is_made() || staleness(mode) != Staleness::Current {
        return None;
    }
    // The list of native callbacks must be the one the snapshot was made with.
    if file(mode)[16..20] != header()[16..20] {
        return None;
    }
    let data: &'static [u8] = &file(mode)[HEADER..];
    Some(v8::StartupData::from(data))
}

/// V8 shares read-only pages between live isolates. Even tests using only the
/// plain default context must use the same snapshot as concurrent runtimes.
/// The scratch isolate in `references` is dropped before this can return.
pub(crate) fn new_isolate(mode: JsMode, params: v8::CreateParams) -> (v8::OwnedIsolate, bool) {
    let Some(data) = blob(mode) else {
        return (v8::Isolate::new(params), false);
    };
    let params = params
        .snapshot_blob(data)
        .external_references(Cow::Borrowed(references()));
    (v8::Isolate::new(params), true)
}

/// The private key under which the global object holds the hooks list.
pub(crate) fn hooks_key<'s>(scope: &v8::PinScope<'s, '_, ()>) -> v8::Local<'s, v8::Private> {
    v8::Private::for_api(scope, Some(crate::strings::js_name(scope, "lean_js:hooks")))
}

// ----- making one -----

/// The steps of making a snapshot that concern the prelude.
#[derive(Clone)]
enum Rehearsal {
    /// The prelude runs from its source, and its script is kept.
    Running,
    /// The bytecode of the prelude after the rehearsal.
    Done(Rc<[u8]>),
}

thread_local! {
    static REHEARSAL: RefCell<Option<Rehearsal>> = const { RefCell::new(None) };
    static SCRIPT: RefCell<Option<v8::Global<v8::UnboundScript>>> = const { RefCell::new(None) };
}

/// Compiles the prelude, while a snapshot is made with the bytecode of the
/// functions that the rehearsal has called.
pub(crate) fn compile_prelude<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: v8::Local<'s, v8::String>,
    origin: &v8::ScriptOrigin<'s>,
) -> Option<v8::Local<'s, v8::Script>> {
    use v8::script_compiler::{compile, CachedData, CompileOptions, NoCacheReason, Source};
    let step = REHEARSAL.with(|r| r.borrow().clone());
    match step {
        None => v8::Script::compile(scope, source, Some(origin)),
        Some(Rehearsal::Running) => {
            let script = v8::Script::compile(scope, source, Some(origin))?;
            let unbound = script.get_unbound_script(scope);
            let unbound = v8::Global::new(scope, unbound);
            // Only that of the page, not those of its workers and frames.
            SCRIPT.with(|s| s.borrow_mut().get_or_insert(unbound).clone());
            Some(script)
        }
        Some(Rehearsal::Done(bytes)) => {
            // While a snapshot is made, V8's parser puts names where all
            // isolates share them, but the cache does not. It uses the names
            // that it finds, so they are made before. Another name for the
            // script keeps V8 from taking this one.
            let name = v8::String::new(scope, "lean_js:names")?;
            let other = v8::ScriptOrigin::new(
                scope, name.into(), 0, 0, false, -1, None, false, false, false, None,
            );
            let mut names = Source::new(source, Some(&other));
            let how = CompileOptions::EagerCompile;
            compile(scope, &mut names, how, NoCacheReason::NoReason)?;
            let data = CachedData::new(&bytes);
            let mut source = Source::new_with_cached_data(source, Some(origin), data);
            let how = CompileOptions::ConsumeCodeCache;
            let script = compile(scope, &mut source, how, NoCacheReason::NoReason)?;
            let used = source.get_cached_data().is_some_and(|c| !c.rejected());
            used.then_some(script)
        }
    }
}

/// Answers what the rehearsal asks.
struct Stage;

impl crate::JsHost for Stage {
    // No page runs while a snapshot is made.
    fn trusted_types(&mut self) -> crate::TrustedTypes {
        crate::TrustedTypes::Free
    }
    fn allows_trusted_policy(&mut self, _: &str, _: bool) -> bool {
        true
    }
    fn trusted_types_violated(&mut self, _: &str, _: &str) {}
    fn worker_trusted_types(&mut self, _: u32, _: &str) -> Option<crate::TrustedTypes> {
        None
    }
    fn worker_types_violated(&mut self, _: u32, _: &str, _: &str) {}
    fn worker_allows_policy(&mut self, _: u32, _: &str, _: bool) -> bool {
        true
    }
    fn log(&mut self, _: crate::LogLevel, _: &str) {}
    fn observes_layout(&mut self) -> bool {
        true
    }
    fn element_layout(
        &mut self,
        _: &crate::DomView,
        _: lean_dom::NodeId,
    ) -> Option<crate::ElementLayout> {
        Some(crate::ElementLayout::default())
    }
}

/// Runs a page that does what most pages with scripts do, and returns the
/// bytecode of the prelude then. V8 compiles functions when they are first
/// called and forgets their bytecode when they have not been for a while.
/// With the common ones in the snapshot no page has to compile them again.
fn rehearse(mode: JsMode) -> Result<Rc<[u8]>, JsError> {
    let page = include_bytes!("rehearsal.html");
    let document = lean_dom::parse_html(page, None);
    let config = crate::JsConfig {
        mode,
        ..Default::default()
    };
    let mut js = crate::JsRuntime::new(config, Box::new(Stage), document, "https://example.com/")?;
    let result = js.eval(include_str!("rehearsal.js"), "about:rehearsal")?;
    if result != crate::JsValue::Bool(true) {
        return Err(JsError::new(JsErrorKind::Config, "the rehearsal did not get to its end"));
    }
    for (name, args) in crate::runtime::REHEARSED {
        let args: Vec<crate::JsValue> = args
            .split(' ')
            .map(|word| match (word, word.parse()) {
                ("null", _) => crate::JsValue::Null,
                ("true" | "false", _) => crate::JsValue::Bool(word == "true"),
                (_, Ok(number)) => crate::JsValue::Number(number),
                _ => crate::JsValue::String(word.to_owned()),
            })
            .collect();
        js.bootstrap(name, &args)?;
    }
    js.fire_load();
    js.run_until_idle(std::time::Duration::from_millis(100));
    js.run_animation_frame();
    js.deliver_layout();
    js.with_scope(|scope| {
        let script = SCRIPT.with(|s| s.borrow_mut().take())?;
        v8::scope!(let scope, scope);
        let cache = v8::Local::new(scope, script).create_code_cache()?;
        Some(Rc::from(&cache[..]))
    })
    .ok_or_else(|| JsError::new(JsErrorKind::Config, "V8 made no code cache of the prelude"))
}

/// Builds the snapshot file for `mode`, in this process. Its V8 flags are
/// those of the mode, so run one process per mode.
pub fn build(mode: JsMode) -> Result<Vec<u8>, JsError> {
    use crate::runtime;

    let failed = |what: &str| JsError::new(JsErrorKind::Config, format!("snapshot: {what}"));
    let next = |step| REHEARSAL.with(|r| *r.borrow_mut() = step);
    // Also if this fails half-way.
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            REHEARSAL.with(|r| r.borrow_mut().take());
            SCRIPT.with(|s| s.borrow_mut().take());
        }
    }
    let reset = Reset;
    next(Some(Rehearsal::Running));
    platform::ensure_initialized(mode, None)?;
    let refs = references();
    next(Some(Rehearsal::Done(rehearse(mode)?)));
    let refused = Arc::new(AtomicBool::new(false));
    let params = v8::CreateParams::default()
        .array_buffer_allocator(ffi::limited_allocator(ffi::BufferBudget::new(64 << 20, refused.clone())));
    let mut isolate = v8::Isolate::snapshot_creator(Some(Cow::Borrowed(refs)), Some(params));
    let shared = runtime::new_shared(
        &crate::JsConfig::default(),
        Box::new(crate::ConsoleHost),
        lean_dom::Document::new(),
        "about:snapshot",
        Rc::new(Heap::new(refused)),
        None,
        Default::default(),
    );
    ffi::set_shared(&mut isolate, &shared);
    {
        v8::scope!(let scope, &mut isolate);
        shared.roots.set(ffi::Roots::new(scope));
        let templates = Templates::new(scope);
        templates.store(scope);
        let _ = shared.templates.set(Rc::new(templates));
        let context = runtime::new_context(scope)?;
        let local = v8::Local::new(scope, &context);
        {
            let scope = &mut v8::ContextScope::new(scope, local);
            let window = local.global(scope);
            // The document wrapper is made again for each document.
            let state = &mut *shared.state.borrow_mut();
            let root = state.doc.root();
            let document = state
                .wrappers
                .take(root)
                .map(|w| w.into_global(scope))
                .map(|w| v8::Local::new(scope, w))
                .ok_or_else(|| failed("no document wrapper"))?;
            ffi::set_field(scope, document, 0, 0);
            if state.wrappers.len() != 0 || !shared.interfaces.borrow().is_empty() {
                return Err(failed("the prelude made nodes or HTML interfaces"));
            }
            // Where a runtime finds the hooks again.
            let hooks = &state.hooks;
            let list: Vec<v8::Local<v8::Value>> = [
                &hooks.dom_exception,
                &hooks.fire,
                &hooks.fetch_done,
                &hooks.deliver,
                &hooks.reactions,
                &hooks.decorate,
                &hooks.construct,
                &hooks.finish,
                &hooks.configure,
                &hooks.error,
                &hooks.rejection,
                &hooks.receive,
                &hooks.blob,
                &hooks.socket,
                &hooks.arrived,
                &hooks.layout,
                &hooks.draw,
                &hooks.timing,
                &hooks.provide,
                &hooks.kin,
                &hooks.host,
            ]
            .iter()
            .map(|h| match h {
                Some(f) => v8::Local::new(scope, f).into(),
                None => v8::undefined(scope).into(),
            })
            .collect();
            let array = v8::Array::new_with_elements(scope, &list);
            let key = hooks_key(scope);
            window.set_private(scope, key, array.into());
            state.hooks = Default::default();
        }
        // V8 insists on a default context, which nothing here uses.
        let plain = v8::Context::new(scope, Default::default());
        scope.set_default_context(plain);
        let index = scope.add_context(local);
        if index != 0 {
            return Err(failed("the context is not the first"));
        }
        drop(context);
    }
    drop(shared);
    drop(reset);
    let blob = isolate
        .create_blob(v8::FunctionCodeHandling::Keep)
        .ok_or_else(|| failed("V8 made no snapshot"))?;
    let mut file = header().to_vec();
    file.extend_from_slice(&blob);
    Ok(file)
}
