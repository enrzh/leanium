//! V8's code cache: bytecode of scripts that ran before, so that they need
//! not be parsed and compiled again. The host keeps the bytes, see
//! [`JsHost::code_cache`](crate::JsHost::code_cache).
//!
//! V8 checks of a cache only that it comes from the same version with the same
//! flags and that the source is as long as it was. Anything else would be
//! undefined behaviour, so what the host stores is wrapped: the name is a
//! cryptographic hash of the source, which the bytes repeat, and a checksum
//! finds damage.

use sha2::{Digest, Sha256};

use crate::ffi;
use crate::platform;

/// Names the cache of one script: the source and the engine it was made for.
/// The URL is no part of it. A host that keeps caches of several sites
/// together lets them learn from each other, by timing, which scripts a user
/// has loaded; one that minds adds the site to its own key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CodeCacheKey([u8; 32]);

impl CodeCacheKey {
    fn new(source: &str, module: bool) -> CodeCacheKey {
        let mut hash = Sha256::new();
        hash.update(engine().to_le_bytes());
        hash.update([u8::from(module)]);
        hash.update(source.as_bytes());
        CodeCacheKey(hash.finalize().into())
    }

    /// The key with these bytes, as another process has named it.
    pub fn of_bytes(bytes: [u8; 32]) -> CodeCacheKey {
        CodeCacheKey(bytes)
    }

    /// The bytes of the key.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl std::fmt::Display for CodeCacheKey {
    /// 64 hexadecimal digits, fit for a file name.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

/// What a host knows about the cache of a script.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CodeCache {
    /// Nothing, and it does not want one, for example because it sees the
    /// script for the first time.
    #[default]
    Skip,
    /// None yet, but it would like to store one.
    Wanted,
    /// This one, as [`JsHost::store_code_cache`](crate::JsHost::store_code_cache)
    /// got it.
    Bytes(std::sync::Arc<[u8]>),
}

/// How the code cache has worked for a runtime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodeCacheStats {
    /// Scripts that were compiled from a cache.
    pub hits: usize,
    /// Scripts whose cache was damaged or did not fit; they were compiled from
    /// source.
    pub rejected: usize,
    /// Caches handed to the host.
    pub stored: usize,
    /// Their size in bytes.
    pub stored_bytes: usize,
}

/// Shorter scripts compile faster than the host finds their cache.
const MIN_SOURCE: usize = 2048;

/// Scripts to make caches of are kept until then; more are left out.
const MAX_WAITING: usize = 2000;
/// Bound the source bytes rooted by pending handles, separately from their count.
const MAX_WAITING_SOURCE: usize = 8 << 20;

/// Which engine makes the caches: V8's version and flags, and the target.
fn engine() -> u64 {
    let mut extra = u64::from(cfg!(feature = "pointer-compression"));
    extra |= u64::from(cfg!(target_arch = "aarch64")) << 1;
    extra |= platform::FORMAT << 2;
    u64::from(v8::script_compiler::cached_data_version_tag()) << 32 | extra
}

enum Compiled {
    Script(v8::Global<v8::UnboundScript>),
    Module(v8::Global<v8::UnboundModuleScript>),
}

#[derive(Default)]
pub(crate) struct CodeCaches {
    /// Scripts to make a cache of, once they have run.
    waiting: Vec<(CodeCacheKey, Compiled, usize)>,
    waiting_source: usize,
    pub stats: CodeCacheStats,
}

const MAGIC: &[u8; 4] = b"LJC1";
const HEADER: usize = 48;

/// Finds damage, not intent: whoever can write the host's files needs no such
/// detour. Eight bytes at a time, as caches are large.
fn checksum(data: &[u8]) -> u64 {
    let mut hash = 0x9E37_79B9_7F4A_7C15 ^ data.len() as u64;
    let mut mix = |word: u64| {
        hash = (hash ^ word).wrapping_mul(0x2545_F491_4F6C_DD1D);
        hash ^= hash >> 29;
    };
    let mut words = data.chunks_exact(8);
    for word in &mut words {
        mix(word.iter().rev().fold(0, |n, &b| n << 8 | u64::from(b)));
    }
    let rest = words.remainder().iter();
    mix(rest.fold(1, |n, &b| n << 8 | u64::from(b)));
    hash
}

fn wrap(key: &CodeCacheKey, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + data.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&checksum(data).to_le_bytes());
    out.extend_from_slice(&key.0);
    out.extend_from_slice(data);
    out
}

fn unwrap<'a>(key: &CodeCacheKey, bytes: &'a [u8]) -> Option<&'a [u8]> {
    let (header, data) = bytes.split_at_checked(HEADER)?;
    let intact = header[..4] == MAGIC[..]
        && header[4..8] == (data.len() as u32).to_le_bytes()
        && header[8..16] == checksum(data).to_le_bytes()
        && header[16..] == key.0;
    intact.then_some(data)
}

/// Asks the host on behalf of a worker, which gets `source`. `None` if it has
/// nothing and wants nothing.
pub(crate) fn ask_for_worker(
    shared: &crate::state::Shared,
    source: &str,
    module: bool,
) -> Option<(CodeCacheKey, CodeCache)> {
    let host = &mut **shared.host.borrow_mut();
    if source.len() < MIN_SOURCE || !host.keeps_code_cache() {
        return None;
    }
    let key = CodeCacheKey::new(source, module);
    let cache = host.code_cache(&key);
    (cache != CodeCache::Skip).then_some((key, cache))
}

/// Compiles with the cache of the host, if there is one. `compile` gets the
/// source and the options for it.
fn compile_cached<'s, T>(
    scope: &v8::PinScope<'s, '_>,
    text: &str,
    source: v8::Local<'s, v8::String>,
    origin: &v8::ScriptOrigin<'s>,
    module: bool,
    compile: impl Fn(&mut v8::script_compiler::Source, v8::script_compiler::CompileOptions) -> Option<T>,
    unbound: impl FnOnce(&T) -> Compiled,
) -> Option<T> {
    use v8::script_compiler::{CachedData, CompileOptions, Source};
    let shared = ffi::shared(scope);
    let plain = || {
        let mut source = Source::new(source, Some(origin));
        compile(&mut source, CompileOptions::NoCompileOptions)
    };
    if text.len() < MIN_SOURCE || !shared.host.borrow_mut().keeps_code_cache() {
        return plain();
    }
    let key = CodeCacheKey::new(text, module);
    let answer = shared.host.borrow_mut().code_cache(&key);
    let bytes_in_v8 = source.length() * if source.is_onebyte() { 1 } else { 2 };
    match answer {
        CodeCache::Skip => return plain(),
        CodeCache::Wanted => {}
        CodeCache::Bytes(bytes) => {
            if let Some(data) = unwrap(&key, &bytes) {
                let mut source =
                    Source::new_with_cached_data(source, Some(origin), CachedData::new(data));
                let compiled = compile(&mut source, CompileOptions::ConsumeCodeCache);
                let used = source.get_cached_data().is_some_and(|c| !c.rejected());
                if used && compiled.is_some() {
                    shared.caches.borrow_mut().stats.hits += 1;
                    return compiled;
                }
                shared.caches.borrow_mut().stats.rejected += 1;
                if compiled.is_none() {
                    return None;
                }
                remember(
                    scope,
                    shared,
                    key,
                    bytes_in_v8,
                    compiled.as_ref().map(unbound),
                );
                return compiled;
            }
            shared.caches.borrow_mut().stats.rejected += 1;
        }
    }
    let compiled = plain();
    remember(
        scope,
        shared,
        key,
        bytes_in_v8,
        compiled.as_ref().map(unbound),
    );
    compiled
}

fn remember(
    scope: &v8::PinScope,
    shared: &crate::state::Shared,
    key: CodeCacheKey,
    bytes: usize,
    compiled: Option<Compiled>,
) {
    let Some(compiled) = compiled else { return };
    // A source too large ever to queue can still provide top-level bytecode.
    if bytes > MAX_WAITING_SOURCE {
        store_one(scope, shared, key, compiled);
        return;
    }
    let caches = &mut *shared.caches.borrow_mut();
    if caches.waiting.len() < MAX_WAITING && bytes <= MAX_WAITING_SOURCE - caches.waiting_source {
        caches.waiting_source += bytes;
        caches.waiting.push((key, compiled, bytes));
    }
}

/// Compiles a classic script; `text` is what `source` holds.
pub(crate) fn script<'s>(
    scope: &v8::PinScope<'s, '_>,
    text: &str,
    source: v8::Local<'s, v8::String>,
    origin: &v8::ScriptOrigin<'s>,
) -> Option<v8::Local<'s, v8::Script>> {
    let compile = |source: &mut v8::script_compiler::Source, options| {
        let reason = v8::script_compiler::NoCacheReason::NoReason;
        v8::script_compiler::compile(scope, source, options, reason)
    };
    compile_cached(scope, text, source, origin, false, compile, |script| {
        Compiled::Script(v8::Global::new(scope, script.get_unbound_script(scope)))
    })
}

/// Compiles a module.
pub(crate) fn module<'s>(
    scope: &v8::PinScope<'s, '_>,
    text: &str,
    source: v8::Local<'s, v8::String>,
    origin: &v8::ScriptOrigin<'s>,
) -> Option<v8::Local<'s, v8::Module>> {
    let compile = |source: &mut v8::script_compiler::Source, options| {
        let reason = v8::script_compiler::NoCacheReason::NoReason;
        v8::script_compiler::compile_module2(scope, source, options, reason)
    };
    compile_cached(scope, text, source, origin, true, compile, |module| {
        let unbound = module.get_unbound_module_script(scope);
        Compiled::Module(v8::Global::new(scope, unbound))
    })
}

/// Makes the caches that the host wanted, with all functions that have been
/// compiled by now, until `go_on` says no. Returns whether some are left.
pub(crate) fn store(scope: &mut v8::PinScope, go_on: impl Fn() -> bool) -> bool {
    let shared = ffi::shared(scope);
    while go_on() {
        let Some((key, compiled)) = shared.caches.borrow_mut().pop() else {
            return false;
        };
        v8::scope!(let scope, scope);
        store_one(scope, shared, key, compiled);
    }
    !shared.caches.borrow().waiting.is_empty()
}

fn store_one(
    scope: &v8::PinScope,
    shared: &crate::state::Shared,
    key: CodeCacheKey,
    compiled: Compiled,
) {
    let data = match &compiled {
        Compiled::Script(s) => v8::Local::new(scope, s).create_code_cache(),
        Compiled::Module(m) => v8::Local::new(scope, m).create_code_cache(),
    };
    let Some(data) = data.filter(|d| !d.is_empty()) else {
        return;
    };
    let bytes = wrap(&key, &data);
    {
        let stats = &mut shared.caches.borrow_mut().stats;
        stats.stored += 1;
        stats.stored_bytes += bytes.len();
    }
    shared.host.borrow_mut().store_code_cache(&key, bytes);
}

impl CodeCaches {
    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    fn pop(&mut self) -> Option<(CodeCacheKey, Compiled)> {
        let (key, compiled, bytes) = self.waiting.pop()?;
        self.waiting_source -= bytes;
        if self.waiting.is_empty() && self.waiting.capacity() > 64 {
            self.waiting = Vec::new();
        }
        Some((key, compiled))
    }

    /// Forgets the scripts of a document.
    pub fn clear(&mut self) {
        self.waiting_source = 0;
        self.waiting = Vec::new();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damage_is_found() {
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 7) as u8).collect();
        let key = CodeCacheKey([7; 32]);
        let good = wrap(&key, &data);
        let unwrap = |bytes: &[u8]| super::unwrap(&key, bytes).map(<[u8]>::to_vec);
        assert_eq!(unwrap(&good), Some(data.clone()));
        assert_eq!(super::unwrap(&CodeCacheKey([8; 32]), &good), None);
        for i in 0..good.len() {
            let mut bad = good.clone();
            bad[i] ^= 0x10;
            assert_eq!(unwrap(&bad), None, "{i}");
            assert_eq!(unwrap(&good[..i]), None, "{i}");
        }
        assert_eq!(unwrap(&[&good[..], &[0]].concat()), None);
    }

    /// V8 itself refuses what another version or other flags have made, and
    /// what is no cache at all.
    #[test]
    fn foreign_caches_are_refused() {
        use v8::script_compiler::{compile_unbound_script, CompileOptions, NoCacheReason, Source};
        platform::ensure_initialized(crate::JsMode::Jit, None).unwrap();
        // Each time in an isolate that does not know the script yet. Returns
        // its cache, or whether `cache` was used.
        let run = |cache: Option<&[u8]>| -> Result<Vec<u8>, bool> {
            let (mut isolate, _) =
                crate::snapshot::new_isolate(crate::JsMode::Jit, Default::default());
            v8::scope!(let scope, &mut isolate);
            let context = v8::Context::new(scope, Default::default());
            let scope = &mut v8::ContextScope::new(scope, context);
            let text = v8::String::new(scope, "function f() { return 1; } f()").unwrap();
            let Some(bytes) = cache else {
                let (mut source, plain) = (Source::new(text, None), CompileOptions::empty());
                let why = NoCacheReason::NoReason;
                let made = compile_unbound_script(scope, &mut source, plain, why).unwrap();
                return Ok(made.create_code_cache().unwrap().to_vec());
            };
            let data = v8::script_compiler::CachedData::new(bytes);
            let mut source = Source::new_with_cached_data(text, None, data);
            let options = CompileOptions::ConsumeCodeCache;
            let why = NoCacheReason::NoReason;
            assert!(compile_unbound_script(scope, &mut source, options, why).is_some());
            Err(!source.get_cached_data().unwrap().rejected())
        };
        let good = run(None).unwrap();
        let accepted = |bytes: &[u8]| run(Some(bytes)) == Err(true);
        assert!(accepted(&good));
        // Magic number, version, source and flags are in the first words.
        for i in 0..16 {
            let mut bad = good.clone();
            bad[i] ^= 1;
            assert!(!accepted(&bad), "byte {i}");
        }
        for bad in [&good[..good.len() / 2], &good[..9], &[0u8; 64][..], &[]] {
            assert!(!accepted(bad));
        }
    }
}
